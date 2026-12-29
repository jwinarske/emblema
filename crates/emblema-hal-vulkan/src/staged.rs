//! Upload buffers kept between submissions.
//!
//! Every pass uploads its vertices, its indices and its materials, and every
//! texture write its pixels, each through a buffer of its own that lives for
//! one submission. Made and freed each time, that is a buffer created, memory
//! allocated and bound, and all of it undone, three times a pass; and where a
//! buffer is over half of an allocator block, a block taken from the driver
//! and given back for one upload (#512).
//!
//! A buffer whose submission has finished is kept here instead and handed to
//! the next upload of its size. Sizes are rounded up to a few, so that a frame
//! whose geometry grew a little still finds last frame's buffer.

use crate::kept::IDLE_SUBMISSIONS as READBACK_SUBMISSIONS;
use std::time::{Duration, Instant};

/// The most the idle buffers may hold between them, in bytes: room for the
/// pixels of one 3840x2160 texture, the largest upload likely to repeat. It
/// was 64 MiB at first, and an application that loads many images of many
/// sizes held nearly all of it: Wonderous on a Mali-G57 went from 32 MiB of
/// host memory at its most to 56 to 64.
pub(crate) const IDLE_BYTES: u64 = 32 << 20;

/// How many submissions may finish without a buffer before it is freed. A
/// frame is one or a few submissions, so this is a few frames: long enough
/// for a frame's buffers to be there for the next, and not for an image's
/// staging to outlast the page it loaded with.
pub(crate) const IDLE_SUBMISSIONS: u64 = 16;

/// How long the buffer kept for the next readback goes unused before it may
/// be freed. Exports come at the pace of whoever asks for them, a picture
/// every few seconds, and not at that of frames: at the second a pass's
/// buffers are kept, each of those made its buffer again.
pub(crate) const READBACK_TIME: Duration = Duration::from_secs(10);

/// The size a buffer for `size` bytes is made at.
///
/// Four sizes to each doubling up to 4 MiB, where sizes vary from frame to
/// frame: a frame whose geometry grew a little still finds last frame's
/// buffer, and a buffer is at most a quarter larger than what it holds. Plain
/// powers of two made it up to twice as large, and a gallery's 4 MiB of host
/// memory became 8. A multiple of 1 MiB above, where a texture's pixels are
/// the same size every time.
pub(crate) fn capacity_for(size: u64) -> u64 {
    const LARGE: u64 = 4 << 20;
    const STEP: u64 = 1 << 20;
    if size > LARGE {
        return size.div_ceil(STEP) * STEP;
    }
    let size = size.max(256);
    let above = size.next_power_of_two();
    // The four sizes in the doubling that ends at `above`.
    let quarter = above / 8;
    let below = above / 2;
    below + (size - below).div_ceil(quarter) * quarter
}

struct Entry<T> {
    item: T,
    capacity: u64,
    /// The count of finished submissions when it was given back.
    given: u64,
}

/// The buffers no submission is using, by the size they were made at.
///
/// In the order they were given back, so the longest unused is first.
pub(crate) struct Idle<T> {
    entries: std::collections::VecDeque<Entry<T>>,
    bytes: u64,
    /// Submissions finished so far.
    finished: u64,
}

impl<T> Default for Idle<T> {
    fn default() -> Self {
        Self {
            entries: std::collections::VecDeque::new(),
            bytes: 0,
            finished: 0,
        }
    }
}

impl<T> Idle<T> {
    /// A kept buffer of exactly `capacity`, the one used most recently.
    pub(crate) fn take(&mut self, capacity: u64) -> Option<T> {
        let at = self.entries.iter().rposition(|e| e.capacity == capacity)?;
        let entry = self.entries.remove(at)?;
        self.bytes -= entry.capacity;
        Some(entry.item)
    }

    /// Keeps a buffer its submission has finished with, and returns the ones
    /// to free for it: the longest unused, until what is kept fits
    /// [`IDLE_BYTES`], or the buffer itself where it alone does not.
    #[must_use]
    pub(crate) fn give(&mut self, item: T, capacity: u64) -> Vec<T> {
        if capacity > IDLE_BYTES {
            return vec![item];
        }
        self.entries.push_back(Entry {
            item,
            capacity,
            given: self.finished,
        });
        self.bytes += capacity;
        let mut freed = Vec::new();
        while self.bytes > IDLE_BYTES {
            let Some(entry) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= entry.capacity;
            freed.push(entry.item);
        }
        freed
    }

    /// Counts a finished submission, and returns the buffers that more than
    /// [`IDLE_SUBMISSIONS`] have finished without. Nothing is allocated where
    /// none has, which is nearly every time.
    #[must_use]
    pub(crate) fn tick(&mut self) -> Vec<T> {
        self.finished += 1;
        let mut freed = Vec::new();
        while let Some(first) = self.entries.front() {
            if self.finished - first.given <= IDLE_SUBMISSIONS {
                break;
            }
            let Some(entry) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= entry.capacity;
            freed.push(entry.item);
        }
        freed
    }

    /// Everything kept, to free.
    #[must_use]
    pub(crate) fn drain(&mut self) -> Vec<T> {
        self.bytes = 0;
        self.entries.drain(..).map(|e| e.item).collect()
    }

    /// Whether nothing is kept.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// What the kept buffers hold between them, in bytes.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// The buffer the last readback was copied into, kept for the next.
///
/// One, since reads that repeat do so at one size, and with one that nothing
/// waits for (`crate::readback`) each has its own until it is over: an application exporting
/// what it shows, or a test. Made and freed each time, a buffer that no block
/// had room for was a block taken from the driver and given back for each
/// read: on a Raspberry Pi 5, 7 MiB read with 16 MiB blocks took 14.0 ms, and
/// 5.9 where a block had room.
///
/// It goes after [`READBACK_TIME`], and as many submissions as a pass's
/// buffers do, and not after an upload's 16, which an application that is
/// animating makes in less time than it takes to export one picture and start
/// on the next.
pub(crate) struct Readback<T> {
    kept: Option<Entry<T>>,
    /// Submissions finished so far.
    finished: u64,
    /// When a submission first finished with the kept one idle, or a caller
    /// with none to make first asked.
    idle_since: Option<Instant>,
    /// Buffers made for readbacks: what a test tells one used again by.
    #[cfg(test)]
    pub(crate) made: u64,
}

impl<T> Default for Readback<T> {
    fn default() -> Self {
        Self {
            kept: None,
            finished: 0,
            idle_since: None,
            #[cfg(test)]
            made: 0,
        }
    }
}

impl<T> Readback<T> {
    /// The kept buffer if it is of exactly `capacity`; otherwise it stays, for
    /// [`Self::drain`] to free before another is made.
    pub(crate) fn take(&mut self, capacity: u64) -> Option<T> {
        self.kept
            .take_if(|e| e.capacity == capacity)
            .map(|e| e.item)
    }

    /// Keeps a buffer whose readback has finished, and returns the one to free
    /// for it: the one kept before, or itself where it is over [`IDLE_BYTES`].
    #[must_use]
    pub(crate) fn give(&mut self, item: T, capacity: u64) -> Option<T> {
        if capacity > IDLE_BYTES {
            return Some(item);
        }
        self.idle_since = None;
        self.kept
            .replace(Entry {
                item,
                capacity,
                given: self.finished,
            })
            .map(|e| e.item)
    }

    /// Counts a submission that finished by `now`, and returns the buffer if
    /// it has been unused for long enough.
    #[must_use]
    pub(crate) fn tick(&mut self, now: Instant) -> Option<T> {
        self.finished += 1;
        let given = self.kept.as_ref()?.given;
        let since = *self.idle_since.get_or_insert(now);
        if self.finished - given > READBACK_SUBMISSIONS
            && now.saturating_duration_since(since) >= READBACK_TIME
        {
            return self.drain();
        }
        None
    }

    /// For a caller that submits nothing: the buffer, if it has been unused
    /// for long enough by the time alone, or how much longer it stays.
    pub(crate) fn rest(&mut self, now: Instant) -> (Option<T>, Option<Duration>) {
        if self.kept.is_none() {
            return (None, None);
        }
        let since = *self.idle_since.get_or_insert(now);
        let left = READBACK_TIME.saturating_sub(now.saturating_duration_since(since));
        if left.is_zero() {
            return (self.drain(), None);
        }
        (None, Some(left))
    }

    /// The kept buffer, to free.
    #[must_use]
    pub(crate) fn drain(&mut self) -> Option<T> {
        self.kept.take().map(|e| e.item)
    }

    /// What the kept buffer holds, in bytes.
    pub(crate) fn bytes(&self) -> u64 {
        self.kept.as_ref().map_or(0, |e| e.capacity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_readback_buffer_goes_to_the_next_of_its_size_only() {
        let mut kept = Readback::default();
        assert_eq!(kept.take(512), None);
        assert_eq!(kept.give("a", 512), None);
        assert_eq!(kept.take(1024), None);
        assert_eq!(kept.bytes(), 512, "a miss leaves it");
        assert_eq!(kept.take(512), Some("a"));
        assert_eq!(kept.bytes(), 0);
    }

    #[test]
    fn one_readback_buffer_is_kept_and_none_too_large() {
        let mut kept = Readback::default();
        assert_eq!(kept.give("a", 512), None);
        assert_eq!(kept.give("b", 1024), Some("a"));
        assert_eq!(kept.give("huge", IDLE_BYTES + 1), Some("huge"));
        assert_eq!(kept.bytes(), 1024);
        assert_eq!(kept.drain(), Some("b"));
        assert_eq!(kept.drain(), None);
    }

    /// By the time alone where nothing is submitted, counted from the first
    /// that finished or asked after its last use.
    #[test]
    fn a_readback_buffer_goes_by_time_where_nothing_is_submitted() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut kept = Readback::default();
        assert_eq!(kept.rest(start), (None, None));
        assert_eq!(kept.give("a", 512), None);
        assert_eq!(kept.tick(start), None);
        assert_eq!(
            kept.rest(start + second),
            (None, Some(READBACK_TIME - second))
        );
        // Used again, it has all of its time again.
        assert_eq!(kept.take(512), Some("a"));
        assert_eq!(kept.rest(start + READBACK_TIME), (None, None));
        assert_eq!(kept.give("a", 512), None);
        let later = start + READBACK_TIME * 2;
        assert_eq!(kept.rest(later), (None, Some(READBACK_TIME)));
        // An earlier time than the first is no time at all.
        assert_eq!(kept.rest(start), (None, Some(READBACK_TIME)));
        assert_eq!(kept.rest(later + READBACK_TIME), (Some("a"), None));
        assert_eq!(kept.bytes(), 0);
    }

    /// Both many submissions and a time, and a use starts both again.
    #[test]
    fn a_readback_buffer_unused_for_long_enough_is_freed() {
        let start = Instant::now();
        let mut kept = Readback::default();
        assert_eq!(kept.tick(start), None);
        assert_eq!(kept.give("a", 512), None);
        for _ in 0..=READBACK_SUBMISSIONS {
            assert_eq!(kept.tick(start), None, "many submissions in no time");
        }
        let a = kept.take(512).expect("still kept");
        assert_eq!(kept.give(a, 512), None);
        let later = start + READBACK_TIME;
        for _ in 0..READBACK_SUBMISSIONS {
            assert_eq!(kept.tick(later), None, "a use starts the time again");
        }
        assert_eq!(kept.tick(later), None);
        assert_eq!(kept.tick(later + READBACK_TIME), Some("a"));
        assert_eq!(kept.bytes(), 0);
    }

    #[test]
    fn a_size_is_rounded_to_one_of_a_few() {
        assert_eq!(capacity_for(0), 256);
        assert_eq!(capacity_for(1), 256);
        assert_eq!(capacity_for(256), 256);
        assert_eq!(capacity_for(257), 320);
        assert_eq!(capacity_for(320), 320);
        assert_eq!(capacity_for(321), 384);
        assert_eq!(capacity_for(449), 512);
        assert_eq!(capacity_for(512), 512);
        assert_eq!(capacity_for((1 << 20) + 1), (1 << 20) + (1 << 18));
        assert_eq!(capacity_for(4 << 20), 4 << 20);
        assert_eq!(capacity_for((4 << 20) + 1), 5 << 20);
        // A 4K texture's pixels: 31.6 MiB, kept at 32.
        assert_eq!(capacity_for(3840 * 2160 * 4), 32 << 20);
    }

    /// Never smaller than what it holds, and never more than a quarter larger
    /// past the least size.
    #[test]
    fn a_buffer_is_at_most_a_quarter_larger_than_what_it_holds() {
        let mut size = 1u64;
        while size < 64 << 20 {
            for size in [size - 1, size, size + 1, size + size / 3] {
                let capacity = capacity_for(size);
                assert!(capacity >= size, "{size} in {capacity}");
                if size >= 256 {
                    assert!(capacity * 4 <= size * 5 + 4, "{size} in {capacity}");
                }
                assert_eq!(capacity_for(capacity), capacity, "{capacity} is a size");
            }
            size *= 2;
        }
    }

    #[test]
    fn a_kept_buffer_goes_to_the_next_of_its_size_only() {
        let mut idle = Idle::default();
        assert!(idle.give("a", 512).is_empty());
        assert!(idle.give("b", 1024).is_empty());
        assert_eq!(idle.bytes(), 1536);
        assert_eq!(idle.take(256), None);
        assert_eq!(idle.take(1024), Some("b"));
        assert_eq!(idle.take(1024), None);
        assert_eq!(idle.bytes(), 512);
    }

    #[test]
    fn the_most_recently_used_of_a_size_is_taken_first() {
        let mut idle = Idle::default();
        assert!(idle.give("old", 512).is_empty());
        assert!(idle.give("new", 512).is_empty());
        assert_eq!(idle.take(512), Some("new"));
    }

    #[test]
    fn what_is_kept_is_held_to_a_size_by_freeing_the_longest_unused() {
        let mut idle = Idle::default();
        let half = IDLE_BYTES / 2;
        assert!(idle.give("a", half).is_empty());
        assert!(idle.give("b", half).is_empty());
        assert_eq!(idle.give("c", 4 << 20), ["a"]);
        assert_eq!(idle.bytes(), half + (4 << 20));
        // One too large to keep at all is handed straight back.
        assert_eq!(idle.give("huge", IDLE_BYTES + 1), ["huge"]);
        assert_eq!(idle.bytes(), half + (4 << 20));
        // And the pixels of a 4K texture are not too large.
        assert!(capacity_for(3840 * 2160 * 4) <= IDLE_BYTES);
    }

    #[test]
    fn a_buffer_unused_for_long_enough_is_freed() {
        let mut idle = Idle::default();
        assert!(idle.give("a", 512).is_empty());
        for _ in 0..IDLE_SUBMISSIONS {
            assert!(idle.tick().is_empty());
        }
        // Used and given back: its count starts again.
        let a = idle.take(512).expect("still kept");
        assert!(idle.give(a, 512).is_empty());
        assert!(idle.give("b", 1024).is_empty());
        for _ in 0..IDLE_SUBMISSIONS {
            assert!(idle.tick().is_empty());
        }
        assert_eq!(idle.tick(), ["a", "b"]);
        assert_eq!(idle.bytes(), 0);
        assert!(idle.is_empty());
        assert!(idle.drain().is_empty());
    }

    /// One submission's buffers, however many, are all there for the next.
    #[test]
    fn a_submission_of_many_buffers_keeps_them_all() {
        let mut idle = Idle::default();
        for round in 0..3 {
            let taken: Vec<u32> = (0..1000).filter_map(|_| idle.take(256)).collect();
            assert_eq!(taken.len(), if round == 0 { 0 } else { 1000 });
            for n in 0..1000 {
                assert!(idle.give(n, 256).is_empty());
            }
            assert!(idle.tick().is_empty());
        }
    }
}
