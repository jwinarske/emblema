//! A layer that lands nothing on its target is not rendered (#526).
//!
//! A layer opened with no bounds is given the parent's size and narrowed to
//! what was drawn in it when it closes. One with nothing in it, or with all
//! of it outside the target, had nothing to narrow to and kept the whole
//! size: a target cleared and composited to no effect. It is now left out,
//! except where an empty layer is not nothing: under a destructive blend
//! mode, a filter over the layer or a color filter on its way back. The
//! picture is the same either way, which is what these compare, on both
//! backends, with what the recording holds.

use emblema_core::{
    BlendMode, Canvas, Color, ColorFilter, Extent2D, ImageFilter, Layer, Paint, Recording, Rect,
    Transform2D,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D::new(160, 120);

fn ground() -> Canvas {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::srgb(0.2, 0.25, 0.3, 1.0));
    canvas
        .draw_rect(
            Rect::new(20.0, 20.0, 140.0, 100.0),
            &Paint::fill(Color::srgb(0.9, 0.6, 0.2, 1.0)),
        )
        .expect("a rect");
    canvas
}

/// What a layer holds: nothing, something off the target, something on it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Holds {
    Nothing,
    OffTarget,
    /// Off the target, and near enough for the layer's blur to reach it.
    NearEdge,
    OnTarget,
}

fn scene(layer: Option<Layer>, filter: Option<ImageFilter>, holds: Holds) -> Recording {
    let mut canvas = ground();
    if let Some(layer) = layer {
        match filter {
            Some(filter) => {
                canvas
                    .save_layer_filtered(layer, None, &filter)
                    .expect("a layer");
            }
            None => {
                canvas.save_layer(layer);
            }
        }
        let at = match holds {
            Holds::Nothing => None,
            Holds::OffTarget => Some(Rect::new(400.0, 30.0, 460.0, 90.0)),
            Holds::NearEdge => Some(Rect::new(164.0, 30.0, 220.0, 90.0)),
            Holds::OnTarget => Some(Rect::new(60.0, 30.0, 120.0, 90.0)),
        };
        if let Some(at) = at {
            canvas
                .draw_rect(at, &Paint::fill(Color::srgb(0.2, 0.3, 0.9, 1.0)))
                .expect("a rect");
        }
        canvas.restore();
    }
    // Drawn after, so a layer left out has put the canvas back as it was.
    canvas
        .draw_rect(
            Rect::new(10.0, 104.0, 150.0, 112.0),
            &Paint::fill(Color::srgb(0.1, 0.8, 0.4, 1.0)),
        )
        .expect("a rect");
    canvas.finish()
}

/// The kept cases whose picture differs from the plain one.
fn filter_free(name: &str) -> bool {
    !name.contains("a filter over")
}

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let plain = render::<H>(ctx, &scene(None, None, Holds::Nothing));
    let blurred = Layer::opacity(0.8).with_blur(6.0);
    // Left out, and the picture is the one with no layer.
    for (name, layer, holds) in [
        ("empty", Layer::opacity(0.5), Holds::Nothing),
        ("off target", Layer::opacity(0.5), Holds::OffTarget),
        ("empty, blurred", blurred, Holds::Nothing),
        ("far off target, blurred", blurred, Holds::OffTarget),
        (
            "empty, multiply",
            Layer::opacity(1.0).with_blend(BlendMode::Multiply),
            Holds::Nothing,
        ),
    ] {
        let recording = scene(Some(layer), None, holds);
        assert_eq!(recording.layer_count(), 0, "{backend}: {name} has a pass");
        assert!(
            render::<H>(ctx, &recording) == plain,
            "{backend}: {name} changed the picture"
        );
    }
    // Kept, each for its reason.
    let kept = [
        ("on target", Layer::opacity(0.5), None, Holds::OnTarget),
        ("blur reaches the target", blurred, None, Holds::NearEdge),
        (
            "empty under a destructive mode",
            Layer::opacity(1.0).with_blend(BlendMode::DstIn),
            None,
            Holds::Nothing,
        ),
        (
            "empty with a color filter",
            Layer::opacity(1.0).with_color_filter(ColorFilter::Matrix {
                columns: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
                offset: [0.3, 0.0, 0.0, 0.3],
                form: Default::default(),
            }),
            None,
            Holds::Nothing,
        ),
        (
            "empty with a filter over the layer",
            Layer::opacity(1.0),
            Some(ImageFilter::blur(3.0)),
            Holds::Nothing,
        ),
    ];
    for (name, layer, filter, holds) in kept {
        let recording = scene(Some(layer), filter, holds);
        assert!(
            recording.layer_count() > 0,
            "{backend}: {name} was left out"
        );
        let picture = render::<H>(ctx, &recording);
        // A blur that would reach the target from outside it is kept for
        // its reach, and adds nothing all the same: a layer holds no more
        // than its target does, so what was drawn past the edge is not there
        // to blur (docs/non-parity.md).
        if holds != Holds::NearEdge && filter_free(name) {
            assert!(picture != plain, "{backend}: {name} left the picture alone");
        }
    }
}

/// A rectangle under a perspective whose vanishing line it crosses, drawn
/// straight and through a layer of full opacity.
///
/// The part in front of the viewer crosses the target; the vertices behind
/// project to the far side. Bounded by all of them the layer came out
/// narrowed to where nothing is drawn, and with the layer left out where
/// nothing lands it would have gone altogether.
fn across_the_vanishing_line(left: f32, layered: bool) -> Recording {
    let mut canvas = ground();
    canvas.save();
    #[rustfmt::skip]
    let perspective = [
        1.0, 0.0, 0.0, -0.01,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    if layered {
        canvas.save_layer(Layer::opacity(1.0));
    }
    canvas.concat(Transform2D::from_column_major_4x4(&perspective));
    canvas
        .draw_rect(
            Rect::new(left, 10.0, 200.0, 60.0),
            &Paint::fill(Color::srgb(0.2, 0.3, 0.9, 1.0)).with_anti_alias(false),
        )
        .expect("a rect");
    if layered {
        canvas.restore();
    }
    canvas.restore();
    canvas.finish()
}

fn perspective<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let plain = render::<H>(ctx, &scene(None, None, Holds::Nothing));
    for left in [-300.0, 20.0, 50.0] {
        let direct = render::<H>(ctx, &across_the_vanishing_line(left, false));
        let layered = render::<H>(ctx, &across_the_vanishing_line(left, true));
        assert!(direct != plain, "{backend}: from {left} draws nothing");
        // Not pixel for pixel: through a layer the dither falls a level
        // differently here and there, and the edge pixels of a shape this
        // stretched come out partly covered in one and not the other. What
        // was lost was the shape, thousands of pixels of it.
        let lost = direct
            .chunks(4)
            .zip(layered.chunks(4))
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(a, b)| a.abs_diff(*b) > 8))
            .count();
        eprintln!("{backend}: from {left}, {lost} pixels apart through a layer");
        assert!(
            lost < 600,
            "{backend}: from {left}, {lost} pixels differ through a layer"
        );
    }
}

#[test]
fn a_layer_across_the_vanishing_line_keeps_its_content() {
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        perspective::<VulkanHal>(&mut ctx, "vulkan");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        perspective::<GlesHal>(&mut ctx, "gles");
    }
}

#[test]
fn a_layer_that_lands_nothing_is_left_out_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn a_layer_that_lands_nothing_is_left_out_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}
