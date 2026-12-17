//! The `gpu` module against whatever drivers this machine has: buffers and
//! textures made, written, read back and released, and every wrong number
//! refused before it reaches the driver. Each context is validated, so a
//! call the layer objects to fails the test that made it.

#![cfg(feature = "gpu")]

mod common;

use emblema_hal::Error;
use emblema_hal_vulkan::gpu::{PixelFormat, StorageMode, TextureDescriptor, TextureType};
use emblema_hal_vulkan::{ApiVersion, ContextConfig, DevicePreference, Validated};

/// A validated context on each device here at each API version, or nothing
/// where there is no Vulkan. The versions matter: a 1.0 device takes a
/// different path through the queries this module makes.
fn contexts() -> Vec<Validated> {
    let mut all = Vec::new();
    for device in [DevicePreference::Auto, DevicePreference::Software] {
        for cap in [None, Some(ApiVersion::V1_0)] {
            match Validated::with_config(ContextConfig {
                device,
                max_api_version: cap,
                ..Default::default()
            }) {
                Ok(ctx) => all.push(common::with_a_texture_made(ctx)),
                Err(e) => common::unmade(device, e),
            }
        }
    }
    all
}

/// Bytes that differ from one position to the next and from one `seed` to
/// another, so a copy that lands in the wrong place is seen.
fn pattern(len: u64, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

#[test]
fn a_host_visible_buffer_holds_what_is_written() {
    for mut ctx in contexts() {
        let before = ctx.memory_used();
        let mut buffer = ctx
            .gpu_create_buffer(StorageMode::HostVisible, 1000)
            .expect("a buffer");
        assert_eq!(buffer.size(), 1000);
        let bytes = pattern(300, 7);
        ctx.gpu_write_buffer(&mut buffer, 700, &bytes)
            .expect("a write to the end");
        ctx.gpu_write_buffer(&mut buffer, 0, &bytes)
            .expect("a write at the start");
        assert_eq!(ctx.gpu_read_buffer(&buffer, 700, 300).unwrap(), bytes);
        assert_eq!(ctx.gpu_read_buffer(&buffer, 0, 300).unwrap(), bytes);
        // An empty write at the very end is in range.
        ctx.gpu_write_buffer(&mut buffer, 1000, &[])
            .expect("nothing, at the end");
        ctx.gpu_destroy_buffer(buffer);
        assert_eq!(
            ctx.memory_used(),
            before,
            "a destroyed buffer's memory is still counted"
        );
    }
}

#[test]
fn a_buffer_range_outside_the_buffer_is_refused() {
    for mut ctx in contexts() {
        assert!(matches!(
            ctx.gpu_create_buffer(StorageMode::HostVisible, 0),
            Err(Error::Unsupported(_))
        ));
        let mut buffer = ctx.gpu_create_buffer(StorageMode::HostVisible, 64).unwrap();
        for (offset, len) in [(60, 5), (64, 1), (65, 0), (u64::MAX, 2)] {
            assert!(
                matches!(
                    ctx.gpu_write_buffer(&mut buffer, offset, &vec![0; len]),
                    Err(Error::LimitExceeded { limit: 64, .. })
                ),
                "a write of {len} at {offset}"
            );
        }
        assert!(matches!(
            ctx.gpu_read_buffer(&buffer, 1, u64::MAX),
            Err(Error::LimitExceeded { .. })
        ));
        assert!(buffer.contains(0, 64) && !buffer.contains(1, 64));
        ctx.gpu_destroy_buffer(buffer);

        // A private buffer is the device's: there is nothing mapped to
        // write through.
        let mut private = ctx
            .gpu_create_buffer(StorageMode::DevicePrivate, 64)
            .unwrap();
        assert!(matches!(
            ctx.gpu_write_buffer(&mut private, 0, &[1, 2, 3]),
            Err(Error::Unsupported(_))
        ));
        ctx.gpu_destroy_buffer(private);
    }
}

#[test]
fn each_level_and_slice_of_a_texture_holds_its_own_bytes() {
    for mut ctx in contexts() {
        let before = ctx.memory_used();
        for (ty, layers, slices) in [
            (TextureType::Texture2D, 1, 1),
            (TextureType::Texture2D, 3, 3),
            (TextureType::Cube, 1, 6),
        ] {
            let desc = {
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 16, 16);
                d.ty = ty;
                d.layers = layers;
                d.mip_levels = 4;
                d
            };
            let texture = ctx.gpu_create_texture(&desc).expect("a texture");
            assert_eq!(texture.descriptor().slice_count(), slices);
            // Every one written before any is read, so a write that
            // disturbed another level or slice shows.
            for level in 0..4 {
                for slice in 0..slices {
                    let (w, h) = desc.level_extent(level);
                    let bytes = pattern(u64::from(w * h * 4), (level * 16 + slice) as u8);
                    ctx.gpu_write_texture(&texture, level, slice, &bytes)
                        .unwrap_or_else(|e| panic!("{ty:?} level {level} slice {slice}: {e}"));
                }
            }
            for level in 0..4 {
                for slice in 0..slices {
                    let (w, h) = desc.level_extent(level);
                    let bytes = pattern(u64::from(w * h * 4), (level * 16 + slice) as u8);
                    assert_eq!(
                        ctx.gpu_read_texture(&texture, level, slice).unwrap(),
                        bytes,
                        "{ty:?} level {level} slice {slice}"
                    );
                }
            }
            ctx.gpu_destroy_texture(texture);
        }
        assert_eq!(ctx.memory_used(), before);
    }
}

/// Every uncompressed color format the device samples holds its bytes
/// exactly, float and narrow ones included, and a compressed one holds its
/// blocks. A format the device cannot sample is refused by name, not made.
#[test]
fn every_format_the_device_samples_round_trips() {
    for mut ctx in contexts() {
        let name = ctx.capabilities().device_name.clone();
        let mut made = 0;
        for format in PixelFormat::ALL {
            if format.is_depth_stencil() {
                continue;
            }
            let desc = TextureDescriptor::sampled(format, 8, 8);
            let support = ctx.gpu_format_support(format);
            if !support.sampled {
                assert!(
                    matches!(ctx.gpu_create_texture(&desc), Err(Error::Unsupported(_))),
                    "{name}: {format:?} is not sampled here and was made anyway"
                );
                continue;
            }
            let texture = ctx
                .gpu_create_texture(&desc)
                .unwrap_or_else(|e| panic!("{name}: {format:?}: {e}"));
            let bytes = pattern(format.level_size(8, 8).unwrap(), 3);
            ctx.gpu_write_texture(&texture, 0, 0, &bytes)
                .unwrap_or_else(|e| panic!("{name}: writing {format:?}: {e}"));
            assert_eq!(
                ctx.gpu_read_texture(&texture, 0, 0).unwrap(),
                bytes,
                "{name}: {format:?}"
            );
            ctx.gpu_destroy_texture(texture);
            made += 1;
        }
        // The formats Vulkan requires every device to sample.
        assert!(made >= 6, "{name} sampled only {made} formats");
        assert!(
            ctx.gpu_format_support(PixelFormat::R8G8B8A8Unorm)
                .color_target
        );
    }
}

#[test]
fn a_texture_copy_outside_the_texture_is_refused() {
    for mut ctx in contexts() {
        let desc = {
            let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 4, 4);
            d.mip_levels = 2;
            d
        };
        let texture = ctx.gpu_create_texture(&desc).unwrap();
        // Nothing written yet: there is nothing defined to read.
        assert!(matches!(
            ctx.gpu_read_texture(&texture, 0, 0),
            Err(Error::Unsupported(_))
        ));
        let level0 = vec![0u8; 64];
        // One byte short, one over, a level's worth for the wrong level.
        for bytes in [&level0[..63], &[0u8; 65][..], &level0[..16]] {
            assert!(matches!(
                ctx.gpu_write_texture(&texture, 0, 0, bytes),
                Err(Error::LimitExceeded { limit: 64, .. })
            ));
        }
        assert!(matches!(
            ctx.gpu_write_texture(&texture, 2, 0, &level0[..4]),
            Err(Error::LimitExceeded { limit: 1, .. })
        ));
        assert!(matches!(
            ctx.gpu_write_texture(&texture, 0, 1, &level0),
            Err(Error::LimitExceeded { limit: 0, .. })
        ));
        ctx.gpu_write_texture(&texture, 1, 0, &level0[..16])
            .expect("level 1");
        ctx.gpu_destroy_texture(texture);

        let too_wide = TextureDescriptor::sampled(
            PixelFormat::R8G8B8A8Unorm,
            ctx.capabilities().max_texture_size + 1,
            1,
        );
        assert!(matches!(
            ctx.gpu_create_texture(&too_wide),
            Err(Error::LimitExceeded { .. })
        ));
        // A rule about the descriptor's own numbers, refused the same way.
        let no_levels = {
            let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 4, 4);
            d.mip_levels = 0;
            d
        };
        assert!(ctx.gpu_create_texture(&no_levels).is_err());
    }
}

/// The attachments a 3D pass needs can be made: a multisampled color
/// target, and depth and stencil in whichever of the two combined formats
/// the device has, as Vulkan requires one of them. A transient one is given
/// lazily allocated memory exactly where the device reports that it has
/// some, and holds nothing that can be copied.
#[test]
fn attachments_are_made_and_transient_ones_are_lazy_where_they_can_be() {
    for mut ctx in contexts() {
        let name = ctx.capabilities().device_name.clone();
        let lazy = ctx.capabilities().gpu.lazily_allocated_memory;
        let before = ctx.memory_used();
        let attachment = |format, storage, samples| {
            let mut d = TextureDescriptor::sampled(format, 64, 64);
            d.storage = storage;
            d.sample_count = samples;
            d.ty = if samples == 4 {
                TextureType::Texture2DMultisample
            } else {
                TextureType::Texture2D
            };
            d.render_target = true;
            d.shader_read = false;
            d
        };

        let depth_format = [PixelFormat::D24UnormS8Uint, PixelFormat::D32FloatS8Uint]
            .into_iter()
            .find(|f| ctx.gpu_format_support(*f).depth_stencil_target)
            .unwrap_or_else(|| panic!("{name} has neither combined depth and stencil format"));

        let four = ctx.capabilities().sample_counts.supports(4);
        for samples in if four { vec![1, 4] } else { vec![1] } {
            for format in [PixelFormat::R8G8B8A8Unorm, depth_format] {
                let kept = ctx
                    .gpu_create_texture(&attachment(format, StorageMode::DevicePrivate, samples))
                    .unwrap_or_else(|e| panic!("{name}: {format:?} x{samples}: {e}"));
                assert!(!kept.is_lazily_allocated());
                ctx.gpu_destroy_texture(kept);

                let transient = ctx
                    .gpu_create_texture(&attachment(format, StorageMode::DeviceTransient, samples))
                    .unwrap_or_else(|e| panic!("{name}: transient {format:?} x{samples}: {e}"));
                // Where the device has such memory, a driver may still
                // offer no lazy type this image fits; where it has none,
                // nothing can be lazy.
                assert!(lazy || !transient.is_lazily_allocated(), "{name}");
                assert!(matches!(
                    ctx.gpu_read_texture(&transient, 0, 0),
                    Err(Error::Unsupported(_))
                ));
                ctx.gpu_destroy_texture(transient);
            }
        }
        assert_eq!(ctx.memory_used(), before, "{name}");
    }
}

/// Below 1.3 the two HDR ASTC formats are unsupported, whatever the driver
/// says of them, and a texture in one is refused: they need an extension
/// that is not enabled. Adreno 640 at 1.1 says it samples them, and the
/// layer reported the texture that was then made; Mesa's `pvr` at 1.2 had
/// the layer report the question itself. At 1.3 they are the device's to
/// answer for, and the round trip above makes whatever it says it samples.
#[test]
fn the_hdr_astc_formats_are_unsupported_below_1_3() {
    for mut ctx in contexts() {
        let name = ctx.capabilities().device_name.clone();
        let version = ctx.api_version();
        for format in [PixelFormat::Astc4x4Hdr, PixelFormat::Astc8x8Hdr] {
            let support = ctx.gpu_format_support(format);
            if version >= ApiVersion::V1_3 {
                eprintln!(
                    "{name} at {version}: {format:?} sampled: {}",
                    support.sampled
                );
                continue;
            }
            assert_eq!(
                support,
                emblema_hal_vulkan::gpu::FormatSupport::default(),
                "{name} at {version}: {format:?}"
            );
            assert!(
                matches!(
                    ctx.gpu_create_texture(&TextureDescriptor::sampled(format, 8, 8)),
                    Err(Error::Unsupported(_))
                ),
                "{name} at {version}: {format:?} was made"
            );
        }
    }
}
