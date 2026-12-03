//! What the Direct3D 11 renderer decides about backdrop materials, as plain values: the GPU tier, where the opaque
//! pass stops, the rect a batch captures, how deep its blur pyramid goes, and whether a pyramid can be reused.
//! `directx_backdrop.rs` acts on these. Plain `gpui` and `std` only, so its rows run on any host
//! (`scripts/patch-test.sh`'s `windows-pure` crate).

use gpui::{
    Bounds, GpuTier, PaintBackdrop, PaintCustomMaterial, PrimitiveBatch, ScaledPixels, Scene,
};

/// The deepest pyramid level below the captured image, as the owner's glass shader (private) @ 8bba8d9 caps its
/// pyramid (`engine.ts`: `Math.min(7, …)`).
pub(crate) const MAX_LEVELS: u32 = 7;
/// Pyramid textures grow in whole granules, so every level is exactly half the one above.
pub(crate) const PYRAMID_GRANULE: u32 = 1 << MAX_LEVELS;

/// What a Direct3D 11 device draws of a backdrop material ([`gpui::tier`]'s GPU input): feature level 11_0 on a
/// hardware adapter draws everything; WARP and other software adapters, and feature level 10_1, draw blur only.
pub(crate) fn gpu_tier(feature_level_11: bool, software: bool) -> GpuTier {
    match (feature_level_11, software) {
        (true, false) => GpuTier::High,
        (true, true) | (false, _) => GpuTier::Low,
    }
}

/// Software adapters DXGI enumerates without `DXGI_ADAPTER_FLAG_SOFTWARE`, as (vendor id, device id). Add a row for
/// another rasterizer that hides its flag.
const SOFTWARE_ADAPTERS: [(u32, u32); 1] = [
    // WARP as "Microsoft Basic Render Driver", the adapter of GitHub's Windows runners.
    (0x1414, 0x8C),
];

/// Whether an adapter renders in software: its `DXGI_ADAPTER_FLAG_SOFTWARE` flag, or its ids in
/// [`SOFTWARE_ADAPTERS`].
pub(crate) fn software_adapter(flagged: bool, vendor: u32, device: u32) -> bool {
    flagged || SOFTWARE_ADAPTERS.contains(&(vendor, device))
}

/// What `batch` reads of the target drawn before it: the union of its reach and the deepest blur it reads, device
/// pixels. `None` for a batch that reads nothing. Backdrops read; custom materials (patch 0154) read when their
/// shader calls `backdrop`, blurring by up to their reach. One arm per kind that reads.
pub(crate) fn reads(scene: &Scene, batch: &PrimitiveBatch) -> Option<(Bounds<ScaledPixels>, f32)> {
    match batch {
        PrimitiveBatch::Backdrops(range) => {
            let backdrops = &scene.backdrops[range.clone()];
            let reach = backdrops
                .iter()
                .map(PaintBackdrop::reach_bounds)
                .reduce(|a, b| a.union(&b))?;
            let frost = backdrops
                .iter()
                .map(|backdrop| backdrop.material.frost)
                .fold(0., f32::max);
            Some((reach, frost))
        }
        PrimitiveBatch::CustomMaterials { shader, range }
            if scene
                .material_shaders
                .get(*shader)
                .is_some_and(|shader| shader.reads_backdrop) =>
        {
            let materials = &scene.custom_materials[range.clone()];
            let reach = materials
                .iter()
                .map(PaintCustomMaterial::reach_bounds)
                .reduce(|a, b| a.union(&b))?;
            let blur = materials
                .iter()
                .map(|material| material.material.reach)
                .fold(0., f32::max);
            Some((reach, blur))
        }
        _ => None,
    }
}

/// How many quads the opaque pass draws: those drawn before the first backdrop batch, or all of them.
///
/// The opaque pass draws ahead of every batch, so an opaque quad painted over a backdrop would already be in the
/// target when the backdrop captures it, and bleed into its blur. Quads from here on draw in their own batch.
pub(crate) fn opaque_quad_limit(
    batches: impl Iterator<Item = PrimitiveBatch>,
    quad_count: usize,
) -> usize {
    let mut drawn = 0;
    for batch in batches {
        match batch {
            // A custom material may read the backdrop too (patch 0154).
            PrimitiveBatch::Backdrops(_) | PrimitiveBatch::CustomMaterials { .. } => return drawn,
            PrimitiveBatch::Quads(range) => drawn += range.len(),
            _ => {}
        }
    }
    quad_count
}

/// The part of the target one backdrop batch reads, in device pixels, and the pyramid levels built from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capture {
    pub(crate) origin: [u32; 2],
    pub(crate) size: [u32; 2],
    pub(crate) levels: u32,
}

/// The levels a blur radius (device pixels) reads: the shader mixes levels `floor(lod)` and `floor(lod) + 1`. The
/// same rule as patch 0151's, so both renderers build the same pyramid.
pub(crate) fn levels_for(frost: f32) -> u32 {
    if frost < 0.5 {
        return 0;
    }
    let lod = (frost.log2() - 0.9).max(0.0);
    (lod.floor() as u32 + 2).min(MAX_LEVELS)
}

/// What a batch captures: the union of its reach rects (bounds plus blur and bend) clipped to the target, rounded
/// out to whole pixels, the origin on the grid of its deepest level so a pane moving over a still backdrop builds
/// the same pyramid; levels for its deepest frost. `None` when none of it is on the target.
pub(crate) fn capture(backdrops: &[PaintBackdrop], target: [u32; 2]) -> Option<Capture> {
    let reach = backdrops
        .iter()
        .map(PaintBackdrop::reach_bounds)
        .reduce(|a, b| a.union(&b))?;
    let frost = backdrops
        .iter()
        .map(|backdrop| backdrop.material.frost)
        .fold(0., f32::max);
    capture_reach(reach, frost, target)
}

/// What a batch reading `reach` with blur up to `blur` captures ([`capture`]'s rule for any reading batch).
pub(crate) fn capture_reach(
    reach: Bounds<ScaledPixels>,
    blur: f32,
    target: [u32; 2],
) -> Option<Capture> {
    let levels = levels_for(blur);
    let grid = 1u32 << levels;
    let [width, height] = target.map(|v| v as f32);
    let left = reach.origin.x.0.clamp(0., width).floor() as u32;
    let top = reach.origin.y.0.clamp(0., height).floor() as u32;
    let right = (reach.origin.x.0 + reach.size.width.0)
        .clamp(0., width)
        .ceil() as u32;
    let bottom = (reach.origin.y.0 + reach.size.height.0)
        .clamp(0., height)
        .ceil() as u32;
    let origin = [left / grid * grid, top / grid * grid];
    (right > left && bottom > top).then_some(Capture {
        origin,
        size: [right - origin[0], bottom - origin[1]],
        levels,
    })
}

/// Captured texels at a level: each level halves the one above, rounding up.
pub(crate) fn level_extent(size: u32, level: u32) -> u32 {
    size.div_ceil(1 << level)
}

/// A pyramid texture's size for a capture: whole granules.
pub(crate) fn pyramid_extent(size: [u32; 2]) -> [u32; 2] {
    size.map(|v| v.next_multiple_of(PYRAMID_GRANULE))
}

/// Whether a batch has to capture and blur again. The pyramid keeps the key of what it was built from, a hash of
/// everything drawn before the batch and of the captured rect; `None` is a frame whose content can't be hashed.
pub(crate) fn needs_capture(built: Option<u64>, key: Option<u64>) -> bool {
    match (built, key) {
        (Some(built), Some(key)) => built != key,
        (None, _) | (_, None) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        BackdropMaterial, Bounds, ContentMask, CornerShape, Corners, MaterialTier, ScaledPixels,
        point, size,
    };

    fn backdrop(x: f32, y: f32, w: f32, h: f32, frost: f32) -> PaintBackdrop {
        PaintBackdrop {
            order: 0,
            tier: MaterialTier::Full,
            corner_shape: CornerShape::Circular,
            bounds: Bounds::new(
                point(ScaledPixels(x), ScaledPixels(y)),
                size(ScaledPixels(w), ScaledPixels(h)),
            ),
            content_mask: ContentMask::default(),
            corner_radii: Corners::default(),
            material: BackdropMaterial::frosted(frost),
        }
    }

    #[test]
    fn the_gpu_tier_of_a_device() {
        // (name, feature level 11_0 or above, software adapter, tier). One row per input pair.
        let rows = [
            (
                "a hardware GPU at 11_0 draws everything",
                true,
                false,
                GpuTier::High,
            ),
            ("WARP draws blur", true, true, GpuTier::Low),
            ("feature level 10_1 draws blur", false, false, GpuTier::Low),
            ("software at 10_1 draws blur", false, true, GpuTier::Low),
        ];
        for (name, feature_level_11, software, expected) in rows {
            assert_eq!(gpu_tier(feature_level_11, software), expected, "{name}");
        }
    }

    #[test]
    fn software_adapters() {
        // (name, software flag, vendor id, device id, software). A row per SOFTWARE_ADAPTERS row, plus the flag.
        let rows = [
            ("a flagged adapter", true, 0x10de, 0x2684, true),
            ("Microsoft Basic Render Driver", false, 0x1414, 0x8C, true),
            ("another Microsoft device", false, 0x1414, 0x8D, false),
            ("a hardware GPU", false, 0x10de, 0x2684, false),
        ];
        for (name, flagged, vendor, device, expected) in rows {
            assert_eq!(
                software_adapter(flagged, vendor, device),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn the_opaque_pass_stops_at_the_first_backdrop() {
        use PrimitiveBatch::{Backdrops, Quads, Shadows};
        // (name, batches, quad count, quads the opaque pass draws).
        let rows: [(&str, Vec<PrimitiveBatch>, usize); 4] = [
            (
                "no backdrop: every quad",
                vec![Quads(0..3), Shadows(0..1), Quads(3..5)],
                5,
            ),
            (
                "quads before the first backdrop",
                vec![Quads(0..3), Backdrops(0..1), Quads(3..5)],
                3,
            ),
            (
                "a backdrop first: none",
                vec![Backdrops(0..1), Quads(0..5)],
                0,
            ),
            (
                "a later backdrop changes nothing",
                vec![Quads(0..2), Backdrops(0..1), Quads(2..4), Backdrops(1..2)],
                2,
            ),
        ];
        for (name, batches, expected) in rows {
            assert_eq!(
                opaque_quad_limit(batches.into_iter(), 5),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn levels_cover_the_frost() {
        // (name, frost in device pixels, levels built). The shader reads levels floor(lod) and floor(lod) + 1.
        let rows = [
            ("no frost: none", 0., 0),
            ("half a pixel reads levels 0 and 1", 0.5, 2),
            ("12 px reads levels 2 and 3", 12., 4),
            ("a huge radius stops at seven", 4000., MAX_LEVELS),
        ];
        for (name, frost, expected) in rows {
            assert_eq!(levels_for(frost), expected, "{name}");
        }
    }

    #[test]
    fn a_batch_captures_its_reach_inside_the_target() {
        // (name, backdrops, target, capture). Reach is bounds grown by frost (frosted has no depth).
        let rows = [
            (
                "one panel: bounds plus frost, origin on the level grid",
                vec![backdrop(100., 100., 200., 100., 10.)],
                [800, 600],
                Some(Capture {
                    origin: [80, 80],
                    size: [230, 130],
                    levels: 4,
                }),
            ),
            (
                "two panels: their union, the deepest frost",
                vec![
                    backdrop(100., 100., 100., 100., 0.),
                    backdrop(300., 250., 50., 50., 1.),
                ],
                [800, 600],
                Some(Capture {
                    origin: [100, 100],
                    size: [251, 201],
                    levels: 2,
                }),
            ),
            (
                "no frost: whole pixels only",
                vec![backdrop(10.5, 10.25, 20., 20., 0.)],
                [800, 600],
                Some(Capture {
                    origin: [10, 10],
                    size: [21, 21],
                    levels: 0,
                }),
            ),
            (
                "clipped to the target",
                vec![backdrop(-50., 550., 200., 100., 0.)],
                [800, 600],
                Some(Capture {
                    origin: [0, 550],
                    size: [150, 50],
                    levels: 0,
                }),
            ),
            (
                "off the target: nothing",
                vec![backdrop(900., 0., 50., 50., 0.)],
                [800, 600],
                None,
            ),
        ];
        for (name, backdrops, target, expected) in rows {
            assert_eq!(capture(&backdrops, target), expected, "{name}");
        }
    }

    #[test]
    fn pyramids_grow_in_granules_and_levels_halve() {
        // (name, captured size, pyramid size).
        let rows = [
            ("a small capture takes one granule", [10, 200], [128, 256]),
            ("a granule exactly", [128, 128], [128, 128]),
        ];
        for (name, size, expected) in rows {
            assert_eq!(pyramid_extent(size), expected, "{name}");
        }
        // (name, size, level, texels).
        let rows = [
            ("level 0 is the capture", 230, 0, 230),
            ("odd sizes round up", 230, 3, 29),
        ];
        for (name, size, level, expected) in rows {
            assert_eq!(level_extent(size, level), expected, "{name}");
        }
    }

    #[test]
    fn a_pyramid_is_reused_only_for_the_same_key() {
        // (name, key the pyramid was built from, this batch's key, capture again).
        let rows = [
            ("nothing built yet", None, Some(1), true),
            ("same content behind", Some(1), Some(1), false),
            ("content behind changed", Some(1), Some(2), true),
            ("content that can't be hashed", Some(1), None, true),
            ("never built, never hashed", None, None, true),
        ];
        for (name, built, key, expected) in rows {
            assert_eq!(needs_capture(built, key), expected, "{name}");
        }
    }
}
