use super::*;
use gpui::{
    CustomMaterial, MaterialShaders, MaterialTier, PaintCustomMaterial, PlatformHeadlessRenderer,
    Scene, ShaderId,
};

/// A material that draws params[0] everywhere.
#[cfg(target_os = "linux")]
const FLAT: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return i.params[0];
}
";

#[cfg(target_os = "linux")]
fn custom(x: f32, width: f32, material: CustomMaterial, clip_width: f32) -> PaintCustomMaterial {
    let bounds = Bounds {
        origin: Point {
            x: x.into(),
            y: 0.0.into(),
        },
        size: Size {
            width: width.into(),
            height: 32.0.into(),
        },
    };
    let mut clip = bounds;
    clip.size.width = clip_width.into();
    PaintCustomMaterial {
        order: 0,
        tier: MaterialTier::Full,
        corner_shape: Default::default(),
        bounds,
        content_mask: ContentMask { bounds: clip },
        corner_radii: Corners::all(8.0.into()),
        material,
        time: 0.,
        scale: 1.,
    }
}

/// A custom material draws its shader's colour in its rounded shape, within its clip, at its opacity, and an
/// unknown shader draws its fallback colour: on the headless wgpu renderer (lavapipe in CI).
#[cfg(target_os = "linux")]
#[test]
fn custom_materials_draw_their_shader_or_their_fallback() -> anyhow::Result<()> {
    let mut shaders = MaterialShaders::default();
    let flat = shaders.register(FLAT)?;
    let blue = CustomMaterial::new(flat, gpui::green()).param(0, [0., 0., 1., 1.]);
    let unknown = CustomMaterial::new(ShaderId(7), gpui::green());
    // `gpui::green()` is hsla(1/3, 1, 0.25): half-bright green.
    const GREEN: [u8; 4] = [0, 128, 0, 255];
    const HALF_BLUE_ON_RED: [u8; 4] = [128, 0, 127, 255];
    // (row name, material, clip width, pixel, expected colour). One row per rule.
    let rows: [(&str, CustomMaterial, f32, (u32, u32), [u8; 4]); 6] = [
        (
            "the shader's colour fills the shape",
            blue,
            64.,
            (32, 16),
            BLUE,
        ),
        (
            "outside the bounds the window shows",
            blue,
            64.,
            (2, 16),
            RED,
        ),
        ("a rounded corner is left out", blue, 64., (17, 1), RED),
        ("the clip bounds the material", blue, 24., (44, 16), RED),
        (
            "opacity mixes it with what is behind",
            blue.opacity(0.5),
            64.,
            (32, 16),
            HALF_BLUE_ON_RED,
        ),
        (
            "an unknown shader draws its fallback",
            unknown,
            64.,
            (32, 16),
            GREEN,
        ),
    ];
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for (name, material, clip_width, (x, y), expected) in rows {
        let mut scene = Scene::default();
        scene.material_shaders = shaders.clone();
        scene.insert_primitive(solid_quad(0.0, 0.0, 64.0, 32.0, gpui::red()));
        scene.insert_primitive(custom(16.0, 32.0, material, clip_width));
        scene.finish();
        let image = renderer.render_scene_to_image(&scene, device_size(64, 32))?;
        let actual = image.get_pixel(x, y).0;
        assert!(
            actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3),
            "{name}: pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
        );
    }
    Ok(())
}

/// What is behind the element, `params[0].xy` logical pixels away, as it is.
#[cfg(target_os = "linux")]
const BEHIND: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return vec4<f32>(backdrop(i.local + i.params[0].xy, 0.0), 1.0);
}
";

/// A custom material that reads the backdrop shares the built-in material's capture: it sees what was drawn before
/// it, out to its reach, and the frame around it is untouched.
#[cfg(target_os = "linux")]
#[test]
fn custom_materials_read_the_backdrop() -> anyhow::Result<()> {
    let mut shaders = MaterialShaders::default();
    let behind = shaders.register(BEHIND)?;
    // (row name, offset read, reach, pixel, expected colour). The window is red on the left half, blue on the
    // right; the material covers x 8..24.
    let rows: [(&str, f32, f32, (u32, u32), [u8; 4]); 3] = [
        ("it shows what is behind it", 0., 0., (16, 16), RED),
        ("it reads out to its reach", 24., 24., (16, 16), BLUE),
        ("the frame beside it is untouched", 24., 24., (40, 16), BLUE),
    ];
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for (name, offset, reach, (x, y), expected) in rows {
        let mut scene = Scene::default();
        scene.material_shaders = shaders.clone();
        scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        scene.insert_primitive(solid_quad(32.0, 0.0, 32.0, 32.0, gpui::blue()));
        let material = CustomMaterial::new(behind, gpui::green())
            .param(0, [offset, 0., 0., 0.])
            .reach(reach);
        scene.insert_primitive(custom(8.0, 16.0, material, 16.0));
        scene.finish();
        let image = renderer.render_scene_to_image(&scene, device_size(64, 32))?;
        let actual = image.get_pixel(x, y).0;
        assert!(
            actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3),
            "{name}: pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
        );
    }
    Ok(())
}
