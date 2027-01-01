//! A rendering context, over whichever backend is available.

use crate::backend::{no_backend, Backend, BackendPreference};
use emblema_core::Recording;
use emblema_hal::workarounds::{Decision, Workarounds};
use emblema_hal::{
    Capabilities, Error, Extent2D, HalContext, HeldBlocks, MemoryBlocks, MemoryUse, PixelFormat,
    Result, RuntimeProgram,
};

/// A device to render with.
///
/// Which backend is behind it is decided at creation and reported by
/// [`Context::backend`]. Callers branch on [`Context::capabilities`] rather than
/// on which backend it turned out to be: a device without fence export is the
/// same problem whether it is Vulkan or GLES.
// The variants differ in size by a couple of kilobytes, and boxing the larger
// one would even them out. That trade is backwards here: a process creates one
// context and keeps it for its lifetime, so the saving is a one-off couple of
// kilobytes, while the cost is an indirection on the way to every backend call
// in the frame loop.
#[allow(clippy::large_enum_variant)]
pub enum Context {
    #[cfg(feature = "vulkan")]
    Vulkan(emblema_hal_vulkan::VulkanContext),
    #[cfg(feature = "gles")]
    Gles(emblema_hal_gles::GlesContext),
}

/// How to create a [`Context`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextConfig {
    /// Which backend to use.
    pub backend: BackendPreference,
    /// The blocks the backend takes device memory in, where it is the one that
    /// places it (Vulkan).
    pub memory: MemoryBlocks,
    /// Driver workarounds to turn on or off. By default each is as this
    /// library's registry says for the driver; see [`crate::workarounds`].
    ///
    /// ```
    /// use emblema::workarounds::{Setting, Workaround, Workarounds};
    ///
    /// let config = emblema::ContextConfig {
    ///     workarounds: Workarounds::default()
    ///         .set(Workaround::AvoidAdvancedBlend, Setting::Off)
    ///         .set(Workaround::RepeatPendingBarriers, Setting::On),
    ///     ..Default::default()
    /// };
    /// # let _ = config;
    /// ```
    pub workarounds: Workarounds,
}

impl Context {
    /// Create a context, choosing a backend.
    pub fn new(preference: BackendPreference) -> Result<Self> {
        Self::with_config(ContextConfig {
            backend: preference,
            ..Default::default()
        })
    }

    /// Create a context whose backend takes device memory in blocks of
    /// these sizes, where the backend is the one that places it (Vulkan).
    pub fn with_memory(preference: BackendPreference, blocks: MemoryBlocks) -> Result<Self> {
        Self::with_config(ContextConfig {
            backend: preference,
            memory: blocks,
            ..Default::default()
        })
    }

    /// Create a context with explicit configuration.
    pub fn with_config(config: ContextConfig) -> Result<Self> {
        let preference = config.backend;
        let mut attempts = Vec::new();

        #[cfg(feature = "vulkan")]
        if matches!(
            preference,
            BackendPreference::Auto | BackendPreference::Vulkan
        ) {
            match emblema_hal_vulkan::VulkanContext::with_memory(
                emblema_hal_vulkan::ContextConfig {
                    workarounds: config.workarounds,
                    ..Default::default()
                },
                config.memory,
            ) {
                Ok(ctx) => return Ok(Self::Vulkan(ctx)),
                Err(e) => attempts.push((Backend::Vulkan, e)),
            }
        }

        #[cfg(feature = "gles")]
        if matches!(
            preference,
            BackendPreference::Auto | BackendPreference::Gles
        ) {
            match emblema_hal_gles::GlesContext::with_config(emblema_hal_gles::GlesConfig {
                target: emblema_hal_gles::DisplayTarget::Surfaceless,
                workarounds: config.workarounds,
                ..Default::default()
            }) {
                Ok(ctx) => return Ok(Self::Gles(ctx)),
                Err(e) => attempts.push((Backend::Gles, e)),
            }
        }

        let _ = preference;
        Err(no_backend(attempts))
    }

    /// The most device memory of each kind that has been allocated at once
    /// since the context was made, where the backend is the one that places
    /// it: what [`MemoryBlocks`] would have had to hold for no second block
    /// to be made. `None` on a backend whose driver places memory itself.
    pub fn memory_peak(&self) -> Option<MemoryUse> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => Some(ctx.memory_peak()),
            #[cfg(feature = "gles")]
            Self::Gles(_) => None,
        }
    }

    /// The most memory blocks of each kind the context has had at once since
    /// it was made or last recovered, held ones among them and memory an
    /// image or a buffer has to itself not. What to hold on a later run is
    /// [`Self::memory_blocks_used_peak`]: this one never says fewer than are
    /// held. `None` on a backend whose driver places memory itself.
    pub fn memory_blocks_peak(&self) -> Option<HeldBlocks> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => Some(ctx.memory_blocks_peak()),
            #[cfg(feature = "gles")]
            Self::Gles(_) => None,
        }
    }

    /// The most memory blocks of each kind that have had something in them
    /// at once since the context was made or last recovered: what to pass to
    /// [`Self::hold_memory_blocks`] on a later run. Held ones nothing was
    /// placed in are not among them, so a run that needed fewer than it held
    /// says fewer. Where textures and uploads share one kind of memory, `host`
    /// is what the two together needed beyond `device`. `None` on a backend
    /// whose driver places memory itself.
    pub fn memory_blocks_used_peak(&self) -> Option<HeldBlocks> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => Some(ctx.memory_blocks_used_peak()),
            #[cfg(feature = "gles")]
            Self::Gles(_) => None,
        }
    }

    /// The memory blocks of each kind the context has now; see
    /// [`Self::memory_blocks_peak`].
    pub fn memory_blocks(&self) -> Option<HeldBlocks> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => Some(ctx.memory_blocks()),
            #[cfg(feature = "gles")]
            Self::Gles(_) => None,
        }
    }

    /// Give back the upload buffers a backend keeps between submissions, and
    /// the one it keeps for the next [`Self::read_image`], with the memory
    /// blocks it keeps though nothing is in them, for an application
    /// that has stopped drawing for a while. Nothing is kept
    /// on a backend whose driver places memory itself, and nothing is done.
    pub fn release_upload_buffers(&mut self) {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.release_upload_buffers(),
            #[cfg(feature = "gles")]
            Self::Gles(_) => {}
        }
    }

    /// [`Self::release_upload_buffers`], but for the buffer kept for the next
    /// [`Self::read_image`], which stays until it has been unused for ten
    /// seconds: for an application with nothing to draw for now, whose
    /// pictures may be exported all the same. Returns how long until calling
    /// this again could free it, which one that goes on drawing nothing does,
    /// and again after each picture exported since. `None` where there is
    /// nothing left to free, as always on a backend whose driver places memory
    /// itself.
    #[must_use = "call this again after that long, or the readback buffer stays"]
    pub fn release_idle_buffers(&mut self) -> Option<std::time::Duration> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.release_idle_buffers(),
            #[cfg(feature = "gles")]
            Self::Gles(_) => None,
        }
    }

    /// Have at least this many memory blocks of each kind, those in use among
    /// them: the missing ones are made now and kept while nothing is in them,
    /// so that no frame is the one that makes them. Returns what is held
    /// after. For once the context is made, with what
    /// [`Self::memory_blocks_used_peak`] said at the end of an earlier run.
    /// `None` on a backend whose driver places memory itself, where there is
    /// nothing to hold.
    ///
    /// `emblema_hal_vulkan::VulkanContext::hold_memory_blocks` has the rest:
    /// what still takes memory in a frame, that fewer are held where the
    /// driver has no memory for more, that a count is held to 64 and
    /// the blocks of one heap to half of it, that a
    /// held block counts as reserved, and that one with nothing in it goes
    /// back where the driver is out of memory for something else.
    pub fn hold_memory_blocks(&mut self, blocks: HeldBlocks) -> Result<Option<HeldBlocks>> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.hold_memory_blocks(blocks).map(Some),
            #[cfg(feature = "gles")]
            Self::Gles(_) => {
                let _ = blocks;
                Ok(None)
            }
        }
    }

    pub fn backend(&self) -> Backend {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(_) => Backend::Vulkan,
            #[cfg(feature = "gles")]
            Self::Gles(_) => Backend::Gles,
        }
    }

    /// What was decided about each driver workaround the backend has, and why.
    /// Each prints as one line, for a log.
    pub fn workarounds(&self) -> &[Decision] {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.workarounds(),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => ctx.workarounds(),
        }
    }

    /// The driver's version as the workarounds' versions are compared with it.
    /// `None` on a GLES driver that is not Mesa's.
    pub fn driver_version(&self) -> Option<[u32; 3]> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => Some(ctx.driver_version()),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => ctx.driver_version(),
        }
    }

    pub fn capabilities(&self) -> &Capabilities {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::capabilities(ctx),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::capabilities(ctx),
        }
    }

    /// Whether the GPU device behind this context has been lost, as a GPU
    /// reset loses it.
    ///
    /// From then on every call that would draw, upload or read back returns
    /// [`crate::Error::DeviceLost`] at once, and the images and surfaces made
    /// from this context can only be destroyed. Where a [`PendingRead`] was
    /// the first to be told, on whatever thread, this answers `true` too; it
    /// then waits for the device to be idle, as [`Context::mark_lost`] does.
    /// Only the Vulkan backend tracks a loss; a GLES context always answers
    /// `false`.
    pub fn is_lost(&self) -> bool {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::is_lost(ctx),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::is_lost(ctx),
        }
    }

    /// Record that the device behind this context has been lost, where the
    /// loss was seen outside it: by calls of the caller's own on the device.
    /// What this crate's handles are told they pass on themselves.
    ///
    /// From then on [`Context::is_lost`] answers `true` and every call that
    /// would reach the device refuses at once. A Vulkan context waits for its
    /// device to be idle the first time, so that what the caller destroys
    /// next is no longer in use; a GLES context does not track a loss and
    /// ignores this.
    pub fn mark_lost(&self) {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::mark_lost(ctx),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::mark_lost(ctx),
        }
    }

    /// Make the device again after a loss and go on drawing, as an IVI
    /// display must through a GPU reset.
    ///
    /// The new device is made on the same physical device with the same
    /// configuration. What the context made for itself comes back as it is
    /// needed, and programs registered with [`Context::register_program`]
    /// keep their indices, so a recording that names one still draws it.
    ///
    /// What the caller made before is not made again. Every [`Surface`] and
    /// [`Image`] from before the loss, and every fence, is refused with
    /// [`crate::Error::DeviceLost`] by every call that would use it, and is
    /// still the caller's to destroy: [`Context::destroy_surface`] and
    /// [`Context::destroy_image`] release it through the lost device that made
    /// it, which is kept until nothing of it is left. Make each one again
    /// here, and upload what was in it again. A presenter is the same: a
    /// swapchain is destroyed and made again on its surface, and a scanout
    /// target (the `drm` feature) is given `DrmScanoutTarget::recover`, which keeps
    /// the last frame on the display until a new one replaces it.
    ///
    /// Until those old handles are destroyed, the lost device's memory is
    /// held beside the new device's. On a board with little to spare,
    /// destroy them before recovering, which a lost context allows.
    ///
    /// A Vulkan context that is not lost is marked lost first.
    ///
    /// # Errors
    ///
    /// [`crate::Error::Unsupported`] on GLES, which does not track a loss,
    /// and changes nothing. On Vulkan, whatever making the device again
    /// reports, and then the context is lost, and recovering can be tried
    /// again.
    pub fn recover(&mut self) -> Result<()> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::recover(ctx),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::recover(ctx),
        }
    }

    /// How many lost devices this context still holds, for handles of theirs
    /// the caller has not destroyed yet.
    ///
    /// Zero once everything made before each [`Context::recover`] is
    /// destroyed. A count that never falls is handles leaked: each keeps its
    /// device, and that device's memory, for as long as the context lives.
    /// Always zero on GLES.
    pub fn retired_devices(&self) -> usize {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.retired_devices(),
            #[cfg(feature = "gles")]
            Self::Gles(_) => 0,
        }
    }

    /// Create a surface to draw into.
    pub fn create_surface(&mut self, extent: Extent2D, format: PixelFormat) -> Result<Surface> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => Ok(Surface::Vulkan(HalContext::create_texture(
                ctx,
                &emblema_hal::TextureDescriptor::offscreen(extent, format),
            )?)),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => Ok(Surface::Gles(HalContext::create_texture(
                ctx,
                &emblema_hal::TextureDescriptor::offscreen(extent, format),
            )?)),
        }
    }

    /// Draw a recording into a surface.
    pub fn draw(&mut self, surface: &mut Surface, recording: &Recording) -> Result<()> {
        self.draw_with_images(surface, recording, &[])
    }

    /// Draw a recording whose paints sample images.
    ///
    /// `images` is the table a [`Shader::Image`] slot indexes, in slot order.
    /// A recording carries slots rather than images because it is produced
    /// without touching a device; supplying the table here is what resolves
    /// them.
    ///
    /// The surface is borrowed mutably and the images immutably, so a recording
    /// cannot sample the surface it draws into. That restriction is real, and
    /// having the compiler state it beats discovering it as a picture that
    /// differs by driver.
    ///
    /// [`Shader::Image`]: emblema_core::Shader::Image
    pub fn draw_with_images(
        &mut self,
        surface: &mut Surface,
        recording: &Recording,
        images: &[&Image],
    ) -> Result<()> {
        match (self, surface) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Surface::Vulkan(texture)) => {
                let images = vulkan_textures(images)?;
                emblema_core::execute::<emblema_hal_vulkan::VulkanHal>(
                    ctx, texture, recording, &images,
                )
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Surface::Gles(texture)) => {
                let images = gles_textures(images)?;
                emblema_core::execute::<emblema_hal_gles::GlesHal>(ctx, texture, recording, &images)
            }
            // A surface belongs to the context that made it; pairing one with
            // another context would use a handle the device never allocated.
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this surface was created by a different context",
            )),
        }
    }

    /// Draw a recording into a surface without waiting for the GPU, for a
    /// picture that only later work on this context needs: one that is read
    /// back with [`Self::read_deferred`], or sampled by another draw.
    ///
    /// On Vulkan [`Self::draw_with_images`] submits and waits until the GPU is
    /// done, 6.6 ms for a 1280x1440 picture on a Raspberry Pi 5. This records
    /// the picture, which goes to the GPU with the next submission the context
    /// makes, whatever that is, and is drawn before it. Until that has finished
    /// what it draws with is memory held. Where that would be too much it
    /// submits and waits after all: for a picture of many large layers, about
    /// 64 MiB of them or a thirty-second of the device's memory if that is
    /// less, and for the first after dozens with layers, or of ten sizes. Twice
    /// that is held with the pictures being read by [`Self::read_deferred`],
    /// and past it this waits for the oldest of those to be drawn. So it does
    /// where the buffers for antialiasing and clipping layers of many sizes
    /// would take more than 512 MiB, or an eighth of the device's memory if
    /// that is less. The first draws
    /// of a context wait too, for what it makes once.
    ///
    /// Drawing into the surface again and writing to one of `images` are
    /// ordered after it. So is destroying either before the picture is
    /// submitted, or once a call that waits or a [`Self::read_deferred`] of the
    /// surface has submitted it. Any other submission that nothing waits for,
    /// a frame above all, can take it along: destroy them then only when that
    /// has finished, as with what the frame itself draws. A read refused with
    /// [`Error::LimitExceeded`] has submitted nothing, and leaves the picture
    /// to whatever comes next; [`Self::read`] submits it and waits.
    ///
    /// Somebody else who writes the memory of an imported image is not ordered
    /// after it. Give the buffer back to them once the picture has been waited
    /// for.
    ///
    /// An error in running it is a later call's, whichever comes to submit
    /// it, and is the loss of everything recorded by then. The surface is left
    /// as it was before, and reading it again would return that with no error:
    /// draw it again, from a clear or over what it held. `images` hold what they
    /// did and can be drawn as they are, except for one whose pixels were
    /// recorded to go with the same submission, with the backend's own
    /// `record_write_texture`, `record_write_texture_region` or
    /// `record_copy_texture`: that is lost too, and has to be written again.
    ///
    /// On GLES this is [`Self::draw_with_images`], which waits for nothing
    /// there.
    pub fn draw_deferred(
        &mut self,
        surface: &mut Surface,
        recording: &Recording,
        images: &[&Image],
    ) -> Result<()> {
        match (self, surface) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Surface::Vulkan(texture)) => {
                let images = vulkan_textures(images)?;
                emblema_core::execute_recorded::<emblema_hal_vulkan::VulkanHal>(
                    ctx, texture, recording, &images,
                )
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Surface::Gles(texture)) => {
                let images = gles_textures(images)?;
                emblema_core::execute_recorded::<emblema_hal_gles::GlesHal>(
                    ctx, texture, recording, &images,
                )
            }
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this surface was created by a different context",
            )),
        }
    }

    /// Build what the first frame into a surface of `format` would build,
    /// ahead of it, for a frame that antialiases at `samples` (a canvas's
    /// count, four unless it was given another).
    ///
    /// Where the backend compiles its shader on a pipeline's first use, that
    /// use is otherwise a frame: on a Raspberry Pi 5 with Mesa's shader cache
    /// empty, 1.8 seconds a sample count, in whichever frame is first. Call it
    /// once the context is made, from the thread that will draw, while the
    /// rest of startup runs. That moves the compile and does not shorten it:
    /// where startup is quicker than the compile, run a step that prepares
    /// and exits once, when an image is built or on first boot, and the
    /// driver's own cache serves every process after. Drawing without it is
    /// correct, only slower the first time.
    pub fn prepare_pipelines(&mut self, format: PixelFormat, samples: u32) -> Result<()> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::prepare_pipelines(ctx, format, samples),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::prepare_pipelines(ctx, format, samples),
        }
    }

    /// Build one more variant of the built-in shader ahead of the first draw
    /// that needs it, as [`Context::prepare_pipelines`] builds the one-color,
    /// core and gradient ones:
    /// [`MaterialVariant::Shape`](crate::MaterialVariant::Shape) for
    /// rounded rectangles and shadows,
    /// [`MaterialVariant::PlainImage`](crate::MaterialVariant::PlainImage) for
    /// composited layers and most images, and
    /// [`MaterialVariant::Image`](crate::MaterialVariant::Image) for images
    /// tiled, or read by another quality than linear and nearest. On a device without advanced blending
    /// (`Capabilities::advanced_blend`), a canvas made
    /// `with_advanced_blends_in_shader` draws an advanced mode with the
    /// variant that has `reads_destination`. This builds that one for every
    /// such mode, each a compile; [`Context::prepare_blend`] builds it for one.
    ///
    /// Each is a compile of its own, most of a second on some drivers, so it
    /// belongs with a step that prepares once and exits, not with every
    /// start. A runtime program's variant is refused: it is built by the draw
    /// that names it.
    pub fn prepare_variant(
        &mut self,
        format: PixelFormat,
        samples: u32,
        shader: crate::ShaderVariant,
    ) -> Result<()> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.prepare_variant(format, samples, shader),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => ctx.prepare_variant(format, samples, shader),
        }
    }

    /// The part of [`Context::prepare_variant`] that one kind of pass needs:
    /// one at exactly `samples`, with a clip or without.
    ///
    /// Under Vulkan `prepare_variant` builds four pipelines, or two at one
    /// sample, and this one of them; twice that for the gradients, two stops
    /// having a pipeline of their own; two for each mode for a variant that reads
    /// its destination, where [`Context::prepare_blend`] builds the least at a
    /// time. For preparing between frames, where the
    /// next frame waits for whatever is being built. What draws a clip's own
    /// mask is built by [`Context::prepare_pipelines`] alone.
    pub fn prepare_variant_at(
        &mut self,
        format: PixelFormat,
        samples: u32,
        clipped: bool,
        shader: crate::ShaderVariant,
    ) -> Result<()> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.prepare_variant_at(format, samples, clipped, shader),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => ctx.prepare_variant_at(format, samples, clipped, shader),
        }
    }

    /// The part of [`Context::prepare_variant_at`] that one blend mode needs,
    /// for a draw the shader blends with what is under it: what a canvas made
    /// `with_advanced_blends_in_shader` draws by `mode` with, on a device without
    /// advanced blending. `shader` is taken to have `reads_destination`, whatever
    /// it says.
    ///
    /// A pipeline's shader holds one mode, so an application that draws with a
    /// few of them prepares those, and [`Context::prepare_variant`] every one.
    pub fn prepare_blend(
        &mut self,
        format: PixelFormat,
        samples: u32,
        clipped: bool,
        shader: crate::ShaderVariant,
        mode: crate::BlendMode,
    ) -> Result<()> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.prepare_blend(format, samples, clipped, shader, mode),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => ctx.prepare_blend(format, samples, clipped, shader, mode),
        }
    }

    /// Register a fragment program a caller's own build produced.
    ///
    /// Returns the index to name it by, which is what goes into the `program`
    /// of [`Shader::RuntimeEffect`]. Indices are per context: a recording that
    /// names one is bound to the context that registered it, in exactly the
    /// way one naming a texture slot is bound to the textures supplied
    /// beside it.
    ///
    /// Nothing here compiles a shader. The payload for the backend in use has
    /// to be present -- SPIR-V for Vulkan, GLSL ES for GLES -- and one built
    /// for the other backend alone is refused rather than silently ignored.
    /// See the architecture document for why a single source translated on
    /// load was declined.
    ///
    /// [`Shader::RuntimeEffect`]: emblema_core::Shader::RuntimeEffect
    pub fn register_program(&mut self, program: &RuntimeProgram) -> Result<u32> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => ctx.register_program(program),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => ctx.register_program(program),
        }
    }

    /// Allocate an image this context can sample.
    ///
    /// The format decides how the bytes written into it are read, and the
    /// choice is not cosmetic -- though it now points the other way. Color
    /// inside the renderer is sRGB-encoded, and an sRGB format decodes on
    /// sample. A picture's bytes are sRGB-encoded,
    /// because that is what every image file holds, and the pipeline wants them
    /// encoded -- so a picture wants a *plain* format, and
    /// [`PixelFormat::Rgba8UnormSrgb`] would decode it into light that nothing
    /// downstream is expecting and wash it pale. Plain is also right for data
    /// that is not color at all: coverage, a mask, a lookup table, anything
    /// whose numbers mean themselves.
    ///
    /// This advice was the reverse of itself while the renderer worked in
    /// light, and neither choice is detectable afterwards, which is why it is
    /// stated here. Both produce an image; only one produces the right
    /// picture.
    pub fn create_image(&mut self, extent: Extent2D, format: PixelFormat) -> Result<Image> {
        // An image is made to be kept and drawn, where a target is made for
        // a frame: see `TextureDescriptor::lasting`.
        let descriptor = emblema_hal::TextureDescriptor {
            lasting: true,
            ..emblema_hal::TextureDescriptor::offscreen(extent, format)
        };
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::create_texture(ctx, &descriptor).map(Image::Vulkan),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::create_texture(ctx, &descriptor).map(Image::Gles),
        }
    }

    /// An image with a full mip chain, for drawing smaller than its own size.
    ///
    /// The levels are filled when the image is written, not here, and the
    /// caller supplies only the image itself: a chain built by any rule other
    /// than the backend's own would sample differently on the two backends,
    /// which is the one thing this renderer's tests exist to rule out.
    ///
    /// A third again in memory, which is why it is a separate call rather than
    /// what every image gets. Only [`Sampling::Mipmap`] reads past the first
    /// level, so an image created this way and drawn at any other quality costs
    /// the memory and nothing else.
    ///
    /// [`Sampling::Mipmap`]: crate::Sampling::Mipmap
    pub fn create_mipmapped_image(
        &mut self,
        extent: Extent2D,
        format: PixelFormat,
    ) -> Result<Image> {
        let descriptor = emblema_hal::TextureDescriptor::mipmapped(extent, format);
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => HalContext::create_texture(ctx, &descriptor).map(Image::Vulkan),
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => HalContext::create_texture(ctx, &descriptor).map(Image::Gles),
        }
    }

    /// An image over a dma-buf another producer made -- a camera, a decoder,
    /// another renderer -- sampled as an image written from host memory is.
    ///
    /// `extent` and `format` are the renderer's view of the buffer, as
    /// [`ExternalImageDesc`] speaks DRM fourccs. The descriptors are the
    /// context's from here, on success or failure. The producer finishes
    /// each frame before handing it over, and writes into the buffer while
    /// it is being drawn only at its own risk: the image reads whatever the
    /// buffer holds when the frame that samples it runs. Never written to
    /// with [`Self::write_image`]; released with [`Self::destroy_image`].
    ///
    /// [`Error::Unsupported`] where the device cannot import a dma-buf, or
    /// cannot sample this format at this layout -- and always on the GLES
    /// backend, for now.
    ///
    /// [`ExternalImageDesc`]: emblema_hal::ExternalImageDesc
    //
    // Present where `emblema-hal/dma-buf` is: the Linux and Android dependency
    // tables in Cargo.toml. Its parameter type and the `import_sampled_texture`
    // it calls are both behind that feature, so this tracks it rather than
    // `unix`, which is true on macOS where dma-buf is off.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn import_image(
        &mut self,
        image: emblema_hal::ExternalImageDesc,
        extent: Extent2D,
        format: PixelFormat,
    ) -> Result<Image> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(ctx) => {
                HalContext::import_sampled_texture(ctx, image, extent, format).map(Image::Vulkan)
            }
            #[cfg(feature = "gles")]
            Self::Gles(ctx) => {
                HalContext::import_sampled_texture(ctx, image, extent, format).map(Image::Gles)
            }
        }
    }

    /// Fill an image from host memory, tightly packed and top row first.
    ///
    /// Decoding is out of scope for this crate; bring `image` or another
    /// decoder and hand the pixels here.
    pub fn write_image(&mut self, image: &mut Image, pixels: &[u8]) -> Result<()> {
        match (self, image) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Image::Vulkan(texture)) => {
                HalContext::write_texture(ctx, texture, pixels)
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Image::Gles(texture)) => {
                HalContext::write_texture(ctx, texture, pixels)
            }
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        }
    }

    /// Copy `source`'s pixels into `target` on the device, without bringing
    /// them back to the host.
    ///
    /// The two are the same size and format and were made by this context
    /// with [`Self::create_image`] or [`Self::create_mipmapped_image`].
    /// Where `target` has mip levels they are all made from what was copied,
    /// as [`Self::write_image`] makes them, so the copy samples as an image
    /// written with those pixels does. That is the use: an image uploaded
    /// without a chain, whose pixels the caller has let go of, is given one
    /// when it is first drawn smaller than it is. `source` is left as it
    /// was, and only its first level is read.
    ///
    /// Like [`Self::write_image`], this submits and waits. A caller who
    /// holds the backend's own context has `record_copy_texture` there,
    /// which on Vulkan goes with the next submission.
    pub fn copy_image(&mut self, source: &Image, target: &mut Image) -> Result<()> {
        match (self, source, target) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Image::Vulkan(source), Image::Vulkan(target)) => {
                HalContext::copy_texture(ctx, source, target)
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Image::Gles(source), Image::Gles(target)) => {
                HalContext::copy_texture(ctx, source, target)
            }
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        }
    }

    /// [`Self::write_image`] for a rectangle of the image: `extent` texels
    /// with their top left at `origin`, tightly packed and top row first.
    /// The rest of the image is left as it was.
    ///
    /// What a glyph atlas wants: `emblema_text::Atlas::dirty_texels` gives
    /// the rectangle that changed and its texels, which for a new glyph is
    /// a few hundred bytes where the atlas is megabytes. A rectangle with
    /// no area writes nothing, and one that reaches outside the image is
    /// refused. The image must have been written whole before: what a
    /// rectangle leaves alone is otherwise whatever the device had there.
    /// Like [`Self::write_image`], this submits and waits.
    pub fn write_image_region(
        &mut self,
        image: &mut Image,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        match (self, image) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Image::Vulkan(texture)) => {
                HalContext::write_texture_region(ctx, texture, origin, extent, pixels)
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Image::Gles(texture)) => {
                HalContext::write_texture_region(ctx, texture, origin, extent, pixels)
            }
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        }
    }

    /// Release an image.
    ///
    /// Explicit for the same reason a surface is: the memory belongs to the
    /// context, which an image cannot reach from its own `Drop`.
    pub fn destroy_image(&mut self, image: Image) {
        match (self, image) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Image::Vulkan(texture)) => {
                HalContext::destroy_texture(ctx, texture)
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Image::Gles(texture)) => HalContext::destroy_texture(ctx, texture),
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }

    /// Read a surface back, tightly packed, in whatever its format holds.
    ///
    /// Four bytes per pixel for the eight-bit formats, which is every surface a
    /// caller is likely to ask for; eight for `Rgba16Float`, as four
    /// half-floats. Nothing is converted on the way out -- the bytes are what
    /// the target holds, and a caller who chose a format wider than eight bits
    /// did so in order to read what it kept.
    pub fn read(&mut self, surface: &mut Surface) -> Result<Vec<u8>> {
        match (self, surface) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Surface::Vulkan(texture)) => HalContext::read_texture(ctx, texture),
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Surface::Gles(texture)) => HalContext::read_texture(ctx, texture),
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this surface was created by a different context",
            )),
        }
    }

    /// Read an image back, as [`Self::read`] reads a surface: its first level,
    /// tightly packed, top row first, in whatever its format holds -- sixteen
    /// bytes a texel for [`PixelFormat::Rgba32Float`], four for
    /// [`PixelFormat::R32Float`], as little-endian floats.
    ///
    /// For an image a caller wants the pixels of after the fact: a snapshot
    /// made with [`Surface::into_image`], or one written from host memory and
    /// since released there. A wait for the device, like [`Self::read`].
    pub fn read_image(&mut self, image: &mut Image) -> Result<Vec<u8>> {
        match (self, image) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Image::Vulkan(texture)) => HalContext::read_texture(ctx, texture),
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Image::Gles(texture)) => HalContext::read_texture(ctx, texture),
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        }
    }

    /// Start reading a surface back, as [`Self::read`] does, without waiting
    /// for the device: for an application that goes on drawing meanwhile.
    ///
    /// The bytes are the surface's as it is at this call. It may be drawn
    /// into, drawn from and destroyed at once; destroying it waits in a few
    /// cases, one of them where something recorded since uses it. One whose
    /// memory somebody else writes, as an imported buffer's producer does, is
    /// not to be given back to them before the read is over. Take the
    /// [`PendingRead`] to another thread to wait for the bytes there.
    ///
    /// On Vulkan up to eight may be pending, each until its handle is finished
    /// with or dropped, and one more is [`Error::LimitExceeded`]. On GLES,
    /// where a context belongs to one thread, this reads and waits as
    /// [`Self::read`] does, and the handle has the bytes already.
    pub fn read_deferred(&mut self, surface: &mut Surface) -> Result<PendingRead> {
        match (self, surface) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Surface::Vulkan(texture)) => ctx
                .read_texture_deferred(texture)
                .map(|read| PendingRead(Reading::Vulkan(read))),
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Surface::Gles(texture)) => HalContext::read_texture(ctx, texture)
                .map(|bytes| PendingRead(Reading::Here(bytes))),
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this surface was created by a different context",
            )),
        }
    }

    /// Start reading an image back, as [`Self::read_image`] does, on the
    /// terms of [`Self::read_deferred`].
    pub fn read_image_deferred(&mut self, image: &mut Image) -> Result<PendingRead> {
        match (self, image) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Image::Vulkan(texture)) => ctx
                .read_texture_deferred(texture)
                .map(|read| PendingRead(Reading::Vulkan(read))),
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Image::Gles(texture)) => HalContext::read_texture(ctx, texture)
                .map(|bytes| PendingRead(Reading::Here(bytes))),
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        }
    }

    /// Release a surface.
    ///
    /// Explicit because the memory belongs to the context, which a surface
    /// cannot reach from its own `Drop`.
    pub fn destroy_surface(&mut self, surface: Surface) {
        match (self, surface) {
            #[cfg(feature = "vulkan")]
            (Self::Vulkan(ctx), Surface::Vulkan(texture)) => {
                HalContext::destroy_texture(ctx, texture)
            }
            #[cfg(feature = "gles")]
            (Self::Gles(ctx), Surface::Gles(texture)) => HalContext::destroy_texture(ctx, texture),
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }
}

/// A surface or an image on its way to the host.
///
/// From [`Context::read_deferred`] and [`Context::read_image_deferred`]. It is
/// `Send`, so that another thread can wait for the bytes and copy them out,
/// which on a small board is most of what a read costs. Dropping it gives the
/// read up without waiting. Once the context is dropped or has recovered from
/// a lost device, a read still pending is an error.
#[derive(Debug)]
#[must_use = "a read that is dropped is given up"]
pub struct PendingRead(Reading);

enum Reading {
    #[cfg(feature = "vulkan")]
    Vulkan(emblema_hal_vulkan::PendingRead),
    /// Read already.
    #[cfg(feature = "gles")]
    Here(Vec<u8>),
}

impl std::fmt::Debug for Reading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the bytes, which are a picture's worth.
        f.write_str("Reading")
    }
}

impl PendingRead {
    /// Whether the bytes are here, waiting up to `timeout` for them. Zero
    /// asks without waiting.
    pub fn wait(&self, timeout: std::time::Duration) -> Result<bool> {
        let _ = timeout;
        match &self.0 {
            #[cfg(feature = "vulkan")]
            Reading::Vulkan(read) => read.wait(timeout),
            #[cfg(feature = "gles")]
            Reading::Here(_) => Ok(true),
            #[allow(unreachable_patterns)]
            _ => Err(no_backend(Vec::new())),
        }
    }

    /// Wait for the bytes, up to ten seconds, and take them: what
    /// [`Context::read`] returns.
    pub fn finish(self) -> Result<Vec<u8>> {
        match self.0 {
            #[cfg(feature = "vulkan")]
            Reading::Vulkan(read) => read.finish(),
            #[cfg(feature = "gles")]
            Reading::Here(bytes) => Ok(bytes),
            #[allow(unreachable_patterns)]
            _ => Err(no_backend(Vec::new())),
        }
    }
}

/// Something to draw into.
/// A texture a paint can sample.
///
/// Distinct from a [`Surface`] in the type system even though both are textures
/// underneath, because the two are used in opposite directions and mixing them
/// up is exactly the mistake worth making impossible: a surface is drawn into,
/// an image is read from.
pub enum Image {
    #[cfg(feature = "vulkan")]
    Vulkan(emblema_hal_vulkan::VulkanTexture),
    #[cfg(feature = "gles")]
    Gles(emblema_hal_gles::GlesTexture),
}

impl Image {
    pub fn extent(&self) -> Extent2D {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(texture) => texture.extent(),
            #[cfg(feature = "gles")]
            Self::Gles(texture) => texture.extent(),
        }
    }
}

/// Unwrap a table of images to one backend's textures.
///
/// An image from another backend is an error rather than a skip: the slots are
/// positional, so dropping one would silently shift every slot after it.
#[cfg(feature = "vulkan")]
fn vulkan_textures<'a>(images: &[&'a Image]) -> Result<Vec<&'a emblema_hal_vulkan::VulkanTexture>> {
    images
        .iter()
        .map(|image| match image {
            Image::Vulkan(texture) => Ok(texture),
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        })
        .collect()
}

#[cfg(feature = "gles")]
fn gles_textures<'a>(images: &[&'a Image]) -> Result<Vec<&'a emblema_hal_gles::GlesTexture>> {
    images
        .iter()
        .map(|image| match image {
            Image::Gles(texture) => Ok(texture),
            #[allow(unreachable_patterns)]
            _ => Err(Error::Unsupported(
                "this image was created by a different context",
            )),
        })
        .collect()
}

pub enum Surface {
    #[cfg(feature = "vulkan")]
    Vulkan(emblema_hal_vulkan::VulkanTexture),
    #[cfg(feature = "gles")]
    Gles(emblema_hal_gles::GlesTexture),
}

impl Surface {
    pub fn extent(&self) -> Extent2D {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(texture) => texture.extent(),
            #[cfg(feature = "gles")]
            Self::Gles(texture) => texture.extent(),
        }
    }

    pub fn format(&self) -> PixelFormat {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(texture) => texture.format(),
            #[cfg(feature = "gles")]
            Self::Gles(texture) => texture.format(),
        }
    }

    /// This surface, drawn, as an image a later draw samples: the same
    /// texture, not a copy.
    ///
    /// What a snapshot is. A picture drawn once into a surface the size of
    /// the snapshot and then drawn many times as an image costs one pass,
    /// where reading it back and writing it into an image would cost a wait
    /// for the device and the pixels across the bus twice. Every surface is
    /// made to be sampled as well as drawn into, so nothing can refuse this.
    ///
    /// The image has one level and no chain: a snapshot is drawn at or near
    /// its own size, and a paint asking for mipmapped sampling reads that
    /// level, as it does from an image made without one. The device keeps
    /// what it draws in order, so a draw sampling the image sees everything
    /// drawn into the surface before this was called, on either backend.
    /// Released with [`Context::destroy_image`].
    ///
    /// Its memory is the surface's, placed as a target's is and not as an
    /// image made by [`Context::create_image`] is: many snapshots of one
    /// size between a quarter and a half of a memory block, all kept, fit
    /// two to a block on Vulkan (#583).
    pub fn into_image(self) -> Image {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(texture) => Image::Vulkan(texture),
            #[cfg(feature = "gles")]
            Self::Gles(texture) => Image::Gles(texture),
        }
    }
}
