//! Plain fills of different colors are joined into one draw, and the picture
//! is the same.
//!
//! A fill's color goes on its vertices in place of its material
//! (`Batch::push_mesh_tinted`), and what then differs in nothing is joined
//! (`Batch::join_draws`), so the same number reaches a pixel by another way:
//! interpolated between three corners that agree, rather than read from a
//! uniform. Compared here with the color left in the uniform. The scenes lie
//! many translucent shapes over one another, where a shape out of order, one
//! colored twice or one left white shows, and put between them everything
//! that is not to be joined.
//!
//! Exact without antialiasing or with it, the triangles being the same, but
//! for one level on SwiftShader: the build in the Android emulator rounds what
//! it interpolates, though the three corners agree. A later build does not.

use emblema_core::{
    BlendMode, Canvas, Color, ColorFilter, Extent2D, GradientStop, Layer, Paint, Path, PathBuilder,
    Recording, Rect,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use glam::Vec2;

const SIZE: Extent2D = Extent2D::new(160, 160);

fn canvas(apart: bool, samples: u32) -> Canvas {
    let mut canvas = Canvas::new(SIZE)
        .with_samples(samples)
        .with_advanced_blends_in_shader(true);
    if apart {
        canvas.keep_colors_in_materials();
    }
    canvas.clear(Color::srgb(0.9, 0.85, 0.7, 1.0));
    canvas
}

/// A shape no analytic route takes, so that it is tessellated.
fn leaf(at: Vec2, reach: f32) -> Path {
    let mut path = PathBuilder::new();
    path.move_to(at + Vec2::new(0.0, -reach))
        .cubic_to(
            at + Vec2::new(reach, -reach),
            at + Vec2::new(reach, reach),
            at + Vec2::new(0.0, reach),
        )
        .line_to(at + Vec2::new(-0.7 * reach, 0.1 * reach))
        .close();
    path.build()
}

fn color(which: usize) -> Color {
    let part = |by: usize| (which * by % 11) as f32 / 10.0;
    // Opaque, faint and in between; none at all is not recorded.
    Color::srgb(part(3), part(5), part(7), [1.0, 0.35, 0.8, 0.02][which % 4])
}

fn leaves(canvas: &mut Canvas, count: usize, blend: BlendMode) {
    for which in 0..count {
        let at = Vec2::new(
            20.0 + (which * 37 % 120) as f32,
            20.0 + (which * 53 % 120) as f32,
        );
        let paint = match which % 5 {
            4 => Paint::stroke(color(which), 3.0),
            _ => Paint::fill(color(which)),
        };
        canvas
            .draw_path(
                &leaf(at, 9.0 + (which % 13) as f32),
                &paint.with_blend(blend),
            )
            .expect("a leaf");
    }
}

fn scenes(apart: bool, samples: u32) -> Vec<(&'static str, Recording)> {
    let mut over = canvas(apart, samples);
    leaves(&mut over, 150, BlendMode::SrcOver);

    let mut modes = canvas(apart, samples);
    for mode in [
        BlendMode::Plus,
        BlendMode::SrcATop,
        BlendMode::Xor,
        BlendMode::Screen,
        BlendMode::Multiply,
        BlendMode::Overlay,
        BlendMode::Src,
    ] {
        leaves(&mut modes, 12, mode);
    }

    // Opaque rectangles over and between them, which culling cuts them around.
    let mut hidden = canvas(apart, samples);
    for row in 0..5 {
        leaves(&mut hidden, 20, BlendMode::SrcOver);
        for column in 0..4 {
            let at = Vec2::new(38.0 * column as f32 + 3.0, 31.0 * row as f32 + 5.0);
            let paint = Paint::fill(color(4 * (row + column))).with_anti_alias(false);
            canvas_rect(&mut hidden, at, &paint);
        }
    }

    let mut clipped = canvas(apart, samples);
    clipped.save();
    clipped
        .clip_path(&leaf(Vec2::splat(80.0), 70.0))
        .expect("a clip");
    leaves(&mut clipped, 60, BlendMode::SrcOver);
    clipped
        .clip_rect(Rect::new(50.0, 30.0, 110.0, 120.0))
        .expect("a clip in it");
    leaves(&mut clipped, 60, BlendMode::SrcOver);
    clipped.restore();
    leaves(&mut clipped, 20, BlendMode::SrcOver);

    // Layers, one of them narrowed to what is in it, and other kinds of paint.
    let mut mixed = canvas(apart, samples);
    mixed.save_layer(Layer::opacity(0.6));
    leaves(&mut mixed, 9, BlendMode::SrcOver);
    mixed.restore();
    let fade = vec![
        GradientStop::new(color(1), 0.0),
        GradientStop::new(color(6), 1.0),
    ];
    for which in 0..30 {
        let at = Vec2::new((which * 29 % 140) as f32, (which * 41 % 140) as f32);
        let paint = match which % 5 {
            0 => Paint::linear_gradient(Vec2::ZERO, Vec2::splat(160.0), fade.clone()),
            1 => Paint::fill(color(which)).with_color_filter(ColorFilter::Blend {
                color: color(which + 1).to_array(),
                mode: BlendMode::SrcATop,
            }),
            _ => Paint::fill(color(which)),
        };
        canvas_rect(&mut mixed, at, &paint);
    }

    vec![
        ("over", over.finish()),
        ("modes", modes.finish()),
        ("hidden", hidden.finish()),
        ("clipped", clipped.finish()),
        ("mixed", mixed.finish()),
    ]
}

fn canvas_rect(canvas: &mut Canvas, at: Vec2, paint: &Paint) {
    canvas
        .draw_rect(Rect::new(at.x, at.y, at.x + 26.0, at.y + 17.0), paint)
        .expect("a rectangle");
}

fn draws(recording: &Recording) -> usize {
    recording
        .passes
        .iter()
        .map(|pass| pass.batch.draws().len())
        .sum()
}

fn compare<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let rounds = ctx.capabilities().device_name.contains("SwiftShader");
    let allowed = u8::from(rounds);
    for samples in [1, 4] {
        for ((scene, joined), (_, apart)) in
            scenes(false, samples).iter().zip(&scenes(true, samples))
        {
            assert!(
                draws(joined) < draws(apart),
                "{scene}: nothing was joined, so nothing is compared"
            );
            let mut render = |recording: &Recording| {
                emblema_core::render_offscreen_into::<H>(
                    ctx,
                    recording,
                    &[],
                    PixelFormat::Rgba8Unorm,
                )
                .expect("the recording renders")
            };
            let (joined, apart) = (render(joined), render(apart));
            let (count, most) = joined
                .iter()
                .zip(&apart)
                .filter(|(a, b)| a != b)
                .fold((0, 0), |(n, most), (a, b)| {
                    (n + 1, most.max(a.abs_diff(*b)))
                });
            assert!(
                most <= allowed,
                "{backend}, {scene}, {samples} samples: {count} values differ, by up to {most}"
            );
        }
    }
}

#[test]
fn many_colors_are_one_draw() {
    let mut canvas = canvas(false, 1);
    leaves(&mut canvas, 150, BlendMode::SrcOver);
    assert_eq!(draws(&canvas.finish()), 1);
}

#[test]
fn a_color_in_the_vertices_is_the_same_color() {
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
