// --- material stage --- //
//
// The vertex and fragment entry points around a material shader's `fn material`: one rounded rectangle per draw,
// anti-aliased at its edge, clipped to its content mask, at its opacity. The same for every backend; naga
// translates it with the material for Metal and Direct3D.

struct PreludeVarying {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn prelude_vertex(@builtin(vertex_index) vertex_id: u32) -> PreludeVarying {
    let m = prelude_material;
    let unit = vec2<f32>(f32(vertex_id & 1u), f32((vertex_id >> 1u) & 1u));
    let device = m.bounds.xy + unit * m.bounds.zw;
    var out: PreludeVarying;
    out.position = vec4<f32>(device / m.viewport.xy * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    return out;
}

// The radius of the corner `p` (relative to the centre) is nearest to.
fn prelude_corner_radius(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    if (p.x < 0.0) {
        return select(radii.w, radii.x, p.y < 0.0);
    }
    return select(radii.z, radii.y, p.y < 0.0);
}

// The distance to the element's edge in its corner shape (`viewport.w`: 1 is continuous).
fn prelude_sdf(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    if (prelude_material.viewport.w == 1.0) {
        return sd_continuous_rect(p, half_size, radius);
    }
    return sd_rounded_rect(p, half_size, radius);
}

@fragment
fn prelude_fragment(input: PreludeVarying) -> @location(0) vec4<f32> {
    let m = prelude_material;
    let pixel = input.position.xy;
    let clip_min = m.clip.xy;
    let clip_max = m.clip.xy + m.clip.zw;
    if (any(pixel < clip_min) || any(pixel >= clip_max)) {
        discard;
    }
    let scale = m.misc.z;
    let half_size = m.bounds.zw * 0.5;
    let p = pixel - (m.bounds.xy + half_size);
    let radius = prelude_corner_radius(p, m.radii);
    let sdf = prelude_sdf(p, half_size, radius);
    let coverage = clamp(0.5 - sdf, 0.0, 1.0);
    if (coverage <= 0.0) {
        discard;
    }
    // The gradient of the distance, by finite differences across one device pixel.
    let dx = prelude_sdf(p + vec2<f32>(0.5, 0.0), half_size, radius)
        - prelude_sdf(p - vec2<f32>(0.5, 0.0), half_size, radius);
    let dy = prelude_sdf(p + vec2<f32>(0.0, 0.5), half_size, radius)
        - prelude_sdf(p - vec2<f32>(0.0, 0.5), half_size, radius);
    let gradient = vec2<f32>(dx, dy);
    let length_squared = dot(gradient, gradient);

    var i: MaterialInput;
    i.local = (pixel - m.bounds.xy) / scale;
    i.size = m.bounds.zw / scale;
    i.sdf = sdf / scale;
    i.normal = select(vec2<f32>(0.0), gradient * inverseSqrt(length_squared), length_squared > 0.0);
    i.time = m.misc.y;
    i.scale = scale;
    i.params = m.params;

    let color = material(i);
    let alpha = clamp(color.a, 0.0, 1.0) * coverage * m.misc.x;
    let multiplier = select(1.0, alpha, m.viewport.z != 0.0);
    return vec4<f32>(color.rgb * multiplier, alpha);
}
