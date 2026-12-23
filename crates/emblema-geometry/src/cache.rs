//! Fills kept from one frame to the next.
//!
//! A recording is tessellated geometry, and a canvas lives for one frame, so
//! a path that does not change is flattened and triangulated again every
//! frame it is drawn in. For a rectangle that is nothing. For a concave
//! outline it is most of what the frame costs the CPU: a hundred and sixty
//! stars of seventy-two points take 4 ms to record on a Raspberry Pi 5 and
//! 1.6 ms to draw.
//!
//! This keeps what the tessellator made, in path space, under the path that
//! made it. The key is the path itself and the flattening tolerance, compared
//! in full: a hash finds the entry and the verbs and points confirm it, so a
//! collision is a miss and never another path's triangles.
//!
//! **What changes the key.** Any point or verb, the fill rule, and for a path
//! with curves the tolerance, which follows the scale it is drawn at: a curve
//! animated through scales is tessellated at each. A path of straight lines
//! flattens to itself at any tolerance, and is kept once. The transform is
//! applied after, and is not part of it.
//!
//! **What is not kept.** Paths of a few points, whose triangles are quicker
//! to make than to look up; strokes; a fill larger than a quarter of the
//! budget; and a fill seen once. A path is kept the second time it is
//! filled, so that one that changes every frame, a shape in the middle of an
//! animation or a curve whose scale is moving, costs a hash and no more,
//! and pushes out nothing that is being used.

use crate::path::{FillRule, Path, Verb};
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

/// Fewer verbs than this and a fill is not looked up: a rectangle or a
/// triangle is a fan of its own points, and making it is cheaper than
/// hashing it.
const MIN_VERBS: usize = 7;

/// Fills kept across frames, shared by every [`crate::Tessellator`] it is
/// given to.
///
/// Cloning gives another handle on the same cache. It holds up to about its
/// budget in bytes, counting each fill's triangles and its key and not the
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
    /// Fills kept now.
    pub entries: usize,
    /// Their size, keys included.
    pub bytes: usize,
    /// The most [`Self::bytes`] may be.
    pub budget: usize,
    /// Fills answered from the cache.
    pub hits: u64,
    /// Fills that were looked for, not found, and tessellated.
    pub misses: u64,
    /// Fills discarded to stay within the budget.
    pub evictions: u64,
}

/// How many hashes of fills seen once are remembered. One slot a hash, so a
/// newer one takes an older one's place, and a path met again after that
/// is taken for new: it is kept one fill later than it might have been.
const SEEN: usize = 1024;

struct Inner {
    entries: HashMap<u64, Entry>,
    /// The hash of a fill that was looked for and not kept, by its low
    /// bits: what says the next one like it is worth keeping.
    seen: Box<[u64; SEEN]>,
    bytes: usize,
    budget: usize,
    /// Counts lookups, so that the entry used longest ago has the least.
    tick: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

struct Entry {
    verbs: Box<[Verb]>,
    points: Box<[Vec2]>,
    rule: FillRule,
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

    /// Whether this is the fill of `path` at `tolerance`, bit for bit. Bits
    /// and not values, so that a path holding a NaN, which equals nothing,
    /// still finds itself, and zero and negative zero stay two paths.
    fn is(&self, path: &Path, tolerance: u32) -> bool {
        self.tolerance == tolerance
            && self.rule == path.fill_rule()
            && *self.verbs == *path.verbs()
            && self.points.len() == path.points().len()
            && self
                .points
                .iter()
                .zip(path.points())
                .all(|(a, b)| a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits())
    }
}

/// The tolerance as it enters the key: the one given for a path with a
/// curve in it, and nothing for a path of lines, which flattens to itself.
fn tolerance_key(path: &Path, tolerance: f32) -> u32 {
    let curved = path
        .verbs()
        .iter()
        .any(|verb| matches!(verb, Verb::QuadTo | Verb::CubicTo));
    if curved {
        tolerance.to_bits()
    } else {
        0
    }
}

fn hash(path: &Path, tolerance: u32) -> u64 {
    // FxHash's step. The key is the caller's own geometry and a miss costs
    // one tessellation, so there is nothing here for a keyed hash to defend.
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut state = 0u64;
    let mut add = |word: u64| state = (state.rotate_left(5) ^ word).wrapping_mul(SEED);
    add(u64::from(tolerance));
    add(match path.fill_rule() {
        FillRule::NonZero => 1,
        FillRule::EvenOdd => 2,
    });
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

    /// An empty cache that holds up to `bytes`. No one fill of more than
    /// a quarter of that is kept, and nothing is by one of no bytes.
    pub fn with_budget(bytes: usize) -> Self {
        Self {
            budget: bytes,
            inner: Arc::new(Mutex::new(Inner {
                entries: HashMap::new(),
                seen: Box::new([0; SEEN]),
                bytes: 0,
                budget: bytes,
                tick: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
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
        inner.seen.fill(0);
        inner.bytes = 0;
    }

    /// A panic while the lock was held leaves entries that are each whole
    /// or absent, and a count of bytes that may be off by the one being
    /// added; nothing a fill reads through is half made.
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a fill of `path` is worth looking up: not of a few points,
    /// and not in a cache that can keep nothing.
    pub(crate) fn serves(&self, path: &Path) -> bool {
        path.verbs().len() >= MIN_VERBS && self.budget / 4 > std::mem::size_of::<Entry>()
    }

    /// Copy the fill of `path` at `tolerance` into `out` if it is kept,
    /// and otherwise say whether it should be once it is made.
    pub(crate) fn get(&self, path: &Path, tolerance: f32, out: &mut VertexBuffers) -> Lookup {
        let tolerance = tolerance_key(path, tolerance);
        let key = hash(path, tolerance);
        let mut inner = self.lock();
        inner.tick += 1;
        let tick = inner.tick;
        if let Some(entry) = inner.entries.get_mut(&key) {
            if entry.is(path, tolerance) {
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
        let slot = key as usize % SEEN;
        let again = key != 0 && inner.seen[slot] == key;
        inner.seen[slot] = key;
        Lookup::Miss(again.then_some(Token { key, tolerance }))
    }

    /// Keep `made` as the fill `token` was given for, which is that of
    /// `path`.
    pub(crate) fn put(&self, path: &Path, token: Token, made: &VertexBuffers) {
        let bytes = std::mem::size_of::<Entry>()
            + std::mem::size_of_val(path.verbs())
            + std::mem::size_of_val(path.points())
            + std::mem::size_of_val(made.vertices.as_slice())
            + std::mem::size_of_val(made.indices.as_slice());
        // One fill that is most of the budget would push out everything
        // else to be kept alone. Decided before anything is copied.
        if bytes > self.budget / 4 {
            return;
        }
        // Copied before the lock is taken.
        let mut entry = Entry {
            verbs: path.verbs().into(),
            points: path.points().into(),
            rule: path.fill_rule(),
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
        if inner.bytes > inner.budget {
            inner.evict();
        }
    }
}

/// What a cache answered a fill with.
pub(crate) enum Lookup {
    /// The fill, copied out.
    Hit,
    /// Nothing, and where the fill is worth keeping, what to keep it under.
    Miss(Option<Token>),
}

/// A fill's place in the cache, worked out when it was looked for.
pub(crate) struct Token {
    key: u64,
    tolerance: u32,
}

impl Inner {
    /// Discard what was used longest ago until three quarters of the budget
    /// is in use: to the budget itself would be to do this again at the
    /// next fill. Every entry is looked at and sorted, a third of a
    /// millisecond for ten thousand of them on a desktop, once for each
    /// quarter of the budget that is replaced; with fills kept only on a
    /// second sighting that is content changing, not a frame.
    fn evict(&mut self) {
        let mut by_age: Vec<(u64, u64, usize)> = self
            .entries
            .iter()
            .map(|(key, entry)| (entry.used, *key, entry.bytes()))
            .collect();
        by_age.sort_unstable();
        let keep = self.budget / 4 * 3;
        for (_, key, bytes) in by_age {
            if self.bytes <= keep {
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
            let entry = inner.entries.remove(&hash(&first, 0)).expect("kept");
            inner.entries.insert(hash(&second, 0), entry);
        }
        let mut out = VertexBuffers::default();
        assert!(matches!(
            cache.get(&second, 0.25, &mut out),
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
