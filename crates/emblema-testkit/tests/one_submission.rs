//! A frame with layers reaches the GPU once, and draws what it drew when each
//! layer was waited for.
//!
//! Validation is on throughout, synchronization validation with it, which is
//! what would see a pass reading a layer before it was finished. A picture
//! alone would not: a driver that happens to run passes in order draws the
//! right one with the barrier missing.

use emblema_core::execute::Transient;
use emblema_core::{
    execute, execute_deferred, execute_layers, resolve_sources, Canvas, Color, GradientStop, Layer,
    Paint, Recording, Rect,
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

    // Thrown away, as a caller does whose root failed: destroying one runs
    // what is recorded first, since that still reads it.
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
    for (sizes, submissions) in [(4, 1), (12, 3)] {
        let recording = of_sizes(sizes);
        let want = waited_for(&mut ctx, &recording);
        ctx.release_pass_buffers();
        let before = ctx.submissions();
        let (fence, transient) =
            execute_deferred::<VulkanHal>(&mut ctx, &mut target, &recording, &[]).expect("frame");
        assert_eq!(ctx.submissions() - before, submissions, "{sizes} sizes");
        assert!(ctx.pass_buffers_kept() <= 7, "{}", ctx.pass_buffers_kept());
        ctx.retire_fence(fence);
        transient.destroy(&mut ctx);
        assert_eq!(ctx.read_texture(&mut target).expect("read"), want);
    }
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
