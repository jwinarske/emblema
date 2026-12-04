//! A context whose device has been lost.
//!
//! No driver loses a device on demand, so these mark the context lost with
//! [`VulkanContext::mark_lost`] -- the same call a presenter makes on seeing
//! a loss through its own queue -- and check what follows: every call that
//! would reach the device refuses at once, and everything made before the
//! loss can still be destroyed, cleanly, with the validation layer watching
//! through teardown.

use std::time::{Duration, Instant};

use emblema_hal::{
    Batch, BlendMode, Error, Extent2D, HalContext, HalFence, Material, PassDescriptor, PixelFormat,
    TextureDescriptor,
};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanContext, VulkanTexture};

const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

fn context() -> Option<Validated> {
    Validated::new(DevicePreference::Auto).ok()
}

fn target(ctx: &mut VulkanContext) -> VulkanTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(
        Extent2D::new(32, 32),
        PixelFormat::Rgba8Unorm,
    ))
    .expect("texture")
}

fn scene() -> Batch {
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

// A test helper, and a panic is how a test fails; the lint is for code that
// ships, which it cannot tell this from outside a `#[test]` function.
#[allow(clippy::panic)]
fn is_lost<T>(result: emblema_hal::Result<T>, what: &str) {
    match result {
        Err(Error::DeviceLost) => {}
        Err(e) => panic!("{what} after a loss gave {e:?}"),
        Ok(_) => panic!("{what} after a loss succeeded"),
    }
}

#[test]
fn a_context_is_not_lost_until_it_is() {
    let Some(ctx) = context() else { return };
    assert!(!ctx.is_lost());
    assert!(!HalContext::is_lost(&*ctx));
    ctx.mark_lost();
    assert!(ctx.is_lost());
    assert!(
        HalContext::is_lost(&*ctx),
        "the trait says what the context does"
    );
}

#[test]
fn every_call_that_would_reach_a_lost_device_refuses() {
    let Some(mut ctx) = context() else { return };
    let mut made = target(&mut ctx);
    ctx.mark_lost();

    is_lost(
        ctx.create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(8, 8),
            PixelFormat::Rgba8Unorm,
        )),
        "creating a texture",
    );
    is_lost(
        ctx.write_texture(&mut made, &[0; 32 * 32 * 4]),
        "writing one",
    );
    is_lost(ctx.read_texture(&mut made), "reading one back");
    is_lost(
        ctx.submit_batch(&mut made, &scene(), PassDescriptor::clear([0.0; 4])),
        "drawing",
    );
    is_lost(
        ctx.submit_batch_deferred(&mut made, &scene(), PassDescriptor::clear([0.0; 4])),
        "drawing without waiting",
    );
    is_lost(
        ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 1),
        "preparing pipelines",
    );
    is_lost(ctx.clear_texture(&mut made, [0.0; 4]), "clearing one");
    is_lost(
        ctx.draw_indexed(
            &mut made,
            &FULL,
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
            None,
        ),
        "drawing one set of triangles",
    );
    is_lost(
        ctx.transition_for_present(&made),
        "readying one for presentation",
    );
    is_lost(ctx.load_pipeline_cache(&[]), "loading a pipeline cache");
    is_lost(
        ctx.create_exportable_texture(Extent2D::new(8, 8), PixelFormat::Rgba8Unorm, &[]),
        "creating a texture to export",
    );
    is_lost(
        ctx.register_program(&emblema_hal::RuntimeProgram {
            spirv: emblema_shaders::EFFECT_SPV.to_vec(),
            glsl_es: emblema_shaders::EFFECT_FS_GLSL.to_string(),
        }),
        "registering a program",
    );

    // What was made before the loss is still the caller's to destroy, and
    // destroying it is clean: the validation layer is watching.
    ctx.destroy_texture(made);
}

#[test]
fn a_submission_in_flight_at_the_loss_is_released_without_a_wait() {
    let Some(mut ctx) = context() else { return };
    let mut made = target(&mut ctx);
    let fence = ctx
        .submit_batch_deferred(&mut made, &scene(), PassDescriptor::clear([0.0; 4]))
        .expect("deferred submit");
    ctx.mark_lost();

    // The fence answers rather than waiting: with the loss on a device that
    // really is lost, or finished on this one, which marking it lost let
    // finish. Either way releasing it destroys what the submission held.
    let started = Instant::now();
    let waited = fence.wait(Duration::from_secs(5));
    assert!(
        matches!(waited, Ok(true) | Err(Error::DeviceLost)),
        "waiting on the fence after a loss gave {waited:?}"
    );
    ctx.retire_fence(fence);
    ctx.destroy_texture(made);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "releasing a submission after a loss took {:?}",
        started.elapsed()
    );
}

#[cfg(feature = "gpu")]
#[test]
fn the_gpu_module_refuses_too_and_still_releases() {
    use emblema_hal_vulkan::gpu::{PixelFormat, ShaderStage, StorageMode, TextureDescriptor};

    let Some(mut ctx) = context() else { return };
    let mut buffer = ctx
        .gpu_create_buffer(StorageMode::HostVisible, 64)
        .expect("buffer");
    let desc = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 4, 4);
    let texture = ctx.gpu_create_texture(&desc).expect("texture");
    let encoder = ctx.gpu_begin().expect("encoder");
    let submission = ctx.gpu_submit_deferred(encoder).expect("submitted");
    ctx.mark_lost();

    is_lost(
        ctx.gpu_create_buffer(StorageMode::HostVisible, 64),
        "creating a buffer",
    );
    is_lost(ctx.gpu_begin(), "beginning a recording");
    is_lost(ctx.gpu_create_texture(&desc), "creating a texture");
    is_lost(
        ctx.gpu_write_buffer(&mut buffer, 0, &[0; 16]),
        "writing a buffer",
    );
    is_lost(ctx.gpu_read_buffer(&buffer, 0, 16), "reading one");
    is_lost(
        ctx.gpu_write_texture(&texture, 0, 0, &[0; 64]),
        "writing a texture",
    );
    is_lost(ctx.gpu_read_texture(&texture, 0, 0), "reading one");
    // Refused before the words are looked at, so any will do.
    is_lost(
        ctx.gpu_create_shader(ShaderStage::Vertex, &[0x0723_0203], "main"),
        "creating a shader",
    );
    is_lost(
        ctx.gpu_wait(&submission, Duration::from_secs(5)),
        "asking whether a submission is done",
    );

    // Released at once, with the loss as the answer, and the context ends
    // without waiting out its retirement timeout on anything.
    let started = Instant::now();
    is_lost(ctx.gpu_retire(submission), "retiring a submission");
    ctx.gpu_destroy_buffer(buffer);
    ctx.gpu_destroy_texture(texture);
    drop(ctx);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "releasing and ending after a loss took {:?}",
        started.elapsed()
    );
}

#[test]
fn marking_a_context_lost_leaves_every_other_context_alone() {
    let (Some(lost), Some(mut other)) = (context(), context()) else {
        return;
    };
    lost.mark_lost();
    let mut made = target(&mut other);
    other
        .submit_batch(&mut made, &scene(), PassDescriptor::clear([0.0; 4]))
        .expect("the other context still draws");
    let pixels = other.read_texture(&mut made).expect("readback");
    assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
    other.destroy_texture(made);
}
