// The headless float targets these rows read back are tested on Linux, as the other renderer rows.
#![cfg(target_os = "linux")]

use super::*;
use gpui::{AtlasKey, AtlasTextureKind, HdrImage, HeadroomStep, RenderImage, RenderImageParams};

/// An HDR image (three times SDR white) painted on a window with headroom 4: a float target draws it from an
/// `Rgba16Float` tile past white, an 8-bit one from its SDR rendition, tone mapped onto white (patch 0162).
#[test]
fn hdr_image_reads_past_white_on_float_targets() -> anyhow::Result<()> {
    // As big as the sprite, so the centre texel is read unfiltered.
    let image = RenderImage::from_hdr(HdrImage::from_linear(8, 8, &[[3.0, 3.0, 3.0, 1.0]; 64])?);
    // Extended sRGB of 3.0 is 1.612; a linear (scRGB) target decodes it back to 3.0.
    // (row name, output, window headroom, atlas texture kind, red read back (low, high)). Add a row per output.
    let rows = [
        (
            "SDR draws the rendition tone mapped onto white",
            SurfaceOutput::Standard,
            1.0,
            AtlasTextureKind::Polychrome,
            (1.0, 1.0),
        ),
        (
            "extended sRGB keeps the highlight encoded past white",
            SurfaceOutput::ExtendedSrgb,
            4.0,
            AtlasTextureKind::PolychromeHdr,
            (1.607, 1.617),
        ),
        (
            "scRGB decodes the highlight to three times white",
            SurfaceOutput::ExtendedLinear,
            4.0,
            AtlasTextureKind::PolychromeHdr,
            (2.97, 3.03),
        ),
    ];
    for (name, output, headroom, kind, (low, high)) in rows {
        let mut renderer = WgpuHeadlessRenderer::for_output(output)?;
        let headroom = HeadroomStep::from_headroom(headroom);
        let key = AtlasKey::Image(RenderImageParams {
            image_id: image.id,
            frame_index: 0,
            headroom,
        });
        let tile = gpui::PlatformAtlas::get_or_insert_with(
            renderer.core.atlas.as_ref(),
            key,
            &mut || {
                Ok(Some((
                    image.size(0),
                    image.tile_bytes(0, headroom).expect("frame 0"),
                )))
            },
        )?
        .expect("a tile");
        assert_eq!(tile.texture_id.kind, kind, "{name}");
        let bounds = gpui::Bounds::new(
            gpui::point(gpui::ScaledPixels(0.0), gpui::ScaledPixels(0.0)),
            gpui::size(gpui::ScaledPixels(8.0), gpui::ScaledPixels(8.0)),
        );
        let mut scene = Scene::default();
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile,
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
        });
        scene.finish();
        let pixels = renderer.render_scene_to_rgba_f32(&scene, device_size(8, 8))?;
        let red = pixels[4 * 8 + 4][0];
        assert!(
            (low..=high).contains(&red),
            "{name}: red read back {red}, expected {low}..={high}"
        );
    }
    Ok(())
}
