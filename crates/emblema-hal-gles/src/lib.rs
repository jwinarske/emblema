//! GLES 3.0 backend via glow, with contexts from EGL.
//!
//! Commands are recorded and replayed as GL calls rather than issued as they
//! arrive, which is why the HAL hands a whole batch over: a record-and-replay
//! backend wants to see the entire scene before touching any GL state, so it
//! can order binds and avoid redundant ones.
//!
//! GLES 3.0 is the floor. GLES 2.0 is permanently out of scope; the feature gap
//! is too large to bridge.
//!
//! # Status
//!
//! Offscreen rendering of solid-color geometry, with blending and
//! multisampling. Rendering to a window or to a GBM surface for direct scanout
//! is not implemented yet.

pub mod context;
pub mod debug;
pub mod fence;
pub mod hal;
mod live_arrays;
pub mod render;
mod workarounds;

pub use context::{DisplayTarget, Egl, GlesConfig, GlesContext};
pub use debug::{DebugMessage, DebugSeverity, Validated};
pub use hal::GlesHal;
pub use render::GlesTexture;

// GBM dlopens libgbm and opens a DRM render node, so the `gbm` feature is
// refused off a target that has them, caught here rather than at a puzzling
// `std::os::fd` error. The `emblema` facade selects it per target, so this
// fires only on an explicit wrong-target `--features`. Android is refused as
// well: its kernel has DRM, but an application has no libgbm to load and no
// render node it may open, which is why the facade's Android table leaves
// this off (#423). (`sync-file` needs no guard here: it only forwards to
// `emblema-hal/sync-file`, whose own `compile_error!` fires first.)
#[cfg(all(feature = "gbm", not(target_os = "linux")))]
compile_error!(
    "feature \"gbm\" needs a Linux target: libgbm and DRM render nodes are Linux-side, and an Android application has neither"
);
