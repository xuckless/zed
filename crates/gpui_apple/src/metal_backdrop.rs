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
//!
//! Which rects a frame captures, at which batch, and which pyramid each element draws from is GPUI's
//! `backdrop_plan` (patch 0156), as on wgpu and Direct3D 11: far-apart panes capture a rect each, a batch over an
//! unchanged backdrop reads an earlier capture, and a pyramid is found by what it holds, whichever batch or frame
//! captured it.

use super::{InstanceBinding, InstanceBindings, MetalRenderer, new_command_encoder_for_texture};
use anyhow::{Context as _, Result};
use gpui::backdrop_plan::{
    Acquired, BackdropPlan, MAX_LEVELS, PYRAMID_CACHE_BUDGET, PyramidCache, Region, level_extent,
};
use gpui::{
    DevicePixels, DrawOrder, GpuTier, PaintBackdrop, PaintCustomMaterial, PrimitiveBatch, Quad,
    Scene, Size,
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
use std::{mem, ops::Range, ptr};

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

/// Where a region's pyramid sits and how deep it is, in device pixels.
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

/// A capture texture and its levels, kept across frames in the renderer's [`PyramidCache`].
pub(super) struct Pyramid {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    /// One view per level, so a downsample step reads one level while it renders the next.
    levels: Vec<Retained<ProtocolObject<dyn MTLTexture>>>,
}

/// What a region of the plan does this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Its batch ends the pass, captures it into its pyramid and resumes.
    Capture,
    /// Its pyramid already holds it: drawn with no capture and no split.
    Reuse,
    /// It can't be read this frame (a drawable vended before the window first showed a backdrop): its backdrops
    /// wait a frame, its custom materials draw their fallback.
    Skip,
}

/// One region of the frame being drawn: its pyramid's entry in the cache and what it does.
#[derive(Clone, Copy, Debug)]
pub(super) struct RegionDraw {
    entry: usize,
    pub(super) action: Action,
}

/// What a reading batch reads of the frame drawn before it ([`reads`]): where its pass segment ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Read {
    /// The batch's last element.
    pub(super) last: DrawOrder,
}

/// What `batch` reads of the frame drawn before it, or None for a batch that reads nothing. Backdrops read; custom
/// materials read when their shader calls `backdrop` (patch 0154). The kinds are `gpui::backdrop_plan::reads`'s.
pub(super) fn reads(scene: &Scene, batch: &PrimitiveBatch) -> Option<Read> {
    let last = match batch {
        PrimitiveBatch::Backdrops(range) => scene.backdrops[range.clone()]
            .last()
            .map(|backdrop: &PaintBackdrop| backdrop.order),
        PrimitiveBatch::CustomMaterials { range, .. } => scene.custom_materials[range.clone()]
            .last()
            .map(|material: &PaintCustomMaterial| material.order),
        _ => None,
    };
    last.filter(|_| gpui::backdrop_plan::reads(scene, batch))
        .map(|last| Read { last })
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

/// The backdrop pipelines, the frame's plan and the pyramids a renderer keeps.
pub(super) struct Backdrops {
    downsample: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    material: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    plan: BackdropPlan,
    pyramids: PyramidCache<Pyramid>,
    /// One per region of `plan`.
    pub(super) regions: Vec<RegionDraw>,
    /// The reading batch drawn next.
    next: usize,
    /// The surface's pixel format: a capture is a blit, so the pyramid holds the target's format.
    format: MTLPixelFormat,
}

impl Backdrops {
    pub(super) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        format: MTLPixelFormat,
    ) -> Result<Self> {
        Ok(Self {
            downsample: build_downsample_pipeline(device, library, format)?,
            material: super::build_pipeline_state(
                device,
                library,
                "backdrop_material",
                "backdrop_material_vertex",
                "backdrop_material_fragment",
                format,
                true,
            )?,
            plan: BackdropPlan::default(),
            // Four bytes a texel (BGRA8Unorm), eight on a float surface (RGBA16Float).
            pyramids: PyramidCache::new(
                PYRAMID_CACHE_BUDGET,
                if format == MTLPixelFormat::RGBA16Float { 8 } else { 4 },
            ),
            regions: Vec::new(),
            next: 0,
            format,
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

/// The uniforms the material reads `region` with from a pyramid texture of `texture` texels.
fn uniforms(region: &Region, texture: [f32; 2]) -> BackdropUniforms {
    BackdropUniforms {
        origin: [region.rect.x as f32, region.rect.y as f32],
        size: texture,
        content: [region.rect.width as f32, region.rect.height as f32],
        light: LIGHT,
        max_lod: region.levels as f32,
    }
}

impl MetalRenderer {
    /// The GPU tier the window's backdrops draw at.
    pub fn gpu_tier(&self) -> GpuTier {
        gpu_tier(&self.device)
    }

    /// Whether the last frame skipped a region (its drawable was vended before the layer turned readable), so
    /// the window draws another frame to show it.
    pub fn needs_redraw(&self) -> bool {
        (self.backdrops.regions.iter()).any(|region| region.action == Action::Skip)
    }

    /// How long the GPU took for the latest frame it finished since the last call, for the window's frame-time
    /// governor (patch 0156).
    pub fn gpu_frame_time(&self) -> Option<std::time::Duration> {
        let nanos = self
            .gpu_frame_nanos
            .swap(0, std::sync::atomic::Ordering::Relaxed);
        (nanos > 0).then(|| std::time::Duration::from_nanos(nanos))
    }

    /// Plans the frame's captures and finds each region's pyramid (patch 0156). A target that can't be read
    /// (`readable` false) captures nothing: regions its pyramids don't hold wait a frame.
    pub(super) fn start_backdrops(
        &mut self,
        scene: &Scene,
        viewport_size: Size<DevicePixels>,
        readable: bool,
    ) -> Result<()> {
        let backdrops = &mut self.backdrops;
        backdrops.next = 0;
        backdrops.regions.clear();
        // A transparent window's capture differs from an opaque one's.
        backdrops
            .plan
            .plan(scene, viewport_size, self.opaque as u64);
        if backdrops.plan.regions.is_empty() {
            return Ok(());
        }
        backdrops.pyramids.begin_frame();
        for region in &backdrops.plan.regions {
            let (entry, action) = match backdrops.pyramids.acquire(region) {
                Acquired::Reuse(entry) => (entry, Action::Reuse),
                Acquired::Capture(entry) => (entry, Action::Capture),
                Acquired::Allocate(extent) => {
                    let pyramid = new_pyramid(&self.device, extent, backdrops.format)?;
                    (
                        backdrops.pyramids.insert(pyramid, extent, region),
                        Action::Capture,
                    )
                }
            };
            let action = match (action, readable) {
                (Action::Capture, false) => {
                    backdrops.pyramids.forget(entry);
                    Action::Skip
                }
                (action, _) => action,
            };
            backdrops.regions.push(RegionDraw { entry, action });
        }
        Ok(())
    }

    /// Draws the next reading batch (backdrops, or custom materials that read the backdrop) at `depth` and returns
    /// the encoder the frame goes on with. When the batch captures regions, that ends `encoder`'s pass, captures
    /// and blurs them, and resumes in a new pass. Either way the opaque prepass of the next segment (`quads`) runs
    /// first.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_backdrops(
        &mut self,
        batch: PrimitiveBatch,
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
        let index = self.backdrops.next;
        self.backdrops.next += 1;
        let captures = self
            .backdrops
            .plan
            .batches
            .get(index)
            .map_or(0..0, |batch| batch.captures.clone());
        let splits = self.backdrops.regions[captures.clone()]
            .iter()
            .any(|region| region.action == Action::Capture);
        let encoder = match splits {
            false => encoder,
            true => {
                encoder.endEncoding();
                for region in captures {
                    if self.backdrops.regions[region].action == Action::Capture {
                        self.capture(command_buffer, target, region)?;
                    }
                }
                let depth_texture = self.depth_texture_matching(target)?;
                new_command_encoder_for_texture(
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
                )?
            }
        };
        super::bind_globals(&encoder, &viewport_size, &depth_scale);
        encoder.setViewport(viewport(viewport_size, 0., 1.));
        self.draw_opaque_quads(quads, instance_bindings, &encoder);
        encoder.setDepthStencilState(Some(&self.depth_test_state));
        encoder.setViewport(viewport(viewport_size, depth, depth));

        // One draw per run, from its region's pyramid; a region that can't be read this frame has none.
        let runs = self
            .backdrops
            .plan
            .batches
            .get(index)
            .map_or(&[][..], |batch| {
                &self.backdrops.plan.runs[batch.runs.clone()]
            });
        for run in runs {
            let region = &self.backdrops.plan.regions[run.region];
            let draw = self.backdrops.regions[run.region];
            let pyramid = match draw.action {
                Action::Capture | Action::Reuse => self.backdrops.pyramids.get(draw.entry),
                Action::Skip => None,
            };
            let kept = pyramid.map(|pyramid| {
                let size = [
                    pyramid.texture.width() as f32,
                    pyramid.texture.height() as f32,
                ];
                (pyramid, uniforms(region, size))
            });
            // One arm per kind `reads` names.
            match (&batch, kept) {
                (PrimitiveBatch::Backdrops(range), Some((pyramid, uniforms))) => {
                    encoder.setRenderPipelineState(&self.backdrops.material);
                    draw_materials(
                        &encoder,
                        &instance_bindings.backdrops,
                        pyramid,
                        &uniforms,
                        range.start + run.elements.start..range.start + run.elements.end,
                    );
                }
                (PrimitiveBatch::CustomMaterials { shader, range }, kept) => {
                    let capture =
                        kept.map(|(pyramid, uniforms)| (pyramid, prelude_capture(&uniforms)));
                    self.custom_materials.draw(
                        &encoder,
                        scene,
                        *shader,
                        range.start + run.elements.start..range.start + run.elements.end,
                        self.backdrops.format,
                        [viewport_size.width.0 as f32, viewport_size.height.0 as f32],
                        capture
                            .as_ref()
                            .map(|(pyramid, capture)| (&*pyramid.texture, capture)),
                    );
                    // A custom material binds its uniforms at the globals' slot.
                    super::bind_globals(&encoder, &viewport_size, &depth_scale);
                }
                (_, _) => {}
            }
        }
        Ok(encoder)
    }

    /// Copies region `index`'s rect of `target` into level 0 of its pyramid and builds the levels it reads.
    fn capture(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        target: &ProtocolObject<dyn MTLTexture>,
        index: usize,
    ) -> Result<()> {
        let Backdrops {
            downsample,
            plan,
            pyramids,
            regions,
            ..
        } = &self.backdrops;
        let region = &plan.regions[index];
        let pyramid = pyramids
            .get(regions[index].entry)
            .context("a captured region has a pyramid")?;
        let rect = region.rect;

        let blit = command_buffer
            .blitCommandEncoder()
            .context("creating backdrop blit encoder")?;
        // SAFETY: rect lies inside the target (the plan clips it) and the pyramid holds its size at level 0 (the
        // cache sized it); both textures have the surface's format and are alive until the command buffer completes (the frame
        // retains them).
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                target,
                0,
                0,
                MTLOrigin { x: rect.x as usize, y: rect.y as usize, z: 0 },
                MTLSize { width: rect.width as usize, height: rect.height as usize, depth: 1 },
                &pyramid.texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        blit.endEncoding();

        // The captured part of a level: half the one above, rounded up.
        let captured = |level: u32| {
            [
                level_extent(rect.width, level) as f32,
                level_extent(rect.height, level) as f32,
            ]
        };
        for level in 1..=region.levels {
            let source_content = captured(level - 1);
            let content = captured(level);
            let pass = MTLRenderPassDescriptor::new();
            // SAFETY: Index zero is within the render pass's color attachment array.
            let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(&pyramid.levels[level as usize]));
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
                    Some(&pyramid.levels[level as usize - 1]),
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

/// Draws `backdrops` of the scene from `pyramid` into the resumed pass.
fn draw_materials(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    instances: &InstanceBinding,
    pyramid: &Pyramid,
    uniforms: &BackdropUniforms,
    backdrops: Range<usize>,
) {
    // SAFETY: the scene's backdrops were written to `instances` with the shader's layout (248-byte rows, checked
    // by the tests), the uniforms are copied by Metal, and the pyramid lives in the renderer past the frame.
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
            Some(&pyramid.texture),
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

/// A pyramid texture of `extent` texels at level 0, with a view per level.
fn new_pyramid(
    device: &ProtocolObject<dyn MTLDevice>,
    (width, height): (u32, u32),
    format: MTLPixelFormat,
) -> Result<Pyramid> {
    let descriptor = MTLTextureDescriptor::new();
    // SAFETY: the size is positive (whole granules) and the level count fits it.
    unsafe {
        descriptor.setWidth(width as usize);
        descriptor.setHeight(height as usize);
        descriptor.setMipmapLevelCount(MAX_LEVELS as usize + 1);
    }
    descriptor.setPixelFormat(format);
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
                    format,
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
    format: MTLPixelFormat,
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
    unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(format);
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .context("creating backdrop_downsample render pipeline")
}

#[cfg(test)]
#[path = "metal_backdrop_tests.rs"]
mod tests;
