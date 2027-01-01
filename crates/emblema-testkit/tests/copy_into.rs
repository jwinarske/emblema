//! A texture copied into a part of another (`HalContext::record_copy_into`),
//! on both backends, and pixels written there
//! (`VulkanContext::write_texture_region`): the part is the source, and the rest
//! is as it was.
//!
//! At large targets and at places on whole tiles of a tiling GPU, since what
//! such a driver may get wrong is which tiles it has to keep.

use emblema_core::Extent2D;
use emblema_hal::workarounds::{Setting, Workaround, Workarounds, ENVIRONMENT};
use emblema_hal::{Hal, HalContext, PixelFormat, TextureDescriptor};
use emblema_hal_gles::{DisplayTarget, GlesHal, Validated as GlesValidated};
use emblema_hal_vulkan::resource::VulkanTexture;
use emblema_hal_vulkan::{ContextConfig, Validated, VulkanContext, VulkanHal};

/// A texel for each place, none like its neighbors, and none a source shares
/// with a target.
fn texel(x: u32, y: u32, source: bool) -> [u8; 4] {
    let mixed = (x ^ (y << 3)).wrapping_mul(2_654_435_761);
    let low = u8::from(source);
    [
        (x as u8) & 0xfe | low,
        (y as u8) & 0xfe | low,
        (mixed >> 24) as u8 & 0xfe | low,
        255,
    ]
}

fn texels(extent: Extent2D, source: bool) -> Vec<u8> {
    (0..extent.height)
        .flat_map(|y| (0..extent.width).flat_map(move |x| texel(x, y, source)))
        .collect()
}

/// Puts `texels`, a part of this size, into a target from a place on.
type Put<C, T> = fn(&mut C, &[u8], Extent2D, &mut T, [u32; 2]);

fn copy<H: Hal>(
    ctx: &mut H::Context,
    texels: &[u8],
    part: Extent2D,
    target: &mut H::Texture,
    at: [u32; 2],
) where
    H::Context: HalContext<Hal = H>,
{
    let mut source = ctx
        .create_texture(&TextureDescriptor::offscreen(part, PixelFormat::Rgba8Unorm))
        .expect("a source");
    ctx.write_texture(&mut source, texels).expect("a write");
    ctx.record_copy_into(&source, target, at).expect("a copy");
    ctx.destroy_texture(source);
}

fn write(
    ctx: &mut VulkanContext,
    texels: &[u8],
    part: Extent2D,
    target: &mut VulkanTexture,
    at: [u32; 2],
) {
    ctx.write_texture_region(target, at, part, texels)
        .expect("a region");
}

fn check<H: Hal>(ctx: &mut H::Context, backend: &str, put: Put<H::Context, H::Texture>)
where
    H::Context: HalContext<Hal = H>,
{
    let format = PixelFormat::Rgba8Unorm;
    let mut wrong = Vec::new();
    for (w, h) in [
        (300, 200),
        (1280, 720),
        (1920, 1080),
        (1000, 1900),
        (2048, 2048),
    ] {
        let size = Extent2D::new(w, h);
        let mut target = ctx
            .create_texture(&TextureDescriptor::offscreen(size, format))
            .expect("a target");
        let before = texels(size, false);
        // On tiles of 32, 64 and 128, off them, and at the far corner.
        for (x, y, across, down) in [
            (64, 64, 64, 64),
            (32, 96, 128, 32),
            (64, 64, 128, 128),
            (320, 192, 320, 256),
            (192, 320, 64, 128),
            (128, 128, 256, 256),
            (13, 27, 128, 65),
            // Far into a large target: a driver that draws the copy as a pass
            // may take in the target as far as the copy's end and no more.
            (1728, 832, 128, 128),
            (1344, 832, 256, 192),
            (1088, 448, 128, 192),
            (704, 1600, 128, 192),
            (1727, 832, 129, 128),
            (704, 1599, 128, 193),
            (0, 831, 256, 193),
            (640, 1472, 320, 256),
            (w - 128, h - 128, 128, 128),
            (1856, 1856, 64, 64),
            (1920, 1920, 128, 1),
            (1984, 1984, 1, 64),
            (0, 1984, 2048, 64),
            (960, 1856, 40, 44),
            (0, 0, 128, 128),
            // One tile, and nothing before it for the driver to wipe.
            (0, 0, 64, 64),
        ] {
            let part = Extent2D::new(across, down);
            if !part.fits_in(size, [x, y]) {
                continue;
            }
            ctx.write_texture(&mut target, &before).expect("a write");
            put(ctx, &texels(part, true), part, &mut target, [x, y]);
            let after = ctx.read_texture(&mut target).expect("readback");
            let bad: Vec<_> = (0..h)
                .flat_map(|j| (0..w).map(move |i| (i, j)))
                .filter(|(i, j)| {
                    let within = (x..x + across).contains(i) && (y..y + down).contains(j);
                    let at = ((j * w + i) * 4) as usize;
                    let is = match within {
                        true => texel(i - x, j - y, true),
                        false => texel(*i, *j, false),
                    };
                    after[at..at + 4] != is
                })
                .collect();
            if let (Some(first), Some(last)) = (bad.first(), bad.last()) {
                wrong.push(format!(
                    "{across}x{down} at {x},{y} of {w}x{h}: {} pixels, {first:?} to {last:?}",
                    bad.len()
                ));
            }
        }
        // One that does not fit is refused, and nothing is written.
        let source = ctx
            .create_texture(&TextureDescriptor::offscreen(Extent2D::new(64, 64), format))
            .expect("a source");
        for at in [[w - 63, 0], [0, h - 63], [u32::MAX, 0]] {
            assert!(
                ctx.record_copy_into(&source, &mut target, at).is_err(),
                "{backend}: a copy to {at:?} of {w}x{h} was taken"
            );
        }
        ctx.destroy_texture(source);
        ctx.destroy_texture(target);
    }
    assert!(wrong.is_empty(), "{backend}:\n{}", wrong.join("\n"));
}

/// A context as the driver has it, and where that has copies whole, one that
/// splits those onto tiles.
fn vulkan_contexts() -> Vec<Validated> {
    let mut all = Vec::new();
    for workarounds in [
        Workarounds::default(),
        Workarounds::default().set(Workaround::SplitCopiesOntoTiles, Setting::On),
    ] {
        let splits = |ctx: &Validated| {
            ctx.workarounds()
                .iter()
                .any(|d| d.workaround == Workaround::SplitCopiesOntoTiles && d.active)
        };
        if all.iter().any(splits) {
            break;
        }
        match Validated::with_config(ContextConfig {
            workarounds,
            ..Default::default()
        }) {
            Ok(ctx) => all.push(ctx),
            Err(_) => println!("not run: no Vulkan device"),
        }
    }
    all
}

#[test]
fn a_part_is_replaced_and_the_rest_kept_on_vulkan() {
    for mut ctx in vulkan_contexts() {
        check::<VulkanHal>(&mut ctx, "vulkan", copy::<VulkanHal>);
    }
}

#[test]
fn a_region_written_keeps_the_rest_on_vulkan() {
    for mut ctx in vulkan_contexts() {
        check::<VulkanHal>(&mut ctx, "vulkan", write);
    }
}

/// The one copy that can't be split where the workaround is on: refused, with
/// the texture as it was.
#[test]
fn a_last_texel_on_a_tile_is_refused_under_the_workaround() {
    if std::env::var_os(ENVIRONMENT).is_some() {
        println!("not run: {ENVIRONMENT} is set");
        return;
    }
    let config = ContextConfig {
        workarounds: Workarounds::default().set(Workaround::SplitCopiesOntoTiles, Setting::On),
        ..Default::default()
    };
    let Ok(mut ctx) = Validated::with_config(config) else {
        println!("not run: no Vulkan device");
        return;
    };
    let size = Extent2D::new(1985, 1985);
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(size, PixelFormat::Rgba8Unorm))
        .expect("a target");
    let before = texels(size, false);
    ctx.write_texture(&mut target, &before).expect("a write");
    let one = Extent2D::new(1, 1);
    let refused = ctx.write_texture_region(&mut target, [1984, 1984], one, &[9; 4]);
    assert!(refused.is_err(), "{refused:?}");
    assert!(ctx.read_texture(&mut target).expect("readback") == before);
    // With the texel before it, it can be had.
    let two = Extent2D::new(2, 1);
    ctx.write_texture_region(&mut target, [1983, 1984], two, &[9; 8])
        .expect("two texels");
    let after = ctx.read_texture(&mut target).expect("readback");
    assert!(after[..after.len() - 8] == before[..before.len() - 8]);
    assert_eq!(after[after.len() - 8..], [9; 8]);
    ctx.destroy_texture(target);
}

#[test]
fn a_part_is_replaced_and_the_rest_kept_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        println!("not run: no GLES device");
        return;
    };
    check::<GlesHal>(&mut ctx, "gles", copy::<GlesHal>);
}
