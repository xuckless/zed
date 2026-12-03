// --- backdrop materials --- //

// Ported from the owner's glass shader (private) @ 8bba8d9 (`shader.ts`: the build and glass modes, `sdgBox`,
// `field`, `bend`, `hit` with its pulse and held-touch light, `tent`, `back`, `finish`; `engine.ts`: the pyramid);
// the Parallax owner's own code, contributed under Apache-2.0. Concatenated after `shaders.wgsl` and an instance
// transport (`shaders_material_storage.wgsl` or `shaders_material_webgl.wgsl`), so it reuses GPUI's globals, colour
// and clipping helpers.
//
// What changed from the source: a group's members are the panes of one `field` (at most 16, each drawn by its own
// instance, which keeps the pixels it is nearest), per-corner radii, a pane's shape can be on its way from another
// rect (`morph`), one glow per pane in place of the pulse list and held touch (its press motion drives it, without
// the breathing), a mask over how much of the material shows, lengths in device pixels, no shadow (GPUI draws box
// shadows), the pyramid is captured from the frame drawn so far rather than painted once, grain hashes the pixel
// with integers (`pcg2d`) so every backend draws the same grain, `luminosity` is new, and the plain mode is the
// blit of an indirect frame. Layers, ink, drawn shapes, water and damage are not ported.
//
// Lengths are device pixels, y down. A `PaintBackdrop` record (248 bytes; `material.rs` pins the layout) is read
// in rows of four words at these word offsets:
const BACKDROP_WORDS: u32 = 62u;
const ROW_HEAD: u32 = 0u; // order, tier and corner shape
const ROW_BOUNDS: u32 = 2u;
const ROW_CONTENT_MASK: u32 = 6u;
const ROW_RADII: u32 = 10u; // top left, top right, bottom right, bottom left
const ROW_SHAPE: u32 = 14u; // bezel, curve, depth, soft
const ROW_OPTICS: u32 = 18u; // ior, dispersion, gap, frost
const ROW_SHOW: u32 = 22u; // milk, stain, saturation, luminosity
const ROW_FINISH: u32 = 26u; // grain, edge, shine, opacity
const ROW_TINT: u32 = 30u; // hsla
const ROW_GLOW: u32 = 38u; // x, y (from the bounds' origin), radius, intensity
const ROW_MORPH: u32 = 42u; // the rect it morphs from: x, y (from the bounds' origin), width, height
const ROW_MORPH_MASK: u32 = 46u; // morph radius, morph progress, mask alpha at start, at end
const ROW_MASK: u32 = 50u; // mask start x, y, end x, y (from the bounds' origin)
const ROW_GROUP: u32 = 54u; // group id, merge, member, members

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
// How far the glow's colour spreads across the rim (the source's default `uSpectrum`).
const GLOW_SPECTRUM: f32 = 0.4;
const MAX_GROUP_MEMBERS: u32 = 16u;

// Four words of a record from an even word: both transports hand over the records as 16-byte texels
// (`backdrop_texel`), and a record starts on a texel or half way into one.
fn backdrop_words(instance: u32, row: u32) -> vec4<u32> {
    let word = instance * BACKDROP_WORDS + row;
    let a = backdrop_texel(word / 4u);
    if (word % 4u == 0u) {
        return a;
    }
    let b = backdrop_texel(word / 4u + 1u);
    return vec4<u32>(a.z, a.w, b.x, b.y);
}

fn backdrop_row(instance: u32, row: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(backdrop_words(instance, row));
}

// A member's shape: its bounds as origin and size, and its radii, part of the way from the rect it morphs from.
struct MemberShape {
    bounds: vec4<f32>,
    radii: vec4<f32>,
}

fn member_shape(instance: u32) -> MemberShape {
    let bounds = backdrop_row(instance, ROW_BOUNDS);
    let radii = backdrop_row(instance, ROW_RADII);
    let morph = backdrop_row(instance, ROW_MORPH);
    let morph_mask = backdrop_row(instance, ROW_MORPH_MASK);
    let t = clamp(morph_mask.y, 0.0, 1.0);
    let start = vec4<f32>(bounds.xy + morph.xy, morph.zw);
    return MemberShape(mix(start, bounds, t), mix(vec4<f32>(morph_mask.x), radii, t));
}

struct BackdropVarying {
    @builtin(position) position: vec4<f32>,
    // The first member of its group, how many there are, and this instance.
    @location(0) @interpolate(flat) group: vec3<u32>,
    @location(1) @interpolate(flat) merge: f32,
    @location(2) @interpolate(flat) tier: u32,
}

@vertex
fn vs_backdrop(@builtin(vertex_index) vertex_id: u32, @builtin(instance_index) instance_id: u32) -> BackdropVarying {
    let head = backdrop_words(instance_id, ROW_HEAD);
    let mask = backdrop_row(instance_id, ROW_CONTENT_MASK);
    let group = backdrop_words(instance_id, ROW_GROUP);
    let merge = bitcast<f32>(group.y);
    let shape = member_shape(instance_id);
    // Its shape, grown by a pixel of edge and by how far the union of n members can bulge past the nearest: merge × ln n.
    let grow = merge * log(f32(max(group.w, 1u))) + 1.0;
    let area = Bounds(shape.bounds.xy - grow, shape.bounds.zw + 2.0 * grow);
    let unit_vertex = vec2<f32>(f32(vertex_id & 1u), 0.5 * f32(vertex_id & 2u));
    let clipped = clip_to_mask(unit_vertex, area, Bounds(mask.xy, mask.zw));

    var out = BackdropVarying();
    out.position = to_device_position_impl(clipped.position);
    out.group = vec3<u32>(instance_id - group.z, min(group.w, MAX_GROUP_MEMBERS), instance_id);
    out.merge = merge;
    out.tier = head.y & 0xffffu;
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
    let first = input.group.x;
    let members = input.group.y;

    // The source's `field` in one pass: every member's distance, and a smooth union whose weights blend the
    // gradients (exact for this union) and the materials, so merged members share one surface and one finish. The
    // weights are kept relative to the nearest member so far and rescaled when a nearer one comes. A member's glow
    // lights the whole surface.
    let k_merge = max(input.merge, 0.01);
    var dmin = 1e5;
    var nearest = 0u;
    var sum = 0.0;
    var g = vec2<f32>(0.0);
    var shape_row = vec4<f32>(0.0);
    var optics = vec4<f32>(0.0);
    var show = vec4<f32>(0.0);
    var finish = vec4<f32>(0.0);
    var tint = vec3<f32>(0.0);
    var shown = 0.0;
    var bloom = 0.0;
    for (var k = 0u; k < members; k++) {
        let j = first + k;
        let shape = member_shape(j);
        let half_size = shape.bounds.zw * 0.5;
        let local = p - shape.bounds.xy - half_size;
        let radius = pick_corner_radius(local, Corners(shape.radii.x, shape.radii.y, shape.radii.z, shape.radii.w));
        let dg = sdg_box(local, half_size, radius, backdrop_words(j, ROW_HEAD).y >> 16u);
        let origin = backdrop_row(j, ROW_BOUNDS).xy;
        let glow = backdrop_row(j, ROW_GLOW);
        let r = p - origin - glow.xy;
        bloom += glow.w * exp(-dot(r, r) / (2.0 * max(glow.z * glow.z, 1.0)));
        if (dg.x < dmin) {
            let rescale = exp(-(dmin - dg.x) / k_merge);
            sum *= rescale;
            g *= rescale;
            shape_row *= rescale;
            optics *= rescale;
            show *= rescale;
            finish *= rescale;
            tint *= rescale;
            shown *= rescale;
            dmin = dg.x;
            nearest = k;
        }
        let w = exp(-(dg.x - dmin) / k_merge);
        if (w < 1e-4) {
            continue;
        }
        sum += w;
        g += w * dg.yz;
        shape_row += w * backdrop_row(j, ROW_SHAPE);
        optics += w * backdrop_row(j, ROW_OPTICS);
        show += w * backdrop_row(j, ROW_SHOW);
        finish += w * backdrop_row(j, ROW_FINISH);
        let hsla = backdrop_row(j, ROW_TINT);
        tint += w * hsla_to_rgba(Hsla(hsla.x, hsla.y, hsla.z, hsla.w)).rgb;
        // The mask: how much of the material shows along its gradient.
        let alphas = backdrop_row(j, ROW_MORPH_MASK).zw;
        let ends = backdrop_row(j, ROW_MASK);
        let along = ends.zw - ends.xy;
        let t = clamp(dot(p - origin - ends.xy, along) / max(dot(along, along), 1e-4), 0.0, 1.0);
        shown += w * mix(alphas.x, alphas.y, t);
    }
    // This instance draws only the pixels it is nearest (the first nearest on a tie), so a group draws each pixel
    // once.
    if (first + nearest != input.group.z) {
        return vec4<f32>(0.0);
    }
    shape_row /= sum;
    optics /= sum;
    show /= sum;
    finish /= sum;
    tint /= sum;
    shown /= sum;
    g /= max(length(g), 1e-4);
    let d = dmin - k_merge * log(sum);
    let cov = clamp(0.5 - d, 0.0, 1.0);
    if (cov <= 0.0) {
        return vec4<f32>(0.0);
    }

    let bezel = shape_row.x;
    let curve = shape_row.y;
    let depth = shape_row.z;
    let soft = shape_row.w;
    let ior = optics.x;
    let dispersion = optics.y;
    let gap = optics.z;
    // The mask shrinks the frost with what shows, so its fade is a progressive blur.
    let frost = optics.w * shown;
    let milk = show.x;
    let stain = show.y;
    let saturation = show.z;
    let luminosity = show.w;
    let grain = finish.x;
    let edge = finish.y;
    let shine = finish.z;
    let opacity = finish.w * shown;

    let s = max(-d, 0.0);
    let bz = max(bezel, 1.0);
    let t = clamp(s / bz, 0.0, 1.0);
    let u = 1.0 - t;
    var offset_r = vec2<f32>(0.0);
    var offset_g = vec2<f32>(0.0);
    var offset_b = vec2<f32>(0.0);
    var dim = 0.0;
    var add = vec3<f32>(0.0);
    if (input.tier == MATERIAL_TIER_FULL) {
        // Height profile across the bezel, flat beyond it. A circular arc meets the flat top abruptly and bends
        // light across its whole width. A squircle, y = (1 - (1 - x)^4)^(1/4), stays nearly flat for most of the
        // bezel and turns only at the very edge, so the lensing reads as a thin line.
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
    // Light inside the glass (the source's tap pulse): it blooms from the press point and leaves through the
    // bezel, the rim taking the most of it, red at its outer edge and blue at its inner.
    let rim_light = vec3<f32>(pow(u, 2.0 - 0.9 * GLOW_SPECTRUM), u * u, pow(u, 2.0 + 0.9 * GLOW_SPECTRUM));
    add += bloom * (0.2 + 0.75 * rim_light);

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
    // An SDR material: clamped here as an 8-bit target does, so a float (HDR) surface draws the same glass.
    return blend_color(vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0), cov * opacity);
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
