//! An image clamped at its edges and read once has a shader of its own
//! (`plain_image` in solid.wgsl), and is the picture the shader for every
//! image gives.
//!
//! The two are compared by drawing each scene twice: clamped along both axes,
//! which is the first, and mirrored along one the scene keeps inside the
//! image, where mirroring changes nothing and is the second. The other axis
//! runs past the image at both ends, so that clamping it is compared too.
//! Read linearly and at the nearest texel.
//!
//! And a composited layer is drawn by the first, whatever it was made for:
//! at its own size it is read at the nearest texel, and after a blur or by a
//! matrix linearly.

use emblema_core::{
    Affine2, Canvas, Color, Extent2D, Layer, Paint, Rect, TileMode, Transform2D, Vec2,
};
use emblema_hal::{Hal, HalContext, MaterialVariant, PixelFormat, Sampling, TextureDescriptor};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const TARGET: Extent2D = Extent2D {
    width: 128,
    height: 96,
};
const IMAGE: Extent2D = Extent2D {
    width: 37,
    height: 23,
};

/// Colors with nothing to do with their neighbors', and alphas from none to
/// whole, premultiplied.
fn texels() -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    let mut out = Vec::new();
    for _ in 0..IMAGE.width * IMAGE.height {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let [r, g, b, a] = state.to_le_bytes();
        let times = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
        out.extend([times(r), times(g), times(b), a]);
    }
    out
}

struct Scene {
    name: &'static str,
    transform: Transform2D,
    source: Rect,
    paint: fn(Paint) -> Paint,
}

fn scenes() -> Vec<Scene> {
    let whole = Rect::new(0.0, 0.0, 1.0, 1.0);
    let still = Transform2D::from(Affine2::IDENTITY);
    let scene = |name, transform, source| Scene {
        name,
        transform,
        source,
        paint: |paint| paint,
    };
    #[rustfmt::skip]
    let leaning = Transform2D::from_column_major_4x4(&[
        1.0, 0.1, 0.0, 0.001,
        0.0, 0.9, 0.0, 0.002,
        0.0, 0.0, 1.0, 0.0,
        4.0, 3.0, 0.0, 1.0,
    ]);
    vec![
        scene("as it is", still, whole),
        scene(
            "between pixels",
            Affine2::from_translation(Vec2::new(0.3, 0.6)).into(),
            whole,
        ),
        scene(
            "larger",
            Affine2::from_scale(Vec2::new(1.7, 1.3)).into(),
            whole,
        ),
        scene(
            "smaller",
            Affine2::from_scale(Vec2::new(0.6, 0.4)).into(),
            whole,
        ),
        scene(
            "turned",
            (Affine2::from_translation(Vec2::new(20.0, -10.0)) * Affine2::from_angle(0.4)).into(),
            whole,
        ),
        scene("in perspective", leaning, whole),
        scene("a piece", still, Rect::new(0.2, 0.3, 0.7, 0.9)),
        scene("flipped", still, Rect::new(0.9, 0.8, 0.1, 0.2)),
        scene("under a texel", still, Rect::new(0.5, 0.5, 0.51, 0.51)),
        Scene {
            name: "tinted and faint",
            transform: still,
            source: whole,
            paint: |paint| {
                paint
                    .with_tint(Color::srgb(0.9, 0.4, 0.7, 0.8))
                    .with_opacity(0.6)
            },
        },
    ]
}

fn cases<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mut image = ctx
        .create_texture(&TextureDescriptor::sampled(IMAGE, PixelFormat::Rgba8Unorm))
        .expect("an image");
    ctx.record_write_texture(&mut image, &texels())
        .expect("its texels");
    // Where the image is, and where it is drawn: past it along x, then along y.
    let at = Rect::new(30.0, 25.0, 100.0, 70.0);
    let past = [
        (
            Rect::new(5.0, 26.0, 125.0, 69.0),
            [TileMode::Clamp, TileMode::Mirror],
        ),
        (
            Rect::new(31.0, 4.0, 99.0, 92.0),
            [TileMode::Mirror, TileMode::Clamp],
        ),
    ];
    for (scene, sampling) in scenes()
        .iter()
        .flat_map(|scene| [(scene, Sampling::Linear), (scene, Sampling::Nearest)])
    {
        for (shape, tile) in past {
            let mut draw = |tile: [TileMode; 2]| {
                let mut canvas = Canvas::new(TARGET);
                canvas.clear(Color::srgb(0.2, 0.5, 0.3, 1.0));
                canvas.concat(scene.transform);
                let paint = (scene.paint)(
                    Paint::image(0, at)
                        .with_source(scene.source)
                        .with_tile_modes(tile[0], tile[1])
                        .with_sampling(sampling)
                        .with_anti_alias(false),
                );
                canvas.draw_rect(shape, &paint).expect("the image");
                emblema_core::render_offscreen_into::<H>(
                    ctx,
                    &canvas.finish(),
                    &[&image],
                    PixelFormat::Rgba8Unorm,
                )
                .expect("the recording renders")
            };
            let plain = draw([TileMode::Clamp; 2]);
            let every = draw(tile);
            assert!(
                plain.chunks_exact(4).any(|pixel| pixel != &plain[..4]),
                "{backend}, {}: nothing was drawn",
                scene.name
            );
            let apart = plain.iter().zip(&every).map(|(a, b)| a.abs_diff(*b)).max();
            // A step of the filter's own rounding, across texels that differ
            // by the whole range.
            assert!(
                apart <= Some(2),
                "{backend}, {}, {sampling:?}, past the image along {}: {apart:?} levels apart",
                scene.name,
                if tile[0] == TileMode::Clamp { "x" } else { "y" },
            );
        }
    }
    ctx.destroy_texture(image);
}

#[test]
fn a_plain_image_is_the_picture_every_image_shader_gives_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("no Vulkan device; not run");
        return;
    };
    cases::<VulkanHal>(&mut ctx, "vulkan");
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

#[test]
fn a_plain_image_is_the_picture_every_image_shader_gives_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("no GLES device; not run");
        return;
    };
    cases::<GlesHal>(&mut ctx, "gles");
}

#[test]
fn every_composited_layer_is_a_plain_image() {
    let layers = [
        ("a fade", Layer::opacity(0.5)),
        ("a small blur", Layer::opacity(1.0).with_blur(2.0)),
        ("a wide blur", Layer::opacity(1.0).with_blur(20.0)),
        (
            "a backdrop blur",
            Layer::opacity(1.0).with_backdrop_blur(3.0),
        ),
    ];
    for (name, layer) in layers {
        let mut canvas = Canvas::new(TARGET);
        canvas.clear(Color::WHITE);
        let paint = Paint::fill(Color::srgb(0.2, 0.4, 0.6, 1.0));
        canvas
            .draw_rect(Rect::new(5.0, 5.0, 60.0, 60.0), &paint)
            .expect("under it");
        canvas.save_layer(layer);
        canvas
            .draw_rect(Rect::new(20.0, 20.0, 90.0, 70.0), &paint)
            .expect("in it");
        canvas.restore();
        let recording = canvas.finish();
        let root = recording.root();
        let images: Vec<_> = root
            .batch
            .draws()
            .iter()
            .map(|draw| draw.shader_variant().material)
            .filter(|kind| matches!(kind, MaterialVariant::Image | MaterialVariant::PlainImage))
            .collect();
        assert!(!images.is_empty(), "{name}: no layer was composited");
        assert!(
            images
                .iter()
                .all(|kind| *kind == MaterialVariant::PlainImage),
            "{name}: {images:?}"
        );
    }
}
