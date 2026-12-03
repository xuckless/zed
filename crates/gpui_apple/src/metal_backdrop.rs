//! Backdrop materials on Metal: capture what was drawn under a batch of backdrops, blur it into a pyramid, draw each
//! material from it (material.metal).
//!
//! Ported from the owner's glass shader (private) @ 8bba8d9 (engine.ts: the pyramid builder and the glass pass); the
//! Parallax owner's own code, contributed under Apache-2.0. The owner's pyramid is built once per backdrop repaint
//! from a canvas; here the backdrop is the live frame, so a batch that has backdrops ends the render pass, copies the
//! rectangle its materials read (bounds plus reach, never the whole frame) out of the render target with a blit,
//! downsamples it level by level (only as deep as the batch's widest frost reads), and resumes the pass.
//!
//! Depth across the split: the depth texture is memoryless on Apple GPUs, so it can't be stored. Nothing needs it:
//! everything drawn after a backdrop lies above everything drawn before it, so each pass segment clears depth and
//! runs the opaque-quad prepass for its own quads only ([`quads_below`]). That also keeps opaque quads painted over
//! a backdrop out of the colour it captures.
//!
//! A custom material whose shader reads the backdrop (patch 0154) is a reading batch too ([`reads`]): it splits the
//! pass, captures and reuses its pyramid by the same rules, and draws its shader from it.

use super::{InstanceBinding, InstanceBindings, MetalRenderer, new_command_encoder_for_texture};
use anyhow::{Context as _, Result};
use gpui::{
    Bounds, DevicePixels, DrawOrder, GpuTier, MaterialUniforms, PaintBackdrop, PaintCustomMaterial,
    PrimitiveBatch, Quad, ScaledPixels, Scene, Size, TransformationMatrix, point, size,
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_foundation::{NSRange, NSString};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLDevice,
    MTLGPUFamily, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureType, MTLTextureUsage, MTLViewport,
};
use std::{
    hash::{DefaultHasher, Hash as _, Hasher as _},
    mem,
    ops::Range,
    ptr, slice,
};

/// Texture and buffer slots of material.metal's functions (scene.h exports them).
#[repr(C)]
enum BackdropInputIndex {
    /// Texture: the pyramid level a downsample step reads.
    Source = 0,
    /// Texture: the whole pyramid, read by the material.
    Pyramid = 1,
    /// Buffer: the scene's `PaintBackdrop`s (after the two global slots).
    Backdrops = 2,
    /// Buffer: the [`BackdropUniforms`] of the batch.
    Uniforms = 3,
}

/// Where a batch's pyramid sits and how deep it is, in device pixels. One per batch.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BackdropUniforms {
    /// The render-target position of the pyramid's first texel.
    origin: [f32; 2],
    /// The pyramid texture's level-0 size.
    size: [f32; 2],
    /// The captured part of level 0.
    content: [f32; 2],
    /// Direction the rim light comes from, y down (the owner's `lightDir` default: up and to the left).
    light: [f32; 2],
    /// Levels below level 0 the batch may read.
    max_lod: f32,
}

/// The owner's light direction default.
const LIGHT: [f32; 2] = [-0.5, -0.86];
/// The pyramid's deepest level (the owner's `Math.min(7, …)`).
const MAX_LEVELS: u32 = 7;
/// The pyramid texture grows in steps of this many pixels, so every level is exactly half the one above and a
/// growing element reallocates rarely.
const GRAIN: i32 = 1 << MAX_LEVELS;

/// The capture texture and its levels, kept across frames: drawing allocates nothing until a capture outgrows it.
pub(super) struct Pyramid {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    /// One view per level, so a downsample step reads one level while it renders the next.
    levels: Vec<Retained<ProtocolObject<dyn MTLTexture>>>,
}

/// Whether a batch's pyramid can serve the next frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Capture {
    /// No: what was under the batch couldn't be keyed.
    Stale,
    /// While the key of what is under the batch ([`under_key`]) stays this.
    Kept(u64),
}

/// One backdrop batch's pyramid, kept across frames: the n-th batch of a frame reuses the n-th of the last.
struct BatchPyramid {
    pyramid: Pyramid,
    /// Where the capture sits in the pyramid.
    uniforms: BackdropUniforms,
    capture: Capture,
}

/// Where the frame being drawn is: which batch comes next, and the key of everything before it, which a later
/// batch's key includes (glass over glass reads the glass under it). None once a batch can't be keyed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    next: usize,
    chain: Option<u64>,
}

/// What a reading batch reads of the frame drawn before it ([`reads`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Read {
    /// Each element's drawn area (bounds clipped by its mask) grown by its reach, joined; device pixels.
    area: Bounds<ScaledPixels>,
    /// The widest blur an element reads, device pixels: it sets the pyramid's depth.
    blur: f32,
    /// The batch's first and last element.
    first: DrawOrder,
    pub(super) last: DrawOrder,
}

/// What `batch` reads of the frame drawn before it, or None for a batch that reads nothing. Backdrops read, blurring
/// by their frost; custom materials read when their shader calls `backdrop`, blurring by up to their reach (patch
/// 0154). One arm per kind that reads, as wgpu's and Direct3D 11's `reads`.
pub(super) fn reads(scene: &Scene, batch: &PrimitiveBatch) -> Option<Read> {
    match batch {
        PrimitiveBatch::Backdrops(range) => read(&scene.backdrops[range.clone()], backdrop_read),
        PrimitiveBatch::CustomMaterials { shader, range }
            if scene
                .material_shaders
                .get(*shader)
                .is_some_and(|shader| shader.reads_backdrop) =>
        {
            read(&scene.custom_materials[range.clone()], custom_read)
        }
        _ => None,
    }
}

/// A reading element as (order, bounds, mask, reach, blur).
type Reading = (
    DrawOrder,
    Bounds<ScaledPixels>,
    Bounds<ScaledPixels>,
    f32,
    f32,
);

fn backdrop_read(backdrop: &PaintBackdrop) -> Reading {
    (
        backdrop.order,
        backdrop.bounds,
        backdrop.content_mask.bounds,
        backdrop.material.reach(),
        backdrop.material.frost,
    )
}

fn custom_read(material: &PaintCustomMaterial) -> Reading {
    (
        material.order,
        material.bounds,
        material.content_mask.bounds,
        material.material.reach,
        material.material.reach,
    )
}

/// The [`Read`] of a batch's elements; None for an empty batch.
fn read<T>(items: &[T], reading: fn(&T) -> Reading) -> Option<Read> {
    let first = reading(items.first()?).0;
    let last = reading(items.last()?).0;
    let area = items
        .iter()
        .map(|item| {
            let (_, bounds, mask, reach, _) = reading(item);
            bounds.intersect(&mask).dilate(ScaledPixels(reach))
        })
        .reduce(|a, b| a.union(&b))?;
    let blur = items.iter().map(|item| reading(item).4).fold(0., f32::max);
    Some(Read {
        area,
        blur,
        first,
        last,
    })
}

/// The order of the first element that reads the frame after `after` (from the frame's start for None): where the
/// pass segment drawing now ends.
pub(super) fn next_read(scene: &Scene, after: Option<DrawOrder>) -> Option<DrawOrder> {
    let later = |order: &DrawOrder| after.is_none_or(|after| *order > after);
    let backdrop = scene.backdrops.iter().map(|b| b.order).find(later);
    let custom = scene
        .custom_materials
        .iter()
        .filter(|material| {
            scene
                .material_shaders
                .get(material.material.shader)
                .is_some_and(|shader| shader.reads_backdrop)
        })
        .map(|material| material.order)
        .find(later);
    backdrop.into_iter().chain(custom).min()
}

/// The backdrop pipelines and the pyramids a renderer reuses.
pub(super) struct Backdrops {
    downsample: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    material: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    /// Indexed by the batch's place in the frame; None until that batch first captures.
    batches: Vec<Option<BatchPyramid>>,
    frame: Frame,
}

/// What a batch of backdrops does this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Plan {
    /// Draw nothing: the batch is off screen, or its target can't be read and nothing is kept.
    Skip,
    /// Draw from the pyramid kept from the last frame: nothing under the batch changed, so no capture, no blur and
    /// no pass split.
    Reuse,
    /// Split the pass, capture `rect` and build the pyramid, then draw.
    Capture(Bounds<DevicePixels>),
}

/// The plan for a batch: one row per case (see `a_batch_reuses_its_pyramid_while_nothing_under_it_changes`).
fn plan(
    rect: Option<Bounds<DevicePixels>>,
    key: Option<u64>,
    kept: Option<Capture>,
    readable: bool,
) -> Plan {
    match (rect, kept, key) {
        (None, _, _) => Plan::Skip,
        (Some(_), Some(Capture::Kept(kept)), Some(key)) if kept == key => Plan::Reuse,
        (Some(rect), _, _) if readable => Plan::Capture(rect),
        (Some(_), _, _) => Plan::Skip,
    }
}

/// A key for everything drawn under a reading batch whose first element is ordered `order` and that reads `rect`
/// into a pyramid `levels` deep: the bytes of each primitive drawn before it (order at most `order`) that overlaps
/// `rect`, chained after the earlier batches' keys. None when what is under it can change without the scene changing: a video surface under it, or
/// any path (paths keep their bounds and order private).
fn under_key(
    scene: &Scene,
    order: DrawOrder,
    rect: Bounds<DevicePixels>,
    levels: u32,
    chain: u64,
) -> Option<u64> {
    let read = Bounds::new(
        point(
            ScaledPixels(rect.origin.x.0 as f32),
            ScaledPixels(rect.origin.y.0 as f32),
        ),
        size(
            ScaledPixels(rect.size.width.0 as f32),
            ScaledPixels(rect.size.height.0 as f32),
        ),
    );
    let under = |item_order: DrawOrder, bounds: &Bounds<ScaledPixels>| {
        item_order <= order && bounds.intersects(&read)
    };
    let surface_under = scene
        .surfaces
        .iter()
        .any(|surface| under(surface.order, &surface.bounds));
    if surface_under || !scene.paths.is_empty() {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    (
        chain,
        levels,
        rect.origin.x.0,
        rect.origin.y.0,
        rect.size.width.0,
        rect.size.height.0,
    )
        .hash(&mut hasher);
    // One row per kind the renderer draws from `Scene`; a sprite's transform can draw it outside its bounds, so a
    // transformed one always counts. Add a row for a new kind.
    hash_under(&mut hasher, &scene.shadows, |s| under(s.order, &s.bounds));
    hash_under(&mut hasher, &scene.quads, |q| under(q.order, &q.bounds));
    hash_under(&mut hasher, &scene.underlines, |u| {
        under(u.order, &u.bounds)
    });
    hash_under(&mut hasher, &scene.monochrome_sprites, |s| {
        under(s.order, &s.bounds)
            || (s.order <= order && s.transformation != TransformationMatrix::unit())
    });
    hash_under(&mut hasher, &scene.subpixel_sprites, |s| {
        under(s.order, &s.bounds)
            || (s.order <= order && s.transformation != TransformationMatrix::unit())
    });
    hash_under(&mut hasher, &scene.polychrome_sprites, |s| {
        under(s.order, &s.bounds)
    });
    hash_under(&mut hasher, &scene.backdrops, |b| {
        b.order < order && under(b.order, &b.reach_bounds())
    });
    // A custom material draws from its uniforms and shader only (patch 0154).
    for material in scene
        .custom_materials
        .iter()
        .filter(|m| m.order < order && under(m.order, &m.reach_bounds()))
    {
        hasher.write(MaterialUniforms::new(material, [0., 0.], false).as_bytes());
        hasher.write_u64(material.material.shader.0);
    }
    Some(hasher.finish())
}

/// Hashes the bytes of each item `under` picks.
fn hash_under<T: Copy>(hasher: &mut DefaultHasher, items: &[T], under: impl Fn(&T) -> bool) {
    for item in items.iter().filter(|item| under(item)) {
        // SAFETY: the scene's primitives are repr(C) structs of 4-byte scalars (or u16 pairs), laid out for the
        // shaders, so they have no padding: every byte is initialised. The renderer copies them to the GPU the
        // same way.
        let bytes =
            unsafe { slice::from_raw_parts((item as *const T).cast::<u8>(), mem::size_of::<T>()) };
        hasher.write(bytes);
    }
}

impl Backdrops {
    /// A new frame: its first reading batch takes the first pyramid; a transparent window's capture differs.
    pub(super) fn start_frame(&mut self, opaque: bool) {
        self.frame = Frame {
            next: 0,
            chain: Some(opaque as u64),
        };
    }

    pub(super) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        Ok(Self {
            downsample: build_downsample_pipeline(device, library)?,
            material: super::build_pipeline_state(
                device,
                library,
                "backdrop_material",
                "backdrop_material_vertex",
                "backdrop_material_fragment",
                MTLPixelFormat::BGRA8Unorm,
                true,
            )?,
            batches: Vec::new(),
            frame: Frame {
                next: 0,
                chain: Some(0),
            },
        })
    }
}

/// The GPU tier of a Metal device: Apple7 (A14, M1) and Mac2 GPUs draw everything, older ones frost only.
pub(super) fn gpu_tier(device: &ProtocolObject<dyn MTLDevice>) -> GpuTier {
    let full =
        device.supportsFamily(MTLGPUFamily::Apple7) || device.supportsFamily(MTLGPUFamily::Mac2);
    if full { GpuTier::High } else { GpuTier::Low }
}

/// How many quads the opaque prepass of the pass segment that ends at the reading element ordered `read` draws:
/// the quads ordered before it (a quad sharing its order is drawn before it, as `Scene::batches` does). No reading
/// element: all of them.
pub(super) fn quads_below(quads: &[Quad], read: Option<DrawOrder>) -> usize {
    match read {
        Some(read) => quads.partition_point(|quad| quad.order <= read),
        None => quads.len(),
    }
}

/// The device-pixel rectangle a batch reads: its [`Read::area`], rounded out and clipped to the target. None when
/// nothing of it is on screen.
fn capture_rect(
    read: Bounds<ScaledPixels>,
    target: Size<DevicePixels>,
    levels: u32,
) -> Option<Bounds<DevicePixels>> {
    // The origin on the grid of the deepest level, so a pane moving over a still backdrop builds the same pyramid
    // (and every backend the same one: wgpu's capture_rect does this too).
    let grid = 1 << levels;
    let x0 = (read.origin.x.0.floor() as i32).max(0) / grid * grid;
    let y0 = (read.origin.y.0.floor() as i32).max(0) / grid * grid;
    let x1 = (read.bottom_right().x.0.ceil() as i32).min(target.width.0);
    let y1 = (read.bottom_right().y.0.ceil() as i32).min(target.height.0);
    (x1 > x0 && y1 > y0).then(|| {
        Bounds::new(
            point(DevicePixels(x0), DevicePixels(y0)),
            size(DevicePixels(x1 - x0), DevicePixels(y1 - y0)),
        )
    })
}

/// The levels a batch whose widest frost is `frost` device pixels builds and reads. The shader mixes levels
/// `floor(lod)` and `floor(lod) + 1`, with lod clamped below the count built (as wgpu's `levels_for`).
fn levels_for(frost: f32) -> u32 {
    match frost < 0.5 {
        true => 0,
        false => ((frost.log2() - 0.9).max(0.).floor() as u32 + 2).min(MAX_LEVELS),
    }
}

/// The pyramid size that holds `content`: rounded up to [`GRAIN`].
fn pyramid_size(content: Size<DevicePixels>) -> Size<DevicePixels> {
    let up = |n: i32| DevicePixels((n + GRAIN - 1) / GRAIN * GRAIN);
    size(up(content.width.0), up(content.height.0))
}

impl MetalRenderer {
    /// The GPU tier the window's backdrops draw at.
    pub fn gpu_tier(&self) -> GpuTier {
        gpu_tier(&self.device)
    }

    /// Draws a reading batch (backdrops, or custom materials that read the backdrop) at `depth` and returns the
    /// encoder the frame goes on with. Unless nothing under the batch changed since the last frame, that ends
    /// `encoder`'s pass, captures and blurs what it drew under the batch, and resumes in a new pass. Either way the
    /// opaque prepass of the next segment (`quads`) runs first.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_backdrops(
        &mut self,
        batch: PrimitiveBatch,
        read: Read,
        scene: &Scene,
        instance_bindings: &InstanceBindings,
        encoder: Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        target: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
        depth_scale: f32,
        quads: Range<usize>,
        depth: f64,
    ) -> Result<Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>> {
        let index = self.backdrops.frame.next;
        self.backdrops.frame.next += 1;
        let levels = levels_for(read.blur);
        let rect = capture_rect(read.area, viewport_size, levels);
        let key = match (rect, self.backdrops.frame.chain) {
            (Some(rect), Some(chain)) => under_key(scene, read.first, rect, levels, chain),
            _ => None,
        };
        // An off-screen batch draws nothing a later one reads; one that can't be keyed ends keying for the frame.
        if rect.is_some() {
            self.backdrops.frame.chain = key;
        }
        // A drawable vended before the window first showed a backdrop can't be read: its backdrops wait a frame.
        let kept = self
            .backdrops
            .batches
            .get(index)
            .and_then(|batch| batch.as_ref())
            .map(|batch| batch.capture);
        let plan = plan(rect, key, kept, !target.isFramebufferOnly());

        let encoder = match plan {
            Plan::Skip | Plan::Reuse => encoder,
            Plan::Capture(rect) => {
                encoder.endEncoding();
                self.capture(command_buffer, target, rect, levels, index, key)?;
                let depth_texture = self.depth_texture_matching(target)?;
                let encoder = new_command_encoder_for_texture(
                    command_buffer,
                    target,
                    &depth_texture,
                    viewport_size,
                    MTLLoadAction::Load,
                    MTLClearColor {
                        red: 0.,
                        green: 0.,
                        blue: 0.,
                        alpha: 0.,
                    },
                )?;
                super::bind_globals(&encoder, &viewport_size, &depth_scale);
                encoder
            }
        };
        encoder.setViewport(viewport(viewport_size, 0., 1.));
        self.draw_opaque_quads(quads, instance_bindings, &encoder);
        encoder.setDepthStencilState(Some(&self.depth_test_state));
        encoder.setViewport(viewport(viewport_size, depth, depth));
        let kept = match plan {
            Plan::Reuse | Plan::Capture(_) => {
                self.backdrops.batches.get(index).and_then(Option::as_ref)
            }
            Plan::Skip => None,
        };
        // One arm per kind `reads` names; a custom material without a pyramid draws its fallback.
        match (batch, kept) {
            (PrimitiveBatch::Backdrops(range), Some(kept)) => {
                encoder.setRenderPipelineState(&self.backdrops.material);
                draw_materials(&encoder, &instance_bindings.backdrops, kept, range);
            }
            (PrimitiveBatch::CustomMaterials { shader, range }, kept) => {
                let capture =
                    kept.map(|kept| (&*kept.pyramid.texture, prelude_capture(&kept.uniforms)));
                self.custom_materials.draw(
                    &encoder,
                    scene,
                    shader,
                    range,
                    MTLPixelFormat::BGRA8Unorm,
                    [viewport_size.width.0 as f32, viewport_size.height.0 as f32],
                    capture
                        .as_ref()
                        .map(|(texture, capture)| (*texture, capture)),
                );
            }
            (_, _) => {}
        }
        Ok(encoder)
    }

    /// Copies `rect` of `target` into the level 0 of batch `index`'s pyramid, builds the `levels` the batch
    /// reads and records what it holds.
    fn capture(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        target: &ProtocolObject<dyn MTLTexture>,
        rect: Bounds<DevicePixels>,
        levels: u32,
        index: usize,
        key: Option<u64>,
    ) -> Result<()> {
        let Backdrops {
            downsample,
            batches,
            ..
        } = &mut self.backdrops;
        let batch_pyramid = pyramid_holding(batches, index, &self.device, rect.size)?;
        let pyramid = &batch_pyramid.pyramid;

        let blit = command_buffer
            .blitCommandEncoder()
            .context("creating backdrop blit encoder")?;
        // SAFETY: rect lies inside the target (capture_rect clips it) and the pyramid holds its size at level 0;
        // both textures are BGRA8Unorm and alive until the command buffer completes (the frame retains them).
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                target,
                0,
                0,
                MTLOrigin { x: rect.origin.x.0 as usize, y: rect.origin.y.0 as usize, z: 0 },
                MTLSize { width: rect.size.width.0 as usize, height: rect.size.height.0 as usize, depth: 1 },
                &pyramid.texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        blit.endEncoding();

        // The captured part of a level: half the one above, rounded up.
        let captured = |level: usize| {
            let scale = (1 << level) as f32;
            [
                (rect.size.width.0 as f32 / scale).ceil(),
                (rect.size.height.0 as f32 / scale).ceil(),
            ]
        };
        for level in 1..=levels as usize {
            let source_content = captured(level - 1);
            let content = captured(level);
            let pass = MTLRenderPassDescriptor::new();
            // SAFETY: Index zero is within the render pass's color attachment array.
            let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(&pyramid.levels[level]));
            attachment.setLoadAction(MTLLoadAction::DontCare);
            attachment.setStoreAction(MTLStoreAction::Store);
            let encoder = command_buffer
                .renderCommandEncoderWithDescriptor(&pass)
                .context("creating backdrop downsample encoder")?;
            // Only the captured part of the level.
            encoder.setViewport(MTLViewport {
                originX: 0.,
                originY: 0.,
                width: content[0] as f64,
                height: content[1] as f64,
                znear: 0.,
                zfar: 1.,
            });
            encoder.setRenderPipelineState(downsample);
            // SAFETY: the view of the level above matches the shader's source slot; one triangle covers the viewport.
            unsafe {
                encoder.setFragmentTexture_atIndex(
                    Some(&pyramid.levels[level - 1]),
                    BackdropInputIndex::Source as usize,
                );
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(&source_content).cast(),
                    mem::size_of_val(&source_content),
                    BackdropInputIndex::Uniforms as usize,
                );
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
            }
            encoder.endEncoding();
        }

        batch_pyramid.uniforms = BackdropUniforms {
            origin: [rect.origin.x.0 as f32, rect.origin.y.0 as f32],
            size: [
                pyramid.texture.width() as f32,
                pyramid.texture.height() as f32,
            ],
            content: [rect.size.width.0 as f32, rect.size.height.0 as f32],
            light: LIGHT,
            max_lod: levels as f32,
        };
        batch_pyramid.capture = key.map_or(Capture::Stale, Capture::Kept);
        Ok(())
    }
}

/// The prelude's `PreludeCapture` (origin, size, captured texels, levels, pad) of a pyramid: what a custom material
/// that reads the backdrop is given (patch 0154).
fn prelude_capture(uniforms: &BackdropUniforms) -> [f32; 8] {
    let BackdropUniforms {
        origin,
        size,
        content,
        max_lod,
        ..
    } = *uniforms;
    [
        origin[0], origin[1], size[0], size[1], content[0], content[1], max_lod, 0.,
    ]
}

/// Batch `index`'s pyramid, made or regrown when `content` doesn't fit; what it held is then stale.
fn pyramid_holding<'a>(
    batches: &'a mut Vec<Option<BatchPyramid>>,
    index: usize,
    device: &ProtocolObject<dyn MTLDevice>,
    content: Size<DevicePixels>,
) -> Result<&'a mut BatchPyramid> {
    if batches.len() <= index {
        batches.resize_with(index + 1, || None);
    }
    let slot = &mut batches[index];
    let held = slot.as_ref().map(|batch| {
        size(
            DevicePixels(batch.pyramid.texture.width() as i32),
            DevicePixels(batch.pyramid.texture.height() as i32),
        )
    });
    match held {
        Some(held) if held.width >= content.width && held.height >= content.height => {}
        held => {
            let grown = held.map_or(content, |held| {
                size(
                    held.width.max(content.width),
                    held.height.max(content.height),
                )
            });
            *slot = Some(BatchPyramid {
                pyramid: new_pyramid(device, pyramid_size(grown))?,
                uniforms: BackdropUniforms::default(),
                capture: Capture::Stale,
            });
        }
    }
    slot.as_mut().context("the pyramid was just made")
}

/// The whole target, at depths `znear` to `zfar`.
fn viewport(target: Size<DevicePixels>, znear: f64, zfar: f64) -> MTLViewport {
    MTLViewport {
        originX: 0.,
        originY: 0.,
        width: target.width.0 as f64,
        height: target.height.0 as f64,
        znear,
        zfar,
    }
}

/// Draws the batch's materials from the pyramid into the resumed pass.
fn draw_materials(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    instances: &InstanceBinding,
    batch: &BatchPyramid,
    backdrops: Range<usize>,
) {
    let uniforms = &batch.uniforms;
    // SAFETY: the scene's backdrops were written to `instances` with the shader's layout (152-byte rows, checked
    // below), the uniforms are copied by Metal, and the pyramid lives in the renderer past the frame.
    unsafe {
        encoder.setVertexBuffer_offset_atIndex(
            Some(&instances.buffer),
            instances.offset,
            BackdropInputIndex::Backdrops as usize,
        );
        encoder.setFragmentBuffer_offset_atIndex(
            Some(&instances.buffer),
            instances.offset,
            BackdropInputIndex::Backdrops as usize,
        );
        encoder.setFragmentBytes_length_atIndex(
            ptr::NonNull::from(uniforms).cast(),
            mem::size_of_val(uniforms),
            BackdropInputIndex::Uniforms as usize,
        );
        encoder.setFragmentTexture_atIndex(
            Some(&batch.pyramid.texture),
            BackdropInputIndex::Pyramid as usize,
        );
        encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
            MTLPrimitiveType::TriangleStrip,
            0,
            4,
            backdrops.len(),
            backdrops.start,
        );
    }
}

fn new_pyramid(
    device: &ProtocolObject<dyn MTLDevice>,
    texture_size: Size<DevicePixels>,
) -> Result<Pyramid> {
    let descriptor = MTLTextureDescriptor::new();
    // SAFETY: the size is positive (a multiple of GRAIN) and the level count fits it.
    unsafe {
        descriptor.setWidth(texture_size.width.0 as usize);
        descriptor.setHeight(texture_size.height.0 as usize);
        descriptor.setMipmapLevelCount(MAX_LEVELS as usize + 1);
    }
    descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    descriptor.setStorageMode(MTLStorageMode::Private);
    let texture = device
        .newTextureWithDescriptor(&descriptor)
        .context("allocating backdrop pyramid")?;
    let levels = (0..=MAX_LEVELS as usize)
        .map(|level| {
            // SAFETY: the level exists (the texture has MAX_LEVELS + 1) and the view keeps its format and type.
            unsafe {
                texture.newTextureViewWithPixelFormat_textureType_levels_slices(
                    MTLPixelFormat::BGRA8Unorm,
                    MTLTextureType::Type2D,
                    NSRange::new(level, 1),
                    NSRange::new(0, 1),
                )
            }
            .context("creating a backdrop pyramid level view")
        })
        .collect::<Result<_>>()?;
    Ok(Pyramid { texture, levels })
}

fn build_downsample_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let function = |name: &str| {
        library
            .newFunctionWithName(&NSString::from_str(name))
            .with_context(|| format!("locating {name}"))
    };
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setLabel(Some(&NSString::from_str("backdrop_downsample")));
    descriptor.setVertexFunction(Some(&*function("backdrop_fullscreen_vertex")?));
    descriptor.setFragmentFunction(Some(&*function("backdrop_downsample_fragment")?));
    // SAFETY: Index zero is within the pipeline's color attachment array.
    unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
        .setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .context("creating backdrop_downsample render pipeline")
}

#[cfg(test)]
#[path = "metal_backdrop_tests.rs"]
mod tests;
