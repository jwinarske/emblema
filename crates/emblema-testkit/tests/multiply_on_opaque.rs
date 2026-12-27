//! `Multiply` has blend factors where what is under it is opaque, so a canvas
//! that blends the advanced modes in the shader leaves it to the blend unit
//! there, with nothing copied: where it can tell that the target is opaque.
//!
//! Checked by the passes a frame takes, and by its pixels against the same
//! picture drawn where the canvas is kept from telling.

use emblema_core::{Canvas, Color, Layer, Paint, PathBuilder, Rect, StrokeStyle, Style};
use emblema_hal::{BlendMode, Extent2D, HalContext, PixelFormat};
use emblema_hal_gles::{DisplayTarget, GlesHal, Validated as GlesValidated};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanHal};
use glam::{Affine2, Vec2};

const SIZE: Extent2D = Extent2D::new(96, 64);
const WHOLE: Rect = Rect {
    left: 0.0,
    top: 0.0,
    right: 96.0,
    bottom: 64.0,
};
const GROUND: Color = Color::srgb(0.9, 0.7, 0.4, 1.0);

fn canvas() -> Canvas {
    Canvas::new(SIZE).with_advanced_blends_in_shader(true)
}

fn fill(color: Color) -> Paint {
    Paint::fill(color).with_anti_alias(false)
}

fn ink() -> Paint {
    fill(Color::srgb(0.3, 0.8, 0.5, 0.6)).with_blend(BlendMode::Multiply)
}

fn rect(canvas: &mut Canvas, rect: Rect, paint: &Paint) {
    canvas.draw_rect(rect, paint).expect("rect");
}

const BOX: Rect = Rect {
    left: 20.0,
    top: 10.0,
    right: 70.0,
    bottom: 50.0,
};

/// Passes made to read what is under one `Multiply` rectangle drawn after
/// `before`.
fn copies(before: impl Fn(&mut Canvas)) -> usize {
    let count = |ink: Option<Paint>| {
        let mut canvas = canvas();
        before(&mut canvas);
        if let Some(ink) = ink {
            rect(&mut canvas, BOX, &ink);
        }
        canvas.finish().layer_count()
    };
    count(Some(ink())) - count(None)
}

#[test]
fn over_an_opaque_target_nothing_is_copied() {
    let clear = |c: &mut Canvas| {
        c.clear(GROUND);
    };
    assert_eq!(copies(clear), 0, "an opaque clear");
    assert_eq!(
        copies(|c| {
            c.clear(Color::TRANSPARENT);
            rect(c, WHOLE, &fill(GROUND));
        }),
        0,
        "an opaque rectangle over all of it"
    );
    assert_eq!(copies(|c| rect(c, WHOLE, &fill(GROUND))), 0, "no clear");
    assert_eq!(
        copies(|c| {
            c.clear(Color::TRANSPARENT);
            c.save();
            c.concat(Affine2::from_scale(Vec2::splat(1.5)));
            rect(c, Rect::new(0.0, 0.0, 64.0, 64.0 / 1.5), &fill(GROUND));
            c.restore();
        }),
        0,
        "the same under a scale"
    );
    assert_eq!(
        copies(|c| {
            c.clear(GROUND);
            for blend in BlendMode::ALL.iter().filter(|mode| mode.keeps_opaque()) {
                rect(
                    c,
                    BOX,
                    &fill(Color::srgb(0.2, 0.1, 0.6, 0.5)).with_blend(*blend),
                );
            }
        }),
        0,
        "after draws that keep it opaque, some of them by a cut"
    );
    assert_eq!(
        copies(|c| {
            c.clear(GROUND);
            rect(c, BOX, &fill(GROUND).with_blend(BlendMode::Clear));
            rect(c, WHOLE, &fill(GROUND));
        }),
        0,
        "made opaque again"
    );
}

#[test]
fn over_a_target_not_known_to_be_opaque_it_is_copied() {
    let faded = Color::srgb(0.9, 0.7, 0.4, 0.99);
    type Before = (&'static str, fn(&mut Canvas));
    let cases: Vec<Before> = vec![
        ("a transparent clear", |c| {
            c.clear(Color::TRANSPARENT);
        }),
        ("a rectangle short of an edge", |c| {
            c.clear(Color::TRANSPARENT);
            rect(c, Rect::new(0.0, 0.0, 95.0, 64.0), &fill(GROUND));
        }),
        ("a clip", |c| {
            c.clear(Color::TRANSPARENT);
            c.save();
            c.clip_rect(Rect::new(0.0, 0.0, 50.0, 64.0)).expect("clip");
            rect(c, WHOLE, &fill(GROUND));
            c.restore();
        }),
        ("a clip by a path", |c| {
            c.clear(Color::TRANSPARENT);
            c.save();
            let mut b = PathBuilder::new();
            b.move_to(Vec2::ZERO);
            b.line_to(Vec2::new(96.0, 0.0));
            b.line_to(Vec2::new(0.0, 64.0));
            b.close();
            c.clip_path(&b.build()).expect("clip");
            rect(c, WHOLE, &fill(GROUND));
            c.restore();
        }),
        ("a turned rectangle", |c| {
            c.clear(Color::TRANSPARENT);
            c.save();
            c.concat(Affine2::from_angle(0.05));
            rect(c, WHOLE, &fill(GROUND));
            c.restore();
        }),
        ("a stroked rectangle", |c| {
            c.clear(Color::TRANSPARENT);
            let style = Style::Stroke(StrokeStyle::new(3.0));
            rect(c, WHOLE, &fill(GROUND).with_style(style));
        }),
        ("a rectangle too large to be drawn", |c| {
            c.clear(Color::TRANSPARENT);
            rect(c, Rect::new(-1e9, -1e9, 1e9, 1e9), &fill(GROUND));
        }),
        ("an opaque clear given after a cut", |c| {
            c.clear(Color::TRANSPARENT);
            rect(c, WHOLE, &ink());
            c.clear(GROUND);
        }),
        ("a blurred rectangle", |c| {
            c.clear(Color::TRANSPARENT);
            rect(c, WHOLE, &fill(GROUND).with_mask_blur(3.0));
        }),
        ("a rectangle by an image filter", |c| {
            c.clear(Color::TRANSPARENT);
            let filter = emblema_core::ImageFilter::blur(3.0);
            rect(c, WHOLE, &fill(GROUND).with_image_filter(filter));
        }),
    ];
    for (what, before) in cases {
        assert!(copies(before) > 0, "{what}");
    }
    assert!(
        copies(|c| {
            c.clear(faded);
        }) > 0
    );
    assert!(
        copies(|c| {
            c.clear(Color::TRANSPARENT);
            rect(c, WHOLE, &fill(faded));
        }) > 0
    );
    assert!(
        copies(|c| {
            c.clear(Color::TRANSPARENT);
            rect(c, WHOLE, &fill(GROUND).with_opacity(0.5));
        }) > 0
    );
    for blend in BlendMode::ALL.iter().filter(|mode| !mode.keeps_opaque()) {
        let lowered = copies(|c| {
            c.clear(GROUND);
            rect(c, BOX, &fill(faded).with_blend(*blend));
        });
        assert!(lowered > 0, "after {blend}");
    }
}

/// What a layer holds is the layer's own: it starts clear whatever its parent
/// is, and the parent is what it was when the layer is done.
#[test]
fn a_layer_is_opaque_by_what_is_drawn_in_it() {
    let layered = |ground: bool| {
        copies(|c| {
            c.clear(GROUND);
            c.save_layer(Layer::opacity(1.0));
            if ground {
                rect(c, WHOLE, &fill(GROUND));
            }
        })
    };
    assert!(layered(false) > 0);
    assert_eq!(layered(true), 0);
    let after = |blend: BlendMode| {
        copies(move |c| {
            c.clear(GROUND);
            c.save_layer(Layer::opacity(0.5).with_blend(blend));
            rect(c, BOX, &fill(GROUND));
            c.restore();
        })
    };
    assert_eq!(after(BlendMode::SrcOver), 0);
    assert!(after(BlendMode::DstIn) > 0);
}

/// What was drawn before the canvas was told to blend in the shader counts.
#[test]
fn a_canvas_told_late_knows_what_was_drawn() {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(GROUND);
    rect(&mut canvas, BOX, &fill(GROUND).with_blend(BlendMode::Clear));
    let mut canvas = canvas.with_advanced_blends_in_shader(true);
    rect(&mut canvas, BOX, &ink());
    assert!(canvas.finish().layer_count() > 0);
}

#[test]
fn without_the_factors_it_reads_a_copy() {
    let mut canvas = canvas().with_advanced_blend_factors(false);
    canvas.clear(GROUND);
    rect(&mut canvas, BOX, &ink());
    assert!(canvas.finish().layer_count() > 0);
}

/// A clear set after a draw has been blended with the first is too late, as it
/// is for the modes that copy it.
#[test]
fn a_background_multiplied_with_stays() {
    let mut canvas = canvas();
    canvas.clear(GROUND);
    rect(&mut canvas, BOX, &ink());
    canvas.clear(Color::TRANSPARENT);
    let recording = canvas.finish();
    let clear = recording.passes.last().expect("a pass").descriptor.clear;
    assert_eq!(clear, Some(GROUND.to_array()));
}

/// A picture of many shapes, most of them multiplied, over a ground that is
/// opaque where `told`, and otherwise short of it by an amount no pixel shows.
fn picture(told: bool, smooth: bool) -> Canvas {
    let mut canvas = canvas();
    // Either clear is hidden by the ground; only the rectangle over all of
    // it says so to the canvas.
    canvas.clear(Color::TRANSPARENT);
    match told {
        true => rect(&mut canvas, WHOLE, &fill(GROUND)),
        false => {
            rect(&mut canvas, Rect::new(0.0, 0.0, 48.0, 64.0), &fill(GROUND));
            rect(&mut canvas, Rect::new(48.0, 0.0, 96.0, 64.0), &fill(GROUND));
        }
    }
    let colors = [
        Color::srgb(0.9, 0.2, 0.1, 0.7),
        Color::srgb(0.1, 0.9, 0.3, 0.4),
        Color::srgb(0.2, 0.3, 1.0, 1.0),
        Color::srgb(1.0, 1.0, 1.0, 0.5),
        Color::srgb(0.0, 0.0, 0.0, 0.2),
    ];
    for i in 0..24usize {
        let at = Vec2::new(8.0 + (i * 17 % 80) as f32, 6.0 + (i * 29 % 50) as f32);
        let blend = [
            BlendMode::Multiply,
            BlendMode::SrcOver,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Multiply,
        ][i % 6];
        let paint = Paint::fill(colors[i % 5])
            .with_blend(blend)
            .with_anti_alias(smooth);
        match i % 4 {
            0 => canvas.draw_circle(at, 9.0, &paint).expect("circle"),
            1 => {
                let mut b = PathBuilder::new();
                b.move_to(at);
                b.line_to(at + Vec2::new(18.0, 14.0));
                b.line_to(at + Vec2::new(18.0, 0.0));
                b.line_to(at + Vec2::new(0.0, 14.0));
                b.close();
                canvas.draw_path(&b.build(), &paint).expect("path")
            }
            2 => {
                let stroke = Style::Stroke(StrokeStyle::new(4.0));
                let around = Rect::new(at.x, at.y, at.x + 16.0, at.y + 12.0);
                canvas
                    .draw_rect(around, &paint.with_style(stroke))
                    .expect("stroke")
            }
            _ => {
                canvas.save_layer(Layer::opacity(0.8).with_blend(blend));
                let plain = paint.with_blend(BlendMode::SrcOver);
                rect(
                    &mut canvas,
                    Rect::new(at.x, at.y, at.x + 20.0, at.y + 9.0),
                    &plain,
                );
                canvas.restore()
            }
        };
    }
    canvas
}

fn check<H: emblema_hal::Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    if !ctx.capabilities().mixed_blend_factors {
        // Told of it, a canvas has no other way to compare: `mixed_factors.rs`.
        eprintln!("{backend}: the blend unit has these factors wrong; not run");
        return;
    }
    for smooth in [false, true] {
        let [told, untold] = [true, false].map(|told| picture(told, smooth).finish());
        assert!(told.layer_count() < untold.layer_count());
        let [a, b] = [told, untold].map(|recording| {
            emblema_core::render_offscreen_into::<H>(ctx, &recording, &[], PixelFormat::Rgba8Unorm)
                .expect("render")
        });
        let worst = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).max();
        // Each blend rounds once more or less, and there are up to six deep.
        assert!(worst <= Some(3), "{backend}, smooth {smooth}: {worst:?}");
        assert!(a.chunks(4).all(|pixel| pixel[3] == 255), "{backend}");
    }
}

#[test]
fn the_picture_is_the_one_a_copy_gives() {
    for device in [DevicePreference::Auto, DevicePreference::Software] {
        if let Ok(mut ctx) = Validated::new(device) {
            check::<VulkanHal>(&mut ctx, "vulkan");
        }
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check::<GlesHal>(&mut ctx, "gles");
    }
}
