//! Present a frame to an Android window, through the `emblema` facade alone.
//!
//! A NativeActivity: Android loads `libmain.so` and calls [`android_main`] on a
//! thread of its own, and `android-activity` turns the activity's callbacks
//! into events. The context is made once and lives for the whole activity.
//! The window does not: Android takes it away when the activity stops and
//! hands over a new one when it starts again, so the surface and the swapchain
//! built on it come and go with the window while the context and everything
//! it holds stay.
//!
//! What it draws is a still interface sized to the window -- a gradient
//! header, cards over blurred shadows, circles and clipped progress bars --
//! redrawn whenever Android says the window needs it.
//!
//! Logs go to logcat under the tag `emblema`.

#![cfg(target_os = "android")]

use std::time::Duration;

use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
use emblema::present::PresentTarget;
use emblema::vulkan::{DevicePreference, VulkanContext};
use emblema::wsi::{PresentMode, SwapchainTarget};
use emblema::{
    Canvas, Color, Extent2D, GradientStop, Layer, Paint, Recording, Rect, Transform2D, Vec2,
};
use ndk::native_window::NativeWindow;
use raw_window_handle::{AndroidDisplayHandle, HasWindowHandle, RawDisplayHandle};

/// What exists only while Android has given the activity a window.
///
/// Held in the order it is torn down: the swapchain, then the surface it was
/// built on, then the window the surface names. The window is held so that it
/// outlives the surface; dropping it releases the reference this took.
struct Stage {
    target: SwapchainTarget,
    surface: ash::vk::SurfaceKHR,
    window: NativeWindow,
}

impl Stage {
    fn new(ctx: &mut VulkanContext, window: NativeWindow) -> emblema::Result<Self> {
        let handle = window
            .window_handle()
            .map_err(|_| emblema::Error::Unsupported("a window handle for this ANativeWindow"))?;
        // SAFETY: the handle names `window`, which this stage holds for as
        // long as the surface exists, and the surface is destroyed in
        // `destroy`, after the swapchain built on it.
        let surface = unsafe {
            emblema::wsi::create_window_surface(
                ctx,
                RawDisplayHandle::Android(AndroidDisplayHandle::new()),
                handle.as_raw(),
            )
        }?;
        let extent = window_extent(&window);
        let made =
            SwapchainTarget::new(ctx, surface, extent, PresentMode::Fifo).and_then(|mut target| {
                match target.set_pre_rotation(ctx, true) {
                    Ok(()) => Ok(target),
                    Err(e) => {
                        target.destroy(ctx);
                        Err(e)
                    }
                }
            });
        match made {
            Ok(target) => Ok(Self {
                target,
                surface,
                window,
            }),
            Err(e) => {
                // SAFETY: no swapchain was built on it.
                unsafe { emblema::wsi::destroy_surface(ctx, surface) };
                Err(e)
            }
        }
    }

    fn destroy(self, ctx: &mut VulkanContext) {
        let Self {
            target,
            surface,
            window,
        } = self;
        target.destroy(ctx);
        // SAFETY: the swapchain built on it has just been destroyed.
        unsafe { emblema::wsi::destroy_surface(ctx, surface) };
        drop(window);
    }

    /// Draw the frame at the swapchain's size and present it.
    fn draw(&mut self, ctx: &mut VulkanContext) -> emblema::Result<()> {
        // The window's size first: a resize arrives as an event, and asking
        // the window itself is what keeps a missed one from leaving the
        // swapchain the old size.
        let wanted = window_extent(&self.window);
        if wanted != self.target.surface_extent() {
            self.target.reconfigure(ctx, wanted)?;
        }
        // Acquired before the frame is recorded: an acquisition rebuilds
        // the swapchain when the display has turned, and the image's size
        // and the turn the frame is drawn with are the rebuilt one's. A
        // recording that fails then leaves an image acquired, which the
        // caller answers as it does any failed frame, with a new stage.
        self.target.acquire(ctx)?;
        let recording = compose(
            self.target.extent(),
            self.target.surface_extent(),
            self.target.pre_rotation(),
        )?;
        self.target.submit_recording(ctx, &recording, &[])?;
        self.target.present(ctx)
    }
}

/// A stage on the activity's window, if it has one and a swapchain can be
/// built on it.
fn make_stage(app: &AndroidApp, ctx: &mut VulkanContext) -> Option<Stage> {
    // No window is not an error: between TerminateWindow and the next
    // InitWindow there is none, and the frame waits for it.
    let window = app.native_window()?;
    match Stage::new(ctx, window) {
        Ok(made) => {
            log::info!(
                "window {}x{}, drawn into {}x{}, {:?}",
                made.target.surface_extent().width,
                made.target.surface_extent().height,
                made.target.extent().width,
                made.target.extent().height,
                made.target.format()
            );
            Some(made)
        }
        Err(e) => {
            log::error!("no swapchain for the window: {e}");
            None
        }
    }
}

fn window_extent(window: &NativeWindow) -> Extent2D {
    // Never zero: a swapchain cannot be, and a window being laid out can
    // report it for a moment.
    Extent2D::new(
        u32::try_from(window.width()).unwrap_or(0).max(1),
        u32::try_from(window.height()).unwrap_or(0).max(1),
    )
}

/// Called by `android-activity` on the activity's own thread.
#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("emblema"),
    );

    let mut ctx = match VulkanContext::new(DevicePreference::Auto) {
        Ok(ctx) => ctx,
        Err(e) => {
            log::error!("no Vulkan context: {e}");
            return;
        }
    };
    log::info!("Vulkan on {}", ctx.capabilities().device_name);

    let mut stage: Option<Stage> = None;
    let mut frames = 0u64;
    let mut quit = false;
    // Kept until a frame is presented, so one that failed is drawn again.
    let mut redraw = false;
    while !quit {
        // A timeout, not a wait for ever: a frame that failed is tried again
        // within the second, without waiting for an event to ask.
        app.poll_events(Some(Duration::from_secs(1)), |event| match event {
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                if let Some(old) = stage.take() {
                    old.destroy(&mut ctx);
                }
                // Made below, where a frame is wanted and there is no stage,
                // so a window that cannot take a swapchain yet is tried
                // again as a failed frame is.
                redraw = true;
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                // The window is about to go. The swapchain and surface go
                // with it; the context stays for the next one.
                if let Some(old) = stage.take() {
                    old.destroy(&mut ctx);
                    log::info!("window gone after {frames} frames; context kept");
                }
            }
            PollEvent::Main(
                MainEvent::WindowResized { .. }
                | MainEvent::RedrawNeeded { .. }
                | MainEvent::ContentRectChanged { .. }
                | MainEvent::ConfigChanged { .. }
                | MainEvent::Resume { .. },
            ) => redraw = true,
            PollEvent::Main(MainEvent::InputAvailable) => {
                // Read and declined, so the system's input dispatch is not
                // left waiting on an activity that never answers.
                if let Ok(mut inputs) = app.input_events_iter() {
                    while inputs.next(|_| InputStatus::Unhandled) {}
                }
            }
            PollEvent::Main(MainEvent::Destroy) => quit = true,
            _ => {}
        });

        if redraw && stage.is_none() {
            stage = make_stage(&app, &mut ctx);
        }
        if let (true, Some(current)) = (redraw, stage.as_mut()) {
            match current.draw(&mut ctx) {
                Ok(()) => {
                    redraw = false;
                    frames += 1;
                    if frames == 1 {
                        log::info!("first frame presented");
                    }
                }
                Err(e) => {
                    // A failure can leave an image acquired, and a swapchain
                    // gives no way back from that but presenting it. So the
                    // stage is made again on the window there is now, and
                    // the frame is tried on that, at the top of the next pass,
                    // within the second. A lost device fails the same way
                    // every second: this app does not recover the context,
                    // which `VulkanContext::recover` would.
                    log::warn!("frame not presented, remaking the swapchain: {e}");
                    if let Some(old) = stage.take() {
                        old.destroy(&mut ctx);
                    }
                }
            }
        }
    }

    if let Some(old) = stage.take() {
        old.destroy(&mut ctx);
    }
    log::info!("activity destroyed after {frames} frames");
}

/// The frame: an interface laid out in the window's own coordinates, `window`,
/// and drawn into an image of `image` through `turn`.
///
/// On a display turned from the way its panel lies, the image is the
/// panel's way round and the frame is drawn turned to match, so the
/// compositor shows it as it is and does not turn each frame itself
/// (`SwapchainTarget::set_pre_rotation`). Upright, the two sizes are one
/// and the turn is the identity.
fn compose(image: Extent2D, window: Extent2D, turn: Transform2D) -> emblema::Result<Recording> {
    let (w, h) = (window.width as f32, window.height as f32);
    // Laid out on a 512 x 556 design -- the header and three cards -- scaled
    // to fit the window in both directions, so the whole picture is on screen
    // in either orientation. The header spans the window; the cards stand in a
    // column centered across it.
    let s = (w / 512.0).min(h / 556.0);
    let column = (w - 512.0 * s) / 2.0;
    let mut canvas = Canvas::new(image);
    canvas.clear(Color::srgb(0.93, 0.94, 0.96, 1.0));
    // Ahead of everything drawn.
    canvas.concat(turn);

    let header = Rect::new(0.0, 0.0, w, 140.0 * s);
    canvas.draw_rect(
        header,
        &Paint::linear_gradient(
            Vec2::new(0.0, 0.0),
            Vec2::new(w, header.bottom),
            vec![
                GradientStop::new(Color::srgb(0.18, 0.22, 0.55, 1.0), 0.0),
                GradientStop::new(Color::srgb(0.55, 0.20, 0.45, 1.0), 1.0),
            ],
        ),
    )?;

    let colors = [
        Color::srgb(0.95, 0.55, 0.25, 1.0),
        Color::srgb(0.30, 0.75, 0.60, 1.0),
        Color::srgb(0.35, 0.55, 0.95, 1.0),
    ];
    let fractions = [0.7f32, 0.35, 0.9];
    for (index, (color, fraction)) in colors.into_iter().zip(fractions).enumerate() {
        let top = header.bottom + (32.0 + 128.0 * index as f32) * s;
        let card = Rect::new(column + 32.0 * s, top, column + 480.0 * s, top + 96.0 * s);
        let shadow = Rect::new(
            card.left,
            card.top + 8.0 * s,
            card.right,
            card.bottom + 8.0 * s,
        );

        // A drop shadow: the card's shape in black, in a blurred layer whose
        // blur reaches past the bounds it was given.
        canvas.save_layer_bounds(Layer::opacity(0.30).with_blur(9.0 * s), shadow);
        canvas.draw_rrect(
            shadow,
            18.0 * s,
            &Paint::fill(Color::srgb(0.0, 0.0, 0.0, 1.0)),
        )?;
        canvas.restore();
        canvas.draw_rrect(
            card,
            18.0 * s,
            &Paint::fill(Color::srgb(1.0, 1.0, 1.0, 1.0)),
        )?;

        canvas.draw_circle(
            Vec2::new(card.left + 48.0 * s, card.top + 48.0 * s),
            26.0 * s,
            &Paint::fill(color),
        )?;

        let track = Rect::new(
            card.left + 92.0 * s,
            card.top + 60.0 * s,
            card.right - 24.0 * s,
            card.top + 72.0 * s,
        );
        canvas.draw_rrect(
            track,
            6.0 * s,
            &Paint::fill(Color::srgb(0.89, 0.90, 0.93, 1.0)),
        )?;
        canvas.save();
        canvas.clip_path(&track.to_rounded_path(6.0 * s))?;
        canvas.draw_rect(
            Rect::new(
                track.left,
                track.top,
                track.left + track.width() * fraction,
                track.bottom,
            ),
            &Paint::linear_gradient(
                Vec2::new(track.left, 0.0),
                Vec2::new(track.right, 0.0),
                vec![
                    GradientStop::new(Color::srgb(0.35, 0.65, 1.0, 1.0), 0.0),
                    GradientStop::new(color, 1.0),
                ],
            ),
        )?;
        canvas.restore();

        // Two lines standing in for text, which would need a glyph atlas this
        // app has no reason to carry.
        for (row, length) in [(20.0f32, 0.55f32), (40.0, 0.35)] {
            let line = Rect::new(
                card.left + 92.0 * s,
                card.top + row * s,
                card.left + 92.0 * s + (card.width() - 116.0 * s) * length,
                card.top + (row + 10.0) * s,
            );
            canvas.draw_rrect(
                line,
                5.0 * s,
                &Paint::fill(Color::srgb(0.80, 0.82, 0.86, 1.0)),
            )?;
        }
    }
    Ok(canvas.finish())
}
