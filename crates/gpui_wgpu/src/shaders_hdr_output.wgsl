// High dynamic range output (patch 0161): decodes a frame drawn with GPUI's gamma-encoded colours for a surface that
// takes linear light (extended linear sRGB, scRGB). Everything else draws and blends encoded, as on SDR.

// Set when the surface blends premultiplied: the frame's colours are multiplied by alpha, so they are divided out
// before decoding and multiplied back after.
override premultiplied: bool = false;

@group(0) @binding(0) var encoded_frame: texture_2d<f32>;

// One triangle that covers the target.
@vertex
fn vs_hdr_output(@builtin(vertex_index) vertex_id: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vertex_id << 1u) & 2u), f32(vertex_id & 2u));
    return vec4<f32>(corner * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

// The sRGB decoding, continued past 1 and mirrored below 0 as extended sRGB is (IEC 61966-2-2).
fn extended_srgb_to_linear(encoded: vec3<f32>) -> vec3<f32> {
    let magnitude = abs(encoded);
    let higher = pow((magnitude + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4));
    let lower = magnitude / vec3<f32>(12.92);
    return sign(encoded) * select(higher, lower, magnitude < vec3<f32>(0.04045));
}

@fragment
fn fs_hdr_output(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let color = textureLoad(encoded_frame, vec2<i32>(position.xy), 0);
    if (premultiplied && color.a > 0.0) {
        return vec4<f32>(extended_srgb_to_linear(color.rgb / color.a) * color.a, color.a);
    }
    return vec4<f32>(extended_srgb_to_linear(color.rgb), color.a);
}
