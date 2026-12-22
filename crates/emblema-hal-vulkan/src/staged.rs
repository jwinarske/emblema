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

/// The most the idle buffers may hold between them, in bytes: room for the
/// pixels of one 3840x2160 texture, the largest upload likely to repeat. It
/// was 64 MiB at first, and an application that loads many images of many
/// sizes held nearly all of it: Wonderous on a Mali-G57 went from 32 MiB of
/// host memory at its most to 56 to 64.
pub(crate) const IDLE_BYTES: u64 = 32 << 20;

/// How many submissions may finish without a buffer before it is freed. A
/// frame is one or a few submissions, so this is a quarter of a second or
/// more of an animation: long enough for a frame's buffers to be there for
/// the next, and not for an image's staging to outlast the page it loaded
/// with.
pub(crate) const IDLE_SUBMISSIONS: u64 = 64;

/// The size a buffer for `size` bytes is made at.
///
/// A power of two up to 4 MiB, where sizes vary from frame to frame and a
/// buffer twice too large costs little; a multiple of 4 MiB above, where a
/// texture's pixels are the same size every time and doubling would not be
/// little.
pub(crate) fn capacity_for(size: u64) -> u64 {
    const STEP: u64 = 4 << 20;
    if size <= STEP {
        size.max(256).next_power_of_two()
    } else {
        size.div_ceil(STEP) * STEP
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_rounded_to_one_of_a_few() {
        assert_eq!(capacity_for(0), 256);
        assert_eq!(capacity_for(1), 256);
        assert_eq!(capacity_for(257), 512);
        assert_eq!(capacity_for(4 << 20), 4 << 20);
        assert_eq!(capacity_for((4 << 20) + 1), 8 << 20);
        // A 4K texture's pixels: 31.6 MiB, kept at 32 and not at 64.
        assert_eq!(capacity_for(3840 * 2160 * 4), 32 << 20);
        assert_eq!(capacity_for((32 << 20) + 1), 36 << 20);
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
