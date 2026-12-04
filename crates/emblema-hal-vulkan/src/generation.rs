//! Which device a handle was made on.
//!
//! A context made again after its device was lost (`VulkanContext::recover`)
//! is a new device behind the same context, and every handle a caller holds
//! from before is an object of the old one. Used on the new device it would be
//! undefined behavior; destroyed through the new device's allocator it would
//! free memory that allocator never gave out. So each handle carries the tag
//! of the device that made it, the context refuses a handle whose tag is not
//! its own, and destroying one goes to the device that made it.
//!
//! The tag is shared rather than a number so that it also counts: a retired
//! device is kept until no handle of the caller's holds its tag, and then
//! destroyed, which is what lets a caller release its old handles at its own
//! pace without the old device either outliving them all or dying under one.

use std::sync::Arc;

/// One device's tag. Compared by identity, never by value.
#[derive(Debug)]
pub struct Generation {
    /// Counted from zero for a context's first device, for messages only.
    pub(crate) number: u64,
}

pub(crate) type Tag = Arc<Generation>;

pub(crate) fn first() -> Tag {
    Arc::new(Generation { number: 0 })
}

pub(crate) fn after(tag: &Tag) -> Tag {
    Arc::new(Generation {
        number: tag.number + 1,
    })
}

/// A handle that says which device made it.
pub(crate) trait Tagged {
    /// `None` for a handle no device here made, which is never refused.
    fn generation(&self) -> Option<&Tag>;
}

impl Tagged for crate::resource::VulkanTexture {
    fn generation(&self) -> Option<&Tag> {
        self.generation.as_ref()
    }
}

impl Tagged for crate::fence::VulkanFence {
    fn generation(&self) -> Option<&Tag> {
        Some(&self.generation)
    }
}

#[cfg(feature = "gpu")]
mod gpu {
    use super::{Tag, Tagged};

    macro_rules! tagged {
        ($($ty:ty),*) => {$(
            impl Tagged for $ty {
                fn generation(&self) -> Option<&Tag> {
                    Some(&self.generation)
                }
            }
        )*};
    }

    tagged!(
        crate::gpu::Buffer,
        crate::gpu::Texture,
        crate::gpu::Program,
        crate::gpu::Shader,
        crate::gpu::Encoder,
        crate::gpu::Submission
    );
}

impl crate::VulkanContext {
    /// Refuse a handle another device made.
    ///
    /// [`emblema_hal::Error::DeviceLost`], since that is what happened to the
    /// device that made it: a handle from before a recovery is a handle of the
    /// device that was lost.
    ///
    /// A handle from another context altogether is refused the same way. That
    /// is misuse rather than a loss, and the error does not tell the two
    /// apart; telling them apart would need an error kind `emblema_hal` does
    /// not have.
    pub(crate) fn owns(&self, handle: &(impl Tagged + ?Sized)) -> emblema_hal::Result<()> {
        match handle.generation() {
            Some(tag) if !Arc::ptr_eq(tag, &self.generation) => Err(emblema_hal::Error::DeviceLost),
            _ => Ok(()),
        }
    }
}
