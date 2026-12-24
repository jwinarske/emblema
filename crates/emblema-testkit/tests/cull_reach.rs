//! Culling by where a draw's geometry can reach changes no pixel (#525).
//!
//! `Batch::cull_occluded` cuts a draw around the opaque rectangles drawn
//! after it, and now only around the ones lying over where its geometry can
//! reach, keeping only the pieces it reaches. The reach is a box around the
//! vertices, two pixels wider, so what is drawn here is what would show a
//! reach too small: antialiased paths, strokes and turned shapes whose edges
//! pass under, beside and a fraction of a pixel from opaque rectangles, on a
//! target that is not square. Each scene is compared with the same scene
//! with nothing culled, exactly, on both backends.

use emblema_core::{
    Canvas, Color, Extent2D, GradientStop, Paint, Path, Recording, Rect, Shader, TileMode, Vec2,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D::new(200, 136);

/// A value in `0..1` that differs from call to call and not from run to run.
fn next(state: &mut u32) -> f32 {
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*state >> 8) as f32 / (1u32 << 24) as f32
}

fn scene(seed: u32, keep_hidden: bool) -> Recording {
    let mut canvas = Canvas::new(SIZE);
    if keep_hidden {
        canvas.keep_hidden_draws();
    }
    canvas.clear(Color::srgb(0.05, 0.05, 0.08, 1.0));
    let mut state = seed;
    let (w, h) = (SIZE.width as f32, SIZE.height as f32);
    for i in 0..48 {
        let (x, y) = (next(&mut state) * w, next(&mut state) * h);
        let (across, down) = (6.0 + next(&mut state) * 50.0, 6.0 + next(&mut state) * 40.0);
        let color = Color::srgb(
            next(&mut state),
            next(&mut state),
            next(&mut state),
            if i % 5 == 4 { 0.6 } else { 1.0 },
        );
        match i % 6 {
            // What occludes: opaque rectangles, on the pixel grid and off it.
            0 | 1 => {
                let (x, y) = if i % 12 == 0 {
                    (x.round(), y.round())
                } else {
                    (x, y)
                };
                canvas
                    .draw_rect(Rect::new(x, y, x + across, y + down), &Paint::fill(color))
                    .expect("a rectangle");
            }
            // An antialiased triangle, whose edges are not the box's.
            2 => {
                let mut path = Path::builder();
                path.move_to(Vec2::new(x, y));
                path.line_to(Vec2::new(x + across, y + down * 0.3));
                path.line_to(Vec2::new(x + across * 0.2, y + down));
                path.close();
                canvas
                    .draw_path(&path.build(), &Paint::fill(color))
                    .expect("a triangle");
            }
            // A stroke, which is wider than the points it is given.
            3 => {
                canvas
                    .draw_line(
                        Vec2::new(x, y),
                        Vec2::new(x + across, y + down),
                        &Paint::stroke(color, 1.0 + next(&mut state) * 6.0),
                    )
                    .expect("a line");
            }
            // A turned rectangle, which is no occluder and has corners out
            // past its own sides.
            4 => {
                canvas.save();
                canvas.translate(x, y);
                canvas.rotate(next(&mut state) * 3.0);
                canvas
                    .draw_rect(
                        Rect::new(-across * 0.5, -down * 0.5, across * 0.5, down * 0.5),
                        &Paint::fill(color),
                    )
                    .expect("a turned rectangle");
                canvas.restore();
            }
            // A gradient, the draw culling was made to save.
            _ => {
                let ramp = Shader::LinearGradient {
                    start: Vec2::new(x, y),
                    end: Vec2::new(x + across, y + down),
                    stops: vec![
                        GradientStop::new(Color::srgb(0.9, 0.3, 0.2, 1.0), 0.0),
                        GradientStop::new(color, 1.0),
                    ],
                    tile: TileMode::Clamp,
                };
                canvas
                    .draw_rect(
                        Rect::new(x, y, x + across * 1.5, y + down * 1.5),
                        &Paint::default().with_shader(ramp),
                    )
                    .expect("a gradient");
            }
        }
    }
    canvas.finish()
}

fn compare<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mut cut = 0;
    for seed in 1..=24u32 {
        let (culled, whole) = (scene(seed, false), scene(seed, true));
        let count = |recording: &Recording| {
            let draws = recording.passes.iter().flat_map(|pass| pass.batch.draws());
            draws.filter(|draw| draw.clip.is_some()).count()
        };
        cut += count(&culled);
        let mut render = |recording: &Recording| {
            emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
                .expect("the recording renders")
        };
        let (culled, whole) = (render(&culled), render(&whole));
        let differ = culled
            .chunks_exact(4)
            .zip(whole.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(differ, 0, "{backend}, scene {seed}: {differ} pixels differ");
    }
    // And the scenes are ones culling does something to.
    assert!(cut > 100, "{backend}: {cut} draws were cut");
}

#[test]
fn culling_by_reach_changes_no_pixel() {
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
