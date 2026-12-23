//! Programs: a vertex and fragment pair with the layout of what they read,
//! and the pipelines built from one as draws ask for them.

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ffi::CString;
use std::hash::{Hash, Hasher};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, Weak};

use ash::vk;
use emblema_hal::{Error, Result};

use super::job::RenderPass;
use super::shader::Module;
use super::state::{ColorBlend, DrawState, SamplerDescriptor, StencilFace};
use super::Shader;
use super::ShaderStage;
use crate::owner::DeviceOwner;
use crate::resource::backend_err;
use crate::VulkanContext;

/// The type of one vertex attribute: 32-bit components, one to four.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VertexFormat {
    Float1,
    Float2,
    Float3,
    Float4,
    Int1,
    Int2,
    Int3,
    Int4,
    Uint1,
    Uint2,
    Uint3,
    Uint4,
}

impl VertexFormat {
    /// Bytes one attribute of this format takes.
    pub const fn size(self) -> u32 {
        4 * match self {
            Self::Float1 | Self::Int1 | Self::Uint1 => 1,
            Self::Float2 | Self::Int2 | Self::Uint2 => 2,
            Self::Float3 | Self::Int3 | Self::Uint3 => 3,
            Self::Float4 | Self::Int4 | Self::Uint4 => 4,
        }
    }

    pub(crate) const fn vk(self) -> vk::Format {
        match self {
            Self::Float1 => vk::Format::R32_SFLOAT,
            Self::Float2 => vk::Format::R32G32_SFLOAT,
            Self::Float3 => vk::Format::R32G32B32_SFLOAT,
            Self::Float4 => vk::Format::R32G32B32A32_SFLOAT,
            Self::Int1 => vk::Format::R32_SINT,
            Self::Int2 => vk::Format::R32G32_SINT,
            Self::Int3 => vk::Format::R32G32B32_SINT,
            Self::Int4 => vk::Format::R32G32B32A32_SINT,
            Self::Uint1 => vk::Format::R32_UINT,
            Self::Uint2 => vk::Format::R32G32_UINT,
            Self::Uint3 => vk::Format::R32G32B32_UINT,
            Self::Uint4 => vk::Format::R32G32B32A32_UINT,
        }
    }
}

/// One input of the vertex stage: where in which buffer it is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    /// The shader's `location`.
    pub location: u32,
    /// Which [`VertexBufferLayout`] it is read from, by its `binding`.
    pub binding: u32,
    pub format: VertexFormat,
    /// Bytes from the start of a vertex.
    pub offset: u32,
}

/// How often a vertex buffer moves on to its next element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VertexStep {
    /// Once a vertex: the buffer is read at the vertex index.
    #[default]
    Vertex,
    /// Once an instance: every vertex of an instance reads the same element,
    /// at the instance index. Flutter GPU's `VertexStepMode.instance`.
    Instance,
}

impl VertexStep {
    pub(crate) const fn vk(self) -> vk::VertexInputRate {
        match self {
            Self::Vertex => vk::VertexInputRate::VERTEX,
            Self::Instance => vk::VertexInputRate::INSTANCE,
        }
    }
}

/// One vertex buffer slot: the bytes from one element to the next, and
/// whether an element is a vertex's or an instance's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VertexBufferLayout {
    pub binding: u32,
    pub stride: u32,
    pub step: VertexStep,
}

/// What a program's vertex stage reads, and from where.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct VertexLayout {
    pub buffers: Vec<VertexBufferLayout>,
    pub attributes: Vec<VertexAttribute>,
}

impl VertexLayout {
    /// What is wrong with the layout, if anything: an attribute read from a
    /// buffer the layout does not have or past the end of a vertex, a stride
    /// of zero, a location or a binding named twice.
    pub fn check(&self) -> Result<()> {
        for (index, buffer) in self.buffers.iter().enumerate() {
            if buffer.stride == 0 {
                return Err(Error::Unsupported("a vertex buffer with a stride of zero"));
            }
            if self.buffers[..index]
                .iter()
                .any(|b| b.binding == buffer.binding)
            {
                return Err(Error::Unsupported("a vertex buffer binding named twice"));
            }
        }
        for (index, attribute) in self.attributes.iter().enumerate() {
            let Some(buffer) = self.buffers.iter().find(|b| b.binding == attribute.binding) else {
                return Err(Error::Unsupported(
                    "a vertex attribute read from a buffer the layout does not have",
                ));
            };
            let end = attribute.offset.checked_add(attribute.format.size());
            if end.is_none_or(|end| end > buffer.stride) {
                return Err(Error::LimitExceeded {
                    what: "a vertex attribute's end, which must be inside one vertex",
                    requested: u64::from(attribute.offset) + u64::from(attribute.format.size()),
                    limit: u64::from(buffer.stride),
                });
            }
            if self.attributes[..index]
                .iter()
                .any(|a| a.location == attribute.location)
            {
                return Err(Error::Unsupported(
                    "a vertex attribute location named twice",
                ));
            }
        }
        Ok(())
    }

    /// What is longer in the layout than a device takes, if anything:
    /// `max_stride` and `max_offset` are its `maxVertexInputBindingStride`
    /// and `maxVertexInputAttributeOffset`, the longest it does take.
    pub(crate) fn check_reach(&self, max_stride: u32, max_offset: u32) -> Result<()> {
        if let Some(buffer) = self.buffers.iter().find(|b| b.stride > max_stride) {
            return Err(Error::LimitExceeded {
                what: "a vertex buffer's stride",
                requested: u64::from(buffer.stride),
                limit: u64::from(max_stride),
            });
        }
        if let Some(attribute) = self.attributes.iter().find(|a| a.offset > max_offset) {
            return Err(Error::LimitExceeded {
                what: "a vertex attribute's offset",
                requested: u64::from(attribute.offset),
                limit: u64::from(max_offset),
            });
        }
        Ok(())
    }

    /// The stride of the buffer at `binding`, if the layout has one.
    pub fn stride(&self, binding: u32) -> Option<u32> {
        self.buffer(binding).map(|b| b.stride)
    }

    /// The buffer at `binding`, if the layout has one.
    pub fn buffer(&self, binding: u32) -> Option<VertexBufferLayout> {
        self.buffers.iter().find(|b| b.binding == binding).copied()
    }
}

/// What a binding of the program is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingKind {
    /// A uniform block, bound as a range of a buffer.
    UniformBuffer,
    /// A texture with its sampler.
    SampledTexture,
}

/// One thing a program reads besides its vertices, at `binding` of set 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Binding {
    pub binding: u32,
    pub kind: BindingKind,
    /// Read by the vertex stage.
    pub vertex: bool,
    /// Read by the fragment stage.
    pub fragment: bool,
}

/// What a device takes, for a caller that wants to refuse what it will not
/// before asking: each is checked here as well, and a draw or a pass past
/// one is an error that names it.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Limits {
    /// The most color attachments a pass may have.
    pub max_color_attachments: u32,
    /// The widest and the tallest a pass may be, which is the size of the
    /// levels it draws into. A texture may be larger than this.
    pub max_framebuffer_dimensions: [u32; 2],
    /// The widest and the tallest a viewport may be.
    pub max_viewport_dimensions: [u32; 2],
    /// The least and the greatest any edge of a viewport may be at.
    pub viewport_bounds_range: [f32; 2],
    /// The longest range of a buffer a uniform block may be bound to.
    pub max_uniform_buffer_range: u32,
    /// What a uniform range's offset in its buffer must be a multiple of.
    pub min_uniform_buffer_offset_alignment: u64,
    /// The most pipelines kept for one program: one for each state and
    /// kind of pass it is drawn with. The stencil masks and reference are
    /// no part of the state, and passes are of one kind that have
    /// attachments of the same formats and sample counts. Those being built
    /// by a [`super::PipelineJob`] count among them.
    pub max_pipelines_per_program: u32,
    /// Whether a pass's color attachments may blend differently: the
    /// `independentBlend` feature, enabled where the device has it. Without
    /// it, a draw whose blend entries are not all the same is refused.
    pub independent_blend: bool,
    /// Whether a stencil write mask keeps bits from being written. Where it
    /// does not, a draw that would write stencil through a mask without
    /// every one of its eight bits is refused: the device would write them
    /// all. VeriSilicon's driver on the GC7000UL, up to 6.4.11, is such a
    /// device, known by name
    /// ([`Workaround::RefuseStencilWriteMasks`](emblema_hal::workarounds::Workaround)),
    /// unless the application turned that off.
    ///
    /// Any other is known by being asked: the first draw that would write
    /// stencil through such a mask, into a format not yet measured, first
    /// draws a probe into a small target of that format and reads back
    /// what the mask did
    /// ([`VulkanContext::gpu_measure_stencil_write_masks`]). So this is
    /// `false` for a device named, or once any format measured has the
    /// fault, and `true` otherwise, which before anything is measured
    /// means only that the device is not one named.
    pub stencil_write_mask: bool,
    /// Whether each face's stencil write mask is its own. Where it is not,
    /// a draw whose back face would write stencil through a mask other than
    /// the front face's is refused: the device would use the front's for
    /// both. Qualcomm's driver on an Adreno 640, up to 512.649.0, is such a
    /// device, known by name; any other is measured as for
    /// [`Limits::stencil_write_mask`], and the answer here means the same.
    pub stencil_write_mask_per_face: bool,
    /// Whether a vertex stage may read a texture made as a render target, of
    /// color or of depth. Where it may not, a draw whose vertex stage reads one is
    /// refused: the driver would end the process. VeriSilicon's driver on
    /// the GC7000UL, up to 6.4.11, is such a device, known by name, unless the
    /// application turned `refuse-vertex-reads-of-targets` off. A
    /// texture not made as a render target is read there like any other, and
    /// a fragment stage reads either. Asking only for a texture's size
    /// counts as reading it.
    pub vertex_reads_render_targets: bool,
}

/// A vertex and fragment pair and the layout of what they read, as
/// `flutter_gpu`'s `RenderPipeline`.
///
/// It is not yet a Vulkan pipeline: one is built, and kept, for each
/// [`DrawState`] and pass it is drawn with. Released with
/// [`VulkanContext::gpu_destroy_program`], which takes those with it. It
/// keeps what it needs of its two shaders, which may be destroyed first.
#[derive(Debug)]
pub struct Program {
    pub(crate) id: u64,
    /// The recordings that drew with it and are not over.
    pub(crate) users: Users,
    /// What its pipelines are built from.
    pub(crate) parts: Arc<Parts>,
    pub(crate) bindings: Vec<Binding>,
    /// Whether its uniform bindings take their offsets when the set is
    /// bound: so on every device but one that allows fewer such bindings
    /// in a set than the program has. A set is then the same for every
    /// draw that reads the same buffers and textures, wherever in the
    /// buffers each reads.
    pub(crate) dynamic_uniforms: bool,
    /// The shape each stage's combined samplers sample, by binding, from
    /// the shaders' modules.
    pub(crate) samplers: Vec<(u32, super::shader::SampledShape)>,
    /// The bindings its vertex stage reads an image at.
    pub(crate) vertex_reads: Vec<u32>,
    /// The device that made it; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
}

impl Program {
    /// What its vertex stage reads.
    pub fn vertex_layout(&self) -> &VertexLayout {
        &self.parts.layout
    }

    /// What it reads besides its vertices.
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }
}

/// What a program's pipelines are built from, shared with the jobs building
/// them, and destroyed when the last to share it lets go: the context, or a
/// job the program was destroyed under.
#[derive(Debug)]
pub(crate) struct Parts {
    pub(crate) vertex: (Arc<Module>, CString),
    pub(crate) fragment: (Arc<Module>, CString),
    pub(crate) layout: VertexLayout,
    pub(crate) set_layout: vk::DescriptorSetLayout,
    pub(crate) pipeline_layout: vk::PipelineLayout,
    /// How many jobs are building pipelines of it, or have and not been
    /// given back.
    pub(crate) building: AtomicUsize,
    device: Weak<DeviceOwner>,
}

impl Drop for Parts {
    fn drop(&mut self) {
        // With no device left there is nothing to destroy them through.
        if let Some(owner) = self.device.upgrade() {
            // SAFETY: the context lets go when nothing unfinished draws with
            // them, and a build once it is over. The pipelines made with
            // them keep nothing of them.
            unsafe {
                owner
                    .device
                    .destroy_pipeline_layout(self.pipeline_layout, None);
                owner
                    .device
                    .destroy_descriptor_set_layout(self.set_layout, None);
            }
        }
    }
}

/// The most pipelines kept for one program. A program drawn with every
/// pairing of a few blend, depth and cull states, into a few kinds of pass,
/// has a hundred or two; a caller that makes a new state for every draw
/// stops here and is told, where it would otherwise compile a pipeline a
/// draw until memory went.
pub(crate) const MAX_PIPELINES_PER_PROGRAM: usize = 1024;

/// What a pipeline is built for, and kept under.
///
/// Compared and hashed as its [`KeyView`] is, so that a draw finds its
/// pipeline by a view of its own state, and copies that state only when a
/// pipeline is built (#341).
#[derive(Debug, Clone)]
pub(crate) struct PipelineKey {
    pub(crate) program: u64,
    /// Which passes it draws in ([`PassKey::class`]): a pipeline built for
    /// one render pass object is drawn with in any that is compatible with
    /// it, so what a pass does to its attachments on the way in and out
    /// makes no pipeline of its own.
    pub(crate) class: u32,
    /// With `blend` already one entry per color attachment, and the
    /// stencil masks left out.
    pub(crate) state: DrawState,
}

impl PipelineKey {
    pub(crate) fn view(&self) -> KeyView<'_> {
        KeyView {
            program: self.program,
            class: self.class,
            state: &self.state,
            colors: self.state.blend.len(),
        }
    }
}

impl PartialEq for PipelineKey {
    fn eq(&self, other: &Self) -> bool {
        self.view().same(&other.view())
    }
}

impl Eq for PipelineKey {}

impl Hash for PipelineKey {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.view().hash_into(hasher);
    }
}

/// A [`PipelineKey`] that borrows a draw's state as the draw gave it: the
/// key's state is this one with `blend` cut or padded with the default to
/// `colors` entries, and the stencil masks left out. Two views are the same,
/// and hash the same, when the keys made of them would be.
#[derive(Debug, Clone, Copy)]
pub(crate) struct KeyView<'a> {
    pub(crate) program: u64,
    pub(crate) class: u32,
    pub(crate) state: &'a DrawState,
    /// The color attachments of the pass.
    pub(crate) colors: usize,
}

impl KeyView<'_> {
    /// The blend entry for one color attachment, the default where the
    /// state has none.
    fn blend(&self, index: usize) -> ColorBlend {
        self.state.blend.get(index).copied().unwrap_or_default()
    }

    fn blends(&self) -> impl Iterator<Item = ColorBlend> + '_ {
        (0..self.colors).map(|index| self.blend(index))
    }

    pub(crate) fn same(&self, other: &KeyView<'_>) -> bool {
        let (a, b) = (self.state, other.state);
        self.program == other.program
            && self.class == other.class
            && self.colors == other.colors
            && a.primitive == b.primitive
            && a.polygon_mode == b.polygon_mode
            && a.cull_mode == b.cull_mode
            && a.winding == b.winding
            && a.depth_write == b.depth_write
            && a.depth_compare == b.depth_compare
            && unmasked(a.stencil_front) == unmasked(b.stencil_front)
            && unmasked(a.stencil_back) == unmasked(b.stencil_back)
            && self.blends().eq(other.blends())
    }

    fn hash_into<H: Hasher>(&self, hasher: &mut H) {
        let state = self.state;
        self.program.hash(hasher);
        self.class.hash(hasher);
        self.colors.hash(hasher);
        state.primitive.hash(hasher);
        state.polygon_mode.hash(hasher);
        state.cull_mode.hash(hasher);
        state.winding.hash(hasher);
        state.depth_write.hash(hasher);
        state.depth_compare.hash(hasher);
        unmasked(state.stencil_front).hash(hasher);
        unmasked(state.stencil_back).hash(hasher);
        for blend in self.blends() {
            blend.hash(hasher);
        }
    }

    /// The key this is a view of.
    pub(crate) fn to_key(&self) -> PipelineKey {
        let mut key = PipelineKey {
            program: self.program,
            class: self.class,
            state: DrawState::default(),
        };
        self.write_to(&mut key);
        key
    }

    /// Makes `key` the key this is a view of, keeping its blend entries'
    /// memory, so that a key held from one draw to the next is not made
    /// anew for each.
    pub(crate) fn write_to(&self, key: &mut PipelineKey) {
        let (from, to) = (self.state, &mut key.state);
        key.program = self.program;
        key.class = self.class;
        to.primitive = from.primitive;
        to.polygon_mode = from.polygon_mode;
        to.cull_mode = from.cull_mode;
        to.winding = from.winding;
        to.depth_write = from.depth_write;
        to.depth_compare = from.depth_compare;
        to.stencil_front = unmasked(from.stencil_front);
        to.stencil_back = unmasked(from.stencil_back);
        to.blend.clear();
        to.blend.extend(self.blends());
    }
}

/// A stencil face with its masks left out: they are set as a draw is
/// recorded, and are no part of a pipeline.
fn unmasked(face: StencilFace) -> StencilFace {
    let masks = StencilFace::default();
    StencilFace {
        read_mask: masks.read_mask,
        write_mask: masks.write_mask,
        ..face
    }
}

/// The hasher of the pipeline table: a multiply and rotate per word, where
/// the standard one runs SipHash over the twenty or so small fields of a
/// key, which was most of what a draw that changes state spent finding its
/// pipeline (#341). Keys are the program's caller's own states, at most
/// [`MAX_PIPELINES_PER_PROGRAM`] a program, so there is no one to choose
/// keys that collide; and those that do are told apart by comparing them.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct KeyHasher(u64);

impl KeyHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    fn write_isize(&mut self, value: isize) {
        self.add(value as u64);
    }

    fn finish(&self) -> u64 {
        // The multiply leaves its best bits at the top; the table takes the
        // bucket from the bottom.
        self.0.rotate_left(26)
    }
}

/// The pipeline table, by key.
pub(crate) type Pipelines =
    HashMap<PipelineKey, vk::Pipeline, std::hash::BuildHasherDefault<KeyHasher>>;

/// A key or a view of one, as the pipeline table is looked in by.
pub(crate) trait AsKeyView {
    fn key_view(&self) -> KeyView<'_>;
}

impl AsKeyView for PipelineKey {
    fn key_view(&self) -> KeyView<'_> {
        self.view()
    }
}

impl AsKeyView for KeyView<'_> {
    fn key_view(&self) -> KeyView<'_> {
        *self
    }
}

impl PartialEq for dyn AsKeyView + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key_view().same(&other.key_view())
    }
}

impl Eq for dyn AsKeyView + '_ {}

impl Hash for dyn AsKeyView + '_ {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.key_view().hash_into(hasher);
    }
}

// A key is found by a view of it: both compare and hash as the view does.
impl<'a> Borrow<dyn AsKeyView + 'a> for PipelineKey {
    fn borrow(&self) -> &(dyn AsKeyView + 'a) {
        self
    }
}

/// What two render passes must share for a pipeline built for one to be
/// drawn with in the other, as Vulkan has it: the format and sample count
/// of each attachment, and which there are.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PassClass {
    colors: Vec<(vk::Format, u32)>,
    resolves: Vec<Option<(vk::Format, u32)>>,
    depth_stencil: Option<(vk::Format, u32)>,
}

impl PassKey {
    /// What of the pass a pipeline is built for.
    pub(crate) fn class(&self) -> PassClass {
        let of = |a: &AttachmentKey| (a.format, a.samples);
        PassClass {
            colors: self.colors.iter().map(of).collect(),
            resolves: self.resolves.iter().map(|r| r.as_ref().map(of)).collect(),
            depth_stencil: self.depth_stencil.as_ref().map(of),
        }
    }
}

/// One attachment of a render pass, as much of it as the pass object is
/// made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct AttachmentKey {
    pub(crate) format: vk::Format,
    pub(crate) samples: u32,
    pub(crate) load: vk::AttachmentLoadOp,
    pub(crate) store: vk::AttachmentStoreOp,
    pub(crate) stencil_load: vk::AttachmentLoadOp,
    pub(crate) stencil_store: vk::AttachmentStoreOp,
    pub(crate) initial: vk::ImageLayout,
    pub(crate) last: vk::ImageLayout,
}

/// The attachments of a pass, in the order the pass object lists them: each
/// color, then the resolve of each color that has one, then depth/stencil.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PassKey {
    pub(crate) colors: Vec<AttachmentKey>,
    /// One per color: its resolve attachment, where it has one.
    pub(crate) resolves: Vec<Option<AttachmentKey>>,
    pub(crate) depth_stencil: Option<AttachmentKey>,
}

/// What a framebuffer is made of, and so what a later pass must match to
/// be begun in it: the class of its render pass, its size, and the view of
/// each attachment in the order the pass lists them.
///
/// The class and not the pass object. A framebuffer serves every render
/// pass compatible with the one it was made for, which is what a class is,
/// so a pass that clears and one that loads the same attachments share one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FramebufferKey {
    pub(crate) class: u32,
    pub(crate) extent: (u32, u32),
    pub(crate) views: Vec<vk::ImageView>,
}

/// What the context keeps for this module: the objects made on demand and
/// shared between draws, which go when the context does.
#[derive(Default)]
pub(crate) struct State {
    next_program: u64,
    /// What each program not yet destroyed is built from, by its id. Held
    /// here as well as by the [`Program`], so that one dropped and never
    /// destroyed leaves them to the context and not to whatever is drawing
    /// with it.
    programs: HashMap<u64, Arc<Parts>>,
    pub(crate) render_passes: HashMap<PassKey, Arc<RenderPass>>,
    /// The framebuffer of each set of views a pass has attached together,
    /// kept until one of their textures is destroyed.
    framebuffers: HashMap<FramebufferKey, vk::Framebuffer>,
    /// How many image views and framebuffers have been made for passes and
    /// draws since the context was: what a test counts to see that a pass
    /// made none.
    pub(crate) views_made: u64,
    pub(crate) framebuffers_made: u64,
    pub(crate) pipelines: Pipelines,
    /// A number for each class of pass met, by which a pipeline's key and
    /// a pass name it.
    classes: HashMap<PassClass, u32>,
    /// How many pipelines each program has, by its id.
    kept_pipelines: HashMap<u64, usize>,
    /// The most a program may have; [`MAX_PIPELINES_PER_PROGRAM`] unless a
    /// test has asked for fewer.
    most_pipelines: Option<usize>,
    samplers: HashMap<SamplerDescriptor, vk::Sampler>,
    /// Descriptor pools of recordings that are over, reset and waiting
    /// for the next: see `super::pass::SetPool`.
    pub(crate) spare_pools: Vec<super::pass::SetPool>,
    /// What each format was found to support. A draw asks for every
    /// texture it filters, and the answer is the driver's to work out.
    pub(crate) format_support: RefCell<HashMap<super::PixelFormat, super::FormatSupport>>,
    /// How many descriptor pools have been created for draws since the
    /// context was.
    pub(crate) pools_made: u64,
    /// Set by a test: programs made from then on take their uniform
    /// offsets in their sets, as on a device that binds too few by offset.
    static_uniforms: bool,
    /// How many descriptor sets have been allocated and written for draws
    /// since the context was: what a test counts to see that draws shared.
    pub(crate) sets_made: u64,
    /// The last serial given to a recording.
    last_serial: u64,
    /// The recording begun and not yet submitted or given up. One at a
    /// time: a texture's layout is tracked as commands are recorded, so
    /// recordings have to reach the queue in the order they were made, and
    /// with one open at a time there is no other order.
    recording: Option<u64>,
    /// The recording set aside while the context makes one of its own and
    /// waits for it: a probe, which a draw in the open recording may be
    /// the first to need. Not over, so what it uses is kept, and not the
    /// one recording, so another may begin.
    suspended: Option<u64>,
    /// What each stencil format was measured to do with a write mask; see
    /// `super::probe`.
    pub(crate) stencil_masks: HashMap<super::PixelFormat, super::probe::StencilMasks>,
    /// Whether the probe is drawing: its own draws are not refused for
    /// what it is there to find out, and do not start another.
    pub(crate) probing: bool,
    /// A fault for the probe to draw as if the device had it, for a test.
    pub(crate) probe_as_if: super::probe::AsIf,
    /// Submissions made and not yet retired.
    submitted: BTreeSet<u64>,
    /// What was destroyed while recordings or submissions still used it,
    /// with every one that did: released when the last of them is over.
    graveyard: Vec<(Vec<u64>, Dead)>,
    /// Recordings and submissions whose owner dropped them, put here by
    /// their `Drop` for the context to clean up after.
    pub(crate) dropped: Arc<Mutex<Vec<super::pass::Work>>>,
    /// Submissions the context has taken over: dropped ones, ones a retire
    /// or a texture read gave up waiting for, and its own texture writes
    /// and zeroed textures' clears. Released when their fences signal.
    pub(crate) adopted: Vec<super::pass::Work>,
    /// The recordings and submissions that copy into a buffer, whose bytes
    /// a later draw may read as vertices, on a driver that loses pending
    /// barriers; see [`VulkanContext::hold_back_binning`].
    pub(crate) buffers_copied_into: Users,
}

/// The recordings and submissions using a texture or a program that are
/// not over.
///
/// Every one, and not only the last. A recording that is given up is over
/// at once, and if only it were remembered, an earlier submission the
/// device is still running would be forgotten with it.
#[derive(Debug, Default)]
pub(crate) struct Users(RefCell<Vec<u64>>);

impl Users {
    /// `serial` uses this.
    ///
    /// Most often the user marked last: a recording marks what it draws
    /// with at every draw. A user met for the first time is where the
    /// ones that are over are forgotten, so that what is used by every
    /// frame holds the frames in flight and not every frame there has
    /// been.
    pub(crate) fn mark(&self, state: &State, serial: u64) {
        let mut users = self.0.borrow_mut();
        if users.last() == Some(&serial) || users.contains(&serial) {
            return;
        }
        users.retain(|user| state.is_live(*user));
        users.push(serial);
    }

    /// The users that are not over, forgetting the ones that are.
    pub(crate) fn live(&self, state: &State) -> Vec<u64> {
        let mut users = self.0.borrow_mut();
        users.retain(|serial| state.is_live(*serial));
        users.clone()
    }

    /// Whether the open recording uses this.
    pub(crate) fn recording(&self, state: &State) -> bool {
        self.0
            .borrow()
            .iter()
            .any(|serial| state.is_recording(*serial))
    }
}

/// The byte ranges of a buffer that recordings and submissions not yet over
/// read: for each, one range covering everything it reads.
///
/// By range and not by buffer, because of how buffers are written. An
/// application keeps one large buffer for a frame's uniforms and writes each
/// draw's block at the next free offset, just before the draw. Every write
/// after the first lands in a buffer the recording is already reading, and
/// never in bytes it reads; tracked by buffer, each of those writes would
/// copy the whole buffer.
#[derive(Debug, Default)]
pub(crate) struct Ranges(RefCell<Vec<(u64, u64, u64)>>);

impl Ranges {
    /// `serial` reads `[start, end)`. As [`Users::mark`]: the last user
    /// first, and the ones that are over forgotten when a new one comes.
    pub(crate) fn mark(&self, state: &State, serial: u64, start: u64, end: u64) {
        let mut ranges = self.0.borrow_mut();
        let known = match ranges.last() {
            Some((user, _, _)) if *user == serial => ranges.last_mut(),
            _ => ranges.iter_mut().find(|(user, _, _)| *user == serial),
        };
        match known {
            Some((_, low, high)) => {
                *low = (*low).min(start);
                *high = (*high).max(end);
            }
            None => {
                ranges.retain(|(user, _, _)| state.is_live(*user));
                ranges.push((serial, start, end));
            }
        }
    }

    /// The users that are not over, forgetting the ones that are.
    pub(crate) fn live(&self, state: &State) -> Vec<u64> {
        let mut ranges = self.0.borrow_mut();
        ranges.retain(|(serial, _, _)| state.is_live(*serial));
        ranges.iter().map(|(serial, _, _)| *serial).collect()
    }

    /// Whether anything not yet over reads any byte of `[start, end)`.
    pub(crate) fn overlaps(&self, state: &State, start: u64, end: u64) -> bool {
        let mut ranges = self.0.borrow_mut();
        ranges.retain(|(serial, _, _)| state.is_live(*serial));
        ranges
            .iter()
            .any(|(_, low, high)| start < *high && *low < end)
    }
}

/// A resource whose owner has destroyed it and whose last user has not
/// finished. Everything needed to release it, and nothing else.
pub(crate) enum Dead {
    Buffer {
        buffer: vk::Buffer,
        allocation: gpu_allocator::vulkan::Allocation,
        location: gpu_allocator::MemoryLocation,
    },
    Texture {
        image: vk::Image,
        memory: super::texture::Memory,
        /// The views made of it, and the framebuffers made of those.
        views: Vec<vk::ImageView>,
        framebuffers: Vec<vk::Framebuffer>,
    },
    Program {
        pipelines: Vec<vk::Pipeline>,
        parts: Arc<Parts>,
    },
}

impl State {
    /// The number of `key`'s class, given the first time it is met.
    pub(crate) fn class(&mut self, key: &PassKey) -> u32 {
        let next = self.classes.len() as u32;
        *self.classes.entry(key.class()).or_insert(next)
    }

    /// The number of `key`'s class, if it has been met.
    pub(crate) fn known_class(&self, key: &PassKey) -> Option<u32> {
        self.classes.get(&key.class()).copied()
    }

    pub(crate) fn most_pipelines(&self) -> usize {
        self.most_pipelines.unwrap_or(MAX_PIPELINES_PER_PROGRAM)
    }

    /// How many pipelines `program` has.
    pub(crate) fn kept_pipelines(&self, program: u64) -> usize {
        self.kept_pipelines.get(&program).copied().unwrap_or(0)
    }

    pub(crate) fn has_pipeline(&self, view: &KeyView<'_>) -> bool {
        self.pipelines.contains_key(view as &dyn AsKeyView)
    }

    /// Keep `pipeline`, the first built for `key`.
    pub(crate) fn keep_pipeline(&mut self, key: PipelineKey, pipeline: vk::Pipeline) {
        *self.kept_pipelines.entry(key.program).or_insert(0) += 1;
        self.pipelines.insert(key, pipeline);
    }

    /// Whether `program` was made here and not destroyed since.
    pub(crate) fn has_program(&self, program: u64) -> bool {
        self.programs.contains_key(&program)
    }

    /// The framebuffer kept for `key`, if a pass has made one.
    pub(crate) fn framebuffer(&self, key: &FramebufferKey) -> Option<vk::Framebuffer> {
        self.framebuffers.get(key).copied()
    }

    /// Keep `framebuffer`, just made for `key`.
    pub(crate) fn keep_framebuffer(&mut self, key: FramebufferKey, framebuffer: vk::Framebuffer) {
        self.framebuffers_made += 1;
        self.framebuffers.insert(key, framebuffer);
    }

    /// Take out every framebuffer made of any of `views`, whose texture is
    /// being destroyed, for the caller to destroy with it.
    ///
    /// Every framebuffer kept is looked at. There is one for each set of
    /// attachments an application draws to, which is few, and this runs
    /// once for each texture destroyed that a pass ever attached.
    ///
    /// Measured on an x86 desktop, on RADV in a release build (#411),
    /// destroying every one of N render targets with a framebuffer each:
    /// 0.7 us a texture at a hundred, 1 us at a thousand, and 8 us at ten
    /// thousand, 83 ms in all, against 0.2 to 0.3 us for targets never
    /// drawn to. So an index from view to framebuffer would save under a
    /// microsecond a texture there until thousands are alive at once, and
    /// is not kept.
    pub(crate) fn forget_framebuffers(&mut self, views: &[vk::ImageView]) -> Vec<vk::Framebuffer> {
        let mut gone = Vec::new();
        self.framebuffers.retain(|key, framebuffer| {
            let named = key.views.iter().any(|view| views.contains(view));
            if named {
                gone.push(*framebuffer);
            }
            !named
        });
        gone
    }

    /// A serial for a recording that is beginning, or `None` while another
    /// is open.
    pub(crate) fn begin(&mut self) -> Option<u64> {
        if self.recording.is_some() {
            return None;
        }
        self.last_serial += 1;
        self.recording = Some(self.last_serial);
        self.recording
    }

    /// A serial for a submission the context makes for itself, already on
    /// the queue: there is no recording to be open.
    pub(crate) fn begin_submitted(&mut self) -> u64 {
        self.last_serial += 1;
        self.submitted.insert(self.last_serial);
        self.last_serial
    }

    /// The recording `serial` has been submitted.
    pub(crate) fn submit(&mut self, serial: u64) {
        if self.recording == Some(serial) {
            self.recording = None;
        }
        self.submitted.insert(serial);
    }

    /// Whether the recording or submission `serial` is not over.
    pub(crate) fn is_live(&self, serial: u64) -> bool {
        self.recording == Some(serial)
            || self.suspended == Some(serial)
            || self.submitted.contains(&serial)
    }

    /// Set the open recording aside, if one is open, so that the context
    /// can make one of its own. Nothing is set aside twice: the one caller
    /// does not nest.
    ///
    /// What the recording set aside has recorded about its textures'
    /// layouts is not on the queue, and the recording made meanwhile
    /// reaches the queue first. That is sound only because the two share
    /// no texture: the context's own draws into textures it makes for the
    /// purpose and destroys after.
    pub(crate) fn suspend(&mut self) {
        debug_assert!(self.suspended.is_none());
        self.suspended = self.recording.take();
    }

    /// Take up again the recording [`State::suspend`] set aside.
    pub(crate) fn resume(&mut self) {
        debug_assert!(self.recording.is_none());
        self.recording = self.suspended.take();
    }

    /// Whether `serial` is the recording that is open: what it recorded
    /// about a texture's layout is not yet on the queue.
    pub(crate) fn is_recording(&self, serial: u64) -> bool {
        self.recording == Some(serial)
    }

    /// Whether any submission has not been retired or taken over and
    /// finished.
    pub(crate) fn any_submitted(&self) -> bool {
        !self.submitted.is_empty()
    }

    /// Keep `dead` until every one of `users` is over.
    pub(crate) fn bury(&mut self, users: Vec<u64>, dead: Dead) {
        self.graveyard.push((users, dead));
    }

    /// The recording or submission `serial` is over: what was kept only
    /// for it and for others already over.
    pub(crate) fn finish(&mut self, serial: u64) -> Vec<Dead> {
        if self.recording == Some(serial) {
            self.recording = None;
        }
        // A recording given up while set aside is not taken up again.
        if self.suspended == Some(serial) {
            self.suspended = None;
        }
        self.submitted.remove(&serial);
        let (kept, released): (Vec<_>, Vec<_>) = std::mem::take(&mut self.graveyard)
            .into_iter()
            .partition(|(users, _)| users.iter().any(|user| self.is_live(*user)));
        self.graveyard = kept;
        released.into_iter().map(|(_, dead)| dead).collect()
    }

    /// Everything still kept, whatever it waits for. The context's
    /// teardown, once the device is idle.
    pub(crate) fn exhume(&mut self) -> Vec<Dead> {
        self.recording = None;
        self.suspended = None;
        self.submitted.clear();
        std::mem::take(&mut self.graveyard)
            .into_iter()
            .map(|(_, dead)| dead)
            .collect()
    }

    /// How many destroyed resources are being kept for something
    /// unfinished.
    pub(crate) fn kept(&self) -> usize {
        self.graveyard.len()
    }

    /// Destroy everything kept. The context's teardown, before the device.
    pub(crate) fn destroy(&mut self, device: &ash::Device) {
        // SAFETY: nothing is in flight when the context goes, and each of
        // these was made by this device.
        unsafe {
            for (_, pipeline) in self.pipelines.drain() {
                device.destroy_pipeline(pipeline, None);
            }
            // Those of textures the caller never destroyed. Their views
            // are left as the textures are.
            for (_, framebuffer) in self.framebuffers.drain() {
                device.destroy_framebuffer(framebuffer, None);
            }
            for (_, sampler) in self.samplers.drain() {
                device.destroy_sampler(sampler, None);
            }
            for spare in self.spare_pools.drain(..) {
                device.destroy_descriptor_pool(spare.pool, None);
            }
        }
        // Destroyed here, but for what a job on another thread still uses.
        self.render_passes.clear();
        self.programs.clear();
    }
}

impl VulkanContext {
    /// Make a program from a vertex and a fragment shader.
    ///
    /// `layout` is what the vertex stage reads and `bindings` what either
    /// stage reads besides, both as the shaders declare them; they come from
    /// the shaders' reflection, which this does not read. What it does read
    /// of the modules is the shape of each texture a stage samples, to
    /// check what a draw binds against ([`super::TextureBinding`]), and
    /// which textures the vertex stage reads: where that stage cannot read a
    /// render target ([`Limits::vertex_reads_render_targets`]), one that it
    /// only declares is bound for the fragment stage alone. Refused
    /// when the layout contradicts itself, a binding is named twice or read
    /// by neither stage, the two stages sample one binding as different
    /// shapes, or there are more of anything than the device takes, or a
    /// stride or an offset longer than it takes.
    pub fn gpu_create_program(
        &mut self,
        vertex: &Shader,
        fragment: &Shader,
        layout: VertexLayout,
        bindings: Vec<Binding>,
    ) -> Result<Program> {
        self.alive()?;
        self.owns(vertex)?;
        self.owns(fragment)?;
        if vertex.stage != ShaderStage::Vertex || fragment.stage != ShaderStage::Fragment {
            return Err(Error::Unsupported(
                "a program whose shaders are not a vertex and a fragment stage, in that order",
            ));
        }
        layout.check()?;
        let limits = *self.limits();
        for (what, count, limit) in [
            (
                "vertex attributes",
                layout.attributes.len(),
                limits.max_vertex_input_attributes,
            ),
            (
                "vertex buffers",
                layout.buffers.len(),
                limits.max_vertex_input_bindings,
            ),
        ] {
            if count as u64 > u64::from(limit) {
                return Err(Error::LimitExceeded {
                    what,
                    requested: count as u64,
                    limit: u64::from(limit),
                });
            }
        }
        layout.check_reach(
            limits.max_vertex_input_binding_stride,
            limits.max_vertex_input_attribute_offset,
        )?;
        for (index, binding) in bindings.iter().enumerate() {
            if !(binding.vertex || binding.fragment) {
                return Err(Error::Unsupported("a binding neither stage reads"));
            }
            if bindings[..index]
                .iter()
                .any(|b| b.binding == binding.binding)
            {
                return Err(Error::Unsupported("a binding named twice"));
            }
        }
        let mut samplers = vertex.samplers.shapes.clone();
        for &(binding, shape) in &fragment.samplers.shapes {
            match samplers.iter().find(|(b, _)| *b == binding) {
                Some((_, other)) if *other != shape => {
                    return Err(Error::Unsupported(
                        "a binding the two stages sample as different shapes",
                    ));
                }
                Some(_) => {}
                None => samplers.push((binding, shape)),
            }
        }

        let uniforms = bindings
            .iter()
            .filter(|b| b.kind == BindingKind::UniformBuffer)
            .count();
        let dynamic_uniforms = !self.gpu.static_uniforms
            && uniforms as u64
                <= u64::from(self.limits().max_descriptor_set_uniform_buffers_dynamic);
        let vk_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = bindings
            .iter()
            .map(|b| {
                let mut stages = vk::ShaderStageFlags::empty();
                // Where a vertex stage that can read a render target takes
                // the process down, so does one that only declares it, if the
                // binding says the stage sees it and the fragment stage reads
                // it. What is not read need not be seen, but for a module of
                // SPIR-V 1.4 or later, whose interface lists every variable:
                // Vulkan takes those as used. The driver this is for draws
                // such a module correctly with the stage left out.
                let declared_only = b.kind == BindingKind::SampledTexture
                    && !self.vertex_reads_render_targets
                    && b.fragment
                    && !vertex.samplers.read.contains(&b.binding);
                if b.vertex && !declared_only {
                    stages |= vk::ShaderStageFlags::VERTEX;
                }
                if b.fragment {
                    stages |= vk::ShaderStageFlags::FRAGMENT;
                }
                vk::DescriptorSetLayoutBinding::default()
                    .binding(b.binding)
                    .descriptor_type(descriptor_type(b.kind, dynamic_uniforms))
                    .descriptor_count(1)
                    .stage_flags(stages)
            })
            .collect();
        let device = self.raw_device().clone();
        let set_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&vk_bindings);
        let set_layout = unsafe { device.create_descriptor_set_layout(&set_info, None) }
            .map_err(|e| backend_err("create_descriptor_set_layout", e))?;
        let set_layouts = [set_layout];
        let layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
        let pipeline_layout = match unsafe { device.create_pipeline_layout(&layout_info, None) } {
            Ok(layout) => layout,
            Err(e) => {
                // SAFETY: made above, used by nothing.
                unsafe { device.destroy_descriptor_set_layout(set_layout, None) };
                return Err(backend_err("create_pipeline_layout", e));
            }
        };

        let id = self.gpu.next_program;
        self.gpu.next_program += 1;
        let parts = Arc::new(Parts {
            vertex: (vertex.module.clone(), vertex.entry.clone()),
            fragment: (fragment.module.clone(), fragment.entry.clone()),
            layout,
            set_layout,
            pipeline_layout,
            building: AtomicUsize::new(0),
            device: Arc::downgrade(&self.owner),
        });
        self.gpu.programs.insert(id, parts.clone());
        Ok(Program {
            generation: self.generation.clone(),
            id,
            users: Users::default(),
            parts,
            bindings,
            dynamic_uniforms,
            samplers,
            vertex_reads: vertex.samplers.read.clone(),
        })
    }

    /// Release a program, and every pipeline built from it.
    ///
    /// At once where nothing unfinished drew with it, and when the last
    /// recording or submission that did is over otherwise. Either way no
    /// later draw can use it. A [`super::PipelineJob`] of its that is running
    /// goes on, with what it needs, and what it builds is turned away.
    pub fn gpu_destroy_program(&mut self, program: Program) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&program) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).gpu_destroy_program(program);
                self.prune_retired();
                return;
            }
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        self.gpu_reap();
        let mut pipelines = Vec::new();
        self.gpu.pipelines.retain(|key, pipeline| {
            if key.program == program.id {
                pipelines.push(*pipeline);
                false
            } else {
                true
            }
        });
        self.gpu.kept_pipelines.remove(&program.id);
        self.gpu.programs.remove(&program.id);
        let users = program.users.live(&self.gpu);
        let dead = Dead::Program {
            pipelines,
            parts: program.parts,
        };
        self.gpu_bury_or_release(users, dead);
    }

    /// Release `dead` now if nothing in `users` is left, and when the last
    /// of them is over otherwise.
    pub(crate) fn gpu_bury_or_release(&mut self, users: Vec<u64>, dead: Dead) {
        if users.is_empty() {
            self.gpu_release(dead);
        } else {
            self.gpu.bury(users, dead);
        }
    }

    /// Release what a destroyed resource held. Nothing unfinished uses it.
    pub(crate) fn gpu_release(&mut self, dead: Dead) {
        let device = self.raw_device().clone();
        match dead {
            Dead::Buffer {
                buffer,
                allocation,
                location,
            } => {
                let _ = self.free(allocation, location);
                // SAFETY: nothing unfinished reads it.
                unsafe { device.destroy_buffer(buffer, None) };
            }
            Dead::Texture {
                image,
                memory,
                views,
                framebuffers,
            } => {
                // SAFETY: nothing unfinished uses it. A framebuffer goes
                // before the views it is made of, a view before its image,
                // and the image before its memory.
                unsafe {
                    for framebuffer in framebuffers {
                        device.destroy_framebuffer(framebuffer, None);
                    }
                    for view in views {
                        device.destroy_image_view(view, None);
                    }
                    device.destroy_image(image, None);
                }
                match memory {
                    super::texture::Memory::Pooled(allocation) => {
                        let _ = self.free(allocation, gpu_allocator::MemoryLocation::GpuOnly);
                    }
                    // SAFETY: the image bound to it is gone.
                    super::texture::Memory::Lazy(memory) => unsafe {
                        device.free_memory(memory, None)
                    },
                }
            }
            Dead::Program { pipelines, parts } => {
                for pipeline in pipelines {
                    // SAFETY: nothing unfinished draws with it.
                    unsafe { device.destroy_pipeline(pipeline, None) };
                }
                // The layouts go after the pipelines made with them, and
                // after any job still building one.
                drop(parts);
            }
        }
    }

    /// The recording or submission `serial` is over: release what was kept
    /// for it.
    pub(crate) fn gpu_finish(&mut self, serial: u64) {
        for dead in self.gpu.finish(serial) {
            self.gpu_release(dead);
        }
    }

    /// How many destroyed buffers, textures and programs are being kept
    /// until the recording or submission that last used them is over.
    pub fn gpu_kept_count(&self) -> usize {
        self.gpu.kept()
    }

    /// Holds a program to `most` pipelines, for a test of what happens at
    /// the limit that does not want to compile a thousand.
    #[doc(hidden)]
    pub fn gpu_hold_programs_to(&mut self, most: usize) {
        self.gpu.most_pipelines = Some(most);
    }

    /// Takes the device to be without `independentBlend`, for a test of
    /// what is refused then on a device that has it.
    #[doc(hidden)]
    pub fn gpu_withhold_independent_blend(&mut self) {
        self.independent_blend = false;
    }

    /// Takes the device to be one that writes every stencil bit whatever
    /// the mask, for a test of what is refused then on a device that does
    /// not.
    #[doc(hidden)]
    pub fn gpu_withhold_stencil_write_mask(&mut self) {
        self.stencil_write_mask = false;
    }

    /// Takes the device to be one that writes both faces' stencil through
    /// the front face's write mask, for a test of what is refused then on a
    /// device that does not.
    #[doc(hidden)]
    pub fn gpu_withhold_stencil_write_mask_per_face(&mut self) {
        self.stencil_write_mask_per_face = false;
    }

    /// Takes the device to be one whose vertex stage cannot read a render
    /// target, for a test of what is refused then on a device that can.
    #[doc(hidden)]
    pub fn gpu_withhold_vertex_reads_of_render_targets(&mut self) {
        self.vertex_reads_render_targets = false;
    }

    /// What the device takes of what a caller of this module decides,
    /// read once when the context was made, but for the two answers about
    /// stencil write masks, which also say what has been measured since.
    pub fn gpu_limits(&self) -> Limits {
        let limits = self.limits();
        Limits {
            max_color_attachments: limits.max_color_attachments,
            max_framebuffer_dimensions: [
                limits.max_framebuffer_width,
                limits.max_framebuffer_height,
            ],
            max_viewport_dimensions: limits.max_viewport_dimensions,
            viewport_bounds_range: limits.viewport_bounds_range,
            max_uniform_buffer_range: limits.max_uniform_buffer_range,
            min_uniform_buffer_offset_alignment: limits.min_uniform_buffer_offset_alignment,
            max_pipelines_per_program: self.gpu.most_pipelines() as u32,
            independent_blend: self.independent_blend,
            stencil_write_mask: self.stencil_write_mask
                && self.gpu.stencil_masks.values().all(|m| m.masked),
            stencil_write_mask_per_face: self.stencil_write_mask_per_face
                && self.gpu.stencil_masks.values().all(|m| m.per_face),
            vertex_reads_render_targets: self.vertex_reads_render_targets,
        }
    }

    /// How many descriptor sets and descriptor pools have been made for
    /// draws since the context was: what a test counts to see that draws
    /// shared a set and recordings a pool.
    #[doc(hidden)]
    pub fn gpu_descriptor_sets_and_pools_made(&self) -> (u64, u64) {
        (self.gpu.sets_made, self.gpu.pools_made)
    }

    /// Makes programs from now on as on a device that binds fewer uniform
    /// buffers by offset than they have, for a test of that on a device
    /// that binds enough.
    #[doc(hidden)]
    pub fn gpu_withhold_dynamic_uniforms(&mut self) {
        self.gpu.static_uniforms = true;
    }

    /// How many pipelines have been built for programs still alive: one per
    /// program, state and kind of pass that a draw has asked for or a job was
    /// given back for. The stencil
    /// masks and reference are a draw's own and make none.
    pub fn gpu_pipeline_count(&self) -> usize {
        self.gpu.pipelines.len()
    }

    /// How many framebuffers are kept: one for each set of attachments a
    /// pass has been begun on whose textures are all still alive. A pass
    /// that clears and a pass that loads the same attachments share one.
    pub fn gpu_framebuffer_count(&self) -> usize {
        self.gpu.framebuffers.len()
    }

    /// How many image views and how many framebuffers this context has ever
    /// made for passes and draws. For a test that a pass or a draw repeated
    /// makes neither.
    #[doc(hidden)]
    pub fn gpu_views_and_framebuffers_made(&self) -> (u64, u64) {
        (self.gpu.views_made, self.gpu.framebuffers_made)
    }

    /// The sampler for `desc`, made the first time it is asked for and kept
    /// for the context.
    pub(crate) fn gpu_sampler(&mut self, desc: SamplerDescriptor) -> Result<vk::Sampler> {
        // 0 and 1 are the same sampler, so one key for both.
        let mut desc = desc;
        desc.max_anisotropy = desc.max_anisotropy.max(1);
        if let Some(sampler) = self.gpu.samplers.get(&desc) {
            return Ok(*sampler);
        }
        // `gpu_draw` refuses more than the device has before it comes here;
        // checked again because the feature being off makes it invalid
        // Vulkan, not only a broken promise.
        let anisotropy = desc.max_anisotropy > 1;
        let limit = self.capabilities().gpu.max_sampler_anisotropy;
        if anisotropy && desc.max_anisotropy > limit {
            return Err(Error::LimitExceeded {
                what: "sampler anisotropy",
                requested: u64::from(desc.max_anisotropy),
                limit: u64::from(limit.max(1)),
            });
        }
        let info = vk::SamplerCreateInfo::default()
            .anisotropy_enable(anisotropy)
            .max_anisotropy(if anisotropy {
                desc.max_anisotropy as f32
            } else {
                1.0
            })
            .min_filter(desc.min_filter.vk())
            .mag_filter(desc.mag_filter.vk())
            .mipmap_mode(desc.mip_filter.vk())
            .address_mode_u(desc.width_address_mode.vk())
            .address_mode_v(desc.height_address_mode.vk())
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .max_lod(vk::LOD_CLAMP_NONE);
        let sampler = unsafe { self.raw_device().create_sampler(&info, None) }
            .map_err(|e| backend_err("create_sampler", e))?;
        self.gpu.samplers.insert(desc, sampler);
        Ok(sampler)
    }

    /// Builds the pipeline for `key`, which has none, in the pass `passed`
    /// names by its render pass object, sample count and whether it has a
    /// depth and stencil attachment.
    pub(crate) fn gpu_build_pipeline(
        &mut self,
        program: &Program,
        key: PipelineKey,
        passed: (vk::RenderPass, u32, bool),
    ) -> Result<vk::Pipeline> {
        let (render_pass, samples, has_depth_stencil) = passed;
        let recipe = self.gpu_recipe(program, key, samples, has_depth_stencil)?;
        let cache = self.driver_cache()?;
        let pipeline = recipe.build(self.raw_device(), render_pass, cache.cache)?;
        self.gpu.keep_pipeline(recipe.key, pipeline);
        Ok(pipeline)
    }
}

pub(crate) const fn descriptor_type(kind: BindingKind, dynamic: bool) -> vk::DescriptorType {
    match kind {
        BindingKind::UniformBuffer if dynamic => vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
        BindingKind::UniformBuffer => vk::DescriptorType::UNIFORM_BUFFER,
        BindingKind::SampledTexture => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::PolygonMode;
    use super::*;

    /// What every frame draws with remembers the frames in flight and not
    /// every frame there has been: a mark that scanned them all was half of
    /// what a draw cost after a minute, and more after two.
    #[test]
    fn a_resource_used_by_every_frame_forgets_the_frames_that_are_over() {
        let mut state = State::default();
        let (users, ranges) = (Users::default(), Ranges::default());
        // One that stays in flight the whole time, and is not forgotten.
        let held = state.begin_submitted();
        users.mark(&state, held);
        ranges.mark(&state, held, 100, 200);
        for _ in 0..1000 {
            let serial = state.begin_submitted();
            for draw in 0..3 {
                users.mark(&state, serial);
                ranges.mark(&state, serial, draw * 8, draw * 8 + 8);
            }
            // Looked at as they are, before anything that asks who is
            // using them, which forgets too: the one in flight is kept by
            // a mark of another, and the ones that are over are not.
            assert_eq!(*users.0.borrow(), vec![held, serial]);
            assert_eq!(ranges.0.borrow().len(), 2);
            assert_eq!(ranges.0.borrow()[0].0, held);
            // The older one again, behind the newest: found, not added.
            users.mark(&state, held);
            ranges.mark(&state, held, 90, 110);
            assert_eq!(users.0.borrow().len(), 2);
            assert_eq!(ranges.0.borrow().len(), 2);
            assert!(ranges.overlaps(&state, 16, 24));
            drop(state.finish(serial));
        }
        assert_eq!(users.live(&state), vec![held]);
        assert!(!ranges.overlaps(&state, 0, 24), "the frames are over");
        assert_eq!(*ranges.0.borrow(), vec![(held, 90, 200)]);
        drop(state.finish(held));
        assert!(users.live(&state).is_empty());
    }

    /// A stride or an offset is refused past the device's limit and taken
    /// at it. An offset past its limit is inside the vertex only on a
    /// device whose strides run longer than its offsets, so this is asked
    /// with limits and not of a device.
    #[test]
    fn a_layout_reaches_no_further_than_the_device_takes() {
        let layout = VertexLayout {
            buffers: vec![VertexBufferLayout {
                binding: 0,
                stride: 4096,
                step: VertexStep::Vertex,
            }],
            attributes: vec![VertexAttribute {
                location: 0,
                binding: 0,
                format: VertexFormat::Float3,
                offset: 2048,
            }],
        };
        layout.check().expect("a layout that is one");
        layout.check_reach(4096, 2048).expect("at both limits");
        assert!(matches!(
            layout.check_reach(4095, 2048),
            Err(Error::LimitExceeded {
                requested: 4096,
                limit: 4095,
                ..
            })
        ));
        assert!(matches!(
            layout.check_reach(4096, 2047),
            Err(Error::LimitExceeded {
                requested: 2048,
                limit: 2047,
                ..
            })
        ));
        layout.check_reach(u32::MAX, u32::MAX).expect("no limit");
    }

    fn layout() -> VertexLayout {
        VertexLayout {
            buffers: vec![VertexBufferLayout {
                binding: 0,
                stride: 20,
                step: VertexStep::Vertex,
            }],
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    binding: 0,
                    format: VertexFormat::Float3,
                    offset: 0,
                },
                VertexAttribute {
                    location: 1,
                    binding: 0,
                    format: VertexFormat::Float2,
                    offset: 12,
                },
            ],
        }
    }

    /// A layout whose attributes fit their vertex passes, and each way of
    /// not fitting is refused.
    #[test]
    fn a_vertex_layout_that_contradicts_itself_is_refused() {
        assert!(layout().check().is_ok());
        assert_eq!(layout().stride(0), Some(20));
        assert_eq!(layout().stride(1), None);
        let refused = |change: fn(&mut VertexLayout)| {
            let mut l = layout();
            change(&mut l);
            l.check().is_err()
        };
        // One byte past the end of a vertex.
        assert!(refused(|l| l.attributes[1].offset = 13));
        assert!(refused(|l| l.attributes[1].offset = u32::MAX));
        assert!(refused(|l| l.attributes[1].binding = 1));
        assert!(refused(|l| l.attributes[1].location = 0));
        assert!(refused(|l| l.buffers[0].stride = 0));
        assert!(refused(|l| l.buffers.push(VertexBufferLayout {
            binding: 0,
            stride: 4,
            step: VertexStep::Vertex,
        })));
        assert!(VertexLayout::default().check().is_ok());
    }

    fn hash_of(view: &dyn AsKeyView) -> u64 {
        let mut hasher = KeyHasher::default();
        view.hash(&mut hasher);
        hasher.finish()
    }

    fn view(state: &DrawState, colors: usize) -> KeyView<'_> {
        KeyView {
            program: 7,
            class: 3,
            state,
            colors,
        }
    }

    /// A draw's state and the key made of it are one key: blend entries the
    /// pass has no attachment for, or left out where it has, and the
    /// stencil masks are no part of it.
    #[test]
    fn a_view_is_the_key_made_of_it() {
        let blend = ColorBlend {
            enabled: true,
            ..ColorBlend::default()
        };
        let mut state = DrawState {
            blend: vec![blend, ColorBlend::default(), blend],
            depth_write: true,
            ..DrawState::default()
        };
        state.stencil_front.write_mask = 0x0f;
        state.stencil_back.read_mask = 0xf0;
        let mut table = Pipelines::default();
        let vk_pipeline = |raw| <vk::Pipeline as vk::Handle>::from_raw(raw);
        for colors in 0..4 {
            let drawn = view(&state, colors);
            let key = drawn.to_key();
            assert_eq!(key.state.blend.len(), colors);
            assert_eq!(key.state.stencil_front, unmasked(state.stencil_front));
            assert_eq!(
                key.state.stencil_front.write_mask,
                StencilFace::default().write_mask
            );
            assert!(key.view().same(&drawn) && drawn.same(&key.view()));
            assert_eq!(hash_of(&key), hash_of(&drawn));
            table.insert(key, vk_pipeline(colors as u64 + 1));
        }
        // A key for each count of color attachments, each found by a view.
        assert_eq!(table.len(), 4);
        let mut masked = state.clone();
        masked.stencil_front.write_mask = 0x01;
        masked.blend.truncate(1);
        for colors in 0..2 {
            let found = table.get(&view(&masked, colors) as &dyn AsKeyView);
            assert_eq!(found, Some(&vk_pipeline(colors as u64 + 1)));
        }
        // Past the first entry, `masked` leaves out what `state` enables.
        let third = table.get(&view(&masked, 3) as &dyn AsKeyView);
        assert_eq!(third, None);
    }

    /// Whatever a pipeline is built for tells two keys apart.
    #[test]
    fn a_view_differs_by_what_a_pipeline_is_built_for() {
        let state = DrawState {
            blend: vec![ColorBlend::default()],
            ..DrawState::default()
        };
        let base = view(&state, 1);
        let changed: Vec<DrawState> = vec![
            DrawState {
                primitive: super::super::state::PrimitiveType::Line,
                ..state.clone()
            },
            DrawState {
                polygon_mode: PolygonMode::Line,
                ..state.clone()
            },
            DrawState {
                cull_mode: super::super::state::CullMode::BackFace,
                ..state.clone()
            },
            DrawState {
                winding: super::super::state::WindingOrder::CounterClockwise,
                ..state.clone()
            },
            DrawState {
                depth_write: true,
                ..state.clone()
            },
            DrawState {
                depth_compare: super::super::state::CompareFunction::Less,
                ..state.clone()
            },
            DrawState {
                blend: vec![ColorBlend {
                    enabled: true,
                    ..ColorBlend::default()
                }],
                ..state.clone()
            },
            DrawState {
                stencil_front: StencilFace {
                    compare: super::super::state::CompareFunction::Equal,
                    ..StencilFace::default()
                },
                ..state.clone()
            },
            DrawState {
                stencil_back: StencilFace {
                    compare: super::super::state::CompareFunction::Equal,
                    ..StencilFace::default()
                },
                ..state.clone()
            },
        ];
        for other in &changed {
            assert!(!base.same(&view(other, 1)), "{other:?}");
        }
        let elsewhere = [
            KeyView { program: 8, ..base },
            KeyView { class: 4, ..base },
            KeyView { colors: 2, ..base },
        ];
        for other in &elsewhere {
            assert!(!base.same(other) && !other.same(&base));
        }
    }

    /// A key written over from a view is the key made of it, whatever it
    /// held before.
    #[test]
    fn a_key_written_over_is_made_anew() {
        let wide = DrawState {
            blend: vec![ColorBlend::default(); 4],
            depth_write: true,
            ..DrawState::default()
        };
        let narrow = DrawState::default();
        let mut key = view(&wide, 4).to_key();
        let made = KeyView {
            program: 9,
            ..view(&narrow, 2)
        };
        made.write_to(&mut key);
        assert_eq!(key, made.to_key());
        assert!(!key.state.depth_write);
        assert_eq!((key.program, key.class, key.state.blend.len()), (9, 3, 2));
    }
}
