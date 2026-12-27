//! What a device can actually do.
//!
//! Everything above the HAL branches on these values, never on backend
//! identity. A Mali GPU without `EGL_ANDROID_native_fence_sync` and a desktop
//! Vulkan driver without `VK_KHR_external_fence_fd` present the same problem,
//! and code that asks "is this GLES?" instead of "can this export a fence?"
//! gets both cases wrong.

use crate::format::FormatModifierSet;

/// A capability a context can be asked to do without.
///
/// One variant per [`Capabilities`] field it withholds, named for that field.
/// Exists so a test can obtain a context that lacks something the device has,
/// and so exercise a refusal on any machine rather than only on hardware that
/// happens to lack it. Several tests here could previously only run where the
/// capability was genuinely absent, and one of them said so: "on a machine where
/// both have it there is nothing here to check".
///
/// **Withholding only.** There is no way to grant a capability a device has not
/// got, and that is a soundness property rather than a matter of taste: a Vulkan
/// device is created without
/// `VkPhysicalDeviceBlendOperationAdvancedFeaturesEXT` when the capability is
/// false, so a granted flag would have pipelines built with advanced blend
/// operations against a device that never enabled the feature. See [`Withheld`],
/// whose name is the other half of saying this.
///
/// Deliberately not `#[non_exhaustive]`. Each backend maps this with an
/// exhaustive `match`, and since the backends are separate crates a wildcard arm
/// would let them drift apart -- one honoring a new variant and the other
/// silently ignoring it. The cost is that adding a variant is a breaking change
/// for anything downstream that matches on it, which is accepted because this is
/// test-support vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// [`Capabilities::advanced_blend`].
    AdvancedBlend,
    /// [`Capabilities::mixed_blend_factors`].
    MixedBlendFactors,
    /// [`Capabilities::float_render_targets`].
    FloatRenderTargets,
    /// [`Float32Support::render`], for both 32-bit float formats.
    Float32RenderTargets,
    /// [`Float32Support::blend`], for both 32-bit float formats.
    Float32Blend,
    /// [`Float32Support::filter`], for both 32-bit float formats.
    Float32Filter,
    /// [`GpuSupport::extended_dynamic_state`].
    ExtendedDynamicState,
    /// [`GpuSupport::extended_dynamic_state2`].
    ExtendedDynamicState2,
    /// [`GpuSupport::push_descriptor`].
    PushDescriptor,
    /// [`GpuSupport::fill_mode_non_solid`].
    FillModeNonSolid,
    /// [`GpuSupport::pipeline_robustness`].
    PipelineRobustness,
    /// [`GpuSupport::dynamic_rendering`].
    DynamicRendering,
    /// [`GpuSupport::subresource_load`].
    SubresourceLoad,
    /// [`DmaBufSupport::foreign_acquire`].
    ForeignAcquire,
    /// [`GpuSupport::max_sampler_anisotropy`].
    SamplerAnisotropy,
}

impl Capability {
    /// Every capability, for a backend or a test that walks them all.
    pub const ALL: [Capability; 15] = [
        Self::AdvancedBlend,
        Self::FloatRenderTargets,
        Self::Float32RenderTargets,
        Self::Float32Blend,
        Self::Float32Filter,
        Self::ExtendedDynamicState,
        Self::ExtendedDynamicState2,
        Self::PushDescriptor,
        Self::FillModeNonSolid,
        Self::PipelineRobustness,
        Self::DynamicRendering,
        Self::SubresourceLoad,
        Self::ForeignAcquire,
        Self::SamplerAnisotropy,
        Self::MixedBlendFactors,
    ];

    /// Which bit of a [`Withheld`] set stands for this one.
    const fn bit(self) -> u32 {
        match self {
            Self::AdvancedBlend => 1 << 0,
            Self::FloatRenderTargets => 1 << 1,
            Self::Float32RenderTargets => 1 << 2,
            Self::Float32Blend => 1 << 3,
            Self::Float32Filter => 1 << 4,
            Self::ExtendedDynamicState => 1 << 5,
            Self::ExtendedDynamicState2 => 1 << 6,
            Self::PushDescriptor => 1 << 7,
            Self::FillModeNonSolid => 1 << 8,
            Self::PipelineRobustness => 1 << 9,
            Self::DynamicRendering => 1 << 10,
            Self::SubresourceLoad => 1 << 11,
            Self::ForeignAcquire => 1 << 12,
            Self::SamplerAnisotropy => 1 << 13,
            Self::MixedBlendFactors => 1 << 14,
        }
    }
}

/// Capabilities a context is to be built without, as a bitmask.
///
/// A set rather than one capability because a test may want a device short of
/// two things at once, and a bitmask rather than a `Vec` because
/// `ContextConfig` is `Copy` and a heap field would take that away from a
/// published type. Hand-rolled over a `u32` like [`SampleCounts`] above, for the
/// same reason: this workspace has no bitflags dependency and does not need one.
///
/// The name is the type's only job beyond storage. Nothing here can grant a
/// capability, and a neutral name like `CapabilitySet` would invite someone to
/// add that direction; `Withheld` makes it unsayable. [`Self::apply_to`] can
/// clear a field and can do nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Withheld(u32);

impl Withheld {
    /// Withhold nothing, which is what every ordinary caller wants and what
    /// `Default` gives.
    pub const fn none() -> Self {
        Self(0)
    }

    /// Withhold exactly one.
    pub const fn of(capability: Capability) -> Self {
        Self(capability.bit())
    }

    /// The same set with one more withheld.
    pub const fn with(self, capability: Capability) -> Self {
        Self(self.0 | capability.bit())
    }

    /// Whether this set withholds `capability`.
    pub const fn contains(self, capability: Capability) -> bool {
        (self.0 & capability.bit()) != 0
    }

    /// Whether this set withholds nothing.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Clear every withheld capability from `capabilities`.
    ///
    /// Clearing only. A capability already false stays false, so applying this
    /// to a device that never had the thing is a no-op rather than a promotion --
    /// which is what makes the set safe to apply unconditionally at the end of
    /// detection.
    ///
    /// A backend that can express a withholding more honestly should do that
    /// *as well*: dropping the extension the capability is backed by means the
    /// probe reports false on its own merits and the device is genuinely built
    /// without it. This is what covers the fields backed by a format query
    /// rather than an extension, and it is the belt to that braces.
    pub fn apply_to(self, capabilities: &mut Capabilities) {
        for capability in Capability::ALL {
            if !self.contains(capability) {
                continue;
            }
            let float32 = [&mut capabilities.rgba32_float, &mut capabilities.r32_float];
            match capability {
                Capability::AdvancedBlend => capabilities.advanced_blend = false,
                Capability::MixedBlendFactors => capabilities.mixed_blend_factors = false,
                Capability::FloatRenderTargets => capabilities.float_render_targets = false,
                Capability::Float32RenderTargets => {
                    float32.into_iter().for_each(|f| f.render = false)
                }
                Capability::Float32Blend => float32.into_iter().for_each(|f| f.blend = false),
                Capability::Float32Filter => float32.into_iter().for_each(|f| f.filter = false),
                Capability::ExtendedDynamicState => {
                    capabilities.gpu.extended_dynamic_state = false;
                    // The second part is reported only with the first, so
                    // withholding the first withholds both.
                    capabilities.gpu.extended_dynamic_state2 = false;
                }
                Capability::ExtendedDynamicState2 => {
                    capabilities.gpu.extended_dynamic_state2 = false
                }
                Capability::PushDescriptor => capabilities.gpu.push_descriptor = false,
                Capability::FillModeNonSolid => capabilities.gpu.fill_mode_non_solid = false,
                Capability::PipelineRobustness => capabilities.gpu.pipeline_robustness = false,
                Capability::DynamicRendering => capabilities.gpu.dynamic_rendering = false,
                Capability::SubresourceLoad => capabilities.gpu.subresource_load = false,
                Capability::ForeignAcquire => capabilities.dma_buf.foreign_acquire = false,
                Capability::SamplerAnisotropy => capabilities.gpu.max_sampler_anisotropy = 0,
            }
        }
    }
}

impl From<Capability> for Withheld {
    fn from(capability: Capability) -> Self {
        Self::of(capability)
    }
}

/// What a device can do with one of the 32-bit float formats, past sampling
/// it texel by texel, which every device here can.
///
/// The three are separate questions with separate answers. Vulkan requires a
/// device to render to `R32G32B32A32_SFLOAT` and `R32_SFLOAT` and does not
/// require it to blend or filter them; GLES needs `EXT_color_buffer_float` to
/// render to them, `EXT_float_blend` to blend and `OES_texture_float_linear`
/// to filter. A device that can render and not blend is drawn into with
/// every draw written rather than blended, which is what a pass of data
/// wants ([`Capabilities::writes_without_blending`]); one that cannot filter
/// is sampled at the nearest texel whatever the paint's sampling asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Float32Support {
    /// Can be a render target, at every sample count the renderer draws at.
    pub render: bool,
    /// Can be blended into as a render target.
    pub blend: bool,
    /// Can be sampled with a linear filter.
    pub filter: bool,
}

impl Float32Support {
    /// Everything, for a device that has all three.
    pub const ALL: Self = Self {
        render: true,
        blend: true,
        filter: true,
    };
}

/// Supported MSAA sample counts, as a bitmask of powers of two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SampleCounts(u32);

impl SampleCounts {
    pub const fn from_mask(mask: u32) -> Self {
        Self(mask)
    }

    /// Whether `count` is supported. Non-power-of-two counts are never valid.
    pub const fn supports(self, count: u32) -> bool {
        count.is_power_of_two() && (self.0 & count) != 0
    }

    /// The highest supported count, or 1 when only single-sampled rendering
    /// is available.
    pub const fn max(self) -> u32 {
        if self.0 == 0 {
            1
        } else {
            // Highest set bit.
            1 << (u32::BITS - 1 - self.0.leading_zeros())
        }
    }
}

/// How a device can move images across process or device boundaries.
///
/// Both halves matter independently. A render-only GPU paired with a separate
/// display controller — the common ARM SoC topology — needs export on one
/// device and import on the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DmaBufSupport {
    /// Can import a dma-buf as a texture.
    pub import: bool,
    /// Can export one of its own images as a dma-buf.
    pub export: bool,
    /// Can allocate and import with an explicit format modifier.
    ///
    /// Without this, the only safe shared layout is linear, and scanout gives
    /// up whatever bandwidth a vendor tiled or compressed layout would have
    /// saved.
    pub modifiers: bool,
    /// An imported frame is acquired from the foreign queue, which is what
    /// the specification says keeps the contents another producer left in
    /// it.
    ///
    /// Without this an import still works, and its first transition starts
    /// from a layout that lets the driver discard the frame: none measured
    /// does, for linear and uncompressed buffers, and nothing promises it.
    pub foreign_acquire: bool,
}

impl DmaBufSupport {
    /// Whether this device can allocate its own scanout buffers.
    ///
    /// When false, the DRM presentation path must allocate through GBM and
    /// import instead. Both paths are supported; this is what picks between
    /// them.
    pub const fn can_allocate_scanout(self) -> bool {
        self.export && self.modifiers
    }
}

/// What a device offers a caller that builds its own pipelines and passes,
/// as a 3D API over this device does, rather than drawing through the 2D
/// renderer.
///
/// None of it is needed by the 2D renderer, which builds every pipeline it
/// uses and knows their state up front. Each field is a choice between two
/// paths for such a caller, not a refusal: without dynamic state a pipeline is
/// keyed by the state instead, and without push descriptors a set comes from
/// a pool. So a device with none of these is still usable, and every field is
/// false or 0 on GLES, which has no such caller. The numbers beside the flags
/// are the device's limits and its memory, for a caller sizing what it asks
/// for.
///
/// Non-exhaustive, so that what a device offers can grow in a minor
/// release, as [`Self::texture_arrays`] did. Outside this crate it is built
/// from [`Default::default`], everything unsupported, with the fields wanted
/// then set on the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct GpuSupport {
    /// `VK_EXT_extended_dynamic_state` is enabled with its feature: cull mode,
    /// front face, depth test, write and compare, stencil test and ops, and
    /// primitive topology can be set while recording.
    pub extended_dynamic_state: bool,
    /// `VK_EXT_extended_dynamic_state2` is enabled with its feature: depth
    /// bias enable, primitive restart and rasterizer discard as well. Reported
    /// only with [`Self::extended_dynamic_state`], so a caller has one ladder
    /// of fallbacks rather than four combinations.
    pub extended_dynamic_state2: bool,
    /// Dynamic rendering is enabled, from core 1.3 or its extension: a pass
    /// begins on image views, with no render pass or framebuffer objects.
    pub dynamic_rendering: bool,
    /// A pass can keep the contents of an attachment that is not its
    /// texture's base level and first slice.
    ///
    /// Every driver ought to, and one does not: Mesa's `pvr`, on a
    /// BeaglePlay's AXE-1-16M with Mesa 26.0.8, loads the base level's first
    /// slice into whichever level, cube face or array layer is attached.
    /// Clearing one, and drawing into one, are right there; only the load
    /// is wrong. False on that driver, so that such a pass is refused and
    /// not drawn over the wrong picture.
    pub subresource_load: bool,
    /// `VK_KHR_push_descriptor` is enabled: a draw's bindings can be written
    /// into the command buffer rather than allocated from a pool.
    pub push_descriptor: bool,
    /// A texture's layers can be sampled as one array, by a
    /// `sampler2DArray`: `flutter_gpu`'s `doesSupportTextureArrays`. True on
    /// every Vulkan device, where such a view is core.
    pub texture_arrays: bool,
    /// The `fillModeNonSolid` feature is enabled: lines and points as a
    /// polygon mode.
    pub fill_mode_non_solid: bool,
    /// `VK_EXT_pipeline_robustness` is enabled with its feature: a pipeline
    /// can ask for robust buffer access for itself alone.
    ///
    /// What a caller running shaders it did not write wants, rather than
    /// [`Self::robust_buffer_access`]: that one is the whole device's, so
    /// every 2D pipeline pays for it too, and on a Raspberry Pi 4's V3D the
    /// 2D renderer's shader-heavy frames ran 21 to 35 percent slower with it.
    pub pipeline_robustness: bool,
    /// The `robustBufferAccess` feature is enabled: a shader that reads a
    /// buffer out of its bounds gets a defined value rather than undefined
    /// behavior. Asked for when the context is made, not withheld, since it
    /// has a cost on some drivers and only a caller running shaders it did not
    /// write wants it.
    pub robust_buffer_access: bool,
    /// A memory type is lazily allocated: an attachment whose contents never
    /// leave its pass, such as depth or a multisampled color that is
    /// resolved, can be given memory a tiling GPU never backs.
    pub lazily_allocated_memory: bool,
    /// The alignment a uniform buffer range's offset must have, in bytes.
    pub min_uniform_buffer_offset_alignment: u32,
    /// The most anisotropy a sampler may ask for, as a whole number: the
    /// device's `maxSamplerAnisotropy` limit, rounded down, with the
    /// `samplerAnisotropy` feature enabled. 0 where the feature is not, as on
    /// GLES, and then a sampler is filtered without it.
    ///
    /// `flutter_gpu`'s `GpuContext.maxSamplerAnisotropy`, which is 1 for
    /// a device with none.
    pub max_sampler_anisotropy: u32,
    /// The size in bytes of the device's largest memory heap with
    /// `VK_MEMORY_HEAP_DEVICE_LOCAL_BIT`, as the driver reports it. 0 where
    /// it is not known, as on GLES.
    ///
    /// It is the heap's whole size, not what is free in it: what other
    /// processes and this one already use is not subtracted. On a device
    /// whose GPU shares the CPU's memory, as on most boards, the heap is the
    /// part of that memory the driver offers the GPU, often half of it or
    /// more: 1.92 GiB of an RK3566's 4 under PanVK, 1 of a BeaglePlay's 2,
    /// and 15.3 of an SA8155P's 16. A share of it is then a share of the
    /// whole machine's memory, not of a GPU's own.
    pub device_local_memory: u64,
}

/// Whether GPU completion can be handed to another component as a fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncSupport {
    /// Can export a `sync_file` fd from a fence, for use as `IN_FENCE_FD` on
    /// an atomic commit.
    pub export_sync_file: bool,
    /// Can import a `sync_file` fd and wait on it on the GPU timeline.
    pub import_sync_file: bool,
}

impl SyncSupport {
    /// Whether the frame loop can stay fully explicit on the DRM path.
    ///
    /// When false, the DRM target must wait on the CPU before committing.
    /// That is correct but slower, and on Tier-1 hardware it is a driver bug
    /// to chase rather than a state to settle into, so callers are expected
    /// to log it loudly.
    pub const fn supports_explicit_scanout(self) -> bool {
        self.export_sync_file
    }
}

/// Everything the layers above the HAL are allowed to branch on.
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    /// Maximum width or height of a 2D texture.
    pub max_texture_size: u32,
    /// Supported MSAA sample counts for render targets.
    pub sample_counts: SampleCounts,
    /// Cross-device image sharing.
    pub dma_buf: DmaBufSupport,
    /// Cross-component synchronization.
    pub sync: SyncSupport,
    /// Whether the advanced blend modes are available.
    ///
    /// Both kinds: the separable ones from `Multiply` through `Exclusion` and
    /// the four non-separable ones. What they share is the thing that matters
    /// here -- [`BlendMode::factors`] has no pair to return for any of them --
    /// and what this does not gate is Porter-Duff, `Plus` or `Modulate`, which
    /// are factors and available everywhere.
    ///
    /// They need a hardware extension and cannot be emulated with blend
    /// factors, so a device without it refuses [`BlendMode::is_advanced`] modes
    /// rather than substituting the nearest expressible one. Callers check this
    /// before using one; nothing branches on which backend is in play.
    ///
    /// [`BlendMode::factors`]: crate::BlendMode::factors
    ///
    /// [`BlendMode::is_advanced`]: crate::BlendMode::is_advanced
    pub advanced_blend: bool,
    /// Whether the blend unit is right for a mode whose two factors scale by
    /// different things ([`BlendFactors::mixed`](crate::BlendFactors::mixed)):
    /// `SrcATop`, `DstATop`, `Xor`, and `Multiply` over an opaque destination.
    ///
    /// Every device takes them, and a draw using one is not refused where this
    /// is false. It is false where the driver is known to draw them wrong
    /// ([`Workaround::AvoidMixedBlendFactors`](crate::workarounds::Workaround::AvoidMixedBlendFactors)).
    /// Give it to the canvas (`Canvas::with_mixed_blend_factors`), which then
    /// blends them in the shader.
    pub mixed_blend_factors: bool,
    /// Whether a floating-point color attachment can be rendered into.
    ///
    /// A color outside the sRGB primaries' triangle has a component outside
    /// zero to one, and `Rgba16Float` is the only format here that can hold
    /// one. Whether a device will let it be a target is a separate question
    /// from whether it will sample one: half-float is filterable in core ES
    /// 3.0 and renderable only with an extension, and plenty of shipping
    /// drivers have the first and not the second. Vulkan answers per format
    /// from its format properties.
    ///
    /// Distinct from [`Self::render_formats`], which is the scanout list keyed
    /// by DRM fourcc and is empty on GLES. A format with no fourcc is
    /// deliberately absent from that list, so it cannot answer this.
    pub float_render_targets: bool,
    /// What this device can do with [`PixelFormat::Rgba32Float`].
    ///
    /// [`PixelFormat::Rgba32Float`]: crate::PixelFormat::Rgba32Float
    pub rgba32_float: Float32Support,
    /// What this device can do with [`PixelFormat::R32Float`].
    ///
    /// [`PixelFormat::R32Float`]: crate::PixelFormat::R32Float
    pub r32_float: Float32Support,
    /// What a caller building its own pipelines and passes can use.
    pub gpu: GpuSupport,
    /// Formats and layouts this device can render into and export.
    ///
    /// One half of format negotiation; the presentation target supplies the
    /// other.
    pub render_formats: Vec<FormatModifierSet>,
    /// Human-readable device and driver identification, for report
    /// fingerprints and bug reports.
    pub device_name: String,
    pub driver_name: String,
    /// Whether rendering happens on the CPU rather than on a GPU.
    ///
    /// Not a performance hint. It marks the device properties that are
    /// consequences of having no graphics hardware rather than defects: a CPU
    /// rasterizer has no tiling to describe, so advertising only a linear
    /// layout is the correct answer for it and a sign of a missing modifier
    /// query on anything else. A test that cannot tell those apart has to
    /// choose between failing on software and not checking hardware, and both
    /// are worse than asking.
    ///
    /// Vulkan takes this from the device type, which is authoritative. GLES has
    /// no equivalent query and it is recognized from the renderer string, which
    /// is not; a software implementation this does not know the name of reports
    /// false, so treat a true as reliable and a false as merely unremarkable.
    pub software: bool,
}

impl Capabilities {
    /// Whether this device can drive a KMS plane directly, by either
    /// allocation strategy.
    ///
    /// Note this says nothing about sync: a device can be scanout-capable and
    /// still lack fence export, in which case the path works with a CPU wait.
    pub fn supports_scanout(&self) -> bool {
        self.dma_buf.can_allocate_scanout() || self.dma_buf.import
    }

    /// Whether every blend mode a batch uses is available on this device.
    ///
    /// Lives here rather than in each backend so the two refuse the same batch
    /// for the same reason: a Vulkan device without the advanced-blend
    /// extension and a GLES context without it are the same problem, and a
    /// check written twice is a check that eventually disagrees with itself.
    /// Refusing is deliberate — the alternative is substituting the nearest
    /// expressible mode, which produces a picture nobody can debug from.
    pub fn check_blend_modes(&self, batch: &crate::Batch) -> crate::Result<()> {
        // A draw that carries what is under it blends in the shader and asks
        // the blend unit for nothing it lacks.
        if !self.advanced_blend
            && batch.draws().iter().any(|draw| {
                draw.blend.needs_advanced_equation()
                    && draw.destination.is_none()
                    && !draw.onto_opaque
            })
        {
            return Err(crate::Error::Unsupported(
                "advanced blend modes; this device has no advanced-blend extension",
            ));
        }
        Ok(())
    }

    /// Whether this device can create the texture a descriptor asks for.
    ///
    /// Here rather than in each backend for the reason
    /// [`Self::check_blend_modes`] is: two backends refusing the same thing for
    /// the same reason, in one place, rather than a check written twice that
    /// eventually disagrees with itself. Without it the failure arrives as a
    /// framebuffer-incomplete number on one backend and a driver error on the
    /// other, neither of which names what was missing.
    pub fn check_texture(&self, desc: &crate::TextureDescriptor) -> crate::Result<()> {
        // First, so both backends say the same of a descriptor that is wrong
        // in this way and in another.
        if desc.extent.is_empty() {
            return Err(crate::Error::Unsupported("zero-sized texture"));
        }
        // No device has it, and here because what a driver does with it is
        // not an error: asking Vulkan for more levels than the size has is
        // outside what `vkCreateImage` must handle, and one driver aborts the
        // process inside it. GLES answers `GL_INVALID_OPERATION` and leaves a
        // texture with no storage. Zero is read as one by both backends.
        let complete = crate::mip_levels_for(desc.extent);
        if desc.mip_levels > complete {
            return Err(crate::Error::LimitExceeded {
                what: "texture mip levels",
                requested: u64::from(desc.mip_levels),
                limit: u64::from(complete),
            });
        }
        // The same kind of request: Vulkan allows an image of several samples
        // one level, and need not survive being asked for more.
        if desc.sample_count > 1 && desc.mip_levels > 1 {
            return Err(crate::Error::Unsupported(
                "mip levels for a multisampled texture",
            ));
        }
        // Refused for every device rather than for some, because this is not a
        // capability: the pipeline carries sRGB-encoded components, so a target
        // that applies the transfer on write applies it twice and the picture
        // comes back over a third too bright. See `PixelFormat::is_drawable`.
        //
        // Only a render target. Sampling one decodes, which is also not what an
        // encoded pipeline wants, but a caller may have data this is right for
        // and `Context::create_image` says which format a picture wants. Drawing
        // into one has no reading under which it is correct.
        if desc.usage.render_target && !desc.format.is_drawable() {
            return Err(crate::Error::Unsupported(
                "an sRGB render target; this pipeline already holds encoded \
                 color and the format would encode it a second time",
            ));
        }
        if desc.usage.render_target
            && desc.format == crate::PixelFormat::Rgba16Float
            && !self.float_render_targets
        {
            return Err(crate::Error::Unsupported(
                "a floating-point render target; this device can sample one but not draw into it",
            ));
        }
        if let Some(support) = self.float32(desc.format) {
            if desc.usage.render_target && !support.render {
                return Err(crate::Error::Unsupported(
                    "a 32-bit float render target; this device can sample one but not draw into it",
                ));
            }
            // A chain is filled by downsampling with a linear filter, and
            // nothing here wants one: a snapshot is drawn at its own size and
            // a texture of data is read texel by texel.
            if desc.mip_levels > 1 {
                return Err(crate::Error::Unsupported(
                    "mip levels for a 32-bit float image; it is data, read texel by texel",
                ));
            }
        }
        Ok(())
    }

    /// What this device can do with `format`, if it is one of the 32-bit
    /// float formats; `None` for every other format, which every device here
    /// renders to, blends and filters.
    pub fn float32(&self, format: crate::PixelFormat) -> Option<Float32Support> {
        match format {
            crate::PixelFormat::Rgba32Float => Some(self.rgba32_float),
            crate::PixelFormat::R32Float => Some(self.r32_float),
            _ => None,
        }
    }

    /// Whether draws into a target of `format` are written rather than
    /// blended: a 32-bit float target on a device that cannot blend it. Each
    /// draw then replaces what is under it, which is right for a pass of data
    /// and is said here, once, so the two backends agree on it.
    pub fn writes_without_blending(&self, format: crate::PixelFormat) -> bool {
        self.float32(format).is_some_and(|f| !f.blend)
    }

    /// Whether an image of `format` is sampled at the nearest texel whatever
    /// a paint asks: a 32-bit float image on a device that cannot filter it.
    pub fn samples_nearest(&self, format: crate::PixelFormat) -> bool {
        self.float32(format).is_some_and(|f| !f.filter)
    }

    /// Whether an extent fits within the device's texture limit.
    pub fn can_allocate(&self, extent: crate::format::Extent2D) -> bool {
        extent.width <= self.max_texture_size && extent.height <= self.max_texture_size
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Extent2D;

    /// Withholding clears the field it names and touches nothing else.
    ///
    /// Field by field rather than by comparing two whole structs, so a failure
    /// says which field moved. `Capabilities` holds a `Vec` and two `String`s and
    /// is not `PartialEq`, which is the other reason.
    #[test]
    fn withholding_clears_its_own_field_and_no_other() {
        let full = || Capabilities {
            max_texture_size: 8192,
            sample_counts: SampleCounts::from_mask(0b101),
            dma_buf: DmaBufSupport {
                import: true,
                export: true,
                modifiers: true,
                foreign_acquire: true,
            },
            sync: SyncSupport {
                export_sync_file: true,
                import_sync_file: true,
            },
            advanced_blend: true,
            mixed_blend_factors: true,
            float_render_targets: true,
            rgba32_float: Float32Support::ALL,
            r32_float: Float32Support::ALL,
            gpu: FULL_GPU,
            render_formats: Vec::new(),
            device_name: String::from("a device"),
            driver_name: String::from("a driver"),
            software: true,
        };

        let mut caps = full();
        Withheld::of(Capability::AdvancedBlend).apply_to(&mut caps);
        assert!(!caps.advanced_blend, "the named field is not cleared");
        assert!(caps.float_render_targets, "an unnamed field was cleared");
        assert_eq!(caps.max_texture_size, 8192);
        assert_eq!(caps.sample_counts, SampleCounts::from_mask(0b101));
        assert!(caps.dma_buf.import && caps.dma_buf.export && caps.dma_buf.modifiers);
        assert!(caps.sync.export_sync_file && caps.sync.import_sync_file);
        assert!(caps.software);

        let mut caps = full();
        Withheld::of(Capability::FloatRenderTargets).apply_to(&mut caps);
        assert!(!caps.float_render_targets);
        assert!(caps.advanced_blend, "an unnamed field was cleared");

        let mut caps = full();
        Withheld::of(Capability::AdvancedBlend)
            .with(Capability::FloatRenderTargets)
            .apply_to(&mut caps);
        assert!(!caps.advanced_blend && !caps.float_render_targets);
        assert_eq!(caps.max_texture_size, 8192, "a set of two reached further");

        // Each 32-bit float capability clears its own field in both formats,
        // and only that one.
        for (capability, cleared) in [
            (
                Capability::Float32RenderTargets,
                Float32Support {
                    render: false,
                    ..Float32Support::ALL
                },
            ),
            (
                Capability::Float32Blend,
                Float32Support {
                    blend: false,
                    ..Float32Support::ALL
                },
            ),
            (
                Capability::Float32Filter,
                Float32Support {
                    filter: false,
                    ..Float32Support::ALL
                },
            ),
        ] {
            let mut caps = full();
            Withheld::of(capability).apply_to(&mut caps);
            assert_eq!(caps.rgba32_float, cleared, "{capability:?}");
            assert_eq!(caps.r32_float, cleared, "{capability:?}");
            assert!(
                caps.advanced_blend && caps.float_render_targets,
                "{capability:?}"
            );
            assert_eq!(caps.gpu, FULL_GPU, "{capability:?}");
        }

        // Each of the GPU ones clears its own field; withholding the first
        // part of extended dynamic state clears the second with it, since the
        // second is reported only beside the first.
        for (capability, cleared) in [
            (
                Capability::ExtendedDynamicState,
                GpuSupport {
                    extended_dynamic_state: false,
                    extended_dynamic_state2: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::ExtendedDynamicState2,
                GpuSupport {
                    extended_dynamic_state2: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::PushDescriptor,
                GpuSupport {
                    push_descriptor: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::FillModeNonSolid,
                GpuSupport {
                    fill_mode_non_solid: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::PipelineRobustness,
                GpuSupport {
                    pipeline_robustness: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::DynamicRendering,
                GpuSupport {
                    dynamic_rendering: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::SubresourceLoad,
                GpuSupport {
                    subresource_load: false,
                    ..FULL_GPU
                },
            ),
            (
                Capability::SamplerAnisotropy,
                GpuSupport {
                    max_sampler_anisotropy: 0,
                    ..FULL_GPU
                },
            ),
        ] {
            let mut caps = full();
            Withheld::of(capability).apply_to(&mut caps);
            assert_eq!(caps.gpu, cleared, "{capability:?}");
            assert!(caps.advanced_blend && caps.float_render_targets);
            assert_eq!(caps.rgba32_float, Float32Support::ALL, "{capability:?}");
        }

        // The foreign acquire clears its own field of the dma-buf support,
        // and leaves import, export and modifiers as they were.
        let mut caps = full();
        Withheld::of(Capability::ForeignAcquire).apply_to(&mut caps);
        assert_eq!(
            caps.dma_buf,
            DmaBufSupport {
                foreign_acquire: false,
                ..full().dma_buf
            }
        );
        assert_eq!(caps.gpu, FULL_GPU);
        assert!(caps.advanced_blend && caps.float_render_targets);
    }

    /// A device with every GPU feature, for the test above.
    const FULL_GPU: GpuSupport = GpuSupport {
        extended_dynamic_state: true,
        extended_dynamic_state2: true,
        dynamic_rendering: true,
        subresource_load: true,
        push_descriptor: true,
        texture_arrays: true,
        fill_mode_non_solid: true,
        pipeline_robustness: true,
        robust_buffer_access: true,
        lazily_allocated_memory: true,
        min_uniform_buffer_offset_alignment: 256,
        max_sampler_anisotropy: 16,
        device_local_memory: 1 << 30,
    };

    /// What follows from a device that renders to the 32-bit float formats
    /// but cannot blend or filter them: draws into one are written, images
    /// of one are sampled at the nearest texel, and neither touches another
    /// format. A render target it cannot draw into, and a mip chain, are
    /// refused by name.
    #[test]
    fn a_float32_format_answers_for_what_the_device_can_do_with_it() {
        use crate::PixelFormat::{R32Float, Rgba16Float, Rgba32Float, Rgba8Unorm};
        let mut caps = Capabilities {
            rgba32_float: Float32Support {
                render: true,
                blend: false,
                filter: false,
            },
            r32_float: Float32Support::ALL,
            ..Capabilities::default()
        };
        assert!(caps.writes_without_blending(Rgba32Float));
        assert!(caps.samples_nearest(Rgba32Float));
        assert!(!caps.writes_without_blending(R32Float));
        assert!(!caps.samples_nearest(R32Float));
        for other in [Rgba8Unorm, Rgba16Float] {
            assert!(!caps.writes_without_blending(other) && !caps.samples_nearest(other));
            assert_eq!(caps.float32(other), None);
        }

        let extent = Extent2D::new(4, 4);
        assert!(caps
            .check_texture(&crate::TextureDescriptor::offscreen(extent, Rgba32Float))
            .is_ok());

        // A chain as long as the size has, and no longer, whichever axis is
        // the long one; a count of zero is one level.
        for (extent, complete) in [
            (Extent2D::new(1, 1), 1),
            (Extent2D::new(4, 4), 3),
            (Extent2D::new(1080, 1920), 11),
            (Extent2D::new(2048, 3), 12),
        ] {
            let mut desc = crate::TextureDescriptor::mipmapped(extent, Rgba8Unorm);
            assert_eq!(desc.mip_levels, complete);
            assert!(caps.check_texture(&desc).is_ok(), "{extent:?} complete");
            desc.mip_levels = 0;
            assert!(caps.check_texture(&desc).is_ok(), "{extent:?} zero");
            desc.mip_levels = complete + 1;
            match caps.check_texture(&desc) {
                Err(crate::Error::LimitExceeded {
                    requested, limit, ..
                }) => assert_eq!(
                    (requested, limit),
                    (u64::from(complete) + 1, u64::from(complete))
                ),
                other => panic!("{extent:?}: one level too many gave {other:?}"),
            }
            desc.mip_levels = u32::MAX;
            assert!(caps.check_texture(&desc).is_err(), "{extent:?} max");
        }

        // Several samples and several levels; either alone is allowed here.
        let mut both = crate::TextureDescriptor::mipmapped(Extent2D::new(16, 16), Rgba8Unorm);
        both.sample_count = 4;
        assert!(matches!(
            caps.check_texture(&both),
            Err(crate::Error::Unsupported(_))
        ));
        both.mip_levels = 1;
        assert!(caps.check_texture(&both).is_ok());

        // No size is refused as that, whatever else the descriptor asks.
        let mut empty = crate::TextureDescriptor::offscreen(Extent2D::new(0, 64), Rgba8Unorm);
        empty.mip_levels = 8;
        assert!(matches!(
            caps.check_texture(&empty),
            Err(crate::Error::Unsupported("zero-sized texture"))
        ));
        let mipmapped = crate::TextureDescriptor::mipmapped(extent, R32Float);
        assert!(
            caps.check_texture(&mipmapped).is_err(),
            "a float chain was allowed"
        );

        caps.rgba32_float.render = false;
        let target = crate::TextureDescriptor::offscreen(extent, Rgba32Float);
        assert!(
            caps.check_texture(&target).is_err(),
            "a float target was allowed"
        );
        let sampled = crate::TextureDescriptor::sampled(extent, Rgba32Float);
        assert!(
            caps.check_texture(&sampled).is_ok(),
            "sampling one was refused"
        );
    }

    /// It can clear and it can do nothing else.
    ///
    /// The whole soundness argument in one assertion: applied to a device that has
    /// nothing, every field is still false afterwards. A mechanism that could
    /// grant would have pipelines built with advanced blend operations against a
    /// Vulkan device created without the feature enabled, which is undefined
    /// behavior reachable from safe published API rather than a wrong picture.
    #[test]
    fn withholding_can_never_grant() {
        let mut caps = Capabilities::default();
        assert!(!caps.advanced_blend && !caps.float_render_targets);

        let mut all = Withheld::none();
        for capability in Capability::ALL {
            all = all.with(capability);
        }
        all.apply_to(&mut caps);
        assert_eq!(caps.rgba32_float, Float32Support::default());
        assert_eq!(caps.r32_float, Float32Support::default());
        assert!(!caps.dma_buf.foreign_acquire);

        assert!(
            !caps.advanced_blend && !caps.float_render_targets,
            "withholding a capability a device has not got turned it on"
        );
    }

    /// Withholding nothing is the identity, and withholding twice is withholding
    /// once.
    ///
    /// The first is what every ordinary caller gets from `Default`, so it has to
    /// be free of effect. The second is what lets a backend apply the set at the
    /// end of detection without knowing whether something earlier already took
    /// the capability away -- which both backends do, since dropping an extension
    /// makes the probe report false before this runs.
    #[test]
    fn withholding_nothing_changes_nothing_and_applying_twice_is_the_same() {
        let mut caps = Capabilities {
            advanced_blend: true,
            float_render_targets: true,
            ..Default::default()
        };
        Withheld::none().apply_to(&mut caps);
        assert!(caps.advanced_blend && caps.float_render_targets);
        assert!(Withheld::none().is_empty());
        assert!(!Withheld::of(Capability::AdvancedBlend).is_empty());

        let withheld = Withheld::of(Capability::AdvancedBlend);
        withheld.apply_to(&mut caps);
        let once = caps.advanced_blend;
        withheld.apply_to(&mut caps);
        assert_eq!(once, caps.advanced_blend, "a second application differed");
        assert!(caps.float_render_targets, "the other field followed along");
    }

    /// A set says what it holds and nothing more.
    #[test]
    fn a_set_reports_what_it_withholds() {
        let one = Withheld::of(Capability::AdvancedBlend);
        assert!(one.contains(Capability::AdvancedBlend));
        assert!(!one.contains(Capability::FloatRenderTargets));

        let both = one.with(Capability::FloatRenderTargets);
        assert!(both.contains(Capability::AdvancedBlend));
        assert!(both.contains(Capability::FloatRenderTargets));

        // The conversion the test-facing constructors lean on, so a caller can
        // pass one capability where a set is wanted.
        assert_eq!(Withheld::from(Capability::AdvancedBlend), one);
    }

    /// The advanced-blend refusal, which had no test while the texture refusal
    /// beside it did.
    ///
    /// Three cases rather than one, because a check that refuses is only
    /// correct if it also lets things through: a refusal that fired on every
    /// batch would pass a test asserting only that an advanced mode is refused,
    /// and this renderer draws almost nothing in an advanced mode.
    ///
    /// This is the whole of what a device lacking the extension gets. There is
    /// no second implementation to fall back to -- upstream has one, reached
    /// through framebuffer fetch, and the comment above says why substituting
    /// is refused instead. So a caller asking for `Multiply` on such a device
    /// gets this error and never a different picture.
    #[test]
    fn an_advanced_mode_is_refused_only_where_the_extension_is_missing() {
        const TRI: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];

        let batch = |blend| {
            let mut batch = crate::Batch::new();
            batch
                .push(&TRI, &[0, 1, 2], crate::Material::solid([1.0; 4]), blend)
                .expect("one triangle is within any batch's limits");
            batch
        };
        let advanced = batch(crate::BlendMode::Multiply);
        let ordinary = batch(crate::BlendMode::SrcOver);
        assert!(
            crate::BlendMode::Multiply.is_advanced() && !crate::BlendMode::SrcOver.is_advanced(),
            "the two modes chosen here have to sit on opposite sides of the \
             thing being checked, or this test checks nothing"
        );

        let without = Capabilities {
            advanced_blend: false,
            ..Default::default()
        };
        let with = Capabilities {
            advanced_blend: true,
            ..Default::default()
        };

        assert!(
            without.check_blend_modes(&advanced).is_err(),
            "an advanced mode was allowed on a device with no advanced-blend \
             extension, which reaches the driver as a mode it cannot express"
        );
        assert!(
            with.check_blend_modes(&advanced).is_ok(),
            "an advanced mode was refused on a device that has the extension"
        );
        assert!(
            without.check_blend_modes(&ordinary).is_ok(),
            "an ordinary mode was refused for want of an extension it does not \
             need -- the check is looking at the batch rather than at the mode"
        );
    }

    #[test]
    fn sample_counts_reject_non_powers_of_two() {
        let counts = SampleCounts::from_mask(1 | 2 | 4);
        assert!(counts.supports(1));
        assert!(counts.supports(4));
        assert!(!counts.supports(8));
        // 3 has bits in common with the mask but is not a valid count.
        assert!(!counts.supports(3));
    }

    #[test]
    fn sample_counts_report_max_and_degrade_to_single_sampled() {
        assert_eq!(SampleCounts::from_mask(1 | 2 | 4).max(), 4);
        assert_eq!(SampleCounts::default().max(), 1);
    }

    #[test]
    fn self_allocation_requires_both_export_and_modifiers() {
        let full = DmaBufSupport {
            import: true,
            export: true,
            modifiers: true,
            foreign_acquire: true,
        };
        assert!(full.can_allocate_scanout());

        // Export without modifier support cannot negotiate a scanout-capable
        // layout, so allocation has to go through GBM instead.
        let no_modifiers = DmaBufSupport {
            modifiers: false,
            ..full
        };
        assert!(!no_modifiers.can_allocate_scanout());
    }

    #[test]
    fn import_only_devices_still_support_scanout() {
        // The GBM-allocated path: cannot allocate its own scanout buffers but
        // can import ones GBM made.
        let caps = Capabilities {
            dma_buf: DmaBufSupport {
                import: true,
                export: false,
                modifiers: false,
                foreign_acquire: false,
            },
            ..Default::default()
        };
        assert!(!caps.dma_buf.can_allocate_scanout());
        assert!(caps.supports_scanout());
    }

    #[test]
    fn scanout_capability_is_independent_of_fence_export() {
        let caps = Capabilities {
            dma_buf: DmaBufSupport {
                import: true,
                export: true,
                modifiers: true,
                foreign_acquire: true,
            },
            sync: SyncSupport::default(),
            ..Default::default()
        };
        // Scanout works; it just cannot stay explicit, which is the caller's
        // cue to log the CPU-wait fallback rather than to disable the path.
        assert!(caps.supports_scanout());
        assert!(!caps.sync.supports_explicit_scanout());
    }

    #[test]
    fn allocation_limit_is_checked_on_both_axes() {
        let caps = Capabilities {
            max_texture_size: 4096,
            ..Default::default()
        };
        assert!(caps.can_allocate(Extent2D::new(4096, 4096)));
        assert!(!caps.can_allocate(Extent2D::new(4097, 16)));
        assert!(!caps.can_allocate(Extent2D::new(16, 4097)));
    }

    /// Sampling a half-float texture and drawing into one are separate
    /// permissions, and a device may offer the first without the second.
    #[test]
    fn a_float_target_is_refused_where_only_sampling_one_is_offered() {
        let mut caps = Capabilities {
            float_render_targets: false,
            ..Capabilities::default()
        };
        let extent = Extent2D::new(4, 4);

        let target = crate::TextureDescriptor::offscreen(extent, crate::PixelFormat::Rgba16Float);
        assert!(
            caps.check_texture(&target).is_err(),
            "a float attachment was allowed where the device offers none"
        );

        // Sampling one is a different request and is not refused, which is the
        // whole reason the two are separate: a gradient ramp wants exactly this
        // and would otherwise be unavailable on the same devices.
        let sampled = crate::TextureDescriptor::sampled(extent, crate::PixelFormat::Rgba16Float);
        assert!(caps.check_texture(&sampled).is_ok());

        // And an eight-bit target is never the question.
        let ordinary = crate::TextureDescriptor::offscreen(extent, crate::PixelFormat::Rgba8Unorm);
        assert!(caps.check_texture(&ordinary).is_ok());

        caps.float_render_targets = true;
        assert!(caps.check_texture(&target).is_ok());
    }
}
