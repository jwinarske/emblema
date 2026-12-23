//! A draw that lies outside the clip is left out of the recording, and the
//! picture is the same with it and without it (#522).
//!
//! The canvas decides from a box around the draw, carried through the
//! transform, against the scissor in force or the target. A box too small
//! is a missing shape, and the shapes most likely to have one are those
//! that reach past their outline: a stroke, a miter, a field's fringe. So
//! the scene crowds the clip's edges with them at every offset, and is
//! rendered both ways on both backends.

use emblema_core::{Canvas, Color, Extent2D, Paint, PathBuilder, Recording, Rect};
use emblema_hal::{PixelFormat, TextureDescriptor};
use emblema_hal_gles::DisplayTarget;
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_vulkan::DevicePreference;
use emblema_hal_vulkan::Validated;
use glam::Vec2;

const SIZE: Extent2D = Extent2D::new(96, 96);

/// One shape of each kind at `at`, which is somewhere near an edge.
fn shapes(canvas: &mut Canvas, at: Vec2, which: usize) {
    let hue = Color::srgb(
        0.3 + 0.1 * (which % 7) as f32,
        0.9 - 0.1 * (which % 5) as f32,
        0.2 + 0.2 * (which % 3) as f32,
        if which % 2 == 0 { 1.0 } else { 0.6 },
    );
    let fill = Paint::fill(hue);
    // Wide enough that half the width is more than the slack the canvas
    // allows a box, so a box without the stroke in it shows.
    let stroke = Paint::stroke(hue, 7.0);
    match which % 6 {
        0 => canvas.draw_rect(Rect::new(at.x, at.y, at.x + 7.0, at.y + 7.0), &fill),
        1 => canvas.draw_circle(at + Vec2::splat(3.5), 3.5, &fill),
        2 => canvas.draw_rrect(Rect::new(at.x, at.y, at.x + 8.0, at.y + 6.0), 2.0, &fill),
        3 => canvas.draw_oval(Rect::new(at.x, at.y, at.x + 8.0, at.y + 5.0), &stroke),
        4 => canvas.draw_line(at, at + Vec2::new(7.0, 6.0), &stroke),
        _ => {
            // A sharp corner pointing one of four ways. Its arms meet at
            // about thirty degrees, inside the default miter limit of four,
            // so the join is a point 3.8 half-widths past the corner: 7.5
            // pixels at this width, where a round join would reach two.
            let (along, across) = match which / 6 % 4 {
                0 => (Vec2::X, Vec2::Y),
                1 => (-Vec2::X, Vec2::Y),
                2 => (Vec2::Y, Vec2::X),
                _ => (-Vec2::Y, Vec2::X),
            };
            let mut corner = PathBuilder::new();
            corner
                .move_to(at - along * 8.0 + across * 2.2)
                .line_to(at)
                .line_to(at - along * 8.0 - across * 2.2);
            canvas.draw_path(&corner.build(), &Paint::stroke(hue, 4.0))
        }
    }
    .expect("a shape");
}

fn recorded(keep: bool) -> Recording {
    let mut canvas = Canvas::new(SIZE);
    if keep {
        canvas.keep_hidden_draws();
    }
    canvas.clear(Color::BLACK);
    // Around the target's own edges, with no clip.
    let mut which = 0;
    for y in (-14..110).step_by(13) {
        for x in (-14..110).step_by(13) {
            if (10..80).contains(&x) && (10..80).contains(&y) {
                continue;
            }
            shapes(
                &mut canvas,
                Vec2::new(x as f32 + 0.5, y as f32 + 0.25),
                which,
            );
            which += 1;
        }
    }
    // Around a clip's edges, straight and then under a transform.
    canvas.save();
    canvas
        .clip_rect(Rect::new(20.0, 20.0, 52.0, 76.0))
        .expect("a clip");
    for y in (8..90).step_by(5) {
        for x in (8..64).step_by(5) {
            shapes(&mut canvas, Vec2::new(x as f32, y as f32 + 0.5), which);
            which += 1;
        }
    }
    // A corner 5.5 pixels outside each edge and pointing at it: nearer than
    // its miter reaches, and farther than its width does.
    for (which, at) in [
        (5, Vec2::new(14.5, 40.0)),
        (11, Vec2::new(57.5, 50.0)),
        (17, Vec2::new(30.0, 14.5)),
        (23, Vec2::new(40.0, 81.5)),
    ] {
        shapes(&mut canvas, at, which);
    }
    // A hairline, which is drawn a pixel wide whatever it asked for, with
    // a limit that lets its miter run: its corner is 2.6 pixels outside the
    // edge and its point 3.6 past that. And a wide stroke with a limit
    // under two, which the tessellator holds to two: its corner is 33.5
    // pixels outside and its point 34.9 past that, where a limit of one
    // and a half would stop at thirty.
    for (limit, width, at, arm) in [
        (20.0, 0.0, Vec2::new(17.4, 30.0), Vec2::new(-8.0, 1.12)),
        (100.0, 0.0, Vec2::new(17.4, 62.0), Vec2::new(-8.0, 1.12)),
        (1.0, 40.0, Vec2::new(-13.5, 46.0), Vec2::new(-48.0, 33.6)),
    ] {
        let mut corner = PathBuilder::new();
        corner
            .move_to(at + arm)
            .line_to(at)
            .line_to(at + Vec2::new(arm.x, -arm.y));
        let mut paint = Paint::stroke(Color::WHITE, width);
        if let emblema_core::Style::Stroke(stroke) = &mut paint.style {
            stroke.miter_limit = limit;
        }
        canvas.draw_path(&corner.build(), &paint).expect("a corner");
    }
    canvas.restore();
    canvas.save();
    canvas
        .clip_rect(Rect::new(56.0, 20.0, 80.0, 76.0))
        .expect("a clip");
    canvas.translate(68.0, 48.0).rotate(0.4).scale(1.5, 0.75);
    for y in (-48..48).step_by(6) {
        for x in (-24..24).step_by(6) {
            shapes(&mut canvas, Vec2::new(x as f32, y as f32), which);
            which += 1;
        }
    }
    canvas.restore();
    canvas.finish()
}

fn vertices(recording: &Recording) -> usize {
    recording
        .passes
        .iter()
        .map(|p| p.batch.vertices().len())
        .sum()
}

#[test]
fn leaving_out_what_lies_outside_the_clip_changes_no_pixel() {
    let (kept, culled) = (recorded(true), recorded(false));
    assert_eq!(kept.passes.len(), 1);
    assert_eq!(culled.passes.len(), 1);
    let (all, some) = (vertices(&kept), vertices(&culled));
    eprintln!("{all} vertices with every draw kept, {some} without those outside the clip");
    assert!(some < all, "{some} of {all} vertices were recorded");
    assert!(some > 0);
    let mut ran = 0;

    macro_rules! check {
        ($ctx:expr, $backend:literal) => {{
            let mut ctx = $ctx;
            let mut render = |recording: &Recording| {
                let pass = &recording.passes[0];
                let mut target = ctx
                    .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
                    .expect("target");
                ctx.submit_batch(&mut target, &pass.batch, pass.descriptor)
                    .expect("submit");
                let pixels = ctx.read_texture(&mut target).expect("readback");
                ctx.destroy_texture(target);
                pixels
            };
            let (with, without) = (render(&kept), render(&culled));
            let differing = with
                .chunks(4)
                .zip(without.chunks(4))
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, _)| (i % SIZE.width as usize, i / SIZE.width as usize))
                .collect::<Vec<_>>();
            assert!(
                differing.is_empty(),
                "{}: {} pixels differ, the first at {:?}",
                $backend,
                differing.len(),
                differing[0]
            );
            // And something was drawn inside each clip and at the edges.
            let lit = with.chunks(4).filter(|p| p[..3] != [0, 0, 0]).count();
            assert!(lit > 1500, "{}: only {lit} pixels were drawn", $backend);
            ran += 1;
        }};
    }
    if let Ok(ctx) = Validated::new(DevicePreference::Auto) {
        check!(ctx, "vulkan");
    }
    if let Ok(ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check!(ctx, "gles");
    }
    assert!(ran > 0, "no backend available");
}
