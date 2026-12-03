//! Activation answers with the window's whole tree (patch 0094), as Flutter's embedders answer the first query with
//! the semantics they have: a one-shot client (uiautomator without TalkBack, a dump tool) reads the activation's answer
//! and leaves before the next frame, so a root-only answer was all it ever saw.
//!
//! The adapter asks from inside its own call, so the frame drawn for the answer is captured, not sent
//! ([`Destination`]); the grafted trees follow in a task of their own, right after the call returns, and the
//! activation's refresh then sends the tree as usual.
//!
//! Drawing inside the adapter's call is safe only where the adapter holds nothing the frame needs again: each platform
//! window says so (`PlatformWindow::a11y_draws_on_activation`). Everywhere else the root alone answers and the next
//! frame brings the rest.

use std::{
    mem::ManuallyDrop,
    thread::{self, ThreadId},
};

use accesskit::TreeUpdate;

use crate::{AnyWindowHandle, App, AsyncApp, Window};

/// Where a frame's tree goes. Transitions: [`Window::a11y_tree_now`] captures one frame's tree, every other frame
/// sends it to the platform.
#[derive(Default)]
pub(crate) enum Destination {
    /// The platform window's adapter (`PlatformWindow::a11y_tree_update`).
    #[default]
    Platform,
    /// The activation's answer, while its frame draws: the tree, once drawn.
    Activation(Option<TreeUpdate>),
}

/// The window's tree, drawn on demand, for AccessKit's activation callback; made only for a platform window that
/// draws on activation (`PlatformWindow::a11y_draws_on_activation`: Android's for uiautomator without TalkBack, the
/// web's and the test platform's). Not macOS, Windows and iOS, whose adapters ask from inside a borrow the frame's
/// `a11y_native_views` and tree update take again (Windows `handle_wm_getobject`, iOS `get_or_init_context`), nor
/// Linux, which asks from AccessKit's own thread. A per-window property, not a `cfg`, so a desktop build that unifies
/// GPUI's `test-support` keeps its adapters' rule. The callback must be `Send` (Linux calls it from AccessKit's own
/// thread), the app it draws with is not: it is only touched on the thread that made it, the window's, and anywhere
/// else the callback answers with the root alone.
pub(crate) struct TreeOnActivation {
    thread: ThreadId,
    window: AnyWindowHandle,
    cx: ManuallyDrop<AsyncApp>,
}

// SAFETY: `cx` (which holds `Rc`s) is only cloned, used or dropped on `thread`, the thread that made it (`get`, `Drop`
// check it); dropped anywhere else it is leaked, never touched.
unsafe impl Send for TreeOnActivation {}

impl TreeOnActivation {
    pub(crate) fn new(window: AnyWindowHandle, cx: AsyncApp) -> Self {
        Self {
            thread: thread::current().id(),
            window,
            cx: ManuallyDrop::new(cx),
        }
    }

    /// The window's whole tree, drawn now; `None` off the window's thread, or while the app or the window is busy (the
    /// adapter asked from inside a GPUI call), when the root alone answers and the next frame brings the rest.
    pub(crate) fn get(&self) -> Option<TreeUpdate> {
        if thread::current().id() != self.thread {
            return None;
        }
        let mut cx = AsyncApp::clone(&self.cx);
        self.window
            .update(&mut cx, |_, window, cx| window.a11y_tree_now(cx))
            .ok()
            .flatten()
    }
}

impl Drop for TreeOnActivation {
    fn drop(&mut self) {
        if thread::current().id() == self.thread {
            // SAFETY: on the thread that made `cx`, and never used again.
            unsafe { ManuallyDrop::drop(&mut self.cx) };
        }
    }
}

impl Window {
    /// Draws a frame now and returns its tree instead of sending it: the adapter that asked is mid-call. The
    /// adapter's tree is new, so it holds no grafted tree: none is focused in the answer, and every one goes out in a
    /// task right after the call returns, ahead of the next frame, for a one-shot client to read too.
    pub(crate) fn a11y_tree_now(&mut self, cx: &mut App) -> Option<TreeUpdate> {
        debug_assert!(
            matches!(self.a11y.destination, Destination::Platform),
            "an activation asked again while its tree was drawing"
        );
        self.a11y.grafts_sent.clear();
        self.a11y.destination = Destination::Activation(None);
        self.draw(cx).clear(cx);
        let tree = match std::mem::take(&mut self.a11y.destination) {
            Destination::Activation(tree) => tree,
            Destination::Platform => None,
        };
        if tree.is_some() {
            self.platform_window
                .a11y_native_views(&self.a11y.native_view_nodes);
            self.spawn(cx, async move |cx| {
                cx.update(|window, _| {
                    if window.a11y.is_active() {
                        window.send_native_view_trees();
                    }
                })
                .ok();
            })
            .detach();
        }
        tree
    }
}

impl super::A11y {
    /// A finished frame's tree: back to be sent to the platform, or kept as the activation's answer (`None`).
    pub(crate) fn route(&mut self, update: TreeUpdate) -> Option<TreeUpdate> {
        match &mut self.destination {
            Destination::Platform => Some(update),
            Destination::Activation(tree) => {
                *tree = Some(update);
                None
            }
        }
    }
}
