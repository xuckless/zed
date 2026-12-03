//! High dynamic range output (patch 0161): the surface a window with [`gpui::DynamicRange::High`] gets, the headroom
//! it reports, and the final pass that decodes a frame for a linear surface. See Parallax's docs/hdr.md.
//!
//! Every pipeline draws and blends GPUI's gamma-encoded colours on every surface, so text, gradients and blending
//! look the same at SDR and HDR. A float surface only lets a fill's [`gpui::Background::brightness`] above 1 through.

use gpui::DynamicRange;

/// How a window's frames reach its surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceOutput {
    /// An 8-bit surface: colours stop at white.
    Standard,
    /// `Rgba16Float` in extended sRGB: the frame's encoded colours go to the surface as they are, above 1 included.
    ExtendedSrgb,
    /// `Rgba16Float` in extended linear sRGB (scRGB): the frame is drawn off screen, encoded, and a final pass decodes
    /// it onto the surface.
    ExtendedLinear,
}

/// The float surfaces a high range window can take, in preference order: (colour space the surface must list for
/// `Rgba16Float`, the output). Encoded first, since it needs no extra pass. To add one, add a row and its
/// `SurfaceOutput` arms.
const FLOAT_SURFACES: [(wgpu::SurfaceColorSpaces, SurfaceOutput); 2] = [
    (
        wgpu::SurfaceColorSpaces::EXTENDED_SRGB,
        SurfaceOutput::ExtendedSrgb,
    ),
    (
        wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        SurfaceOutput::ExtendedLinear,
    ),
];

/// The headroom a display gets when all it reports is that it can show high range (the web's
/// `(dynamic-range: high)`, no numbers): twice SDR white, which every HDR display reaches.
const COARSE_HDR_HEADROOM: f32 = 2.0;

pub(crate) const FLOAT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

impl SurfaceOutput {
    /// The output for a window of `range` on `backend`, whose surface lists `float_spaces` for `Rgba16Float`.
    /// GL (WebGL2 among it) stays standard: its surfaces have no colour space to ask for.
    pub(crate) fn choose(
        range: DynamicRange,
        backend: wgpu::Backend,
        float_spaces: wgpu::SurfaceColorSpaces,
    ) -> Self {
        match (range, backend) {
            (DynamicRange::Standard, _) | (DynamicRange::High, wgpu::Backend::Gl) => {
                SurfaceOutput::Standard
            }
            (DynamicRange::High, _) => FLOAT_SURFACES
                .iter()
                .find(|(space, _)| float_spaces.contains(*space))
                .map_or(SurfaceOutput::Standard, |(_, output)| *output),
        }
    }

    /// The surface's format: `standard`, the 8-bit format the surface prefers, or the float one.
    pub(crate) fn format(self, standard: wgpu::TextureFormat) -> wgpu::TextureFormat {
        match self {
            SurfaceOutput::Standard => standard,
            SurfaceOutput::ExtendedSrgb | SurfaceOutput::ExtendedLinear => FLOAT_FORMAT,
        }
    }

    pub(crate) fn color_space(self) -> wgpu::SurfaceColorSpace {
        match self {
            SurfaceOutput::Standard => wgpu::SurfaceColorSpace::Auto,
            SurfaceOutput::ExtendedSrgb => wgpu::SurfaceColorSpace::ExtendedSrgb,
            SurfaceOutput::ExtendedLinear => wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        }
    }

    /// How many times SDR white the window shows on a display that reports `display`: 1 on a standard surface,
    /// otherwise wgpu's tone-map headroom (Apple's EDR headroom, or Windows' peak over SDR white nits), then
    /// [`COARSE_HDR_HEADROOM`] for a display that only says it can show high range, else 1.
    pub(crate) fn headroom(self, display: &wgpu::DisplayHdrInfo) -> f32 {
        let range = match self {
            SurfaceOutput::Standard => DynamicRange::Standard,
            SurfaceOutput::ExtendedSrgb | SurfaceOutput::ExtendedLinear => DynamicRange::High,
        };
        let coarse_high = display.coarse.and_then(|coarse| coarse.high_dynamic_range) == Some(true);
        let reported = display
            .tone_map_headroom()
            .or(coarse_high.then_some(COARSE_HDR_HEADROOM))
            .unwrap_or(1.0);
        range.headroom(reported)
    }
}

/// The decode pass of [`SurfaceOutput::ExtendedLinear`] and the off-screen frame it reads. Holds nothing until the
/// first linear frame; the frame is kept across frames and rebuilt only when the size changes.
#[derive(Default)]
pub(super) struct LinearOutput {
    pipeline: Option<(bool, wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    frame: Option<EncodedFrame>,
}

struct EncodedFrame {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
}

impl LinearOutput {
    /// The off-screen frame of `size` the window draws into, encoded: (texture, view). Cheap handles, so the caller
    /// can hold them while the renderer draws.
    pub(super) fn frame(
        &mut self,
        device: &wgpu::Device,
        size: (u32, u32),
        premultiplied: bool,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        // The frame's bind group belongs to its pipeline's layout, so a new pipeline takes a new frame.
        if self
            .pipeline
            .as_ref()
            .is_some_and(|(built_for, _, _)| *built_for != premultiplied)
        {
            self.pipeline = None;
            self.frame = None;
        }
        let (_, _, layout) = self
            .pipeline
            .get_or_insert_with(|| Self::pipeline(device, premultiplied));
        let frame = match self.frame.take() {
            Some(frame) if (frame.texture.width(), frame.texture.height()) == size => frame,
            _ => {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("hdr_encoded_frame"),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FLOAT_FORMAT,
                    // Backdrops copy from it, so a frame drawn here never needs the backdrop's own off-screen frame.
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("hdr_encoded_frame"),
                    layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    }],
                });
                EncodedFrame {
                    texture,
                    view,
                    group,
                }
            }
        };
        let handles = (frame.texture.clone(), frame.view.clone());
        self.frame = Some(frame);
        handles
    }

    /// Decodes the off-screen frame onto `surface`. Nothing before the first [`LinearOutput::frame`].
    pub(super) fn decode(&self, encoder: &mut wgpu::CommandEncoder, surface: &wgpu::TextureView) {
        let (Some((_, pipeline, _)), Some(frame)) = (&self.pipeline, &self.frame) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hdr_output"),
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
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &frame.group, &[]);
        pass.draw(0..3, 0..1);
    }

    fn pipeline(
        device: &wgpu::Device,
        premultiplied: bool,
    ) -> (bool, wgpu::RenderPipeline, wgpu::BindGroupLayout) {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hdr_output"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders_hdr_output.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hdr_output"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hdr_output"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let constants = [("premultiplied", f64::from(u8::from(premultiplied)))];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hdr_output"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_hdr_output"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_hdr_output"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FLOAT_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &constants,
                    ..Default::default()
                },
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        (premultiplied, pipeline, layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_output_rows() {
        let both = wgpu::SurfaceColorSpaces::EXTENDED_SRGB
            | wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR;
        let none = wgpu::SurfaceColorSpaces::empty();
        // (name, range, backend, colour spaces listed for Rgba16Float, output)
        let rows = [
            (
                "standard stays standard",
                DynamicRange::Standard,
                wgpu::Backend::Vulkan,
                both,
                SurfaceOutput::Standard,
            ),
            (
                "high takes extended sRGB first",
                DynamicRange::High,
                wgpu::Backend::Vulkan,
                both,
                SurfaceOutput::ExtendedSrgb,
            ),
            (
                "high on WebGPU takes extended sRGB",
                DynamicRange::High,
                wgpu::Backend::BrowserWebGpu,
                wgpu::SurfaceColorSpaces::EXTENDED_SRGB,
                SurfaceOutput::ExtendedSrgb,
            ),
            (
                "high with only scRGB decodes at the end",
                DynamicRange::High,
                wgpu::Backend::Vulkan,
                wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
                SurfaceOutput::ExtendedLinear,
            ),
            (
                "high without a float surface stays standard",
                DynamicRange::High,
                wgpu::Backend::Vulkan,
                none,
                SurfaceOutput::Standard,
            ),
            (
                "high on GL stays standard",
                DynamicRange::High,
                wgpu::Backend::Gl,
                both,
                SurfaceOutput::Standard,
            ),
        ];
        for (name, range, backend, spaces, expected) in rows {
            assert_eq!(
                SurfaceOutput::choose(range, backend, spaces),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn headroom_rows() {
        let edr = wgpu::DisplayHdrInfo {
            headroom: Some(wgpu::DisplayHeadroom {
                current: Some(4.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let nits = wgpu::DisplayHdrInfo {
            luminance: Some(wgpu::DisplayLuminance {
                max_nits: Some(600.0),
                sdr_white_nits: Some(200.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let coarse = |high| wgpu::DisplayHdrInfo {
            coarse: Some(wgpu::DisplayCoarseRange {
                high_dynamic_range: Some(high),
                gamut: None,
            }),
            ..Default::default()
        };
        let unknown = wgpu::DisplayHdrInfo::default();
        // (name, output, display, headroom)
        let rows = [
            (
                "a standard surface on an EDR display",
                SurfaceOutput::Standard,
                edr.clone(),
                1.0,
            ),
            ("EDR headroom", SurfaceOutput::ExtendedSrgb, edr, 4.0),
            (
                "peak over SDR white nits",
                SurfaceOutput::ExtendedLinear,
                nits,
                3.0,
            ),
            (
                "a display that only says it is HDR",
                SurfaceOutput::ExtendedSrgb,
                coarse(true),
                COARSE_HDR_HEADROOM,
            ),
            (
                "a display that says it is SDR",
                SurfaceOutput::ExtendedSrgb,
                coarse(false),
                1.0,
            ),
            (
                "a display that reports nothing",
                SurfaceOutput::ExtendedSrgb,
                unknown,
                1.0,
            ),
        ];
        for (name, output, display, expected) in rows {
            assert_eq!(output.headroom(&display), expected, "{name}");
        }
    }
}
