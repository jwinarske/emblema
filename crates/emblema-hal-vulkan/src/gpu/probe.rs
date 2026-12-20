//! What this device does with a stencil write mask, found by drawing.
//!
//! Two drivers are known to write stencil wrong through a write mask, and
//! are named in the registry (`crate::workarounds`), under
//! `refuse-stencil-write-masks` and `refuse-separate-stencil-write-masks`.
//! A list knows the devices that
//! were measured and no other, so a device nobody measured that has either
//! fault would draw a wrong stencil and say nothing (#363). This asks the
//! device: a few draws into a small target, and what they left read back.
//!
//! Once for each depth and stencil format, since a driver may write each by
//! a path of its own, and when the answer is first needed: a draw that
//! writes stencil through a mask holding bits back, or through a back mask
//! that is not the front's. A context that never makes such a draw never
//! pays, and one that does pays one small submission, waited for, the first
//! time. The list stays, as the record of what was measured and so that a
//! device on it is refused without being asked. Turning one of the two off takes a
//! device off the list, and it is then asked as any other is.
//!
//! The draw that needs the answer is inside a recording, and the probe is a
//! recording of its own. The open one is set aside for it
//! (`State::suspend`); nothing of the caller's is touched.

use emblema_hal::{Error, Result};

use super::{
    ColorAttachment, CompareFunction, DepthStencilAttachment, Draw, DrawState, PassTarget,
    PixelFormat, Scissor, ShaderStage, StencilOperation, StorageMode, TextureDescriptor,
    TextureType, VertexAttribute, VertexBufferBinding, VertexBufferLayout, VertexFormat,
    VertexLayout, VertexStep, Viewport,
};
use crate::VulkanContext;

/// What one format's stencil was measured to do with a write mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StencilMasks {
    /// A write mask keeps the bits it clears from being written.
    pub(crate) masked: bool,
    /// Each face writes through its own mask. Not measured, and `true`,
    /// where `masked` is false: with every bit written whatever the mask,
    /// there is nothing to tell the faces' masks apart by, and every draw
    /// that gives them different ones is refused for the first fault.
    pub(crate) per_face: bool,
}

/// A fault the probe draws as if the device had, so that a test can see
/// what follows from finding one on a device that has none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AsIf {
    /// Every bit is written whatever the mask.
    pub(crate) every_bit: bool,
    /// Both faces write through the front face's mask.
    pub(crate) front_for_both: bool,
    /// Nothing is written at all: the probe does not see what it draws.
    pub(crate) nothing: bool,
}

/// The side of one cell of the probe's target, in texels. Four cells side
/// by side, each with a stencil of its own to mark and to ask.
const CELL: u32 = 4;
const CELLS: u32 = 4;

/// The value every mark writes, through whatever mask: 4 and 1.
const REFERENCE: u32 = 5;

/// Vertices of the probe's three shapes, six each, in `flat`'s layout: the
/// left half and the right half of a cell in the clear color, so that
/// marking shows nothing, the right half wound the other way; and the whole
/// cell in white, which shows where a stencil test passed.
fn vertices() -> Vec<u8> {
    let corner = |x: f32, y: f32, c: f32| [x, y, 0.5, c, c, c, 1.0];
    let rect = |x0: f32, x1: f32, c: f32| {
        [
            corner(x0, -1.0, c),
            corner(x1, -1.0, c),
            corner(x1, 1.0, c),
            corner(x0, -1.0, c),
            corner(x1, 1.0, c),
            corner(x0, 1.0, c),
        ]
    };
    let left = rect(-1.0, 0.0, 0.0);
    let mut right_backwards = rect(0.0, 1.0, 0.0);
    right_backwards.reverse();
    let whole = rect(-1.0, 1.0, 1.0);
    [left, right_backwards, whole]
        .iter()
        .flatten()
        .flatten()
        .flat_map(|f| f.to_le_bytes())
        .collect()
}

const LEFT: u32 = 0;
const RIGHT_BACKWARDS: u32 = 6;
const WHOLE: u32 = 12;

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// What the probe makes, each destroyed whether or not it finished.
#[derive(Default)]
struct Kit {
    shaders: Vec<super::Shader>,
    program: Option<super::Program>,
    textures: Vec<super::Texture>,
    buffer: Option<super::Buffer>,
}

impl VulkanContext {
    /// Measure what this device does with a stencil write mask, for every
    /// depth and stencil format it draws into that has not been measured.
    ///
    /// A draw that needs the answer measures its own pass's format when it
    /// is recorded, so this is only for a caller that would rather pay
    /// before its first frame, or that reads [`VulkanContext::gpu_limits`]
    /// and wants what it says about stencil write masks to be measured and
    /// not merely the answer for a device nobody named. Each format costs
    /// one small submission, which is waited for, behind whatever is on the
    /// queue already.
    ///
    /// May be called with a recording open, which is set aside meanwhile.
    ///
    /// # Errors
    ///
    /// `Timeout` where the probe's submission or its read did not finish in
    /// [`RETIRE_TIMEOUT`](super::RETIRE_TIMEOUT), `DeviceLost`, and
    /// `OutOfMemory`. Nothing is recorded for that format, which is
    /// measured the next time it is asked for; formats measured before it
    /// stay measured. A device that refuses to be set up for the probe, a
    /// target of the format or a program, is no error: the format is taken
    /// to have both faults.
    pub fn gpu_measure_stencil_write_masks(&mut self) -> Result<()> {
        self.alive()?;
        for format in [
            PixelFormat::S8Uint,
            PixelFormat::D24UnormS8Uint,
            PixelFormat::D32FloatS8Uint,
        ] {
            if !self.gpu.stencil_masks.contains_key(&format)
                && self.gpu_format_support(format).depth_stencil_target
            {
                self.gpu_probe_stencil_masks(format)?;
            }
        }
        Ok(())
    }

    /// What `format`'s stencil was measured to do with a write mask, if it
    /// has been: whether a mask holds bits back, and whether each face has
    /// its own. The probe's answer alone, whatever the device is named.
    #[doc(hidden)]
    pub fn gpu_measured_stencil_write_masks(&self, format: PixelFormat) -> Option<(bool, bool)> {
        self.gpu
            .stencil_masks
            .get(&format)
            .map(|m| (m.masked, m.per_face))
    }

    /// Has the probe draw as if the device wrote every stencil bit whatever
    /// the mask, or wrote both faces through the front's, or wrote nothing,
    /// for a test of what finding each does on a device with none of them.
    /// Formats already measured are forgotten.
    #[doc(hidden)]
    pub fn gpu_probe_stencil_as_if(
        &mut self,
        every_bit: bool,
        front_for_both: bool,
        nothing: bool,
    ) {
        self.gpu.probe_as_if = AsIf {
            every_bit,
            front_for_both,
            nothing,
        };
        self.gpu.stencil_masks.clear();
    }

    /// Measure `format`, and keep the answer.
    pub(crate) fn gpu_probe_stencil_masks(&mut self, format: PixelFormat) -> Result<()> {
        self.alive()?;
        // A recording dropped and not yet given up is given up first, so
        // that it is not what is set aside and taken up again.
        self.gpu_reap();
        // The recording that asked, if one did, is set aside: the probe is
        // a recording, and there is one at a time.
        self.gpu.suspend();
        self.gpu.probing = true;
        let mut kit = Kit::default();
        let measured = self.gpu_draw_stencil_probe(format, &mut kit);
        // Its own submission is over or was never made, and each of these
        // is released at once; or it timed out, and each is kept for it
        // like anything else destroyed in use. The program goes before the
        // shaders it is of.
        if let Some(program) = kit.program.take() {
            self.gpu_destroy_program(program);
        }
        for shader in kit.shaders.drain(..) {
            self.gpu_destroy_shader(shader);
        }
        for texture in kit.textures.drain(..) {
            self.gpu_destroy_texture(texture);
        }
        if let Some(buffer) = kit.buffer.take() {
            self.gpu_destroy_buffer(buffer);
        }
        self.gpu.probing = false;
        self.gpu.resume();
        let measured = match measured {
            Ok(measured) => measured,
            // Nothing is known, and the next draw to ask may find out: a
            // queue that did not finish in time, a device lost or out of
            // memory.
            Err(e @ (Error::Timeout { .. } | Error::DeviceLost | Error::OutOfMemory { .. })) => {
                return Err(e)
            }
            // The device will not be set up for the probe, and would not
            // the next time either: a target of the format refused, a
            // program too many. Kept as both faults, so that the draws are
            // refused once and for a reason, not failed every time with an
            // error about a texture the caller never made.
            Err(_) => StencilMasks {
                masked: false,
                per_face: false,
            },
        };
        self.gpu.stencil_masks.insert(format, measured);
        Ok(())
    }

    /// Draw the probe into a target of `format`, and read what it left.
    fn gpu_draw_stencil_probe(
        &mut self,
        format: PixelFormat,
        kit: &mut Kit,
    ) -> Result<StencilMasks> {
        let vertex = self.gpu_create_shader(
            ShaderStage::Vertex,
            &words(include_bytes!("probe/flat.vert.spv")),
            "main",
        )?;
        kit.shaders.push(vertex);
        let fragment = self.gpu_create_shader(
            ShaderStage::Fragment,
            &words(include_bytes!("probe/flat.frag.spv")),
            "main",
        )?;
        kit.shaders.push(fragment);
        let program = self.gpu_create_program(
            &kit.shaders[0],
            &kit.shaders[1],
            VertexLayout {
                buffers: vec![VertexBufferLayout {
                    binding: 0,
                    stride: 28,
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
                        format: VertexFormat::Float4,
                        offset: 12,
                    },
                ],
            },
            Vec::new(),
        )?;
        let program = kit.program.insert(program);

        let (width, height) = (CELL * CELLS, CELL);
        let mut color = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, width, height);
        color.render_target = true;
        let color = self.gpu_create_texture(&color)?;
        kit.textures.push(color);
        let mut stencil = TextureDescriptor::sampled(format, width, height);
        stencil.storage = StorageMode::DeviceTransient;
        stencil.ty = TextureType::Texture2D;
        stencil.render_target = true;
        stencil.shader_read = false;
        let stencil = self.gpu_create_texture(&stencil)?;
        kit.textures.push(stencil);
        let (color, stencil) = (&kit.textures[0], &kit.textures[1]);

        let bytes = vertices();
        let mut buffer = self.gpu_create_buffer(StorageMode::HostVisible, bytes.len() as u64)?;
        let written = self.gpu_write_buffer(&mut buffer, 0, &bytes);
        let buffer = kit.buffer.insert(buffer);
        written?;

        // A mark writes the reference wherever it draws; an ask draws white
        // where the stencil equals what it asks for.
        let as_if = self.gpu.probe_as_if;
        let mark = |front: u32, back: u32| {
            let mut state = DrawState::default();
            for (face, mask) in [
                (&mut state.stencil_front, front),
                (&mut state.stencil_back, back),
            ] {
                face.depth_stencil_pass = StencilOperation::SetToReferenceValue;
                face.write_mask = mask;
            }
            if as_if.every_bit {
                state.stencil_front.write_mask = !0;
                state.stencil_back.write_mask = !0;
            }
            if as_if.front_for_both {
                state.stencil_back.write_mask = state.stencil_front.write_mask;
            }
            if as_if.nothing {
                state.stencil_front.write_mask = 0;
                state.stencil_back.write_mask = 0;
            }
            state
        };
        let mut ask = DrawState::default();
        ask.stencil_front.compare = CompareFunction::Equal;
        ask.stencil_back = ask.stencil_front;
        // Each cell: what marks it, by shape and masks, and what is asked.
        let whole_mask = mark(!0, !0);
        let partial = mark(4, 4);
        let two_faced = mark(4, 1);
        let cells: [(&[(u32, &DrawState)], u32); CELLS as usize] = [
            // That the probe sees anything: 5 is written and 5 is found.
            (&[(LEFT, &whole_mask)], REFERENCE),
            // Through a mask of 4, the 5 written leaves 4.
            (&[(LEFT, &partial)], 4),
            // A half wound each way, front through 4 and back through 1:
            // one half holds 4 and the other 1, whichever way round the
            // device has the faces.
            (&[(LEFT, &two_faced), (RIGHT_BACKWARDS, &two_faced)], 4),
            (&[(LEFT, &two_faced), (RIGHT_BACKWARDS, &two_faced)], 1),
        ];

        let mut encoder = self.gpu_begin()?;
        let recorded = (|| {
            self.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(color, [0.0, 0.0, 0.0, 1.0])],
                    depth_stencil: Some(DepthStencilAttachment::transient(stencil)),
                },
            )?;
            for (cell, (marks, asked)) in cells.iter().enumerate() {
                let x = cell as u32 * CELL;
                let draws = marks
                    .iter()
                    .map(|(first, state)| (*first, *state, REFERENCE))
                    .chain([(WHOLE, &ask, *asked)]);
                for (first, state, stencil_reference) in draws {
                    self.gpu_draw(
                        &mut encoder,
                        &Draw {
                            program,
                            state,
                            vertex_buffers: &[VertexBufferBinding {
                                binding: 0,
                                buffer,
                                offset: 0,
                            }],
                            indices: None,
                            uniforms: &[],
                            textures: &[],
                            viewport: Some(Viewport {
                                x: x as f32,
                                y: 0.0,
                                width: CELL as f32,
                                height: CELL as f32,
                                min_depth: 0.0,
                                max_depth: 1.0,
                            }),
                            scissor: Some(Scissor {
                                x,
                                y: 0,
                                width: CELL,
                                height: CELL,
                            }),
                            stencil_reference,
                            first,
                            count: 6,
                            instance_count: 1,
                        },
                    )?;
                }
            }
            self.gpu_end_pass(&mut encoder)
        })();
        if let Err(e) = recorded {
            self.gpu_discard(encoder);
            return Err(e);
        }
        self.gpu_submit(encoder)?;
        let pixels = self.gpu_read_texture(color, 0, 0)?;

        // The left and the right of each cell, a row in from the edge.
        let white = |cell: u32, right: bool| {
            let x = cell * CELL + if right { CELL - 1 } else { 0 };
            pixels
                .get(((width + x) * 4) as usize)
                .is_some_and(|red| *red > 127)
        };
        let sides = |cell: u32| (white(cell, false), white(cell, true));
        if sides(0) != (true, false) {
            // The probe does not see what it draws, a read that came back
            // short among the ways, so nothing it sees says anything. Taken
            // as both faults: refusing costs a clear error, and the
            // alternative is a wrong picture.
            return Ok(StencilMasks {
                masked: false,
                per_face: false,
            });
        }
        let masked = sides(1) == (true, false);
        let per_face = !masked
            || matches!(
                (sides(2), sides(3)),
                ((true, false), (false, true)) | ((false, true), (true, false))
            );
        Ok(StencilMasks { masked, per_face })
    }
}
