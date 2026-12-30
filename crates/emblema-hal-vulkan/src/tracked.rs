//! What a texture's image is tracked as being in, as work is recorded.
//!
//! A recording names the layout each image is in when it is recorded, and moves
//! the tracked one along, so that the next recording starts from there. That is
//! ahead of the image itself until the recording has been submitted, and wrong
//! where it never is. So a recording keeps what it moved each image from
//! ([`Used`]), and one that is given up puts that back.

use crate::resource::VulkanTexture;
use ash::vk;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::Arc;

/// Where an image is, and whether it is still to be acquired.
///
/// Shared between the texture and the recordings that use it: a texture is its
/// caller's, who may have moved or destroyed it by the time one is given up.
/// Atomic for a texture to be sent to another thread, and never used by two at
/// once in a way that needs an order.
#[derive(Debug, Clone)]
pub(crate) struct Tracked(Arc<State>);

#[derive(Debug)]
struct State {
    layout: AtomicI32,
    /// `VK_QUEUE_FAMILY_IGNORED` for none, which is no family's index.
    acquire: AtomicU32,
}

impl Tracked {
    /// An image in `layout`, to be acquired from the foreign queue into
    /// `acquire` first where that names a family.
    pub(crate) fn new(layout: vk::ImageLayout, acquire: Option<u32>) -> Self {
        Self(Arc::new(State {
            layout: AtomicI32::new(layout.as_raw()),
            acquire: AtomicU32::new(acquire.unwrap_or(vk::QUEUE_FAMILY_IGNORED)),
        }))
    }

    pub(crate) fn layout(&self) -> vk::ImageLayout {
        vk::ImageLayout::from_raw(self.0.layout.load(Ordering::Relaxed))
    }

    pub(crate) fn set_layout(&self, layout: vk::ImageLayout) {
        self.0.layout.store(layout.as_raw(), Ordering::Relaxed);
    }

    /// The queue family to acquire the image into, if it is still to be.
    pub(crate) fn acquire(&self) -> Option<u32> {
        let family = self.0.acquire.load(Ordering::Relaxed);
        (family != vk::QUEUE_FAMILY_IGNORED).then_some(family)
    }

    /// [`Self::acquire`], for the recording that acquires it.
    pub(crate) fn take_acquire(&self) -> Option<u32> {
        let family = self.acquire();
        self.set_acquire(None);
        family
    }

    fn set_acquire(&self, family: Option<u32>) {
        let family = family.unwrap_or(vk::QUEUE_FAMILY_IGNORED);
        self.0.acquire.store(family, Ordering::Relaxed);
    }
}

/// An image a recording uses, and what it was tracked as before that.
pub(crate) struct Used {
    pub(crate) image: vk::Image,
    tracked: Tracked,
    layout: vk::ImageLayout,
    acquire: Option<u32>,
}

impl Used {
    /// `texture`, about to be used by commands not recorded yet.
    pub(crate) fn new(texture: &VulkanTexture) -> Self {
        Self {
            image: texture.image,
            tracked: texture.tracked.clone(),
            layout: texture.tracked.layout(),
            acquire: texture.tracked.acquire(),
        }
    }

    /// The commands were given up: the image is where it was before them.
    pub(crate) fn put_back(&self) {
        self.tracked.set_layout(self.layout);
        self.tracked.set_acquire(self.acquire);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emblema_hal::{Extent2D, PixelFormat};

    /// An imported image is acquired once, by the first recording to use it;
    /// where that is given up, by the next.
    #[test]
    fn an_acquire_that_never_ran_is_still_owed() {
        let texture = VulkanTexture::wrap_image(
            vk::Image::null(),
            Extent2D::new(1, 1),
            PixelFormat::Rgba8Unorm,
            vk::ImageLayout::UNDEFINED,
        );
        texture.tracked.set_acquire(Some(0));
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let first = Used::new(&texture);
        assert_eq!(texture.tracked.take_acquire(), Some(0));
        texture.tracked.set_layout(sampled);
        let second = Used::new(&texture);
        assert_eq!(texture.tracked.take_acquire(), None, "once");

        second.put_back();
        assert_eq!(texture.tracked.acquire(), None, "the first still runs");
        assert_eq!(texture.tracked.layout(), sampled);
        first.put_back();
        assert_eq!(texture.tracked.acquire(), Some(0));
        assert_eq!(texture.tracked.layout(), vk::ImageLayout::UNDEFINED);
    }
}
