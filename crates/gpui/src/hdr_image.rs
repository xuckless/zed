//! HDR images: decoded light brighter than SDR white, tone mapped to the headroom of the window that paints them.
//!
//! Decoding detects HDR on its own (a PNG or AVIF whose transfer is PQ, HLG or linear; a JPEG with a gain map;
//! OpenEXR and Radiance HDR), see `decode.rs`. An [`HdrImage`] paints through [`crate::RenderImage::from_hdr`]:
//! on a window with headroom above 1 it is tone mapped to that headroom and drawn from a float (`Rgba16Float`)
//! atlas texture; elsewhere it draws its SDR rendition from the 8-bit atlas like any image. See Parallax's
//! docs/hdr.md.

mod decode;
mod gainmap_math;

pub(crate) use decode::decode_hdr;

use gainmap_math::{
    Color, GainMapMetadata, K_PQ_MAX_NITS, K_SDR_WHITE_NITS, apply_gain, gainmap_weight,
    pq_inv_oetf, pq_oetf, sample_map, srgb_inv_oetf, srgb_oetf,
};
use half::f16;

/// A window headroom rounded down to quarter stops: the key an HDR image's atlas tile is made for, so a headroom
/// that wanders a little (macOS moves it with the display brightness) reuses the tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HeadroomStep(pub(crate) u8);

impl HeadroomStep {
    /// Headroom 1: the SDR rendition, drawn from the 8-bit atlas.
    pub const SDR: HeadroomStep = HeadroomStep(0);
    /// Ten stops (1024 times SDR white), past any display.
    const MAX: u8 = 40;

    /// The step at or below `headroom` (never below SDR; NaN counts as SDR).
    pub fn from_headroom(headroom: f32) -> Self {
        let quarter_stops = (headroom.max(1.0).log2() * 4.0).floor();
        HeadroomStep(quarter_stops.min(Self::MAX as f32) as u8)
    }

    /// The headroom this step tone maps to.
    pub fn headroom(self) -> f32 {
        (self.0 as f32 / 4.0).exp2()
    }
}

/// Why an [`HdrImage`] could not be made.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum HdrImageError {
    /// The pixel count is not `width * height`.
    #[error("{pixels} pixels for a {width}x{height} image")]
    WrongPixelCount {
        /// The image width.
        width: u32,
        /// The image height.
        height: u32,
        /// The pixels given.
        pixels: usize,
    },
}

/// An image with light brighter than SDR white. Paint it with [`crate::RenderImage::from_hdr`] (decoding makes one
/// on its own for HDR files).
#[derive(Clone, Debug)]
pub struct HdrImage {
    width: u32,
    height: u32,
    source: HdrSource,
}

#[derive(Clone, Debug)]
enum HdrSource {
    /// Linear light in BT.709 (sRGB) primaries, 1.0 = SDR white, straight alpha. `peak` is the brightest channel.
    Linear { pixels: Vec<[f16; 4]>, peak: f32 },
    /// An 8-bit sRGB base (the SDR rendition) and a gain map that recovers the HDR one (ISO 21496-1, Ultra HDR).
    GainMap {
        base: image::RgbaImage,
        map: image::RgbImage,
        metadata: GainMapMetadata,
    },
}

impl HdrImage {
    /// An image from linear light in BT.709 (sRGB) primaries, where 1.0 is SDR white, RGBA with straight alpha,
    /// row by row.
    pub fn from_linear(
        width: u32,
        height: u32,
        pixels: &[[f32; 4]],
    ) -> Result<Self, HdrImageError> {
        if pixels.len() != width as usize * height as usize {
            return Err(HdrImageError::WrongPixelCount {
                width,
                height,
                pixels: pixels.len(),
            });
        }
        let peak = pixels
            .iter()
            .map(|[r, g, b, _]| r.max(*g).max(*b))
            .fold(0.0f32, f32::max);
        Ok(Self {
            width,
            height,
            source: HdrSource::Linear {
                pixels: pixels.iter().map(|p| p.map(f16::from_f32)).collect(),
                peak,
            },
        })
    }

    fn from_gain_map(
        base: image::RgbaImage,
        map: image::RgbImage,
        metadata: GainMapMetadata,
    ) -> Self {
        Self {
            width: base.width(),
            height: base.height(),
            source: HdrSource::GainMap {
                base,
                map,
                metadata,
            },
        }
    }

    /// The width and height in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The image tone mapped to `headroom` (times SDR white): linear light, BT.709 primaries, straight alpha, no
    /// channel above `headroom`. Headroom 1 gives the SDR rendition.
    pub fn render(&self, headroom: f32) -> Vec<[f32; 4]> {
        let headroom = headroom.max(1.0);
        match &self.source {
            HdrSource::Linear { pixels, peak } => pixels
                .iter()
                .map(|pixel| {
                    let [r, g, b, a] = pixel.map(f16::to_f32);
                    let [r, g, b] = tone_map_rgb([r, g, b], *peak, headroom);
                    [r, g, b, a]
                })
                .collect(),
            HdrSource::GainMap {
                base,
                map,
                metadata,
            } => {
                let weight = gainmap_weight(headroom, metadata);
                let map_scale_factor = [
                    base.width() as f32 / map.width() as f32,
                    base.height() as f32 / map.height() as f32,
                ];
                let linear: [f32; 256] = std::array::from_fn(|v| srgb_inv_oetf(v as f32 / 255.0));
                base.enumerate_pixels()
                    .map(|(x, y, pixel)| {
                        let [r, g, b, a] = pixel.0;
                        let sdr = [linear[r as usize], linear[g as usize], linear[b as usize]];
                        let gain = sample_map(map, map_scale_factor, x, y);
                        let [r, g, b] =
                            clamp_rgb(apply_gain(sdr, gain, metadata, weight), headroom);
                        [r, g, b, a as f32 / 255.0]
                    })
                    .collect()
            }
        }
    }

    /// The SDR rendition, sRGB encoded, BGRA: what 8-bit surfaces and [`crate::RenderImage::as_bytes`] show.
    pub(crate) fn sdr_bgra8(&self) -> image::RgbaImage {
        if let HdrSource::GainMap { base, .. } = &self.source {
            let mut bgra = base.clone();
            for pixel in bgra.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            return bgra;
        }
        let encode = |v: f32| (srgb_oetf(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
        let bytes = self
            .render(1.0)
            .into_iter()
            .flat_map(|[r, g, b, a]| {
                [
                    encode(b),
                    encode(g),
                    encode(r),
                    (a.clamp(0.0, 1.0) * 255.0).round() as u8,
                ]
            })
            .collect();
        image::RgbaImage::from_raw(self.width, self.height, bytes)
            .expect("render gives one pixel per width * height")
    }

    /// The rendition for `step`, as `Rgba16Float` texels (little endian): extended sRGB encoded like the float
    /// surfaces GPUI draws to, so the sprite shaders sample it as they do an 8-bit image.
    pub(crate) fn atlas_rgba16f(&self, step: HeadroomStep) -> Vec<u8> {
        self.render(step.headroom())
            .into_iter()
            .flat_map(|[r, g, b, a]| [extended_srgb(r), extended_srgb(g), extended_srgb(b), a])
            .flat_map(|v| f16::from_f32(v).to_le_bytes())
            .collect()
    }
}

/// Extended sRGB: the sRGB curve, mirrored below 0 and continued above 1 (`CAMetalLayer`'s extended sRGB).
fn extended_srgb(v: f32) -> f32 {
    v.signum() * srgb_oetf(v.abs())
}

/// Scales a pixel so its brightest channel is no more than `headroom`, keeping its hue.
fn clamp_rgb(rgb: Color, headroom: f32) -> Color {
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    if max <= headroom {
        return rgb;
    }
    rgb.map(|v| v * headroom / max)
}

/// Tone maps a pixel by its brightest channel ([`tone_map`]), so hue stays and no channel passes `headroom`.
fn tone_map_rgb(rgb: Color, peak: f32, headroom: f32) -> Color {
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    if max <= 0.0 {
        return rgb;
    }
    let scale = tone_map(max, peak, headroom) / max;
    rgb.map(|v| v * scale)
}

/// The ITU-R BT.2390 EETF (Report BT.2390-10, section 5.4.1, no black level lift): maps light up to `peak` into
/// `headroom`, both in units of SDR white (203 nits, BT.2408). Light below the knee is kept as it is, and an image
/// whose peak fits the headroom is unchanged; above the knee a Hermite spline in PQ space rolls the highlights
/// off onto the headroom.
pub fn tone_map(value: f32, peak: f32, headroom: f32) -> f32 {
    // PQ stops at 10,000 nits; brighter light is clipped there.
    let peak = peak.min(K_PQ_MAX_NITS / K_SDR_WHITE_NITS);
    let value = value.clamp(0.0, peak);
    if peak <= headroom {
        return value;
    }
    let pq = |v: f32| pq_oetf(v * K_SDR_WHITE_NITS / K_PQ_MAX_NITS);
    let source_peak = pq(peak);
    // E1 and maxLum, normalised to the source peak. Headroom >= 1 keeps maxLum >= PQ(203 nits) ≈ 0.58, so the
    // knee KS stays above 0 and the spline is monotonic.
    let e1 = pq(value) / source_peak;
    let max_lum = pq(headroom) / source_peak;
    let ks = 1.5 * max_lum - 0.5;
    let e2 = if e1 < ks {
        e1
    } else {
        let t = (e1 - ks) / (1.0 - ks);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    (pq_inv_oetf(e2 * source_peak) * K_PQ_MAX_NITS / K_SDR_WHITE_NITS).min(headroom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_step_rows() {
        // (name, window headroom, step headroom)
        let rows = [
            ("SDR", 1.0, 1.0),
            ("just above SDR rounds down to SDR", 1.18, 1.0),
            ("one stop", 2.0, 2.0),
            ("between steps rounds down", 1.9, 2f32.powf(0.75)),
            ("an XDR display", 16.0, 16.0),
            ("below SDR", 0.5, 1.0),
            ("NaN", f32::NAN, 1.0),
            ("past any display", 1.0e9, 1024.0),
        ];
        for (name, headroom, expected) in rows {
            let step = HeadroomStep::from_headroom(headroom);
            assert!(
                (step.headroom() - expected).abs() < 1e-4,
                "{name}: {}",
                step.headroom()
            );
        }
        assert_eq!(HeadroomStep::from_headroom(1.0), HeadroomStep::SDR);
    }

    #[test]
    fn tone_map_rows() {
        // (name, value, image peak, headroom, expected); values in SDR white.
        let rows = [
            (
                "an image within the headroom is unchanged",
                2.0,
                2.0,
                4.0,
                2.0,
            ),
            (
                "SDR white under a 1000-nit peak on a 4x window",
                1.0,
                4.93,
                4.0,
                1.0,
            ),
            ("the peak lands on the headroom", 4.93, 4.93, 4.0, 4.0),
            (
                "the peak lands on white on an SDR window",
                4.93,
                4.93,
                1.0,
                1.0,
            ),
            ("black stays black", 0.0, 4.93, 1.0, 0.0),
            (
                "a 10,000-nit peak lands on the headroom",
                49.26,
                49.26,
                2.0,
                2.0,
            ),
            (
                "light past PQ's range is clipped to its peak",
                100.0,
                100.0,
                2.0,
                2.0,
            ),
        ];
        for (name, value, peak, headroom, expected) in rows {
            let mapped = tone_map(value, peak, headroom);
            assert!((mapped - expected).abs() < 0.02, "{name}: {mapped}");
        }
    }

    #[test]
    fn tone_map_is_monotonic_and_stays_in_the_headroom() {
        for (peak, headroom) in [(4.93, 1.0), (4.93, 2.0), (49.26, 1.0), (49.26, 8.0)] {
            let mut last = 0.0;
            for i in 0..=1000 {
                let value = peak * i as f32 / 1000.0;
                let mapped = tone_map(value, peak, headroom);
                assert!(
                    mapped >= last - 1e-5,
                    "peak {peak}, headroom {headroom}: {value} fell to {mapped}"
                );
                assert!(
                    mapped <= headroom,
                    "peak {peak}, headroom {headroom}: {value} rose to {mapped}"
                );
                last = mapped;
            }
        }
    }

    #[test]
    fn gain_map_rows() {
        // A 2x2 SDR grey whose gain map boosts the left column fully and the right column not at all.
        let base = image::RgbaImage::from_pixel(2, 2, image::Rgba([188, 188, 188, 255]));
        let map =
            image::RgbImage::from_fn(2, 2, |x, _| image::Rgb([if x == 0 { 255 } else { 0 }; 3]));
        let metadata = GainMapMetadata {
            max_content_boost: [4.0; 3],
            min_content_boost: [1.0; 3],
            gamma: [1.0; 3],
            offset_sdr: [0.0; 3],
            offset_hdr: [0.0; 3],
            hdr_capacity_min: 1.0,
            hdr_capacity_max: 4.0,
        };
        let image = HdrImage::from_gain_map(base, map, metadata);
        let grey = srgb_inv_oetf(188.0 / 255.0);
        // (name, headroom, boosted pixel, plain pixel)
        let rows = [
            ("an SDR window shows the base", 1.0, grey, grey),
            (
                "a 2x window shows half the boost in stops",
                2.0,
                grey * 2.0,
                grey,
            ),
            ("a 4x window shows all of it", 4.0, grey * 4.0, grey),
            (
                "a wider window shows no more than the content",
                16.0,
                grey * 4.0,
                grey,
            ),
        ];
        for (name, headroom, boosted, plain) in rows {
            let pixels = image.render(headroom);
            assert!(
                (pixels[0][0] - boosted).abs() < 1e-3,
                "{name}: {:?}",
                pixels[0]
            );
            assert!(
                (pixels[1][0] - plain).abs() < 1e-3,
                "{name}: {:?}",
                pixels[1]
            );
        }
    }

    #[test]
    fn renditions_rows() {
        let image = HdrImage::from_linear(2, 1, &[[3.0, 3.0, 3.0, 1.0], [0.5, 0.25, 0.0, 0.5]])
            .expect("two pixels");
        // SDR: the 3x highlight rolls off onto white; the dark pixel stays (sRGB-encoded, BGRA).
        let sdr = image.sdr_bgra8();
        assert_eq!(sdr.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(sdr.get_pixel(1, 0).0, [0, 137, 188, 128]);
        // Four times white keeps the highlight: extended sRGB of 3.0 is 1.055 * 3^(1/2.4) - 0.055 ≈ 1.612.
        let texels = image.atlas_rgba16f(HeadroomStep::from_headroom(4.0));
        let red = f16::from_le_bytes([texels[0], texels[1]]).to_f32();
        assert!((red - 1.612).abs() < 0.005, "{red}");
        assert_eq!(
            HdrImage::from_linear(2, 2, &[[0.0; 4]]).map(|_| ()),
            Err(HdrImageError::WrongPixelCount {
                width: 2,
                height: 2,
                pixels: 1
            })
        );
    }
}
