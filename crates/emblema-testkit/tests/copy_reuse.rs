//! A copy of the target made for one read serves a later one, and the
//! picture is the same as with a copy for each (#516).
//!
//! A backdrop filter and a draw blended in the shader both read what is
//! under them, from a copy the canvas makes by cutting its pass: a pass
//! over the whole target drawn again. The copy still holds what is under a
//! later read wherever nothing has been drawn since, so the canvas keeps
//! track of where draws have landed and cuts again only for a read that
//! lies over one. A read taken to be clear that is not blends with a stale
//! picture, so the scenes here put a plain draw before each read at every
//! distance from it, over it and beside it, and are rendered both ways on
//! both backends.
//!
//! What is compared pixel for pixel asks for no antialiasing. A cut
//! resolves the pass's samples, and what is drawn over an edge afterward
//! blends with the resolved pixel and not sample by sample, so two
//! recordings that cut in different places differ along such edges
//! whichever is right. Without samples the two are the same arithmetic, and
//! any difference is a read of the wrong picture.
//!
//! The batch gives a draw no copy to read where the canvas reused one it
//! should not have, so a recording is also checked for that alone, which
//! needs no device and holds with antialiasing on.

use std::collections::HashSet;

use emblema_core::{
    BlendMode, Canvas, Color, Extent2D, ImageFilter, Layer, Paint, PathBuilder, Recording, Rect,
    Style,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use glam::Vec2;

const SIZE: Extent2D = Extent2D::new(256, 256);

const MODES: [BlendMode; 6] = [
    BlendMode::Darken,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Difference,
    BlendMode::ColorDodge,
    BlendMode::Exclusion,
];

fn hue(which: usize, alpha: f32) -> Color {
    Color::srgb(
        0.25 + 0.12 * (which % 6) as f32,
        0.85 - 0.14 * (which % 5) as f32,
        0.3 + 0.2 * (which % 4) as f32,
        alpha,
    )
}

/// A canvas over a ground with something to read in every pixel.
fn ground(every_read_cuts: bool, in_shader: bool) -> Canvas {
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(in_shader);
    if every_read_cuts {
        canvas.cut_for_every_read();
    }
    canvas.clear(Color::srgb(0.2, 0.25, 0.3, 1.0));
    for band in 0..16 {
        let y = 16.0 * band as f32;
        canvas
            .draw_rect(
                Rect::new(0.0, y, 256.0, y + 9.0),
                &Paint::fill(hue(band, 1.0)).with_anti_alias(false),
            )
            .expect("a band");
    }
    canvas
}

/// One shape read from under itself at `at`, of a kind and a mode by `which`.
fn blended(canvas: &mut Canvas, at: Vec2, which: usize) {
    let mode = MODES[which % MODES.len()];
    let fill = Paint::fill(hue(which, if which % 3 == 0 { 0.7 } else { 1.0 }))
        .with_blend(mode)
        .with_anti_alias(false);
    // Wide: half of it is farther than the slack a box is given, so a box
    // without the stroke in it reads a stale copy where a draw lies under
    // the stroke and outside the outline.
    let mut stroke = Paint::stroke(hue(which + 2, 0.9), 16.0)
        .with_blend(mode)
        .with_anti_alias(false);
    match which % 6 {
        0 => canvas.draw_rect(Rect::new(at.x, at.y, at.x + 14.0, at.y + 11.0), &fill),
        1 => canvas.draw_circle(at + Vec2::splat(7.0), 7.0, &fill),
        2 => canvas.draw_rrect(Rect::new(at.x, at.y, at.x + 15.0, at.y + 10.0), 3.0, &fill),
        3 => canvas.draw_oval(Rect::new(at.x, at.y, at.x + 14.0, at.y + 9.0), &stroke),
        4 => canvas.draw_line(at, at + Vec2::new(13.0, 9.0), &stroke),
        _ => {
            // A corner whose miter runs well past its outline.
            if let Style::Stroke(style) = &mut stroke.style {
                style.miter_limit = 6.0;
                style.width = 3.0;
            }
            let mut corner = PathBuilder::new();
            corner
                .move_to(at + Vec2::new(12.0, 0.0))
                .line_to(at + Vec2::new(0.0, 4.0))
                .line_to(at + Vec2::new(12.0, 8.0));
            canvas.draw_path(&corner.build(), &stroke)
        }
    }
    .expect("a blended shape");
}

/// A plain draw `away` from where the next read is, which is over it for a
/// small offset and beside it for a large one.
fn plain(canvas: &mut Canvas, at: Vec2, away: Vec2, which: usize) {
    let at = at + away;
    canvas
        .draw_rect(
            Rect::new(at.x, at.y, at.x + 6.0, at.y + 6.0),
            &Paint::fill(hue(which + 3, 1.0)).with_anti_alias(false),
        )
        .expect("a plain draw");
}

/// Offsets from a read to the plain draw made before it: over it, against
/// each of its sides, a few pixels clear of each, and far away.
fn offsets() -> Vec<Vec2> {
    let mut all = vec![Vec2::new(4.0, 2.0), Vec2::new(-100.0, 90.0)];
    for gap in [0.0, 1.0, 2.0, 3.0, 5.0, 8.0, 13.0] {
        all.push(Vec2::new(-6.0 - gap, 2.0));
        all.push(Vec2::new(15.0 + gap, 3.0));
        all.push(Vec2::new(3.0, -6.0 - gap));
        all.push(Vec2::new(5.0, 11.0 + gap));
        all.push(Vec2::new(-6.0 - gap, -6.0 - gap));
    }
    all
}

/// Shapes blended in the shader across the target, a plain draw before each.
fn blends(every_read_cuts: bool) -> Recording {
    let mut canvas = ground(every_read_cuts, true);
    let offsets = offsets();
    let mut which = 0;
    // Plainly placed.
    for row in 0..6 {
        for column in 0..6 {
            let at = Vec2::new(14.0 + 40.0 * column as f32, 12.0 + 26.0 * row as f32);
            plain(&mut canvas, at, offsets[which % offsets.len()], which);
            blended(&mut canvas, at, which);
            which += 1;
        }
    }
    // Under a transform, where a box is the box around a turned one.
    canvas.save();
    canvas.translate(128.0, 200.0).rotate(0.5).scale(1.3, 0.8);
    for column in -3..3 {
        let at = Vec2::new(34.0 * column as f32, -6.0);
        plain(&mut canvas, at, offsets[which % offsets.len()], which);
        blended(&mut canvas, at, which);
        which += 1;
    }
    canvas.restore();
    // Inside a layer, which has a pass and a copy of its own, and whose
    // composite is itself a read of what is under the layer.
    canvas.save_layer(Layer::opacity(0.8).with_blend(BlendMode::Darken));
    for column in 0..6 {
        let at = Vec2::new(20.0 + 38.0 * column as f32, 226.0);
        plain(&mut canvas, at, offsets[which % offsets.len()], which);
        blended(&mut canvas, at, which);
        which += 1;
    }
    canvas.restore();
    // Under a clip that is a shape: a cut makes the clip again, and the
    // making of it is not a draw over anything.
    canvas.save();
    let mut shape = PathBuilder::new();
    shape
        .move_to(Vec2::new(8.0, 170.0))
        .line_to(Vec2::new(250.0, 176.0))
        .line_to(Vec2::new(240.0, 222.0))
        .line_to(Vec2::new(16.0, 216.0))
        .close();
    canvas.clip_path(&shape.build()).expect("a clip");
    for column in 0..6 {
        let at = Vec2::new(
            18.0 + 39.0 * column as f32,
            180.0 + 4.0 * (column % 3) as f32,
        );
        plain(&mut canvas, at, offsets[which % offsets.len()], which);
        blended(&mut canvas, at, which);
        which += 1;
    }
    canvas.restore();
    canvas.finish()
}

/// Panels of frosted glass across the target, a plain draw before each, and
/// a blended shape among them reading the copy a panel made.
fn panels(every_read_cuts: bool, in_shader: bool) -> Recording {
    let mut canvas = ground(every_read_cuts, in_shader);
    let offsets = offsets();
    let mut which = 0;
    for row in 0..4 {
        for column in 0..4 {
            let at = Vec2::new(10.0 + 62.0 * column as f32, 8.0 + 60.0 * row as f32);
            // Before the panel, somewhere about it. The blur's taps reach
            // twelve pixels past the panel's own edge at the wider of the
            // two deviations, where a draw may lie without lying under the
            // panel: what they read there is the panel's edge and not the
            // draw, so a copy made before the draw still serves.
            let away = offsets[which % offsets.len()];
            let scaled = Vec2::new(away.x * 2.0, away.y * 2.5);
            plain(&mut canvas, at, scaled, which);
            canvas.save();
            canvas
                .clip_rect(Rect::new(at.x, at.y, at.x + 34.0, at.y + 28.0))
                .expect("a clip");
            let sigma = if column % 2 == 0 { 2.5 } else { 7.0 };
            let mut layer = Layer::opacity(1.0).with_backdrop_blur(sigma);
            if row == 2 {
                // One capture for the row, filtered whole.
                layer = layer.with_backdrop_id(5);
            }
            canvas.save_layer(layer);
            canvas
                .draw_rect(
                    Rect::new(at.x + 4.0, at.y + 4.0, at.x + 20.0, at.y + 9.0),
                    &Paint::fill(Color::srgb(1.0, 1.0, 1.0, 0.5)).with_anti_alias(false),
                )
                .expect("a label");
            canvas.restore();
            canvas.restore();
            if in_shader && column % 2 == 1 {
                blended(&mut canvas, at + Vec2::new(38.0, 30.0), which);
            }
            which += 1;
        }
    }
    canvas.finish()
}

/// Reads whose reach is not the box of what was asked for, each with a
/// plain draw where only the true reach finds it. `smooth` asks for
/// antialiasing, which is what draws a shape by a distance field.
fn awkward(every_read_cuts: bool, smooth: bool) -> Recording {
    let mut canvas = ground(every_read_cuts, true);
    let fill = |which: usize| Paint::fill(hue(which, 1.0)).with_anti_alias(smooth);
    let read = |which: usize| fill(which).with_blend(MODES[which % MODES.len()]);
    let rect = |x: f32, y: f32, w: f32, h: f32| Rect::new(x, y, x + w, y + h);
    // A copy for the rest to read or not.
    canvas
        .draw_rect(rect(2.0, 2.0, 8.0, 8.0), &read(0))
        .expect("the first read");

    // A shared backdrop is captured whole: the second panel naming the id
    // reads where a draw was made before the first.
    canvas
        .draw_rect(rect(70.0, 8.0, 30.0, 20.0), &fill(1))
        .expect("behind the second panel");
    for x in [20.0, 70.0] {
        canvas.save();
        canvas.clip_rect(rect(x, 8.0, 30.0, 20.0)).expect("a clip");
        canvas.save_layer(
            Layer::opacity(1.0)
                .with_backdrop_blur(1.5)
                .with_backdrop_id(11),
        );
        canvas.restore();
        canvas.restore();
    }

    // A backdrop moved by a matrix reads from where the matrix brings it.
    canvas
        .draw_rect(rect(200.0, 10.0, 30.0, 16.0), &fill(2))
        .expect("where the matrix reads");
    let moved = ImageFilter::Matrix {
        transform: glam::Affine2::from_translation(Vec2::new(-70.0, 0.0)).into(),
    };
    canvas
        .save_layer_backdrop(
            Layer::opacity(1.0),
            Some(rect(130.0, 8.0, 30.0, 20.0)),
            &moved,
        )
        .expect("a moved backdrop");
    canvas.restore();

    // A layer composited by an advanced mode and moved by a matrix reads
    // where it lands and not where it was drawn.
    canvas
        .draw_rect(rect(120.0, 44.0, 24.0, 16.0), &fill(3))
        .expect("where the layer lands");
    canvas.save_layer_bounds(
        Layer::opacity(1.0)
            .with_blend(BlendMode::Darken)
            .with_matrix(glam::Affine2::from_translation(Vec2::new(100.0, 0.0))),
        rect(20.0, 44.0, 24.0, 16.0),
    );
    canvas
        .draw_rect(rect(20.0, 44.0, 24.0, 16.0), &fill(4))
        .expect("in the layer");
    canvas.restore();

    // A mask blur reaches three deviations past the shape: twelve pixels,
    // and the draw before it ends nine from the shape.
    canvas
        .draw_rect(rect(190.0, 44.0, 7.0, 16.0), &fill(5))
        .expect("under the blur");
    canvas
        .draw_rect(rect(206.0, 44.0, 20.0, 16.0), &read(5).with_mask_blur(4.0))
        .expect("a blurred read");

    // A turned square reaches its box at four corners, and two of them are
    // not the corners of the box around the other two.
    for (at, away) in [
        (Vec2::new(40.0, 100.0), Vec2::new(-21.0, -3.0)),
        (Vec2::new(110.0, 100.0), Vec2::new(15.0, -3.0)),
        (Vec2::new(180.0, 100.0), Vec2::new(-3.0, -21.0)),
        (Vec2::new(230.0, 100.0), Vec2::new(-3.0, 15.0)),
    ] {
        let dot = at + away;
        canvas
            .draw_rect(rect(dot.x, dot.y, 6.0, 6.0), &fill(6))
            .expect("at a corner");
        canvas.save();
        canvas
            .translate(at.x, at.y)
            .rotate(std::f32::consts::FRAC_PI_4);
        canvas
            .draw_rect(rect(-14.0, -14.0, 28.0, 28.0), &read(1))
            .expect("a turned read");
        canvas.restore();
    }

    // A miter that runs far past its corner, the draw before it at its tip.
    canvas
        .draw_rect(rect(20.0, 147.0, 6.0, 6.0), &fill(7))
        .expect("at the tip");
    let mut stroke = Paint::stroke(hue(2, 1.0), 6.0)
        .with_blend(BlendMode::Screen)
        .with_anti_alias(smooth);
    if let Style::Stroke(style) = &mut stroke.style {
        style.miter_limit = 12.0;
    }
    let mut corner = PathBuilder::new();
    corner
        .move_to(Vec2::new(90.0, 144.0))
        .line_to(Vec2::new(50.0, 150.0))
        .line_to(Vec2::new(90.0, 156.0));
    canvas
        .draw_path(&corner.build(), &stroke)
        .expect("a corner");

    // Shapes drawn by a field, under a scale: the quad is set out from the
    // shape by a unit of the canvas's, which is eight pixels here, and the
    // draws before each lie under that and seven pixels from the shape.
    canvas.save();
    canvas.translate(0.0, 170.0).scale(8.0, 8.0);
    for (column, kind) in (0..4).enumerate() {
        let x = 0.5 + 7.5 * column as f32;
        canvas
            .draw_rect(rect(x + 5.85, 3.0, 0.75, 2.0), &fill(8))
            .expect("beside");
        canvas
            .draw_rect(rect(x + 1.0, 7.85, 2.0, 0.75), &fill(9))
            .expect("below");
        let paint = read(kind + 2);
        match kind {
            0 => canvas.draw_circle(Vec2::new(x + 2.5, 4.5), 2.5, &paint),
            1 => canvas.draw_rrect(rect(x, 2.0, 5.0, 5.0), 1.5, &paint),
            2 => canvas.draw_oval(rect(x, 2.0, 5.0, 5.0), &paint),
            _ => canvas.draw_rect(
                rect(x + 0.5, 2.5, 4.0, 4.0),
                &Paint::stroke(hue(3, 1.0), 1.0)
                    .with_blend(BlendMode::Overlay)
                    .with_anti_alias(smooth),
            ),
        }
        .expect("a shape by a field");
    }
    canvas.restore();
    canvas.finish()
}

/// Every draw in a mode that has to read what is under it was given a copy. The batch gives
/// none to a draw that lies over something drawn since the copy it was
/// offered, which is how a read box that is too small shows.
fn every_read_has_its_copy(recording: &Recording) -> bool {
    recording.passes.iter().all(|pass| {
        pass.batch
            .draws()
            .iter()
            .all(|draw| !draw.blend.needs_advanced_equation() || draw.destination.is_some())
    })
}

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

fn same_picture<H: Hal>(ctx: &mut H::Context, backend: &str, scene: &str, pair: &[Recording; 2])
where
    H::Context: HalContext<Hal = H>,
{
    let [reused, every] = pair;
    let (with, without) = (render::<H>(ctx, reused), render::<H>(ctx, every));
    let differing = with
        .chunks(4)
        .zip(without.chunks(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (a, b))| {
            (
                i % SIZE.width as usize,
                i / SIZE.width as usize,
                a.to_vec(),
                b.to_vec(),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        differing.is_empty(),
        "{backend}, {scene}: {} pixels differ, the first at {:?}",
        differing.len(),
        differing[0]
    );
}

/// How many copies of what is under a draw the target's draws read: each a
/// texture, or a place of its own in one.
fn copies(recording: &Recording) -> usize {
    let mut read = HashSet::new();
    for (index, pass) in recording.passes.iter().enumerate() {
        // Not the draws made again in a part, which read what they did.
        for draw in pass.batch.draws().iter().filter(|d| d.offset.is_none()) {
            if let Some(slot) = draw.destination {
                let place = draw.destination_region.map(|region| region.origin);
                read.insert((index, slot, place));
            }
        }
    }
    read.len()
}

#[test]
fn a_copy_read_again_is_the_picture_a_copy_for_each_read_is() {
    let blends = [blends(false), blends(true)];
    let glass = [panels(false, false), panels(true, false)];
    let both = [panels(false, true), panels(true, true)];
    let reach = [awkward(false, false), awkward(true, false)];
    // With antialiasing, where the two are not the same arithmetic, a
    // recording is still one in which every read was given its copy.
    for smooth in [false, true] {
        assert!(every_read_has_its_copy(&awkward(false, smooth)), "{smooth}");
    }
    for recording in [&blends[0], &both[0]] {
        assert!(every_read_has_its_copy(recording));
    }
    for (scene, [reused, every]) in [
        ("blends", &blends),
        ("panels", &glass),
        ("both", &both),
        ("reach", &reach),
    ] {
        let (few, many) = (reused.passes.len(), every.passes.len());
        eprintln!("{scene}: {few} passes reading a copy again, {many} with one for each read");
        // Some reads lie over a draw and cut, and others lie clear of all
        // of them and do not. A panel's own passes are there either way.
        assert!(few > 2, "{scene}: nothing cut the pass");
        // The reads of `awkward` each lie over a draw, and all of them have a
        // copy made, though small ones that lie apart share a pass for it.
        match scene {
            "reach" => assert_eq!(copies(reused), copies(every), "{scene}"),
            _ => assert!(few < many, "{scene}: {few} passes of {many}"),
        }
    }
    let mut ran = 0;
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        same_picture::<VulkanHal>(&mut ctx, "vulkan", "blends", &blends);
        same_picture::<VulkanHal>(&mut ctx, "vulkan", "panels", &glass);
        same_picture::<VulkanHal>(&mut ctx, "vulkan", "both", &both);
        same_picture::<VulkanHal>(&mut ctx, "vulkan", "reach", &reach);
        ran += 1;
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        same_picture::<GlesHal>(&mut ctx, "gles", "blends", &blends);
        same_picture::<GlesHal>(&mut ctx, "gles", "panels", &glass);
        same_picture::<GlesHal>(&mut ctx, "gles", "both", &both);
        same_picture::<GlesHal>(&mut ctx, "gles", "reach", &reach);
        ran += 1;
    }
    assert!(ran > 0, "no backend available");
}

/// A draw between two reads that touches neither leaves one cut for both,
/// and one over the second read makes it two.
#[test]
fn a_draw_over_the_next_read_is_what_cuts_again() {
    // Reads too wide for a part of the target drawn again, which a small one
    // is given in place of a cut.
    let recorded = |between: Rect| {
        let mut canvas = ground(false, true);
        let paint = Paint::fill(hue(1, 1.0)).with_blend(BlendMode::Darken);
        canvas
            .draw_rect(Rect::new(10.0, 20.0, 245.0, 60.0), &paint)
            .expect("the first read");
        canvas
            .draw_rect(between, &Paint::fill(hue(2, 1.0)))
            .expect("between");
        canvas
            .draw_rect(Rect::new(10.0, 150.0, 245.0, 200.0), &paint)
            .expect("the second read");
        canvas.finish().passes.len()
    };
    // Each cut is a pass, and the frame is one more.
    assert_eq!(
        recorded(Rect::new(100.0, 90.0, 120.0, 110.0)),
        2,
        "clear of both"
    );
    assert_eq!(
        recorded(Rect::new(30.0, 30.0, 50.0, 50.0)),
        2,
        "over the first"
    );
    assert_eq!(
        recorded(Rect::new(140.0, 140.0, 160.0, 160.0)),
        3,
        "over the second"
    );
    assert_eq!(
        recorded(Rect::new(0.0, 0.0, 256.0, 256.0)),
        3,
        "over everything"
    );
}
