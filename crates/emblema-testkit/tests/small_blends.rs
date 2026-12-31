//! A small draw in an advanced blend mode reads what is under it from a small
//! texture, and comes out as it did reading a copy of the target.
//!
//! The canvas draws again, into a texture the size of what the draw covers,
//! the draws so far that show there. Whatever that leaves out or puts in
//! another place would blend with the wrong picture, so scenes of many such
//! draws among others are compared with the same scenes drawn with a cut of
//! the pass for each (`Canvas::cut_for_every_read`), on both backends.

use emblema_core::{
    Affine2, BlendMode, Canvas, Color, Extent2D, GradientStop, Layer, Paint, Pass, Path,
    PathBuilder, Recording, Rect, TextureSource, Transform2D, Vec2,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

/// Large enough that a part of the smaller size is under a quarter of it.
const SIZE: Extent2D = Extent2D::new(420, 340);

/// And one of the larger.
const LARGE: Extent2D = Extent2D::new(1260, 1020);

const MODES: [BlendMode; 15] = [
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::HardLight,
    BlendMode::SoftLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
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

fn shapes(canvas: &mut Canvas, dice: &mut Dice, count: usize, depth: usize, smooth: bool) {
    for _ in 0..count {
        let size = canvas.extent();
        let (w, h) = (size.width as f32, size.height as f32);
        let center = Vec2::new(dice.within(-10.0, w + 10.0), dice.within(-10.0, h + 10.0));
        let small = dice.one_in(2);
        let radius = match small {
            true => dice.within(4.0, 30.0),
            false => dice.within(20.0, 90.0),
        } * (w / 420.0);
        let color = Color::srgb(dice.next(), dice.next(), dice.next(), dice.within(0.4, 1.0));
        let mut paint = match dice.one_in(4) {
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
        .with_anti_alias(smooth);
        if small {
            paint = paint.with_blend(MODES[(dice.next() * 15.0) as usize % 15]);
        }
        canvas.save();
        if dice.one_in(3) {
            let at = center + Vec2::splat(dice.within(-15.0, 15.0));
            canvas
                .clip_path(&blob(at, radius * dice.within(0.6, 1.4)))
                .expect("a clip");
        }
        if dice.one_in(5) {
            let r = radius * 0.8;
            canvas
                .clip_rect(Rect::new(
                    (center.x - r).round(),
                    (center.y - r).round(),
                    (center.x + r).round(),
                    (center.y + r).round(),
                ))
                .expect("a clip");
        }
        if dice.one_in(3) {
            canvas.concat(
                Affine2::from_translation(center)
                    * Affine2::from_angle(dice.within(0.0, 3.0))
                    * Affine2::from_translation(-center),
            );
        }
        // Not of a known box, and so taken into every part.
        if !small && dice.one_in(6) {
            #[rustfmt::skip]
            let m = [
                1.0, 0.0, 0.0, 0.0004,
                0.0, 1.0, 0.0, 0.0002,
                0.0, 0.0, 1.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ];
            canvas.concat(Transform2D::from_column_major_4x4(&m));
        }
        let r = radius * 0.7;
        let rect = Rect::new(center.x - r, center.y - r, center.x + r, center.y + r);
        match (dice.next() * 5.0) as usize {
            0 => canvas.draw_rect(rect, &paint),
            1 => canvas.draw_rrect(rect, r * 0.3, &paint),
            2 => canvas.draw_circle(center, r, &paint),
            _ => canvas.draw_path(&blob(center, r), &paint),
        }
        .expect("a shape");
        canvas.restore();
        if depth > 0 && dice.one_in(9) {
            let mode = match dice.one_in(2) {
                true => MODES[(dice.next() * 15.0) as usize % 15],
                false => BlendMode::SrcOver,
            };
            let layer = Layer::opacity(dice.within(0.5, 1.0)).with_blend(mode);
            match dice.one_in(2) {
                true => canvas.save_layer(layer),
                false => canvas.save_layer_bounds(
                    layer,
                    Rect::new(
                        center.x - 40.0,
                        center.y - 35.0,
                        center.x + 50.0,
                        center.y + 45.0,
                    ),
                ),
            };
            shapes(canvas, dice, 5, depth - 1, smooth);
            canvas.restore();
        }
    }
}

fn ground(cut: bool) -> Canvas {
    ground_of(SIZE, cut, true)
}

/// `mixed` is the device's `Capabilities::mixed_blend_factors`.
fn ground_of(size: Extent2D, cut: bool, mixed: bool) -> Canvas {
    let mut canvas = Canvas::new(size)
        .with_advanced_blends_in_shader(true)
        .with_mixed_blend_factors(mixed);
    if cut {
        canvas.cut_for_every_read().keep_passes_whole();
    }
    canvas.clear(Color::srgb(0.85, 0.8, 0.7, 1.0));
    canvas
}

fn scene(size: Extent2D, seed: u64, smooth: bool, cut: bool, mixed: bool) -> Recording {
    let mut canvas = ground_of(size, cut, mixed);
    shapes(&mut canvas, &mut Dice(seed), 40, 2, smooth);
    canvas.finish()
}

/// The passes a recording has that hold parts of a target drawn again.
fn part_passes(recording: &Recording) -> Vec<&Pass> {
    recording
        .passes
        .iter()
        .filter(|pass| {
            [128, 512]
                .map(|side| Extent2D::new(side, side))
                .contains(&pass.extent)
        })
        .collect()
}

/// The draws that read one, but for those drawn again in another.
fn parts(recording: &Recording) -> usize {
    recording
        .passes
        .iter()
        .filter(|pass| ![128, 512].contains(&pass.extent.width))
        .flat_map(|pass| pass.batch.draws())
        .filter(|draw| draw.destination.is_some() && draw.destination_region.is_some())
        .count()
}

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

/// Whether a cut, which draws the target again from a copy, puts every pixel
/// back as it was.
///
/// It does not on a Raspberry Pi 5, and a scene here makes dozens. There it
/// is the cut picture that strays: over eight scenes 92 to 631 pixels of it
/// were more than eight levels from the one RADV draws, and 11 to 89 of the
/// picture with parts. So the two are held closely to each other only where
/// this is so.
fn cuts_are_exact<H: Hal>(ctx: &mut H::Context) -> bool
where
    H::Context: HalContext<Hal = H>,
{
    let mut colors = |cuts: usize| {
        let mut canvas = ground(true);
        let mut dice = Dice(5);
        for i in 0..300 {
            let (x, y) = ((i % 20) as f32 * 21.0, (i / 20) as f32 * 22.0);
            let color = Color::srgb(dice.next(), dice.next(), dice.next(), 1.0);
            canvas
                .draw_rect(Rect::new(x, y, x + 21.0, y + 22.0), &Paint::fill(color))
                .expect("a rect");
        }
        for _ in 0..cuts {
            // Black by its lightness over black is black: the cut alone shows.
            for mode in [BlendMode::SrcOver, BlendMode::Lighten] {
                let black = Paint::fill(Color::srgb(0.0, 0.0, 0.0, 1.0)).with_blend(mode);
                canvas
                    .draw_rect(Rect::new(0.0, 332.0, 8.0, 340.0), &black)
                    .expect("a rect");
            }
        }
        render::<H>(ctx, &canvas.finish())
    };
    let (none, some) = (colors(0), colors(8));
    // All but the corner drawn in.
    none.chunks_exact(4)
        .zip(some.chunks_exact(4))
        .enumerate()
        .all(|(at, (a, b))| a == b || (at / 420 >= 332 && at % 420 < 8))
}

/// Specks in heaps of `deep`, the heaps apart, over a gradient and a clip that
/// some lie across, with a layer opened and closed halfway.
fn dust(heaps: usize, deep: usize, layer: bool, cut: bool) -> Recording {
    let mut canvas = ground(cut);
    let gradient = Paint::linear_gradient(
        Vec2::ZERO,
        Vec2::new(420.0, 340.0),
        vec![
            GradientStop::new(Color::srgb(0.9, 0.2, 0.1, 1.0), 0.0),
            GradientStop::new(Color::srgb(0.1, 0.4, 0.9, 1.0), 1.0),
        ],
    );
    canvas
        .draw_rect(Rect::new(0.0, 0.0, 420.0, 340.0), &gradient)
        .expect("a rect");
    canvas.save();
    canvas
        .clip_path(&blob(Vec2::new(210.0, 170.0), 190.0))
        .expect("a clip");
    let mut dice = Dice(9);
    for level in 0..deep {
        for heap in 0..heaps {
            let at = Vec2::new((heap % 10) as f32, (heap / 10) as f32) * 41.0;
            let at = at + Vec2::splat(8.0 + 2.5 * level as f32);
            let color = Color::srgb(dice.next(), dice.next(), dice.next(), 0.7);
            let paint = Paint::fill(color).with_blend(BlendMode::Overlay);
            canvas
                .draw_rect(Rect::new(at.x, at.y, at.x + 11.0, at.y + 9.0), &paint)
                .expect("a rect");
        }
        if layer && level == deep / 2 {
            canvas.save_layer(Layer::default());
            canvas
                .draw_rect(
                    Rect::new(30.0, 30.0, 90.0, 90.0),
                    &Paint::fill(Color::BLACK),
                )
                .expect("a rect");
            canvas.restore();
        }
    }
    canvas.restore();
    canvas.finish()
}

/// Shapes that lie apart have what is under them drawn in one pass, one lying
/// over another in a later pass, and the picture is that of a cut for each.
fn dust_shares_passes<H: Hal>(ctx: &mut H::Context, backend: &str, exact: bool)
where
    H::Context: HalContext<Hal = H>,
{
    let most = if exact { 2 } else { 24 };
    for (heaps, deep, layer, passes) in [(12, 1, false, 1), (12, 4, false, 4), (60, 3, true, 9)] {
        let recording = dust(heaps, deep, layer, false);
        assert_eq!(parts(&recording), heaps * deep, "{heaps} by {deep}");
        let shared = part_passes(&recording);
        assert!(shared.len() <= passes, "{} for {passes}", shared.len());
        for (index, pass) in recording.passes.iter().enumerate() {
            let later =
                |source: &TextureSource| matches!(source, TextureSource::Layer(i) if *i >= index);
            assert!(!pass.sources.iter().any(later), "pass {index} reads ahead");
        }
        let one = render::<H>(ctx, &recording);
        let other = render::<H>(ctx, &dust(heaps, deep, layer, true));
        let apart = one
            .iter()
            .zip(&other)
            .filter(|(a, b)| a.abs_diff(**b) > most)
            .count();
        // A few on the clip's edge, which is smoothed: see `cases`.
        assert!(apart <= 80, "{backend}: {apart} for {heaps} by {deep}");
    }
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let exact = cuts_are_exact::<H>(ctx);
    let mixed = ctx.capabilities().mixed_blend_factors;
    let mut read = 0;
    for smooth in [false, true] {
        for seed in 1..=28 {
            let size = if seed > 24 { LARGE } else { SIZE };
            let scene = |cut| scene(size, seed, smooth, cut, mixed);
            let (part, cut) = (scene(false), scene(true));
            read += parts(&part);
            let (a, b) = (render::<H>(ctx, &part), render::<H>(ctx, &cut));
            // With hard edges the two are one picture, but for a gradient
            // drawn again, which rounds a level or two apart, and a mode
            // like the color dodge makes more of that. An edge pixel can
            // be drawn in one and not in the other. A smoothed edge is
            // blended sample by sample where the pass was not cut, and from
            // its resolved pixel where it was, and differs there.
            let far = a
                .chunks_exact(4)
                .zip(b.chunks_exact(4))
                .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 8))
                .count();
            let many = 900 * (size.area() / SIZE.area()) as usize;
            let allowed = if smooth || !exact { many } else { 3 };
            eprintln!("{backend}: seed {seed}, smooth {smooth}: {far} pixels, exact {exact}");
            assert!(
                far <= allowed,
                "{backend}: seed {seed}, smooth {smooth}: {far} pixels apart"
            );
        }
    }
    assert!(read > 300, "{backend}: only {read} parts were drawn");

    dust_shares_passes::<H>(ctx, backend, exact);

    // One straight after another over the same place, with nothing else
    // between: each blends with what the one before it left.
    let stacked = |cut: bool| {
        let mut canvas = ground_of(SIZE, cut, mixed);
        for mode in MODES {
            let paint = Paint::fill(Color::srgb(0.7, 0.4, 0.2, 0.6)).with_blend(mode);
            let rect = Rect::new(100.0, 90.0, 160.0, 150.0);
            canvas.draw_rect(rect, &paint).expect("a rect");
        }
        canvas.finish()
    };
    // One for each but `Screen`, and `Multiply` over this opaque ground.
    let reading = MODES.iter().filter(|mode| match mode.factors_on_opaque() {
        Some(factors) => factors.mixed() && !mixed,
        None => true,
    });
    assert_eq!(parts(&stacked(false)), reading.count());
    let (part, cut) = (
        render::<H>(ctx, &stacked(false)),
        render::<H>(ctx, &stacked(true)),
    );
    let most = if exact { 2 } else { 24 };
    let apart = part.iter().zip(&cut).any(|(a, b)| a.abs_diff(*b) > most);
    assert!(!apart, "{backend}: blends one over another");
}

#[test]
fn small_blends_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn small_blends_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}

/// What is drawn again is bounded: after so many parts the pass is cut, a
/// wide read cuts it, and a frame that starts from what its target held,
/// which is not there to be drawn again, has no parts.
#[test]
fn many_blends_come_to_a_cut() {
    let paint = Paint::fill(Color::srgb(0.7, 0.4, 0.2, 0.6)).with_blend(BlendMode::Darken);
    let blends = |mut canvas: Canvas, count: usize, side: f32| {
        for _ in 0..count {
            canvas
                .draw_rect(Rect::new(40.0, 40.0, 40.0 + side, 40.0 + side), &paint)
                .expect("a rect");
        }
        let recording = canvas.finish();
        let parts = parts(&recording);
        (parts, recording.passes.len() - 1 - parts)
    };
    assert_eq!(blends(ground(false), 12, 50.0), (12, 0));
    // Each part draws all before it again, until that is more than a cut.
    let (parts_of_many, cuts) = blends(ground(false), 100, 50.0);
    assert_eq!(parts_of_many + cuts, 100);
    assert!((2..=20).contains(&cuts), "{cuts} cuts among 100");
    assert_eq!(blends(ground(false), 3, 200.0), (0, 3));
    let kept = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    assert_eq!(blends(kept, 2, 50.0).0, 1, "after the cut it may have one");

    // A background given after one has been blended with is not taken.
    let cleared = |again: bool| {
        let mut canvas = ground(false);
        canvas
            .draw_rect(Rect::new(40.0, 40.0, 90.0, 90.0), &paint)
            .expect("a rect");
        if again {
            canvas.clear(Color::srgb(1.0, 0.0, 0.0, 1.0));
        }
        canvas.finish().root().descriptor.clear
    };
    assert_eq!(cleared(true), cleared(false));
}

/// A speck in an advanced mode, which reads what is under it.
fn speck(canvas: &mut Canvas, x: f32, y: f32, smooth: bool) {
    let paint = Paint::fill(Color::srgb(0.7, 0.4, 0.2, 0.6))
        .with_blend(BlendMode::Overlay)
        .with_anti_alias(smooth);
    canvas
        .draw_path(&blob(Vec2::new(x, y), 5.0), &paint)
        .expect("a speck");
}

/// A pass has one sample count, so what was drawn before anything asked for
/// smooth edges does not share one with what comes after.
#[test]
fn parts_share_a_pass_of_their_own_sample_count() {
    let mut canvas = ground(false);
    for (at, smooth) in [(20.0, false), (60.0, false), (100.0, true), (140.0, true)] {
        // Under the speck, so that a part has something of its kind to draw.
        let plain = Paint::fill(Color::BLACK).with_anti_alias(smooth);
        canvas
            .draw_path(&blob(Vec2::new(at, 20.0), 9.0), &plain)
            .expect("a shape");
        speck(&mut canvas, at, 20.0, smooth);
    }
    let recording = canvas.finish();
    let samples: Vec<_> = part_passes(&recording)
        .iter()
        .map(|pass| pass.descriptor.samples)
        .collect();
    assert_eq!(samples, [1, 4]);
}

/// Parts of one layer do not go in a pass of another's, whose slots are its
/// own, though both clear to nothing.
#[test]
fn parts_of_a_layer_keep_to_it() {
    let ramp = |colors: usize| {
        let stop = |i: usize| {
            let at = i as f32 / (colors - 1) as f32;
            GradientStop::new(Color::srgb(at, 1.0 - at, 1.0 / colors as f32, 1.0), at)
        };
        Paint::linear_gradient(Vec2::ZERO, Vec2::X * 400.0, (0..colors).map(stop).collect())
    };
    let mut canvas = ground(false);
    canvas.save_layer(Layer::default());
    let whole = Rect::new(0.0, 0.0, 420.0, 340.0);
    canvas.draw_rect(whole, &ramp(9)).expect("a rect");
    speck(&mut canvas, 20.0, 20.0, true);
    canvas.save_layer(Layer::default());
    canvas.draw_rect(whole, &ramp(12)).expect("a rect");
    speck(&mut canvas, 60.0, 20.0, true);
    canvas.restore();
    speck(&mut canvas, 100.0, 20.0, true);
    canvas.restore();
    let recording = canvas.finish();
    let passes = part_passes(&recording);
    assert_eq!(passes.len(), 3);
    let ramps = passes.iter().map(|pass| pass.sources[0]);
    let own = [0, 1, 0].map(TextureSource::Ramp);
    assert_eq!(ramps.collect::<Vec<_>>(), own);
}

/// A pass with room is given a part that reads a slot past one since taken by
/// a later pass. It lists neither that pass nor itself.
#[test]
fn a_shared_pass_lists_no_later_one() {
    let mut canvas = ground(false);
    // Smooth from here, so that all the parts have one sample count.
    let smooth = Paint::fill(Color::BLACK).with_anti_alias(true);
    canvas
        .draw_path(&blob(Vec2::new(300.0, 300.0), 9.0), &smooth)
        .expect("a shape");
    speck(&mut canvas, 20.0, 20.0, true);
    // Over the first, so in a later pass.
    speck(&mut canvas, 22.0, 20.0, true);
    let stop =
        |i: usize| GradientStop::new(Color::srgb(0.1 * i as f32, 0.5, 0.5, 1.0), 0.1 * i as f32);
    let ramp = Paint::linear_gradient(Vec2::ZERO, Vec2::X * 400.0, (0..=10).map(stop).collect());
    canvas
        .draw_rect(Rect::new(80.0, 10.0, 120.0, 40.0), &ramp)
        .expect("a rect");
    speck(&mut canvas, 100.0, 20.0, true);
    let recording = canvas.finish();
    assert_eq!(part_passes(&recording).len(), 2);
    for (index, pass) in recording.passes.iter().enumerate() {
        for source in &pass.sources {
            assert!(
                !matches!(source, TextureSource::Layer(of) if *of >= index),
                "{index}"
            );
        }
        for slot in pass.batch.texture_slots() {
            assert!((slot as usize) < pass.sources.len(), "{index}: {slot}");
        }
    }
    assert_eq!(
        recording.passes[0].sources.last(),
        Some(&TextureSource::Ramp(0))
    );
}

/// Not a whole number of the dither's tiles either way.
const UNEVEN: Extent2D = Extent2D::new(1021, 1035);

/// Strips across the target and down it, some two together and some running
/// off it, each over others and over the rest of a scene.
fn strips(cut: bool, mixed: bool, smooth: bool) -> Recording {
    let mut canvas = ground_of(UNEVEN, cut, mixed);
    let (w, h) = (UNEVEN.width as f32, UNEVEN.height as f32);
    let mut dice = Dice(11);
    for _ in 0..30 {
        let center = Vec2::new(dice.within(0.0, w), dice.within(0.0, h));
        let color = Color::srgb(dice.next(), dice.next(), dice.next(), 1.0);
        let paint = Paint::linear_gradient(
            center,
            center + Vec2::splat(120.0),
            vec![
                GradientStop::new(color, 0.0),
                GradientStop::new(Color::srgb(dice.next(), 0.4, 0.6, 1.0), 1.0),
            ],
        )
        .with_anti_alias(smooth);
        canvas
            .draw_path(&blob(center, dice.within(30.0, 150.0)), &paint)
            .expect("a shape");
    }
    let modes = [
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::Difference,
    ];
    let along = [
        // From edge to edge, past both, and to the last odd pixels.
        Rect::new(0.0, 300.0, w, 380.0),
        Rect::new(-50.0, 330.0, w + 50.0, 390.0),
        Rect::new(9.0, h - 61.0, w, h),
        Rect::new(200.0, -30.0, 1000.0, 40.0),
        // And down.
        Rect::new(500.0, 0.0, 570.0, h),
        Rect::new(530.0, -20.0, 600.0, h + 20.0),
        Rect::new(w - 53.0, 3.0, w, h),
    ];
    // A pass of small parts first, with room that a strip does not fit in.
    speck(&mut canvas, 20.0, 20.0, smooth);
    for (i, strip) in along.into_iter().enumerate() {
        let paint = Paint::fill(Color::srgb(0.8, 0.3 + 0.1 * i as f32, 0.2, 0.7))
            .with_blend(modes[i % 3])
            .with_anti_alias(smooth);
        canvas.draw_rect(strip, &paint).expect("a strip");
    }
    canvas.finish()
}

fn strips_are_as_cut<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let exact = cuts_are_exact::<H>(ctx);
    let mixed = ctx.capabilities().mixed_blend_factors;
    let (part, cut) = (strips(false, mixed, false), strips(true, mixed, false));
    let (a, b) = (render::<H>(ctx, &part), render::<H>(ctx, &cut));
    // A gradient drawn again comes out a level or two apart on some drivers,
    // which one blend over another makes more of, as in `cases`.
    let most = if exact { 8 } else { 24 };
    let apart = a.iter().zip(&b).filter(|(a, b)| a.abs_diff(**b) > most);
    assert_eq!(apart.count(), 0, "{backend}: strips against cuts");
}

#[test]
fn strips_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    strips_are_as_cut::<VulkanHal>(&mut ctx, "vulkan");
    a_strip_after_a_speck::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn strips_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    strips_are_as_cut::<GlesHal>(&mut ctx, "gles");
    a_strip_after_a_speck::<GlesHal>(&mut ctx, "gles");
}

/// The passes of a frame of `size` after `draw`, by their extents.
fn extents(size: Extent2D, draw: impl Fn(&mut Canvas)) -> Vec<Extent2D> {
    let mut canvas = ground_of(size, false, true);
    // A pass kept to what it changes can be of a strip's size as well.
    canvas.keep_passes_whole();
    let black = Paint::fill(Color::BLACK);
    canvas
        .draw_rect(Rect::new(0.0, 0.0, 20.0, 20.0), &black)
        .expect("a rect");
    draw(&mut canvas);
    canvas.finish().passes.iter().map(|p| p.extent).collect()
}

fn read(canvas: &mut Canvas, rect: Rect) {
    let paint = Paint::fill(Color::srgb(0.7, 0.4, 0.2, 0.6)).with_blend(BlendMode::Overlay);
    canvas.draw_rect(rect, &paint).expect("a blend");
}

/// A strip across the target or down it costs a part and no cut. One too
/// deep, on a target it is much of, or longer than a part can be, still cuts.
#[test]
fn a_strip_cuts_no_pass() {
    let one = |size: Extent2D, rect: Rect| extents(size, |canvas| read(canvas, rect));
    let across = Rect::new(0.0, 100.0, 1021.0, 200.0);
    let down = Rect::new(100.0, 0.0, 200.0, 1035.0);
    assert_eq!(one(UNEVEN, across), [Extent2D::new(1021, 128), UNEVEN]);
    assert_eq!(one(UNEVEN, down), [Extent2D::new(128, 1035), UNEVEN]);

    let deep = Rect::new(0.0, 100.0, 1021.0, 300.0);
    assert_eq!(one(UNEVEN, deep), [UNEVEN, UNEVEN]);
    let low = Extent2D::new(1021, 400);
    assert_eq!(one(low, across), [low, low]);
    let long = Extent2D::new(4096, 1200);
    assert_eq!(
        one(long, Rect::new(0.0, 100.0, 4096.0, 150.0)),
        [long, long]
    );

    // One a larger square would hold, on a target too small for the square.
    let screen = Extent2D::new(1280, 720);
    let short = Rect::new(100.0, 100.0, 400.0, 160.0);
    assert_eq!(one(screen, short), [Extent2D::new(1280, 128), screen]);
}

/// Strips apart come to a cut, which serves the rest of them, and those in a
/// layer go straight to one.
#[test]
fn many_strips_come_to_a_cut() {
    let strip = |i: usize| Rect::new(0.0, 140.0 * i as f32, 1021.0, 140.0 * i as f32 + 70.0);
    let part = Extent2D::new(1021, 128);
    let six = extents(UNEVEN, |canvas| {
        for i in 1..=6 {
            read(canvas, strip(i));
        }
    });
    assert_eq!(six, [part, part, UNEVEN, UNEVEN]);
    // Thin ones go eight to a texture, the second filled as the first is.
    let thin = extents(UNEVEN, |canvas| {
        for i in 1..=16 {
            let y = 60.0 * i as f32 + 4.0;
            read(canvas, Rect::new(0.0, y, 1021.0, y + 2.0));
        }
    });
    assert_eq!(thin, [part, part, UNEVEN]);
    // And a cut in a layer between them does not start the count again.
    let layers = extents(UNEVEN, |canvas| {
        for i in 1..=3 {
            read(canvas, strip(i));
            canvas.save_layer(Layer::opacity(0.5));
            let all = Rect::new(0.0, 0.0, 1021.0, 1035.0);
            canvas
                .draw_rect(all, &Paint::fill(Color::BLACK))
                .expect("a rect");
            read(canvas, all);
            canvas.restore();
        }
    });
    let parts = layers.iter().filter(|extent| **extent == part);
    assert_eq!(parts.count(), 2, "{layers:?}");
    let in_a_layer = extents(UNEVEN, |canvas| {
        canvas.save_layer(Layer::opacity(0.5));
        canvas
            .draw_rect(
                Rect::new(0.0, 0.0, 1021.0, 1035.0),
                &Paint::fill(Color::BLACK),
            )
            .expect("a rect");
        read(canvas, strip(1));
        canvas.restore();
    });
    assert!(!in_a_layer.contains(&part), "{in_a_layer:?}");
}

/// A box larger than the room in a pass of small parts is not put there.
fn a_strip_after_a_speck<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let size = Extent2D::new(1920, 1080);
    for rect in [
        Rect::new(10.0, 200.0, 310.0, 240.0),
        Rect::new(10.0, 200.0, 1910.0, 240.0),
        Rect::new(10.0, 200.0, 50.0, 500.0),
    ] {
        let mut render = |cut: bool| {
            let mut canvas = ground_of(size, cut, true);
            for i in 0..24 {
                let x = 80.0 * i as f32;
                let paint =
                    Paint::fill(Color::srgb(0.04 * i as f32, 0.7, 0.3, 1.0)).with_anti_alias(false);
                canvas
                    .draw_rect(Rect::new(x, 0.0, x + 80.0, 1080.0), &paint)
                    .expect("a band");
            }
            speck(&mut canvas, 20.0, 20.0, false);
            let paint = Paint::fill(Color::srgb(0.7, 0.4, 0.2, 0.6))
                .with_blend(BlendMode::Overlay)
                .with_anti_alias(false);
            canvas.draw_rect(rect, &paint).expect("a blend");
            render::<H>(ctx, &canvas.finish())
        };
        let (part, cut) = (render(false), render(true));
        let apart = part.iter().zip(&cut).filter(|(a, b)| a.abs_diff(**b) > 24);
        assert_eq!(apart.count(), 0, "{backend}: {rect:?} after a speck");
    }
}
