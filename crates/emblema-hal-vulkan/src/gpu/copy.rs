//! Copies between buffers and textures, recorded with a submission's other
//! commands, as `flutter_gpu`'s `CommandBuffer` records them.

use ash::vk;
use emblema_hal::{Error, Result};

use super::pass::rest_layout;
use super::{Buffer, Encoder, PixelFormat, Texture};
use crate::resource::{extent_of, offset_of};
use crate::split::{Landing, Piece};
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

    /// `region` of this texture as the place a copy goes to, from a buffer or
    /// from a region of another texture.
    fn landing(&self, region: &TextureRegion, from: Option<&TextureRegion>) -> Landing {
        let (width, height) = self.desc.level_extent(region.level);
        let format = self.desc.format;
        Landing {
            at: [region.x, region.y],
            size: [region.width, region.height],
            level: [width, height],
            base: [self.desc.width, self.desc.height],
            mip: region.level,
            block: format.block_dimension(),
            // Depth and stencil together have no one size, and are drawn as
            // a color of four bytes.
            bytes: format.bytes_per_block().unwrap_or(4),
            from: from.map(|from| [from.x, from.y]),
        }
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
    offset_of([region.x, region.y])
}

/// Where `piece` of a copy of `region` lies.
fn piece_offset(region: &TextureRegion, piece: &Piece) -> vk::Offset3D {
    offset_of([region.x + piece.at[0], region.y + piece.at[1]])
}

fn extent(region: &TextureRegion) -> vk::Extent3D {
    extent_of([region.width, region.height])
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
    /// not inside the texture or the bytes are not inside the buffer. Into
    /// a compressed texture the region is whole blocks or the whole level:
    /// a block cut short by the level's edge is written with its level, not
    /// on its own.
    ///
    /// Refused as well is a single texel or block for the last corner of a
    /// large level, on a driver that gets that wrong
    /// ([`emblema_hal::workarounds::Workaround::SplitCopiesOntoTiles`]).
    pub fn gpu_copy_buffer_to_texture(
        &mut self,
        encoder: &mut Encoder,
        buffer: &Buffer,
        offset: u64,
        texture: &Texture,
        region: TextureRegion,
    ) -> Result<()> {
        self.alive()?;
        self.owns(encoder)?;
        self.owns(buffer)?;
        self.owns(texture)?;
        let size = texture.check_region(&region)?;
        // Into a compressed texture: whole blocks, or the whole level. A
        // block cut short by the level's edge can be copied out, and is
        // written with its level; written on its own it is not reliable.
        // V3DV on a Raspberry Pi 5 (Mesa, V3D 7.1) leaves such a block
        // zeroed, at 5, 6 and 10 texels a side, where lavapipe on the same
        // board writes it; and the validation layer reports a hazard for
        // this region alone, from the commands it accepts for whole blocks.
        // Refused everywhere, so that it is the same on every device.
        let block = texture.descriptor().format.block_dimension();
        let (width, height) = texture.descriptor().level_extent(region.level);
        let whole_level =
            (region.x, region.y, region.width, region.height) == (0, 0, width, height);
        if !whole_level && (region.width % block != 0 || region.height % block != 0) {
            return Err(Error::Unsupported(
                "a copy into part of a compressed texture that is not whole blocks; \
                 copy whole blocks, or the whole level",
            ));
        }
        self.check_copy_buffer(encoder, buffer, offset, size, texture)?;
        let landing = texture.landing(&region, None);
        let pieces = match texture.descriptor().format {
            // Vulkan has the bytes of a stencil begin on a multiple of four,
            // which those of a second piece may not. V3DV has no such format.
            PixelFormat::S8Uint => vec![landing.whole()],
            _ => self.split_copy(landing)?,
        };
        encoder.touch(&self.gpu, texture);
        buffer
            .uses
            .mark(&self.gpu, encoder.serial(), offset, offset + size);
        let cmd = encoder.cmd();
        self.gpu_transition(cmd, texture, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let across = region.width.div_ceil(block);
        for piece in &pieces {
            let blocks =
                u64::from(piece.at[1] / block) * u64::from(across) + u64::from(piece.at[0] / block);
            let bytes = u64::from(texture.descriptor().format.bytes_per_block().unwrap_or(1));
            let copy = vk::BufferImageCopy::default()
                .buffer_offset(offset + blocks * bytes)
                .image_subresource(texture.layers(&region))
                .image_offset(piece_offset(&region, piece))
                .image_extent(extent_of(piece.size));
            // SAFETY: the bytes are inside the buffer and the region inside
            // the level, both checked, the piece is of whole rows of the
            // region's blocks or within its only one, and the image is in
            // the layout named.
            unsafe {
                self.raw_device().cmd_copy_buffer_to_image(
                    cmd,
                    buffer.buffer,
                    texture.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[copy],
                );
            }
        }
        self.gpu_transition(cmd, texture, rest_layout(texture));
        texture.layout.mark_written(region.level, region.slice);
        Ok(())
    }

    /// Record a copy of `region` of `texture` into `buffer` from `offset`,
    /// rows from the top.
    ///
    /// Outside a pass. The bytes are there once the submission has been
    /// retired, and a host-visible buffer is then read with
    /// [`Self::gpu_read_buffer`]; until then those bytes of the buffer can
    /// be neither read nor written, since they are the device's to fill.
    /// Refused when the region is not inside the texture, the bytes are not
    /// inside the buffer, or nothing has written or drawn the region's
    /// level and slice. Written is per level and slice, not per texel: a
    /// copy into part of one counts for all of it.
    pub fn gpu_copy_texture_to_buffer(
        &mut self,
        encoder: &mut Encoder,
        texture: &Texture,
        region: TextureRegion,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<()> {
        self.alive()?;
        self.owns(encoder)?;
        self.owns(texture)?;
        self.owns(buffer)?;
        let size = texture.check_region(&region)?;
        self.check_copy_buffer(encoder, buffer, offset, size, texture)?;
        if !texture.layout.written(region.level, region.slice) {
            return Err(Error::Unsupported(
                "copying from a level or slice nothing has written; its contents are undefined",
            ));
        }
        encoder.touch(&self.gpu, texture);
        buffer
            .uses
            .mark(&self.gpu, encoder.serial(), offset, offset + size);
        // And the device's to write, until this is over.
        buffer
            .written
            .mark(&self.gpu, encoder.serial(), offset, offset + size);
        if self.loses_pending_barriers {
            // Only there is it read.
            self.gpu
                .buffers_copied_into
                .mark(&self.gpu, encoder.serial());
        }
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
        // What was written is to be seen by whatever this recording, or a
        // later one, does with those bytes: another copy, or a draw that
        // reads them as vertices, indices or uniforms. A texture gets that
        // ordering from its layout transitions and a buffer has none, so it
        // is stated here, once, for every reader there can be; a draw is
        // recorded inside a pass, where it could not be stated any more.
        let visible = vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(
                vk::AccessFlags::TRANSFER_READ
                    | vk::AccessFlags::TRANSFER_WRITE
                    | vk::AccessFlags::VERTEX_ATTRIBUTE_READ
                    | vk::AccessFlags::INDEX_READ
                    | vk::AccessFlags::UNIFORM_READ,
            )
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(buffer.buffer)
            .offset(offset)
            .size(size);
        // SAFETY: the range is inside the buffer, checked above.
        unsafe {
            self.raw_device().cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER
                    | vk::PipelineStageFlags::VERTEX_INPUT
                    | vk::PipelineStageFlags::VERTEX_SHADER
                    | vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[visible],
                &[],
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
    /// one texture, or nothing has written or drawn the source region's
    /// level and slice.
    ///
    /// Refused as well, on a driver that gets them wrong, is a single texel or
    /// block for the last corner of a large level, and a copy between
    /// compressed textures that takes in a block cut short by a level's edge,
    /// but for the whole level from the source's first block
    /// ([`emblema_hal::workarounds::Workaround::SplitCopiesOntoTiles`]).
    pub fn gpu_copy_texture_to_texture(
        &mut self,
        encoder: &mut Encoder,
        source: &Texture,
        source_region: TextureRegion,
        destination: &Texture,
        destination_region: TextureRegion,
    ) -> Result<()> {
        self.alive()?;
        self.owns(encoder)?;
        self.owns(source)?;
        self.owns(destination)?;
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
        if !source
            .layout
            .written(source_region.level, source_region.slice)
        {
            return Err(Error::Unsupported(
                "copying from a level or slice nothing has written; its contents are undefined",
            ));
        }
        let pieces =
            self.split_copy(destination.landing(&destination_region, Some(&source_region)))?;
        encoder.touch(&self.gpu, source);
        encoder.touch(&self.gpu, destination);
        let cmd = encoder.cmd();
        self.gpu_transition(cmd, source, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        self.gpu_transition(cmd, destination, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        for piece in &pieces {
            let copy = vk::ImageCopy::default()
                .src_subresource(source.layers(&source_region))
                .src_offset(piece_offset(&source_region, piece))
                .dst_subresource(destination.layers(&destination_region))
                .dst_offset(piece_offset(&destination_region, piece))
                .extent(extent_of(piece.size));
            // SAFETY: both regions are inside their levels and the piece
            // inside both, the formats are the same, and each image is in
            // the layout named.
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
        }
        self.gpu_transition(cmd, source, rest_layout(source));
        self.gpu_transition(cmd, destination, rest_layout(destination));
        destination
            .layout
            .mark_written(destination_region.level, destination_region.slice);
        Ok(())
    }
}
