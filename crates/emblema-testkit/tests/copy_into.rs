//! A texture copied into a part of another (`HalContext::record_copy_into`),
//! on both backends: the part is the source, and the rest is as it was.
//!
//! At large targets and at places on whole tiles of a tiling GPU, since what
//! such a driver may get wrong is which tiles it has to keep.

use emblema_core::Extent2D;
use emblema_hal::workarounds::{Setting, Workaround, Workarounds, ENVIRONMENT};
use emblema_hal::{Hal, HalContext, PixelFormat, TextureDescriptor};
use emblema_hal_gles::{DisplayTarget, GlesHal, Validated as GlesValidated};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, Validated, VulkanHal};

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

fn check<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let format = PixelFormat::Rgba8Unorm;
    let mut wrong = Vec::new();
    let mut refused = 0;
    for (w, h) in [(300, 200), (1280, 720), (1920, 1080), (1000, 1900)] {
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
            (0, 0, 128, 128),
        ] {
            let part = Extent2D::new(across, down);
            if !part.fits_in(size, [x, y]) {
                continue;
            }
            ctx.write_texture(&mut target, &before).expect("a write");
            let mut source = ctx
                .create_texture(&TextureDescriptor::offscreen(part, format))
                .expect("a source");
            ctx.write_texture(&mut source, &texels(part, true))
                .expect("a write");
            // Onto a tile, a driver that gets it wrong refuses, and leaves
            // everything as it was (`Workaround::RefuseCopiesOntoTiles`).
            let copied = ctx.record_copy_into(&source, &mut target, [x, y]);
            if let Err(e) = &copied {
                let onto_a_tile = x % 8 == 0 && y % 8 == 0 && (x, y) != (0, 0);
                assert!(onto_a_tile, "{backend}: {across}x{down} at {x},{y}: {e}");
                refused += 1;
            }
            let after = ctx.read_texture(&mut target).expect("readback");
            ctx.destroy_texture(source);
            let bad: Vec<_> = (0..h)
                .flat_map(|j| (0..w).map(move |i| (i, j)))
                .filter(|(i, j)| {
                    let within =
                        copied.is_ok() && (x..x + across).contains(i) && (y..y + down).contains(j);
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
    println!("{backend}: {refused} refused");
    assert!(wrong.is_empty(), "{backend}:\n{}", wrong.join("\n"));
}

#[test]
fn a_part_is_replaced_and_the_rest_kept_on_vulkan() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        println!("not run: no Vulkan device");
        return;
    };
    check::<VulkanHal>(&mut ctx, "vulkan");
}

/// Whatever the driver: with the workaround on, a copy onto a tile is refused
/// and any other taken.
#[test]
fn a_copy_onto_a_tile_is_refused_under_the_workaround() {
    if std::env::var_os(ENVIRONMENT).is_some() {
        println!("not run: {ENVIRONMENT} is set");
        return;
    }
    let config = ContextConfig {
        workarounds: Workarounds::default().set(Workaround::RefuseCopiesOntoTiles, Setting::On),
        ..Default::default()
    };
    let Ok(mut ctx) = Validated::with_config(config) else {
        println!("not run: no Vulkan device");
        return;
    };
    let mut texture = |side| {
        let size = Extent2D::new(side, side);
        let texture = TextureDescriptor::offscreen(size, PixelFormat::Rgba8Unorm);
        let mut texture = ctx.create_texture(&texture).expect("a texture");
        ctx.write_texture(&mut texture, &vec![0; (side * side * 4) as usize])
            .expect("a write");
        texture
    };
    let (source, mut target) = (texture(32), texture(256));
    for (at, taken) in [
        ([0, 0], true),
        ([64, 63], true),
        ([63, 64], true),
        ([64, 64], false),
        ([0, 64], false),
        ([72, 8], false),
    ] {
        let copied = ctx.record_copy_into(&source, &mut target, at);
        assert_eq!(copied.is_ok(), taken, "{at:?}: {copied:?}");
    }
    ctx.read_texture(&mut target).expect("readback");
    ctx.destroy_texture(source);
    ctx.destroy_texture(target);
}

#[test]
fn a_part_is_replaced_and_the_rest_kept_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        println!("not run: no GLES device");
        return;
    };
    check::<GlesHal>(&mut ctx, "gles");
}
