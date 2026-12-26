//! The 32-bit float formats, across both backends: what a target of one
//! holds, what an image of one samples back, and what a device that cannot
//! blend or filter them does instead.
//!
//! They hold data rather than color: values outside zero to one, negative
//! values and full single precision. So the assertions here are exact, on
//! the floats read back, where the eight-bit tests compare bytes within a
//! tolerance.

use emblema_hal::{
    Batch, BlendMode, Capability, Extent2D, Hal, HalContext, Material, PassDescriptor, PixelFormat,
    Sampling, TextureDescriptor, TileMode,
};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIZE: Extent2D = Extent2D {
    width: 8,
    height: 8,
};
const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

/// Values no eight-bit or half-float format holds exactly: one past one,
/// one negative, one with more mantissa than half's ten bits.
const DATA: [f32; 4] = [2.5, -1.25, 0.333_333_34, 1.0];

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

fn channels(format: PixelFormat) -> usize {
    match format {
        PixelFormat::R32Float => 1,
        _ => 4,
    }
}

/// Clip space to texture coordinates, scaled by `scale`: a half maps the
/// whole target onto the whole image.
fn across_the_target(scale: f32) -> [f32; 12] {
    [
        scale, 0.0, 0.0, 0.0, //
        0.0, -scale, 0.0, 0.0, //
        scale, scale, 1.0, 0.0,
    ]
}

/// One draw of `material` over the whole of a `format` target cleared to
/// `clear`, blended by `blend`, sampling `images`: the floats read back.
fn draw<H: Hal>(
    ctx: &mut H::Context,
    format: PixelFormat,
    clear: [f32; 4],
    material: Material,
    blend: BlendMode,
    images: &[&H::Texture],
) -> Vec<f32>
where
    H::Context: HalContext<Hal = H>,
{
    let mut batch = Batch::new();
    batch.push(&FULL, &QUAD, material, blend).expect("push");
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, format))
        .expect("target");
    ctx.submit_batch_textured(&mut target, &batch, PassDescriptor::clear(clear), images)
        .expect("submit");
    let pixels = ctx.read_texture(&mut target).expect("readback");
    ctx.destroy_texture(target);
    floats(&pixels)
}

/// Every texel of `got` is `want`'s first `n` channels.
fn assert_every_texel(got: &[f32], want: [f32; 4], n: usize, what: &str) {
    assert_eq!(got.len(), SIZE.area() as usize * n, "{what}: length");
    for (i, texel) in got.chunks_exact(n).enumerate() {
        assert_eq!(texel, &want[..n], "{what}: texel {i}");
    }
}

fn targets<H: Hal>(ctx: &H::Context) -> Vec<PixelFormat>
where
    H::Context: HalContext<Hal = H>,
{
    [PixelFormat::Rgba32Float, PixelFormat::R32Float]
        .into_iter()
        .filter(|f| {
            let render = ctx.capabilities().float32(*f).is_some_and(|s| s.render);
            if !render {
                eprintln!("skipping {f:?}: the device cannot render to it");
            }
            render
        })
        .collect()
}

/// A solid fill lands in a float target as the numbers it was given, out of
/// range and negative ones included, and reads back exactly.
fn holds_what_was_drawn<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    for format in targets::<H>(ctx) {
        let got = draw::<H>(
            ctx,
            format,
            [0.0; 4],
            Material::Solid(DATA),
            BlendMode::Src,
            &[],
        );
        assert_every_texel(
            &got,
            DATA,
            channels(format),
            &format!("{backend} {format:?}"),
        );
    }
}

#[test]
fn a_float32_target_holds_the_numbers_drawn_into_it_on_both_backends() {
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        holds_what_was_drawn::<VulkanHal>(&mut ctx, "vulkan");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        holds_what_was_drawn::<GlesHal>(&mut ctx, "gles");
    }
}

/// An image of one, written from the host, is sampled back as the same
/// numbers, into a float target that keeps them.
fn samples_back<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    if !ctx
        .capabilities()
        .float32(PixelFormat::Rgba32Float)
        .is_some_and(|s| s.render)
    {
        eprintln!("skipping {backend}: no Rgba32Float target to sample into");
        return;
    }
    for format in [PixelFormat::Rgba32Float, PixelFormat::R32Float] {
        let n = channels(format);
        let source_size = Extent2D::new(2, 2);
        let texels: Vec<u8> = (0..source_size.area())
            .flat_map(|_| DATA[..n].iter().flat_map(|v| v.to_le_bytes()))
            .collect();
        let mut source = ctx
            .create_texture(&TextureDescriptor::sampled(source_size, format))
            .expect("source");
        ctx.write_texture(&mut source, &texels).expect("upload");
        let got = draw::<H>(
            ctx,
            PixelFormat::Rgba32Float,
            [0.0; 4],
            Material::Image {
                to_local: across_the_target(0.5),
                slot: 0,
                alpha: 1.0,
                tile: [TileMode::Clamp; 2],
                sampling: Sampling::Nearest,
                source: [0.0, 0.0, 1.0, 1.0],
                tint: [1.0; 4],
            },
            BlendMode::Src,
            &[&source],
        );
        ctx.destroy_texture(source);
        // A one-channel image samples as (r, 0, 0, 1).
        let want = if n == 1 {
            [DATA[0], 0.0, 0.0, 1.0]
        } else {
            DATA
        };
        assert_every_texel(&got, want, 4, &format!("{backend} sampling {format:?}"));
    }
}

#[test]
fn a_float32_image_samples_back_the_numbers_written_on_both_backends() {
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        samples_back::<VulkanHal>(&mut ctx, "vulkan");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        samples_back::<GlesHal>(&mut ctx, "gles");
    }
}

/// Half-transparent red over white: blended where the device can, written
/// where it cannot, on both backends and both formats.
fn blends_or_writes<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    // A material's color is straight alpha; the target holds it premultiplied.
    let source = [0.5, 0.0, 0.0, 0.5];
    let premultiplied = [0.25, 0.0, 0.0, 0.5];
    for format in targets::<H>(ctx) {
        let blends = ctx.capabilities().float32(format).is_some_and(|s| s.blend);
        let got = draw::<H>(
            ctx,
            format,
            [1.0; 4],
            Material::Solid(source),
            BlendMode::SrcOver,
            &[],
        );
        // Premultiplied source-over, s + d * (1 - sa), or the source written.
        let want = if blends {
            [0.75, 0.5, 0.5, 1.0]
        } else {
            premultiplied
        };
        assert_every_texel(
            &got,
            want,
            channels(format),
            &format!("{backend} {format:?}, blend {blends}"),
        );
    }
}

#[test]
fn a_float32_target_blends_where_the_device_can_and_is_written_where_not() {
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        blends_or_writes::<VulkanHal>(&mut ctx, "vulkan");
    }
    if let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::Float32Blend) {
        assert!(!ctx.capabilities().rgba32_float.blend);
        blends_or_writes::<VulkanHal>(&mut ctx, "vulkan without blending");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        blends_or_writes::<GlesHal>(&mut ctx, "gles");
    }
    if let Ok(mut ctx) =
        GlesValidated::without(DisplayTarget::Surfaceless, Capability::Float32Blend)
    {
        assert!(!ctx.capabilities().rgba32_float.blend);
        blends_or_writes::<GlesHal>(&mut ctx, "gles without blending");
    }
}

/// A multiply and a screen over a known color: the mode's result whether or not
/// the device can blend the target, as the shader gives what the blend unit
/// can't add. Beside the draw the target keeps what it held.
fn blends_in_the_shader<H: Hal>(ctx: &mut H::Context, backend: &str, mesh: bool, mode: BlendMode)
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, LineCap, Paint, PointMode, Rect, Style};
    if !ctx.capabilities().rgba32_float.render {
        eprintln!("skipping {backend}: no Rgba32Float target");
        return;
    }
    // One sample: the GC7000UL's Vulkan driver leaves half of four unwritten in
    // such a target, whatever the mode, which is not what this asks about.
    let mut canvas = Canvas::new(Extent2D::new(16, 16))
        .with_samples(1)
        .with_advanced_blends_in_shader(true)
        .with_advanced_blend_factors(
            !ctx.capabilities()
                .writes_without_blending(PixelFormat::Rgba32Float),
        );
    canvas.clear(Color::srgb(0.8, 0.6, 0.4, 1.0));
    let gray = Color::srgb(0.5, 0.5, 0.5, 0.5);
    if mesh {
        // A round point over the first texel checked and not the second.
        let mut paint = Paint::stroke(gray, 16.0).with_blend(mode);
        if let Style::Stroke(stroke) = &mut paint.style {
            stroke.cap = LineCap::Round;
        }
        canvas
            .draw_points(PointMode::Points, &[glam::Vec2::new(0.0, 8.0)], &paint)
            .expect("point");
    } else {
        let paint = Paint::fill(gray).with_blend(mode);
        canvas
            .draw_rect(Rect::new(0.0, 0.0, 8.0, 16.0), &paint)
            .expect("rect");
    }
    let format = PixelFormat::Rgba32Float;
    let bytes = emblema_core::render_offscreen_into::<H>(ctx, &canvas.finish(), &[], format)
        .expect("drawn");
    let pixel = |x: usize| {
        let at = (8 * 16 + x) * 16;
        [0, 4, 8, 12]
            .map(|c| f32::from_ne_bytes(bytes[at + c..at + c + 4].try_into().expect("four bytes")))
    };
    let drawn = match mode {
        BlendMode::Screen => [0.85, 0.7, 0.55, 1.0],
        _ => [0.6, 0.45, 0.3, 1.0],
    };
    for (x, want) in [(3, drawn), (12, [0.8, 0.6, 0.4, 1.0])] {
        for (got, want) in pixel(x).into_iter().zip(want) {
            assert!(
                (got - want).abs() < 1e-3,
                "{backend}, {mode}, mesh {mesh}, at {x}: {:?}, not {want}",
                pixel(x)
            );
        }
    }
}

#[test]
fn a_mode_blended_in_the_shader_is_whole_on_a_target_that_cannot_blend() {
    for (mesh, mode) in [false, true]
        .into_iter()
        .flat_map(|mesh| [BlendMode::Multiply, BlendMode::Screen].map(|mode| (mesh, mode)))
    {
        if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
            blends_in_the_shader::<VulkanHal>(&mut ctx, "vulkan", mesh, mode);
        }
        if let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::Float32Blend) {
            blends_in_the_shader::<VulkanHal>(&mut ctx, "vulkan without blending", mesh, mode);
        }
        if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
            blends_in_the_shader::<GlesHal>(&mut ctx, "gles", mesh, mode);
        }
        if let Ok(mut ctx) =
            GlesValidated::without(DisplayTarget::Surfaceless, Capability::Float32Blend)
        {
            blends_in_the_shader::<GlesHal>(&mut ctx, "gles without blending", mesh, mode);
        }
    }
}

/// Two texels, 0 and 1, magnified across the target with a linear filter:
/// values between where the device filters the format, only the two where it
/// does not.
fn filters_or_not<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let caps = ctx.capabilities().clone();
    if !caps.rgba32_float.render {
        eprintln!("skipping {backend}: no Rgba32Float target");
        return;
    }
    let filters = caps.rgba32_float.filter;
    let source_size = Extent2D::new(2, 1);
    let texels: Vec<u8> = [[0.0f32; 4], [1.0; 4]]
        .iter()
        .flat_map(|t| t.iter().flat_map(|v| v.to_le_bytes()))
        .collect();
    let mut source = ctx
        .create_texture(&TextureDescriptor::sampled(
            source_size,
            PixelFormat::Rgba32Float,
        ))
        .expect("source");
    ctx.write_texture(&mut source, &texels).expect("upload");
    let got = draw::<H>(
        ctx,
        PixelFormat::Rgba32Float,
        [0.0; 4],
        Material::Image {
            to_local: across_the_target(0.5),
            slot: 0,
            alpha: 1.0,
            tile: [TileMode::Clamp; 2],
            sampling: Sampling::Linear,
            source: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
        },
        BlendMode::Src,
        &[&source],
    );
    ctx.destroy_texture(source);
    let between = got
        .chunks_exact(4)
        .filter(|t| t[0] > 0.0 && t[0] < 1.0)
        .count();
    if filters {
        assert!(between > 0, "{backend}: a linear filter gave only 0 and 1");
    } else {
        assert_eq!(between, 0, "{backend}: an unfilterable image was filtered");
    }
}

#[test]
fn a_float32_image_is_filtered_where_the_device_can_and_read_nearest_where_not() {
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        filters_or_not::<VulkanHal>(&mut ctx, "vulkan");
    }
    if let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::Float32Filter) {
        assert!(!ctx.capabilities().rgba32_float.filter);
        filters_or_not::<VulkanHal>(&mut ctx, "vulkan without filtering");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        filters_or_not::<GlesHal>(&mut ctx, "gles");
    }
    if let Ok(mut ctx) =
        GlesValidated::without(DisplayTarget::Surfaceless, Capability::Float32Filter)
    {
        assert!(!ctx.capabilities().rgba32_float.filter);
        filters_or_not::<GlesHal>(&mut ctx, "gles without filtering");
    }
}

/// A device that cannot render to one refuses the target by name, and still
/// samples an image of one.
#[test]
fn a_float32_target_the_device_cannot_draw_into_is_refused() {
    if let Ok(mut ctx) =
        Validated::without(DevicePreference::Auto, Capability::Float32RenderTargets)
    {
        let target = TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba32Float);
        let Err(e) = ctx.create_texture(&target) else {
            panic!("a float32 target was made where the device cannot draw into one");
        };
        assert!(e.to_string().contains("32-bit float"), "{e}");
        let image = ctx
            .create_texture(&TextureDescriptor::sampled(SIZE, PixelFormat::R32Float))
            .expect("sampling one is still allowed");
        ctx.destroy_texture(image);
    }
}
