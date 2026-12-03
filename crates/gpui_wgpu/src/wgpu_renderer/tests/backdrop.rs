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
        .regions
        .iter()
        .map(|region| region.action)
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

/// Far-apart panes of a batch capture a rect each; a later batch over an unchanged backdrop draws from an earlier
/// capture; a pyramid serves its region in whichever batch reads it, so batches that trade places capture nothing.
/// Each frame that reuses draws what a fresh renderer draws.
#[cfg(target_os = "linux")]
#[test]
fn regions_reuse_pyramids_across_batches_and_frames() -> anyhow::Result<()> {
    use Action::{Capture, Reuse};
    use follow_up::*;
    // A custom material that reads the backdrop at `custom`, the house glass at `glass`: two reading batches.
    let pair = |custom: (f32, f32), glass: (f32, f32)| {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 1920.0, 1080.0, gpui::red()));
        for stripe in 0..48 {
            scene.insert_primitive(solid_quad(
                stripe as f32 * 40.0,
                0.0,
                20.0,
                1080.0,
                gpui::blue(),
            ));
        }
        let material = reading(&mut scene, pane(custom.0, custom.1, 300.0, 200.0).bounds);
        scene.insert_primitive(material);
        scene.insert_primitive(pane(glass.0, glass.1, 300.0, 200.0));
        scene.finish();
        scene
    };
    let (left, right, beside) = ((100.0, 100.0), (1400.0, 700.0), (440.0, 100.0));
    // (row name, scene, each region's action). Frames run in order on one renderer.
    let rows = [
        (
            "far-apart panes capture a rect each",
            far_apart(0),
            vec![Capture; 10],
        ),
        (
            "an unchanged frame reuses every rect",
            far_apart(0),
            vec![Reuse; 10],
        ),
        (
            "two far-apart reading batches capture",
            pair(left, right),
            vec![Capture, Capture],
        ),
        (
            "the batches trade places and reuse both",
            pair(right, left),
            vec![Reuse, Reuse],
        ),
        (
            "a batch beside an untouched capture joins it",
            pair(left, beside),
            vec![Capture],
        ),
    ];
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for (name, scene, expected) in rows {
        let image = renderer.render_scene_to_image(&scene, FRAME)?;
        assert_eq!(actions(&renderer), expected, "{name}");
        let fresh = WgpuHeadlessRenderer::new()?.render_scene_to_image(&scene, FRAME)?;
        let diff = golden_diff(&image, &fresh);
        assert!(diff.max_delta_e < 0.5, "{name}: {diff:?}");
    }
    Ok(())
}

/// The renderer times its frames on the GPU where the adapter has timestamp queries (patch 0156): a finished
/// frame reports a time, once.
#[cfg(target_os = "linux")]
#[test]
fn a_finished_frame_reports_its_gpu_time() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    if renderer.core.gpu_timer.is_none() {
        eprintln!(
            "no timestamp queries on {}",
            renderer.core.adapter_info.name
        );
        return Ok(());
    }
    let take = |renderer: &WgpuHeadlessRenderer| {
        renderer
            .core
            .gpu_timer
            .as_ref()
            .and_then(|timer| timer.take())
    };
    renderer.render_scene(&follow_up::far_apart(0), follow_up::FRAME)?;
    renderer
        .core
        .resources
        .device
        .poll(wgpu::PollType::wait_indefinitely())?;
    let time = take(&renderer);
    assert!(time.is_some_and(|time| !time.is_zero()), "{time:?}");
    assert_eq!(take(&renderer), None, "a frame is reported once");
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
fn backdrop_records_are_62_words() {
    // `shaders_material.wgsl` reads 62 words per backdrop (`BACKDROP_WORDS`).
    assert_eq!(std::mem::size_of::<gpui::PaintBackdrop>(), 62 * 4);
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

/// Measures GPU time per 1080p frame with 0, 1, 4 and 10 glass panes, and 4 in one group (patch 0158), capturing every
/// frame and reusing, and of 40 rounded quads over their shadows, per corner shape (docs/material-wgpu.md,
/// "Numbers"). GPU time is the wait from submission to completion, averaged over 120 frames after 20 warm-up frames.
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
    let panes = |count: usize, corner_shape: CornerShape, merge: Option<f32>| -> Vec<gpui::PaintBackdrop> {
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
                    group: merge.map_or(gpui::BackdropGroup::NONE, |merge| {
                        gpui::BackdropGroup::new(
                            Bounds::new(
                                gpui::point(60.0.into(), 140.0.into()),
                                gpui::size(1800.0.into(), 800.0.into()),
                            ),
                            merge.into(),
                        )
                    }),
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
    // (row name, panes, the marker changes every frame so every batch captures, the panes' corner shape, the merge
    // of their group)
    let glass = [
        ("no glass", 0, true, Circular, None),
        ("1 pane, capturing", 1, true, Circular, None),
        ("1 pane, reusing", 1, false, Circular, None),
        ("4 panes, capturing", 4, true, Circular, None),
        ("4 panes, reusing", 4, false, Circular, None),
        ("4 panes in a group, capturing", 4, true, Circular, Some(24.0)),
        ("4 panes in a group, reusing", 4, false, Circular, Some(24.0)),
        ("10 panes, capturing", 10, true, Circular, None),
        ("10 panes, reusing", 10, false, Circular, None),
        ("10 continuous panes, capturing", 10, true, Continuous, None),
        ("10 continuous panes, reusing", 10, false, Continuous, None),
    ]
    .map(|(name, count, capture, corner_shape, merge)| {
        let panes = panes(count, corner_shape, merge);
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

/// 1080p scenes for patch 0156's measurements: stripes, a marker under every pane (it moves every frame when
/// `tick` changes, so every capture must be redone), then the panes.
#[cfg(target_os = "linux")]
mod follow_up {
    use super::*;

    pub const FRAME: Size<DevicePixels> = Size {
        width: DevicePixels(1920),
        height: DevicePixels(1080),
    };

    pub fn pane(x: f32, y: f32, width: f32, height: f32) -> gpui::PaintBackdrop {
        let mut pane = golden_backdrop(BackdropMaterial::glass(), MaterialTier::Full);
        pane.bounds = Bounds::new(
            gpui::point(x.into(), y.into()),
            gpui::size(width.into(), height.into()),
        );
        pane.content_mask.bounds = Bounds::new(
            gpui::point(0.0.into(), 0.0.into()),
            gpui::size(1920.0.into(), 1080.0.into()),
        );
        pane
    }

    fn stripes(scene: &mut Scene, tick: usize, panes: &[gpui::PaintBackdrop]) {
        for stripe in 0..96 {
            let mut color = gpui::red();
            color.h = stripe as f32 / 96.0;
            scene.insert_primitive(solid_quad(stripe as f32 * 20.0, 0.0, 20.0, 1080.0, color));
        }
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
    }

    /// Ten small panes spread over the frame, one batch: their union is nearly the whole frame.
    pub fn far_apart(tick: usize) -> Scene {
        let panes: Vec<_> = (0..10)
            .map(|index| {
                pane(
                    40.0 + (index % 5) as f32 * 420.0,
                    60.0 + (index / 5) as f32 * 840.0,
                    180.0,
                    120.0,
                )
            })
            .collect();
        let mut scene = Scene::default();
        stripes(&mut scene, tick, &panes);
        for pane in &panes {
            scene.insert_primitive(*pane);
        }
        scene.finish();
        scene
    }

    /// A custom material that reads the backdrop as the house glass does: 18 px of frost, 28 px of reach.
    pub fn reading(scene: &mut Scene, bounds: Bounds<ScaledPixels>) -> gpui::PaintCustomMaterial {
        let shader = scene
            .material_shaders
            .register(
                "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return vec4<f32>(backdrop(i.local, 18.), 1.);
}
",
            )
            .expect("a valid shader");
        gpui::PaintCustomMaterial {
            order: 0,
            tier: MaterialTier::Full,
            corner_shape: Default::default(),
            bounds,
            content_mask: gpui::ContentMask {
                bounds: Bounds::new(
                    gpui::point(0.0.into(), 0.0.into()),
                    gpui::size(1920.0.into(), 1080.0.into()),
                ),
            },
            corner_radii: gpui::Corners::all(16.0.into()),
            material: gpui::CustomMaterial::new(shader, gpui::black()).reach(28.),
            time: 0.,
            scale: 1.,
        }
    }

    /// A 5 × 2 checkerboard of panes 40 px apart (both reach 28 px): custom materials that read the backdrop and
    /// house glass, the same order in the scene, so two reading batches. Nothing is drawn under a glass pane
    /// between them.
    pub fn two_batches(tick: usize) -> Scene {
        let at = |index: usize| {
            let (column, row) = (index % 5, index / 5);
            pane(
                100.0 + column as f32 * 340.0,
                300.0 + row as f32 * 240.0,
                300.0,
                200.0,
            )
        };
        let panes: Vec<_> = (0..10).map(at).collect();
        let mut scene = Scene::default();
        stripes(&mut scene, tick, &panes);
        let custom = |index: &usize| (index % 5 + index / 5).is_multiple_of(2);
        for index in (0..10).filter(custom) {
            let material = reading(&mut scene, panes[index].bounds);
            scene.insert_primitive(material);
        }
        for index in (0..10).filter(|index| !custom(index)) {
            scene.insert_primitive(panes[index]);
        }
        scene.finish();
        scene
    }

    /// GPU time per frame over `frames` frames cycling through `scenes`: the wait from submission to completion,
    /// mean after 20 warm-up frames.
    pub fn frame_ms(
        renderer: &mut WgpuHeadlessRenderer,
        scenes: &[Scene],
        frames: usize,
    ) -> anyhow::Result<f64> {
        let mut gpu = 0.0;
        for frame_index in 0..frames + 20 {
            renderer.render_scene(&scenes[frame_index % scenes.len()], FRAME)?;
            let submitted = std::time::Instant::now();
            renderer
                .core
                .resources
                .device
                .poll(wgpu::PollType::wait_indefinitely())?;
            if frame_index >= 20 {
                gpu += submitted.elapsed().as_secs_f64();
            }
        }
        Ok(gpu / frames as f64 * 1000.0)
    }
}

/// Patch 0156's measurements: 10 far-apart panes and two batches over one backdrop, capturing every frame and
/// reusing (docs/material-cache.md, "Numbers"). Run with `scripts/patch-test.sh backdrop_follow_up_times
/// --ignored --nocapture`; `VK_ICD_FILENAMES` picks lavapipe.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "a measurement, not a check"]
fn backdrop_follow_up_times() -> anyhow::Result<()> {
    use follow_up::*;
    let mut renderer = WgpuHeadlessRenderer::new()?;
    eprintln!(
        "adapter: {} ({:?})",
        renderer.core.adapter_info.name, renderer.core.adapter_info.backend
    );
    // (row name, scene, the marker moves so every capture is redone)
    let rows: [(&str, fn(usize) -> Scene, bool); 4] = [
        ("10 far-apart panes, capturing", far_apart, true),
        ("10 far-apart panes, reusing", far_apart, false),
        (
            "two batches over one backdrop, capturing",
            two_batches,
            true,
        ),
        ("two batches over one backdrop, reusing", two_batches, false),
    ];
    for (name, scene, capture) in rows {
        let scenes = match capture {
            true => vec![scene(0), scene(1)],
            false => vec![scene(0)],
        };
        let reading_batches = scenes[0]
            .batches()
            .filter(|batch| gpui::backdrop_plan::reads(&scenes[0], batch))
            .count();
        let ms = frame_ms(&mut renderer, &scenes, 120)?;
        eprintln!("{name} ({reading_batches} reading batches): {ms:.3} ms per frame");
    }
    Ok(())
}

/// The frame-time governor (patch 0156) on a load: a 2560 × 1600 frame of 20 large panes of heavy glass (54 px of
/// frost, as at scale 3), capturing every frame, drawn at the tier the governor allows and timed by the renderer's
/// own GPU timer. Prints each window's tier and mean GPU time. Run with `VK_ICD_FILENAMES` set to lavapipe:
/// `scripts/patch-test.sh governor_steps_under_load --ignored --nocapture`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "a measurement, not a check"]
fn governor_steps_under_load() -> anyhow::Result<()> {
    use std::time::Duration;
    let frame = Size {
        width: DevicePixels(2560),
        height: DevicePixels(1600),
    };
    let scene = |tick: usize, tier: MaterialTier| {
        let mut scene = Scene::default();
        for stripe in 0..128 {
            let mut color = gpui::red();
            color.h = (stripe + tick) as f32 % 128.0 / 128.0;
            scene.insert_primitive(solid_quad(stripe as f32 * 20.0, 0.0, 20.0, 1600.0, color));
        }
        for index in 0..20 {
            let mut pane = follow_up::pane(
                40.0 + (index % 5) as f32 * 500.0,
                40.0 + (index / 5) as f32 * 390.0,
                460.0,
                350.0,
            );
            pane.material = BackdropMaterial::glass().frost(54.0).depth(30.0);
            pane.content_mask.bounds.size = gpui::size(2560.0.into(), 1600.0.into());
            pane.tier = tier;
            scene.insert_primitive(pane);
        }
        scene.finish();
        scene
    };
    let mut renderer = WgpuHeadlessRenderer::new()?;
    eprintln!(
        "adapter: {} (GPU timer: {})",
        renderer.core.adapter_info.name,
        renderer.core.gpu_timer.is_some()
    );
    let mut governor = gpui::MaterialGovernor::new();
    let mut window = (governor.ceiling(), Duration::ZERO, 0u32);
    for tick in 0..20 * gpui::GOVERNOR_WINDOW as usize {
        let ceiling = governor.ceiling();
        renderer.render_scene(&scene(tick, ceiling), frame)?;
        let submitted = std::time::Instant::now();
        renderer
            .core
            .resources
            .device
            .poll(wgpu::PollType::wait_indefinitely())?;
        let waited = submitted.elapsed();
        let gpu_time = renderer
            .core
            .gpu_timer
            .as_ref()
            .and_then(|timer| timer.take())
            .unwrap_or(waited);
        governor.record(gpu_time);
        window = (window.0, window.1 + gpu_time, window.2 + 1);
        if window.2 == gpui::GOVERNOR_WINDOW {
            eprintln!(
                "frames {:>4}: {:?}, mean {:.2} ms → {:?}",
                tick + 1,
                window.0,
                (window.1 / window.2).as_secs_f64() * 1000.0,
                governor.ceiling()
            );
            window = (governor.ceiling(), Duration::ZERO, 0);
        }
    }
    Ok(())
}
