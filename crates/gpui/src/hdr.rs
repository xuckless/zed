//! High dynamic range windows: the opt-in and the headroom a window can show.
//!
//! A window draws standard range (SDR) unless its [`crate::WindowOptions::dynamic_range`] is
//! [`DynamicRange::High`]. Then a renderer that supports it draws to a float surface, and fills with a
//! [`crate::Background::brightness`] above 1 show brighter than white, up to [`Window::hdr_headroom`].
//! See Parallax's docs/hdr.md.

use crate::Window;

/// The range of brightness a window draws. Standard is the default, so existing windows don't change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DynamicRange {
    /// An 8-bit surface: colours stop at white.
    #[default]
    Standard,
    /// A float surface where the renderer and the display support one: brightness above 1 shows, up to the
    /// display's headroom. Elsewhere the window draws as [`DynamicRange::Standard`].
    High,
}

impl DynamicRange {
    /// The headroom a window of this range shows on a display that reports `display_headroom` (1.0 = SDR).
    pub fn headroom(self, display_headroom: f32) -> f32 {
        match self {
            DynamicRange::Standard => 1.0,
            // A display can report below 1 (or NaN) while it switches modes; a window never shows less than SDR.
            DynamicRange::High => display_headroom.max(1.0),
        }
    }
}

impl Window {
    /// How many times brighter than SDR white this window can show right now: 1.0 for an SDR window, display or
    /// renderer. It follows the display (moving screens, brightness changes), so read it when painting.
    pub fn hdr_headroom(&self) -> f32 {
        self.platform_window.hdr_headroom()
    }
}

#[cfg(test)]
mod tests {
    use super::DynamicRange;
    use crate::{AppContext as _, Empty, WindowOptions};

    #[crate::test]
    fn a_window_reports_its_headroom(cx: &mut crate::TestAppContext) {
        // (name, range, display headroom, window headroom)
        let rows = [
            (
                "an SDR window on an EDR display",
                DynamicRange::Standard,
                4.0,
                1.0,
            ),
            (
                "an HDR window on an SDR display",
                DynamicRange::High,
                1.0,
                1.0,
            ),
            (
                "an HDR window on an EDR display",
                DynamicRange::High,
                4.0,
                4.0,
            ),
        ];
        for (name, dynamic_range, display, expected) in rows {
            let options = WindowOptions {
                dynamic_range,
                ..Default::default()
            };
            let window = cx
                .update(|cx| cx.open_window(options, |_, cx| cx.new(|_| Empty)))
                .unwrap();
            cx.test_window(window.into()).set_display_headroom(display);
            let headroom = window
                .update(cx, |_, window, _| window.hdr_headroom())
                .unwrap();
            assert_eq!(headroom, expected, "{name}");
        }
    }

    #[test]
    fn brightness_rows() {
        use crate::{Background, white};
        // (name, fill, brightness the GPU gets)
        let rows = [
            ("a fill is SDR by default", Background::from(white()), 1.0),
            (
                "brightness 2",
                Background::from(white()).brightness(2.0),
                2.0,
            ),
            (
                "negative counts as 0",
                Background::from(white()).brightness(-1.0),
                0.0,
            ),
            (
                "opacity keeps it",
                Background::from(white()).brightness(3.0).opacity(0.5),
                3.0,
            ),
        ];
        for (name, fill, expected) in rows {
            assert_eq!(fill.brightness, expected, "{name}");
        }
    }

    #[test]
    fn headroom_rows() {
        // (name, range, display headroom, headroom)
        let rows = [
            (
                "standard on an SDR display",
                DynamicRange::Standard,
                1.0,
                1.0,
            ),
            (
                "standard on an EDR display",
                DynamicRange::Standard,
                4.0,
                1.0,
            ),
            ("high on an SDR display", DynamicRange::High, 1.0, 1.0),
            ("high on an EDR display", DynamicRange::High, 4.0, 4.0),
            (
                "high while the display reports below SDR",
                DynamicRange::High,
                0.5,
                1.0,
            ),
            (
                "high while the display reports NaN",
                DynamicRange::High,
                f32::NAN,
                1.0,
            ),
        ];
        for (name, range, display, expected) in rows {
            assert_eq!(range.headroom(display), expected, "{name}");
        }
    }
}
