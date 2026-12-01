//! Passes and draws: an application's attachments, bindings and counts
//! turned into commands, each checked against what it names first.

use std::collections::HashMap;

use ash::vk;
use emblema_hal::{Error, Result};

use super::program::{descriptor_type, AttachmentKey, BindingKind, PassKey, PipelineKey};
use super::state::{
    DrawState, IndexType, LoadAction, MinMagFilter, MipFilter, SamplerDescriptor, StoreAction,
};
use super::texture::TextureType;
use super::{Buffer, Program, Texture};
use crate::resource::backend_err;
use crate::VulkanContext;

/// One color attachment of a pass.
#[derive(Debug, Clone, Copy)]
pub struct ColorAttachment<'a> {
    pub texture: &'a Texture,
    /// The level drawn into.
    pub level: u32,
    /// The slice drawn into: a cube face or an array layer.
    pub slice: u32,
    /// Where a multisampled `texture` is resolved to, with a `store` that
    /// resolves. Its base level, first slice.
    pub resolve: Option<&'a Texture>,
    pub load: LoadAction,
    pub store: StoreAction,
    /// What `LoadAction::Clear` clears to.
    pub clear: [f32; 4],
}

impl<'a> ColorAttachment<'a> {
    /// The texture's base level, cleared to `clear` and kept.
    pub fn cleared(texture: &'a Texture, clear: [f32; 4]) -> Self {
        Self {
            texture,
            level: 0,
            slice: 0,
            resolve: None,
            load: LoadAction::Clear,
            store: StoreAction::Store,
            clear,
        }
    }
}

/// The depth and stencil attachment of a pass.
#[derive(Debug, Clone, Copy)]
pub struct DepthStencilAttachment<'a> {
    pub texture: &'a Texture,
    pub depth_load: LoadAction,
    pub depth_store: StoreAction,
    pub depth_clear: f32,
    pub stencil_load: LoadAction,
    pub stencil_store: StoreAction,
    pub stencil_clear: u32,
}

impl<'a> DepthStencilAttachment<'a> {
    /// Cleared to the far plane and to zero, and discarded when the pass
    /// ends: what a pass that only needs depth while it draws wants.
    pub fn transient(texture: &'a Texture) -> Self {
        Self {
            texture,
            depth_load: LoadAction::Clear,
            depth_store: StoreAction::DontCare,
            depth_clear: 1.0,
            stencil_load: LoadAction::Clear,
            stencil_store: StoreAction::DontCare,
            stencil_clear: 0,
        }
    }
}

/// What a pass draws into.
#[derive(Debug, Clone, Default)]
pub struct PassTarget<'a> {
    pub colors: Vec<ColorAttachment<'a>>,
    pub depth_stencil: Option<DepthStencilAttachment<'a>>,
}

/// A vertex buffer for one slot of the program's layout.
#[derive(Debug, Clone, Copy)]
pub struct VertexBufferBinding<'a> {
    pub binding: u32,
    pub buffer: &'a Buffer,
    pub offset: u64,
}

/// The index buffer of an indexed draw.
#[derive(Debug, Clone, Copy)]
pub struct IndexBinding<'a> {
    pub buffer: &'a Buffer,
    pub offset: u64,
    pub ty: IndexType,
}

/// A range of a buffer for one uniform binding of the program.
#[derive(Debug, Clone, Copy)]
pub struct UniformBinding<'a> {
    pub binding: u32,
    pub buffer: &'a Buffer,
    pub offset: u64,
    pub length: u64,
}

/// A texture and how it is sampled, for one texture binding of the program.
#[derive(Debug, Clone, Copy)]
pub struct TextureBinding<'a> {
    pub binding: u32,
    pub texture: &'a Texture,
    pub sampler: SamplerDescriptor,
}

/// Where in the target a draw lands. Depth runs from `min_depth` to
/// `max_depth`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

/// The rectangle of the target a draw may touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scissor {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One draw, whole: nothing about it is carried over from the draw before.
///
/// An embedder that is handed state a call at a time keeps the current
/// values and fills one of these per draw, as Impeller's pass does with its
/// pipeline descriptor. Having it whole is what lets every range in it be
/// checked in one place.
#[derive(Debug, Clone, Copy)]
pub struct Draw<'a> {
    pub program: &'a Program,
    pub state: &'a DrawState,
    /// One for each buffer of the program's vertex layout.
    pub vertex_buffers: &'a [VertexBufferBinding<'a>],
    /// With this, `first` and `count` are indices; without, vertices.
    pub indices: Option<IndexBinding<'a>>,
    /// One for each uniform binding of the program.
    pub uniforms: &'a [UniformBinding<'a>],
    /// One for each texture binding of the program.
    pub textures: &'a [TextureBinding<'a>],
    /// The whole target when `None`.
    pub viewport: Option<Viewport>,
    /// The whole target when `None`.
    pub scissor: Option<Scissor>,
    pub stencil_reference: u32,
    pub first: u32,
    pub count: u32,
    pub instance_count: u32,
}

/// The pass being recorded.
struct ActivePass {
    render_pass: vk::RenderPass,
    extent: (u32, u32),
    samples: u32,
    colors: usize,
    depth_stencil: bool,
    /// Every image attached, which a draw in the pass may not sample.
    images: Vec<vk::Image>,
}

/// Commands being recorded for one submission.
///
/// Made by [`VulkanContext::gpu_begin`] and consumed by
/// [`VulkanContext::gpu_submit`] or [`VulkanContext::gpu_discard`]; one
/// dropped without either leaks what it made until the context goes.
/// Everything it is given a reference to must stay alive until then.
pub struct Encoder {
    /// Which recording this is, for what it uses to remember.
    serial: u64,
    cmd: vk::CommandBuffer,
    pass: Option<ActivePass>,
    /// Made for this submission and destroyed after it.
    views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,
    pools: Vec<vk::DescriptorPool>,
    /// The view each sampled texture is read through, by image.
    sampled: HashMap<vk::Image, vk::ImageView>,
}

impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encoder")
            .field("in_pass", &self.pass.is_some())
            .finish_non_exhaustive()
    }
}

/// A recording the device has been given and may not have finished.
///
/// From [`VulkanContext::gpu_submit_deferred`]. Ask it whether the device
/// is done with [`VulkanContext::gpu_wait`], and give it back with
/// [`VulkanContext::gpu_retire`]; one dropped without that leaks what its
/// recording made, and keeps everything it used, until the context goes.
pub struct Submission {
    encoder: Encoder,
    fence: vk::Fence,
}

impl std::fmt::Debug for Submission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Submission").finish_non_exhaustive()
    }
}

/// Sets a pool is made to hold. A pool that runs out is followed by another.
const SETS_PER_POOL: u32 = 64;
/// Descriptors of each kind per set a pool is sized for; a program with more
/// gets a pool of its own size.
const DESCRIPTORS_PER_SET: u32 = 8;

/// The layout an attachment rests in between passes: readable where it is
/// sampled, and its attachment layout otherwise.
fn rest_layout(texture: &Texture) -> vk::ImageLayout {
    if texture.desc.shader_read {
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    } else if texture.desc.format.is_depth_stencil() {
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
    } else {
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    }
}

const fn store_op(action: StoreAction) -> vk::AttachmentStoreOp {
    if action.stores() {
        vk::AttachmentStoreOp::STORE
    } else {
        vk::AttachmentStoreOp::DONT_CARE
    }
}

impl VulkanContext {
    /// Start recording a submission.
    pub fn gpu_begin(&mut self) -> Result<Encoder> {
        let cmd = self.begin_one_shot()?;
        Ok(Encoder {
            serial: self.gpu.begin(),
            cmd,
            pass: None,
            views: Vec::new(),
            framebuffers: Vec::new(),
            pools: Vec::new(),
            sampled: HashMap::new(),
        })
    }

    /// What is wrong with `target` as a pass, if anything, and otherwise its
    /// extent and sample count.
    fn check_target(&self, target: &PassTarget<'_>) -> Result<((u32, u32), u32)> {
        let limits = unsafe {
            self.raw_instance()
                .get_physical_device_properties(self.raw_physical_device())
        }
        .limits;
        if target.colors.is_empty() && target.depth_stencil.is_none() {
            return Err(Error::Unsupported("a pass with nothing to draw into"));
        }
        if target.colors.len() as u64 > u64::from(limits.max_color_attachments) {
            return Err(Error::LimitExceeded {
                what: "color attachments",
                requested: target.colors.len() as u64,
                limit: u64::from(limits.max_color_attachments),
            });
        }

        let mut shape: Option<((u32, u32), u32)> = None;
        let mut same_shape = |extent: (u32, u32), samples: u32| match shape {
            None => {
                shape = Some((extent, samples));
                Ok(())
            }
            Some(first) if first == (extent, samples) => Ok(()),
            Some(_) => Err(Error::Unsupported(
                "a pass whose attachments differ in size or sample count",
            )),
        };
        let mut images: Vec<vk::Image> = Vec::new();
        let mut once = |texture: &Texture| {
            if images.contains(&texture.image) {
                Err(Error::Unsupported("a texture attached to a pass twice"))
            } else {
                images.push(texture.image);
                Ok(())
            }
        };
        let loadable = |texture: &Texture, load: LoadAction| {
            if load == LoadAction::Load
                && (texture.layout.get() == vk::ImageLayout::UNDEFINED
                    || texture.desc.storage == super::StorageMode::DeviceTransient)
            {
                Err(Error::Unsupported(
                    "loading an attachment that holds nothing: never written, or transient",
                ))
            } else {
                Ok(())
            }
        };

        for color in &target.colors {
            let desc = &color.texture.desc;
            if !desc.render_target || desc.format.is_depth_stencil() {
                return Err(Error::Unsupported(
                    "a color attachment that was not made as a color render target",
                ));
            }
            if color.level >= desc.mip_levels || color.slice >= desc.slice_count() {
                return Err(Error::LimitExceeded {
                    what: "a color attachment's level or slice",
                    requested: u64::from(color.level.max(color.slice)),
                    limit: u64::from(desc.mip_levels.max(desc.slice_count()) - 1),
                });
            }
            same_shape(desc.level_extent(color.level), desc.sample_count)?;
            once(color.texture)?;
            loadable(color.texture, color.load)?;
            if color.load == LoadAction::Load
                && (color.level, color.slice) != (0, 0)
                && !self.capabilities().gpu.subresource_load
            {
                return Err(Error::Unsupported(
                    "loading an attachment that is not its texture's base level and first \
                     slice; this driver loads the base into it instead",
                ));
            }
            if desc.storage == super::StorageMode::DeviceTransient && color.store.stores() {
                return Err(Error::Unsupported(
                    "storing a transient attachment; its contents end with the pass",
                ));
            }
            match (color.resolve, color.store.resolves()) {
                (Some(resolve), true) => {
                    let to = &resolve.desc;
                    if desc.sample_count == 1
                        || to.sample_count != 1
                        || !to.render_target
                        || to.format != desc.format
                        || to.level_extent(0) != desc.level_extent(color.level)
                    {
                        return Err(Error::Unsupported(
                            "a resolve that is not from a multisampled texture to a \
                             single-sampled render target of the same format and size",
                        ));
                    }
                    once(resolve)?;
                }
                (None, false) => {}
                _ => {
                    return Err(Error::Unsupported(
                        "a resolve texture without a store action that resolves, or the reverse",
                    ));
                }
            }
        }
        if let Some(depth) = &target.depth_stencil {
            let desc = &depth.texture.desc;
            if !desc.render_target || !desc.format.is_depth_stencil() {
                return Err(Error::Unsupported(
                    "a depth and stencil attachment that was not made as one",
                ));
            }
            if depth.depth_store.resolves() || depth.stencil_store.resolves() {
                return Err(Error::Unsupported("resolving depth or stencil"));
            }
            same_shape(desc.level_extent(0), desc.sample_count)?;
            once(depth.texture)?;
            loadable(depth.texture, depth.depth_load)?;
            loadable(depth.texture, depth.stencil_load)?;
            if desc.storage == super::StorageMode::DeviceTransient
                && (depth.depth_store.stores() || depth.stencil_store.stores())
            {
                return Err(Error::Unsupported(
                    "storing a transient attachment; its contents end with the pass",
                ));
            }
        }
        let (extent, samples) = shape.expect("a pass has at least one attachment");
        if extent.0 > limits.max_framebuffer_width || extent.1 > limits.max_framebuffer_height {
            return Err(Error::LimitExceeded {
                what: "a pass's size",
                requested: u64::from(extent.0.max(extent.1)),
                limit: u64::from(
                    limits
                        .max_framebuffer_width
                        .min(limits.max_framebuffer_height),
                ),
            });
        }
        Ok((extent, samples))
    }

    /// Begin a pass that draws into `target`.
    ///
    /// Refused, with nothing recorded, when a pass is already open or the
    /// target is not one: an attachment of the wrong kind or shape, a level
    /// or slice a texture lacks, attachments that differ in size or sample
    /// count, a load of contents that do not exist, or a resolve that is not
    /// from four samples to one.
    pub fn gpu_begin_pass(&mut self, encoder: &mut Encoder, target: &PassTarget<'_>) -> Result<()> {
        if encoder.pass.is_some() {
            return Err(Error::Unsupported("a pass begun inside another"));
        }
        let (extent, samples) = self.check_target(target)?;
        let device = self.raw_device().clone();

        // Each attachment's key, its view and its clear value, in the order
        // the pass object lists them: colors, resolves, depth and stencil.
        let color_key = |texture: &Texture, samples, load, store| AttachmentKey {
            format: texture.desc.format.vk(),
            samples,
            load,
            store,
            stencil_load: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store: vk::AttachmentStoreOp::DONT_CARE,
            initial: rest_layout(texture),
            last: rest_layout(texture),
        };
        let key = PassKey {
            colors: target
                .colors
                .iter()
                .map(|c| color_key(c.texture, samples, c.load.vk(), store_op(c.store)))
                .collect(),
            resolves: target
                .colors
                .iter()
                .map(|c| {
                    c.resolve.map(|r| {
                        color_key(
                            r,
                            1,
                            vk::AttachmentLoadOp::DONT_CARE,
                            vk::AttachmentStoreOp::STORE,
                        )
                    })
                })
                .collect(),
            depth_stencil: target.depth_stencil.as_ref().map(|d| AttachmentKey {
                format: d.texture.desc.format.vk(),
                samples,
                load: d.depth_load.vk(),
                store: store_op(d.depth_store),
                stencil_load: d.stencil_load.vk(),
                stencil_store: store_op(d.stencil_store),
                initial: rest_layout(d.texture),
                last: rest_layout(d.texture),
            }),
        };
        let render_pass = self.gpu_render_pass(&key)?;

        // The whole image is brought to its resting layout before the pass,
        // not only the level and slice attached: one layout is tracked for
        // the image, and a pass that moved one level alone would leave the
        // rest behind it.
        let mut attached: Vec<(&Texture, u32, u32)> = target
            .colors
            .iter()
            .map(|c| (c.texture, c.level, c.slice))
            .collect();
        attached.extend(
            target
                .colors
                .iter()
                .filter_map(|c| c.resolve.map(|r| (r, 0, 0))),
        );
        attached.extend(target.depth_stencil.iter().map(|d| (d.texture, 0, 0)));

        let mut views = Vec::with_capacity(attached.len());
        for (texture, level, slice) in &attached {
            texture.last_used.set(encoder.serial);
            self.gpu_transition(encoder.cmd, texture, rest_layout(texture));
            let info = vk::ImageViewCreateInfo::default()
                .image(texture.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(texture.desc.format.vk())
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: texture.desc.format.aspects(),
                    base_mip_level: *level,
                    level_count: 1,
                    base_array_layer: *slice,
                    layer_count: 1,
                });
            match unsafe { device.create_image_view(&info, None) } {
                Ok(view) => views.push(view),
                Err(e) => {
                    // Kept for the submission to destroy with the rest.
                    encoder.views.extend(views);
                    return Err(backend_err("create_image_view", e));
                }
            }
        }
        encoder.views.extend(views.iter().copied());

        let framebuffer_info = vk::FramebufferCreateInfo::default()
            .render_pass(render_pass)
            .attachments(&views)
            .width(extent.0)
            .height(extent.1)
            .layers(1);
        let framebuffer = unsafe { device.create_framebuffer(&framebuffer_info, None) }
            .map_err(|e| backend_err("create_framebuffer", e))?;
        encoder.framebuffers.push(framebuffer);

        let mut clears: Vec<vk::ClearValue> = target
            .colors
            .iter()
            .map(|c| vk::ClearValue {
                color: vk::ClearColorValue { float32: c.clear },
            })
            .collect();
        clears.extend(
            target
                .colors
                .iter()
                .filter(|c| c.resolve.is_some())
                .map(|_| vk::ClearValue::default()),
        );
        clears.extend(target.depth_stencil.iter().map(|d| vk::ClearValue {
            depth_stencil: vk::ClearDepthStencilValue {
                depth: d.depth_clear,
                stencil: d.stencil_clear,
            },
        }));
        let begin = vk::RenderPassBeginInfo::default()
            .render_pass(render_pass)
            .framebuffer(framebuffer)
            .render_area(vk::Rect2D {
                offset: vk::Offset2D::default(),
                extent: vk::Extent2D {
                    width: extent.0,
                    height: extent.1,
                },
            })
            .clear_values(&clears);
        // SAFETY: the pass, framebuffer and views are alive until the
        // submission is, and the images are in the layouts the pass names.
        unsafe { device.cmd_begin_render_pass(encoder.cmd, &begin, vk::SubpassContents::INLINE) };

        encoder.pass = Some(ActivePass {
            render_pass,
            extent,
            samples,
            colors: target.colors.len(),
            depth_stencil: target.depth_stencil.is_some(),
            images: attached.iter().map(|(t, _, _)| t.image).collect(),
        });
        Ok(())
    }

    /// The render pass object for `key`, made the first time it is asked for.
    fn gpu_render_pass(&mut self, key: &PassKey) -> Result<vk::RenderPass> {
        if let Some(pass) = self.gpu.render_passes.get(key) {
            return Ok(*pass);
        }
        let describe = |a: &AttachmentKey| {
            vk::AttachmentDescription::default()
                .format(a.format)
                .samples(vk::SampleCountFlags::from_raw(a.samples))
                .load_op(a.load)
                .store_op(a.store)
                .stencil_load_op(a.stencil_load)
                .stencil_store_op(a.stencil_store)
                .initial_layout(a.initial)
                .final_layout(a.last)
        };
        let mut attachments: Vec<vk::AttachmentDescription> =
            key.colors.iter().map(describe).collect();
        let color_refs: Vec<vk::AttachmentReference> = (0..key.colors.len() as u32)
            .map(|index| vk::AttachmentReference {
                attachment: index,
                layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            })
            .collect();
        let mut resolve_refs = Vec::with_capacity(key.resolves.len());
        for resolve in &key.resolves {
            resolve_refs.push(match resolve {
                Some(resolve) => {
                    attachments.push(describe(resolve));
                    vk::AttachmentReference {
                        attachment: attachments.len() as u32 - 1,
                        layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    }
                }
                None => vk::AttachmentReference {
                    attachment: vk::ATTACHMENT_UNUSED,
                    layout: vk::ImageLayout::UNDEFINED,
                },
            });
        }
        let depth_ref = key.depth_stencil.as_ref().map(|depth| {
            attachments.push(describe(depth));
            vk::AttachmentReference {
                attachment: attachments.len() as u32 - 1,
                layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            }
        });
        let mut subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_refs);
        if key.resolves.iter().any(Option::is_some) {
            subpass = subpass.resolve_attachments(&resolve_refs);
        }
        if let Some(depth_ref) = &depth_ref {
            subpass = subpass.depth_stencil_attachment(depth_ref);
        }
        let subpasses = [subpass];
        let info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses);
        let pass = unsafe { self.raw_device().create_render_pass(&info, None) }
            .map_err(|e| backend_err("create_render_pass", e))?;
        self.gpu.render_passes.insert(key.clone(), pass);
        Ok(pass)
    }

    /// What is wrong with `draw` in the open pass, if anything.
    fn check_draw(&self, pass: &ActivePass, draw: &Draw<'_>) -> Result<()> {
        let limits = unsafe {
            self.raw_instance()
                .get_physical_device_properties(self.raw_physical_device())
        }
        .limits;
        let program = draw.program;
        let end = u64::from(draw.first) + u64::from(draw.count);

        if draw.vertex_buffers.len() != program.layout.buffers.len() {
            return Err(Error::Unsupported(
                "a draw without exactly one vertex buffer for each the program reads",
            ));
        }
        for (index, bound) in draw.vertex_buffers.iter().enumerate() {
            let Some(stride) = program.layout.stride(bound.binding) else {
                return Err(Error::Unsupported(
                    "a vertex buffer for a slot the program does not have",
                ));
            };
            if draw.vertex_buffers[..index]
                .iter()
                .any(|b| b.binding == bound.binding)
            {
                return Err(Error::Unsupported("a vertex buffer slot bound twice"));
            }
            // With indices, which vertices are read is in the index data,
            // and the pipeline's robust access is what bounds it. Without,
            // it is `first` to `end`, and those must be in the buffer.
            let needed = if draw.indices.is_some() {
                0
            } else {
                end.saturating_mul(u64::from(stride))
            };
            let available = bound.buffer.size().checked_sub(bound.offset);
            if available.is_none_or(|available| needed > available) {
                return Err(Error::LimitExceeded {
                    what: "the vertices a draw reads, which must be inside its buffer",
                    requested: bound.offset.saturating_add(needed),
                    limit: bound.buffer.size(),
                });
            }
        }
        if let Some(indices) = &draw.indices {
            let size = indices.ty.size();
            let needed = end.saturating_mul(size);
            if indices.offset % size != 0 {
                return Err(Error::Unsupported(
                    "an index buffer offset that is not a multiple of the index size",
                ));
            }
            if !indices.buffer.contains(indices.offset, needed) {
                return Err(Error::LimitExceeded {
                    what: "the indices a draw reads, which must be inside their buffer",
                    requested: indices.offset.saturating_add(needed),
                    limit: indices.buffer.size(),
                });
            }
        }

        let wanted = |kind| program.bindings.iter().filter(move |b| b.kind == kind);
        if draw.uniforms.len() != wanted(BindingKind::UniformBuffer).count()
            || draw.textures.len() != wanted(BindingKind::SampledTexture).count()
        {
            return Err(Error::Unsupported(
                "a draw without exactly one uniform or texture for each binding the program has",
            ));
        }
        let alignment = limits.min_uniform_buffer_offset_alignment.max(1);
        for uniform in draw.uniforms {
            if !wanted(BindingKind::UniformBuffer).any(|b| b.binding == uniform.binding)
                || draw
                    .uniforms
                    .iter()
                    .filter(|u| u.binding == uniform.binding)
                    .count()
                    != 1
            {
                return Err(Error::Unsupported(
                    "a uniform for a binding the program does not have, or bound twice",
                ));
            }
            if uniform.offset % alignment != 0 {
                return Err(Error::LimitExceeded {
                    what: "a uniform range's offset, which must be a multiple of the \
                           device's alignment; the limit is that alignment",
                    requested: uniform.offset,
                    limit: alignment,
                });
            }
            if uniform.length == 0 || !uniform.buffer.contains(uniform.offset, uniform.length) {
                return Err(Error::LimitExceeded {
                    what: "a uniform range, which must be inside its buffer and not empty",
                    requested: uniform.offset.saturating_add(uniform.length),
                    limit: uniform.buffer.size(),
                });
            }
            if uniform.length > u64::from(limits.max_uniform_buffer_range) {
                return Err(Error::LimitExceeded {
                    what: "a uniform range's length",
                    requested: uniform.length,
                    limit: u64::from(limits.max_uniform_buffer_range),
                });
            }
        }
        for bound in draw.textures {
            if !wanted(BindingKind::SampledTexture).any(|b| b.binding == bound.binding)
                || draw
                    .textures
                    .iter()
                    .filter(|t| t.binding == bound.binding)
                    .count()
                    != 1
            {
                return Err(Error::Unsupported(
                    "a texture for a binding the program does not have, or bound twice",
                ));
            }
            let desc = &bound.texture.desc;
            if !desc.shader_read || desc.sample_count != 1 {
                return Err(Error::Unsupported(
                    "sampling a texture that was not made to be read by a shader",
                ));
            }
            if pass.images.contains(&bound.texture.image) {
                return Err(Error::Unsupported(
                    "sampling a texture the pass is drawing into",
                ));
            }
            // A layout cannot change inside a pass, so a texture is sampled
            // as it was left: by a write, or by the pass that drew it.
            if bound.texture.layout.get() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL {
                return Err(Error::Unsupported(
                    "sampling a texture nothing has written or drawn",
                ));
            }
            let linear = bound.sampler.min_filter == MinMagFilter::Linear
                || bound.sampler.mag_filter == MinMagFilter::Linear
                || bound.sampler.mip_filter == MipFilter::Linear;
            if linear && !self.gpu_format_support(desc.format).filter {
                return Err(Error::Unsupported(
                    "a linear filter on a format this device samples only at the nearest texel",
                ));
            }
        }

        if let Some(viewport) = &draw.viewport {
            let fits = viewport.width > 0.0
                && viewport.height > 0.0
                && viewport.width <= limits.max_viewport_dimensions[0] as f32
                && viewport.height <= limits.max_viewport_dimensions[1] as f32
                && [viewport.x, viewport.y, viewport.width, viewport.height]
                    .iter()
                    .all(|v| v.is_finite())
                && (0.0..=1.0).contains(&viewport.min_depth)
                && (0.0..=1.0).contains(&viewport.max_depth);
            if !fits {
                return Err(Error::Unsupported(
                    "a viewport that is empty, not finite, larger than the device \
                     allows, or with a depth outside zero to one",
                ));
            }
        }
        if draw.instance_count == 0 {
            return Err(Error::Unsupported("a draw of no instances"));
        }
        Ok(())
    }

    /// Record one draw in the open pass.
    ///
    /// Refused, with nothing recorded, when no pass is open or anything the
    /// draw names is not what the program reads, or is outside the buffer it
    /// is read from: see each field of [`Draw`]. An indexed draw's vertices
    /// are bounded by the pipeline's robust access where the device has it
    /// ([`emblema_hal::GpuSupport::pipeline_robustness`]), since which are
    /// read is in the index data. A draw of nothing is accepted and records
    /// nothing.
    pub fn gpu_draw(&mut self, encoder: &mut Encoder, draw: &Draw<'_>) -> Result<()> {
        let Some(pass) = &encoder.pass else {
            return Err(Error::Unsupported("a draw outside a pass"));
        };
        self.check_draw(pass, draw)?;
        if draw.count == 0 {
            return Ok(());
        }
        let extent = pass.extent;
        // Everything the draw reads is in use until this recording is over.
        let serial = encoder.serial;
        draw.program.last_used.set(serial);
        for bound in draw.vertex_buffers {
            bound.buffer.last_used.set(serial);
        }
        if let Some(indices) = &draw.indices {
            indices.buffer.last_used.set(serial);
        }
        for uniform in draw.uniforms {
            uniform.buffer.last_used.set(serial);
        }
        for bound in draw.textures {
            bound.texture.last_used.set(serial);
        }

        // One blend entry per color attachment, whatever the caller gave.
        let mut state = draw.state.clone();
        state.blend.resize(pass.colors, Default::default());
        let key = PipelineKey {
            program: draw.program.id,
            render_pass: pass.render_pass,
            state,
            samples: pass.samples,
            depth_stencil: pass.depth_stencil,
        };
        let pipeline = self.gpu_pipeline(draw.program, key)?;
        let set = self.gpu_descriptor_set(encoder, draw)?;

        let device = self.raw_device().clone();
        let cmd = encoder.cmd;
        let viewport = draw.viewport.unwrap_or(Viewport {
            x: 0.0,
            y: 0.0,
            width: extent.0 as f32,
            height: extent.1 as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        });
        // Clipped to the target: a scissor may not reach outside what the
        // pass renders to.
        let scissor = draw.scissor.unwrap_or(Scissor {
            x: 0,
            y: 0,
            width: extent.0,
            height: extent.1,
        });
        let left = scissor.x.min(extent.0);
        let top = scissor.y.min(extent.1);
        let scissor = vk::Rect2D {
            offset: vk::Offset2D {
                x: left as i32,
                y: top as i32,
            },
            extent: vk::Extent2D {
                width: scissor.width.min(extent.0 - left),
                height: scissor.height.min(extent.1 - top),
            },
        };
        // SAFETY: every handle is alive until the submission is, each range
        // was checked against its buffer above, and the pass is open.
        unsafe {
            device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
            device.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    x: viewport.x,
                    y: viewport.y,
                    width: viewport.width,
                    height: viewport.height,
                    min_depth: viewport.min_depth,
                    max_depth: viewport.max_depth,
                }],
            );
            device.cmd_set_scissor(cmd, 0, &[scissor]);
            device.cmd_set_stencil_reference(
                cmd,
                vk::StencilFaceFlags::FRONT_AND_BACK,
                draw.stencil_reference,
            );
            for bound in draw.vertex_buffers {
                device.cmd_bind_vertex_buffers(
                    cmd,
                    bound.binding,
                    &[bound.buffer.buffer],
                    &[bound.offset],
                );
            }
            if let Some(set) = set {
                device.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    draw.program.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
            }
            match &draw.indices {
                Some(indices) => {
                    device.cmd_bind_index_buffer(
                        cmd,
                        indices.buffer.buffer,
                        indices.offset,
                        indices.ty.vk(),
                    );
                    device.cmd_draw_indexed(cmd, draw.count, draw.instance_count, draw.first, 0, 0);
                }
                None => device.cmd_draw(cmd, draw.count, draw.instance_count, draw.first, 0),
            }
        }
        Ok(())
    }

    /// A descriptor set holding the draw's uniforms and textures, or `None`
    /// for a program that reads neither.
    fn gpu_descriptor_set(
        &mut self,
        encoder: &mut Encoder,
        draw: &Draw<'_>,
    ) -> Result<Option<vk::DescriptorSet>> {
        let program = draw.program;
        if program.bindings.is_empty() {
            return Ok(None);
        }
        let device = self.raw_device().clone();
        let layouts = [program.set_layout];
        let allocate = |pool: vk::DescriptorPool| {
            let info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(pool)
                .set_layouts(&layouts);
            // SAFETY: the pool and the layout are alive.
            unsafe { device.allocate_descriptor_sets(&info) }.map(|sets| sets[0])
        };
        // The last pool first; one that is full, or too small for this
        // program, is followed by a new one sized for it.
        let set = match encoder.pools.last().map(|pool| allocate(*pool)) {
            Some(Ok(set)) => set,
            _ => {
                let per_set = DESCRIPTORS_PER_SET.max(program.bindings.len() as u32);
                let sizes = [
                    vk::DescriptorPoolSize {
                        ty: vk::DescriptorType::UNIFORM_BUFFER,
                        descriptor_count: SETS_PER_POOL * per_set,
                    },
                    vk::DescriptorPoolSize {
                        ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                        descriptor_count: SETS_PER_POOL * per_set,
                    },
                ];
                let info = vk::DescriptorPoolCreateInfo::default()
                    .max_sets(SETS_PER_POOL)
                    .pool_sizes(&sizes);
                let pool = unsafe { device.create_descriptor_pool(&info, None) }
                    .map_err(|e| backend_err("create_descriptor_pool", e))?;
                encoder.pools.push(pool);
                allocate(pool).map_err(|e| backend_err("allocate_descriptor_sets", e))?
            }
        };

        let buffer_infos: Vec<vk::DescriptorBufferInfo> = draw
            .uniforms
            .iter()
            .map(|u| vk::DescriptorBufferInfo {
                buffer: u.buffer.buffer,
                offset: u.offset,
                range: u.length,
            })
            .collect();
        let mut image_infos = Vec::with_capacity(draw.textures.len());
        for bound in draw.textures {
            image_infos.push(vk::DescriptorImageInfo {
                sampler: self.gpu_sampler(bound.sampler)?,
                image_view: self.gpu_sampled_view(encoder, bound.texture)?,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            });
        }
        let mut writes = Vec::with_capacity(buffer_infos.len() + image_infos.len());
        for (uniform, info) in draw.uniforms.iter().zip(&buffer_infos) {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(uniform.binding)
                    .descriptor_type(descriptor_type(BindingKind::UniformBuffer))
                    .buffer_info(std::slice::from_ref(info)),
            );
        }
        for (bound, info) in draw.textures.iter().zip(&image_infos) {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(bound.binding)
                    .descriptor_type(descriptor_type(BindingKind::SampledTexture))
                    .image_info(std::slice::from_ref(info)),
            );
        }
        // SAFETY: every binding the layout has is written, with a buffer
        // range checked against its buffer or a view of a readable image.
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        Ok(Some(set))
    }

    /// The view a texture is sampled through: every level and slice, as the
    /// kind of image it is. One per texture per submission.
    fn gpu_sampled_view(
        &mut self,
        encoder: &mut Encoder,
        texture: &Texture,
    ) -> Result<vk::ImageView> {
        if let Some(view) = encoder.sampled.get(&texture.image) {
            return Ok(*view);
        }
        let desc = &texture.desc;
        let view_type = match desc.ty {
            TextureType::Cube => vk::ImageViewType::CUBE,
            _ if desc.layers > 1 => vk::ImageViewType::TYPE_2D_ARRAY,
            _ => vk::ImageViewType::TYPE_2D,
        };
        let info = vk::ImageViewCreateInfo::default()
            .image(texture.image)
            .view_type(view_type)
            .format(desc.format.vk())
            .subresource_range(vk::ImageSubresourceRange {
                // A view that is sampled names one aspect: depth, where a
                // format has both.
                aspect_mask: if desc.format.aspects().contains(vk::ImageAspectFlags::DEPTH) {
                    vk::ImageAspectFlags::DEPTH
                } else {
                    desc.format.aspects()
                },
                base_mip_level: 0,
                level_count: desc.mip_levels,
                base_array_layer: 0,
                layer_count: desc.slice_count(),
            });
        let view = unsafe { self.raw_device().create_image_view(&info, None) }
            .map_err(|e| backend_err("create_image_view", e))?;
        encoder.views.push(view);
        encoder.sampled.insert(texture.image, view);
        Ok(view)
    }

    /// End the open pass.
    pub fn gpu_end_pass(&mut self, encoder: &mut Encoder) -> Result<()> {
        if encoder.pass.take().is_none() {
            return Err(Error::Unsupported("ending a pass that was not begun"));
        }
        // SAFETY: a pass is open on this command buffer.
        unsafe { self.raw_device().cmd_end_render_pass(encoder.cmd) };
        Ok(())
    }

    /// Submit what was recorded, without waiting for the device.
    ///
    /// The [`Submission`] says when the device has finished it, and is
    /// given back to [`Self::gpu_retire`]. Until then everything the
    /// recording used is kept: a buffer, texture or program destroyed in the
    /// meantime is released when the submission is retired, and a buffer
    /// written in the meantime is written into new memory.
    ///
    /// A pass left open is an error, and the recording is discarded.
    pub fn gpu_submit_deferred(&mut self, mut encoder: Encoder) -> Result<Submission> {
        if encoder.pass.take().is_some() {
            // SAFETY: a pass is open; ending it makes the buffer one that
            // can be freed.
            unsafe { self.raw_device().cmd_end_render_pass(encoder.cmd) };
            self.gpu_discard(encoder);
            return Err(Error::Unsupported("a submission with a pass left open"));
        }
        match self.submit_one_shot_deferred(encoder.cmd) {
            Ok(fence) => {
                self.gpu.submit(encoder.serial);
                Ok(Submission { encoder, fence })
            }
            Err(e) => {
                // Ended by the attempt, or not; freed either way, as a
                // recording that was never submitted.
                self.free_one_shot(encoder.cmd);
                self.release_encoder(&mut encoder);
                self.gpu_finish(encoder.serial);
                Err(e)
            }
        }
    }

    /// Whether the device has finished `submission`, waiting up to
    /// `timeout` to find out. Zero asks without waiting.
    pub fn gpu_wait(&self, submission: &Submission, timeout: std::time::Duration) -> Result<bool> {
        self.fence_signaled(submission.fence, timeout)
    }

    /// Release what a submission held, and what was kept for it, once the
    /// device has finished it; waits for that if it has not.
    ///
    /// An error is the device being lost. Everything is released then too:
    /// a lost device executes nothing.
    pub fn gpu_retire(&mut self, mut submission: Submission) -> Result<()> {
        let finished = self
            .fence_signaled(submission.fence, std::time::Duration::MAX)
            .map(|_| ());
        self.destroy_fence(submission.fence);
        self.free_one_shot(submission.encoder.cmd);
        self.release_encoder(&mut submission.encoder);
        self.gpu_finish(submission.encoder.serial);
        finished
    }

    /// Submit what was recorded and wait for the device to finish it.
    ///
    /// [`Self::gpu_submit_deferred`] and [`Self::gpu_retire`] in one.
    pub fn gpu_submit(&mut self, encoder: Encoder) -> Result<()> {
        let submission = self.gpu_submit_deferred(encoder)?;
        self.gpu_retire(submission)
    }

    /// Give up a recording without submitting it.
    ///
    /// What it used is free of it: anything destroyed while it was being
    /// recorded is released now.
    pub fn gpu_discard(&mut self, mut encoder: Encoder) {
        let device = self.raw_device().clone();
        // SAFETY: never submitted, so nothing is executing it. Ending a
        // buffer that is recording is what allows it to be freed; an error
        // from that changes nothing about freeing it.
        unsafe {
            if encoder.pass.take().is_some() {
                device.cmd_end_render_pass(encoder.cmd);
            }
            let _ = device.end_command_buffer(encoder.cmd);
        }
        self.free_one_shot(encoder.cmd);
        self.release_encoder(&mut encoder);
        self.gpu_finish(encoder.serial);
    }

    /// Destroy what an encoder made for its submission, which is over.
    fn release_encoder(&mut self, encoder: &mut Encoder) {
        let device = self.raw_device().clone();
        // SAFETY: the submission that used these was waited on, or never
        // made.
        unsafe {
            for framebuffer in encoder.framebuffers.drain(..) {
                device.destroy_framebuffer(framebuffer, None);
            }
            for view in encoder.views.drain(..) {
                device.destroy_image_view(view, None);
            }
            for pool in encoder.pools.drain(..) {
                device.destroy_descriptor_pool(pool, None);
            }
        }
        encoder.sampled.clear();
    }
}
