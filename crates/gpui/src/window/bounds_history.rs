//! Layout bounds history: an element that opts in records its window-space bounds while it
//! prepaints, and any element can read where that id was on the frame before. Layout transitions
//! need both rects: Reanimated's layout animations compare a view's previous and current layout,
//! and Flutter's `Hero` reads the from and to heroes' global rects (`heroes.dart`,
//! `_boundingBoxFor`). Elements that never call [`Window::record_bounds`] cost nothing: the
//! records are one `Vec` per frame, cleared without freeing and never grown when unused.
//!
//! Parallax patch 0096. Upstream could take it as is: nothing here is platform specific.

use std::{cell::OnceCell, ops::Range};

use gpui_util::collections::FxHashMap;

use crate::{Bounds, ElementId, Pixels, Window};

impl Window {
    /// Records the window-space `bounds` an element with this `id` was laid out at in this frame,
    /// and returns the bounds recorded under the same id in the frame before, if any.
    ///
    /// Ids are window-wide keys chosen by the app (a hero tag, a list item key), not paths in the
    /// element tree, so an element can be found again after it moves to a new parent. When one id
    /// is recorded more than once in a frame, the last record wins. Records made inside a cached
    /// view carry over when the view's prepaint is reused. Bounds are layout bounds, before any
    /// paint transform.
    ///
    /// This method should only be called during the prepaint phase of element drawing.
    pub fn record_bounds(
        &mut self,
        id: impl Into<ElementId>,
        bounds: Bounds<Pixels>,
    ) -> Option<Bounds<Pixels>> {
        self.invalidator.debug_assert_prepaint();
        let id = id.into();
        let previous = self.previous_bounds(&id);
        self.next_frame.bounds_records.push(id, bounds);
        previous
    }

    /// The bounds recorded under `id` in the last frame drawn. While a frame is being drawn this
    /// is the frame before it; `None` if the id wasn't recorded then (it is entering).
    pub fn previous_bounds(&self, id: &ElementId) -> Option<Bounds<Pixels>> {
        self.rendered_frame.bounds_records.last(id)
    }

    /// The bounds recorded under `id` so far in the frame being drawn. Deferred draws prepaint
    /// after the whole tree, so a flying element drawn with [`Window::defer_draw`] sees every
    /// record of the frame, wherever its destination sits in the tree.
    pub fn recorded_bounds(&self, id: &ElementId) -> Option<Bounds<Pixels>> {
        self.next_frame.bounds_records.last(id)
    }

    pub(super) fn reuse_bounds_records(&mut self, range: Range<usize>) {
        let reused = &self.rendered_frame.bounds_records.records[range];
        self.next_frame.bounds_records.extend(reused);
    }
}

/// One frame's records, in order, and an index of each id's last record built on the first
/// lookup after a change. A drawn frame never changes, so every `record_bounds` of the next frame
/// looks its id up in one index rather than scanning the records.
#[derive(Default)]
pub(crate) struct BoundsRecords {
    records: Vec<(ElementId, Bounds<Pixels>)>,
    index: OnceCell<FxHashMap<ElementId, Bounds<Pixels>>>,
}

impl BoundsRecords {
    fn push(&mut self, id: ElementId, bounds: Bounds<Pixels>) {
        self.records.push((id, bounds));
        self.index.take();
    }

    fn extend(&mut self, records: &[(ElementId, Bounds<Pixels>)]) {
        self.records.extend_from_slice(records);
        self.index.take();
    }

    pub(crate) fn len(&self) -> usize {
        self.records.len()
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.records.truncate(len);
        self.index.take();
    }

    pub(crate) fn clear(&mut self) {
        self.records.clear();
        self.index.take();
    }

    /// The last record under `id`.
    fn last(&self, id: &ElementId) -> Option<Bounds<Pixels>> {
        self.index
            .get_or_init(|| self.records.iter().cloned().collect())
            .get(id)
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    use crate::{
        AnyElement, App, AppContext as _, Bounds, Context, Element, ElementId, Entity,
        GlobalElementId, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Render,
        Style, Styled, TestAppContext, Window, canvas, deferred, div, point, px, rgb, size,
    };

    /// What a probe saw while it prepainted: the id it recorded, the previous bounds
    /// `record_bounds` returned, and what `recorded_bounds` gave right after.
    type Seen = Rc<RefCell<Vec<(Option<Bounds<Pixels>>, Option<Bounds<Pixels>>)>>>;

    /// A 10 px square at `left`, recording its bounds under `id` when `track` is set.
    fn probe(id: &'static str, left: f32, track: bool, seen: Seen) -> AnyElement {
        div()
            .pl(px(left))
            .child(
                canvas(
                    move |bounds, window, _| {
                        if track {
                            let previous = window.record_bounds(id, bounds);
                            let current = window.recorded_bounds(&ElementId::from(id));
                            seen.borrow_mut().push((previous, current));
                        }
                    },
                    |_, _, _, _| {},
                )
                .size(px(10.)),
            )
            .into_any_element()
    }

    fn square(left: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(left), px(0.)), size(px(10.), px(10.)))
    }

    /// One frame of a row: where the probe is (`None`: not rendered) and whether it records.
    #[derive(Clone, Copy)]
    struct Frame {
        left: Option<f32>,
        track: bool,
    }

    struct Root {
        frame: Rc<Cell<Frame>>,
        seen: Seen,
    }

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut root = div().size_full();
            let frame = self.frame.get();
            if let Some(left) = frame.left {
                root = root.child(probe("probe", left, frame.track, self.seen.clone()));
            }
            root
        }
    }

    const fn at(left: f32) -> Frame {
        Frame {
            left: Some(left),
            track: true,
        }
    }
    const GONE: Frame = Frame {
        left: None,
        track: true,
    };
    const UNTRACKED: Frame = Frame {
        left: Some(0.),
        track: false,
    };

    /// Draws each frame and returns, per frame, what the probe saw (if it recorded) and
    /// `previous_bounds` read after the frame.
    fn run(
        frames: &[Frame],
        cx: &mut TestAppContext,
    ) -> Vec<(
        Option<(Option<Bounds<Pixels>>, Option<Bounds<Pixels>>)>,
        Option<Bounds<Pixels>>,
    )> {
        let seen: Seen = Rc::default();
        // Opening the window draws a frame, without the probe.
        let current = Rc::new(Cell::new(GONE));
        let window = cx.add_window(|_, _| Root {
            frame: current.clone(),
            seen: seen.clone(),
        });
        frames
            .iter()
            .map(|frame| {
                current.set(*frame);
                cx.update_window(window.into(), |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    (
                        seen.borrow_mut().pop(),
                        window.previous_bounds(&ElementId::from("probe")),
                    )
                })
                .expect("draw window")
            })
            .collect()
    }

    #[crate::test]
    fn records_previous_and_current_bounds(cx: &mut TestAppContext) {
        // (name, frames, per frame: (previous returned by record_bounds, recorded_bounds) when
        // the probe recorded, and previous_bounds after the frame, which is that frame's record)
        type Expected = (Option<(Option<f32>, Option<f32>)>, Option<f32>);
        let rows: &[(&str, &[Frame], &[Expected])] = &[
            (
                "entering: no previous bounds on the first frame",
                &[at(0.)],
                &[(Some((None, Some(0.))), Some(0.))],
            ),
            (
                "moving: the previous frame's bounds, then the new ones",
                &[at(0.), at(40.), at(40.)],
                &[
                    (Some((None, Some(0.))), Some(0.)),
                    (Some((Some(0.), Some(40.))), Some(40.)),
                    (Some((Some(40.), Some(40.))), Some(40.)),
                ],
            ),
            (
                "leaving: a frame without the element forgets it",
                &[at(0.), GONE, at(20.)],
                &[
                    (Some((None, Some(0.))), Some(0.)),
                    (None, None),
                    (Some((None, Some(20.))), Some(20.)),
                ],
            ),
            (
                "opted out: an element that never records leaves no history",
                &[UNTRACKED, UNTRACKED],
                &[(None, None), (None, None)],
            ),
        ];
        for (name, frames, expected) in rows {
            let expected = expected
                .iter()
                .map(|(seen, after)| {
                    (
                        seen.map(|(previous, current)| (previous.map(square), current.map(square))),
                        after.map(square),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(run(frames, cx), expected, "{name}");
        }
    }

    #[crate::test]
    fn opted_out_frames_allocate_nothing(cx: &mut TestAppContext) {
        run(&[UNTRACKED, UNTRACKED, UNTRACKED], cx);
        let window = cx.update(|cx| cx.windows()[0]);
        cx.update_window(window, |_, window, _| {
            assert_eq!(window.rendered_frame.bounds_records.records.capacity(), 0);
            assert_eq!(window.next_frame.bounds_records.records.capacity(), 0);
        })
        .expect("window");
    }

    /// An id recorded twice in a frame reads as its last record, in that frame and the next.
    #[crate::test]
    fn the_last_record_of_an_id_wins(cx: &mut TestAppContext) {
        struct Twice;
        impl Render for Twice {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                canvas(
                    |_, window, _| {
                        window.record_bounds("twice", square(0.));
                        window.record_bounds("other", square(10.));
                        window.record_bounds("twice", square(40.));
                        assert_eq!(
                            window.recorded_bounds(&ElementId::from("twice")),
                            Some(square(40.))
                        );
                    },
                    |_, _, _, _| {},
                )
                .size_full()
            }
        }
        let window = cx.add_window(|_, _| Twice);
        cx.update_window(window.into(), |_, window, _| {
            assert_eq!(
                window.previous_bounds(&ElementId::from("twice")),
                Some(square(40.))
            );
            assert_eq!(
                window.previous_bounds(&ElementId::from("other")),
                Some(square(10.))
            );
        })
        .expect("read window");
    }

    /// A cached view whose prepaint is reused still has its records in the next frame.
    #[crate::test]
    fn cached_view_keeps_its_records(cx: &mut TestAppContext) {
        struct Child {
            renders: usize,
        }
        impl Render for Child {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                canvas(
                    |bounds, window, _| {
                        window.record_bounds("cached", bounds);
                    },
                    |_, _, _, _| {},
                )
                .size_full()
            }
        }
        struct Parent {
            child: Entity<Child>,
        }
        impl Render for Parent {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    self.child
                        .clone()
                        .cached(crate::StyleRefinement::default().size(px(30.))),
                )
            }
        }
        let child = cx.new(|_| Child { renders: 0 });
        let window = cx.add_window(|_, _| Parent {
            child: child.clone(),
        });
        let expected = Some(Bounds::new(point(px(0.), px(0.)), size(px(30.), px(30.))));
        for frame in 0..3 {
            window
                .update(cx, |_, _, cx| cx.notify())
                .expect("update parent");
            cx.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                assert_eq!(
                    window.previous_bounds(&ElementId::from("cached")),
                    expected,
                    "frame {frame}"
                );
            })
            .expect("draw window");
        }
        assert_eq!(
            cx.read(|cx| child.read(cx).renders),
            1,
            "the child's prepaint was reused"
        );
    }

    /// The layer a shared-element (hero) flight paints in, built from upstream pieces only:
    /// `deferred` prepaints it after the whole tree, so it reads the destination's bounds
    /// recorded this frame wherever that sits, lays its shuttle out as a root at those bounds
    /// and paints above everything else, as Flutter's hero flies in the `Overlay`.
    struct FlightLayer;

    impl Element for FlightLayer {
        type RequestLayoutState = ();
        type PrepaintState = Option<AnyElement>;

        fn id(&self) -> Option<ElementId> {
            None
        }

        fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, ()) {
            (window.request_layout(Style::default(), None, cx), ())
        }

        fn prepaint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            window: &mut Window,
            cx: &mut App,
        ) -> Option<AnyElement> {
            let rect = window.recorded_bounds(&ElementId::from("hero"))?;
            let mut shuttle = div()
                .w(rect.size.width)
                .h(rect.size.height)
                .bg(rgb(0x0000ff))
                .into_any_element();
            shuttle.prepaint_as_root(rect.origin, rect.size.into(), window, cx);
            Some(shuttle)
        }

        fn paint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            shuttle: &mut Option<AnyElement>,
            window: &mut Window,
            cx: &mut App,
        ) {
            if let Some(shuttle) = shuttle {
                shuttle.paint(window, cx);
            }
        }
    }

    #[crate::test]
    fn a_deferred_flight_paints_above_at_recorded_bounds(cx: &mut TestAppContext) {
        struct Page;
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                // The flight comes first in the tree, the destination hero after it, and a
                // square painted after both covers the destination.
                div()
                    .size_full()
                    .child(deferred(FlightLayer).with_priority(1))
                    .child(
                        div().pl(px(50.)).child(
                            canvas(
                                |bounds, window, _| {
                                    window.record_bounds("hero", bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .size(px(20.)),
                        ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(40.))
                            .size(px(40.))
                            .bg(rgb(0xff0000)),
                    )
            }
        }
        let window = cx.add_window(|_, _| Page);
        cx.update_window(window.into(), |_, window, _| {
            let quads = &window.rendered_frame.scene.quads;
            let top = quads.last().expect("quads");
            assert_eq!(
                top.background.solid,
                rgb(0x0000ff).into(),
                "the flight paints last"
            );
            // Device pixels, at the test window's scale factor 2.
            assert_eq!(
                top.bounds,
                Bounds::new(point(px(50.), px(0.)), size(px(20.), px(20.))).scale(2.),
            );
        })
        .expect("read window");
    }
}
