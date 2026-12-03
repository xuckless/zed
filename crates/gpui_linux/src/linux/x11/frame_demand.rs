//! Whether a visible X11 window's refresh timer keeps ticking.
//!
//! The timer ticked at the display's rate for as long as the window showed, idle or not: about
//! 60 wakeups a second for a window with nothing to draw. It now parks after a tick in which GPUI
//! neither presented nor asked for another frame, and GPUI's frame waker (or `schedule_frame`)
//! pings the event loop to start it again, as `CADisplayLink` pauses on macOS.
//!
//! `FrameDemand` is ported from zed-industries/zed crates/gpui_apple/src/display_link.rs @
//! 0ad6d70 (`FrameDemand`: `wake`, `begin_frame`, `should_pause_after_frame`, `presented` and
//! `woken`, and its `frames_pause_only_when_gpui_neither_presents_nor_asks_again` test rows;
//! Apache-2.0 like this crate). Dropped: `active` and
//! `can_draw_early` (X11 draws input on the next tick, as before). Changed: `parked` stands for
//! macOS's paused link, and a wake of a parked window pings the event loop.
//!
//! Parallax patch 0133. Upstream could take it as is.

use std::cell::Cell;

use calloop::ping::Ping;

/// A window's frame demand, shared by the window (which presents and is woken) and the client
/// (which ticks, parks and resumes its timer).
pub(crate) struct FrameDemand {
    /// Whether GPUI asked for a frame since the current tick began.
    woken: Cell<bool>,
    /// Whether GPUI has presented since the current tick began.
    presented: Cell<bool>,
    /// Whether the window's refresh timer is parked (`RefreshState::Parked`).
    parked: Cell<bool>,
    /// Wakes the client's event loop, which resumes every parked window that was woken.
    resume: Ping,
}

impl FrameDemand {
    pub(crate) fn new(resume: Ping) -> Self {
        Self {
            woken: Cell::new(false),
            presented: Cell::new(false),
            parked: Cell::new(false),
            resume,
        }
    }

    /// GPUI wants a frame: a parked timer starts again.
    pub(crate) fn wake(&self) {
        self.woken.set(true);
        if self.parked.get() {
            self.resume.ping();
        }
    }

    pub(crate) fn did_present(&self) {
        self.presented.set(true);
    }

    pub(crate) fn begin_frame(&self) {
        self.woken.set(false);
        self.presented.set(false);
    }

    /// Whether the tick that just ran should park the timer: GPUI neither presented nor asked
    /// for another frame during it.
    pub(crate) fn should_pause_after_frame(&self) -> bool {
        !self.presented.get() && !self.woken.get()
    }

    /// Whether a parked window was woken since it parked, so its timer should start again.
    pub(crate) fn should_resume(&self) -> bool {
        self.parked.get() && self.woken.get()
    }

    pub(crate) fn set_parked(&self, parked: bool) {
        self.parked.set(parked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demand() -> FrameDemand {
        let (ping, _source) = calloop::ping::make_ping().expect("an eventfd for the ping");
        FrameDemand::new(ping)
    }

    #[test]
    fn frames_pause_only_when_gpui_neither_presents_nor_asks_again() {
        let demand = demand();

        demand.begin_frame();
        demand.did_present();
        assert!(
            !demand.should_pause_after_frame(),
            "a frame that presented keeps the timer running"
        );

        demand.begin_frame();
        demand.wake();
        assert!(
            !demand.should_pause_after_frame(),
            "a wake during the tick, like a throttled frame's retry, keeps it running"
        );

        demand.wake();
        demand.begin_frame();
        assert!(
            demand.should_pause_after_frame(),
            "a wake before the tick was served by it"
        );

        demand.did_present();
        demand.begin_frame();
        assert!(
            demand.should_pause_after_frame(),
            "a present before the tick, like an expose-driven frame, was not this tick's"
        );

        demand.begin_frame();
        assert!(
            demand.should_pause_after_frame(),
            "an idle tick parks the timer"
        );
    }

    #[test]
    fn only_a_parked_window_that_was_woken_resumes() {
        // (parked, woken since the tick began, resumes)
        let rows = [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ];
        for (parked, woken, resumes) in rows {
            let demand = demand();
            demand.begin_frame();
            demand.set_parked(parked);
            if woken {
                demand.wake();
            }
            assert_eq!(
                demand.should_resume(),
                resumes,
                "parked {parked}, woken {woken}"
            );
        }
    }
}
