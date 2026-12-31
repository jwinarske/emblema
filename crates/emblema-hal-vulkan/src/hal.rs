//! The backend's implementation of the rendering HAL.
//!
//! Thin by design: every method forwards to an inherent method on
//! [`VulkanContext`]. Keeping the concrete API usable directly matters for
//! bring-up and for tests that need backend specifics, while the trait is what
//! the renderer and the conformance harness talk to.

use crate::device::VulkanContext;
use crate::fence::VulkanFence;
use crate::resource::VulkanTexture;
use emblema_hal::{
    Batch, Capabilities, Extent2D, Hal, HalContext, HalTexture, PassDescriptor, PixelFormat,
    Result, TextureDescriptor,
};
// Only the dma-buf export entry point names a modifier.
#[cfg(feature = "dma-buf")]
use emblema_hal::Modifier;

/// Marker naming the Vulkan backend's family of types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VulkanHal;

impl Hal for VulkanHal {
    type Context = VulkanContext;
    type Texture = VulkanTexture;
    type Fence = VulkanFence;

    const NAME: &'static str = "vulkan";
}

impl HalTexture for VulkanTexture {
    fn extent(&self) -> Extent2D {
        VulkanTexture::extent(self)
    }

    fn format(&self) -> PixelFormat {
        VulkanTexture::format(self)
    }
}

impl HalContext for VulkanContext {
    type Hal = VulkanHal;

    fn capabilities(&self) -> &Capabilities {
        VulkanContext::capabilities(self)
    }

    fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<VulkanTexture> {
        VulkanContext::create_texture(self, desc)
    }

    fn destroy_texture(&mut self, texture: VulkanTexture) {
        VulkanContext::destroy_texture(self, texture)
    }

    fn register_program(&mut self, program: &emblema_hal::RuntimeProgram) -> Result<u32> {
        VulkanContext::register_program(self, program)
    }

    fn prepare_pipelines(&mut self, format: PixelFormat, samples: u32) -> Result<()> {
        VulkanContext::prepare_pipelines(self, format, samples)
    }

    fn submit_batch(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
    ) -> Result<()> {
        VulkanContext::submit_batch(self, target, batch, pass)
    }

    fn submit_batch_textured(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
    ) -> Result<()> {
        VulkanContext::submit_batch_textured(self, target, batch, pass, textures)
    }

    fn record_batch_textured(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
    ) -> Result<()> {
        VulkanContext::record_batch_textured(self, target, batch, pass, textures)
    }

    fn record_write_texture(&mut self, texture: &mut VulkanTexture, pixels: &[u8]) -> Result<()> {
        VulkanContext::record_write_texture(self, texture, pixels)
    }

    fn copy_texture(&mut self, source: &VulkanTexture, target: &mut VulkanTexture) -> Result<()> {
        VulkanContext::copy_texture(self, source, target)
    }

    fn record_copy_texture(
        &mut self,
        source: &VulkanTexture,
        target: &mut VulkanTexture,
    ) -> Result<()> {
        VulkanContext::record_copy_texture(self, source, target)
    }

    fn record_copy_into(
        &mut self,
        source: &VulkanTexture,
        target: &mut VulkanTexture,
        at: [u32; 2],
    ) -> Result<()> {
        VulkanContext::record_copy_into(self, source, target, at)
    }

    fn finish_recorded(&mut self) -> Result<()> {
        VulkanContext::finish_recorded(self)
    }

    fn read_texture(&mut self, texture: &mut VulkanTexture) -> Result<Vec<u8>> {
        VulkanContext::read_texture(self, texture)
    }

    fn write_texture(&mut self, texture: &mut VulkanTexture, pixels: &[u8]) -> Result<()> {
        VulkanContext::write_texture(self, texture, pixels)
    }

    fn write_texture_region(
        &mut self,
        texture: &mut VulkanTexture,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        VulkanContext::write_texture_region(self, texture, origin, extent, pixels)
    }

    #[cfg(feature = "dma-buf")]
    fn create_exportable_texture(
        &mut self,
        extent: Extent2D,
        format: PixelFormat,
        modifiers: &[Modifier],
    ) -> Result<VulkanTexture> {
        VulkanContext::create_exportable_texture(self, extent, format, modifiers)
    }

    #[cfg(feature = "dma-buf")]
    fn export_texture(
        &mut self,
        texture: &VulkanTexture,
    ) -> Result<emblema_hal::ExternalImageDesc> {
        VulkanContext::export_texture(self, texture)
    }

    #[cfg(feature = "dma-buf")]
    fn import_texture(
        &mut self,
        image: emblema_hal::ExternalImageDesc,
        extent: Extent2D,
        format: PixelFormat,
    ) -> Result<VulkanTexture> {
        VulkanContext::import_texture(self, image, extent, format)
    }

    #[cfg(feature = "dma-buf")]
    fn import_sampled_texture(
        &mut self,
        image: emblema_hal::ExternalImageDesc,
        extent: Extent2D,
        format: PixelFormat,
    ) -> Result<VulkanTexture> {
        VulkanContext::import_sampled_texture(self, image, extent, format)
    }

    fn submit_batch_deferred_textured(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
    ) -> Result<VulkanFence> {
        VulkanContext::submit_batch_deferred_synchronized(
            self,
            target,
            batch,
            pass,
            textures,
            Default::default(),
        )
    }

    fn retire_fence(&mut self, fence: VulkanFence) {
        VulkanContext::retire_fence(self, fence)
    }

    fn hold_pass_buffers(
        &mut self,
        extent: Extent2D,
        format: PixelFormat,
    ) -> emblema_hal::PassBufferHold {
        VulkanContext::hold_pass_buffers(self, extent, format)
    }

    fn is_lost(&self) -> bool {
        VulkanContext::is_lost(self)
    }

    fn mark_lost(&self) {
        VulkanContext::mark_lost(self);
    }

    fn recover(&mut self) -> Result<()> {
        VulkanContext::recover(self)
    }

    fn recoveries(&self) -> u64 {
        VulkanContext::recoveries(self)
    }
}
