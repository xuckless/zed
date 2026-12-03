use super::*;
use gpui::{BackdropMaterial, ContentMask, CornerShape, Corners, Hsla, MaterialTier, hsla};
use gpui::{
    Bounds, PaintCustomMaterial, PrimitiveBatch, ScaledPixels, material_goldens, point, size,
};
use image::RgbaImage;
use objc2_quartz_core::CAMetalDrawable;

fn px(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
    Bounds::new(
        point(ScaledPixels(x), ScaledPixels(y)),
        size(ScaledPixels(w), ScaledPixels(h)),
    )
}

fn quad(order: u32, bounds: Bounds<ScaledPixels>, color: Hsla) -> Quad {
    Quad {
        order,
        bounds,
        content_mask: ContentMask { bounds },
        background: color.into(),
        ..Quad::default()
    }
}

fn backdrop(
    bounds: Bounds<ScaledPixels>,
    tier: MaterialTier,
    material: BackdropMaterial,
) -> PaintBackdrop {
    PaintBackdrop {
        order: 0,
        tier,
        corner_shape: CornerShape::Circular,
        bounds,
        content_mask: ContentMask {
            bounds: px(0., 0., 1e4, 1e4),
        },
        corner_radii: Corners::all(ScaledPixels(16.)),
        material,
        group: gpui::BackdropGroup::NONE,
    }
}

#[test]
fn opaque_prepass_segments_end_at_each_backdrop() {
    let quads: Vec<Quad> = [1, 3, 5, 5, 8]
        .map(|order| quad(order, px(0., 0., 1., 1.), hsla(0., 0., 0., 1.)))
        .to_vec();
    let at = |order| PaintBackdrop {
        order,
        ..backdrop(
            px(0., 0., 1., 1.),
            MaterialTier::Full,
            BackdropMaterial::glass(),
        )
    };
    // (name, backdrop that ends the segment, quads drawn by the prepass before it)
    let rows = [
        ("no backdrop: every quad", None, 5),
        ("a backdrop below every quad", Some(at(0)), 0),
        ("quads ordered before it", Some(at(4)), 2),
        (
            "a quad sharing its order is drawn before it",
            Some(at(5)),
            4,
        ),
        ("a backdrop above every quad", Some(at(9)), 5),
    ];
    for (name, backdrop, expected) in rows {
        assert_eq!(
            quads_below(&quads, backdrop.as_ref().map(|b| b.order)),
            expected,
            "{name}"
        );
    }
}

#[test]
fn the_shader_reads_the_rust_layouts() {
    // material.metal's BackdropInstance and scene.h's BackdropUniforms.
    assert_eq!(mem::size_of::<PaintBackdrop>(), 248);
    assert_eq!(mem::size_of::<BackdropUniforms>(), 36);
}

#[test]
fn a_kept_pyramid_follows_what_is_under_it() {
    let frame = |under: Hsla, elsewhere: f32| {
        let mut scene = Scene::default();
        flat(&mut scene, &mut 0, under);
        // Painted after the glass, outside what it reads: never part of its key.
        scene.insert_primitive(pane(1, MaterialTier::Full, BackdropMaterial::frosted(12.)));
        scene.insert_primitive(quad(2, px(elsewhere, 150., 4., 4.), hsla(0., 0., 1., 1.)));
        scene.finish();
        scene
    };
    let mut renderer = MetalRenderer::new_headless(Default::default()).expect("a Metal device");
    let mut draw = |scene: &Scene| {
        let image = renderer
            .render_scene_to_image(scene, size(DevicePixels(SIZE), DevicePixels(SIZE)))
            .expect("rendered");
        let actions: Vec<Action> = renderer
            .backdrops
            .regions
            .iter()
            .map(|r| r.action)
            .collect();
        (at(&image, 80, 80), actions)
    };
    let (grey, red) = (hsla(0., 0., 0.5, 1.), hsla(0., 0.8, 0.5, 1.));
    let (first, first_actions) = draw(&frame(grey, 0.));
    let (moved, moved_actions) = draw(&frame(grey, 150.));
    let (reddened, reddened_actions) = draw(&frame(red, 150.));
    assert_eq!(first_actions, [Action::Capture], "a first frame captures");
    assert_eq!(
        moved, first,
        "a change outside what it reads draws the same"
    );
    assert_eq!(
        moved_actions,
        [Action::Reuse],
        "a change outside what it reads keeps the pyramid"
    );
    assert_eq!(
        reddened_actions,
        [Action::Capture],
        "a change under it captures again"
    );
    assert!(
        reddened[0] > 0.85 && reddened[1] < 0.15,
        "and draws what is under it now"
    );
}

/// Patch 0156's plan on Metal, as wgpu's `regions_reuse_pyramids_across_batches_and_frames`: far-apart panes capture
/// a rect each, batches that trade places reuse their pyramids, a batch beside an untouched capture joins it; every
/// frame draws what a fresh renderer draws.
#[test]
fn regions_reuse_pyramids_across_batches_and_frames() {
    let frame = size(DevicePixels(1280), DevicePixels(960));
    let stripes = |scene: &mut Scene| {
        scene.insert_primitive(quad(0, px(0., 0., 1280., 960.), hsla(0., 0.8, 0.5, 1.)));
        for i in 0..64 {
            scene.insert_primitive(quad(
                0,
                px(i as f32 * 20., 0., 10., 960.),
                hsla(0.6, 0.8, 0.5, 1.),
            ));
        }
    };
    let glass = |x: f32, y: f32| {
        backdrop(
            px(x, y, 100., 60.),
            MaterialTier::Full,
            BackdropMaterial::glass(),
        )
    };
    let far_apart = || {
        let mut scene = Scene::default();
        stripes(&mut scene);
        for (x, y) in [(20., 20.), (1160., 20.), (20., 880.), (1160., 880.)] {
            scene.insert_primitive(glass(x, y));
        }
        scene.finish();
        scene
    };
    // A custom material that reads the backdrop at `custom`, the house glass at `pane`: two reading batches.
    let pair = |custom: (f32, f32), pane: (f32, f32)| {
        let mut scene = Scene::default();
        stripes(&mut scene);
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
        scene.insert_primitive(PaintCustomMaterial {
            order: 0,
            tier: MaterialTier::Full,
            corner_shape: CornerShape::Circular,
            bounds: px(custom.0, custom.1, 100., 60.),
            content_mask: ContentMask {
                bounds: px(0., 0., 1e4, 1e4),
            },
            corner_radii: Corners::all(ScaledPixels(16.)),
            material: gpui::CustomMaterial::new(shader, hsla(0., 0., 0., 1.)).reach(28.),
            time: 0.,
            scale: 1.,
        });
        scene.insert_primitive(glass(pane.0, pane.1));
        scene.finish();
        scene
    };
    let (left, right, beside) = ((40., 40.), (1100., 820.), (180., 40.));
    use Action::{Capture, Reuse};
    // (row name, scene, each region's action). Frames run in order on one renderer.
    let rows = [
        (
            "far-apart panes capture a rect each",
            far_apart(),
            vec![Capture; 4],
        ),
        (
            "an unchanged frame reuses every rect",
            far_apart(),
            vec![Reuse; 4],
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
    let mut renderer = MetalRenderer::new_headless(Default::default()).expect("a Metal device");
    let mut failed = Vec::new();
    for (name, scene, expected) in rows {
        let image = renderer
            .render_scene_to_image(&scene, frame)
            .expect("rendered");
        let actions: Vec<Action> = renderer
            .backdrops
            .regions
            .iter()
            .map(|r| r.action)
            .collect();
        let fresh = MetalRenderer::new_headless(Default::default())
            .expect("a Metal device")
            .render_scene_to_image(&scene, frame)
            .expect("rendered");
        let diff = material_goldens::golden_diff(&image, &fresh);
        if actions != expected || diff.max_delta_e >= 0.5 {
            failed.push(format!("{name}: {actions:?}, {diff:?}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

// Render rows: a scene drawn headless, read back. The backdrop is black and white stripes (or flat colour) behind a
// 96 × 96 pane at (32, 32); each row checks one part of the material.

const SIZE: i32 = 160;
const PANE: (f32, f32, f32) = (32., 32., 96.);

fn stripes(scene: &mut Scene, order: &mut u32) {
    scene.insert_primitive(quad(
        *order,
        px(0., 0., SIZE as f32, SIZE as f32),
        hsla(0., 0., 0., 1.),
    ));
    for i in 0..SIZE / 8 {
        *order += 1;
        scene.insert_primitive(quad(
            *order,
            px(i as f32 * 8., 0., 4., SIZE as f32),
            hsla(0., 0., 1., 1.),
        ));
    }
}

fn flat(scene: &mut Scene, order: &mut u32, color: Hsla) {
    scene.insert_primitive(quad(*order, px(0., 0., SIZE as f32, SIZE as f32), color));
}

fn render(build: impl FnOnce(&mut Scene)) -> RgbaImage {
    let mut scene = Scene::default();
    build(&mut scene);
    scene.finish();
    let mut renderer = MetalRenderer::new_headless(Default::default()).expect("a Metal device");
    let image = renderer
        .render_scene_to_image(&scene, size(DevicePixels(SIZE), DevicePixels(SIZE)))
        .expect("rendered");
    image
}

fn pane(order: u32, tier: MaterialTier, material: BackdropMaterial) -> PaintBackdrop {
    let (x, y, w) = PANE;
    PaintBackdrop {
        order,
        ..backdrop(px(x, y, w, w), tier, material)
    }
}

fn glass(
    build: impl Fn(&mut Scene, &mut u32),
    tier: MaterialTier,
    material: BackdropMaterial,
) -> RgbaImage {
    render(|scene| {
        let mut order = 0;
        build(scene, &mut order);
        scene.insert_primitive(pane(order + 1, tier, material));
    })
}

fn at(image: &RgbaImage, x: u32, y: u32) -> [f32; 3] {
    let p = image.get_pixel(x, y).0;
    [p[0] as f32 / 255., p[1] as f32 / 255., p[2] as f32 / 255.]
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Spread of luma along a row inside the pane.
fn row_spread(image: &RgbaImage, y: u32) -> f32 {
    let lumas: Vec<f32> = (56..104).map(|x| luma(at(image, x, y))).collect();
    lumas.iter().cloned().fold(0., f32::max) - lumas.iter().cloned().fold(1., f32::min)
}

/// The rows' images, kept for comparing backends: `<temp dir>/backdrop-rows/<row>.png`.
fn keep(name: &str, image: &RgbaImage) {
    let dir = std::env::temp_dir().join("backdrop-rows");
    std::fs::create_dir_all(&dir).expect("temp dir is writable");
    image
        .save(dir.join(format!("{}.png", name.replace(' ', "-"))))
        .expect("png written");
}

/// Every row of the shared golden set (`goldens/material/` in the Parallax repository, beside the fork crates as
/// `scripts/patch-test.sh` links it), rendered by Metal, matches the wgpu render within its ΔE bound: on the SDR
/// surface and on the high range one (patch 0160: the pyramid and pipelines follow the float format).
#[test]
fn golden_rows() {
    let goldens = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../goldens/material");
    let mut failed = Vec::new();
    for range in [gpui::DynamicRange::Standard, gpui::DynamicRange::High] {
        let mut renderer = MetalRenderer::new_headless_with_range(Default::default(), range)
            .expect("a Metal device");
        for (name, scene) in material_goldens::golden_rows() {
            let image = renderer
                .render_scene_to_image(&scene, material_goldens::GOLDEN_SIZE)
                .expect("rendered");
            keep(&format!("golden-{name}-{range:?}"), &image);
            match material_goldens::check_golden(&goldens, name, &image) {
                Ok(diff) => println!("golden {name} ({range:?}): {diff:?}"),
                Err(failure) => failed.push(failure),
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
fn render_rows() {
    let grey = hsla(0., 0., 0.5, 1.);
    let red = hsla(0., 0.8, 0.5, 1.);
    let clear = BackdropMaterial::clear().saturation(1.);
    let striped = render(|scene| stripes(scene, &mut 0));
    let grey_frost = |with_quad: bool| {
        render(|scene| {
            flat(scene, &mut 0, grey);
            scene.insert_primitive(pane(1, MaterialTier::Full, BackdropMaterial::frosted(12.)));
            if with_quad {
                scene.insert_primitive(quad(2, px(130., 32., 20., 96.), red));
            }
        })
    };
    let unbled = grey_frost(false);
    let differs = |a: &RgbaImage, b: &RgbaImage, x: u32, y: u32| {
        (luma(at(a, x, y)) - luma(at(b, x, y))).abs()
    };
    // (name, image, check): each row renders one scene and checks one part of the material.
    type Check<'a> = Box<dyn Fn(&RgbaImage) -> bool + 'a>;
    let rows: Vec<(&str, RgbaImage, Check)> = vec![
        (
            "backdrop",
            striped.clone(),
            Box::new(|image| row_spread(image, 80) > 0.9),
        ),
        (
            "frost smooths the stripes",
            glass(stripes, MaterialTier::Full, BackdropMaterial::frosted(12.)),
            Box::new(|image| row_spread(image, 80) < 0.1),
        ),
        (
            "clear glass shows the centre sharp and unmoved",
            glass(stripes, MaterialTier::Full, clear),
            Box::new(|image| (56..104).all(|x| differs(image, &striped, x, 80) < 0.02)),
        ),
        (
            "a bezel bends the backdrop near the edge",
            glass(
                stripes,
                MaterialTier::Full,
                clear.bezel(16.).shine(0.).edge(0.),
            ),
            Box::new(|image| (36..44).any(|x| differs(image, &striped, x, 80) > 0.3)),
        ),
        (
            "the blur tier neither bends nor lights the rim",
            glass(stripes, MaterialTier::Blur, clear.bezel(16.)),
            Box::new(|image| (34..126).all(|x| differs(image, &striped, x, 80) < 0.02)),
        ),
        (
            "the rim light brightens the edge facing the light",
            glass(|s, o| flat(s, o, grey), MaterialTier::Full, clear.edge(0.)),
            Box::new(|image| luma(at(image, 80, 32)) > luma(at(image, 80, 80)) + 0.05),
        ),
        (
            "the dark edge darkens the edge",
            glass(
                |s, o| flat(s, o, grey),
                MaterialTier::Full,
                clear.shine(0.).edge(1.),
            ),
            Box::new(|image| luma(at(image, 33, 80)) < luma(at(image, 80, 80)) - 0.1),
        ),
        (
            "grain sands the frost",
            glass(
                stripes,
                MaterialTier::Full,
                BackdropMaterial::frosted(6.).grain(1.),
            ),
            Box::new(|image| {
                let smooth = glass(
                    stripes,
                    MaterialTier::Full,
                    BackdropMaterial::frosted(6.).grain(0.),
                );
                (56..104).any(|x| differs(image, &smooth, x, 80) > 0.02)
            }),
        ),
        (
            "saturation 0 turns the backdrop grey",
            glass(
                |s, o| flat(s, o, red),
                MaterialTier::Full,
                BackdropMaterial::frosted(4.).saturation(0.),
            ),
            Box::new(|image| {
                let [r, g, b] = at(image, 80, 80);
                (r - g).abs() < 0.02 && (g - b).abs() < 0.02
            }),
        ),
        (
            "luminosity takes the tint's brightness",
            glass(
                |s, o| flat(s, o, grey),
                MaterialTier::Full,
                BackdropMaterial::frosted(4.)
                    .tint(hsla(0., 0., 0., 1.))
                    .luminosity(1.),
            ),
            Box::new(|image| luma(at(image, 80, 80)) < 0.02),
        ),
        (
            "milk mixes the tint in",
            glass(
                stripes,
                MaterialTier::Full,
                BackdropMaterial::frosted(12.).milk(1.).tint(red),
            ),
            Box::new(|image| {
                let [r, g, _] = at(image, 80, 80);
                r > 0.85 && g < 0.15
            }),
        ),
        (
            "the house glass",
            glass(stripes, MaterialTier::Full, BackdropMaterial::glass()),
            Box::new(|image| row_spread(image, 80) < 0.1),
        ),
        (
            "an opaque quad painted over the glass covers it",
            render(|scene| {
                stripes(scene, &mut 0);
                scene.insert_primitive(pane(
                    100,
                    MaterialTier::Full,
                    BackdropMaterial::frosted(12.),
                ));
                scene.insert_primitive(quad(101, px(70., 70., 20., 20.), red));
            }),
            Box::new(|image| at(image, 80, 80)[0] > 0.85 && at(image, 80, 80)[1] < 0.15),
        ),
        (
            "an opaque quad painted after the glass does not bleed into it",
            grey_frost(true),
            Box::new(|image| (100..128).all(|x| at(image, x, 80) == at(&unbled, x, 80))),
        ),
    ];
    let mut failed = Vec::new();
    for (name, image, check) in &rows {
        keep(name, image);
        if !check(image) {
            failed.push(*name);
        }
    }
    assert!(failed.is_empty(), "failed rows: {failed:?}");
}

// GPU time per frame, measured on demand (it needs a GPU and prints numbers rather than checking them):
// cargo test -p parallax-gpui-apple --features test-support,objc2-core-video/CVBase,objc2-metal/objc2-core-foundation
//   --lib gpu_time -- --ignored --nocapture
// A phone-sized frame of stripes under 0, 1 and 10 house-glass panes (at scale 3), the stripes moving every frame
// (capture and blur each frame) or still (the kept pyramid), drawn to a CAMetalLayer drawable two ways:
// `blit` captures from the drawable itself (framebufferOnly off), `indirect` draws the frame into a texture of its
// own and copies that to the drawable at the end (framebufferOnly on). Median of 60 frames each.

/// Copies a texture to the drawable for the indirect route: one full-screen triangle.
const COMPOSITE: &str = "
#include <metal_stdlib>
using namespace metal;
struct V { float4 position [[position]]; };
vertex V composite_vertex(uint id [[vertex_id]]) {
  float2 c = float2(float((id << 1) & 2u), float(id & 2u));
  return V{float4(c * 2. - 1., 0., 1.)};
}
fragment float4 composite_fragment(V v [[stage_in]], texture2d<float> frame [[texture(0)]]) {
  return frame.read(uint2(v.position.xy));
}";

/// `shift` moves the stripes, so a frame with another shift has to capture again.
fn phone_scene(panes: usize, width: f32, height: f32, shift: f32) -> Scene {
    let mut scene = Scene::default();
    scene.insert_primitive(quad(0, px(0., 0., width, height), hsla(0.6, 0.5, 0.3, 1.)));
    for i in 0..(width / 24.) as usize {
        scene.insert_primitive(quad(
            0,
            px(i as f32 * 24. + shift % 24., 0., 12., height),
            hsla(i as f32 / 50. % 1., 0.8, 0.6, 1.),
        ));
    }
    for i in 0..panes {
        let (x, y) = (60. + (i % 2) as f32 * 540., 200. + (i / 2) as f32 * 420.);
        scene.insert_primitive(PaintBackdrop {
            order: 0,
            content_mask: ContentMask {
                bounds: px(0., 0., width, height),
            },
            corner_radii: Corners::all(ScaledPixels(48.)),
            ..backdrop(
                px(x, y, 510., 360.),
                MaterialTier::Full,
                BackdropMaterial::glass().bezel(6.).depth(30.).frost(54.),
            )
        });
        // A label on the pane, painted after it.
        scene.insert_primitive(quad(
            0,
            px(x + 40., y + 150., 300., 60.),
            hsla(0., 0., 1., 1.),
        ));
    }
    scene.finish();
    scene
}

#[derive(Clone, Copy, Debug)]
enum Route {
    /// Capture from the drawable: framebufferOnly off.
    Blit,
    /// Draw into a texture of the renderer's own, copy it to the drawable at the end.
    Indirect,
}

fn median_ms(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2] * 1000.
}

#[test]
#[ignore = "measures GPU time; run on demand"]
fn gpu_time() {
    let (width, height) = (1170, 2532);
    let viewport = size(DevicePixels(width), DevicePixels(height));
    let mut renderer = MetalRenderer::new(
        Default::default(),
        false,
        false,
        gpui::DynamicRange::Standard,
    )
    .expect("a Metal device");
    renderer.update_drawable_size(viewport);
    let layer = renderer.layer.clone().expect("a layer-backed renderer");
    let library = renderer
        .device
        .newLibraryWithSource_options_error(&NSString::from_str(COMPOSITE), None)
        .expect("composite shader");
    let composite = super::super::build_pipeline_state(
        &renderer.device,
        &library,
        "composite",
        "composite_vertex",
        "composite_fragment",
        MTLPixelFormat::BGRA8Unorm,
        false,
    )
    .expect("composite pipeline");
    let descriptor = MTLTextureDescriptor::new();
    unsafe {
        descriptor.setWidth(width as usize);
        descriptor.setHeight(height as usize);
    }
    descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    descriptor.setStorageMode(MTLStorageMode::Private);
    let frame = renderer
        .device
        .newTextureWithDescriptor(&descriptor)
        .expect("frame texture");

    for route in [Route::Blit, Route::Indirect] {
        layer.setFramebufferOnly(matches!(route, Route::Indirect));
        for (panes, moving) in [(0, true), (1, true), (10, true), (1, false), (10, false)] {
            let scene = |frame: usize| {
                let shift = if moving { frame as f32 } else { 0. };
                phone_scene(panes, width as f32, height as f32, shift)
            };
            let samples = (0..70)
                .map(|i| {
                    let scene = scene(i);
                    objc2::rc::autoreleasepool(|_| {
                        let drawable = layer.nextDrawable().expect("a drawable");
                        let target = drawable.texture();
                        let command_buffer = match route {
                            Route::Blit => renderer
                                .render_frame(&scene, &target, viewport)
                                .expect("rendered"),
                            Route::Indirect => {
                                let command_buffer = renderer
                                    .render_frame(&scene, &frame, viewport)
                                    .expect("rendered");
                                let pass = MTLRenderPassDescriptor::new();
                                let attachment =
                                    unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
                                attachment.setTexture(Some(&target));
                                attachment.setLoadAction(MTLLoadAction::DontCare);
                                attachment.setStoreAction(MTLStoreAction::Store);
                                let encoder = command_buffer
                                    .renderCommandEncoderWithDescriptor(&pass)
                                    .expect("encoder");
                                encoder.setRenderPipelineState(&composite);
                                unsafe {
                                    encoder.setFragmentTexture_atIndex(Some(&frame), 0);
                                    encoder.drawPrimitives_vertexStart_vertexCount(
                                        MTLPrimitiveType::Triangle,
                                        0,
                                        3,
                                    );
                                }
                                encoder.endEncoding();
                                command_buffer
                            }
                        };
                        command_buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
                        command_buffer.commit();
                        command_buffer.waitUntilCompleted();
                        command_buffer.GPUEndTime() - command_buffer.GPUStartTime()
                    })
                })
                .skip(10)
                .collect();
            let batches = scene(0)
                .batches()
                .filter(|batch| matches!(batch, PrimitiveBatch::Backdrops(_)))
                .count();
            println!(
                "GPU {route:?} panes {panes} ({batches} backdrop batches), backdrop {}: {:.3} ms",
                if moving { "moving" } else { "still" },
                median_ms(samples)
            );
        }
    }
}
