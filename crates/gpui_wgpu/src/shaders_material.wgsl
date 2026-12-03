// --- backdrop materials --- //

// Ported from the owner's glass shader (private) @ 8bba8d9 (`shader.ts`: the build and glass modes, `sdgBox`,
// `bend`, `hit`, `tent`, `back`, `finish`; `engine.ts`: the pyramid); the Parallax owner's own code, contributed
// under Apache-2.0. Concatenated after `shaders.wgsl` and an instance transport (`shaders_material_storage.wgsl` or
// `shaders_material_webgl.wgsl`), so it reuses GPUI's globals, colour and clipping helpers.
//
// What changed from the source: one pane per instance (groups, layers, ink, shapes, water, damage, pulses and touch
// light are later work), per-corner radii, lengths in device pixels, no shadow (GPUI draws box shadows), the
// pyramid is captured from the frame drawn so far rather than painted once, grain hashes the pixel with integers
// (`pcg2d`) so every backend draws the same grain, `luminosity` is new, and the plain mode is the blit of an
// indirect frame.
//
// Lengths are device pixels, y down. The material's four rows are the source's pane rows, reordered:
//   shape   bezel, curve, depth, soft
//   optics  ior, dispersion, gap, frost
//   show    milk, stain, saturation, luminosity
//   finish  grain, edge, shine, opacity

struct MaterialRow {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

// `PaintBackdrop` as the scene holds it (152 bytes; `material.rs` pins the layout).
struct Backdrop {
    order: u32,
    // The tier in the low half, the corner shape in the high half.
    tier_shape: u32,
    bounds: Bounds,
    content_mask: Bounds,
    corner_radii: Corners,
    shape: MaterialRow,
    optics: MaterialRow,
    show: MaterialRow,
    finish: MaterialRow,
    tint: Hsla,
    fallback: Hsla,
}

// Where the pyramid sits in the frame and how much of it holds the capture. For the build mode it describes the
// level read.
struct BackdropCapture {
    // Frame pixel of the pyramid's first texel.
    origin: vec2<f32>,
    // Texture size of level 0 (the material) or of the level read (build).
    size: vec2<f32>,
    // Captured texels at that level; nothing past them is read.
    valid: vec2<f32>,
    // Levels built below level 0.
    max_lod: f32,
    pad: f32,
}

@group(2) @binding(0) var t_pyramid: texture_2d<f32>;
@group(2) @binding(1) var s_pyramid: sampler;
@group(2) @binding(2) var<uniform> capture: BackdropCapture;

const MATERIAL_TIER_FULL: u32 = 2u;
// The light every pane shares (the source's default `lightDir`).
const LIGHT_DIRECTION: vec2<f32> = vec2<f32>(-0.5, -0.86);
const LUMA: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

struct BackdropVarying {
    @builtin(position) position: vec4<f32>,
    // Centre and half size of the pane.
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) shape: vec4<f32>,
    @location(3) @interpolate(flat) optics: vec4<f32>,
    @location(4) @interpolate(flat) show: vec4<f32>,
    @location(5) @interpolate(flat) finish: vec4<f32>,
    @location(6) @interpolate(flat) tint: vec4<f32>,
    // The tier in the low half, the corner shape in the high half, as `Backdrop` holds them.
    @location(7) @interpolate(flat) tier_shape: u32,
}

fn row(r: MaterialRow) -> vec4<f32> {
    return vec4<f32>(r.x, r.y, r.z, r.w);
}

// Both transports hand over the records as 16-byte texels (`backdrop_texel`); a record is 38 words from word
// `instance_id * 38`, so it starts on a texel or half way into one.
fn load_backdrop(instance_id: u32) -> Backdrop {
    let first = instance_id * 38u;
    var texels: array<vec4<u32>, 11>;
    for (var i = 0u; i < 11u; i++) {
        texels[i] = backdrop_texel(first / 4u + i);
    }
    var w: array<u32, 38>;
    for (var n = 0u; n < 38u; n++) {
        let word = first % 4u + n;
        w[n] = texels[word / 4u][word % 4u];
    }
    var f: array<f32, 38>;
    for (var n = 0u; n < 38u; n++) {
        f[n] = bitcast<f32>(w[n]);
    }
    return Backdrop(
        w[0],
        w[1],
        Bounds(vec2<f32>(f[2], f[3]), vec2<f32>(f[4], f[5])),
        Bounds(vec2<f32>(f[6], f[7]), vec2<f32>(f[8], f[9])),
        Corners(f[10], f[11], f[12], f[13]),
        MaterialRow(f[14], f[15], f[16], f[17]),
        MaterialRow(f[18], f[19], f[20], f[21]),
        MaterialRow(f[22], f[23], f[24], f[25]),
        MaterialRow(f[26], f[27], f[28], f[29]),
        Hsla(f[30], f[31], f[32], f[33]),
        Hsla(f[34], f[35], f[36], f[37]),
    );
}

@vertex
fn vs_backdrop(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> BackdropVarying {
    let backdrop = load_backdrop(instance_id);
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let clipped = clip_to_mask(unit_vertex, backdrop.bounds, backdrop.content_mask);

    var out = BackdropVarying();
    out.position = to_device_position_impl(clipped.position);
    let half_size = backdrop.bounds.size * 0.5;
    out.rect = vec4<f32>(backdrop.bounds.origin + half_size, half_size);
    let r = backdrop.corner_radii;
    out.radii = vec4<f32>(r.top_left, r.top_right, r.bottom_right, r.bottom_left);
    out.shape = row(backdrop.shape);
    out.optics = row(backdrop.optics);
    out.show = row(backdrop.show);
    out.finish = row(backdrop.finish);
    out.tint = hsla_to_rgba(backdrop.tint);
    out.tier_shape = backdrop.tier_shape;
    return out;
}

// Rounded box: distance in x, unit gradient in yz. Analytic, so the normal costs nothing extra. A continuous corner
// (patch 0155, `corner_sdf` in shaders.wgsl) faces along its superellipse's gradient, q^3.
fn sdg_box(p: vec2<f32>, b: vec2<f32>, radius: f32, corner_shape: u32) -> vec3<f32> {
    let r = min(corner_extent(radius, corner_shape, b), min(b.x, b.y));
    let w = abs(p) - (b - r);
    let s = select(vec2<f32>(1.0), vec2<f32>(-1.0), p < vec2<f32>(0.0));
    let g = max(w.x, w.y);
    let q = max(w, vec2<f32>(0.0));
    if (g > 0.0 && corner_shape == CORNER_SHAPE_CONTINUOUS && r > 0.0) {
        return vec3<f32>(quarter_superellipse_sdf(q, vec2<f32>(r)), s * normalize(q * q * q));
    }
    let l = length(q);
    if (g > 0.0) {
        return vec3<f32>(l - r, s * q / l);
    }
    return vec3<f32>(g - r, s * select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), w.x > w.y));
}

// Snell at the curved top face, then at the flat back face, then straight through the air gap.
fn bend(n: vec3<f32>, ior: f32, thick: f32, gap: f32) -> vec2<f32> {
    let r1 = refract(vec3<f32>(0.0, 0.0, -1.0), n, 1.0 / ior);
    var dir = r1.xy / max(-r1.z, 0.2);
    let off = dir * thick;
    let r2 = refract(r1, vec3<f32>(0.0, 0.0, 1.0), ior);
    if (r2.z < 0.0) {
        dir = r2.xy / max(-r2.z, 0.2);
    }
    return off + dir * gap;
}

// Integer hash of a pixel (pcg2d, Jarzynski and Olano, "Hash Functions for GPU Rendering", JCGT 2020): the same
// grain on every backend, where the source's `fract(sin(..))` depends on the GPU's sine.
fn grain_noise(p: vec2<f32>) -> vec2<f32> {
    var v = vec2<u32>(vec2<i32>(floor(p))) * 1664525u + 1013904223u;
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> vec2<u32>(16u));
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> vec2<u32>(16u));
    return vec2<f32>(v >> vec2<u32>(8u)) / 16777216.0;
}

// One level of the pyramid at frame pixel `q`, never past what was captured.
fn pyramid_level(q: vec2<f32>, level: f32) -> vec3<f32> {
    let scale = exp2(level);
    let valid = ceil(capture.valid / scale);
    let p = clamp((q - capture.origin) / scale, vec2<f32>(0.5), valid - 0.5);
    return textureSampleLevel(t_pyramid, s_pyramid, p * scale / capture.size, level).rgb;
}

// Frost reads the pyramid: a 4-tap tent on the two nearest levels.
fn tent(q: vec2<f32>, level: f32) -> vec3<f32> {
    let t = exp2(level) * 0.75;
    return (pyramid_level(q + t, level) + pyramid_level(q - t, level)
        + pyramid_level(q + vec2<f32>(t, -t), level) + pyramid_level(q + vec2<f32>(-t, t), level)) * 0.25;
}

// Grain nudges each pixel's sample point, which reads as a sanded surface and costs one hash.
fn back(q: vec2<f32>, blur: f32, grain: f32, px: vec2<f32>) -> vec3<f32> {
    if (blur < 0.5) {
        return pyramid_level(q, 0.0);
    }
    let jittered = q + (grain_noise(px) - 0.5) * blur * grain * 0.8;
    let lod = clamp(log2(blur) - 0.9, 0.0, capture.max_lod - 1.0);
    let l = floor(lod);
    return mix(tent(jittered, l), tent(jittered, l + 1.0), lod - l);
}

@fragment
fn fs_backdrop(input: BackdropVarying) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    let local = p - input.rect.xy;
    let radius = pick_corner_radius(local, Corners(input.radii.x, input.radii.y, input.radii.z, input.radii.w));
    let dg = sdg_box(local, input.rect.zw, radius, input.tier_shape >> 16u);
    let d = dg.x;
    let g = dg.yz;
    let cov = clamp(0.5 - d, 0.0, 1.0);
    if (cov <= 0.0) {
        return vec4<f32>(0.0);
    }

    let bezel = input.shape.x;
    let curve = input.shape.y;
    let depth = input.shape.z;
    let soft = input.shape.w;
    let ior = input.optics.x;
    let dispersion = input.optics.y;
    let gap = input.optics.z;
    let frost = input.optics.w;
    let milk = input.show.x;
    let stain = input.show.y;
    let saturation = input.show.z;
    let luminosity = input.show.w;
    let grain = input.finish.x;
    let edge = input.finish.y;
    let shine = input.finish.z;
    let opacity = input.finish.w;
    let tint = input.tint.rgb;

    var offset_r = vec2<f32>(0.0);
    var offset_g = vec2<f32>(0.0);
    var offset_b = vec2<f32>(0.0);
    var dim = 0.0;
    var add = vec3<f32>(0.0);
    if ((input.tier_shape & 0xffffu) == MATERIAL_TIER_FULL) {
        // Height profile across the bezel, flat beyond it. A circular arc meets the flat top abruptly and bends
        // light across its whole width. A squircle, y = (1 - (1 - x)^4)^(1/4), stays nearly flat for most of the
        // bezel and turns only at the very edge, so the lensing reads as a thin line.
        let s = max(-d, 0.0);
        let bz = max(bezel, 1.0);
        let t = clamp(s / bz, 0.0, 1.0);
        let u = 1.0 - t;
        let kk = max(curve, 1.002);
        let root = sqrt(kk * kk - u * u);
        let sq = pow(max(1.0 - u * u * u * u, 1e-4), 0.25);
        let height = bz * mix(root - sqrt(kk * kk - 1.0), sq, soft);
        let tilt = g * mix(u / root, min(u * u * u / (sq * sq * sq), 6.0), soft) * step(t, 0.9999);

        let n = normalize(vec3<f32>(tilt, 1.0));
        let thick = height + depth;
        offset_g = bend(n, ior, thick, gap);
        // Frost hides colour fringes, so a frosted pane bends all three channels together and samples once.
        let split = dispersion > 0.0 && frost < 3.0;
        offset_r = select(offset_g, bend(n, ior - dispersion, thick, gap), split);
        offset_b = select(offset_g, bend(n, ior + dispersion, thick, gap), split);
        // The dark rim: a hairline hugging the edge and a faint falloff inside it, for separation on pale backdrops.
        dim = edge * (0.42 * exp(-s / 1.3) + 0.1 * exp(-s / (bz * 0.5 + 3.0)));

        // The same normal lights the rim: two glints, a hairline on the edge, and a little Fresnel.
        let ld = normalize(LIGHT_DIRECTION);
        let h1 = normalize(vec3<f32>(ld * 0.55, 2.0));
        let h2 = normalize(vec3<f32>(-ld * 0.55, 2.0));
        // A wide dome turns slowly, so it needs a tighter glint.
        let gloss = 90.0 * max(1.0, bz / 24.0);
        let sp = pow(max(dot(n, h1), 0.0), gloss) + 0.25 * pow(max(dot(n, h2), 0.0), gloss);
        // A soft bezel trades the broad glint for a brighter hairline that is strongest facing the light and
        // facing away from it, and nearly gone on the sides between.
        let facing = dot(g, ld);
        let along = facing * facing;
        let line = (1.0 - smoothstep(0.0, mix(1.8, 2.2, soft), s))
            * mix(0.25 + 0.75 * along, 0.05 + 1.7 * along * along, soft);
        let rim = max(1.0 - n.z, 0.0);
        let fresnel = rim * rim * rim * 0.3;
        add = vec3<f32>(shine * (sp * mix(0.9, 0.22, soft) + line * 0.55 + fresnel * mix(1.0, 0.35, soft)));
    }

    var c: vec3<f32>;
    if (all(offset_r == offset_b)) {
        c = back(p + offset_g, frost, grain, p);
    } else {
        c = vec3<f32>(
            back(p + offset_r, frost, grain, p).r,
            back(p + offset_g, frost, grain, p).g,
            back(p + offset_b, frost, grain, p).b,
        );
    }

    // finish: saturation, then the tint's brightness (an acrylic's luminosity), milk, stain and the dark rim.
    c = mix(vec3<f32>(dot(c, LUMA)), c, saturation);
    c = clamp(c + (dot(tint, LUMA) - dot(c, LUMA)) * luminosity, vec3<f32>(0.0), vec3<f32>(1.0));
    c = mix(c, tint, milk) * (1.0 - dim);
    // Stained glass filters light.
    c = c * mix(vec3<f32>(1.0), tint, stain * cov) + add;
    return blend_color(vec4<f32>(c, 1.0), cov * opacity);
}

// --- backdrop pyramid and indirect frame --- //

@vertex
fn vs_backdrop_fullscreen(@builtin(vertex_index) vertex_id: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vertex_id << 1u) & 2u), f32(vertex_id & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

// One step of the blur pyramid: a Dual Kawase downsample of the level above, read at its texel corners. `capture`
// describes the level read.
@fragment
fn fs_backdrop_build(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let centre = position.xy * 2.0;
    var c = build_tap(centre) * 4.0;
    c += build_tap(centre + vec2<f32>(1.0, 1.0));
    c += build_tap(centre - vec2<f32>(1.0, 1.0));
    c += build_tap(centre + vec2<f32>(1.0, -1.0));
    c += build_tap(centre + vec2<f32>(-1.0, 1.0));
    return vec4<f32>(c / 8.0, 1.0);
}

fn build_tap(p: vec2<f32>) -> vec3<f32> {
    let clamped = clamp(p, vec2<f32>(0.5), capture.valid - 0.5);
    return textureSampleLevel(t_pyramid, s_pyramid, clamped / capture.size, 0.0).rgb;
}

// The source's plain mode: the frame drawn off screen, one fetch per pixel, onto the window's surface.
@fragment
fn fs_backdrop_blit(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(t_pyramid, vec2<i32>(position.xy), 0);
}
