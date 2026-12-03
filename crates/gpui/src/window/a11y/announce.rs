//! Ported from flutter/flutter engine/src/flutter/lib/web_ui/lib/src/engine/semantics/accessibility.dart @ 3.50.1.
//! Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
//!
//! Accessibility announcements ([`Window::announce`]) as AccessKit live regions.
//!
//! Flutter's web engine keeps one hidden `aria-live` element per [`Assertiveness`], sets its text to the message,
//! and clears it after [`LIVE_MESSAGE_DURATION`]. Here each element is a [`Role::Label`] node whose value is the
//! message, with [`Node::set_live`] set: every AccessKit adapter announces a live node when it is added or its text
//! changes (macOS `NSAccessibilityAnnouncementRequestedNotification`, UIA `LiveRegionChanged`, AT-SPI
//! `Announcement`). The node exists only while its message shows, so clearing it never announces an empty string.
//! Like Flutter, the node goes into the topmost modal dialog when one is open, where screen readers still read.

use crate::{App, SharedString, Window};
use accesskit::{Live, Node, NodeId, Role, TreeUpdate};
use gpui_util::collections::FxHashMap;
use std::time::Duration;

/// Determines the assertiveness level of the accessibility announcement.
///
/// It is used to set the priority with which assistive technology should treat announcements.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Assertiveness {
    /// Waits for the screen reader to finish what it is saying.
    Polite,
    /// Interrupts what the screen reader is saying.
    Assertive,
}

/// Duration for which a live message will be present in the DOM for the screen
/// reader to announce it.
///
/// This was determined by trial and error with some extra buffer added.
///
/// Public for platform hosts that write announcements out themselves (the web's semantics DOM), so every platform
/// clears a message after the same time. The trailing no-break space that makes a repeated message differ is added
/// here, once, for every platform ([`Window::announce`]).
pub const LIVE_MESSAGE_DURATION: Duration = Duration::from_millis(300);

/// Each assertiveness's live region: its AccessKit politeness and fixed node id. Ids sit at the top of the
/// `u64` range, away from element-id hashes in practice. To add a level: a row here and an `Assertiveness` variant.
const REGIONS: [(Assertiveness, Live, NodeId); 2] = [
    (Assertiveness::Polite, Live::Polite, NodeId(u64::MAX - 1)),
    (
        Assertiveness::Assertive,
        Live::Assertive,
        NodeId(u64::MAX - 2),
    ),
];

/// The message a live region shows, and which `announce` call put it there (so only that call's timer clears it).
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    text: String,
    generation: u64,
}

/// Per-window announcement state: Flutter's `AccessibilityAnnouncements`.
#[derive(Default)]
pub(crate) struct Announcements {
    shown: FxHashMap<Assertiveness, Shown>,
    /// Whether to append a non-breaking space to the end of the message
    /// before outputting it.
    ///
    /// It's used to work around a VoiceOver bug where announcing the same message
    /// repeatedly results in subsequent messages not being announced despite the
    /// fact that the previous announcement was already removed from the DOM a
    /// long while back. See https://github.com/flutter/flutter/issues/142250.
    append_space: bool,
    next_generation: u64,
}

impl Announcements {
    /// Shows `message` in the region for `assertiveness`; returns the generation its timer passes to [`Self::expire`].
    pub(crate) fn post(&mut self, message: &str, assertiveness: Assertiveness) -> u64 {
        // See the doc-comment for [append_space] for the rationale.
        let text = if self.append_space {
            format!("{message}\u{00A0}")
        } else {
            message.to_string()
        };
        self.append_space = !self.append_space;
        self.next_generation += 1;
        let generation = self.next_generation;
        self.shown.insert(assertiveness, Shown { text, generation });
        generation
    }

    /// Clears the region if `generation` still shows there; returns whether it did.
    pub(crate) fn expire(&mut self, assertiveness: Assertiveness, generation: u64) -> bool {
        let current = self.shown.get(&assertiveness).map(|shown| shown.generation);
        let expired = current == Some(generation);
        if expired {
            self.shown.remove(&assertiveness);
        }
        expired
    }

    /// Adds a live node per shown message to a finished frame's tree, under the topmost modal dialog or the root.
    pub(crate) fn attach(&self, update: &mut TreeUpdate) {
        let Some(root) = update.tree.as_ref().map(|tree| tree.root) else {
            return;
        };
        let parent = topmost_modal(update, root).unwrap_or(root);
        for (assertiveness, live, id) in REGIONS {
            let Some(shown) = self.shown.get(&assertiveness) else {
                continue;
            };
            let mut node = Node::new(Role::Label);
            node.set_value(shown.text.clone());
            node.set_live(live);
            if let Some((_, parent)) = update
                .nodes
                .iter_mut()
                .find(|(node_id, _)| *node_id == parent)
            {
                parent.push_child(id);
                update.nodes.push((id, node));
            }
        }
    }
}

/// The last modal node in reading (document) order, as Flutter's `querySelectorAll('[aria-modal="true"]').last`.
pub(super) fn topmost_modal(update: &TreeUpdate, root: NodeId) -> Option<NodeId> {
    let nodes: FxHashMap<NodeId, &Node> =
        update.nodes.iter().map(|(id, node)| (*id, node)).collect();
    let mut stack = vec![root];
    let mut topmost = None;
    while let Some(id) = stack.pop() {
        let Some(node) = nodes.get(&id) else {
            continue;
        };
        if node.is_modal() {
            topmost = Some(id);
        }
        stack.extend(node.children().iter().rev());
    }
    topmost
}

impl Window {
    /// Makes an accessibility announcement: assistive technology reads `message` out without moving its focus,
    /// as Flutter's `SemanticsService.sendAnnouncement`.
    ///
    /// The message shows in a hidden live region for [`LIVE_MESSAGE_DURATION`] (Flutter's 300 ms), then goes.
    /// Use it for transient news (a saved file, a failed upload); for text that stays on screen and changes, give
    /// its element [`aria_live`](crate::StatefulInteractiveElement::aria_live) instead.
    pub fn announce(
        &mut self,
        message: impl Into<SharedString>,
        assertiveness: Assertiveness,
        cx: &mut App,
    ) {
        let message = message.into();
        if message.is_empty() {
            return;
        }
        let generation = self.a11y.announcements.post(&message, assertiveness);
        self.refresh();
        self.spawn(cx, async move |cx| {
            cx.background_executor().timer(LIVE_MESSAGE_DURATION).await;
            cx.update(|window, _| {
                if window.a11y.announcements.expire(assertiveness, generation) {
                    window.refresh();
                }
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Announcements, Assertiveness, REGIONS};
    use accesskit::{Node, NodeId, Role, Tree, TreeId, TreeUpdate};

    const ROOT: NodeId = NodeId(0);
    const DIALOG_1: NodeId = NodeId(1);
    const DIALOG_2: NodeId = NodeId(2);

    /// What each region shows after the steps: (polite, assertive), `""` for none (Flutter's `expectMessages`).
    fn messages(announcements: &Announcements) -> (String, String) {
        let text = |assertiveness| {
            announcements
                .shown
                .get(&assertiveness)
                .map(|shown| shown.text.clone())
                .unwrap_or_default()
        };
        (text(Assertiveness::Polite), text(Assertiveness::Assertive))
    }

    enum Step {
        Announce(&'static str, Assertiveness),
        /// The timer of the n-th announce (1-based) fires.
        Expire(Assertiveness, u64),
        Expect(&'static str, &'static str),
    }
    use Assertiveness::*;
    use Step::*;

    /// Flutter's `semantics_announcement_test.dart` rows (the channel-decoding rows map to the two levels).
    #[test]
    fn flutter_announcement_rows() {
        let rows: &[(&str, &[Step])] = &[
            (
                "Default value of aria-live is polite when assertiveness is not specified",
                &[
                    Announce("polite message", Polite),
                    Expect("polite message", ""),
                    Expire(Polite, 1),
                    Expect("", ""),
                ],
            ),
            (
                "aria-live is assertive when assertiveness is set to 1",
                &[
                    Announce("assertive message", Assertive),
                    Expect("", "assertive message"),
                    Expire(Assertive, 1),
                    Expect("", ""),
                ],
            ),
            (
                "Rapid-fire messages are each announced",
                &[
                    Announce("Hello", Polite),
                    Expect("Hello", ""),
                    Expire(Polite, 1),
                    Expect("", ""),
                    Announce("There", Polite),
                    Expect("There\u{00A0}", ""),
                    Expire(Polite, 2),
                    Expect("", ""),
                ],
            ),
            (
                "Repeated announcements are modified to ensure screen readers announce them",
                &[
                    Announce("Hello", Polite),
                    Expect("Hello", ""),
                    Expire(Polite, 1),
                    Announce("Hello", Polite),
                    Expect("Hello\u{00A0}", ""),
                    Expire(Polite, 2),
                    Announce("Hello", Polite),
                    Expect("Hello", ""),
                    Expire(Polite, 3),
                    Expect("", ""),
                ],
            ),
            (
                // Not a Flutter row: its timers never overlap a newer message. A stale timer must not clear it.
                "an older announcement's timer leaves a newer message",
                &[
                    Announce("first", Polite),
                    Announce("second", Polite),
                    Expire(Polite, 1),
                    Expect("second\u{00A0}", ""),
                    Expire(Polite, 2),
                    Expect("", ""),
                ],
            ),
        ];
        for (name, steps) in rows {
            let mut announcements = Announcements::default();
            for step in *steps {
                match step {
                    Announce(message, assertiveness) => {
                        announcements.post(message, *assertiveness);
                    }
                    Expire(assertiveness, generation) => {
                        announcements.expire(*assertiveness, *generation);
                    }
                    Expect(polite, assertive) => assert_eq!(
                        messages(&announcements),
                        (polite.to_string(), assertive.to_string()),
                        "{name}"
                    ),
                }
            }
        }
    }

    /// root → [dialog 1 (modal?), dialog 2 (modal?)]
    fn tree(modal: [bool; 2]) -> TreeUpdate {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![DIALOG_1, DIALOG_2]);
        let dialog = |modal| {
            let mut node = Node::new(Role::Dialog);
            if modal {
                node.set_modal();
            }
            node
        };
        TreeUpdate {
            nodes: vec![
                (DIALOG_1, dialog(modal[0])),
                (DIALOG_2, dialog(modal[1])),
                (ROOT, root),
            ],
            tree: Some(Tree::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus: ROOT,
        }
    }

    /// Flutter's modal rows: where the live node goes, and that it is a live label holding the message.
    #[test]
    fn flutter_modal_rows() {
        let rows = [
            (
                "announcement works without modal dialog present",
                [false, false],
                ROOT,
            ),
            (
                "announcement is moved into modal dialog and back",
                [true, false],
                DIALOG_1,
            ),
            (
                "uses topmost modal dialog when multiple modals exist",
                [true, true],
                DIALOG_2,
            ),
        ];
        let (_, live, region) = REGIONS[0];
        for (name, modal, parent) in rows {
            let mut announcements = Announcements::default();
            announcements.post("modal message", Polite);
            let mut update = tree(modal);
            announcements.attach(&mut update);
            let node = |id| {
                update
                    .nodes
                    .iter()
                    .find(|(node_id, _)| *node_id == id)
                    .map(|(_, node)| node.clone())
                    .unwrap()
            };
            assert!(node(parent).children().contains(&region), "{name}");
            let region_node = node(region);
            assert_eq!(
                (region_node.role(), region_node.value(), region_node.live()),
                (Role::Label, Some("modal message"), Some(live)),
                "{name}"
            );
            // Once cleared, the next frame has no live node ("…and back").
            announcements.expire(Polite, 1);
            let mut update = tree(modal);
            announcements.attach(&mut update);
            assert!(update.nodes.iter().all(|(id, _)| *id != region), "{name}");
        }
    }

    /// Through a window: `aria_live` reaches the node, and `announce` adds a live node for 300 ms, then removes it.
    mod window {
        use super::super::{Assertiveness, LIVE_MESSAGE_DURATION, REGIONS};
        use crate::{
            Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
            StatefulInteractiveElement as _, TestAppContext, VisualTestContext, Window, div,
        };
        use accesskit::{Live, Node, NodeId, Role};

        struct Counter;

        impl Render for Counter {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().child(
                    div()
                        .id("count")
                        .role(Role::Label)
                        .aria_label("Count: 1")
                        .aria_live(Live::Polite),
                )
            }
        }

        fn last_nodes(cx: &mut VisualTestContext) -> Vec<(NodeId, Node)> {
            cx.a11y_tree_updates()
                .pop()
                .map(|update| update.nodes)
                .unwrap_or_default()
        }

        #[crate::test]
        fn live_regions_and_announcements_reach_the_tree(cx: &mut TestAppContext) {
            let (_, cx) = cx.add_window_view(|_, _| Counter);
            cx.simulate_a11y_activation();
            let counter = last_nodes(cx)
                .into_iter()
                .find(|(_, node)| node.label() == Some("Count: 1"))
                .map(|(_, node)| node.live());
            assert_eq!(counter, Some(Some(Live::Polite)), "aria_live");

            // (row name, assertiveness): each level's region shows the message, then is gone after 300 ms.
            for (name, assertiveness) in [
                ("polite announcement", Assertiveness::Polite),
                ("assertive announcement", Assertiveness::Assertive),
            ] {
                let (_, politeness, region) = REGIONS
                    .into_iter()
                    .find(|(level, _, _)| *level == assertiveness)
                    .unwrap();
                cx.update(|window, cx| window.announce("Saved", assertiveness, cx));
                cx.run_until_parked();
                let nodes = last_nodes(cx);
                let node = nodes
                    .iter()
                    .find(|(id, _)| *id == region)
                    .map(|(_, node)| node);
                assert_eq!(
                    node.map(|node| (node.role(), node.live())),
                    Some((Role::Label, Some(politeness))),
                    "{name}"
                );
                assert!(
                    node.and_then(|node| node.value())
                        .is_some_and(|value| value.starts_with("Saved")),
                    "{name}"
                );
                cx.executor().advance_clock(LIVE_MESSAGE_DURATION);
                cx.run_until_parked();
                assert!(
                    last_nodes(cx).iter().all(|(id, _)| *id != region),
                    "{name}: cleared"
                );
            }
        }
    }
}
