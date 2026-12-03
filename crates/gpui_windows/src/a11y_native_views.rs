//! Native views' own UI Automation providers, stitched in at their placeholder nodes.
//!
//! A `NativeView` is a placeholder node in the window's accessibility tree (core's `native_view/a11y.rs`). A view
//! with its own UIA provider (a WebView2 page: `ICoreWebView2CompositionController2::get_AutomationProvider`) hands it
//! to [`set_native_view_automation_provider`]; before each tree update the window gives parallax-accesskit-windows
//! the providers of the placeholders in the tree, and Narrator reads the page in place. A view without one (a swap
//! chain) can graft a tree instead (`NativeView::set_accessibility_tree`).

use crate::WindowsWindowState;
use crate::directx_renderer::native_view_tree::NativeViewAttachment;
use gpui::{NativeView, NativeViewA11yNode};
use gpui_util::ResultExt as _;
use windows::core::IUnknown;

/// The window's native views for UI Automation: each one's provider, and the placeholders of the tree last sent, so
/// a provider set between frames (WebView2's arrives asynchronously, and a window showing only a page draws no frame)
/// reaches the adapter at once.
#[derive(Default)]
pub(crate) struct NativeViewProviders {
    providers: gpui_util::collections::FxHashMap<gpui::NativeViewId, IUnknown>,
    nodes: Vec<NativeViewA11yNode>,
}

/// Sets (or, with `None`, removes) the UI Automation provider of `view`'s content, which screen readers then reach
/// as the child of the view's placeholder node. Returns false when `view` is not attached to a Windows window.
pub fn set_native_view_automation_provider(view: &NativeView, provider: Option<IUnknown>) -> bool {
    let Some(attachment) = view
        .platform_attachment()
        .downcast_ref::<NativeViewAttachment>()
    else {
        return false;
    };
    let Some(window) = attachment.window.upgrade() else {
        return false;
    };
    {
        let providers = &mut window.state.native_view_providers.borrow_mut().providers;
        match provider {
            Some(provider) => providers.insert(attachment.id, provider),
            None => providers.remove(&attachment.id),
        };
    }
    hand_over(&window.state);
    true
}

/// Forgets a dropped view's provider, and takes it from the adapter at once.
pub(crate) fn remove(state: &WindowsWindowState, view: gpui::NativeViewId) {
    state
        .native_view_providers
        .borrow_mut()
        .providers
        .remove(&view);
    hand_over(state);
}

/// Records the placeholders of the tree about to be sent and hands their providers to the adapter.
pub(crate) fn set_nodes(state: &WindowsWindowState, nodes: &[NativeViewA11yNode]) {
    state.native_view_providers.borrow_mut().nodes = nodes.to_vec();
    hand_over(state);
}

/// Gives the adapter the providers of the placeholders in the tree (GPUI passes only those without a graft: a graft
/// is its view's content). While the adapter is busy (inside its own call, as when it asks for the tree) the next
/// frame's hand-over brings them.
fn hand_over(state: &WindowsWindowState) {
    let stitched = {
        let views = state.native_view_providers.borrow();
        views
            .nodes
            .iter()
            .filter_map(|node| Some((node.node_id, views.providers.get(&node.view)?.clone())))
            .collect()
    };
    let Ok(mut a11y) = state.a11y.try_borrow_mut() else {
        return;
    };
    if let Some(a11y) = a11y.as_mut() {
        a11y.adapter.set_native_views(stitched).log_err();
    }
}
