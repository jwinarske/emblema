//! A texture copied into another on the device (#580), on both backends.
//!
//! What it is for is giving an image a mip chain after it was uploaded
//! without one, so what is checked is that the copy reads back as its source
//! and, drawn smaller, is the picture a texture written with a chain is.

use emblema_core::{Canvas, Color, Extent2D, Paint, Rect, Sampling};
use emblema_hal::{Hal, HalContext, PixelFormat, TextureDescriptor};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const IMAGE: Extent2D = Extent2D::new(96, 40);
const SIZE: Extent2D = Extent2D::new(128, 128);

/// Thin bright columns on a ramp that differs row by row: the columns are
/// what a read of the first level misses when drawn small, and the rows are
/// what a copy turned over would move.
fn texels() -> Vec<u8> {
    let mut texels = Vec::with_capacity((IMAGE.area() * 4) as usize);
    for y in 0..IMAGE.height {
        for x in 0..IMAGE.width {
            let column = if x % 8 == 0 { 255 } else { 0 };
            texels.extend_from_slice(&[column, (y * 6) as u8, (x * 2) as u8, 255]);
        }
    }
    texels
}

fn drawn<H: Hal>(ctx: &mut H::Context, texture: &H::Texture, across: f32) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    let down = across * IMAGE.height as f32 / IMAGE.width as f32;
    let at = Rect::new(8.0, 8.0, 8.0 + across, 8.0 + down);
    let mut canvas = Canvas::new(SIZE);
    canvas.clear(Color::linear(0.0, 0.0, 0.0, 1.0));
    canvas
        .draw_rect(
            at,
            &Paint::image(0, at)
                .with_sampling(Sampling::Mipmap)
                .with_anti_alias(false),
        )
        .expect("the image");
    emblema_core::render_offscreen_into::<H>(
        ctx,
        &canvas.finish(),
        &[texture],
        PixelFormat::Rgba8Unorm,
    )
    .expect("the recording renders")
}

fn check<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let format = PixelFormat::Rgba8Unorm;
    let texels = texels();
    let mut written = ctx
        .create_texture(&TextureDescriptor::mipmapped(IMAGE, format))
        .expect("a texture with a chain");
    ctx.write_texture(&mut written, &texels).expect("a write");

    // A source that can be drawn into and one that can only be sampled:
    // where a copy reads through a framebuffer, the first has its own.
    for (kind, source) in [
        ("offscreen", TextureDescriptor::offscreen(IMAGE, format)),
        ("sampled", TextureDescriptor::sampled(IMAGE, format)),
        ("mipmapped", TextureDescriptor::mipmapped(IMAGE, format)),
    ] {
        let mut source = ctx.create_texture(&source).expect("a source");
        ctx.write_texture(&mut source, &texels).expect("a write");
        let mut plain = ctx
            .create_texture(&TextureDescriptor::sampled(IMAGE, format))
            .expect("a target");
        let mut chained = ctx
            .create_texture(&TextureDescriptor::mipmapped(IMAGE, format))
            .expect("a target with a chain");
        ctx.copy_texture(&source, &mut plain).expect("a copy");
        ctx.record_copy_texture(&source, &mut chained)
            .expect("a recorded copy");
        ctx.finish_recorded().expect("it runs");

        for (name, texture) in [("plain", &mut plain), ("chained", &mut chained)] {
            assert!(
                ctx.read_texture(texture).expect("readback") == texels,
                "{backend}: a {name} copy of a {kind} source is not its source"
            );
        }
        assert!(
            ctx.read_texture(&mut source).expect("readback") == texels,
            "{backend}: a {kind} source is not as it was"
        );
        ctx.destroy_texture(source);

        // Full size, a size between two levels, and ones several levels down.
        for across in [96.0, 61.0, 48.0, 24.0, 12.0, 5.0] {
            let (copy, reference) = (
                drawn::<H>(ctx, &chained, across),
                drawn::<H>(ctx, &written, across),
            );
            assert!(
                copy == reference,
                "{backend}: {across} across, the copy of a {kind} source is not \
                 the texture written with a chain"
            );
            // And smaller than itself it is the chain that is read: a first
            // level read between the columns is black there.
            if across == 12.0 {
                let red = copy[((10 * SIZE.width + 12) * 4) as usize];
                assert!((24..=40).contains(&red), "{backend}: {red}");
                let unchained = drawn::<H>(ctx, &plain, across);
                assert!(unchained != copy, "{backend}: the chain changes nothing");
            }
        }
        ctx.destroy_texture(plain);
        ctx.destroy_texture(chained);
    }

    let source = ctx
        .create_texture(&TextureDescriptor::sampled(IMAGE, format))
        .expect("a source");
    for other in [
        TextureDescriptor::mipmapped(Extent2D::new(IMAGE.width, IMAGE.height + 1), format),
        TextureDescriptor::sampled(IMAGE, PixelFormat::Bgra8Unorm),
    ] {
        let mut other = ctx.create_texture(&other).expect("a texture");
        assert!(
            ctx.copy_texture(&source, &mut other).is_err(),
            "{backend}: a copy between textures that differ"
        );
        ctx.destroy_texture(other);
    }
    ctx.destroy_texture(source);
    ctx.destroy_texture(written);
}

#[test]
fn a_copy_on_the_device_is_its_source_and_takes_a_chain() {
    let mut ran = 0;
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        check::<VulkanHal>(&mut ctx, "vulkan");
        ran += 1;
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check::<GlesHal>(&mut ctx, "gles");
        ran += 1;
    }
    assert!(ran > 0, "no backend available");
}
