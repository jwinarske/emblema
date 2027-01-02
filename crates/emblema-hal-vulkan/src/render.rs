//! Render passes, pipelines, and drawing.
//!
//! Draws are accumulated into a [`Batch`] and submitted together: one geometry
//! upload, one render pass, one submission for the whole thing. A draw per
//! submission is fine for a test and hopeless for a frame loop, where the
//! fixed cost of beginning a pass and waiting on a fence dwarfs the drawing.

use crate::device::VulkanContext;
use crate::recorded::Recorded;
use crate::resource::{backend_err, transition_after, vk_format, VulkanTexture};
use crate::staged::For;
use crate::tracked::Used;
use ash::vk;
use emblema_hal::{
    Batch, BlendMode, ClipRole, Error, Extent2D, MaterialVariant, PassDescriptor, PixelFormat,
    Result, ShaderVariant,
};
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;
use std::collections::HashMap;

/// A render pass is distinguished by the attachment it targets and whether it
/// clears, because the load operation is baked into the object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct RenderPassKey {
    pub(crate) format: vk::Format,
    pub(crate) clears: bool,
    /// Sample count of the attachment being rendered into. Above one, the pass
    /// carries a resolve attachment as well.
    pub(crate) samples: u32,
    /// Whether the pass leaves its target ready for presentation.
    ///
    /// Part of the key because it changes an attachment's final layout, and
    /// two passes whose attachments differ are not compatible.
    pub(crate) presents: bool,
    /// The stencil attachment's format, or `None` for a pass that has none.
    ///
    /// Part of the key rather than a flag because passes are only compatible
    /// when their attachment formats match, so a pipeline built against a pass
    /// with a stencil cannot be used with one without.
    pub(crate) stencil: Option<vk::Format>,
}

/// A pipeline is distinguished by format and blend state.
///
/// Not by load operation: render passes with matching attachment formats and
/// sample counts are compatible, so one pipeline is usable with both the
/// clearing and the preserving pass. That compatibility is what lets a single
/// batch mix blend modes inside one pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PipelineKey {
    pub(crate) format: vk::Format,
    pub(crate) blend: BlendMode,
    /// Whether `blend` takes its factors for an opaque destination
    /// (`BatchDraw::onto_opaque`).
    pub(crate) onto_opaque: bool,
    /// Rasterization sample count, which is baked into a pipeline and must
    /// match the render pass it is used with.
    pub(crate) samples: u32,
    /// The stencil attachment's format, or `None` where the pass has none.
    pub(crate) stencil: Option<vk::Format>,
    /// Which fragment program this pipeline runs.
    ///
    /// `None` is the built-in shader every material shares. `Some` names a
    /// caller's, registered with the context -- which is the whole of what a
    /// runtime effect is here: a pipeline built from a module this renderer
    /// did not know about when it was built.
    pub(crate) program: Option<u32>,
    /// What this pipeline does with the stencil.
    ///
    /// The value compared against is dynamic state rather than part of the key,
    /// so a clip stack of any depth costs three pipelines rather than three per
    /// level. Only the operation differs between them, and that is baked in.
    pub(crate) role: ClipRole,
    /// Which parts of the built-in shader this pipeline compiles. A draw with
    /// a program of its own asks for the same one whatever its paint, since
    /// only the vertex stage is taken from it.
    pub(crate) shader: ShaderVariant,
    /// The mode that shader blends by, for a draw it blends with what is
    /// under it (`BatchDraw::shader_blend`).
    pub(crate) shader_blend: Option<BlendMode>,
    /// Whether it draws gradients of two stops and no other
    /// (`BatchDraw::draws_two_stops`).
    pub(crate) two_stops: bool,
}

/// The variant a draw's pipeline is kept by: `shader`, but for a draw that
/// only steps the stencil, which has no fragment stage to be a variant of.
fn shader_of(role: ClipRole, shader: ShaderVariant) -> ShaderVariant {
    if role.writes_color() {
        shader
    } else {
        ShaderVariant::ONE_COLOR
    }
}

/// The variant whose fragment stage a built-in draw has, or `None` for no
/// fragment stage: a clip's mask steps the stencil where it covers and writes no
/// color, and a tiling GPU then shades nothing for it.
///
/// Under [`Workaround::ShadeStencilMasks`] a mask has the core's, as every one
/// had once. The driver that needs one crashes on the one-color stage too, of
/// which a mask keeps nothing.
///
/// [`Workaround::ShadeStencilMasks`]: emblema_hal::workarounds::Workaround::ShadeStencilMasks
fn built_in_stage(
    role: ClipRole,
    shader: ShaderVariant,
    shades_masks: bool,
) -> Option<ShaderVariant> {
    match (role.writes_color(), shades_masks) {
        (true, _) => Some(shader),
        (false, true) => Some(ShaderVariant::CORE),
        (false, false) => None,
    }
}

/// The translation of the built-in shader that carries a variant's parts.
///
/// A caller's program keeps only the vertex stage, which every variant shares,
/// so which one is of no account. `samples_destination` is the device's; see
/// `Workaround::SampleDestination`.
pub(crate) fn solid_variant(
    variant: ShaderVariant,
    samples_destination: bool,
) -> emblema_shaders::SolidVariant {
    use emblema_shaders::Destination;
    use emblema_shaders::SolidKinds;
    let kinds = match variant.material {
        MaterialVariant::Core if variant.places_dither => SolidKinds::PlacedCore,
        MaterialVariant::Gradient if variant.places_dither => SolidKinds::PlacedGradients,
        MaterialVariant::Core | MaterialVariant::Runtime => SolidKinds::Core,
        MaterialVariant::Image => SolidKinds::Images,
        MaterialVariant::Mesh => SolidKinds::Meshes,
        MaterialVariant::Shape => SolidKinds::Shapes,
        MaterialVariant::Pass => SolidKinds::Passes,
        MaterialVariant::Gradient => SolidKinds::Gradients,
        MaterialVariant::PlainImage => SolidKinds::PlainImages,
        MaterialVariant::OneColor => SolidKinds::OneColor,
    };
    emblema_shaders::SolidVariant {
        kinds,
        filters: variant.filters,
        tint_blends: variant.tint_blends,
        destination: match (variant.reads_destination, samples_destination) {
            (false, _) => Destination::None,
            (true, false) => Destination::Fetched,
            (true, true) => Destination::Sampled,
        },
    }
}

/// The module of a built-in draw's fragment stage, holding the one mode it
/// blends by where it blends in the shader, and two stops where it draws no
/// other gradient; `None` where it has no such stage.
fn built_in_words(
    key: PipelineKey,
    shades_masks: bool,
    samples_destination: bool,
) -> Option<std::borrow::Cow<'static, [u32]>> {
    let shader = built_in_stage(key.role, key.shader, shades_masks)?;
    let variant = solid_variant(shader, samples_destination);
    let mode = key.shader_blend.map(|mode| mode.code() as u32);
    Some(variant.spirv_with(mode, key.two_stops))
}

/// Cached pipeline objects, built on demand and held for the context's life.
///
/// Pipeline creation costs milliseconds, so building one per draw would put
/// exactly the compilation stall in the frame loop that compiling everything
/// ahead of time is meant to avoid.
#[derive(Default)]
pub(crate) struct PipelineCache {
    pub(crate) layout: Option<vk::PipelineLayout>,
    pub(crate) render_passes: HashMap<RenderPassKey, vk::RenderPass>,
    pub(crate) pipelines: HashMap<PipelineKey, vk::Pipeline>,
    /// The driver's own cache, which every pipeline is built through:
    /// `None` until the first is built or a saved one is loaded
    /// (`compiled.rs`).
    pub(crate) driver: Option<std::sync::Arc<crate::compiled::DriverCache>>,
    /// Caches a load replaced while a job was still building through them,
    /// until they can be merged into `driver`: see
    /// `VulkanContext::settle_pipeline_caches`.
    pub(crate) superseded: Vec<std::sync::Arc<crate::compiled::DriverCache>>,
}

impl PipelineCache {
    pub(crate) fn render_pass(&self, key: RenderPassKey) -> Option<vk::RenderPass> {
        self.render_passes.get(&key).copied()
    }

    pub(crate) fn pipeline(&self, key: PipelineKey) -> Option<vk::Pipeline> {
        self.pipelines.get(&key).copied()
    }

    pub(crate) fn layout(&self) -> Option<vk::PipelineLayout> {
        self.layout
    }

    pub(crate) fn destroy(&mut self, device: &ash::Device) {
        // SAFETY: called from context teardown, after the queue has drained.
        unsafe {
            for pipeline in self.pipelines.values() {
                device.destroy_pipeline(*pipeline, None);
            }
            for pass in self.render_passes.values() {
                device.destroy_render_pass(*pass, None);
            }
            if let Some(layout) = self.layout {
                device.destroy_pipeline_layout(layout, None);
            }
        }
        // Destroyed here unless a pipeline is being built through it on
        // another thread, and then when that is done.
        self.driver = None;
        self.superseded.clear();
        self.pipelines.clear();
        self.render_passes.clear();
        self.layout = None;
    }
}

impl VulkanContext {
    /// Build the pipelines a frame into `format` needs first, before any frame
    /// asks for them.
    ///
    /// A pipeline is otherwise built by the first draw that needs it, and on
    /// some drivers that is where the shader is compiled, inside whichever
    /// frame happens to be first. Calling this when the context is made moves
    /// that cost to a moment the caller chooses -- a thread of its own, while
    /// the rest of its startup runs -- as upstream builds its pipelines when
    /// its context is created.
    ///
    /// What is built is the source-over pipeline with the shader variant for
    /// one color ([`ShaderVariant::ONE_COLOR`]), with the core one
    /// ([`ShaderVariant::CORE`]: glyphs and the rarer gradients) and with the
    /// one that draws the commonest gradients
    /// ([`MaterialVariant::Gradient`]; for two stops, and for any), each at one
    /// sample and at `samples`, with no stencil and with one, and the two
    /// pipelines a clip's mask is drawn with, as a canvas draws it
    /// ([`BlendMode::Src`]): the ones a frame draws first, and the ones that
    /// compile that variant at each sample count. Every other blend mode and
    /// variant is left to its first use, or to
    /// [`VulkanContext::prepare_variant`]. A driver that compiles once per
    /// variant and sample count builds the other blend modes in microseconds
    /// once these exist; one that compiles every pipeline afresh, lavapipe at
    /// about 26 ms each, would pay seconds for all of them on every start,
    /// for modes most frames never use.
    ///
    /// `samples` is the count a canvas antialiases at, four unless it was
    /// given another. One builds the single-sample set only. A count the
    /// device does not support is refused here, as a pass at that count
    /// would be.
    pub fn prepare_pipelines(&mut self, format: PixelFormat, samples: u32) -> Result<()> {
        self.alive()?;
        self.prepare(format, samples, ShaderVariant::ONE_COLOR, true)?;
        self.prepare(format, samples, ShaderVariant::CORE, false)?;
        let gradient = ShaderVariant {
            material: MaterialVariant::Gradient,
            ..ShaderVariant::CORE
        };
        self.prepare(format, samples, gradient, false)
    }

    /// Build the source-over pipelines of one more variant of the built-in
    /// shader, ahead of the first draw that needs it: at one sample and at
    /// `samples`, with no stencil and with one. A variant that reads its
    /// destination blends in the shader and gets `Src` ones as well: paths
    /// use those, and glyphs, sprites, circles and the like the source-over
    /// ones (`BatchDraw::pieces`). It gets both for every mode a canvas has the
    /// shader blend by here ([`ShaderVariant::blends`]), fifteen or more, since a
    /// pipeline's shader holds one: several times what one mode takes, which is
    /// [`VulkanContext::prepare_blend`]'s to build. The gradients get two, one
    /// for two stops alone (`BatchDraw::draws_two_stops`).
    ///
    /// [`VulkanContext::prepare_pipelines`] builds the one-color, core and
    /// gradient variants alone, which are what nearly every frame needs. What else an
    /// application draws is its own to know: one whose first screen has rounded rectangles and shadows
    /// names [`MaterialVariant::Shape`], one that composites layers or draws
    /// images [`MaterialVariant::PlainImage`], and one whose images are tiled,
    /// or read by another quality than linear and nearest,
    /// [`MaterialVariant::Image`]. Each is a compile of its own, most
    /// of a second on some drivers, so this belongs with a step that prepares
    /// once and keeps the result ([`VulkanContext::pipeline_cache_data`]),
    /// not with every start.
    ///
    /// [`MaterialVariant::Runtime`] is refused: its fragment stage is a
    /// caller's program, which is built when a draw names it.
    pub fn prepare_variant(
        &mut self,
        format: PixelFormat,
        samples: u32,
        shader: ShaderVariant,
    ) -> Result<()> {
        self.alive()?;
        if shader.material == MaterialVariant::Runtime {
            return Err(Error::Unsupported(
                "a runtime program is built by the draw that names it",
            ));
        }
        self.prepare(format, samples, shader, false)
    }

    /// Build one pipeline of [`VulkanContext::prepare_variant`]'s, or the two
    /// of the gradients (two stops, and any) or for each mode of a variant that
    /// reads its destination: what is
    /// for a pass at exactly `samples`, with a stencil where the pass is
    /// `clipped` and without where it is not.
    ///
    /// For a caller that prepares between frames, which a compile holds up for
    /// as long as it takes: this is the least there is to do at a time, and
    /// for a variant that reads its destination
    /// [`VulkanContext::prepare_blend`] is. A
    /// multisampled frame can have passes at one sample too, so one prepared at
    /// `samples` alone may still leave a draw to build its own. The two a
    /// clip's mask is drawn with are [`VulkanContext::prepare_pipelines`]'s
    /// alone.
    pub fn prepare_variant_at(
        &mut self,
        format: PixelFormat,
        samples: u32,
        clipped: bool,
        shader: ShaderVariant,
    ) -> Result<()> {
        self.alive()?;
        if shader.material == MaterialVariant::Runtime {
            return Err(Error::Unsupported(
                "a runtime program is built by the draw that names it",
            ));
        }
        self.check_prepared_samples(samples)?;
        let blends = shader.blends(self.capabilities());
        self.prepare_at(format, samples, clipped, shader, &blends, false)
    }

    /// Build the two pipelines a draw of `shader`'s material needs where the
    /// shader blends it by `mode` with what is under it, as
    /// [`VulkanContext::prepare_variant_at`] builds them for every mode:
    /// `shader` is taken to read its destination, whatever it says.
    ///
    /// For an application that knows which modes it draws with, and for one
    /// that prepares between frames.
    pub fn prepare_blend(
        &mut self,
        format: PixelFormat,
        samples: u32,
        clipped: bool,
        shader: ShaderVariant,
        mode: BlendMode,
    ) -> Result<()> {
        self.alive()?;
        if shader.material == MaterialVariant::Runtime {
            return Err(Error::Unsupported(
                "a runtime program is built by the draw that names it",
            ));
        }
        self.check_prepared_samples(samples)?;
        let shader = ShaderVariant {
            reads_destination: true,
            ..shader
        };
        self.prepare_at(format, samples, clipped, shader, &[Some(mode)], false)
    }

    /// `shader`'s source-over pipelines (and `Src` ones for one that reads
    /// its destination, for each mode it blends by) at one sample and at
    /// `samples`, with and without a stencil; with `masks`, the two a clip's mask is drawn with as well.
    fn prepare(
        &mut self,
        format: PixelFormat,
        samples: u32,
        shader: ShaderVariant,
        masks: bool,
    ) -> Result<()> {
        self.check_prepared_samples(samples)?;
        // Refused before anything is built.
        crate::stencil::stencil_format(self)?;
        let blends = shader.blends(self.capabilities());
        let counts: &[u32] = if samples > 1 { &[1, samples] } else { &[1] };
        for &samples in counts {
            for clipped in [false, true] {
                self.prepare_at(format, samples, clipped, shader, &blends, masks)?;
            }
        }
        Ok(())
    }

    fn check_prepared_samples(&self, samples: u32) -> Result<()> {
        if !samples.is_power_of_two() {
            return Err(Error::Unsupported("sample count is not a power of two"));
        }
        if !self.capabilities().sample_counts.supports(samples) {
            return Err(Error::Unsupported("sample count not supported by device"));
        }
        Ok(())
    }

    /// [`Self::prepare`], for one sample count, with a stencil or without.
    fn prepare_at(
        &mut self,
        format: PixelFormat,
        samples: u32,
        clipped: bool,
        mut shader: ShaderVariant,
        blends: &[Option<BlendMode>],
        masks: bool,
    ) -> Result<()> {
        // As a draw has it, whose variant the pipeline is looked up by.
        shader.places_dither &= matches!(
            shader.material,
            MaterialVariant::Core | MaterialVariant::Gradient
        );
        let format = vk_format(format);
        let stencil = if clipped {
            Some(crate::stencil::stencil_format(self)?)
        } else {
            None
        };
        // Compatible with the preserving and presenting passes of the
        // same attachments, so the pipelines built here serve them too.
        let render_pass = self.ensure_render_pass(RenderPassKey {
            format,
            clears: true,
            samples,
            presents: false,
            stencil,
        })?;
        // A mask writes the stencil alone, and a canvas draws it with
        // `Src`: the blend is part of a pipeline's key, so it is the
        // one built here. A draw that reads its destination blends in
        // the shader and asks the blend unit for `Src`, or for
        // source-over where it is one of pieces (`BatchDraw::unit_blend`).
        let mut wanted = vec![(ClipRole::Content, BlendMode::SrcOver)];
        if shader.reads_destination {
            wanted.push((ClipRole::Content, BlendMode::Src));
        }
        if masks && stencil.is_some() {
            wanted.push((ClipRole::Narrow, BlendMode::Src));
            wanted.push((ClipRole::Widen, BlendMode::Src));
        }
        // As `BatchDraw::draws_two_stops` has it: gradients of two stops, and
        // the others.
        let two = shader.material == MaterialVariant::Gradient && !shader.reads_destination;
        let stops: &[bool] = if two { &[true, false] } else { &[false] };
        for shader_blend in blends {
            for &(role, blend) in &wanted {
                for &two_stops in stops {
                    self.ensure_pipeline(
                        PipelineKey {
                            format,
                            blend,
                            onto_opaque: false,
                            samples,
                            stencil,
                            program: None,
                            role,
                            shader: shader_of(role, shader),
                            shader_blend: shader_blend.filter(|_| role.writes_color()),
                            two_stops: two_stops && role.writes_color(),
                        },
                        render_pass,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// How many pipelines this context has built, by
    /// [`VulkanContext::prepare_pipelines`] or by a draw's first use.
    pub fn pipeline_count(&self) -> usize {
        self.pipeline_cache().pipelines.len()
    }

    /// Draw a single set of triangles. A convenience over [`Batch`].
    ///
    /// The material is in linear space with **straight alpha**; it is
    /// premultiplied on the way to the target, which holds premultiplied color.
    pub fn draw_indexed(
        &mut self,
        target: &mut VulkanTexture,
        vertices: &[[f32; 2]],
        indices: &[u32],
        material: emblema_hal::Material,
        blend: BlendMode,
        clear: Option<[f32; 4]>,
    ) -> Result<()> {
        self.alive()?;
        self.owns(&*target)?;
        let mut batch = Batch::new();
        batch.push(vertices, indices, material, blend)?;
        self.submit_batch(
            target,
            &batch,
            PassDescriptor {
                clear,
                samples: 1,
                viewport: None,
            },
        )
    }

    /// Record and submit a whole batch as one render pass.
    pub fn submit_batch(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
    ) -> Result<()> {
        self.alive()?;
        self.owns(&*target)?;
        self.submit_batch_textured(target, batch, pass, &[])
    }

    /// Record and submit a whole batch as one render pass, with a texture table
    /// its image paints index, and wait for it.
    pub fn submit_batch_textured(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
    ) -> Result<()> {
        self.record_batch_textured(target, batch, pass, textures)?;
        self.finish_recorded()
    }

    /// Record a whole batch as one render pass, to go to the GPU with the next
    /// submission this context makes.
    ///
    /// For a pass whose result only a later one needs, a layer above all:
    /// nothing waits for it, and a frame of any number of layers is one
    /// submission. Whatever the batch samples has to live until that
    /// submission has finished. Destroying a texture before it is made is
    /// allowed: see [`Self::destroy_texture`].
    pub fn record_batch_textured(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
    ) -> Result<()> {
        self.usable_in_a_pass(target, textures)?;
        self.check_pass(batch, pass)?;
        // Nothing to draw still clears, which is what a caller submitting an
        // empty scene expects. With no clear either, there is nothing to do.
        if batch.is_empty() {
            return match pass.clear {
                // A clear by itself is a kind of copy, and needs an image made
                // to be copied to. Any other is cleared as a frame is, which
                // it has to allow to be a target at all.
                Some(c) if target.takes_copies() => self.record_clear(target, c),
                Some(c) => self.record_clearing_pass(target, c),
                None => Ok(()),
            };
        }
        let recorded = self.record_pass(target, batch, pass, textures, false)?;
        self.keep_recorded(recorded);
        Ok(())
    }

    /// Record a pass that clears `target` and draws nothing. It clears one
    /// level, which is all that an image not from `create_texture` has. The
    /// caller has checked that the target can be drawn into.
    pub(crate) fn record_clearing_pass(
        &mut self,
        target: &mut VulkanTexture,
        color: [f32; 4],
    ) -> Result<()> {
        let pass = PassDescriptor::clear(color);
        let recorded = self.record_pass(target, &Batch::new(), pass, &[], false)?;
        self.keep_recorded(recorded);
        Ok(())
    }

    /// That this context can draw into `target` and sample `textures`.
    fn usable_in_a_pass(
        &mut self,
        target: &VulkanTexture,
        textures: &[&VulkanTexture],
    ) -> Result<()> {
        self.alive()?;
        self.owns(target)?;
        // Another module's texture, lent to be sampled: its owner tracks
        // the layout it is in, a pass here would change that behind it, and
        // the image may not have been made to be drawn into at all.
        if target.is_lent() {
            return Err(Error::Unsupported(
                "drawing into an image lent to be sampled",
            ));
        }
        // A framebuffer over an image made without the usage is invalid.
        // A pass that only clears is refused with the rest, as on GLES,
        // though the waiting form would mostly clear by a copy:
        // `clear_texture` is that, by name.
        if !target.usage.render_target {
            return Err(Error::Unsupported(
                "drawing into a texture that was not created as a render target",
            ));
        }
        for texture in textures {
            self.owns(*texture)?;
        }
        self.release_retired();
        Ok(())
    }

    /// What every pass is refused for before anything is made for it.
    fn check_pass(&self, batch: &Batch, pass: PassDescriptor) -> Result<()> {
        self.capabilities().check_blend_modes(batch)?;
        if !pass.samples.is_power_of_two() {
            return Err(Error::Unsupported("sample count is not a power of two"));
        }
        if !self.capabilities().sample_counts.supports(pass.samples) {
            return Err(Error::Unsupported("sample count not supported by device"));
        }
        if pass.is_multisampled() && pass.clear.is_none() {
            // A multisample pass renders into a transient buffer and resolves
            // out of it. Preserving would mean seeding that buffer with the
            // target's existing contents, and there is no reverse of a resolve
            // to do it with -- it would take a full-screen draw. Refusing is
            // better than silently discarding what the target held.
            return Err(Error::Unsupported(
                "a multisampled pass must clear: give the pass a clear color, \
                 or draw it at one sample. Preserving would need a \
                 resolved-to-multisample copy, which this technique has no \
                 reverse of",
            ));
        }
        Ok(())
    }

    /// The multisample and stencil buffers a pass renders through, kept ones
    /// where the context has them, shared with any submission in flight, and
    /// made and kept where it does not. Each is noted in `uses`, for
    /// [`Self::release_pass_buffers_of`] once the GPU is done with the pass.
    fn share_pass_buffers(
        &mut self,
        target: &VulkanTexture,
        pass: PassDescriptor,
        stencil_format: Option<vk::Format>,
        uses: &mut PassBuffers,
    ) -> Result<(Option<vk::ImageView>, Option<vk::ImageView>)> {
        let extent = target.extent();
        let multisample = if pass.is_multisampled() {
            let key = crate::kept::ColorKey {
                extent,
                samples: pass.samples,
            };
            let format = target.format();
            let kept = self
                .kept_color
                .share_where(&key, |buffer| buffer.view_of(format).is_some())
                .and_then(|(id, buffer)| Some((id, buffer.view_of(format)?)));
            let (id, view) = match kept.or_else(|| self.share_color_memory(&key, format)) {
                Some(shared) => shared,
                None => {
                    let texel = u64::from(format.bytes_per_pixel());
                    self.make_room_for_a_pass_buffer(key.extent, key.samples, texel)?;
                    let old = self.kept_color.make_room();
                    self.destroy_pass_buffers(old, Vec::new());
                    let made = self.create_multisample_buffer(target, pass.samples)?;
                    let (id, buffer) = self.kept_color.keep(key, made);
                    let view = buffer.view;
                    self.mark_held_buffers();
                    (id, view)
                }
            };
            uses.color = Some(id);
            Some(view)
        } else {
            None
        };
        let stencil = match stencil_format {
            Some(format) => {
                let key = crate::kept::StencilKey {
                    extent,
                    format,
                    samples: pass.samples,
                };
                let (id, view) = match self.kept_stencil.share(&key) {
                    Some((id, buffer)) => (id, buffer.view),
                    None => {
                        let texel = crate::stencil::texel_bytes(format);
                        self.make_room_for_a_pass_buffer(extent, pass.samples, texel)?;
                        let old = self.kept_stencil.make_room();
                        self.destroy_pass_buffers(Vec::new(), old);
                        let made = match crate::stencil::create(self, extent, pass.samples, format)
                        {
                            Ok(made) => made,
                            Err(e) => {
                                self.release_pass_buffers_of(uses);
                                return Err(e);
                            }
                        };
                        let (id, buffer) = self.kept_stencil.keep(key, made);
                        let view = buffer.view;
                        self.mark_held_buffers();
                        (id, view)
                    }
                };
                uses.stencil = Some(id);
                Some(view)
            }
            None => None,
        };
        Ok((multisample, stencil))
    }

    /// A kept multisample buffer given an image of `format` too, where one of
    /// `key` has memory such an image can use. `None` where there is none, or
    /// where the driver refuses, and the pass then has a buffer made.
    fn share_color_memory(
        &mut self,
        key: &crate::kept::ColorKey,
        format: PixelFormat,
    ) -> Option<(crate::kept::Use, vk::ImageView)> {
        self.check_multisample_attachment(key.extent, format, key.samples)
            .ok()?;
        let device = self.raw_device().clone();
        let (id, buffer) = self.kept_color.share_where(key, |buffer| {
            match alias_color(&device, buffer, key, format) {
                Some((image, view)) => {
                    buffer.others.push((format, image, view));
                    true
                }
                None => false,
            }
        })?;
        Some((id, buffer.view_of(format)?))
    }

    /// A pass is done with its buffers: the GPU has finished it, or it was
    /// never submitted. Frees what that leaves past what is kept.
    pub(crate) fn release_pass_buffers_of(&mut self, uses: &mut PassBuffers) {
        if let Some(id) = uses.color.take() {
            let old = self.kept_color.release(id);
            self.destroy_pass_buffers(old, Vec::new());
        }
        if let Some(id) = uses.stencil.take() {
            let old = self.kept_stencil.release(id);
            self.destroy_pass_buffers(Vec::new(), old);
        }
    }

    /// Destroys multisample and stencil buffers the context no longer keeps.
    /// `Kept` gives back only what no submission is using.
    pub(crate) fn destroy_pass_buffers(
        &mut self,
        color: Vec<crate::kept::ColorBuffer>,
        stencil: Vec<crate::stencil::StencilBuffer>,
    ) {
        for buffer in color {
            // SAFETY: released by its last user, so in no submission. The
            // images of other formats go before the memory they share.
            unsafe {
                for (_, image, view) in buffer.others {
                    self.raw_device().destroy_image_view(view, None);
                    self.raw_device().destroy_image(image, None);
                }
                self.raw_device().destroy_image_view(buffer.view, None);
            }
            self.free_texture(buffer.texture);
        }
        for buffer in stencil {
            buffer.destroy(self);
        }
    }

    /// The stencil format this submission needs, or `None` if it needs none.
    ///
    /// Resolved once per submission rather than per draw so that every key
    /// built from it agrees, and refused up front where the clip stack is
    /// deeper than a stencil can distinguish: past that point the value wraps
    /// to zero and the clip admits everything it was meant to exclude, which is
    /// a picture rather than an error.
    fn stencil_format_for(&self, batch: &Batch) -> Result<Option<vk::Format>> {
        if !batch.uses_stencil() {
            return Ok(None);
        }
        batch.check_clip_depth()?;
        crate::stencil::stencil_format(self).map(Some)
    }

    fn create_multisample_buffer(
        &mut self,
        target: &VulkanTexture,
        samples: u32,
    ) -> Result<crate::kept::ColorBuffer> {
        // One level: it is resolved, never sampled, so a chain over it would
        // be levels nothing reads.
        let texture =
            self.create_multisample_attachment(target.extent(), target.format(), samples)?;

        let device = self.raw_device().clone();
        match color_view(&device, texture.raw_image(), target.format()) {
            Ok(view) => Ok(crate::kept::ColorBuffer {
                texture,
                view,
                others: Vec::new(),
            }),
            Err(e) => {
                self.free_texture(texture);
                Err(backend_err("create_image_view", e))
            }
        }
    }

    /// Submit a batch without waiting, returning a fence that signals when the
    /// GPU is finished.
    ///
    /// The waiting form is right for tests and setup. A frame loop needs this
    /// one: it hands the caller something to attach to a page flip, or to wait
    /// on while the next frame is already being recorded. Everything the
    /// submission still needs — the command buffer and the pass's transient
    /// framebuffer objects — travels with the fence, because none of it can be
    /// released until the work completes.
    ///
    /// An empty batch is a pass that clears, or keeps, the target and draws
    /// nothing, and has a fence like any other.
    ///
    /// The returned fence must be handed back to [`Self::retire_fence`].
    pub fn submit_batch_deferred(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
    ) -> Result<crate::fence::VulkanFence> {
        self.alive()?;
        self.owns(&*target)?;
        self.submit_batch_deferred_synchronized(target, batch, pass, &[], Default::default())
    }

    /// Submit without waiting, gating the work on semaphores the caller owns.
    ///
    /// What a swapchain needs: the render must not touch the image before
    /// acquisition has signaled, and presentation must not read it before the
    /// render has. Neither is expressible with a fence, because both are
    /// device-side orderings that no one should be blocking a thread to
    /// enforce.
    /// `textures` is the table a [`emblema_hal::Material::Image`] slot indexes, exactly as
    /// the waiting form takes it. A frame that composites a layer needs it:
    /// the pass that lands in a presentable image is the one that samples the
    /// layer, so a deferred submission that could not sample anything meant a
    /// frame with layers could be rendered offscreen and never presented.
    pub fn submit_batch_deferred_synchronized(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
        sync: crate::device::FrameSync<'_>,
    ) -> Result<crate::fence::VulkanFence> {
        self.usable_in_a_pass(target, textures)?;
        self.check_pass(batch, pass)?;
        if sync.presents && target.mip_levels > 1 {
            // The render pass leaves the level it draws in the presentation
            // layout and the others where they were, and one layout is
            // tracked for the image. No image a presentation engine takes
            // has a chain, so this is refused and not made to work.
            return Err(Error::Unsupported(
                "presenting a texture with more than one mip level",
            ));
        }
        let pass = if batch.is_empty() {
            // Nothing has an edge to smooth, so no multisample buffer either.
            pass.with_samples(1)
        } else {
            pass
        };
        let recorded = self.record_pass(target, batch, pass, textures, sync.presents)?;
        match self.submit_exportable(recorded, sync) {
            Ok(fence) => Ok(fence),
            Err(e) => {
                // What was not submitted is nothing's to read.
                self.release_finished();
                Err(e)
            }
        }
    }

    /// Release a deferred submission once its work has completed.
    pub fn retire_fence(&mut self, mut fence: crate::fence::VulkanFence) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&fence) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).retire_fence(fence);
                self.prune_retired();
                return;
            }
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        // Waits for the submission, then releases what it held -- in that
        // order, since the buffers are what the submission was reading.
        if let Err(e) = fence.retire() {
            let _ = self.driver_err("wait_for_fences", e);
        }
        let recorded = std::mem::take(
            fence
                .recorded
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for recorded in recorded {
            self.release_recorded(recorded);
        }
        self.age_kept();
    }

    /// Record one render pass: everything it needs made, its command buffer
    /// ended, and `target` left in the layout the pass leaves it in.
    ///
    /// The caller has checked the batch and the pass. An empty batch records
    /// what the pass does to the target by itself, which is to clear or keep it.
    fn record_pass(
        &mut self,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
        presents: bool,
    ) -> Result<Recorded> {
        let mut recorded = Recorded::default();
        match self.record_pass_into(&mut recorded, target, batch, pass, textures, presents) {
            Ok(()) => Ok(recorded),
            Err(e) => {
                self.abandon(recorded);
                Err(e)
            }
        }
    }

    fn record_pass_into(
        &mut self,
        recorded: &mut Recorded,
        target: &mut VulkanTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&VulkanTexture],
        presents: bool,
    ) -> Result<()> {
        let format = vk_format(target.format());
        let stencil_format = self.stencil_format_for(batch)?;
        let render_pass = self.ensure_render_pass(RenderPassKey {
            format,
            clears: pass.clear.is_some(),
            samples: pass.samples,
            presents,
            stencil: stencil_format,
        })?;
        // Resolved before recording so the loop below needs nothing from the
        // cache, which keeps it free of borrows on the context.
        let mut pipelines = Vec::with_capacity(batch.draws().len());
        for draw in batch.draws() {
            let key = PipelineKey {
                format,
                program: draw.material.program(),
                blend: draw.unit_blend(),
                onto_opaque: draw.onto_opaque,
                shader: shader_of(draw.stencil.role, draw.shader_variant()),
                shader_blend: draw
                    .shader_blend()
                    .filter(|_| draw.stencil.role.writes_color()),
                two_stops: draw.draws_two_stops() && draw.stencil.role.writes_color(),
                samples: pass.samples,
                stencil: stencil_format,
                role: draw.stencil.role,
            };
            self.ensure_pipeline(key, render_pass)?;
            pipelines.push(self.pipeline_cache().pipeline(key).expect("ensured above"));
        }

        let device = self.raw_device().clone();
        let device = &device;
        // The vertices, the indices and the pipeline layout; none of them, nor
        // any descriptor, for a batch that draws nothing.
        let mut geometry = None;
        if !batch.is_empty() {
            recorded.bindings = Some(crate::sampling::build(self, batch, textures)?);
            let vertices = self.upload(
                cast_bytes(batch.vertices()),
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )?;
            let vertex_buffer = vertices.buffer;
            recorded.buffers.push(vertices);
            let indices = self.upload(
                cast_bytes(batch.indices()),
                vk::BufferUsageFlags::INDEX_BUFFER,
            )?;
            let index_buffer = indices.buffer;
            recorded.buffers.push(indices);
            let (material_buffer, materials) =
                crate::materials::build(self, batch, target.format(), textures)?;
            recorded.buffers.push(material_buffer);
            recorded.materials = Some(materials);
            let layout = self.pipeline_cache().layout().expect("ensured above");
            geometry = Some((vertex_buffer, index_buffer, layout));
        }
        let extent = target.extent();

        // The texture's own, kept for every pass into it; or one for this
        // pass, of an image the texture only borrows.
        let target_view = target.target_view(device)?;
        if target_view.owned {
            recorded.view = target_view.view;
        }
        let view = target_view.view;

        // The pass's multisample and stencil buffers, shared with the
        // submissions in flight, and used by this one until it has finished.
        let (multisample, stencil) =
            self.share_pass_buffers(target, pass, stencil_format, &mut recorded.pass_buffers)?;

        // Order matches the render pass: the multisample attachment first, the
        // resolve target the caller reads, then the stencil.
        let mut attachments: Vec<vk::ImageView> = match multisample {
            Some(ms_view) => vec![ms_view, view],
            None => vec![view],
        };
        if let Some(stencil) = stencil {
            attachments.push(stencil);
        }
        // A framebuffer of the kept view alone is kept with it. One that
        // names a multisample or stencil buffer is this pass's: those are
        // shared between passes and freed when none uses them.
        let alone = !target_view.owned && attachments.len() == 1;
        let kept = alone
            .then(|| target.kept_framebuffer(render_pass))
            .flatten();
        let framebuffer = match kept {
            Some(framebuffer) => framebuffer,
            None => {
                let fb_info = vk::FramebufferCreateInfo::default()
                    .render_pass(render_pass)
                    .attachments(&attachments)
                    .width(extent.width)
                    .height(extent.height)
                    .layers(1);
                let framebuffer = unsafe { device.create_framebuffer(&fb_info, None) }
                    .map_err(|e| backend_err("create_framebuffer", e))?;
                if !(alone && target.keep_framebuffer(render_pass, framebuffer)) {
                    recorded.framebuffer = framebuffer;
                }
                framebuffer
            }
        };

        let previous_layout = target.layout();
        let cmd = self.begin_one_shot()?;
        recorded.cmd = cmd;
        recorded.used = std::iter::once(&*target)
            .chain(textures.iter().copied())
            .map(Used::new)
            .collect();

        // SAFETY: every object below belongs to this device and the command
        // buffer is in the recording state.
        unsafe {
            // A texture of the `gpu` module's may have been written by a
            // submission nothing waited for.
            #[cfg(feature = "gpu")]
            if textures.iter().any(|texture| texture.is_lent()) {
                self.repeat_pending_barriers(cmd);
            }
            // Before the render pass begins, since a layout transition is not
            // legal inside one. A layer target sits in the color-attachment
            // layout its own pass left it in, which a shader cannot read.
            crate::sampling::transition_for_sampling(device, cmd, textures);

            // And so must one that was just uploaded to or cleared, which may
            // be recorded ahead of this: the render pass orders itself after
            // earlier passes, and not after a copy.
            // A copy out of it is the same: nothing may have waited for that
            // either, and this pass would write what it is still reading.
            // And work outside this module can have left it in any layout
            // (`VulkanTexture::assume_layout`), so what is named here is what
            // the render pass does order itself after.
            let ordered = matches!(
                previous_layout,
                vk::ImageLayout::UNDEFINED
                    | vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
                    | vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                    | vk::ImageLayout::PRESENT_SRC_KHR
            );
            // And so must a target with a chain of levels that is anywhere
            // else. A clearing pass moves the level it renders into and no
            // other, while one layout is tracked for the image: without this
            // the other levels stayed where they were, and the next
            // transition named a layout they were never in, which leaves
            // their contents undefined. This one moves them all from the
            // layout they are in, so what the smaller levels hold is kept.
            let chained = target.mip_levels > 1
                && previous_layout != vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
            if pass.clear.is_none() || !ordered || chained {
                // A presentable image is the engine's until the acquire
                // semaphore, which the submission waits on at this stage.
                let acquired = if presents {
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                } else {
                    vk::PipelineStageFlags::empty()
                };
                // A pass that clears an only level keeps nothing of it.
                let discards = pass.clear.is_some() && target.mip_levels == 1;
                let transition = if discards {
                    crate::resource::transition_discarding
                } else {
                    transition_after
                };
                transition(
                    device,
                    cmd,
                    target.raw_image(),
                    previous_layout,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    acquired,
                );
            }

            // One clear value per attachment, as the waiting form gives: the
            // resolve target's is discarded, and the stencil starts at zero.
            let mut clear_values = vec![vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: pass.clear.unwrap_or([0.0; 4]),
                },
            }];
            clear_values.resize(attachments.len(), vk::ClearValue::default());
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: extent.width,
                    height: extent.height,
                },
            };
            let begin = vk::RenderPassBeginInfo::default()
                .render_pass(render_pass)
                .framebuffer(framebuffer)
                .render_area(area)
                .clear_values(&clear_values);
            let viewport = pass_viewport(pass, extent);

            device.cmd_begin_render_pass(cmd, &begin, vk::SubpassContents::INLINE);
            device.cmd_set_viewport(cmd, 0, &[viewport]);
            device.cmd_set_scissor(cmd, 0, &[area]);
            if let Some((vertex_buffer, index_buffer, layout)) = geometry {
                device.cmd_bind_vertex_buffers(cmd, 0, &[vertex_buffer], &[0]);
                device.cmd_bind_index_buffer(cmd, index_buffer, 0, vk::IndexType::UINT32);

                let bindings = recorded.bindings.as_ref().expect("made above");
                let materials = recorded.materials.as_ref().expect("made above");
                let recording = PassRecording {
                    device,
                    cmd,
                    layout,
                    area,
                    viewport,
                    bindings,
                    materials,
                };
                let mut state = RecordedState::at_pass_start(area, viewport);
                for (index, (draw, pipeline)) in batch.draws().iter().zip(&pipelines).enumerate() {
                    record_draw(&recording, draw, index, *pipeline, &mut state);
                }
            }
            device.cmd_end_render_pass(cmd);
        }

        unsafe { device.end_command_buffer(cmd) }
            .map_err(|e| backend_err("end_command_buffer", e))?;
        // The layout the render pass declares as its last, so the next
        // operation transitions from here.
        target.set_layout(if presents {
            vk::ImageLayout::PRESENT_SRC_KHR
        } else {
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        });
        Ok(())
    }

    fn ensure_render_pass(&mut self, key: RenderPassKey) -> Result<vk::RenderPass> {
        if let Some(pass) = self.pipeline_cache().render_pass(key) {
            return Ok(pass);
        }
        let device = self.raw_device().clone();
        let pass = build_render_pass(&device, key)?;
        self.pipeline_cache_mut().render_passes.insert(key, pass);
        Ok(pass)
    }

    fn ensure_pipeline(&mut self, key: PipelineKey, render_pass: vk::RenderPass) -> Result<()> {
        if self.pipeline_cache().pipeline(key).is_some() {
            return Ok(());
        }
        let device = self.raw_device().clone();
        let layout = match self.pipeline_cache().layout() {
            Some(l) => l,
            None => {
                // Built here rather than lazily beside the sampler, because
                // every pipeline declares the set whether it samples or not
                // and so cannot be created without it.
                let descriptors = self.descriptor_layout()?;
                let materials = self.material_layout()?;
                let l = build_pipeline_layout(&device, descriptors, materials)?;
                self.pipeline_cache_mut().layout = Some(l);
                l
            }
        };
        // Cloned out of the registry before building, because the build needs
        // the device mutably and a borrowed payload would hold the context.
        let fragment = match key.program {
            Some(id) => Some(self.runtime_program(id)?.to_vec()),
            None => None,
        };
        let built_in = built_in_words(key, self.shades_masks, self.samples_destination);
        let cache = self.driver_cache()?;
        // A 32-bit float target the device cannot blend is written instead,
        // as `Capabilities::writes_without_blending` says for both backends.
        let caps = self.capabilities();
        let blends = match key.format {
            vk::Format::R32G32B32A32_SFLOAT => caps.rgba32_float.blend,
            vk::Format::R32_SFLOAT => caps.r32_float.blend,
            _ => true,
        };
        let pipeline = build_pipeline(
            &device,
            cache.cache,
            key,
            render_pass,
            layout,
            // A caller's program shapes what it draws by what it discards, a
            // mask as well.
            fragment.as_deref().or(built_in.as_deref()),
            blends,
        )?;
        self.pipeline_cache_mut().pipelines.insert(key, pipeline);
        Ok(())
    }

    /// A buffer holding `bytes`, for one submission to read.
    ///
    /// Host-visible, so the write needs no staging copy. Every per-frame
    /// buffer comes through here, vertices, indices and materials alike, and
    /// a texture write's pixels. Its submission over, [`Self::release`] keeps
    /// it for the next upload of its size (see [`crate::staged`]), so the
    /// buffer is made for every use. `usage` says what this one is, and by that
    /// how much may be kept: more of what is drawn with than of pixels.
    pub(crate) fn upload(
        &mut self,
        bytes: &[u8],
        usage: vk::BufferUsageFlags,
    ) -> Result<StagedBuffer> {
        // A kept buffer serves any of these and no other.
        assert!(STAGED_USAGE.contains(usage), "{usage:?}");
        let capacity = crate::staged::capacity_for(bytes.len() as u64);
        let what = if usage == vk::BufferUsageFlags::TRANSFER_SRC {
            For::Image
        } else {
            For::Drawing
        };
        let mut staged = match self.staged.take(capacity, what) {
            Some(staged) => staged,
            None => self.make_staged(capacity)?,
        };
        staged.what = what;
        let Some(slice) = staged.allocation.mapped_slice_mut() else {
            self.destroy_staged(staged);
            return Err(Error::Backend {
                backend: "vulkan",
                detail: "upload allocation was not host-visible".into(),
            });
        };
        slice[..bytes.len()].copy_from_slice(bytes);
        Ok(staged)
    }

    fn make_staged(&mut self, capacity: u64) -> Result<StagedBuffer> {
        let device = self.raw_device().clone();
        let info = vk::BufferCreateInfo::default()
            .size(capacity)
            .usage(STAGED_USAGE)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&info, None) }
            .map_err(|e| backend_err("create_buffer", e))?;

        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let allocation = self
            .allocate(&AllocationCreateDesc {
                name: "upload",
                requirements,
                location: MemoryLocation::CpuToGpu,
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| {
                unsafe { device.destroy_buffer(buffer, None) };
                Error::Backend {
                    backend: "vulkan",
                    detail: format!("upload allocation: {e}"),
                }
            })?;
        let staged = StagedBuffer {
            buffer,
            allocation,
            capacity,
            what: For::Drawing,
            location: MemoryLocation::CpuToGpu,
        };
        if let Err(e) = unsafe {
            device.bind_buffer_memory(
                buffer,
                staged.allocation.memory(),
                staged.allocation.offset(),
            )
        } {
            self.destroy_staged(staged);
            return Err(backend_err("bind_buffer_memory", e));
        }
        Ok(staged)
    }

    /// Gives back a buffer no submission is using any longer: kept for the
    /// next upload of its size, and what that pushes out is destroyed.
    pub(crate) fn release(&mut self, staged: StagedBuffer) {
        let (capacity, what) = (staged.capacity, staged.what);
        for old in self.staged.give(staged, capacity, what) {
            self.destroy_staged(old);
        }
    }

    /// What the upload buffers kept between submissions hold, in bytes, by
    /// the sizes they were made at: counted in [`Self::memory_used`]'s `host`,
    /// and no submission's at the moment. At most 32 MiB, and
    /// 96 with the vertices, indices and materials of sizes that drawing used
    /// before within 16 submissions. Each is freed once 16 submissions
    /// have finished without it, or when [`Self::release_upload_buffers`] or
    /// [`Self::release_pass_buffers`] is called, or when an allocation fails
    /// for want of memory.
    pub fn kept_upload_bytes(&self) -> u64 {
        self.staged.bytes()
    }

    /// What the buffer kept for the next [`Self::read_texture`] holds, in
    /// bytes: counted in [`Self::memory_used`]'s `host`. The last readback's
    /// and no other, none where that was over 32 MiB. The block it is in stays
    /// with it, which may be one made for it. It is freed once more than 60
    /// frames or other recorded submissions have finished without a readback
    /// of its size over at least ten seconds, by
    /// [`Self::release_idle_buffers`] after that time, and with the kept
    /// upload buffers by [`Self::release_upload_buffers`],
    /// [`Self::release_pass_buffers`] or a failed allocation. A caller that
    /// reads once and stops drawing has it until then.
    pub fn kept_readback_bytes(&self) -> u64 {
        self.readback.bytes()
    }

    /// Counts a finished submission against the kept upload, readback,
    /// multisample and stencil buffers, and destroys the ones unused for too
    /// many.
    pub(crate) fn age_kept(&mut self) {
        self.age_kept_by(std::time::Instant::now());
    }

    /// [`Self::age_kept`], for a submission that finished by `now`.
    pub(crate) fn age_kept_by(&mut self, now: std::time::Instant) {
        for old in self.staged.tick() {
            self.destroy_staged(old);
        }
        if let Some(old) = self.readback.tick(now) {
            self.destroy_staged(old);
        }
        self.mark_held_buffers();
        let (color, stencil) = (self.kept_color.tick(now), self.kept_stencil.tick(now));
        self.destroy_pass_buffers(color, stencil);
        self.age_emptied_blocks(now);
    }

    /// Give back the upload buffers kept between submissions and the buffer
    /// kept for the next readback, with the memory blocks kept though nothing
    /// is in them and they are not held, and nothing else: the kept multisample
    /// and stencil buffers and descriptor pools stay, which
    /// [`Self::release_pass_buffers`] frees as well.
    ///
    /// The kept are aged by finished submissions only, so a caller
    /// that uploaded or read back a large image and then stopped drawing holds
    /// the buffers, up to 32 MiB of each and the blocks they are in, or 96 MiB
    /// of uploads where its frames used that much, until it calls this or
    /// [`Self::release_idle_buffers`]. The next upload or readback allocates
    /// its own again. One a deferred submission still uses is not
    /// among the kept, and is kept or freed when that submission's fence
    /// retires.
    pub fn release_upload_buffers(&mut self) {
        self.reap_reads();
        self.release_staged();
    }

    /// [`Self::release_upload_buffers`], but for the buffer kept for the next
    /// readback, which stays until it has been unused for ten seconds: for a
    /// caller with nothing to draw for now, whose pictures may be exported all
    /// the same, seconds apart.
    ///
    /// Returns how long until calling this again could free it, and `None`
    /// where there is nothing left to free. Nothing else frees it while the
    /// caller submits nothing, so one that goes on doing nothing calls this
    /// again after that time, and after each upload or readback made since,
    /// whatever the last answer was. The ten seconds are counted from the first
    /// submission that finished, or the first call of this, after the last
    /// readback of its size. While a read is pending
    /// ([`Self::pending_reads`]) its buffer is not kept yet, and the answer is
    /// ten seconds at most and never `None`. Never waits.
    #[must_use = "call this again after that long, or the readback buffer stays"]
    pub fn release_idle_buffers(&mut self) -> Option<std::time::Duration> {
        self.release_idle_buffers_by(std::time::Instant::now())
    }

    /// [`Self::release_idle_buffers`], called at `now`.
    pub(crate) fn release_idle_buffers_by(
        &mut self,
        now: std::time::Instant,
    ) -> Option<std::time::Duration> {
        self.reap_reads();
        for old in self.staged.drain() {
            self.destroy_staged(old);
        }
        let (old, left) = self.readback.rest(now);
        if let Some(old) = old {
            self.destroy_staged(old);
        }
        self.release_emptied_blocks();
        // Its buffer is kept once it is over, and is then to be freed too.
        if self.reads.is_empty() {
            return left;
        }
        left.or(Some(crate::staged::READBACK_TIME))
    }

    /// Destroys every kept upload buffer, and the readback one, and gives back
    /// the blocks kept with nothing in them.
    pub(crate) fn release_staged(&mut self) {
        for old in self.staged.drain() {
            self.destroy_staged(old);
        }
        if let Some(old) = self.readback.drain() {
            self.destroy_staged(old);
        }
        self.release_emptied_blocks();
    }

    pub(crate) fn destroy_staged(&mut self, staged: StagedBuffer) {
        let _ = self.free(staged.allocation, staged.location);
        // SAFETY: no submission is using it; see `release`.
        unsafe { self.raw_device().destroy_buffer(staged.buffer, None) };
    }
}

/// Which of the context's kept multisample and stencil buffers a pass
/// renders through.
///
/// Held by the pass's [`Recorded`], since the GPU may be writing them until
/// the submission that takes it has finished.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct PassBuffers {
    pub(crate) color: Option<crate::kept::Use>,
    pub(crate) stencil: Option<crate::kept::Use>,
}

pub(crate) struct StagedBuffer {
    pub(crate) buffer: vk::Buffer,
    pub(crate) allocation: Allocation,
    /// The size it was made at, which is what it is kept and found again by.
    pub(crate) capacity: u64,
    /// What it was last handed out for; of no account for a readback's.
    pub(crate) what: For,
    /// What its memory was asked for as, and is given back as.
    pub(crate) location: MemoryLocation,
}

/// Every use an upload buffer is put to, so that one kept from any of them
/// serves the next of its size.
pub(crate) const STAGED_USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::VERTEX_BUFFER.as_raw()
        | vk::BufferUsageFlags::INDEX_BUFFER.as_raw()
        | vk::BufferUsageFlags::UNIFORM_BUFFER.as_raw()
        | vk::BufferUsageFlags::TRANSFER_SRC.as_raw(),
);

/// Where a pass's clip space lands in the target.
///
/// Without a viewport of its own a pass covers the target exactly, which is
/// what every pass wants whose geometry was recorded against the target it
/// renders into. A layer that narrowed its target after recording carries one,
/// and it keeps the extent the geometry was recorded against so that clip
/// space still maps to the same device pixels -- the offset slides those
/// pixels so the wanted sub-rectangle lands on the smaller target, which crops
/// rather than scales.
///
/// The offset is normally negative, which Vulkan allows: `viewportBoundsRange`
/// is at least [-2 * maxViewportDimension, 2 * maxViewportDimension - 1], and
/// an offset here never exceeds the size of the recorded space.
fn pass_viewport(pass: PassDescriptor, extent: Extent2D) -> vk::Viewport {
    let (offset, size) = match pass.viewport {
        Some(v) => (v.offset, v.extent),
        None => ([0.0, 0.0], extent),
    };
    vk::Viewport {
        x: offset[0],
        y: offset[1],
        width: size.width as f32,
        height: size.height as f32,
        min_depth: 0.0,
        max_depth: 1.0,
    }
}

/// A view of a multisample color image, to attach.
fn color_view(
    device: &ash::Device,
    image: vk::Image,
    format: PixelFormat,
) -> ash::prelude::VkResult<vk::ImageView> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk_format(format))
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        );
    // SAFETY: an image of this device's, in this format, bound to memory.
    unsafe { device.create_image_view(&info, None) }
}

/// An image of `format` over `buffer`'s memory, where that is large enough
/// for one and of a type it takes. `None`, with nothing made, where it is not
/// or the driver refuses.
fn alias_color(
    device: &ash::Device,
    buffer: &crate::kept::ColorBuffer,
    key: &crate::kept::ColorKey,
    format: PixelFormat,
) -> Option<(vk::Image, vk::ImageView)> {
    if buffer.texture.format().bytes_per_pixel() != format.bytes_per_pixel() {
        return None;
    }
    let (memory, offset) = buffer.texture.shared_memory()?;
    let info = crate::resource::multisample_info(key.extent, format, key.samples);
    // SAFETY: a description checked by the caller, of a format the device
    // draws to at this count.
    let image = unsafe { device.create_image(&info, None) }.ok()?;
    // SAFETY: both images are this device's and alive.
    let (has, needs) = unsafe {
        (
            device.get_image_memory_requirements(buffer.texture.raw_image()),
            device.get_image_memory_requirements(image),
        )
    };
    // The memory was chosen from the types the first image takes, so one that
    // takes the same takes it.
    let fits = needs.size <= has.size
        && offset % needs.alignment == 0
        && needs.memory_type_bits == has.memory_type_bits;
    // SAFETY: the memory is at least the first image's requirement from
    // `offset` on, is tied to no image, and outlives this one, which is
    // destroyed before it (`destroy_pass_buffers`).
    let bound = fits && unsafe { device.bind_image_memory(image, memory, offset) }.is_ok();
    let view = bound
        .then(|| color_view(device, image, format).ok())
        .flatten();
    if view.is_none() {
        // SAFETY: made above and used by nothing.
        unsafe { device.destroy_image(image, None) };
    }
    Some((image, view?))
}

fn build_render_pass(device: &ash::Device, key: RenderPassKey) -> Result<vk::RenderPass> {
    // Clearing makes prior contents irrelevant, so the attachment can declare
    // UNDEFINED and skip a transition. Loading must declare the layout the
    // image is actually in, and the caller transitions it there first.
    let (load_op, initial_layout) = if key.clears {
        (vk::AttachmentLoadOp::CLEAR, vk::ImageLayout::UNDEFINED)
    } else {
        (
            vk::AttachmentLoadOp::LOAD,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        )
    };
    let color = vk::AttachmentDescription::default()
        .format(key.format)
        .samples(sample_flags(key.samples))
        .load_op(load_op)
        // Multisample contents are consumed by the resolve and never read
        // again, so storing them would cost bandwidth for nothing. On a tiler
        // that is the difference between the multisample buffer staying in
        // tile memory and being written out to main memory.
        .store_op(if key.samples > 1 {
            vk::AttachmentStoreOp::DONT_CARE
        } else {
            vk::AttachmentStoreOp::STORE
        })
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(initial_layout)
        .final_layout(final_layout(key, false));

    // The resolve target is the texture the caller reads. Its prior contents
    // are irrelevant because the resolve overwrites every pixel the pass
    // touched.
    let resolve = vk::AttachmentDescription::default()
        .format(key.format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::DONT_CARE)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(final_layout(key, true));

    // Cleared at pass start and discarded at the end. No pass reads what
    // another left here: a clip stack that outlives a pass -- which one does
    // when a backdrop filter cuts the pass under it -- is rebuilt by drawing
    // the narrowings again, not by carrying the buffer across. So on a tiler
    // discarding keeps it in tile memory, and the clear is what every pass
    // starts from.
    let stencil = key.stencil.map(|format| {
        vk::AttachmentDescription::default()
            .format(format)
            .samples(sample_flags(key.samples))
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::DONT_CARE)
            .stencil_load_op(vk::AttachmentLoadOp::CLEAR)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
    });

    let mut attachments: Vec<vk::AttachmentDescription> = if key.samples > 1 {
        vec![color, resolve]
    } else {
        vec![color]
    };
    // Last, so the color and resolve attachments keep the indices they had and
    // the framebuffer built alongside this needs no reordering.
    let stencil_index = attachments.len() as u32;
    if let Some(stencil) = stencil {
        attachments.push(stencil);
    }

    let color_refs = [vk::AttachmentReference::default()
        .attachment(0)
        .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
    let resolve_refs = [vk::AttachmentReference::default()
        .attachment(1)
        .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
    let stencil_ref = vk::AttachmentReference::default()
        .attachment(stencil_index)
        .layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);

    let mut subpass = vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color_refs);
    if key.samples > 1 {
        subpass = subpass.resolve_attachments(&resolve_refs);
    }
    if key.stencil.is_some() {
        subpass = subpass.depth_stencil_attachment(&stencil_ref);
    }
    let subpasses = [subpass];
    // The attachment's layout transition happens as part of beginning the pass,
    // and nothing orders it against work outside the pass unless this says so.
    // Waiting on a semaphore does not: a wait with a destination stage of
    // color-attachment output orders the *draws* after it, while the transition
    // is free to run before the wait completes.
    //
    // That is not theoretical. A swapchain image is acquired, the acquire
    // signals a semaphore, the render waits on it -- and the render pass could
    // still transition the image while the presentation engine was reading it.
    // Synchronization validation reports it as a write-after-read hazard
    // against `vkAcquireNextImageKHR`, and no picture on this driver ever
    // showed it.
    //
    // Both directions, because a pass both begins and ends with a transition:
    // the first waits for prior color output before transitioning in, the
    // second makes this pass's writes visible before whatever reads the target
    // next, which is presentation or a later pass sampling it.
    // The first also makes the writes of every pass submitted before this one
    // available, not only waits for them: the frames in flight share one
    // multisample buffer and one stencil buffer of a size (`crate::kept`), so
    // this pass's clear of them is a write after the last pass's, and a write
    // after a write needs the first made available, where a write after a
    // read needs only the wait.
    //
    // Every stage that touches an attachment here, not only the color one. A
    // stencil attachment is transitioned and then cleared by its load
    // operation, and those are two writes that need ordering exactly as much
    // as the color ones do -- reported as a write-after-write against the
    // pass's own layout transition when they are left out.
    let attachment_stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
    let attachment_writes = vk::AccessFlags::COLOR_ATTACHMENT_WRITE
        | vk::AccessFlags::COLOR_ATTACHMENT_READ
        | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
        | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ;
    let dependencies = [
        vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .dst_subpass(0)
            .src_stage_mask(attachment_stages)
            .dst_stage_mask(attachment_stages)
            .src_access_mask(
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
            )
            .dst_access_mask(attachment_writes),
        vk::SubpassDependency::default()
            .src_subpass(0)
            .dst_subpass(vk::SUBPASS_EXTERNAL)
            .src_stage_mask(attachment_stages)
            .dst_stage_mask(vk::PipelineStageFlags::FRAGMENT_SHADER)
            .src_access_mask(
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
            )
            .dst_access_mask(vk::AccessFlags::SHADER_READ),
    ];
    let info = vk::RenderPassCreateInfo::default()
        .attachments(&attachments)
        .subpasses(&subpasses)
        .dependencies(&dependencies);

    unsafe { device.create_render_pass(&info, None) }
        .map_err(|e| backend_err("create_render_pass", e))
}

/// The layout an attachment is left in.
///
/// A multisampled pass writes into the multisample attachment and resolves into
/// the target, so it is the resolve attachment the caller reads and the resolve
/// attachment that has to be ready to present. The multisample one is discarded
/// either way.
fn final_layout(key: RenderPassKey, is_resolve: bool) -> vk::ImageLayout {
    let read_by_the_caller = is_resolve || key.samples == 1;
    if key.presents && read_by_the_caller {
        vk::ImageLayout::PRESENT_SRC_KHR
    } else {
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    }
}

pub(crate) fn sample_flags(count: u32) -> vk::SampleCountFlags {
    match count {
        2 => vk::SampleCountFlags::TYPE_2,
        4 => vk::SampleCountFlags::TYPE_4,
        8 => vk::SampleCountFlags::TYPE_8,
        16 => vk::SampleCountFlags::TYPE_16,
        _ => vk::SampleCountFlags::TYPE_1,
    }
}

fn build_pipeline_layout(
    device: &ash::Device,
    descriptor_layout: vk::DescriptorSetLayout,
    material_layout: vk::DescriptorSetLayout,
) -> Result<vk::PipelineLayout> {
    // Two sets: the first carries the texture an image paint samples, the
    // second the paint itself. One layout serves every pipeline, since they
    // all declare the same two -- which is also why a solid fill still binds a
    // texture it never reads.
    //
    // Separate sets rather than two bindings in one, because the texture set
    // includes a placeholder owned by the context and outliving any single
    // submission, while the paint's buffer is built per submission.
    let set_layouts = [descriptor_layout, material_layout];
    let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
    unsafe { device.create_pipeline_layout(&info, None) }
        .map_err(|e| backend_err("create_pipeline_layout", e))
}

fn build_pipeline(
    device: &ash::Device,
    cache: vk::PipelineCache,
    key: PipelineKey,
    render_pass: vk::RenderPass,
    layout: vk::PipelineLayout,
    fragment: Option<&[u32]>,
    blends: bool,
) -> Result<vk::Pipeline> {
    // The vertex stage is always this renderer's own: a runtime effect
    // replaces what a fragment does with a paint, not how geometry reaches
    // clip space, and letting it replace the latter would mean every effect
    // restating a convention it has no reason to know.
    //
    // It comes from a module holding `vs_main` alone, not from the variant's,
    // which also declares the fragment stage's view of the paint at the same
    // binding. With both in one module, the GC7000UL's driver reads the vertex
    // stage's view as zeros, and every runtime effect was handed the position
    // (0, 0) (#440).
    let create = |code: &[u32]| {
        let info = vk::ShaderModuleCreateInfo::default().code(code);
        unsafe { device.create_shader_module(&info, None) }
            .map_err(|e| backend_err("create_shader_module", e))
    };
    let vs_module = create(emblema_shaders::SOLID_VS_SPV)?;
    // With no fragment stage, the null handle, which may be destroyed.
    let fs_module = match fragment.map_or(Ok(vk::ShaderModule::null()), create) {
        Ok(module) => module,
        Err(e) => {
            unsafe { device.destroy_shader_module(vs_module, None) };
            return Err(e);
        }
    };

    let vs_name = c"vs_main";
    let fs_name = c"fs_main";
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vs_module)
            .name(vs_name),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fs_module)
            .name(fs_name),
    ];
    let stages = match fragment {
        Some(_) => &stages[..],
        None => &stages[..1],
    };

    let bindings = [vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(std::mem::size_of::<emblema_hal::Vertex>() as u32)
        .input_rate(vk::VertexInputRate::VERTEX)];
    // Offsets from the type rather than from arithmetic over the field widths.
    // Two backends describe this one struct to two APIs, and a description that
    // is wrong the same way in both is the failure nothing here would catch --
    // the pixels are compared against the other backend. Neither of them gets
    // to restate the layout.
    let attributes = [
        vk::VertexInputAttributeDescription::default()
            .location(0)
            .binding(0)
            .format(vk::Format::R32G32B32_SFLOAT)
            .offset(std::mem::offset_of!(emblema_hal::Vertex, position) as u32),
        vk::VertexInputAttributeDescription::default()
            .location(1)
            .binding(0)
            .format(vk::Format::R32G32_SFLOAT)
            .offset(std::mem::offset_of!(emblema_hal::Vertex, uv) as u32),
        vk::VertexInputAttributeDescription::default()
            .location(2)
            .binding(0)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .offset(std::mem::offset_of!(emblema_hal::Vertex, color) as u32),
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&bindings)
        .vertex_attribute_descriptions(&attributes);

    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        // No culling: 2D geometry arrives in whatever winding tessellation
        // produced, and discarding half of it by winding would drop triangles
        // that are perfectly visible.
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .polygon_mode(vk::PolygonMode::FILL)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(sample_flags(key.samples));

    // Factors come from the shared table rather than being restated here, so
    // the two backends cannot disagree about what a mode means. Color arrives
    // premultiplied from the shader, which is what that table assumes: source-
    // over is ONE rather than SRC_ALPHA, since using SRC_ALPHA against an
    // already-scaled source applies alpha twice and darkens every translucent
    // edge.
    // A clip draw contributes shape, not color. Masking every channel rather
    // than relying on a blend mode that happens to discard the source keeps the
    // clip geometry from touching the target even where blending is exotic.
    let attachment = vk::PipelineColorBlendAttachmentState::default().color_write_mask(
        if key.role.writes_color() {
            vk::ColorComponentFlags::RGBA
        } else {
            vk::ColorComponentFlags::empty()
        },
    );
    let factors = match key.onto_opaque {
        true => key.blend.factors_on_opaque(),
        false => key.blend.factors(),
    };
    let blend_attachments = [match factors {
        _ if key.blend.is_plain_write() || !blends => {
            // Writing the source outright needs no blend unit at all, which is
            // worth switching off rather than expressing as ONE and ZERO.
            attachment.blend_enable(false)
        }
        Some(factors) => {
            let src = vk_blend_factor(factors.src);
            let dst = vk_blend_factor(factors.dst);
            attachment
                .blend_enable(true)
                .src_color_blend_factor(src)
                .dst_color_blend_factor(dst)
                .color_blend_op(vk::BlendOp::ADD)
                // The same factors for alpha as for color: with premultiplied
                // color the alpha channel is not a special case, and giving it
                // different factors is what breaks compositing a layer onto
                // something else.
                .src_alpha_blend_factor(src)
                .dst_alpha_blend_factor(dst)
                .alpha_blend_op(vk::BlendOp::ADD)
        }
        // An advanced mode names the whole equation in the blend op, so the
        // factors are ignored by the hardware entirely. They are still left at
        // ONE and ZERO rather than whatever the defaults happen to be, so a
        // driver that reads them cannot produce something arbitrary.
        None => attachment
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ZERO)
            .color_blend_op(vk_advanced_blend_op(key.blend))
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ZERO)
            .alpha_blend_op(vk_advanced_blend_op(key.blend)),
    }];
    let mut blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);

    // Both sides arrive premultiplied, and saying so is what makes the hardware
    // divide the alpha back out before evaluating the blend function; claiming
    // otherwise renders every translucent advanced blend at the wrong strength.
    // UNCORRELATED is the overlap model the compositing specification defines,
    // so it is what the reference formula in the HAL agrees with.
    let mut advanced = vk::PipelineColorBlendAdvancedStateCreateInfoEXT::default()
        .src_premultiplied(true)
        .dst_premultiplied(true)
        .blend_overlap(vk::BlendOverlapEXT::UNCORRELATED);
    if factors.is_none() {
        blend = blend.push_next(&mut advanced);
    }

    // The stencil operations differ per role and are baked in; the value they
    // compare against is the clip depth, which is dynamic so that nesting
    // deeper costs a state change rather than another pipeline.
    let stencil_op = vk::StencilOpState::default()
        .compare_op(vk::CompareOp::EQUAL)
        .fail_op(vk::StencilOp::KEEP)
        .depth_fail_op(vk::StencilOp::KEEP)
        .pass_op(match key.role {
            ClipRole::Content => vk::StencilOp::KEEP,
            // Clamping rather than wrapping: at the top of the range a wrap
            // lands back on zero and admits everything the clip excluded, where
            // a clamp merely fails to narrow further. Neither is correct, and
            // depth is checked against the limit before recording, so this is
            // the safer of two states that should not arise.
            ClipRole::Narrow => vk::StencilOp::INCREMENT_AND_CLAMP,
            ClipRole::Widen => vk::StencilOp::DECREMENT_AND_CLAMP,
        })
        .compare_mask(0xff)
        .write_mask(if key.role.writes_stencil() { 0xff } else { 0 });
    let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
        .stencil_test_enable(key.stencil.is_some())
        .front(stencil_op)
        .back(stencil_op);

    let dynamic_states = [
        vk::DynamicState::VIEWPORT,
        vk::DynamicState::SCISSOR,
        vk::DynamicState::STENCIL_REFERENCE,
    ];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&raster)
        .multisample_state(&multisample)
        .depth_stencil_state(&depth_stencil)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .render_pass(render_pass)
        .subpass(0);

    let created = unsafe { device.create_graphics_pipelines(cache, &[info], None) };

    // The shader modules are only needed during creation.
    unsafe {
        device.destroy_shader_module(vs_module, None);
        device.destroy_shader_module(fs_module, None);
    }

    match created {
        Ok(pipelines) => Ok(pipelines[0]),
        Err((_, e)) => Err(backend_err("create_graphics_pipelines", e)),
    }
}

/// What every draw in one pass shares.
struct PassRecording<'a> {
    device: &'a ash::Device,
    cmd: vk::CommandBuffer,
    layout: vk::PipelineLayout,
    /// The whole render area, which is also what an unclipped draw scissors to.
    area: vk::Rect2D,
    /// Where the pass puts a draw with no place of its own.
    viewport: vk::Viewport,
    bindings: &'a crate::sampling::Bindings,
    materials: &'a crate::materials::Materials,
}

/// What has already been recorded, so each piece is set only where it changes.
///
/// Draws stay in submission order, and consecutive draws sharing a pipeline or
/// a clip are the common case rather than the exception.
struct RecordedState {
    pipeline: Option<vk::Pipeline>,
    descriptor_set: Option<vk::DescriptorSet>,
    scissor: vk::Rect2D,
    /// The corner of the viewport, whose extent is the pass's throughout.
    offset: [f32; 2],
    /// `None` until the first draw sets it, since a pass begins with the
    /// reference undefined rather than at any particular value.
    stencil_reference: Option<u32>,
}

impl RecordedState {
    /// The state a pass begins in, having just set its viewport, and the
    /// scissor to the whole render area.
    fn at_pass_start(area: vk::Rect2D, viewport: vk::Viewport) -> Self {
        Self {
            pipeline: None,
            descriptor_set: None,
            scissor: area,
            offset: [viewport.x, viewport.y],
            stencil_reference: None,
        }
    }
}

/// Record the per-draw state and the draw itself.
///
/// Shared between the waiting and deferred submission paths, which differ only
/// in how they resolve a pipeline. Keeping this in one place is what stops the
/// two from drifting: a scissor set in one and not the other would clip
/// correctly right up until a caller started presenting its frames.
///
/// # Safety
///
/// `cmd` must be recording, inside a render pass compatible with `pipeline`,
/// with the vertex and index buffers the draw's indices address already bound.
unsafe fn record_draw(
    pass: &PassRecording,
    draw: &emblema_hal::BatchDraw,
    index: usize,
    pipeline: vk::Pipeline,
    state: &mut RecordedState,
) {
    let PassRecording {
        device,
        cmd,
        layout,
        area,
        viewport,
        bindings,
        materials,
    } = *pass;
    unsafe {
        if state.pipeline != Some(pipeline) {
            device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
            state.pipeline = Some(pipeline);
            // Set again after every bind, not only when its value changes.
            // Vulkan keeps dynamic state across a bind, but on Vivante's
            // driver (GC7000UL) a reference of zero set for an unclipped
            // draw's pipeline (`ClipRole::Content`) and then skipped for the
            // clip's narrowing pipeline, bound next with the same zero, left
            // the clip admitting nothing (#432). Setting it again after the
            // bind fixed that. One command per bind.
            state.stencil_reference = None;
        }

        // Vulkan's framebuffer origin is the top-left corner, which is the
        // convention `Scissor` is already stated in, so this is a widening
        // rather than a transformation. Clamping to the render area is not
        // optional: a scissor reaching outside it is invalid, and a clip
        // computed against a target the caller resized is exactly how that
        // happens.
        let wanted = match draw.clip {
            Some(clip) => {
                let clip = clip.clamped_to(emblema_hal::Extent2D::new(
                    area.extent.width,
                    area.extent.height,
                ));
                vk::Rect2D {
                    offset: vk::Offset2D {
                        x: clip.x as i32,
                        y: clip.y as i32,
                    },
                    extent: vk::Extent2D {
                        width: clip.width,
                        height: clip.height,
                    },
                }
            }
            None => area,
        };
        if state.scissor != wanted {
            device.cmd_set_scissor(cmd, 0, &[wanted]);
            state.scissor = wanted;
        }

        let [x, y] = match draw.offset {
            Some(offset) => offset.map(|at| at as f32),
            None => [viewport.x, viewport.y],
        };
        if state.offset != [x, y] {
            device.cmd_set_viewport(cmd, 0, &[vk::Viewport { x, y, ..viewport }]);
            state.offset = [x, y];
        }

        // Bound for every draw, not only the ones that sample: the shader
        // declares the texture whatever the paint is, and a descriptor a
        // pipeline statically uses must be bound even where the branch reading
        // it is unreachable. A draw that samples nothing gets a placeholder.
        let set = bindings.set_for(draw);
        if state.descriptor_set != Some(set) {
            device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                layout,
                0,
                &[set],
                &[],
            );
            state.descriptor_set = Some(set);
        }

        // The clip depth is dynamic state, so nesting deeper is a state change
        // rather than another pipeline. It is set even for a pass with no
        // stencil attachment, where it is ignored -- writing it unconditionally
        // is cheaper than deciding, and leaves no path where a pipeline that
        // does test the stencil runs against a reference nobody set.
        let reference = draw.stencil.reference;
        if state.stencil_reference != Some(reference) {
            device.cmd_set_stencil_reference(cmd, vk::StencilFaceFlags::FRONT_AND_BACK, reference);
            state.stencil_reference = Some(reference);
        }

        // One set for the whole batch, rebound per draw with a different
        // offset into it. The set itself never changes, but a dynamic offset
        // travels with the binding call, so this is a rebind rather than a
        // separate command -- and cheaper than the descriptor update per draw
        // that a non-dynamic binding would need.
        device.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::GRAPHICS,
            layout,
            1,
            &[materials.set()],
            &materials.offsets(index),
        );
        device.cmd_draw_indexed(cmd, draw.index_count, 1, draw.first_index, 0, 0);
    }
}

/// Translate an advanced blend mode to the blend op that names its equation.
///
/// Every arm is a mode the extension defines with the same formula as the
/// compositing specification, which is what lets the conformance tests check
/// the hardware against the reference in the HAL. Panicking on a Porter-Duff
/// mode is right: callers reach this only through the `None` arm of `factors`,
/// so arriving here with one means the two classifications have diverged, and
/// guessing an op would turn that into a wrong picture instead of a crash.
fn vk_advanced_blend_op(mode: emblema_hal::BlendMode) -> vk::BlendOp {
    use emblema_hal::BlendMode;
    match mode {
        BlendMode::Multiply => vk::BlendOp::MULTIPLY_EXT,
        BlendMode::Overlay => vk::BlendOp::OVERLAY_EXT,
        BlendMode::Darken => vk::BlendOp::DARKEN_EXT,
        BlendMode::Lighten => vk::BlendOp::LIGHTEN_EXT,
        BlendMode::ColorDodge => vk::BlendOp::COLORDODGE_EXT,
        BlendMode::ColorBurn => vk::BlendOp::COLORBURN_EXT,
        BlendMode::HardLight => vk::BlendOp::HARDLIGHT_EXT,
        BlendMode::SoftLight => vk::BlendOp::SOFTLIGHT_EXT,
        BlendMode::Difference => vk::BlendOp::DIFFERENCE_EXT,
        BlendMode::Exclusion => vk::BlendOp::EXCLUSION_EXT,
        // The non-separable four. Named HSL by the extension for the attributes
        // they exchange, which is the same thing the compositing specification
        // calls hue, saturation, color and luminosity.
        BlendMode::Hue => vk::BlendOp::HSL_HUE_EXT,
        BlendMode::Saturation => vk::BlendOp::HSL_SATURATION_EXT,
        BlendMode::Color => vk::BlendOp::HSL_COLOR_EXT,
        BlendMode::Luminosity => vk::BlendOp::HSL_LUMINOSITY_EXT,
        other => unreachable!("{other} is not an advanced blend mode"),
    }
}

/// Translate a portable blend factor.
fn vk_blend_factor(factor: emblema_hal::BlendFactor) -> vk::BlendFactor {
    use emblema_hal::BlendFactor;
    match factor {
        BlendFactor::Zero => vk::BlendFactor::ZERO,
        BlendFactor::One => vk::BlendFactor::ONE,
        BlendFactor::SrcAlpha => vk::BlendFactor::SRC_ALPHA,
        BlendFactor::OneMinusSrcAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        BlendFactor::DstAlpha => vk::BlendFactor::DST_ALPHA,
        BlendFactor::OneMinusDstAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        BlendFactor::DstColor => vk::BlendFactor::DST_COLOR,
        BlendFactor::OneMinusSrcColor => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
    }
}

/// Reinterpret a slice of plain data as bytes.
pub(crate) fn cast_bytes<T>(slice: &[T]) -> &[u8] {
    // SAFETY: T is a plain-data type here ([f32; 2], [f32; 4] or u32), every
    // byte of it is initialized, and the returned slice borrows the same memory
    // for a shorter-or-equal lifetime.
    unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pipeline that blends with what is under it holds its own mode: with
    /// none it would draw the same, and run every mode for each pixel.
    #[test]
    fn a_blending_pipeline_holds_its_own_mode() {
        for &mode in BlendMode::ALL {
            for samples_destination in [false, true] {
                let shader = ShaderVariant {
                    reads_destination: true,
                    ..ShaderVariant::ONE_COLOR
                };
                let key = PipelineKey {
                    format: vk::Format::R8G8B8A8_UNORM,
                    blend: BlendMode::Src,
                    onto_opaque: false,
                    samples: 1,
                    stencil: None,
                    program: None,
                    role: ClipRole::Content,
                    shader,
                    shader_blend: Some(mode),
                    two_stops: false,
                };
                let words = built_in_words(key, false, samples_destination).expect("a stage");
                let variant = solid_variant(shader, samples_destination);
                assert_eq!(
                    words,
                    variant.spirv_with(Some(mode.code() as u32), false),
                    "{mode}"
                );
                assert!(!words.contains(&emblema_shaders::NO_MODE), "{mode}");
            }
        }
    }

    /// A pipeline for gradients of two stops holds nothing for more: given
    /// none it would draw the same, and run that for each pixel.
    #[test]
    fn a_pipeline_for_two_stops_holds_no_more() {
        for places_dither in [false, true] {
            let shader = ShaderVariant {
                material: MaterialVariant::Gradient,
                places_dither,
                ..ShaderVariant::CORE
            };
            for two_stops in [false, true] {
                let key = PipelineKey {
                    format: vk::Format::R8G8B8A8_UNORM,
                    blend: BlendMode::SrcOver,
                    onto_opaque: false,
                    samples: 1,
                    stencil: None,
                    program: None,
                    role: ClipRole::Content,
                    shader,
                    shader_blend: None,
                    two_stops,
                };
                let words = built_in_words(key, false, false).expect("a stage");
                assert_eq!(words.contains(&emblema_shaders::ANY_STOPS), !two_stops);
            }
        }
    }

    /// A draw that writes color has its variant's stage. A mask has none, and
    /// under the workaround the core's: the one-color stage crashes the driver
    /// that needs it.
    #[test]
    fn a_mask_is_shaded_only_where_a_driver_needs_it() {
        let shape = ShaderVariant {
            material: MaterialVariant::Shape,
            ..ShaderVariant::CORE
        };
        for shades in [false, true] {
            for shader in [ShaderVariant::ONE_COLOR, shape] {
                let stage = built_in_stage(ClipRole::Content, shader, shades);
                assert_eq!(stage, Some(shader));
            }
            for role in [ClipRole::Narrow, ClipRole::Widen] {
                let key = shader_of(role, shape);
                assert_eq!(key, shader_of(role, ShaderVariant::CORE), "one for all");
                let stage = built_in_stage(role, key, shades);
                assert_eq!(stage, shades.then_some(ShaderVariant::CORE));
            }
        }
    }
}
