// --- material prelude 1 --- //
//
// What a material shader can use. A material shader is WGSL that starts with the line `// material prelude 1` and
// defines `fn material(i: MaterialInput) -> vec4<f32>`: the colour (not premultiplied) of each pixel of the element.
// It is joined with this prelude and the stage (`material_stage.wgsl`) into one module. Names starting with
// `prelude_` are reserved. A change that breaks a shader written against this prelude is a new prelude version
// (`MATERIAL_PRELUDE_VERSION`).

struct MaterialInput {
    // Position in the element, logical pixels from its top left corner.
    local: vec2<f32>,
    // The element's size, logical pixels.
    size: vec2<f32>,
    // Signed distance to the element's rounded edge, logical pixels: negative inside.
    sdf: f32,
    // The direction the nearest edge faces (unit length).
    normal: vec2<f32>,
    // Seconds since the window opened, when the element was painted.
    time: f32,
    // Device pixels per logical pixel.
    scale: f32,
    // The material's parameters (`CustomMaterial::param`).
    params: array<vec4<f32>, 8>,
}

// Signed distance from `p` (relative to the centre) to a rounded rectangle of half size `half_size`.
fn sd_rounded_rect(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + r;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// `sd_rounded_rect` with continuous corners (`CornerShape::Continuous`): each corner a quarter of the superellipse
// |x|^4 + |y|^4 = a^4, reaching a = 1.528665 times `radius` along each edge (at most half the shorter side).
// First order, so exact on the edge and close to it within a few pixels of it.
fn sd_continuous_rect(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let a = min(radius * 1.528665, min(half_size.x, half_size.y));
    let c = abs(p) - half_size + a;
    let q = max(c, vec2<f32>(0.0));
    let q2 = q * q;
    let norm = sqrt(sqrt(dot(q2, q2)));
    let slope = length(q2 * q);
    let outside = (norm - a) * select(norm * norm * norm / slope, 1.0, slope < 1e-20);
    return outside + min(max(c.x, c.y), 0.0);
}

// What was drawn behind the element at `pos` (logical pixels in the element, as `MaterialInput.local`), blurred
// by `blur` logical pixels. Only what the material's reach covers was captured; reads beyond it are clamped.
fn backdrop(pos: vec2<f32>, blur: f32) -> vec3<f32> {
    let q = prelude_material.bounds.xy + pos * prelude_material.misc.z;
    let radius = blur * prelude_material.misc.z;
    if (radius < 0.5) {
        return prelude_pyramid_level(q, 0u);
    }
    let lod = clamp(log2(radius) - 0.9, 0.0, max(prelude_capture.max_lod - 1.0, 0.0));
    let level = u32(floor(lod));
    let next = min(level + 1u, u32(prelude_capture.max_lod));
    return mix(prelude_pyramid_level(q, level), prelude_pyramid_level(q, next), lod - floor(lod));
}

// --- prelude internals --- //

// One material instance. Every field is a vec4, so its layout is the same in WGSL, MSL and HLSL.
struct PreludeMaterial {
    // Viewport width and height in device pixels, premultiplied alpha (1) or not (0), the corner shape
    // (`CornerShape` as a number: 0 circular, 1 continuous).
    viewport: vec4<f32>,
    // Origin and size, device pixels.
    bounds: vec4<f32>,
    // The clip (content mask): origin and size, device pixels.
    clip: vec4<f32>,
    // Corner radii in device pixels: top left, top right, bottom right, bottom left.
    radii: vec4<f32>,
    // Opacity, time, scale, unused.
    misc: vec4<f32>,
    // The fallback colour (RGBA, not premultiplied).
    fallback: vec4<f32>,
    params: array<vec4<f32>, 8>,
}

// Where the backdrop pyramid sits in the frame: the built-in material's capture.
struct PreludeCapture {
    // Frame pixel of the pyramid's first texel.
    origin: vec2<f32>,
    // Texture size of level 0.
    size: vec2<f32>,
    // Captured texels at level 0; nothing past them is read.
    valid: vec2<f32>,
    // Levels built below level 0.
    max_lod: f32,
    pad: f32,
}

@group(0) @binding(0) var<uniform> prelude_material: PreludeMaterial;
@group(1) @binding(0) var prelude_pyramid: texture_2d<f32>;
@group(1) @binding(2) var<uniform> prelude_capture: PreludeCapture;

// One level of the pyramid at frame pixel `q`, filtered by hand (no sampler, so every backend reads it alike).
fn prelude_pyramid_level(q: vec2<f32>, level: u32) -> vec3<f32> {
    let scale = f32(1u << level);
    let valid = max(ceil(prelude_capture.valid / scale), vec2<f32>(1.0));
    let p = clamp((q - prelude_capture.origin) / scale, vec2<f32>(0.5), valid - 0.5) - 0.5;
    let base = floor(p);
    let f = p - base;
    let last = vec2<i32>(valid) - 1;
    let a = vec2<i32>(base);
    let b = min(a + 1, last);
    let top = mix(
        textureLoad(prelude_pyramid, a, i32(level)).rgb,
        textureLoad(prelude_pyramid, vec2<i32>(b.x, a.y), i32(level)).rgb,
        f.x,
    );
    let bottom = mix(
        textureLoad(prelude_pyramid, vec2<i32>(a.x, b.y), i32(level)).rgb,
        textureLoad(prelude_pyramid, b, i32(level)).rgb,
        f.x,
    );
    return mix(top, bottom, f.y);
}
