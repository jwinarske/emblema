//! A clip that changes nothing is not drawn: a rectangle around everything
//! there is to draw on, and a clip that was just left and is made again.
//!
//! Both are what an animation records, which clips to its artboard, and to
//! one mask for each of the shapes behind it. A clip left out wrongly shows
//! as something drawn outside it, or as nothing drawn at all, so each case is
//! rendered beside the same scene with its clips stated in a way that is not
//! recognized: a rectangle with a point more on one side, and a shape whose
//! fill rule changes from one clip to the next, which on an outline that does
//! not cross itself is the same shape.

use emblema_core::{
    BlendMode, Canvas, Color, Extent2D, FillRule, Layer, Paint, Path, PathBuilder, Recording, Rect,
    Transform2D, Vec2,
};
use emblema_hal::{ClipRole, ColorFilter, Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D::new(120, 90);

fn outline(points: &[(f32, f32)], rule: FillRule) -> Path {
    let mut path = PathBuilder::new().with_fill_rule(rule);
    for (i, &(x, y)) in points.iter().enumerate() {
        if i == 0 {
            path.move_to(Vec2::new(x, y));
        } else {
            path.line_to(Vec2::new(x, y));
        }
    }
    path.close();
    path.build()
}

fn polygon(points: &[(f32, f32)]) -> Path {
    outline(points, FillRule::NonZero)
}

fn around(low: f32, right: f32, bottom: f32) -> Path {
    polygon(&[(low, low), (right, low), (right, bottom), (low, bottom)])
}

fn clip_draws(recording: &Recording) -> (usize, usize) {
    let of = |role| {
        recording
            .passes
            .iter()
            .flat_map(|pass| pass.batch.draws())
            .filter(|draw| draw.stencil.role == role)
            .count()
    };
    (of(ClipRole::Narrow), of(ClipRole::Widen))
}

fn paint(r: f32, g: f32, b: f32, a: f32) -> Paint {
    Paint::fill(Color::srgb(r, g, b, a)).with_anti_alias(true)
}

/// A color filter that adds to what nothing was drawn on.
fn lift() -> ColorFilter {
    ColorFilter::Matrix {
        columns: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
        offset: [0.3, 0.0, 0.0, 0.3],
        form: Default::default(),
    }
}

/// One clip of `state`'s making, a draw over everything, and the clip left.
fn one_clip(state: impl Fn(&mut Canvas)) -> Recording {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::srgb(0.1, 0.1, 0.12, 1.0));
    canvas.save();
    state(&mut canvas);
    canvas
        .draw_rect(
            Rect::new(-900.0, -900.0, 900.0, 900.0),
            &paint(0.9, 0.3, 0.2, 0.8),
        )
        .expect("a rect");
    while canvas.save_depth() > 0 {
        canvas.restore();
    }
    canvas.finish()
}

fn clip(canvas: &mut Canvas, path: &Path) {
    canvas.clip_path(path).expect("a clip");
}

#[test]
fn a_rectangle_around_the_target_is_not_drawn() {
    type Case = (&'static str, fn(&mut Canvas));
    let left_out: &[Case] = &[
        ("the target", |c| clip(c, &around(0.0, 120.0, 90.0))),
        ("larger", |c| clip(c, &around(-7.0, 300.0, 91.5))),
        ("a hair short", |c| clip(c, &around(0.0, 119.999, 89.999))),
        ("the other way around", |c| {
            clip(
                c,
                &polygon(&[(0.0, 0.0), (0.0, 90.0), (120.0, 90.0), (120.0, 0.0)]),
            );
        }),
        ("closed by a line", |c| {
            clip(
                c,
                &polygon(&[
                    (0.0, 0.0),
                    (120.0, 0.0),
                    (120.0, 90.0),
                    (0.0, 90.0),
                    (0.0, 0.0),
                ]),
            );
        }),
        ("scaled up to it", |c| {
            c.scale(1.5, 1.25);
            clip(c, &around(0.0, 80.0, 72.0));
        }),
        ("a quarter turn", |c| {
            c.translate(120.0, 0.0);
            c.rotate(std::f32::consts::FRAC_PI_2);
            clip(c, &around(-1.0, 91.0, 121.0));
        }),
        ("turned, and around it all the same", |c| {
            c.rotate(0.1);
            clip(c, &around(-100.0, 300.0, 300.0));
        }),
        ("around the scissor", |c| {
            c.clip_rect(Rect::new(10.0, 20.0, 50.0, 60.0))
                .expect("a clip");
            clip(c, &around(9.0, 51.0, 61.0));
        }),
    ];
    for (name, state) in left_out {
        assert_eq!(clip_draws(&one_clip(state)), (0, 0), "{name}");
    }
    let drawn: &[Case] = &[
        ("a tenth short", |c| clip(c, &around(0.0, 119.9, 90.0))),
        ("short at the bottom", |c| {
            clip(c, &around(0.0, 120.0, 89.94))
        }),
        ("a sixteenth in", |c| clip(c, &around(0.0625, 120.0, 90.0))),
        // Turned by next to nothing, and long enough for it to matter: a
        // stripe some twenty pixels wide.
        ("a stripe", |c| {
            c.translate(60.0, 45.0);
            c.rotate(9e-7);
            c.scale(20.0, 20.0);
            clip(
                c,
                &polygon(&[(-0.5, -1.6e7), (0.5, -1.6e7), (0.5, 1.6e7), (-0.5, 1.6e7)]),
            );
        }),
        // Where a layer ends shows in what its filter makes of it, and it
        // ends where the last thing recorded in it does.
        ("in a layer", |c| {
            c.save_layer(Layer::opacity(1.0).with_color_filter(lift()));
            clip(c, &around(0.0, 120.0, 90.0));
        }),
        ("a tenth in", |c| clip(c, &around(0.1, 120.0, 90.0))),
        ("crossing itself", |c| {
            clip(
                c,
                &polygon(&[(0.0, 0.0), (120.0, 90.0), (120.0, 0.0), (0.0, 90.0)]),
            );
        }),
        ("three corners", |c| {
            clip(c, &polygon(&[(0.0, 0.0), (240.0, 0.0), (0.0, 180.0)]));
        }),
        ("turned", |c| {
            c.rotate(0.01);
            clip(c, &around(0.0, 120.0, 90.0));
        }),
        ("turned far, and long", |c| {
            c.translate(-5.0, -40.0);
            c.rotate(0.6);
            clip(
                c,
                &polygon(&[(0.0, 0.0), (400.0, 0.0), (400.0, 40.0), (0.0, 40.0)]),
            );
        }),
        ("around less than the scissor", |c| {
            c.clip_rect(Rect::new(10.0, 20.0, 50.0, 60.0))
                .expect("a clip");
            clip(c, &around(9.0, 49.0, 61.0));
        }),
        ("in perspective", |c| {
            #[rustfmt::skip]
            let m = [
                1.0, 0.0, 0.0, 0.01,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ];
            c.concat(Transform2D::from_column_major_4x4(&m));
            clip(c, &around(0.0, 120.0, 90.0));
        }),
        ("with a hole", |c| {
            let mut path = PathBuilder::new().with_fill_rule(FillRule::EvenOdd);
            for (low, right, bottom) in [(0.0, 120.0, 90.0), (30.0, 60.0, 60.0)] {
                path.move_to(Vec2::new(low, low))
                    .line_to(Vec2::new(right, low))
                    .line_to(Vec2::new(right, bottom))
                    .line_to(Vec2::new(low, bottom))
                    .close();
            }
            clip(c, &path.build());
        }),
    ];
    for (name, state) in drawn {
        assert_eq!(clip_draws(&one_clip(state)).0, 1, "{name}");
    }
}

/// A turned rectangle can be past three corners of the target and short of
/// the fourth, whichever that is.
#[test]
fn a_rectangle_short_of_one_corner_is_drawn() {
    for (across, down) in [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
        let recording = one_clip(|c| {
            c.translate(60.0, 45.0);
            c.scale(across, down);
            c.translate(-61.0, -46.0);
            c.rotate(-0.1);
            clip(c, &around(0.0, 200.0, 150.0));
        });
        assert_eq!(clip_draws(&recording).0, 1, "flipped by {across}, {down}");
    }
}

/// A path with a point too large to tessellate admits nothing, and one that
/// is a rectangle around the target is no exception.
#[test]
fn a_rectangle_too_large_to_draw_still_admits_nothing() {
    for far in [f32::NAN, f32::INFINITY, 1e9] {
        let recording = one_clip(|c| clip(c, &around(-1.0, far, 100.0)));
        let content = recording.passes[0]
            .batch
            .draws()
            .iter()
            .filter(|draw| draw.stencil.role.writes_color())
            .all(|draw| draw.stencil.reference == 1);
        assert!(content, "{far}: the clip was left out");
    }
}

/// `count` shapes, each behind `state`'s clip, with `between` after each.
fn masked(count: usize, state: fn(&mut Canvas), between: fn(&mut Canvas)) -> (usize, usize) {
    let mut canvas = Canvas::new(SIZE);
    for i in 0..count {
        canvas.save();
        state(&mut canvas);
        canvas
            .draw_rect(
                Rect::new(10.0 * i as f32, 0.0, 90.0, 90.0),
                &paint(0.1 * i as f32, 0.5, 0.5, 0.5),
            )
            .expect("a rect");
        canvas.restore();
        between(&mut canvas);
    }
    clip_draws(&canvas.finish())
}

fn mask(canvas: &mut Canvas) {
    clip(
        canvas,
        &polygon(&[(20.0, 5.0), (100.0, 40.0), (30.0, 80.0)]),
    );
}

#[test]
fn a_clip_made_again_at_once_is_drawn_once() {
    fn nothing(_: &mut Canvas) {}
    assert_eq!(masked(5, mask, nothing), (1, 1));
    // As deep as they go, taken back from the outermost in.
    let two = |c: &mut Canvas| {
        mask(c);
        clip(c, &polygon(&[(10.0, 10.0), (90.0, 20.0), (60.0, 85.0)]));
    };
    assert_eq!(masked(5, two, nothing), (2, 2));
    // Left out as a rectangle is, the same.
    let out = |c: &mut Canvas| {
        c.clip_out_rect(Rect::new(30.0, 30.0, 60.0, 60.0))
            .expect("a clip");
    };
    assert_eq!(masked(5, out, nothing), (1, 1));
    // Inside a layer it is left as it was: what undoes a clip reaches past
    // it, and can be what the layer ends at.
    let mut canvas = Canvas::new(SIZE);
    canvas.save_layer(Layer::opacity(1.0).with_color_filter(lift()));
    for _ in 0..3 {
        canvas.save();
        mask(&mut canvas);
        canvas.restore();
    }
    canvas.restore();
    assert_eq!(clip_draws(&canvas.finish()), (3, 3));
    // Something drawn between them needs the clip gone.
    let draws = |c: &mut Canvas| {
        c.draw_rect(Rect::new(0.0, 0.0, 9.0, 9.0), &paint(1.0, 1.0, 1.0, 1.0))
            .expect("a rect");
    };
    assert_eq!(masked(5, mask, draws), (5, 5));
    // And one that moves is another each time.
    let moves = |c: &mut Canvas| {
        c.translate(1.0, 0.0);
    };
    assert_eq!(masked(5, mask, moves), (5, 5));
}

/// One of the ways a scene is stated: as anyone would, or so that no clip is
/// recognized as changing nothing.
struct Stated {
    plainly: bool,
    /// The rule the last clip had at each depth.
    rules: [bool; 32],
}

impl Stated {
    fn new(plainly: bool) -> Self {
        Self {
            plainly,
            rules: [false; 32],
        }
    }

    fn clip(&mut self, canvas: &mut Canvas, second: usize, points: &[(f32, f32)]) {
        let rule = &mut self.rules[canvas.save_depth() * 2 + second];
        *rule = !*rule;
        let rule = if self.plainly || *rule {
            FillRule::NonZero
        } else {
            FillRule::EvenOdd
        };
        let mut points = points.to_vec();
        if !self.plainly && points.len() == 4 {
            let (a, b) = (points[0], points[1]);
            points.insert(1, ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0));
        }
        clip(canvas, &outline(&points, rule));
    }
}

/// A run of numbers from a seed.
struct Numbers(u32);

impl Numbers {
    fn below(&mut self, limit: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) % limit
    }
}

const SHAPES: &[&[(f32, f32)]] = &[
    &[(0.0, 0.0), (120.0, 0.0), (120.0, 90.0), (0.0, 90.0)],
    &[(-5.0, -5.0), (125.0, -5.0), (125.0, 95.0), (-5.0, 95.0)],
    &[(20.0, 5.0), (100.0, 40.0), (30.0, 80.0)],
    &[(10.0, 10.0), (110.0, 30.0), (70.0, 85.0)],
    &[(25.3, 20.6), (90.2, 20.6), (90.2, 70.1), (25.3, 70.1)],
    // Off the target, and with no inside: neither admits anything.
    &[(300.0, 0.0), (340.0, 0.0), (320.0, 50.0)],
    &[(40.0, 40.0), (40.0, 40.0), (40.0, 40.0)],
];

fn scene(seed: u32, plainly: bool) -> Recording {
    let mut n = Numbers(seed);
    let mut stated = Stated::new(plainly);
    // Advanced modes in the shader, so one of the draws cuts its pass.
    let mut canvas = Canvas::new(SIZE).with_advanced_blends_in_shader(true);
    canvas.clear(Color::srgb(0.1, 0.1, 0.12, 1.0));
    let mut open = 0;
    // Few shapes at a time, so that one is often made again.
    let few = [n.below(7) as usize, n.below(7) as usize];
    for _ in 0..40 {
        match n.below(12) {
            0..=4 if open < 6 => {
                canvas.save();
                open += 1;
                if n.below(6) == 0 {
                    let x = 5.0 * n.below(4) as f32;
                    canvas
                        .clip_rect(Rect::new(x, 3.0, x + 80.0, 77.0))
                        .expect("a clip");
                }
                let shape = SHAPES[few[n.below(2) as usize]];
                stated.clip(&mut canvas, 0, shape);
                if n.below(4) == 0 {
                    stated.clip(&mut canvas, 1, SHAPES[n.below(7) as usize]);
                }
            }
            5..=7 if open > 0 => {
                canvas.restore();
                open -= 1;
            }
            8 if open < 6 => {
                let layer = match n.below(4) {
                    0 => Layer::opacity(0.7).with_color_filter(lift()),
                    1 => Layer::opacity(0.7).with_blur(11.0),
                    _ => Layer::opacity(0.7),
                };
                if n.below(2) == 0 {
                    canvas.save_layer(layer);
                } else {
                    canvas.save_layer_bounds(layer, Rect::new(11.0, 8.0, 101.0, 83.0));
                }
                open += 1;
            }
            9 => {
                canvas.translate(3.0 * n.below(3) as f32, 0.0);
            }
            other => {
                let (x, y) = (n.below(80) as f32, n.below(60) as f32);
                let mut paint = paint(n.below(5) as f32 / 4.0, n.below(5) as f32 / 4.0, 0.6, 0.6);
                if other == 10 {
                    paint = paint.with_blend(BlendMode::Darken);
                }
                canvas
                    .draw_rect(Rect::new(x, y, x + 45.5, y + 35.5), &paint)
                    .expect("a rect");
            }
        }
    }
    for _ in 0..open {
        canvas.restore();
    }
    // Lands on every pixel, which one left at a deeper level would miss.
    canvas
        .draw_rect(
            Rect::new(0.0, 0.0, 120.0, 90.0),
            &paint(0.2, 0.9, 0.3, 0.25),
        )
        .expect("a rect");
    canvas.finish()
}

/// Clips next to each other in the ways a random scene seldom has them.
fn beside_each_other(case: u32, plainly: bool) -> Recording {
    let mut stated = Stated::new(plainly);
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::srgb(0.1, 0.1, 0.12, 1.0));
    let (mask, off, empty) = (SHAPES[2], SHAPES[5], SHAPES[6]);
    let runs: &[&[&[(f32, f32)]]] = match case {
        // The outer one off the target has nothing to undo, so the last draw
        // is the inner one's, a level deeper than the clip made next.
        0 => &[&[off, mask], &[mask]],
        // One that draws nothing is undone over the whole target, and that
        // draw is one with the mask's.
        _ => &[&[mask], &[empty], &[empty]],
    };
    for (i, run) in runs.iter().enumerate() {
        canvas.save();
        for (at, shape) in run.iter().enumerate() {
            stated.clip(&mut canvas, at, shape);
        }
        if i + 1 == runs.len() {
            canvas
                .draw_rect(Rect::new(0.0, 0.0, 120.0, 90.0), &paint(0.9, 0.2, 0.3, 1.0))
                .expect("a rect");
        }
        canvas.restore();
    }
    canvas.finish()
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mut render = |recording: &Recording| {
        emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
            .expect("the recording renders")
    };
    for case in 0..2 {
        assert!(
            render(&beside_each_other(case, true)) == render(&beside_each_other(case, false)),
            "{backend}, beside each other, case {case}"
        );
    }
    let mut fewer = 0;
    for seed in 0..80 {
        let (plain, full) = (scene(seed, true), scene(seed, false));
        let (a, b) = (clip_draws(&plain), clip_draws(&full));
        assert!(a.0 <= b.0 && a.1 <= b.1, "seed {seed}: {a:?} for {b:?}");
        fewer += usize::from(a.0 < b.0);
        assert!(
            render(&plain) == render(&full),
            "{backend}, seed {seed}: a clip left out was one that mattered"
        );
    }
    assert!(fewer > 40, "clips were left out of {fewer} scenes only");
}

#[test]
fn leaving_them_out_changes_no_pixel_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn leaving_them_out_changes_no_pixel_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}
