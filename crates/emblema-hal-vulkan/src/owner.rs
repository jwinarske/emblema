//! Who destroys the instance and the device, and when.
//!
//! The context uses both and is nearly always their only owner, so they go
//! when it does. They are shared, and not the context's own, for two others:
//! a device made again after a loss is on the instance the lost one was made
//! on, and goes before it; and a pipeline being built on another thread
//! (`gpu::PipelineJob`) uses the device for as long as the driver's compiler
//! takes, which can be minutes. A context dropped then must not destroy the
//! device under the build, and should not wait for it, so whichever is done
//! last destroys the device, on its own thread. Vulkan lets any thread
//! destroy either, given that nothing else is using it, which being the last
//! owner is.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ash::vk;

use crate::validation::ValidationLog;

/// An instance, and the messenger made on it.
pub(crate) struct InstanceOwner {
    pub(crate) instance: ash::Instance,
    pub(crate) messenger: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    /// What the messenger writes to, through a pointer of its own.
    pub(crate) _log: Arc<ValidationLog>,
    /// The loader the instance's functions are in, which must not be
    /// unloaded before the instance is destroyed: an owner can outlive the
    /// context, whose own copy goes with it.
    pub(crate) _entry: ash::Entry,
}

impl Drop for InstanceOwner {
    fn drop(&mut self) {
        // SAFETY: every device made from the instance holds this, so each is
        // gone. The messenger goes before the instance, and before the log
        // its callback points at, which is dropped after this.
        unsafe {
            if let Some((loader, messenger)) = self.messenger.take() {
                loader.destroy_debug_utils_messenger(messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

/// A device, and the instance it was made on.
pub(crate) struct DeviceOwner {
    pub(crate) device: ash::Device,
    pub(crate) lost: Lost,
    /// Dropped after the device is destroyed.
    pub(crate) instance: Arc<InstanceOwner>,
}

/// Whether a handle was told that the device is lost, for the context to
/// record ([`crate::VulkanContext::is_lost`]): a handle has this and not the
/// context.
///
/// One for a device, shared by itself and not with the device, so that a
/// [`crate::VulkanFence`] kept past its context does not keep that as well.
#[derive(Clone, Default)]
pub(crate) struct Lost(Arc<AtomicBool>);

impl Lost {
    /// The driver's error to a handle, a loss noted.
    pub(crate) fn told(&self, what: &str, e: vk::Result) -> emblema_hal::Error {
        if e == vk::Result::ERROR_DEVICE_LOST {
            self.0.store(true, Ordering::Release);
        }
        crate::resource::backend_err(what, e)
    }

    pub(crate) fn seen(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Drop for DeviceOwner {
    fn drop(&mut self) {
        // SAFETY: the context destroys what it made, with nothing in flight,
        // before it lets go of this, and a build holds this until it is done
        // with the device and has destroyed what it made.
        unsafe { self.device.destroy_device(None) };
    }
}
