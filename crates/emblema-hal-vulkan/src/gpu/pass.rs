//! Passes and draws: an application's attachments, bindings and counts
//! turned into commands, each checked against what it names first.

use std::collections::HashMap;
use std::sync::Arc;

use ash::vk;
use emblema_hal::{Error, Result};

use super::job::RenderPass;
use super::program::{
    descriptor_type, AsKeyView, AttachmentKey, BindingKind, FramebufferKey, KeyView, PassKey,
    PipelineKey, VertexStep,
};
use super::shader::SampledShape;
use super::state::{
    DrawState, IndexType, LoadAction, MinMagFilter, MipFilter, SamplerDescriptor, StoreAction,
};
use super::texture::{Layout, Snapshot};
use super::{Buffer, PixelFormat, Program, SubmissionWaiter, Texture};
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
    /// The level drawn into.
    pub level: u32,
    /// The slice drawn into: a cube face or an array layer.
    pub slice: u32,
    pub depth_load: LoadAction,
    pub depth_store: StoreAction,
    pub depth_clear: f32,
    pub stencil_load: LoadAction,
    pub stencil_store: StoreAction,
    pub stencil_clear: u32,
}

impl<'a> DepthStencilAttachment<'a> {
    /// The texture's base level, cleared to the far plane and to zero, and
    /// discarded when the pass ends: what a pass that only needs depth while
    /// it draws wants.
    pub fn transient(texture: &'a Texture) -> Self {
        Self {
            texture,
            level: 0,
            slice: 0,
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
///
/// The texture is sampled through a view of its own shape, which has to be
/// the one the shader's sampler at `binding` declares: a 2D texture of one
/// layer through a `sampler2D`, a [`TextureType::Texture2DArray`] or a 2D
/// texture of layers through a `sampler2DArray`, and a cube through a
/// `samplerCube`. Another is refused, since the draw would be undefined.
///
/// [`TextureType::Texture2DArray`]: super::TextureType::Texture2DArray
#[derive(Debug, Clone, Copy)]
pub struct TextureBinding<'a> {
    pub binding: u32,
    pub texture: &'a Texture,
    pub sampler: SamplerDescriptor,
}

/// Where in the target a draw lands. Depth runs from `min_depth` to
/// `max_depth`.
///
/// A negative `height` turns the draw upside down: `y` is then the edge the
/// bottom of clip space lands on, and the viewport reaches up from it. That
/// is how a caller whose clip space has `y` up, as OpenGL's and Metal's
/// does, draws here, where it is down; Impeller does it for Flutter GPU.
/// Which way a triangle winds is judged in the target, so it turns over
/// too: what is a front face through one viewport is a back face through
/// the other.
/// [`VulkanContext::gpu_flips_viewports`] says whether the device takes one.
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
    /// How many instances are drawn, from instance 0. A vertex buffer read
    /// once an instance ([`VertexStep::Instance`]) has to hold this many
    /// elements past its offset, indexed or not.
    pub instance_count: u32,
}

/// The pass being recorded.
struct ActivePass {
    render_pass: vk::RenderPass,
    /// Which passes a pipeline built for this one also draws in
    /// ([`PassKey::class`]).
    class: u32,
    extent: (u32, u32),
    samples: u32,
    colors: usize,
    /// The format of the depth and stencil attachment, where there is one.
    /// Every such format has a stencil aspect.
    depth_stencil: Option<PixelFormat>,
    /// Every image attached, which a draw in the pass may not sample.
    images: Vec<vk::Image>,
}

/// What one recording made on the device, and what the context needs to
/// finish with it whoever is holding it: an [`Encoder`], a [`Submission`],
/// or the context itself once either is dropped or cannot be waited for.
pub(crate) struct Work {
    /// Which recording this is, for what it uses to remember.
    pub(crate) serial: u64,
    cmd: vk::CommandBuffer,
    /// The pools its descriptor sets come from: reset after it and kept for
    /// a later one, where they are of the usual size.
    pools: Vec<SetPool>,
    /// The sets made for it, by what each holds: a draw that binds what an
    /// earlier one did binds its set. Nothing in a key can be destroyed or
    /// its handle given to another while this is not over: a draw marks
    /// what it uses, and a program's id is never given twice.
    sets: HashMap<Box<[u64]>, vk::DescriptorSet>,
    /// Kept between draws so that a draw allocates nothing: the key of the
    /// draw's set, its uniform offsets by binding, and those offsets in
    /// the order they are bound.
    key: Vec<u64>,
    offsets: Vec<(u32, u32)>,
    dynamic: Vec<u32>,
    /// The set the last draw bound and its key, which the next draw's is
    /// compared with before anything is hashed.
    last_key: Vec<u64>,
    last_set: Option<vk::DescriptorSet>,
    /// What each texture was tracked as before this recording first moved
    /// it: its layout and what of it had been written. A recording that
    /// never reaches the queue puts them back: what it recorded did not
    /// happen.
    layouts: Vec<(Layout, Snapshot)>,
    /// Signals when the device has finished it. `None` while recording.
    fence: Option<vk::Fence>,
    /// Whether a pass was open when it was dropped, so that the command
    /// buffer can be ended.
    pass_open: bool,
    /// What a submission shares with its waiters; see `super::wait`.
    /// Closed before the fence is destroyed. `None` while recording, and
    /// for what the context submits for itself.
    watched: Option<Arc<super::wait::Watched>>,
}

/// Where a dropped recording or submission leaves its [`Work`].
type Dropped = std::sync::Arc<std::sync::Mutex<Vec<Work>>>;

/// Hand `work` to the context, which is not here to be given it.
fn leave(dropped: &Dropped, work: Work) {
    // A poisoned lock still holds the list, and this runs in `drop`.
    dropped
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(work);
}

/// Commands being recorded for one submission.
///
/// Made by [`VulkanContext::gpu_begin`] and consumed by
/// [`VulkanContext::gpu_submit`], [`VulkanContext::gpu_submit_deferred`] or
/// [`VulkanContext::gpu_discard`]. One at a time. One dropped without any of
/// those is given up: the context cleans up after it the next time it is
/// asked for anything here. Everything it is given a reference to must stay
/// alive until then, or be destroyed through the context, which keeps it.
pub struct Encoder {
    /// `None` only once consumed.
    work: Option<Work>,
    pass: Option<ActivePass>,
    /// The pipeline the last draw was made with, and what it was asked
    /// for: draws that follow one another mostly ask for the same.
    last: Option<LastPipeline>,
    dropped: Dropped,
    /// The device recording it; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
}

/// A draw's pipeline, and the key it is kept under.
struct LastPipeline {
    key: PipelineKey,
    pipeline: vk::Pipeline,
}

impl Work {
    /// The work of a submission the context makes for itself and has
    /// already put on the queue: a texture write or a zeroed texture's
    /// clear, which nobody waits for, and a texture read's copy that was
    /// waited for and did not finish in time.
    pub(super) fn submitted(serial: u64, cmd: vk::CommandBuffer, fence: vk::Fence) -> Self {
        Self {
            serial,
            cmd,
            pools: Vec::new(),
            sets: HashMap::new(),
            key: Vec::new(),
            offsets: Vec::new(),
            dynamic: Vec::new(),
            last_key: Vec::new(),
            last_set: None,
            layouts: Vec::new(),
            fence: Some(fence),
            pass_open: false,
            watched: None,
        }
    }
}

impl Encoder {
    /// The command buffer being recorded.
    pub(super) fn cmd(&self) -> vk::CommandBuffer {
        self.work().cmd
    }

    /// Which recording this is.
    pub(super) fn serial(&self) -> u64 {
        self.work().serial
    }

    /// Whether a pass is open: nothing but draws may be recorded in one.
    pub(super) fn in_pass(&self) -> bool {
        self.pass.is_some()
    }

    /// `texture` is used by this recording, which is about to move its
    /// layout: keep what it was, in case the recording never reaches the
    /// queue.
    pub(super) fn touch(&mut self, state: &super::program::State, texture: &Texture) {
        texture.users.mark(state, self.work().serial);
        if !self
            .work()
            .layouts
            .iter()
            .any(|(layout, _)| layout.same(&texture.layout))
        {
            let before = texture.layout.snapshot();
            self.work_mut()
                .layouts
                .push((texture.layout.clone(), before));
        }
    }

    fn work(&self) -> &Work {
        self.work
            .as_ref()
            .expect("an encoder holds its work until consumed")
    }

    fn work_mut(&mut self) -> &mut Work {
        self.work
            .as_mut()
            .expect("an encoder holds its work until consumed")
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(mut work) = self.work.take() {
            work.pass_open = self.pass.is_some();
            leave(&self.dropped, work);
        }
    }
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
/// [`VulkanContext::gpu_retire`]. One dropped without that is taken over by
/// the context, which releases what it held once the device has finished.
///
/// The context is to outlive it. One kept past its context can no longer
/// be given back: it shares the device, as its waiters do, which is then
/// destroyed where the submission and the last of them are dropped.
pub struct Submission {
    /// `None` only once consumed.
    work: Option<Work>,
    dropped: Dropped,
    /// The device it was submitted to; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
}

impl Submission {
    /// Something that waits for this submission on any thread.
    ///
    /// [`VulkanContext::gpu_wait`] asks through the context, and so from
    /// the context's thread only. A [`SubmissionWaiter`] asks the same of
    /// the device from whichever thread it is sent to, while the context
    /// goes on with other work, and goes on answering after the submission
    /// is retired or dropped. Every waiter of one submission is the same.
    ///
    /// Giving the submission back is still [`VulkanContext::gpu_retire`]'s.
    pub fn waiter(&self) -> SubmissionWaiter {
        let work = self
            .work
            .as_ref()
            .expect("a submission holds its work until consumed");
        let watched = work
            .watched
            .as_ref()
            .expect("a submission is watched from when it is made");
        SubmissionWaiter::new(watched.clone())
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        if let Some(work) = self.work.take() {
            leave(&self.dropped, work);
        }
    }
}

impl std::fmt::Debug for Submission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Submission").finish_non_exhaustive()
    }
}

/// How long a retire, or a context that is going, waits for the device to
/// finish a submission before giving up on it.
///
/// A frame takes milliseconds, and a shader that never ends takes forever;
/// ten seconds tells them apart without making either wait for the other.
pub const RETIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether a pass's `colors` color attachments all blend the same way with
/// `blend`, one with no entry being at the default.
pub(crate) fn blends_alike(blend: &[super::state::ColorBlend], colors: usize) -> bool {
    let entry = |index: usize| blend.get(index).copied().unwrap_or_default();
    (1..colors).all(|index| entry(index) == entry(0))
}

/// A pool descriptor sets are allocated from, and what is left of it. Kept
/// here and not asked of the driver: a pool that has run out need not say
/// so before Vulkan 1.1.
pub(crate) struct SetPool {
    pub(crate) pool: vk::DescriptorPool,
    /// Descriptors of each kind it was made with.
    capacity: u32,
    sets: u32,
    uniforms: u32,
    textures: u32,
}

impl SetPool {
    fn new(pool: vk::DescriptorPool, capacity: u32) -> Self {
        Self {
            pool,
            capacity,
            sets: SETS_PER_POOL,
            uniforms: capacity,
            textures: capacity,
        }
    }

    /// Take a set of so many descriptors out of what is left, if it is
    /// there to take.
    fn take(&mut self, uniforms: u32, textures: u32) -> bool {
        let fits = self.sets > 0 && uniforms <= self.uniforms && textures <= self.textures;
        if fits {
            self.sets -= 1;
            self.uniforms -= uniforms;
            self.textures -= textures;
        }
        fits
    }
}

/// How many pools of finished submissions are kept for later ones; a
/// submission of more sets than these hold makes the rest and they are
/// destroyed after it.
const SPARE_POOLS: usize = 8;

/// How many uniforms and textures of a draw are gathered without
/// allocating. A draw may have more.
const INLINE_UNIFORMS: usize = 8;
const INLINE_TEXTURES: usize = 16;

/// Sets a pool is made to hold. A pool that runs out is followed by another.
const SETS_PER_POOL: u32 = 64;
/// Descriptors of each kind a pool is made with, whatever sets they go to:
/// sixty-four sets of sixteen. A set of more than these gets a pool of its
/// own size, which is not kept.
const DESCRIPTORS_PER_POOL: u32 = 1024;

/// The layout an attachment rests in between passes: readable where it is
/// sampled, and its attachment layout otherwise.
pub(super) fn rest_layout(texture: &Texture) -> vk::ImageLayout {
    if texture.desc.shader_read {
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    } else if !texture.desc.render_target {
        // Neither sampled nor drawn into: only ever copied.
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL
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
    ///
    /// One recording is open at a time, and a second is refused until the
    /// first is submitted or given up. A texture's layout is tracked as
    /// commands are recorded, so recordings have to reach the queue in the
    /// order they were made; with one open at a time there is no other
    /// order to get wrong.
    pub fn gpu_begin(&mut self) -> Result<Encoder> {
        self.alive()?;
        self.release_retired();
        self.gpu_reap();
        let Some(serial) = self.gpu.begin() else {
            return Err(Error::Unsupported(
                "a recording begun while another is open",
            ));
        };
        let cmd = match self.begin_after_deferred() {
            Ok(cmd) => cmd,
            Err(e) => {
                self.gpu_finish(serial);
                return Err(e);
            }
        };
        Ok(Encoder {
            generation: self.generation.clone(),
            work: Some(Work {
                serial,
                cmd,
                pools: Vec::new(),
                sets: HashMap::new(),
                key: Vec::new(),
                offsets: Vec::new(),
                dynamic: Vec::new(),
                last_key: Vec::new(),
                last_set: None,
                layouts: Vec::new(),
                fence: None,
                pass_open: false,
                watched: None,
            }),
            pass: None,
            last: None,
            dropped: self.gpu.dropped.clone(),
        })
    }

    /// What is wrong with `target` as a pass, if anything, and otherwise its
    /// extent and sample count.
    fn check_target(&self, target: &PassTarget<'_>) -> Result<((u32, u32), u32)> {
        let limits = self.limits();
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
        // Called once the level and slice are known to be the texture's.
        let loadable = |texture: &Texture, level: u32, slice: u32, load: LoadAction| {
            if load == LoadAction::Load
                && (!texture.layout.written(level, slice)
                    || texture.desc.storage == super::StorageMode::DeviceTransient)
            {
                Err(Error::Unsupported(
                    "loading an attachment that holds nothing: a level or slice never \
                     written, or transient",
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
            loadable(color.texture, color.level, color.slice, color.load)?;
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
            // Whether or not the depth is cleared: the device is given the
            // value with the pass either way, and takes none outside the
            // range. NaN is in no range.
            if !(0.0..=1.0).contains(&depth.depth_clear) {
                return Err(Error::Unsupported(
                    "a depth clear value outside zero to one",
                ));
            }
            if depth.level >= desc.mip_levels || depth.slice >= desc.slice_count() {
                return Err(Error::LimitExceeded {
                    what: "a depth and stencil attachment's level or slice",
                    requested: u64::from(depth.level.max(depth.slice)),
                    limit: u64::from(desc.mip_levels.max(desc.slice_count()) - 1),
                });
            }
            same_shape(desc.level_extent(depth.level), desc.sample_count)?;
            once(depth.texture)?;
            loadable(depth.texture, depth.level, depth.slice, depth.depth_load)?;
            loadable(depth.texture, depth.level, depth.slice, depth.stencil_load)?;
            if (depth.depth_load == LoadAction::Load || depth.stencil_load == LoadAction::Load)
                && (depth.level, depth.slice) != (0, 0)
                && !self.capabilities().gpu.subresource_load
            {
                return Err(Error::Unsupported(
                    "loading an attachment that is not its texture's base level and first \
                     slice; this driver loads the base into it instead",
                ));
            }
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
    /// The first pass on a set of attachments makes an image view of each
    /// and a framebuffer of them all, which are kept: the views until
    /// their textures are destroyed, the framebuffer until any one of them
    /// is. A pass on the same attachments afterwards makes nothing on the
    /// device, whatever it loads, clears or stores, and so does not wait on
    /// a driver that makes such objects slowly.
    ///
    /// The first pass does wait there. lavapipe, measured at Mesa 26.2,
    /// neither makes an image view nor destroys one until its queue thread
    /// has finished drawing, so the first pass on each level and slice of a
    /// texture, a resolve target's among them, waits for whatever
    /// submission is drawing: all of it, 1.9 s behind a draw that long
    /// (#410). Making the views with the texture would move the wait, not
    /// remove it, and give them to every texture never drawn to. A caller
    /// that must not wait on such a device draws to each level and slice
    /// of a new target once before it matters, or while nothing else is
    /// drawing. lavapipe built from Mesa main at 3cab3758, after 26.2,
    /// does not wait at all: about 0.1 ms behind the same draw.
    ///
    /// Refused, with nothing recorded, when a pass is already open or the
    /// target is not one: an attachment of the wrong kind or shape, a level
    /// or slice a texture lacks, attachments that differ in size or sample
    /// count, a load of contents that do not exist, a resolve that is not
    /// from four samples to one, a depth clear value outside zero to one,
    /// whether or not the depth is cleared, or a size past
    /// [`Limits::max_framebuffer_dimensions`](super::Limits).
    pub fn gpu_begin_pass(&mut self, encoder: &mut Encoder, target: &PassTarget<'_>) -> Result<()> {
        self.alive()?;
        self.owns(encoder)?;
        for color in &target.colors {
            self.owns(color.texture)?;
            if let Some(resolve) = color.resolve {
                self.owns(resolve)?;
            }
        }
        if let Some(depth) = &target.depth_stencil {
            self.owns(depth.texture)?;
        }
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
        let render_pass = self.gpu_render_pass(&key)?.pass;
        let class = self.gpu.class(&key);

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
        attached.extend(
            target
                .depth_stencil
                .iter()
                .map(|d| (d.texture, d.level, d.slice)),
        );

        let mut views = Vec::with_capacity(attached.len());
        for (texture, level, slice) in &attached {
            encoder.touch(&self.gpu, texture);
            self.gpu_transition(encoder.work().cmd, texture, rest_layout(texture));
            // One made by an earlier pass that failed after it is kept
            // like any other, and goes with its texture.
            views.push(self.gpu_attachment_view(texture, *level, *slice)?);
        }

        // The framebuffer of an earlier pass on the same attachments, or
        // one made now and kept for the next.
        let framebuffer_key = FramebufferKey {
            class,
            extent,
            views,
        };
        let framebuffer = match self.gpu.framebuffer(&framebuffer_key) {
            Some(framebuffer) => framebuffer,
            None => {
                let info = vk::FramebufferCreateInfo::default()
                    .render_pass(render_pass)
                    .attachments(&framebuffer_key.views)
                    .width(extent.0)
                    .height(extent.1)
                    .layers(1);
                // SAFETY: the pass and every view are alive.
                let framebuffer = unsafe { device.create_framebuffer(&info, None) }
                    .map_err(|e| backend_err("create_framebuffer", e))?;
                self.gpu.keep_framebuffer(framebuffer_key, framebuffer);
                framebuffer
            }
        };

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
        self.hold_back_binning(encoder.work().cmd);
        // SAFETY: the pass, framebuffer and views are alive until the
        // submission is, and the images are in the layouts the pass names.
        unsafe {
            device.cmd_begin_render_pass(encoder.work().cmd, &begin, vk::SubpassContents::INLINE)
        };
        // What the pass will have stored, each touched above and so put
        // back if the recording is given up. Depth and stencil are one
        // attachment and count as written if either is kept.
        for color in &target.colors {
            if color.store.stores() {
                color.texture.layout.mark_written(color.level, color.slice);
            }
            if let (Some(resolve), true) = (color.resolve, color.store.resolves()) {
                resolve.layout.mark_written(0, 0);
            }
        }
        if let Some(depth) = &target.depth_stencil {
            if depth.depth_store.stores() || depth.stencil_store.stores() {
                depth.texture.layout.mark_written(depth.level, depth.slice);
            }
        }

        encoder.pass = Some(ActivePass {
            render_pass,
            class,
            extent,
            samples,
            colors: target.colors.len(),
            depth_stencil: target.depth_stencil.as_ref().map(|d| d.texture.desc.format),
            images: attached.iter().map(|(t, _, _)| t.image).collect(),
        });
        Ok(())
    }

    /// The render pass object for `key`, made the first time it is asked for.
    pub(crate) fn gpu_render_pass(&mut self, key: &PassKey) -> Result<Arc<RenderPass>> {
        if let Some(pass) = self.gpu.render_passes.get(key) {
            return Ok(pass.clone());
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
        // What the pass does to its attachments on the way in and on the
        // way out is a layout transition, and a transition is a write. Left
        // unstated, the pass orders the one on the way out before nothing:
        // the default says no later stage waits for it, so a draw in the
        // next pass that samples what this one drew reads an image whose
        // transition it was never told to wait for. Both ends are stated,
        // against every way a texture is used outside a pass: sampled,
        // copied, or attached again. The side that comes first names its
        // writes alone: a read before needs only the wait, which its stage
        // gives, where a write must also be made visible.
        let inside_stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
        let inside_access = vk::AccessFlags::COLOR_ATTACHMENT_READ
            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
        let outside_stages = inside_stages
            | vk::PipelineStageFlags::VERTEX_SHADER
            | vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::TRANSFER;
        let outside_access = inside_access
            | vk::AccessFlags::SHADER_READ
            | vk::AccessFlags::TRANSFER_READ
            | vk::AccessFlags::TRANSFER_WRITE;
        let inside_writes = vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
        let outside_writes = inside_writes | vk::AccessFlags::TRANSFER_WRITE;
        let dependencies = [
            vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(outside_stages)
                .src_access_mask(outside_writes)
                .dst_stage_mask(inside_stages)
                .dst_access_mask(inside_access),
            vk::SubpassDependency::default()
                .src_subpass(0)
                .dst_subpass(vk::SUBPASS_EXTERNAL)
                .src_stage_mask(inside_stages)
                .src_access_mask(inside_writes)
                .dst_stage_mask(outside_stages)
                .dst_access_mask(outside_access),
        ];
        let info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses)
            .dependencies(&dependencies);
        let pass = unsafe { self.raw_device().create_render_pass(&info, None) }
            .map_err(|e| backend_err("create_render_pass", e))?;
        let pass = Arc::new(RenderPass {
            pass,
            device: Arc::downgrade(&self.owner),
        });
        self.gpu.render_passes.insert(key.clone(), pass.clone());
        Ok(pass)
    }

    /// What is wrong with `draw` in the open pass, if anything.
    fn check_draw(&self, pass: &ActivePass, draw: &Draw<'_>) -> Result<()> {
        let limits = self.limits();
        let program = draw.program;
        self.check_blends(draw.state, pass.colors)?;
        // Asked only by a draw that writes stencil through a mask, which
        // few do: what the device is named for, and what was measured.
        let through_a_mask = draw.state.writes_stencil_through_a_mask();
        let back_own = draw.state.writes_back_stencil_through_its_own_mask();
        let (masked, per_face) = match pass.depth_stencil {
            Some(format) if (through_a_mask || back_own) && !self.gpu.probing => {
                let measured = self.gpu.stencil_masks.get(&format);
                (
                    self.stencil_write_mask && measured.is_none_or(|m| m.masked),
                    self.stencil_write_mask_per_face && measured.is_none_or(|m| m.per_face),
                )
            }
            _ => (true, true),
        };
        if !masked && through_a_mask {
            return Err(Error::Unsupported(
                "a stencil write mask that holds back some of its eight bits; \
                 this device writes every bit whatever the mask",
            ));
        }
        if !per_face && back_own {
            return Err(Error::Unsupported(
                "a back face that writes stencil through a mask other than the \
                 front face's; this device writes both through the front's",
            ));
        }
        let end = u64::from(draw.first) + u64::from(draw.count);

        if draw.vertex_buffers.len() != program.parts.layout.buffers.len() {
            return Err(Error::Unsupported(
                "a draw without exactly one vertex buffer for each the program reads",
            ));
        }
        for (index, bound) in draw.vertex_buffers.iter().enumerate() {
            let Some(layout) = program.parts.layout.buffer(bound.binding) else {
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
            // A buffer read once an instance is read at instances 0 to
            // `instance_count`, indexed or not. One read once a vertex,
            // with indices, is read where the index data says, and the
            // pipeline's robust access is what bounds it; without, it is
            // `first` to `end`, and those must be in the buffer.
            let stride = u64::from(layout.stride);
            let (needed, what) = match layout.step {
                VertexStep::Instance => (
                    u64::from(draw.instance_count).saturating_mul(stride),
                    "the instances a draw reads, which must be inside their buffer",
                ),
                VertexStep::Vertex if draw.indices.is_some() => (
                    0,
                    "the vertices a draw reads, which must be inside their buffer",
                ),
                VertexStep::Vertex => (
                    end.saturating_mul(stride),
                    "the vertices a draw reads, which must be inside their buffer",
                ),
            };
            let available = bound.buffer.size().checked_sub(bound.offset);
            if available.is_none_or(|available| needed > available) {
                return Err(Error::LimitExceeded {
                    what,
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
            if !self.vertex_reads_render_targets
                && desc.render_target
                && program.vertex_reads.contains(&bound.binding)
            {
                return Err(Error::Unsupported(
                    "a vertex stage that reads a texture made as a render target, which \
                     crashes this device's driver: use a texture that is not a render target",
                ));
            }
            // Sampled through a view of its own shape, which has to be the
            // one the shader's sampler declares, or the draw is undefined.
            // A sampler the module did not show the shape of is not checked.
            if let Some((_, shape)) = program
                .samplers
                .iter()
                .find(|(binding, _)| *binding == bound.binding)
            {
                if *shape != desc.sampled_shape() {
                    return Err(Error::Unsupported(
                        "sampling a texture through a sampler of another shape: a sampler2D \
                         takes a 2D texture of one layer, a sampler2DArray a texture array \
                         or a 2D texture of layers, and a samplerCube a cube",
                    ));
                }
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
            // 0 and 1 both mean none. Past the limit, which is 0 where the
            // feature was not enabled, it is refused rather than clamped: a
            // caller asking for more than it was told is there has a bug to
            // hear about.
            let limit = self.capabilities().gpu.max_sampler_anisotropy;
            if bound.sampler.max_anisotropy > 1 && bound.sampler.max_anisotropy > limit {
                return Err(Error::LimitExceeded {
                    what: "sampler anisotropy",
                    requested: u64::from(bound.sampler.max_anisotropy),
                    limit: u64::from(limit.max(1)),
                });
            }
        }

        if let Some(viewport) = &draw.viewport {
            // The far edge on each axis: with a negative height, above `y`.
            let (right, far) = (viewport.x + viewport.width, viewport.y + viewport.height);
            let bounds = limits.viewport_bounds_range[0]..=limits.viewport_bounds_range[1];
            let fits = viewport.width > 0.0
                && viewport.height != 0.0
                && viewport.width <= limits.max_viewport_dimensions[0] as f32
                && viewport.height.abs() <= limits.max_viewport_dimensions[1] as f32
                // Not finite is in no range, so this refuses that as well.
                && [viewport.x, right, viewport.y, far]
                    .iter()
                    .all(|v| bounds.contains(v))
                && (0.0..=1.0).contains(&viewport.min_depth)
                && (0.0..=1.0).contains(&viewport.max_depth);
            if !fits {
                return Err(Error::Unsupported(
                    "a viewport that is empty, not finite, larger or further out than \
                     the device allows, or with a depth outside zero to one",
                ));
            }
            if viewport.height < 0.0 && !self.has_maintenance1() {
                return Err(Error::Unsupported(
                    "a viewport of negative height; this device is Vulkan 1.0 without \
                     VK_KHR_maintenance1",
                ));
            }
        }
        if draw.instance_count == 0 {
            return Err(Error::Unsupported("a draw of no instances"));
        }
        Ok(())
    }

    /// Whether a [`Viewport`] may have a negative height here: on every
    /// device but a Vulkan 1.0 one without `VK_KHR_maintenance1`, where a
    /// draw with one is refused.
    pub fn gpu_flips_viewports(&self) -> bool {
        self.has_maintenance1()
    }

    /// Record one draw in the open pass.
    ///
    /// Refused, with nothing recorded, when no pass is open or anything the
    /// draw names is not what the program reads, or is outside the buffer it
    /// is read from: see each field of [`Draw`]. An indexed draw's vertices
    /// are bounded by the pipeline's robust access where the device has it
    /// ([`emblema_hal::GpuSupport::pipeline_robustness`]), since which are
    /// read is in the index data. Refused too when it would make one more
    /// pipeline than is kept for a program
    /// ([`Limits::max_pipelines_per_program`](super::Limits)), or when the
    /// pass's color attachments would blend differently on a device that
    /// cannot ([`Limits::independent_blend`](super::Limits)), or when it
    /// would write stencil through a mask on a device that writes every bit
    /// ([`Limits::stencil_write_mask`](super::Limits)), or when its back face
    /// would write stencil through a mask other than the front face's on a
    /// device that uses the front's for both
    /// ([`Limits::stencil_write_mask_per_face`](super::Limits)), or when a
    /// texture's sampler asks for more anisotropy than the device has
    /// ([`emblema_hal::GpuSupport::max_sampler_anisotropy`]), or when a
    /// texture is not the shape the shader samples at its binding
    /// ([`TextureBinding`]), or when its vertex stage reads a texture made as
    /// a render target on a device that cannot
    /// ([`Limits::vertex_reads_render_targets`](super::Limits)). A draw of nothing is accepted and records
    /// nothing.
    ///
    /// The first draw to write stencil through a write mask that holds
    /// bits back, or through a back mask that is not the front's, into a
    /// format not yet measured, first measures what this device does with
    /// one ([`VulkanContext::gpu_measure_stencil_write_masks`]): a small
    /// submission of the context's own, waited for behind whatever is on
    /// the queue, for as long as [`RETIRE_TIMEOUT`]. A measurement that
    /// times out, or finds the device lost or out of memory, is this
    /// draw's error, and the next such draw measures again. One the device
    /// refuses to be set up for is taken as both faults, and the draw is
    /// refused as on a device that has them.
    ///
    /// Draws of one recording that read the same buffers and textures
    /// through the same program, with the same samplers, share a
    /// descriptor set, wherever in its buffers each reads: a uniform's
    /// offset is given when the set is bound. The length of a uniform's
    /// range is part of the set, as is the order the draw lists its
    /// uniforms and textures in.
    ///
    /// The first draw to sample a texture makes the image view it is
    /// sampled through, which is kept with the texture. On lavapipe of
    /// Mesa 26.2, and not of Mesa main since, that waits for a submission
    /// that is drawing, as the first pass on a texture does: see
    /// [`VulkanContext::gpu_begin_pass`].
    pub fn gpu_draw(&mut self, encoder: &mut Encoder, draw: &Draw<'_>) -> Result<()> {
        self.alive()?;
        self.owns(encoder)?;
        self.owns(draw.program)?;
        for vertices in draw.vertex_buffers {
            self.owns(vertices.buffer)?;
        }
        if let Some(indices) = &draw.indices {
            self.owns(indices.buffer)?;
        }
        for uniform in draw.uniforms {
            self.owns(uniform.buffer)?;
        }
        for texture in draw.textures {
            self.owns(texture.texture)?;
        }
        let Some(pass) = &encoder.pass else {
            return Err(Error::Unsupported("a draw outside a pass"));
        };
        // A draw that needs a stencil write mask to do what it says, into a
        // format whose masks nobody has measured on this device: measured
        // now, before the draw is judged by the answer. What the draw asks
        // is looked at first, being all that most draws ever reach.
        if let Some(format) = pass.depth_stencil {
            // Not on a device named for writing every bit: every such draw
            // is refused there whatever a probe would say.
            if (draw.state.writes_stencil_through_a_mask()
                || draw.state.writes_back_stencil_through_its_own_mask())
                && draw.count != 0
                && !self.gpu.probing
                && self.stencil_write_mask
                && !self.gpu.stencil_masks.contains_key(&format)
            {
                self.gpu_probe_stencil_masks(format)?;
            }
        }
        self.check_draw(pass, draw)?;
        if draw.count == 0 {
            return Ok(());
        }
        let extent = pass.extent;
        // Everything the draw reads is in use until this recording is over:
        // of each buffer, the bytes it reads.
        let serial = encoder.work().serial;
        let end = u64::from(draw.first) + u64::from(draw.count);
        draw.program.users.mark(&self.gpu, serial);
        for bound in draw.vertex_buffers {
            let layout = draw.program.parts.layout.buffer(bound.binding);
            let stride = u64::from(layout.map_or(0, |b| b.stride));
            let step = layout.map_or(VertexStep::Vertex, |b| b.step);
            let (start, end) = match (step, &draw.indices) {
                // Instances 0 to `instance_count`, whatever the indices.
                (VertexStep::Instance, _) => (
                    bound.offset,
                    bound.offset + u64::from(draw.instance_count) * stride,
                ),
                // Which vertices are read is in the index data: all of it
                // from the offset on.
                (VertexStep::Vertex, Some(_)) => (bound.offset, bound.buffer.size()),
                (VertexStep::Vertex, None) => (
                    bound.offset + u64::from(draw.first) * stride,
                    bound.offset + end * stride,
                ),
            };
            bound.buffer.uses.mark(&self.gpu, serial, start, end);
        }
        if let Some(indices) = &draw.indices {
            let size = indices.ty.size();
            indices.buffer.uses.mark(
                &self.gpu,
                serial,
                indices.offset + u64::from(draw.first) * size,
                indices.offset + end * size,
            );
        }
        for uniform in draw.uniforms {
            uniform.buffer.uses.mark(
                &self.gpu,
                serial,
                uniform.offset,
                uniform.offset + uniform.length,
            );
        }
        for bound in draw.textures {
            bound.texture.users.mark(&self.gpu, serial);
        }

        // The pipeline of the draw before, where this one asks for the
        // same, and otherwise the one kept for it: both found by a view of
        // the draw's state, which is copied only to build a pipeline. The
        // stencil masks are no part of a key, being the draw's own, so a
        // draw that differs from the last by a mask is the same to this.
        let view = KeyView {
            program: draw.program.id,
            class: pass.class,
            state: draw.state,
            colors: pass.colors,
        };
        let pipeline = match &mut encoder.last {
            Some(last) if last.key.view().same(&view) => last.pipeline,
            last => {
                let kept = self.gpu.pipelines.get(&view as &dyn AsKeyView).copied();
                let pipeline = match kept {
                    Some(pipeline) => pipeline,
                    None => {
                        let passed = (pass.render_pass, pass.samples, pass.depth_stencil.is_some());
                        self.gpu_build_pipeline(draw.program, view.to_key(), passed)?
                    }
                };
                match last {
                    // Its blend entries' memory is kept.
                    Some(last) => {
                        view.write_to(&mut last.key);
                        last.pipeline = pipeline;
                    }
                    None => {
                        *last = Some(LastPipeline {
                            key: view.to_key(),
                            pipeline,
                        });
                    }
                }
                pipeline
            }
        };
        let set = self.gpu_descriptor_set(encoder, draw)?;

        // Borrowed, not cloned: nothing below changes the context.
        let device = self.raw_device();
        let cmd = encoder.work().cmd;
        let dynamic = encoder.work().dynamic.as_slice();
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
            // The masks are the draw's and not the pipeline's, as the
            // reference is: a caller that changes one per draw does not
            // get a pipeline for each.
            for (face, of) in [
                (vk::StencilFaceFlags::FRONT, &draw.state.stencil_front),
                (vk::StencilFaceFlags::BACK, &draw.state.stencil_back),
            ] {
                device.cmd_set_stencil_compare_mask(cmd, face, of.read_mask);
                device.cmd_set_stencil_write_mask(cmd, face, of.write_mask);
            }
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
                    draw.program.parts.pipeline_layout,
                    0,
                    &[set],
                    dynamic,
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
    /// for a program that reads neither. The offsets to bind it with are
    /// left in the encoder's work.
    ///
    /// One set serves every draw of the recording that reads the same
    /// buffers and textures through the same program. A uniform's offset is
    /// given when the set is bound, so where in a buffer a draw reads is not
    /// part of what a set is: a scene whose draws each read their own range
    /// of one buffer makes one set, not one a draw.
    fn gpu_descriptor_set(
        &mut self,
        encoder: &mut Encoder,
        draw: &Draw<'_>,
    ) -> Result<Option<vk::DescriptorSet>> {
        use vk::Handle;
        let program = draw.program;
        let dynamic = program.dynamic_uniforms;
        // An offset bound with the set is 32 bits. What is above them
        // stays in the set, and is a multiple of every alignment.
        let base = move |offset: u64| {
            if dynamic {
                offset & !u64::from(u32::MAX)
            } else {
                offset
            }
        };

        // What the set holds, as words: the key it is kept under.
        let mut key = std::mem::take(&mut encoder.work_mut().key);
        let mut offsets = std::mem::take(&mut encoder.work_mut().offsets);
        key.clear();
        offsets.clear();
        key.push(program.id);
        for uniform in draw.uniforms {
            key.extend([
                u64::from(uniform.binding),
                uniform.buffer.buffer.as_raw(),
                base(uniform.offset),
                uniform.length,
            ]);
            if dynamic {
                offsets.push((uniform.binding, uniform.offset as u32));
            }
        }
        // Bound in the order of their bindings, which is how Vulkan takes
        // them, whatever order the draw lists them in.
        offsets.sort_unstable_by_key(|(binding, _)| *binding);
        let mut inline = [vk::DescriptorImageInfo::default(); INLINE_TEXTURES];
        let mut more = Vec::new();
        if draw.textures.len() > INLINE_TEXTURES {
            more.resize(draw.textures.len(), vk::DescriptorImageInfo::default());
        }
        let mut gathered = Ok(());
        for (index, bound) in draw.textures.iter().enumerate() {
            let info = match (
                self.gpu_sampler(bound.sampler),
                self.gpu_sampled_view(bound.texture),
            ) {
                (Ok(sampler), Ok(image_view)) => vk::DescriptorImageInfo {
                    sampler,
                    image_view,
                    image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                },
                (Err(e), _) | (_, Err(e)) => {
                    gathered = Err(e);
                    break;
                }
            };
            key.extend([
                u64::from(bound.binding),
                info.image_view.as_raw(),
                info.sampler.as_raw(),
            ]);
            match more.get_mut(index) {
                Some(slot) => *slot = info,
                None => inline[index] = info,
            }
        }
        let images: &[vk::DescriptorImageInfo] = if more.is_empty() {
            &inline[..draw.textures.len()]
        } else {
            &more
        };

        let work = encoder.work_mut();
        work.dynamic.clear();
        work.dynamic
            .extend(offsets.iter().map(|(_, offset)| *offset));
        work.offsets = offsets;
        // The set of the draw before, most often; then the recording's.
        let kept = match work.last_set {
            Some(set) if work.last_key == key => Some(set),
            _ => work.sets.get(key.as_slice()).copied(),
        };
        let found = match (gathered, kept) {
            (Err(e), _) => Err(e),
            (Ok(()), _) if program.bindings.is_empty() => Ok(None),
            (Ok(()), Some(set)) => Ok(Some(set)),
            (Ok(()), None) => self
                .gpu_write_descriptor_set(encoder, draw, images, base)
                .map(|set| {
                    encoder.work_mut().sets.insert(key.as_slice().into(), set);
                    Some(set)
                }),
        };
        let work = encoder.work_mut();
        if let Ok(Some(set)) = found {
            work.last_key.clone_from(&key);
            work.last_set = Some(set);
        }
        work.key = key;
        found
    }

    /// Allocate a set for `draw` and write what it reads into it.
    fn gpu_write_descriptor_set(
        &mut self,
        encoder: &mut Encoder,
        draw: &Draw<'_>,
        images: &[vk::DescriptorImageInfo],
        base: impl Fn(u64) -> u64,
    ) -> Result<vk::DescriptorSet> {
        let program = draw.program;
        let device = self.raw_device().clone();
        let layouts = [program.parts.set_layout];
        let (uniforms, textures) = (draw.uniforms.len() as u32, draw.textures.len() as u32);
        // The last pool, if it has room; then one a finished recording
        // left; then a new one.
        let pools = &mut encoder.work_mut().pools;
        if !pools
            .last_mut()
            .is_some_and(|last| last.take(uniforms, textures))
        {
            let capacity = DESCRIPTORS_PER_POOL.max(uniforms).max(textures);
            let spare = match self.gpu.spare_pools.pop() {
                Some(spare) if spare.capacity >= capacity => Some(spare),
                // Too small, which none kept is: back where it was.
                Some(spare) => {
                    self.gpu.spare_pools.push(spare);
                    None
                }
                None => None,
            };
            let mut next = match spare {
                Some(spare) => spare,
                None => {
                    let sizes = [
                        vk::DescriptorType::UNIFORM_BUFFER,
                        vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
                        vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                    ]
                    .map(|ty| vk::DescriptorPoolSize {
                        ty,
                        descriptor_count: capacity,
                    });
                    let info = vk::DescriptorPoolCreateInfo::default()
                        .max_sets(SETS_PER_POOL)
                        .pool_sizes(&sizes);
                    // SAFETY: the device is alive.
                    let pool = unsafe { device.create_descriptor_pool(&info, None) }
                        .map_err(|e| backend_err("create_descriptor_pool", e))?;
                    self.gpu.pools_made += 1;
                    SetPool::new(pool, capacity)
                }
            };
            let took = next.take(uniforms, textures);
            debug_assert!(took, "a pool with nothing taken from it holds one set");
            // The recording's from here, whatever comes of it.
            encoder.work_mut().pools.push(next);
        }
        let pool = encoder.work().pools.last().expect("just looked at").pool;
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&layouts);
        // SAFETY: the pool and the layout are alive, and the pool has a
        // set and the descriptors left for it.
        let set = unsafe { device.allocate_descriptor_sets(&info) }
            .map_err(|e| backend_err("allocate_descriptor_sets", e))?[0];
        self.gpu.sets_made += 1;

        let mut inline = [vk::DescriptorBufferInfo::default(); INLINE_UNIFORMS];
        let mut more = Vec::new();
        if draw.uniforms.len() > INLINE_UNIFORMS {
            more.resize(draw.uniforms.len(), vk::DescriptorBufferInfo::default());
        }
        for (index, uniform) in draw.uniforms.iter().enumerate() {
            let info = vk::DescriptorBufferInfo {
                buffer: uniform.buffer.buffer,
                offset: base(uniform.offset),
                range: uniform.length,
            };
            match more.get_mut(index) {
                Some(slot) => *slot = info,
                None => inline[index] = info,
            }
        }
        let buffers: &[vk::DescriptorBufferInfo] = if more.is_empty() {
            &inline[..draw.uniforms.len()]
        } else {
            &more
        };
        let uniform = descriptor_type(BindingKind::UniformBuffer, program.dynamic_uniforms);
        let sampled = descriptor_type(BindingKind::SampledTexture, false);
        let writes: Vec<vk::WriteDescriptorSet<'_>> = draw
            .uniforms
            .iter()
            .zip(buffers)
            .map(|(bound, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(bound.binding)
                    .descriptor_type(uniform)
                    .buffer_info(std::slice::from_ref(info))
            })
            .chain(draw.textures.iter().zip(images).map(|(bound, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(bound.binding)
                    .descriptor_type(sampled)
                    .image_info(std::slice::from_ref(info))
            }))
            .collect();
        // SAFETY: every binding the layout has is written, with a buffer
        // range checked against its buffer or a view of a readable image.
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        Ok(set)
    }

    /// The view one level and slice of a texture is attached through, made
    /// the first time a pass attaches it and kept with the texture.
    fn gpu_attachment_view(
        &mut self,
        texture: &Texture,
        level: u32,
        slice: u32,
    ) -> Result<vk::ImageView> {
        if let Some(view) = texture.views.borrow().attached(level, slice) {
            return Ok(view);
        }
        let info = vk::ImageViewCreateInfo::default()
            .image(texture.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(texture.desc.format.vk())
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: texture.desc.format.aspects(),
                base_mip_level: level,
                level_count: 1,
                base_array_layer: slice,
                layer_count: 1,
            });
        // SAFETY: the image is alive, and has the level and slice.
        let view = unsafe { self.raw_device().create_image_view(&info, None) }
            .map_err(|e| backend_err("create_image_view", e))?;
        self.gpu.views_made += 1;
        texture.views.borrow_mut().keep_attached(level, slice, view);
        Ok(view)
    }

    /// The view a texture is sampled through: every level and slice, as the
    /// kind of image it is. Made the first time a draw samples the texture
    /// and kept with it.
    fn gpu_sampled_view(&mut self, texture: &Texture) -> Result<vk::ImageView> {
        if let Some(view) = texture.views.borrow().sampled() {
            return Ok(view);
        }
        let desc = &texture.desc;
        let view_type = match desc.sampled_shape() {
            SampledShape::Cube => vk::ImageViewType::CUBE,
            SampledShape::Array => vk::ImageViewType::TYPE_2D_ARRAY,
            SampledShape::Flat | SampledShape::Other => vk::ImageViewType::TYPE_2D,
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
        // SAFETY: the image is alive, and the range is all of it.
        let view = unsafe { self.raw_device().create_image_view(&info, None) }
            .map_err(|e| backend_err("create_image_view", e))?;
        self.gpu.views_made += 1;
        texture.views.borrow_mut().keep_sampled(view);
        Ok(view)
    }

    /// End the open pass.
    pub fn gpu_end_pass(&mut self, encoder: &mut Encoder) -> Result<()> {
        self.alive()?;
        self.owns(encoder)?;
        if encoder.pass.take().is_none() {
            return Err(Error::Unsupported("ending a pass that was not begun"));
        }
        // SAFETY: a pass is open on this command buffer.
        unsafe { self.raw_device().cmd_end_render_pass(encoder.work().cmd) };
        Ok(())
    }

    /// Submit what was recorded, without waiting for the device.
    ///
    /// The [`Submission`] says when the device has finished it, and is
    /// given back to [`Self::gpu_retire`]. Until then everything the
    /// recording used is kept: a buffer, texture or program destroyed in the
    /// meantime is released when the submission is retired, and bytes of a
    /// buffer it reads that are written in the meantime are written into
    /// new memory.
    ///
    /// A pass left open is an error, and the recording is given up.
    pub fn gpu_submit_deferred(&mut self, mut encoder: Encoder) -> Result<Submission> {
        self.alive()?;
        self.owns(&encoder)?;
        self.gpu_reap();
        if encoder.pass.is_some() {
            self.gpu_discard(encoder);
            return Err(Error::Unsupported("a submission with a pass left open"));
        }
        let mut work = encoder
            .work
            .take()
            .expect("an encoder holds its work until consumed");
        match self.submit_one_shot_deferred(work.cmd) {
            Ok(fence) => {
                work.fence = Some(fence);
                work.watched = Some(super::wait::Watched::open(self.owner.clone(), fence));
                // On the queue now: the transitions it recorded will happen.
                work.layouts.clear();
                self.gpu.submit(work.serial);
                Ok(Submission {
                    generation: self.generation.clone(),
                    work: Some(work),
                    dropped: self.gpu.dropped.clone(),
                })
            }
            Err(e) => {
                // Never on the queue: as a recording given up.
                self.give_up(work);
                Err(e)
            }
        }
    }

    /// Whether the device has finished `submission`, waiting up to
    /// `timeout` to find out. Zero asks without waiting.
    pub fn gpu_wait(&self, submission: &Submission, timeout: std::time::Duration) -> Result<bool> {
        self.alive()?;
        self.owns(submission)?;
        let work = submission
            .work
            .as_ref()
            .expect("a submission holds its work until consumed");
        self.fence_signaled(work.fence.expect("a submission has a fence"), timeout)
    }

    /// Release what a submission held, and what was kept for it, once the
    /// device has finished it; waits up to [`RETIRE_TIMEOUT`] for that.
    ///
    /// A device that is lost has finished everything, and the submission is
    /// released with that as the error. One that has not finished in time
    /// is a [`Error::Timeout`], and the context takes the submission over:
    /// what it holds is kept until the device does finish it, and released
    /// then, by whatever is next asked of the context here.
    pub fn gpu_retire(&mut self, mut submission: Submission) -> Result<()> {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&submission) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                let result = self.retired_mut(index).gpu_retire(submission);
                self.prune_retired();
                return result;
            }
            // Another context's: not this one's to release, and dropping it
            // hands its recording back to the context that made it.
            crate::device::Maker::Other => {
                return Err(Error::Unsupported("a submission another context made"))
            }
        }
        self.gpu_reap();
        let work = submission
            .work
            .take()
            .expect("a submission holds its work until consumed");
        let fence = work.fence.expect("a submission has a fence");
        match self.fence_signaled(fence, RETIRE_TIMEOUT) {
            Ok(true) => {
                self.finish_work(work);
                Ok(())
            }
            Err(Error::DeviceLost) => {
                self.finish_work(work);
                Err(Error::DeviceLost)
            }
            // Not known to be over: nothing it uses may be released.
            Ok(false) => {
                self.gpu.adopted.push(work);
                Err(Error::Timeout {
                    what: "a submission to finish",
                })
            }
            Err(e) => {
                self.gpu.adopted.push(work);
                Err(e)
            }
        }
    }

    /// Submit what was recorded and wait for the device to finish it.
    ///
    /// [`Self::gpu_submit_deferred`] and [`Self::gpu_retire`] in one.
    pub fn gpu_submit(&mut self, encoder: Encoder) -> Result<()> {
        self.alive()?;
        self.owns(&encoder)?;
        let submission = self.gpu_submit_deferred(encoder)?;
        self.gpu_retire(submission)
    }

    /// Give up a recording without submitting it.
    ///
    /// Nothing it recorded happened: each texture it moved is tracked where
    /// it was before, and what it used is free of it, so that anything
    /// destroyed while it was being recorded is released now unless
    /// something else unfinished uses it too.
    pub fn gpu_discard(&mut self, mut encoder: Encoder) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&encoder) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).gpu_discard(encoder);
                self.prune_retired();
                return;
            }
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        let mut work = encoder
            .work
            .take()
            .expect("an encoder holds its work until consumed");
        work.pass_open = encoder.pass.take().is_some();
        self.give_up(work);
    }

    /// Finish with a recording that never reached the queue.
    fn give_up(&mut self, work: Work) {
        let device = self.raw_device().clone();
        // SAFETY: never submitted, so nothing is executing it. Ending a
        // buffer that is recording is what allows it to be freed; an error
        // from that, or its having been ended already by a submit that
        // failed, changes nothing about freeing it.
        unsafe {
            if work.pass_open {
                device.cmd_end_render_pass(work.cmd);
            }
            let _ = device.end_command_buffer(work.cmd);
        }
        for (layout, before) in &work.layouts {
            layout.restore(before);
        }
        self.finish_work(work);
    }

    /// Release everything a recording made, and what was kept for it.
    /// Nothing is executing it: it was never submitted, the device has
    /// finished it, or the device is lost.
    fn finish_work(&mut self, mut work: Work) {
        let device = self.raw_device().clone();
        if let Some(fence) = work.fence.take() {
            // No waiter is on the fence once this returns; see `super::wait`.
            if let Some(watched) = work.watched.take() {
                watched.close(self.is_lost());
            }
            self.destroy_fence(fence);
        }
        self.free_one_shot(work.cmd);
        // SAFETY: see above.
        unsafe {
            for kept in work.pools.drain(..) {
                // Reset and kept for the next recording, if it is of the
                // usual size and the reset succeeds. The device has
                // finished with its sets, or never had them.
                let spare = kept.capacity == DESCRIPTORS_PER_POOL
                    && self.gpu.spare_pools.len() < SPARE_POOLS
                    && device
                        .reset_descriptor_pool(kept.pool, vk::DescriptorPoolResetFlags::empty())
                        .is_ok();
                if spare {
                    self.gpu
                        .spare_pools
                        .push(SetPool::new(kept.pool, kept.capacity));
                } else {
                    device.destroy_descriptor_pool(kept.pool, None);
                }
            }
        }
        self.gpu_finish(work.serial);
    }

    /// Clean up after recordings and submissions that were dropped, and
    /// release the ones the context has taken over that the device has
    /// since finished. Called at the start of whatever is asked of the
    /// context next, so that nothing dropped lingers past that.
    pub(crate) fn gpu_reap(&mut self) {
        let dropped: Vec<Work> = std::mem::take(
            &mut *self
                .gpu
                .dropped
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for work in dropped {
            match work.fence {
                // A recording: given up.
                None => self.give_up(work),
                // A submission: the device decides when.
                Some(_) => self.gpu.adopted.push(work),
            }
        }
        for work in std::mem::take(&mut self.gpu.adopted) {
            let fence = work.fence.expect("an adopted submission has a fence");
            match self.fence_signaled(fence, std::time::Duration::ZERO) {
                Ok(true) | Err(Error::DeviceLost) => self.finish_work(work),
                _ => self.gpu.adopted.push(work),
            }
        }
    }

    /// Wait up to `timeout` for the device to finish everything the context
    /// is waiting on itself, and release it: texture writes and zeroed
    /// textures' clears, which are not waited for when they are made, and submissions that were dropped or
    /// timed out. Whether nothing is left.
    ///
    /// For a caller that wants what it destroyed to be gone, or its memory
    /// counted, at a point of its choosing. Nothing needs it otherwise: the
    /// context looks for finished work whenever it is asked for anything.
    pub fn gpu_settle(&mut self, timeout: std::time::Duration) -> Result<bool> {
        self.gpu_reap();
        let deadline = std::time::Instant::now() + timeout;
        // Every one is either finished with or put back, whatever goes
        // wrong on the way: none is dropped holding what it holds.
        let mut failed = None;
        for work in std::mem::take(&mut self.gpu.adopted) {
            if failed.is_some() {
                self.gpu.adopted.push(work);
                continue;
            }
            let fence = work.fence.expect("an adopted submission has a fence");
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.fence_signaled(fence, left) {
                // A lost device has finished everything, this included.
                Ok(true) | Err(Error::DeviceLost) => self.finish_work(work),
                Ok(false) => self.gpu.adopted.push(work),
                Err(e) => {
                    self.gpu.adopted.push(work);
                    failed = Some(e);
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(self.gpu.adopted.is_empty()),
        }
    }

    /// Wait for the oldest of what the context is waiting on, if it is
    /// waiting on as many as it will: so that one more can be added.
    pub(crate) fn gpu_make_room(&mut self) -> Result<()> {
        while self.gpu.adopted.len() >= super::MAX_PENDING_WRITES {
            let work = self.gpu.adopted.remove(0);
            let fence = work.fence.expect("an adopted submission has a fence");
            match self.fence_signaled(fence, RETIRE_TIMEOUT) {
                Ok(true) | Err(Error::DeviceLost) => self.finish_work(work),
                unfinished => {
                    self.gpu.adopted.insert(0, work);
                    return Err(match unfinished {
                        Err(e) => e,
                        _ => Error::Timeout {
                            what: "the device to finish earlier texture writes and clears",
                        },
                    });
                }
            }
        }
        Ok(())
    }

    /// How many submissions the context has taken over and is waiting on:
    /// dropped ones, ones a retire or a texture read timed out on, and its
    /// own texture writes and zeroed textures' clears.
    pub fn gpu_adopted_count(&self) -> usize {
        self.gpu.adopted.len()
    }

    /// Has the next `count` waits on a submission's fence end as timeouts
    /// without the device being asked, for a test of what a wait that times
    /// out leaves behind: no device at hand can be made to take ten seconds
    /// over a copy. What timed out then stays unfinished, to a wait and to a
    /// look alike, until [`Self::gpu_release_timed_out_waits`], so that what
    /// the test reads does not depend on how fast the device really was.
    ///
    /// The waits are a read's, a retire's, a settle's with time left, a
    /// wait on a submission, and the one a texture write makes for room.
    /// The context's teardown lets go first.
    #[doc(hidden)]
    pub fn gpu_time_out_waits(&mut self, count: u32) {
        self.stalled.arm(count);
    }

    /// Lets go of what [`Self::gpu_time_out_waits`] holds, and of the waits
    /// it had left: the device's own answer is the answer again.
    #[doc(hidden)]
    pub fn gpu_release_timed_out_waits(&mut self) {
        self.stalled.release();
    }

    /// The context's teardown: give the device [`RETIRE_TIMEOUT`] to finish
    /// what it was given, then release everything. A device that has not
    /// finished by then is not going to, and the context is going either
    /// way.
    pub(crate) fn gpu_drain(&mut self) {
        // A test's hold on a wait ends here: what follows frees what the
        // device was given whatever the wait says, so the wait has to be the
        // device's own.
        self.stalled.release();
        self.gpu_reap();
        let deadline = std::time::Instant::now() + RETIRE_TIMEOUT;
        for work in std::mem::take(&mut self.gpu.adopted) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if let Some(fence) = work.fence {
                let _ = self.fence_signaled(fence, left);
            }
            self.finish_work(work);
        }
        // A submission its owner still holds, and so neither retired nor
        // dropped: the context was to outlive it. Nothing here has its
        // fence, so the device is asked to finish everything.
        if self.gpu.any_submitted() {
            // SAFETY: the device is alive. An error is a lost device, on
            // which nothing is executing either.
            let _ = unsafe { self.raw_device().device_wait_idle() };
        }
        for dead in self.gpu.exhume() {
            self.gpu_release(dead);
        }
    }
}
