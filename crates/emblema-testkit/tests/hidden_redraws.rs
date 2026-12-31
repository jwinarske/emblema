//! The redraw a pass begins with after a cut is left out where the blend the
//! pass was cut for covers it, and the picture is the same.
//!
//! A shape the shader blends reads a copy of what is under it and writes the
//! finished color, so what the target held there is never seen. Only a
//! rectangle on the axes is taken to cover it: the scenes here have some that
//! cover the whole target, a part, less than it seems, and none of it.
//!
//! Compared with every hidden draw kept, pixel for pixel, with antialiasing
//! and without.

use emblema_core::{
    BlendMode, Canvas, Color, ColorFilter, Extent2D, GradientStop, Layer, Paint, PathBuilder,
    Recording, Rect,
};
use emblema_hal::{Hal, HalContext, MaterialVariant, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use glam::Vec2;

const SIZE: Extent2D = Extent2D::new(160, 128);
const WHOLE: Rect = Rect {
    left: 0.0,
    top: 0.0,
    right: 160.0,
    bottom: 128.0,
};

fn ground(keep: bool, smooth: bool) -> Canvas {
    let mut canvas = Canvas::new(SIZE)
        .with_advanced_blends_in_shader(true)
        .with_mixed_blend_factors(false);
    if keep {
        canvas.keep_hidden_draws();
    }
    canvas.clear(Color::srgb(0.2, 0.25, 0.3, 1.0));
    shapes(&mut canvas, smooth);
    canvas
}

/// Shapes with slanted edges and see-through colors.
fn shapes(canvas: &mut Canvas, smooth: bool) {
    for at in 0..6 {
        let x = 12.0 + 24.0 * at as f32;
        let mut path = PathBuilder::new();
        path.move_to(Vec2::new(x, 10.0))
            .line_to(Vec2::new(x + 31.0, 60.0 + 9.0 * at as f32))
            .line_to(Vec2::new(x - 9.0, 117.0))
            .close();
        let color = Color::srgb(0.9 - 0.1 * at as f32, 0.3, 0.2 + 0.1 * at as f32, 0.7);
        canvas
            .draw_path(&path.build(), &Paint::fill(color).with_anti_alias(smooth))
            .expect("a shape");
    }
}

fn faint(mode: BlendMode, smooth: bool) -> Paint {
    Paint::fill(Color::srgb(0.9, 0.5, 0.2, 0.4))
        .with_blend(mode)
        .with_anti_alias(smooth)
}

fn scenes(keep: bool, smooth: bool) -> Vec<(&'static str, Recording)> {
    let mut out = Vec::new();
    let mut scene = |name, draw: &dyn Fn(&mut Canvas)| {
        let mut canvas = ground(keep, smooth);
        draw(&mut canvas);
        // Something over it, which a cut lost would show in.
        shapes(&mut canvas, smooth);
        out.push((name, canvas.finish()));
    };
    scene("whole", &|canvas| {
        for mode in [BlendMode::SoftLight, BlendMode::Overlay, BlendMode::Hue] {
            canvas
                .draw_rect(WHOLE, &faint(mode, smooth))
                .expect("over all");
        }
    });
    scene("gradient", &|canvas| {
        let stops = vec![
            GradientStop::new(Color::srgb(0.1, 0.2, 0.9, 0.2), 0.0),
            GradientStop::new(Color::srgb(0.9, 0.7, 0.1, 0.9), 1.0),
        ];
        let paint = Paint::linear_gradient(Vec2::ZERO, Vec2::new(160.0, 90.0), stops)
            .with_blend(BlendMode::SoftLight)
            .with_anti_alias(smooth);
        canvas.draw_rect(WHOLE, &paint).expect("over all");
    });
    scene("filtered", &|canvas| {
        let paint = faint(BlendMode::Overlay, smooth).with_color_filter(ColorFilter::Blend {
            color: Color::srgb(0.1, 0.9, 0.4, 0.5).to_array(),
            mode: BlendMode::SrcATop,
        });
        canvas.draw_rect(WHOLE, &paint).expect("over all");
    });
    // Between pixels on every side, whose edges show what is under them.
    scene("part", &|canvas| {
        let part = Rect::new(20.4, 14.6, 141.3, 109.7);
        canvas
            .draw_rect(part, &faint(BlendMode::SoftLight, smooth))
            .expect("a part");
    });
    scene("scissor", &|canvas| {
        canvas.save();
        canvas
            .clip_rect(Rect::new(30.0, 0.0, 150.0, 100.0))
            .expect("a scissor");
        canvas
            .draw_rect(WHOLE, &faint(BlendMode::Exclusion, smooth))
            .expect("over it");
        canvas.restore();
    });
    // Written as factors where the device may mix them, and here by the
    // shader as well: what is under them stays in part, by their formulas.
    scene("factors", &|canvas| {
        for mode in [BlendMode::SrcATop, BlendMode::Xor, BlendMode::DstATop] {
            canvas
                .draw_rect(WHOLE, &faint(mode, smooth))
                .expect("over all");
        }
    });
    // Small ones, each with a part of the target for its copy, over one of
    // all of it, and shapes with shaders of their own under an opaque card.
    scene("small", &|canvas| {
        canvas
            .draw_rect(WHOLE, &faint(BlendMode::Overlay, smooth))
            .expect("over all");
        for at in 0..20 {
            let (x, y) = (7.0 * at as f32, 5.5 * at as f32);
            let small = Rect::new(x, y, x + 9.0, y + 9.0);
            canvas
                .draw_rect(small, &faint(BlendMode::SoftLight, smooth))
                .expect("small");
        }
    });
    scene("card", &|canvas| {
        let paint = Paint::fill(Color::srgb(0.2, 0.7, 0.6, 0.8)).with_anti_alias(smooth);
        for x in [20.0, 90.0] {
            let shape = Rect::new(x, 40.0, x + 50.0, 80.0);
            canvas
                .draw_rrect(shape, 9.0, &paint)
                .expect("a rounded rectangle");
        }
        let card = Paint::fill(Color::srgb(0.9, 0.9, 0.8, 1.0)).with_anti_alias(smooth);
        canvas
            .draw_rect(Rect::new(10.0, 30.0, 110.0, 90.0), &card)
            .expect("a card");
    });
    // Cover less than their boxes.
    scene("turned", &|canvas| {
        canvas.save();
        canvas.translate(80.0, 64.0).rotate(0.3);
        let paint = faint(BlendMode::SoftLight, smooth);
        canvas
            .draw_rect(Rect::new(-70.0, -60.0, 70.0, 60.0), &paint)
            .expect("turned");
        canvas.restore();
    });
    scene("round", &|canvas| {
        canvas
            .draw_rrect(WHOLE, 30.0, &faint(BlendMode::Overlay, smooth))
            .expect("rounded");
        canvas
            .draw_oval(WHOLE, &faint(BlendMode::SoftLight, smooth))
            .expect("an oval");
    });
    scene("clipped", &|canvas| {
        let mut path = PathBuilder::new();
        path.move_to(Vec2::new(80.0, 2.0))
            .line_to(Vec2::new(158.0, 64.0))
            .line_to(Vec2::new(80.0, 126.0))
            .line_to(Vec2::new(2.0, 64.0))
            .close();
        canvas.save();
        canvas.clip_path(&path.build()).expect("a clip");
        canvas
            .draw_rect(WHOLE, &faint(BlendMode::SoftLight, smooth))
            .expect("within it");
        canvas.restore();
    });
    // In a layer, where what is replaced is in part see-through.
    scene("layer", &|canvas| {
        canvas.save_layer(Layer::opacity(0.7));
        shapes(canvas, smooth);
        canvas
            .draw_rect(WHOLE, &faint(BlendMode::Overlay, smooth))
            .expect("over it");
        canvas.restore();
    });
    out
}

/// Passes that begin by drawing an earlier one over all of their target.
fn redraws(recording: &Recording) -> usize {
    let begins = |pass: &&emblema_core::Pass| {
        pass.batch.draws().first().is_some_and(|draw| {
            draw.material.variant() == MaterialVariant::PlainImage && draw.clip.is_none()
        })
    };
    recording.passes.iter().filter(begins).count()
}

/// That the redraw goes where a blend covers it, and stays where one may not.
#[test]
fn a_redraw_goes_only_where_a_blend_covers_it() {
    for smooth in [false, true] {
        let left = scenes(false, smooth);
        let kept = scenes(true, smooth);
        for ((name, left), (_, kept)) in left.iter().zip(&kept) {
            assert_eq!(left.passes.len(), kept.passes.len(), "{name}");
            let fewer = redraws(kept) - redraws(left);
            let wanted = match *name {
                "whole" | "factors" => 3,
                // Of the layer: the frame has no blend to be cut for.
                "gradient" | "filtered" | "layer" | "small" => 1,
                // The oval: with antialiasing it is a rectangle whose shader
                // writes the finished color of every pixel, the corners' too.
                "round" => usize::from(smooth),
                // One that shows in part is left whole.
                _ => 0,
            };
            assert_eq!(fewer, wanted, "{name}, antialiased {smooth}");
        }
    }
}

fn compare<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    for smooth in [false, true] {
        let pairs = scenes(false, smooth).into_iter().zip(scenes(true, smooth));
        for ((scene, left), (_, kept)) in pairs {
            let mut render = |recording: &Recording| {
                let format = PixelFormat::Rgba8Unorm;
                emblema_core::render_offscreen_into::<H>(ctx, recording, &[], format)
                    .expect("the recording renders")
            };
            let (left, kept) = (render(&left), render(&kept));
            let differ = left.chunks(4).zip(kept.chunks(4)).filter(|(a, b)| a != b);
            let count = differ.count();
            assert_eq!(count, 0, "{backend}, {scene}, antialiased {smooth}");
        }
    }
}

#[test]
fn a_redraw_left_out_changes_no_pixel() {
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
