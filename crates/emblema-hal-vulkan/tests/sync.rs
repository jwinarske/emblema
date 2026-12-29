//! Exporting GPU completion as a sync_file.
//!
//! The second of the two requirements the HAL reserved from day one. The DRM
//! presentation path attaches this descriptor to an atomic commit so the kernel
//! latches the page flip when rendering finishes, instead of the CPU waiting
//! and then committing. Without it the frame loop blocks in the middle, which
//! is a full frame of latency rather than a correctness problem — the kind of
//! regression that is easy to introduce and hard to notice.

mod common;

use emblema_hal::{
    Batch, BlendMode, ClipState, ColorFilter, Extent2D, HalFence, Material, PassDescriptor,
    PixelFormat,
};
use emblema_hal::{TextureDescriptor, FRAME_WAIT_TIMEOUT};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext};

const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

fn context() -> Option<VulkanContext> {
    match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            None
        }
    }
}

fn scene() -> Batch {
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    batch
}

fn target(ctx: &mut VulkanContext) -> emblema_hal_vulkan::VulkanTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(
        Extent2D::new(64, 64),
        PixelFormat::Rgba8Unorm,
    ))
    .expect("texture")
}

fn assert_clean(ctx: &VulkanContext) {
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "validation errors: {errors:?}");
}

#[test]
fn a_deferred_submission_returns_a_fence_that_eventually_signals() {
    let Some(mut ctx) = context() else { return };
    let mut tex = target(&mut ctx);
    let batch = scene();

    let fence = ctx
        .submit_batch_deferred(&mut tex, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("deferred submit");

    // Waiting is still available and is what a caller without fence export
    // falls back to. A timeout here would mean work was never submitted.
    assert!(
        fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"),
        "the fence never signaled"
    );
    assert!(fence.is_signaled().expect("status"));

    ctx.retire_fence(fence);
    let pixels = ctx.read_texture(&mut tex).expect("readback");
    assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

#[cfg(feature = "sync-file")]
#[test]
fn a_fence_exports_a_sync_file_before_the_work_completes() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sync.export_sync_file {
        eprintln!("skipping: this device cannot export a sync_file");
        return;
    }
    let mut tex = target(&mut ctx);
    let batch = scene();

    let fence = ctx
        .submit_batch_deferred(&mut tex, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("deferred submit");
    assert!(fence.is_exportable());

    // Exported without waiting first: that is the entire point. Waiting and
    // then exporting would produce a descriptor that is already signaled and
    // defeat the purpose of handing it to the kernel.
    match fence.export_sync_file() {
        Ok(fd) => {
            // A real, open descriptor. An invalid one fails only much later,
            // when the atomic commit rejects it.
            fd.try_clone()
                .expect("the exported sync_file is not an open descriptor");
        }
        Err(e) => {
            // The work may already have finished, in which case there is
            // nothing left to wait on and the kernel represents that as no
            // descriptor at all. That is a legitimate outcome for a trivial
            // scene on a fast device.
            let text = e.to_string();
            assert!(
                text.contains("already signaled"),
                "unexpected export failure: {text}"
            );
        }
    }

    assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(fence);
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

#[cfg(feature = "sync-file")]
#[test]
fn an_exported_sync_file_is_independent_of_the_fence_it_came_from() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sync.export_sync_file {
        return;
    }
    let mut tex = target(&mut ctx);
    let batch = scene();

    let fence = ctx
        .submit_batch_deferred(&mut tex, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("deferred submit");
    let exported = fence.export_sync_file().ok();

    assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(fence);

    // The descriptor outlives the fence, which is what handing it to another
    // process or to the kernel requires. Retiring the fence must not have
    // closed it.
    if let Some(fd) = exported {
        fd.try_clone()
            .expect("the sync_file was closed when the fence was retired");
    }

    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

/// A second export from one fence is refused, at once.
///
/// The first takes the one signal the submission gave the semaphore. Asked
/// again, RADV waited for another forever, which is where a display commit
/// made again after it failed stopped.
#[cfg(feature = "sync-file")]
#[test]
fn a_fence_exports_its_sync_file_once() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sync.export_sync_file {
        eprintln!("skipping: this device cannot export a sync_file");
        return;
    }
    let mut tex = target(&mut ctx);
    let batch = scene();

    let fence = ctx
        .submit_batch_deferred(&mut tex, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("deferred submit");
    // Whatever the first answers: with a descriptor, or that the work had
    // finished already.
    let first = fence.export_sync_file();
    for _ in 0..2 {
        let again = fence.export_sync_file();
        let text = again.expect_err("a second export was answered").to_string();
        assert!(text.contains("already exported"), "refused as: {text}");
    }
    drop(first);

    // The fence itself is untouched by any of it.
    assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(fence);
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

// Gated with the export it exercises: the exhaustion it guards against is of
// exported sync_file descriptors. The non-exporting deferred-submission paths
// are covered by the ungated tests in this file.
#[cfg(feature = "sync-file")]
#[test]
fn repeated_deferred_submissions_do_not_exhaust_resources() {
    let Some(mut ctx) = context() else { return };
    let mut tex = target(&mut ctx);
    let batch = scene();

    // Each submission holds a command buffer, a framebuffer, a view, and the
    // geometry buffers it is still reading. A frame loop does this every frame,
    // so anything not released on retire accumulates until something fails.
    for i in 0..64 {
        let fence = ctx
            .submit_batch_deferred(&mut tex, &batch, PassDescriptor::clear([0.0; 4]))
            .unwrap_or_else(|e| panic!("iteration {i}: {e}"));
        let _ = fence.export_sync_file();
        assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
        ctx.retire_fence(fence);
    }

    let pixels = ctx.read_texture(&mut tex).expect("readback");
    assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

#[test]
fn deferred_and_waiting_submission_produce_the_same_pixels() {
    let Some(mut ctx) = context() else { return };
    let batch = scene();

    let mut deferred_target = target(&mut ctx);
    let fence = ctx
        .submit_batch_deferred(
            &mut deferred_target,
            &batch,
            PassDescriptor::clear([0.0, 0.0, 1.0, 1.0]),
        )
        .expect("deferred submit");
    assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(fence);
    let deferred = ctx.read_texture(&mut deferred_target).expect("readback");
    ctx.destroy_texture(deferred_target);

    let mut waiting_target = target(&mut ctx);
    ctx.submit_batch(
        &mut waiting_target,
        &batch,
        PassDescriptor::clear([0.0, 0.0, 1.0, 1.0]),
    )
    .expect("submit");
    let waiting = ctx.read_texture(&mut waiting_target).expect("readback");
    ctx.destroy_texture(waiting_target);

    // Whether the caller waits is a scheduling decision, not a rendering one.
    assert_eq!(deferred, waiting, "deferring changed what was rendered");
    assert_clean(&ctx);
}

/// A triangle clipped to a smaller rectangle: an edge for multisampling to
/// soften and a clip for the stencil to hold.
fn clipped_scene() -> Batch {
    let mut batch = Batch::new();
    batch
        .push_with(
            &[[-0.5, -0.7], [0.6, -0.7], [0.6, 0.4], [-0.5, 0.4]],
            &QUAD,
            Material::solid([1.0; 4]),
            ColorFilter::None,
            BlendMode::Src,
            None,
            ClipState::narrow(0),
        )
        .expect("clip");
    batch
        .push_with(
            &[[-0.9, -0.9], [0.9, -0.8], [0.1, 0.9]],
            &[0, 1, 2],
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            ColorFilter::None,
            BlendMode::SrcOver,
            None,
            ClipState::content(1),
        )
        .expect("content");
    batch
}

/// `batch` at `samples`, submitted without waiting and submitted waiting.
fn deferred_and_waiting(ctx: &mut VulkanContext, batch: &Batch, samples: u32) -> [Vec<u8>; 2] {
    let pass = PassDescriptor::clear([0.0, 0.0, 1.0, 1.0]).with_samples(samples);
    let mut tex = target(ctx);
    let fence = ctx
        .submit_batch_deferred(&mut tex, batch, pass)
        .expect("deferred submit");
    assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(fence);
    let deferred = ctx.read_texture(&mut tex).expect("readback");
    ctx.destroy_texture(tex);

    let mut tex = target(ctx);
    ctx.submit_batch(&mut tex, batch, pass).expect("submit");
    let waiting = ctx.read_texture(&mut tex).expect("readback");
    ctx.destroy_texture(tex);
    [deferred, waiting]
}

#[test]
fn a_deferred_multisampled_pass_draws_what_a_waiting_one_does() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    // This was refused: the pass's multisample buffer has to outlive the
    // submission, and freeing it underneath the GPU corrupts intermittently
    // rather than failing. It travels with the fence now, and the stencil
    // buffer with it.
    for batch in [scene(), clipped_scene()] {
        let [deferred, waiting] = deferred_and_waiting(&mut ctx, &batch, 4);
        assert_eq!(deferred, waiting, "deferring changed what was rendered");
    }
    // A frame's pass at one sample with a clip, which had a stencil in its
    // render pass and none in its framebuffer.
    let [deferred, waiting] = deferred_and_waiting(&mut ctx, &clipped_scene(), 1);
    assert_eq!(deferred, waiting, "deferring changed what was rendered");
    assert_clean(&ctx);
}

#[test]
fn frames_in_flight_share_their_pass_s_buffers() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let batch = clipped_scene();
    let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);

    // Three frames in flight, as a frame loop three deep has them. Each pass
    // clears its multisample and stencil buffers and discards them, and the
    // render pass orders its writes after the last pass's, so the three use
    // one of each: at 3840x2160 and four samples that is 254 MiB where it was
    // 760. Synchronization validation is on, and is what would see a pass
    // writing them while the one before still was.
    let mut targets = [target(&mut ctx), target(&mut ctx), target(&mut ctx)];
    let mut fences = Vec::new();
    for t in &mut targets {
        fences.push(
            ctx.submit_batch_deferred(t, &batch, pass)
                .expect("submission"),
        );
        assert_eq!(ctx.pass_buffers_kept(), 2, "one color, one stencil");
    }
    // Retired out of order, and still in use until the last is.
    let last = fences.pop().expect("three");
    for fence in fences {
        ctx.retire_fence(fence);
    }
    // Given back while the third frame has them: freed when it retires.
    ctx.release_pass_buffers();
    assert_eq!(ctx.pass_buffers_kept(), 2, "still the third frame's");
    ctx.retire_fence(last);
    assert_eq!(ctx.pass_buffers_kept(), 0);

    let frames: Vec<Vec<u8>> = targets
        .iter_mut()
        .map(|t| ctx.read_texture(t).expect("readback"))
        .collect();
    assert_eq!(frames[0], frames[1]);
    assert_eq!(frames[0], frames[2]);
    // And with them kept, a deferred pass still draws what a waiting one does.
    let [deferred, waiting] = deferred_and_waiting(&mut ctx, &batch, 4);
    assert_eq!(deferred, waiting);
    for t in targets {
        ctx.destroy_texture(t);
    }
    assert_clean(&ctx);
}

/// Passes into targets of one size and three formats, in flight together, go
/// through one multisample buffer's memory and draw what each draws through a
/// buffer of its own. Core validation watches the images bound to one memory.
/// Synchronization validation does not follow a write through one of them to
/// the next (seen on RADV): what orders the passes is that the render pass's
/// dependency names stages and accesses, and no image.
#[test]
fn formats_of_one_texel_size_share_a_multisample_buffer() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let batch = clipped_scene();
    let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
    let size = Extent2D::new(64, 64);
    let formats = [
        PixelFormat::Rgba8Unorm,
        PixelFormat::Rgb10A2Unorm,
        PixelFormat::Bgra8Unorm,
    ];
    let mut targets = formats.map(|format| {
        ctx.create_texture(&TextureDescriptor::offscreen(size, format))
            .expect("texture")
    });

    // Each alone, through a buffer made for it.
    let mut alone = Vec::new();
    for t in &mut targets {
        ctx.release_pass_buffers();
        ctx.submit_batch(t, &batch, pass).expect("draw");
        assert_eq!(ctx.pass_buffers_kept(), 2, "one color, one stencil");
        alone.push(ctx.read_texture(t).expect("readback"));
    }
    ctx.release_pass_buffers();

    ctx.submit_batch(&mut targets[0], &batch, pass)
        .expect("draw");
    let one = (
        ctx.memory_used().device,
        ctx.lazily_allocated_pass_buffer_bytes(),
    );
    for _ in 0..3 {
        let mut fences = Vec::new();
        for t in &mut targets {
            fences.push(
                ctx.submit_batch_deferred(t, &batch, pass)
                    .expect("submission"),
            );
        }
        assert_eq!(ctx.pass_buffers_kept(), 2, "one color, one stencil");
        for fence in fences {
            ctx.retire_fence(fence);
        }
        let now = (
            ctx.memory_used().device,
            ctx.lazily_allocated_pass_buffer_bytes(),
        );
        assert_eq!(now, one, "no memory for the other two formats");
        for (t, alone) in targets.iter_mut().zip(&alone) {
            assert!(ctx.read_texture(t).expect("readback") == *alone);
        }
    }

    // Given back with a frame in flight that draws through an image of the
    // second kind: freed, with the memory, when that retires.
    let fence = ctx
        .submit_batch_deferred(&mut targets[1], &batch, pass)
        .expect("submission");
    ctx.release_pass_buffers();
    assert_eq!(ctx.pass_buffers_kept(), 2);
    ctx.retire_fence(fence);
    assert_eq!(ctx.pass_buffers_kept(), 0);
    assert_eq!(ctx.lazily_allocated_pass_buffer_bytes(), 0);

    // A texel of another size has a buffer of its own.
    let mut wide = ctx
        .create_texture(&TextureDescriptor::offscreen(
            size,
            PixelFormat::Rgba16Float,
        ))
        .expect("texture");
    ctx.submit_batch(&mut targets[0], &batch, pass)
        .expect("draw");
    ctx.submit_batch(&mut wide, &batch, pass).expect("draw");
    assert_eq!(ctx.pass_buffers_kept(), 3, "two colors, one stencil");
    ctx.destroy_texture(wide);
    for t in targets {
        ctx.destroy_texture(t);
    }
    assert_clean(&ctx);
}

/// Frames drawn in part, through buffers of a part's size, for longer than an
/// idle buffer is kept; and how many buffers are left then, with the part's.
fn parts_only(ctx: &mut VulkanContext, part: &mut emblema_hal_vulkan::VulkanTexture) -> usize {
    let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
    let until = std::time::Instant::now() + std::time::Duration::from_millis(1100);
    let mut drawn = 0;
    while drawn < 70 || std::time::Instant::now() < until {
        ctx.submit_batch(part, &clipped_scene(), pass)
            .expect("draw");
        drawn += 1;
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Buffers are freed as a submission finishes, so one after the time is up.
    ctx.submit_batch(part, &clipped_scene(), pass)
        .expect("draw");
    ctx.pass_buffers_kept()
}

/// A target's own buffers stay for the next whole frame where the caller holds
/// them, and go as they did where it does not, or no longer does.
#[test]
fn a_target_s_buffers_are_held_while_parts_are_drawn() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
    let mut whole = target(&mut ctx);
    let mut part = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(32, 16),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    let batch = clipped_scene();
    let mut draw = |ctx: &mut VulkanContext| {
        ctx.submit_batch(&mut whole, &batch, pass).expect("draw");
        ctx.read_texture(&mut whole).expect("readback")
    };

    let first = draw(&mut ctx);
    assert_eq!(parts_only(&mut ctx, &mut part), 2, "the part's alone");

    // Held before a whole frame has made them: nothing is made for it.
    ctx.release_pass_buffers();
    let hold = ctx.hold_pass_buffers(Extent2D::new(64, 64), PixelFormat::Rgba8Unorm);
    assert_eq!(ctx.pass_buffers_kept(), 0);
    draw(&mut ctx);
    assert_eq!(parts_only(&mut ctx, &mut part), 4, "and the target's");
    assert!(draw(&mut ctx) == first);
    assert_eq!(ctx.pass_buffers_kept(), 4, "none made for the last");

    // Of another size, or let go of, they are not kept.
    let other = ctx.hold_pass_buffers(Extent2D::new(64, 65), PixelFormat::Rgba8Unorm);
    drop(hold);
    assert_eq!(parts_only(&mut ctx, &mut part), 2);
    drop(other);

    // Given back when asked for, held or not.
    let _hold = ctx.hold_pass_buffers(Extent2D::new(64, 64), PixelFormat::Rgba8Unorm);
    draw(&mut ctx);
    ctx.release_pass_buffers();
    assert_eq!(ctx.pass_buffers_kept(), 0);

    ctx.destroy_texture(whole);
    ctx.destroy_texture(part);
    // On a new device too.
    ctx.recover().expect("recover");
    let mut part = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(32, 16),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    let mut whole = target(&mut ctx);
    ctx.submit_batch(&mut whole, &batch, pass).expect("draw");
    assert_eq!(parts_only(&mut ctx, &mut part), 4);
    ctx.destroy_texture(whole);
    ctx.destroy_texture(part);
    assert_clean(&ctx);
}

/// Also where the buffer is over half a memory block, and so has memory of its
/// own: that may not be allocated for its first image alone.
#[test]
fn a_multisample_buffer_with_memory_of_its_own_is_shared_too() {
    let config = ContextConfig {
        validation: true,
        ..Default::default()
    };
    let blocks = emblema_hal::MemoryBlocks {
        device: 16 << 20,
        host: 16 << 20,
    };
    let Ok(mut ctx) = VulkanContext::with_memory(config, blocks) else {
        return;
    };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
    // 12.5 MiB at four samples, and a target of 3.1 in a block.
    let mut targets = [PixelFormat::Rgb10A2Unorm, PixelFormat::Rgba8Unorm].map(|format| {
        ctx.create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(1024, 800),
            format,
        ))
        .expect("texture")
    });
    let own = ctx.dedicated_allocations();
    ctx.submit_batch(&mut targets[0], &scene(), pass)
        .expect("draw");
    // Unless it is lazily allocated, which is outside the blocks.
    if ctx.lazily_allocated_pass_buffer_bytes() == 0 {
        assert_eq!(ctx.dedicated_allocations(), own + 1);
    }
    let (used, count) = (ctx.memory_used().device, ctx.dedicated_allocations());
    ctx.submit_batch(&mut targets[1], &scene(), pass)
        .expect("draw");
    assert_eq!(ctx.pass_buffers_kept(), 1, "one memory for the two");
    assert_eq!(ctx.memory_used().device, used);
    assert_eq!(ctx.dedicated_allocations(), count);
    for t in targets {
        let mut t = t;
        let pixels = ctx.read_texture(&mut t).expect("readback");
        let red = match t.format() {
            PixelFormat::Rgba8Unorm => [255, 0, 0, 255],
            _ => [255, 3, 0, 192],
        };
        assert!(pixels.chunks(4).all(|p| p == red), "{:?}", t.format());
        ctx.destroy_texture(t);
    }
    ctx.release_pass_buffers();
    assert_eq!(ctx.dedicated_allocations(), own);
    assert_clean(&ctx);
}

#[test]
fn a_deferred_multisampled_pass_that_does_not_clear_is_refused() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let mut tex = target(&mut ctx);
    // As the waiting form refuses it: there is no reverse of a resolve to
    // seed the multisample buffer with what the target held.
    let result = ctx.submit_batch_deferred(
        &mut tex,
        &scene(),
        PassDescriptor::preserve().with_samples(4),
    );
    assert!(result.is_err());
    assert_eq!(ctx.pass_buffers_kept(), 0);
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

#[test]
fn retiring_one_frame_does_not_free_another_frame_s_resources() {
    let Some(mut ctx) = context() else { return };
    let batch = scene();

    // Every other test here retires a fence before submitting again, so only
    // one submission is ever outstanding. A frame loop that runs two frames
    // deep does not, and that is a different thing: the resources a submission
    // is reading have to belong to *that* submission rather than to a list the
    // context drains whenever any fence retires.
    //
    // This is the shape that broke. Buffers were retained on the context, so
    // retiring the first frame released the second frame's geometry while the
    // GPU was still reading it — which renders correctly right up until the
    // memory is reused, and is reported by nothing but the validation layer.
    let mut first_target = target(&mut ctx);
    let mut second_target = target(&mut ctx);

    let first = ctx
        .submit_batch_deferred(&mut first_target, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("first submission");
    let second = ctx
        .submit_batch_deferred(&mut second_target, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("second submission");

    // Retired in order, with the second still in flight when the first goes.
    assert!(first.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(first);
    assert!(second.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(second);

    // Both frames drew what they were asked to, which is what says the geometry
    // survived long enough to be read.
    for tex in [&mut first_target, &mut second_target] {
        let pixels = ctx.read_texture(tex).expect("readback");
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    }
    ctx.destroy_texture(first_target);
    ctx.destroy_texture(second_target);
    assert_clean(&ctx);
}

#[test]
fn frames_may_be_retired_out_of_the_order_they_were_submitted() {
    let Some(mut ctx) = context() else { return };
    let batch = scene();
    // Nothing requires a caller to retire in submission order, and a target
    // holding a slot per frame retires whichever slot comes round next. This
    // pins that the API allows it and stays clean.
    //
    // It is the weaker of the two: run against the shared release list this
    // replaced, it passed, because by the time the newer frame completes the
    // older one has as well. The test above is the one that reproduces that
    // defect, and this one is here because the ordering it permits is worth
    // stating rather than because it catches anything on its own.
    let mut first_target = target(&mut ctx);
    let mut second_target = target(&mut ctx);

    let first = ctx
        .submit_batch_deferred(&mut first_target, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("first submission");
    let second = ctx
        .submit_batch_deferred(&mut second_target, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("second submission");

    assert!(second.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(second);
    assert!(first.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
    ctx.retire_fence(first);

    for tex in [&mut first_target, &mut second_target] {
        let pixels = ctx.read_texture(tex).expect("readback");
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    }
    ctx.destroy_texture(first_target);
    ctx.destroy_texture(second_target);
    assert_clean(&ctx);
}

#[cfg(feature = "sync-file")]
#[test]
fn an_exported_sync_file_actually_signals() {
    let Some(mut ctx) = context() else { return };
    // Everything else here checks that a sync_file can be exported and that it
    // outlives the fence it came from. Nothing checked the property the whole
    // export exists for: that it *signals* when the work completes.
    //
    // That gap matters because a display commit carrying one waits on it. A
    // sync_file that never signals produces a flip that never lands — a frame
    // loop that stops, with nothing in the rendered output to say why.
    let batch = scene();
    let mut tex = target(&mut ctx);
    let fence = ctx
        .submit_batch_deferred(&mut tex, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("deferred submission");

    let Ok(fd) = fence.export_sync_file() else {
        eprintln!("skipping: this device cannot export a sync_file");
        ctx.retire_fence(fence);
        ctx.destroy_texture(tex);
        return;
    };

    // A signaled sync_file becomes readable. Polling is how anything else
    // waiting on one finds out, including the kernel when it latches a flip.
    let borrowed = std::os::fd::AsFd::as_fd(&fd);
    let mut fds = [rustix::event::PollFd::new(
        &borrowed,
        rustix::event::PollFlags::IN,
    )];
    let ready = rustix::event::poll(
        &mut fds,
        Some(&rustix::event::Timespec {
            tv_sec: 2,
            tv_nsec: 0,
        }),
    )
    .expect("poll");
    assert!(
        ready > 0,
        "the exported sync_file never signaled, so anything waiting on it \
         — a display commit above all — would wait forever"
    );

    ctx.retire_fence(fence);
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}

/// With nothing to draw a pass still clears, or keeps, and still has a fence.
#[test]
fn a_deferred_pass_that_draws_nothing_clears_or_keeps_the_target() {
    // First on a new context, where no pipeline has been built yet.
    let Some(mut ctx) = context() else { return };
    let mut tex = target(&mut ctx);
    let red = [1.0, 0.0, 0.0, 1.0];
    for pass in [PassDescriptor::clear(red), PassDescriptor::preserve()] {
        let fence = ctx
            .submit_batch_deferred(&mut tex, &Batch::new(), pass)
            .expect("nothing to draw");
        assert!(fence.wait(std::time::Duration::from_secs(5)).expect("wait"));
        ctx.retire_fence(fence);
        let pixels = ctx.read_texture(&mut tex).expect("read");
        assert!(
            pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]),
            "{pass:?}: {:?}",
            &pixels[..4]
        );
    }
    ctx.destroy_texture(tex);
    assert_clean(&ctx);
}
