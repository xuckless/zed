//! Native views in the accessibility tree.
//!
//! AccessKit has no node for a foreign view, so each native view's element is a placeholder node: a stable id (from
//! the element's id path), the view's bounds, and the label and role the app gives it
//! ([`NativeView::set_accessibility_label`], [`NativeView::set_accessibility_role`]). Two ways in from there:
//!
//! - **Graft.** An app that has the view's own tree (a web view's, CEF's `CefAccessibilityHandler`) passes it to
//!   [`NativeView::set_accessibility_tree`]. The placeholder becomes an AccessKit graft node (`Node::set_tree_id`)
//!   and the view's tree is sent after the window's own, as its own [`TreeUpdate`] with that [`TreeId`];
//!   `accesskit_consumer` 0.38 stitches it in and routes its actions back here ([`NativeView::on_accessibility_action`]).
//! - **Platform stitching.** Each frame the window tells its platform which nodes are native views without a graft
//!   ([`PlatformWindow::a11y_native_views`](crate::PlatformWindow::a11y_native_views)), so an adapter can put the
//!   platform's own view there: Android `addChild(View)`, iOS `accessibilityElements`, the web `aria-owns`. A grafted
//!   placeholder is never passed: its graft is its content.

use super::{NativeView, NativeViewId, NativeViewState};
use crate::{App, GlobalElementId, SharedString, Window};
use accesskit::{ActionRequest, Node, NodeId, Role, TreeId, TreeUpdate, Uuid};
use std::rc::{Rc, Weak};

/// A native view's placeholder node in the frame last built, with no tree grafted there: what platform adapters
/// stitch the platform's view in by.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeViewA11yNode {
    /// The placeholder's node in the window's tree.
    pub node_id: NodeId,
    /// The view, as the platform window's `attach_native_view` was given it.
    pub view: NativeViewId,
}

/// Why [`NativeView::set_accessibility_tree`] refused a tree: AccessKit's consumer, in every platform adapter, would
/// panic on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidGraft {
    /// The update has no `tree`: a graft is the view's whole tree, its root included.
    #[error("a grafted tree needs `tree` set to its root: pass the view's whole tree")]
    NoTree,
    /// The root, the focus or a child names a node the update does not hold.
    #[error("the grafted tree's {what} {node:?} is not among its nodes")]
    MissingNode {
        /// Which reference: "root", "focus" or "child".
        what: &'static str,
        /// The node it names.
        node: NodeId,
    },
}

/// Handles an action a screen reader sent to a node of a native view's grafted tree.
type GraftActionHandler = Rc<dyn Fn(ActionRequest, &mut Window, &mut App)>;

/// Whether the platform has the view's current tree.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Delivery {
    /// Set since it was last sent: goes out with the next frame that has the graft node.
    Pending,
    /// Sent; resent only when the graft node comes back into the tree (the adapter drops a subtree with its node).
    Delivered,
}

/// The view's own tree, grafted at its placeholder.
struct Graft {
    update: TreeUpdate,
    delivery: Delivery,
}

/// A native view's accessibility: what its placeholder shows, and its grafted tree.
pub(crate) struct NativeViewA11y {
    label: Option<SharedString>,
    role: Role,
    graft: Option<Graft>,
    on_action: Option<GraftActionHandler>,
}

impl Default for NativeViewA11y {
    fn default() -> Self {
        Self {
            label: None,
            // A container of the view's content; `Role::GenericContainer` would be dropped from the tree.
            role: Role::Group,
            graft: None,
            on_action: None,
        }
    }
}

/// Refuses a grafted tree AccessKit's consumer would panic on: one without its root, or naming a node it lacks.
fn check_graft(update: &TreeUpdate) -> Result<(), InvalidGraft> {
    let tree = update.tree.as_ref().ok_or(InvalidGraft::NoTree)?;
    let has = |id: &NodeId| update.nodes.iter().any(|(node_id, _)| node_id == id);
    let children = update.nodes.iter().flat_map(|(_, node)| node.children());
    let named = [("root", &tree.root), ("focus", &update.focus)]
        .into_iter()
        .chain(children.map(|child| ("child", child)));
    for (what, node) in named {
        if !has(node) {
            return Err(InvalidGraft::MissingNode { what, node: *node });
        }
    }
    Ok(())
}

/// The high half of every graft's [`TreeId`] ("parallax" in ASCII); the low half is the view's id, unique per window.
const GRAFT_TREE_NAMESPACE: u64 = 0x7061_7261_6c6c_6178;

fn tree_id(view: NativeViewId) -> TreeId {
    TreeId(Uuid::from_u64_pair(GRAFT_TREE_NAMESPACE, view.0))
}

impl NativeView {
    /// Sets what assistive technology calls the view, read from its placeholder node.
    pub fn set_accessibility_label(&self, label: impl Into<SharedString>) {
        self.0.a11y.borrow_mut().label = Some(label.into());
    }

    /// Sets the placeholder node's role (`Role::Group` by default; a web view might be `Role::WebView`).
    pub fn set_accessibility_role(&self, role: Role) {
        self.0.a11y.borrow_mut().role = role;
    }

    /// Grafts the view's own accessibility tree at its placeholder node, or removes the graft with `None`.
    ///
    /// Pass the view's whole tree each time (`tree` set to its root); GPUI sets the update's `tree_id` to the
    /// view's own and sends it after the next frame's window tree. Node ids are the view's, separate from the
    /// window's. Actions on its nodes go to [`on_accessibility_action`](Self::on_accessibility_action). A tree
    /// AccessKit could not take (no root, or a root, focus or child that is not among its nodes) is refused and the
    /// graft stays as it was.
    pub fn set_accessibility_tree(
        &self,
        update: Option<TreeUpdate>,
        cx: &mut App,
    ) -> Result<(), InvalidGraft> {
        let graft = match update {
            Some(update) => {
                check_graft(&update)?;
                let tree_id = tree_id(self.0.id);
                let mut update = TreeUpdate { tree_id, ..update };
                crate::window::a11y::password::mask_passwords(&mut update);
                Some(Graft {
                    update,
                    delivery: Delivery::Pending,
                })
            }
            None => None,
        };
        self.0.a11y.borrow_mut().graft = graft;
        let window = self.0.window;
        cx.defer(move |cx| {
            window.update(cx, |_, window, _| window.refresh()).ok();
        });
        Ok(())
    }

    /// Handles the screen reader's actions on nodes of the grafted tree (a click in a web page, say).
    pub fn on_accessibility_action(
        &self,
        handler: impl Fn(ActionRequest, &mut Window, &mut App) + 'static,
    ) {
        self.0.a11y.borrow_mut().on_action = Some(Rc::new(handler));
    }
}

impl NativeViewState {
    pub(super) fn a11y_role(&self) -> Role {
        self.a11y.borrow().role
    }

    pub(super) fn write_a11y_info(&self, node: &mut Node) {
        if let Some(label) = &self.a11y.borrow().label {
            node.set_label(label.to_string());
        }
        node.add_action(accesskit::Action::Focus);
    }

    /// Records the placeholder while it prepaints, on top of the node stack: its focus, and either its graft (only
    /// where the view shows: AccessKit allows one graft node per tree) or the node for the platform to stitch.
    pub(super) fn prepaint_a11y(
        &self,
        id: Option<&GlobalElementId>,
        shows_view: bool,
        window: &mut Window,
    ) {
        let Some(id) = id.filter(|_| window.a11y.is_active()) else {
            return;
        };
        let node_id = id.accesskit_node_id();
        if window.a11y.nodes.current_node_id() != Some(node_id) {
            return;
        }
        window.a11y.set_focusable(node_id, self.focus_handle.id);
        let tree_id = (shows_view && self.a11y.borrow().graft.is_some()).then(|| tree_id(self.id));
        // accesskit_consumer follows a focused graft node into its tree and panics when the adapter has none: until
        // the adapter holds the tree the root stands focused, and the focus follows the tree
        // (`send_native_view_trees`).
        let adapter_has_tree =
            tree_id.is_none_or(|tree_id| window.a11y.grafts_sent.contains(&tree_id));
        if self.focus_handle.is_focused(window) && adapter_has_tree {
            window.a11y.set_focus(node_id);
        }
        match tree_id {
            Some(tree_id) => {
                if let Some(node) = window.a11y.nodes.current_node_mut() {
                    node.set_tree_id(tree_id);
                }
                window.a11y.native_view_grafts.push((node_id, self.id));
            }
            None => window.a11y.native_view_nodes.push(NativeViewA11yNode {
                node_id,
                view: self.id,
            }),
        }
    }
}

impl Window {
    /// The native views' placeholder nodes in the tree last built, for platform adapters and tests.
    pub fn a11y_native_view_nodes(&self) -> &[NativeViewA11yNode] {
        &self.a11y.native_view_nodes
    }

    /// Sends the grafted trees whose graft nodes the window's tree just sent: a tree that changed, or one the adapter
    /// lacks (new, or its node is back after a frame without it). A focused view's graft node gets the focus once
    /// the adapter holds its tree, in a focus-only update.
    pub(crate) fn send_native_view_trees(&mut self) {
        let sent_before = std::mem::take(&mut self.a11y.grafts_sent);
        for (node_id, view) in self.a11y.native_view_grafts.clone() {
            let Some(state) = self
                .native_views
                .iter()
                .filter_map(Weak::upgrade)
                .find(|state| state.id == view)
            else {
                continue;
            };
            let mut a11y = state.a11y.borrow_mut();
            let Some(graft) = a11y.graft.as_mut() else {
                continue;
            };
            let tree_id = tree_id(view);
            let adapter_had_tree = sent_before.contains(&tree_id);
            if graft.delivery == Delivery::Pending || !adapter_had_tree {
                self.platform_window.a11y_tree_update(graft.update.clone());
                graft.delivery = Delivery::Delivered;
            }
            self.a11y.grafts_sent.insert(tree_id);
            if !adapter_had_tree && state.focus_handle.is_focused(self) {
                self.platform_window.a11y_tree_update(TreeUpdate {
                    nodes: Vec::new(),
                    tree: None,
                    tree_id: TreeId::ROOT,
                    focus: node_id,
                });
            }
        }
    }

    /// Sends an action on a grafted tree's node to its view's handler; returns whether `request` was for one.
    pub(crate) fn route_a11y_action_to_native_view(
        &mut self,
        request: &ActionRequest,
        cx: &mut App,
    ) -> bool {
        if request.target_tree == TreeId::ROOT {
            return false;
        }
        let handler = self
            .native_views
            .iter()
            .filter_map(Weak::upgrade)
            .find(|view| tree_id(view.id) == request.target_tree)
            .and_then(|view| view.a11y.borrow().on_action.clone());
        if let Some(handler) = handler {
            handler(request.clone(), self, cx);
        }
        true
    }
}

#[cfg(test)]
mod tests;
