//! GPUI's view as an accessibility container, kept out of upstream's window.rs behind one-line hooks: the window's
//! `PlatformWindow::a11y_*` calls and its view's UIKit accessibility methods go to the host the platform was given
//! (a11y_host.rs). The host is made at `a11y_init`, when GPUI hands over its callbacks.

use super::super::{A11yHost, A11yHostFactory, A11yHostWindow};
use super::IosWindowState;
use gpui::NativeViewA11yNode;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{ClassType, DefinedClass, msg_send, sel};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSArray;
use objc2_ui_kit::UIView;
use std::ptr::null_mut;
use std::rc::Rc;

/// The window's accessibility adapter: `Ready` until GPUI calls `a11y_init`, `Hosted` after; `Off` without a host
/// (or when it could not be made), where the view keeps UIKit's own answers.
pub(in super::super) enum WindowA11y {
    Off,
    Ready(A11yHostFactory),
    Hosted(Rc<dyn A11yHost>),
}

impl WindowA11y {
    pub(in super::super) fn new(factory: Option<A11yHostFactory>) -> Self {
        match factory {
            Some(factory) => Self::Ready(factory),
            None => Self::Off,
        }
    }
}

impl IosWindowState {
    /// The host, cloned out so no borrow is held while it runs (it posts notifications UIKit may answer at once).
    fn a11y_host(&self) -> Option<Rc<dyn A11yHost>> {
        match &*self.a11y.borrow() {
            WindowA11y::Hosted(host) => Some(host.clone()),
            WindowA11y::Off | WindowA11y::Ready(_) => None,
        }
    }

    pub(super) fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        let factory = match &*self.a11y.borrow() {
            WindowA11y::Ready(factory) => factory.clone(),
            WindowA11y::Off | WindowA11y::Hosted(_) => return,
        };
        let host = factory(A11yHostWindow {
            view: Retained::into_super(self.view.clone()),
            text_input_view: Retained::into_super(self.text_input_view.clone()),
            callbacks,
        });
        let Some(host) = host.map(Rc::<dyn A11yHost>::from) else {
            *self.a11y.borrow_mut() = WindowA11y::Off;
            return;
        };
        *self.a11y.borrow_mut() = WindowA11y::Hosted(host.clone());
        // Native views are siblings beneath GPUI's view in its host view (native_views.rs). The tree shows each at
        // its placeholder, so the host view offers only GPUI's view, or VoiceOver would read them twice.
        if let Some(superview) = self.view.superview() {
            let only_gpui = NSArray::from_retained_slice(&[Retained::into_super(Retained::into_super(
                Retained::into_super(self.view.clone()),
            ))]);
            // SAFETY: `setAccessibilityElements:` takes an array of elements; a view is one.
            let _: () = unsafe { msg_send![&*superview, setAccessibilityElements: &*only_gpui] };
        }
        // The view joined its window before GPUI asked for accessibility, so its `didMoveToWindow` came too early.
        if self.view.window().is_some() {
            host.view_did_appear();
        }
    }

    pub(super) fn a11y_tree_update(&self, update: gpui::accesskit::TreeUpdate) {
        if let Some(host) = self.a11y_host() {
            host.tree_update(update);
        }
    }

    pub(super) fn a11y_native_views(&self, nodes: &[NativeViewA11yNode]) {
        let Some(host) = self.a11y_host() else {
            return;
        };
        // GPUI passes only placeholders without a graft: a grafted view shows through its graft.
        let views = {
            let native_views = self.native_views.borrow();
            nodes
                .iter()
                .filter_map(|node| Some((node.node_id, native_views.container(node.view)?)))
                .collect()
        };
        host.native_views(views);
    }
}

/// GPUI's view's `isAccessibilityElement`, or UIView's without a host.
pub(super) fn is_accessibility_element(view: &super::MetalView) -> bool {
    match view.ivars().with_window(IosWindowState::a11y_host).flatten() {
        Some(host) => host.is_accessibility_element(),
        // SAFETY: UIView's own `isAccessibilityElement`.
        None => unsafe { msg_send![super(view), isAccessibilityElement] },
    }
}

/// GPUI's view's `accessibilityElements`, or UIView's without a host.
pub(super) fn accessibility_elements(view: &super::MetalView) -> *mut NSArray<NSObject> {
    match view.ivars().with_window(IosWindowState::a11y_host).flatten() {
        Some(host) => host.accessibility_elements(),
        // SAFETY: UIView's own `accessibilityElements`, returned as UIKit gave it (autoreleased).
        None => unsafe { msg_send![super(view), accessibilityElements] },
    }
}

/// GPUI's view's `accessibilityHitTest:`, or UIView's (when UIKit has one) without a host.
pub(super) fn hit_test(view: &super::MetalView, point: CGPoint) -> *mut AnyObject {
    match view.ivars().with_window(IosWindowState::a11y_host).flatten() {
        Some(host) => host.hit_test(point),
        None if UIView::class()
            .instance_method(sel!(accessibilityHitTest:))
            .is_some() =>
        {
            // SAFETY: UIView implements `accessibilityHitTest:` (checked above).
            unsafe { msg_send![super(view), accessibilityHitTest: point] }
        }
        None => null_mut(),
    }
}

/// After UIView's own `didMoveToWindow`: a view that joined a window tells the host.
pub(super) fn did_move_to_window(view: &super::MetalView) {
    // SAFETY: UIView's own `didMoveToWindow`.
    let _: () = unsafe { msg_send![super(view), didMoveToWindow] };
    if view.window().is_none() {
        return;
    }
    if let Some(host) = view.ivars().with_window(IosWindowState::a11y_host).flatten() {
        host.view_did_appear();
    }
}
