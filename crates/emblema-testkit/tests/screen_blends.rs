//! `Screen` has blend factors, so a canvas that blends the advanced modes in
//! the shader leaves it to the blend unit, with nothing copied, wherever a
//! draw covers each pixel once.
//!
//! What is checked is both halves of that: how many passes a frame takes, and
//! that what a call draws is blended once, against the same call drawn plainly
//! into a layer whose composite is the one blend.

use emblema_core::{Canvas, Color, Layer, LineJoin, Paint, PathBuilder, Rect, StrokeStyle, Style};
use emblema_hal::{BlendMode, Extent2D, HalContext, PixelFormat};
use emblema_hal_gles::{DisplayTarget, GlesHal, Validated as GlesValidated};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanHal};
use glam::Vec2;

const SIZE: Extent2D = Extent2D::new(96, 64);
const INK: Color = Color::srgb(0.6, 0.3, 0.2, 0.7);
/// For what overlaps itself, which drawn plainly into a layer shows no
/// overlap only where it is opaque.
const SOLID: Color = Color::srgb(0.6, 0.3, 0.2, 1.0);

/// A path that turns sharply twice and crosses itself: stroked, its
/// triangles overlap at the turns and at the crossing.
fn crossing() -> emblema_core::Path {
    let mut b = PathBuilder::new();
    b.move_to(Vec2::new(12.0, 12.0));
    b.line_to(Vec2::new(80.0, 50.0));
    b.line_to(Vec2::new(80.0, 12.0));
    b.line_to(Vec2::new(12.0, 50.0));
    b.build()
}

type Drawing = (&'static str, fn(&mut Canvas, &Paint));

/// What is drawn, by a paint whose mode is the test's.
fn fills() -> Vec<Drawing> {
    vec![
        ("rectangle", |c, p| {
            c.draw_rect(Rect::new(10.0, 8.0, 70.5, 40.25), p)
                .expect("rect");
        }),
        ("rounded rectangle", |c, p| {
            c.draw_rrect(Rect::new(10.0, 8.0, 70.0, 40.0), 9.0, p)
                .expect("rrect");
        }),
        ("circle", |c, p| {
            c.draw_circle(Vec2::new(40.0, 30.0), 20.0, p)
                .expect("circle");
        }),
        ("path that crosses itself", |c, p| {
            c.draw_path(&crossing(), p).expect("path");
        }),
        ("whole clip", |c, p| {
            c.draw_paint(p).expect("paint");
        }),
        ("points apart", |c, p| {
            let points = [Vec2::new(20.0, 20.0), Vec2::new(60.0, 40.0)];
            c.draw_points(emblema_core::PointMode::Points, &points, &dots(p))
                .expect("points");
        }),
    ]
}

/// Drawings whose triangles overlap, or can.
fn overlapping() -> Vec<Drawing> {
    vec![
        ("stroke that crosses itself", |c, p| {
            let style = Style::Stroke(StrokeStyle {
                join: LineJoin::Round,
                ..StrokeStyle::new(9.0)
            });
            c.draw_path(&crossing(), &p.clone().with_style(style))
                .expect("stroke");
        }),
        ("points that overlap", |c, p| {
            let points = [Vec2::new(30.0, 30.0), Vec2::new(38.0, 34.0)];
            c.draw_points(emblema_core::PointMode::Points, &points, &dots(p))
                .expect("points");
        }),
    ]
}

fn dots(paint: &Paint) -> Paint {
    paint.clone().with_style(Style::Stroke(StrokeStyle {
        cap: emblema_core::LineCap::Round,
        ..StrokeStyle::new(16.0)
    }))
}

/// A canvas with something of several colors under what is to be drawn, some
/// of it not opaque.
fn begun(smooth: bool) -> Canvas {
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    canvas.clear(Color::srgb(0.1, 0.2, 0.3, 0.6));
    for (i, color) in [
        Color::srgb(0.9, 0.5, 0.1, 1.0),
        Color::srgb(0.2, 0.8, 0.6, 0.5),
        Color::srgb(1.0, 1.0, 1.0, 1.0),
    ]
    .into_iter()
    .enumerate()
    {
        let x = 16.0 + 22.0 * i as f32;
        canvas
            .draw_rect(
                Rect::new(x, 4.0, x + 14.0, 58.0),
                &Paint::fill(color).with_anti_alias(smooth),
            )
            .expect("under");
    }
    canvas
}

fn paint(color: Color, mode: BlendMode, smooth: bool) -> Paint {
    Paint::fill(color).with_blend(mode).with_anti_alias(smooth)
}

fn passes(draw: fn(&mut Canvas, &Paint), mode: BlendMode) -> usize {
    let mut canvas = begun(false);
    draw(&mut canvas, &paint(INK, mode, false));
    canvas.finish().layer_count()
}

#[test]
fn a_screen_fill_copies_nothing() {
    for (what, draw) in fills() {
        assert_eq!(passes(draw, BlendMode::Screen), 0, "{what}");
        assert!(
            passes(draw, BlendMode::Overlay) > 0,
            "{what} under a mode with no factors has to read what is under it"
        );
    }
    // A layer composited by it is one rectangle.
    let mut canvas = begun(false);
    canvas.save_layer(Layer::opacity(0.8).with_blend(BlendMode::Screen));
    canvas
        .draw_rect(Rect::new(10.0, 8.0, 70.0, 40.0), &Paint::fill(INK))
        .expect("rect");
    canvas.restore();
    assert_eq!(canvas.finish().layer_count(), 1, "the layer and no copy");
}

#[test]
fn many_screen_fills_that_overlap_copy_nothing() {
    let mut canvas = begun(false);
    for i in 0..20 {
        let at = i as f32;
        canvas
            .draw_rect(
                Rect::new(at, at, at + 30.0, at + 30.0),
                &paint(INK, BlendMode::Screen, false),
            )
            .expect("rect");
    }
    assert_eq!(canvas.finish().layer_count(), 0);
}

/// Blurred, a shape is one evaluated quad or a layer, and points that are
/// apart are one layer for the call and not a draw each.
#[test]
fn a_blurred_screen_draw_copies_nothing() {
    let blurred = paint(INK, BlendMode::Screen, true).with_mask_blur(2.0);
    let layers = |draw: &dyn Fn(&mut Canvas, &Paint)| {
        let count = |mode: BlendMode| {
            let mut canvas = begun(true);
            draw(&mut canvas, &blurred.clone().with_blend(mode));
            canvas.finish().layer_count()
        };
        (count(BlendMode::Screen), count(BlendMode::SrcOver))
    };
    let (screen, plain) = layers(&|c, p| {
        c.draw_circle(Vec2::new(40.0, 30.0), 12.0, p)
            .expect("circle");
    });
    assert_eq!(screen, plain, "a circle");
    let (screen, plain) = layers(&|c, p| {
        c.draw_path(&crossing(), p).expect("path");
    });
    assert_eq!(screen, plain, "a path blurred in a layer");
    let points: Vec<Vec2> = (0..40)
        .map(|i| Vec2::new(4.0 + 11.0 * (i % 8) as f32, 5.0 + 12.0 * (i / 8) as f32))
        .collect();
    let (screen, _) = layers(&|c, p| {
        c.draw_points(emblema_core::PointMode::Points, &points, &dots(p))
            .expect("points");
    });
    assert!(screen <= 3, "{screen} passes for one call of points");
}

/// The segments of one call are strokes, and those that are apart read one
/// copy.
#[test]
fn lines_of_one_call_share_a_copy() {
    let points: Vec<Vec2> = (0..6)
        .flat_map(|i| {
            let at = Vec2::new(8.0 + 32.0 * (i % 3) as f32, 10.0 + 32.0 * (i / 3) as f32);
            [at, at + Vec2::new(3.0, 0.0)]
        })
        .collect();
    let mut canvas = begun(false);
    let thin =
        paint(INK, BlendMode::Screen, false).with_style(Style::Stroke(StrokeStyle::new(1.0)));
    canvas
        .draw_points(emblema_core::PointMode::Lines, &points, &thin)
        .expect("lines");
    assert_eq!(canvas.finish().layer_count(), 1);
}

/// A clear given after a draw has been blended with the first is too late, as
/// it is under the modes that copy it.
#[test]
fn a_background_screened_over_stays() {
    let clear = |blend: BlendMode| {
        let mut canvas = begun(false);
        canvas
            .draw_rect(Rect::new(10.0, 8.0, 70.0, 40.0), &paint(INK, blend, false))
            .expect("rect");
        canvas.clear(Color::TRANSPARENT);
        canvas.finish().root().descriptor.clear
    };
    assert_ne!(clear(BlendMode::Screen), clear(BlendMode::SrcOver));
}

/// Told that its target holds more than the blend unit can be trusted with, a
/// canvas leaves nothing to it.
#[test]
fn without_the_factors_screen_reads_a_copy() {
    let mut canvas = begun(false).with_advanced_blend_factors(false);
    canvas
        .draw_rect(
            Rect::new(10.0, 8.0, 70.0, 40.0),
            &paint(INK, BlendMode::Screen, false),
        )
        .expect("rect");
    assert!(canvas.finish().layer_count() > 0);
}

/// The drawing blended by `Screen`, and the same drawn into a layer that is
/// blended by it once.
fn check<H: emblema_hal::Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mut render = |canvas: Canvas| {
        emblema_core::render_offscreen_into::<H>(
            ctx,
            &canvas.finish(),
            &[],
            PixelFormat::Rgba8Unorm,
        )
        .expect("render")
    };
    // A smooth rounded rectangle has its edge from the pass's samples in the
    // frame and from its own field in the layer, up to 37 levels apart in
    // source-over too. A stroke blended twice at its joins is 55 apart.
    for (smooth, allowed) in [(false, 2), (true, 40)] {
        let fills = fills().into_iter().map(|drawing| (INK, drawing));
        let overlapping = overlapping().into_iter().map(|drawing| (SOLID, drawing));
        for (ink, (what, draw)) in fills.chain(overlapping) {
            let mut direct = begun(smooth);
            draw(&mut direct, &paint(ink, BlendMode::Screen, smooth));
            let mut layered = begun(smooth);
            layered.save_layer(Layer::opacity(1.0).with_blend(BlendMode::Screen));
            draw(&mut layered, &paint(ink, BlendMode::SrcOver, smooth));
            layered.restore();
            let (direct, layered) = (render(direct), render(layered));
            let worst = direct
                .iter()
                .zip(&layered)
                .map(|(a, b)| a.abs_diff(*b))
                .max();
            assert!(
                worst <= Some(allowed),
                "{backend}: {what}, smooth {smooth}: {worst:?} levels from one blend"
            );
            // And it drew something.
            let bare = render(begun(smooth));
            assert_ne!(direct, bare, "{backend}: {what}");
        }
    }
}

#[test]
fn a_screen_draw_is_blended_once() {
    for device in [DevicePreference::Auto, DevicePreference::Software] {
        if let Ok(mut ctx) = Validated::new(device) {
            check::<VulkanHal>(&mut ctx, "vulkan");
        }
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check::<GlesHal>(&mut ctx, "gles");
    }
}
