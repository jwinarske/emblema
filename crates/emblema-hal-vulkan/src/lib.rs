//! Vulkan backend via ash. First-class: the reference implementation, the
//! conformance oracle other backends are diffed against, and where new
//! features land first.
//!
//! Vulkan 1.1 is the floor; later features are used when present rather than
//! required. Features avoided for Vulkan-on-Metal drivers, KosmicKrisp and
//! MoltenVK — geometry shaders, tessellation shaders, sparse residency,
//! multi-draw-indirect-with-count — are none of them needed for 2D.
//!
//! Implements the `Hal` and `HalContext` traits, so the renderer and the
//! conformance harness can drive this backend without naming it. The concrete
//! API stays available alongside for bring-up and for tests that need Vulkan
//! specifics.

mod compiled;
pub mod device;
mod emptied;
#[cfg(feature = "dma-buf")]
pub mod external;
pub mod fence;
pub(crate) mod generation;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod hal;
mod held;
pub(crate) mod kept;
pub(crate) mod materials;
mod owner;
pub(crate) mod readback;
pub(crate) mod recorded;
pub mod render;
pub mod resource;
pub mod sampling;
pub(crate) mod sets;
mod split;
pub(crate) mod staged;
pub mod stencil;
pub(crate) mod tracked;
pub mod validation;
pub(crate) mod views;
mod workarounds;

pub use compiled::PIPELINE_CACHE_LIMIT;
pub use device::{
    ApiVersion, ContextConfig, DevicePreference, DeviceToken, FrameSync, VulkanContext,
};
pub use fence::VulkanFence;
pub use hal::VulkanHal;
pub use held::MOST_HELD;
pub use readback::{PendingRead, MOST_PENDING_READS, READ_TIMEOUT};
pub use resource::VulkanTexture;
pub use validation::{Validated, ValidationLog, ValidationMessage, ValidationSeverity};

// A surface feature names a window system, and a window system belongs to an
// OS. Enabling one on a target it does not exist on is a configuration mistake,
// caught here rather than as a surface that is advertised and never works. The
// `emblema` facade selects these per target, so this fires only on an explicit
// wrong-target `--features`.
#[cfg(all(feature = "win32", not(target_os = "windows")))]
compile_error!("feature \"win32\" needs a Windows target");
#[cfg(all(feature = "wayland", not(target_os = "linux")))]
compile_error!("feature \"wayland\" needs a Linux target");
#[cfg(all(feature = "x11", not(target_os = "linux")))]
compile_error!("feature \"x11\" needs a Linux target");
#[cfg(all(
    feature = "metal-surface",
    not(any(target_os = "macos", target_os = "ios"))
))]
compile_error!("feature \"metal-surface\" needs a macOS or iOS target");
#[cfg(all(feature = "android", not(target_os = "android")))]
compile_error!("feature \"android\" needs an Android target");
