//! The presentation trait, and the offscreen target.

use crate::BufferAges;
use emblema_hal::{Extent2D, Hal, HalContext, PixelFormat, Result, TextureDescriptor};

/// Where finished frames go, and what paces the frame loop.
///
/// Presentation is the axis orthogonal to the rendering HAL: the HAL turns draw
/// commands into pixels in a GPU image, and a target decides how that image
/// reaches a display and when the next frame may start. Pacing lives here
/// because it differs completely between targets — swapchain acquire semantics
/// for a window, page-flip completion for direct scanout — while the renderer
/// above is identical either way.
///
/// The methods take a context because every backend's resources belong to one,
/// and a target holds images the backend allocated.
pub trait PresentTarget<H: Hal> {
    /// Current output geometry, which changes on resize or hotplug: the size
    /// of the image a frame is drawn into. A target may be asked to hand
    /// out images turned from the way the surface is seen, and then says so
    /// and gives the surface's own size besides.
    fn extent(&self) -> Extent2D;

    fn format(&self) -> PixelFormat;

    /// Wait until a frame slot is available and return what to render into.
    ///
    /// This is where a target blocks, according to its own pacing policy. The
    /// renderer never blocks on presentation internals; it draws into whatever
    /// image it is handed.
    fn acquire(&mut self, ctx: &mut H::Context) -> Result<&mut H::Texture>;

    /// As [`Self::acquire`], without waiting: `None` when no frame slot is
    /// available yet, and no frame is acquired.
    ///
    /// For a caller whose thread has other work for the device while a
    /// frame waits for the display: it asks, does some of that work, and
    /// asks again. `None` is not an error, and [`Self::acquire`] or another
    /// try may follow. A frame given is acquired exactly as
    /// [`Self::acquire`] would have it.
    ///
    /// What does not wait is the pacing: the older frame a slot is held
    /// for, and the display. A target may still take the time it needs to
    /// rebuild itself after a resize, and may have by the time it answers
    /// `None`: its extent is to be read again. It may also have retired
    /// frames that had finished.
    ///
    /// A frame that never finishes and a display that has stopped are
    /// `None` for as long as they are asked about. [`Self::acquire`] is
    /// what waits long enough to call either a timeout, and a caller that
    /// only asks sets its own bound.
    ///
    /// The default is [`Self::acquire`], which is right for a target that
    /// never waits there.
    fn try_acquire(&mut self, ctx: &mut H::Context) -> Result<Option<&mut H::Texture>> {
        self.acquire(ctx).map(Some)
    }

    /// How many presents ago the picture in the acquired image was
    /// presented: one where it holds the last frame presented, two the one
    /// before, and zero where what it holds is not known.
    ///
    /// For a caller that repaints only what changed. It draws over the
    /// acquired image what differs between that older frame and this one:
    /// what changed in each of the last `age` frames, this one included. At
    /// zero it draws everything. The number is not the depth of a ring or a
    /// steady one: which image is given is the target's choice, frame by
    /// frame.
    ///
    /// Only presented frames count. What changed in a frame that was drawn
    /// and not presented belongs with the changes of the next one that is,
    /// or the images that missed it never get it.
    ///
    /// Read it once, after [`Self::acquire`] and before drawing. It is zero
    /// for an image drawn into and not presented, as when presenting fails,
    /// once the target has been told of the drawing or the frame is acquired
    /// again; and after the images are made again, by
    /// [`Self::reconfigure`], by a rebuild of the target's own or after a
    /// lost device. A frame presented was drawn whole, as far as this knows:
    /// a caller that presents one it did not finish keeps account of that
    /// itself.
    ///
    /// To keep what the image holds, a recording has no background
    /// (`Canvas::clear` is not called) and what changed goes into a layer of
    /// that size, composited with `Src`. "Repainting only what changed" in
    /// `docs/architecture.md` has which rectangle that is, which is more
    /// than what changed where a filter is near.
    ///
    /// Zero with no frame acquired, and always by default, which is right
    /// for a target that does not keep track.
    fn buffer_age(&self) -> u32 {
        0
    }

    /// Submit the acquired frame for display.
    fn present(&mut self, ctx: &mut H::Context) -> Result<()>;

    /// Retire the frames the device has finished, without waiting for any
    /// and without acquiring one, and release what they held of the
    /// context's.
    ///
    /// A target retires a frame on its way to another, which is where it
    /// has to know. An application that has stopped drawing does not come
    /// that way, and its last frames keep what their submissions used:
    /// command buffers, layer targets, and the upload buffers a context
    /// would otherwise have kept and could give back. Call this once idle,
    /// after the device has had time to finish, and before asking the
    /// context to release what it keeps.
    ///
    /// A frame not yet finished is left as it was, for the next call or
    /// the next acquire, and how many were is what is returned: nothing
    /// more is to be had by calling again once it is zero. A frame just
    /// presented is usually not finished yet.
    ///
    /// Nothing is retired on a lost device or by a target from before a
    /// recovery, whose frames go when the target is recovered or destroyed,
    /// and zero is returned. A loss found in asking is the context's from
    /// then, as one found in drawing is.
    ///
    /// The default does nothing: a target that holds nothing of a frame
    /// after it is presented has nothing to retire.
    fn retire_finished_frames(&mut self, ctx: &mut H::Context) -> usize {
        let _ = ctx;
        0
    }

    /// Rebuild for new output geometry: the surface's size as it is seen.
    fn reconfigure(&mut self, ctx: &mut H::Context, extent: Extent2D) -> Result<()>;

    /// Release everything the target holds.
    ///
    /// Explicit rather than a `Drop` impl because releasing needs the context
    /// that allocated the images, and `Drop` cannot ask for one.
    fn destroy(self, ctx: &mut H::Context);
}

/// A target that renders into an image and never displays it.
///
/// A first-class citizen rather than a test affordance: the entire golden and
/// conformance apparatus runs on this, so it is the target most exercised and
/// the one whose behavior every other target is compared against.
pub struct OffscreenTarget<H: Hal> {
    texture: Option<H::Texture>,
    extent: Extent2D,
    format: PixelFormat,
    /// Frames presented so far, which is what a pacing-free target can honestly
    /// report about its own progress.
    presented: u64,
    acquired: bool,
    ages: BufferAges,
}

impl<H: Hal> OffscreenTarget<H>
where
    H::Context: HalContext<Hal = H>,
{
    pub fn new(ctx: &mut H::Context, extent: Extent2D, format: PixelFormat) -> Result<Self> {
        let texture = ctx.create_texture(&TextureDescriptor::offscreen(extent, format))?;
        Ok(Self {
            texture: Some(texture),
            extent,
            format,
            presented: 0,
            acquired: false,
            ages: BufferAges::default(),
        })
    }

    pub fn presented_frames(&self) -> u64 {
        self.presented
    }

    /// Read the current contents back.
    pub fn read(&mut self, ctx: &mut H::Context) -> Result<Vec<u8>> {
        let texture = self
            .texture
            .as_mut()
            .expect("an offscreen target always holds its image");
        ctx.read_texture(texture)
    }
}

impl<H: Hal> PresentTarget<H> for OffscreenTarget<H>
where
    H::Context: HalContext<Hal = H>,
{
    fn extent(&self) -> Extent2D {
        self.extent
    }

    fn format(&self) -> PixelFormat {
        self.format
    }

    fn acquire(&mut self, _ctx: &mut H::Context) -> Result<&mut H::Texture> {
        // Never blocks: there is one image and nothing displaying it, so a
        // frame slot is always free. Targets that pace are the ones that wait.
        if std::mem::replace(&mut self.acquired, true) {
            // Asked for again without presenting it, so it may have been
            // drawn into.
            self.ages.forget(0);
        }
        Ok(self
            .texture
            .as_mut()
            .expect("an offscreen target always holds its image"))
    }

    fn buffer_age(&self) -> u32 {
        match self.acquired {
            true => self.ages.age(0),
            false => 0,
        }
    }

    fn present(&mut self, _ctx: &mut H::Context) -> Result<()> {
        // Nothing to submit. Counting is what makes a frame loop over this
        // target observable, which the corpus runner relies on.
        self.presented += 1;
        self.acquired = false;
        self.ages.presented(0);
        Ok(())
    }

    fn reconfigure(&mut self, ctx: &mut H::Context, extent: Extent2D) -> Result<()> {
        if extent == self.extent {
            return Ok(());
        }
        // The new image is allocated before the old one is released, so a
        // failure leaves the target still usable at its previous size rather
        // than holding nothing.
        let replacement = ctx.create_texture(&TextureDescriptor::offscreen(extent, self.format))?;
        if let Some(old) = self.texture.replace(replacement) {
            ctx.destroy_texture(old);
        }
        self.extent = extent;
        self.acquired = false;
        self.ages.reset();
        Ok(())
    }

    fn destroy(mut self, ctx: &mut H::Context) {
        if let Some(texture) = self.texture.take() {
            ctx.destroy_texture(texture);
        }
    }
}
