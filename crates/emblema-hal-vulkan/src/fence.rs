//! Fences, and handing GPU completion to something outside this process.
//!
//! This is the second of the two requirements the HAL reserved from day one.
//! The DRM presentation path attaches the render-done fence to an atomic commit
//! as `IN_FENCE_FD`, so the kernel latches the page flip when rendering
//! finishes rather than the CPU waiting first and then committing. Losing that
//! costs a full frame of latency and puts a block in the middle of the frame
//! loop, which is exactly what explicit sync exists to avoid.
//!
//! Export comes from a semaphore rather than from the fence, and that is not a
//! stylistic choice. Exporting a `SYNC_FD` payload uses copy transference,
//! which resets the object it came from: a fence exported this way returns to
//! the unsignaled state with no pending work, so a later wait on it blocks
//! forever. Signaling both a fence and a semaphore from one submission keeps
//! the two jobs separate — the semaphore's payload is handed to the kernel, and
//! the fence stays intact for deciding when the submission's resources can be
//! released.
//!
//! Either way the object must be created exportable. Vulkan offers no way to
//! make one exportable after the fact, the same as for an exportable image.

use ash::prelude::VkResult;
use ash::vk;
#[cfg(feature = "sync-file")]
use emblema_hal::Error;
use emblema_hal::{HalFence, Result};
use std::time::Duration;

/// A submitted piece of work, and everything that must outlive it.
///
/// The command buffer and the transient framebuffer objects a pass built cannot
/// be released until the GPU is finished with them. A waiting submission can
/// free them as soon as it returns; a deferred one has to carry them until the
/// caller retires it, which is what this owns.
pub struct VulkanFence {
    device: ash::Device,
    fence: vk::Fence,
    /// Signaled alongside the fence, and the thing actually exported.
    ///
    /// Separate from the fence because exporting resets what it came from, and
    /// resetting the fence would make retirement wait forever.
    semaphore: Option<vk::Semaphore>,
    /// Carried here rather than reached for through a context, because the HAL
    /// trait exports from a fence alone and a fence has no way back to one.
    export: Option<ash::khr::external_semaphore_fd::Device>,
    /// What the submission runs and reads: its own pass, and whatever had been
    /// recorded before it and went with it.
    ///
    /// Held by the fence rather than by the context, because "still in use"
    /// is a property of one submission and the context may have several
    /// outstanding. A single list on the context is correct only while at most
    /// one frame is in flight; with two, retiring the older fence frees the
    /// newer frame's buffers out from under the GPU. Released to the context
    /// when the fence retires.
    ///
    /// The textures it samples stay with the caller, but for those the caller
    /// destroyed between the recording and the submission.
    ///
    /// Behind a mutex for what a fence has to be, not for anything that is
    /// done with it: a fence is shared with the thread a page flip is waited
    /// on, and nothing reaches these through a shared fence. Only its owner
    /// takes them out.
    pub(crate) recorded: std::sync::Mutex<Vec<crate::recorded::Recorded>>,
    /// Whether the semaphore's payload has been exported, which can be done
    /// once: see [`HalFence::export_sync_file`] here.
    #[cfg(feature = "sync-file")]
    exported: std::sync::atomic::AtomicBool,
    retired: bool,
    /// The device whose submission this is; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
    /// Where a loss it is told of is left for that device's context.
    lost: crate::owner::Lost,
}

/// Waits until the device is done with the submission `fence` is for, however
/// long it takes, since what that uses is about to be freed. A device that
/// hangs is lost, which is `ERROR_DEVICE_LOST` here and is over as well.
///
/// # Safety
///
/// The fence is the device's and has been submitted, and the caller has the
/// only use of the device's queue.
pub(crate) unsafe fn over(device: &ash::Device, fence: vk::Fence) -> VkResult<()> {
    settled(
        || unsafe { device.wait_for_fences(&[fence], true, u64::MAX) },
        || unsafe { device.device_wait_idle() },
    )
}

/// As [`over`], for everything the device was given. For the presentation
/// crates too, which free what a presentation reads.
///
/// # Safety
///
/// The device is alive, and the caller has the only use of its queue.
#[doc(hidden)]
pub unsafe fn idle(device: &ash::Device) -> VkResult<()> {
    let ask = || unsafe { device.device_wait_idle() };
    settled(ask, ask)
}

/// The answer of `ask`, or where it had none, of `otherwise`: finished, or
/// lost. Any other error says nothing of what is running, so both are asked
/// again until one of them knows. It is mostly too little memory to wait with,
/// which Mesa can report as `ERROR_UNKNOWN` where the kernel had too little.
fn settled(ask: impl Fn() -> VkResult<()>, otherwise: impl Fn() -> VkResult<()>) -> VkResult<()> {
    let mut pause = Duration::from_millis(1);
    loop {
        for asked in [&ask as &dyn Fn() -> VkResult<()>, &otherwise] {
            let answer = asked();
            if matches!(answer, Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST)) {
                return answer;
            }
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(100));
    }
}

impl crate::VulkanContext {
    /// [`over`], for a fence of this context's.
    pub(crate) fn wait_out(&self, fence: vk::Fence) -> VkResult<()> {
        // SAFETY: the caller submitted it, and this context has the only use
        // of its queue.
        unsafe { over(self.raw_device(), fence) }
    }
}

impl VulkanFence {
    pub(crate) fn new(
        device: ash::Device,
        fence: vk::Fence,
        recorded: Vec<crate::recorded::Recorded>,
        semaphore: Option<vk::Semaphore>,
        export: Option<ash::khr::external_semaphore_fd::Device>,
        generation: crate::generation::Tag,
        lost: crate::owner::Lost,
    ) -> Self {
        Self {
            generation,
            device,
            fence,
            semaphore,
            export,
            recorded: std::sync::Mutex::new(recorded),
            #[cfg(feature = "sync-file")]
            exported: std::sync::atomic::AtomicBool::new(false),
            retired: false,
            lost,
        }
    }

    pub fn is_exportable(&self) -> bool {
        self.export.is_some() && self.semaphore.is_some()
    }

    /// Wait for the work to finish and release the fence's own objects. What
    /// the work read is the context's to release after, and a loss that the
    /// wait found, which is its only error, is the context's to record.
    ///
    /// Explicit rather than a `Drop` impl: the objects belong to a device this
    /// type only borrows, and dropping one silently while the GPU still reads
    /// its command buffer is exactly the corruption that is hard to reproduce.
    pub(crate) fn retire(&mut self) -> VkResult<()> {
        if self.retired {
            return Ok(());
        }
        self.retired = true;
        // SAFETY: waiting first guarantees nothing below is still in use.
        unsafe {
            let waited = over(&self.device, self.fence);
            if let Some(semaphore) = self.semaphore.take() {
                self.device.destroy_semaphore(semaphore, None);
            }
            self.device.destroy_fence(self.fence, None);
            waited
        }
    }
}

impl HalFence for VulkanFence {
    fn is_signaled(&self) -> Result<bool> {
        // SAFETY: the fence belongs to this device and has not been destroyed;
        // retire is the only thing that destroys it and consumes the value.
        match unsafe { self.device.get_fence_status(self.fence) } {
            Ok(signaled) => Ok(signaled),
            Err(e) => Err(self.lost.told("get_fence_status", e)),
        }
    }

    fn wait(&self, timeout: Duration) -> Result<bool> {
        let nanos = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: as above.
        let result = unsafe { self.device.wait_for_fences(&[self.fence], true, nanos) };
        match result {
            Ok(()) => Ok(true),
            // A timeout is an ordinary outcome for a frame slot still in
            // flight, so it is a value rather than an error.
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(e) => Err(self.lost.told("wait_for_fences", e)),
        }
    }

    #[cfg(feature = "sync-file")]
    fn export_sync_file(&self) -> Result<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;

        let (Some(loader), Some(semaphore)) = (&self.export, self.semaphore) else {
            return Err(Error::Unsupported(
                "this submission has no exportable payload",
            ));
        };

        // Once. Exporting takes the semaphore's pending signal with it, and
        // the submission gave it only the one, so a second export has
        // nothing to hand over: the driver is entitled to wait for a signal
        // that is never coming, and RADV does, forever. Refused instead, so
        // a caller making a failed commit again waits on the fence, which
        // exporting leaves alone.
        //
        // Set before the call rather than after it succeeds: a call that
        // failed may have taken the signal all the same.
        if self
            .exported
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(Error::Unsupported(
                "this fence's sync_file was already exported, and it has only one to give",
            ));
        }

        let info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        // SAFETY: the semaphore was created with a matching export handle type
        // and has a pending signal operation from the submission.
        let raw = unsafe { loader.get_semaphore_fd(&info) }.map_err(|e| match e {
            vk::Result::ERROR_DEVICE_LOST => Error::DeviceLost,
            e => Error::Backend {
                backend: "vulkan",
                detail: format!("get_semaphore_fd: {e:?}"),
            },
        })?;

        // A sync_file export returns -1 when the work has already completed:
        // there is nothing left to wait on, so the kernel represents it as no
        // descriptor at all. Legitimate, but not something a caller can attach
        // to a commit, so it is reported rather than passed on as a handle.
        if raw < 0 {
            return Err(Error::Unsupported(
                "the fence had already signaled, so there is no sync_file to export",
            ));
        }

        // Ownership transfers here: the driver returns a fresh descriptor and
        // closing it becomes the caller's responsibility.
        // SAFETY: the driver returned a fresh, owned descriptor.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePreference, Validated, VulkanTexture};
    use emblema_hal::{
        Batch, BlendMode, ClipState, Error, Extent2D, Material, PassDescriptor, PixelFormat,
        TextureDescriptor, TileMode,
    };
    use std::cell::{Cell, RefCell};

    thread_local! {
        /// How many waits are still to fail, and how many were asked.
        static FAILING: Cell<u32> = const { Cell::new(0) };
        static ASKED: Cell<u32> = const { Cell::new(0) };
        /// What those that fail answer.
        static ANSWER: Cell<vk::Result> =
            const { Cell::new(vk::Result::ERROR_OUT_OF_HOST_MEMORY) };
        static REAL: Cell<Option<Real>> = const { Cell::new(None) };
        /// How many submissions are still to fail.
        static REFUSED: Cell<u32> = const { Cell::new(0) };
        /// How many go through before those that fail.
        static ACCEPTED: Cell<u32> = const { Cell::new(0) };
        /// The command buffers in each submission that went through.
        static SUBMITTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        /// How many command buffers are still to fail to end.
        static UNENDED: Cell<u32> = const { Cell::new(0) };
        /// How many fences are still not to be made.
        static UNFENCED: Cell<u32> = const { Cell::new(0) };
        /// Whether a fence that is asked, by its status or by a wait of no
        /// time, says it has not signaled yet: a device slower than any here.
        static SLOW: Cell<bool> = const { Cell::new(false) };
    }

    /// The driver's own.
    #[derive(Clone, Copy)]
    struct Real {
        wait_for_fences: vk::PFN_vkWaitForFences,
        device_wait_idle: vk::PFN_vkDeviceWaitIdle,
        get_fence_status: vk::PFN_vkGetFenceStatus,
        queue_submit: vk::PFN_vkQueueSubmit,
        end_command_buffer: vk::PFN_vkEndCommandBuffer,
        create_fence: vk::PFN_vkCreateFence,
    }

    unsafe extern "system" fn create_fence(
        device: vk::Device,
        info: *const vk::FenceCreateInfo<'_>,
        callbacks: *const vk::AllocationCallbacks<'_>,
        fence: *mut vk::Fence,
    ) -> vk::Result {
        let unfenced = UNFENCED.get();
        UNFENCED.set(unfenced.saturating_sub(1));
        if unfenced > 0 {
            return vk::Result::ERROR_OUT_OF_HOST_MEMORY;
        }
        let real = REAL.get().expect("the driver's");
        // SAFETY: as this was called.
        unsafe { (real.create_fence)(device, info, callbacks, fence) }
    }

    unsafe extern "system" fn end_command_buffer(cmd: vk::CommandBuffer) -> vk::Result {
        let real = REAL.get().expect("the driver's");
        // SAFETY: as this was called.
        let ended = unsafe { (real.end_command_buffer)(cmd) };
        let unended = UNENDED.get();
        UNENDED.set(unended.saturating_sub(1));
        if unended > 0 {
            return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
        }
        ended
    }

    unsafe extern "system" fn queue_submit(
        queue: vk::Queue,
        count: u32,
        submits: *const vk::SubmitInfo<'_>,
        fence: vk::Fence,
    ) -> vk::Result {
        let (accepted, refused) = (ACCEPTED.get(), REFUSED.get());
        if accepted > 0 {
            ACCEPTED.set(accepted - 1);
        } else if refused > 0 {
            REFUSED.set(refused - 1);
            return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
        }
        // SAFETY: the caller's array, of as many as it says.
        let batches = unsafe { std::slice::from_raw_parts(submits, count as usize) };
        let commands = batches.iter().map(|b| b.command_buffer_count).sum();
        SUBMITTED.with_borrow_mut(|submitted| submitted.push(commands));
        let real = REAL.get().expect("the driver's");
        // SAFETY: as this was called.
        unsafe { (real.queue_submit)(queue, count, submits, fence) }
    }

    fn fails() -> bool {
        ASKED.set(ASKED.get() + 1);
        let failing = FAILING.get();
        FAILING.set(failing.saturating_sub(1));
        failing > 0
    }

    unsafe extern "system" fn wait_for_fences(
        device: vk::Device,
        count: u32,
        fences: *const vk::Fence,
        all: vk::Bool32,
        timeout: u64,
    ) -> vk::Result {
        if SLOW.get() && timeout == 0 {
            return vk::Result::TIMEOUT;
        }
        if fails() {
            return ANSWER.get();
        }
        let real = REAL.get().expect("the driver's");
        // SAFETY: as this was called.
        unsafe { (real.wait_for_fences)(device, count, fences, all, timeout) }
    }

    unsafe extern "system" fn device_wait_idle(device: vk::Device) -> vk::Result {
        if fails() {
            return ANSWER.get();
        }
        let real = REAL.get().expect("the driver's");
        // SAFETY: as this was called.
        unsafe { (real.device_wait_idle)(device) }
    }

    unsafe extern "system" fn get_fence_status(device: vk::Device, fence: vk::Fence) -> vk::Result {
        if SLOW.get() {
            return vk::Result::NOT_READY;
        }
        if fails() {
            return ANSWER.get();
        }
        let real = REAL.get().expect("the driver's");
        // SAFETY: as this was called.
        unsafe { (real.get_fence_status)(device, fence) }
    }

    /// A context whose waits go through those above.
    fn short() -> Option<Validated> {
        let mut ctx = Validated::new(DevicePreference::Auto).ok()?;
        let device = ctx.raw_device();
        let mut first = device.fp_v1_0().clone();
        REAL.set(Some(Real {
            wait_for_fences: first.wait_for_fences,
            device_wait_idle: first.device_wait_idle,
            get_fence_status: first.get_fence_status,
            queue_submit: first.queue_submit,
            end_command_buffer: first.end_command_buffer,
            create_fence: first.create_fence,
        }));
        first.create_fence = create_fence;
        first.end_command_buffer = end_command_buffer;
        first.queue_submit = queue_submit;
        first.wait_for_fences = wait_for_fences;
        first.device_wait_idle = device_wait_idle;
        first.get_fence_status = get_fence_status;
        let device = ash::Device::from_parts_1_3(
            device.handle(),
            first,
            device.fp_v1_1().clone(),
            device.fp_v1_2().clone(),
            device.fp_v1_3().clone(),
        );
        ctx.replace_device_functions(device);
        Some(ctx)
    }

    /// Fails the next `count` waits in `body`, and requires that they were
    /// asked for and one more, which had the device's answer.
    fn failing<T>(count: u32, body: impl FnOnce() -> T) -> T {
        FAILING.set(count);
        ASKED.set(0);
        let result = body();
        assert_eq!(FAILING.get(), 0, "all of them asked");
        assert!(ASKED.get() > count, "until the device answered");
        result
    }

    /// What a submission uses is freed after its wait, so a wait that failed
    /// is made again. The validation layer has the last word: it reports what
    /// is destroyed in use, when the context goes.
    #[test]
    fn a_wait_that_fails_frees_nothing_in_use() {
        let Some(mut ctx) = short() else { return };
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        let pass = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]);
        // One: the other way of asking answers. Three: neither did at first.
        for (count, answer) in [
            (1, vk::Result::ERROR_OUT_OF_HOST_MEMORY),
            (2, vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            (3, vk::Result::ERROR_UNKNOWN),
        ] {
            ANSWER.set(answer);
            failing(count, || {
                ctx.clear_texture(&mut texture, [0.0, 1.0, 0.0, 1.0])
                    .expect("over all the same")
            });
            let bytes = failing(count, || ctx.read_texture(&mut texture).expect("read"));
            assert_eq!(bytes[..4], [0, 255, 0, 255]);
            let fence = ctx
                .submit_batch_deferred(&mut texture, &Batch::new(), pass)
                .expect("draw");
            failing(count, || ctx.retire_fence(fence));
        }
        assert!(!ctx.is_lost());
        failing(2, || ctx.mark_lost());
        ctx.destroy_texture(texture);
    }

    /// Covers the target with the image in slot 0, which is of one color, so
    /// where it is read does not matter.
    fn an_image() -> Batch {
        let mut batch = Batch::new();
        batch
            .push(
                &[[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]],
                &[0, 1, 2],
                Material::Image {
                    to_local: [0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.5, 0.5, 1.0, 0.0],
                    slot: 0,
                    alpha: 1.0,
                    tile: [TileMode::Clamp; 2],
                    sampling: emblema_hal::Sampling::Linear,
                    source: [0.0, 0.0, 1.0, 1.0],
                    tint: [1.0; 4],
                },
                BlendMode::Src,
            )
            .expect("push");
        batch
    }

    /// A lost picture leaves each image it would have sampled, copied or drawn
    /// into where it was, holding what it held, for the next to go on from.
    /// The validation layer says so of the layouts, and the pixels of the rest.
    #[test]
    fn what_lost_work_used_is_where_it_was() {
        let Some(mut ctx) = short() else { return };
        let extent = Extent2D::new(16, 16);
        let (sampled, mipmapped, offscreen) = (
            TextureDescriptor::sampled(extent, PixelFormat::Rgba8Unorm),
            TextureDescriptor::mipmapped(extent, PixelFormat::Rgba8Unorm),
            TextureDescriptor::offscreen(extent, PixelFormat::Rgba8Unorm),
        );
        let (blue, red, green) = ([0, 0, 255, 255], [255, 0, 0, 255], [0, 255, 0, 255]);
        let clear = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]);
        let new = |ctx: &mut Validated, desc| ctx.create_texture(desc).expect("texture");
        type Lose = fn(&mut Validated, &mut VulkanTexture, &mut VulkanTexture) -> bool;
        let ways: [(&str, Lose); 7] = [
            ("a wait", |ctx, _, _| {
                REFUSED.set(1);
                ctx.finish_recorded().is_err()
            }),
            ("a deferred read", |ctx, picture, _| {
                REFUSED.set(1);
                ctx.read_texture_deferred(picture).is_err()
            }),
            ("a deferred read that does not end", |ctx, picture, _| {
                UNENDED.set(1);
                ctx.read_texture_deferred(picture).is_err()
            }),
            ("a read", |ctx, picture, _| {
                REFUSED.set(1);
                ctx.read_texture(picture).is_err()
            }),
            ("a read, and nothing before it", |ctx, picture, _| {
                // The picture is not lost here, and the read alone is.
                ctx.finish_recorded().expect("submit");
                UNENDED.set(1);
                ctx.read_texture(picture).is_err()
            }),
            ("a frame", |ctx, _, other| {
                REFUSED.set(1);
                let clear = PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]);
                ctx.submit_batch_deferred(other, &Batch::new(), clear)
                    .is_err()
            }),
            ("a submission nobody was told of", |ctx, _, other| {
                // Told of by the next submission, which gives up as well.
                REFUSED.set(1);
                ctx.finish_recorded_or_tell_later();
                ctx.read_texture(other).is_err()
            }),
        ];
        for (by, lose) in ways {
            // Written and never sampled, sampled before, with a chain, and
            // drawn into as a layer is: each is elsewhere when it is sampled.
            let mut written = new(&mut ctx, &sampled);
            let mut before = new(&mut ctx, &sampled);
            let mut chain = new(&mut ctx, &mipmapped);
            let mut layer = new(&mut ctx, &offscreen);
            let mut other = new(&mut ctx, &offscreen);
            let mut picture = new(&mut ctx, &offscreen);
            for image in [&mut written, &mut before, &mut chain] {
                ctx.write_texture(image, &blue.repeat(256)).expect("write");
            }
            ctx.submit_batch_textured(&mut picture, &an_image(), clear, &[&before])
                .expect("draw");
            for texture in [&mut layer, &mut other] {
                ctx.submit_batch_textured(texture, &an_image(), clear, &[&before])
                    .expect("draw");
            }
            let copy_from = |ctx: &mut Validated, source: &VulkanTexture| {
                let mut copy = ctx.create_texture(&sampled).expect("texture");
                ctx.record_copy_texture(source, &mut copy).expect("copy");
                copy
            };

            // Each moved twice over by what is lost, and one of them drawn.
            let lost_copy = copy_from(&mut ctx, &written);
            for image in [&written, &before, &chain, &layer, &written] {
                ctx.record_batch_textured(&mut picture, &an_image(), clear, &[image])
                    .expect("record");
            }
            ctx.record_batch_textured(&mut layer, &Batch::new(), clear, &[])
                .expect("record");
            let copy = copy_from(&mut ctx, &before);
            assert!(lose(&mut ctx, &mut picture, &mut other), "{by}");
            assert_eq!((REFUSED.get(), UNENDED.get()), (0, 0), "{by}");
            assert!(!ctx.is_lost(), "{by}");

            // Read where it is, before anything is drawn over it.
            let bytes = ctx.read_texture(&mut picture).expect("read");
            assert_eq!(bytes[..4], blue, "{by}");
            let kept = by == "a read, and nothing before it";
            let of_layer = if kept { red } else { blue };
            for (image, color) in [
                (&written, blue),
                (&before, blue),
                (&chain, blue),
                (&layer, of_layer),
            ] {
                // Over another color, so that nothing drawn is not a pass.
                let over = PassDescriptor::clear([0.0, 1.0, 0.0, 1.0]);
                ctx.submit_batch_textured(&mut picture, &Batch::new(), over, &[])
                    .expect("clear");
                assert_eq!(
                    ctx.read_texture(&mut picture).expect("read")[..4],
                    green,
                    "{by}"
                );
                ctx.submit_batch_textured(&mut picture, &an_image(), clear, &[image])
                    .expect("draw");
                let bytes = ctx.read_texture(&mut picture).expect("read");
                assert_eq!(bytes[..4], color, "{by}");
            }
            // And what a lost frame would have drawn over is still there.
            let bytes = ctx.read_texture(&mut other).expect("read");
            assert_eq!(bytes[..4], blue, "{by}");
            for texture in [
                written, before, chain, layer, other, picture, copy, lost_copy,
            ] {
                ctx.destroy_texture(texture);
            }
        }
    }

    /// The ways to submit, each with one command buffer of its own but the
    /// first.
    type Submit = fn(&mut Validated, &mut VulkanTexture) -> Result<()>;
    const SUBMITS: [(&str, u32, Submit); 4] = [
        ("a wait", 0, |ctx, _| ctx.finish_recorded()),
        ("a read", 1, |ctx, other| {
            ctx.read_texture(other).map(|_| ())
        }),
        ("a deferred read", 1, |ctx, other| {
            ctx.read_texture_deferred(other)?.finish().map(|_| ())
        }),
        ("a frame", 1, |ctx, other| {
            let clear = PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]);
            let fence = ctx.submit_batch_deferred(other, &Batch::new(), clear)?;
            ctx.retire_fence(fence);
            Ok(())
        }),
    ];

    /// On a driver that loses a part of a long submission it goes in parts, in
    /// order, each pass reading what the one before it drew. On any other it
    /// is one.
    #[test]
    fn a_long_submission_goes_in_parts() {
        let Some(mut ctx) = short() else { return };
        let most = crate::recorded::COMMANDS_TOGETHER as u32;
        assert!(most <= 29, "more than was measured to be drawn whole");
        let desc = TextureDescriptor::offscreen(Extent2D::new(16, 16), PixelFormat::Rgba8Unorm);
        let mut pair = [0, 1].map(|_| ctx.create_texture(&desc).expect("texture"));
        let mut other = ctx.create_texture(&desc).expect("texture");
        ctx.clear_texture(&mut other, [0.0; 4]).expect("clear");
        // A context's first draw submits by itself what it makes once.
        let clear = PassDescriptor::clear([0.0; 4]);
        ctx.submit_batch_textured(&mut pair[0], &an_image(), clear, &[&other])
            .expect("draw");
        for split in [true, false] {
            ctx.splits_long_submissions = split;
            for (by, own, submit) in SUBMITS {
                for passes in [1, most - 1, most, most + 1, 2 * most + 1, 3 * most] {
                    let by = format!("{by}, {passes} passes, split {split}");
                    let shade = passes as u8;
                    let first = PassDescriptor::clear([f32::from(shade) / 255.0, 0.0, 0.0, 1.0]);
                    let over = PassDescriptor::clear([0.0, 1.0, 0.0, 1.0]);
                    ctx.record_batch_textured(&mut pair[0], &Batch::new(), first, &[])
                        .expect("record");
                    for _ in 1..passes {
                        let [from, to] = &mut pair;
                        ctx.record_batch_textured(to, &an_image(), over, &[from])
                            .expect("record");
                        pair.swap(0, 1);
                    }
                    let before = ctx.submissions();
                    SUBMITTED.take();
                    submit(&mut ctx, &mut other).expect("submit");
                    let parts = SUBMITTED.take();
                    assert_eq!(ctx.submissions(), before + 1, "{by}");
                    assert_eq!(parts.iter().sum::<u32>(), passes + own, "{by}");
                    if split {
                        let (last, ahead) = parts.split_last().expect("one at least");
                        assert!((1..=most).contains(last), "{by}: {parts:?}");
                        assert!(ahead.iter().all(|&part| part == most), "{by}: {parts:?}");
                    } else {
                        assert_eq!(parts.len(), 1, "{by}");
                    }
                    let bytes = ctx.read_texture(&mut pair[0]).expect("read");
                    assert_eq!(bytes[..4], [shade, 0, 0, 255], "{by}");
                }
            }
        }
        for texture in pair.into_iter().chain([other]) {
            ctx.destroy_texture(texture);
        }
    }

    /// Where a later part is refused the earlier ones have run: the device is
    /// waited for before what they use is freed, they are seen, and only what
    /// was never submitted is undone.
    #[test]
    fn a_part_refused_undoes_itself_and_what_follows() {
        let Some(mut ctx) = short() else { return };
        ctx.splits_long_submissions = true;
        let most = crate::recorded::COMMANDS_TOGETHER;
        let desc = TextureDescriptor::offscreen(Extent2D::new(16, 16), PixelFormat::Rgba8Unorm);
        let clear = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]);
        let mut other = ctx.create_texture(&desc).expect("texture");
        ctx.clear_texture(&mut other, [0.0; 4]).expect("clear");
        let mut scratch = ctx.create_texture(&desc).expect("texture");
        for (by, _, submit) in SUBMITS {
            for accepted in 0..=2 {
                let by = format!("{by}, {accepted} accepted");
                let mut pictures = Vec::new();
                for _ in 0..2 * most + 2 {
                    let mut picture = ctx.create_texture(&desc).expect("texture");
                    ctx.clear_texture(&mut picture, [0.0, 0.0, 1.0, 1.0])
                        .expect("clear");
                    // To where sampling has it, which drawing moves it from.
                    ctx.submit_batch_textured(&mut scratch, &an_image(), clear, &[&picture])
                        .expect("draw");
                    pictures.push(picture);
                }
                for picture in &mut pictures {
                    ctx.record_batch_textured(picture, &Batch::new(), clear, &[])
                        .expect("record");
                }
                ACCEPTED.set(accepted);
                REFUSED.set(1);
                ASKED.set(0);
                assert!(submit(&mut ctx, &mut other).is_err(), "{by}");
                assert_eq!((ACCEPTED.get(), REFUSED.get()), (0, 0), "{by}");
                assert_eq!(ASKED.get(), u32::from(accepted > 0), "{by}: waited");
                assert!(!ctx.is_lost(), "{by}");
                for (at, picture) in pictures.iter_mut().enumerate() {
                    let ran = at < accepted as usize * most;
                    let color = if ran {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 255, 255]
                    };
                    let bytes = ctx.read_texture(picture).expect("read");
                    assert_eq!(bytes[..4], color, "{by}: picture {at}");
                }
                for picture in pictures {
                    ctx.destroy_texture(picture);
                }
            }
        }
        // And a device lost meanwhile is known to be.
        for _ in 0..=most {
            ctx.record_batch_textured(&mut scratch, &Batch::new(), clear, &[])
                .expect("record");
        }
        ACCEPTED.set(1);
        REFUSED.set(1);
        ANSWER.set(vk::Result::ERROR_DEVICE_LOST);
        FAILING.set(1);
        let lost = ctx.finish_recorded();
        assert!(matches!(lost, Err(Error::DeviceLost)), "{lost:?}");
        assert!(ctx.is_lost());
        for texture in [scratch, other] {
            ctx.destroy_texture(texture);
        }
    }

    /// Whatever records, and whatever fails of it: an image is tracked as where
    /// what is still to run leaves it, and as where it was if nothing is.
    #[test]
    fn every_recording_that_fails_moves_nothing() {
        let Some(mut ctx) = short() else { return };
        let extent = Extent2D::new(16, 16);
        const CLEAR: PassDescriptor = PassDescriptor {
            clear: Some([1.0, 0.0, 0.0, 1.0]),
            samples: 1,
            viewport: None,
        };
        let blue = [0, 0, 255, 255];
        /// The picture, an image and one with a chain.
        type Three = [VulkanTexture; 3];
        type Fail = fn(&mut Validated, &mut Three) -> Result<()>;
        // Whether what was recorded before is still to run.
        let ways: [(&str, bool, Fail); 13] = [
            ("a pass", true, |ctx, [picture, image, _]| {
                UNENDED.set(1);
                // Twice, which is one image to put back.
                ctx.record_batch_textured(picture, &an_image(), CLEAR, &[image, image])
            }),
            ("a clear", true, |ctx, [picture, ..]| {
                UNENDED.set(1);
                ctx.record_batch_textured(picture, &Batch::new(), CLEAR, &[])
            }),
            ("a write", true, |ctx, [_, image, _]| {
                UNENDED.set(1);
                ctx.record_write_texture(image, &[9; 1024])
            }),
            ("a write of a part", true, |ctx, [_, image, _]| {
                UNENDED.set(1);
                ctx.record_write_texture_region(image, [1, 1], Extent2D::new(1, 1), &[9; 4])
            }),
            ("a copy", true, |ctx, [_, image, chain]| {
                UNENDED.set(1);
                ctx.record_copy_texture(image, chain)
            }),
            ("a frame", true, |ctx, [picture, ..]| {
                UNENDED.set(1);
                ctx.submit_batch_deferred(picture, &Batch::new(), CLEAR)
                    .map(|_| ())
            }),
            ("a read", true, |ctx, [picture, ..]| {
                UNENDED.set(1);
                ctx.read_texture(picture).map(|_| ())
            }),
            ("a read's fence", true, |ctx, [picture, ..]| {
                UNFENCED.set(1);
                ctx.read_texture(picture).map(|_| ())
            }),
            ("a deferred read's fence", true, |ctx, [picture, ..]| {
                UNFENCED.set(1);
                ctx.read_texture_deferred(picture).map(|_| ())
            }),
            ("a frame's fence", false, |ctx, [picture, ..]| {
                UNFENCED.set(1);
                ctx.submit_batch_deferred(picture, &Batch::new(), CLEAR)
                    .map(|_| ())
            }),
            ("a read's submission", false, |ctx, [picture, ..]| {
                REFUSED.set(1);
                ctx.read_texture(picture).map(|_| ())
            }),
            ("a wait's fence", false, |ctx, [_, image, _]| {
                ctx.record_write_texture(image, &[9; 1024])?;
                UNFENCED.set(1);
                ctx.finish_recorded()
            }),
            ("the context, going", false, |ctx, _| {
                ctx.discard_recorded();
                Err(Error::DeviceLost)
            }),
        ];
        let at = |three: &Three| three.each_ref().map(VulkanTexture::layout);
        for (what, still_runs, fail) in ways {
            for after_others in [false, true] {
                let by = format!("{what}, after others: {after_others}");
                let mut three = [
                    TextureDescriptor::offscreen(extent, PixelFormat::Rgba8Unorm),
                    TextureDescriptor::sampled(extent, PixelFormat::Rgba8Unorm),
                    TextureDescriptor::mipmapped(extent, PixelFormat::Rgba8Unorm),
                ]
                .map(|desc| ctx.create_texture(&desc).expect("texture"));
                for texture in &mut three {
                    ctx.write_texture(texture, &blue.repeat(256))
                        .expect("write");
                }
                // And none of them where a write or a copy would leave it.
                let [picture, image, chain] = &mut three;
                ctx.submit_batch_textured(picture, &an_image(), CLEAR, &[image, chain])
                    .expect("draw");
                let mut left = at(&three);
                if after_others {
                    let [picture, image, chain] = &mut three;
                    ctx.record_copy_texture(image, chain).expect("record");
                    ctx.record_batch_textured(picture, &an_image(), CLEAR, &[chain])
                        .expect("record");
                    ctx.record_write_texture(image, &blue.repeat(256))
                        .expect("record");
                    if still_runs {
                        left = at(&three);
                    }
                }
                fail(&mut ctx, &mut three).expect_err(&by);
                assert_eq!(
                    (REFUSED.get(), UNENDED.get(), UNFENCED.get()),
                    (0, 0, 0),
                    "{by}"
                );
                assert_eq!(at(&three), left, "{by}");
                for texture in &mut three {
                    let bytes = ctx.read_texture(texture).expect("read");
                    assert_eq!(bytes, blue.repeat(256), "{by}");
                }
                for texture in three {
                    ctx.destroy_texture(texture);
                }
            }
        }
    }

    /// A pass that needs room for its buffers submits what came before it, and
    /// is itself recorded after that: only what did not run is put back.
    #[test]
    fn a_submission_inside_a_recording_is_not_undone_with_it() {
        for lost in [false, true] {
            let Some(mut ctx) = short() else { return };
            let pass = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]).with_samples(4);
            let blue = [0, 0, 255, 255];
            let mut image = ctx
                .create_texture(&TextureDescriptor::sampled(
                    Extent2D::new(16, 16),
                    PixelFormat::Rgba8Unorm,
                ))
                .expect("image");
            ctx.write_texture(&mut image, &blue.repeat(256))
                .expect("write");
            let written = image.layout();
            // One size more than is recorded without a submission.
            let most = crate::recorded::SIZES_RECORDED;
            let mut targets: Vec<VulkanTexture> = (0..=most as u32)
                .map(|n| Extent2D::new(16 + n, 16))
                .map(|extent| TextureDescriptor::offscreen(extent, PixelFormat::Rgba8Unorm))
                .map(|desc| ctx.create_texture(&desc).expect("target"))
                .collect();
            for (n, target) in targets.iter_mut().enumerate() {
                let last = n == most;
                REFUSED.set(u32::from(last && lost));
                let recorded = ctx.record_batch_textured(target, &an_image(), pass, &[&image]);
                assert_eq!(recorded.is_err(), last && lost, "{n}: {recorded:?}");
            }
            assert_eq!(REFUSED.get(), 0, "the last submitted the others");
            if !lost {
                REFUSED.set(1);
                ctx.finish_recorded().expect_err("the last");
            }
            let of = |ran, otherwise| if lost { otherwise } else { ran };
            let new = vk::ImageLayout::UNDEFINED;
            let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let drawn = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
            assert_eq!(image.layout(), of(sampled, written));
            assert_eq!(targets[most - 1].layout(), of(drawn, new));
            assert_eq!(targets[most].layout(), new);
            for mut target in targets {
                ctx.submit_batch_textured(&mut target, &an_image(), pass, &[&image])
                    .expect("draw");
                let bytes = ctx.read_texture(&mut target).expect("read");
                assert_eq!(bytes[..4], blue);
                ctx.destroy_texture(target);
            }
            ctx.destroy_texture(image);
        }
    }

    /// Pictures drawn from layers that are destroyed as soon as each is
    /// recorded, all read without waiting, and a device that finishes none of
    /// them until it is waited for. What is held stays within twice what one
    /// set of recordings may hold, and no more is waited for than that takes.
    #[test]
    fn reads_under_way_hold_no_more_between_them_than_two_sets() {
        let Some(mut ctx) = short() else { return };
        let clear = PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]);
        let target = TextureDescriptor::offscreen(Extent2D::new(16, 16), PixelFormat::Rgba8Unorm);
        let reads = crate::readback::MOST_PENDING_READS;
        // By their bytes, twelve layers being three quarters of what a set may
        // hold on this device, and by how many there are.
        let set = crate::recorded::held_bytes(ctx.capabilities().gpu.device_local_memory);
        let running = |ctx: &crate::VulkanContext| {
            let under_way = ctx.reads.iter().filter(|r| !r.recorded().is_empty());
            under_way.count()
        };
        for (by, layers, side) in [("bytes", 12, (set / 64).isqrt() as u32), ("count", 40, 16)] {
            let desc =
                TextureDescriptor::offscreen(Extent2D::new(side, side), PixelFormat::Rgba8Unorm);
            SLOW.set(true);
            let mut pictures = Vec::new();
            let (mut together, mut most) = (0, (0, 0));
            for n in 0..reads as u8 {
                let mut picture = ctx.create_texture(&target).expect("picture");
                for layer in 0..layers {
                    // The last is the one that shows.
                    let shade = f32::from(if layer + 1 == layers { n } else { 99 }) / 255.0;
                    let mut texture = ctx.create_texture(&desc).expect("layer");
                    ctx.record_clear(&mut texture, [shade, 0.0, 0.0, 1.0])
                        .expect("record");
                    ctx.record_batch_textured(&mut picture, &an_image(), clear, &[&texture])
                        .expect("record");
                    let before = running(&ctx);
                    ctx.destroy_texture(texture);
                    assert!(before - running(&ctx) <= 1, "{by}: waited for more");
                    let held = ctx.held_in_all();
                    assert!(held.0 <= 128 && held.1 <= 2 * set, "{by}: {held:?}");
                    most = (most.0.max(held.0), most.1.max(held.1));
                }
                let read = ctx.read_texture_deferred(&mut picture).expect("read");
                pictures.push((picture, read));
                together = together.max(running(&ctx));
            }
            assert!(together >= 2, "{by}: each waited for the one before it");
            // Most of what may be held is: it is not one set after another.
            assert!(most.0 > 64 || most.1 > set, "{by}: {most:?}");
            // A picture destroyed while its read is under way is within it too.
            let mut taken = Vec::new();
            for (picture, read) in pictures {
                ctx.destroy_texture(picture);
                let held = ctx.held_in_all();
                assert!(held.0 <= 128 && held.1 <= 2 * set, "{by}: {held:?}");
                taken.push(read);
            }
            SLOW.set(false);
            for (n, read) in taken.into_iter().enumerate() {
                let pixels = read.finish().expect("finish");
                assert_eq!(pixels[..4], [n as u8, 0, 0, 255], "{by}: picture {n}");
            }
            ctx.release_finished();
            assert_eq!(ctx.held_in_all(), (0, 0), "{by}: all given back");
        }
    }

    /// A layer of four samples filled with `shade`, through a clip or not, and
    /// so with a stencil buffer or not.
    fn a_layer(ctx: &mut Validated, extent: Extent2D, shade: u8, clipped: bool) -> VulkanTexture {
        let desc = TextureDescriptor::offscreen(extent, PixelFormat::Rgba8Unorm);
        let mut layer = ctx.create_texture(&desc).expect("layer");
        let mut batch = Batch::new();
        let mut fill = |color, stencil| {
            let all = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]];
            let (blend, filter) = (BlendMode::SrcOver, emblema_hal::ColorFilter::None);
            batch
                .push_with(&all, &[0, 1, 2], color, filter, blend, None, stencil)
                .expect("fill");
        };
        let color = Material::Solid([f32::from(shade) / 255.0, 0.0, 0.0, 1.0]);
        if clipped {
            let (reference, role) = (0, emblema_hal::ClipRole::Narrow);
            fill(color.clone(), ClipState { reference, role });
            let role = emblema_hal::ClipRole::Content;
            fill(color, ClipState { reference: 1, role });
        } else {
            fill(color, ClipState::UNCLIPPED);
        }
        let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
        ctx.record_batch_textured(&mut layer, &batch, pass, &[])
            .expect("record");
        layer
    }

    /// Pictures of layers at four samples, all read without waiting, and a
    /// device that finishes none of them until it is waited for. Where every
    /// layer is of another size the buffers they are drawn through stay within
    /// one bound for all, and no more is waited for than that takes. Where the
    /// sizes repeat the buffers are shared, and nothing waits.
    #[test]
    fn reads_under_way_share_one_bound_on_pass_buffers() {
        let Some(mut ctx) = short() else { return };
        if !ctx.capabilities().sample_counts.supports(4) {
            return;
        }
        let most = crate::recorded::pass_buffer_bytes(ctx.capabilities().gpu.device_local_memory);
        let running = |ctx: &crate::VulkanContext| {
            let under_way = ctx.reads.iter().filter(|r| !r.recorded().is_empty());
            under_way.count()
        };
        let clear = PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]);
        let small = TextureDescriptor::offscreen(Extent2D::new(16, 16), PixelFormat::Rgba8Unorm);
        // A context's first draw waits for the device, for what it makes once.
        let mut first = a_layer(&mut ctx, small.extent, 0, true);
        ctx.finish_recorded().expect("draw");
        ctx.clear_texture(&mut first, [0.0; 4]).expect("clear");
        ctx.destroy_texture(first);
        let reads = crate::readback::MOST_PENDING_READS;
        for (clipped, differ) in [(false, true), (true, true), (false, false)] {
            let by = format!("clipped {clipped}, sizes differ {differ}");
            // A sixteenth of the bound for the buffers of each layer.
            let side = side_of(&ctx, most / 16, clipped);
            ctx.release_pass_buffers();
            SLOW.set(true);
            let (mut pictures, mut live) = (Vec::new(), Vec::new());
            let (mut together, mut peak) = (0, 0);
            for n in 0..reads as u32 {
                let mut picture = ctx.create_texture(&small).expect("picture");
                for l in 0..4 {
                    let taller = if differ { 8 * (4 * n + l) } else { 0 };
                    let extent = Extent2D::new(side, side + taller);
                    let before = running(&ctx);
                    // Kept until the end, so that only the buffers are bounded.
                    let layer = a_layer(&mut ctx, extent, n as u8, clipped);
                    let waited = before - running(&ctx);
                    assert!(waited <= 1, "{by}: waited for more");
                    if waited == 1 {
                        // What that read had used does not stay beside the rest.
                        let color = ctx.kept_color.iter().map(|b| b.pooled_size());
                        let stencil = ctx.kept_stencil.iter().map(|b| b.pooled_size());
                        let kept = color.chain(stencil).sum::<u64>();
                        assert!(kept <= most + most / 8, "{by}: {kept} kept of {most}");
                    }
                    ctx.record_batch_textured(&mut picture, &an_image(), clear, &[&layer])
                        .expect("record");
                    live.push(layer);
                    let (recorded, read) = ctx.pass_buffers_in_use();
                    // A sixteenth is not waited for, and what a driver pads
                    // its images with is not known before one is made.
                    assert!(
                        recorded + read <= most + most / 8,
                        "{by}: {recorded} {read}"
                    );
                    peak = peak.max(recorded + read);
                }
                let read = ctx.read_texture_deferred(&mut picture).expect("read");
                pictures.push((picture, read));
                together = together.max(running(&ctx));
            }
            if ctx.lazily_allocated_pass_buffer_bytes() > 0 || !differ {
                assert_eq!(running(&ctx), reads, "{by}: nothing to wait for");
            } else {
                assert!(running(&ctx) < reads, "{by}: some had to be waited for");
                assert!(together >= 2, "{by}: each waited for the one before it");
                assert!(peak > most / 2, "{by}: {peak} of {most}");
            }
            SLOW.set(false);
            for (n, (picture, read)) in pictures.into_iter().enumerate() {
                let pixels = read.finish().expect("finish");
                assert_eq!(pixels[..4], [n as u8, 0, 0, 255], "{by}: picture {n}");
                live.push(picture);
            }
            for texture in live {
                ctx.destroy_texture(texture);
            }
        }
    }

    /// The side of a square layer whose buffers take about `bytes`.
    fn side_of(ctx: &Validated, bytes: u64, clipped: bool) -> u32 {
        let stencil = crate::stencil::stencil_format(ctx).map(crate::stencil::texel_bytes);
        let texel = 4 + if clipped {
            stencil.expect("a format")
        } else {
            0
        };
        (bytes / (4 * texel)).isqrt() as u32
    }

    /// Parts of the bound, in sixteenths, that a layer of its own size takes.
    fn a_part(ctx: &mut Validated, sixteenths: u64) -> VulkanTexture {
        let most = crate::recorded::pass_buffer_bytes(ctx.capabilities().gpu.device_local_memory);
        let side = side_of(ctx, most * sixteenths / 16, false);
        a_layer(ctx, Extent2D::new(side, side), 0, false)
    }

    /// A context on a device finishing nothing until it is waited for, whose
    /// buffers for passes take memory.
    fn slow_with_pass_buffers() -> Option<Validated> {
        let mut ctx = short()?;
        if !ctx.capabilities().sample_counts.supports(4) {
            return None;
        }
        // A context's first draw waits for the device, for what it makes once.
        let first = a_layer(&mut ctx, Extent2D::new(16, 16), 0, true);
        ctx.finish_recorded().expect("draw");
        ctx.destroy_texture(first);
        let lazy = ctx.lazily_allocated_pass_buffer_bytes() > 0;
        ctx.release_pass_buffers();
        SLOW.set(true);
        (!lazy).then_some(ctx)
    }

    /// One picture with more buffers than may be in use beside reads waits for
    /// a read that holds many, not for one that holds few, and is one
    /// submission: nothing waits for the picture itself.
    #[test]
    fn a_picture_past_the_bound_on_pass_buffers_waits_only_for_what_helps() {
        for (part, waits) in [(6, true), (1, false)] {
            let Some(mut ctx) = slow_with_pass_buffers() else {
                SLOW.set(false);
                return;
            };
            let mut shown = a_part(&mut ctx, part);
            let read = ctx.read_texture_deferred(&mut shown).expect("read");
            let before = ctx.submissions();
            let layers = [5, 4, 3, 7].map(|part| a_part(&mut ctx, part));
            assert_eq!(ctx.submissions(), before, "recorded whole");
            let running = ctx.reads.iter().any(|r| !r.recorded().is_empty());
            assert_eq!(running, !waits, "{part} sixteenths");
            SLOW.set(false);
            ctx.finish_recorded().expect("submit");
            assert_eq!(ctx.submissions(), before + 1);
            read.finish().expect("finish");
            for layer in layers.into_iter().chain([shown]) {
                ctx.destroy_texture(layer);
            }
        }
    }

    /// A buffer that a frame in flight uses too stays whichever read is over,
    /// so none is waited for on its account.
    #[test]
    fn a_read_that_shares_its_buffer_with_a_frame_is_not_waited_for() {
        let Some(mut ctx) = slow_with_pass_buffers() else {
            SLOW.set(false);
            return;
        };
        let mut shown = a_part(&mut ctx, 8);
        let read = ctx.read_texture_deferred(&mut shown).expect("read");
        let (extent, format) = (shown.extent(), PixelFormat::Rgba8Unorm);
        let mut root = ctx
            .create_texture(&TextureDescriptor::offscreen(extent, format))
            .expect("root");
        let mut batch = Batch::new();
        let all = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]];
        batch
            .push(&all, &[0, 1, 2], Material::Solid([1.0; 4]), BlendMode::Src)
            .expect("fill");
        let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
        let frame = ctx
            .submit_batch_deferred(&mut root, &batch, pass)
            .expect("frame");
        let (others, reads) = ctx.pass_buffers_in_use();
        assert!(others > 0 && reads == 0, "{others} {reads}");
        let layer = a_part(&mut ctx, 9);
        let running = ctx.reads.iter().any(|r| !r.recorded().is_empty());
        assert!(running, "it was waited for");
        SLOW.set(false);
        assert!(frame.wait(Duration::from_secs(10)).expect("wait"));
        ctx.retire_fence(frame);
        read.finish().expect("finish");
        ctx.finish_recorded().expect("submit");
        for texture in [shown, root, layer] {
            ctx.destroy_texture(texture);
        }
    }

    /// What was waited for uses no buffer, before anything else is asked of the
    /// context, and is no reason to wait for a read.
    #[test]
    fn a_picture_that_was_waited_for_uses_no_pass_buffer() {
        let Some(mut ctx) = slow_with_pass_buffers() else {
            SLOW.set(false);
            return;
        };
        let mut over = a_part(&mut ctx, 6);
        ctx.finish_recorded().expect("draw");
        let mut shown = a_part(&mut ctx, 5);
        let read = ctx.read_texture_deferred(&mut shown).expect("read");
        // Through the buffer kept, and with the read below.
        let again = a_part(&mut ctx, 6);
        ctx.read_texture(&mut over).expect("read");
        let layer = a_part(&mut ctx, 7);
        let running = ctx.reads.iter().any(|r| !r.recorded().is_empty());
        assert!(running, "it was waited for");
        SLOW.set(false);
        read.finish().expect("finish");
        ctx.finish_recorded().expect("submit");
        for texture in [over, shown, again, layer] {
            ctx.destroy_texture(texture);
        }
    }

    /// Next to nothing is not waited for, however little room there is.
    #[test]
    fn a_read_of_a_small_picture_is_not_waited_for() {
        let Some(mut ctx) = slow_with_pass_buffers() else {
            SLOW.set(false);
            return;
        };
        let mut shown = a_layer(&mut ctx, Extent2D::new(16, 16), 0, false);
        let read = ctx.read_texture_deferred(&mut shown).expect("read");
        let most = crate::recorded::pass_buffer_bytes(ctx.capabilities().gpu.device_local_memory);
        // One pass on its own, asked for exactly what the bound is.
        let texel = most / 1024 / 1024 / 4;
        ctx.make_room_for_a_pass_buffer(Extent2D::new(1024, 1024), 4, texel)
            .expect("room");
        let running = ctx.reads.iter().any(|r| !r.recorded().is_empty());
        assert!(running, "it was waited for");
        SLOW.set(false);
        read.finish().expect("finish");
        ctx.destroy_texture(shown);
    }

    /// Where a read is waited for, what it used goes to make room, and what a
    /// frame loop left for its next frame stays: where the rest fits then, and
    /// where the new buffer is past the bound whatever goes.
    #[test]
    fn a_frame_keeps_its_idle_buffer_where_a_read_is_waited_for() {
        for (own, used, new) in [(4, 8, vec![9]), (1, 5, vec![10, 8])] {
            let Some(mut ctx) = slow_with_pass_buffers() else {
                SLOW.set(false);
                return;
            };
            let frame = a_part(&mut ctx, own);
            ctx.finish_recorded().expect("draw");
            let idle = ctx.kept_color.unheld().next().expect("kept").0;
            let mut shown = a_part(&mut ctx, used);
            let read = ctx.read_texture_deferred(&mut shown).expect("read");
            let layers: Vec<_> = new.iter().map(|part| a_part(&mut ctx, *part)).collect();
            let running = ctx.reads.iter().any(|r| !r.recorded().is_empty());
            assert!(!running, "{used:?} {new:?}: not waited for");
            let stays = ctx.kept_color.unheld().any(|(id, _, _)| id == idle);
            assert!(stays, "{used:?} {new:?}: gone");
            let kept = ctx.pass_buffers_kept();
            assert_eq!(kept, 1 + new.len(), "{used:?} {new:?}: the read's stays");
            SLOW.set(false);
            read.finish().expect("finish");
            ctx.finish_recorded().expect("submit");
            for texture in layers.into_iter().chain([shown, frame]) {
                ctx.destroy_texture(texture);
            }
        }
    }

    /// A texture that cannot be held is waited for until no read uses it, and
    /// not for the reads started after those: one larger than all that may be
    /// held, and one that something recorded since uses too.
    #[test]
    fn a_destroyed_texture_waits_for_no_read_that_does_not_use_it() {
        let Some(mut ctx) = short() else { return };
        let set = crate::recorded::held_bytes(ctx.capabilities().gpu.device_local_memory);
        let clear = PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]);
        let square =
            |side| TextureDescriptor::offscreen(Extent2D::new(side, side), PixelFormat::Rgba8Unorm);
        // A context's first draw waits for the device, for what it makes once.
        let mut over = ctx.create_texture(&square(16)).expect("over");
        let image = ctx.create_texture(&square(16)).expect("image");
        ctx.submit_batch_textured(&mut over, &an_image(), clear, &[&image])
            .expect("draw");
        ctx.destroy_texture(over);
        ctx.destroy_texture(image);
        // Four bytes a pixel, and two and a quarter sets.
        let large = (set * 9 / 16).isqrt() as u32;
        for (by, side) in [("too large", large), ("recorded since", 16)] {
            SLOW.set(true);
            let mut first = ctx.create_texture(&square(side)).expect("first");
            ctx.record_clear(&mut first, [1.0, 0.0, 0.0, 1.0])
                .expect("record");
            let mut reads = vec![ctx.read_texture_deferred(&mut first).expect("read")];
            let mut others = Vec::new();
            for _ in 0..2 {
                let mut other = ctx.create_texture(&square(16)).expect("other");
                ctx.record_clear(&mut other, [0.0, 1.0, 0.0, 1.0])
                    .expect("record");
                reads.push(ctx.read_texture_deferred(&mut other).expect("read"));
                others.push(other);
            }
            let mut over = ctx.create_texture(&square(16)).expect("over");
            if by == "recorded since" {
                ctx.record_batch_textured(&mut over, &an_image(), clear, &[&first])
                    .expect("record");
            }
            let before = ctx.reads.iter().filter(|r| !r.recorded().is_empty());
            assert_eq!(before.count(), 3, "{by}: all under way");
            ctx.destroy_texture(first);
            let running: Vec<_> = ctx.reads.iter().map(|r| !r.recorded().is_empty()).collect();
            SLOW.set(false);
            assert_eq!(running, [false, true, true], "{by}");
            if by == "recorded since" {
                let pixels = ctx.read_texture(&mut over).expect("read");
                assert_eq!(pixels[..4], [255, 0, 0, 255], "drawn from it");
            }
            for (n, read) in reads.into_iter().enumerate() {
                let want = if n == 0 {
                    [255, 0, 0, 255]
                } else {
                    [0, 255, 0, 255]
                };
                assert_eq!(read.finish().expect("finish")[..4], want, "{by}: {n}");
            }
            others.push(over);
            for texture in others {
                ctx.destroy_texture(texture);
            }
        }
    }

    /// Destroying a texture can submit what was recorded, and returns nothing.
    /// Where that fails the pictures recorded are never drawn, which whoever
    /// reads one next has to be told; and one can then be drawn again.
    #[test]
    fn a_submission_that_fails_unseen_is_told_later() {
        let Some(mut ctx) = short() else { return };
        let new = |ctx: &mut Validated| {
            ctx.create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture")
        };
        let pass = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]);
        let mut drawing = Batch::new();
        drawing
            .push(
                &[[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]],
                &[0, 1, 2],
                Material::solid([1.0, 0.0, 0.0, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("push");
        let mut picture = new(&mut ctx);
        ctx.clear_texture(&mut picture, [0.0, 1.0, 0.0, 1.0])
            .expect("clear");
        let mut other = new(&mut ctx);
        for (at, by) in ["a deferred read", "a read", "a frame", "nothing recorded"]
            .into_iter()
            .enumerate()
        {
            // One that draws and one that only clears leave a texture in
            // different layouts, and each is drawn again as the other.
            let (first, again) = if at % 2 == 0 {
                (&drawing, &Batch::new())
            } else {
                (&Batch::new(), &drawing)
            };
            ctx.record_batch_textured(&mut picture, first, pass, &[])
                .expect("record");
            REFUSED.set(1);
            // Up to the bound on what is held for recordings, and past it,
            // which leaves nothing recorded.
            for _ in 0..80 {
                if REFUSED.get() == 0 {
                    break;
                }
                let mut layer = new(&mut ctx);
                ctx.record_batch_textured(&mut layer, &Batch::new(), pass, &[])
                    .expect("record");
                ctx.destroy_texture(layer);
            }
            assert_eq!(REFUSED.get(), 0, "something was submitted");
            let told = match by {
                "a deferred read" => ctx.read_texture_deferred(&mut picture).map(|_| ()),
                "a read" => ctx.read_texture(&mut picture).map(|_| ()),
                "a frame" => ctx
                    .submit_batch_deferred(&mut other, &drawing, pass)
                    .map(|_| ()),
                _ => ctx.finish_recorded(),
            };
            assert!(told.is_err(), "{by}: the picture was never drawn");
            assert!(!ctx.is_lost());
            // Told once, and drawn again from a clear.
            ctx.record_batch_textured(&mut picture, again, pass, &[])
                .expect("record");
            let bytes = ctx.read_texture(&mut picture).expect("read");
            assert_eq!(bytes[..4], [255, 0, 0, 255]);
            // A read that fails leaves it as it was.
            ctx.submit_batch_textured(&mut picture, &drawing, pass, &[])
                .expect("draw");
            REFUSED.set(1);
            assert!(ctx.read_texture(&mut picture).is_err());
            assert_eq!(ctx.read_texture(&mut picture).expect("read"), bytes);
        }
        // An image a lost picture would have sampled can be written again.
        let mut image = ctx
            .create_texture(&TextureDescriptor::sampled(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("image");
        let texels = [0, 0, 255, 255].repeat(256);
        ctx.write_texture(&mut image, &texels).expect("write");
        let sampling = an_image();
        REFUSED.set(1);
        ctx.submit_batch_textured(&mut picture, &sampling, pass, &[&image])
            .expect_err("refused");
        ctx.write_texture(&mut image, &texels).expect("write");
        ctx.submit_batch_textured(&mut picture, &sampling, pass, &[&image])
            .expect("draw");
        assert_eq!(
            ctx.read_texture(&mut picture).expect("read")[..4],
            [0, 0, 255, 255]
        );
        for texture in [image, other, picture] {
            ctx.destroy_texture(texture);
        }
        assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
    }

    /// The first texture of the `gpu` module's can submit what was recorded,
    /// and not only for itself.
    #[cfg(feature = "gpu")]
    #[test]
    fn an_upload_lost_making_a_gpu_texture_is_an_error() {
        use crate::gpu;
        let Some(mut ctx) = short() else { return };
        ctx.loses_pending_barriers = true;
        let mut texture = ctx
            .create_texture(&TextureDescriptor::sampled(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        ctx.record_write_texture(&mut texture, &[77; 16 * 16 * 4])
            .expect("write");
        let desc = gpu::TextureDescriptor::sampled(gpu::PixelFormat::R8G8B8A8Unorm, 4, 4);
        REFUSED.set(1);
        assert!(ctx.gpu_create_texture(&desc).is_err());
        assert_eq!(REFUSED.get(), 0);
        let made = ctx.gpu_create_texture(&desc).expect("the next");
        ctx.gpu_destroy_texture(made);
        ctx.destroy_texture(texture);
    }

    /// What the context took over goes with it, after the same wait.
    #[cfg(feature = "gpu")]
    #[test]
    fn a_teardown_whose_wait_fails_frees_nothing_in_use() {
        use crate::gpu;
        let Some(mut ctx) = short() else { return };
        let size = 1024;
        let texture = ctx
            .gpu_create_texture(&gpu::TextureDescriptor::sampled(
                gpu::PixelFormat::R8G8B8A8Unorm,
                size,
                size,
            ))
            .expect("texture");
        ANSWER.set(vk::Result::ERROR_UNKNOWN);
        let texels = vec![7; (size * size * 4) as usize];
        // The write looks for what is finished too, itself among it.
        SLOW.set(true);
        ctx.gpu_write_texture(&texture, 0, 0, &texels)
            .expect("write");
        SLOW.set(false);
        assert_eq!(ctx.gpu_adopted_count(), 1);
        // The look for what is finished asks once, and fails.
        failing(4, || ctx.gpu_drain());
        assert_eq!(ctx.gpu_adopted_count(), 0);
        ctx.gpu_destroy_texture(texture);
    }

    /// The wait a release makes may be the first to be told, and the last to
    /// be made.
    #[test]
    fn a_loss_found_retiring_a_fence_is_recorded() {
        let Some(mut ctx) = short() else { return };
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        let pass = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]);
        let fence = ctx
            .submit_batch_deferred(&mut texture, &Batch::new(), pass)
            .expect("draw");
        // It is not lost, and what the fence held is freed as if it were.
        // SAFETY: nothing else uses the queue.
        unsafe { ctx.raw_device().device_wait_idle() }.expect("idle");
        ANSWER.set(vk::Result::ERROR_DEVICE_LOST);
        failing(1, || ctx.retire_fence(fence));
        assert!(ctx.is_lost());
        ctx.destroy_texture(texture);
    }

    /// Buffers are given back for a block to hold only after the reads under
    /// way are waited for, and that wait may be the first to be told.
    #[test]
    fn a_loss_found_making_room_for_a_block_is_an_error() {
        let Some(mut ctx) = short() else { return };
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(16, 16),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        ctx.clear_texture(&mut texture, [0.0; 4]).expect("clear");
        let read = ctx.read_texture_deferred(&mut texture).expect("read");
        // It is not lost, and what the read held is freed as if it were.
        // SAFETY: nothing else uses the queue.
        unsafe { ctx.raw_device().device_wait_idle() }.expect("idle");
        ANSWER.set(vk::Result::ERROR_DEVICE_LOST);
        ctx.held.refuse = 1;
        // More than the texture and its read have made.
        let asked = emblema_hal::HeldBlocks { device: 0, host: 3 };
        let held = failing(1, || ctx.hold_memory_blocks(asked));
        assert!(matches!(held, Err(Error::DeviceLost)), "{held:?}");
        assert!(ctx.is_lost());
        drop(read);
        ctx.destroy_texture(texture);
    }

    /// A fence is asked without its context, by whichever thread waits for a
    /// page flip, and the context answers for what it was told.
    #[test]
    fn a_loss_a_fence_is_told_of_is_the_contexts() {
        let asks: [fn(&VulkanFence) -> Result<bool>; 2] = [
            |fence| fence.wait(Duration::ZERO),
            |fence| fence.is_signaled(),
        ];
        for ask in asks {
            let Some(mut ctx) = short() else { return };
            let mut texture = ctx
                .create_texture(&TextureDescriptor::offscreen(
                    Extent2D::new(16, 16),
                    PixelFormat::Rgba8Unorm,
                ))
                .expect("texture");
            let pass = PassDescriptor::clear([1.0, 0.0, 0.0, 1.0]);
            let fence = ctx
                .submit_batch_deferred(&mut texture, &Batch::new(), pass)
                .expect("draw");
            let told = |answer| {
                ANSWER.set(answer);
                FAILING.set(1);
                ask(&fence)
            };
            let short = told(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
            assert!(matches!(short, Err(Error::Backend { .. })), "{short:?}");
            assert!(!ctx.is_lost(), "only a loss is one");
            assert!(matches!(
                told(vk::Result::ERROR_DEVICE_LOST),
                Err(Error::DeviceLost)
            ));
            assert!(ctx.is_lost(), "with nothing else asked of the context");

            // Told again once its context has another device, which is not
            // the one it speaks of.
            ctx.recover().expect("recover");
            let again = told(vk::Result::ERROR_DEVICE_LOST);
            assert!(matches!(again, Err(Error::DeviceLost)));
            assert!(!ctx.is_lost(), "the new device is not the lost one");
            ctx.retire_fence(fence);
            ctx.destroy_texture(texture);
        }
    }

    #[test]
    fn a_wait_ends_with_the_device_or_its_loss() {
        let lost = vk::Result::ERROR_DEVICE_LOST;
        let short = vk::Result::ERROR_OUT_OF_HOST_MEMORY;
        let other = vk::Result::ERROR_UNKNOWN;
        // What each says in turn, the last over again; the end, and how many
        // times the second was asked.
        for (first, second, end, asked) in [
            (vec![Ok(())], vec![], Ok(()), 0),
            (vec![Err(lost)], vec![], Err(lost), 0),
            (vec![Err(short)], vec![Err(lost)], Err(lost), 1),
            (vec![Err(vk::Result::TIMEOUT)], vec![Ok(())], Ok(()), 1),
            (vec![Err(short), Ok(())], vec![Err(short)], Ok(()), 1),
            (
                vec![Err(short)],
                vec![Err(short), Err(short), Ok(())],
                Ok(()),
                3,
            ),
            (vec![Err(other)], vec![Err(other), Ok(())], Ok(()), 2),
        ] {
            let turn = |answers: &[VkResult<()>], at: &Cell<usize>| {
                let n = at.replace(at.get() + 1);
                *answers.get(n).or(answers.last()).expect("an answer")
            };
            let (a, b) = (Cell::new(0), Cell::new(0));
            assert_eq!(settled(|| turn(&first, &a), || turn(&second, &b)), end);
            assert_eq!(b.get(), asked);
        }
    }
}
