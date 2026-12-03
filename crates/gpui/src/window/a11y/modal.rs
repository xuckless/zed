//! What a modal node blocks: everything painted before it, as Flutter's `ModalBarrier` / `BlockSemantics` drop the
//! semantics of the routes under an open dialog on every platform.
//!
//! Only some adapters act on AccessKit's `modal` flag (macOS `isAccessibilityModal`, UIA `IsModal`, AT-SPI's
//! `Modal` state; Android, iOS and the web's semantics DOM have none they read), and even those let a screen reader
//! swipe or arrow out of the dialog into the window behind it. So the window's tree hides what lies behind the
//! topmost modal node itself: for each of its ancestors, every child before the one leading to it (painted under
//! it) gets `hidden`, which every adapter drops with its subtree (`accesskit_consumer`'s filter, the web's
//! `is_hidden`). Children after it (a toast drawn over the dialog) stay.

use super::{ROOT_NODE_ID, announce::topmost_modal};
use accesskit::{NodeId, TreeUpdate};
use gpui_util::collections::FxHashMap;

/// Hides every node painted before the topmost modal node of `update`, except that node's ancestors.
pub(super) fn block_background(update: &mut TreeUpdate) {
    let Some(modal) = topmost_modal(update, ROOT_NODE_ID) else {
        return;
    };
    let parents: FxHashMap<NodeId, NodeId> = update
        .nodes
        .iter()
        .flat_map(|(id, node)| node.children().iter().map(move |child| (*child, *id)))
        .collect();
    let mut behind = Vec::new();
    let mut on_path = modal;
    while let Some(parent) = parents.get(&on_path) {
        if let Some((_, node)) = update.nodes.iter().find(|(id, _)| id == parent) {
            let children = node.children();
            behind.extend(
                children
                    .iter()
                    .take_while(|child| **child != on_path)
                    .copied(),
            );
        }
        on_path = *parent;
    }
    for (id, node) in &mut update.nodes {
        if behind.contains(id) {
            node.set_hidden();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accesskit::{Node, Role, Tree, TreeId};

    const PAGE: NodeId = NodeId(1);
    const BUTTON: NodeId = NodeId(2);
    const DIALOG: NodeId = NodeId(3);
    const FIELD: NodeId = NodeId(4);
    const TOAST: NodeId = NodeId(5);

    /// root → [page → [button], dialog (modal?) → [field], toast]: a dialog deferred over the page, a toast over both.
    fn tree(modal: bool) -> TreeUpdate {
        let with_children = |role, children: Vec<NodeId>| {
            let mut node = Node::new(role);
            node.set_children(children);
            node
        };
        let mut dialog = with_children(Role::Dialog, vec![FIELD]);
        if modal {
            dialog.set_modal();
        }
        TreeUpdate {
            nodes: vec![
                (
                    ROOT_NODE_ID,
                    with_children(Role::Window, vec![PAGE, DIALOG, TOAST]),
                ),
                (PAGE, with_children(Role::Group, vec![BUTTON])),
                (BUTTON, Node::new(Role::Button)),
                (DIALOG, dialog),
                (FIELD, Node::new(Role::TextInput)),
                (TOAST, Node::new(Role::Status)),
            ],
            tree: Some(Tree::new(ROOT_NODE_ID)),
            tree_id: TreeId::ROOT,
            focus: FIELD,
        }
    }

    /// (row name, the dialog is modal, the nodes left hidden).
    const ROWS: [(&str, bool, &[NodeId]); 2] = [
        (
            "a modal dialog hides the page painted under it, not the toast over it",
            true,
            &[PAGE],
        ),
        ("a dialog that is not modal hides nothing", false, &[]),
    ];

    #[test]
    fn a_modal_blocks_what_is_painted_before_it() {
        for (name, modal, hidden) in ROWS {
            let mut update = tree(modal);
            block_background(&mut update);
            let now: Vec<NodeId> = update
                .nodes
                .iter()
                .filter(|(_, node)| node.is_hidden())
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(now, hidden, "{name}");
        }
    }

    /// A page with a button, and a dialog deferred over it (`aria_modal` set or not).
    struct Page(bool);

    impl crate::Render for Page {
        fn render(
            &mut self,
            _: &mut crate::Window,
            _: &mut crate::Context<Self>,
        ) -> impl crate::IntoElement {
            use crate::{
                InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
                deferred, div,
            };
            let page = div()
                .id("page")
                .role(Role::Group)
                .child(div().id("button").role(Role::Button));
            let dialog = div()
                .id("dialog")
                .role(Role::Dialog)
                .aria_modal(self.0)
                .child(div().id("field").role(Role::TextInput));
            div().child(page).child(deferred(dialog))
        }
    }

    /// (row name, `aria_modal`, the page's group and its button reach the adapter).
    const WINDOW_ROWS: [(&str, bool, bool); 2] = [
        ("aria_modal hides the page from the adapter", true, false),
        ("without aria_modal the page stays", false, true),
    ];

    #[crate::test]
    fn aria_modal_blocks_the_page_on_the_test_platform(cx: &mut crate::TestAppContext) {
        for (name, modal, page_shown) in WINDOW_ROWS {
            let (_, cx) = cx.add_window_view(move |_, _| Page(modal));
            cx.simulate_a11y_activation();
            let update = cx.a11y_tree_updates().pop().expect("a tree went out");
            let tree = accesskit_consumer::Tree::new(update, true);
            let state = tree.state();
            let shown = |role| {
                state
                    .root()
                    .filtered_children(accesskit_consumer::common_filter)
                    .any(|child| child.role() == role)
            };
            assert_eq!(shown(Role::Group), page_shown, "{name}");
            assert!(shown(Role::Dialog), "{name}: the dialog stays");
        }
    }
}
