//! Fills and strokes kept from one frame to the next.
//!
//! A recording is tessellated geometry, and a canvas lives for one frame, so
//! a path that does not change is flattened and triangulated again every
//! frame it is drawn in. For a rectangle that is nothing. For a concave
//! outline it is most of what the frame costs the CPU: a hundred and sixty
//! stars of seventy-two points take 4 ms to record on a Raspberry Pi 5 and
//! 1.6 ms to draw.
//!
//! This keeps what the tessellator made, in path space, under the path that
//! made it. The key is the path itself, how it is drawn and the flattening
//! tolerance, compared in full: a hash finds the entry and the verbs and points confirm it, so a
//! collision is a miss and never another path's triangles.
//!
//! **What changes the key.** Any point or verb, the fill rule, and for a path
//! with curves the tolerance, which follows the scale it is drawn at: a curve
//! animated through scales is tessellated at each. A path of straight lines
//! flattens to itself at any tolerance, and its fill is kept once. A stroke is
//! kept by its width, cap, join and miter limit in place of the fill rule, and
//! by the tolerance whatever the path, since round caps and joins follow it. A
//! dashed one is kept as the path its dashes make. The transform is applied
//! after, and is not part of any of it.
//!
//! **What is not kept.** Fills of a few straight sides, whose triangles are quicker
//! to make than to look up; one larger than a quarter of the
//! budget; and one seen once. A path is kept the second time it is
//! drawn, so that one that changes every frame, a shape in the middle of an
//! animation or a curve whose scale is moving, costs a hash and no more,
//! and pushes out nothing that is being used.

use crate::path::{FillRule, Path, Verb};
use crate::stroke::{LineCap, LineJoin, StrokeStyle};
use crate::tessellate::VertexBuffers;
use glam::Vec2;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// What a cache may hold unless told otherwise.
///
/// A vertex is eight bytes and an index four, so this is on the order of a
/// hundred thousand triangles: a screen of icons and outlines many times
/// over, and small beside one frame's textures.
pub const DEFAULT_BUDGET: usize = 4 << 20;

/// Fewer verbs than this, all of them straight, and a fill is not looked up: a
/// rectangle or a triangle is a fan of its own points, and making it is cheaper
/// than hashing it. One with a curve in it is, however short: it is flattened to
/// many points, and unless what they outline is convex it goes on to be cut
/// into ears or to the general tessellator.
const MIN_VERBS: usize = 7;

/// The same for a stroke, which costs more to make: a line, of two verbs, is
/// 154 ns to stroke on a desktop and about 20 to find.
const MIN_STROKE_VERBS: usize = 2;

/// Fills and strokes kept across frames, shared by every [`crate::Tessellator`] it is
/// given to.
///
/// Cloning gives another handle on the same cache. It holds up to about its
/// budget in bytes, counting each one's triangles and its key and not the
/// table they are found through, and past that discards what was used
/// longest ago.
#[derive(Clone)]
pub struct TessellationCache {
    inner: Arc<Mutex<Inner>>,
    /// Fixed when it is made, and read without the lock.
    budget: usize,
}

impl std::fmt::Debug for TessellationCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stats = self.stats();
        f.debug_struct("TessellationCache")
            .field("stats", &stats)
            .finish()
    }
}

/// What a cache holds and how it has served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Fills and strokes kept now.
    pub entries: usize,
    /// Their size, keys included.
    pub bytes: usize,
    /// The most [`Self::bytes`] may be.
    pub budget: usize,
    /// Those answered from the cache.
    pub hits: u64,
    /// Those that were looked for, not found, and tessellated.
    pub misses: u64,
    /// Those discarded to stay within the budget.
    pub evictions: u64,
}

/// How many hashes of what was seen once are remembered: this many sets, by
/// a hash's high bits, of the last [`SEEN_EACH`] that fell in each. One pushed
/// out before it is met again is taken for new, and kept a drawing later than
/// it might have been.
///
/// Sets, and not a slot for each: two paths drawn in turn whose hashes share a
/// slot push each other out every time, and neither is ever kept. Of 98 paths
/// drawn over and over, about nine share one of 1024.
///
/// By the high bits, which every point has a part in. The hash ends in a
/// multiplication, so its low bits are those of the last coordinate alone, and
/// a chart's grid lines all fell in one set.
const SEEN_SETS: usize = 1 << SEEN_BITS;
const SEEN_BITS: u32 = 10;
const SEEN_EACH: usize = 8;

/// A path that was looked for and not kept.
#[derive(Clone, Copy)]
struct Seen {
    key: u64,
    /// The lookup it was.
    tick: u64,
}

const NOTHING_SEEN: [Seen; SEEN_EACH] = [Seen { key: 0, tick: 0 }; SEEN_EACH];

struct Inner {
    entries: HashMap<u64, Entry>,
    /// Those looked for and not kept: what says the next one like it is worth keeping.
    ///
    /// Fills too short to be looked up but for a curve in them apart from the
    /// rest: a chart of thousands of dots would push out of one table, every
    /// frame, the few outlines that cost the most to make.
    seen: [Box<[[Seen; SEEN_EACH]]>; 2],
    bytes: usize,
    budget: usize,
    /// Counts lookups, so that the entry used longest ago has the least.
    tick: u64,
    /// The lookup until which nothing more is kept, everything here having
    /// been found in use. See [`Inner::make_room`].
    full_until: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    /// See [`TessellationCache::note_recorded`].
    recorded: [usize; 2],
}

/// How a path is drawn, as far as its triangles depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drawn {
    Fill(FillRule),
    /// The width and the miter limit, bit for bit, and the cap and join.
    Stroke {
        width: u32,
        miter_limit: u32,
        cap: LineCap,
        join: LineJoin,
    },
}

impl Drawn {
    pub(crate) fn stroke(style: &StrokeStyle) -> Self {
        Self::Stroke {
            width: style.width.to_bits(),
            miter_limit: style.miter_limit.to_bits(),
            cap: style.cap,
            join: style.join,
        }
    }
}

struct Entry {
    verbs: Box<[Verb]>,
    points: Box<[Vec2]>,
    drawn: Drawn,
    tolerance: u32,
    vertices: Box<[Vec2]>,
    indices: Box<[u32]>,
    used: u64,
}

impl Entry {
    fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.verbs)
            + std::mem::size_of_val(&*self.points)
            + std::mem::size_of_val(&*self.vertices)
            + std::mem::size_of_val(&*self.indices)
    }

    /// Whether this is `path` as `drawn` at `tolerance`, bit for bit. Bits
    /// and not values, so that a path holding a NaN, which equals nothing,
    /// still finds itself, and zero and negative zero stay two paths.
    fn is(&self, path: &Path, drawn: Drawn, tolerance: u32) -> bool {
        self.tolerance == tolerance
            && self.drawn == drawn
            && *self.verbs == *path.verbs()
            && self.points.len() == path.points().len()
            && self
                .points
                .iter()
                .zip(path.points())
                .all(|(a, b)| a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits())
    }
}

/// The tolerance as it enters the key: the one given for a stroke or a path
/// with a curve in it, and nothing for the fill of a path of lines, which
/// flattens to itself.
fn tolerance_key(path: &Path, drawn: Drawn, tolerance: f32) -> u32 {
    if matches!(drawn, Drawn::Stroke { .. }) || is_curved(path) {
        tolerance.to_bits()
    } else {
        0
    }
}

fn is_curved(path: &Path) -> bool {
    path.verbs()
        .iter()
        .any(|verb| matches!(verb, Verb::QuadTo | Verb::CubicTo))
}

fn hash(path: &Path, drawn: Drawn, tolerance: u32) -> u64 {
    // FxHash's step. The key is the caller's own geometry and a miss costs
    // one tessellation, so there is nothing here for a keyed hash to defend.
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut state = 0u64;
    let mut add = |word: u64| state = (state.rotate_left(5) ^ word).wrapping_mul(SEED);
    add(u64::from(tolerance));
    match drawn {
        Drawn::Fill(FillRule::NonZero) => add(1),
        Drawn::Fill(FillRule::EvenOdd) => add(2),
        Drawn::Stroke {
            width,
            miter_limit,
            cap,
            join,
        } => {
            add(3 + 3 * cap as u64 + join as u64);
            add(u64::from(width) << 32 | u64::from(miter_limit));
        }
    }
    add(path.verbs().len() as u64);
    for verb in path.verbs() {
        add(*verb as u64);
    }
    for point in path.points() {
        add(u64::from(point.x.to_bits()) << 32 | u64::from(point.y.to_bits()));
    }
    state
}

impl Default for TessellationCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TessellationCache {
    /// An empty cache of [`DEFAULT_BUDGET`].
    pub fn new() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }

    /// An empty cache that holds up to `bytes`. No one drawing of more than
    /// a quarter of that is kept, and nothing is by one of no bytes.
    pub fn with_budget(bytes: usize) -> Self {
        Self {
            budget: bytes,
            inner: Arc::new(Mutex::new(Inner {
                entries: HashMap::new(),
                seen: [(); 2].map(|()| vec![NOTHING_SEEN; SEEN_SETS].into()),
                full_until: 0,
                bytes: 0,
                budget: bytes,
                tick: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
                recorded: [0; 2],
            })),
        }
    }

    /// What it holds and how it has served.
    pub fn stats(&self) -> CacheStats {
        let inner = self.lock();
        CacheStats {
            entries: inner.entries.len(),
            bytes: inner.bytes,
            budget: inner.budget,
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.evictions,
        }
    }

    /// Discard everything kept, and what was seen once. The counts stay.
    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.entries.clear();
        for seen in &mut inner.seen {
            seen.fill(NOTHING_SEEN);
        }
        inner.full_until = 0;
        inner.bytes = 0;
        inner.recorded = [0; 2];
    }

    /// A panic while the lock was held leaves entries that are each whole
    /// or absent, and a count of bytes that may be off by the one being
    /// added; nothing a lookup reads through is half made.
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many vertices and indices a recording made with this cache is
    /// likely to hold in its largest pass, by those before it: what to make
    /// room for ahead, where a batch that grows from nothing is copied each
    /// time it outgrows what it has.
    #[doc(hidden)]
    pub fn likely_recorded(&self) -> [usize; 2] {
        self.lock().recorded
    }

    /// Told how many vertices and indices the largest pass of a finished
    /// recording holds, for [`Self::likely_recorded`].
    ///
    /// An eighth is let go at each smaller one and not all of it, since a
    /// frame may be several recordings, a small one between two large.
    #[doc(hidden)]
    pub fn note_recorded(&self, sizes: [usize; 2]) {
        let mut inner = self.lock();
        for (likely, size) in inner.recorded.iter_mut().zip(sizes) {
            *likely = size.max(*likely - likely.div_ceil(8));
        }
    }

    /// Whether `path` as `drawn` is worth looking up: not of a few straight sides,
    /// and not in a cache that can keep nothing.
    pub(crate) fn serves(&self, path: &Path, drawn: Drawn) -> bool {
        let least = match drawn {
            Drawn::Fill(_) => MIN_VERBS,
            Drawn::Stroke { .. } => MIN_STROKE_VERBS,
        };
        (path.verbs().len() >= least || is_curved(path))
            && self.budget / 4 > std::mem::size_of::<Entry>()
    }

    /// Copy `path` as `drawn` at `tolerance` into `out` if it is kept,
    /// and otherwise say whether it should be once it is made.
    pub(crate) fn get(
        &self,
        path: &Path,
        drawn: Drawn,
        tolerance: f32,
        out: &mut VertexBuffers,
    ) -> Lookup {
        let tolerance = tolerance_key(path, drawn, tolerance);
        let key = hash(path, drawn, tolerance);
        let mut inner = self.lock();
        inner.tick += 1;
        let tick = inner.tick;
        if let Some(entry) = inner.entries.get_mut(&key) {
            if entry.is(path, drawn, tolerance) {
                entry.used = tick;
                out.vertices.clear();
                out.vertices.extend_from_slice(&entry.vertices);
                out.indices.clear();
                out.indices.extend_from_slice(&entry.indices);
                inner.hits += 1;
                return Lookup::Hit;
            }
        }
        inner.misses += 1;
        // Kept the second time it is met. Zero stands for a slot never
        // used, so a path that hashes to it is never kept: one in 2^64.
        // The newest first, over itself where it is there and otherwise over
        // the oldest.
        let short = matches!(drawn, Drawn::Fill(_)) && path.verbs().len() < MIN_VERBS;
        let set = &mut inner.seen[usize::from(short)][(key >> (u64::BITS - SEEN_BITS)) as usize];
        let at = set.iter().position(|seen| seen.key == key);
        let before = at.filter(|_| key != 0).map(|at| set[at].tick);
        set[..=at.unwrap_or(SEEN_EACH - 1)].rotate_right(1);
        set[0] = Seen { key, tick };
        Lookup::Miss(before.map(|before| Token {
            key,
            drawn,
            tolerance,
            before,
        }))
    }

    /// Keep `made` as what `token` was given for, which is a drawing of
    /// `path`.
    pub(crate) fn put(&self, path: &Path, token: Token, made: &VertexBuffers) {
        let bytes = std::mem::size_of::<Entry>()
            + std::mem::size_of_val(path.verbs())
            + std::mem::size_of_val(path.points())
            + std::mem::size_of_val(made.vertices.as_slice())
            + std::mem::size_of_val(made.indices.as_slice());
        // One that is most of the budget would push out everything
        // else to be kept alone. Decided before anything is copied.
        if bytes > self.budget / 4 || !self.lock().make_room(bytes, token.before) {
            return;
        }
        // Copied with the lock let go.
        let mut entry = Entry {
            verbs: path.verbs().into(),
            points: path.points().into(),
            drawn: token.drawn,
            tolerance: token.tolerance,
            vertices: made.vertices.as_slice().into(),
            indices: made.indices.as_slice().into(),
            used: 0,
        };
        debug_assert_eq!(bytes, entry.bytes());
        let mut inner = self.lock();
        entry.used = inner.tick;
        // Another path's, where two hash alike: the newer one stays.
        if let Some(old) = inner.entries.insert(token.key, entry) {
            inner.bytes -= old.bytes();
        }
        inner.bytes += bytes;
        // Room made may have been taken by another thread meanwhile.
        if inner.bytes > inner.budget {
            inner.evict(u64::MAX, 0);
        }
    }
}

/// What a cache answered with.
pub(crate) enum Lookup {
    /// The triangles, copied out.
    Hit,
    /// Nothing, and where they are worth keeping, what to keep it under.
    Miss(Option<Token>),
}

/// A place in the cache, worked out when it was looked for.
pub(crate) struct Token {
    key: u64,
    drawn: Drawn,
    tolerance: u32,
    /// The lookup it was last met at before this one.
    before: u64,
}

impl Inner {
    /// Whether there is room for `bytes` more, for a path last met at `before`:
    /// with what is here, or by discarding what has not been used since then.
    ///
    /// What has been used since is wanted as often as the path is, and giving
    /// it up for the path gains nothing. Where a frame draws more than the
    /// budget holds, doing so discarded each path shortly before it was drawn
    /// again, and none was ever found; this way what is kept stays, and serves
    /// its share of every frame.
    ///
    /// Having found no room it says so without looking for as many lookups as
    /// there are entries, since looking is a walk over them.
    fn make_room(&mut self, bytes: usize, before: u64) -> bool {
        if self.bytes + bytes <= self.budget {
            return true;
        }
        if self.tick < self.full_until {
            return false;
        }
        self.evict(before, bytes);
        let room = self.bytes + bytes <= self.budget;
        if !room {
            self.full_until = self.tick + self.entries.len() as u64;
        }
        room
    }

    /// Discard what was used longest ago, and not since `before`, until three
    /// quarters of the budget is in use with `more` bytes to come: to the
    /// budget itself would be to do this again at the next path. Every entry is looked at and sorted, a third of a
    /// millisecond for ten thousand of them on a desktop, once for each
    /// quarter of the budget that is replaced; with paths kept only on a
    /// second sighting that is content changing, not a frame.
    fn evict(&mut self, before: u64, more: usize) {
        let mut by_age: Vec<(u64, u64, usize)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.used < before)
            .map(|(key, entry)| (entry.used, *key, entry.bytes()))
            .collect();
        by_age.sort_unstable();
        let keep = self.budget / 4 * 3;
        for (_, key, bytes) in by_age {
            if self.bytes + more <= keep {
                break;
            }
            self.entries.remove(&key);
            self.bytes -= bytes;
            self.evictions += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::PathBuilder;
    use crate::tessellate::Tessellator;

    /// A star of `points` points around `center`: concave, and one contour.
    fn star(center: Vec2, points: usize) -> Path {
        let mut b = PathBuilder::new();
        for i in 0..points * 2 {
            let angle = i as f32 * std::f32::consts::PI / points as f32;
            let radius = if i % 2 == 0 { 40.0 } else { 17.0 };
            let at = center + Vec2::new(angle.cos(), angle.sin()) * radius;
            if i == 0 {
                b.move_to(at);
            } else {
                b.line_to(at);
            }
        }
        b.close();
        b.build()
    }

    /// A closed outline with curves in it.
    fn blob(center: Vec2) -> Path {
        let mut b = PathBuilder::new();
        b.move_to(center + Vec2::new(30.0, 0.0));
        for i in 1..=6 {
            let angle = i as f32 * std::f32::consts::TAU / 6.0;
            let mid = angle - std::f32::consts::TAU / 12.0;
            b.quad_to(
                center + Vec2::new(mid.cos(), mid.sin()) * 12.0,
                center + Vec2::new(angle.cos(), angle.sin()) * 30.0,
            );
        }
        b.close();
        b.build()
    }

    /// Two squares, one inside the other and wound the same way: filled
    /// whole by one rule and as a frame by the other.
    fn nested(rule: FillRule) -> Path {
        let mut b = PathBuilder::new().with_fill_rule(rule);
        for half in [40.0, 15.0] {
            b.move_to(Vec2::new(-half, -half))
                .line_to(Vec2::new(half, -half))
                .line_to(Vec2::new(half, half))
                .line_to(Vec2::new(-half, half))
                .close();
        }
        b.build()
    }

    fn uncached(path: &Path, tolerance: f32) -> VertexBuffers {
        Tessellator::new().fill(path, tolerance).clone()
    }

    fn with(cache: &TessellationCache) -> Tessellator {
        let mut tessellator = Tessellator::new();
        tessellator.set_cache(Some(cache.clone()));
        tessellator
    }

    /// Fill `path` twice, which is what gets it kept.
    fn keep(tessellator: &mut Tessellator, path: &Path, tolerance: f32) -> VertexBuffers {
        tessellator.fill(path, tolerance);
        tessellator.fill(path, tolerance).clone()
    }

    /// A closed outline of cubics.
    fn cubics(center: Vec2) -> Path {
        let mut b = PathBuilder::new();
        b.move_to(center + Vec2::new(30.0, 0.0));
        for i in 1..=6 {
            let angle = i as f32 * std::f32::consts::TAU / 6.0;
            let at = |turn: f32, radius: f32| center + Vec2::new(turn.cos(), turn.sin()) * radius;
            b.cubic_to(at(angle - 0.8, 44.0), at(angle - 0.3, 9.0), at(angle, 30.0));
        }
        b.close();
        b.build()
    }

    #[test]
    fn a_fill_from_the_cache_is_the_fill() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let paths = [
            star(Vec2::ZERO, 12),
            star(Vec2::new(300.0, 20.0), 36),
            blob(Vec2::new(-50.0, 9.0)),
            cubics(Vec2::new(7.0, 9.0)),
            nested(FillRule::NonZero),
            nested(FillRule::EvenOdd),
        ];
        for round in 0..4 {
            for path in &paths {
                let want = uncached(path, 0.25);
                assert!(!want.indices.is_empty());
                assert_eq!(*tessellator.fill(path, 0.25), want, "round {round}");
            }
        }
        // Seen in the first round, kept in the second, answered after.
        let stats = cache.stats();
        assert_eq!((stats.misses, stats.hits), (12, 12));
        assert_eq!(stats.entries, 6);
        // And from another tessellator given the same cache.
        let mut other = with(&cache);
        assert_eq!(*other.fill(&paths[1], 0.25), uncached(&paths[1], 0.25));
        assert_eq!(cache.stats().hits, 13);
    }

    #[test]
    fn many_paths_drawn_in_turn_are_all_kept() {
        // A drawing repeated is its paths in the same order over and over.
        // Two that pushed each other out of what was seen were never kept.
        let paths: Vec<_> = (0..300)
            .map(|i| star(Vec2::new(i as f32 * 0.5, 0.0), 8))
            .collect();
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        for _ in 0..3 {
            for path in &paths {
                tessellator.fill(path, 0.25);
            }
        }
        let stats = cache.stats();
        assert_eq!((stats.entries, stats.misses, stats.hits), (300, 600, 300));

        // Lines that differ in one coordinate of their ends, as a chart's do.
        let line = |from: Vec2, to: Vec2| {
            let mut b = PathBuilder::new();
            b.move_to(from).line_to(to);
            b.build()
        };
        type Lines<'a> = &'a dyn Fn(f32) -> Path;
        let sets: [Lines; 4] = [
            &|i| line(Vec2::ZERO, Vec2::new(i, 50.0)),
            &|i| line(Vec2::new(100.0, 500.0), Vec2::new(100.0, i)),
            &|i| line(Vec2::new(i * 10.0, 0.0), Vec2::new(i * 10.0, 400.0)),
            &|i| line(Vec2::new(0.0, i * 10.0), Vec2::new(400.0, i * 10.0)),
        ];
        for (at, lines) in sets.iter().enumerate() {
            let cache = TessellationCache::new();
            let mut tessellator = with(&cache);
            for _ in 0..3 {
                for i in 0..300 {
                    tessellator.stroke(&lines(i as f32), &StrokeStyle::new(1.0), 0.25);
                }
            }
            assert_eq!(cache.stats().entries, 300, "lines of kind {at}");
        }
    }

    #[test]
    fn a_frame_of_more_than_the_budget_is_served_as_far_as_it_goes() {
        let one = {
            let cache = TessellationCache::new();
            keep(&mut with(&cache), &star(Vec2::ZERO, 20), 0.25);
            cache.stats().bytes
        };
        // Room for ten, and thirty drawn in turn.
        let cache = TessellationCache::with_budget(one * 10);
        let mut tessellator = with(&cache);
        let draw = |tessellator: &mut Tessellator, from: usize| {
            for i in from..from + 30 {
                let path = star(Vec2::new(i as f32, 0.0), 20);
                assert_eq!(*tessellator.fill(&path, 0.25), uncached(&path, 0.25));
            }
        };
        for _ in 0..3 {
            draw(&mut tessellator, 0);
        }
        let before = cache.stats();
        draw(&mut tessellator, 0);
        let after = cache.stats();
        assert_eq!(after.hits - before.hits, 10, "what was kept stays");
        assert_eq!(after.evictions, 0);
        // And another frame's paths take their places.
        for _ in 0..4 {
            draw(&mut tessellator, 1000);
        }
        let then = cache.stats();
        assert!(then.bytes <= then.budget && then.evictions >= 7, "{then:?}");
        assert!(then.hits - after.hits >= 7, "{then:?}");
    }

    #[test]
    fn dots_beyond_counting_do_not_keep_an_outline_from_being_kept() {
        let dot = |at: f32| {
            let mut b = PathBuilder::new();
            b.move_to(Vec2::new(at, 0.0))
                .quad_to(Vec2::new(at + 2.0, 1.0), Vec2::new(at, 2.0))
                .close();
            b.build()
        };
        let outline = star(Vec2::ZERO, 36);
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        // Each frame's in places of their own, and more than are remembered.
        for frame in 0..3 {
            for i in 0..12_000 {
                tessellator.fill(&dot((frame * 12_000 + i) as f32), 0.25);
            }
            let hits = cache.stats().hits;
            tessellator.fill(&outline, 0.25);
            assert_eq!(cache.stats().hits - hits, u64::from(frame == 2));
        }
        assert_eq!(cache.stats().entries, 1);
    }

    #[test]
    fn a_fill_seen_once_is_not_kept() {
        // What changes every frame is never seen twice, and costs the
        // cache nothing but the looking.
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        for i in 0..50 {
            let path = star(Vec2::new(i as f32, 0.0), 12);
            assert_eq!(*tessellator.fill(&path, 0.25), uncached(&path, 0.25));
        }
        let stats = cache.stats();
        assert_eq!((stats.entries, stats.bytes, stats.misses), (0, 0, 50));
    }

    #[test]
    fn the_two_fill_rules_of_one_outline_are_kept_apart() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let whole = keep(&mut tessellator, &nested(FillRule::NonZero), 0.25);
        let frame = keep(&mut tessellator, &nested(FillRule::EvenOdd), 0.25);
        assert_ne!(whole, frame);
        assert_eq!(*tessellator.fill(&nested(FillRule::NonZero), 0.25), whole);
        assert_eq!(*tessellator.fill(&nested(FillRule::EvenOdd), 0.25), frame);
        assert_eq!(cache.stats().hits, 2);
    }

    #[test]
    fn a_curve_is_kept_for_each_tolerance_and_a_polygon_once() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        for (count, curved) in [blob(Vec2::ZERO), cubics(Vec2::ZERO)].iter().enumerate() {
            let coarse = keep(&mut tessellator, curved, 2.0);
            let fine = keep(&mut tessellator, curved, 0.01);
            assert!(fine.vertices.len() > coarse.vertices.len());
            assert_eq!(*tessellator.fill(curved, 2.0), coarse);
            assert_eq!(*tessellator.fill(curved, 0.01), fine);
            assert_eq!(cache.stats().entries, 2 * (count + 1));
        }

        let straight = star(Vec2::ZERO, 9);
        let entries = cache.stats().entries;
        let hits = cache.stats().hits;
        let once = keep(&mut tessellator, &straight, 2.0);
        assert_eq!(*tessellator.fill(&straight, 0.01), once);
        assert_eq!(once, uncached(&straight, 0.01));
        assert_eq!(cache.stats().entries, entries + 1);
        assert_eq!(cache.stats().hits, hits + 1);
    }

    #[test]
    fn a_path_of_a_few_points_is_not_looked_up() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let mut b = PathBuilder::new();
        b.move_to(Vec2::ZERO)
            .line_to(Vec2::new(10.0, 0.0))
            .line_to(Vec2::new(10.0, 10.0))
            .line_to(Vec2::new(0.0, 10.0))
            .close();
        let square = b.build();
        for _ in 0..3 {
            assert_eq!(tessellator.fill(&square, 0.25).indices.len(), 6);
        }
        assert_eq!(cache.stats(), TessellationCache::new().stats());
    }

    #[test]
    fn a_short_path_with_a_curve_in_it_is_looked_up() {
        // Three verbs, and dozens of points once flattened. What a drawing is
        // mostly made of, and it was made again each time.
        let mut b = PathBuilder::new();
        b.move_to(Vec2::ZERO).cubic_to(
            Vec2::new(60.0, 10.0),
            Vec2::new(-20.0, 50.0),
            Vec2::new(40.0, 40.0),
        );
        b.close();
        let leaf = b.build();
        assert!(leaf.verbs().len() < MIN_VERBS);
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        for _ in 0..3 {
            assert_eq!(*tessellator.fill(&leaf, 0.05), uncached(&leaf, 0.05));
        }
        let stats = cache.stats();
        assert_eq!((stats.entries, stats.misses, stats.hits), (1, 2, 1));
    }

    #[test]
    fn what_a_recording_is_likely_to_hold_follows_those_before_it() {
        let cache = TessellationCache::new();
        assert_eq!(cache.likely_recorded(), [0, 0]);
        cache.note_recorded([800, 2400]);
        assert_eq!(cache.likely_recorded(), [800, 2400]);
        // A small one between two large takes little from it, and a run of
        // small ones takes it all.
        cache.note_recorded([4, 6]);
        assert_eq!(cache.likely_recorded(), [700, 2100]);
        cache.note_recorded([900, 100]);
        assert_eq!(cache.likely_recorded(), [900, 1837]);
        for _ in 0..80 {
            cache.note_recorded([4, 6]);
        }
        assert_eq!(cache.likely_recorded(), [4, 6]);
        cache.clear();
        assert_eq!(cache.likely_recorded(), [0, 0]);
    }

    #[test]
    fn a_path_that_differs_by_one_bit_is_another_path() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let first = star(Vec2::ZERO, 8);
        let moved = star(Vec2::new(f32::EPSILON, 0.0), 8);
        keep(&mut tessellator, &first, 0.25);
        assert_eq!(*tessellator.fill(&moved, 0.25), uncached(&moved, 0.25));
        assert_eq!(cache.stats().hits, 0);

        // Zero and negative zero are equal and are not the same bits.
        let zigzag = |zero: f32| {
            let mut b = PathBuilder::new();
            b.move_to(Vec2::new(zero, 0.0));
            for i in 1..9 {
                b.line_to(Vec2::new(
                    i as f32 * 5.0,
                    if i % 2 == 0 { 0.0 } else { 9.0 },
                ));
            }
            b.line_to(Vec2::new(20.0, -30.0)).close();
            b.build()
        };
        keep(&mut tessellator, &zigzag(0.0), 0.25);
        let hits = cache.stats().hits;
        tessellator.fill(&zigzag(-0.0), 0.25);
        assert_eq!(cache.stats().hits, hits, "another path");
        tessellator.fill(&zigzag(0.0), 0.25);
        assert_eq!(cache.stats().hits, hits + 1);
    }

    #[test]
    fn an_entry_under_another_path_s_hash_is_a_miss() {
        // Two paths that hash alike are not to be had on demand, so one's
        // fill is filed under the other's hash by hand.
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let first = star(Vec2::ZERO, 8);
        let second = star(Vec2::new(5.0, 5.0), 8);
        keep(&mut tessellator, &first, 0.25);
        let one = cache.stats().bytes;
        {
            let mut inner = cache.lock();
            let entry = inner
                .entries
                .remove(&hash(&first, Drawn::Fill(FillRule::NonZero), 0))
                .expect("kept");
            inner
                .entries
                .insert(hash(&second, Drawn::Fill(FillRule::NonZero), 0), entry);
        }
        let mut out = VertexBuffers::default();
        assert!(matches!(
            cache.get(&second, Drawn::Fill(FillRule::NonZero), 0.25, &mut out),
            Lookup::Miss(None)
        ));
        assert!(out.vertices.is_empty(), "nothing of the other path's");
        // And the tessellator fills it properly and files it over the other.
        assert_eq!(*tessellator.fill(&second, 0.25), uncached(&second, 0.25));
        assert_eq!(*tessellator.fill(&second, 0.25), uncached(&second, 0.25));
        let stats = cache.stats();
        assert_eq!(
            (stats.entries, stats.bytes),
            (1, one),
            "one took the other's place"
        );
        assert_eq!(stats.hits, 1);
    }

    #[test]
    fn the_budget_is_kept_by_discarding_what_was_used_longest_ago() {
        let one = {
            let cache = TessellationCache::new();
            keep(&mut with(&cache), &star(Vec2::ZERO, 20), 0.25);
            cache.stats().bytes
        };
        // Room for five and a bit.
        let cache = TessellationCache::with_budget(one * 5 + one / 2);
        let mut tessellator = with(&cache);
        let at = |i: usize| star(Vec2::new(i as f32 * 100.0, 0.0), 20);
        for i in 0..5 {
            keep(&mut tessellator, &at(i), 0.25);
        }
        assert_eq!(cache.stats().entries, 5);
        // The first is asked for again, so the second is the oldest.
        tessellator.fill(&at(0), 0.25);
        keep(&mut tessellator, &at(5), 0.25);
        let stats = cache.stats();
        assert!(stats.bytes <= stats.budget);
        assert_eq!(stats.evictions, 2, "down to three quarters");
        assert_eq!(stats.entries, 4);
        let hits = stats.hits;
        tessellator.fill(&at(0), 0.25);
        tessellator.fill(&at(5), 0.25);
        tessellator.fill(&at(4), 0.25);
        assert_eq!(cache.stats().hits, hits + 3, "the newest are kept");
        tessellator.fill(&at(1), 0.25);
        tessellator.fill(&at(2), 0.25);
        assert_eq!(cache.stats().hits, hits + 3, "the oldest went");
    }

    #[test]
    fn a_fill_too_large_for_the_budget_is_not_kept() {
        let cache = TessellationCache::with_budget(0);
        let mut tessellator = with(&cache);
        let path = star(Vec2::ZERO, 20);
        for _ in 0..3 {
            assert_eq!(*tessellator.fill(&path, 0.25), uncached(&path, 0.25));
        }
        // Not so much as looked for.
        assert_eq!(cache.stats(), TessellationCache::with_budget(0).stats());

        // A third of the budget is more than the quarter one fill may be.
        let one = {
            let cache = TessellationCache::new();
            keep(&mut with(&cache), &path, 0.25);
            cache.stats().bytes
        };
        let cache = TessellationCache::with_budget(one * 3);
        let mut tessellator = with(&cache);
        for _ in 0..3 {
            assert_eq!(*tessellator.fill(&path, 0.25), uncached(&path, 0.25));
        }
        assert_eq!((cache.stats().entries, cache.stats().misses), (0, 3));
        // And a quarter is enough.
        let cache = TessellationCache::with_budget(one * 4);
        keep(&mut with(&cache), &path, 0.25);
        assert_eq!(cache.stats().entries, 1);
    }

    #[test]
    fn clearing_discards_everything_and_the_cache_goes_on() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let path = star(Vec2::ZERO, 20);
        keep(&mut tessellator, &path, 0.25);
        cache.clear();
        assert_eq!((cache.stats().entries, cache.stats().bytes), (0, 0));
        for _ in 0..3 {
            assert_eq!(*tessellator.fill(&path, 0.25), uncached(&path, 0.25));
        }
        assert_eq!((cache.stats().entries, cache.stats().hits), (1, 1));
    }

    #[test]
    fn a_stroke_from_the_cache_is_the_stroke() {
        // Every part of the style, each beside a style that differs in it
        // alone, and the fill of the same path: all kept apart.
        let base = StrokeStyle::new(3.0);
        let styles = [
            base,
            StrokeStyle { width: 3.5, ..base },
            StrokeStyle {
                cap: LineCap::Round,
                ..base
            },
            StrokeStyle {
                cap: LineCap::Square,
                ..base
            },
            StrokeStyle {
                join: LineJoin::Round,
                ..base
            },
            StrokeStyle {
                join: LineJoin::Bevel,
                ..base
            },
            StrokeStyle {
                miter_limit: 9.0,
                ..base
            },
        ];
        // Open, so that it has caps, and sharp, so that the miter limit tells.
        let mut b = PathBuilder::new();
        b.move_to(Vec2::ZERO)
            .line_to(Vec2::new(40.0, 0.0))
            .line_to(Vec2::new(0.0, 12.0))
            .cubic_to(
                Vec2::new(10.0, 40.0),
                Vec2::new(30.0, -10.0),
                Vec2::new(50.0, 30.0),
            );
        let paths = [b.build(), star(Vec2::ZERO, 9), blob(Vec2::new(9.0, 4.0))];
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let plain = |path, style| Tessellator::new().stroke(path, style, 0.1).clone();
        for (i, style) in styles.iter().enumerate() {
            for other in &styles[..i] {
                assert_ne!(plain(&paths[0], style), plain(&paths[0], other));
            }
        }
        for round in 0..3 {
            for path in &paths {
                for style in &styles {
                    let made = tessellator.stroke(path, style, 0.1).clone();
                    assert_eq!(made, plain(path, style), "round {round}, {style:?}");
                }
                assert_eq!(*tessellator.fill(path, 0.1), uncached(path, 0.1));
            }
        }
        let kept = paths.len() * (styles.len() + 1);
        let stats = cache.stats();
        assert_eq!(stats.entries, kept);
        assert_eq!((stats.misses, stats.hits), (2 * kept as u64, kept as u64));
    }

    #[test]
    fn a_stroke_is_kept_for_each_tolerance_even_of_straight_lines() {
        // A round join is an arc, however straight the lines it joins.
        let round = StrokeStyle {
            join: LineJoin::Round,
            ..StrokeStyle::new(12.0)
        };
        let path = star(Vec2::ZERO, 9);
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        for _ in 0..3 {
            for tolerance in [1.0, 0.01] {
                assert_eq!(
                    *tessellator.stroke(&path, &round, tolerance),
                    *Tessellator::new().stroke(&path, &round, tolerance)
                );
            }
        }
        assert_eq!((cache.stats().entries, cache.stats().hits), (2, 2));
    }

    #[test]
    fn a_stroke_that_is_not_tessellated_is_not_kept() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let path = star(Vec2::ZERO, 9);
        for width in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            for _ in 0..3 {
                let stroke = tessellator.stroke(&path, &StrokeStyle::new(width), 0.1);
                assert!(stroke.vertices.is_empty() && stroke.indices.is_empty());
            }
        }
        assert_eq!(cache.stats(), TessellationCache::new().stats());
    }

    #[test]
    fn a_path_that_is_not_tessellated_is_not_kept() {
        let cache = TessellationCache::new();
        let mut tessellator = with(&cache);
        let mut b = PathBuilder::new();
        b.move_to(Vec2::ZERO);
        for i in 0..10 {
            b.line_to(Vec2::new(i as f32, f32::NAN));
        }
        b.close();
        let path = b.build();
        for _ in 0..3 {
            assert!(tessellator.fill(&path, 0.25).indices.is_empty());
        }
        assert_eq!(cache.stats(), TessellationCache::new().stats());
    }
}
