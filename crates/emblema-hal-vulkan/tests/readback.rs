//! Reads that nothing waits for (#633): what the caller may do with the
//! texture meanwhile, what the handle answers from another thread, and what
//! becomes of both when the context goes first. Synchronization validation
//! watches all of it.

use std::time::Duration;

use emblema_hal::{
    Batch, BlendMode, Error, Extent2D, Material, PassDescriptor, PixelFormat, TextureDescriptor,
};
use emblema_hal_vulkan::{
    DevicePreference, PendingRead, Validated, VulkanContext, VulkanTexture, MOST_PENDING_READS,
};

const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];
const SIDE: u32 = 256;
const LONG: Duration = Duration::from_secs(10);
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

fn context() -> Option<Validated> {
    Validated::new(DevicePreference::Auto).ok()
}

fn target(ctx: &mut VulkanContext) -> VulkanTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(
        Extent2D::new(SIDE, SIDE),
        PixelFormat::Rgba8Unorm,
    ))
    .expect("texture")
}

fn scene(color: [f32; 4]) -> Batch {
    let mut batch = Batch::new();
    batch
        .push(&FULL, &QUAD, Material::solid(color), BlendMode::Src)
        .expect("push");
    batch
}

fn all(pixels: &[u8], color: [u8; 4]) -> bool {
    pixels.len() == (SIDE * SIDE * 4) as usize && pixels.chunks(4).all(|p| p == color)
}

fn on_a_thread(read: PendingRead) -> emblema_hal::Result<Vec<u8>> {
    std::thread::spawn(move || read.finish())
        .join()
        .expect("the thread")
}

/// Drawing over a texture straight after its read started, by a pass that
/// clears it, leaves the bytes as they were at the call.
#[test]
fn a_texture_may_be_drawn_over_while_it_is_read() {
    let Some(mut ctx) = context() else { return };
    let mut texture = target(&mut ctx);
    for _ in 0..4 {
        for (color, bytes) in [(RED, [255, 0, 0, 255]), (BLUE, [0, 0, 255, 255])] {
            ctx.submit_batch(&mut texture, &scene(color), PassDescriptor::clear([0.0; 4]))
                .expect("draw");
            let read = ctx.read_texture_deferred(&mut texture).expect("start");
            let over = ctx
                .submit_batch_deferred(
                    &mut texture,
                    &scene([0.0, 1.0, 0.0, 1.0]),
                    PassDescriptor::clear([1.0; 4]),
                )
                .expect("draw over");
            let read = on_a_thread(read);
            // Before anything can fail: the context frees what it uses.
            ctx.retire_fence(over);
            assert!(all(&read.expect("read"), bytes));
        }
    }
    assert!(all(
        &ctx.read_texture(&mut texture).expect("read"),
        [0, 255, 0, 255]
    ));
    ctx.destroy_texture(texture);
}

/// So does writing it, and destroying it, and destroying what was drawn into
/// it by a pass that was only recorded and went with the read.
#[test]
fn a_texture_may_be_written_and_destroyed_while_it_is_read() {
    let Some(mut ctx) = context() else { return };
    let mut texture = target(&mut ctx);
    ctx.record_batch_textured(
        &mut texture,
        &scene(RED),
        PassDescriptor::clear([0.0; 4]),
        &[],
    )
    .expect("record");
    let first = ctx.read_texture_deferred(&mut texture).expect("start");
    ctx.write_texture(&mut texture, &vec![0x40; (SIDE * SIDE * 4) as usize])
        .expect("write");
    let second = ctx.read_texture_deferred(&mut texture).expect("start");
    ctx.destroy_texture(texture);

    let mut layer = target(&mut ctx);
    ctx.record_batch_textured(
        &mut layer,
        &scene(BLUE),
        PassDescriptor::clear([0.0; 4]),
        &[],
    )
    .expect("record");
    let mut other = target(&mut ctx);
    ctx.record_batch_textured(
        &mut other,
        &scene(RED),
        PassDescriptor::clear([0.0; 4]),
        &[],
    )
    .expect("record");
    let third = ctx.read_texture_deferred(&mut other).expect("start");
    // Neither recorded nor read any longer, and maybe not drawn yet either.
    ctx.destroy_texture(layer);
    ctx.destroy_texture(other);

    assert!(all(&third.finish().expect("read"), [255, 0, 0, 255]));
    assert!(all(&second.finish().expect("read"), [0x40; 4]));
    assert!(all(&first.finish().expect("read"), [255, 0, 0, 255]));
}

/// Reads have a bound, count until they are over and done with, and leave
/// nothing allocated.
#[test]
fn pending_reads_are_bounded_and_give_their_memory_back() {
    let Some(mut ctx) = context() else { return };
    let mut texture = target(&mut ctx);
    ctx.submit_batch(&mut texture, &scene(RED), PassDescriptor::clear([0.0; 4]))
        .expect("draw");
    ctx.release_pass_buffers();
    let before = ctx.memory_used();
    let mut reads: Vec<_> = (0..MOST_PENDING_READS)
        .map(|_| ctx.read_texture_deferred(&mut texture).expect("start"))
        .collect();
    assert_eq!(ctx.pending_reads(), MOST_PENDING_READS);
    assert!(matches!(
        ctx.read_texture_deferred(&mut texture),
        Err(Error::LimitExceeded { .. })
    ));

    // Asking does not use it up, and one that is over counts while its
    // handle is kept.
    let kept = reads.pop().expect("one");
    assert!(kept.wait(LONG).expect("wait"));
    assert!(kept.wait(Duration::ZERO).expect("wait"));
    ctx.finish_recorded().expect("finish");
    assert_eq!(ctx.pending_reads(), MOST_PENDING_READS);

    // Dropped or taken, each frees its place.
    drop(reads);
    ctx.finish_recorded().expect("finish");
    assert_eq!(ctx.pending_reads(), 1);
    assert!(all(&kept.finish().expect("read"), [255, 0, 0, 255]));
    ctx.finish_recorded().expect("finish");
    assert_eq!(ctx.pending_reads(), 0);
    assert_eq!(ctx.kept_readback_bytes(), u64::from(SIDE * SIDE * 4));
    ctx.release_upload_buffers();
    assert_eq!(ctx.memory_used(), before);
    ctx.destroy_texture(texture);
}

/// A handle outlives its context, and says so. Threads are asking it as the
/// context goes, which neither they nor the context may hang on.
#[test]
fn a_context_may_go_before_its_reads() {
    for asking in [false, true] {
        let Some(mut ctx) = context() else { return };
        let mut texture = target(&mut ctx);
        ctx.submit_batch(&mut texture, &scene(RED), PassDescriptor::clear([0.0; 4]))
            .expect("draw");
        let read = ctx.read_texture_deferred(&mut texture).expect("start");
        ctx.destroy_texture(texture);
        std::thread::scope(|threads| {
            for _ in 0..if asking { 3 } else { 0 } {
                threads.spawn(|| while read.wait(Duration::from_millis(1)).is_ok() {});
            }
            if asking {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(ctx);
        });
        assert!(matches!(
            read.wait(Duration::ZERO),
            Err(Error::Backend { .. })
        ));
        assert!(matches!(read.finish(), Err(Error::Backend { .. })));
    }
}

/// A lost device refuses a new read, and a recovery ends the pending ones
/// with the loss, holding nothing of the old device's for them.
#[test]
fn a_recovery_ends_the_reads_of_the_lost_device() {
    let Some(mut ctx) = context() else { return };
    let mut texture = target(&mut ctx);
    ctx.submit_batch(&mut texture, &scene(RED), PassDescriptor::clear([0.0; 4]))
        .expect("draw");
    let read = ctx.read_texture_deferred(&mut texture).expect("start");
    ctx.mark_lost();
    assert!(matches!(
        ctx.read_texture_deferred(&mut texture),
        Err(Error::DeviceLost)
    ));
    ctx.recover().expect("recover");
    assert!(matches!(read.finish(), Err(Error::DeviceLost)));
    assert!(matches!(
        ctx.read_texture_deferred(&mut texture),
        Err(Error::DeviceLost)
    ));
    ctx.destroy_texture(texture);
    assert_eq!(ctx.retired_devices(), 0);

    // And the new one reads.
    let mut texture = target(&mut ctx);
    ctx.submit_batch(&mut texture, &scene(BLUE), PassDescriptor::clear([0.0; 4]))
        .expect("draw");
    let read = ctx.read_texture_deferred(&mut texture).expect("start");
    assert!(all(&on_a_thread(read).expect("read"), [0, 0, 255, 255]));
    ctx.destroy_texture(texture);
}

/// A pass that takes the device long enough for what follows to be done while
/// it runs: about 0.3 s, by how long a small part of it takes. A fixed amount
/// is over before it is noticed on one device and takes a software driver on a
/// shared machine longer than a read waits.
fn slow(ctx: &mut VulkanContext) -> VulkanTexture {
    let (mut texture, work) = slow_work(ctx);
    record(ctx, &mut texture, &work);
    texture
}

/// What [`slow`] records, and its target. Nothing is pending after this, since
/// it waits for the device to learn how fast it is.
fn slow_work(ctx: &mut VulkanContext) -> (VulkanTexture, Batch) {
    let quads = |count: usize| {
        let mut batch = Batch::new();
        for n in 0..count {
            let color = [0.0, (n % 2) as f32 * 0.5, 0.25, 0.5];
            batch
                .push(&FULL, &QUAD, Material::solid(color), BlendMode::SrcOver)
                .expect("push");
        }
        batch
    };
    let mut texture = big(ctx);
    let clear = PassDescriptor::clear([0.0; 4]);
    // Doubled until it is long enough to be told from the submission itself,
    // and from the pipeline being built for the first.
    let mut count = 4;
    let took = loop {
        let batch = quads(count);
        let start = std::time::Instant::now();
        ctx.submit_batch(&mut texture, &batch, clear).expect("draw");
        let took = start.elapsed().as_secs_f64();
        if (took >= 0.04 && count > 4) || count >= 4096 {
            break took;
        }
        count *= 2;
    };
    let count = ((count as f64 * 0.3 / took) as usize).clamp(4, 16_000);
    (texture, quads(count))
}

/// 16 MiB.
fn big(ctx: &mut VulkanContext) -> VulkanTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(
        Extent2D::new(2048, 2048),
        PixelFormat::Rgba8Unorm,
    ))
    .expect("texture")
}

fn record(ctx: &mut VulkanContext, texture: &mut VulkanTexture, batch: &Batch) {
    ctx.record_batch_textured(texture, batch, PassDescriptor::clear([0.0; 4]), &[])
        .expect("record");
}

/// A texture two reads use goes with the later one, and one recorded into
/// since its read is not freed under either.
#[test]
fn a_destroyed_texture_is_kept_for_the_last_that_uses_it() {
    let Some(mut ctx) = context() else { return };
    let mut texture = target(&mut ctx);
    // Slow ahead of each, so that both are pending when it is destroyed.
    let (mut busy, work) = slow_work(&mut ctx);
    record(&mut ctx, &mut busy, &work);
    record(&mut ctx, &mut texture, &scene(RED));
    let first = ctx.read_texture_deferred(&mut texture).expect("start");
    record(&mut ctx, &mut busy, &work);
    let second = ctx.read_texture_deferred(&mut texture).expect("start");
    ctx.destroy_texture(texture);
    assert!(first.wait(LONG).expect("wait"));
    // Releases what the first held, with the second still under way.
    ctx.release_upload_buffers();
    assert!(all(&second.finish().expect("read"), [255, 0, 0, 255]));
    ctx.destroy_texture(busy);

    let busy = slow(&mut ctx);
    let mut texture = target(&mut ctx);
    record(&mut ctx, &mut texture, &scene(BLUE));
    let read = ctx.read_texture_deferred(&mut texture).expect("start");
    record(&mut ctx, &mut texture, &scene(RED));
    ctx.destroy_texture(texture);
    assert!(read.wait(Duration::ZERO).expect("ask"), "it waited");
    ctx.finish_recorded().expect("finish");
    assert!(all(&read.finish().expect("read"), [0, 0, 255, 255]));
    ctx.destroy_texture(busy);
}

/// What says it waits for the device waits for a read as well, and so does
/// destroying an image that is somebody else's.
#[test]
fn what_waits_for_the_device_waits_for_the_reads() {
    let Some(mut ctx) = context() else { return };
    let mut busy = slow(&mut ctx);
    let read = ctx.read_texture_deferred(&mut busy).expect("start");
    ctx.finish_recorded().expect("finish");
    assert!(read.wait(Duration::ZERO).expect("ask"));

    let mut owned = target(&mut ctx);
    ctx.submit_batch(&mut owned, &scene(RED), PassDescriptor::clear([0.0; 4]))
        .expect("draw");
    let (extent, format) = (owned.extent(), owned.format());
    // Where a pass leaves its target.
    let layout = ash::vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
    let mut wrapped = ctx.wrap_image(owned.raw_image(), extent, format, layout);
    let again = slow(&mut ctx);
    let read = ctx.read_texture_deferred(&mut wrapped).expect("start");
    ctx.destroy_texture(wrapped);
    assert!(read.wait(Duration::ZERO).expect("ask"));
    for texture in [busy, owned, again] {
        ctx.destroy_texture(texture);
    }
}

/// Textures destroyed behind a device that has fallen back are kept up to
/// twice the bound one set of recordings has, and waited for past it.
#[test]
fn what_reads_keep_of_destroyed_textures_is_bounded() {
    let Some(mut ctx) = context() else { return };
    let mut small = target(&mut ctx);
    let before = ctx.memory_used().device;
    let busy = slow(&mut ctx);
    let mut reads = Vec::new();
    for _ in 0..4 {
        let mut layers = Vec::new();
        for _ in 0..3 {
            let mut layer = big(&mut ctx);
            record(&mut ctx, &mut layer, &scene(BLUE));
            layers.push(layer);
        }
        reads.push(ctx.read_texture_deferred(&mut small).expect("start"));
        for layer in layers {
            ctx.destroy_texture(layer);
        }
        // 128 MiB may be held, and the busy one is 16 more. With no bound all
        // of it is, 192 MiB by the end.
        let held = ctx.memory_used().device - before;
        assert!(held <= 144 << 20, "{held} bytes held");
    }
    drop(reads);
    for texture in [small, busy] {
        ctx.destroy_texture(texture);
    }
}

/// One thread waiting does not hold up another that only asks.
#[test]
fn asking_does_not_wait_for_a_thread_that_waits() {
    let Some(mut ctx) = context() else { return };
    let mut busy = slow(&mut ctx);
    let read = ctx.read_texture_deferred(&mut busy).expect("start");
    std::thread::scope(|threads| {
        threads.spawn(|| assert!(read.wait(LONG).expect("wait")));
        std::thread::sleep(Duration::from_millis(5));
        let asked = std::time::Instant::now();
        let there = read.wait(Duration::ZERO).expect("ask");
        let took = asked.elapsed();
        // The read has about 0.3 s to go, for which a waiter that kept the
        // lock to itself would hold this up. An answer from before the end
        // was not held up, however long this thread was not run for.
        assert!(!there || took < Duration::from_millis(100), "{took:?}");
    });
    ctx.destroy_texture(busy);
}

/// A `gpu` texture lent to a pass that went with a read is kept for it, and
/// is not one to be read itself.
#[cfg(feature = "gpu")]
#[test]
fn a_lent_texture_outlives_the_read_that_carried_its_pass() {
    use emblema_hal::{Sampling, TileMode};
    use emblema_hal_vulkan::gpu;
    let Some(mut ctx) = context() else { return };
    let desc = gpu::TextureDescriptor::sampled(gpu::PixelFormat::R8G8B8A8Unorm, 64, 64);
    let texture = ctx.gpu_create_texture(&desc).expect("texture");
    ctx.gpu_write_texture(&texture, 0, 0, &[0x80; 64 * 64 * 4])
        .expect("write");
    let mut lent = ctx.gpu_texture_image(&texture).expect("lent");
    assert!(ctx.read_texture_deferred(&mut lent).is_err());

    let busy = slow(&mut ctx);
    let mut onto = target(&mut ctx);
    let image = Material::Image {
        to_local: [0.5, 0.0, 0.0, 0.0, 0.0, -0.5, 0.0, 0.0, 0.5, 0.5, 1.0, 0.0],
        slot: 0,
        alpha: 1.0,
        tile: [TileMode::Clamp; 2],
        sampling: Sampling::Nearest,
        source: [0.0, 0.0, 1.0, 1.0],
        tint: [1.0; 4],
    };
    let mut batch = Batch::new();
    batch
        .push(&FULL, &QUAD, image, BlendMode::Src)
        .expect("push");
    ctx.record_batch_textured(&mut onto, &batch, PassDescriptor::clear([0.0; 4]), &[&lent])
        .expect("record");
    let read = ctx.read_texture_deferred(&mut onto).expect("start");
    ctx.destroy_texture(lent);
    ctx.gpu_destroy_texture(texture);
    assert!(all(&read.finish().expect("read"), [0x80; 4]));
    ctx.destroy_texture(onto);
    ctx.destroy_texture(busy);
}

/// Dropping the context waits for the device, whose memory it frees.
#[test]
fn a_context_dropped_during_a_read_waits_for_the_device() {
    let Some(mut ctx) = context() else { return };
    let mut busy = slow(&mut ctx);
    let read = ctx.read_texture_deferred(&mut busy).expect("start");
    let under = target(&mut ctx);
    ctx.destroy_texture(under);
    ctx.destroy_texture(busy);
    // The validation layer reports what is destroyed while in use.
    drop(ctx);
    assert!(read.finish().is_err());
}
