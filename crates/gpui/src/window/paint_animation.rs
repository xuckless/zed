//! Paint animations: something that keeps moving (a spinner, an endless progress bar, a skeleton's
//! shimmer) painted again before each present, without rendering, laying out or painting any view.
//!
//! [`Window::request_animation_frame`] notifies the view being rendered, and a notified view
//! re-renders with every ancestor, so a 24 px spinner re-renders, lays out and paints its whole
//! window every frame. Upstream's retained scene ([`crate::Svg::with_timed_transformation`]) moves
//! an SVG sprite in the presented scene instead, but only by an affine pose: an arc whose sweep
//! changes, a bar whose width changes or a gradient that slides needs its primitives painted again.
//! A paint animation keeps its paint closure in the scene: before a present that has nothing
//! else to draw, the window replays the previous scene and calls each closure again in its place,
//! so the draw order, clip, opacity and paint transform it was painted with stay as they were.
//!
//! The closure runs outside layout: it gets the present's time and paints with what it captured
//! (bounds, colours, sizes). It may paint primitives only (quads, paths, shadows, glyphs, SVGs).
//! Reduced motion is the caller's to honour: paint a still frame instead of an animation.
//!
//! Parallax patch 0132. Upstream could take it as is: nothing here is platform specific.

use std::{ops::Range, rc::Rc};

use scheduler::Instant;

use super::{DevicePaintTransform, DrawPhase};
use crate::{App, ContentMask, Pixels, Window};

/// A closure painting one frame of an animation at a present's time.
type PaintFrame = Rc<dyn Fn(Instant, &mut Window, &mut App)>;

/// One paint animation in a scene: what it painted last, and how to paint it again.
#[derive(Clone)]
pub(crate) struct PaintAnimation {
    /// The paint operations it painted, in the scene it is in.
    pub(crate) operations: Range<usize>,
    paint: PaintFrame,
    content_mask: ContentMask<Pixels>,
    opacity: f32,
    paint_transform: Option<DevicePaintTransform>,
}

impl PaintAnimation {
    /// This animation moved to `operations` of another scene (a replay).
    pub(crate) fn at(&self, operations: Range<usize>) -> Self {
        Self {
            operations,
            ..self.clone()
        }
    }
}

impl Window {
    /// Paints `paint` now, and again before every later present of this frame with that
    /// present's time, while the window has nothing else to draw: the window stays presented
    /// at the display's rate without rendering any view. Use it for an animation that never
    /// settles (an activity indicator); one that ends should notify its view instead.
    ///
    /// `paint` runs outside layout: capture the bounds, colours and sizes it paints with. It
    /// keeps this paint's clip, opacity and paint transform. Under reduced motion
    /// ([`App::reduce_motion`]), paint a still frame instead.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_animation(
        &mut self,
        paint: impl Fn(Instant, &mut Window, &mut App) + 'static,
        cx: &mut App,
    ) {
        self.invalidator.debug_assert_paint();
        let animation = PaintAnimation {
            operations: 0..0,
            paint: Rc::new(paint),
            content_mask: self.content_mask(),
            opacity: self.element_opacity(),
            paint_transform: self.next_frame.scene.paint_transform,
        };
        let now = cx.background_executor().now();
        self.paint_animation_frame(&animation, now, cx);
    }

    /// Calls `animation`'s closure at `now` into the scene being built, with the clip, opacity
    /// and paint transform it was first painted with, and records where its operations went.
    fn paint_animation_frame(&mut self, animation: &PaintAnimation, now: Instant, cx: &mut App) {
        let start = self.next_frame.scene.len();
        let paint_transform = std::mem::replace(
            &mut self.next_frame.scene.paint_transform,
            animation.paint_transform,
        );
        let opacity = std::mem::replace(&mut self.element_opacity, animation.opacity);
        self.content_mask_stack.push(animation.content_mask);
        (animation.paint)(now, self, cx);
        self.content_mask_stack.pop();
        self.element_opacity = opacity;
        self.next_frame.scene.paint_transform = paint_transform;
        let end = self.next_frame.scene.len();
        self.next_frame
            .scene
            .paint_animations
            .push(animation.at(start..end));
    }

    /// Paints the presented scene's animations again at the current time: the scene is rebuilt
    /// from its own operations, each animation's painted again in its place, so the draw order
    /// stays. Returns how many animations painted.
    pub(crate) fn repaint_animations(&mut self, cx: &mut App) -> usize {
        let count = self.rendered_frame.scene.paint_animations.len();
        if count == 0 {
            return 0;
        }
        let now = cx.background_executor().now();
        let previous = std::mem::take(&mut self.rendered_frame.scene);
        self.invalidator.set_phase(DrawPhase::Paint);
        let mut replayed = 0;
        for animation in &previous.paint_animations {
            self.next_frame
                .scene
                .replay(replayed..animation.operations.start, &previous);
            self.paint_animation_frame(animation, now, cx);
            replayed = animation.operations.end;
        }
        self.next_frame
            .scene
            .replay(replayed..previous.len(), &previous);
        self.invalidator.set_phase(DrawPhase::None);
        let mut scene = std::mem::replace(&mut self.next_frame.scene, previous);
        scene.native_views_attached = self.next_frame.scene.native_views_attached;
        scene.finish();
        self.rendered_frame.scene = scene;
        // Between draws the next frame is empty: what the closures added to it goes.
        self.next_frame.clear();
        count
    }

    /// Paints the presented scene's animations again, as a present with nothing else to draw
    /// does, and moves its timed SVG transformations; returns how many paint animations painted.
    ///
    /// Tests have no platform frame loop, so this simulates a present between draws.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_present(&mut self, cx: &mut App) -> usize {
        let count = self.repaint_animations(cx);
        self.advance_scene_animations(cx);
        count
    }
}

impl Window {
    /// Carries `animations` of the presented scene into the scene being built, for a reused paint
    /// range: its operations from `from` were replayed at `replayed_at`.
    pub(crate) fn reuse_paint_animations(
        &mut self,
        animations: Range<usize>,
        from: usize,
        replayed_at: usize,
    ) {
        for animation in &self.rendered_frame.scene.paint_animations[animations] {
            let Range { start, end } = animation.operations;
            let at = replayed_at + start - from;
            self.next_frame
                .scene
                .paint_animations
                .push(animation.at(at..at + end - start));
        }
    }
}

#[cfg(test)]
mod tests;
