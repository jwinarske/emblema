//! Direct scanout: rendering straight to a display with no compositor.

use crate::output::{CommitRequest, DmaBufPlanes, FbHandle, OutputEvent, ScanoutOutput};
use emblema_hal::{
    Error, Extent2D, Hal, HalContext, HalFence, PixelFormat, Result, FRAME_WAIT_TIMEOUT,
};
pub use emblema_present::FrameSerial;
use emblema_present::{completed_through, negotiate, BufferAges, PresentTarget, PREFERRED_FORMATS};
use std::collections::VecDeque;

/// How many buffers the ring holds by default.
///
/// Two is enough to avoid tearing but leaves the GPU idle while a frame is on
/// screen. Three lets rendering start on the next frame immediately, at the
/// cost of one more buffer and one frame of latency.
pub const DEFAULT_RING_DEPTH: usize = 3;

/// What a call says that finds [`OutputEvent::Reconfigured`].
const OUTPUT_RECONFIGURED: &str =
    "output reconfigured; rebuild the ring, or with a frame in line make the target again";

/// One buffer in the ring, and what is currently true of it.
struct Slot<H: Hal> {
    texture: H::Texture,
    fb: FbHandle,
    /// The GBM allocation this slot's texture and framebuffer both refer to,
    /// where the ring was built that way.
    ///
    /// Owned by the slot because it owns the memory: the texture holds an
    /// imported view of it and the framebuffer holds another, and dropping
    /// this while either is alive is the one way to use the GBM path wrongly.
    /// `release` destroys both of those before the slot goes, so the order is
    /// right by construction rather than by a comment.
    #[cfg(feature = "gbm")]
    _gbm: Option<crate::gbm::Allocated>,
    /// Set while this buffer has been committed but not yet replaced on screen.
    ///
    /// The ring must never hand back a buffer in this state: the display is
    /// still reading it, and drawing into it produces tearing or worse.
    on_screen: bool,
    /// The submissions into this buffer that have not been retired.
    submissions: Submissions<H::Fence>,
    /// Layer targets the submissions above composited into this buffer.
    ///
    /// They cannot travel with a fence, which is handed to a display commit
    /// and so has to stay sendable while a texture tracks its own image layout.
    /// Released when the slot comes free, which is after either every fence
    /// has signaled or the kernel has flipped a commit it gated on the last --
    /// so in both paths the submissions that sampled them have finished.
    ///
    /// Layer targets and baked gradients this frame owns, freed when its
    /// work is done. What each one was stops mattering once the submission
    /// is made; when it is safe to free is the same answer for all of them.
    retained: Vec<H::Texture>,
}

/// The submissions into one buffer that have not been retired, each with
/// its serial.
///
/// Generic over the fence so the bookkeeping can be tested without a device:
/// which serial goes with which fence is what [`DrmScanoutTarget::completed_serial`]
/// answers from, and a serial paired with the wrong fence would say a frame
/// had finished while it was still drawing.
struct Submissions<F> {
    /// The submission that last rendered into the buffer.
    ///
    /// Taken out for a commit, which hands it to the display, and put back
    /// after: see [`Self::take_latest`].
    latest: Option<F>,
    /// The serial of `latest`, kept here rather than beside it because the
    /// fence leaves for a commit and comes back. Meaningless while `latest`
    /// is `None`.
    latest_serial: u64,
    /// Earlier submissions into the buffer that a later one replaced before
    /// the frame was shown, as drawing a frame again after a failed present
    /// replaces it.
    ///
    /// Kept because replacing a fence does not finish its work: the GPU may
    /// still be drawing it, and what it holds is released only by retiring
    /// it. They are waited on and retired wherever `latest` is. The commit
    /// carries `latest` alone, which is enough for the display: a queue runs
    /// its submissions in order, so the last one into the buffer is the one
    /// that completes it.
    superseded: Vec<(u64, F)>,
}

impl<F> Submissions<F> {
    const fn new() -> Self {
        Self {
            latest: None,
            latest_serial: 0,
            superseded: Vec::new(),
        }
    }

    /// Every one, oldest first.
    fn fences(&self) -> impl Iterator<Item = &F> {
        self.serial_fences().map(|(_, fence)| fence)
    }

    /// The same, each with its serial.
    fn serial_fences(&self) -> impl Iterator<Item = (u64, &F)> {
        self.superseded
            .iter()
            .map(|(serial, fence)| (*serial, fence))
            .chain(
                self.latest
                    .as_ref()
                    .map(|fence| (self.latest_serial, fence)),
            )
    }

    /// Take every one out, each with its serial, to be retired.
    fn take_all(&mut self) -> Vec<(u64, F)> {
        let mut all = std::mem::take(&mut self.superseded);
        all.extend(self.latest.take().map(|fence| (self.latest_serial, fence)));
        all
    }

    /// Make `fence`, submission `serial`, the one that completes the buffer,
    /// keeping the one it replaces until it can be retired.
    fn replace(&mut self, serial: u64, fence: F) {
        if let Some(earlier) = self.latest.replace(fence) {
            self.superseded.push((self.latest_serial, earlier));
        }
        self.latest_serial = serial;
    }

    /// Take the latest out for a commit. Put it back with
    /// [`Self::restore_latest`], which keeps its serial: the serial never
    /// leaves.
    fn take_latest(&mut self) -> Option<F> {
        self.latest.take()
    }

    /// Put back what [`Self::take_latest`] took.
    fn restore_latest(&mut self, fence: Option<F>) {
        self.latest = fence;
    }

    /// Take out the superseded submissions `done` says have finished, and the
    /// latest too if every one has. Returns those, and whether every one has.
    fn take_finished(&mut self, mut done: impl FnMut(&F) -> bool) -> (Vec<F>, bool) {
        let (finished, pending): (Vec<_>, Vec<_>) = std::mem::take(&mut self.superseded)
            .into_iter()
            .partition(|(_, fence)| done(fence));
        self.superseded = pending;
        let mut finished: Vec<F> = finished.into_iter().map(|(_, fence)| fence).collect();
        let all = self.superseded.is_empty() && self.latest.as_ref().is_none_or(&mut done);
        if all {
            finished.extend(self.latest.take());
        }
        (finished, all)
    }
}

/// A buffer of a ring that [`DrmScanoutTarget::recover`] replaced, kept
/// because the display may still be showing it.
///
/// Only its framebuffer and, on the GBM path, its allocation: the texture
/// was the lost device's and is destroyed at the recovery. The framebuffer
/// holds the memory for the display on its own, so the last good frame stays
/// on screen through the reset rather than the plane going dark, until a
/// flip to a buffer of the new ring replaces it.
struct Held {
    fb: FbHandle,
    #[cfg(feature = "gbm")]
    _gbm: Option<crate::gbm::Allocated>,
}

/// What a GBM-allocated ring needs to allocate again.
///
/// Separate from the target's other fields so that the whole GBM path is one
/// `Option`: either this target allocates through GBM and has it, or it does
/// not and the ordinary `build_ring` applies.
#[cfg(feature = "gbm")]
struct GbmRing {
    allocator: crate::gbm::GbmAllocator,
    /// The format negotiated once, at `with_gbm`.
    fourcc: emblema_hal::Fourcc,
}

/// A presentation target that scans out directly to a display.
///
/// The frame loop is the same as every other target — acquire, render, present
/// — but the pacing is different in kind. A window's swapchain decides when a
/// slot is free; here the display does, by telling us a flip completed. Waiting
/// on that is what keeps the loop at the panel's refresh rate without a timer.
pub struct DrmScanoutTarget<H: Hal, O: ScanoutOutput> {
    output: O,
    slots: Vec<Slot<H>>,
    /// Which slot the caller is currently drawing into.
    acquired: Option<usize>,
    /// What each slot's buffer holds; see [`PresentTarget::buffer_age`].
    ages: BufferAges,
    format: PixelFormat,
    /// The format code negotiated when the target was built, which each
    /// buffer is given to the display under. The renderer's export names the
    /// one its pixel format has, `AR24` for `XR24` too, and a plane that takes
    /// only the opaque code refuses that.
    fourcc: emblema_hal::Fourcc,
    /// The layout negotiated when the target was built, which a resize builds
    /// the ring at again. Unused by a GBM ring, which asks GBM afresh.
    modifier: emblema_hal::Modifier,
    extent: Extent2D,
    /// Set once the first commit has established the mode.
    mode_set: bool,
    /// The commits waiting for their flips, oldest first: one at the most, or
    /// two with a frame in line.
    ///
    /// A display controller takes one at a time, which is a smaller number
    /// than the ring depth and a different thing from it: the ring bounds
    /// buffers in flight so the renderer can work ahead, and this bounds
    /// commits so the kernel does not refuse one.
    flips_pending: VecDeque<FbHandle>,
    /// Whether a second commit may wait behind the first; see
    /// [`Self::set_frame_in_line`].
    frame_in_line: bool,
    /// Whether the pass's buffers are kept; see
    /// [`Self::set_keep_pass_buffers`].
    keep_pass_buffers: bool,
    /// What keeps them, at `extent`, while there is a ring to draw to.
    pass_buffers: Option<emblema_hal::PassBufferHold>,
    /// Commits made without a sync_file attached; see [`Self::cpu_waits`].
    cpu_waits: u64,
    /// What a GBM-allocated ring needs to rebuild itself.
    ///
    /// Kept rather than re-derived, because `reconfigure` has to allocate again
    /// at the new extent and the format was negotiated once at `with_gbm`. The
    /// allocator holds the GBM device; the buffers hold it alive too, so this
    /// is here for rebuilding and not for lifetime.
    #[cfg(feature = "gbm")]
    gbm: Option<GbmRing>,
    /// How long a committed flip may take before the display is called stopped.
    ///
    /// Adjustable because the right answer differs by who is asking. A frame
    /// loop wants the project's standard, which is generous on purpose: a wait
    /// that reaches it has hit a display that stopped rather than a slow frame.
    /// A test that deliberately never flips wants to find that out quickly, and
    /// would otherwise spend the whole timeout proving something it arranged.
    flip_timeout: std::time::Duration,
    /// Buffers of the ring a recovery replaced that the display may still be
    /// showing, released at the first flip that shows something else.
    held: Vec<Held>,
    /// How many buffers the ring holds, kept so that a ring rebuilt after
    /// one that failed part-way is as deep as the one it replaces.
    depth: usize,
    /// The context's recovery count when the ring was made. A different
    /// count now means the ring is from a device since replaced.
    made_at: u64,
    /// The serial of the latest submission recorded; see [`FrameSerial`].
    last_serial: u64,
    /// The oldest serial a rebuild or a release retired without knowing it
    /// had finished, as when its wait ran out; see [`retire_waited`].
    ///
    /// Nothing can ask that submission again, so what has finished is said
    /// to stop short of it until a recovery replaces the device it ran on.
    retired_unfinished: Option<u64>,
}

impl<H: Hal, O: ScanoutOutput> DrmScanoutTarget<H, O>
where
    H::Context: HalContext<Hal = H>,
{
    /// Build a scanout target, negotiating a shared format with the display.
    pub fn new(ctx: &mut H::Context, output: O, depth: usize) -> Result<Self> {
        let capabilities = ctx.capabilities();
        if !capabilities.dma_buf.can_allocate_scanout() {
            // The other path is GBM-allocated buffers imported into the
            // renderer. Reporting which one applies belongs to capabilities, so
            // this refuses rather than silently doing something else.
            return Err(Error::Unsupported(
                "this device cannot allocate its own scanout buffers; use DrmScanoutTarget::with_gbm, behind the `gbm` feature",
            ));
        }
        let render_formats = capabilities.render_formats.clone();
        let chosen = negotiate(
            &render_formats,
            output.supported_formats(),
            PREFERRED_FORMATS,
        )?;
        let format = pixel_format_for(chosen.fourcc)?;
        let extent = output.mode().extent;

        let candidates = [chosen.modifier];
        let mut target = Self {
            output,
            slots: Vec::with_capacity(depth),
            acquired: None,
            ages: BufferAges::default(),
            format,
            fourcc: chosen.fourcc,
            modifier: chosen.modifier,
            extent,
            mode_set: false,
            flips_pending: VecDeque::new(),
            frame_in_line: false,
            keep_pass_buffers: false,
            pass_buffers: None,
            cpu_waits: 0,
            flip_timeout: FRAME_WAIT_TIMEOUT,
            held: Vec::new(),
            depth: depth.max(2),
            made_at: ctx.recoveries(),
            last_serial: 0,
            retired_unfinished: None,
            #[cfg(feature = "gbm")]
            gbm: None,
        };
        if let Err(e) = target.build_ring(ctx, target.depth, &candidates) {
            // What was built before the refusal is given back, so a caller
            // that goes on to the GBM path is not left paying for a ring it
            // cannot use.
            target.release(ctx);
            return Err(e);
        }
        Ok(target)
    }

    /// Build a scanout target whose buffers GBM allocates.
    ///
    /// The path [`Self::new`] refuses into. Where the renderer cannot allocate
    /// its own scanout buffers — no dma-buf export, or no explicit modifiers —
    /// GBM allocates on the display's own device and the renderer imports what
    /// it made. On a split render/display SoC that is the only route to
    /// scanout: the GPU would choose a layout the display controller cannot
    /// accept.
    ///
    /// Usable on a device that *can* allocate, too, and not refused there: a
    /// caller comparing the two paths on one machine is exactly who finds out
    /// that one of them is wrong.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] where the output has no DRM device to allocate on
    /// — a stand-in rather than a card — or where the renderer cannot import a
    /// dma-buf, or refuses to draw into one, since then neither path is
    /// available. Otherwise whatever the
    /// allocation, the import or the format negotiation reports.
    #[cfg(feature = "gbm")]
    pub fn with_gbm(ctx: &mut H::Context, output: O, depth: usize) -> Result<Self> {
        if !ctx.capabilities().dma_buf.import {
            return Err(Error::Unsupported(
                "the GBM path needs a renderer that can import a dma-buf",
            ));
        }
        let Some(fd) = output.device_fd() else {
            return Err(Error::Unsupported(
                "this output has no DRM device for GBM to allocate on",
            ));
        };
        let allocator = crate::gbm::GbmAllocator::open(fd)?;

        // The display's own list on both sides of the negotiation. On this path
        // the renderer imposes no format constraint — it imports whatever GBM
        // made rather than allocating to a list of its own — so the only
        // constraints are what the display accepts and what `pixel_format_for`
        // can name. Negotiating the display against itself picks the preferred
        // format among those it offers, which is the whole question here.
        let formats = output.supported_formats().to_vec();
        let chosen = negotiate(&formats, &formats, PREFERRED_FORMATS)?;
        let format = pixel_format_for(chosen.fourcc)?;
        let extent = output.mode().extent;

        let mut target = Self {
            output,
            slots: Vec::with_capacity(depth),
            acquired: None,
            ages: BufferAges::default(),
            format,
            fourcc: chosen.fourcc,
            modifier: chosen.modifier,
            extent,
            mode_set: false,
            flips_pending: VecDeque::new(),
            frame_in_line: false,
            keep_pass_buffers: false,
            pass_buffers: None,
            cpu_waits: 0,
            flip_timeout: FRAME_WAIT_TIMEOUT,
            held: Vec::new(),
            depth: depth.max(2),
            made_at: ctx.recoveries(),
            last_serial: 0,
            retired_unfinished: None,
            gbm: Some(GbmRing {
                allocator,
                fourcc: chosen.fourcc,
            }),
        };
        if let Err(e) = target.build_ring_from_gbm(ctx, target.depth) {
            target.release(ctx);
            return Err(e);
        }
        Ok(target)
    }

    /// Buffers in the ring.
    pub fn ring_depth(&self) -> usize {
        self.slots.len()
    }

    /// How many commits went out without a sync_file attached.
    ///
    /// Commits the display took: one it refused is not counted, however many
    /// times it was made. The commit that follows a refusal is, where the
    /// frame is presented again as it is: its fence was exported for the
    /// commit that failed and has no second sync_file to give.
    ///
    /// Every one of these is a frame where the CPU waited before committing.
    /// Correct, but a frame of latency each time, and on hardware that should
    /// support fence export it means something is misconfigured rather than
    /// missing.
    pub fn cpu_waits(&self) -> u64 {
        self.cpu_waits
    }

    /// Whether this target's buffers come from GBM rather than the renderer.
    ///
    /// Worth asking because on a device that can allocate its own scanout
    /// buffers the two paths are observationally the same from outside — both
    /// present, both resize — so a target that silently took the wrong one
    /// would look correct. A caller comparing them, or a test asserting which
    /// it got, needs this to be able to tell.
    #[cfg(feature = "gbm")]
    pub fn allocates_through_gbm(&self) -> bool {
        self.gbm.is_some()
    }

    pub fn output(&self) -> &O {
        &self.output
    }

    fn build_ring(
        &mut self,
        ctx: &mut H::Context,
        depth: usize,
        modifiers: &[emblema_hal::Modifier],
    ) -> Result<()> {
        for _ in 0..depth {
            let texture = ctx.create_exportable_texture(self.extent, self.format, modifiers)?;
            let imported = ctx.export_texture(&texture).and_then(|exported| {
                self.output.import_dmabuf(DmaBufPlanes {
                    #[cfg(unix)]
                    planes: exported.planes,
                    fourcc: self.fourcc,
                    modifier: exported.modifier,
                    extent: self.extent,
                })
            });
            let fb = match imported {
                Ok(fb) => fb,
                Err(e) => {
                    ctx.destroy_texture(texture);
                    return Err(e);
                }
            };
            self.slots.push(Slot {
                texture,
                fb,
                on_screen: false,
                submissions: Submissions::new(),
                retained: Vec::new(),
                #[cfg(feature = "gbm")]
                _gbm: None,
            });
        }
        Ok(())
    }

    /// Allocate the ring through GBM and hand each buffer to both sides.
    ///
    /// Two descriptors per buffer, because ownership of one transfers to
    /// whoever imports it and `gbm_bo_get_fd` hands out a new one per call. The
    /// modifier is taken from what came back rather than what was asked for: a
    /// driver may answer a constrained request with a layout outside the list,
    /// and the display has to be told what it actually got.
    #[cfg(feature = "gbm")]
    fn build_ring_from_gbm(&mut self, ctx: &mut H::Context, depth: usize) -> Result<()> {
        let modifiers: Vec<emblema_hal::Modifier> = self
            .output
            .supported_formats()
            .iter()
            .filter(|set| {
                self.gbm
                    .as_ref()
                    .is_some_and(|ring| set.fourcc == ring.fourcc)
            })
            .flat_map(|set| set.modifiers.iter().copied())
            .collect();

        for _ in 0..depth {
            let Some(ring) = self.gbm.as_ref() else {
                return Err(Error::Unsupported("this target was not built through GBM"));
            };
            let mut allocated = ring
                .allocator
                .allocate(self.extent, ring.fourcc, &modifiers)?;
            let texture = match ctx.import_texture(allocated.describe()?, self.extent, self.format)
            {
                Ok(texture) => texture,
                Err(refused) if allocated.modifier().is_linear() => {
                    // A renderer may need more of a linear buffer than its
                    // rows: v3dv asks 64 bytes past the last for its texture
                    // unit's readahead on any image it may copy from, and
                    // refuses a dma-buf smaller than that. A display whose
                    // mode is a whole number of pages, as the Pi 4's 800x480
                    // DSI panel is, gets a GBM buffer of exactly its rows.
                    // One more row covers it; the display is still given the
                    // mode's height, so the row is never shown. Linear only:
                    // a tiled layout may depend on the height it was made
                    // for.
                    let taller = Extent2D {
                        width: self.extent.width,
                        height: self.extent.height + 1,
                    };
                    allocated = ring.allocator.allocate(taller, ring.fourcc, &modifiers)?;
                    if !allocated.modifier().is_linear() {
                        return Err(refused);
                    }
                    ctx.import_texture(allocated.describe()?, self.extent, self.format)?
                }
                Err(refused) => return Err(refused),
            };
            let imported = allocated.describe().and_then(|for_display| {
                self.output.import_dmabuf(DmaBufPlanes {
                    planes: for_display.planes,
                    fourcc: for_display.fourcc,
                    modifier: for_display.modifier,
                    extent: self.extent,
                })
            });
            let fb = match imported {
                Ok(fb) => fb,
                Err(e) => {
                    ctx.destroy_texture(texture);
                    return Err(e);
                }
            };
            self.slots.push(Slot {
                texture,
                fb,
                on_screen: false,
                submissions: Submissions::new(),
                retained: Vec::new(),
                _gbm: Some(allocated),
            });
        }
        Ok(())
    }

    /// Absorb whatever the display has told us since last time.
    fn drain_events(&mut self, events: Vec<OutputEvent>) -> bool {
        let mut reconfigured = false;
        for event in events {
            match event {
                OutputEvent::FlipComplete { fb } => {
                    // The buffer that was on screen before this one is now
                    // free. Marking only the one that just landed would leak
                    // the ring: nothing would ever be released. One committed
                    // after it is still to be shown, and stays.
                    match self.flips_pending.iter().position(|p| *p == fb) {
                        Some(at) => drop(self.flips_pending.drain(..=at)),
                        // An output that takes several says which landed, and
                        // a flip of none of these frees none. One that takes
                        // one can only mean that one, whatever it calls it.
                        None if self.output.commits_ahead() > 1 => {}
                        None => self.flips_pending.clear(),
                    }
                    let pending = &self.flips_pending;
                    for slot in &mut self.slots {
                        if slot.fb != fb && !pending.contains(&slot.fb) {
                            slot.on_screen = false;
                        }
                    }
                    // A buffer kept through a recovery goes once the display
                    // shows another; the one it shows now, if it is one of
                    // them, stays until the next flip.
                    let output = &mut self.output;
                    self.held.retain(|held| {
                        let showing = held.fb == fb || pending.contains(&held.fb);
                        if !showing {
                            output.release_framebuffer(held.fb);
                        }
                        showing
                    });
                }
                OutputEvent::Reconfigured => reconfigured = true,
            }
        }
        reconfigured
    }

    /// How many commits may wait for their flips: one, or two with
    /// [`Self::set_frame_in_line`] on.
    fn commits_allowed(&self) -> usize {
        1 + usize::from(self.frame_in_line)
    }

    /// Block until the display can be given another commit.
    ///
    /// Returns immediately where none is outstanding, which is every frame on a
    /// target whose display keeps up.
    fn await_pending_flip(&mut self) -> Result<()> {
        let allowed = self.commits_allowed();
        if self.flips_pending.len() < allowed {
            return Ok(());
        }
        // Polled once per frame, so the wait wakes with the display rather
        // than on a timer of its own.
        let budget = self.output.mode().frame_nanos().max(1);
        // Given up on at the point [`Self::set_flip_timeout`] describes.
        let deadline = std::time::Instant::now() + self.flip_timeout;
        while self.flips_pending.len() >= allowed {
            let events = self.output.wait_for_event(budget)?;
            let reconfigured = self.drain_events(events);
            if reconfigured {
                return Err(Error::Unsupported(OUTPUT_RECONFIGURED));
            }

            if self.flips_pending.len() >= allowed && std::time::Instant::now() >= deadline {
                // The display has stopped. Blocking forever would hide that,
                // and committing anyway would be refused.
                return Err(Error::Timeout {
                    what: "a committed flip to reach the display",
                });
            }
        }
        Ok(())
    }

    /// Index of a slot that is neither on screen nor still being rendered into.
    fn free_slot(&mut self, ctx: &mut H::Context) -> Result<Option<usize>> {
        for i in 0..self.slots.len() {
            if self.slots[i].on_screen {
                continue;
            }
            // A slot whose previous submission has not completed is not free
            // either: drawing into it would race the GPU still reading it.
            let mut finished = true;
            for fence in self.slots[i].submissions.fences() {
                match noticed(ctx, self.made_at, fence.is_signaled()) {
                    Ok(true) => {}
                    // A lost device is the one answer that never becomes a
                    // free slot by waiting, so it is said at once.
                    Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                    _ => {
                        finished = false;
                        break;
                    }
                }
            }
            if !finished {
                continue;
            }
            for (_, fence) in self.slots[i].submissions.take_all() {
                ctx.retire_fence(fence);
            }
            for layer in std::mem::take(&mut self.slots[i].retained) {
                ctx.destroy_texture(layer);
            }
            return Ok(Some(i));
        }
        Ok(None)
    }

    /// Retire what has finished of the frame still acquired, which a frame
    /// drawn again leaves behind it.
    ///
    /// Each drawing after a present that failed adds a fence and its layers
    /// to the slot, and nothing else releases them until the frame has been
    /// shown and replaced. A display that refuses for as long as it has lost
    /// its master would otherwise have the slot holding one drawing's worth
    /// for every frame the caller tried in that time. Called where the caller
    /// comes back for the frame, so the slot holds what is still in flight
    /// and no more.
    ///
    /// The fence of the latest drawing goes too once it has signaled, and the
    /// commit then carries none, having nothing left to wait for.
    fn settle(&mut self, ctx: &mut H::Context, index: usize) {
        let made_at = self.made_at;
        let slot = &mut self.slots[index];
        // Anything but a plain yes keeps the fence: a loss is reported by the
        // call that draws or presents next, and retired by the recovery.
        let done =
            |fence: &H::Fence| matches!(noticed(ctx, made_at, fence.is_signaled()), Ok(true));
        let (finished, all) = slot.submissions.take_finished(done);
        for fence in finished {
            ctx.retire_fence(fence);
        }
        // The layers are sampled by every drawing since the slot was taken,
        // and which by which is not kept, so they go when all of those have.
        if all {
            for layer in std::mem::take(&mut slot.retained) {
                ctx.destroy_texture(layer);
            }
        }
    }

    /// A slot that has left the screen but whose rendering is still in flight.
    ///
    /// The distinction matters for what to wait on. A slot held by the display
    /// frees when a flip completes; a slot held by the GPU frees when its fence
    /// signals. Waiting for a display event in the second case waits for
    /// something that is not coming.
    fn slot_awaiting_gpu(&self) -> Option<usize> {
        (0..self.slots.len()).find(|i| {
            !self.slots[*i].on_screen && self.slots[*i].submissions.fences().next().is_some()
        })
    }
}

impl<H: Hal, O: ScanoutOutput> PresentTarget<H> for DrmScanoutTarget<H, O>
where
    H::Context: HalContext<Hal = H>,
{
    fn extent(&self) -> Extent2D {
        self.extent
    }

    fn format(&self) -> PixelFormat {
        self.format
    }

    fn retire_finished_frames(&mut self, ctx: &mut H::Context) -> usize {
        // On the screen or off it, a slot's finished drawings are finished:
        // the display reads the buffer, not what drew it.
        for index in 0..self.slots.len() {
            // Each time, since asking after a frame is what may find the
            // device lost.
            if self.usable(ctx).is_err() {
                return 0;
            }
            self.settle(ctx, index);
        }
        if self.usable(ctx).is_err() {
            return 0;
        }
        self.slots
            .iter()
            .map(|slot| slot.submissions.fences().count())
            .sum()
    }

    /// Takes the display's events that have arrived and looks for a slot
    /// that is free of the display and of the GPU, waiting for neither.
    fn try_acquire(&mut self, ctx: &mut H::Context) -> Result<Option<&mut H::Texture>> {
        self.usable(ctx)?;
        if let Some(index) = self.acquired {
            // Given out before, so it may have been drawn into since.
            self.ages.forget(index);
            self.settle(ctx, index);
            return Ok(Some(&mut self.slots[index].texture));
        }
        let events = self.output.poll_events();
        if self.drain_events(events) {
            return Err(Error::Unsupported(OUTPUT_RECONFIGURED));
        }
        match self.free_slot(ctx)? {
            Some(index) => {
                self.acquired = Some(index);
                Ok(Some(&mut self.slots[index].texture))
            }
            None => Ok(None),
        }
    }

    fn acquire(&mut self, ctx: &mut H::Context) -> Result<&mut H::Texture> {
        // Nothing drawn on a lost device reaches the display, so the frame is
        // refused before a slot is taken, and the display keeps the last one
        // it was given.
        self.usable(ctx)?;
        if let Some(index) = self.acquired {
            // Given out before, so it may have been drawn into since.
            self.ages.forget(index);
            self.settle(ctx, index);
            return Ok(&mut self.slots[index].texture);
        }

        let budget = self.output.mode().frame_nanos().max(1);
        // One budget for the whole wait, the same one the flip wait uses. A
        // slot that never frees means the display or the GPU has stopped, and
        // blocking forever would hide that -- but the bound has to be loose
        // enough that a working display never reaches it, or a stall is
        // reported as a stopped device.
        let deadline = std::time::Instant::now() + self.flip_timeout;

        loop {
            let events = self.output.poll_events();
            if self.drain_events(events) {
                return Err(Error::Unsupported(OUTPUT_RECONFIGURED));
            }
            if let Some(index) = self.free_slot(ctx)? {
                self.acquired = Some(index);
                return Ok(&mut self.slots[index].texture);
            }
            if std::time::Instant::now() >= deadline {
                return Err(Error::Timeout {
                    what: "a frame slot to come free",
                });
            }

            // What to wait on depends on what is holding the slot. A slot the
            // display still owns frees on a flip; one the GPU still owns frees
            // when its fence signals, and waiting for a display event there
            // waits for something that is not coming.
            if let Some(index) = self.slot_awaiting_gpu() {
                // Every submission into the slot, not only the last: a slot
                // is free when all of them have finished, and waiting on one
                // that has would spin here until the deadline.
                for fence in self.slots[index].submissions.fences() {
                    // Bounded by the same deadline rather than by a timeout of
                    // its own, so the whole wait answers to one clock. Waiting
                    // the full five seconds here and then reporting the slot
                    // would blame the display for a GPU that stopped.
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if !noticed(ctx, self.made_at, fence.wait(remaining))? {
                        return Err(Error::Timeout {
                            what: "a fence to signal before its frame slot could be reused",
                        });
                    }
                }
                continue;
            }
            let events = self.output.wait_for_event(budget)?;
            if self.drain_events(events) {
                return Err(Error::Unsupported(OUTPUT_RECONFIGURED));
            }
        }
    }

    /// The kernel and the display only read a buffer, so what a slot holds
    /// is the frame last drawn into it, whichever slot comes free.
    fn buffer_age(&self) -> u32 {
        self.acquired.map_or(0, |index| self.ages.age(index))
    }

    fn present(&mut self, ctx: &mut H::Context) -> Result<()> {
        let Some(index) = self.acquired.take() else {
            return Err(Error::Unsupported("present without a matching acquire"));
        };
        // Until the display has taken it: a failure below leaves the frame
        // acquired and drawn, and never shown.
        self.ages.forget(index);
        // A frame on a device known to be lost is dropped rather than
        // committed, and the display goes on showing the one before. Known:
        // a loss nothing has waited on yet is not, and its frame goes out
        // with its fence, to show whatever the reset left of it.
        if let Err(e) = self.usable(ctx) {
            self.acquired = Some(index);
            return Err(e);
        }

        // Waited for before the fence is taken out of its slot, not after. A
        // failure here leaves the slot holding its fence, so teardown can still
        // wait on it; taking it first and failing afterwards drops it
        // un-retired, and the buffer it was still rendering into gets freed
        // while the GPU is reading it.
        if let Err(e) = self.await_pending_flip() {
            self.acquired = Some(index);
            return Err(e);
        }

        // The fence for this frame's rendering was stored by the caller through
        // `submit`; without one there is nothing to attach and nothing to gate
        // reuse on.
        let fence = self.slots[index].submissions.take_latest();
        // A modeset commit does not carry the fence. Attaching one to a commit
        // that also reconfigures the pipeline is what the virtual KMS driver
        // never completes a flip for, and a modeset happens on the first frame
        // and after a hotplug — so waiting on the CPU there costs one stall in
        // the life of an output and buys a path that demonstrably works.
        //
        // Every other frame hands the fence to the kernel and blocks on
        // nothing, which is what the whole arrangement is for.
        let will_modeset = !self.mode_set;

        // The error is handled after the match rather than inside it, so the
        // fence can be put back: a failure that dropped it would leave teardown
        // with nothing to wait on and a buffer freed while the GPU reads it.
        #[cfg(unix)]
        let mut in_fence_fd = None;
        #[cfg(unix)]
        let mut cpu_waited = false;
        #[cfg(unix)]
        let wait_failed = match &fence {
            Some(f) => {
                let exported = if will_modeset {
                    None
                } else {
                    f.export_sync_file().ok()
                };
                match exported {
                    Some(fd) => {
                        in_fence_fd = Some(fd);
                        None
                    }
                    None => {
                        // Either this commit modesets, or the device cannot
                        // export, or the work already finished so there is
                        // nothing left to wait on. All three mean committing
                        // without a fence, and the count is what says how often
                        // a frame paid for it. Counted once the commit has
                        // gone out: a commit that fails is tried again, and
                        // would count the one frame twice.
                        cpu_waited = true;
                        // A wait that ran out is a failure like any other. It
                        // used to pass for the work having finished, and the
                        // buffer went to the display half drawn.
                        match noticed(ctx, self.made_at, f.wait(FRAME_WAIT_TIMEOUT)) {
                            Ok(true) => None,
                            Ok(false) => Some(Error::Timeout {
                                what: "a frame to finish drawing before its commit",
                            }),
                            Err(e) => Some(e),
                        }
                    }
                }
            }
            None => None,
        };
        #[cfg(unix)]
        if let Some(e) = wait_failed {
            self.slots[index].submissions.restore_latest(fence);
            self.acquired = Some(index);
            return Err(e);
        }

        let request = CommitRequest {
            fb: self.slots[index].fb,
            #[cfg(unix)]
            in_fence_fd,
            allow_modeset: !self.mode_set,
        };
        // A commit the display refuses is the same: the fence goes back and
        // the frame stays acquired. Returning with the fence still a local
        // dropped it, which left the slot looking free while the GPU was
        // drawing into it, teardown with nothing to wait on, and what the
        // fence holds never released. The display took nothing, so the frame
        // can be presented again, or drawn again and then presented.
        if let Err(e) = self.output.commit(request) {
            self.slots[index].submissions.restore_latest(fence);
            self.acquired = Some(index);
            return Err(e);
        }
        #[cfg(unix)]
        if cpu_waited {
            self.cpu_waits += 1;
        }
        self.flips_pending.push_back(self.slots[index].fb);
        self.mode_set = true;
        self.slots[index].on_screen = true;
        self.slots[index].submissions.restore_latest(fence);
        self.ages.presented(index);
        Ok(())
    }

    /// Drive the output at another of its modes, and rebuild the ring for it.
    ///
    /// A scanout buffer's size is the mode's, not the caller's: the plane is
    /// told to read a rectangle the size of the mode, so a framebuffer of any
    /// other size makes the kernel refuse the whole atomic request. This used
    /// to accept any extent, rebuild the ring at it, and leave the mode alone
    /// -- so the call succeeded and the *next* `present` failed with `ENOSPC`,
    /// naming nothing. An extent no mode offers is now refused here, at the
    /// call that asked for it.
    ///
    /// The mode is resolved and switched before anything is released, so a
    /// refusal leaves the target exactly as it was rather than without a ring.
    ///
    /// Making the new ring can still fail, for want of memory or because the
    /// display declines a buffer. By then the old ring is gone, so the target
    /// is left with none, at the new size, and every frame is refused at once.
    /// The frame on the screen is released with it, unlike in a recovery.
    /// Resizing again, to that size or to another, makes the ring at its full
    /// depth, and so does [`DrmScanoutTarget::recover`].
    ///
    /// On a context known to be lost, a resize to another size is refused with
    /// [`Error::DeviceLost`] before anything is touched: recover first.
    fn reconfigure(&mut self, ctx: &mut H::Context, extent: Extent2D) -> Result<()> {
        if extent == self.extent && !self.slots.is_empty() {
            return Ok(());
        }
        // No ring can be made on a lost device, and finding that out below
        // would take the last frame off the screen first.
        if ctx.is_lost() {
            return Err(Error::DeviceLost);
        }
        // The mode it is in where that is the size asked for, which it is when
        // the ring is made again after a failure: another mode of that size
        // may have another refresh rate.
        let current = self.output.mode();
        let wanted = std::iter::once(current)
            .chain(self.output.modes())
            .find(|mode| mode.extent == extent)
            .ok_or(Error::Unsupported(
                "no mode at that size; an output can only be resized to a mode it offers",
            ))?;
        // Not for the mode it is in: there is nothing to switch, and an output
        // may be in one that it does not list, and so refuse it.
        if wanted != current {
            self.output.set_mode(wanted)?;
        }

        // Everything is rebuilt: a new mode means new buffer dimensions, and a
        // framebuffer built for the old one cannot be scanned out.
        self.release(ctx);
        self.extent = extent;
        self.mode_set = false;
        self.rebuild_ring(ctx)
    }

    fn destroy(mut self, ctx: &mut H::Context) {
        self.release(ctx);
    }
}

impl<H: Hal, O: ScanoutOutput> DrmScanoutTarget<H, O>
where
    H::Context: HalContext<Hal = H>,
{
    fn release(&mut self, ctx: &mut H::Context) {
        for mut slot in self.slots.drain(..) {
            // Waiting first: the display may still be reading a buffer, and
            // releasing a framebuffer out from under a live scanout is the
            // failure that shows up as a screen full of garbage.
            retire_waited(
                ctx,
                slot.submissions.take_all(),
                &mut self.retired_unfinished,
            );
            for layer in std::mem::take(&mut slot.retained) {
                ctx.destroy_texture(layer);
            }
            self.output.release_framebuffer(slot.fb);
            ctx.destroy_texture(slot.texture);
        }
        for held in self.held.drain(..) {
            self.output.release_framebuffer(held.fb);
        }
        // `flips_pending` stays: the output still reports each one, landed or
        // dropped with its framebuffer, and until then its place is taken.
        self.acquired = None;
        self.pass_buffers = None;
        self.ages.reset();
    }

    /// Build the ring again on a context's new device, after
    /// [`HalContext::recover`], and keep the display showing the last frame
    /// it was given until a new one replaces it.
    ///
    /// The ring's buffers were made on the lost device, and the target
    /// refuses every frame afterwards with [`Error::DeviceLost`], though the
    /// context is no longer lost, until this has made them again. This destroys
    /// them, through the lost device, and makes as many again on the new one,
    /// at the same size, format and layout. The output is not touched: its
    /// mode stays set, and the next frame is an ordinary flip, unless a resize
    /// before this had yet to show a frame in its new mode.
    ///
    /// The buffer the display is showing is the exception. Its framebuffer is
    /// kept, holding its memory for the display alone, so the screen keeps
    /// the last good frame through the reset rather than going dark, and is
    /// released at the first flip to a buffer of the new ring. A frame the
    /// display was handed before the loss but had not flipped to is kept the
    /// same way. What it shows is whatever the GPU had drawn of it when the
    /// reset came, which the display's fence wait cannot undo.
    ///
    /// Call it once the context has recovered, and before the next acquire.
    ///
    /// # Errors
    ///
    /// [`Error::DeviceLost`] if the context is still lost: recover it first.
    /// Whatever making the ring reports otherwise, which leaves the target
    /// with no ring and the last frame still held. A frame is refused until
    /// recovering again or a resize succeeds, at the depth the ring had; a
    /// resize and destroying the target release what is held.
    pub fn recover(&mut self, ctx: &mut H::Context) -> Result<()> {
        if ctx.is_lost() {
            return Err(Error::DeviceLost);
        }
        for mut slot in self.slots.drain(..) {
            // The lost device was waited idle when it was marked lost, so
            // this does not block. A target recovered on a context that never
            // was lost still has its frames in flight, and waits for them as
            // a release does.
            retire_waited(
                ctx,
                slot.submissions.take_all(),
                &mut self.retired_unfinished,
            );
            for layer in std::mem::take(&mut slot.retained) {
                ctx.destroy_texture(layer);
            }
            ctx.destroy_texture(slot.texture);
            if slot.on_screen {
                self.held.push(Held {
                    fb: slot.fb,
                    #[cfg(feature = "gbm")]
                    _gbm: slot._gbm,
                });
            } else {
                self.output.release_framebuffer(slot.fb);
            }
        }
        self.acquired = None;
        self.pass_buffers = None;
        self.ages.reset();
        self.rebuild_ring(ctx)
    }

    /// Make the ring again at the depth it had, once its slots are gone.
    ///
    /// All of it or none: a build that fails part-way gives back what it
    /// made. A shorter ring left in place would pass for a whole one, and one
    /// too short waits for a slot that never comes free.
    fn rebuild_ring(&mut self, ctx: &mut H::Context) -> Result<()> {
        // A submission retired unfinished on a device since replaced is not
        // running any more: the device it ran on is gone.
        if self.made_at != ctx.recoveries() {
            self.retired_unfinished = None;
        }
        let depth = self.depth;
        // The layout negotiated at the start, not linear: the display and the
        // renderer agreed on it for this format, and neither a new size nor a
        // new device changes that.
        let modifiers = [self.modifier];
        // A GBM ring rebuilds through GBM. The renderer-allocated path would
        // ask a device that cannot allocate scanout buffers to do exactly
        // that.
        #[cfg(feature = "gbm")]
        let built = if self.gbm.is_some() {
            self.build_ring_from_gbm(ctx, depth)
        } else {
            self.build_ring(ctx, depth, &modifiers)
        };
        #[cfg(not(feature = "gbm"))]
        let built = self.build_ring(ctx, depth, &modifiers);
        if let Err(e) = built {
            // Nothing of the part-built ring was submitted to or shown, so
            // there is nothing to wait for; what is held stays held.
            for slot in self.slots.drain(..) {
                self.output.release_framebuffer(slot.fb);
                ctx.destroy_texture(slot.texture);
            }
            return Err(e);
        }
        // Made now, so on the context's device now, whatever it was before.
        self.made_at = ctx.recoveries();
        if self.keep_pass_buffers {
            self.pass_buffers = Some(ctx.hold_pass_buffers(self.extent, self.format()));
        }
        Ok(())
    }

    /// Whether a frame may go through this target now.
    ///
    /// Not on a lost context; not with a ring made on a device a recovery
    /// has since replaced, which [`Self::recover`] makes again; and not with
    /// no ring, which a rebuild that failed leaves -- refused at once, rather
    /// than waited on for a slot that cannot come free.
    fn usable(&self, ctx: &H::Context) -> Result<()> {
        if ctx.is_lost() {
            return Err(Error::DeviceLost);
        }
        // Before the device check: a recovery that failed leaves the ring
        // both empty and from before, and empty is what says what happened.
        if self.slots.is_empty() {
            return Err(Error::Unsupported(
                "this target has no ring, since a rebuild failed; resize it, recover it or destroy it",
            ));
        }
        if self.made_at != ctx.recoveries() {
            return Err(Error::DeviceLost);
        }
        Ok(())
    }

    /// How many framebuffers a [`Self::recover`] kept for the display that
    /// it has not flipped its way past yet.
    pub fn held_framebuffers(&self) -> usize {
        self.held.len()
    }

    /// How long a committed flip may take before the display is called stopped.
    ///
    /// The default is the project's standard frame-loop wait, which is generous
    /// on purpose: reaching it means a display that stopped rather than a slow
    /// frame, and a bound tight enough to trip on a scheduling stall reports a
    /// working display as a hung one. This was eight frame periods -- a hundred
    /// and thirty milliseconds at sixty hertz -- which is inside the range a
    /// loaded machine or a virtual driver reaches while working correctly.
    ///
    /// Worth lowering where a caller would rather find out quickly, and what a
    /// test that arranges a display which never flips uses so that it does not
    /// spend the whole default proving what it set up.
    pub fn set_flip_timeout(&mut self, timeout: std::time::Duration) {
        self.flip_timeout = timeout;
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
    /// lets go of the old size and keeps the new. The context's own way of giving
    /// memory back, `release_pass_buffers` on Vulkan, frees them all the same,
    /// and the next whole frame makes its own. On a backend that keeps no such
    /// buffers this changes nothing.
    pub fn set_keep_pass_buffers(&mut self, ctx: &mut H::Context, on: bool) {
        self.keep_pass_buffers = on;
        // One with no ring holds them once it has been made.
        self.pass_buffers = (on && !self.slots.is_empty())
            .then(|| ctx.hold_pass_buffers(self.extent, self.format()));
    }

    /// Let a second frame wait in line behind the one the display has yet to
    /// flip to. Off by default.
    ///
    /// Off, [`PresentTarget::present`] waits until the frame before has been
    /// flipped to, and a frame that takes longer than the display's period
    /// holds up the next. On, one more may be committed meanwhile, so that
    /// frames which take longer now and then, or a little longer each, are
    /// shown at a steadier rate. The price is delay: a frame waits for the one
    /// ahead of it, so what it shows is later by up to one frame. It suits an
    /// animation, and not what follows a finger or a pointer.
    ///
    /// The ring needs a buffer more: one on the screen, two waiting and one to
    /// draw into is a depth of four. With fewer the acquire waits instead.
    ///
    /// It can be changed between any two frames. Turned off with two waiting,
    /// the next present waits for both. A resize drops a frame still in line, and
    /// the next frames wait until the output has reported it.
    ///
    /// With it on, a call that says the output was reconfigured is answered by
    /// destroying this target and making another, with a new output: the
    /// output may have given up on a frame, and a resize would wait for it.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if `on` and the output takes one commit at a time
    /// ([`ScanoutOutput::commits_ahead`]), as [`crate::KmsOutput`] does: it
    /// hears of a flip only when it is called, too late to give the display
    /// the next frame in time.
    pub fn set_frame_in_line(&mut self, on: bool) -> Result<()> {
        if on && self.output.commits_ahead() < 2 {
            return Err(Error::Unsupported(
                "this output takes one commit at a time, so no frame can wait in line",
            ));
        }
        self.frame_in_line = on;
        Ok(())
    }

    /// Record the fence for the frame currently being rendered.
    ///
    /// Separate from `present` because the caller submits the work and so is
    /// the one holding the fence; the target needs it both to attach to the
    /// commit and to decide when the slot may be reused.
    ///
    /// A frame drawn again, as after a present that failed, is given its new
    /// fence the same way. The one before it is kept and retired with the
    /// slot, so the caller neither waits for the first drawing nor retires
    /// it.
    ///
    /// The fence is the next [`FrameSerial`], which [`Self::last_serial`]
    /// reads. A call that fails records nothing and takes no serial.
    pub fn set_frame_fence(&mut self, fence: H::Fence) -> Result<()> {
        let Some(index) = self.acquired else {
            return Err(Error::Unsupported("no frame is currently acquired"));
        };
        let serial = self.next_serial();
        self.slots[index].submissions.replace(serial, fence);
        self.ages.forget(index);
        Ok(())
    }

    /// Render a recording into the acquired buffer and record its fence.
    ///
    /// The scanout equivalent of submitting a batch and calling
    /// [`Self::set_frame_fence`], and the only way a frame with layers reaches
    /// a display: a recording with layers is several passes, and the one that
    /// composites them is the one that has to land in the scanned-out buffer.
    ///
    /// The layer targets stay with the slot rather than being returned, because
    /// the fence they are tied to is handed on to the commit and the caller
    /// would have nothing left to time their release against.
    ///
    /// The submission is the next [`FrameSerial`], which [`Self::last_serial`]
    /// reads, a frame that draws nothing included: that one is drawn before
    /// this returns, so it has finished at once. A call that fails takes no
    /// serial, and `images` are then the caller's to free as before it.
    pub fn submit_recording(
        &mut self,
        ctx: &mut H::Context,
        recording: &emblema_core::Recording,
        images: &[&H::Texture],
    ) -> Result<()> {
        let Some(index) = self.acquired else {
            return Err(Error::Unsupported("no frame is currently acquired"));
        };
        self.usable(ctx)?;
        // Whichever way it goes: a drawing that fails may have been drawn in
        // part, and the caller is to draw the whole frame then.
        self.ages.forget(index);
        if recording.root().batch.is_empty() {
            // A frame that draws nothing is a clear, short enough to wait for:
            // the commit carries no fence, as a frame the caller rendered and
            // waited for carries none.
            emblema_core::execute::<H>(ctx, &mut self.slots[index].texture, recording, images)?;
            self.next_serial();
            return Ok(());
        }
        let (fence, transient) = emblema_core::execute_deferred::<H>(
            ctx,
            &mut self.slots[index].texture,
            recording,
            images,
        )?;
        // Added to what the slot holds, not put in its place: a frame drawn
        // again after a present that failed still has its first drawing in
        // flight, sampling the layers that one made.
        let serial = self.next_serial();
        self.slots[index].submissions.replace(serial, fence);
        self.slots[index].retained.extend(transient.into_textures());
        Ok(())
    }

    /// Whether the serial queries can answer for this ring on `ctx`.
    ///
    /// Not on a lost context, which a fence's query alone may not show: the
    /// device was waited idle when it was marked lost, so its fences read as
    /// finished. And not with a ring from before a recovery, whose fences are
    /// the old device's. A ring a failed rebuild left empty answers: the
    /// rebuild retired everything first, so everything has finished.
    fn answerable(&self, ctx: &H::Context) -> Result<()> {
        if ctx.is_lost() || (!self.slots.is_empty() && self.made_at != ctx.recoveries()) {
            return Err(Error::DeviceLost);
        }
        Ok(())
    }

    /// Take the next serial, for a submission just recorded.
    fn next_serial(&mut self) -> u64 {
        self.last_serial += 1;
        self.last_serial
    }

    /// The serial of the latest submission recorded, or [`FrameSerial::NONE`]
    /// if there has been none.
    ///
    /// Read right after [`Self::submit_recording`] or
    /// [`Self::set_frame_fence`], it names that submission. To free
    /// something a frame reads, such as an image nothing refers to any more,
    /// tag it with this once the last frame that reads it is submitted, and
    /// free it when [`Self::completed_serial`] reaches the tag.
    ///
    /// When a target goes, so do its serials, and what was tagged against them
    /// is safe to free only once their work has finished. Destroying the target
    /// ([`PresentTarget::destroy`]) waits for each submission for as long as the
    /// standard frame-loop wait, or longer where retiring it waits too, and
    /// says nothing about whether the wait ran out. Dropping it without destroying it waits for
    /// nothing, and its buffers and fences are never released: only the output
    /// lets go of what it holds, as [`crate::KmsOutput`] does when it drops. So
    /// before replacing a target, call [`Self::wait_for_serial`] with this, and
    /// then destroy it: an `Ok` from the wait is what makes everything tagged
    /// against it free to go.
    pub fn last_serial(&self) -> FrameSerial {
        FrameSerial::new(self.last_serial)
    }

    /// The newest serial whose submission, and every one before it, has
    /// finished on the GPU, without waiting.
    ///
    /// Finished means the GPU no longer reads or writes anything that
    /// submission used, so what the caller gave it, `images` and the like,
    /// can be written or destroyed. Only the GPU's own fences are asked:
    /// whether a frame has been presented, flipped to or replaced on screen
    /// does not enter into it. It covers the submissions recorded on this
    /// target and no other work on the context. What the target keeps for
    /// itself, layer targets and the ring, it frees on its own.
    ///
    /// Each drawing has its own serial, so a frame drawn again after a
    /// present that failed has two, and the first is finished only once its
    /// own work is. After [`Self::recover`] on a recovered context, every
    /// serial issued before it has finished: the lost device's work is gone
    /// with it. Serials go on rising across it.
    ///
    /// A resize or a recovery on a context that was not lost waits for what
    /// the ring holds before rebuilding it, as destroying it does, for as
    /// long as the standard frame-loop wait. A submission still drawing after
    /// that is let go unfinished, and this answer then stops short of it
    /// until a recovery replaces the device, rather than say it finished.
    ///
    /// The cost is one fence query, with no wait, for each submission the
    /// ring has not retired yet: at most a few, a ring holding one for each
    /// of its buffers plus any frame drawn again. Cheap enough for every
    /// frame.
    ///
    /// # Errors
    ///
    /// [`Error::DeviceLost`] while the context is lost, or while the ring
    /// is from before a recovery of it, and if a fence's query finds the
    /// device lost, which is recorded on `ctx`. Recover the context and then
    /// this target. Otherwise whatever a fence's query reports, such as
    /// [`Error::Backend`].
    pub fn completed_serial(&self, ctx: &H::Context) -> Result<FrameSerial> {
        self.answerable(ctx)?;
        // Never past one retired before it was known to have finished.
        let last = self
            .retired_unfinished
            .map_or(self.last_serial, |unfinished| unfinished - 1);
        completed_through(
            last,
            self.slots
                .iter()
                .flat_map(|slot| slot.submissions.serial_fences()),
            |fence| noticed(ctx, self.made_at, fence.is_signaled()),
        )
        .map(FrameSerial::new)
    }

    /// Wait until [`Self::completed_serial`] has reached `serial`.
    ///
    /// For bounding what a caller holds for frames still in flight: where
    /// what waits to be freed grows too large, wait for the newest of it
    /// rather than for everything.
    ///
    /// Before destroying the target with what a frame used still to be
    /// freed, wait for [`Self::last_serial`] here: destroying it waits for
    /// its submissions, but only as long as the standard frame-loop wait
    /// and without saying whether they finished, and dropping it without
    /// destroying it waits for nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a serial above [`Self::last_serial`],
    /// which this target has not issued and so would never finish.
    /// [`Error::Timeout`] if a submission is still drawing after the
    /// standard frame-loop wait, which bounds the wait for each submission
    /// rather than the whole call, or was let go unfinished as
    /// [`Self::completed_serial`] describes. [`Error::DeviceLost`] as that
    /// reports it, and otherwise whatever waiting on a fence reports.
    pub fn wait_for_serial(&self, ctx: &H::Context, serial: FrameSerial) -> Result<()> {
        self.answerable(ctx)?;
        if serial.get() > self.last_serial {
            return Err(Error::Unsupported(
                "a frame serial this target has not issued",
            ));
        }
        if self
            .retired_unfinished
            .is_some_and(|unfinished| unfinished <= serial.get())
        {
            return Err(Error::Timeout {
                what: "a submission the ring retired before it was known to have finished",
            });
        }
        for slot in &self.slots {
            for (submitted, fence) in slot.submissions.serial_fences() {
                if submitted > serial.get() {
                    continue;
                }
                if !noticed(ctx, self.made_at, fence.wait(FRAME_WAIT_TIMEOUT))? {
                    return Err(Error::Timeout {
                        what: "a submitted frame to finish drawing",
                    });
                }
            }
        }
        Ok(())
    }

    /// Wait until the GPU has finished every frame submitted to this ring.
    ///
    /// A frame submitted through [`Self::submit_recording`] is still being
    /// drawn when that returns, and it samples the caller's textures while it
    /// is. A caller about to write or destroy one of those -- a glyph atlas
    /// it adds to, an image nothing refers to any more -- waits here first.
    /// Nothing is retired: a slot's fence stays with it for the commit, or
    /// for whoever frees the slot.
    ///
    /// # Errors
    ///
    /// [`Error::Timeout`] if a frame is still drawing after the standard
    /// frame-loop wait, and whatever waiting on a fence reports. After
    /// [`Error::DeviceLost`] a Vulkan context answers
    /// [`HalContext::is_lost`] with `true`, the fence having told it. Where
    /// it answers `false`, it has recovered since this ring was made, and the
    /// ring is what is left to make again: see [`Self::recover`].
    pub fn wait_for_rendering(&self) -> Result<()> {
        for slot in &self.slots {
            for fence in slot.submissions.fences() {
                if !fence.wait(FRAME_WAIT_TIMEOUT)? {
                    return Err(Error::Timeout {
                        what: "a submitted frame to finish drawing",
                    });
                }
            }
        }
        Ok(())
    }
}

/// Wait for each of `submissions` and retire it, as a ring being released or
/// rebuilt does, noting in `unfinished` the oldest whose finish the wait did
/// not see.
///
/// The wait is bounded, so that a release cannot hang on a GPU that stopped,
/// and retiring does not promise to wait: Vulkan's does, but the trait's
/// default and GLES's let the fence go as it is. A submission whose wait ran
/// out, or failed other than by a lost device, is then gone from the ring
/// without being known to have finished, and
/// [`DrmScanoutTarget::completed_serial`] must not say it has. A lost device
/// runs nothing more, so what was on it counts as finished.
fn retire_waited<C: HalContext>(
    ctx: &mut C,
    submissions: Vec<(u64, <C::Hal as Hal>::Fence)>,
    unfinished: &mut Option<u64>,
) {
    for (serial, fence) in submissions {
        let finished = match fence.wait(FRAME_WAIT_TIMEOUT) {
            Ok(true) | Err(Error::DeviceLost) => true,
            Ok(false) | Err(_) => ctx.is_lost(),
        };
        if !finished {
            *unfinished = Some(unfinished.map_or(serial, |oldest| oldest.min(serial)));
        }
        ctx.retire_fence(fence);
    }
}

/// Pass `result` on, recording a lost device on the context first.
///
/// A fence's wait reaches the device without going through its context. One of
/// the Vulkan backend's tells its context of a loss, but [`HalFence`] does not
/// ask that of every backend, and a context left unaware would go on reaching
/// the lost device call by call.
///
/// Only a fence of the context's device now: `made_at` is the recovery count
/// the ring was made at, and a fence from a ring made before a recovery
/// answers for the device that recovery replaced. Passing that on would mark
/// the new device lost -- and every other target on the context with it.
fn noticed<C: HalContext, T>(ctx: &C, made_at: u64, result: Result<T>) -> Result<T> {
    if matches!(result, Err(Error::DeviceLost)) && made_at == ctx.recoveries() {
        ctx.mark_lost();
    }
    result
}

/// Map a scanout format code onto the renderer's format.
///
/// The eight-bit codes map to their plain variants. A format code describes how
/// bytes are laid out and says nothing about what they mean, and a display
/// controller scanning out eight-bit color reads them as sRGB-encoded -- which
/// is exactly what the renderer produces, from the API boundary to this write.
/// Nothing has to encode, so nothing should: an sRGB image view would apply the
/// transfer a second time and put a picture over a third too bright at mid gray
/// in front of the display.
///
/// These mapped to the sRGB variants while the renderer worked in light, and
/// the reasoning was sound then and is exactly backwards now. It is the same
/// inversion the Vulkan swapchain's format preference went through, for the
/// same reason, and it is worth noticing that both of them read as obviously
/// correct in either direction depending on one fact stated somewhere else.
///
/// The ten-bit code has no sRGB variant either way and is left alone. Deep
/// color scanout generally carries its transfer function out of band, so
/// guessing one here would be a mistake in a third direction.
fn pixel_format_for(fourcc: emblema_hal::Fourcc) -> Result<PixelFormat> {
    use emblema_hal::Fourcc;
    Ok(match fourcc {
        f if f == Fourcc::ARGB8888 || f == Fourcc::XRGB8888 => PixelFormat::Bgra8Unorm,
        f if f == Fourcc::ABGR8888 || f == Fourcc::XBGR8888 => PixelFormat::Rgba8Unorm,
        f if f == Fourcc::XBGR2101010 || f == Fourcc::ABGR2101010 => PixelFormat::Rgb10A2Unorm,
        _ => {
            return Err(Error::Unsupported(
                "negotiation chose a format the renderer cannot target",
            ))
        }
    })
}

#[cfg(test)]
mod format_tests {
    use super::*;
    use emblema_hal::Fourcc;

    #[test]
    fn eight_bit_scanout_is_rendered_through_a_plain_view() {
        // A display controller reads eight-bit scanout as sRGB-encoded, and the
        // renderer produces sRGB-encoded color, so no encode has to happen
        // anywhere. A plain image view hands the controller the bytes it was
        // promised; an sRGB one would encode them a second time, which is a
        // picture over a third too bright at mid gray and wrong in a way that
        // never announces itself.
        //
        // The format code is unchanged by this. It describes how bytes sit in
        // memory and says nothing about what they mean, which is why the two
        // can differ -- real hardware accepts the exported buffer either way.
        for (fourcc, want) in [
            (Fourcc::ARGB8888, PixelFormat::Bgra8Unorm),
            (Fourcc::XRGB8888, PixelFormat::Bgra8Unorm),
            (Fourcc::ABGR8888, PixelFormat::Rgba8Unorm),
            (Fourcc::XBGR8888, PixelFormat::Rgba8Unorm),
        ] {
            let got = pixel_format_for(fourcc).expect("supported");
            assert_eq!(got, want);
            // Stated against the rule as well as against the name, so that a
            // format swapped for another encoding one fails here rather than
            // only where the picture is looked at -- which for scanout is a
            // display nothing in this suite can see.
            assert!(
                got.is_drawable(),
                "{fourcc:?} maps to {got:?}, which encodes on write"
            );
        }
    }

    #[test]
    fn ten_bit_scanout_with_red_high_has_no_render_format() {
        // The renderer's ten-bit format keeps red in the low bits, which is
        // XB30. Taking XR30 for it scans out with red and blue exchanged,
        // as it did on a Raspberry Pi 5.
        for fourcc in [Fourcc::XRGB2101010, Fourcc::ARGB2101010] {
            assert!(pixel_format_for(fourcc).is_err());
        }
        assert_eq!(
            PixelFormat::Rgb10A2Unorm.fourcc(),
            Some(Fourcc::XBGR2101010)
        );
    }

    #[test]
    fn ten_bit_scanout_is_left_linear() {
        // There is no sRGB variant of it to choose, and deep color scanout
        // generally carries its transfer function out of band -- so assuming
        // one here would be the same mistake pointing the other way.
        for fourcc in [Fourcc::XBGR2101010, Fourcc::ABGR2101010] {
            assert_eq!(
                pixel_format_for(fourcc).expect("supported"),
                PixelFormat::Rgb10A2Unorm
            );
        }
    }
}

#[cfg(test)]
mod serial_tests {
    use super::Submissions;
    use emblema_present::completed_through;

    /// A stand-in fence: a name, and whether its work has finished.
    type Fence = (&'static str, bool);

    fn pairs(submissions: &Submissions<Fence>) -> Vec<(u64, &'static str)> {
        submissions
            .serial_fences()
            .map(|(serial, fence)| (serial, fence.0))
            .collect()
    }

    fn completed_of(last: u64, submissions: &Submissions<Fence>) -> u64 {
        completed_through(last, submissions.serial_fences(), |fence| Ok(fence.1))
            .expect("no fence failed")
    }

    #[test]
    fn a_drawing_replaced_keeps_its_own_serial() {
        let mut submissions = Submissions::new();
        submissions.replace(5, ("first", false));
        submissions.replace(6, ("second", true));
        submissions.replace(7, ("third", true));
        // Each fence with the serial it was recorded under, oldest first. A
        // replaced fence tagged with its replacement's serial would let the
        // answer pass it while it was still drawing.
        assert_eq!(
            pairs(&submissions),
            [(5, "first"), (6, "second"), (7, "third")]
        );
        assert_eq!(completed_of(7, &submissions), 4);
    }

    #[test]
    fn the_latest_keeps_its_serial_through_a_commit() {
        let mut submissions = Submissions::new();
        submissions.replace(3, ("drawn", false));
        let taken = submissions.take_latest();
        assert!(pairs(&submissions).is_empty(), "the commit holds it");
        submissions.restore_latest(taken);
        assert_eq!(pairs(&submissions), [(3, "drawn")]);
        // A later drawing replaces it with its serial intact.
        submissions.replace(4, ("again", true));
        assert_eq!(pairs(&submissions), [(3, "drawn"), (4, "again")]);
    }

    #[test]
    fn settling_takes_what_finished_and_keeps_what_did_not() {
        let mut submissions = Submissions::new();
        submissions.replace(1, ("a", true));
        submissions.replace(2, ("b", false));
        submissions.replace(3, ("c", true));
        let (finished, all) = submissions.take_finished(|fence| fence.1);
        assert!(!all);
        assert_eq!(finished, [("a", true)]);
        // The latest stays while an earlier one is drawing, and both keep
        // their serials.
        assert_eq!(pairs(&submissions), [(2, "b"), (3, "c")]);
        assert_eq!(completed_of(3, &submissions), 1);

        let (finished, all) = submissions.take_finished(|_| true);
        assert!(all);
        assert_eq!(finished, [("b", false), ("c", true)]);
        assert!(pairs(&submissions).is_empty());
    }

    #[test]
    fn taking_everything_keeps_each_serial_with_its_fence() {
        let mut submissions = Submissions::new();
        submissions.replace(8, ("x", false));
        submissions.replace(9, ("y", false));
        assert_eq!(
            submissions.take_all(),
            [(8, ("x", false)), (9, ("y", false))]
        );
        assert!(pairs(&submissions).is_empty());
        assert!(submissions.take_all().is_empty());
    }
}

#[cfg(test)]
mod rebuild_tests {
    use super::*;
    use crate::output::Mode;
    use emblema_hal::FormatModifierSet;
    use emblema_hal_vulkan::{ContextConfig, VulkanContext, VulkanHal};

    /// A display that takes every buffer and shows none.
    struct Taker {
        mode: Mode,
        formats: Vec<FormatModifierSet>,
        next: u64,
        refuses: bool,
    }

    impl ScanoutOutput for Taker {
        fn mode(&self) -> Mode {
            self.mode
        }

        fn modes(&self) -> Vec<Mode> {
            [64, 32]
                .map(|side| Mode {
                    extent: Extent2D::new(side, side),
                    ..self.mode
                })
                .to_vec()
        }

        fn set_mode(&mut self, mode: Mode) -> Result<()> {
            self.mode = mode;
            Ok(())
        }

        fn supported_formats(&self) -> &[FormatModifierSet] {
            &self.formats
        }

        fn import_dmabuf(&mut self, _buffer: DmaBufPlanes) -> Result<FbHandle> {
            if self.refuses {
                return Err(Error::Unsupported("refused"));
            }
            self.next += 1;
            Ok(FbHandle(self.next))
        }

        fn release_framebuffer(&mut self, _fb: FbHandle) {}

        fn commit(&mut self, _request: CommitRequest) -> Result<()> {
            Ok(())
        }

        fn poll_events(&mut self) -> Vec<OutputEvent> {
            Vec::new()
        }

        fn wait_for_event(&mut self, _timeout_nanos: u64) -> Result<Vec<OutputEvent>> {
            Ok(Vec::new())
        }
    }

    /// A submission given up on holds back what is said to have finished for
    /// as long as its device lives, and no longer, whether the ring is made
    /// again by a resize or by a recovery.
    ///
    /// Here rather than with the scanout tests because the mark is set by
    /// hand: what sets it is a GPU that hangs through a whole wait.
    #[test]
    fn work_given_up_on_goes_with_the_device_it_ran_on() {
        let Ok(mut ctx) = VulkanContext::with_config(ContextConfig::default()) else {
            eprintln!("skipping: no usable Vulkan device");
            return;
        };
        if !ctx.capabilities().dma_buf.can_allocate_scanout() {
            eprintln!("skipping: this device cannot allocate scanout buffers");
            return;
        }
        for resize in [true, false] {
            let output = Taker {
                mode: Mode {
                    extent: Extent2D::new(64, 64),
                    refresh_mhz: 60_000,
                },
                formats: ctx.capabilities().render_formats.clone(),
                next: 0,
                refuses: false,
            };
            let mut target =
                DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("target");
            let again = |target: &mut DrmScanoutTarget<_, _>, ctx: &mut _, side| {
                match resize {
                    true => target.reconfigure(ctx, Extent2D::new(side, side)),
                    false => target.recover(ctx),
                }
                .expect("the ring made again");
            };
            target.last_serial = 5;
            target.retired_unfinished = Some(3);

            again(&mut target, &mut ctx, 32);
            let done = target.completed_serial(&ctx).expect("what has finished");
            assert_eq!(done, FrameSerial::new(2), "resize: {resize}, same device");

            ctx.mark_lost();
            ctx.recover().expect("recover the context");
            again(&mut target, &mut ctx, 64);
            let done = target.completed_serial(&ctx).expect("what has finished");
            assert_eq!(done, FrameSerial::new(5), "resize: {resize}, new device");
            target.destroy(&mut ctx);
        }
    }

    /// The hold on a target's pass buffers follows a resize and a recovery,
    /// and ends with the setting and with the target.
    #[test]
    fn kept_pass_buffers_follow_the_target_s_size() {
        use emblema_hal::{Batch, PassDescriptor};
        let Ok(mut ctx) = VulkanContext::with_config(ContextConfig::default()) else {
            eprintln!("skipping: no usable Vulkan device");
            return;
        };
        let capabilities = ctx.capabilities();
        if !capabilities.dma_buf.can_allocate_scanout() || !capabilities.sample_counts.supports(4) {
            eprintln!("skipping: no scanout buffers or no 4 samples here");
            return;
        }
        let output = Taker {
            mode: Mode {
                extent: Extent2D::new(64, 64),
                refresh_mhz: 60_000,
            },
            formats: capabilities.render_formats.clone(),
            next: 0,
            refuses: false,
        };
        let mut target =
            DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("target");
        // What is left of a whole frame's buffer once only parts have been
        // drawn for longer than an idle one is kept: it and the part's, or
        // the part's alone.
        let left = |ctx: &mut VulkanContext, target: &DrmScanoutTarget<VulkanHal, Taker>| {
            let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
            let mut batch = Batch::new();
            let shade = emblema_hal::Material::solid([1.0; 4]);
            batch
                .push(
                    &[[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]],
                    &[0, 1, 2],
                    shade,
                    emblema_hal::BlendMode::SrcOver,
                )
                .expect("push");
            let mut draw = |extent, times: u32| {
                let mut texture = ctx
                    .create_texture(&emblema_hal::TextureDescriptor::offscreen(
                        extent,
                        target.format(),
                    ))
                    .expect("texture");
                for _ in 0..times {
                    ctx.submit_batch(&mut texture, &batch, pass).expect("draw");
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
                ctx.destroy_texture(texture);
            };
            draw(target.extent(), 1);
            draw(Extent2D::new(16, 8), 75);
            ctx.pass_buffers_kept()
        };
        assert_eq!(left(&mut ctx, &target), 1, "off by default");
        target.set_keep_pass_buffers(&mut ctx, true);
        assert_eq!(left(&mut ctx, &target), 2);

        target
            .reconfigure(&mut ctx, Extent2D::new(32, 32))
            .expect("resize");
        assert_eq!(left(&mut ctx, &target), 2, "the new size's, not the old");

        // A size there is no ring of is not held; the next one is.
        target.output.refuses = true;
        target
            .reconfigure(&mut ctx, Extent2D::new(64, 64))
            .expect_err("refused");
        assert!(target.pass_buffers.is_none());
        target.output.refuses = false;
        target
            .reconfigure(&mut ctx, Extent2D::new(64, 64))
            .expect("resize");
        assert!(target.pass_buffers.is_some());

        ctx.mark_lost();
        ctx.recover().expect("recover the context");
        target.recover(&mut ctx).expect("recover the target");
        assert_eq!(left(&mut ctx, &target), 2, "on the new device");

        target.set_keep_pass_buffers(&mut ctx, false);
        assert_eq!(left(&mut ctx, &target), 1);
        target.destroy(&mut ctx);
    }
}
