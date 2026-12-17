//! What every Vulkan test binary does when it cannot make a context.
//!
//! A test that skips passes. So a suite whose every context failed used to
//! pass whole, having run nothing: on an RK3588 whose validation layer was
//! listed and would not load, every context failed with
//! `ERROR_LAYER_NOT_PRESENT` and three suites reported every test passed, in
//! half the time a real run takes (#331). A Jetson whose driver stopped
//! loading looked the same (#322).
//!
//! So the default device not being there is a failure that says why, and a
//! machine with no Vulkan at all says so by name, with
//! `EMBLEMA_NO_VULKAN` set, to have its tests skip. A device asked for by
//! name -- the software rasterizer, an index -- still skips on its own: a
//! board has no lavapipe installed more often than not.

// A failed assumption in a test should stop the run; the workspace denies a
// panic because a *library* must not. And each binary uses only some of this.
#![allow(clippy::panic, dead_code)]

use emblema_hal_vulkan::DevicePreference;
use std::fmt::Display;

/// Set, to anything, on a machine with no Vulkan, to have the tests that
/// need it skip rather than fail.
pub const NO_VULKAN: &str = "EMBLEMA_NO_VULKAN";

/// No context could be made on `device`, for `why`.
///
/// The default device fails the test unless [`NO_VULKAN`] is set; any other
/// is skipped.
pub fn unmade(device: DevicePreference, why: impl Display) {
    if device == DevicePreference::Auto {
        no_vulkan(why);
    } else {
        eprintln!("skipping {device:?}: {why}");
    }
}

/// This machine has no Vulkan device the tests can use, for `why`: a
/// failure, unless [`NO_VULKAN`] says that is expected here.
pub fn no_vulkan(why: impl Display) {
    if std::env::var_os(NO_VULKAN).is_some() {
        eprintln!("skipping: no usable Vulkan device, as {NO_VULKAN} says ({why})");
        return;
    }
    panic!(
        "no context on the default Vulkan device: {why}\n\
         A machine with no Vulkan sets {NO_VULKAN}=1 to have these tests skip; \
         anywhere else, this run has tested nothing."
    );
}

/// lavapipe, Mesa's software rasterizer, which some tests are written
/// against by name: positive controls, since it offers every extension and
/// the newest version, so a feature it reports confirms the reporting rather
/// than two falses agreeing; and what is known of how it behaves.
///
/// Keyed on the device name rather than `Capabilities::software`, because
/// another software rasterizer -- WARP through Dozen on Windows -- is software
/// too and need not offer the same set or behave the same, which is its
/// answer to measure and not a failure of these tests.
pub fn is_lavapipe(device_name: &str) -> bool {
    device_name.contains("llvmpipe")
}

/// `ctx`, once one of the `gpu` module's textures has been made and gone.
///
/// On V3DV the first makes another, of one pixel, which the context keeps.
/// Made here, it is in what a test finds in use before it starts, and not
/// taken for a leak after.
#[cfg(feature = "gpu")]
pub fn with_a_texture_made(
    mut ctx: emblema_hal_vulkan::Validated,
) -> emblema_hal_vulkan::Validated {
    use emblema_hal_vulkan::gpu::{PixelFormat, TextureDescriptor};
    let desc = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 1, 1);
    let texture = ctx.gpu_create_texture(&desc).expect("a texture");
    ctx.gpu_destroy_texture(texture);
    ctx
}
