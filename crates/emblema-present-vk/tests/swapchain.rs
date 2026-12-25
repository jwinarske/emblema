//! The swapchain presentation path, against a surface with no window.
//!
//! `VK_EXT_headless_surface` is what makes this a real test rather than a
//! compile check -- and on macOS, where KosmicKrisp has no headless surface, a
//! `CAMetalLayer` with no window behind it; see `test_surface`. Everything the
//! presentation target does — querying what the
//! surface allows, negotiating a format, acquiring, presenting, recreating —
//! runs exactly as it would against a window, and needs no display, no
//! compositor, and no window system library.
//!
//! What it does not exercise is what a window adds: an extent the surface
//! dictates, and a surface that goes out of date because something resized it.
//! Both are noted where the code handles them, and both are the parts a real
//! window would have to confirm.

// Reached from a helper rather than from a test body, so clippy's test-code
// exemption does not see it. A failed assumption in a test should stop the
// run; the workspace denies these because a *library* must not.
#![allow(clippy::panic)]
// `objc` 0.2's `msg_send!` tests a `cargo-clippy` feature this crate does not
// declare, and the lint lands on the call site and cannot be allowed there.
// macOS alone uses it, for the layer the tests present into.
#![cfg_attr(target_os = "macos", allow(unexpected_cfgs))]

use emblema_hal::{Batch, BlendMode, Extent2D, Material, PassDescriptor, PixelFormat, Vertex};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext, VulkanHal};
use emblema_present::PresentTarget;
use emblema_present_vk::{
    create_headless_surface, destroy_surface, FrameSerial, PresentMode, SwapchainTarget,
};

const SIZE: Extent2D = Extent2D {
    width: 64,
    height: 64,
};
const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

/// A context and a headless surface, or nothing if either is unavailable.
fn setup() -> Option<(VulkanContext, ash::vk::SurfaceKHR)> {
    // Validation on, because this is where it earns its keep. A semaphore
    // signaled and never waited on, a wait on one nothing signals, an image
    // presented in the wrong layout: none of those show in the pixels, and two
    // of them are what the synchronization here exists to arrange.
    let ctx = match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("skipping: no Vulkan device ({e})");
            return None;
        }
    };
    match test_surface(&ctx) {
        Ok(surface) => Some((ctx, surface)),
        Err(e) => {
            eprintln!("skipping: no surface to present to ({e})");
            None
        }
    }
}

/// A surface with no window behind it: headless where the instance has it.
#[cfg(not(target_os = "macos"))]
fn test_surface(ctx: &VulkanContext) -> emblema_hal::Result<ash::vk::SurfaceKHR> {
    create_headless_surface(ctx)
}

/// What a window resize does to the surface: nothing, for a headless one,
/// which leaves its size to the swapchain.
#[cfg(not(target_os = "macos"))]
fn resize_surface(_to: Extent2D) {}

/// A surface with no window behind it: on macOS, a `CAMetalLayer` of its own.
///
/// KosmicKrisp offers no headless surface, and MoltenVK, which LunarG's SDK
/// installs beside it, does -- so the instance can have the extension while
/// the device it chose cannot make a swapchain on such a surface. A layer
/// needs no window to hand out drawables, so it serves here as the headless
/// surface does elsewhere, and is the path `create_metal_surface` documents
/// besides.
///
/// Unlike a headless surface it has a size of its own, and the surface
/// dictates it as a window's does: its bounds, at a scale of one. A layer
/// left at its default bounds of nothing reports no current extent, and then
/// KosmicKrisp calls every present suboptimal against the empty bounds, so
/// every frame rebuilt the swapchain. The bounds are `SIZE` here, and
/// [`resize_surface`] is the window being resized.
///
/// The layer is never released: a few hundred bytes for each test, in a
/// process that ends when the suite does, against a release that has to be
/// ordered after every swapchain on it in every path out of every test.
#[cfg(target_os = "macos")]
fn test_surface(ctx: &VulkanContext) -> emblema_hal::Result<ash::vk::SurfaceKHR> {
    use objc::{msg_send, sel, sel_impl};

    // QuartzCore is loaded by the time a Vulkan context exists on macOS --
    // KosmicKrisp links it -- so the class is there to be found.
    let Some(class) = objc::runtime::Class::get("CAMetalLayer") else {
        return Err(emblema_hal::Error::Unsupported("CAMetalLayer"));
    };
    // SAFETY: `+new` on a class returns a retained instance or nil.
    let layer: *mut objc::runtime::Object = unsafe { msg_send![class, new] };
    let Some(layer) = std::ptr::NonNull::new(layer) else {
        return Err(emblema_hal::Error::Unsupported("a CAMetalLayer"));
    };
    LAYER.with(|cell| cell.set(Some(layer)));
    resize_surface(SIZE);
    // SAFETY: a live layer, never released, so it outlives the surface.
    unsafe { emblema_present_vk::create_metal_surface(ctx, layer.cast()) }
}

#[cfg(target_os = "macos")]
thread_local! {
    /// The layer this test's surface was made on. Each test runs on a thread
    /// of its own and makes one surface, so this is that test's.
    static LAYER: std::cell::Cell<Option<std::ptr::NonNull<objc::runtime::Object>>> =
        const { std::cell::Cell::new(None) };
}

/// What a window resize does to the surface: the layer's bounds change, and
/// the surface's current extent with them.
#[cfg(target_os = "macos")]
fn resize_surface(to: Extent2D) {
    use objc::{msg_send, sel, sel_impl};

    /// `CGRect`: an origin and a size, two doubles each.
    #[repr(C)]
    struct CgRect([f64; 4]);
    // SAFETY: four doubles, laid out as `CGRect` is.
    unsafe impl objc::Encode for CgRect {
        fn encode() -> objc::Encoding {
            // SAFETY: the encoding of `CGRect`.
            unsafe { objc::Encoding::from_str("{CGRect={CGPoint=dd}{CGSize=dd}}") }
        }
    }
    let Some(layer) = LAYER.with(std::cell::Cell::get) else {
        return;
    };
    let bounds = CgRect([0.0, 0.0, f64::from(to.width), f64::from(to.height)]);
    // SAFETY: the layer is live, never having been released, and
    // `setBounds:` takes a `CGRect` by value.
    let () = unsafe { msg_send![layer.as_ptr(), setBounds: bounds] };
}

/// Run `body` with a target, tearing everything down afterwards.
fn with_target(mode: PresentMode, body: impl FnOnce(&mut VulkanContext, &mut SwapchainTarget)) {
    let Some((mut ctx, surface)) = setup() else {
        return;
    };
    let mut target = match SwapchainTarget::new(&mut ctx, surface, SIZE, mode) {
        Ok(target) => target,
        Err(e) => {
            unsafe { destroy_surface(&ctx, surface) };
            panic!("swapchain: {e}");
        }
    };
    // Caught, so that teardown still happens when an assertion inside `body`
    // fails. Without this a failing test leaks the surface past
    // `vkDestroyInstance`, and the validation layer reports that -- so the run
    // shows a lifetime error pointing at teardown alongside the real failure,
    // and the loudest message is the one that is not the problem. That is
    // exactly how long this particular failure took to read.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        body(&mut ctx, &mut target);
    }))
    .err();
    target.destroy(&mut ctx);

    if let Some(payload) = panicked {
        // SAFETY: the swapchain built on it has just been destroyed.
        unsafe { destroy_surface(&ctx, surface) };
        std::panic::resume_unwind(payload);
    }

    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    // Before the assertion, for the reason the unwind above is caught: a
    // surface left to `vkDestroyInstance` is a second, louder report.
    // SAFETY: the swapchain built on it has just been destroyed.
    unsafe { destroy_surface(&ctx, surface) };
    assert!(errors.is_empty(), "validation errors: {errors:?}");
}

#[test]
fn a_swapchain_reports_a_usable_configuration() {
    with_target(PresentMode::Fifo, |_ctx, target| {
        // A headless surface defers its size, so this is the size asked for.
        // A swapchain silently one pixel across passes every other test here,
        // which is what this pins.
        assert_eq!(
            target.extent(),
            SIZE,
            "the swapchain ignored the size asked for"
        );
        // At least two, or the engine has nothing to display while the
        // application draws.
        assert!(
            target.image_count() >= 2,
            "a swapchain of {} image(s) cannot overlap drawing with display",
            target.image_count()
        );
        // sRGB where the surface offers it, which every ordinary one does. The
        // renderer's colors are linear and the presentation engine is told the
        // image holds sRGB, so the attachment is what encodes between them. A
        // linear format is accepted as a fallback and is a little over a third
        // too dark at mid gray, which is why it is not the preference.
        assert!(
            matches!(
                target.format(),
                PixelFormat::Bgra8UnormSrgb
                    | PixelFormat::Rgba8UnormSrgb
                    | PixelFormat::Bgra8Unorm
                    | PixelFormat::Rgba8Unorm
            ),
            "unexpected surface format {:?}",
            target.format()
        );
    });
}

#[test]
fn acquiring_and_presenting_advances_the_frame_count() {
    with_target(PresentMode::Fifo, |ctx, target| {
        assert_eq!(target.presented_frames(), 0);
        for expected in 1..=6u64 {
            target.acquire(ctx).expect("acquire");
            // Something has to be drawn, or the image is never transitioned out
            // of the undefined layout the engine handed it over in.
            let mut batch = Batch::new();
            let shade = expected as f32 / 6.0;
            batch
                .push(
                    &FULL,
                    &QUAD,
                    Material::solid([shade, 0.2, 1.0 - shade, 1.0]),
                    BlendMode::Src,
                )
                .expect("push");
            target
                .submit(ctx, &batch, PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]))
                .expect("submit");
            target.present(ctx).expect("present");
            assert_eq!(target.presented_frames(), expected);
        }
    });
}

#[test]
fn a_lost_device_refuses_the_next_frame_and_still_tears_down() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // Frames in flight at the loss: their fences and semaphores are what
        // teardown has to release, and what the validation layer, still on,
        // checks were released properly.
        for _ in 0..2 {
            target.acquire(ctx).expect("acquire");
            let mut batch = Batch::new();
            batch
                .push(
                    &FULL,
                    &QUAD,
                    Material::solid([0.2, 0.6, 0.9, 1.0]),
                    BlendMode::Src,
                )
                .expect("push");
            target
                .submit(ctx, &batch, PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]))
                .expect("submit");
            target.present(ctx).expect("present");
        }
        ctx.mark_lost();
        for attempt in 0..2 {
            assert!(
                matches!(target.acquire(ctx), Err(emblema_hal::Error::DeviceLost)),
                "acquisition {attempt} after a loss was not refused as one"
            );
        }
    });
}

#[test]
fn a_loss_while_a_frame_is_acquired_is_reported_as_one() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // Lost between acquiring and drawing: the draw is refused with the
        // loss, and so is presenting the frame it never drew and acquiring
        // the next -- rather than "not drawn" and "already in flight", which
        // a caller waiting for the loss would retry for ever.
        target.acquire(ctx).expect("acquire");
        ctx.mark_lost();
        let mut batch = Batch::new();
        batch
            .push(
                &FULL,
                &QUAD,
                Material::solid([0.2, 0.6, 0.9, 1.0]),
                BlendMode::Src,
            )
            .expect("push");
        let lost =
            |result: emblema_hal::Result<()>| matches!(result, Err(emblema_hal::Error::DeviceLost));
        assert!(lost(target.submit(
            ctx,
            &batch,
            PassDescriptor::clear([0.0, 0.0, 0.0, 1.0])
        )));
        assert!(lost(target.present(ctx)), "presenting after the loss");
        assert!(
            lost(target.acquire(ctx).map(|_| ())),
            "acquiring after the loss"
        );
    });
}

/// One frame of solid color into `target`, presented.
fn present_one(ctx: &mut VulkanContext, target: &mut SwapchainTarget) -> emblema_hal::Result<()> {
    target.acquire(ctx)?;
    present_one_acquired(ctx, target)
}

/// The same, into the frame already acquired.
fn present_one_acquired(
    ctx: &mut VulkanContext,
    target: &mut SwapchainTarget,
) -> emblema_hal::Result<()> {
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([0.2, 0.6, 0.9, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    target.submit(ctx, &batch, PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]))?;
    target.present(ctx)
}

/// A surface that matches its swapchain is never rebuilt behind the caller's
/// back.
///
/// `stale_rebuilds` counts the rebuilds the presentation engine forced. A
/// layer with no bounds forced one before every frame on KosmicKrisp (#387),
/// and Android in landscape did the same (#423); neither looked wrong, and
/// both drained the device every frame.
#[test]
fn a_matching_surface_is_never_rebuilt_by_the_engine() {
    with_target(PresentMode::Fifo, |ctx, target| {
        for _ in 0..12 {
            present_one(ctx, target).expect("present");
        }
        assert_eq!(target.presented_frames(), 12);
        assert_eq!(target.stale_rebuilds(), 0, "the engine called it stale");
    });
}

/// Drawing turned frames is asked for between frames. On a surface that is
/// not turned, which a headless one never is, it changes nothing a frame can
/// see: the two sizes are one and the transform is the identity (#524).
#[test]
fn pre_rotation_is_set_between_frames_and_changes_nothing_upright() {
    with_target(PresentMode::Fifo, |ctx, target| {
        present_one(ctx, target).expect("present");
        target
            .set_pre_rotation(ctx, true)
            .expect("set between frames");
        assert_eq!(target.extent(), target.surface_extent());
        assert_eq!(target.pre_rotation(), emblema_core::Transform2D::IDENTITY);
        present_one(ctx, target).expect("present");

        // With a frame acquired it is refused, and the frame is still the
        // caller's to draw and present: a rebuild there would drop an image
        // whose acquisition nothing waited for.
        target.acquire(ctx).expect("acquire");
        assert!(matches!(
            target.set_pre_rotation(ctx, false),
            Err(emblema_hal::Error::Unsupported(_))
        ));
        present_one_acquired(ctx, target).expect("the acquired frame");
        // Still on: asking for what it is does nothing, and off is taken.
        target.set_pre_rotation(ctx, true).expect("no change");
        target
            .set_pre_rotation(ctx, false)
            .expect("set between frames");
        for _ in 0..4 {
            present_one(ctx, target).expect("present");
        }
    });
}

/// A layer resized under the swapchain, with no `reconfigure`, is found stale
/// by the engine and rebuilt to follow it, and that rebuild is counted.
///
/// macOS only, because only a surface with a size of its own can be resized
/// under a swapchain; a headless one leaves its size to the swapchain.
#[cfg(target_os = "macos")]
#[test]
fn a_layer_resized_under_the_swapchain_is_rebuilt_to_follow_it() {
    with_target(PresentMode::Fifo, |ctx, target| {
        present_one(ctx, target).expect("present");
        assert_eq!(target.stale_rebuilds(), 0);

        let resized = Extent2D::new(SIZE.width * 2, SIZE.height / 2);
        resize_surface(resized);
        // The engine says so at the next present or the one after, and the
        // acquisition after that rebuilds. A few frames cover every order.
        for _ in 0..4 {
            present_one(ctx, target).expect("present");
        }
        assert!(
            target.stale_rebuilds() >= 1,
            "a resized layer was never rebuilt for"
        );
        assert_eq!(
            target.extent(),
            resized,
            "the swapchain did not follow the layer"
        );
    });
}

#[test]
fn a_swapchain_from_before_a_recovery_is_refused_then_made_again_on_the_surface() {
    let Some((mut ctx, surface)) = setup() else {
        return;
    };
    let mut old =
        SwapchainTarget::new(&mut ctx, surface, SIZE, PresentMode::Fifo).expect("swapchain");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Frames in flight at the loss, as there would be.
        for _ in 0..2 {
            present_one(&mut ctx, &mut old).expect("a frame before the loss");
        }
        ctx.mark_lost();
        ctx.recover().expect("recovered");
        // The context is not lost, but the swapchain is the old device's.
        let lost =
            |result: emblema_hal::Result<()>| matches!(result, Err(emblema_hal::Error::DeviceLost));
        // Refused at acquisition, before the old device's swapchain is asked
        // for anything; and the frame's other steps, each on its own.
        assert!(
            lost(old.acquire(&mut ctx).map(|_| ())),
            "acquiring from the old swapchain was not refused"
        );
        assert!(
            lost(old.submit(
                &mut ctx,
                &Batch::new(),
                PassDescriptor::clear([0.0, 0.0, 0.0, 1.0])
            )),
            "drawing was not refused"
        );
        assert!(lost(old.present(&mut ctx)), "presenting was not refused");
        assert!(
            lost(old.reconfigure(&mut ctx, SIZE)),
            "rebuilding on the old surface binding was not refused"
        );
    }));
    // Torn down through the device that made it, which the context keeps
    // until then and releases after.
    old.destroy(&mut ctx);
    if let Err(payload) = outcome {
        unsafe { destroy_surface(&ctx, surface) };
        std::panic::resume_unwind(payload);
    }
    assert_eq!(
        ctx.retired_devices(),
        0,
        "the old device outlived its swapchain"
    );

    // The surface survived: a swapchain made again on it presents.
    let mut again = SwapchainTarget::new(&mut ctx, surface, SIZE, PresentMode::Fifo)
        .expect("a swapchain on the recovered device");
    let presented = present_one(&mut ctx, &mut again);
    again.destroy(&mut ctx);
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    // SAFETY: both swapchains built on it have been destroyed.
    unsafe { destroy_surface(&ctx, surface) };
    presented.expect("a frame on the recovered device");
    assert!(errors.is_empty(), "validation errors: {errors:?}");
}

#[test]
fn the_images_are_cycled_rather_than_reused_immediately() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // A swapchain that handed back the same image every time would let a
        // frame be drawn into an image the engine is still displaying. Reading
        // the pointer rather than an index because that is what the caller
        // actually renders into.
        //
        // Which image an acquisition returns is not specified. The engine may
        // hand back any image it is not still reading from, so an
        // implementation that finishes presenting immediately is free to
        // return the same one every time, and Mesa's headless surface on the
        // CI runner does exactly that with five images available. What keeps a
        // frame from being drawn into an image still on screen is the
        // semaphore acquisition waits on, not the index it comes back with.
        //
        // So this is worth checking where it holds -- it would catch a target
        // that ignored the acquired index and always rendered into the first
        // image -- and is not a failure where it does not.
        if target.image_count() < 2 {
            eprintln!(
                "skipping: this surface offers {} image, so nothing cycles",
                target.image_count()
            );
            return;
        }
        let mut seen: Vec<*const u8> = Vec::new();
        for _ in 0..target.image_count() {
            let image = target.acquire(ctx).expect("acquire");
            seen.push(image as *const _ as *const u8);
            let mut batch = Batch::new();
            batch
                .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
                .expect("push");
            target
                .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
                .expect("submit");
            target.present(ctx).expect("present");
        }
        seen.sort_unstable();
        let distinct = {
            seen.dedup();
            seen.len()
        };
        if distinct == 1 {
            eprintln!(
                "skipping: this engine returned the same image for all {} \
                 acquisitions, which it is allowed to do",
                target.image_count()
            );
            return;
        }
        assert!(
            distinct > 1,
            "all {} acquisitions from a {}-image swapchain returned the same image, \
             so nothing is double buffered",
            target.image_count(),
            target.image_count()
        );
    });
}

#[test]
fn presenting_without_acquiring_is_refused() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // An unbalanced pair means a frame index nobody holds, and presenting
        // one would display whatever that image last contained.
        assert!(target.present(ctx).is_err(), "present without acquire");
    });
}

#[test]
fn acquiring_twice_without_presenting_is_refused() {
    with_target(PresentMode::Fifo, |ctx, target| {
        let _ = target.acquire(ctx).expect("first acquire");
        assert!(
            target.acquire(ctx).is_err(),
            "two frames were acquired at once"
        );
    });
}

#[test]
fn reconfiguring_rebuilds_at_the_new_size() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // A headless surface defers its size to the swapchain, which is what
        // lets this ask for one. A windowed surface dictates instead, and the
        // request is ignored — the reason the extent is read back afterwards
        // rather than assumed.
        let before = target.extent();
        let wanted = Extent2D::new(before.width * 2, before.height / 2);
        // And where the surface dictates, the window is resized first, which
        // is what a caller reconfiguring after a resize event has done.
        resize_surface(wanted);
        target.reconfigure(ctx, wanted).expect("reconfigure");
        assert_ne!(target.extent(), before, "the swapchain did not change size");

        // And it still works afterwards: the old images are gone and the new
        // ones have to be usable, which is the part a rebuild gets wrong.
        let after = target.extent();
        let image = target.acquire(ctx).expect("acquire after reconfigure");
        assert_eq!(image.extent(), after);
        let _ = image;
        let mut batch = Batch::new();
        batch
            .push(
                &FULL,
                &QUAD,
                Material::solid([0.0, 1.0, 0.0, 1.0]),
                BlendMode::Src,
            )
            .expect("push");
        target
            .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        target.present(ctx).expect("present");
    });
}

#[test]
fn a_presented_frame_holds_what_was_drawn_into_it() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // Presenting is not observable without a display, so this checks the
        // half that is: the image handed out is a real render target, and what
        // is drawn into it is there afterwards. Without this the tests above
        // would pass on a target that handed back an image nothing reached.
        let _ = target.acquire(ctx).expect("acquire");
        let mut batch = Batch::new();
        batch
            .push(
                &FULL,
                &QUAD,
                Material::solid([0.25, 0.5, 0.75, 1.0]),
                BlendMode::Src,
            )
            .expect("push");
        target
            .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");

        let image = target.acquired_image().expect("acquired image");
        let extent = image.extent();
        let format = image.format();
        let pixels = ctx.read_texture(image).expect("readback");
        let middle = ((extent.height / 2 * extent.width + extent.width / 2) * 4) as usize;
        let got = [
            pixels[middle],
            pixels[middle + 1],
            pixels[middle + 2],
            pixels[middle + 3],
        ];
        // What the surface should hold, derived from what was drawn rather than
        // written down: an sRGB attachment encodes on write, so the byte is the
        // linear value put through the transfer function, and a linear one
        // stores it as it was. Stating it as a constant would have been a
        // second place to make the same mistake the format choice made.
        let encode = |linear: f32| {
            let encoded = if target.format().is_srgb() {
                if linear <= 0.003_130_8 {
                    linear * 12.92
                } else {
                    1.055 * linear.powf(1.0 / 2.4) - 0.055
                }
            } else {
                linear
            };
            (encoded * 255.0).round() as u8
        };
        let rgba = [encode(0.25), encode(0.5), encode(0.75), 255];
        let bgra = [encode(0.75), encode(0.5), encode(0.25), 255];
        let near = |want: [u8; 4]| {
            got.iter()
                .zip(&want)
                .all(|(a, b)| (*a as i32 - *b as i32).abs() <= 1)
        };
        assert!(
            near(rgba) || near(bgra),
            "a presented image came back {got:?} in {format:?}"
        );

        target.present(ctx).expect("present");
    });
}

#[test]
fn a_mailbox_request_falls_back_rather_than_failing() {
    // Mailbox is optional, and a surface without it should still give a working
    // swapchain: it is a latency preference, not a correctness requirement.
    with_target(PresentMode::Mailbox, |ctx, target| {
        target.acquire(ctx).expect("acquire");
        let mut batch = Batch::new();
        batch
            .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("push");
        target
            .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        target.present(ctx).expect("present");
        assert_eq!(target.presented_frames(), 1);
    });
}

#[test]
fn nothing_blocks_until_the_frames_in_flight_are_exhausted() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // Acquiring and drawing are ordered by semaphores, so the first frames
        // do not block at all. A wait appears only once a slot has to be
        // reused, which is what bounds how far ahead of the display the
        // renderer runs — the mechanism working rather than a defect.
        assert_eq!(target.throttle_waits(), 0);
        for _ in 0..2 {
            target.acquire(ctx).expect("acquire");
            let mut batch = Batch::new();
            batch
                .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
                .expect("push");
            target
                .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
                .expect("submit");
            target.present(ctx).expect("present");
        }
        assert_eq!(
            target.throttle_waits(),
            0,
            "a frame blocked before any slot needed reusing"
        );

        // The third frame reuses the first slot, and only then is there
        // anything to wait for.
        target.acquire(ctx).expect("acquire");
        let mut batch = Batch::new();
        batch
            .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("push");
        target
            .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        target.present(ctx).expect("present");
        assert_eq!(
            target.throttle_waits(),
            1,
            "reusing a frame slot did not wait for the frame that held it"
        );
    });
}

#[test]
fn a_swapchain_image_carries_texture_coordinates_like_any_other_target() {
    // Not about the swapchain as such: it checks that an image the presentation
    // engine allocated behaves as a render target in every respect, including
    // the parts a wrapper around somebody else's image is most likely to get
    // wrong. A target that only worked for solid fills would pass everything
    // above.
    with_target(PresentMode::Fifo, |ctx, target| {
        let _ = target.acquire(ctx).expect("acquire");
        let mut batch = Batch::new();
        let vertices: Vec<Vertex> = FULL.iter().map(|p| Vertex::at(*p)).collect();
        batch
            .push_mesh(
                &vertices,
                &QUAD,
                Material::LinearGradient {
                    axis: [1.0 - -1.0, 0.0 - 0.0],
                    // Clip space measured from the gradient's start, which sits
                    // at the left edge -- so the mapping is a translation and
                    // the start no longer travels beside it.
                    to_local: [
                        1.0, 0.0, 0.0, 0.0, //
                        0.0, 1.0, 0.0, 0.0, //
                        1.0, 0.0, 1.0, 0.0,
                    ],
                    stops: vec![
                        emblema_hal::Stop::new([1.0, 0.0, 0.0, 1.0], 0.0),
                        emblema_hal::Stop::new([0.0, 0.0, 1.0, 1.0], 1.0),
                    ],
                    tile: Default::default(),
                    ramp: None,
                },
                emblema_hal::ColorFilter::None,
                BlendMode::Src,
                None,
                emblema_hal::ClipState::UNCLIPPED,
            )
            .expect("push");
        target
            .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");

        let image = target.acquired_image().expect("acquired image");
        let extent = image.extent();
        let pixels = ctx.read_texture(image).expect("readback");
        let at = |x: u32| ((extent.height / 2 * extent.width + x) * 4) as usize;
        let left = pixels[at(2)];
        let right = pixels[at(extent.width - 3)];
        assert_ne!(
            left, right,
            "a gradient rendered flat into a swapchain image"
        );
        target.present(ctx).expect("present");
    });
}

#[test]
fn presenting_a_frame_drawn_the_generic_way_is_refused() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // Drawing through the backend-agnostic submission leaves acquisition's
        // semaphore signaled and never waited on, and presentation about to
        // wait on one nothing signaled. That hangs rather than looking wrong,
        // so it is refused instead.
        let image = target.acquire(ctx).expect("acquire");
        let mut batch = Batch::new();
        batch
            .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
            .expect("push");
        ctx.submit_batch(image, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        assert!(
            target.present(ctx).is_err(),
            "a frame drawn without the target's own submit was presented"
        );
        // The validation layer sees the same misuse this test commits on
        // purpose -- the image written with acquisition's semaphore never
        // waited on -- and the 1.4.363 layer says so, by this name. That one
        // report is this test's own doing and is set aside; anything else is
        // still an error for `with_target` to find.
        let errors: Vec<_> = ctx
            .validation_messages()
            .into_iter()
            .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
            .collect();
        assert!(
            errors
                .iter()
                .all(|m| m.id == "UNASSIGNED-non-acquired-swapchain-image-used"),
            "validation errors: {errors:?}"
        );
        ctx.acknowledge_validation();

        // And the frame is still recoverable: drawing it properly presents.
        target
            .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
            .expect("submit");
        target.present(ctx).expect("present");
    });
}

#[test]
fn a_frame_with_layers_can_be_presented() {
    with_target(PresentMode::Fifo, |ctx, target| {
        // Until `submit_recording` existed this was impossible rather than
        // merely untested: the swapchain took a batch, a recording with layers
        // is several passes, and the synchronized submission could not sample
        // anything -- so the pass that composites a layer had no way to reach a
        // presentable image. A frame with layers could be rendered offscreen
        // and never displayed.
        //
        // What is checked is that presenting agrees with rendering offscreen.
        // The layers have to be composited, in the right place, into the image
        // the swapchain handed out; comparing against the offscreen path is
        // what says so, and it is the same comparison the frame-loop test makes
        // for a flat scene.
        use emblema_core::{Canvas, Color, Layer, Paint, Rect, Vec2};

        let extent = target.extent();
        let scene = || {
            let mut canvas = Canvas::new(extent);
            canvas.clear(Color::linear(0.05, 0.05, 0.1, 1.0));
            canvas.save_layer_bounds(
                Layer::opacity(0.6),
                Rect::new(
                    8.0,
                    8.0,
                    extent.width as f32 - 8.0,
                    extent.height as f32 - 8.0,
                ),
            );
            for (dx, color) in [(-12.0, [0.9, 0.3, 0.2, 1.0]), (12.0, [0.2, 0.8, 0.9, 1.0])] {
                canvas
                    .draw_circle(
                        Vec2::new(extent.width as f32 / 2.0 + dx, extent.height as f32 / 2.0),
                        (extent.width.min(extent.height) as f32) / 4.0,
                        &Paint::fill(Color::linear(color[0], color[1], color[2], color[3]))
                            .with_anti_alias(false),
                    )
                    .expect("circle");
            }
            canvas.restore();
            canvas.finish()
        };
        let recording = scene();
        assert!(
            recording.passes.len() > 1,
            "the scene has no layer, so this proves nothing"
        );

        // Offscreen first, as the reference -- into the format the swapchain
        // chose rather than a fixed one. The question here is whether
        // presenting changes what was drawn, and rendering the reference into a
        // linear target while the surface is sRGB would answer a different one:
        // the two would differ by the transfer function everywhere, which is
        // the encoding working rather than presentation failing.
        let mut reference = ctx
            .create_texture(&emblema_hal::TextureDescriptor::offscreen(
                target.extent(),
                target.format(),
            ))
            .expect("reference target");
        emblema_core::execute::<VulkanHal>(ctx, &mut reference, &recording, &[])
            .expect("offscreen");
        let expected = ctx.read_texture(&mut reference).expect("read reference");
        ctx.destroy_texture(reference);

        let _ = target.acquire(ctx).expect("acquire");
        target
            .submit_recording(ctx, &recording, &[])
            .expect("submit recording");

        let image = target.acquired_image().expect("acquired image");
        let presented = ctx.read_texture(image).expect("readback");
        target.present(ctx).expect("present");

        // A swapchain surface may be BGRA where the offscreen target is RGBA,
        // so the comparison is per pixel against both orderings rather than a
        // memcmp that would fail on channel order alone.
        assert_eq!(presented.len(), expected.len());
        let mut worst = 0u8;
        for (got, want) in presented.chunks_exact(4).zip(expected.chunks_exact(4)) {
            let direct = (0..4).map(|i| got[i].abs_diff(want[i])).max().unwrap();
            let swapped = [want[2], want[1], want[0], want[3]];
            let reversed = (0..4).map(|i| got[i].abs_diff(swapped[i])).max().unwrap();
            worst = worst.max(direct.min(reversed));
        }
        assert!(
            worst <= 1,
            "a presented layered frame differs from the offscreen render by {worst}"
        );
        // And it drew something, so the agreement is not between two clears.
        assert!(
            expected.iter().any(|&b| b > 48),
            "the scene rendered nothing"
        );
    });
}

/// Each extension asked for before a function of it is called.
///
/// Found on an i.MX 8M Plus, whose VeriSilicon driver offers no headless
/// surface: the instance was made without it, `create_headless_surface` called
/// it anyway, and the stub `ash` leaves in its place panicked inside a
/// function that cannot unwind. The process aborted, where the documentation
/// promised `Unsupported`. Every Mesa driver offers the extension, so nothing
/// here had met an instance without it.
///
/// Forgetting the extension on an instance that has it is the same question
/// asked of a machine that has every driver this suite runs on. A null
/// surface is passed where one is needed: each is refused before it is read.
#[test]
fn a_surface_function_the_instance_was_made_without_is_refused_not_called() {
    let Some((mut ctx, surface)) = setup() else {
        return;
    };
    unsafe { destroy_surface(&ctx, surface) };

    ctx.forget_instance_extension_for_test("VK_EXT_headless_surface");
    assert!(matches!(
        create_headless_surface(&ctx),
        Err(emblema_hal::Error::Unsupported(_))
    ));

    ctx.forget_instance_extension_for_test("VK_KHR_surface");
    assert!(matches!(
        SwapchainTarget::new(
            &mut ctx,
            ash::vk::SurfaceKHR::null(),
            SIZE,
            PresentMode::Fifo
        ),
        Err(emblema_hal::Error::Unsupported(_))
    ));
    // Nothing to destroy, and nothing called to destroy it with.
    unsafe { destroy_surface(&ctx, ash::vk::SurfaceKHR::null()) };

    let errors = ctx.validation_messages();
    assert!(errors.is_empty(), "validation: {errors:?}");
}

/// Draw into an acquired frame, without presenting it.
fn submit_one(ctx: &mut VulkanContext, target: &mut SwapchainTarget) -> emblema_hal::Result<()> {
    let mut batch = Batch::new();
    batch
        .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
        .expect("push");
    target.submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
}

#[test]
fn each_frame_has_a_serial_and_finishes() {
    with_target(PresentMode::Fifo, |ctx, target| {
        assert_eq!(target.last_serial(), FrameSerial::NONE);
        assert_eq!(
            target.completed_serial(ctx).expect("none"),
            FrameSerial::NONE
        );
        target
            .wait_for_serial(ctx, FrameSerial::NONE)
            .expect("nothing to wait for");

        let mut done = FrameSerial::NONE;
        for frame in 1..=6 {
            target.acquire(ctx).expect("acquire");
            assert_eq!(target.last_serial().get(), frame - 1, "acquiring gave one");
            submit_one(ctx, target).expect("submit");
            assert_eq!(target.last_serial().get(), frame);
            // Two slots, so the frame two before has been waited for; and never
            // back, nor past what was submitted.
            let now = target.completed_serial(ctx).expect("completed");
            assert!(now >= done && now <= target.last_serial());
            assert!(now.get() + 2 >= frame, "{now:?} at frame {frame}");
            done = now;
            target.present(ctx).expect("present");
            assert_eq!(target.last_serial().get(), frame, "presenting gave one");
        }

        let last = target.last_serial();
        assert!(matches!(
            target.wait_for_serial(ctx, FrameSerial::new(last.get() + 1)),
            Err(emblema_hal::Error::Unsupported(_))
        ));
        target.wait_for_serial(ctx, last).expect("wait");
        assert_eq!(target.completed_serial(ctx).expect("completed"), last);
    });
}

/// A frame whose window changed under it is drawn all the same, and what it
/// read is free once it has been.
#[test]
fn serials_go_on_through_a_rebuild_and_count_a_frame_never_presented() {
    with_target(PresentMode::Fifo, |ctx, target| {
        present_one(ctx, target).expect("frame");
        target.acquire(ctx).expect("acquire");
        submit_one(ctx, target).expect("submit");
        let unseen = target.last_serial();
        assert_eq!(unseen.get(), 2);
        let to = Extent2D::new(96, 48);
        resize_surface(to);
        target.reconfigure(ctx, to).expect("reconfigure");
        assert_eq!(target.last_serial(), unseen, "a rebuild moved the serial");
        assert_eq!(target.completed_serial(ctx).expect("completed"), unseen);

        present_one(ctx, target).expect("frame");
        assert_eq!(target.last_serial().get(), 3);
        target
            .wait_for_serial(ctx, target.last_serial())
            .expect("wait");
    });
}

#[test]
fn a_frame_is_drawn_once_and_a_refused_drawing_has_no_serial() {
    with_target(PresentMode::Fifo, |ctx, target| {
        assert!(submit_one(ctx, target).is_err(), "nothing was acquired");
        assert_eq!(target.last_serial(), FrameSerial::NONE);

        target.acquire(ctx).expect("acquire");
        submit_one(ctx, target).expect("submit");
        assert!(matches!(
            submit_one(ctx, target),
            Err(emblema_hal::Error::Unsupported(_))
        ));
        // Nor are its layers drawn for nothing.
        let mut canvas = emblema_core::Canvas::new(target.extent());
        canvas.save_layer(emblema_core::Layer::opacity(0.5));
        canvas
            .draw_rect(
                emblema_core::Rect::new(0.0, 0.0, 32.0, 32.0),
                &emblema_core::Paint::fill(emblema_core::Color::linear(1.0, 0.0, 0.0, 1.0)),
            )
            .expect("rect");
        canvas.restore();
        let recording = canvas.finish();
        assert!(recording.passes.len() > 1, "no layer, so no proof");
        let before = ctx.submissions();
        assert!(target.submit_recording(ctx, &recording, &[]).is_err());
        assert_eq!(ctx.submissions(), before, "a refused frame was drawn");
        assert_eq!(target.last_serial().get(), 1);
        target.present(ctx).expect("the first drawing is presented");
    });
}

/// What the serial promises: an image a frame with layers samples can be
/// destroyed once the serial is reached. Validation is what would object.
#[test]
fn what_a_frame_sampled_is_free_once_its_serial_is_reached() {
    use emblema_core::{Canvas, Color, Layer, Paint, Rect};
    with_target(PresentMode::Fifo, |ctx, target| {
        let mut waiting = Vec::new();
        for _ in 0..5 {
            let size = Extent2D::new(8, 8);
            let mut image = ctx
                .create_texture(&emblema_hal::TextureDescriptor::sampled(
                    size,
                    PixelFormat::Rgba8Unorm,
                ))
                .expect("image");
            ctx.write_texture(&mut image, &[200; 8 * 8 * 4])
                .expect("write");
            let extent = target.extent();
            let all = Rect::new(0.0, 0.0, extent.width as f32, extent.height as f32);
            let mut canvas = Canvas::new(extent);
            canvas.clear(Color::linear(0.0, 0.0, 0.0, 1.0));
            canvas.save_layer(Layer::opacity(0.5));
            canvas
                .draw_rect(all, &Paint::image(0, all))
                .expect("the image");
            canvas.restore();
            let recording = canvas.finish();

            target.acquire(ctx).expect("acquire");
            target
                .submit_recording(ctx, &recording, &[&image])
                .expect("submit");
            waiting.push((target.last_serial(), image));
            target.present(ctx).expect("present");

            let done = target.completed_serial(ctx).expect("completed");
            while waiting.first().is_some_and(|(serial, _)| *serial <= done) {
                ctx.destroy_texture(waiting.remove(0).1);
            }
            assert!(waiting.len() <= 2, "{} frames behind", waiting.len());
        }
        target
            .wait_for_serial(ctx, target.last_serial())
            .expect("wait");
        for (_, image) in waiting {
            ctx.destroy_texture(image);
        }
    });
}

#[test]
fn a_lost_device_is_what_the_serials_report() {
    let Some((mut ctx, surface)) = setup() else {
        return;
    };
    let mut target =
        SwapchainTarget::new(&mut ctx, surface, SIZE, PresentMode::Fifo).expect("swapchain");
    present_one(&mut ctx, &mut target).expect("frame");
    let last = target.last_serial();
    let lost = |target: &SwapchainTarget, ctx: &VulkanContext| {
        matches!(
            target.completed_serial(ctx),
            Err(emblema_hal::Error::DeviceLost)
        ) && matches!(
            target.wait_for_serial(ctx, last),
            Err(emblema_hal::Error::DeviceLost)
        )
    };
    ctx.mark_lost();
    assert!(lost(&target, &ctx), "lost");
    // Recovered, the context has another device and these fences are not its.
    ctx.recover().expect("recover");
    assert!(lost(&target, &ctx), "recovered");
    assert!(!ctx.is_lost(), "asking marked the new device lost");
    target.destroy(&mut ctx);
    // SAFETY: the swapchain built on it has just been destroyed.
    unsafe { destroy_surface(&ctx, surface) };
}

/// Asking does not wait, and does not count a frame still being drawn.
///
/// A frame heavy enough is still drawing when it is asked about. How heavy
/// that is depends on the GPU, so it grows until one is: were the question to
/// wait, or to count every frame submitted, none ever would be.
#[test]
fn asking_about_a_frame_still_drawing_does_not_wait_for_it() {
    with_target(PresentMode::Fifo, |ctx, target| {
        let size = Extent2D::new(1024, 1024);
        resize_surface(size);
        target.reconfigure(ctx, size).expect("reconfigure");
        let mut layers = 8;
        loop {
            target.acquire(ctx).expect("acquire");
            let mut batch = Batch::new();
            for _ in 0..layers {
                batch
                    .push(
                        &FULL,
                        &QUAD,
                        Material::solid([0.1, 0.1, 0.1, 0.1]),
                        BlendMode::SrcOver,
                    )
                    .expect("push");
            }
            target
                .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
                .expect("submit");
            let last = target.last_serial();
            let seen = target.completed_serial(ctx).expect("completed");
            target.present(ctx).expect("present");
            target.wait_for_serial(ctx, last).expect("wait");
            assert_eq!(target.completed_serial(ctx).expect("completed"), last);
            if seen < last {
                assert_eq!(seen.get(), last.get() - 1, "the frame before was done");
                break;
            }
            layers *= 2;
            assert!(layers <= 1024, "no frame was ever seen still drawing");
        }
    });
}

/// A frame asked for without waiting is the frame `acquire` gives, and is
/// drawn and presented the same; asking never counts as a throttle wait
/// (#520).
#[test]
fn a_frame_is_asked_for_without_waiting() {
    with_target(PresentMode::Fifo, |ctx, target| {
        let mut given = 0;
        let started = std::time::Instant::now();
        while given < 8 {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "only {given} frames were given in a minute"
            );
            if target.try_acquire(ctx).expect("asked").is_none() {
                // Not yet: nothing is acquired, and asking again is allowed.
                assert!(target.acquired_image().is_err());
                std::thread::yield_now();
                continue;
            }
            // Acquired, as by `acquire`: a second is refused either way.
            assert!(target.try_acquire(ctx).is_err());
            assert!(target.acquire(ctx).is_err());
            present_one_acquired(ctx, target).expect("drawn and presented");
            given += 1;
        }
        assert_eq!(target.presented_frames(), 8);
        assert_eq!(target.throttle_waits(), 0, "asking was counted as a wait");
    });
}

/// A slot whose last frame is still being drawn is "not yet", and nothing
/// waits for it. How heavy a frame has to be depends on the GPU, so it grows
/// until one is still drawing two frames on. On lavapipe none ever is, a
/// present there having waited for the drawing, and all this checks is that
/// asking is not counted as a wait.
#[test]
fn a_slot_still_being_drawn_into_is_not_waited_for() {
    with_target(PresentMode::Fifo, |ctx, target| {
        let size = Extent2D::new(1024, 1024);
        resize_surface(size);
        target.reconfigure(ctx, size).expect("reconfigure");
        let mut layers = 8;
        loop {
            // A heavy frame, then light ones until the heavy one's slot
            // comes round again.
            target.acquire(ctx).expect("acquire");
            let mut batch = Batch::new();
            for _ in 0..layers {
                batch
                    .push(
                        &FULL,
                        &QUAD,
                        Material::solid([0.1, 0.1, 0.1, 0.1]),
                        BlendMode::SrcOver,
                    )
                    .expect("push");
            }
            target
                .submit(ctx, &batch, PassDescriptor::clear([0.0; 4]))
                .expect("submit");
            let heavy = target.last_serial();
            target.present(ctx).expect("present");
            present_one(ctx, target).expect("a light frame");
            let waits = target.throttle_waits();
            let asked = std::time::Instant::now();
            let ready = target.try_acquire(ctx).expect("asked").is_some();
            let took = asked.elapsed();
            let drawing = target.completed_serial(ctx).expect("completed") < heavy;
            assert_eq!(
                target.throttle_waits(),
                waits,
                "asking was counted as a wait"
            );
            if !ready {
                // Nothing acquired, and the frame is there once it can be.
                assert!(target.acquired_image().is_err());
                target.wait_for_serial(ctx, heavy).expect("wait");
                let started = std::time::Instant::now();
                while target.try_acquire(ctx).expect("asked").is_none() {
                    assert!(started.elapsed() < std::time::Duration::from_secs(60));
                    std::thread::yield_now();
                }
            } else {
                assert!(
                    !drawing,
                    "a slot was given while its frame was still drawing ({took:?})"
                );
            }
            present_one_acquired(ctx, target).expect("the frame asked for");
            if !ready {
                break;
            }
            layers *= 2;
            if layers > 1024 {
                eprintln!("skipping: no frame was still drawing two frames on");
                break;
            }
        }
    });
}

/// A blank screen is a frame: its background is shown, and it has a serial.
#[test]
fn a_frame_that_draws_nothing_shows_its_background() {
    use emblema_core::{Canvas, Color, Layer, Paint, Rect};
    with_target(PresentMode::Fifo, |ctx, target| {
        let extent = target.extent();
        // Alone, after layers that nothing composites, and multisampled.
        for (frame, layer, samples) in [(1, false, 1), (2, true, 1), (3, false, 4)] {
            if !ctx.capabilities().sample_counts.supports(samples) {
                continue;
            }
            let mut canvas = Canvas::new(extent);
            canvas.clear(Color::linear(1.0, 0.0, 1.0, 1.0));
            let mut recording = canvas.finish();
            if layer {
                let mut with_layer = Canvas::new(extent);
                with_layer.clear(Color::linear(1.0, 0.0, 1.0, 1.0));
                with_layer.save_layer(Layer::opacity(0.5));
                with_layer
                    .draw_rect(
                        Rect::new(0.0, 0.0, 8.0, 8.0),
                        &Paint::fill(Color::linear(0.0, 1.0, 0.0, 1.0)),
                    )
                    .expect("rect");
                with_layer.restore();
                recording = with_layer.finish();
                let root = recording.passes.last_mut().expect("a root");
                root.batch.clear();
            }
            // Set here: a canvas asks for no samples where nothing needs them.
            let root = recording.passes.last_mut().expect("a root");
            root.descriptor.samples = samples;
            assert!(recording.root().batch.is_empty(), "something is drawn");
            assert_eq!(recording.passes.len() > 1, layer);

            target.acquire(ctx).expect("acquire");
            target
                .submit_recording(ctx, &recording, &[])
                .expect("a frame that draws nothing");
            assert_eq!(target.last_serial().get(), frame);
            let image = target.acquired_image().expect("acquired");
            let pixels = ctx.read_texture(image).expect("readback");
            // Magenta, so the order of red and blue does not matter.
            assert!(
                pixels.chunks_exact(4).all(|p| p == [255, 0, 255, 255]),
                "the background is not there: {:?}",
                &pixels[..4]
            );
            target.present(ctx).expect("present");
        }
    });
}

/// A canvas nobody cleared keeps what the image held, so its layout is changed
/// by a barrier of its own, which has to wait for the acquisition. Validation,
/// in `with_target`, is what sees one that does not.
#[test]
fn a_frame_without_a_background_waits_for_its_image() {
    use emblema_core::{Canvas, Color, Paint, Rect};
    with_target(PresentMode::Fifo, |ctx, target| {
        for draws in [false, true, false, true, false, true] {
            let mut canvas = Canvas::new(target.extent());
            if draws {
                canvas
                    .draw_rect(
                        Rect::new(0.0, 0.0, 8.0, 8.0),
                        // One sample: a multisampled pass has to clear.
                        &Paint::fill(Color::linear(0.0, 1.0, 0.0, 1.0)).with_anti_alias(false),
                    )
                    .expect("rect");
            }
            let recording = canvas.finish();
            assert!(recording.root().descriptor.clear.is_none());
            target.acquire(ctx).expect("acquire");
            target
                .submit_recording(ctx, &recording, &[])
                .expect("submit");
            target.present(ctx).expect("present");
        }
    });
}

/// Images uploaded before a frame is acquired go with that frame, though
/// acquiring it lets an earlier frame's layers go.
#[test]
fn an_upload_before_a_frame_with_layers_goes_with_it() {
    use emblema_core::{Canvas, Color, Layer, Paint, Rect};
    with_target(PresentMode::Fifo, |ctx, target| {
        let extent = target.extent();
        let all = Rect::new(0.0, 0.0, extent.width as f32, extent.height as f32);
        let mut canvas = Canvas::new(extent);
        canvas.clear(Color::linear(0.0, 0.0, 0.0, 1.0));
        canvas.save_layer(Layer::opacity(0.5));
        canvas.draw_rect(all, &Paint::image(0, all)).expect("image");
        canvas.restore();
        let recording = canvas.finish();
        assert!(recording.passes.len() > 1, "no layer, so no proof");

        let mut image = ctx
            .create_texture(&emblema_hal::TextureDescriptor::sampled(
                Extent2D::new(8, 8),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("image");
        for frame in 0..6 {
            let before = ctx.submissions();
            ctx.record_write_texture(&mut image, &[40 * frame; 8 * 8 * 4])
                .expect("write");
            target.acquire(ctx).expect("acquire");
            target
                .submit_recording(ctx, &recording, &[&image])
                .expect("submit");
            target.present(ctx).expect("present");
            // The first makes things of the context's own, and waits.
            if frame > 0 {
                assert_eq!(ctx.submissions() - before, 1, "frame {frame}");
            }
        }
        target
            .wait_for_serial(ctx, target.last_serial())
            .expect("wait");
        ctx.destroy_texture(image);
    });
}

/// An application that has stopped drawing can have its last frames retired
/// without acquiring another, and then has their upload buffers to give
/// back. Until then they stay with the frames' fences, and a context asked to
/// release what it keeps has nothing (#566).
#[test]
fn finished_frames_are_retired_without_acquiring_another() {
    with_target(PresentMode::Fifo, |ctx, target| {
        const BYTES: u64 = 256 * 256 * 4;
        // A frame first: a context's first pass makes what it draws an
        // unset image with, and waits for everything recorded to do it.
        present_one(ctx, target).expect("a first frame");
        target
            .wait_for_serial(ctx, target.last_serial())
            .expect("finished");
        assert_eq!(target.retire_finished_frames(ctx), 0);
        ctx.release_upload_buffers();
        let mut texture = ctx
            .create_texture(&emblema_hal::TextureDescriptor::offscreen(
                Extent2D::new(256, 256),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        // An upload the frame's own submission carries, as an image first
        // shown in a frame is.
        ctx.record_write_texture(&mut texture, &vec![0x55; BYTES as usize])
            .expect("write");
        present_one(ctx, target).expect("frame");
        let serial = target.last_serial();
        target.wait_for_serial(ctx, serial).expect("finished");

        // Finished, and still the frame's: nothing is kept, so nothing can
        // be given back.
        assert_eq!(ctx.kept_upload_bytes(), 0);
        ctx.release_upload_buffers();
        let held = ctx.memory_used().host;
        assert!(held >= BYTES, "{held}");

        assert_eq!(target.retire_finished_frames(ctx), 0);
        let kept = ctx.kept_upload_bytes();
        assert!(kept >= BYTES, "{kept}");
        ctx.release_upload_buffers();
        assert_eq!(ctx.kept_upload_bytes(), 0);
        // No less than what was kept: a driver may round a buffer up.
        assert!(ctx.memory_used().host <= held - kept);

        // Nothing left to retire, and the frame loop goes on as before.
        assert_eq!(target.retire_finished_frames(ctx), 0);
        assert_eq!(target.completed_serial(ctx).expect("completed"), serial);
        for _ in 0..3 {
            present_one(ctx, target).expect("a frame after");
        }
        // Between a frame's drawing and its presenting is allowed too.
        target.acquire(ctx).expect("acquire");
        submit_one(ctx, target).expect("submit");
        target
            .wait_for_serial(ctx, target.last_serial())
            .expect("finished");
        assert_eq!(target.retire_finished_frames(ctx), 0);
        target.present(ctx).expect("present");
        // And on a lost device nothing is retired, nor said to be left.
        present_one(ctx, target).expect("a last frame");
        ctx.mark_lost();
        assert_eq!(target.retire_finished_frames(ctx), 0);
        ctx.destroy_texture(texture);
    });
}

/// What a frame loop that repaints only what changed does with one frame:
/// the whole picture where the image's age is not known, and otherwise one
/// square, in a layer, over what the image holds.
///
/// `shown` is every picture presented so far. The one this frame should
/// come to is returned: what the image held, by its age, with the square.
fn repaint(shown: &[Vec<u8>], age: u32, extent: Extent2D) -> (emblema_core::Recording, Vec<u8>) {
    use emblema_core::{BlendMode, Canvas, Color, Layer, Paint, Rect};
    let n = shown.len();
    // Each frame's square is in another place and of another gray, so a
    // picture is not mistaken for that of a neighboring frame.
    let level = 40 + 9 * (n % 20) as u8;
    let (column, row) = (n % 4, n / 4 % 4);
    let square = Rect::new(
        (column * 16) as f32,
        (row * 16) as f32,
        (column * 16 + 16) as f32,
        (row * 16 + 16) as f32,
    );
    let gray = f32::from(level) / 255.0;
    let mut canvas = Canvas::new(extent);
    let mut picture = match age {
        0 => {
            canvas.clear(Color::srgb(0.0, 0.0, 0.0, 1.0));
            [0, 0, 0, 255].repeat((extent.width * extent.height) as usize)
        }
        _ => shown[n - age as usize].clone(),
    };
    canvas.save_layer_bounds(Layer::opacity(1.0).with_blend(BlendMode::Src), square);
    canvas
        .draw_rect(square, &Paint::fill(Color::srgb(gray, gray, gray, 1.0)))
        .expect("a rect");
    canvas.restore();
    for y in row * 16..row * 16 + 16 {
        for x in column * 16..column * 16 + 16 {
            let at = (y * extent.width as usize + x) * 4;
            picture[at..at + 3].fill(level);
        }
    }
    (canvas.finish(), picture)
}

/// How many pixels of `got` are not `want`'s, give or take rounding.
fn apart(got: &[u8], want: &[u8]) -> usize {
    got.chunks_exact(4)
        .zip(want.chunks_exact(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 1))
        .count()
}

/// A frame drawn over what its image holds is the frame the image's age says
/// it holds, with what was drawn. Off, no age is claimed at all.
#[test]
fn an_image_holds_the_frame_its_age_names() {
    with_target(PresentMode::Fifo, |ctx, target| {
        assert_eq!(target.buffer_age(), 0, "no frame is acquired");
        for _ in 0..6 {
            target.acquire(ctx).expect("acquire");
            assert_eq!(target.buffer_age(), 0, "not asked to keep contents");
            present_one_acquired(ctx, target).expect("present");
        }

        target
            .set_keep_contents(ctx, true)
            .expect("set between frames");
        // The rebuild made new images, so what was shown before is not in
        // them.
        let mut shown = Vec::new();
        let mut partial = 0;
        for _ in 0..16 {
            target.acquire(ctx).expect("acquire");
            let age = target.buffer_age();
            assert!(
                age as usize <= shown.len(),
                "an age of {age} after {} frames",
                shown.len()
            );
            partial += usize::from(age > 0);
            let (recording, want) = repaint(&shown, age, target.extent());
            target
                .submit_recording(ctx, &recording, &[])
                .expect("submit");
            assert_eq!(target.buffer_age(), 0, "drawn and not presented");
            let image = target.acquired_image().expect("acquired");
            let got = ctx.read_texture(image).expect("readback");
            assert_eq!(
                apart(&got, &want),
                0,
                "frame {}, over an image of age {age}",
                shown.len()
            );
            target.present(ctx).expect("present");
            assert_eq!(target.buffer_age(), 0, "no frame is acquired");
            shown.push(want);
        }
        assert!(partial >= 8, "only {partial} of 16 frames had an age");
    });
}

/// Images made again hold nothing, whoever had them made again, and the
/// setting is refused with a frame acquired and stays on through a rebuild.
#[test]
fn no_age_is_claimed_across_a_rebuild() {
    with_target(PresentMode::Fifo, |ctx, target| {
        target.set_keep_contents(ctx, true).expect("set");
        let aged = |ctx: &mut VulkanContext, target: &mut SwapchainTarget| {
            // Until an image comes round again.
            for _ in 0..12 {
                target.acquire(ctx).expect("acquire");
                let age = target.buffer_age();
                present_one_acquired(ctx, target).expect("present");
                if age > 0 {
                    return true;
                }
            }
            false
        };
        assert!(aged(ctx, target), "no image came round");

        for rebuild in 0..2 {
            match rebuild {
                0 => target.reconfigure(ctx, SIZE).expect("reconfigure"),
                _ => target.set_pre_rotation(ctx, true).expect("pre-rotation"),
            }
            target.acquire(ctx).expect("acquire");
            assert_eq!(target.buffer_age(), 0, "after rebuild {rebuild}");
            assert!(matches!(
                target.set_keep_contents(ctx, false),
                Err(emblema_hal::Error::Unsupported(_))
            ));
            present_one_acquired(ctx, target).expect("the acquired frame");
            assert!(aged(ctx, target), "no image came round again");
        }

        target.set_keep_contents(ctx, false).expect("off");
        assert!(!aged(ctx, target), "an age with the setting off");
    });
}
