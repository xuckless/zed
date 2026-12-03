//! Planning a frame's backdrop captures and keeping their blur pyramids (patch 0156), for the renderers: wgpu,
//! Metal and Direct3D 11 all capture the rects this plans and reuse pyramids by its keys. docs/material-cache.md.
//!
//! - Every element that reads the backdrop (a backdrop, a custom material whose shader reads it) is a reader: its
//!   drawn area grown by its reach, on screen.
//! - [`place`] groups readers into capture regions. A reader joins an earlier region when nothing was drawn under
//!   it since that region's capture and joining costs less than a capture of its own. So far-apart panes of one
//!   batch capture a rect each instead of their union, and a later batch over an unchanged backdrop reads an
//!   earlier batch's capture without splitting the pass again.
//! - A region's key hashes everything drawn under its rect before its capture. A [`PyramidCache`] hands back the
//!   pyramid that holds a key, whichever batch, place in the frame or frame built it.

use crate::{
    Bounds, DevicePixels, MaterialUniforms, PathCurve, PathPaint, PathTile, PrimitiveBatch,
    ScaledPixels, Scene, Size, TransformationMatrix, point, size,
};
use gpui_util::collections::FxHasher;
use smallvec::SmallVec;
use std::hash::Hasher as _;
use std::ops::Range;

/// Levels a pyramid has below level 0, at most (the owner's glass shader's `Math.min(7, …)`).
pub const MAX_LEVELS: u32 = 7;
/// Pyramid textures are sized in multiples of this, so every level is exactly half the one above.
pub const PYRAMID_GRANULE: u32 = 1 << MAX_LEVELS;

/// What a region costs beyond its area, in pixels' worth of capture: its copy and one draw per level.
pub const REGION_COST: f32 = 128. * 128.;
/// What one more pass split costs, in pixels' worth of capture: ending the pass and resuming it stores and reloads
/// the frame on a tiled GPU (docs/material-cache.md has the measurements behind both costs).
pub const SPLIT_COST: f32 = 512. * 512.;
/// The bytes of pyramids a window keeps beyond those its last frame drew from (LRU by bytes).
pub const PYRAMID_CACHE_BUDGET: u64 = 32 << 20;
/// The most spans [`merge_spans`] weighs pairwise (its search is cubic). A frame with more readers first joins
/// each batch's readers by their cell of a [`MERGE_GRID`] × [`MERGE_GRID`] grid over the frame, in one pass.
pub const MERGE_CAP: usize = 32;
/// Cells per side of the grid that buckets a frame's readers when there are more than [`MERGE_CAP`].
pub const MERGE_GRID: usize = 4;

/// A rectangle of whole device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PixelRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl PixelRect {
    fn bounds(self) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(self.x as f32), ScaledPixels(self.y as f32)),
            size(
                ScaledPixels(self.width as f32),
                ScaledPixels(self.height as f32),
            ),
        )
    }
}

/// The levels a blur radius (device pixels) reads: the shaders mix levels `floor(lod)` and `floor(lod) + 1`.
pub fn levels_for(frost: f32) -> u32 {
    match frost < 0.5 {
        true => 0,
        false => ((frost.log2() - 0.9).max(0.).floor() as u32 + 2).min(MAX_LEVELS),
    }
}

/// The pixels `reach` captures: clipped to the frame, the origin on the grid of the deepest level, so a pane moving
/// over a still backdrop builds the same pyramid. `None` when none of it is on screen.
pub fn capture_rect(
    reach: Bounds<ScaledPixels>,
    frame: Size<DevicePixels>,
    levels: u32,
) -> Option<PixelRect> {
    let grid = 1u32 << levels;
    let frame_width = frame.width.0.max(0) as f32;
    let frame_height = frame.height.0.max(0) as f32;
    let left = reach.origin.x.0.clamp(0., frame_width).floor() as u32;
    let top = reach.origin.y.0.clamp(0., frame_height).floor() as u32;
    let right = (reach.origin.x.0 + reach.size.width.0)
        .clamp(0., frame_width)
        .ceil() as u32;
    let bottom = (reach.origin.y.0 + reach.size.height.0)
        .clamp(0., frame_height)
        .ceil() as u32;
    let x = left / grid * grid;
    let y = top / grid * grid;
    (right > left && bottom > top).then_some(PixelRect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

/// A pyramid texture big enough for `rect`, in whole granules.
pub fn pyramid_extent(rect: PixelRect) -> (u32, u32) {
    (
        rect.width.next_multiple_of(PYRAMID_GRANULE),
        rect.height.next_multiple_of(PYRAMID_GRANULE),
    )
}

/// The size of level `level` of something `size` pixels at level 0.
pub fn level_extent(size: u32, level: u32) -> u32 {
    size.div_ceil(1 << level)
}

/// Whether `batch` reads what was drawn before it: backdrops, and custom materials whose shader calls `backdrop`
/// (patch 0154). Every such batch is a reading batch of the plan, numbered in drawing order.
pub fn reads(scene: &Scene, batch: &PrimitiveBatch) -> bool {
    match batch {
        PrimitiveBatch::Backdrops(_) => true,
        PrimitiveBatch::CustomMaterials { shader, .. } => scene
            .material_shaders
            .get(*shader)
            .is_some_and(|shader| shader.reads_backdrop),
        _ => false,
    }
}

/// Each element of a reading batch as (index in the batch, drawn area, reach, blur), device pixels. One arm per
/// kind [`reads`] names.
fn for_each_reader(
    scene: &Scene,
    batch: &PrimitiveBatch,
    mut f: impl FnMut(usize, Bounds<ScaledPixels>, f32, f32),
) {
    match batch {
        PrimitiveBatch::Backdrops(range) => {
            for (index, backdrop) in scene.backdrops[range.clone()].iter().enumerate() {
                let drawn = backdrop.bounds.intersect(&backdrop.content_mask.bounds);
                let material = &backdrop.material;
                f(index, drawn, material.reach(), material.frost);
            }
        }
        PrimitiveBatch::CustomMaterials { range, .. } => {
            for (index, material) in scene.custom_materials[range.clone()].iter().enumerate() {
                let drawn = material.bounds.intersect(&material.content_mask.bounds);
                f(
                    index,
                    drawn,
                    material.material.reach,
                    material.material.reach,
                );
            }
        }
        _ => {}
    }
}

/// Readers captured together while planning: what they read, the reading batch that captures them, and the latest
/// reading batch whose capture is the first to see something drawn under one of them (0 when nothing is).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    /// The union of their drawn areas grown by their reach, clipped to the frame.
    pub reach: Bounds<ScaledPixels>,
    /// The reading batch that captures them.
    pub batch: usize,
    /// Captures at reading batches below this missed something drawn under one of them.
    pub last_touch: usize,
}

/// What capturing `later` with `earlier` (`earlier.batch <= later.batch`) saves, in pixels' worth of capture, or
/// `None` when it costs more or `later` can't read `earlier`'s capture (something was drawn under it since).
/// Separately they cost both areas, one more [`REGION_COST`], and a [`SPLIT_COST`] when `later` is the only capture
/// of its batch (`later_splits`); together, the area of their union.
pub fn merge_saving(earlier: Span, later: Span, later_splits: bool) -> Option<f32> {
    let area = |bounds: Bounds<ScaledPixels>| bounds.size.width.0 * bounds.size.height.0;
    let readable = earlier.batch == later.batch || later.last_touch <= earlier.batch;
    let split = match earlier.batch != later.batch && later_splits {
        true => SPLIT_COST,
        false => 0.,
    };
    let saving = area(earlier.reach) + area(later.reach) + REGION_COST + split
        - area(earlier.reach.union(&later.reach));
    (readable && saving >= 0.).then_some(saving)
}

/// Groups `spans` (sorted by batch) into captures: merges the pair that saves the most ([`merge_saving`]), into
/// the earlier one, until no merge saves anything. Each of `members` names its span and follows the merges. The
/// spans stay sorted by batch. Returns the pairs it weighed: under [`MERGE_CAP`]³ / 2, since it leaves more spans
/// than [`MERGE_CAP`] as they are ([`BackdropPlan::plan`] buckets its readers so there rarely are).
pub fn merge_spans(spans: &mut Vec<Span>, members: &mut [usize]) -> usize {
    let mut weighed = 0;
    if spans.len() > MERGE_CAP {
        return weighed;
    }
    loop {
        // Sorted by batch, so a span is its batch's only one when neither neighbour shares its batch.
        let alone = |spans: &[Span], index: usize| {
            let shares =
                |other: Option<&Span>| other.is_some_and(|o| o.batch == spans[index].batch);
            !shares(index.checked_sub(1).and_then(|i| spans.get(i)))
                && !shares(spans.get(index + 1))
        };
        let mut best: Option<(f32, usize, usize)> = None;
        for earlier in 0..spans.len() {
            for later in earlier + 1..spans.len() {
                weighed += 1;
                let saving = merge_saving(spans[earlier], spans[later], alone(spans, later));
                if let Some(saving) = saving
                    && best.is_none_or(|(best, ..)| saving > best)
                {
                    best = Some((saving, earlier, later));
                }
            }
        }
        let Some((_, earlier, later)) = best else {
            return weighed;
        };
        let merged = spans.remove(later);
        let span = &mut spans[earlier];
        span.reach = span.reach.union(&merged.reach);
        span.last_touch = span.last_touch.max(merged.last_touch);
        for member in members.iter_mut() {
            *member = match (*member).cmp(&later) {
                std::cmp::Ordering::Less => *member,
                std::cmp::Ordering::Equal => earlier,
                std::cmp::Ordering::Greater => *member - 1,
            };
        }
    }
}

/// One capture of the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    /// The device pixels it copies.
    pub rect: PixelRect,
    /// The levels it builds: as deep as its widest frost reads.
    pub levels: u32,
    /// The reading batch it is captured at, just before that batch draws.
    pub batch: usize,
    /// What its rect holds when captured; `None` when that can't be known (a video surface under it), so it
    /// captures every frame.
    pub key: Option<u64>,
}

/// Elements of one reading batch, consecutive in it, that read one region: one draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// Index into [`BackdropPlan::regions`].
    pub region: usize,
    /// Indices into the batch's range: `elements.start` is the batch's first element plus this.
    pub elements: Range<usize>,
}

/// One reading batch of the frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadingBatch {
    /// The regions captured just before it draws: indices into [`BackdropPlan::regions`]. Empty for a batch that
    /// reads earlier captures only, which draws without splitting the pass.
    pub captures: Range<usize>,
    /// Its draws: indices into [`BackdropPlan::runs`]. Elements off screen are in none.
    pub runs: Range<usize>,
}

/// A reader while planning: which element, what it reads, and its span.
#[derive(Clone, Copy, Debug)]
struct Planned {
    reader: Span,
    element: usize,
    levels: u32,
}

/// A region's key while the frame is walked.
enum Keying {
    Hashing(FxHasher),
    /// Something under it isn't described by the scene's bytes.
    Unknown,
}

/// The paints, curves and tiles of one path, gathered to hash it; kept across frames.
type PathScratch = (Vec<PathPaint>, Vec<PathCurve>, Vec<PathTile>);

/// A frame's capture plan. Kept by a renderer across frames: planning allocates nothing once its vectors fit.
#[derive(Default)]
pub struct BackdropPlan {
    /// One per reading batch, in drawing order.
    pub batches: Vec<ReadingBatch>,
    /// The frame's captures, in the order they are taken.
    pub regions: Vec<Region>,
    /// The reading batches' draws.
    pub runs: Vec<Run>,
    readers: Vec<Planned>,
    spans: Vec<Span>,
    /// Each reader's span, then region.
    members: Vec<usize>,
    /// The pairs [`merge_spans`] weighed in the last plan: its work, bounded by [`MERGE_CAP`].
    weighed: usize,
    keys: Vec<Keying>,
    paths: PathScratch,
}

/// What a drawn primitive tells the plan.
enum Drawn<'a> {
    /// Pixels its bytes describe (in up to three parts).
    Bytes([&'a [u8]; 3]),
    /// Element `n` of the reading batch: its bytes, drawn from its region's pyramid.
    Reader(usize, &'a [u8]),
    /// Pixels the scene doesn't describe: a video surface.
    Unknown,
}

impl BackdropPlan {
    /// Plans `scene`'s captures in a frame of `frame` device pixels. `frame_key` holds whatever else decides the
    /// captured pixels (the clear colour, the alpha mode).
    pub fn plan(&mut self, scene: &Scene, frame: Size<DevicePixels>, frame_key: u64) {
        self.batches.clear();
        self.regions.clear();
        self.runs.clear();
        self.readers.clear();
        self.spans.clear();
        self.members.clear();
        self.keys.clear();
        self.weighed = 0;
        if scene.backdrops.is_empty() && scene.custom_materials.is_empty() {
            return;
        }
        let screen = PixelRect {
            x: 0,
            y: 0,
            width: frame.width.0.max(0) as u32,
            height: frame.height.0.max(0) as u32,
        }
        .bounds();

        // The readers, in drawing order.
        let mut reading = 0;
        for batch in scene.batches().filter(|batch| reads(scene, batch)) {
            for_each_reader(scene, &batch, |element, drawn, reach, blur| {
                let reach = drawn.dilate(ScaledPixels(reach)).intersect(&screen);
                if capture_rect(reach, frame, 0).is_some() {
                    self.readers.push(Planned {
                        reader: Span {
                            reach,
                            batch: reading,
                            last_touch: 0,
                        },
                        element,
                        levels: levels_for(blur),
                    });
                }
            });
            reading += 1;
        }
        self.batches.resize(reading, ReadingBatch::default());

        // What was drawn under each reader since which capture.
        let readers = &mut self.readers;
        walk(scene, screen, &mut self.paths, |seen_from, bounds, _| {
            // Readers are by batch: those drawn before `seen_from` captured already.
            let start = readers.partition_point(|planned| planned.reader.batch < seen_from);
            for planned in &mut readers[start..] {
                if planned.reader.reach.intersects(&bounds) {
                    planned.reader.last_touch = seen_from;
                }
            }
        });

        // Regions: each reader alone, then merged while merging saves; in order of capture. Past MERGE_CAP
        // readers, first each batch's readers whose centres share a cell of a MERGE_GRID² grid join, in one pass.
        let bucketed = self.readers.len() > MERGE_CAP;
        let mut cells = [usize::MAX; MERGE_GRID * MERGE_GRID];
        let cell_of = |at: f32, extent: f32| {
            (at / extent.max(1.) * MERGE_GRID as f32).clamp(0., MERGE_GRID as f32 - 1.) as usize
        };
        for planned in &self.readers {
            let span = planned.reader;
            if self
                .spans
                .last()
                .is_some_and(|last| last.batch != span.batch)
            {
                cells = [usize::MAX; MERGE_GRID * MERGE_GRID];
            }
            let centre = span.reach.center();
            let cell = &mut cells[cell_of(centre.y.0, screen.size.height.0) * MERGE_GRID
                + cell_of(centre.x.0, screen.size.width.0)];
            match self.spans.get_mut(*cell) {
                Some(joined) if bucketed => {
                    joined.reach = joined.reach.union(&span.reach);
                    joined.last_touch = joined.last_touch.max(span.last_touch);
                    self.members.push(*cell);
                }
                _ => {
                    *cell = self.spans.len();
                    self.members.push(self.spans.len());
                    self.spans.push(span);
                }
            }
        }
        self.weighed = merge_spans(&mut self.spans, &mut self.members);
        self.regions.extend(self.spans.iter().map(|span| Region {
            rect: PixelRect::default(),
            levels: 0,
            batch: span.batch,
            key: None,
        }));
        for (planned, &region) in self.readers.iter().zip(&self.members) {
            let levels = &mut self.regions[region].levels;
            *levels = (*levels).max(planned.levels);
        }
        for (region, span) in self.regions.iter_mut().zip(&self.spans) {
            // Every reader's reach is on screen, so their union is.
            region.rect = capture_rect(span.reach, frame, region.levels).unwrap_or_default();
            let mut hasher = FxHasher::default();
            for word in [
                region.rect.x,
                region.rect.y,
                region.rect.width,
                region.rect.height,
            ] {
                hasher.write_u32(word);
            }
            hasher.write_u64(frame_key);
            self.keys.push(Keying::Hashing(hasher));
        }

        // Each region's key: everything drawn under it before its capture, a reader by its bytes and its own
        // region's key (glass over glass shows the glass under it).
        let (regions, keys) = (&mut self.regions, &mut self.keys);
        let (readers, members) = (&self.readers, &self.members);
        let mut finished = 0;
        walk(
            scene,
            screen,
            &mut self.paths,
            |seen_from, bounds, drawn| {
                // Regions captured before this primitive are final.
                while finished < regions.len() && regions[finished].batch < seen_from {
                    regions[finished].key = match &keys[finished] {
                        Keying::Hashing(hasher) => Some(hasher.finish()),
                        Keying::Unknown => None,
                    };
                    finished += 1;
                }
                let reader_key = match drawn {
                    Drawn::Reader(element, _) => {
                        // Readers are in drawing order: by batch, then element.
                        let reading = seen_from - 1;
                        let reader = (reading, element);
                        match readers.binary_search_by_key(&reader, |p| (p.reader.batch, p.element))
                        {
                            Ok(index) => Some(regions[members[index]].key),
                            // Off screen: draws nothing.
                            Err(_) => return,
                        }
                    }
                    Drawn::Bytes(_) | Drawn::Unknown => None,
                };
                for (region, keying) in regions.iter().zip(keys.iter_mut()).skip(finished) {
                    if !region.rect.bounds().intersects(&bounds) {
                        continue;
                    }
                    let Keying::Hashing(hasher) = keying else {
                        continue;
                    };
                    match (&drawn, reader_key) {
                        (Drawn::Bytes(parts), _) => {
                            parts.iter().for_each(|part| hasher.write(part))
                        }
                        (Drawn::Reader(_, bytes), Some(Some(key))) => {
                            hasher.write(bytes);
                            hasher.write_u64(key);
                        }
                        (Drawn::Reader(..), _) | (Drawn::Unknown, _) => *keying = Keying::Unknown,
                    }
                }
            },
        );
        for (region, keying) in regions.iter_mut().zip(keys.iter()).skip(finished) {
            region.key = match keying {
                Keying::Hashing(hasher) => Some(hasher.finish()),
                Keying::Unknown => None,
            };
        }

        // Each reading batch's captures and draws.
        for (index, batch) in self.batches.iter_mut().enumerate() {
            let start = self.regions.partition_point(|region| region.batch < index);
            let end = self.regions.partition_point(|region| region.batch <= index);
            batch.captures = start..end;
            let first_run = self.runs.len();
            let readers = self.readers.iter().zip(&self.members);
            for (planned, &region) in readers.filter(|(p, _)| p.reader.batch == index) {
                match self.runs[first_run..].last_mut() {
                    Some(run) if run.region == region && run.elements.end == planned.element => {
                        run.elements.end += 1
                    }
                    _ => self.runs.push(Run {
                        region,
                        elements: planned.element..planned.element + 1,
                    }),
                }
            }
            batch.runs = first_run..self.runs.len();
        }
    }
}

/// A GPU record's bytes after its leading 4-byte draw order.
fn record_bytes<T>(item: &T) -> &[u8] {
    // SAFETY: the scene's GPU records are `repr(C)` structs of 4-byte scalars (or u16 pairs), padding included as
    // named fields, so every byte is initialised; the renderers upload these same bytes.
    let bytes =
        unsafe { std::slice::from_raw_parts((item as *const T).cast::<u8>(), size_of::<T>()) };
    bytes.get(4..).unwrap_or_default()
}

/// A slice of plain `repr(C)` GPU records as bytes.
fn slice_bytes<T>(items: &[T]) -> &[u8] {
    // SAFETY: as `record_bytes`; the slice covers exactly `items`.
    unsafe { std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), size_of_val(items)) }
}

fn one(bytes: &[u8]) -> Drawn<'_> {
    Drawn::Bytes([bytes, &[], &[]])
}

/// Visits every primitive `scene` draws, in drawing order, as (the first reading batch whose capture sees it,
/// where it may draw, what it is). One arm per batch kind: a new kind is a compile error here.
fn walk(
    scene: &Scene,
    screen: Bounds<ScaledPixels>,
    (paints, curves, tiles): &mut PathScratch,
    mut f: impl FnMut(usize, Bounds<ScaledPixels>, Drawn<'_>),
) {
    // A transformed sprite may draw outside its bounds: it counts everywhere.
    let sprite =
        |bounds: Bounds<ScaledPixels>, transformation: &TransformationMatrix| match *transformation
            == TransformationMatrix::unit()
        {
            true => bounds,
            false => screen,
        };
    let mut seen_from = 0;
    for batch in scene.batches() {
        let reading = reads(scene, &batch);
        // A reading batch's own elements are drawn after its capture.
        let from = seen_from + reading as usize;
        match batch {
            PrimitiveBatch::Shadows(range) => {
                for shadow in &scene.shadows[range] {
                    f(from, shadow.bounds, one(record_bytes(shadow)));
                }
            }
            PrimitiveBatch::Quads(range) => {
                for quad in &scene.quads[range] {
                    f(from, quad.bounds, one(record_bytes(quad)));
                }
            }
            PrimitiveBatch::Underlines(range) => {
                for underline in &scene.underlines[range] {
                    f(from, underline.bounds, one(record_bytes(underline)));
                }
            }
            PrimitiveBatch::MonochromeSprites { range, .. } => {
                for s in &scene.monochrome_sprites[range] {
                    f(
                        from,
                        sprite(s.bounds, &s.transformation),
                        one(record_bytes(s)),
                    );
                }
            }
            PrimitiveBatch::SubpixelSprites { range, .. } => {
                for s in &scene.subpixel_sprites[range] {
                    f(
                        from,
                        sprite(s.bounds, &s.transformation),
                        one(record_bytes(s)),
                    );
                }
            }
            PrimitiveBatch::PolychromeSprites { range, .. } => {
                for s in &scene.polychrome_sprites[range] {
                    f(from, s.bounds, one(record_bytes(s)));
                }
            }
            PrimitiveBatch::NativeViews(range) => {
                for view in &scene.native_views[range] {
                    let hole = [view.bounds, view.content_mask.bounds];
                    f(from, view.bounds, one(slice_bytes(&hole)));
                }
            }
            PrimitiveBatch::Paths(range) => {
                for path in &scene.paths[range] {
                    paints.clear();
                    curves.clear();
                    tiles.clear();
                    path.append_to(paints, curves, tiles);
                    let Some(paint) = paints.first() else {
                        continue;
                    };
                    let parts = [slice_bytes(paints), slice_bytes(curves), slice_bytes(tiles)];
                    f(from, paint.bounds, Drawn::Bytes(parts));
                }
            }
            PrimitiveBatch::Surfaces(range) => {
                for surface in &scene.surfaces[range] {
                    f(from, surface.bounds, Drawn::Unknown);
                }
            }
            PrimitiveBatch::Backdrops(range) => {
                for (element, backdrop) in scene.backdrops[range].iter().enumerate() {
                    let drawn = backdrop.bounds.intersect(&backdrop.content_mask.bounds);
                    f(from, drawn, Drawn::Reader(element, record_bytes(backdrop)));
                }
            }
            // A custom material draws from its uniforms and shader only (patch 0154).
            PrimitiveBatch::CustomMaterials { shader, range } => {
                for (element, material) in scene.custom_materials[range].iter().enumerate() {
                    let uniforms = MaterialUniforms::new(material, [0., 0.], false);
                    let mut record = SmallVec::<[u8; 256]>::from_slice(uniforms.as_bytes());
                    record.extend_from_slice(&shader.0.to_le_bytes());
                    let drawn = material.bounds.intersect(&material.content_mask.bounds);
                    match reading {
                        true => f(from, drawn, Drawn::Reader(element, &record)),
                        false => f(from, drawn, one(&record)),
                    }
                }
            }
        }
        seen_from = from;
    }
}

/// What a pyramid holds: the key of the region it captured, where, and how deep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    /// [`Region::key`].
    pub key: u64,
    /// [`Region::rect`].
    pub rect: PixelRect,
    /// Levels built.
    pub levels: u32,
}

/// How a region gets its pyramid this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acquired {
    /// Entry `n` already holds the region: draw from it, no capture.
    Reuse(usize),
    /// Capture into entry `n`.
    Capture(usize),
    /// No entry fits: make a pyramid of this extent and [`PyramidCache::insert`] it, then capture into it.
    Allocate((u32, u32)),
}

/// A pyramid and what the cache knows of it.
struct Entry<T> {
    pyramid: T,
    extent: (u32, u32),
    bytes: u64,
    held: Option<Held>,
    /// The frame that last drew from it.
    used: u64,
}

/// A window's blur pyramids, found by what they hold: a region reuses the pyramid that holds its key, whichever
/// batch or frame captured it, and two regions with one key share one. Idle pyramids are kept while the cache
/// holds at most `budget` bytes, least recently used dropped first; those the last frame drew from always stay,
/// so an animated frame recycles them and allocates nothing once warm.
pub struct PyramidCache<T> {
    entries: Vec<Entry<T>>,
    frame: u64,
    budget: u64,
    bytes_per_texel: u64,
}

/// Bytes of a pyramid texture of `extent` at level 0, every level included.
fn pyramid_bytes(extent: (u32, u32), bytes_per_texel: u64) -> u64 {
    (0..=MAX_LEVELS)
        .map(|level| {
            u64::from(level_extent(extent.0, level)) * u64::from(level_extent(extent.1, level))
        })
        .sum::<u64>()
        * bytes_per_texel
}

/// Which entry a capture of `extent` reuses, as (extent, last used) per entry, or `None` to allocate. One row
/// per rule: an entry idle since before the last frame; else allocate while within `budget`; else any entry the
/// current frame doesn't use. Least recently used first, among those that fit.
fn recycle(
    entries: &[((u32, u32), u64)],
    extent: (u32, u32),
    frame: u64,
    within_budget: bool,
) -> Option<usize> {
    let lru = |idle_before: u64| {
        entries
            .iter()
            .enumerate()
            .filter(|(_, (fits, used))| {
                fits.0 >= extent.0 && fits.1 >= extent.1 && *used < idle_before
            })
            .min_by_key(|(_, (_, used))| *used)
            .map(|(index, _)| index)
    };
    lru(frame.saturating_sub(1)).or_else(|| match within_budget {
        true => None,
        false => lru(frame),
    })
}

impl<T> PyramidCache<T> {
    /// An empty cache that keeps idle pyramids up to `budget` bytes, for textures of `bytes_per_texel`.
    pub fn new(budget: u64, bytes_per_texel: u64) -> Self {
        Self {
            entries: Vec::new(),
            frame: 0,
            budget,
            bytes_per_texel,
        }
    }

    /// Starts a frame: drops pyramids the last frame didn't draw from, least recently used first, until the cache
    /// is within its budget. Entry numbers hold until the next call.
    pub fn begin_frame(&mut self) {
        while self.bytes() > self.budget {
            let idle = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.used < self.frame)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(index, _)| index);
            match idle {
                Some(index) => drop(self.entries.swap_remove(index)),
                None => break,
            }
        }
        self.frame += 1;
    }

    /// The pyramid for `region` this frame: one that holds it, else one to capture into.
    pub fn acquire(&mut self, region: &Region) -> Acquired {
        let frame = self.frame;
        let holds = |held: &Held| {
            region.key == Some(held.key) && held.rect == region.rect && held.levels >= region.levels
        };
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.held.as_ref().is_some_and(holds))
        {
            self.entries[index].used = frame;
            return Acquired::Reuse(index);
        }
        let extent = pyramid_extent(region.rect);
        let metas: SmallVec<[((u32, u32), u64); 16]> = self
            .entries
            .iter()
            .map(|entry| (entry.extent, entry.used))
            .collect();
        let within_budget =
            self.bytes() + pyramid_bytes(extent, self.bytes_per_texel) <= self.budget;
        match recycle(&metas, extent, frame, within_budget) {
            Some(index) => {
                let entry = &mut self.entries[index];
                entry.used = frame;
                entry.held = held(region);
                Acquired::Capture(index)
            }
            None => Acquired::Allocate(extent),
        }
    }

    /// Adds the pyramid made for an [`Acquired::Allocate`] of `region`; returns its entry.
    pub fn insert(&mut self, pyramid: T, extent: (u32, u32), region: &Region) -> usize {
        self.entries.push(Entry {
            pyramid,
            extent,
            bytes: pyramid_bytes(extent, self.bytes_per_texel),
            held: held(region),
            used: self.frame,
        });
        self.entries.len() - 1
    }

    /// Forgets what entry `index` holds: its capture didn't happen.
    pub fn forget(&mut self, index: usize) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.held = None;
        }
    }

    /// Entry `index`'s pyramid.
    pub fn get(&self, index: usize) -> Option<&T> {
        self.entries.get(index).map(|entry| &entry.pyramid)
    }

    /// Every pyramid, to rebuild what refers to them.
    pub fn pyramids_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.iter_mut().map(|entry| &mut entry.pyramid)
    }

    /// The bytes of every pyramid kept.
    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|entry| entry.bytes).sum()
    }
}

fn held(region: &Region) -> Option<Held> {
    region.key.map(|key| Held {
        key,
        rect: region.rect,
        levels: region.levels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material_goldens::golden_backdrop;
    use crate::{BackdropMaterial, CustomMaterial, MaterialTier, PaintCustomMaterial, Quad, hsla};

    fn rect(x: u32, y: u32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    fn at(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    const FRAME: Size<DevicePixels> = Size {
        width: DevicePixels(400),
        height: DevicePixels(300),
    };

    #[test]
    fn levels_cover_the_frost() {
        // (name, frost in device pixels, levels built). The shaders read levels floor(lod) and floor(lod) + 1.
        let rows = [
            ("clear glass builds none", 0.0, 0),
            ("under half a pixel builds none", 0.49, 0),
            ("half a pixel reads levels 0 and 1", 0.5, 2),
            ("the house frost at 1x", 18.0, 5),
            ("the house frost at 3x", 54.0, 6),
            ("a huge frost stops at the cap", 4000.0, MAX_LEVELS),
        ];
        for (name, frost, expected) in rows {
            assert_eq!(levels_for(frost), expected, "{name}");
        }
    }

    #[test]
    fn the_capture_is_the_reach_on_screen() {
        // (name, reach, levels, capture). Add a row per rule.
        let rows = [
            (
                "inside the frame, origin on the level grid",
                at(37.5, 21.0, 100.0, 50.0),
                3,
                Some(rect(32, 16, 106, 55)),
            ),
            (
                "no levels: whole pixels only",
                at(37.5, 21.0, 100.0, 50.0),
                0,
                Some(rect(37, 21, 101, 50)),
            ),
            (
                "clipped by the frame's edges",
                at(-20.0, 250.0, 100.0, 100.0),
                2,
                Some(rect(0, 248, 80, 52)),
            ),
            (
                "off screen captures nothing",
                at(500.0, 10.0, 50.0, 50.0),
                2,
                None,
            ),
        ];
        for (name, reach, levels, expected) in rows {
            assert_eq!(capture_rect(reach, FRAME, levels), expected, "{name}");
        }
    }

    #[test]
    fn pyramids_halve_exactly() {
        // (name, capture, texture size). Every level of a granule-sized texture is half the one above.
        let rows = [
            (
                "a small pane takes one granule",
                rect(5, 5, 40, 30),
                (128, 128),
            ),
            ("a 1080p frame", rect(0, 0, 1920, 1080), (1920, 1152)),
        ];
        for (name, capture, expected) in rows {
            let extent = pyramid_extent(capture);
            assert_eq!(extent, expected, "{name}");
            assert_eq!(extent.0 % PYRAMID_GRANULE, 0, "{name}");
        }
    }

    #[test]
    fn merging_captures_saves_by_its_costs() {
        let span = |x: f32, batch: usize, last_touch: usize| Span {
            reach: at(x, 0., 100., 100.),
            batch,
            last_touch,
        };
        // (name, earlier, later, later is its batch's only capture, saving). One row per rule of `merge_saving`.
        let rows = [
            (
                "overlapping reaches merge",
                span(0., 0, 0),
                span(50., 0, 0),
                false,
                Some(21384.),
            ),
            (
                "neighbours in a batch merge",
                span(0., 0, 0),
                span(120., 0, 0),
                false,
                Some(14384.),
            ),
            (
                "far-apart panes of a batch don't",
                span(0., 0, 0),
                span(1500., 0, 0),
                false,
                None,
            ),
            (
                "a later batch merges rather than split the pass",
                span(0., 0, 0),
                span(1500., 1, 0),
                true,
                Some(138528.),
            ),
            (
                "unless its batch splits anyway",
                span(0., 0, 0),
                span(1500., 1, 0),
                false,
                None,
            ),
            (
                "a later batch drawn over since can't",
                span(0., 0, 0),
                span(120., 1, 1),
                true,
                None,
            ),
            (
                "one drawn over before that capture can",
                span(0., 1, 0),
                span(120., 2, 1),
                true,
                Some(276528.),
            ),
        ];
        for (name, earlier, later, later_splits, expected) in rows {
            assert_eq!(
                merge_saving(earlier, later, later_splits),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn spans_merge_while_it_saves() {
        let span = |x: f32, y: f32| Span {
            reach: at(x, y, 678., 528.),
            batch: 0,
            last_touch: 0,
        };
        // (name, spans, each member's span after, spans left). A grid whose rows only pay off merged whole, and
        // panes far apart.
        let rows = [
            (
                "a 2 × 3 grid of near panes is one capture",
                vec![
                    span(0., 0.),
                    span(540., 0.),
                    span(0., 420.),
                    span(540., 420.),
                    span(0., 840.),
                    span(540., 840.),
                ],
                vec![0; 6],
                1,
            ),
            (
                "panes far apart stay apart",
                vec![span(0., 0.), span(3000., 0.), span(0., 3000.)],
                vec![0, 1, 2],
                3,
            ),
        ];
        for (name, mut spans, expected, left) in rows {
            let mut members: Vec<usize> = (0..spans.len()).collect();
            merge_spans(&mut spans, &mut members);
            assert_eq!((members, spans.len()), (expected, left), "{name}");
        }
    }

    /// The house glass (reach 28 px, 5 levels) at `bounds`, on screen.
    fn glass(bounds: Bounds<ScaledPixels>) -> crate::PaintBackdrop {
        let mut pane = golden_backdrop(BackdropMaterial::glass(), MaterialTier::Full);
        pane.bounds = bounds;
        // Wider than the frame, so a pane off screen stays in the scene.
        pane.content_mask.bounds = at(0., 0., 1000., 1000.);
        pane
    }

    fn quad(bounds: Bounds<ScaledPixels>) -> Quad {
        Quad {
            bounds,
            content_mask: crate::ContentMask { bounds },
            background: hsla(0.6, 0.5, 0.5, 1.).into(),
            ..Quad::default()
        }
    }

    /// What a scene paints, in paint order.
    #[derive(Clone, Copy)]
    enum Paint {
        Quad(Bounds<ScaledPixels>),
        Glass(Bounds<ScaledPixels>),
        /// A custom material that reads the backdrop, 12 px of reach.
        Reading(Bounds<ScaledPixels>),
    }

    fn scene(paints: &[Paint]) -> Scene {
        let mut scene = Scene::default();
        let shader = scene
            .material_shaders
            .register(
                "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return vec4<f32>(backdrop(i.local, 4.), 1.);
}
",
            )
            .expect("a valid shader");
        scene.insert_primitive(quad(at(0., 0., 400., 300.)));
        for paint in paints {
            match *paint {
                Paint::Quad(bounds) => scene.insert_primitive(quad(bounds)),
                Paint::Glass(bounds) => scene.insert_primitive(glass(bounds)),
                Paint::Reading(bounds) => scene.insert_primitive(PaintCustomMaterial {
                    order: 0,
                    tier: MaterialTier::Full,
                    corner_shape: Default::default(),
                    bounds,
                    content_mask: crate::ContentMask {
                        bounds: at(0., 0., 400., 300.),
                    },
                    corner_radii: Default::default(),
                    material: CustomMaterial::new(shader, hsla(0., 0., 0.5, 1.)).reach(12.),
                    time: 0.,
                    scale: 1.,
                }),
            }
        }
        scene.finish();
        scene
    }

    #[test]
    fn the_plan_captures_each_region_once_before_its_first_reader() {
        use Paint::*;
        // (name, paints, regions' (rect, capture batch), each reading batch's (captures, run regions)). One row
        // per rule of the plan.
        type Batch = (Range<usize>, Vec<usize>);
        let rows: [(&str, Vec<Paint>, Vec<(PixelRect, usize)>, Vec<Batch>); 6] = [
            (
                "a pane captures its reach at its batch",
                vec![Glass(at(100., 100., 60., 40.))],
                vec![(rect(64, 64, 124, 104), 0)],
                vec![(0..1, vec![0])],
            ),
            (
                "far-apart panes of a batch capture a rect each",
                vec![
                    Glass(at(30., 30., 40., 30.)),
                    Glass(at(320., 240., 40., 30.)),
                ],
                vec![(rect(0, 0, 98, 88), 0), (rect(288, 192, 100, 106), 0)],
                vec![(0..2, vec![0, 1])],
            ),
            (
                "near panes share one rect",
                vec![
                    Glass(at(100., 100., 60., 40.)),
                    Glass(at(170., 100., 60., 40.)),
                ],
                vec![(rect(64, 64, 194, 104), 0)],
                vec![(0..1, vec![0])],
            ),
            (
                "a batch nothing was drawn under since joins the earlier capture",
                vec![
                    Reading(at(100., 100., 60., 40.)),
                    Glass(at(200., 100., 60., 40.)),
                ],
                vec![(rect(64, 64, 224, 104), 0)],
                vec![(0..1, vec![0]), (1..1, vec![0])],
            ),
            (
                "a batch drawn over since captures again",
                vec![
                    Reading(at(100., 100., 60., 40.)),
                    Glass(at(150., 100., 60., 40.)),
                ],
                vec![(rect(80, 80, 92, 72), 0), (rect(96, 64, 142, 104), 1)],
                vec![(0..1, vec![0]), (1..2, vec![1])],
            ),
            (
                "a pane off screen draws nothing",
                vec![Glass(at(500., 10., 40., 30.))],
                vec![],
                vec![(0..0, vec![])],
            ),
        ];
        let mut plan = BackdropPlan::default();
        for (name, paints, regions, batches) in rows {
            plan.plan(&scene(&paints), FRAME, 0);
            let planned: Vec<_> = plan.regions.iter().map(|r| (r.rect, r.batch)).collect();
            assert_eq!(planned, regions, "{name}");
            let planned: Vec<Batch> = plan
                .batches
                .iter()
                .map(|batch| {
                    let runs = plan.runs[batch.runs.clone()].iter().map(|run| run.region);
                    (batch.captures.clone(), runs.collect())
                })
                .collect();
            assert_eq!(planned, batches, "{name}");
        }
    }

    #[test]
    fn many_panes_plan_under_a_bounded_cost() {
        use Paint::*;
        // A 20 × 10 grid of small panes over the frame, `pane(i)` the i-th.
        let pane = |i: usize| at((i % 20) as f32 * 20., (i / 20) as f32 * 30., 16., 24.);
        let mut interleaved = Vec::new();
        for i in 0..200 {
            interleaved.extend([Quad(pane(i)), Glass(pane(i))]);
        }
        // (name, paints, at most this many regions). Planning weighs at most MERGE_CAP³ / 2 pairs, where merging
        // every pair of 200 spans each round weighed about 200⁴ / 8 (200 million).
        let rows = [
            (
                "200 panes in one batch: one pass into grid cells",
                (0..200).map(|i| Glass(pane(i))).collect::<Vec<_>>(),
                MERGE_GRID * MERGE_GRID,
            ),
            (
                "200 panes each over a quad of its own: 200 batches, no pairwise search",
                interleaved,
                200,
            ),
        ];
        let mut plan = BackdropPlan::default();
        for (name, paints, max_regions) in rows {
            plan.plan(&scene(&paints), FRAME, 0);
            assert!(
                plan.weighed <= MERGE_CAP.pow(3) / 2,
                "{name}: {} pairs",
                plan.weighed
            );
            assert!(
                plan.regions.len() <= max_regions,
                "{name}: {} regions",
                plan.regions.len()
            );
            let drawn: usize = plan.runs.iter().map(|run| run.elements.len()).sum();
            assert_eq!(drawn, 200, "{name}: every pane draws");
        }
    }

    #[test]
    fn a_region_keeps_its_key_while_nothing_under_it_changes() {
        use Paint::*;
        let pane = Glass(at(100., 100., 60., 40.));
        let base = scene(&[pane]);
        // (name, the frame after, the key stays). One row per rule of the key.
        let rows = [
            ("the same frame", scene(&[pane]), true),
            (
                "a quad drawn under it",
                scene(&[Quad(at(110., 110., 4., 4.)), pane]),
                false,
            ),
            (
                "a quad drawn elsewhere",
                scene(&[Quad(at(300., 250., 4., 4.)), pane]),
                true,
            ),
            (
                "a quad drawn over it",
                scene(&[pane, Quad(at(110., 110., 4., 4.))]),
                true,
            ),
        ];
        let mut plan = BackdropPlan::default();
        plan.plan(&base, FRAME, 0);
        let key = plan.regions[0].key;
        assert!(key.is_some());
        for (name, after, stays) in rows {
            plan.plan(&after, FRAME, 0);
            assert_eq!(plan.regions[0].key == key, stays, "{name}");
        }
        plan.plan(&base, FRAME, 1);
        assert_ne!(plan.regions[0].key, key, "another frame key");
    }

    #[test]
    fn recycling_picks_an_idle_pyramid_that_fits() {
        let small = (128, 128);
        let big = (256, 256);
        // (name, entries as (extent, frame last used), wanted extent, current frame, within budget, entry). One
        // row per rule of `recycle`.
        let rows = [
            ("nothing kept allocates", vec![], small, 5, true, None),
            (
                "an idle pyramid is recycled",
                vec![(small, 2)],
                small,
                5,
                true,
                Some(0),
            ),
            (
                "the least recently used first",
                vec![(small, 3), (small, 2)],
                small,
                5,
                true,
                Some(1),
            ),
            ("one too small isn't", vec![(small, 2)], big, 5, true, None),
            (
                "last frame's pyramid stays while the budget allows",
                vec![(small, 4)],
                small,
                5,
                true,
                None,
            ),
            (
                "over budget last frame's is recycled",
                vec![(small, 4)],
                small,
                5,
                false,
                Some(0),
            ),
            (
                "this frame's never is",
                vec![(small, 5)],
                small,
                5,
                false,
                None,
            ),
        ];
        for (name, entries, extent, frame, within_budget, expected) in rows {
            assert_eq!(
                recycle(&entries, extent, frame, within_budget),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn the_cache_reuses_by_key_within_its_budget() {
        let one = pyramid_bytes((128, 128), 1);
        // (name, budget in pyramids, frames of regions as (key, width), outcomes per frame).
        type Frames = Vec<Vec<(Option<u64>, u32)>>;
        let rows: [(&str, u64, Frames, Vec<Vec<&str>>); 7] = [
            (
                "a first frame allocates, the next reuses",
                4,
                vec![vec![(Some(1), 64)], vec![(Some(1), 64)]],
                vec![vec!["new"], vec!["reuse"]],
            ),
            (
                "two regions with one key share a pyramid",
                4,
                vec![vec![(Some(1), 64), (Some(1), 64)]],
                vec![vec!["new", "reuse"]],
            ),
            (
                "a pyramid survives a reorder",
                4,
                vec![
                    vec![(Some(1), 64), (Some(2), 64)],
                    vec![(Some(2), 64), (Some(1), 64)],
                ],
                vec![vec!["new", "new"], vec!["reuse", "reuse"]],
            ),
            (
                "an animated region takes turns with two pyramids",
                4,
                vec![
                    vec![(Some(1), 64)],
                    vec![(Some(2), 64)],
                    vec![(Some(3), 64)],
                    vec![(Some(4), 64)],
                ],
                vec![vec!["new"], vec!["new"], vec!["capture"], vec!["capture"]],
            ),
            (
                "a key that comes back still holds",
                4,
                vec![
                    vec![(Some(1), 64)],
                    vec![(Some(2), 64)],
                    vec![(Some(2), 64)],
                    vec![(Some(1), 64)],
                ],
                vec![vec!["new"], vec!["new"], vec!["reuse"], vec!["reuse"]],
            ),
            (
                "at the budget, last frame's pyramid is recaptured",
                1,
                vec![
                    vec![(Some(1), 64)],
                    vec![(Some(2), 64)],
                    vec![(Some(3), 64)],
                ],
                vec![vec!["new"], vec!["capture"], vec!["capture"]],
            ),
            (
                "an unknown key never reuses",
                4,
                vec![vec![(None, 64)], vec![(None, 64)], vec![(None, 64)]],
                vec![vec!["new"], vec!["new"], vec!["capture"]],
            ),
        ];
        for (name, budget, frames, expected) in rows {
            let mut cache = PyramidCache::<()>::new(budget * one, 1);
            let outcomes: Vec<Vec<&str>> = frames
                .iter()
                .map(|regions| {
                    cache.begin_frame();
                    regions
                        .iter()
                        .map(|(key, width)| {
                            let region = Region {
                                rect: rect(0, 0, *width, 64),
                                levels: 3,
                                batch: 0,
                                key: *key,
                            };
                            match cache.acquire(&region) {
                                Acquired::Reuse(_) => "reuse",
                                Acquired::Capture(_) => "capture",
                                Acquired::Allocate(extent) => {
                                    cache.insert((), extent, &region);
                                    "new"
                                }
                            }
                        })
                        .collect()
                })
                .collect();
            assert_eq!(outcomes, expected, "{name}");
            assert!(
                cache.bytes() <= budget.max(2) * one,
                "{name}: {} bytes",
                cache.bytes()
            );
        }
    }

    #[test]
    fn idle_pyramids_over_budget_are_dropped() {
        let one = pyramid_bytes((128, 128), 1);
        let mut cache = PyramidCache::<()>::new(one, 1);
        let region = |key| Region {
            rect: rect(0, 0, 64, 64),
            levels: 3,
            batch: 0,
            key: Some(key),
        };
        cache.begin_frame();
        for key in [1, 2, 3] {
            if let Acquired::Allocate(extent) = cache.acquire(&region(key)) {
                cache.insert((), extent, &region(key));
            }
        }
        assert_eq!(cache.bytes(), 3 * one, "a frame keeps all it draws from");
        cache.begin_frame();
        assert_eq!(cache.bytes(), 3 * one, "the last frame's pyramids stay");
        cache.begin_frame();
        assert_eq!(cache.bytes(), one, "idle ones go down to the budget");
    }
}
