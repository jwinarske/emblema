//! The scanout frame loop, driven against a stand-in display.
//!
//! No KMS device is involved. That is deliberate rather than a limitation: the
//! parts of this path most likely to be wrong are the ring accounting and the
//! fence plumbing, and neither needs real hardware to get wrong. A display that
//! records what it was asked to do makes those assertions direct — that a
//! buffer still on screen is never handed back, that a commit carries the
//! render-done signal, that acquiring waits for a flip rather than spinning.
//!
//! What this cannot check is whether a real display controller accepts the
//! buffers. That is what the VKMS lane and the board rack are for.

// Reached from a helper rather than from a test body, so clippy's test-code
// exemption does not see it. A failed assumption in a test should stop the
// run; the workspace denies these because a *library* must not.
#![allow(clippy::unwrap_used)]

use emblema_hal::{
    Batch, BlendMode, Extent2D, FormatModifierSet, Fourcc, Material, Modifier, PassDescriptor,
    Result,
};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext, VulkanHal};
use emblema_present::PresentTarget;
use emblema_present_drm::{
    output::{CommitRequest, DmaBufPlanes, OutputEvent, ScanoutOutput},
    DrmScanoutTarget, FbHandle, FrameSerial, Mode,
};
use std::sync::{Arc, Mutex};

/// What the stand-in display offers, first one being the one it starts at.
const MODES: [Mode; 3] = [
    Mode {
        extent: Extent2D::new(64, 64),
        refresh_mhz: 60_000,
    },
    Mode {
        extent: Extent2D::new(96, 48),
        refresh_mhz: 60_000,
    },
    Mode {
        extent: Extent2D::new(32, 80),
        refresh_mhz: 50_000,
    },
];

/// What a commit carried, recorded for inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedCommit {
    fb: FbHandle,
    had_fence: bool,
    allow_modeset: bool,
}

#[derive(Debug, Default)]
struct Recording {
    commits: Vec<RecordedCommit>,
    imported: Vec<FbHandle>,
    /// The layout of each import, in the same order.
    layouts: Vec<Modifier>,
    /// The format code of each import, in the same order.
    fourccs: Vec<Fourcc>,
    released: Vec<FbHandle>,
    waits: usize,
    mode_sets: usize,
    /// How many of the next commits the display refuses, as a controller
    /// refuses one while it is busy or after it has lost its master.
    ///
    /// Here rather than on the output, because the target owns the output
    /// once it is made and a test has only this to reach it through.
    commits_to_refuse: usize,
    /// How many it has refused.
    refused: usize,
    /// How many of the next commits the display takes and does not flip to,
    /// as one that has stopped does. Here for the same reason.
    flips_to_withhold: usize,
    /// Flips a test has land, given to the target when it next asks.
    landed: Vec<FbHandle>,
    /// How many more buffers the display takes before it declines the rest,
    /// until this is `None` again. Here for the same reason.
    imports_left: Option<usize>,
}

/// A display that records what it was asked to do and flips on demand.
struct FakeOutput {
    mode: Mode,
    /// The sizes this display offers, which is what a caller may resize to.
    ///
    /// Several, because an output with one mode cannot be resized at all and a
    /// stand-in that offered one could not stand in for the question.
    modes: Vec<Mode>,
    formats: Vec<FormatModifierSet>,
    next_fb: u64,
    log: Arc<Mutex<Recording>>,
    pending: Vec<OutputEvent>,
    /// When true, a commit immediately queues its own flip completion, which is
    /// what a display doing its job looks like.
    auto_flip: bool,
    /// How many imports succeed before the rest are declined, as a display
    /// that cannot scan out the renderer's memory declines them. `None`
    /// declines none.
    imports_before_declining: Option<usize>,
    /// How many commits it says it takes at once.
    ahead: usize,
}

impl FakeOutput {
    fn new(formats: Vec<FormatModifierSet>) -> (Self, Arc<Mutex<Recording>>) {
        let log = Arc::new(Mutex::new(Recording::default()));
        (
            Self {
                mode: MODES[0],
                modes: MODES.to_vec(),
                formats,
                next_fb: 1,
                log: Arc::clone(&log),
                pending: Vec::new(),
                auto_flip: true,
                imports_before_declining: None,
                ahead: 1,
            },
            log,
        )
    }

    /// What there is to report, those a test had land after its own.
    fn events(&mut self) -> Vec<OutputEvent> {
        let landed = std::mem::take(&mut self.log.lock().unwrap().landed);
        let mut events = std::mem::take(&mut self.pending);
        events.extend(
            landed
                .into_iter()
                .map(|fb| OutputEvent::FlipComplete { fb }),
        );
        events
    }
}

impl ScanoutOutput for FakeOutput {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn modes(&self) -> Vec<Mode> {
        self.modes.clone()
    }

    fn set_mode(&mut self, mode: Mode) -> Result<()> {
        // A target that asked for a mode this display never offered would be a
        // defect in the target, not an outcome worth modeling.
        assert!(
            self.modes.contains(&mode),
            "set_mode to {mode:?}, which was never offered"
        );
        self.mode = mode;
        self.log.lock().unwrap().mode_sets += 1;
        Ok(())
    }

    fn supported_formats(&self) -> &[FormatModifierSet] {
        &self.formats
    }

    fn import_dmabuf(&mut self, buffer: DmaBufPlanes) -> Result<FbHandle> {
        // A real import fails on a mismatched modifier, so the test double
        // checks the buffer it was handed carries one it advertised.
        let advertised = self
            .formats
            .iter()
            .find(|s| s.fourcc == buffer.fourcc)
            .expect("imported a format that was never advertised");
        assert!(
            advertised.modifiers.contains(&buffer.modifier),
            "imported modifier {} was never advertised",
            buffer.modifier
        );

        let mut log = self.log.lock().unwrap();
        if self
            .imports_before_declining
            .is_some_and(|n| log.imported.len() >= n)
        {
            return Err(emblema_hal::Error::Unsupported(
                "this stand-in declines the memory",
            ));
        }
        match &mut log.imports_left {
            Some(0) => {
                return Err(emblema_hal::Error::Unsupported(
                    "this stand-in declines the memory for now",
                ));
            }
            Some(left) => *left -= 1,
            None => {}
        }
        let fb = FbHandle(self.next_fb);
        self.next_fb += 1;
        log.imported.push(fb);
        log.layouts.push(buffer.modifier);
        log.fourccs.push(buffer.fourcc);
        Ok(fb)
    }

    fn release_framebuffer(&mut self, fb: FbHandle) {
        self.log.lock().unwrap().released.push(fb);
    }

    fn commit(&mut self, request: CommitRequest) -> Result<()> {
        let mut log = self.log.lock().unwrap();
        if log.commits_to_refuse > 0 {
            log.commits_to_refuse -= 1;
            log.refused += 1;
            // Nothing recorded and no flip queued: a refused commit changes
            // nothing on the display.
            return Err(emblema_hal::Error::Unsupported(
                "the display refused the commit",
            ));
        }
        log.commits.push(RecordedCommit {
            fb: request.fb,
            #[cfg(unix)]
            had_fence: request.in_fence_fd.is_some(),
            #[cfg(not(unix))]
            had_fence: false,
            allow_modeset: request.allow_modeset,
        });
        let withheld = log.flips_to_withhold > 0;
        log.flips_to_withhold -= usize::from(withheld);
        drop(log);
        if self.auto_flip && !withheld {
            self.pending
                .push(OutputEvent::FlipComplete { fb: request.fb });
        }
        Ok(())
    }

    fn commits_ahead(&self) -> usize {
        self.ahead
    }

    fn poll_events(&mut self) -> Vec<OutputEvent> {
        self.events()
    }

    fn wait_for_event(&mut self, _timeout_nanos: u64) -> Result<Vec<OutputEvent>> {
        self.log.lock().unwrap().waits += 1;
        Ok(self.events())
    }
}

fn context() -> Option<VulkanContext> {
    // Validation on, because these drive the deferred submission path and the
    // fences that gate it, and that is where a resource freed while the GPU is
    // still reading it shows up. Nothing about such a bug reaches the pixels:
    // the frame renders correctly right up until the memory is reused.
    match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            eprintln!("skipping: no usable Vulkan device ({e})");
            None
        }
    }
}

/// Fail if the validation layer reported anything.
fn assert_validation_clean(ctx: &VulkanContext) {
    if !ctx.validation_active() {
        return;
    }
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "validation errors: {errors:?}");
}

/// Formats the display accepts: whatever the device can render into.
fn display_formats(ctx: &VulkanContext) -> Vec<FormatModifierSet> {
    ctx.capabilities().render_formats.clone()
}

fn scene() -> Batch {
    let mut batch = Batch::new();
    batch
        .push(
            &[[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
            &[0, 1, 2, 0, 2, 3],
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    batch
}

/// Render and present one frame, as a real loop would.
fn frame(
    ctx: &mut VulkanContext,
    target: &mut DrmScanoutTarget<VulkanHal, FakeOutput>,
    batch: &Batch,
) -> Result<()> {
    let image = target.acquire(ctx)?;
    let fence = ctx.submit_batch_deferred(image, batch, PassDescriptor::clear([0.0; 4]))?;
    target.set_frame_fence(fence)?;
    target.present(ctx)
}

fn exportable(ctx: &VulkanContext) -> bool {
    if ctx.capabilities().dma_buf.can_allocate_scanout() {
        return true;
    }
    eprintln!("skipping: this device cannot allocate its own scanout buffers");
    false
}

#[test]
fn a_ring_is_built_from_exported_buffers() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");

    assert_eq!(target.ring_depth(), 3);
    // Every buffer is exported once at startup and imported once, rather than
    // per frame. Doing it per frame would put an allocation and an import in
    // the middle of the frame loop.
    assert_eq!(log.lock().unwrap().imported.len(), 3);

    target.destroy(&mut ctx);
    assert_eq!(log.lock().unwrap().released.len(), 3, "framebuffers leaked");
    assert_validation_clean(&ctx);
}

#[test]
fn the_first_commit_allows_a_modeset_and_later_ones_do_not() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();

    for _ in 0..4 {
        frame(&mut ctx, &mut target, &batch).expect("frame");
    }

    let recorded = log.lock().unwrap();
    // A modeset is far more expensive than a flip. Requesting one every frame
    // would work and would be slow in a way nothing about the output reveals.
    assert!(recorded.commits[0].allow_modeset, "first commit");
    assert!(
        recorded.commits[1..].iter().all(|c| !c.allow_modeset),
        "later commits should not ask for a modeset"
    );
    drop(recorded);
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

#[test]
fn every_commit_carries_the_render_done_signal() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    if !ctx.capabilities().sync.export_sync_file {
        eprintln!("skipping: this device cannot export a sync_file");
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();

    for _ in 0..4 {
        frame(&mut ctx, &mut target, &batch).expect("frame");
    }

    let recorded = log.lock().unwrap();
    let with_fence = recorded.commits.iter().filter(|c| c.had_fence).count();
    // Committing without a fence means the CPU waited first, which is correct
    // and costs a frame of latency. On hardware that can export, it should not
    // be happening at all, and the counter is what makes that visible rather
    // than merely slow.
    assert!(
        with_fence > 0,
        "no commit carried a sync_file, so every frame blocked the CPU first"
    );
    eprintln!(
        "  {with_fence} of {} commits carried a fence, {} CPU waits",
        recorded.commits.len(),
        target.cpu_waits()
    );
    drop(recorded);
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

#[test]
fn a_buffer_still_on_screen_is_never_handed_back() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut output, log) = FakeOutput::new(display_formats(&ctx));
    // No automatic flips: nothing ever leaves the screen. A display controller
    // takes one flip at a time, so the loop stalls at the second frame's
    // commit rather than getting two in and stalling on the third acquire —
    // which is what this test expected before the target learned to wait for
    // the outstanding flip, and what a real controller refuses outright.
    output.auto_flip = false;
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    // This display is never going to flip, which the test arranged, so there is
    // nothing to learn from waiting the full default for it.
    target.set_flip_timeout(std::time::Duration::from_millis(50));
    let batch = scene();

    frame(&mut ctx, &mut target, &batch).expect("first frame");

    // The first frame is committed and has not flipped away. Committing again
    // would be refused by a real controller, and reusing its buffer would
    // tear, so the loop must stall instead.
    let stalled = frame(&mut ctx, &mut target, &batch);
    let error = stalled.expect_err("a second frame was committed while the first had not flipped");
    // Named, not merely reported. A frame loop can stall on a fence that never
    // signals, a flip that never lands, or a slot that never comes free, and
    // one message for all three means working out which timeout could have
    // elapsed in the time the run took -- which is what a flake in this file
    // once cost.
    let text = error.to_string();
    assert!(
        text.contains("flip"),
        "the error should say what it waited for, got: {text}"
    );
    assert!(
        log.lock().unwrap().waits > 0,
        "acquire spun instead of waiting"
    );

    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// Asked without waiting, a ring with no slot free says "not yet" and waits
/// for no event; with one free it gives the frame `acquire` would (#520).
#[test]
fn a_frame_is_asked_for_without_waiting() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    target.set_flip_timeout(std::time::Duration::from_millis(50));
    let batch = scene();
    let draw = |ctx: &mut VulkanContext, target: &mut DrmScanoutTarget<VulkanHal, FakeOutput>| {
        // A slot is free of the display, and of the GPU once the frame
        // last drawn into it has finished. Given then, and the same one
        // when asked again before it is presented, as `acquire` gives it.
        let started = std::time::Instant::now();
        while target.try_acquire(ctx).expect("asked").is_none() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "no slot came free of the GPU in a minute"
            );
            std::thread::yield_now();
        }
        assert!(target.try_acquire(ctx).expect("asked again").is_some());
        let image = target.acquire(ctx).expect("the frame already acquired");
        let fence = ctx
            .submit_batch_deferred(image, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("drawn");
        target.set_frame_fence(fence).expect("fence");
        target.present(ctx).expect("presented");
    };
    for _ in 0..5 {
        draw(&mut ctx, &mut target);
    }
    assert_eq!(log.lock().unwrap().commits.len(), 5);

    // The display takes the next frame and does not flip to it: the frame
    // it shows and the one it was given are both its own, and there is no
    // slot. Asking does not wait for one.
    log.lock().unwrap().flips_to_withhold = 1;
    draw(&mut ctx, &mut target);
    let waits = log.lock().unwrap().waits;
    for _ in 0..3 {
        assert!(
            target.try_acquire(&mut ctx).expect("asked").is_none(),
            "a slot the display holds was handed back"
        );
    }
    assert_eq!(
        log.lock().unwrap().waits,
        waits,
        "asking waited for an event"
    );
    // And the wait that `acquire` makes is still there to be had.
    let error = match target.acquire(&mut ctx) {
        Ok(_) => panic!("a slot the display holds was handed back"),
        Err(e) => e,
    };
    assert!(
        matches!(error, emblema_hal::Error::Timeout { .. }),
        "got {error}"
    );

    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

#[test]
fn a_flip_frees_the_buffer_it_replaced() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, _log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    let batch = scene();

    // With flips arriving, a two-deep ring sustains an indefinite loop. If a
    // completed flip did not free the buffer it replaced, this would stall on
    // the third frame.
    for i in 0..16 {
        frame(&mut ctx, &mut target, &batch).unwrap_or_else(|e| panic!("frame {i}: {e}"));
    }

    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

#[test]
fn presenting_without_acquiring_is_refused() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, _log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");

    // Committing a buffer nobody rendered into would put whatever it last held
    // on screen.
    assert!(target.present(&mut ctx).is_err());
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

#[test]
fn negotiation_runs_against_what_the_display_advertises() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    // A display that shares nothing with the renderer must fail to build a
    // target, rather than quietly picking something the plane cannot scan out.
    let incompatible = vec![FormatModifierSet::new(
        Fourcc::new(*b"NV12"),
        vec![Modifier::LINEAR],
    )];
    let (output, _log) = FakeOutput::new(incompatible);
    let result = DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2);
    assert!(result.is_err(), "a target was built with no shared format");
}

#[test]
fn negotiation_against_a_real_plane_agrees_on_a_layout() {
    // Until now both halves of format negotiation came from the same place in
    // a test: the render side from a device, and the display side from a list
    // the test wrote. This is the first time the display's half is what a
    // display actually advertises, which is the only way to learn that the two
    // agree on hardware rather than on paper.
    //
    // Reading a plane's formats needs no master, so this runs on an ordinary
    // desktop with a compositor driving the card.
    use emblema_present_drm::device::DrmDevice;

    let Some(ctx) = context() else { return };
    let Some(card) = std::fs::read_dir("/dev/dri")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("card"))
        })
    else {
        eprintln!("skipping: no card node on this machine");
        return;
    };
    let device = match DrmDevice::open(&card.to_string_lossy()) {
        Ok(device) => device,
        Err(e) => {
            eprintln!("skipping: {e}");
            return;
        }
    };
    let scanout = device.scanout_formats().expect("plane formats");
    if scanout.is_empty() {
        eprintln!("skipping: this plane advertises nothing");
        return;
    }

    let render = display_formats(&ctx);
    // A software rasterizer beside a real card: lavapipe on a board offers
    // nothing a plane could scan out, so there is no second half to
    // negotiate with. Only where the device says it cannot allocate a
    // scanout buffer either: one that can and advertises nothing has lost
    // its list, and sharing nothing with a device that advertises something
    // is the failure this is here to find. Neither is skipped.
    if render.is_empty() && !ctx.capabilities().dma_buf.can_allocate_scanout() {
        eprintln!("skipping: this device advertises no format it can export");
        return;
    }
    let preferred = [Fourcc::ARGB8888, Fourcc::XRGB8888, Fourcc::ABGR8888];
    let agreed = emblema_present::negotiate::negotiate(&render, &scanout, &preferred)
        .expect("the render device and this plane share no layout at all");

    // Agreeing linear is a valid outcome and a slow one. Where both sides
    // advertise the same tiled layout for one of the preferred formats, it
    // means the modifier lists were intersected wrongly rather than that
    // nothing better existed. Tiled layouts on both sides are not enough: a
    // Pi 4's v3d renders Broadcom's UIF and its vc4 scans out T-tiled and
    // SAND, so the one layout they share is linear.
    let shared_tiled: Vec<_> = preferred
        .iter()
        .filter_map(|fourcc| {
            let theirs = scanout.iter().find(|s| s.fourcc == *fourcc)?;
            let ours = render.iter().find(|s| s.fourcc == *fourcc)?;
            ours.modifiers
                .iter()
                .find(|m| !m.is_linear() && theirs.modifiers.contains(m))
                .map(|m| (*fourcc, *m))
        })
        .collect();
    if !shared_tiled.is_empty() {
        assert!(
            !agreed.is_linear(),
            "both sides advertise {shared_tiled:?} and negotiation settled for linear: {agreed:?}"
        );
    }
    assert_validation_clean(&ctx);
}

#[test]
fn a_frame_with_layers_reaches_the_scanout_buffer() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    // A recording with layers is several passes, and the one that composites
    // them is the one that has to land in the buffer the display scans out.
    // Submitting a batch cannot express that, so before `submit_recording` a
    // frame with layers could not be scanned out at all -- the same gap the
    // swapchain had, in the path that has no window to fall back on.
    //
    // What is checked is that the loop still holds together around it: the
    // commit carries the render-done signal, buffers are cycled rather than
    // reused while in flight, and nothing is leaked. That the composite lands
    // in the right pixels is the swapchain's comparison against an offscreen
    // render; here the buffer is scanned out rather than read back.
    use emblema_core::{Canvas, Color, Layer, Paint, Rect, Vec2};

    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let extent = target.extent();

    let mut canvas = Canvas::new(extent);
    canvas.clear(Color::linear(0.05, 0.05, 0.1, 1.0));
    canvas.save_layer_bounds(
        Layer::opacity(0.6),
        Rect::new(
            4.0,
            4.0,
            extent.width as f32 / 2.0,
            extent.height as f32 / 2.0,
        ),
    );
    canvas
        .draw_circle(
            Vec2::new(extent.width as f32 / 4.0, extent.height as f32 / 4.0),
            (extent.width.min(extent.height) as f32) / 8.0,
            &Paint::fill(Color::linear(0.9, 0.3, 0.2, 1.0)).with_anti_alias(false),
        )
        .expect("circle");
    canvas.restore();
    let recording = canvas.finish();
    assert!(
        recording.passes.len() > 1,
        "the scene has no layer, so this proves nothing"
    );

    // More frames than the ring is deep, so slots are recycled and the layer
    // targets a recycled slot was holding are released rather than accumulated.
    for _ in 0..5 {
        let _ = target.acquire(&mut ctx).expect("acquire");
        target
            .submit_recording(&mut ctx, &recording, &[])
            .expect("submit recording");
        target.present(&mut ctx).expect("present");
    }

    {
        let recorded = log.lock().unwrap();
        assert_eq!(recorded.commits.len(), 5, "one commit per frame");
        // The commits after the modeset carry the fence, which is the whole
        // point of the deferred path: the kernel waits for the render rather
        // than the CPU doing it.
        assert!(
            recorded.commits[1..].iter().all(|c| c.had_fence),
            "a commit after the modeset went without the render-done signal: {:?}",
            recorded.commits
        );
    }

    target.destroy(&mut ctx);
    assert_eq!(log.lock().unwrap().released.len(), 3, "framebuffers leaked");
    assert_validation_clean(&ctx);
}

/// A display that declines the renderer's memory part way through the ring
/// is told so, and is left holding nothing.
///
/// A caller that meets that refusal goes on to the GBM path, so whatever the
/// ring had imported before it must be given back rather than held until the
/// output is dropped.
#[test]
fn a_ring_the_display_declines_part_way_is_given_back() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut output, log) = FakeOutput::new(display_formats(&ctx));
    output.imports_before_declining = Some(1);
    match DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3) {
        Ok(_) => panic!("a ring built though the display declined its second buffer"),
        Err(emblema_hal::Error::Unsupported(_)) => {}
        Err(e) => panic!("the refusal was reported as something else: {e}"),
    }
    let recording = log.lock().unwrap();
    assert_eq!(recording.imported.len(), 1);
    assert_eq!(
        recording.released, recording.imported,
        "the framebuffer imported before the refusal was not given back"
    );
    drop(recording);
    assert_validation_clean(&ctx);
}

/// A resize builds the ring again at the layout negotiated at the start.
///
/// The display here advertises only the renderer's tiled layouts, so a ring
/// rebuilt at any other layout is one it never offered to scan out, which a
/// real display refuses at the import. A renderer with no tiled layout has
/// nothing to show this with.
#[test]
fn a_resize_keeps_the_negotiated_layout() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let tiled: Vec<FormatModifierSet> = display_formats(&ctx)
        .into_iter()
        .map(|set| FormatModifierSet {
            modifiers: set
                .modifiers
                .into_iter()
                .filter(|m| !m.is_linear())
                .collect(),
            ..set
        })
        .filter(|set| !set.modifiers.is_empty())
        .collect();
    if tiled.is_empty() {
        eprintln!("skipping: this renderer advertises no tiled layout");
        return;
    }
    let (output, log) = FakeOutput::new(tiled);
    let mut target = match DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2) {
        Ok(target) => target,
        Err(e) => {
            eprintln!("skipping: no preferred format among the tiled ones ({e})");
            return;
        }
    };
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("a frame at the first size");
    let negotiated = log.lock().unwrap().layouts[0];
    assert!(!negotiated.is_linear());

    target
        .reconfigure(&mut ctx, MODES[1].extent)
        .expect("a resize");
    frame(&mut ctx, &mut target, &batch).expect("a frame at the second size");

    let layouts = log.lock().unwrap().layouts.clone();
    assert!(layouts.len() > 2, "the resize imported no new ring");
    assert!(
        layouts.iter().all(|m| *m == negotiated),
        "a resize changed the ring's layout: {layouts:?}"
    );
    target.destroy(&mut ctx);
}

/// A display that offers only the opaque codes, as the RK3566's plane offers
/// `XR24` and not `AR24`, is given every buffer under the code it offers,
/// before a resize and after. The renderer draws the same bytes into either;
/// what it exports names the code with alpha, which this display, like the
/// real one, would refuse.
#[test]
fn a_display_offering_only_opaque_codes_is_given_them() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let opaque: Vec<FormatModifierSet> = display_formats(&ctx)
        .into_iter()
        .filter(|set| set.fourcc == Fourcc::XRGB8888 || set.fourcc == Fourcc::XBGR8888)
        .collect();
    if opaque.is_empty() {
        eprintln!("skipping: this renderer exports no eight-bit color");
        return;
    }
    let (output, log) = FakeOutput::new(opaque.clone());
    let mut target = DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2)
        .expect("a target on the opaque codes");
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("a frame");
    target
        .reconfigure(&mut ctx, MODES[1].extent)
        .expect("a resize");
    frame(&mut ctx, &mut target, &batch).expect("a frame after the resize");

    let fourccs = log.lock().unwrap().fourccs.clone();
    assert!(fourccs.len() > 2, "the resize imported no new ring");
    assert!(
        fourccs
            .iter()
            .all(|f| opaque.iter().any(|set| set.fourcc == *f)),
        "a buffer went to the display under a code it never offered: {fourccs:?}"
    );
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// A storm of resizes, which is the shape a single reconfigure cannot answer.
///
/// One resize that works says nothing about the tenth. Each one releases the
/// whole ring and builds another, so a framebuffer dropped without being
/// released, a slot left behind or a depth that drifts would all accumulate --
/// and each is invisible in a before-and-after of one.
///
/// Four things are held across every round: the ring's depth, the extent the
/// target reports, the number of framebuffers the display is still holding, and
/// which commits were allowed to modeset. That last one is not bookkeeping --
/// the commit after a mode change has to set the mode, and the ones after it
/// must not, because asking for a modeset every frame is how a loop ends up at
/// a fraction of the refresh rate.
#[test]
fn a_storm_of_resizes_leaves_the_ring_where_it_started() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    const DEPTH: usize = 3;
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, DEPTH).expect("scanout target");
    let batch = scene();

    for round in 0..6 {
        for mode in MODES {
            target
                .reconfigure(&mut ctx, mode.extent)
                .unwrap_or_else(|e| panic!("round {round} resize to {:?}: {e}", mode.extent));
            assert_eq!(target.extent(), mode.extent, "round {round}");
            assert_eq!(target.ring_depth(), DEPTH, "round {round}");

            // Two frames, so both halves of the modeset rule are observable:
            // the first commit after a resize sets the mode and the second
            // flips onto it.
            let before = log.lock().unwrap().commits.len();
            frame(&mut ctx, &mut target, &batch)
                .unwrap_or_else(|e| panic!("round {round} first frame at {:?}: {e}", mode.extent));
            frame(&mut ctx, &mut target, &batch)
                .unwrap_or_else(|e| panic!("round {round} second frame at {:?}: {e}", mode.extent));

            let recording = log.lock().unwrap();
            let since: Vec<bool> = recording.commits[before..]
                .iter()
                .map(|c| c.allow_modeset)
                .collect();
            assert_eq!(
                since,
                vec![true, false],
                "round {round} at {:?}: a resize must modeset once and then stop",
                mode.extent
            );
            // The display holds exactly the ring and nothing else. Every
            // framebuffer from every earlier size has been given back.
            assert_eq!(
                recording.imported.len() - recording.released.len(),
                DEPTH,
                "round {round} at {:?}: {} imported, {} released",
                mode.extent,
                recording.imported.len(),
                recording.released.len()
            );
        }
    }

    // One fewer than the resizes asked for: the target opens at the display's
    // first mode, so the first round's first resize is to the size it already
    // is and correctly costs nothing.
    let switches = log.lock().unwrap().mode_sets;
    assert_eq!(
        switches,
        6 * MODES.len() - 1,
        "every resize but the opening no-op should have switched the mode"
    );

    target.destroy(&mut ctx);
    let recording = log.lock().unwrap();
    assert_eq!(
        recording.imported.len(),
        recording.released.len(),
        "framebuffers leaked across the storm"
    );
    assert_validation_clean(&ctx);
}

/// A resize to the size it already is costs nothing.
///
/// Resize events that report the size already in force arrive routinely, and
/// rebuilding a ring for each would churn every buffer on the display for no
/// reason.
#[test]
fn resizing_to_the_size_it_already_is_rebuilds_nothing() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target = DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("target");
    let settled = target.extent();
    let imported = log.lock().unwrap().imported.len();

    for _ in 0..8 {
        target.reconfigure(&mut ctx, settled).expect("reconfigure");
    }

    let recording = log.lock().unwrap();
    assert_eq!(recording.imported.len(), imported, "the ring was rebuilt");
    assert_eq!(recording.mode_sets, 0, "the mode was set for no change");
    drop(recording);
    assert_eq!(target.extent(), settled);
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// A size no mode offers is refused where it was asked for.
///
/// A scanout buffer is the mode's size, because the plane is told to read a
/// rectangle that big. This used to be accepted: the ring was rebuilt at the
/// new size, the mode was left alone, and the *next* commit failed with
/// `ENOSPC` naming nothing. The refusal has to arrive here, and it has to leave
/// a target that still works -- a failed resize that destroyed the ring on the
/// way out would turn a recoverable refusal into a dead display.
#[test]
fn a_size_no_mode_offers_is_refused_and_the_target_survives() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target = DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("target");
    let batch = scene();
    let settled = target.extent();

    let absent = Extent2D::new(777, 333);
    assert!(
        MODES.iter().all(|m| m.extent != absent),
        "the size this asks for has to be one no mode offers"
    );
    let refused = target.reconfigure(&mut ctx, absent);
    assert!(refused.is_err(), "a size no mode offers was accepted");
    assert_eq!(log.lock().unwrap().mode_sets, 0, "the mode moved anyway");

    // Unchanged and still usable, which is the half a refusal is easy to get
    // wrong: nothing was torn down on the way to saying no.
    assert_eq!(target.extent(), settled);
    assert_eq!(target.ring_depth(), 3);
    frame(&mut ctx, &mut target, &batch).expect("a frame after a refused resize");

    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// A resize whose ring cannot be made leaves no ring, wherever in the ring it
/// failed, and the next one that can be made is whole.
///
/// It used to leave the buffers made before the failure. The target was at
/// the new size by then, so asking for that size again answered that there was
/// nothing to do, and frames went on with a ring too short to turn over: the
/// one after it ran out waited out the whole timeout for a slot.
#[test]
fn a_resize_that_fails_part_way_can_be_asked_for_again() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let batch = scene();
    // How the ring is asked for after the failure: the same size again, the
    // size it came from, a third, or by recovering the target.
    let ways = [Some(MODES[1]), Some(MODES[0]), Some(MODES[2]), None];
    let cases = (0..3)
        .flat_map(|made| ways.map(|way| (made, way)))
        .flat_map(|(made, way)| [false, true].map(|line| (made, way, line)));
    for (made, way, line) in cases {
        let what = format!("{made} buffers made, then {way:?}, a frame in line: {line}");
        let (mut output, log) = FakeOutput::new(display_formats(&ctx));
        output.ahead = 2;
        let mut target =
            DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("target");
        target.set_frame_in_line(line).expect("the line");
        for _ in 0..4 {
            frame(&mut ctx, &mut target, &batch).expect("a frame before the resize");
        }
        // One more, whose flip lands only after all of this.
        log.lock().unwrap().flips_to_withhold = 1;
        frame(&mut ctx, &mut target, &batch).expect("a frame whose flip is late");
        let late = log.lock().unwrap().commits.last().unwrap().fb;

        // Twice, so that failing again is as good as failing once.
        for _ in 0..2 {
            log.lock().unwrap().imports_left = Some(made);
            assert!(
                target.reconfigure(&mut ctx, MODES[1].extent).is_err(),
                "{what}: a resize went through though the display declined its ring"
            );
            assert_eq!(target.ring_depth(), 0, "{what}: part of a ring was left");
            let recorded = log.lock().unwrap();
            assert_eq!(
                recorded.released.len(),
                recorded.imported.len(),
                "{what}: the part-built ring leaked"
            );
        }
        let started = std::time::Instant::now();
        assert!(
            matches!(
                target.acquire(&mut ctx),
                Err(emblema_hal::Error::Unsupported(_))
            ),
            "{what}: a frame was not refused"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{what}: acquire waited"
        );

        log.lock().unwrap().imports_left = None;
        let shown = log.lock().unwrap().commits.len();
        match way {
            Some(mode) => target.reconfigure(&mut ctx, mode.extent),
            None => target.recover(&mut ctx),
        }
        .unwrap_or_else(|e| panic!("{what}: the ring was not made again: {e}"));
        assert_eq!(target.ring_depth(), 3, "{what}: the ring came back short");
        let wanted = way.unwrap_or(MODES[1]);
        assert_eq!(target.extent(), wanted.extent, "{what}");
        assert_eq!(target.output().mode(), wanted, "{what}");
        log.lock().unwrap().landed.push(late);
        // More frames than the ring has buffers, so that each is used again.
        for _ in 0..7 {
            frame(&mut ctx, &mut target, &batch)
                .unwrap_or_else(|e| panic!("{what}: a frame after it: {e}"));
        }
        // The first of them sets the mode the failed resize asked for.
        let modesets: Vec<bool> = log.lock().unwrap().commits[shown..]
            .iter()
            .map(|commit| commit.allow_modeset)
            .collect();
        assert_eq!(
            modesets,
            [true, false, false, false, false, false, false],
            "{what}"
        );

        target.destroy(&mut ctx);
        let recorded = log.lock().unwrap();
        assert_eq!(
            recorded.released.len(),
            recorded.imported.len(),
            "{what}: framebuffers leaked"
        );
    }
    // The device is destroyed here, and the validation layer names every
    // image of a part-built ring that is still alive on it.
    ctx.mark_lost();
    ctx.recover().expect("recover the context");
    assert_eq!(ctx.retired_devices(), 0, "the lost device is still held");
    assert_validation_clean(&ctx);
}

/// A resize on a lost context is refused before it touches anything, so the
/// screen keeps the last frame, and recovering then goes as it would have.
#[test]
fn a_resize_on_a_lost_context_leaves_the_frame_on_the_screen() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target = DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("target");
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("a frame before the loss");
    ctx.mark_lost();

    is_lost(
        target.reconfigure(&mut ctx, MODES[1].extent),
        "a resize on a lost context",
    );
    assert_eq!(target.extent(), MODES[0].extent);
    assert_eq!(target.output().mode(), MODES[0], "the mode moved anyway");
    assert!(
        log.lock().unwrap().released.is_empty(),
        "the frame on the screen was let go"
    );

    ctx.recover().expect("recover the context");
    target.recover(&mut ctx).expect("recover the target");
    assert_eq!(target.held_framebuffers(), 1);
    target
        .reconfigure(&mut ctx, MODES[1].extent)
        .expect("a resize after recovering");
    frame(&mut ctx, &mut target, &batch).expect("a frame at the new size");
    recover_destroy_and_check(ctx, target, &log);
}

/// A ring made again by a resize to the size it is already keeps the refresh
/// rate, where the display offers that size at more than one, and where the
/// one it is in is not among those it lists. The stand-in fails the test if it
/// is asked for a mode that it does not list.
#[test]
fn a_ring_made_again_at_its_size_keeps_the_refresh_rate() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let slower = Mode {
        refresh_mhz: 30_000,
        ..MODES[0]
    };
    for listed in [true, false] {
        let (mut output, log) = FakeOutput::new(display_formats(&ctx));
        if listed {
            output.modes.push(slower);
        }
        output.mode = slower;
        let mut target =
            DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("target");

        log.lock().unwrap().imports_left = Some(1);
        assert!(target.recover(&mut ctx).is_err(), "the ring was declined");
        log.lock().unwrap().imports_left = None;
        target
            .reconfigure(&mut ctx, slower.extent)
            .expect("the ring made again");
        assert_eq!(target.output().mode(), slower, "the refresh rate changed");
        assert_eq!(target.ring_depth(), 3);
        frame(&mut ctx, &mut target, &scene()).expect("a frame");
        target.destroy(&mut ctx);
    }
    assert_validation_clean(&ctx);
}

/// Whether `result` is the refusal a lost device gets.
// A test helper, and a panic is how a test fails; the lint is for code that
// ships, which it cannot tell this from outside a `#[test]` function.
#[allow(clippy::panic)]
fn is_lost<T>(result: Result<T>, what: &str) {
    match result {
        Err(emblema_hal::Error::DeviceLost) => {}
        Err(e) => panic!("{what}: refused with {e} rather than as lost"),
        Ok(_) => panic!("{what}: went ahead on a lost device"),
    }
}

/// Each submission is numbered, failed calls take no number, and what has
/// finished is said without waiting and never runs ahead of what was
/// submitted.
///
/// What it cannot show is the not-yet-finished answer for certain: whether a
/// submission is still running when it is asked is the GPU's business, so
/// every answer is held only to its bounds here, and the arithmetic over
/// unfinished submissions is the unit tests' (`serial_tests`).
#[test]
fn frame_serials_name_each_submission_and_say_which_have_finished() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();
    let bounded = |target: &DrmScanoutTarget<VulkanHal, FakeOutput>,
                   ctx: &VulkanContext,
                   since: FrameSerial| {
        let done = target.completed_serial(ctx).expect("completed serial");
        assert!(
            since <= done && done <= target.last_serial(),
            "{done:?} is outside {since:?} to {:?}",
            target.last_serial()
        );
        done
    };

    assert_eq!(target.last_serial(), FrameSerial::NONE);
    assert_eq!(bounded(&target, &ctx, FrameSerial::NONE), FrameSerial::NONE);

    // A submission with no frame acquired is refused and takes no serial.
    let recording = emblema_core::Canvas::new(target.extent()).finish();
    assert!(target.submit_recording(&mut ctx, &recording, &[]).is_err());
    assert_eq!(target.last_serial(), FrameSerial::NONE);

    // One serial a frame, recorded with `set_frame_fence` here and with
    // `submit_recording` below, over more frames than the ring is deep so
    // that slots retire what they held. What has finished never goes back.
    let mut done = FrameSerial::NONE;
    for n in 1..=5u64 {
        frame(&mut ctx, &mut target, &batch).expect("frame");
        assert_eq!(target.last_serial().get(), n);
        done = bounded(&target, &ctx, done);
    }

    // Waiting for a serial is what finishes it.
    target
        .wait_for_serial(&ctx, target.last_serial())
        .expect("wait for the latest");
    assert_eq!(bounded(&target, &ctx, done), target.last_serial());

    // A frame drawn again after its present failed takes a serial for each
    // drawing, and both are finished once the second's wait is.
    log.lock().unwrap().commits_to_refuse = 1;
    let before = target.last_serial().get();
    let image = target.acquire(&mut ctx).expect("acquire");
    let fence = ctx
        .submit_batch_deferred(image, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("submit");
    target.set_frame_fence(fence).expect("first drawing");
    assert!(target.present(&mut ctx).is_err(), "the display refused it");
    let mut canvas = emblema_core::Canvas::new(target.extent());
    canvas.clear(emblema_core::Color::linear(0.2, 0.4, 0.6, 1.0));
    canvas
        .draw_rect(
            emblema_core::Rect::new(2.0, 2.0, 20.0, 20.0),
            &emblema_core::Paint::fill(emblema_core::Color::linear(1.0, 1.0, 1.0, 1.0)),
        )
        .expect("rect");
    let drawn = canvas.finish();
    target
        .submit_recording(&mut ctx, &drawn, &[])
        .expect("second drawing");
    assert_eq!(target.last_serial().get(), before + 2);
    target
        .present(&mut ctx)
        .expect("present the second drawing");
    target
        .wait_for_serial(&ctx, target.last_serial())
        .expect("wait for the second drawing");
    assert_eq!(bounded(&target, &ctx, done), target.last_serial());

    // A frame that draws nothing is drawn before the call returns: it takes
    // a serial, and with nothing before it in flight it has finished at once.
    let _ = target.acquire(&mut ctx).expect("acquire");
    target
        .submit_recording(&mut ctx, &recording, &[])
        .expect("an empty frame");
    assert_eq!(target.last_serial().get(), before + 3);
    assert_eq!(bounded(&target, &ctx, done), target.last_serial());
    target.present(&mut ctx).expect("present the empty frame");

    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// A lost device is the answer, and a recovery finishes everything before it.
#[test]
fn a_recovery_finishes_every_serial_issued_before_it() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, _log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();
    for _ in 0..2 {
        frame(&mut ctx, &mut target, &batch).expect("a frame before the loss");
    }
    // Drawn and not presented, so its fence is certainly still held.
    let image = target.acquire(&mut ctx).expect("acquire");
    let fence = ctx
        .submit_batch_deferred(image, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("submit");
    target.set_frame_fence(fence).expect("fence");
    let before = target.last_serial();
    assert_eq!(before.get(), 3);

    ctx.mark_lost();
    is_lost(target.completed_serial(&ctx), "asking what has finished");
    is_lost(target.wait_for_serial(&ctx, before), "waiting for a serial");
    ctx.recover().expect("recover the context");
    target.recover(&mut ctx).expect("recover the target");

    assert_eq!(target.last_serial(), before, "a recovery issues nothing");
    assert_eq!(target.completed_serial(&ctx).expect("after"), before);
    // And serials go on rising from where they were.
    frame(&mut ctx, &mut target, &batch).expect("a frame after the recovery");
    assert_eq!(target.last_serial().get(), before.get() + 1);

    target.destroy(&mut ctx);
}

#[test]
fn a_lost_device_drops_the_frame_and_commits_nothing() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("a frame before the loss");

    // A frame drawn and then lost before it was presented is dropped, so
    // the display goes on showing the last one rather than a half-drawn one.
    let image = target.acquire(&mut ctx).expect("acquire");
    let fence = ctx
        .submit_batch_deferred(image, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("submit");
    target.set_frame_fence(fence).expect("fence");
    ctx.mark_lost();
    is_lost(
        target.present(&mut ctx),
        "presenting a frame from a lost device",
    );
    is_lost(target.acquire(&mut ctx), "acquiring on a lost device");
    assert_eq!(
        log.lock().unwrap().commits.len(),
        1,
        "a frame from the lost device reached the display"
    );

    // Still the caller's to destroy, which goes through the lost device.
    target.destroy(&mut ctx);
    assert_eq!(log.lock().unwrap().released.len(), 3, "framebuffers leaked");
}

#[test]
fn a_recovered_target_shows_the_last_frame_until_a_new_one_replaces_it() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();
    for _ in 0..3 {
        frame(&mut ctx, &mut target, &batch).expect("a frame before the loss");
    }
    // The last frame's flip was committed and has not been reported yet, so
    // the display may be showing it or the one before: both are kept.
    let (showing, old) = {
        let recorded = log.lock().unwrap();
        let n = recorded.commits.len();
        let showing = [recorded.commits[n - 2].fb, recorded.commits[n - 1].fb];
        (showing, recorded.imported.clone())
    };

    ctx.mark_lost();
    is_lost(target.recover(&mut ctx), "recovering the target first");
    ctx.recover().expect("recover the context");
    target.recover(&mut ctx).expect("recover the target");

    // The ring is made again on the new device, at its depth, and the old
    // buffers are released -- all but those the display may be showing,
    // which stay until a new frame replaces them.
    assert_eq!(target.ring_depth(), 3);
    assert_eq!(target.held_framebuffers(), 2);
    {
        let recorded = log.lock().unwrap();
        assert_eq!(recorded.imported.len(), 6, "a new ring of three");
        for fb in &showing {
            assert!(
                !recorded.released.contains(fb),
                "the frame on screen went dark"
            );
        }
        for fb in old.iter().filter(|fb| !showing.contains(fb)) {
            assert!(recorded.released.contains(fb), "{fb:?} was leaked");
        }
    }
    // What the lost device made is gone, so the device is too.
    assert_eq!(ctx.retired_devices(), 0, "the lost device is still held");

    // The first frame after is an ordinary flip on a buffer of the new ring.
    // Its acquire took the report of the last old flip, so the older of the
    // two held goes; the one on screen until this flip lands stays.
    frame(&mut ctx, &mut target, &batch).expect("the first frame after recovery");
    assert_eq!(target.held_framebuffers(), 1);
    {
        let recorded = log.lock().unwrap();
        assert!(
            recorded.released.contains(&showing[0]),
            "the replaced frame was kept"
        );
        assert!(
            !recorded.released.contains(&showing[1]),
            "the frame on screen was released before a new one replaced it"
        );
    }
    // The next takes the report of that flip, and the last held one goes.
    frame(&mut ctx, &mut target, &batch).expect("a second frame after recovery");
    {
        let recorded = log.lock().unwrap();
        let after = &recorded.commits[3..];
        assert!(
            after.iter().all(|c| !old.contains(&c.fb)),
            "an old buffer was committed"
        );
        assert!(
            after.iter().all(|c| !c.allow_modeset),
            "the mode was set again"
        );
        for fb in &showing {
            assert!(recorded.released.contains(fb), "a held frame was leaked");
        }
    }
    assert_eq!(target.held_framebuffers(), 0);

    target.destroy(&mut ctx);
    let recorded = log.lock().unwrap();
    assert_eq!(
        recorded.released.len(),
        recorded.imported.len(),
        "framebuffers leaked"
    );
    drop(recorded);
    assert_validation_clean(&ctx);
}

#[test]
fn a_target_destroyed_while_holding_a_frame_releases_it() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    frame(&mut ctx, &mut target, &scene()).expect("frame");
    ctx.mark_lost();
    ctx.recover().expect("recover the context");
    target.recover(&mut ctx).expect("recover the target");
    assert_eq!(target.held_framebuffers(), 1);

    target.destroy(&mut ctx);
    let recorded = log.lock().unwrap();
    assert_eq!(
        recorded.released.len(),
        recorded.imported.len(),
        "framebuffers leaked"
    );
    drop(recorded);
    assert_eq!(ctx.retired_devices(), 0);
    assert_validation_clean(&ctx);
}

#[test]
fn a_ring_from_before_a_recovery_is_refused_until_the_target_recovers() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("a frame before the loss");

    // The context recovers and the target has not yet: its ring is the lost
    // device's. A frame is refused as lost, without reaching a fence of the
    // old ring -- whose answer is for the old device, and must not mark the
    // new one lost.
    ctx.mark_lost();
    ctx.recover().expect("recover the context");
    is_lost(
        target.acquire(&mut ctx),
        "acquiring from a ring made before",
    );
    assert!(
        !ctx.is_lost(),
        "the target marked the recovered context lost"
    );
    assert_eq!(log.lock().unwrap().commits.len(), 1);

    target.recover(&mut ctx).expect("recover the target");
    frame(&mut ctx, &mut target, &batch).expect("a frame once the target recovered");
    target.destroy(&mut ctx);
    assert_eq!(ctx.retired_devices(), 0);
    assert_validation_clean(&ctx);
}

#[test]
fn a_frame_refused_as_lost_stays_acquired_and_refused() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    target.acquire(&mut ctx).expect("acquire");
    ctx.mark_lost();
    // Refused as lost both times: the frame is still the one acquired, not
    // a present without an acquire.
    is_lost(target.present(&mut ctx), "presenting on a lost device");
    is_lost(target.present(&mut ctx), "presenting it again");
    assert!(log.lock().unwrap().commits.is_empty());
    target.destroy(&mut ctx);
}

#[test]
fn a_recovery_the_display_declines_leaves_no_ring_and_the_last_frame_held() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut output, log) = FakeOutput::new(display_formats(&ctx));
    // The first ring's three and one more; the rest are declined, so the
    // recovery builds one buffer and fails at the second.
    output.imports_before_declining = Some(4);
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    frame(&mut ctx, &mut target, &scene()).expect("a frame before the loss");
    ctx.mark_lost();
    ctx.recover().expect("recover the context");

    assert!(
        target.recover(&mut ctx).is_err(),
        "the display declined the ring"
    );
    // The part-built ring is given back; the frame on screen is not.
    assert_eq!(target.ring_depth(), 0);
    assert_eq!(target.held_framebuffers(), 1);
    {
        let recorded = log.lock().unwrap();
        assert_eq!(recorded.imported.len(), 4);
        assert!(
            recorded.released.contains(&recorded.imported[3]),
            "the part-built ring leaked"
        );
        assert!(
            !recorded.released.contains(&recorded.commits[0].fb),
            "the frame on screen went dark"
        );
    }
    assert_eq!(
        ctx.retired_devices(),
        0,
        "the lost device outlived its ring"
    );

    // With no ring, a frame is refused at once rather than waited on for a
    // slot that cannot come free.
    let started = std::time::Instant::now();
    assert!(matches!(
        target.acquire(&mut ctx),
        Err(emblema_hal::Error::Unsupported(_))
    ));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "acquire waited"
    );

    target.destroy(&mut ctx);
    let recorded = log.lock().unwrap();
    assert_eq!(
        recorded.released.len(),
        recorded.imported.len(),
        "framebuffers leaked"
    );
    drop(recorded);
    assert_validation_clean(&ctx);
}

/// Lose the device, recover, and destroy the target, then check nothing of
/// the lost device is left.
///
/// What makes a fence that was dropped rather than retired visible. Dropping
/// one frees nothing, so no frame draws wrong and nothing is reported while
/// the device lives; the lost device is destroyed once the target lets go of
/// it, and the validation layer names every object still alive on it then.
fn recover_destroy_and_check(
    mut ctx: VulkanContext,
    mut target: DrmScanoutTarget<VulkanHal, FakeOutput>,
    log: &Arc<Mutex<Recording>>,
) {
    ctx.mark_lost();
    ctx.recover().expect("recover the context");
    target.recover(&mut ctx).expect("recover the target");
    target.destroy(&mut ctx);
    let recorded = log.lock().unwrap();
    assert_eq!(
        recorded.released.len(),
        recorded.imported.len(),
        "framebuffers leaked"
    );
    drop(recorded);
    assert_eq!(ctx.retired_devices(), 0, "the lost device is still held");
    assert_validation_clean(&ctx);
}

/// A commit the display refuses leaves the frame as it was before the call:
/// still acquired, still holding its fence, and presentable again.
///
/// It used to lose both. The fence was dropped on the way out, so nothing
/// waited for the frame's drawing before its buffer was handed out again or
/// freed, and the frame was no longer acquired, so presenting it again was
/// refused as a present without an acquire.
#[test]
fn a_commit_the_display_refuses_keeps_the_frame_and_its_fence() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();

    // Past the first frame, whose commit sets the mode and carries no fence,
    // so the refused one is an ordinary flip.
    frame(&mut ctx, &mut target, &batch).expect("the first frame");
    let waits_before = target.cpu_waits();

    log.lock().unwrap().commits_to_refuse = 2;
    let refused = frame(&mut ctx, &mut target, &batch);
    assert!(
        matches!(refused, Err(emblema_hal::Error::Unsupported(_))),
        "the refusal was not passed on: {refused:?}"
    );
    // And again, which is what a display that is still busy does.
    assert!(target.present(&mut ctx).is_err(), "the second refusal");
    assert_eq!(log.lock().unwrap().commits.len(), 1, "a refused commit");
    assert_eq!(
        target.cpu_waits(),
        waits_before,
        "a commit that did not go out was counted as one that went out without a fence"
    );

    // The same frame, with nothing drawn again.
    target
        .present(&mut ctx)
        .expect("the frame presented again once the display takes it");
    {
        let recorded = log.lock().unwrap();
        assert_eq!(recorded.refused, 2);
        assert_eq!(recorded.commits.len(), 2);
        assert_ne!(
            recorded.commits[0].fb, recorded.commits[1].fb,
            "the frame went out in the buffer the display is showing"
        );
        if ctx.capabilities().sync.export_sync_file {
            assert!(
                recorded.commits[1].had_fence || target.cpu_waits() > waits_before,
                "the frame went out neither with its fence nor after a wait"
            );
        }
    }

    // The ring goes on, through every slot.
    for _ in 0..6 {
        frame(&mut ctx, &mut target, &batch).expect("a frame after the refusal");
    }
    assert_eq!(log.lock().unwrap().commits.len(), 8);
    recover_destroy_and_check(ctx, target, &log);
}

/// A frame drawn again after its commit was refused goes out as the second
/// drawing, and the first is retired with it rather than dropped.
///
/// What a frame loop does that treats a failed present as a failed frame: it
/// comes around, acquires -- the same buffer, since the frame was never shown
/// -- and draws. The first drawing's fence is replaced while its work may
/// still be in flight, and so are the layers it composited.
///
/// Only the validation layer can say a drawing was dropped: dropping one
/// frees nothing, and every frame still draws. Without the layer this checks
/// that the loop goes on and no more.
#[test]
fn a_frame_drawn_again_after_a_refused_commit_retires_both_drawings() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("the first frame");

    // Through a caller's own fence, twice over.
    log.lock().unwrap().commits_to_refuse = 2;
    for _ in 0..2 {
        assert!(frame(&mut ctx, &mut target, &batch).is_err(), "a refusal");
    }
    frame(&mut ctx, &mut target, &batch).expect("the frame drawn a third time");

    // And through a recording with a layer, which leaves the slot holding
    // the layer's target as well as the fence.
    use emblema_core::{Canvas, Color, Layer, Paint, Rect, Vec2};
    let extent = target.extent();
    let mut canvas = Canvas::new(extent);
    canvas.clear(Color::linear(0.05, 0.05, 0.1, 1.0));
    canvas.save_layer_bounds(
        Layer::opacity(0.6),
        Rect::new(
            4.0,
            4.0,
            extent.width as f32 / 2.0,
            extent.height as f32 / 2.0,
        ),
    );
    canvas
        .draw_circle(
            Vec2::new(extent.width as f32 / 4.0, extent.height as f32 / 4.0),
            (extent.width.min(extent.height) as f32) / 8.0,
            &Paint::fill(Color::linear(0.9, 0.3, 0.2, 1.0)).with_anti_alias(false),
        )
        .expect("circle");
    canvas.restore();
    let recording = canvas.finish();
    assert!(
        recording.passes.len() > 1,
        "the scene has no layer, so this proves nothing"
    );
    log.lock().unwrap().commits_to_refuse = 1;
    for attempt in 0..2 {
        target.acquire(&mut ctx).expect("acquire");
        target
            .submit_recording(&mut ctx, &recording, &[])
            .expect("draw the recording");
        let presented = target.present(&mut ctx);
        assert_eq!(presented.is_ok(), attempt == 1, "attempt {attempt}");
    }

    {
        let recorded = log.lock().unwrap();
        assert_eq!(recorded.refused, 3);
        assert_eq!(recorded.commits.len(), 3, "one commit for each frame shown");
        assert_ne!(recorded.commits[1].fb, recorded.commits[2].fb);
    }
    for _ in 0..6 {
        frame(&mut ctx, &mut target, &batch).expect("a frame after the refusals");
    }
    recover_destroy_and_check(ctx, target, &log);
}

/// A display target's finished frames can be retired without acquiring
/// another, which is what lets a context that has stopped drawing give back
/// the upload buffers its last frames used (#566).
#[test]
fn finished_frames_are_retired_without_acquiring_another() {
    const BYTES: u64 = 256 * 256 * 4;
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, _log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    let batch = scene();
    // A frame first: a context's first pass makes what it draws an unset
    // image with, and waits for everything recorded to do it.
    frame(&mut ctx, &mut target, &batch).expect("a first frame");
    let serial = target.last_serial();
    target.wait_for_serial(&ctx, serial).expect("finished");
    assert_eq!(target.retire_finished_frames(&mut ctx), 0);
    ctx.release_upload_buffers();

    let mut texture = ctx
        .create_texture(&emblema_hal::TextureDescriptor::offscreen(
            Extent2D::new(256, 256),
            emblema_hal::PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    // An upload the frame's own submission carries.
    ctx.record_write_texture(&mut texture, &vec![0x55; BYTES as usize])
        .expect("write");
    frame(&mut ctx, &mut target, &batch).expect("frame");
    let serial = target.last_serial();
    target.wait_for_serial(&ctx, serial).expect("finished");

    // Finished, and still the frame's.
    assert_eq!(ctx.kept_upload_bytes(), 0);
    let held = ctx.memory_used().host;
    assert_eq!(target.retire_finished_frames(&mut ctx), 0);
    let kept = ctx.kept_upload_bytes();
    assert!(kept >= BYTES, "{kept}");
    ctx.release_upload_buffers();
    // No less than what was kept: a driver may round a buffer up.
    assert!(ctx.memory_used().host <= held - kept);

    // Nothing left to retire, and the frame loop goes on as before.
    assert_eq!(target.retire_finished_frames(&mut ctx), 0);
    assert_eq!(target.completed_serial(&ctx).expect("completed"), serial);
    for _ in 0..4 {
        frame(&mut ctx, &mut target, &batch).expect("a frame after");
    }
    ctx.destroy_texture(texture);
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// What a frame loop that repaints only what changed does with one frame:
/// the whole picture where the image's age is not known, and otherwise one
/// square, in a layer, over what the image holds.
///
/// `shown` is every picture presented so far. The one this frame should
/// come to is returned: what the image held, by its age, with the square.
fn repaint(shown: &[Vec<u8>], age: u32, extent: Extent2D) -> (emblema_core::Recording, Vec<u8>) {
    use emblema_core::{BlendMode, Canvas, Color, Layer, Paint, Rect};
    let n = shown.len();
    // Each frame's square is in another place and of another gray, so a
    // picture is not mistaken for that of a neighboring frame.
    let level = 40 + 9 * (n % 20) as u8;
    let (column, row) = (n % 4, n / 4 % 4);
    let square = Rect::new(
        (column * 16) as f32,
        (row * 16) as f32,
        (column * 16 + 16) as f32,
        (row * 16 + 16) as f32,
    );
    let gray = f32::from(level) / 255.0;
    let mut canvas = Canvas::new(extent);
    let mut picture = match age {
        0 => {
            canvas.clear(Color::srgb(0.0, 0.0, 0.0, 1.0));
            [0, 0, 0, 255].repeat((extent.width * extent.height) as usize)
        }
        _ => shown[n - age as usize].clone(),
    };
    canvas.save_layer_bounds(Layer::opacity(1.0).with_blend(BlendMode::Src), square);
    canvas
        .draw_rect(square, &Paint::fill(Color::srgb(gray, gray, gray, 1.0)))
        .expect("a rect");
    canvas.restore();
    for y in row * 16..row * 16 + 16 {
        for x in column * 16..column * 16 + 16 {
            let at = (y * extent.width as usize + x) * 4;
            picture[at..at + 3].fill(level);
        }
    }
    (canvas.finish(), picture)
}

/// How many pixels of `got` are not `want`'s, give or take rounding.
fn apart(got: &[u8], want: &[u8]) -> usize {
    got.chunks_exact(4)
        .zip(want.chunks_exact(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 1))
        .count()
}

/// A buffer of the ring holds the frame its age names, through a frame the
/// display refused, and nothing after a resize or a recovery.
#[test]
fn a_buffer_holds_the_frame_its_age_names() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, log) = FakeOutput::new(eight_bit_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");
    assert_eq!(target.buffer_age(), 0, "no frame is acquired");

    let mut shown: Vec<Vec<u8>> = Vec::new();
    let mut partial = 0;
    for turn in 0..18 {
        target.acquire(&mut ctx).expect("acquire");
        let age = target.buffer_age();
        partial += usize::from(age > 0);
        let (recording, want) = repaint(&shown, age, target.extent());
        target
            .submit_recording(&mut ctx, &recording, &[])
            .expect("submit");
        // The same buffer, as it is still acquired.
        let image = target.acquire(&mut ctx).expect("the acquired frame");
        let got = ctx.read_texture(image).expect("readback");
        assert_eq!(
            apart(&got, &want),
            0,
            "turn {turn}, over a buffer of age {age}"
        );
        assert_eq!(target.buffer_age(), 0, "drawn and not presented");
        if turn % 5 == 4 {
            // Refused, and drawn again: the buffer holds a frame that was
            // never shown, so the next drawing is of the whole picture.
            log.lock().unwrap().commits_to_refuse = 1;
            assert!(target.present(&mut ctx).is_err(), "a refusal");
            target.acquire(&mut ctx).expect("the same frame");
            assert_eq!(target.buffer_age(), 0, "a frame never shown");
            continue;
        }
        target.present(&mut ctx).expect("present");
        shown.push(want);
    }
    assert!(partial >= 8, "only {partial} of 18 turns had an age");

    let batch = scene();
    for made_again in 0..2 {
        if made_again == 0 {
            target
                .reconfigure(&mut ctx, MODES[1].extent)
                .expect("resize");
        } else {
            ctx.mark_lost();
            ctx.recover().expect("recover the context");
            target.recover(&mut ctx).expect("recover the target");
        }
        let mut ages = Vec::new();
        for _ in 0..6 {
            target.acquire(&mut ctx).expect("acquire");
            ages.push(target.buffer_age());
            frame(&mut ctx, &mut target, &batch).expect("a frame");
        }
        assert_eq!(ages[..2], [0, 0], "made again {made_again}: {ages:?}");
        assert!(ages.iter().any(|age| *age > 0), "{ages:?}");
    }
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// The formats of eight bits a channel, for a picture read back and compared.
fn eight_bit_formats(ctx: &VulkanContext) -> Vec<FormatModifierSet> {
    let mut formats = display_formats(ctx);
    formats.retain(|set| {
        [
            Fourcc::ARGB8888,
            Fourcc::XRGB8888,
            Fourcc::ABGR8888,
            Fourcc::XBGR8888,
        ]
        .contains(&set.fourcc)
    });
    formats
}

/// The loop `docs/architecture.md` describes under "Repainting only what
/// changed", each frame compared with the whole of it drawn elsewhere.
///
/// An anti-aliased circle moves over a gradient and under a panel that blurs
/// what is behind it, and the display refuses a commit now and then.
#[test]
fn repainting_what_changed_comes_to_the_whole_frame() {
    use emblema_core::{BlendMode, Canvas, Color, GradientStop, Layer, Paint, Rect, Vec2};

    const PANEL: [f32; 4] = [104.0, 40.0, 184.0, 104.0];
    const RADIUS: f32 = 11.3;
    let size = Extent2D::new(200, 152);
    let at = |frame: usize| {
        let turn = frame as f32 * 0.37;
        Vec2::new(100.0 + 75.0 * turn.cos(), 76.0 + 55.0 * turn.sin())
    };
    let draw = |canvas: &mut Canvas, frame: usize| {
        let all = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
        let ground = Paint::linear_gradient(
            Vec2::ZERO,
            Vec2::new(200.0, 152.0),
            vec![
                GradientStop::new(Color::srgb(0.20, 0.24, 0.30, 1.0), 0.0),
                GradientStop::new(Color::srgb(0.32, 0.30, 0.42, 1.0), 1.0),
            ],
        );
        canvas.draw_rect(all, &ground).expect("the ground");
        canvas
            .draw_circle(
                at(frame),
                RADIUS,
                &Paint::fill(Color::srgb(0.95, 0.7, 0.2, 1.0)),
            )
            .expect("the circle");
        let [left, top, right, bottom] = PANEL;
        // The panel as a clip and not as the layer's bounds: bounds that lie
        // wholly outside the layer being repainted are taken for none, and
        // the blur is then of everything.
        canvas.save();
        canvas
            .clip_rect(Rect::new(left, top, right, bottom))
            .expect("the panel");
        canvas.save_layer(Layer::opacity(1.0).with_backdrop_blur(6.0));
        canvas
            .draw_rect(
                Rect::new(left, top, right, top + 10.0),
                &Paint::fill(Color::srgb(1.0, 1.0, 1.0, 0.4)),
            )
            .expect("the panel's edge");
        canvas.restore();
        canvas.restore();
    };
    let union = |a: [f32; 4], b: [f32; 4]| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    };
    let circle = |frame: usize| {
        let (c, r) = (at(frame), RADIUS + 1.0);
        [c.x - r, c.y - r, c.x + r, c.y + r]
    };

    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut output, log) = FakeOutput::new(eight_bit_formats(&ctx));
    output.mode.extent = size;
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 3).expect("scanout target");

    // What each presented frame changed, and what one not presented did.
    let mut changes: Vec<[f32; 4]> = Vec::new();
    let mut carried: Option<[f32; 4]> = None;
    let (mut partial, mut in_the_panel) = (0, 0);
    for frame in 0..40 {
        target.acquire(&mut ctx).expect("acquire");
        let age = target.buffer_age() as usize;
        let moved = union(circle(frame), circle(frame.saturating_sub(1)));
        let changed = carried.map_or(moved, |carried| union(moved, carried));

        let mut canvas = Canvas::new(size);
        if age == 0 {
            canvas.clear(Color::srgb(0.0, 0.0, 0.0, 1.0));
            draw(&mut canvas, frame);
        } else {
            let missed = &changes[changes.len() - (age - 1)..];
            let mut over = missed.iter().fold(changed, |a, b| union(a, *b));
            let touches = over[0] < PANEL[2]
                && over[2] > PANEL[0]
                && over[1] < PANEL[3]
                && over[3] > PANEL[1];
            if touches {
                over = union(over, PANEL);
                in_the_panel += 1;
            }
            let layer = Rect::new(
                ((over[0] / 8.0).floor() * 8.0).max(0.0),
                ((over[1] / 8.0).floor() * 8.0).max(0.0),
                over[2].ceil().min(size.width as f32),
                over[3].ceil().min(size.height as f32),
            );
            canvas.save_layer_bounds(Layer::opacity(1.0).with_blend(BlendMode::Src), layer);
            draw(&mut canvas, frame);
            canvas.restore();
            partial += 1;
        }
        target
            .submit_recording(&mut ctx, &canvas.finish(), &[])
            .expect("submit");
        let image = target.acquire(&mut ctx).expect("the acquired frame");
        let got = ctx.read_texture(image).expect("readback");

        let mut whole = Canvas::new(size);
        whole.clear(Color::srgb(0.0, 0.0, 0.0, 1.0));
        draw(&mut whole, frame);
        let want = emblema_core::render_offscreen_into::<VulkanHal>(
            &mut ctx,
            &whole.finish(),
            &[],
            PresentTarget::<VulkanHal>::format(&target),
        )
        .expect("the whole frame");
        // A smoothed edge resolved in the layer and copied can come out two
        // levels from one resolved in place: up to 16 pixels a frame of it
        // on a Raspberry Pi 5, and none on RADV or lavapipe.
        let far = got.iter().zip(&want).any(|(a, b)| a.abs_diff(*b) > 2);
        let edges = apart(&got, &want);
        assert!(
            !far && edges <= 32,
            "frame {frame}, over a buffer of age {age}: {edges} pixels apart, far {far}"
        );

        if frame % 7 == 5 {
            log.lock().unwrap().commits_to_refuse = 1;
            assert!(target.present(&mut ctx).is_err(), "a refusal");
            carried = Some(changed);
        } else {
            target.present(&mut ctx).expect("present");
            changes.push(changed);
            carried = None;
        }
    }
    assert!(partial >= 20, "only {partial} of 40 frames were partial");
    assert!(in_the_panel >= 5, "only {in_the_panel} reached the panel");
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// A buffer given out twice for one frame may have been drawn into between,
/// and so may one whose drawing the target knows only by its fence.
#[test]
fn a_buffer_given_out_again_has_no_age() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (output, _log) = FakeOutput::new(display_formats(&ctx));
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(&mut ctx, output, 2).expect("scanout target");
    let batch = scene();
    // Two buffers, so each has been shown whichever came free when.
    for _ in 0..6 {
        frame(&mut ctx, &mut target, &batch).expect("a frame");
    }
    for tried in [false, true] {
        target.acquire(&mut ctx).expect("acquire");
        assert!(target.buffer_age() > 0);
        if tried {
            assert!(target.try_acquire(&mut ctx).expect("again").is_some());
        } else {
            target.acquire(&mut ctx).expect("again");
        }
        assert_eq!(target.buffer_age(), 0, "tried {tried}");
        frame(&mut ctx, &mut target, &batch).expect("a frame");
    }

    let image = target.acquire(&mut ctx).expect("acquire");
    let fence = ctx
        .submit_batch_deferred(image, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("a drawing");
    assert!(target.buffer_age() > 0, "not told of the drawing yet");
    target.set_frame_fence(fence).expect("the fence");
    assert_eq!(target.buffer_age(), 0, "told of the drawing");
    target.present(&mut ctx).expect("present");
    target.destroy(&mut ctx);
    assert_validation_clean(&ctx);
}

/// A target on a display that takes `ahead` commits and flips to one only when
/// the test has it land.
fn by_hand(
    ctx: &mut VulkanContext,
    ahead: usize,
    depth: usize,
) -> (
    DrmScanoutTarget<VulkanHal, FakeOutput>,
    Arc<Mutex<Recording>>,
) {
    let (mut output, log) = FakeOutput::new(display_formats(ctx));
    output.ahead = ahead;
    output.auto_flip = false;
    let mut target =
        DrmScanoutTarget::<VulkanHal, _>::new(ctx, output, depth).expect("scanout target");
    // Long enough for the GPU to finish a frame this size, since a wait for a
    // free buffer answers to the same clock.
    target.set_flip_timeout(std::time::Duration::from_millis(200));
    (target, log)
}

/// The framebuffer of each commit so far.
fn committed(log: &Mutex<Recording>) -> Vec<FbHandle> {
    log.lock().unwrap().commits.iter().map(|c| c.fb).collect()
}

fn land(log: &Mutex<Recording>, fb: FbHandle) {
    log.lock().unwrap().landed.push(fb);
}

fn times_out(result: Result<()>, what: &str) {
    assert!(
        matches!(
            result,
            Err(emblema_hal::Error::Timeout {
                what: "a committed flip to reach the display"
            })
        ),
        "{what}: expected a timeout, got {result:?}"
    );
}

fn destroy_and_check(
    mut ctx: VulkanContext,
    target: DrmScanoutTarget<VulkanHal, FakeOutput>,
    log: &Mutex<Recording>,
) {
    target.destroy(&mut ctx);
    let recorded = log.lock().unwrap();
    let (mut released, mut imported) = (recorded.released.clone(), recorded.imported.clone());
    released.sort_by_key(|fb| fb.0);
    imported.sort_by_key(|fb| fb.0);
    assert_eq!(released, imported, "each framebuffer goes once");
    drop(recorded);
    assert_validation_clean(&ctx);
}

/// An output that could take a second frame is not given one until the caller
/// asks for it, and never a third.
#[test]
fn a_second_frame_waits_in_line_only_when_asked_for() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut target, log) = by_hand(&mut ctx, 2, 4);
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("the first frame");
    times_out(
        frame(&mut ctx, &mut target, &batch),
        "a second frame, not asked for",
    );
    assert_eq!(committed(&log).len(), 1);

    target
        .set_frame_in_line(true)
        .expect("the output takes two");
    // The frame refused above is still acquired, and goes out now.
    target.present(&mut ctx).expect("a second frame");
    assert_eq!(committed(&log).len(), 2);
    times_out(frame(&mut ctx, &mut target, &batch), "a third frame");
    assert_eq!(committed(&log).len(), 2);

    // Off again with two waiting: the next goes out once both have landed.
    target.set_frame_in_line(false).expect("off");
    let shown = committed(&log);
    land(&log, shown[0]);
    times_out(target.present(&mut ctx), "one still waiting");
    land(&log, shown[1]);
    target.present(&mut ctx).expect("both have landed");
    assert_eq!(committed(&log).len(), 3);
    destroy_and_check(ctx, target, &log);
}

#[test]
fn an_output_that_takes_one_commit_refuses_a_frame_in_line() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut target, log) = by_hand(&mut ctx, 1, 4);
    let batch = scene();
    assert!(matches!(
        target.set_frame_in_line(true),
        Err(emblema_hal::Error::Unsupported(_))
    ));
    target.set_frame_in_line(false).expect("off is what it is");
    frame(&mut ctx, &mut target, &batch).expect("the first frame");
    times_out(frame(&mut ctx, &mut target, &batch), "a second frame");
    destroy_and_check(ctx, target, &log);
}

/// The buffer on the screen and the ones waiting are never drawn into, in
/// whatever rhythm the display takes them.
#[test]
fn a_frame_in_line_is_not_drawn_into_before_it_is_shown() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut target, log) = by_hand(&mut ctx, 2, 4);
    target
        .set_frame_in_line(true)
        .expect("the output takes two");
    let batch = scene();
    let mut showing = None;
    let mut waiting = std::collections::VecDeque::new();
    let mut most = 0;
    for turn in 0..40 {
        // One lands on most turns, two on some and none on others.
        let landing = [1, 0, 2, 1, 1, 0, 1][turn % 7];
        for _ in 0..landing.max(usize::from(waiting.len() == 2)) {
            if let Some(fb) = waiting.pop_front() {
                land(&log, fb);
                showing = Some(fb);
            }
        }
        frame(&mut ctx, &mut target, &batch).expect("frame");
        let fb = *committed(&log).last().expect("committed");
        assert_ne!(Some(fb), showing, "turn {turn}: drew into the frame shown");
        assert!(!waiting.contains(&fb), "turn {turn}: drew into one in line");
        waiting.push_back(fb);
        most = most.max(waiting.len());
    }
    assert_eq!(most, 2, "no frame ever waited behind another");
    destroy_and_check(ctx, target, &log);
}

/// A flip of a buffer that is no longer the target's, as one released by a
/// resize is, frees no frame that is still waiting.
#[test]
fn a_flip_of_an_unknown_buffer_frees_no_frame_in_line() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut target, log) = by_hand(&mut ctx, 2, 4);
    target
        .set_frame_in_line(true)
        .expect("the output takes two");
    let batch = scene();
    for _ in 0..2 {
        frame(&mut ctx, &mut target, &batch).expect("frame");
    }
    land(&log, FbHandle(u64::MAX));
    times_out(frame(&mut ctx, &mut target, &batch), "both still wait");
    let shown = committed(&log);
    land(&log, shown[0]);
    target.present(&mut ctx).expect("the first has landed");
    // Nor with the line turned off, while they wait.
    target.set_frame_in_line(false).expect("off");
    land(&log, FbHandle(u64::MAX));
    times_out(frame(&mut ctx, &mut target, &batch), "two still wait");
    destroy_and_check(ctx, target, &log);
}

/// Both frames the display has yet to show outlive a lost device, and each
/// goes when the one after it is shown.
#[test]
fn a_recovery_keeps_a_frame_in_line_until_it_has_been_shown() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut target, log) = by_hand(&mut ctx, 2, 4);
    target
        .set_frame_in_line(true)
        .expect("the output takes two");
    let batch = scene();
    frame(&mut ctx, &mut target, &batch).expect("frame");
    let first = committed(&log)[0];
    land(&log, first);
    for _ in 0..2 {
        frame(&mut ctx, &mut target, &batch).expect("frame");
    }
    let shown = committed(&log);

    ctx.mark_lost();
    ctx.recover().expect("recover the context");
    target.recover(&mut ctx).expect("recover the target");
    assert_eq!(target.held_framebuffers(), 3, "one shown and two waiting");
    times_out(frame(&mut ctx, &mut target, &batch), "both still wait");

    land(&log, shown[1]);
    target.present(&mut ctx).expect("one place is free");
    assert_eq!(target.held_framebuffers(), 2);
    assert!(log.lock().unwrap().released.contains(&shown[0]));
    land(&log, shown[2]);
    frame(&mut ctx, &mut target, &batch).expect("frame");
    assert_eq!(target.held_framebuffers(), 1);
    let after = committed(&log)[3];
    land(&log, after);
    frame(&mut ctx, &mut target, &batch).expect("frame");
    assert_eq!(target.held_framebuffers(), 0);
    destroy_and_check(ctx, target, &log);
}

/// A resize waits for the report of each frame the display was given before it,
/// the one it dropped too.
#[test]
fn a_resize_counts_the_frames_the_display_was_given_before_it() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let (mut target, log) = by_hand(&mut ctx, 3, 4);
    target
        .set_frame_in_line(true)
        .expect("the output takes three");
    let batch = scene();
    for _ in 0..2 {
        frame(&mut ctx, &mut target, &batch).expect("frame");
    }
    let old = committed(&log);
    target
        .reconfigure(&mut ctx, MODES[1].extent)
        .expect("resize");

    // Two at the most, whatever the output could take.
    times_out(frame(&mut ctx, &mut target, &batch), "both old ones wait");
    land(&log, old[0]);
    target.present(&mut ctx).expect("one place is free");
    times_out(frame(&mut ctx, &mut target, &batch), "one old one waits");
    land(&log, old[1]);
    target.present(&mut ctx).expect("and the other");
    times_out(frame(&mut ctx, &mut target, &batch), "both new ones wait");
    destroy_and_check(ctx, target, &log);
}

/// One framebuffer of a [`LineOutput`]: its handle, which a later one may have
/// again, and a number no other has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buffer {
    fb: FbHandle,
    unique: u64,
}

/// What a display that keeps a second commit in line has, as
/// [`ScanoutOutput::commits_ahead`] asks of one.
#[derive(Default)]
struct Line {
    live: Vec<Buffer>,
    made: u64,
    showing: Option<Buffer>,
    controller: Option<Buffer>,
    /// In line, each with whether its framebuffer has been released.
    line: std::collections::VecDeque<(Buffer, bool)>,
    events: Vec<OutputEvent>,
    /// How many times the controller refuses the next one given over.
    refuse: usize,
    /// What the display had when the target last looked for a free buffer.
    busy: Vec<Buffer>,
    most: usize,
    commits: usize,
}

impl Line {
    /// Give the controller the next one, once it has none.
    fn hand_over(&mut self) {
        while self.controller.is_none() {
            match self.line.front().copied() {
                Some((buffer, true)) => {
                    self.line.pop_front();
                    self.events
                        .push(OutputEvent::FlipComplete { fb: buffer.fb });
                }
                Some(_) if self.refuse > 0 => {
                    self.refuse -= 1;
                    return;
                }
                Some((buffer, false)) => {
                    self.line.pop_front();
                    self.controller = Some(buffer);
                }
                None => return,
            }
        }
    }

    /// A vertical blank, which comes whether or not the target is looking.
    fn blank(&mut self) {
        if let Some(buffer) = self.controller.take() {
            self.showing = Some(buffer);
            self.events
                .push(OutputEvent::FlipComplete { fb: buffer.fb });
        }
        self.hand_over();
    }
}

struct LineOutput {
    mode: Mode,
    formats: Vec<FormatModifierSet>,
    state: Arc<Mutex<Line>>,
}

impl ScanoutOutput for LineOutput {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn modes(&self) -> Vec<Mode> {
        MODES.to_vec()
    }

    fn set_mode(&mut self, mode: Mode) -> Result<()> {
        self.mode = mode;
        Ok(())
    }

    fn supported_formats(&self) -> &[FormatModifierSet] {
        &self.formats
    }

    fn import_dmabuf(&mut self, _buffer: DmaBufPlanes) -> Result<FbHandle> {
        let mut state = self.state.lock().unwrap();
        // The lowest handle not in use, as a kernel gives them out: one just
        // released comes back while a flip of it may still be reported.
        let mut fb = FbHandle(1);
        while state.live.iter().any(|b| b.fb == fb) {
            fb.0 += 1;
        }
        state.made += 1;
        let unique = state.made;
        state.live.push(Buffer { fb, unique });
        Ok(fb)
    }

    fn release_framebuffer(&mut self, fb: FbHandle) {
        let mut state = self.state.lock().unwrap();
        let at = state.live.iter().position(|b| b.fb == fb);
        let buffer = state.live.remove(at.expect("released twice"));
        for (waiting, dropped) in &mut state.line {
            *dropped |= *waiting == buffer;
        }
        state.hand_over();
    }

    fn commits_ahead(&self) -> usize {
        2
    }

    fn commit(&mut self, request: CommitRequest) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let live = state.live.iter().find(|b| b.fb == request.fb);
        let buffer = *live.expect("committed a buffer it released");
        assert!(
            !state.busy.contains(&buffer),
            "drew into a buffer the display had"
        );
        state.line.push_back((buffer, false));
        let waiting = state.line.len() + usize::from(state.controller.is_some());
        assert!(waiting <= 2, "{waiting} commits given to a display of two");
        state.most = state.most.max(waiting);
        state.commits += 1;
        state.hand_over();
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<OutputEvent> {
        // Asked by an acquire, right before it looks for a free buffer. What
        // the display has from here on is some of what it has now.
        let mut state = self.state.lock().unwrap();
        let line: Vec<Buffer> = state.line.iter().map(|(buffer, _)| *buffer).collect();
        state.busy = line;
        let (showing, controller) = (state.showing, state.controller);
        state.busy.extend(showing);
        state.busy.extend(controller);
        std::mem::take(&mut state.events)
    }

    fn wait_for_event(&mut self, _timeout_nanos: u64) -> Result<Vec<OutputEvent>> {
        let mut state = self.state.lock().unwrap();
        if state.events.is_empty() {
            state.blank();
        }
        Ok(std::mem::take(&mut state.events))
    }
}

fn line_frame(
    ctx: &mut VulkanContext,
    target: &mut DrmScanoutTarget<VulkanHal, LineOutput>,
    batch: &Batch,
) -> Result<()> {
    let image = target.acquire(ctx)?;
    let fence = ctx.submit_batch_deferred(image, batch, PassDescriptor::clear([0.0; 4]))?;
    target.set_frame_fence(fence)?;
    target.present(ctx)
}

fn line_target(
    ctx: &mut VulkanContext,
    depth: usize,
) -> (DrmScanoutTarget<VulkanHal, LineOutput>, Arc<Mutex<Line>>) {
    let state = Arc::new(Mutex::new(Line::default()));
    let output = LineOutput {
        mode: MODES[0],
        formats: display_formats(ctx),
        state: Arc::clone(&state),
    };
    let target = DrmScanoutTarget::<VulkanHal, _>::new(ctx, output, depth).expect("scanout target");
    (target, state)
}

/// The display gives the second frame to its controller between the target's
/// last look and a resize, so the flip of it comes after the resize, by when
/// the caller may have turned the line off.
#[test]
fn a_flip_from_before_a_resize_frees_no_new_frame() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let batch = scene();
    for on_after in [false, true] {
        for blanks in 0..3 {
            let (mut target, state) = line_target(&mut ctx, 4);
            target.set_frame_in_line(true).expect("on");
            for _ in 0..2 {
                line_frame(&mut ctx, &mut target, &batch).expect("frame");
            }
            for _ in 0..blanks {
                state.lock().unwrap().blank();
            }
            target
                .reconfigure(&mut ctx, MODES[1].extent)
                .expect("resize");
            target.set_frame_in_line(on_after).expect("switch");
            for _ in 0..8 {
                line_frame(&mut ctx, &mut target, &batch).expect("a frame after");
                state.lock().unwrap().blank();
            }
            target.destroy(&mut ctx);
            assert!(state.lock().unwrap().live.is_empty(), "leaked");
        }
    }
    assert_validation_clean(&ctx);
}

/// Frames, blanks, refusals, resizes, recoveries and the switch in any order:
/// no buffer the display has is drawn into, no more than two commits wait, and
/// no frame fails to go out on a display that works.
#[test]
fn a_frame_in_line_survives_any_order_of_things() {
    let Some(mut ctx) = context() else { return };
    if !exportable(&ctx) {
        return;
    }
    let batch = scene();
    let mut most = 0;
    for seed in 1..=24u32 {
        let mut random = seed.wrapping_mul(2_654_435_769);
        let mut next = |below: u32| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random % below
        };
        let (mut target, state) = line_target(&mut ctx, 2 + (seed as usize % 3));
        target.set_frame_in_line(true).expect("on");
        let mut frames = 0;
        for step in 0..40 {
            match next(20) {
                0..=10 => {
                    line_frame(&mut ctx, &mut target, &batch)
                        .unwrap_or_else(|e| unreachable!("seed {seed} step {step}: {e}"));
                    frames += 1;
                }
                11..=14 => state.lock().unwrap().blank(),
                15 => state.lock().unwrap().refuse = 1 + next(3) as usize,
                16 | 17 => {
                    let mode = MODES[next(MODES.len() as u32) as usize];
                    target.reconfigure(&mut ctx, mode.extent).expect("resize");
                }
                18 if step % 4 == 0 => {
                    ctx.mark_lost();
                    ctx.recover().expect("recover the context");
                    target.recover(&mut ctx).expect("recover the target");
                }
                _ => target.set_frame_in_line(next(3) != 0).expect("switch"),
            }
        }
        target.destroy(&mut ctx);
        let state = state.lock().unwrap();
        assert_eq!(state.commits, frames, "seed {seed}");
        assert!(state.live.is_empty(), "seed {seed}: leaked");
        most = most.max(state.most);
    }
    assert_eq!(most, 2, "no frame ever waited behind another");
    assert_validation_clean(&ctx);
}
