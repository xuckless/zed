use crate::{
    AppContext as _, Context, Div, Entity, StyleRefinement, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestAppContext, VisualTestContext, Window, div, list, px, uniform_list,
};
use accesskit::{
    Action, ActionData, ActionRequest, Node, NodeId, Point, Role, ScrollHint, ScrollUnit, TreeId,
};
use std::{cell::RefCell, rc::Rc};

/// Ten 50 px rows in a 100 px tall container: 400 px of scrolling.
const ROWS: usize = 10;
const ROW: f32 = 50.;
const VIEWPORT: f32 = 100.;
const MAX: f32 = ROW * ROWS as f32 - VIEWPORT;

/// Which scroll container the view shows.
#[derive(Copy, Clone, Debug)]
enum Kind {
    Div,
    UniformList,
    List,
}

struct Scroller {
    kind: Kind,
    list: ListState,
}

fn row(ix: usize) -> Stateful<Div> {
    div()
        .id(("row", ix))
        .role(Role::Label)
        .aria_label(format!("row {ix}"))
        .h(px(ROW))
}

impl Render for Scroller {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let container = div().w(px(200.)).h(px(VIEWPORT));
        match self.kind {
            Kind::Div => container.child(
                div()
                    .id("scroller")
                    .role(Role::ScrollView)
                    .size_full()
                    .overflow_y_scroll()
                    .children((0..ROWS).map(row)),
            ),
            Kind::UniformList => container.child(
                uniform_list("scroller", ROWS, |range, _, _| {
                    range.map(row).map(IntoElement::into_any_element).collect()
                })
                .role(Role::ScrollView)
                .size_full(),
            ),
            Kind::List => container.child(
                list(self.list.clone(), |ix, _, _| row(ix).into_any_element())
                    .id("scroller")
                    .role(Role::ScrollView)
                    .size_full(),
            ),
        }
    }
}

struct Frame {
    scroller: (NodeId, Node),
    nodes: Vec<(NodeId, Node)>,
    scale: f64,
}

impl Frame {
    fn row(&self, ix: usize) -> Option<&(NodeId, Node)> {
        let label = format!("row {ix}");
        self.nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label.as_str()))
    }

    /// The scroll position in logical pixels.
    fn position(&self) -> f64 {
        self.scroller.1.scroll_y().unwrap_or(f64::NAN) / self.scale
    }

    fn offers(&self) -> (bool, bool) {
        let node = &self.scroller.1;
        (
            node.supports_action(Action::ScrollUp),
            node.supports_action(Action::ScrollDown),
        )
    }
}

fn frame(cx: &mut VisualTestContext) -> Frame {
    let scale = f64::from(cx.update(|window, _| window.scale_factor()));
    let nodes = cx
        .a11y_tree_updates()
        .pop()
        .map(|update| update.nodes)
        .unwrap_or_default();
    let scroller = nodes
        .iter()
        .find(|(_, node)| node.role() == Role::ScrollView)
        .cloned()
        .expect("the scroll container has a node");
    Frame {
        scroller,
        nodes,
        scale,
    }
}

fn request(action: Action, target: NodeId, data: Option<ActionData>) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: target,
        data,
    }
}

/// What a step targets: the container, or a row by index.
#[derive(Copy, Clone)]
enum Target {
    Container,
    Row(usize),
}

/// (row name, action, target, data, expected position afterwards, expected (ScrollUp, ScrollDown) offered).
type Step = (
    &'static str,
    Action,
    Target,
    Option<ActionData>,
    f32,
    (bool, bool),
);

fn steps(line: f32) -> Vec<Step> {
    let page = VIEWPORT * 0.8;
    vec![
        (
            "a page down moves 0.8 of the viewport",
            Action::ScrollDown,
            Target::Container,
            Some(ActionData::ScrollUnit(ScrollUnit::Page)),
            page,
            (true, true),
        ),
        (
            "an item up moves one line",
            Action::ScrollUp,
            Target::Container,
            Some(ActionData::ScrollUnit(ScrollUnit::Item)),
            page - line,
            (true, true),
        ),
        (
            "a scroll offset past the end is clamped",
            Action::SetScrollOffset,
            Target::Container,
            Some(ActionData::SetScrollOffset(Point::new(0., 1e6))),
            MAX,
            (true, false),
        ),
        (
            "a page up from the end",
            Action::ScrollUp,
            Target::Container,
            None,
            MAX - page,
            (true, true),
        ),
        (
            "into view: a row above goes to the top",
            Action::ScrollIntoView,
            Target::Row(1),
            None,
            ROW,
            (true, true),
        ),
        (
            "into view: a shown row stays",
            Action::ScrollIntoView,
            Target::Row(2),
            None,
            ROW,
            (true, true),
        ),
        (
            "into view: the last row goes to the bottom",
            Action::ScrollIntoView,
            Target::Row(ROWS - 1),
            None,
            MAX,
            (true, false),
        ),
        (
            "into view with a top-edge hint",
            Action::ScrollIntoView,
            Target::Row(5),
            Some(ActionData::ScrollHint(ScrollHint::TopEdge)),
            5. * ROW,
            (true, true),
        ),
        (
            "a page up past the start is clamped",
            Action::SetScrollOffset,
            Target::Container,
            Some(ActionData::SetScrollOffset(Point::new(0., -10.))),
            0.,
            (false, true),
        ),
    ]
}

/// Every scroll container kind reports its scroll range and actions, and the screen reader's scroll actions move it.
#[crate::test]
fn scroll_containers_report_and_take_scroll_actions(cx: &mut TestAppContext) {
    for kind in [Kind::Div, Kind::UniformList, Kind::List] {
        let list = ListState::new(ROWS, ListAlignment::Top, px(1000.));
        let (_, cx) = cx.add_window_view(move |_, _| Scroller { kind, list });
        cx.simulate_a11y_activation();
        let first = frame(cx);
        let scroller = &first.scroller.1;
        assert_eq!(
            (
                scroller.scroll_y_min(),
                scroller.scroll_y_max().map(|max| max / first.scale)
            ),
            (Some(0.), Some(f64::from(MAX))),
            "{kind:?}: range"
        );
        assert_eq!(first.position(), 0., "{kind:?}: starts at the top");
        assert_eq!(
            first.offers(),
            (false, true),
            "{kind:?}: only forward at the top"
        );
        assert!(
            scroller.supports_action(Action::SetScrollOffset),
            "{kind:?}"
        );
        assert!(scroller.clips_children(), "{kind:?}");

        let line = cx.update(|window, _| window.line_height()).0;
        for (name, action, target, data, position, offers) in steps(line) {
            let current = frame(cx);
            let target = match target {
                Target::Container => current.scroller.0,
                Target::Row(ix) => match current.row(ix) {
                    Some((id, _)) => *id,
                    // Virtual lists put only the rows they show in the tree (AccessKit 0.24 has no child
                    // count to stand for the rest), and the steps from here need rows they hide.
                    None => {
                        assert!(
                            matches!(kind, Kind::UniformList | Kind::List),
                            "{kind:?}: {name}: row missing"
                        );
                        break;
                    }
                },
            };
            cx.simulate_a11y_action(request(action, target, data));
            let after = frame(cx);
            assert!(
                (after.position() - f64::from(position)).abs() < 0.01,
                "{kind:?}: {name}: {}",
                after.position()
            );
            assert_eq!(after.offers(), offers, "{kind:?}: {name}");
        }
    }
}

/// Node bounds follow the scroll offset: a row moves up by what the container scrolled.
#[crate::test]
fn node_bounds_follow_scrolling(cx: &mut TestAppContext) {
    let list = ListState::new(ROWS, ListAlignment::Top, px(1000.));
    let (_, cx) = cx.add_window_view(move |_, _| Scroller {
        kind: Kind::Div,
        list,
    });
    cx.simulate_a11y_activation();
    let before = frame(cx);
    let top = |frame: &Frame| {
        frame
            .row(3)
            .and_then(|(_, node)| node.bounds())
            .map(|bounds| bounds.y0 / frame.scale)
    };
    cx.simulate_a11y_action(request(
        Action::SetScrollOffset,
        before.scroller.0,
        Some(ActionData::SetScrollOffset(Point::new(
            0.,
            60. * before.scale,
        ))),
    ));
    let after = frame(cx);
    assert_eq!(top(&after), top(&before).map(|y| y - 60.));
}

/// Rows that record their clicks, in a container of each kind.
struct ClickRows {
    kind: Kind,
    list: ListState,
    clicks: Rc<RefCell<Vec<usize>>>,
}

impl Render for ClickRows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        let row = move |ix: usize| {
            let clicks = clicks.clone();
            row(ix)
                .on_click(move |_, _, _| clicks.borrow_mut().push(ix))
                .into_any_element()
        };
        let container = div().w(px(200.)).h(px(VIEWPORT));
        match self.kind {
            Kind::Div => container.child(
                div()
                    .id("scroller")
                    .role(Role::ScrollView)
                    .size_full()
                    .overflow_y_scroll()
                    .children((0..ROWS).map(&row)),
            ),
            Kind::UniformList => container.child(
                uniform_list("scroller", ROWS, move |range, _, _| {
                    range.map(&row).collect()
                })
                .role(Role::ScrollView)
                .size_full(),
            ),
            Kind::List => container.child(
                list(self.list.clone(), move |ix, _, _| row(ix))
                    .id("scroller")
                    .role(Role::ScrollView)
                    .size_full(),
            ),
        }
    }
}

/// GPUI's `Click` fallback (a mouse click at the node's centre) hits the scrolled row the screen reader chose.
#[crate::test]
fn the_click_fallback_hits_scrolled_rows(cx: &mut TestAppContext) {
    for kind in [Kind::Div, Kind::UniformList, Kind::List] {
        let clicks = Rc::new(RefCell::new(Vec::new()));
        let list = ListState::new(ROWS, ListAlignment::Top, px(1000.));
        let (_, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| ClickRows { kind, list, clicks }
        });
        cx.simulate_a11y_activation();
        let first = frame(cx);
        cx.simulate_a11y_action(request(
            Action::SetScrollOffset,
            first.scroller.0,
            Some(ActionData::SetScrollOffset(Point::new(
                0.,
                3.5 * f64::from(ROW) * first.scale,
            ))),
        ));
        let target = frame(cx).row(4).map(|(id, _)| *id).expect("row 4 shows");
        cx.simulate_a11y_action(request(Action::Click, target, None));
        assert_eq!(*clicks.borrow(), vec![4], "{kind:?}");
    }
}

/// A container whose content fits has nothing to scroll: like Flutter's, it offers no scroll action and does not
/// clip, while still reporting its (empty) range.
#[crate::test]
fn a_container_that_fits_offers_no_scroll_action(cx: &mut TestAppContext) {
    struct Fits;
    impl Render for Fits {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(200.)).h(px(VIEWPORT)).child(
                div()
                    .id("scroller")
                    .role(Role::ScrollView)
                    .size_full()
                    .overflow_y_scroll()
                    .child(row(0)),
            )
        }
    }
    let (_, cx) = cx.add_window_view(|_, _| Fits);
    cx.simulate_a11y_activation();
    let fits = frame(cx);
    let scroller = &fits.scroller.1;
    assert_eq!(
        (
            scroller.scroll_y_max(),
            fits.offers(),
            scroller.supports_action(Action::SetScrollOffset),
            scroller.clips_children(),
        ),
        (Some(0.), (false, false), false, false)
    );
}

/// A button below the fold: after [`ROWS`] rows in a scroll view, which sits after [`ROWS`] more rows of an outer
/// scroll view when `nested`.
struct BelowTheFold {
    nested: bool,
    clicks: Rc<RefCell<usize>>,
}

impl Render for BelowTheFold {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        let button = div()
            .id("button")
            .role(Role::Button)
            .aria_label("below the fold")
            .h(px(ROW))
            .on_click(move |_, _, _| *clicks.borrow_mut() += 1);
        let scroll_view = |id: &'static str| {
            div()
                .id(id)
                .role(Role::ScrollView)
                .w(px(200.))
                .h(px(VIEWPORT))
                .flex_none()
                .overflow_y_scroll()
                .children((0..ROWS).map(row))
        };
        let inner = scroll_view("inner").child(button);
        match self.nested {
            false => div().child(inner),
            true => div().child(scroll_view("outer").child(inner)),
        }
    }
}

/// [`BelowTheFold`] drawn through a cached view, which reuses its last prepaint (hitboxes, node bounds) unless the
/// window refreshes or the view notifies.
struct CachedFold {
    inner: Entity<BelowTheFold>,
}

impl Render for CachedFold {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(self.inner.clone().cached(StyleRefinement::default().size_full()))
    }
}

/// A screen reader's Click on a node scrolled out of view: GPUI first scrolls it into view through every scroll
/// container around it, then presses it, so its handler runs. Before, the press landed at the node's old centre,
/// outside every container's view, and hit nothing. Inside a cached view the reveal must refresh the window, or the
/// draw reuses the hitboxes at the old scroll offset. Rows: (name, nested, cached).
#[crate::test]
fn a_click_reveals_a_button_below_the_fold(cx: &mut TestAppContext) {
    for (name, nested, cached) in [
        ("one scroll view", false, false),
        ("nested scroll views", true, false),
        ("inside a cached view", false, true),
    ] {
        let clicks = Rc::new(RefCell::new(0));
        let fold = BelowTheFold { nested, clicks: clicks.clone() };
        let cx = match cached {
            false => cx.add_window_view(move |_, _| fold).1,
            true => cx.add_window_view(move |_, cx| CachedFold { inner: cx.new(|_| fold) }).1,
        };
        cx.simulate_a11y_activation();
        let button = |cx: &mut VisualTestContext| {
            let frame = frame(cx);
            frame
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button)
                .and_then(|(id, node)| Some((*id, node.bounds()?.y1 / frame.scale)))
                .expect("the button has a node with bounds")
        };
        let (target, bottom) = button(cx);
        assert!(bottom > f64::from(VIEWPORT), "{name}: starts below the fold");
        cx.simulate_a11y_action(request(Action::Click, target, None));
        assert_eq!(*clicks.borrow(), 1, "{name}: its handler ran");
        assert_eq!(
            button(cx).1,
            f64::from(VIEWPORT),
            "{name}: shown at the view's bottom"
        );
    }
}
