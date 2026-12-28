//! A gradient in a layer is dithered by where it is on the target, and not
//! by where the layer happens to start.
//!
//! The dither repeats every eight pixels from the corner of the pass, and a
//! layer is a pass that starts at its content or at its stated bounds. So the
//! same gradient, in the same place, came out in another pattern when
//! something beside it in the layer moved, and a frame drawn in part differed
//! from the same frame drawn whole. The shader is told where the pass starts.

use emblema_core::{
    BlendMode, Canvas, Color, ColorFilter, Extent2D, GradientStop, Layer, Paint, Recording, Rect,
    Vec2, VertexMode, Vertices,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

/// Large enough that a layer in it is four times a small part or more.
const SIZE: Extent2D = Extent2D::new(600, 500);

/// Where the gradient is, whatever else the layer holds.
const PLACE: Rect = Rect {
    left: 60.0,
    top: 50.0,
    right: 150.0,
    bottom: 120.0,
};

/// Two dark colors near each other, so that most of what is seen is dither.
fn gradient() -> Paint {
    Paint::linear_gradient(
        Vec2::new(PLACE.left, PLACE.top),
        Vec2::new(PLACE.right, PLACE.bottom),
        vec![
            GradientStop::new(Color::srgb(0.10, 0.12, 0.14, 1.0), 0.0),
            GradientStop::new(Color::srgb(0.16, 0.13, 0.20, 1.0), 1.0),
        ],
    )
    .with_anti_alias(false)
}

fn canvas() -> Canvas {
    let mut canvas = Canvas::new(SIZE);
    // None of it half way between two levels, which a pass that blends nothing
    // over it may round the other way: 0.7 is 178.5, and did on a BXE-4-32.
    canvas.clear(Color::srgb(0.8, 0.71, 0.6, 1.0));
    canvas
}

/// The gradient in a layer that starts at its content, `corner` holding the
/// first of it.
fn by_content(corner: Vec2, layer: Layer) -> Recording {
    let mut canvas = canvas();
    canvas.save_layer(layer);
    canvas
        .draw_rect(
            Rect::new(corner.x, corner.y, corner.x + 1.0, corner.y + 1.0),
            &Paint::fill(Color::BLACK).with_anti_alias(false),
        )
        .expect("a pixel at the corner");
    canvas.draw_rect(PLACE, &gradient()).expect("the gradient");
    canvas.restore();
    canvas.finish()
}

/// The gradient in a layer of stated bounds, with more drawn than they hold.
fn by_bounds(bounds: Rect) -> Recording {
    let mut canvas = canvas();
    canvas.save_layer_bounds(Layer::opacity(0.9), bounds);
    canvas
        .draw_rect(
            Rect::new(0.0, 0.0, 200.0, 160.0),
            &Paint::fill(Color::srgb(0.1, 0.5, 0.2, 1.0)).with_anti_alias(false),
        )
        .expect("past the bounds on every side");
    canvas.draw_rect(PLACE, &gradient()).expect("the gradient");
    canvas.restore();
    canvas.finish()
}

/// The layer above in another, whose own corner is on the tile: a part of a
/// frame drawn by itself.
fn in_a_part(corner: Vec2) -> Recording {
    let mut canvas = canvas();
    canvas.save_layer_bounds(Layer::opacity(1.0), Rect::new(40.0, 32.0, 200.0, 160.0));
    canvas.save_layer_bounds(
        Layer::opacity(0.9),
        Rect::new(corner.x, corner.y, 150.0, 120.0),
    );
    let pixel = Rect::new(corner.x, corner.y, corner.x + 1.0, corner.y + 1.0);
    canvas
        .draw_rect(pixel, &Paint::fill(Color::BLACK).with_anti_alias(false))
        .expect("a pixel at the corner");
    canvas.draw_rect(PLACE, &gradient()).expect("the gradient");
    canvas.restore();
    canvas.restore();
    canvas.finish()
}

/// The gradient, or most of it, under a shape blended in the shader, in a layer
/// from `corner`: what the shape reads is a cut's copy of the layer where it
/// is `wide`, and otherwise a part of the layer drawn again.
fn read_again(corner: Vec2, wide: bool) -> Recording {
    let mut canvas = canvas().with_advanced_blends_in_shader(true);
    canvas.save_layer_bounds(
        Layer::opacity(0.9),
        Rect::new(corner.x, corner.y, corner.x + 700.0, corner.y + 700.0),
    );
    canvas.draw_rect(PLACE, &gradient()).expect("the gradient");
    let reads = match wide {
        true => Rect::new(50.0, 45.0, 590.0, 490.0),
        false => Rect::new(90.0, 70.0, 110.0, 90.0),
    };
    let paint = Paint::fill(Color::srgb(0.9, 0.95, 1.0, 1.0))
        .with_blend(BlendMode::Difference)
        .with_anti_alias(false);
    canvas.draw_rect(reads, &paint).expect("a shape that reads");
    canvas.restore();
    canvas.finish()
}

fn half() -> ColorFilter {
    ColorFilter::Matrix {
        columns: [
            [0.9, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
        offset: [0.0; 4],
        form: Default::default(),
    }
}

/// `PLACE` as two triangles that name where in the paint they read, the other
/// way about from how they lie, so that one read by position differs.
fn mesh() -> Vertices {
    let corners = [
        (PLACE.left, PLACE.top, 1.0, 1.0),
        (PLACE.right, PLACE.top, 0.0, 1.0),
        (PLACE.left, PLACE.bottom, 1.0, 0.0),
        (PLACE.right, PLACE.bottom, 0.0, 0.0),
    ];
    Vertices::textured(
        VertexMode::TriangleStrip,
        corners.iter().map(|c| Vec2::new(c.0, c.1)).collect(),
        corners.iter().map(|c| Vec2::new(c.2, c.3)).collect(),
    )
    .expect("a mesh")
}

/// Gradients of the other kinds, which the core shader draws and not the one
/// for the commonest, in a layer from `corner`, and one with smooth edges in a
/// mode the blend unit does.
fn of_other_kinds(corner: Vec2) -> Vec<(&'static str, Recording)> {
    let stops = |count: usize| {
        let stop = |i: usize| {
            let at = i as f32 / (count - 1) as f32;
            GradientStop::new(Color::srgb(0.1 + 0.06 * at, 0.12, 0.2 - 0.05 * at, 1.0), at)
        };
        (0..count).map(stop).collect::<Vec<_>>()
    };
    let (from, to) = (
        Vec2::new(PLACE.left, PLACE.top),
        Vec2::new(PLACE.right, PLACE.bottom),
    );
    let middle = (from + to) / 2.0;
    let mut paints = vec![
        ("many stops", Paint::linear_gradient(from, to, stops(9))),
        ("radial", Paint::radial_gradient(middle, 60.0, stops(3))),
        (
            "conical",
            Paint::conical_gradient(middle, 5.0, middle + Vec2::splat(9.0), 60.0, stops(3)),
        ),
        (
            "filtered",
            Paint::linear_gradient(from, to, stops(3)).with_color_filter(half()),
        ),
        (
            "tinted",
            Paint::linear_gradient(from, to, stops(3))
                .with_tint(Color::srgb(0.9, 0.8, 0.7, 1.0))
                .with_tint_blend(BlendMode::Screen),
        ),
        (
            "sweep",
            Paint::sweep_gradient(middle, 0.0, std::f32::consts::TAU, stops(3)),
        ),
    ];
    for (_, paint) in &mut paints {
        *paint = paint.clone().with_anti_alias(false);
    }
    let smooth = gradient()
        .with_anti_alias(true)
        .with_blend(BlendMode::Screen);
    paints.push(("smooth, in a mode", smooth));
    // Read at the mesh's own coordinates, across a unit.
    let unit = Paint::linear_gradient(Vec2::ZERO, Vec2::ONE, stops(3));
    paints.push(("mesh", unit.with_anti_alias(false)));
    let draw = |(kind, paint): (&'static str, Paint)| {
        let mut canvas = canvas();
        canvas.save_layer_bounds(
            Layer::opacity(0.9),
            Rect::new(corner.x, corner.y, 200.0, 160.0),
        );
        let ground = Paint::fill(Color::srgb(0.3, 0.4, 0.2, 1.0)).with_anti_alias(false);
        // A pixel at the corner too, or the layer would start at the ground.
        let pixel = Rect::new(corner.x, corner.y, corner.x + 1.0, corner.y + 1.0);
        canvas.draw_rect(pixel, &ground).expect("a pixel");
        canvas.draw_rect(PLACE, &ground).expect("a ground");
        match kind {
            "mesh" => canvas.draw_vertices(&mesh(), &paint),
            _ => canvas.draw_rect(PLACE, &paint),
        }
        .expect("the gradient");
        canvas.restore();
        (kind, canvas.finish())
    };
    paints.into_iter().map(draw).collect()
}

type Pixel = [u8; 4];

/// Holds a gradient drawn from another corner to the one it was.
///
/// Some drivers round otherwise what they interpolate from another corner: up
/// to 324 of the 6300 pixels were seen to, by a level, on SwiftShader. A pattern
/// that moved is some 5900 of them, by two. The limit is a fifth, well clear
/// of both.
fn alike(what: &str, one: impl Fn(u32, u32) -> Pixel, other: impl Fn(u32, u32) -> Pixel) {
    let (mut apart, mut most) = (0, 0);
    for (x, y) in (50..120).flat_map(|y| (60..150).map(move |x| (x, y))) {
        let (a, b) = (one(x, y), other(x, y));
        apart += u32::from(a != b);
        most = a.iter().zip(b).fold(most, |m, (a, b)| m.max(a.abs_diff(b)));
    }
    assert!(
        apart <= 1260 && most <= 1,
        "{what}: {apart} pixels, by up to {most} levels"
    );
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mut render = |recording: &Recording| {
        let pixels =
            emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
                .expect("the recording renders");
        move |x: u32, y: u32| {
            let at = 4 * (y * SIZE.width + x) as usize;
            [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
        }
    };
    let place = || (50..120).flat_map(|y| (60..150).map(move |x| (x, y)));

    for (kind, layer) in [
        ("faded", Layer::opacity(0.9)),
        ("added", Layer::opacity(0.9).with_blend(BlendMode::Plus)),
        ("filtered", Layer::opacity(0.9).with_color_filter(half())),
    ] {
        let whole = render(&by_content(Vec2::ZERO, layer));
        // There is a pattern to compare: without one, none would be missed.
        let colors: std::collections::HashSet<_> = place().map(|(x, y)| whole(x, y)).collect();
        assert!(colors.len() > 12, "{backend}: {} colors", colors.len());
        for step in 1..=9 {
            let corner = Vec2::new(40.0 + step as f32, 30.0 + (step * 3 % 10) as f32);
            let moved = render(&by_content(corner, layer));
            alike(&format!("{backend}: {kind} from {corner}"), &whole, &moved);
        }
    }

    let whole = render(&by_bounds(Rect::new(0.0, 0.0, 200.0, 160.0)));
    let empty = render(&canvas().finish())(0, 0);
    for step in 0..=9 {
        let (left, top) = (41 + step, 33 + step * 3 % 10);
        let bounds = Rect::new(left as f32, top as f32, 170.0, 130.0);
        let bounded = render(&by_bounds(bounds));
        alike(&format!("{backend}: {bounds:?}"), &whole, &bounded);
        // And it ends where its bounds say.
        for y in 0..SIZE.height {
            for x in 0..SIZE.width {
                let inside = (left..170).contains(&x) && (top..130).contains(&y);
                let drawn = bounded(x, y) != empty;
                assert_eq!(drawn, inside, "{backend}: {x}, {y} of {bounds:?}");
            }
        }
    }

    let firsts = of_other_kinds(Vec2::ZERO).into_iter();
    let firsts: Vec<_> = firsts.map(|(kind, first)| (kind, render(&first))).collect();
    for step in 1..=9 {
        let corner = Vec2::new(40.0 + step as f32, 30.0 + (step * 3 % 10) as f32);
        for ((kind, first), (_, moved)) in firsts.iter().zip(of_other_kinds(corner)) {
            let colors: std::collections::HashSet<_> = place().map(|(x, y)| first(x, y)).collect();
            assert!(
                colors.len() > 6,
                "{backend}: {kind}: {} colors",
                colors.len()
            );
            let moved = render(&moved);
            alike(&format!("{backend}: {kind} from {corner}"), first, &moved);
        }
    }

    for wide in [true, false] {
        let recording = read_again(Vec2::ZERO, wide);
        let small = |pass: &emblema_core::Pass| pass.extent == Extent2D::new(128, 128);
        assert_eq!(recording.passes.iter().any(small), !wide);
        let first = render(&recording);
        for step in 1..=9 {
            let corner = Vec2::new(40.0 + step as f32, 30.0 + (step * 3 % 10) as f32);
            let moved = render(&read_again(corner, wide));
            alike(
                &format!("{backend}: wide {wide} from {corner}"),
                &first,
                &moved,
            );
        }
    }

    let first = render(&in_a_part(Vec2::new(40.0, 32.0)));
    for step in 1..=9 {
        let corner = Vec2::new(42.0 + step as f32, 33.0 + step as f32);
        let part = render(&in_a_part(corner));
        alike(&format!("{backend}: a part from {corner}"), &first, &part);
    }
}

#[test]
fn a_gradient_in_a_layer_keeps_its_pattern_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn a_gradient_in_a_layer_keeps_its_pattern_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}
