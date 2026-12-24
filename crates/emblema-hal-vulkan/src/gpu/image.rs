//! A texture of this module's as an image of the 2D renderer's.

use ash::vk;
use emblema_hal::{Error, Extent2D, Result, TextureUsage};

use super::{PixelFormat, Texture, TextureType};
use crate::resource::TextureMemory;
use crate::{VulkanContext, VulkanTexture};

/// The 2D renderer's format for one of this module's, where it samples it.
///
/// The color formats whose texels the renderer reads as they are: four
/// channels of eight bits in either order, with and without the sRGB
/// curve, four of sixteen or thirty-two bit floats, and one of thirty-two.
/// Not the one- and two-channel formats, which a shader reads as red and
/// green and the renderer has no image of; nor depth, stencil or a
/// compressed format.
const fn image_format(format: PixelFormat) -> Option<emblema_hal::PixelFormat> {
    use emblema_hal::PixelFormat as Image;
    Some(match format {
        PixelFormat::R8G8B8A8Unorm => Image::Rgba8Unorm,
        PixelFormat::R8G8B8A8UnormSrgb => Image::Rgba8UnormSrgb,
        PixelFormat::B8G8R8A8Unorm => Image::Bgra8Unorm,
        PixelFormat::B8G8R8A8UnormSrgb => Image::Bgra8UnormSrgb,
        PixelFormat::R16G16B16A16Float => Image::Rgba16Float,
        PixelFormat::R32G32B32A32Float => Image::Rgba32Float,
        PixelFormat::R32Float => Image::R32Float,
        _ => return None,
    })
}

impl VulkanContext {
    /// An image of the 2D renderer's over `texture`, to draw as any image
    /// is drawn: `flutter_gpu`'s `Texture.asImage`. Nothing is copied. The
    /// image is the texture, and a draw of it samples what the texture
    /// holds when the frame that draws it is drawn.
    ///
    /// The image borrows the texture. Destroying it releases nothing, and
    /// it may be dropped; **the texture must outlive every frame that
    /// draws the image**, which means the caller waits for those frames
    /// before it destroys the texture. Nothing here can know which frames
    /// drew it.
    ///
    /// The image is good for as long as the texture rests where a shader
    /// reads it, which is where every pass, copy and write of this module
    /// leaves a texture made to be read by a shader. It is made anew, not
    /// kept, by a caller that cannot say the texture has not been
    /// destroyed and made again since.
    ///
    /// It is an image to draw and nothing else: writing it and reading it
    /// back are this module's, by [`Self::gpu_write_texture`] and
    /// [`Self::gpu_read_texture`], and the renderer's own are refused, as
    /// are drawing into it, clearing it and presenting it. And
    /// it is drawn between this module's submissions, not within one: a
    /// frame that draws it while a recording that uses the texture is not
    /// yet submitted runs before that recording does.
    ///
    /// Refused for a texture that is not a single-sampled 2D one made to
    /// be read by a shader, that nothing has written or drawn, that a
    /// recording not yet submitted uses, or whose format the renderer has
    /// no image of. It has every level the texture
    /// has where each has been written, and the first alone otherwise.
    pub fn gpu_texture_image(&self, texture: &Texture) -> Result<VulkanTexture> {
        self.alive()?;
        self.owns(texture)?;
        let desc = texture.descriptor();
        if desc.ty != TextureType::Texture2D || desc.sample_count != 1 || desc.layers != 1 {
            return Err(Error::Unsupported(
                "an image of a texture that is not a single-sampled 2D one",
            ));
        }
        if !desc.shader_read {
            return Err(Error::Unsupported(
                "an image of a texture that was not made to be read by a shader",
            ));
        }
        let Some(format) = image_format(desc.format) else {
            return Err(Error::Unsupported(
                "an image of a texture whose format the 2D renderer does not sample",
            ));
        };
        // What is known of the texture is known as of the commands that
        // were recorded, and a recording not yet submitted has left the
        // texture itself as it was: nothing written, or not where a shader
        // reads it.
        if texture.users.recording(&self.gpu) {
            return Err(Error::Unsupported(
                "an image of a texture that a recording not yet submitted uses",
            ));
        }
        // Sampled as it was left, as a draw of this module's samples it:
        // by a write, a copy, or the pass that drew it.
        if !texture.layout.written(0, 0)
            || texture.layout.get() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        {
            return Err(Error::Unsupported(
                "an image of a texture nothing has written or drawn",
            ));
        }
        let every_level = (0..desc.mip_levels).all(|level| texture.layout.written(level, 0));
        Ok(VulkanTexture {
            generation: Some(self.generation.clone()),
            views: Default::default(),
            image: texture.image,
            memory: TextureMemory::Borrowed,
            extent: Extent2D::new(desc.width, desc.height),
            format,
            layout: std::cell::Cell::new(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
            acquire: std::cell::Cell::new(None),
            usage: TextureUsage {
                sampled: true,
                ..TextureUsage::default()
            },
            // A level nothing wrote is not the renderer's to minify from.
            mip_levels: if every_level { desc.mip_levels } else { 1 },
            multisampled: false,
        })
    }
}
