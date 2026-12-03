//! Custom materials on Metal: the app's material shaders, translated to MSL by naga at registration
//! (`MaterialShader::msl`), compiled here with `newLibraryWithSource` once per (shader, pixel format) and kept.
//!
//! One draw per material, its uniforms passed with `setVertexBytes`/`setFragmentBytes` at the slots
//! `gpui::MATERIAL_BINDINGS` names. A shader that fails to compile, or that the scene's registry doesn't know,
//! draws the registry's fallback material (its fallback colour in its shape), and is logged once. A shader that
//! reads the backdrop is a reading batch of metal_backdrop.rs: it binds the pyramid captured for it; without one (off
//! screen, an unreadable drawable) it draws the fallback.
//! See docs/material-shaders.md.

use super::build_pipeline_state;
use gpui::{
    MATERIAL_BINDINGS, MaterialResource, MaterialShader, MaterialUniforms, Scene, ShaderId,
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPipelineState,
};
use std::{mem, ops::Range, ptr};

/// A pipeline for one shader in one pixel format, or that it failed (logged when it did).
struct CachedPipeline {
    shader: ShaderId,
    format: MTLPixelFormat,
    pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
}

/// Draws a window's custom materials. Holds nothing until the first one.
#[derive(Default)]
pub(super) struct CustomMaterialRenderer {
    pipelines: Vec<CachedPipeline>,
}

/// The Metal argument index of a material resource.
fn slot(resource: MaterialResource) -> usize {
    MATERIAL_BINDINGS
        .iter()
        .find(|binding| binding.resource == resource)
        .map_or(0, |binding| binding.metal as usize)
}

impl CustomMaterialRenderer {
    /// Compiles the pipelines the scene's custom materials need that aren't compiled yet (once each).
    pub fn prepare(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        scene: &Scene,
        format: MTLPixelFormat,
    ) {
        if scene.custom_materials.is_empty() {
            return;
        }
        let shaders = &scene.material_shaders;
        let mut previous = None;
        for material in &scene.custom_materials {
            let id = material.material.shader;
            if previous == Some(id) {
                continue;
            }
            previous = Some(id);
            if let Some(shader) = shaders.get(id) {
                self.build(device, shader, format);
            }
        }
        if let Some(fallback) = shaders.fallback() {
            self.build(device, fallback, format);
        }
    }

    /// Draws custom materials `range` of the scene, all of shader `shader`. `pyramid` is the built-in material's
    /// pyramid texture and the prelude's `PreludeCapture` for this batch, when the frame captured one for it
    /// (metal_backdrop.rs).
    pub fn draw(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        scene: &Scene,
        shader: ShaderId,
        range: Range<usize>,
        format: MTLPixelFormat,
        viewport: [f32; 2],
        pyramid: Option<(&ProtocolObject<dyn objc2_metal::MTLTexture>, &[f32; 8])>,
    ) {
        let wanted = scene.material_shaders.get(shader);
        let reads_backdrop = wanted.is_some_and(|shader| shader.reads_backdrop);
        let own = wanted
            .filter(|_| !reads_backdrop || pyramid.is_some())
            .and_then(|shader| self.pipeline(shader.id, format));
        let (pipeline, pyramid) = match own {
            Some(pipeline) => (pipeline, pyramid.filter(|_| reads_backdrop)),
            None => match scene
                .material_shaders
                .fallback()
                .and_then(|fallback| self.pipeline(fallback.id, format))
            {
                Some(pipeline) => (pipeline, None),
                None => return,
            },
        };
        encoder.setRenderPipelineState(pipeline);
        if let Some((texture, capture)) = pyramid {
            // SAFETY: Metal copies the bytes; `capture` is the prelude's `PreludeCapture` (eight f32s), which the
            // pyramid's owner fills, and the texture lives in the renderer past the frame.
            unsafe {
                encoder.setFragmentTexture_atIndex(Some(texture), slot(MaterialResource::Pyramid));
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(capture).cast(),
                    mem::size_of_val(capture),
                    slot(MaterialResource::Capture),
                );
            }
        }
        let index = slot(MaterialResource::Material);
        for material in &scene.custom_materials[range] {
            let uniforms = MaterialUniforms::new(material, viewport, false);
            // SAFETY: Metal copies the bytes, which are the prelude's `PreludeMaterial` (`MaterialUniforms` is its
            // layout), at the slot the translated shader reads it from in both stages.
            unsafe {
                encoder.setVertexBytes_length_atIndex(
                    ptr::NonNull::from(&uniforms).cast(),
                    mem::size_of::<MaterialUniforms>(),
                    index,
                );
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(&uniforms).cast(),
                    mem::size_of::<MaterialUniforms>(),
                    index,
                );
                encoder.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                );
            }
        }
    }

    fn pipeline(
        &self,
        shader: ShaderId,
        format: MTLPixelFormat,
    ) -> Option<&ProtocolObject<dyn MTLRenderPipelineState>> {
        self.pipelines
            .iter()
            .find(|cached| cached.shader == shader && cached.format == format)
            .and_then(|cached| cached.pipeline.as_deref())
    }

    /// Compiles `shader` for `format` unless it was compiled (or failed) before, and keeps the result.
    fn build(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        shader: &MaterialShader,
        format: MTLPixelFormat,
    ) {
        let known = self
            .pipelines
            .iter()
            .any(|cached| cached.shader == shader.id && cached.format == format);
        if known {
            return;
        }
        let msl = &shader.msl;
        let pipeline = device
            .newLibraryWithSource_options_error(
                &NSString::from_str(&msl.source),
                Some(&objc2_metal::MTLCompileOptions::new()),
            )
            .map_err(|error| anyhow::anyhow!("{}", error.localizedDescription()))
            .and_then(|library| {
                build_pipeline_state(
                    device,
                    &library,
                    "custom_material",
                    &msl.vertex,
                    &msl.fragment,
                    format,
                    true,
                )
            })
            .inspect_err(|error| {
                log::error!(
                    "material shader {:x} draws its fallback: {error:#}",
                    shader.id.0
                )
            })
            .ok();
        self.pipelines.push(CachedPipeline {
            shader: shader.id,
            format,
            pipeline,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::{InstanceBufferPool, MetalRenderer};
    use gpui::{
        Bounds, ContentMask, Corners, CustomMaterial, DevicePixels, Hsla, MaterialShaders,
        MaterialTier, PaintCustomMaterial, Quad, Scene, ShaderId, point, size,
    };
    use parking_lot::Mutex;
    use std::sync::Arc;

    /// A material that draws params[0] everywhere.
    const FLAT: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return i.params[0];
}
";

    fn quad(x: f32, width: f32, color: Hsla) -> Quad {
        let bounds = Bounds::new(point(x.into(), 0.0.into()), size(width.into(), 32.0.into()));
        Quad {
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            ..Default::default()
        }
    }

    /// What is behind the element, `params[0].xy` logical pixels away, as it is.
    const BEHIND: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return vec4<f32>(backdrop(i.local + i.params[0].xy, 0.0), 1.0);
}
";

    /// The wgpu rows of `custom_materials_read_the_backdrop`, on Metal: a custom material that reads the backdrop
    /// shares the built-in material's capture, sees what was drawn before it out to its reach, and leaves the frame
    /// around it untouched.
    #[test]
    fn custom_materials_read_the_backdrop() -> anyhow::Result<()> {
        const RED: [u8; 4] = [255, 0, 0, 255];
        const BLUE: [u8; 4] = [0, 0, 255, 255];
        let mut shaders = MaterialShaders::default();
        let behind = shaders.register(BEHIND)?;
        // (row name, offset read, reach, pixel, expected colour). The window is red on the left half, blue on the
        // right; the material covers x 8..24.
        let rows: [(&str, f32, f32, (u32, u32), [u8; 4]); 3] = [
            ("it shows what is behind it", 0., 0., (16, 16), RED),
            ("it reads out to its reach", 24., 24., (16, 16), BLUE),
            ("the frame beside it is untouched", 24., 24., (40, 16), BLUE),
        ];
        // On the SDR surface and the high range one (patch 0160: the pipeline and pyramid follow its format).
        for range in [gpui::DynamicRange::Standard, gpui::DynamicRange::High] {
            let mut renderer = MetalRenderer::new_headless_with_range(
                Arc::new(Mutex::new(InstanceBufferPool::default())),
                range,
            )?;
            for (name, offset, reach, (x, y), expected) in rows {
                let mut scene = Scene::default();
                scene.material_shaders = shaders.clone();
                scene.insert_primitive(quad(0., 32., gpui::red()));
                scene.insert_primitive(quad(32., 32., gpui::blue()));
                let bounds = Bounds::new(
                    point(8.0.into(), 0.0.into()),
                    size(16.0.into(), 32.0.into()),
                );
                scene.insert_primitive(PaintCustomMaterial {
                    order: 0,
                    tier: MaterialTier::Full,
                    corner_shape: Default::default(),
                    bounds,
                    content_mask: ContentMask { bounds },
                    corner_radii: Corners::all(8.0.into()),
                    material: CustomMaterial::new(behind, gpui::green())
                        .param(0, [offset, 0., 0., 0.])
                        .reach(reach),
                    time: 0.,
                    scale: 1.,
                });
                scene.finish();
                let image = renderer
                    .render_scene_to_image(&scene, size(DevicePixels(64), DevicePixels(32)))?;
                let actual = image.get_pixel(x, y).0;
                assert!(
                    actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3),
                    "{name} ({range:?}): pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
                );
            }
        }
        Ok(())
    }

    /// The wgpu rows of `custom_materials_draw_their_shader_or_their_fallback`, on Metal: the MSL naga wrote at
    /// registration, compiled with `newLibraryWithSource`.
    #[test]
    fn custom_materials_draw_their_shader_or_their_fallback() -> anyhow::Result<()> {
        const RED: [u8; 4] = [255, 0, 0, 255];
        const BLUE: [u8; 4] = [0, 0, 255, 255];
        const GREEN: [u8; 4] = [0, 128, 0, 255];
        const HALF_BLUE_ON_RED: [u8; 4] = [128, 0, 127, 255];
        let mut shaders = MaterialShaders::default();
        let flat = shaders.register(FLAT)?;
        let blue = CustomMaterial::new(flat, gpui::green()).param(0, [0., 0., 1., 1.]);
        let unknown = CustomMaterial::new(ShaderId(7), gpui::green());
        // (row name, material, clip width, pixel, expected colour). One row per rule.
        let rows: [(&str, CustomMaterial, f32, (u32, u32), [u8; 4]); 6] = [
            (
                "the shader's colour fills the shape",
                blue,
                64.,
                (32, 16),
                BLUE,
            ),
            (
                "outside the bounds the window shows",
                blue,
                64.,
                (2, 16),
                RED,
            ),
            ("a rounded corner is left out", blue, 64., (17, 1), RED),
            ("the clip bounds the material", blue, 24., (44, 16), RED),
            (
                "opacity mixes it with what is behind",
                blue.opacity(0.5),
                64.,
                (32, 16),
                HALF_BLUE_ON_RED,
            ),
            (
                "an unknown shader draws its fallback",
                unknown,
                64.,
                (32, 16),
                GREEN,
            ),
        ];
        let mut renderer =
            MetalRenderer::new_headless(Arc::new(Mutex::new(InstanceBufferPool::default())))?;
        for (name, material, clip_width, (x, y), expected) in rows {
            let mut scene = Scene::default();
            scene.material_shaders = shaders.clone();
            scene.insert_primitive(quad(0., 64., gpui::red()));
            let bounds = Bounds::new(
                point(16.0.into(), 0.0.into()),
                size(32.0.into(), 32.0.into()),
            );
            let mut clip = bounds;
            clip.size.width = clip_width.into();
            scene.insert_primitive(PaintCustomMaterial {
                order: 0,
                tier: MaterialTier::Full,
                corner_shape: Default::default(),
                bounds,
                content_mask: ContentMask { bounds: clip },
                corner_radii: Corners::all(8.0.into()),
                material,
                time: 0.,
                scale: 1.,
            });
            scene.finish();
            let image =
                renderer.render_scene_to_image(&scene, size(DevicePixels(64), DevicePixels(32)))?;
            let actual = image.get_pixel(x, y).0;
            assert!(
                actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3),
                "{name}: pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
            );
        }
        Ok(())
    }
}
