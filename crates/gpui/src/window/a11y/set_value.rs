//! `SetValue` on a node that only steps.
//!
//! AT-SPI's Value interface (Orca) and UIA's RangeValue pattern (Narrator) change a range by setting a number,
//! but a widget may take only `Increment` and `Decrement` (upstream's counter, a stepper). When no listener takes a
//! node's `SetValue`, GPUI turns it into one step toward the value asked for, as Flutter's web engine turns the
//! browser's change to its `<input type="range">` surrogate into one `increase` or `decrease`
//! (`engine/src/flutter/lib/web_ui/lib/src/engine/semantics/incrementable.dart` @ 3.50.1, its `change` listener:
//! `if (newInputValue > _currentSurrogateValue) ... increase ... else if (newInputValue < _currentSurrogateValue)
//! ... decrease`). Ported from flutter/flutter at 3.50.1 (ae9b586f34). Copyright 2014 The Flutter Authors.
//! BSD-3-Clause, see third_party/flutter/LICENSE.

use super::A11yNodeBuilder;
use crate::Window;
use accesskit::{Action, ActionData, ActionRequest, NodeId};
use std::cmp::Ordering;

impl A11yNodeBuilder {
    /// Records a node's numeric value as it is added, for a `SetValue` on it to step from.
    pub(super) fn note_numeric_value(&mut self, id: NodeId, node: &accesskit::Node) {
        if let Some(value) = node.numeric_value() {
            self.numeric_values.insert(id, value);
        }
    }
}

/// The one step a `SetValue` to `requested` takes from `current`: Flutter's rule, none for an equal value (or NaN).
fn step_toward(current: f64, requested: f64) -> Option<Action> {
    match requested.partial_cmp(&current)? {
        Ordering::Greater => Some(Action::Increment),
        Ordering::Less => Some(Action::Decrement),
        Ordering::Equal => None,
    }
}

impl Window {
    /// The `Increment` or `Decrement` that stands for `request` when it is a numeric `SetValue` on a node with a
    /// value in the tree last built; `None` for any other request.
    pub(crate) fn set_value_as_step(&self, request: &ActionRequest) -> Option<ActionRequest> {
        let (Action::SetValue, Some(ActionData::NumericValue(requested))) =
            (request.action, &request.data)
        else {
            return None;
        };
        let current = self.a11y.nodes.numeric_values.get(&request.target_node)?;
        Some(ActionRequest {
            action: step_toward(*current, *requested)?,
            data: None,
            ..request.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Context, InteractiveElement as _, IntoElement, Render, StatefulInteractiveElement as _,
        TestAppContext, div,
    };
    use accesskit::{Role, TreeId};

    /// (row name, current, requested, step). Flutter's incrementable change listener, one row per branch.
    const STEPS: [(&str, f64, f64, Option<Action>); 4] = [
        (
            "above the current value: one increase",
            2.,
            5.,
            Some(Action::Increment),
        ),
        (
            "below the current value: one decrease",
            2.,
            -1.,
            Some(Action::Decrement),
        ),
        ("the current value: nothing", 2., 2., None),
        ("not a number: nothing", 2., f64::NAN, None),
    ];

    #[test]
    fn set_value_steps_toward_the_value() {
        for (name, current, requested, step) in STEPS {
            assert_eq!(step_toward(current, requested), step, "{name}");
        }
    }

    /// Upstream's counter: a spin button that takes only `Increment` and `Decrement`.
    struct Counter {
        count: i32,
        set_values: usize,
        takes_set_value: bool,
    }

    impl Render for Counter {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let this = cx.entity().downgrade();
            let step = move |delta: i32| {
                let this = this.clone();
                move |_: Option<&ActionData>, _: &mut Window, cx: &mut crate::App| {
                    this.update(cx, |this, cx| {
                        this.count += delta;
                        cx.notify();
                    })
                    .ok();
                }
            };
            let counter = div()
                .id("counter")
                .role(Role::SpinButton)
                .aria_numeric_value(f64::from(self.count))
                .on_a11y_action(Action::Increment, step(1))
                .on_a11y_action(Action::Decrement, step(-1));
            if !self.takes_set_value {
                return counter;
            }
            let this = cx.entity().downgrade();
            counter.on_a11y_action(Action::SetValue, move |_, _, cx| {
                this.update(cx, |this, _| this.set_values += 1).ok();
            })
        }
    }

    /// (row name, the counter takes SetValue itself, requested values in order, count after each, SetValues it took).
    type Row = (&'static str, bool, &'static [f64], &'static [i32], usize);
    const ROWS: [Row; 2] = [
        (
            "a SetValue nobody takes steps the counter once each",
            false,
            &[5., 5., 0., 1.],
            &[1, 2, 1, 1],
            0,
        ),
        (
            "a SetValue the counter takes is the counter's",
            true,
            &[5.],
            &[0],
            1,
        ),
    ];

    #[crate::test]
    fn set_value_on_a_stepper(cx: &mut TestAppContext) {
        for (name, takes_set_value, requested, counts, set_values) in ROWS {
            let (view, cx) = cx.add_window_view(move |_, _| Counter {
                count: 0,
                set_values: 0,
                takes_set_value,
            });
            cx.simulate_a11y_activation();
            for (value, count) in requested.iter().zip(counts) {
                let target = cx
                    .a11y_tree_updates()
                    .pop()
                    .and_then(|update| {
                        update
                            .nodes
                            .into_iter()
                            .find(|(_, node)| node.role() == Role::SpinButton)
                    })
                    .map(|(id, _)| id)
                    .expect("the counter has a node");
                cx.simulate_a11y_action(ActionRequest {
                    action: Action::SetValue,
                    target_tree: TreeId::ROOT,
                    target_node: target,
                    data: Some(ActionData::NumericValue(*value)),
                });
                cx.run_until_parked();
                let now = view.read_with(cx, |counter, _| counter.count);
                assert_eq!(now, *count, "{name}: after {value}");
            }
            let took = view.read_with(cx, |counter, _| counter.set_values);
            assert_eq!(took, set_values, "{name}");
        }
    }
}
