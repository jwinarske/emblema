//! A backdrop filter whose region is off the target filters nothing (#595).
//!
//! A layer whose bounds leave nothing on its target is given the whole
//! target, so that a wrong bound loses no drawing. For a layer that filters
//! its backdrop the bounds are the region filtered, and a panel stated past
//! the edge of the frame filtered all of it.

use emblema_core::{
    Affine2, BlendMode, Canvas, Color, ColorFilter, Extent2D, ImageFilter, Layer, Paint, Recording,
    Rect, Transform2D, Vec2,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D::new(200, 152);

/// A panel past each edge, one touching the edge from outside, and one of
/// no area on the target.
fn off_target() -> [Rect; 6] {
    [
        Rect::new(300.0, 20.0, 380.0, 90.0),
        Rect::new(-90.0, 20.0, -10.0, 90.0),
        Rect::new(20.0, -90.0, 90.0, -10.0),
        Rect::new(20.0, 200.0, 90.0, 260.0),
        Rect::new(200.0, 0.0, 260.0, 152.0),
        Rect::new(50.0, 50.0, 50.0, 50.0),
    ]
}

const PANEL: fn() -> Rect = || Rect::new(60.0, 20.0, 140.0, 90.0);

/// Stripes, which a blur changes everywhere, then `then`.
fn striped(then: impl FnOnce(&mut Canvas)) -> Recording {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::srgb(0.1, 0.1, 0.1, 1.0));
    stripes(&mut canvas, Color::srgb(0.9, 0.5, 0.2, 1.0), 0.0);
    then(&mut canvas);
    canvas.finish()
}

fn stripes(canvas: &mut Canvas, color: Color, from: f32) {
    for column in 0..10 {
        let left = from + column as f32 * 20.0;
        canvas
            .draw_rect(
                Rect::new(left, 0.0, left + 10.0, 152.0),
                &Paint::fill(color),
            )
            .expect("a stripe");
    }
}

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

/// Whether two pictures are one. A level apart is: a capture ends the pass
/// and draws it again in another, and a Raspberry Pi 5 does not give every
/// pixel back exactly.
fn alike(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1)
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let blur = Layer::opacity(1.0).with_backdrop_blur(6.0);
    let plain = render::<H>(ctx, &striped(|_| {}));
    let mut same = |what: &str, recording: Recording, want: &[u8]| {
        assert!(
            alike(&render::<H>(ctx, &recording), want),
            "{backend}: {what} is not the picture it should be"
        );
    };
    for region in off_target() {
        same(
            &format!("a blur of {region:?}"),
            striped(|c| {
                c.save_layer_bounds(blur, region);
                c.restore();
            }),
            &plain,
        );
        same(
            &format!("a filter handed over, of {region:?}"),
            striped(|c| {
                c.save_layer_backdrop(Layer::opacity(1.0), Some(region), &ImageFilter::blur(6.0))
                    .expect("a backdrop");
                c.restore();
            }),
            &plain,
        );
        same(
            &format!("a blur with an id, of {region:?}"),
            striped(|c| {
                c.save_layer_bounds(blur.with_backdrop_id(7), region);
                c.restore();
            }),
            &plain,
        );
        // Modes that write where the layer is empty, and a filter that makes
        // something of nothing: the region is all the layer may write.
        for mode in [
            BlendMode::Clear,
            BlendMode::Src,
            BlendMode::SrcIn,
            BlendMode::DstIn,
            BlendMode::SrcOut,
            BlendMode::DstATop,
            BlendMode::Modulate,
            BlendMode::Xor,
        ] {
            for layer in [blur, blur.with_backdrop_id(7)] {
                same(
                    &format!("a blur in {mode:?} of {region:?}"),
                    striped(|c| {
                        c.save_layer_bounds(layer.with_blend(mode), region);
                        c.restore();
                    }),
                    &plain,
                );
            }
        }
        let lifted = blur.with_color_filter(ColorFilter::Matrix {
            columns: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            offset: [0.3, 0.0, 0.0, 0.3],
            form: Default::default(),
        });
        same(
            &format!("a blur under a color filter, of {region:?}"),
            striped(|c| {
                c.save_layer_bounds(lifted, region);
                c.restore();
            }),
            &plain,
        );
        // Nothing was captured there for a matrix to bring back.
        for by in [-240.0, -110.0, 45.0] {
            let moved = blur.with_matrix(Transform2D::from(Affine2::from_translation(Vec2::new(
                by, 0.0,
            ))));
            same(
                &format!("a blur of {region:?} moved by {by}"),
                striped(|c| {
                    c.save_layer_bounds(moved, region);
                    c.restore();
                }),
                &plain,
            );
        }
    }
    // Inside a layer that starts elsewhere, where the panel is on the frame
    // and off the layer.
    same(
        "a blur off the layer it is in",
        striped(|c| {
            c.save_layer_bounds(Layer::opacity(1.0), Rect::new(16.0, 16.0, 48.0, 48.0));
            c.save_layer_bounds(blur, Rect::new(100.0, 100.0, 180.0, 140.0));
            c.restore();
            c.restore();
        }),
        &plain,
    );

    // What is drawn in such a layer is not lost: it lands as it did in a
    // layer with no backdrop and the same bounds.
    let drawn = |layer: Layer| {
        striped(|c| {
            c.save_layer_bounds(layer, off_target()[0]);
            c.draw_rect(PANEL(), &Paint::fill(Color::srgb(0.2, 0.3, 0.9, 0.5)))
                .expect("a rect");
            c.restore();
        })
    };
    let want = render::<H>(ctx, &drawn(Layer::opacity(1.0)));
    assert!(want != plain, "{backend}: nothing was drawn");
    assert!(
        alike(&render::<H>(ctx, &drawn(blur)), &want),
        "{backend}: the drawing in the layer changed"
    );

    // An id's capture is made at its first layer, on the target or off it:
    // what is drawn after that one is not behind the second.
    let shared = |first: Rect| {
        striped(|c| {
            c.save_layer_bounds(blur.with_backdrop_id(7), first);
            c.restore();
            stripes(c, Color::srgb(0.1, 0.8, 0.9, 1.0), 10.0);
            c.save_layer_bounds(blur.with_backdrop_id(7), PANEL());
            c.restore();
        })
    };
    // A first layer inside the second's region leaves nothing of its own.
    let on = render::<H>(ctx, &shared(Rect::new(90.0, 40.0, 110.0, 60.0)));
    let off = render::<H>(ctx, &shared(off_target()[0]));
    assert!(
        alike(&off, &on),
        "{backend}: a later layer of the id has another backdrop"
    );

    // On the target it filters what it did.
    let panel = render::<H>(
        ctx,
        &striped(|c| {
            c.save_layer_bounds(blur, PANEL());
            c.restore();
        }),
    );
    let changed: Vec<usize> = panel
        .chunks(4)
        .zip(plain.chunks(4))
        .enumerate()
        .filter(|(_, (a, b))| !alike(a, b))
        .map(|(at, _)| at)
        .collect();
    assert!(changed.len() > 1000, "{backend}: the panel blurs nothing");
    assert!(
        changed
            .iter()
            .all(|at| (60..140).contains(&(at % 200)) && (20..90).contains(&(at / 200))),
        "{backend}: the panel blurs past its bounds"
    );

    // A panel past the frame's edge in a layer a matrix moves back onto it
    // is seen, and goes on being blurred.
    let moved_in = |panel: bool| {
        let mut canvas = Canvas::new(SIZE);
        canvas.clear(Color::srgb(0.1, 0.1, 0.1, 1.0));
        canvas.save_layer(Layer::opacity(1.0).with_matrix(Transform2D::from(
            Affine2::from_translation(Vec2::new(-200.0, 0.0)),
        )));
        stripes(&mut canvas, Color::srgb(0.9, 0.5, 0.2, 1.0), 200.0);
        if panel {
            canvas.save_layer_bounds(blur, Rect::new(260.0, 20.0, 340.0, 90.0));
            canvas.restore();
        }
        canvas.restore();
        canvas.finish()
    };
    let sharp = render::<H>(ctx, &moved_in(false));
    let blurred = render::<H>(ctx, &moved_in(true));
    let inside = (20..90)
        .flat_map(|y| (60..140).map(move |x| (y * 200 + x) * 4))
        .filter(|at| !alike(&sharp[*at..at + 4], &blurred[*at..at + 4]))
        .count();
    assert!(inside > 1000, "{backend}: a panel moved into view is sharp");
}

#[test]
fn a_backdrop_off_the_target_filters_nothing_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn a_backdrop_off_the_target_filters_nothing_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}
