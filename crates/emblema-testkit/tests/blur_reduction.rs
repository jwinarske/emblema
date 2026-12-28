//! A blur run on a smaller copy is the same blur (#515).
//!
//! Above a deviation of eight a blur is run on a copy of half the size, and
//! that on a half of it, until what is left is eight or less. The copy is
//! made by sampling, and a layer is as often an odd number of texels across
//! as an even one, so the samples do not all land between four texels. With
//! one read a sample, lines a texel wide came out of the reduction as bands
//! of all and of nothing where they should be an even gray, and a blur cannot
//! put back what the copy lost.
//!
//! So this draws the finest patterns there are behind blurs either side of
//! the threshold, on both backends, and compares the middle of the field,
//! where a blur of any width should leave the same even tone. Lines down,
//! lines across and a checker, because a copy that averaged along one axis,
//! or along a diagonal, gets one of them right.
//!
//! And a blur along one axis is reduced along that axis alone, so the other
//! comes through untouched.

use emblema_core::{Canvas, Color, Extent2D, Layer, Paint, Recording, Rect};
use emblema_hal::{PixelFormat, TextureDescriptor};
use emblema_hal_gles::DisplayTarget;
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_vulkan::DevicePreference;
use emblema_hal_vulkan::Validated;

const SIZE: Extent2D = Extent2D::new(512, 512);

/// A pattern of single pixels, half of them lit.
#[derive(Clone, Copy, Debug)]
enum Pattern {
    /// Lines a pixel wide and a pixel apart, running down.
    Down,
    /// The same running across.
    Across,
    /// Every other pixel, the other way round on the next row.
    Checker,
}

/// A pattern inside a layer blurred by `sigma`.
///
/// The layer is unbounded, so its target is the pattern's box grown by the
/// blur's reach. The box is an odd number of pixels each way, and so the
/// target is, which is the case that went wrong; `even` makes both even,
/// where one read was already right.
fn patterned(pattern: Pattern, sigma: f32, even: bool) -> Recording {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::BLACK);
    canvas.save_layer(Layer::opacity(1.0).with_blur(sigma));
    let white = Paint::fill(Color::WHITE).with_anti_alias(false);
    let (low, high) = (96u32, if even { 418u32 } else { 417 });
    let (from, to) = (low as f32, high as f32);
    match pattern {
        Pattern::Down => {
            for x in (low..high).step_by(2) {
                let x = x as f32;
                canvas
                    .draw_rect(Rect::new(x, from, x + 1.0, to), &white)
                    .expect("a line");
            }
        }
        Pattern::Across => {
            for y in (low..high).step_by(2) {
                let y = y as f32;
                canvas
                    .draw_rect(Rect::new(from, y, to, y + 1.0), &white)
                    .expect("a line");
            }
        }
        Pattern::Checker => {
            // A checker of the middle only: a rectangle a pixel is a draw
            // each, and the tone is read from the middle.
            let end = if even { 320u32 } else { 321 };
            for y in 192..end {
                for x in (192 + y % 2..end).step_by(2) {
                    let (x, y) = (x as f32, y as f32);
                    canvas
                        .draw_rect(Rect::new(x, y, x + 1.0, y + 1.0), &white)
                        .expect("a pixel");
                }
            }
        }
    }
    canvas.restore();
    canvas.finish()
}

/// The red of a square of pixels at the middle of the field.
fn middle(pixels: &[u8]) -> Vec<i32> {
    (248..264usize)
        .flat_map(|y| (248..264usize).map(move |x| (x, y)))
        .map(|(x, y)| i32::from(pixels[(y * SIZE.width as usize + x) * 4]))
        .collect()
}

#[test]
fn fine_lines_blur_to_the_same_tone_whether_or_not_the_blur_is_reduced() {
    let mut ran = 0;

    macro_rules! check {
        ($ctx:expr, $hal:ty, $backend:literal) => {{
            let mut ctx = $ctx;
            let mut render = |recording: &Recording| {
                let mut target = ctx
                    .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
                    .expect("target");
                emblema_core::execute::<$hal>(&mut ctx, &mut target, recording, &[])
                    .expect("execute");
                let pixels = ctx.read_texture(&mut target).expect("readback");
                ctx.destroy_texture(target);
                pixels
            };
            for pattern in [Pattern::Down, Pattern::Across, Pattern::Checker] {
                // Eight is not reduced, and is wide enough to leave nothing
                // of a line: this is the tone every wider blur should match.
                let unreduced = patterned(pattern, 8.0, false);
                assert_eq!(unreduced.passes.len(), 4, "a blur of eight is not reduced");
                let plain = middle(&render(&unreduced));
                let tone = plain.iter().sum::<i32>() / plain.len() as i32;
                assert!(
                    (64..192).contains(&tone),
                    "{}: {pattern:?}, half on and half off, blurs to {tone}",
                    $backend
                );
                // Just past the threshold, one halving, two, and three. The
                // checker is a small field and a wide blur reaches its edges,
                // so it stops at sixteen.
                let widest = if matches!(pattern, Pattern::Checker) {
                    16.0
                } else {
                    40.0
                };
                for (sigma, passes) in [
                    (8.5f32, 5),
                    (10.0, 5),
                    (12.0, 5),
                    (16.0, 5),
                    (19.0, 6),
                    (30.0, 6),
                    (40.0, 7),
                ] {
                    if sigma > widest {
                        continue;
                    }
                    for even in [false, true] {
                        let recording = patterned(pattern, sigma, even);
                        assert_eq!(recording.passes.len(), passes, "a blur of {sigma}");
                        let reduced = middle(&render(&recording));
                        let (low, high) = (
                            *reduced.iter().min().expect("pixels"),
                            *reduced.iter().max().expect("pixels"),
                        );
                        assert!(
                            (low - tone).abs() <= 8 && (high - tone).abs() <= 8,
                            "{}: a blur of {sigma} leaves {pattern:?} between {low} and \
                             {high}, where one of eight leaves {tone} (even: {even})",
                            $backend
                        );
                    }
                }
            }

            // A blur along x alone, of lines running across: reduced along
            // x, and each line still one pixel deep with nothing either side
            // of it. Reads half a texel up and down would spread it to a
            // quarter, a half and a quarter.
            for sigma in [12.0f32, 40.0] {
                let mut canvas = Canvas::new(SIZE);
                canvas.clear(Color::BLACK);
                canvas.save_layer(Layer::opacity(1.0).with_blur_xy(sigma, 0.0));
                for y in [200.0f32, 256.0, 300.0] {
                    canvas
                        .draw_rect(
                            Rect::new(64.0, y, 449.0, y + 1.0),
                            &Paint::fill(Color::WHITE).with_anti_alias(false),
                        )
                        .expect("a line");
                }
                canvas.restore();
                let recording = canvas.finish();
                assert!(recording.passes.len() > 3, "a blur of {sigma} is reduced");
                let pixels = render(&recording);
                let at = |y: usize| i32::from(pixels[(y * SIZE.width as usize + 256) * 4]);
                assert!(
                    // Not zero and 255, for a device whose filter is not
                    // exact at a texel's center, pass after pass: V3D reads
                    // 254 and 5 after three halvings. Two reads read 64.
                    at(255) <= 10 && at(256) >= 245 && at(257) <= 10,
                    "{}: a blur of {sigma} along x left a line across as {}, {}, {} \
                     down its depth",
                    $backend,
                    at(255),
                    at(256),
                    at(257)
                );
            }
            ran += 1;
        }};
    }
    if let Ok(ctx) = Validated::new(DevicePreference::Auto) {
        check!(ctx, emblema_hal_vulkan::VulkanHal, "vulkan");
    }
    if let Ok(ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check!(ctx, emblema_hal_gles::GlesHal, "gles");
    }
    assert!(ran > 0, "no backend available");
}

/// The largest step from one pixel to the next along the middle row of a
/// black and white edge, seen through a backdrop blurred by `sigma`.
fn steepest(sigma: f32, bounded: bool, render: &mut dyn FnMut(&Recording) -> Vec<u8>) -> u8 {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::BLACK);
    let white = Paint::fill(Color::WHITE).with_anti_alias(false);
    canvas
        .draw_rect(Rect::new(256.0, 0.0, 512.0, 512.0), &white)
        .expect("the light half");
    let layer = Layer::opacity(1.0).with_backdrop_blur(sigma);
    if bounded {
        canvas.save_layer_bounds(layer, Rect::new(41.0, 33.0, 470.0, 480.0));
    } else {
        canvas.save_layer(layer);
    }
    canvas.restore();
    let pixels = render(&canvas.finish());
    let row = &pixels[256 * SIZE.width as usize * 4..][..SIZE.width as usize * 4];
    let level = |x: usize| row[x * 4];
    // Inside the bounds, whose own edge is a step of its own.
    let steps = 60..450;
    steps
        .map(|x| level(x).abs_diff(level(x + 1)))
        .max()
        .unwrap_or(0)
}

/// A wide blur ends on a pass smaller than its target, and a backdrop drawn
/// from one is scaled up smoothly. Read at the nearest texel it is in blocks,
/// whose steps are the slope of the blur times their size: 26 here for the
/// narrower and 14 for the wider, where they are 7 and 2.
#[test]
fn a_wide_backdrop_blur_is_not_in_blocks() {
    let mut ran = 0;
    macro_rules! check {
        ($ctx:expr, $hal:ty, $backend:literal) => {{
            let mut ctx = $ctx;
            let mut render = |recording: &Recording| {
                emblema_core::render_offscreen_into::<$hal>(
                    &mut ctx,
                    recording,
                    &[],
                    PixelFormat::Rgba8Unorm,
                )
                .expect("the recording renders")
            };
            for (sigma, most) in [(17.0, 10), (64.0, 5)] {
                for bounded in [false, true] {
                    let step = steepest(sigma, bounded, &mut render);
                    assert!(
                        (1..=most).contains(&step),
                        "{}: a backdrop blurred by {sigma} steps by {step} levels \
                         (bounded: {bounded})",
                        $backend
                    );
                }
            }
            ran += 1;
        }};
    }
    if let Ok(ctx) = Validated::new(DevicePreference::Auto) {
        check!(ctx, emblema_hal_vulkan::VulkanHal, "vulkan");
    }
    if let Ok(ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check!(ctx, emblema_hal_gles::GlesHal, "gles");
    }
    assert!(ran > 0, "no backend available");
}
