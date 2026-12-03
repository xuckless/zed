//! Backdrop rows drawn by the real renderer into an offscreen composition swap chain (never presented, no window) on
//! the machine's first Direct3D 11 adapter: WARP ("Microsoft Basic Render Driver") on CI's runners. Run with
//! `cargo test -p parallax-gpui-windows --features test-support --lib directx_backdrop`, with the repository's
//! `goldens/` copied beside the fork crates (docs/material-directx.md).

use super::*;
// The glob above brings in gpui's own `test` attribute, which expands into this one.
use core::prelude::v1::test;
use gpui::material_goldens::{GOLDEN_SIZE, check_golden, golden_backdrop, golden_scene};
use gpui::{
    BackdropMaterial, Background, ContentMask, CornerShape, Corners, Edges, MaterialTier, Quad,
    point, size,
};

const RED: Hsla = hsla(0., 1., 0.5, 1.);
const YELLOW: Hsla = hsla(1. / 6., 1., 0.5, 1.);
const GREEN: Hsla = hsla(1. / 3., 1., 0.5, 1.);
const BLUE: Hsla = hsla(2. / 3., 1., 0.5, 1.);

pub(in crate::directx_renderer) fn renderer(target: [u32; 2]) -> Result<DirectXRenderer> {
    let directx_devices = DirectXDevices::new()?;
    let devices = DirectXRendererDevices::new(&directx_devices, false)?;
    let atlas = Arc::new(DirectXAtlas::new(&devices.device, &devices.device_context));
    // A composition swap chain needs no window, and this one is never presented.
    let output = hdr_plan::Output::Standard;
    let resources =
        DirectXResources::new(&devices, target[0], target[1], HWND::default(), false, output)?;
    let globals = DirectXGlobalElements::new(&devices.device)?;
    let pipelines = DirectXRenderPipelines::new(&devices.device, hdr_output::format(output))?;
    Ok(DirectXRenderer {
        hwnd: HWND::default(),
        atlas,
        devices: Some(devices),
        resources: Some(resources),
        globals,
        pipelines,
        direct_composition: None,
        native_views: NativeViews::default(),
        font_info: DirectXRenderer::get_font_info(),
        width: target[0],
        height: target[1],
        output,
        display: std::cell::Cell::new(None),
        skip_draws: false,
    })
}

fn golden_renderer() -> Result<DirectXRenderer> {
    renderer([GOLDEN_SIZE.width.0 as u32, GOLDEN_SIZE.height.0 as u32])
}

/// The shared golden set, `goldens/material/` in the Parallax repository, copied beside the fork crates.
fn goldens() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../goldens/material")
}

pub(in crate::directx_renderer) fn bounds(rect: [f32; 4]) -> Bounds<ScaledPixels> {
    Bounds::new(
        point(ScaledPixels(rect[0]), ScaledPixels(rect[1])),
        size(ScaledPixels(rect[2]), ScaledPixels(rect[3])),
    )
}

fn whole_target(target: [u32; 2]) -> ContentMask<ScaledPixels> {
    ContentMask {
        bounds: bounds([0., 0., target[0] as f32, target[1] as f32]),
    }
}

pub(in crate::directx_renderer) fn quad(rect: [f32; 4], color: Hsla, target: [u32; 2]) -> Quad {
    Quad {
        bounds: bounds(rect),
        content_mask: whole_target(target),
        background: Background::from(color),
        border_widths: Edges::default(),
        ..Quad::default()
    }
}

fn glass(rect: [f32; 4], material: BackdropMaterial, target: [u32; 2]) -> PaintBackdrop {
    PaintBackdrop {
        order: 0,
        tier: MaterialTier::Full,
        corner_shape: CornerShape::Circular,
        bounds: bounds(rect),
        content_mask: whole_target(target),
        corner_radii: Corners::all(ScaledPixels(16.)),
        material,
        group: gpui::BackdropGroup::NONE,
    }
}

/// Vertical stripes of red, blue, yellow and green, 8 px each, over the whole target.
fn stripes(scene: &mut Scene, target: [u32; 2]) {
    for (index, x) in (0..target[0]).step_by(8).enumerate() {
        let color = [RED, BLUE, YELLOW, GREEN][index % 4];
        scene.insert_primitive(quad([x as f32, 0., 8., target[1] as f32], color, target));
    }
}

/// Every row of the golden set every renderer is held to (patch 0151's `material_goldens`).
#[test]
fn backdrop_golden_rows() -> Result<()> {
    let mut renderer = golden_renderer()?;
    let mut failures = Vec::new();
    for (name, scene) in gpui::material_goldens::golden_rows() {
        let image = renderer.render_to_image(&scene, WindowBackgroundAppearance::Opaque)?;
        match check_golden(&goldens(), name, &image) {
            Ok(diff) => println!("golden {name}: {diff:?}"),
            Err(failure) => failures.push(failure),
        }
    }
    anyhow::ensure!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

/// The Windows 11 acrylic recipe as a parameter row of the same material. Values from microsoft-ui-xaml @ d953343
/// (MIT, third_party/winui): AcrylicInAppFillColorDefaultBrush (light): TintColor #FCFCFC, TintOpacity 0,
/// TintLuminosityOpacity 0.85, FallbackColor #F9F9F9; AcrylicBrush.h's blur radius 30.
#[test]
fn an_acrylic_row_lightens_the_backdrop_and_keeps_its_hue() -> Result<()> {
    let acrylic = BackdropMaterial::frosted(30.)
        .grain(0.)
        .milk(0.)
        .luminosity(0.85)
        .tint(hsla(0., 0., 252. / 255., 1.))
        .fallback(hsla(0., 0., 249. / 255., 1.));
    let mut renderer = golden_renderer()?;
    let plain = renderer.render_to_image(
        &golden_scene(
            &[],
            golden_backdrop(acrylic.opacity(0.), MaterialTier::Full),
            &[],
        ),
        WindowBackgroundAppearance::Opaque,
    )?;
    let image = renderer.render_to_image(
        &golden_scene(&[], golden_backdrop(acrylic, MaterialTier::Full), &[]),
        WindowBackgroundAppearance::Opaque,
    )?;
    let luma = |[r, g, b, _]: [u8; 4]| 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    // Over the stripes, inside the pane: (name, holds).
    let [r, g, b, _] = image.get_pixel(80, 35).0;
    let rows = [
        (
            "lighter than what is behind",
            luma(image.get_pixel(80, 35).0) > luma(plain.get_pixel(80, 35).0),
        ),
        (
            "near the tint's lightness",
            luma(image.get_pixel(80, 35).0) > 200.,
        ),
        (
            "not grey: some hue stays",
            r.max(g).max(b) - r.min(g).min(b) > 4,
        ),
    ];
    for (name, holds) in rows {
        anyhow::ensure!(holds, "{name}");
    }
    Ok(())
}

#[test]
fn an_unchanged_backdrop_reuses_its_pyramid() -> Result<()> {
    const SIZE: [u32; 2] = [256, 160];
    let mut renderer = renderer(SIZE)?;
    let scene_with = |first_stripe: Hsla| {
        let mut scene = Scene::default();
        stripes(&mut scene, SIZE);
        scene.insert_primitive(quad([64., 40., 8., 80.], first_stripe, SIZE));
        scene.insert_primitive(glass(
            [64., 40., 128., 80.],
            BackdropMaterial::glass(),
            SIZE,
        ));
        scene.finish();
        scene
    };
    let actions = |renderer: &DirectXRenderer| -> Vec<Action> {
        let regions = &renderer.pipelines.backdrops.regions;
        regions.iter().map(|region| region.action).collect()
    };
    let first = renderer.render_to_image(&scene_with(RED), WindowBackgroundAppearance::Opaque)?;
    let first_actions = actions(&renderer);
    let again = renderer.render_to_image(&scene_with(RED), WindowBackgroundAppearance::Opaque)?;
    let again_actions = actions(&renderer);
    renderer.render_to_image(&scene_with(GREEN), WindowBackgroundAppearance::Opaque)?;
    let changed_actions = actions(&renderer);
    // (name, holds).
    let rows = [
        (
            "the first frame builds a pyramid",
            first_actions == [Action::Capture],
        ),
        ("the same scene reuses it", again_actions == [Action::Reuse]),
        ("and draws the same", again == first),
        (
            "a change behind the glass builds again",
            changed_actions == [Action::Capture],
        ),
    ];
    for (name, holds) in rows {
        anyhow::ensure!(holds, "{name}");
    }
    Ok(())
}

/// Patch 0156's plan on Direct3D 11, as wgpu's and Metal's `regions_reuse_pyramids_across_batches_and_frames`:
/// far-apart panes of a batch capture a rect each and reuse them all in an unchanged frame, which draws the same.
#[test]
fn far_apart_panes_capture_a_rect_each_and_reuse_them() -> Result<()> {
    const SIZE: [u32; 2] = [1280, 960];
    let mut renderer = renderer(SIZE)?;
    let mut scene = Scene::default();
    stripes(&mut scene, SIZE);
    for [x, y] in [[20., 20.], [1160., 20.], [20., 880.], [1160., 880.]] {
        scene.insert_primitive(glass([x, y, 100., 60.], BackdropMaterial::glass(), SIZE));
    }
    scene.finish();
    let actions = |renderer: &DirectXRenderer| -> Vec<Action> {
        let regions = &renderer.pipelines.backdrops.regions;
        regions.iter().map(|region| region.action).collect()
    };
    let first = renderer.render_to_image(&scene, WindowBackgroundAppearance::Opaque)?;
    let first_actions = actions(&renderer);
    let again = renderer.render_to_image(&scene, WindowBackgroundAppearance::Opaque)?;
    // (name, holds).
    let rows = [
        (
            "each pane captures its own rect",
            first_actions == [Action::Capture; 4],
        ),
        (
            "an unchanged frame reuses them all",
            actions(&renderer) == [Action::Reuse; 4],
        ),
        ("and draws the same", again == first),
    ];
    for (name, holds) in rows {
        anyhow::ensure!(holds, "{name}");
    }
    Ok(())
}

/// A backdrop batch wholly off the target captures nothing and takes no pyramid, so a later batch still finds its
/// own.
#[test]
fn an_off_screen_batch_leaves_no_gap_in_the_pyramids() -> Result<()> {
    const SIZE: [u32; 2] = [256, 160];
    let mut renderer = renderer(SIZE)?;
    let everywhere = ContentMask {
        bounds: bounds([-400., -400., 1200., 1200.]),
    };
    let mut scene = Scene::default();
    stripes(&mut scene, SIZE);
    // Off the target, then a quad over it and the target's corner, then glass over that quad: three draw orders,
    // so two backdrop batches with a quad batch between.
    scene.insert_primitive(PaintBackdrop {
        content_mask: everywhere,
        ..glass([-300., 10., 100., 50.], BackdropMaterial::frosted(8.), SIZE)
    });
    scene.insert_primitive(Quad {
        content_mask: everywhere,
        ..quad([-320., 0., 360., 80.], BLUE, SIZE)
    });
    scene.insert_primitive(glass(
        [10., 10., 100., 60.],
        BackdropMaterial::frosted(8.),
        SIZE,
    ));
    scene.finish();
    // (name, holds).
    let batches = scene
        .batches()
        .filter(|batch| matches!(batch, PrimitiveBatch::Backdrops(_)))
        .count();
    let drawn = renderer.render_to_image(&scene, WindowBackgroundAppearance::Opaque);
    let rows = [
        ("the scene has two backdrop batches", batches == 2),
        ("the frame draws", drawn.is_ok()),
        (
            "only the on-screen batch captures",
            renderer.pipelines.backdrops.regions.len() == 1,
        ),
    ];
    for (name, holds) in rows {
        anyhow::ensure!(holds, "{name}: {drawn:?}", drawn = drawn.as_ref().err());
    }
    Ok(())
}

/// GPU time per frame and per glass element through timestamp queries, at 0, 1 and 10 panels of the house glass on a
/// 1280 × 800 target, both when every frame changes what is behind the glass (capture and blur every frame) and when
/// nothing does (the pyramid is reused). Prints a table; fails only if a frame takes longer than a second.
#[test]
fn gpu_time_per_frame_and_per_element() -> Result<()> {
    const TARGET: [u32; 2] = [1280, 800];
    const FRAMES: usize = 30;
    let mut renderer = renderer(TARGET)?;
    let devices = renderer.devices.clone().context("devices missing")?;
    let adapter = unsafe { devices.adapter.GetDesc1() }?;
    let adapter = String::from_utf16_lossy(&adapter.Description)
        .trim_matches('\0')
        .to_string();
    let timer = GpuTimer::new(&devices.device)?;
    let scene = |panels: usize, frame: usize| {
        let mut scene = Scene::default();
        stripes(&mut scene, TARGET);
        // One quad that changes colour every frame when the content behind changes.
        let hue = (frame % 2) as f32 * 0.5;
        scene.insert_primitive(quad([0., 0., 32., 32.], hsla(hue, 1., 0.5, 1.), TARGET));
        for panel in 0..panels {
            let (column, row) = ((panel % 5) as f32, (panel / 5) as f32);
            let rect = [40. + column * 245., 120. + row * 330., 220., 140.];
            scene.insert_primitive(glass(rect, BackdropMaterial::glass(), TARGET));
        }
        scene.finish();
        scene
    };
    let mut lines = vec![format!(
        "Direct3D 11 backdrop GPU time on {adapter}, {}x{}, mean of {FRAMES} frames",
        TARGET[0], TARGET[1]
    )];
    let mut base = [0.; 2];
    for panels in [0, 1, 10] {
        // (what changes behind the glass, frame → scene index).
        for (index, (behind, changes)) in [("changes", true), ("unchanged", false)]
            .into_iter()
            .enumerate()
        {
            let scenes = [scene(panels, 0), scene(panels, 1)];
            let mut total = 0.;
            for frame in 0..FRAMES + 5 {
                let scene = &scenes[if changes { frame % 2 } else { 0 }];
                let ms = timer.time(&devices.device_context, || {
                    renderer.render(scene, WindowBackgroundAppearance::Opaque)
                })?;
                anyhow::ensure!(ms < 1000., "a frame took {ms} ms");
                if frame >= 5 {
                    total += ms;
                }
            }
            let frame_ms = total / FRAMES as f64;
            if panels == 0 {
                base[index] = frame_ms;
            }
            let per_element = match panels {
                0 => String::from("-"),
                n => format!("{:.3}", (frame_ms - base[index]) / n as f64),
            };
            lines.push(format!(
                "panels {panels:>2}, behind {behind:>9}: frame {frame_ms:.3} ms, per element {per_element} ms"
            ));
        }
    }
    println!("{}", lines.join("\n"));
    Ok(())
}

/// Timestamp queries around a piece of GPU work.
struct GpuTimer {
    disjoint: ID3D11Query,
    start: ID3D11Query,
    end: ID3D11Query,
}

impl GpuTimer {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let query = |kind| -> Result<ID3D11Query> {
            let mut query = None;
            unsafe {
                device.CreateQuery(
                    &D3D11_QUERY_DESC {
                        Query: kind,
                        MiscFlags: 0,
                    },
                    Some(&mut query),
                )?
            };
            query.context("creating a query")
        };
        Ok(Self {
            disjoint: query(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
            start: query(D3D11_QUERY_TIMESTAMP)?,
            end: query(D3D11_QUERY_TIMESTAMP)?,
        })
    }

    /// Milliseconds the GPU spent on what `work` submits.
    fn time(
        &self,
        context: &ID3D11DeviceContext,
        work: impl FnOnce() -> Result<()>,
    ) -> Result<f64> {
        unsafe {
            context.Begin(&self.disjoint);
            context.End(&self.start);
        }
        work()?;
        unsafe {
            context.End(&self.end);
            context.End(&self.disjoint);
        }
        let disjoint: D3D11_QUERY_DATA_TIMESTAMP_DISJOINT = wait_for(context, &self.disjoint)?;
        let start: u64 = wait_for(context, &self.start)?;
        let end: u64 = wait_for(context, &self.end)?;
        anyhow::ensure!(!disjoint.Disjoint.as_bool(), "the timestamps were disjoint");
        Ok(end.saturating_sub(start) as f64 * 1000. / disjoint.Frequency as f64)
    }
}

/// A query's data once the GPU has it.
fn wait_for<T: Default>(context: &ID3D11DeviceContext, query: &ID3D11Query) -> Result<T> {
    loop {
        if let Some(data) = super::super::gpu_timer::query_data(context, query, 0)? {
            return Ok(data);
        }
        std::thread::yield_now();
    }
}
