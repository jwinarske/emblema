//! Reading a texture back without waiting for it.
//!
//! [`VulkanContext::read_texture`] holds the thread that draws for as long as
//! the device takes to copy, and for as long again as the bytes take to come
//! out of memory that on a small board the host does not cache: 6 ms for
//! 1280x1440 on a Raspberry Pi 5, a third of a frame at 60 Hz (#633).
//! [`VulkanContext::read_texture_deferred`] submits the copy and returns a
//! [`PendingRead`], which any thread can wait on and take the bytes from.
//!
//! # Who owns what
//!
//! The buffer, its memory, the fence and what the submission carried are the
//! context's, since the allocator and the command pool are used by one thread.
//! The handle has a share of the device and is lent the fence and the mapped
//! bytes, behind a lock ([`Shared`]). It says when it is done with them, and
//! the context gives them back at its next call that releases anything. A
//! context that goes first, or whose device is replaced, takes the lock and
//! closes what is shared, so the handle then answers with an error and
//! touches nothing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use ash::vk;
use emblema_hal::{Error, Result};

use crate::device::VulkanContext;
use crate::owner::DeviceOwner;
use crate::recorded::Recorded;
use crate::render::StagedBuffer;
use crate::resource::{backend_err, VulkanTexture};

/// How many reads may be pending at once: started, and not both finished by
/// the device and taken or dropped. Each holds a buffer the size of its image.
pub const MOST_PENDING_READS: usize = 8;

/// How long [`PendingRead::finish`] waits for the device, and a context that
/// is going waits for what it was given.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the lock is held at a time while waiting: about the longest a
/// context that is going is kept, given a lock that lets a writer in ahead of
/// readers that arrive after it; see `gpu/wait.rs`.
const SLICE: Duration = Duration::from_millis(50);

/// The mapped bytes of a readback buffer.
struct Bytes {
    start: *const u8,
    len: usize,
}

// SAFETY: a pointer into memory that stays mapped until the context closes
// what is shared, which it does under the lock this is only reached through.
// Reading mapped memory is not tied to a thread.
unsafe impl Send for Bytes {}
// SAFETY: as above, and it is only ever read, by any number at once.
unsafe impl Sync for Bytes {}

enum State {
    /// The fence and the bytes may be used, under the lock.
    Open {
        owner: Arc<DeviceOwner>,
        fence: vk::Fence,
        bytes: Bytes,
    },
    /// The context has taken them back.
    Closed { lost: bool },
}

/// What a [`PendingRead`] and its context share.
struct Shared {
    /// Held for reading to use the fence and the bytes, so that one thread
    /// waiting does not hold up another that asks.
    state: RwLock<State>,
    /// The handle is finished with, and will not take the lock again.
    done: AtomicBool,
    /// The driver told the handle that the device is lost. Set before `done`,
    /// so that a context that sees the one sees the other.
    lost: AtomicBool,
}

impl Shared {
    /// The driver's error to a wait of the handle's, kept for the context
    /// where it is a loss ([`VulkanContext::is_lost`]).
    fn failed(&self, e: vk::Result) -> Error {
        if e == vk::Result::ERROR_DEVICE_LOST {
            self.lost.store(true, Ordering::Release);
        }
        backend_err("wait_for_fences", e)
    }

    /// Takes the fence and the bytes back, once nobody is using them.
    fn close(&self, lost: bool) {
        // A reader that panicked left the state as it was.
        *self.state.write().unwrap_or_else(PoisonError::into_inner) = State::Closed { lost };
    }
}

/// What the context keeps for a pending read.
pub(crate) struct InFlight {
    shared: Arc<Shared>,
    fence: vk::Fence,
    buffer: StagedBuffer,
    /// What the submission carried, the copy last. Released, and empty, once
    /// the device has finished it.
    recorded: Vec<Recorded>,
    over: bool,
}

impl InFlight {
    /// Whether the device may still be using `image` for this.
    fn uses(&self, image: vk::Image) -> bool {
        self.recorded.iter().any(|r| r.images.contains(&image))
    }
}

/// A copy of a texture on its way to the host.
///
/// From [`VulkanContext::read_texture_deferred`]. It is `Send`: take it to
/// another thread, and neither the wait nor the copying holds the one that
/// draws. The bytes are the texture's as it was at that call, whatever is
/// done to it afterwards.
///
/// Dropping it gives the read up, without waiting. Either way the memory goes
/// back when the context next releases something, which a frame does.
///
/// It keeps the device and not the context: once the context is dropped, or
/// recovers from a loss, this answers with an error.
#[must_use = "a read that is dropped is given up"]
pub struct PendingRead {
    shared: Arc<Shared>,
}

impl PendingRead {
    /// Whether the bytes are here, waiting up to `timeout` for them. Zero
    /// asks without waiting.
    pub fn wait(&self, timeout: Duration) -> Result<bool> {
        self.wait_then(timeout, |_| ()).map(|here| here.is_some())
    }

    /// Waits for the bytes and copies them out: tightly packed, as
    /// [`VulkanContext::read_texture`] returns them.
    ///
    /// Waits up to [`READ_TIMEOUT`], and is then [`Error::Timeout`] with the
    /// read given up. [`Self::wait`] first to wait for longer.
    pub fn finish(self) -> Result<Vec<u8>> {
        self.wait_then(READ_TIMEOUT, |bytes| bytes.to_vec())?
            .ok_or(Error::Timeout {
                what: "an image to be read back",
            })
    }

    /// Waits, and with the bytes here gives them to `with`.
    fn wait_then<T>(&self, timeout: Duration, with: impl FnOnce(&[u8]) -> T) -> Result<Option<T>> {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::MAX,
            };
            let slice = left.min(SLICE);
            {
                let state = self.shared.state.read();
                let state = state.unwrap_or_else(PoisonError::into_inner);
                let (owner, fence, bytes) = match &*state {
                    State::Open {
                        owner,
                        fence,
                        bytes,
                    } => (owner, *fence, bytes),
                    State::Closed { lost: true } => return Err(Error::DeviceLost),
                    State::Closed { lost: false } => {
                        return Err(Error::Backend {
                            backend: "vulkan",
                            detail: "the context was dropped before the image was read".into(),
                        })
                    }
                };
                let nanos = u64::try_from(slice.as_nanos()).unwrap_or(u64::MAX);
                // SAFETY: the context destroys the fence only after closing
                // this, which takes the lock held here; the device is alive,
                // `owner` being one of its owners.
                match unsafe { owner.device.wait_for_fences(&[fence], true, nanos) } {
                    Ok(()) => {
                        // SAFETY: mapped and not freed until this is closed,
                        // for which the lock is needed; written by nothing,
                        // the device having finished the only copy into it;
                        // and made visible to the host by the barrier after.
                        let bytes = unsafe { std::slice::from_raw_parts(bytes.start, bytes.len) };
                        return Ok(Some(with(bytes)));
                    }
                    Err(vk::Result::TIMEOUT) => {}
                    Err(e) => return Err(self.shared.failed(e)),
                }
            }
            if slice == left {
                return Ok(None);
            }
        }
    }
}

impl Drop for PendingRead {
    fn drop(&mut self) {
        self.shared.done.store(true, Ordering::Release);
    }
}

impl std::fmt::Debug for PendingRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingRead").finish_non_exhaustive()
    }
}

impl VulkanContext {
    /// Start reading a texture back, without waiting.
    ///
    /// The copy is submitted now, with whatever was recorded before it. The
    /// texture can be drawn from, drawn into, written and destroyed through
    /// this context as if the read were over, and the bytes are what it held
    /// at this call. Destroying it does not wait either, except where
    /// something recorded since uses it, where it was imported, exported or
    /// wrapped, and where much is being kept for pending reads already.
    ///
    /// Somebody else who writes the memory, the producer of an imported
    /// buffer or a presentation engine, is not ordered after the copy: wait
    /// for the handle before giving it back to them.
    ///
    /// [`Error::LimitExceeded`] with [`MOST_PENDING_READS`] pending. One
    /// counts until the device has finished it and its handle is finished
    /// with or dropped.
    ///
    /// The buffer comes from, and goes back to, the one kept between reads
    /// ([`Self::kept_readback_bytes`]). Where there is none of the size, making
    /// it is on this thread.
    pub fn read_texture_deferred(&mut self, texture: &mut VulkanTexture) -> Result<PendingRead> {
        self.alive()?;
        self.owns(&*texture)?;
        texture.check_not_lent()?;
        self.release_finished();
        if self.reads.len() >= MOST_PENDING_READS {
            return Err(Error::LimitExceeded {
                what: "reads pending at once",
                requested: self.reads.len() as u64 + 1,
                limit: MOST_PENDING_READS as u64,
            });
        }
        let size = texture.byte_size();
        let buffer = self.readback_buffer(size)?;
        let bytes = match buffer.allocation.mapped_slice() {
            Some(bytes) => Bytes {
                start: bytes[..size as usize].as_ptr(),
                len: size as usize,
            },
            None => {
                self.destroy_staged(buffer);
                return Err(Error::Backend {
                    backend: "vulkan",
                    detail: "readback allocation was not host-visible".into(),
                });
            }
        };
        let before = (texture.layout(), texture.acquire.get());
        let (fence, recorded) = match self.submit_read(texture, &buffer) {
            Ok(submitted) => submitted,
            Err(e) => {
                // The copy did not happen, and what it did to the texture is
                // taken back.
                texture.layout.set(before.0);
                texture.acquire.set(before.1);
                self.destroy_staged(buffer);
                self.release_finished();
                return Err(e);
            }
        };
        let shared = Arc::new(Shared {
            state: RwLock::new(State::Open {
                owner: self.owner.clone(),
                fence,
                bytes,
            }),
            done: AtomicBool::new(false),
            lost: AtomicBool::new(false),
        });
        self.reads.push(InFlight {
            shared: shared.clone(),
            fence,
            buffer,
            recorded,
            over: false,
        });
        Ok(PendingRead { shared })
    }

    /// Submits what is recorded and the copy after it, under one fence.
    fn submit_read(
        &mut self,
        texture: &VulkanTexture,
        buffer: &StagedBuffer,
    ) -> Result<(vk::Fence, Vec<Recorded>)> {
        let device = self.raw_device().clone();
        // SAFETY: a plain fence of this device's.
        let fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(|e| backend_err("create_fence", e))?;
        let cmd = match self.record_read(texture, buffer) {
            Ok(cmd) => cmd,
            Err(e) => {
                // SAFETY: never submitted.
                unsafe { device.destroy_fence(fence, None) };
                return Err(e);
            }
        };
        let mut recorded = self.pending.take();
        recorded.push(Recorded {
            cmd,
            images: vec![texture.raw_image()],
            ..Default::default()
        });
        // SAFETY: `cmd` is recording.
        let ended = unsafe { device.end_command_buffer(cmd) }
            .map_err(|e| backend_err("end_command_buffer", e));
        let submitted = ended.and_then(|()| {
            let cmds: Vec<vk::CommandBuffer> = recorded.iter().map(|r| r.cmd).collect();
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            self.count_submission();
            // SAFETY: each is ended and in no other submission, what they use
            // is kept until the fence, and the queue is this thread's.
            unsafe { device.queue_submit(self.raw_queue(), &[submit], fence) }
                .map_err(|e| self.driver_err("queue_submit", e))
        });
        match submitted {
            Ok(()) => Ok((fence, recorded)),
            Err(e) => {
                self.finished.get_mut().extend(recorded);
                // SAFETY: nothing was submitted that would signal it.
                unsafe { device.destroy_fence(fence, None) };
                Err(e)
            }
        }
    }

    /// Reads pending: see [`MOST_PENDING_READS`].
    pub fn pending_reads(&self) -> usize {
        self.reads.len()
    }

    /// Release what the device has finished for pending reads, and the buffer
    /// of each whose handle is done with it. Never waits.
    pub(crate) fn reap_reads(&mut self) {
        if self.reads.is_empty() {
            return;
        }
        let device = self.raw_device().clone();
        for at in 0..self.reads.len() {
            // SAFETY: the fence is alive while the read is here.
            let status = unsafe { device.get_fence_status(self.reads[at].fence) };
            self.reads[at].over |= self.read_is_over(status);
        }
        self.release_reads();
    }

    /// Whether a read is over, by its fence's status, recording a loss.
    fn read_is_over(&self, status: ash::prelude::VkResult<bool>) -> bool {
        match status {
            Ok(signaled) => signaled,
            // A lost device has finished everything it is going to; any other
            // error says nothing of the submission.
            Err(e) => matches!(self.driver_err("get_fence_status", e), Error::DeviceLost),
        }
    }

    /// Whether the handle of a pending read has been told of a loss.
    pub(crate) fn a_read_saw_a_loss(&self) -> bool {
        self.reads
            .iter()
            .any(|read| read.shared.lost.load(Ordering::Acquire))
    }

    /// Wait for the device to finish the pending reads, whose handles keep
    /// their bytes. One it cannot be said to have finished stays pending.
    pub(crate) fn wait_for_reads(&mut self) -> Result<()> {
        if self.reads.is_empty() {
            return Ok(());
        }
        let mut result = Ok(());
        for at in 0..self.reads.len() {
            if !self.reads[at].over {
                let waited = self.wait_out(self.reads[at].fence);
                self.reads[at].over = matches!(waited, Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST));
                if let Err(e) = waited {
                    result = Err(self.driver_err("wait_for_fences", e));
                }
            }
        }
        self.release_reads();
        result
    }

    /// Waits for a read's fence however long it takes. A device that hangs is
    /// lost, and the wait ends with that.
    fn wait_out(&self, fence: vk::Fence) -> ash::prelude::VkResult<()> {
        let device = self.raw_device();
        // SAFETY: the fence is alive while its read is here.
        match unsafe { device.wait_for_fences(&[fence], true, u64::MAX) } {
            Ok(()) => Ok(()),
            Err(vk::Result::ERROR_DEVICE_LOST) => Err(vk::Result::ERROR_DEVICE_LOST),
            // Out of memory, which says nothing of the submission, and what it
            // uses is about to be freed: ask another way.
            // SAFETY: the device is alive, and this context has the only use
            // of its queue.
            Err(_) => unsafe { device.device_wait_idle() },
        }
    }

    /// Releases what the reads that are over hold.
    fn release_reads(&mut self) {
        let device = self.raw_device().clone();
        let mut carried = Vec::new();
        let mut at = 0;
        while at < self.reads.len() {
            let read = &mut self.reads[at];
            if !read.over {
                at += 1;
                continue;
            }
            carried.append(&mut read.recorded);
            if read.shared.done.load(Ordering::Acquire) {
                // Asked while the read is here to say what its handle saw.
                let lost = self.is_lost();
                let read = self.reads.remove(at);
                read.shared.close(lost);
                // SAFETY: signaled, or its device lost, and closed above, so
                // nothing waits on it.
                unsafe { device.destroy_fence(read.fence, None) };
                let capacity = read.buffer.capacity;
                if let Some(old) = self.readback.give(read.buffer, capacity) {
                    self.destroy_staged(old);
                }
            } else {
                at += 1;
            }
        }
        if !carried.is_empty() {
            for recorded in carried {
                self.release_recorded(recorded);
            }
            self.age_kept();
        }
    }

    /// Whether a pending read, or what was submitted with it, may be using
    /// `image` on the device.
    pub(crate) fn reads_use(&self, image: vk::Image) -> bool {
        self.reads.iter().any(|read| read.uses(image))
    }

    /// Keep a destroyed texture until the newest read that uses it is over.
    /// Given back, with every read waited for, where that would not do: where
    /// something recorded since uses it too, where its memory is shared with
    /// somebody, and where the reads hold as much as recordings may, as in
    /// [`Self::hold_for_recorded`].
    pub(crate) fn hold_for_reads(&mut self, texture: VulkanTexture) -> Option<VulkanTexture> {
        let image = texture.raw_image();
        let room = texture.pooled_size().is_some_and(|size| {
            self.may_hold(self.reads.iter().flat_map(|read| &read.recorded), size)
        });
        if !room || self.recorded_uses(image) {
            // Where the wait fails and the device is not lost, the read is
            // still under way, and the texture is held for it after all.
            let _ = self.wait_for_reads();
        }
        // The newest: they finish in order, and it is freed with the last.
        let read = self.reads.iter_mut().rfind(|read| read.uses(image));
        match read.and_then(|read| read.recorded.last_mut()) {
            Some(last) => {
                last.textures.push(texture);
                None
            }
            None => Some(texture),
        }
    }

    /// Take every pending read back, whether or not its handle is done with
    /// it: the context, or its device, is going. Waits for the device however
    /// long it takes, since what is freed here is memory it is using until
    /// then, and for a handle that is copying to finish that.
    pub(crate) fn drain_reads(&mut self) {
        if self.reads.is_empty() {
            return;
        }
        let device = self.raw_device().clone();
        // Asked while the reads are here to say what their handles saw.
        let _ = self.is_lost();
        for read in std::mem::take(&mut self.reads) {
            if !read.over {
                if let Err(e) = self.wait_out(read.fence) {
                    let _ = self.driver_err("wait_for_fences", e);
                }
            }
            read.shared
                .close(self.is_lost() || read.shared.lost.load(Ordering::Acquire));
            // SAFETY: closed above, so nothing waits on it.
            unsafe { device.destroy_fence(read.fence, None) };
            for recorded in read.recorded {
                self.release_recorded(recorded);
            }
            self.destroy_staged(read.buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePreference, Validated};
    use emblema_hal::{Extent2D, PixelFormat, TextureDescriptor};

    /// A context with one read pending, which the device has finished.
    fn reading() -> Option<(Validated, VulkanTexture, PendingRead)> {
        let mut ctx = Validated::new(DevicePreference::Auto).ok()?;
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        ctx.clear_texture(&mut texture, [0.0; 4]).expect("clear");
        let read = ctx.read_texture_deferred(&mut texture).expect("start");
        assert!(read.wait(READ_TIMEOUT).expect("wait"));
        Some((ctx, texture, read))
    }

    /// No driver loses a device on demand, so these give the handle, and the
    /// context, the answer one would.
    #[test]
    fn a_loss_the_handle_is_told_of_is_the_contexts() {
        let Some((mut ctx, texture, read)) = reading() else {
            return;
        };
        assert!(!ctx.is_lost());
        let other = read.shared.failed(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
        assert!(!matches!(other, Error::DeviceLost));
        assert!(!ctx.is_lost(), "only a loss is one");

        let told = std::thread::scope(|threads| {
            threads
                .spawn(|| read.shared.failed(vk::Result::ERROR_DEVICE_LOST))
                .join()
                .expect("the thread")
        });
        assert!(matches!(told, Error::DeviceLost));
        assert!(ctx.is_lost(), "with nothing else asked of the context");
        ctx.destroy_texture(texture);
    }

    /// The handle may be gone, and its read released, before anybody asks.
    #[test]
    fn a_loss_outlives_the_read_that_saw_it() {
        let Some((mut ctx, texture, read)) = reading() else {
            return;
        };
        let _ = read.shared.failed(vk::Result::ERROR_DEVICE_LOST);
        drop(read);
        ctx.reap_reads();
        assert_eq!(ctx.pending_reads(), 0);
        assert!(ctx.is_lost());
        ctx.recover().expect("recover");
        assert!(!ctx.is_lost(), "the new device is not the lost one");
        ctx.destroy_texture(texture);
    }

    /// The context may go before anybody asks it, and the handle still says
    /// why there are no bytes.
    #[test]
    fn a_handle_told_of_a_loss_says_so_once_the_context_is_gone() {
        let Some((mut ctx, texture, read)) = reading() else {
            return;
        };
        ctx.destroy_texture(texture);
        let _ = read.shared.failed(vk::Result::ERROR_DEVICE_LOST);
        drop(ctx);
        assert!(matches!(read.finish(), Err(Error::DeviceLost)));
    }

    #[test]
    fn a_loss_seen_releasing_a_read_is_recorded() {
        let Some((mut ctx, texture, read)) = reading() else {
            return;
        };
        assert!(ctx.read_is_over(Ok(true)));
        assert!(!ctx.read_is_over(Ok(false)));
        assert!(!ctx.read_is_over(Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)));
        assert!(!ctx.is_lost());
        assert!(ctx.read_is_over(Err(vk::Result::ERROR_DEVICE_LOST)));
        assert!(ctx.is_lost());
        let named = ctx.driver_err("queue_submit", vk::Result::ERROR_DEVICE_LOST);
        assert!(matches!(named, Error::DeviceLost));
        drop(read);
        ctx.destroy_texture(texture);
    }
}
