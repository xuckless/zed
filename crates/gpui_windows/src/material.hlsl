// Backdrop materials on Direct3D 11: glass and frost drawn from what is behind an element.
//
// Ported from the owner's glass shader (private) @ 8bba8d9 (`shader.ts`: mode 2 "build" and mode 0 "glass"); the
// Parallax owner's own code, contributed under Apache-2.0. Line for line the same maths as patch 0151's
// `shaders_material.wgsl`, so all renderers match one golden set (docs/material-goldens.md). Kept from the source: the
// rounded box with its analytic normal, the height profile across the bezel (circular arc to squircle by `soft`),
// Snell at the curved top and the flat back plus the air gap, per-channel dispersion, frost from the blur pyramid (a
// 4-tap tent on the two nearest levels, grain jittering the sample point), saturation, milk, stain, the dark rim, and
// the rim light (two glints, a hairline, Fresnel), and (patch 0158) the smooth union of up to 16 panes of a group
// (`field`: each instance draws the pixels it is nearest, so a group draws each pixel once) and the tap pulse as one
// glow per pane. Dropped: the shadow (GPUI's box shadows draw it), the pulse list, the held touch's breathing and the
// lamp, ink, wet and wear, the drawn shape, and layers 1+ (the scene orders backdrops). Changed as 0151 did:
// per-corner radii, lengths in device pixels, grain from an integer hash (pcg2d) instead of `fract(sin(..))`, the new
// `luminosity`, and 0158's morph (a shape on its way from another rect) and mask (how much of the material shows
// along a gradient). The Blur tier draws frost, tint, saturation, luminosity and glow only.
//
// Included at the end of shaders.hlsl, so it shares its structs, helpers and registers: t0/s0 hold the pyramid, t1
// the instances, b0/b1 the global and batch parameters. build.rs compiles `backdrop_material` and `backdrop_pyramid`.

struct BackdropMaterial {
    float4 shape;   // bezel, curve, depth, soft
    float4 optics;  // ior, dispersion, gap, frost
    float4 show;    // milk, stain, saturation, luminosity
    float4 surface; // grain, edge, shine, opacity
    Hsla tint;
    Hsla fallback;
    float4 glow;       // x, y (from the bounds' origin), radius, intensity
    float4 morph;      // the rect it morphs from: x, y (from the bounds' origin), width, height
    float4 morph_mask; // morph radius, morph progress, mask alpha at start, at end
    float4 mask;       // mask start x, y, end x, y (from the bounds' origin)
};

struct BackdropGroup {
    uint id;
    float merge;
    uint member;
    uint members;
    Bounds bounds;
};

// `PaintBackdrop`, 248 bytes.
struct Backdrop {
    uint order;
    uint tier_and_corner_shape; // the tier in the low half, the corner shape in the high half
    Bounds bounds;
    Bounds content_mask;
    Corners corner_radii;
    BackdropMaterial material;
    BackdropGroup group;
};

// Where the pyramid sits in the frame and how much of it holds the capture (0151's `BackdropCapture`). For the
// build it describes the level read.
cbuffer BackdropParams: register(b2) {
    float2 capture_origin; // frame pixel of the pyramid's first texel
    float2 capture_size;   // texture size of level 0 (the material) or of the level read (build)
    float2 capture_valid;  // captured texels at that level; nothing past them is read
    float capture_max_lod; // levels built below level 0
    float capture_pad;
};

StructuredBuffer<Backdrop> backdrops: register(t1);

static const uint BACKDROP_TIER_FULL = 2u;
// The light every pane shares (the source's default `lightDir`).
static const float2 BACKDROP_LIGHT = float2(-0.5, -0.86);
static const uint BACKDROP_MAX_GROUP_MEMBERS = 16u;
// How far the glow's colour spreads across the rim (the source's default `uSpectrum`).
static const float BACKDROP_GLOW_SPECTRUM = 0.4;

// A member's shape: its bounds as origin and size, and its radii, part of the way from the rect it morphs from.
struct BackdropShape {
    float4 bounds;
    float4 radii;
};

BackdropShape backdrop_shape(Backdrop b) {
    float4 bounds = float4(b.bounds.origin, b.bounds.size);
    float4 radii = float4(b.corner_radii.top_left, b.corner_radii.top_right, b.corner_radii.bottom_right,
        b.corner_radii.bottom_left);
    float t = saturate(b.material.morph_mask.y);
    float4 start = float4(bounds.xy + b.material.morph.xy, b.material.morph.zw);
    BackdropShape shape;
    shape.bounds = lerp(start, bounds, t);
    shape.radii = lerp(b.material.morph_mask.xxxx, radii, t);
    return shape;
}

/*
**
**              The blur pyramid
**
*/

// Covers the viewport: the captured texels of the level written.
float4 backdrop_pyramid_vertex(uint vertex_id: SV_VertexID): SV_Position {
    float2 unit_vertex = float2(float(vertex_id & 1u), 0.5 * float(vertex_id & 2u));
    return float4(unit_vertex * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}

float3 pyramid_build_tap(float2 p) {
    float2 clamped = clamp(p, 0.5, capture_valid - 0.5);
    return t_sprite.SampleLevel(s_sprite, clamped / capture_size, 0.0).rgb;
}

// Mode 2, build: one Dual Kawase downsample of the level above, read at its texel corners.
float4 backdrop_pyramid_fragment(float4 position: SV_Position): SV_Target {
    float2 centre = position.xy * 2.0;
    float3 c = pyramid_build_tap(centre) * 4.0;
    c += pyramid_build_tap(centre + float2(1.0, 1.0));
    c += pyramid_build_tap(centre - float2(1.0, 1.0));
    c += pyramid_build_tap(centre + float2(1.0, -1.0));
    c += pyramid_build_tap(centre + float2(-1.0, 1.0));
    return float4(c / 8.0, 1.0);
}

/*
**
**              The material
**
*/

// Integer hash of a pixel (pcg2d, Jarzynski and Olano, "Hash Functions for GPU Rendering", JCGT 2020): the same
// grain on every backend, where the source's `fract(sin(..))` depends on the GPU's sine.
float2 glass_grain(float2 p) {
    uint2 v = uint2(int2(floor(p))) * 1664525u + 1013904223u;
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> 16u);
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> 16u);
    return float2(v >> 8u) / 16777216.0;
}

// Rounded box: distance in x, unit gradient in yz. Analytic, so the normal costs nothing extra. A continuous corner
// (patch 0155, `corner_sdf` in shaders.hlsl) faces along its superellipse's gradient, q^3.
float3 glass_box(float2 p, float2 b, float radius, uint corner_shape) {
    float r = min(corner_extent(radius, corner_shape, b), min(b.x, b.y));
    float2 w = abs(p) - (b - r);
    float2 s = float2(p.x < 0.0 ? -1.0 : 1.0, p.y < 0.0 ? -1.0 : 1.0);
    float g = max(w.x, w.y);
    float2 q = max(w, 0.0);
    [branch] if (g > 0.0 && corner_shape == CORNER_SHAPE_CONTINUOUS && r > 0.0) {
        return float3(quarter_superellipse_sdf(q, float2(r, r)), s * normalize(q * q * q));
    }
    float l = length(q);
    if (g > 0.0) {
        return float3(l - r, s * q / l);
    }
    return float3(g - r, s * (w.x > w.y ? float2(1.0, 0.0) : float2(0.0, 1.0)));
}

// Snell at the curved top face, then at the flat back face, then straight through the air gap.
float2 glass_bend(float3 n, float ior, float thick, float gap) {
    float3 r1 = refract(float3(0.0, 0.0, -1.0), n, 1.0 / ior);
    float2 dir = r1.xy / max(-r1.z, 0.2);
    float2 off = dir * thick;
    float3 r2 = refract(r1, float3(0.0, 0.0, 1.0), ior);
    if (r2.z < 0.0) {
        dir = r2.xy / max(-r2.z, 0.2);
    }
    return off + dir * gap;
}

// One level of the pyramid at frame pixel `q`, never past what was captured.
float3 pyramid_level(float2 q, float level) {
    float scale = exp2(level);
    float2 valid = ceil(capture_valid / scale);
    float2 p = clamp((q - capture_origin) / scale, 0.5, valid - 0.5);
    return t_sprite.SampleLevel(s_sprite, p * scale / capture_size, level).rgb;
}

// Frost reads the pyramid: a 4-tap tent on one level.
float3 glass_tent(float2 q, float level) {
    float t = exp2(level) * 0.75;
    return (pyramid_level(q + t, level) + pyramid_level(q - t, level)
        + pyramid_level(q + float2(t, -t), level) + pyramid_level(q + float2(-t, t), level)) * 0.25;
}

// The backdrop at `q` through `blur` px of frost, trilinear between the two nearest levels. Grain nudges each
// pixel's sample point, which reads as a sanded surface and costs one hash.
float3 glass_back(float2 q, float blur, float grain, float2 px) {
    if (blur < 0.5) {
        return pyramid_level(q, 0.0);
    }
    float2 jittered = q + (glass_grain(px) - 0.5) * blur * grain * 0.8;
    float lod = clamp(log2(blur) - 0.9, 0.0, capture_max_lod - 1.0);
    float l = floor(lod);
    return lerp(glass_tent(jittered, l), glass_tent(jittered, l + 1.0), lod - l);
}

struct BackdropFragmentInput {
    float4 position: SV_Position;
    nointerpolation uint backdrop_id: TEXCOORD0;
    // The first member of its group and how many there are.
    nointerpolation uint first: TEXCOORD1;
    nointerpolation uint members: TEXCOORD2;
};

BackdropFragmentInput backdrop_material_vertex(uint vertex_id: SV_VertexID, uint instance_id: SV_InstanceID) {
    uint backdrop_id = batch_start_index + instance_id;
    Backdrop backdrop = backdrops[backdrop_id];
    // Its shape, grown by a pixel of edge and by how far the union of n members can bulge past the nearest: merge × ln n.
    BackdropShape shape = backdrop_shape(backdrop);
    float grow = backdrop.group.merge * log(float(max(backdrop.group.members, 1u))) + 1.0;
    Bounds area;
    area.origin = shape.bounds.xy - grow;
    area.size = shape.bounds.zw + 2.0 * grow;
    float2 unit_vertex = float2(float(vertex_id & 1u), 0.5 * float(vertex_id & 2u));
    ClippedVertex vertex = clip_to_mask(unit_vertex, area, backdrop.content_mask);

    BackdropFragmentInput output;
    output.position = to_device_position_impl(vertex.position);
    output.backdrop_id = backdrop_id;
    output.first = backdrop_id - backdrop.group.member;
    output.members = min(backdrop.group.members, BACKDROP_MAX_GROUP_MEMBERS);
    return output;
}

// Mode 0, glass, over the smooth union of a group's panes (one pane alone). Blur draws frost, tint, saturation,
// luminosity and glow; Full adds the bezel's refraction, dispersion, the dark rim and the rim light.
float4 backdrop_material_fragment(BackdropFragmentInput input): SV_Target {
    Backdrop backdrop = backdrops[input.backdrop_id];
    bool full = (backdrop.tier_and_corner_shape & 0xffffu) == BACKDROP_TIER_FULL;
    float2 p = input.position.xy;

    // The source's `field` in one pass: every member's distance, and a smooth union whose weights blend the
    // gradients (exact for this union) and the materials, so merged members share one surface and one finish. The
    // weights are kept relative to the nearest member so far and rescaled when a nearer one comes. A member's glow
    // lights the whole surface.
    float k_merge = max(backdrop.group.merge, 0.01);
    float dmin = 1e5;
    uint nearest = 0u;
    float sum = 0.0;
    float shown = 0.0;
    float bloom = 0.0;
    float2 g = float2(0.0, 0.0);
    BackdropMaterial m = (BackdropMaterial)0;
    float3 tint = float3(0.0, 0.0, 0.0);
    [loop] for (uint k = 0u; k < input.members; k++) {
        Backdrop member = backdrops[input.first + k];
        BackdropShape shape = backdrop_shape(member);
        float2 half_size = shape.bounds.zw * 0.5;
        float2 local = p - shape.bounds.xy - half_size;
        Corners radii;
        radii.top_left = shape.radii.x;
        radii.top_right = shape.radii.y;
        radii.bottom_right = shape.radii.z;
        radii.bottom_left = shape.radii.w;
        float3 dg = glass_box(local, half_size, pick_corner_radius(local, radii),
            member.tier_and_corner_shape >> 16u);
        float2 r = p - member.bounds.origin - member.material.glow.xy;
        float glow_radius = member.material.glow.z;
        bloom += member.material.glow.w * exp(-dot(r, r) / (2.0 * max(glow_radius * glow_radius, 1.0)));
        if (dg.x < dmin) {
            float rescale = exp(-(dmin - dg.x) / k_merge);
            sum *= rescale;
            g *= rescale;
            m.shape *= rescale;
            m.optics *= rescale;
            m.show *= rescale;
            m.surface *= rescale;
            tint *= rescale;
            shown *= rescale;
            dmin = dg.x;
            nearest = k;
        }
        float w = exp(-(dg.x - dmin) / k_merge);
        if (w < 1e-4) {
            continue;
        }
        sum += w;
        g += w * dg.yz;
        m.shape += w * member.material.shape;
        m.optics += w * member.material.optics;
        m.show += w * member.material.show;
        m.surface += w * member.material.surface;
        tint += w * hsla_to_rgba(member.material.tint).rgb;
        // The mask: how much of the material shows along its gradient.
        float4 ends = member.material.mask;
        float2 along = ends.zw - ends.xy;
        float at = saturate(dot(p - member.bounds.origin - ends.xy, along) / max(dot(along, along), 1e-4));
        shown += w * lerp(member.material.morph_mask.z, member.material.morph_mask.w, at);
    }
    // This instance draws only the pixels it is nearest (the first nearest on a tie), so a group draws each pixel
    // once.
    if (input.first + nearest != input.backdrop_id) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }
    m.shape /= sum;
    m.optics /= sum;
    m.show /= sum;
    m.surface /= sum;
    tint /= sum;
    shown /= sum;
    g /= max(length(g), 1e-4);
    float d = dmin - k_merge * log(sum);
    float cov = saturate(0.5 - d);
    if (cov <= 0.0) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }
    // The mask shrinks the frost with what shows, so its fade is a progressive blur.
    m.optics.w *= shown;
    m.surface.w *= shown;

    float s = max(-d, 0.0);
    float bz = max(m.shape.x, 1.0);
    float t = saturate(s / bz);
    float u = 1.0 - t;
    float2 o_r = float2(0.0, 0.0);
    float2 o_g = float2(0.0, 0.0);
    float2 o_b = float2(0.0, 0.0);
    float dim = 0.0;
    float add = 0.0;
    if (full) {
        // Height profile across the bezel, flat beyond it. A circular arc meets the flat top abruptly and bends light
        // across its whole width. A squircle, y = (1 - (1 - x)^4)^(1/4), stays nearly flat for most of the bezel and
        // turns only at the very edge, so the lensing reads as a thin line. That is the profile system glass uses.
        float soft = m.shape.w;
        float kk = max(m.shape.y, 1.002);
        float root = sqrt(kk * kk - u * u);
        float sq = pow(max(1.0 - u * u * u * u, 1e-4), 0.25);
        float hgt = bz * lerp(root - sqrt(kk * kk - 1.0), sq, soft);
        float2 tilt = g * lerp(u / root, min(u * u * u / (sq * sq * sq), 6.0), soft) * step(t, 0.9999);

        float3 n = normalize(float3(tilt, 1.0));
        float thick = hgt + m.shape.z;
        float ior = m.optics.x;
        float dispersion = m.optics.y;
        float gap = m.optics.z;
        o_g = glass_bend(n, ior, thick, gap);
        // Frost hides colour fringes, so a frosted pane bends all three channels together and samples once.
        bool split = dispersion > 0.0 && m.optics.w < 3.0;
        o_r = split ? glass_bend(n, ior - dispersion, thick, gap) : o_g;
        o_b = split ? glass_bend(n, ior + dispersion, thick, gap) : o_g;
        // The dark rim: a hairline hugging the edge and a faint falloff inside it, for separation on pale backdrops.
        dim = m.surface.y * (0.42 * exp(-s / 1.3) + 0.1 * exp(-s / (bz * 0.5 + 3.0)));

        // The same normal lights the rim: two glints, a hairline on the edge, and a little Fresnel.
        float2 ld = normalize(BACKDROP_LIGHT);
        float3 h1 = normalize(float3(ld * 0.55, 2.0));
        float3 h2 = normalize(float3(-ld * 0.55, 2.0));
        float gloss = 90.0 * max(1.0, bz / 24.0); // a wide dome turns slowly, so it needs a tighter glint
        float sp = pow(max(dot(n, h1), 0.0), gloss) + 0.25 * pow(max(dot(n, h2), 0.0), gloss);
        // A soft bezel trades the broad glint for a brighter hairline that is strongest facing the light and facing
        // away from it, and nearly gone on the sides between.
        float facing = dot(g, ld);
        float along = facing * facing;
        float line_light = (1.0 - smoothstep(0.0, lerp(1.8, 2.2, soft), s))
            * lerp(0.25 + 0.75 * along, 0.05 + 1.7 * along * along, soft);
        float rim = max(1.0 - n.z, 0.0);
        float fres = rim * rim * rim * 0.3;
        add = m.surface.z * (sp * lerp(0.9, 0.22, soft) + line_light * 0.55 + fres * lerp(1.0, 0.35, soft));
    }

    // Light inside the glass (the source's tap pulse): it blooms from the press point and leaves through the bezel,
    // the rim taking the most of it, red at its outer edge and blue at its inner.
    float3 rim_light = float3(pow(u, 2.0 - 0.9 * BACKDROP_GLOW_SPECTRUM), u * u, pow(u, 2.0 + 0.9 * BACKDROP_GLOW_SPECTRUM));
    float3 glow = bloom * (0.2 + 0.75 * rim_light);

    float blur = m.optics.w;
    float grain = m.surface.x;
    float3 c;
    if (o_r.x == o_b.x && o_r.y == o_b.y) {
        c = glass_back(p + o_g, blur, grain, p);
    } else {
        c = float3(glass_back(p + o_r, blur, grain, p).r, glass_back(p + o_g, blur, grain, p).g,
            glass_back(p + o_b, blur, grain, p).b);
    }

    // Finish: saturation, then the tint's brightness (an acrylic's luminosity), milk, stain and the dark rim.
    c = lerp(dot(c, GRAYSCALE_FACTORS).xxx, c, m.show.z);
    c = saturate(c + (dot(tint, GRAYSCALE_FACTORS) - dot(c, GRAYSCALE_FACTORS)) * m.show.w);
    c = lerp(c, tint, m.show.x) * (1.0 - dim);
    // Stained glass filters light.
    c = c * lerp(float3(1.0, 1.0, 1.0), tint, m.show.y * cov) + add + glow;
    // An SDR material: clamped here as an 8-bit target does, so a float (HDR) surface draws the same glass.
    return float4(saturate(c), cov * m.surface.w);
}
