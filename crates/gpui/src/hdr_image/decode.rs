//! Finds and decodes HDR image files. A file that is not HDR is left to GPUI's 8-bit decoders (`Ok(None)`), except
//! AVIF, which only this module decodes (SDR or HDR).
//!
//! - PNG: HDR when its `cICP` chunk (PNG third edition) says PQ, HLG or linear light.
//! - AVIF: the primary `av01` item, decoded with rav1d; HDR when its colour (`colr` nclx, else the AV1 sequence
//!   header) says PQ, HLG or linear light. An `auxl` alpha item gives the alpha.
//! - JPEG: HDR when it carries an Ultra HDR gain map (XMP `hdrgm`, the gain map JPEG after the primary image).
//! - OpenEXR and Radiance HDR: linear light, always HDR.

use super::HdrImage;
use super::gainmap_math::{
    Color, GainMapMetadata, K_BT2100_TO_BT709, K_HLG_MAX_NITS, K_P3_TO_BT709, K_PQ_MAX_NITS,
    K_SDR_WHITE_NITS, bt2100_luminance, convert_gamut, hlg_inv_oetf, hlg_ootf, pq_inv_oetf,
};
use crate::RenderImage;
use anyhow::{Context as _, Result, anyhow, bail};
use image::{Frame, ImageFormat};
use smallvec::SmallVec;

/// Decodes `bytes` when they hold an HDR image (or an AVIF); `None` leaves them to the 8-bit decoders.
pub(crate) fn decode_hdr(bytes: &[u8]) -> Result<Option<RenderImage>> {
    match image::guess_format(bytes) {
        Ok(ImageFormat::Avif) => decode_avif(bytes).map(Some),
        Ok(ImageFormat::Png) => decode_png(bytes),
        Ok(ImageFormat::Jpeg) => Ok(decode_gain_map_jpeg(bytes)),
        Ok(format @ (ImageFormat::OpenExr | ImageFormat::Hdr)) => {
            decode_float(bytes, format).map(Some)
        }
        _ => Ok(None),
    }
}

/// How a coded signal becomes light (ITU-T H.273 transfer characteristics). Codes without a row are SDR.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Transfer {
    Pq,
    Hlg,
    Linear,
}

// (H.273 transfer code, transfer): the HDR transfers. Add a row to decode another as HDR.
const HDR_TRANSFERS: [(u16, Transfer); 3] = [
    (16, Transfer::Pq),
    (18, Transfer::Hlg),
    (8, Transfer::Linear),
];

// (H.273 colour primaries code, matrix to BT.709): primaries without a row are taken as BT.709, as 8-bit images
// are. Add a row (and its matrix in gainmap_math.rs) for other primaries.
const PRIMARIES_TO_BT709: [(u16, &[f32; 9]); 2] = [(9, &K_BT2100_TO_BT709), (12, &K_P3_TO_BT709)];

// (H.273 matrix code, Kr, Kb): YUV to RGB weights. Codes without a row use BT.601, as libavif does.
const MATRICES: [(u16, f32, f32); 4] = [
    (1, 0.2126, 0.0722),
    (5, 0.299, 0.114),
    (6, 0.299, 0.114),
    (9, 0.2627, 0.0593),
];

fn hdr_transfer(code: u16) -> Option<Transfer> {
    HDR_TRANSFERS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, transfer)| *transfer)
}

/// Light in units of SDR white and BT.709 primaries, from a signal in 0..=1.
fn to_linear(signal: Color, transfer: Transfer, primaries: u16) -> Color {
    let light = match transfer {
        Transfer::Pq => signal.map(|v| pq_inv_oetf(v) * K_PQ_MAX_NITS / K_SDR_WHITE_NITS),
        Transfer::Hlg => hlg_ootf(signal.map(hlg_inv_oetf), bt2100_luminance)
            .map(|v| v * K_HLG_MAX_NITS / K_SDR_WHITE_NITS),
        Transfer::Linear => signal,
    };
    match PRIMARIES_TO_BT709
        .iter()
        .find(|(code, _)| *code == primaries)
    {
        Some((_, matrix)) => convert_gamut(light, matrix),
        None => light,
    }
}

/// An HDR image from signal pixels (RGB in 0..=1, alpha), or the SDR frame when the transfer is SDR.
fn render_image(
    width: u32,
    height: u32,
    pixels: Vec<[f32; 4]>,
    transfer: u16,
    primaries: u16,
) -> Result<RenderImage> {
    let Some(transfer) = hdr_transfer(transfer) else {
        let bytes = pixels
            .iter()
            .flat_map(|[r, g, b, a]| {
                [*b, *g, *r, *a].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            })
            .collect();
        let frame = image::RgbaImage::from_raw(width, height, bytes).context("SDR frame size")?;
        return Ok(RenderImage::new(SmallVec::from_elem(Frame::new(frame), 1)));
    };
    let linear: Vec<[f32; 4]> = pixels
        .into_iter()
        .map(|[r, g, b, a]| {
            let [r, g, b] = to_linear([r, g, b], transfer, primaries);
            [r, g, b, a]
        })
        .collect();
    Ok(RenderImage::from_hdr(HdrImage::from_linear(
        width, height, &linear,
    )?))
}

fn decode_float(bytes: &[u8], format: ImageFormat) -> Result<RenderImage> {
    let image = image::load_from_memory_with_format(bytes, format)?.into_rgba32f();
    let pixels: Vec<[f32; 4]> = image.pixels().map(|p| p.0).collect();
    Ok(RenderImage::from_hdr(HdrImage::from_linear(
        image.width(),
        image.height(),
        &pixels,
    )?))
}

// --- PNG --- //

/// The `cICP` chunk's (primaries, transfer), read up to the first `IDAT`. Only RGB (matrix 0) counts.
fn png_cicp(bytes: &[u8]) -> Option<(u16, u16)> {
    let mut at = 8;
    while let Some(header) = bytes.get(at..at + 8) {
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let data = bytes.get(at + 8..at + 8 + length)?;
        match &header[4..8] {
            b"cICP" if data.len() == 4 && data[2] == 0 => {
                return Some((data[0].into(), data[1].into()));
            }
            b"IDAT" | b"IEND" => return None,
            _ => at += 12 + length,
        }
    }
    None
}

fn decode_png(bytes: &[u8]) -> Result<Option<RenderImage>> {
    let Some((primaries, transfer)) =
        png_cicp(bytes).filter(|(_, transfer)| hdr_transfer(*transfer).is_some())
    else {
        return Ok(None);
    };
    let image = image::load_from_memory_with_format(bytes, ImageFormat::Png)?.into_rgba32f();
    let pixels = image.pixels().map(|p| p.0).collect();
    render_image(image.width(), image.height(), pixels, transfer, primaries).map(Some)
}

// --- AVIF --- //

const ALPHA_URNS: [&str; 2] = [
    "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
    "urn:mpeg:hevc:2015:auxid:1",
];

/// (primaries, transfer, matrix, full range) of an item's `colr` nclx box.
fn nclx(
    file: &heifer_isobmff::HeifFile,
    id: heifer_isobmff::ItemId,
) -> Result<Option<(u16, u16, u16, bool)>> {
    use heifer_isobmff::boxes::{ColorInfo, Property};
    Ok(file
        .item_properties(id)?
        .find_map(|property| match property {
            Property::Color(ColorInfo::Nclx {
                primaries,
                transfer,
                matrix,
                full_range,
            }) => Some((*primaries, *transfer, *matrix, *full_range)),
            _ => None,
        }))
}

fn decode_av1(data: &[u8]) -> Result<rav1d::Picture> {
    let mut settings = rav1d::Settings::new();
    // One still image: no frame threads, and the picture as soon as it is decoded.
    settings.set_n_threads(1);
    settings.set_max_frame_delay(1);
    let mut decoder = rav1d::Decoder::with_settings(&settings)?;
    match decoder.send_data(data.into(), None, None, None) {
        Ok(()) | Err(rav1d::Rav1dError::TryAgain) => {}
        Err(error) => return Err(error.into()),
    }
    // A still image's OBUs decode to one picture; TryAgain means rav1d wants its pending data fed first.
    for _ in 0..4 {
        match decoder.get_picture() {
            Ok(picture) => return Ok(picture),
            Err(rav1d::Rav1dError::TryAgain) => match decoder.send_pending_data() {
                Ok(()) | Err(rav1d::Rav1dError::TryAgain) => {}
                Err(error) => return Err(error.into()),
            },
            Err(error) => return Err(error.into()),
        }
    }
    bail!("the AV1 item decoded to no picture")
}

/// One plane's samples in 0..=1 (`range`: the code values of black and white, `offset` subtracted first).
struct Plane<'a> {
    bytes: &'a [u8],
    stride: usize,
    wide: bool,
    shift: (u32, u32),
}

impl Plane<'_> {
    fn sample(&self, x: u32, y: u32) -> f32 {
        let (x, y) = ((x >> self.shift.0) as usize, (y >> self.shift.1) as usize);
        if self.wide {
            let at = y * self.stride + x * 2;
            u16::from_ne_bytes([self.bytes[at], self.bytes[at + 1]]) as f32
        } else {
            self.bytes[y * self.stride + x] as f32
        }
    }
}

/// RGB signal (0..=1) of every pixel: YUV to RGB with matrix `(Kr, Kb)`, or GBR for the identity matrix (code 0).
fn av1_rgb(picture: &rav1d::Picture, matrix: u16, full_range: bool) -> Vec<Color> {
    use rav1d::{PixelLayout, PlanarImageComponent as C};
    let bits = picture.bits_per_component().map_or(8, |b| b.0) as i32;
    let max = ((1 << bits) - 1) as f32;
    let (y_black, y_white, c_scale) = if full_range {
        (0.0, max, max)
    } else {
        let unit = (1 << (bits - 8)) as f32;
        (16.0 * unit, 235.0 * unit, 224.0 * unit)
    };
    let c_mid = (1 << (bits - 1)) as f32;
    let shift = match picture.pixel_layout() {
        PixelLayout::I420 => (1, 1),
        PixelLayout::I422 => (1, 0),
        PixelLayout::I444 | PixelLayout::I400 => (0, 0),
    };
    let wide = picture.bit_depth() > 8;
    let plane = |component, shift| Plane {
        bytes: picture.plane(component),
        stride: picture.stride(component) as usize,
        wide,
        shift,
    };
    let luma = plane(C::Y, (0, 0));
    let chroma = (picture.pixel_layout() != PixelLayout::I400)
        .then(|| (plane(C::U, shift), plane(C::V, shift)));
    let (kr, kb) = MATRICES
        .iter()
        .find(|(code, _, _)| *code == matrix)
        .map_or((0.299, 0.114), |(_, kr, kb)| (*kr, *kb));
    let kg = 1.0 - kr - kb;
    let (width, height) = (picture.width(), picture.height());
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height {
        for x in 0..width {
            let l = (luma.sample(x, y) - y_black) / (y_white - y_black);
            let (u, v) = chroma.as_ref().map_or((0.0, 0.0), |(u, v)| {
                (
                    (u.sample(x, y) - c_mid) / c_scale,
                    (v.sample(x, y) - c_mid) / c_scale,
                )
            });
            let rgb = if matrix == 0 {
                // Identity (GBR): Y carries green, U blue and V red, all at full scale.
                [v + 0.5, l, u + 0.5]
            } else {
                let r = l + 2.0 * (1.0 - kr) * v;
                let b = l + 2.0 * (1.0 - kb) * u;
                [r, (l - kr * r - kb * b) / kg, b]
            };
            pixels.push(rgb.map(|c| c.clamp(0.0, 1.0)));
        }
    }
    pixels
}

fn decode_avif(bytes: &[u8]) -> Result<RenderImage> {
    let file = heifer_isobmff::HeifFile::parse(bytes)?;
    let primary = file.primary_item()?;
    if &primary.item_type.0 != b"av01" {
        bail!(
            "AVIF primary item {} is not a coded image (grids are not supported)",
            primary.item_type
        );
    }
    let picture = decode_av1(&file.item_data(primary.id)?)?;
    let (primaries, transfer, matrix, full_range) = nclx(&file, primary.id)?.unwrap_or_else(|| {
        (
            picture.color_primaries() as u16,
            picture.transfer_characteristic() as u16,
            picture.matrix_coefficients() as u16,
            picture.color_range() == rav1d::pixel::YUVRange::Full,
        )
    });
    let alpha = avif_alpha(&file, primary.id, &picture)?;
    let pixels = av1_rgb(&picture, matrix, full_range)
        .into_iter()
        .enumerate()
        .map(|(i, [r, g, b])| [r, g, b, alpha.as_ref().map_or(1.0, |alpha| alpha[i])])
        .collect();
    render_image(
        picture.width(),
        picture.height(),
        pixels,
        transfer,
        primaries,
    )
}

/// The alpha of an `auxl` alpha item the size of the image, if there is one.
fn avif_alpha(
    file: &heifer_isobmff::HeifFile,
    primary: heifer_isobmff::ItemId,
    image: &rav1d::Picture,
) -> Result<Option<Vec<f32>>> {
    use heifer_isobmff::boxes::Property;
    for id in file.auxiliary_items(primary) {
        let is_alpha = file
            .item_properties(id)?
            .any(|p| matches!(p, Property::AuxiliaryType(urn) if ALPHA_URNS.contains(&urn.trim_end_matches('\0'))));
        if !is_alpha {
            continue;
        }
        let picture = decode_av1(&file.item_data(id)?)?;
        if (picture.width(), picture.height()) != (image.width(), image.height()) {
            bail!(
                "AVIF alpha is {}x{}, the image {}x{}",
                picture.width(),
                picture.height(),
                image.width(),
                image.height()
            );
        }
        let full_range = picture.color_range() == rav1d::pixel::YUVRange::Full;
        // The alpha is the item's luma: with no chroma, the BT.709 conversion gives it in every channel.
        return Ok(Some(
            av1_rgb(&picture, 1, full_range)
                .into_iter()
                .map(|[_, g, _]| g)
                .collect(),
        ));
    }
    Ok(None)
}

// --- JPEG gain maps (Ultra HDR) --- //

const XMP_NAMESPACE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// The JPEG's segments up to its first SOS: (marker, payload). Stops at anything malformed.
fn jpeg_segments(bytes: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = 2;
    std::iter::from_fn(move || {
        let header = bytes.get(at..at + 4)?;
        if header[0] != 0xFF || header[1] == 0xDA {
            return None;
        }
        let length = u16::from_be_bytes([header[2], header[3]]) as usize;
        let payload = bytes.get(at + 4..at + 2 + length)?;
        at += 2 + length;
        Some((header[1], payload))
    })
}

fn jpeg_xmp(bytes: &[u8]) -> Option<&str> {
    jpeg_segments(bytes)
        .find_map(|(marker, payload)| {
            (marker == 0xE1)
                .then(|| payload.strip_prefix(XMP_NAMESPACE))
                .flatten()
        })
        .and_then(|xmp| std::str::from_utf8(xmp).ok())
}

/// The end of the JPEG that starts `bytes`: past its EOI. Entropy-coded data holds 0xFF only before 0x00 or a
/// restart marker, so the first other 0xFF xx after a scan is the next marker.
fn jpeg_end(bytes: &[u8]) -> Option<usize> {
    let mut at = 2;
    loop {
        let marker = *bytes.get(at + 1)?;
        match marker {
            0xD9 => return Some(at + 2),
            0xDA => {
                let length =
                    u16::from_be_bytes([*bytes.get(at + 2)?, *bytes.get(at + 3)?]) as usize;
                at += 2 + length;
                while !(bytes.get(at) == Some(&0xFF)
                    && !matches!(bytes.get(at + 1)?, 0x00 | 0xD0..=0xD7))
                {
                    at += 1;
                }
            }
            _ => at += 2 + u16::from_be_bytes([*bytes.get(at + 2)?, *bytes.get(at + 3)?]) as usize,
        }
    }
}

/// An `hdrgm:` value, as an attribute (`hdrgm:Name="v"`) or an element (`<hdrgm:Name>v</hdrgm:Name>`).
fn xmp_value<'a>(xmp: &'a str, name: &str) -> Option<&'a str> {
    let attribute = format!("hdrgm:{name}=\"");
    if let Some(start) = xmp.find(&attribute).map(|i| i + attribute.len()) {
        return xmp[start..].split('"').next();
    }
    let open = format!("<hdrgm:{name}>");
    let start = xmp.find(&open)? + open.len();
    xmp[start..].split('<').next().map(str::trim)
}

/// The gain map metadata of an `hdrgm` XMP packet, as libultrahdr reads it (getMetadataFromXMP in jpegrutils.cpp):
/// Version, GainMapMax and HDRCapacityMax are required, the rest take their defaults; log2 values become linear.
/// A base that is the HDR rendition is not supported.
fn gain_map_metadata(xmp: &str) -> Result<GainMapMetadata> {
    let value = |name: &str, default: Option<f32>| -> Result<f32> {
        match xmp_value(xmp, name) {
            Some(text) => text
                .parse()
                .with_context(|| format!("hdrgm:{name} is {text:?}")),
            None => default.ok_or_else(|| anyhow!("no hdrgm:{name}")),
        }
    };
    xmp_value(xmp, "Version").context("no hdrgm:Version")?;
    if xmp_value(xmp, "BaseRenditionIsHDR").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        bail!("gain maps over an HDR base are not supported");
    }
    Ok(GainMapMetadata {
        max_content_boost: [value("GainMapMax", None)?.exp2(); 3],
        min_content_boost: [value("GainMapMin", Some(0.0))?.exp2(); 3],
        gamma: [value("Gamma", Some(1.0))?; 3],
        offset_sdr: [value("OffsetSDR", Some(1.0 / 64.0))?; 3],
        offset_hdr: [value("OffsetHDR", Some(1.0 / 64.0))?; 3],
        hdr_capacity_min: value("HDRCapacityMin", Some(0.0))?.exp2(),
        hdr_capacity_max: value("HDRCapacityMax", None)?.exp2(),
    })
}

/// A JPEG as stored, and the EXIF orientation it asks for.
fn decode_jpeg(bytes: &[u8]) -> Result<(image::DynamicImage, image::metadata::Orientation)> {
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(bytes))?;
    let orientation = image::ImageDecoder::orientation(&mut decoder)?;
    Ok((image::DynamicImage::from_decoder(decoder)?, orientation))
}

fn gain_map_jpeg(bytes: &[u8]) -> Result<Option<HdrImage>> {
    let Some(primary_xmp) = jpeg_xmp(bytes) else {
        return Ok(None);
    };
    if !primary_xmp.contains("hdrgm:Version") {
        return Ok(None);
    }
    let end = jpeg_end(bytes).context("the primary image has no end")?;
    let start = end
        + bytes[end..]
            .windows(2)
            .position(|w| w == [0xFF, 0xD8])
            .context("no gain map image")?;
    let map_bytes = &bytes[start..];
    let metadata = gain_map_metadata(jpeg_xmp(map_bytes).context("the gain map has no XMP")?)?;
    // The primary image's orientation turns the gain map too (the map has none of its own), as libultrahdr
    // orients the image it recovers.
    let (mut base, orientation) = decode_jpeg(&bytes[..end])?;
    let (mut map, _) = decode_jpeg(map_bytes)?;
    base.apply_orientation(orientation);
    map.apply_orientation(orientation);
    Ok(Some(HdrImage::from_gain_map(
        base.into_rgba8(),
        map.into_rgb8(),
        metadata,
    )))
}

/// A JPEG with a usable gain map, as an HDR image; any other JPEG (or a gain map that fails) is left to the 8-bit
/// decoder, which shows the base image.
fn decode_gain_map_jpeg(bytes: &[u8]) -> Option<RenderImage> {
    match gain_map_jpeg(bytes) {
        Ok(image) => image.map(RenderImage::from_hdr),
        Err(error) => {
            log::warn!("showing the SDR base of a JPEG whose gain map failed: {error:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixtures: `goldens/hdr-images/` in the Parallax repository, linked beside the scratch crates by
    /// `scripts/patch-test.sh`; `goldens/hdr-images/make-fixtures.py` makes them.
    fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../goldens/hdr-images")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    /// The fixture's left half is SDR white (1.0); its right half is four times as bright (812 nits).
    #[test]
    fn decode_rows() {
        // (name, file, whether HDR, left light, right light), light in SDR white at the middle of each half.
        let rows = [
            ("a 16-bit PQ PNG", "pq-16bit.png", true, 1.0, 4.0),
            ("a PQ AVIF", "pq.avif", true, 1.0, 4.0),
            ("a gain map JPEG", "gain-map.jpg", true, 1.0, 4.0),
            (
                "a portrait gain map JPEG turned by EXIF, its map with it",
                "gain-map-rotated.jpg",
                true,
                1.0,
                4.0,
            ),
            (
                "an SDR PNG is left to the 8-bit decoder",
                "sdr.png",
                false,
                0.0,
                0.0,
            ),
        ];
        for (name, file, is_hdr, left, right) in rows {
            let image =
                decode_hdr(&fixture(file)).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            let Some(image) = image else {
                assert!(!is_hdr, "{name}: not decoded as HDR");
                continue;
            };
            let hdr = image
                .hdr()
                .unwrap_or_else(|| panic!("{name}: decoded without HDR"));
            assert!(is_hdr, "{name}: decoded as HDR");
            let (width, height) = hdr.size();
            let pixels = hdr.render(16.0);
            let at = |x: u32| pixels[(height / 2 * width + x) as usize];
            for (side, x, expected) in [("left", width / 4, left), ("right", width * 3 / 4, right)]
            {
                let pixel = at(x);
                for channel in &pixel[..3] {
                    // Lossy coding and 8-bit gain maps: within 5%.
                    assert!(
                        (channel - expected).abs() < 0.05 * expected,
                        "{name}, {side}: {pixel:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn png_cicp_rows() {
        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
            chunk.extend_from_slice(kind);
            chunk.extend_from_slice(data);
            chunk.extend_from_slice(&[0; 4]);
            chunk
        };
        let png = |chunks: &[Vec<u8>]| {
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            chunks.iter().for_each(|chunk| png.extend_from_slice(chunk));
            png
        };
        let ihdr = chunk(b"IHDR", &[0; 13]);
        // (name, file, cICP (primaries, transfer))
        let rows = [
            (
                "PQ in BT.2020",
                png(&[ihdr.clone(), chunk(b"cICP", &[9, 16, 0, 1])]),
                Some((9, 16)),
            ),
            ("no cICP", png(&[ihdr.clone(), chunk(b"IDAT", &[])]), None),
            (
                "cICP after IDAT is ignored",
                png(&[
                    ihdr.clone(),
                    chunk(b"IDAT", &[]),
                    chunk(b"cICP", &[9, 16, 0, 1]),
                ]),
                None,
            ),
            (
                "YUV matrices are not PNG",
                png(&[ihdr.clone(), chunk(b"cICP", &[9, 16, 9, 1])]),
                None,
            ),
            ("truncated", png(&[ihdr])[..20].to_vec(), None),
        ];
        for (name, file, expected) in rows {
            assert_eq!(png_cicp(&file), expected, "{name}");
        }
    }

    #[test]
    fn gain_map_metadata_rows() {
        let attributes = r#"<rdf:Description hdrgm:Version="1.0" hdrgm:GainMapMax="2" hdrgm:HDRCapacityMax="2"/>"#;
        let elements = "<hdrgm:Version>1.0</hdrgm:Version><hdrgm:GainMapMax>1.0</hdrgm:GainMapMax>\
            <hdrgm:GainMapMin>-1</hdrgm:GainMapMin><hdrgm:HDRCapacityMax>1</hdrgm:HDRCapacityMax>";
        // (name, XMP, max boost, min boost, capacity max) or None when it is rejected.
        let rows = [
            (
                "attributes, defaults for the rest",
                attributes,
                Some((4.0, 1.0, 4.0)),
            ),
            ("elements", elements, Some((2.0, 0.5, 2.0))),
            (
                "GainMapMax is required",
                r#"hdrgm:Version="1.0" hdrgm:HDRCapacityMax="2""#,
                None,
            ),
            (
                "an HDR base is not supported",
                r#"hdrgm:Version="1.0" hdrgm:GainMapMax="2" hdrgm:HDRCapacityMax="2" hdrgm:BaseRenditionIsHDR="True""#,
                None,
            ),
            (
                "a value that is not a number",
                r#"hdrgm:Version="1.0" hdrgm:GainMapMax="x" hdrgm:HDRCapacityMax="2""#,
                None,
            ),
        ];
        for (name, xmp, expected) in rows {
            let metadata = gain_map_metadata(xmp).ok();
            let got = metadata.map(|m| {
                (
                    m.max_content_boost[0],
                    m.min_content_boost[0],
                    m.hdr_capacity_max,
                )
            });
            assert_eq!(got, expected, "{name}");
            if let Some(m) = metadata {
                assert_eq!(
                    (m.gamma, m.offset_sdr, m.hdr_capacity_min),
                    ([1.0; 3], [1.0 / 64.0; 3], 1.0),
                    "{name}"
                );
            }
        }
    }
}
