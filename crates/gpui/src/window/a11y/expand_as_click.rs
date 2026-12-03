//! `Expand` and `Collapse` on a node that only takes `Click`.
//!
//! A popup trigger (a menu button, a select, a popover's trigger) sets `aria_expanded` and opens or closes on
//! `Click`. AccessKit's UI Automation adapter shows such a node with the ExpandCollapse pattern instead of Invoke
//! (`accesskit_consumer`'s `is_invocable` leaves out a node that supports expand and collapse), so Narrator opens it
//! with `Expand` and closes it with `Collapse`. When no listener takes those, GPUI handles them as the `Click` they
//! stand for, as Chromium's UIA provider does (`AXPlatformNodeWin::Expand` / `Collapse` run the node's default
//! action). A node with its own `Expand` / `Collapse` listener gets only that, never a second press.

use crate::Window;
use accesskit::{Action, ActionRequest};

impl Window {
    /// The `Click` that stands for `request` when it is an `Expand` or `Collapse`; `None` for any other request.
    pub(crate) fn expand_as_click(&self, request: &ActionRequest) -> Option<ActionRequest> {
        matches!(request.action, Action::Expand | Action::Collapse).then(|| ActionRequest {
            action: Action::Click,
            ..request.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Context, InteractiveElement as _, IntoElement, Render, StatefulInteractiveElement as _,
        Styled as _, TestAppContext, Window, div, px,
    };
    use accesskit::{Action, ActionRequest, Role, TreeId};

    /// A popup trigger that opens and closes on click, and takes `Expand` itself when `takes_expand`.
    struct Trigger {
        open: bool,
        clicks: usize,
        expands: usize,
        takes_expand: bool,
    }

    impl Render for Trigger {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let trigger = div()
                .id("trigger")
                .role(Role::Button)
                .aria_label("Details")
                .aria_expanded(self.open)
                .size(px(100.))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open = !this.open;
                    this.clicks += 1;
                    cx.notify();
                }));
            if !self.takes_expand {
                return trigger;
            }
            let this = cx.entity().downgrade();
            trigger.on_a11y_action(Action::Expand, move |_, _, cx| {
                this.update(cx, |this, cx| {
                    this.open = true;
                    this.expands += 1;
                    cx.notify();
                })
                .ok();
            })
        }
    }

    /// (row name, the trigger takes Expand itself, actions in order, (open, clicks, expands) after them).
    type Row = (&'static str, bool, &'static [Action], (bool, usize, usize));
    const ROWS: [Row; 3] = [
        (
            "an Expand nobody takes presses the trigger: it opens",
            false,
            &[Action::Expand],
            (true, 1, 0),
        ),
        (
            "a Collapse nobody takes presses the trigger again: it closes",
            false,
            &[Action::Expand, Action::Collapse],
            (false, 2, 0),
        ),
        (
            "an Expand the trigger takes is its alone: no second press",
            true,
            &[Action::Expand],
            (true, 0, 1),
        ),
    ];

    #[crate::test]
    fn expand_and_collapse_on_a_click_only_trigger(cx: &mut TestAppContext) {
        for (name, takes_expand, actions, after) in ROWS {
            let (view, cx) = cx.add_window_view(move |_, _| Trigger {
                open: false,
                clicks: 0,
                expands: 0,
                takes_expand,
            });
            cx.simulate_a11y_activation();
            for action in actions {
                let target = cx
                    .a11y_tree_updates()
                    .pop()
                    .and_then(|update| {
                        update
                            .nodes
                            .into_iter()
                            .find(|(_, node)| node.role() == Role::Button)
                    })
                    .map(|(id, _)| id)
                    .expect("the trigger has a node");
                cx.simulate_a11y_action(ActionRequest {
                    action: *action,
                    target_tree: TreeId::ROOT,
                    target_node: target,
                    data: None,
                });
                cx.run_until_parked();
            }
            let now = view.read_with(cx, |t, _| (t.open, t.clicks, t.expands));
            assert_eq!(now, after, "{name}");
        }
    }
}
