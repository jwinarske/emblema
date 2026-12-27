//! A draw that needs a copy of what is under it, and shows nowhere, is left
//! out, and the picture is the same.
//!
//! The copy costs a pass over the whole target. A picture larger than its
//! window, or one that hides a part of itself behind a clip, has draws that
//! put nothing on the target, and none of them is worth one. A draw taken to
//! show nowhere that does show is a missing shape, so the scenes here step
//! shapes over each edge of the target, of a scissor and of a shaped clip,
//! and are rendered with such draws left out and with all of them kept.
//!
//! Compared pixel for pixel without antialiasing, for the reason
//! `copy_reuse.rs` gives.

use emblema_core::{
    BlendMode, Canvas, Color, ColorFilter, Extent2D, Layer, Paint, Path, PathBuilder, Recording,
    Rect, Style,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use glam::Vec2;

const SIZE: Extent2D = Extent2D::new(192, 192);

fn ground(keep: bool) -> Canvas {
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    if keep {
        canvas.keep_hidden_draws();
    }
    canvas.clear(Color::srgb(0.2, 0.25, 0.3, 1.0));
    for band in 0..12 {
        let y = 16.0 * band as f32;
        canvas
            .draw_rect(
                Rect::new(0.0, y, 192.0, y + 9.0),
                &Paint::fill(Color::srgb(0.3 + 0.05 * band as f32, 0.6, 0.4, 1.0))
                    .with_anti_alias(false),
            )
            .expect("a band");
    }
    canvas
}

fn diamond(center: Vec2, reach: f32) -> Path {
    let mut path = PathBuilder::new();
    path.move_to(center + Vec2::new(0.0, -reach))
        .line_to(center + Vec2::new(reach, 0.0))
        .line_to(center + Vec2::new(0.0, reach))
        .line_to(center + Vec2::new(-reach, 0.0))
        .close();
    path.build()
}

/// A shape about `at`, of a kind, a mode and a transform by `which`.
fn blended(canvas: &mut Canvas, at: Vec2, which: usize) {
    let mode = [
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::Difference,
    ][which % 3];
    let color = Color::srgb(0.9, 0.3 + 0.1 * (which % 5) as f32, 0.2, 0.8);
    let fill = Paint::fill(color).with_blend(mode).with_anti_alias(false);
    let stroke = Paint::stroke(color, 5.0)
        .with_blend(mode)
        .with_anti_alias(false);
    canvas.save();
    canvas.translate(at.x, at.y);
    if which % 4 == 3 {
        canvas.rotate(0.6).scale(1.4, 0.7);
    }
    let shape = Rect::new(-9.0, -7.0, 9.0, 7.0);
    match which % 8 {
        // A stroke that reaches much farther than its outline, and its
        // corner's miter farther still.
        7 => {
            let mut wide = Paint::stroke(color, 14.0)
                .with_blend(mode)
                .with_anti_alias(false);
            if let Style::Stroke(style) = &mut wide.style {
                style.miter_limit = 8.0;
            }
            let mut corner = PathBuilder::new();
            corner
                .move_to(Vec2::new(-6.0, -3.0))
                .line_to(Vec2::new(6.0, 0.0))
                .line_to(Vec2::new(-6.0, 3.0));
            canvas.draw_path(&corner.build(), &wide)
        }
        0 => canvas.draw_rect(shape, &fill),
        1 => canvas.draw_circle(Vec2::ZERO, 8.0, &fill),
        2 => canvas.draw_path(&diamond(Vec2::ZERO, 9.0), &stroke),
        3 => canvas.draw_rrect(shape, 3.0, &stroke),
        4 => canvas.draw_oval(shape, &fill),
        5 => canvas.draw_line(Vec2::new(-8.0, -5.0), Vec2::new(8.0, 6.0), &stroke),
        _ => canvas.draw_path(&diamond(Vec2::ZERO, 9.0), &fill),
    }
    .expect("a blended shape");
    canvas.restore();
}

/// Shapes stepped over each edge of `edges`, from inside it to well past.
fn over_the_edges(canvas: &mut Canvas, edges: Rect, first: usize) {
    let middle = Vec2::new(
        (edges.left + edges.right) / 2.0,
        (edges.top + edges.bottom) / 2.0,
    );
    let mut which = first;
    // Out to where the longest miter no longer reaches.
    for step in 0..60 {
        let past = step as f32 - 4.0;
        let along = 5.0 * (step % 9) as f32 - 20.0;
        for at in [
            Vec2::new(edges.left - past, middle.y + along),
            Vec2::new(edges.right + past, middle.y - along),
            Vec2::new(middle.x + along, edges.top - past),
            Vec2::new(middle.x - along, edges.bottom + past),
        ] {
            blended(canvas, at, which);
            which += 1;
        }
    }
}

fn scenes(keep: bool) -> Vec<(&'static str, Recording)> {
    let whole = Rect::new(0.0, 0.0, 192.0, 192.0);
    let inner = Rect::new(60.0, 50.0, 130.0, 140.0);

    let mut target = ground(keep);
    over_the_edges(&mut target, whole, 0);

    let mut scissor = ground(keep);
    scissor.clip_rect(inner).expect("a scissor");
    over_the_edges(&mut scissor, inner, 1);

    let mut shaped = ground(keep);
    shaped
        .clip_path(&diamond(Vec2::new(95.0, 95.0), 45.0))
        .expect("a shaped clip");
    over_the_edges(&mut shaped, Rect::new(50.0, 50.0, 140.0, 140.0), 2);

    // One with straight sides, where the whole of a side is its box's edge.
    let mut sided = ground(keep);
    let mut hexagon = PathBuilder::new();
    hexagon
        .move_to(Vec2::new(60.0, 50.0))
        .line_to(Vec2::new(120.0, 50.0))
        .line_to(Vec2::new(130.0, 60.0))
        .line_to(Vec2::new(130.0, 140.0))
        .line_to(Vec2::new(70.0, 140.0))
        .line_to(Vec2::new(60.0, 130.0))
        .close();
    sided.clip_path(&hexagon.build()).expect("a shaped clip");
    over_the_edges(&mut sided, inner, 5);

    // Two clips that leave a corner between them, one of them turned, and a
    // cut in between, after which both are made again.
    let mut nested = ground(keep);
    nested
        .clip_path(&diamond(Vec2::new(80.0, 95.0), 50.0))
        .expect("a clip");
    blended(&mut nested, Vec2::new(80.0, 95.0), 1);
    nested.save();
    nested.translate(120.0, 95.0).rotate(0.4);
    nested
        .clip_path(&diamond(Vec2::ZERO, 40.0))
        .expect("a clip in a clip");
    nested.restore();
    over_the_edges(&mut nested, Rect::new(84.0, 60.0, 130.0, 130.0), 3);

    // Inside a layer, in a scissor of its own.
    let mut layer = ground(keep);
    layer.save_layer_bounds(Layer::opacity(0.8), inner);
    over_the_edges(&mut layer, inner, 4);
    layer.restore();

    // Inside a layer whose filter gives its empty pixels a color, which shows
    // how far the layer goes, by everything drawn into it.
    let mut lifted = ground(keep);
    lifted.save_layer(Layer::opacity(0.8).with_color_filter(ColorFilter::Matrix {
        columns: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
        offset: [0.2, 0.1, 0.0, 0.5],
        form: Default::default(),
    }));
    lifted.clip_rect(inner).expect("a scissor");
    blended(&mut lifted, Vec2::new(20.0, 95.0), 0);
    lifted
        .draw_rect(
            Rect::new(70.0, 80.0, 90.0, 100.0),
            &Paint::fill(Color::srgb(0.1, 0.2, 0.9, 1.0)).with_anti_alias(false),
        )
        .expect("what the scissor leaves");
    lifted.restore();

    vec![
        ("lifted", lifted.finish()),
        ("target", target.finish()),
        ("scissor", scissor.finish()),
        ("shaped", shaped.finish()),
        ("sided", sided.finish()),
        ("nested", nested.finish()),
        ("layer", layer.finish()),
    ]
}

fn compare<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    for ((scene, left_out), (_, kept)) in scenes(false).iter().zip(&scenes(true)) {
        let mut render = |recording: &Recording| {
            emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
                .expect("the recording renders")
        };
        let (without, with) = (render(left_out), render(kept));
        let differing: Vec<_> = without
            .chunks(4)
            .zip(with.chunks(4))
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| (i % SIZE.width as usize, i / SIZE.width as usize))
            .collect();
        assert!(
            differing.is_empty(),
            "{backend}, {scene}: {} pixels differ, the first at {:?}",
            differing.len(),
            differing[0]
        );
    }
}

#[test]
fn a_blend_that_shows_nowhere_is_not_missed() {
    let mut ran = 0;
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        compare::<VulkanHal>(&mut ctx, "vulkan");
        ran += 1;
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        compare::<GlesHal>(&mut ctx, "gles");
        ran += 1;
    }
    assert!(ran > 0, "no backend available");
}

/// The passes of a frame with one large soft light fill, `draw` having set
/// what confines it.
fn passes(place: Rect, confine: impl Fn(&mut Canvas)) -> usize {
    let mut canvas = ground(false);
    confine(&mut canvas);
    let paint = Paint::fill(Color::srgb(0.9, 0.5, 0.2, 0.8)).with_blend(BlendMode::SoftLight);
    canvas.draw_rect(place, &paint).expect("a large fill");
    canvas.finish().passes.len()
}

#[test]
fn a_blend_that_shows_nowhere_cuts_no_pass() {
    let on = Rect::new(10.0, 10.0, 180.0, 180.0);
    let off = Rect::new(200.0, 10.0, 400.0, 180.0);
    let clip = |center: Vec2| {
        move |canvas: &mut Canvas| {
            canvas.clip_path(&diamond(center, 40.0)).expect("a clip");
        }
    };
    let scissor = |rect: Rect| {
        move |canvas: &mut Canvas| {
            canvas.clip_rect(rect).expect("a scissor");
        }
    };
    // One that shows is a cut, so the rest are not one for another reason.
    assert_eq!(passes(on, |_| {}), 2, "in full view");
    assert_eq!(passes(on, clip(Vec2::new(90.0, 90.0))), 2, "in a clip");

    assert_eq!(passes(off, |_| {}), 1, "off the target");
    assert_eq!(
        passes(on, clip(Vec2::new(300.0, 90.0))),
        1,
        "in a clip off the target"
    );
    assert_eq!(
        passes(
            Rect::new(100.0, 10.0, 190.0, 180.0),
            clip(Vec2::new(45.0, 90.0))
        ),
        1,
        "beside its clip"
    );
    assert_eq!(
        passes(
            Rect::new(100.0, 10.0, 190.0, 180.0),
            scissor(Rect::new(10.0, 10.0, 80.0, 180.0))
        ),
        1,
        "beside its scissor"
    );
    let two = |canvas: &mut Canvas| {
        clip(Vec2::new(45.0, 90.0))(canvas);
        clip(Vec2::new(145.0, 90.0))(canvas);
    };
    assert_eq!(passes(on, two), 1, "in two clips that do not meet");
}

/// A shape left out asks for the same smoothing as one that is drawn: the
/// edges of everything else in the pass hang on it.
#[test]
fn a_blend_that_shows_nowhere_still_asks_for_smoothing() {
    let samples = |place: Rect, smooth: bool| {
        let mut canvas = ground(false);
        canvas
            .clip_path(&diamond(Vec2::new(95.0, 95.0), 45.0))
            .expect("a clip");
        let paint = Paint::fill(Color::srgb(0.9, 0.5, 0.2, 0.8))
            .with_blend(BlendMode::Overlay)
            .with_anti_alias(smooth);
        canvas.draw_rect(place, &paint).expect("a blend");
        canvas
            .draw_rect(
                Rect::new(20.0, 20.0, 170.0, 170.0),
                &Paint::fill(Color::WHITE).with_anti_alias(false),
            )
            .expect("a plain rectangle");
        let passes = canvas.finish().passes;
        passes.last().map(|pass| pass.descriptor.samples)
    };
    let off = Rect::new(400.0, 20.0, 500.0, 170.0);
    assert_eq!(samples(off, true), Some(4));
    assert_eq!(samples(off, false), Some(1));
}

/// Whether a frame is drawn, and over which background, does not hang on
/// whether a blended shape is in view.
#[test]
fn a_blend_that_shows_nowhere_leaves_the_frame_as_one_that_shows() {
    let on = Rect::new(10.0, 10.0, 180.0, 180.0);
    let off = Rect::new(400.0, 10.0, 600.0, 180.0);
    let paint = Paint::fill(Color::srgb(0.9, 0.5, 0.2, 0.8))
        .with_blend(BlendMode::Overlay)
        .with_anti_alias(false);
    for place in [on, off] {
        // Never cleared: the cut is what lets the smooth shape after it draw.
        let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
        canvas.draw_rect(place, &paint).expect("a blend");
        canvas
            .draw_path(
                &diamond(Vec2::new(95.0, 95.0), 45.0),
                &Paint::fill(Color::WHITE),
            )
            .expect("a smooth shape");
        for pass in &canvas.finish().passes {
            let descriptor = &pass.descriptor;
            assert!(descriptor.samples == 1 || descriptor.clear.is_some());
        }

        // A second background comes too late after a blend with the first.
        let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
        canvas.clear(Color::BLACK);
        canvas.draw_rect(place, &paint).expect("a blend");
        canvas.clear(Color::WHITE);
        let passes = canvas.finish().passes;
        assert_eq!(
            passes.first().and_then(|pass| pass.descriptor.clear),
            Some([0.0, 0.0, 0.0, 1.0])
        );
    }
}
