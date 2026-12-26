//! A layer whose bounds are wholly off its target writes nothing past them (#598).
//!
//! Such a layer is given the whole target, so that a wrong bound loses no
//! drawing. In a mode that writes where the source is empty, or under a
//! filter that makes something of nothing, that let it write the whole
//! target: a blurred shape past the edge of the frame, drawn with `Src`,
//! erased the frame.

use emblema_core::{
    BlendMode, Canvas, Color, ColorFilter, Extent2D, GradientStop, ImageFilter, Layer,
    MaskBlurStyle, Paint, Path, Recording, Rect, StrokeStyle, Style, Vec2,
};
use emblema_hal::{Hal, HalContext, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D::new(200, 100);

const DESTRUCTIVE: [BlendMode; 9] = [
    BlendMode::Clear,
    BlendMode::Src,
    BlendMode::SrcIn,
    BlendMode::DstIn,
    BlendMode::SrcOut,
    BlendMode::DstOut,
    BlendMode::DstATop,
    BlendMode::Xor,
    BlendMode::Modulate,
];

fn off_target() -> [Rect; 5] {
    [
        Rect::new(300.0, 20.0, 380.0, 90.0),
        Rect::new(-90.0, 20.0, -10.0, 90.0),
        Rect::new(20.0, -90.0, 90.0, -10.0),
        Rect::new(20.0, 150.0, 90.0, 260.0),
        Rect::new(200.0, 0.0, 260.0, 100.0),
    ]
}

fn on_ground(then: impl FnOnce(&mut Canvas)) -> Recording {
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::srgb(0.9, 0.85, 0.8, 1.0));
    then(&mut canvas);
    canvas.finish()
}

fn triangle(x: f32, y: f32) -> Path {
    let mut path = Path::builder();
    path.move_to(Vec2::new(x, y));
    path.line_to(Vec2::new(x + 14.0, y + 9.0));
    path.line_to(Vec2::new(x + 5.0, y + 13.0));
    path.close();
    path.build()
}

/// A rectangle's blur is evaluated and a path's is sampled, and the two
/// reach different distances.
enum Shape {
    Rect(Rect),
    Path(Path),
}

impl Shape {
    fn draw(&self, canvas: &mut Canvas, paint: &Paint) {
        match self {
            Self::Rect(rect) => canvas.draw_rect(*rect, paint),
            Self::Path(path) => canvas.draw_path(path, paint),
        }
        .expect("a shape");
    }
}

fn tint() -> Color {
    Color::srgb(0.5, 0.9, 0.7, 0.6)
}

/// Adds a color where there was none.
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

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

fn differing(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.chunks(4)
        .zip(b.chunks(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 1))
        .count()
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let plain = render::<H>(ctx, &on_ground(|_| {}));
    let mut wrong = Vec::new();
    let mut unchanged = |what: String, recording: Recording| {
        let pixels = differing(&render::<H>(ctx, &recording), &plain);
        if pixels > 0 {
            wrong.push(format!("{what}: {pixels} pixels"));
        }
    };

    for region in off_target() {
        for mode in DESTRUCTIVE {
            unchanged(
                format!("a layer of {region:?} in {mode:?}"),
                on_ground(|c| {
                    c.save_layer_bounds(Layer::opacity(0.5).with_blend(mode), region);
                    c.draw_rect(region, &Paint::fill(tint())).expect("a rect");
                    c.restore();
                }),
            );
        }
        unchanged(
            format!("a layer of {region:?} under a color filter"),
            on_ground(|c| {
                c.save_layer_bounds(Layer::opacity(1.0).with_color_filter(lift()), region);
                c.restore();
            }),
        );
        unchanged(
            format!("a layer of {region:?} filtered as a whole"),
            on_ground(|c| {
                c.save_layer_filtered(
                    Layer::opacity(1.0),
                    Some(region),
                    &ImageFilter::Color(lift()),
                )
                .expect("a filter");
                c.restore();
            }),
        );
    }

    // The shape a fuzzer found it with, blurred and past the frame's edge,
    // under a clip on the frame.
    let stops = [
        GradientStop::new(Color::srgb(1.0, 0.0, 0.0, 1.0), 0.0),
        GradientStop::new(Color::srgb(0.0, 0.0, 1.0, 1.0), 1.0),
    ];
    let varying = Paint::linear_gradient(
        Vec2::new(30.0, 120.0),
        Vec2::new(44.0, 133.0),
        stops.to_vec(),
    );
    for mode in DESTRUCTIVE.into_iter().chain([BlendMode::SrcOver]) {
        for style in [
            MaskBlurStyle::Normal,
            MaskBlurStyle::Solid,
            MaskBlurStyle::Outer,
            MaskBlurStyle::Inner,
        ] {
            for (fill, paint) in [
                ("one color", Paint::fill(tint())),
                ("a gradient", varying.clone()),
            ] {
                let paint = paint
                    .with_mask_blur(3.0)
                    .with_mask_blur_style(style)
                    .with_blend(mode);
                unchanged(
                    format!("a {style:?} blur of {fill} in {mode:?}"),
                    on_ground(|c| {
                        c.save();
                        c.clip_rect(Rect::new(130.0, 38.0, 147.0, 59.0))
                            .expect("a clip");
                        c.draw_path(&triangle(30.0, 120.0), &paint).expect("a path");
                        c.restore();
                    }),
                );
                // On the frame, and off the layer it is drawn in.
                unchanged(
                    format!("a {style:?} blur of {fill} in {mode:?}, off its layer"),
                    on_ground(|c| {
                        c.save_layer_bounds(
                            Layer::opacity(1.0),
                            Rect::new(72.0, 32.0, 170.0, 100.0),
                        );
                        c.draw_path(&triangle(10.0, 10.0), &paint).expect("a path");
                        c.restore();
                    }),
                );
            }
        }
        for filter in [ImageFilter::blur(3.0), ImageFilter::Color(lift())] {
            let paint = Paint::fill(tint())
                .with_image_filter(filter.clone())
                .with_blend(mode);
            unchanged(
                format!("a shape through {filter:?} in {mode:?}"),
                on_ground(|c| {
                    c.draw_path(&triangle(30.0, 120.0), &paint).expect("a path");
                }),
            );
        }
    }
    assert!(wrong.is_empty(), "{backend}: {}", wrong.join("\n"));

    // Drawn past the edge in a layer with no bounds, or with bounds that say
    // more than is drawn, as a line's do.
    let recolored = Layer::opacity(1.0).with_color_filter(lift());
    let mut nothing = |what: &str, recording: Recording| {
        assert_eq!(
            differing(&render::<H>(ctx, &recording), &plain),
            0,
            "{backend}: {what}"
        );
    };
    nothing(
        "a recolored layer with its drawing off the target",
        on_ground(|c| {
            c.save_layer(recolored);
            c.draw_rect(Rect::new(20.0, 105.0, 60.0, 135.0), &Paint::fill(tint()))
                .expect("a rect");
            c.restore();
        }),
    );
    nothing(
        "a recolored line off the target",
        on_ground(|c| {
            let mut line = Path::builder();
            line.move_to(Vec2::new(20.0, 107.0));
            line.line_to(Vec2::new(180.0, 107.0));
            let paint = Paint::stroke(tint(), 12.0).with_image_filter(ImageFilter::Color(lift()));
            c.draw_path(&line.build(), &paint).expect("a line");
        }),
    );

    // What reaches back onto the target from a shape just off it is drawn:
    // the halo of a blur, recolored, against the same through the paint's own
    // color filter, and a corner's miter.
    let swap = ColorFilter::Matrix {
        columns: [
            [0.0, 1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
        offset: [0.0; 4],
        form: Default::default(),
    };
    let mut corner = Path::builder();
    corner.move_to(Vec2::new(203.0, 5.0));
    corner.line_to(Vec2::new(260.0, 5.0));
    corner.line_to(Vec2::new(260.0, 95.0));
    corner.line_to(Vec2::new(203.0, 95.0));
    corner.close();
    for (what, shape) in [
        ("a path", Shape::Path(corner.build())),
        (
            "a rectangle",
            Shape::Rect(Rect::new(203.0, 5.0, 260.0, 95.0)),
        ),
        ("a triangle", Shape::Path(triangle(-18.0, 40.0))),
        (
            "a rectangle partly on",
            Shape::Rect(Rect::new(195.0, 5.0, 260.0, 95.0)),
        ),
    ] {
        for style in [MaskBlurStyle::Normal, MaskBlurStyle::Outer] {
            // A sampled blur in a layer of its own reads nothing past the
            // target's edge, and so has no halo here with any filter.
            if matches!((&shape, style), (Shape::Path(_), MaskBlurStyle::Outer)) {
                continue;
            }
            let soft = Paint::fill(tint())
                .with_mask_blur(6.0)
                .with_mask_blur_style(style);
            let mut draw = |paint: Paint| {
                render::<H>(
                    ctx,
                    &on_ground(|c| {
                        shape.draw(c, &paint);
                    }),
                )
            };
            let want = draw(soft.clone().with_color_filter(swap));
            let got = draw(soft.with_image_filter(ImageFilter::Color(swap)));
            assert!(differing(&want, &plain) > 50, "{backend}: {what}: no halo");
            // The edge of a halo is a level or two either way.
            let off = differing(&got, &want);
            assert!(
                off <= 8,
                "{backend}: {what}, {style:?}: {off} pixels differ"
            );
        }
    }
    for limit in [1.0, 4.0, f32::INFINITY] {
        let mut spike = Path::builder();
        spike.move_to(Vec2::new(262.0, 0.0));
        spike.line_to(Vec2::new(212.0, 50.0));
        spike.line_to(Vec2::new(262.0, 100.0));
        let spike = spike.build();
        let stroke = Paint::fill(tint()).with_style(Style::Stroke(
            StrokeStyle::new(20.0).with_miter_limit(limit),
        ));
        let mut draw = |paint: &Paint| {
            render::<H>(
                ctx,
                &on_ground(|c| {
                    c.draw_path(&spike, paint).expect("a corner");
                }),
            )
        };
        let want = draw(&stroke.clone().with_color_filter(swap));
        let got = draw(&stroke.with_image_filter(ImageFilter::Color(swap)));
        assert!(differing(&want, &plain) > 0, "{backend}: no miter");
        assert!(
            differing(&got, &want) <= 1,
            "{backend}: the miter of a corner with a limit of {limit} is cut off"
        );
    }

    // Nothing is taken from a layer that writes only what was drawn in it: a
    // bound that is wrong still loses no drawing.
    for mode in [BlendMode::SrcOver, BlendMode::Xor, BlendMode::DstOut] {
        let drawn = render::<H>(
            ctx,
            &on_ground(|c| {
                c.save_layer_bounds(Layer::opacity(1.0).with_blend(mode), off_target()[0]);
                c.draw_rect(Rect::new(20.0, 20.0, 60.0, 60.0), &Paint::fill(tint()))
                    .expect("a rect");
                c.restore();
            }),
        );
        assert_eq!(differing(&drawn, &plain), 1600, "{backend}: {mode:?}");
    }

    // A pixel of the region on the target is written, and no other.
    let corner = render::<H>(
        ctx,
        &on_ground(|c| {
            c.save_layer_bounds(
                Layer::opacity(1.0).with_blend(BlendMode::Src),
                Rect::new(199.0, 99.0, 260.0, 160.0),
            );
            c.restore();
        }),
    );
    assert_eq!(differing(&corner, &plain), 1, "{backend}: the corner");
}

#[test]
fn a_layer_off_the_target_writes_nothing_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
}

#[test]
fn a_layer_off_the_target_writes_nothing_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}
