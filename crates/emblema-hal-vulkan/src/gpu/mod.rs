//! Buffers, textures, programs and passes for a caller that builds its own
//! pipelines.
//!
//! The 2D renderer above this crate decides every buffer, texture and
//! pipeline it uses. This module is for the other kind of caller: one handed
//! descriptors, bytes and shaders by an application and asked to make them
//! real, which is what Flutter GPU is. Its types follow `flutter_gpu`'s --
//! [`PixelFormat`], [`StorageMode`] and [`TextureType`] list the same things
//! in the same order -- so that an embedder maps an index to a variant and
//! does not keep a table of its own.
//!
//! It shares the context's device, queue and allocator with the 2D renderer,
//! which is why it lives in this crate and not above it: a texture made here
//! is an image the renderer can sample, on one device, with no copy.
//!
//! # What is checked, and where
//!
//! Everything a caller can get wrong with a number is refused here with an
//! error that names it: a size of zero, a write past a buffer's end, a mip
//! level a texture does not have, a format the device cannot use the way the
//! descriptor asks. Nothing reaches the driver on the strength of a caller's
//! arithmetic. The application above is trusted code, but a wrong offset in
//! it should be an exception it can read, not a device fault that takes the
//! display down with it.
//!
//! What has been written is checked the same way, for each level and slice
//! of a texture: a read, a copy out or a load of one that nothing has
//! written is refused, where another of the same texture has been. A level
//! is written whole by a write, a pass that stores to it, or a copy into any
//! part of it. Sampling is the exception, checked for the texture alone:
//! a binding is a view of every level, and which a shader reads is the
//! shader's. A texture made [`TextureDescriptor::zeroed`] holds zeros from
//! the start, and every level and slice of it counts as written.
//!
//! # A pipeline built on another thread
//!
//! A draw builds a pipeline it finds missing, in the call. A caller whose
//! drawing thread cannot stop for the driver's compiler asks with
//! [`crate::VulkanContext::gpu_has_pipeline`] and builds the missing one on a
//! thread of its own; see [`PipelineJob`], which also says what becomes of
//! one when its program, device or context goes.
//!
//! Behind the `gpu` feature. The API is new and is expected to move while
//! the layer above it is written.

mod buffer;
mod copy;
mod format;
mod image;
mod job;
mod pass;
mod probe;
mod program;
mod shader;
mod state;
mod texture;
mod wait;

pub use buffer::Buffer;
pub use copy::TextureRegion;
pub use format::{FormatSupport, PixelFormat};
pub use job::{BuiltPipeline, ColorFormat, PassFormats, PipelineJob};
pub use pass::{
    ColorAttachment, DepthStencilAttachment, Draw, Encoder, IndexBinding, PassTarget, Scissor,
    Submission, TextureBinding, UniformBinding, VertexBufferBinding, Viewport, RETIRE_TIMEOUT,
};
pub(crate) use program::State;
pub use program::{
    Binding, BindingKind, Limits, Program, VertexAttribute, VertexBufferLayout, VertexFormat,
    VertexLayout, VertexStep,
};
pub use shader::{Shader, ShaderStage};
pub use state::{
    BlendFactor, BlendOperation, ColorBlend, CompareFunction, CullMode, DrawState, IndexType,
    LoadAction, MinMagFilter, MipFilter, PolygonMode, PrimitiveType, SamplerAddressMode,
    SamplerDescriptor, StencilFace, StencilOperation, StoreAction, WindingOrder,
};
pub use texture::{Texture, TextureDescriptor, TextureType, MAX_PENDING_WRITES};
pub use wait::SubmissionWaiter;

/// Where a resource's memory lives, as `flutter_gpu`'s `StorageMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageMode {
    /// Mapped: the caller writes it directly.
    HostVisible,
    /// On the device only: written by a copy.
    DevicePrivate,
    /// On the device only, and only for the length of a pass: an attachment
    /// whose contents are not read afterwards. Given lazily allocated memory
    /// where the device has it, which a tiling GPU never backs.
    DeviceTransient,
}

impl StorageMode {
    /// The mode at `flutter_gpu`'s index for it, or `None` past the end.
    pub const fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::HostVisible),
            1 => Some(Self::DevicePrivate),
            2 => Some(Self::DeviceTransient),
            _ => None,
        }
    }
}
