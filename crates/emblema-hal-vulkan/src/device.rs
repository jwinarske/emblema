//! Instance and device bring-up, and the capability detection everything
//! above the HAL branches on.
//!
//! Capability detection is the load-bearing part. The presentation layer
//! decides whether it can allocate its own scanout buffers or must import from
//! GBM, and whether the frame loop can stay explicit or needs a CPU wait
//! before commit, purely from what is reported here. Getting a bit wrong does
//! not fail loudly — it silently selects the slower path, or worse, selects
//! the fast path on a driver that cannot support it.

use crate::owner::{DeviceOwner, InstanceOwner};
use crate::recorded::Unsubmitted;
use crate::render::PipelineCache;
use crate::resource::backend_err;
use crate::validation::{self, ValidationLog, ValidationMessage, VALIDATION_LAYER};
use ash::vk;
use emblema_hal::workarounds::{Decision, Workaround, Workarounds};
use emblema_hal::{Capabilities, DmaBufSupport, Error, Result, SampleCounts, SyncSupport};
use std::collections::HashSet;
use std::ffi::{c_char, CStr, CString};
use std::sync::Arc;

/// Which physical device to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DevicePreference {
    /// Prefer discrete, then integrated, then anything else.
    ///
    /// Among devices of one kind, a conformant driver is taken over a
    /// portability one, so KosmicKrisp over MoltenVK on a Mac, and any other
    /// over Dozen, Mesa's Vulkan on Direct3D 12, which may be installed beside
    /// a GPU's own. Either is used where there is nothing else of its kind.
    #[default]
    Auto,
    /// Prefer a software rasterizer.
    ///
    /// The deterministic reference used for golden comparison: a CPU device
    /// produces the same pixels everywhere, which is what makes it usable as
    /// the oracle other backends are diffed against.
    Software,
    /// A specific index into the enumeration order.
    ///
    /// Not stable across processes: the order depends on the loader, on which ICDs are installed and
    /// on their own order. Useful for a test that has just enumerated, and not for a host that wants
    /// a particular GPU -- which is what the two below are for.
    Index(usize),
    /// The device whose `VkPhysicalDeviceIDProperties::deviceUUID` matches.
    ///
    /// The stable name for a GPU: the same sixteen bytes across processes, loaders and ICD order, and
    /// the same ones a compositor or another API reports for the same device. This is what a host
    /// that must share frames should ask for -- a dma-buf import across two physical devices costs a
    /// copy or fails outright, and two devices' DRM modifier sets need not intersect at all.
    Uuid([u8; 16]),
    /// The device whose DRM render node matches, by device number.
    ///
    /// For a host that starts from a DRM fd rather than a UUID -- a compositor usually does. Read
    /// through `VK_EXT_physical_device_drm`, so a driver without that extension can never match, and
    /// a device that reports no render node is skipped rather than guessed at.
    RenderNode {
        /// Major device number of the render node, as `stat` reports it.
        major: i64,
        /// Minor device number.
        minor: i64,
    },
}

/// A Vulkan API version, major and minor.
///
/// What a context runs at is the lowest of three: what the loader offers,
/// what this build knows ([`Self::HIGHEST`]), and the device's own. A
/// feature is then read from core where that version has it, from its
/// extension where it does not, and is absent otherwise -- so a 1.3 driver
/// is used as one, and a 1.0 driver still gets a context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApiVersion {
    pub major: u32,
    pub minor: u32,
}

impl ApiVersion {
    pub const V1_0: Self = Self { major: 1, minor: 0 };
    pub const V1_1: Self = Self { major: 1, minor: 1 };
    pub const V1_2: Self = Self { major: 1, minor: 2 };
    pub const V1_3: Self = Self { major: 1, minor: 3 };
    /// The highest version this build has bindings for: `ash` 0.38 stops at
    /// 1.3. A 1.4 driver runs at 1.3, and what 1.4 made core comes from its
    /// extension, which a 1.4 driver still offers.
    pub const HIGHEST: Self = Self::V1_3;

    /// Every version this build can run at, lowest first.
    pub const ALL: [Self; 4] = [Self::V1_0, Self::V1_1, Self::V1_2, Self::V1_3];

    /// The packed form Vulkan uses, patch zero.
    pub const fn raw(self) -> u32 {
        vk::make_api_version(0, self.major, self.minor, 0)
    }

    /// From the packed form, dropping the variant and patch.
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            major: vk::api_version_major(raw),
            minor: vk::api_version_minor(raw),
        }
    }
}

impl std::fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// How to create a context.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextConfig {
    pub device: DevicePreference,
    /// Capabilities to build this context without, whatever the device offers.
    ///
    /// Empty by default. Tests set it to reach a refusal on a machine whose
    /// device has the thing -- before this, several could only run on hardware
    /// that genuinely lacked it, and one of them said so.
    ///
    /// Withholding only; see `emblema_hal::Withheld` for why that direction is
    /// the only one there is. Where the capability is backed by an extension this
    /// is honored by not enabling it, so the device is genuinely built without it
    /// and the probe reports false on its own merits rather than being overruled.
    pub withheld: emblema_hal::Withheld,
    /// Request the validation layer and capture what it reports.
    ///
    /// Off by default because it costs real time per call. Tests turn it on
    /// and assert the log is clean, which is what keeps "validation-clean"
    /// from depending on someone reading stderr.
    pub validation: bool,
    /// Enable `robustBufferAccess`, so that a shader reading a buffer out of
    /// its bounds gets a defined value rather than undefined behavior.
    ///
    /// Off by default: the 2D renderer's shaders are its own and read only
    /// what they bind, and the feature costs every pipeline on the device
    /// something, a great deal on V3D. A caller that runs shaders it did not
    /// write asks per pipeline where
    /// [`emblema_hal::GpuSupport::pipeline_robustness`] is true, and turns
    /// this on only where it is not.
    /// [`emblema_hal::GpuSupport::robust_buffer_access`] says whether it was
    /// enabled; a device without the feature reports false and is made
    /// without it.
    pub robust_buffer_access: bool,
    /// Run at no higher than this API version, whatever the loader and the
    /// device offer.
    ///
    /// `None`, the default, runs at the highest all three allow. A cap is
    /// how each version's path is tested on one machine: lavapipe or a 1.3
    /// GPU capped at 1.0, 1.1 or 1.2 takes the same fallbacks a driver of
    /// that version does. [`VulkanContext::api_version`] says what the
    /// context runs at.
    pub max_api_version: Option<ApiVersion>,
    /// Driver workarounds to turn on or off, whatever this driver is known to
    /// need.
    ///
    /// All [`Setting::Auto`](emblema_hal::workarounds::Setting::Auto) by default,
    /// which is what this backend's registry says for the driver and its version.
    /// [`VulkanContext::workarounds`] says what came of it.
    pub workarounds: Workarounds,
}

/// Names one device of a context's, as [`VulkanContext::recover`] replaces it.
///
/// For what a caller builds on the device itself rather than from the
/// context's handles -- a presenter's swapchain and semaphores -- and so has
/// to tell for itself whether the device is still the one it built on, and
/// to release what it made through that device after a recovery. Holding one
/// keeps a replaced device from being destroyed, as a handle does.
#[derive(Clone)]
pub struct DeviceToken(crate::generation::Tag);

impl PartialEq for DeviceToken {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for DeviceToken {}

impl std::fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceToken({})", self.0.number)
    }
}

/// Which device made a handle; see `VulkanContext::maker`.
pub(crate) enum Maker {
    /// This context's own device, or no device here at all.
    This,
    /// A device lost and replaced, held in `retired` at this index.
    Retired(usize),
    /// Another context's, which this one has no business destroying.
    Other,
}

/// What a context's device is made with, beyond the instance it is made on.
///
/// Kept so that [`VulkanContext::recover`] makes the same device again: the
/// same capabilities withheld, the same robustness, the same version cap and
/// the same memory blocks.
#[derive(Debug, Clone, Copy)]
struct Recipe {
    withheld: emblema_hal::Withheld,
    robust_buffer_access: bool,
    /// The application's, and the environment's as it was when the context was
    /// made, which override them.
    workarounds: Workarounds,
    environment: Workarounds,
    instance_version: ApiVersion,
    blocks: emblema_hal::MemoryBlocks,
}

/// Instance extensions a presentation target may need.
///
/// `VK_KHR_surface` first because every other one depends on it. The platform
/// ones follow, and the headless surface last: it creates a surface with no
/// window behind it, which is what makes the swapchain path — capability
/// queries, format negotiation, acquire, present, recreation — checkable on a
/// machine with no display at all.
///
/// Creating windows is not this project's business, any more than mode setting
/// is. A caller brings a surface; these are what let one exist.
pub fn surface_extensions() -> &'static [&'static str] {
    &[
        "VK_KHR_surface",
        // One entry per enabled window-system feature. A build carries only the
        // names its target's window systems use -- a Linux build no Win32 name,
        // a Windows build no Wayland or Xlib -- so nothing foreign reaches the
        // instance request or the binary.
        #[cfg(feature = "wayland")]
        "VK_KHR_wayland_surface",
        #[cfg(feature = "x11")]
        "VK_KHR_xcb_surface",
        #[cfg(feature = "x11")]
        "VK_KHR_xlib_surface",
        #[cfg(feature = "win32")]
        "VK_KHR_win32_surface",
        #[cfg(feature = "metal-surface")]
        "VK_EXT_metal_surface",
        #[cfg(feature = "android")]
        "VK_KHR_android_surface",
        "VK_EXT_headless_surface",
    ]
}

/// How many command buffers are kept for the next recording. A frame of
/// layers records one for each pass and gives them all back when it is done,
/// so this is the passes of a frame; past it they are freed, as all were.
const SPARE_COMMANDS: usize = 64;

/// The loader's own instance extension for enumerating portability drivers
/// -- MoltenVK is one -- which it otherwise hides. See `with_memory`.
const PORTABILITY_ENUMERATION: &str = "VK_KHR_portability_enumeration";

/// Core from 1.1; asked for by name below it only for a portability device,
/// whose subset extension depends on it.
const PROPERTIES_2: &str = "VK_KHR_get_physical_device_properties2";

/// Semaphores a submission waits on and signals.
///
/// Grouped rather than passed loose so that adding a timeline value or a second
/// stage mask later changes one type rather than every signature between here
/// and a presentation target.
///
/// Vulkan-specific on purpose. The HAL's own synchronization is a fence and an
/// exported `sync_file`, which is what crosses to a display controller; a
/// swapchain's semaphores never leave the device and have no counterpart on a
/// backend that has no swapchain. A Vulkan presentation target using Vulkan
/// semaphores is not the layering violation that a renderer asking "is this
/// Vulkan?" would be.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameSync<'a> {
    /// Waited on before the color attachment is written.
    pub wait: &'a [vk::Semaphore],
    /// Signaled when the submission completes.
    pub signal: &'a [vk::Semaphore],
    /// Leave the target in the layout a presentation engine reads from.
    ///
    /// Folded into the render pass rather than done as a transition afterwards,
    /// and not as an optimization: a separate transition is a separate
    /// submission, and nothing orders it after a render that has not been
    /// waited for. Doing it here makes the ordering the render pass's, which is
    /// where it can be expressed without a stall.
    pub presents: bool,
}

/// Which extensions a withheld capability is backed by on this backend.
///
/// Exhaustive on purpose: a new `Capability` fails to compile here until someone
/// decides what it means for Vulkan. Empty is a legitimate answer --
/// `float_render_targets` comes from a format-properties query and has no
/// extension to leave out, so it is withheld by clearing the field after
/// detection instead.
///
/// These names are subtracted from what the device reports as *available*, not
/// from what this backend asks for. `resolve_extensions` re-adds an extension's
/// dependencies, so a name dropped from the request list comes back as some other
/// extension's dependency; subtracting from the available set instead means its
/// existing rule -- drop anything whose dependencies are missing -- cascades for
/// free and the device stays valid by construction. Nothing withheld here has a
/// dependent, so that cascade is not exercised yet; a capability whose extension
/// others depend on wants it checked.
fn withheld_extensions(capability: emblema_hal::Capability) -> &'static [&'static str] {
    match capability {
        emblema_hal::Capability::AdvancedBlend => &[ext::BLEND_OPERATION_ADVANCED],
        // Nothing the device offers: a driver's defect.
        emblema_hal::Capability::MixedBlendFactors => &[],
        // Format queries, all three: cleared after detection.
        emblema_hal::Capability::FloatRenderTargets
        | emblema_hal::Capability::Float32RenderTargets
        | emblema_hal::Capability::Float32Blend
        | emblema_hal::Capability::Float32Filter => &[],
        emblema_hal::Capability::ExtendedDynamicState => {
            &[ext::EXTENDED_DYNAMIC_STATE, ext::EXTENDED_DYNAMIC_STATE_2]
        }
        emblema_hal::Capability::ExtendedDynamicState2 => &[ext::EXTENDED_DYNAMIC_STATE_2],
        emblema_hal::Capability::PushDescriptor => &[ext::PUSH_DESCRIPTOR],
        emblema_hal::Capability::PipelineRobustness => &[ext::PIPELINE_ROBUSTNESS],
        // A core feature, not an extension: left out of the device's features
        // by the probe instead.
        emblema_hal::Capability::FillModeNonSolid => &[],
        // Core in 1.3, so leaving the extension out is not enough there; the
        // probe checks the withholding as well.
        emblema_hal::Capability::DynamicRendering => &[ext::DYNAMIC_RENDERING],
        // A driver's defect, not an extension: the probe reports it.
        emblema_hal::Capability::SubresourceLoad => &[],
        // A core feature, as non-solid fill is: the probe leaves it out.
        emblema_hal::Capability::SamplerAnisotropy => &[],
        emblema_hal::Capability::ForeignAcquire => &[ext::QUEUE_FAMILY_FOREIGN],
    }
}

/// Extensions this backend asks for when the device offers them.
///
/// Absence is not an error — it selects a different path, and which one is
/// reported through [`Capabilities`] rather than inferred from the backend.
mod ext {
    pub const EXTERNAL_MEMORY_DMA_BUF: &str = "VK_EXT_external_memory_dma_buf";
    /// The queue family that stands for every user of a dma-buf outside
    /// Vulkan, which an imported frame is acquired from so that its contents
    /// are kept. Without it the import still works, and the first transition
    /// starts from `UNDEFINED`.
    pub const QUEUE_FAMILY_FOREIGN: &str = "VK_EXT_queue_family_foreign";
    pub const EXTERNAL_MEMORY_FD: &str = "VK_KHR_external_memory_fd";
    pub const IMAGE_DRM_FORMAT_MODIFIER: &str = "VK_EXT_image_drm_format_modifier";
    pub const EXTERNAL_FENCE_FD: &str = "VK_KHR_external_fence_fd";
    pub const EXTERNAL_SEMAPHORE_FD: &str = "VK_KHR_external_semaphore_fd";
    pub const PHYSICAL_DEVICE_DRM: &str = "VK_EXT_physical_device_drm";
    /// Promoted to core in 1.2, so on the 1.1 baseline it must be requested
    /// explicitly as a dependency of the modifier extension.
    pub const IMAGE_FORMAT_LIST: &str = "VK_KHR_image_format_list";
    /// The advanced blend modes, separable and non-separable alike, which no
    /// combination of blend factors can express. Unrelated to the DRM path;
    /// gated the same way because the answer to "can this device do it" is a
    /// capability either way.
    pub const BLEND_OPERATION_ADVANCED: &str = "VK_EXT_blend_operation_advanced";
    /// Presenting into a surface. Absent on a device that can render but not
    /// display, which is a normal thing for a compute-only or headless card to
    /// be.
    pub const SWAPCHAIN: &str = "VK_KHR_swapchain";
    /// Cull mode, front face, depth and stencil state and topology set while
    /// recording, for a caller whose passes set them per draw.
    pub const EXTENDED_DYNAMIC_STATE: &str = "VK_EXT_extended_dynamic_state";
    /// Depth bias enable, primitive restart and rasterizer discard as well.
    pub const EXTENDED_DYNAMIC_STATE_2: &str = "VK_EXT_extended_dynamic_state2";
    /// A draw's bindings written into the command buffer.
    pub const PUSH_DESCRIPTOR: &str = "VK_KHR_push_descriptor";
    /// Robust buffer access asked for by a pipeline, for itself.
    pub const PIPELINE_ROBUSTNESS: &str = "VK_EXT_pipeline_robustness";
    /// Passes begun on image views, with no render pass or framebuffer
    /// objects. Core in 1.3.
    pub const DYNAMIC_RENDERING: &str = "VK_KHR_dynamic_rendering";
    /// A viewport of negative height, which turns what is drawn upside down.
    /// Core in 1.1, so asked for by name on a 1.0 device alone. It depends on
    /// nothing.
    pub const MAINTENANCE1: &str = "VK_KHR_maintenance1";
    /// What the dynamic rendering extension needs below 1.2, where these
    /// two became core.
    pub const DEPTH_STENCIL_RESOLVE: &str = "VK_KHR_depth_stencil_resolve";
    pub const CREATE_RENDERPASS_2: &str = "VK_KHR_create_renderpass2";
    /// What a portability driver says it falls short of the specification
    /// in. Not asked for like the rest: the specification requires it
    /// enabled on any device that offers it, so it is enabled whenever
    /// offered. MoltenVK offers it; KosmicKrisp, being conformant, does not.
    pub const PORTABILITY_SUBSET: &str = "VK_KHR_portability_subset";
}

/// Extensions left out on a device whose API version is 1.0.
///
/// Every one this backend asks for but the swapchain. Each needs 1.1, or a
/// dependency that 1.1 made core -- `VK_KHR_get_physical_device_properties2`,
/// `VK_KHR_external_memory`, `_semaphore`, `_fence` -- which this does not
/// enable; and the probe behind each reads it with a 1.1 query. So a 1.0
/// device gets the 1.0 set, and reports every capability they back as false,
/// rather than being made with extensions whose dependencies are missing.
/// PanVK on a Mali-G52 is such a device.
const NEEDS_1_1: &[&str] = &[
    ext::EXTERNAL_MEMORY_DMA_BUF,
    ext::QUEUE_FAMILY_FOREIGN,
    ext::EXTERNAL_MEMORY_FD,
    ext::IMAGE_DRM_FORMAT_MODIFIER,
    ext::IMAGE_FORMAT_LIST,
    ext::EXTERNAL_FENCE_FD,
    ext::EXTERNAL_SEMAPHORE_FD,
    ext::PHYSICAL_DEVICE_DRM,
    ext::BLEND_OPERATION_ADVANCED,
    ext::EXTENDED_DYNAMIC_STATE,
    ext::EXTENDED_DYNAMIC_STATE_2,
    ext::PUSH_DESCRIPTOR,
    ext::PIPELINE_ROBUSTNESS,
    ext::DYNAMIC_RENDERING,
];

/// The version a device runs at under an instance of `instance_version`:
/// the lower of the two. Every `properties2` and `features2` query here
/// needs at least 1.1 of it.
fn effective_version(
    instance: &ash::Instance,
    pd: vk::PhysicalDevice,
    instance_version: ApiVersion,
) -> ApiVersion {
    let props = unsafe { instance.get_physical_device_properties(pd) };
    ApiVersion::from_raw(props.api_version).min(instance_version)
}

/// Extensions each wanted extension depends on, beyond what the 1.1 baseline
/// already provides as core.
///
/// The specification requires every dependency to appear in the enable list
/// too, and a device created without them is invalid even when it appears to
/// work. Omitting one here surfaces only under validation, which is why the
/// resolution below drops any extension whose dependencies are unavailable
/// rather than enabling it regardless.
fn required_dependencies(name: &str, api: ApiVersion) -> &'static [&'static str] {
    match name {
        ext::IMAGE_DRM_FORMAT_MODIFIER => &[ext::IMAGE_FORMAT_LIST],
        ext::EXTERNAL_MEMORY_DMA_BUF => &[ext::EXTERNAL_MEMORY_FD],
        // Both core from 1.2, where a driver need not offer them by name.
        ext::DYNAMIC_RENDERING if api < ApiVersion::V1_2 => {
            &[ext::DEPTH_STENCIL_RESOLVE, ext::CREATE_RENDERPASS_2]
        }
        _ => &[],
    }
}

/// Whether this device can do every advanced blend mode, coherently.
///
/// Three conditions, all required, and all reported as one flag because a
/// caller cannot do anything useful with two of the three. `allOperations`
/// covers the modes themselves -- and it is the reason this says every mode
/// rather than the separable ones: what it guarantees beyond the subset a
/// device may otherwise offer is the four non-separable operations, so
/// requiring it is what makes `Hue` through `Luminosity` safe to report. The
/// coherent feature is what lets overlapping
/// draws share a pass without a barrier between them; and the attachment limit
/// has to cover what a pass actually binds. Anything short of all three reports
/// false, and the modes are then refused rather than approximated.
///
/// lavapipe reports all three and is still left out, by its caller
/// (`crate::workarounds`).
fn probe_advanced_blend(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    enabled: &HashSet<String>,
) -> bool {
    if !enabled.contains(ext::BLEND_OPERATION_ADVANCED) {
        return false;
    }

    let mut properties = vk::PhysicalDeviceBlendOperationAdvancedPropertiesEXT::default();
    let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut properties);
    unsafe { instance.get_physical_device_properties2(physical_device, &mut properties2) };

    let mut features = vk::PhysicalDeviceBlendOperationAdvancedFeaturesEXT::default();
    let mut features2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut features);
    unsafe { instance.get_physical_device_features2(physical_device, &mut features2) };

    properties.advanced_blend_all_operations == vk::TRUE
        && features.advanced_blend_coherent_operations == vk::TRUE
        && properties.advanced_blend_max_color_attachments >= 1
}

/// The features a caller building its own pipelines can use, each one only
/// where the device has it and nothing withheld it, as the device will be
/// made with them.
///
/// The second part of extended dynamic state only with the first, so that a
/// caller has one ladder of fallbacks; `robustBufferAccess` only when the
/// config asks for it. The alignment and lazily allocated memory are read
/// with the other capabilities and left at their defaults here.
fn probe_gpu_features(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    enabled: &HashSet<String>,
    withheld: emblema_hal::Withheld,
    robust_buffer_access: bool,
    refuse_subresource_loads: bool,
    api: ApiVersion,
) -> emblema_hal::GpuSupport {
    use emblema_hal::Capability;
    let core_1_3 = api >= ApiVersion::V1_3;
    let mut dynamic_state = vk::PhysicalDeviceExtendedDynamicStateFeaturesEXT::default();
    let mut dynamic_state2 = vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT::default();
    let mut robustness = vk::PhysicalDevicePipelineRobustnessFeaturesEXT::default();
    let mut features_1_3 = vk::PhysicalDeviceVulkan13Features::default();
    let mut dynamic_rendering = vk::PhysicalDeviceDynamicRenderingFeatures::default();
    let mut features2 = vk::PhysicalDeviceFeatures2::default();
    // A feature struct may be chained only for an extension the device
    // offers, or for a version it runs at; and what 1.3 made core is read
    // from the 1.3 struct there, not from its extension's.
    if core_1_3 {
        features2 = features2.push_next(&mut features_1_3);
    } else {
        if enabled.contains(ext::EXTENDED_DYNAMIC_STATE) {
            features2 = features2.push_next(&mut dynamic_state);
        }
        if enabled.contains(ext::EXTENDED_DYNAMIC_STATE_2) {
            features2 = features2.push_next(&mut dynamic_state2);
        }
        if enabled.contains(ext::DYNAMIC_RENDERING) {
            features2 = features2.push_next(&mut dynamic_rendering);
        }
    }
    if enabled.contains(ext::PIPELINE_ROBUSTNESS) {
        features2 = features2.push_next(&mut robustness);
    }
    // The extensions above are absent from a 1.0 device, so nothing was
    // chained, and the 1.0 query is the only one it has.
    let core = if api >= ApiVersion::V1_1 {
        unsafe { instance.get_physical_device_features2(physical_device, &mut features2) };
        features2.features
    } else {
        unsafe { instance.get_physical_device_features(physical_device) }
    };

    // Core in 1.3, with no feature bit: every 1.3 device has both parts.
    // Withholding is checked here because there is no extension to leave
    // out.
    let extended_dynamic_state = !withheld.contains(Capability::ExtendedDynamicState)
        && if core_1_3 {
            true
        } else {
            enabled.contains(ext::EXTENDED_DYNAMIC_STATE)
                && dynamic_state.extended_dynamic_state == vk::TRUE
        };
    let extended_dynamic_state2 = extended_dynamic_state
        && !withheld.contains(Capability::ExtendedDynamicState2)
        && if core_1_3 {
            true
        } else {
            enabled.contains(ext::EXTENDED_DYNAMIC_STATE_2)
                && dynamic_state2.extended_dynamic_state2 == vk::TRUE
        };
    let dynamic_rendering = !withheld.contains(Capability::DynamicRendering)
        && if core_1_3 {
            features_1_3.dynamic_rendering == vk::TRUE
        } else {
            enabled.contains(ext::DYNAMIC_RENDERING)
                && dynamic_rendering.dynamic_rendering == vk::TRUE
        };
    // Field by field from the default: the type is non-exhaustive, and a
    // field added to it reads as unsupported here until this sets it.
    let mut gpu = emblema_hal::GpuSupport::default();
    gpu.extended_dynamic_state = extended_dynamic_state;
    gpu.extended_dynamic_state2 = extended_dynamic_state2;
    gpu.dynamic_rendering = dynamic_rendering;
    gpu.subresource_load =
        !withheld.contains(Capability::SubresourceLoad) && !refuse_subresource_loads;
    gpu.push_descriptor = enabled.contains(ext::PUSH_DESCRIPTOR);
    // A view of an image's layers as one array is core Vulkan 1.0.
    gpu.texture_arrays = true;
    gpu.fill_mode_non_solid = core.fill_mode_non_solid == vk::TRUE
        && !withheld.contains(emblema_hal::Capability::FillModeNonSolid);
    gpu.pipeline_robustness =
        enabled.contains(ext::PIPELINE_ROBUSTNESS) && robustness.pipeline_robustness == vk::TRUE;
    gpu.robust_buffer_access = robust_buffer_access && core.robust_buffer_access == vk::TRUE;
    if core.sampler_anisotropy == vk::TRUE && !withheld.contains(Capability::SamplerAnisotropy) {
        // SAFETY: `physical_device` came from this instance.
        let limit = unsafe { instance.get_physical_device_properties(physical_device) }
            .limits
            .max_sampler_anisotropy;
        // Whole steps, as `flutter_gpu` counts them; the spec's minimum
        // where the feature is supported is 16, and one less than 1 would
        // be no anisotropy at all, so a driver reporting under 1 is held to 1.
        // Held to 64, past any device's 16, so a driver reporting a huge or
        // infinite limit cannot make a caller's arithmetic on it overflow.
        gpu.max_sampler_anisotropy = if limit.is_finite() && limit >= 1.0 {
            limit.min(64.0) as u32
        } else {
            1
        };
    }
    // SAFETY: `physical_device` came from this instance.
    let memory = unsafe { instance.get_physical_device_memory_properties(physical_device) };
    gpu.device_local_memory = largest_device_local_heap(&memory);
    gpu
}

/// The size of the largest heap with `VK_MEMORY_HEAP_DEVICE_LOCAL_BIT`, or 0
/// where there is none.
///
/// The heap count is held to the array's length, so a driver reporting more
/// heaps than the structure holds cannot make this read past it.
fn largest_device_local_heap(memory: &vk::PhysicalDeviceMemoryProperties) -> u64 {
    let count = (memory.memory_heap_count as usize).min(memory.memory_heaps.len());
    memory.memory_heaps[..count]
        .iter()
        .filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .map(|heap| heap.size)
        .max()
        .unwrap_or(0)
}

/// Whether the device reports an UpdateAfterBind descriptor limit below the
/// ordinary limit it stands beside.
///
/// Each counts descriptors in sets made with or without the update-after-
/// bind flag, and the validation layer checks a pipeline layout against
/// both. Mesa's `pvr` on a BeaglePlay and VeriSilicon's driver on an i.MX
/// 8M Plus report every one as 0 and offer no descriptor indexing, so the
/// layer refuses any layout with a binding (#336). A device that offers the
/// feature reports half a million or more. Read with a 1.2 query; below
/// 1.2 the limits are not read and nothing is excused.
fn reports_update_after_bind_below_ordinary(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    api: ApiVersion,
    limits: &vk::PhysicalDeviceLimits,
) -> bool {
    if api < ApiVersion::V1_2 {
        return false;
    }
    let mut indexing = vk::PhysicalDeviceDescriptorIndexingProperties::default();
    let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut indexing);
    unsafe { instance.get_physical_device_properties2(physical_device, &mut properties2) };
    let i = indexing;
    [
        (
            i.max_per_stage_descriptor_update_after_bind_samplers,
            limits.max_per_stage_descriptor_samplers,
        ),
        (
            i.max_per_stage_descriptor_update_after_bind_uniform_buffers,
            limits.max_per_stage_descriptor_uniform_buffers,
        ),
        (
            i.max_per_stage_descriptor_update_after_bind_storage_buffers,
            limits.max_per_stage_descriptor_storage_buffers,
        ),
        (
            i.max_per_stage_descriptor_update_after_bind_sampled_images,
            limits.max_per_stage_descriptor_sampled_images,
        ),
        (
            i.max_per_stage_descriptor_update_after_bind_storage_images,
            limits.max_per_stage_descriptor_storage_images,
        ),
        (
            i.max_per_stage_descriptor_update_after_bind_input_attachments,
            limits.max_per_stage_descriptor_input_attachments,
        ),
        (
            i.max_per_stage_update_after_bind_resources,
            limits.max_per_stage_resources,
        ),
        (
            i.max_descriptor_set_update_after_bind_samplers,
            limits.max_descriptor_set_samplers,
        ),
        (
            i.max_descriptor_set_update_after_bind_uniform_buffers,
            limits.max_descriptor_set_uniform_buffers,
        ),
        (
            i.max_descriptor_set_update_after_bind_uniform_buffers_dynamic,
            limits.max_descriptor_set_uniform_buffers_dynamic,
        ),
        (
            i.max_descriptor_set_update_after_bind_storage_buffers,
            limits.max_descriptor_set_storage_buffers,
        ),
        (
            i.max_descriptor_set_update_after_bind_storage_buffers_dynamic,
            limits.max_descriptor_set_storage_buffers_dynamic,
        ),
        (
            i.max_descriptor_set_update_after_bind_sampled_images,
            limits.max_descriptor_set_sampled_images,
        ),
        (
            i.max_descriptor_set_update_after_bind_storage_images,
            limits.max_descriptor_set_storage_images,
        ),
        (
            i.max_descriptor_set_update_after_bind_input_attachments,
            limits.max_descriptor_set_input_attachments,
        ),
    ]
    .iter()
    .any(|(after_bind, ordinary)| after_bind < ordinary)
}
/// Expand the wanted set to include dependencies, dropping anything whose
/// dependencies this device does not offer.
fn resolve_extensions(
    wanted: &[&str],
    available: &HashSet<String>,
    api: ApiVersion,
) -> HashSet<String> {
    let mut enabled = HashSet::new();
    for name in wanted {
        if !available.contains(*name) {
            continue;
        }
        let deps = required_dependencies(name, api);
        if deps.iter().any(|d| !available.contains(*d)) {
            // Enabling this would produce an invalid device. Skipping it means
            // the capability it backs is reported false, which is the honest
            // answer.
            continue;
        }
        enabled.insert((*name).to_string());
        enabled.extend(deps.iter().map(|d| (*d).to_string()));
    }
    enabled
}

/// The Vulkan loader and its drivers, loaded once for the process and never
/// unloaded.
///
/// A context used to load the loader and unload it again when dropped, and
/// the loader unloads every driver library whenever no instance exists. An
/// older loader (1.3.204, on a Jetson Orin) also loads the driver again on
/// every scan it makes, a dozen for one context. glibc does not give back
/// the static thread-local space a library took when it goes, and NVIDIA's
/// driver takes some each time: after a few dozen contexts made and dropped
/// in one process, `libnvidia-tls.so` failed with "cannot allocate memory in
/// static TLS block" and every instance after that was refused as
/// `ERROR_INCOMPATIBLE_DRIVER`. A process that makes one context never saw
/// it. This crate's own device tests did, and most of them took the refusal
/// for a machine with no Vulkan and skipped.
///
/// So the loader stays loaded, and one instance with nothing enabled is
/// held open for the life of the process, which is what keeps the drivers
/// loaded: while it exists, another load of a driver is a count going up
/// and not a library being mapped. It is never destroyed; the process's end
/// takes it.
///
/// A failure to load the loader is not kept, so a later context tries
/// again. A failure to make the instance is: with no driver there is
/// nothing to keep loaded, and each context reports that for itself.
fn loader() -> Result<ash::Entry> {
    struct Loader {
        entry: ash::Entry,
        /// Held, never used and never destroyed.
        _keeps_drivers_loaded: Option<ash::Instance>,
    }
    static LOADER: std::sync::OnceLock<Loader> = std::sync::OnceLock::new();
    if let Some(loader) = LOADER.get() {
        return Ok(loader.entry.clone());
    }
    // SAFETY: the loader is dlopened, and the entry points are used only
    // while the library is loaded, which from here on is for the life of the
    // process.
    let entry = unsafe { ash::Entry::load() }.map_err(|e| Error::Backend {
        backend: "vulkan",
        detail: format!("loader: {e}"),
    })?;
    Ok(LOADER
        .get_or_init(|| {
            // 1.0 and nothing enabled: every loader and driver takes it.
            let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_0);
            let info = vk::InstanceCreateInfo::default().application_info(&app_info);
            // SAFETY: a valid create info, and the instance is never used.
            let instance = unsafe { entry.create_instance(&info, None) }.ok();
            Loader {
                entry,
                _keeps_drivers_loaded: instance,
            }
        })
        .entry
        .clone())
}

/// A Vulkan device, its queue, and what it can do.
pub struct VulkanContext {
    validation_log: Arc<ValidationLog>,
    /// Whether the layer was asked to check synchronization as well as calls.
    ///
    /// Recorded because a clean validation log means two quite different things
    /// depending on it, and nothing else distinguishes them: a run with only
    /// core validation reports every call well formed and says nothing at all
    /// about whether one access was ordered against the next.
    sync_validation: bool,
    // Declaration order is destruction order: the device must outlive nothing
    // and the instance must outlive the device, so Drop tears down in reverse.
    // The allocator must release its memory before the device goes away, which
    // is why it is an Option -- Drop takes it and drops it explicitly first.
    pub(crate) allocator: Option<gpu_allocator::vulkan::Allocator>,
    /// The blocks it gave back that are kept for a while.
    pub(crate) emptied: Option<crate::emptied::Emptied>,
    memory_used: emblema_hal::MemoryUse,
    memory_peak: emblema_hal::MemoryUse,
    /// The most [`Self::memory_reserved`] has been.
    pub(crate) reserved_peak: u64,
    /// The size of the block an image is placed in. An image larger than half
    /// of it, or a quarter for one made to be kept, is given memory of its
    /// own: see [`Self::allocate_image`].
    pub(crate) image_block: u64,
    /// The size of the block an upload's staging is placed in.
    pub(crate) host_block: u64,
    /// How many blocks are held and how many are in use; see `held`.
    pub(crate) held: crate::held::Held,
    /// How many allocations of their own are live, and how many there may be.
    dedicated: Dedicated,
    pipelines: PipelineCache,
    command_pool: vk::CommandPool,
    /// Command buffers nothing is executing, for the next to record into.
    spare_commands: std::cell::RefCell<Vec<vk::CommandBuffer>>,
    /// The entry points a completion fence is exported through, loaded once.
    sync_fd: std::cell::OnceCell<ash::khr::external_semaphore_fd::Device>,
    device: ash::Device,
    physical_device: vk::PhysicalDevice,
    queue: vk::Queue,
    queue_family_index: u32,
    capabilities: Capabilities,
    /// Texture sampling objects, built the first time anything samples.
    ///
    /// Lazy rather than eager because a context that never draws an image
    /// should not allocate a sampler, a layout, and a one-pixel texture to sit
    /// unused -- and every context created by a test that only fills shapes is
    /// exactly that.
    descriptor_layout: Option<vk::DescriptorSetLayout>,
    /// Built on the first batch, like the sampling layout above it.
    material_layout: Option<vk::DescriptorSetLayout>,
    /// Fragment modules a caller registered, by the index they were given.
    ///
    /// Kept by the context rather than traveling with a batch because
    /// registering one leads to a pipeline, and a pipeline outlives every draw
    /// that uses it. The payload is kept rather than the module: a module is
    /// consumed by pipeline creation, and the same program may be needed again
    /// for a different blend, sample count or clip role.
    runtime_programs: Vec<Vec<u32>>,
    /// The device's limits, read once: they cannot change, and reading
    /// them is a call into the driver that a caller checking every draw
    /// against them would make for every draw. Its
    /// `minUniformBufferOffsetAlignment` sets the stride between one draw's
    /// paint and the next.
    limits: vk::PhysicalDeviceLimits,
    sampler: Option<vk::Sampler>,
    /// The nearest-filtering sampler a draw binds when it samples a 32-bit
    /// float image the device cannot filter: made on first use, as the
    /// linear one is.
    nearest_sampler: Option<vk::Sampler>,
    /// The base-level nearest sampler: what a draw asking for nearest reads
    /// binds, and what every set binds for the destination read
    /// (`sampling::DESTINATION_SAMPLER_BINDING`). See
    /// `sampling::create_base_nearest_sampler`. Made with the placeholder set,
    /// so in practice with the first draw.
    base_nearest_sampler: Option<vk::Sampler>,
    placeholder: Option<crate::resource::VulkanTexture>,
    /// Pool, view and set for the placeholder, owned by the context rather than
    /// by a submission so that a deferred submission may use it: a per-
    /// submission pool would have to survive until a fence the caller retires
    /// whenever it chooses.
    placeholder_binding: Option<(vk::DescriptorPool, vk::ImageView, vk::DescriptorSet)>,
    /// Multisample color buffers and stencil buffers between the submissions
    /// that use them. See `kept.rs`.
    pub(crate) kept_color: crate::kept::Kept<crate::kept::ColorKey, crate::kept::ColorBuffer>,
    /// Reads the device or their handles have not finished with. See
    /// `readback.rs`.
    pub(crate) reads: Vec<crate::readback::InFlight>,
    /// The target sizes whose pass buffers a caller holds, and the bytes of
    /// their texels; see [`Self::hold_pass_buffers`].
    pub(crate) held_sizes: Vec<(emblema_hal::Extent2D, u32, emblema_hal::PassBufferWatch)>,
    /// Upload buffers no submission is using, kept for the next of their size.
    pub(crate) staged: crate::staged::Idle<crate::render::StagedBuffer>,
    /// The last readback's buffer, kept for the next.
    pub(crate) readback: crate::staged::Readback<crate::render::StagedBuffer>,
    pub(crate) kept_stencil:
        crate::kept::Kept<crate::kept::StencilKey, crate::stencil::StencilBuffer>,
    /// Descriptor sets between the submissions that use them. See `sets.rs`.
    pub(crate) kept_sets: crate::sets::KeptSets,
    enabled_extensions: HashSet<String>,
    /// The instance extensions the instance was made with.
    instance_extensions: HashSet<String>,
    /// What `gpu` keeps between draws.
    #[cfg(feature = "gpu")]
    pub(crate) gpu: crate::gpu::State,
    /// A test's stand-in for a device that does not finish; see
    /// `gpu_time_out_waits`. Unarmed, and never locked, outside a test.
    #[cfg(feature = "gpu")]
    pub(crate) stalled: Stalled,
    /// See [`Self::lazily_allocated_pass_buffer_bytes`].
    pub(crate) lazy_pass_bytes: u64,
    /// The device was made with `independentBlend`.
    #[cfg(feature = "gpu")]
    pub(crate) independent_blend: bool,
    /// A stencil write mask is honored; see [`Workaround::RefuseStencilWriteMasks`].
    #[cfg(feature = "gpu")]
    pub(crate) stencil_write_mask: bool,
    /// Each face's stencil write mask is its own; see
    /// [`Workaround::RefuseSeparateStencilWriteMasks`].
    #[cfg(feature = "gpu")]
    pub(crate) stencil_write_mask_per_face: bool,
    /// A barrier that ends a submission is lost before the next; see
    /// [`Workaround::RepeatPendingBarriers`].
    #[cfg(feature = "gpu")]
    pub(crate) loses_pending_barriers: bool,
    /// A vertex stage can read a texture made as a render target; see
    /// [`Workaround::RefuseVertexReadsOfTargets`].
    #[cfg(feature = "gpu")]
    pub(crate) vertex_reads_render_targets: bool,
    /// The built-in shader samples its destination rather than fetching it; see
    /// [`Workaround::SampleDestination`].
    pub(crate) samples_destination: bool,
    /// Whether a clip's mask has a fragment stage all the same; see
    /// [`Workaround::ShadeStencilMasks`].
    pub(crate) shades_masks: bool,
    /// See [`Workaround::SplitCopiesOntoTiles`].
    pub(crate) splits_copies_onto_tiles: bool,
    /// See [`Workaround::SplitLongSubmissions`].
    pub(crate) splits_long_submissions: bool,
    /// Recorded and not submitted: the next submission takes them. See
    /// `crate::recorded`. In a cell because some submissions have the context
    /// shared.
    pub(crate) pending: std::cell::RefCell<Vec<crate::recorded::Recorded>>,
    /// How many times this context has reached the queue; see
    /// [`Self::submissions`].
    pub(crate) submitted: std::cell::Cell<u64>,
    /// Why recordings were given up in a call that returns no error, for the
    /// next submission to return: see [`Self::finish_recorded_or_tell_later`].
    pub(crate) untold: std::cell::RefCell<Option<Error>>,
    /// Submitted and waited for, and not released yet.
    pub(crate) finished: std::cell::RefCell<Vec<crate::recorded::Recorded>>,
    /// What is drawn into an imported dma-buf is in its memory; see
    /// [`Workaround::RefuseDrawsIntoImports`].
    #[cfg(all(unix, feature = "dma-buf"))]
    pub(crate) draws_reach_imports: bool,
    /// What this context runs at; see [`ApiVersion`].
    api_version: ApiVersion,
    /// Whether the device has been lost; see [`Self::is_lost`].
    ///
    /// Set through `&self`, since the calls that find a loss include ones
    /// taking it. Atomic rather than a `Cell`, which would serve while the
    /// context is not `Sync`, so that this flag is not one more reason for it
    /// not to be; a load costs the same.
    lost: std::sync::atomic::AtomicBool,
    /// The device's tag, which every handle made from it carries; see
    /// `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
    /// What the device was made with, to make it again; see
    /// [`Self::recover`].
    recipe: Recipe,
    /// See [`Self::driver_version`].
    driver_version: [u32; 3],
    /// See [`Self::workarounds`].
    workarounds: Vec<Decision>,
    /// What destroys `device`, and the instance and its messenger after it,
    /// when the last to share it lets go; see `crate::owner`. `device` and
    /// `instance` here are the same two, to call through.
    pub(crate) owner: Arc<DeviceOwner>,
    /// Devices lost and replaced by [`Self::recover`], each kept until no
    /// handle made from it is left; see `crate::generation`.
    retired: Vec<VulkanContext>,
    instance: ash::Instance,
    _entry: ash::Entry,
}

impl VulkanContext {
    /// Create a context, selecting a physical device by preference.
    pub fn new(preference: DevicePreference) -> Result<Self> {
        Self::with_config(ContextConfig {
            device: preference,
            validation: false,
            ..Default::default()
        })
    }

    /// Create a context with explicit configuration.
    pub fn with_config(config: ContextConfig) -> Result<Self> {
        Self::with_memory(config, emblema_hal::MemoryBlocks::default())
    }

    /// Create a context that takes its memory in blocks of these sizes.
    ///
    /// Beside [`ContextConfig`] and not in it: a field added there would
    /// break whoever writes one out in full.
    pub fn with_memory(config: ContextConfig, blocks: emblema_hal::MemoryBlocks) -> Result<Self> {
        let environment = Workarounds::from_environment()?;
        let preference = config.device;
        let entry = loader()?;

        // The highest the loader, this build and the cap all allow. Asking
        // for more than a device has is allowed and costs nothing: each
        // device then runs at the lower of the two. A loader that cannot say
        // is a 1.0 loader.
        let loader = unsafe { entry.try_enumerate_instance_version() }
            .ok()
            .flatten()
            .map_or(ApiVersion::V1_0, ApiVersion::from_raw);
        let instance_version = loader
            .min(ApiVersion::HIGHEST)
            .min(config.max_api_version.unwrap_or(ApiVersion::HIGHEST));
        let app_name =
            CString::new("emblema").expect("no interior NUL in an extension or layer name");
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .engine_name(&app_name)
            .api_version(instance_version.raw());

        // The layer and the debug-utils extension are only requested when both
        // are actually present, so asking for validation on a machine without
        // the SDK degrades to running without it rather than failing to start.
        let want_validation = config.validation
            && layer_available(&entry, VALIDATION_LAYER)
            && instance_extension_available(&entry, "VK_EXT_debug_utils");

        let layer_name =
            CString::new(VALIDATION_LAYER).expect("no interior NUL in an extension or layer name");
        let layer_ptrs: Vec<*const c_char> = if want_validation {
            vec![layer_name.as_ptr()]
        } else {
            Vec::new()
        };
        // Surface extensions are requested wherever the loader offers them, so
        // that a caller who later wants to present into a window finds the
        // instance already able to. Enabling one that goes unused costs
        // nothing; discovering it was missing costs recreating the instance,
        // and by then the device and every resource on it exist too.
        let mut instance_extensions: Vec<CString> = Vec::new();
        if want_validation {
            instance_extensions.push(
                CString::new("VK_EXT_debug_utils")
                    .expect("no interior NUL in an extension or layer name"),
            );
            // Carries the request for synchronization validation below. Its
            // absence is not fatal: the chained struct is then ignored and what
            // is lost is the extra checking rather than the instance.
            if layer_extension_available(&entry, VALIDATION_LAYER, "VK_EXT_validation_features") {
                instance_extensions.push(
                    CString::new("VK_EXT_validation_features")
                        .expect("no interior NUL in an extension or layer name"),
                );
            }
        }
        for &name in surface_extensions() {
            if instance_extension_available(&entry, name) {
                instance_extensions.push(
                    CString::new(name).expect("no interior NUL in an extension or layer name"),
                );
            }
        }
        // Portability drivers enumerated too, wherever the loader can. Not for
        // what they draw with -- KosmicKrisp is an ordinary driver and needs
        // none of this -- but because the loader's extension list is every
        // driver's, a portability driver's included, while the drivers an
        // instance gets exclude those unless this is asked for. LunarG's macOS
        // SDK installs MoltenVK beside KosmicKrisp, MoltenVK offers the
        // headless surface and KosmicKrisp does not, so the surface loop above
        // asked for an extension the instance then refused, and no context
        // could be made on that Mac at all. With it, the two agree, and
        // `select_physical_device` prefers the conformant driver.
        let portability = instance_extension_available(&entry, PORTABILITY_ENUMERATION);
        if portability {
            instance_extensions.push(
                CString::new(PORTABILITY_ENUMERATION)
                    .expect("no interior NUL in an extension or layer name"),
            );
            // What `VK_KHR_portability_subset`, which such a device is made
            // with, depends on below 1.1, where it is not yet core. A context
            // capped at 1.0 on MoltenVK would otherwise make a device the
            // specification calls invalid.
            if instance_version < ApiVersion::V1_1
                && instance_extension_available(&entry, PROPERTIES_2)
            {
                instance_extensions.push(
                    CString::new(PROPERTIES_2)
                        .expect("no interior NUL in an extension or layer name"),
                );
            }
        }
        let ext_ptrs: Vec<*const c_char> = instance_extensions.iter().map(|s| s.as_ptr()).collect();
        let instance_extensions_enabled: HashSet<String> = instance_extensions
            .iter()
            .map(|name| name.to_string_lossy().into_owned())
            .collect();

        // Synchronization validation, which the layer does not do by default.
        // Core validation checks that each call is well formed; this checks
        // that one access is ordered against the next -- a missing barrier, a
        // read of an image the GPU has not finished writing. That is the class
        // of mistake this renderer is most exposed to, because it synchronizes
        // explicitly rather than through a driver that hides it, and the class
        // whose symptom is a correct picture on the device it was written on
        // and a wrong one elsewhere.
        // Asked of the layer, not of the loader. `VK_EXT_validation_features` is
        // the validation layer's own extension, so enumerating without naming
        // the layer does not find it -- which reads as "unavailable" on a
        // machine where it is installed and working.
        let sync_validation_available = want_validation
            && layer_extension_available(&entry, VALIDATION_LAYER, "VK_EXT_validation_features");
        // Synchronization only. Best-practices checking is worth running by
        // hand and was -- it is what found the barrier scopes -- but it is not
        // left on: much of its advice is vendor-specific, so a suite that
        // failed on it would fail on somebody else's GPU for reasons that are
        // not defects.
        let sync_validation = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
        let mut validation_features =
            vk::ValidationFeaturesEXT::default().enabled_validation_features(&sync_validation);

        let mut create_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_layer_names(&layer_ptrs)
            .enabled_extension_names(&ext_ptrs);
        if portability {
            create_info = create_info.flags(vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR);
        }
        if sync_validation_available {
            create_info = create_info.push_next(&mut validation_features);
        }
        let instance = unsafe { entry.create_instance(&create_info, None) }
            .map_err(|e| backend_err("create_instance", e))?;

        let validation_log = Arc::new(ValidationLog::default());
        // From here on a failure's way out destroys the instance.
        let mut owner = InstanceOwner {
            instance: instance.clone(),
            messenger: None,
            _log: validation_log.clone(),
            _entry: entry.clone(),
        };
        if want_validation {
            let loader = ash::ext::debug_utils::Instance::new(&entry, &instance);
            let info = validation::messenger_create_info()
                .user_data(Arc::as_ptr(&validation_log) as *mut std::ffi::c_void);
            let messenger = unsafe { loader.create_debug_utils_messenger(&info, None) }
                .map_err(|e| backend_err("create_debug_utils_messenger", e))?;
            owner.messenger = Some((loader, messenger));
        }

        let physical_device = select_physical_device(&instance, preference, instance_version)?;

        Self::finish(
            entry,
            Arc::new(owner),
            instance_extensions_enabled,
            physical_device,
            validation_log,
            sync_validation_available,
            Recipe {
                withheld: config.withheld,
                robust_buffer_access: config.robust_buffer_access,
                workarounds: config.workarounds,
                environment,
                instance_version,
                blocks,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    /// Make the device, on an instance that already exists.
    ///
    /// A failure drops the share of the instance it was given. A new
    /// context's is the only one, and the instance goes; a recovering one
    /// goes on using the instance, and has its own.
    fn finish(
        entry: ash::Entry,
        instance_owner: Arc<InstanceOwner>,
        instance_extensions_enabled: HashSet<String>,
        physical_device: vk::PhysicalDevice,
        validation_log: Arc<ValidationLog>,
        sync_validation: bool,
        recipe: Recipe,
    ) -> Result<Self> {
        let Recipe {
            withheld,
            robust_buffer_access,
            workarounds,
            environment,
            instance_version,
            blocks,
        } = recipe;
        let instance = instance_owner.instance.clone();
        let mut available = device_extensions(&instance, physical_device)?;

        // Request every extension the device offers that anything here can use.
        // Enabling one that goes unused costs nothing; discovering later that it
        // was not enabled costs a device recreation.
        let wanted = [
            ext::EXTERNAL_MEMORY_DMA_BUF,
            ext::QUEUE_FAMILY_FOREIGN,
            ext::EXTERNAL_MEMORY_FD,
            ext::IMAGE_DRM_FORMAT_MODIFIER,
            ext::EXTERNAL_FENCE_FD,
            ext::EXTERNAL_SEMAPHORE_FD,
            ext::PHYSICAL_DEVICE_DRM,
            ext::BLEND_OPERATION_ADVANCED,
            ext::SWAPCHAIN,
            ext::EXTENDED_DYNAMIC_STATE,
            ext::EXTENDED_DYNAMIC_STATE_2,
            ext::PUSH_DESCRIPTOR,
            ext::PIPELINE_ROBUSTNESS,
            ext::DYNAMIC_RENDERING,
        ];
        // Taken out of what the device *offers*, before anything asks for it, so
        // everything downstream follows on its own: the probe below reports false
        // because the extension is not enabled, the device is created without the
        // feature it backs, and `enabled_extensions` -- which some paths consult
        // instead of the capability -- agrees with all of it.
        for capability in emblema_hal::Capability::ALL {
            if withheld.contains(capability) {
                for name in withheld_extensions(capability) {
                    available.remove(*name);
                }
            }
        }

        // A 1.0 device -- PanVK on a Mali-G52 is one -- has neither
        // `vkGetPhysicalDeviceFeatures2` nor the feature chain, and every
        // extension in `NEEDS_1_1` needs one or the other. So such a device is
        // made without them and its core features go through
        // `pEnabledFeatures`.
        let api = effective_version(&instance, physical_device, instance_version);
        let device_1_1 = api >= ApiVersion::V1_1;
        if !device_1_1 {
            for name in NEEDS_1_1 {
                available.remove(*name);
            }
        }
        let mut enabled = resolve_extensions(&wanted, &available, api);
        // What 1.1 made core and a 1.0 device has by name only: the `gpu`
        // module's caller turns its viewport over with it.
        if !device_1_1 && available.contains(ext::MAINTENANCE1) {
            enabled.insert(ext::MAINTENANCE1.to_string());
        }
        // Required wherever offered, so never subject to `wanted` or to
        // withholding.
        if available.contains(ext::PORTABILITY_SUBSET) {
            enabled.insert(ext::PORTABILITY_SUBSET.to_string());
        }
        let (driver_version, workarounds) =
            crate::workarounds::decide(&instance, physical_device, api, workarounds, environment);
        let on = |workaround| emblema_hal::workarounds::is_active(&workarounds, workaround);
        let advanced_blend = !on(Workaround::AvoidAdvancedBlend)
            && probe_advanced_blend(&instance, physical_device, &enabled);
        let gpu = probe_gpu_features(
            &instance,
            physical_device,
            &enabled,
            withheld,
            robust_buffer_access,
            on(Workaround::RefuseSubresourceLoads),
            api,
        );
        // Only the `gpu` module's passes have more than one color attachment.
        let independent_blend = cfg!(feature = "gpu")
            && unsafe { instance.get_physical_device_features(physical_device) }.independent_blend
                == vk::TRUE;
        // What 1.3 made core comes from core there, and from its extension
        // below, so each feature struct is chained from one place only.
        let core_1_3 = api >= ApiVersion::V1_3;

        let queue_family_index = select_queue_family(&instance, physical_device)?;

        let enabled_cstrings: Vec<CString> = enabled
            .iter()
            .map(|s| CString::new(s.as_str()).expect("no interior NUL in an extension name"))
            .collect();
        let enabled_ptrs: Vec<*const c_char> =
            enabled_cstrings.iter().map(|s| s.as_ptr()).collect();

        let priorities = [1.0f32];
        let queue_info = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_index)
            .queue_priorities(&priorities);
        let queue_infos = [queue_info];
        let mut device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&enabled_ptrs);

        // Coherent advanced blending has to be asked for at device creation.
        // Without it, overlapping draws in one pass need an explicit barrier
        // between them; the pipeline below refuses the modes outright unless
        // this came back enabled, so there is no path where a batch silently
        // reads a destination another draw has not finished writing.
        let mut advanced_features = vk::PhysicalDeviceBlendOperationAdvancedFeaturesEXT::default()
            .advanced_blend_coherent_operations(true);
        if advanced_blend {
            device_info = device_info.push_next(&mut advanced_features);
        }
        // Core features through the 1.1 chain rather than `pEnabledFeatures`,
        // so the extension features below can ride the same chain. Only what
        // the probe found and nothing was withheld from: a feature enabled is
        // a feature a pipeline may use.
        let core = vk::PhysicalDeviceFeatures::default()
            .robust_buffer_access(gpu.robust_buffer_access)
            .fill_mode_non_solid(gpu.fill_mode_non_solid)
            .sampler_anisotropy(gpu.max_sampler_anisotropy > 0)
            .independent_blend(independent_blend);
        let mut core_features = vk::PhysicalDeviceFeatures2::default().features(core);
        if device_1_1 {
            device_info = device_info.push_next(&mut core_features);
        } else {
            device_info = device_info.enabled_features(&core);
        }
        // Core in 1.3 with no feature to enable; the extension's below it.
        let mut dynamic_state = vk::PhysicalDeviceExtendedDynamicStateFeaturesEXT::default()
            .extended_dynamic_state(true);
        if gpu.extended_dynamic_state && !core_1_3 {
            device_info = device_info.push_next(&mut dynamic_state);
        }
        let mut dynamic_state2 = vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT::default()
            .extended_dynamic_state2(true);
        if gpu.extended_dynamic_state2 && !core_1_3 {
            device_info = device_info.push_next(&mut dynamic_state2);
        }
        // The 1.3 struct, or the extension's: a device may not be given both.
        let mut features_1_3 =
            vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
        let mut dynamic_rendering =
            vk::PhysicalDeviceDynamicRenderingFeatures::default().dynamic_rendering(true);
        if gpu.dynamic_rendering {
            if core_1_3 {
                device_info = device_info.push_next(&mut features_1_3);
            } else {
                device_info = device_info.push_next(&mut dynamic_rendering);
            }
        }
        let mut robustness =
            vk::PhysicalDevicePipelineRobustnessFeaturesEXT::default().pipeline_robustness(true);
        if gpu.pipeline_robustness {
            device_info = device_info.push_next(&mut robustness);
        }

        let device = unsafe { instance.create_device(physical_device, &device_info, None) }
            .map_err(|e| backend_err("create_device", e))?;
        // From here on a failure's way out destroys the device, which a
        // recovering context needs: it tries again on the same instance.
        let owner = Arc::new(DeviceOwner {
            lost: Default::default(),
            device: device.clone(),
            instance: instance_owner,
        });

        let queue = unsafe { device.get_device_queue(queue_family_index, 0) };
        let mut capabilities =
            detect_capabilities(&instance, physical_device, &enabled, advanced_blend, gpu);
        // Covers what the subtraction above cannot: a capability read from a
        // format query rather than from an extension. Idempotent, so the fields
        // already false because their extension was left out stay false.
        withheld.apply_to(&mut capabilities);
        capabilities.mixed_blend_factors &= !on(Workaround::AvoidMixedBlendFactors);

        // The allocator sizes a block by its memory type: the host's size for
        // a type the host can map, the device's for one it cannot. A device
        // whose textures cannot reach a type of the second kind, V3D's one
        // type or lavapipe's, would take them from host blocks, and with a
        // small host size give every texture larger than it an allocation of
        // its own, made in the frame that first draws with it. There the
        // larger size is both.
        //
        // Which types a texture can reach, not which the device lists: an
        // Android emulator's gfxstream over SwiftShader lists a device-only
        // type that no color image may use, and its textures took host blocks
        // (#462).
        let (blocks, image_block) = {
            // SAFETY: the instance and the physical device are live.
            let memory = unsafe { instance.get_physical_device_memory_properties(physical_device) };
            let device_only = textures_reach_device_only_memory(&device, &memory);
            if device_only {
                (blocks, allocator_block(blocks.device))
            } else {
                let host = blocks.host.max(blocks.device);
                let blocks = emblema_hal::MemoryBlocks {
                    device: blocks.device,
                    host,
                };
                (blocks, allocator_block(host))
            }
        };

        let host_block = allocator_block(blocks.host);

        // Before the allocator, to be dropped after it.
        // SAFETY: the instance and the physical device are live.
        let memory = unsafe { instance.get_physical_device_memory_properties(physical_device) };
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE;
        // Only as many as the device has: a driver leaves the rest as it was.
        let types = memory.memory_types_as_slice().iter().map(|of| {
            let heap = memory.memory_heaps_as_slice().get(of.heap_index as usize);
            let block = if of.property_flags.contains(host) {
                host_block
            } else {
                allocator_block(blocks.device)
            };
            crate::emptied::Type::new(block, of.heap_index, heap.map_or(0, |heap| heap.size))
        });
        let types = types.collect();
        let (emptied, through) = crate::emptied::Emptied::new(&device, types);
        let allocator =
            gpu_allocator::vulkan::Allocator::new(&gpu_allocator::vulkan::AllocatorCreateDesc {
                instance: instance.clone(),
                device: through,
                physical_device,
                debug_settings: Default::default(),
                buffer_device_address: false,
                // Fixed, not growing: when a second block is made is then a
                // matter of what has been allocated and not of how many
                // blocks came before.
                allocation_sizes: gpu_allocator::AllocationSizes::new(blocks.device, blocks.host),
            })
            .map_err(|e| Error::Backend {
                backend: "vulkan",
                detail: format!("allocator: {e}"),
            });
        let allocator = allocator?;

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family_index)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // Failing drops the allocator and then the device: the reverse of the
        // order they were made in.
        let command_pool = unsafe { device.create_command_pool(&pool_info, None) }
            .map_err(|e| backend_err("create_command_pool", e))?;

        let limits = unsafe { instance.get_physical_device_properties(physical_device) }.limits;
        if reports_update_after_bind_below_ordinary(&instance, physical_device, api, &limits) {
            validation_log.excuse_update_after_bind(
                "this device reports an UpdateAfterBind limit below its ordinary \
                 counterpart and offers no descriptor indexing; nothing here updates \
                 a set after binding",
            );
        }

        Ok(Self {
            validation_log,
            sync_validation,
            allocator: Some(allocator),
            emptied: Some(emptied),
            memory_used: emblema_hal::MemoryUse::default(),
            memory_peak: emblema_hal::MemoryUse::default(),
            reserved_peak: 0,
            image_block,
            host_block,
            held: crate::held::Held::default(),
            // Core from 1.1. Before it the allocation would name a structure
            // from an extension this context did not enable.
            dedicated: Dedicated {
                live: 0,
                limit: if api >= ApiVersion::V1_1 {
                    limits.max_memory_allocation_count / 2
                } else {
                    0
                },
            },
            pipelines: PipelineCache::default(),
            command_pool,
            spare_commands: std::cell::RefCell::new(Vec::new()),
            sync_fd: std::cell::OnceCell::new(),
            device,
            physical_device,
            queue,
            queue_family_index,
            capabilities,
            descriptor_layout: None,
            material_layout: None,
            runtime_programs: Vec::new(),
            limits,
            sampler: None,
            nearest_sampler: None,
            base_nearest_sampler: None,
            placeholder: None,
            placeholder_binding: None,
            kept_color: crate::kept::Kept::default(),
            staged: crate::staged::Idle::default(),
            readback: crate::staged::Readback::default(),
            reads: Vec::new(),
            held_sizes: Vec::new(),
            kept_stencil: crate::kept::Kept::default(),
            kept_sets: crate::sets::KeptSets::default(),
            enabled_extensions: enabled,
            instance_extensions: instance_extensions_enabled,
            #[cfg(feature = "gpu")]
            gpu: crate::gpu::State::default(),
            #[cfg(feature = "gpu")]
            stalled: Stalled::default(),
            lazy_pass_bytes: 0,
            #[cfg(feature = "gpu")]
            independent_blend,
            #[cfg(feature = "gpu")]
            stencil_write_mask: !on(Workaround::RefuseStencilWriteMasks),
            #[cfg(feature = "gpu")]
            stencil_write_mask_per_face: !on(Workaround::RefuseSeparateStencilWriteMasks),
            #[cfg(feature = "gpu")]
            loses_pending_barriers: on(Workaround::RepeatPendingBarriers),
            #[cfg(feature = "gpu")]
            vertex_reads_render_targets: !on(Workaround::RefuseVertexReadsOfTargets),
            samples_destination: on(Workaround::SampleDestination),
            shades_masks: on(Workaround::ShadeStencilMasks),
            splits_copies_onto_tiles: on(Workaround::SplitCopiesOntoTiles),
            splits_long_submissions: on(Workaround::SplitLongSubmissions),
            pending: Default::default(),
            untold: Default::default(),
            submitted: Default::default(),
            finished: Default::default(),
            #[cfg(all(unix, feature = "dma-buf"))]
            draws_reach_imports: !on(Workaround::RefuseDrawsIntoImports),
            api_version: api,
            recipe,
            driver_version,
            workarounds,
            owner,
            retired: Vec::new(),
            lost: std::sync::atomic::AtomicBool::new(false),
            generation: crate::generation::first(),
            instance,
            _entry: entry,
        })
    }

    /// Whether the device has been lost.
    ///
    /// A device is lost when the driver says so -- after a GPU reset, most
    /// often a shader that never finished -- and is never found again: every
    /// object made from it is invalid, and nothing more can be done with it
    /// but destroy them. From the first [`Error::DeviceLost`] this context
    /// returns, each of its calls that would use the device returns it again
    /// without asking the driver, so nothing waits on hardware that will not
    /// answer. Destroying still works, and is what a caller does next, as do
    /// retiring a fence or a submission, which release what they held, and
    /// [`Self::pipeline_cache_data`], which reads what the driver already has.
    ///
    /// A [`crate::VulkanFence`] holds the device itself and does not see the
    /// mark: waiting on one asks the driver, which answers a lost device
    /// with [`Error::DeviceLost`] or, where this context only marked it
    /// lost, with the truth.
    ///
    /// A loss that such a fence, a [`crate::PendingRead`] or a
    /// `gpu::SubmissionWaiter` was told of, on whatever thread, is recorded by
    /// this, the first time, with a wait for the device, which needs the queue
    /// to itself as the one in [`Self::mark_lost`] does.
    pub fn is_lost(&self) -> bool {
        if self.lost.load(std::sync::atomic::Ordering::Acquire) {
            return true;
        }
        let seen = self.owner.lost.seen();
        if seen {
            self.record_loss();
        }
        seen
    }

    /// Record that the device has been lost, where the loss was seen
    /// somewhere this context could not see it.
    ///
    /// A presenter's own `vkQueuePresentKHR`, a raw fence the caller made and
    /// waited on, or a test making a loss that no driver will make on demand.
    /// After this, the context behaves exactly as it does after finding the
    /// loss itself; see [`Self::is_lost`]. There is no way back short of
    /// making the device again.
    ///
    /// The first time, it waits for the device to be idle. On a device that
    /// really is lost the wait returns -- the specification requires that of
    /// every wait on a lost device -- since nothing will run again; on one
    /// that is not -- a test, or a loss reported in error --
    /// work already submitted is still running, and destroying what it uses,
    /// which a caller does next, would be destroying it under the device.
    /// Waiting makes "a lost device has finished everything" true either way.
    ///
    /// The wait needs the queue to itself. Nothing in this crate uses it from
    /// another thread, but [`Self::raw_queue`] is public: a caller submitting
    /// on it from a thread of its own must not do so while this runs.
    pub fn mark_lost(&self) {
        if self.lost.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        // SAFETY: the context is not `Sync`, so no other call of its can be
        // using the queue, which this needs externally synchronized. The
        // result is ignored: a loss is what is being recorded, and a device
        // that answers with one has nothing running.
        let _ = unsafe { crate::fence::idle(&self.device) };
        self.stop_keeping_blocks();
    }

    /// Gives back the blocks kept with nothing in them, and every later one
    /// as it empties: the device is lost, and its next frame is another's.
    fn stop_keeping_blocks(&self) {
        if let Some(emptied) = &self.emptied {
            emptied.stop();
        }
    }

    /// [`Self::mark_lost`], where the driver has said so itself. Nothing will
    /// run again then, whatever it answers to the wait, so it is asked once.
    fn record_loss(&self) {
        if !self.lost.swap(true, std::sync::atomic::Ordering::AcqRel) {
            // SAFETY: as in `mark_lost`.
            let _ = unsafe { self.device.device_wait_idle() };
            self.stop_keeping_blocks();
        }
    }

    /// Make the device again, after a loss, and go on drawing.
    ///
    /// The new device is made on the same physical device, with the same
    /// configuration, on the instance this context already has -- so a
    /// surface made from the instance survives. What the context made for
    /// itself is made again as it is needed: pipelines, descriptor layouts,
    /// samplers, the placeholder. Programs registered with
    /// [`Self::register_program`] keep their names. The driver's pipeline
    /// cache is carried over where the lost device still gives it up, which
    /// it should, since it is host memory; where it does not, pipelines are
    /// compiled again.
    ///
    /// What the caller made from the lost device is not made again. Every
    /// texture, fence, imported image and `gpu` object from before is refused
    /// by every call that would use it, with [`Error::DeviceLost`], and is
    /// still the caller's to destroy, which goes to the lost device that made
    /// it. That device is kept until nothing of it is left, then destroyed;
    /// [`Self::retired_devices`] says how many are still held. An image
    /// wrapped with [`crate::VulkanTexture::wrap_image`] carries no device and
    /// is not refused: the caller that wrapped it knows which device it came
    /// from.
    ///
    /// A presenter's swapchain was made on the lost device too, and is refused
    /// after this as the caller's handles are: destroy the presenter and make
    /// it again on the same surface. Anything the caller made itself from
    /// [`Self::raw_device`] is the caller's to account for.
    ///
    /// Until the caller has destroyed what it made before, the lost device's
    /// memory is still held, beside the new device's, and
    /// [`Self::memory_used`] counts only the new one's. On a board with little
    /// to spare, destroy the old handles before recovering, which a lost
    /// context allows, rather than after.
    ///
    /// A context that is not lost is marked lost first, which waits for its
    /// device to be idle; see [`Self::mark_lost`]. On failure the context is
    /// lost either way, and recovering can be tried again.
    pub fn recover(&mut self) -> Result<()> {
        self.mark_lost();
        let cache = self.pipeline_cache_data().ok();
        let mut next = Self::finish(
            self._entry.clone(),
            self.owner.instance.clone(),
            self.instance_extensions.clone(),
            self.physical_device,
            self.validation_log.clone(),
            self.sync_validation,
            self.recipe,
        )?;
        next.generation = crate::generation::after(&self.generation);
        // Best effort: a cache the new device refuses costs compile time, not
        // correctness, and `load_pipeline_cache` checks the header itself.
        if let Some(data) = cache {
            let _ = next.load_pipeline_cache(&data);
        }
        next.runtime_programs = self.runtime_programs.clone();

        // Both hold the instance and its messenger, which go with the last.
        let mut old = std::mem::replace(self, next);
        self.retired = std::mem::take(&mut old.retired);
        // The new device is asked for what the lost one was: a block it
        // cannot make is one fewer held and not a failed recovery.
        let held = old.asked_memory_blocks();
        self.held_sizes = std::mem::take(&mut old.held_sizes);
        old.release_held();
        let _ = self.hold_memory_blocks(held);
        self.retired.push(old);
        self.prune_retired();
        Ok(())
    }

    /// How many times this context has made its device again: zero until
    /// the first [`Self::recover`].
    ///
    /// For a presenter generic over the HAL, which has no [`DeviceToken`]:
    /// one that notes this when it makes its buffers knows, by a different
    /// count later, that they were made on a device since replaced.
    pub fn recoveries(&self) -> u64 {
        self.generation.number
    }

    /// The device this context has now; see [`DeviceToken`].
    pub fn device_token(&self) -> DeviceToken {
        DeviceToken(self.generation.clone())
    }

    /// Whether `token` names this context's device now, which after a
    /// [`Self::recover`] it does not for a token taken before.
    pub fn has_device(&self, token: &DeviceToken) -> bool {
        Arc::ptr_eq(&token.0, &self.generation)
    }

    /// The device `token` names, and its queue: this context's own, or one a
    /// recovery replaced and that something still holds.
    ///
    /// For releasing what was made on a replaced device through that device.
    /// `None` only for a token from another context.
    pub fn device_by_token(&self, token: &DeviceToken) -> Option<(&ash::Device, vk::Queue)> {
        if Arc::ptr_eq(&token.0, &self.generation) {
            return Some((&self.device, self.queue));
        }
        self.retired
            .iter()
            .find(|r| Arc::ptr_eq(&token.0, &r.generation))
            .map(|r| (&r.device, r.queue))
    }

    /// Wrap an image this backend did not create, as made on this context's
    /// device.
    ///
    /// [`crate::VulkanTexture::wrap_image`], but carrying this device's tag, so the
    /// image is refused after a [`Self::recover`] as a texture made here is. A
    /// swapchain image is the case: the swapchain was made on this device and
    /// is gone with it. Destroying the result releases nothing, as there.
    pub fn wrap_image(
        &self,
        image: vk::Image,
        extent: emblema_hal::Extent2D,
        format: emblema_hal::PixelFormat,
        layout: vk::ImageLayout,
    ) -> crate::resource::VulkanTexture {
        let mut texture = crate::resource::VulkanTexture::wrap_image(image, extent, format, layout);
        texture.generation = Some(self.generation.clone());
        texture
    }

    /// How many lost devices this context still holds, for handles of theirs
    /// not yet destroyed.
    ///
    /// Zero once the caller has destroyed everything it made before each
    /// recovery. A count that never falls is handles leaked: each keeps its
    /// device, and that device's memory, until the context goes.
    pub fn retired_devices(&self) -> usize {
        self.retired.len()
    }

    /// Which device made `handle`: this one, a retired one, or neither.
    pub(crate) fn maker(&self, handle: &(impl crate::generation::Tagged + ?Sized)) -> Maker {
        let Some(tag) = handle.generation() else {
            return Maker::This;
        };
        if Arc::ptr_eq(tag, &self.generation) {
            return Maker::This;
        }
        match self
            .retired
            .iter()
            .position(|r| Arc::ptr_eq(&r.generation, tag))
        {
            Some(index) => Maker::Retired(index),
            None => Maker::Other,
        }
    }

    /// A retired device's context, to release a handle of its own.
    pub(crate) fn retired_mut(&mut self, index: usize) -> &mut VulkanContext {
        &mut self.retired[index]
    }

    /// Release what a context holds of its own device's, so that a retired
    /// one counts only the caller's handles.
    fn release_held(&mut self) {
        self.drain_reads();
        self.discard_recorded();
        if let Some(texture) = self.placeholder.take() {
            self.destroy_texture(texture);
        }
        self.release_pass_buffers();
    }

    /// Destroy each retired device nothing of the caller's is left of.
    ///
    /// Every release this context makes does this, and so does the start of
    /// each frame, so a caller needs it only after letting go of the last
    /// thing of a lost device's without releasing it through the context --
    /// a [`DeviceToken`] dropped, a `gpu` recording dropped unsubmitted -- and
    /// wanting the device's memory back before the next frame. Free when
    /// nothing is retired.
    pub fn release_retired(&mut self) {
        if !self.retired.is_empty() {
            self.prune_retired();
        }
    }

    /// [`Self::release_retired`], unconditionally.
    ///
    /// The tag a handle carries is shared, so a retired context's own clone
    /// being the only one left is the count reaching zero. What the retired
    /// context had pooled is released first, and a `gpu` recording dropped
    /// without being submitted is collected, so neither counts.
    pub(crate) fn prune_retired(&mut self) {
        for retired in &mut self.retired {
            retired.release_pass_buffers();
            #[cfg(feature = "gpu")]
            retired.gpu_reap();
        }
        self.retired
            .retain(|retired| Arc::strong_count(&retired.generation) > 1);
    }

    /// Refuse a call that would reach a lost device.
    pub(crate) fn alive(&self) -> Result<()> {
        if self.is_lost() {
            Err(Error::DeviceLost)
        } else {
            Ok(())
        }
    }

    /// Has this context call the same device through other functions.
    #[cfg(test)]
    pub(crate) fn replace_device_functions(&mut self, device: ash::Device) {
        self.device = device;
    }

    /// A driver's error as this context's, recording a loss on the way.
    ///
    /// For the calls through which a loss arrives: a queue submission, and a
    /// wait for the device or a question to a fence. Every other driver call
    /// maps through `backend_err`, which names a loss the same way and leaves
    /// the recording to these.
    pub(crate) fn driver_err(&self, what: &str, e: vk::Result) -> Error {
        if e == vk::Result::ERROR_DEVICE_LOST {
            self.record_loss();
        }
        backend_err(what, e)
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// What was decided about each driver workaround this backend has, and why:
    /// by its registry, by [`ContextConfig::workarounds`], or by
    /// [`ENVIRONMENT`](emblema_hal::workarounds::ENVIRONMENT).
    pub fn workarounds(&self) -> &[Decision] {
        &self.workarounds
    }

    /// The driver's version as the registry compares it: `driverVersion` taken
    /// apart as `VK_MAKE_VERSION` puts one together, which a few drivers, NVIDIA's
    /// and Intel's for Windows among them, do not use.
    pub fn driver_version(&self) -> [u32; 3] {
        self.driver_version
    }

    /// This device's UUID, the stable sixteen bytes that name the GPU.
    ///
    /// What a host passes to [`DevicePreference::Uuid`] to come back to the same device, and what it
    /// compares against the UUID a compositor or another API reports -- the same bytes name the same
    /// GPU across processes, loaders and ICD order, which an enumeration index does not.
    ///
    /// Also how a host *confirms* it landed where it meant to, which matters because landing on the
    /// wrong GPU does not fail here: it fails later, at a dma-buf import, somewhere that cannot say
    /// why.
    #[must_use]
    pub fn device_uuid(&self) -> [u8; 16] {
        device_uuid(&self.instance, self.physical_device, self.api_version)
    }

    /// This device's DRM render node as `(major, minor)`, or `None` when it reports none.
    ///
    /// `None` for a driver without `VK_EXT_physical_device_drm`, and for one that has it and says it
    /// has no render node. A caller matching on a node cannot use either, so they are not
    /// distinguished -- see [`DevicePreference::RenderNode`].
    /// The API version this context runs at: the lowest of the loader's,
    /// this build's, the device's and [`ContextConfig::max_api_version`].
    /// A caller building its own passes reads this to call a feature's core
    /// entry point or its extension's.
    #[must_use]
    pub fn api_version(&self) -> ApiVersion {
        self.api_version
    }

    #[must_use]
    pub fn render_node(&self) -> Option<(i64, i64)> {
        device_render_node(&self.instance, self.physical_device, self.api_version)
    }

    /// The descriptor set layout every pipeline is built against.
    /// The layout for the set carrying a draw's paint.
    ///
    /// Lazy like the sampling layout beside it, and for the same reason: a
    /// context that never records a batch should build nothing.
    /// Register a caller's fragment program and return the name for it.
    ///
    /// Nothing is built here. A pipeline needs a render pass, a blend mode and
    /// a sample count that only a draw knows, so the payload is kept and the
    /// pipelines appear as the combinations actually used do.
    pub fn register_program(&mut self, program: &emblema_hal::RuntimeProgram) -> Result<u32> {
        self.alive()?;
        if program.spirv.is_empty() {
            return Err(emblema_hal::Error::Unsupported(
                "a runtime program needs a SPIR-V fragment module for this backend",
            ));
        }
        // The same payload gives the same name back. See the trait's note:
        // a program leads to pipelines keyed by it, so a caller registering
        // one per frame would grow the cache without bound.
        if let Some(existing) = self
            .runtime_programs
            .iter()
            .position(|held| held.as_slice() == program.spirv.as_slice())
        {
            return Ok(existing as u32);
        }
        self.runtime_programs.push(program.spirv.clone());
        Ok((self.runtime_programs.len() - 1) as u32)
    }

    /// The payload a program was registered with.
    pub(crate) fn runtime_program(&self, id: u32) -> Result<&[u32]> {
        self.runtime_programs
            .get(id as usize)
            .map(Vec::as_slice)
            .ok_or(emblema_hal::Error::Unsupported(
                "a draw names a runtime program that was never registered",
            ))
    }

    pub(crate) fn material_layout(&mut self) -> Result<vk::DescriptorSetLayout> {
        if self.material_layout.is_none() {
            self.material_layout = Some(crate::materials::create_layout(&self.device)?);
        }
        Ok(self.material_layout.expect("just created"))
    }

    /// The smallest offset a dynamic uniform buffer binding may use.
    ///
    /// Read once at creation rather than per submission: it is a property of
    /// the device, and querying it inside the record path would mean a call
    /// into the loader for a number that cannot change.
    pub(crate) fn uniform_alignment(&self) -> u64 {
        self.limits.min_uniform_buffer_offset_alignment
    }

    /// The device's limits, as they were read when the context was made.
    #[cfg(feature = "gpu")]
    pub(crate) fn limits(&self) -> &vk::PhysicalDeviceLimits {
        &self.limits
    }

    pub(crate) fn descriptor_layout(&mut self) -> Result<vk::DescriptorSetLayout> {
        if self.descriptor_layout.is_none() {
            self.descriptor_layout = Some(crate::sampling::create_descriptor_layout(&self.device)?);
        }
        Ok(self.descriptor_layout.expect("just created"))
    }

    /// The sampler every image draw uses.
    pub(crate) fn sampler(&mut self) -> Result<vk::Sampler> {
        if self.sampler.is_none() {
            self.sampler = Some(crate::sampling::create_sampler(
                &self.device,
                vk::Filter::LINEAR,
            )?);
        }
        Ok(self.sampler.expect("just created"))
    }

    /// The sampler a draw uses instead when it samples an image the device
    /// cannot filter (`Capabilities::samples_nearest`). A linear sampler on
    /// such an image is invalid, not merely blurry.
    pub(crate) fn nearest_sampler(&mut self) -> Result<vk::Sampler> {
        if self.nearest_sampler.is_none() {
            self.nearest_sampler = Some(crate::sampling::create_sampler(
                &self.device,
                vk::Filter::NEAREST,
            )?);
        }
        Ok(self.nearest_sampler.expect("just created"))
    }

    pub(crate) fn base_nearest_sampler(&mut self) -> Result<vk::Sampler> {
        if let Some(sampler) = self.base_nearest_sampler {
            return Ok(sampler);
        }
        let sampler = crate::sampling::create_base_nearest_sampler(&self.device)?;
        self.base_nearest_sampler = Some(sampler);
        Ok(sampler)
    }

    /// A one-pixel opaque white texture, bound where a draw samples nothing.
    ///
    /// Left in a shader-readable layout for good: nothing writes to it after
    /// creation, so it needs no transition at any later point and cannot be
    /// caught in the wrong layout by a pass that happened to run first.
    ///
    /// White rather than transparent so that a bug binding it in place of a
    /// real texture shows up as a blank shape rather than as nothing at all.
    pub(crate) fn placeholder_texture(&mut self) -> Result<vk::Image> {
        if self.placeholder.is_none() {
            let mut texture = self.create_texture(&emblema_hal::TextureDescriptor::offscreen(
                emblema_hal::Extent2D::new(1, 1),
                emblema_hal::PixelFormat::Rgba8Unorm,
            ))?;
            let begun = self
                .write_texture(&mut texture, &[255, 255, 255, 255])
                .and_then(|()| self.begin_one_shot());
            let cmd = match begun {
                Ok(cmd) => cmd,
                Err(e) => {
                    self.destroy_texture(texture);
                    return Err(e);
                }
            };

            let device = self.device.clone();
            let recorded = crate::recorded::Recorded::using(cmd, [&texture]);
            crate::resource::transition_texture(
                &device,
                cmd,
                &texture,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
            if let Err(e) = self.submit_one_shot(recorded) {
                self.destroy_texture(texture);
                return Err(e);
            }
            texture.set_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            self.placeholder = Some(texture);
        }
        // The image handle rather than the texture, so a caller holding it is
        // not also holding a borrow of the context it needs to keep using.
        Ok(self.placeholder.as_ref().expect("just created").raw_image())
    }

    /// The descriptor set bound where a draw samples nothing.
    /// The view of the one-pixel white texture, for a binding nothing fills.
    ///
    /// A layout declaring four images has to have four written whatever a draw
    /// reads, so the ones a program does not declare get this. It is the same
    /// view the placeholder set uses, made on the same first call.
    pub(crate) fn placeholder_view(&mut self) -> Result<vk::ImageView> {
        self.placeholder_set()?;
        Ok(self
            .placeholder_binding
            .expect("placeholder_set just made it")
            .1)
    }

    pub(crate) fn placeholder_set(&mut self) -> Result<vk::DescriptorSet> {
        if let Some((_, _, set)) = self.placeholder_binding {
            return Ok(set);
        }
        let image = self.placeholder_texture()?;
        let layout = self.descriptor_layout()?;
        let sampler = self.sampler()?;
        let destination_sampler = self.base_nearest_sampler()?;
        let binding = crate::sampling::create_placeholder_binding(
            &self.device.clone(),
            image,
            layout,
            sampler,
            destination_sampler,
        )?;
        self.placeholder_binding = Some(binding);
        Ok(binding.2)
    }

    /// Whether the validation layer is actually installed and reporting.
    ///
    /// Requesting validation on a machine without the layer yields false here
    /// rather than an error, so tests can skip instead of failing on a machine
    /// that simply lacks the SDK.
    /// Whether the layer was asked to check synchronization as well as calls.
    ///
    /// Core validation checks that each call is well formed. Synchronization
    /// validation checks that one access is ordered against the next, which is
    /// a separate feature the layer does not enable by default -- and it is the
    /// one that matters most to a renderer that synchronizes explicitly, since
    /// a missing barrier renders correctly on the device it was written on.
    ///
    /// A caller asserting a clean log wants to know this: without it the log
    /// being empty says only that every call was well formed.
    pub fn sync_validation_active(&self) -> bool {
        self.sync_validation
    }

    pub fn validation_active(&self) -> bool {
        self.owner.instance.messenger.is_some()
    }

    /// The device memory taken from the driver, in bytes: the blocks, which
    /// are more than what textures and buffers in them occupy, and the memory
    /// of the images given their own. Memory the allocator does not place is
    /// not in it: a transient image's lazily allocated memory, and what an
    /// image was imported or exported with.
    ///
    /// A block with nothing in it is among them while it is kept for what
    /// comes next: the last of each memory type, and for ten seconds one more
    /// of each. What finishes a submission after that gives it back, and
    /// [`Self::release_idle_buffers`], [`Self::release_upload_buffers`] and
    /// [`Self::release_pass_buffers`] do at once.
    ///
    /// A sum over the blocks, so cheap enough to ask every frame.
    pub fn memory_reserved(&self) -> u64 {
        let blocks = self
            .allocator
            .as_ref()
            .map_or(0, gpu_allocator::vulkan::Allocator::capacity);
        blocks + self.emptied.as_ref().map_or(0, |emptied| emptied.bytes())
    }

    /// Gives back the blocks kept with nothing in them, of which there are
    /// more where something was freed just before. Whether there were any.
    pub(crate) fn release_emptied_blocks(&self) -> bool {
        self.emptied
            .as_ref()
            .is_some_and(|emptied| emptied.release())
    }

    /// Give back every memory block with nothing in it, those held
    /// ([`Self::hold_memory_blocks`]) among them, for memory something other
    /// than this context is to have: a display's images, or another process.
    /// An allocation of the context's own that finds too little does as much
    /// itself. What is held is not made again until it is needed or asked for
    /// again. The last block of a memory type stays, as always.
    pub fn release_empty_blocks(&mut self) {
        if let Some(emptied) = &self.emptied {
            emptied.release_all();
        }
    }

    /// Gives back those that have been kept for their time by `now`.
    pub(crate) fn age_emptied_blocks(&self, now: std::time::Instant) {
        if let Some(emptied) = &self.emptied {
            emptied.age(now);
        }
    }

    /// The most [`Self::memory_reserved`] has been since the context was
    /// made or last recovered, a block made and given back between two frames
    /// included.
    pub fn memory_reserved_peak(&self) -> u64 {
        self.reserved_peak
    }

    /// Everything the layer has reported for this context so far.
    pub fn validation_messages(&self) -> Vec<ValidationMessage> {
        self.validation_log.messages()
    }

    /// Whether the layer has reported no errors.
    pub fn validation_clean(&self) -> bool {
        self.validation_log.is_clean()
    }

    /// Forget what the layer has reported, having dealt with it.
    ///
    /// See [`ValidationLog::acknowledge`]: this is for an error the driver
    /// reported about itself and the caller has handled and named, not for
    /// quieting one.
    pub fn acknowledge_validation(&self) {
        self.validation_log.acknowledge();
    }

    /// A handle on the log that outlives this context.
    ///
    /// Every other accessor here reads the log *through* the context, which
    /// cannot see the last thing the layer has to say. A child object that
    /// outlives its device is reported at `vkDestroyDevice`, which happens
    /// inside this context's own drop, and by then there is nothing left to
    /// ask -- so a whole class of fault was structurally invisible to every
    /// test rather than merely untested. Holding this across the drop is what
    /// makes teardown assertable.
    ///
    /// The messenger is destroyed after the device, deliberately, so the
    /// callback is still installed while those reports are made.
    pub fn validation_log(&self) -> Arc<ValidationLog> {
        Arc::clone(&self.validation_log)
    }

    pub fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    /// Whether a device extension was enabled at device creation.
    pub fn has_extension(&self, name: &str) -> bool {
        self.enabled_extensions.contains(name)
    }

    /// Whether an instance extension was enabled at instance creation.
    ///
    /// The surface extensions are enabled wherever the loader offers them
    /// ([`surface_extensions`]), so this is how a presentation target finds
    /// out which it got before it asks for a function one of them adds. An
    /// extension the instance was made without has no functions to call:
    /// `ash` fills each with a stub that panics where nothing can unwind,
    /// and the process aborts.
    pub fn has_instance_extension(&self, name: &str) -> bool {
        self.instance_extensions.contains(name)
    }

    /// Forget that an instance extension was enabled, so that what is
    /// refused without it can be checked on a machine that has it.
    #[doc(hidden)]
    pub fn forget_instance_extension_for_test(&mut self, name: &str) {
        self.instance_extensions.remove(name);
    }

    /// Whether the device has what `VK_KHR_maintenance1` adds: from 1.1,
    /// where it is core, or on a 1.0 device made with the extension. A
    /// viewport may then have a negative height, and a format says whether
    /// it can be copied from and to with bits of its own.
    #[cfg(feature = "gpu")]
    pub(crate) fn has_maintenance1(&self) -> bool {
        self.api_version >= ApiVersion::V1_1 || self.has_extension(ext::MAINTENANCE1)
    }

    pub fn raw_device(&self) -> &ash::Device {
        &self.device
    }

    /// The loader, for a presentation target that needs an instance extension
    /// this crate does not itself use.
    pub fn raw_entry(&self) -> &ash::Entry {
        &self._entry
    }

    pub fn raw_instance(&self) -> &ash::Instance {
        &self.instance
    }

    pub fn raw_physical_device(&self) -> vk::PhysicalDevice {
        self.physical_device
    }

    /// How many submissions this context has made to its queue.
    ///
    /// For a caller counting what a frame costs: one with layers is one, unless
    /// they are multisampled or clipped and of more than eleven sizes. One that
    /// [`Workaround::SplitLongSubmissions`] hands over in parts counts as one.
    pub fn submissions(&self) -> u64 {
        self.submitted.get()
    }

    /// Count one; see [`Self::submissions`].
    pub(crate) fn count_submission(&self) {
        self.submitted.set(self.submitted.get() + 1);
    }

    /// The queue this context submits to.
    ///
    /// For a caller with commands of its own. What this context has recorded
    /// and not submitted is not on it yet: [`Self::finish_recorded`] first.
    ///
    /// Not from another thread during any call on this context: those that
    /// only wait, as [`Self::retire_fence`] does, may use the queue as well.
    pub fn raw_queue(&self) -> vk::Queue {
        self.queue
    }

    pub(crate) fn pipeline_cache(&self) -> &PipelineCache {
        &self.pipelines
    }

    pub(crate) fn pipeline_cache_mut(&mut self) -> &mut PipelineCache {
        &mut self.pipelines
    }

    /// Takes memory from the allocator's blocks, and counts it.
    ///
    /// Every allocation goes through here and every release through
    /// [`Self::free`], so that what is in use and the most that has been are
    /// known without asking the allocator to walk its blocks.
    pub(crate) fn allocate(
        &mut self,
        desc: &gpu_allocator::vulkan::AllocationCreateDesc<'_>,
    ) -> std::result::Result<gpu_allocator::vulkan::Allocation, gpu_allocator::AllocationError>
    {
        let allocation = match self.allocator_mut().allocate(desc) {
            Ok(allocation) => allocation,
            Err(e) => {
                if !self.give_back_idle() {
                    return Err(e);
                }
                self.allocator_mut().allocate(desc)?
            }
        };
        // Only an allocation takes memory from the driver, so the most ever
        // taken is known here and nowhere else has to ask.
        self.reserved_peak = self.reserved_peak.max(self.memory_reserved());
        if allocation.is_dedicated() {
            self.dedicated.live += 1;
        }
        self.count_placed(&allocation, desc.location);
        let size = allocation.size();
        let (used, peak) = match desc.location {
            gpu_allocator::MemoryLocation::GpuOnly => {
                (&mut self.memory_used.device, &mut self.memory_peak.device)
            }
            _ => (&mut self.memory_used.host, &mut self.memory_peak.host),
        };
        *used += size;
        *peak = (*peak).max(*used);
        Ok(allocation)
    }

    /// Takes memory from the driver itself, for an image that is shared with
    /// another device or display and so cannot be in a block. Tried again, as
    /// [`Self::allocate`] does, where there was too little: a display's new
    /// buffers may need the room the old size's pass buffers have.
    #[cfg(feature = "dma-buf")]
    pub(crate) fn allocate_shared(
        &mut self,
        info: &vk::MemoryAllocateInfo<'_>,
    ) -> std::result::Result<vk::DeviceMemory, vk::Result> {
        // SAFETY: the caller's structure, valid through both calls. A failed
        // import leaves its descriptor the caller's, so it can be tried again.
        let (of, size) = (info.memory_type_index, info.allocation_size);
        self.again_with_room(of, size, |device| unsafe {
            device.allocate_memory(info, None)
        })
    }

    /// `attempt`, and again where it found too little memory for `size` bytes
    /// of memory type `of`: once what is kept for later draws is given back,
    /// and then for each block of that heap with nothing in it, held or not.
    #[cfg(feature = "dma-buf")]
    pub(crate) fn again_with_room<T>(
        &mut self,
        of: u32,
        size: u64,
        attempt: impl Fn(&ash::Device) -> std::result::Result<T, vk::Result>,
    ) -> std::result::Result<T, vk::Result> {
        use crate::emptied::is_short;
        let short = |answer: &std::result::Result<T, vk::Result>| {
            answer.as_ref().is_err_and(|e| is_short(*e))
        };
        let mut answer = attempt(&self.device);
        if short(&answer) && self.give_back_idle() {
            answer = attempt(&self.device);
        }
        let way = |emptied: &crate::emptied::Emptied| emptied.make_way(of, size);
        while short(&answer) && self.emptied.as_ref().is_some_and(way) {
            answer = attempt(&self.device);
        }
        answer
    }

    /// Frees the upload, readback, multisample and stencil buffers kept,
    /// held or not, that no submission is using, and the blocks kept with
    /// nothing in them that are not held, after an allocation failed for want
    /// of memory. Whether there was anything to free.
    ///
    /// The held ones have gone by then where that could help, as many as it
    /// took: see `emptied::make_way`.
    pub(crate) fn give_back_idle(&mut self) -> bool {
        // What has been waited for is released first, since its buffers are
        // not idle until then. A read still under way may hold textures
        // destroyed since.
        let finished = !self.finished.get_mut().is_empty() || !self.reads.is_empty();
        let _ = self.wait_for_reads();
        self.release_finished();
        let color = self.kept_color.take_idle();
        let stencil = self.kept_stencil.take_idle();
        let idle = !(self.staged.is_empty()
            && self.readback.bytes() == 0
            && color.is_empty()
            && stencil.is_empty());
        let mut emptied = self.release_emptied_blocks();
        self.release_staged();
        self.destroy_pass_buffers(color, stencil);
        emptied |= self.release_emptied_blocks();
        finished || idle || emptied
    }

    /// Gives an allocation back. `location` is the one it was made with.
    pub(crate) fn free(
        &mut self,
        allocation: gpu_allocator::vulkan::Allocation,
        location: gpu_allocator::MemoryLocation,
    ) -> std::result::Result<(), gpu_allocator::AllocationError> {
        let size = allocation.size();
        let used = match location {
            gpu_allocator::MemoryLocation::GpuOnly => &mut self.memory_used.device,
            _ => &mut self.memory_used.host,
        };
        *used = used.saturating_sub(size);
        if allocation.is_dedicated() {
            self.dedicated.live = self.dedicated.live.saturating_sub(1);
        }
        self.count_removed(&allocation, location);
        self.allocator_mut().free(allocation)
    }

    /// [`Self::allocate`], for an image's memory: in a block, or of its own
    /// where the image is larger than half a block, or than a quarter of one
    /// for an image made to be kept (`lasting`).
    ///
    /// In a block, two images just over half of one cannot share it, so each
    /// took a block and left nearly half of it empty. A Flutter homescreen
    /// whose animation held 120 frames of 12.06 MiB, in blocks of 24 MiB, held
    /// 3.05 GB of GPU memory this way where Impeller held 1.99 GB, and 2.00 GB
    /// with memory of their own, as fl-engine measured it. The rule is the one AMD's Vulkan Memory
    /// Allocator applies, and the block it measures by is the one the image
    /// would be placed in.
    ///
    /// A quarter for what is kept, since #583: images of one size between a
    /// third and a half of a block fit two to a block and leave the rest of
    /// it, 495 MiB of 1952 on RADV for 120 mipmapped images of 1080x1920 in
    /// 32 MiB blocks. Above a quarter each has what it needs and no more.
    /// Images of one size under a quarter fit four or more to a block, and
    /// can still leave up to a fifth of it. Not for a target made
    /// for a frame: taking its memory from the driver and giving it back
    /// each frame cost 3.5 ms for one of 1920x1080 on a Raspberry Pi 5.
    ///
    /// Memory of its own is asked for as `image`'s alone, which a driver may
    /// place better and which no other image may then be bound to. With a null
    /// `image` it is as large and no larger, and is nobody's.
    ///
    /// Back in a block once half of `maxMemoryAllocationCount` are allocations
    /// of their own: a driver may allow as few as 4096 in all, and the blocks,
    /// buffers and imports need some.
    pub(crate) fn allocate_image(
        &mut self,
        name: &str,
        image: vk::Image,
        requirements: vk::MemoryRequirements,
        lasting: bool,
    ) -> std::result::Result<gpu_allocator::vulkan::Allocation, gpu_allocator::AllocationError>
    {
        let own = self
            .dedicated
            .takes(requirements.size, self.image_block, lasting);
        self.allocate(&gpu_allocator::vulkan::AllocationCreateDesc {
            name,
            requirements,
            location: gpu_allocator::MemoryLocation::GpuOnly,
            linear: false,
            allocation_scheme: if own {
                gpu_allocator::vulkan::AllocationScheme::DedicatedImage(image)
            } else {
                gpu_allocator::vulkan::AllocationScheme::GpuAllocatorManaged
            },
        })
    }

    /// Give a transient attachment lazily allocated memory, where the
    /// device has a type of it the image can take: memory a tiling GPU
    /// commits only if the attachment ever has to leave the tile, which one
    /// cleared at the start of its pass and discarded at the end never
    /// does. `None` where there is no such type, as on a desktop GPU, or
    /// the device would not give memory of it, and the image is then bound
    /// to nothing: the caller places it in the blocks, which a transient
    /// image may be as well.
    ///
    /// The memory is an allocation of its own, outside the blocks, and is
    /// in none of the context's memory figures.
    pub(crate) fn bind_lazily_allocated(
        &self,
        image: vk::Image,
        requirements: vk::MemoryRequirements,
    ) -> Result<Option<vk::DeviceMemory>> {
        // SAFETY: the physical device is the context's own.
        let types = unsafe {
            self.raw_instance()
                .get_physical_device_memory_properties(self.raw_physical_device())
        };
        let lazy = types
            .memory_types_as_slice()
            .iter()
            .enumerate()
            .find(|(index, ty)| {
                requirements.memory_type_bits & (1 << index) != 0
                    && ty
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::LAZILY_ALLOCATED)
            })
            .map(|(index, _)| index as u32);
        let Some(index) = lazy else {
            return Ok(None);
        };
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(index);
        // SAFETY: a type the device listed, at the size the image asked for.
        // Refused, for want of memory on a driver that commits it at once
        // or of another allocation to give, is not the pass's failure: the
        // blocks are where the image went before there was this.
        let Ok(memory) = (unsafe { self.device.allocate_memory(&info, None) }) else {
            return Ok(None);
        };
        // SAFETY: the image is unbound, and the type is one it accepts.
        if let Err(e) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
            // SAFETY: bound to nothing.
            unsafe { self.device.free_memory(memory, None) };
            return Err(backend_err("bind_image_memory", e));
        }
        Ok(Some(memory))
    }

    /// The size of the multisample and stencil buffers this context holds
    /// that have lazily allocated memory, in bytes: what they would take
    /// were they backed. They are in neither [`Self::memory_used`] nor
    /// [`Self::memory_reserved`]. Zero on a device without such memory,
    /// where they come from the blocks. How much of it the driver has
    /// backed is [`Self::lazily_allocated_pass_buffer_commitment`].
    pub fn lazily_allocated_pass_buffer_bytes(&self) -> u64 {
        self.lazy_pass_bytes
    }

    /// How much of [`Self::lazily_allocated_pass_buffer_bytes`] the driver
    /// has committed memory to, in bytes, by its own account now. Nothing
    /// on a tiling GPU that never writes these buffers out of the tile; all
    /// of it on a driver that lists the memory and backs it regardless, or
    /// once a pass has made the GPU keep them.
    pub fn lazily_allocated_pass_buffer_commitment(&self) -> u64 {
        let color = self
            .kept_color
            .iter()
            .filter_map(|buffer| match &buffer.texture.memory {
                crate::resource::TextureMemory::Lazy(memory, _) => Some(*memory),
                _ => None,
            });
        let stencil = self
            .kept_stencil
            .iter()
            .filter_map(crate::stencil::StencilBuffer::lazy_memory);
        color
            .chain(stencil)
            // SAFETY: each is a live allocation of this device's, of a
            // lazily allocated type, which is what the query is for.
            .map(|memory| unsafe { self.device.get_device_memory_commitment(memory) })
            .sum()
    }

    /// How many allocations of their own the images of this context hold now.
    pub fn dedicated_allocations(&self) -> u32 {
        self.dedicated.live
    }

    /// What is allocated from the blocks now, in bytes: `device` what only
    /// the device reads, textures and a pass's buffers, and `host` what the
    /// host writes or reads through, an upload's staging and a frame's
    /// vertices, the ones kept between submissions for the next upload
    /// included ([`Self::kept_upload_bytes`]) and the one kept for the next
    /// readback ([`Self::kept_readback_bytes`]). No more than
    /// [`Self::memory_reserved`], which is the blocks themselves and the
    /// memory of the images given their own. Memory an image was imported or
    /// exported with is not from a block and is not counted, and neither is
    /// a pass buffer's that is lazily allocated
    /// ([`Self::lazily_allocated_pass_buffer_bytes`]).
    pub fn memory_used(&self) -> emblema_hal::MemoryUse {
        self.memory_used
    }

    /// The most of each kind that has been allocated at once since the
    /// context was made: what [`emblema_hal::MemoryBlocks`] would have had
    /// to hold for no second block to be made. The two need not have been
    /// reached together.
    pub fn memory_peak(&self) -> emblema_hal::MemoryUse {
        self.memory_peak
    }

    pub(crate) fn allocator_mut(&mut self) -> &mut gpu_allocator::vulkan::Allocator {
        self.allocator
            .as_mut()
            .expect("allocator is taken only in Drop")
    }

    /// Submit a pass, and what was recorded before it, with an exportable
    /// fence and without waiting.
    ///
    /// Where it fails, what was not submitted is left for
    /// [`Self::release_finished`].
    pub(crate) fn submit_exportable(
        &self,
        last: crate::recorded::Recorded,
        sync: FrameSync<'_>,
    ) -> Result<crate::fence::VulkanFence> {
        let cmd = last.cmd;
        let mut recorded = self.pending.take();
        recorded.push(last);
        match self.submit_frame(&recorded, cmd, sync) {
            Ok((fence, semaphore, loader)) => Ok(crate::fence::VulkanFence::new(
                self.device.clone(),
                fence,
                recorded,
                semaphore,
                loader,
                self.generation.clone(),
                self.owner.lost.clone(),
            )),
            Err(Unsubmitted { ran, error }) => {
                self.give_up_after(ran, recorded);
                Err(error)
            }
        }
    }

    /// The submission [`Self::submit_exportable`] makes of `recorded`, whose
    /// last command buffer is `cmd`.
    #[allow(clippy::type_complexity)]
    fn submit_frame(
        &self,
        recorded: &[crate::recorded::Recorded],
        cmd: vk::CommandBuffer,
        sync: FrameSync<'_>,
    ) -> std::result::Result<
        (
            vk::Fence,
            Option<vk::Semaphore>,
            Option<ash::khr::external_semaphore_fd::Device>,
        ),
        Unsubmitted,
    > {
        self.tell_untold()?;
        // The fence is plain: it is what decides when this submission's
        // resources may be released, and exporting would reset it.
        let info = vk::FenceCreateInfo::default();
        let fence = unsafe { self.device.create_fence(&info, None) }
            .map_err(|e| backend_err("create_fence", e))?;

        // The semaphore is the exportable half. Signaled by the same
        // submission, so its payload represents exactly the same completion,
        // and resetting it on export costs nothing because nothing else waits
        // on it.
        // The capability, not the extension: a device may offer the entry
        // points and export nothing. See `exports_sync_file`.
        let can_export = self.capabilities().sync.export_sync_file;
        let semaphore = if can_export {
            let mut export_info = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut export_info);
            match unsafe { self.device.create_semaphore(&info, None) } {
                Ok(semaphore) => Some(semaphore),
                Err(e) => {
                    unsafe { self.device.destroy_fence(fence, None) };
                    return Err(backend_err("create_semaphore", e).into());
                }
            }
        } else {
            None
        };

        let cmds = [cmd];
        // The exportable semaphore and whatever the caller asked to signal are
        // both signaled by this one submission, so their payloads represent
        // exactly the same completion. A presentation target waits on its own;
        // a scanout path exports ours.
        let signals: Vec<vk::Semaphore> = semaphore
            .into_iter()
            .chain(sync.signal.iter().copied())
            .collect();
        // Color output is the only stage that touches the attachment, so
        // earlier stages may run before the wait is satisfied. Waiting at the
        // top of the pipe instead would serialize vertex work behind an image
        // the vertex stage never reads.
        let wait_stages: Vec<vk::PipelineStageFlags> =
            vec![vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT; sync.wait.len()];
        let submit = vk::SubmitInfo::default()
            .command_buffers(&cmds)
            .wait_semaphores(sync.wait)
            .wait_dst_stage_mask(&wait_stages)
            .signal_semaphores(&signals);
        // What was recorded before goes first, under the same fence and, but
        // for what goes ahead in parts, in the same call, as a batch of its
        // own: the semaphores are about the last pass's image, and layers
        // should not wait for one to be acquired.
        let all: Vec<vk::CommandBuffer> = recorded.iter().map(|r| r.cmd).collect();
        let submitted = self.submit_in_parts(&all, |rest| {
            let before = &rest[..rest.len() - 1];
            let both = [vk::SubmitInfo::default().command_buffers(before), submit];
            let submits = if before.is_empty() {
                &both[1..]
            } else {
                &both[..]
            };
            unsafe { self.device.queue_submit(self.queue, submits, fence) }
        });
        if let Err(e) = submitted {
            unsafe {
                if let Some(semaphore) = semaphore {
                    self.device.destroy_semaphore(semaphore, None);
                }
                self.device.destroy_fence(fence, None);
            }
            return Err(e);
        }

        // Loaded once: it is an entry point looked up by name for each, and
        // on Vivante's driver 8 microseconds a submission.
        let loader = can_export.then(|| {
            self.sync_fd
                .get_or_init(|| {
                    ash::khr::external_semaphore_fd::Device::new(&self.instance, &self.device)
                })
                .clone()
        });
        Ok((fence, semaphore, loader))
    }

    /// Begin a command buffer for a single submission: one an earlier
    /// submission has finished with, or a new one.
    ///
    /// Allocating and freeing one for every pass is 40 microseconds on
    /// Vivante's driver and 14 on a Mali-G57, where beginning one again is 7
    /// and 1. The pool resets a buffer when it is begun.
    pub(crate) fn begin_one_shot(&self) -> Result<vk::CommandBuffer> {
        let spare = self.spare_commands.borrow_mut().pop();
        let cmd = match spare {
            Some(cmd) => cmd,
            None => {
                let info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.command_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1);
                unsafe { self.device.allocate_command_buffers(&info) }
                    .map_err(|e| backend_err("allocate_command_buffers", e))?[0]
            }
        };

        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        if let Err(e) = unsafe { self.device.begin_command_buffer(cmd, &begin) } {
            // SAFETY: never begun, so in no submission.
            unsafe { self.device.free_command_buffers(self.command_pool, &[cmd]) };
            return Err(backend_err("begin_command_buffer", e));
        }
        Ok(cmd)
    }

    /// How many command buffers are kept for the next recording.
    pub fn spare_command_buffers(&self) -> usize {
        self.spare_commands.borrow().len()
    }

    /// Give back a command buffer nothing is executing: one that was never
    /// submitted, or whose submission has finished. Kept for the next
    /// [`Self::begin_one_shot`], up to [`SPARE_COMMANDS`] of them.
    pub(crate) fn end_one_shot(&self, cmd: vk::CommandBuffer) {
        if cmd == vk::CommandBuffer::null() {
            return;
        }
        let mut spare = self.spare_commands.borrow_mut();
        if spare.len() < SPARE_COMMANDS {
            spare.push(cmd);
        } else {
            // SAFETY: the caller's to say; see above.
            unsafe { self.device.free_command_buffers(self.command_pool, &[cmd]) };
        }
    }

    /// On a driver that loses pending barriers, make the image that
    /// [`Self::hold_back_binning`] names.
    ///
    /// Called as each of the `gpu` module's textures is made, and so done by
    /// the first. Making the image is waited for, with no time limit, and so
    /// has to come before that module has submitted anything, which takes a
    /// texture. Not with the context, which takes no memory ahead of use.
    ///
    /// Only a lost device is an error of the image's. Without it the barrier is
    /// slower, and not wrong.
    #[cfg(feature = "gpu")]
    pub(crate) fn ready_for_lost_barriers(&mut self) -> Result<()> {
        if self.loses_pending_barriers {
            if self.placeholder.is_none() {
                // Making it submits what is recorded, and that failing is an
                // error of its own.
                self.finish_recorded()?;
            }
            if let Err(Error::DeviceLost) = self.placeholder_texture() {
                return Err(Error::DeviceLost);
            }
        }
        Ok(())
    }

    /// [`Self::begin_one_shot`] for commands that may follow a submission of
    /// the `gpu` module's nothing waited for, and that may read a texture
    /// with no transition first, as one that rests ready to be copied from.
    #[cfg(feature = "gpu")]
    pub(crate) fn begin_after_deferred(&self) -> Result<vk::CommandBuffer> {
        let cmd = self.begin_one_shot()?;
        self.repeat_pending_barriers(cmd);
        Ok(cmd)
    }

    /// Say again, at the start of `cmd`, what the barriers that ended earlier
    /// submissions said, on a driver that has lost them; nothing on any other.
    ///
    /// The `gpu` module ends what it submits with the barriers the next
    /// submission relies on: a transition to the layout a texture rests in,
    /// or a copied buffer's. It relies as well on a pass's outgoing
    /// dependency, which V3DV does not lose but never records: it takes no
    /// notice of a dependency on what is outside the pass. Mesa's fix for
    /// the lost ones does not change that, so a version that has the fix
    /// still needs this after a pass.
    ///
    /// For every stage but the vertex ones, which are
    /// [`Self::hold_back_binning`]'s: naming them here makes V3DV hold back
    /// the binning of any draw that reads a vertex or a uniform, which is all
    /// of them.
    #[cfg(feature = "gpu")]
    pub(crate) fn repeat_pending_barriers(&self, cmd: vk::CommandBuffer) {
        if !self.loses_pending_barriers {
            return;
        }
        let memory = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(
                vk::AccessFlags::SHADER_READ
                    | vk::AccessFlags::UNIFORM_READ
                    | vk::AccessFlags::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | vk::AccessFlags::TRANSFER_READ
                    | vk::AccessFlags::TRANSFER_WRITE,
            );
        // SAFETY: `cmd` is this device's, recording, and outside a pass.
        unsafe {
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[memory],
                &[],
                &[],
            );
        }
    }

    /// Before a pass, on a driver that loses pending barriers: make the first
    /// draw in it whose vertex stage reads what an earlier submission wrote
    /// wait for that submission.
    ///
    /// V3DV keeps no account of which image a barrier names. It notes that
    /// one was named for the vertex stage, and holds back the binning of a
    /// pass with a draw whose vertex stage samples any texture, and of no
    /// other. So the barrier here is on the placeholder image, and holds
    /// nothing back in a pass with no such draw. It forgets the note when
    /// the pass ends, used or not, so each pass has its own. A barrier over
    /// all memory would be noted for buffers as well, and hold back every
    /// draw.
    ///
    /// That one is recorded only while a copy into a buffer is not known to
    /// be over, since a later draw may read the buffer for its vertices. An
    /// application that always has a readback unretired pays it every pass:
    /// what the pass will draw is not known yet when it begins.
    #[cfg(feature = "gpu")]
    pub(crate) fn hold_back_binning(&self, cmd: vk::CommandBuffer) {
        if !self.loses_pending_barriers {
            return;
        }
        let memory = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(
                vk::AccessFlags::VERTEX_ATTRIBUTE_READ
                    | vk::AccessFlags::INDEX_READ
                    | vk::AccessFlags::UNIFORM_READ
                    | vk::AccessFlags::SHADER_READ,
            );
        let image = self.placeholder.as_ref().map(|placeholder| {
            vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(placeholder.raw_image())
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
        });
        let buffers = !self.gpu.buffers_copied_into.live(&self.gpu).is_empty();
        // Without the placeholder, the barrier that is right and slow.
        let (memory, image) = match image {
            Some(image) if !buffers => (None, Some(image)),
            _ => (Some(memory), None),
        };
        // SAFETY: `cmd` is this device's, recording, and outside a pass; the
        // placeholder rests in the layout named and lives as long as the
        // context.
        unsafe {
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::VERTEX_INPUT | vk::PipelineStageFlags::VERTEX_SHADER,
                vk::DependencyFlags::empty(),
                memory.as_slice(),
                &[],
                image.as_slice(),
            );
        }
    }

    /// End and submit a one-shot command buffer without waiting for it, and
    /// return the fence that signals when the device has finished it.
    #[cfg(feature = "gpu")]
    pub(crate) fn submit_one_shot_deferred(&self, cmd: vk::CommandBuffer) -> Result<vk::Fence> {
        // Its fence is released by something that knows nothing of what was
        // recorded, so that goes first, and is waited for.
        let flushed = self.flush_recorded();
        // Ended whatever that came to: the caller gives the buffer back on a
        // failure, and one given back is begun again, which a buffer still
        // being recorded into may not be.
        let ended = unsafe { self.device.end_command_buffer(cmd) };
        flushed?;
        ended.map_err(|e| backend_err("end_command_buffer", e))?;
        let fence = unsafe {
            self.device
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
        .map_err(|e| backend_err("create_fence", e))?;
        let cmds = [cmd];
        let submit = vk::SubmitInfo::default().command_buffers(&cmds);
        self.count_submission();
        if let Err(e) = unsafe { self.device.queue_submit(self.queue, &[submit], fence) } {
            // SAFETY: nothing was submitted, so nothing will signal it.
            unsafe { self.device.destroy_fence(fence, None) };
            return Err(self.driver_err("queue_submit", e));
        }
        Ok(fence)
    }

    /// Whether `fence` has signaled, waiting up to `timeout` for it. A
    /// timeout is `Ok(false)`: the question was whether it is done.
    #[cfg(feature = "gpu")]
    pub(crate) fn fence_signaled(
        &self,
        fence: vk::Fence,
        timeout: std::time::Duration,
    ) -> Result<bool> {
        // A lost device has finished everything it will ever finish, so the
        // answer is the loss, now, rather than a wait on the driver -- which
        // is what lets a caller release a submission straight after one.
        self.alive()?;
        if self.stalled.holds(fence, !timeout.is_zero()) {
            return Ok(false);
        }
        let nanos = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        match unsafe { self.device.wait_for_fences(&[fence], true, nanos) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(e) => Err(self.driver_err("wait_for_fences", e)),
        }
    }

    /// Destroy a fence nothing waits on any more.
    #[cfg(feature = "gpu")]
    pub(crate) fn destroy_fence(&self, fence: vk::Fence) {
        // SAFETY: the submission it belonged to is over.
        unsafe { self.device.destroy_fence(fence, None) };
    }

    /// Free a one-shot command buffer nothing is executing: one that was
    /// never submitted, or whose submission has finished.
    #[cfg(feature = "gpu")]
    pub(crate) fn free_one_shot(&self, cmd: vk::CommandBuffer) {
        self.end_one_shot(cmd);
    }

    /// End, submit, and wait for a one-shot command buffer, then free it.
    ///
    /// Blocking here is correct for setup and readback and wrong for the frame
    /// loop, which is fence-driven and never waits on the device. Nothing in
    /// this path runs per frame.
    ///
    /// Of `last` that is its command buffer, and its images, which are put
    /// back where they were if it is never submitted. It holds nothing else.
    pub(crate) fn submit_one_shot(&self, last: crate::recorded::Recorded) -> Result<()> {
        let result = self.submit_and_wait(&last);
        // The submission was waited on above, or never made, so the buffer is
        // no longer in use either way.
        self.end_one_shot(last.cmd);
        result
    }

    fn submit_and_wait(&self, last: &crate::recorded::Recorded) -> Result<()> {
        // What was recorded before it is still to be submitted, where this is
        // as far as it gets.
        let fail = |what, e| {
            last.put_back();
            backend_err(what, e)
        };
        unsafe { self.device.end_command_buffer(last.cmd) }
            .map_err(|e| fail("end_command_buffer", e))?;

        let fence_info = vk::FenceCreateInfo::default();
        let fence = unsafe { self.device.create_fence(&fence_info, None) }
            .map_err(|e| fail("create_fence", e))?;

        let result = self.submit_recorded_and_wait(Some(last), fence);
        unsafe { self.device.destroy_fence(fence, None) };
        result
    }
}

impl VulkanContext {
    /// How many multisample and stencil buffers the context keeps, those the
    /// submissions in flight are using among them, for
    /// [`Self::release_pass_buffers`] to free.
    pub fn pass_buffers_kept(&self) -> usize {
        self.kept_color.len() + self.kept_stencil.len()
    }

    /// Keep the multisample and stencil buffers of a target of `extent` in
    /// `format`, however long no pass uses them, while what this returns
    /// exists: for a caller that draws parts of a frame through smaller
    /// buffers and a whole one now and then.
    ///
    /// Nothing is made by this. What a whole frame makes stays: the
    /// multisample buffer of that size for texels as large as `format`'s, and
    /// the stencil buffer, one for each sample count drawn at.
    /// [`Self::release_pass_buffers`] still frees them, as does an allocation
    /// that fails for want of memory, and the next frame then makes its own.
    /// It outlasts [`Self::recover`].
    ///
    /// Once it is dropped they are freed as any others are.
    pub fn hold_pass_buffers(
        &mut self,
        extent: emblema_hal::Extent2D,
        format: emblema_hal::PixelFormat,
    ) -> emblema_hal::PassBufferHold {
        let hold = emblema_hal::PassBufferHold::new();
        self.held_sizes
            .push((extent, format.bytes_per_pixel(), hold.watch()));
        self.mark_held_buffers();
        hold
    }

    /// Tells the kept buffers which of them are of a size held now.
    pub(crate) fn mark_held_buffers(&mut self) {
        if self.held_sizes.is_empty() {
            return;
        }
        // Marked after the last one goes too, which is what lets go of them.
        self.held_sizes.retain(|(_, _, watch)| watch.is_held());
        let sizes = &self.held_sizes;
        self.kept_color.hold(|key, buffer| {
            let texel = buffer.texture.format().bytes_per_pixel();
            sizes
                .iter()
                .any(|(extent, of, _)| *extent == key.extent && *of == texel)
        });
        self.kept_stencil
            .hold(|key, _| sizes.iter().any(|(extent, _, _)| *extent == key.extent));
    }

    /// Free the multisample and stencil buffers and the upload and readback
    /// buffers kept between submissions, the descriptor pools, and the memory
    /// blocks kept though nothing is in them, but for those held.
    ///
    /// A context keeps the buffers the last frame used, up to eleven of each, since a
    /// frame loop asks for the same ones every frame, and frees one that 60
    /// submissions have finished without over at least a second, unless it is
    /// held ([`Self::hold_pass_buffers`]). Where the device has no lazily allocated memory for them they are the largest
    /// allocations a context holds, so a caller that has stopped drawing for a
    /// while, or is about to draw at another size, can give them back; the next
    /// multisampled or clipped submission allocates its own again.
    ///
    /// One a deferred submission still uses is freed when its fence retires.
    pub fn release_pass_buffers(&mut self) {
        self.release_finished();
        let (color, stencil) = (self.kept_color.drain(), self.kept_stencil.drain());
        self.destroy_pass_buffers(color, stencil);
        self.release_kept_sets();
        self.release_staged();
    }
}

impl Drop for VulkanContext {
    fn drop(&mut self) {
        // Retired devices first: they were made on this context's instance,
        // which goes with the last device on it. Whatever handles of theirs a caller
        // never destroyed go with them, as a live device's do with it.
        drop(std::mem::take(&mut self.retired));
        // Then what other threads may be reading.
        self.drain_reads();
        // The allocator must free its memory while the device is still alive,
        // so it is dropped explicitly before anything else is destroyed.
        self.discard_recorded();
        self.pipelines.destroy(&self.device);
        #[cfg(feature = "gpu")]
        {
            self.gpu_drain();
            self.gpu.destroy(&self.device);
        }
        // Before the allocator, since the placeholder holds an allocation.
        if let Some(texture) = self.placeholder.take() {
            self.destroy_texture(texture);
        }
        // And the attachments kept between submissions, for the same reason.
        self.release_pass_buffers();
        // SAFETY: nothing is in flight, and no descriptor set still refers to
        // either of these -- every other pool was destroyed just above.
        unsafe {
            if let Some((pool, view, _)) = self.placeholder_binding.take() {
                self.device.destroy_descriptor_pool(pool, None);
                self.device.destroy_image_view(view, None);
            }
            if let Some(sampler) = self.sampler.take() {
                self.device.destroy_sampler(sampler, None);
            }
            if let Some(sampler) = self.nearest_sampler.take() {
                self.device.destroy_sampler(sampler, None);
            }
            if let Some(sampler) = self.base_nearest_sampler.take() {
                self.device.destroy_sampler(sampler, None);
            }
            // Both layouts, and they are separate fields because they are
            // separate sets: the texture and sampler in one, the material's
            // uniform block in the other. This one was missing for as long as
            // the second set has existed, and the leak it left was one layout
            // per device -- invisible to every test, since a context is
            // destroyed at the end of a process that is about to exit anyway,
            // and reported by the validation layer at `vkDestroyDevice` as a
            // child object outliving its parent.
            for layout in [self.descriptor_layout.take(), self.material_layout.take()]
                .into_iter()
                .flatten()
            {
                self.device.destroy_descriptor_set_layout(layout, None);
            }
        }
        drop(self.allocator.take());
        drop(self.emptied.take());
        // SAFETY: every submission this context made has finished, waited on
        // by the call that made it or by the caller, whose fence it was. Objects are
        // destroyed inside-out: the pool here, then the device and the
        // instance by `owner`, dropped with the context's fields -- unless a
        // pipeline is being built on another thread, whose build then does it.
        unsafe { self.device.destroy_command_pool(self.command_pool, None) };
    }
}

impl std::fmt::Debug for VulkanContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanContext")
            .field("device", &self.capabilities.device_name)
            .field("driver", &self.capabilities.driver_name)
            .finish_non_exhaustive()
    }
}

fn layer_available(entry: &ash::Entry, name: &str) -> bool {
    let Ok(layers) = (unsafe { entry.enumerate_instance_layer_properties() }) else {
        return false;
    };
    layers.iter().any(|l| {
        // SAFETY: the loader guarantees a NUL-terminated name.
        unsafe { CStr::from_ptr(l.layer_name.as_ptr()) }
            .to_str()
            .map(|s| s == name)
            .unwrap_or(false)
    })
}

/// Whether a layer provides an instance extension.
///
/// Separate from the loader-wide query because a layer's own extensions are
/// only listed when that layer is named: asking the loader about one and
/// getting "no" says nothing about whether the layer has it.
fn layer_extension_available(entry: &ash::Entry, layer: &str, name: &str) -> bool {
    let Ok(layer_name) = CString::new(layer) else {
        return false;
    };
    let Ok(exts) = (unsafe { entry.enumerate_instance_extension_properties(Some(&layer_name)) })
    else {
        return false;
    };
    exts.iter().any(|e| {
        // SAFETY: the loader guarantees a NUL-terminated name.
        unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }
            .to_str()
            .map(|s| s == name)
            .unwrap_or(false)
    })
}

fn instance_extension_available(entry: &ash::Entry, name: &str) -> bool {
    let Ok(exts) = (unsafe { entry.enumerate_instance_extension_properties(None) }) else {
        return false;
    };
    exts.iter().any(|e| {
        // SAFETY: the loader guarantees a NUL-terminated name.
        unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }
            .to_str()
            .map(|s| s == name)
            .unwrap_or(false)
    })
}

fn device_extensions(instance: &ash::Instance, pd: vk::PhysicalDevice) -> Result<HashSet<String>> {
    let props = unsafe { instance.enumerate_device_extension_properties(pd) }
        .map_err(|e| backend_err("enumerate_device_extension_properties", e))?;
    Ok(props
        .iter()
        .filter_map(|p| {
            // SAFETY: the driver guarantees a NUL-terminated name.
            let raw = unsafe { CStr::from_ptr(p.extension_name.as_ptr()) };
            raw.to_str().ok().map(|s| s.to_owned())
        })
        .collect())
}

/// How much [`DevicePreference::Auto`] wants a device: the fields in order, the
/// greatest taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// The kind of device before anything about its driver: a discrete GPU
    /// through Dozen over an integrated one through its own.
    kind: u8,
    /// Not a portability driver. Both of an Apple-silicon Mac's devices are the
    /// same GPU, one through KosmicKrisp and one through MoltenVK.
    conformant: bool,
    /// Not Vulkan on Direct3D 12. Dozen reports the kind of the GPU under it
    /// and no portability subset, so only what it says it is tells it from the
    /// GPU's own driver. On a Snapdragon X, where both are installed, it was listed last
    /// and so was taken, and took twice as long to send a frame of 14 passes.
    native: bool,
}

impl Rank {
    fn of(kind: vk::PhysicalDeviceType, conformant: bool, on_direct3d: bool) -> Self {
        Self {
            kind: match kind {
                vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 1,
                _ => 0,
            },
            conformant,
            native: !on_direct3d,
        }
    }
}

/// Whether a device is Mesa's Dozen, Vulkan made of Direct3D 12.
///
/// By its driver id, which takes a 1.2 query, and below that by the name it
/// gives every device.
fn runs_on_direct3d(
    instance: &ash::Instance,
    pd: vk::PhysicalDevice,
    instance_version: ApiVersion,
) -> bool {
    if effective_version(instance, pd, instance_version) < ApiVersion::V1_2 {
        let props = unsafe { instance.get_physical_device_properties(pd) };
        return is_dozen_name(&device_name(&props));
    }
    let mut driver = vk::PhysicalDeviceDriverProperties::default();
    let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
    unsafe { instance.get_physical_device_properties2(pd, &mut properties2) };
    driver.driver_id == vk::DriverId::MESA_DOZEN
}

/// Whether a device's name is one Dozen gives: "Microsoft Direct3D12 (...)",
/// the GPU's own in the brackets.
fn is_dozen_name(name: &str) -> bool {
    name.starts_with("Microsoft Direct3D12")
}

fn select_physical_device(
    instance: &ash::Instance,
    preference: DevicePreference,
    instance_version: ApiVersion,
) -> Result<vk::PhysicalDevice> {
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(|e| backend_err("enumerate_physical_devices", e))?;
    if devices.is_empty() {
        return Err(Error::Backend {
            backend: "vulkan",
            detail: "no physical devices".into(),
        });
    }

    match preference {
        DevicePreference::Index(i) => devices.get(i).copied().ok_or(Error::Backend {
            backend: "vulkan",
            detail: format!("device index {i} out of range ({} present)", devices.len()),
        }),
        // `max_by_key` keeps the last of equals, so what `Rank` does not tell
        // apart the loader's order decides.
        DevicePreference::Auto => Ok(*devices
            .iter()
            .max_by_key(|pd| {
                let props = unsafe { instance.get_physical_device_properties(**pd) };
                let conformant = device_extensions(instance, **pd)
                    .is_ok_and(|exts| !exts.contains(ext::PORTABILITY_SUBSET));
                let on_d3d12 = runs_on_direct3d(instance, **pd, instance_version);
                Rank::of(props.device_type, conformant, on_d3d12)
            })
            .expect("non-empty")),
        DevicePreference::Software => devices
            .iter()
            .find(|pd| {
                let props = unsafe { instance.get_physical_device_properties(**pd) };
                props.device_type == vk::PhysicalDeviceType::CPU
            })
            .copied()
            .ok_or(Error::Unsupported("no software rasterizer present")),
        // No match is an error rather than a fallback to `Auto`, for both of these. A host asking for
        // a particular GPU is asking because the wrong one does not work -- it shares frames with a
        // compositor on that device -- so quietly handing it another is worse than refusing: the
        // import fails later, somewhere that cannot say why.
        DevicePreference::Uuid(wanted) => devices
            .iter()
            // Zeros are "not known", whether from a 1.0 device or a driver
            // that reports nothing, and name no device.
            .find(|pd| wanted != [0; 16] && device_uuid(instance, **pd, instance_version) == wanted)
            .copied()
            .ok_or_else(|| Error::Backend {
                backend: "vulkan",
                detail: format!(
                    "no device with uuid {}; {} present: {}",
                    hyphenated(&wanted),
                    devices.len(),
                    devices
                        .iter()
                        .map(|pd| hyphenated(&device_uuid(instance, *pd, instance_version)))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        DevicePreference::RenderNode { major, minor } => devices
            .iter()
            .find(|pd| device_render_node(instance, **pd, instance_version) == Some((major, minor)))
            .copied()
            .ok_or_else(|| Error::Backend {
                backend: "vulkan",
                detail: format!(
                    "no device with render node {major}:{minor}; {} present: {}",
                    devices.len(),
                    devices
                        .iter()
                        .map(
                            |pd| match device_render_node(instance, *pd, instance_version) {
                                Some((major, minor)) => format!("{major}:{minor}"),
                                None => "none".to_owned(),
                            }
                        )
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
    }
}

/// A device's UUID, the stable sixteen bytes that name it.
///
/// Core in Vulkan 1.1, which is what the instance asks for, so this needs no extension and cannot
/// fail: a driver that reported nothing would leave the zeroes the struct defaults to, which no real
/// device matches.
///
/// All zeros on a 1.0 device, which has no query to ask: the same answer as a driver that reports
/// nothing, and one [`DevicePreference::Uuid`] never matches.
fn device_uuid(
    instance: &ash::Instance,
    pd: vk::PhysicalDevice,
    instance_version: ApiVersion,
) -> [u8; 16] {
    if effective_version(instance, pd, instance_version) < ApiVersion::V1_1 {
        return [0; 16];
    }
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    unsafe { instance.get_physical_device_properties2(pd, &mut properties2) };
    id.device_uuid
}

/// A device's DRM render node as `(major, minor)`, or `None` when it has none to report.
///
/// `None` covers two different things on purpose, because a caller matching on a node cannot use
/// either: a driver without `VK_EXT_physical_device_drm`, and one that has it and says `has_render`
/// is false -- a device with only a primary node, which is not something to import across.
///
/// The extension is checked by name first. Chaining a struct the driver does not recognize leaves it
/// at its default, and a default of zero would read as render node `0:0` -- a match for a caller
/// unlucky enough to ask for it.
fn device_render_node(
    instance: &ash::Instance,
    pd: vk::PhysicalDevice,
    instance_version: ApiVersion,
) -> Option<(i64, i64)> {
    // The extension is left out of a 1.0 device, and its query is 1.1.
    if effective_version(instance, pd, instance_version) < ApiVersion::V1_1 {
        return None;
    }
    let available = device_extensions(instance, pd).ok()?;
    if !available.contains(ext::PHYSICAL_DEVICE_DRM) {
        return None;
    }
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
    unsafe { instance.get_physical_device_properties2(pd, &mut properties2) };
    (drm.has_render == vk::TRUE).then_some((drm.render_major, drm.render_minor))
}

/// A UUID in the usual 8-4-4-4-12 form, for a message a human has to compare against `vulkaninfo`.
fn hyphenated(uuid: &[u8; 16]) -> String {
    let hex: Vec<String> = uuid.iter().map(|byte| format!("{byte:02x}")).collect();
    let group = |range: core::ops::Range<usize>| hex[range].concat();
    format!(
        "{}-{}-{}-{}-{}",
        group(0..4),
        group(4..6),
        group(6..8),
        group(8..10),
        group(10..16)
    )
}

/// Whether this device can actually export a semaphore as a `sync_file`.
///
/// `VK_KHR_external_semaphore_fd` says the entry points exist. It does not say
/// any handle type is exportable, and on at least one driver none is.
fn exports_sync_file(instance: &ash::Instance, pd: vk::PhysicalDevice) -> bool {
    let info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    let mut properties = vk::ExternalSemaphoreProperties::default();
    // SAFETY: both structures are owned here and outlive the call.
    unsafe {
        instance.get_physical_device_external_semaphore_properties(pd, &info, &mut properties)
    };
    // Both halves. `EXPORTABLE` alone is what this asked first and it is not
    // enough: a device may set it and then list only `OPAQUE_FD` as
    // compatible, which is what the VUID is actually about and what this one
    // does.
    properties
        .external_semaphore_features
        .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
        && properties
            .compatible_handle_types
            .contains(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
}

/// Whether this device can take a `sync_file` into a fence and wait on it.
fn imports_sync_file(instance: &ash::Instance, pd: vk::PhysicalDevice) -> bool {
    let info = vk::PhysicalDeviceExternalFenceInfo::default()
        .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
    let mut properties = vk::ExternalFenceProperties::default();
    // SAFETY: both structures are owned here and outlive the call.
    unsafe { instance.get_physical_device_external_fence_properties(pd, &info, &mut properties) };
    properties
        .external_fence_features
        .contains(vk::ExternalFenceFeatureFlags::IMPORTABLE)
        && properties
            .compatible_handle_types
            .contains(vk::ExternalFenceHandleTypeFlags::SYNC_FD)
}

fn select_queue_family(instance: &ash::Instance, pd: vk::PhysicalDevice) -> Result<u32> {
    let families = unsafe { instance.get_physical_device_queue_family_properties(pd) };
    families
        .iter()
        .position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
        .map(|i| i as u32)
        .ok_or(Error::Unsupported("no graphics queue family"))
}

/// What the device can do with a 32-bit float `format`, from its format
/// properties. A target needs to be an attachment at four samples, which is
/// what a canvas draws at, as well as at one: Vulkan guarantees the
/// attachment and not the count for every format, so both are asked.
fn float32_support(
    instance: &ash::Instance,
    pd: vk::PhysicalDevice,
    format: vk::Format,
) -> emblema_hal::Float32Support {
    let features = unsafe { instance.get_physical_device_format_properties(pd, format) }
        .optimal_tiling_features;
    let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::SAMPLED
        | vk::ImageUsageFlags::TRANSFER_SRC
        | vk::ImageUsageFlags::TRANSFER_DST;
    let four_samples = unsafe {
        instance.get_physical_device_image_format_properties(
            pd,
            format,
            vk::ImageType::TYPE_2D,
            vk::ImageTiling::OPTIMAL,
            usage,
            vk::ImageCreateFlags::empty(),
        )
    }
    .is_ok_and(|p| p.sample_counts.contains(vk::SampleCountFlags::TYPE_4));
    let render = features
        .contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::SAMPLED_IMAGE)
        && four_samples;
    emblema_hal::Float32Support {
        render,
        blend: render && features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND),
        filter: features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR),
    }
}

fn detect_capabilities(
    instance: &ash::Instance,
    pd: vk::PhysicalDevice,
    enabled: &HashSet<String>,
    advanced_blend: bool,
    gpu: emblema_hal::GpuSupport,
) -> Capabilities {
    let props = unsafe { instance.get_physical_device_properties(pd) };
    let limits = props.limits;

    // Sample counts a target can use are the intersection of what color and
    // depth attachments support. Reporting the color count alone would promise
    // a configuration that fails once depth is attached.
    let sample_mask =
        limits.framebuffer_color_sample_counts & limits.framebuffer_depth_sample_counts;

    // dma-buf export needs both the fd machinery and the dma-buf handle type;
    // either alone is useless. Negotiating a scanout-capable layout
    // additionally needs explicit modifiers.
    // Asked before the struct is built, because whether anything can be
    // exported is part of the answer and not a field beside it.
    // And the build has to have the feature, or there is no API to use the
    // answer with. That is not only tidiness: KosmicKrisp on macOS offers
    // the fd extensions, Mesa's common code being what it is, so without
    // these a macOS build said it could export a `sync_file` it has no call
    // to export with -- and made every deferred submission's semaphore
    // exportable for nobody.
    let fd = cfg!(feature = "dma-buf") && enabled.contains(ext::EXTERNAL_MEMORY_FD);
    let dma_buf = enabled.contains(ext::EXTERNAL_MEMORY_DMA_BUF);
    let sync_file = cfg!(feature = "sync-file");
    // Modifier queries need the extension enabled; without it the only honest
    // answer about layouts is that nothing is known.
    let modifiers = enabled.contains(ext::IMAGE_DRM_FORMAT_MODIFIER);
    // Only the dma-buf capability compiles the modifier and export queries; a
    // build without it reports no exportable layouts, which is the honest answer
    // on a target that has no dma-buf at all.
    #[cfg(feature = "dma-buf")]
    let exportable_formats: Vec<emblema_hal::FormatModifierSet> = if modifiers {
        crate::external::render_formats(instance, pd)
    } else {
        Vec::new()
    };
    #[cfg(not(feature = "dma-buf"))]
    let exportable_formats: Vec<emblema_hal::FormatModifierSet> = Vec::new();

    // Every one of the four matters and the set is not arbitrary: a layer is
    // drawn into and composited, so it needs to be an attachment and to blend
    // as one; and it is then sampled, with a linear filter, by the pass above
    // it. A device offering three of the four cannot carry a floating-point
    // layer through the pipeline this renderer has.
    let wanted = vk::FormatFeatureFlags::COLOR_ATTACHMENT
        | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
        | vk::FormatFeatureFlags::SAMPLED_IMAGE
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    let float_render_targets = unsafe {
        instance
            .get_physical_device_format_properties(pd, vk::Format::R16G16B16A16_SFLOAT)
            .optimal_tiling_features
            .contains(wanted)
    };

    let rgba32_float = float32_support(instance, pd, vk::Format::R32G32B32A32_SFLOAT);
    let r32_float = float32_support(instance, pd, vk::Format::R32_SFLOAT);

    let memory = unsafe { instance.get_physical_device_memory_properties(pd) };
    let lazily_allocated_memory = memory.memory_types_as_slice().iter().any(|t| {
        t.property_flags
            .contains(vk::MemoryPropertyFlags::LAZILY_ALLOCATED)
    });
    let mut gpu = gpu;
    gpu.lazily_allocated_memory = lazily_allocated_memory;
    gpu.min_uniform_buffer_offset_alignment =
        u32::try_from(limits.min_uniform_buffer_offset_alignment).unwrap_or(u32::MAX);

    Capabilities {
        gpu,
        advanced_blend,
        // Every device takes them; where one is wrong is the registry's to say.
        mixed_blend_factors: true,
        float_render_targets,
        rgba32_float,
        r32_float,
        max_texture_size: limits.max_image_dimension2_d,
        sample_counts: SampleCounts::from_mask(sample_mask.as_raw()),
        dma_buf: DmaBufSupport {
            import: fd && dma_buf,
            // And something to export. The extensions say the entry points
            // exist; `exportable_formats` is what the device answered when
            // asked per format and modifier, and a Vivante GC7000UL answers
            // none while advertising all three -- so this used to say yes and
            // the allocation then built an image the device would not hand
            // over. See `external::query_format_modifiers`.
            export: fd && dma_buf && !exportable_formats.is_empty(),
            modifiers,
            foreign_acquire: fd && dma_buf && enabled.contains(ext::QUEUE_FAMILY_FOREIGN),
        },
        sync: SyncSupport {
            // Export comes from a semaphore, not a fence: exporting a SYNC_FD
            // resets what it came from, and a reset fence can never be waited
            // on for retirement. So this reports the semaphore extension.
            //
            // The extension being enabled is not the question, and asking only
            // that was wrong. A Vivante GC7000UL offers
            // `VK_KHR_external_semaphore_fd` and then reports no exportable
            // handle types at all, so every deferred submission built a
            // semaphore the device could not export and every test that made
            // one came back with `VUID-VkExportSemaphoreCreateInfo-handleTypes-01124`
            // -- eight of nine in `sync.rs`, including ones that never export.
            // The device is asked instead.
            export_sync_file: sync_file
                && enabled.contains(ext::EXTERNAL_SEMAPHORE_FD)
                && exports_sync_file(instance, pd),
            // Import is the other direction — taking an out-fence from a
            // display commit and waiting on it — which is a fence operation,
            // and asked of the device for the same reason.
            import_sync_file: sync_file
                && enabled.contains(ext::EXTERNAL_FENCE_FD)
                && imports_sync_file(instance, pd),
        },
        render_formats: exportable_formats,
        device_name: device_name(&props),
        driver_name: format!("vulkan {}", api_version_string(props.api_version)),
        software: props.device_type == vk::PhysicalDeviceType::CPU,
    }
}

/// The size of the blocks the allocator makes when asked for `size`:
/// `gpu_allocator::AllocationSizes` holds it between 4 and 256 MiB and rounds it
/// up to a multiple of 4 MiB.
fn allocator_block(size: u64) -> u64 {
    const STEP: u64 = 4 << 20;
    size.clamp(STEP, 256 << 20).div_ceil(STEP) * STEP
}

/// Allocations of their own: how many are live and how many there may be.
#[derive(Clone, Copy, Debug)]
struct Dedicated {
    live: u32,
    limit: u32,
}

impl Dedicated {
    /// Whether an image of `size` bytes, placed in blocks of `block`, is given
    /// memory of its own: over half a block, or over a quarter of one for an
    /// image made to be kept.
    fn takes(self, size: u64, block: u64, lasting: bool) -> bool {
        let over = if lasting { block / 4 } else { block / 2 };
        size > over && self.live < self.limit
    }
}

/// Whether a texture can be placed in device memory the host cannot map.
///
/// Asked of a small image made the way `create_texture` makes a render target,
/// and destroyed at once: the memory types an image may use are not every type
/// the device lists. One image answers for every texture because the spec makes
/// `memoryTypeBits` the same for color images of the same tiling, create flags
/// and external handle types, whatever their format, usage or sample count;
/// `create_texture` makes them all optimal, with no flags and no handle types.
/// Depth and stencil formats are not covered by that, and are not asked.
///
/// If the image cannot be made, every type the device lists is taken instead,
/// which is what this decided from before #462.
fn textures_reach_device_only_memory(
    device: &ash::Device,
    memory: &vk::PhysicalDeviceMemoryProperties,
) -> bool {
    let device_only = |index: usize| {
        // Device-local as well as unmapped: the allocator places a texture
        // in a device-local type, so that is the kind whose block size counts.
        let flags = memory.memory_types[index].property_flags;
        flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            && !flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE)
            && !flags.contains(vk::MemoryPropertyFlags::LAZILY_ALLOCATED)
    };
    let count = memory.memory_type_count as usize;
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .extent(vk::Extent3D {
            width: 16,
            height: 16,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(
            vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::COLOR_ATTACHMENT,
        )
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: the device is live, and the image is destroyed before return
    // without memory ever being bound to it.
    let reachable = unsafe {
        device.create_image(&info, None).ok().map(|image| {
            let bits = device.get_image_memory_requirements(image).memory_type_bits;
            device.destroy_image(image, None);
            bits
        })
    };
    let reachable = reachable.unwrap_or(u32::MAX);
    (0..count).any(|i| reachable & (1 << i) != 0 && device_only(i))
}

pub(crate) fn device_name(props: &vk::PhysicalDeviceProperties) -> String {
    // SAFETY: the driver guarantees a NUL-terminated name.
    unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn api_version_string(v: u32) -> String {
    format!(
        "{}.{}.{}",
        vk::api_version_major(v),
        vk::api_version_minor(v),
        vk::api_version_patch(v)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hold is for a buffer that would be freed as idle, not for one whose
    /// memory something else has to have.
    #[cfg(feature = "dma-buf")]
    #[test]
    fn a_held_buffer_is_given_back_where_shared_memory_runs_out() {
        use emblema_hal::{Extent2D, PixelFormat, TextureDescriptor};
        let Ok(mut ctx) = VulkanContext::with_config(ContextConfig::default()) else {
            eprintln!("no Vulkan device; not run");
            return;
        };
        if !ctx.capabilities().sample_counts.supports(4) {
            return;
        }
        let (size, format) = (Extent2D::new(16, 16), PixelFormat::Rgba8Unorm);
        let _hold = ctx.hold_pass_buffers(size, format);
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(size, format))
            .expect("texture");
        let mut batch = emblema_hal::Batch::new();
        let shade = emblema_hal::Material::solid([1.0; 4]);
        let corners = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]];
        batch
            .push(&corners, &[0, 1, 2], shade, emblema_hal::BlendMode::SrcOver)
            .expect("push");
        let pass = emblema_hal::PassDescriptor::clear([0.0; 4]).with_samples(4);
        ctx.submit_batch(&mut texture, &batch, pass).expect("draw");
        assert_eq!(ctx.pass_buffers_kept(), 1);

        let tries = std::cell::Cell::new(0);
        let short = |after: u32, error| {
            tries.set(0);
            let tries = &tries;
            move |_: &ash::Device| {
                tries.set(tries.get() + 1);
                match tries.get() > after {
                    true => Ok(()),
                    false => Err(error),
                }
            }
        };
        let (device, host) = (
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
            vk::Result::ERROR_OUT_OF_HOST_MEMORY,
        );
        // Another failure is not for want of memory, and costs nothing.
        let other = vk::Result::ERROR_INVALID_EXTERNAL_HANDLE;
        assert_eq!(ctx.again_with_room(0, 1, short(1, other)), Err(other));
        assert_eq!((tries.get(), ctx.pass_buffers_kept()), (1, 1));

        assert_eq!(ctx.again_with_room(0, 1, short(1, device)), Ok(()));
        assert_eq!((tries.get(), ctx.pass_buffers_kept()), (2, 0));
        // With nothing left to give back there is no use in trying again.
        assert_eq!(ctx.again_with_room(0, 1, short(1, host)), Err(host));
        assert_eq!(tries.get(), 1);
        ctx.submit_batch(&mut texture, &batch, pass).expect("draw");
        ctx.destroy_texture(texture);
    }

    /// Over half a block, and while there is room under the driver's count.
    #[test]
    fn an_image_over_half_a_block_has_memory_of_its_own() {
        const MIB: u64 = 1 << 20;
        let free = Dedicated {
            live: 0,
            limit: 2048,
        };
        assert!(!free.takes(12 * MIB, 24 * MIB, false));
        assert!(free.takes(12 * MIB + 1, 24 * MIB, false));
        // One made to be kept, over a quarter.
        assert!(!free.takes(6 * MIB, 24 * MIB, true));
        assert!(free.takes(6 * MIB + 1, 24 * MIB, true));
        let full = Dedicated {
            live: 2048,
            limit: 2048,
        };
        assert!(!full.takes(20 * MIB, 24 * MIB, false));
        assert!(!full.takes(20 * MIB, 24 * MIB, true));
        // A driver that reports no allocations to spare gets none, and so
        // does one before Vulkan 1.1.
        assert!(!Dedicated { live: 0, limit: 0 }.takes(20 * MIB, 24 * MIB, true));
    }

    /// Measured against the block the allocator makes, not the one asked for.
    #[test]
    fn the_block_an_image_is_measured_by_is_the_allocators() {
        const MIB: u64 = 1 << 20;
        assert_eq!(allocator_block(1), 4 * MIB);
        assert_eq!(allocator_block(10 * MIB), 12 * MIB);
        assert_eq!(allocator_block(24 * MIB), 24 * MIB);
        assert_eq!(allocator_block(512 * MIB), 256 * MIB);
    }

    /// Each workaround changes what it is for, on and off and one at a time:
    /// what is decided is what the context does, after a recovery too.
    #[test]
    fn a_workaround_decided_is_one_done() {
        use emblema_hal::workarounds::{Setting, ENVIRONMENT};
        type Done = fn(&VulkanContext) -> bool;
        let each: &[(Workaround, Done)] = &[
            (Workaround::SampleDestination, |c| c.samples_destination),
            (Workaround::ShadeStencilMasks, |c| c.shades_masks),
            (Workaround::SplitCopiesOntoTiles, |c| {
                c.splits_copies_onto_tiles
            }),
            (Workaround::SplitLongSubmissions, |c| {
                c.splits_long_submissions
            }),
            (Workaround::AvoidMixedBlendFactors, |c| {
                !c.capabilities().mixed_blend_factors
            }),
            #[cfg(feature = "gpu")]
            (Workaround::RepeatPendingBarriers, |c| {
                c.loses_pending_barriers
            }),
            #[cfg(feature = "gpu")]
            (Workaround::RefuseStencilWriteMasks, |c| {
                !c.gpu_limits().stencil_write_mask
            }),
            #[cfg(feature = "gpu")]
            (Workaround::RefuseSeparateStencilWriteMasks, |c| {
                !c.gpu_limits().stencil_write_mask_per_face
            }),
            #[cfg(feature = "gpu")]
            (Workaround::RefuseVertexReadsOfTargets, |c| {
                !c.gpu_limits().vertex_reads_render_targets
            }),
            #[cfg(all(unix, feature = "dma-buf"))]
            (Workaround::RefuseDrawsIntoImports, |c| {
                !c.draws_reach_imports
            }),
            (Workaround::RefuseSubresourceLoads, |c| {
                !c.capabilities.gpu.subresource_load
            }),
        ];
        if std::env::var_os(ENVIRONMENT).is_some() {
            eprintln!("skipping: {ENVIRONMENT} is set");
            return;
        }
        for &(on, _) in each {
            let mut workarounds = Workarounds::default();
            for &(workaround, _) in each {
                let setting = if workaround == on {
                    Setting::On
                } else {
                    Setting::Off
                };
                workarounds = workarounds.set(workaround, setting);
            }
            let config = ContextConfig {
                workarounds,
                ..Default::default()
            };
            let Ok(mut ctx) = VulkanContext::with_config(config) else {
                eprintln!("skipping: no Vulkan device");
                return;
            };
            for recovered in [false, true] {
                if recovered {
                    ctx.recover().expect("recover");
                }
                for (workaround, done) in each {
                    assert_eq!(
                        done(&ctx),
                        *workaround == on,
                        "{workaround} with {on} alone on, recovered {recovered}"
                    );
                }
            }
        }
    }

    fn memory(
        heaps: &[(u64, vk::MemoryHeapFlags)],
        count: u32,
    ) -> vk::PhysicalDeviceMemoryProperties {
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_heap_count: count,
            ..Default::default()
        };
        for (slot, &(size, flags)) in memory.memory_heaps.iter_mut().zip(heaps) {
            *slot = vk::MemoryHeap { size, flags };
        }
        memory
    }

    /// The kind of device first, then a driver that is the GPU's own.
    #[test]
    fn auto_takes_a_gpu_s_own_driver_and_its_kind_before_that() {
        let (discrete, integrated, cpu) = (
            vk::PhysicalDeviceType::DISCRETE_GPU,
            vk::PhysicalDeviceType::INTEGRATED_GPU,
            vk::PhysicalDeviceType::CPU,
        );
        let own = |kind| Rank::of(kind, true, false);
        let dozen = |kind| Rank::of(kind, true, true);
        let portability = |kind| Rank::of(kind, false, false);
        // A Snapdragon X, and an Apple-silicon Mac.
        assert!(own(integrated) > dozen(integrated));
        assert!(own(integrated) > portability(integrated));
        // Two GPUs, of which only the faster lacks a driver of its own.
        assert!(dozen(discrete) > own(integrated));
        // And nothing else but a software one.
        assert!(dozen(integrated) > own(cpu));

        // Both as a Snapdragon X gives them.
        assert!(is_dozen_name(
            "Microsoft Direct3D12 (Qualcomm(R) Adreno(TM) X1-85 GPU)"
        ));
        assert!(!is_dozen_name("Qualcomm(R) Adreno(TM) X1-85 GPU"));
    }

    /// The largest of the device-local heaps, a host heap larger than all of
    /// them left out, and none at all reported as 0.
    #[test]
    fn the_largest_device_local_heap_is_the_one_reported() {
        let local = vk::MemoryHeapFlags::DEVICE_LOCAL;
        let host = vk::MemoryHeapFlags::empty();
        let gib = 1u64 << 30;
        assert_eq!(
            largest_device_local_heap(&memory(
                &[(8 * gib, local), (64 * gib, host), (256 << 20, local)],
                3
            )),
            8 * gib
        );
        assert_eq!(
            largest_device_local_heap(&memory(&[(64 * gib, host)], 1)),
            0
        );
        assert_eq!(largest_device_local_heap(&memory(&[], 0)), 0);
    }

    /// Heaps past the count the driver gives are not its, and a count past
    /// the array's length reads no further than the array.
    #[test]
    fn the_heap_count_bounds_what_is_read() {
        let local = vk::MemoryHeapFlags::DEVICE_LOCAL;
        let gib = 1u64 << 30;
        assert_eq!(
            largest_device_local_heap(&memory(&[(gib, local), (4 * gib, local)], 1)),
            gib
        );
        assert_eq!(
            largest_device_local_heap(&memory(&[(gib, local), (4 * gib, local)], u32::MAX)),
            4 * gib
        );
    }
}

/// A test's stand-in for a device that does not finish what it was given,
/// which nothing here can make a device do.
///
/// Armed with a count, the next that many waits end as timeouts without the
/// device being asked, and the fence each was for is then held: every later
/// look at it, waited or not, finds it unfinished, until the test lets go.
/// Without the hold, whether what timed out is still unfinished a moment
/// later is the device's to say, and a test of what a timeout leaves behind
/// would be reading a race.
///
/// A held fence is known by its handle, so the test lets go before anything
/// destroys it. The context's teardown need not: it asks the device itself,
/// and asks about no fence after.
#[cfg(feature = "gpu")]
#[derive(Default)]
pub(crate) struct Stalled {
    /// Whether there is anything to look at, so that a context no test has
    /// armed pays one load for this and takes no lock.
    armed: std::sync::atomic::AtomicBool,
    state: std::sync::Mutex<StalledState>,
}

#[cfg(feature = "gpu")]
#[derive(Default)]
struct StalledState {
    /// Waits still to end as timeouts.
    left: u32,
    /// The fences of the waits that did.
    held: Vec<vk::Fence>,
}

#[cfg(feature = "gpu")]
impl Stalled {
    fn state(&self) -> std::sync::MutexGuard<'_, StalledState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Have the next `count` waits time out, and hold their fences.
    pub(crate) fn arm(&self, count: u32) {
        self.state().left = count;
        self.armed.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Let go of everything: no wait is left to time out, and no fence is
    /// held, so the device's own answer is the answer again.
    pub(crate) fn release(&self) {
        if !self.armed.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut state = self.state();
        state.left = 0;
        state.held.clear();
    }

    /// Whether `fence` is to be reported unfinished without asking the
    /// device: it is held, or this is a wait and one is left to time out.
    fn holds(&self, fence: vk::Fence, waits: bool) -> bool {
        if !self.armed.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let mut state = self.state();
        if state.held.contains(&fence) {
            return true;
        }
        if waits && state.left > 0 {
            state.left -= 1;
            state.held.push(fence);
            return true;
        }
        false
    }
}
