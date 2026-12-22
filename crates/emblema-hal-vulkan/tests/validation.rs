//! Validation is asserted, not eyeballed.
//!
//! A device created invalid can pass an entire suite while appearing to work,
//! so these tests turn the layer on and require the log to come back empty.
//! They skip where the layer is not installed, since a machine without the SDK
//! should still get a green run.

mod common;

use emblema_hal::{
    Batch, BlendMode, Extent2D, Material, PassDescriptor, PixelFormat, Sampling, TextureDescriptor,
    TileMode,
};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext};

fn validated(device: DevicePreference) -> Option<VulkanContext> {
    let ctx = VulkanContext::with_config(ContextConfig {
        device,
        validation: true,
        ..Default::default()
    })
    .ok()?;
    if !ctx.validation_active() {
        eprintln!("skipping: validation layer not installed");
        return None;
    }
    Some(ctx)
}

fn assert_clean(ctx: &VulkanContext, what: &str) {
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "{what} produced {} validation error(s):\n{}",
        errors.len(),
        errors
            .iter()
            .map(|e| format!("  [{}] {}", e.id, e.message))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn device_creation_is_validation_clean() {
    let Some(ctx) = validated(DevicePreference::Auto) else {
        return;
    };
    // This is the test that would have caught the missing image-format-list
    // dependency, which every pixel test passed straight through.
    assert_clean(&ctx, "device creation");
    assert!(ctx.validation_clean());
}

#[test]
fn allocate_clear_and_read_is_validation_clean() {
    let Some(mut ctx) = validated(DevicePreference::Auto) else {
        return;
    };
    let mut tex = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(32, 32),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture");
    ctx.clear_texture(&mut tex, [0.0, 1.0, 1.0, 1.0])
        .expect("clear");
    let pixels = ctx.read_texture(&mut tex).expect("readback");
    ctx.destroy_texture(tex);

    assert_eq!(&pixels[..4], &[0, 255, 255, 255]);
    // Layout transitions and copy regions are exactly what the layer checks,
    // so a clean log here is worth more than the pixel assertion above.
    assert_clean(&ctx, "allocate, clear and read");
}

#[test]
fn the_software_reference_is_validation_clean() {
    let Some(mut ctx) = validated(DevicePreference::Software) else {
        return;
    };
    let mut tex = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(16, 16),
            PixelFormat::Bgra8Unorm,
        ))
        .expect("texture");
    ctx.clear_texture(&mut tex, [1.0, 0.0, 0.0, 1.0])
        .expect("clear");
    ctx.destroy_texture(tex);
    assert_clean(&ctx, "software reference");
}

#[test]
fn repeated_context_cycles_stay_clean() {
    if validated(DevicePreference::Auto).is_none() {
        return;
    }
    // Teardown ordering bugs tend to report on the second or third cycle.
    for i in 0..3 {
        let ctx = validated(DevicePreference::Auto).expect("layer was present");
        assert_clean(&ctx, &format!("cycle {i}"));
    }
}

#[test]
fn synchronization_validation_is_switched_on() {
    // Core validation checks that each call is well formed. It does not check
    // that one access is ordered against the next -- a missing barrier, a read
    // of an image the GPU has not finished writing -- which is a separate
    // feature the layer does not enable by default. It is the one that matters
    // most here, because this renderer synchronizes explicitly rather than
    // through a driver that hides it, and because a missing barrier renders
    // correctly on the device it was written on and wrongly elsewhere.
    //
    // So every clean validation log in this suite means one of two quite
    // different things depending on this, and nothing else would notice if it
    // stopped being requested.
    //
    // What this asserts is that it was requested and the extension carrying the
    // request was there, not that the layer honored it -- there is no way to
    // ask the layer what it enabled. The behavioral evidence is elsewhere and
    // is strong: turning this on immediately reported a real hazard in the
    // swapchain path, which is the change that added this test. A probe that
    // constructed a hazard on purpose was written first and then removed,
    // because every hazard reachable through this HAL is now prevented by the
    // fix -- which is the outcome wanted, and leaves nothing to provoke.
    let ctx = match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) => ctx,
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            return;
        }
    };
    if !ctx.validation_active() {
        eprintln!("skipping: the validation layer is unavailable");
        return;
    }
    assert!(
        ctx.sync_validation_active(),
        "the validation layer is on but synchronization validation is not, so a \
         clean log in this suite says only that every call was well formed"
    );
}

/// A red quad over everything, and a draw of texture 0 over everything
/// through `sampling`.
fn solid_and_sample(sampling: Sampling) -> (Batch, Batch) {
    let full = [[-1.0f32, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    let quad = [0u32, 1, 2, 0, 2, 3];
    let mut solid = Batch::new();
    solid
        .push(
            &full,
            &quad,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("solid");
    let mut sample = Batch::new();
    sample
        .push(
            &full,
            &quad,
            Material::Image {
                to_local: [0.5, 0.0, 0.0, 0.0, 0.0, -0.5, 0.0, 0.0, 0.5, 0.5, 1.0, 0.0],
                slot: 0,
                alpha: 1.0,
                tile: [TileMode::Clamp; 2],
                sampling,
                source: [0.0, 0.0, 1.0, 1.0],
                tint: [1.0; 4],
            },
            BlendMode::Src,
        )
        .expect("sample");
    (solid, sample)
}

fn chain_of_five(ctx: &mut VulkanContext) -> emblema_hal_vulkan::VulkanTexture {
    let mut desc = TextureDescriptor::offscreen(Extent2D::new(16, 16), PixelFormat::Rgba8Unorm);
    desc.mip_levels = 5;
    ctx.create_texture(&desc).expect("chain")
}

/// A texture with a chain of levels, cleared and drawn into, sampled, and
/// drawn into again. The clearing pass moves the level it renders into; the
/// one layout tracked for the image then said every level had moved, and the
/// transition for sampling named, for the other levels, a layout they were
/// not in. Every call succeeded, and the second round is where the layer
/// could see it.
#[test]
fn a_mipmapped_target_drawn_into_between_samplings_is_validation_clean() {
    let Some(mut ctx) = validated(DevicePreference::Auto) else {
        return;
    };
    let size = Extent2D::new(16, 16);
    let (solid, sample) = solid_and_sample(Sampling::Linear);
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(size, PixelFormat::Rgba8Unorm))
        .expect("target");
    // One written to first and one never written, which start in different
    // layouts; at one sample and at four, where the chain is resolved into.
    for (written, samples) in [(true, 1), (false, 1), (true, 4), (false, 4)] {
        if !ctx.capabilities().sample_counts.supports(samples) {
            continue;
        }
        let mut chain = chain_of_five(&mut ctx);
        if written {
            ctx.write_texture(&mut chain, &[255u8; 16 * 16 * 4])
                .expect("write");
        }
        // Clearing, then keeping what is there, since the two take different
        // routes to the attachment layout. A pass of several samples clears.
        for clear in [true, true, false, true] {
            let pass = if clear || samples > 1 {
                PassDescriptor::clear([0.0; 4]).with_samples(samples)
            } else {
                PassDescriptor::preserve()
            };
            ctx.submit_batch(&mut chain, &solid, pass).expect("draw");
            ctx.submit_batch_textured(
                &mut target,
                &sample,
                PassDescriptor::clear([0.0; 4]),
                &[&chain],
            )
            .expect("sample");
        }
        // The pass drew, and its level is what a draw at full size reads.
        let pixels = ctx.read_texture(&mut target).expect("read");
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        ctx.destroy_texture(chain);
    }
    assert_clean(&ctx, "a mipmapped target drawn into between samplings");
    ctx.destroy_texture(target);
}

/// A pass draws the first level of a chain and no other, and the smaller
/// levels keep what was uploaded: moved with the rest and not discarded,
/// and not drawn again from the first either.
#[test]
fn a_pass_into_a_chain_keeps_what_the_smaller_levels_hold() {
    let Some(mut ctx) = validated(DevicePreference::Auto) else {
        return;
    };
    let (solid, sample) = solid_and_sample(Sampling::Mipmap);
    let mut chain = chain_of_five(&mut ctx);
    ctx.write_texture(&mut chain, &[255u8; 16 * 16 * 4])
        .expect("write");
    // Drawn at an eighth of its size, so through a smaller level.
    let mut small = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(2, 2),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("small");
    for _ in 0..2 {
        ctx.submit_batch(&mut chain, &solid, PassDescriptor::clear([0.0; 4]))
            .expect("draw");
        ctx.submit_batch_textured(
            &mut small,
            &sample,
            PassDescriptor::clear([0.0; 4]),
            &[&chain],
        )
        .expect("sample");
        let pixels = ctx.read_texture(&mut small).expect("read");
        assert_eq!(&pixels[..4], &[255, 255, 255, 255]);
    }
    assert_clean(&ctx, "a pass into a chain, sampled through a smaller level");
    ctx.destroy_texture(small);
    ctx.destroy_texture(chain);
}

/// A presenting pass leaves the level it draws in the presentation layout
/// and the rest elsewhere, with one layout tracked for the image; refused,
/// since no image that is presented has a chain.
#[test]
fn presenting_a_mipmapped_texture_is_refused() {
    let Some(mut ctx) = validated(DevicePreference::Auto) else {
        return;
    };
    let (solid, _) = solid_and_sample(Sampling::Linear);
    let mut chain = chain_of_five(&mut ctx);
    let sync = emblema_hal_vulkan::FrameSync {
        wait: &[],
        signal: &[],
        presents: true,
    };
    let refused = ctx.submit_batch_deferred_synchronized(
        &mut chain,
        &solid,
        PassDescriptor::clear([0.0; 4]),
        &[],
        sync,
    );
    assert!(
        matches!(refused, Err(emblema_hal::Error::Unsupported(_))),
        "a chain was presented"
    );
    assert_clean(&ctx, "a refused presenting pass");
    ctx.destroy_texture(chain);
}
