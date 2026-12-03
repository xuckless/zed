//! What the Direct3D 11 renderer decides about backdrop materials, as plain values: the GPU tier and where the
//! opaque pass stops. The captures and pyramid reuse are GPUI's `backdrop_plan` (patch 0156), shared with wgpu and
//! Metal. `directx_backdrop.rs` acts on these. Plain `gpui` and `std` only, so its rows run on any host
//! (`scripts/patch-test.sh`'s `windows-pure` crate).

use gpui::{GpuTier, PrimitiveBatch};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
