//! A frame with layers reaches the GPU once, and draws what it drew when each
//! layer was waited for.
//!
//! Validation is on throughout, synchronization validation with it, which is
//! what would see a pass reading a layer before it was finished. A picture
//! alone would not: a driver that happens to run passes in order draws the
//! right one with the barrier missing.

use emblema_core::execute::Transient;
use emblema_core::{
    execute, execute_deferred, execute_layers, execute_recorded, resolve_sources, Canvas, Color,
    GradientStop, Layer, Paint, Recording, Rect,
};
use emblema_geometry::{Path, PathBuilder};
use emblema_hal::{Extent2D, HalFence, PixelFormat, TextureDescriptor, FRAME_WAIT_TIMEOUT};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanHal, VulkanTexture};
use glam::Vec2;

const EXTENT: Extent2D = Extent2D {
    width: 128,
    height: 128,
};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color::srgb(r, g, b, 1.0)
}

/// A triangle, which is drawn multisampled; a circle or a rectangle is not.
fn triangle(at: Vec2, size: f32) -> Path {
    let mut path = PathBuilder::new();
    path.move_to(at)
        .line_to(at + Vec2::new(size, 0.2 * size))
        .line_to(at + Vec2::new(0.4 * size, size))
        .close();
    path.build()
}

fn context() -> Option<Validated> {
    Validated::new(DevicePreference::Auto)
        .map_err(|e| eprintln!("skipping: no Vulkan device ({e})"))
        .ok()
}

/// Layers side by side and one inside another, one blurred, and a gradient of
/// enough stops to be baked into a texture and drawn inside a layer.
fn frame(samples: u32, shift: f32) -> Recording {
    let mut canvas = Canvas::new(EXTENT).with_samples(samples);
    canvas.clear(rgb(0.1, 0.2, 0.3));
    let stops = (0..24)
        .map(|i| {
            let t = i as f32 / 23.0;
            GradientStop::new(rgb(t, 1.0 - t, (i % 3) as f32 / 2.0), t)
        })
        .collect();
    let ramp = Paint::linear_gradient(Vec2::ZERO, Vec2::new(100.0, 70.0), stops);
    canvas.save_layer(Layer::opacity(0.7));
    canvas
        .draw_rect(Rect::new(8.0, 8.0, 100.0, 100.0), &ramp)
        .expect("ramp");
    canvas.save_layer(Layer::opacity(0.5));
    canvas
        .draw_circle(
            Vec2::new(60.0 + shift, 60.0),
            30.0,
            &Paint::fill(rgb(1.0, 1.0, 0.0)),
        )
        .expect("circle");
    canvas.restore();
    canvas.restore();
    for i in 0..4 {
        let at = 10.0 + 25.0 * i as f32;
        canvas.save_layer(Layer::opacity(0.6).with_blur(if i == 2 { 3.0 } else { 0.0 }));
        canvas
            .draw_circle(
                Vec2::new(at, 90.0),
                20.0,
                &Paint::fill(rgb(0.2 * i as f32, 0.4, 1.0)),
            )
            .expect("circle");
        canvas
            .draw_path(
                &triangle(Vec2::new(at, 70.0), 24.0),
                &Paint::fill(rgb(1.0, 0.1 * i as f32, 0.0)),
            )
            .expect("triangle");
        canvas.restore();
    }
    let recording = canvas.finish();
    assert!(recording.passes.len() >= 7, "{}", recording.passes.len());
    let multisampled = recording
        .passes
        .iter()
        .filter(|p| p.descriptor.samples == samples);
    assert!(
        multisampled.count() >= 4,
        "layers are not drawn at {samples}"
    );
    assert!(!recording.ramps.is_empty(), "the gradient was not baked");
    recording
}

fn surface(ctx: &mut Validated) -> VulkanTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(
        EXTENT,
        PixelFormat::Rgba8Unorm,
    ))
    .expect("surface")
}

/// The frame with every pass submitted and waited for by itself.
fn waited_for(ctx: &mut Validated, recording: &Recording) -> Vec<u8> {
    let mut transient = Transient::<VulkanHal> {
        layers: Vec::new(),
        ramps: Vec::new(),
    };
    for ramp in &recording.ramps {
        let mut texture = ctx
            .create_texture(&TextureDescriptor::sampled(
                Extent2D::new((ramp.texels.len() / 8) as u32, 1),
                PixelFormat::Rgba16Float,
            ))
            .expect("ramp");
        ctx.write_texture(&mut texture, &ramp.texels)
            .expect("write");
        transient.ramps.push(texture);
    }
    let mut target = surface(ctx);
    let (root, layers) = recording.passes.split_last().expect("a root");
    for pass in layers {
        let table = resolve_sources::<VulkanHal>(pass, &[], &transient).expect("sources");
        let mut layer = ctx
            .create_texture(&TextureDescriptor::offscreen(
                pass.extent,
                PixelFormat::Rgba8Unorm.intermediate(),
            ))
            .expect("layer");
        ctx.submit_batch_textured(&mut layer, &pass.batch, pass.descriptor, &table)
            .expect("layer pass");
        transient.layers.push(layer);
    }
    let table = resolve_sources::<VulkanHal>(root, &[], &transient).expect("sources");
    ctx.submit_batch_textured(&mut target, &root.batch, root.descriptor, &table)
        .expect("root pass");
    let pixels = ctx.read_texture(&mut target).expect("read");
    transient.destroy(ctx);
    ctx.destroy_texture(target);
    pixels
}

fn samples_of(ctx: &Validated) -> Vec<u32> {
    [1, 4]
        .into_iter()
        .filter(|n| ctx.capabilities().sample_counts.supports(*n))
        .collect()
}

#[test]
fn a_frame_with_layers_is_one_submission() {
    let Some(mut ctx) = context() else { return };
    for samples in samples_of(&ctx) {
        let recording = frame(samples, 0.0);
        let want = waited_for(&mut ctx, &recording);
        let mut target = surface(&mut ctx);

        // Twice, so that the second finds what the first kept. What a context
        // makes once was made above, with a submission of its own.
        for _ in 0..2 {
            let before = ctx.submissions();
            execute::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
            let made = ctx.submissions() - before;
            assert_eq!(made, 1, "{} passes", recording.passes.len());
            assert_eq!(ctx.read_texture(&mut target).expect("read"), want);
        }

        let before = ctx.submissions();
        let (fence, transient) =
            execute_deferred::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
        assert_eq!(ctx.submissions() - before, 1);
        assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
        ctx.retire_fence(fence);
        transient.destroy(&mut ctx);
        assert_eq!(ctx.read_texture(&mut target).expect("read"), want);
        ctx.destroy_texture(target);
    }
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A frame recorded whole submits nothing by itself, and goes with a read that
/// does not wait. All it drew with can be destroyed before that and after.
#[test]
fn a_recorded_frame_goes_with_the_read_that_follows() {
    let Some(mut ctx) = context() else { return };
    for samples in samples_of(&ctx) {
        let recording = frame(samples, 0.0);
        let want = waited_for(&mut ctx, &recording);
        for _ in 0..3 {
            let mut target = surface(&mut ctx);
            let before = ctx.submissions();
            execute_recorded::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
            assert_eq!(ctx.submissions(), before, "recording it submitted");
            let read = ctx.read_texture_deferred(&mut target).expect("start");
            assert_eq!(ctx.submissions() - before, 1);
            ctx.destroy_texture(target);
            assert_eq!(read.finish().expect("read"), want);
        }
        // An image it draws, destroyed as soon as it is recorded.
        for _ in 0..2 {
            let mut target = surface(&mut ctx);
            let image = filled(&mut ctx, 120);
            execute_recorded::<VulkanHal>(&mut ctx, &mut target, &image_pass(), &[&image])
                .expect("frame");
            ctx.destroy_texture(image);
            let read = ctx.read_texture_deferred(&mut target).expect("start");
            ctx.destroy_texture(target);
            assert_eq!(read.finish().expect("read")[0], 120);
        }
        // Drawn over before anything ran, and then given up.
        let mut target = surface(&mut ctx);
        execute_recorded::<VulkanHal>(&mut ctx, &mut target, &frame(samples, 18.0), &[])
            .expect("under");
        execute_recorded::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("over");
        assert_eq!(ctx.read_texture(&mut target).expect("read"), want);
        execute_recorded::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
        ctx.destroy_texture(target);
    }
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

#[test]
fn frames_with_layers_can_be_in_flight_together() {
    let Some(mut ctx) = context() else { return };
    for samples in samples_of(&ctx) {
        let recordings = [0.0, 9.0, 18.0].map(|shift| frame(samples, shift));
        let mut targets = [0; 3].map(|_| surface(&mut ctx));
        let mut frames = Vec::new();
        for (target, recording) in targets.iter_mut().zip(&recordings) {
            frames.push(
                execute_deferred::<VulkanHal>(&mut ctx, target, recording, &[]).expect("frame"),
            );
        }
        // Newest first, so that retiring one can't lean on the ones before it.
        for (fence, transient) in frames.into_iter().rev() {
            ctx.retire_fence(fence);
            transient.destroy(&mut ctx);
        }
        for (mut target, recording) in targets.into_iter().zip(&recordings) {
            let got = ctx.read_texture(&mut target).expect("read");
            assert_eq!(got, waited_for(&mut ctx, recording));
            ctx.destroy_texture(target);
        }
    }
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

#[test]
fn layers_no_root_followed_can_still_be_read_or_thrown_away() {
    let Some(mut ctx) = context() else { return };
    let recording = frame(1, 0.0);
    let format = PixelFormat::Rgba8Unorm.intermediate();

    // Thrown away, as a caller does whose root failed: what is recorded reads
    // them still, and keeps them until it has run.
    execute_layers::<VulkanHal>(&mut ctx, &recording, &[], format)
        .expect("layers")
        .destroy(&mut ctx);

    // Read back, which takes them to the GPU ahead of the copy.
    let mut transient =
        execute_layers::<VulkanHal>(&mut ctx, &recording, &[], format).expect("layers");
    let pixels = ctx.read_texture(&mut transient.layers[0]).expect("read");
    assert!(pixels.iter().any(|b| *b != 0), "the layer was never drawn");
    transient.destroy(&mut ctx);

    // Run by itself, for a caller about to use the queue some other way.
    let left = execute_layers::<VulkanHal>(&mut ctx, &recording, &[], format).expect("layers");
    ctx.finish_recorded().expect("finish");
    let before = ctx.submissions();
    ctx.finish_recorded().expect("nothing left");
    assert_eq!(ctx.submissions(), before, "an empty submission was made");
    left.destroy(&mut ctx);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

#[test]
fn an_empty_layer_costs_no_submission_of_its_own() {
    let Some(mut ctx) = context() else { return };
    let mut canvas = Canvas::new(EXTENT).with_samples(1);
    canvas.clear(rgb(0.1, 0.2, 0.3));
    for _ in 0..3 {
        canvas.save_layer(Layer::opacity(0.5));
        canvas.restore();
    }
    canvas
        .draw_circle(Vec2::splat(64.0), 30.0, &Paint::fill(rgb(1.0, 1.0, 0.0)))
        .expect("circle");
    let recording = canvas.finish();
    let mut target = surface(&mut ctx);
    execute::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("warm");
    let want = waited_for(&mut ctx, &recording);
    let before = ctx.submissions();
    execute::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
    assert_eq!(ctx.submissions() - before, 1);
    assert_eq!(ctx.read_texture(&mut target).expect("read"), want);
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// Each size of multisampled layer needs a buffer of its own until the frame
/// is done, which a board has no memory for without end.
#[test]
fn layers_of_many_sizes_hold_only_so_many_buffers() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let of_sizes = |sizes: u32| {
        let mut canvas = Canvas::new(EXTENT).with_samples(4);
        canvas.clear(rgb(0.1, 0.2, 0.3));
        for i in 0..sizes {
            let side = 40.0 + 6.0 * i as f32;
            canvas.save_layer_bounds(Layer::opacity(0.8), Rect::new(4.0, 4.0, side, side));
            canvas
                .draw_path(
                    &triangle(Vec2::splat(6.0), side - 8.0),
                    &Paint::fill(rgb(i as f32 / 12.0, 1.0, 0.0)),
                )
                .expect("triangle");
            canvas.restore();
        }
        canvas.finish()
    };
    let mut target = surface(&mut ctx);
    for (sizes, submissions) in [(4, 1), (6, 1), (12, 2)] {
        let recording = of_sizes(sizes);
        let want = waited_for(&mut ctx, &recording);
        ctx.release_pass_buffers();
        let before = ctx.submissions();
        let (fence, transient) =
            execute_deferred::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
        assert_eq!(ctx.submissions() - before, submissions, "{sizes} sizes");
        assert!(ctx.pass_buffers_kept() <= 11, "{}", ctx.pass_buffers_kept());
        ctx.retire_fence(fence);
        transient.destroy(&mut ctx);
        assert_eq!(ctx.read_texture(&mut target).expect("read"), want);
    }
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A frame's multisample buffers are the next frame's, however many sizes its
/// layers have, and are given back once frames have done without them.
#[test]
fn a_frame_of_many_sizes_makes_its_buffers_once() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let of_sizes = |first: u32, sizes: u32| {
        let mut canvas = Canvas::new(EXTENT).with_samples(4);
        canvas.clear(rgb(0.1, 0.2, 0.3));
        for i in first..first + sizes {
            let side = 40.0 + 6.0 * i as f32;
            canvas.save_layer_bounds(Layer::opacity(0.8), Rect::new(4.0, 4.0, side, side));
            canvas
                .draw_path(
                    &triangle(Vec2::splat(6.0), side - 8.0),
                    &Paint::fill(rgb(i as f32 / 12.0, 1.0, 0.0)),
                )
                .expect("triangle");
            canvas.restore();
        }
        canvas.finish()
    };
    let mut target = surface(&mut ctx);
    let many = of_sizes(0, 5);
    execute::<VulkanHal>(&mut ctx, &mut target, &many, &[]).expect("frame");
    let first = ctx.read_texture(&mut target).expect("read");
    let kept = ctx.pass_buffers_kept();
    assert!(kept >= 5, "one for each size: {kept}");
    for _ in 0..3 {
        execute::<VulkanHal>(&mut ctx, &mut target, &many, &[]).expect("frame");
        assert_eq!(ctx.pass_buffers_kept(), kept);
    }
    assert_eq!(ctx.read_texture(&mut target).expect("read"), first);
    // Other sizes take the places of these, and do not add to them without
    // end.
    execute::<VulkanHal>(&mut ctx, &mut target, &of_sizes(5, 5), &[]).expect("frame");
    let after = ctx.pass_buffers_kept();
    assert!(after <= kept + 2, "{after} after {kept}");
    // One size from here on, and the others go: not for the submissions
    // alone, which a page of images makes as many of between two frames, but
    // once they have gone on for a second.
    let one = of_sizes(5, 1);
    let mut frames = |ctx: &mut Validated| {
        for _ in 0..70 {
            execute::<VulkanHal>(ctx, &mut target, &one, &[]).expect("frame");
        }
    };
    let start = std::time::Instant::now();
    frames(&mut ctx);
    let soon = ctx.pass_buffers_kept();
    if start.elapsed() < std::time::Duration::from_secs(1) {
        assert!(soon > 2, "{soon} left after {:?}", start.elapsed());
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    frames(&mut ctx);
    let left = ctx.pass_buffers_kept();
    assert!(left <= 2, "the root's and the layer's, not {left}");
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// An upload and then a pass that clears the same texture: the pass has to
/// wait for the copy, though it reads nothing of it.
#[test]
fn a_pass_recorded_after_an_upload_is_ordered_after_it() {
    let Some(mut ctx) = context() else { return };
    let recording = frame(1, 0.0);
    let pass = recording.passes.iter().find(|p| p.sources.is_empty());
    let pass = pass.expect("a pass that samples nothing");
    let mut target = surface(&mut ctx);
    let bytes = vec![7; (EXTENT.width * EXTENT.height * 4) as usize];
    let mut draw = |ctx: &mut Validated, upload: bool| {
        if upload {
            ctx.record_write_texture(&mut target, &bytes)
                .expect("write");
        }
        ctx.record_batch_textured(&mut target, &pass.batch, pass.descriptor, &[])
            .expect("pass");
        ctx.read_texture(&mut target).expect("read")
    };
    // Once without, since a context's first pass makes things of its own and
    // waits for them, which would order the copy whatever the pass said.
    let want = draw(&mut ctx, false);
    assert_eq!(draw(&mut ctx, true), want);
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// One pass that draws an image over everything, and what it leaves.
fn image_pass() -> Recording {
    let all = Rect::new(0.0, 0.0, 128.0, 128.0);
    let mut canvas = Canvas::new(EXTENT).with_samples(1);
    canvas.clear(rgb(0.0, 0.0, 0.0));
    canvas.draw_rect(all, &Paint::image(0, all)).expect("image");
    canvas.finish()
}

fn filled(ctx: &mut Validated, value: u8) -> VulkanTexture {
    let mut texture = ctx
        .create_texture(&TextureDescriptor::sampled(EXTENT, PixelFormat::Rgba8Unorm))
        .expect("image");
    let bytes = vec![value; (EXTENT.width * EXTENT.height * 4) as usize];
    ctx.record_write_texture(&mut texture, &bytes)
        .expect("write");
    texture
}

/// What a frame loop does that uploads before it lets an earlier frame's
/// layers go: nothing recorded uses those, so there is nothing to wait for.
#[test]
fn destroying_what_nothing_recorded_uses_submits_nothing() {
    let Some(mut ctx) = context() else { return };
    let recording = image_pass();
    let pass = recording.root();
    let mut target = surface(&mut ctx);
    let warm = filled(&mut ctx, 255);
    ctx.submit_batch_textured(&mut target, &pass.batch, pass.descriptor, &[&warm])
        .expect("warm");
    ctx.destroy_texture(warm);

    let old = surface(&mut ctx);
    let before = ctx.submissions();
    let image = filled(&mut ctx, 200);
    ctx.destroy_texture(old);
    assert_eq!(ctx.submissions(), before, "an unrelated texture waited");
    ctx.submit_batch_textured(&mut target, &pass.batch, pass.descriptor, &[&image])
        .expect("draw");
    assert_eq!(ctx.submissions() - before, 1, "the upload went by itself");
    let pixels = ctx.read_texture(&mut target).expect("read");
    assert_eq!(pixels[0], 200);
    ctx.destroy_texture(image);
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// Destroyed while recorded work reads it, writes it and draws into it, a
/// texture lasts until that has run, by a wait and by a fence alike.
#[test]
fn a_texture_destroyed_while_recorded_lasts_until_that_has_run() {
    let Some(mut ctx) = context() else { return };
    let recording = image_pass();
    let pass = recording.root();
    let mut target = surface(&mut ctx);
    let warm = filled(&mut ctx, 255);
    ctx.submit_batch_textured(&mut target, &pass.batch, pass.descriptor, &[&warm])
        .expect("warm");
    ctx.destroy_texture(warm);

    for by_fence in [false, true] {
        let value = if by_fence { 90 } else { 180 };
        let before = ctx.submissions();
        let image = filled(&mut ctx, value);
        let mut between = surface(&mut ctx);
        ctx.record_batch_textured(&mut between, &pass.batch, pass.descriptor, &[&image])
            .expect("first");
        ctx.destroy_texture(image);
        ctx.record_batch_textured(&mut target, &pass.batch, pass.descriptor, &[&between])
            .expect("second");
        ctx.destroy_texture(between);
        // Uploaded and never drawn.
        let unused = filled(&mut ctx, 1);
        ctx.destroy_texture(unused);
        assert_eq!(ctx.submissions(), before, "destroying one submitted");
        if by_fence {
            let mut other = surface(&mut ctx);
            let fence = ctx
                .submit_batch_deferred(&mut other, &emblema_hal::Batch::new(), pass.descriptor)
                .expect("deferred");
            assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
            ctx.retire_fence(fence);
            ctx.destroy_texture(other);
        } else {
            ctx.finish_recorded().expect("finish");
        }
        assert_eq!(ctx.submissions() - before, 1);
        let pixels = ctx.read_texture(&mut target).expect("read");
        assert!(
            pixels.chunks(4).all(|p| p[0] == value),
            "{:?}",
            &pixels[..4]
        );
    }
    ctx.destroy_texture(target);

    // And where nothing ever submits them, they go with the context.
    let left = filled(&mut ctx, 1);
    ctx.destroy_texture(left);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A caller that uploads, destroys and never submits does not gather them
/// without end.
#[test]
fn only_so_much_is_held_for_what_is_recorded() {
    let Some(mut ctx) = context() else { return };
    let size = Extent2D::new(1024, 1024);
    let bytes = vec![9; 4 << 20];
    // What one takes, which is the driver's to say: it may pad an image, or keep
    // something beside it.
    let desc = TextureDescriptor::sampled(size, PixelFormat::Rgba8Unorm);
    let empty = ctx.memory_used().device;
    let one = ctx.create_texture(&desc).expect("image");
    let each = ctx.memory_used().device - empty;
    ctx.destroy_texture(one);
    // 64 MiB, or a thirty-second of the memory of a device that has less than
    // 2 GiB of it.
    let most = match ctx.capabilities().gpu.device_local_memory {
        0 => 64 << 20,
        heap => (heap / 32).min(64 << 20),
    };
    let fit = most / each;
    assert!(fit <= 16, "{each} bytes each");
    let before = ctx.submissions();
    for i in 0..=fit {
        assert_eq!(ctx.submissions(), before, "waited at {i}");
        let mut texture = ctx.create_texture(&desc).expect("image");
        ctx.record_write_texture(&mut texture, &bytes)
            .expect("write");
        ctx.destroy_texture(texture);
    }
    assert_eq!(
        ctx.submissions() - before,
        1,
        "more than {most} bytes were held"
    );

    // Small ones by their number.
    ctx.finish_recorded().expect("finish");
    let before = ctx.submissions();
    for i in 0..65 {
        assert_eq!(ctx.submissions(), before, "waited at {i}");
        let small = filled(&mut ctx, 1);
        ctx.destroy_texture(small);
    }
    assert_eq!(ctx.submissions() - before, 1, "more than 64 were held");
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// An image somebody else owns may be destroyed by them as soon as its
/// wrapper is, so what is recorded has to run first; but only if it uses it.
#[test]
fn a_wrapped_image_is_let_go_only_once_unused() {
    let Some(mut ctx) = context() else { return };
    let recording = image_pass();
    let pass = recording.root();
    let image = filled(&mut ctx, 50);
    ctx.finish_recorded().expect("upload");
    let mut owned = surface(&mut ctx);
    ctx.submit_batch_textured(&mut owned, &pass.batch, pass.descriptor, &[&image])
        .expect("warm");
    let wrap = |ctx: &mut Validated, owned: &VulkanTexture| {
        ctx.wrap_image(
            owned.raw_image(),
            EXTENT,
            PixelFormat::Rgba8Unorm,
            ash::vk::ImageLayout::UNDEFINED,
        )
    };
    for used in [false, true] {
        let before = ctx.submissions();
        let mut wrapped = wrap(&mut ctx, &owned);
        let other = filled(&mut ctx, 2);
        if used {
            ctx.record_batch_textured(&mut wrapped, &pass.batch, pass.descriptor, &[&image])
                .expect("pass");
        }
        ctx.destroy_texture(wrapped);
        assert_eq!(ctx.submissions() - before, u64::from(used));
        ctx.destroy_texture(other);
    }
    // At once, as its owner may.
    ctx.destroy_texture(owned);
    ctx.destroy_texture(image);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A clear with nothing drawn uses its target as a pass does.
#[test]
fn a_target_destroyed_after_a_recorded_clear_lasts_until_it_has_run() {
    let Some(mut ctx) = context() else { return };
    let mut target = surface(&mut ctx);
    let clear = emblema_hal::PassDescriptor::clear([1.0; 4]);
    let before = ctx.submissions();
    ctx.record_batch_textured(&mut target, &emblema_hal::Batch::new(), clear, &[])
        .expect("clear");
    ctx.destroy_texture(target);
    assert_eq!(ctx.submissions(), before);
    ctx.finish_recorded().expect("finish");
    assert_eq!(ctx.submissions() - before, 1);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A readback runs what was recorded. Nothing of that is left once the
/// texture it was about is destroyed, whichever comes first.
#[test]
fn nothing_is_left_of_what_a_readback_ran() {
    let Some(mut ctx) = context() else { return };
    let recording = image_pass();
    let pass = recording.root();
    let mut target = surface(&mut ctx);
    let mut draw = |ctx: &mut Validated, destroy_first: bool| {
        let image = filled(ctx, 70);
        ctx.record_batch_textured(&mut target, &pass.batch, pass.descriptor, &[&image])
            .expect("pass");
        let mut image = Some(image);
        if destroy_first {
            if let Some(image) = image.take() {
                ctx.destroy_texture(image);
            }
        }
        let pixels = ctx.read_texture(&mut target).expect("read");
        assert_eq!(pixels[0], 70);
        if let Some(image) = image.take() {
            ctx.destroy_texture(image);
        }
        // Something that is not used, as the next frame would.
        let other = surface(ctx);
        ctx.destroy_texture(other);
        ctx.memory_used()
    };
    let warm = draw(&mut ctx, false);
    ctx.finish_recorded().expect("nothing");
    assert_eq!(ctx.memory_used(), warm, "something was left");
    for destroy_first in [false, true] {
        assert_eq!(draw(&mut ctx, destroy_first), warm, "{destroy_first}");
    }
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// Held textures go with the device that made them.
#[test]
fn a_texture_held_when_the_device_is_lost_goes_with_it() {
    let Some(mut ctx) = context() else { return };
    let held = filled(&mut ctx, 3);
    ctx.destroy_texture(held);
    let after = filled(&mut ctx, 4);
    ctx.mark_lost();
    ctx.destroy_texture(after);
    ctx.recover().expect("recover");
    let mut target = surface(&mut ctx);
    let recording = image_pass();
    let pass = recording.root();
    let image = filled(&mut ctx, 60);
    ctx.record_batch_textured(&mut target, &pass.batch, pass.descriptor, &[&image])
        .expect("pass");
    ctx.destroy_texture(image);
    assert_eq!(ctx.read_texture(&mut target).expect("read")[0], 60);
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A frame loop that has settled makes no more descriptor pools, however many
/// frames are in flight, and a set used again draws what it is given now.
#[test]
fn a_frame_loop_makes_its_descriptor_pools_once() {
    let Some(mut ctx) = context() else { return };
    let recording = image_pass();
    let pass = recording.root();
    let mut targets: Vec<_> = (0..3).map(|_| surface(&mut ctx)).collect();
    let mut made = 0;
    for round in 0..4u8 {
        // Each frame three passes, each sampling what the one before drew, and
        // all three frames in flight before the first is waited for.
        let mut flying = Vec::new();
        for (i, target) in targets.iter_mut().enumerate() {
            let value = 40 * (round + 1) + 10 * i as u8;
            let mut source = filled(&mut ctx, value);
            for _ in 0..2 {
                let mut next = surface(&mut ctx);
                ctx.record_batch_textured(&mut next, &pass.batch, pass.descriptor, &[&source])
                    .expect("layer");
                ctx.destroy_texture(source);
                source = next;
            }
            let (fence, transient) =
                execute_deferred::<VulkanHal>(&mut ctx, target, &recording, &[&source])
                    .expect("frame");
            flying.push((value, fence, transient, source));
        }
        for (target, (value, fence, transient, source)) in targets.iter_mut().zip(flying) {
            assert!(fence.wait(FRAME_WAIT_TIMEOUT).expect("wait"));
            ctx.retire_fence(fence);
            transient.destroy(&mut ctx);
            ctx.destroy_texture(source);
            let pixels = ctx.read_texture(target).expect("read");
            assert!(
                pixels.chunks(4).all(|p| p[0] == value),
                "round {round}: {:?} for {value}",
                &pixels[..4]
            );
        }
        if round == 0 {
            made = ctx.descriptor_pools_made();
            assert!(made > 0);
        } else {
            assert_eq!(ctx.descriptor_pools_made(), made, "more in round {round}");
        }
    }
    for target in targets {
        ctx.destroy_texture(target);
    }
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// However many passes a frame has, and again after they were given back.
#[test]
fn a_frame_of_many_passes_settles_too() {
    let Some(mut ctx) = context() else { return };
    let recording = image_pass();
    let pass = recording.root();
    let image = filled(&mut ctx, 70);
    let mut targets: Vec<_> = (0..100).map(|_| surface(&mut ctx)).collect();
    let mut made = Vec::new();
    for round in 0..5 {
        for target in &mut targets {
            ctx.record_batch_textured(target, &pass.batch, pass.descriptor, &[&image])
                .expect("pass");
        }
        ctx.finish_recorded().expect("finish");
        assert_eq!(ctx.read_texture(&mut targets[99]).expect("read")[0], 70);
        made.push(ctx.descriptor_pools_made());
        if round == 2 {
            ctx.release_pass_buffers();
        }
    }
    assert_eq!(made[0], made[2], "{made:?}");
    assert!(made[3] > made[2], "nothing was given back: {made:?}");
    assert_eq!(made[3], made[4], "{made:?}");
    for texture in targets.into_iter().chain([image]) {
        ctx.destroy_texture(texture);
    }
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A pass that samples many images gets sets enough, and the passes after it
/// find them.
#[test]
fn a_pass_of_many_images_is_given_sets_enough() {
    let Some(mut ctx) = context() else { return };
    let mut made = 0;
    for round in 0..3 {
        for count in [1usize, 9, 3, 20] {
            let images: Vec<_> = (0..count)
                .map(|i| filled(&mut ctx, 10 * i as u8 + 5))
                .collect();
            let mut canvas = Canvas::new(EXTENT).with_samples(1);
            canvas.clear(rgb(0.0, 0.0, 0.0));
            for i in 0..count {
                let at = Rect::new(6.0 * i as f32, 0.0, 6.0 * (i + 1) as f32, 128.0);
                canvas
                    .draw_rect(at, &Paint::image(i as u32, at))
                    .expect("image");
            }
            let recording = canvas.finish();
            let mut target = surface(&mut ctx);
            let refs: Vec<_> = images.iter().collect();
            execute::<VulkanHal>(&mut ctx, &mut target, &recording, &refs).expect("draw");
            let pixels = ctx.read_texture(&mut target).expect("read");
            for i in 0..count {
                let at = (64 * EXTENT.width as usize + 6 * i + 3) * 4;
                assert_eq!(pixels[at], 10 * i as u8 + 5, "image {i} of {count}");
            }
            for texture in images.into_iter().chain([target]) {
                ctx.destroy_texture(texture);
            }
        }
        if round == 0 {
            made = ctx.descriptor_pools_made();
        }
        assert_eq!(ctx.descriptor_pools_made(), made, "more in round {round}");
    }
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}
