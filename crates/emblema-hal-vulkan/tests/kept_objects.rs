//! What a texture and a context keep from one pass to the next: the views of
//! a texture, the framebuffer of a pass that attaches nothing else, and the
//! command buffer a finished submission recorded into. Each was made and
//! destroyed for every pass, which a desktop driver does in a fraction of a
//! microsecond and an embedded one in tens of them.
//!
//! The counts are what is checked. That a kept object is still the right one
//! to draw with is what every other suite checks, with validation on.

mod common;

use emblema_hal::{
    Batch, BlendMode, Extent2D, Material, PassDescriptor, PixelFormat, TextureDescriptor, TileMode,
};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext, VulkanTexture};

const SIZE: Extent2D = Extent2D {
    width: 16,
    height: 16,
};
const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

fn context() -> Option<VulkanContext> {
    match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            None
        }
    }
}

fn assert_clean(ctx: &VulkanContext, what: &str) {
    if !ctx.validation_active() {
        return;
    }
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "{what}: {errors:?}");
}

fn offscreen(ctx: &mut VulkanContext) -> VulkanTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
        .expect("texture")
}

fn solid() -> Batch {
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    batch
}

fn sampling() -> Batch {
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::Image {
                to_local: [0.5, 0.0, 0.0, 0.0, 0.0, -0.5, 0.0, 0.0, 0.5, 0.5, 1.0, 0.0],
                slot: 0,
                alpha: 1.0,
                tile: [TileMode::Clamp; 2],
                sampling: emblema_hal::Sampling::Linear,
                source: [0.0, 0.0, 1.0, 1.0],
                tint: [1.0; 4],
            },
            BlendMode::SrcOver,
        )
        .expect("push");
    batch
}

/// A target keeps one view and, for a pass that attaches nothing else, one
/// framebuffer for each render pass: however many passes draw into it.
#[test]
fn a_target_keeps_its_view_and_a_framebuffer_for_each_render_pass() {
    let Some(mut ctx) = context() else { return };
    let mut target = offscreen(&mut ctx);
    assert_eq!(target.kept_views(), 0, "nothing before a pass uses it");
    let batch = solid();
    for _ in 0..4 {
        ctx.submit_batch(&mut target, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("clearing pass");
        assert_eq!(target.kept_views(), 2, "a view and a framebuffer");
    }
    // A pass that keeps what is there is another render pass.
    for _ in 0..4 {
        ctx.submit_batch(&mut target, &batch, PassDescriptor::default())
            .expect("loading pass");
        assert_eq!(target.kept_views(), 3, "and a second framebuffer");
    }
    assert_eq!(
        ctx.read_texture(&mut target).expect("read")[..4],
        [255, 0, 0, 255]
    );
    ctx.destroy_texture(target);
    assert_clean(&ctx, "a target drawn into by many passes");
}

/// A texture that is sampled keeps the view it is sampled through, and one
/// that is both drawn into and sampled has one view for both where it has
/// one level.
#[test]
fn a_sampled_texture_keeps_its_view() {
    let Some(mut ctx) = context() else { return };
    let mut source = offscreen(&mut ctx);
    ctx.write_texture(&mut source, &[255u8; 16 * 16 * 4])
        .expect("upload");
    assert_eq!(source.kept_views(), 0, "an upload needs no view");
    let mut layer = offscreen(&mut ctx);
    ctx.submit_batch(&mut layer, &solid(), PassDescriptor::clear([0.0; 4]))
        .expect("layer");
    let mut target = offscreen(&mut ctx);
    let batch = sampling();
    for _ in 0..3 {
        ctx.submit_batch_textured(
            &mut target,
            &batch,
            PassDescriptor::clear([0.0; 4]),
            &[&source],
        )
        .expect("sample the upload");
        ctx.submit_batch_textured(
            &mut target,
            &batch,
            PassDescriptor::clear([0.0; 4]),
            &[&layer],
        )
        .expect("sample the layer");
        assert_eq!(source.kept_views(), 1);
        assert_eq!(layer.kept_views(), 2, "its view, once, and its framebuffer");
    }
    assert_eq!(
        ctx.read_texture(&mut target).expect("read")[..4],
        [255, 0, 0, 255]
    );
    // Destroyed in the order a caller might: what was sampled before what
    // sampled it, and the kept objects with each.
    ctx.destroy_texture(source);
    ctx.destroy_texture(layer);
    ctx.destroy_texture(target);
    assert_clean(&ctx, "textures sampled by many passes");
}

/// A texture with a chain of levels is sampled through a view of all of
/// them, which is not the view a pass would render into, and is kept too.
#[test]
fn a_mipmapped_texture_keeps_the_view_of_every_level() {
    let Some(mut ctx) = context() else { return };
    let mut descriptor = TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm);
    descriptor.mip_levels = 5;
    let mut source = ctx.create_texture(&descriptor).expect("mipmapped texture");
    ctx.write_texture(&mut source, &[255u8; 16 * 16 * 4])
        .expect("upload");
    let mut target = offscreen(&mut ctx);
    let batch = sampling();
    for _ in 0..3 {
        ctx.submit_batch_textured(
            &mut target,
            &batch,
            PassDescriptor::clear([0.0; 4]),
            &[&source],
        )
        .expect("sample the chain");
        assert_eq!(source.kept_views(), 1);
    }
    ctx.destroy_texture(source);
    ctx.destroy_texture(target);
    assert_clean(&ctx, "a mipmapped texture sampled by many passes");
}

/// An image a texture only borrows keeps nothing: nothing here is told when
/// it is destroyed, so a view kept of it would outlive it.
#[test]
fn a_wrapped_image_keeps_nothing() {
    let Some(mut ctx) = context() else { return };
    let owner = offscreen(&mut ctx);
    let mut wrapped = VulkanTexture::wrap_image(
        owner.raw_image(),
        SIZE,
        PixelFormat::Rgba8Unorm,
        ash::vk::ImageLayout::UNDEFINED,
    );
    for _ in 0..3 {
        ctx.submit_batch(&mut wrapped, &solid(), PassDescriptor::clear([0.0; 4]))
            .expect("pass into a wrapped image");
        assert_eq!(wrapped.kept_views(), 0);
    }
    drop(wrapped);
    ctx.destroy_texture(owner);
    assert_clean(&ctx, "passes into a wrapped image");
}

/// A finished submission's command buffer is the next one's: the count kept
/// does not grow with the passes drawn.
#[test]
fn a_command_buffer_is_recorded_into_again() {
    let Some(mut ctx) = context() else { return };
    let mut target = offscreen(&mut ctx);
    let batch = solid();
    ctx.submit_batch(&mut target, &batch, PassDescriptor::clear([0.0; 4]))
        .expect("first");
    ctx.finish_recorded().expect("finish");
    let kept = ctx.spare_command_buffers();
    assert!(kept >= 1, "the first pass's is kept");
    for _ in 0..50 {
        ctx.submit_batch(&mut target, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("pass");
    }
    ctx.finish_recorded().expect("finish");
    assert_eq!(
        ctx.spare_command_buffers(),
        kept,
        "and used by every pass after"
    );
    // Uploads and readbacks record into the same ones.
    ctx.write_texture(&mut target, &[0u8; 16 * 16 * 4])
        .expect("write");
    ctx.read_texture(&mut target).expect("read");
    assert!(ctx.spare_command_buffers() <= kept + 1);
    ctx.destroy_texture(target);
    assert_clean(&ctx, "command buffers recorded into again");
}

/// A frame of many passes recorded before one submission gives back as many
/// as it took, and no more than the context keeps.
#[test]
fn the_command_buffers_kept_are_bounded() {
    let Some(mut ctx) = context() else { return };
    let batch = solid();
    let mut layers: Vec<VulkanTexture> = (0..80).map(|_| offscreen(&mut ctx)).collect();
    for layer in &mut layers {
        ctx.record_batch_textured(layer, &batch, PassDescriptor::clear([0.0; 4]), &[])
            .expect("record");
    }
    ctx.finish_recorded().expect("finish");
    assert!(
        ctx.spare_command_buffers() <= 64,
        "{}",
        ctx.spare_command_buffers()
    );
    for layer in layers {
        ctx.destroy_texture(layer);
    }
    assert_clean(&ctx, "a frame of eighty layers");
}
