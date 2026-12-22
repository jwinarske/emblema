//! The blocks device memory is taken in.
//!
//! What a context holds after its first texture is the size of a block, not
//! of the texture: the measure here is what was taken from the driver. A
//! version of the allocator dropped the sizes it was given and made 256 MiB
//! and 64 MiB blocks whatever was asked for, which nothing noticed until a
//! driver charged for every page of them.

mod common;

use emblema_hal::{Extent2D, MemoryBlocks, PixelFormat, TextureDescriptor};
use emblema_hal_vulkan::{ApiVersion, ContextConfig, DevicePreference, VulkanContext};

const MIB: u64 = 1 << 20;

fn context(blocks: Option<MemoryBlocks>) -> Option<VulkanContext> {
    let config = ContextConfig {
        validation: true,
        ..Default::default()
    };
    let made = match blocks {
        Some(blocks) => VulkanContext::with_memory(config, blocks),
        None => VulkanContext::with_config(config),
    };
    match made {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            None
        }
    }
}

/// A texture made and written: one device allocation, one host one.
fn reserved_after_a_write(ctx: &mut VulkanContext) -> u64 {
    assert_eq!(ctx.memory_reserved(), 0, "nothing is taken ahead of use");
    let mut tex = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(64, 64),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    ctx.write_texture(&mut tex, &[0x7f; 64 * 64 * 4])
        .expect("write");
    let reserved = ctx.memory_reserved();
    assert_eq!(
        ctx.read_texture(&mut tex).expect("readback"),
        vec![0x7f; 64 * 64 * 4]
    );
    ctx.destroy_texture(tex);
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "validation errors: {errors:?}");
    reserved
}

#[test]
fn a_context_takes_memory_in_the_blocks_it_was_given() {
    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 16 * MIB,
        host: 4 * MIB,
    })) else {
        return;
    };
    let reserved = reserved_after_a_write(&mut ctx);
    // A device where every memory type is host-visible takes both from host
    // blocks; either way nothing near the 320 MiB that blocks of 256 and
    // 64 MiB came to.
    assert!(
        (4 * MIB..=20 * MIB).contains(&reserved),
        "{} MiB reserved",
        reserved / MIB
    );
}

/// The default, and that a context made without sizes takes blocks of it.
#[test]
fn the_default_blocks_are_32_mib() {
    assert_eq!(
        MemoryBlocks::default(),
        MemoryBlocks {
            device: 32 * MIB,
            host: 32 * MIB
        }
    );
    let Some(mut ctx) = context(None) else {
        return;
    };
    let reserved = reserved_after_a_write(&mut ctx);
    assert!(
        (32 * MIB..=64 * MIB).contains(&reserved),
        "{} MiB reserved",
        reserved / MIB
    );
}

#[test]
fn a_block_size_out_of_range_is_held_to_it() {
    let Some(mut ctx) = context(Some(MemoryBlocks { device: 1, host: 1 })) else {
        return;
    };
    let reserved = reserved_after_a_write(&mut ctx);
    assert!(
        (4 * MIB..=8 * MIB).contains(&reserved),
        "{} MiB reserved",
        reserved / MIB
    );
}

/// A texture larger than a host block and smaller than a device one is placed
/// in a device block, whatever kinds of memory the device has. With one kind,
/// all of it mapped by the host, the allocator sizes every block as a host
/// one, and the texture had an allocation of its own: 8 MiB reserved here,
/// and on a board a frame that waited for it.
#[test]
fn a_texture_is_placed_in_a_device_block_on_any_device() {
    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 32 * MIB,
        host: 4 * MIB,
    })) else {
        return;
    };
    let tex = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(2048, 1024),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    assert_eq!(ctx.memory_reserved() / MIB, 32);
    ctx.destroy_texture(tex);
}

/// Two textures just over half a block each: a block apiece, nearly half of
/// each empty, before they were given memory of their own (fl-engine's ICS
/// homescreen held a gigabyte more than Impeller for it). A texture under half
/// a block still shares one.
#[test]
fn a_texture_over_half_a_block_is_given_memory_of_its_own() {
    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 16 * MIB,
        host: 16 * MIB,
    })) else {
        return;
    };
    let large = TextureDescriptor::offscreen(Extent2D::new(2048, 1100), PixelFormat::Rgba8Unorm);
    let small = TextureDescriptor::offscreen(Extent2D::new(1024, 1024), PixelFormat::Rgba8Unorm);
    let mut textures = Vec::new();
    for _ in 0..2 {
        textures.push(ctx.create_texture(&large).expect("large"));
    }
    assert_eq!(ctx.dedicated_allocations(), 2);
    let used = ctx.memory_used().device;
    assert!(used > 16 * MIB, "two textures over half of 16 MiB: {used}");
    // What the two need, where two blocks were 32 MiB.
    assert_eq!(ctx.memory_reserved(), used);
    textures.push(ctx.create_texture(&small).expect("small"));
    assert_eq!(ctx.dedicated_allocations(), 2);
    assert_eq!(ctx.memory_reserved(), used + 16 * MIB);
    for texture in textures {
        ctx.destroy_texture(texture);
    }
    assert_eq!(ctx.dedicated_allocations(), 0);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// The most ever reserved outlives what reserved it: a second block made for
/// a texture and given back when the texture goes.
#[test]
fn the_most_reserved_is_kept_after_a_block_is_given_back() {
    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 16 * MIB,
        host: 16 * MIB,
    })) else {
        return;
    };
    assert_eq!(ctx.memory_reserved_peak(), 0);
    // 6.25 MiB each: two to a block, so five take three blocks.
    let desc = TextureDescriptor::offscreen(Extent2D::new(1280, 1280), PixelFormat::Rgba8Unorm);
    let textures: Vec<_> = (0..5)
        .map(|_| ctx.create_texture(&desc).expect("texture"))
        .collect();
    let most = ctx.memory_reserved();
    assert_eq!(ctx.memory_reserved_peak(), most);
    for texture in textures {
        ctx.destroy_texture(texture);
    }
    assert!(
        ctx.memory_reserved() < most,
        "blocks are given back: {} of {most}",
        ctx.memory_reserved()
    );
    assert_eq!(ctx.memory_reserved_peak(), most);
}

/// Blocks asked for below the allocator's least are made at 4 MiB, and an image
/// is measured against that: 1.4 MiB fits in half of one.
#[test]
fn an_image_is_measured_against_the_block_the_allocator_makes() {
    let Some(mut ctx) = context(Some(MemoryBlocks { device: 1, host: 1 })) else {
        return;
    };
    let texture = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(600, 600),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    assert_eq!(ctx.dedicated_allocations(), 0);
    ctx.destroy_texture(texture);
}

/// What is in use and the most that has been, by kind: a texture is the
/// device's, the staging its write goes through the host's, and a peak
/// outlasts what made it. The staging is kept for the next write, and is
/// counted while it is.
#[test]
fn what_is_in_use_and_its_peak_are_counted_by_kind() {
    let Some(mut ctx) = context(None) else {
        return;
    };
    // A context holds something of its own by now on some paths; what a
    // texture adds is what is measured.
    let before = ctx.memory_used();
    let mut tex = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(256, 256),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    let held = ctx.memory_used();
    let texture = held.device - before.device;
    assert!(texture >= 256 * 256 * 4, "{texture} bytes for the texture");
    assert_eq!(held.host, before.host, "a texture is not the host's");

    ctx.write_texture(&mut tex, &vec![0x7f; 256 * 256 * 4])
        .expect("write");
    // The staging is kept when the write returns, for the next of its size.
    let kept = ctx.kept_upload_bytes();
    assert_eq!(kept, 256 * 256 * 4);
    let written = ctx.memory_used();
    assert_eq!(written.device, held.device);
    assert!(written.host >= held.host + kept, "{} bytes", written.host);
    // And the next write takes it, where it would have allocated another.
    ctx.write_texture(&mut tex, &vec![0x3f; 256 * 256 * 4])
        .expect("a second write");
    assert_eq!(ctx.kept_upload_bytes(), kept);
    assert_eq!(ctx.memory_used(), written);
    let peak = ctx.memory_peak();
    assert!(
        peak.host >= before.host + 256 * 256 * 4,
        "{} bytes of host memory at the most",
        peak.host
    );
    assert!(peak.device >= held.device);

    ctx.destroy_texture(tex);
    assert_eq!(ctx.memory_used().device, before.device);
    assert_eq!(ctx.memory_used().host, written.host);
    // A caller that has stopped drawing gives the kept staging back.
    ctx.release_pass_buffers();
    assert_eq!(ctx.kept_upload_bytes(), 0);
    assert_eq!(ctx.memory_used(), before);
    assert_eq!(ctx.memory_peak(), peak, "a peak is not lowered by a free");
    assert!(ctx.memory_reserved() >= ctx.memory_used().device);
}

/// Memory of its own is core from Vulkan 1.1, and a context held to 1.0 does
/// not enable the extension it needs before that: such a context places every
/// image in a block.
#[test]
fn a_vulkan_1_0_context_places_every_image_in_a_block() {
    let config = ContextConfig {
        validation: true,
        max_api_version: Some(ApiVersion::V1_0),
        ..Default::default()
    };
    let blocks = MemoryBlocks {
        device: 16 * MIB,
        host: 16 * MIB,
    };
    let mut ctx = match VulkanContext::with_memory(config, blocks) {
        Ok(ctx) => ctx,
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            return;
        }
    };
    let texture = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(2048, 1100),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    assert_eq!(ctx.dedicated_allocations(), 0);
    ctx.destroy_texture(texture);
}
