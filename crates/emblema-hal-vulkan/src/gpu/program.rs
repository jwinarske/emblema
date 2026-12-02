//! Programs: a vertex and fragment pair with the layout of what they read,
//! and the pipelines built from one as draws ask for them.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ffi::CString;
use std::sync::{Arc, Mutex};

use ash::vk;
use emblema_hal::{Error, Result};

use super::state::{DrawState, PolygonMode, SamplerDescriptor};
use super::Shader;
use super::ShaderStage;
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

    const fn vk(self) -> vk::Format {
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

/// One vertex buffer slot: the bytes from one vertex to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VertexBufferLayout {
    pub binding: u32,
    pub stride: u32,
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
        self.buffers
            .iter()
            .find(|b| b.binding == binding)
            .map(|b| b.stride)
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

/// A vertex and fragment pair and the layout of what they read, as
/// `flutter_gpu`'s `RenderPipeline`.
///
/// It is not yet a Vulkan pipeline: one is built, and kept, for each
/// [`DrawState`] and pass it is drawn with. Released with
/// [`VulkanContext::gpu_destroy_program`], which takes those with it. Its
/// two shaders must outlive it.
#[derive(Debug)]
pub struct Program {
    pub(crate) id: u64,
    /// The recordings that drew with it and are not over.
    pub(crate) users: Users,
    vertex: (vk::ShaderModule, CString),
    fragment: (vk::ShaderModule, CString),
    pub(crate) layout: VertexLayout,
    pub(crate) bindings: Vec<Binding>,
    pub(crate) set_layout: vk::DescriptorSetLayout,
    pub(crate) pipeline_layout: vk::PipelineLayout,
}

impl Program {
    /// What its vertex stage reads.
    pub fn vertex_layout(&self) -> &VertexLayout {
        &self.layout
    }

    /// What it reads besides its vertices.
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }
}

/// What a pipeline is built for, and kept under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PipelineKey {
    pub(crate) program: u64,
    /// By handle: one render pass object per set of attachments, from
    /// [`State::render_passes`], so equal handles are equal passes.
    pub(crate) render_pass: vk::RenderPass,
    /// With `blend` already one entry per color attachment.
    pub(crate) state: DrawState,
    pub(crate) samples: u32,
    pub(crate) depth_stencil: bool,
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

/// What the context keeps for this module: the objects made on demand and
/// shared between draws, which go when the context does.
#[derive(Default)]
pub(crate) struct State {
    next_program: u64,
    pub(crate) render_passes: HashMap<PassKey, vk::RenderPass>,
    pub(crate) pipelines: HashMap<PipelineKey, vk::Pipeline>,
    samplers: HashMap<SamplerDescriptor, vk::Sampler>,
    /// The last serial given to a recording.
    last_serial: u64,
    /// The recording begun and not yet submitted or given up. One at a
    /// time: a texture's layout is tracked as commands are recorded, so
    /// recordings have to reach the queue in the order they were made, and
    /// with one open at a time there is no other order.
    recording: Option<u64>,
    /// Submissions made and not yet retired.
    submitted: BTreeSet<u64>,
    /// What was destroyed while recordings or submissions still used it,
    /// with every one that did: released when the last of them is over.
    graveyard: Vec<(Vec<u64>, Dead)>,
    /// Recordings and submissions whose owner dropped them, put here by
    /// their `Drop` for the context to clean up after.
    pub(crate) dropped: Arc<Mutex<Vec<super::pass::Work>>>,
    /// Submissions the context has taken over: dropped ones, and ones a
    /// retire gave up waiting for. Released when their fences signal.
    pub(crate) adopted: Vec<super::pass::Work>,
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
    pub(crate) fn mark(&self, serial: u64) {
        let mut users = self.0.borrow_mut();
        if !users.contains(&serial) {
            users.push(serial);
        }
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
    /// `serial` reads `[start, end)`.
    pub(crate) fn mark(&self, serial: u64, start: u64, end: u64) {
        let mut ranges = self.0.borrow_mut();
        match ranges.iter_mut().find(|(user, _, _)| *user == serial) {
            Some((_, low, high)) => {
                *low = (*low).min(start);
                *high = (*high).max(end);
            }
            None => ranges.push((serial, start, end)),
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
    },
    Program {
        pipelines: Vec<vk::Pipeline>,
        pipeline_layout: vk::PipelineLayout,
        set_layout: vk::DescriptorSetLayout,
    },
}

impl State {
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
        self.recording == Some(serial) || self.submitted.contains(&serial)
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
            for (_, pass) in self.render_passes.drain() {
                device.destroy_render_pass(pass, None);
            }
            for (_, sampler) in self.samplers.drain() {
                device.destroy_sampler(sampler, None);
            }
        }
    }
}

impl VulkanContext {
    /// Make a program from a vertex and a fragment shader.
    ///
    /// `layout` is what the vertex stage reads and `bindings` what either
    /// stage reads besides, both as the shaders declare them; they come from
    /// the shaders' reflection, which this does not read. Refused when the
    /// layout contradicts itself, a binding is named twice or read by
    /// neither stage, or there are more of anything than the device takes,
    /// or a stride or an offset longer than it takes.
    pub fn gpu_create_program(
        &mut self,
        vertex: &Shader,
        fragment: &Shader,
        layout: VertexLayout,
        bindings: Vec<Binding>,
    ) -> Result<Program> {
        if vertex.stage != ShaderStage::Vertex || fragment.stage != ShaderStage::Fragment {
            return Err(Error::Unsupported(
                "a program whose shaders are not a vertex and a fragment stage, in that order",
            ));
        }
        layout.check()?;
        let limits = unsafe {
            self.raw_instance()
                .get_physical_device_properties(self.raw_physical_device())
        }
        .limits;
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

        let vk_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = bindings
            .iter()
            .map(|b| {
                let mut stages = vk::ShaderStageFlags::empty();
                if b.vertex {
                    stages |= vk::ShaderStageFlags::VERTEX;
                }
                if b.fragment {
                    stages |= vk::ShaderStageFlags::FRAGMENT;
                }
                vk::DescriptorSetLayoutBinding::default()
                    .binding(b.binding)
                    .descriptor_type(descriptor_type(b.kind))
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
        Ok(Program {
            id,
            users: Users::default(),
            vertex: (vertex.module, vertex.entry.clone()),
            fragment: (fragment.module, fragment.entry.clone()),
            layout,
            bindings,
            set_layout,
            pipeline_layout,
        })
    }

    /// Release a program, and every pipeline built from it.
    ///
    /// At once where nothing unfinished drew with it, and when the last
    /// recording or submission that did is over otherwise. Either way no
    /// later draw can use it.
    pub fn gpu_destroy_program(&mut self, program: Program) {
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
        let dead = Dead::Program {
            pipelines,
            pipeline_layout: program.pipeline_layout,
            set_layout: program.set_layout,
        };
        self.gpu_bury_or_release(program.users.live(&self.gpu), dead);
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
            Dead::Texture { image, memory } => {
                // SAFETY: nothing unfinished uses it. The image goes before
                // its memory.
                unsafe { device.destroy_image(image, None) };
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
            Dead::Program {
                pipelines,
                pipeline_layout,
                set_layout,
            } => {
                // SAFETY: nothing unfinished draws with them, and the
                // layouts go after the pipelines made with them.
                unsafe {
                    for pipeline in pipelines {
                        device.destroy_pipeline(pipeline, None);
                    }
                    device.destroy_pipeline_layout(pipeline_layout, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                }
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

    /// How many pipelines have been built for programs still alive: one per
    /// program, state and pass that a draw has asked for.
    pub fn gpu_pipeline_count(&self) -> usize {
        self.gpu.pipelines.len()
    }

    /// The sampler for `desc`, made the first time it is asked for and kept
    /// for the context.
    pub(crate) fn gpu_sampler(&mut self, desc: SamplerDescriptor) -> Result<vk::Sampler> {
        if let Some(sampler) = self.gpu.samplers.get(&desc) {
            return Ok(*sampler);
        }
        let info = vk::SamplerCreateInfo::default()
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

    /// The pipeline for `key`, built the first time a draw asks for it.
    pub(crate) fn gpu_pipeline(
        &mut self,
        program: &Program,
        key: PipelineKey,
    ) -> Result<vk::Pipeline> {
        if let Some(pipeline) = self.gpu.pipelines.get(&key) {
            return Ok(*pipeline);
        }
        let state = &key.state;
        if state.polygon_mode == PolygonMode::Line && !self.capabilities().gpu.fill_mode_non_solid {
            return Err(Error::Unsupported(
                "the line polygon mode; this device only fills",
            ));
        }

        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(program.vertex.0)
                .name(&program.vertex.1),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(program.fragment.0)
                .name(&program.fragment.1),
        ];
        let vertex_bindings: Vec<vk::VertexInputBindingDescription> = program
            .layout
            .buffers
            .iter()
            .map(|b| {
                vk::VertexInputBindingDescription::default()
                    .binding(b.binding)
                    .stride(b.stride)
                    .input_rate(vk::VertexInputRate::VERTEX)
            })
            .collect();
        let vertex_attributes: Vec<vk::VertexInputAttributeDescription> = program
            .layout
            .attributes
            .iter()
            .map(|a| {
                vk::VertexInputAttributeDescription::default()
                    .location(a.location)
                    .binding(a.binding)
                    .format(a.format.vk())
                    .offset(a.offset)
            })
            .collect();
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&vertex_bindings)
            .vertex_attribute_descriptions(&vertex_attributes);
        let input_assembly =
            vk::PipelineInputAssemblyStateCreateInfo::default().topology(state.primitive.vk());
        // Counts only: both are set while recording.
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(state.polygon_mode.vk())
            .cull_mode(state.cull_mode.vk())
            .front_face(state.winding.vk())
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::from_raw(key.samples));
        // `Always` with no write is what "no depth test" is spelled as; the
        // test is then left off, which is the same picture and lets a driver
        // skip the depth buffer.
        let depth_test =
            state.depth_write || state.depth_compare != super::state::CompareFunction::Always;
        let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(depth_test)
            .depth_write_enable(state.depth_write)
            .depth_compare_op(state.depth_compare.vk())
            .stencil_test_enable(state.uses_stencil())
            .front(state.stencil_front.vk())
            .back(state.stencil_back.vk());
        let blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> = state
            .blend
            .iter()
            .map(|b| {
                vk::PipelineColorBlendAttachmentState::default()
                    .blend_enable(b.enabled)
                    .src_color_blend_factor(b.source_color.vk())
                    .dst_color_blend_factor(b.destination_color.vk())
                    .color_blend_op(b.color_operation.vk())
                    .src_alpha_blend_factor(b.source_alpha.vk())
                    .dst_alpha_blend_factor(b.destination_alpha.vk())
                    .alpha_blend_op(b.alpha_operation.vk())
                    .color_write_mask(vk::ColorComponentFlags::RGBA)
            })
            .collect();
        let color_blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
        let dynamic_states = [
            vk::DynamicState::VIEWPORT,
            vk::DynamicState::SCISSOR,
            vk::DynamicState::STENCIL_REFERENCE,
        ];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        // An application's shaders read these buffers, and an index's value
        // is data nothing here can check. Robust access for this pipeline
        // alone, where the device has it: the 2D renderer's pipelines pay
        // nothing, which on V3D is a third of a frame.
        let mut robustness = vk::PipelineRobustnessCreateInfoEXT::default()
            .uniform_buffers(vk::PipelineRobustnessBufferBehaviorEXT::ROBUST_BUFFER_ACCESS)
            .vertex_inputs(vk::PipelineRobustnessBufferBehaviorEXT::ROBUST_BUFFER_ACCESS)
            .storage_buffers(vk::PipelineRobustnessBufferBehaviorEXT::DEVICE_DEFAULT)
            .images(vk::PipelineRobustnessImageBehaviorEXT::DEVICE_DEFAULT);

        let mut info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic)
            .layout(program.pipeline_layout)
            .render_pass(key.render_pass)
            .subpass(0);
        if key.depth_stencil {
            info = info.depth_stencil_state(&depth_stencil);
        }
        if self.capabilities().gpu.pipeline_robustness {
            info = info.push_next(&mut robustness);
        }

        // SAFETY: every struct above outlives the call, and the modules,
        // layout and render pass are alive.
        let pipeline = unsafe {
            self.raw_device()
                .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
        }
        .map_err(|(_, e)| backend_err("create_graphics_pipelines", e))?[0];
        self.gpu.pipelines.insert(key, pipeline);
        Ok(pipeline)
    }
}

pub(crate) const fn descriptor_type(kind: BindingKind) -> vk::DescriptorType {
    match kind {
        BindingKind::UniformBuffer => vk::DescriptorType::UNIFORM_BUFFER,
        BindingKind::SampledTexture => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            stride: 4
        })));
        assert!(VertexLayout::default().check().is_ok());
    }
}
