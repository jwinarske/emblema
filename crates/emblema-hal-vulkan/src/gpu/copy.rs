//! Copies between buffers and textures, recorded with a submission's other
//! commands, as `flutter_gpu`'s `CommandBuffer` records them.

use ash::vk;
use emblema_hal::{Error, Result};

use super::pass::rest_layout;
use super::{Buffer, Encoder, Texture};
use crate::VulkanContext;

/// A rectangle of one level of one slice of a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub level: u32,
    /// A cube face or an array layer.
    pub slice: u32,
}

impl TextureRegion {
    /// The whole of `level` of `slice` of `texture`.
    pub fn whole(texture: &Texture, level: u32, slice: u32) -> Self {
        let (width, height) = texture.descriptor().level_extent(level);
        Self {
            x: 0,
            y: 0,
            width,
            height,
            level,
            slice,
        }
    }
}

impl Texture {
    /// What is wrong with `region` as a part of this texture to copy, if
    /// anything, and otherwise how many bytes it holds.
    ///
    /// Inside the level it names, of a texture that holds something a copy
    /// can address, and on block boundaries where the format has blocks: a
    /// compressed region starts on one and ends on one or at the level's
    /// edge.
    pub(crate) fn check_region(&self, region: &TextureRegion) -> Result<u64> {
        let desc = &self.desc;
        if region.level >= desc.mip_levels || region.slice >= desc.slice_count() {
            return Err(Error::LimitExceeded {
                what: "a copy's level or slice",
                requested: u64::from(region.level.max(region.slice)),
                limit: u64::from(desc.mip_levels.max(desc.slice_count()) - 1),
            });
        }
        if desc.sample_count != 1 || desc.storage == super::StorageMode::DeviceTransient {
            return Err(Error::Unsupported(
                "copying to or from a multisampled or transient texture",
            ));
        }
        let (width, height) = desc.level_extent(region.level);
        let right = region.x.checked_add(region.width);
        let bottom = region.y.checked_add(region.height);
        let inside = region.width > 0
            && region.height > 0
            && right.is_some_and(|right| right <= width)
            && bottom.is_some_and(|bottom| bottom <= height);
        if !inside {
            return Err(Error::LimitExceeded {
                what: "a copy's region, which must be inside its level and not empty",
                requested: u64::from(region.x.saturating_add(region.width))
                    .max(u64::from(region.y.saturating_add(region.height))),
                limit: u64::from(width.max(height)),
            });
        }
        let block = desc.format.block_dimension();
        let on_blocks = region.x % block == 0
            && region.y % block == 0
            && (region.width % block == 0 || right == Some(width))
            && (region.height % block == 0 || bottom == Some(height));
        if !on_blocks {
            return Err(Error::Unsupported(
                "a copy of part of a compressed texture that does not start and end on its blocks",
            ));
        }
        desc.format
            .level_size(region.width, region.height)
            .ok_or(Error::Unsupported(
                "copying a combined depth and stencil texture as bytes",
            ))
    }

    /// The Vulkan form of `region` as one side of a copy.
    fn layers(&self, region: &TextureRegion) -> vk::ImageSubresourceLayers {
        vk::ImageSubresourceLayers {
            aspect_mask: self.desc.format.aspects(),
            mip_level: region.level,
            base_array_layer: region.slice,
            layer_count: 1,
        }
    }
}

fn offset(region: &TextureRegion) -> vk::Offset3D {
    // Inside a level, whose sides are at most the device's largest texture.
    vk::Offset3D {
        x: region.x as i32,
        y: region.y as i32,
        z: 0,
    }
}

fn extent(region: &TextureRegion) -> vk::Extent3D {
    vk::Extent3D {
        width: region.width,
        height: region.height,
        depth: 1,
    }
}

impl VulkanContext {
    /// What is wrong with `[offset, offset + size)` of `buffer` as one side
    /// of a copy with `texture`, if anything.
    fn check_copy_buffer(
        &self,
        encoder: &Encoder,
        buffer: &Buffer,
        offset: u64,
        size: u64,
        texture: &Texture,
    ) -> Result<()> {
        if encoder.in_pass() {
            return Err(Error::Unsupported("a copy inside a pass"));
        }
        if !buffer.contains(offset, size) {
            return Err(Error::LimitExceeded {
                what: "a copy's bytes, which must be inside its buffer",
                requested: offset.saturating_add(size),
                limit: buffer.size(),
            });
        }
        // Vulkan's rule: the offset is a whole number of texels, and of
        // four bytes for depth and stencil.
        let format = texture.descriptor().format;
        let unit = if format.is_depth_stencil() {
            4
        } else {
            u64::from(format.bytes_per_block().unwrap_or(1))
        };
        if offset % unit != 0 {
            return Err(Error::LimitExceeded {
                what: "a copy's buffer offset, which must be a multiple of the \
                       format's texel size; the limit is that size",
                requested: offset,
                limit: unit,
            });
        }
        Ok(())
    }

    /// Record a copy of `region`'s size in bytes from `offset` of `buffer`
    /// into `region` of `texture`, rows from the top.
    ///
    /// Outside a pass. Refused, with nothing recorded, when the region is
    /// not inside the texture or the bytes are not inside the buffer.
    pub fn gpu_copy_buffer_to_texture(
        &mut self,
        encoder: &mut Encoder,
        buffer: &Buffer,
        offset: u64,
        texture: &Texture,
        region: TextureRegion,
    ) -> Result<()> {
        let size = texture.check_region(&region)?;
        self.check_copy_buffer(encoder, buffer, offset, size, texture)?;
        encoder.touch(texture);
        buffer.uses.mark(encoder.serial(), offset, offset + size);
        let cmd = encoder.cmd();
        self.gpu_transition(cmd, texture, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let copy = vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .image_subresource(texture.layers(&region))
            .image_offset(self::offset(&region))
            .image_extent(extent(&region));
        // SAFETY: the bytes are inside the buffer and the region inside the
        // level, both checked, and the image is in the layout named.
        unsafe {
            self.raw_device().cmd_copy_buffer_to_image(
                cmd,
                buffer.buffer,
                texture.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[copy],
            );
        }
        self.gpu_transition(cmd, texture, rest_layout(texture));
        Ok(())
    }

    /// Record a copy of `region` of `texture` into `buffer` from `offset`,
    /// rows from the top.
    ///
    /// Outside a pass. The bytes are there once the submission has
    /// finished, and a host-visible buffer is then read with
    /// [`Self::gpu_read_buffer`]. Refused when the region is not inside the
    /// texture, the bytes are not inside the buffer, or nothing has written
    /// or drawn the texture.
    pub fn gpu_copy_texture_to_buffer(
        &mut self,
        encoder: &mut Encoder,
        texture: &Texture,
        region: TextureRegion,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<()> {
        let size = texture.check_region(&region)?;
        self.check_copy_buffer(encoder, buffer, offset, size, texture)?;
        if texture.layout.get() == vk::ImageLayout::UNDEFINED {
            return Err(Error::Unsupported(
                "copying from a texture nothing has written; its contents are undefined",
            ));
        }
        encoder.touch(texture);
        buffer.uses.mark(encoder.serial(), offset, offset + size);
        let cmd = encoder.cmd();
        self.gpu_transition(cmd, texture, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        let copy = vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .image_subresource(texture.layers(&region))
            .image_offset(self::offset(&region))
            .image_extent(extent(&region));
        // SAFETY: as for the copy the other way.
        unsafe {
            self.raw_device().cmd_copy_image_to_buffer(
                cmd,
                texture.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buffer.buffer,
                &[copy],
            );
        }
        self.gpu_transition(cmd, texture, rest_layout(texture));
        Ok(())
    }

    /// Record a copy of `source_region` of `source` into `destination`, to
    /// the same size at `destination_region`'s position, level and slice.
    ///
    /// Outside a pass. Refused when either region is not inside its
    /// texture, the two differ in size or the textures in format, they are
    /// one texture, or nothing has written or drawn the source.
    pub fn gpu_copy_texture_to_texture(
        &mut self,
        encoder: &mut Encoder,
        source: &Texture,
        source_region: TextureRegion,
        destination: &Texture,
        destination_region: TextureRegion,
    ) -> Result<()> {
        if encoder.in_pass() {
            return Err(Error::Unsupported("a copy inside a pass"));
        }
        source.check_region(&source_region)?;
        destination.check_region(&destination_region)?;
        if (source_region.width, source_region.height)
            != (destination_region.width, destination_region.height)
        {
            return Err(Error::Unsupported(
                "a texture copy whose two regions differ in size",
            ));
        }
        if source.descriptor().format != destination.descriptor().format {
            return Err(Error::Unsupported("a texture copy between two formats"));
        }
        if source.image == destination.image {
            return Err(Error::Unsupported("a texture copied to itself"));
        }
        if source.layout.get() == vk::ImageLayout::UNDEFINED {
            return Err(Error::Unsupported(
                "copying from a texture nothing has written; its contents are undefined",
            ));
        }
        encoder.touch(source);
        encoder.touch(destination);
        let cmd = encoder.cmd();
        self.gpu_transition(cmd, source, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        self.gpu_transition(cmd, destination, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let copy = vk::ImageCopy::default()
            .src_subresource(source.layers(&source_region))
            .src_offset(offset(&source_region))
            .dst_subresource(destination.layers(&destination_region))
            .dst_offset(offset(&destination_region))
            .extent(extent(&source_region));
        // SAFETY: both regions are inside their levels, the formats are the
        // same, and each image is in the layout named.
        unsafe {
            self.raw_device().cmd_copy_image(
                cmd,
                source.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                destination.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[copy],
            );
        }
        self.gpu_transition(cmd, source, rest_layout(source));
        self.gpu_transition(cmd, destination, rest_layout(destination));
        Ok(())
    }
}
