use super::tree_id;
use crate::{
    Context, IntoElement, NativeView, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, Window, div, px,
};
use super::InvalidGraft;
use accesskit::{Action, ActionRequest, Node, NodeId, Role, Tree, TreeId, TreeUpdate};
use std::{cell::RefCell, ptr::NonNull, rc::Rc};

struct Host {
    view: NativeView,
    shown: bool,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let host = div().w(px(200.)).h(px(100.));
        if self.shown {
            host.child(self.view.clone())
        } else {
            host
        }
    }
}

fn open(cx: &mut TestAppContext) -> (crate::Entity<Host>, &mut VisualTestContext) {
    cx.add_window_view(|window, cx| Host {
        // SAFETY: The test platform never reads the view it is given.
        view: unsafe { NativeView::new(NonNull::dangling(), window, cx) }
            .expect("the test platform attaches native views"),
        shown: true,
    })
}

/// A web page's tree as CEF would hand it over: a document with one link.
fn page(link: &str) -> TreeUpdate {
    let mut document = Node::new(Role::Document);
    document.set_children(vec![NodeId(2)]);
    let mut link_node = Node::new(Role::Link);
    link_node.set_label(link.to_string());
    TreeUpdate {
        nodes: vec![(NodeId(1), document), (NodeId(2), link_node)],
        tree: Some(Tree::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
    }
}

/// What the adapter was sent since the last call: (tree id, root label or role) per update.
fn sent(cx: &mut VisualTestContext, from: &mut usize) -> Vec<TreeUpdate> {
    let updates = cx.a11y_tree_updates();
    let new = updates[*from..].to_vec();
    *from = updates.len();
    new
}

fn placeholder(update: &TreeUpdate) -> Option<&Node> {
    update
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some("Browser"))
        .map(|(_, node)| node)
}

#[crate::test]
fn a_native_view_has_a_placeholder_and_a_graft(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    cx.update(|_, cx| {
        let view = host.read(cx).view.clone();
        view.set_accessibility_label("Browser");
        view.set_accessibility_role(Role::WebView);
    });
    cx.simulate_a11y_activation();
    let mut from = 0;
    let first = sent(cx, &mut from);
    let tree = first.last().expect("a tree update");
    let node = placeholder(tree).expect("the placeholder");
    assert_eq!(
        (
            node.role(),
            node.tree_id(),
            node.supports_action(Action::Focus)
        ),
        (Role::WebView, None, true),
        "placeholder without a graft"
    );
    let nodes = cx.update(|window, _| window.a11y_native_view_nodes().to_vec());
    assert_eq!(nodes.len(), 1, "one native view in the map");
    let view_id = cx.update(|_, cx| host.read(cx).view.0.id);
    assert_eq!(nodes[0].view, view_id);

    // (row, step, the placeholder after it (`None`: not in the tree; `Some(grafted)`), the grafted trees' links sent).
    type Step = Box<dyn Fn(&crate::Entity<Host>, &mut VisualTestContext)>;
    let graft = tree_id(view_id);
    let rows: Vec<(&str, Step, Option<bool>, Vec<&str>)> = vec![
        (
            "a tree makes the placeholder a graft node, sent after the window's",
            Box::new(|host, cx| {
                cx.update(|_, cx| {
                    host.read(cx)
                        .view
                        .clone()
                        .set_accessibility_tree(Some(page("Home")), cx)
                        .expect("a whole tree")
                })
            }),
            Some(true),
            vec!["Home"],
        ),
        (
            "an unchanged tree is not resent",
            Box::new(|_, cx| cx.update(|window, _| window.refresh())),
            Some(true),
            vec![],
        ),
        (
            "a changed tree is",
            Box::new(|host, cx| {
                cx.update(|_, cx| {
                    host.read(cx)
                        .view
                        .clone()
                        .set_accessibility_tree(Some(page("News")), cx)
                        .expect("a whole tree")
                })
            }),
            Some(true),
            vec!["News"],
        ),
        (
            "unpainted: no placeholder, no graft",
            Box::new(|host, cx| {
                cx.update(|_, cx| {
                    host.update(cx, |host, cx| {
                        host.shown = false;
                        cx.notify()
                    })
                })
            }),
            None,
            vec![],
        ),
        (
            "painted again: the tree is resent with its graft node",
            Box::new(|host, cx| {
                cx.update(|_, cx| {
                    host.update(cx, |host, cx| {
                        host.shown = true;
                        cx.notify()
                    })
                })
            }),
            Some(true),
            vec!["News"],
        ),
        (
            "removing the tree removes the graft",
            Box::new(|host, cx| {
                cx.update(|_, cx| host.read(cx).view.clone().set_accessibility_tree(None, cx).expect("no tree"))
            }),
            Some(false),
            vec![],
        ),
    ];
    for (name, step, grafted, links) in rows {
        step(&host, cx);
        cx.run_until_parked();
        let updates = sent(cx, &mut from);
        let window_tree = updates.iter().find(|update| update.tree_id == TreeId::ROOT);
        let node = window_tree.and_then(placeholder);
        assert_eq!(
            node.map(|node| node.tree_id()),
            grafted.map(|grafted| grafted.then_some(graft)),
            "{name}"
        );
        // Only a placeholder without a graft is the platform's to stitch.
        let stitched = cx.update(|window, _| window.a11y_native_view_nodes().len());
        assert_eq!(stitched, usize::from(grafted == Some(false)), "{name}: stitched");
        let grafts: Vec<&TreeUpdate> = updates
            .iter()
            .filter(|update| update.tree_id != TreeId::ROOT)
            .collect();
        assert!(
            grafts.iter().all(|update| update.tree_id == graft),
            "{name}"
        );
        let labels: Vec<&str> = grafts
            .iter()
            .flat_map(|update| update.nodes.iter().filter_map(|(_, node)| node.label()))
            .collect();
        assert_eq!(labels, links, "{name}");
        // A graft must follow the update holding its graft node (accesskit_consumer panics otherwise).
        if let Some(position) = updates.iter().position(|update| update.tree_id == graft) {
            assert!(
                updates[..position]
                    .iter()
                    .any(|update| update.tree_id == TreeId::ROOT),
                "{name}"
            );
        }
    }
}

#[crate::test]
fn actions_on_a_grafted_tree_reach_the_view(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    let heard = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let view = host.read(cx).view.clone();
        let heard = heard.clone();
        view.on_accessibility_action(move |request, _, _| heard.borrow_mut().push(request));
        view.set_accessibility_tree(Some(page("Home")), cx)
            .expect("a whole tree");
    });
    cx.simulate_a11y_activation();
    let view_id = cx.update(|_, cx| host.read(cx).view.0.id);
    let click = ActionRequest {
        action: Action::Click,
        target_tree: tree_id(view_id),
        target_node: NodeId(2),
        data: None,
    };
    cx.simulate_a11y_action(click.clone());
    assert_eq!(*heard.borrow(), vec![click]);
}

#[crate::test]
fn focusing_the_placeholder_focuses_the_view(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    cx.simulate_a11y_activation();
    let node = cx.update(|window, _| window.a11y_native_view_nodes()[0].node_id);
    cx.simulate_a11y_action(ActionRequest {
        action: Action::Focus,
        target_tree: TreeId::ROOT,
        target_node: node,
        data: None,
    });
    let focused = cx.update(|window, cx| {
        let handle = crate::Focusable::focus_handle(&host.read(cx).view, cx);
        handle.is_focused(window)
    });
    assert!(focused, "the view's focus handle");
    let update = cx.a11y_tree_updates().pop().expect("a tree update");
    assert_eq!(update.focus, node, "the placeholder is the tree's focus");
}

/// Feeds updates through AccessKit's consumer, as every platform adapter does: the first one (an activation's
/// answer) makes the tree. The consumer panics on an update it cannot take, which aborts a platform adapter.
fn consume(updates: &[TreeUpdate]) -> accesskit_consumer::Tree {
    struct Changes;
    impl accesskit_consumer::TreeChangeHandler for Changes {
        fn node_added(&mut self, _: &accesskit_consumer::Node) {}
        fn node_updated(&mut self, _: &accesskit_consumer::Node, _: &accesskit_consumer::Node) {}
        fn focus_moved(
            &mut self,
            _: Option<&accesskit_consumer::Node>,
            _: Option<&accesskit_consumer::Node>,
        ) {
        }
        fn node_removed(&mut self, _: &accesskit_consumer::Node) {}
    }
    let (answer, rest) = updates.split_first().expect("an activation's answer");
    let mut tree = accesskit_consumer::Tree::new(answer.clone(), true);
    for update in rest {
        tree.update_and_process_changes(update.clone(), &mut Changes);
    }
    tree
}

/// A focused native view with a grafted tree: AccessKit's consumer takes every update a screen reader gets (a focused
/// graft node whose tree the adapter lacks panics it), and focus ends in the graft whenever the view shows.
#[crate::test]
fn a_focused_graft_reaches_the_screen_reader(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    cx.update(|window, cx| {
        let view = host.read(cx).view.clone();
        view.set_accessibility_label("Browser");
        view.set_accessibility_tree(Some(page("Home")), cx)
            .expect("a whole tree");
        window.focus(&crate::Focusable::focus_handle(&view, cx), cx);
    });
    cx.run_until_parked();
    fn show(host: &crate::Entity<Host>, cx: &mut VisualTestContext, shown: bool) {
        cx.update(|_, cx| {
            host.update(cx, |host, cx| {
                host.shown = shown;
                cx.notify()
            })
        });
        cx.run_until_parked();
    }
    // (row, step, whether the adapter starts a new tree with it)
    type Step = Box<dyn Fn(&crate::Entity<Host>, &mut VisualTestContext)>;
    let rows: Vec<(&str, Step, bool)> = vec![
        (
            "activated while the view is focused",
            Box::new(|_, cx| cx.simulate_a11y_activation()),
            true,
        ),
        (
            "its tree changes",
            Box::new(|host, cx| {
                cx.update(|_, cx| {
                    host.read(cx)
                        .view
                        .clone()
                        .set_accessibility_tree(Some(page("News")), cx)
                        .expect("a whole tree")
                });
                cx.run_until_parked();
            }),
            false,
        ),
        ("unpainted", Box::new(|host, cx| show(host, cx, false)), false),
        ("painted again", Box::new(|host, cx| show(host, cx, true)), false),
        (
            "deactivated, then activated again",
            Box::new(|_, cx| {
                cx.simulate_a11y_deactivation();
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                cx.simulate_a11y_activation();
            }),
            true,
        ),
    ];
    let mut tree_start = 0;
    for (name, step, new_tree) in rows {
        let before = cx.a11y_tree_updates().len();
        step(&host, cx);
        if new_tree {
            tree_start = before;
        }
        let updates = cx.a11y_tree_updates();
        let sent = &updates[tree_start..];
        let tree = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| consume(sent)))
            .unwrap_or_else(|_| panic!("{name}: the consumer refused an update: {sent:#?}"));
        let focus = tree.state().focus().map(|node| node.role());
        let shown = cx.update(|_, cx| host.read(cx).shown);
        let want = if shown { Role::Document } else { Role::Window };
        assert_eq!(focus, Some(want), "{name}");
    }
}

/// A tree AccessKit's consumer would panic on is refused, and the graft stays as it was:
/// (row, how the page's tree is broken, the error).
#[crate::test]
fn a_tree_accesskit_cannot_take_is_refused(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    type Break = fn(&mut TreeUpdate);
    let rows: [(&str, Break, InvalidGraft); 4] = [
        ("no tree", |update| update.tree = None, InvalidGraft::NoTree),
        (
            "a root it lacks",
            |update| update.tree = Some(Tree::new(NodeId(9))),
            InvalidGraft::MissingNode { what: "root", node: NodeId(9) },
        ),
        (
            "a focus it lacks",
            |update| update.focus = NodeId(9),
            InvalidGraft::MissingNode { what: "focus", node: NodeId(9) },
        ),
        (
            "a child it lacks",
            |update| update.nodes.truncate(1),
            InvalidGraft::MissingNode { what: "child", node: NodeId(2) },
        ),
    ];
    for (name, broken, error) in rows {
        let result = cx.update(|_, cx| {
            let mut update = page("Home");
            broken(&mut update);
            host.read(cx).view.clone().set_accessibility_tree(Some(update), cx)
        });
        assert_eq!(result, Err(error), "{name}");
        let graft = cx.update(|_, cx| host.read(cx).view.0.a11y.borrow().graft.is_some());
        assert!(!graft, "{name}: no graft");
    }
}

/// A password field in a grafted tree reaches the adapter masked, as the window's own do (window/a11y/password.rs).
#[crate::test]
fn a_grafted_password_is_masked(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    cx.update(|_, cx| {
        let mut update = page("Home");
        let mut field = Node::new(Role::PasswordInput);
        field.set_value("hunter2");
        update.nodes[0].1.push_child(NodeId(3));
        update.nodes.push((NodeId(3), field));
        host.read(cx)
            .view
            .clone()
            .set_accessibility_tree(Some(update), cx)
            .expect("a whole tree");
    });
    cx.simulate_a11y_activation();
    let values: Vec<String> = cx
        .a11y_tree_updates()
        .iter()
        .filter(|update| update.tree_id != TreeId::ROOT)
        .flat_map(|update| &update.nodes)
        .filter(|(_, node)| node.role() == Role::PasswordInput)
        .filter_map(|(_, node)| node.value().map(str::to_owned))
        .collect();
    assert_eq!(values, vec!["\u{2022}".repeat(7)]);
}

/// A one-shot client reads the activation's answer and what follows before the next frame (patch 0094): the answer
/// holds the graft node, and the grafted tree comes right after it, ahead of the activation's frame.
#[crate::test]
fn the_activation_answer_is_followed_by_the_graft(cx: &mut TestAppContext) {
    let (host, cx) = open(cx);
    cx.update(|_, cx| {
        host.read(cx)
            .view
            .clone()
            .set_accessibility_tree(Some(page("Home")), cx)
            .expect("a whole tree");
    });
    cx.run_until_parked();
    cx.simulate_a11y_activation();
    let view_id = cx.update(|_, cx| host.read(cx).view.0.id);
    let trees: Vec<TreeId> = cx
        .a11y_tree_updates()
        .iter()
        .map(|update| update.tree_id)
        .take(2)
        .collect();
    assert_eq!(trees, vec![TreeId::ROOT, tree_id(view_id)]);
}
