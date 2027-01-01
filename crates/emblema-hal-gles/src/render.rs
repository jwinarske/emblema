//! Textures, programs, and replaying a batch as GL calls.
//!
//! This is where the batch-shaped HAL earns its keep. GL has one global state
//! machine, so the cost that matters is redundant state changes rather than
//! command encoding. Having the whole batch up front means blend state is set
//! only where it actually changes, and the geometry for every draw is uploaded
//! in one buffer rather than one per draw.

use crate::context::GlesContext;
use emblema_hal::{
    Batch, BlendMode, ClipRole, ClipState, Error, Extent2D, MaterialVariant, PassDescriptor,
    PixelFormat, Result, Scissor, ShaderVariant, TextureDescriptor,
};
use emblema_shaders::{SolidKinds, SolidVariant};
use glow::HasContext;
use std::collections::HashMap;

/// A color texture and, where it is one, the framebuffer that renders into it.
pub struct GlesTexture {
    pub(crate) texture: glow::Texture,
    /// Present only for a texture created as a render target.
    ///
    /// This backend attached one to every texture it made, which reads as
    /// harmless and is not: a framebuffer whose attachment the device cannot
    /// render into is incomplete, and creation fails. So a format that is
    /// perfectly good to sample -- half-float is filterable in core ES 3.0 --
    /// could not be created at all on a device without the extension that
    /// makes it renderable, for a target nothing was going to use.
    pub(crate) framebuffer: Option<glow::Framebuffer>,
    pub(crate) extent: Extent2D,
    pub(crate) format: PixelFormat,
    /// How many mip levels the storage was allocated with, the image included.
    pub(crate) mip_levels: u32,
}

impl GlesTexture {
    /// The framebuffer this texture is attached to.
    ///
    /// Exposed for a presentation target, which has to read from it to get the
    /// frame onto a window surface. Reading a texture through its own
    /// framebuffer is what this backend already does everywhere else.
    ///
    /// `None` for a texture that was not created as a render target, which has
    /// no framebuffer to read through.
    pub fn raw_framebuffer(&self) -> Option<glow::Framebuffer> {
        self.framebuffer
    }

    pub fn extent(&self) -> Extent2D {
        self.extent
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }
}

/// The name the translator gives the paint's uniform block.
///
/// Part of the contract with the shader build rather than an implementation
/// detail, in the same way the generated sampler name below it is: the block
/// is named after the struct it carries, and a snapshot test on the other side
/// pins the generated source this reads from.
const PAINT_BLOCK: &str = "Paint_block_0Fragment";

/// The same buffer, as the vertex stage reads it.
///
/// `solid.wgsl` gives the vertex stage a view of its own, `EffectMapping`, so
/// that none of the fragment stage's helpers are translated into it; the one
/// buffer is then two blocks to GLES, both pointed at [`PAINT_BINDING`]. The
/// vertex stage reads it for a runtime effect's mapping; see
/// `layout::RUNTIME_TO_LOCAL`.
const PAINT_BLOCK_VERTEX: &str = "EffectMapping_block_0Vertex";

/// The binding point the paint's block is assigned to.
///
/// Assigned here rather than declared in the shader because GLSL ES 3.00 has
/// no `layout(binding = )` for a uniform block; that arrived in 3.10, above
/// this backend's floor.
const PAINT_BINDING: u32 = 0;

/// The binding point a runtime effect's own block, the effect block, is
/// assigned to: binding 1 of the material set, as Vulkan has it.
const EFFECT_BINDING: u32 = 1;

/// The effect block's name, up to the index the translator numbers blocks
/// by: an effect whose struct is `Effect` declares it.
const EFFECT_BLOCK_PREFIX: &str = "Effect_block_";

/// Bytes one draw's paint occupies, before the padding alignment adds.
const MATERIAL_BYTES: usize = emblema_hal::MATERIAL_FLOATS * 4;

/// Which of the built-in shader's programs a draw needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct BuiltIn {
    variant: SolidVariant,
    /// The mode it blends by, for a draw it blends with what is under it
    /// (`BatchDraw::shader_blend`).
    shader_blend: Option<BlendMode>,
    /// Whether it draws gradients of two stops and no other
    /// (`BatchDraw::draws_two_stops`).
    two_stops: bool,
    /// Whether an advanced equation may blend it; see `with_advanced_blend`
    /// for why that is a second object rather than the only one.
    advanced: bool,
}

impl BuiltIn {
    /// Its fragment stage, holding the one mode it blends by where it blends
    /// in the shader.
    fn source(self) -> std::borrow::Cow<'static, str> {
        let mode = self.shader_blend.map(|mode| mode.code() as u32);
        self.variant.fragment_glsl_with(mode, self.two_stops)
    }
}

/// The built-in shader's programs and the vertex state they draw with.
pub(crate) struct SolidProgram {
    /// Each linked by the first draw that needs it.
    ///
    /// Per variant because linking the whole shader cost about five seconds on
    /// an RK3566's Mali-G52 with the shader cache empty, and the core variant
    /// about one.
    pub(crate) programs: HashMap<BuiltIn, glow::Program>,
    pub(crate) vao: glow::VertexArray,
    pub(crate) vertices: glow::Buffer,
    pub(crate) indices: glow::Buffer,
    /// One buffer holding every draw's paint, rebound to a different range per
    /// draw.
    ///
    /// The paint used to be set member by member, because the translator
    /// lowered a push constant to loose uniforms and GLES has no way to set a
    /// struct in one call. It is a uniform block now, which the other backend
    /// needed and this one is better off for: a material of any size is one
    /// upload and a range binding rather than a call per member per draw.
    pub(crate) paints: glow::Buffer,
    /// Distance between one draw's paint and the next, which the
    /// implementation's minimum offset alignment decides.
    pub(crate) paint_stride: usize,
    /// The implementation's minimum offset alignment, which each effect's
    /// floats in the effect block are placed at a multiple of.
    pub(crate) paint_alignment: usize,
}

impl GlesContext {
    /// Allocate a texture and a framebuffer that renders into it.
    pub fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<GlesTexture> {
        if desc.is_external() {
            return Err(Error::Unsupported("external image import"));
        }
        if desc.extent.is_empty() {
            return Err(Error::Unsupported("zero-sized texture"));
        }
        self.capabilities().check_texture(desc)?;
        if !self.capabilities().can_allocate(desc.extent) {
            return Err(Error::LimitExceeded {
                what: "texture dimension",
                requested: desc.extent.width.max(desc.extent.height) as u64,
                limit: self.capabilities().max_texture_size as u64,
            });
        }

        let nearest = self.capabilities().samples_nearest(desc.format);
        let gl = self.raw_gl();
        // SAFETY: a context is current on this thread for the context's life.
        unsafe {
            let texture = gl
                .create_texture()
                .map_err(|e| gl_err("create_texture", &e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let mip_levels = desc.mip_levels.max(1);
            gl.tex_storage_2d(
                glow::TEXTURE_2D,
                mip_levels as i32,
                internal_format(desc.format),
                desc.extent.width as i32,
                desc.extent.height as i32,
            );
            // The minification filter has to match the storage. Sized storage
            // with one level and a filter that expects mips leaves the texture
            // incomplete, which GL answers by sampling black -- not by
            // reporting an error -- so this is stated from the level count
            // rather than set to whichever value is wanted more often.
            // And a format the device cannot filter takes nearest: a linear
            // filter on one leaves the texture incomplete, which samples black.
            let filter = if nearest { glow::NEAREST } else { glow::LINEAR };
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                if mip_levels > 1 {
                    glow::LINEAR_MIPMAP_LINEAR as i32
                } else {
                    filter as i32
                },
            );
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
            // Clamped, to match the Vulkan sampler. GL defaults to repeating,
            // and the difference is invisible until something samples an edge:
            // a linear filter at the last texel then blends with the first one
            // from the opposite side, where clamping holds the edge. Tiling is
            // the shader's job, so a texture that wrapped here would tile twice
            // in repeat mode and bleed in the other two.
            for axis in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, axis, glow::CLAMP_TO_EDGE as i32);
            }

            // Only where the caller asked for a target. A framebuffer over a
            // texture the device cannot render into is incomplete, so building
            // one unasked turns a sampling-only texture into a creation
            // failure on exactly the devices where the distinction matters.
            let framebuffer = if desc.usage.render_target {
                let framebuffer = gl
                    .create_framebuffer()
                    .map_err(|e| gl_err("create_framebuffer", &e))?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );

                let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    let error = gl.get_error();
                    gl.delete_framebuffer(framebuffer);
                    gl.delete_texture(texture);
                    return Err(incomplete("texture", status, error, desc.extent, 1));
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                Some(framebuffer)
            } else {
                None
            };
            gl.bind_texture(glow::TEXTURE_2D, None);

            Ok(GlesTexture {
                mip_levels,
                texture,
                framebuffer,
                extent: desc.extent,
                format: desc.format,
            })
        }
    }

    pub fn destroy_texture(&mut self, texture: GlesTexture) {
        let gl = self.raw_gl();
        // SAFETY: the caller has given up the texture, and GL calls are
        // sequential on the one thread holding the context.
        unsafe {
            if let Some(framebuffer) = texture.framebuffer {
                gl.delete_framebuffer(framebuffer);
            }
            gl.delete_texture(texture.texture);
        }
    }

    /// Draw a batch into a target.
    pub fn submit_batch(
        &mut self,
        target: &mut GlesTexture,
        batch: &Batch,
        pass: PassDescriptor,
    ) -> Result<()> {
        self.submit_batch_textured(target, batch, pass, &[])
    }

    /// Draw a batch into a target, with a texture table its image paints index.
    pub fn submit_batch_textured(
        &mut self,
        target: &mut GlesTexture,
        batch: &Batch,
        pass: PassDescriptor,
        textures: &[&GlesTexture],
    ) -> Result<()> {
        // Checked before anything is bound, so a batch naming a slot nobody
        // supplied fails rather than reading whatever is on the unit.
        for slot in batch.texture_slots() {
            if slot as usize >= textures.len() {
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!(
                        "a draw samples texture slot {slot}, but only {} were supplied",
                        textures.len()
                    ),
                });
            }
        }
        // Alongside the slot check above and for the same reason: before
        // anything is bound. A clip stack deeper than the stencil can count to
        // is refused rather than saturating, which would draw content the
        // caller clipped away and look like nothing at all.
        batch.check_clip_depth()?;
        let placeholder = self.placeholder_texture()?;
        // Only made for a batch with a draw that asks for it: see
        // `Material::binds_nearest_sampler`.
        let nearest_sampler = if batch
            .draws()
            .iter()
            .any(|draw| draw.material.binds_nearest_sampler())
        {
            Some(self.nearest_sampler()?)
        } else {
            None
        };
        if !pass.samples.is_power_of_two() {
            return Err(Error::Unsupported("sample count is not a power of two"));
        }
        if !self.capabilities().sample_counts.supports(pass.samples) {
            return Err(Error::Unsupported("sample count not supported by device"));
        }
        if pass.is_multisampled() && pass.clear.is_none() {
            // Seeding the multisample buffer from the target would need a blit
            // from single-sample to multisample, which is not a legal blit.
            // Refusing matches the Vulkan backend, which cannot do it either,
            // so the restriction is a property of the technique rather than of
            // one backend.
            return Err(Error::Unsupported(
                "a multisampled pass must clear: give the pass a clear color, \
                 or draw it at one sample. Preserving would need a \
                 single-to-multisample copy, which is not a legal blit",
            ));
        }
        self.capabilities().check_blend_modes(batch)?;
        self.ensure_program()?;
        for draw in batch.draws() {
            if draw.material.program().is_none() {
                self.ensure_built_in(BuiltIn {
                    variant: solid_variant(draw.shader_variant(), self.keep_block_arrays_live),
                    shader_blend: draw.shader_blend(),
                    two_stops: draw.draws_two_stops() && !self.keep_block_arrays_live,
                    advanced: draw.unit_blend().needs_advanced_equation() && !draw.onto_opaque,
                })?;
            }
        }
        // Read before the context is borrowed for the draw loop below.
        let blend_barrier = self.blend_barrier();
        let keeps_arrays = self.keep_block_arrays_live;

        let extent = target.extent;
        // Rendering goes to a transient multisample framebuffer and is resolved
        // into the target afterwards, so the target stays single-sampled and
        // directly readable, exactly as on the Vulkan side.
        // A batch has to land somewhere, so a target without a framebuffer is a
        // caller error rather than something to work around: it asked for a
        // texture it could sample and is drawing into it. Before the
        // multisample target is made, which this way out would not free.
        let Some(target_fbo) = target.framebuffer else {
            return Err(Error::Unsupported(
                "drawing into a texture that was not created as a render target",
            ));
        };
        let multisample = if pass.is_multisampled() {
            Some(self.create_multisample_target(extent, target.format, pass.samples)?)
        } else {
            None
        };
        let render_fbo = multisample.as_ref().map_or(target_fbo, |ms| ms.framebuffer);

        let gl = self.raw_gl();
        // SAFETY: a context is current, and every object bound below was
        // created by this context.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(render_fbo));
            // Attached to whichever framebuffer is being drawn into, for the
            // duration of the pass only. The target's framebuffer outlives the
            // pass, so this is detached again at the end rather than left on it
            // -- a later pass that clips nothing should not be paying for a
            // stencil buffer it never reads.
            let stencil = if batch.uses_stencil() {
                match attach_stencil(gl, extent, pass.samples) {
                    Ok(renderbuffer) => Some(renderbuffer),
                    Err(e) => {
                        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                        if let Some(ms) = multisample {
                            ms.destroy(gl);
                        }
                        return Err(e);
                    }
                }
            } else {
                None
            };
            // Where clip space lands in the target. Without a viewport of its
            // own a pass covers the target exactly; a layer that narrowed its
            // target after recording keeps the extent its geometry was
            // recorded against and offsets it, which crops rather than scales.
            // GL takes the offset as `GLint`, so a negative one needs nothing
            // special.
            let (v_off, v_size) = match pass.viewport {
                Some(v) => (v.offset, v.extent),
                None => ([0.0, 0.0], extent),
            };
            gl.viewport(
                v_off[0] as i32,
                v_off[1] as i32,
                v_size.width as i32,
                v_size.height as i32,
            );
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::STENCIL_TEST);
            // Writing is enabled unconditionally before the clear, because a
            // stencil clear is masked the same way a draw is: with the mask at
            // zero the buffer keeps whatever the renderbuffer was allocated
            // with, and every clip then tests against garbage.
            gl.stencil_mask(0xff);
            gl.color_mask(true, true, true, true);

            // The stencil is cleared whether or not the color is, which is
            // what Vulkan's render pass does unconditionally and what this used
            // to do only alongside a color clear. A pass that does not clear
            // its color is one that continues a target -- what a backdrop
            // filter cuts -- and it may still build clips, on a renderbuffer
            // allocated for it a moment ago and holding whatever it holds. That
            // made the picture depend on the allocation: the same frame drew
            // differently between runs, and only on this backend.
            //
            // Clearing it where there is no stencil attachment is harmless and
            // keeps the two paths from differing in anything but the attachment
            // itself.
            gl.clear_stencil(0);
            let mut buffers = glow::STENCIL_BUFFER_BIT;
            if let Some(color) = pass.clear {
                gl.clear_color(color[0], color[1], color[2], color[3]);
                buffers |= glow::COLOR_BUFFER_BIT;
            }
            gl.clear(buffers);

            if batch.is_empty() {
                detach_stencil(gl, render_fbo, stencil);
                resolve_and_unbind(gl, &multisample, target, extent);
                if let Some(ms) = multisample {
                    ms.destroy(gl);
                }
                return Ok(());
            }

            let program = self.program().expect("ensured above");
            gl.bind_vertex_array(Some(program.vao));

            gl.bind_buffer(glow::ARRAY_BUFFER, Some(program.vertices));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                cast_bytes(batch.vertices()),
                glow::STREAM_DRAW,
            );
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(program.indices));
            gl.buffer_data_u8_slice(
                glow::ELEMENT_ARRAY_BUFFER,
                cast_bytes(batch.indices()),
                glow::STREAM_DRAW,
            );

            // Written into the padded layout directly, so the gaps the
            // implementation's alignment requires are zeros rather than
            // whatever the last batch left there.
            let target_format = target.format();
            // A 32-bit float target the device cannot blend is written instead,
            // as `Capabilities::writes_without_blending` says for both backends.
            let writes_only = self.capabilities().writes_without_blending(target_format);
            let mut paints = vec![0u8; batch.draw_count().max(1) * program.paint_stride];
            for (index, draw) in batch.draws().iter().enumerate() {
                let packed = draw.to_uniform_sampling(target_format, !writes_only, |slot| {
                    textures
                        .get(slot as usize)
                        .map(|texture| emblema_hal::SampledTexture {
                            extent: texture.extent(),
                            filtered: !self.capabilities().samples_nearest(texture.format()),
                        })
                });
                let at = index * program.paint_stride;
                paints[at..at + MATERIAL_BYTES].copy_from_slice(cast_bytes(&packed));
            }
            // The effect block after the paints, in the same buffer, which an
            // effect's draw binds a second range of. The paints end at a
            // multiple of the stride, so of the alignment.
            let effects = batch.effect_block(program.paint_alignment);
            let effects_at = paints.len();
            paints.extend_from_slice(&effects.bytes);
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(program.paints));
            gl.buffer_data_u8_slice(glow::UNIFORM_BUFFER, &paints, glow::STREAM_DRAW);

            // Position then texture coordinates, interleaved in one buffer.
            // The stride and every offset come from the shared vertex type
            // rather than from literals, so adding a member or widening one
            // cannot leave the two backends disagreeing about where anything
            // starts. A description wrong the same way in both is the failure
            // the cross-backend comparison cannot see.
            let stride = std::mem::size_of::<emblema_hal::Vertex>() as i32;
            let offset = |field| field as i32;
            gl.enable_vertex_attrib_array(0);
            let position = offset(std::mem::offset_of!(emblema_hal::Vertex, position));
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, position);
            gl.enable_vertex_attrib_array(1);
            let uv = offset(std::mem::offset_of!(emblema_hal::Vertex, uv));
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, uv);
            gl.enable_vertex_attrib_array(2);
            let color = offset(std::mem::offset_of!(emblema_hal::Vertex, color));
            gl.vertex_attrib_pointer_f32(2, 4, glow::FLOAT, false, stride, color);

            // Blend and scissor state are both global, so each is set only
            // where a draw actually needs a different one. Tracking them here
            // is the direct analog of binding a pipeline only on change.
            let mut current: Option<(BlendMode, bool)> = None;
            // `None` means the scissor test is off, which is how the pass
            // started and what an unclipped draw wants.
            let mut scissor: Option<Scissor> = None;
            let mut offset = v_off.map(|at| at as i32);
            // Which program is bound, tracked like the blend and the scissor:
            // a run of draws sharing one costs a single call, and switching is
            // the direct analog of binding a different pipeline.
            //
            // Unbound first, so the pass's first draw binds its program from
            // none, even when the last pass ended on the same one. On the
            // GC7000UL (driver 6.4.11.p4.1190909), without this, a `Multiply`
            // draw and then a `Multiply` draw in a layer at 0.3 opacity gave
            // alpha 112 where 255 is right, on every render after a context's
            // first (#427). Unbinding here, one call per pass, made every render
            // right; resetting the blend equation, factors or enable did not.
            // Relinking the programs did too, and linking leaves none bound,
            // which fits. Why the driver needs it is not known.
            gl.use_program(None);
            let mut bound_program: Option<(Option<u32>, BuiltIn)> = None;
            let mut stencil_state: Option<ClipState> = None;
            let mut bound_texture: Option<[Option<u32>; emblema_hal::MAX_EFFECT_TEXTURES]> = None;
            // Unknown at the start, so the first draw states it either way
            // rather than inheriting whatever a previous pass left bound.
            let mut bound_sampler: Option<bool> = None;
            for (index, draw) in batch.draws().iter().enumerate() {
                // The mode the blend unit applies. Where it can't blend, a draw
                // that reads its destination gives the whole result itself.
                let unit_blend = if writes_only {
                    BlendMode::Src
                } else {
                    draw.unit_blend()
                };
                let onto_opaque = draw.onto_opaque && !writes_only;
                let by_equation = unit_blend.needs_advanced_equation() && !onto_opaque;
                if current != Some((unit_blend, onto_opaque)) {
                    apply_blend(gl, unit_blend, onto_opaque);
                    current = Some((unit_blend, onto_opaque));
                }
                // Before every advanced draw, not only where two of them
                // overlap. An advanced equation reads the destination, so
                // everything already written to it has to have settled -- and
                // the pass's own clear is a write. Measured: without this, the
                // driver here returns the source unblended for every advanced
                // mode, on a pass whose only draw covers a freshly cleared
                // target and overlaps nothing at all.
                //
                // It costs nothing on a device with the coherent variant, where
                // there is no barrier to call, and nothing on a batch with no
                // advanced mode in it.
                if let Some(barrier) = blend_barrier {
                    if by_equation {
                        // SAFETY: a context is current, and the entry point
                        // was resolved for it.
                        barrier();
                    }
                }
                if stencil.is_some() && stencil_state != Some(draw.stencil) {
                    apply_stencil(gl, draw.stencil);
                    stencil_state = Some(draw.stencil);
                }
                // A clip covering the whole target is the same as none, and
                // saying so keeps a run of unclipped draws from toggling the
                // test on and off around them.
                let wanted = draw
                    .clip
                    .map(|clip| clip.clamped_to(extent))
                    .filter(|clip| !clip.covers(extent));
                if scissor != wanted {
                    match wanted {
                        Some(clip) => {
                            // No vertical conversion, despite GL numbering
                            // window rows upward from the bottom. The shader
                            // translator already negates Y for GLSL, which puts
                            // the image's top row at GL's y of zero -- the same
                            // cancellation that makes readback need no row
                            // flip. Converting here mirrors the clip for
                            // exactly the reason an added row flip mirrors the
                            // image.
                            gl.enable(glow::SCISSOR_TEST);
                            gl.scissor(
                                clip.x as i32,
                                clip.y as i32,
                                clip.width as i32,
                                clip.height as i32,
                            );
                        }
                        None => gl.disable(glow::SCISSOR_TEST),
                    }
                    scissor = wanted;
                }
                let wanted = match draw.offset {
                    Some(offset) => offset,
                    None => v_off.map(|at| at as i32),
                };
                if offset != wanted {
                    let (width, height) = (v_size.width as i32, v_size.height as i32);
                    gl.viewport(wanted[0], wanted[1], width, height);
                    offset = wanted;
                }
                // Bound for every draw, not only the ones that sample. A GLES
                // sampler left pointing at whatever unit a previous frame used
                // reads a texture that may since have been deleted, so the
                // placeholder is bound explicitly rather than by omission.
                let wanted = draw.texture_slots();
                if bound_texture != Some(wanted) {
                    // Every unit the layout has, not only the ones this draw
                    // reads. A unit left pointing at a previous frame's texture
                    // is a texture that may since have been deleted, and a
                    // program declaring more samplers than this draw named
                    // would read it.
                    for (index, slot) in wanted.iter().enumerate() {
                        let texture = match slot {
                            Some(slot) => textures[*slot as usize].texture,
                            None => placeholder,
                        };
                        gl.active_texture(glow::TEXTURE0 + index as u32);
                        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    }
                    gl.active_texture(glow::TEXTURE0);
                    bound_texture = Some(wanted);
                }
                // The nearest sampler over every unit the layout has, or none,
                // which leaves each texture reading through its own filter. A
                // draw that reads no texture takes what is bound.
                let wanted = draw.material.binds_nearest_sampler();
                let reads = draw.texture_slots().iter().any(Option::is_some);
                if reads && bound_sampler != Some(wanted) {
                    let sampler = if wanted { nearest_sampler } else { None };
                    for unit in 0..emblema_hal::MAX_EFFECT_TEXTURES as u32 {
                        gl.bind_sampler(unit, sampler);
                    }
                    bound_sampler = Some(wanted);
                }

                // Which program, which variant of the built-in one, and which
                // of its two forms. An advanced equation needs the qualified
                // form; everything else needs the plain one, which is not the
                // same picture on this driver.
                let built_in = BuiltIn {
                    variant: solid_variant(draw.shader_variant(), keeps_arrays),
                    shader_blend: draw.shader_blend(),
                    two_stops: draw.draws_two_stops() && !keeps_arrays,
                    advanced: by_equation,
                };
                let wanted = (draw.material.program(), built_in);
                if bound_program != Some(wanted) {
                    let object = match wanted.0 {
                        Some(id) => {
                            let pair = *self.runtime_programs.get(id as usize).ok_or(
                                Error::Unsupported(
                                    "a draw names a runtime program that was never registered",
                                ),
                            )?;
                            if by_equation {
                                // Reached only when the capability is on, which
                                // is what built the second form; submission
                                // refused the batch otherwise.
                                pair.1.ok_or(Error::Unsupported(
                                    "an advanced blend mode on a program with no blend-qualified form",
                                ))?
                            } else {
                                pair.0
                            }
                        }
                        None => *program.programs.get(&built_in).expect("ensured above"),
                    };
                    gl.use_program(Some(object));
                    bound_program = Some(wanted);
                }

                // One block for the whole batch, rebound to this draw's range.
                // The size is the material rather than the stride: the stride
                // includes padding the implementation required, and a range
                // reaching past the last material would run off the buffer.
                gl.bind_buffer_range(
                    glow::UNIFORM_BUFFER,
                    PAINT_BINDING,
                    Some(program.paints),
                    (index * program.paint_stride) as i32,
                    MATERIAL_BYTES as i32,
                );
                if draw.material.program().is_some() {
                    gl.bind_buffer_range(
                        glow::UNIFORM_BUFFER,
                        EFFECT_BINDING,
                        Some(program.paints),
                        (effects_at + effects.offsets[index]) as i32,
                        effects.range as i32,
                    );
                }
                gl.draw_elements(
                    glow::TRIANGLES,
                    draw.index_count as i32,
                    glow::UNSIGNED_INT,
                    // Byte offset into the index buffer, not an index count.
                    (draw.first_index * 4) as i32,
                );
            }

            gl.disable(glow::BLEND);
            // Both are global state that the next pass inherits, and a color
            // mask left off by a clip draw makes the following frame render
            // nothing at all.
            gl.disable(glow::STENCIL_TEST);
            gl.color_mask(true, true, true, true);
            gl.bind_vertex_array(None);
            // As global as the rest: a sampler left bound would override the
            // filter of whatever the next pass reads through that unit.
            if bound_sampler == Some(true) {
                for unit in 0..emblema_hal::MAX_EFFECT_TEXTURES as u32 {
                    gl.bind_sampler(unit, None);
                }
            }
            detach_stencil(gl, render_fbo, stencil);
            resolve_and_unbind(gl, &multisample, target, extent);
            if let Some(ms) = multisample {
                ms.destroy(gl);
            }

            let error = gl.get_error();
            if error != glow::NO_ERROR {
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!("draw produced GL error {error:#x}"),
                });
            }
        }
        Ok(())
    }

    /// Read a target back, tightly packed and top-row first.
    /// Fill a texture from host memory, tightly packed and top row first.
    ///
    /// Stated in the same layout as [`Self::read_texture`], so a round trip
    /// through the pair is the identity on both backends.
    ///
    /// No row flip, for the same reason readback needs none: the shader
    /// translator negates Y for GLSL, which puts the image's top row at GL's
    /// zero. Flipping here would mean uploaded pixels and rendered ones
    /// disagreed about which way up they were, and only one of the two would
    /// look wrong.
    pub fn write_texture(&mut self, texture: &mut GlesTexture, pixels: &[u8]) -> Result<()> {
        let extent = texture.extent;
        let size = (extent.area() * texture.format.bytes_per_pixel() as u64) as usize;
        if pixels.len() != size {
            return Err(Error::Backend {
                backend: "gles",
                detail: format!("texture wants {size} bytes, {} supplied", pixels.len()),
            });
        }
        self.write_texels(texture, [0, 0], extent, pixels)
    }

    /// [`Self::write_texture`] for a rectangle of the texture: `extent`
    /// texels with their top left at `origin`. The rest is left as it was.
    ///
    /// A rectangle with no area writes nothing, and one that reaches
    /// outside the texture is refused. Mip levels, where the texture has
    /// them, are all made again from the first.
    pub fn write_texture_region(
        &mut self,
        texture: &mut GlesTexture,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        let inside = origin[0]
            .checked_add(extent.width)
            .is_some_and(|right| right <= texture.extent.width)
            && origin[1]
                .checked_add(extent.height)
                .is_some_and(|bottom| bottom <= texture.extent.height);
        if !inside {
            return Err(Error::Backend {
                backend: "gles",
                detail: format!(
                    "a {}x{} write at ({}, {}) reaches outside a {}x{} texture",
                    extent.width,
                    extent.height,
                    origin[0],
                    origin[1],
                    texture.extent.width,
                    texture.extent.height
                ),
            });
        }
        let size = extent.area() * texture.format.bytes_per_pixel() as u64;
        if pixels.len() as u64 != size {
            return Err(Error::Backend {
                backend: "gles",
                detail: format!("the region wants {size} bytes, {} supplied", pixels.len()),
            });
        }
        if size == 0 {
            return Ok(());
        }
        self.write_texels(texture, origin, extent, pixels)
    }

    /// Copy `source`'s pixels into `target`, on the device.
    ///
    /// The two are the same size and format. Where `target` has mip levels
    /// they are all made from what was copied, as [`Self::write_texture`]
    /// makes them, so an image written without a chain can be given one
    /// without its pixels coming back to the host (#580). Only `source`'s
    /// first level is read.
    pub fn copy_texture(&mut self, source: &GlesTexture, target: &mut GlesTexture) -> Result<()> {
        if source.extent != target.extent || source.format != target.format {
            return Err(Error::Backend {
                backend: "gles",
                detail: format!(
                    "a copy from a {}x{} {:?} texture into a {}x{} {:?} one",
                    source.extent.width,
                    source.extent.height,
                    source.format,
                    target.extent.width,
                    target.extent.height,
                    target.format
                ),
            });
        }
        self.copy_at(source, target, [0, 0])
    }

    /// Copy all of `source` into `target` from its pixel `at` on, and keep the
    /// rest of it. The two are of one format, and `source` lies inside
    /// `target` there. As with [`Self::copy_texture`], the smaller levels of
    /// `target`, where it has any, are made again.
    pub fn copy_into(
        &mut self,
        source: &GlesTexture,
        target: &mut GlesTexture,
        at: [u32; 2],
    ) -> Result<()> {
        if !source.extent.fits_in(target.extent, at) || source.format != target.format {
            return Err(Error::Backend {
                backend: "gles",
                detail: format!(
                    "a copy from a {}x{} {:?} texture to {at:?} of a {}x{} {:?} one",
                    source.extent.width,
                    source.extent.height,
                    source.format,
                    target.extent.width,
                    target.extent.height,
                    target.format
                ),
            });
        }
        self.copy_at(source, target, at)
    }

    /// The copy itself, of what the callers above have checked.
    fn copy_at(
        &mut self,
        source: &GlesTexture,
        target: &mut GlesTexture,
        at: [u32; 2],
    ) -> Result<()> {
        if source.extent.area() == 0 {
            return Ok(());
        }
        let gl = self.raw_gl();
        // SAFETY: a context is current, the framebuffer read from is
        // complete, and the rectangle lies inside both textures.
        unsafe {
            // Read through a framebuffer, the source's own or one borrowed
            // for the copy, as a readback does: copying between two textures
            // directly is not in ES 3.0.
            let borrowed = match source.framebuffer {
                Some(_) => None,
                None => Some(attach_temporarily(gl, source)?),
            };
            let framebuffer = source.framebuffer.or(borrowed).expect("one or the other");
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.bind_texture(glow::TEXTURE_2D, Some(target.texture));
            gl.copy_tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                at[0] as i32,
                at[1] as i32,
                0,
                0,
                source.extent.width as i32,
                source.extent.height as i32,
            );
            if target.mip_levels > 1 {
                // The driver's own downsample, as for a write.
                gl.generate_mipmap(glow::TEXTURE_2D);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            // Before the error check, which returns early.
            if let Some(borrowed) = borrowed {
                gl.delete_framebuffer(borrowed);
            }

            let error = gl.get_error();
            if error != glow::NO_ERROR {
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!("a copy between textures produced GL error {error:#x}"),
                });
            }
        }
        Ok(())
    }

    /// Write `pixels` into a rectangle of `texture` that the caller has
    /// checked lies inside it and matches them in size.
    fn write_texels(
        &mut self,
        texture: &mut GlesTexture,
        origin: [u32; 2],
        extent: Extent2D,
        pixels: &[u8],
    ) -> Result<()> {
        let gl = self.raw_gl();
        // SAFETY: a context is current and the source is sized for the region
        // being written.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture.texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                origin[0] as i32,
                origin[1] as i32,
                extent.width as i32,
                extent.height as i32,
                transfer_format(texture.format),
                transfer_type(texture.format),
                glow::PixelUnpackData::Slice(pixels),
            );
            if texture.mip_levels > 1 {
                // Every level below the first, each the average of the one
                // above it. The Vulkan side spells the same chain out as a blit
                // per level because it has to name the barriers between them;
                // here the driver owns that, and asking for anything other than
                // its own downsample would be two backends filtering
                // differently for no reason a caller could see.
                gl.generate_mipmap(glow::TEXTURE_2D);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);

            let error = gl.get_error();
            if error != glow::NO_ERROR {
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!("upload produced GL error {error:#x}"),
                });
            }
        }
        Ok(())
    }

    pub fn read_texture(&mut self, texture: &mut GlesTexture) -> Result<Vec<u8>> {
        let extent = texture.extent;
        // Two widths, because they differ for a half-float attachment: what the
        // wire carries, and what this returns. They are the same for every
        // other format, and the narrowing below is a no-op there.
        let wire = (extent.area() * read_bytes_per_pixel(texture.format) as u64) as usize;
        let size = (extent.area() * texture.format.bytes_per_pixel() as u64) as usize;
        let mut pixels = vec![0u8; wire];

        let gl = self.raw_gl();
        // SAFETY: the framebuffer is complete and the destination is sized for
        // the region being read.
        unsafe {
            // Reading back is a transfer, and a texture asked for that
            // separately from asking to be drawn into -- so one created only to
            // be sampled is still readable, and this borrows a framebuffer for
            // as long as the read takes. The alternative was to refuse, which
            // would have made this backend disagree with the other one about
            // what a usage means.
            let borrowed = match texture.framebuffer {
                Some(_) => None,
                None => Some(attach_temporarily(gl, texture)?),
            };
            let framebuffer = texture.framebuffer.or(borrowed).expect("one or the other");
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                extent.width as i32,
                extent.height as i32,
                read_format(texture.format),
                read_type(texture.format),
                glow::PixelPackData::Slice(&mut pixels),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            // Before the error check below, which returns early: a framebuffer
            // borrowed for the read has to go back whether the read worked.
            if let Some(borrowed) = borrowed {
                gl.delete_framebuffer(borrowed);
            }

            let error = gl.get_error();
            if error != glow::NO_ERROR {
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!("readback produced GL error {error:#x}"),
                });
            }
        }
        if wire != size {
            pixels = match texture.format {
                // Every value here came out of a half-float attachment, so
                // writing it back as one loses nothing: the round trip through
                // the wider type is exact.
                PixelFormat::Rgba16Float => pixels
                    .chunks_exact(4)
                    .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                    .flat_map(|value| half::f16::from_f32(value).to_le_bytes())
                    .collect(),
                // Read as four floats a texel; the first is the one channel.
                _ => pixels
                    .chunks_exact(16)
                    .flat_map(|texel| [texel[0], texel[1], texel[2], texel[3]])
                    .collect(),
            };
            debug_assert_eq!(pixels.len(), size);
        }

        // No row flip, despite GL numbering framebuffer rows from the bottom.
        // The shader translator already negates Y when targeting GLSL, which
        // cancels the origin difference exactly: a read comes back in the same
        // orientation as every other backend. Flipping here as well would undo
        // that and mirror the image, which is what the orientation tests catch.
        Ok(pixels)
    }

    /// Allocate a transient multisample framebuffer matching a target.
    fn create_multisample_target(
        &self,
        extent: Extent2D,
        format: PixelFormat,
        samples: u32,
    ) -> Result<MultisampleTarget> {
        let gl = self.raw_gl();
        // SAFETY: a context is current; every object is deleted on the failure
        // paths below.
        unsafe {
            let renderbuffer = gl
                .create_renderbuffer()
                .map_err(|e| gl_err("create_renderbuffer", &e))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(renderbuffer));
            gl.renderbuffer_storage_multisample(
                glow::RENDERBUFFER,
                samples as i32,
                internal_format(format),
                extent.width as i32,
                extent.height as i32,
            );

            let framebuffer = match gl.create_framebuffer() {
                Ok(fb) => fb,
                Err(e) => {
                    gl.delete_renderbuffer(renderbuffer);
                    return Err(gl_err("create_framebuffer", &e));
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(renderbuffer),
            );

            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            // Read while the framebuffer is still bound, because this is a
            // property of the attachment rather than of the renderbuffer name.
            //
            // `RenderbufferStorageMultisample` is permitted to allocate more
            // samples than it was asked for, rounding up to the next count the
            // format supports, and it reports no error when it does. Silently
            // paying for twice the memory and twice the resolve bandwidth is
            // worse than being refused, and it is invisible in every rendered
            // pixel, so it is caught here. Reaching this for one of the formats
            // the capability mask covers would mean the mask is wrong; for any
            // other format this is the check that stands in for it.
            let realized = gl.get_parameter_i32(glow::SAMPLES).max(0) as u32;
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                // Why, where the driver says: storage it had no memory for is
                // an incomplete attachment here, and an error only there. Read
                // on this path alone, since reading it can wait for the driver.
                let error = gl.get_error();
                gl.delete_framebuffer(framebuffer);
                gl.delete_renderbuffer(renderbuffer);
                return Err(incomplete("multisample", status, error, extent, samples));
            }
            if realized != samples {
                gl.delete_framebuffer(framebuffer);
                gl.delete_renderbuffer(renderbuffer);
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!(
                        "{samples}x was requested for {format:?} and the driver \
                         allocated {realized}x; it does not support {samples}x \
                         for this format"
                    ),
                });
            }

            Ok(MultisampleTarget {
                framebuffer,
                renderbuffer,
            })
        }
    }

    /// Link the programs most draws use, before any draw asks for them: the one
    /// for one color ([`ShaderVariant::ONE_COLOR`]), which clips draw their
    /// masks with too, the core variant ([`ShaderVariant::CORE`]: glyphs and
    /// the rarer gradients) and the one that draws the commonest gradients
    /// ([`MaterialVariant::Gradient`]; for two stops, and for any), in their
    /// plain form. Every other
    /// variant and the form an advanced blend needs are linked by the first
    /// draw that uses them.
    ///
    /// The format and sample count make no difference here: this backend sets
    /// blending and multisampling as state, so a program serves every format
    /// and count. They are taken so a caller states the same intent to either
    /// backend.
    pub fn prepare_pipelines(&mut self, _format: PixelFormat, _samples: u32) -> Result<()> {
        self.ensure_program()?;
        self.ensure_variant(ShaderVariant::ONE_COLOR)?;
        self.ensure_variant(ShaderVariant::CORE)?;
        let gradient = ShaderVariant {
            material: MaterialVariant::Gradient,
            ..ShaderVariant::CORE
        };
        self.ensure_variant(gradient)
    }

    /// Link one more variant of the built-in program, in its plain form,
    /// ahead of the first draw that needs it: [`MaterialVariant::Shape`] for
    /// rounded rectangles and shadows, [`MaterialVariant::PlainImage`] for
    /// composited layers and most images, [`MaterialVariant::Image`] for
    /// images tiled, or read by another quality than linear and nearest.
    /// [`GlesContext::prepare_pipelines`] links the one-color, core and
    /// gradient variants alone. A variant that reads its destination is a
    /// program for every mode a canvas has the shader blend by here
    /// ([`ShaderVariant::blends`]), fifteen or more, and all of them are linked;
    /// [`GlesContext::prepare_blend`] links one. The gradients are two, one for
    /// two stops alone (`BatchDraw::draws_two_stops`).
    ///
    /// The format and sample count make no difference, as there.
    /// [`MaterialVariant::Runtime`] is refused: its fragment stage is a
    /// caller's program, which is linked when a draw names it.
    pub fn prepare_variant(
        &mut self,
        _format: PixelFormat,
        _samples: u32,
        shader: ShaderVariant,
    ) -> Result<()> {
        if shader.material == MaterialVariant::Runtime {
            return Err(Error::Unsupported(
                "a runtime program is built by the draw that names it",
            ));
        }
        self.ensure_program()?;
        self.ensure_variant(shader)
    }

    /// [`GlesContext::prepare_variant`], which has no part to build apart: the
    /// sample count and the clip make no difference either.
    pub fn prepare_variant_at(
        &mut self,
        format: PixelFormat,
        samples: u32,
        _clipped: bool,
        shader: ShaderVariant,
    ) -> Result<()> {
        self.prepare_variant(format, samples, shader)
    }

    /// Link the program a draw of `shader`'s material needs where the shader
    /// blends it by `mode` with what is under it: `shader` is taken to read its
    /// destination, whatever it says. The format, the sample count and the clip
    /// make no difference, as for [`GlesContext::prepare_variant_at`].
    pub fn prepare_blend(
        &mut self,
        _format: PixelFormat,
        _samples: u32,
        _clipped: bool,
        shader: ShaderVariant,
        mode: BlendMode,
    ) -> Result<()> {
        if shader.material == MaterialVariant::Runtime {
            return Err(Error::Unsupported(
                "a runtime program is built by the draw that names it",
            ));
        }
        self.ensure_program()?;
        let shader = ShaderVariant {
            reads_destination: true,
            ..shader
        };
        self.ensure_built_in(BuiltIn {
            variant: solid_variant(shader, self.keep_block_arrays_live),
            shader_blend: Some(mode),
            two_stops: false,
            advanced: false,
        })
    }

    /// The buffers and vertex state every built-in program draws with.
    fn ensure_program(&mut self) -> Result<()> {
        if self.program().is_some() {
            return Ok(());
        }
        let built = build_solid_state(self.raw_gl())?;
        self.set_program(built);
        Ok(())
    }

    /// The plain programs of one variant: one, or one of each mode
    /// for a variant that reads its destination, or two for the gradients, as
    /// `BatchDraw::draws_two_stops` tells them apart.
    ///
    /// Not where the paint's arrays are kept whole: a program for two stops
    /// reads a part of them, as the one-color one does (`solid_variant`).
    fn ensure_variant(&mut self, shader: ShaderVariant) -> Result<()> {
        let variant = solid_variant(shader, self.keep_block_arrays_live);
        let two = shader.material == MaterialVariant::Gradient
            && !shader.reads_destination
            && !self.keep_block_arrays_live;
        let stops: &[bool] = if two { &[true, false] } else { &[false] };
        for shader_blend in shader.blends(self.capabilities()) {
            for &two_stops in stops {
                self.ensure_built_in(BuiltIn {
                    variant,
                    shader_blend,
                    two_stops,
                    advanced: false,
                })?;
            }
        }
        Ok(())
    }

    /// One of the built-in programs.
    fn ensure_built_in(&mut self, wanted: BuiltIn) -> Result<()> {
        if self
            .program()
            .expect("ensured before any variant")
            .programs
            .contains_key(&wanted)
        {
            return Ok(());
        }
        // Where the driver orders overlapping pieces itself there is nothing to
        // leave out, and a `discard` costs some GPUs their early tests.
        let form = match (wanted.advanced, self.blend_barrier().is_some()) {
            (false, _) => Form::Plain,
            (true, false) => Form::Advanced,
            (true, true) => Form::AdvancedLeavingOut,
        };
        let linked = build_solid_program(self.raw_gl(), wanted, form)?;
        self.program_mut()
            .expect("ensured before any variant")
            .programs
            .insert(wanted, linked);
        Ok(())
    }
}

/// The translation of the built-in shader that carries a variant's parts.
///
/// A caller's program does not reach here: it replaces the built-in fragment
/// stage, so no variant of it is linked for one.
///
/// `keeps_arrays` is [`Workaround::KeepUniformArrays`]'s: Vivante's driver writes
/// outside its own memory for the one-color program, which reads a part of
/// one of the paint's arrays, and is given the core's there, as every color was once.
fn solid_variant(variant: ShaderVariant, keeps_arrays: bool) -> SolidVariant {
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
        MaterialVariant::OneColor if keeps_arrays => SolidKinds::Core,
        MaterialVariant::OneColor => SolidKinds::OneColor,
    };
    SolidVariant {
        kinds,
        filters: variant.filters,
        tint_blends: variant.tint_blends,
        destination: if variant.reads_destination {
            emblema_shaders::Destination::Fetched
        } else {
            emblema_shaders::Destination::None
        },
    }
}

/// A framebuffer that is not complete once `what` was attached to it, with
/// the first error the driver had recorded: `GL_OUT_OF_MEMORY` is 0x505.
///
/// The first since errors were last read, so it can be of an earlier call, and
/// the text says so: whoever reads it has only that.
fn incomplete(what: &str, status: u32, error: u32, extent: Extent2D, samples: u32) -> Error {
    let said = match error {
        glow::NO_ERROR => "none".to_string(),
        glow::OUT_OF_MEMORY => "out of memory".to_string(),
        error => format!("{error:#x}"),
    };
    Error::Backend {
        backend: "gles",
        detail: format!(
            "{what} framebuffer incomplete: {status:#x}, at {}x{} and {samples} samples; \
             first GL error since the last check: {said}",
            extent.width, extent.height
        ),
    }
}

/// A transient multisample framebuffer, resolved into a target and discarded.
struct MultisampleTarget {
    framebuffer: glow::Framebuffer,
    renderbuffer: glow::Renderbuffer,
}

impl MultisampleTarget {
    /// # Safety
    ///
    /// A context must be current and the objects must belong to it.
    unsafe fn destroy(&self, gl: &glow::Context) {
        // SAFETY: the caller guarantees what the `# Safety` note on this
        // function requires; every operation below needs exactly that and
        // nothing more.
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_renderbuffer(self.renderbuffer);
        }
    }
}

/// Resolve a multisample framebuffer into the target, then unbind.
///
/// # Safety
///
/// A context must be current and both framebuffers must be complete.
unsafe fn resolve_and_unbind(
    gl: &glow::Context,
    multisample: &Option<MultisampleTarget>,
    target: &GlesTexture,
    extent: Extent2D,
) {
    // SAFETY: the caller guarantees what the `# Safety` note on this
    // function requires; every operation below needs exactly that and
    // nothing more.
    unsafe {
        // A blit is subject to the scissor test, so a clip left enabled from the
        // last draw would resolve only the part of the frame that draw could touch
        // and leave the rest of the target holding whatever it held before. Turning
        // it off here rather than at the call site covers every path that resolves,
        // including the early return for an empty batch.
        gl.disable(glow::SCISSOR_TEST);
        if let Some(ms) = multisample {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(ms.framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target.framebuffer);
            // NEAREST, not LINEAR: a blit whose read buffer is multisampled and
            // whose draw buffer is not must use NEAREST, and the resolve itself is
            // what averages the samples.
            gl.blit_framebuffer(
                0,
                0,
                extent.width as i32,
                extent.height as i32,
                0,
                0,
                extent.width as i32,
                extent.height as i32,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
        }
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    }
}

/// Allocate a stencil renderbuffer and attach it to the bound framebuffer.
///
/// `STENCIL_INDEX8` is the only stencil format GLES 3.0 guarantees as
/// renderbuffer storage, and eight bits is also what the clip depth is checked
/// against, so the two limits agree by construction rather than by coincidence.
///
/// # Safety
///
/// A context must be current and a framebuffer must be bound.
unsafe fn attach_stencil(
    gl: &glow::Context,
    extent: Extent2D,
    samples: u32,
) -> Result<glow::Renderbuffer> {
    // SAFETY: the caller guarantees what the `# Safety` note on this
    // function requires; every operation below needs exactly that and
    // nothing more.
    unsafe {
        let renderbuffer = gl
            .create_renderbuffer()
            .map_err(|e| gl_err("create_renderbuffer", &e))?;
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(renderbuffer));
        // The sample count must match the color attachment beside it, which is
        // also what antialiases a clip edge: with a per-sample stencil, a boundary
        // crossing a pixel admits some of its samples and not others.
        if samples > 1 {
            gl.renderbuffer_storage_multisample(
                glow::RENDERBUFFER,
                samples as i32,
                glow::STENCIL_INDEX8,
                extent.width as i32,
                extent.height as i32,
            );
        } else {
            gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::STENCIL_INDEX8,
                extent.width as i32,
                extent.height as i32,
            );
        }
        gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::STENCIL_ATTACHMENT,
            glow::RENDERBUFFER,
            Some(renderbuffer),
        );
        gl.bind_renderbuffer(glow::RENDERBUFFER, None);

        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            let error = gl.get_error();
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                None,
            );
            gl.delete_renderbuffer(renderbuffer);
            return Err(incomplete("stencil", status, error, extent, samples));
        }
        Ok(renderbuffer)
    }
}

/// Detach and delete a stencil renderbuffer.
///
/// # Safety
///
/// A context must be current and `framebuffer` must belong to it.
unsafe fn detach_stencil(
    gl: &glow::Context,
    framebuffer: glow::Framebuffer,
    renderbuffer: Option<glow::Renderbuffer>,
) {
    // SAFETY: the caller guarantees what the `# Safety` note on this
    // function requires; every operation below needs exactly that and
    // nothing more.
    unsafe {
        let Some(renderbuffer) = renderbuffer else {
            return;
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::STENCIL_ATTACHMENT,
            glow::RENDERBUFFER,
            None,
        );
        gl.delete_renderbuffer(renderbuffer);
    }
}

/// Set the stencil test and write state one draw needs.
///
/// The color mask travels with it rather than being set separately, because the
/// two always change together: a clip draw contributes shape and no color, and
/// separating them leaves a state where one is set and the other is not.
fn apply_stencil(gl: &glow::Context, state: ClipState) {
    // SAFETY: a context is current.
    unsafe {
        gl.enable(glow::STENCIL_TEST);
        gl.stencil_func(glow::EQUAL, state.reference as i32, 0xff);
        let pass_op = match state.role {
            ClipRole::Content => glow::KEEP,
            // Saturating rather than wrapping, for the same reason the Vulkan
            // side clamps: at the top of the range a wrap lands on zero and
            // admits everything the clip excluded, where saturating merely
            // fails to narrow further. Depth is checked against the limit
            // before recording, so neither should arise.
            ClipRole::Narrow => glow::INCR,
            ClipRole::Widen => glow::DECR,
        };
        gl.stencil_op(glow::KEEP, glow::KEEP, pass_op);
        gl.stencil_mask(if state.role.writes_stencil() { 0xff } else { 0 });
        let color = state.role.writes_color();
        gl.color_mask(color, color, color, color);
    }
}

/// `onto_opaque` is `BatchDraw::onto_opaque`.
fn apply_blend(gl: &glow::Context, blend: BlendMode, onto_opaque: bool) {
    // SAFETY: a context is current.
    unsafe {
        if blend.is_plain_write() {
            // Writing the source outright needs no blend unit, which is worth
            // switching off rather than expressing as ONE and ZERO.
            gl.disable(glow::BLEND);
            return;
        }
        // Factors come from the shared table rather than being restated here,
        // so the two backends cannot disagree about what a mode means. It
        // assumes premultiplied color, which is what the shader emits.
        //
        // An advanced mode has no factors at all: it names an equation the
        // blend unit evaluates instead. Submission refuses the batch before
        // this runs on a device without the extension, so arriving here with
        // one means the extension is present and the program was linked with
        // the qualifier that lets it be used.
        let factors = match onto_opaque {
            true => blend.factors_on_opaque(),
            false => blend.factors(),
        };
        let Some(factors) = factors else {
            gl.enable(glow::BLEND);
            // Factors are ignored by an advanced equation, but they are not
            // unset: leaving stale ones behind would take effect the moment a
            // later draw switched back to `FUNC_ADD` without setting its own.
            gl.blend_func_separate(glow::ONE, glow::ZERO, glow::ONE, glow::ZERO);
            gl.blend_equation(gl_advanced_blend_equation(blend));
            return;
        };
        let src = gl_blend_factor(factors.src);
        let dst = gl_blend_factor(factors.dst);
        gl.enable(glow::BLEND);
        // The same factors for alpha as for color: with premultiplied color
        // the alpha channel is not a special case, and giving it different
        // factors breaks compositing a layer onto something else.
        gl.blend_func_separate(src, dst, src, dst);
        gl.blend_equation(glow::FUNC_ADD);
    }
}

/// Translate an advanced blend mode to the equation that names it.
///
/// The enumerants of `GL_KHR_blend_equation_advanced`, spelled out because
/// glow does not carry extension constants. They are the same equations
/// `VK_EXT_blend_operation_advanced` names and the same the compositing
/// specification defines, which is what lets one conformance test check both
/// backends against one reference.
///
/// Panicking on a mode that has factors is right for the reason the Vulkan side
/// gives: callers reach this only through the `None` arm of `factors`, so
/// arriving with one means the two classifications have diverged, and guessing
/// an equation would turn that into a wrong picture instead of a crash.
fn gl_advanced_blend_equation(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Multiply => 0x9294,
        BlendMode::Overlay => 0x9296,
        BlendMode::Darken => 0x9297,
        BlendMode::Lighten => 0x9298,
        BlendMode::ColorDodge => 0x9299,
        BlendMode::ColorBurn => 0x929A,
        BlendMode::HardLight => 0x929B,
        BlendMode::SoftLight => 0x929C,
        BlendMode::Difference => 0x929E,
        BlendMode::Exclusion => 0x92A0,
        // The non-separable four, named HSL by the extension for the
        // attributes they exchange.
        BlendMode::Hue => 0x92AD,
        BlendMode::Saturation => 0x92AE,
        BlendMode::Color => 0x92AF,
        BlendMode::Luminosity => 0x92B0,
        other => unreachable!("{other} is not an advanced blend mode"),
    }
}

/// Translate a portable blend factor.
fn gl_blend_factor(factor: emblema_hal::BlendFactor) -> u32 {
    use emblema_hal::BlendFactor;
    match factor {
        BlendFactor::Zero => glow::ZERO,
        BlendFactor::One => glow::ONE,
        BlendFactor::SrcAlpha => glow::SRC_ALPHA,
        BlendFactor::OneMinusSrcAlpha => glow::ONE_MINUS_SRC_ALPHA,
        BlendFactor::DstAlpha => glow::DST_ALPHA,
        BlendFactor::OneMinusDstAlpha => glow::ONE_MINUS_DST_ALPHA,
        BlendFactor::DstColor => glow::DST_COLOR,
        BlendFactor::OneMinusSrcColor => glow::ONE_MINUS_SRC_COLOR,
    }
}

/// Link a caller's fragment source against this renderer's vertex stage.
///
/// The vertex stage is not the caller's, for the same reason it is not on the
/// other backend: an effect replaces what a fragment does with a paint, not
/// how geometry reaches clip space. What it shares beyond that is the paint's
/// uniform block, bound to the same point, so the same buffer serves both.
/// The GLSL name the translator gives the sampler at an image binding.
///
/// naga combines WGSL's separate texture and sampler into one GLSL sampler and
/// names it for the texture's group and binding, so the name is part of the
/// contract rather than an implementation detail -- which is what makes it
/// possible to find a caller's samplers without being told their variable
/// names.
fn sampler_name(index: usize) -> String {
    // The same numbering the other backend's descriptor layout uses: binding
    // zero is the first texture, one is the sampler they share, and two upward
    // are the rest. A program written for one backend is written for both.
    let binding = if index == 0 { 0 } else { index + 1 };
    format!("_group_0_binding_{binding}_fs")
}

/// The line a GLSL ES source begins with, and the only place to insert before.
const VERSION_LINE: &str = "#version 300 es\n";

/// The same fragment source, allowed to be blended by an advanced equation.
///
/// `GL_KHR_blend_equation_advanced` will not apply one of its equations to a
/// shader that has not said it expects one: the result is undefined unless the
/// fragment stage declares `blend_support_all_equations`, or the particular
/// equation in use. So the declaration goes in, along with the directive that
/// makes it legal, both immediately after the version line -- which is where
/// an `#extension` has to be and where a global declaration may be.
///
/// Editing generated source rather than hand-writing a stage, which is what
/// `docs/architecture.md` said this would need. The precedent is `force_std140`
/// in the shader crate's build script, and the same discipline applies: the
/// insertion point is located exactly and asserted, so a translator that stops
/// emitting a version line fails here rather than producing a shader whose
/// blending is undefined. This also serves a caller's own program, whose source
/// this project did not write and cannot pattern-match further into.
///
/// The result is a *second* program rather than a replacement, and that was
/// found rather than designed. `blend_support_all_equations` says which
/// equations a shader tolerates and not which one is in force, so a qualified
/// shader blended by `FUNC_ADD` ought to draw what it always did -- and on this
/// driver it does not. Declaring it moved eleven catalog plates and a corpus
/// scene past their cross-backend tolerances, by five to thirteen levels over
/// most of a frame: blurs, an image, a runtime effect, none of them using an
/// advanced mode at all. So the qualified program is bound only for the draws
/// that need it, and every other draw goes through the program it always did.
fn with_advanced_blend(source: &str) -> Result<String> {
    if !source.starts_with(VERSION_LINE) {
        return Err(Error::Backend {
            backend: "gles",
            detail: "a fragment source does not begin with `#version 300 es`, so there \
                     is nowhere to declare advanced blend support"
                .to_owned(),
        });
    }
    Ok(format!(
        "{VERSION_LINE}#extension GL_KHR_blend_equation_advanced : require\n\
         layout(blend_support_all_equations) out;\n{}",
        &source[VERSION_LINE.len()..]
    ))
}
pub(crate) fn build_runtime_program(
    gl: &glow::Context,
    fragment: &str,
    advanced_blend: bool,
) -> Result<glow::Program> {
    // A caller's source rather than this project's, so the log is the whole of
    // what they have to go on.
    let program = link(gl, fragment, advanced_blend, "a runtime program", true)?;
    // Each sampler the program declares, pointed at the texture unit this
    // backend binds that image to. Set once here rather than per draw because
    // a sampler's value is program state and survives being unbound -- and
    // because it has to be set at all: GLES defaults every sampler to unit
    // zero, so a program declaring two would read one texture twice and look
    // like a binding that never happened.
    // SAFETY: a context is current, and the program was linked by it.
    unsafe {
        gl.use_program(Some(program));
        for index in 0..emblema_hal::MAX_EFFECT_TEXTURES {
            if let Some(location) = gl.get_uniform_location(program, &sampler_name(index)) {
                gl.uniform_1_i32(Some(&location), index as i32);
            }
        }
        gl.use_program(None);
    }
    Ok(program)
}

/// Which form of the built-in program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Plain,
    /// Qualified for an advanced blend.
    Advanced,
    /// The same, writing nothing where the draw covers nothing; see
    /// [`leaving_out_nothing`].
    AdvancedLeavingOut,
}

/// How every built-in fragment stage ends, after the value it assigns.
const FRAGMENT_END: &str = ";\n    return;\n}";

/// What comes before that value: the one assignment to the stage's output, as
/// the translator names it.
const FRAGMENT_OUTPUT: &str = "    _fs2p_location0 = ";

/// The same fragment source, writing no pixel it gives no alpha.
///
/// One draw can hold pieces that overlap, a run's glyphs for one. Without the
/// coherent extension each is blended against what was under all of them, a
/// barrier inside a draw not being possible. An advanced equation leaves the
/// destination as it was where the source is transparent, and here that is the
/// old destination: a later piece wrote it back over an earlier one (#504).
/// Pieces of one draw that both cover a pixel still blend once, and a partly
/// covered edge still takes some of an earlier piece away; a canvas does not
/// send points, sprites or glyphs that overlap in one draw under such a mode
/// (`Canvas::pieces_layer`), and does send a mesh as it was given.
///
/// The test is of a local, not of the output read back: the GC7000UL's driver
/// left nothing out where it was.
fn leaving_out_nothing(source: &str) -> Result<String> {
    let (body, value) = source
        .trim_end()
        .strip_suffix(FRAGMENT_END)
        .and_then(|source| source.rsplit_once(FRAGMENT_OUTPUT))
        .filter(|(_, value)| !value.contains(';'))
        .ok_or_else(|| Error::Backend {
            backend: "gles",
            detail: "the built-in fragment source does not end as expected, so there \
                     is nowhere to leave transparent pixels out"
                .to_owned(),
        })?;
    Ok(format!(
        "{body}    vec4 drawn = {value};\n    if (drawn.w <= 0.0) {{ discard; }}\n\
         {FRAGMENT_OUTPUT}drawn{FRAGMENT_END}\n"
    ))
}

/// One variant of the built-in program, in one of its forms.
fn build_solid_program(gl: &glow::Context, wanted: BuiltIn, form: Form) -> Result<glow::Program> {
    let source = wanted.source();
    let source = match form {
        Form::AdvancedLeavingOut => leaving_out_nothing(&source)?.into(),
        Form::Plain | Form::Advanced => source,
    };
    // A failure here means the translated source is wrong, which is a
    // build-time problem surfacing at runtime; the log is the only way to tell
    // which line.
    let program = link(
        gl,
        &source,
        form != Form::Plain,
        "the built-in shader",
        false,
    )?;
    // The sampler the image paint reads, on unit zero. The translator combines
    // WGSL's separate texture and sampler into one GLSL sampler, named for the
    // texture's group and binding, so that name is part of the contract rather
    // than an implementation detail. A variant that samples nothing has none.
    // SAFETY: a context is current, and the program was linked by it.
    unsafe {
        if let Some(location) = gl.get_uniform_location(program, "_group_0_binding_0_fs") {
            gl.use_program(Some(program));
            gl.uniform_1_i32(Some(&location), 0);
            gl.use_program(None);
        }
        // What is under a draw that blends with it here, on unit one: the
        // second of a draw's texture slots (`BatchDraw::texture_slots`). Only
        // a variant that reads its destination declares it.
        if let Some(location) = gl.get_uniform_location(program, &sampler_name(1)) {
            gl.use_program(Some(program));
            gl.uniform_1_i32(Some(&location), 1);
            gl.use_program(None);
        }
    }
    Ok(program)
}

/// Compile this renderer's vertex stage and `fragment`, link them, and point
/// the paint's block at the binding every program shares. `what` names the
/// fragment's source in an error.
fn link(
    gl: &glow::Context,
    fragment: &str,
    advanced_blend: bool,
    what: &str,
    runtime: bool,
) -> Result<glow::Program> {
    let qualified;
    let fragment = if advanced_blend {
        qualified = with_advanced_blend(fragment)?;
        qualified.as_str()
    } else {
        fragment
    };
    // SAFETY: a context is current; every object is deleted on the failure
    // paths below.
    unsafe {
        let program = gl
            .create_program()
            .map_err(|e| gl_err("create_program", &e))?;
        let mut shaders = Vec::new();
        for (stage, source) in [
            (glow::VERTEX_SHADER, emblema_shaders::SOLID_VS_GLSL),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = match gl.create_shader(stage) {
                Ok(s) => s,
                Err(e) => {
                    cleanup(gl, program, &shaders);
                    return Err(gl_err("create_shader", &e));
                }
            };
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let log = gl.get_shader_info_log(shader);
                gl.delete_shader(shader);
                cleanup(gl, program, &shaders);
                return Err(Error::Backend {
                    backend: "gles",
                    detail: format!("{what} failed to compile: {log}"),
                });
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            cleanup(gl, program, &shaders);
            return Err(Error::Backend {
                backend: "gles",
                detail: format!("{what} failed to link: {log}"),
            });
        }
        for shader in &shaders {
            gl.detach_shader(program, *shader);
            gl.delete_shader(*shader);
        }

        // The paint's block, named by the translator after the struct it
        // carries. GLSL ES 3.00 has no `layout(binding = )` for a block, so
        // the binding point is assigned here rather than declared in the
        // shader -- which is also why the block's layout is `std140` by an
        // explicit qualifier the build step adds, and not by default.
        //
        // A missing block is an error rather than an optional location: every
        // draw reads a paint, so a program without one would draw whatever
        // uninitialized memory happened to be bound.
        //
        // A runtime program may read its floats from the effect block instead,
        // or from both; it has to read one of them.
        let paint = gl.get_uniform_block_index(program, PAINT_BLOCK);
        let effect = if runtime {
            effect_block(gl, program)
        } else {
            None
        };
        if paint.is_none() && effect.is_none() {
            gl.delete_program(program);
            let wanted = if runtime {
                format!("{PAINT_BLOCK} or {EFFECT_BLOCK_PREFIX}N{{stage}}")
            } else {
                PAINT_BLOCK.to_owned()
            };
            return Err(Error::Backend {
                backend: "gles",
                detail: format!("{what} has no {wanted} uniform block"),
            });
        }
        if let Some(block) = paint {
            gl.uniform_block_binding(program, block, PAINT_BINDING);
        }
        if let Some(block) = effect {
            gl.uniform_block_binding(program, block, EFFECT_BINDING);
        }
        // The vertex stage's, and just as required: every vertex stage maps
        // its position back for a runtime effect, so it reads the block too.
        let Some(block) = gl.get_uniform_block_index(program, PAINT_BLOCK_VERTEX) else {
            gl.delete_program(program);
            return Err(Error::Backend {
                backend: "gles",
                detail: format!("{what} has no {PAINT_BLOCK_VERTEX} uniform block"),
            });
        };
        gl.uniform_block_binding(program, block, PAINT_BINDING);
        Ok(program)
    }
}

/// The vertex array and buffers every built-in program draws with. The
/// programs themselves are linked per variant, by the first draw that needs
/// each.
fn build_solid_state(gl: &glow::Context) -> Result<SolidProgram> {
    // SAFETY: a context is current; every object is deleted on the failure
    // paths below.
    unsafe {
        let vao = gl
            .create_vertex_array()
            .map_err(|e| gl_err("create_vertex_array", &e))?;
        let buffers = (|| {
            Ok::<_, Error>((
                gl.create_buffer()
                    .map_err(|e| gl_err("create_buffer", &e))?,
                gl.create_buffer()
                    .map_err(|e| gl_err("create_buffer", &e))?,
                gl.create_buffer()
                    .map_err(|e| gl_err("create_buffer", &e))?,
            ))
        })();
        let (vertices, indices, paints) = match buffers {
            Ok(b) => b,
            Err(e) => {
                gl.delete_vertex_array(vao);
                return Err(e);
            }
        };
        // Queried once rather than per submission: it is a property of the
        // implementation and cannot change under a context.
        let alignment = (gl
            .get_parameter_i32(glow::UNIFORM_BUFFER_OFFSET_ALIGNMENT)
            .max(1)) as usize;
        let paint_stride = MATERIAL_BYTES.div_ceil(alignment) * alignment;

        Ok(SolidProgram {
            programs: HashMap::new(),
            vao,
            vertices,
            indices,
            paints,
            paint_stride,
            paint_alignment: alignment,
        })
    }
}

/// The fragment stage's effect block in a linked program, if it reads one:
/// the active block named `Effect_block_<N>Fragment`. The translator numbers
/// a stage's blocks in the order it writes them, so the number is whatever
/// the effect's other blocks make it; glow has no query for a program's
/// block count, and a program has at most a handful, so each number is
/// asked for by name.
///
/// # Safety
///
/// A context is current, and `program` was linked by it.
unsafe fn effect_block(gl: &glow::Context, program: glow::Program) -> Option<u32> {
    (0..8).find_map(|n| {
        let name = format!("{EFFECT_BLOCK_PREFIX}{n}Fragment");
        // SAFETY: as this function's.
        unsafe { gl.get_uniform_block_index(program, &name) }
    })
}

/// Delete a partially built program.
///
/// # Safety
///
/// A context must be current and the objects must belong to it.
unsafe fn cleanup(gl: &glow::Context, program: glow::Program, shaders: &[glow::Shader]) {
    // SAFETY: the caller guarantees what the `# Safety` note on this
    // function requires; every operation below needs exactly that and
    // nothing more.
    unsafe {
        for shader in shaders {
            gl.delete_shader(*shader);
        }
        gl.delete_program(program);
    }
}

fn internal_format(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::Rgba8Unorm => glow::RGBA8,
        PixelFormat::Rgba8UnormSrgb => glow::SRGB8_ALPHA8,
        // GLES has no BGRA sized internal format; storage is RGBA8 and the
        // channel order is a readback concern rather than an allocation one.
        PixelFormat::Bgra8Unorm => glow::RGBA8,
        PixelFormat::Bgra8UnormSrgb => glow::SRGB8_ALPHA8,
        PixelFormat::Rgb10A2Unorm => glow::RGB10_A2,
        PixelFormat::Rgba16Float => glow::RGBA16F,
        PixelFormat::R8Unorm => glow::R8,
        PixelFormat::Rgba32Float => glow::RGBA32F,
        PixelFormat::R32Float => glow::R32F,
    }
}

/// The channel layout a transfer uses for a format.
///
/// Distinct from the sized internal format above: that one says how the texture
/// stores its texels, this says how the bytes a caller hands over are arranged.
/// A single-channel texture takes and gives one byte per texel, and asking for
/// four would read three past the end of every row.
/// A framebuffer over a texture that has none, for the length of one read.
///
/// # Safety
///
/// A context must be current, and `texture` must have been created by it.
unsafe fn attach_temporarily(
    gl: &glow::Context,
    texture: &GlesTexture,
) -> Result<glow::Framebuffer> {
    // SAFETY: the caller guarantees what the `# Safety` note on this
    // function requires; every operation below needs exactly that and
    // nothing more.
    unsafe {
        let framebuffer = gl
            .create_framebuffer()
            .map_err(|e| gl_err("create_framebuffer", &e))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture.texture),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            let error = gl.get_error();
            gl.delete_framebuffer(framebuffer);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            // Named, since a format the device reads and cannot draw to is one
            // that has no such framebuffer.
            let what = format!("temporary {:?}", texture.format);
            return Err(incomplete(&what, status, error, texture.extent, 1));
        }
        Ok(framebuffer)
    }
}

fn transfer_format(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::R8Unorm | PixelFormat::R32Float => glow::RED,
        _ => glow::RGBA,
    }
}

/// The channels a read names, which for a float buffer is all four whatever
/// the format holds: four components of `FLOAT` is the one combination every
/// implementation must accept for one ([`read_type`]).
fn read_format(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::R32Float => glow::RGBA,
        other => transfer_format(other),
    }
}

/// How the components of one texel are laid out on the wire, on the way in.
///
/// A companion to [`transfer_format`], which says which channels a transfer
/// names, and needed for the same reason: both are properties of the format,
/// and this one was a literal `UNSIGNED_BYTE` at every call. That is invisible
/// while every format is four unsigned bytes and wrong for the two here that
/// are not -- a half-float texture would have been handed bytes, and ten-bit
/// color needs its four components packed into one word rather than four.
fn transfer_type(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::Rgba16Float => glow::HALF_FLOAT,
        PixelFormat::Rgba32Float | PixelFormat::R32Float => glow::FLOAT,
        PixelFormat::Rgb10A2Unorm => glow::UNSIGNED_INT_2_10_10_10_REV,
        _ => glow::UNSIGNED_BYTE,
    }
}

/// The same, on the way out, which is not always the same answer.
///
/// Reading back is constrained by the attachment rather than by the texture,
/// and for a floating-point color buffer the combination every implementation
/// must accept is four components of `FLOAT`. Half is permitted and not
/// promised, so this asks for what is guaranteed and narrows afterwards --
/// which is exact, since every value being narrowed came out of a half-float
/// attachment in the first place.
fn read_type(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::Rgba16Float | PixelFormat::Rgba32Float | PixelFormat::R32Float => glow::FLOAT,
        other => transfer_type(other),
    }
}

/// Bytes one texel occupies on the wire when read with [`read_format`] and
/// [`read_type`].
fn read_bytes_per_pixel(format: PixelFormat) -> usize {
    match format {
        PixelFormat::Rgba16Float | PixelFormat::Rgba32Float | PixelFormat::R32Float => 16,
        other => other.bytes_per_pixel() as usize,
    }
}

pub(crate) fn gl_err(what: &str, detail: &str) -> Error {
    Error::Backend {
        backend: "gles",
        detail: format!("{what}: {detail}"),
    }
}

fn cast_bytes<T>(slice: &[T]) -> &[u8] {
    // SAFETY: T is plain data here ([f32; 2] or u32), fully initialized, and
    // the result borrows the same memory for no longer.
    unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice)) }
}

#[cfg(test)]
mod tests {
    /// One color has its own program but under `keep-uniform-arrays`, where it
    /// has the core's: Vivante's driver crashes on its own.
    #[test]
    fn one_color_is_the_cores_where_arrays_are_kept() {
        let kinds = |keeps| super::solid_variant(super::ShaderVariant::ONE_COLOR, keeps).kinds;
        assert_eq!(kinds(false), super::SolidKinds::OneColor);
        assert_eq!(kinds(true), super::SolidKinds::Core);
    }

    use super::*;

    /// A program that blends with what is under it holds its own mode: with
    /// none it would draw the same, and run every mode for each pixel.
    #[test]
    fn a_blending_program_holds_its_own_mode() {
        for &mode in BlendMode::ALL {
            let shader = ShaderVariant {
                reads_destination: true,
                ..ShaderVariant::ONE_COLOR
            };
            let program = BuiltIn {
                variant: solid_variant(shader, false),
                shader_blend: Some(mode),
                two_stops: false,
                advanced: false,
            };
            let holds = format!("const int DST_MODE = {};", mode.code());
            assert!(program.source().contains(&holds), "{mode}");
        }
    }

    /// A program for gradients of two stops holds nothing for more.
    #[test]
    fn a_program_for_two_stops_holds_no_more() {
        let gradient = ShaderVariant {
            material: MaterialVariant::Gradient,
            ..ShaderVariant::CORE
        };
        for two_stops in [false, true] {
            let program = BuiltIn {
                variant: solid_variant(gradient, false),
                shader_blend: None,
                two_stops,
                advanced: false,
            };
            let source = program.source();
            assert_eq!(source.contains("const int STOPS = 2;"), two_stops);
        }
    }

    /// Every fragment stage the translator writes can have its transparent
    /// pixels left out, so a change to how it ends one fails here and not where
    /// a driver first needs it.
    #[test]
    fn every_built_in_stage_can_leave_out_what_covers_nothing() {
        for variant in SolidVariant::every() {
            let source = variant.fragment_glsl();
            let edited = leaving_out_nothing(source).expect("the ending");
            assert_eq!(edited.matches("discard;").count(), 1);
            assert!(edited.len() > source.trim_end().len());
        }
        assert!(leaving_out_nothing("void main() {}").is_err());
    }

    #[test]
    fn casting_to_bytes_preserves_length() {
        let vertices = [[0.0f32, 1.0], [2.0, 3.0]];
        assert_eq!(cast_bytes(&vertices).len(), 16);
        let indices = [0u32, 1, 2];
        assert_eq!(cast_bytes(&indices).len(), 12);
    }

    #[test]
    fn an_incomplete_framebuffer_says_what_the_driver_did() {
        let extent = Extent2D::new(640, 480);
        let status = glow::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
        for (error, said) in [
            (glow::OUT_OF_MEMORY, "out of memory"),
            (glow::NO_ERROR, "none"),
            (glow::INVALID_VALUE, "0x501"),
        ] {
            let text = incomplete("multisample", status, error, extent, 4).to_string();
            let want = format!(
                "multisample framebuffer incomplete: 0x8cd6, at 640x480 and 4 samples; \
                 first GL error since the last check: {said}"
            );
            assert!(text.ends_with(&want), "{text}");
        }
    }
}
