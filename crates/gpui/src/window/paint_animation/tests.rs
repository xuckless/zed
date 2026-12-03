use std::{cell::Cell, rc::Rc, time::Duration};

use super::*;
use crate::{
    AnyView, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement, Render,
    ScaledPixels, Styled, TestAppContext, canvas, div, fill, point, px, rgb, size,
};

/// A 10 px square that moves right 1 px every 10 ms, painted as an animation; a 50 % opacity and
/// a clip at 30 px around it. `still` paints it once at x = 0 instead.
struct Mover {
    renders: Rc<Cell<usize>>,
    still: bool,
}

impl Render for Mover {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let still = self.still;
        div().size(px(30.)).overflow_hidden().opacity(0.5).child(
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    let square = |x: f32| {
                        fill(
                            Bounds::new(point(px(x), px(0.)), size(px(10.), px(10.))),
                            rgb(0xff0000),
                        )
                    };
                    match still {
                        true => window.paint_quad(square(0.)),
                        false => {
                            let start = cx.background_executor().now();
                            window.paint_animation(
                                move |now, window, _| {
                                    let x = (now - start).as_millis() as f32 / 10.;
                                    window.paint_quad(square(x));
                                },
                                cx,
                            );
                        }
                    }
                },
            )
            .size_full(),
        )
    }
}

/// The painted quads' left edges and alphas, in draw order; device pixels (the test window's scale factor is 2).
fn quads(window: &Window) -> Vec<(f32, f32)> {
    let mut quads: Vec<_> = window.rendered_frame.scene.quads.iter().collect();
    quads.sort_by_key(|quad| quad.order);
    quads
        .iter()
        .map(|quad| (quad.bounds.origin.x.0, quad.background.solid.a))
        .collect()
}

/// Presents move the square without rendering the view; its opacity and clip stay, and once clipped
/// away it is still one animation (it paints nothing, but stays in its place). A still square
/// asks for no presents.
#[crate::test]
fn an_animation_paints_again_at_each_present_without_rendering(cx: &mut TestAppContext) {
    // (still, the clock advanced before each present, the square's x then in device pixels; `None`: clipped away)
    let rows: &[(&str, bool, &[(u64, Option<f32>)])] = &[
        (
            "moving",
            false,
            &[
                (0, Some(0.)),
                (50, Some(10.)),
                (100, Some(30.)),
                (300, None),
                (10, None),
                (10, None),
            ],
        ),
        ("still", true, &[(0, Some(0.)), (100, Some(0.))]),
    ];
    for &(name, still, presents) in rows {
        let renders = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, _| Mover { renders, still }
        });
        cx.run_until_parked();
        let rendered = renders.get();
        cx.update(|window, _| {
            let interval = window.rendered_frame.scene.animation_frame_interval();
            assert_eq!(
                interval,
                (!still).then_some(Duration::ZERO),
                "{name}: presents asked for"
            );
        });
        for &(advance, x) in presents {
            cx.executor().advance_clock(Duration::from_millis(advance));
            cx.update(|window, cx| {
                let painted = window.simulate_present(cx);
                assert_eq!(painted, usize::from(!still), "{name}: animations painted");
                let expected: Vec<(f32, f32)> = x.map(|x| (x, 0.5)).into_iter().collect();
                assert_eq!(quads(window), expected, "{name} after {advance} ms");
                for quad in &window.rendered_frame.scene.quads {
                    assert_eq!(
                        quad.content_mask.bounds.size.width,
                        ScaledPixels(60.),
                        "{name}: clip"
                    );
                }
            });
        }
        assert_eq!(renders.get(), rendered, "{name}: presents rendered no view");
    }
}

/// A square painted after the animation stays above it however often it paints again.
#[crate::test]
fn an_animation_keeps_its_place_in_the_draw_order(cx: &mut TestAppContext) {
    struct Covered {
        mover: Entity<Mover>,
    }
    impl Render for Covered {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(self.mover.clone()).child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(30.))
                    .bg(rgb(0x0000ff)),
            )
        }
    }
    let (_, cx) = cx.add_window_view(|_, cx| Covered {
        mover: cx.new(|_| Mover {
            renders: Rc::default(),
            still: false,
        }),
    });
    cx.run_until_parked();
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.update(|window, cx| {
            window.simulate_present(cx);
            let alphas: Vec<f32> = quads(window).iter().map(|(_, alpha)| *alpha).collect();
            assert_eq!(alphas, [0.5, 1.], "the animated square below the cover");
        });
    }
}

/// A cached view reused by a parent's draw keeps its animation in the scene.
#[crate::test]
fn a_reused_cached_view_keeps_its_animation(cx: &mut TestAppContext) {
    struct Parent {
        mover: Entity<Mover>,
    }
    impl Render for Parent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(div().size(px(10.)).bg(rgb(0x0000ff))).child(
                AnyView::from(self.mover.clone())
                    .cached(crate::StyleRefinement::default().size(px(30.))),
            )
        }
    }
    let renders = Rc::new(Cell::new(0));
    let mover = cx.new(|_| Mover {
        renders: renders.clone(),
        still: false,
    });
    let window = cx.add_window(|_, _| Parent { mover });
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| cx.notify())
        .expect("notify the parent");
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(window.rendered_frame.scene.paint_animations.len(), 1);
        assert_eq!(window.simulate_present(cx), 1);
    })
    .expect("draw the window");
    assert_eq!(renders.get(), 1, "the cached view was reused, not rendered");
}
