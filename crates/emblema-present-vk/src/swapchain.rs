//! Presenting through a `VkSwapchainKHR`.
//!
//! # Where the surface comes from
//!
//! A caller brings one. Creating windows is no more this project's business
//! than mode setting is: an application already has a window system connection
//! and a window, and asking it for the surface those imply is one call, where
//! owning that relationship would mean owning a windowing library.
//!
//! That boundary is also what makes this testable. `VK_EXT_headless_surface`
//! produces a surface with no window behind it, so the whole path — capability
//! query, format negotiation, present mode selection, acquire, present, and
//! recreation on resize — runs on a machine with no display, and every test
//! here does exactly that.
//!
//! # Synchronization
//!
//! Acquisition signals a semaphore, rendering waits on it and signals another,
//! and presentation waits on that. All three orderings are device-side: no
//! thread blocks to enforce any of them, which is the point — a CPU wait
//! between acquiring and drawing costs a frame of latency every frame.
//!
//! One CPU wait remains, and it is the one that should. Before reusing a
//! frame's semaphores and command resources, the frame that last used them has
//! to have finished. Waiting on that is what bounds how far ahead of the
//! display the renderer may run; without it the queue grows without limit and
//! latency with it. It normally does not block at all, because the frame being
//! waited on is two frames old.
//!
//! Two semaphores per frame is not enough, and this is the detail worth being
//! careful about. The render-finished semaphore must be per *image* rather than
//! per frame slot, because presentation waits on it and the engine decides when
//! it is done with an image — reusing one while a present still refers to it is
//! a wait on a payload that has already been consumed.

use ash::vk;
use emblema_hal::workarounds::{is_active, Workaround};
use emblema_hal::{Error, Extent2D, HalFence, PixelFormat, Result, FRAME_WAIT_TIMEOUT};
use emblema_hal_vulkan::{DeviceToken, VulkanContext, VulkanFence, VulkanHal, VulkanTexture};
use emblema_present::{completed_through, BufferAges, FrameSerial, PresentTarget};

/// How the presentation engine should pace frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentMode {
    /// Queue frames and display them on refresh, never tearing and never
    /// dropping. The only mode a conformant implementation must offer, and the
    /// right default: it is the one that does not burn power drawing frames
    /// nobody sees.
    #[default]
    Fifo,
    /// Replace an undisplayed queued frame with a newer one.
    ///
    /// Lower latency at the cost of drawing frames that are discarded. Falls
    /// back to `Fifo` where the surface does not offer it, since it is
    /// optional and asking for it should not fail outright.
    Mailbox,
}

impl PresentMode {
    fn to_vk(self) -> vk::PresentModeKHR {
        match self {
            Self::Fifo => vk::PresentModeKHR::FIFO,
            Self::Mailbox => vk::PresentModeKHR::MAILBOX,
        }
    }
}

/// One acquired-but-not-presented frame.
struct Acquired {
    index: u32,
    /// Which slot's semaphores and fence this frame is using.
    slot: usize,
    /// Whether the frame was drawn through [`SwapchainTarget::submit`].
    submitted: bool,
}

/// How many frames may be recorded before one must have finished.
///
/// Two: one being displayed, one being drawn. A third adds latency for
/// throughput the renderer does not need, since a frame is submitted as a whole
/// rather than trickled out.
const FRAMES_IN_FLIGHT: usize = 2;

/// Per-frame synchronization, reused round-robin.
struct FrameSlot {
    /// Signaled by acquisition, waited on by the render.
    acquired: vk::Semaphore,
    /// The render submitted with this slot and its serial, if it has not been
    /// retired.
    ///
    /// Held rather than waited on immediately: retiring releases the geometry
    /// buffers and framebuffer that submission used, and doing that here rather
    /// than in the target is what keeps the resources alive exactly as long as
    /// the GPU is reading them.
    in_flight: Option<(u64, VulkanFence)>,
    /// Layer targets the in-flight submission samples.
    ///
    /// Here rather than on the fence because a fence is handed to a page flip
    /// and so has to stay `Send`, while a texture tracks its own image layout
    /// in a cell. The lifetime rule is the same either way: released when the
    /// submission that reads them retires.
    /// Layer targets and baked gradients this frame owns, freed when its
    /// work is done. What each one was stops mattering once the submission
    /// is made; when it is safe to free is the same answer for all of them.
    retained: Vec<emblema_hal_vulkan::VulkanTexture>,
}

/// A swapchain, its images, and the frame in flight.
///
/// Released with `destroy`, not by dropping it. That matters most after a
/// [`VulkanContext::recover`]: what the target holds is all that keeps the
/// lost device alive for its swapchain to be destroyed on, so a target dropped
/// instead lets that device go with the swapchain still on it, and the
/// surface stays taken by a swapchain nobody can destroy.
pub struct SwapchainTarget {
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    loader: ash::khr::swapchain::Device,
    surface_loader: ash::khr::surface::Instance,
    images: Vec<VulkanTexture>,
    /// Signaled when an image's render is done, waited on by presentation.
    ///
    /// One per image rather than per frame slot: presentation waits on it and
    /// the engine decides when it is finished with the image, so a semaphore
    /// reused while a present still refers to it would be waited on twice for
    /// one signal.
    rendered: Vec<vk::Semaphore>,
    slots: Vec<FrameSlot>,
    /// Signaled once the queue is done with everything given to it before a
    /// wait that ran out of time; see [`Self::settle`].
    unsettled: Option<vk::Fence>,
    /// How long a rebuild waits for the frames in flight: always
    /// [`FRAME_WAIT_TIMEOUT`] but in a test.
    rebuild_limit: std::time::Duration,
    /// The size last asked for, until there is a swapchain made for it.
    wanted: Option<Extent2D>,
    /// How many of the next swapchains are refused after they are made, as a
    /// driver that fails to make one retires the old one all the same.
    #[cfg(test)]
    refuse: u32,
    /// Whether the surface is said to allow no more than the last swapchain.
    #[cfg(test)]
    last_is_the_limit: bool,
    /// Whether each swapchain asked for was to be clipped, and whether it was
    /// to follow a turned display.
    #[cfg(test)]
    asked: Vec<(bool, bool)>,
    /// The device the swapchain, its loader and its semaphores were made on.
    ///
    /// Compared with the context's on every use, since a context recovered
    /// after a loss has a new device and these are all the old one's; and
    /// used to release them through the device that made them. Held, it keeps
    /// that device from being destroyed before this target is.
    device: DeviceToken,
    slot: usize,
    acquired: Option<Acquired>,
    shown: Extent2D,
    format: PixelFormat,
    vk_format: vk::Format,
    color_space: vk::ColorSpaceKHR,
    mode: PresentMode,
    presented: u64,
    /// The serial of the latest submission; see [`FrameSerial`].
    last_serial: u64,
    cpu_waits: u64,
    /// Rebuilds the engine asked for; see [`SwapchainTarget::stale_rebuilds`].
    engine_rebuilds: u64,
    /// Set when the engine reported the swapchain no longer matches its
    /// surface, so the next acquisition rebuilds before trying.
    stale: bool,
    /// The transform the swapchain was made with, which on a rotated
    /// display differs from the surface's on purpose (see
    /// [`choose_transform`]).
    transform: vk::SurfaceTransformFlagsKHR,
    /// Whether a rotated surface is given frames drawn rotated; see
    /// [`Self::set_pre_rotation`].
    pre_rotate: bool,
    /// Whether what an image holds is kept from one frame to the next; see
    /// [`Self::set_keep_contents`].
    keep_contents: bool,
    /// Whether the pass's buffers are kept; see
    /// [`Self::set_keep_pass_buffers`].
    keep_pass_buffers: bool,
    /// What keeps them, at `image_extent`, while there are images to draw to.
    pass_buffers: Option<emblema_hal::PassBufferHold>,
    /// What each image holds, whether or not it is kept.
    ages: BufferAges,
    /// The size of the swapchain's images: `shown` with its sides exchanged
    /// where the frame is drawn a quarter turn round, and `shown` otherwise.
    image_extent: Extent2D,
}

/// What a [`SwapchainTarget`]'s swapchain is made with, for
/// [`SwapchainTarget::with_options`]. All of it off, unless asked for.
///
/// Each can be set on a target there is, too, but that makes its swapchain
/// again, which takes at least as long as making it did.
#[derive(Debug, Clone, Default)]
pub struct SwapchainOptions {
    pre_rotation: bool,
    keep_contents: bool,
}

impl SwapchainOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// As [`SwapchainTarget::set_pre_rotation`].
    #[must_use]
    pub fn pre_rotation(mut self, on: bool) -> Self {
        self.pre_rotation = on;
        self
    }

    /// As [`SwapchainTarget::set_keep_contents`].
    #[must_use]
    pub fn keep_contents(mut self, on: bool) -> Self {
        self.keep_contents = on;
        self
    }
}

impl SwapchainTarget {
    /// Build a swapchain for a surface the caller created.
    ///
    /// The surface is borrowed, not adopted: it outlives this and is the
    /// caller's to destroy, because it was theirs to create and they may build
    /// another swapchain on it after this one is gone.
    ///
    /// `extent` is the size to ask for. A windowed surface dictates its own and
    /// ignores this; a surface that defers — a headless one does — takes it,
    /// clamped to what it allows. There is no useful default: deferring
    /// surfaces clamp an unstated size up from zero to the minimum, which is
    /// how a swapchain ends up one pixel across and every test of it still
    /// passes.
    pub fn new(
        ctx: &mut VulkanContext,
        surface: vk::SurfaceKHR,
        extent: Extent2D,
        mode: PresentMode,
    ) -> Result<Self> {
        Self::with_options(ctx, surface, extent, mode, SwapchainOptions::new())
    }

    /// As [`Self::new`], with `options` in the one swapchain that is made. On
    /// a Raspberry Pi 5, [`Self::set_keep_contents`] took 28 ms on the new
    /// target of a 1280x1440 Wayland window, and making that target 24.
    pub fn with_options(
        ctx: &mut VulkanContext,
        surface: vk::SurfaceKHR,
        extent: Extent2D,
        mode: PresentMode,
        options: SwapchainOptions,
    ) -> Result<Self> {
        // Both asked before either loader is used: a function of an extension
        // the instance or the device was made without is `ash`'s stub, which
        // aborts the process instead of returning. A device that renders and
        // cannot present has no swapchain extension, and is a normal thing.
        if !ctx.has_instance_extension(crate::SURFACE) {
            return Err(Error::Unsupported(
                "a swapchain; the instance was made without VK_KHR_surface",
            ));
        }
        if !ctx.has_extension(crate::SWAPCHAIN) {
            return Err(Error::Unsupported(
                "a swapchain; this device was made without VK_KHR_swapchain",
            ));
        }
        let surface_loader = ash::khr::surface::Instance::new(ctx.raw_entry(), ctx.raw_instance());
        let loader = ash::khr::swapchain::Device::new(ctx.raw_instance(), ctx.raw_device());

        // A device that can render is not necessarily one that can present to
        // this surface: a headless card, or a second GPU with no connector.
        // Asking is the only way to know, and the answer is a capability rather
        // than something to infer from the device's identity.
        let supported = unsafe {
            surface_loader.get_physical_device_surface_support(
                ctx.raw_physical_device(),
                ctx.queue_family_index(),
                surface,
            )
        }
        .map_err(|e| backend_err("get_physical_device_surface_support", e))?;
        if !supported {
            return Err(Error::Unsupported(
                "this device's queue cannot present to this surface",
            ));
        }

        let mut slots = Vec::with_capacity(FRAMES_IN_FLIGHT);
        for _ in 0..FRAMES_IN_FLIGHT {
            let info = vk::SemaphoreCreateInfo::default();
            match unsafe { ctx.raw_device().create_semaphore(&info, None) } {
                Ok(acquired) => slots.push(FrameSlot {
                    acquired,
                    in_flight: None,
                    retained: Vec::new(),
                }),
                Err(e) => {
                    for slot in slots {
                        unsafe { ctx.raw_device().destroy_semaphore(slot.acquired, None) };
                    }
                    return Err(backend_err("create_semaphore", e));
                }
            }
        }

        let mut target = Self {
            surface,
            swapchain: vk::SwapchainKHR::null(),
            loader,
            surface_loader,
            images: Vec::new(),
            rendered: Vec::new(),
            slots,
            unsettled: None,
            rebuild_limit: FRAME_WAIT_TIMEOUT,
            wanted: None,
            #[cfg(test)]
            refuse: 0,
            #[cfg(test)]
            last_is_the_limit: false,
            #[cfg(test)]
            asked: Vec::new(),
            device: ctx.device_token(),
            slot: 0,
            acquired: None,
            shown: Extent2D::new(0, 0),
            format: PixelFormat::Bgra8Unorm,
            vk_format: vk::Format::B8G8R8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            mode,
            presented: 0,
            last_serial: 0,
            cpu_waits: 0,
            engine_rebuilds: 0,
            stale: false,
            transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
            pre_rotate: options.pre_rotation,
            keep_contents: options.keep_contents,
            keep_pass_buffers: false,
            pass_buffers: None,
            ages: BufferAges::default(),
            image_extent: Extent2D::new(0, 0),
        };
        if let Err(e) = target.rebuild(ctx, Some(extent)) {
            // All of it, not only the slots: a rebuild can fail after making
            // the swapchain, and one left behind keeps the surface, so the
            // next target made on it -- which is how a caller comes back from
            // a lost device -- would be refused.
            target.destroy(ctx);
            return Err(e);
        }
        Ok(target)
    }

    /// Frames handed to the presentation engine so far.
    pub fn presented_frames(&self) -> u64 {
        self.presented
    }

    /// The serial of the latest frame submitted, or [`FrameSerial::NONE`] if
    /// there has been none.
    ///
    /// Read right after [`Self::submit_recording`] or [`Self::submit`], it
    /// names that frame. To free something a frame reads, such as an image
    /// nothing refers to any more, tag it with this once the last frame that
    /// reads it is submitted, and free it when [`Self::completed_serial`]
    /// reaches the tag.
    ///
    /// Serials go on rising through [`PresentTarget::reconfigure`] and the
    /// rebuilds the target makes itself. A new target starts again, so before
    /// replacing one, destroy it: that waits for its frames, shown or not, and
    /// everything tagged against it is then free to go. The wait has no limit
    /// on a GPU that hangs; [`Self::wait_for_serial`] has one.
    pub fn last_serial(&self) -> FrameSerial {
        FrameSerial::new(self.last_serial)
    }

    /// The newest serial whose frame, and every one before it, the GPU has
    /// finished drawing, without waiting.
    ///
    /// Finished means the GPU no longer reads what the caller gave the frame,
    /// or its layers. Whether the frame has been shown does not enter into it:
    /// one that was never presented, or was lost to a swapchain out of date,
    /// finishes like any other. It covers the frames submitted on this target
    /// and no other work on the context.
    ///
    /// The cost is at most one fence query for each frame in flight, of which
    /// there are never more than two.
    ///
    /// # Errors
    ///
    /// [`Error::DeviceLost`] while the context is lost, or once it has
    /// recovered and this target is still the lost device's, and if a query
    /// finds the device lost, which is recorded on `ctx`: the one call
    /// that may wait, for the lost device to go idle. The lost device's work
    /// is gone with it, so destroying the target is then what frees
    /// everything tagged against it. Otherwise whatever a query reports.
    pub fn completed_serial(&self, ctx: &VulkanContext) -> Result<FrameSerial> {
        self.answerable(ctx)?;
        completed_through(self.last_serial, self.in_flight(), |fence| {
            noticed(ctx, fence.is_signaled())
        })
        .map(FrameSerial::new)
    }

    /// Wait until [`Self::completed_serial`] has reached `serial`.
    ///
    /// For bounding what a caller holds for frames still in flight, or before
    /// writing to something the last frames read.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a serial above [`Self::last_serial`], which
    /// this target has not issued. [`Error::Timeout`] if a frame is still
    /// drawing after the standard frame-loop wait, which bounds the wait for
    /// each frame rather than the whole call. [`Error::DeviceLost`] as
    /// [`Self::completed_serial`] reports it, and otherwise whatever waiting
    /// on a fence reports.
    pub fn wait_for_serial(&self, ctx: &VulkanContext, serial: FrameSerial) -> Result<()> {
        self.answerable(ctx)?;
        if serial.get() > self.last_serial {
            return Err(Error::Unsupported(
                "a frame serial this target has not issued",
            ));
        }
        for (submitted, fence) in self.in_flight() {
            if submitted <= serial.get() && !noticed(ctx, fence.wait(FRAME_WAIT_TIMEOUT))? {
                return Err(Error::Timeout {
                    what: "a submitted frame to finish drawing",
                });
            }
        }
        Ok(())
    }

    /// The frames not retired yet, in no particular order.
    fn in_flight(&self) -> impl Iterator<Item = (u64, &VulkanFence)> {
        self.slots
            .iter()
            .filter_map(|slot| slot.in_flight.as_ref())
            .map(|(serial, fence)| (*serial, fence))
    }

    /// Whether this target's fences say anything about `ctx`'s device: not
    /// once it is lost, nor after a recovery gave the context another.
    fn answerable(&self, ctx: &VulkanContext) -> Result<()> {
        if ctx.is_lost() || !ctx.has_device(&self.device) {
            return Err(Error::DeviceLost);
        }
        Ok(())
    }

    /// How many times a frame blocked waiting for an older frame to finish.
    ///
    /// This is the wait that bounds how far ahead of the display the renderer
    /// may run, so a nonzero count is the mechanism working rather than a
    /// defect. It is reported because the number climbing to one per frame
    /// means the GPU has become the limit, which is worth being able to see
    /// without a profiler.
    ///
    /// Nothing waits between acquiring an image and drawing into it, or between
    /// drawing and presenting: both of those are semaphores.
    ///
    /// A frame [`PresentTarget::retire_finished_frames`] retired first is
    /// not waited for, and not counted.
    pub fn throttle_waits(&self) -> u64 {
        self.cpu_waits
    }

    /// How many times the swapchain was rebuilt because the presentation
    /// engine said it no longer matched its surface: suboptimal, and not only
    /// for the deliberate transform a rotated display has, or out of date.
    ///
    /// The ones a caller asks for with [`SwapchainTarget::reconfigure`] are not
    /// counted; a resize is expected to rebuild once. This is the other kind,
    /// and the one worth seeing: each drains the device, and a count that keeps
    /// pace with the frames is a swapchain rebuilt before every one. Android in
    /// landscape did that (#423), and a `CAMetalLayer` with no bounds did on
    /// KosmicKrisp (#387).
    pub fn stale_rebuilds(&self) -> u64 {
        self.engine_rebuilds
    }

    /// How many images the engine gave us.
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    pub fn present_mode(&self) -> PresentMode {
        self.mode
    }

    /// Whether a frame for a rotated surface is drawn rotated, and so shown
    /// by the engine as it is: off by default.
    ///
    /// An Android surface says which way its display is turned
    /// (`currentTransform`). Off, the swapchain asks for upright images and
    /// the compositor turns each frame, which is right with no help from the
    /// caller and costs the compositor a pass: on a Fire Max 11 (Mali-G57)
    /// turned to landscape a light frame was presented every 21 to 24 ms,
    /// where the same frame drawn already turned was every 16.7 (#524).
    ///
    /// On, the swapchain's images are made the way the display's panel lies
    /// and take the surface's transform, and the caller draws the frame
    /// turned to match, which a [`emblema_core::Canvas`] does given one
    /// transform ahead of everything else:
    ///
    /// ```ignore
    /// target.acquire(ctx)?;
    /// let mut canvas = Canvas::new(target.extent());
    /// canvas.concat(target.pre_rotation());
    /// let size = target.surface_extent(); // lay the frame out in this
    /// ```
    ///
    /// [`PresentTarget::extent`] is then the image's size, the surface's
    /// with its sides exchanged for a quarter turn, and
    /// [`Self::surface_extent`] the surface's. Both and the transform can
    /// change whenever the swapchain is rebuilt, which an acquisition does
    /// when the display has turned, so they are read after acquiring. What
    /// [`Self::acquired_image`] reads back is the turned frame. A surface
    /// that is not turned, and every surface off Android, is unaffected:
    /// the transform is the identity and the two sizes are one.
    ///
    /// [`PresentTarget::reconfigure`] goes on taking the surface's size as
    /// it is seen, so a caller that follows its window compares the window
    /// with [`Self::surface_extent`], not with `extent()`.
    ///
    /// The swapchain is rebuilt here whenever the setting changes, turned
    /// display or not, so it is set once, after making the target and
    /// before the first frame, or better asked for as the target is made
    /// ([`Self::with_options`]). Refused while a frame is acquired: a rebuild
    /// would drop that frame. If the rebuild fails the setting is as it was,
    /// and the next acquisition makes the swapchain again.
    pub fn set_pre_rotation(&mut self, ctx: &mut VulkanContext, on: bool) -> Result<()> {
        if self.pre_rotate == on {
            return Ok(());
        }
        self.usable(ctx)?;
        if self.acquired.is_some() {
            return Err(Error::Unsupported(
                "pre-rotation is set between frames; present the acquired one first",
            ));
        }
        self.pre_rotate = on;
        let size = self.wanted.unwrap_or(self.shown);
        let rebuilt = self.rebuild(ctx, Some(size));
        if rebuilt.is_err() {
            self.pre_rotate = !on;
            // What there is may have been made for the other setting.
            self.stale = true;
        }
        rebuilt
    }

    /// Whether the buffers a whole frame is drawn through are kept while only
    /// parts of frames are drawn: off by default.
    ///
    /// The context frees a multisample or stencil buffer that no frame has
    /// used for a second or so. A caller that repaints only what changed
    /// ([`PresentTarget::buffer_age`]) draws those parts through smaller ones,
    /// and its next whole frame would make the large ones again: on a
    /// Raspberry Pi 5 at 1280x1440 that frame took about 20 ms to submit where
    /// it takes about 1.3.
    ///
    /// On, those of this target's size stay, for every sample count its whole
    /// frames were drawn at, and nothing is made ahead of the first. A resize
    /// lets go of the old size and keeps the new. [`VulkanContext::release_pass_buffers`]
    /// frees them all the same, and the next whole frame makes its own.
    pub fn set_keep_pass_buffers(&mut self, ctx: &mut VulkanContext, on: bool) {
        self.keep_pass_buffers = on;
        // One due a rebuild holds them once it is made.
        self.pass_buffers =
            (on && !self.stale).then(|| ctx.hold_pass_buffers(self.image_extent, self.format));
    }

    /// Whether an image given again still holds the frame it was presented
    /// with, for a caller that repaints only what changed: off by default.
    ///
    /// Off, the window system may leave out the pixels of a presented image
    /// that something covers, and what they hold afterwards is not defined;
    /// so [`PresentTarget::buffer_age`] is zero for every frame. On, the
    /// swapchain is made without that leave (`clipped`), every image keeps
    /// all its pixels, and the age is that of the frame the image holds.
    /// It is a setting because a window system may do more work for a
    /// covered window that way.
    ///
    /// The swapchain is rebuilt here when the setting changes, so it is set
    /// once, before the first frame, or better asked for as the target is
    /// made ([`Self::with_options`]). Refused while a frame is acquired, and
    /// as it was if the rebuild fails, both as for [`Self::set_pre_rotation`].
    pub fn set_keep_contents(&mut self, ctx: &mut VulkanContext, on: bool) -> Result<()> {
        if self.keep_contents == on {
            return Ok(());
        }
        self.usable(ctx)?;
        if self.acquired.is_some() {
            return Err(Error::Unsupported(
                "keeping contents is set between frames; present the acquired one first",
            ));
        }
        self.keep_contents = on;
        let size = self.wanted.unwrap_or(self.shown);
        let rebuilt = self.rebuild(ctx, Some(size));
        if rebuilt.is_err() {
            self.keep_contents = !on;
            // What there is may have been made for the other setting.
            self.stale = true;
        }
        rebuilt
    }

    /// The surface's size as the user sees it, which is what a frame is laid
    /// out in. [`PresentTarget::extent`] unless [`Self::set_pre_rotation`]
    /// is on and the display is turned a quarter round.
    pub fn surface_extent(&self) -> Extent2D {
        self.shown
    }

    /// The transform that takes a point of the surface as the user sees it
    /// ([`Self::surface_extent`]) to the image a frame is drawn into: the
    /// identity unless [`Self::set_pre_rotation`] is on and the display is
    /// turned. Exact quarter turns, so pixels land on pixels.
    pub fn pre_rotation(&self) -> emblema_core::Transform2D {
        pre_rotation(self.transform, self.image_extent)
    }

    /// The image acquired for this frame, for reading back what was drawn.
    ///
    /// A presented frame is not observable without a display, so this is how a
    /// test — or a screenshot — sees one. It reads the image the caller drew
    /// into rather than anything the engine has shown.
    pub fn acquired_image(&mut self) -> Result<&mut VulkanTexture> {
        let index = self
            .acquired
            .as_ref()
            .ok_or(Error::Unsupported("no frame is acquired"))?
            .index as usize;
        Ok(&mut self.images[index])
    }

    /// Rebuild the swapchain, keeping the old one alive during the transition.
    ///
    /// A failure to learn what the surface wants changes nothing. From the
    /// wait for the frames in flight on, a frame that is acquired is given up,
    /// and a failure has the next acquisition make the swapchain, at the size
    /// asked for here.
    ///
    /// `requested` is the extent to ask for, or `None` to take whatever the
    /// surface reports. A surface that dictates its size — every windowed one
    /// does — ignores the request, which is why the extent is read back
    /// afterwards rather than assumed.
    fn rebuild(&mut self, ctx: &mut VulkanContext, requested: Option<Extent2D>) -> Result<()> {
        let capabilities = self
            .capabilities(ctx)
            .map_err(|e| driver_err(ctx, "get_physical_device_surface_capabilities", e))?;

        let formats = unsafe {
            self.surface_loader
                .get_physical_device_surface_formats(ctx.raw_physical_device(), self.surface)
        }
        .map_err(|e| driver_err(ctx, "get_physical_device_surface_formats", e))?;
        let (vk_format, color_space, format) = choose_format(&formats)?;

        let modes = unsafe {
            self.surface_loader
                .get_physical_device_surface_present_modes(ctx.raw_physical_device(), self.surface)
        }
        .map_err(|e| driver_err(ctx, "get_physical_device_surface_present_modes", e))?;
        // FIFO is required of every implementation, so falling back to it
        // always succeeds; asking for mailbox where it is absent degrades
        // rather than failing, since it is a latency preference and not a
        // correctness requirement.
        let wanted = self.mode.to_vk();
        let present_mode = if modes.contains(&wanted) {
            wanted
        } else {
            vk::PresentModeKHR::FIFO
        };

        let (extent, image_extent, transform) = geometry(
            &capabilities,
            requested.or(self.wanted).unwrap_or(self.shown),
            self.pre_rotate,
        );
        if extent.width == 0 || extent.height == 0 {
            // A minimized window reports a zero extent, and a swapchain of that
            // size is invalid. Reporting rather than creating one lets a frame
            // loop skip the frame, which is what it would have to do anyway.
            return Err(Error::Unsupported(
                "the surface has no area; nothing can be presented into it",
            ));
        }

        // One more than the minimum, so the engine always has an image to
        // display while the application draws into another. Clamped to the
        // maximum, which is zero when there is none.
        let mut count = capabilities.min_image_count + 1;
        if capabilities.max_image_count > 0 {
            count = count.min(capabilities.max_image_count);
        }

        // Before the new swapchain is made, not only before the old one is
        // destroyed: naming a swapchain as the old one lets the engine free
        // every image of it that is not acquired, there and then. Android 11
        // does, and a frame presented a moment earlier may still be drawing
        // into one, which loses the device on a Mali. A full stall is
        // unavoidable here: the alternative is freeing an image the GPU is
        // drawing into. With a limit: a GPU that hangs is the caller's to
        // hear of. A first swapchain has nothing to wait for.
        self.wanted = requested.or(self.wanted);
        if self.swapchain != vk::SwapchainKHR::null() {
            if let Err(e) = self.settle(ctx, self.rebuild_limit) {
                self.stale = true;
                // Drawn, it goes as one not drawn does, so that a caller
                // acquires again after a timeout whichever it was. Not drawn
                // and still here, its semaphore was not waited on.
                if self.acquired.as_ref().is_some_and(|frame| frame.submitted) {
                    self.acquired = None;
                }
                return Err(e);
            }
            self.drain_in_flight(ctx);
        }
        // The wait may be what finds the device lost, and nothing can be made
        // on it then.
        self.answerable(ctx)?;
        // Until all of it is made: a failure from here on leaves images,
        // semaphores and sizes that do not go together, and the next
        // acquisition has to make them again rather than draw with them.
        self.stale = true;
        // And no frame is drawn at the old size again.
        self.pass_buffers = None;

        let mut info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(count)
            .image_format(vk_format)
            .image_color_space(color_space)
            .image_extent(vk::Extent2D {
                width: image_extent.width,
                height: image_extent.height,
            })
            .image_array_layers(1)
            // Transfer destination as well as attachment, because reading a
            // presented frame back is how a test knows what was shown, and a
            // caller may write into one.
            .image_usage(
                vk::ImageUsageFlags::COLOR_ATTACHMENT
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST,
            )
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(transform)
            .composite_alpha(choose_composite_alpha(&capabilities))
            .present_mode(present_mode)
            // Pixels the window system obscures may be undefined, which is what
            // lets the engine skip rendering them. Nothing here reads a
            // presented image except through an explicit readback in a test,
            // and that reads the image it just drew rather than a displayed one.
            // A caller drawing over an older frame does read it, and says so.
            .clipped(!self.keep_contents)
            .old_swapchain(self.swapchain);

        #[cfg(test)]
        self.asked.push((info.clipped == vk::TRUE, self.pre_rotate));
        let created = unsafe { self.loader.create_swapchain(&info, None) };
        #[cfg(test)]
        let created = self.refused(created);

        // The old swapchain is retired by asking for the new one, whether or
        // not there is one, and still has to be destroyed. Kept after a
        // failure it could not be drawn with, nor be named as the old one
        // again. Nothing is using its images: the wait above saw to it, and
        // no frame has been submitted since.
        self.release_images(ctx);
        let old = std::mem::replace(&mut self.swapchain, vk::SwapchainKHR::null());
        if old != vk::SwapchainKHR::null() {
            unsafe { self.loader.destroy_swapchain(old, None) };
        }
        // For want of memory, it is asked for once more: the old one's images
        // have made room, and what the context keeps for later draws can.
        let created = match created {
            Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY) => {
                ctx.release_pass_buffers();
                ctx.release_empty_blocks();
                info.old_swapchain = vk::SwapchainKHR::null();
                // SAFETY: as above, with no old one to name.
                let again = unsafe { self.loader.create_swapchain(&info, None) };
                #[cfg(test)]
                let again = self.refused(again);
                again
            }
            answer => answer,
        };
        let swapchain = created.map_err(|e| driver_err(ctx, "create_swapchain", e))?;
        self.swapchain = swapchain;

        let images = unsafe { self.loader.get_swapchain_images(swapchain) }
            .map_err(|e| driver_err(ctx, "get_swapchain_images", e))?;
        self.images = images
            .into_iter()
            // Undefined is right: an image the engine has just handed over
            // holds nothing anybody may read, and every pass either clears it
            // or transitions from whatever it left behind.
            // Wrapped as the context's device's, so that after a recovery
            // they are refused like anything else that device made.
            .map(|image| ctx.wrap_image(image, image_extent, format, vk::ImageLayout::UNDEFINED))
            .collect();

        self.rendered.clear();
        for _ in 0..self.images.len() {
            let info = vk::SemaphoreCreateInfo::default();
            let semaphore = unsafe { ctx.raw_device().create_semaphore(&info, None) }
                .map_err(|e| driver_err(ctx, "create_semaphore", e))?;
            self.rendered.push(semaphore);
        }

        self.shown = extent;
        self.image_extent = image_extent;
        self.format = format;
        self.vk_format = vk_format;
        self.color_space = color_space;
        self.transform = transform;
        self.wanted = None;
        self.stale = false;
        if self.keep_pass_buffers {
            self.pass_buffers = Some(ctx.hold_pass_buffers(image_extent, format));
        }
        Ok(())
    }

    /// What the surface allows now, as far as its driver is to be believed.
    fn capabilities(
        &self,
        ctx: &VulkanContext,
    ) -> std::result::Result<vk::SurfaceCapabilitiesKHR, vk::Result> {
        // SAFETY: the surface and physical device are the ones this
        // swapchain was made for.
        let capabilities = unsafe {
            self.surface_loader
                .get_physical_device_surface_capabilities(ctx.raw_physical_device(), self.surface)
        }?;
        #[cfg(test)]
        let capabilities = self.said(capabilities);
        Ok(believed(ctx, &capabilities))
    }

    /// Whether a suboptimal acquisition or presentation calls for a rebuild.
    ///
    /// Android reports every frame suboptimal while the swapchain's transform
    /// differs from the display's, and on a rotated display it differs on
    /// purpose. Rebuilding on that rebuilt the swapchain, draining the device,
    /// before every frame: 120 rebuilds in 120 frames in landscape on the API
    /// 34 emulator, at 3.3 s where portrait took 2.0 (#423). So the surface is
    /// asked, and the report is let go only when that deliberate difference is
    /// all there is to it. Anything else rebuilds as it always did, including
    /// a surface that cannot be asked.
    fn suboptimal_needs_rebuild(&self, ctx: &VulkanContext) -> bool {
        match self.capabilities(ctx) {
            Ok(capabilities) => !only_the_chosen_transform_differs(
                &capabilities,
                self.shown,
                self.transform,
                self.pre_rotate,
            ),
            Err(_) => true,
        }
    }

    /// Refuse a context whose device is lost, or is not the one this target
    /// was made on: after a recovery, the swapchain belongs to a device the
    /// context no longer has, and the target is destroyed and made again.
    fn usable(&mut self, ctx: &VulkanContext) -> Result<()> {
        let answer = self.answerable(ctx);
        if answer.is_err() {
            self.acquired = None;
        }
        answer
    }

    /// The image and slot of the acquired frame, if it can still be drawn.
    fn drawable(&mut self, ctx: &VulkanContext) -> Result<(usize, usize)> {
        self.usable(ctx)?;
        let Some(acquired) = self.acquired.as_ref() else {
            return Err(Error::Unsupported("submit without a matching acquire"));
        };
        // The first drawing took the semaphore acquisition signaled, so a
        // second would wait for a signal that is never coming.
        if acquired.submitted {
            return Err(Error::Unsupported(
                "this frame is already drawn; present it before drawing another",
            ));
        }
        Ok((acquired.index as usize, acquired.slot))
    }

    fn release_images(&mut self, ctx: &mut VulkanContext) {
        for texture in self.images.drain(..) {
            // Releases the wrapper and nothing else: the engine owns these.
            ctx.destroy_texture(texture);
        }
        self.ages.reset();
        // SAFETY: every submission that signaled one of these was waited on
        // by `drain_in_flight` before this runs.
        if let Some((device, _)) = ctx.device_by_token(&self.device) {
            for semaphore in self.rendered.drain(..) {
                unsafe { device.destroy_semaphore(semaphore, None) };
            }
        }
        self.acquired = None;
    }

    /// Wait up to `limit` for the queue to finish everything given to it, and
    /// take the signal of an acquisition nothing was drawn for.
    ///
    /// Ahead of [`Self::drain_in_flight`] in a rebuild, whose own waits have
    /// no limit and have nothing left to wait for after this.
    ///
    /// An acquired frame that was not drawn is given up here: its semaphore
    /// is signaled with nothing to wait on it, and the slot's next acquisition
    /// may not be given it like that. So this waits on it.
    ///
    /// # Errors
    ///
    /// [`Error::Timeout`] past the limit, with the frames in flight still
    /// held. The next call goes on with the same wait.
    fn settle(&mut self, ctx: &VulkanContext, limit: std::time::Duration) -> Result<()> {
        let started = std::time::Instant::now();
        let device = ctx.raw_device();
        // Twice where the last call ran out of time: for what it waited for,
        // and then for anything submitted since.
        loop {
            let again = self.unsettled.is_some();
            let fence = match self.unsettled {
                Some(fence) => fence,
                None => {
                    let fence =
                        unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }
                            .map_err(|e| driver_err(ctx, "create_fence", e))?;
                    let undrawn = self.acquired.as_ref().filter(|frame| !frame.submitted);
                    let wait: Vec<_> = undrawn
                        .map(|frame| self.slots[frame.slot].acquired)
                        .into_iter()
                        .collect();
                    let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
                    let batch = vk::SubmitInfo::default()
                        .wait_semaphores(&wait)
                        .wait_dst_stage_mask(&stages[..wait.len()]);
                    // SAFETY: no other thread submits to this queue, and the
                    // semaphore is waited on by nothing else: the frame was
                    // not drawn.
                    let submitted =
                        unsafe { device.queue_submit(ctx.raw_queue(), &[batch], fence) };
                    if let Err(e) = submitted {
                        // SAFETY: the submission that would use it failed.
                        unsafe { device.destroy_fence(fence, None) };
                        return Err(driver_err(ctx, "queue_submit", e));
                    }
                    self.unsettled = Some(fence);
                    if !wait.is_empty() {
                        // Its image stays the old swapchain's until there is
                        // another.
                        self.acquired = None;
                        self.stale = true;
                    }
                    fence
                }
            };
            let left = limit.saturating_sub(started.elapsed());
            let nanos = u64::try_from(left.as_nanos()).unwrap_or(u64::MAX);
            match unsafe { device.wait_for_fences(&[fence], true, nanos) } {
                Ok(()) => {
                    self.unsettled = None;
                    // SAFETY: signaled, so nothing is using it.
                    unsafe { device.destroy_fence(fence, None) };
                }
                Err(vk::Result::TIMEOUT) => {
                    return Err(Error::Timeout {
                        what: "the frames in flight to finish, to rebuild the swapchain",
                    })
                }
                Err(e) => return Err(driver_err(ctx, "wait_for_fences", e)),
            }
            if !again {
                return Ok(());
            }
        }
    }

    /// What a driver says that gives the last swapchain's size as the limit.
    #[cfg(test)]
    fn said(&self, mut capabilities: vk::SurfaceCapabilitiesKHR) -> vk::SurfaceCapabilitiesKHR {
        if self.last_is_the_limit && self.swapchain != vk::SwapchainKHR::null() {
            capabilities.max_image_extent = vk::Extent2D {
                width: self.image_extent.width,
                height: self.image_extent.height,
            };
        }
        capabilities
    }

    /// The new swapchain, or what a driver that could not make it leaves: an
    /// error, and the old one retired.
    #[cfg(test)]
    fn refused(
        &mut self,
        created: std::result::Result<vk::SwapchainKHR, vk::Result>,
    ) -> std::result::Result<vk::SwapchainKHR, vk::Result> {
        if self.refuse == 0 {
            return created;
        }
        self.refuse -= 1;
        // SAFETY: made a moment ago, and nothing has used it.
        unsafe { self.loader.destroy_swapchain(created?, None) };
        Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
    }

    /// Wait for everything still referring to this target's objects.
    ///
    /// Called before anything a submission or a presentation might still be
    /// using is destroyed. A real stall, and it happens only where the
    /// alternative is freeing an image the GPU is drawing into or a semaphore a
    /// present is waiting on: rebuilding and shutting down.
    ///
    /// Waiting on the render fences alone is not enough, and the validation
    /// layer is what says so. A fence covers the submission that signaled it;
    /// presentation is a separate queue operation that consumes the
    /// render-finished semaphore, and nothing tells us when it has. Idling the
    /// queue is what covers both.
    ///
    /// Without a limit, which a rebuild sets beforehand with
    /// [`Self::settle`]. Shutting down has no way to come back later, and
    /// waits for as long as it takes.
    fn drain_in_flight(&mut self, ctx: &mut VulkanContext) {
        for index in 0..self.slots.len() {
            if let Some((_, fence)) = self.slots[index].in_flight.take() {
                let waited = fence.wait(FRAME_WAIT_TIMEOUT);
                // A loss seen here is the context's only while it still has
                // this target's device; after a recovery it has another.
                if ctx.has_device(&self.device) {
                    let _ = noticed(ctx, waited);
                }
                ctx.retire_fence(fence);
            }
            // After the fence, since the submission was sampling them.
            for layer in std::mem::take(&mut self.slots[index].retained) {
                ctx.destroy_texture(layer);
            }
        }
        // SAFETY: no other thread submits to this queue. The device that made
        // this target's objects, which after a recovery is not the context's.
        if let Some((device, _)) = ctx.device_by_token(&self.device) {
            let idle = unsafe { emblema_hal_vulkan::fence::idle(device) };
            // The one way it fails is a loss.
            if idle.is_err() && ctx.has_device(&self.device) {
                ctx.mark_lost();
            }
        }
    }

    fn release_slots(&mut self, ctx: &mut VulkanContext) {
        self.drain_in_flight(ctx);
        let Some((device, _)) = ctx.device_by_token(&self.device) else {
            return;
        };
        for slot in self.slots.drain(..) {
            // SAFETY: nothing is waiting on these; every submission that used
            // one has completed.
            unsafe { device.destroy_semaphore(slot.acquired, None) };
        }
        if let Some(fence) = self.unsettled.take() {
            // SAFETY: the queue is idle, so the submission it was given to is
            // over.
            unsafe { device.destroy_fence(fence, None) };
        }
    }

    /// Draw a batch into the acquired image, ordered by this frame's semaphores.
    ///
    /// **The way to draw a frame for this target.** Presentation needs the
    /// render to wait on acquisition and to signal something presentation can
    /// wait on in turn, and neither is expressible through the
    /// backend-agnostic submission: that one waits for completion before it
    /// returns, which would put a stall exactly where these semaphores exist to
    /// remove one, and would leave acquisition's semaphore signaled and never
    /// waited on.
    ///
    /// The scanout target asks the same of its callers for the same reason.
    /// Presenting a frame drawn any other way is refused rather than
    /// half-synchronized.
    pub fn submit(
        &mut self,
        ctx: &mut VulkanContext,
        batch: &emblema_hal::Batch,
        pass: emblema_hal::PassDescriptor,
    ) -> Result<()> {
        self.submit_textured(ctx, batch, pass, &[])
    }

    /// Render a recording and submit its root pass for display.
    ///
    /// This is the call a frame loop wants, and until it existed a frame with
    /// layers could not be presented at all: the swapchain took a batch, and a
    /// recording with layers is several. The layers are recorded first, each
    /// into a target of its own, and go to the GPU with the root in one
    /// submission, so nothing here waits for them. Only the root is gated on
    /// the acquire and present semaphores, which are about the pass that
    /// touches the presentable image, and that is exactly the root.
    ///
    /// The layer targets stay with this slot until its fence retires, since the
    /// submission is still sampling them. `images` are the caller's, and are
    /// being read until [`Self::completed_serial`] reaches the serial this
    /// frame was given, which [`Self::last_serial`] reads right after. A call
    /// that fails gives none, and `images` are then free as before it.
    ///
    /// A recording that draws nothing shows its background: the image is
    /// cleared to the root's color, and presented like any other. Clear the
    /// canvas of every frame, unless [`PresentTarget::buffer_age`] says what
    /// the image holds: that of a frame with no background starts as whatever
    /// the engine handed over, an older frame or nothing defined.
    pub fn submit_recording(
        &mut self,
        ctx: &mut VulkanContext,
        recording: &emblema_core::Recording,
        images: &[&emblema_hal_vulkan::VulkanTexture],
    ) -> Result<()> {
        // Before the layers are drawn, rather than after drawing them for a
        // frame that cannot be presented.
        let (_, slot) = self.drawable(ctx)?;
        // The swapchain image is the root this frame lands in, so its format is
        // what a layer has to be able to hold.
        let transient = emblema_core::execute_layers::<emblema_hal_vulkan::VulkanHal>(
            ctx,
            recording,
            images,
            self.format.intermediate(),
        )?;
        let root = recording.root();
        let outcome = emblema_core::resolve_sources::<emblema_hal_vulkan::VulkanHal>(
            root, images, &transient,
        )
        .and_then(|table| self.submit_textured(ctx, &root.batch, root.descriptor, &table));

        // Kept whichever way the submission went. On success the fence is
        // reading them; on failure there is no fence, and dropping them here
        // rather than leaking is what the slot's own release does anyway.
        if outcome.is_ok() {
            self.slots[slot].retained.extend(transient.into_textures());
        } else {
            transient.destroy(ctx);
        }
        outcome
    }

    /// The same, for a batch whose materials sample textures.
    ///
    /// What a frame with layers needs: the pass that lands in the presentable
    /// image is the one that composites them, so it samples the targets they
    /// were rendered into. Those must outlive this submission, and the caller
    /// keeps them until [`Self::completed_serial`] reaches this frame's
    /// [`Self::last_serial`].
    ///
    /// A frame is drawn once: a second call before [`PresentTarget::present`]
    /// is refused.
    pub fn submit_textured(
        &mut self,
        ctx: &mut VulkanContext,
        batch: &emblema_hal::Batch,
        pass: emblema_hal::PassDescriptor,
        textures: &[&emblema_hal_vulkan::VulkanTexture],
    ) -> Result<()> {
        let (index, slot) = self.drawable(ctx)?;
        // Whichever way it goes: the frame is the caller's to draw whole
        // once a drawing has failed.
        self.ages.forget(index);

        let wait = [self.slots[slot].acquired];
        let signal = [self.rendered[index]];
        let fence = ctx.submit_batch_deferred_synchronized(
            &mut self.images[index],
            batch,
            pass,
            textures,
            emblema_hal_vulkan::FrameSync {
                wait: &wait,
                signal: &signal,
                // The render pass leaves the image ready to present, so
                // nothing has to transition it afterwards -- and nothing
                // could, without a second submission that no semaphore orders
                // after this one.
                presents: true,
            },
        )?;
        self.last_serial += 1;
        self.slots[slot].in_flight = Some((self.last_serial, fence));
        if let Some(acquired) = self.acquired.as_mut() {
            acquired.submitted = true;
        }
        Ok(())
    }
}

impl PresentTarget<VulkanHal> for SwapchainTarget {
    /// The size of the image a frame is drawn into. With
    /// [`SwapchainTarget::set_pre_rotation`] on a display turned a quarter
    /// round, that is the surface's size with its sides exchanged;
    /// [`SwapchainTarget::surface_extent`] is the surface's own.
    fn extent(&self) -> Extent2D {
        self.image_extent
    }

    fn format(&self) -> PixelFormat {
        self.format
    }

    fn acquire(&mut self, ctx: &mut VulkanContext) -> Result<&mut VulkanTexture> {
        match self.acquire_within(ctx, Some(FRAME_WAIT_TIMEOUT))? {
            Some(index) => Ok(&mut self.images[index]),
            None => unreachable!("an acquire that waits answers or fails"),
        }
    }

    /// Does not wait for the older frame, nor for the engine: the fence is
    /// looked at, and the image asked for with a timeout of zero. What a
    /// platform's swapchain does with that timeout is its own; a driver
    /// that waits regardless makes this wait too. A swapchain that has to
    /// be rebuilt first is, and that waits for the frames in flight as it
    /// does in [`Self::acquire`], with the same limit; the answer after it
    /// may still be `None`.
    fn try_acquire(&mut self, ctx: &mut VulkanContext) -> Result<Option<&mut VulkanTexture>> {
        Ok(self
            .acquire_within(ctx, None)?
            .map(|index| &mut self.images[index]))
    }

    /// Zero for every frame unless [`SwapchainTarget::set_keep_contents`]
    /// is on, or was asked for with [`SwapchainTarget::with_options`], and for one the engine called suboptimal: something may have
    /// been done to the surface, and the swapchain is about to be made
    /// again.
    fn buffer_age(&self) -> u32 {
        match &self.acquired {
            Some(acquired) if self.keep_contents && !self.stale => {
                self.ages.age(acquired.index as usize)
            }
            _ => 0,
        }
    }

    fn present(&mut self, ctx: &mut VulkanContext) -> Result<()> {
        // As in `acquire_within`, first: a frame whose drawing failed with the loss
        // was never submitted, and saying so would hide why.
        self.usable(ctx)?;
        let Some((index, submitted)) = self
            .acquired
            .as_ref()
            .map(|a| (a.index as usize, a.submitted))
        else {
            return Err(Error::Unsupported("present without a matching acquire"));
        };

        if !submitted {
            // Acquisition signaled a semaphore that nothing waited on, and
            // presentation is about to wait on one nothing signaled. Neither
            // is recoverable here, and presenting anyway would hang rather than
            // merely look wrong.
            // The frame stays acquired: it can still be drawn properly and
            // presented, which is more useful than forcing the caller to
            // reacquire an image that is already theirs.
            return Err(Error::Unsupported(
                "this frame was not drawn through SwapchainTarget::submit",
            ));
        }
        self.acquired = None;

        // Normally nothing: the render pass already left the image ready to
        // present, which is the whole point of asking it to. It matters where
        // something else touched the image in between -- reading it back
        // leaves it in a transfer layout -- and there a transition is both
        // needed and safely ordered, since a readback waits for completion.
        ctx.transition_for_present(&self.images[index])?;

        let swapchains = [self.swapchain];
        let indices = [index as u32];
        // Waits on the render, on the device: the engine will not read the
        // image before the draw that filled it has completed, and no thread
        // blocks to arrange that.
        let wait = [self.rendered[index]];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait)
            .swapchains(&swapchains)
            .image_indices(&indices);

        let result = unsafe { self.loader.queue_present(ctx.raw_queue(), &info) };
        match result {
            Ok(suboptimal) => {
                if suboptimal && self.suboptimal_needs_rebuild(ctx) {
                    self.stale = true;
                }
                self.presented += 1;
                self.ages.presented(index);
                Ok(())
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                // The frame is lost, which is not an error: the surface changed
                // under it. The next acquisition rebuilds.
                self.stale = true;
                Ok(())
            }
            Err(e) => Err(driver_err(ctx, "queue_present", e)),
        }
    }

    /// A frame that is acquired is given up, drawn or not, and another is
    /// acquired after. [`Error::Timeout`] if the frames in flight do not
    /// finish within the standard frame-loop wait; the frame is given up all
    /// the same. After that, or a swapchain that could not be made, call this
    /// again or acquire: either makes the swapchain at the size asked for,
    /// and [`Self::extent`] is the old size until one has. A surface that has
    /// no area, or cannot be asked, is an error that changes nothing.
    fn reconfigure(&mut self, ctx: &mut VulkanContext, extent: Extent2D) -> Result<()> {
        self.usable(ctx)?;
        self.rebuild(ctx, Some(extent))
    }

    fn retire_finished_frames(&mut self, ctx: &mut VulkanContext) -> usize {
        let mut left = 0;
        for slot in &mut self.slots {
            // Each time, since asking after a frame is what may find the
            // device lost.
            if ctx.is_lost() || !ctx.has_device(&self.device) {
                return 0;
            }
            let Some((serial, fence)) = slot.in_flight.take() else {
                continue;
            };
            // Asked, never waited for. Anything but a plain yes leaves the
            // frame as it was, for the acquire that comes to this slot.
            if !matches!(noticed(ctx, fence.is_signaled()), Ok(true)) {
                slot.in_flight = Some((serial, fence));
                left += 1;
                continue;
            }
            ctx.retire_fence(fence);
            // After the fence, since the submission was sampling them.
            for layer in std::mem::take(&mut slot.retained) {
                ctx.destroy_texture(layer);
            }
        }
        left
    }

    fn destroy(mut self, ctx: &mut VulkanContext) {
        self.release_slots(ctx);
        self.release_images(ctx);
        // SAFETY: every frame in flight was waited on above, so nothing is
        // reading the swapchain or its images.
        unsafe {
            if self.swapchain != vk::SwapchainKHR::null() {
                self.loader.destroy_swapchain(self.swapchain, None);
            }
        }
        // The surface is the caller's, and stays.
        //
        // Last, the token: what this held of a device a recovery replaced was
        // all that kept it, and with the token gone it can go too.
        let Self { device, .. } = self;
        drop(device);
        ctx.release_retired();
    }
}

impl SwapchainTarget {
    /// Acquire an image, waiting up to `wait` for the frame that last used
    /// the slot and again for the engine, or for neither when it is `None`.
    /// The image's index, or `None` only where nothing was waited for and
    /// either was not ready: the target is then as it was, but for a
    /// rebuild it was due and the slot's finished frame being retired.
    fn acquire_within(
        &mut self,
        ctx: &mut VulkanContext,
        wait: Option<std::time::Duration>,
    ) -> Result<Option<usize>> {
        // First, before any refusal that would hide it: a frame acquired
        // before the loss can never be presented, and a caller told only
        // "one frame is already in flight" would retry for ever.
        self.usable(ctx)?;
        if self.acquired.is_some() {
            return Err(Error::Unsupported(
                "acquire without a matching present; one frame is already in flight",
            ));
        }
        if self.stale {
            // Finishing what a caller asked for is not the engine's doing.
            let asked = self.wanted.is_some();
            self.rebuild(ctx, None)?;
            self.engine_rebuilds += u64::from(!asked);
        }

        // Before reusing this slot's semaphores, the frame that last used them
        // has to have finished. This is what bounds how far ahead of the
        // display the renderer runs, and it normally does not block: the frame
        // being waited on is two frames old.
        let slot = self.slot;
        if let Some((serial, fence)) = self.slots[slot].in_flight.take() {
            let finished = match wait {
                Some(timeout) => {
                    self.cpu_waits += 1;
                    fence.wait(timeout)
                }
                None => fence.is_signaled(),
            };
            match finished {
                Ok(true) => {}
                // Asked without waiting: not yet, and nothing has changed.
                Ok(false) if wait.is_none() => {
                    self.slots[slot].in_flight = Some((serial, fence));
                    return Ok(None);
                }
                // A frame two frames old not finished in that long is a hang
                // (see `FRAME_WAIT_TIMEOUT`), and waiting on with no bound,
                // as releasing it would, is what a caller that never blocks
                // cannot have. It stays, to be waited on again next time.
                Ok(false) => {
                    self.slots[slot].in_flight = Some((serial, fence));
                    return Err(Error::Timeout {
                        what: "the frame last drawn into this slot to finish",
                    });
                }
                // Over, in the only sense a lost device has: its objects can
                // be destroyed, and are, rather than dropped with the frame.
                Err(Error::DeviceLost) => {
                    ctx.mark_lost();
                    ctx.retire_fence(fence);
                    return Err(Error::DeviceLost);
                }
                // Not known to be over, so kept where the next acquisition
                // waits on it again, rather than dropped and leaked.
                Err(e) => {
                    self.slots[slot].in_flight = Some((serial, fence));
                    return Err(e);
                }
            }
            ctx.retire_fence(fence);
        }
        // Whatever that frame composited is finished with, and this is the
        // first moment it is safe to say so.
        for layer in std::mem::take(&mut self.slots[slot].retained) {
            ctx.destroy_texture(layer);
        }

        // Two attempts at most: the first may find the swapchain out of date,
        // and the rebuild that follows produces one that matches the surface,
        // so a second failure is a real error rather than a race.
        for attempt in 0..2 {
            let result = unsafe {
                self.loader.acquire_next_image(
                    self.swapchain,
                    wait.map_or(0, |timeout| timeout.as_nanos() as u64),
                    self.slots[slot].acquired,
                    vk::Fence::null(),
                )
            };
            match result {
                // Suboptimal still produced an image, and refusing it would
                // drop a frame that is merely imperfect. The rebuild happens
                // on the next acquisition instead.
                Ok((index, suboptimal)) => {
                    self.stale = suboptimal && self.suboptimal_needs_rebuild(ctx);
                    // No wait here at all: the render will wait on the
                    // semaphore acquisition signals, on the device.
                    self.acquired = Some(Acquired {
                        index,
                        slot,
                        submitted: false,
                    });
                    self.slot = (slot + 1) % self.slots.len();
                    return Ok(Some(index as usize));
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) if attempt == 0 => {
                    self.rebuild(ctx, None)?;
                    self.engine_rebuilds += 1;
                }
                // The engine's doing rather than a fault: a compositor may hold
                // every image of a window it is not showing. Mesa's headless
                // surface waits the time out and then says `NOT_READY`.
                // Asked without waiting, it is no more than "not yet": the
                // semaphore was not touched, and the slot is still this one.
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) if wait.is_none() => {
                    return Ok(None)
                }
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                    return Err(Error::Timeout {
                        what: "the display to give back an image to draw into",
                    })
                }
                Err(e) => return Err(driver_err(ctx, "acquire_next_image", e)),
            }
        }
        Err(Error::Unsupported(
            "the swapchain went out of date twice in a row",
        ))
    }
}

/// Pick a surface format, preferring one the renderer already speaks.
///
/// A surface offering `UNDEFINED` alone means it has no preference, which is
/// what a headless surface reports on some drivers; there the choice is ours
/// outright.
fn choose_format(
    formats: &[vk::SurfaceFormatKHR],
) -> Result<(vk::Format, vk::ColorSpaceKHR, PixelFormat)> {
    if formats.is_empty() {
        return Err(Error::Unsupported("the surface offers no formats"));
    }
    if formats.len() == 1 && formats[0].format == vk::Format::UNDEFINED {
        return Ok((
            vk::Format::B8G8R8A8_UNORM,
            vk::ColorSpaceKHR::SRGB_NONLINEAR,
            PixelFormat::Bgra8Unorm,
        ));
    }

    // Unsigned normalized first, and *not* the sRGB variants, which is the
    // opposite of what this preferred while the renderer worked in light.
    //
    // The color space asked for below is `SRGB_NONLINEAR`, which tells the
    // presentation engine the image already holds sRGB-encoded values -- and it
    // does, because that is what the pipeline carries from the API boundary all
    // the way to this write. An sRGB *format* would encode them a second time,
    // putting every window a little over a third too bright at mid gray. A
    // plain format hands the engine exactly the numbers it was promised.
    //
    // This is what upstream presents to as well: its render targets are
    // `kB8G8R8A8UNormInt` and `kR8G8B8A8UNormInt`, and the sRGB members of its
    // format enum are reached by blits and image formats rather than by
    // anything it draws into.
    //
    // The sRGB formats stay last rather than being dropped, because a surface
    // offering nothing else is better served too brightly than not at all.
    let wanted = [
        (vk::Format::B8G8R8A8_UNORM, PixelFormat::Bgra8Unorm),
        (vk::Format::R8G8B8A8_UNORM, PixelFormat::Rgba8Unorm),
        (vk::Format::B8G8R8A8_SRGB, PixelFormat::Bgra8UnormSrgb),
        (vk::Format::R8G8B8A8_SRGB, PixelFormat::Rgba8UnormSrgb),
    ];
    for (vk_format, format) in wanted {
        if let Some(found) = formats
            .iter()
            .find(|f| f.format == vk_format && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
        {
            return Ok((found.format, found.color_space, format));
        }
    }
    Err(Error::Unsupported(
        "the surface offers no format this renderer can target",
    ))
}

/// The size of a swapchain for a surface of these capabilities, when the caller
/// would have it `requested`.
///
/// The rule [`SwapchainTarget`] goes by, for a caller that makes its swapchains
/// itself. A surface with a size of its own has that one. Where the surface
/// leaves it to the swapchain, as Wayland does, it is the size requested, within
/// what the surface allows; and where the driver is wrong about the most it
/// allows ([`Workaround::IgnoreSurfaceSizeLimit`]), within what the device does.
///
/// `capabilities` are the surface's on the context's own physical device. The size
/// is that of the surface as the user sees it: with a `preTransform` of a quarter
/// turn the images have its sides exchanged. It has no area where the surface
/// reports none, as a minimized window's can, and no swapchain can be made then.
/// Where the surface leaves it to the swapchain, a request without area gets the
/// least the surface allows, so a caller with a hidden window looks at its request.
///
/// [`Workaround::IgnoreSurfaceSizeLimit`]: emblema_hal::workarounds::Workaround::IgnoreSurfaceSizeLimit
pub fn swapchain_extent(
    ctx: &VulkanContext,
    capabilities: &vk::SurfaceCapabilitiesKHR,
    requested: Extent2D,
) -> Extent2D {
    resolve_extent(&believed(ctx, capabilities), requested)
}

/// `capabilities` with the limit put right that this context's driver is known
/// to be wrong about.
fn believed(
    ctx: &VulkanContext,
    capabilities: &vk::SurfaceCapabilitiesKHR,
) -> vk::SurfaceCapabilitiesKHR {
    let mut believed = *capabilities;
    // Not for a surface with a size of its own, on which it was not measured.
    let decides = capabilities.current_extent.width == u32::MAX;
    if decides && is_active(ctx.workarounds(), Workaround::IgnoreSurfaceSizeLimit) {
        let most = ctx.capabilities().max_texture_size;
        believed.max_image_extent = vk::Extent2D {
            width: most,
            height: most,
        };
    }
    believed
}

/// The extent to build for, given what the surface allows.
///
/// A surface reporting a current extent of `u32::MAX` is saying the swapchain
/// decides — that is how a surface without a fixed size answers — so the
/// request is used, clamped to the allowed range. Anything else dictates, and
/// the request is ignored: asking a window for a size it did not offer produces
/// an invalid swapchain rather than a resized window.
fn resolve_extent(capabilities: &vk::SurfaceCapabilitiesKHR, requested: Extent2D) -> Extent2D {
    if capabilities.current_extent.width != u32::MAX {
        return Extent2D::new(
            capabilities.current_extent.width,
            capabilities.current_extent.height,
        );
    }
    Extent2D::new(
        // Not `clamp`, which panics where a driver has the two crossed.
        requested
            .width
            .min(capabilities.max_image_extent.width)
            .max(capabilities.min_image_extent.width),
        requested
            .height
            .min(capabilities.max_image_extent.height)
            .max(capabilities.min_image_extent.height),
    )
}

/// How the surface's alpha meets the desktop behind it.
///
/// Opaque where it is offered, which is what a window without a transparency
/// request wants, and the only mode every implementation is likely to have.
/// Inherit is the fallback because it defers to whatever the platform already
/// decided, which is more likely right than picking a blend mode blind.
fn choose_composite_alpha(capabilities: &vk::SurfaceCapabilitiesKHR) -> vk::CompositeAlphaFlagsKHR {
    for candidate in [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::INHERIT,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
    ] {
        if capabilities.supported_composite_alpha.contains(candidate) {
            return candidate;
        }
    }
    vk::CompositeAlphaFlagsKHR::OPAQUE
}

/// The transform the swapchain's images are presented with.
///
/// Identity wherever the surface allows it, which every Android surface does,
/// and not the surface's `current_transform`. Passing that on says the frame
/// was drawn already rotated to match the display, and the renderer draws
/// upright: on a rotated Android display the compositor then rotated the
/// frame a second time and stretched it to fit (#423). Asking for identity
/// leaves the rotation to the compositor, which costs it a pass on a rotated
/// display and is right on every one. Drawing rotated to save that pass needs
/// the caller to draw the frame turned, and is what `pre_rotate` asks for.
///
/// The surface's own transform where identity is not offered, since nothing
/// else is valid there.
///
/// With `pre_rotate` the caller has taken the turning on
/// ([`SwapchainTarget::set_pre_rotation`]): a surface turned by a quarter or
/// a half is given its own transform, and the compositor shows the frame as
/// it is. A mirrored one is not something a rotation answers, and is left to
/// the compositor as before.
fn choose_transform(
    capabilities: &vk::SurfaceCapabilitiesKHR,
    pre_rotate: bool,
) -> vk::SurfaceTransformFlagsKHR {
    let current = capabilities.current_transform;
    if pre_rotate && is_turn(current) && capabilities.supported_transforms.contains(current) {
        return current;
    }
    if capabilities
        .supported_transforms
        .contains(vk::SurfaceTransformFlagsKHR::IDENTITY)
    {
        vk::SurfaceTransformFlagsKHR::IDENTITY
    } else {
        capabilities.current_transform
    }
}

/// What a swapchain for this surface is made with: the surface's size as it
/// is seen, the size of the images, and their transform.
///
/// The two sizes differ only where the caller draws turned frames and the
/// surface is a quarter turn round. Should the surface not allow images of
/// the exchanged size, the frame is left to the compositor as it is with
/// `pre_rotate` off, and not asked for at a size the surface refuses.
fn geometry(
    capabilities: &vk::SurfaceCapabilitiesKHR,
    requested: Extent2D,
    pre_rotate: bool,
) -> (Extent2D, Extent2D, vk::SurfaceTransformFlagsKHR) {
    let shown = resolve_extent(capabilities, requested);
    let transform = choose_transform(capabilities, pre_rotate);
    let image = rotated_extent(shown, transform);
    let (min, max) = (capabilities.min_image_extent, capabilities.max_image_extent);
    let fits = (min.width..=max.width).contains(&image.width)
        && (min.height..=max.height).contains(&image.height);
    if image != shown && !fits {
        return (shown, shown, choose_transform(capabilities, false));
    }
    (shown, image, transform)
}

/// Whether `transform` is a quarter, a half or three quarters of a turn and
/// nothing else.
fn is_turn(transform: vk::SurfaceTransformFlagsKHR) -> bool {
    transform == vk::SurfaceTransformFlagsKHR::ROTATE_90
        || transform == vk::SurfaceTransformFlagsKHR::ROTATE_180
        || transform == vk::SurfaceTransformFlagsKHR::ROTATE_270
}

/// The size of an image presented with `transform` to a surface of `extent`:
/// the sides exchanged for a quarter turn either way.
fn rotated_extent(extent: Extent2D, transform: vk::SurfaceTransformFlagsKHR) -> Extent2D {
    if transform == vk::SurfaceTransformFlagsKHR::ROTATE_90
        || transform == vk::SurfaceTransformFlagsKHR::ROTATE_270
    {
        Extent2D::new(extent.height, extent.width)
    } else {
        extent
    }
}

/// From the surface as the user sees it to an image of `image` presented
/// with `transform`.
///
/// `ROTATE_90` says the image's content is turned a quarter clockwise from
/// how it is to be seen, so the surface's (x, y) is the image's
/// (width - y, x); the others follow. Written as whole numbers and not from
/// a sine and a cosine, so that a pixel lands on a pixel.
fn pre_rotation(
    transform: vk::SurfaceTransformFlagsKHR,
    image: Extent2D,
) -> emblema_core::Transform2D {
    let (w, h) = (image.width as f32, image.height as f32);
    // The x axis, the y axis and the origin of the surface, in the image.
    let (x, y, origin) = if transform == vk::SurfaceTransformFlagsKHR::ROTATE_90 {
        ([0.0, 1.0], [-1.0, 0.0], [w, 0.0])
    } else if transform == vk::SurfaceTransformFlagsKHR::ROTATE_180 {
        ([-1.0, 0.0], [0.0, -1.0], [w, h])
    } else if transform == vk::SurfaceTransformFlagsKHR::ROTATE_270 {
        ([0.0, -1.0], [1.0, 0.0], [0.0, h])
    } else {
        return emblema_core::Transform2D::IDENTITY;
    };
    #[rustfmt::skip]
    let columns = [
        x[0], x[1], 0.0, 0.0,
        y[0], y[1], 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        origin[0], origin[1], 0.0, 1.0,
    ];
    emblema_core::Transform2D::from_column_major_4x4(&columns)
}

/// Whether a suboptimal report is only the transform this swapchain chose.
///
/// True when the swapchain's transform is not the surface's current one,
/// would still be chosen today, and the size has not changed: the state a
/// rotated Android display is in for as long as it stays rotated. A surface
/// whose transform matches has nothing of the kind to explain, so its
/// report stands.
fn only_the_chosen_transform_differs(
    capabilities: &vk::SurfaceCapabilitiesKHR,
    extent: Extent2D,
    transform: vk::SurfaceTransformFlagsKHR,
    pre_rotate: bool,
) -> bool {
    transform != capabilities.current_transform
        && choose_transform(capabilities, pre_rotate) == transform
        && resolve_extent(capabilities, extent) == extent
}

/// Pass `result` on, recording a lost device on the context first, for the
/// errors that did not come through something that tells it.
fn noticed<T>(ctx: &VulkanContext, result: Result<T>) -> Result<T> {
    if matches!(result, Err(Error::DeviceLost)) {
        ctx.mark_lost();
    }
    result
}

/// A driver's error from the swapchain's own calls, telling the context
/// where it is a loss: acquisition and presentation go to the driver through
/// this target's loader rather than the context, so the context would not
/// otherwise know.
fn driver_err(ctx: &VulkanContext, what: &str, e: vk::Result) -> Error {
    if e == vk::Result::ERROR_DEVICE_LOST {
        ctx.mark_lost();
        return Error::DeviceLost;
    }
    backend_err(what, e)
}

fn backend_err(what: &str, e: vk::Result) -> Error {
    // Named as what it is from the calls that have no context to tell, as the
    // context's own `backend_err` does.
    if e == vk::Result::ERROR_DEVICE_LOST {
        return Error::DeviceLost;
    }
    Error::Backend {
        backend: "vulkan",
        detail: format!("{what}: {e:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(current: (u32, u32), min: (u32, u32), max: (u32, u32)) -> vk::SurfaceCapabilitiesKHR {
        vk::SurfaceCapabilitiesKHR {
            current_extent: vk::Extent2D {
                width: current.0,
                height: current.1,
            },
            min_image_extent: vk::Extent2D {
                width: min.0,
                height: min.1,
            },
            max_image_extent: vk::Extent2D {
                width: max.0,
                height: max.1,
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_surface_with_a_fixed_size_dictates_it() {
        // Every windowed surface does. Building at a size it did not offer
        // produces an invalid swapchain rather than a resized window, so the
        // request is ignored rather than clamped toward.
        let capabilities = caps((800, 600), (1, 1), (4096, 4096));
        assert_eq!(
            resolve_extent(&capabilities, Extent2D::new(1920, 1080)),
            Extent2D::new(800, 600)
        );
    }

    #[test]
    fn a_surface_that_defers_takes_the_request_within_its_range() {
        let capabilities = caps((u32::MAX, u32::MAX), (16, 16), (1024, 1024));
        assert_eq!(
            resolve_extent(&capabilities, Extent2D::new(640, 480)),
            Extent2D::new(640, 480)
        );
        // And a request outside the range is clamped rather than refused: the
        // surface said it decides, and this is it deciding.
        assert_eq!(
            resolve_extent(&capabilities, Extent2D::new(4096, 8)),
            Extent2D::new(1024, 16)
        );
        // No limit that makes sense is no reason to panic.
        let crossed = caps((u32::MAX, u32::MAX), (1, 1), (0, 0));
        assert_eq!(
            resolve_extent(&crossed, Extent2D::new(640, 480)),
            Extent2D::new(1, 1)
        );
    }

    #[test]
    fn a_surface_with_no_preference_gets_the_renderer_s_own_choice() {
        let formats = [vk::SurfaceFormatKHR {
            format: vk::Format::UNDEFINED,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        let (vk_format, _, format) = choose_format(&formats).expect("choose");
        assert_eq!(vk_format, vk::Format::B8G8R8A8_UNORM);
        assert_eq!(format, PixelFormat::Bgra8Unorm);
    }

    #[test]
    fn a_plain_surface_format_is_chosen_over_an_srgb_one() {
        // The pipeline carries sRGB-encoded components all the way to this
        // write, and the presentation engine is told the image holds
        // sRGB-encoded components. Nothing has to encode between the two, so
        // the format that encodes nothing is the right one -- an sRGB
        // attachment would apply the transfer function a second time.
        //
        // This preferred the sRGB one while the renderer worked in light, which
        // was right then and is exactly backwards now.
        let formats = [
            vk::SurfaceFormatKHR {
                format: vk::Format::B8G8R8A8_UNORM,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            },
            vk::SurfaceFormatKHR {
                format: vk::Format::B8G8R8A8_SRGB,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            },
        ];
        let (vk_format, _, format) = choose_format(&formats).expect("choose");
        assert_eq!(vk_format, vk::Format::B8G8R8A8_UNORM);
        assert_eq!(format, PixelFormat::Bgra8Unorm);
    }

    #[test]
    fn a_surface_offering_only_linear_formats_still_works() {
        // Darkly, but a window is better than a refusal: the fallback exists so
        // a surface with no sRGB format is served rather than turned away.
        let formats = [vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        let (vk_format, _, format) = choose_format(&formats).expect("choose");
        assert_eq!(vk_format, vk::Format::R8G8B8A8_UNORM);
        assert_eq!(format, PixelFormat::Rgba8Unorm);
    }

    #[test]
    fn a_surface_offering_nothing_usable_is_refused() {
        let formats = [vk::SurfaceFormatKHR {
            format: vk::Format::R5G6B5_UNORM_PACK16,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        assert!(choose_format(&formats).is_err());
        assert!(choose_format(&[]).is_err());
    }

    #[test]
    fn composite_alpha_prefers_opaque_and_never_returns_nothing() {
        let with = |supported| vk::SurfaceCapabilitiesKHR {
            supported_composite_alpha: supported,
            ..Default::default()
        };
        assert_eq!(
            choose_composite_alpha(&with(
                vk::CompositeAlphaFlagsKHR::OPAQUE | vk::CompositeAlphaFlagsKHR::INHERIT
            )),
            vk::CompositeAlphaFlagsKHR::OPAQUE
        );
        assert_eq!(
            choose_composite_alpha(&with(vk::CompositeAlphaFlagsKHR::INHERIT)),
            vk::CompositeAlphaFlagsKHR::INHERIT
        );
    }

    #[test]
    fn a_rotated_display_is_not_rebuilt_for_the_transform_it_was_given() {
        let rotated = |width, height| vk::SurfaceCapabilitiesKHR {
            supported_transforms: vk::SurfaceTransformFlagsKHR::IDENTITY
                | vk::SurfaceTransformFlagsKHR::ROTATE_90,
            current_transform: vk::SurfaceTransformFlagsKHR::ROTATE_90,
            current_extent: vk::Extent2D { width, height },
            ..Default::default()
        };
        let identity = vk::SurfaceTransformFlagsKHR::IDENTITY;
        let landscape = Extent2D::new(2272, 1080);
        // Landscape, unchanged: the report is the transform, and stands down.
        assert!(only_the_chosen_transform_differs(
            &rotated(2272, 1080),
            landscape,
            identity,
            false
        ));
        // Resized while rotated: a real change, and rebuilt.
        assert!(!only_the_chosen_transform_differs(
            &rotated(1800, 1080),
            landscape,
            identity,
            false
        ));
        // A surface whose transform matches has no such explanation, so a
        // suboptimal report from it is rebuilt as before -- Wayland's among
        // them, which says nothing of its size.
        let upright = vk::SurfaceCapabilitiesKHR {
            supported_transforms: identity,
            current_transform: identity,
            current_extent: vk::Extent2D {
                width: u32::MAX,
                height: u32::MAX,
            },
            min_image_extent: vk::Extent2D {
                width: 1,
                height: 1,
            },
            max_image_extent: vk::Extent2D {
                width: 4096,
                height: 4096,
            },
            ..Default::default()
        };
        assert!(!only_the_chosen_transform_differs(
            &upright, landscape, identity, false
        ));
    }

    #[test]
    fn a_rotated_display_is_presented_upright_and_rotated_by_the_compositor() {
        let with = |supported, current| vk::SurfaceCapabilitiesKHR {
            supported_transforms: supported,
            current_transform: current,
            ..Default::default()
        };
        // An Android display turned to landscape: the surface reports the
        // rotation, and the frame is still drawn upright.
        assert_eq!(
            choose_transform(
                &with(
                    vk::SurfaceTransformFlagsKHR::IDENTITY
                        | vk::SurfaceTransformFlagsKHR::ROTATE_90,
                    vk::SurfaceTransformFlagsKHR::ROTATE_90,
                ),
                false
            ),
            vk::SurfaceTransformFlagsKHR::IDENTITY
        );
        // A surface that cannot take identity gets its own transform, the
        // only one it allows.
        assert_eq!(
            choose_transform(
                &with(
                    vk::SurfaceTransformFlagsKHR::ROTATE_180,
                    vk::SurfaceTransformFlagsKHR::ROTATE_180,
                ),
                false
            ),
            vk::SurfaceTransformFlagsKHR::ROTATE_180
        );
    }

    /// An engine holding every image is a timeout, told apart from a fault, and
    /// the target goes on once it gives one back.
    #[test]
    fn an_engine_that_holds_every_image_is_a_timeout() {
        use emblema_hal::{Batch, PassDescriptor};
        let config = emblema_hal_vulkan::ContextConfig {
            validation: true,
            ..Default::default()
        };
        let Ok(mut ctx) = VulkanContext::with_config(config) else {
            return;
        };
        let Ok(surface) = crate::create_headless_surface(&ctx) else {
            return;
        };
        let size = Extent2D::new(16, 16);
        let Ok(mut target) = SwapchainTarget::new(&mut ctx, surface, size, PresentMode::Fifo)
        else {
            // A device that cannot present to it.
            // SAFETY: nothing was built on it.
            unsafe { crate::destroy_surface(&ctx, surface) };
            return;
        };

        target.acquire(&mut ctx).expect("acquire");
        target
            .submit(&mut ctx, &Batch::new(), PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        target.present(&mut ctx).expect("present");
        target
            .wait_for_serial(&ctx, target.last_serial())
            .expect("wait");

        // Take the images behind the target's back, and keep them.
        let mut taken = Vec::new();
        loop {
            let fence = unsafe {
                ctx.raw_device()
                    .create_fence(&vk::FenceCreateInfo::default(), None)
            }
            .expect("fence");
            let got = unsafe {
                target
                    .loader
                    .acquire_next_image(target.swapchain, 0, vk::Semaphore::null(), fence)
            };
            if got.is_err() {
                unsafe { ctx.raw_device().destroy_fence(fence, None) };
                break;
            }
            unsafe { ctx.raw_device().wait_for_fences(&[fence], true, u64::MAX) }.expect("wait");
            taken.push((got.expect("an image").0, fence));
            assert!(taken.len() <= target.image_count(), "one image twice");
        }

        // Asked without waiting, that is "not yet", as often as it is
        // asked, and nothing is acquired.
        for _ in 0..3 {
            assert!(target.try_acquire(&mut ctx).expect("asked").is_none());
            assert!(target.acquired_image().is_err());
        }
        let error = target.acquire(&mut ctx).err();
        assert!(matches!(error, Some(Error::Timeout { .. })), "{error:?}");
        // The GPU has nothing left to do, which is how a caller knows whose
        // doing it is.
        assert_eq!(
            target.completed_serial(&ctx).expect("completed"),
            target.last_serial()
        );
        assert_eq!(target.last_serial().get(), 1);

        // One given back, and the next frame goes through.
        let (index, fence) = taken.pop().expect("an image");
        unsafe { ctx.raw_device().destroy_fence(fence, None) };
        ctx.transition_for_present(&target.images[index as usize])
            .expect("transition");
        let (swapchains, indices) = ([target.swapchain], [index]);
        let info = vk::PresentInfoKHR::default()
            .swapchains(&swapchains)
            .image_indices(&indices);
        unsafe { target.loader.queue_present(ctx.raw_queue(), &info) }.expect("give it back");
        // The engine says when: not necessarily at once.
        let started = std::time::Instant::now();
        while target.try_acquire(&mut ctx).expect("asked").is_none() {
            assert!(
                started.elapsed() < FRAME_WAIT_TIMEOUT,
                "an image given back was not to be had by asking"
            );
            std::thread::yield_now();
        }
        target
            .submit(&mut ctx, &Batch::new(), PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        target.present(&mut ctx).expect("present");

        for (_, fence) in taken {
            unsafe { ctx.raw_device().destroy_fence(fence, None) };
        }
        target.destroy(&mut ctx);
        // SAFETY: the swapchain built on it has just been destroyed.
        unsafe { crate::destroy_surface(&ctx, surface) };
        let errors: Vec<_> = ctx
            .validation_messages()
            .into_iter()
            .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
            .collect();
        assert!(errors.is_empty(), "validation errors: {errors:?}");
    }
}

#[cfg(test)]
mod rebuild_tests {
    use super::*;
    use emblema_hal::workarounds::{Setting, Workarounds};
    use emblema_hal::{Batch, PassDescriptor};
    use std::time::Duration;

    const SIZE: Extent2D = Extent2D::new(16, 16);

    /// Runs `body` with a target on a headless surface, and requires that the
    /// validation layer has no error to report after.
    fn with_target(body: impl FnOnce(&mut VulkanContext, &mut SwapchainTarget)) {
        with_target_of(SwapchainOptions::new(), body);
    }

    fn with_target_of(
        options: SwapchainOptions,
        body: impl FnOnce(&mut VulkanContext, &mut SwapchainTarget),
    ) {
        with_target_on(Workarounds::default(), options, body);
    }

    fn with_target_on(
        workarounds: Workarounds,
        options: SwapchainOptions,
        body: impl FnOnce(&mut VulkanContext, &mut SwapchainTarget),
    ) {
        let config = emblema_hal_vulkan::ContextConfig {
            validation: true,
            workarounds,
            ..Default::default()
        };
        let Ok(mut ctx) = VulkanContext::with_config(config) else {
            eprintln!("no Vulkan device; not run");
            return;
        };
        let Ok(surface) = crate::create_headless_surface(&ctx) else {
            eprintln!("no headless surface; not run");
            return;
        };
        match SwapchainTarget::with_options(&mut ctx, surface, SIZE, PresentMode::Fifo, options) {
            Ok(mut target) => {
                // Destroyed after a failure too: a device let go while it
                // still draws can end the process before the test is named.
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    body(&mut ctx, &mut target)
                }));
                target.destroy(&mut ctx);
                if let Err(failure) = ran {
                    std::panic::resume_unwind(failure);
                }
            }
            Err(e) => eprintln!("no swapchain ({e}); not run"),
        }
        // SAFETY: the swapchain built on it has been destroyed.
        unsafe { crate::destroy_surface(&ctx, surface) };
        let errors: Vec<_> = ctx
            .validation_messages()
            .into_iter()
            .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
            .collect();
        assert!(errors.is_empty(), "validation errors: {errors:?}");
    }

    fn draw(ctx: &mut VulkanContext, target: &mut SwapchainTarget) {
        target
            .submit(ctx, &Batch::new(), PassDescriptor::clear([0.0; 4]))
            .expect("submit");
    }

    /// More frames than there are slots and images, so that each is used again.
    fn present_some(ctx: &mut VulkanContext, target: &mut SwapchainTarget) {
        for _ in 0..6 {
            target.acquire(ctx).expect("acquire");
            draw(ctx, target);
            target.present(ctx).expect("present");
        }
    }

    /// A surface whose driver gives the last swapchain's size as the most there
    /// can be: a window on it grows with the workaround, and is held to what it
    /// was without.
    #[test]
    fn a_window_grows_past_a_limit_that_is_only_its_last_size() {
        let name = Workaround::IgnoreSurfaceSizeLimit;
        for setting in [Setting::On, Setting::Off] {
            let workarounds = Workarounds::default().set(name, setting);
            with_target_on(workarounds, SwapchainOptions::new(), |ctx, target| {
                let decided = ctx.workarounds().iter().find(|d| d.workaround == name);
                let on = decided.expect("one of this backend's").active;
                if on != (setting == Setting::On) {
                    eprintln!("the environment decides; not run");
                    return;
                }
                // SAFETY: the surface is this target's, on this context's device.
                let said = unsafe {
                    target
                        .surface_loader
                        .get_physical_device_surface_capabilities(
                            ctx.raw_physical_device(),
                            target.surface,
                        )
                }
                .expect("capabilities");
                if said.current_extent.width != u32::MAX {
                    eprintln!("the surface has a size of its own; not run");
                    return;
                }
                target.last_is_the_limit = true;
                let small = Extent2D::new(SIZE.width / 2, SIZE.height / 2);
                let large = Extent2D::new(SIZE.width * 3, SIZE.height * 2);
                target.reconfigure(ctx, small).expect("shrink");
                assert_eq!(target.surface_extent(), small);
                target.reconfigure(ctx, large).expect("grow");
                let grown = if on { large } else { small };
                assert_eq!(target.surface_extent(), grown);
                present_some(ctx, target);

                // The same of a caller's own swapchain.
                let mut said = target.said(said);
                let huge = Extent2D::new(u32::MAX - 1, 1);
                let most = ctx.capabilities().max_texture_size;
                let widest = if on { most } else { small.width };
                assert_eq!(swapchain_extent(ctx, &said, huge).width, widest);
                // And with none given, as that driver has it before the first.
                let none = vk::SurfaceCapabilitiesKHR {
                    max_image_extent: said.current_extent,
                    ..said
                };
                let widest = if on { most } else { huge.width };
                assert_eq!(swapchain_extent(ctx, &none, huge).width, widest);
                // One with a size of its own has it, whatever the limit.
                said.current_extent = said.max_image_extent;
                assert_eq!(swapchain_extent(ctx, &said, large), grown);
                assert_eq!(believed(ctx, &said).max_image_extent, said.max_image_extent);
            });
        }
    }

    /// Whether an image given again is said to hold an earlier frame. Which
    /// image is given is the engine's to say, so not of any one frame.
    fn ages(ctx: &mut VulkanContext, target: &mut SwapchainTarget) -> bool {
        let mut aged = false;
        for _ in 0..12 {
            target.acquire(ctx).expect("acquire");
            aged |= target.buffer_age() != 0;
            draw(ctx, target);
            target.present(ctx).expect("present");
        }
        aged
    }

    /// What is asked for as a target is made is in its first swapchain, and
    /// setting it then makes no other.
    #[test]
    fn options_are_in_the_first_swapchain() {
        let options = SwapchainOptions::new();
        with_target_of(
            options.keep_contents(true).pre_rotation(true),
            |ctx, target| {
                let first = target.swapchain;
                target.set_keep_contents(ctx, true).expect("as it is");
                target.set_pre_rotation(ctx, true).expect("as it is");
                assert!(target.swapchain == first);
                // Asked of the engine, not only noted here.
                assert_eq!(target.asked, [(false, true)], "one, not clipped, turned");
                assert!(ages(ctx, target));

                // They stay through a resize, and each can be turned off.
                target
                    .reconfigure(ctx, Extent2D::new(32, 16))
                    .expect("resize");
                assert!(ages(ctx, target));
                target.set_keep_contents(ctx, false).expect("off");
                assert!(!ages(ctx, target));
                target.set_pre_rotation(ctx, false).expect("off");
                assert_eq!(
                    target.asked[1..],
                    [(false, true), (true, true), (true, false)]
                );
            },
        );
        // Neither is on for a target made without.
        with_target(|_, target| assert_eq!(target.asked, [(true, false)]));
    }

    /// The buffers of whole frames stay while only parts are drawn, those of
    /// the size the swapchain has now, and only while the caller says so.
    #[test]
    fn kept_pass_buffers_follow_the_target_s_size() {
        with_target(|ctx, target| {
            if !ctx.capabilities().sample_counts.supports(4) {
                return;
            }
            let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
            let mut part = ctx
                .create_texture(&emblema_hal::TextureDescriptor::offscreen(
                    Extent2D::new(8, 4),
                    target.format(),
                ))
                .expect("texture");
            let mut left = |ctx: &mut VulkanContext, target: &mut SwapchainTarget| {
                target.acquire(ctx).expect("acquire");
                target.submit(ctx, &heavy(1), pass).expect("submit");
                target.present(ctx).expect("present");
                for _ in 0..75 {
                    ctx.submit_batch(&mut part, &heavy(1), pass).expect("draw");
                    target.retire_finished_frames(ctx);
                    std::thread::sleep(Duration::from_millis(16));
                }
                ctx.pass_buffers_kept()
            };
            assert_eq!(left(ctx, target), 1, "off by default");
            target.set_keep_pass_buffers(ctx, true);
            assert_eq!(left(ctx, target), 2);
            target
                .reconfigure(ctx, Extent2D::new(32, 16))
                .expect("resize");
            assert_eq!(left(ctx, target), 2, "the new size's, not the old");

            // A size there is no swapchain of is not held; the next one is.
            target.refuse = 2;
            target.reconfigure(ctx, SIZE).expect_err("refused");
            assert!(target.pass_buffers.is_none());
            assert_eq!(left(ctx, target), 2, "of the size made after all");
            target.set_keep_pass_buffers(ctx, false);
            assert_eq!(left(ctx, target), 1);
            ctx.destroy_texture(part);
        });
    }

    /// The old swapchain is retired by the attempt, so naming it again, or
    /// drawing with it, is an error of the caller's.
    #[test]
    fn a_swapchain_that_could_not_be_made_is_made_by_the_next_frame() {
        with_target(|ctx, target| {
            present_some(ctx, target);
            target.refuse = 2;
            let wider = Extent2D::new(32, 16);
            target.reconfigure(ctx, wider).expect_err("refused");
            assert_eq!(target.swapchain, vk::SwapchainKHR::null());
            assert_eq!(target.extent(), SIZE);
            assert!(target.present(ctx).is_err(), "nothing is acquired");
            present_some(ctx, target);
            assert_eq!(target.extent(), wider, "the size asked for");
            assert!(target.wanted.is_none(), "and it is asked for once");

            // Twice in a row, the second time from an acquisition.
            target.refuse = 2;
            target.set_keep_contents(ctx, true).expect_err("refused");
            assert!(!target.keep_contents, "the setting is as it was");
            target.refuse = 2;
            target.acquire(ctx).map(|_| ()).expect_err("refused");
            present_some(ctx, target);
            assert_eq!(target.stale_rebuilds(), 0, "all of it was asked for");
            assert_eq!(target.presented_frames(), 18);

            // And with a frame acquired, which goes with its swapchain.
            target.acquire(ctx).expect("acquire");
            target.refuse = 2;
            target.reconfigure(ctx, SIZE).expect_err("refused");
            present_some(ctx, target);

            // Destroyed with no swapchain.
            target.refuse = 2;
            target.reconfigure(ctx, SIZE).expect_err("refused");
        });
    }

    /// What the context keeps for later draws goes first, and the frame that
    /// asked for the new size never hears of it.
    #[test]
    fn a_swapchain_there_was_no_memory_for_is_asked_for_again() {
        with_target(|ctx, target| {
            present_some(ctx, target);
            let mut texture = ctx
                .create_texture(&emblema_hal::TextureDescriptor::offscreen(
                    SIZE,
                    PixelFormat::Rgba8Unorm,
                ))
                .expect("texture");
            ctx.clear_texture(&mut texture, [0.0; 4]).expect("clear");
            ctx.read_texture(&mut texture).expect("read");
            assert_ne!(ctx.kept_readback_bytes(), 0);
            target.refuse = 1;
            let wider = Extent2D::new(32, 16);
            target.reconfigure(ctx, wider).expect("the second time");
            assert_eq!(target.refuse, 0);
            assert_eq!(ctx.kept_readback_bytes(), 0, "given back for it");
            assert_eq!(target.extent(), wider);
            present_some(ctx, target);
            ctx.destroy_texture(texture);
        });
    }

    /// An acquisition signals a semaphore, which has to be waited on before it
    /// is given to another.
    #[test]
    fn a_frame_acquired_and_not_drawn_can_be_reconfigured_away() {
        with_target(|ctx, target| {
            for drawn in [false, true, false, false, true, true] {
                target.acquire(ctx).expect("acquire");
                if drawn {
                    draw(ctx, target);
                }
                target.reconfigure(ctx, SIZE).expect("reconfigure");
                assert!(target.present(ctx).is_err(), "the frame is given up");
            }
            present_some(ctx, target);
        });
    }

    /// `layers` triangles over all of a target.
    fn heavy(layers: usize) -> Batch {
        let mut batch = Batch::new();
        for _ in 0..layers {
            let (corners, faces) = ([[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]], [0, 1, 2]);
            let shade = emblema_hal::Material::solid([0.1; 4]);
            batch
                .push(&corners, &faces, shade, emblema_hal::BlendMode::SrcOver)
                .expect("push");
        }
        batch
    }

    fn draw_heavy(ctx: &mut VulkanContext, target: &mut SwapchainTarget, layers: usize) {
        target
            .submit(ctx, &heavy(layers), PassDescriptor::clear([0.0; 4]))
            .expect("submit");
    }

    /// Runs `body` with a target whose rebuilds wait for nothing, and a number
    /// of layers that keeps the GPU drawing for some time: a frame still
    /// drawing when the limit is over stands in for a GPU that hangs.
    fn with_slow_frames(body: impl FnOnce(&mut VulkanContext, &mut SwapchainTarget, usize)) {
        with_target(|ctx, target| {
            target.reconfigure(ctx, LARGE).expect("reconfigure");
            let mut layers = 16;
            while layers <= 4096 {
                target.acquire(ctx).expect("acquire");
                draw_heavy(ctx, target, layers);
                let started = std::time::Instant::now();
                target
                    .wait_for_serial(ctx, target.last_serial())
                    .expect("wait");
                let took = started.elapsed();
                target.present(ctx).expect("present");
                if took > Duration::from_millis(20) {
                    target.rebuild_limit = Duration::ZERO;
                    body(ctx, target, layers);
                    return;
                }
                layers *= 2;
            }
            eprintln!("no frame takes long enough; not run");
        });
    }

    const LARGE: Extent2D = Extent2D::new(1024, 1024);

    fn timed_out(result: Result<()>) {
        assert!(matches!(result, Err(Error::Timeout { .. })), "{result:?}");
    }

    /// The frame goes, the swapchain stays, and the next acquisition makes
    /// the one that was asked for.
    #[test]
    fn a_rebuild_past_its_limit_is_a_timeout_that_can_be_tried_again() {
        with_slow_frames(|ctx, target, layers| {
            for again_by_acquiring in [false, true] {
                target.acquire(ctx).expect("acquire");
                draw_heavy(ctx, target, layers);
                let swapchain = target.swapchain;
                let rebuilds = target.stale_rebuilds();
                timed_out(target.reconfigure(ctx, SIZE));
                assert!(target.unsettled.is_some());
                assert_eq!(target.swapchain, swapchain, "nothing is torn down");
                assert!(target.in_flight().count() > 0);
                assert_eq!(target.extent(), LARGE);
                assert!(target.acquired.is_none(), "the frame is given up");

                target.rebuild_limit = FRAME_WAIT_TIMEOUT;
                if !again_by_acquiring {
                    target.reconfigure(ctx, SIZE).expect("reconfigure");
                }
                present_some(ctx, target);
                assert!(target.unsettled.is_none());
                assert_eq!(target.surface_extent(), SIZE);
                assert_eq!(target.stale_rebuilds(), rebuilds, "it was asked for");
                target.reconfigure(ctx, LARGE).expect("reconfigure");
                target.rebuild_limit = Duration::ZERO;
            }
            // Destroyed with the wait not over.
            target.acquire(ctx).expect("acquire");
            draw_heavy(ctx, target, layers);
            timed_out(target.reconfigure(ctx, SIZE));
        });
    }

    /// Its semaphore is being waited on from then, so neither the frame nor
    /// the semaphore may be used until that is over.
    #[test]
    fn an_undrawn_frame_is_given_up_by_a_rebuild_that_times_out() {
        with_slow_frames(|ctx, target, layers| {
            target.acquire(ctx).expect("acquire");
            // Beside the swapchain: presenting a frame may wait for it.
            let desc = emblema_hal::TextureDescriptor::offscreen(LARGE, PixelFormat::Rgba8Unorm);
            let mut beside = ctx.create_texture(&desc).expect("texture");
            let clear = PassDescriptor::clear([0.0; 4]);
            let fence = ctx
                .submit_batch_deferred(&mut beside, &heavy(layers), clear)
                .expect("submit");
            timed_out(target.reconfigure(ctx, LARGE));
            assert!(target.acquired.is_none());
            assert!(target.stale, "no acquisition before a rebuild");
            target.rebuild_limit = FRAME_WAIT_TIMEOUT;
            present_some(ctx, target);
            ctx.retire_fence(fence);
            ctx.destroy_texture(beside);
        });
    }

    /// The wait taken up again covers what was submitted since.
    #[test]
    fn a_wait_taken_up_again_is_for_later_frames_too() {
        with_slow_frames(|ctx, target, layers| {
            target.acquire(ctx).expect("acquire");
            draw_heavy(ctx, target, layers);
            timed_out(target.settle(ctx, Duration::ZERO));
            target.present(ctx).expect("present");
            target.acquire(ctx).expect("acquire");
            draw_heavy(ctx, target, layers * 2);
            target.settle(ctx, FRAME_WAIT_TIMEOUT).expect("settle");
            let done = target.completed_serial(ctx).expect("completed");
            assert_eq!(done, target.last_serial());
            target.present(ctx).expect("present");
        });
    }
}

#[cfg(test)]
mod pre_rotation_tests {
    use super::*;
    use emblema_core::{Canvas, Color, GradientStop, Layer, Paint, Recording, Rect, Vec2};

    const TURNS: [vk::SurfaceTransformFlagsKHR; 3] = [
        vk::SurfaceTransformFlagsKHR::ROTATE_90,
        vk::SurfaceTransformFlagsKHR::ROTATE_180,
        vk::SurfaceTransformFlagsKHR::ROTATE_270,
    ];

    #[test]
    fn a_turned_surface_is_given_its_transform_only_when_asked() {
        let identity = vk::SurfaceTransformFlagsKHR::IDENTITY;
        for turn in TURNS {
            let capabilities = vk::SurfaceCapabilitiesKHR {
                supported_transforms: identity | turn,
                current_transform: turn,
                current_extent: vk::Extent2D {
                    width: 2000,
                    height: 1200,
                },
                ..Default::default()
            };
            assert_eq!(choose_transform(&capabilities, false), identity);
            assert_eq!(choose_transform(&capabilities, true), turn);
            // Made with the surface's transform, a suboptimal report has no
            // deliberate difference to explain it, and rebuilds: the display
            // has turned again, or been resized.
            let surface = Extent2D::new(2000, 1200);
            assert!(!only_the_chosen_transform_differs(
                &capabilities,
                surface,
                turn,
                true
            ));
            // And one made upright before the caller asked is rebuilt too.
            assert!(!only_the_chosen_transform_differs(
                &capabilities,
                surface,
                identity,
                true
            ));
        }
        // Not turned: nothing changes for asking.
        let upright = vk::SurfaceCapabilitiesKHR {
            supported_transforms: identity,
            current_transform: identity,
            ..Default::default()
        };
        assert_eq!(choose_transform(&upright, true), identity);
        // Mirrored is not a turn, and a turn the surface does not offer
        // cannot be asked for.
        let mirrored = vk::SurfaceCapabilitiesKHR {
            supported_transforms: identity | vk::SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR,
            current_transform: vk::SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR,
            ..Default::default()
        };
        assert_eq!(choose_transform(&mirrored, true), identity);
        let unoffered = vk::SurfaceCapabilitiesKHR {
            supported_transforms: identity,
            current_transform: vk::SurfaceTransformFlagsKHR::ROTATE_90,
            ..Default::default()
        };
        assert_eq!(choose_transform(&unoffered, true), identity);
    }

    #[test]
    fn a_quarter_turn_exchanges_the_sides_and_maps_corner_to_corner() {
        let surface = Extent2D::new(2000, 1200);
        let across = Extent2D::new(1200, 2000);
        let quarter = vk::SurfaceTransformFlagsKHR::ROTATE_90;
        let half = vk::SurfaceTransformFlagsKHR::ROTATE_180;
        let three = vk::SurfaceTransformFlagsKHR::ROTATE_270;
        assert_eq!(rotated_extent(surface, quarter), across);
        assert_eq!(rotated_extent(surface, three), across);
        assert_eq!(rotated_extent(surface, half), surface);
        assert_eq!(
            rotated_extent(surface, vk::SurfaceTransformFlagsKHR::IDENTITY),
            surface
        );

        let at = |turn, image, x: f32, y: f32| {
            let p = pre_rotation(turn, image).project_point2(Vec2::new(x, y));
            (p.x, p.y)
        };
        // The surface's top left, top right and bottom left, in the image.
        assert_eq!(at(quarter, across, 0.0, 0.0), (1200.0, 0.0));
        assert_eq!(at(quarter, across, 2000.0, 0.0), (1200.0, 2000.0));
        assert_eq!(at(quarter, across, 0.0, 1200.0), (0.0, 0.0));
        assert_eq!(at(three, across, 0.0, 0.0), (0.0, 2000.0));
        assert_eq!(at(three, across, 2000.0, 0.0), (0.0, 0.0));
        assert_eq!(at(three, across, 0.0, 1200.0), (1200.0, 2000.0));
        assert_eq!(at(half, surface, 0.0, 0.0), (2000.0, 1200.0));
        assert_eq!(at(half, surface, 2000.0, 1200.0), (0.0, 0.0));
        assert_eq!(
            pre_rotation(vk::SurfaceTransformFlagsKHR::IDENTITY, surface),
            emblema_core::Transform2D::IDENTITY
        );
    }

    #[test]
    fn a_swapchain_for_a_turned_surface_has_the_panels_size() {
        let quarter = vk::SurfaceTransformFlagsKHR::ROTATE_90;
        let identity = vk::SurfaceTransformFlagsKHR::IDENTITY;
        let turned = |max: (u32, u32)| vk::SurfaceCapabilitiesKHR {
            supported_transforms: identity | quarter,
            current_transform: quarter,
            current_extent: vk::Extent2D {
                width: 2000,
                height: 1200,
            },
            min_image_extent: vk::Extent2D {
                width: 1,
                height: 1,
            },
            max_image_extent: vk::Extent2D {
                width: max.0,
                height: max.1,
            },
            ..Default::default()
        };
        let seen = Extent2D::new(2000, 1200);
        let asked = Extent2D::new(640, 480);
        let roomy = turned((4096, 4096));
        assert_eq!(geometry(&roomy, asked, false), (seen, seen, identity));
        assert_eq!(
            geometry(&roomy, asked, true),
            (seen, Extent2D::new(1200, 2000), quarter)
        );
        // A surface that takes images of its own size and no other is left
        // to the compositor, not asked for a size it refuses.
        assert_eq!(
            geometry(&turned((2000, 1200)), asked, true),
            (seen, seen, identity)
        );
    }

    /// A frame of the kinds of thing an interface has, laid out in `surface`
    /// and drawn through `first`.
    fn frame(image: Extent2D, surface: Extent2D, first: emblema_core::Transform2D) -> Recording {
        let (w, h) = (surface.width as f32, surface.height as f32);
        let mut canvas = Canvas::new(image);
        canvas.clear(Color::srgb(0.93, 0.94, 0.96, 1.0));
        canvas.concat(first);
        canvas
            .draw_rect(
                Rect::new(0.0, 0.0, w, 40.0),
                &Paint::linear_gradient(
                    Vec2::new(0.0, 0.0),
                    Vec2::new(w, 40.0),
                    vec![
                        GradientStop::new(Color::srgb(0.1, 0.2, 0.6, 1.0), 0.0),
                        GradientStop::new(Color::srgb(0.6, 0.2, 0.5, 1.0), 1.0),
                    ],
                ),
            )
            .expect("a header");
        canvas.save();
        canvas
            .clip_rect(Rect::new(12.0, 52.0, w - 12.0, h - 12.0))
            .expect("a clip");
        canvas.save_layer_bounds(
            Layer::opacity(0.4).with_blur(5.0),
            Rect::new(20.0, 60.0, w - 20.0, 130.0),
        );
        canvas
            .draw_rrect(
                Rect::new(30.0, 70.0, w - 30.0, 120.0),
                10.0,
                &Paint::fill(Color::srgb(0.0, 0.0, 0.0, 1.0)),
            )
            .expect("a shadow");
        canvas.restore();
        canvas
            .draw_rrect(
                Rect::new(30.0, 66.0, w - 30.0, 116.0),
                10.0,
                &Paint::fill(Color::srgb(1.0, 1.0, 1.0, 1.0)),
            )
            .expect("a card");
        canvas
            .draw_circle(
                Vec2::new(56.0, 91.0),
                16.0,
                &Paint::fill(Color::srgb(0.95, 0.55, 0.2, 1.0)),
            )
            .expect("a badge");
        canvas
            .draw_rect(
                Rect::new(84.0, 85.0, w - 44.0, 97.0),
                &Paint::fill(Color::srgb(0.3, 0.6, 0.95, 0.8)).with_anti_alias(false),
            )
            .expect("a bar");
        canvas.restore();
        canvas.finish()
    }

    /// The frame drawn turned is the upright frame turned: the route
    /// [`SwapchainTarget::set_pre_rotation`] asks of a caller draws the
    /// picture the compositor would otherwise have turned.
    ///
    /// The gradient is compared by the means of 8x8 blocks: its dither is
    /// laid by the image's pixels, which a turn moves, so single pixels
    /// differ by up to four levels while a block's mean holds to a fifth of
    /// one, and a gradient displaced by a pixel would move it by more than
    /// a half. Everything else, the blurred layer and the antialiased edges
    /// included, came out the same to the bit on RADV and on lavapipe, and
    /// is held to one level for a driver that rounds otherwise.
    ///
    /// The turn that draws the frame is the one that finds its pixels here,
    /// so this does not tell a quarter turn from three: the corners above
    /// do.
    #[test]
    fn a_frame_drawn_turned_is_the_upright_frame_turned() {
        use emblema_hal::PixelFormat;
        use emblema_hal_vulkan::{DevicePreference, VulkanHal};
        let Ok(mut ctx) = VulkanContext::new(DevicePreference::Auto) else {
            eprintln!("no Vulkan device; not run");
            return;
        };
        let surface = Extent2D::new(200, 144);
        let upright = emblema_core::render_offscreen_into::<VulkanHal>(
            &mut ctx,
            &frame(surface, surface, emblema_core::Transform2D::IDENTITY),
            &[],
            PixelFormat::Rgba8Unorm,
        )
        .expect("the upright frame");
        for turn in TURNS {
            let image = rotated_extent(surface, turn);
            let first = pre_rotation(turn, image);
            let turned = emblema_core::render_offscreen_into::<VulkanHal>(
                &mut ctx,
                &frame(image, surface, first),
                &[],
                PixelFormat::Rgba8Unorm,
            )
            .expect("the turned frame");
            let mut worst = 0u8;
            let mut differing = 0usize;
            // Sums over the header's 8x8 blocks, a channel each, both ways.
            let blocks = (surface.width as usize / 8) * 5;
            let mut sums = vec![[0i32; 2]; blocks * 4];
            for y in 0..surface.height {
                for x in 0..surface.width {
                    // The center of the surface's pixel, in the image.
                    let p = first.project_point2(Vec2::new(x as f32 + 0.5, y as f32 + 0.5));
                    let (ix, iy) = (p.x.floor() as u32, p.y.floor() as u32);
                    let a = (y * surface.width + x) as usize * 4;
                    let b = (iy * image.width + ix) as usize * 4;
                    for c in 0..4 {
                        let d = upright[a + c].abs_diff(turned[b + c]);
                        // The header is the gradient, to row 40.
                        if y < 40 {
                            let block =
                                (y as usize / 8) * (surface.width as usize / 8) + x as usize / 8;
                            sums[block * 4 + c][0] += i32::from(upright[a + c]);
                            sums[block * 4 + c][1] += i32::from(turned[b + c]);
                        } else {
                            worst = worst.max(d);
                        }
                        differing += usize::from(d > 0);
                    }
                }
            }
            let dithered = sums
                .iter()
                .map(|s| (s[0] - s[1]).abs() as f32 / 64.0)
                .fold(0.0f32, f32::max);
            eprintln!("{turn:?}: worst {worst}, gradient blocks {dithered:.2}, {differing} differ");
            assert!(worst <= 1, "{turn:?}: a channel differs by {worst}");
            assert!(
                dithered <= 0.5,
                "{turn:?}: a gradient block is {dithered} off"
            );
        }
    }
}
