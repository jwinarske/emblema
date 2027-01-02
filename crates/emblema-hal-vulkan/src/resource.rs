//! Images, their memory, and getting pixels back to the CPU.
//!
//! Readback exists for the test apparatus rather than for the frame loop. The
//! entire golden and conformance corpus renders to an offscreen target and
//! compares the result, so this path is what turns "the device reported a
//! capability" into "the device produced these pixels".

use crate::device::VulkanContext;
use crate::recorded::Recorded;
use crate::split::{Landing, Piece};
use crate::tracked::{Tracked, Used};
use ash::vk;
use emblema_hal::{Error, Extent2D, PixelFormat, Result, TextureDescriptor, TextureUsage};
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;

/// An image, its backing memory, and the state needed to transition it.
///
/// Ownership is explicit: a texture must be handed back to
/// [`VulkanContext::destroy_texture`]. Automatic retirement belongs to the
/// fence waiter, which tracks GPU completion and cannot be built until there
/// is asynchronous work to track.
pub struct VulkanTexture {
    pub(crate) image: vk::Image,
    pub(crate) memory: TextureMemory,
    pub(crate) extent: Extent2D,
    pub(crate) format: PixelFormat,
    /// The layout the image is in once everything recorded so far has run, so
    /// the next operation knows what to transition from, and the queue family
    /// to acquire it into from `VK_QUEUE_FAMILY_FOREIGN_EXT` at its first
    /// transition, where it has to be and that is not recorded yet.
    ///
    /// Changed through a shared borrow because this tracks device-side state, not anything Rust
    /// aliasing rules are about: a texture being *sampled* is borrowed shared,
    /// and getting it into a readable layout is a transition the recorder has
    /// to make and record. Requiring a unique borrow for that would mean a
    /// batch could sample only one texture at a time.
    ///
    /// A dma-buf imported to be sampled holds another producer's frame. An
    /// external image must be created `UNDEFINED`, and a transition out of
    /// `UNDEFINED` may discard what it holds; an ownership acquire from the
    /// foreign queue is what the specification says keeps it.
    pub(crate) tracked: Tracked,
    pub(crate) usage: TextureUsage,
    /// How many mip levels the image was allocated with, the image included.
    pub(crate) mip_levels: u32,
    /// Whether it holds more than one sample a texel, which a copy to or
    /// from another image or a buffer cannot be made of.
    pub(crate) multisampled: bool,
    /// The device that made it, or `None` for an image wrapped with
    /// [`Self::wrap_image`], which no device here made and whose device the
    /// caller answers for.
    pub(crate) generation: Option<crate::generation::Tag>,
    /// The views and framebuffers kept for the passes that use it.
    pub(crate) views: crate::views::Views,
}

/// Where a texture's memory came from.
///
/// The distinction matters only at export: a dma-buf hands over a whole
/// allocation, so an image sharing one with other resources cannot be exported
/// without exporting them too.
pub(crate) enum TextureMemory {
    /// Suballocated from a pool. The common case, and not exportable.
    Pooled(Allocation),
    /// Its own, lazily allocated, and the size it would be if backed: a
    /// pass's multisample buffer, which a tiling GPU never backs. See
    /// `VulkanContext::bind_lazily_allocated`.
    Lazy(vk::DeviceMemory, u64),
    /// A whole allocation of its own, which is what export requires. Only the
    /// dma-buf path makes one, so the variant exists only where that does.
    #[cfg(feature = "dma-buf")]
    Dedicated(vk::DeviceMemory),
    /// Memory somebody else owns, and an image somebody else created.
    ///
    /// A swapchain's images are the case: the presentation engine allocates
    /// them, hands them out, and destroys them with the swapchain. Destroying
    /// one here would free a handle the engine still holds, so this variant
    /// exists to say "wrap it, do not own it" — a distinction the type system
    /// then keeps for us rather than leaving to a comment.
    Borrowed,
}

impl VulkanTexture {
    /// Wrap an image this backend did not create.
    ///
    /// The caller keeps ownership: destroying the returned texture releases
    /// nothing, which is what makes it safe to hand back a swapchain image the
    /// presentation engine still owns.
    pub fn wrap_image(
        image: vk::Image,
        extent: Extent2D,
        format: PixelFormat,
        layout: vk::ImageLayout,
    ) -> VulkanTexture {
        VulkanTexture {
            image,
            memory: TextureMemory::Borrowed,
            extent,
            format,
            tracked: Tracked::new(layout, None),
            // A swapchain image is one level. Nothing here allocated it, so
            // nothing here may claim it holds more than it was handed.
            mip_levels: 1,
            multisampled: false,
            usage: TextureUsage {
                render_target: true,
                sampled: false,
                ..TextureUsage::default()
            },
            generation: None,
            views: Default::default(),
        }
    }

    pub fn extent(&self) -> Extent2D {
        self.extent
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }

    pub fn raw_image(&self) -> vk::Image {
        self.image
    }

    /// The memory a multisample attachment is bound to and where, for an image
    /// of another format to be bound to as well: it is allocated for no one
    /// image (`VulkanContext::create_multisample_attachment`). `None` for any
    /// other texture, whose memory may be.
    pub(crate) fn shared_memory(&self) -> Option<(vk::DeviceMemory, u64)> {
        match &self.memory {
            TextureMemory::Pooled(allocation) if self.multisampled => {
                // SAFETY: only bound to, and by a caller that destroys what
                // it binds before this is freed.
                Some((unsafe { allocation.memory() }, allocation.offset()))
            }
            TextureMemory::Lazy(memory, _) => Some((*memory, 0)),
            _ => None,
        }
    }

    pub(crate) fn layout(&self) -> vk::ImageLayout {
        self.tracked.layout()
    }

    /// What it takes from the context's blocks of memory, if it does.
    pub(crate) fn pooled_size(&self) -> Option<u64> {
        match &self.memory {
            TextureMemory::Pooled(allocation) => Some(allocation.size()),
            _ => None,
        }
    }

    /// Whether this is another module's texture, lent to be sampled.
    pub(crate) fn is_lent(&self) -> bool {
        matches!(self.memory, TextureMemory::Borrowed) && self.usage.sampled
    }

    /// Refuses a copy to or from, a clear of, or a move to the presentation
    /// layout of an image that is another module's texture, lent to be
    /// sampled.
    ///
    /// Its owner tracks the layout it is in, and any of those here would
    /// leave it in another that only this handle knew of.
    pub(crate) fn check_not_lent(&self) -> Result<()> {
        if self.is_lent() {
            return Err(Error::Unsupported(
                "writing, clearing, presenting or reading back an image lent to be sampled",
            ));
        }
        Ok(())
    }

    /// Whether this is an image shared as a dma-buf: one made to be exported,
    /// or imported.
    fn is_shared(&self) -> bool {
        #[cfg(feature = "dma-buf")]
        return matches!(self.memory, TextureMemory::Dedicated(_));
        #[cfg(not(feature = "dma-buf"))]
        false
    }

    /// Whether the image is known to have been made to be copied to. One
    /// shared was not, and one wrapped has the usages its maker chose.
    pub(crate) fn takes_copies(&self) -> bool {
        matches!(self.memory, TextureMemory::Pooled(_))
    }

    /// Refuses a write to an image shared as a dma-buf. It was made with the
    /// usages that sharing it needs, and being copied to is not among them.
    fn check_takes_writes(&self) -> Result<()> {
        self.check_not_lent()?;
        if self.is_shared() {
            return Err(Error::Unsupported(
                "writing to an image that was imported or made to be exported",
            ));
        }
        Ok(())
    }

    /// Record a layout change made by an operation outside this module.
    pub(crate) fn set_layout(&self, layout: vk::ImageLayout) {
        self.tracked.set_layout(layout);
    }

    /// Assert the layout this image is *actually* in, after work outside emblema put it there.
    ///
    /// No barrier is recorded and nothing is submitted. This corrects what emblema believes, so that
    /// its next transition starts from the truth.
    ///
    /// # Why a caller needs this
    ///
    /// A texture written outside emblema's own submissions -- a raw `ash` pass on
    /// [`VulkanContext::raw_device`], or a producer on another queue -- keeps whatever layout emblema
    /// last recorded: the one passed to [`Self::wrap_image`], or its own last transition. The next
    /// transition then names that stale layout as `oldLayout`, and from `UNDEFINED` a driver is
    /// permitted to throw the contents away. A tiler does, because the barrier is where it decides
    /// whether to load the tile from memory at all; an immediate-mode desktop driver usually has
    /// nothing to discard and hides the bug completely.
    ///
    /// # Contract
    ///
    /// Call it after the outside work has been **submitted**, with the layout that work left the
    /// image in. It is an assertion, not a request: naming a layout the image is not in is undefined
    /// behavior of the ordinary Vulkan kind, and emblema cannot check it -- which is why this is a
    /// separate call rather than a parameter on something that looks like it does work.
    ///
    /// [`VulkanContext::raw_device`]: crate::VulkanContext::raw_device
    pub fn assume_layout(&self, layout: vk::ImageLayout) {
        self.tracked.set_layout(layout);
    }

    /// Bytes a tightly packed readback of this texture occupies.
    pub fn byte_size(&self) -> u64 {
        self.extent.area() * self.format.bytes_per_pixel() as u64
    }
}

/// Map a portable format onto Vulkan's enumeration.
pub(crate) fn vk_format(format: PixelFormat) -> vk::Format {
    match format {
        PixelFormat::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
        PixelFormat::Rgba8UnormSrgb => vk::Format::R8G8B8A8_SRGB,
        PixelFormat::Bgra8Unorm => vk::Format::B8G8R8A8_UNORM,
        PixelFormat::Bgra8UnormSrgb => vk::Format::B8G8R8A8_SRGB,
        PixelFormat::Rgb10A2Unorm => vk::Format::A2B10G10R10_UNORM_PACK32,
        PixelFormat::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
        PixelFormat::R8Unorm => vk::Format::R8_UNORM,
        PixelFormat::Rgba32Float => vk::Format::R32G32B32A32_SFLOAT,
        PixelFormat::R32Float => vk::Format::R32_SFLOAT,
    }
}

/// A place in an image as Vulkan takes it. Inside one, whose sides are at most
/// the device's largest texture, so that it fits.
pub(crate) fn offset_of(at: [u32; 2]) -> vk::Offset3D {
    vk::Offset3D {
        x: at[0] as i32,
        y: at[1] as i32,
        z: 0,
    }
}

pub(crate) fn extent_of(size: [u32; 2]) -> vk::Extent3D {
    vk::Extent3D {
        width: size[0],
        height: size[1],
        depth: 1,
    }
}

impl VulkanContext {
    /// Allocate a texture.
    ///
    /// External images are not handled yet: importing a dma-buf needs the
    /// external-memory plumbing, and accepting the descriptor while ignoring
    /// its external half would hand back a blank image that silently is not
    /// the caller's buffer.
    pub fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<VulkanTexture> {
        self.alive()?;
        if desc.is_external() {
            return Err(Error::Unsupported("external image import"));
        }
        self.capabilities().check_texture(desc)?;
        if !self.capabilities().can_allocate(desc.extent) {
            return Err(Error::LimitExceeded {
                what: "texture dimension",
                requested: desc.extent.width.max(desc.extent.height) as u64,
                limit: self.capabilities().max_texture_size as u64,
            });
        }
        if desc.extent.is_empty() {
            return Err(Error::Unsupported("zero-sized texture"));
        }

        let mut usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        if desc.usage.sampled {
            usage |= vk::ImageUsageFlags::SAMPLED;
        }
        if desc.usage.render_target {
            usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
        }

        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format(desc.format))
            .extent(vk::Extent3D {
                width: desc.extent.width,
                height: desc.extent.height,
                depth: 1,
            })
            .mip_levels(desc.mip_levels.max(1))
            .array_layers(1)
            .samples(sample_count_flags(desc.sample_count))
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        let device = self.raw_device().clone();
        let image = unsafe { device.create_image(&info, None) }
            .map_err(|e| backend_err("create_image", e))?;

        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let allocation = self
            .allocate_image("texture", image, requirements, desc.lasting)
            .map_err(|e| {
                unsafe { device.destroy_image(image, None) };
                Error::OutOfMemory {
                    what: "texture memory",
                }
                .with_detail(e)
            })?;

        unsafe { device.bind_image_memory(image, allocation.memory(), allocation.offset()) }
            .map_err(|e| backend_err("bind_image_memory", e))?;

        Ok(VulkanTexture {
            generation: Some(self.generation.clone()),
            image,
            memory: TextureMemory::Pooled(allocation),
            extent: desc.extent,
            format: desc.format,
            tracked: Tracked::new(vk::ImageLayout::UNDEFINED, None),
            usage: desc.usage,
            mip_levels: desc.mip_levels.max(1),
            multisampled: desc.sample_count > 1,
            views: Default::default(),
        })
    }

    /// A pass's multisample buffer: a color attachment that is cleared when
    /// its pass begins, resolved when it ends, and never read otherwise.
    ///
    /// Transient, which is what says so to the device, and so with no
    /// transfer usage: nothing copies into or out of one. Its memory is
    /// lazily allocated where the device has that, and from the blocks
    /// where it does not.
    pub(crate) fn create_multisample_attachment(
        &mut self,
        extent: Extent2D,
        format: PixelFormat,
        samples: u32,
    ) -> Result<VulkanTexture> {
        self.alive()?;
        self.check_multisample_attachment(extent, format, samples)?;
        let info = multisample_info(extent, format, samples);
        let device = self.raw_device().clone();
        // SAFETY: a description the device accepts for a format it draws to.
        let image = unsafe { device.create_image(&info, None) }
            .map_err(|e| backend_err("create_image", e))?;
        // SAFETY: the image was just made.
        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let memory = match self.bind_lazily_allocated(image, requirements) {
            Ok(Some(memory)) => {
                self.lazy_pass_bytes += requirements.size;
                TextureMemory::Lazy(memory, requirements.size)
            }
            Ok(None) => {
                let allocation =
                    // Tied to no image, however large: images of other formats
                    // are bound to it too (`crate::kept::ColorBuffer`).
                    match self.allocate_image(
                        "multisample",
                        vk::Image::null(),
                        requirements,
                        false,
                    ) {
                        Ok(allocation) => allocation,
                        Err(e) => {
                            // SAFETY: bound to nothing and used by nothing.
                            unsafe { device.destroy_image(image, None) };
                            return Err(Error::OutOfMemory {
                                what: "multisample memory",
                            }
                            .with_detail(e));
                        }
                    };
                // SAFETY: the allocation was made for this image.
                if let Err(e) = unsafe {
                    device.bind_image_memory(image, allocation.memory(), allocation.offset())
                } {
                    let _ = self.free(allocation, MemoryLocation::GpuOnly);
                    // SAFETY: as above.
                    unsafe { device.destroy_image(image, None) };
                    return Err(backend_err("bind_image_memory", e));
                }
                TextureMemory::Pooled(allocation)
            }
            Err(e) => {
                // SAFETY: as above.
                unsafe { device.destroy_image(image, None) };
                return Err(e);
            }
        };
        Ok(VulkanTexture {
            generation: Some(self.generation.clone()),
            image,
            memory,
            extent,
            format,
            tracked: Tracked::new(vk::ImageLayout::UNDEFINED, None),
            usage: TextureUsage {
                render_target: true,
                ..TextureUsage::default()
            },
            mip_levels: 1,
            multisampled: true,
            views: Default::default(),
        })
    }

    /// Whether the device takes a multisample attachment like this: asked as
    /// for any other render target of the kind.
    pub(crate) fn check_multisample_attachment(
        &self,
        extent: Extent2D,
        format: PixelFormat,
        samples: u32,
    ) -> Result<()> {
        let desc = TextureDescriptor {
            extent,
            format,
            usage: TextureUsage {
                render_target: true,
                ..TextureUsage::default()
            },
            sample_count: samples,
            mip_levels: 1,
            lasting: false,
            #[cfg(feature = "dma-buf")]
            external: None,
        };
        self.capabilities().check_texture(&desc)?;
        if !self.capabilities().can_allocate(extent) {
            return Err(Error::LimitExceeded {
                what: "texture dimension",
                requested: extent.width.max(extent.height) as u64,
                limit: self.capabilities().max_texture_size as u64,
            });
        }
        if extent.is_empty() {
            return Err(Error::Unsupported("zero-sized texture"));
        }
        Ok(())
    }

    /// Release a texture and its memory.
    ///
    /// Any submission that uses it has finished, which is the caller's to
    /// know. What is only recorded may use it still: the texture is then kept
    /// until that has run, without waiting. Some cases submit what is recorded
    /// and wait, and only where that uses the texture: one wrapped with
    /// [`Self::wrap_image`] or whose memory was imported or can be exported,
    /// since somebody else may use either next, and where much is being kept
    /// already. Where that submission fails, the next one returns its error,
    /// and what was recorded for it is given up as well.
    pub fn destroy_texture(&mut self, texture: VulkanTexture) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&texture) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).destroy_texture(texture);
                self.prune_retired();
                return;
            }
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        // What a readback ran is over, and may hold views of this.
        self.release_finished();
        // A read not waited for, or what went with it, may be using it.
        let texture = if self.reads_use(texture.image) && !texture.is_lent() {
            match self.hold_for_reads(texture) {
                Some(texture) => texture,
                None => return,
            }
        } else {
            texture
        };
        if !self.recorded_uses(texture.image) {
            self.free_texture(texture);
            return;
        }
        // The owner of one lent looks at what is recorded for itself, when it
        // destroys the image: see `gpu_destroy_texture`.
        if texture.is_lent() {
            return;
        }
        if let Some(texture) = self.hold_for_recorded(texture) {
            self.finish_recorded_or_tell_later();
            self.free_texture(texture);
        }
    }

    /// Release a texture of this device's that no recording or submission is
    /// using.
    pub(crate) fn free_texture(&mut self, texture: VulkanTexture) {
        // Its views and framebuffers first, which are of the image.
        texture.destroy_views(self.raw_device());
        // Freeing has to match how the memory was obtained, or the pool is told
        // about an allocation it never made.
        match texture.memory {
            TextureMemory::Pooled(allocation) => {
                let _ = self.free(allocation, MemoryLocation::GpuOnly);
            }
            TextureMemory::Lazy(memory, size) => {
                // SAFETY: nothing else holds this allocation, and every
                // submission using the image has finished. Freed before
                // the image is destroyed, as the other kinds are here.
                unsafe { self.raw_device().free_memory(memory, None) };
                self.lazy_pass_bytes -= size;
            }
            #[cfg(feature = "dma-buf")]
            TextureMemory::Dedicated(memory) => {
                // SAFETY: nothing else holds this allocation, and every
                // submission using the image has finished.
                unsafe { self.raw_device().free_memory(memory, None) };
            }
            // Nothing to free and nothing to destroy: whoever created the
            // image will do both.
            TextureMemory::Borrowed => return,
        }
        // SAFETY: the caller has given up the texture, and every submission
        // that used it has finished: waited on by the call that made it, or by
        // the caller, whose fence it was.
        unsafe { self.raw_device().destroy_image(texture.image, None) };
    }

    /// Put a texture into the layout the presentation engine reads from.
    ///
    /// A presented image is read by something outside this device's command
    /// stream, so it has to be transitioned rather than left in whatever the
    /// last pass wanted. Doing it here keeps the layout bookkeeping with
    /// everything else that knows about layouts, instead of in a presentation
    /// target that would have to reach into a texture's internals.
    pub fn transition_for_present(&mut self, texture: &VulkanTexture) -> Result<()> {
        self.alive()?;
        self.owns(texture)?;
        texture.check_not_lent()?;
        if texture.layout() == vk::ImageLayout::PRESENT_SRC_KHR {
            return Ok(());
        }
        let device = self.raw_device().clone();
        let cmd = self.begin_one_shot()?;
        let recorded = Recorded::using(cmd, [texture]);
        transition_texture(&device, cmd, texture, vk::ImageLayout::PRESENT_SRC_KHR);
        texture.set_layout(vk::ImageLayout::PRESENT_SRC_KHR);
        self.submit_one_shot(recorded)
    }

    /// Clear a texture to a solid color, and wait for it.
    ///
    /// An image imported to be sampled is refused: it is neither copied to nor
    /// drawn into.
    pub fn clear_texture(&mut self, texture: &mut VulkanTexture, color: [f32; 4]) -> Result<()> {
        self.record_clear(texture, color)?;
        self.finish_recorded()
    }

    /// [`Self::clear_texture`], to go to the GPU with the next submission.
    pub(crate) fn record_clear(
        &mut self,
        texture: &mut VulkanTexture,
        color: [f32; 4],
    ) -> Result<()> {
        self.alive()?;
        self.owns(&*texture)?;
        texture.check_not_lent()?;
        // A copy as far as usages go, and one shared as a dma-buf was not made
        // to be copied to.
        if texture.is_shared() {
            if !texture.usage.render_target {
                return Err(Error::Unsupported(
                    "clearing an image that was imported to be sampled",
                ));
            }
            return self.record_clearing_pass(texture, color);
        }
        let device = self.raw_device().clone();
        let cmd = self.begin_one_shot()?;
        let recorded = Recorded::using(cmd, [&*texture]);

        let to = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        transition_overwritten(&device, cmd, texture, to);

        let clear = vk::ClearColorValue { float32: color };
        // The count rather than `REMAINING_MIP_LEVELS`, which means the same
        // and which one driver reads as a literal bound: see
        // `docs/on-a-board.md`. The sentinel measured harmless in a barrier on
        // that device and ruinous in a view, and saying the number costs
        // nothing either way.
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(texture.mip_levels)
            .layer_count(1);
        unsafe {
            device.cmd_clear_color_image(
                cmd,
                texture.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &clear,
                &[range],
            );
        }
        texture.set_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);

        if let Err(e) = unsafe { device.end_command_buffer(cmd) } {
            self.abandon(recorded);
            return Err(backend_err("end_command_buffer", e));
        }
        self.keep_recorded(recorded);
        Ok(())
    }

    /// Fill a texture from host memory, tightly packed and top row first.
    ///
    /// The mirror of [`Self::read_texture`], and stated in the same layout, so
    /// a round trip through the pair is the identity. That is what makes it
    /// testable without a decoder: write known bytes, read them back, compare.
    ///
    /// Image *decoding* is out of scope for this project, but getting decoded
    /// pixels onto the device is not — without this an image shader would have
    /// nothing to sample but what the renderer itself drew.
    ///
    /// An image shared as a dma-buf, imported or made to be exported, is
    /// refused: it is not made to be copied to. Write the pixels to a texture
    /// of [`Self::create_texture`]'s and draw that into it.
    pub fn write_texture(&mut self, texture: &mut VulkanTexture, pixels: &[u8]) -> Result<()> {
        self.record_write_texture(texture, pixels)?;
        self.finish_recorded()
    }

    /// [`Self::write_texture`] for a rectangle of the texture: `extent`
    /// texels with their top left at `origin`. The rest is left as it was.
    /// An image shared as a dma-buf is refused here as well.
    ///
    /// A rectangle with no area writes nothing, and one that reaches
    /// outside the texture is refused. So is a single texel for the last
    /// corner of a large one on a driver that gets that wrong
    /// ([`Workaround::SplitCopiesOntoTiles`]). Mip levels, where the texture has
    /// them, are all made again from the first.
    ///
    /// [`Workaround::SplitCopiesOntoTiles`]: emblema_hal::workarounds::Workaround::SplitCopiesOntoTiles
    pub fn write_texture_region(
        &mut self,
        texture: &mut VulkanTexture,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        self.record_write_texture_region(texture, origin, extent, pixels)?;
        self.finish_recorded()
    }

    /// [`Self::write_texture_region`], to go to the GPU with the next
    /// submission this context makes. The pixels are copied before this
    /// returns.
    pub fn record_write_texture_region(
        &mut self,
        texture: &mut VulkanTexture,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        self.alive()?;
        self.owns(&*texture)?;
        texture.check_takes_writes()?;
        let inside = origin[0]
            .checked_add(extent.width)
            .is_some_and(|right| right <= texture.extent.width)
            && origin[1]
                .checked_add(extent.height)
                .is_some_and(|bottom| bottom <= texture.extent.height);
        if !inside {
            return Err(Error::Backend {
                backend: "vulkan",
                detail: format!(
                    "a {}x{} write at ({}, {}) reaches outside a {}x{} texture",
                    extent.width,
                    extent.height,
                    origin[0],
                    origin[1],
                    texture.extent.width,
                    texture.extent.height
                ),
            });
        }
        let size = extent.area() * texture.format.bytes_per_pixel() as u64;
        if pixels.len() as u64 != size {
            return Err(Error::Backend {
                backend: "vulkan",
                detail: format!("the region wants {size} bytes, {} supplied", pixels.len()),
            });
        }
        if size == 0 {
            return Ok(());
        }
        self.record_write(texture, origin, extent, pixels)
    }

    /// [`Self::write_texture`], to go to the GPU with the next submission this
    /// context makes, as [`Self::record_batch_textured`] does. The pixels are
    /// copied before this returns.
    pub fn record_write_texture(
        &mut self,
        texture: &mut VulkanTexture,
        pixels: &[u8],
    ) -> Result<()> {
        self.alive()?;
        self.owns(&*texture)?;
        texture.check_takes_writes()?;
        let size = texture.byte_size();
        if pixels.len() as u64 != size {
            return Err(Error::Backend {
                backend: "vulkan",
                detail: format!("texture wants {size} bytes, {} supplied", pixels.len()),
            });
        }
        let extent = texture.extent;
        self.record_write(texture, [0, 0], extent, pixels)
    }

    /// A copy of `size` to `at` of `texture`, as this driver gets it right.
    fn pieces(
        &self,
        at: [u32; 2],
        size: Extent2D,
        texture: &VulkanTexture,
        from: Option<[u32; 2]>,
    ) -> Result<Vec<Piece>> {
        let extent = [texture.extent.width, texture.extent.height];
        self.split_copy(Landing {
            at,
            size: [size.width, size.height],
            level: extent,
            base: extent,
            mip: 0,
            block: 1,
            bytes: texture.format.bytes_per_pixel(),
            from,
        })
    }

    /// `copy` in the pieces to record it in: one, but where this driver gets
    /// that wrong. See [`Landing::split`].
    pub(crate) fn split_copy(&self, copy: Landing) -> Result<Vec<Piece>> {
        if self.splits_copies_onto_tiles {
            return copy.split();
        }
        Ok(vec![copy.whole()])
    }

    /// Record the copy of `pixels` into a rectangle of `texture` that the
    /// caller has checked lies inside it and matches them in size.
    fn record_write(
        &mut self,
        texture: &mut VulkanTexture,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        let pieces = self.pieces(origin, extent, texture, None)?;
        let device = self.raw_device().clone();
        let mut recorded = Recorded::default();
        let staged = self.upload(pixels, vk::BufferUsageFlags::TRANSFER_SRC)?;
        let buffer = staged.buffer;
        recorded.buffers.push(staged);

        let outcome = (|| {
            let cmd = self.begin_one_shot()?;
            recorded.cmd = cmd;
            recorded.used = vec![Used::new(texture)];
            let to = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            if origin == [0, 0] && extent == texture.extent {
                transition_overwritten(&device, cmd, texture, to);
            } else {
                transition_texture(&device, cmd, texture, to);
            }
            for piece in &pieces {
                let first =
                    u64::from(piece.at[1]) * u64::from(extent.width) + u64::from(piece.at[0]);
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(first * texture.format.bytes_per_pixel() as u64)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_offset(offset_of([
                        origin[0] + piece.at[0],
                        origin[1] + piece.at[1],
                    ]))
                    .image_extent(extent_of(piece.size));
                // SAFETY: the command buffer is recording, the buffer holds
                // the staged pixels, whose rows are the piece's or are one, the
                // piece lies inside the rectangle and that inside the image,
                // and the image is in the layout named here.
                unsafe {
                    device.cmd_copy_buffer_to_image(
                        cmd,
                        buffer,
                        texture.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[region],
                    );
                }
            }
            texture.set_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            // In the same submission as the copy that fed it, so the chain is
            // never a submission behind the level it was built from.
            generate_mipmaps(&device, cmd, texture);
            unsafe { device.end_command_buffer(cmd) }
                .map_err(|e| backend_err("end_command_buffer", e))
        })();
        match outcome {
            Ok(()) => {
                self.keep_recorded(recorded);
                Ok(())
            }
            Err(e) => {
                self.abandon(recorded);
                Err(e)
            }
        }
    }

    /// Copy `source`'s pixels into `target`, on the device, and wait for it.
    /// See [`Self::record_copy_texture`].
    pub fn copy_texture(
        &mut self,
        source: &VulkanTexture,
        target: &mut VulkanTexture,
    ) -> Result<()> {
        self.record_copy_texture(source, target)?;
        self.finish_recorded()
    }

    /// Copy `source`'s pixels into `target`, on the device, to go to the GPU
    /// with the next submission this context makes.
    ///
    /// What [`Self::record_write_texture`] is where the pixels are already on
    /// the device: the first level is copied, and where `target` has mip
    /// levels they are all made from it by the same blits a write makes them
    /// by, in the same submission. So an image written without a chain can be
    /// given one later without its pixels coming back to the host (#580).
    ///
    /// It runs after whatever was recorded before it, so `source` may have
    /// been written or drawn into by a recording not yet submitted, and it is
    /// left as it was and usable at once. Only its first level is read.
    ///
    /// The two are the same size and format, and both are textures this
    /// context made with [`Self::create_texture`]: one wrapped, imported or
    /// exportable was made with usages of somebody else's choosing, which
    /// need not include being copied, and neither is multisampled.
    pub fn record_copy_texture(
        &mut self,
        source: &VulkanTexture,
        target: &mut VulkanTexture,
    ) -> Result<()> {
        self.alive()?;
        self.owns(source)?;
        self.owns(&*target)?;
        source.check_not_lent()?;
        target.check_not_lent()?;
        if source.extent != target.extent || source.format != target.format {
            return Err(Error::Backend {
                backend: "vulkan",
                detail: format!(
                    "a copy from a {}x{} {:?} texture into a {}x{} {:?} one",
                    source.extent.width,
                    source.extent.height,
                    source.format,
                    target.extent.width,
                    target.extent.height,
                    target.format
                ),
            });
        }
        self.record_copy_at(source, target, [0, 0])
    }

    /// Copy all of `source` into `target` from its pixel `at` on, and keep the
    /// rest of it, on the terms of [`Self::record_copy_texture`]. The two are
    /// of one format, and `source` lies inside `target` there.
    pub fn record_copy_into(
        &mut self,
        source: &VulkanTexture,
        target: &mut VulkanTexture,
        at: [u32; 2],
    ) -> Result<()> {
        self.alive()?;
        self.owns(source)?;
        self.owns(&*target)?;
        source.check_not_lent()?;
        target.check_not_lent()?;
        if !source.extent.fits_in(target.extent, at) || source.format != target.format {
            return Err(Error::Backend {
                backend: "vulkan",
                detail: format!(
                    "a copy from a {}x{} {:?} texture to {at:?} of a {}x{} {:?} one",
                    source.extent.width,
                    source.extent.height,
                    source.format,
                    target.extent.width,
                    target.extent.height,
                    target.format
                ),
            });
        }
        self.record_copy_at(source, target, at)
    }

    /// The copy itself, of two textures the callers above have checked.
    fn record_copy_at(
        &mut self,
        source: &VulkanTexture,
        target: &mut VulkanTexture,
        at: [u32; 2],
    ) -> Result<()> {
        if source.multisampled || target.multisampled {
            return Err(Error::Unsupported(
                "copying to or from a multisampled texture",
            ));
        }
        let pooled = |texture: &VulkanTexture| matches!(texture.memory, TextureMemory::Pooled(_));
        if !pooled(source) || !pooled(target) {
            return Err(Error::Unsupported(
                "copying to or from a texture that was wrapped, imported or made to be exported",
            ));
        }
        if source.extent.area() == 0 {
            return Ok(());
        }
        let pieces = self.pieces(at, source.extent, target, Some([0, 0]))?;
        let device = self.raw_device().clone();
        let mut recorded = Recorded::default();
        let outcome = (|| {
            let cmd = self.begin_one_shot()?;
            recorded.cmd = cmd;
            recorded.used = vec![Used::new(source), Used::new(target)];
            transition_texture(&device, cmd, source, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            source.set_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            transition_texture(&device, cmd, target, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            let level = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1);
            for piece in &pieces {
                let region = vk::ImageCopy::default()
                    .src_subresource(level)
                    .src_offset(offset_of(piece.at))
                    .dst_subresource(level)
                    .dst_offset(offset_of([at[0] + piece.at[0], at[1] + piece.at[1]]))
                    .extent(extent_of(piece.size));
                // SAFETY: the command buffer is recording, both images are
                // this device's and of one format, the source lies inside
                // the target there and the piece inside the source, each is
                // in the layout named here, and they are two images, since
                // one is borrowed shared and the other uniquely.
                unsafe {
                    device.cmd_copy_image(
                        cmd,
                        source.image,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        target.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[region],
                    );
                }
            }
            target.set_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            // As a write does: the chain in the submission that fed it.
            generate_mipmaps(&device, cmd, target);
            unsafe { device.end_command_buffer(cmd) }
                .map_err(|e| backend_err("end_command_buffer", e))
        })();
        match outcome {
            Ok(()) => {
                self.keep_recorded(recorded);
                Ok(())
            }
            Err(e) => {
                self.abandon(recorded);
                Err(e)
            }
        }
    }

    /// Copy a texture back to host memory, tightly packed.
    ///
    /// The buffer it is copied through is kept for the next of its size; see
    /// [`Self::kept_readback_bytes`].
    pub fn read_texture(&mut self, texture: &mut VulkanTexture) -> Result<Vec<u8>> {
        self.alive()?;
        self.owns(&*texture)?;
        texture.check_not_lent()?;
        let size = texture.byte_size();
        let readback = self.readback_buffer(size)?;
        match self.read_through(texture, &readback, size) {
            Ok(pixels) => {
                if let Some(old) = self.readback.give(readback, size) {
                    self.destroy_staged(old);
                }
                Ok(pixels)
            }
            // Not kept: the next readback starts from nothing of this one.
            Err(e) => {
                self.destroy_staged(readback);
                Err(e)
            }
        }
    }

    /// A buffer for a readback of `size` bytes, the kept one if it is that.
    ///
    /// Of exactly the size: the reads that repeat are of one image, and
    /// rounding up could miss a block that has room for it.
    pub(crate) fn readback_buffer(&mut self, size: u64) -> Result<crate::render::StagedBuffer> {
        if let Some(kept) = self.readback.take(size) {
            return Ok(kept);
        }
        // One of another size goes first, so there are never two idle.
        if let Some(old) = self.readback.drain() {
            self.destroy_staged(old);
        }
        self.make_readback(size)
    }

    /// Records the copy into `readback`, waits for it and takes the bytes.
    fn read_through(
        &mut self,
        texture: &VulkanTexture,
        readback: &crate::render::StagedBuffer,
        size: u64,
    ) -> Result<Vec<u8>> {
        let recorded = self.record_read(texture, readback)?;
        self.submit_one_shot(recorded)?;
        // The submission was waited on, so the copy has completed and the
        // mapping is stable for the read.
        readback
            .allocation
            .mapped_slice()
            .map(|s| s[..size as usize].to_vec())
            .ok_or(Error::Backend {
                backend: "vulkan",
                detail: "readback allocation was not host-visible".into(),
            })
    }

    /// Records the copy into `readback`, for the caller to end and submit.
    pub(crate) fn record_read(
        &self,
        texture: &VulkanTexture,
        readback: &crate::render::StagedBuffer,
    ) -> Result<Recorded> {
        let device = self.raw_device().clone();
        let cmd = self.begin_one_shot()?;
        let recorded = Recorded::using(cmd, [texture]);
        transition_texture(&device, cmd, texture, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        let region = vk::BufferImageCopy::default()
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1),
            )
            .image_extent(vk::Extent3D {
                width: texture.extent.width,
                height: texture.extent.height,
                depth: 1,
            });
        // The wait for the fence makes the copy finished, and this makes what
        // it wrote visible to the host.
        let to_host = vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(readback.buffer)
            .size(vk::WHOLE_SIZE);
        unsafe {
            device.cmd_copy_image_to_buffer(
                cmd,
                texture.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                readback.buffer,
                &[region],
            );
            device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[],
                &[to_host],
                &[],
            );
        }
        texture.set_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        Ok(recorded)
    }

    /// A buffer to copy a texture into and read on the host.
    fn make_readback(&mut self, capacity: u64) -> Result<crate::render::StagedBuffer> {
        let device = self.raw_device().clone();
        let buffer_info = vk::BufferCreateInfo::default()
            .size(capacity)
            .usage(vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&buffer_info, None) }
            .map_err(|e| backend_err("create_buffer", e))?;
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let location = MemoryLocation::GpuToCpu;
        let allocation = self
            .allocate(&AllocationCreateDesc {
                name: "readback",
                requirements,
                location,
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| {
                unsafe { device.destroy_buffer(buffer, None) };
                Error::OutOfMemory {
                    what: "readback buffer",
                }
                .with_detail(e)
            })?;
        let made = crate::render::StagedBuffer {
            buffer,
            allocation,
            capacity,
            what: crate::staged::For::Image,
            location,
        };
        // SAFETY: both were just made, and neither is bound or freed.
        let bound = unsafe {
            device.bind_buffer_memory(buffer, made.allocation.memory(), made.allocation.offset())
        };
        if let Err(e) = bound {
            self.destroy_staged(made);
            return Err(backend_err("bind_buffer_memory", e));
        }
        #[cfg(test)]
        {
            self.readback.made += 1;
        }
        Ok(made)
    }
}

/// Fill every level below the first by halving the one above it.
///
/// A blit per level rather than a single downsample of the original, because
/// that is what a mip chain means: level two is the average of level one and
/// not a quarter-scale filter over level zero, and the two differ once an image
/// has any detail near its own resolution. Linear filtering makes each blit the
/// average of the four texels it covers.
///
/// The barriers are per level rather than over the image, which is the one
/// place in this backend that has to be: each blit reads the level above while
/// writing the one below, so within a single chain the same image is a transfer
/// source and a transfer destination at once, in different subresources.
/// Transitioning the whole image between them would be transitioning a
/// subresource the blit is still reading.
///
/// Costs nothing on a texture with one level -- the loop does not run, and the
/// caller does not need to ask whether it should.
fn generate_mipmaps(device: &ash::Device, cmd: vk::CommandBuffer, texture: &VulkanTexture) {
    if texture.mip_levels <= 1 {
        return;
    }
    let level_range = |level: u32| {
        vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(level)
            .level_count(1)
            .layer_count(1)
    };
    let barrier = |level: u32, from: vk::ImageLayout, to: vk::ImageLayout| {
        let barrier = vk::ImageMemoryBarrier::default()
            .old_layout(from)
            .new_layout(to)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(texture.image)
            .subresource_range(level_range(level))
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
        // SAFETY: the command buffer is recording and the image outlives the
        // submission, which the one-shot helper waits on.
        unsafe {
            device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    };

    let mut width = texture.extent.width.max(1) as i32;
    let mut height = texture.extent.height.max(1) as i32;
    for level in 1..texture.mip_levels {
        // The level above becomes readable. It was written either by the upload
        // copy, for level zero, or by the previous blit.
        barrier(
            level - 1,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        );
        // An axis that has reached one texel stays there while the other keeps
        // halving, which is what makes a chain over a long thin image end in a
        // strip rather than in nothing.
        let next_width = (width / 2).max(1);
        let next_height = (height / 2).max(1);
        let blit = vk::ImageBlit::default()
            .src_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .mip_level(level - 1)
                    .layer_count(1),
            )
            .src_offsets([
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D {
                    x: width,
                    y: height,
                    z: 1,
                },
            ])
            .dst_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .mip_level(level)
                    .layer_count(1),
            )
            .dst_offsets([
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D {
                    x: next_width,
                    y: next_height,
                    z: 1,
                },
            ]);
        // SAFETY: as above, and both subresources are in the layouts named.
        unsafe {
            device.cmd_blit_image(
                cmd,
                texture.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                texture.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[blit],
                vk::Filter::LINEAR,
            );
        }
        width = next_width;
        height = next_height;
    }

    // Every level but the last is a transfer source now, and the caller's
    // record of the image's layout says destination. Putting them back is
    // cheaper than teaching that record about levels, and the transition that
    // follows -- to whatever samples this -- covers the whole image at once.
    for level in 0..texture.mip_levels - 1 {
        barrier(
            level,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        );
    }
}

/// Record `texture`'s move to `to`: the foreign acquire it is owed, if it
/// is owed one, and otherwise an ordinary transition from where it is.
///
/// Does not record the new layout; each caller does, as it did before.
pub(crate) fn transition_texture(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    texture: &VulkanTexture,
    to: vk::ImageLayout,
) {
    match texture.tracked.take_acquire() {
        Some(family) => acquire_from_foreign(device, cmd, texture.image, family, to),
        None => transition(device, cmd, texture.image, texture.layout(), to),
    }
}

/// [`transition_texture`], for a texture about to be written whole, every
/// level of it: see [`transition_discarding`].
fn transition_overwritten(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    texture: &VulkanTexture,
    to: vk::ImageLayout,
) {
    if texture.tracked.acquire().is_some() {
        transition_texture(device, cmd, texture, to);
    } else {
        let none = vk::PipelineStageFlags::empty();
        transition_discarding(device, cmd, texture.image, texture.layout(), to, none);
    }
}

/// Acquire an imported image from the foreign queue into `family`, moving
/// it to `to`.
///
/// `GENERAL` is the layout the producer is taken to have left it in, which
/// is what a dma-buf's other users assume and what makes the contents
/// defined on this side; the release half belongs to the producer, so its
/// access mask is ignored and nothing before this needs waiting for.
fn acquire_from_foreign(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    family: u32,
    to: vk::ImageLayout,
) {
    let (dst_stage, dst_access) = destination_scope(to);
    let barrier = vk::ImageMemoryBarrier::default()
        .old_layout(vk::ImageLayout::GENERAL)
        .new_layout(to)
        .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
        .dst_queue_family_index(family)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        )
        .src_access_mask(vk::AccessFlags::empty())
        .dst_access_mask(dst_access);
    unsafe {
        device.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

/// Insert a full barrier around a layout change.
///
/// Deliberately heavy-handed: ALL_COMMANDS on both sides with full access
/// masks. These are one-shot setup and readback operations, not frame-loop
/// work, so precision here buys nothing and getting it wrong costs
/// hard-to-reproduce corruption.
pub(crate) fn transition(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) {
    transition_after(
        device,
        cmd,
        image,
        from,
        to,
        vk::PipelineStageFlags::empty(),
    );
}

/// [`transition`], waiting for `after` as well as what `from` says.
///
/// For an image a semaphore hands over: the semaphore is waited on at a stage,
/// and only a barrier that names that stage comes after it.
pub(crate) fn transition_after(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
    after: vk::PipelineStageFlags,
) {
    barrier(device, cmd, image, from, (from, to), after);
}

/// [`transition_after`], for an image about to be written whole: it waits for
/// what `from` says, and keeps nothing of what the image held.
pub(crate) fn transition_discarding(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
    after: vk::PipelineStageFlags,
) {
    let layouts = (vk::ImageLayout::UNDEFINED, to);
    barrier(device, cmd, image, from, layouts, after);
}

/// The barrier of both: `was` says what it waits for, and `layouts` are the
/// ones it names.
fn barrier(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    was: vk::ImageLayout,
    (from, to): (vk::ImageLayout, vk::ImageLayout),
    after: vk::PipelineStageFlags,
) {
    let (src_stage, src_access) = source_scope(was);
    let src_stage = src_stage | after;
    let (dst_stage, dst_access) = destination_scope(to);

    let barrier = vk::ImageMemoryBarrier::default()
        .old_layout(from)
        .new_layout(to)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                // Every level, because this transitions an image rather than a
                // level of one and a chain left half in the old layout is a
                // validation error waiting for the first minified draw. The
                // generation below transitions levels one at a time and says so
                // explicitly; nothing else here has any business splitting them.
                //
                // The sentinel stays here, where the function is handed an
                // image and not a texture and so has no count to say instead.
                // Measured on the one driver that reads it literally, a barrier
                // resolves it and a view does not -- which is why the two sites
                // that *can* say the number now do.
                .level_count(vk::REMAINING_MIP_LEVELS)
                .layer_count(1),
        )
        .src_access_mask(src_access)
        .dst_access_mask(dst_access);

    unsafe {
        device.cmd_pipeline_barrier(
            cmd,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

/// What the image was being used for, given the layout it is leaving.
///
/// A barrier names the work it waits for and the work that waits on it. Naming
/// all of it -- every stage, every access -- is always correct and is what this
/// did: a full pipeline drain and a full cache flush for every transition. On
/// the tiled and bandwidth-limited parts this renderer targets that is not a
/// small waste, and it is avoidable, because a layout says what the image was
/// for.
///
/// Anything unrecognized falls back to naming everything, which is the
/// conservative direction: a scope too wide costs speed, and one too narrow is
/// a missing barrier that renders correctly here and wrongly elsewhere.
fn source_scope(layout: vk::ImageLayout) -> (vk::PipelineStageFlags, vk::AccessFlags) {
    match layout {
        // Nothing was in it worth preserving, so there is nothing to wait for.
        vk::ImageLayout::UNDEFINED | vk::ImageLayout::PREINITIALIZED => (
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::AccessFlags::empty(),
        ),
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_WRITE,
        ),
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_READ,
        ),

        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        ),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::AccessFlags::SHADER_READ,
        ),
        // Reading is the presentation engine's, which no stage here names and
        // which the acquire semaphore orders instead.
        vk::ImageLayout::PRESENT_SRC_KHR => (
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::AccessFlags::empty(),
        ),
        _ => (
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
        ),
    }
}

/// What the image is about to be used for, given the layout it is entering.
fn destination_scope(layout: vk::ImageLayout) -> (vk::PipelineStageFlags, vk::AccessFlags) {
    match layout {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_WRITE,
        ),
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_READ,
        ),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ,
        ),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::AccessFlags::SHADER_READ,
        ),
        // Handed to the presentation engine, which the present semaphore
        // orders. Naming a stage here would claim this device does the reading.
        vk::ImageLayout::PRESENT_SRC_KHR => (
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::AccessFlags::empty(),
        ),
        _ => (
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
        ),
    }
}

/// A pass's multisample color attachment, which never leaves the pass.
pub(crate) fn multisample_info(
    extent: Extent2D,
    format: PixelFormat,
    samples: u32,
) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format(format))
        .extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(sample_count_flags(samples))
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
}

fn sample_count_flags(count: u32) -> vk::SampleCountFlags {
    match count {
        2 => vk::SampleCountFlags::TYPE_2,
        4 => vk::SampleCountFlags::TYPE_4,
        8 => vk::SampleCountFlags::TYPE_8,
        16 => vk::SampleCountFlags::TYPE_16,
        _ => vk::SampleCountFlags::TYPE_1,
    }
}

pub(crate) fn backend_err(what: &str, e: vk::Result) -> Error {
    // Named for what it is wherever it arrives, so a caller can tell a lost
    // device from every other failure without reading the detail. Recording
    // it on the context is `VulkanContext::driver_err`'s, at the calls a loss
    // arrives through.
    if e == vk::Result::ERROR_DEVICE_LOST {
        return Error::DeviceLost;
    }
    Error::Backend {
        backend: "vulkan",
        detail: format!("{what}: {e:?}"),
    }
}

/// Attach backend detail to an allocator failure without losing the category.
pub(crate) trait WithDetail {
    fn with_detail<E: std::fmt::Display>(self, e: E) -> Error;
}

impl WithDetail for Error {
    fn with_detail<E: std::fmt::Display>(self, e: E) -> Error {
        Error::Backend {
            backend: "vulkan",
            detail: format!("{self}: {e}"),
        }
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::*;

    /// Every layout this renderer actually uses, and the direction it is used in.
    const USED: &[vk::ImageLayout] = &[
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        vk::ImageLayout::PRESENT_SRC_KHR,
    ];

    #[test]
    fn a_known_layout_names_less_than_everything() {
        // The point of the table is that a transition waits for the work the
        // image was actually in, not for the whole pipeline to drain. Falling
        // back to `ALL_COMMANDS` for a layout this renderer uses every frame
        // would be correct and would quietly cost what the table was written to
        // save, with nothing failing to say so.
        for layout in USED {
            let (src_stage, _) = source_scope(*layout);
            let (dst_stage, _) = destination_scope(*layout);
            assert_ne!(
                src_stage,
                vk::PipelineStageFlags::ALL_COMMANDS,
                "{layout:?} falls back to a full drain as a source"
            );
            assert_ne!(
                dst_stage,
                vk::PipelineStageFlags::ALL_COMMANDS,
                "{layout:?} falls back to a full drain as a destination"
            );
        }
    }

    #[test]
    fn an_unknown_layout_names_everything() {
        // The fallback goes the safe way. A scope too wide costs speed; one too
        // narrow is a missing barrier, which renders correctly on the device it
        // was written on.
        let (stage, access) = source_scope(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        assert_eq!(stage, vk::PipelineStageFlags::ALL_COMMANDS);
        assert!(access.contains(vk::AccessFlags::MEMORY_WRITE));
    }

    #[test]
    fn leaving_undefined_waits_for_nothing() {
        // Nothing in the image was worth preserving, so there is no prior work
        // to order against -- and waiting for some anyway is the common way a
        // first-use transition costs a frame's worth of drain.
        let (stage, access) = source_scope(vk::ImageLayout::UNDEFINED);
        assert_eq!(stage, vk::PipelineStageFlags::TOP_OF_PIPE);
        assert!(access.is_empty());
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    /// A loss is named as one from every driver call, not only from the few
    /// the context watches for it, so a caller can tell it from any other
    /// failure without reading the detail.
    #[test]
    fn a_lost_device_is_named_as_one_wherever_it_arrives() {
        assert!(matches!(
            backend_err("create_buffer", vk::Result::ERROR_DEVICE_LOST),
            Error::DeviceLost
        ));
        assert!(matches!(
            backend_err("create_buffer", vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            Error::Backend { .. }
        ));
    }
}

#[cfg(test)]
mod readback_tests {
    use crate::device::{ContextConfig, VulkanContext};
    use emblema_hal::{Extent2D, PixelFormat, TextureDescriptor};

    const SMALL: u64 = 64 * 64 * 4;
    const LARGE: u64 = 512 * 512 * 4;

    /// The next read of a size takes the buffer of the last, one of another
    /// size is freed before its successor is made, and frames that go on
    /// without a read free it.
    #[test]
    fn a_readback_buffer_is_used_again_and_then_freed() {
        let config = ContextConfig {
            validation: true,
            ..Default::default()
        };
        let Ok(mut ctx) = VulkanContext::with_config(config) else {
            return;
        };
        let mut make = |side| {
            ctx.create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(side, side),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture")
        };
        let (mut small, mut large) = (make(64), make(512));
        let before = ctx.memory_used().host;

        ctx.read_texture(&mut small).expect("read");
        assert_eq!(ctx.readback.made, 1);
        ctx.read_texture(&mut large).expect("read");
        assert_eq!(ctx.readback.made, 2);
        assert_eq!(ctx.kept_readback_bytes(), LARGE);
        assert!(
            ctx.memory_peak().host < before + LARGE + SMALL,
            "the small one was freed before the large one was made"
        );
        for _ in 0..3 {
            ctx.read_texture(&mut large).expect("read");
        }
        assert_eq!(ctx.readback.made, 2, "each read took the last one's");

        // Longer than a pass's buffers stay, and no sleeping through it.
        let now = std::time::Instant::now();
        for _ in 0..100 {
            ctx.age_kept_by(now);
        }
        ctx.age_kept_by(now + crate::kept::IDLE_TIME * 5);
        assert_eq!(ctx.kept_readback_bytes(), LARGE, "too soon");
        ctx.age_kept_by(now + crate::staged::READBACK_TIME);
        assert_eq!(ctx.kept_readback_bytes(), 0);
        assert_eq!(ctx.memory_used().host, before, "freed, and not only let go");

        // And with nothing submitted, once its time is over.
        ctx.read_texture(&mut large).expect("read");
        let now = std::time::Instant::now();
        let left = ctx.release_idle_buffers_by(now).expect("still kept");
        assert!(left <= crate::staged::READBACK_TIME);
        assert_eq!(ctx.kept_upload_bytes(), 0);
        assert_eq!(ctx.kept_readback_bytes(), LARGE);
        assert_eq!(ctx.release_idle_buffers_by(now + left), None);
        assert_eq!(ctx.kept_readback_bytes(), 0);
        assert_eq!(ctx.memory_used().host, before);

        // A read under way has a buffer still to come.
        let read = ctx.read_texture_deferred(&mut large).expect("read");
        let whole = Some(crate::staged::READBACK_TIME);
        assert_eq!(ctx.release_idle_buffers_by(now), whole);
        read.finish().expect("bytes");
        assert_eq!(ctx.release_idle_buffers_by(now), whole);
        assert_eq!(ctx.kept_readback_bytes(), LARGE);
        ctx.release_upload_buffers();
        assert_eq!(ctx.release_idle_buffers_by(now), None);

        ctx.destroy_texture(small);
        ctx.destroy_texture(large);
        assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
    }

    /// What frames draw with is kept past 32 MiB once its sizes repeat, and
    /// then neither allocated nor lent to a picture; pictures' buffers are not
    /// kept past that.
    #[test]
    fn a_frame_s_uploads_are_kept_though_they_are_over_32_mib() {
        use ash::vk::BufferUsageFlags as Usage;
        let config = ContextConfig {
            validation: true,
            ..Default::default()
        };
        let Ok(mut ctx) = VulkanContext::with_config(config) else {
            return;
        };
        let before = ctx.memory_used().host;
        let bytes = vec![0u8; 24 << 20];
        let frame = |ctx: &mut VulkanContext, usages: [Usage; 3]| {
            let used: Vec<_> = usages
                .into_iter()
                .zip([24 << 20, 8 << 20, 4 << 20])
                .map(|(usage, size)| ctx.upload(&bytes[..size], usage).expect("upload"))
                .collect();
            let peak = ctx.memory_used().host;
            for staged in used {
                ctx.release(staged);
            }
            ctx.age_kept();
            (peak, ctx.kept_upload_bytes() >> 20)
        };
        let drawing = [
            Usage::VERTEX_BUFFER,
            Usage::INDEX_BUFFER,
            Usage::UNIFORM_BUFFER,
        ];
        let pictures = [Usage::TRANSFER_SRC; 3];
        for _ in 0..4 {
            assert!(frame(&mut ctx, pictures).1 <= 32);
        }
        ctx.release_upload_buffers();
        for _ in 0..3 {
            frame(&mut ctx, drawing);
        }
        let (peak, kept) = frame(&mut ctx, drawing);
        assert_eq!(kept, 36);
        assert_eq!(peak, ctx.memory_used().host, "nothing more was allocated");
        // A picture's come and go beside them. Counted by what a frame's take,
        // which a driver may make more than their sizes.
        let taken = peak - before;
        let (peak, kept) = frame(&mut ctx, pictures);
        assert_eq!(peak, before + 2 * taken);
        assert!((37..=36 + 32).contains(&kept), "{kept}");
        frame(&mut ctx, drawing);
        assert_eq!(ctx.memory_peak().host, peak, "still a frame's own");

        ctx.release_upload_buffers();
        assert_eq!(ctx.memory_used().host, before);
        assert!(ctx.validation_clean(), "{:?}", ctx.validation_messages());
    }
}
