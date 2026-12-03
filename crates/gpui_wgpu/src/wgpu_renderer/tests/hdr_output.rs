use super::*;
use gpui::{Background, Scene};

/// A fill's brightness reaches a float target past white and clamps on an 8-bit one (patch 0161). Read back as
/// floats from the centre of one white quad; SDR goldens stay as they were, since brightness 1 is a no-op.
#[cfg(target_os = "linux")]
#[test]
fn brightness_reads_past_white_on_float_targets() -> anyhow::Result<()> {
    // Brightness 2 is encoded with the sRGB curve as 1.353; a linear surface decodes that back to exactly 2.
    // (row name, output, fill brightness, fill lightness, red channel read back (low, high)). Add a row per rule.
    let rows = [
        (
            "SDR clamps brightness 2 at white",
            SurfaceOutput::Standard,
            2.0,
            1.0,
            (1.0, 1.0),
        ),
        (
            "SDR draws brightness 1 as white",
            SurfaceOutput::Standard,
            1.0,
            1.0,
            (1.0, 1.0),
        ),
        (
            "extended sRGB keeps brightness 2 encoded past white",
            SurfaceOutput::ExtendedSrgb,
            2.0,
            1.0,
            (1.348, 1.358),
        ),
        (
            "extended sRGB draws brightness 1 as white",
            SurfaceOutput::ExtendedSrgb,
            1.0,
            1.0,
            (1.0, 1.0),
        ),
        (
            "scRGB decodes brightness 2 to twice white",
            SurfaceOutput::ExtendedLinear,
            2.0,
            1.0,
            (1.99, 2.01),
        ),
        (
            "scRGB decodes white to 1",
            SurfaceOutput::ExtendedLinear,
            1.0,
            1.0,
            (0.999, 1.001),
        ),
        (
            "scRGB decodes mid grey to its linear light",
            SurfaceOutput::ExtendedLinear,
            1.0,
            0.5,
            (0.212, 0.216),
        ),
    ];
    for (name, output, brightness, lightness, (low, high)) in rows {
        let mut renderer = WgpuHeadlessRenderer::for_output(output)?;
        let mut scene = Scene::default();
        let mut quad = solid_quad(0.0, 0.0, 8.0, 8.0, gpui::hsla(0.0, 0.0, lightness, 1.0));
        quad.background =
            Background::from(gpui::hsla(0.0, 0.0, lightness, 1.0)).brightness(brightness);
        scene.insert_primitive(quad);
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

#[test]
fn half_floats_decode() {
    // (row name, half bits, value)
    let rows = [
        ("one", 0x3c00, 1.0),
        ("two", 0x4000, 2.0),
        ("minus one and a half", 0xbe00, -1.5),
        ("the smallest subnormal", 0x0001, 2f32.powi(-24)),
        ("zero", 0x0000, 0.0),
        ("infinity", 0x7c00, f32::INFINITY),
    ];
    for (name, bits, expected) in rows {
        assert_eq!(f16_to_f32(bits), expected, "{name}");
    }
}
