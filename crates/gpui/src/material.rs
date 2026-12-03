//! Backdrop materials: glass and frost drawn from what is behind an element.
//!
//! The parameter rows are ported from the owner's glass shader (private) @ 8bba8d9 (`engine.ts`'s `Pane` and
//! `pane()` defaults, `widgets.ts`'s `GLASS` house finish); the Parallax owner's own code, contributed under
//! Apache-2.0. The renderers draw them (one patch per backend); this module holds the data, the tier table that
//! picks how much of a material a window draws, and the primitive the scene hands to the renderers.
//!
//! Glow, morph, the blur mask and groups (patch 0158) port the source's pulses and held-touch light (`hit`), its
//! `uMorph` and its smooth union of panes (`field`, `uMerge`).

use crate::{
    Bounds, ContentMask, Corners, DrawOrder, Edges, Hsla, Pixels, Point, Primitive, Quad,
    ScaledPixels, hsla,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The glass material a renderer draws from what is behind an element: blur, refraction at a curved bezel, tint and
/// rim light.
///
/// Lengths are logical pixels; positions (`glow_*`, `morph_*`, `mask_*`) are from the element's top-left corner.
/// The fields are four rows of four (the order the shaders read them), two colours, then four more rows; build one
/// from [`BackdropMaterial::glass`], [`BackdropMaterial::clear`] or [`BackdropMaterial::frosted`] and
/// change fields with the setters of the same name.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub struct BackdropMaterial {
    // Row 0: the shape of the glass.
    /// Width of the curved edge. Set it to the radius for a lens.
    pub bezel: f32,
    /// 1 = hemispherical edge, larger = flatter. For a lens, radius of curvature = curve × bezel.
    pub curve: f32,
    /// Glass under the curved surface.
    pub depth: f32,
    /// Bezel profile. 0 = circular arc (bends light across the whole bezel), 1 = squircle (bends it in a thin line
    /// at the edge).
    pub soft: f32,
    // Row 1: optics.
    /// Index of refraction.
    pub ior: f32,
    /// Index spread between red and blue.
    pub dispersion: f32,
    /// Air between the glass and the backdrop. This is what makes a lens magnify.
    pub gap: f32,
    /// Blur radius of the surface finish.
    pub frost: f32,
    // Row 2: what shows through.
    /// How much of `tint` is mixed in.
    pub milk: f32,
    /// How strongly the glass filters light through `tint`. Overlapping stained glass multiplies.
    pub stain: f32,
    /// Saturation of what shows through. 1 leaves it alone, above 1 is the vivid look system glass has.
    pub saturation: f32,
    /// How much of the backdrop's brightness is replaced by `tint`'s (an acrylic's luminosity opacity). 0 keeps it.
    pub luminosity: f32,
    // Row 3: surface and light.
    /// Sanded surface: how far the blur's sample points jitter, in blur radii.
    pub grain: f32,
    /// Strength of the dark rim hugging the edge.
    pub edge: f32,
    /// Strength of the rim light.
    pub shine: f32,
    /// How much of the material shows: 1 all, 0 none. The element's opacity multiplies it when painted.
    pub opacity: f32,
    // Rows 4 and 5.
    /// The colour `milk`, `stain` and `luminosity` mix in.
    pub tint: Hsla,
    /// What the Solid tier draws instead ([`MaterialTier::Solid`]), and what a look gives for reduced transparency.
    pub fallback: Hsla,
    // Row 6: glow, light from within (the source's pulses and held touch). Its press motion drives it.
    /// Where the light enters, from the element's left edge.
    pub glow_x: f32,
    /// Where the light enters, from the element's top edge.
    pub glow_y: f32,
    /// How far the light spreads: the radius of its bloom.
    pub glow_radius: f32,
    /// How bright the light is: 0 none, 1 a firm tap. The rim takes the most of it.
    pub glow: f32,
    // Rows 7 and 8: morph, the shape grows out of another rect (a menu out of its button).
    /// Left of the rect the shape morphs from, from the element's left edge.
    pub morph_x: f32,
    /// Top of the rect the shape morphs from, from the element's top edge.
    pub morph_y: f32,
    /// Width of the rect the shape morphs from.
    pub morph_width: f32,
    /// Height of the rect the shape morphs from.
    pub morph_height: f32,
    /// Corner radius of the rect the shape morphs from.
    pub morph_radius: f32,
    /// Progress from the `morph_*` rect (0) to the element's own bounds and radii (1, the default).
    pub morph: f32,
    // Rows 8 and 9: the blur mask, a linear gradient over how much of the material shows (scroll edge effects).
    /// How much of the material shows at `mask_start_*`: 1 all, 0 none (the backdrop shows sharp).
    pub mask_start: f32,
    /// How much of the material shows at `mask_end_*`.
    pub mask_end: f32,
    /// Where the gradient starts, from the element's left edge.
    pub mask_start_x: f32,
    /// Where the gradient starts, from the element's top edge.
    pub mask_start_y: f32,
    /// Where the gradient ends, from the element's left edge.
    pub mask_end_x: f32,
    /// Where the gradient ends, from the element's top edge.
    pub mask_end_y: f32,
}

/// One `const fn` setter per field, so a look's material rows stay `const`. Add a row per new field.
macro_rules! setters {
    ($($field:ident: $ty:ty),* $(,)?) => {
        $(
            #[doc = concat!("Sets `", stringify!($field), "`.")]
            pub const fn $field(mut self, $field: $ty) -> Self {
                self.$field = $field;
                self
            }
        )*
    };
}

impl BackdropMaterial {
    /// Plain glass from `engine.ts`'s `pane()` defaults: a thick refracting bezel, no frost.
    const PANE: Self = Self {
        bezel: 20.,
        curve: 1.06,
        depth: 14.,
        soft: 0.,
        ior: 1.5,
        dispersion: 0.015,
        gap: 0.,
        frost: 0.,
        milk: 0.,
        stain: 0.,
        saturation: 1.,
        luminosity: 0.,
        grain: 0.3,
        edge: 0.,
        shine: 1.,
        opacity: 1.,
        tint: hsla(0., 0., 1., 1.),
        fallback: hsla(0., 0., 0.96, 0.92),
        glow_x: 0.,
        glow_y: 0.,
        glow_radius: 0.,
        glow: 0.,
        morph_x: 0.,
        morph_y: 0.,
        morph_width: 0.,
        morph_height: 0.,
        morph_radius: 0.,
        morph: 1.,
        mask_start: 1.,
        mask_end: 1.,
        mask_start_x: 0.,
        mask_start_y: 0.,
        mask_end_x: 0.,
        mask_end_y: 0.,
    };

    /// The house finish (`widgets.ts`'s `GLASS`): a thin squircle bezel over frosted, milky, vivid glass.
    pub const fn glass() -> Self {
        Self {
            bezel: 2.,
            depth: 10.,
            frost: 18.,
            milk: 0.24,
            saturation: 1.4,
            soft: 1.,
            edge: 0.45,
            shine: 0.9,
            dispersion: 0.,
            ..Self::PANE
        }
    }

    /// The house finish without frost or milk: the backdrop shows sharp, bent only at the edge.
    pub const fn clear() -> Self {
        Self::glass().frost(0.).milk(0.)
    }

    /// Blur only, as CSS `backdrop-filter: blur(radius)`: no bezel, no tint, no rim.
    pub const fn frosted(radius: f32) -> Self {
        Self {
            bezel: 0.,
            depth: 0.,
            dispersion: 0.,
            frost: radius,
            shine: 0.,
            ..Self::PANE
        }
    }

    setters! {
        bezel: f32, curve: f32, depth: f32, soft: f32,
        ior: f32, dispersion: f32, gap: f32, frost: f32,
        milk: f32, stain: f32, saturation: f32, luminosity: f32,
        grain: f32, edge: f32, shine: f32, opacity: f32,
        tint: Hsla, fallback: Hsla,
        glow_x: f32, glow_y: f32, glow_radius: f32, glow: f32,
        morph_x: f32, morph_y: f32, morph_width: f32, morph_height: f32,
        morph_radius: f32, morph: f32, mask_start: f32, mask_end: f32,
        mask_start_x: f32, mask_start_y: f32, mask_end_x: f32, mask_end_y: f32,
    }

    /// Light from within, entering at `at` (from the element's top-left corner) and spreading `radius`, at
    /// `intensity`. A press's motion drives it: see docs/material-glow.md for the source's tap and held-touch curves.
    pub const fn glow_at(self, at: Point<Pixels>, radius: Pixels, intensity: f32) -> Self {
        self.glow_x(at.x.0)
            .glow_y(at.y.0)
            .glow_radius(radius.0)
            .glow(intensity)
    }

    /// The shape at `progress` from `from` (a rect from the element's top-left corner, with one corner radius) to the
    /// element's own bounds and radii. Inside a backdrop group the moving shape merges with its neighbours.
    pub const fn morph_from(self, from: Bounds<Pixels>, radius: Pixels, progress: f32) -> Self {
        self.morph_x(from.origin.x.0)
            .morph_y(from.origin.y.0)
            .morph_width(from.size.width.0)
            .morph_height(from.size.height.0)
            .morph_radius(radius.0)
            .morph(progress)
    }

    /// A linear gradient over how much of the material shows, from `start_alpha` at `start` to `end_alpha` at `end`
    /// (both from the element's top-left corner): the blur fades out toward the sharp backdrop, as a scroll edge does
    /// under a bar. Frost shrinks with it, so the fade is a progressive blur.
    pub const fn mask(
        self,
        start: Point<Pixels>,
        end: Point<Pixels>,
        start_alpha: f32,
        end_alpha: f32,
    ) -> Self {
        self.mask_start_x(start.x.0)
            .mask_start_y(start.y.0)
            .mask_end_x(end.x.0)
            .mask_end_y(end.y.0)
            .mask_start(start_alpha)
            .mask_end(end_alpha)
    }

    /// How far outside its bounds the material reads the backdrop, in its own units: the blur radius plus the
    /// deepest bend (thickness and air gap). Renderers capture the bounds grown by this much.
    pub fn reach(&self) -> f32 {
        self.frost + self.depth + self.gap
    }

    /// The material with its lengths and positions in device pixels.
    pub(crate) fn scale(self, factor: f32) -> Self {
        Self {
            bezel: self.bezel * factor,
            depth: self.depth * factor,
            gap: self.gap * factor,
            frost: self.frost * factor,
            glow_x: self.glow_x * factor,
            glow_y: self.glow_y * factor,
            glow_radius: self.glow_radius * factor,
            morph_x: self.morph_x * factor,
            morph_y: self.morph_y * factor,
            morph_width: self.morph_width * factor,
            morph_height: self.morph_height * factor,
            morph_radius: self.morph_radius * factor,
            mask_start_x: self.mask_start_x * factor,
            mask_start_y: self.mask_start_y * factor,
            mask_end_x: self.mask_end_x * factor,
            mask_end_y: self.mask_end_y * factor,
            ..self
        }
    }
}

/// What an element draws behind its background, from what is behind it ([`crate::Styled::backdrop`]).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum Backdrop {
    /// The built-in glass material.
    Material(BackdropMaterial),
    /// A material drawn by the app's own shader ([`crate::App::register_material_shader`]).
    Custom(crate::CustomMaterial),
}

impl From<crate::CustomMaterial> for Backdrop {
    fn from(material: crate::CustomMaterial) -> Self {
        Backdrop::Custom(material)
    }
}

impl From<BackdropMaterial> for Backdrop {
    fn from(material: BackdropMaterial) -> Self {
        Backdrop::Material(material)
    }
}

/// The shape of an element's rounded corners.
///
/// Packed beside [`crate::BorderStyle`] in a quad's second word, so shaders read the border style from its low half.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(u16)]
pub enum CornerShape {
    /// Circular arcs, as CSS `border-radius`.
    #[default]
    Circular = 0,
    /// Continuous corners, as iOS draws them (SwiftUI's `.continuous`): each corner is a quarter superellipse
    /// (|x|^4 + |y|^4 = a^4) that reaches 1.528665 times the radius along each edge, at most half the shorter side,
    /// so an edge flows into its corner without the seam a circular arc leaves. Patch 0155.
    Continuous = 1,
}

/// How much of a backdrop material a window draws, lowest first.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
pub enum MaterialTier {
    /// The material's fallback colour, drawn as a plain quad.
    Solid = 0,
    /// Frost, tint, saturation and luminosity; no refraction or rim.
    Blur = 1,
    /// Everything the material has.
    Full = 2,
}

/// What the GPU a window renders with can draw of a backdrop material.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GpuTier {
    /// A renderer that draws no backdrops (yet), such as the test platform without a renderer.
    None,
    /// GL, WebGL2, software adapters, Direct3D below feature level 11_0.
    Low,
    /// Vulkan, Metal, Direct3D 12, WebGPU, Direct3D 11 at feature level 11_0 and up.
    High,
}

impl GpuTier {
    /// The highest material tier this GPU draws. One row per GPU tier.
    pub const fn material_ceiling(self) -> MaterialTier {
        match self {
            GpuTier::None => MaterialTier::Solid,
            GpuTier::Low => MaterialTier::Blur,
            GpuTier::High => MaterialTier::Full,
        }
    }
}

/// The material tier a window draws: the lowest of the ceilings its inputs set.
///
/// One ceiling per input; add a row for a new input. The scene adds one more per backdrop: one over a native view
/// draws Solid, since the view is composited beneath the window where no renderer can read it.
pub fn tier(
    gpu: GpuTier,
    reduce_transparency: bool,
    cap: MaterialTier,
    governor: MaterialTier,
) -> MaterialTier {
    let reduce_transparency_ceiling = match reduce_transparency {
        true => MaterialTier::Solid,
        false => MaterialTier::Full,
    };
    [
        gpu.material_ceiling(),
        reduce_transparency_ceiling,
        cap,
        governor,
    ]
    .into_iter()
    .fold(MaterialTier::Full, Ord::min)
}

/// Frames the governor averages before it judges: the owner's glass shader's rule (engine.ts), 45 frames.
pub const GOVERNOR_WINDOW: u32 = 45;
/// A window whose frames take longer than this on average on the GPU is slow: under about 42 frames a second,
/// as the owner's glass shader judges.
pub const GOVERNOR_BUDGET: Duration = Duration::from_millis(24);
/// A window whose frames average under this is good. Half the budget, so a tier that only just fits doesn't step
/// up and down by turns.
pub const GOVERNOR_GOOD: Duration = Duration::from_millis(12);
/// Good windows in a row before the first step back up; each step down doubles it, up to [`GOVERNOR_PATIENCE_MAX`].
const GOVERNOR_PATIENCE: u32 = 2;
/// The most good windows a step up ever waits for.
pub const GOVERNOR_PATIENCE_MAX: u32 = 64;

/// How a window of frames went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameVerdict {
    /// Over [`GOVERNOR_BUDGET`] on average.
    Slow,
    /// Between [`GOVERNOR_GOOD`] and the budget.
    Steady,
    /// Under [`GOVERNOR_GOOD`].
    Good,
}

impl FrameVerdict {
    /// The verdict on frames whose GPU time averages `mean`. One row per band, slowest first.
    pub fn of(mean: Duration) -> Self {
        [
            (GOVERNOR_BUDGET, FrameVerdict::Slow),
            (GOVERNOR_GOOD, FrameVerdict::Steady),
        ]
        .into_iter()
        .find(|(above, _)| mean > *above)
        .map_or(FrameVerdict::Good, |(_, verdict)| verdict)
    }
}

/// The frame-time governor's state between windows: the tier it allows, how many good windows a step up waits
/// for, and how many it has seen in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Governed {
    /// The highest tier it allows.
    pub ceiling: MaterialTier,
    /// Good windows in a row a step up needs.
    pub patience: u32,
    /// Good windows in a row so far.
    pub good: u32,
}

/// The governor's transition: `state × verdict → next`. Slow steps the ceiling down a tier (Full → Blur → Solid)
/// and doubles the patience; good counts towards a step back up; steady starts the count over.
pub fn govern(state: Governed, verdict: FrameVerdict) -> Governed {
    use MaterialTier::*;
    // The tiers below and above each ceiling, one row per tier.
    let (down, up) = match state.ceiling {
        Full => (Blur, Full),
        Blur => (Solid, Full),
        Solid => (Solid, Blur),
    };
    match verdict {
        FrameVerdict::Slow if down != state.ceiling => Governed {
            ceiling: down,
            patience: (state.patience * 2).min(GOVERNOR_PATIENCE_MAX),
            good: 0,
        },
        FrameVerdict::Slow | FrameVerdict::Steady => Governed { good: 0, ..state },
        FrameVerdict::Good if up == state.ceiling => Governed { good: 0, ..state },
        FrameVerdict::Good if state.good + 1 >= state.patience => Governed {
            ceiling: up,
            good: 0,
            ..state
        },
        FrameVerdict::Good => Governed {
            good: state.good + 1,
            ..state
        },
    }
}

/// Steps a window's material tier down while its GPU frames run over budget and back up once they run well again
/// (patch 0156): one more input of [`tier`]. It judges every [`GOVERNOR_WINDOW`] frames it is told of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaterialGovernor {
    state: Governed,
    frames: u32,
    total: Duration,
}

impl MaterialGovernor {
    /// A governor allowing everything.
    pub const fn new() -> Self {
        Self {
            state: Governed {
                ceiling: MaterialTier::Full,
                patience: GOVERNOR_PATIENCE,
                good: 0,
            },
            frames: 0,
            total: Duration::ZERO,
        }
    }

    /// The highest tier it allows now.
    pub fn ceiling(&self) -> MaterialTier {
        self.state.ceiling
    }

    /// Counts a frame that took `gpu_time` on the GPU; at the end of a window, judges it.
    pub fn record(&mut self, gpu_time: Duration) {
        self.frames += 1;
        self.total += gpu_time;
        if self.frames >= GOVERNOR_WINDOW {
            self.state = govern(self.state, FrameVerdict::of(self.total / self.frames));
            self.frames = 0;
            self.total = Duration::ZERO;
        }
    }
}

/// Backdrops painted inside one element that merge into one piece of glass ([`crate::Styled::backdrop_group`]): their
/// shapes join as one smooth-union field, so they flow together as they near, and they share one capture and one
/// draw. Inside a group, every member's glass is drawn beneath what the group's children paint after the first
/// member, as a glass container does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct BackdropGroup {
    /// The same for every member of a group, from its bounds and merge; 0 for a backdrop in no group.
    pub id: u32,
    /// How close members come before they flow together (the source's `uMerge`).
    pub merge: ScaledPixels,
    /// This backdrop's place among the members it merges with, in the scene's backdrops. The scene sets it when
    /// the frame is finished ([`number_group_members`]).
    pub member: u32,
    /// How many members it merges with, itself included: at most [`MAX_GROUP_MEMBERS`]. Set with `member`.
    pub members: u32,
    /// The group element's bounds. The group is ordered among the scene's primitives as if it covered them.
    pub bounds: Bounds<ScaledPixels>,
}

impl BackdropGroup {
    /// No group: the backdrop is drawn alone.
    pub const NONE: Self = Self {
        id: 0,
        merge: ScaledPixels(0.),
        member: 0,
        members: 1,
        bounds: Bounds {
            origin: Point {
                x: ScaledPixels(0.),
                y: ScaledPixels(0.),
            },
            size: crate::Size {
                width: ScaledPixels(0.),
                height: ScaledPixels(0.),
            },
        },
    };

    /// The group of an element at `bounds` whose members merge within `merge`. Its id hashes both, so a cached
    /// view replays its members into the same group.
    pub fn new(bounds: Bounds<ScaledPixels>, merge: ScaledPixels) -> Self {
        // FNV-1a over the five numbers; 0 is kept for "no group".
        let words = [
            bounds.origin.x.0,
            bounds.origin.y.0,
            bounds.size.width.0,
            bounds.size.height.0,
            merge.0,
        ];
        let id = words.iter().fold(0x811c_9dc5_u32, |hash, word| {
            (hash ^ word.to_bits()).wrapping_mul(0x0100_0193)
        });
        Self {
            id: id.max(1),
            merge,
            member: 0,
            members: 1,
            bounds,
        }
    }

    /// How far the merged surface bulges past its members: the smooth union of up to 16 panes lies within
    /// `merge * ln 16` (under 3 merges) of the nearest one.
    pub fn bulge(&self) -> ScaledPixels {
        match self.id {
            0 => ScaledPixels(0.),
            _ => ScaledPixels(self.merge.0 * 3.),
        }
    }
}

/// The most backdrops one smooth union merges (the source's `N`). A larger group merges in runs of this many.
pub const MAX_GROUP_MEMBERS: u32 = 16;

/// Numbers the members of each group in `backdrops` (sorted by draw order, then group): each learns its place in its
/// run of members and the run's length, so a shader finds the others beside it. A backdrop in no group is a run of
/// one.
pub fn number_group_members(backdrops: &mut [PaintBackdrop]) {
    let key = |backdrop: &PaintBackdrop| (backdrop.order, backdrop.group.id);
    let mut start = 0;
    while start < backdrops.len() {
        let run = match backdrops[start].group.id {
            0 => 1,
            _ => backdrops[start..]
                .iter()
                .take_while(|backdrop| key(backdrop) == key(&backdrops[start]))
                .count()
                .min(MAX_GROUP_MEMBERS as usize),
        };
        for (member, backdrop) in backdrops[start..start + run].iter_mut().enumerate() {
            backdrop.group.member = member as u32;
            backdrop.group.members = run as u32;
        }
        start += run;
    }
}

/// A backdrop material in the scene: the renderer draws `material` from what it drew before it in `bounds`.
///
/// The scene never holds a Solid one: it inserts that as its fallback quad.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct PaintBackdrop {
    /// The backdrop's position among the scene's other primitives.
    pub order: DrawOrder,
    /// How much of the material to draw: [`MaterialTier::Blur`] or [`MaterialTier::Full`].
    pub tier: MaterialTier,
    /// The shape of the corners.
    pub corner_shape: CornerShape,
    /// Where the material shows.
    pub bounds: Bounds<ScaledPixels>,
    /// The clip applied to it.
    pub content_mask: ContentMask<ScaledPixels>,
    /// The radii of its corners.
    pub corner_radii: Corners<ScaledPixels>,
    /// The material, lengths and positions in device pixels.
    pub material: BackdropMaterial,
    /// The group it merges with, or [`BackdropGroup::NONE`].
    pub group: BackdropGroup,
}

impl From<PaintBackdrop> for Primitive {
    fn from(backdrop: PaintBackdrop) -> Self {
        Primitive::Backdrop(backdrop)
    }
}

impl PaintBackdrop {
    /// The shape drawn: the bounds and radii, or on the way there from the material's `morph_*` rect.
    pub fn shape(&self) -> (Bounds<ScaledPixels>, Corners<ScaledPixels>) {
        let m = &self.material;
        let t = m.morph.clamp(0., 1.);
        if t >= 1. {
            return (self.bounds, self.corner_radii);
        }
        let lerp = |from: f32, to: f32| from + (to - from) * t;
        let origin = self.bounds.origin;
        let size = self.bounds.size;
        let bounds = Bounds::new(
            crate::point(
                ScaledPixels(lerp(origin.x.0 + m.morph_x, origin.x.0)),
                ScaledPixels(lerp(origin.y.0 + m.morph_y, origin.y.0)),
            ),
            crate::size(
                ScaledPixels(lerp(m.morph_width, size.width.0)),
                ScaledPixels(lerp(m.morph_height, size.height.0)),
            ),
        );
        let radius = |to: ScaledPixels| ScaledPixels(lerp(m.morph_radius, to.0));
        let r = self.corner_radii;
        let radii = Corners {
            top_left: radius(r.top_left),
            top_right: radius(r.top_right),
            bottom_right: radius(r.bottom_right),
            bottom_left: radius(r.bottom_left),
        };
        (bounds, radii)
    }

    /// The bounds the material reads from and draws over: its shape (with the rect it morphs from) grown by its
    /// reach, and by its group's bulge.
    pub fn reach_bounds(&self) -> Bounds<ScaledPixels> {
        let (shape, _) = self.shape();
        shape
            .union(&self.bounds)
            .dilate(ScaledPixels(self.material.reach() + self.group.bulge().0))
    }

    /// The bounds the scene orders it by: its reach, and for a group member the whole group's.
    pub(crate) fn order_bounds(&self) -> Bounds<ScaledPixels> {
        match self.group.id {
            0 => self.reach_bounds(),
            _ => self.reach_bounds().union(
                &self
                    .group
                    .bounds
                    .dilate(ScaledPixels(self.material.reach() + self.group.bulge().0)),
            ),
        }
    }

    /// The plain quad the Solid tier draws instead.
    pub(crate) fn fallback_quad(&self) -> Quad {
        let (bounds, corner_radii) = self.shape();
        Quad {
            order: self.order,
            bounds,
            content_mask: self.content_mask,
            background: self.material.fallback.opacity(self.material.opacity).into(),
            corner_radii,
            corner_shape: self.corner_shape,
            border_widths: Edges::default(),
            ..Quad::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, size};

    #[test]
    fn the_tier_is_the_lowest_ceiling() {
        use GpuTier as Gpu;
        use MaterialTier::*;
        // (name, GPU tier, reduce transparency, app cap) → tier. One row per rule of the table in docs/material.md.
        let rows = [
            ("a high GPU draws everything", Gpu::High, false, Full, Full),
            ("a low GPU draws blur", Gpu::Low, false, Full, Blur),
            ("no renderer draws solid", Gpu::None, false, Full, Solid),
            (
                "reduce transparency draws solid",
                Gpu::High,
                true,
                Full,
                Solid,
            ),
            (
                "reduce transparency on a low GPU",
                Gpu::Low,
                true,
                Full,
                Solid,
            ),
            (
                "the app's cap lowers a high GPU",
                Gpu::High,
                false,
                Blur,
                Blur,
            ),
            ("the app's cap to solid", Gpu::High, false, Solid, Solid),
            (
                "the app's cap never raises a low GPU",
                Gpu::Low,
                false,
                Full,
                Blur,
            ),
            (
                "a cap above the GPU changes nothing",
                Gpu::None,
                false,
                Blur,
                Solid,
            ),
        ];
        for (name, gpu, reduce_transparency, cap, expected) in rows {
            assert_eq!(
                tier(gpu, reduce_transparency, cap, Full),
                expected,
                "{name}"
            );
        }
        // (name, GPU tier, the governor's ceiling) → tier, with no cap and reduce transparency off.
        let governed = [
            ("the governor lowers a high GPU", Gpu::High, Blur, Blur),
            ("the governor down to solid", Gpu::High, Solid, Solid),
            ("the governor never raises a low GPU", Gpu::Low, Full, Blur),
        ];
        for (name, gpu, governor, expected) in governed {
            assert_eq!(tier(gpu, false, Full, governor), expected, "{name}");
        }
    }

    #[test]
    fn the_governor_steps_by_its_table() {
        use FrameVerdict::*;
        use MaterialTier::*;
        let at = |ceiling, patience, good| Governed {
            ceiling,
            patience,
            good,
        };
        // (name, state, verdict, next): one row per (state, verdict), rejected steps included.
        let rows = [
            (
                "slow steps full down to blur",
                at(Full, 2, 0),
                Slow,
                at(Blur, 4, 0),
            ),
            (
                "slow steps blur down to solid",
                at(Blur, 4, 1),
                Slow,
                at(Solid, 8, 0),
            ),
            (
                "slow at solid stays",
                at(Solid, 8, 3),
                Slow,
                at(Solid, 8, 0),
            ),
            (
                "patience stops doubling",
                at(Blur, 64, 0),
                Slow,
                at(Solid, 64, 0),
            ),
            (
                "steady keeps the tier, the count starts over",
                at(Blur, 4, 3),
                Steady,
                at(Blur, 4, 0),
            ),
            ("steady at full", at(Full, 2, 0), Steady, at(Full, 2, 0)),
            (
                "good counts towards a step up",
                at(Blur, 4, 2),
                Good,
                at(Blur, 4, 3),
            ),
            (
                "the last good window steps blur up",
                at(Blur, 4, 3),
                Good,
                at(Full, 4, 0),
            ),
            (
                "solid steps up to blur",
                at(Solid, 2, 1),
                Good,
                at(Blur, 2, 0),
            ),
            (
                "good at full has nothing to step up to",
                at(Full, 2, 1),
                Good,
                at(Full, 2, 0),
            ),
        ];
        for (name, state, verdict, expected) in rows {
            assert_eq!(govern(state, verdict), expected, "{name}");
        }
    }

    #[test]
    fn frames_are_judged_by_their_mean() {
        use FrameVerdict::*;
        let ms = Duration::from_millis;
        // (name, mean GPU time, verdict): one row per band and edge.
        let rows = [
            ("well within budget", ms(4), Good),
            ("at the good line", ms(12), Good),
            ("between good and the budget", ms(18), Steady),
            ("at the budget", ms(24), Steady),
            ("over the budget", ms(25), Slow),
        ];
        for (name, mean, expected) in rows {
            assert_eq!(FrameVerdict::of(mean), expected, "{name}");
        }
    }

    #[test]
    fn the_governor_judges_whole_windows() {
        use MaterialTier::*;
        let ms = Duration::from_millis;
        // (name, frames' GPU times in order, ceiling after them).
        let rows: [(&str, Vec<Duration>, MaterialTier); 4] = [
            (
                "a window not yet full changes nothing",
                vec![ms(40); 44],
                Full,
            ),
            ("a slow window steps down", vec![ms(40); 45], Blur),
            ("two slow windows step down twice", vec![ms(40); 90], Solid),
            (
                "four good windows after a slow one step back up",
                [vec![ms(40); 45], vec![ms(5); 180]].concat(),
                Full,
            ),
        ];
        for (name, frames, expected) in rows {
            let mut governor = MaterialGovernor::new();
            frames.into_iter().for_each(|time| governor.record(time));
            assert_eq!(governor.ceiling(), expected, "{name}");
        }
    }

    #[test]
    fn material_rows() {
        // (name, material, expected) for each constructor and the units the scene converts.
        let rows = [
            (
                "glass is the house finish",
                BackdropMaterial::glass(),
                [
                    2., 1.06, 10., 1., 1.5, 0., 0., 18., 0.24, 0., 1.4, 0., 0.3, 0.45, 0.9, 1.,
                ],
            ),
            (
                "clear drops frost and milk",
                BackdropMaterial::clear(),
                [
                    2., 1.06, 10., 1., 1.5, 0., 0., 0., 0., 0., 1.4, 0., 0.3, 0.45, 0.9, 1.,
                ],
            ),
            (
                "frosted only blurs",
                BackdropMaterial::frosted(12.),
                [
                    0., 1.06, 0., 0., 1.5, 0., 0., 12., 0., 0., 1., 0., 0.3, 0., 0., 1.,
                ],
            ),
            (
                "scale converts lengths only",
                BackdropMaterial::glass().gap(1.).scale(2.),
                [
                    4., 1.06, 20., 1., 1.5, 0., 2., 36., 0.24, 0., 1.4, 0., 0.3, 0.45, 0.9, 1.,
                ],
            ),
        ];
        for (name, material, expected) in rows {
            let m = material;
            let actual = [
                m.bezel,
                m.curve,
                m.depth,
                m.soft,
                m.ior,
                m.dispersion,
                m.gap,
                m.frost,
                m.milk,
                m.stain,
                m.saturation,
                m.luminosity,
                m.grain,
                m.edge,
                m.shine,
                m.opacity,
            ];
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn glow_morph_and_mask_rows() {
        use crate::{bounds as b, point as p, px, size as s};
        // (name, material, [glow x y radius intensity, morph x y w h radius progress, mask a0 a1 x0 y0 x1 y1]).
        let rows = [
            (
                "a material has no glow, no morph and no mask",
                BackdropMaterial::glass(),
                [
                    0., 0., 0., 0., 0., 0., 0., 0., 0., 1., 1., 1., 0., 0., 0., 0.,
                ],
            ),
            (
                "glow at a press point",
                BackdropMaterial::glass().glow_at(p(px(10.), px(20.)), px(46.), 0.8),
                [
                    10., 20., 46., 0.8, 0., 0., 0., 0., 0., 1., 1., 1., 0., 0., 0., 0.,
                ],
            ),
            (
                "morph from a rect",
                BackdropMaterial::glass().morph_from(
                    b(p(px(-5.), px(-6.)), s(px(30.), px(20.))),
                    px(10.),
                    0.25,
                ),
                [
                    0., 0., 0., 0., -5., -6., 30., 20., 10., 0.25, 1., 1., 0., 0., 0., 0.,
                ],
            ),
            (
                "a mask fading down a bar",
                BackdropMaterial::frosted(8.).mask(p(px(0.), px(0.)), p(px(0.), px(44.)), 1., 0.),
                [
                    0., 0., 0., 0., 0., 0., 0., 0., 0., 1., 1., 0., 0., 0., 0., 44.,
                ],
            ),
            (
                "scale converts positions, radii and lengths, not intensity, progress or alpha",
                BackdropMaterial::glass()
                    .glow_at(p(px(10.), px(20.)), px(46.), 0.8)
                    .morph_from(b(p(px(-5.), px(-6.)), s(px(30.), px(20.))), px(10.), 0.25)
                    .mask(p(px(1.), px(2.)), p(px(3.), px(4.)), 0.5, 0.)
                    .scale(2.),
                [
                    20., 40., 92., 0.8, -10., -12., 60., 40., 20., 0.25, 0.5, 0., 2., 4., 6., 8.,
                ],
            ),
        ];
        for (name, m, expected) in rows {
            let actual = [
                m.glow_x,
                m.glow_y,
                m.glow_radius,
                m.glow,
                m.morph_x,
                m.morph_y,
                m.morph_width,
                m.morph_height,
                m.morph_radius,
                m.morph,
                m.mask_start,
                m.mask_end,
                m.mask_start_x,
                m.mask_start_y,
                m.mask_end_x,
                m.mask_end_y,
            ];
            assert_eq!(actual, expected, "{name}");
        }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(w), ScaledPixels(h)),
        )
    }

    #[test]
    fn a_backdrop_reads_its_reach_around_its_shape() {
        // A 10 px pane at (50, 50) with frost 18 + depth 10 + gap 2 = reach 30.
        let pane = PaintBackdrop {
            order: 0,
            tier: MaterialTier::Full,
            corner_shape: CornerShape::Circular,
            bounds: rect(50., 50., 10., 10.),
            content_mask: ContentMask::default(),
            corner_radii: Corners::all(ScaledPixels(4.)),
            material: BackdropMaterial::glass().gap(2.),
            group: BackdropGroup::NONE,
        };
        let morphing = |progress: f32| PaintBackdrop {
            material: pane.material.morph_from(
                crate::bounds(
                    crate::point(crate::px(-40.), crate::px(0.)),
                    crate::size(crate::px(20.), crate::px(30.)),
                ),
                crate::px(10.),
                progress,
            ),
            ..pane
        };
        let grouped = PaintBackdrop {
            group: BackdropGroup::new(rect(0., 0., 200., 100.), ScaledPixels(4.)),
            ..pane
        };
        // (name, backdrop, its shape, its reach, the bounds the scene orders it by).
        let rows = [
            (
                "alone, the reach around the bounds",
                pane,
                (rect(50., 50., 10., 10.), 4.),
                rect(20., 20., 70., 70.),
                rect(20., 20., 70., 70.),
            ),
            (
                "at the start of a morph, the rect it grows from",
                morphing(0.),
                (rect(10., 50., 20., 30.), 10.),
                rect(-20., 20., 110., 90.),
                rect(-20., 20., 110., 90.),
            ),
            (
                "half way through a morph",
                morphing(0.5),
                (rect(30., 50., 15., 20.), 7.),
                rect(0., 20., 90., 80.),
                rect(0., 20., 90., 80.),
            ),
            (
                "a finished morph is its own shape",
                morphing(1.),
                (rect(50., 50., 10., 10.), 4.),
                rect(20., 20., 70., 70.),
                rect(20., 20., 70., 70.),
            ),
            (
                "a group member reaches its bulge further and is ordered over the group",
                grouped,
                (rect(50., 50., 10., 10.), 4.),
                rect(8., 8., 94., 94.),
                rect(-42., -42., 284., 184.),
            ),
        ];
        for (name, backdrop, (shape, radius), reach, order) in rows {
            assert_eq!(
                backdrop.shape(),
                (shape, Corners::all(ScaledPixels(radius))),
                "{name}"
            );
            assert_eq!(backdrop.reach_bounds(), reach, "{name}");
            assert_eq!(backdrop.order_bounds(), order, "{name}");
        }
    }

    #[test]
    fn group_members_are_numbered_in_runs() {
        let group = |id: u32| BackdropGroup {
            id,
            ..BackdropGroup::NONE
        };
        let backdrop = |order: u32, group: BackdropGroup| PaintBackdrop {
            order,
            tier: MaterialTier::Full,
            corner_shape: CornerShape::Circular,
            bounds: rect(0., 0., 10., 10.),
            content_mask: ContentMask::default(),
            corner_radii: Corners::default(),
            material: BackdropMaterial::glass(),
            group,
        };
        // (name, (order, group id) per backdrop, (member, members) per backdrop).
        let rows: &[(&str, &[(u32, u32)], &[(u32, u32)])] = &[
            ("alone", &[(1, 0), (1, 0)], &[(0, 1), (0, 1)]),
            (
                "a group of three",
                &[(1, 7), (1, 7), (1, 7)],
                &[(0, 3), (1, 3), (2, 3)],
            ),
            (
                "two groups and a pane between",
                &[(1, 5), (1, 5), (1, 9), (2, 0), (2, 9), (2, 9)],
                &[(0, 2), (1, 2), (0, 1), (0, 1), (0, 2), (1, 2)],
            ),
            (
                "a group past the cap merges in runs",
                &[(1, 3); 18],
                &[
                    (0, 16),
                    (1, 16),
                    (2, 16),
                    (3, 16),
                    (4, 16),
                    (5, 16),
                    (6, 16),
                    (7, 16),
                    (8, 16),
                    (9, 16),
                    (10, 16),
                    (11, 16),
                    (12, 16),
                    (13, 16),
                    (14, 16),
                    (15, 16),
                    (0, 2),
                    (1, 2),
                ],
            ),
        ];
        for (name, input, expected) in rows {
            let mut backdrops: Vec<_> = input
                .iter()
                .map(|&(order, id)| backdrop(order, group(id)))
                .collect();
            number_group_members(&mut backdrops);
            let numbered: Vec<_> = backdrops
                .iter()
                .map(|backdrop| (backdrop.group.member, backdrop.group.members))
                .collect();
            assert_eq!(numbered, *expected, "{name}");
        }
    }

    #[test]
    fn a_group_is_named_by_its_bounds_and_merge() {
        let a = BackdropGroup::new(rect(0., 0., 100., 40.), ScaledPixels(8.));
        let rows = [
            ("the same group again", a, true),
            (
                "another place",
                BackdropGroup::new(rect(0., 50., 100., 40.), ScaledPixels(8.)),
                false,
            ),
            (
                "another merge",
                BackdropGroup::new(rect(0., 0., 100., 40.), ScaledPixels(9.)),
                false,
            ),
            ("no group", BackdropGroup::NONE, false),
        ];
        assert_ne!(a.id, 0);
        for (name, other, same) in rows {
            assert_eq!(a.id == other.id, same, "{name}");
        }
        assert_eq!(a.bulge(), ScaledPixels(24.));
        assert_eq!(BackdropGroup::NONE.bulge(), ScaledPixels(0.));
    }

    #[test]
    fn the_gpu_layout_is_rows_of_four() {
        // Shaders read the material as ten vec4 rows and the primitive at these offsets; a new field moves both.
        assert_eq!(std::mem::size_of::<BackdropMaterial>(), 10 * 16);
        assert_eq!(std::mem::offset_of!(PaintBackdrop, bounds), 8);
        assert_eq!(std::mem::offset_of!(PaintBackdrop, material), 56);
        assert_eq!(std::mem::offset_of!(BackdropMaterial, glow_x), 6 * 16);
        assert_eq!(std::mem::offset_of!(BackdropMaterial, mask_start_x), 9 * 16);
        assert_eq!(std::mem::offset_of!(PaintBackdrop, group), 216);
        assert_eq!(std::mem::offset_of!(BackdropGroup, members), 12);
        assert_eq!(std::mem::size_of::<PaintBackdrop>(), 248);
    }

    /// A 20 px element with the house glass behind it, at an opacity.
    struct Glass(f32);

    impl crate::Render for Glass {
        fn render(
            &mut self,
            _: &mut crate::Window,
            _: &mut crate::Context<Self>,
        ) -> impl crate::IntoElement {
            use crate::{ParentElement as _, Styled as _};
            crate::div().child(
                crate::div()
                    .size(crate::px(20.))
                    .opacity(self.0)
                    .backdrop(BackdropMaterial::glass()),
            )
        }
    }

    /// Draws and presents a frame, as the platform's frame source does.
    fn draw(cx: &mut crate::TestAppContext, window: crate::WindowHandle<Glass>) {
        cx.test_window(window.into())
            .simulate_frame_request(crate::RequestFrameOptions {
                force_render: true,
                ..Default::default()
            });
    }

    #[crate::test]
    fn the_window_draws_backdrops_at_its_tier(cx: &mut crate::TestAppContext) {
        use GpuTier as Gpu;
        use MaterialTier::*;
        // (name, renderer's GPU tier, reduce transparency, app cap) → the tiers the frame's backdrops draw at; none
        // when they draw solid, as quads.
        let rows: &[(&str, GpuTier, bool, MaterialTier, &[MaterialTier])] = &[
            ("a high GPU draws glass", Gpu::High, false, Full, &[Full]),
            ("a low GPU draws blur", Gpu::Low, false, Full, &[Blur]),
            (
                "a renderer without backdrops draws quads",
                Gpu::None,
                false,
                Full,
                &[],
            ),
            (
                "reduce transparency draws quads",
                Gpu::High,
                true,
                Full,
                &[],
            ),
            (
                "the app's cap lowers the tier",
                Gpu::High,
                false,
                Blur,
                &[Blur],
            ),
            (
                "the app's cap to solid draws quads",
                Gpu::High,
                false,
                Solid,
                &[],
            ),
        ];
        for (name, gpu, reduce_transparency, cap, expected) in rows {
            let window = cx.add_window(|_, _| Glass(1.));
            cx.test_window(window.into()).set_gpu_tier(*gpu);
            cx.update(|cx| {
                cx.set_reduce_transparency(*reduce_transparency);
                cx.set_material_tier_cap(*cap);
            });
            draw(cx, window);
            let tiers: Vec<_> = cx
                .test_window(window.into())
                .backdrops()
                .iter()
                .map(|backdrop| backdrop.tier)
                .collect();
            assert_eq!(tiers, *expected, "{name}");
            let tier = window
                .update(cx, |_, window, _| window.material_tier())
                .unwrap();
            assert_eq!(tier, expected.first().copied().unwrap_or(Solid), "{name}");
        }
    }

    #[crate::test]
    fn the_window_steps_its_tier_by_its_gpu_frame_time(cx: &mut crate::TestAppContext) {
        use MaterialTier::*;
        let ms = Duration::from_millis;
        /// A window that draws no glass.
        struct Plain;
        impl crate::Render for Plain {
            fn render(
                &mut self,
                _: &mut crate::Window,
                _: &mut crate::Context<Self>,
            ) -> impl crate::IntoElement {
                crate::div()
            }
        }
        // (name, whether the window shows glass, the renderer's GPU time per frame, frames drawn, the tier after
        // them). A frame judges the one drawn before it, so the first judges nothing.
        let rows = [
            (
                "frames within budget keep the glass",
                true,
                Some(ms(5)),
                46,
                Full,
            ),
            (
                "a slow window of frames draws blur",
                true,
                Some(ms(40)),
                46,
                Blur,
            ),
            ("two slow windows draw solid", true, Some(ms(40)), 91, Solid),
            (
                "a renderer that can't time frames keeps the glass",
                true,
                None,
                90,
                Full,
            ),
            (
                "slow frames without glass don't judge it",
                false,
                Some(ms(40)),
                90,
                Full,
            ),
        ];
        for (name, glass, gpu_time, frames, expected) in rows {
            let window: crate::AnyWindowHandle = match glass {
                true => cx.add_window(|_, _| Glass(1.)).into(),
                false => cx.add_window(|_, _| Plain).into(),
            };
            cx.test_window(window).set_gpu_tier(GpuTier::High);
            cx.test_window(window).set_gpu_frame_time(gpu_time);
            // Every frame drawn and presented, unthrottled, as the display asks for them.
            for _ in 0..frames {
                cx.test_window(window)
                    .simulate_frame_request(crate::RequestFrameOptions {
                        force_render: true,
                        require_presentation: true,
                        ..Default::default()
                    });
            }
            let tier = window
                .update(cx, |_, window, _| window.material_tier())
                .unwrap();
            assert_eq!(tier, expected, "{name}");
        }
    }

    #[crate::test]
    fn a_painted_backdrop_is_in_device_pixels_at_the_element_opacity(
        cx: &mut crate::TestAppContext,
    ) {
        let window = cx.add_window(|_, _| Glass(0.5));
        cx.test_window(window.into()).set_gpu_tier(GpuTier::High);
        draw(cx, window);
        let scale = window
            .update(cx, |_, window, _| window.scale_factor())
            .unwrap();
        let backdrops = cx.test_window(window.into()).backdrops();
        let [backdrop] = backdrops.as_slice() else {
            panic!("one backdrop, got {backdrops:?}");
        };
        assert_eq!(backdrop.bounds.size.width, ScaledPixels(20. * scale));
        assert_eq!(
            backdrop.material,
            BackdropMaterial::glass().opacity(0.5).scale(scale)
        );
    }
}
