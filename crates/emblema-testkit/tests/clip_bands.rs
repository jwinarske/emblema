//! A draw kept to where the clip it is under lies is the same picture.
//!
//! `Batch::confine_to_clips` gives a clipped draw a scissor around the clip's shape,
//! or one for each band of rows the shape lies in, and undoes a clip by its own shape
//! rather than its box. The stencil refused all that is left out, so nothing should
//! show it: compared here with every hidden draw kept, pixel for pixel, over scenes of
//! long clips on a slant, some within others, in layers and under scissors, with
//! draws that would show being written twice.

use emblema_core::{
    BlendMode, Canvas, Color, Extent2D, GradientStop, Layer, Paint, Path, PathBuilder, Recording,
    Rect, TileMode,
};
use emblema_hal::batch::ClipRole;
use emblema_hal::{Hal, HalContext, PixelFormat, TextureDescriptor};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use glam::Vec2;

/// Over three bands, and neither side a round number of anything.
const SIZE: Extent2D = Extent2D::new(301, 333);

struct Random(u64);

impl Random {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next()
    }

    fn one_in(&mut self, many: u32) -> bool {
        self.next() * (many as f32) < 1.0
    }

    /// Anywhere on the target or a little off it.
    fn place(&mut self) -> Vec2 {
        Vec2::new(self.within(-40.0, 340.0), self.within(-40.0, 370.0))
    }

    fn color(&mut self) -> Color {
        let alpha = match self.one_in(3) {
            true => 1.0,
            false => self.within(0.2, 0.8),
        };
        Color::srgb(self.next(), self.next(), self.next(), alpha)
    }
}

/// A strip from one place to another, `width` wide.
fn strip(from: Vec2, to: Vec2, width: f32) -> Path {
    let across = (to - from).perp().normalize_or(Vec2::X) * width * 0.5;
    let mut path = PathBuilder::new();
    path.move_to(from + across)
        .line_to(to + across)
        .line_to(to - across)
        .line_to(from - across)
        .close();
    path.build()
}

/// A curved shape, of many triangles.
fn blob(center: Vec2, radius: Vec2) -> Path {
    let mut path = PathBuilder::new();
    path.arc(center, radius, 0.0, std::f32::consts::TAU);
    path.close();
    path.build()
}

fn shape(random: &mut Random) -> Path {
    let at = random.place();
    match random.one_in(3) {
        true => {
            let radius = Vec2::new(random.within(5.0, 160.0), random.within(5.0, 160.0));
            blob(at, radius)
        }
        false => strip(at, random.place(), random.within(2.0, 60.0)),
    }
}

fn draw(canvas: &mut Canvas, random: &mut Random, smooth: bool) {
    let mode = match random.one_in(4) {
        true => BlendMode::Plus,
        false => BlendMode::SrcOver,
    };
    let mut paint = Paint::fill(random.color());
    if random.one_in(3) {
        let stops = vec![
            GradientStop::new(random.color(), 0.0),
            GradientStop::new(random.color(), 1.0),
        ];
        paint = Paint::linear_gradient(random.place(), random.place(), stops);
    }
    // One whose shader reads how fast its coordinates change.
    if random.one_in(4) {
        let from = random.place();
        let size = Vec2::new(random.within(20.0, 300.0), random.within(20.0, 300.0));
        let tile = [TileMode::Clamp, TileMode::Mirror][usize::from(random.one_in(2))];
        let onto = Rect::new(from.x, from.y, from.x + size.x, from.y + size.y);
        paint = Paint::image(0, onto).with_tile_modes(tile, tile);
    }
    let paint = paint.with_blend(mode).with_anti_alias(smooth);
    if random.one_in(4) {
        let (a, b) = (random.place(), random.place());
        let rect = Rect::new(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y));
        match random.one_in(2) {
            // A shape with a shader of its own.
            true => canvas.draw_rrect(rect, 12.0, &paint).map(|_| ()),
            false => canvas.draw_rect(rect, &paint).map(|_| ()),
        }
    } else {
        canvas.draw_path(&shape(random), &paint).map(|_| ())
    }
    .expect("a draw");
}

/// One group of draws under a clip, and perhaps a group within it.
fn group(canvas: &mut Canvas, random: &mut Random, smooth: bool, deep: u32) {
    canvas.save();
    if random.one_in(4) {
        canvas
            .translate(random.within(-30.0, 30.0), random.within(-30.0, 30.0))
            .rotate(random.within(-0.6, 0.6));
    }
    if random.one_in(5) {
        let at = random.place();
        let rect = Rect::new(at.x, at.y, at.x + 150.0, at.y + 200.0);
        canvas.clip_rect(rect).expect("a scissor");
    }
    canvas.clip_path(&shape(random)).expect("a clip");
    let layer = random.one_in(6);
    if layer {
        canvas.save_layer(Layer::opacity(0.7));
    }
    for _ in 0..3 {
        draw(canvas, random, smooth);
        if deep > 0 && random.one_in(3) {
            group(canvas, random, smooth, deep - 1);
        }
    }
    if layer {
        canvas.restore();
    }
    canvas.restore();
}

fn scene(seed: u64, smooth: bool, keep: bool) -> Recording {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut canvas = Canvas::new(SIZE);
    if keep {
        canvas.keep_hidden_draws();
    }
    canvas.clear(Color::srgb(0.2, 0.25, 0.3, 1.0));
    for _ in 0..6 {
        group(&mut canvas, &mut random, smooth, 2);
        // Under no clip, so that one not undone shows.
        draw(&mut canvas, &mut random, smooth);
    }
    canvas.finish()
}

/// Draws followed by the same triangles again under another scissor.
fn banded(recording: &Recording) -> usize {
    let passes = recording.passes.iter();
    let pairs = passes.flat_map(|pass| pass.batch.draws().windows(2));
    let again = |pair: &&[emblema_hal::BatchDraw]| {
        pair[0].first_index == pair[1].first_index
            && pair[0].stencil == pair[1].stencil
            && pair[0].clip != pair[1].clip
    };
    pairs.filter(again).count()
}

fn compare<H: Hal>(ctx: &mut H::Context, backend: &str, seeds: std::ops::Range<u64>)
where
    H::Context: HalContext<Hal = H>,
{
    let texels: Vec<u8> = {
        let mut random = Random(99);
        let opaque = |i| i % 4 == 3;
        let texels = (0..64 * 64 * 4).map(|i| {
            if opaque(i) {
                255.0
            } else {
                255.0 * random.next()
            }
        });
        texels.map(|v| v as u8).collect()
    };
    let descriptor = TextureDescriptor::sampled(Extent2D::new(64, 64), PixelFormat::Rgba8Unorm);
    let mut image = ctx.create_texture(&descriptor).expect("an image");
    ctx.record_write_texture(&mut image, &texels)
        .expect("its texels");
    let mut cut = 0;
    for seed in seeds {
        for smooth in [false, true] {
            let (kept_to, whole) = (scene(seed, smooth, false), scene(seed, smooth, true));
            assert_eq!(banded(&whole), 0, "seed {seed}");
            cut += banded(&kept_to);
            let mut render = |recording: &Recording| {
                let format = PixelFormat::Rgba8Unorm;
                emblema_core::render_offscreen_into::<H>(ctx, recording, &[&image], format)
                    .expect("the recording renders")
            };
            let (a, b) = (render(&kept_to), render(&whole));
            let differ = |i: &usize| a[i * 4..i * 4 + 4] != b[i * 4..i * 4 + 4];
            let count = (0..a.len() / 4).filter(differ).count();
            let first = (0..a.len() / 4).find(differ);
            let first = first.map(|i| (i % SIZE.width as usize, i / SIZE.width as usize));
            assert_eq!(
                count, 0,
                "{backend}, seed {seed}, antialiased {smooth}: the first at {first:?}"
            );
        }
    }
    ctx.destroy_texture(image);
    assert!(cut > 0, "{backend}: no scene had a draw in bands");
}

/// Each clip is undone by the triangles that made it: a box taken for one that undoes
/// too little would leave the rest of the pass as it was. The corners are on whole
/// pixels, which rounding puts on either side of the edge.
#[test]
fn every_clip_is_undone_by_its_shape() {
    let mut random = Random(41);
    let mut canvas = Canvas::new(SIZE);
    let paint = Paint::fill(Color::srgb(0.9, 0.2, 0.1, 0.5));
    for _ in 0..500 {
        let mut whole = |from, to| random.within(from, to).round();
        let (x, y) = (whole(100.0, 200.0), whole(100.0, 230.0));
        let mut diamond = PathBuilder::new();
        diamond
            .move_to(Vec2::new(x, y - whole(30.0, 90.0)))
            .line_to(Vec2::new(x + whole(30.0, 90.0), y))
            .line_to(Vec2::new(x, y + whole(30.0, 90.0)))
            .line_to(Vec2::new(x - whole(30.0, 90.0), y))
            .close();
        canvas.save();
        canvas.clip_path(&diamond.build()).expect("a clip");
        canvas
            .draw_rect(Rect::new(0.0, 0.0, 301.0, 333.0), &paint)
            .expect("a draw");
        canvas.restore();
    }
    let recording = canvas.finish();
    let mut made = 0;
    let mut undone = 0;
    for draw in recording.passes.iter().flat_map(|p| p.batch.draws()) {
        match draw.stencil.role {
            ClipRole::Narrow => made = draw.first_index,
            ClipRole::Widen => {
                assert_eq!(draw.first_index, made, "clip {undone}");
                undone += 1;
            }
            ClipRole::Content => assert!(draw.clip.is_some(), "clip {undone}"),
        }
    }
    assert_eq!(undone, 500);
}

/// A draw over all of `size` under `clip`, and how it went.
fn washed(canvas: &mut Canvas, clip: &Path, size: Extent2D) {
    let paint = Paint::fill(Color::srgb(0.9, 0.2, 0.1, 0.5));
    canvas.save();
    canvas.clip_path(clip).expect("a clip");
    canvas
        .draw_rect(
            Rect::new(0.0, 0.0, size.width as f32, size.height as f32),
            &paint,
        )
        .expect("a draw");
    canvas.restore();
}

/// Whether the last draw under a clip has a scissor.
fn last_is_kept(canvas: Canvas) -> bool {
    let recording = canvas.finish();
    let draws = recording.passes.iter().flat_map(|p| p.batch.draws());
    let mut under =
        draws.filter(|d| d.stencil.role == ClipRole::Content && d.stencil.reference > 0);
    under
        .next_back()
        .expect("a draw under a clip")
        .clip
        .is_some()
}

/// A clip that touches nothing says nothing of the next one: beside the target, which
/// is undone by no draw, or of an empty path, which is made by none.
#[test]
fn a_clip_that_touches_nothing_stops_nothing() {
    let on = strip(Vec2::new(30.0, 40.0), Vec2::new(250.0, 290.0), 20.0);
    let beside = |x, y| strip(Vec2::new(x, y), Vec2::new(x + 90.0, y + 70.0), 20.0);
    let clips = [
        ("above", beside(100.0, -300.0)),
        ("below", beside(100.0, 700.0)),
        ("left", beside(-300.0, 100.0)),
        ("right", beside(700.0, 100.0)),
        ("empty", PathBuilder::new().build()),
        // This one is on it, with a corner too far off to make a scissor of.
        (
            "far",
            strip(Vec2::new(50.0, 60.0), Vec2::new(6500.0, 200.0), 20.0),
        ),
    ];
    for (name, clip) in &clips {
        for nested in [false, true] {
            let mut canvas = Canvas::new(SIZE);
            canvas.save();
            if nested {
                let outer = strip(Vec2::ZERO, Vec2::new(300.0, 330.0), 90.0);
                canvas.clip_path(&outer).expect("a clip");
            }
            washed(&mut canvas, clip, SIZE);
            canvas.restore();
            washed(&mut canvas, &on, SIZE);
            assert!(last_is_kept(canvas), "{name}, nested {nested}");
        }
    }
}

/// Nor does one that runs over the target's edges, whatever its size: an edge read back
/// from clip space falls short of it at some.
#[test]
fn a_clip_over_an_edge_stops_nothing() {
    for side in 200..1000 {
        for (w, h) in [(side, 333), (301, side)] {
            let size = Extent2D::new(w, h);
            let end = Vec2::new(w as f32, h as f32);
            let mut canvas = Canvas::new(size);
            let over = strip(end * 0.5, end + 50.0, 40.0);
            washed(&mut canvas, &over, size);
            washed(&mut canvas, &strip(Vec2::ZERO, end * 0.8, 20.0), size);
            assert!(last_is_kept(canvas), "{w}x{h}");
        }
    }
}

/// What costs more than it saves is left: a clip of very many corners is undone by its
/// box, and a thin line that covers little of its own box is not drawn once a band.
#[test]
fn what_would_cost_more_is_left() {
    let mut star = PathBuilder::new();
    for i in 0..4000 {
        let turn = Vec2::from_angle(i as f32 / 4000.0 * std::f32::consts::TAU);
        let at = Vec2::new(150.0, 160.0) + turn * if i % 2 == 0 { 140.0 } else { 126.0 };
        match i {
            0 => star.move_to(at),
            _ => star.line_to(at),
        };
    }
    star.close();
    let mut canvas = Canvas::new(SIZE);
    washed(&mut canvas, &star.build(), SIZE);
    let recording = canvas.finish();
    let mut draws = recording.passes.iter().flat_map(|p| p.batch.draws());
    let undone = draws.find(|d| d.stencil.role == ClipRole::Widen);
    assert_eq!(undone.expect("the undoing draw").index_count, 6);

    let size = Extent2D::new(1920, 1080);
    let mut canvas = Canvas::new(size);
    canvas.save();
    let circle = blob(Vec2::new(960.0, 540.0), Vec2::splat(530.0));
    canvas.clip_path(&circle).expect("a clip");
    let stops = [0.1, 0.7].map(|red| GradientStop::new(Color::srgb(red, 0.3, 0.5, 0.5), red));
    let paint = Paint::linear_gradient(Vec2::ZERO, Vec2::splat(900.0), stops.to_vec());
    let line = strip(Vec2::new(430.0, 100.0), Vec2::new(1490.0, 780.0), 1.5);
    canvas.draw_path(&line, &paint).expect("a line");
    canvas.restore();
    assert_eq!(banded(&canvas.finish()), 0);
}

/// How many scenes, more where someone asks for them.
fn seeds() -> std::ops::Range<u64> {
    let asked = std::env::var("CLIP_BAND_SCENES").ok();
    0..asked.and_then(|n| n.parse().ok()).unwrap_or(40)
}

#[test]
fn draws_kept_to_their_clip_change_no_pixel_on_vulkan() {
    match Validated::new(DevicePreference::Auto) {
        Ok(mut ctx) => {
            compare::<VulkanHal>(&mut ctx, "vulkan", seeds());
            assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
        }
        Err(e) => eprintln!("skipping: no Vulkan device ({e})"),
    }
}

#[test]
fn draws_kept_to_their_clip_change_no_pixel_on_gles() {
    match GlesValidated::new(DisplayTarget::Surfaceless) {
        Ok(mut ctx) => compare::<GlesHal>(&mut ctx, "gles", seeds()),
        Err(e) => eprintln!("skipping: no GLES device ({e})"),
    }
}
