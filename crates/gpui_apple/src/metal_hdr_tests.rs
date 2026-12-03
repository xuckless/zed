use super::*;
use gpui::{
    Background, Bounds, ContentMask, Corners, DevicePixels, DynamicRange, Quad, ScaledPixels,
    Scene, hsla, linear_color_stop, linear_gradient, point, size, white,
};

#[test]
fn surface_rows() {
    use ColourSpace::*;
    // (name, range, Display P3, pixel format, colour space, extended)
    let rows = [
        (
            "standard",
            DynamicRange::Standard,
            false,
            MTLPixelFormat::BGRA8Unorm,
            None,
            false,
        ),
        (
            "standard in Display P3",
            DynamicRange::Standard,
            true,
            MTLPixelFormat::BGRA8Unorm,
            Some(DisplayP3),
            false,
        ),
        (
            "high",
            DynamicRange::High,
            false,
            MTLPixelFormat::RGBA16Float,
            Some(ExtendedSrgb),
            true,
        ),
        (
            "high in Display P3",
            DynamicRange::High,
            true,
            MTLPixelFormat::RGBA16Float,
            Some(ExtendedDisplayP3),
            true,
        ),
    ];
    for (name, range, display_p3, pixel_format, colour_space, extended) in rows {
        let surface = surface(range, display_p3);
        assert_eq!(
            (
                surface.pixel_format,
                surface.colour_space,
                surface.extended()
            ),
            (pixel_format, colour_space, extended),
            "{name}"
        );
    }
}

#[test]
fn f16_rows() {
    // (name, bits, value)
    let rows = [
        ("zero", 0x0000, 0.),
        ("one", 0x3c00, 1.),
        ("two", 0x4000, 2.),
        ("a half", 0x3800, 0.5),
        ("minus one", 0xbc00, -1.),
        ("the smallest subnormal", 0x0001, 2f32.powi(-24)),
        ("infinity", 0x7c00, f32::INFINITY),
    ];
    for (name, bits, value) in rows {
        assert_eq!(f16_to_f32(bits), value, "{name}");
    }
}

const SIZE: i32 = 16;

/// The red channel at the centre of a frame filled by `fill`, read back as the surface holds it: a float surface's
/// value, or an SDR surface's byte over 255.
fn red_at_centre(range: DynamicRange, fill: Background, corner: f32) -> f32 {
    let bounds = Bounds::new(
        point(ScaledPixels(0.), ScaledPixels(0.)),
        size(ScaledPixels(SIZE as f32), ScaledPixels(SIZE as f32)),
    );
    let mut scene = Scene::default();
    scene.insert_primitive(Quad {
        bounds,
        content_mask: ContentMask { bounds },
        background: fill,
        corner_radii: Corners::all(ScaledPixels(corner)),
        ..Quad::default()
    });
    scene.finish();
    let mut renderer =
        MetalRenderer::new_headless_with_range(Default::default(), range).expect("a Metal device");
    let frame = size(DevicePixels(SIZE), DevicePixels(SIZE));
    let centre = (SIZE / 2 * SIZE + SIZE / 2) as usize;
    match range {
        DynamicRange::Standard => {
            let image = renderer
                .render_scene_to_image(&scene, frame)
                .expect("rendered");
            image.get_pixel(SIZE as u32 / 2, SIZE as u32 / 2).0[0] as f32 / 255.
        }
        DynamicRange::High => renderer
            .render_scene_to_rgba_f32(&scene, frame)
            .expect("rendered")[centre][0],
    }
}

/// A fill's brightness on each surface: above 1 survives a float surface (sRGB encoded: 2× light is 1.353),
/// clamps at white on SDR, and brightness 1 draws the same on both.
#[test]
fn brightness_rows() {
    let bright_white = |brightness| Background::from(white()).brightness(brightness);
    // The sRGB curve above its linear toe, which every brightness here is past.
    let encoded = |brightness: f32| 1.055 * brightness.powf(1. / 2.4) - 0.055;
    let grey = Background::from(hsla(0., 0., 0.5, 1.));
    let gradient = linear_gradient(
        90.,
        linear_color_stop(white(), 0.),
        linear_color_stop(white(), 1.),
    )
    .brightness(2.);
    // (name, range, fill, corner radius (0 = the opaque pass, else the quad pass), red read back)
    let rows = [
        (
            "brightness 2 on a float surface",
            DynamicRange::High,
            bright_white(2.),
            0.,
            encoded(2.),
        ),
        (
            "brightness 4 on a float surface",
            DynamicRange::High,
            bright_white(4.),
            0.,
            encoded(4.),
        ),
        (
            "brightness 2, rounded, on a float surface",
            DynamicRange::High,
            bright_white(2.),
            4.,
            encoded(2.),
        ),
        (
            "a gradient at brightness 2 on a float surface",
            DynamicRange::High,
            gradient,
            0.,
            encoded(2.),
        ),
        (
            "brightness 2 on SDR clamps at white",
            DynamicRange::Standard,
            bright_white(2.),
            0.,
            1.,
        ),
        (
            "brightness 2, rounded, on SDR clamps at white",
            DynamicRange::Standard,
            bright_white(2.),
            4.,
            1.,
        ),
        (
            "white on a float surface is 1",
            DynamicRange::High,
            bright_white(1.),
            0.,
            1.,
        ),
        ("grey on a float surface", DynamicRange::High, grey, 0., 0.5),
        ("grey on SDR", DynamicRange::Standard, grey, 0., 0.5),
        (
            "brightness 0.25 dims",
            DynamicRange::High,
            bright_white(0.25),
            0.,
            encoded(0.25),
        ),
    ];
    for (name, range, fill, corner, expected) in rows {
        let red = red_at_centre(range, fill, corner);
        println!("{name}: {red}");
        // 0.015: a gradient dithers its alpha by up to 1.5/255, which scales 1.35 by as much.
        assert!(
            (red - expected).abs() <= 0.015,
            "{name}: read {red}, expected {expected}"
        );
    }
}

/// An HDR image (three times SDR white) painted on a window with headroom 4 on an EDR display: a float surface
/// draws it from an `Rgba16Float` tile past white (extended sRGB 1.612), an SDR one from the 8-bit rendition, tone
/// mapped onto white (patch 0162).
#[test]
fn hdr_tile_rows() {
    use gpui::{
        AtlasKey, AtlasTextureKind, HdrImage, HeadroomStep, PlatformAtlas, PolychromeSprite,
        RenderImage, RenderImageParams,
    };
    let image = RenderImage::from_hdr(
        // As big as the sprite, so the centre texel is read unfiltered.
        HdrImage::from_linear(16, 16, &[[3.0, 3.0, 3.0, 1.0]; 256]).expect("16 x 16 pixels"),
    );
    // (name, range, atlas texture kind, red read back)
    let rows = [
        (
            "an SDR window",
            DynamicRange::Standard,
            AtlasTextureKind::Polychrome,
            1.0,
        ),
        (
            "an HDR window",
            DynamicRange::High,
            AtlasTextureKind::PolychromeHdr,
            1.612,
        ),
    ];
    for (name, range, kind, expected) in rows {
        let mut renderer =
            MetalRenderer::new_headless_with_range(Default::default(), range).expect("a Metal device");
        let headroom = HeadroomStep::from_headroom(range.headroom(4.0));
        let key = AtlasKey::Image(RenderImageParams {
            image_id: image.id,
            frame_index: 0,
            headroom,
        });
        let tile = renderer
            .sprite_atlas()
            .get_or_insert_with(key, &mut || {
                Ok(Some((
                    image.size(0),
                    image.tile_bytes(0, headroom).expect("frame 0"),
                )))
            })
            .expect("inserted")
            .expect("a tile");
        assert_eq!(tile.texture_id.kind, kind, "{name}");
        let bounds = Bounds::new(
            point(ScaledPixels(0.), ScaledPixels(0.)),
            size(ScaledPixels(SIZE as f32), ScaledPixels(SIZE as f32)),
        );
        let mut scene = Scene::default();
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile,
            grayscale: false.into(),
            opacity: 1.,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
        });
        scene.finish();
        let frame = size(DevicePixels(SIZE), DevicePixels(SIZE));
        let red = match range {
            DynamicRange::Standard => {
                let image = renderer
                    .render_scene_to_image(&scene, frame)
                    .expect("rendered");
                image.get_pixel(SIZE as u32 / 2, SIZE as u32 / 2).0[0] as f32 / 255.
            }
            DynamicRange::High => {
                let centre = (SIZE / 2 * SIZE + SIZE / 2) as usize;
                renderer
                    .render_scene_to_rgba_f32(&scene, frame)
                    .expect("rendered")[centre][0]
            }
        };
        println!("{name}: {red}");
        assert!(
            (red - expected).abs() <= 0.005,
            "{name}: read {red}, expected {expected}"
        );
    }
}
