//! Custom materials on wgpu: the app's material shaders (`gpui::MaterialShader`), drawn one rounded rectangle per
//! draw call with the material's uniforms at a dynamic offset.
//!
//! Registration parsed and validated each shader with the naga wgpu uses; here each is turned into a pipeline once
//! per (shader, surface format, alpha mode) and kept. A shader whose pipeline fails, or that the scene's registry
//! doesn't know, draws the registry's fallback material (its fallback colour in its shape), and is logged once.
//! A shader that reads the backdrop binds the built-in material's pyramid (`backdrop.rs`) as group 1.
//! See docs/material-shaders.md.

use gpui::{MaterialShader, MaterialUniforms, Scene, ShaderId};
use std::future::Future as _;
use std::num::NonZeroU64;
use std::ops::Range;

/// A pipeline for one shader on one target, or why there is none.
enum Compiled {
    Ready(wgpu::RenderPipeline),
    /// It failed (logged when it did); the fallback draws instead.
    Failed,
}

struct CachedPipeline {
    shader: ShaderId,
    /// Built against the pyramid layout of its time: rebuilt when that changes.
    reads_backdrop: bool,
    format: wgpu::TextureFormat,
    premultiplied_alpha: bool,
    compiled: Compiled,
}

/// The uniform buffer holding one `MaterialUniforms` per custom material of the frame, and its bind group.
struct Uniforms {
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
    slots: usize,
}

/// What the pipelines bind, built on the first frame with a custom material.
struct Layouts {
    material: wgpu::BindGroupLayout,
    /// Group 0 only.
    plain: wgpu::PipelineLayout,
    /// Group 0 and the backdrop pyramid (that layout) as group 1.
    reading: Option<(wgpu::BindGroupLayout, wgpu::PipelineLayout)>,
}

/// The GPU pieces a custom material pipeline is built against.
pub(super) struct Target<'a> {
    pub device: &'a wgpu::Device,
    pub format: wgpu::TextureFormat,
    pub premultiplied_alpha: bool,
    /// The built-in material's pyramid layout, for shaders that read the backdrop.
    pub pyramid_layout: Option<&'a wgpu::BindGroupLayout>,
}

/// Draws a window's custom materials. Holds nothing until the first one.
#[derive(Default)]
pub(super) struct CustomMaterialRenderer {
    layouts: Option<Layouts>,
    pipelines: Vec<CachedPipeline>,
    uniforms: Option<Uniforms>,
    uniform_stride: u64,
    /// Scratch kept across frames, so a frame allocates nothing once warm.
    uniform_bytes: Vec<u8>,
}

impl CustomMaterialRenderer {
    /// Writes the frame's material uniforms and builds the pipelines its shaders need (once each).
    pub fn prepare(
        &mut self,
        target: &Target<'_>,
        queue: &wgpu::Queue,
        scene: &Scene,
        viewport: [f32; 2],
    ) {
        if scene.custom_materials.is_empty() {
            return;
        }
        let device = target.device;
        let layouts = self.layouts.get_or_insert_with(|| Layouts::new(device));
        // The built-in material rebuilds its pyramid layout with its pipelines (a new format or alpha mode); the
        // pipelines that bind it follow.
        if let Some(pyramid) = target.pyramid_layout
            && layouts
                .reading
                .as_ref()
                .is_none_or(|(built_for, _)| built_for != pyramid)
        {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("custom_material_reading_layout"),
                bind_group_layouts: &[Some(&layouts.material), Some(pyramid)],
                immediate_size: 0,
            });
            layouts.reading = Some((pyramid.clone(), layout));
            self.pipelines.retain(|cached| !cached.reads_backdrop);
        }

        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        self.uniform_stride =
            (std::mem::size_of::<MaterialUniforms>() as u64).next_multiple_of(alignment);
        let count = scene.custom_materials.len();
        if self
            .uniforms
            .as_ref()
            .is_none_or(|uniforms| uniforms.slots < count)
        {
            self.uniforms = Some(Uniforms::new(
                device,
                &layouts.material,
                self.uniform_stride,
                count.next_power_of_two(),
            ));
        }
        self.uniform_bytes.clear();
        for material in &scene.custom_materials {
            let start = self.uniform_bytes.len();
            let uniforms = MaterialUniforms::new(material, viewport, target.premultiplied_alpha);
            self.uniform_bytes.extend_from_slice(uniforms.as_bytes());
            self.uniform_bytes
                .resize(start + self.uniform_stride as usize, 0);
        }
        if let Some(uniforms) = &self.uniforms {
            queue.write_buffer(&uniforms.buffer, 0, &self.uniform_bytes);
        }

        let mut previous = None;
        for material in &scene.custom_materials {
            let id = material.material.shader;
            if previous == Some(id) {
                continue;
            }
            previous = Some(id);
            if let Some(shader) = scene.material_shaders.get(id)
                && self.compiled(id, target).is_none()
            {
                self.build(shader, target);
            }
        }
        if let Some(fallback) = scene.material_shaders.fallback()
            && self.compiled(fallback.id, target).is_none()
        {
            self.build(fallback, target);
        }
    }

    /// Draws custom materials `range` of the scene, all of shader `shader`, into the pass. `pyramid` is the
    /// built-in material's pyramid group and offset for this batch, when the frame captured one for it.
    pub fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        scene: &Scene,
        shader: ShaderId,
        range: Range<usize>,
        target: &Target<'_>,
        pyramid: Option<(&wgpu::BindGroup, wgpu::DynamicOffset)>,
    ) {
        let Some(uniforms) = &self.uniforms else {
            return;
        };
        let wanted = scene.material_shaders.get(shader);
        let reads_backdrop = wanted.is_some_and(|shader| shader.reads_backdrop);
        // The shader, unless it can't draw: unknown, failed, or reading a backdrop that wasn't captured.
        let own = wanted
            .filter(|_| !reads_backdrop || pyramid.is_some())
            .and_then(|shader| self.compiled(shader.id, target))
            .and_then(|compiled| match compiled {
                Compiled::Ready(pipeline) => Some(pipeline),
                Compiled::Failed => None,
            });
        let (pipeline, pyramid) = match own {
            Some(pipeline) => (pipeline, pyramid.filter(|_| reads_backdrop)),
            None => {
                let fallback = scene
                    .material_shaders
                    .fallback()
                    .and_then(|fallback| self.compiled(fallback.id, target));
                match fallback {
                    Some(Compiled::Ready(pipeline)) => (pipeline, None),
                    Some(Compiled::Failed) | None => return,
                }
            }
        };
        pass.set_pipeline(pipeline);
        if let Some((group, offset)) = pyramid {
            pass.set_bind_group(1, group, &[offset]);
        }
        for index in range {
            let offset = index as u64 * self.uniform_stride;
            pass.set_bind_group(0, &uniforms.group, &[offset as wgpu::DynamicOffset]);
            pass.draw(0..4, 0..1);
        }
    }

    fn compiled(&self, shader: ShaderId, target: &Target<'_>) -> Option<&Compiled> {
        self.pipelines
            .iter()
            .find(|cached| {
                cached.shader == shader
                    && cached.format == target.format
                    && cached.premultiplied_alpha == target.premultiplied_alpha
            })
            .map(|cached| &cached.compiled)
    }

    /// Builds `shader`'s pipeline for `target` and keeps it, or keeps that it failed.
    fn build(&mut self, shader: &MaterialShader, target: &Target<'_>) {
        let Some(layouts) = &self.layouts else {
            return;
        };
        let layout = match (shader.reads_backdrop, &layouts.reading) {
            (false, _) => Some(&layouts.plain),
            (true, reading) => reading.as_ref().map(|(_, layout)| layout),
        };
        let compiled = match layout {
            Some(layout) => match create_pipeline(target, layout, shader) {
                Ok(pipeline) => Compiled::Ready(pipeline),
                Err(error) => {
                    log::error!(
                        "material shader {:x} draws its fallback: {error}",
                        shader.id.0
                    );
                    Compiled::Failed
                }
            },
            // No pyramid on this renderer yet: try again once there is one.
            None => return,
        };
        self.pipelines.push(CachedPipeline {
            shader: shader.id,
            reads_backdrop: shader.reads_backdrop,
            format: target.format,
            premultiplied_alpha: target.premultiplied_alpha,
            compiled,
        });
    }
}

impl Layouts {
    fn new(device: &wgpu::Device) -> Self {
        let material = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("custom_material_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(
                        std::mem::size_of::<MaterialUniforms>() as u64
                    ),
                },
                count: None,
            }],
        });
        let plain = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("custom_material_plain_layout"),
            bind_group_layouts: &[Some(&material)],
            immediate_size: 0,
        });
        Self {
            material,
            plain,
            reading: None,
        }
    }
}

impl Uniforms {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        stride: u64,
        slots: usize,
    ) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("custom_material_uniforms"),
            size: stride * slots as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("custom_material_uniforms"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(std::mem::size_of::<MaterialUniforms>() as u64),
                }),
            }],
        });
        Self {
            buffer,
            group,
            slots,
        }
    }
}

/// Builds the pipeline, catching the device's validation error instead of letting it fail the frame.
fn create_pipeline(
    target: &Target<'_>,
    layout: &wgpu::PipelineLayout,
    shader: &MaterialShader,
) -> Result<wgpu::RenderPipeline, wgpu::Error> {
    let device = target.device;
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("custom_material"),
        source: wgpu::ShaderSource::Wgsl(shader.wgsl.as_str().into()),
    });
    let blend = if target.premultiplied_alpha {
        wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
    } else {
        wgpu::BlendState::ALPHA_BLENDING
    };
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("custom_material"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("prelude_vertex"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("prelude_fragment"),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        // Depth tested like the built-in material: an opaque quad painted over it hides it. It writes no depth.
        depth_stencil: Some(wgpu::DepthStencilState {
            format: super::DEPTH_FORMAT,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    // Native wgpu reports the scope's error at once; a browser answers later, so there it is not waited for (the
    // shader validated at registration, and the device logs anything else).
    let mut popped = std::pin::pin!(scope.pop());
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match popped.as_mut().poll(&mut context) {
        std::task::Poll::Ready(Some(error)) => Err(error),
        std::task::Poll::Ready(None) | std::task::Poll::Pending => Ok(pipeline),
    }
}
