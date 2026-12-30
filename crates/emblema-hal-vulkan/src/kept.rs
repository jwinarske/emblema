//! A pass's transient attachments, kept from one submission to the next.
//!
//! A multisampled pass renders into a color buffer it resolves out of, and a
//! clipped one into a stencil buffer; neither is read after the pass. They were
//! allocated and freed inside every submission, which costs nothing a desktop
//! driver notices and several milliseconds a frame on a small one: on a
//! PowerVR BXE-4-32 at 1280x720 and four samples, 2.3 ms to make the two and
//! 1.2 ms to free them, of a 16.7 ms frame.
//!
//! A frame loop submits the same pass again and again, so the buffers one
//! submission used are the ones the next uses. They are kept by what makes one
//! usable in place of another: extent and sample count, and for a stencil
//! buffer its format.
//!
//! A color buffer serves every format whose texel is as large
//! ([`ColorBuffer`]): the memory is what costs, 9 ms to take from the driver
//! for 1280x1440 at four samples on a Raspberry Pi 5, and an image of another
//! format bound to it is next to nothing. Without that a picture drawn in
//! eight bits between frames of a ten-bit display made a buffer of its own,
//! and made it again whenever the last had been idle for long enough to go.
//!
//! # Shared by the submissions in flight
//!
//! Every pass clears these at its start and discards them at its end, so no
//! pass reads what another left, and the render pass orders each pass's
//! writes to them after those of every pass submitted before it on the queue
//! (`build_render_pass`'s dependency from outside the pass). So frames in
//! flight use one buffer of a key between them, where each had its own: a
//! frame loop three deep at 3840x2160 and four samples held three of each, a
//! multisample buffer and a stencil buffer of 127 MiB apiece, 760 MiB where
//! 254 does, and a Pi 5 took 80 ms to make each one more in the frame that
//! first needed it.
//!
//! A buffer counts the submissions using it, and is freed only once none is.
//! Reads not waited for can each keep others in use, of other sizes, and what
//! they take together is bounded: see `recorded::pass_buffer_bytes`.
//!
//! Where the device has lazily allocated memory the buffers are given it
//! (`VulkanContext::bind_lazily_allocated`), and a tiling GPU then backs
//! none of what is counted here. Making and freeing them still costs what
//! it did, which is what keeping them is for.
//!
//! # Which are kept
//!
//! A buffer here is the size of its target times its sample count, 33 MB for a
//! 1920x1080 target at four samples, so keeping one per size ever drawn would
//! hold memory nothing uses. Keeping a fixed few is no better: at two, a frame
//! with layers of three sizes made all of them again every frame.
//!
//! So what a frame used is kept for the next, up to
//! `recorded::SIZES_RECORDED`, the most one submission holds, and two things
//! bound it. Making a buffer where more than [`CAPACITY`] are idle first frees
//! one of them, the least recently used: a frame whose sizes all repeat makes
//! none and loses none, and one whose layers change size replaces old buffers
//! with new, with at most [`CAPACITY`] stale ones beside what it uses. And a
//! buffer that [`IDLE_SUBMISSIONS`] have finished without, over at least
//! [`IDLE_TIME`], is freed, where a size drawn once stayed until another
//! pushed it out.
//!
//! Except a buffer of a size its caller holds
//! (`VulkanContext::hold_pass_buffers`): neither bound applies to it, nor is it
//! counted for them.

use crate::recorded::SIZES_RECORDED;
use crate::resource::VulkanTexture;
use ash::vk;
use emblema_hal::{Extent2D, PixelFormat};
use std::time::{Duration, Instant};

/// How many buffers of each kind may be idle while another is made.
pub(crate) const CAPACITY: usize = 2;

/// How many submissions finish without a buffer before it may be freed: about
/// a second of frames.
pub(crate) const IDLE_SUBMISSIONS: u64 = 60;

/// And for how long it has been idle by then. A submission is not always a
/// frame: each texture written and waited for is one, and a page of images
/// loaded between two frames would take every buffer from the second.
pub(crate) const IDLE_TIME: Duration = Duration::from_secs(1);

/// What makes one multisample color buffer usable in place of another, where
/// it has, or can be given, an image of the format wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColorKey {
    pub extent: Extent2D,
    pub samples: u32,
}

/// A multisample color buffer: memory, and an image of each format drawn
/// through it.
///
/// The images alias. No pass reads what another left, each beginning from an
/// undefined layout and a clear and ending with a discard, and the render
/// pass orders its writes after every earlier pass's by stage and access and
/// not by image, so passes of two formats share it as two of one do.
pub(crate) struct ColorBuffer {
    /// The first image, which has the memory.
    pub(crate) texture: VulkanTexture,
    pub(crate) view: vk::ImageView,
    /// Images of other formats, bound to the same memory.
    pub(crate) others: Vec<(PixelFormat, vk::Image, vk::ImageView)>,
}

impl ColorBuffer {
    /// The bytes it takes of the blocks: none where its memory is lazily
    /// allocated.
    pub(crate) fn pooled_size(&self) -> u64 {
        self.texture.pooled_size().unwrap_or(0)
    }

    /// The view to draw `format` through, if there is an image of it.
    pub(crate) fn view_of(&self, format: PixelFormat) -> Option<vk::ImageView> {
        if self.texture.format() == format {
            return Some(self.view);
        }
        self.others
            .iter()
            .find(|(of, _, _)| *of == format)
            .map(|(_, _, view)| *view)
    }
}

/// What makes one stencil buffer usable in place of another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StencilKey {
    pub extent: Extent2D,
    pub format: vk::Format,
    pub samples: u32,
}

/// Which kept buffer a submission is using, for [`Kept::release`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Use(u64);

#[derive(Debug)]
struct Entry<K, T> {
    key: K,
    buffer: T,
    id: u64,
    /// The submissions using it.
    users: usize,
    /// The count of finished submissions when its last user released it.
    released: u64,
    /// When a submission first finished with it idle since then.
    idle_since: Option<Instant>,
    /// Not freed for being idle; see [`Kept::hold`].
    held: bool,
    /// Freed once `users` is none, whatever the capacity: given back by
    /// [`Kept::drain`] while a submission still had it.
    doomed: bool,
}

/// Buffers by key, the least recently used first.
#[derive(Debug)]
pub(crate) struct Kept<K, T> {
    buffers: Vec<Entry<K, T>>,
    next: u64,
    /// Submissions finished so far.
    finished: u64,
}

impl<K, T> Default for Kept<K, T> {
    fn default() -> Self {
        Self {
            buffers: Vec::with_capacity(SIZES_RECORDED + 1),
            next: 0,
            finished: 0,
        }
    }
}

impl<K: PartialEq, T> Kept<K, T> {
    /// The buffer kept for `key`, now used by one more submission, if one is.
    pub(crate) fn share(&mut self, key: &K) -> Option<(Use, &T)> {
        self.share_where(key, |_| true)
    }

    /// [`Self::share`], of those kept for `key` the first that `serves` says
    /// yes to. It may change the buffer to be able to.
    pub(crate) fn share_where(
        &mut self,
        key: &K,
        mut serves: impl FnMut(&mut T) -> bool,
    ) -> Option<(Use, &T)> {
        let at = self
            .buffers
            .iter_mut()
            .position(|e| !e.doomed && &e.key == key && serves(&mut e.buffer))?;
        let mut entry = self.buffers.remove(at);
        entry.users += 1;
        entry.idle_since = None;
        let id = Use(entry.id);
        self.buffers.push(entry);
        let entry = self.buffers.last().expect("pushed above");
        Some((id, &entry.buffer))
    }

    /// Keeps `buffer`, made for a submission that is using it.
    pub(crate) fn keep(&mut self, key: K, buffer: T) -> (Use, &T) {
        let id = self.next;
        self.next += 1;
        self.buffers.push(Entry {
            key,
            buffer,
            id,
            users: 1,
            released: 0,
            idle_since: None,
            held: false,
            doomed: false,
        });
        let entry = self.buffers.last().expect("pushed above");
        (Use(id), &entry.buffer)
    }

    /// One submission fewer using a buffer. What that leaves idle past
    /// [`SIZES_RECORDED`], or given back while in use, is the caller's to
    /// destroy.
    #[must_use = "a buffer pushed out holds device memory until it is destroyed"]
    pub(crate) fn release(&mut self, id: Use) -> Vec<T> {
        let finished = self.finished;
        if let Some(entry) = self.buffers.iter_mut().find(|e| e.id == id.0) {
            entry.users = entry.users.saturating_sub(1);
            entry.released = finished;
        }
        self.trim(SIZES_RECORDED)
    }

    /// Which buffers are not to be freed for being idle, or to make room, from
    /// here on: those `held` says yes to, and no others.
    pub(crate) fn hold(&mut self, held: impl Fn(&K, &T) -> bool) {
        for entry in &mut self.buffers {
            entry.held = held(&entry.key, &entry.buffer);
        }
    }

    /// Before a buffer is made: the least recently used of the idle ones, to
    /// destroy first, where more than [`CAPACITY`] are idle.
    ///
    /// One for the one made, and not all past the capacity: where a frame has
    /// a layer of a new size, the oldest idle buffer is that layer's old one,
    /// and those after it are what the rest of the frame is about to use.
    /// Where the layer is one more than the frame had, that oldest is wanted
    /// after all, and the frame makes the rest again, once.
    #[must_use = "a buffer pushed out holds device memory until it is destroyed"]
    pub(crate) fn make_room(&mut self) -> Vec<T> {
        let idle = self.idle();
        self.trim(CAPACITY.max(idle.saturating_sub(1)))
    }

    /// Counts a submission that finished by `now`, and returns the idle
    /// buffers that more than [`IDLE_SUBMISSIONS`] have finished without, over
    /// [`IDLE_TIME`] or longer. Nothing is allocated where there is none,
    /// which is nearly every time.
    #[must_use = "a buffer pushed out holds device memory until it is destroyed"]
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<T> {
        self.finished += 1;
        let finished = self.finished;
        for entry in self.buffers.iter_mut().filter(|e| e.users == 0) {
            entry.idle_since.get_or_insert(now);
        }
        self.take(|e| {
            !e.held
                && finished - e.released > IDLE_SUBMISSIONS
                && e.idle_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= IDLE_TIME)
        })
    }

    /// Every idle buffer, held or not, to destroy.
    #[must_use = "a buffer pushed out holds device memory until it is destroyed"]
    pub(crate) fn take_idle(&mut self) -> Vec<T> {
        self.take(|_| true)
    }

    /// How many buffers are idle and may be freed for it.
    fn idle(&self) -> usize {
        let idle = |e: &&Entry<K, T>| e.users == 0 && !e.held;
        self.buffers.iter().filter(idle).count()
    }

    /// The idle buffers past `most`, the least recently used first and none
    /// that is held, and the doomed ones no submission has.
    fn trim(&mut self, most: usize) -> Vec<T> {
        let mut over = self.idle().saturating_sub(most);
        self.take(|e| {
            if e.held {
                return e.doomed;
            }
            let past = over > 0;
            over = over.saturating_sub(1);
            past || e.doomed
        })
    }

    /// Removes the idle buffers `freed` says yes to, asked of each once, the
    /// least recently used first.
    fn take(&mut self, mut freed: impl FnMut(&Entry<K, T>) -> bool) -> Vec<T> {
        let mut taken = Vec::new();
        let mut at = 0;
        while at < self.buffers.len() {
            if self.buffers[at].users == 0 && freed(&self.buffers[at]) {
                taken.push(self.buffers.remove(at).buffer);
            } else {
                at += 1;
            }
        }
        taken
    }

    /// Everything no submission is using, for destroying. A buffer still in
    /// use is freed by the [`Self::release`] that leaves it with none.
    pub(crate) fn drain(&mut self) -> Vec<T> {
        for entry in &mut self.buffers {
            entry.doomed = true;
        }
        self.take_idle()
    }

    /// Each buffer not held ([`Self::hold`]) with how many submissions are
    /// using it, the least recently used first.
    pub(crate) fn unheld(&self) -> impl Iterator<Item = (Use, usize, &T)> {
        let unheld = self.buffers.iter().filter(|e| !e.held);
        unheld.map(|e| (Use(e.id), e.users, &e.buffer))
    }

    /// The buffer `id` is of, to destroy, if it is idle.
    pub(crate) fn take_if_idle(&mut self, id: Use) -> Option<T> {
        let mut idle = self.buffers.iter();
        let at = idle.position(|e| e.id == id.0 && e.users == 0)?;
        Some(self.buffers.remove(at).buffer)
    }

    /// Buffers kept, in use or not.
    pub(crate) fn len(&self) -> usize {
        self.buffers.len()
    }

    /// Each buffer kept, in use or not.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.buffers.iter().map(|entry| &entry.buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_kept_is_shared_by_the_next_submission() {
        let mut kept = Kept::default();
        let (first, _) = kept.keep(1, "a");
        let (second, buffer) = kept.share(&1).expect("shared");
        assert_eq!(*buffer, "a");
        assert_eq!(first, second, "one buffer, two users");
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn a_buffer_that_does_not_serve_is_passed_over() {
        let mut kept = Kept::default();
        let _ = kept.keep(1, 10);
        let (second, _) = kept.keep(1, 20);
        let _ = kept.keep(2, 30);
        assert!(kept.share_where(&1, |b| *b == 30).is_none());
        let found = kept.share_where(&1, |b| {
            *b += 1;
            *b == 21
        });
        assert_eq!(found, Some((second, &21)));
    }

    #[test]
    fn a_key_with_no_buffer_shares_nothing_and_disturbs_nothing() {
        let mut kept = Kept::default();
        let _ = kept.keep(1, "a");
        assert!(kept.share(&2).is_none());
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn a_buffer_in_use_is_never_pushed_out() {
        let mut kept = Kept::default();
        let (a, _) = kept.keep(1, "a");
        let (b, _) = kept.keep(2, "b");
        let (c, _) = kept.keep(3, "c");
        // All three in use: past the capacity, and nothing to free.
        assert_eq!(kept.len(), 3);
        assert!(kept.make_room().is_empty(), "all three are in use");
        assert!(kept.release(a).is_empty(), "the first idle one is kept");
        assert!(kept.release(b).is_empty(), "and the second");
        assert!(
            kept.release(c).is_empty(),
            "and the third, for a next frame"
        );
        assert_eq!(kept.make_room(), ["a"], "the oldest, for another size");
        assert_eq!(kept.len(), CAPACITY);
    }

    #[test]
    fn a_frame_of_many_sizes_finds_them_all_again() {
        let mut kept = Kept::default();
        let mut made = 0;
        let mut frame = |kept: &mut Kept<usize, usize>, sizes: &[usize]| {
            let mut freed = Vec::new();
            let mut uses = Vec::new();
            for size in sizes {
                let id = match kept.share(size) {
                    Some((id, _)) => id,
                    None => {
                        freed.extend(kept.make_room());
                        made += 1;
                        kept.keep(*size, *size).0
                    }
                };
                uses.push(id);
            }
            for id in uses {
                freed.extend(kept.release(id));
            }
            freed.extend(kept.tick(Instant::now()));
            (made, freed)
        };
        assert_eq!(frame(&mut kept, &[1, 2, 3, 4, 5, 6]), (6, vec![]));
        assert_eq!(frame(&mut kept, &[1, 2, 3, 4, 5, 6]), (6, vec![]));
        // A layer of a new size takes the place of the one it was, where the
        // sizes before it in the frame are those of the frame before.
        assert_eq!(frame(&mut kept, &[1, 2, 7, 4, 5, 6]), (7, vec![3]));
        // And more than one submission can hold are not kept.
        let all: Vec<usize> = (10..10 + SIZES_RECORDED + 2).collect();
        frame(&mut kept, &all);
        assert_eq!(kept.len(), SIZES_RECORDED);
    }

    #[test]
    fn a_buffer_no_submission_asks_for_is_freed_in_the_end() {
        let mut kept = Kept::default();
        let (a, _) = kept.keep(1, "a");
        let (b, _) = kept.keep(2, "b");
        let (held, _) = kept.keep(3, "held");
        assert!(kept.release(a).is_empty());
        assert!(kept.release(b).is_empty());
        let start = Instant::now();
        for _ in 0..IDLE_SUBMISSIONS {
            let (b, _) = kept.share(&2).expect("used every frame");
            assert!(kept.release(b).is_empty());
            assert!(kept.tick(start).is_empty());
        }
        // Enough of them, and all at once: uploads, and not frames.
        assert!(kept.tick(start + IDLE_TIME / 2).is_empty());
        assert_eq!(kept.tick(start + IDLE_TIME), ["a"], "unused by all of them");
        assert_eq!(kept.len(), 2);
        // One in use is never freed by age, and ages from its release.
        let later = start + IDLE_TIME * 3;
        for _ in 0..=IDLE_SUBMISSIONS {
            let _ = kept.tick(later);
        }
        assert_eq!(kept.len(), 1, "b has gone and the one in use has not");
        assert!(kept.release(held).is_empty());
        assert!(kept.tick(later).is_empty(), "released only now");
        // Long enough, and too few submissions to say it is not wanted.
        assert!(kept.tick(later + IDLE_TIME * 9).is_empty());
    }

    #[test]
    fn a_held_buffer_is_freed_only_when_asked_for() {
        let mut kept = Kept::default();
        let (whole, _) = kept.keep(1, "whole");
        kept.hold(|size, _| *size == 1);
        assert!(kept.release(whole).is_empty());
        let start = Instant::now();
        // Parts of new sizes, over and over: neither age nor room takes it.
        for size in 10..20 + 2 * IDLE_SUBMISSIONS {
            let _ = kept.make_room();
            let (part, _) = kept.keep(size, "part");
            let _ = kept.release(part);
            assert!(!kept.tick(start + IDLE_TIME * 2).contains(&"whole"));
        }
        let (whole, _) = kept.share(&1).expect("kept");
        assert!(kept.release(whole).is_empty());
        // Nor does it take the place of one that may be freed.
        assert_eq!(kept.idle(), kept.len() - 1);

        // Held no longer, it ages as from its last use.
        kept.hold(|_, _| false);
        let later = start + IDLE_TIME * 5;
        let mut freed = Vec::new();
        for i in 0..=IDLE_SUBMISSIONS as u32 {
            freed.extend(kept.tick(later + IDLE_TIME * i));
        }
        assert!(freed.contains(&"whole"));

        let (whole, _) = kept.keep(1, "whole");
        kept.hold(|size, _| *size == 1);
        assert!(kept.release(whole).is_empty());
        assert_eq!(kept.take_idle(), ["whole"], "for want of memory");
        let (whole, _) = kept.keep(1, "whole");
        kept.hold(|size, _| *size == 1);
        assert!(kept.drain().is_empty(), "in use");
        assert_eq!(kept.release(whole), ["whole"], "and when released");
    }

    #[test]
    fn a_buffer_is_idle_only_once_every_user_has_released_it() {
        let mut kept = Kept::default();
        let (first, _) = kept.keep(1, "a");
        let (second, _) = kept.share(&1).expect("shared");
        let _ = kept.keep(2, "b");
        let _ = kept.keep(3, "c");
        assert!(kept.release(first).is_empty());
        let (b, _) = kept.share(&2).expect("shared");
        let (c, _) = kept.share(&3).expect("shared");
        // b and c have two users each now; release one of each and the
        // second of a's.
        assert!(kept.release(b).is_empty());
        assert!(kept.release(c).is_empty());
        assert!(
            kept.release(second).is_empty(),
            "two idle: a, and none else"
        );
    }

    #[test]
    fn the_least_recently_used_idle_buffer_is_pushed_out() {
        let mut kept = Kept::default();
        let (a, _) = kept.keep(1, "a");
        assert!(kept.release(a).is_empty());
        let (b, _) = kept.keep(2, "b");
        assert!(kept.release(b).is_empty());
        // Used again, so it is the newer of the two.
        let (a, _) = kept.share(&1).expect("shared");
        assert!(kept.release(a).is_empty());
        let (c, _) = kept.keep(3, "c");
        assert!(kept.release(c).is_empty());
        assert_eq!(kept.make_room(), ["b"]);
        assert!(kept.share(&1).is_some());
    }

    #[test]
    fn draining_frees_the_idle_now_and_the_rest_when_released() {
        let mut kept = Kept::default();
        let (a, _) = kept.keep(1, "a");
        let (b, _) = kept.keep(2, "b");
        assert!(kept.release(a).is_empty());
        assert_eq!(kept.drain(), ["a"]);
        assert_eq!(kept.len(), 1, "b is still in use");
        assert!(kept.share(&2).is_none(), "and handed to no one new");
        assert_eq!(kept.release(b), ["b"]);
        assert_eq!(kept.len(), 0);
    }
}
