//! Vulkan WSI presentation via VkSwapchainKHR.
//!
//! Surface from raw-window-handle through ash-window. FIFO by default, MAILBOX
//! when low latency is requested and available; SUBOPTIMAL and OUT_OF_DATE are
//! handled by reconfigure.

pub mod swapchain;

pub use emblema_present::FrameSerial;
pub use swapchain::{swapchain_extent, PresentMode, SwapchainOptions, SwapchainTarget};

/// The instance extensions this crate calls into, by the names
/// [`emblema_hal_vulkan::VulkanContext::has_instance_extension`] takes.
pub(crate) const SURFACE: &str = "VK_KHR_surface";
pub(crate) const HEADLESS_SURFACE: &str = "VK_EXT_headless_surface";
/// The device extension a swapchain is made with.
pub(crate) const SWAPCHAIN: &str = "VK_KHR_swapchain";

/// Create a surface with no window behind it.
///
/// `VK_EXT_headless_surface` exists so that the presentation path can be
/// exercised where no display is: capability queries, format negotiation,
/// present mode selection, acquisition, presentation and recreation all behave
/// as they do against a real window, and nothing is shown.
///
/// Offered here rather than confined to a test because the value is not only in
/// testing. A conformance run on a build machine, a soak test in CI, and a
/// developer on a headless box all want the same thing, and each would
/// otherwise write this themselves.
///
/// Returns [`emblema_hal::Error::Unsupported`] where the instance was made
/// without the extension, which it is wherever the loader does not offer it:
/// a normal thing for an older driver, and for a vendor's own. VeriSilicon's
/// on an i.MX 8M Plus offers only the surface and Wayland ones, and
/// KosmicKrisp on macOS none. And where the instance has it from another
/// driver but the context's device cannot present to it.
///
/// # Safety
///
/// The returned surface is the caller's to destroy, with
/// `vkDestroySurfaceKHR`, after the swapchain built on it has been destroyed.
pub fn create_headless_surface(
    ctx: &emblema_hal_vulkan::VulkanContext,
) -> emblema_hal::Result<ash::vk::SurfaceKHR> {
    // Asked first, not left to the call: without the extension the function
    // is `ash`'s stub, which panics where nothing can unwind and so aborts
    // the process rather than returning an error.
    if !ctx.has_instance_extension(HEADLESS_SURFACE) {
        return Err(emblema_hal::Error::Unsupported(
            "a headless surface; the instance was made without VK_EXT_headless_surface",
        ));
    }
    let loader = ash::ext::headless_surface::Instance::new(ctx.raw_entry(), ctx.raw_instance());
    let info = ash::vk::HeadlessSurfaceCreateInfoEXT::default();
    // SAFETY: the instance outlives the surface, and the create info holds no
    // borrowed data.
    let surface = unsafe { loader.create_headless_surface(&info, None) }.map_err(|e| {
        emblema_hal::Error::Backend {
            backend: "vulkan",
            detail: format!("create_headless_surface: {e:?}"),
        }
    })?;
    // And the context's own device has to be able to present to it, which an
    // instance having the extension does not say: the extension is any
    // driver's, the device is one. LunarG's macOS SDK installs MoltenVK, which
    // offers it, beside KosmicKrisp, which does not, so the instance makes a
    // headless surface no swapchain on KosmicKrisp can use. Refused here, as
    // the extension's absence is, rather than handed over to fail later.
    let surfaces = ash::khr::surface::Instance::new(ctx.raw_entry(), ctx.raw_instance());
    // SAFETY: the surface was just made on this instance, and the physical
    // device and queue family are the context's own.
    let presentable = unsafe {
        surfaces.get_physical_device_surface_support(
            ctx.raw_physical_device(),
            ctx.queue_family_index(),
            surface,
        )
    };
    match presentable {
        Ok(true) => Ok(surface),
        // A "no" is the device's answer, and an error is the driver failing to
        // give one; only the first is a capability.
        answer => {
            // SAFETY: nothing was built on it.
            unsafe { surfaces.destroy_surface(surface, None) };
            match answer {
                Err(e) => Err(emblema_hal::Error::Backend {
                    backend: "vulkan",
                    detail: format!("get_physical_device_surface_support: {e:?}"),
                }),
                _ => Err(emblema_hal::Error::Unsupported(
                    "a headless surface; this context's device cannot present to one",
                )),
            }
        }
    }
}

/// Create a surface for a window the caller owns, from its raw handles.
///
/// This is the windowed counterpart to [`create_headless_surface`]: the same
/// [`SwapchainTarget`] is built on whatever this returns. The handles come from
/// a windowing library -- `winit` and anything else implementing
/// `raw-window-handle` 0.6 -- so this crate names a window system without
/// depending on one.
///
/// The platform surface extension the window needs must be on the instance:
/// `VK_KHR_win32_surface` on Windows, Wayland or Xlib/XCB on Linux, metal on
/// Apple, android on Android. The `emblema` facade enables the matching one per
/// target; a caller building a context by hand turns on the matching
/// `emblema-hal-vulkan` surface feature itself. Returns
/// [`emblema_hal::Error::Unsupported`] where it is absent, rather than letting
/// `ash`'s stub abort the process.
///
/// # Safety
///
/// The handles must be valid and name a live window: this forwards them to
/// `ash_window::create_surface`, which the driver dereferences. The window must
/// outlive every swapchain built on the returned surface, and the surface is
/// the caller's to destroy with [`destroy_surface`] once those are gone.
pub unsafe fn create_window_surface(
    ctx: &emblema_hal_vulkan::VulkanContext,
    display: raw_window_handle::RawDisplayHandle,
    window: raw_window_handle::RawWindowHandle,
) -> emblema_hal::Result<ash::vk::SurfaceKHR> {
    // ash-window names the extensions this window system needs; checking them
    // before the call is what keeps a missing one an error here rather than an
    // abort inside the stub the loader leaves where an extension is off.
    let required = ash_window::enumerate_required_extensions(display).map_err(|e| {
        emblema_hal::Error::Backend {
            backend: "vulkan",
            detail: format!("enumerate_required_extensions: {e:?}"),
        }
    })?;
    for &raw in required {
        // SAFETY: ash-window returns static, NUL-terminated extension names.
        let name = unsafe { std::ffi::CStr::from_ptr(raw) };
        let present = name
            .to_str()
            .is_ok_and(|name| ctx.has_instance_extension(name));
        if !present {
            return Err(emblema_hal::Error::Unsupported(
                "a window surface; the instance was made without the platform surface extension this window needs",
            ));
        }
    }
    // SAFETY: the required extensions were confirmed present just above, the
    // instance outlives the surface, and the handle validity is the caller's to
    // uphold under this function's own contract.
    unsafe {
        ash_window::create_surface(ctx.raw_entry(), ctx.raw_instance(), display, window, None)
    }
    .map_err(|e| emblema_hal::Error::Backend {
        backend: "vulkan",
        detail: format!("create_surface: {e:?}"),
    })
}

/// The instance extension [`create_metal_surface`] calls into.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) const METAL_SURFACE: &str = "VK_EXT_metal_surface";

/// Create a surface for a `CAMetalLayer` the caller made.
///
/// For a caller that owns its layer rather than a window -- an embedder
/// with its own `NSView`, or a layer hosted in something that is not a
/// window at all. A caller with a `winit` window can use
/// [`create_window_surface`] instead, which finds or makes the view's layer
/// itself. Either way the driver is KosmicKrisp, through
/// `VK_EXT_metal_surface`, and creating windows stays the caller's business.
///
/// Returns [`emblema_hal::Error::Unsupported`] where the instance was made
/// without `VK_EXT_metal_surface`, which it is wherever the loader does not
/// offer it or the build left out `emblema-hal-vulkan`'s `metal-surface`
/// feature -- the `emblema` facade turns that on for Apple targets.
///
/// # Safety
///
/// `layer` must point at a live `CAMetalLayer`, which must outlive every
/// swapchain built on the returned surface. The surface is the caller's to
/// destroy with [`destroy_surface`] once those are gone.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub unsafe fn create_metal_surface(
    ctx: &emblema_hal_vulkan::VulkanContext,
    layer: std::ptr::NonNull<ash::vk::CAMetalLayer>,
) -> emblema_hal::Result<ash::vk::SurfaceKHR> {
    // Asked first, as for the headless surface: without the extension the
    // entry point is `ash`'s aborting stub.
    if !ctx.has_instance_extension(METAL_SURFACE) {
        return Err(emblema_hal::Error::Unsupported(
            "a Metal surface; the instance was made without VK_EXT_metal_surface",
        ));
    }
    let loader = ash::ext::metal_surface::Instance::new(ctx.raw_entry(), ctx.raw_instance());
    let info = ash::vk::MetalSurfaceCreateInfoEXT::default().layer(layer.as_ptr());
    // SAFETY: the extension is on the instance, the instance outlives the
    // surface, and the layer's validity is the caller's under this function's
    // contract.
    unsafe { loader.create_metal_surface(&info, None) }.map_err(|e| emblema_hal::Error::Backend {
        backend: "vulkan",
        detail: format!("create_metal_surface: {e:?}"),
    })
}

/// Release a surface created by [`create_headless_surface`],
/// [`create_window_surface`] or `create_metal_surface`.
///
/// # Safety
///
/// Every swapchain built on the surface must already have been destroyed.
pub unsafe fn destroy_surface(
    ctx: &emblema_hal_vulkan::VulkanContext,
    surface: ash::vk::SurfaceKHR,
) {
    // An instance without the surface extension made no surface to destroy,
    // and has only an aborting stub to destroy one with.
    if !ctx.has_instance_extension(SURFACE) {
        return;
    }
    let loader = ash::khr::surface::Instance::new(ctx.raw_entry(), ctx.raw_instance());
    unsafe { loader.destroy_surface(surface, None) };
}
