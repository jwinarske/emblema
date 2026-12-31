//! A frame of either order of channels is the same picture, layers and all, and
//! its layers are drawn by the pipelines the frame is.
//!
//! A layer takes the order of the frame it lands in (`PixelFormat::intermediate`).
//! What is read back out of one is drawn, blurred, blended with what is under it and
//! copied for a blend the shader does, each of which could take the bytes for the
//! other order's. On GLES the two are stored alike, and the pictures say little there.

use emblema_core::{
    BlendMode, Canvas, Color, Extent2D, GradientStop, ImageFilter, Layer, Paint, Recording, Rect,
};
use emblema_hal::{Hal, HalContext, PixelFormat, TextureDescriptor};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use glam::Vec2;

/// Over four times what a small blend reads its part of the picture from.
const SIZE: Extent2D = Extent2D::new(320, 260);

/// Red, green and blue nowhere alike, so that no two may change places unseen.
fn ground() -> Canvas {
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    canvas.clear(Color::srgb(0.9, 0.4, 0.1, 1.0));
    let stops = vec![
        GradientStop::new(Color::srgb(0.1, 0.7, 0.3, 1.0), 0.0),
        GradientStop::new(Color::srgb(0.8, 0.2, 0.6, 0.5), 1.0),
    ];
    let paint = Paint::linear_gradient(Vec2::ZERO, Vec2::new(160.0, 120.0), stops);
    canvas
        .draw_rect(Rect::new(10.0, 10.0, 150.0, 70.0), &paint)
        .expect("a gradient");
    canvas
}

/// What is drawn in a layer, a mode the shader does among it.
fn inside(canvas: &mut Canvas) {
    let fill = |r, g, b, a| Paint::fill(Color::srgb(r, g, b, a));
    canvas
        .draw_rrect(
            Rect::new(20.0, 20.0, 110.0, 100.0),
            12.0,
            &fill(0.2, 0.5, 0.9, 0.8),
        )
        .expect("a rounded rectangle");
    let mixed = fill(0.7, 0.3, 0.2, 0.9).with_blend(BlendMode::Color);
    canvas
        .draw_circle(Vec2::new(100.0, 60.0), 35.0, &mixed)
        .expect("a circle");
}

fn scenes() -> Vec<(&'static str, Recording)> {
    let layer = |layer: Layer| {
        let mut canvas = ground();
        canvas.save_layer(layer);
        inside(&mut canvas);
        canvas.restore();
        canvas.finish()
    };
    let nested = || {
        let mut canvas = ground();
        canvas.save_layer(Layer::opacity(0.9));
        canvas.save_layer(Layer::opacity(0.7).with_blur(2.0));
        inside(&mut canvas);
        canvas.restore();
        inside(&mut canvas);
        canvas.restore();
        canvas.finish()
    };
    let backdrop = || {
        let mut canvas = ground();
        let blur = ImageFilter::Blur {
            sigma_x: 3.0,
            sigma_y: 2.0,
        };
        let bounds = Rect::new(30.0, 30.0, 120.0, 90.0);
        canvas
            .save_layer_backdrop(Layer::opacity(1.0), Some(bounds), &blur)
            .expect("a backdrop");
        canvas.restore();
        canvas.finish()
    };
    // Small enough to read a part of the picture in place of a copy of it all.
    let part = || {
        let mut canvas = ground();
        canvas.save_layer(Layer::opacity(0.8));
        let wash = Paint::fill(Color::srgb(0.2, 0.5, 0.9, 1.0));
        canvas
            .draw_rect(Rect::new(20.0, 20.0, 140.0, 100.0), &wash)
            .expect("a wash");
        let mixed = Paint::fill(Color::srgb(0.7, 0.3, 0.2, 0.9)).with_blend(BlendMode::Hue);
        canvas
            .draw_circle(Vec2::new(60.0, 60.0), 5.0, &mixed)
            .expect("a dot");
        canvas.restore();
        let recording = canvas.finish();
        let small = |pass: &emblema_core::Pass| pass.extent == Extent2D::new(128, 128);
        assert!(recording.passes.iter().any(small), "no part was read");
        recording
    };
    let over = || {
        let mut canvas = ground();
        inside(&mut canvas);
        canvas.finish()
    };
    vec![
        ("a fade", layer(Layer::opacity(0.5))),
        ("a blur", layer(Layer::opacity(1.0).with_blur(4.0))),
        ("a wide blur", layer(Layer::opacity(1.0).with_blur(20.0))),
        (
            "a blended layer",
            layer(Layer::opacity(1.0).with_blend(BlendMode::Multiply)),
        ),
        (
            "a layer the shader blends",
            layer(Layer::opacity(1.0).with_blend(BlendMode::Hue)),
        ),
        ("one in another", nested()),
        ("a backdrop blur", backdrop()),
        ("a part of a layer, read", part()),
        ("no layer, and a copy", over()),
    ]
}

/// Each scene in both orders, `swapped` where a frame reads back in its own.
fn compare<H: Hal>(ctx: &mut H::Context, backend: &str, swapped: bool)
where
    H::Context: HalContext<Hal = H>,
{
    for (name, recording) in scenes() {
        assert!(recording.passes.len() > 1, "{name}: no pass but the frame");
        let mut render = |format| {
            emblema_core::render_offscreen_into::<H>(ctx, &recording, &[], format)
                .expect("the recording renders")
        };
        let red_first = render(PixelFormat::Rgba8Unorm);
        let mut blue_first = render(PixelFormat::Bgra8Unorm);
        if swapped {
            blue_first
                .chunks_exact_mut(4)
                .for_each(|pixel| pixel.swap(0, 2));
        }
        let apart = red_first.iter().zip(&blue_first);
        let most = apart.map(|(a, b)| a.abs_diff(*b)).max();
        assert_eq!(most, Some(0), "{backend}, {name}");
    }
}

#[test]
fn either_order_is_one_picture_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    compare::<VulkanHal>(&mut ctx, "vulkan", true);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

#[test]
fn either_order_is_one_picture_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    compare::<GlesHal>(&mut ctx, "gles", false);
}

/// What a frame has drawn already is there for its layers.
#[test]
fn a_layer_is_drawn_by_the_pipelines_of_the_frame() {
    let drawn = |layer: bool| {
        let mut canvas = ground();
        if layer {
            canvas.save_layer(Layer::opacity(0.5));
        }
        let paint = Paint::fill(Color::srgb(0.2, 0.5, 0.9, 0.8));
        canvas
            .draw_rect(Rect::new(20.0, 20.0, 110.0, 100.0), &paint)
            .expect("a rectangle");
        canvas
            .draw_rrect(Rect::new(30.0, 30.0, 90.0, 90.0), 9.0, &paint)
            .expect("a rounded rectangle");
        if layer {
            canvas.restore();
        }
        canvas.finish()
    };
    for format in [PixelFormat::Rgba8Unorm, PixelFormat::Bgra8Unorm] {
        // One of its own for each, or the first would have built the second's.
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            eprintln!("no Vulkan device; not run");
            return;
        };
        let mut target = ctx
            .create_texture(&TextureDescriptor::offscreen(SIZE, format))
            .expect("a target");
        let mut count = |recording: &Recording| {
            emblema_core::execute::<VulkanHal>(&mut ctx, &mut target, recording, &[])
                .expect("the recording renders");
            ctx.pipeline_count()
        };
        let plain = count(&drawn(false));
        // The one that puts the layer on the frame.
        assert_eq!(count(&drawn(true)), plain + 1, "{format:?}");
        ctx.destroy_texture(target);
    }
}
