//! Custom materials on Direct3D 11: the app's material shaders, translated to HLSL (shader model 5.0) by naga at
//! registration (`MaterialShader::hlsl`), compiled here with `D3DCompile` once per (shader, format) and kept, at
//! the shader model the device's feature level runs (4.1 on 10_1, [`TARGETS`]).
//!
//! One draw per material, its uniforms in a dynamic constant buffer at the registers `gpui::MATERIAL_BINDINGS`
//! names, which no other pipeline uses. A shader that fails to compile (one that needs shader model 5.0 on a
//! 10_1 device), or that the scene's registry doesn't know, draws the registry's fallback material (its
//! fallback colour in its shape), and is logged once. A shader that reads the backdrop binds the built-in
//! material's pyramid; without one it draws the fallback. See docs/material-shaders.md.

use super::{create_blend_state, create_depth_stencil_state, update_buffer};
use anyhow::{Context as _, Result};
use gpui::{
    MATERIAL_BINDINGS, MaterialResource, MaterialShader, MaterialUniforms, Scene, ShaderId,
};
use std::{ops::Range, slice};
use windows::{
    Win32::Graphics::{
        Direct3D::{
            D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, Fxc::D3DCompile, ID3DBlob,
        },
        Direct3D11::*,
        Dxgi::Common::DXGI_FORMAT,
    },
    core::PCSTR,
};

struct Shaders {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
}

/// The shaders for one material shader on one render target format, or that they failed (logged when they did).
struct CachedShaders {
    shader: ShaderId,
    format: DXGI_FORMAT,
    shaders: Option<Shaders>,
}

/// The state every custom material draws with, built on the first frame with one.
struct Shared {
    uniforms: ID3D11Buffer,
    blend_state: ID3D11BlendState,
    depth_stencil_state: ID3D11DepthStencilState,
}

/// Draws a window's custom materials. Holds nothing until the first one.
#[derive(Default)]
pub(super) struct CustomMaterialRenderer {
    shared: Option<Shared>,
    compiled: Vec<CachedShaders>,
}

/// The HLSL register of a material resource.
fn register(resource: MaterialResource) -> u32 {
    MATERIAL_BINDINGS
        .iter()
        .find(|binding| binding.resource == resource)
        .map_or(0, |binding| binding.hlsl)
}

impl CustomMaterialRenderer {
    /// Compiles the shaders the scene's custom materials need that aren't compiled yet (once each).
    pub fn prepare(
        &mut self,
        device: &ID3D11Device,
        scene: &Scene,
        format: DXGI_FORMAT,
    ) -> Result<()> {
        if scene.custom_materials.is_empty() {
            return Ok(());
        }
        if self.shared.is_none() {
            self.shared = Some(Shared::new(device)?);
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
        Ok(())
    }

    /// Draws custom materials `range` of the scene, all of shader `shader`. `pyramid` is the built-in material's
    /// pyramid view and capture constant buffer for this batch, when the frame captured one for it.
    pub fn draw(
        &self,
        context: &ID3D11DeviceContext,
        scene: &Scene,
        shader: ShaderId,
        range: Range<usize>,
        format: DXGI_FORMAT,
        viewport: [f32; 2],
        pyramid: Option<(&ID3D11ShaderResourceView, &ID3D11Buffer)>,
    ) -> Result<()> {
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let wanted = scene.material_shaders.get(shader);
        let reads_backdrop = wanted.is_some_and(|shader| shader.reads_backdrop);
        let own = wanted
            .filter(|_| !reads_backdrop || pyramid.is_some())
            .and_then(|shader| self.shaders(shader.id, format));
        let (shaders, pyramid) = match own {
            Some(shaders) => (shaders, pyramid.filter(|_| reads_backdrop)),
            None => match scene
                .material_shaders
                .fallback()
                .and_then(|fallback| self.shaders(fallback.id, format))
            {
                Some(shaders) => (shaders, None),
                None => return Ok(()),
            },
        };
        let material = register(MaterialResource::Material);
        // SAFETY: every object bound is alive for the call; Direct3D keeps its own references.
        unsafe {
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&shaders.vertex, None);
            context.PSSetShader(&shaders.fragment, None);
            context.OMSetBlendState(&shared.blend_state, None, 0xFFFFFFFF);
            context.OMSetDepthStencilState(&shared.depth_stencil_state, 0);
            context.VSSetConstantBuffers(
                material,
                Some(slice::from_ref(&Some(shared.uniforms.clone()))),
            );
            context.PSSetConstantBuffers(
                material,
                Some(slice::from_ref(&Some(shared.uniforms.clone()))),
            );
            if let Some((view, capture)) = pyramid {
                context.PSSetShaderResources(
                    register(MaterialResource::Pyramid),
                    Some(slice::from_ref(&Some(view.clone()))),
                );
                context.PSSetConstantBuffers(
                    register(MaterialResource::Capture),
                    Some(slice::from_ref(&Some(capture.clone()))),
                );
            }
        }
        for material in &scene.custom_materials[range] {
            let uniforms = MaterialUniforms::new(material, viewport, false);
            update_buffer(context, &shared.uniforms, slice::from_ref(&uniforms))?;
            // SAFETY: the pipeline and its constant buffer are bound above.
            unsafe { context.Draw(4, 0) };
        }
        if pyramid.is_some() {
            // The pyramid is a render target again when the next batch captures.
            // SAFETY: unbinding a slot.
            unsafe {
                context.PSSetShaderResources(register(MaterialResource::Pyramid), Some(&[None]))
            };
        }
        Ok(())
    }

    fn shaders(&self, shader: ShaderId, format: DXGI_FORMAT) -> Option<&Shaders> {
        self.compiled
            .iter()
            .find(|cached| cached.shader == shader && cached.format == format)
            .and_then(|cached| cached.shaders.as_ref())
    }

    /// Compiles `shader` unless it was compiled (or failed) before for `format`, and keeps the result.
    fn build(&mut self, device: &ID3D11Device, shader: &MaterialShader, format: DXGI_FORMAT) {
        let known = self
            .compiled
            .iter()
            .any(|cached| cached.shader == shader.id && cached.format == format);
        if known {
            return;
        }
        let shaders = compile(device, shader)
            .inspect_err(|error| {
                log::error!(
                    "material shader {:x} draws its fallback: {error:#}",
                    shader.id.0
                )
            })
            .ok();
        self.compiled.push(CachedShaders {
            shader: shader.id,
            format,
            shaders,
        });
    }
}

impl Shared {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<MaterialUniforms>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut uniforms = None;
        // SAFETY: `desc` describes a valid dynamic constant buffer (a multiple of 16 bytes).
        unsafe { device.CreateBuffer(&desc, None, Some(&mut uniforms))? };
        Ok(Self {
            uniforms: uniforms.context("creating the custom material constant buffer")?,
            blend_state: create_blend_state(device)?,
            depth_stencil_state: create_depth_stencil_state(device, D3D11_DEPTH_WRITE_MASK_ZERO)?,
        })
    }
}

/// The shader model each feature level runs, as (lowest feature level, vertex target, pixel target), highest first.
/// naga writes shader model 5.0; a 10_1 device compiles the same source as 4.1, which most materials (and the
/// fallback) fit. Add a row for another level.
const TARGETS: [(D3D_FEATURE_LEVEL, &str, &str); 2] = [
    (D3D_FEATURE_LEVEL_11_0, "vs_5_0", "ps_5_0"),
    (D3D_FEATURE_LEVEL_10_1, "vs_4_1", "ps_4_1"),
];

fn compile(device: &ID3D11Device, shader: &MaterialShader) -> Result<Shaders> {
    let hlsl = &shader.hlsl;
    // SAFETY: the device is live; `GetFeatureLevel` takes no pointers.
    let level = unsafe { device.GetFeatureLevel() };
    let (_, vertex, fragment) = TARGETS
        .into_iter()
        .find(|(lowest, _, _)| level.0 >= lowest.0)
        .context("a feature level below 10_1")?;
    let vertex = compile_stage(&hlsl.source, &hlsl.vertex, vertex)?;
    let fragment = compile_stage(&hlsl.source, &hlsl.fragment, fragment)?;
    let mut vertex_shader = None;
    let mut fragment_shader = None;
    // SAFETY: the blobs hold the bytecode `D3DCompile` produced, alive for the calls.
    unsafe {
        device.CreateVertexShader(blob_bytes(&vertex), None, Some(&mut vertex_shader))?;
        device.CreatePixelShader(blob_bytes(&fragment), None, Some(&mut fragment_shader))?;
    }
    Ok(Shaders {
        vertex: vertex_shader.context("creating the vertex shader")?,
        fragment: fragment_shader.context("creating the pixel shader")?,
    })
}

fn compile_stage(source: &str, entry_point: &str, target: &str) -> Result<ID3DBlob> {
    let entry_point = format!("{entry_point}\0");
    let target = format!("{target}\0");
    let mut code = None;
    let mut errors = None;
    // SAFETY: `source` is valid for its length, the names are NUL-terminated and outlive the call.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR(c"material".as_ptr().cast()),
            None,
            None,
            PCSTR(entry_point.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(error) = result {
        let message = errors
            .as_ref()
            .map(|blob| String::from_utf8_lossy(blob_bytes(blob)).into_owned())
            .unwrap_or_else(|| error.to_string());
        anyhow::bail!("D3DCompile {}: {message}", target.trim_end_matches('\0'));
    }
    code.context("D3DCompile returned no bytecode")
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: a blob's pointer is valid for its size for as long as the blob lives.
    unsafe { slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// The wgpu rows (`custom_materials_draw_their_shader_or_their_fallback`, `custom_materials_read_the_backdrop`) on
/// Direct3D 11, drawn by the real renderer offscreen as patch 0153's rows are (WARP on CI). Run with
/// `cargo test -p parallax-gpui-windows --features test-support --lib custom_material`.
#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::super::directx_backdrop::tests::{bounds, quad, renderer};
    use core::prelude::v1::test;
    use gpui::{
        ContentMask, Corners, CustomMaterial, MaterialShaders, MaterialTier, PaintCustomMaterial,
        Scene, ShaderId, WindowBackgroundAppearance,
    };

    const TARGET: [u32; 2] = [64, 32];
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 128, 0, 255];
    const HALF_BLUE_ON_RED: [u8; 4] = [128, 0, 127, 255];

    /// params[0] everywhere.
    const FLAT: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return i.params[0];
}
";
    /// What is behind, params[0].xy logical pixels away.
    const BEHIND: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return vec4<f32>(backdrop(i.local + i.params[0].xy, 0.0), 1.0);
}
";

    fn custom(
        x: f32,
        width: f32,
        material: CustomMaterial,
        clip_width: f32,
    ) -> PaintCustomMaterial {
        PaintCustomMaterial {
            order: 0,
            tier: MaterialTier::Full,
            corner_shape: Default::default(),
            bounds: bounds([x, 0., width, 32.]),
            content_mask: ContentMask {
                bounds: bounds([x, 0., clip_width, 32.]),
            },
            corner_radii: Corners::all(8.0.into()),
            material,
            time: 0.,
            scale: 1.,
        }
    }

    #[test]
    fn custom_materials_draw_on_direct3d() -> anyhow::Result<()> {
        let mut shaders = MaterialShaders::default();
        let flat = shaders.register(FLAT)?;
        let behind = shaders.register(BEHIND)?;
        let blue = CustomMaterial::new(flat, gpui::green()).param(0, [0., 0., 1., 1.]);
        let unknown = CustomMaterial::new(ShaderId(7), gpui::green());
        let reads = CustomMaterial::new(behind, gpui::green())
            .param(0, [24., 0., 0., 0.])
            .reach(24.);
        // (row name, material, x, width, clip width, pixel, expected colour). The window is red on the left half,
        // blue on the right. One row per rule.
        let rows: [(&str, CustomMaterial, f32, f32, f32, (u32, u32), [u8; 4]); 8] = [
            (
                "the shader's colour fills the shape",
                blue,
                16.,
                32.,
                32.,
                (20, 16),
                BLUE,
            ),
            (
                "outside the bounds the window shows",
                blue,
                16.,
                32.,
                32.,
                (2, 16),
                RED,
            ),
            (
                "a rounded corner is left out",
                blue,
                16.,
                32.,
                32.,
                (17, 1),
                RED,
            ),
            (
                "the clip bounds the material",
                blue,
                16.,
                32.,
                8.,
                (28, 16),
                RED,
            ),
            (
                "opacity mixes it with what is behind",
                blue.opacity(0.5),
                0.,
                32.,
                32.,
                (16, 16),
                HALF_BLUE_ON_RED,
            ),
            (
                "an unknown shader draws its fallback",
                unknown,
                16.,
                32.,
                32.,
                (20, 16),
                GREEN,
            ),
            (
                "it reads the backdrop out to its reach",
                reads,
                8.,
                16.,
                16.,
                (16, 16),
                BLUE,
            ),
            (
                "the frame beside it is untouched",
                reads,
                8.,
                16.,
                16.,
                (4, 16),
                RED,
            ),
        ];
        let mut renderer = renderer(TARGET)?;
        for (name, material, x, width, clip_width, (px, py), expected) in rows {
            let mut scene = Scene::default();
            scene.material_shaders = shaders.clone();
            scene.insert_primitive(quad([0., 0., 32., 32.], gpui::red(), TARGET));
            scene.insert_primitive(quad([32., 0., 32., 32.], gpui::blue(), TARGET));
            scene.insert_primitive(custom(x, width, material, clip_width));
            scene.finish();
            let image = renderer.render_to_image(&scene, WindowBackgroundAppearance::Opaque)?;
            let actual = image.get_pixel(px, py).0;
            assert!(
                actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3),
                "{name}: pixel ({px}, {py}) was {actual:?}, expected {expected:?}"
            );
        }
        Ok(())
    }
}
