//! Paint transforms: a uniform scale and a translation applied to everything a subtree paints,
//! for motion (Flutter's `ScaleTransition` and `Transform.scale`, flutter_animate's
//! `ScaleEffect`, Reanimated's `ZoomIn`, the zoom of Android's page transitions and predictive
//! back) without a renderer change. Primitives are mapped in device pixels as they enter the
//! scene, so every renderer draws them as is; paths are mapped before they're binned into tiles.
//!
//! Layout, hitboxes and [`Window::record_bounds`] are not transformed: input lands where layout
//! put the element, as during a Flutter `Transform` with `transformHitTests: false`. Glyphs and
//! images keep the raster of their untransformed size, so scaling up past 1 softens them.
//! Rotation and non-uniform scale are out of scope: quads' corner radii are circles, which only
//! stay circles under a uniform scale.
//!
//! Parallax patch 0098. Upstream could take it as is: nothing here is platform specific.

use super::DrawPhase;
use crate::{
    Bounds, ContentMask, Corners, Edges, Path, Pixels, Point, Primitive, ScaledPixels,
    TransformationMatrix, Window, point,
};

/// A uniform scale and a translation in window coordinates: a point `p` paints at
/// `p * scale + translation`. Build one with [`PaintTransform::scale_about`] and
/// [`PaintTransform::translate`], combine with [`PaintTransform::then`], and paint a subtree
/// with it through [`Window::with_paint_transform`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintTransform {
    /// The factor every length is multiplied by. A factor of 0 or less, or one that isn't
    /// finite, paints nothing.
    pub scale: f32,
    /// Where the window origin moves to.
    pub translation: Point<Pixels>,
}

impl PaintTransform {
    /// Paints everything where layout put it.
    pub const IDENTITY: Self = Self {
        scale: 1.,
        translation: Point {
            x: Pixels::ZERO,
            y: Pixels::ZERO,
        },
    };

    /// Scales by `scale` around `origin`, which stays where it is: Flutter's
    /// `Transform.scale(alignment:)` with the alignment's point in window coordinates.
    pub fn scale_about(scale: f32, origin: Point<Pixels>) -> Self {
        Self {
            scale,
            translation: origin - origin * scale,
        }
    }

    /// Moves everything by `offset`, without moving hitboxes. Prefer offsetting the subtree in
    /// prepaint (`Window::with_element_offset`) when input should follow it.
    pub fn translate(offset: Point<Pixels>) -> Self {
        Self {
            scale: 1.,
            translation: offset,
        }
    }

    /// This transform followed by `outer`.
    pub fn then(self, outer: Self) -> Self {
        Self {
            scale: self.scale * outer.scale,
            translation: self.translation * outer.scale + outer.translation,
        }
    }

    /// Where `point` paints.
    pub fn apply(&self, point: Point<Pixels>) -> Point<Pixels> {
        point * self.scale + self.translation
    }

    /// Where `bounds` paint.
    pub fn apply_bounds(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds {
            origin: self.apply(bounds.origin),
            size: bounds.size.map(|length| length * self.scale),
        }
    }

    /// The composed transform of a subtree that shows nothing: one value for every scale of 0
    /// or less or not finite, so a cached view below keys on it (a NaN never equals itself).
    const HIDDEN: Self = Self {
        scale: 0.,
        translation: Point {
            x: Pixels::ZERO,
            y: Pixels::ZERO,
        },
    };

    /// Whether anything painted through this transform shows.
    pub(crate) fn paints(&self) -> bool {
        self.scale.is_finite() && self.scale > 0.
    }

    /// The bounds that paint at `bounds`. Only for a transform that [`Self::paints`].
    fn unapply_bounds(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds {
            origin: (bounds.origin - self.translation) / self.scale,
            size: bounds.size / self.scale,
        }
    }
}

/// The window's composed [`PaintTransform`] in device pixels, kept by the scene being built
/// so it can map each primitive as it is inserted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DevicePaintTransform {
    pub(crate) transform: PaintTransform,
    pub(crate) scale_factor: f32,
}

impl DevicePaintTransform {
    fn point(&self, p: Point<ScaledPixels>) -> Point<ScaledPixels> {
        let translation = self.transform.translation.scale(self.scale_factor);
        point(
            p.x * self.transform.scale + translation.x,
            p.y * self.transform.scale + translation.y,
        )
    }

    fn bounds(&self, bounds: Bounds<ScaledPixels>) -> Bounds<ScaledPixels> {
        Bounds {
            origin: self.point(bounds.origin),
            size: bounds.size.map(|length| length * self.transform.scale),
        }
    }

    fn length(&self, length: ScaledPixels) -> ScaledPixels {
        length * self.transform.scale
    }

    fn mask(&self, mask: ContentMask<ScaledPixels>) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: self.bounds(mask.bounds),
        }
    }

    fn corners(&self, corners: Corners<ScaledPixels>) -> Corners<ScaledPixels> {
        corners.map(|radius| self.length(*radius))
    }

    fn edges(&self, edges: Edges<ScaledPixels>) -> Edges<ScaledPixels> {
        edges.map(|width| self.length(*width))
    }

    /// A sprite's own matrix, applied to device positions, conjugated by this transform:
    /// `T ∘ M ∘ T⁻¹`. A uniform scale commutes with `M`'s rotation, which therefore stays.
    pub(crate) fn matrix(&self, matrix: TransformationMatrix) -> TransformationMatrix {
        let t = self.point(Point::default());
        let [[xx, xy], [yx, yy]] = matrix.rotation_scale;
        let [mx, my] = matrix.translation;
        let s = self.transform.scale;
        TransformationMatrix {
            rotation_scale: matrix.rotation_scale,
            translation: [
                s * mx + t.x.0 - (xx * t.x.0 + xy * t.y.0),
                s * my + t.y.0 - (yx * t.x.0 + yy * t.y.0),
            ],
        }
    }

    /// Moves `primitive` to where this transform paints it. Paths are left alone: they are
    /// binned into device tiles before they reach the scene, so [`Window::paint_path`] maps them.
    pub(crate) fn apply(&self, primitive: &mut Primitive) {
        match primitive {
            Primitive::Shadow(shadow) => {
                shadow.bounds = self.bounds(shadow.bounds);
                shadow.content_mask = self.mask(shadow.content_mask);
                shadow.corner_radii = self.corners(shadow.corner_radii);
                shadow.blur_radius = self.length(shadow.blur_radius);
                shadow.shape_bounds = self.bounds(shadow.shape_bounds);
                shadow.shape_corner_radii = self.corners(shadow.shape_corner_radii);
            }
            Primitive::Quad(quad) => {
                quad.bounds = self.bounds(quad.bounds);
                quad.content_mask = self.mask(quad.content_mask);
                quad.corner_radii = self.corners(quad.corner_radii);
                quad.border_widths = self.edges(quad.border_widths);
            }
            Primitive::Path(_) => {}
            Primitive::Underline(underline) => {
                underline.bounds = self.bounds(underline.bounds);
                underline.content_mask = self.mask(underline.content_mask);
                underline.thickness = self.length(underline.thickness);
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.bounds = self.bounds(sprite.bounds);
                sprite.content_mask = self.mask(sprite.content_mask);
                sprite.transformation = self.matrix(sprite.transformation);
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.bounds = self.bounds(sprite.bounds);
                sprite.content_mask = self.mask(sprite.content_mask);
                sprite.transformation = self.matrix(sprite.transformation);
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.bounds = self.bounds(sprite.bounds);
                sprite.content_mask = self.mask(sprite.content_mask);
                sprite.corner_radii = self.corners(sprite.corner_radii);
            }
            Primitive::Surface(surface) => {
                surface.bounds = self.bounds(surface.bounds);
                surface.content_mask = self.mask(surface.content_mask);
            }
            // The platform places the view at these bounds, so it moves and resizes with the
            // subtree (its own content is laid out again by the OS, not scaled).
            Primitive::NativeView(native_view) => {
                native_view.bounds = self.bounds(native_view.bounds);
                native_view.content_mask = self.mask(native_view.content_mask);
            }
            Primitive::Backdrop(backdrop) => {
                backdrop.bounds = self.bounds(backdrop.bounds);
                backdrop.content_mask = self.mask(backdrop.content_mask);
                backdrop.corner_radii = self.corners(backdrop.corner_radii);
                backdrop.material = backdrop.material.scale(self.length(ScaledPixels(1.)).0);
                backdrop.group.bounds = self.bounds(backdrop.group.bounds);
                backdrop.group.merge = self.length(backdrop.group.merge);
            }
            Primitive::CustomMaterial(material) => {
                let factor = self.length(ScaledPixels(1.)).0;
                material.bounds = self.bounds(material.bounds);
                material.content_mask = self.mask(material.content_mask);
                material.corner_radii = self.corners(material.corner_radii);
                material.material.reach *= factor;
                material.scale *= factor;
            }
        }
    }
}

impl Window {
    /// Paints everything inside `f` through `transform`, composed with the transforms of
    /// enclosing calls. Layout and hitboxes stay where they are; see [`PaintTransform`].
    ///
    /// Call it with the same transform in prepaint and paint, as with
    /// [`Window::with_element_opacity`]: a cached view below compares both phases' transforms
    /// to decide whether its painted output can be reused. Only paint applies it (in prepaint,
    /// content masks keep clipping hitboxes in layout space).
    ///
    /// This method should only be called during the prepaint or paint phase of element drawing.
    pub fn with_paint_transform<R>(
        &mut self,
        transform: PaintTransform,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint_or_prepaint();
        if transform == PaintTransform::IDENTITY {
            return f(self);
        }
        let composed = transform.then(self.paint_transform());
        let previous = self.next_frame.scene.paint_transform;
        // Kept even when nothing shows, so `paint_transform` (a cached view's key) sees it; the
        // scene then drops every primitive.
        self.next_frame.scene.paint_transform = Some(DevicePaintTransform {
            transform: if composed.paints() {
                composed
            } else {
                PaintTransform::HIDDEN
            },
            scale_factor: self.scale_factor(),
        });
        // Primitives' masks are mapped with them, so the mask the subtree clips to is the
        // enclosing mask taken back through `transform`; an empty one when nothing shows.
        let painting = self.invalidator.inner.borrow().draw_phase == DrawPhase::Paint;
        if painting {
            let enclosing = self.content_mask().bounds;
            let bounds = if transform.paints() {
                transform.unapply_bounds(enclosing)
            } else {
                Bounds::new(enclosing.origin, Default::default())
            };
            self.content_mask_stack.push(ContentMask { bounds });
        }
        let result = f(self);
        if painting {
            self.content_mask_stack.pop();
        }
        self.next_frame.scene.paint_transform = previous;
        result
    }

    /// The paint transform composed from every enclosing [`Window::with_paint_transform`].
    ///
    /// This method should only be called during the prepaint or paint phase of element drawing.
    pub fn paint_transform(&self) -> PaintTransform {
        self.next_frame
            .scene
            .paint_transform
            .map_or(PaintTransform::IDENTITY, |device| device.transform)
    }

    /// `path` and the mask it clips to, mapped to where the paint transform paints them.
    pub(super) fn transform_path(
        &self,
        path: Path,
        content_mask: ContentMask<Pixels>,
    ) -> (Path, ContentMask<Pixels>) {
        let transform = self.paint_transform();
        // A hidden path is dropped by the scene; it is not mapped, so binning never sees a 0 scale.
        if transform == PaintTransform::IDENTITY || !transform.paints() {
            return (path, content_mask);
        }
        (
            path.transformed(
                transform.scale,
                point(transform.translation.x.0, transform.translation.y.0),
            ),
            ContentMask {
                bounds: transform.apply_bounds(content_mask.bounds),
            },
        )
    }
}

#[cfg(test)]
mod tests;
