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

/// Images of one size between a third and a half of a block fit two to a
/// block and leave the rest of each unused (#583). One made to be kept is
/// given memory of its own above a quarter of a block; a target made for a
/// frame is not, and is placed in a block as it was.
#[test]
fn a_lasting_texture_over_a_quarter_of_a_block_is_given_memory_of_its_own() {
    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 16 * MIB,
        host: 16 * MIB,
    })) else {
        return;
    };
    // 6.2 MiB of texels: over a quarter of 16 MiB and under half, so two
    // fit a block and a third does not.
    let extent = Extent2D::new(1280, 1270);
    let kept = TextureDescriptor::sampled(extent, PixelFormat::Rgba8Unorm);
    let passing = TextureDescriptor::offscreen(extent, PixelFormat::Rgba8Unorm);
    assert!(kept.lasting && !passing.lasting);
    assert!(TextureDescriptor::mipmapped(extent, PixelFormat::Rgba8Unorm).lasting);

    let mut textures = Vec::new();
    for _ in 0..3 {
        textures.push(ctx.create_texture(&kept).expect("a kept texture"));
    }
    assert_eq!(ctx.dedicated_allocations(), 3);
    let used = ctx.memory_used().device;
    // What the three need, where two blocks were 32 MiB.
    assert_eq!(ctx.memory_reserved(), used);

    for _ in 0..3 {
        textures.push(ctx.create_texture(&passing).expect("a target"));
    }
    assert_eq!(
        ctx.dedicated_allocations(),
        3,
        "a target is placed in a block"
    );
    assert_eq!(ctx.memory_reserved(), used + 32 * MIB);

    // Under a quarter, kept or not, shares a block.
    let small = TextureDescriptor::sampled(Extent2D::new(512, 512), PixelFormat::Rgba8Unorm);
    textures.push(ctx.create_texture(&small).expect("a small texture"));
    assert_eq!(ctx.dedicated_allocations(), 3);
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

/// Blocks asked for ahead of need are made at once and kept: textures and
/// uploads are then placed into them, and a block nothing is in is still
/// there for the next frame (#554).
#[test]
fn held_blocks_are_made_at_once_and_kept_while_empty() {
    use emblema_hal::HeldBlocks;

    let blocks = MemoryBlocks {
        device: 8 * MIB,
        host: 4 * MIB,
    };
    let Some(mut ctx) = context(Some(blocks)) else {
        return;
    };
    assert_eq!(ctx.held_memory_blocks(), HeldBlocks::default());
    assert_eq!(ctx.memory_reserved(), 0, "nothing is held until asked");

    let asked = HeldBlocks { device: 3, host: 2 };
    assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
    assert_eq!(ctx.held_memory_blocks(), asked);
    let reserved = ctx.memory_reserved();
    // Five blocks, each one of the two sizes: on a device with one kind of
    // memory all five are the larger.
    assert!(
        (3 * 8 * MIB + 2 * 4 * MIB..=5 * 8 * MIB).contains(&reserved),
        "{reserved}"
    );
    assert_eq!(reserved % (4 * MIB), 0, "whole blocks: {reserved}");
    assert_eq!(ctx.memory_reserved_peak(), reserved);
    // What keeps them is not the application's use.
    assert_eq!(ctx.memory_used(), emblema_hal::MemoryUse::default());
    // Asked again, nothing more is made.
    assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
    assert_eq!(ctx.memory_reserved(), reserved);

    // Textures under half a block, and their uploads, go into what is held:
    // 2 MiB each, nine of them over three 8 MiB blocks.
    let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 512), PixelFormat::Rgba8Unorm);
    let pixels = vec![0x40; 1024 * 512 * 4];
    for round in 0..3 {
        let mut textures = Vec::new();
        for _ in 0..9 {
            let mut texture = ctx.create_texture(&desc).expect("texture");
            ctx.write_texture(&mut texture, &pixels).expect("write");
            textures.push(texture);
        }
        assert_eq!(ctx.memory_reserved(), reserved, "round {round}");
        for texture in textures {
            ctx.destroy_texture(texture);
        }
        // Empty again, and still there.
        assert_eq!(ctx.memory_reserved(), reserved, "round {round}");
    }
    assert_eq!(ctx.memory_reserved_peak(), reserved, "no block was made");

    // Fewer held: the rest go, all but what the allocator keeps of its own,
    // the last block of a memory type.
    let fewer = HeldBlocks { device: 1, host: 0 };
    assert_eq!(ctx.hold_memory_blocks(fewer).expect("held"), fewer);
    let after = ctx.memory_reserved();
    assert!(after < reserved && after >= 8 * MIB, "{after}");
    assert_eq!(
        ctx.hold_memory_blocks(HeldBlocks::default()).expect("held"),
        HeldBlocks::default()
    );
    assert!(ctx.memory_reserved() <= after);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A block beyond those held is made when it is needed, and given back once
/// nothing is in it: one of them with what else is kept for a while, the rest
/// at once. The held ones stay.
#[test]
fn a_block_beyond_those_held_is_given_back() {
    use emblema_hal::HeldBlocks;

    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 8 * MIB,
        host: 8 * MIB,
    })) else {
        return;
    };
    let asked = HeldBlocks { device: 1, host: 1 };
    assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
    let held = ctx.memory_reserved();
    assert_eq!(held, 16 * MIB);
    // 3 MiB each: two to a block, so six take three blocks.
    let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 768), PixelFormat::Rgba8Unorm);
    let textures: Vec<_> = (0..6)
        .map(|_| ctx.create_texture(&desc).expect("texture"))
        .collect();
    assert!(ctx.memory_reserved() > held);
    for texture in textures {
        ctx.destroy_texture(texture);
    }
    assert_eq!(ctx.memory_reserved(), held + 8 * MIB);
    assert_eq!(ctx.release_idle_buffers(), None);
    assert_eq!(ctx.memory_reserved(), held);
    assert!(ctx.memory_reserved_peak() > held);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A count is bounded, and a recovered context holds what the lost one did.
#[test]
fn held_blocks_are_bounded_and_survive_a_recovery() {
    use emblema_hal::HeldBlocks;

    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 4 * MIB,
        host: 4 * MIB,
    })) else {
        return;
    };
    let most = emblema_hal_vulkan::MOST_HELD;
    let held = ctx
        .hold_memory_blocks(HeldBlocks {
            device: u32::MAX,
            host: 0,
        })
        .expect("held");
    // As many as asked up to the bound, or as many as the driver had.
    assert!(held.device >= 1 && held.device <= most, "{held:?}");
    assert_eq!(held.host, 0);
    assert_eq!(ctx.memory_reserved(), u64::from(held.device) * 4 * MIB);

    let asked = HeldBlocks { device: 2, host: 1 };
    assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
    ctx.recover().expect("recovered");
    assert_eq!(ctx.held_memory_blocks(), asked);
    assert_eq!(ctx.memory_reserved(), 3 * 4 * MIB);
    ctx.mark_lost();
    assert!(ctx.hold_memory_blocks(asked).is_err(), "a lost context");
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// Held on a context with textures live: as many blocks are held as asked,
/// those the textures are in among them, and they stay when the textures go.
#[test]
fn blocks_are_held_on_a_context_already_in_use() {
    use emblema_hal::HeldBlocks;

    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 8 * MIB,
        host: 8 * MIB,
    })) else {
        return;
    };
    // 3 MiB each, twelve of them, and one block of the three held early.
    let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 768), PixelFormat::Rgba8Unorm);
    let mut textures: Vec<_> = (0..6)
        .map(|_| ctx.create_texture(&desc).expect("texture"))
        .collect();
    let one = HeldBlocks { device: 1, host: 0 };
    assert_eq!(ctx.hold_memory_blocks(one).expect("held"), one);
    textures.extend((0..6).map(|_| ctx.create_texture(&desc).expect("texture")));
    for texture in textures {
        ctx.destroy_texture(texture);
    }
    let small = TextureDescriptor::offscreen(Extent2D::new(64, 64), PixelFormat::Rgba8Unorm);
    let kept = ctx.create_texture(&small).expect("texture");

    let three = HeldBlocks { device: 3, host: 1 };
    let peak = ctx.memory_reserved_peak();
    assert_eq!(ctx.hold_memory_blocks(three).expect("held"), three);
    let reserved = ctx.memory_reserved();
    // And the call took no more while it ran than it ended with.
    assert_eq!(ctx.memory_reserved_peak(), peak.max(reserved));
    ctx.destroy_texture(kept);
    // Four held blocks at least, and nothing given back that was held.
    assert!(ctx.memory_reserved() >= 4 * 8 * MIB, "{reserved}");
    let empty = ctx.memory_reserved();
    let again = ctx.create_texture(&desc).expect("texture");
    assert_eq!(ctx.memory_reserved(), empty, "placed in a held block");
    ctx.destroy_texture(again);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}

/// A context says how many blocks of each kind it has and the most it has
/// had, which is what a later run holds for no frame of it to make one
/// (#562).
#[test]
fn the_blocks_a_context_has_are_counted_and_a_later_run_holds_them() {
    use emblema_hal::HeldBlocks;

    let blocks = MemoryBlocks {
        device: 8 * MIB,
        host: 8 * MIB,
    };
    // Ten textures of 1 MiB and their uploads: more than one block.
    let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 256), PixelFormat::Rgba8Unorm);
    let pixels = vec![0x40; 1024 * 256 * 4];
    let load = |ctx: &mut VulkanContext| {
        (0..10)
            .map(|_| {
                let mut texture = ctx.create_texture(&desc).expect("texture");
                ctx.write_texture(&mut texture, &pixels).expect("write");
                texture
            })
            .collect::<Vec<_>>()
    };

    let Some(mut ctx) = context(Some(blocks)) else {
        return;
    };
    assert_eq!(ctx.memory_blocks(), HeldBlocks::default());
    assert_eq!(ctx.memory_blocks_peak(), HeldBlocks::default());
    let textures = load(&mut ctx);
    let had = ctx.memory_blocks();
    assert!(had.device >= 1 && had.device + had.host >= 2, "{had:?}");
    // Every block has something in it, and each is counted once, also where
    // textures and uploads share them.
    assert_eq!(
        u64::from(had.device + had.host) * 8 * MIB,
        ctx.memory_reserved()
    );
    assert_eq!(ctx.memory_blocks_peak(), had);

    // An image with memory of its own is not a block.
    let large = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(2048, 1024),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("a texture over half a block");
    assert_eq!(ctx.memory_blocks(), had);
    ctx.destroy_texture(large);

    for texture in textures {
        ctx.destroy_texture(texture);
    }
    ctx.release_upload_buffers();
    // The block the allocator keeps empty is not one the context has need
    // of, and the most there were is still known.
    assert_eq!(ctx.memory_blocks(), HeldBlocks::default());
    assert_eq!(ctx.memory_blocks_peak(), had);
    drop(ctx);

    // A later run that holds them makes no block under the same load.
    let Some(mut ctx) = context(Some(blocks)) else {
        return;
    };
    assert_eq!(ctx.hold_memory_blocks(had).expect("held"), had);
    assert_eq!(ctx.memory_blocks(), had, "held blocks are counted");
    assert_eq!(ctx.memory_blocks_peak(), had);
    let reserved = ctx.memory_reserved();
    let textures = load(&mut ctx);
    assert_eq!(ctx.memory_reserved_peak(), reserved, "no block was made");
    assert_eq!(ctx.memory_blocks(), had, "a held block in use is one block");
    assert_eq!(ctx.memory_blocks_peak(), had);
    for texture in textures {
        ctx.destroy_texture(texture);
    }
    // Fewer held, and the count follows; the most does not.
    let fewer = HeldBlocks { device: 1, host: 0 };
    ctx.release_upload_buffers();
    assert_eq!(ctx.hold_memory_blocks(fewer).expect("held"), fewer);
    assert_eq!(ctx.memory_blocks(), fewer);
    assert_eq!(ctx.memory_blocks_peak(), had);
}

/// Different pictures often share a size, so one that repeats is no reason to
/// keep their staging: loading photos of one size holds no more than 32 MiB.
#[test]
fn images_of_one_size_are_held_to_32_mib() {
    let Some(mut ctx) = context(None) else {
        return;
    };
    // 24 and 16 MiB a picture.
    for height in [3072, 2048, 3072, 2048, 2048, 2048] {
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(2048, height),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        let pixels = vec![0x7f; 2048 * height as usize * 4];
        ctx.write_texture(&mut texture, &pixels).expect("write");
        ctx.destroy_texture(texture);
        let kept = ctx.kept_upload_bytes();
        assert!(kept > 0 && kept <= 32 * MIB, "{kept}");
    }
}

/// The kept upload buffers can be given back on their own, by a caller that
/// has stopped drawing and wants its other kept buffers left (#563).
#[test]
fn the_kept_upload_buffers_are_given_back_on_their_own() {
    let Some(mut ctx) = context(None) else {
        return;
    };
    let before = ctx.memory_used();
    let mut texture = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(256, 256),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    let pixels = vec![0x7f; 256 * 256 * 4];
    ctx.write_texture(&mut texture, &pixels).expect("write");
    assert_eq!(ctx.kept_upload_bytes(), 256 * 256 * 4);
    let written = ctx.memory_used();
    assert!(written.host >= before.host + 256 * 256 * 4);

    ctx.release_upload_buffers();
    assert_eq!(ctx.kept_upload_bytes(), 0);
    assert_eq!(ctx.memory_used().host, before.host);
    assert_eq!(ctx.memory_used().device, written.device);
    // Called with nothing kept, it does nothing.
    ctx.release_upload_buffers();
    assert_eq!(ctx.memory_used().host, before.host);

    // The next upload allocates its own again and is kept as before.
    ctx.write_texture(&mut texture, &pixels)
        .expect("a second write");
    assert_eq!(ctx.kept_upload_bytes(), 256 * 256 * 4);
    assert_eq!(
        ctx.read_texture(&mut texture).expect("read")[..4],
        [0x7f; 4]
    );
    ctx.destroy_texture(texture);
}

/// What a held block could not stand in for is not counted, or a run that
/// holds what the last said would hold one more every time: a readback's
/// block where the host reads through other memory than it writes, and an
/// upload too large for a block (#562).
#[test]
fn holding_what_the_last_run_had_does_not_grow_run_over_run() {
    use emblema_hal::HeldBlocks;

    let blocks = MemoryBlocks {
        device: 8 * MIB,
        host: 8 * MIB,
    };
    // A small texture written and read back, and one whose upload is over a
    // host block.
    let load = |ctx: &mut VulkanContext| {
        let mut small = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(64, 64),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        ctx.write_texture(&mut small, &vec![0x20; 64 * 64 * 4])
            .expect("write");
        ctx.read_texture(&mut small).expect("read");
        let mut large = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(2048, 1100),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        ctx.write_texture(&mut large, &vec![0x20; 2048 * 1100 * 4])
            .expect("a write over a block");
        ctx.destroy_texture(small);
        ctx.destroy_texture(large);
    };
    let mut last = HeldBlocks::default();
    for run in 0..4 {
        let Some(mut ctx) = context(Some(blocks)) else {
            return;
        };
        ctx.hold_memory_blocks(last).expect("held");
        load(&mut ctx);
        let most = ctx.memory_blocks_peak();
        if run == 0 {
            assert!(most.device + most.host >= 1, "{most:?}");
        } else {
            assert_eq!(most, last, "run {run}");
        }
        last = most;
    }
}

/// A block let go of while something is in it is still a block, of the kind
/// of what is in it, and the most there have been is never under what there
/// are.
#[test]
fn the_most_blocks_is_never_fewer_than_there_are() {
    use emblema_hal::HeldBlocks;

    let Some(mut ctx) = context(Some(MemoryBlocks {
        device: 8 * MIB,
        host: 8 * MIB,
    })) else {
        return;
    };
    let host = HeldBlocks { device: 0, host: 1 };
    assert_eq!(ctx.hold_memory_blocks(host).expect("held"), host);
    // On a device with one kind of memory this lands in the held block.
    let texture = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(256, 256),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    ctx.hold_memory_blocks(HeldBlocks::default()).expect("held");
    let (now, most) = (ctx.memory_blocks(), ctx.memory_blocks_peak());
    assert_eq!(now.device, 1, "{now:?}");
    assert!(most.device >= now.device && most.host >= 1, "{most:?}");
    ctx.destroy_texture(texture);
}

/// One readback buffer is kept and no read sees what another left in it
/// (#633). That a read uses the last one's again is tested in the crate,
/// where the buffers made can be counted.
#[test]
fn a_readback_buffer_is_kept_for_the_next() {
    let blocks = MemoryBlocks {
        device: 4 * MIB,
        host: 4 * MIB,
    };
    let Some(mut ctx) = context(Some(blocks)) else {
        return;
    };
    let texture = |ctx: &mut VulkanContext, side: u32| {
        ctx.create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(side, side),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture")
    };
    let before = ctx.memory_used();
    let mut large = texture(&mut ctx, 512);
    let mut small = texture(&mut ctx, 256);
    ctx.write_texture(&mut small, &vec![0x11; 256 * 256 * 4])
        .expect("write");
    ctx.release_upload_buffers();
    let idle = ctx.memory_used();
    assert_eq!(ctx.kept_readback_bytes(), 0);

    // Different pixels each time, so that one read never passes for another.
    let mut held = None;
    for value in [0x22, 0x33, 0x44] {
        ctx.write_texture(&mut large, &vec![value; 512 * 512 * 4])
            .expect("write");
        assert_eq!(
            ctx.read_texture(&mut large).expect("read"),
            vec![value; 512 * 512 * 4]
        );
        assert_eq!(ctx.kept_readback_bytes(), 512 * 512 * 4);
        let now = (ctx.memory_used(), ctx.memory_peak());
        assert_eq!(*held.get_or_insert(now), now, "no second one is held");
    }

    // Another size takes its place, and never sees what it held.
    assert_eq!(
        ctx.read_texture(&mut small).expect("read"),
        vec![0x11; 256 * 256 * 4]
    );
    assert_eq!(ctx.kept_readback_bytes(), 256 * 256 * 4);

    ctx.release_upload_buffers();
    assert_eq!(ctx.kept_readback_bytes(), 0);
    assert_eq!(ctx.memory_used(), idle);

    // A context dropped with one kept frees it: the validation layer reports
    // the buffer otherwise, and that fails the run.
    ctx.read_texture(&mut small).expect("read");
    assert_ne!(ctx.kept_readback_bytes(), 0);
    ctx.destroy_texture(large);
    ctx.destroy_texture(small);
    assert_eq!(ctx.memory_used().device, before.device);
    assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
}
