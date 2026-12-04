//! The state a draw is made with, as `flutter_gpu` names it.
//!
//! Each enum lists what `flutter_gpu`'s does in the same order, so an
//! embedder maps an index to a variant with `from_index`. Together, in
//! [`DrawState`], they are the key a pipeline is kept under: Impeller builds
//! or finds a pipeline for the whole descriptor on each draw, and this does
//! the same, on every device, with no state left to the command buffer.

use ash::vk;

/// An enum whose variants are `flutter_gpu`'s, in its order.
macro_rules! indexed {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $vk:expr,)+ } -> $vkty:ty) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vmeta])* $variant,)+ }

        impl $name {
            /// Every variant, in `flutter_gpu`'s order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The variant at `flutter_gpu`'s index for it, or `None` past
            /// the end.
            pub fn from_index(index: u32) -> Option<Self> {
                Self::ALL.get(usize::try_from(index).ok()?).copied()
            }

            #[allow(dead_code)]
            pub(crate) const fn vk(self) -> $vkty {
                match self { $(Self::$variant => $vk,)+ }
            }
        }
    };
}

indexed! {
    /// A blend factor.
    BlendFactor {
        Zero => vk::BlendFactor::ZERO,
        One => vk::BlendFactor::ONE,
        SourceColor => vk::BlendFactor::SRC_COLOR,
        OneMinusSourceColor => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        SourceAlpha => vk::BlendFactor::SRC_ALPHA,
        OneMinusSourceAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        DestinationColor => vk::BlendFactor::DST_COLOR,
        OneMinusDestinationColor => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        DestinationAlpha => vk::BlendFactor::DST_ALPHA,
        OneMinusDestinationAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        SourceAlphaSaturated => vk::BlendFactor::SRC_ALPHA_SATURATE,
        BlendColor => vk::BlendFactor::CONSTANT_COLOR,
        OneMinusBlendColor => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        BlendAlpha => vk::BlendFactor::CONSTANT_ALPHA,
        OneMinusBlendAlpha => vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA,
    } -> vk::BlendFactor
}

indexed! {
    /// How source and destination are combined.
    BlendOperation {
        Add => vk::BlendOp::ADD,
        Subtract => vk::BlendOp::SUBTRACT,
        ReverseSubtract => vk::BlendOp::REVERSE_SUBTRACT,
    } -> vk::BlendOp
}

indexed! {
    /// What an attachment holds when a pass begins.
    LoadAction {
        /// Undefined: the pass draws every texel it reads.
        DontCare => vk::AttachmentLoadOp::DONT_CARE,
        /// What it held before.
        Load => vk::AttachmentLoadOp::LOAD,
        /// The clear value.
        Clear => vk::AttachmentLoadOp::CLEAR,
    } -> vk::AttachmentLoadOp
}

/// What becomes of an attachment when a pass ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoreAction {
    /// Discarded.
    DontCare,
    /// Kept.
    Store,
    /// Resolved into the resolve texture, the samples discarded.
    MultisampleResolve,
    /// Resolved, and the samples kept as well.
    StoreAndMultisampleResolve,
}

impl StoreAction {
    /// The action at `flutter_gpu`'s index for it, or `None` past the end.
    pub const fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::DontCare),
            1 => Some(Self::Store),
            2 => Some(Self::MultisampleResolve),
            3 => Some(Self::StoreAndMultisampleResolve),
            _ => None,
        }
    }

    /// Whether the attachment's own contents are kept.
    pub const fn stores(self) -> bool {
        matches!(self, Self::Store | Self::StoreAndMultisampleResolve)
    }

    /// Whether the pass resolves it.
    pub const fn resolves(self) -> bool {
        matches!(
            self,
            Self::MultisampleResolve | Self::StoreAndMultisampleResolve
        )
    }
}

indexed! {
    /// A sampler's filter within a level.
    MinMagFilter {
        Nearest => vk::Filter::NEAREST,
        Linear => vk::Filter::LINEAR,
    } -> vk::Filter
}

indexed! {
    /// A sampler's filter between levels.
    MipFilter {
        Nearest => vk::SamplerMipmapMode::NEAREST,
        Linear => vk::SamplerMipmapMode::LINEAR,
    } -> vk::SamplerMipmapMode
}

indexed! {
    /// What a sampler reads outside zero to one.
    SamplerAddressMode {
        ClampToEdge => vk::SamplerAddressMode::CLAMP_TO_EDGE,
        Repeat => vk::SamplerAddressMode::REPEAT,
        Mirror => vk::SamplerAddressMode::MIRRORED_REPEAT,
    } -> vk::SamplerAddressMode
}

indexed! {
    /// The width of an index.
    IndexType {
        Int16 => vk::IndexType::UINT16,
        Int32 => vk::IndexType::UINT32,
    } -> vk::IndexType
}

impl IndexType {
    /// Bytes per index.
    pub const fn size(self) -> u64 {
        match self {
            Self::Int16 => 2,
            Self::Int32 => 4,
        }
    }
}

indexed! {
    /// What the vertices of a draw assemble into.
    PrimitiveType {
        Triangle => vk::PrimitiveTopology::TRIANGLE_LIST,
        TriangleStrip => vk::PrimitiveTopology::TRIANGLE_STRIP,
        Line => vk::PrimitiveTopology::LINE_LIST,
        LineStrip => vk::PrimitiveTopology::LINE_STRIP,
        Point => vk::PrimitiveTopology::POINT_LIST,
    } -> vk::PrimitiveTopology
}

indexed! {
    /// Which faces are discarded.
    CullMode {
        None => vk::CullModeFlags::NONE,
        FrontFace => vk::CullModeFlags::FRONT,
        BackFace => vk::CullModeFlags::BACK,
    } -> vk::CullModeFlags
}

indexed! {
    /// Which winding is a front face.
    WindingOrder {
        Clockwise => vk::FrontFace::CLOCKWISE,
        CounterClockwise => vk::FrontFace::COUNTER_CLOCKWISE,
    } -> vk::FrontFace
}

indexed! {
    /// How a polygon is rasterized.
    PolygonMode {
        Fill => vk::PolygonMode::FILL,
        /// Edges only. Needs [`emblema_hal::GpuSupport::fill_mode_non_solid`].
        Line => vk::PolygonMode::LINE,
    } -> vk::PolygonMode
}

indexed! {
    /// A depth or stencil comparison.
    CompareFunction {
        Never => vk::CompareOp::NEVER,
        Always => vk::CompareOp::ALWAYS,
        Less => vk::CompareOp::LESS,
        Equal => vk::CompareOp::EQUAL,
        LessEqual => vk::CompareOp::LESS_OR_EQUAL,
        Greater => vk::CompareOp::GREATER,
        NotEqual => vk::CompareOp::NOT_EQUAL,
        GreaterEqual => vk::CompareOp::GREATER_OR_EQUAL,
    } -> vk::CompareOp
}

indexed! {
    /// What a stencil test does to the stencil value.
    StencilOperation {
        Keep => vk::StencilOp::KEEP,
        Zero => vk::StencilOp::ZERO,
        SetToReferenceValue => vk::StencilOp::REPLACE,
        IncrementClamp => vk::StencilOp::INCREMENT_AND_CLAMP,
        DecrementClamp => vk::StencilOp::DECREMENT_AND_CLAMP,
        Invert => vk::StencilOp::INVERT,
        IncrementWrap => vk::StencilOp::INCREMENT_AND_WRAP,
        DecrementWrap => vk::StencilOp::DECREMENT_AND_WRAP,
    } -> vk::StencilOp
}

/// How one color attachment blends, with `flutter_gpu`'s defaults: blending
/// off, and the equation it would use once on, premultiplied source over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorBlend {
    pub enabled: bool,
    pub color_operation: BlendOperation,
    pub source_color: BlendFactor,
    pub destination_color: BlendFactor,
    pub alpha_operation: BlendOperation,
    pub source_alpha: BlendFactor,
    pub destination_alpha: BlendFactor,
}

impl Default for ColorBlend {
    fn default() -> Self {
        Self {
            enabled: false,
            color_operation: BlendOperation::Add,
            source_color: BlendFactor::One,
            destination_color: BlendFactor::OneMinusSourceAlpha,
            alpha_operation: BlendOperation::Add,
            source_alpha: BlendFactor::One,
            destination_alpha: BlendFactor::OneMinusSourceAlpha,
        }
    }
}

/// One face's stencil test, with `flutter_gpu`'s defaults: always pass and
/// keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StencilFace {
    pub compare: CompareFunction,
    pub stencil_failure: StencilOperation,
    pub depth_failure: StencilOperation,
    pub depth_stencil_pass: StencilOperation,
    pub read_mask: u32,
    pub write_mask: u32,
}

impl Default for StencilFace {
    fn default() -> Self {
        Self {
            compare: CompareFunction::Always,
            stencil_failure: StencilOperation::Keep,
            depth_failure: StencilOperation::Keep,
            depth_stencil_pass: StencilOperation::Keep,
            read_mask: 0xffff_ffff,
            write_mask: 0xffff_ffff,
        }
    }
}

impl StencilFace {
    /// Whether any outcome of the test changes the stencil value.
    fn writes(self) -> bool {
        [
            self.stencil_failure,
            self.depth_failure,
            self.depth_stencil_pass,
        ]
        .iter()
        .any(|op| *op != StencilOperation::Keep)
    }

    pub(crate) fn vk(self) -> vk::StencilOpState {
        vk::StencilOpState {
            fail_op: self.stencil_failure.vk(),
            pass_op: self.depth_stencil_pass.vk(),
            depth_fail_op: self.depth_failure.vk(),
            compare_op: self.compare.vk(),
            compare_mask: self.read_mask,
            write_mask: self.write_mask,
            // Set while recording: it changes per draw far more often than
            // the test does.
            reference: 0,
        }
    }
}

/// Everything about a draw that a pipeline is built for, apart from the
/// program and the pass. `flutter_gpu`'s defaults, which draw filled
/// triangles with nothing culled, no blending and no depth or stencil test.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DrawState {
    pub primitive: PrimitiveType,
    pub polygon_mode: PolygonMode,
    pub cull_mode: CullMode,
    pub winding: WindingOrder,
    /// One per color attachment of the pass, in order. Fewer than the pass
    /// has leaves the rest at the default, and any past them are not used.
    /// The entries used, those left at the default among them, must all be
    /// the same on a device without
    /// [`independent_blend`](super::Limits::independent_blend).
    pub blend: Vec<ColorBlend>,
    /// Whether a fragment that passes the depth test writes its depth.
    pub depth_write: bool,
    /// The depth test. `Always` with no write is no depth test at all.
    pub depth_compare: CompareFunction,
    pub stencil_front: StencilFace,
    pub stencil_back: StencilFace,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            primitive: PrimitiveType::Triangle,
            polygon_mode: PolygonMode::Fill,
            cull_mode: CullMode::None,
            winding: WindingOrder::Clockwise,
            blend: Vec::new(),
            depth_write: false,
            depth_compare: CompareFunction::Always,
            stencil_front: StencilFace::default(),
            stencil_back: StencilFace::default(),
        }
    }
}

impl DrawState {
    /// Whether a face writes stencil through a mask that holds back some of
    /// its eight bits: one that a device that writes them all would draw
    /// wrong. A face that keeps the value on every outcome writes nothing,
    /// whatever its mask.
    pub(crate) fn writes_stencil_through_a_mask(&self) -> bool {
        [self.stencil_front, self.stencil_back]
            .iter()
            .any(|face| face.write_mask & 0xff != 0xff && face.writes())
    }

    /// Whether the back face writes stencil through a mask whose eight bits
    /// are not the front face's: one that a device using the front's mask
    /// for both would draw wrong. A back face that keeps the value on every
    /// outcome writes nothing, whatever its mask.
    pub(crate) fn writes_back_stencil_through_its_own_mask(&self) -> bool {
        self.stencil_back.writes()
            && self.stencil_back.write_mask & 0xff != self.stencil_front.write_mask & 0xff
    }

    /// Whether either face tests or changes the stencil value.
    pub(crate) fn uses_stencil(&self) -> bool {
        let default = StencilFace::default();
        self.stencil_front != default || self.stencil_back != default
    }
}

/// How a texture is sampled, with `flutter_gpu`'s defaults.
///
/// Non-exhaustive, so that a field can be added in a minor release -- an
/// anisotropy level (#334). Outside this crate it is built from
/// [`Default::default`], with the fields wanted then set on the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SamplerDescriptor {
    pub min_filter: MinMagFilter,
    pub mag_filter: MinMagFilter,
    pub mip_filter: MipFilter,
    pub width_address_mode: SamplerAddressMode,
    pub height_address_mode: SamplerAddressMode,
    /// The most texels along a line of anisotropy a sample may take, as
    /// `GpuSupport::max_sampler_anisotropy` counts them. 1, the default, is
    /// no anisotropic filtering, as is 0. A sampler asking for more than the
    /// device's limit, or for any on a device without the feature, is refused
    /// with `Error::LimitExceeded` by every draw that binds it.
    pub max_anisotropy: u32,
}

impl Default for SamplerDescriptor {
    fn default() -> Self {
        Self {
            min_filter: MinMagFilter::Nearest,
            mag_filter: MinMagFilter::Nearest,
            mip_filter: MipFilter::Nearest,
            width_address_mode: SamplerAddressMode::ClampToEdge,
            height_address_mode: SamplerAddressMode::ClampToEdge,
            max_anisotropy: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each enum's index is `flutter_gpu`'s: the first and last of each, and
    /// nothing past the end.
    #[test]
    fn an_index_is_flutter_gpus_index() {
        assert_eq!(BlendFactor::from_index(0), Some(BlendFactor::Zero));
        assert_eq!(
            BlendFactor::from_index(14),
            Some(BlendFactor::OneMinusBlendAlpha)
        );
        assert_eq!(BlendFactor::from_index(15), None);
        assert_eq!(
            CompareFunction::from_index(1),
            Some(CompareFunction::Always)
        );
        assert_eq!(
            CompareFunction::from_index(7),
            Some(CompareFunction::GreaterEqual)
        );
        assert_eq!(
            StencilOperation::from_index(2),
            Some(StencilOperation::SetToReferenceValue)
        );
        assert_eq!(StencilOperation::from_index(8), None);
        assert_eq!(PrimitiveType::from_index(4), Some(PrimitiveType::Point));
        assert_eq!(CullMode::from_index(2), Some(CullMode::BackFace));
        assert_eq!(
            WindingOrder::from_index(1),
            Some(WindingOrder::CounterClockwise)
        );
        assert_eq!(IndexType::from_index(1), Some(IndexType::Int32));
        assert_eq!(LoadAction::from_index(2), Some(LoadAction::Clear));
        assert_eq!(
            StoreAction::from_index(3),
            Some(StoreAction::StoreAndMultisampleResolve)
        );
        assert_eq!(StoreAction::from_index(4), None);
        assert_eq!(
            SamplerAddressMode::from_index(2),
            Some(SamplerAddressMode::Mirror)
        );
        assert_eq!(PolygonMode::from_index(u32::MAX), None);
    }

    /// The default state tests nothing, so a pass with no depth or stencil
    /// attachment can use it; a changed face is noticed.
    #[test]
    fn the_default_state_uses_no_stencil() {
        let mut state = DrawState::default();
        assert!(!state.uses_stencil());
        state.stencil_back.compare = CompareFunction::Equal;
        assert!(state.uses_stencil());
    }
}
