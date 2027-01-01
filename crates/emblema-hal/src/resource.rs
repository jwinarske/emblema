//! Resource descriptions: what the renderer asks a backend to allocate.

use crate::format::{Extent2D, PixelFormat};
#[cfg(feature = "dma-buf")]
use crate::format::{Fourcc, Modifier};

/// How a texture will be used, which backends need up front to choose a
/// layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextureUsage {
    /// Bound as a shader input.
    pub sampled: bool,
    /// Used as a color attachment.
    pub render_target: bool,
    /// Source or destination of a copy. One shared with others, imported or
    /// made to be exported, may be the source alone.
    pub transfer: bool,
    /// Will be exported for scanout.
    ///
    /// Backends that can allocate with explicit modifiers use this to pick a
    /// layout the display controller accepts, rather than one that is optimal
    /// for rendering alone.
    pub scanout: bool,
}

impl TextureUsage {
    /// Read by a shader and written from the processor, never rendered into.
    pub const fn sampled() -> Self {
        Self {
            sampled: true,
            render_target: false,
            transfer: true,
            scanout: false,
        }
    }

    /// A plain offscreen render target: the golden and conformance suites run
    /// entirely on these.
    pub const fn offscreen() -> Self {
        Self {
            sampled: true,
            render_target: true,
            transfer: true,
            scanout: false,
        }
    }
}

/// One plane of a dma-buf image.
#[cfg(feature = "dma-buf")]
#[derive(Debug)]
pub struct DmaBufPlane {
    /// The dma-buf file descriptor. Ownership transfers to the importer.
    pub fd: std::os::fd::OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

/// An image that already exists, to be imported rather than allocated.
///
/// This is the first of the two requirements that exist in the HAL from day
/// one for the sake of the DRM path. The renderer must be able to draw into
/// images it did not allocate — buffers GBM made, or buffers another device
/// allocated and shared — because on a split render/display SoC the display
/// controller and the GPU are different devices with different ideas about
/// memory layout.
#[cfg(feature = "dma-buf")]
#[derive(Debug)]
pub struct ExternalImageDesc {
    /// Planes making up the image. Most formats are single-plane.
    pub planes: Vec<DmaBufPlane>,
    /// The DRM format code the buffer was allocated with.
    pub fourcc: Fourcc,
    /// The layout the buffer was allocated with.
    ///
    /// [`Modifier::INVALID`] is accepted only where no negotiation took place;
    /// a buffer that came out of format negotiation always carries the
    /// explicit modifier that was agreed on.
    pub modifier: Modifier,
}

/// What to allocate, or what to import.
#[derive(Debug)]
pub struct TextureDescriptor {
    pub extent: Extent2D,
    pub format: PixelFormat,
    pub usage: TextureUsage,
    /// Sample count for MSAA targets. 1 means single-sampled.
    pub sample_count: u32,
    /// How many mip levels this texture holds. 1 is the image alone, and 0 is
    /// read as 1. More than [`mip_levels_for`] the extent is refused with
    /// [`crate::Error::LimitExceeded`], and more than one for a texture of
    /// several samples with [`crate::Error::Unsupported`].
    ///
    /// A chain is not made for every texture, because it costs a third again
    /// in memory and a pass of downsampling on upload, and most textures here
    /// are drawn at or above their own size where it would never be read. A
    /// caller who will minify states it, and [`Self::mipmapped`] works out how
    /// many levels that takes.
    ///
    /// Levels past the first are filled by the backend when the texture is
    /// written, not by the caller: there is no way to hand them in, because a
    /// chain a caller built by some other rule would sample differently on the
    /// two backends and this renderer's whole test model is that they agree.
    pub mip_levels: u32,
    /// Whether the texture is made to be kept: an image that is drawn frame
    /// after frame, and not a target made for one frame and let go of.
    ///
    /// A backend that places textures in blocks of memory may give a
    /// lasting one memory of its own sooner, above a quarter of a block
    /// where any texture has it above half. Images of one size between a
    /// third and a half of a block otherwise fit two to a block and leave
    /// the rest of each unused: 120 mipmapped images of 1080x1920, 12.1 MiB
    /// each on RADV, reserved 1952 MiB for 1457 MiB of images (#583).
    /// What is under a quarter is still placed in blocks, where images of
    /// one size can leave up to a fifth of each. Memory of its own is taken
    /// from the driver when the texture is made and given back when it is
    /// destroyed, which is the wrong trade for a target that lives one
    /// frame: a 1920x1080 layer target made that way cost 3.5 ms a frame on
    /// a Raspberry Pi 5.
    ///
    /// [`Self::sampled`] and [`Self::mipmapped`] say yes, being what an
    /// uploaded image is made with, and [`Self::offscreen`] says no.
    pub lasting: bool,
    /// When present, import this existing image instead of allocating.
    #[cfg(feature = "dma-buf")]
    pub external: Option<ExternalImageDesc>,
}

/// How many mip levels an image of this size has, counting the image itself.
///
/// Halving the larger axis until it reaches one texel, which is what both
/// backends mean by a complete chain: a level is not required to be square, and
/// an axis that reaches one stays there while the other keeps halving.
pub fn mip_levels_for(extent: Extent2D) -> u32 {
    let longest = extent.width.max(extent.height).max(1);
    // `ilog2` of a power of two is the exponent, and of anything else is the
    // exponent below it -- which is the count of halvings that still leave more
    // than one texel, so adding the level for the image itself is the whole
    // chain either way.
    longest.ilog2() + 1
}

impl TextureDescriptor {
    /// An offscreen render target, the workhorse of the test suites.
    pub fn offscreen(extent: Extent2D, format: PixelFormat) -> Self {
        Self {
            extent,
            format,
            usage: TextureUsage::offscreen(),
            sample_count: 1,
            mip_levels: 1,
            lasting: false,
            #[cfg(feature = "dma-buf")]
            external: None,
        }
    }

    /// A texture only ever read by a shader.
    ///
    /// A baked gradient ramp and an uploaded image are both this: written once
    /// from the processor, sampled many times, never drawn into. Saying so
    /// costs a backend nothing and saves it a color attachment -- which is not
    /// merely tidiness on GLES, where a format can be filterable as a texture
    /// and not renderable as an attachment. Asking for a target a caller does
    /// not need is how a texture that would have worked fails to be created.
    pub fn sampled(extent: Extent2D, format: PixelFormat) -> Self {
        Self {
            extent,
            format,
            usage: TextureUsage::sampled(),
            sample_count: 1,
            mip_levels: 1,
            lasting: true,
            #[cfg(feature = "dma-buf")]
            external: None,
        }
    }

    /// The same, with a full mip chain.
    ///
    /// Every level down to a single texel, which is what a caller minifying by
    /// an unknown amount needs and is only a third again in memory however far
    /// it goes -- each level is a quarter of the one above, and a quarter
    /// summed forever is a third.
    pub fn mipmapped(extent: Extent2D, format: PixelFormat) -> Self {
        Self {
            mip_levels: mip_levels_for(extent),
            lasting: true,
            ..Self::offscreen(extent, format)
        }
    }

    /// Whether this texture holds more than the image itself.
    pub fn is_mipmapped(&self) -> bool {
        self.mip_levels > 1
    }

    /// Whether this describes an import rather than an allocation.
    pub fn is_external(&self) -> bool {
        #[cfg(feature = "dma-buf")]
        {
            self.external.is_some()
        }
        #[cfg(not(feature = "dma-buf"))]
        {
            false
        }
    }
}

/// How a buffer will be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferUsage {
    pub vertex: bool,
    pub index: bool,
    pub uniform: bool,
    pub transfer: bool,
}

#[derive(Debug, Clone)]
pub struct BufferDescriptor {
    pub size: u64,
    pub usage: BufferUsage,
    /// Whether the host needs to write to this buffer directly, as per-frame
    /// ring allocations do.
    pub host_visible: bool,
}

/// The sizes of the blocks a backend takes device memory in, in bytes.
///
/// A backend that allocates its own memory takes it from the driver a block
/// at a time and places textures and buffers inside: `device` for memory only
/// the device reads, a texture's, and `host` for memory the host writes
/// through, an upload's or a frame's vertices. Something larger than a block
/// has one of its own, and so does an image larger than half of one, where a
/// backend can say so: two such would leave nearly half of a block each empty.
/// An image made to be kept ([`TextureDescriptor::lasting`]) has one above a
/// quarter of a block.
///
/// The default is 32 MiB for both. What a context holds is what it uses
/// rounded up to whole blocks, and the last block of a memory type is kept
/// when it empties, as is one more of each for some seconds, so the larger
/// the block the more sits unused: with
/// 256 MiB blocks a Flutter application using 290 to 335 MiB on a Mali-G57
/// held 768, and with 16 to 32 MiB blocks 323 to 399. The other cost of a
/// large block is a driver that backs it with pages when it is made: on a
/// VisionFive 2 a 256 MiB block took 100 ms at the first texture. The cost of
/// a small one is a block made more often, in whatever frame first needs it,
/// once or a few times while an application loads, unless the blocks are
/// held from the start ([`HeldBlocks`]): the longest draw of that
/// application went from 5 ms to 13 to 20 ms on the Mali with 16 MiB blocks,
/// and from 15 ms to 57 to 59 ms on a Raspberry Pi 4 with 32 MiB ones. On a
/// device with one kind of memory, an upload or a readback over 32 MiB also
/// takes memory from the driver each time, and a smaller one no block has
/// room for the first time. An embedder that knows its targets picks its own.
///
/// On a device with one kind of memory (V3D, lavapipe) an upload's staging
/// is placed in the blocks textures are in, and freed a submission later it
/// leaves a hole between textures that last. How many blocks a set of
/// images ends up spread over then depends on how much staging was live at
/// once, which is how many uploads the caller recorded before submitting:
/// 120 mipmapped images of 1080x1920 on lavapipe reserved 1312 MiB uploaded
/// one to a submission, 1664 MiB at eight and 1824 MiB at sixteen, for
/// 1277 MiB of images (#510). A caller that records uploads bounds them by
/// bytes: up to the 32 MiB of upload buffers a context keeps, little is
/// lost. Giving such staging memory of its own instead was measured and
/// not taken: each burst past the kept buffers then takes fresh memory from
/// the driver, 0.4 ms a MiB on a Raspberry Pi 5 on the thread that draws,
/// and a run that held the blocks an earlier run counted would no longer be
/// holding what its uploads use.
///
/// A device with one kind of memory, every type of it mapped by the host, has
/// no block of the first kind: there the larger of the two is the size of
/// every block, so a texture is placed in a block of `device` at least.
///
/// Each is held between 4 MiB and 256 MiB and rounded up to a multiple of
/// 4 MiB. A backend whose driver places memory itself, GLES, has no use for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBlocks {
    pub device: u64,
    pub host: u64,
}

impl Default for MemoryBlocks {
    fn default() -> Self {
        Self {
            device: 32 << 20,
            host: 32 << 20,
        }
    }
}

/// Keeps the buffers a context has made to draw through at one size, while
/// this exists; see [`crate::HalContext::hold_pass_buffers`]. Dropping it, on
/// whatever thread, ends that.
#[derive(Debug)]
#[must_use = "the buffers are held only while this exists"]
pub struct PassBufferHold(std::sync::Arc<()>);

impl PassBufferHold {
    /// One held by nobody yet, for a backend to hand out and
    /// [watch](Self::watch).
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(std::sync::Arc::new(()))
    }

    /// For the backend, to ask whether this still exists.
    #[doc(hidden)]
    pub fn watch(&self) -> PassBufferWatch {
        PassBufferWatch(std::sync::Arc::downgrade(&self.0))
    }
}

/// Whether a [`PassBufferHold`] still exists.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct PassBufferWatch(std::sync::Weak<()>);

impl PassBufferWatch {
    pub fn is_held(&self) -> bool {
        self.0.strong_count() > 0
    }
}

/// How many blocks of each of [`MemoryBlocks`]' two kinds a backend is asked
/// to hold, or holds: at least that many in all, the missing ones made at
/// once and none given back when nothing is in them, so that no frame is the
/// one that has to make them. Only where there is no memory left for something
/// else do they go back.
///
/// A held block is taken from the driver whether anything uses it or not,
/// and counts in what the backend reports as reserved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeldBlocks {
    pub device: u32,
    pub host: u32,
}

/// Memory allocated from a backend's blocks, in bytes, by the two kinds
/// [`MemoryBlocks`] has: what only the device reads, and what the host
/// writes or reads through.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryUse {
    pub device: u64,
    pub host: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_targets_are_not_external() {
        let desc = TextureDescriptor::offscreen(Extent2D::new(1920, 1080), PixelFormat::Rgba8Unorm);
        assert!(!desc.is_external());
        assert_eq!(desc.sample_count, 1);
        assert!(desc.usage.render_target);
        // Offscreen targets are read back and sampled, so both must be set for
        // the golden suites to work.
        assert!(desc.usage.transfer);
        assert!(desc.usage.sampled);
        assert!(!desc.usage.scanout);
    }

    #[test]
    fn scanout_usage_is_distinct_from_render_target_usage() {
        // A backend allocating for scanout must pick a layout the display
        // controller accepts, which is not necessarily the one that is fastest
        // to render into, so the two flags cannot be conflated.
        let usage = TextureUsage {
            scanout: true,
            ..TextureUsage::offscreen()
        };
        assert!(usage.scanout);
        assert!(usage.render_target);
        assert!(!TextureUsage::offscreen().scanout);
    }
}
