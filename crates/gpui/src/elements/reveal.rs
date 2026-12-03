//! Nested scroll views. A scroll container reveals a descendant that asked for it with
//! [`Window::request_autoscroll`] (a focused text field, its caret): Flutter's `RenderObject.showOnScreen` /
//! `Scrollable.ensureVisible`. The nearest scroll container scrolls the least that shows the asked bounds (from the
//! next frame), then passes them on, moved, so the containers around it reveal them too. Upstream only `List`
//! honoured the request. And a scroll event chains (Android's nested scrolling, a browser's scroll chaining): the
//! innermost view it moves along the scroll's main axis takes it (stopped there after the view's own scroll
//! listeners heard it); one at its edge leaves it to the views around it, where upstream moved every view under the
//! pointer at once.

use std::{cell::Cell, rc::Rc};

use crate::{
    Bounds, DispatchPhase, Hitbox, Pixels, Point, ScrollEvent, Size, Style, Window, px, size,
};

/// How far a container's content may scroll: as `Interactivity::clamp_scroll_position` measures it.
pub(crate) fn scroll_max(
    content_size: Size<Pixels>,
    bounds: Bounds<Pixels>,
    style: &Style,
    window: &Window,
) -> Point<Pixels> {
    let padding = style
        .padding
        .to_pixels(bounds.size.into(), window.rem_size())
        .map(|edge| window.pixel_snap(*edge));
    let padded = content_size + size(padding.left + padding.right, padding.top + padding.bottom);
    Point::from(padded - bounds.size).max(&Point::default())
}

/// Whether the scroll event in flight was taken by a scroll view: its scroll listener sets it, and the listener
/// [`paint_scroll_chain`] registered stops the event when it is set.
pub(crate) type ScrollTaken = Rc<Cell<bool>>;

/// Registers a scroll view's chaining listener, before its own scroll listeners (`on_scroll`) and its scroll
/// listener: bubble runs an element's listeners in reverse, so the view moves first, its own listeners hear the
/// event (a sheet hands a body drag to itself), and only then does the event stop if the view took it.
pub(crate) fn paint_scroll_chain(hitbox: &Hitbox, window: &mut Window) -> ScrollTaken {
    let taken = ScrollTaken::default();
    let hitbox = hitbox.clone();
    let flag = taken.clone();
    window.on_mouse_event(move |_: &ScrollEvent, phase, window, cx| {
        // The scroll listener answered for this event under the same check.
        if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) && flag.take() {
            cx.stop_propagation();
        }
    });
    taken
}

/// Whether a scroll moved a view from `old` to `new` within its range (offsets are zero or negative down to
/// `-max`) along the scroll's main axis (the larger of `delta`'s, vertical on a tie): what it takes from a chain of
/// nested views. A strip moved sideways by a mostly vertical scroll (a wheel mapped across, a finger's drift) leaves
/// it to the page around it, as browsers and Android do.
pub(crate) fn moved_within(
    delta: Point<Pixels>,
    old: Point<Pixels>,
    new: Point<Pixels>,
    max: Point<Pixels>,
) -> bool {
    let clamp = |offset: Point<Pixels>| offset.clamp(&-max, &Point::default());
    let (old, new) = (clamp(old), clamp(new));
    if delta.x.abs() > delta.y.abs() {
        old.x != new.x
    } else {
        old.y != new.y
    }
}

/// The scroll offset (content moved by it, so it is zero or negative) that shows `target` in `bounds`, moving as
/// little as it can from `offset`; the leading edge wins when `target` is larger than `bounds`.
pub(crate) fn reveal_offset(
    bounds: Bounds<Pixels>,
    target: Bounds<Pixels>,
    offset: Point<Pixels>,
    max: Point<Pixels>,
) -> Point<Pixels> {
    // (target start, target end, view start, view end) → how far the content moves on that axis.
    let axis = |start: Pixels, end: Pixels, view_start: Pixels, view_end: Pixels| {
        if start < view_start || end - start > view_end - view_start {
            view_start - start
        } else if end > view_end {
            view_end - end
        } else {
            px(0.)
        }
    };
    let moved = Point::new(
        offset.x + axis(target.left(), target.right(), bounds.left(), bounds.right()),
        offset.y + axis(target.top(), target.bottom(), bounds.top(), bounds.bottom()),
    );
    moved.clamp(&-max, &Point::default())
}

/// Takes what a scroll container's children asked to reveal while they prepainted, and returns the offset that
/// shows it, `offset` when nothing asked or it already shows. A changed offset applies on the next frame (the
/// children are prepainted once per frame), which this asks for; the bounds go on, moved by the scroll, to the
/// containers around this one.
pub(crate) fn take_reveal(
    bounds: Bounds<Pixels>,
    offset: Point<Pixels>,
    max: Point<Pixels>,
    window: &mut Window,
) -> Point<Pixels> {
    let Some(target) = window.take_autoscroll() else {
        return offset;
    };
    let moved = reveal_offset(bounds, target, offset, max);
    if moved != offset {
        window.request_animation_frame();
    }
    window.request_autoscroll(Bounds::new(target.origin + (moved - offset), target.size));
    moved
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::{moved_within, reveal_offset};
    use crate::{
        Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, StatefulInteractiveElement as _,
        Styled as _, TestAppContext, TouchPhase, Window, div, point, px, size,
    };

    /// (row, delta x, delta y, old offset, new offset) → taken, in a view that scrolls 100 px both ways.
    #[test]
    fn moved_within_rows() {
        let rows = [
            ("moved down: taken", 0., -10., (0., 0.), (0., -10.), true),
            ("at the end: left to the views around", 0., -10., (0., -100.), (0., -100.), false),
            ("only overscrolled: left", 0., 10., (0., 0.), (0., 8.), false),
            ("moved sideways by a sideways scroll: taken", -10., 0., (0., 0.), (-10., 0.), true),
            ("moved sideways by a vertical scroll: left", 0., -10., (0., 0.), (-10., 0.), false),
            ("a finger's sideways drift: left", -2., -40., (0., 0.), (-2., 0.), false),
            ("a tie is vertical", -10., -10., (0., 0.), (0., -10.), true),
        ];
        let max = point(px(100.), px(100.));
        for (row, dx, dy, (ox, oy), (nx, ny), expected) in rows {
            let taken = moved_within(
                point(px(dx), px(dy)),
                point(px(ox), px(oy)),
                point(px(nx), px(ny)),
                max,
            );
            assert_eq!(taken, expected, "{row}");
        }
    }

    /// A 200 × 300 page scrolling down, holding a 40 px tall strip that scrolls sideways (a single-line field, a tab
    /// strip) and below it a 100 px tall list that scrolls down and counts the scroll events its own `on_scroll` hears.
    struct Page {
        page: ScrollHandle,
        strip: ScrollHandle,
        list: ScrollHandle,
        heard: Rc<Cell<usize>>,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let heard = self.heard.clone();
            div()
                .id("page")
                .flex()
                .flex_col()
                .w(px(200.))
                .h(px(300.))
                .overflow_y_scroll()
                .track_scroll(&self.page)
                .child(
                    div()
                        .id("strip")
                        .flex()
                        .flex_none()
                        .w(px(200.))
                        .h(px(40.))
                        .overflow_x_scroll()
                        .track_scroll(&self.strip)
                        .child(div().flex_none().w(px(2000.)).h_full()),
                )
                .child(
                    div()
                        .id("list")
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w(px(200.))
                        .h(px(100.))
                        .overflow_y_scroll()
                        .track_scroll(&self.list)
                        .on_scroll(move |_, _, _| heard.set(heard.get() + 1))
                        .child(div().flex_none().w_full().h(px(1000.))),
                )
                .child(div().flex_none().w_full().h(px(3000.)))
        }
    }

    const STRIP: (f32, f32) = (100., 20.);
    const LIST: (f32, f32) = (100., 90.);

    /// (row, where, events as (source, phase, dx, dy), then page y, strip x, list y, events the list's own
    /// `on_scroll` heard). To cover a case, add a row.
    type ChainRow = (
        &'static str,
        (f32, f32),
        &'static [(ScrollSource, TouchPhase, f32, f32)],
        (f32, f32, f32, usize),
    );
    const CHAIN_ROWS: [ChainRow; 4] = [
        (
            "wheel over the list: it takes the scroll, and its own on_scroll hears it",
            LIST,
            &[(ScrollSource::Pointer, TouchPhase::Moved, 0., -100.)],
            (0., 0., -100., 1),
        ),
        (
            "vertical wheel over a sideways strip: the page scrolls too",
            STRIP,
            &[(ScrollSource::Pointer, TouchPhase::Moved, 0., -100.)],
            (-100., -100., 0., 0),
        ),
        (
            "sideways wheel over the strip: the strip takes it",
            STRIP,
            &[(ScrollSource::Pointer, TouchPhase::Moved, -100., 0.)],
            (0., -100., 0., 0),
        ),
        (
            "near-vertical finger drag over the strip: the page scrolls",
            STRIP,
            &[
                (ScrollSource::Touch, TouchPhase::Started, 0., 0.),
                (ScrollSource::Touch, TouchPhase::Moved, -2., -40.),
            ],
            (-40., -2., 0., 0),
        ),
    ];

    #[crate::test]
    fn scroll_chains_on_its_main_axis(cx: &mut TestAppContext) {
        for (row, (x, y), events, (page_y, strip_x, list_y, heard)) in CHAIN_ROWS {
            let page = ScrollHandle::new();
            let strip = ScrollHandle::new();
            let list = ScrollHandle::new();
            let count = Rc::new(Cell::new(0));
            let (_, cx) = cx.add_window_view({
                let (page, strip, list, heard) =
                    (page.clone(), strip.clone(), list.clone(), count.clone());
                move |_, _| Page {
                    page,
                    strip,
                    list,
                    heard,
                }
            });
            cx.run_until_parked();
            for &(source, touch_phase, dx, dy) in events {
                cx.simulate_event(ScrollEvent {
                    position: point(px(x), px(y)),
                    delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
                    touch_phase,
                    source,
                    ..Default::default()
                });
            }
            let got = (
                page.offset().y,
                strip.offset().x,
                list.offset().y,
                count.get(),
            );
            assert_eq!(
                got,
                (px(page_y), px(strip_x), px(list_y), heard),
                "{row}"
            );
        }
    }

    /// (row, target top, target height, offset y, max y) → offset y, in a 100 px tall view at y 0.
    #[test]
    fn reveal_offset_rows() {
        let rows = [
            ("already shown: no move", 10., 20., 0., 500., 0.),
            ("below: its bottom meets the view's", 150., 20., 0., 500., -70.),
            ("above: its top meets the view's", -40., 20., -100., 500., -60.),
            ("taller than the view: its top", 150., 300., 0., 500., -150.),
            ("past the end: clamped to the max", 650., 20., 0., 500., -500.),
            ("before the start: clamped to zero", -40., 20., 0., 500., 0.),
        ];
        let view = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        for (row, top, height, offset, max, expected) in rows {
            let target = Bounds::new(point(px(10.), px(top)), size(px(10.), px(height)));
            let moved = reveal_offset(
                view,
                target,
                point(px(0.), px(offset)),
                point(px(0.), px(max)),
            );
            assert_eq!(moved, point(px(0.), px(expected)), "{row}");
        }
    }
}
