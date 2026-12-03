//! Backdrop materials on Direct3D 11 (patch 0153): a batch of backdrops copies the part of the back buffer it reads
//! into its pyramid texture, builds the copy's blur pyramid by drawing each mip level from the one above, and draws
//! its materials from it (`material.hlsl`, ported from the owner's glass shader (private) @ 8bba8d9). The decisions
//! are plain values in `backdrop_plan.rs`, the same rules as patch 0151's wgpu renderer. docs/material-directx.md.
//!
//! Cost rules: only each region's reach rect is copied and blurred, and only the levels its frost reads are built;
//! the levels halve, so blurring happens on downsampled copies. GPUI's `backdrop_plan` (patch 0156) decides the
//! regions: far-apart panes of a batch capture a rect each, a batch over an unchanged backdrop reads an earlier
//! capture, and a region whose pyramid still holds it (by key, whichever batch or frame built it) skips the copy and
//! the blur. Pyramids are kept across frames in an LRU cache by bytes, so nothing is allocated per frame once warm.

use gpui::backdrop_plan::{
    Acquired, BackdropPlan, MAX_LEVELS, PYRAMID_CACHE_BUDGET, PyramidCache, Region, level_extent,
};

use super::*;

/// Mip levels a pyramid has: level 0 plus [`MAX_LEVELS`].
const MIPS: usize = MAX_LEVELS as usize + 1;

pub(super) struct BackdropPipelines {
    material: PipelineState<PaintBackdrop>,
    pyramid_vertex: ID3D11VertexShader,
    pyramid_fragment: ID3D11PixelShader,
    pyramid_blend: ID3D11BlendState,
    params: Option<ID3D11Buffer>,
    /// The frame's captures and draws (GPUI's `backdrop_plan`, patch 0156).
    plan: BackdropPlan,
    /// Pyramids found by what they hold, kept across frames.
    pyramids: PyramidCache<Pyramid>,
    /// One per region of `plan`.
    pub(super) regions: Vec<RegionDraw>,
    /// The reading batch drawn next.
    next: usize,
}

/// What a region of the plan does this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Its batch copies it from the target and builds its pyramid first.
    Capture,
    /// Its pyramid already holds it: drawn with no copy and no blur.
    Reuse,
}

/// One region of the frame being drawn: its pyramid's entry in the cache and what it does.
#[derive(Clone, Copy, Debug)]
pub(super) struct RegionDraw {
    entry: usize,
    pub(super) action: Action,
}

/// A pyramid texture, its level 0 the captured rect at the top-left, and a view per mip level.
struct Pyramid {
    size: [u32; 2],
    texture: ID3D11Texture2D,
    targets: [Option<ID3D11RenderTargetView>; MIPS],
    levels: [Option<ID3D11ShaderResourceView>; MIPS],
    all_levels: Option<ID3D11ShaderResourceView>,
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
    pub(super) fn new(device: &ID3D11Device, format: DXGI_FORMAT) -> Result<Self> {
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
            plan: BackdropPlan::default(),
            // B8G8R8A8: four bytes a texel; an scRGB window's R16G16B16A16_FLOAT eight (patch 0163).
            pyramids: PyramidCache::new(
                PYRAMID_CACHE_BUDGET,
                if format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 },
            ),
            regions: Vec::new(),
            next: 0,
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

    /// Plans the frame's captures on a `target`-sized target and finds each region's pyramid: the one that holds
    /// it, or one to capture into, made when none fits.
    pub(super) fn start_frame(
        &mut self,
        device: &ID3D11Device,
        scene: &Scene,
        target: [u32; 2],
        opaque: bool,
        format: DXGI_FORMAT,
    ) -> Result<()> {
        self.next = 0;
        self.regions.clear();
        let frame = size(
            DevicePixels(target[0] as i32),
            DevicePixels(target[1] as i32),
        );
        // An opaque window's capture differs from a transparent one's.
        self.plan.plan(scene, frame, opaque as u64);
        if self.plan.regions.is_empty() {
            return Ok(());
        }
        self.pyramids.begin_frame();
        for region in &self.plan.regions {
            let (entry, action) = match self.pyramids.acquire(region) {
                Acquired::Reuse(entry) => (entry, Action::Reuse),
                Acquired::Capture(entry) => (entry, Action::Capture),
                Acquired::Allocate(extent) => {
                    let pyramid = Pyramid::new(device, [extent.0, extent.1], format)?;
                    (
                        self.pyramids.insert(pyramid, extent, region),
                        Action::Capture,
                    )
                }
            };
            self.regions.push(RegionDraw { entry, action });
        }
        Ok(())
    }
}

impl Pyramid {
    fn new(device: &ID3D11Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0],
            Height: size[1],
            MipLevels: MIPS as u32,
            ArraySize: 1,
            Format: format,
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
        // SAFETY: the device is live, `desc` and the out-pointer outlive the call, and no initial data is passed.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.context("creating a backdrop pyramid")?;
        let mut targets: [Option<ID3D11RenderTargetView>; MIPS] = Default::default();
        let mut levels: [Option<ID3D11ShaderResourceView>; MIPS] = Default::default();
        for mip in 0..MIPS {
            let target_desc = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: format,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_RTV {
                        MipSlice: mip as u32,
                    },
                },
            };
            // SAFETY: the device and texture are live; the view descriptors name a mip the texture has (`MIPS`
            // levels), and they and the out-pointers outlive the calls.
            unsafe {
                device.CreateRenderTargetView(
                    &texture,
                    Some(&target_desc),
                    Some(&mut targets[mip]),
                )?;
                device.CreateShaderResourceView(
                    &texture,
                    Some(&level_view_desc(format, mip as u32, 1)),
                    Some(&mut levels[mip]),
                )?;
            }
        }
        let mut all_levels = None;
        // SAFETY: as above; the view covers the texture's `MIPS` levels.
        unsafe {
            device.CreateShaderResourceView(
                &texture,
                Some(&level_view_desc(format, 0, MIPS as u32)),
                Some(&mut all_levels),
            )?
        };
        Ok(Self {
            size,
            texture,
            targets,
            levels,
            all_levels,
        })
    }
}

fn level_view_desc(format: DXGI_FORMAT, most_detailed: u32, count: u32) -> D3D11_SHADER_RESOURCE_VIEW_DESC {
    D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: most_detailed,
                MipLevels: count,
            },
        },
    }
}

/// The parameters the material reads `region` with from a pyramid of `size` texels.
fn region_params(region: &Region, size: [u32; 2]) -> BackdropParams {
    BackdropParams {
        origin: [region.rect.x as f32, region.rect.y as f32],
        size: size.map(|v| v as f32),
        valid: [region.rect.width as f32, region.rect.height as f32],
        max_lod: region.levels as f32,
        pad: 0.,
    }
}

impl DirectXRenderer {
    /// What this renderer's device draws of a backdrop material.
    pub(crate) fn gpu_tier(&self) -> GpuTier {
        let Some(devices) = self.devices.as_ref() else {
            return GpuTier::None;
        };
        // SAFETY: the device and adapter are live; neither call takes a pointer of ours.
        let feature_level_11 =
            unsafe { devices.device.GetFeatureLevel() }.0 >= D3D_FEATURE_LEVEL_11_0.0;
        // SAFETY: as above; `GetDesc1` returns the descriptor by value.
        let software = unsafe { devices.adapter.GetDesc1() }.is_ok_and(|desc| {
            backdrop_plan::software_adapter(
                desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
                desc.VendorId,
                desc.DeviceId,
            )
        });
        backdrop_plan::gpu_tier(feature_level_11, software)
    }

    /// How long the GPU took for the latest frames it finished since the last call (the slowest of them), for the
    /// window's frame-time governor (patch 0156).
    pub(crate) fn gpu_frame_time(&self) -> Option<std::time::Duration> {
        let devices = self.devices.as_ref()?;
        self.pipelines
            .gpu_timer
            .as_ref()?
            .take(&devices.device_context)
    }

    /// Draws the next batch that reads the backdrop (backdrops, or custom materials whose shader reads it) at the
    /// batch's depth: first the regions it captures (copy and blur), then one draw per run of its elements, each
    /// from its region's pyramid.
    pub(super) fn draw_reading(
        &mut self,
        scene: &Scene,
        batch: &PrimitiveBatch,
        depth: f32,
    ) -> Result<()> {
        let index = self.pipelines.backdrops.next;
        self.pipelines.backdrops.next += 1;
        let Some(planned) = self.pipelines.backdrops.plan.batches.get(index).cloned() else {
            return Ok(());
        };
        for region in planned.captures {
            if self.pipelines.backdrops.regions[region].action == Action::Capture {
                self.capture(region)?;
            }
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let context = &devices.device_context;
        let viewport = D3D11_VIEWPORT {
            MinDepth: depth,
            MaxDepth: depth,
            ..resources.viewport
        };
        // SAFETY: the context and the views bound are live; Direct3D keeps its own references to them.
        unsafe {
            context.OMSetRenderTargets(
                Some(slice::from_ref(&resources.render_target_view)),
                resources.depth_stencil_view.as_ref(),
            );
            context.RSSetViewports(Some(slice::from_ref(&viewport)));
        }
        let pipelines = &self.pipelines.backdrops;
        let params = pipelines
            .params
            .as_ref()
            .context("backdrop params missing")?;
        // SAFETY: the context and the constant buffer are live; Direct3D keeps its own reference.
        unsafe {
            context.PSSetConstantBuffers(2, Some(slice::from_ref(&pipelines.params)));
        }
        for run in &pipelines.plan.runs[planned.runs] {
            let region = &pipelines.plan.regions[run.region];
            let pyramid = pipelines
                .pyramids
                .get(pipelines.regions[run.region].entry)
                .context("a planned region has a pyramid")?;
            update_buffer(context, params, &[region_params(region, pyramid.size)])?;
            // One arm per kind `gpui::backdrop_plan::reads` names.
            match batch {
                PrimitiveBatch::Backdrops(range) => pipelines.material.draw_range_with_texture(
                    context,
                    slice::from_ref(&pyramid.all_levels),
                    self.globals
                        .batch_params_buffer
                        .as_ref()
                        .context("batch params buffer missing")?,
                    slice::from_ref(&self.globals.sampler),
                    (range.start + run.elements.start) as u32,
                    run.elements.len() as u32,
                )?,
                PrimitiveBatch::CustomMaterials { shader, range } => {
                    self.pipelines.custom_materials.draw(
                        context,
                        scene,
                        *shader,
                        range.start + run.elements.start..range.start + run.elements.end,
                        hdr_output::format(self.output),
                        [resources.viewport.Width, resources.viewport.Height],
                        pyramid.all_levels.as_ref().map(|view| (view, params)),
                    )?
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Draws one batch of custom materials of shader `shader` (patch 0154) that doesn't read the backdrop, at the
    /// batch's depth.
    pub(super) fn draw_custom_materials(
        &mut self,
        scene: &Scene,
        shader: ShaderId,
        range: Range<usize>,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        self.pipelines.custom_materials.draw(
            &devices.device_context,
            scene,
            shader,
            range,
            hdr_output::format(self.output),
            [resources.viewport.Width, resources.viewport.Height],
            None,
        )
    }

    /// Copies region `index` of the plan from the target into its pyramid and builds the levels it reads. Leaves
    /// the pyramid's last level bound as the render target.
    fn capture(&mut self, index: usize) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let context = &devices.device_context;
        let pipelines = &self.pipelines.backdrops;
        let region = &pipelines.plan.regions[index];
        let pyramid = pipelines
            .pyramids
            .get(pipelines.regions[index].entry)
            .context("a captured region has a pyramid")?;
        let params = pipelines
            .params
            .as_ref()
            .context("backdrop params missing")?;
        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;
        let rect = region.rect;
        let copied = D3D11_BOX {
            left: rect.x,
            top: rect.y,
            front: 0,
            right: rect.x + rect.width,
            bottom: rect.y + rect.height,
            back: 1,
        };
        // SAFETY: the context, pyramid and render target are live and of one format; `copied` lies inside the
        // render target (the region is clipped to the frame) and fits the pyramid's level 0 (sized from it). The
        // state set after is live objects only, which Direct3D keeps references to.
        unsafe {
            context.CopySubresourceRegion(
                &pyramid.texture,
                0,
                0,
                0,
                0,
                render_target,
                0,
                Some(&copied),
            );
            context.PSSetConstantBuffers(2, Some(slice::from_ref(&pipelines.params)));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&pipelines.pyramid_vertex, None);
            context.PSSetShader(&pipelines.pyramid_fragment, None);
            context.OMSetBlendState(&pipelines.pyramid_blend, None, 0xFFFFFFFF);
            context.PSSetSamplers(0, Some(slice::from_ref(&self.globals.sampler)));
        }
        // Level k from level k - 1: one render-target switch per level, no depth.
        for level in 1..=region.levels {
            let read = level - 1;
            update_buffer(
                context,
                params,
                &[BackdropParams {
                    size: pyramid.size.map(|v| (v >> read) as f32),
                    valid: [rect.width, rect.height].map(|v| level_extent(v, read) as f32),
                    ..BackdropParams::default()
                }],
            )?;
            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.,
                TopLeftY: 0.,
                Width: level_extent(rect.width, level) as f32,
                Height: level_extent(rect.height, level) as f32,
                MinDepth: 0.,
                MaxDepth: 1.,
            };
            // SAFETY: the context and the pyramid's views are live; level `level` is written while level `read` is
            // read, never one view bound both ways, and the read slot is unbound after the draw.
            unsafe {
                context.OMSetRenderTargets(
                    Some(slice::from_ref(&pyramid.targets[level as usize])),
                    None,
                );
                context.RSSetViewports(Some(slice::from_ref(&viewport)));
                context
                    .PSSetShaderResources(0, Some(slice::from_ref(&pyramid.levels[read as usize])));
                context.Draw(4, 0);
                context.PSSetShaderResources(0, Some(&[None]));
            }
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
pub(super) mod tests;
