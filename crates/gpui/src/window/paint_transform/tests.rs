use std::{cell::Cell, panic, rc::Rc};

use super::*;
use crate::{
    AnyElement, App, AppContext as _, Context, Element, ElementId, Entity, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, PathBuilder,
    Render, StatefulInteractiveElement, Styled, TestAppContext, canvas, div, px, rgb, size,
};

/// A layout-transparent wrapper painting its child through `transform`, as a motion wrapper does.
struct Transformed {
    transform: PaintTransform,
    child: AnyElement,
}

impl Element for Transformed {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_paint_transform(self.transform, |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_paint_transform(self.transform, |window| self.child.paint(window, cx));
    }
}

/// What a row paints over a square: a div with a click handler (so it has a hitbox), or a path.
#[derive(Clone, Copy)]
enum Content {
    Square,
    Path,
}

/// `content` over `square`, wrapped in `transforms` (outermost first), inside a 60 px clip.
fn scene(content: Content, square: Bounds<Pixels>, transforms: &[PaintTransform]) -> AnyElement {
    let mut element = match content {
        Content::Square => div()
            .id("square")
            .on_click(|_, _, _| {})
            .absolute()
            .left(square.origin.x)
            .top(square.origin.y)
            .w(square.size.width)
            .h(square.size.height)
            .bg(rgb(0xff0000))
            .into_any_element(),
        Content::Path => canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let mut path = PathBuilder::fill();
                path.add_polygon(
                    &[
                        square.origin,
                        square.top_right(),
                        square.bottom_right(),
                        square.bottom_left(),
                    ],
                    true,
                );
                window.paint_path(path.build().expect("square path"), rgb(0x00ff00));
            },
        )
        .size_full()
        .into_any_element(),
    };
    for transform in transforms.iter().rev() {
        element = Transformed {
            transform: *transform,
            child: element,
        }
        .into_any_element();
    }
    div()
        .size(px(60.))
        .overflow_hidden()
        .child(element)
        .into_any_element()
}

/// The quads, path bounds and hitbox bounds of one drawn frame.
#[derive(Debug, PartialEq)]
struct Painted {
    quads: Vec<(Bounds<ScaledPixels>, ContentMask<ScaledPixels>)>,
    paths: Vec<Bounds<ScaledPixels>>,
    hitboxes: Vec<Bounds<Pixels>>,
}

struct Root {
    element: Rc<dyn Fn() -> AnyElement>,
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        (self.element)()
    }
}

fn paint(element: impl Fn() -> AnyElement + 'static, cx: &mut TestAppContext) -> Painted {
    let window = cx.add_window(|_, _| Root {
        element: Rc::new(element),
    });
    cx.update_window(window.into(), |_, window, _| {
        let frame = &window.rendered_frame;
        Painted {
            quads: frame
                .scene
                .quads
                .iter()
                .map(|quad| (quad.bounds, quad.content_mask))
                .collect(),
            paths: frame
                .scene
                .paths
                .iter()
                .map(|path| *Primitive::Path(path.clone()).bounds())
                .collect(),
            hitboxes: frame.hitboxes.iter().map(|hitbox| hitbox.bounds).collect(),
        }
    })
    .expect("read window")
}

fn at(x: f32, y: f32) -> Point<Pixels> {
    point(px(x), px(y))
}

fn square_at(x: f32, y: f32, scale: f32) -> Bounds<Pixels> {
    Bounds::new(at(x, y), size(px(40.) * scale, px(40.) * scale))
}

/// The oracle for each row: the transformed subtree paints exactly what the same subtree paints
/// untransformed at the transformed place and size, clip included, while its hitboxes stay where
/// the untransformed subtree has them.
#[crate::test]
fn transformed_paints_as_if_laid_out_there(cx: &mut TestAppContext) {
    let layout = square_at(10., 10., 1.);
    // (name, content, transforms outermost first, where and how big the square paints)
    let rows: &[(&str, Content, &[PaintTransform], Bounds<Pixels>)] = &[
        (
            "identity",
            Content::Square,
            &[PaintTransform::IDENTITY],
            layout,
        ),
        (
            "half size about the window origin",
            Content::Square,
            &[PaintTransform::scale_about(0.5, at(0., 0.))],
            square_at(5., 5., 0.5),
        ),
        (
            "double size about the square's centre keeps the centre",
            Content::Square,
            &[PaintTransform::scale_about(2., at(30., 30.))],
            square_at(-10., -10., 2.),
        ),
        (
            "translation",
            Content::Square,
            &[PaintTransform::translate(at(30., 0.))],
            square_at(40., 10., 1.),
        ),
        (
            "nested transforms compose, inner first",
            Content::Square,
            &[
                PaintTransform::scale_about(2., at(0., 0.)),
                PaintTransform::translate(at(5., 0.)),
            ],
            square_at(30., 20., 2.),
        ),
        (
            "paths are mapped before they are binned",
            Content::Path,
            &[PaintTransform::scale_about(0.5, at(0., 0.))],
            square_at(5., 5., 0.5),
        ),
    ];
    for (name, content, transforms, target) in rows {
        let (content, target, transforms) = (*content, *target, transforms.to_vec());
        let painted = paint(move || scene(content, layout, &transforms), cx);
        let moved = paint(move || scene(content, target, &[]), cx);
        let unmoved = paint(move || scene(content, layout, &[]), cx);
        assert_eq!(painted.quads, moved.quads, "{name}: quads");
        assert_eq!(painted.paths, moved.paths, "{name}: paths");
        assert_eq!(
            painted.hitboxes, unmoved.hitboxes,
            "{name}: hitboxes stay in layout space"
        );
    }
}

#[crate::test]
fn a_transform_that_shows_nothing_paints_nothing(cx: &mut TestAppContext) {
    for scale in [0., -1., f32::NAN, f32::INFINITY] {
        let transform = PaintTransform::scale_about(scale, at(30., 30.));
        let painted = paint(
            move || scene(Content::Square, square_at(10., 10., 1.), &[transform]),
            cx,
        );
        assert_eq!(painted.quads, Vec::new(), "scale {scale}");
    }
}

/// A sprite's own matrix, conjugated, maps a point where applying it then the transform would.
#[test]
fn sprite_matrices_are_conjugated() {
    let device = DevicePaintTransform {
        transform: PaintTransform::scale_about(1.5, at(10., 20.)),
        scale_factor: 2.,
    };
    let transform = |p: Point<f32>| {
        let p = device.point(point(ScaledPixels(p.x), ScaledPixels(p.y)));
        point(p.x.0, p.y.0)
    };
    let apply = |matrix: TransformationMatrix, p: Point<f32>| {
        let p = matrix.apply(point(px(p.x), px(p.y)));
        point(p.x.0, p.y.0)
    };
    let quarter_turn = TransformationMatrix::unit()
        .translate(point(ScaledPixels(7.), ScaledPixels(3.)))
        .rotate(crate::radians(std::f32::consts::FRAC_PI_2));
    // (name, the sprite's matrix)
    let rows = [
        ("unit", TransformationMatrix::unit()),
        ("quarter turn", quarter_turn),
    ];
    for (name, matrix) in rows {
        let conjugated = device.matrix(matrix);
        for p in [point(0., 0.), point(12., -4.), point(30., 9.)] {
            let expected = transform(apply(matrix, p));
            let actual = apply(conjugated, transform(p));
            assert!(
                (expected.x - actual.x).abs() < 1e-3 && (expected.y - actual.y).abs() < 1e-3,
                "{name} at {p:?}: {expected:?} vs {actual:?}"
            );
        }
    }
    // An untransformed sprite stays on the renderers' unit-matrix path.
    assert_eq!(
        device.matrix(TransformationMatrix::unit()),
        TransformationMatrix::unit()
    );
}

/// A cached view below a transform repaints when the transform changes and is reused when not.
#[crate::test]
fn cached_view_follows_the_paint_transform(cx: &mut TestAppContext) {
    struct Child {
        renders: usize,
    }
    impl Render for Child {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div().size_full().bg(rgb(0xff0000))
        }
    }
    struct Parent {
        scale: Rc<Cell<f32>>,
        child: Entity<Child>,
    }
    impl Render for Parent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Transformed {
                transform: PaintTransform::scale_about(self.scale.get(), at(0., 0.)),
                child: self
                    .child
                    .clone()
                    .cached(crate::StyleRefinement::default().size(px(40.)))
                    .into_any_element(),
            }
        }
    }
    let scale = Rc::new(Cell::new(1.));
    let child = cx.new(|_| Child { renders: 0 });
    let window = cx.add_window(|_, _| Parent {
        scale: scale.clone(),
        child: child.clone(),
    });
    // (scale, painted width in device pixels at the test window's scale factor 2 (`None`: nothing
    // paints), the child's renders so far: opening the window rendered it once). Hidden then shown
    // again repaints: a hidden subtree's key is its own, not the enclosing transform's.
    let rows: &[(f32, Option<f32>, usize)] = &[
        (1., Some(80.), 1),
        (1., Some(80.), 1),
        (0.5, Some(40.), 2),
        (2., Some(160.), 3),
        (0., None, 4),
        (f32::NAN, None, 4),
        (1., Some(80.), 5),
    ];
    for &(frame_scale, width, renders) in rows {
        scale.set(frame_scale);
        window
            .update(cx, |_, _, cx| cx.notify())
            .expect("update parent");
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            let widths: Vec<_> = window
                .rendered_frame
                .scene
                .quads
                .iter()
                .map(|quad| quad.bounds.size.width)
                .collect();
            assert_eq!(
                widths,
                width.map(ScaledPixels).into_iter().collect::<Vec<_>>(),
                "scale {frame_scale}"
            );
        })
        .expect("draw window");
        assert_eq!(
            cx.read(|cx| child.read(cx).renders),
            renders,
            "scale {frame_scale}"
        );
    }
}
