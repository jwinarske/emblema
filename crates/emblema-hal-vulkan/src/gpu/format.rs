//! `flutter_gpu`'s pixel formats, and what a device can do with each.

use ash::vk;

use crate::VulkanContext;

/// A pixel format, as `flutter_gpu`'s `PixelFormat`: the same variants in
/// the same order, less `unknown`, which is index 0 there and `None` from
/// [`Self::from_index`] here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    A8Unorm,
    R8Unorm,
    R8G8Unorm,
    R8G8B8A8Unorm,
    R8G8B8A8UnormSrgb,
    B8G8R8A8Unorm,
    B8G8R8A8UnormSrgb,
    R32G32B32A32Float,
    R16G16B16A16Float,
    R32Float,
    S8Uint,
    D24UnormS8Uint,
    D32FloatS8Uint,
    Bc1RgbaUnorm,
    Bc1RgbaUnormSrgb,
    Bc3RgbaUnorm,
    Bc3RgbaUnormSrgb,
    Bc5RgUnorm,
    Bc7RgbaUnorm,
    Bc7RgbaUnormSrgb,
    Etc2Rgb8Unorm,
    Etc2Rgb8UnormSrgb,
    Etc2Rgba8Unorm,
    Etc2Rgba8UnormSrgb,
    Astc4x4Ldr,
    Astc4x4LdrSrgb,
    Astc8x8Ldr,
    Astc8x8LdrSrgb,
    Astc4x4Hdr,
    Astc8x8Hdr,
}

impl PixelFormat {
    /// Every format, in `flutter_gpu`'s order.
    pub const ALL: [Self; 30] = [
        Self::A8Unorm,
        Self::R8Unorm,
        Self::R8G8Unorm,
        Self::R8G8B8A8Unorm,
        Self::R8G8B8A8UnormSrgb,
        Self::B8G8R8A8Unorm,
        Self::B8G8R8A8UnormSrgb,
        Self::R32G32B32A32Float,
        Self::R16G16B16A16Float,
        Self::R32Float,
        Self::S8Uint,
        Self::D24UnormS8Uint,
        Self::D32FloatS8Uint,
        Self::Bc1RgbaUnorm,
        Self::Bc1RgbaUnormSrgb,
        Self::Bc3RgbaUnorm,
        Self::Bc3RgbaUnormSrgb,
        Self::Bc5RgUnorm,
        Self::Bc7RgbaUnorm,
        Self::Bc7RgbaUnormSrgb,
        Self::Etc2Rgb8Unorm,
        Self::Etc2Rgb8UnormSrgb,
        Self::Etc2Rgba8Unorm,
        Self::Etc2Rgba8UnormSrgb,
        Self::Astc4x4Ldr,
        Self::Astc4x4LdrSrgb,
        Self::Astc8x8Ldr,
        Self::Astc8x8LdrSrgb,
        Self::Astc4x4Hdr,
        Self::Astc8x8Hdr,
    ];

    /// The format at `flutter_gpu`'s index for it. `None` for 0, which is
    /// `unknown` there, and for an index past the end.
    pub fn from_index(index: u32) -> Option<Self> {
        let index = usize::try_from(index).ok()?.checked_sub(1)?;
        Self::ALL.get(index).copied()
    }

    /// Whether this format has a depth or a stencil component, so that it is
    /// a depth/stencil attachment and never a color one.
    pub const fn is_depth_stencil(self) -> bool {
        matches!(
            self,
            Self::S8Uint | Self::D24UnormS8Uint | Self::D32FloatS8Uint
        )
    }

    /// The side of this format's block in texels: 1 for an uncompressed
    /// format.
    pub const fn block_dimension(self) -> u32 {
        match self {
            Self::Astc8x8Ldr | Self::Astc8x8LdrSrgb | Self::Astc8x8Hdr => 8,
            Self::Bc1RgbaUnorm
            | Self::Bc1RgbaUnormSrgb
            | Self::Bc3RgbaUnorm
            | Self::Bc3RgbaUnormSrgb
            | Self::Bc5RgUnorm
            | Self::Bc7RgbaUnorm
            | Self::Bc7RgbaUnormSrgb
            | Self::Etc2Rgb8Unorm
            | Self::Etc2Rgb8UnormSrgb
            | Self::Etc2Rgba8Unorm
            | Self::Etc2Rgba8UnormSrgb
            | Self::Astc4x4Ldr
            | Self::Astc4x4LdrSrgb
            | Self::Astc4x4Hdr => 4,
            _ => 1,
        }
    }

    /// Whether this is a block-compressed format.
    pub const fn is_compressed(self) -> bool {
        self.block_dimension() > 1
    }

    /// The bytes one block holds: one texel for an uncompressed format.
    ///
    /// `None` for the two formats with both depth and stencil, whose two
    /// aspects are copied apart and have no one size; nothing writes or
    /// reads those as bytes.
    pub const fn bytes_per_block(self) -> Option<u32> {
        Some(match self {
            Self::A8Unorm | Self::R8Unorm | Self::S8Uint => 1,
            Self::R8G8Unorm => 2,
            Self::R8G8B8A8Unorm
            | Self::R8G8B8A8UnormSrgb
            | Self::B8G8R8A8Unorm
            | Self::B8G8R8A8UnormSrgb
            | Self::R32Float => 4,
            Self::R16G16B16A16Float => 8,
            Self::R32G32B32A32Float => 16,
            Self::D24UnormS8Uint | Self::D32FloatS8Uint => return None,
            Self::Bc1RgbaUnorm
            | Self::Bc1RgbaUnormSrgb
            | Self::Etc2Rgb8Unorm
            | Self::Etc2Rgb8UnormSrgb => 8,
            Self::Bc3RgbaUnorm
            | Self::Bc3RgbaUnormSrgb
            | Self::Bc5RgUnorm
            | Self::Bc7RgbaUnorm
            | Self::Bc7RgbaUnormSrgb
            | Self::Etc2Rgba8Unorm
            | Self::Etc2Rgba8UnormSrgb
            | Self::Astc4x4Ldr
            | Self::Astc4x4LdrSrgb
            | Self::Astc8x8Ldr
            | Self::Astc8x8LdrSrgb
            | Self::Astc4x4Hdr
            | Self::Astc8x8Hdr => 16,
        })
    }

    /// The bytes one layer of a `width` by `height` level holds, or `None`
    /// where [`Self::bytes_per_block`] has none or the product overflows.
    pub fn level_size(self, width: u32, height: u32) -> Option<u64> {
        let block = u64::from(self.block_dimension());
        let across = u64::from(width).div_ceil(block);
        let down = u64::from(height).div_ceil(block);
        across
            .checked_mul(down)?
            .checked_mul(u64::from(self.bytes_per_block()?))
    }

    /// Impeller's mapping, so that a texture reads the same here as there.
    pub(crate) const fn vk(self) -> vk::Format {
        match self {
            // Impeller has no alpha-only Vulkan format either: one channel,
            // read as red.
            Self::A8Unorm | Self::R8Unorm => vk::Format::R8_UNORM,
            Self::R8G8Unorm => vk::Format::R8G8_UNORM,
            Self::R8G8B8A8Unorm => vk::Format::R8G8B8A8_UNORM,
            Self::R8G8B8A8UnormSrgb => vk::Format::R8G8B8A8_SRGB,
            Self::B8G8R8A8Unorm => vk::Format::B8G8R8A8_UNORM,
            Self::B8G8R8A8UnormSrgb => vk::Format::B8G8R8A8_SRGB,
            Self::R32G32B32A32Float => vk::Format::R32G32B32A32_SFLOAT,
            Self::R16G16B16A16Float => vk::Format::R16G16B16A16_SFLOAT,
            Self::R32Float => vk::Format::R32_SFLOAT,
            Self::S8Uint => vk::Format::S8_UINT,
            Self::D24UnormS8Uint => vk::Format::D24_UNORM_S8_UINT,
            Self::D32FloatS8Uint => vk::Format::D32_SFLOAT_S8_UINT,
            Self::Bc1RgbaUnorm => vk::Format::BC1_RGBA_UNORM_BLOCK,
            Self::Bc1RgbaUnormSrgb => vk::Format::BC1_RGBA_SRGB_BLOCK,
            Self::Bc3RgbaUnorm => vk::Format::BC3_UNORM_BLOCK,
            Self::Bc3RgbaUnormSrgb => vk::Format::BC3_SRGB_BLOCK,
            Self::Bc5RgUnorm => vk::Format::BC5_UNORM_BLOCK,
            Self::Bc7RgbaUnorm => vk::Format::BC7_UNORM_BLOCK,
            Self::Bc7RgbaUnormSrgb => vk::Format::BC7_SRGB_BLOCK,
            Self::Etc2Rgb8Unorm => vk::Format::ETC2_R8G8B8_UNORM_BLOCK,
            Self::Etc2Rgb8UnormSrgb => vk::Format::ETC2_R8G8B8_SRGB_BLOCK,
            Self::Etc2Rgba8Unorm => vk::Format::ETC2_R8G8B8A8_UNORM_BLOCK,
            Self::Etc2Rgba8UnormSrgb => vk::Format::ETC2_R8G8B8A8_SRGB_BLOCK,
            Self::Astc4x4Ldr => vk::Format::ASTC_4X4_UNORM_BLOCK,
            Self::Astc4x4LdrSrgb => vk::Format::ASTC_4X4_SRGB_BLOCK,
            Self::Astc8x8Ldr => vk::Format::ASTC_8X8_UNORM_BLOCK,
            Self::Astc8x8LdrSrgb => vk::Format::ASTC_8X8_SRGB_BLOCK,
            Self::Astc4x4Hdr => vk::Format::ASTC_4X4_SFLOAT_BLOCK,
            Self::Astc8x8Hdr => vk::Format::ASTC_8X8_SFLOAT_BLOCK,
        }
    }

    /// Whether a device running at `version` has this format at all, so
    /// that it can be asked about it.
    ///
    /// Every format but the two HDR ASTC ones is in 1.0. Those came with
    /// `VK_EXT_texture_compression_astc_hdr`, which nothing here enables,
    /// and are core from 1.3; below that, naming one to the device is
    /// invalid, in a query as much as in a texture.
    pub(crate) fn exists_at(self, version: crate::ApiVersion) -> bool {
        !matches!(self, Self::Astc4x4Hdr | Self::Astc8x8Hdr) || version >= crate::ApiVersion::V1_3
    }

    /// The aspects an image of this format has.
    pub(crate) const fn aspects(self) -> vk::ImageAspectFlags {
        match self {
            Self::S8Uint => vk::ImageAspectFlags::STENCIL,
            Self::D24UnormS8Uint | Self::D32FloatS8Uint => vk::ImageAspectFlags::from_raw(
                vk::ImageAspectFlags::DEPTH.as_raw() | vk::ImageAspectFlags::STENCIL.as_raw(),
            ),
            _ => vk::ImageAspectFlags::COLOR,
        }
    }
}

/// What this device can do with a format, at optimal tiling.
///
/// A descriptor that asks for a use the device lacks is refused when the
/// texture is made, and an embedder answers `flutter_gpu`'s format queries
/// from this without making one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FormatSupport {
    /// Can be sampled in a shader.
    pub sampled: bool,
    /// Can be sampled with a linear filter.
    pub filter: bool,
    /// Can be a color attachment.
    pub color_target: bool,
    /// Can be a color attachment that blends.
    pub blend: bool,
    /// Can be a depth/stencil attachment.
    pub depth_stencil_target: bool,
    /// Can be the source and the destination of a copy, and so cleared
    /// when a texture is made zeroed.
    pub transfer: bool,
}

impl VulkanContext {
    /// What this device can do with `format`.
    ///
    /// The 1.0 query, which every device has.
    ///
    /// The two HDR ASTC formats are unsupported on a device running below
    /// 1.3, and such a device is not asked (`PixelFormat::exists_at`).
    /// A driver asked anyway may say yes, as Adreno 640's does at 1.1, and
    /// a texture made on the strength of that is one the device was never
    /// set up for. A device at 1.3 answers for them as for any other.
    pub fn gpu_format_support(&self, format: PixelFormat) -> FormatSupport {
        if !format.exists_at(self.api_version()) {
            return FormatSupport::default();
        }
        // Asked of the device once: a physical device's answer does not
        // change.
        let known = |state: &super::program::State| {
            state
                .format_support
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&format)
                .copied()
        };
        if let Some(support) = known(&self.gpu) {
            return support;
        }
        let support = self.ask_format_support(format);
        self.gpu
            .format_support
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(format, support);
        support
    }

    fn ask_format_support(&self, format: PixelFormat) -> FormatSupport {
        let features = unsafe {
            self.raw_instance()
                .get_physical_device_format_properties(self.raw_physical_device(), format.vk())
        }
        .optimal_tiling_features;
        let has = |flag| features.contains(flag);
        // The two bits are `VK_KHR_maintenance1`'s, core from 1.1. A device
        // without it implies both by supporting the format at all, since
        // every use it lists can be copied.
        let transfer = if self.has_maintenance1() {
            has(vk::FormatFeatureFlags::TRANSFER_SRC) && has(vk::FormatFeatureFlags::TRANSFER_DST)
        } else {
            !features.is_empty()
        };
        FormatSupport {
            sampled: has(vk::FormatFeatureFlags::SAMPLED_IMAGE),
            filter: has(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR),
            color_target: has(vk::FormatFeatureFlags::COLOR_ATTACHMENT),
            blend: has(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND),
            depth_stencil_target: has(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT),
            transfer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HDR ASTC formats exist from 1.3 and no earlier, and every other
    /// format exists everywhere. This is what keeps a device below 1.3 from
    /// being asked about them, and no driver here that would say yes to
    /// the question runs where this is tested.
    #[test]
    fn the_hdr_astc_formats_exist_from_1_3() {
        use crate::ApiVersion as V;
        for format in PixelFormat::ALL {
            let hdr = matches!(format, PixelFormat::Astc4x4Hdr | PixelFormat::Astc8x8Hdr);
            for (version, late) in [
                (V::V1_0, false),
                (V::V1_1, false),
                (V::V1_2, false),
                (V::V1_3, true),
            ] {
                assert_eq!(
                    format.exists_at(version),
                    !hdr || late,
                    "{format:?} at {version}"
                );
            }
        }
    }

    /// The index an embedder is handed maps to the variant `flutter_gpu`
    /// means by it: 0 is `unknown` there and nothing here, and the last
    /// index is the last variant.
    #[test]
    fn an_index_is_flutter_gpus_index() {
        assert_eq!(PixelFormat::from_index(0), None);
        assert_eq!(PixelFormat::from_index(1), Some(PixelFormat::A8Unorm));
        assert_eq!(PixelFormat::from_index(4), Some(PixelFormat::R8G8B8A8Unorm));
        assert_eq!(
            PixelFormat::from_index(13),
            Some(PixelFormat::D32FloatS8Uint)
        );
        assert_eq!(PixelFormat::from_index(30), Some(PixelFormat::Astc8x8Hdr));
        assert_eq!(PixelFormat::from_index(31), None);
        assert_eq!(PixelFormat::from_index(u32::MAX), None);
    }

    /// A level's size is its blocks times a block's bytes, a partial block
    /// counting whole, and an overflow is `None` rather than a small number.
    #[test]
    fn a_levels_size_counts_whole_blocks() {
        use PixelFormat::{Astc8x8Ldr, Bc1RgbaUnorm, D24UnormS8Uint, R8G8B8A8Unorm, R8Unorm};
        assert_eq!(R8G8B8A8Unorm.level_size(3, 5), Some(60));
        assert_eq!(R8Unorm.level_size(1, 1), Some(1));
        // 5x5 texels are 2x2 blocks of 4x4, eight bytes each.
        assert_eq!(Bc1RgbaUnorm.level_size(5, 5), Some(32));
        assert_eq!(Bc1RgbaUnorm.level_size(1, 1), Some(8));
        assert_eq!(Astc8x8Ldr.level_size(9, 8), Some(32));
        assert_eq!(D24UnormS8Uint.level_size(4, 4), None);
        assert_eq!(
            PixelFormat::R32G32B32A32Float.level_size(u32::MAX, u32::MAX),
            None
        );
    }

    /// Every format is depth/stencil or color, by its aspects, and the two
    /// agree.
    #[test]
    fn aspects_agree_with_the_depth_stencil_question() {
        for format in PixelFormat::ALL {
            assert_eq!(
                format.is_depth_stencil(),
                format.aspects() != vk::ImageAspectFlags::COLOR,
                "{format:?}"
            );
            assert_eq!(format.is_compressed(), format.block_dimension() > 1);
        }
    }
}
