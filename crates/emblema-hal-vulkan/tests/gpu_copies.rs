//! Copies into a part of a large texture through the `gpu` module: the part is
//! what was copied, and the rest is as it was.
//!
//! At places on whole tiles of a tiling GPU, with the workaround that splits
//! such a copy as the driver has it and on whatever the driver, so that the
//! pieces are looked at everywhere.

#![cfg(feature = "gpu")]

mod common;

use emblema_hal::workarounds::{Setting, Workaround, Workarounds};
use emblema_hal_vulkan::gpu::{
    PixelFormat, StorageMode, Texture, TextureDescriptor, TextureRegion,
};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, Validated};

fn contexts() -> Vec<Validated> {
    let mut all = Vec::new();
    let split = Workarounds::default().set(Workaround::SplitCopiesOntoTiles, Setting::On);
    for (device, workarounds) in [
        (DevicePreference::Auto, Workarounds::default()),
        (DevicePreference::Auto, split),
        (DevicePreference::Software, split),
    ] {
        match Validated::with_config(ContextConfig {
            device,
            workarounds,
            ..Default::default()
        }) {
            Ok(ctx) => all.push(ctx),
            Err(e) => common::unmade(device, e),
        }
    }
    all
}

/// Bytes unlike their neighbors', and no NaN in any format.
fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|i| 1 + ((i + seed).wrapping_mul(2_654_435_761) >> 20) as u8 % 0x3e)
        .collect()
}

/// `before` with `part`, `region`'s blocks, in its place.
fn with_part(texture: &Texture, before: &[u8], region: TextureRegion, part: &[u8]) -> Vec<u8> {
    let format = texture.descriptor().format;
    let (block, bytes) = (
        format.block_dimension(),
        format.bytes_per_block().expect("a size") as usize,
    );
    let (width, _) = texture.descriptor().level_extent(region.level);
    let row = width.div_ceil(block) as usize * bytes;
    let across = region.width.div_ceil(block) as usize * bytes;
    let (x, y) = (
        (region.x / block) as usize * bytes,
        (region.y / block) as usize,
    );
    let mut after = before.to_vec();
    for (line, pixels) in part.chunks_exact(across).enumerate() {
        let at = (y + line) * row + x;
        after[at..at + across].copy_from_slice(pixels);
    }
    after
}

/// Copies of whole tiles into a texture of `across` by `down` blocks, from a
/// buffer and from a texture; into the last of its `levels`.
fn check(format: PixelFormat, across: u32, down: u32, levels: u32) {
    for mut ctx in contexts() {
        let mut wrong = Vec::new();
        let block = format.block_dimension();
        let support = ctx.gpu_format_support(format);
        if !support.transfer || !support.sampled {
            println!("not run: {format:?} is not copied and sampled here");
            continue;
        }
        let desc = {
            let mut desc = TextureDescriptor::sampled(format, across * block, down * block);
            desc.mip_levels = levels;
            desc
        };
        let texture = ctx.gpu_create_texture(&desc).expect("a texture");
        let source = ctx.gpu_create_texture(&desc).expect("a source");
        let level = levels - 1;
        let (width, height) = desc.level_extent(level);
        let size = format.level_size(width, height).expect("a size") as usize;
        let (before, other) = (pattern(size, 0), pattern(size, 77));
        ctx.gpu_write_texture(&source, level, 0, &other)
            .expect("a write");
        let (blocks_x, blocks_y) = (width.div_ceil(block), height.div_ceil(block));
        // Far into the texture, on a tile that the hardware of a large one
        // draws with the one before it, and not at the first of the two. 64
        // across and 32 down are whole tiles of wide texels on both of the
        // Raspberry Pi's GPUs.
        let wide = format.bytes_per_block().expect("a size") > 8
            || format == PixelFormat::R8G8B8A8UnormSrgb;
        let (across, down) = (64, if wide { 32 } else { 64 });
        let x = (((blocks_x - 200) / across) | 1) * across;
        let y = (((blocks_y - 200) / down) | 1) * down;
        for (x, y, w, h) in [
            (x, y, across, down),
            (x, y, 2 * across, down),
            (x, y, across, 2 * down),
            // To both edges.
            (x, y, blocks_x - x, blocks_y - y),
            // Off a tile, and of no whole tiles.
            (x, y + 3, across, down - 3),
            (x, y, across - 4, down),
            (x - 3, y + 5, 45, 29),
            (x, y, 1, 1),
        ] {
            let region = TextureRegion {
                x: x * block,
                y: y * block,
                width: (w * block).min(width - x * block),
                height: (h * block).min(height - y * block),
                level,
                slice: 0,
            };
            let bytes = format
                .level_size(region.width, region.height)
                .expect("a size") as usize;
            let part = pattern(bytes, 1000);
            let mut staged = vec![0; 16];
            staged.extend(&part);
            let mut upload = ctx
                .gpu_create_buffer(StorageMode::HostVisible, staged.len() as u64)
                .expect("a buffer");
            ctx.gpu_write_buffer(&mut upload, 0, &staged)
                .expect("bytes");
            for from_buffer in [true, false] {
                ctx.gpu_write_texture(&texture, level, 0, &before)
                    .expect("a write");
                let mut encoder = ctx.gpu_begin().expect("an encoder");
                let want = if from_buffer {
                    ctx.gpu_copy_buffer_to_texture(&mut encoder, &upload, 16, &texture, region)
                        .expect("buffer to texture");
                    with_part(&texture, &before, region, &part)
                } else {
                    // From elsewhere in the source than it goes to.
                    let from = TextureRegion {
                        x: region.x - 3 * block,
                        y: region.y - 2 * block,
                        ..region
                    };
                    let (fits_x, fits_y) = (region.width % block, region.height % block);
                    assert_eq!((fits_x, fits_y), (0, 0), "whole blocks");
                    ctx.gpu_copy_texture_to_texture(&mut encoder, &source, from, &texture, region)
                        .expect("texture to texture");
                    let unit = format.bytes_per_block().expect("a size") as usize;
                    let row = blocks_x as usize * unit;
                    let (column, line) = ((x - 3) as usize * unit, (y - 2) as usize);
                    let across = (region.width / block) as usize * unit;
                    let part: Vec<u8> = (line..line + (region.height / block) as usize)
                        .flat_map(|line| {
                            let at = line * row + column;
                            other[at..at + across].to_vec()
                        })
                        .collect();
                    with_part(&texture, &before, region, &part)
                };
                ctx.gpu_submit(encoder).expect("a submission");
                let got = ctx.gpu_read_texture(&texture, level, 0).expect("readback");
                if got != want {
                    let bad = got.iter().zip(&want).filter(|(a, b)| a != b).count();
                    wrong.push(format!(
                        "{format:?} {region:?} from a buffer {from_buffer}: {bad} bytes"
                    ));
                }
            }
            ctx.gpu_destroy_buffer(upload);
        }
        ctx.gpu_destroy_texture(source);
        ctx.gpu_destroy_texture(texture);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

#[test]
fn a_copy_onto_whole_tiles_leaves_the_rest() {
    check(PixelFormat::R8G8B8A8Unorm, 1920, 1088, 1);
}

#[test]
fn a_copy_onto_whole_tiles_of_a_level_leaves_the_rest() {
    check(PixelFormat::R8G8B8A8Unorm, 2600, 2100, 2);
}

/// Whose tiles are half as high, between textures.
#[test]
fn a_copy_of_srgb_texels_leaves_the_rest() {
    check(PixelFormat::R8G8B8A8UnormSrgb, 1920, 1088, 1);
}

/// All of a compressed level, from within a larger one, of no power of two.
#[test]
fn a_level_copied_from_within_a_texture_is_what_was_there() {
    for mut ctx in contexts() {
        for format in [PixelFormat::Bc3RgbaUnorm, PixelFormat::Etc2Rgba8Unorm] {
            let support = ctx.gpu_format_support(format);
            if !support.transfer || !support.sampled {
                println!("not run: {format:?} is not copied and sampled here");
                continue;
            }
            let source = ctx
                .gpu_create_texture(&TextureDescriptor::sampled(format, 512, 512))
                .expect("a source");
            let target = ctx
                .gpu_create_texture(&TextureDescriptor::sampled(format, 192, 148))
                .expect("a target");
            let bytes = pattern(128 * 128 * 16, 5);
            ctx.gpu_write_texture(&source, 0, 0, &bytes)
                .expect("a write");
            let whole = TextureRegion::whole(&target, 0, 0);
            let from = TextureRegion {
                x: 64,
                y: 20,
                ..whole
            };
            let mut encoder = ctx.gpu_begin().expect("an encoder");
            ctx.gpu_copy_texture_to_texture(&mut encoder, &source, from, &target, whole)
                .expect("a copy");
            ctx.gpu_submit(encoder).expect("a submission");
            let want: Vec<u8> = (5..5 + 37)
                .flat_map(|row| &bytes[(row * 128 + 16) * 16..][..48 * 16])
                .copied()
                .collect();
            let got = ctx.gpu_read_texture(&target, 0, 0).expect("readback");
            assert!(got == want, "{format:?}");
            ctx.gpu_destroy_texture(source);
            ctx.gpu_destroy_texture(target);
        }
    }
}

#[test]
fn a_copy_of_single_bytes_leaves_the_rest() {
    check(PixelFormat::R8Unorm, 1920, 1088, 1);
}

#[test]
fn a_copy_of_stencil_leaves_the_rest() {
    check(PixelFormat::S8Uint, 1920, 1088, 1);
}

#[test]
fn a_copy_of_wide_texels_leaves_the_rest() {
    check(PixelFormat::R32G32B32A32Float, 832, 768, 1);
}

#[test]
fn a_copy_of_etc2_blocks_leaves_the_rest() {
    check(PixelFormat::Etc2Rgba8Unorm, 1024, 1024, 1);
}

#[test]
fn a_copy_of_bc3_blocks_leaves_the_rest() {
    check(PixelFormat::Bc3RgbaUnorm, 1024, 1024, 1);
}
