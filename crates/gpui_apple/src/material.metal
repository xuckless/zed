// Ported from the owner's glass shader (private) @ 8bba8d9 (shader.ts: sdgBox, field, bend, hit with its pulse
// light, tent, back, finish and the build mode); the Parallax owner's own code, contributed under Apache-2.0.
//
// The backdrop material: glass and frost drawn from what the renderer drew before it. Compiled together with
// shaders.metal (build.rs stitches the two into one library), so it uses that file's helpers and the generated
// scene.h types. Two stages:
//
//   backdrop_downsample   one Dual Kawase step of the blur pyramid: level i + 1 from level i. Runs once per backdrop
//                         batch, only for the levels the batch's widest frost reads.
//   backdrop_material     one backdrop: the owner's glass mode, scissored to its shape (grown by its group's bulge)
//                         by the vertex stage. A group's members are the panes of one smooth-union `field` (at most
//                         16); each instance draws the pixels it is nearest, so a group draws each pixel once.
//
// Lengths are device pixels: the scene scales a material's lengths before it reaches the renderer, so the owner's
// `uDpr` is 1 here and the constant widths of the rim (the hairline, the dark edge) are device pixels. The maths
// follows the wgpu port (patch 0151, shaders_material.wgsl) line for line, so both match the shared goldens: grain
// hashes the pixel with integers, `luminosity` (not in the source) shifts the brightness to the tint's.
// Patch 0158 adds the morph (a shape on its way from another rect), one glow per pane in place of the pulse list and
// held touch (its press motion drives it, without the breathing) and a mask over how much of the material shows.
// Dropped from the original: the shadow (GPUI draws box shadows), stain across overlapping panes, layers, the ink
// canvas, drawn shapes, water drops, damage and the lamp.

// What the shaders read of a `PaintBackdrop` (gpui's material.rs): 248 bytes, rows packed at 4-byte alignment as
// Rust lays them out. metal_backdrop.rs checks the size.
struct BackdropMaterialRows {
  packed_float4 shape;   // bezel, curve, depth, soft
  packed_float4 optics;  // ior, dispersion, gap, frost
  packed_float4 show;    // milk, stain, saturation, luminosity
  packed_float4 surface; // grain, edge, shine, opacity
  Hsla tint;
  Hsla fallback;
  packed_float4 glow;       // x, y (from the bounds' origin), radius, intensity
  packed_float4 morph;      // the rect it morphs from: x, y (from the bounds' origin), width, height
  packed_float4 morph_mask; // morph radius, morph progress, mask alpha at start, at end
  packed_float4 mask;       // mask start x, y, end x, y (from the bounds' origin)
};

struct BackdropGroup {
  uint id;
  float merge;
  uint member;
  uint members;
  Bounds_ScaledPixels bounds;
};

struct BackdropInstance {
  uint order;
  ushort tier;
  ushort corner_shape;
  Bounds_ScaledPixels bounds;
  ContentMask_ScaledPixels content_mask;
  Corners_ScaledPixels corner_radii;
  BackdropMaterialRows material;
  BackdropGroup group;
};

constant uint BACKDROP_MAX_GROUP_MEMBERS = 16;
// How far the glow's colour spreads across the rim (the source's default `uSpectrum`).
constant float BACKDROP_GLOW_SPECTRUM = .4;

// A member's shape: its bounds as origin and size, and its radii, part of the way from the rect it morphs from.
struct BackdropShape {
  float4 bounds;
  float4 radii;
};

BackdropShape backdrop_shape(BackdropInstance b) {
  float4 bounds = float4(b.bounds.origin.x, b.bounds.origin.y, b.bounds.size.width, b.bounds.size.height);
  float4 radii = float4(b.corner_radii.top_left, b.corner_radii.top_right, b.corner_radii.bottom_right,
                        b.corner_radii.bottom_left);
  float4 morph = float4(b.material.morph), morph_mask = float4(b.material.morph_mask);
  float t = clamp(morph_mask.y, 0., 1.);
  float4 start = float4(bounds.xy + morph.xy, morph.zw);
  return BackdropShape{mix(start, bounds, t), mix(float4(morph_mask.x), radii, t)};
}

// MaterialTier::Full; Blur draws frost and colour only.
constant ushort BACKDROP_TIER_FULL = 2;

struct BackdropFragmentInput {
  float4 position [[position]];
  uint backdrop_id [[flat]];
  // The first member of its group and how many there are.
  uint first [[flat]];
  uint members [[flat]];
};

constexpr sampler pyramid_sampler(filter::linear, mip_filter::linear, address::clamp_to_edge);

// A triangle that covers the viewport.
struct FullscreenVertex {
  float4 position [[position]];
};

vertex FullscreenVertex backdrop_fullscreen_vertex(uint vertex_id [[vertex_id]]) {
  float2 corner = float2(float((vertex_id << 1) & 2u), float(vertex_id & 2u));
  return FullscreenVertex{float4(corner * 2. - 1., 0., 1.)};
}

// shader.ts, mode 2: 4 × centre + 4 diagonal taps one source texel out, / 8, into the next level. The taps stay
// inside the captured part of the source level (`content`, in its texels), as the owner's clamp to edge does for a
// whole texture: beyond it the pyramid holds an older capture.
fragment float4 backdrop_downsample_fragment(
    FullscreenVertex input [[stage_in]],
    texture2d<float> source [[texture(BackdropInputIndex_Source)]],
    constant float2 *content [[buffer(BackdropInputIndex_Uniforms)]]) {
  float2 source_size = float2(source.get_width(), source.get_height());
  float2 uv = input.position.xy / (source_size * .5);
  float2 texel = 1. / source_size, lo = .5 * texel, hi = (*content - .5) * texel;
  float3 c = source.sample(pyramid_sampler, clamp(uv, lo, hi), level(0.)).rgb * 4.
      + source.sample(pyramid_sampler, clamp(uv + texel, lo, hi), level(0.)).rgb
      + source.sample(pyramid_sampler, clamp(uv - texel, lo, hi), level(0.)).rgb
      + source.sample(pyramid_sampler, clamp(uv + float2(texel.x, -texel.y), lo, hi), level(0.)).rgb
      + source.sample(pyramid_sampler, clamp(uv + float2(-texel.x, texel.y), lo, hi), level(0.)).rgb;
  return float4(c / 8., 1.);
}

vertex BackdropFragmentInput backdrop_material_vertex(
    uint vertex_id [[vertex_id]], uint backdrop_id [[instance_id]],
    constant BackdropInstance *backdrops [[buffer(BackdropInputIndex_Backdrops)]],
    constant Size_DevicePixels *viewport_size [[buffer(GlobalInputIndex_ViewportSize)]]) {
  BackdropInstance backdrop = backdrops[backdrop_id];
  // Its shape, grown by a pixel of edge and by how far the union of n members can bulge past the nearest: merge × ln n.
  BackdropShape shape = backdrop_shape(backdrop);
  float grow = backdrop.group.merge * log(float(max(backdrop.group.members, 1u))) + 1.;
  Bounds_ScaledPixels area;
  area.origin.x = shape.bounds.x - grow;
  area.origin.y = shape.bounds.y - grow;
  area.size.width = shape.bounds.z + 2. * grow;
  area.size.height = shape.bounds.w + 2. * grow;
  float2 unit_vertex = float2(float(vertex_id & 1u), 0.5 * float(vertex_id & 2u));
  ClippedVertex clipped = clip_to_mask(unit_vertex, area, backdrop.content_mask.bounds);
  return BackdropFragmentInput{to_device_position_impl(clipped.position, viewport_size), backdrop_id,
                               backdrop_id - backdrop.group.member,
                               min(backdrop.group.members, BACKDROP_MAX_GROUP_MEMBERS)};
}

// Rounded box: distance in x, unit gradient in yz. Analytic, so the normal costs nothing extra. A continuous corner
// (patch 0155, `corner_sdf` in shaders.metal) faces along its superellipse's gradient, q^3.
float3 backdrop_sdg_box(float2 p, float2 b, float radius, uint corner_shape) {
  float r = min(corner_extent(radius, corner_shape, b), min(b.x, b.y));
  float2 w = abs(p) - (b - r), s = float2(p.x < 0. ? -1. : 1., p.y < 0. ? -1. : 1.);
  float g = max(w.x, w.y);
  float2 q = max(w, 0.);
  if (g > 0. && corner_shape == CORNER_SHAPE_CONTINUOUS && r > 0.) {
    return float3(quarter_superellipse_sdf(q, float2(r)), s * normalize(q * q * q));
  }
  float l = length(q);
  if (g > 0.) return float3(l - r, s * q / l);
  return float3(g - r, s * (w.x > w.y ? float2(1., 0.) : float2(0., 1.)));
}

// Snell at the curved top face, then at the flat back face, then straight through the air gap.
float2 backdrop_bend(float3 n, float ior, float thick, float gap) {
  float3 r1 = refract(float3(0., 0., -1.), n, 1. / ior);
  float2 dir = r1.xy / max(-r1.z, .2);
  float2 off = dir * thick;
  float3 r2 = refract(r1, float3(0., 0., 1.), ior);
  if (r2.z < 0.) dir = r2.xy / max(-r2.z, .2);
  return off + dir * gap;
}

// Integer hash of a pixel (pcg2d, Jarzynski and Olano, "Hash Functions for GPU Rendering", JCGT 2020): the same grain
// on every backend, where the source's `fract(sin(..))` depends on the GPU's sine. As the wgpu port (patch 0151).
float2 backdrop_grain_noise(float2 p) {
  uint2 v = uint2(int2(floor(p))) * 1664525u + 1013904223u;
  v.x += v.y * 1664525u;
  v.y += v.x * 1664525u;
  v = v ^ (v >> 16u);
  v.x += v.y * 1664525u;
  v.y += v.x * 1664525u;
  v = v ^ (v >> 16u);
  return float2(v >> 8u) / 16777216.;
}

// One level of the pyramid at frame pixel `q`, never past what was captured.
float3 backdrop_level(texture2d<float> pyramid, constant BackdropUniforms *u, float2 q, float l) {
  float scale = exp2(l);
  float2 size = float2(u->size[0], u->size[1]);
  float2 valid = ceil(float2(u->content[0], u->content[1]) / scale);
  float2 p = clamp((q - float2(u->origin[0], u->origin[1])) / scale, float2(.5), valid - .5);
  return pyramid.sample(pyramid_sampler, p * scale / size, level(l)).rgb;
}

// Frost reads the pyramid: a 4-tap tent on one level.
float3 backdrop_tent(texture2d<float> pyramid, constant BackdropUniforms *u, float2 q, float l) {
  float t = exp2(l) * .75;
  return (backdrop_level(pyramid, u, q + t, l) + backdrop_level(pyramid, u, q - t, l)
        + backdrop_level(pyramid, u, q + float2(t, -t), l) + backdrop_level(pyramid, u, q + float2(-t, t), l)) * .25;
}

// The backdrop at frame pixel q, blurred by `blur` px: the two nearest levels, trilinear between. Grain nudges each
// pixel's sample point, which reads as a sanded surface and costs one hash.
float3 backdrop_back(texture2d<float> pyramid, constant BackdropUniforms *u, float2 q, float blur, float grain,
                     float2 px) {
  if (blur < .5) return backdrop_level(pyramid, u, q, 0.);
  float2 jittered = q + (backdrop_grain_noise(px) - .5) * blur * grain * .8;
  float lod = clamp(log2(blur) - .9, 0., u->max_lod - 1.), l = floor(lod);
  return mix(backdrop_tent(pyramid, u, jittered, l), backdrop_tent(pyramid, u, jittered, l + 1.), lod - l);
}

constant float3 BACKDROP_LUMA = float3(.2126, .7152, .0722);

fragment float4 backdrop_material_fragment(
    BackdropFragmentInput input [[stage_in]],
    constant BackdropInstance *backdrops [[buffer(BackdropInputIndex_Backdrops)]],
    constant BackdropUniforms *u [[buffer(BackdropInputIndex_Uniforms)]],
    texture2d<float> pyramid [[texture(BackdropInputIndex_Pyramid)]]) {
  BackdropInstance backdrop = backdrops[input.backdrop_id];
  float2 p = input.position.xy;

  // The source's `field` in one pass: every member's distance, and a smooth union whose weights blend the gradients
  // (exact for this union) and the materials, so merged members share one surface and one finish. The weights are
  // kept relative to the nearest member so far and rescaled when a nearer one comes. A member's glow lights the
  // whole surface.
  float k_merge = max(backdrop.group.merge, .01), dmin = 1e5, sum = 0., shown = 0., bloom = 0.;
  uint nearest = 0;
  float2 g = 0.;
  float4 shape_row = 0., optics = 0., show = 0., surface = 0.;
  float3 tint = 0.;
  for (uint k = 0; k < input.members; k++) {
    BackdropInstance member = backdrops[input.first + k];
    BackdropShape shape = backdrop_shape(member);
    float2 half_size = shape.bounds.zw * .5;
    float2 local = p - shape.bounds.xy - half_size;
    Corners_ScaledPixels radii = {shape.radii.x, shape.radii.y, shape.radii.z, shape.radii.w};
    float3 dg = backdrop_sdg_box(local, half_size, pick_corner_radius(local, radii), member.corner_shape);
    BackdropMaterialRows mm = member.material;
    float2 origin = float2(member.bounds.origin.x, member.bounds.origin.y);
    float4 glow = float4(mm.glow);
    float2 r = p - origin - glow.xy;
    bloom += glow.w * exp(-dot(r, r) / (2. * max(glow.z * glow.z, 1.)));
    if (dg.x < dmin) {
      float rescale = exp(-(dmin - dg.x) / k_merge);
      sum *= rescale;
      g *= rescale;
      shape_row *= rescale;
      optics *= rescale;
      show *= rescale;
      surface *= rescale;
      tint *= rescale;
      shown *= rescale;
      dmin = dg.x;
      nearest = k;
    }
    float w = exp(-(dg.x - dmin) / k_merge);
    if (w < 1e-4) continue;
    sum += w;
    g += w * dg.yz;
    shape_row += w * float4(mm.shape);
    optics += w * float4(mm.optics);
    show += w * float4(mm.show);
    surface += w * float4(mm.surface);
    tint += w * hsla_to_rgba(mm.tint).rgb;
    // The mask: how much of the material shows along its gradient.
    float4 ends = float4(mm.mask);
    float2 along = ends.zw - ends.xy;
    float t = clamp(dot(p - origin - ends.xy, along) / max(dot(along, along), 1e-4), 0., 1.);
    shown += w * mix(mm.morph_mask[2], mm.morph_mask[3], t);
  }
  // This instance draws only the pixels it is nearest (the first nearest on a tie), so a group draws each pixel once.
  if (input.first + nearest != input.backdrop_id) discard_fragment();
  shape_row /= sum;
  optics /= sum;
  show /= sum;
  surface /= sum;
  tint /= sum;
  shown /= sum;
  g /= max(length(g), 1e-4);
  float d = dmin - k_merge * log(sum);
  float cov = clamp(.5 - d, 0., 1.);
  if (cov <= 0.) discard_fragment();

  float bezel = shape_row.x, curve = shape_row.y, depth = shape_row.z, soft = shape_row.w;
  // The mask shrinks the frost with what shows, so its fade is a progressive blur.
  float ior = optics.x, dispersion = optics.y, gap = optics.z, frost = optics.w * shown;
  float milk = show.x, stain = show.y, saturation = show.z, luminosity = show.w;
  float grain = surface.x, edge = surface.y, shine = surface.z, opacity = surface.w * shown;

  float s = max(-d, 0.), bz = max(bezel, 1.), t = clamp(s / bz, 0., 1.), w = 1. - t;
  float2 o_r = 0., o_g = 0., o_b = 0.;
  float dim = 0.;
  float3 add = 0.;
  if (backdrop.tier == BACKDROP_TIER_FULL) {
    // Height profile across the bezel, flat beyond it. A circular arc meets the flat top abruptly and bends light
    // across its whole width. A squircle, y = (1 - (1 - x)^4)^(1/4), stays nearly flat for most of the bezel and
    // turns only at the very edge, so the lensing reads as a thin line.
    float kk = max(curve, 1.002);
    float root = sqrt(kk * kk - w * w), sq = pow(max(1. - w * w * w * w, 1e-4), .25);
    float hgt = bz * mix(root - sqrt(kk * kk - 1.), sq, soft);
    float2 tilt = g * mix(w / root, min(w * w * w / (sq * sq * sq), 6.), soft) * step(t, .9999);
    float3 n = normalize(float3(tilt, 1.));
    float thick = hgt + depth;
    o_g = backdrop_bend(n, ior, thick, gap);
    // Frost hides colour fringes, so a frosted pane bends all three channels together and samples once.
    bool split = dispersion > 0. && frost < 3.;
    o_r = split ? backdrop_bend(n, ior - dispersion, thick, gap) : o_g;
    o_b = split ? backdrop_bend(n, ior + dispersion, thick, gap) : o_g;
    // The dark rim: a hairline hugging the edge and a faint falloff inside it, for separation on pale backdrops.
    dim = edge * (.42 * exp(-s / 1.3) + .1 * exp(-s / (bz * .5 + 3.)));
    // The same normal lights the rim: two glints, a hairline on the edge, and a little Fresnel.
    float2 ld = normalize(float2(u->light[0], u->light[1]));
    float3 h1 = normalize(float3(ld * .55, 2.)), h2 = normalize(float3(-ld * .55, 2.));
    float gloss = 90. * max(1., bz / 24.); // a wide dome turns slowly, so it needs a tighter glint
    float sp = pow(max(dot(n, h1), 0.), gloss) + .25 * pow(max(dot(n, h2), 0.), gloss);
    // A soft bezel trades the broad glint for a brighter hairline, strongest facing the light and facing away
    // from it, and nearly gone on the sides between.
    float facing = dot(g, ld), along = facing * facing;
    float line = (1. - smoothstep(0., mix(1.8, 2.2, soft), s)) * mix(.25 + .75 * along, .05 + 1.7 * along * along, soft);
    float rim = max(1. - n.z, 0.), fresnel = rim * rim * rim * .3;
    add = float3(shine * (sp * mix(.9, .22, soft) + line * .55 + fresnel * mix(1., .35, soft)));
  }
  // Light inside the glass (the source's tap pulse): it blooms from the press point and leaves through the bezel,
  // the rim taking the most of it, red at its outer edge and blue at its inner.
  float3 rim_light = float3(pow(w, 2. - .9 * BACKDROP_GLOW_SPECTRUM), w * w, pow(w, 2. + .9 * BACKDROP_GLOW_SPECTRUM));
  add += bloom * (.2 + .75 * rim_light);

  float3 c;
  if (all(o_r == o_b)) {
    c = backdrop_back(pyramid, u, p + o_g, frost, grain, p);
  } else {
    c = float3(backdrop_back(pyramid, u, p + o_r, frost, grain, p).r,
               backdrop_back(pyramid, u, p + o_g, frost, grain, p).g,
               backdrop_back(pyramid, u, p + o_b, frost, grain, p).b);
  }
  // Finish: saturation, then the tint's brightness (an acrylic's luminosity), milk, stain and the dark rim.
  c = mix(float3(dot(c, BACKDROP_LUMA)), c, saturation);
  c = clamp(c + (dot(tint, BACKDROP_LUMA) - dot(c, BACKDROP_LUMA)) * luminosity, 0., 1.);
  c = mix(c, tint, milk) * (1. - dim);
  // Stained glass filters light.
  c = c * mix(float3(1.), tint, stain * cov) + add;
  // An SDR material: clamped here as an 8-bit target does, so a float (HDR) surface draws the same glass.
  return float4(saturate(c), cov * opacity);
}
