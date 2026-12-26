//! A blur is the weighted sum it is stated as, however few reads it takes.
//!
//! Two taps along an axis are one read, placed between two texels so that the
//! sampler returns both in the proportion of their weights (#515). A read out
//! of its place still gives a blur, and one that looks right, so this works
//! the sum out here, tap by tap, and compares every pixel across a line, an
//! edge and the two ends of the target, where the taps go on reading the last
//! texel. The deviations give an odd and an even count of taps, and none.
//!
//! Turned a quarter as well, which takes the taps along the other axis; and
//! into a 32-bit float target on a device that cannot filter one, where a read
//! between two texels gives the nearer alone.

use emblema_core::{
    Affine2, Canvas, Color, Extent2D, Layer, Paint, Recording, Rect, Transform2D, Vec2,
};
use emblema_hal::{Capability, Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIDE: usize = 96;

/// Where white is, as spans along the blurred axis: against the first end,
/// a line, a block with two edges, and against the last end.
const SPANS: [(usize, usize); 4] = [(0, 2), (30, 31), (52, 66), (95, 96)];

fn bars(sigma: f32, across: bool, turned: bool) -> Recording {
    let side = SIDE as f32;
    let mut canvas = Canvas::new(Extent2D::new(SIDE as u32, SIDE as u32));
    canvas.clear(Color::BLACK);
    // About the middle, so that the target is covered as it was.
    if turned {
        let middle = Vec2::splat(side / 2.0);
        canvas.concat(Transform2D::from(
            Affine2::from_translation(middle)
                * Affine2::from_angle(std::f32::consts::FRAC_PI_2)
                * Affine2::from_translation(-middle),
        ));
    }
    canvas.save_layer_bounds(
        Layer::opacity(1.0).with_blur(sigma),
        Rect::new(0.0, 0.0, side, side),
    );
    let white = Paint::fill(Color::WHITE).with_anti_alias(false);
    for (from, to) in SPANS {
        let (from, to) = (from as f32, to as f32);
        let bar = match across {
            true => Rect::new(from, 0.0, to, side),
            false => Rect::new(0.0, from, side, to),
        };
        canvas.draw_rect(bar, &white).expect("a bar");
    }
    canvas.restore();
    canvas.finish()
}

/// The blur a tap at a time.
fn expected(sigma: f64) -> Vec<f64> {
    let lit = |at: i64| {
        let at = at.clamp(0, SIDE as i64 - 1) as usize;
        f64::from(u8::from(SPANS.iter().any(|(a, b)| (*a..*b).contains(&at))))
    };
    let taps = ((sigma - 0.5) * 3f64.sqrt()).max(0.0).ceil() as i64;
    let weight = |tap: i64| (-0.5 * (tap * tap) as f64 / (sigma * sigma)).exp();
    let sum: f64 = (-taps..=taps).map(weight).sum();
    (0..SIDE as i64)
        .map(|at| {
            let total: f64 = (-taps..=taps).map(|tap| lit(at + tap) * weight(tap)).sum();
            255.0 * total / sum
        })
        .collect()
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str, format: PixelFormat)
where
    H::Context: HalContext<Hal = H>,
{
    // One, two, three, seven, ten and thirteen taps each way, and none.
    for sigma in [0.4f32, 1.0, 1.5, 2.0, 4.2, 6.0, 8.0] {
        let want = expected(f64::from(sigma));
        // A Raspberry Pi 5 reads a texel a hundredth off its center, which
        // with no taps to spread it is three levels beside a white line.
        let near = if sigma < 0.5 { 3.0 } else { 2.0 };
        for (across, turned) in [(true, false), (false, false), (true, true), (false, true)] {
            let bytes = emblema_core::render_offscreen_into::<H>(
                ctx,
                &bars(sigma, across, turned),
                &[],
                format,
            )
            .expect("the recording renders");
            // Red, in levels of 255.
            let level = |x: usize, y: usize| match format {
                PixelFormat::Rgba32Float => {
                    let at = (y * SIDE + x) * 16;
                    let red: [u8; 4] = bytes[at..at + 4].try_into().expect("four bytes");
                    f64::from(f32::from_ne_bytes(red)) * 255.0
                }
                _ => f64::from(bytes[(y * SIDE + x) * 4]),
            };
            for (at, want) in want.iter().enumerate() {
                // A quarter turn takes x to y, and y to the far end less x.
                let (x, y) = match (across, turned) {
                    (true, false) => (at, SIDE / 2),
                    (false, false) => (SIDE / 2, at),
                    (true, true) => (SIDE / 2, at),
                    (false, true) => (SIDE - 1 - at, SIDE / 2),
                };
                let got = level(x, y);
                assert!(
                    (got - want).abs() <= near,
                    "{backend}: a deviation of {sigma}, {}{}, pixel {at}: {got}, not {want:.1}",
                    if across { "across" } else { "down" },
                    if turned { " and turned" } else { "" },
                );
            }
        }
    }
}

#[test]
fn a_blur_is_the_sum_of_its_taps_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan", PixelFormat::Rgba8Unorm);
}

#[test]
fn a_blur_is_the_sum_of_its_taps_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles", PixelFormat::Rgba8Unorm);
}

#[test]
fn a_blur_is_the_sum_of_its_taps_where_float32_is_not_filtered() {
    match Validated::without(DevicePreference::Auto, Capability::Float32Filter) {
        Ok(mut ctx) if ctx.capabilities().rgba32_float.render => {
            cases::<VulkanHal>(&mut ctx, "vulkan", PixelFormat::Rgba32Float);
        }
        _ => eprintln!("no Vulkan device with a float32 target; not run"),
    }
    match GlesValidated::without(DisplayTarget::Surfaceless, Capability::Float32Filter) {
        Ok(mut ctx) if ctx.capabilities().rgba32_float.render => {
            cases::<GlesHal>(&mut ctx, "gles", PixelFormat::Rgba32Float);
        }
        _ => eprintln!("no GLES device with a float32 target; not run"),
    }
}
