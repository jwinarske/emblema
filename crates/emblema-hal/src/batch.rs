//! Draws accumulated for one submission.
//!
//! A batch is a declarative description of a scene: shared geometry plus a
//! list of draws over it. Backends are handed the whole thing rather than a
//! stream of recording calls, which lets each decide how to realize it — a
//! Vulkan backend binds pipelines only where they change, and a record-and-
//! replay backend can inspect the whole batch before touching any state.

use crate::clip_bands::{self, pixels, Shape};
use crate::material::ColorFilter;
use crate::{BlendMode, Error, Extent2D, Material, Result, Scissor};

/// What a draw does with the stencil buffer.
///
/// # Why the stencil holds a depth rather than a mask
///
/// The obvious encoding gives each clip a bit, which caps nesting at eight and
/// makes intersecting two clips a per-bit affair. Storing the *nesting depth*
/// instead lets a clip stack of any size fit in the same eight bits, and makes
/// the test a single comparison: content belongs to depth `d` and draws where
/// the stencil holds `d`, which is true only where every clip down to that
/// depth admitted the pixel.
///
/// It also makes undoing a clip a local operation. Because a stack unwinds in
/// the order it was built, no pixel can hold more than the depth being left, so
/// stepping back is a decrement rather than a recomputation from the remaining
/// clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ClipRole {
    /// Draw color where the stencil already matches. Leaves the stencil alone.
    #[default]
    Content,
    /// Narrow the clip: step the stencil forward where it matches and this draw
    /// covers. Writes no color.
    ///
    /// The geometry must be a triangulation of the clip region rather than an
    /// overlapping set, since a pixel covered twice would step forward twice
    /// and stop matching anything. The fill tessellator produces exactly that,
    /// which is what lets this be a plain increment instead of the parity trick
    /// an overlapping fan would need.
    Narrow,
    /// Widen the clip back: step the stencil back where it matches. Writes no
    /// color.
    Widen,
}

impl ClipRole {
    /// Whether this role writes to the color attachment.
    pub const fn writes_color(self) -> bool {
        matches!(self, Self::Content)
    }

    /// Whether this role modifies the stencil.
    pub const fn writes_stencil(self) -> bool {
        !matches!(self, Self::Content)
    }
}

/// The stencil state one draw needs.
///
/// `reference` is what the stencil is compared against, stated directly rather
/// than derived from a nesting depth, so the HAL needs no notion of a clip
/// stack: a narrowing draw compares against the depth it is leaving and a
/// widening draw against the one it is leaving behind, and which is which is
/// the recorder's business.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ClipState {
    pub reference: u32,
    pub role: ClipRole,
}

impl ClipState {
    /// Content outside any clip, which needs no stencil at all.
    pub const UNCLIPPED: Self = Self {
        reference: 0,
        role: ClipRole::Content,
    };

    pub const fn content(reference: u32) -> Self {
        Self {
            reference,
            role: ClipRole::Content,
        }
    }

    pub const fn narrow(from: u32) -> Self {
        Self {
            reference: from,
            role: ClipRole::Narrow,
        }
    }

    pub const fn widen(from: u32) -> Self {
        Self {
            reference: from,
            role: ClipRole::Widen,
        }
    }

    /// Whether this needs a stencil attachment to mean anything.
    pub const fn needs_stencil(self) -> bool {
        self.reference != 0 || self.role.writes_stencil()
    }
}

/// One vertex: where it is, and where it reads from.
///
/// # Why every vertex carries texture coordinates
///
/// Most geometry here does not need them — a solid fill and a gradient both
/// locate themselves from the interpolated clip position. A glyph run does: a
/// run is many quads reading different parts of one atlas, and a material is
/// per draw, so coordinates carried in the paint would mean a draw per glyph.
/// Text is the highest draw-count content there is, so that is the wrong place
/// to spend.
///
/// The cost is eight bytes on every vertex, including the ones that ignore
/// them. The alternative — a second vertex format and a second pipeline for
/// text — spends more in pipeline state and in the code that has to decide
/// which of two shapes a batch is in, to save memory on the geometry that is
/// already the cheapest to store.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Vertex {
    /// Homogeneous clip position: the point as the recorder produced it,
    /// *before* the rasterizer divides.
    ///
    /// `w` is one for everything an affine transform placed, which is nearly
    /// everything, and the third float is what lets a transform with
    /// perspective say anything at all — there is no two-component form of a
    /// point that has been divided by a quantity varying across the triangle.
    ///
    /// Carrying it undivided rather than dividing on the way here buys two
    /// things beyond the mapping itself. The rasterizer clips against the plane
    /// where `w` reaches zero, so geometry crossing the vanishing line is cut
    /// there by the hardware instead of arriving as coordinates on both sides
    /// of infinity. And every varying beside this one — texture coordinates
    /// most of all — is then interpolated perspective-correctly, which is the
    /// difference between a textured quad seen at an angle and the diagonal
    /// seam that affine interpolation puts across it.
    pub position: [f32; 3],
    /// Where in a sampled texture this vertex reads, if the material samples
    /// one. Zero where it does not, which costs nothing to interpolate.
    pub uv: [f32; 2],
    /// A color multiplied into whatever the material produced, **premultiplied**.
    ///
    /// A plain fill's own color, so that fills of different colors are one
    /// draw ([`Batch::join_draws`]); a caller's for a mesh; and otherwise
    /// opaque white, the identity. Sixteen bytes per vertex: at fifty thousand vertices a
    /// frame, which is a great deal of two-dimensional geometry, that is under
    /// fifty megabytes a second against a tiler already spending ten times
    /// that on the framebuffer alone. A second vertex layout and a second
    /// pipeline would save it and cost a permanent split in the batch model,
    /// which is the wrong trade at this magnitude.
    ///
    /// Premultiplied rather than straight because it is interpolated across a
    /// triangle, and interpolating straight color between vertices whose alpha
    /// differs gives a color no point on the edge actually has.
    pub color: [f32; 4],
}

impl Vertex {
    pub const fn new(position: [f32; 2], uv: [f32; 2]) -> Self {
        Self::projected([position[0], position[1], 1.0], uv)
    }

    /// A vertex that samples nothing.
    pub const fn at(position: [f32; 2]) -> Self {
        Self::new(position, [0.0, 0.0])
    }

    /// A vertex whose position is already homogeneous.
    ///
    /// The form a transform carrying perspective produces. [`Self::new`] is
    /// this with a `w` of one, which is what an affine always gives, and is why
    /// the ordinary constructors did not have to change when the third float
    /// arrived.
    pub const fn projected(position: [f32; 3], uv: [f32; 2]) -> Self {
        Self {
            position,
            uv,
            color: WHITE,
        }
    }

    /// A homogeneous vertex that samples nothing.
    pub const fn at_projected(position: [f32; 3]) -> Self {
        Self::projected(position, [0.0, 0.0])
    }

    /// The same vertex, tinted.
    ///
    /// `color` is premultiplied; see [`Self::color`].
    pub const fn with_color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }
}

/// The color that changes nothing when multiplied in.
const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// One draw within a batch.
#[derive(Debug, Clone)]
pub struct BatchDraw {
    pub first_index: u32,
    pub index_count: u32,
    /// What the draw is filled with, before its vertices' colors multiply it:
    /// for most plain fills opaque white, their color being on them (see
    /// [`Batch::push_mesh_tinted`] for which).
    pub material: Material,
    /// A function applied to the material's color before the blend.
    ///
    /// Beside the material rather than inside it, for the same reason the
    /// blend mode is: it applies to every kind of material equally and belongs
    /// to none of them. It is packed into the same uniform the material is,
    /// because the shader reads one block per draw.
    pub filter: ColorFilter,
    pub blend: BlendMode,
    /// The region of the target this draw may write to.
    ///
    /// `None` is the whole target. It is distinct from a rectangle that happens
    /// to cover the target so a backend can tell "this draw was never clipped"
    /// from "this draw's clip works out to everything", and skip the state
    /// change in the first case without having to know the target's size.
    ///
    /// Independent of [`Self::stencil`], and both apply. An axis-aligned clip
    /// stays here even where a stencil is already in play, because a scissor is
    /// exact and costs nothing while a stencil pass costs a draw.
    pub clip: Option<Scissor>,
    /// What this draw does with the stencil buffer.
    pub stencil: ClipState,
    /// How a color the caller attached to a vertex or a sprite combines with
    /// what the material produced.
    ///
    /// [`BlendMode::Modulate`] multiplies them, which is what every draw did
    /// before this existed and is what a paint with no per-vertex color wants:
    /// white is the identity under it. Distinct from [`Self::blend`], which is
    /// how the result then reaches the target -- these two colors are both in
    /// the shader, so this one needs no extension and every mode is available.
    pub tint_blend: BlendMode,
    /// Scales what the tint blend produced, before any color filter.
    ///
    /// Where a paint's opacity goes when the draw blends a color of its own
    /// into it: upstream fades a mesh or an atlas after the blend, by the
    /// paint's alpha, so a sprite over its color under `SrcOver` fades as one
    /// rather than showing its color through a sprite faded first. One for
    /// every draw that carries no such color, and under `Modulate` the two
    /// orders are the same product.
    pub opacity: f32,
    /// Read the paint at this draw's texture coordinates rather than at the
    /// position of the fragment.
    ///
    /// A property of the geometry rather than of the material, which is why it
    /// is here: a mesh that states a coordinate per vertex has said where each
    /// one sits in the paint's space, and there is nothing left to derive. An
    /// image already worked this way and had its own material for it; this is
    /// what lets a gradient or a caller's program do the same.
    ///
    /// False everywhere else, and it costs those draws nothing: the flag lands
    /// in a slot no material that could set it uses, and the shader's select
    /// is one instruction on a value it has already computed.
    pub paint_at_texture_coords: bool,
    /// A texture holding what is under this draw, for an advanced blend mode
    /// the device cannot do in its blend unit.
    ///
    /// Without `VK_EXT_blend_operation_advanced` or its GLES counterpart no
    /// combination of blend factors expresses `multiply` through `luminosity`,
    /// and such a draw was refused. Given what is beneath it, the shader
    /// computes the mode itself -- `blend_tint`, which has every one -- and the
    /// draw replaces what it covers with the result, or for one of `pieces` the
    /// blend unit adds what shows through it. The canvas makes the
    /// texture by cutting its pass, as a backdrop does, and names its slot
    /// here; the texture covers the same pixels as the target, so the shader
    /// reads the texel under the fragment and needs no mapping.
    ///
    /// `None` for every other draw, which blends as it always did.
    pub destination: Option<u32>,
    /// With [`Self::destination`]: the part of the target the texture holds.
    /// `None` is a texture of the target's own size and place.
    pub destination_region: Option<DestinationRegion>,
    /// Where on the dither's tile the pass this is drawn in starts: its
    /// corner's pixels past a multiple of eight, across and down. See
    /// [`Batch::set_dither_from`].
    pub dither_from: [u8; 2],
    /// With [`Self::destination`]: whether the draw's pieces can give one pixel
    /// different colors, its vertices carrying texture coordinates or colors,
    /// as a glyph run's do. Such a draw is composited by the blend unit
    /// (`unit_blend`), so that where a later piece is transparent an earlier
    /// one stays (#504). Without either a color is its place's alone, and the
    /// shader writes the whole result, once however often the draw covers a
    /// pixel: a translucent stroke that crosses itself is no darker there.
    pub pieces: bool,
    /// Whether the blend unit takes the mode's factors for an opaque
    /// destination ([`BlendMode::factors_on_opaque`]), which the recorder said
    /// this draw has ([`Batch::set_onto_opaque`]). Only ever set where the
    /// mode has no others and the draw reads no destination.
    pub onto_opaque: bool,
    /// Where the space this draw was recorded against has its origin, in the
    /// target's pixels, in place of the offset of the pass's own viewport
    /// ([`crate::PassDescriptor::viewport`]); the extent is the pass's. For a
    /// target that several pictures share, each in a place of its own
    /// ([`Batch::place`]). `None` is where the pass puts it.
    pub offset: Option<[i32; 2]>,
}

impl BatchDraw {
    /// The whole pixels this draw certainly covers, where that is knowable exactly.
    ///
    /// `None` unless the geometry is a quad standing on its own bounding box: four
    /// vertices at the four corners, six indices forming two triangles that share the
    /// quad's diagonal. That is what an axis-aligned rectangle fill tessellates to, and
    /// it is the one shape whose covered area is its bounding box rather than something
    /// strictly inside it. Everything else -- a rotated rectangle, a path, a stroke, a
    /// glyph run -- is refused rather than approximated, because the answer is used to
    /// stop drawing something underneath and a rectangle too large leaves a hole in the
    /// frame.
    ///
    /// Every test here is discrete, with no tolerance anywhere. A quad one part in ten
    /// thousand short of its bounding box would pass an area comparison and leave a
    /// sub-pixel notch, and at four samples a notch is a visible seam. Exact corners or
    /// nothing.
    ///
    /// Two triangles sharing a *side* rather than the diagonal are refused too. They
    /// have six indices over four vertices and cover half the box, so nothing short of
    /// looking at which pair is shared tells them apart.
    ///
    /// The positions are homogeneous clip coordinates, so this converts. `w` must be
    /// exactly one on all four vertices, which refuses perspective rather than dividing
    /// by a quantity that varies across the quad, and the normalized range maps onto the
    /// target with y running downward -- the orientation [`Scissor`] fixes and that both
    /// backends already agree on. [`Scissor::covered_device_bounds`] then rounds inward.
    pub fn covered(
        &self,
        vertices: &[Vertex],
        indices: &[u32],
        extent: Extent2D,
    ) -> Option<Scissor> {
        if self.index_count != 6 {
            return None;
        }
        let first = self.first_index as usize;
        let six = indices.get(first..first.checked_add(6)?)?;
        let (left, right) = (&six[..3], &six[3..]);
        // Each triangle names three distinct vertices, or it has no area.
        for tri in [left, right] {
            if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
                return None;
            }
        }
        // Two shared vertices, which is what sharing an edge means.
        let mut both = left.iter().filter(|i| right.contains(i));
        let (Some(&one), Some(&two), None) = (both.next(), both.next(), both.next()) else {
            return None;
        };
        // So the right one has a single corner that the left has not.
        let other = right.iter().find(|i| !left.contains(i))?;
        let distinct = [left[0], left[1], left[2], *other];

        let at = |index: u32| -> Option<[f32; 2]> {
            let v = vertices.get(index as usize)?;
            // Affine only. A perspective quad's covered region is not its bounding box.
            (v.position[2] == 1.0).then_some([v.position[0], v.position[1]])
        };
        let mut corners = [[0.0f32; 2]; 4];
        for (slot, &index) in corners.iter_mut().zip(&distinct) {
            *slot = at(index)?;
        }

        let fold = |f: fn(f32, f32) -> f32, axis: usize, seed: f32| {
            corners.iter().map(|c| c[axis]).fold(seed, f)
        };
        let min_x = fold(f32::min, 0, f32::INFINITY);
        let max_x = fold(f32::max, 0, f32::NEG_INFINITY);
        let min_y = fold(f32::min, 1, f32::INFINITY);
        let max_y = fold(f32::max, 1, f32::NEG_INFINITY);

        // Every corner at one extreme in each axis, and all four combinations present.
        // A quad with three corners on its box and the fourth inside passes neither.
        let quadrant = |c: [f32; 2]| -> Option<usize> {
            let east = if c[0] == min_x {
                false
            } else if c[0] == max_x {
                true
            } else {
                return None;
            };
            let south = if c[1] == min_y {
                false
            } else if c[1] == max_y {
                true
            } else {
                return None;
            };
            Some(usize::from(east) + 2 * usize::from(south))
        };
        let mut seen = [false; 4];
        for &c in &corners {
            seen[quadrant(c)?] = true;
        }
        if !seen.iter().all(|&s| s) {
            return None;
        }

        // The shared pair must be opposite corners. Sharing a side leaves both triangles
        // on one half of the quad.
        let a = quadrant(at(one)?)?;
        let b = quadrant(at(two)?)?;
        if a + b != 3 {
            return None;
        }

        // `viewport_projection` is `x * 2/w - 1` across and `1 - y * 2/h` down, so clip
        // space runs left to right with the target but *bottom to top against it*: a
        // clip y of +1 is the target's first row. Inverting that mapping swaps which end
        // is the minimum, and getting it backwards is not a subtle failure -- it mirrors
        // every culled region vertically, which showed as a card's shadow landing above
        // the card instead of below it.
        let across = |v: f32| (v + 1.0) * 0.5 * extent.width as f32;
        let down = |v: f32| (1.0 - v) * 0.5 * extent.height as f32;
        let min = [across(min_x), down(max_y)];
        let max = [across(max_x), down(min_y)];
        let covered = Scissor::covered_device_bounds(min, max, extent);
        Some(match self.clip {
            Some(clip) => covered.intersect(clip),
            None => covered,
        })
    }

    /// Whether writing this draw's pixels twice gives what writing them once gives.
    ///
    /// The condition for splitting a draw into several, and it is not the same question
    /// as [`Self::occludes`]. That one asks whether a draw hides what is under it; this
    /// asks whether it is safe to draw *overlapping* copies of it -- which matters
    /// because a driver may write a pixel outside the scissor it was given.
    ///
    /// **Measured, not hypothetical.** lavapipe on Mesa 25.2.8 and 15.0.6 writes the
    /// pixel to the left of a scissor at half coverage when the pass is multisampled;
    /// 26.1.7, RADV and PanVK are clean. `public_api.rs` probes for it. Where it happens,
    /// two pieces of one draw overlap by a column -- and a translucent draw blends there
    /// twice, which reads 90 against 121 on a half-transparent wash under an opaque bar.
    /// An opaque one writes the same color twice and cannot tell.
    ///
    /// So a draw splits only where a second write is a no-op: `Src` replaces whatever the
    /// alpha, and `SrcOver` replaces only where the source is opaque -- which means the
    /// material, the absence of a color filter, an identity tint, and the vertex colors
    /// the tint multiplies in, all four.
    pub fn splits_safely(&self, vertices: &[Vertex], indices: &[u32]) -> bool {
        if self.filter != ColorFilter::None
            || self.tint_blend != BlendMode::Modulate
            || self.opacity < 1.0
        {
            return false;
        }
        // Written twice, the same; and a plain fill's alpha is on its vertices.
        if self.blend == BlendMode::Src {
            return true;
        }
        // Premultiplied, and interpolated across the triangle -- so a single translucent
        // corner makes part of the draw translucent however opaque its material is.
        let first = self.first_index as usize;
        let count = self.index_count as usize;
        let Some(range) = indices.get(first..first.saturating_add(count)) else {
            return false;
        };
        for &index in range {
            match vertices.get(index as usize) {
                Some(v) if v.color[3] >= 1.0 => {}
                _ => return false,
            }
        }
        match self.blend {
            // `VertexGradient` shades opaque white, and the tint above is
            // `Modulate`, so the result's alpha *is* the vertex alpha -- which
            // the loop has just checked. `Material::is_opaque` cannot say so:
            // it answers about the material alone, and the colors are not
            // there. Without this a vertex-interpolated gradient is never
            // split, so the wash under an interface paints every pixel the
            // panels cover.
            BlendMode::SrcOver => {
                self.material.is_opaque() || matches!(self.material, Material::VertexGradient)
            }
            _ => false,
        }
    }

    /// Whether this draw may be moved ahead of earlier draws it covers.
    ///
    /// A draw that answers yes replaces every sample it touches, so nothing
    /// underneath it can show through and the painter's-order guarantee this
    /// batch otherwise relies on does not apply to it. That is what makes an
    /// opaque reordering possible: `docs/non-parity.md` 21 has the measurement,
    /// and on both boards here the covered part of a frame's background is
    /// around forty per cent of the frame.
    ///
    /// **Conservative on purpose, and every condition below is load-bearing.** A
    /// wrong yes is not a slow frame, it is a wrong picture -- a background
    /// showing through where it should not, or showing when it should not -- so
    /// each test is for a property that can be read off the draw rather than
    /// reasoned about, and anything this cannot prove answers no.
    ///
    /// Two kinds are admitted, both unclipped. One is an opaque fill, by the
    /// tests that follow; the other comes after them.
    ///
    /// - **`Material::Solid` with an opaque alpha, and nothing else.** A solid
    ///   fill takes its coverage from the rasterizer, so a sample is either
    ///   inside the geometry or outside it and there is no partial result. The
    ///   analytic materials are the case this exists to exclude:
    ///   `RoundedRect`, `Ellipse` and `RoundedRectBlur` compute coverage in the
    ///   shader and blend it, so an *opaque* color still leaves a soft edge, and
    ///   writing depth there would hide the background behind a half-covered
    ///   pixel. Gradients and images could be opaque and are refused anyway:
    ///   proving it means reading every stop or every texel.
    /// - **Alpha at or above one.** Premultiplied and straight color agree
    ///   there, so the form the material carries does not have to be known.
    /// - **`Src` or `SrcOver`.** Both put an opaque source through unchanged.
    ///   Every other mode reads the destination, which is the thing being
    ///   reordered away.
    /// - **No color filter.** A matrix or a blend filter can take alpha below
    ///   one after the material produced it.
    /// - **`Modulate` tinting.** Its alpha is the product of the material's
    ///   and the vertices'; another mode is a second color this cannot see.
    /// - **Every vertex opaque.** A vertex color multiplies the material, so a
    ///   translucent one makes a translucent draw out of an opaque material
    ///   -- and `Material::Solid` is exactly the pairing `draw_vertices`
    ///   produces for a caller's mesh, and a plain fill's own color is on its
    ///   vertices too ([`Batch::push_mesh_tinted`]). This is why the vertex
    ///   buffer is a parameter: the material cannot answer it, and the draw
    ///   does not hold it.
    ///
    /// The other kind is one the shader blends and the blend unit writes in
    /// place (`replaces`), whatever its material, color or mode. What is under
    /// it has its part in the result already, by the copy the shader read, and
    /// every pixel the geometry covers is written with that result, a shape's
    /// empty corners too.
    ///
    /// - **Unclipped, both.** A `Narrow` or `Widen` draw writes the stencil rather
    ///   than color and is sequencing, not content. A clipped `Content` draw
    ///   writes color but depends on stencil state that the draws around it
    ///   establish, so moving it past them would change what it is clipped to.
    ///
    /// Antialiasing does not appear here, and that is the point rather than an
    /// omission. It is multisampling in this renderer -- `Canvas::pass_samples`
    /// raises the whole pass's sample count and no draw blends its own coverage
    /// -- so an opaque solid fill is binary at every sample whether the pass is
    /// multisampled or not, which is exactly the case a depth test is built for.
    /// A renderer that antialiased by blending coverage could not use this
    /// predicate at all.
    pub fn occludes(&self, vertices: &[Vertex], indices: &[u32]) -> bool {
        // Last, because it is the only test here that reads a buffer.
        self.may_occlude() && (self.replaces() || self.vertices_are_opaque(vertices, indices))
    }

    /// Whether the shader blends this draw with a copy of what is under it and
    /// what it writes replaces each pixel it covers, whatever the alpha.
    ///
    /// Not where the blend unit adds what shows through ([`Self::pieces`]), nor
    /// for a caller's program, which can discard a pixel.
    fn replaces(&self) -> bool {
        self.shader_blend().is_some() && self.unit_blend() == BlendMode::Src
    }

    /// [`Self::occludes`] but for the vertices' colors.
    fn may_occlude(&self) -> bool {
        self.stencil == ClipState::UNCLIPPED
            && (self.replaces()
                || matches!(self.blend, BlendMode::Src | BlendMode::SrcOver)
                    && self.filter == ColorFilter::None
                    && self.tint_blend == BlendMode::Modulate
                    && self.opacity >= 1.0
                    && !self.paint_at_texture_coords
                    && matches!(self.material, Material::Solid(color) if color[3] >= 1.0))
    }

    /// Whether every vertex this draw names is opaque, so that an opaque
    /// material multiplied by their colors is as well.
    ///
    /// A draw naming a vertex or an index that is not there answers no. That
    /// cannot happen in a batch this crate built, and a predicate whose wrong
    /// answer is a wrong picture does not get to assume it.
    fn vertices_are_opaque(&self, vertices: &[Vertex], indices: &[u32]) -> bool {
        let first = self.first_index as usize;
        let Some(end) = first.checked_add(self.index_count as usize) else {
            return false;
        };
        let Some(range) = indices.get(first..end) else {
            return false;
        };
        range
            .iter()
            .all(|&i| vertices.get(i as usize).is_some_and(|v| v.color[3] >= 1.0))
    }

    /// Whether `next` is the rest of this draw: its triangles come right
    /// after, and nothing else differs. See [`Batch::join_draws`].
    fn goes_on_in(&self, next: &Self) -> bool {
        self.first_index.checked_add(self.index_count) == Some(next.first_index)
            && self.destination.is_none()
            && next.destination.is_none()
            && (self.onto_opaque || !self.blend.needs_advanced_equation())
            && self.blend == next.blend
            && self.clip == next.clip
            && self.stencil == next.stencil
            && self.filter == next.filter
            && self.tint_blend == next.tint_blend
            && self.opacity == next.opacity
            && self.paint_at_texture_coords == next.paint_at_texture_coords
            && self.onto_opaque == next.onto_opaque
            && self.offset == next.offset
            && self.dither_from == next.dither_from
            // Last, as the one that can be long to compare.
            && self.material == next.material
    }

    /// Whether the draw is dithered and its pass starts off the dither's tile.
    fn places_dither(&self) -> bool {
        self.dither_from != [0; 2] && self.material.dithers()
    }

    /// The parts of the built-in shader this draw needs, which a backend keys
    /// its pipeline by.
    ///
    /// A filter counts when there is one, whatever it does: the shader tells
    /// none from the rest by its code alone, and an identity matrix is still a
    /// matrix it applies. The tint blend counts when it is anything but
    /// `Modulate`, the mode the shader handles without the blend function.
    /// A caller's program replaces the fragment stage, so for one only the
    /// material counts, and every such draw asks for the same variant.
    pub fn shader_variant(&self) -> crate::ShaderVariant {
        let material = self.material.variant();
        if material == crate::MaterialVariant::Runtime {
            return crate::ShaderVariant {
                material,
                filters: false,
                tint_blends: false,
                reads_destination: false,
                places_dither: false,
            };
        }
        // The gradient shader reads a gradient at the fragment's position
        // only; one read at a mesh's coordinates is the core's.
        let material =
            if material == crate::MaterialVariant::Gradient && self.paint_at_texture_coords {
                crate::MaterialVariant::Core
            } else {
                material
            };
        crate::ShaderVariant {
            material,
            filters: !matches!(self.filter, ColorFilter::None),
            tint_blends: self.tint_blend != BlendMode::Modulate,
            reads_destination: self.destination.is_some(),
            places_dither: self.places_dither(),
        }
    }

    /// The mode the built-in shader blends this draw by, against what is under
    /// it: `None` for a draw the blend unit blends, and for a caller's program.
    ///
    /// A backend keys its pipeline by it beside [`Self::shader_variant`], and
    /// builds the pipeline with that mode alone. With every mode in one shader
    /// a Raspberry Pi 5 ran nearly all of them for each pixel.
    pub fn shader_blend(&self) -> Option<BlendMode> {
        (self.destination.is_some() && self.material.variant() != crate::MaterialVariant::Runtime)
            .then_some(self.blend)
    }

    /// Whether this is a gradient of two stops that the gradient variant
    /// ([`crate::MaterialVariant::Gradient`]) draws, which most gradients are.
    ///
    /// A backend keys its pipeline by it beside [`Self::shader_variant`], and
    /// builds the pipeline for two stops alone: a Raspberry Pi 5 ran what a
    /// third and a fourth need for every pixel, a third of what it ran. Not for
    /// one the shader blends with what is under it, whose pipelines are one for
    /// each mode already.
    pub fn draws_two_stops(&self) -> bool {
        self.destination.is_none()
            && !self.paint_at_texture_coords
            && self.material.variant() == crate::MaterialVariant::Gradient
            && matches!(
                &self.material,
                Material::LinearGradient { stops, .. } | Material::RadialGradient { stops, .. }
                    if stops.len() == 2
            )
    }

    /// Every texture slot this draw samples, in binding order: the material's,
    /// and its destination in the second place where it reads one.
    ///
    /// The second place because a built-in material uses the first alone, and
    /// a layout already carries the others for a caller's program. Such a program
    /// gets no destination bound: its fragment stage is the caller's, and
    /// nothing in it would read one.
    pub fn texture_slots(&self) -> [Option<u32>; crate::MAX_EFFECT_TEXTURES] {
        let mut slots = self.material.texture_slots();
        if self.destination.is_some() && self.material.variant() != crate::MaterialVariant::Runtime
        {
            slots[1] = self.destination;
        }
        slots
    }

    /// Whether the shader leaves what shows through the draw for the blend unit
    /// to add. Only for an advanced mode, whose result has the alpha that
    /// source-over then gives the right share by.
    fn adds_what_shows(&self) -> bool {
        self.destination.is_some() && self.pieces && self.blend.is_advanced()
    }

    /// The mode a backend's blend unit applies to this draw: its own, or for
    /// one that reads its destination and so blends in the shader, replacing
    /// what it covers, or source-over where its pieces can overlap
    /// ([`Self::pieces`]). A target the device cannot blend is written whatever
    /// this says.
    pub fn unit_blend(&self) -> BlendMode {
        if self.adds_what_shows() {
            BlendMode::SrcOver
        } else if self.destination.is_some() {
            BlendMode::Src
        } else {
            self.blend
        }
    }

    /// The uniform block this draw's shader reads.
    ///
    /// The material and the filter are packed together because the shader
    /// takes one block per draw, and separately here because they are separate
    /// things: a filter applies to any material, and a material knows nothing
    /// about being filtered.
    /// `target` is the format this draw is about to be written into, which
    /// only the backend knows: a recording is built without one, and the same
    /// recording is drawn into an eight-bit surface and a float one. It decides
    /// the dither, and nothing else here.
    ///
    /// It leaves [`TEXTURE_SIZE`](crate::material::layout::TEXTURE_SIZE) at
    /// zero, which an image or a mesh cannot be drawn with: a backend packs
    /// those through [`to_uniform_sampling`](Self::to_uniform_sampling). The
    /// same goes for a draw that reads its [`destination`](Self::destination):
    /// only there is its shader told whether to write the whole result.
    pub fn to_uniform(&self, target: crate::PixelFormat) -> [f32; crate::MATERIAL_FLOATS] {
        let mut out = self.material.to_uniform();
        // A caller's program owns the block up to its mapping, and the mapping
        // is the material's: nothing below is read by a fragment stage that is
        // not this renderer's. Written anyway, as it was until 0.4.4, they put
        // a filter code, a tint blend, a dither and an opacity over the
        // effect's last floats, and on a mesh a flag over its twenty-first.
        if self.material.variant() == crate::MaterialVariant::Runtime {
            return out;
        }
        self.filter.pack_into(&mut out);
        // The tint blend's code, and above it the draw's own mode where the
        // shader blends with the destination: the slot is full, a code is
        // below 32 (`BlendMode::code`), and the shader takes the two apart. A
        // backend builds the pipeline with the mode ([`Self::shader_blend`]),
        // and then this one is not read; it is for a shader given none.
        let destination_mode = self.shader_blend().map_or(0.0, BlendMode::code);
        out[crate::material::layout::FILTER_PARAMS + 1] =
            self.tint_blend.code() + 32.0 * destination_mode;
        out[crate::material::layout::OPACITY] = self.opacity;
        if self.paint_at_texture_coords {
            // `geometry.x`, which no gradient writes. See the field's own note
            // and the `paint_space` comment in the shader.
            out[crate::material::layout::GEOMETRY] = 1.0;
        }
        if let (Some(_), Some(region)) = (self.destination, self.destination_region) {
            let [x, y, size] = crate::material::layout::DESTINATION_REGION;
            out[x] = region.origin[0] as f32;
            out[y] = region.origin[1] as f32;
            out[size] = (region.extent.width + 4096 * region.extent.height) as f32;
        }
        let dither = crate::material::layout::DITHER;
        // Upstream's rate exactly: `kDitherRate` is 1/64 and is added to the
        // premultiplied color whatever the target is. That is a single constant
        // there because its values are encoded, so a quantization step is a
        // flat 1/255 wherever it stands -- and now for the same reason it is a
        // single constant here.
        //
        // Still zero for a target with no quantum to bridge. Half's precision
        // is relative, so there is no step to straddle and upstream's constant
        // would be noise added to a surface that had none.
        //
        // Zero for a material with no band to break, which is every one but a
        // gradient. That test was the shader's and is here now: it tested the
        // material kind, so a second route to the same picture under another
        // kind stopped dithering without saying so.
        out[dither] = if self.material.dithers() && target.quantization_step() > 0.0 {
            1.0 / 64.0
        } else {
            0.0
        };
        if self.places_dither() {
            for (at, start) in self.dither_from.into_iter().enumerate() {
                let slot = &mut out[crate::material::layout::DITHER_FROM + at];
                // A quarter is under what the flag beside this is told by.
                let held = if *slot == 0.0 { 0.25 } else { *slot };
                *slot = f32::from_bits(f32::to_bits(held) | u32::from(start));
            }
        }
        out
    }

    /// [`to_uniform`](Self::to_uniform), with what the shader has to know of
    /// the texture it samples: its size for an image or a mesh, and for a blur
    /// whether two taps may be one read.
    ///
    /// `texture_of` answers for a slot with the texture bound there, which
    /// only the backend knows. Every other material ignores it. A slot it
    /// cannot answer for leaves the size at zero, and the backend has already
    /// refused a batch that names a slot nobody supplied.
    ///
    /// See [`TEXTURE_SIZE`](crate::material::layout::TEXTURE_SIZE) for why the
    /// shader does not ask the texture itself.
    ///
    /// `blends` is whether the device blends into `target`
    /// ([`Capabilities::writes_without_blending`](crate::Capabilities::writes_without_blending)
    /// is its opposite). Where it doesn't, or the draw is not one of pieces, a
    /// draw that blends in the shader is told to give the whole result, as no
    /// blend unit adds the rest.
    pub fn to_uniform_sampling(
        &self,
        target: crate::PixelFormat,
        blends: bool,
        texture_of: impl Fn(u32) -> Option<SampledTexture>,
    ) -> [f32; crate::MATERIAL_FLOATS] {
        let mut out = self.to_uniform(target);
        if let Material::Image { slot, .. } | Material::Mesh { slot, .. } = &self.material {
            if let Some(texture) = texture_of(*slot) {
                let at = crate::material::layout::TEXTURE_SIZE;
                out[at] = texture.extent.width as f32;
                out[at + 1] = texture.extent.height as f32;
                if let Material::Image { source, .. } = &self.material {
                    let size = [out[at], out[at + 1]];
                    let bounds = &mut out[crate::material::layout::IMAGE_BOUNDS..][..4];
                    for axis in 0..2 {
                        // Half a texel in, and no further out than what is
                        // selected: for one under a texel, or flipped, the
                        // half texel leads outside it.
                        let half = 0.5 / size[axis];
                        let (from, to) = (source[axis], source[axis + 2]);
                        let (near, far) = (from + half, to - half);
                        bounds[axis] = near.min(far).max(from.min(to));
                        bounds[axis + 2] = near.max(far).min(from.max(to));
                    }
                }
            }
        }
        if let Material::Blur { slot, step, .. } = &self.material {
            if texture_of(*slot).is_some_and(|texture| texture.pairs_taps(*step)) {
                out[crate::material::layout::BLUR_PAIRS] = 1.0;
            }
        }
        // Above the two modes `to_uniform` packs there, each below 32. Not in a
        // caller's program, whose block this is not to write in.
        if !(blends && self.adds_what_shows())
            && self.destination.is_some()
            && self.material.variant() != crate::MaterialVariant::Runtime
        {
            out[crate::material::layout::FILTER_PARAMS + 1] += 1024.0;
        }
        out
    }
}

/// What a backend says of a texture a draw samples. See
/// [`BatchDraw::to_uniform_sampling`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampledTexture {
    pub extent: Extent2D,
    /// Whether the sampler blends between texels. Not where the device cannot
    /// filter the format
    /// ([`Capabilities::samples_nearest`](crate::Capabilities::samples_nearest)).
    pub filtered: bool,
}

impl SampledTexture {
    /// Whether two taps a `step` apart, in this texture's coordinates, can be
    /// one read between them: one texel along one axis, and as good as nothing
    /// along the other, which a quarter turn leaves a trace of.
    fn pairs_taps(&self, step: [f32; 2]) -> bool {
        const NEAR: f32 = 1e-3;
        let along = (step[0] * self.extent.width as f32).abs();
        let across = (step[1] * self.extent.height as f32).abs();
        let one = |texels: f32| (texels - 1.0).abs() < NEAR;
        self.filtered && ((one(along) && across < NEAR) || (one(across) && along < NEAR))
    }
}

/// Which part of a target a texture named by [`BatchDraw::destination`]
/// holds, where that is not the whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DestinationRegion {
    /// The target's pixel at the texture's first.
    pub origin: [i32; 2],
    pub extent: Extent2D,
}

impl DestinationRegion {
    /// The longest side one may have, which is what the shader is told it in.
    pub const MAX_SIDE: u32 = 4095;
}

/// Geometry and paint for a sequence of draws sharing one target.
///
/// Draws are kept in submission order rather than sorted by pipeline. Sorting
/// would cut pipeline binds, but 2D drawing is painter's-algorithm ordered:
/// reordering two overlapping draws changes which one ends up on top. Deciding
/// when a reorder is safe needs either overlap analysis or a depth buffer, and
/// that belongs to the layer that knows what the draws represent.
#[derive(Debug, Default, Clone)]
pub struct Batch {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    draws: Vec<BatchDraw>,
    /// For each draw, the box its vertices lie in, in clip space, or `None`
    /// where that is not known; see [`Self::reach_of`]. Taken as the
    /// vertices are pushed, so that knowing it later is not a walk over
    /// every index of the draw.
    reaches: Vec<Option<[f32; 4]>>,
    /// The slot holding what is under the draws to come, for those of them
    /// that blend by an advanced mode (`BatchDraw::destination`).
    destination: Option<u32>,
    /// Where `destination` holds only a part of the target, that part; see
    /// [`Self::read_destination_region`].
    part: Option<Part>,
    /// Where draws have written since a copy of the target was made, while
    /// one is being kept track of; see [`Self::note_copy`].
    since_copy: Option<SinceCopy>,
    /// Where the last draw that reads the target through the device's blend
    /// lies, left, top, right and bottom, where that is known; see
    /// [`Self::push_mesh_tinted`].
    blended: Option<[f32; 4]>,
    /// See [`Self::set_onto_opaque`].
    onto_opaque: bool,
    /// The color the last draw's vertices were given for it, where they were;
    /// see [`Self::push_mesh_tinted`].
    last_color: Option<[f32; 4]>,
    /// See [`Self::keep_colors_in_materials`].
    colors_in_materials: bool,
    /// See [`Self::note_redraw`].
    redraws: Option<u32>,
    /// See [`Self::lands`].
    lands: Option<Landing>,
}

/// Where what a pass drew belongs, which drew only a part of a picture: see
/// [`Batch::lands`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Landing {
    /// The texture slot of the pass that holds the picture.
    pub slot: u32,
    /// The picture's pixel at this pass's first.
    pub at: [u32; 2],
}

/// What [`Batch::within`] takes, or may.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Replay {
    /// The indices of the draws looked through, kept or not.
    pub indices: usize,
    /// What the draws cover of the box, one on another, by the boxes they
    /// lie in: in clip space, where a target is four.
    pub fill: f32,
}

/// The part of the target a texture named as the destination holds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Part {
    region: DestinationRegion,
    /// The box in clip space it was made for.
    area: [f32; 4],
    /// Whether nothing has been drawn since it was named.
    fresh: bool,
}

/// Where a batch's draws have written since a copy of its target was made.
#[derive(Debug, Clone, PartialEq)]
struct SinceCopy {
    /// The recorder's name for the copy, where it gave one.
    mark: Option<usize>,
    /// A bit a cell of a grid laid over the target, set where a draw wrote.
    touched: [u64; TOUCH_CELLS],
    /// [`Self::touched`] as it was when the copy was last named as the
    /// destination: what the draws of that call are judged against, so that
    /// one of them is not taken to lie over another of the same call.
    at_read: [u64; TOUCH_CELLS],
}

/// The cells along a side of the grid [`SinceCopy`] keeps, and the words of
/// its bits, a bit a cell and a word a row.
///
/// A grid and not a list of boxes: a frame goes on to draw hundreds of things
/// after a copy, and a list short enough to search is soon one box around
/// most of the target. Sixty-four a side is a cell of thirty pixels by
/// seventeen at 1920x1080, and what is given up is that near: a read within
/// a cell of something drawn is taken to be under it.
const TOUCH_CELLS: usize = 64;

impl SinceCopy {
    fn new(mark: Option<usize>) -> Self {
        Self {
            mark,
            touched: [0; TOUCH_CELLS],
            at_read: [0; TOUCH_CELLS],
        }
    }

    /// The cells from the one holding `low` to the one holding `high`, in
    /// clip space, both included: two boxes that share an edge share a cell.
    /// What lies off the target is taken to its edge.
    fn cells(low: f32, high: f32) -> (usize, usize) {
        let cell = |at: f32| {
            let scaled = (at + 1.0) * 0.5 * TOUCH_CELLS as f32;
            // A float cast saturates, and takes what is not a number to zero.
            (scaled.floor().max(0.0) as usize).min(TOUCH_CELLS - 1)
        };
        (cell(low.min(high)), cell(low.max(high)))
    }

    /// The bits of a row for the columns `first` to `last`, both included.
    fn columns(first: usize, last: usize) -> u64 {
        let through_last = u64::MAX >> (63 - last);
        through_last & (u64::MAX << first)
    }

    /// Note a draw over `area`, or over everything where its box is not
    /// known.
    fn touch(&mut self, area: Option<[f32; 4]>) {
        let Some([left, top, right, bottom]) = area else {
            self.touched = [u64::MAX; TOUCH_CELLS];
            return;
        };
        let (first, last) = Self::cells(left, right);
        let (from, to) = Self::cells(top, bottom);
        let bits = Self::columns(first, last);
        for row in &mut self.touched[from..=to] {
            *row |= bits;
        }
    }

    /// Whether none of `touched` lies in `area`; with no box, or one that
    /// is not of numbers, whether nothing is touched at all.
    fn clear_of(touched: &[u64; TOUCH_CELLS], area: Option<[f32; 4]>) -> bool {
        let known = area.filter(|area| area.iter().all(|at| at.is_finite()));
        let Some([left, top, right, bottom]) = known else {
            return touched.iter().all(|row| *row == 0);
        };
        let (first, last) = Self::cells(left, right);
        let (from, to) = Self::cells(top, bottom);
        let bits = Self::columns(first, last);
        touched[from..=to].iter().all(|row| row & bits == 0)
    }

    /// Whether nothing has been drawn in `area` since the copy.
    fn untouched(&self, area: Option<[f32; 4]>) -> bool {
        Self::clear_of(&self.touched, area)
    }

    /// Whether nothing had been drawn in `area` when the copy was last
    /// named as the destination.
    fn untouched_at_read(&self, area: Option<[f32; 4]>) -> bool {
        Self::clear_of(&self.at_read, area)
    }
}

/// The box `vertices` lie in, before the viewport. `None` where one is not
/// placed by an affine transform, or not at a number.
fn bounds(vertices: &[Vertex]) -> Option<[f32; 4]> {
    let mut all = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for vertex in vertices {
        let [x, y, w] = vertex.position;
        if w != 1.0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        all = around(all, [x, y, x, y]);
    }
    Some(all)
}

/// The box around two.
fn around(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Whether two boxes share no more than an edge. No sample on an edge two
/// triangles share is drawn by both.
fn apart(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]
}

/// Whether the first box lies in the second.
fn inside(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] >= b[0] && a[1] >= b[1] && a[2] <= b[2] && a[3] <= b[3]
}

/// A batch's effect block, from [`Batch::effect_block`].
#[derive(Debug, Clone, PartialEq)]
pub struct EffectBlock {
    /// What the buffer holds, native-endian floats.
    pub bytes: Vec<u8>,
    /// Each draw's offset into [`Self::bytes`], by draw index; zero for a draw
    /// that is not an effect.
    pub offsets: Vec<usize>,
    /// The range to bind at every offset: [`crate::EFFECT_BYTES`] when the
    /// batch has an effect, a vector otherwise.
    pub range: usize,
}

impl Batch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Leave a plain fill's color in its material, where every other kind of
    /// draw has its paint, in place of moving it to its vertices.
    ///
    /// The two are claimed to be the same picture, and rendering both is the
    /// way to check it, which needs a way to turn it off. Hidden because no
    /// frame wants it.
    #[doc(hidden)]
    pub fn keep_colors_in_materials(&mut self) {
        self.colors_in_materials = true;
    }

    /// Name the slot holding what is under the draws to come: each of them
    /// that blends by an advanced mode, or by one whose factors are mixed
    /// ([`BlendMode::mixes_factors`]), reads it and blends in the shader
    /// (`BatchDraw::destination`).
    ///
    /// For a recorder that cut its pass to make the texture, as the canvas
    /// does where the device's blend unit has no advanced modes. The texture
    /// holds what was drawn before the cut, so it is the destination of the
    /// draws that follow the cut until one has drawn: after that, what is
    /// under the next includes it, and the recorder cuts again. See
    /// [`Self::destination_fresh`].
    ///
    /// Without [`Self::note_copy`], the texture is taken to be a copy of the
    /// target as it is at this call, each time it is called: every draw
    /// that follows may read it, as before. After `note_copy`, the copy is
    /// as old as that call, and an advanced draw is given the slot only
    /// where nothing had been drawn, between the copy and this call, in the
    /// box the draw lies in: the texture holds what is under a draw clear
    /// of everything drawn after the copy, and under no other. What the
    /// draws that follow this call write does not count against one
    /// another -- the pieces of one call all read what was under the call
    /// -- so name the slot again for each call that reads it, having asked
    /// [`Self::copy_serving`] whether it still can.
    pub fn read_destination_from(&mut self, slot: u32) {
        self.destination = Some(slot);
        self.part = None;
        match self.since_copy.as_mut() {
            // A copy the recorder told of: judged from when it was made.
            Some(since) if since.mark.is_some() => since.at_read = since.touched,
            // One it did not: made now, whatever was named before.
            _ => self.since_copy = Some(SinceCopy::new(None)),
        }
    }

    /// [`Self::read_destination_from`] for a texture that holds what is under
    /// `area` alone, made now: `region` is where in the target it lies, and
    /// `area` the box in clip space, inside it, that the draws to come keep
    /// to. One that does not is given no slot, and is refused as a draw
    /// under a stale copy is.
    pub fn read_destination_region(
        &mut self,
        slot: u32,
        region: DestinationRegion,
        area: [f32; 4],
    ) {
        // One too large to tell the shader of is no destination.
        let side = region.extent.width.max(region.extent.height);
        self.destination = (side <= DestinationRegion::MAX_SIDE).then_some(slot);
        self.part = Some(Part {
            region,
            area,
            fresh: true,
        });
    }

    /// Say whether what is under the draws to come is known to be opaque, each
    /// pixel of it. A mode the blend unit can do there, and not over any
    /// destination, is then left to it (`BatchDraw::onto_opaque`).
    ///
    /// The recorder's to know: a batch does not know what its pass starts
    /// from. Said of a destination that is not opaque, the picture is wrong
    /// and nothing refuses it.
    pub fn set_onto_opaque(&mut self, opaque: bool) {
        self.onto_opaque = opaque;
    }

    /// Whether the slot named by [`Self::read_destination_region`] holds what
    /// is under `area`: it is inside the box that was made for, and nothing
    /// has been drawn since.
    pub fn region_serves(&self, area: [f32; 4]) -> bool {
        self.part
            .is_some_and(|part| part.fresh && inside(area, part.area))
    }

    /// The draws so far as they show in `area`, a box in clip space: a batch
    /// that drawn over the same clear gives the same pixels there, and
    /// leaves out every triangle that lies clear of it. With it, what that
    /// took. `None` where it takes more than `most`.
    ///
    /// The draws name the slots they did. A draw that steps the stencil is
    /// one like any other: where none of it is in `area`, none of what it
    /// lets through is.
    pub fn within(&self, area: [f32; 4], most: Replay) -> Option<(Self, Replay)> {
        let mut out = Self::new();
        let mut took = Replay::default();
        let mut moved: Vec<u32> = Vec::new();
        for (draw, reach) in self.draws.iter().zip(&self.reaches) {
            if reach.is_some_and(|reach| apart(reach, area)) {
                continue;
            }
            // Before the walk over them, which is what is being bounded.
            took.indices += draw.index_count as usize;
            let over = reach.unwrap_or(area);
            took.fill += (over[2].min(area[2]) - over[0].max(area[0]))
                * (over[3].min(area[3]) - over[1].max(area[1]));
            if took.indices > most.indices || took.fill > most.fill {
                return None;
            }
            let first = draw.first_index as usize;
            let indices = self.indices.get(first..first + draw.index_count as usize)?;
            let (low, high) = indices
                .iter()
                .fold((u32::MAX, 0), |(low, high), i| (low.min(*i), high.max(*i)));
            if low > high {
                continue;
            }
            let from = out.indices.len();
            // Where each of the draw's vertices has gone, or `MAX` for one
            // not taken yet.
            moved.clear();
            moved.resize((high - low + 1) as usize, u32::MAX);
            for triangle in indices.chunks_exact(3) {
                let corners = [triangle[0], triangle[1], triangle[2]];
                let at = corners.map(|i| self.vertices[i as usize]);
                if bounds(&at).is_some_and(|own| apart(own, area)) {
                    continue;
                }
                for (corner, vertex) in corners.into_iter().zip(at) {
                    let place = &mut moved[(corner - low) as usize];
                    if *place == u32::MAX {
                        *place = out.vertices.len() as u32;
                        out.vertices.push(vertex);
                    }
                    out.indices.push(*place);
                }
            }
            if out.indices.len() == from {
                continue;
            }
            out.draws.push(BatchDraw {
                first_index: from as u32,
                index_count: (out.indices.len() - from) as u32,
                ..draw.clone()
            });
            out.reaches.push(*reach);
        }
        Some((out, took))
    }

    /// Whether the slot named by [`Self::read_destination_from`] still holds
    /// what is under a draw anywhere: named, and nothing drawn since the
    /// copy. A recorder asked again before anything drew needs no second cut.
    pub fn destination_fresh(&self) -> bool {
        self.destination.is_some() && self.copy_is_whole()
    }

    /// Say that a copy of the target was made here, of everything drawn
    /// into this batch so far, and that the recorder knows it as `mark`.
    ///
    /// From here the batch notes where its draws write, coarsely, so that
    /// [`Self::copy_serving`] can say whether the copy still holds what is
    /// under a later read. For a recorder that cuts its pass to make the
    /// copy: the draws it makes to begin the pass again come before this,
    /// since they put back what the copy holds.
    pub fn note_copy(&mut self, mark: usize) {
        self.forget_destination();
        self.since_copy = Some(SinceCopy::new(Some(mark)));
    }

    /// Say that the first draw puts back the whole of the picture in texture
    /// slot `slot`, pixel for pixel, for the draws after it to go on from.
    pub fn note_redraw(&mut self, slot: u32) {
        self.redraws = Some(slot);
    }

    /// The slot [`Self::note_redraw`] was told of, and the box, in pixels of
    /// a target of `extent`, outside which the finished pass leaves that
    /// picture as it was.
    ///
    /// `None` where there is no such draw, where culling has narrowed it or
    /// taken it out, where the place of another draw is not known, where one
    /// reads the picture anywhere but under itself, which a texture holding
    /// only the box would not serve, or where one runs a caller's program,
    /// which may ask for its pixel's place in the target.
    pub fn changes_only(&self, extent: Extent2D) -> Option<(u32, Scissor)> {
        let slot = self.redraws?;
        let (first, rest) = self.draws.split_first()?;
        let whole = first.clip.is_none()
            && first.stencil == ClipState::UNCLIPPED
            && first.blend == BlendMode::Src
            && first.material.texture_slots()[0] == Some(slot);
        if !whole {
            return None;
        }
        let all = Scissor::covering(extent);
        // The box of each clip in force, by its level.
        let mut open: Vec<Scissor> = Vec::new();
        let mut changed: Option<Scissor> = None;
        for (index, draw) in rest.iter().enumerate() {
            let runs = matches!(draw.material, Material::Runtime { .. });
            if runs || draw.material.texture_slots().contains(&Some(slot)) {
                return None;
            }
            let own = draw.clip.unwrap_or(all);
            let level = draw.stencil.reference as usize;
            if draw.stencil.role == ClipRole::Narrow {
                let over = self.reach_of(index + 1, extent).unwrap_or(all);
                open.truncate(level);
                open.push(over.intersect(own));
                continue;
            }
            if !draw.stencil.role.writes_color() {
                continue;
            }
            let mut over = self.reach_of(index + 1, extent)?.intersect(own);
            for clip in open.iter().take(level) {
                over = over.intersect(*clip);
            }
            if over.is_empty() {
                continue;
            }
            changed = Some(changed.map_or(over, |b| {
                let (x, y) = (b.x.min(over.x), b.y.min(over.y));
                let right = b.right().max(over.right());
                let bottom = b.bottom().max(over.bottom());
                Scissor::new(x, y, right - x, bottom - y)
            }));
        }
        Some((slot, changed?))
    }

    /// Say that the pass's target holds only a part of the picture in texture
    /// slot `slot`, from its pixel `at` on; see [`Self::lands`].
    pub fn land_in(&mut self, slot: u32, at: [u32; 2]) {
        self.lands = Some(Landing { slot, at });
    }

    /// Where what this pass drew belongs, if its target is only a part of a
    /// picture an earlier pass finished.
    ///
    /// Whoever runs the pass then copies its target into that picture there
    /// ([`crate::HalContext::record_copy_into`]), and the result is what
    /// later passes read by this pass's place among them. Nothing reads the
    /// earlier picture after that.
    pub fn lands(&self) -> Option<Landing> {
        self.lands
    }

    /// The mark of the copy [`Self::note_copy`] was told of, where it still
    /// holds what is under `area`: nothing has been drawn there since.
    ///
    /// `area` is left, top, right and bottom in clip space, as vertices are
    /// given; `None` asks about the whole target. The answer errs toward a
    /// new copy: what is drawn is noted by the cell of a grid, so a read
    /// near a draw is taken to be under it, and a draw whose box is not
    /// known -- one in perspective -- is taken to cover everything.
    pub fn copy_serving(&self, area: Option<[f32; 4]>) -> Option<usize> {
        let since = self.since_copy.as_ref()?;
        since.untouched(area).then_some(since.mark).flatten()
    }

    /// Whether nothing at all has been drawn since the copy being kept
    /// track of was made.
    fn copy_is_whole(&self) -> bool {
        self.since_copy
            .as_ref()
            .is_some_and(|since| since.untouched(None))
    }

    /// Append a draw covering the whole target.
    ///
    /// Indices are relative to `vertices` and are rebased onto the batch's
    /// shared buffer, so a caller need not know what came before it.
    pub fn push(
        &mut self,
        vertices: &[[f32; 2]],
        indices: &[u32],
        material: Material,
        blend: BlendMode,
    ) -> Result<()> {
        self.push_clipped(vertices, indices, material, blend, None)
    }

    /// Append a draw confined to a region of the target.
    ///
    /// A separate entry point rather than an extra parameter on [`Self::push`]:
    /// most draws are unclipped, and threading `None` through every call site
    /// makes the ones that do carry a clip harder to pick out, not easier.
    ///
    /// An empty scissor drops the draw. Recording something that provably
    /// writes no pixel would cost a pipeline bind and a draw call to produce
    /// the same target, and a clip stack that has narrowed to nothing is a
    /// normal state for a scrolled-away subtree rather than an error.
    pub fn push_clipped(
        &mut self,
        vertices: &[[f32; 2]],
        indices: &[u32],
        material: Material,
        blend: BlendMode,
        clip: Option<Scissor>,
    ) -> Result<()> {
        self.push_with(
            vertices,
            indices,
            material,
            ColorFilter::None,
            blend,
            clip,
            ClipState::UNCLIPPED,
        )
    }

    /// Append a draw with an explicit stencil role.
    ///
    /// The general form the other two delegate to. A caller reaches for this
    /// only when building or unwinding a clip, or when drawing content inside
    /// one; everything else is confined by a scissor or not confined at all.
    #[allow(clippy::too_many_arguments)]
    pub fn push_with(
        &mut self,
        positions: &[[f32; 2]],
        indices: &[u32],
        material: Material,
        filter: ColorFilter,
        blend: BlendMode,
        clip: Option<Scissor>,
        stencil: ClipState,
    ) -> Result<()> {
        // Tessellated geometry has no texture coordinates of its own, and the
        // materials it carries do not read them.
        let vertices: Vec<Vertex> = positions.iter().copied().map(Vertex::at).collect();
        self.push_mesh(&vertices, indices, material, filter, blend, clip, stencil)
    }

    /// Append a draw whose vertices carry texture coordinates.
    ///
    /// The form a glyph run takes: one draw over many quads, each reading a
    /// different part of the same atlas.
    #[allow(clippy::too_many_arguments)]
    pub fn push_mesh(
        &mut self,
        vertices: &[Vertex],
        indices: &[u32],
        material: Material,
        filter: ColorFilter,
        blend: BlendMode,
        clip: Option<Scissor>,
        stencil: ClipState,
    ) -> Result<()> {
        self.push_mesh_tinted(
            vertices,
            indices,
            material,
            filter,
            blend,
            clip,
            stencil,
            BlendMode::Modulate,
            1.0,
            false,
        )
    }

    /// Append a mesh, saying how its vertex colors combine with the material,
    /// and what the result is faded by: see [`BatchDraw::opacity`].
    ///
    /// A [`Material::Solid`] over white vertices is kept the other way about,
    /// the color on the vertices and the material white, which is what lets
    /// [`Self::join_draws`] make one draw of many colors. Not where the draw
    /// has a color filter or another tint blend, writes no color, reads the
    /// destination, in the shader or through the device's advanced blend, or
    /// has a color that is not finite.
    ///
    /// Separate from [`Self::push_mesh`] rather than an extra parameter on it,
    /// for the reason [`Self::push_clipped`] is separate: the mode is
    /// `Modulate` for everything that does not ask, white being the identity
    /// under it, and threading a parameter through every call site to say so
    /// would be noise at all of them and a decision at none.
    #[allow(clippy::too_many_arguments)]
    pub fn push_mesh_tinted(
        &mut self,
        vertices: &[Vertex],
        indices: &[u32],
        material: Material,
        filter: ColorFilter,
        blend: BlendMode,
        clip: Option<Scissor>,
        stencil: ClipState,
        tint_blend: BlendMode,
        opacity: f32,
        paint_at_texture_coords: bool,
    ) -> Result<()> {
        if clip.is_some_and(Scissor::is_empty) {
            return Ok(());
        }
        if indices.len() % 3 != 0 {
            return Err(Error::Unsupported("index count is not a whole triangle"));
        }
        if let Some(&max) = indices.iter().max() {
            if max as usize >= vertices.len() {
                return Err(Error::Backend {
                    backend: "vulkan",
                    detail: format!(
                        "index {max} addresses past the {} vertices supplied",
                        vertices.len()
                    ),
                });
            }
        }
        if indices.is_empty() {
            return Ok(());
        }

        let base = u32::try_from(self.vertices.len()).map_err(|_| Error::LimitExceeded {
            what: "batch vertex count",
            requested: self.vertices.len() as u64,
            limit: u32::MAX as u64,
        })?;
        let first_index = self.indices.len() as u32;

        self.indices.extend(indices.iter().map(|i| i + base));

        // A draw that differs from the one before it in nothing a backend can
        // set is not a second draw. Its indices were just appended to the same
        // buffer, so extending the previous range covers both, and the
        // triangles are rasterized in the same order either way -- which is
        // what makes this safe under painter's-algorithm ordering, where two
        // overlapping shapes must not trade places.
        //
        // Adjacent only, never sorted. Reordering to create more of these is a
        // different decision with a different safety argument, and this one
        // needs none: the sequence is untouched.
        //
        // The copy named as the destination is what is under this draw only
        // where nothing had been drawn, when it was named, since it was
        // made. Where something had, the draw carries no slot, which a
        // device that cannot blend the mode refuses: the recorder was to
        // make a new copy, and a picture blended with a stale one is the
        // failure nobody finds.
        let reach = bounds(vertices);
        let own = self.since_copy.as_ref().map(|_| reach);
        // Those with factors that a recorder may have blended in the shader all
        // the same, which it asks for by having named a destination. A caller's
        // program can't, and has its mode from the blend unit.
        let reads = blend.is_advanced()
            || (blend.mixes_factors() && material.variant() != crate::MaterialVariant::Runtime);
        let destination = match (&self.since_copy, own) {
            _ if self.part.is_some() => self.destination.filter(|_| {
                reads
                    && reach
                        .zip(self.part)
                        .is_some_and(|(own, part)| inside(own, part.area))
            }),
            (Some(since), Some(own)) if reads => {
                self.destination.filter(|_| since.untouched_at_read(own))
            }
            _ if reads => self.destination,
            _ => None,
        };
        // Noted after the draw has been judged against what came before it,
        // and only for a draw that writes color: one that narrows or widens
        // a clip leaves the picture as it was.
        if let (Some(since), Some(own)) = (self.since_copy.as_mut(), own) {
            if stencil.role.writes_color() {
                since.touch(own);
            }
        }
        let destination_region = destination.and(self.part).map(|part| part.region);
        // The first draw to read a part. Not joined to one that read another,
        // though two in one texture can lie alike in it: `within` would then
        // look through both wherever either shows.
        let of_new_part = destination_region.is_some() && self.part.is_some_and(|p| p.fresh);
        if let Some(part) = self.part.as_mut() {
            part.fresh &= !stencil.role.writes_color();
        }
        // A path's vertices are all white, with no texture coordinates; an
        // analytic circle's or rounded rectangle's have some.
        let pieces = destination.is_some()
            && vertices
                .iter()
                .any(|v| v.uv != [0.0; 2] || v.color != [1.0; 4]);
        // Where the device's advanced blend reads what is under the draw, only
        // two that can't overlap. A driver without the coherent extension has
        // the second read the first only after a barrier, which a backend can
        // place between two draws and not inside one.
        let mut joins = true;
        let onto_opaque = self.onto_opaque
            && destination.is_none()
            && blend.needs_advanced_equation()
            && blend.factors_on_opaque().is_some();
        if blend.needs_advanced_equation() && destination.is_none() && !onto_opaque {
            let own = bounds(vertices);
            let both = self
                .blended
                .zip(own)
                .filter(|(last, own)| apart(*last, *own));
            joins = both.is_some();
            // Of the draw this one joins or starts. Should it not be joined for
            // another reason, the box is larger than it has to be, which costs
            // a draw at most.
            self.blended = both.map(|(last, own)| around(last, own)).or(own);
        }
        // A plain fill's color goes on its vertices, which are white, and its
        // material is white in place of them: the product is the same, and
        // fills of different colors are then draws that differ in nothing.
        // Here and not once the pass is finished, since the vertices of a
        // drawing of many small shapes are too much memory to go over again.
        //
        // Not joined here all the same, but once the pass is finished; see
        // `join_draws`.
        let mut material = material;
        let color = match material {
            Material::Solid([r, g, b, a])
                if !self.colors_in_materials
                    && filter == ColorFilter::None
                    && tint_blend == BlendMode::Modulate
                    && stencil.role.writes_color()
                    && destination.is_none()
                    && (onto_opaque || !blend.needs_advanced_equation())
                    && vertices.iter().all(|v| v.color == WHITE) =>
            {
                // An infinite one is a number only until it is interpolated.
                Some([r * a, g * a, b * a, a]).filter(|c| c.iter().all(|v| v.is_finite()))
            }
            _ => None,
        };
        // Copied and then colored, the few vertices of a shape being in the
        // cache still: storing them once, a field at a time, was slower.
        self.vertices.extend_from_slice(vertices);
        if let Some(color) = color {
            material = Material::Solid(WHITE);
            for vertex in &mut self.vertices[base as usize..] {
                vertex.color = color;
            }
        }
        joins &= std::mem::replace(&mut self.last_color, color) == color;

        if let Some(last) = self.draws.last_mut().filter(|_| joins) {
            if last.first_index + last.index_count == first_index
                && last.material == material
                && last.filter == filter
                && last.blend == blend
                && last.clip == clip
                && last.stencil == stencil
                && last.tint_blend == tint_blend
                && last.opacity == opacity
                && last.paint_at_texture_coords == paint_at_texture_coords
                // The same texture under both, so the two read what was
                // under them alike, merged or not.
                && last.destination == destination
                && last.destination_region == destination_region
                && last.onto_opaque == onto_opaque
                && last.offset.is_none()
                && !of_new_part
            {
                last.index_count += indices.len() as u32;
                last.pieces |= pieces;
                if let Some(joined) = self.reaches.last_mut() {
                    *joined = joined.zip(reach).map(|(a, b)| around(a, b));
                }
                return Ok(());
            }
        }

        self.draws.push(BatchDraw {
            filter,
            first_index,
            index_count: indices.len() as u32,
            material,
            blend,
            clip,
            stencil,
            tint_blend,
            opacity,
            paint_at_texture_coords,
            destination,
            destination_region,
            dither_from: [0; 2],
            pieces,
            onto_opaque,
            offset: None,
        });
        self.reaches.push(reach);
        Ok(())
    }

    /// Make room for `vertices` and `indices` more, so that pushing up to as
    /// many copies nothing already here.
    pub fn reserve(&mut self, vertices: usize, indices: usize) {
        self.vertices.reserve(vertices);
        self.indices.reserve(indices);
    }

    /// Give back what [`Self::reserve`] took and nothing used, where that is
    /// more than is in use: a batch that grew by itself has no more than that.
    pub fn trim(&mut self) {
        if self.vertices.capacity() > 2 * self.vertices.len() {
            self.vertices.shrink_to_fit();
        }
        if self.indices.capacity() > 2 * self.indices.len() {
            self.indices.shrink_to_fit();
        }
    }

    /// Vertices and indices there is room for without copying.
    #[doc(hidden)]
    pub fn room(&self) -> [usize; 2] {
        [self.vertices.capacity(), self.indices.capacity()]
    }

    /// Drop the contents but keep the allocations, for reuse next frame.
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
        self.draws.clear();
        self.reaches.clear();
        self.blended = None;
        self.last_color = None;
        self.onto_opaque = false;
        self.forget_destination();
        self.since_copy = None;
        self.redraws = None;
        self.lands = None;
    }

    /// Stop handing out the slot [`Self::read_destination_from`] named: what
    /// it holds is no longer what is under the draws to come. An advanced
    /// draw pushed after this, without a slot named again, carries none and
    /// is refused by a device that cannot blend it, rather than blended with
    /// a stale picture. One whose mode has factors is left to the blend unit.
    pub fn forget_destination(&mut self) {
        self.destination = None;
        self.part = None;
    }

    /// Take the last draw off again, if it is a clip's and all that was
    /// pushed since the batch held `vertices` and `indices`. Whether it was.
    ///
    /// For a recorder that finds the clip it just undid being made again.
    /// Only a draw that writes no color can go this way: what else is kept
    /// of the draws pushed, a color draw changes and this does not put back.
    pub fn take_back_clip_draw(&mut self, vertices: usize, indices: usize) -> bool {
        let last = self.draws.last().is_some_and(|draw| {
            // The indices of one that joined the draw before it are more.
            !draw.stencil.role.writes_color()
                && self.indices.len() == indices + draw.index_count as usize
        });
        if !last || vertices > self.vertices.len() {
            return false;
        }
        self.draws.pop();
        self.reaches.pop();
        self.indices.truncate(indices);
        self.vertices.truncate(vertices);
        true
    }

    pub fn draw_count(&self) -> usize {
        self.draws.len()
    }

    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }

    /// Whether recording this needs a stencil attachment.
    ///
    /// Derived from the draws rather than declared alongside them, so a batch
    /// cannot ask for a clip and forget to say it needs somewhere to put it.
    /// Most batches clip nothing, and those pay for no attachment.
    pub fn uses_stencil(&self) -> bool {
        self.draws.iter().any(|draw| draw.stencil.needs_stencil())
    }

    /// The deepest clip stack an eight-bit stencil can distinguish.
    ///
    /// Eight bits is the only stencil depth every device is required to offer,
    /// on either graphics API, so this is the portable limit rather than any
    /// one device's.
    pub const MAX_CLIP_DEPTH: u32 = 255;

    /// Refuse a batch whose clip stack is deeper than a stencil can hold.
    ///
    /// Here rather than in each backend because the limit is a property of the
    /// stencil format both are required to offer, and the failure it prevents
    /// is one neither can detect afterwards: past the limit the value wraps or
    /// saturates, and either way a later test for a depth that no longer fits
    /// admits every pixel the clip was meant to exclude. Nothing about that
    /// looks like an error -- it draws content the caller clipped away.
    ///
    /// It was in one backend and not the other, so the same recording was
    /// refused on Vulkan and silently rendered wrong on GLES.
    pub fn check_clip_depth(&self) -> Result<()> {
        let depth = self.max_clip_depth();
        if depth > Self::MAX_CLIP_DEPTH {
            return Err(Error::LimitExceeded {
                what: "clip nesting depth",
                requested: depth as u64,
                limit: Self::MAX_CLIP_DEPTH as u64,
            });
        }
        Ok(())
    }

    /// The largest stencil value this batch can produce.
    pub fn max_clip_depth(&self) -> u32 {
        self.draws
            .iter()
            .map(|draw| match draw.stencil.role {
                ClipRole::Narrow => draw.stencil.reference + 1,
                _ => draw.stencil.reference,
            })
            .max()
            .unwrap_or(0)
    }

    /// The texture slots this batch samples, in ascending order without
    /// repeats.
    ///
    /// A backend uses this to size its bindings before recording, and to check
    /// the table it was given covers what the draws ask for.
    pub fn texture_slots(&self) -> Vec<u32> {
        let mut slots: Vec<u32> = self
            .draws
            .iter()
            .flat_map(BatchDraw::texture_slots)
            .flatten()
            .collect();
        slots.sort_unstable();
        slots.dedup();
        slots
    }

    /// How many times a pipeline will be bound when this batch is recorded.
    ///
    /// Consecutive draws sharing a blend mode, a shader variant, what that
    /// shader is built for ([`BatchDraw::shader_blend`],
    /// [`BatchDraw::draws_two_stops`]) and a program reuse the bound pipeline,
    /// so this counts transitions rather than draws.
    pub fn pipeline_binds(&self) -> usize {
        let mut binds = 0;
        let mut current = None;
        for draw in &self.draws {
            let wanted = (
                draw.blend,
                draw.shader_variant(),
                draw.shader_blend(),
                draw.draws_two_stops(),
                draw.material.program(),
            );
            if current != Some(wanted) {
                binds += 1;
                current = Some(wanted);
            }
        }
        binds
    }
}

impl Batch {
    /// Shared vertex buffer, positions in clip space.
    /// Move every scissor into a target whose origin moved by `(dx, dy)`.
    ///
    /// For a layer whose target was narrowed after its draws were recorded.
    /// The geometry is left alone -- it is in clip space and the pass's
    /// viewport is what places it -- but a scissor is in target pixels, so it
    /// is the one recorded thing the move does reach.
    pub fn rebase_scissors(&mut self, dx: u32, dy: u32, extent: crate::Extent2D) {
        for draw in &mut self.draws {
            if let Some(clip) = draw.clip {
                draw.clip = Some(clip.shifted(dx, dy, extent));
            }
            // So is where a draw's destination lies. One the size and place of
            // the whole target is told apart by having no size: the shader
            // finds the pixel in it by its place in clip space, or by the
            // corner alone.
            if draw.destination.is_some() {
                let region = draw.destination_region.get_or_insert(DestinationRegion {
                    origin: [0, 0],
                    extent: Extent2D::new(0, 0),
                });
                region.origin[0] -= dx as i32;
                region.origin[1] -= dy as i32;
            }
        }
    }

    /// Say that the pass these are drawn in starts at `corner` of the frame, in
    /// pixels, so that a gradient is dithered by where it is on the frame.
    ///
    /// The dither repeats every eight pixels and the shader knows a pixel by
    /// its place in the pass. A layer's pass starts at its content, so without
    /// this the pattern of a gradient in one moves with whatever else the
    /// layer holds: it shimmers, and a frame drawn in part differs from the
    /// same frame drawn whole.
    pub fn set_dither_from(&mut self, corner: [f32; 2]) {
        // A cast saturates, and takes what is not a number to zero.
        let from = corner.map(|at| at.rem_euclid(8.0) as u8 & 7);
        for draw in &mut self.draws {
            draw.dither_from = from;
        }
    }

    /// What [`Self::set_dither_from`] was last given, past a multiple of eight.
    pub fn dither_corner(&self) -> [f32; 2] {
        self.draws
            .first()
            .map_or([0.0; 2], |draw| draw.dither_from.map(f32::from))
    }

    /// Confine every draw to `into`, a box of the target's pixels, where the
    /// pixel `from` of the space they were recorded against lands on the
    /// box's corner.
    ///
    /// As [`Self::rebase_scissors`] with the pass's viewport, but said of each
    /// draw, so that batches placed in boxes that lie apart can be one pass
    /// ([`Self::append`]).
    pub fn place(&mut self, from: [u32; 2], into: Scissor) {
        let size = Extent2D::new(into.width, into.height);
        self.rebase_scissors(from[0], from[1], size);
        let corner = [into.x as i32, into.y as i32];
        for draw in &mut self.draws {
            draw.clip = Some(match draw.clip {
                Some(clip) if clip.is_empty() => Scissor::EMPTY,
                Some(clip) => {
                    Scissor::new(clip.x + into.x, clip.y + into.y, clip.width, clip.height)
                }
                None => into,
            });
            if let Some(region) = draw.destination_region.as_mut() {
                region.origin[0] += corner[0];
                region.origin[1] += corner[1];
            }
            draw.offset = Some([corner[0] - from[0] as i32, corner[1] - from[1] as i32]);
        }
    }

    /// Join each draw to the one before it where they differ in nothing a
    /// backend sets. How many draws went.
    ///
    /// Plain fills of different colors do not differ, their colors being on
    /// their vertices, and a drawing of many small ones is mostly runs of
    /// them: a frame of 14,000 draws became 256, with one material block, one
    /// binding and one draw call for each.
    ///
    /// For a finished pass, after [`Self::cull_occluded`], which is why
    /// pushing them did not join them: a rectangle joined to its neighbors
    /// hides nothing that culling can tell, and [`Self::within`] passes over
    /// whole draws by where they lie.
    ///
    /// The order of the triangles is untouched, so the blend unit sees what it
    /// did before. Left alone are draws that read their destination, in the
    /// shader or through the device's advanced blend, since which of those may
    /// join depends on where they lie.
    pub fn join_draws(&mut self) -> usize {
        let count = self.draws.len();
        let mut reaches = std::mem::take(&mut self.reaches);
        let mut kept = 0;
        for index in 1..count {
            let (before, after) = self.draws.split_at_mut(index);
            let (onto, draw) = (&mut before[kept], &after[0]);
            if onto.goes_on_in(draw) {
                onto.index_count += draw.index_count;
                reaches[kept] = reaches[kept].zip(reaches[index]).map(|(a, b)| around(a, b));
            } else {
                kept += 1;
                if kept != index {
                    self.draws.swap(kept, index);
                    reaches.swap(kept, index);
                }
            }
        }
        self.draws.truncate(kept + 1);
        reaches.truncate(kept + 1);
        self.reaches = reaches;
        self.last_color = None;
        count - self.draws.len()
    }

    /// Draw everything in `other` after what is here. Both name texture slots
    /// of one table.
    pub fn append(&mut self, other: &Self) {
        let first_vertex = self.vertices.len() as u32;
        let first_index = self.indices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.indices
            .extend(other.indices.iter().map(|index| index + first_vertex));
        self.draws.extend(other.draws.iter().map(|draw| BatchDraw {
            first_index: draw.first_index + first_index,
            ..draw.clone()
        }));
        self.reaches.extend_from_slice(&other.reaches);
        // Whatever was named as what is under the next draw is under these.
        self.forget_destination();
        self.since_copy = None;
        self.blended = None;
        self.last_color = None;
    }

    pub fn vertices(&self) -> &[Vertex] {
        &self.vertices
    }

    /// Shared index buffer, already rebased onto [`Batch::vertices`].
    pub fn indices(&self) -> &[u32] {
        &self.indices
    }

    /// The draws, in submission order.
    pub fn draws(&self) -> &[BatchDraw] {
        &self.draws
    }

    /// The effect block's contents for this batch: every runtime effect's
    /// floats, each at an offset that is a multiple of `alignment` (the
    /// device's minimum uniform buffer offset alignment), to be bound at
    /// group 1, binding 1 with a range of [`crate::EFFECT_BYTES`].
    ///
    /// Each effect takes its own length rounded up to a vector, not the whole
    /// range, and the end is padded so the last offset plus the range stays
    /// inside the bytes, which a binding's range has to. A batch with no
    /// effect gets one vector of zeros, enough for a binding no shader reads.
    pub fn effect_block(&self, alignment: usize) -> EffectBlock {
        let alignment = alignment.max(16);
        let mut bytes = Vec::new();
        let mut offsets = vec![0; self.draws.len()];
        let mut last = None;
        for (index, draw) in self.draws.iter().enumerate() {
            let Some(uniforms) = draw.material.effect_uniforms() else {
                continue;
            };
            let at = bytes.len().div_ceil(alignment) * alignment;
            let floats = &uniforms[..uniforms.len().min(crate::RUNTIME_FLOATS)];
            bytes.resize(at, 0);
            for f in floats {
                bytes.extend_from_slice(&f.to_ne_bytes());
            }
            bytes.resize(at + (floats.len() * 4).div_ceil(16) * 16, 0);
            offsets[index] = at;
            last = Some(at);
        }
        let range = if last.is_some() {
            crate::EFFECT_BYTES
        } else {
            16
        };
        bytes.resize(last.unwrap_or(0) + range, 0);
        EffectBlock {
            bytes,
            offsets,
            range,
        }
    }

    /// The pixels a draw's geometry can reach, as a rectangle around them,
    /// or `None` where that is not known: all of the target, as far as a
    /// caller can tell.
    ///
    /// For [`Self::cull_occluded`], which once took every draw to reach the
    /// whole target and cut it around occluders nowhere near it (#525: a
    /// hundred opaque squares apart, each its own color, were 1762 draws).
    ///
    /// The pixels its vertices lie in and no wider. A triangle covers no
    /// sample outside the box of its corners, and a pixel's samples are
    /// inside the pixel; no shader here moves a vertex, a caller's program
    /// being a fragment stage alone. Two pixels
    /// of margin were tried and were only slack: they made rectangles that
    /// share an edge be cut around each other.
    ///
    /// Not known with perspective, where a vertex's place on the target is
    /// not its clip position, or where a position is not a number.
    pub fn reach_of(&self, draw: usize, extent: Extent2D) -> Option<Scissor> {
        let [left, low, right, high] = (*self.reaches.get(draw)?)?;
        // As `BatchDraw::covered` maps them: clip space runs bottom to top
        // against the target.
        let (w, h) = (extent.width as f32, extent.height as f32);
        let across = |v: f32| (v + 1.0) * 0.5 * w;
        let down = |v: f32| (1.0 - v) * 0.5 * h;
        let left = across(left).floor().clamp(0.0, w);
        let right = across(right).ceil().clamp(0.0, w);
        let top = down(high).floor().clamp(0.0, h);
        let bottom = down(low).ceil().clamp(0.0, h);
        Some(Scissor::new(
            left as u32,
            top as u32,
            (right - left) as u32,
            (bottom - top) as u32,
        ))
    }

    /// Stop each draw writing pixels a later opaque draw will overwrite.
    ///
    /// Returns how many draws were narrowed or dropped, which is what a test asserts
    /// on -- a pass that quietly did nothing would otherwise look like a pass.
    ///
    /// # Why this is not reordering
    ///
    /// Draw order is untouched. Each draw is confined, by scissor, to the pixels no
    /// later opaque draw replaces. `docs/non-parity.md` 21 wanted a depth buffer to
    /// reorder opaque draws and `docs/on-a-board.md` records why that is closed here:
    /// at four samples the attachment costs four times the pass on V3D, and the frame
    /// worth reordering is four samples. A scissor costs nothing and needs no
    /// attachment.
    ///
    /// It is also pixel-identical rather than approximately right. For draws `i` before
    /// `j`, if `j` replaces every sample of a pixel then nothing `i` wrote there can
    /// reach the frame -- including by way of something between them that blended
    /// against it, since that result is replaced too. [`BatchDraw::occludes`] is
    /// exactly the "replaces every sample it touches" predicate, and
    /// [`BatchDraw::covered`] is where it does so.
    ///
    /// # What limits it
    ///
    /// Only the occluder needs known coverage. The draw being narrowed needs nothing at
    /// all, because a scissor restricts any geometry -- which is what makes this worth
    /// doing, since the thing being saved is usually a gradient or an image and neither
    /// is a shape this could reason about. One whose shader reads derivatives, as an
    /// image's does, is not narrowed but goes where all of it is hidden.
    ///
    /// A draw the shader blends and that is written in place hides as an opaque one
    /// does, but nothing is narrowed for it: what lies whole in the largest such box,
    /// if that is a quarter of the target or more, goes, as the redraw a pass begins with after a cut does under a blend over the
    /// whole target.
    ///
    /// Two caps keep the work bounded on a batch that is nothing like a frame of
    /// interface. `MAX_BLOCKERS` is how many occluders are carried at once, and
    /// [`crate::occlusion::MAX_PIECES`] is how many rectangles a remainder may need before the
    /// draw is left alone. Both failures are safe: drawing more than necessary is slow,
    /// never wrong.
    pub fn cull_occluded(&mut self, extent: Extent2D) -> usize {
        /// Occluders carried while walking back through the draws.
        ///
        /// The walk is from the front of the frame backwards, so these are the draws
        /// nearest the viewer -- the ones most likely to be hiding something. Sixteen
        /// bounds the remainder arithmetic, which is quadratic in this count.
        const MAX_BLOCKERS: usize = 16;

        if self.draws.len() < 2 || extent.width == 0 || extent.height == 0 {
            return 0;
        }
        let whole = Scissor::covering(extent);
        // What a draw covers, where it hides what is under it. Asked of every
        // draw, so what reads its buffers comes last, and what reads all of
        // its vertices after what tells a rectangle by its length.
        //
        // One the shader blends counts from a quarter of the target up. Smaller
        // it hides next to nothing, and a frame of many such had every draw
        // walked for it.
        let area_of = |s: &Scissor| u64::from(s.width) * u64::from(s.height);
        let hides = |batch: &Self, draw: &BatchDraw| {
            if !draw.may_occlude() {
                return None;
            }
            draw.covered(&batch.vertices, &batch.indices, extent)
                .filter(|area| !draw.replaces() || area_of(area) >= extent.area() / 4)
                .filter(|_| draw.occludes(&batch.vertices, &batch.indices))
        };
        // Most often none does, and then there is nothing to rewrite.
        if !self.draws[1..]
            .iter()
            .any(|draw| hides(self, draw).is_some())
        {
            return 0;
        }

        let mut blockers: Vec<Scissor> = Vec::with_capacity(MAX_BLOCKERS);
        let mut near: Vec<Scissor> = Vec::with_capacity(MAX_BLOCKERS);
        // The largest box a draw the shader blends replaces. Apart from the
        // others, and only for what lies in it whole: such draws are often
        // small and many, and as blockers they took the places of the opaque
        // ones and cut a background into pieces for next to no pixels.
        let mut replaced = Scissor::new(0, 0, 0, 0);
        let mut rewritten = 0usize;
        // Built back to front and reversed once, rather than inserted into.
        let mut out: Vec<BatchDraw> = Vec::with_capacity(self.draws.len());
        // The pieces of a draw reach no further than it did.
        let mut out_reaches: Vec<Option<[f32; 4]>> = Vec::with_capacity(self.draws.len());

        for index in (0..self.draws.len()).rev() {
            let draw = self.draws[index].clone();
            let covered = hides(self, &draw);

            let own = draw.clip.unwrap_or(whole);
            let replaces = draw.replaces();
            // A draw that writes the stencil is sequencing rather than content: its
            // effect is not confined to the pixels it colors, so narrowing its scissor
            // would change which pixels a *later* clipped draw is clipped to. Left
            // alone, and it cannot be an occluder either -- `occludes` already refuses
            // anything but `UNCLIPPED`.
            if draw.stencil.role.writes_stencil() {
                out.push(draw);
            } else if area_of(&replaced) > 0 && {
                let shown = self.reach_of(index, extent).unwrap_or(whole);
                let shown = shown.intersect(own);
                shown.intersect(replaced) == shown
            } {
                rewritten += 1;
            } else if blockers.is_empty() {
                out.push(draw);
            } else {
                // Only the occluders that lie over where the draw's geometry
                // can reach, and of what is left around them only the pieces
                // it can reach. A draw was once cut around every occluder on
                // the target, wherever it was itself.
                let reach = self.reach_of(index, extent);
                let touches = |area: &Scissor| reach.is_none_or(|r| !r.intersect(*area).is_empty());
                near.clear();
                near.extend(blockers.iter().copied().filter(|b| touches(b)));
                let pieces = match near.is_empty() {
                    true => Some(vec![own]),
                    false => crate::occlusion::remainder(own, &near),
                };
                let untouched = matches!(&pieces, Some(p) if p.len() == 1 && p[0] == own);
                let pieces = pieces.map(|mut pieces| {
                    if !untouched {
                        pieces.retain(|piece| touches(piece));
                    }
                    pieces
                });
                match pieces {
                    // Nothing of this draw survives, so it does not need drawing.
                    Some(pieces) if pieces.is_empty() => rewritten += 1,
                    // One piece covering what it already had: leave the draw exactly as
                    // it was, clip included. A draw that was never clipped keeps saying
                    // so, which is a distinction `BatchDraw::clip` documents.
                    Some(pieces) if pieces.len() == 1 && pieces[0] == own => out.push(draw),
                    // A draw whose shading reads screen-space derivatives cannot be
                    // split by scissor without changing its edge -- see
                    // `Material::needs_screen_derivatives`, which has the measurement --
                    // so it goes whole, above, or stays whole. An image is one, and the
                    // redraw of all that was drawn before a cut is an image.
                    Some(_) if draw.material.needs_screen_derivatives() => out.push(draw),
                    // More than one piece means overlapping writes on a driver that
                    // does not honor a scissor exactly, so the draw has to survive
                    // being written twice. One piece cannot overlap anything.
                    Some(pieces)
                        if pieces.len() > 1
                            && !draw.splits_safely(&self.vertices, &self.indices) =>
                    {
                        out.push(draw);
                    }
                    Some(pieces) => {
                        rewritten += 1;
                        for piece in pieces {
                            out.push(BatchDraw {
                                clip: Some(piece),
                                ..draw.clone()
                            });
                        }
                    }
                    // Past the cap. Left alone, which is always correct.
                    None => out.push(draw),
                }
            }

            // One for each draw this one became, none where it went.
            out_reaches.resize(out.len(), self.reaches.get(index).copied().flatten());

            if let Some(area) = covered {
                if replaces {
                    if area_of(&area) > area_of(&replaced) {
                        replaced = area;
                    }
                } else if !area.is_empty() && blockers.len() < MAX_BLOCKERS {
                    blockers.push(area);
                }
            }
        }

        out.reverse();
        out_reaches.reverse();
        debug_assert_eq!(out.len(), out_reaches.len());
        self.draws = out;
        self.reaches = out_reaches;
        rewritten
    }

    /// Keep each draw under a clip to where the clip's shape lies, and undo a clip by
    /// its own shape rather than the box around it. How many draws changed.
    ///
    /// The picture is the same. The stencil refuses what a draw covers outside the
    /// clip it is under, sample by sample, and this only leaves out pixels where it
    /// refuses them all: a scissor around the shape, or one for each band of rows it
    /// lies in, holds every pixel the shape touches, and no pixel is in two. The
    /// samples to step back are those the narrowing draw stepped forward, so the same
    /// triangles cover them, once each.
    ///
    /// A pixel refused is not free. In one animation 71 clipped draws covered eleven
    /// screens and showed in a quarter of one, for a fifth of the frame on a Raspberry
    /// Pi 5. Neither is a draw or a vertex, and a band is all of the draw's again, so
    /// bands are taken only where the pixels they save are worth more. A drawing of
    /// thousands of small shapes under one large clip is left as it is.
    ///
    /// A draw whose shading reads screen-space derivatives, which a scissor's edge may
    /// change ([`crate::Material::needs_screen_derivatives`]), is kept to the one box,
    /// whose edge does not show. Left alone are draws that read what is under them, those
    /// under a clip whose place on the target is not known, and everything after one not
    /// known to be undone whole, as one in perspective is not.
    ///
    /// For a finished pass, with the `extent` its geometry was recorded against, and
    /// after [`Self::join_draws`], which cannot join draws under different scissors. Not for
    /// one whose draws have been moved since, by [`Self::place`] or [`Self::append`]: the
    /// scissors are of the target the vertices are in clip space for.
    pub fn confine_to_clips(&mut self, extent: Extent2D) -> usize {
        if !self
            .draws
            .iter()
            .any(|draw| draw.stencil.role == ClipRole::Narrow)
        {
            return 0;
        }

        /// A clip in force: the triangles that made it, the scissor they were under,
        /// and the box they lie in, if that is known.
        struct Made {
            draw: BatchDraw,
            within: Option<Scissor>,
            /// Whether a scissor may be made of that: no corner is far off.
            near: bool,
            /// Taken when first asked for, a walk over every triangle.
            shape: Option<Option<Shape>>,
        }
        let whole = Scissor::covering(extent);
        let all = std::mem::take(&mut self.draws);
        let shape_of = |made: &BatchDraw| clip_bands::shape(self.triangles(made), extent);
        let mut open: Vec<Made> = Vec::new();
        let mut draws = Vec::with_capacity(all.len());
        let mut reaches = Vec::with_capacity(all.len());
        let mut changed = 0;
        let mut taken: Vec<Scissor> = Vec::new();
        // Whether the stencil holds the clips in `open` and nothing else.
        let mut known = true;
        for (index, mut draw) in all.into_iter().enumerate() {
            let reach = self.reaches.get(index).copied().flatten();
            // Where the draw may put a pixel, as far as its box and scissor say.
            let own = draw.clip.unwrap_or(whole);
            let over = self.reach_of(index, extent).unwrap_or(whole).intersect(own);
            // The clips in force where it is drawn, the one it undoes among them.
            let depth = draw.stencil.reference as usize;
            if known && open.len() > depth {
                // One that touched nothing is left without a draw to undo it. Any
                // other is still in the stencil, at a level taken to be free.
                let nothing = |made: &Made| made.within.is_some_and(|area| area.is_empty());
                known = open.drain(depth..).all(|made| nothing(&made));
            }
            // Nothing has reached a level past the last, so what is drawn there, or
            // from there, is drawn nowhere and changes nothing.
            if known && open.len() == depth {
                match draw.stencil.role {
                    ClipRole::Narrow => {
                        let near = |at: &[f32; 4]| at.iter().all(|v| v.abs() <= clip_bands::FAR);
                        open.push(Made {
                            draw: draw.clone(),
                            within: self.reach_of(index, extent),
                            near: reach.as_ref().is_some_and(near),
                            shape: None,
                        });
                    }
                    ClipRole::Widen => {
                        let Some(mut made) = open.pop() else {
                            draws.push(draw);
                            reaches.push(reach);
                            continue;
                        };
                        let undone = draw.covered(&self.vertices, &self.indices, extent);
                        let undone = undone.unwrap_or(Scissor::EMPTY).intersect(own);
                        let holds = |area: Scissor| undone.intersect(area) == area;
                        // Else some of it is left, under whatever comes next. The box
                        // may be more than was touched, for what lies beside the target.
                        known = holds(made.within.unwrap_or(whole))
                            || made
                                .shape
                                .get_or_insert_with(|| shape_of(&made.draw))
                                .as_ref()
                                .is_some_and(|shape| holds(shape.touched));
                        // A pixel of the stencil alone is a fraction of one shaded, so a
                        // corner is worth many more of them than in `worth`.
                        const A_CORNER: u64 = 128;
                        let least = pixels(over);
                        let count = u64::from(made.draw.index_count) * A_CORNER;
                        if known && count < least {
                            let shape = made.shape.get_or_insert_with(|| shape_of(&made.draw));
                            let area = shape.as_ref().map_or(u64::MAX, |shape| shape.area);
                            if area.saturating_add(count) < least {
                                draw.first_index = made.draw.first_index;
                                draw.index_count = made.draw.index_count;
                                draw.clip = made.draw.clip;
                                changed += 1;
                            }
                        }
                    }
                    ClipRole::Content
                        if draw.destination.is_none() && !draw.blend.needs_advanced_equation() =>
                    {
                        let Some(made) = open.last_mut() else {
                            draws.push(draw);
                            reaches.push(reach);
                            continue;
                        };
                        let around = made
                            .within
                            .filter(|_| made.near)
                            .map_or(whole, |area| clip_bands::around(area, extent));
                        let boxed = pixels(over.intersect(around));
                        taken.clear();
                        // Bands are looked at where they could be worth the walk over the
                        // clip's triangles: not in one band, nor for a few pixels a corner.
                        // And not for shading that reads the pixels beside it, which may
                        // change at the edge of a scissor. The box's edge is a pixel or
                        // more from all that shows, and a band's crosses it.
                        let walk = match made.shape {
                            Some(_) => 0,
                            None => u64::from(made.draw.index_count) * 16,
                        };
                        let least = worth(draw.index_count, 1).saturating_add(walk);
                        if boxed > least
                            && !clip_bands::in_one_band(around)
                            && !draw.material.needs_screen_derivatives()
                        {
                            let shape = made.shape.get_or_insert_with(|| shape_of(&made.draw));
                            let bands = shape.as_ref().map_or(&[][..], |shape| &shape.bands);
                            let shown = bands.iter().map(|area| area.intersect(over));
                            let shown = shown.filter(|area| !area.is_empty());
                            let (seen, times) = shown.fold((0, 0), |(seen, times), area| {
                                (seen + pixels(area), times + 1)
                            });
                            let more = worth(draw.index_count, usize::max(times, 1) - 1);
                            let saved = boxed.saturating_sub(seen);
                            // The walk over its triangles only where it may matter.
                            if times > 0
                                && saved > more
                                && saved as f64 * self.filled(&draw, reach) > more as f64
                            {
                                let bands = bands.iter().copied();
                                taken.extend(bands.filter(|area| !area.intersect(over).is_empty()));
                            }
                        }
                        if taken.is_empty() && boxed < pixels(over) {
                            taken.push(around);
                        }
                        if !taken.is_empty() {
                            changed += 1;
                            // To where the clip is, not to where the draw reaches, whose
                            // own edge is one that shows. Nothing at all where the two
                            // do not meet.
                            let areas = taken.iter().map(|area| area.intersect(own));
                            draws.extend(areas.filter(|area| !area.is_empty()).map(|area| {
                                BatchDraw {
                                    clip: Some(area),
                                    ..draw.clone()
                                }
                            }));
                            reaches.resize(draws.len(), reach);
                            continue;
                        }
                    }
                    ClipRole::Content => {}
                }
            }
            draws.push(draw);
            reaches.push(reach);
        }
        self.draws = draws;
        self.reaches = reaches;
        self.last_color = None;
        changed
    }

    /// How much of the box a draw lies in its triangles fill, one being all of it.
    fn filled(&self, draw: &BatchDraw, reach: Option<[f32; 4]>) -> f64 {
        let Some([left, low, right, high]) = reach.map(|at| at.map(f64::from)) else {
            return 1.0;
        };
        let filled = clip_bands::area(self.triangles(draw)) / ((right - left) * (high - low));
        // Neither of these is a number where the box is a line.
        if filled < 1.0 {
            filled
        } else {
            1.0
        }
    }

    /// The corners of each of a draw's triangles, in clip space. One that names a
    /// vertex that is not there has none for a place.
    fn triangles(&self, draw: &BatchDraw) -> impl Iterator<Item = [[f32; 3]; 3]> + '_ {
        let first = draw.first_index as usize;
        let range = first..first.saturating_add(draw.index_count as usize);
        let named = self.indices.get(range).unwrap_or(&[]);
        named.chunks_exact(3).map(|corners| {
            [corners[0], corners[1], corners[2]].map(|index| {
                let vertex = self.vertices.get(index as usize);
                vertex.map_or([f32::NAN; 3], |vertex| vertex.position)
            })
        })
    }
}

/// What `times` draws of `indices` are taken to cost, in pixels the stencil refuses.
///
/// For [`Batch::confine_to_clips`], measured with it. Taken for nothing, an animation of
/// thousands of shapes with many corners took 13.5 ms of GPU time a frame on a Raspberry
/// Pi 5 where it takes 12.0, and 34.6 on a Pi 4 where it takes 31.1. From four pixels an
/// index to sixteen neither was slower for it, and one of long clips on a slant had all
/// there was to gain, 23.8 to 19.0 ms on the Pi 5; at 64 it had lost a quarter of that.
fn worth(indices: u32, times: usize) -> u64 {
    const AN_INDEX: u64 = 8;
    const A_DRAW: u64 = 256;
    (u64::from(indices) * AN_INDEX + A_DRAW) * times as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRI: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];

    /// What a pass changes is where its draws after the redraw land, and is
    /// not told where the picture would not do as a part.
    #[test]
    fn what_a_pass_changes_is_told_only_where_a_part_would_serve() {
        use crate::material::{Sampling, TileMode};
        const SIZE: Extent2D = Extent2D::new(64, 64);
        let picture = |slot| Material::Image {
            to_local: [0.0; 12],
            slot,
            alpha: 1.0,
            tile: [TileMode::Clamp; 2],
            sampling: Sampling::Linear,
            source: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
        };
        let push = |batch: &mut Batch, at, side, material, blend, clip| {
            let none = ColorFilter::None;
            batch
                .push_with(
                    &square(at, side),
                    &[0, 1, 2],
                    material,
                    none,
                    blend,
                    clip,
                    ClipState::UNCLIPPED,
                )
                .expect("push");
        };
        let begun = |clip| {
            let mut batch = Batch::new();
            push(
                &mut batch,
                [-1.0, -1.0],
                2.0,
                picture(3),
                BlendMode::Src,
                clip,
            );
            batch.note_redraw(3);
            batch
        };
        let over = BlendMode::SrcOver;
        let small = |batch: &mut Batch, material| {
            push(batch, [0.0, 0.0], 0.5, material, over, None);
        };

        let mut batch = begun(None);
        assert_eq!(batch.changes_only(SIZE), None, "nothing after it");
        small(&mut batch, picture(2));
        let changed = Scissor::new(32, 16, 16, 16);
        assert_eq!(batch.changes_only(SIZE), Some((3, changed)));

        // The picture itself, read by a draw that may look anywhere in it.
        let mut batch = begun(None);
        small(&mut batch, picture(3));
        assert_eq!(batch.changes_only(SIZE), None, "read again");

        // A redraw of a part, as culling leaves one.
        let mut batch = begun(Some(Scissor::new(0, 0, 64, 40)));
        small(&mut batch, picture(2));
        assert_eq!(batch.changes_only(SIZE), None, "a redraw narrowed");

        // A caller's program, which may ask where its pixel is.
        let mut batch = begun(None);
        let program = Material::Runtime {
            program: 0,
            uniforms: Vec::new(),
            to_local: [0.0; 12],
            textures: [None; crate::MAX_EFFECT_TEXTURES],
            sampling: Sampling::Linear,
        };
        small(&mut batch, program);
        assert_eq!(batch.changes_only(SIZE), None, "a program");

        // Under clips: each draw by those in force where it stands, an undone
        // one no longer counting.
        let at = |role, reference| ClipState { role, reference };
        let step = |batch: &mut Batch, corner: [f32; 2], side, state| {
            let none = ColorFilter::None;
            batch
                .push_with(
                    &square(corner, side),
                    &[0, 1, 2],
                    picture(2),
                    none,
                    over,
                    None,
                    state,
                )
                .expect("push");
        };
        let all = ([-1.0, -1.0], 2.0);
        let mut batch = begun(None);
        step(&mut batch, [-1.0, 0.5], 0.5, at(ClipRole::Narrow, 0));
        step(&mut batch, all.0, all.1, at(ClipRole::Content, 1));
        let first = Scissor::new(0, 0, 16, 16);
        assert_eq!(batch.changes_only(SIZE), Some((3, first)));
        step(&mut batch, [-1.0, 0.5], 0.5, at(ClipRole::Widen, 1));
        step(&mut batch, [0.0, 0.5], 0.5, at(ClipRole::Narrow, 0));
        step(&mut batch, [0.0, 0.75], 0.25, at(ClipRole::Narrow, 1));
        step(&mut batch, all.0, all.1, at(ClipRole::Content, 2));
        let both = Scissor::new(0, 0, 40, 16);
        assert_eq!(batch.changes_only(SIZE), Some((3, both)));

        // A draw whose place is not known.
        let mut batch = begun(None);
        small(&mut batch, picture(2));
        small(&mut batch, picture(1));
        assert_eq!(batch.changes_only(SIZE), Some((3, changed)));
        batch.reaches[1] = None;
        assert_eq!(batch.changes_only(SIZE), None, "a draw anywhere");
    }

    /// A square of `side` in clip space with its low corner at `at`.
    fn square(at: [f32; 2], side: f32) -> [[f32; 2]; 3] {
        [at, [at[0] + side, at[1]], [at[0] + side, at[1] + side]]
    }

    fn drawn(batch: &mut Batch, at: [f32; 2], side: f32, blend: BlendMode, stencil: ClipState) {
        batch
            .push_with(
                &square(at, side),
                &[0, 1, 2],
                Material::Solid([0.5; 4]),
                ColorFilter::None,
                blend,
                None,
                stencil,
            )
            .expect("push");
    }

    /// The copy serves a read that lies clear of everything drawn since it
    /// was made, and no read that lies over any of it.
    #[test]
    fn a_copy_serves_where_nothing_was_drawn_after_it() {
        let mut batch = Batch::new();
        let plain = ClipState::UNCLIPPED;
        // Before any copy there is none to serve.
        assert_eq!(batch.copy_serving(None), None);
        drawn(&mut batch, [-1.0, -1.0], 2.0, BlendMode::Src, plain);
        batch.note_copy(7);
        // What was drawn before the copy is in it.
        assert_eq!(batch.copy_serving(None), Some(7));
        assert_eq!(batch.copy_serving(Some([-1.0, -1.0, 1.0, 1.0])), Some(7));

        drawn(&mut batch, [0.5, 0.5], 0.25, BlendMode::SrcOver, plain);
        assert_eq!(batch.copy_serving(None), None, "something was drawn");
        assert_eq!(batch.copy_serving(Some([-0.9, -0.9, -0.2, -0.2])), Some(7));
        assert_eq!(batch.copy_serving(Some([0.6, 0.6, 0.7, 0.7])), None);
        // Over a part of it, and around all of it.
        assert_eq!(batch.copy_serving(Some([0.7, 0.7, 0.9, 0.9])), None);
        assert_eq!(batch.copy_serving(Some([0.0, 0.0, 1.0, 1.0])), None);
        // Sharing an edge is taken to be over it.
        assert_eq!(batch.copy_serving(Some([0.75, 0.5, 0.9, 0.7])), None);
        assert_eq!(batch.copy_serving(Some([0.0, 0.5, 0.5, 0.7])), None);
        // A cell clear of it on each side is clear of it.
        let cell = 2.0 / TOUCH_CELLS as f32;
        assert_eq!(
            batch.copy_serving(Some([0.0, 0.0, 0.5 - 2.0 * cell, 1.0])),
            Some(7)
        );
        assert_eq!(
            batch.copy_serving(Some([0.75 + 2.0 * cell, 0.0, 1.0, 1.0])),
            Some(7)
        );
        // A read whose box is not of numbers is a read of everything.
        assert_eq!(batch.copy_serving(Some([f32::NAN, 0.0, 0.1, 0.1])), None);
        assert_eq!(
            batch.copy_serving(Some([-0.9, f32::INFINITY, -0.8, -0.8])),
            None
        );

        // A new copy starts over, and so does an emptied batch.
        batch.note_copy(9);
        assert_eq!(batch.copy_serving(None), Some(9));
        batch.clear();
        assert_eq!(batch.copy_serving(None), None);
    }

    /// A square of `color` at `at`, clipped to `clip`.
    fn colored(batch: &mut Batch, at: f32, color: [f32; 4], blend: BlendMode, clip: ClipState) {
        batch
            .push_with(
                &square([at, 0.0], 0.25),
                &[0, 1, 2],
                Material::Solid(color),
                ColorFilter::None,
                blend,
                None,
                clip,
            )
            .expect("push");
    }

    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const FAINT: [f32; 4] = [0.5, 1.0, 0.0, 0.5];
    const TINT: ColorFilter = ColorFilter::Blend {
        color: FAINT,
        mode: BlendMode::SrcATop,
    };

    #[test]
    fn plain_colors_become_one_draw_and_keep_their_colors() {
        let mut batch = Batch::new();
        for (at, color) in [(-1.0, RED), (-0.5, FAINT), (0.0, WHITE), (0.5, FAINT)] {
            colored(
                &mut batch,
                at,
                color,
                BlendMode::SrcOver,
                ClipState::UNCLIPPED,
            );
        }
        assert_eq!(batch.draws().len(), 4);
        assert_eq!(batch.join_draws(), 3);
        let draw = &batch.draws()[0];
        assert_eq!((draw.first_index, draw.index_count), (0, 12));
        assert_eq!(draw.material, Material::Solid(WHITE));
        let premultiplied = [0.25, 0.5, 0.0, 0.5];
        let colors: Vec<_> = batch.vertices().iter().map(|v| v.color).collect();
        for (of, want) in colors
            .chunks(3)
            .zip([RED, premultiplied, WHITE, premultiplied])
        {
            assert_eq!(of, [want; 3]);
        }
        // Around all of them, for whoever asks where the draw lies.
        assert_eq!(batch.reaches, [Some([-1.0, 0.0, 0.75, 0.25])]);
        // Done once, there is nothing left to do.
        assert_eq!(batch.join_draws(), 0);
    }

    /// A draw between two of a kind, and one with nothing to join, is as it
    /// was, down to its material.
    #[test]
    fn what_differs_in_more_than_color_is_left_alone() {
        let over = BlendMode::SrcOver;
        let plain = ClipState::UNCLIPPED;
        let shaped = ClipState::content(1);
        for (blend, clip) in [
            (BlendMode::Plus, plain),
            (over, shaped),
            // Which of two the device may blend in one draw is for `push` to
            // say, by where they lie.
            (BlendMode::Overlay, plain),
        ] {
            let mut batch = Batch::new();
            colored(&mut batch, -1.0, RED, over, plain);
            colored(&mut batch, -0.5, FAINT, blend, clip);
            colored(&mut batch, 0.0, RED, over, plain);
            let before = batch.clone();
            assert_eq!(batch.join_draws(), 0, "{blend:?}");
            assert_eq!(batch.vertices(), before.vertices());
            for (now, then) in batch.draws().iter().zip(before.draws()) {
                assert_eq!(now.material, then.material);
            }
        }
    }

    /// Two meshes of one shape and place, alike but for what `change` does to
    /// the second, and how many draws they are joined.
    fn joined(change: impl Fn(&mut BatchDraw)) -> usize {
        let mut batch = Batch::new();
        for _ in 0..2 {
            let clip = ClipState::UNCLIPPED;
            colored(&mut batch, 0.0, RED, BlendMode::SrcOver, clip);
            // As drawn from two calls that `push` had a reason to keep apart.
            batch.last_color = None;
        }
        assert_eq!(batch.draws.len(), 2);
        change(&mut batch.draws[1]);
        batch.join_draws();
        batch.draws.len()
    }

    /// What a clip's draw added goes, all of it, and only where it is the
    /// last draw, by itself, and one that writes no color.
    #[test]
    fn a_clip_draw_is_taken_back_whole() {
        let mut batch = Batch::new();
        let content = ClipState::content(1);
        drawn(&mut batch, [-1.0, -1.0], 0.5, BlendMode::SrcOver, content);
        let held = [batch.vertices().len(), batch.indices().len()];
        let widen = ClipState::widen(1);
        drawn(&mut batch, [0.5, 0.5], 0.25, BlendMode::Src, widen);
        // One that joined it is not the draw to take.
        let both = [batch.vertices().len(), batch.indices().len()];
        drawn(&mut batch, [0.0, 0.5], 0.25, BlendMode::Src, widen);
        assert_eq!(batch.draws().len(), 2);
        assert!(!batch.take_back_clip_draw(both[0], both[1]));
        assert!(batch.take_back_clip_draw(held[0], held[1]));
        assert_eq!([batch.vertices().len(), batch.indices().len()], held);
        assert_eq!(batch.draws().len(), 1);
        assert!(!batch.take_back_clip_draw(0, 0), "a draw of color");
        // The boxes of the draws are still each its own draw's.
        drawn(&mut batch, [0.0, 0.0], 0.5, BlendMode::Src, content);
        assert_eq!(batch.reaches.len(), batch.draws().len());
        assert_eq!(batch.reaches[1], Some([0.0, 0.0, 0.5, 0.5]));
    }

    #[test]
    fn draws_are_joined_only_where_everything_else_agrees() {
        assert_eq!(joined(|_| {}), 1, "the ones below differ from this");
        assert_eq!(joined(|d| d.first_index += 3), 2, "not the next indices");
        assert_eq!(joined(|d| d.blend = BlendMode::Plus), 2);
        assert_eq!(joined(|d| d.clip = Some(Scissor::new(0, 0, 4, 4))), 2);
        assert_eq!(joined(|d| d.stencil = ClipState::content(1)), 2);
        assert_eq!(joined(|d| d.filter = TINT), 2);
        assert_eq!(joined(|d| d.tint_blend = BlendMode::Plus), 2);
        assert_eq!(joined(|d| d.opacity = 0.5), 2);
        assert_eq!(joined(|d| d.paint_at_texture_coords = true), 2);
        assert_eq!(joined(|d| d.onto_opaque = true), 2);
        assert_eq!(joined(|d| d.offset = Some([8, 0])), 2);
        assert_eq!(joined(|d| d.dither_from = [1, 0]), 2);
        assert_eq!(joined(|d| d.material = Material::Solid(RED)), 2);
        assert_eq!(joined(|d| d.destination = Some(0)), 2);
    }

    /// A device's advanced blend may need a barrier between two draws that
    /// overlap, which `push` keeps apart for it. Joining must not undo that,
    /// and does not where the mode is left to the factors for an opaque target.
    #[test]
    fn overlapping_advanced_blends_stay_apart() {
        for (opaque, blend, draws) in [
            (false, BlendMode::Overlay, 2),
            (false, BlendMode::Multiply, 2),
            (true, BlendMode::Multiply, 1),
        ] {
            let mut batch = Batch::new();
            batch.set_onto_opaque(opaque);
            for _ in 0..2 {
                colored(&mut batch, 0.0, RED, blend, ClipState::UNCLIPPED);
            }
            batch.join_draws();
            assert_eq!(batch.draws().len(), draws, "{blend:?}, {opaque}");
        }
    }

    /// Where a color stays in the material.
    #[test]
    fn a_color_that_cannot_move_stays_in_its_material() {
        let stays = |color, filter, tint_blend| {
            let mut batch = Batch::new();
            let vertices = TRI.map(|at| Vertex::new(at, [0.0; 2]));
            batch
                .push_mesh_tinted(
                    &vertices,
                    &[0, 1, 2],
                    Material::Solid(color),
                    filter,
                    BlendMode::SrcOver,
                    None,
                    ClipState::UNCLIPPED,
                    tint_blend,
                    1.0,
                    false,
                )
                .expect("push");
            let white = batch.vertices().iter().all(|v| v.color == WHITE);
            let own = matches!(batch.draws()[0].material, Material::Solid(c) if c == color);
            assert_eq!(white, own, "in one place and not in two");
            own
        };
        let (none, modulate) = (ColorFilter::None, BlendMode::Modulate);
        assert!(!stays(RED, none, modulate));
        assert!(stays(RED, TINT, modulate));
        // The operands of any other are not to trade places.
        assert!(stays(RED, none, BlendMode::SrcOver));
        // Interpolated, an infinity is not a number.
        assert!(stays([f32::INFINITY, 0.0, 0.0, 1.0], none, modulate));
        assert!(stays([0.5, 0.0, 0.0, f32::INFINITY], none, modulate));
        assert!(stays([f32::MAX, 0.0, 0.0, 2.0], none, modulate));
    }

    /// Replacing is the same done twice, whatever the alpha.
    #[test]
    fn a_translucent_replacement_splits() {
        for (blend, splits) in [(BlendMode::Src, true), (BlendMode::SrcOver, false)] {
            let mut batch = Batch::new();
            colored(&mut batch, 0.0, FAINT, blend, ClipState::UNCLIPPED);
            let draw = &batch.draws()[0];
            assert_eq!(
                draw.splits_safely(batch.vertices(), batch.indices()),
                splits
            );
        }
    }

    /// A mesh's own colors multiply its material, and are not written over.
    #[test]
    fn a_mesh_with_colors_of_its_own_keeps_them() {
        let mut batch = Batch::new();
        let plain = ClipState::UNCLIPPED;
        colored(&mut batch, -1.0, RED, BlendMode::SrcOver, plain);
        let mesh = TRI.map(|at| Vertex::new(at, [0.0; 2]).with_color(FAINT));
        batch
            .push_mesh(
                &mesh,
                &[0, 1, 2],
                Material::Solid(FAINT),
                ColorFilter::None,
                BlendMode::SrcOver,
                None,
                plain,
            )
            .expect("push");
        assert_eq!(batch.join_draws(), 0);
        assert_eq!(batch.vertices()[3].color, FAINT);
    }

    /// The pieces culling cuts a draw into read the same indices, and only the
    /// one that a neighbor goes on from is joined to it.
    #[test]
    fn a_piece_of_a_draw_is_not_joined_to_another() {
        let mut batch = Batch::new();
        let plain = ClipState::UNCLIPPED;
        colored(&mut batch, -0.5, FAINT, BlendMode::SrcOver, plain);
        colored(&mut batch, 0.0, RED, BlendMode::SrcOver, plain);
        batch.draws.insert(0, batch.draws[0].clone());
        batch.reaches.insert(0, batch.reaches[0]);
        assert_eq!(batch.join_draws(), 1);
        let ranges = batch.draws().iter().map(|d| (d.first_index, d.index_count));
        assert_eq!(ranges.collect::<Vec<_>>(), [(0, 3), (0, 6)]);
    }

    /// Joining waits for the pass to be finished: until then each is a draw
    /// that can hide another, or be left out of a part of the pass.
    #[test]
    fn colors_are_draws_of_their_own_until_joined() {
        let mut batch = Batch::new();
        let plain = ClipState::UNCLIPPED;
        for (at, color) in [(-1.0, RED), (-0.5, RED), (0.0, FAINT), (0.5, RED)] {
            colored(&mut batch, at, color, BlendMode::SrcOver, plain);
        }
        let counts: Vec<_> = batch.draws().iter().map(|d| d.index_count).collect();
        assert_eq!(counts, [6, 3, 3]);
    }

    /// What lies off the target is noted at its edge, a draw across all of
    /// it leaves nothing, and one whose box is not known is taken to.
    #[test]
    fn a_draw_is_noted_wherever_it_lies() {
        let plain = ClipState::UNCLIPPED;
        let mut batch = Batch::new();
        batch.note_copy(0);
        drawn(&mut batch, [-9.0, -9.0], 8.5, BlendMode::SrcOver, plain);
        assert_eq!(batch.copy_serving(Some([-1.0, -1.0, -0.9, -0.9])), None);
        assert_eq!(batch.copy_serving(Some([0.0, 0.0, 1.0, 1.0])), Some(0));
        // A read off the target is of its edge too.
        assert_eq!(batch.copy_serving(Some([-5.0, -5.0, -4.0, -4.0])), None);
        assert_eq!(batch.copy_serving(Some([4.0, 4.0, 5.0, 5.0])), Some(0));

        let mut batch = Batch::new();
        batch.note_copy(0);
        drawn(&mut batch, [-3.0, -3.0], 6.0, BlendMode::SrcOver, plain);
        for at in [-1.0, -0.5, 0.0, 0.5, 0.97] {
            assert_eq!(batch.copy_serving(Some([at, at, at, at])), None, "{at}");
        }

        let mut batch = Batch::new();
        batch.note_copy(0);
        let far = Vertex {
            position: [0.0, 0.0, 0.5],
            ..Vertex::at([0.0, 0.0])
        };
        batch
            .push_mesh(
                &[far, Vertex::at([0.1, 0.0]), Vertex::at([0.0, 0.1])],
                &[0, 1, 2],
                Material::Solid([0.5; 4]),
                ColorFilter::None,
                BlendMode::SrcOver,
                None,
                plain,
            )
            .expect("push");
        assert_eq!(batch.copy_serving(Some([0.8, 0.8, 0.9, 0.9])), None);
    }

    /// A draw that only narrows or widens a clip writes no color, and the
    /// copy holds what is under a read as it did before.
    #[test]
    fn making_a_clip_is_not_drawing_over_the_copy() {
        let mut batch = Batch::new();
        batch.note_copy(3);
        drawn(
            &mut batch,
            [-1.0, -1.0],
            2.0,
            BlendMode::Src,
            ClipState::narrow(0),
        );
        assert_eq!(batch.copy_serving(None), Some(3));
        drawn(
            &mut batch,
            [-1.0, -1.0],
            2.0,
            BlendMode::Src,
            ClipState::widen(1),
        );
        assert_eq!(batch.copy_serving(None), Some(3));
        drawn(
            &mut batch,
            [-1.0, -1.0],
            0.5,
            BlendMode::Src,
            ClipState::content(1),
        );
        assert_eq!(batch.copy_serving(None), None);
    }

    /// A draw is given the copy where nothing lay under it when the copy
    /// was named, whatever the same call drew before it, and is given none
    /// where something did.
    #[test]
    fn a_draw_reads_the_copy_only_where_it_was_clear_when_named() {
        let plain = ClipState::UNCLIPPED;
        let mode = BlendMode::Multiply;
        let slots = |batch: &Batch| {
            batch
                .draws()
                .iter()
                .map(|draw| draw.destination)
                .collect::<Vec<_>>()
        };

        let mut batch = Batch::new();
        batch.note_copy(0);
        batch.read_destination_from(4);
        assert!(batch.destination_fresh());
        // Two of one call, the second over the first: both read the copy.
        drawn(&mut batch, [0.0, 0.0], 0.5, mode, plain);
        drawn(&mut batch, [0.25, 0.25], 0.5, BlendMode::Screen, plain);
        assert_eq!(slots(&batch), [Some(4), Some(4)]);
        assert!(!batch.destination_fresh());

        // Named again for a call that lies clear of them, and for one that
        // does not: the recorder was to ask and did not.
        batch.read_destination_from(4);
        drawn(&mut batch, [-0.9, -0.9], 0.3, mode, plain);
        assert_eq!(slots(&batch)[2], Some(4));
        batch.read_destination_from(4);
        drawn(&mut batch, [0.5, 0.5], 0.3, mode, plain);
        assert_eq!(slots(&batch)[3], None);

        // A plain draw is noted and carries no slot.
        let mut batch = Batch::new();
        batch.note_copy(0);
        drawn(&mut batch, [0.0, 0.0], 0.5, BlendMode::SrcOver, plain);
        batch.read_destination_from(1);
        drawn(&mut batch, [0.2, 0.2], 0.1, mode, plain);
        drawn(&mut batch, [-0.8, -0.8], 0.1, mode, plain);
        assert_eq!(slots(&batch), [None, None, Some(1)]);

        // Without `note_copy`, the copy is taken to be of the target as it
        // was when the slot was first named.
        let mut batch = Batch::new();
        drawn(&mut batch, [-1.0, -1.0], 2.0, BlendMode::Src, plain);
        batch.read_destination_from(2);
        assert!(batch.destination_fresh());
        drawn(&mut batch, [0.0, 0.0], 0.5, mode, plain);
        assert_eq!(slots(&batch)[1], Some(2));
        // And is known by no mark.
        assert_eq!(batch.copy_serving(Some([-0.9, -0.9, -0.8, -0.8])), None);
        // Forgotten, an advanced draw carries none.
        batch.forget_destination();
        drawn(&mut batch, [-0.9, -0.9], 0.2, mode, plain);
        assert_eq!(slots(&batch)[2], None);
        // Named again, by a recorder that says nothing of when its copies
        // were made, the copy is new: a draw over all of the above reads it.
        batch.read_destination_from(6);
        assert!(batch.destination_fresh());
        drawn(&mut batch, [-1.0, -1.0], 2.0, mode, plain);
        assert_eq!(slots(&batch)[3], Some(6));
    }

    /// A fill blended in the shader replaces what it covers, and a mesh, whose
    /// pieces can differ where they overlap, leaves the rest to the blend unit
    /// where there is one.
    #[test]
    fn only_a_mesh_is_composited_after_blending_in_the_shader() {
        let eight_bit = crate::PixelFormat::Rgba8Unorm;
        let at = crate::material::layout::FILTER_PARAMS + 1;
        let drawn = |mesh: bool| {
            let mut batch = Batch::new();
            batch.read_destination_from(0);
            let gray = Material::Solid([0.5; 4]);
            let blend = BlendMode::Multiply;
            if mesh {
                let vertices = TRI.map(|at| Vertex {
                    uv: at,
                    ..Vertex::at(at)
                });
                let unclipped = ClipState::UNCLIPPED;
                batch
                    .push_mesh(
                        &vertices,
                        &[0, 1, 2],
                        gray,
                        ColorFilter::None,
                        blend,
                        None,
                        unclipped,
                    )
                    .expect("push");
            } else {
                batch.push(&TRI, &[0, 1, 2], gray, blend).expect("push");
            }
            let draw = &batch.draws()[0];
            let whole =
                |blends| draw.to_uniform_sampling(eight_bit, blends, |_| None)[at] >= 1024.0;
            (draw.unit_blend(), whole(true), whole(false))
        };
        assert_eq!(drawn(false), (BlendMode::Src, true, true));
        assert_eq!(drawn(true), (BlendMode::SrcOver, false, true));
    }

    /// Batches placed in boxes of one target keep to them, scissor, geometry
    /// and what they read of a destination alike.
    #[test]
    fn placed_batches_are_drawn_as_one() {
        let gray = Material::Solid([0.5; 4]);
        let indices = [0, 1, 2];
        let part = |clip: Option<Scissor>, reads: bool| {
            let mut batch = Batch::new();
            let mut blend = BlendMode::SrcOver;
            if reads {
                let region = DestinationRegion {
                    origin: [96, 40],
                    extent: Extent2D::new(128, 128),
                };
                batch.read_destination_region(3, region, [-1.0, -1.0, 1.0, 1.0]);
                blend = BlendMode::Overlay;
            }
            batch
                .push_clipped(&TRI, &indices, gray.clone(), blend, clip)
                .expect("push");
            batch
        };
        let mut whole = part(None, false);
        whole.place([100, 50], Scissor::new(0, 0, 24, 16));
        let mut second = part(Some(Scissor::new(90, 55, 20, 40)), true);
        second.place([100, 50], Scissor::new(24, 8, 24, 16));
        let mut outside = part(Some(Scissor::new(0, 0, 20, 40)), false);
        outside.place([100, 50], Scissor::new(48, 0, 24, 16));
        whole.append(&second);
        whole.append(&outside);

        let draws = whole.draws();
        assert_eq!(draws.len(), 3);
        assert_eq!(draws[0].clip, Some(Scissor::new(0, 0, 24, 16)));
        assert_eq!(draws[0].offset, Some([-100, -50]));
        assert_eq!(draws[1].clip, Some(Scissor::new(24, 13, 10, 11)));
        assert_eq!(draws[1].offset, Some([-76, -42]));
        let region = draws[1].destination_region.expect("a region");
        assert_eq!(region.origin, [20, -2]);
        assert!(draws[2].clip.expect("a scissor").is_empty());
        assert_eq!(
            draws.iter().map(|d| d.first_index).collect::<Vec<_>>(),
            [0, 3, 6]
        );
        assert_eq!(whole.indices(), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(whole.vertices().len(), 9);

        // One more like the last, scissor and all, is not joined to it, since
        // the last has a place of its own.
        let into = Scissor::new(72, 0, 24, 16);
        let mut last = part(None, false);
        last.place([100, 50], into);
        whole.append(&last);
        whole
            .push_clipped(&TRI, &indices, gray, BlendMode::SrcOver, Some(into))
            .expect("push");
        assert_eq!(whole.draws().len(), 5);
        assert_eq!(whole.draws()[4].offset, None);
    }

    /// Two parts can lie at one place in one texture, being at places of the
    /// target as far apart. The draws reading them stay two, so that a later
    /// part under one does not look through the other.
    #[test]
    fn draws_that_read_two_parts_are_not_joined() {
        let mut batch = Batch::new();
        let region = DestinationRegion {
            origin: [0, 0],
            extent: Extent2D::new(128, 128),
        };
        for reads_anew in [true, false, true] {
            if reads_anew {
                batch.read_destination_region(3, region, [-1.0, -1.0, 1.0, 1.0]);
            }
            let gray = Material::Solid([0.5; 4]);
            batch
                .push(&TRI, &[0, 1, 2], gray, BlendMode::Overlay)
                .expect("push");
        }
        let counts: Vec<_> = batch.draws().iter().map(|draw| draw.index_count).collect();
        assert_eq!(counts, [6, 3]);
    }

    /// Two draws sent as one are pieces if either is.
    #[test]
    fn a_fill_joined_by_a_mesh_is_one_of_pieces() {
        let mut batch = Batch::new();
        batch.read_destination_from(0);
        let gray = Material::Solid([0.5; 4]);
        let indices = [0, 1, 2];
        batch
            .push(&TRI, &indices, gray.clone(), BlendMode::Multiply)
            .expect("push");
        assert!(!batch.draws()[0].pieces);
        let vertices = TRI.map(|at| Vertex {
            uv: at,
            ..Vertex::at(at)
        });
        let (filter, blend) = (ColorFilter::None, BlendMode::Multiply);
        let stencil = ClipState::UNCLIPPED;
        batch
            .push_mesh(&vertices, &indices, gray, filter, blend, None, stencil)
            .expect("push");
        assert_eq!(batch.draws().len(), 1);
        assert!(batch.draws()[0].pieces);
    }

    /// A draw carrying just the material, since the dither depends on nothing
    /// else about it.
    fn draw_of(material: Material) -> BatchDraw {
        BatchDraw {
            first_index: 0,
            index_count: 3,
            material,
            filter: ColorFilter::None,
            blend: BlendMode::SrcOver,
            clip: None,
            stencil: ClipState::UNCLIPPED,
            tint_blend: BlendMode::Modulate,
            opacity: 1.0,
            paint_at_texture_coords: false,
            destination: None,
            destination_region: None,
            dither_from: [0; 2],
            pieces: false,
            onto_opaque: false,
            offset: None,
        }
    }

    /// Where a pass starts reaches the shader for every start, beside the flag
    /// for a gradient read at a mesh's coordinates and not over it, and with
    /// the shader that reads it; and a draw that is not dithered, or whose
    /// pass starts on the tile, has neither.
    #[test]
    fn where_a_pass_starts_is_packed_for_the_shader_that_reads_it() {
        use crate::material::layout::{DITHER_FROM, GEOMETRY};
        let target = crate::PixelFormat::Rgba8Unorm;
        for from in 0..64u8 {
            let from = [from % 8, from / 8];
            for coordinates in [false, true] {
                let mut draw = draw_of(wash());
                draw.paint_at_texture_coords = coordinates;
                let plain = draw.to_uniform(target);
                assert!(!draw.shader_variant().places_dither);
                draw.dither_from = from;
                let packed = draw.to_uniform(target);
                let moved = from != [0, 0];
                assert_eq!(draw.shader_variant().places_dither, moved);
                assert_eq!(packed[GEOMETRY] > 0.5, coordinates, "{from:?}");
                for (at, start) in from.into_iter().enumerate() {
                    let held = packed[DITHER_FROM + at];
                    assert_eq!(held.to_bits() & 7, u32::from(start), "{from:?}");
                    assert!(!moved || held.is_normal());
                }
                if !moved {
                    assert_eq!(packed, plain);
                }
            }
            let mut solid = draw_of(Material::solid([1.0; 4]));
            let plain = solid.to_uniform(target);
            solid.dither_from = from;
            assert_eq!(solid.to_uniform(target), plain);
            assert!(!solid.shader_variant().places_dither);
        }
    }

    fn wash() -> crate::Material {
        crate::Material::LinearGradient {
            axis: [1.0, 0.0],
            to_local: [0.0; 12],
            stops: vec![
                crate::Stop::new([0.0, 0.0, 0.0, 1.0], 0.0),
                crate::Stop::new([1.0, 1.0, 1.0, 1.0], 1.0),
            ],
            ramp: None,
            tile: crate::TileMode::Clamp,
        }
    }

    /// The dither amplitude follows the material, not the shader's reading of
    /// the material's kind.
    ///
    /// This is the contract that replaced a branch in `solid.wgsl`. The shader
    /// could only ask what kind a draw was, so a second route to a gradient
    /// under another kind stopped dithering silently -- which is how the
    /// reverted fast-gradient attempt lost it. See `Material::dithers` and §19
    /// of `docs/non-parity.md`.
    #[test]
    fn only_a_material_that_asks_for_a_dither_gets_an_amplitude() {
        let dither = crate::material::layout::DITHER;
        let eight_bit = crate::PixelFormat::Rgba8Unorm;

        let gradient = draw_of(wash()).to_uniform(eight_bit);
        assert!(
            gradient[dither] > 0.0,
            "a gradient on an eight-bit target got no dither"
        );

        let solid = draw_of(Material::Solid([1.0, 0.0, 0.0, 1.0])).to_uniform(eight_bit);
        assert_eq!(
            solid[dither], 0.0,
            "a solid fill was dithered, which adds noise to a flat color"
        );
    }

    /// And a target with no quantum to bridge gets none whatever the material
    /// asks for: half's precision is relative, so there is no step to straddle.
    #[test]
    fn a_float_target_gets_no_dither_even_for_a_gradient() {
        let dither = crate::material::layout::DITHER;
        let packed = draw_of(wash()).to_uniform(crate::PixelFormat::Rgba16Float);
        assert_eq!(packed[dither], 0.0, "a float target was dithered");
    }

    /// A runtime effect's block is the caller's floats and its mapping, and
    /// nothing a draw writes after the material reaches it.
    ///
    /// Until 0.4.4 every draw had its filter code, tint blend, dither and
    /// opacity written over the block's last floats, and a mesh a flag over its
    /// twenty-first, effects included: a program reading those read this
    /// renderer's numbers. Faded, on a mesh, and under a tint blend here, so
    /// each of those writes would show if it came back.
    #[test]
    fn a_runtime_effect_keeps_the_whole_block_it_packed() {
        let uniforms: Vec<f32> = (0..crate::material::layout::RUNTIME_TO_LOCAL)
            .map(|i| i as f32 + 0.5)
            .collect();
        let to_local = [
            2.0, 0.0, 0.0, 0.0, //
            0.0, 3.0, 0.0, 0.0, //
            4.0, 5.0, 1.0, 0.0,
        ];
        let mut draw = draw_of(Material::Runtime {
            program: 0,
            uniforms: uniforms.clone(),
            to_local,
            textures: [None; crate::MAX_EFFECT_TEXTURES],
            sampling: crate::Sampling::Linear,
        });
        draw.opacity = 0.5;
        draw.paint_at_texture_coords = true;
        draw.tint_blend = BlendMode::Multiply;
        let packed = draw.to_uniform(crate::PixelFormat::Rgba8Unorm);
        let at = crate::material::layout::RUNTIME_TO_LOCAL;
        assert_eq!(&packed[..at], &uniforms[..], "the caller's floats");
        assert_eq!(&packed[at..], &to_local[..], "the mapping");
    }

    /// Two stops, and the gradient shader's: nothing else gets the pipeline
    /// that draws two alone, which would leave a third color out.
    #[test]
    fn only_a_simple_gradient_of_two_stops_is_drawn_as_one() {
        let stop = |at: f32| crate::Stop::new([at, 0.5, 0.2, 0.7], at);
        let to_local = [0.0; 12];
        let with = |radial: bool, count: usize, tile: crate::TileMode, ramp: Option<u32>| {
            let stops = (0..count).map(|at| stop(at as f32 / 8.0)).collect();
            draw_of(match radial {
                true => Material::RadialGradient {
                    to_local,
                    stops,
                    ramp,
                    tile,
                },
                false => Material::LinearGradient {
                    axis: [1.0, 0.0],
                    to_local,
                    stops,
                    ramp,
                    tile,
                },
            })
        };
        use crate::TileMode::{Clamp, Repeat};
        for radial in [false, true] {
            for count in 0..=6 {
                let draw = with(radial, count, Clamp, None);
                assert_eq!(draw.draws_two_stops(), count == 2, "{count}");
            }
            assert!(!with(radial, 2, Repeat, None).draws_two_stops());
            assert!(!with(radial, 2, Clamp, Some(0)).draws_two_stops());
            let mut at_coordinates = with(radial, 2, Clamp, None);
            at_coordinates.paint_at_texture_coords = true;
            assert!(!at_coordinates.draws_two_stops());
            let mut blended = with(radial, 2, Clamp, None);
            blended.destination = Some(0);
            assert!(!blended.draws_two_stops());
        }
        assert!(!draw_of(Material::Solid([1.0; 4])).draws_two_stops());
    }

    /// A gradient of two stops and one of three are drawn by two pipelines.
    #[test]
    fn gradients_of_two_stops_and_of_three_are_bound_apart() {
        let mut three = wash();
        if let Material::LinearGradient { stops, .. } = &mut three {
            stops.push(crate::Stop::new([1.0; 4], 1.0));
        }
        let mut batch = Batch::new();
        for material in [wash(), wash(), three.clone(), three, wash()] {
            batch.draws.push(draw_of(material));
        }
        assert_eq!(batch.pipeline_binds(), 3);
    }

    /// A gradient read at a mesh's coordinates is the core's: the gradient
    /// shader reads the fragment's position and nothing else.
    #[test]
    fn a_gradient_at_texture_coordinates_is_the_cores() {
        let mut draw = draw_of(wash());
        assert_eq!(
            draw.shader_variant().material,
            crate::MaterialVariant::Gradient
        );
        draw.paint_at_texture_coords = true;
        assert_eq!(draw.shader_variant(), crate::ShaderVariant::CORE);
    }

    fn effect(uniforms: Vec<f32>) -> BatchDraw {
        draw_of(Material::Runtime {
            program: 0,
            uniforms,
            to_local: [0.0; 12],
            textures: [None; crate::MAX_EFFECT_TEXTURES],
            sampling: crate::Sampling::Linear,
        })
    }

    /// The material block keeps an effect's first floats where an effect
    /// declared at binding 0 reads them, and no more: the rest are the effect
    /// block's alone.
    #[test]
    fn the_material_block_keeps_an_effect_s_first_floats() {
        let uniforms: Vec<f32> = (0..crate::RUNTIME_FLOATS).map(|i| i as f32).collect();
        let packed = effect(uniforms.clone()).to_uniform(crate::PixelFormat::Rgba8Unorm);
        let at = crate::material::layout::RUNTIME_TO_LOCAL;
        assert_eq!(&packed[..at], &uniforms[..at]);
        assert_eq!(&packed[at..], &[0.0; 12]);
    }

    /// Each effect's floats at an aligned offset of their own length, a draw
    /// that is not one taking none, and the end padded so the last offset
    /// plus the range is inside the bytes; anything past `RUNTIME_FLOATS`
    /// dropped.
    #[test]
    fn the_effect_block_packs_each_effect_at_its_own_length() {
        let wide: Vec<f32> = (0..crate::RUNTIME_FLOATS + 8).map(|i| i as f32).collect();
        let mut batch = Batch::new();
        batch.draws = vec![
            effect(vec![1.0, 2.0, 3.0, 4.0, 5.0]),
            draw_of(Material::Solid([1.0; 4])),
            effect(wide.clone()),
        ];
        let block = batch.effect_block(256);
        assert_eq!(block.range, crate::EFFECT_BYTES);
        assert_eq!(block.offsets, [0, 0, 256]);
        let floats: Vec<f32> = block
            .bytes
            .chunks(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(&floats[..8], &[1.0, 2.0, 3.0, 4.0, 5.0, 0.0, 0.0, 0.0]);
        assert_eq!(
            &floats[64..64 + crate::RUNTIME_FLOATS],
            &wide[..crate::RUNTIME_FLOATS]
        );
        assert_eq!(block.bytes.len(), 256 + crate::EFFECT_BYTES);
    }

    /// An image and a mesh carry the size of the texture bound at their slot,
    /// which the shader reads instead of asking the texture (#433). Another
    /// material, and a slot the backend cannot answer for, leave the floats as
    /// `to_uniform` packed them.
    #[test]
    fn an_image_and_a_mesh_carry_the_size_of_their_texture() {
        use crate::material::{layout::TEXTURE_SIZE, Sampling, TileMode};
        let eight_bit = crate::PixelFormat::Rgba8Unorm;
        let sizes = [
            Extent2D {
                width: 4,
                height: 2,
            },
            Extent2D {
                width: 300,
                height: 7,
            },
        ];
        let texture_of = |slot: u32| {
            let extent = *sizes.get(slot as usize)?;
            Some(SampledTexture {
                extent,
                filtered: true,
            })
        };
        let size_of = |material: Material| {
            let packed = draw_of(material).to_uniform_sampling(eight_bit, true, texture_of);
            [packed[TEXTURE_SIZE], packed[TEXTURE_SIZE + 1]]
        };
        let image = |slot| Material::Image {
            to_local: [0.0; 12],
            slot,
            alpha: 1.0,
            tile: [TileMode::Clamp; 2],
            sampling: Sampling::Linear,
            source: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
        };
        let mesh = |slot| Material::Mesh {
            slot,
            alpha: 1.0,
            tint: [1.0; 4],
            tile: [TileMode::Clamp; 2],
            sampling: Sampling::Linear,
        };
        assert_eq!(size_of(image(0)), [4.0, 2.0]);
        assert_eq!(size_of(mesh(1)), [300.0, 7.0]);
        assert_eq!(size_of(image(5)), [0.0, 0.0]);
        let gradient = draw_of(wash());
        assert_eq!(
            gradient.to_uniform_sampling(eight_bit, true, texture_of),
            gradient.to_uniform(eight_bit)
        );
    }

    /// An image carries the coordinates it may be read between: half a texel
    /// inside what it selects, and the whole of a selection that is flipped or
    /// under a texel, as `sample_image` has them. One that is tiled or read by another quality has the
    /// images variant and not the plain one.
    #[test]
    fn an_image_carries_the_bounds_it_is_read_in() {
        use crate::material::{layout::IMAGE_BOUNDS, Sampling, TileMode};
        let image = |source, tile, sampling| {
            draw_of(Material::Image {
                to_local: [0.0; 12],
                slot: 0,
                alpha: 1.0,
                tile,
                sampling,
                source,
                tint: [1.0; 4],
            })
        };
        let clamped = [TileMode::Clamp; 2];
        let bounds = |source| {
            let packed = image(source, clamped, Sampling::Linear).to_uniform_sampling(
                crate::PixelFormat::Rgba8Unorm,
                true,
                |_| {
                    Some(SampledTexture {
                        extent: Extent2D::new(8, 4),
                        filtered: true,
                    })
                },
            );
            let at = IMAGE_BOUNDS;
            [packed[at], packed[at + 1], packed[at + 2], packed[at + 3]]
        };
        assert_eq!(bounds([0.0, 0.0, 1.0, 1.0]), [0.0625, 0.125, 0.9375, 0.875]);
        assert_eq!(bounds([1.0, 0.0, 0.5, 1.0]), [0.5, 0.125, 1.0, 0.875]);
        assert_eq!(bounds([0.5, 0.5, 0.5, 0.5]), [0.5, 0.5, 0.5, 0.5]);

        let whole = [0.0, 0.0, 1.0, 1.0];
        let variant = |tile, sampling| image(whole, tile, sampling).shader_variant().material;
        for sampling in [Sampling::Linear, Sampling::Nearest] {
            assert_eq!(
                variant(clamped, sampling),
                crate::MaterialVariant::PlainImage
            );
        }
        for (tile, sampling) in [
            (clamped, Sampling::Cubic),
            (clamped, Sampling::Mipmap),
            (clamped, Sampling::Halving),
            ([TileMode::Clamp, TileMode::Decal], Sampling::Linear),
            ([TileMode::Repeat, TileMode::Clamp], Sampling::Linear),
        ] {
            assert_eq!(variant(tile, sampling), crate::MaterialVariant::Image);
        }
    }

    /// Two taps of a blur are one read only where the sampler blends what lies
    /// between them, and that is the two of them and nothing else (#515).
    #[test]
    fn a_blur_pairs_its_taps_only_along_an_axis_of_a_texture_that_is_filtered() {
        let extent = Extent2D::new(200, 50);
        let paired = |step: [f32; 2], filtered: bool| {
            let blur = Material::Blur {
                to_local: [0.0; 12],
                slot: 0,
                step,
                sigma: 3.0,
            };
            let packed =
                draw_of(blur).to_uniform_sampling(crate::PixelFormat::Rgba8Unorm, true, |_| {
                    Some(SampledTexture { extent, filtered })
                });
            packed[crate::material::layout::BLUR_PAIRS] == 1.0
        };
        let (w, h) = (1.0 / 200.0, 1.0 / 50.0);
        assert!(paired([w, 0.0], true) && paired([0.0, h], true));
        assert!(paired([-w, 0.0], true), "the other way along it");
        assert!(paired([-4.4e-8 * w, h], true), "a quarter turn");
        assert!(!paired([w, 0.0], false), "read at the nearest texel");
        assert!(!paired([0.6 * w, 0.8 * h], true), "off the axes");
        assert!(!paired([0.9999 * w, 0.0141 * h], true), "a degree off them");
        assert!(!paired([0.5 * w, 0.0], true), "half a texel");
        assert!(!paired([2.0 * w, 0.0], true), "two texels");
        assert!(!paired([f32::NAN, 0.0], true));
    }

    /// A batch with no effect still has bytes to bind, and only a vector.
    #[test]
    fn a_batch_without_effects_has_a_vector_to_bind() {
        let mut batch = Batch::new();
        batch.draws = vec![draw_of(Material::Solid([1.0; 4]))];
        let block = batch.effect_block(64);
        assert_eq!(
            (block.bytes.len(), block.range, block.offsets),
            (16, 16, vec![0])
        );
    }

    /// Two draws alike in everything are one, unless the device's blend reads
    /// the target for them and they may overlap: then each needs a barrier of
    /// its own before it.
    #[test]
    fn draws_alike_are_one_unless_one_has_to_read_the_other() {
        let draws = |blend, boxes: &[[f32; 4]], w: f32| {
            let mut batch = Batch::new();
            for &[x0, y0, x1, y1] in boxes {
                let quad = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
                    .map(|[x, y]| Vertex::projected([x * w, y * w, w], [0.0; 2]));
                batch
                    .push_mesh(
                        &quad,
                        &[0, 1, 2, 0, 2, 3],
                        Material::solid([0.5; 4]),
                        ColorFilter::None,
                        blend,
                        None,
                        ClipState::UNCLIPPED,
                    )
                    .expect("push");
            }
            batch.draws().len()
        };
        let left = [-1.0, -1.0, 0.0, 1.0];
        let right = [0.0, -1.0, 1.0, 1.0];
        let middle = [-0.5, -0.5, 0.5, 0.5];
        let corner = [-0.1, -0.1, 0.1, 0.1];
        let multiply = BlendMode::Multiply;

        assert_eq!(draws(BlendMode::SrcOver, &[middle, middle], 1.0), 1);
        assert_eq!(draws(multiply, &[middle, middle], 1.0), 2);
        assert_eq!(draws(multiply, &[left, middle], 1.0), 2);
        // Side by side, sharing an edge.
        assert_eq!(draws(multiply, &[left, right], 1.0), 1);
        assert_eq!(draws(multiply, &[right, left], 1.0), 1);
        // The third against both of the first two, and not the second alone.
        assert_eq!(draws(multiply, &[left, right, left], 1.0), 2);
        // And once it has split, against what it split from no longer.
        assert_eq!(
            draws(multiply, &[left, corner, [0.5, 0.5, 1.0, 1.0]], 1.0),
            2
        );
        // Placed with perspective or nowhere, not known to be apart.
        assert_eq!(draws(multiply, &[left, right], 2.0), 2);
        assert_eq!(draws(multiply, &[left, [f32::NAN; 4], right], 1.0), 3);
    }

    /// Every draw packs its opacity, one unless it asked: the shader scales
    /// every result by it, so a zero left there would draw nothing. A faded
    /// draw neither merges with an unfaded one nor counts as covering what is
    /// under it.
    #[test]
    fn a_draw_packs_its_opacity_and_a_faded_one_stays_apart() {
        let opacity = crate::material::layout::OPACITY;
        let eight_bit = crate::PixelFormat::Rgba8Unorm;
        let solid = Material::solid([1.0; 4]);
        let mut batch = Batch::new();
        batch
            .push(&TRI, &[0, 1, 2], solid.clone(), BlendMode::SrcOver)
            .unwrap();
        let tri = vec![Vertex::at([0.0, 0.0]); 3];
        batch
            .push_mesh_tinted(
                &tri,
                &[0, 1, 2],
                solid,
                ColorFilter::None,
                BlendMode::SrcOver,
                None,
                ClipState::UNCLIPPED,
                BlendMode::SrcOver,
                0.5,
                false,
            )
            .unwrap();
        let draws = batch.draws();
        assert_eq!(draws.len(), 2, "a faded draw merged with an unfaded one");
        assert_eq!(draws[0].to_uniform(eight_bit)[opacity], 1.0);
        assert_eq!(draws[1].to_uniform(eight_bit)[opacity], 0.5);
        assert!(draws[0].occludes(&batch.vertices, &batch.indices));
        assert!(!draws[1].occludes(&batch.vertices, &batch.indices));
    }

    #[test]
    fn indices_are_rebased_onto_the_shared_buffer() {
        let mut batch = Batch::new();
        // Two colors, so the draws do not merge and the second one's own
        // range is visible. What is being checked is the rebasing, which a
        // merged pair would hide behind a single range covering both.
        batch
            .push(&TRI, &[0, 1, 2], Material::solid([1.0; 4]), BlendMode::Src)
            .unwrap();
        batch
            .push(&TRI, &[0, 1, 2], Material::solid([0.5; 4]), BlendMode::Src)
            .unwrap();

        // The second draw's indices must point at its own vertices, not the
        // first draw's, or both draws render the same triangle.
        assert_eq!(batch.indices, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(batch.vertices.len(), 6);
        assert_eq!(batch.draws[1].first_index, 3);
        assert_eq!(batch.draw_count(), 2);
    }

    #[test]
    fn a_draw_that_differs_from_the_one_before_it_in_nothing_is_not_a_second_draw() {
        let mut batch = Batch::new();
        for _ in 0..4 {
            batch
                .push(&TRI, &[0, 1, 2], Material::solid([1.0; 4]), BlendMode::Src)
                .unwrap();
        }
        assert_eq!(batch.draw_count(), 1, "four alike draws should be one");
        // All four triangles are still there, and still in order: merging
        // changes how many times a backend is asked to draw, not what it
        // draws.
        assert_eq!(batch.indices, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(batch.draws[0].index_count, 12);

        // A change in any one thing a backend sets ends the run.
        batch
            .push(
                &TRI,
                &[0, 1, 2],
                Material::solid([1.0; 4]),
                BlendMode::SrcOver,
            )
            .unwrap();
        assert_eq!(batch.draw_count(), 2);
    }

    #[test]
    fn pipeline_binds_count_transitions_not_draws() {
        let mut batch = Batch::new();
        // A different color each time, so no two draws merge and the count
        // this is about -- pipeline binds against draws -- stays a real
        // distinction rather than one merging has already collapsed.
        for (i, blend) in [
            BlendMode::Src,
            BlendMode::Src,
            BlendMode::SrcOver,
            BlendMode::SrcOver,
            BlendMode::Src,
        ]
        .into_iter()
        .enumerate()
        {
            let shade = i as f32 / 8.0;
            batch
                .push(&TRI, &[0, 1, 2], Material::solid([shade; 4]), blend)
                .unwrap();
        }
        // Five draws, three runs of like pipelines.
        assert_eq!(batch.draw_count(), 5);
        assert_eq!(batch.pipeline_binds(), 3);
    }

    #[test]
    fn an_empty_draw_adds_nothing() {
        let mut batch = Batch::new();
        batch
            .push(&[], &[], Material::solid([1.0; 4]), BlendMode::Src)
            .unwrap();
        assert!(batch.is_empty());
        assert_eq!(batch.draw_count(), 0);
    }

    #[test]
    fn malformed_geometry_is_refused_where_it_is_pushed() {
        let mut batch = Batch::new();
        // Catching this at push means the caller learns which draw was wrong,
        // rather than a whole batch failing later at submission.
        assert!(batch
            .push(
                &[[0.0, 0.0]],
                &[0, 1, 2],
                Material::solid([1.0; 4]),
                BlendMode::Src
            )
            .is_err());
        assert!(batch
            .push(
                &[[0.0, 0.0]],
                &[0, 0],
                Material::solid([1.0; 4]),
                BlendMode::Src
            )
            .is_err());
        assert!(batch.is_empty(), "a refused draw must leave no residue");
    }

    #[test]
    fn clearing_keeps_the_batch_reusable() {
        let mut batch = Batch::new();
        batch
            .push(&TRI, &[0, 1, 2], Material::solid([1.0; 4]), BlendMode::Src)
            .unwrap();
        batch.clear();
        assert!(batch.is_empty());

        batch
            .push(&TRI, &[0, 1, 2], Material::solid([1.0; 4]), BlendMode::Src)
            .unwrap();
        // Rebasing must start from zero again rather than continuing from the
        // cleared contents.
        assert_eq!(batch.indices, vec![0, 1, 2]);
    }

    /// Both backends describe this struct to their own API by asking it where
    /// its fields are, so what they agree on is whatever this says. Pinning it
    /// means a reordering shows up here, once, rather than as geometry that
    /// reads its color out of its position on both backends identically.
    #[test]
    fn the_vertex_layout_is_what_both_backends_describe() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<Vertex>(), 36);
        assert_eq!(offset_of!(Vertex, position), 0);
        assert_eq!(offset_of!(Vertex, uv), 12);
        assert_eq!(offset_of!(Vertex, color), 20);
    }

    /// The property that let the third float arrive without touching a caller.
    #[test]
    fn an_ordinary_vertex_carries_a_w_of_one() {
        assert_eq!(Vertex::at([3.0, 4.0]).position, [3.0, 4.0, 1.0]);
        assert_eq!(
            Vertex::new([3.0, 4.0], [0.5, 0.5]).position,
            [3.0, 4.0, 1.0]
        );
        assert_eq!(
            Vertex::at_projected([3.0, 4.0, 2.0]).position,
            [3.0, 4.0, 2.0]
        );
    }
}

#[cfg(test)]
mod occlusion {
    use super::*;
    use crate::material::ToLocal;

    const TRI: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];

    fn one(material: Material, blend: BlendMode) -> BatchDraw {
        let mut batch = Batch::new();
        batch.push(&TRI, &[0, 1, 2], material, blend).unwrap();
        batch.draws().first().expect("one draw").clone()
    }

    /// The buffers `one` builds: three vertices carrying white, indexed in
    /// order. `occludes` reads them, so every call here needs a pair, and these
    /// are the ones a plain `push` produces.
    const WHITE_TRI_INDICES: [u32; 3] = [0, 1, 2];

    fn white_tri() -> Vec<Vertex> {
        vec![Vertex::at([0.0, 0.0]); 3]
    }

    /// A vertex color multiplies the material, so a translucent one makes a
    /// translucent draw out of an opaque `Material::Solid` -- which is exactly
    /// the pairing `draw_vertices` builds for a caller's mesh.
    ///
    /// This was reachable from the public API and wrong by 128 of 255: an
    /// indexed quad with translucent vertex colors passed both `occludes` and
    /// `covered`, so the draw beneath it was culled and showed through nothing.
    /// §19 of `docs/non-parity.md` predicted the unsoundness as a blocker for
    /// upstream's vertex-interpolated gradient; it was already live.
    #[test]
    fn a_translucent_vertex_color_is_not_an_occluder() {
        let mut batch = Batch::new();
        batch
            .push(
                &TRI,
                &[0, 1, 2],
                Material::solid([1.0; 4]),
                BlendMode::SrcOver,
            )
            .unwrap();
        let draw = batch.draws().first().expect("one draw").clone();

        let opaque = vec![Vertex::at([0.0, 0.0]); 3];
        assert!(
            draw.occludes(&opaque, &WHITE_TRI_INDICES),
            "white vertices leave an opaque solid fill an occluder"
        );

        let translucent = vec![Vertex::at([0.0, 0.0]).with_color([1.0, 0.0, 0.0, 0.25]); 3];
        assert!(
            !draw.occludes(&translucent, &WHITE_TRI_INDICES),
            "a translucent vertex color was called an occluder"
        );

        // One corner is enough, the alpha being interpolated.
        let mut corner = opaque;
        corner[2] = corner[2].with_color([1.0, 0.0, 0.0, 0.25]);
        assert!(!draw.occludes(&corner, &WHITE_TRI_INDICES));

        let tinted = vec![Vertex::at([0.0, 0.0]).with_color([1.0, 0.0, 0.0, 1.0]); 3];
        assert!(
            draw.occludes(&tinted, &WHITE_TRI_INDICES),
            "an opaque color on the vertices is as opaque as one in the material"
        );
    }

    /// An interpolated gradient splits when its vertex alphas are opaque, and
    /// not otherwise.
    ///
    /// `Material::is_opaque` answers no for `VertexGradient` -- the colors are
    /// not in the material -- so without the vertex test above it this draw
    /// would never be confined by culling, and a wash under an interface would
    /// paint every pixel the panels over it cover. The bench notices:
    /// `the_stacked_frame_overdraws_by_what_its_prose_claims` reads fewer
    /// draws without this, the wash's pieces being one draw.
    #[test]
    fn an_interpolated_gradient_splits_when_its_vertices_are_opaque() {
        let mut batch = Batch::new();
        batch
            .push(
                &TRI,
                &[0, 1, 2],
                Material::VertexGradient,
                BlendMode::SrcOver,
            )
            .unwrap();
        let draw = batch.draws().first().expect("one draw").clone();

        let opaque = vec![Vertex::at([0.0, 0.0]).with_color([0.2, 0.4, 0.8, 1.0]); 3];
        assert!(
            draw.splits_safely(&opaque, &WHITE_TRI_INDICES),
            "every vertex alpha is one, so the result is opaque"
        );

        let translucent = vec![Vertex::at([0.0, 0.0]).with_color([0.2, 0.4, 0.8, 0.5]); 3];
        assert!(
            !draw.splits_safely(&translucent, &WHITE_TRI_INDICES),
            "a translucent vertex makes part of the draw translucent"
        );

        // Still not an *occluder*: `occludes` admits only `Material::Solid`,
        // and this one's color is not in the material.
        assert!(!draw.occludes(&opaque, &WHITE_TRI_INDICES));
    }

    /// A draw naming a vertex or an index that is not there answers no.
    #[test]
    fn a_draw_naming_absent_vertices_is_not_an_occluder() {
        let mut batch = Batch::new();
        batch
            .push(
                &TRI,
                &[0, 1, 2],
                Material::solid([1.0; 4]),
                BlendMode::SrcOver,
            )
            .unwrap();
        let draw = batch.draws().first().expect("one draw").clone();
        assert!(!draw.occludes(&[], &WHITE_TRI_INDICES), "no vertices");
        assert!(!draw.occludes(&white_tri(), &[]), "no indices");
        assert!(
            !draw.occludes(&white_tri(), &[0, 1]),
            "fewer indices than the draw names"
        );
    }

    const TARGET: Extent2D = Extent2D::new(100, 80);

    /// A quad over the given clip-space box, as `fan_fill` emits one.
    fn quad(min: [f32; 2], max: [f32; 2]) -> ([[f32; 2]; 4], [u32; 6]) {
        (
            [
                [min[0], min[1]],
                [max[0], min[1]],
                [max[0], max[1]],
                [min[0], max[1]],
            ],
            [0, 1, 2, 0, 2, 3],
        )
    }

    fn solid_quad(min: [f32; 2], max: [f32; 2]) -> Batch {
        let (vertices, indices) = quad(min, max);
        let mut batch = Batch::new();
        batch
            .push(
                &vertices,
                &indices,
                Material::solid([1.0; 4]),
                BlendMode::Src,
            )
            .expect("a quad");
        batch
    }

    /// The whole target, since clip space runs from -1 to 1 on both axes.
    #[test]
    fn a_full_target_quad_covers_the_whole_target() {
        let batch = solid_quad([-1.0, -1.0], [1.0, 1.0]);
        let draw = batch.draws().first().expect("one draw");
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            Some(Scissor::covering(TARGET))
        );
    }

    /// Off-center in both axes, which is what pins the orientation.
    ///
    /// A y convention the wrong way round is invisible in a target symmetric about its
    /// center line, and it was wrong here first. Clip space runs bottom to top against
    /// the target, so a clip y of -1 is the *last* row and this quad is the target's
    /// bottom-left quarter. `viewport_projection` in `emblema-geometry` is the authority;
    /// what caught the mistake was a scene rather than this test, which is why there is
    /// also an end-to-end one over a known rectangle in `emblema`'s `public_api`.
    #[test]
    fn a_quarter_quad_covers_the_quarter_it_sits_on() {
        let batch = solid_quad([-1.0, -1.0], [0.0, -0.5]);
        let draw = batch.draws().first().expect("one draw");
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            Some(Scissor::new(0, 60, 50, 20)),
            "the bottom-left quarter, not the top-left"
        );
    }

    /// Everything `covered` refuses, each for its own reason.
    #[test]
    fn nothing_but_a_quad_on_its_own_box_reports_coverage() {
        // A triangle: three indices, not six.
        let batch = {
            let mut b = Batch::new();
            b.push(&TRI, &[0, 1, 2], Material::solid([1.0; 4]), BlendMode::Src)
                .unwrap();
            b
        };
        let draw = batch.draws()[0].clone();
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            None
        );

        // Two triangles sharing a *side* rather than the diagonal. Six indices over
        // four vertices, and it covers half the box.
        let (vertices, _) = quad([-1.0, -1.0], [1.0, 1.0]);
        let mut batch = Batch::new();
        batch
            .push(
                &vertices,
                &[0, 1, 2, 0, 1, 3],
                Material::solid([1.0; 4]),
                BlendMode::Src,
            )
            .unwrap();
        let draw = batch.draws()[0].clone();
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            None
        );

        // A corner pulled inside the box, which is any rotated or sheared rectangle.
        let mut batch = Batch::new();
        batch
            .push(
                &[[-1.0, -1.0], [1.0, -1.0], [0.5, 1.0], [-1.0, 1.0]],
                &[0, 1, 2, 0, 2, 3],
                Material::solid([1.0; 4]),
                BlendMode::Src,
            )
            .unwrap();
        let draw = batch.draws()[0].clone();
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            None
        );

        // A degenerate triangle, which has no area to contribute.
        let mut batch = Batch::new();
        batch
            .push(
                &vertices,
                &[0, 1, 1, 0, 2, 3],
                Material::solid([1.0; 4]),
                BlendMode::Src,
            )
            .unwrap();
        let draw = batch.draws()[0].clone();
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            None
        );
    }

    /// A quad narrower than a pixel covers nothing rather than rounding up to one.
    #[test]
    fn a_subpixel_quad_covers_nothing() {
        // Two hundredths of clip space is one pixel across a hundred, and this is a
        // fifth of that.
        let batch = solid_quad([0.0, 0.0], [0.004, 0.004]);
        let draw = batch.draws().first().expect("one draw");
        assert_eq!(
            draw.covered(batch.vertices(), batch.indices(), TARGET),
            Some(Scissor::EMPTY)
        );
    }

    /// Opaque squares apart, each its own color so that none merges with the
    /// last. Every one of them occludes, and none lies over another: a draw
    /// used to be cut around each occluder on the target wherever it was
    /// itself, and a hundred of these were 1762 draws (#525).
    #[test]
    fn draws_apart_are_not_cut_around_each_other() {
        let mut batch = Batch::new();
        for i in 0..12 {
            let x = -0.95 + 0.15 * i as f32;
            let (square, indices) = quad([x, -0.2], [x + 0.08, 0.2]);
            batch
                .push(
                    &square,
                    &indices,
                    Material::solid([0.05 * i as f32, 0.5, 0.5, 1.0]),
                    BlendMode::SrcOver,
                )
                .expect("a square");
        }
        assert_eq!(batch.cull_occluded(TARGET), 0);
        assert_eq!(batch.draws().len(), 12);
        assert!(batch.draws().iter().all(|draw| draw.clip.is_none()));
    }

    /// A panel half under a bar, with another occluder across the target.
    /// The panel is cut around the bar and not around the other, and of what
    /// the bar leaves of the target only the piece the panel reaches is kept.
    #[test]
    fn a_draw_is_cut_around_what_lies_over_it_and_kept_where_it_reaches() {
        let (panel, indices) = quad([-0.8, -0.5], [-0.2, 0.5]);
        // Over the panel's upper half, and wider than it.
        let (bar, _) = quad([-0.9, 0.0], [-0.1, 0.6]);
        let (elsewhere, _) = quad([0.5, -0.9], [0.9, -0.6]);

        let mut batch = Batch::new();
        for (shape, shade) in [(&panel, 0.2), (&bar, 0.5), (&elsewhere, 0.8)] {
            batch
                .push(
                    shape,
                    &indices,
                    Material::solid([shade, shade, shade, 1.0]),
                    BlendMode::SrcOver,
                )
                .expect("a draw");
        }
        let reach = batch
            .reach_of(0, TARGET)
            .expect("an affine draw's reach is known");
        // 100 by 80: the panel is x 10..40, y 20..60, or a pixel wider where
        // a corner fell a hair short of its pixel.
        assert!((9..=10).contains(&reach.x) && (19..=20).contains(&reach.y));
        assert!((40..=41).contains(&reach.right()) && (60..=61).contains(&reach.bottom()));

        assert_eq!(batch.cull_occluded(TARGET), 1);
        let draws = batch.draws();
        assert_eq!(
            draws.len(),
            3,
            "the panel in one piece, and the two over it"
        );
        // Below the bar, the whole width: the band that holds what is left.
        assert_eq!(draws[0].clip, Some(Scissor::new(0, 40, 100, 40)));
        assert!(draws[1].clip.is_none() && draws[2].clip.is_none());
    }

    /// A draw wholly under an occluder still goes, and one in perspective is
    /// taken to reach everywhere, as every draw was.
    #[test]
    fn a_hidden_draw_goes_and_one_in_perspective_reaches_everywhere() {
        let (small, indices) = quad([-0.2, -0.2], [0.2, 0.2]);
        let (cover, _) = quad([-0.5, -0.5], [0.5, 0.5]);
        let mut batch = Batch::new();
        batch
            .push(
                &small,
                &indices,
                Material::solid([0.2, 0.2, 0.2, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("the hidden one");
        batch
            .push(
                &cover,
                &indices,
                Material::solid([0.9, 0.9, 0.9, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("the cover");
        assert_eq!(batch.cull_occluded(TARGET), 1);
        assert_eq!(batch.draws().len(), 1);

        // In perspective under the same cover: its place is not known, so
        // it is taken to be anywhere, and what covers part of the target is
        // cut out of it as it was of every draw.
        let far: Vec<Vertex> = small
            .iter()
            .map(|p| Vertex {
                position: [p[0], p[1], 2.0],
                color: [1.0; 4],
                ..Vertex::default()
            })
            .collect();
        let mut batch = Batch::new();
        batch
            .push_mesh(
                &far,
                &indices,
                Material::solid([0.2, 0.2, 0.2, 1.0]),
                ColorFilter::None,
                BlendMode::SrcOver,
                None,
                ClipState::UNCLIPPED,
            )
            .expect("the one in perspective");
        batch
            .push(
                &cover,
                &indices,
                Material::solid([0.9, 0.9, 0.9, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("the cover");
        assert_eq!(batch.reach_of(0, TARGET), None);
        assert_eq!(batch.cull_occluded(TARGET), 1);
        assert!(batch.draws().len() > 2, "cut around the cover");
        assert!(batch.reach_of(0, TARGET).is_none());
    }

    /// Squares that share their edges, as the cells of a table do, are no
    /// more cut around each other than squares apart are.
    #[test]
    fn draws_sharing_an_edge_are_not_cut_around_each_other() {
        let mut batch = Batch::new();
        for i in 0..8 {
            // Eighths of the target's width, which are whole pixels of 100
            // only at the halves: edges on the grid and off it.
            let x = -1.0 + 0.25 * i as f32;
            let (square, indices) = quad([x, -0.25], [x + 0.25, 0.25]);
            batch
                .push(
                    &square,
                    &indices,
                    Material::solid([0.1 * i as f32, 0.5, 0.5, 1.0]),
                    BlendMode::SrcOver,
                )
                .expect("a square");
        }
        assert_eq!(batch.cull_occluded(Extent2D::new(96, 80)), 0);
        assert_eq!(batch.draws().len(), 8);
    }

    /// A wash under a bar, which is the stacked frame in miniature.
    #[test]
    fn a_wash_is_narrowed_to_what_the_bar_leaves() {
        let (full, indices) = quad([-1.0, -1.0], [1.0, 1.0]);
        // The target's top quarter, opaque and solid, so it occludes. Clip y near +1
        // is the first row -- see `a_quarter_quad_covers_the_quarter_it_sits_on`.
        let (bar, _) = quad([-1.0, 0.5], [1.0, 1.0]);

        let mut batch = Batch::new();
        batch
            .push(
                &full,
                &indices,
                Material::solid([0.1, 0.2, 0.3, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("the wash");
        batch
            .push(&bar, &indices, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("the bar");

        assert_eq!(batch.cull_occluded(TARGET), 1);
        let draws = batch.draws();
        assert_eq!(draws.len(), 2, "one piece plus the bar");
        assert_eq!(
            draws[0].clip,
            Some(Scissor::new(0, 20, 100, 60)),
            "the wash keeps only what the bar leaves"
        );
        assert_eq!(draws[1].clip, None, "the bar is untouched");
    }

    /// A draw entirely hidden is dropped rather than clipped to nothing.
    #[test]
    fn a_fully_covered_draw_is_dropped() {
        let (full, indices) = quad([-1.0, -1.0], [1.0, 1.0]);
        let mut batch = Batch::new();
        batch
            .push(
                &full,
                &indices,
                Material::solid([0.1, 0.2, 0.3, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("the wash");
        batch
            .push(&full, &indices, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("the cover");

        assert_eq!(batch.cull_occluded(TARGET), 1);
        assert_eq!(batch.draws().len(), 1, "only the cover is left");
    }

    /// Order is what decides, and the earlier draw is the one that loses pixels.
    ///
    /// The same two draws the other way round must leave both alone: a wash drawn
    /// *over* a bar hides the bar, and the bar is not a safe occluder for it.
    #[test]
    fn a_draw_in_front_of_an_opaque_one_is_left_alone() {
        let (full, indices) = quad([-1.0, -1.0], [1.0, 1.0]);
        let (bar, _) = quad([-1.0, -1.0], [1.0, -0.5]);

        let mut batch = Batch::new();
        batch
            .push(&bar, &indices, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("the bar");
        batch
            .push(
                &full,
                &indices,
                Material::solid([0.1, 0.2, 0.3, 1.0]),
                BlendMode::SrcOver,
            )
            .expect("the wash");

        // The wash is opaque and covers the bar outright, so the bar goes.
        assert_eq!(batch.cull_occluded(TARGET), 1);
        assert_eq!(batch.draws().len(), 1);
        assert_eq!(batch.draws()[0].clip, None, "the wash is untouched");
    }

    /// An occluder that cannot prove itself culls nothing.
    #[test]
    fn a_translucent_cover_narrows_nothing() {
        let (full, indices) = quad([-1.0, -1.0], [1.0, 1.0]);
        let (bar, _) = quad([-1.0, -1.0], [1.0, -0.5]);

        let mut batch = Batch::new();
        batch
            .push(
                &full,
                &indices,
                Material::solid([1.0; 4]),
                BlendMode::SrcOver,
            )
            .expect("the wash");
        batch
            .push(
                &bar,
                &indices,
                Material::solid([1.0, 1.0, 1.0, 0.5]),
                BlendMode::SrcOver,
            )
            .expect("a half-transparent bar");

        assert_eq!(batch.cull_occluded(TARGET), 0);
        assert_eq!(batch.draws().len(), 2);
        assert!(batch.draws().iter().all(|d| d.clip.is_none()));
    }

    /// A draw that writes the stencil keeps every pixel it was given.
    ///
    /// Its scissor decides which pixels get a stencil value, not just which get a
    /// color, so narrowing it would change what a later clipped draw is clipped to.
    #[test]
    fn a_stencil_writing_draw_is_never_narrowed() {
        let (full, indices) = quad([-1.0, -1.0], [1.0, 1.0]);
        let mut batch = Batch::new();
        batch
            .push_with(
                &full,
                &indices,
                Material::solid([1.0; 4]),
                ColorFilter::None,
                BlendMode::Src,
                None,
                ClipState::narrow(1),
            )
            .expect("a clip being built");
        batch
            .push(&full, &indices, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("an opaque cover");

        assert_eq!(batch.cull_occluded(TARGET), 0);
        assert_eq!(batch.draws().len(), 2);
        assert_eq!(batch.draws()[0].clip, None);
    }

    /// A rectangle over the whole target that the shader blends hides the
    /// redraw a pass begins with after a cut, faint as its color is. Not one of
    /// pieces, which the blend unit adds to what is there, nor a clipped one,
    /// nor one the blend unit blends.
    #[test]
    fn a_blend_written_in_place_hides_what_is_under_it() {
        const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];
        let size = Extent2D::new(64, 64);
        let left = |change: &dyn Fn(&mut BatchDraw)| {
            let mut batch = Batch::new();
            let under = Material::solid([0.2, 0.4, 0.6, 1.0]);
            batch.push(&FULL, &QUAD, under, BlendMode::Src).unwrap();
            batch.read_destination_from(0);
            let faint = Material::solid([0.9, 0.5, 0.1, 0.25]);
            let mode = BlendMode::SoftLight;
            batch.push(&FULL, &QUAD, faint, mode).unwrap();
            batch.draws[1].destination = Some(0);
            change(&mut batch.draws[1]);
            batch.cull_occluded(size);
            batch.draw_count()
        };
        assert_eq!(left(&|_| {}), 1);
        assert_eq!(
            left(&|draw| draw.tint_blend = BlendMode::Src),
            1,
            "tinted before it"
        );
        assert_eq!(left(&|draw| draw.opacity = 0.5), 1, "faded before it");
        assert_eq!(left(&|draw| draw.pieces = true), 2, "pieces");
        assert_eq!(left(&|draw| draw.stencil = ClipState::content(1)), 2);
        assert_eq!(left(&|draw| draw.destination = None), 2, "no copy");
        let program = Material::Runtime {
            program: 0,
            uniforms: Vec::new(),
            to_local: [0.0; 12],
            textures: [None; crate::MAX_EFFECT_TEXTURES],
            sampling: crate::Sampling::Linear,
        };
        assert_eq!(left(&|draw| draw.material = program.clone()), 2, "discards");
        let half = Scissor {
            x: 0,
            y: 0,
            width: 32,
            height: 64,
        };
        let mut batch = Batch::new();
        let under = Material::solid([0.2, 0.4, 0.6, 1.0]);
        batch.push(&FULL, &QUAD, under, BlendMode::Src).unwrap();
        batch.note_copy(0);
        batch.read_destination_from(0);
        let faint = Material::solid([0.9, 0.5, 0.1, 0.25]);
        batch
            .push_clipped(&FULL, &QUAD, faint, BlendMode::Overlay, Some(half))
            .unwrap();
        assert_eq!(batch.draws()[1].destination, Some(0));
        // In part under it is not cut around it.
        assert_eq!(batch.cull_occluded(size), 0);
        assert_eq!(batch.draws()[0].clip, None);
        // And goes where the part that is shown is all under it.
        batch.draws[0].clip = Some(Scissor { width: 20, ..half });
        assert_eq!(batch.clone().cull_occluded(size), 1);
        batch.draws[0].clip = Some(Scissor { width: 33, ..half });
        assert_eq!(batch.clone().cull_occluded(size), 0);
        // A clip's draw stays wherever it lies: draws elsewhere need it.
        batch.draws[0].clip = Some(half);
        assert_eq!(batch.clone().cull_occluded(size), 1);
        batch.draws[0].stencil = ClipState::widen(1);
        assert_eq!(batch.clone().cull_occluded(size), 0);

        // As faint by the colors of its corners.
        for v in &mut batch.vertices[4..] {
            v.color = [0.25; 4];
        }
        let faint = &batch.draws()[1];
        assert!(faint.occludes(&batch.vertices, &batch.indices));
    }

    /// Many small ones take nothing from an opaque rectangle under them, which
    /// hides the ground as it did; and any number of draws over a blend of the
    /// whole target leave it hiding what it does.
    #[test]
    fn small_blends_leave_the_opaque_rectangles_their_places() {
        const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];
        let quad = |x: f32, y: f32, side: f32| {
            [[x, y], [x + side, y], [x + side, y + side], [x, y + side]]
        };
        let size = Extent2D::new(64, 64);
        let ground = Material::solid([0.2, 0.4, 0.6, 1.0]);
        let faint = Material::solid([0.9, 0.5, 0.1, 0.25]);
        let small = |i: usize| quad(-1.0 + 0.25 * (i % 8) as f32, 0.25 * (i / 8) as f32, 0.125);
        let src = BlendMode::Src;

        let mut batch = Batch::new();
        batch
            .push(&quad(-1.0, -1.0, 2.0), &QUAD, ground.clone(), src)
            .unwrap();
        let card = Material::solid([0.5, 0.5, 0.5, 1.0]);
        batch
            .push(&quad(-1.0, -1.0, 2.0), &QUAD, card, BlendMode::SrcOver)
            .unwrap();
        for i in 0..20 {
            batch.note_copy(0);
            batch.read_destination_from(0);
            batch
                .push(&small(i), &QUAD, faint.clone(), BlendMode::Overlay)
                .unwrap();
        }
        let before = batch.draw_count();
        batch.cull_occluded(size);
        assert_eq!(batch.draw_count(), before - 1, "the ground alone goes");
        assert!(
            batch.draws().iter().all(|d| d.clip.is_none()),
            "none is cut"
        );

        let mut batch = Batch::new();
        batch
            .push(&quad(-1.0, -1.0, 2.0), &QUAD, ground, src)
            .unwrap();
        batch.note_copy(0);
        batch.read_destination_from(0);
        batch
            .push(&quad(-1.0, -1.0, 2.0), &QUAD, faint, BlendMode::Overlay)
            .unwrap();
        for i in 0..20 {
            // Each a color of its own, so that none joins another, and opaque:
            // more than are carried as occluders at once.
            let color = Material::solid([0.04 * i as f32, 0.5, 0.5, 1.0]);
            batch
                .push(&small(i), &QUAD, color, BlendMode::SrcOver)
                .unwrap();
        }
        batch.cull_occluded(size);
        assert_eq!(
            batch.draws()[0].blend,
            BlendMode::Overlay,
            "the ground goes"
        );
    }

    /// Of the boxes blends replace the largest counts, whichever comes first,
    /// for a draw that reaches no further, and none under a quarter of the
    /// target does.
    #[test]
    fn the_largest_blend_hides_what_lies_in_it() {
        const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];
        // The left `share` of the target.
        let left = |share: f32| {
            let right = -1.0 + 2.0 * share;
            [[-1.0, -1.0], [right, -1.0], [right, 1.0], [-1.0, 1.0]]
        };
        // What is left of a draw over `under` below blends over `blends`.
        let hidden = |under: f32, blends: &[f32]| {
            let mut batch = Batch::new();
            let ground = Material::solid([0.2, 0.4, 0.6, 1.0]);
            batch
                .push(&left(under), &QUAD, ground, BlendMode::Src)
                .unwrap();
            for (slot, &share) in (0..).zip(blends) {
                // A copy of its own each, or two would be one draw of pieces.
                batch.read_destination_from(slot);
                let faint = Material::solid([0.9, 0.5, 0.1, 0.25]);
                batch
                    .push(&left(share), &QUAD, faint, BlendMode::Overlay)
                    .unwrap();
            }
            assert_eq!(batch.draw_count(), 1 + blends.len());
            batch.cull_occluded(Extent2D::new(64, 64));
            batch.draws()[0].blend != BlendMode::Src
        };
        assert!(hidden(1.0, &[0.5, 1.0]), "the larger is met first");
        assert!(hidden(1.0, &[1.0, 0.5]), "the larger is met last");
        assert!(hidden(0.5, &[0.5]), "it reaches as far");
        assert!(!hidden(0.75, &[0.5]), "it reaches further");
        assert!(hidden(0.125, &[0.25]), "a quarter");
        assert!(!hidden(0.125, &[0.125]), "less");
    }

    /// What reads derivatives, as an image does, goes where it is wholly under
    /// an opaque rectangle, and is drawn whole where it shows in part.
    #[test]
    fn what_reads_derivatives_is_left_out_whole_or_not_at_all() {
        const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];
        let left = |clip: Option<Scissor>| {
            let mut batch = Batch::new();
            let under = Material::solid([0.2, 0.4, 0.6, 1.0]);
            batch.push(&FULL, &QUAD, under, BlendMode::Src).unwrap();
            batch.draws[0].material = Material::Morphology {
                to_local: [0.0; 12],
                slot: 0,
                step: [0.0; 2],
                radius: 1.0,
                dilate: false,
            };
            let over = Material::solid([0.5, 0.5, 0.5, 1.0]);
            batch
                .push_clipped(&FULL, &QUAD, over, BlendMode::SrcOver, clip)
                .unwrap();
            assert!(batch.draws[0].material.needs_screen_derivatives());
            batch.cull_occluded(Extent2D::new(64, 64));
            (batch.draw_count(), batch.draws()[0].clip)
        };
        let half = Scissor::new(0, 0, 32, 64);
        assert_eq!(left(None).0, 1);
        assert_eq!(left(Some(half)), (2, None));
    }

    /// An opaque solid fill is what the predicate exists to admit.
    #[test]
    fn an_opaque_solid_fill_occludes() {
        assert!(one(Material::solid([1.0; 4]), BlendMode::SrcOver)
            .occludes(&white_tri(), &WHITE_TRI_INDICES));
        assert!(one(Material::solid([0.2, 0.3, 0.4, 1.0]), BlendMode::Src)
            .occludes(&white_tri(), &WHITE_TRI_INDICES));
    }

    /// And every reason to refuse is refused, each on its own.
    ///
    /// Written out one condition at a time rather than as a table, because the
    /// point of each row is *why* it is unsafe and a table would carry the
    /// values without the reason. A wrong yes here is a wrong picture.
    #[test]
    fn nothing_the_predicate_cannot_prove_occludes() {
        // Translucent: the destination shows through, which is the whole
        // question. Of the draw as pushed, whose color is on its vertices.
        for color in [[1.0, 1.0, 1.0, 0.5], [0.0; 4]] {
            let mut batch = Batch::new();
            let solid = Material::solid(color);
            batch
                .push(&TRI, &[0, 1, 2], solid, BlendMode::SrcOver)
                .unwrap();
            assert!(!batch.draws()[0].occludes(batch.vertices(), batch.indices()));
        }
        // And of one whose material has it.
        let mut faint = one(Material::solid([1.0; 4]), BlendMode::SrcOver);
        faint.material = Material::solid([1.0, 1.0, 1.0, 0.5]);
        assert!(!faint.occludes(&white_tri(), &WHITE_TRI_INDICES));

        // A mode that reads the destination cannot have the destination moved
        // out from under it.
        for blend in [
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::DstOver,
            BlendMode::Xor,
            BlendMode::Plus,
        ] {
            assert!(
                !one(Material::solid([1.0; 4]), blend).occludes(&white_tri(), &WHITE_TRI_INDICES),
                "{blend:?} reads what it is drawn over"
            );
        }

        // The analytic materials blend their own coverage, so an opaque color
        // still leaves a soft edge. This is the case the predicate is really
        // for: every one of these would pass a naive "is the color opaque" test.
        let analytic = [
            Material::RoundedRect {
                color: [1.0; 4],
                half_size: [4.0, 4.0],
                to_local: ToLocal::default(),
                radius: 1.0,
                outer_radius: 1.0,
                stroke: 0.0,
            },
            Material::Ellipse {
                color: [1.0; 4],
                half_size: [4.0, 4.0],
                to_local: ToLocal::default(),
                stroke: 0.0,
            },
        ];
        for material in analytic {
            assert!(
                !one(material, BlendMode::SrcOver).occludes(&white_tri(), &WHITE_TRI_INDICES),
                "an analytic shape computes coverage and blends it"
            );
        }
    }

    /// A filter or a tint can take alpha down after the material produced it.
    #[test]
    fn a_filter_or_a_tint_refuses_it() {
        let mut filtered = one(Material::solid([1.0; 4]), BlendMode::SrcOver);
        assert!(
            filtered.occludes(&white_tri(), &WHITE_TRI_INDICES),
            "the draw is otherwise admissible"
        );

        filtered.filter = ColorFilter::Blend {
            color: [1.0, 1.0, 1.0, 0.25],
            mode: BlendMode::SrcOver,
        };
        assert!(
            !filtered.occludes(&white_tri(), &WHITE_TRI_INDICES),
            "a blend filter can lower alpha"
        );

        let mut tinted = one(Material::solid([1.0; 4]), BlendMode::SrcOver);
        tinted.tint_blend = BlendMode::Plus;
        assert!(
            !tinted.occludes(&white_tri(), &WHITE_TRI_INDICES),
            "only Modulate is the identity against a solid fill's white"
        );

        let mut sampled = one(Material::solid([1.0; 4]), BlendMode::SrcOver);
        sampled.paint_at_texture_coords = true;
        assert!(
            !sampled.occludes(&white_tri(), &WHITE_TRI_INDICES),
            "reading the paint elsewhere is a value this cannot see"
        );
    }

    /// A stencil-writing draw is sequencing, and a clipped one depends on it.
    #[test]
    fn anything_touching_the_stencil_refuses_it() {
        for stencil in [
            ClipState::narrow(0),
            ClipState::widen(1),
            ClipState::content(1),
        ] {
            let mut draw = one(Material::solid([1.0; 4]), BlendMode::SrcOver);
            draw.stencil = stencil;
            assert!(
                !draw.occludes(&white_tri(), &WHITE_TRI_INDICES),
                "{stencil:?} either writes the stencil or depends on it"
            );
        }
    }

    /// A target of several bands.
    const TALL: Extent2D = Extent2D::new(800, 700);

    /// The four corners of a strip from the low left of the target to the high right,
    /// and the triangles between them.
    const SLANTED: [[f32; 2]; 4] = [[-1.0, -1.0], [-0.9, -1.0], [1.0, 1.0], [0.9, 1.0]];
    const FOUR: [u32; 6] = [0, 1, 2, 0, 2, 3];

    fn over(batch: &mut Batch, at: &[[f32; 2]; 4], material: Material, stencil: ClipState) {
        let blend = BlendMode::SrcOver;
        batch
            .push_with(at, &FOUR, material, ColorFilter::None, blend, None, stencil)
            .expect("push");
    }

    const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    const HALF: Material = Material::Solid([0.2, 0.2, 0.2, 0.5]);

    /// `content` under a clip to the slanted strip, and the clip undone by its box.
    fn clipped(content: impl FnOnce(&mut Batch)) -> Batch {
        let mut batch = Batch::new();
        over(&mut batch, &SLANTED, HALF, ClipState::narrow(0));
        content(&mut batch);
        over(&mut batch, &FULL, HALF, ClipState::widen(1));
        batch
    }

    #[test]
    fn a_draw_under_a_slanted_clip_is_kept_to_it() {
        let mut batch = clipped(|b| over(b, &FULL, HALF, ClipState::content(1)));
        assert_eq!(batch.confine_to_clips(TALL), 2);
        let (narrow, rest) = batch.draws().split_first().expect("draws");
        let (widen, content) = rest.split_last().expect("draws");
        assert_eq!(narrow.clip, None);
        assert_eq!(widen.clip, None);
        assert_eq!(content.len(), 6);
        let mut shown = 0;
        for (at, draw) in content.iter().enumerate() {
            assert_eq!(draw.stencil, ClipState::content(1));
            assert_eq!((draw.first_index, draw.index_count), (6, 6));
            let area = draw.clip.expect("a scissor");
            assert_eq!(area.y / 128, at as u32, "each in rows of its own");
            assert!(area.bottom() <= (at as u32 + 1) * 128);
            shown += pixels(area);
        }
        assert!(shown < TALL.area() / 3, "{shown} pixels");
        // Undone by the triangles that made it.
        assert_eq!(widen.stencil, ClipState::widen(1));
        assert_eq!(widen.first_index, narrow.first_index);
        assert_eq!(widen.index_count, narrow.index_count);
        assert_eq!(batch.reaches.len(), batch.draws().len());
    }

    /// A scissor the draw had stays in force, and a clip nested in another is its own.
    #[test]
    fn a_scissor_and_an_outer_clip_stay_in_force() {
        let scissor = Scissor::new(0, 300, 800, 100);
        let mut batch = clipped(|b| {
            over(b, &FULL, HALF, ClipState::content(1));
            b.draws.last_mut().expect("it").clip = Some(scissor);
            over(
                b,
                &SLANTED.map(|[x, y]| [-x, y]),
                HALF,
                ClipState::narrow(1),
            );
            over(b, &FULL, HALF, ClipState::content(2));
            over(b, &FULL, HALF, ClipState::widen(2));
            over(b, &FULL, HALF, ClipState::content(1));
        });
        assert_eq!(batch.confine_to_clips(TALL), 5);
        let under = |depth, first| {
            let draws = batch.draws().iter();
            let of = move |d: &&BatchDraw| {
                d.stencil == ClipState::content(depth) && d.first_index == first
            };
            draws.filter(of).filter_map(|d| d.clip).collect::<Vec<_>>()
        };
        let first = under(1, 6);
        assert!(!first.is_empty());
        assert!(first.iter().all(|area| area.intersect(scissor) == *area));
        // The strip goes up to the right, and the one within it to the left.
        let (outer, inner) = (under(1, 30), under(2, 18));
        assert!(outer[0].x > 400 && outer[5].x < 100, "{outer:?}");
        assert!(inner[0].x < 100 && inner[5].x > 400, "{inner:?}");
    }

    /// A clip made under a scissor is undone under it, whatever is in force by then.
    #[test]
    fn a_clip_is_undone_under_the_scissor_it_was_made_under() {
        let mut batch = clipped(|b| over(b, &FULL, HALF, ClipState::content(1)));
        let scissor = Scissor::new(0, 300, 800, 100);
        batch.draws[0].clip = Some(scissor);
        batch.confine_to_clips(TALL);
        let last = batch.draws().last().expect("draws");
        assert_eq!(last.stencil, ClipState::widen(1));
        assert_eq!(last.first_index, 0);
        assert_eq!(last.clip, Some(scissor));
    }

    /// What is worth less than the draws it takes is left as it was.
    #[test]
    fn small_draws_of_many_corners_are_left_whole() {
        let many: Vec<u32> = FOUR.iter().copied().cycle().take(6000).collect();
        let small = FULL.map(|at| at.map(|v| v * 0.3));
        let mut batch = clipped(|b| {
            let blend = BlendMode::SrcOver;
            let stencil = ClipState::content(1);
            b.push_with(&small, &many, HALF, ColorFilter::None, blend, None, stencil)
                .expect("push");
        });
        // The clip is still undone by its shape.
        assert_eq!(batch.confine_to_clips(TALL), 1);
        assert_eq!(batch.draws()[1].clip, None);
        assert_eq!(batch.draws().len(), 3);
        // With few corners the same draw is cut.
        let mut few = clipped(|b| over(b, &small, HALF, ClipState::content(1)));
        assert_eq!(few.confine_to_clips(TALL), 2);
        assert!(few.draws().len() > 3);
        // And with nothing clipped there is nothing to look for.
        let mut plain = Batch::new();
        over(&mut plain, &FULL, HALF, ClipState::UNCLIPPED);
        assert_eq!(plain.confine_to_clips(TALL), 0);
    }

    /// A draw that reads what is under it is left whole, and one that a scissor's edge
    /// may change is kept to the box alone, whatever else it was kept to.
    #[test]
    fn what_a_scissor_may_change_is_not_put_in_bands() {
        let content = ClipState::content(1);
        let changes: [&dyn Fn(&mut BatchDraw); 2] = [&|draw| draw.destination = Some(0), &|draw| {
            draw.blend = BlendMode::SoftLight
        }];
        for change in changes {
            let mut batch = clipped(|b| over(b, &FULL, HALF, content));
            change(&mut batch.draws[1]);
            let was = format!("{:?}", batch.draws[1]);
            assert_eq!(batch.confine_to_clips(TALL), 1, "the clip alone");
            assert_eq!(batch.draws().len(), 3);
            assert_eq!(format!("{:?}", batch.draws()[1]), was);
        }

        // Half the strip, so that the box is less than the target.
        let half = SLANTED.map(|at| at.map(|v| v * 0.5));
        let mut batch = Batch::new();
        over(&mut batch, &half, HALF, ClipState::narrow(0));
        let small = FULL.map(|at| at.map(|v| v * 0.75));
        over(&mut batch, &small, HALF, content);
        batch.draws[1].material = Material::Ellipse {
            color: [0.5; 4],
            half_size: [0.5; 2],
            to_local: ToLocal::default(),
            stroke: 0.0,
        };
        batch.draws[1].clip = Some(Scissor::new(0, 0, 800, 400));
        assert_eq!(batch.confine_to_clips(TALL), 1);
        assert_eq!(batch.draws().len(), 2);
        let area = batch.draws()[1].clip.expect("a scissor");
        assert_eq!(area, Scissor::new(199, 174, 402, 226));
    }

    /// Where the stencil may hold more than the last shape drawn into it.
    #[test]
    fn a_clip_that_is_not_one_known_shape_is_left_alone() {
        let content = |b: &mut Batch| over(b, &FULL, HALF, ClipState::content(1));
        let steep = SLANTED.map(|[x, y]| [-x, y]);
        // Two shapes at one level, a draw between them: with none they are one draw,
        // and one shape.
        let mut two = clipped(|b| {
            content(b);
            over(b, &steep, HALF, ClipState::narrow(0));
            content(b);
        });
        // One undone in part, before another.
        let mut part = clipped(content);
        let corner = FULL.map(|at| at.map(|v| v * 0.5));
        part.draws.pop();
        part.reaches.pop();
        over(&mut part, &corner, HALF, ClipState::widen(1));
        over(&mut part, &steep, HALF, ClipState::narrow(0));
        content(&mut part);
        // One in perspective, one undone under a scissor, and one never made.
        let mut far = clipped(content);
        far.vertices[1].position[2] = 0.5;
        let mut held = clipped(|_| {});
        held.draws[1].clip = Some(Scissor::new(0, 0, 400, 700));
        over(&mut held, &steep, HALF, ClipState::narrow(0));
        content(&mut held);
        // One begun again from the outer level, the inner one still in the stencil.
        let mut stale = Batch::new();
        for at in [&SLANTED, &steep] {
            over(&mut stale, at, HALF, ClipState::narrow(0));
            over(&mut stale, at, HALF, ClipState::narrow(1));
        }
        over(&mut stale, &FULL, HALF, ClipState::content(2));
        let mut none = Batch::new();
        over(&mut none, &SLANTED, HALF, ClipState::narrow(1));
        over(&mut none, &FULL, HALF, ClipState::content(2));
        for (name, batch, changed) in [
            // The draw before, under a clip that was known.
            ("two", &mut two, 1),
            ("part", &mut part, 1),
            ("far", &mut far, 0),
            ("held", &mut held, 0),
            ("stale", &mut stale, 0),
            ("none", &mut none, 0),
        ] {
            let last = batch
                .draws()
                .iter()
                .rposition(|d| d.stencil.role == ClipRole::Content);
            let was = format!("{:?}", batch.draws()[last.expect("content")]);
            assert_eq!(batch.confine_to_clips(TALL), changed, "{name}");
            let mut left = batch.draws().iter().map(|draw| format!("{draw:?}"));
            assert!(left.any(|draw| draw == was), "{name}");
            assert_eq!(batch.reaches.len(), batch.draws().len());
        }
    }
}
