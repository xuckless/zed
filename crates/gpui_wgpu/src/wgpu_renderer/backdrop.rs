//! Backdrop materials on wgpu: the capture, the blur pyramid and the material pass.
//!
//! Ported from the owner's glass shader (private) @ 8bba8d9 (`engine.ts`: `pyramid` and `pass`; the shader is
//! `shaders_material.wgsl`); the Parallax owner's own code, contributed under Apache-2.0.
//!
//! Each `Backdrops` batch reads the frame drawn before it. Where it must capture, the renderer ends its pass there,
//! copies the batch's capture rect (the union of its backdrops' reach, clipped to the frame) into level 0 of the
//! batch's pyramid, builds the levels its frost needs (Dual Kawase, half size each), resumes the pass and draws the
//! materials, which read any blur radius from that one pyramid. A batch whose capture rect holds what it held last
//! frame (same hash of the primitives drawn under it) reuses its pyramid and draws inside the pass, with no split.
//! A surface that can't be copied from (GL, WebGL2) draws such frames off screen and blits them on at the end.
//! See docs/material-wgpu.md.

use super::InstanceBinding;
use bytemuck::{Pod, Zeroable};
use gpui::{
    Bounds, DevicePixels, MaterialUniforms, PaintBackdrop, PaintCustomMaterial, PaintedPath,
    PathCurve, PathPaint, PathTile, PrimitiveBatch, ScaledPixels, Scene, Size,
};
use gpui_util::collections::FxHasher;
use smallvec::SmallVec;
use std::hash::Hasher as _;
use std::num::NonZeroU64;
use std::ops::Range;

/// Levels built below level 0 at most (the source's cap).
const MAX_LEVELS: u32 = 7;
/// Pyramid textures are sized in multiples of this, so every level is exactly half the one above.
const PYRAMID_GRANULE: u32 = 1 << MAX_LEVELS;

/// The material shader over each instance transport.
pub(super) const STORAGE_SHADERS: &str = concat!(
    include_str!("../shaders.wgsl"),
    include_str!("../shaders_storage.wgsl"),
    include_str!("../shaders_material_storage.wgsl"),
    include_str!("../shaders_material.wgsl"),
);
pub(super) const WEBGL_SHADERS: &str = concat!(
    include_str!("../shaders.wgsl"),
    include_str!("../shaders_webgl.wgsl"),
    include_str!("../shaders_material_webgl.wgsl"),
    include_str!("../shaders_material.wgsl"),
);

/// `BackdropCapture` in `shaders_material.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
struct CaptureParams {
    origin: [f32; 2],
    size: [f32; 2],
    valid: [f32; 2],
    max_lod: f32,
    pad: f32,
}

/// A rectangle of whole device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What a batch does this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Nothing of it is on screen.
    Skip,
    /// Ends the pass, captures and builds its pyramid, resumes the pass, then draws.
    Capture,
    /// Its pyramid still holds what is under it: draws inside the pass.
    Reuse,
}

/// What a pyramid holds, so the next frame can tell whether it may reuse it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    hash: u64,
    rect: PixelRect,
    levels: u32,
}

/// One `Backdrops` batch of the frame being drawn.
#[derive(Clone, Copy, Debug)]
pub(super) struct Step {
    pub rect: PixelRect,
    pub levels: u32,
    /// Quads drawn before it, so the frame can stop its opaque prepass there.
    pub quad_cursor: u32,
    pub hash: u64,
    pub action: Action,
    /// Its material's uniform slot; a capture's build levels take the slots after it.
    slot: u32,
}

/// Where the frame is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameTarget {
    /// Straight onto the surface.
    Surface,
    /// Off screen and blitted on at the end: a backdrop captures and the surface can't be copied from.
    Indirect,
}

/// What the frame needs from the renderer before it draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FramePlan {
    /// Opaque quads before this index are drawn by the prepass, the rest in their batches, so none painted over a
    /// backdrop is in the frame when it is captured.
    pub opaque_cut: u32,
    pub target: FrameTarget,
}

/// The levels a blur radius (device pixels) reads: the shader mixes levels `floor(lod)` and `floor(lod) + 1`.
pub(super) fn levels_for(frost: f32) -> u32 {
    if frost < 0.5 {
        return 0;
    }
    let lod = (frost.log2() - 0.9).max(0.0);
    (lod.floor() as u32 + 2).min(MAX_LEVELS)
}

/// The pixels a batch captures: its reach clipped to the frame, the origin on the grid of its deepest level, so a
/// pane moving over a still backdrop builds the same pyramid. `None` when none of it is on screen.
pub(super) fn capture_rect(
    reach: Bounds<ScaledPixels>,
    frame: Size<DevicePixels>,
    levels: u32,
) -> Option<PixelRect> {
    let grid = 1u32 << levels;
    let frame_width = frame.width.0.max(0) as f32;
    let frame_height = frame.height.0.max(0) as f32;
    let left = reach.origin.x.0.clamp(0.0, frame_width).floor() as u32;
    let top = reach.origin.y.0.clamp(0.0, frame_height).floor() as u32;
    let right = (reach.origin.x.0 + reach.size.width.0)
        .clamp(0.0, frame_width)
        .ceil() as u32;
    let bottom = (reach.origin.y.0 + reach.size.height.0)
        .clamp(0.0, frame_height)
        .ceil() as u32;
    let x = left / grid * grid;
    let y = top / grid * grid;
    (right > left && bottom > top).then_some(PixelRect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

/// What a batch reads of the frame drawn before it: the union of its primitives' reach and the deepest blur it
/// reads, device pixels.
pub(super) struct Reads {
    reach: Option<Bounds<ScaledPixels>>,
    blur: f32,
}

/// What `batch` reads of the frame drawn before it, or `None` for a batch that reads nothing: backdrops, and custom
/// materials whose shader calls `backdrop` (patch 0154), which blur by up to their reach. One arm per kind that
/// reads; every such batch is a step with its own capture and pyramid.
pub(super) fn reads(scene: &Scene, batch: &PrimitiveBatch) -> Option<Reads> {
    match batch {
        PrimitiveBatch::Backdrops(range) => {
            let backdrops = &scene.backdrops[range.clone()];
            Some(Reads {
                reach: backdrops
                    .iter()
                    .map(PaintBackdrop::reach_bounds)
                    .reduce(|union, reach| union.union(&reach)),
                blur: backdrops
                    .iter()
                    .map(|backdrop| backdrop.material.frost)
                    .fold(0.0, f32::max),
            })
        }
        PrimitiveBatch::CustomMaterials { shader, range }
            if scene
                .material_shaders
                .get(*shader)
                .is_some_and(|shader| shader.reads_backdrop) =>
        {
            let materials = &scene.custom_materials[range.clone()];
            Some(Reads {
                reach: materials
                    .iter()
                    .map(PaintCustomMaterial::reach_bounds)
                    .reduce(|union, reach| union.union(&reach)),
                blur: materials
                    .iter()
                    .map(|material| material.material.reach)
                    .fold(0.0, f32::max),
            })
        }
        _ => None,
    }
}

/// Whether a batch must capture, given what its pyramid holds.
fn action(held: Option<Held>, rect: Option<PixelRect>, levels: u32, hash: u64) -> Action {
    match (rect, held) {
        (None, _) => Action::Skip,
        (Some(rect), Some(held))
            if held.hash == hash && held.rect == rect && held.levels >= levels =>
        {
            Action::Reuse
        }
        (Some(_), _) => Action::Capture,
    }
}

/// A pyramid texture big enough for `rect`, in whole granules.
fn pyramid_extent(rect: PixelRect) -> (u32, u32) {
    (
        rect.width.next_multiple_of(PYRAMID_GRANULE),
        rect.height.next_multiple_of(PYRAMID_GRANULE),
    )
}

fn level_extent(size: u32, level: u32) -> u32 {
    size.div_ceil(1 << level)
}

/// One batch's blur pyramid, kept across frames.
struct Pyramid {
    texture: wgpu::Texture,
    /// Render targets of levels 1 and below (index 0 is level 1).
    level_views: Vec<wgpu::TextureView>,
    /// The material reads every level.
    material_group: wgpu::BindGroup,
    /// Level `k` is built from the group at index `k - 1`, which reads level `k - 1` alone.
    build_groups: Vec<wgpu::BindGroup>,
    held: Option<Held>,
}

/// The off-screen frame, kept across frames.
struct IndirectFrame {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
}

/// Pipelines and buffers, built on the first frame that draws a backdrop.
struct Resources {
    format: wgpu::TextureFormat,
    premultiplied_alpha: bool,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    material: wgpu::RenderPipeline,
    build: wgpu::RenderPipeline,
    blit: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    uniform_stride: u64,
    uniform_slots: u32,
    pyramids: Vec<Pyramid>,
    indirect: Option<IndirectFrame>,
}

/// The shared GPU pieces the backdrop pipelines bind beside their own.
pub(super) struct Shared<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub globals_layout: &'a wgpu::BindGroupLayout,
    pub instances_layout: &'a wgpu::BindGroupLayout,
    pub uses_texture_instance_data: bool,
    pub format: wgpu::TextureFormat,
    pub premultiplied_alpha: bool,
}

/// Draws a window's backdrop materials. Holds nothing until the first backdrop.
#[derive(Default)]
pub(super) struct BackdropRenderer {
    resources: Option<Resources>,
    /// This frame's batches, in drawing order.
    pub steps: Vec<Step>,
    target: Option<FrameTarget>,
    /// Scratch kept across frames, so planning a frame allocates nothing once warm.
    uniform_bytes: Vec<u8>,
    path_scratch: (Vec<PathPaint>, Vec<PathCurve>, Vec<PathTile>),
}

impl BackdropRenderer {
    /// Plans the frame: which batches capture, where the opaque prepass stops, and whether the frame is drawn off
    /// screen. Writes the frame's uniforms.
    pub fn prepare(
        &mut self,
        shared: &Shared<'_>,
        scene: &Scene,
        frame: Size<DevicePixels>,
        frame_copyable: bool,
        clear_color: wgpu::Color,
    ) -> FramePlan {
        self.steps.clear();
        let quad_count = scene.quads.len() as u32;
        let reads_any = !(scene.backdrops.is_empty() && scene.custom_materials.is_empty())
            && scene.batches().any(|batch| reads(scene, &batch).is_some());
        if !reads_any {
            self.target = None;
            return FramePlan {
                opaque_cut: quad_count,
                target: FrameTarget::Surface,
            };
        }
        let resources = match self.resources.take() {
            Some(resources)
                if resources.format == shared.format
                    && resources.premultiplied_alpha == shared.premultiplied_alpha =>
            {
                resources
            }
            _ => Resources::new(shared),
        };
        let resources = self.resources.insert(resources);

        // Each reading batch's capture rect, from its reach and deepest blur.
        let mut quad_cursor = 0u32;
        for batch in scene.batches() {
            if let PrimitiveBatch::Quads(range) = &batch {
                quad_cursor += range.len() as u32;
            }
            match reads(scene, &batch) {
                None => {}
                Some(Reads { reach, blur }) => {
                    let levels = levels_for(blur);
                    let rect = reach.and_then(|reach| capture_rect(reach, frame, levels));
                    self.steps.push(Step {
                        rect: rect.unwrap_or_default(),
                        levels,
                        quad_cursor,
                        hash: 0,
                        action: if rect.is_some() {
                            Action::Capture
                        } else {
                            Action::Skip
                        },
                        slot: 0,
                    });
                }
            }
        }

        hash_steps(
            scene,
            &mut self.steps,
            &mut self.path_scratch,
            (frame, clear_color, shared.premultiplied_alpha),
        );

        // Decide each batch, then give out uniform slots and size the pyramids.
        let mut slots = 0u32;
        let mut opaque_cut = quad_count;
        for (index, step) in self.steps.iter_mut().enumerate() {
            let held = resources
                .pyramids
                .get(index)
                .and_then(|pyramid| pyramid.held);
            let rect = (step.action != Action::Skip).then_some(step.rect);
            step.action = action(held, rect, step.levels, step.hash);
            step.slot = slots;
            slots += match step.action {
                Action::Skip => 0,
                Action::Reuse => 1,
                Action::Capture => 1 + step.levels,
            };
            if step.action == Action::Capture {
                opaque_cut = opaque_cut.min(step.quad_cursor);
            }
        }
        resources.ensure_uniform_slots(shared.device, slots);
        for (index, step) in self.steps.iter().enumerate() {
            if step.action == Action::Capture {
                resources.ensure_pyramid(shared.device, index, step.rect);
                resources.pyramids[index].held = Some(Held {
                    hash: step.hash,
                    rect: step.rect,
                    levels: step.levels,
                });
            }
        }

        let capturing = self.steps.iter().any(|step| step.action == Action::Capture);
        let target = if capturing && !frame_copyable {
            resources.ensure_indirect(shared.device, frame);
            FrameTarget::Indirect
        } else {
            FrameTarget::Surface
        };
        self.target = Some(target);

        self.write_uniforms(shared.queue);
        FramePlan { opaque_cut, target }
    }

    fn write_uniforms(&mut self, queue: &wgpu::Queue) {
        let Some(resources) = &self.resources else {
            return;
        };
        let stride = resources.uniform_stride as usize;
        self.uniform_bytes.clear();
        for (index, step) in self.steps.iter().enumerate() {
            if step.action == Action::Skip {
                continue;
            }
            let pyramid = &resources.pyramids[index];
            let size = [
                pyramid.texture.width() as f32,
                pyramid.texture.height() as f32,
            ];
            let mut slot = |params: CaptureParams| {
                let start = self.uniform_bytes.len();
                self.uniform_bytes
                    .extend_from_slice(bytemuck::bytes_of(&params));
                self.uniform_bytes.resize(start + stride, 0);
            };
            slot(CaptureParams {
                origin: [step.rect.x as f32, step.rect.y as f32],
                size,
                valid: [step.rect.width as f32, step.rect.height as f32],
                max_lod: step.levels as f32,
                pad: 0.0,
            });
            if step.action == Action::Capture {
                // Level k reads level k - 1.
                for level in 1..=step.levels {
                    let read = level - 1;
                    slot(CaptureParams {
                        origin: [0.0, 0.0],
                        size: [
                            (pyramid.texture.width() >> read) as f32,
                            (pyramid.texture.height() >> read) as f32,
                        ],
                        valid: [
                            level_extent(step.rect.width, read) as f32,
                            level_extent(step.rect.height, read) as f32,
                        ],
                        max_lod: 0.0,
                        pad: 0.0,
                    });
                }
            }
        }
        if !self.uniform_bytes.is_empty() {
            queue.write_buffer(&resources.uniforms, 0, &self.uniform_bytes);
        }
    }

    /// The view the frame draws into when it is drawn off screen.
    pub fn indirect_view(&self) -> Option<&wgpu::TextureView> {
        match (self.target, &self.resources) {
            (Some(FrameTarget::Indirect), Some(resources)) => {
                resources.indirect.as_ref().map(|indirect| &indirect.view)
            }
            _ => None,
        }
    }

    /// Whether batch `step` ends the pass to capture.
    pub fn captures(&self, step: usize) -> bool {
        self.steps
            .get(step)
            .is_some_and(|step| step.action == Action::Capture)
    }

    /// Copies batch `step`'s capture rect from the frame drawn so far and builds its pyramid. Call between passes.
    pub fn capture(&self, encoder: &mut wgpu::CommandEncoder, step: usize, frame: &wgpu::Texture) {
        let (Some(resources), Some(step_data)) = (&self.resources, self.steps.get(step)) else {
            return;
        };
        let source = match (self.target, &resources.indirect) {
            (Some(FrameTarget::Indirect), Some(indirect)) => &indirect.texture,
            _ => frame,
        };
        let pyramid = &resources.pyramids[step];
        let rect = step_data.rect;
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: source,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: rect.x,
                    y: rect.y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &pyramid.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: rect.width,
                height: rect.height,
                depth_or_array_layers: 1,
            },
        );
        for level in 1..=step_data.levels {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop_pyramid_level"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &pyramid.level_views[level as usize - 1],
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                ..Default::default()
            });
            pass.set_viewport(
                0.0,
                0.0,
                level_extent(rect.width, level) as f32,
                level_extent(rect.height, level) as f32,
                0.0,
                1.0,
            );
            pass.set_pipeline(&resources.build);
            pass.set_bind_group(
                2,
                &pyramid.build_groups[level as usize - 1],
                &[resources.uniform_offset(step_data.slot + level)],
            );
            pass.draw(0..3, 0..1);
        }
    }

    /// The pyramid's bind group layout, which custom materials that read the backdrop bind as their group 1. Present
    /// once a frame read the backdrop.
    pub fn pyramid_layout(&self) -> Option<&wgpu::BindGroupLayout> {
        self.resources.as_ref().map(|resources| &resources.layout)
    }

    /// Batch `step`'s pyramid group and the offset of its capture parameters, for custom materials that read it.
    /// `None` when the batch is off screen.
    pub fn pyramid(&self, step: usize) -> Option<(&wgpu::BindGroup, wgpu::DynamicOffset)> {
        let (resources, step_data) = (self.resources.as_ref()?, self.steps.get(step)?);
        (step_data.action != Action::Skip).then(|| {
            (
                &resources.pyramids[step].material_group,
                resources.uniform_offset(step_data.slot),
            )
        })
    }

    /// Draws batch `step`'s materials into the pass.
    pub fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        step: usize,
        instances: &InstanceBinding,
        range: Range<u32>,
    ) {
        let (Some(resources), Some(step_data)) = (&self.resources, self.steps.get(step)) else {
            return;
        };
        if step_data.action == Action::Skip || range.is_empty() {
            return;
        }
        pass.set_pipeline(&resources.material);
        pass.set_bind_group(1, &instances.bind_group, &[]);
        pass.set_bind_group(
            2,
            &resources.pyramids[step].material_group,
            &[resources.uniform_offset(step_data.slot)],
        );
        pass.draw(
            0..4,
            instances.first_instance + range.start..instances.first_instance + range.end,
        );
    }

    /// Blits an off-screen frame onto the surface. Nothing for a frame drawn on the surface.
    pub fn blit(&self, encoder: &mut wgpu::CommandEncoder, surface: &wgpu::TextureView) {
        let (Some(FrameTarget::Indirect), Some(resources)) = (self.target, &self.resources) else {
            return;
        };
        let Some(indirect) = &resources.indirect else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("backdrop_indirect_blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: surface,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        pass.set_pipeline(&resources.blit);
        pass.set_bind_group(2, &indirect.group, &[0]);
        pass.draw(0..3, 0..1);
    }
}

/// One hash per batch of what is drawn under its capture rect before it: every primitive there (bytes, draw order
/// left out, so unrelated inserts elsewhere don't change it) and the hashes of earlier batches drawn there.
fn hash_steps(
    scene: &Scene,
    steps: &mut [Step],
    scratch: &mut (Vec<PathPaint>, Vec<PathCurve>, Vec<PathTile>),
    frame_key: (Size<DevicePixels>, wgpu::Color, bool),
) {
    let (frame, clear, premultiplied) = frame_key;
    let mut hashers: SmallVec<[FxHasher; 4]> = steps
        .iter()
        .map(|step| {
            let mut hasher = FxHasher::default();
            for word in [
                step.rect.x,
                step.rect.y,
                step.rect.width,
                step.rect.height,
                frame.width.0 as u32,
                frame.height.0 as u32,
                premultiplied as u32,
            ] {
                hasher.write_u32(word);
            }
            for channel in [clear.r, clear.g, clear.b, clear.a] {
                hasher.write_u64(channel.to_bits());
            }
            hasher
        })
        .collect();
    let rects: SmallVec<[Bounds<ScaledPixels>; 4]> = steps
        .iter()
        .map(|step| {
            Bounds::new(
                gpui::point(
                    ScaledPixels(step.rect.x as f32),
                    ScaledPixels(step.rect.y as f32),
                ),
                gpui::size(
                    ScaledPixels(step.rect.width as f32),
                    ScaledPixels(step.rect.height as f32),
                ),
            )
        })
        .collect();

    // Feeds a primitive to every later batch whose capture rect it touches.
    fn feed(
        hashers: &mut [FxHasher],
        rects: &[Bounds<ScaledPixels>],
        bounds: Bounds<ScaledPixels>,
        bytes: &[u8],
    ) {
        for (hasher, rect) in hashers.iter_mut().zip(rects) {
            if rect.intersects(&bounds) {
                hasher.write(bytes);
            }
        }
    }
    fn instances<T>(
        hashers: &mut [FxHasher],
        rects: &[Bounds<ScaledPixels>],
        items: &[T],
        bounds: impl Fn(&T) -> Bounds<ScaledPixels>,
    ) {
        for item in items {
            feed(hashers, rects, bounds(item), &bytes_after_order(item));
        }
    }

    let mut next = 0;
    for batch in scene.batches() {
        let reading = reads(scene, &batch).is_some();
        let (hashers, rects) = (&mut hashers[next..], &rects[next..]);
        match batch {
            PrimitiveBatch::Quads(range) => {
                instances(hashers, rects, &scene.quads[range], |quad| quad.bounds)
            }
            PrimitiveBatch::Shadows(range) => {
                instances(hashers, rects, &scene.shadows[range], |shadow| {
                    shadow.bounds
                })
            }
            PrimitiveBatch::Underlines(range) => {
                instances(hashers, rects, &scene.underlines[range], |line| line.bounds)
            }
            PrimitiveBatch::MonochromeSprites { range, .. } => {
                instances(hashers, rects, &scene.monochrome_sprites[range], |sprite| {
                    sprite.bounds
                })
            }
            PrimitiveBatch::SubpixelSprites { range, .. } => {
                instances(hashers, rects, &scene.subpixel_sprites[range], |sprite| {
                    sprite.bounds
                })
            }
            PrimitiveBatch::PolychromeSprites { range, .. } => {
                instances(hashers, rects, &scene.polychrome_sprites[range], |sprite| {
                    sprite.bounds
                })
            }
            PrimitiveBatch::NativeViews(range) => {
                for view in &scene.native_views[range] {
                    let hole = [view.bounds, view.content_mask.bounds];
                    // SAFETY: bounds are plain `repr(C)` floats.
                    feed(hashers, rects, view.bounds, unsafe {
                        bytes_of_slice(&hole)
                    });
                }
            }
            PrimitiveBatch::Paths(range) => {
                for path in &scene.paths[range] {
                    hash_path(hashers, rects, path, scratch);
                }
            }
            PrimitiveBatch::Backdrops(range) => {
                let Some((own, later)) = hashers.split_first_mut() else {
                    continue;
                };
                let hash = own.finish();
                steps[next].hash = hash;
                for backdrop in &scene.backdrops[range] {
                    let mut bytes = bytes_after_order(backdrop);
                    bytes.extend_from_slice(&hash.to_le_bytes());
                    feed(later, &rects[1..], backdrop.reach_bounds(), &bytes);
                }
                next += 1;
            }
            // A custom material is fed as its uniforms and shader (which are all it draws from), after its own
            // capture when it reads one.
            PrimitiveBatch::CustomMaterials { shader, range } => {
                let (own, hashers, rects) = match reading {
                    true => {
                        let Some((own, later)) = hashers.split_first_mut() else {
                            continue;
                        };
                        let hash = own.finish();
                        steps[next].hash = hash;
                        next += 1;
                        (hash, later, &rects[1..])
                    }
                    false => (0, hashers, rects),
                };
                for material in &scene.custom_materials[range] {
                    let uniforms = MaterialUniforms::new(material, [0.0, 0.0], false);
                    let mut bytes: SmallVec<[u8; 256]> = SmallVec::from_slice(uniforms.as_bytes());
                    bytes.extend_from_slice(&shader.0.to_le_bytes());
                    bytes.extend_from_slice(&own.to_le_bytes());
                    feed(hashers, rects, material.reach_bounds(), &bytes);
                }
            }
            // Surfaces are not drawn by this renderer; later kinds are fed when they are.
            _ => {}
        }
    }
}

fn hash_path(
    hashers: &mut [FxHasher],
    rects: &[Bounds<ScaledPixels>],
    path: &PaintedPath,
    (paints, curves, tiles): &mut (Vec<PathPaint>, Vec<PathCurve>, Vec<PathTile>),
) {
    paints.clear();
    curves.clear();
    tiles.clear();
    path.append_to(paints, curves, tiles);
    let Some(paint) = paints.first() else {
        return;
    };
    for (hasher, rect) in hashers.iter_mut().zip(rects) {
        if rect.intersects(&paint.bounds) {
            // SAFETY: the scene's GPU records are plain `repr(C)` data the renderer uploads as bytes too.
            unsafe {
                hasher.write(bytes_of_slice(paints));
                hasher.write(bytes_of_slice(curves));
                hasher.write(bytes_of_slice(tiles));
            }
        }
    }
}

/// A GPU record's bytes after its leading draw order. Small records only, on the stack.
fn bytes_after_order<T>(item: &T) -> SmallVec<[u8; 192]> {
    // SAFETY: the scene's GPU records are plain `repr(C)` data the renderer uploads as bytes too; every one starts
    // with its 4-byte draw order.
    let bytes = unsafe { bytes_of_slice(std::slice::from_ref(item)) };
    SmallVec::from_slice(bytes.get(4..).unwrap_or_default())
}

/// # Safety
/// `T` must be plain data with no uninitialised bytes the GPU upload doesn't read either.
unsafe fn bytes_of_slice<T>(items: &[T]) -> &[u8] {
    // SAFETY: the caller's contract; the slice covers exactly `items`.
    unsafe { std::slice::from_raw_parts(items.as_ptr().cast(), std::mem::size_of_val(items)) }
}

impl Resources {
    fn new(shared: &Shared<'_>) -> Self {
        let device = shared.device;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<CaptureParams>() as u64
                        ),
                    },
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("backdrop_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("backdrop_shaders"),
            source: wgpu::ShaderSource::Wgsl(
                if shared.uses_texture_instance_data {
                    WEBGL_SHADERS
                } else {
                    STORAGE_SHADERS
                }
                .into(),
            ),
        });
        let material_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop_material_layout"),
            bind_group_layouts: &[
                Some(shared.globals_layout),
                Some(shared.instances_layout),
                Some(&layout),
            ],
            immediate_size: 0,
        });
        let pass_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop_pass_layout"),
            bind_group_layouts: &[None, None, Some(&layout)],
            immediate_size: 0,
        });
        // (label, layout, vertex, fragment, topology, blend, depth test). One row per pipeline.
        let blend = if shared.premultiplied_alpha {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        } else {
            wgpu::BlendState::ALPHA_BLENDING
        };
        let pipeline = |label: &str,
                        layout: &wgpu::PipelineLayout,
                        vertex: &str,
                        fragment: &str,
                        topology: wgpu::PrimitiveTopology,
                        blend: Option<wgpu::BlendState>,
                        depth: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vertex),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: shared.format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                // Drawn among the frame's batches, the material is depth tested like them: an opaque quad painted
                // over it (and drawn by the prepass) hides it. It writes no depth.
                depth_stencil: depth.then_some(wgpu::DepthStencilState {
                    format: super::DEPTH_FORMAT,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let material = pipeline(
            "backdrop_material",
            &material_layout,
            "vs_backdrop",
            "fs_backdrop",
            wgpu::PrimitiveTopology::TriangleStrip,
            Some(blend),
            true,
        );
        let build = pipeline(
            "backdrop_build",
            &pass_layout,
            "vs_backdrop_fullscreen",
            "fs_backdrop_build",
            wgpu::PrimitiveTopology::TriangleList,
            None,
            false,
        );
        let blit = pipeline(
            "backdrop_blit",
            &pass_layout,
            "vs_backdrop_fullscreen",
            "fs_backdrop_blit",
            wgpu::PrimitiveTopology::TriangleList,
            None,
            false,
        );
        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let uniform_stride =
            (std::mem::size_of::<CaptureParams>() as u64).next_multiple_of(alignment);
        let uniform_slots = 16;
        let uniforms = Self::uniform_buffer(device, uniform_stride, uniform_slots);
        Self {
            format: shared.format,
            premultiplied_alpha: shared.premultiplied_alpha,
            layout,
            sampler,
            material,
            build,
            blit,
            uniforms,
            uniform_stride,
            uniform_slots,
            pyramids: Vec::new(),
            indirect: None,
        }
    }

    fn uniform_buffer(device: &wgpu::Device, stride: u64, slots: u32) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop_uniforms"),
            size: stride * u64::from(slots),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn uniform_offset(&self, slot: u32) -> wgpu::DynamicOffset {
        (u64::from(slot) * self.uniform_stride) as wgpu::DynamicOffset
    }

    /// Grows the uniform buffer to `slots` (doubling), rebinding every group that reads it.
    fn ensure_uniform_slots(&mut self, device: &wgpu::Device, slots: u32) {
        if slots <= self.uniform_slots {
            return;
        }
        self.uniform_slots = slots.next_power_of_two();
        self.uniforms = Self::uniform_buffer(device, self.uniform_stride, self.uniform_slots);
        for index in 0..self.pyramids.len() {
            let texture = self.pyramids[index].texture.clone();
            let held = self.pyramids[index].held;
            self.pyramids[index] = self.pyramid(device, texture, held);
        }
        if let Some(indirect) = self.indirect.take() {
            self.indirect = Some(self.indirect_frame(device, indirect.texture));
        }
    }

    /// Makes pyramid `index` big enough for `rect`, growing it in granules.
    fn ensure_pyramid(&mut self, device: &wgpu::Device, index: usize, rect: PixelRect) {
        let (width, height) = pyramid_extent(rect);
        let fits = self.pyramids.get(index).is_some_and(|pyramid| {
            pyramid.texture.width() >= width && pyramid.texture.height() >= height
        });
        if fits {
            return;
        }
        let (width, height) = match self.pyramids.get(index) {
            Some(pyramid) => (
                width.max(pyramid.texture.width()),
                height.max(pyramid.texture.height()),
            ),
            None => (width, height),
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop_pyramid"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: MAX_LEVELS + 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let pyramid = self.pyramid(device, texture, None);
        match self.pyramids.get_mut(index) {
            Some(slot) => *slot = pyramid,
            None => self.pyramids.push(pyramid),
        }
    }

    fn pyramid(
        &self,
        device: &wgpu::Device,
        texture: wgpu::Texture,
        held: Option<Held>,
    ) -> Pyramid {
        let view = |base_mip_level: u32, mip_level_count: Option<u32>| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("backdrop_pyramid_level"),
                base_mip_level,
                mip_level_count,
                ..Default::default()
            })
        };
        let material_group = self.group(device, &view(0, None));
        let level_views = (1..=MAX_LEVELS).map(|level| view(level, Some(1))).collect();
        let build_groups = (0..MAX_LEVELS)
            .map(|level| self.group(device, &view(level, Some(1))))
            .collect();
        Pyramid {
            texture,
            level_views,
            material_group,
            build_groups,
            held,
        }
    }

    fn group(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniforms,
                        offset: 0,
                        size: NonZeroU64::new(std::mem::size_of::<CaptureParams>() as u64),
                    }),
                },
            ],
        })
    }

    /// Keeps an off-screen frame the size of the surface.
    fn ensure_indirect(&mut self, device: &wgpu::Device, frame: Size<DevicePixels>) {
        let (width, height) = (frame.width.0 as u32, frame.height.0 as u32);
        if self.indirect.as_ref().is_some_and(|indirect| {
            indirect.texture.width() == width && indirect.texture.height() == height
        }) {
            return;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop_indirect_frame"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.indirect = Some(self.indirect_frame(device, texture));
    }

    fn indirect_frame(&self, device: &wgpu::Device, texture: wgpu::Texture) -> IndirectFrame {
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let group = self.group(device, &view);
        IndirectFrame {
            texture,
            view,
            group,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn reach(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn levels_cover_the_frost() {
        // (name, frost in device pixels, levels built). The shader reads levels floor(lod) and floor(lod) + 1.
        let rows = [
            ("clear glass builds none", 0.0, 0),
            ("under half a pixel builds none", 0.49, 0),
            ("half a pixel reads levels 0 and 1", 0.5, 2),
            ("the house frost at 1x", 18.0, 5),
            ("the house frost at 3x", 54.0, 6),
            ("a huge frost stops at the cap", 4000.0, MAX_LEVELS),
        ];
        for (name, frost, expected) in rows {
            assert_eq!(levels_for(frost), expected, "{name}");
        }
    }

    #[test]
    fn the_capture_is_the_reach_on_screen() {
        let frame = size(DevicePixels(400), DevicePixels(300));
        // (name, reach, levels, capture). Add a row per rule.
        let rows = [
            (
                "inside the frame, origin on the level grid",
                reach(37.5, 21.0, 100.0, 50.0),
                3,
                Some(rect(32, 16, 106, 55)),
            ),
            (
                "no levels: whole pixels only",
                reach(37.5, 21.0, 100.0, 50.0),
                0,
                Some(rect(37, 21, 101, 50)),
            ),
            (
                "clipped by the frame's edges",
                reach(-20.0, 250.0, 100.0, 100.0),
                2,
                Some(rect(0, 248, 80, 52)),
            ),
            (
                "off screen captures nothing",
                reach(500.0, 10.0, 50.0, 50.0),
                2,
                None,
            ),
        ];
        for (name, reach, levels, expected) in rows {
            assert_eq!(capture_rect(reach, frame, levels), expected, "{name}");
        }
    }

    #[test]
    fn a_batch_reuses_its_pyramid_only_when_nothing_under_it_changed() {
        let held = Held {
            hash: 7,
            rect: rect(0, 0, 64, 64),
            levels: 4,
        };
        // (name, held, capture rect, levels, hash, action). One row per rule of `action`.
        let rows = [
            ("off screen skips", Some(held), None, 4, 7, Action::Skip),
            (
                "a first frame captures",
                None,
                Some(held.rect),
                4,
                7,
                Action::Capture,
            ),
            (
                "the same content reuses",
                Some(held),
                Some(held.rect),
                4,
                7,
                Action::Reuse,
            ),
            (
                "fewer levels reuse",
                Some(held),
                Some(held.rect),
                2,
                7,
                Action::Reuse,
            ),
            (
                "more levels capture",
                Some(held),
                Some(held.rect),
                5,
                7,
                Action::Capture,
            ),
            (
                "changed content captures",
                Some(held),
                Some(held.rect),
                4,
                8,
                Action::Capture,
            ),
            (
                "a moved rect captures",
                Some(held),
                Some(rect(16, 0, 64, 64)),
                4,
                7,
                Action::Capture,
            ),
        ];
        for (name, held, rect, levels, hash, expected) in rows {
            assert_eq!(action(held, rect, levels, hash), expected, "{name}");
        }
    }

    #[test]
    fn pyramids_halve_exactly() {
        // (name, capture, texture size). Every level of a granule-sized texture is half the one above.
        let rows = [
            (
                "a small pane takes one granule",
                rect(5, 5, 40, 30),
                (128, 128),
            ),
            ("a 1080p frame", rect(0, 0, 1920, 1080), (1920, 1152)),
        ];
        for (name, capture, expected) in rows {
            let extent = pyramid_extent(capture);
            assert_eq!(extent, expected, "{name}");
            assert_eq!(extent.0 % PYRAMID_GRANULE, 0, "{name}");
        }
    }

    #[test]
    fn capture_params_match_the_shader() {
        assert_eq!(std::mem::size_of::<CaptureParams>(), 32);
    }
}
