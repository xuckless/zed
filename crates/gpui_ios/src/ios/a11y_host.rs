//! The window's accessibility adapter on iOS: gpui_ios has none of its own, so it hands GPUI's AccessKit tree to a
//! host the app's platform installs (`IosPlatform::set_a11y_host`; Parallax's is parallax-ios, AccessKit's iOS
//! adapter). GPUI's view forwards UIKit's accessibility container questions to the host (window.rs). Without a host
//! the window keeps the trait's no-op defaults and UIKit's own answers, as before.

use gpui::accesskit::{NodeId, TreeUpdate};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSArray;
use objc2_ui_kit::UIView;
use std::rc::Rc;

/// What a host gets for the window it serves, at `PlatformWindow::a11y_init`.
pub struct A11yHostWindow {
    /// GPUI's view: the accessibility container whose elements the host gives. Its `contentScaleFactor` is GPUI's
    /// scale factor, so AccessKit's device-pixel bounds divide by it.
    pub view: Retained<UIView>,
    /// The hidden view UIKit's text input talks to (the first responder while a GPUI field edits): what VoiceOver
    /// edits through while a text field has focus (Flutter's `FlutterTextInputView`).
    pub text_input_view: Retained<UIView>,
    /// GPUI's accessibility callbacks: tree requests, actions, deactivation.
    pub callbacks: gpui::A11yCallbacks,
}

/// One window's accessibility adapter. Main thread only; gpui_ios never holds a borrow of its own state while it
/// calls in, since a host posts UIKit notifications that may call straight back into the view.
pub trait A11yHost {
    /// `PlatformWindow::a11y_tree_update`: the frame's tree, sent while the tree is on.
    fn tree_update(&self, update: TreeUpdate);
    /// `PlatformWindow::a11y_native_views`, each node with the `UIView` the app attached for it: the host shows
    /// the view at its placeholder node.
    fn native_views(&self, views: Vec<(NodeId, Retained<UIView>)>);
    /// GPUI's view's `isAccessibilityElement`.
    fn is_accessibility_element(&self) -> bool;
    /// GPUI's view's `accessibilityElements`, autoreleased.
    fn accessibility_elements(&self) -> *mut NSArray<NSObject>;
    /// GPUI's view's `accessibilityHitTest:`, autoreleased (or null).
    fn hit_test(&self, point: CGPoint) -> *mut AnyObject;
    /// GPUI's view joined a window (`didMoveToWindow`): a running screen reader may want the tree now.
    fn view_did_appear(&self);
}

/// Makes the host for each window, `None` when it cannot (the host logs why).
pub type A11yHostFactory = Rc<dyn Fn(A11yHostWindow) -> Option<Box<dyn A11yHost>>>;
