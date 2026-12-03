//! The window's accessibility adapter on the web: gpui_web has none of its own, so it hands GPUI's AccessKit tree
//! to a host the app's platform installs (`WebPlatform::set_a11y_host`; Parallax's is parallax-web's semantics DOM).
//! Without a host the window keeps the trait's no-op defaults, as before.

use std::rc::Rc;

/// What a host gets for the window it serves: the canvas GPUI draws into (the host lays its DOM over the canvas's
/// box) and the element GPUI's keyboard listeners sit on (the IME mirror), so key events that land on the host's
/// focused elements can reach GPUI.
pub struct A11yHostWindow {
    pub canvas: web_sys::HtmlCanvasElement,
    pub key_target: web_sys::EventTarget,
    /// The browser's OS (`navigator`), as gpui_web reads it.
    pub os: gpui::OperatingSystem,
}

/// One window's accessibility adapter: GPUI's three `PlatformWindow` accessibility calls, forwarded unchanged.
pub trait A11yHost {
    /// `PlatformWindow::a11y_init`: the callbacks to call when assistive technology turns the tree on or off, and
    /// with each action it requests.
    fn init(&self, callbacks: gpui::A11yCallbacks);
    /// `PlatformWindow::a11y_tree_update`: the frame's tree, sent while the tree is on.
    fn tree_update(&self, update: gpui::accesskit::TreeUpdate);
    /// `PlatformWindow::a11y_update_window_bounds`.
    fn window_bounds_changed(&self);
    /// `PlatformWindow::a11y_native_views`, sent before each tree update: the placeholder nodes of the window's
    /// native views without a graft, each with the element that hosts the view's content (its `id` is set), for
    /// `aria-owns`.
    fn native_views(&self, views: Vec<A11yNativeView>);
}

/// A native view's placeholder node, and the element hosting the view (Flutter's `flt-platform-view`, here
/// `<gpui-native-view id="gpui-native-view-N">`).
pub struct A11yNativeView {
    pub node_id: gpui::accesskit::NodeId,
    pub element: web_sys::HtmlElement,
}

/// Makes the host for each window the platform opens.
pub type A11yHostFactory = Rc<dyn Fn(A11yHostWindow) -> Box<dyn A11yHost>>;
