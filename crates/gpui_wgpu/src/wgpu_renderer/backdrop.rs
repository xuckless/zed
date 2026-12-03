//! Backdrop materials on wgpu: the capture, the blur pyramid and the material pass.
//!
//! Ported from the owner's glass shader (private) @ 8bba8d9 (`engine.ts`: `pyramid` and `pass`; the shader is
//! `shaders_material.wgsl`); the Parallax owner's own code, contributed under Apache-2.0.
//!
//! GPUI's `backdrop_plan` (patch 0156) plans the frame: the regions it captures, which reading batch captures each,
//! and which region each element draws from. Where a batch captures, the renderer ends its pass there, copies each
//! region's rect into level 0 of a pyramid, builds the levels its frost needs (Dual Kawase, half size each),
//! resumes the pass and draws the materials, which read any blur radius from their region's pyramid. A region whose
//! key a kept pyramid holds (nothing under it changed, whichever batch or frame captured it) draws from that
//! pyramid with no capture and no split. A surface that can't be copied from (GL, WebGL2) draws such frames off
//! screen and blits them on at the end. See docs/material-wgpu.md and docs/material-cache.md.

use super::InstanceBinding;
use bytemuck::{Pod, Zeroable};
use gpui::backdrop_plan::{
    Acquired, BackdropPlan, MAX_LEVELS, PYRAMID_CACHE_BUDGET, PyramidCache, level_extent, reads,
};
use gpui::{DevicePixels, PrimitiveBatch, Scene, Size};
use std::hash::{Hash as _, Hasher as _};
use std::num::NonZeroU64;
use std::ops::Range;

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

/// What a region does this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Its batch ends the pass, captures it and builds its pyramid, then resumes.
    Capture,
    /// A kept pyramid holds it: drawn inside the pass.
    Reuse,
}

/// One region of the frame being drawn: its pyramid in the cache, what it does, its uniform slot (a capture's
/// build levels take the slots after it).
#[derive(Clone, Copy, Debug)]
pub(super) struct RegionDraw {
    entry: usize,
    pub action: Action,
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

/// Whether reading batch `step` of `plan` captures a region.
fn captures(plan: &BackdropPlan, regions: &[RegionDraw], step: usize) -> bool {
    plan.batches.get(step).is_some_and(|batch| {
        regions[batch.captures.clone()]
            .iter()
            .any(|region| region.action == Action::Capture)
    })
}

/// One batch's blur pyramid.
struct Pyramid {
    texture: wgpu::Texture,
    /// Render targets of levels 1 and below (index 0 is level 1).
    level_views: Vec<wgpu::TextureView>,
    /// The material reads every level.
    material_group: wgpu::BindGroup,
    /// Level `k` is built from the group at index `k - 1`, which reads level `k - 1` alone.
    build_groups: Vec<wgpu::BindGroup>,
}

/// The off-screen frame, kept across frames.
struct IndirectFrame {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
}

/// Pipelines, buffers and pyramids, built on the first frame that draws a backdrop.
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
    pyramids: PyramidCache<Pyramid>,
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
    /// This frame's captures and draws.
    plan: BackdropPlan,
    /// One per region of `plan`.
    pub regions: Vec<RegionDraw>,
    target: Option<FrameTarget>,
    /// Scratch kept across frames, so planning a frame allocates nothing once warm.
    uniform_bytes: Vec<u8>,
}

impl BackdropRenderer {
    /// Plans the frame: which regions capture, where the opaque prepass stops, and whether the frame is drawn off
    /// screen. Writes the frame's uniforms.
    pub fn prepare(
        &mut self,
        shared: &Shared<'_>,
        scene: &Scene,
        frame: Size<DevicePixels>,
        frame_copyable: bool,
        clear_color: wgpu::Color,
    ) -> FramePlan {
        self.regions.clear();
        let quad_count = scene.quads.len() as u32;
        let mut frame_key = gpui_util::collections::FxHasher::default();
        (
            shared.premultiplied_alpha,
            [clear_color.r, clear_color.g, clear_color.b, clear_color.a].map(f64::to_bits),
        )
            .hash(&mut frame_key);
        self.plan.plan(scene, frame, frame_key.finish());
        if self.plan.batches.is_empty() {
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

        // Each region's pyramid: the one that holds it, or one to capture into.
        resources.pyramids.begin_frame();
        let mut slots = 0u32;
        for region in &self.plan.regions {
            let (entry, action) = match resources.pyramids.acquire(region) {
                Acquired::Reuse(entry) => (entry, Action::Reuse),
                Acquired::Capture(entry) => (entry, Action::Capture),
                Acquired::Allocate(extent) => {
                    let pyramid = resources.new_pyramid(shared.device, extent);
                    (
                        resources.pyramids.insert(pyramid, extent, region),
                        Action::Capture,
                    )
                }
            };
            self.regions.push(RegionDraw {
                entry,
                action,
                slot: slots,
            });
            slots += match action {
                Action::Reuse => 1,
                Action::Capture => 1 + region.levels,
            };
        }
        resources.ensure_uniform_slots(shared.device, slots);

        // The prepass stops at the first batch that captures.
        let mut quad_cursor = 0u32;
        let mut reading = 0;
        let mut opaque_cut = quad_count;
        for batch in scene.batches() {
            if let PrimitiveBatch::Quads(range) = &batch {
                quad_cursor += range.len() as u32;
            }
            if reads(scene, &batch) {
                if captures(&self.plan, &self.regions, reading) {
                    opaque_cut = opaque_cut.min(quad_cursor);
                }
                reading += 1;
            }
        }

        let capturing = self
            .regions
            .iter()
            .any(|region| region.action == Action::Capture);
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
        for (region, draw) in self.plan.regions.iter().zip(&self.regions) {
            let Some(pyramid) = resources.pyramids.get(draw.entry) else {
                continue;
            };
            let (width, height) = (pyramid.texture.width(), pyramid.texture.height());
            let mut slot = |params: CaptureParams| {
                let start = self.uniform_bytes.len();
                self.uniform_bytes
                    .extend_from_slice(bytemuck::bytes_of(&params));
                self.uniform_bytes.resize(start + stride, 0);
            };
            slot(CaptureParams {
                origin: [region.rect.x as f32, region.rect.y as f32],
                size: [width as f32, height as f32],
                valid: [region.rect.width as f32, region.rect.height as f32],
                max_lod: region.levels as f32,
                pad: 0.0,
            });
            if draw.action == Action::Capture {
                // Level k reads level k - 1.
                for level in 1..=region.levels {
                    let read = level - 1;
                    slot(CaptureParams {
                        origin: [0.0, 0.0],
                        size: [(width >> read) as f32, (height >> read) as f32],
                        valid: [
                            level_extent(region.rect.width, read) as f32,
                            level_extent(region.rect.height, read) as f32,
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

    /// Whether reading batch `step` ends the pass to capture.
    pub fn captures(&self, step: usize) -> bool {
        captures(&self.plan, &self.regions, step)
    }

    /// Copies the regions reading batch `step` captures from the frame drawn so far and builds their pyramids.
    /// Call between passes.
    pub fn capture(&self, encoder: &mut wgpu::CommandEncoder, step: usize, frame: &wgpu::Texture) {
        let (Some(resources), Some(batch)) = (&self.resources, self.plan.batches.get(step)) else {
            return;
        };
        let source = match (self.target, &resources.indirect) {
            (Some(FrameTarget::Indirect), Some(indirect)) => &indirect.texture,
            _ => frame,
        };
        for index in batch.captures.clone() {
            let (region, draw) = (&self.plan.regions[index], &self.regions[index]);
            let Some(pyramid) = resources.pyramids.get(draw.entry) else {
                continue;
            };
            if draw.action != Action::Capture {
                continue;
            }
            let rect = region.rect;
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
            for level in 1..=region.levels {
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
                    &[resources.uniform_offset(draw.slot + level)],
                );
                pass.draw(0..3, 0..1);
            }
        }
    }

    /// The pyramid's bind group layout, which custom materials that read the backdrop bind as their group 1. Present
    /// once a frame read the backdrop.
    pub fn pyramid_layout(&self) -> Option<&wgpu::BindGroupLayout> {
        self.resources.as_ref().map(|resources| &resources.layout)
    }

    /// Reading batch `step`'s draws: each run of its elements (indices into the batch) with its region's pyramid
    /// group and the offset of its capture parameters.
    pub fn runs(
        &self,
        step: usize,
    ) -> impl Iterator<Item = (Range<usize>, &wgpu::BindGroup, wgpu::DynamicOffset)> {
        let runs = self
            .plan
            .batches
            .get(step)
            .map_or(&[][..], |batch| &self.plan.runs[batch.runs.clone()]);
        runs.iter().filter_map(|run| {
            let resources = self.resources.as_ref()?;
            let draw = self.regions.get(run.region)?;
            let pyramid = resources.pyramids.get(draw.entry)?;
            Some((
                run.elements.clone(),
                &pyramid.material_group,
                resources.uniform_offset(draw.slot),
            ))
        })
    }

    /// Draws reading batch `step`'s materials into the pass, one draw per run.
    pub fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        step: usize,
        instances: &InstanceBinding,
        range: Range<u32>,
    ) {
        let Some(resources) = &self.resources else {
            return;
        };
        pass.set_pipeline(&resources.material);
        pass.set_bind_group(1, &instances.bind_group, &[]);
        for (elements, group, offset) in self.runs(step) {
            pass.set_bind_group(2, group, &[offset]);
            let first = instances.first_instance + range.start;
            pass.draw(
                0..4,
                first + elements.start as u32..first + elements.end as u32,
            );
        }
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
            pyramids: PyramidCache::new(
                PYRAMID_CACHE_BUDGET,
                u64::from(shared.format.block_copy_size(None).unwrap_or(4)),
            ),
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
        let binding = Binding {
            layout: &self.layout,
            sampler: &self.sampler,
            uniforms: &self.uniforms,
        };
        for pyramid in self.pyramids.pyramids_mut() {
            *pyramid = binding.pyramid(device, pyramid.texture.clone());
        }
        if let Some(indirect) = self.indirect.take() {
            self.indirect = Some(self.indirect_frame(device, indirect.texture));
        }
    }

    /// A pyramid texture of `extent` at level 0, with its views and groups.
    fn new_pyramid(&self, device: &wgpu::Device, (width, height): (u32, u32)) -> Pyramid {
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
        self.binding().pyramid(device, texture)
    }

    fn binding(&self) -> Binding<'_> {
        Binding {
            layout: &self.layout,
            sampler: &self.sampler,
            uniforms: &self.uniforms,
        }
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
        let group = self.binding().group(device, &view);
        IndirectFrame {
            texture,
            view,
            group,
        }
    }
}

/// What every pyramid group binds beside its texture view.
struct Binding<'a> {
    layout: &'a wgpu::BindGroupLayout,
    sampler: &'a wgpu::Sampler,
    uniforms: &'a wgpu::Buffer,
}

impl Binding<'_> {
    fn pyramid(&self, device: &wgpu::Device, texture: wgpu::Texture) -> Pyramid {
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
        }
    }

    fn group(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_group"),
            layout: self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: self.uniforms,
                        offset: 0,
                        size: NonZeroU64::new(std::mem::size_of::<CaptureParams>() as u64),
                    }),
                },
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_params_match_the_shader() {
        assert_eq!(std::mem::size_of::<CaptureParams>(), 32);
    }
}
