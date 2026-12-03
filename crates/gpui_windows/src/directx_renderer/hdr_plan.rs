//! High dynamic range on Direct3D 11 (patch 0163), the decisions: which swap chain a window's range gets, the
//! headroom it reports, and how bright SDR white is in its scRGB output. Plain values in and out, so it is tested on
//! any host (scripts/patch-test.sh); `hdr_display.rs` reads the display and the renderer acts. See docs/hdr.md.

use gpui::DynamicRange;

/// How a window's frames reach its swap chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// An 8-bit BGRA swap chain: colours stop at white.
    Standard,
    /// A half-float swap chain in scRGB (`DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709`, linear): the frame is drawn into
    /// an encoded float texture as everywhere else, and a final pass decodes it onto the swap chain.
    Scrgb,
}

/// scRGB's 1.0 is 80 nits; Windows shows SDR white at the user's SDR white level, so an HDR window scales by that
/// level over this to match the desktop.
const SCRGB_WHITE_NITS: f32 = 80.0;

/// What the window's display reports (`IDXGIOutput6::GetDesc1` and the DisplayConfig SDR white level).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayLevels {
    /// The output is in an HDR colour space (Windows' "Use HDR" is on).
    pub hdr_on: bool,
    /// The panel's peak luminance in nits (`MaxLuminance`).
    pub max_nits: f32,
    /// The luminance Windows shows SDR white at, in nits; `None` when the query failed.
    pub sdr_white_nits: Option<f32>,
}

impl Output {
    pub(crate) fn for_range(range: DynamicRange) -> Self {
        match range {
            DynamicRange::Standard => Output::Standard,
            DynamicRange::High => Output::Scrgb,
        }
    }

    /// How many times SDR white the window shows: 1 for a standard swap chain, an SDR output or an unknown display,
    /// else the peak over SDR white (wgpu's `DisplayHdrInfo::tone_map_headroom` rule).
    pub(crate) fn headroom(self, display: Option<DisplayLevels>) -> f32 {
        match (self, display) {
            (Output::Scrgb, Some(display)) if display.hdr_on => match display.sdr_white_nits {
                Some(white) if white > 0.0 => DynamicRange::High.headroom(display.max_nits / white),
                Some(_) | None => 1.0,
            },
            (Output::Scrgb, Some(_) | None) | (Output::Standard, _) => 1.0,
        }
    }

    /// The scRGB value SDR white decodes to, so the window's white matches the desktop's: the SDR white level over 80
    /// nits on an HDR output, 1 where Windows shows scRGB 1.0 as white (an SDR output, or an unknown display).
    pub(crate) fn sdr_white_scale(self, display: Option<DisplayLevels>) -> f32 {
        match (self, display) {
            (Output::Scrgb, Some(display)) if display.hdr_on => display
                .sdr_white_nits
                .filter(|white| *white > 0.0)
                .map_or(1.0, |white| white / SCRGB_WHITE_NITS),
            (Output::Scrgb, Some(_) | None) | (Output::Standard, _) => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_rows() {
        let hdr = |max_nits, sdr_white_nits| {
            Some(DisplayLevels {
                hdr_on: true,
                max_nits,
                sdr_white_nits,
            })
        };
        let sdr = Some(DisplayLevels {
            hdr_on: false,
            max_nits: 400.0,
            sdr_white_nits: Some(80.0),
        });
        // (name, output, display, headroom, SDR white scale)
        let rows = [
            (
                "standard on HDR",
                Output::Standard,
                hdr(1000.0, Some(200.0)),
                1.0,
                1.0,
            ),
            (
                "scRGB on HDR",
                Output::Scrgb,
                hdr(1000.0, Some(200.0)),
                5.0,
                2.5,
            ),
            (
                "scRGB with SDR white at 80 nits",
                Output::Scrgb,
                hdr(400.0, Some(80.0)),
                5.0,
                1.0,
            ),
            (
                "scRGB without an SDR white level",
                Output::Scrgb,
                hdr(1000.0, None),
                1.0,
                1.0,
            ),
            (
                "scRGB with SDR white brighter than the peak",
                Output::Scrgb,
                hdr(200.0, Some(400.0)),
                1.0,
                5.0,
            ),
            ("scRGB on an SDR output", Output::Scrgb, sdr, 1.0, 1.0),
            ("scRGB on an unknown display", Output::Scrgb, None, 1.0, 1.0),
        ];
        for (name, output, display, headroom, scale) in rows {
            assert_eq!(output.headroom(display), headroom, "{name}: headroom");
            assert_eq!(
                output.sdr_white_scale(display),
                scale,
                "{name}: SDR white scale"
            );
        }
    }

    #[test]
    fn range_rows() {
        // (range, output)
        let rows = [
            (DynamicRange::Standard, Output::Standard),
            (DynamicRange::High, Output::Scrgb),
        ];
        for (range, output) in rows {
            assert_eq!(Output::for_range(range), output, "{range:?}");
        }
    }
}
