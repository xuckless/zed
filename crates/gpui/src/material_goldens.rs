//! The scenes every renderer's backdrop golden rows draw, and how a render is compared with its golden, so the
//! wgpu, Metal and Direct3D 11 renderers are held to one golden set (patch 0151; Parallax keeps the images in
//! `goldens/material/<row>.png`, see docs/material-goldens.md).

use crate::{
    BackdropMaterial, Bounds, ContentMask, CornerShape, Corners, DevicePixels, Edges, Hsla,
    MaterialTier, PaintBackdrop, Quad, ScaledPixels, Scene, Shadow, Size, hsla, point, size,
};
use image::RgbaImage;
use std::path::Path;

/// Every golden row's frame, in device pixels.
pub const GOLDEN_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(160),
    height: DevicePixels(120),
};

/// A golden row passes when its mean colour difference (CIE76 ΔE, stricter than ΔE2000) is at most this
pub const MAX_MEAN_DELTA_E: f32 = 1.0;
/// and no pixel differs by more than this (a level or two of rounding at antialiased edges: lavapipe against an
/// NVIDIA GPU differs by up to 1.8).
pub const MAX_PIXEL_DELTA_E: f32 = 3.0;

fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    Bounds::new(
        point(ScaledPixels(x), ScaledPixels(y)),
        size(ScaledPixels(width), ScaledPixels(height)),
    )
}

fn quad(bounds: Bounds<ScaledPixels>, color: Hsla, radius: f32) -> Quad {
    Quad {
        bounds,
        content_mask: ContentMask { bounds },
        background: color.into(),
        corner_radii: Corners::all(ScaledPixels(radius)),
        ..Quad::default()
    }
}

/// The picture behind every pane: a pale ground, a band of coloured stripes (shows blur and bend), a black bar
/// (shows refraction at an edge) and two discs.
fn paint_backdrop(scene: &mut Scene) {
    scene.insert_primitive(quad(
        bounds(0., 0., 160., 120.),
        hsla(0.6, 0.2, 0.92, 1.),
        0.,
    ));
    for stripe in 0..16 {
        let hue = stripe as f32 / 16.;
        scene.insert_primitive(quad(
            bounds(stripe as f32 * 10., 10., 10., 40.),
            hsla(hue, 0.85, 0.55, 1.),
            0.,
        ));
    }
    scene.insert_primitive(quad(bounds(0., 62., 160., 8.), hsla(0., 0., 0.05, 1.), 0.));
    scene.insert_primitive(quad(
        bounds(20., 76., 36., 36.),
        hsla(0.0, 0.9, 0.5, 1.),
        18.,
    ));
    scene.insert_primitive(quad(
        bounds(100., 76., 36., 36.),
        hsla(0.62, 0.9, 0.5, 1.),
        18.,
    ));
}

/// The pane every row draws, with `material` (lengths in device pixels).
pub fn golden_backdrop(material: BackdropMaterial, tier: MaterialTier) -> PaintBackdrop {
    let pane = bounds(30., 25., 100., 70.);
    PaintBackdrop {
        order: 0,
        tier,
        corner_shape: Default::default(),
        bounds: pane,
        content_mask: ContentMask {
            bounds: bounds(0., 0., 160., 120.),
        },
        corner_radii: Corners::all(ScaledPixels(16.)),
        material,
    }
}

/// The scene of one row: the picture, `under`, the pane, then `over`.
pub fn golden_scene(under: &[Quad], backdrop: PaintBackdrop, over: &[Quad]) -> Scene {
    let mut scene = Scene::default();
    paint_backdrop(&mut scene);
    for quad in under {
        scene.insert_primitive(*quad);
    }
    scene.insert_primitive(backdrop);
    for quad in over {
        scene.insert_primitive(*quad);
    }
    scene.finish();
    scene
}

/// A continuous-cornered quad (patch 0155) with `border` widths (top, right, bottom, left).
fn continuous_quad(
    bounds: Bounds<ScaledPixels>,
    color: Hsla,
    radius: f32,
    border: [f32; 4],
) -> Quad {
    let [top, right, bottom, left] = border.map(ScaledPixels);
    Quad {
        corner_shape: CornerShape::Continuous,
        border_color: hsla(0.62, 0.7, 0.25, 1.),
        border_widths: Edges {
            top,
            right,
            bottom,
            left,
        },
        ..quad(bounds, color, radius)
    }
}

/// A continuous-cornered shadow of `shape` (patch 0155): a drop shadow, or with `inset` one inside `shape` grown by
/// 6 pixels.
fn continuous_shadow(shape: Bounds<ScaledPixels>, radius: f32, blur: f32, inset: bool) -> Shadow {
    let element = shape.dilate(ScaledPixels(6.));
    Shadow {
        order: 0,
        blur_radius: ScaledPixels(blur),
        bounds: match inset {
            true => element,
            false => shape.dilate(ScaledPixels(blur * 3.)),
        },
        corner_radii: Corners::all(ScaledPixels(radius + 6.)),
        content_mask: ContentMask {
            bounds: bounds(0., 0., 160., 120.),
        },
        color: hsla(0.62, 0.6, 0.1, 0.7),
        shape_bounds: shape,
        shape_corner_radii: Corners::all(ScaledPixels(radius)),
        inset: inset.into(),
        corner_shape: CornerShape::Continuous,
        pad: 0,
    }
}

/// The scene of a corner row: the picture, then `shadows`, then `quads`.
fn corner_scene(shadows: &[Shadow], quads: &[Quad]) -> Scene {
    let mut scene = Scene::default();
    paint_backdrop(&mut scene);
    for shadow in shadows {
        scene.insert_primitive(*shadow);
    }
    for quad in quads {
        scene.insert_primitive(*quad);
    }
    scene.finish();
    scene
}

/// The opaque quad the "opaque above" row paints over the pane.
pub fn golden_quad_above() -> Quad {
    quad(bounds(66., 40., 28., 20.), hsla(0.33, 0.9, 0.4, 1.), 0.)
}

/// The golden rows: (name, scene). Add a row per material or corner shape feature; its golden is written the first
/// time it runs.
pub fn golden_rows() -> Vec<(&'static str, Scene)> {
    use MaterialTier::{Blur, Full};
    let tint_dark = hsla(0.62, 0.5, 0.12, 1.);
    let tint_warm = hsla(0.08, 0.9, 0.6, 1.);
    let rows: [(&'static str, BackdropMaterial, MaterialTier); 11] = [
        ("frost", BackdropMaterial::frosted(12.), Full),
        ("clear", BackdropMaterial::clear(), Full),
        (
            "bend",
            BackdropMaterial::clear()
                .bezel(28.)
                .soft(0.)
                .depth(14.)
                .dispersion(0.015)
                .shine(1.)
                .edge(0.),
            Full,
        ),
        (
            "rim",
            BackdropMaterial::glass().frost(6.).shine(1.).edge(0.6),
            Full,
        ),
        ("grain", BackdropMaterial::frosted(16.).grain(1.), Full),
        (
            "saturation",
            BackdropMaterial::frosted(4.).saturation(0.),
            Full,
        ),
        (
            "luminosity",
            BackdropMaterial::frosted(8.)
                .tint(tint_dark)
                .luminosity(0.8),
            Full,
        ),
        (
            "milk-stain",
            BackdropMaterial::frosted(6.)
                .tint(tint_warm)
                .milk(0.3)
                .stain(0.5),
            Full,
        ),
        ("glass", BackdropMaterial::glass(), Full),
        ("glass-blur-tier", BackdropMaterial::glass(), Blur),
        ("corners", BackdropMaterial::glass(), Full),
    ];
    let mut scenes: Vec<(&'static str, Scene)> = rows
        .into_iter()
        .map(|(name, material, tier)| {
            let mut backdrop = golden_backdrop(material, tier);
            if name == "corners" {
                backdrop.corner_radii = Corners {
                    top_left: ScaledPixels(0.),
                    top_right: ScaledPixels(8.),
                    bottom_right: ScaledPixels(35.),
                    bottom_left: ScaledPixels(24.),
                };
            }
            (name, golden_scene(&[], backdrop, &[]))
        })
        .collect();
    scenes.push((
        "opaque-above",
        golden_scene(
            &[],
            golden_backdrop(BackdropMaterial::glass(), Full),
            &[golden_quad_above()],
        ),
    ));
    // Continuous corners (patch 0155): a glass pane; fills with an even and an uneven border; blurred, sharp and
    // inset shadows.
    scenes.push((
        "continuous-glass",
        golden_scene(
            &[],
            PaintBackdrop {
                corner_shape: CornerShape::Continuous,
                ..golden_backdrop(BackdropMaterial::glass(), Full)
            },
            &[],
        ),
    ));
    scenes.push((
        "continuous-quad",
        corner_scene(
            &[],
            &[
                continuous_quad(
                    bounds(10., 20., 64., 80.),
                    hsla(0.12, 0.8, 0.8, 0.9),
                    14.,
                    [3.; 4],
                ),
                continuous_quad(
                    bounds(86., 20., 64., 80.),
                    hsla(0.45, 0.6, 0.8, 0.9),
                    20.,
                    [1., 6., 2., 4.],
                ),
            ],
        ),
    ));
    scenes.push((
        "continuous-shadow",
        corner_scene(
            &[
                continuous_shadow(bounds(14., 24., 56., 72.), 12., 6., false),
                continuous_shadow(bounds(92., 18., 50., 34.), 10., 0., false),
                continuous_shadow(bounds(98., 76., 44., 30.), 8., 3., true),
            ],
            &[continuous_quad(
                bounds(14., 24., 56., 72.),
                hsla(0., 0., 1., 1.),
                12.,
                [0.; 4],
            )],
        ),
    ));
    scenes
}

/// How far a render is from its golden.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoldenDiff {
    /// Mean CIE76 ΔE over every pixel.
    pub mean_delta_e: f32,
    /// The largest ΔE of any pixel.
    pub max_delta_e: f32,
}

impl GoldenDiff {
    /// Whether the render matches its golden.
    pub fn passes(&self) -> bool {
        self.mean_delta_e <= MAX_MEAN_DELTA_E && self.max_delta_e <= MAX_PIXEL_DELTA_E
    }
}

/// CIE L*a*b* of an sRGB pixel (D65).
fn lab(pixel: [u8; 4]) -> [f32; 3] {
    let linear = |channel: u8| {
        let c = channel as f32 / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (linear(pixel[0]), linear(pixel[1]), linear(pixel[2]));
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |t: f32| {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16. / 116.
        }
    };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116. * fy - 16., 500. * (fx - fy), 200. * (fy - fz)]
}

/// Compares two renders of the same size.
pub fn golden_diff(actual: &RgbaImage, golden: &RgbaImage) -> GoldenDiff {
    let mut sum = 0.;
    let mut max: f32 = 0.;
    let pixels = actual.pixels().zip(golden.pixels());
    let count = actual.pixels().len().max(1);
    for (a, b) in pixels {
        let (a, b) = (lab(a.0), lab(b.0));
        let delta_e =
            ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        sum += delta_e;
        max = max.max(delta_e);
    }
    GoldenDiff {
        mean_delta_e: sum / count as f32,
        max_delta_e: max,
    }
}

/// Checks row `name`'s render against `dir/<name>.png`. A missing golden is written from the render and reported
/// as an error, so a new row is reviewed before it is committed.
pub fn check_golden(dir: &Path, name: &str, actual: &RgbaImage) -> Result<GoldenDiff, String> {
    let path = dir.join(format!("{name}.png"));
    let golden = match image::open(&path) {
        Ok(golden) => golden.to_rgba8(),
        Err(_) => {
            actual
                .save(&path)
                .map_err(|error| format!("{name}: could not write {path:?}: {error}"))?;
            return Err(format!(
                "{name}: wrote a new golden {path:?}; review and commit it"
            ));
        }
    };
    if golden.dimensions() != actual.dimensions() {
        return Err(format!(
            "{name}: render is {:?}, golden is {:?}",
            actual.dimensions(),
            golden.dimensions()
        ));
    }
    let diff = golden_diff(actual, &golden);
    if diff.passes() {
        Ok(diff)
    } else {
        Err(format!("{name}: {diff:?} against {path:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_e_rows() {
        // (name, pixel a, pixel b, ΔE76 within 0.1)
        let rows = [
            ("equal pixels", [10, 200, 30, 255], [10, 200, 30, 255], 0.),
            (
                "black and white",
                [0, 0, 0, 255],
                [255, 255, 255, 255],
                100.,
            ),
            (
                "one step of grey",
                [128, 128, 128, 255],
                [129, 129, 129, 255],
                0.4,
            ),
        ];
        for (name, a, b, expected) in rows {
            let a = RgbaImage::from_pixel(1, 1, image::Rgba(a));
            let b = RgbaImage::from_pixel(1, 1, image::Rgba(b));
            let diff = golden_diff(&a, &b);
            assert!(
                (diff.mean_delta_e - expected).abs() < 0.1,
                "{name}: {diff:?}"
            );
        }
    }

    #[test]
    fn every_material_row_holds_one_backdrop() {
        // The corner rows draw quads and shadows only; every other row is one pane.
        let corner_rows = ["continuous-quad", "continuous-shadow"];
        for (name, scene) in golden_rows() {
            let expected = usize::from(!corner_rows.contains(&name));
            assert_eq!(scene.backdrops.len(), expected, "{name}");
        }
    }
}
