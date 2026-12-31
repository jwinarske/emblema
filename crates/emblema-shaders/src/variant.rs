// Included by `build.rs` as well as compiled into the library, so the build
// step and the lookup agree on what each variant is and where it sits without
// a second list to keep in step. That is why this file names nothing outside
// itself and carries no inner doc comment.

/// Which material arms of the built-in shader a variant carries, beyond the
/// core: a solid color, the gradients, and glyphs. Every variant has the core
/// but [`SolidKinds::Images`], which draws images and nothing else,
/// [`SolidKinds::PlainImages`], which draws the commonest of them,
/// [`SolidKinds::Gradients`] and [`SolidKinds::PlacedGradients`], which draw the
/// commonest gradients, and [`SolidKinds::OneColor`], which draws one color.
///
/// One at most, because a draw has one material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SolidKinds {
    /// The core alone.
    Core,
    /// An image.
    Images,
    /// A mesh sampling a texture at its own coordinates.
    Meshes,
    /// Rounded rectangles, ellipses, a rounded rectangle's blur, point fields
    /// and shadow meshes.
    Shapes,
    /// A blur or a morphology pass.
    Passes,
    /// Linear and radial gradients of two to four stops, clamped past their
    /// ends. The core draws every other gradient, and these too.
    Gradients,
    /// An image or a layer clamped at its edges and read once, linearly or at
    /// the nearest texel. [`SolidKinds::Images`] draws every other image, and these too.
    PlainImages,
    /// The core, for a gradient in a pass that does not start on the dither's
    /// tile: it adds where the pass starts to a pixel's place. Apart from
    /// [`SolidKinds::Core`], every other gradient being spared the additions,
    /// a fortieth of one on a Raspberry Pi 5.
    PlacedCore,
    /// [`SolidKinds::Gradients`], in such a pass.
    PlacedGradients,
    /// One color, the commonest of all. The core draws it too, by way of the
    /// tests that tell its kinds apart, and V3D runs both sides of nearly every
    /// branch: a color paid for the gradients it is not.
    OneColor,
}

impl SolidKinds {
    /// Every value, in the order the variants are laid out.
    pub const ALL: [SolidKinds; 10] = [
        SolidKinds::Core,
        SolidKinds::Images,
        SolidKinds::Meshes,
        SolidKinds::Shapes,
        SolidKinds::Passes,
        SolidKinds::Gradients,
        SolidKinds::PlainImages,
        SolidKinds::PlacedCore,
        SolidKinds::PlacedGradients,
        SolidKinds::OneColor,
    ];
}

/// Whether a variant blends with what is under the draw, and how it reads it.
///
/// For an advanced mode the device's blend unit cannot do, the draw reads the
/// target as it stood before the draw from a texture holding a copy of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Destination {
    /// Reads nothing under the draw.
    None,
    /// Fetches the pixel under the fragment: exact on every device that
    /// fetches correctly, and what every backend asks for by default.
    Fetched,
    /// Samples the texture at the pixel's center, at level zero, placed by
    /// the fragment's clip position rather than the texture's size.
    ///
    /// For a device whose fetch is wrong. Vivante's Vulkan driver on a
    /// GC7000UL fetched, from pixels a pass's clear wrote, the memory under the
    /// clear, while a sampled read was right (#452). Not exact in general: the
    /// interpolated position can land a rounding step off the center, and
    /// under a linear filter that truncates the neighbor would then count.
    Sampled,
}

impl Destination {
    /// Every value, in the order the variants are laid out.
    pub const ALL: [Destination; 3] = [
        Destination::None,
        Destination::Fetched,
        Destination::Sampled,
    ];

    /// Whether the variant reads the destination at all.
    pub const fn reads(self) -> bool {
        !matches!(self, Destination::None)
    }
}

/// What stands for the blend mode in the translations of a variant that reads
/// its destination, until a backend puts one there
/// (`SolidVariant::spirv_with`): no mode's code, and no number anything
/// else in a module is. ("MODE", in ASCII.) A shader left with it blends by the
/// mode each draw brings, and holds them all.
///
/// Put there afterwards rather than translated fifteen times over, which would
/// be eight times as many translations of the shader as there are.
pub const NO_MODE: u32 = 0x4d4f_4445;

/// What stands for the stops a pipeline draws in the translations of the
/// gradient variants, until a backend puts two there
/// (`SolidVariant::spirv_with`), as [`NO_MODE`] does for a mode. ("STOP", in
/// ASCII.) A shader left with it draws gradients of two to four.
pub const ANY_STOPS: u32 = 0x5354_4f50;

/// One translation of the built-in shader, with only the parts a draw needs.
///
/// Each part left out is code a driver does not compile. The whole shader
/// took seconds to compile on some drivers with their shader caches empty;
/// see the note above the overrides in `solid.wgsl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SolidVariant {
    pub kinds: SolidKinds,
    /// Applies a color filter.
    pub filters: bool,
    /// Blends the tint by a mode other than `Modulate`.
    pub tint_blends: bool,
    /// Blends with what is under the draw, read from a texture, for an
    /// advanced mode the device's blend unit cannot do; see [`Destination`].
    pub destination: Destination,
}

impl SolidVariant {
    /// How many variants there are.
    pub const COUNT: usize = SolidKinds::ALL.len() * Destination::ALL.len() * 4;

    /// The variant a draw with a glyph needs, or a gradient that
    /// [`SolidKinds::Gradients`] does not draw, unfiltered and tinted by
    /// `Modulate`.
    pub const CORE: SolidVariant = SolidVariant {
        kinds: SolidKinds::Core,
        filters: false,
        tint_blends: false,
        destination: Destination::None,
    };

    /// Whether this draws the commonest gradients and nothing else, and so can
    /// be given how many stops they have.
    pub const fn draws_gradients_alone(self) -> bool {
        matches!(
            self.kinds,
            SolidKinds::Gradients | SolidKinds::PlacedGradients
        )
    }

    /// Where this variant sits among [`SolidVariant::every`].
    pub const fn index(self) -> usize {
        let kinds = match self.kinds {
            SolidKinds::Core => 0,
            SolidKinds::Images => 1,
            SolidKinds::Meshes => 2,
            SolidKinds::Shapes => 3,
            SolidKinds::Passes => 4,
            SolidKinds::Gradients => 5,
            SolidKinds::PlainImages => 6,
            SolidKinds::PlacedCore => 7,
            SolidKinds::PlacedGradients => 8,
            SolidKinds::OneColor => 9,
        };
        let destination = match self.destination {
            Destination::None => 0,
            Destination::Fetched => 1,
            Destination::Sampled => 2,
        };
        kinds * Destination::ALL.len() * 4
            + destination * 4
            + (self.filters as usize) * 2
            + self.tint_blends as usize
    }

    /// Every variant, in index order.
    pub fn every() -> impl Iterator<Item = SolidVariant> {
        SolidKinds::ALL.into_iter().flat_map(|kinds| {
            Destination::ALL.into_iter().flat_map(move |destination| {
                [(false, false), (false, true), (true, false), (true, true)].map(
                    move |(filters, tint_blends)| SolidVariant {
                        kinds,
                        filters,
                        tint_blends,
                        destination,
                    },
                )
            })
        })
    }

    /// The value of each of `solid.wgsl`'s overrides for this variant.
    pub fn overrides(self) -> [(&'static str, bool); 12] {
        [
            ("IMAGES", self.kinds == SolidKinds::Images),
            ("MESHES", self.kinds == SolidKinds::Meshes),
            ("SHAPES", self.kinds == SolidKinds::Shapes),
            ("PASSES", self.kinds == SolidKinds::Passes),
            ("GRADIENTS", self.draws_gradients_alone()),
            (
                "PLACED",
                matches!(
                    self.kinds,
                    SolidKinds::PlacedCore | SolidKinds::PlacedGradients
                ),
            ),
            ("PLAIN_IMAGES", self.kinds == SolidKinds::PlainImages),
            ("ONE_COLOR", self.kinds == SolidKinds::OneColor),
            ("FILTERS", self.filters),
            ("TINT_BLENDS", self.tint_blends),
            ("DST_READ", self.destination.reads()),
            ("DST_SAMPLED", self.destination == Destination::Sampled),
        ]
    }
}
