//! A pass that follows a cut and changes a small part of its target is drawn
//! as that part and copied into the rest, and the picture is the one drawing
//! the whole target gives (`Canvas::keep_passes_whole`), on both backends.

use emblema_core::{
    BlendMode, Canvas, Color, Extent2D, GradientStop, Layer, Paint, Path, PathBuilder, Recording,
    Rect, Vec2,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::{DisplayTarget, GlesHal, Validated as GlesValidated};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanHal};

const SIZE: Extent2D = Extent2D::new(1100, 900);

const MODES: [BlendMode; 6] = [
    BlendMode::Overlay,
    BlendMode::SoftLight,
    BlendMode::ColorDodge,
    BlendMode::Hue,
    BlendMode::Difference,
    BlendMode::Luminosity,
];

/// Numbers that are the same each run.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32) / (1u64 << 24) as f32
    }
    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next()
    }
    fn one_in(&mut self, n: u32) -> bool {
        self.next() * (n as f32) < 1.0
    }
}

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

fn paint(dice: &mut Dice, center: Vec2, radius: f32, smooth: bool) -> Paint {
    let color = Color::srgb(dice.next(), dice.next(), dice.next(), dice.within(0.4, 1.0));
    match dice.one_in(3) {
        true => Paint::linear_gradient(
            center - Vec2::splat(radius),
            center + Vec2::splat(radius),
            vec![
                GradientStop::new(color, 0.0),
                GradientStop::new(Color::srgb(dice.next(), 0.4, dice.next(), 1.0), 1.0),
            ],
        ),
        false => Paint::fill(color),
    }
    .with_anti_alias(smooth)
}

/// Shapes over the whole target, then several groups that each lie in a part of
/// it and begin with a blend that cuts the pass: large enough not to be served
/// by a small copy of what is under it.
fn scene(seed: u64, smooth: bool, whole: bool) -> Recording {
    let mut dice = Dice(seed);
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    if whole {
        canvas.keep_passes_whole();
    }
    canvas.clear(Color::srgb(0.2, 0.3, 0.35, 1.0));
    let (w, h) = (SIZE.width as f32, SIZE.height as f32);
    let everywhere = |canvas: &mut Canvas, dice: &mut Dice| {
        for _ in 0..12 {
            let center = Vec2::new(dice.within(0.0, w), dice.within(0.0, h));
            let radius = dice.within(30.0, 200.0);
            let paint = paint(dice, center, radius, smooth);
            canvas
                .draw_path(&blob(center, radius), &paint)
                .expect("a shape");
        }
    };
    everywhere(&mut canvas, &mut dice);
    let layered = dice.one_in(2);
    if layered {
        canvas.save_layer(Layer::opacity(0.8));
        everywhere(&mut canvas, &mut dice);
    }
    for _ in 0..4 {
        let center = Vec2::new(dice.within(0.0, w), dice.within(0.0, h));
        let radius = dice.within(75.0, 120.0);
        canvas.save();
        if dice.one_in(3) {
            canvas
                .clip_path(&blob(center, radius * dice.within(0.8, 1.2)))
                .expect("a clip");
        }
        let mode = MODES[(dice.next() * MODES.len() as f32) as usize % MODES.len()];
        let blended = paint(&mut dice, center, radius, smooth).with_blend(mode);
        canvas
            .draw_path(&blob(center, radius), &blended)
            .expect("a blend");
        for _ in 0..4 {
            let at = center + Vec2::new(dice.within(-60.0, 60.0), dice.within(-60.0, 60.0));
            let radius = dice.within(5.0, 60.0);
            let paint = paint(&mut dice, at, radius, smooth);
            if dice.one_in(4) {
                let r = radius;
                canvas.save();
                canvas
                    .clip_rect(Rect::new(at.x - r, at.y - r, at.x + 0.5 * r, at.y + r))
                    .expect("a clip");
                canvas
                    .draw_path(&blob(at, radius), &paint)
                    .expect("a shape");
                canvas.restore();
            } else {
                canvas
                    .draw_path(&blob(at, radius), &paint)
                    .expect("a shape");
            }
        }
        canvas.restore();
    }
    if layered {
        canvas.restore();
    }
    canvas.finish()
}

fn parts(recording: &Recording) -> usize {
    recording
        .passes
        .iter()
        .filter(|pass| pass.batch.lands().is_some())
        .count()
}

fn compare<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mut seen = 0;
    let mut worst = 0;
    for seed in 0..12 {
        for (smooth, format) in [
            (true, PixelFormat::Rgba8Unorm),
            (false, PixelFormat::Bgra8Unorm),
        ] {
            let pictures = [true, false].map(|whole| {
                let recording = scene(seed, smooth, whole);
                match whole {
                    true => assert_eq!(parts(&recording), 0),
                    false => seen += parts(&recording),
                }
                emblema_core::render_offscreen_into::<H>(ctx, &recording, &[], format)
                    .expect("the recording renders")
            });
            // The part's viewport starts off the target, and what is worked
            // out from it rounds apart: a level here and there, and on an
            // edge a sample that falls to the other side.
            let [whole, part] = &pictures;
            let far = whole
                .chunks_exact(4)
                .zip(part.chunks_exact(4))
                .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 2))
                .count();
            println!("{backend}: seed {seed}, smooth {smooth}: {far} pixels");
            worst = worst.max(far);
        }
    }
    println!("{backend}: {seen} passes in a part");
    assert!(seen > 20, "{backend}: {seen} passes were drawn in a part");
    assert!(worst <= 40, "{backend}: {worst} pixels apart");
}

#[test]
fn a_part_gives_the_picture_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        println!("not run: no Vulkan device");
        return;
    };
    compare::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn a_part_gives_the_picture_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        println!("not run: no GLES device");
        return;
    };
    compare::<GlesHal>(&mut ctx, "gles");
}
