//! The transient stencil attachment clipping is built on.
//!
//! Made by the first submission that clips at a size and sample count, and
//! kept for the next: see `kept.rs`. Like the multisample buffer it is
//! written during a pass and never read again, so nothing carries over in it.
//!
//! # Why not a `VulkanTexture`
//!
//! Nearly every other image in this backend goes through `create_texture`,
//! which is keyed by [`emblema_hal::PixelFormat`]. A stencil format is not one of
//! those and should not become one: `PixelFormat` describes what a caller can
//! render into and read back, and nothing above the HAL can do either with a
//! stencil buffer. Widening it to carry a format only this file allocates would
//! put a variant every backend must handle into the public surface.

use crate::device::VulkanContext;
use crate::render::sample_flags;
use crate::resource::{backend_err, WithDetail};
use ash::vk;
use emblema_hal::{Error, Extent2D, Result};
use gpu_allocator::vulkan::Allocation;
use gpu_allocator::MemoryLocation;

/// A stencil attachment and the memory behind it.
pub struct StencilBuffer {
    pub image: vk::Image,
    pub view: vk::ImageView,
    allocation: Option<Allocation>,
    /// Its memory where that is lazily allocated and not from the blocks,
    /// and the size it would be if backed.
    lazy: Option<(vk::DeviceMemory, u64)>,
}

impl StencilBuffer {
    /// The bytes it takes of the blocks: none where its memory is lazily
    /// allocated.
    pub(crate) fn pooled_size(&self) -> u64 {
        self.allocation.as_ref().map_or(0, Allocation::size)
    }

    /// Its memory, where that is lazily allocated.
    pub(crate) fn lazy_memory(&self) -> Option<vk::DeviceMemory> {
        self.lazy.map(|(memory, _)| memory)
    }

    /// Release the image, its view, and its memory.
    ///
    /// Explicit rather than a `Drop` implementation because freeing needs the
    /// device and the allocator, and threading those into a destructor would
    /// mean storing a handle to the context inside every buffer.
    pub fn destroy(mut self, ctx: &mut VulkanContext) {
        let device = ctx.raw_device().clone();
        // SAFETY: the caller has given up the buffer, and the submission that
        // used it was waited on before this runs.
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
        }
        if let Some(allocation) = self.allocation.take() {
            let _ = ctx.free(allocation, MemoryLocation::GpuOnly);
        }
        if let Some((memory, size)) = self.lazy.take() {
            // SAFETY: the image it was bound to is destroyed.
            unsafe { device.free_memory(memory, None) };
            ctx.lazy_pass_bytes -= size;
        }
    }
}

/// A stencil format this device can use as a depth/stencil attachment.
///
/// `S8_UINT` first because it carries no depth component and so costs the least
/// memory and bandwidth, but it is optional and several drivers do not offer
/// it. The two combined formats after it are the ones the specification
/// requires at least one of, so this cannot come back empty on a conformant
/// device.
pub fn stencil_format(ctx: &VulkanContext) -> Result<vk::Format> {
    let candidates = [
        vk::Format::S8_UINT,
        vk::Format::D24_UNORM_S8_UINT,
        vk::Format::D32_SFLOAT_S8_UINT,
    ];
    for format in candidates {
        let properties = unsafe {
            ctx.raw_instance()
                .get_physical_device_format_properties(ctx.raw_physical_device(), format)
        };
        if properties
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
        {
            return Ok(format);
        }
    }
    Err(Error::Unsupported(
        "no stencil attachment format; this device cannot clip by a path",
    ))
}

/// About how many bytes a sample of `format`, one of [`stencil_format`]'s, takes.
pub(crate) fn texel_bytes(format: vk::Format) -> u64 {
    match format {
        vk::Format::S8_UINT => 1,
        vk::Format::D24_UNORM_S8_UINT => 4,
        _ => 8,
    }
}

/// Allocate a stencil attachment matching a target.
///
/// The sample count must match the color attachment it is used beside, which is
/// what makes a clip edge antialiase along with the shape it confines: with
/// multisampling the stencil is per sample, so a clip boundary crossing a pixel
/// admits some of its samples and not others.
pub fn create(
    ctx: &mut VulkanContext,
    extent: Extent2D,
    samples: u32,
    format: vk::Format,
) -> Result<StencilBuffer> {
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(sample_flags(samples))
        .tiling(vk::ImageTiling::OPTIMAL)
        // Transient tells a tiler this never needs to reach main memory, which
        // is the whole point of discarding it at the end of the pass.
        .usage(
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
                | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT,
        )
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);

    let device = ctx.raw_device().clone();
    let image =
        unsafe { device.create_image(&info, None) }.map_err(|e| backend_err("create_image", e))?;

    let requirements = unsafe { device.get_image_memory_requirements(image) };
    // Cleared when its pass begins and discarded when it ends, so on a
    // tiling GPU it never leaves the tile: memory that is committed only
    // if it does costs nothing there. From the blocks where there is none.
    let lazy = match ctx.bind_lazily_allocated(image, requirements) {
        Ok(lazy) => lazy,
        Err(e) => {
            unsafe { device.destroy_image(image, None) };
            return Err(e);
        }
    };
    let allocation = if lazy.is_some() {
        None
    } else {
        let allocation = match ctx.allocate_image("stencil", image, requirements, false) {
            Ok(allocation) => allocation,
            Err(e) => {
                unsafe { device.destroy_image(image, None) };
                return Err(Error::OutOfMemory {
                    what: "stencil memory",
                }
                .with_detail(e));
            }
        };
        if let Err(e) =
            unsafe { device.bind_image_memory(image, allocation.memory(), allocation.offset()) }
        {
            let _ = ctx.free(allocation, MemoryLocation::GpuOnly);
            unsafe { device.destroy_image(image, None) };
            return Err(backend_err("bind_image_memory", e));
        }
        Some(allocation)
    };
    let release = |ctx: &mut VulkanContext, allocation: Option<Allocation>| {
        if let Some(allocation) = allocation {
            let _ = ctx.free(allocation, MemoryLocation::GpuOnly);
        }
        if let Some(memory) = lazy {
            // SAFETY: the caller destroys the image it was bound to first.
            unsafe { ctx.raw_device().free_memory(memory, None) };
        }
    };

    // The view names only the stencil aspect even where the format carries a
    // depth component too, since nothing here reads or writes depth.
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(aspect_mask(format))
                .level_count(1)
                .layer_count(1),
        );
    match unsafe { device.create_image_view(&view_info, None) } {
        Ok(view) => {
            let lazy = lazy.map(|memory| (memory, requirements.size));
            ctx.lazy_pass_bytes += lazy.map_or(0, |(_, size)| size);
            Ok(StencilBuffer {
                image,
                view,
                allocation,
                lazy,
            })
        }
        Err(e) => {
            unsafe { device.destroy_image(image, None) };
            release(ctx, allocation);
            Err(backend_err("create_image_view", e))
        }
    }
}

/// The aspects a format actually carries.
///
/// A combined format's view must name both aspects even though only the stencil
/// one is used; naming just the stencil aspect of a depth/stencil image is
/// invalid for an attachment view.
pub fn aspect_mask(format: vk::Format) -> vk::ImageAspectFlags {
    match format {
        vk::Format::S8_UINT => vk::ImageAspectFlags::STENCIL,
        _ => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
    }
}
