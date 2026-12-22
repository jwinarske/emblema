//! The image views and framebuffers a texture keeps.
//!
//! A pass made a view of its target, a view of every texture it sampled and a
//! framebuffer, and destroyed them when its submission finished. On a desktop
//! driver each is a fraction of a microsecond. On Vivante's a view is 59 of
//! them and on a Mali-G57 12, and a framebuffer is 2 to 3 on that Mali, for
//! every pass of every frame, and a frame of layers is many passes.
//!
//! So a texture this context made keeps them: a view of its first level to
//! render into, a view of every level to sample, and a framebuffer for each
//! render pass that draws into it with nothing else attached. They are
//! destroyed with the texture.
//!
//! An image the texture only borrows keeps none, since nothing here is told
//! when it goes: a swapchain's, wrapped again for every frame, or one lent by
//! the `gpu` module. Those have views for a pass, as before.

use crate::resource::{backend_err, vk_format, VulkanTexture};
use ash::vk;
use emblema_hal::Result;
use std::cell::{Cell, RefCell};

/// How many render passes may each have a framebuffer kept on one texture.
/// One format, one sample and no stencil leave whether the pass clears and
/// whether it presents, which is four.
const FRAMEBUFFERS: usize = 4;

/// What a texture keeps. Null and empty until first asked for.
#[derive(Default)]
pub(crate) struct Views {
    /// Of the first level, to render into.
    target: Cell<vk::ImageView>,
    /// Of every level, to sample. The target's where there is one level.
    sampled: Cell<vk::ImageView>,
    /// For a pass that attaches the target view and nothing else.
    framebuffers: RefCell<Vec<(vk::RenderPass, vk::Framebuffer)>>,
}

/// A view, and whether whoever asked has to destroy it.
#[derive(Clone, Copy)]
pub(crate) struct View {
    pub(crate) view: vk::ImageView,
    pub(crate) owned: bool,
}

fn create(device: &ash::Device, texture: &VulkanTexture, levels: u32) -> Result<vk::ImageView> {
    let info = vk::ImageViewCreateInfo::default()
        .image(texture.raw_image())
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk_format(texture.format()))
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                // A number and not `REMAINING_MIP_LEVELS`, which means the
                // same and which one driver takes literally: see
                // `docs/on-a-board.md`.
                .level_count(levels)
                .layer_count(1),
        );
    // SAFETY: the image is live and of this device, which `owns` checked
    // before the pass that asks.
    unsafe { device.create_image_view(&info, None) }
        .map_err(|e| backend_err("create_image_view", e))
}

impl VulkanTexture {
    /// A view of the first level, to render into.
    pub(crate) fn target_view(&self, device: &ash::Device) -> Result<View> {
        if !self.keeps_views() {
            return create(device, self, 1).map(|view| View { view, owned: true });
        }
        let mut view = self.views.target.get();
        if view == vk::ImageView::null() {
            view = create(device, self, 1)?;
            self.views.target.set(view);
        }
        Ok(View { view, owned: false })
    }

    /// A view of every level the image has, to sample.
    ///
    /// Every level, since a view over one level of a mipmapped image is a
    /// view a sampler cannot minify through, and the failure is silent: the
    /// chain is there, the sampler is willing, and every read still lands on
    /// the largest level.
    pub(crate) fn sampled_view(&self, device: &ash::Device) -> Result<View> {
        if self.mip_levels == 1 {
            return self.target_view(device);
        }
        if !self.keeps_views() {
            return create(device, self, self.mip_levels).map(|view| View { view, owned: true });
        }
        let mut view = self.views.sampled.get();
        if view == vk::ImageView::null() {
            view = create(device, self, self.mip_levels)?;
            self.views.sampled.set(view);
        }
        Ok(View { view, owned: false })
    }

    /// The framebuffer kept for `render_pass`, where the pass attaches this
    /// texture's kept view alone.
    pub(crate) fn kept_framebuffer(&self, render_pass: vk::RenderPass) -> Option<vk::Framebuffer> {
        self.views
            .framebuffers
            .borrow()
            .iter()
            .find(|(pass, _)| *pass == render_pass)
            .map(|(_, framebuffer)| *framebuffer)
    }

    /// Keep `framebuffer` for `render_pass`, and say whether it was kept: not
    /// for an image that keeps no views, nor past [`FRAMEBUFFERS`].
    ///
    /// A render pass lives as long as the context, so the pair stays good
    /// until the texture goes.
    pub(crate) fn keep_framebuffer(
        &self,
        render_pass: vk::RenderPass,
        framebuffer: vk::Framebuffer,
    ) -> bool {
        let mut kept = self.views.framebuffers.borrow_mut();
        if !self.keeps_views() || kept.len() >= FRAMEBUFFERS {
            return false;
        }
        kept.push((render_pass, framebuffer));
        true
    }

    /// How many views and framebuffers this texture keeps now, for a caller
    /// that wants to see them kept: none until a pass uses it, and none ever
    /// for an image it only borrows.
    pub fn kept_views(&self) -> usize {
        let view = |cell: &Cell<vk::ImageView>| usize::from(cell.get() != vk::ImageView::null());
        view(&self.views.target)
            + view(&self.views.sampled)
            + self.views.framebuffers.borrow().len()
    }

    /// Whether this texture's image is its own, and so are its views.
    fn keeps_views(&self) -> bool {
        !matches!(self.memory, crate::resource::TextureMemory::Borrowed)
    }

    /// Destroy what is kept. Before the image, and after every submission
    /// that drew into it or sampled it.
    pub(crate) fn destroy_views(&self, device: &ash::Device) {
        // SAFETY: the caller's to say; see above. Destroying null is allowed.
        unsafe {
            for (_, framebuffer) in self.views.framebuffers.borrow_mut().drain(..) {
                device.destroy_framebuffer(framebuffer, None);
            }
            device.destroy_image_view(self.views.target.replace(vk::ImageView::null()), None);
            device.destroy_image_view(self.views.sampled.replace(vk::ImageView::null()), None);
        }
    }
}
