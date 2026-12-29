//! Waiting for a submission from a thread that does not have the context.
//!
//! A [`Submission`](super::Submission) is waited for through its context,
//! which an application keeps on one thread. A [`SubmissionWaiter`] is the
//! same question asked from any other. A submission and its waiters share
//! one [`Watched`], which until the submission is over holds its fence and
//! a share of the device, and a waiter waits on the one with the other.
//!
//! Vulkan lets two threads wait on one fence, and lets neither do so while
//! it is destroyed. The context destroys the fence, when the submission is
//! retired, so the two meet at a lock: a waiter holds it for reading while
//! it waits, in slices, and the context takes it for writing to say the
//! submission is over, before the fence goes. A fence that has signaled
//! ends a wait at once, so a retire waits on a waiter only where it
//! destroys a fence that has not: on a lost device. There it waits about a
//! slice, given a lock that lets a writer in ahead of readers that arrive
//! after it, which the standard library's is on Linux and does not promise
//! to be.
//!
//! The device is not destroyed under a waiter either: what is watched is
//! one of its owners (`crate::owner`), as a pipeline being built is, until
//! the submission is over. Closing lets go of the device on the context's
//! thread, so a waiter kept long after keeps nothing. Only a submission
//! kept past its context is still open when the last of it is dropped: the
//! context waited for the device on its way, nobody else has the fence, and
//! it is destroyed here, before the device, on whichever thread that is.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use ash::vk;
use emblema_hal::{Error, Result};

use crate::owner::DeviceOwner;

/// How long a waiter holds the lock for at a time: about the longest a
/// context is kept from destroying a fence that has not signaled.
const SLICE: Duration = Duration::from_millis(50);

/// How a submission stands, to its waiters.
enum State {
    /// Submitted, and its fence not yet destroyed: the fence, and the
    /// device it is on.
    Open(Arc<DeviceOwner>, vk::Fence),
    /// Over: the device finished it.
    Finished,
    /// Over with the device, which was lost.
    Lost,
}

/// What a submission and its waiters share.
pub(crate) struct Watched {
    state: RwLock<State>,
}

impl Watched {
    /// For a submission whose fence is `fence`, on `owner`'s device.
    pub(crate) fn open(owner: Arc<DeviceOwner>, fence: vk::Fence) -> Arc<Self> {
        Arc::new(Self {
            state: RwLock::new(State::Open(owner, fence)),
        })
    }

    /// Say the submission is over. Returns once no waiter is using the
    /// fence, which may then be destroyed, and lets go of the device.
    pub(crate) fn close(&self, lost: bool) {
        // A waiter that panicked left the state as it was.
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        *state = if lost { State::Lost } else { State::Finished };
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let State::Open(owner, fence) = std::mem::replace(state, State::Finished) {
            // SAFETY: never closed, so the context did not destroy the
            // fence, and is gone: while it lives it closes every submission
            // it releases, and it holds each one dropped. It asked the
            // device to finish everything on its way, so nothing is
            // signaling the fence, and this is the last use of it. The
            // device is alive, `owner` being one of its owners, and goes
            // after the fence if this was the last.
            unsafe { owner.device.destroy_fence(fence, None) };
        }
    }
}

/// Waits for a [`Submission`](super::Submission) on any thread.
///
/// From [`Submission::waiter`](super::Submission::waiter). It is `Send` and
/// `Sync`, and can be cloned: each clone asks about the same submission.
/// It answers for as long as it is kept, whatever has become of the
/// submission and of the context since.
///
/// Until the context has released the submission, the submission and its
/// waiters share the device. A submission retired or dropped while its
/// context lives is released there, and a waiter kept after that keeps
/// nothing. One kept past its context keeps the device, which is then
/// destroyed where the submission and the last of its waiters are dropped.
///
/// Waiting does not retire: what the submission holds is released by
/// [`VulkanContext::gpu_retire`](crate::VulkanContext::gpu_retire), on the
/// context's thread, as before.
#[derive(Clone)]
pub struct SubmissionWaiter {
    watched: Arc<Watched>,
}

impl SubmissionWaiter {
    pub(crate) fn new(watched: Arc<Watched>) -> Self {
        Self { watched }
    }

    /// Whether the device has finished the submission, waiting up to
    /// `timeout` to find out. Zero asks without waiting.
    ///
    /// Until the context has released the submission the answer is the
    /// driver's: finished, not yet, or [`Error::DeviceLost`]. A loss found
    /// here is the context's too, which records it when it is next asked
    /// ([`VulkanContext::is_lost`](crate::VulkanContext::is_lost)). Once released, the answer is how it was released, and
    /// can differ from the driver's before: a submission released because
    /// its device was lost is [`Error::DeviceLost`] even where the driver
    /// had said it finished, and any other is finished.
    ///
    /// Asking takes a lock the context takes to release the submission.
    /// Where that release is waiting for another waiter, which it does only
    /// for a fence that has not signaled, this waits with it, zero or not.
    pub fn wait(&self, timeout: Duration) -> Result<bool> {
        self.wait_by(timeout, |device, fence, nanos| {
            // SAFETY: the caller's, below.
            unsafe { device.wait_for_fences(&[fence], true, nanos) }
        })
    }

    /// [`Self::wait`], by `ask`: the device, the fence, and how long for.
    fn wait_by(
        &self,
        timeout: Duration,
        ask: impl Fn(&ash::Device, vk::Fence, u64) -> ash::prelude::VkResult<()>,
    ) -> Result<bool> {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::MAX,
            };
            let slice = left.min(SLICE);
            {
                let state = self
                    .watched
                    .state
                    .read()
                    .unwrap_or_else(PoisonError::into_inner);
                let (owner, fence) = match &*state {
                    State::Open(owner, fence) => (owner, *fence),
                    State::Finished => return Ok(true),
                    State::Lost => return Err(Error::DeviceLost),
                };
                let nanos = u64::try_from(slice.as_nanos()).unwrap_or(u64::MAX);
                // SAFETY: the fence is the device's, and is not destroyed
                // while the lock is held for reading: the context closes
                // this, for writing, before it destroys the fence. The
                // device is alive, this being one of its owners. A wait
                // needs no external synchronization of either.
                match ask(&owner.device, fence, nanos) {
                    Ok(()) => return Ok(true),
                    Err(vk::Result::TIMEOUT) => {}
                    Err(e) => return Err(owner.lost.told("wait_for_fences", e)),
                }
            }
            if slice == left {
                return Ok(false);
            }
        }
    }
}

impl std::fmt::Debug for SubmissionWaiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmissionWaiter").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePreference, VulkanContext};

    /// A waiter on a fence of `ctx`'s that is never signaled, and the answer
    /// a driver gives of it instead: none loses a device on demand.
    fn told(ctx: &VulkanContext, answer: vk::Result) -> Result<bool> {
        let fence = unsafe {
            ctx.raw_device()
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
        .expect("fence");
        let watched = Watched::open(ctx.owner.clone(), fence);
        let waiter = SubmissionWaiter::new(watched.clone());
        let asked =
            std::thread::spawn(move || waiter.wait_by(Duration::ZERO, |_, _, _| Err(answer)))
                .join()
                .expect("the thread");
        watched.close(false);
        ctx.destroy_fence(fence);
        asked
    }

    #[test]
    fn a_loss_a_waiter_is_told_of_is_the_contexts() {
        let Ok(mut ctx) = VulkanContext::new(DevicePreference::Auto) else {
            return;
        };
        assert!(matches!(
            told(&ctx, vk::Result::ERROR_OUT_OF_HOST_MEMORY),
            Err(Error::Backend { .. })
        ));
        assert!(!ctx.is_lost(), "only a loss is one");
        // The waiter and its submission are gone before the context is asked.
        assert!(matches!(
            told(&ctx, vk::Result::ERROR_DEVICE_LOST),
            Err(Error::DeviceLost)
        ));
        assert!(ctx.is_lost());
        ctx.recover().expect("recover");
        assert!(!ctx.is_lost(), "the new device is not the lost one");
    }
}
