// Ported from google/libultrahdr lib/src/gainmapmath.cpp and lib/src/jpegr.cpp @ 979c53728dd1bb8f6ca5d604aaa31d8880baaf12.
// Copyright 2022 The Android Open Source Project. Apache-2.0 OR MIT, see Parallax's third_party/libultrahdr/LICENSE.
//
// The transfer functions, gamut matrices, gain application and gain map sampling of libultrahdr, kept under their
// names (snake case) with their comments. Its look-up-table variants, YUV helpers and encoder-side maths are left
// out (see the ledger row in third_party/libultrahdr/PORTED.md).

/// Linear RGB, one value per channel.
pub(crate) type Color = [f32; 3];

// From gainmapmath.h: the reference white and peak luminances, in nits.
pub(crate) const K_SDR_WHITE_NITS: f32 = 203.0;
pub(crate) const K_HLG_MAX_NITS: f32 = 1000.0;
pub(crate) const K_PQ_MAX_NITS: f32 = 10000.0;

////////////////////////////////////////////////////////////////////////////////
// sRGB transformations

// See IEC 61966-2-1/Amd 1:2003, Equations F.5 and F.6.
pub(crate) fn srgb_inv_oetf(e_gamma: f32) -> f32 {
    if e_gamma <= 0.04045 {
        e_gamma / 12.92
    } else {
        ((e_gamma + 0.055) / 1.055).powf(2.4)
    }
}

// See IEC 61966-2-1/Amd 1:2003, Equations F.10 and F.11.
pub(crate) fn srgb_oetf(e: f32) -> f32 {
    const K_THRESHOLD: f32 = 0.0031308;
    const K_LOW_SLOPE: f32 = 12.92;
    const K_HIGH_OFFSET: f32 = 0.055;
    const K_POWER_EXPONENT: f32 = 1.0 / 2.4;
    if e <= K_THRESHOLD {
        return K_LOW_SLOPE * e;
    }
    (1.0 + K_HIGH_OFFSET) * e.powf(K_POWER_EXPONENT) - K_HIGH_OFFSET
}

////////////////////////////////////////////////////////////////////////////////
// BT.2100 transformations - according to ITU-R BT.2100-2

// See ITU-R BT.2100-2, Table 5, HLG Reference OOTF
const K_BT2100_R: f32 = 0.2627;
const K_BT2100_G: f32 = 0.677998;
const K_BT2100_B: f32 = 0.059302;

pub(crate) fn bt2100_luminance(e: Color) -> f32 {
    K_BT2100_R * e[0] + K_BT2100_G * e[1] + K_BT2100_B * e[2]
}

// See ITU-R BT.2100-2, Table 5, HLG Reference OETF.
const K_HLG_A: f32 = 0.17883277;
const K_HLG_B: f32 = 0.28466892;
const K_HLG_C: f32 = 0.55991073;

// See ITU-R BT.2100-2, Table 5, HLG Reference EOTF.
pub(crate) fn hlg_inv_oetf(e_gamma: f32) -> f32 {
    if e_gamma <= 0.5 {
        e_gamma.powf(2.0) / 3.0
    } else {
        (((e_gamma - K_HLG_C) / K_HLG_A).exp() + K_HLG_B) / 12.0
    }
}

// See ITU-R BT.2100-2, Table 5, Note 5f
// Gamma = 1.2 + 0.42 * log(kHlgMaxNits / 1000)
const K_OOTF_GAMMA: f32 = 1.2;

// See ITU-R BT.2100-2, Table 5, HLG Reference OOTF
pub(crate) fn hlg_ootf(e: Color, luminance: fn(Color) -> f32) -> Color {
    let y = luminance(e);
    let scale = y.powf(K_OOTF_GAMMA - 1.0);
    e.map(|channel| channel * scale)
}

// See ITU-R BT.2100-2, Table 4, Reference PQ OETF.
const K_PQ_M1: f32 = 2610.0 / 16384.0;
const K_PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
const K_PQ_C1: f32 = 3424.0 / 4096.0;
const K_PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
const K_PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;

pub(crate) fn pq_oetf(e: f32) -> f32 {
    if e <= 0.0 {
        return 0.0;
    }
    ((K_PQ_C1 + K_PQ_C2 * e.powf(K_PQ_M1)) / (1.0 + K_PQ_C3 * e.powf(K_PQ_M1))).powf(K_PQ_M2)
}

pub(crate) fn pq_inv_oetf(e_gamma: f32) -> f32 {
    let val = e_gamma.powf(1.0 / K_PQ_M2);
    ((val - K_PQ_C1).max(0.0) / (K_PQ_C2 - K_PQ_C3 * val)).powf(1.0 / K_PQ_M1)
}

////////////////////////////////////////////////////////////////////////////////
// Color conversions

pub(crate) const K_P3_TO_BT709: [f32; 9] = [
    1.22494, -0.22494, 0.0, -0.042057, 1.042057, 0.0, -0.019638, -0.078636, 1.098274,
];
pub(crate) const K_BT2100_TO_BT709: [f32; 9] = [
    1.660491, -0.587641, -0.07285, -0.124551, 1.1329, -0.008349, -0.018151, -0.100579, 1.11873,
];

pub(crate) fn convert_gamut(e: Color, coeffs: &[f32; 9]) -> Color {
    [
        coeffs[0] * e[0] + coeffs[1] * e[1] + coeffs[2] * e[2],
        coeffs[3] * e[0] + coeffs[4] * e[1] + coeffs[5] * e[2],
        coeffs[6] * e[0] + coeffs[7] * e[1] + coeffs[8] * e[2],
    ]
}

////////////////////////////////////////////////////////////////////////////////
// Gain map calculations

/// `uhdr_gainmap_metadata_ext_t`: the boosts in linear units (the XMP stores them as log2), one per channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GainMapMetadata {
    pub max_content_boost: [f32; 3],
    pub min_content_boost: [f32; 3],
    pub gamma: [f32; 3],
    pub offset_sdr: [f32; 3],
    pub offset_hdr: [f32; 3],
    pub hdr_capacity_min: f32,
    pub hdr_capacity_max: f32,
}

pub(crate) fn apply_gain(
    e: Color,
    mut gain: Color,
    metadata: &GainMapMetadata,
    gainmap_weight: f32,
) -> Color {
    let mut out = [0.0; 3];
    for c in 0..3 {
        if metadata.gamma[c] != 1.0 {
            gain[c] = gain[c].powf(1.0 / metadata.gamma[c]);
        }
        let log_boost = metadata.min_content_boost[c].log2() * (1.0 - gain[c])
            + metadata.max_content_boost[c].log2() * gain[c];
        let gain_factor = (log_boost * gainmap_weight).exp2();
        out[c] = ((e[c] + metadata.offset_sdr[c]) * gain_factor) - metadata.offset_hdr[c];
    }
    out
}

// From jpegr.cpp, applyGainMap: how much of the gain map a display with `max_display_boost` headroom shows.
pub(crate) fn gainmap_weight(max_display_boost: f32, metadata: &GainMapMetadata) -> f32 {
    let display_boost = max_display_boost.min(metadata.hdr_capacity_max);
    if display_boost != metadata.hdr_capacity_max {
        let gainmap_weight = (display_boost.log2() - metadata.hdr_capacity_min.log2())
            / (metadata.hdr_capacity_max.log2() - metadata.hdr_capacity_min.log2());
        // avoid extrapolating the gain map to fill the displayable range
        gainmap_weight.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn map_uint_to_float(map_uint: u8) -> f32 {
    map_uint as f32 / 255.0
}

fn pyth_distance(x_diff: f32, y_diff: f32) -> f32 {
    (x_diff.powf(2.0) + y_diff.powf(2.0)).sqrt()
}

/// sampleMap / sampleMap3Channel for a fractional `map_scale_factor`, over an RGB gain map (a single-channel map
/// is given with its value in all three). The factor is per axis, [x, y]: upstream takes one, which a map that
/// doesn't keep the image's aspect ratio would misplace along y.
pub(crate) fn sample_map(
    map: &image::RgbImage,
    map_scale_factor: [f32; 2],
    x: u32,
    y: u32,
) -> Color {
    let x_map = x as f32 / map_scale_factor[0];
    let y_map = y as f32 / map_scale_factor[1];

    let x_lower = (x_map.floor() as u32).min(map.width() - 1);
    let x_upper = (x_map.floor() as u32 + 1).min(map.width() - 1);
    let y_lower = (y_map.floor() as u32).min(map.height() - 1);
    let y_upper = (y_map.floor() as u32 + 1).min(map.height() - 1);

    // Use Shepard's method for inverse distance weighting. For more information:
    // en.wikipedia.org/wiki/Inverse_distance_weighting#Shepard's_method
    let e = |x: u32, y: u32| map.get_pixel(x, y).0.map(map_uint_to_float);

    let e1 = e(x_lower, y_lower);
    let e1_dist = pyth_distance(x_map - x_lower as f32, y_map - y_lower as f32);
    if e1_dist == 0.0 {
        return e1;
    }

    let e2 = e(x_lower, y_upper);
    let e2_dist = pyth_distance(x_map - x_lower as f32, y_map - y_upper as f32);
    if e2_dist == 0.0 {
        return e2;
    }

    let e3 = e(x_upper, y_lower);
    let e3_dist = pyth_distance(x_map - x_upper as f32, y_map - y_lower as f32);
    if e3_dist == 0.0 {
        return e3;
    }

    let e4 = e(x_upper, y_upper);
    let e4_dist = pyth_distance(x_map - x_upper as f32, y_map - y_upper as f32);
    if e4_dist == 0.0 {
        // As upstream: reachable only when x_upper was clamped onto x_lower, so e2 is the same texel as e4.
        return e2;
    }

    let e1_weight = 1.0 / e1_dist;
    let e2_weight = 1.0 / e2_dist;
    let e3_weight = 1.0 / e3_dist;
    let e4_weight = 1.0 / e4_dist;
    let total_weight = e1_weight + e2_weight + e3_weight + e4_weight;

    std::array::from_fn(|c| {
        e1[c] * (e1_weight / total_weight)
            + e2[c] * (e2_weight / total_weight)
            + e3[c] * (e3_weight / total_weight)
            + e4[c] * (e4_weight / total_weight)
    })
}
