//! Scroll containers in the accessibility tree: their scroll position and range, and the screen reader's scroll
//! actions (`ScrollUp` / `Down` / `Left` / `Right`, `SetScrollOffset`, `ScrollIntoView`).
//!
//! Partly ported from flutter/flutter @ 3.50.1 (Copyright 2014 The Flutter Authors. BSD-3-Clause, see
//! third_party/flutter/LICENSE): which scroll actions a container offers (`ScrollPosition._updateSemanticActions`,
//! packages/flutter/lib/src/widgets/scroll_position.dart), how far one moves (`RenderSemanticsGestureHandler`'s
//! `scrollFactor`, packages/flutter/lib/src/rendering/proxy_box.dart) and the scroll that reveals a node
//! (`RenderViewportBase.showInViewport` and `RevealedOffset.clampOffset`,
//! packages/flutter/lib/src/rendering/viewport.dart).
//!
//! A scroll container (an overflow-scroll `div`, `uniform_list`, `list`) reports itself here while it prepaints,
//! with its node still on top of the builder's stack, so only containers with an id and a role get a node.
//! Positions are AccessKit's: physical pixels like node bounds, scrolled distance from 0 (GPUI's offsets are
//! negative). Node bounds already follow scrolling: children prepaint inside their container's element offset.

use super::{A11y, ROOT_NODE_ID};
use crate::{Along, Axis, Bounds, ListState, Pixels, Point, Window, point, px};
use accesskit::{Action, ActionData, ActionRequest, NodeId, ScrollHint, ScrollUnit};
use std::{cell::RefCell, rc::Rc};

/// What a scroll action moves: a div's (or uniform list's) offset, or a `list`'s state.
#[derive(Clone)]
pub(crate) enum Scroller {
    /// GPUI's offset: `-position`, shared with the element's `ScrollHandle`.
    Offset(Rc<RefCell<Point<Pixels>>>),
    List(ListState),
}

impl Scroller {
    /// The scrolled distance, positive (logical pixels).
    fn position(&self) -> Point<Pixels> {
        match self {
            Self::Offset(offset) => -*offset.borrow(),
            Self::List(state) => -state.scroll_px_offset_for_scrollbar(),
        }
    }

    fn set_position(&self, position: Point<Pixels>) {
        match self {
            Self::Offset(offset) => *offset.borrow_mut() = -position,
            Self::List(state) => state.scroll_by(position.y - self.position().y),
        }
    }
}

/// A scroll container in this frame's tree.
pub(crate) struct ScrollContainer {
    scroller: Scroller,
    /// Window coordinates, logical pixels.
    bounds: Bounds<Pixels>,
    max: Point<Pixels>,
    /// Which axes scroll (overflow `Scroll`).
    axes: Point<bool>,
}

/// The fraction of the viewport extent one scroll action moves (Flutter's `scrollFactor`).
const SCROLL_FACTOR: f32 = 0.8;

/// Sets one of a node's scroll properties.
type SetScroll = fn(&mut accesskit::Node, f64);

/// (axis, backward action, forward action, position, min and max setters): Flutter's `AxisDirection.right` and
/// `.down` rows of `_updateSemanticActions`, in AccessKit's names (AccessKit's `ScrollDown` reveals what is further
/// down). To add a reversed axis: a row with the actions swapped.
const AXES: [(Axis, Action, Action, SetScroll, SetScroll, SetScroll); 2] = [
    (
        Axis::Horizontal,
        Action::ScrollLeft,
        Action::ScrollRight,
        accesskit::Node::set_scroll_x,
        accesskit::Node::set_scroll_x_min,
        accesskit::Node::set_scroll_x_max,
    ),
    (
        Axis::Vertical,
        Action::ScrollUp,
        Action::ScrollDown,
        accesskit::Node::set_scroll_y,
        accesskit::Node::set_scroll_y_min,
        accesskit::Node::set_scroll_y_max,
    ),
];

/// Where `ScrollIntoView` puts the node on each axis.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Reveal {
    /// Flutter's `showInViewport`: don't move if shown, else the nearer edge.
    Nearest,
    /// The node's leading edge at the viewport's (Flutter's alignment 0.0).
    Leading,
    /// The node's trailing edge at the viewport's (alignment 1.0).
    Trailing,
}

/// AccessKit's hint → reveal per axis, in [`AXES`] order (x, y), Chromium's alignments (an edge hint leaves the other
/// axis at the nearest edge). To add a hint: a row.
const HINTS: [(Option<ScrollHint>, [Reveal; 2]); 7] = [
    (None, [Reveal::Nearest, Reveal::Nearest]),
    (
        Some(ScrollHint::TopLeft),
        [Reveal::Leading, Reveal::Leading],
    ),
    (
        Some(ScrollHint::BottomRight),
        [Reveal::Trailing, Reveal::Trailing],
    ),
    (
        Some(ScrollHint::TopEdge),
        [Reveal::Nearest, Reveal::Leading],
    ),
    (
        Some(ScrollHint::BottomEdge),
        [Reveal::Nearest, Reveal::Trailing],
    ),
    (
        Some(ScrollHint::LeftEdge),
        [Reveal::Leading, Reveal::Nearest],
    ),
    (
        Some(ScrollHint::RightEdge),
        [Reveal::Trailing, Reveal::Nearest],
    ),
];

/// Returns the offset that reveals the node, or `None` when it is between leading and trailing edge and hence
/// already fully shown (Flutter's `RevealedOffset.clampOffset`, offsets only).
fn clamp_offset(
    leading_edge_offset: f32,
    trailing_edge_offset: f32,
    current_offset: f32,
) -> Option<f32> {
    let inverted = leading_edge_offset < trailing_edge_offset;
    let (smaller, larger) = if inverted {
        (leading_edge_offset, trailing_edge_offset)
    } else {
        (trailing_edge_offset, leading_edge_offset)
    };
    if current_offset > larger {
        Some(larger)
    } else if current_offset < smaller {
        Some(smaller)
    } else {
        None
    }
}

/// The new position on one axis that shows `target` in `viewport` (both `(start, end)`, window coordinates).
fn reveal(reveal: Reveal, current: f32, target: (f32, f32), viewport: (f32, f32)) -> f32 {
    let leading_edge_offset = current + target.0 - viewport.0;
    let trailing_edge_offset = current + target.1 - viewport.1;
    match reveal {
        Reveal::Nearest => {
            clamp_offset(leading_edge_offset, trailing_edge_offset, current).unwrap_or(current)
        }
        Reveal::Leading => leading_edge_offset,
        Reveal::Trailing => trailing_edge_offset,
    }
}

impl A11y {
    /// Records a scroll container prepainting with `node_id` on top of the stack and writes its scroll state and
    /// actions into that node. Does nothing for a container that has no node.
    pub(crate) fn report_scroll(
        &mut self,
        node_id: NodeId,
        scroller: Scroller,
        bounds: Bounds<Pixels>,
        position: Point<Pixels>,
        max: Point<Pixels>,
        axes: Point<bool>,
        scale: f32,
    ) {
        if !self.is_active() || self.nodes.ids_stack.last() != Some(&node_id) {
            return;
        }
        let Some(node) = self.nodes.nodes_stack.last_mut() else {
            return;
        };
        let physical = |value: Pixels| f64::from(value.0 * scale);
        let mut scrolls = false;
        for (axis, backward, forward, set, set_min, set_max) in AXES {
            if !axes.along(axis) {
                continue;
            }
            let (position, max) = (position.along(axis), max.along(axis));
            set(node, physical(position));
            set_min(node, 0.0);
            set_max(node, physical(max));
            // Nothing to scroll (content no longer than the viewport): Flutter offers no action.
            if max <= px(0.) {
                continue;
            }
            scrolls = true;
            if position > px(0.) {
                node.add_action(backward);
            }
            if position < max {
                node.add_action(forward);
            }
            node.add_action(Action::SetScrollOffset);
        }
        if scrolls {
            node.set_clips_children();
        }
        self.scroll_containers.insert(
            node_id,
            ScrollContainer {
                scroller,
                bounds,
                max,
                axes,
            },
        );
    }
}

impl Window {
    /// The built-in handling of AccessKit's scroll actions; returns whether `request` was one this frame could do.
    pub(crate) fn handle_a11y_scroll(&mut self, request: &ActionRequest) -> bool {
        let scale = self.scale_factor();
        let moved = match (request.action, &request.data) {
            (Action::ScrollIntoView, data) => {
                let hint = match data {
                    Some(ActionData::ScrollHint(hint)) => Some(*hint),
                    _ => None,
                };
                self.scroll_node_into_view(request.target_node, hint)
            }
            (Action::SetScrollOffset, Some(ActionData::SetScrollOffset(offset))) => {
                let to = point(px(offset.x as f32 / scale), px(offset.y as f32 / scale));
                self.a11y
                    .scroll_containers
                    .get(&request.target_node)
                    .map(|container| container.scroller.set_position(clamped(container, to)))
                    .is_some()
            }
            (
                Action::ScrollUp | Action::ScrollDown | Action::ScrollLeft | Action::ScrollRight,
                data,
            ) => {
                let line = self.line_height();
                let Some(container) = self.a11y.scroll_containers.get(&request.target_node) else {
                    return false;
                };
                // The axis and direction each action moves the position: its row in `AXES`.
                let Some((axis, sign)) = AXES.iter().find_map(|(axis, backward, forward, ..)| {
                    [(*backward, -1.), (*forward, 1.)]
                        .into_iter()
                        .find(|(action, _)| *action == request.action)
                        .map(|(_, sign)| (*axis, sign))
                }) else {
                    return false;
                };
                let step = match data {
                    Some(ActionData::ScrollUnit(ScrollUnit::Item)) => line,
                    _ => container.bounds.size.along(axis) * SCROLL_FACTOR,
                };
                let to = container
                    .scroller
                    .position()
                    .apply_along(axis, |position| position + step * sign);
                container.scroller.set_position(clamped(container, to));
                true
            }
            _ => false,
        };
        if moved {
            self.refresh();
        }
        moved
    }

    /// `Click`'s first step when no listener takes it: the press GPUI sends lands at the node's centre, which in a
    /// node scrolled out of its containers' views hits nothing (or whatever covers that point). So it first shows
    /// the node, as Flutter's engines ask the framework to (`SemanticsAction.showOnScreen`) when a screen reader
    /// reaches a node off screen, and, when that moved anything, draws now so its bounds and hitbox are where the
    /// press lands. The draw follows a refresh, as `handle_a11y_scroll`'s does: a cached view would otherwise reuse
    /// its hitboxes at the old offset, and the refresh also asks on-demand platforms for the frame that shows the
    /// move. Drawing here is safe: actions arrive in a task on the window's thread, never inside a frame or an
    /// adapter's borrow (window.rs, `action_receiver`).
    pub(crate) fn reveal_a11y_click_target(&mut self, node: NodeId, cx: &mut crate::App) {
        if self.scroll_node_into_view(node, None) {
            self.refresh();
            self.draw(cx).clear(cx);
        }
    }

    /// Scrolls every scroll container around `node` (innermost first) so that it shows; returns whether one moved.
    fn scroll_node_into_view(&mut self, node: NodeId, hint: Option<ScrollHint>) -> bool {
        let Some(mut target) = self.a11y.node_bounds.get(&node).copied() else {
            return false;
        };
        let (_, reveals) = HINTS
            .into_iter()
            .find(|(row, _)| *row == hint)
            .unwrap_or(HINTS[0]);
        let mut ancestor = self.a11y.nodes.parents.get(&node).copied();
        let mut moved = false;
        while let Some(id) = ancestor.filter(|id| *id != ROOT_NODE_ID) {
            if let Some(container) = self.a11y.scroll_containers.get(&id) {
                let current = container.scroller.position();
                let span = |bounds: Bounds<Pixels>, axis: Axis| {
                    let start = bounds.origin.along(axis);
                    (start.0, (start + bounds.size.along(axis)).0)
                };
                let mut to = current;
                for ((axis, ..), how) in AXES.iter().zip(reveals) {
                    if container.axes.along(*axis) {
                        let at = reveal(
                            how,
                            current.along(*axis).0,
                            span(target, *axis),
                            span(container.bounds, *axis),
                        );
                        to = to.apply_along(*axis, |_| px(at));
                    }
                }
                let to = clamped(container, to);
                container.scroller.set_position(to);
                // The node moves with its container's content.
                target.origin -= to - current;
                moved |= to != current;
            }
            ancestor = self.a11y.nodes.parents.get(&id).copied();
        }
        moved
    }
}

fn clamp_axis(value: Pixels, max: Pixels) -> Pixels {
    let max = if max.0.is_finite() { max.max(px(0.)) } else { px(0.) };
    match value.0.is_finite() {
        true => value.clamp(px(0.), max),
        false => px(0.),
    }
}

fn clamped(container: &ScrollContainer, to: Point<Pixels>) -> Point<Pixels> {
    point(
        clamp_axis(to.x, container.max.x),
        clamp_axis(to.y, container.max.y),
    )
}

/// A scroll container's actions and its handling, through a window (offsets, actions, reveal).
#[cfg(test)]
mod tests;

#[cfg(test)]
mod clamp_tests {
    use super::{Reveal, clamp_axis, clamp_offset, px, reveal};

    /// `RevealedOffset.clampOffset`'s branches (Flutter tests it only through whole viewports):
    /// (row, leading, trailing, current, expected).
    #[test]
    fn clamp_offset_rows() {
        let rows = [
            ("shown between both edges: no move", 300., 100., 200., None),
            (
                "above the viewport: leading edge",
                300.,
                100.,
                400.,
                Some(300.),
            ),
            (
                "below the viewport: trailing edge",
                300.,
                100.,
                50.,
                Some(100.),
            ),
            (
                "inverted (taller than the viewport), below",
                100.,
                300.,
                50.,
                Some(100.),
            ),
            ("inverted, above", 100., 300., 400., Some(300.)),
        ];
        for (name, leading, trailing, current, expected) in rows {
            assert_eq!(clamp_offset(leading, trailing, current), expected, "{name}");
        }
    }

    /// (row, reveal, current, target, viewport, expected position): one axis.
    #[test]
    fn reveal_rows() {
        let rows = [
            (
                "nearest: shown stays",
                Reveal::Nearest,
                0.,
                (10., 20.),
                (0., 100.),
                0.,
            ),
            (
                "nearest: below scrolls to its trailing edge",
                Reveal::Nearest,
                0.,
                (150., 170.),
                (0., 100.),
                70.,
            ),
            (
                "nearest: above scrolls to its leading edge",
                Reveal::Nearest,
                100.,
                (-50., -30.),
                (0., 100.),
                50.,
            ),
            (
                "leading: to the top even when shown",
                Reveal::Leading,
                0.,
                (10., 20.),
                (0., 100.),
                10.,
            ),
            (
                "trailing: to the bottom",
                Reveal::Trailing,
                0.,
                (150., 170.),
                (0., 100.),
                70.,
            ),
        ];
        for (name, how, current, target, viewport, expected) in rows {
            assert_eq!(reveal(how, current, target, viewport), expected, "{name}");
        }
    }

    /// (row, value, max, expected): negative max and non-finite inputs never panic or propagate NaN.
    #[test]
    fn clamp_axis_rows() {
        let rows = [
            ("in range", 40., 100., 40.),
            ("below zero", -10., 100., 0.),
            ("above max", 150., 100., 100.),
            ("negative max clamps to zero", 10., -5., 0.),
            ("NaN value becomes zero", f32::NAN, 100., 0.),
            ("infinite value becomes zero", f32::INFINITY, 100., 0.),
            ("NaN max clamps to zero", 10., f32::NAN, 0.),
        ];
        for (name, value, max, expected) in rows {
            assert_eq!(clamp_axis(px(value), px(max)), px(expected), "{name}");
        }
    }
}
