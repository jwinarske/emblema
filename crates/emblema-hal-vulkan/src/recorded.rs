//! Work that is recorded and not submitted yet.
//!
//! A frame's layers are drawn before the pass that samples them, and nothing
//! outside the GPU needs to know when each is done. Waiting for each one on
//! the CPU costs a round trip a layer, with the GPU idle in between, so they
//! are recorded here and go to the queue with the next submission, whatever it
//! is. Each pass's own barriers order it after the ones before it, as they do
//! for frames in flight.
//!
//! What a recording holds is released once the submission that took it has
//! finished: by the fence, for one nothing waited for, or through
//! [`VulkanContext::release_finished`] for one that was waited for.

use crate::device::VulkanContext;
use crate::render::{PassBuffers, StagedBuffer};
use crate::resource::{backend_err, VulkanTexture};
use crate::tracked::Used;
use ash::vk;
use emblema_hal::{Error, Extent2D, Result};

/// How many multisample buffers, and how many stencil buffers, the recorded
/// passes may hold before another size has to wait for them.
///
/// Layers of one size share a buffer, so this counts sizes and not layers.
/// Four sizes of layer and the root are one submission together with the four
/// the canvas draws parts of a target again in (`Canvas::read_part_under`),
/// which are small: 512 pixels a side is 4 MiB at four samples, and a strip
/// across a 1920x1080 frame just under that. And the two sizes it keeps passes
/// after a cut to (`PART_SIZES` in its `canvas.rs`), of half a target at most.
pub(crate) const SIZES_RECORDED: usize = 11;

/// How much memory of textures destroyed while something recorded uses them is
/// held for it, before destroying one more submits and waits instead.
///
/// A frame loop holds next to nothing: what it destroys is an earlier frame's,
/// which nothing recorded uses. The bounds are for a caller that records,
/// destroys, and never submits.
///
/// The most on any device; [`held_bytes`] is what one is held to.
const HELD_BYTES: u64 = 64 << 20;

/// And how many of them, since small ones cost more than their bytes: each has
/// a recording, a command buffer and a place in the scan for the next.
const HELD_TEXTURES: usize = 64;

/// How many times what one set of recordings may hold is held by all of them:
/// the set still being recorded, and those that went with reads the device has
/// not finished. Two, so that one picture can be recorded while the one before
/// it is drawn; with more held than that the next waits for the oldest.
const SETS_HELD: usize = 2;

/// [`HELD_BYTES`], or a thirty-second of the device's memory where that is
/// less: 32 MiB of a board's 1 GiB, and the whole of it from 2 GiB up. A
/// device that does not say how much it has is held to the whole.
pub(crate) fn held_bytes(device_local_memory: u64) -> u64 {
    match device_local_memory {
        0 => HELD_BYTES,
        heap => (heap / 32).min(HELD_BYTES),
    }
}

/// How much memory the multisample and stencil buffers in use may take before
/// making another waits for the oldest read: this, or an eighth of the
/// device's memory where that is less.
///
/// Room for two clipped pictures of 3840x2160 at four samples, 253 MiB each
/// with a stencil buffer of four bytes a sample. A picture, or the frames in
/// flight, may take more by themselves, up to [`SIZES_RECORDED`] sizes of any
/// size, since waiting for a read frees none of that.
const PASS_BUFFER_BYTES: u64 = 512 << 20;

/// [`PASS_BUFFER_BYTES`] as they are on a device with this much memory.
pub(crate) fn pass_buffer_bytes(device_local_memory: u64) -> u64 {
    match device_local_memory {
        0 => PASS_BUFFER_BYTES,
        heap => (heap / 8).min(PASS_BUFFER_BYTES),
    }
}

/// How many command buffers go in one submission on a driver that loses what
/// there is more of ([`Workaround::SplitLongSubmissions`]). Each holds a pass at
/// most. Half of the 33 passes measured to be too many, where 29 were not.
///
/// [`Workaround::SplitLongSubmissions`]: emblema_hal::workarounds::Workaround::SplitLongSubmissions
pub(crate) const COMMANDS_TOGETHER: usize = 16;

/// What was not submitted, or not all of it.
pub(crate) struct Unsubmitted {
    /// How many of the command buffers, from the first on, were submitted all
    /// the same. The device is done with them.
    pub(crate) ran: usize,
    pub(crate) error: Error,
}

/// From before the submission was tried.
impl From<Error> for Unsubmitted {
    fn from(error: Error) -> Self {
        Self { ran: 0, error }
    }
}

/// How many destroyed textures `recorded` holds, and their bytes.
fn held<'a>(recorded: impl Iterator<Item = &'a Recorded>) -> (usize, u64) {
    recorded
        .flat_map(|recorded| &recorded.textures)
        .fold((0, 0), |(count, bytes), texture| {
            (count + 1, bytes + texture.pooled_size().unwrap_or(0))
        })
}

/// A command buffer that has been ended, and everything it reads.
#[derive(Default)]
pub(crate) struct Recorded {
    pub(crate) cmd: vk::CommandBuffer,
    /// The pass's own framebuffer, where its target keeps none for it.
    pub(crate) framebuffer: vk::Framebuffer,
    /// The pass's own view of its target, where the target keeps none.
    pub(crate) view: vk::ImageView,
    /// Which of the context's kept multisample and stencil buffers the pass
    /// renders through, shared with other submissions meanwhile.
    pub(crate) pass_buffers: PassBuffers,
    /// Geometry, paints, or the pixels of an upload.
    pub(crate) buffers: Vec<StagedBuffer>,
    pub(crate) bindings: Option<crate::sampling::Bindings>,
    pub(crate) materials: Option<crate::materials::Materials>,
    /// Every image the commands name that a caller can destroy: what a pass
    /// draws into and samples, and what an upload or a clear writes. Each as
    /// it was before them, to be put back if they are given up.
    pub(crate) used: Vec<Used>,
    /// Textures the caller destroyed while this or a recording before it used
    /// them, freed with it.
    pub(crate) textures: Vec<VulkanTexture>,
}

impl Recorded {
    /// What `cmd`, which has nothing in it yet, is to do to `textures`.
    pub(crate) fn using<'a>(
        cmd: vk::CommandBuffer,
        textures: impl IntoIterator<Item = &'a VulkanTexture>,
    ) -> Self {
        Self {
            cmd,
            used: textures.into_iter().map(Used::new).collect(),
            ..Self::default()
        }
    }

    /// Whether the commands name `image`.
    pub(crate) fn uses(&self, image: vk::Image) -> bool {
        self.used.iter().any(|used| used.image == image)
    }

    /// The commands will never run: every image is where it was before them.
    ///
    /// For the newest recording first, since each starts from where the one
    /// before it left an image.
    pub(crate) fn put_back(&self) {
        for used in &self.used {
            used.put_back();
        }
    }
}

impl VulkanContext {
    /// Keep a recording for the next submission.
    ///
    /// Releases what has finished first, so that a caller who only ever
    /// records and reads back doesn't gather it without end.
    pub(crate) fn keep_recorded(&mut self, recorded: Recorded) {
        self.release_finished();
        self.pending.get_mut().push(recorded);
    }

    /// Submit what has been recorded and wait for it. Nothing where nothing
    /// has been.
    ///
    /// Every submission this context makes takes what was recorded before it,
    /// so this is only for a caller about to reach the queue some other way,
    /// or with nothing more to submit. What went with a read not waited for
    /// ([`Self::read_texture_deferred`]) is waited for as well.
    pub fn finish_recorded(&mut self) -> Result<()> {
        let result = self.flush_recorded().and(self.wait_for_reads());
        self.release_finished();
        result
    }

    /// [`Self::finish_recorded`], for a call that has no way to return its
    /// error. What was recorded is given up where it fails, so somebody has to
    /// be told: the next submission does, before it takes for drawn what never
    /// was. A lost device needs no such note, as every call says so.
    pub(crate) fn finish_recorded_or_tell_later(&mut self) {
        if let Err(e) = self.finish_recorded() {
            if !self.is_lost() {
                self.untold.get_mut().get_or_insert(e);
            }
        }
    }

    /// The error [`Self::finish_recorded_or_tell_later`] kept, once.
    pub(crate) fn tell_untold(&self) -> Result<()> {
        self.untold.take().map_or(Ok(()), Err)
    }

    /// [`Self::finish_recorded`] without the release, for a caller that has
    /// the context shared.
    pub(crate) fn flush_recorded(&self) -> Result<()> {
        if self.pending.borrow().is_empty() {
            return self.tell_untold();
        }
        // Given up where it can't be submitted, as it is where the submission
        // fails: the caller is told, and may go on to destroy what it reads.
        let give_up = |e| {
            self.give_up_recorded(self.pending.take());
            Err(e)
        };
        if let Err(e) = self.alive() {
            return give_up(e);
        }
        let fence = match unsafe {
            self.raw_device()
                .create_fence(&vk::FenceCreateInfo::default(), None)
        } {
            Ok(fence) => fence,
            Err(e) => return give_up(backend_err("create_fence", e)),
        };
        let result = self.submit_recorded_and_wait(None, fence);
        // SAFETY: waited on, or never submitted.
        unsafe { self.raw_device().destroy_fence(fence, None) };
        result
    }

    /// Recordings, in the order they were made, that were never submitted and
    /// won't be: to be released with what has finished, and no image is where
    /// they would have left it.
    pub(crate) fn give_up_recorded(&self, recorded: Vec<Recorded>) {
        self.give_up_after(0, recorded);
    }

    /// [`Self::give_up_recorded`], where the first `ran` of them were submitted
    /// and the device is done with them: their images are where they left them.
    pub(crate) fn give_up_after(&self, ran: usize, recorded: Vec<Recorded>) {
        for recorded in recorded[ran..].iter().rev() {
            recorded.put_back();
        }
        self.finished.borrow_mut().extend(recorded);
    }

    /// [`Self::give_up_recorded`] for one that failed as it was recorded, and which no
    /// other came after.
    pub(crate) fn abandon(&mut self, recorded: Recorded) {
        recorded.put_back();
        self.release_recorded(recorded);
    }

    /// Submit `cmds`, by `last` with a fence and whatever else the submission
    /// has. On a driver that loses a part of a long submission only the last
    /// [`COMMANDS_TOGETHER`] or fewer are left to `last`, and those before go
    /// ahead in submissions of as many, which its fence and its semaphores
    /// cover as well: each is about all that was submitted before it.
    ///
    /// Counted as one. Where a later part is refused the earlier ones are
    /// waited for, since the caller is going to free what they use.
    pub(crate) fn submit_in_parts(
        &self,
        cmds: &[vk::CommandBuffer],
        last: impl FnOnce(&[vk::CommandBuffer]) -> ash::prelude::VkResult<()>,
    ) -> std::result::Result<(), Unsubmitted> {
        let device = self.raw_device();
        self.count_submission();
        let most = if self.splits_long_submissions {
            COMMANDS_TOGETHER
        } else {
            usize::MAX
        };
        let mut ran = 0;
        let submitted = loop {
            let rest = &cmds[ran..];
            if rest.len() <= most {
                break last(rest);
            }
            let submit = vk::SubmitInfo::default().command_buffers(&rest[..most]);
            // SAFETY: as for the submission these would be a part of.
            let ahead =
                unsafe { device.queue_submit(self.raw_queue(), &[submit], vk::Fence::null()) };
            if ahead.is_err() {
                break ahead;
            }
            ran += most;
        };
        submitted.map_err(|e| {
            let mut error = self.driver_err("queue_submit", e);
            if ran > 0 {
                // SAFETY: the context's own device, and the queue is this
                // thread's.
                if let Err(e) = unsafe { crate::fence::idle(device) } {
                    // Lost, which says more than the refusal does.
                    error = self.driver_err("device_wait_idle", e);
                }
            }
            Unsubmitted { ran, error }
        })
    }

    /// Submit what has been recorded, and `last` after it, and wait. Where
    /// that is given up `last` is as well, and stays the caller's to release.
    pub(crate) fn submit_recorded_and_wait(
        &self,
        last: Option<&Recorded>,
        fence: vk::Fence,
    ) -> Result<()> {
        let taken = self.pending.take();
        // `last` is in the last part, so it never ran.
        let give_up = |ran, taken| {
            if let Some(last) = last {
                last.put_back();
            }
            self.give_up_after(ran, taken);
        };
        if let Err(e) = self.tell_untold() {
            give_up(0, taken);
            return Err(e);
        }
        let cmds: Vec<vk::CommandBuffer> = taken.iter().chain(last).map(|r| r.cmd).collect();
        let device = self.raw_device();
        let submitted = self.submit_in_parts(&cmds, |rest| {
            let submit = vk::SubmitInfo::default().command_buffers(rest);
            unsafe { device.queue_submit(self.raw_queue(), &[submit], fence) }
        });
        if let Err(Unsubmitted { ran, error }) = submitted {
            give_up(ran, taken);
            return Err(error);
        }
        // The caller frees what this used, whatever the answer.
        let result = self
            .wait_out(fence)
            .map_err(|e| self.driver_err("wait_for_fences", e));
        // Finished, or on a device that is lost: nothing reads them either way.
        self.finished.borrow_mut().extend(taken);
        result
    }

    /// Whether something recorded and not submitted uses `image`.
    pub(crate) fn recorded_uses(&self, image: vk::Image) -> bool {
        self.pending
            .borrow()
            .iter()
            .any(|recorded| recorded.uses(image))
    }

    /// Keep a destroyed texture for the recordings that use it, or give it
    /// back where it has to be waited for: where they hold [`held_bytes`] or
    /// [`HELD_TEXTURES`] already, and where its memory is not from the pool.
    /// Such memory is shared with somebody, who may take the destruction to
    /// mean that it has been read.
    ///
    /// With the newest of them: all go under one fence and are released in
    /// the order they were recorded, so every view of it goes first.
    pub(crate) fn hold_for_recorded(&mut self, texture: VulkanTexture) -> Option<VulkanTexture> {
        let Some(size) = texture.pooled_size() else {
            return Some(texture);
        };
        let most = held_bytes(self.capabilities().gpu.device_local_memory);
        let (count, bytes) = held(self.pending.get_mut().iter());
        if count >= HELD_TEXTURES || bytes + size > most {
            return Some(texture);
        }
        // Where the wait fails there is as little to be done about it as about
        // a submission: what is recorded still uses the texture.
        self.make_room_to_hold(size);
        match self.pending.get_mut().last_mut() {
            Some(newest) => {
                newest.textures.push(texture);
                None
            }
            None => Some(texture),
        }
    }

    /// Wait for reads, the oldest first and no more of them than it takes,
    /// until there [is room](Self::has_room_to_hold) for `size` bytes more.
    fn make_room_to_hold(&mut self, size: u64) {
        while !self.has_room_to_hold(size) && self.wait_for_the_oldest_read() {}
    }

    /// Whether `size` bytes more of destroyed textures may be held: all that
    /// are, for what is recorded and for the reads, stay within [`SETS_HELD`]
    /// times the bounds on one set.
    pub(crate) fn has_room_to_hold(&mut self, size: u64) -> bool {
        let most = held_bytes(self.capabilities().gpu.device_local_memory);
        let (count, bytes) = self.held_in_all();
        count < SETS_HELD * HELD_TEXTURES && bytes + size <= SETS_HELD as u64 * most
    }

    /// How many destroyed textures are held for what is recorded and for the
    /// reads the device has not finished, and their bytes.
    pub(crate) fn held_in_all(&mut self) -> (usize, u64) {
        let reads = self.reads.iter().flat_map(|read| read.recorded());
        held(self.pending.get_mut().iter().chain(reads))
    }

    /// Wait for reads, the oldest first and no more of them than it takes,
    /// until a pass buffer of `size` bytes can be made beside those in use.
    ///
    /// Not for a read that holds next to nothing, a sixteenth of the bound;
    /// and where the buffer is past the bound beside the rest with no read
    /// under way either, not for one that holds less than a quarter: a large
    /// frame does not stop for a small picture.
    fn make_room_beside_reads(&mut self, size: u64) {
        // What is over uses nothing, whoever has yet to be told.
        self.release_finished();
        let most = pass_buffer_bytes(self.capabilities().gpu.device_local_memory);
        let has_room = |ctx: &mut Self| {
            let (others, reads) = ctx.pass_buffers_in_use();
            let enough = match most.checked_sub(others + size) {
                Some(room) => room.max(most / 16),
                None => most / 4,
            };
            reads <= enough
        };
        if has_room(self) {
            return;
        }
        let before = self.idle_pass_buffers();
        while self.wait_for_the_oldest_read() && !has_room(self) {}
        // What those reads used is idle now, and kept for the next to use. It
        // is what the wait was for, so it goes first where there is no room
        // for it, and what was idle already, a frame loop's, only after.
        let was_idle = |id: &PassBuffers| before.iter().any(|(old, _)| old == id);
        let (others, reads) = self.pass_buffers_in_use();
        let mut idle = self.idle_pass_buffers();
        idle.sort_by_key(|(id, _)| was_idle(id));
        let in_all = others + reads + size + idle.iter().map(|(_, bytes)| bytes).sum::<u64>();
        let mut over = in_all.saturating_sub(most);
        for (id, bytes) in idle {
            if over == 0 || (was_idle(&id) && others + size > most) {
                break;
            }
            over = over.saturating_sub(bytes);
            let color = id.color.and_then(|id| self.kept_color.take_if_idle(id));
            let stencil = id.stencil.and_then(|id| self.kept_stencil.take_if_idle(id));
            self.destroy_pass_buffers(color.into_iter().collect(), stencil.into_iter().collect());
        }
    }

    /// The multisample and stencil buffers nothing uses, one to an entry, and
    /// the bytes of each. Not those a caller holds.
    fn idle_pass_buffers(&self) -> Vec<(PassBuffers, u64)> {
        let color = self.kept_color.unheld().filter(|(_, users, _)| *users == 0);
        let color = color.map(|(id, _, buffer)| {
            let (color, stencil) = (Some(id), None);
            (PassBuffers { color, stencil }, buffer.pooled_size())
        });
        let stencil = self.kept_stencil.unheld();
        let stencil = stencil.filter(|(_, users, _)| *users == 0);
        let stencil = stencil.map(|(id, _, buffer)| {
            let (color, stencil) = (None, Some(id));
            (PassBuffers { color, stencil }, buffer.pooled_size())
        });
        color.chain(stencil).collect()
    }

    /// The bytes of the multisample and stencil buffers in use, and apart from
    /// them of those that nothing but reads under way uses: what waiting for
    /// reads can free. One that a frame in flight, something recorded or the
    /// pass being recorded uses as well is among the first.
    ///
    /// Those lazily allocated take none, and those a caller holds
    /// ([`Self::hold_pass_buffers`]) stay in any case and are not counted.
    pub(crate) fn pass_buffers_in_use(&self) -> (u64, u64) {
        let by_reads = |uses: &dyn Fn(&PassBuffers) -> bool| {
            let recorded = self.reads.iter().flat_map(|read| read.recorded());
            recorded.filter(|r| uses(&r.pass_buffers)).count()
        };
        let (mut others, mut reads) = (0, 0);
        let mut add = |users: usize, by_reads: usize, bytes: u64| match users {
            0 => {}
            _ if users == by_reads => reads += bytes,
            _ => others += bytes,
        };
        for (id, users, buffer) in self.kept_color.unheld() {
            add(
                users,
                by_reads(&|b| b.color == Some(id)),
                buffer.pooled_size(),
            );
        }
        for (id, users, buffer) in self.kept_stencil.unheld() {
            add(
                users,
                by_reads(&|b| b.stencil == Some(id)),
                buffer.pooled_size(),
            );
        }
        (others, reads)
    }

    /// Before a pass makes a multisample or stencil buffer of a size no other
    /// has: submit and wait, where the passes recorded already hold
    /// [`SIZES_RECORDED`] of either.
    ///
    /// A buffer is the size of its target times its samples, and a recorded
    /// pass holds its own until the frame is done, so a frame of many layers
    /// each of another size would hold one for each.
    ///
    /// And wait for the oldest reads where this one, of `texel` bytes a sample,
    /// would take those in use past [`pass_buffer_bytes`] and that helps.
    pub(crate) fn make_room_for_a_pass_buffer(
        &mut self,
        extent: Extent2D,
        samples: u32,
        texel: u64,
    ) -> Result<()> {
        let size = u64::from(extent.width) * u64::from(extent.height) * u64::from(samples) * texel;
        self.make_room_beside_reads(size);
        let full = {
            let pending = self.pending.get_mut();
            let held = |of: fn(&PassBuffers) -> Option<crate::kept::Use>| {
                let mut seen: Vec<crate::kept::Use> = Vec::with_capacity(SIZES_RECORDED);
                for id in pending.iter().filter_map(|r| of(&r.pass_buffers)) {
                    if !seen.contains(&id) {
                        seen.push(id);
                    }
                }
                seen.len() >= SIZES_RECORDED
            };
            held(|b| b.color) || held(|b| b.stencil)
        };
        if full {
            self.finish_recorded()
        } else {
            Ok(())
        }
    }

    /// Release the recordings whose submissions have been waited for, and what
    /// pending reads are over with.
    pub(crate) fn release_finished(&mut self) {
        self.reap_reads();
        let finished = std::mem::take(self.finished.get_mut());
        if finished.is_empty() {
            return;
        }
        for recorded in finished {
            self.release_recorded(recorded);
        }
        // Once for the submission, however many recordings it carried.
        self.age_kept();
    }

    /// Release what was recorded and never submitted, with the rest.
    pub(crate) fn discard_recorded(&mut self) {
        let pending = std::mem::take(self.pending.get_mut());
        self.untold.take();
        self.give_up_recorded(pending);
        self.release_finished();
    }

    /// Release what one recording holds. The GPU has finished with it, or
    /// never had it.
    pub(crate) fn release_recorded(&mut self, mut recorded: Recorded) {
        let device = self.raw_device().clone();
        // SAFETY: the caller's to say; see above. Each is null where the
        // recording made none, which destroying and freeing allow.
        unsafe {
            device.destroy_framebuffer(recorded.framebuffer, None);
            device.destroy_image_view(recorded.view, None);
        }
        self.end_one_shot(recorded.cmd);
        for buffer in recorded.buffers {
            self.release(buffer);
        }
        if let Some(bindings) = recorded.bindings {
            bindings.release(self);
        }
        if let Some(materials) = recorded.materials {
            materials.release(self);
        }
        self.release_pass_buffers_of(&mut recorded.pass_buffers);
        // After the views of them above.
        for texture in recorded.textures {
            self.free_texture(texture);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_held_is_a_share_of_a_small_device_s_memory() {
        assert_eq!(held_bytes(0), HELD_BYTES, "not known");
        assert_eq!(held_bytes(256 << 20), 8 << 20);
        assert_eq!(held_bytes(1 << 30), 32 << 20);
        assert_eq!(held_bytes(2 << 30), HELD_BYTES);
        assert_eq!(held_bytes(u64::MAX), HELD_BYTES);
        assert_eq!(pass_buffer_bytes(0), PASS_BUFFER_BYTES, "not known");
        assert_eq!(pass_buffer_bytes(1 << 30), 128 << 20);
        assert_eq!(pass_buffer_bytes(4 << 30), PASS_BUFFER_BYTES);
        assert_eq!(pass_buffer_bytes(u64::MAX), PASS_BUFFER_BYTES);
    }
}
