//! A frame's layers are drawn with the pipelines its window is.

use emblema_core::{
    execute, BlendMode, Canvas, Color, GradientStop, Layer, Paint, Recording, Rect,
};
use emblema_hal::{Extent2D, PixelFormat, TextureDescriptor};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanHal};
use glam::Vec2;

const EXTENT: Extent2D = Extent2D {
    width: 128,
    height: 128,
};

/// The same shapes on the root and in a layer over it, and a layer blended in
/// the shader, which reads what is under it.
fn frame(samples: u32) -> Recording {
    let mut canvas = Canvas::new(EXTENT)
        .with_samples(samples)
        .with_advanced_blends_in_shader(true);
    canvas.clear(Color::srgb(0.9, 0.4, 0.1, 1.0));
    let shapes = |canvas: &mut Canvas, at: f32| {
        let red = Paint::fill(Color::srgb(0.8, 0.1, 0.3, 0.7));
        canvas
            .draw_circle(Vec2::new(at + 24.0, 40.0), 20.0, &red)
            .expect("circle");
        let ramp = Paint::linear_gradient(
            Vec2::new(at, 0.0),
            Vec2::new(at + 48.0, 0.0),
            vec![
                GradientStop::new(Color::srgb(1.0, 0.0, 0.2, 1.0), 0.0),
                GradientStop::new(Color::srgb(0.0, 0.3, 1.0, 1.0), 1.0),
            ],
        );
        canvas
            .draw_rect(Rect::new(at, 70.0, at + 48.0, 110.0), &ramp)
            .expect("ramp");
    };
    shapes(&mut canvas, 4.0);
    canvas.save_layer(Layer::opacity(0.6));
    shapes(&mut canvas, 64.0);
    canvas.restore();
    canvas.save_layer(Layer::opacity(0.9).with_blend(BlendMode::Multiply));
    shapes(&mut canvas, 34.0);
    canvas.restore();
    // What was under that blend was drawn in a layer itself; this is on the root.
    shapes(&mut canvas, 14.0);
    canvas.finish()
}

/// What a frame into a target of `format` draws, red first, and how many
/// pipelines a context that had none built for it.
fn drawn(format: PixelFormat, samples: u32) -> Option<(Vec<u8>, usize)> {
    let mut ctx = Validated::new(DevicePreference::Auto)
        .map_err(|e| eprintln!("skipping: no Vulkan device ({e})"))
        .ok()?;
    if !ctx.capabilities().sample_counts.supports(samples) {
        eprintln!("skipping: no rendering at {samples} samples");
        return None;
    }
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(EXTENT, format))
        .expect("target");
    execute::<VulkanHal>(&mut ctx, &mut target, &frame(samples), &[]).expect("draw");
    let mut pixels = ctx.read_texture(&mut target).expect("read");
    if format == PixelFormat::Bgra8Unorm {
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
    }
    ctx.destroy_texture(target);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
    Some((pixels, ctx.pipeline_count()))
}

#[test]
fn a_window_in_either_byte_order_is_one_picture_from_as_many_pipelines() {
    for samples in [1, 4] {
        let Some((rgba, for_rgba)) = drawn(PixelFormat::Rgba8Unorm, samples) else {
            return;
        };
        let Some((bgra, for_bgra)) = drawn(PixelFormat::Bgra8Unorm, samples) else {
            return;
        };
        assert!(rgba == bgra, "the pictures differ at {samples} samples");
        assert!(rgba.chunks(4).any(|p| p[0] > p[2] + 50), "nothing red");
        assert_eq!(for_rgba, for_bgra, "pipelines at {samples} samples");
    }
}
