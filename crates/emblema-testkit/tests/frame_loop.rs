//! A generated scene renders the same after other frames have run.
//!
//! Every device test in this workspace but one renders a scene into a fresh
//! context, which is the single arrangement in which state a previous frame
//! left behind cannot be seen. A frame loop is the opposite: one context
//! renders scene after scene, and whatever one frame leaves set is what the
//! next inherits.
//!
//! `cross_backend.rs`'s `a_scene_renders_the_same_after_an_unrelated_frame`
//! asserts this, and its comment records the failure that put it there: a clip
//! left the scissor enabled, and the multisample resolve -- a blit, and blits
//! are scissored -- copied only the part of the frame the previous draw could
//! touch. Its subject and its pollutants are both corpus scenes, filtered to
//! the ones whose names begin `clip-` or `layer-`, so what it covers is the
//! state the corpus happens to set.
//!
//! This generates both sides. The subject is rendered, then one to three other
//! scenes, then the subject again, and the two renders must be identical to the
//! byte. Nothing about that is a tolerance question: it is the same scene, the
//! same device, the same driver, so a difference is state -- or it is a
//! driver that draws the scene differently from one moment to the next with
//! nothing between, which `radeonsi` does and [`fresh_contexts_draw`]
//! tells apart.
//!
//! # Both backends, and why GLES is the one to watch
//!
//! Vulkan records state into a command buffer per pass. GLES sets it on a
//! global context and the next draw inherits whatever was not reset -- scissor,
//! blend equation, the bound framebuffer, the advanced-blend barrier. So the
//! generator leans on the things that get *enabled*: clips, layers,
//! multisampling, and the blend modes that reach the extension path.
//!
//! # What it catches, measured
//!
//! Removing *both* of the GLES backend's scissor resets -- the one at a pass's
//! start and the one before the resolve blit -- fails this in 16,128 pixels.
//! Removing either alone does not, and that is the tree being doubly defended
//! rather than this being weak: either reset on its own leaves the scissor off
//! by the time the next frame draws.
//!
//! **What it cannot catch is a frame that corrupts itself.** The resolve guard's
//! own comment describes the historical bug as the resolve copying only the part
//! of the frame the last draw could touch -- and that happens *within* one
//! render, so both of this test's renders carry it identically and the
//! comparison cancels. That defect belongs to `cross_backend.rs` and the
//! goldens, which compare against something other than the same scene on the
//! same device. Here the subject is compared with itself, so what is left is
//! exactly state carried *between* frames, which is the thing no other test
//! here varies.

use emblema_core::MaskBlurStyle;
use emblema_hal::{BlendMode, Hal, HalContext};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};
use emblema_testkit::scene::Fill;
use emblema_testkit::{render_scene, Item, LayerSpec, Node, Scene, Shape};
use proptest::prelude::*;
use std::time::Duration;

fn color() -> impl Strategy<Value = [f32; 4]> {
    (
        0.0f32..1.0,
        0.0f32..1.0,
        0.0f32..1.0,
        prop_oneof![
            3 => Just(1.0f32),
            1 => 0.2f32..0.95,
        ],
    )
        .prop_map(|(r, g, b, a)| [r, g, b, a])
}

/// Integer coordinates, for the reason `cross_backend_generated.rs` measures:
/// a shape's edge between pixels is where two rasterizers are free to differ.
///
/// Here it matters less -- both renders are on the same device -- but a subject
/// whose own edges are unstable would make a failure two questions instead of
/// one.
fn rect() -> impl Strategy<Value = ([f32; 2], [f32; 2])> {
    (2u32..40, 2u32..40, 16u32..60, 16u32..60)
        .prop_map(|(x, y, w, h)| ([x as f32, y as f32], [(x + w) as f32, (y + h) as f32]))
}

/// Blends that reach different machinery: fixed function, and the advanced
/// modes that GLES serves through an extension with a barrier before each draw.
fn blend() -> impl Strategy<Value = BlendMode> {
    prop_oneof![
        3 => Just(BlendMode::SrcOver),
        1 => Just(BlendMode::Src),
        1 => Just(BlendMode::Multiply),
        1 => Just(BlendMode::Overlay),
        1 => Just(BlendMode::Difference),
    ]
}

/// A draw that may carry a clip, a clip-out, a mask blur or a stroke.
///
/// Weighted toward clips because that is the state whose leak is on record.
fn draw() -> impl Strategy<Value = Node> {
    (
        rect(),
        color(),
        blend(),
        prop::option::of(rect()),
        prop::option::of(rect()),
        prop_oneof![4 => Just(0.0f32), 1 => 1.0f32..6.0],
        prop_oneof![
            Just(MaskBlurStyle::Normal),
            Just(MaskBlurStyle::Solid),
            Just(MaskBlurStyle::Outer),
        ],
    )
        .prop_map(
            |((min, max), color, blend, clip, clip_out, mask_blur, style)| {
                let mut item =
                    Item::filled(Shape::Rect { min, max }, Fill::Solid(color)).with_blend(blend);
                if let Some((lo, hi)) = clip {
                    item = item.with_clip([lo[0], lo[1], hi[0], hi[1]]);
                }
                if let Some((lo, hi)) = clip_out {
                    item = item.with_clip_out([lo[0], lo[1], hi[0], hi[1]]);
                }
                if mask_blur > 0.0 {
                    item = item.with_mask_blur(mask_blur).with_mask_blur_style(style);
                }
                Node::Draw(Box::new(item))
            },
        )
}

/// A group, which is a pass of its own and a framebuffer the backend has to
/// bind and unbind.
fn layer() -> impl Strategy<Value = Node> {
    (
        prop::collection::vec(draw(), 1..3),
        0.3f32..1.0,
        blend(),
        prop_oneof![3 => Just(0.0f32), 1 => 1.0f32..5.0],
    )
        .prop_map(|(children, alpha, blend, blur)| Node::Layer {
            layer: Box::new(LayerSpec::opacity(alpha).with_blend(blend).with_blur(blur)),
            bounds: None,
            transform: emblema_testkit::Transform::default(),
            children,
        })
}

fn node() -> impl Strategy<Value = Node> {
    prop_oneof![3 => draw(), 1 => layer()]
}

fn scene(name: &'static str) -> impl Strategy<Value = Scene> {
    (
        prop::collection::vec(node(), 1..4),
        prop_oneof![2 => Just(1u32), 1 => Just(4u32)],
    )
        .prop_map(move |(items, samples)| Scene::tree(name, items).with_samples(samples))
}

/// Render the subject, then the others, wait, then the subject again.
///
/// Returns the two renders of the subject, or `None` if the device declined
/// it -- which is an answer, and the same one both times.
fn renders<H: Hal>(
    ctx: &mut H::Context,
    subject: &Scene,
    others: &[Scene],
    wait: Duration,
) -> Option<(Vec<u8>, Vec<u8>)>
where
    H::Context: HalContext<Hal = H>,
{
    if !subject.supported_by(ctx.capabilities()) {
        return None;
    }
    let first = render_scene::<H>(ctx, subject).ok()?;
    for other in others {
        if other.supported_by(ctx.capabilities()) {
            // A refusal is fine: what matters is that it ran and left whatever
            // it left.
            let _ = render_scene::<H>(ctx, other);
        }
    }
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
    let again = render_scene::<H>(ctx, subject).ok()?;
    Some((first.pixels, again.pixels))
}

/// How long the property waits before the subject's second render: nothing,
/// or `FRAME_LOOP_WAIT_MS`.
///
/// Where a driver changes how it draws the subject a few milliseconds after
/// first drawing it, how long the other frames take decides whether the
/// second render is before the change or after, and a quick case passes by
/// being quick. `FRAME_LOOP_WAIT_MS=60` puts every case after it, so a wide
/// run meets each scene that changes and not only the ones that lose a race.
/// The property alone reads it; the pinned tests keep their own timing.
fn wait() -> Duration {
    Duration::from_millis(
        std::env::var("FRAME_LOOP_WAIT_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .unwrap_or(0),
    )
}

/// The worst per-channel difference between two renders.
fn worst_difference(first: &[u8], again: &[u8]) -> i32 {
    first
        .iter()
        .zip(again.iter())
        .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
        .max()
        .unwrap_or(0)
}

/// The worst per-channel difference between the subject's two renders, with
/// the others between; `None` if the device declined it.
fn repeat<H: Hal>(ctx: &mut H::Context, subject: &Scene, others: &[Scene]) -> Option<i32>
where
    H::Context: HalContext<Hal = H>,
{
    renders::<H>(ctx, subject, others, Duration::ZERO)
        .map(|(first, again)| worst_difference(&first, &again))
}

/// Whether contexts that have drawn nothing else draw the subject as
/// `again`, to the byte: three of them, one after another, and every one.
///
/// What tells a driver that changes its mind from state a frame left. Asked
/// only once the subject has differed from itself across other frames. A new
/// context is made, renders the subject once, and is dropped, three times
/// over; if each of those renders is `again`, no frame before it was needed
/// to get there, since there was none.
///
/// **Why this and not a predicate naming the scenes.** There were two. On
/// `radeonsi` the subject's second render can differ from its first by a
/// level at a few pixels, and the first reading (#180) was that multisampled
/// frames in between left something behind, so the scenes were named by what
/// both sides held. #422 was a case that reading let through, and taking it
/// apart with a wait in place of the other frames
/// (`examples/ablate-the-late-variant.rs`) showed the subject does it alone,
/// given ten or fifteen milliseconds: the other frames had only been
/// supplying the time. `AMD_DEBUG=nooptvariant` and
/// `radeonsi_inline_uniforms=false` each clear it and `llvmpipe` never shows
/// it, which reads as the inline-uniforms variant `docs/on-a-board.md`
/// records, compiled on another thread and used once it is ready.
///
/// A second predicate, naming the subject alone, did no better. Which scenes
/// differ is rounding at particular pixels and not a kind of scene: a review
/// of that predicate found the flip with no layer, with the blur on one draw
/// and the blend on another, and with `Multiply` and with `Difference` where
/// the predicate asked for `Overlay`, at about the rate of the scenes it did
/// name. So nothing is predicted here. A difference is looked at when there
/// is one.
///
/// **Why every one of three, and no trying again.** Two earlier forms of
/// this were shown to excuse state, each by a review with the GLES
/// backend's scissor resets removed. Rendering the subject over and over in
/// one new context is a frame loop of its own, and a subject that leaves
/// state for its own next frame arrives at the leaked render there. One
/// render per new context, retried for a second until one matched, excused
/// eleven differences of 75 to 255 levels in 486: where a frame leaves part
/// of its target unwritten, what a new context reads there is memory the
/// driver recycles, and new contexts' first renders were seen alternating
/// between the two images. Sixty tries find the one that matches. So there
/// is no retry, and one disagreement is a failure: all eleven would have
/// failed this.
///
/// **It rests on something measured and not promised:** while the context
/// that drew `again` is alive, a new context on `radeonsi` draws the later
/// way at once, and goes on doing so. The caller's context must therefore
/// still be alive, and it is. Where a driver did not behave so, this would
/// not excuse and the property would fail, which is the safe way to be
/// wrong.
///
/// **What it does not excuse and should:** a scene with two programs whose
/// variants land at different times has three renders, and if `again` is the
/// middle one a new context has already passed it. Built by hand, that fails
/// every time; the generator would need two such draws in one scene, at
/// something like one case in a million.
///
/// On a thread of its own, because a context is current per thread and
/// making these would leave the caller's not current on its own. A context
/// that cannot be made, a render that fails and a panic on that thread are
/// all "no".
fn fresh_contexts_draw(subject: &Scene, again: &[u8]) -> bool {
    let every = || {
        (0..3).all(|_| {
            let Ok(mut fresh) = GlesValidated::new(DisplayTarget::Surfaceless) else {
                return false;
            };
            render_scene::<GlesHal>(&mut fresh, subject).is_ok_and(|image| image.pixels == again)
        })
    };
    std::thread::scope(|scope| scope.spawn(every).join().unwrap_or(false))
}

/// Whether a scene reaches `a_blurred_advanced_blend_layer_is_unstable_on_gles`.
///
/// Conservative: multisampled, with a mask blur anywhere and an advanced blend
/// anywhere. The reduced case needs both inside one layer and this does not
/// check that, so a few stable scenes are left out too -- which costs coverage
/// and cannot hide a defect, where the other direction could.
fn reaches_the_gles_instability(scene: &Scene) -> bool {
    fn has_mask_blur(node: &Node) -> bool {
        match node {
            Node::Draw(item) => item.mask_blur > 0.0,
            Node::Layer { children, .. } => children.iter().any(has_mask_blur),
            _ => false,
        }
    }
    fn has_advanced_blend(node: &Node) -> bool {
        match node {
            Node::Draw(item) => item.blend.is_advanced(),
            Node::Layer {
                layer, children, ..
            } => layer.blend.is_advanced() || children.iter().any(has_advanced_blend),
            _ => false,
        }
    }
    scene.samples > 1
        && scene.items.iter().any(has_mask_blur)
        && scene.items.iter().any(has_advanced_blend)
}

/// How many cases the property runs: 48, or `FRAME_LOOP_CASES`.
///
/// With `FRAME_LOOP_WAIT_MS`, for running it wide by hand: 4,000 cases at
/// 60 ms is seventeen minutes.
fn cases() -> u32 {
    std::env::var("FRAME_LOOP_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(48)
}

/// The Vulkan context the frame loop runs on: the software device, and the
/// default one where there is none.
///
/// The comparison is a device against itself, so any device will do; the
/// software one is preferred because it is what CI has. A Mac has no
/// software Vulkan and no GLES, and with the software device alone both
/// tests here ran nothing there -- the control below said so, as it is meant
/// to.
fn vulkan() -> Option<Validated> {
    Validated::new(DevicePreference::Software)
        .or_else(|_| Validated::new(DevicePreference::Auto))
        .ok()
}

proptest! {
    // Each case is up to five renders on each of two backends, and three
    // contexts more where GLES differs.
    #![proptest_config(ProptestConfig { cases: cases(), ..ProptestConfig::default() })]

    /// The same scene, rendered twice in one context with other frames between,
    /// gives the same bytes on either backend.
    #[test]
    fn a_generated_scene_survives_other_frames(
        subject in scene("subject"),
        others in prop::collection::vec(scene("other"), 1..4),
    ) {
        if let Some(mut vulkan) = vulkan() {
            if let Some(worst) = repeat::<VulkanHal>(&mut vulkan, &subject, &others) {
                // Exact. This backend is stable against itself for every scene
                // this generates.
                prop_assert_eq!(
                    worst, 0,
                    "vulkan: the subject rendered differently after {} other frame(s), \
                     by {} levels",
                    others.len(), worst
                );
            }
        }
        // GLES, except where the scene reaches the instability this file
        // records. Skipped rather than tolerated: the first version of this
        // allowed three levels, which was one reduced case's size, and the
        // generator found five. A bound raised until the suite passes is a
        // bound fitted to the defect, which is the trade `image.rs` refuses in
        // its own words -- so the combination is named and left out, and
        // everything else stays exact.
        if !reaches_the_gles_instability(&subject) {
            if let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) {
                let drawn = renders::<GlesHal>(&mut gles, &subject, &others, wait());
                if let Some((first, again)) = drawn {
                    // Exact as well, unless contexts that have drawn nothing
                    // draw the subject as it came out the second time: then
                    // no frame did it, and there is nothing to hold one to.
                    // `gles` is still alive here, which the check needs.
                    prop_assert!(
                        first == again || fresh_contexts_draw(&subject, &again),
                        "gles: the subject rendered differently after {} other frame(s), \
                         by {} levels, and three new contexts do not all draw it that way",
                        others.len(), worst_difference(&first, &again)
                    );
                }
            }
        }
    }
}

/// The comparison is not vacuous: a context does render these scenes.
///
/// Beside the property because every arm of that one is conditional -- no
/// device, an unsupported scene and a refused render all return without
/// asserting, which is correct and is also how it could go quiet.
#[test]
fn the_frame_loop_actually_renders() {
    let subject = Scene::tree(
        "subject",
        vec![Node::Draw(Box::new(
            Item::filled(
                Shape::Rect {
                    min: [8.0, 8.0],
                    max: [72.0, 56.0],
                },
                Fill::Solid([0.2, 0.5, 0.9, 1.0]),
            )
            .with_clip([16.0, 16.0, 64.0, 48.0]),
        ))],
    )
    .with_samples(4);
    let other = Scene::tree(
        "other",
        vec![Node::Draw(Box::new(
            Item::filled(
                Shape::Rect {
                    min: [0.0, 0.0],
                    max: [32.0, 32.0],
                },
                Fill::Solid([1.0, 0.0, 0.0, 1.0]),
            )
            .with_clip([0.0, 0.0, 16.0, 16.0]),
        ))],
    );

    let mut ran = 0usize;
    if let Some(mut vulkan) = vulkan() {
        let worst = repeat::<VulkanHal>(&mut vulkan, &subject, std::slice::from_ref(&other))
            .expect("vulkan renders a clipped rectangle");
        assert_eq!(worst, 0, "vulkan left state behind");
        ran += 1;
    }
    if let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) {
        let worst = repeat::<GlesHal>(&mut gles, &subject, std::slice::from_ref(&other))
            .expect("gles renders a clipped rectangle");
        assert_eq!(worst, 0, "gles left state behind");
        ran += 1;
    }
    assert!(
        ran > 0,
        "no backend was available, so the property above asserted nothing either"
    );
}

/// A GLES instability, reduced and bounded.
///
/// Found by the property above at 512 cases, where it read as a state leak and
/// is not one. What it is, measured: this scene's output depends on what was
/// rendered into the same context before it. A fresh context and a context whose
/// last frame was a full-target white rectangle both give one answer; a context
/// whose last frame was *this same scene* gives another, three levels apart over
/// about a hundred pixels of the blur's halo.
///
/// Three is this reduced case's size, not the defect's. The property above found
/// five on a scene it generated, which is why that one skips the combination
/// rather than allowing a number: a bound raised until the suite passes is
/// fitted to the defect.
///
/// Every ingredient is required -- remove any one and the difference is zero:
/// the layer's advanced blend, the child's advanced blend, the mask blur, four
/// samples, and the second child under the blurred one. The layer records as a
/// 26x22 pass that the frame then samples, and the differing pixels lie exactly
/// in that region.
///
/// **It is one GLES driver, not the GLES path.** That sentence used to say the
/// path, and it was concluded by comparing against software *Vulkan*: that
/// device reports the same `advanced_blend` capability, renders the same scene
/// and is stable, and both GLES renders sit within `Scene::tolerance()` of the
/// Vulkan one, which is why no cross-backend comparison has ever shown this.
/// Comparing against software *GLES* is the thing nobody had done. Measured
/// 2026-10-07: three levels on `radeonsi`, **zero on `llvmpipe`** -- the same
/// backend code, the same scene, the same call sequence. So whatever this is,
/// the sequence this renderer issues is not sufficient to produce it.
///
/// Four drivers now, three of them vendor stacks on real hardware, and
/// `radeonsi` is the only one: zero levels on `llvmpipe`, on the i.MX8MP's
/// Vivante GC7000UL and on the SA8155P's Adreno 640. The two boards were
/// unreachable until `DisplayTarget::Gbm` existed -- neither has the Mesa
/// surfaceless *platform* the backend used to demand, though both have the
/// surfaceless *context* extension and `libgbm`. V3D on a Raspberry Pi 5 was
/// recorded then as the one real absence, with no `advanced_blend` at all.
/// On 2026-12-07 V3D's GLES offered the extension on the Pi 4 and the Pi 5,
/// and this test failed there at 255 levels on the Pi 4 and passed on the
/// Pi 5. The backend now declines the extension on V3D, because compositing
/// through it rendered wrong there (#426), so the test skips. Whether the 2026-10-07
/// reading was wrong or an older Mesa is not established.
/// `docs/on-a-board.md` has the table.
///
/// No mechanism is written down here. The shape points at something reading
/// texels nothing wrote this frame, and the dependence on the previous frame's
/// *size* points at an allocation being reused -- but `docs/architecture.md`'s
/// own rule is that a mechanism is not recorded until it predicts measurements
/// taken before it existed, and this one does not yet. What is recorded is the
/// reproduction and the bound.
///
/// **One candidate is ruled out**, so the next person does not spend the hour
/// again: it is not this backend's offscreen texture storage. `tex_storage_2d`
/// leaves that uninitialized, which fits the shape exactly -- and zeroing it at
/// creation with a `tex_sub_image_2d` of zeros leaves the difference at three
/// levels, unchanged. Every pass this scene records already clears, a
/// multisampled pass with no clear is refused outright at the top of
/// `GlesContext::submit`, and the renderer allocates a fresh texture per pass at
/// exactly the pass extent rather than pooling one. So whatever carries the
/// previous frame's influence is below all of that.
///
/// **That reproduction now exists**, in bare EGL and GL with no renderer in it:
/// `probe-the-blend-instability --  renderer-shape`, which is unstable on
/// `radeonsi` by fifteen levels and clean on `llvmpipe`, on a GC7000UL and on
/// an Adreno 640 -- and those three agree on the pixel `radeonsi` misses. So
/// the driver can be named for this by the rule the tree sets.
///
/// The ingredient this test has and a probe built by guessing lacked is **a
/// second draw inside the layer**: taking the under rect out of the scene above
/// makes it stable, and adding one to the probe is what made the probe
/// unstable. `docs/on-a-board.md` has the reduction and the four-driver table.
///
/// Asserted as a bound rather than as the defect, so a fix makes this pass
/// rather than fail: zero is within three.
#[test]
fn a_blurred_advanced_blend_layer_is_unstable_on_gles() {
    let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    if !gles.capabilities().advanced_blend {
        eprintln!("skipping: this GLES context has no advanced blending");
        return;
    }

    let blurred = Node::Draw(Box::new(
        Item::filled(
            Shape::Rect {
                min: [2.0, 2.0],
                max: [22.0, 18.0],
            },
            Fill::Solid([0.0, 0.221_247, 0.0, 1.0]),
        )
        .with_blend(BlendMode::Multiply)
        .with_mask_blur(1.0)
        .with_mask_blur_style(MaskBlurStyle::Normal),
    ));
    let under = Node::Draw(Box::new(
        Item::filled(
            Shape::Rect {
                min: [2.0, 2.0],
                max: [18.0, 18.0],
            },
            Fill::Solid([0.0, 0.0, 0.0, 1.0]),
        )
        .with_blend(BlendMode::SrcOver),
    ));
    let subject = Scene::tree(
        "unstable",
        vec![Node::Layer {
            layer: Box::new(LayerSpec::opacity(0.3).with_blend(BlendMode::Difference)),
            bounds: None,
            transform: emblema_testkit::Transform::default(),
            children: vec![blurred, under],
        }],
    )
    .with_samples(4);

    let first = render_scene::<GlesHal>(&mut gles, &subject).expect("first");
    let settled = render_scene::<GlesHal>(&mut gles, &subject).expect("settled");
    let worst = first
        .pixels
        .iter()
        .zip(settled.pixels.iter())
        .map(|(a, b)| (*a as i32 - *b as i32).abs())
        .max()
        .unwrap_or(0);
    // Bounded loosely and deliberately. What this test is for is the
    // reproduction, which is what a fix needs; the size is reported rather than
    // pinned, because the property above already showed that this case's three
    // is not the defect's ceiling.
    assert!(
        worst <= 16,
        "the instability grew to {worst} levels, far past the three this case cost \
         when it was reduced -- that is a different defect, not this one"
    );
    // The driver by name, because which one it is turned out to be the whole
    // question: the same backend code is stable on one and not on another.
    eprintln!(
        "the reduced instability is {worst} levels on {}",
        gles.capabilities().device_name
    );

    // And the frame's own pass is where it is not: a scene with no layer, no
    // blur and no advanced blend is stable, which is what makes the bound above
    // a statement about this combination rather than about the backend.
    let plain = Scene::tree(
        "plain",
        vec![Node::Draw(Box::new(Item::filled(
            Shape::Rect {
                min: [2.0, 2.0],
                max: [22.0, 18.0],
            },
            Fill::Solid([0.0, 0.221_247, 0.0, 1.0]),
        )))],
    )
    .with_samples(4);
    let a = render_scene::<GlesHal>(&mut gles, &plain).expect("plain first");
    let b = render_scene::<GlesHal>(&mut gles, &plain).expect("plain again");
    assert_eq!(
        a.pixels, b.pixels,
        "a plain multisampled fill is stable on this backend"
    );
}

/// The subject of #180 across one multisampled frame, held to two levels.
///
/// Found by `a_generated_scene_survives_other_frames`, reduced by
/// `examples/ablate-the-frame-loop.rs`, and for a time this file's "second
/// instability": read as state a multisampled frame leaves that a later
/// single-sample frame reads, and named so, which is where this test's name
/// is from.
///
/// **That reading is superseded.** #422 showed that what the frame in
/// between supplies is time, and that samples on neither side are an
/// ingredient: this subject differs from itself with nothing between, given
/// 60 ms. See [`fresh_contexts_draw`]. So the control below, the subject twice
/// with nothing between, does not make this a frame-loop defect as it was
/// meant to: it passes when both renders come before the driver's change
/// and is skipped on the days one does not.
///
/// Kept because the bound is still worth holding, on this subject and by
/// this route. Asserted as a bound rather than as the defect, the way
/// `a_blurred_advanced_blend_layer_is_unstable_on_gles` is, so a fix makes
/// this pass rather than fail: zero is within two.
#[test]
fn a_single_sample_scene_is_disturbed_by_multisampled_frames() {
    let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    if !gles.capabilities().advanced_blend {
        eprintln!("skipping: this GLES context has no advanced blending");
        return;
    }

    let subject = Scene::tree(
        "subject",
        vec![
            Node::Draw(Box::new(Item::filled(
                Shape::Rect {
                    min: [6.0, 26.0],
                    max: [49.0, 43.0],
                },
                Fill::Solid([0.547_580_6, 0.339_360_3, 0.171_661_6, 1.0]),
            ))),
            Node::Layer {
                layer: Box::new(
                    LayerSpec::opacity(0.680_524_2)
                        .with_blend(BlendMode::Overlay)
                        .with_blur(3.128_923_4),
                ),
                bounds: None,
                transform: emblema_testkit::Transform::default(),
                children: vec![
                    Node::Draw(Box::new(Item::filled(
                        Shape::Rect {
                            min: [31.0, 21.0],
                            max: [62.0, 42.0],
                        },
                        Fill::Solid([0.822_578_67, 0.279_028_27, 0.669_239_34, 1.0]),
                    ))),
                    Node::Draw(Box::new(
                        Item::filled(
                            Shape::Rect {
                                min: [10.0, 23.0],
                                max: [44.0, 64.0],
                            },
                            Fill::Solid([0.167_555_4, 0.442_319_3, 0.497_562_4, 0.772_613_64]),
                        )
                        .with_blend(BlendMode::Overlay),
                    )),
                ],
            },
        ],
    )
    .with_samples(1);

    // As the generated case had it, less its mask blur. Chosen when this was
    // read as needing a multisampled frame reaching an advanced equation;
    // what it does is take long enough.
    let others = vec![Scene::tree(
        "other",
        vec![Node::Layer {
            layer: Box::new(LayerSpec::opacity(0.984_054_4).with_blend(BlendMode::SrcOver)),
            bounds: None,
            transform: emblema_testkit::Transform::default(),
            children: vec![Node::Draw(Box::new(
                Item::filled(
                    Shape::Rect {
                        min: [36.0, 17.0],
                        max: [67.0, 42.0],
                    },
                    Fill::Solid([0.249_706_09, 0.282_845_02, 0.295_750_5, 1.0]),
                )
                .with_blend(BlendMode::Difference),
            ))],
        }],
    )
    .with_samples(4)];

    // The subject against itself, with nothing between. Stable when the two
    // renders are quick enough to both come before the driver's change.
    let Some(alone) = repeat::<GlesHal>(&mut gles, &subject, &[]) else {
        eprintln!("skipping: this context declined the scene");
        return;
    };
    if alone != 0 {
        // The subject unstable on its own leaves nothing for `others` to be
        // measured against. But failing here and skipping here are both wrong
        // without knowing *whose* instability it is, so ask the software
        // reference, which is the only thing on hand that can tell them apart.
        //
        // This fires on `radeonsi` and is the change this test bounds, which
        // `docs/on-a-board.md` attributes to ACO's optimized shader variant:
        // `AMD_DEBUG=nooptvariant`, `mono` and `usellvm` each clear it and no DCC
        // option touches it. It is a race, so its rate is not stable even on one
        // machine -- this went from passing a gate run to failing six of six with
        // no change to the tree, and disabling Mesa's shader cache does not move
        // it.
        match Validated::new(DevicePreference::Software) {
            Ok(mut reference) => match repeat::<VulkanHal>(&mut reference, &subject, &[]) {
                Some(0) => {
                    eprintln!(
                        "skipping: the subject is unstable by itself by {alone} level(s) on \
                         {}, where the software reference is exact -- so there is nothing \
                         left here for the other frame to be measured against. \
                         AMD_DEBUG=nooptvariant clears it; see docs/on-a-board.md",
                        gles.capabilities().device_name
                    );
                    return;
                }
                // The reference is unstable too, or declined. Either way nothing
                // here has shown this belongs to a driver, so it does not get to
                // skip: a renderer regression would look exactly like this.
                other => panic!(
                    "the subject is unstable by itself by {alone} level(s), and the software \
                     reference {} -- so this is not the driver defect this file knows about",
                    match other {
                        Some(worst) => format!("is unstable by {worst} too"),
                        None => "declined the scene".to_string(),
                    }
                ),
            },
            Err(e) => panic!(
                "the subject is unstable by itself by {alone} level(s) and there is no \
                 software reference here to tell a driver defect from a renderer one ({e})"
            ),
        }
    }

    let worst = repeat::<GlesHal>(&mut gles, &subject, &others)
        .expect("the scene was accepted a moment ago");
    assert!(
        worst <= 2,
        "the subject differs by {worst} levels after one other frame, which is larger than \
         this has been"
    );
    eprintln!("the subject of #180: {worst} level(s) after one multisampled frame");
}

/// #422's subject draws differently once the driver's optimized variant of
/// its program has landed, with nothing drawn in between.
///
/// The subject as proptest shrank it: a layer with no blur, and a draw with
/// a mask blur blending `Overlay`. Rendered, waited for, and rendered again.
/// On `radeonsi` the second render is one level lower at two pixels, 8 runs
/// of 8 after 60 ms; the ablation is `examples/ablate-the-late-variant.rs`
/// and the counts are in `docs/on-a-board.md`.
///
/// A bound and not the defect, as above: a driver without the miscompile
/// reads zero, and zero is within two. The wait is what makes it the same
/// test every run, where a frame in between made it a race with the
/// driver's compile thread.
#[test]
fn a_mask_blurred_overlay_changes_once_the_variant_lands() {
    let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    if !gles.capabilities().advanced_blend {
        eprintln!("skipping: this GLES context has no advanced blending");
        return;
    }
    let rect = |min: [f32; 2], max: [f32; 2], color: [f32; 4]| {
        Item::filled(Shape::Rect { min, max }, Fill::Solid(color))
    };
    let subject = Scene::tree(
        "subject",
        vec![
            Node::Layer {
                layer: Box::new(LayerSpec::opacity(0.740_460_3).with_blend(BlendMode::Difference)),
                bounds: None,
                transform: emblema_testkit::Transform::default(),
                children: vec![Node::Draw(Box::new(rect(
                    [2.0, 37.0],
                    [39.0, 80.0],
                    [0.0, 0.0, 0.578_145_15, 0.749_359_13],
                )))],
            },
            Node::Draw(Box::new(
                rect([8.0, 2.0], [39.0, 56.0], [0.0, 0.0, 0.034_429_677, 1.0])
                    .with_mask_blur(5.810_851_6)
                    .with_blend(BlendMode::Overlay),
            )),
        ],
    )
    .with_samples(1);
    let Ok(first) = render_scene::<GlesHal>(&mut gles, &subject) else {
        eprintln!("skipping: this context declined the scene");
        return;
    };
    // Well past the 14 ms by which this had always flipped where it was
    // measured, and short enough to be nothing in a suite.
    std::thread::sleep(std::time::Duration::from_millis(100));
    let again = render_scene::<GlesHal>(&mut gles, &subject).expect("accepted a moment ago");
    let worst = first
        .pixels
        .iter()
        .zip(again.pixels.iter())
        .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
        .max()
        .unwrap_or(0);
    assert!(
        worst <= 2,
        "the subject differs from itself by {worst} levels, which is larger than this has been"
    );
    eprintln!("the late variant by a mask blur: {worst} level(s) after 100 ms");

    // What the property leans on: with this context still alive, new ones
    // draw the subject the later way on their first render, every time.
    if worst != 0 {
        assert!(
            fresh_contexts_draw(&subject, &again.pixels),
            "a new context did not draw the subject as this one came to draw it"
        );
    }
}

/// How much of the generator's output the exclusion predicate actually covers.
///
/// `reaches_the_gles_instability` requires a mask blur, and the mask blur is
/// **not necessary** for the defect: `probe-the-blend-instability`'s
/// `shape-no-blur` still reports fifteen levels, at 87 bytes against the full
/// scene's 317. So the predicate is narrower than the condition, and what keeps
/// `a_generated_scene_survives_other_frames` passing is not that clause alone.
///
/// This counts, rather than argues. A scene that is multisampled and reaches an
/// advanced blend but carries no mask blur is **outside** the predicate and
/// inside the condition's first two clauses -- so if those were sufficient, the
/// property would be failing on them routinely. It is not, which means the
/// geometry is doing the work: the defect needs an edge partly covering samples
/// *inside* the layer, which the probe builds deliberately and this generator
/// produces rarely.
///
/// Printed rather than bounded. The number is a property of the strategy and
/// would move with any change to it; what matters is that it is not zero, since
/// a zero would mean the predicate's narrowness is untested here and this whole
/// note is unfounded.
#[test]
fn the_predicate_is_narrower_than_the_condition_it_names() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    let mut runner = TestRunner::deterministic();
    let strategy = scene("counted");
    let mut multisampled_and_advanced = 0usize;
    let mut outside_the_predicate = 0usize;
    let total = 600usize;
    for _ in 0..total {
        let tree = strategy.new_tree(&mut runner).expect("a scene");
        let scene = tree.current();
        let advanced = scene.items.iter().any(reaches_advanced);
        if scene.samples > 1 && advanced {
            multisampled_and_advanced += 1;
            if !reaches_the_gles_instability(&scene) {
                outside_the_predicate += 1;
            }
        }
    }
    eprintln!(
        "of {total} generated scenes, {multisampled_and_advanced} are multisampled with an \
         advanced blend, and {outside_the_predicate} of those carry no mask blur -- so the \
         predicate does not claim them"
    );
    assert!(
        outside_the_predicate > 0,
        "the generator produced no multisampled advanced-blend scene without a mask blur, so \
         nothing here exercises the gap between the predicate and the condition and the note \
         above is unfounded"
    );
}

/// The advanced-blend half of the predicate, reachable from the counter above.
fn reaches_advanced(node: &Node) -> bool {
    match node {
        Node::Draw(item) => item.blend.is_advanced(),
        Node::Layer {
            layer, children, ..
        } => layer.blend.is_advanced() || children.iter().any(reaches_advanced),
        _ => false,
    }
}
