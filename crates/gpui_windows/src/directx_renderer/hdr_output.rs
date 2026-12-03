//! High dynamic range output on Direct3D 11 (patch 0163), the Direct3D side: the scRGB swap chain's format and colour
//! space, the encoded float texture GPUI draws into, and the pass that decodes it onto the swap chain. What to do is
//! decided in `hdr_plan.rs`. See docs/hdr.md.
//!
//! GPUI draws, blends and corrects text (alpha_correction.hlsl) in gamma-encoded values, as on SDR; only the final
//! pass turns them into the linear light scRGB wants, so an HDR window looks like an SDR one until a fill's
//! brightness goes past 1.

use std::slice;

use anyhow::{Context as _, Result};
use windows::{
    Win32::Graphics::{
        Direct3D::*,
        Direct3D11::*,
        Dxgi::{Common::*, *},
    },
    core::Interface as _,
};

use super::hdr_plan::Output;
use super::shader_resources::{RawShaderBytes, ShaderModule, ShaderTarget};
use super::{
    RENDER_TARGET_FORMAT, create_constant_buffer, create_fragment_shader,
    create_opaque_blend_state, create_render_target_and_its_view, create_vertex_shader,
    update_buffer,
};

/// The format GPUI draws into and the swap chain's, one arm per output.
pub(super) fn format(output: Output) -> DXGI_FORMAT {
    match output {
        Output::Standard => RENDER_TARGET_FORMAT,
        Output::Scrgb => DXGI_FORMAT_R16G16B16A16_FLOAT,
    }
}

/// Puts an scRGB swap chain in scRGB (`G10_NONE_P709`) where DXGI can present it there. A half-float swap chain
/// starts in it anyway, so a refusal is only logged.
pub(super) fn set_color_space(swap_chain: &IDXGISwapChain1, output: Output) -> Result<()> {
    match output {
        Output::Standard => Ok(()),
        Output::Scrgb => {
            let swap_chain: IDXGISwapChain3 = swap_chain.cast().context("IDXGISwapChain3")?;
            let space = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
            // SAFETY: a live swap chain; both calls take the colour space by value.
            unsafe {
                let support = swap_chain.CheckColorSpaceSupport(space)?;
                if support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0 {
                    swap_chain.SetColorSpace1(space)?;
                } else {
                    log::warn!(
                        "the swap chain can't present scRGB; DXGI's default for half floats stays"
                    );
                }
            }
            Ok(())
        }
    }
}

/// Where a frame ends up after GPUI draws it into the draw target.
pub(super) enum Presented {
    /// GPUI drew into the swap chain's buffer.
    Direct,
    /// GPUI drew into an encoded float texture; [`DecodePass::draw`] decodes it into the swap chain's buffer.
    Decoded {
        back_buffer: ID3D11Texture2D,
        back_buffer_view: Option<ID3D11RenderTargetView>,
        encoded_view: Option<ID3D11ShaderResourceView>,
    },
}

/// The texture GPUI draws into for `output` and its view, and where the frame ends up: the swap chain's buffer
/// itself, or an encoded float texture of its size decoded into the buffer.
pub(super) fn draw_target(
    device: &ID3D11Device,
    swap_chain: &IDXGISwapChain1,
    output: Output,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, Option<ID3D11RenderTargetView>, Presented)> {
    let (back_buffer, back_buffer_view) = create_render_target_and_its_view(swap_chain, device)?;
    match output {
        Output::Standard => Ok((back_buffer, back_buffer_view, Presented::Direct)),
        Output::Scrgb => {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format(output),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut encoded = None;
            let mut encoded_target = None;
            let mut encoded_view = None;
            // SAFETY: plain creation on a live device into out-pointers that live through the calls.
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut encoded))?;
                let encoded = encoded.as_ref().context("creating the encoded frame")?;
                device.CreateRenderTargetView(encoded, None, Some(&mut encoded_target))?;
                device.CreateShaderResourceView(encoded, None, Some(&mut encoded_view))?;
            }
            Ok((
                encoded.context("creating the encoded frame")?,
                encoded_target,
                Presented::Decoded {
                    back_buffer,
                    back_buffer_view,
                    encoded_view,
                },
            ))
        }
    }
}

/// `HdrOutputParams` in shaders.hlsl.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
struct HdrOutputParams {
    sdr_white_scale: f32,
    pad: [f32; 3],
}

/// The decode pass: a full-target strip that reads the encoded frame and writes linear scRGB.
pub(super) struct DecodePass {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    blend: ID3D11BlendState,
    params: Option<ID3D11Buffer>,
}

impl DecodePass {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let vertex = RawShaderBytes::new(ShaderModule::HdrOutput, ShaderTarget::Vertex)?;
        let fragment = RawShaderBytes::new(ShaderModule::HdrOutput, ShaderTarget::Fragment)?;
        Ok(Self {
            vertex: create_vertex_shader(device, vertex.as_bytes())?,
            fragment: create_fragment_shader(device, fragment.as_bytes())?,
            blend: create_opaque_blend_state(device)?,
            params: create_constant_buffer::<HdrOutputParams>(device)?,
        })
    }

    /// Decodes the frame into the swap chain's buffer, SDR white at `sdr_white_scale`. Nothing for a frame drawn
    /// straight into the buffer.
    pub(super) fn draw(
        &self,
        context: &ID3D11DeviceContext,
        presented: &Presented,
        viewport: &D3D11_VIEWPORT,
        sdr_white_scale: f32,
    ) -> Result<()> {
        let Presented::Decoded {
            back_buffer_view,
            encoded_view,
            ..
        } = presented
        else {
            return Ok(());
        };
        let params = self.params.as_ref().context("HDR output params missing")?;
        update_buffer(
            context,
            params,
            &[HdrOutputParams {
                sdr_white_scale,
                pad: [0.; 3],
            }],
        )?;
        let viewport = D3D11_VIEWPORT {
            MinDepth: 0.,
            MaxDepth: 1.,
            ..*viewport
        };
        // SAFETY: every bound object is live on this context's device; the encoded frame is unbound from the
        // targets before it is read, and unbound from t0 after, so the next frame can draw into it.
        unsafe {
            context.OMSetRenderTargets(Some(slice::from_ref(back_buffer_view)), None);
            context.RSSetViewports(Some(slice::from_ref(&viewport)));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.fragment, None);
            context.OMSetBlendState(&self.blend, None, 0xFFFFFFFF);
            context.PSSetConstantBuffers(3, Some(slice::from_ref(&self.params)));
            context.PSSetShaderResources(0, Some(slice::from_ref(encoded_view)));
            context.Draw(4, 0);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}
