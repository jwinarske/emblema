//! Leaving a stencil clip steps the stencil back over the clip's own box
//! and not over the whole target (#526).
//!
//! A path clip is a draw that steps the stencil forward where its shape
//! covers, and `restore` is a draw that steps it back. That second draw
//! covered the whole target, a hundred times for a hundred clipped draws.
//! It now covers the box the clip's shape lies in. If it covered too
//! little, pixels would stay at the level left, and what is drawn next
//! would miss them: so each shape here is followed by a draw over
//! everything, and every pixel has to take it.

use emblema_core::{
    Affine2, BlendMode, Canvas, Color, Extent2D, Layer, Paint, Path, PathBuilder, Recording, Rect,
    Transform2D, Vec2,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D::new(200, 150);

/// A shape with curves that bulge past the straight line between its
/// points, about `center`.
fn blob(center: Vec2, radius: f32) -> Path {
    let mut path = PathBuilder::new();
    path.move_to(center + Vec2::new(radius, 0.0));
    path.cubic_to(
        center + Vec2::new(radius, radius * 1.3),
        center + Vec2::new(-radius, radius * 1.3),
        center + Vec2::new(-radius, 0.0),
    );
    path.quad_to(
        center + Vec2::new(0.0, -radius * 2.0),
        center + Vec2::new(radius, 0.0),
    );
    path.close();
    path.build()
}

fn ring(center: Vec2) -> Path {
    let mut path = PathBuilder::new();
    path.arc(center, Vec2::new(40.0, 25.0), 0.0, std::f32::consts::TAU);
    path.close();
    path.build()
}

/// The ways a clip is stated, each inside its own save.
type Clip = (&'static str, fn(&mut Canvas));

const CLIPS: &[Clip] = &[
    ("a blob", |c| {
        c.clip_path(&blob(Vec2::new(70.0, 60.0), 30.0))
            .expect("a clip");
    }),
    ("an ellipse made of arcs", |c| {
        c.clip_path(&ring(Vec2::new(120.0, 80.0))).expect("a clip");
    }),
    ("a blob turned and scaled", |c| {
        c.translate(100.0, 75.0);
        c.rotate(0.7);
        c.scale(1.8, 0.6);
        c.clip_path(&blob(Vec2::new(0.0, 0.0), 30.0))
            .expect("a clip");
    }),
    ("a blob over the corner", |c| {
        c.clip_path(&blob(Vec2::new(4.0, 6.0), 30.0))
            .expect("a clip");
    }),
    ("a blob over the far corner", |c| {
        c.clip_path(&blob(Vec2::new(197.0, 146.0), 30.0))
            .expect("a clip");
    }),
    ("a blob off the target", |c| {
        c.clip_path(&blob(Vec2::new(400.0, 60.0), 30.0))
            .expect("a clip");
    }),
    ("three deep", |c| {
        c.clip_path(&blob(Vec2::new(90.0, 70.0), 50.0))
            .expect("a clip");
        c.clip_path(&ring(Vec2::new(100.0, 70.0))).expect("a clip");
        c.rotate(0.2);
        c.clip_path(&blob(Vec2::new(110.0, 50.0), 30.0))
            .expect("a clip");
    }),
    ("a rectangle taken out", |c| {
        c.clip_out_rect(Rect::new(60.0, 40.0, 140.0, 110.0))
            .expect("a clip");
    }),
    ("under a scissor", |c| {
        c.clip_rect(Rect::new(50.0, 30.0, 110.0, 90.0))
            .expect("a clip");
        c.clip_path(&blob(Vec2::new(90.0, 70.0), 40.0))
            .expect("a clip");
    }),
    ("a turned rectangle", |c| {
        c.translate(100.0, 75.0);
        c.rotate(0.5);
        c.clip_rect(Rect::new(-40.0, -20.0, 40.0, 20.0))
            .expect("a clip");
    }),
    ("under a perspective", |c| {
        #[rustfmt::skip]
        let m = [
            1.0, 0.0, 0.0, 0.002,
            0.0, 1.0, 0.0, 0.001,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        c.concat(Transform2D::from_column_major_4x4(&m));
        c.clip_path(&blob(Vec2::new(90.0, 70.0), 40.0))
            .expect("a clip");
    }),
    ("across the vanishing line", |c| {
        #[rustfmt::skip]
        let m = [
            1.0, 0.0, 0.0, -0.01,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        c.concat(Transform2D::from_column_major_4x4(&m));
        c.clip_path(&blob(Vec2::new(60.0, 70.0), 70.0))
            .expect("a clip");
    }),
    // A zoom of 256 about a point seventy thousand units out: the transform
    // cancels an offset of eighteen million pixels, and a box worked out
    // from the shape came out pixels from where the shape was drawn.
    ("far from the origin", |c| {
        c.translate(80.0, 60.0);
        c.scale(256.0, 256.0);
        c.translate(-71173.195, -66918.516);
        let mut path = PathBuilder::new();
        path.arc(
            Vec2::new(71173.195, 66918.516),
            Vec2::new(0.1171875, 0.1171875),
            0.0,
            std::f32::consts::TAU,
        );
        path.close();
        c.clip_path(&path.build()).expect("a clip");
    }),
    ("with a cut inside", |c| {
        c.clip_path(&blob(Vec2::new(90.0, 70.0), 40.0))
            .expect("a clip");
        c.draw_rect(
            Rect::new(60.0, 40.0, 120.0, 100.0),
            &Paint::fill(Color::srgb(0.9, 0.9, 0.1, 1.0)).with_blend(BlendMode::Multiply),
        )
        .expect("a rect");
    }),
];

fn everywhere() -> Rect {
    Rect::new(0.0, 0.0, 200.0, 150.0)
}

/// The clip, something drawn in it, the clip left, and then `after` drawn
/// with the canvas as it was. `in_layer` puts all of it in a layer that
/// does not start at the target's corner.
fn scene(clip: fn(&mut Canvas), draws: bool, after: fn(&mut Canvas), in_layer: bool) -> Recording {
    // Advanced modes in the shader, so the Multiply in one of the clips
    // cuts its pass and the clips are narrowed again in the next.
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    canvas.clear(Color::srgb(0.1, 0.1, 0.12, 1.0));
    if in_layer {
        canvas.save_layer_bounds(Layer::opacity(1.0), Rect::new(13.0, 9.0, 191.0, 143.0));
    }
    canvas.save();
    clip(&mut canvas);
    if draws {
        canvas.concat(Affine2::IDENTITY);
        canvas
            .draw_rect(
                Rect::new(-500.0, -500.0, 900.0, 900.0),
                &Paint::fill(Color::srgb(0.9, 0.2, 0.2, 1.0)),
            )
            .expect("a rect");
    }
    canvas.restore();
    after(&mut canvas);
    if in_layer {
        canvas.restore();
    }
    canvas.finish()
}

/// Green over everything, which every pixel takes unless the stencil
/// still holds it at a level that was left.
fn green(canvas: &mut Canvas) {
    canvas
        .draw_rect(everywhere(), &Paint::fill(Color::srgb(0.0, 1.0, 0.0, 1.0)))
        .expect("a rect");
}

/// A second clip and a draw in it, which lands only where the stencil is
/// back at the level the second clip steps from.
fn clipped_again(canvas: &mut Canvas) {
    canvas.save();
    canvas
        .clip_path(&blob(Vec2::new(100.0, 75.0), 60.0))
        .expect("a clip");
    canvas
        .draw_rect(everywhere(), &Paint::fill(Color::srgb(0.2, 0.4, 0.9, 0.7)))
        .expect("a rect");
    canvas.restore();
    canvas
        .draw_rect(everywhere(), &Paint::fill(Color::srgb(0.9, 0.9, 0.9, 0.3)))
        .expect("a rect");
}

fn nothing(_: &mut Canvas) {}

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    for in_layer in [false, true] {
        let alone = render::<H>(ctx, &scene(nothing, false, clipped_again, in_layer));
        for (name, clip) in CLIPS {
            let name = format!(
                "{backend}: {name}{}",
                if in_layer { ", in a layer" } else { "" }
            );
            // Everything after the clip is left takes the draw over it.
            let pixels = render::<H>(ctx, &scene(*clip, true, green, in_layer));
            let inside = |i: usize| {
                let (x, y) = ((i % 200) as f32, (i / 200) as f32);
                !in_layer || ((13.0..191.0).contains(&x) && (9.0..143.0).contains(&y))
            };
            let missed = pixels
                .chunks(4)
                .enumerate()
                .filter(|(i, p)| inside(*i) && *p != [0, 255, 0, 255])
                .count();
            assert_eq!(missed, 0, "{name}: pixels the draw after the clip missed");
            // A clip that drew nothing and was left is as if it never was.
            if name.contains("a cut inside") {
                let passes = scene(*clip, true, green, in_layer).passes.len();
                assert!(passes > 1 + usize::from(in_layer), "{name}: no cut");
                continue;
            }
            let after = render::<H>(ctx, &scene(*clip, false, clipped_again, in_layer));
            assert!(
                after == alone,
                "{name}: a clip that was left changed a later one"
            );
        }
    }
}

#[test]
fn every_pixel_is_back_after_a_clip_is_left_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn every_pixel_is_back_after_a_clip_is_left_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}

/// The draw that undoes a clip is the size of the clip, which is the point.
#[test]
fn the_draw_that_leaves_a_clip_covers_its_box() {
    let reach = |clip: fn(&mut Canvas)| {
        let recording = scene(clip, false, nothing, false);
        let mut right = f32::NEG_INFINITY;
        for pass in &recording.passes {
            for vertex in pass.batch.vertices() {
                let [x, _, w] = vertex.position;
                right = right.max(x / w);
            }
        }
        right
    };
    // A blob in the left half: nothing recorded reaches the right half.
    let right = reach(|c| {
        c.clip_path(&blob(Vec2::new(40.0, 60.0), 20.0))
            .expect("a clip");
    });
    assert!(right < 0.0, "the undo reaches clip-space x = {right}");
    // One with no box is undone over everything, as all were.
    let right = reach(CLIPS[11].1);
    assert!(right >= 1.0, "the undo stops at clip-space x = {right}");
    // One off the target stepped nothing, and nothing is drawn to undo it:
    // leaving it records no more than making it did.
    let count = |restored: bool| {
        let mut canvas = Canvas::new(SIZE);
        canvas.save();
        (CLIPS[5].1)(&mut canvas);
        if restored {
            canvas.restore();
        }
        let recording = canvas.finish();
        recording
            .passes
            .iter()
            .map(|pass| pass.batch.vertices().len())
            .sum::<usize>()
    };
    assert!(count(false) > 0);
    assert_eq!(count(true), count(false));
}
