//! Textures an application describes: mip chains, cube maps, array layers,
//! depth and stencil, and attachments that live only for a pass.

use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;

use ash::vk;
use emblema_hal::{Error, Result};
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;

use super::{PixelFormat, StorageMode};
use crate::resource::{backend_err, WithDetail};
use crate::VulkanContext;

/// A texture's shape, as `flutter_gpu`'s `TextureType`.
///
/// Non-exhaustive, so that a shape can be added in a minor release, as
/// [`Self::Texture2DArray`] was. A `match` outside this crate needs a
/// wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextureType {
    /// Two dimensions, one sample, one or more array layers. Sampled as a
    /// `sampler2D` with one layer, and as a `sampler2DArray` with more.
    Texture2D,
    /// Two dimensions, more than one sample: an attachment to resolve.
    Texture2DMultisample,
    /// Six square faces, in the order +X, -X, +Y, -Y, +Z, -Z.
    Cube,
    /// Two dimensions, one sample, one or more array layers, sampled as a
    /// `sampler2DArray` whatever the layer count: an array of one layer is
    /// still an array to the shader. `flutter_gpu`'s `texture2DArray`; see
    /// [`emblema_hal::GpuSupport::texture_arrays`].
    Texture2DArray,
}

impl TextureType {
    /// The type at `flutter_gpu`'s index for it, or `None` past the end.
    ///
    /// Its fourth, `textureExternalOES`, is OpenGL ES's and nothing here.
    pub const fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::Texture2D),
            1 => Some(Self::Texture2DMultisample),
            2 => Some(Self::Cube),
            4 => Some(Self::Texture2DArray),
            _ => None,
        }
    }
}

/// What a texture is to be, as the arguments `flutter_gpu` makes one with.
///
/// Non-exhaustive, so that a field can be added in a minor release. Outside
/// this crate it is built from [`Self::sampled`], with any other field then
/// set on the result, since every field is public:
///
/// ```
/// use emblema_hal_vulkan::gpu::{PixelFormat, StorageMode, TextureDescriptor, TextureType};
///
/// let mut desc = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 256, 256);
/// desc.storage = StorageMode::DeviceTransient;
/// desc.ty = TextureType::Texture2DMultisample;
/// desc.sample_count = 4;
/// desc.render_target = true;
/// desc.shader_read = false;
/// assert_eq!(desc.mip_levels, 1);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct TextureDescriptor {
    pub storage: StorageMode,
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// 1, or 4 for a [`TextureType::Texture2DMultisample`].
    pub sample_count: u32,
    pub ty: TextureType,
    /// Drawn into: a color attachment, or depth/stencil by its format.
    pub render_target: bool,
    /// Sampled by a shader.
    pub shader_read: bool,
    /// Written by a shader as a storage image.
    pub shader_write: bool,
    /// Levels, the base included; at least 1.
    pub mip_levels: u32,
    /// Array layers of a [`TextureType::Texture2D`] or a
    /// [`TextureType::Texture2DArray`]; 1 for the others.
    pub layers: u32,
    /// Made holding zeros, in every level and slice, rather than undefined
    /// contents.
    ///
    /// Such a texture counts as written from the start: sampling it,
    /// loading it, copying from it or reading it back gives zeros where an
    /// unwritten one is refused. A color format is cleared to 0 in every
    /// channel, and a depth or stencil format to a depth of 0.0 and a
    /// stencil of 0.
    ///
    /// Off by default, since the clear is a full write of the texture's
    /// memory, which a tiling GPU on a board feels for a large texture that
    /// is always drawn before it is read. Refused for a transient texture,
    /// whose memory may never be backed, a multisampled one, a compressed
    /// format, which cannot be cleared, and a format the device cannot
    /// copy into ([`super::FormatSupport::transfer`]), which it cannot
    /// clear either.
    pub zeroed: bool,
}

impl TextureDescriptor {
    /// A sampled 2D texture of one level and one layer, in device-private
    /// memory: the start every other descriptor is built from outside this
    /// crate.
    pub const fn sampled(format: PixelFormat, width: u32, height: u32) -> Self {
        Self {
            storage: StorageMode::DevicePrivate,
            format,
            width,
            height,
            sample_count: 1,
            ty: TextureType::Texture2D,
            render_target: false,
            shader_read: true,
            shader_write: false,
            mip_levels: 1,
            layers: 1,
            zeroed: false,
        }
    }

    /// The most levels a texture this size can have: down to one texel on
    /// its longer side.
    pub const fn full_mip_count(width: u32, height: u32) -> u32 {
        let longest = if width > height { width } else { height };
        if longest == 0 {
            1
        } else {
            u32::BITS - longest.leading_zeros()
        }
    }

    /// The kind of view the texture is sampled through, which a shader's
    /// sampler has to declare.
    pub(crate) const fn sampled_shape(&self) -> super::shader::SampledShape {
        use super::shader::SampledShape;
        match self.ty {
            TextureType::Cube => SampledShape::Cube,
            TextureType::Texture2DArray => SampledShape::Array,
            TextureType::Texture2D if self.layers > 1 => SampledShape::Array,
            TextureType::Texture2D => SampledShape::Flat,
            // Never sampled; refused before the shape is asked for.
            TextureType::Texture2DMultisample => SampledShape::Other,
        }
    }

    /// The slices a write or a read addresses: a cube's six faces, or the
    /// array layers.
    pub const fn slice_count(&self) -> u32 {
        match self.ty {
            TextureType::Cube => 6,
            _ => self.layers,
        }
    }

    /// The size of `level`, each side halved per level and never below 1.
    pub const fn level_extent(&self, level: u32) -> (u32, u32) {
        let shift = if level < u32::BITS {
            level
        } else {
            u32::BITS - 1
        };
        let width = self.width >> shift;
        let height = self.height >> shift;
        (
            if width == 0 { 1 } else { width },
            if height == 0 { 1 } else { height },
        )
    }

    /// What is wrong with the descriptor on any device, if anything: the
    /// rules that are about the numbers and not about a driver.
    pub fn check_shape(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::Unsupported("a zero-sized texture"));
        }
        if self.mip_levels == 0 || self.layers == 0 {
            return Err(Error::Unsupported(
                "a texture with no mip levels or no layers",
            ));
        }
        let full = Self::full_mip_count(self.width, self.height);
        if self.mip_levels > full {
            return Err(Error::LimitExceeded {
                what: "texture mip levels",
                requested: u64::from(self.mip_levels),
                limit: u64::from(full),
            });
        }
        match (self.ty, self.sample_count) {
            (TextureType::Texture2DMultisample, 4) => {
                if self.mip_levels != 1 || self.layers != 1 {
                    return Err(Error::Unsupported(
                        "a multisampled texture with mip levels or layers",
                    ));
                }
                if !self.render_target || self.format.is_compressed() {
                    return Err(Error::Unsupported(
                        "a multisampled texture that is not a render target",
                    ));
                }
            }
            (TextureType::Texture2DMultisample, _) | (_, 4) => {
                return Err(Error::Unsupported(
                    "a sample count of 4 on anything but a multisampled texture, \
                     or a multisampled texture without it",
                ));
            }
            (_, 1) => {}
            _ => {
                return Err(Error::Unsupported("a sample count other than 1 or 4"));
            }
        }
        if self.ty == TextureType::Cube {
            if self.width != self.height {
                return Err(Error::Unsupported("a cube texture that is not square"));
            }
            if self.layers != 1 {
                return Err(Error::Unsupported("an array of cube textures"));
            }
        }
        if self.format.is_compressed() && (self.render_target || self.shader_write) {
            return Err(Error::Unsupported(
                "drawing into or writing a compressed texture from a shader",
            ));
        }
        if self.storage == StorageMode::DeviceTransient && (!self.render_target || self.shader_read)
        {
            return Err(Error::Unsupported(
                "a transient texture that is not only a render target; \
                 its contents do not outlive its pass",
            ));
        }
        if self.zeroed {
            if self.is_transient() {
                return Err(Error::Unsupported(
                    "a zeroed transient texture; its memory may never be backed",
                ));
            }
            if self.sample_count != 1 {
                return Err(Error::Unsupported("a zeroed multisampled texture"));
            }
            if self.format.is_compressed() {
                return Err(Error::Unsupported(
                    "a zeroed compressed texture; a compressed format cannot be cleared",
                ));
            }
        }
        Ok(())
    }

    /// Whether this is an attachment given memory that may never be backed.
    const fn is_transient(&self) -> bool {
        matches!(self.storage, StorageMode::DeviceTransient)
    }
}

/// Where a texture's memory came from.
#[derive(Debug)]
pub(crate) enum Memory {
    /// From the context's blocks.
    Pooled(Allocation),
    /// Its own, lazily allocated: a transient attachment's, which a tiling
    /// GPU never backs. Not counted in the context's memory use, since
    /// nothing may ever be committed to it.
    Lazy(vk::DeviceMemory),
}

/// A texture on the device, as `flutter_gpu`'s `Texture`.
///
/// Released with [`VulkanContext::gpu_destroy_texture`].
#[derive(Debug)]
pub struct Texture {
    pub(crate) image: vk::Image,
    /// `None` only once destroyed.
    memory: Option<Memory>,
    pub(crate) desc: TextureDescriptor,
    /// The layout the whole image is in, and which of its levels and
    /// slices have been written. One layout for every level and layer:
    /// nothing here needs two at once, and one is what a later transition
    /// can be told to come from.
    pub(crate) layout: Layout,
    /// The recordings that attached or sampled it and are not over.
    pub(crate) users: super::program::Users,
    /// The views it has been attached and sampled through, kept for the
    /// next pass or draw that asks for the same.
    pub(crate) views: std::cell::RefCell<Views>,
    /// The device that made it; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
}

/// The image views made of a texture, each made the first time a pass or a
/// draw needs it and destroyed with the texture.
///
/// Kept, and not made for each pass, because making one is not free and on
/// one driver is not even prompt: lavapipe makes an image view under the
/// lock its queue thread draws with, so a pass begun while an earlier
/// submission was drawing waited for all of that drawing (#405). A pass
/// that attaches what an earlier one attached now makes nothing.
///
/// At most one for each level and slice and one for sampling, so a texture
/// holds no more than it has subresources.
#[derive(Debug, Default)]
pub(crate) struct Views {
    /// One level and one slice, as a pass attaches it.
    attached: Vec<(u32, u32, vk::ImageView)>,
    /// Every level and slice, as a draw samples it.
    sampled: Option<vk::ImageView>,
}

impl Views {
    pub(crate) fn attached(&self, level: u32, slice: u32) -> Option<vk::ImageView> {
        self.attached
            .iter()
            .find(|(l, s, _)| (*l, *s) == (level, slice))
            .map(|(_, _, view)| *view)
    }

    pub(crate) fn keep_attached(&mut self, level: u32, slice: u32, view: vk::ImageView) {
        self.attached.push((level, slice, view));
    }

    pub(crate) fn sampled(&self) -> Option<vk::ImageView> {
        self.sampled
    }

    pub(crate) fn keep_sampled(&mut self, view: vk::ImageView) {
        self.sampled = Some(view);
    }

    /// Whether a pass has attached the texture, and so a framebuffer may
    /// name one of these.
    fn any_attached(&self) -> bool {
        !self.attached.is_empty()
    }

    /// Every view, to be destroyed.
    fn into_all(self) -> Vec<vk::ImageView> {
        self.attached
            .into_iter()
            .map(|(_, _, view)| view)
            .chain(self.sampled)
            .collect()
    }
}

/// The layout a texture is tracked as being in, and which of its levels
/// and slices hold something: one bit each, set by a write, a copy into it
/// or a pass that stores to it, and never cleared while the texture lives.
/// A texture made zeroed has every bit set from the start; the bits of the
/// last word past its levels and slices are set with them and never read.
///
/// Shared, so that a recording can keep hold of it: a recording moves the
/// tracked layout and sets bits as it records, and one that is given up has
/// to put both back, whether or not the texture is still around to be told.
#[derive(Debug, Clone)]
pub(crate) struct Layout(Arc<Tracked>);

#[derive(Debug)]
struct Tracked {
    layout: AtomicI32,
    /// Level `l`, slice `s` is bit `l * slices + s`.
    written: Box<[AtomicU64]>,
    slices: u32,
}

/// What a [`Layout`] held, to be put back.
#[derive(Debug)]
pub(crate) struct Snapshot {
    layout: vk::ImageLayout,
    written: Vec<u64>,
}

impl Layout {
    fn new(levels: u32, slices: u32) -> Self {
        let bits = levels as usize * slices as usize;
        Self(Arc::new(Tracked {
            layout: AtomicI32::new(vk::ImageLayout::UNDEFINED.as_raw()),
            written: (0..bits.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            slices,
        }))
    }

    pub(crate) fn get(&self) -> vk::ImageLayout {
        vk::ImageLayout::from_raw(self.0.layout.load(Ordering::Relaxed))
    }

    pub(crate) fn set(&self, layout: vk::ImageLayout) {
        self.0.layout.store(layout.as_raw(), Ordering::Relaxed);
    }

    /// The word and the bit of `level`, `slice`, which the caller has
    /// checked the texture has.
    fn bit(&self, level: u32, slice: u32) -> (usize, u64) {
        let index = level as usize * self.0.slices as usize + slice as usize;
        (index / 64, 1 << (index % 64))
    }

    /// Whether anything has written `level`, `slice`.
    pub(crate) fn written(&self, level: u32, slice: u32) -> bool {
        let (word, bit) = self.bit(level, slice);
        self.0.written[word].load(Ordering::Relaxed) & bit != 0
    }

    /// Every level and slice has been written, or will have been once the
    /// clear already submitted runs.
    fn mark_all_written(&self) {
        for word in self.0.written.iter() {
            word.store(u64::MAX, Ordering::Relaxed);
        }
    }

    /// `level`, `slice` has been written, or will have been once what is
    /// being recorded runs.
    pub(crate) fn mark_written(&self, level: u32, slice: u32) {
        let (word, bit) = self.bit(level, slice);
        self.0.written[word].fetch_or(bit, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            layout: self.get(),
            written: self
                .0
                .written
                .iter()
                .map(|word| word.load(Ordering::Relaxed))
                .collect(),
        }
    }

    pub(crate) fn restore(&self, snapshot: &Snapshot) {
        self.set(snapshot.layout);
        for (word, held) in self.0.written.iter().zip(&snapshot.written) {
            word.store(*held, Ordering::Relaxed);
        }
    }

    /// Whether this is the same texture's layout as `other`.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Texture {
    /// What it was made as.
    pub fn descriptor(&self) -> &TextureDescriptor {
        &self.desc
    }

    /// The Vulkan handle, for a caller recording its own commands.
    pub fn raw(&self) -> vk::Image {
        self.image
    }

    /// Whether its memory is lazily allocated, and so may be unbacked.
    pub fn is_lazily_allocated(&self) -> bool {
        matches!(self.memory, Some(Memory::Lazy(_)))
    }

    /// The level and slice as an error when the texture has no such one,
    /// and otherwise the level's extent and its size in bytes.
    fn check_slice(&self, level: u32, slice: u32) -> Result<((u32, u32), u64)> {
        if level >= self.desc.mip_levels {
            return Err(Error::LimitExceeded {
                what: "texture mip level",
                requested: u64::from(level),
                limit: u64::from(self.desc.mip_levels - 1),
            });
        }
        if slice >= self.desc.slice_count() {
            return Err(Error::LimitExceeded {
                what: "texture slice",
                requested: u64::from(slice),
                limit: u64::from(self.desc.slice_count() - 1),
            });
        }
        if self.desc.sample_count != 1 || self.desc.is_transient() {
            return Err(Error::Unsupported(
                "copying to or from a multisampled or transient texture",
            ));
        }
        let (width, height) = self.desc.level_extent(level);
        let size = self
            .desc
            .format
            .level_size(width, height)
            .ok_or(Error::Unsupported(
                "copying a combined depth and stencil texture as bytes",
            ))?;
        Ok(((width, height), size))
    }
}

/// How many texture writes and clears, and other submissions the context
/// has taken over, wait for the device at once before another write or
/// zeroed texture waits for the oldest. Each write holds a copy of what was
/// written until the device has run it.
pub const MAX_PENDING_WRITES: usize = 64;

/// The accesses a layout stands for, as either side of a transition.
fn access(layout: vk::ImageLayout) -> vk::AccessFlags {
    match layout {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => vk::AccessFlags::TRANSFER_WRITE,
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => vk::AccessFlags::TRANSFER_READ,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => vk::AccessFlags::SHADER_READ,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => {
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
        }
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => {
            vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
        }
        _ => vk::AccessFlags::empty(),
    }
}

impl VulkanContext {
    /// Make a texture.
    ///
    /// Refused, with what was wrong, when the descriptor contradicts itself
    /// ([`TextureDescriptor::check_shape`]), is larger than the device
    /// allows, or asks for a use the device does not offer for the format
    /// ([`Self::gpu_format_support`]). Its contents are undefined until
    /// written or drawn, unless it is made [`TextureDescriptor::zeroed`]:
    /// then a clear of every level and slice goes on the queue, not waited
    /// for, ahead of whatever is submitted next, as a
    /// [`Self::gpu_write_texture`] does. Like a write, it counts toward
    /// [`MAX_PENDING_WRITES`]: past that, making a zeroed texture first
    /// waits for the oldest, up to [`super::RETIRE_TIMEOUT`], and is
    /// refused with [`Error::Timeout`] if the device has not run it by
    /// then.
    pub fn gpu_create_texture(&mut self, desc: &TextureDescriptor) -> Result<Texture> {
        self.alive()?;
        desc.check_shape()?;
        self.ready_for_lost_barriers()?;
        let limits = *self.limits();
        let max_side = match desc.ty {
            TextureType::Cube => limits.max_image_dimension_cube,
            _ => limits.max_image_dimension2_d,
        };
        let longest = desc.width.max(desc.height);
        if longest > max_side {
            return Err(Error::LimitExceeded {
                what: "texture dimension",
                requested: u64::from(longest),
                limit: u64::from(max_side),
            });
        }
        if desc.layers > limits.max_image_array_layers {
            return Err(Error::LimitExceeded {
                what: "texture layers",
                requested: u64::from(desc.layers),
                limit: u64::from(limits.max_image_array_layers),
            });
        }
        if !self
            .capabilities()
            .sample_counts
            .supports(desc.sample_count)
        {
            return Err(Error::Unsupported(
                "this sample count; the device has no such attachment",
            ));
        }

        let support = self.gpu_format_support(desc.format);
        let depth_stencil = desc.format.is_depth_stencil();
        if desc.shader_read && !support.sampled {
            return Err(Error::Unsupported(
                "sampling this format; the device cannot",
            ));
        }
        if desc.render_target
            && !(if depth_stencil {
                support.depth_stencil_target
            } else {
                support.color_target
            })
        {
            return Err(Error::Unsupported(
                "drawing into this format; the device cannot",
            ));
        }
        if desc.zeroed && !support.transfer {
            return Err(Error::Unsupported(
                "zeroing this format; the device cannot clear it",
            ));
        }
        if !(desc.shader_read || desc.render_target || desc.shader_write || support.transfer) {
            return Err(Error::Unsupported(
                "this format; the device has no use for it",
            ));
        }

        // Room for the clear, made before anything is allocated, so that a
        // device too far behind refuses the texture without making it.
        if desc.zeroed {
            self.gpu_reap();
            self.gpu_make_room()?;
        }

        let mut usage = vk::ImageUsageFlags::empty();
        if desc.is_transient() {
            usage |= vk::ImageUsageFlags::TRANSIENT_ATTACHMENT;
        } else {
            usage |= vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        }
        if desc.shader_read {
            usage |= vk::ImageUsageFlags::SAMPLED;
        }
        if desc.shader_write {
            usage |= vk::ImageUsageFlags::STORAGE;
        }
        if desc.render_target {
            usage |= if depth_stencil {
                vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
            } else {
                vk::ImageUsageFlags::COLOR_ATTACHMENT
            };
        }
        let (flags, layers) = match desc.ty {
            TextureType::Cube => (vk::ImageCreateFlags::CUBE_COMPATIBLE, 6),
            _ => (vk::ImageCreateFlags::empty(), desc.layers),
        };

        // Asked of the device as a whole: a format can list a use and still
        // not allow it at this size, sample count or with a storage bit.
        let allowed = unsafe {
            self.raw_instance()
                .get_physical_device_image_format_properties(
                    self.raw_physical_device(),
                    desc.format.vk(),
                    vk::ImageType::TYPE_2D,
                    vk::ImageTiling::OPTIMAL,
                    usage,
                    flags,
                )
        }
        .map_err(|_| {
            Error::Unsupported("this combination of format and uses; the device refuses it")
        })?;
        if desc.mip_levels > allowed.max_mip_levels
            || layers > allowed.max_array_layers
            || !allowed
                .sample_counts
                .contains(vk::SampleCountFlags::from_raw(desc.sample_count))
        {
            return Err(Error::Unsupported(
                "this many levels, layers or samples of this format; the device refuses it",
            ));
        }

        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(desc.format.vk())
            .extent(vk::Extent3D {
                width: desc.width,
                height: desc.height,
                depth: 1,
            })
            .mip_levels(desc.mip_levels)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::from_raw(desc.sample_count))
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let device = self.raw_device().clone();
        let image = unsafe { device.create_image(&info, None) }
            .map_err(|e| backend_err("create_image", e))?;
        let requirements = unsafe { device.get_image_memory_requirements(image) };

        let memory = match self.bind_texture_memory(image, requirements, desc.is_transient()) {
            Ok(memory) => memory,
            Err(e) => {
                // SAFETY: made above and bound to nothing that survived.
                unsafe { device.destroy_image(image, None) };
                return Err(e);
            }
        };
        let texture = Texture {
            generation: self.generation.clone(),
            image,
            memory: Some(memory),
            desc: *desc,
            layout: Layout::new(desc.mip_levels, desc.slice_count()),
            users: super::program::Users::default(),
            views: std::cell::RefCell::default(),
        };
        if desc.zeroed {
            if let Err(e) = self.gpu_zero(&texture) {
                self.gpu_destroy_texture(texture);
                return Err(e);
            }
        }
        Ok(texture)
    }

    /// Clear every level and slice of a texture just made to zero, and count
    /// them written. On the queue and not waited for, as a write is; the
    /// context keeps the commands until the device has run them. The
    /// caller has made room for it ([`Self::gpu_make_room`]).
    fn gpu_zero(&mut self, texture: &Texture) -> Result<()> {
        let range = vk::ImageSubresourceRange {
            aspect_mask: texture.desc.format.aspects(),
            base_mip_level: 0,
            level_count: vk::REMAINING_MIP_LEVELS,
            base_array_layer: 0,
            layer_count: vk::REMAINING_ARRAY_LAYERS,
        };
        let before = texture.layout.get();
        let submitted = self.begin_one_shot().and_then(|cmd| {
            self.gpu_transition(cmd, texture, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            // SAFETY: the image was made with `TRANSFER_DST` usage (every
            // texture that is not transient is), it is in the layout named,
            // the range is every level and layer of the aspects its format
            // has, and the format is not compressed (`check_shape`).
            unsafe {
                if texture.desc.format.is_depth_stencil() {
                    self.raw_device().cmd_clear_depth_stencil_image(
                        cmd,
                        texture.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &vk::ClearDepthStencilValue {
                            depth: 0.0,
                            stencil: 0,
                        },
                        &[range],
                    );
                } else {
                    // All zero bits, which is zero read as floats, signed
                    // or unsigned integers alike.
                    self.raw_device().cmd_clear_color_image(
                        cmd,
                        texture.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &vk::ClearColorValue::default(),
                        &[range],
                    );
                }
            }
            self.gpu_transition(cmd, texture, super::pass::rest_layout(texture));
            match self.submit_one_shot_deferred(cmd) {
                Ok(fence) => Ok((cmd, fence)),
                Err(e) => {
                    self.free_one_shot(cmd);
                    Err(e)
                }
            }
        });
        match submitted {
            Ok((cmd, fence)) => {
                let serial = self.gpu.begin_submitted();
                texture.users.mark(serial);
                self.gpu
                    .adopted
                    .push(super::pass::Work::submitted(serial, cmd, fence));
                texture.layout.mark_all_written();
                Ok(())
            }
            Err(e) => {
                texture.layout.set(before);
                Err(e)
            }
        }
    }

    /// Give `image` memory: lazily allocated for a transient attachment
    /// where a type that fits it is, from the blocks otherwise.
    fn bind_texture_memory(
        &mut self,
        image: vk::Image,
        requirements: vk::MemoryRequirements,
        transient: bool,
    ) -> Result<Memory> {
        let device = self.raw_device().clone();
        if transient {
            let types = unsafe {
                self.raw_instance()
                    .get_physical_device_memory_properties(self.raw_physical_device())
            };
            let lazy = types
                .memory_types_as_slice()
                .iter()
                .enumerate()
                .find(|(index, ty)| {
                    requirements.memory_type_bits & (1 << index) != 0
                        && ty
                            .property_flags
                            .contains(vk::MemoryPropertyFlags::LAZILY_ALLOCATED)
                })
                .map(|(index, _)| index as u32);
            if let Some(index) = lazy {
                let info = vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(index);
                let memory = unsafe { device.allocate_memory(&info, None) }.map_err(|e| {
                    Error::OutOfMemory {
                        what: "transient texture memory",
                    }
                    .with_detail(e)
                })?;
                if let Err(e) = unsafe { device.bind_image_memory(image, memory, 0) } {
                    // SAFETY: bound to nothing.
                    unsafe { device.free_memory(memory, None) };
                    return Err(backend_err("bind_image_memory", e));
                }
                return Ok(Memory::Lazy(memory));
            }
        }
        let allocation = self
            .allocate(&AllocationCreateDesc {
                name: "gpu texture",
                requirements,
                location: MemoryLocation::GpuOnly,
                linear: false,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| {
                Error::OutOfMemory {
                    what: "gpu texture memory",
                }
                .with_detail(e)
            })?;
        if let Err(e) =
            unsafe { device.bind_image_memory(image, allocation.memory(), allocation.offset()) }
        {
            let _ = self.free(allocation, MemoryLocation::GpuOnly);
            return Err(backend_err("bind_image_memory", e));
        }
        Ok(Memory::Pooled(allocation))
    }

    /// Record a transition of the whole image to `layout`, and track it.
    pub(crate) fn gpu_transition(
        &self,
        cmd: vk::CommandBuffer,
        texture: &Texture,
        layout: vk::ImageLayout,
    ) {
        let old = texture.layout.get();
        if old == layout {
            return;
        }
        let barrier = vk::ImageMemoryBarrier::default()
            .old_layout(old)
            .new_layout(layout)
            .src_access_mask(access(old))
            .dst_access_mask(access(layout))
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(texture.image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: texture.desc.format.aspects(),
                base_mip_level: 0,
                level_count: vk::REMAINING_MIP_LEVELS,
                base_array_layer: 0,
                layer_count: vk::REMAINING_ARRAY_LAYERS,
            });
        // Every stage on both sides: these are setup copies that wait for
        // the device, not a frame's, so nothing is gained by naming fewer.
        unsafe {
            self.raw_device().cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
        texture.layout.set(layout);
    }

    /// The one subresource a copy addresses.
    fn copy_region(
        texture: &Texture,
        level: u32,
        slice: u32,
        extent: (u32, u32),
    ) -> vk::BufferImageCopy {
        vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: texture.desc.format.aspects(),
                mip_level: level,
                base_array_layer: slice,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width: extent.0,
                height: extent.1,
                depth: 1,
            })
    }

    /// Replace one level of one slice with `bytes`.
    ///
    /// `bytes` is exactly that level's size
    /// ([`PixelFormat::level_size`] of [`TextureDescriptor::level_extent`]),
    /// rows from the top, and anything else is refused. The other levels
    /// and slices keep what they held.
    ///
    /// Not waited for, as `flutter_gpu`'s `Texture.overwrite` is not: the
    /// copy goes on the queue, behind whatever is already there and ahead
    /// of whatever is submitted next, and the context releases what it
    /// used once the device has run it. A texture that is rewritten while
    /// a frame is still being drawn, as a video's is, does not hold up the
    /// caller for that frame. Nothing reports a device lost while the copy
    /// waited; whatever is asked of the device next fails for the same
    /// reason, and says so.
    ///
    /// No more than [`MAX_PENDING_WRITES`] wait at once. One more waits for
    /// the oldest first, up to [`super::RETIRE_TIMEOUT`], so that a burst of
    /// writes to a slow device holds a bounded number of copies of what was
    /// written.
    pub fn gpu_write_texture(
        &mut self,
        texture: &Texture,
        level: u32,
        slice: u32,
        bytes: &[u8],
    ) -> Result<()> {
        self.alive()?;
        self.owns(texture)?;
        self.gpu_reap();
        let (extent, size) = texture.check_slice(level, slice)?;
        self.check_not_recording(texture)?;
        self.gpu_make_room()?;
        if bytes.len() as u64 != size {
            return Err(Error::LimitExceeded {
                what: "bytes for a texture level, which takes exactly its size",
                requested: bytes.len() as u64,
                limit: size,
            });
        }
        let mut staging = self.gpu_create_buffer(StorageMode::HostVisible, size)?;
        let before = texture.layout.get();
        let submitted = self
            .gpu_write_buffer(&mut staging, 0, bytes)
            .and_then(|()| self.begin_one_shot())
            .and_then(|cmd| {
                self.gpu_transition(cmd, texture, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
                // SAFETY: the buffer holds `size` bytes, the region is one
                // level of one layer the texture has, and the image is in
                // the layout named.
                unsafe {
                    self.raw_device().cmd_copy_buffer_to_image(
                        cmd,
                        staging.buffer,
                        texture.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[Self::copy_region(texture, level, slice, extent)],
                    );
                }
                self.gpu_transition(cmd, texture, super::pass::rest_layout(texture));
                match self.submit_one_shot_deferred(cmd) {
                    Ok(fence) => Ok((cmd, fence)),
                    Err(e) => {
                        self.free_one_shot(cmd);
                        Err(e)
                    }
                }
            });
        match submitted {
            Ok((cmd, fence)) => {
                // The copy uses both until the device has run it, and the
                // context is who waits for that.
                let serial = self.gpu.begin_submitted();
                texture.users.mark(serial);
                staging.uses.mark(serial, 0, size);
                self.gpu
                    .adopted
                    .push(super::pass::Work::submitted(serial, cmd, fence));
                self.gpu_destroy_buffer(staging);
                texture.layout.mark_written(level, slice);
                Ok(())
            }
            Err(e) => {
                // Nothing reached the queue: the texture is where it was.
                texture.layout.set(before);
                self.gpu_destroy_buffer(staging);
                Err(e)
            }
        }
    }

    /// Read one level of one slice back, rows from the top.
    ///
    /// Waits for the device, up to [`super::RETIRE_TIMEOUT`]. Refused when
    /// nothing has written that level and slice: written by
    /// [`Self::gpu_write_texture`], copied into, or stored to by a pass, or
    /// the texture made [`TextureDescriptor::zeroed`].
    pub fn gpu_read_texture(
        &mut self,
        texture: &Texture,
        level: u32,
        slice: u32,
    ) -> Result<Vec<u8>> {
        self.alive()?;
        self.owns(texture)?;
        let (extent, size) = texture.check_slice(level, slice)?;
        self.check_not_recording(texture)?;
        if !texture.layout.written(level, slice) {
            return Err(Error::Unsupported(
                "reading a level or slice nothing has written; its contents are undefined",
            ));
        }
        let staging = self.gpu_create_buffer(StorageMode::HostVisible, size)?;
        let before = texture.layout.get();
        let submitted = self.begin_after_deferred().and_then(|cmd| {
            self.gpu_transition(cmd, texture, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            // SAFETY: as for the write, with the roles reversed.
            unsafe {
                self.raw_device().cmd_copy_image_to_buffer(
                    cmd,
                    texture.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    staging.buffer,
                    &[Self::copy_region(texture, level, slice, extent)],
                );
            }
            self.gpu_transition(cmd, texture, before);
            match self.submit_one_shot_deferred(cmd) {
                Ok(fence) => Ok((cmd, fence)),
                Err(e) => {
                    self.free_one_shot(cmd);
                    Err(e)
                }
            }
        });
        let (cmd, fence) = match submitted {
            Ok(submitted) => submitted,
            Err(e) => {
                self.gpu_destroy_buffer(staging);
                return Err(e);
            }
        };
        // Waited for, since the bytes are what was asked for, and for no
        // longer than a retire waits: a read queued behind a submission
        // that never ends is a timeout and not a caller that never returns.
        match self.fence_signaled(fence, super::RETIRE_TIMEOUT) {
            Ok(true) => {
                self.destroy_fence(fence);
                self.free_one_shot(cmd);
                let read = self.gpu_read_buffer(&staging, 0, size);
                self.gpu_destroy_buffer(staging);
                read
            }
            Err(Error::DeviceLost) => {
                // A lost device has finished everything.
                self.destroy_fence(fence);
                self.free_one_shot(cmd);
                self.gpu_destroy_buffer(staging);
                Err(Error::DeviceLost)
            }
            unfinished => {
                // Not known to be over: the context keeps what the copy
                // uses until it is.
                let serial = self.gpu.begin_submitted();
                texture.users.mark(serial);
                staging.uses.mark(serial, 0, size);
                self.gpu
                    .adopted
                    .push(super::pass::Work::submitted(serial, cmd, fence));
                self.gpu_destroy_buffer(staging);
                Err(match unfinished {
                    Err(e) => e,
                    _ => Error::Timeout {
                        what: "a texture read to finish",
                    },
                })
            }
        }
    }

    /// Release a texture and its memory, with the views passes and draws
    /// made of it and the framebuffers of those passes.
    ///
    /// At once where nothing unfinished uses it, and when the last recording
    /// or submission that does is over otherwise.
    ///
    /// A texture that was attached to a pass or sampled has views to
    /// destroy, and lavapipe, measured at Mesa 26.2, does not destroy one
    /// until its queue thread has finished drawing: so there this waits for
    /// whatever submission is drawing, though it is not one that uses the
    /// texture (#410). Where the release is put off, it is made by whichever
    /// call next finds the texture's last submission over, which may be any
    /// call on the context, and by the code that call waits the same way;
    /// that was not timed. A texture never attached or sampled has no
    /// view, and does not wait. Nor did a texture with views and no
    /// unfinished user on lavapipe built from Mesa main at 3cab3758, after
    /// 26.2.
    pub fn gpu_destroy_texture(&mut self, mut texture: Texture) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&texture) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).gpu_destroy_texture(texture);
                self.prune_retired();
                return;
            }
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        self.release_finished();
        // A pass that samples it may be recorded and not have run.
        if self.recorded_uses(texture.image) {
            let _ = self.finish_recorded();
        }
        self.gpu_reap();
        let Some(memory) = texture.memory.take() else {
            return;
        };
        // Its views go with it, and before them every framebuffer made of
        // one. Taken out of the table now, whenever they are destroyed: a
        // view made later may be given the handle one of these had, and
        // must not find a framebuffer under it.
        let views = texture.views.take();
        let framebuffers = if views.any_attached() {
            let views = views.attached.iter().map(|(_, _, view)| *view);
            self.gpu.forget_framebuffers(&views.collect::<Vec<_>>())
        } else {
            Vec::new()
        };
        let dead = super::program::Dead::Texture {
            image: texture.image,
            memory,
            views: views.into_all(),
            framebuffers,
        };
        self.gpu_bury_or_release(texture.users.live(&self.gpu), dead);
    }

    /// Refuse a copy to or from a texture that a recording not yet
    /// submitted uses.
    ///
    /// The recording has put the texture's layout into its commands as it
    /// was when they were recorded. A copy made now runs before those
    /// commands do and leaves the texture in another, so they would run
    /// against a layout they do not name. Once the recording is submitted
    /// the queue orders the two, and the copy is allowed.
    fn check_not_recording(&self, texture: &Texture) -> Result<()> {
        if texture.users.recording(&self.gpu) {
            Err(Error::Unsupported(
                "copying to or from a texture that a recording not yet submitted uses",
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> TextureDescriptor {
        TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 64, 32)
    }

    /// A chain runs down to one texel on the longer side, and a level never
    /// has a side of zero.
    #[test]
    fn a_mip_chain_ends_at_one_texel() {
        assert_eq!(TextureDescriptor::full_mip_count(64, 32), 7);
        assert_eq!(TextureDescriptor::full_mip_count(1, 1), 1);
        assert_eq!(TextureDescriptor::full_mip_count(5, 3), 3);
        let desc = base();
        assert_eq!(desc.level_extent(0), (64, 32));
        assert_eq!(desc.level_extent(5), (2, 1));
        assert_eq!(desc.level_extent(6), (1, 1));
        assert_eq!(desc.level_extent(40), (1, 1));
    }

    /// Each rule about a descriptor's own numbers refuses the descriptor
    /// that breaks it, and passes the one that keeps it.
    #[test]
    fn a_descriptor_that_contradicts_itself_is_refused() {
        assert!(base().check_shape().is_ok());
        let refused = |change: fn(&mut TextureDescriptor)| {
            let mut desc = base();
            change(&mut desc);
            desc.check_shape().is_err()
        };
        assert!(refused(|d| d.width = 0));
        assert!(refused(|d| d.mip_levels = 0));
        assert!(refused(|d| d.layers = 0));
        assert!(refused(|d| d.mip_levels = 8));
        assert!(!refused(|d| d.mip_levels = 7));
        assert!(refused(|d| d.sample_count = 2));
        // Four samples only as a multisampled render target of one level.
        assert!(refused(|d| d.sample_count = 4));
        assert!(refused(|d| d.ty = TextureType::Texture2DMultisample));
        assert!(refused(|d| {
            d.ty = TextureType::Texture2DMultisample;
            d.sample_count = 4;
        }));
        assert!(!refused(|d| {
            d.ty = TextureType::Texture2DMultisample;
            d.sample_count = 4;
            d.render_target = true;
        }));
        assert!(refused(|d| {
            d.ty = TextureType::Texture2DMultisample;
            d.sample_count = 4;
            d.render_target = true;
            d.mip_levels = 2;
        }));
        // A cube is square and is not an array.
        assert!(refused(|d| d.ty = TextureType::Cube));
        assert!(!refused(|d| {
            d.ty = TextureType::Cube;
            d.height = 64;
        }));
        assert!(refused(|d| {
            d.ty = TextureType::Cube;
            d.height = 64;
            d.layers = 2;
        }));
        assert!(refused(|d| {
            d.format = PixelFormat::Bc1RgbaUnorm;
            d.render_target = true;
        }));
        // Zeroed is anything that can be cleared: not transient, not
        // multisampled, not compressed.
        assert!(!refused(|d| d.zeroed = true));
        assert!(refused(|d| {
            d.zeroed = true;
            d.storage = StorageMode::DeviceTransient;
            d.render_target = true;
            d.shader_read = false;
        }));
        assert!(refused(|d| {
            d.zeroed = true;
            d.ty = TextureType::Texture2DMultisample;
            d.sample_count = 4;
            d.render_target = true;
        }));
        assert!(refused(|d| {
            d.zeroed = true;
            d.format = PixelFormat::Bc1RgbaUnorm;
        }));
        // Transient is a render target nothing samples.
        assert!(refused(|d| d.storage = StorageMode::DeviceTransient));
        assert!(!refused(|d| {
            d.storage = StorageMode::DeviceTransient;
            d.render_target = true;
            d.shader_read = false;
        }));
    }

    /// `flutter_gpu`'s fifth type is an array, whatever its layer count, and
    /// its fourth is nothing here.
    #[test]
    fn flutter_gpu_types_map_to_their_own() {
        assert_eq!(TextureType::from_index(0), Some(TextureType::Texture2D));
        assert_eq!(TextureType::from_index(3), None);
        assert_eq!(
            TextureType::from_index(4),
            Some(TextureType::Texture2DArray)
        );
        assert_eq!(TextureType::from_index(5), None);
        let mut desc = base();
        desc.ty = TextureType::Texture2DArray;
        assert!(desc.check_shape().is_ok(), "an array of one layer");
        desc.layers = 3;
        assert!(desc.check_shape().is_ok());
        assert_eq!(desc.slice_count(), 3);
    }

    /// A cube addresses six slices and an array its layers.
    #[test]
    fn slices_are_faces_or_layers() {
        let mut desc = base();
        assert_eq!(desc.slice_count(), 1);
        desc.layers = 5;
        assert_eq!(desc.slice_count(), 5);
        desc.layers = 1;
        desc.ty = TextureType::Cube;
        assert_eq!(desc.slice_count(), 6);
    }
}
