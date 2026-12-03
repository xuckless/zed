use super::*;
use crate::wgpu_renderer::backdrop::{self, Action};
use gpui::material_goldens::{
    GOLDEN_SIZE, check_golden, golden_backdrop, golden_diff, golden_quad_above, golden_rows,
    golden_scene,
};
use gpui::{BackdropMaterial, CornerShape, GpuTier, MaterialTier, PlatformHeadlessRenderer, Scene};

/// The shared golden set: `goldens/material/` in the Parallax repository, which `scripts/patch-test.sh` links
/// beside the scratch crates.
#[cfg(target_os = "linux")]
fn goldens() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../goldens/material")
}

#[cfg(target_os = "linux")]
fn actions(renderer: &WgpuHeadlessRenderer) -> Vec<Action> {
    renderer
        .core
        .backdrops
        .steps
        .iter()
        .map(|step| step.action)
        .collect()
}

/// Every golden row matches the shared golden set, which the Metal and Direct3D 11 renderers are held to as well.
#[cfg(target_os = "linux")]
#[test]
fn backdrop_golden_rows() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let mut failures = Vec::new();
    for (name, scene) in golden_rows() {
        let image = renderer.render_scene_to_image(&scene, GOLDEN_SIZE)?;
        if let Err(failure) = check_golden(&goldens(), name, &image) {
            failures.push(failure);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

/// A surface that can't be copied from draws the frame off screen and blits it on: the same picture.
#[cfg(target_os = "linux")]
#[test]
fn an_indirect_frame_draws_what_a_copied_one_does() -> anyhow::Result<()> {
    let mut copied = WgpuHeadlessRenderer::new()?;
    let mut indirect = WgpuHeadlessRenderer::new()?;
    indirect.copyable = false;
    for (name, scene) in golden_rows() {
        let expected = copied.render_scene_to_image(&scene, GOLDEN_SIZE)?;
        let actual = indirect.render_scene_to_image(&scene, GOLDEN_SIZE)?;
        let diff = golden_diff(&actual, &expected);
        assert!(diff.max_delta_e < 0.5, "{name}: {diff:?}");
    }
    Ok(())
}

/// An opaque quad painted over a pane covers it and leaves nothing of itself in the pane's blur: everywhere
/// outside the quad, the frame is the one without it.
#[cfg(target_os = "linux")]
#[test]
fn an_opaque_quad_above_glass_does_not_bleed() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let backdrop = golden_backdrop(BackdropMaterial::glass(), MaterialTier::Full);
    let above = golden_quad_above();
    let with =
        renderer.render_scene_to_image(&golden_scene(&[], backdrop, &[above]), GOLDEN_SIZE)?;
    let without = renderer.render_scene_to_image(&golden_scene(&[], backdrop, &[]), GOLDEN_SIZE)?;
    let covered = |x: u32, y: u32| {
        above
            .bounds
            .contains(&gpui::point((x as f32).into(), (y as f32).into()))
    };
    for (x, y, pixel) in with.enumerate_pixels() {
        if covered(x, y) {
            continue;
        }
        let expected = without.get_pixel(x, y).0;
        assert!(
            pixel
                .0
                .iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 1),
            "pixel ({x}, {y}) was {:?} beside the quad, {expected:?} without it",
            pixel.0
        );
    }
    assert_pixel(&with, 80, 50, [14, 194, 10, 255]);
    Ok(())
}

/// A batch reuses last frame's pyramid while nothing drawn under its capture changes, and draws the same picture
/// as when it captured.
#[cfg(target_os = "linux")]
#[test]
fn a_pyramid_is_reused_while_nothing_under_it_changes() -> anyhow::Result<()> {
    let backdrop = golden_backdrop(BackdropMaterial::glass(), MaterialTier::Full);
    let under = solid_quad(40.0, 40.0, 4.0, 4.0, gpui::white());
    // The pane's capture ends at x = 30 + 100 + frost 18 + depth 10 = 158; this is past it.
    let beside = solid_quad(159.0, 0.0, 1.0, 1.0, gpui::white());
    // (row name, quads painted under the pane this frame, action of its batch). Frames run in order on one
    // renderer; a frame that reuses draws the pane as the frame before it did.
    let rows: [(&str, &[Quad], Action); 5] = [
        ("the first frame captures", &[], Action::Capture),
        ("an unchanged frame reuses", &[], Action::Reuse),
        (
            "a change under the pane captures",
            &[under],
            Action::Capture,
        ),
        ("the changed frame again reuses", &[under], Action::Reuse),
        (
            "a change past its capture reuses",
            &[under, beside],
            Action::Reuse,
        ),
    ];
    let pane =
        |image: &image::RgbaImage| image::imageops::crop_imm(image, 30, 25, 100, 70).to_image();
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let mut previous: Option<image::RgbaImage> = None;
    for (name, quads_under, expected) in rows {
        let scene = golden_scene(quads_under, backdrop, &[]);
        let image = renderer.render_scene_to_image(&scene, GOLDEN_SIZE)?;
        assert_eq!(actions(&renderer), [expected], "{name}");
        if let (Action::Reuse, Some(previous)) = (expected, &previous) {
            let diff = golden_diff(&pane(&image), &pane(previous));
            assert!(diff.max_delta_e < 0.5, "{name}: {diff:?}");
        }
        previous = Some(image);
    }
    Ok(())
}

/// Records after the first start half way into a 16-byte texel; the second pane of a batch draws as it does alone.
#[cfg(target_os = "linux")]
#[test]
fn every_record_of_a_batch_decodes() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let pane = golden_backdrop(BackdropMaterial::glass(), MaterialTier::Full);
    let mut small = pane;
    small.bounds = Bounds::new(
        gpui::point(4.0.into(), 100.0.into()),
        gpui::size(12.0.into(), 12.0.into()),
    );
    let mut scene = Scene::default();
    for quad in &golden_scene(&[], pane, &[]).quads {
        scene.insert_primitive(*quad);
    }
    scene.insert_primitive(small);
    scene.insert_primitive(pane);
    scene.finish();
    assert_eq!(
        scene
            .batches()
            .filter(|batch| matches!(batch, PrimitiveBatch::Backdrops(range) if range.len() == 2))
            .count(),
        1
    );
    let both = renderer.render_scene_to_image(&scene, GOLDEN_SIZE)?;
    let alone = renderer.render_scene_to_image(&golden_scene(&[], pane, &[]), GOLDEN_SIZE)?;
    let crop =
        |image: &image::RgbaImage| image::imageops::crop_imm(image, 30, 25, 100, 70).to_image();
    let diff = golden_diff(&crop(&both), &crop(&alone));
    assert!(diff.mean_delta_e < 0.5, "{diff:?}");
    Ok(())
}

#[test]
fn backdrop_shaders_are_valid_wgsl() {
    // (name, source, transport needs storage buffers)
    let rows = [
        ("storage", backdrop::STORAGE_SHADERS, true),
        ("webgl", backdrop::WEBGL_SHADERS, false),
    ];
    for (name, source, storage) in rows {
        assert_eq!(source.contains("var<storage"), storage, "{name}");
        validate_wgsl(source, naga::valid::Capabilities::empty());
    }
}

#[test]
fn backdrop_records_are_38_words() {
    // `shaders_material_webgl.wgsl` reads 38 words per backdrop.
    assert_eq!(std::mem::size_of::<gpui::PaintBackdrop>(), 38 * 4);
}

#[test]
fn gpu_tier_rows() {
    use wgpu::{Backend, DeviceType};
    // (name, device type, backend, tier). One row per rule of `gpu_tier`.
    let rows = [
        (
            "a discrete Vulkan GPU",
            DeviceType::DiscreteGpu,
            Backend::Vulkan,
            GpuTier::High,
        ),
        (
            "an integrated Metal GPU",
            DeviceType::IntegratedGpu,
            Backend::Metal,
            GpuTier::High,
        ),
        (
            "WebGPU",
            DeviceType::Other,
            Backend::BrowserWebGpu,
            GpuTier::High,
        ),
        (
            "Direct3D 12",
            DeviceType::DiscreteGpu,
            Backend::Dx12,
            GpuTier::High,
        ),
        (
            "GL and WebGL2",
            DeviceType::IntegratedGpu,
            Backend::Gl,
            GpuTier::Low,
        ),
        (
            "a software Vulkan adapter",
            DeviceType::Cpu,
            Backend::Vulkan,
            GpuTier::Low,
        ),
        (
            "the no-op backend",
            DeviceType::Other,
            Backend::Noop,
            GpuTier::None,
        ),
    ];
    for (name, device_type, backend, expected) in rows {
        assert_eq!(gpu_tier(device_type, backend), expected, "{name}");
    }
}

/// Measures GPU time per 1080p frame with 0, 1 and 10 glass panes, capturing every frame and reusing, and of 40
/// rounded quads over their shadows, per corner shape (docs/material-wgpu.md, "Numbers"). GPU time is the wait from submission to completion, averaged over 120 frames after 20 warm-up frames.
/// Run with `scripts/patch-test.sh backdrop_frame_times --ignored --nocapture`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "a measurement, not a check"]
fn backdrop_frame_times() -> anyhow::Result<()> {
    use std::time::Instant;
    let frame = Size {
        width: DevicePixels(1920),
        height: DevicePixels(1080),
    };
    let panes = |count: usize, corner_shape: CornerShape| -> Vec<gpui::PaintBackdrop> {
        let mut pane = golden_backdrop(BackdropMaterial::glass(), MaterialTier::Full);
        pane.corner_shape = corner_shape;
        pane.content_mask.bounds = Bounds::new(
            gpui::point(0.0.into(), 0.0.into()),
            gpui::size(1920.0.into(), 1080.0.into()),
        );
        match count {
            0 => Vec::new(),
            1 => vec![gpui::PaintBackdrop {
                bounds: Bounds::new(
                    gpui::point(660.0.into(), 340.0.into()),
                    gpui::size(600.0.into(), 400.0.into()),
                ),
                ..pane
            }],
            _ => (0..count)
                .map(|index| gpui::PaintBackdrop {
                    bounds: Bounds::new(
                        gpui::point(
                            (60.0 + (index % 5) as f32 * 370.0).into(),
                            (140.0 + (index / 5) as f32 * 440.0).into(),
                        ),
                        gpui::size(320.0.into(), 360.0.into()),
                    ),
                    ..pane
                })
                .collect(),
        }
    };
    let stripes = |scene: &mut Scene| {
        for stripe in 0..96 {
            let mut color = gpui::red();
            color.h = stripe as f32 / 96.0;
            scene.insert_primitive(solid_quad(stripe as f32 * 20.0, 0.0, 20.0, 1080.0, color));
        }
    };
    // A busy picture: 96 stripes and a moving marker under every pane when the frame must capture.
    let scene = |panes: &[gpui::PaintBackdrop], tick: usize| {
        let mut scene = Scene::default();
        stripes(&mut scene);
        let mut marker = gpui::white();
        marker.l = (tick % 2) as f32;
        for pane in panes {
            scene.insert_primitive(solid_quad(
                pane.bounds.origin.x.0 + 8.0,
                pane.bounds.origin.y.0 + 8.0,
                4.0,
                4.0,
                marker,
            ));
        }
        for pane in panes {
            scene.insert_primitive(*pane);
        }
        scene.finish();
        scene
    };
    // The stripes under 40 half-transparent quads (300 × 220, radius 60, a 3 pixel border), each over its blurred
    // shadow: what a corner shape costs per pixel where it is drawn most.
    let shapes = |corner_shape: CornerShape| {
        let mut scene = Scene::default();
        stripes(&mut scene);
        for index in 0..40 {
            let x = 20.0 + (index % 8) as f32 * 236.0;
            let y = 20.0 + (index / 8) as f32 * 210.0;
            let mut quad = solid_quad(x, y, 300.0, 220.0, gpui::white().opacity(0.6));
            quad.corner_shape = corner_shape;
            quad.corner_radii = gpui::Corners::all(60.0.into());
            quad.border_widths = gpui::Edges::all(3.0.into());
            quad.border_color = gpui::black();
            let shape_bounds = quad.bounds;
            scene.insert_primitive(gpui::Shadow {
                order: 0,
                blur_radius: 8.0.into(),
                bounds: shape_bounds.dilate(24.0.into()),
                corner_radii: gpui::Corners::default(),
                content_mask: quad.content_mask,
                color: gpui::black().opacity(0.4),
                shape_bounds,
                shape_corner_radii: quad.corner_radii,
                inset: false.into(),
                corner_shape,
                pad: 0,
            });
            scene.insert_primitive(quad);
        }
        scene.finish();
        scene
    };
    let mut renderer = WgpuHeadlessRenderer::new()?;
    eprintln!(
        "adapter: {} ({:?})",
        renderer.core.adapter_info.name, renderer.core.adapter_info.backend
    );
    use CornerShape::{Circular, Continuous};
    // (row name, panes, the marker changes every frame so every batch captures, the panes' corner shape)
    let glass = [
        ("no glass", 0, true, Circular),
        ("1 pane, capturing", 1, true, Circular),
        ("1 pane, reusing", 1, false, Circular),
        ("10 panes, capturing", 10, true, Circular),
        ("10 panes, reusing", 10, false, Circular),
        ("10 continuous panes, capturing", 10, true, Continuous),
        ("10 continuous panes, reusing", 10, false, Continuous),
    ]
    .map(|(name, count, capture, corner_shape)| {
        let panes = panes(count, corner_shape);
        (name, [scene(&panes, 0), scene(&panes, 1)], capture)
    });
    // (row name, corner shape)
    let quads = [
        ("40 circular quads and shadows", Circular),
        ("40 continuous quads and shadows", Continuous),
    ]
    .map(|(name, corner_shape)| (name, [shapes(corner_shape), shapes(corner_shape)], false));
    for (name, scenes, capture) in glass.into_iter().chain(quads) {
        let mut gpu = 0.0;
        for frame_index in 0..140 {
            let scene = &scenes[if capture { frame_index % 2 } else { 0 }];
            renderer.render_scene(scene, frame)?;
            let submitted = Instant::now();
            renderer
                .core
                .resources
                .device
                .poll(wgpu::PollType::wait_indefinitely())?;
            if frame_index >= 20 {
                gpu += submitted.elapsed().as_secs_f64();
            }
        }
        eprintln!("{name}: {:.3} ms per frame", gpu / 120.0 * 1000.0);
    }
    Ok(())
}
