//! Building a pipeline on a thread of the caller's own.
//!
//! A draw whose pipeline has not been built builds it in the call, which is
//! as long as the driver's compiler takes: measured at 148 seconds for one
//! large fragment shader on a Raspberry Pi 5 (#481). A caller that cannot
//! stop for that asks first, with [`VulkanContext::gpu_has_pipeline`], takes
//! a [`PipelineJob`] for one that is missing, runs it on a thread of its
//! own, and gives what comes back to [`VulkanContext::gpu_keep_pipeline`].
//! From then on a draw finds it. Nothing here starts a thread.
//!
//! # What a job holds
//!
//! The shaders' modules, the program's layouts, the render pass and the
//! device, each shared with the context, so nothing the caller destroys
//! while a job runs is destroyed under it. What is left of them goes when
//! the job does.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use ash::vk;
use emblema_hal::{Error, Result};

use super::format::PixelFormat;
use super::pass::blends_alike;
use super::program::{AttachmentKey, KeyView, Parts, PassKey, PipelineKey, Program};
use super::state::{CompareFunction, DrawState, PolygonMode};
use crate::owner::DeviceOwner;
use crate::resource::backend_err;
use crate::VulkanContext;

/// A color attachment, as much of it as a pipeline is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorFormat {
    pub format: PixelFormat,
    /// The pass resolves it into a texture of the same format.
    pub resolved: bool,
}

impl ColorFormat {
    /// An attachment that is not resolved.
    pub const fn new(format: PixelFormat) -> Self {
        Self {
            format,
            resolved: false,
        }
    }
}

/// A kind of pass, as much of one as a pipeline is built for: what a
/// [`super::PassTarget`]'s attachments are made as, and not which they are,
/// their size, or what the pass loads, clears and stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PassFormats<'a> {
    /// In the order the pass attaches them.
    pub colors: &'a [ColorFormat],
    pub depth_stencil: Option<PixelFormat>,
    /// Of every color and depth and stencil attachment, as
    /// [`super::TextureDescriptor::sample_count`].
    pub sample_count: u32,
}

impl PassFormats<'_> {
    /// The key of a pass of this kind. What it does on the way in and out
    /// is as good as any other: a pipeline is drawn with in every pass
    /// whose class is the same.
    fn key(&self) -> PassKey {
        let of = |format: PixelFormat, samples, layout| AttachmentKey {
            format: format.vk(),
            samples,
            load: vk::AttachmentLoadOp::DONT_CARE,
            store: vk::AttachmentStoreOp::DONT_CARE,
            stencil_load: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store: vk::AttachmentStoreOp::DONT_CARE,
            initial: layout,
            last: layout,
        };
        let color = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        PassKey {
            colors: self
                .colors
                .iter()
                .map(|c| of(c.format, self.sample_count, color))
                .collect(),
            resolves: self
                .colors
                .iter()
                .map(|c| c.resolved.then(|| of(c.format, 1, color)))
                .collect(),
            depth_stencil: self.depth_stencil.map(|format| {
                of(
                    format,
                    self.sample_count,
                    vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                )
            }),
        }
    }
}

/// A render pass object, destroyed when the context and every job using it
/// have let go of it.
pub(crate) struct RenderPass {
    pub(crate) pass: vk::RenderPass,
    pub(crate) device: Weak<DeviceOwner>,
}

impl Drop for RenderPass {
    fn drop(&mut self) {
        // With no device left there is nothing to destroy it through.
        if let Some(owner) = self.device.upgrade() {
            // SAFETY: the context lets go with nothing in flight, and a
            // build once it is over.
            unsafe { owner.device.destroy_render_pass(self.pass, None) };
        }
    }
}

/// Everything a pipeline is built from but the render pass, held so that
/// it can be built on any thread.
pub(crate) struct Recipe {
    pub(crate) key: PipelineKey,
    parts: Arc<Parts>,
    samples: u32,
    has_depth_stencil: bool,
    robust: bool,
}

impl Recipe {
    /// Compile it. As long as the driver takes.
    pub(crate) fn build(
        &self,
        device: &ash::Device,
        render_pass: vk::RenderPass,
        cache: vk::PipelineCache,
    ) -> Result<vk::Pipeline> {
        let parts = &*self.parts;
        let state = &self.key.state;
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(parts.vertex.0.module)
                .name(&parts.vertex.1),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(parts.fragment.0.module)
                .name(&parts.fragment.1),
        ];
        let vertex_bindings: Vec<vk::VertexInputBindingDescription> = parts
            .layout
            .buffers
            .iter()
            .map(|b| {
                vk::VertexInputBindingDescription::default()
                    .binding(b.binding)
                    .stride(b.stride)
                    .input_rate(b.step.vk())
            })
            .collect();
        let vertex_attributes: Vec<vk::VertexInputAttributeDescription> = parts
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
            .rasterization_samples(vk::SampleCountFlags::from_raw(self.samples));
        // `Always` with no write is what "no depth test" is spelled as; the
        // test is then left off, which is the same picture and lets a driver
        // skip the depth buffer.
        let depth_test = state.depth_write || state.depth_compare != CompareFunction::Always;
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
            vk::DynamicState::STENCIL_COMPARE_MASK,
            vk::DynamicState::STENCIL_WRITE_MASK,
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
            .layout(parts.pipeline_layout)
            .render_pass(render_pass)
            .subpass(0);
        if self.has_depth_stencil {
            info = info.depth_stencil_state(&depth_stencil);
        }
        if self.robust {
            info = info.push_next(&mut robustness);
        }

        // SAFETY: every struct above outlives the call, the modules and the
        // layout are held by `parts`, and the caller holds the render pass
        // and the cache, which any number of threads may build through.
        let built = unsafe { device.create_graphics_pipelines(cache, &[info], None) };
        match built {
            Ok(pipelines) => Ok(pipelines[0]),
            Err((_, e)) => Err(backend_err("create_graphics_pipelines", e)),
        }
    }
}

/// One of a program's pipelines being built by a job, counted against the
/// most the program may have until the job, or what it built, is gone.
struct Place(Arc<Parts>);

impl Place {
    fn take(parts: &Arc<Parts>) -> Self {
        // A count and nothing else: no other memory is ordered by it.
        parts.building.fetch_add(1, Ordering::Relaxed);
        Self(parts.clone())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.building.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A pipeline to be built, on whichever thread [`Self::run`] is called.
///
/// Made by [`VulkanContext::gpu_pipeline_job`]. It can be sent to another
/// thread, and any number may run at once, those for one program among them.
///
/// # Destroying things while one runs
///
/// All of it is allowed, and none of it waits. The program and its shaders
/// can be destroyed, and the device lost and made again: what the job uses
/// stays until it is done, and [`VulkanContext::gpu_keep_pipeline`] then
/// turns the result away.
///
/// The context can be dropped too. Its memory and everything it drew with
/// go at once, and the Vulkan device and instance stay until the last job,
/// and the last [`BuiltPipeline`], are gone. Dropping that one destroys
/// them, on the thread that drops it.
///
/// # Ending the process
///
/// A build cannot be interrupted. A caller that must end while one runs
/// does not join the thread. Returning from `main` and calling
/// [`std::process::exit`] both run the C library's exit handlers, the
/// driver's among them, while the build is still using the driver, which may
/// then crash. Ending with `_exit`, which runs none, avoids that: drop the
/// context, flush what has to be written, and call it.
#[must_use = "a job does nothing until it is run"]
pub struct PipelineJob {
    // Dropped in this order: the device goes last.
    place: Place,
    recipe: Recipe,
    pass: Arc<RenderPass>,
    /// The context's cache when the job was made, so that what a run saved
    /// is not compiled again and what this compiles is saved; see
    /// `crate::compiled`.
    cache: Arc<crate::compiled::DriverCache>,
    owner: Arc<DeviceOwner>,
}

impl PipelineJob {
    /// Build it, which takes as long as the driver's compiler does.
    ///
    /// A failure is in what is returned, and
    /// [`VulkanContext::gpu_keep_pipeline`] gives it.
    pub fn run(self) -> BuiltPipeline {
        let Self {
            place,
            recipe,
            pass,
            cache,
            owner,
        } = self;
        let pipeline = recipe
            .build(&owner.device, pass.pass, cache.cache)
            .map(Some);
        // Before the device, and not kept by what was built.
        drop(cache);
        BuiltPipeline {
            pipeline,
            key: recipe.key,
            _place: place,
            owner,
        }
    }
}

impl std::fmt::Debug for PipelineJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipelineJob")
            .field("state", &self.recipe.key.state)
            .finish_non_exhaustive()
    }
}

/// What a [`PipelineJob`] built, or why it could not, for
/// [`VulkanContext::gpu_keep_pipeline`]. Dropped instead, it is destroyed.
#[must_use = "a pipeline is drawn with once the context has been given it"]
pub struct BuiltPipeline {
    /// `None` once the context has taken it.
    pipeline: Result<Option<vk::Pipeline>>,
    key: PipelineKey,
    _place: Place,
    /// Dropped last.
    owner: Arc<DeviceOwner>,
}

impl Drop for BuiltPipeline {
    fn drop(&mut self) {
        if let Ok(Some(pipeline)) = self.pipeline {
            // SAFETY: made by this device, and no draw has been given it.
            unsafe { self.owner.device.destroy_pipeline(pipeline, None) };
        }
    }
}

impl std::fmt::Debug for BuiltPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltPipeline")
            .field("failed", &self.pipeline.as_ref().err())
            .finish_non_exhaustive()
    }
}

impl VulkanContext {
    /// Whether `program` has a pipeline for `state` in a pass of this kind,
    /// so that a draw with them builds none. Builds nothing itself.
    ///
    /// The stencil masks in `state` make no difference, being a draw's own.
    /// A job under way is not a pipeline yet, and a caller that asks every
    /// frame remembers which it has started.
    pub fn gpu_has_pipeline(
        &self,
        program: &Program,
        state: &DrawState,
        pass: &PassFormats<'_>,
    ) -> Result<bool> {
        self.alive()?;
        self.owns(program)?;
        // A kind of pass nothing was built for has no number.
        Ok(self.gpu.known_class(&pass.key()).is_some_and(|class| {
            self.gpu.has_pipeline(&KeyView {
                program: program.id,
                class,
                state,
                colors: pass.colors.len(),
            })
        }))
    }

    /// The building of `program`'s pipeline for `state` in a pass of this
    /// kind, to be run on another thread; see [`PipelineJob`].
    ///
    /// Compiles nothing, and does not look whether the program has the
    /// pipeline or another job is building it; see
    /// [`Self::gpu_has_pipeline`]. Refused for a kind of pass the device
    /// cannot draw in, for a polygon mode or a blend for each attachment
    /// that it does not have, and where the program's pipelines and the jobs building more would come to over
    /// [`Limits::max_pipelines_per_program`](super::Limits). A draw is held
    /// to the same sum. What a draw is refused for besides, its stencil
    /// write masks among them, is no part of a pipeline and is not looked at.
    pub fn gpu_pipeline_job(
        &mut self,
        program: &Program,
        state: &DrawState,
        pass: &PassFormats<'_>,
    ) -> Result<PipelineJob> {
        self.alive()?;
        self.owns(program)?;
        self.check_formats(pass)?;
        self.check_blends(state, pass.colors.len())?;
        let pass_key = pass.key();
        let view = KeyView {
            program: program.id,
            class: self.gpu.class(&pass_key),
            state,
            colors: pass.colors.len(),
        };
        let recipe = self.gpu_recipe(
            program,
            view.to_key(),
            pass.sample_count,
            pass.depth_stencil.is_some(),
        )?;
        let pass = self.gpu_render_pass(&pass_key)?;
        let cache = self.driver_cache()?;
        Ok(PipelineJob {
            place: Place::take(&recipe.parts),
            recipe,
            pass,
            cache,
            owner: self.owner.clone(),
        })
    }

    /// Keep what a job built, for draws to find.
    ///
    /// `true` when the program has the pipeline from here on. That may be
    /// another one: where a draw or another job built the same first, that
    /// one stays and this is destroyed. `false` when the program was
    /// destroyed while the job ran, and this with it, which is not an error.
    ///
    /// The job's own error where it could not be built. A result from before
    /// the device was lost, or from another context, is destroyed and
    /// refused with [`Error::DeviceLost`], as a handle is.
    pub fn gpu_keep_pipeline(&mut self, mut built: BuiltPipeline) -> Result<bool> {
        if !Arc::ptr_eq(&built.owner, &self.owner) {
            return Err(Error::DeviceLost);
        }
        self.alive()?;
        // The job is done with its cache, which may be one a load replaced.
        self.settle_pipeline_caches();
        let Some(pipeline) = std::mem::replace(&mut built.pipeline, Ok(None))? else {
            return Ok(false);
        };
        let known = self.gpu.has_program(built.key.program);
        let again = self.gpu.has_pipeline(&built.key.view());
        if known && !again {
            self.gpu.keep_pipeline(built.key.clone(), pipeline);
        } else {
            // Put back, for `built` to destroy.
            built.pipeline = Ok(Some(pipeline));
        }
        Ok(known)
    }

    /// What is wrong with `pass` as a kind of pass, if anything.
    fn check_formats(&self, pass: &PassFormats<'_>) -> Result<()> {
        if pass.colors.is_empty() && pass.depth_stencil.is_none() {
            return Err(Error::Unsupported("a pass with nothing to draw into"));
        }
        let most = self.limits().max_color_attachments;
        if pass.colors.len() as u64 > u64::from(most) {
            return Err(Error::LimitExceeded {
                what: "color attachments",
                requested: pass.colors.len() as u64,
                limit: u64::from(most),
            });
        }
        // What a texture of this module can be made with.
        if !matches!(pass.sample_count, 1 | 4) {
            return Err(Error::Unsupported("a sample count other than 1 or 4"));
        }
        let attachable = |format: PixelFormat, usage| {
            pass.sample_count == 1
                || (self
                    .capabilities()
                    .sample_counts
                    .supports(pass.sample_count)
                    && self.attaches_with(format, usage, pass.sample_count))
        };
        for color in pass.colors {
            if color.format.is_depth_stencil()
                || !self.gpu_format_support(color.format).color_target
                || !attachable(color.format, vk::ImageUsageFlags::COLOR_ATTACHMENT)
            {
                return Err(Error::Unsupported(
                    "a color attachment of a format this device cannot draw into, or not with \
                     this many samples",
                ));
            }
            if color.resolved && pass.sample_count == 1 {
                return Err(Error::Unsupported(
                    "a resolve of an attachment that is not multisampled",
                ));
            }
        }
        if let Some(format) = pass.depth_stencil {
            if !format.is_depth_stencil()
                || !self.gpu_format_support(format).depth_stencil_target
                || !attachable(format, vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
            {
                return Err(Error::Unsupported(
                    "a depth and stencil attachment of a format this device has none of, or \
                     not with this many samples",
                ));
            }
        }
        Ok(())
    }

    /// Whether an image of `format` can be an attachment with this many
    /// samples: asked of the format, where the device's limits answer for
    /// the ones every device has.
    fn attaches_with(&self, format: PixelFormat, usage: vk::ImageUsageFlags, samples: u32) -> bool {
        // SAFETY: a query of the live instance and physical device.
        unsafe {
            self.raw_instance()
                .get_physical_device_image_format_properties(
                    self.raw_physical_device(),
                    format.vk(),
                    vk::ImageType::TYPE_2D,
                    vk::ImageTiling::OPTIMAL,
                    usage,
                    vk::ImageCreateFlags::empty(),
                )
        }
        .is_ok_and(|allowed| {
            allowed
                .sample_counts
                .contains(vk::SampleCountFlags::from_raw(samples))
        })
    }

    /// What is wrong with how `state` blends `colors` attachments, if
    /// anything.
    pub(crate) fn check_blends(&self, state: &DrawState, colors: usize) -> Result<()> {
        if !self.independent_blend && !blends_alike(&state.blend, colors) {
            return Err(Error::Unsupported(
                "color attachments that blend differently, one left without an entry \
                 being at the default; this device blends every one the same way",
            ));
        }
        Ok(())
    }

    /// What `key`'s pipeline is built from, or why it may not be.
    pub(crate) fn gpu_recipe(
        &self,
        program: &Program,
        key: PipelineKey,
        samples: u32,
        has_depth_stencil: bool,
    ) -> Result<Recipe> {
        if key.state.polygon_mode == PolygonMode::Line
            && !self.capabilities().gpu.fill_mode_non_solid
        {
            return Err(Error::Unsupported(
                "the line polygon mode; this device only fills",
            ));
        }
        // Held to a number for each program: what a caller varies per draw
        // that is not a draw's own to set makes a pipeline each time,
        // compiled and kept until the program goes.
        let most = self.gpu.most_pipelines();
        let held =
            self.gpu.kept_pipelines(key.program) + program.parts.building.load(Ordering::Relaxed);
        if held >= most {
            return Err(Error::LimitExceeded {
                what: "the pipelines kept for one program, one for each state and kind of \
                       pass it is drawn with",
                requested: held as u64 + 1,
                limit: most as u64,
            });
        }
        Ok(Recipe {
            key,
            parts: program.parts.clone(),
            samples,
            has_depth_stencil,
            robust: self.capabilities().gpu.pipeline_robustness,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a caller does with a job is send it to another thread and send
    /// back what it built.
    #[test]
    fn a_job_and_what_it_builds_can_be_sent() {
        fn send<T: Send + 'static>() {}
        send::<PipelineJob>();
        send::<BuiltPipeline>();
    }

    /// A build that fails comes back as its error, and gives up its place
    /// among the program's pipelines. No driver here fails one on demand,
    /// so the result is put in place of what the job built.
    #[test]
    fn a_failed_build_is_the_error_and_gives_up_its_place() {
        use crate::gpu::{ShaderStage, VertexLayout};
        let words = |bytes: &[u8]| -> Vec<u32> {
            bytes
                .chunks_exact(4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        };
        let Ok(mut ctx) = crate::Validated::new(crate::DevicePreference::Auto) else {
            eprintln!("skipping: no usable Vulkan device");
            return;
        };
        ctx.gpu_hold_programs_to(1);
        let vertex = words(include_bytes!("../../tests/gpu_shaders/flat.vert.spv"));
        let fragment = words(include_bytes!("../../tests/gpu_shaders/flat.frag.spv"));
        let vertex = ctx
            .gpu_create_shader(ShaderStage::Vertex, &vertex, "main")
            .expect("a vertex shader");
        let fragment = ctx
            .gpu_create_shader(ShaderStage::Fragment, &fragment, "main")
            .expect("a fragment shader");
        let layout = VertexLayout {
            buffers: Vec::new(),
            attributes: Vec::new(),
        };
        let program = ctx
            .gpu_create_program(&vertex, &fragment, layout, Vec::new())
            .expect("a program");
        let pass = PassFormats {
            colors: &[ColorFormat::new(PixelFormat::R8G8B8A8Unorm)],
            depth_stencil: None,
            sample_count: 1,
        };
        let state = DrawState::default();
        let job = ctx.gpu_pipeline_job(&program, &state, &pass).expect("one");
        // Not run: its program reads vertices this layout does not give.
        let failed = BuiltPipeline {
            pipeline: Err(Error::OutOfMemory { what: "a test" }),
            key: job.recipe.key.clone(),
            _place: Place::take(&program.parts),
            owner: job.owner.clone(),
        };
        drop(job);
        assert!(ctx.gpu_pipeline_job(&program, &state, &pass).is_err());
        assert!(matches!(
            ctx.gpu_keep_pipeline(failed),
            Err(Error::OutOfMemory { .. })
        ));
        assert!(!ctx.gpu_has_pipeline(&program, &state, &pass).unwrap());
        drop(ctx.gpu_pipeline_job(&program, &state, &pass).expect("room"));
        ctx.gpu_destroy_program(program);
        ctx.gpu_destroy_shader(vertex);
        ctx.gpu_destroy_shader(fragment);
    }
}
