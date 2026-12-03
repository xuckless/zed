//! The colour target a Metal renderer draws, per dynamic range (`gpui::DynamicRange`).
//!
//! Standard range draws to `BGRA8Unorm`, as upstream. High range draws to `RGBA16Float` in extended sRGB with the
//! layer's `wantsExtendedDynamicRangeContent` on: the values stay gamma encoded, so GPUI's blending is unchanged and
//! values above 1 (a fill's `brightness`) show brighter than white, up to the screen's EDR headroom. Every pipeline,
//! the backdrop pyramid and custom materials take the surface's pixel format. See Parallax's docs/hdr.md.

use super::MetalRenderer;
use gpui::DynamicRange;
use objc2_core_foundation::CFString;
use objc2_core_graphics::{
    kCGColorSpaceDisplayP3, kCGColorSpaceExtendedDisplayP3, kCGColorSpaceExtendedSRGB,
};
use objc2_metal::MTLPixelFormat;
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
use {
    anyhow::Result,
    gpui::{DevicePixels, Scene, Size},
    objc2::runtime::ProtocolObject,
    objc2_metal::{MTLOrigin, MTLRegion, MTLSize, MTLTexture},
};

/// What a renderer's layer is and every pipeline draws to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Surface {
    pub range: DynamicRange,
    pub pixel_format: MTLPixelFormat,
    /// The layer's colour space; None leaves the layer's own.
    pub colour_space: Option<ColourSpace>,
}

/// The colour spaces a layer is given, by their Core Graphics names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ColourSpace {
    DisplayP3,
    ExtendedSrgb,
    ExtendedDisplayP3,
}

/// The surface for a window's range and its Display P3 option (macOS); one row per pair. A new range adds its rows.
pub(super) fn surface(range: DynamicRange, display_p3: bool) -> Surface {
    use ColourSpace::*;
    let (pixel_format, colour_space) = match (range, display_p3) {
        (DynamicRange::Standard, false) => (MTLPixelFormat::BGRA8Unorm, None),
        (DynamicRange::Standard, true) => (MTLPixelFormat::BGRA8Unorm, Some(DisplayP3)),
        (DynamicRange::High, false) => (MTLPixelFormat::RGBA16Float, Some(ExtendedSrgb)),
        (DynamicRange::High, true) => (MTLPixelFormat::RGBA16Float, Some(ExtendedDisplayP3)),
    };
    Surface {
        range,
        pixel_format,
        colour_space,
    }
}

impl ColourSpace {
    pub fn name(self) -> &'static CFString {
        // SAFETY: the constants are extern statics from Core Graphics, set before any code runs.
        unsafe {
            match self {
                ColourSpace::DisplayP3 => kCGColorSpaceDisplayP3,
                ColourSpace::ExtendedSrgb => kCGColorSpaceExtendedSRGB,
                ColourSpace::ExtendedDisplayP3 => kCGColorSpaceExtendedDisplayP3,
            }
        }
    }
}

impl Surface {
    /// Whether the layer asks for extended dynamic range (values above 1 brighter than white).
    pub fn extended(self) -> bool {
        match self.range {
            DynamicRange::Standard => false,
            DynamicRange::High => true,
        }
    }
}

impl MetalRenderer {
    /// The range this renderer draws: a window's headroom is `dynamic_range().headroom(<screen's EDR headroom>)`.
    pub fn dynamic_range(&self) -> DynamicRange {
        self.surface.range
    }

    /// Renders a scene headless and reads it back as RGBA floats, row by row, as the surface holds them (gamma
    /// encoded; above 1 where a fill is brighter than white). Only a high range renderer has a float surface.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn render_scene_to_rgba_f32(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<Vec<[f32; 4]>> {
        objc2::rc::autoreleasepool(|_| {
            let texture = self.render_offscreen_texture(scene, size)?;
            read_rgba_f32(&texture)
        })
    }
}

/// An `RGBA16Float` texture's pixels as f32, row by row.
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
pub(super) fn read_rgba_f32(texture: &ProtocolObject<dyn MTLTexture>) -> Result<Vec<[f32; 4]>> {
    anyhow::ensure!(
        texture.pixelFormat() == MTLPixelFormat::RGBA16Float,
        "reading floats from a {:?} texture",
        texture.pixelFormat()
    );
    let (width, height) = (texture.width(), texture.height());
    let mut halves = vec![[0u16; 4]; width * height];
    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width,
            height,
            depth: 1,
        },
    };
    // SAFETY: `halves` holds width × height RGBA16Float texels, 8 bytes each, the row pitch given; the texture is
    // CPU readable (shared or synchronised managed storage) and its rendering completed.
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            std::ptr::NonNull::from(halves.as_mut_slice()).cast(),
            width * 8,
            region,
            0,
        );
    }
    let pixels = halves
        .iter()
        .map(|texel| texel.map(f16_to_f32))
        .collect::<Vec<_>>();
    Ok(pixels)
}

/// IEEE 754 binary16 to f32 (no `half` dependency for one test-support reader).
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1. } else { -1. };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let fraction = f32::from(bits & 0x3ff);
    sign * match exponent {
        0 => fraction * 2f32.powi(-24),
        31 if fraction == 0. => f32::INFINITY,
        31 => f32::NAN,
        _ => (1. + fraction / 1024.) * 2f32.powi(exponent - 15),
    }
}

#[cfg(test)]
#[path = "metal_hdr_tests.rs"]
mod tests;
