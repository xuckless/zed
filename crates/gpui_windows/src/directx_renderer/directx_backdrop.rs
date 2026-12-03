//! Backdrop materials on Direct3D 11 (patch 0153): a batch of backdrops copies the part of the back buffer it reads
//! into its pyramid texture, builds the copy's blur pyramid by drawing each mip level from the one above, and draws
//! its materials from it (`material.hlsl`, ported from the owner's glass shader (private) @ 8bba8d9). The decisions
//! are plain values in `backdrop_plan.rs`, the same rules as patch 0151's wgpu renderer. docs/material-directx.md.
//!
//! Cost rules: only the batch's reach rect is copied and blurred, and only the levels its frost reads are built; the
//! levels halve, so blurring happens on downsampled copies; one pyramid serves the whole batch; a batch whose
//! content behind is unchanged since its pyramid was built skips the copy and the blur; pyramids grow in granules
//! and are kept across frames, so nothing is allocated per frame once they fit.

use std::hash::{DefaultHasher, Hasher};

use super::backdrop_plan::{self, MAX_LEVELS};
use super::*;

/// Mip levels a pyramid has: level 0 plus [`MAX_LEVELS`].
const MIPS: usize = MAX_LEVELS as usize + 1;

pub(super) struct BackdropPipelines {
    material: PipelineState<PaintBackdrop>,
    pyramid_vertex: ID3D11VertexShader,
    pyramid_fragment: ID3D11PixelShader,
    pyramid_blend: ID3D11BlendState,
    params: Option<ID3D11Buffer>,
    /// One per backdrop batch of a frame, in batch order, kept across frames.
    pyramids: Vec<Pyramid>,
    /// A path batch's GPU records, gathered to hash them ([`Behind::add`]); kept across frames.
    pub(super) paths: PathScratch,
}

/// The paints, curves and tiles of a batch of paths, as the renderer uploads them.
pub(super) type PathScratch = (Vec<PathPaint>, Vec<PathCurve>, Vec<PathTile>);

/// A batch's pyramid texture, its level 0 the captured rect at the top-left, and a view per mip level.
struct Pyramid {
    size: [u32; 2],
    texture: ID3D11Texture2D,
    targets: [Option<ID3D11RenderTargetView>; MIPS],
    levels: [Option<ID3D11ShaderResourceView>; MIPS],
    all_levels: Option<ID3D11ShaderResourceView>,
    /// The key of what the texture holds ([`backdrop_plan::needs_capture`]).
    built: Option<u64>,
}

/// `BackdropParams` in material.hlsl (patch 0151's `CaptureParams`).
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
struct BackdropParams {
    origin: [f32; 2],
    size: [f32; 2],
    valid: [f32; 2],
    max_lod: f32,
    pad: f32,
}

impl BackdropPipelines {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let pyramid_vertex = {
            let raw_shader =
                RawShaderBytes::new(ShaderModule::BackdropPyramid, ShaderTarget::Vertex)?;
            create_vertex_shader(device, raw_shader.as_bytes())?
        };
        let pyramid_fragment = {
            let raw_shader =
                RawShaderBytes::new(ShaderModule::BackdropPyramid, ShaderTarget::Fragment)?;
            create_fragment_shader(device, raw_shader.as_bytes())?
        };
        Ok(Self {
            material: PipelineState::new(
                device,
                "backdrop_pipeline",
                ShaderModule::BackdropMaterial,
                4,
                create_blend_state(device)?,
            )?,
            pyramid_vertex,
            pyramid_fragment,
            pyramid_blend: create_opaque_blend_state(device)?,
            params: create_constant_buffer::<BackdropParams>(device)?,
            pyramids: Vec::new(),
            paths: Default::default(),
        })
    }

    pub(super) fn upload(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        backdrops: &[PaintBackdrop],
    ) -> Result<()> {
        if backdrops.is_empty() {
            return Ok(());
        }
        self.material
            .update_buffer(device, device_context, backdrops)
    }
}

impl Pyramid {
    /// Batch `index`'s pyramid, grown when a capture doesn't fit it (never shrunk).
    fn for_batch<'a>(
        pyramids: &'a mut Vec<Self>,
        index: usize,
        device: &ID3D11Device,
        extent: [u32; 2],
    ) -> Result<&'a mut Self> {
        let fits = pyramids
            .get(index)
            .is_some_and(|pyramid| pyramid.size[0] >= extent[0] && pyramid.size[1] >= extent[1]);
        if !fits {
            let size = match pyramids.get(index) {
                Some(pyramid) => [
                    extent[0].max(pyramid.size[0]),
                    extent[1].max(pyramid.size[1]),
                ],
                None => extent,
            };
            let pyramid = Self::new(device, size)?;
            match pyramids.get_mut(index) {
                Some(slot) => *slot = pyramid,
                None => pyramids.push(pyramid),
            }
        }
        pyramids.get_mut(index).context("pyramid missing")
    }

    fn new(device: &ID3D11Device, size: [u32; 2]) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0],
            Height: size[1],
            MipLevels: MIPS as u32,
            ArraySize: 1,
            Format: RENDER_TARGET_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.context("creating a backdrop pyramid")?;
        let mut targets: [Option<ID3D11RenderTargetView>; MIPS] = Default::default();
        let mut levels: [Option<ID3D11ShaderResourceView>; MIPS] = Default::default();
        for mip in 0..MIPS {
            let target_desc = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: RENDER_TARGET_FORMAT,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_RTV {
                        MipSlice: mip as u32,
                    },
                },
            };
            unsafe {
                device.CreateRenderTargetView(
                    &texture,
                    Some(&target_desc),
                    Some(&mut targets[mip]),
                )?;
                device.CreateShaderResourceView(
                    &texture,
                    Some(&level_view_desc(mip as u32, 1)),
                    Some(&mut levels[mip]),
                )?;
            }
        }
        let mut all_levels = None;
        unsafe {
            device.CreateShaderResourceView(
                &texture,
                Some(&level_view_desc(0, MIPS as u32)),
                Some(&mut all_levels),
            )?
        };
        Ok(Self {
            size,
            texture,
            targets,
            levels,
            all_levels,
            built: None,
        })
    }
}

fn level_view_desc(most_detailed: u32, count: u32) -> D3D11_SHADER_RESOURCE_VIEW_DESC {
    D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: RENDER_TARGET_FORMAT,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: most_detailed,
                MipLevels: count,
            },
        },
    }
}

/// What has been drawn before the current batch, for the pyramid's key, and how many backdrop batches before it
/// captured (its pyramid slot: a batch wholly off the target captures nothing and takes no slot).
pub(super) struct Behind {
    rows: Rows,
    batch: usize,
    target: [u32; 2],
}

/// A running hash of every drawn batch's instance rows, or `Uncacheable` once a batch drew something its rows don't
/// describe. `Unused` when the scene has no backdrop, so a frame without glass hashes nothing.
enum Rows {
    Unused,
    Hashed(DefaultHasher),
    Uncacheable,
}

impl Behind {
    pub(super) fn new(scene: &Scene, target: [u32; 2], opaque: bool) -> Self {
        let rows = match scene.backdrops.is_empty() && scene.custom_materials.is_empty() {
            true => Rows::Unused,
            false => {
                let mut hasher = DefaultHasher::new();
                hasher.write_u32(target[0]);
                hasher.write_u32(target[1]);
                hasher.write_u8(opaque as u8);
                Rows::Hashed(hasher)
            }
        };
        Behind {
            rows,
            batch: 0,
            target,
        }
    }

    /// Adds a drawn batch. One arm per batch kind: the rows a kind is drawn from (a path's paint, curves and tiles,
    /// gathered in `paths`; a native view's hole, its bounds and clip), or `Uncacheable` for a kind newer than this
    /// renderer.
    pub(super) fn add(&mut self, scene: &Scene, batch: &PrimitiveBatch, paths: &mut PathScratch) {
        let rows = match batch {
            PrimitiveBatch::Shadows(range) => Some(row_bytes(&scene.shadows[range.clone()])),
            PrimitiveBatch::Quads(range) => Some(row_bytes(&scene.quads[range.clone()])),
            PrimitiveBatch::Underlines(range) => Some(row_bytes(&scene.underlines[range.clone()])),
            PrimitiveBatch::MonochromeSprites { range, .. } => {
                Some(row_bytes(&scene.monochrome_sprites[range.clone()]))
            }
            PrimitiveBatch::SubpixelSprites { range, .. } => {
                Some(row_bytes(&scene.subpixel_sprites[range.clone()]))
            }
            PrimitiveBatch::PolychromeSprites { range, .. } => {
                Some(row_bytes(&scene.polychrome_sprites[range.clone()]))
            }
            PrimitiveBatch::Backdrops(range) => Some(row_bytes(&scene.backdrops[range.clone()])),
            // A custom material draws from its uniforms and shader only (patch 0154).
            PrimitiveBatch::CustomMaterials { shader, range } => {
                if let Rows::Hashed(hasher) = &mut self.rows {
                    hasher.write_u64(shader.0);
                    for material in &scene.custom_materials[range.clone()] {
                        hasher.write(MaterialUniforms::new(material, [0., 0.], false).as_bytes());
                    }
                }
                Some(&[][..])
            }
            // This renderer draws nothing for surfaces.
            PrimitiveBatch::Surfaces(_) => Some(&[][..]),
            PrimitiveBatch::Paths(range) => {
                if let Rows::Hashed(hasher) = &mut self.rows {
                    let (paints, curves, tiles) = paths;
                    paints.clear();
                    curves.clear();
                    tiles.clear();
                    for path in &scene.paths[range.clone()] {
                        path.append_to(paints, curves, tiles);
                    }
                    hasher.write(row_bytes(paints));
                    hasher.write(row_bytes(curves));
                    hasher.write(row_bytes(tiles));
                }
                Some(&[][..])
            }
            PrimitiveBatch::NativeViews(range) => {
                if let Rows::Hashed(hasher) = &mut self.rows {
                    for view in &scene.native_views[range.clone()] {
                        hasher.write(row_bytes(&[view.bounds, view.content_mask.bounds]));
                    }
                }
                Some(&[][..])
            }
            // Kinds newer than this renderer.
            _ => None,
        };
        // A batch that reads the backdrop takes a pyramid slot only when its capture lies on screen (patch 0153).
        if backdrop_plan::reads(scene, batch)
            .and_then(|(reach, blur)| backdrop_plan::capture_reach(reach, blur, self.target))
            .is_some()
        {
            self.batch += 1;
        }
        match (&mut self.rows, rows) {
            (Rows::Hashed(hasher), Some(rows)) => hasher.write(rows),
            (state @ Rows::Hashed(_), None) => *state = Rows::Uncacheable,
            (Rows::Unused | Rows::Uncacheable, _) => {}
        }
    }

    /// The key of a pyramid captured at `capture` after what has been drawn so far.
    fn key(&self, capture: &backdrop_plan::Capture) -> Option<u64> {
        match &self.rows {
            Rows::Hashed(hasher) => {
                let mut hasher = hasher.clone();
                capture
                    .origin
                    .iter()
                    .chain(&capture.size)
                    .chain(std::iter::once(&capture.levels))
                    .for_each(|v| hasher.write_u32(*v));
                Some(hasher.finish())
            }
            Rows::Unused | Rows::Uncacheable => None,
        }
    }
}

/// A scene's instance rows as bytes.
fn row_bytes<T: Copy>(rows: &[T]) -> &[u8] {
    // SAFETY: the scene's instance rows (`Quad`, `Shadow`, `Underline`, the sprites, `PaintBackdrop`, the paths'
    // `PathPaint`, `PathCurve` and `PathTile`, a native view's `Bounds`) are `repr(C)` structs of 4-byte fields,
    // padding included as named fields, so every byte is initialised; the renderer uploads these same bytes to the GPU.
    unsafe { slice::from_raw_parts(rows.as_ptr().cast::<u8>(), std::mem::size_of_val(rows)) }
}

impl DirectXRenderer {
    /// What this renderer's device draws of a backdrop material.
    pub(crate) fn gpu_tier(&self) -> GpuTier {
        let Some(devices) = self.devices.as_ref() else {
            return GpuTier::None;
        };
        let feature_level_11 =
            unsafe { devices.device.GetFeatureLevel() }.0 >= D3D_FEATURE_LEVEL_11_0.0;
        let software = unsafe { devices.adapter.GetDesc1() }.is_ok_and(|desc| {
            backdrop_plan::software_adapter(
                desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
                desc.VendorId,
                desc.DeviceId,
            )
        });
        backdrop_plan::gpu_tier(feature_level_11, software)
    }

    /// Draws one batch of backdrops over what has been drawn so far, at the batch's depth.
    pub(super) fn draw_backdrops(
        &mut self,
        scene: &Scene,
        range: Range<usize>,
        depth: f32,
        behind: &Behind,
    ) -> Result<()> {
        let Some(capture) =
            backdrop_plan::capture(&scene.backdrops[range.clone()], [self.width, self.height])
        else {
            return Ok(());
        };
        self.build_pyramid(capture, depth, behind)?;
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = &devices.device_context;
        let pipelines = &self.pipelines.backdrops;
        pipelines.material.draw_range_with_texture(
            context,
            slice::from_ref(&pipelines.pyramids[behind.batch].all_levels),
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            range.start as u32,
            range.len() as u32,
        )
    }

    /// Draws one batch of custom materials of shader `shader` (patch 0154) at the batch's depth, first capturing
    /// what is behind them into a pyramid, as a backdrop batch does, when the shader reads it.
    pub(super) fn draw_custom_materials(
        &mut self,
        scene: &Scene,
        batch: &PrimitiveBatch,
        depth: f32,
        behind: &Behind,
    ) -> Result<()> {
        let PrimitiveBatch::CustomMaterials { shader, range } = batch else {
            return Ok(());
        };
        let capture = backdrop_plan::reads(scene, batch).and_then(|(reach, blur)| {
            backdrop_plan::capture_reach(reach, blur, [self.width, self.height])
        });
        if let Some(capture) = capture {
            self.build_pyramid(capture, depth, behind)?;
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let pipelines = &self.pipelines.backdrops;
        let pyramid = match (capture, &pipelines.params) {
            (Some(_), Some(params)) => pipelines.pyramids[behind.batch]
                .all_levels
                .as_ref()
                .map(|view| (view, params)),
            _ => None,
        };
        self.pipelines.custom_materials.draw(
            &devices.device_context,
            scene,
            *shader,
            range.clone(),
            RENDER_TARGET_FORMAT,
            [resources.viewport.Width, resources.viewport.Height],
            pyramid,
        )
    }

    /// Copies `capture` from the target into batch `behind.batch`'s pyramid and blurs it (unless what is behind
    /// is unchanged since it was built), then leaves the target bound at `depth` and the capture's parameters in
    /// `BackdropParams`, ready for the batch's materials.
    fn build_pyramid(
        &mut self,
        capture: backdrop_plan::Capture,
        depth: f32,
        behind: &Behind,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let context = &devices.device_context;
        let pipelines = &mut self.pipelines.backdrops;
        let extent = backdrop_plan::pyramid_extent(capture.size);
        let pyramid = Pyramid::for_batch(
            &mut pipelines.pyramids,
            behind.batch,
            &devices.device,
            extent,
        )?;
        let params = pipelines
            .params
            .as_ref()
            .context("backdrop params missing")?;
        let key = behind.key(&capture);
        unsafe {
            context.PSSetConstantBuffers(2, Some(slice::from_ref(&pipelines.params)));
        }
        if backdrop_plan::needs_capture(pyramid.built, key) {
            let render_target = resources
                .render_target
                .as_ref()
                .context("render target missing")?;
            let [left, top] = capture.origin;
            let region = D3D11_BOX {
                left,
                top,
                front: 0,
                right: left + capture.size[0],
                bottom: top + capture.size[1],
                back: 1,
            };
            unsafe {
                context.CopySubresourceRegion(
                    &pyramid.texture,
                    0,
                    0,
                    0,
                    0,
                    render_target,
                    0,
                    Some(&region),
                );
                context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                context.VSSetShader(&pipelines.pyramid_vertex, None);
                context.PSSetShader(&pipelines.pyramid_fragment, None);
                context.OMSetBlendState(&pipelines.pyramid_blend, None, 0xFFFFFFFF);
                context.PSSetSamplers(0, Some(slice::from_ref(&self.globals.sampler)));
            }
            // Level k from level k - 1: one render-target switch per level, no depth.
            for level in 1..=capture.levels {
                let read = level - 1;
                update_buffer(
                    context,
                    params,
                    &[BackdropParams {
                        size: pyramid.size.map(|v| (v >> read) as f32),
                        valid: capture
                            .size
                            .map(|v| backdrop_plan::level_extent(v, read) as f32),
                        ..BackdropParams::default()
                    }],
                )?;
                let viewport = D3D11_VIEWPORT {
                    TopLeftX: 0.,
                    TopLeftY: 0.,
                    Width: backdrop_plan::level_extent(capture.size[0], level) as f32,
                    Height: backdrop_plan::level_extent(capture.size[1], level) as f32,
                    MinDepth: 0.,
                    MaxDepth: 1.,
                };
                unsafe {
                    context.OMSetRenderTargets(
                        Some(slice::from_ref(&pyramid.targets[level as usize])),
                        None,
                    );
                    context.RSSetViewports(Some(slice::from_ref(&viewport)));
                    context.PSSetShaderResources(
                        0,
                        Some(slice::from_ref(&pyramid.levels[read as usize])),
                    );
                    context.Draw(4, 0);
                    context.PSSetShaderResources(0, Some(&[None]));
                }
            }
            pyramid.built = key;
        }
        update_buffer(
            context,
            params,
            &[BackdropParams {
                origin: capture.origin.map(|v| v as f32),
                size: pyramid.size.map(|v| v as f32),
                valid: capture.size.map(|v| v as f32),
                max_lod: capture.levels as f32,
                pad: 0.,
            }],
        )?;
        let viewport = D3D11_VIEWPORT {
            MinDepth: depth,
            MaxDepth: depth,
            ..resources.viewport
        };
        unsafe {
            context.OMSetRenderTargets(
                Some(slice::from_ref(&resources.render_target_view)),
                resources.depth_stencil_view.as_ref(),
            );
            context.RSSetViewports(Some(slice::from_ref(&viewport)));
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
pub(super) mod tests;
