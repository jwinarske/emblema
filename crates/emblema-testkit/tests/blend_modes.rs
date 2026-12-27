//! Every blend mode, checked against the equation it claims to implement.
//!
//! The expectations are computed from the blend equation rather than recorded
//! from a run, so a mode wired to the wrong factors — or to the wrong blend op
//! — fails rather than being enshrined. The two families are checked the same
//! way but not with the same colors, because what distinguishes the modes
//! within a family differs: Porter-Duff modes differ in *where* each side
//! survives, so they need two partly transparent sides, while the separable
//! modes differ in *how* the two mix per channel, so they need channels that
//! are all distinct and none of them zero.

use emblema_hal::workarounds::{Setting, Workaround, Workarounds};
use emblema_hal::{
    blend::blend_advanced, Batch, BlendFactor, BlendMode, Capability, Error, Extent2D, Hal,
    HalContext, Material, PassDescriptor, PixelFormat, TextureDescriptor,
};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanHal};
use emblema_testkit::scene::Fill;
use emblema_testkit::{render_scene, Item, Node, Scene, Shape};
use googletest::prelude::*;

const SIZE: Extent2D = Extent2D {
    width: 16,
    height: 16,
};
const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

/// Straight-alpha source, as a caller writes it.
///
/// Both sides are deliberately partly transparent, and with different alphas.
/// Porter-Duff modes are distinguished by *where* each side survives, so an
/// opaque destination collapses most of them onto each other — source-in
/// becomes source, destination-over becomes destination, and so on. Alphas of
/// 0.4 and 0.75 also keep each factor distinct from its complement, which an
/// alpha of 0.5 would not.
const SRC: [f32; 4] = [1.0, 0.0, 0.0, 0.4];
/// Premultiplied source, as the shader emits it and the equation sees it.
const SRC_PREMULTIPLIED: [f32; 4] = [0.4, 0.0, 0.0, 0.4];
/// The destination, cleared before the draw. Already premultiplied.
const DST: [f32; 4] = [0.0, 0.0, 0.75, 0.75];

/// Straight-alpha source for the separable modes.
///
/// A red source over a blue destination would send multiply, darken and several
/// others to the same near-black result, because a separable function of two
/// channels where one is zero is usually zero. Every channel here is distinct
/// and away from both ends, which is also what keeps dodge and burn off their
/// saturating branches where they would agree with screen and multiply.
/// Both sides are near-opaque rather than half transparent, and that is about
/// sensitivity rather than realism. The composite scales a blend function's
/// contribution by the product of the two alphas, so at a half each the
/// difference between a right formula and a wrong one arrives at the target
/// attenuated to about a third — small enough that a two-percent error in a
/// luminosity landed inside the one-unit tolerance and passed. Near one, almost
/// all of it survives, and the premultiplied round trip is still exercised
/// because neither side is actually opaque.
/// The channels also stay clear of where the formulas turn. Dodge and burn
/// clamp at a ratio of one, hard-light and overlay switch branches at a half,
/// and soft-light switches at a quarter; a channel sitting on one of those is a
/// knife edge where the hardware's un-premultiply and this one's need only
/// disagree in their last bit to fall on opposite sides. The first destination
/// tried here put burn exactly on its clamp in two channels and disagreed by
/// four units for that reason alone.
const ADV_SRC: [f32; 4] = [0.9, 0.4, 0.15, 0.92];
/// The destination for the advanced modes, premultiplied at alpha 0.88.
const ADV_DST: [f32; 4] = [0.264, 0.396, 0.616, 0.88];

/// Evaluate a factor the way the hardware does.
fn factor_value(factor: BlendFactor, src: [f32; 4], dst: [f32; 4], channel: usize) -> f32 {
    match factor {
        BlendFactor::Zero => 0.0,
        BlendFactor::One => 1.0,
        BlendFactor::SrcAlpha => src[3],
        BlendFactor::OneMinusSrcAlpha => 1.0 - src[3],
        BlendFactor::DstAlpha => dst[3],
        BlendFactor::OneMinusDstAlpha => 1.0 - dst[3],
        BlendFactor::DstColor => dst[channel],
        BlendFactor::OneMinusSrcColor => 1.0 - src[channel],
    }
}

fn quantize(value: [f32; 4]) -> [u8; 4] {
    let mut out = [0u8; 4];
    for channel in 0..4 {
        out[channel] = (value[channel].clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    out
}

/// The source and destination a mode is exercised with, premultiplied.
///
/// The straight-alpha source is what gets handed to the material; the
/// premultiplied one is what the shader emits and the equation sees.
fn colors(mode: BlendMode) -> ([f32; 4], [f32; 4], [f32; 4]) {
    if mode.is_advanced() {
        let a = ADV_SRC[3];
        let premultiplied = [ADV_SRC[0] * a, ADV_SRC[1] * a, ADV_SRC[2] * a, a];
        (ADV_SRC, premultiplied, ADV_DST)
    } else {
        (SRC, SRC_PREMULTIPLIED, DST)
    }
}

/// What the blend equation says the result should be.
fn expected(mode: BlendMode) -> [u8; 4] {
    let (_, src, dst) = colors(mode);
    // The formula before the factors: `Screen` has both, and is held to the
    // specification's.
    match mode.factors().filter(|_| !mode.is_advanced()) {
        Some(factors) => {
            let mut out = [0.0f32; 4];
            for (channel, slot) in out.iter_mut().enumerate() {
                *slot = src[channel] * factor_value(factors.src, src, dst, channel)
                    + dst[channel] * factor_value(factors.dst, src, dst, channel);
            }
            quantize(out)
        }
        // The separable formula, from the specification, evaluated on the same
        // premultiplied inputs the hardware is given.
        None => quantize(blend_advanced(mode, src, dst).expect("advanced formula")),
    }
}

/// Draw the source over a cleared destination with one mode, and read a pixel.
fn render<H: Hal>(ctx: &mut H::Context, mode: BlendMode) -> Result<[u8; 4], Error>
where
    H::Context: HalContext<Hal = H>,
{
    let (straight, _, dst) = colors(mode);
    let mut batch = Batch::new();
    batch
        .push(&FULL, &QUAD, Material::solid(straight), mode)
        .expect("push");

    let mut target =
        ctx.create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))?;
    let submitted = ctx.submit_batch(&mut target, &batch, PassDescriptor::clear(dst));
    let result = submitted.and_then(|()| ctx.read_texture(&mut target));
    ctx.destroy_texture(target);
    let pixels = result?;

    let middle = ((SIZE.height / 2 * SIZE.width + SIZE.width / 2) * 4) as usize;
    Ok([
        pixels[middle],
        pixels[middle + 1],
        pixels[middle + 2],
        pixels[middle + 3],
    ])
}

/// One eighth-bit unit, for every mode in both families.
///
/// A blended result is converted to fixed point and either of the two nearest
/// values is permitted, which is the whole of the allowance. The separable
/// modes were expected to need more, since they un-premultiply before blending
/// and re-premultiply afterwards and soft-light adds a square root on top; they
/// measure at one unit on both physical devices here, so they get one unit. A
/// looser bound would have to be justified by a device that actually needs it,
/// and until then it would only hide a wrong formula: a three-percent error in
/// darken passes at two units and fails at one.
const TOLERANCE: i32 = 1;

fn near(got: [u8; 4], want: [u8; 4]) -> bool {
    got.iter()
        .zip(&want)
        .all(|(a, b)| (*a as i32 - *b as i32).abs() <= TOLERANCE)
}

/// Check a backend against the equation, for whichever modes it supports.
fn check_against_equation<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let advanced = ctx.capabilities().advanced_blend;
    let mut checked = 0;
    let mut in_shader = 0;
    for mode in BlendMode::ALL {
        // A mode the blend unit cannot do is blended in the shader, against its
        // destination read from a texture as the canvas does on such a device
        // ([`render_in_shader`]), and held to the same equation.
        let shader = mode.is_advanced() && !advanced;
        in_shader += usize::from(shader);
        let rendered = match shader {
            true => render_in_shader::<H>(ctx, *mode),
            false => render::<H>(ctx, *mode),
        };
        match rendered {
            Ok(got) => {
                checked += 1;
                let want = expected(*mode);
                // Every mode reported at once: a wrong factor table usually
                // breaks several, and seeing which ones is what identifies the
                // mistake. A fatal assertion here would name one and stop.
                expect_true!(
                    near(got, want),
                    "{backend} {mode}: got {got:?}, equation says {want:?}"
                );
            }
            Err(e) => {
                expect_true!(
                    false,
                    "{backend} {mode}: refused despite being supported: {e}"
                )
            }
        }
    }
    // In the shape `cargo xtask verify` carries up, and naming the backend so
    // that three devices checking three different numbers come out as three
    // lines. The assertion below is a floor; this is what was actually reached,
    // and on a device without the advanced extension the two differ by half the
    // table while the suite passes either way.
    eprintln!(
        "compared {checked} of {} blend modes against the equations on {backend}, {in_shader} in the shader",
        BlendMode::ALL.len()
    );
    assert_eq!(
        checked,
        BlendMode::ALL.len(),
        "{backend} checked only {checked} modes; every mode is drawn, by the unit or the shader"
    );
}

#[gtest]
fn every_mode_matches_its_equation_on_vulkan() {
    // Both devices, because they do not offer the same modes. Advanced blending
    // is an extension one physical device can have and another can lack on the
    // same machine, and testing only whichever one `Auto` prefers means the
    // advanced modes go unchecked wherever the preferred device is the one
    // without it. Which device supplies the coverage is not asserted: that is a
    // property of the machine, not of the renderer.
    let mut ran = false;
    for (preference, label) in [
        (DevicePreference::Auto, "vulkan/auto"),
        (DevicePreference::Software, "vulkan/software"),
    ] {
        let Ok(mut ctx) = Validated::new(preference) else {
            continue;
        };
        check_against_equation::<VulkanHal>(&mut ctx, label);
        ran = true;
    }
    if !ran {
        eprintln!("skipping: no Vulkan device");
    }
}

#[gtest]
fn every_mode_matches_its_equation_on_gles() {
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    check_against_equation::<GlesHal>(&mut ctx, "gles");
}

/// The modes a blend unit without the extension cannot do.
fn needing_the_extension() -> impl Iterator<Item = &'static BlendMode> {
    BlendMode::ADVANCED
        .iter()
        .filter(|mode| mode.needs_advanced_equation())
}

#[test]
fn a_mode_the_device_cannot_do_is_refused_rather_than_approximated() {
    // The failure this guards against is not an error but a picture: a backend
    // that reports no advanced blending and then draws plain source-over
    // anyway looks almost right, and nobody finds that by looking.
    //
    // This used to run only where a backend happened to lack the capability, and
    // said so: "on a machine where both have it there is nothing here to check".
    // It now withholds the capability instead, so both backends are checked
    // everywhere and the only skip left is for a backend that will not start.
    //
    // Each half asserts three things rather than one, because "refused" on its
    // own is what the old shape could not tell from "this machine never had it":
    // the restricted context refuses every advanced mode, the *unrestricted* one
    // accepts them where the device can, and an ordinary mode draws the same
    // pixels either way -- which is what says the withholding is narrow rather
    // than a context that has stopped working.
    let mut ran_on = Vec::new();

    if let Ok(mut restricted) =
        Validated::without(DevicePreference::Auto, Capability::AdvancedBlend)
    {
        let screen = render::<VulkanHal>(&mut restricted, BlendMode::Screen);
        assert!(
            near(screen.expect("screen"), expected(BlendMode::Screen)),
            "screen is blend factors, and no extension's to withhold"
        );
        for mode in needing_the_extension() {
            assert!(
                matches!(
                    render::<VulkanHal>(&mut restricted, *mode),
                    Err(Error::Unsupported(_))
                ),
                "vulkan accepted {mode} with advanced blending withheld"
            );
        }
        let restricted_plain =
            render::<VulkanHal>(&mut restricted, BlendMode::SrcOver).expect("an ordinary mode");

        let mut ordinary = Validated::new(DevicePreference::Auto).expect("the same device again");
        assert_eq!(
            restricted_plain,
            render::<VulkanHal>(&mut ordinary, BlendMode::SrcOver).expect("an ordinary mode"),
            "withholding advanced blending moved a source-over draw"
        );
        if ordinary.capabilities().advanced_blend {
            assert!(
                render::<VulkanHal>(&mut ordinary, BlendMode::Multiply).is_ok(),
                "vulkan refused an advanced mode it reports it has, so the \
                 refusal above says nothing about the withholding"
            );
        }
        ran_on.push("vulkan");
    }

    if let Ok(mut restricted) =
        GlesValidated::without(DisplayTarget::Surfaceless, Capability::AdvancedBlend)
    {
        let screen = render::<GlesHal>(&mut restricted, BlendMode::Screen);
        assert!(
            near(screen.expect("screen"), expected(BlendMode::Screen)),
            "screen is blend factors, and no extension's to withhold"
        );
        for mode in needing_the_extension() {
            assert!(
                matches!(
                    render::<GlesHal>(&mut restricted, *mode),
                    Err(Error::Unsupported(_))
                ),
                "gles accepted {mode} with advanced blending withheld"
            );
        }
        let restricted_plain =
            render::<GlesHal>(&mut restricted, BlendMode::SrcOver).expect("an ordinary mode");
        drop(restricted);

        let mut ordinary =
            GlesValidated::new(DisplayTarget::Surfaceless).expect("the same context again");
        assert_eq!(
            restricted_plain,
            render::<GlesHal>(&mut ordinary, BlendMode::SrcOver).expect("an ordinary mode"),
            "withholding advanced blending moved a source-over draw"
        );
        if ordinary.capabilities().advanced_blend {
            assert!(
                render::<GlesHal>(&mut ordinary, BlendMode::Multiply).is_ok(),
                "gles refused an advanced mode it reports it has, so the refusal \
                 above says nothing about the withholding"
            );
        }
        ran_on.push("gles");
    }

    assert!(
        !ran_on.is_empty(),
        "neither backend would start, so nothing was checked"
    );
}

#[gtest]
fn the_porter_duff_modes_agree_between_the_backends() {
    let Ok(mut vulkan) = Validated::new(DevicePreference::Auto) else {
        return;
    };
    let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        return;
    };

    // Only the modes both backends have. The advanced modes -- separable and
    // non-separable alike, since one extension gates both -- are Vulkan-only
    // here, and comparing them across backends is what the corpus does through
    // an explicit capability gate rather than what this test papers over.
    for mode in BlendMode::PORTER_DUFF {
        let a = render::<VulkanHal>(&mut vulkan, *mode).expect("vulkan");
        let b = render::<GlesHal>(&mut gles, *mode).expect("gles");
        expect_true!(near(a, b), "{mode}: vulkan {a:?}, gles {b:?}");
    }
}

#[test]
fn the_modes_are_actually_distinct() {
    for preference in [DevicePreference::Auto, DevicePreference::Software] {
        let Ok(ctx) = Validated::new(preference) else {
            continue;
        };
        check_distinctness(ctx);
    }
}

fn check_distinctness(mut ctx: Validated) {
    // A table where two entries collapsed onto the same factors — or two modes
    // onto the same blend op — would pass every equation check above, because
    // the equation would then be wrong in the same way as the implementation.
    // This compares how many distinct results were rendered against how many
    // the equation predicts, so it needs no threshold and does not care which
    // modes happen to coincide for these particular colors.
    //
    // The two families are counted separately because they are exercised with
    // different colors, and a result from one carries no information about
    // whether a result from the other is distinct.
    let advanced = ctx.capabilities().advanced_blend;
    let families: &[(&str, &[BlendMode])] = if advanced {
        &[
            ("porter-duff", BlendMode::PORTER_DUFF),
            ("advanced", BlendMode::ADVANCED),
        ]
    } else {
        &[("porter-duff", BlendMode::PORTER_DUFF)]
    };

    for (name, modes) in families {
        let mut rendered: Vec<[u8; 4]> = modes
            .iter()
            .map(|mode| render::<VulkanHal>(&mut ctx, *mode).expect("render"))
            .collect();
        let mut predicted: Vec<[u8; 4]> = modes.iter().map(|mode| expected(*mode)).collect();
        for list in [&mut rendered, &mut predicted] {
            list.sort_unstable();
            list.dedup();
        }
        assert_eq!(
            rendered.len(),
            predicted.len(),
            "the {name} modes render {} distinct results where the equation predicts {}",
            rendered.len(),
            predicted.len()
        );
    }
}

/// Two overlapping draws, as one batch and as two submissions.
///
/// `PassDescriptor::preserve` between submissions is a hard ordering: the
/// second draw cannot start before the first has landed. Within one batch there
/// is no such barrier, and the hardware is only obliged to produce the same
/// answer because the device reported coherent advanced blending. This renders
/// both ways and requires them to agree, which is what turns that reported
/// feature into something checked rather than believed — a driver blending the
/// second shape against the original backdrop instead of against the first
/// shape's result would differ exactly in the overlap.
///
/// `colors` are the two draws'. Two of one color are a case of their own: the
/// draws then differ in nothing a backend sets, which is when a batch may make
/// one of two.
fn overlapping_draws_two_ways<H: Hal>(
    ctx: &mut H::Context,
    mode: BlendMode,
    [first, second]: [[f32; 4]; 2],
) -> (Vec<u8>, Vec<u8>)
where
    H::Context: HalContext<Hal = H>,
{
    // Two rectangles sharing a middle band, so part of each lies over bare
    // backdrop and part over the other.
    const LEFT: [[f32; 2]; 4] = [[-0.9, -0.6], [0.3, -0.6], [0.3, 0.6], [-0.9, 0.6]];
    const RIGHT: [[f32; 2]; 4] = [[-0.3, -0.6], [0.9, -0.6], [0.9, 0.6], [-0.3, 0.6]];

    let render_with = |ctx: &mut H::Context, batched: bool| {
        let mut target = ctx
            .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
            .expect("texture");
        if batched {
            let mut batch = Batch::new();
            batch
                .push(&LEFT, &QUAD, Material::solid(first), mode)
                .expect("push");
            batch
                .push(&RIGHT, &QUAD, Material::solid(second), mode)
                .expect("push");
            ctx.submit_batch(&mut target, &batch, PassDescriptor::clear(ADV_DST))
                .expect("one batch");
        } else {
            for (geometry, color, pass) in [
                (&LEFT, first, PassDescriptor::clear(ADV_DST)),
                (&RIGHT, second, PassDescriptor::preserve()),
            ] {
                let mut batch = Batch::new();
                batch
                    .push(geometry, &QUAD, Material::solid(color), mode)
                    .expect("push");
                ctx.submit_batch(&mut target, &batch, pass)
                    .expect("separate batch");
            }
        }
        let pixels = ctx.read_texture(&mut target).expect("readback");
        ctx.destroy_texture(target);
        pixels
    };

    let batched = render_with(ctx, true);
    let separate = render_with(ctx, false);
    (batched, separate)
}

/// Two colors for two overlapping draws.
const TWO_COLORS: [[f32; 4]; 2] = [[0.85, 0.45, 0.2, 0.75], [0.3, 0.65, 0.9, 0.75]];

/// Every advanced mode, batched once and submitted twice, must agree.
///
/// The two renderings differ only if the second draw blended against a
/// destination the first had not finished writing, so agreement is the whole
/// of what coherency means here.
fn check_coherence<H: Hal>(ctx: &mut H::Context, backend: &str) -> usize
where
    H::Context: HalContext<Hal = H>,
{
    let mut checked = 0;
    for mode in BlendMode::ADVANCED {
        for (colors, which) in [
            (TWO_COLORS, "two colors"),
            ([TWO_COLORS[0]; 2], "one color"),
        ] {
            let (batched, separate) = overlapping_draws_two_ways::<H>(ctx, *mode, colors);
            let differing = batched
                .chunks_exact(4)
                .zip(separate.chunks_exact(4))
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(
                differing, 0,
                "{backend} {mode}, {which}: {differing} pixel(s) differ between one batch and \
             two submissions, so blending is not coherent within a batch"
            );
        }
        checked += 1;
    }
    checked
}

#[test]
fn advanced_blending_is_coherent_within_a_batch() {
    let mut ran = false;
    for preference in [DevicePreference::Auto, DevicePreference::Software] {
        let Ok(mut ctx) = Validated::new(preference) else {
            continue;
        };
        if !ctx.capabilities().advanced_blend {
            continue;
        }
        check_coherence::<VulkanHal>(&mut ctx, "vulkan");
        ran = true;
    }
    if !ran {
        eprintln!("skipping: no device reports advanced blending");
    }
}

#[test]
fn advanced_blending_is_coherent_within_a_batch_on_gles() {
    // Separate from the Vulkan test above because the two get coherency from
    // different places, and only one of them gets it for free. Vulkan asks for
    // `advancedBlendCoherentOperations` and refuses the device without it;
    // GLES has a coherent variant of the extension that this machine's driver
    // does not offer, so the backend calls `glBlendBarrierKHR` before every
    // advanced draw instead.
    //
    // What this does *not* check is that barrier, and the distinction is worth
    // writing down because the first draft of this comment claimed the
    // opposite. Removing the barrier leaves both halves of the comparison
    // equally wrong -- the driver returns the source unblended either way --
    // so a test that compares them cannot see it. What sees it is
    // `every_mode_matches_its_equation_on_gles`, which compares against an
    // answer rather than against another rendering. This checks the property
    // its name says instead: that how a picture is submitted does not change
    // it.
    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    if !ctx.capabilities().advanced_blend {
        eprintln!("skipping: this GLES context has no advanced-blend extension");
        return;
    }
    let checked = check_coherence::<GlesHal>(&mut ctx, "gles");
    assert_eq!(
        checked,
        BlendMode::ADVANCED.len(),
        "every advanced mode should have been checked"
    );
}

#[test]
fn overlapping_advanced_draws_actually_blend_with_each_other() {
    // The test above compares two renderings that would both be wrong if the
    // second shape ignored the first. This checks the overlap is genuinely a
    // three-way result: it must match neither shape drawn alone over the
    // backdrop, or the scene proves nothing about ordering.
    let Some(mut ctx) = [DevicePreference::Auto, DevicePreference::Software]
        .into_iter()
        .filter_map(|p| Validated::new(p).ok())
        .find(|ctx| ctx.capabilities().advanced_blend)
    else {
        eprintln!("skipping: no device reports advanced blending");
        return;
    };

    let (batched, _) =
        overlapping_draws_two_ways::<VulkanHal>(&mut ctx, BlendMode::Multiply, TWO_COLORS);
    let row = (SIZE.height / 2) as usize * SIZE.width as usize * 4;
    // A column inside the shared band, and one inside the left shape only.
    let overlap = &batched[row + 8 * 4..row + 8 * 4 + 4];
    let left_only = &batched[row + 2 * 4..row + 2 * 4 + 4];
    assert_ne!(
        overlap, left_only,
        "the overlap matches the region covered by only one shape"
    );
}

/// The layer alphas a group is composited at, and why two.
///
/// One is the composite with nothing scaling it, which is the mode on its own.
/// A half is the case a renderer can get right and still have the order wrong:
/// a group's alpha scales what it holds *before* the mode combines it with the
/// frame, and applying it afterwards agrees at one and disagrees everywhere
/// else.
const GROUP_ALPHAS: [f32; 2] = [1.0, 0.5];

/// A group composited with one mode, and the pixel it left.
///
/// Through `Canvas` rather than through a batch, because there is no other way
/// to say "a group": the batch-level test above pushes one draw, and a group is
/// a target rendered into and composited out of, which only the recorder
/// builds.
fn composite_group<H: Hal>(
    ctx: &mut H::Context,
    mode: BlendMode,
    alpha: f32,
) -> Result<[u8; 4], Error>
where
    H::Context: HalContext<Hal = H>,
{
    composite_group_by::<H>(ctx, mode, alpha, false)
}

/// [`composite_group`], with the canvas blending advanced modes in the shader
/// or not.
fn composite_group_by<H: Hal>(
    ctx: &mut H::Context,
    mode: BlendMode,
    alpha: f32,
    in_shader: bool,
) -> Result<[u8; 4], Error>
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, Layer, Paint, Rect};

    let mut canvas = Canvas::new(SIZE)
        .with_advanced_blends_in_shader(in_shader)
        .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
    // What a clear writes is what it is given: these are the numbers that end
    // up in the target, so the equation below takes them as they are rather
    // than premultiplying them again.
    canvas.clear(Color::srgb(ADV_DST[0], ADV_DST[1], ADV_DST[2], ADV_DST[3]));
    canvas.save_layer(Layer::opacity(alpha).with_blend(mode));
    canvas
        .draw_rect(
            Rect::new(0.0, 0.0, SIZE.width as f32, SIZE.height as f32),
            &Paint::fill(Color::srgb(ADV_SRC[0], ADV_SRC[1], ADV_SRC[2], ADV_SRC[3])),
        )
        .map_err(|_| Error::Unsupported("the group's own draw"))?;
    canvas.restore();

    let pixels = emblema_core::render_offscreen_into::<H>(
        ctx,
        &canvas.finish(),
        &[],
        PixelFormat::Rgba8Unorm,
    )?;
    let middle = ((SIZE.height / 2 * SIZE.width + SIZE.width / 2) * 4) as usize;
    Ok([
        pixels[middle],
        pixels[middle + 1],
        pixels[middle + 2],
        pixels[middle + 3],
    ])
}

/// Every advanced mode composites a *group* by its equation too.
///
/// The test above pushes one draw and checks the mode against the formula. A
/// group is the other half of what `dart:ui` offers and nothing was checking
/// it: what reaches the blend is not a shape's color but a finished target,
/// scaled by the group's own alpha, and that is a different path through the
/// renderer with the same specification behind it.
///
/// The gap was worth closing on its own and was found sideways. Two versions of
/// one software rasterizer disagree with each other by up to ninety levels on
/// exactly this arrangement -- `docs/on-a-board.md` has it -- and there was no
/// way to say which of them was right, because nothing here computed the
/// answer. Now something does, and both agree with it.
///
/// One tolerance unit, the same as the draw-level check, and the same reasoning:
/// a looser bound would only hide a wrong order of operations.
#[gtest]
fn every_advanced_mode_composites_a_group_by_its_equation() {
    let mut ran = false;
    let check = |label: &str, run: &mut dyn FnMut(BlendMode, f32) -> Result<[u8; 4], Error>| {
        let mut checked = 0;
        for mode in BlendMode::ALL.iter().filter(|m| m.is_advanced()) {
            for alpha in GROUP_ALPHAS {
                match run(*mode, alpha) {
                    Ok(got) => {
                        checked += 1;
                        // The group's contents premultiplied by its alpha
                        // against the destination as the clear left it.
                        let a = ADV_SRC[3] * alpha;
                        let source = [ADV_SRC[0] * a, ADV_SRC[1] * a, ADV_SRC[2] * a, a];
                        let want = quantize(
                            blend_advanced(*mode, source, ADV_DST).expect("advanced formula"),
                        );
                        expect_true!(
                            near(got, want),
                            "{label} {mode} at group alpha {alpha}: got {got:?}, \
                             equation says {want:?}"
                        );
                    }
                    Err(e) => expect_true!(false, "{label} {mode} at {alpha}: refused: {e}"),
                }
            }
        }
        if checked > 0 {
            eprintln!("compared {checked} group composites against the equations on {label}");
        }
        checked
    };

    for (preference, label) in [
        (DevicePreference::Auto, "vulkan/auto"),
        (DevicePreference::Software, "vulkan/software"),
    ] {
        let Ok(mut ctx) = Validated::new(preference) else {
            continue;
        };
        if !ctx.capabilities().advanced_blend {
            continue;
        }
        ran |= check(label, &mut |mode, alpha| {
            composite_group::<VulkanHal>(&mut ctx, mode, alpha)
        }) > 0;
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        if ctx.capabilities().advanced_blend {
            ran |= check("gles", &mut |mode, alpha| {
                composite_group::<GlesHal>(&mut ctx, mode, alpha)
            }) > 0;
        }
    }
    if !ran {
        eprintln!("skipping: no device here composites a group with an advanced mode");
    }
}

/// One draw blending by `mode` in the shader: the destination is a texture
/// holding the clear, named as the draw's second slot, and the draw replaces
/// what it covers with what the shader computed.
fn render_in_shader<H: Hal>(ctx: &mut H::Context, mode: BlendMode) -> Result<[u8; 4], Error>
where
    H::Context: HalContext<Hal = H>,
{
    let (straight, _, dst) = colors(mode);
    let descriptor = TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm);
    let mut under = ctx.create_texture(&descriptor)?;
    ctx.submit_batch(&mut under, &Batch::new(), PassDescriptor::clear(dst))?;

    let mut batch = Batch::new();
    batch.read_destination_from(0);
    batch
        .push(&FULL, &QUAD, Material::solid(straight), mode)
        .expect("push");
    let mut target = ctx.create_texture(&descriptor)?;
    let submitted =
        ctx.submit_batch_textured(&mut target, &batch, PassDescriptor::clear(dst), &[&under]);
    let result = submitted.and_then(|()| ctx.read_texture(&mut target));
    ctx.destroy_texture(target);
    ctx.destroy_texture(under);
    let pixels = result?;
    let middle = ((SIZE.height / 2 * SIZE.width + SIZE.width / 2) * 4) as usize;
    Ok([
        pixels[middle],
        pixels[middle + 1],
        pixels[middle + 2],
        pixels[middle + 3],
    ])
}

/// One draw over the clear through a canvas, blending by `mode` in the shader
/// where `in_shader` says so.
fn canvas_draw<H: Hal>(
    ctx: &mut H::Context,
    mode: BlendMode,
    in_shader: bool,
) -> Result<[u8; 4], Error>
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, Paint, Rect};

    let mut canvas = Canvas::new(SIZE)
        .with_advanced_blends_in_shader(in_shader)
        .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
    canvas.clear(Color::srgb(ADV_DST[0], ADV_DST[1], ADV_DST[2], ADV_DST[3]));
    canvas
        .draw_rect(
            Rect::new(0.0, 0.0, SIZE.width as f32, SIZE.height as f32),
            &Paint::fill(Color::srgb(ADV_SRC[0], ADV_SRC[1], ADV_SRC[2], ADV_SRC[3]))
                .with_blend(mode),
        )
        .map_err(|_| Error::Unsupported("the draw"))?;
    let pixels = emblema_core::render_offscreen_into::<H>(
        ctx,
        &canvas.finish(),
        &[],
        PixelFormat::Rgba8Unorm,
    )?;
    let middle = ((SIZE.height / 2 * SIZE.width + SIZE.width / 2) * 4) as usize;
    Ok([
        pixels[middle],
        pixels[middle + 1],
        pixels[middle + 2],
        pixels[middle + 3],
    ])
}

/// Every advanced mode, blended in the shader against its destination read
/// from a texture, matches its equation on a device whose blend unit has
/// none of them: the extension withheld, on both backends.
///
/// The same equations and the same one-unit allowance as the blend unit's own
/// test above, so the two routes are held to one standard.
#[gtest]
fn every_advanced_mode_blends_in_the_shader_where_the_device_cannot() {
    let mut ran = Vec::new();
    if let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::AdvancedBlend) {
        for mode in BlendMode::ADVANCED {
            match render_in_shader::<VulkanHal>(&mut ctx, *mode) {
                Ok(got) => {
                    let want = expected(*mode);
                    expect_true!(
                        near(got, want),
                        "vulkan {mode}: got {got:?}, equation says {want:?}"
                    );
                }
                Err(e) => expect_true!(false, "vulkan {mode}: refused: {e}"),
            }
        }
        ran.push("vulkan");
    }
    if let Ok(mut ctx) =
        GlesValidated::without(DisplayTarget::Surfaceless, Capability::AdvancedBlend)
    {
        for mode in BlendMode::ADVANCED {
            match render_in_shader::<GlesHal>(&mut ctx, *mode) {
                Ok(got) => {
                    let want = expected(*mode);
                    expect_true!(
                        near(got, want),
                        "gles {mode}: got {got:?}, equation says {want:?}"
                    );
                }
                Err(e) => expect_true!(false, "gles {mode}: refused: {e}"),
            }
        }
        ran.push("gles");
    }
    eprintln!("checked the shader's advanced blends on {ran:?}");
}

/// A canvas asked to blend the advanced modes in the shader draws them on a
/// device that cannot, a draw and a group alike, by their equations; and one
/// not asked still refuses them there, as before.
#[gtest]
fn a_canvas_blends_advanced_modes_in_the_shader_when_asked() {
    let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::AdvancedBlend) else {
        eprintln!("skipping: no Vulkan device");
        return;
    };
    for mode in BlendMode::ADVANCED {
        match canvas_draw::<VulkanHal>(&mut ctx, *mode, true) {
            Ok(got) => {
                let want = expected(*mode);
                expect_true!(
                    near(got, want),
                    "draw {mode}: got {got:?}, equation says {want:?}"
                );
            }
            Err(e) => expect_true!(false, "draw {mode}: refused: {e}"),
        }
        for alpha in GROUP_ALPHAS {
            match composite_group_by::<VulkanHal>(&mut ctx, *mode, alpha, true) {
                Ok(got) => {
                    let a = ADV_SRC[3] * alpha;
                    let source = [ADV_SRC[0] * a, ADV_SRC[1] * a, ADV_SRC[2] * a, a];
                    let want =
                        quantize(blend_advanced(*mode, source, ADV_DST).expect("advanced formula"));
                    expect_true!(
                        near(got, want),
                        "group {mode} at {alpha}: got {got:?}, equation says {want:?}"
                    );
                }
                Err(e) => expect_true!(false, "group {mode} at {alpha}: refused: {e}"),
            }
        }
        expect_true!(
            !mode.needs_advanced_equation()
                || matches!(
                    canvas_draw::<VulkanHal>(&mut ctx, *mode, false),
                    Err(Error::Unsupported(_))
                ),
            "{mode} drew on a device without the modes from a canvas not asked to blend them"
        );
    }
}

/// Stripes a pixel wide, with an opaque black `Screen` and `Difference` drawn
/// over all of them, blended in the shader: both return what is under them,
/// so the picture is the stripes to the byte.
///
/// What a uniform destination cannot show: that each fragment reads its own
/// pixel. On the GC7000UL's Vulkan, where the backend samples the destination
/// (#452), a coordinate from the texture's queried size read one pixel for
/// all of them, since the driver answered one by one, and every test above
/// still passed. Sizes that are not powers of two, in both directions, and on
/// Vulkan both reads: the fetch every device makes, and the sampled read
/// `Workaround::SampleDestination` asks for where the driver would not.
#[gtest]
fn a_destination_read_in_the_shader_lands_on_each_pixel() {
    fn stripes(width: u32, height: u32, columns: bool, over: Option<BlendMode>) -> Scene {
        let count = if columns { width } else { height };
        let mut items: Vec<Node> = (0..count)
            .step_by(2)
            .map(|k| {
                let k = k as f32;
                let (min, max) = if columns {
                    ([k, 0.0], [k + 1.0, height as f32])
                } else {
                    ([0.0, k], [width as f32, k + 1.0])
                };
                let white = Fill::Solid([1.0, 1.0, 1.0, 1.0]);
                Node::Draw(Box::new(Item::filled(Shape::Rect { min, max }, white)))
            })
            .collect();
        if let Some(mode) = over {
            let all = Shape::Rect {
                min: [0.0, 0.0],
                max: [width as f32, height as f32],
            };
            let black = Fill::Solid([0.0, 0.0, 0.0, 1.0]);
            items.push(Node::Draw(Box::new(
                Item::filled(all, black).with_blend(mode),
            )));
        }
        let mut scene = Scene::tree("stripes", items).with_samples(1);
        scene.size = Extent2D { width, height };
        scene
    }

    fn check<H: Hal>(ctx: &mut H::Context, backend: &str)
    where
        H::Context: HalContext<Hal = H>,
    {
        for (width, height) in [(1366, 8), (8, 1080)] {
            for columns in [true, false] {
                let plain = render_scene::<H>(ctx, &stripes(width, height, columns, None));
                for mode in [BlendMode::Screen, BlendMode::Difference] {
                    let over = stripes(width, height, columns, Some(mode));
                    let blended = render_scene::<H>(ctx, &over);
                    let (Ok(plain), Ok(blended)) = (&plain, blended) else {
                        expect_true!(false, "{backend} {width}x{height} {mode}: refused");
                        continue;
                    };
                    let wrong = plain
                        .pixels
                        .chunks(4)
                        .zip(blended.pixels.chunks(4))
                        .filter(|(a, b)| a != b)
                        .count();
                    expect_eq!(
                        wrong,
                        0,
                        "{backend} {width}x{height} {} {mode}: pixels that are not \
                         the stripes under the draw",
                        if columns { "columns" } else { "rows" }
                    );
                }
            }
        }
    }

    let mut ran = Vec::new();
    if let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::AdvancedBlend) {
        check::<VulkanHal>(&mut ctx, "vulkan");
        ran.push("vulkan");
    }
    if let Ok(mut ctx) = Validated::with_config(ContextConfig {
        device: DevicePreference::Auto,
        withheld: Capability::AdvancedBlend.into(),
        workarounds: Workarounds::default().set(Workaround::SampleDestination, Setting::On),
        ..ContextConfig::default()
    }) {
        check::<VulkanHal>(&mut ctx, "vulkan, sampled");
        ran.push("vulkan, sampled");
    }
    if let Ok(mut ctx) =
        GlesValidated::without(DisplayTarget::Surfaceless, Capability::AdvancedBlend)
    {
        check::<GlesHal>(&mut ctx, "gles");
        ran.push("gles");
    }
    eprintln!("checked where the shader's destination read lands on {ran:?}");
}

/// Two advanced draws that overlap blend with each other in the shader: the
/// second reads a destination that holds the first, which is what a cut per
/// such draw is for. Multiply twice over the clear is the clear times the
/// source squared, where the source is opaque.
#[gtest]
fn overlapping_advanced_draws_blend_with_each_other_in_the_shader() {
    use emblema_core::{Canvas, Color, Paint, Rect};

    let Ok(mut ctx) = Validated::without(DevicePreference::Auto, Capability::AdvancedBlend) else {
        eprintln!("skipping: no Vulkan device");
        return;
    };
    let ground = [0.8, 0.6, 0.4, 1.0];
    let source = [0.5, 0.5, 0.5, 1.0];
    let mut canvas = Canvas::new(SIZE)
        .with_advanced_blends_in_shader(true)
        .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
    canvas.clear(Color::srgb(ground[0], ground[1], ground[2], ground[3]));
    let whole = Rect::new(0.0, 0.0, SIZE.width as f32, SIZE.height as f32);
    let paint = Paint::fill(Color::srgb(source[0], source[1], source[2], source[3]))
        .with_blend(BlendMode::Multiply);
    canvas.draw_rect(whole, &paint).expect("first");
    canvas.draw_rect(whole, &paint).expect("second");
    let pixels = emblema_core::render_offscreen_into::<VulkanHal>(
        &mut ctx,
        &canvas.finish(),
        &[],
        PixelFormat::Rgba8Unorm,
    )
    .expect("drawn");
    let middle = ((SIZE.height / 2 * SIZE.width + SIZE.width / 2) * 4) as usize;
    let got = [
        pixels[middle],
        pixels[middle + 1],
        pixels[middle + 2],
        pixels[middle + 3],
    ];
    let want = quantize([ground[0] * 0.25, ground[1] * 0.25, ground[2] * 0.25, 1.0]);
    expect_true!(near(got, want), "got {got:?}, twice multiplied is {want:?}");
}

/// A circle and a gradient under `mode`, over a clear, with the canvas
/// blending advanced modes in the shader or not.
fn shapes_by<H: Hal>(ctx: &mut H::Context, mode: BlendMode, in_shader: bool) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, GradientStop, Paint, Rect};
    use glam::Vec2;

    let size = Extent2D::new(32, 32);
    let mut canvas = Canvas::new(size)
        .with_advanced_blends_in_shader(in_shader)
        .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
    canvas.clear(Color::srgb(0.8, 0.6, 0.4, 1.0));
    let circle = Paint::fill(Color::srgb(0.2, 0.4, 0.9, 0.8)).with_blend(mode);
    canvas
        .draw_circle(Vec2::new(10.0, 16.0), 8.0, &circle)
        .expect("circle");
    let ramp = Paint::linear_gradient(
        Vec2::new(18.0, 0.0),
        Vec2::new(30.0, 0.0),
        vec![
            GradientStop::new(Color::srgb(0.1, 0.9, 0.3, 1.0), 0.0),
            GradientStop::new(Color::srgb(0.9, 0.1, 0.6, 0.6), 1.0),
        ],
    )
    .with_blend(mode);
    canvas
        .draw_rect(Rect::new(18.0, 4.0, 30.0, 28.0), &ramp)
        .expect("gradient");
    emblema_core::render_offscreen_into::<H>(ctx, &canvas.finish(), &[], PixelFormat::Rgba8Unorm)
        .expect("drawn")
}

/// Where the blend unit does the advanced modes, a shape and a gradient under
/// each come out as the shader blends them. Both read their position from a
/// varying, which a solid fill does not: lavapipe's advanced blend ops made
/// every varying flat, so a circle under `multiply` covered nothing while
/// every check of a solid fill against its equation passed.
///
/// Within 32 levels rather than one: the two are not the same arithmetic.
/// The shader dithers after it blends and the blend unit blends a dithered
/// source, which `color-burn` and `color-dodge` amplify (21 levels on
/// llvmpipe's GLES), and a fragment at the shape's edge is covered before the
/// blend in one and composited by the unit in the other (13). A flat varying
/// is the whole shape missing, a hundred levels and more.
fn check_shapes_against_the_shader<H: Hal>(ctx: &mut H::Context, backend: &str) -> usize
where
    H::Context: HalContext<Hal = H>,
{
    if !ctx.capabilities().advanced_blend {
        eprintln!("skipping {backend}: no advanced blending in the blend unit");
        return 0;
    }
    let mut compared = 0;
    for &mode in BlendMode::ADVANCED {
        let unit = shapes_by::<H>(ctx, mode, false);
        let shader = shapes_by::<H>(ctx, mode, true);
        let worst = unit
            .iter()
            .zip(&shader)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        expect_true!(
            worst <= 32,
            "{backend} {mode}: the blend unit differs from the shader by {worst}"
        );
        compared += 1;
    }
    compared
}

#[gtest]
fn shapes_and_gradients_blend_in_the_unit_as_in_the_shader() {
    let mut compared = 0;
    for (preference, label) in [
        (DevicePreference::Auto, "vulkan/auto"),
        (DevicePreference::Software, "vulkan/software"),
    ] {
        if let Ok(mut ctx) = Validated::new(preference) {
            compared += check_shapes_against_the_shader::<VulkanHal>(&mut ctx, label);
        }
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        compared += check_shapes_against_the_shader::<GlesHal>(&mut ctx, "gles");
    }
    eprintln!("compared {compared} modes' shapes between the blend unit and the shader");
}

/// How far apart the pixels inside one flat shape are, for each shape, where it
/// is drawn as two triangles at `samples`.
///
/// Every pixel looked at is covered whole and blends one source over one
/// destination, so all of them are the same color, and a sample blended twice
/// where the triangles meet is not.
///
/// Through a canvas. The same rectangles pushed into a batch, as
/// `[0, 1, 2, 0, 2, 3]` over a translucent clear, had no seam on the Mali-T860
/// this is for, and neither did circles; from a canvas they have (2026-12-20).
fn seams<H: Hal>(ctx: &mut H::Context, mode: BlendMode, samples: u32) -> Vec<(String, u8)>
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, Paint, Rect};
    use glam::Vec2;

    // In pixels, with no edge through one: the diagonal through pixel corners,
    // and two slopes across them.
    let rects = [
        [0.0, 0.0, 32.0, 32.0],
        [2.0, 8.0, 18.0, 24.0],
        [3.0, 4.0, 15.0, 28.0],
        [2.0, 9.0, 30.0, 20.0],
    ];
    let fill = Paint::fill(Color::srgb(0.2, 0.4, 0.9, 0.8)).with_blend(mode);
    let mut render = |draw: &dyn Fn(&mut Canvas)| {
        let mut canvas = Canvas::new(Extent2D::new(32, 32)).with_samples(samples);
        canvas.clear(Color::srgb(0.8, 0.6, 0.4, 1.0));
        draw(&mut canvas);
        let recording = canvas.finish();
        emblema_core::render_offscreen_into::<H>(ctx, &recording, &[], PixelFormat::Rgba8Unorm)
            .expect("drawn")
    };
    let spread = |pixels: &[u8], inside: &dyn Fn(Vec2) -> bool| {
        let mut inside = pixels
            .chunks_exact(4)
            .enumerate()
            .filter(|(i, _)| inside(Vec2::new((i % 32) as f32 + 0.5, (i / 32) as f32 + 0.5)));
        let (_, first) = inside.next().expect("a pixel inside");
        inside
            .flat_map(|(_, pixel)| pixel.iter().zip(first))
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0)
    };

    let mut found = Vec::new();
    for [left, top, right, bottom] in rects {
        let pixels = render(&|canvas| {
            canvas
                .draw_rect(Rect::new(left, top, right, bottom), &fill)
                .expect("rectangle");
        });
        // Inside by a pixel.
        let worst = spread(&pixels, &|at| {
            at.x > left + 1.0 && at.x < right - 1.0 && at.y > top + 1.0 && at.y < bottom - 1.0
        });
        found.push((
            format!("the rectangle {left},{top} to {right},{bottom}"),
            worst,
        ));
    }
    // A canvas draws a circle alone at one sample, and at `samples` where a
    // rectangle is in the pass, which is here in a corner the circle leaves.
    let (center, radius) = (Vec2::new(10.0, 16.0), 8.0);
    let pixels = render(&|canvas| {
        let plain = Paint::fill(Color::srgb(0.2, 0.4, 0.9, 1.0));
        canvas
            .draw_rect(Rect::new(20.0, 4.0, 30.0, 28.0), &plain)
            .expect("rectangle");
        canvas.draw_circle(center, radius, &fill).expect("circle");
    });
    let worst = spread(&pixels, &|at| at.distance(center) < radius - 2.0);
    found.push(("the circle".into(), worst));
    found
}

fn check_seams<H: Hal>(ctx: &mut H::Context, backend: &str) -> usize
where
    H::Context: HalContext<Hal = H>,
{
    if !ctx.capabilities().advanced_blend {
        eprintln!("skipping {backend}: no advanced blending in the blend unit");
        return 0;
    }
    let mut checked = 0;
    for samples in [1, 4] {
        if !ctx.capabilities().sample_counts.supports(samples) {
            continue;
        }
        for mode in BlendMode::ADVANCED {
            for (shape, worst) in seams::<H>(ctx, *mode, samples) {
                expect_true!(
                    worst <= 1,
                    "{backend} {mode} at {samples} samples: {shape} is {worst} apart from itself"
                );
                checked += 1;
            }
        }
    }
    checked
}

/// A flat fill blended by an advanced mode is one color, the line where its two
/// triangles meet included. On a Mali-T860 and a Mali-G52 it was not; see
/// `avoid-advanced-blend` in `emblema-hal-gles`'s registry. A driver that does
/// without the modes is not looked at unless that is turned off.
#[gtest]
fn an_advanced_fill_has_no_seam_between_its_triangles() {
    let mut checked = 0;
    for (preference, label) in [
        (DevicePreference::Auto, "vulkan/auto"),
        (DevicePreference::Software, "vulkan/software"),
    ] {
        if let Ok(mut ctx) = Validated::new(preference) {
            checked += check_seams::<VulkanHal>(&mut ctx, label);
        }
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        checked += check_seams::<GlesHal>(&mut ctx, "gles");
    }
    eprintln!("looked for a seam in {checked} advanced fills");
}

/// A frame with an advanced-mode draw in a multisampled pass is the same
/// picture whatever frame came before it. On Mesa's radeonsi, in the blend
/// unit, it was not: the first frame a context drew kept the antialiased
/// edge under the draw, and a frame after one with an advanced draw lost it,
/// by 67 levels (#556). The registry has that driver do without the unit, so
/// this passes there by the shader alone; with `avoid-advanced-blend=off` it
/// says whether a driver still has the fault.
#[gtest]
fn an_advanced_draw_in_a_multisampled_pass_is_the_same_after_any_frame() {
    use emblema_core::{Canvas, Color, Paint, PathBuilder};

    let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) else {
        return;
    };
    for in_shader in [false, true] {
        if !in_shader && !ctx.capabilities().advanced_blend {
            continue;
        }
        let mut frame = |antialiased: bool, mode: BlendMode| {
            let mut canvas = Canvas::new(Extent2D::new(32, 32))
                .with_advanced_blends_in_shader(in_shader)
                .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
            canvas.clear(Color::srgb(0.8, 0.6, 0.4, 1.0));
            if antialiased {
                // A triangle, for a pass with samples and an edge in them.
                let mut path = PathBuilder::new();
                path.move_to(glam::Vec2::new(2.0, 8.0))
                    .line_to(glam::Vec2::new(22.0, 12.0))
                    .line_to(glam::Vec2::new(9.0, 26.0))
                    .close();
                let paint = Paint::fill(Color::srgb(0.2, 0.7, 0.3, 0.8));
                canvas.draw_path(&path.build(), &paint).expect("path");
            }
            // Over the triangle's edges, and blended as it is drawn.
            let paint = Paint::fill(Color::srgb(0.35, 0.5, 0.8, 0.9)).with_blend(mode);
            canvas
                .draw_circle(glam::Vec2::new(14.3, 15.6), 7.4, &paint)
                .expect("circle");
            let recording = canvas.finish();
            let format = PixelFormat::Rgba8Unorm;
            emblema_core::render_offscreen_into::<GlesHal>(&mut ctx, &recording, &[], format)
                .expect("drawn")
        };
        for &mode in BlendMode::ADVANCED {
            // After a frame with no advanced draw, which is also how a
            // context starts.
            frame(false, BlendMode::SrcOver);
            let first = frame(true, mode);
            // After itself, and after an advanced draw in a pass without
            // samples.
            let second = frame(true, mode);
            frame(false, mode);
            let third = frame(true, mode);
            for (name, later) in [("itself", &second), ("a plain pass", &third)] {
                let worst = first
                    .iter()
                    .zip(later.iter())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max();
                expect_true!(
                    worst <= Some(1),
                    "gles, in_shader {in_shader}, {mode}: a frame after {name} is {worst:?} \
                     from the same frame after one with no advanced draw"
                );
            }
        }
    }
}

/// Round points in a gradient, blurred by `sigma` where that is above zero.
fn points_one_at_a_time(
    canvas: &mut emblema_core::Canvas,
    which: &[usize],
    mode: BlendMode,
    sigma: f32,
) {
    use emblema_core::{Color, GradientStop, LineCap, Paint, PointMode, StrokeStyle, Style};
    let stops = vec![
        GradientStop::new(Color::srgb(0.35, 0.5, 0.8, 1.0), 0.0),
        GradientStop::new(Color::srgb(0.8, 0.5, 0.35, 1.0), 1.0),
    ];
    let mut stroke = StrokeStyle::default();
    (stroke.width, stroke.cap) = (12.0, LineCap::Round);
    let mut paint = Paint::linear_gradient(glam::Vec2::ZERO, glam::Vec2::new(32.0, 0.0), stops)
        .with_style(Style::Stroke(stroke))
        .with_blend(mode);
    if sigma > 0.0 {
        paint = paint.with_mask_blur(sigma);
    }
    let points: Vec<_> = which
        .iter()
        // The second sixteen pixels from the first, which is twice the
        // dither's period: a layer around either starts on the same phase
        // of it. And a fourth that is nowhere, for a call of two points that
        // draws one.
        // And placed so that the first point's box starts on the tile, six
        // pixels up and left of it: the layer of one call starts on the
        // tile wherever its points are, and a layer a caller opens starts
        // where its content does, so only there do the two dither alike.
        .map(|&i| glam::Vec2::new([6.0, 22.0, 10.0, f32::NAN][i], 14.0))
        .collect();
    canvas
        .draw_points(PointMode::Points, &points, &paint)
        .expect("points");
}

/// Draws pieces of one kind: those named, in one call.
type Pieces = fn(&mut emblema_core::Canvas, &[usize], BlendMode);

/// Two that overlap, where the second covers little or nothing of what it
/// overlaps: round points, sprites and glyphs whose left half is empty. And
/// a third, which covers part of what the first does.
const PIECES: [(&str, Pieces); 5] = [
    // Not the one draw a field of one color is: each point is drawn on its
    // own, for a paint that is not one color and for a mask blur.
    ("points in a gradient", |canvas, which, mode| {
        points_one_at_a_time(canvas, which, mode, 0.0);
    }),
    ("blurred points", |canvas, which, mode| {
        points_one_at_a_time(canvas, which, mode, 1.5);
    }),
    ("points", |canvas, which, mode| {
        use emblema_core::{Color, LineCap, Paint, PointMode, Style};
        let mut paint = Paint::stroke(Color::srgb(0.35, 0.5, 0.8, 1.0), 12.0).with_blend(mode);
        if let Style::Stroke(stroke) = &mut paint.style {
            stroke.cap = LineCap::Round;
        }
        let points: Vec<_> = which
            .iter()
            .map(|&i| glam::Vec2::new([7.0, 14.0, 11.0][i], 16.0))
            .collect();
        canvas
            .draw_points(PointMode::Points, &points, &paint)
            .expect("points");
    }),
    ("sprites", |canvas, which, mode| {
        use emblema_core::{Paint, Rect, SourceRect, Sprite};
        let sprites: Vec<_> = which
            .iter()
            .map(|&i| {
                let at = glam::Vec2::new([4.0, 8.0, 6.0][i], 12.0);
                let source = SourceRect::new(0.0, 0.0, 8.0, 8.0);
                // Each in a color of its own, the first and the third each
                // darker than the other in some channel. Under half the modes
                // two pieces of one color blend to what one of them does, and
                // only sprites can differ within a call.
                let color = match i {
                    0 => emblema_core::Color::linear(0.6, 1.0, 1.0, 1.0),
                    2 => emblema_core::Color::linear(1.0, 0.45, 0.7, 1.0),
                    _ => emblema_core::Color::WHITE,
                };
                Sprite::new(source, glam::Affine2::from_translation(at)).with_color(color)
            })
            .collect();
        let paint = Paint::image(0, Rect::from_size(32.0, 32.0)).with_blend(mode);
        canvas
            .draw_atlas(&sprites, Extent2D::new(8, 8), &paint)
            .expect("sprites");
    }),
    ("glyphs", |canvas, which, mode| {
        use emblema_core::{Color, Paint, PositionedGlyph};
        let (atlas, key) = half_empty_glyph();
        let place = atlas.get(key).expect("placed");
        let glyphs: Vec<_> = which
            .iter()
            .map(|&i| PositionedGlyph::new(key, [[4.0, 8.0, 6.0][i], 12.0], place))
            .collect();
        let paint = Paint::fill(Color::srgb(0.35, 0.5, 0.8, 1.0)).with_blend(mode);
        canvas
            .draw_glyphs(&glyphs, &atlas, 1, &paint)
            .expect("glyphs");
    }),
];

/// An atlas of one glyph, eight texels square, its left half empty.
fn half_empty_glyph() -> (emblema_core::Atlas, emblema_core::GlyphKey) {
    let key = emblema_core::GlyphKey {
        subpixel: 0,
        font: 1,
        glyph: 1,
        size: 16,
    };
    let texels = (0..64).map(|i| if i % 8 < 4 { 0 } else { 255 }).collect();
    let mut atlas = emblema_core::Atlas::new(64);
    let coverage = emblema_core::Coverage {
        width: 8,
        height: 8,
        texels,
    };
    atlas.insert(key, &coverage).expect("the glyph");
    (atlas, key)
}

/// The sheet the sprites read and the atlas the glyphs do, in that order.
fn piece_textures<H: Hal>(ctx: &mut H::Context) -> [H::Texture; 2]
where
    H::Context: HalContext<Hal = H>,
{
    let (atlas, _) = half_empty_glyph();
    let side = Extent2D::new(atlas.size(), atlas.size());
    let mut letters = ctx
        .create_texture(&TextureDescriptor::offscreen(side, PixelFormat::R8Unorm))
        .expect("glyphs");
    ctx.write_texture(&mut letters, atlas.texels())
        .expect("write");
    let mut sheet = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(8, 8),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("sheet");
    let texels: Vec<u8> = (0..64)
        .flat_map(|i| {
            if i % 8 < 4 {
                [0; 4]
            } else {
                [90, 128, 204, 255]
            }
        })
        .collect();
    ctx.write_texture(&mut sheet, &texels).expect("write");
    [sheet, letters]
}

fn check_pieces<H: Hal>(ctx: &mut H::Context, backend: &str, in_shader: bool) -> usize
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color};

    if !in_shader && !ctx.capabilities().advanced_blend {
        return 0;
    }
    let [sheet, letters] = piece_textures::<H>(ctx);
    let backend = match in_shader {
        true => format!("{backend}, in the shader"),
        false => format!("{backend}, in the blend unit"),
    };

    let mut checked = 0;
    for &mode in BlendMode::ADVANCED {
        for (kind, pieces) in PIECES {
            let mut draw = |which: &[usize]| {
                let mut canvas = Canvas::new(Extent2D::new(32, 32))
                    .with_advanced_blends_in_shader(in_shader)
                    .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
                canvas.clear(Color::srgb(0.8, 0.6, 0.4, 1.0));
                if !which.is_empty() {
                    pieces(&mut canvas, which, mode);
                }
                let recording = canvas.finish();
                let images = [&sheet, &letters];
                let format = PixelFormat::Rgba8Unorm;
                emblema_core::render_offscreen_into::<H>(ctx, &recording, &images, format)
                    .expect("drawn")
            };
            // A gradient is dithered by where a pixel is in its pass, and in
            // the shader these points are drawn in a layer when the call has
            // two and on the target when it has one. So one alone is drawn
            // with a point that is nowhere, to be in a layer too: the dither
            // then falls the same, and what is left to differ is the blend.
            let nowhere: &[usize] = match in_shader && kind == "points in a gradient" {
                true => &[3],
                false => &[],
            };
            let (none, both) = (draw(&[]), draw(&[0, 1]));
            let first = draw(&[&[0], nowhere].concat());
            let second = draw(&[nowhere, &[1]].concat());
            let mut overlapped = 0;
            let mut worst = 0;
            for i in (0..none.len()).step_by(4) {
                let at = |pixels: &Vec<u8>| [0, 1, 2, 3].map(|c| pixels[i + c]);
                // Where one of them draws nothing, the other is as if alone.
                let alone = if at(&second) == at(&none) {
                    overlapped += usize::from(at(&first) != at(&none));
                    at(&first)
                } else if at(&first) == at(&none) {
                    at(&second)
                } else {
                    continue;
                };
                for (a, b) in at(&both).iter().zip(alone) {
                    worst = worst.max(a.abs_diff(b));
                }
            }
            expect_true!(overlapped > 0, "{backend} {mode}: the {kind} drew nothing");
            expect_true!(
                worst <= 1,
                "{backend} {mode}: {kind} of one call changed each other by {worst} \
                 where only one of them draws"
            );
            checked += 1;
        }
    }
    ctx.destroy_texture(sheet);
    ctx.destroy_texture(letters);
    checked
}

/// Pieces of one call that overlap leave each other alone where only one of them
/// draws. A later one's empty corner used to put back what had been under both
/// (#504).
#[gtest]
fn the_pieces_of_one_call_do_not_erase_each_other() {
    let mut checked = 0;
    for in_shader in [true, false] {
        for (preference, label) in [
            (DevicePreference::Auto, "vulkan/auto"),
            (DevicePreference::Software, "vulkan/software"),
        ] {
            if let Ok(mut ctx) = Validated::new(preference) {
                checked += check_pieces::<VulkanHal>(&mut ctx, label, in_shader);
            }
        }
        if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
            checked += check_pieces::<GlesHal>(&mut ctx, "gles", in_shader);
        }
    }
    eprintln!("checked {checked} overlapping pairs of one call");
}

/// Two pieces of one call, the second covering part of the first: drawn
/// over each other first and blended with what is under the call once, as
/// upstream blends an entity. So the call is the picture of the same pieces
/// in a layer composited by the mode, and where two pieces of one opaque
/// color both cover a pixel whole it is what one of them alone gives there,
/// and not that blended a second time.
fn check_pieces_that_share_pixels<H: Hal>(
    ctx: &mut H::Context,
    backend: &str,
    in_shader: bool,
) -> usize
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, Layer};

    if !in_shader && !ctx.capabilities().advanced_blend {
        return 0;
    }
    let [sheet, letters] = piece_textures::<H>(ctx);
    let backend = match in_shader {
        true => format!("{backend}, in the shader"),
        false => format!("{backend}, in the blend unit"),
    };

    let mut checked = 0;
    for &mode in BlendMode::ADVANCED {
        for (kind, pieces) in PIECES {
            let mut draw = |calls: &[&[usize]], in_a_layer: bool| {
                let mut canvas = Canvas::new(Extent2D::new(32, 32))
                    .with_advanced_blends_in_shader(in_shader)
                    .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
                canvas.clear(Color::srgb(0.8, 0.6, 0.4, 1.0));
                for which in calls {
                    match in_a_layer {
                        true => {
                            canvas.save_layer(Layer::opacity(1.0).with_blend(mode));
                            pieces(&mut canvas, which, BlendMode::SrcOver);
                            canvas.restore();
                        }
                        false => pieces(&mut canvas, which, mode),
                    }
                }
                let recording = canvas.finish();
                let images = [&sheet, &letters];
                let format = PixelFormat::Rgba8Unorm;
                emblema_core::render_offscreen_into::<H>(ctx, &recording, &images, format)
                    .expect("drawn")
            };
            let none = draw(&[], false);
            let (first, third) = (draw(&[&[0]], false), draw(&[&[2]], false));
            let (one_call, layer) = (draw(&[&[0, 2]], false), draw(&[&[0, 2]], true));
            let (mut shared, mut whole) = (0, 0);
            let (mut worst, mut worst_whole) = (0, 0);
            for i in (0..none.len()).step_by(4) {
                let at = |pixels: &Vec<u8>| [0, 1, 2, 3].map(|c| pixels[i + c]);
                let both = at(&first) != at(&none) && at(&third) != at(&none);
                shared += usize::from(both);
                for (a, b) in at(&one_call).iter().zip(at(&layer)) {
                    worst = worst.max(a.abs_diff(b));
                }
                // Points are one opaque color: where each alone gives what
                // the middle of the first gives, both cover the pixel whole.
                let middle = [0, 1, 2, 3].map(|c| first[(16 * 32 + 7) * 4 + c]);
                if kind == "points" && at(&first) == middle && at(&third) == middle {
                    whole += 1;
                    for (a, b) in at(&one_call).iter().zip(middle) {
                        worst_whole = worst_whole.max(a.abs_diff(b));
                    }
                }
            }
            expect_true!(shared > 0, "{backend} {mode}: the {kind} share no pixel");
            expect_true!(
                worst <= 1,
                "{backend} {mode}: {kind} of one call are {worst} from the same in a layer"
            );
            expect_true!(
                kind != "points" || whole > 0,
                "{backend} {mode}: no pixel is whole in both points"
            );
            expect_true!(
                worst_whole <= 1,
                "{backend} {mode}: where two points cover a pixel it is {worst_whole} from one \
                 point's, so they were blended there more than once"
            );
            checked += 1;
        }
    }
    ctx.destroy_texture(sheet);
    ctx.destroy_texture(letters);
    checked
}

/// Pieces of one call that cover the same pixels are composed there and
/// blended with what is under the call once (#504).
#[gtest]
fn the_pieces_of_one_call_are_blended_with_what_is_under_it_once() {
    let mut checked = 0;
    for in_shader in [true, false] {
        for (preference, label) in [
            (DevicePreference::Auto, "vulkan/auto"),
            (DevicePreference::Software, "vulkan/software"),
        ] {
            if let Ok(mut ctx) = Validated::new(preference) {
                checked += check_pieces_that_share_pixels::<VulkanHal>(&mut ctx, label, in_shader);
            }
        }
        if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
            checked += check_pieces_that_share_pixels::<GlesHal>(&mut ctx, "gles", in_shader);
        }
    }
    eprintln!("checked {checked} pairs of one call that share pixels");
}

/// A layer composited by an advanced mode is the same picture in a pass that
/// something else made multisampled. On GLES in the blend unit it was not:
/// the driver shades such a pass once a sample, and the layer, read through
/// a linear filter at each sample's place, came out with its edges a pixel
/// soft (#550).
fn check_layer_in_a_multisampled_pass<H: Hal>(
    ctx: &mut H::Context,
    backend: &str,
    in_shader: bool,
) -> usize
where
    H::Context: HalContext<Hal = H>,
{
    use emblema_core::{Canvas, Color, Layer, LineCap, Paint, PathBuilder, PointMode, Style};

    if !in_shader && !ctx.capabilities().advanced_blend {
        return 0;
    }
    let mut checked = 0;
    for &mode in BlendMode::ADVANCED {
        let mut draw = |multisampled: bool| {
            let mut canvas = Canvas::new(Extent2D::new(32, 32))
                .with_advanced_blends_in_shader(in_shader)
                .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
            let ground = Color::srgb(0.8, 0.6, 0.4, 1.0);
            canvas.clear(ground);
            if multisampled {
                // A triangle in a corner, the color of what it is on: all it
                // changes is that the pass has samples.
                let mut path = PathBuilder::new();
                path.move_to(glam::Vec2::new(28.0, 28.0))
                    .line_to(glam::Vec2::new(31.0, 28.0))
                    .line_to(glam::Vec2::new(31.0, 31.0))
                    .close();
                canvas
                    .draw_path(&path.build(), &Paint::fill(ground))
                    .expect("path");
            }
            // Round and off the pixel grid, for an edge of every coverage.
            let mut paint = Paint::stroke(Color::srgb(0.35, 0.5, 0.8, 1.0), 11.0);
            if let Style::Stroke(stroke) = &mut paint.style {
                stroke.cap = LineCap::Round;
            }
            canvas.save_layer(Layer::opacity(1.0).with_blend(mode));
            let points = [glam::Vec2::new(8.3, 10.6), glam::Vec2::new(14.7, 12.2)];
            canvas
                .draw_points(PointMode::Points, &points, &paint)
                .expect("points");
            canvas.restore();
            let recording = canvas.finish();
            let format = PixelFormat::Rgba8Unorm;
            emblema_core::render_offscreen_into::<H>(ctx, &recording, &[], format).expect("drawn")
        };
        let (plain, multisampled) = (draw(false), draw(true));
        let mut worst = 0;
        // Clear of the triangle.
        for y in 0..24 {
            for x in 0..24 {
                let i = (y * 32 + x) * 4;
                for c in 0..4 {
                    worst = worst.max(plain[i + c].abs_diff(multisampled[i + c]));
                }
            }
        }
        expect_true!(
            worst <= 1,
            "{backend} {mode}: a layer in a multisampled pass is {worst} from the same in one \
             that is not"
        );
        checked += 1;
    }
    checked
}

#[gtest]
fn a_layer_blends_the_same_in_a_multisampled_pass() {
    let mut checked = 0;
    for in_shader in [true, false] {
        let route = match in_shader {
            true => "in the shader",
            false => "in the blend unit",
        };
        for (preference, label) in [
            (DevicePreference::Auto, "vulkan/auto"),
            (DevicePreference::Software, "vulkan/software"),
        ] {
            if let Ok(mut ctx) = Validated::new(preference) {
                let label = format!("{label}, {route}");
                checked +=
                    check_layer_in_a_multisampled_pass::<VulkanHal>(&mut ctx, &label, in_shader);
            }
        }
        if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
            let label = format!("gles, {route}");
            checked += check_layer_in_a_multisampled_pass::<GlesHal>(&mut ctx, &label, in_shader);
        }
    }
    expect_true!(checked > 0, "no device drew a layer in a multisampled pass");
}

/// A layer blurred by more than a deviation of eight ends on a smaller pass, and the
/// composite that scales it up again filters it: read at the nearest texel
/// it would be blocks as wide as the reduction.
#[gtest]
fn a_wide_blur_on_a_layer_is_scaled_up_smoothly() {
    use emblema_core::{Canvas, Color, Layer, Paint};
    let mut checked = 0;
    let mut check = |pixels: Vec<u8>, backend: &str| {
        // Along the middle row, across the rectangle's blurred edge.
        let row = |x: usize| i32::from(pixels[(128 * 256 + x) * 4]);
        let step = (1..256)
            .map(|x| (row(x) - row(x - 1)).abs())
            .max()
            .unwrap_or(0);
        let flat = (1..256).filter(|&x| row(x) == row(x - 1) && row(x) > 8 && row(x) < 200);
        expect_true!(
            step <= 5,
            "{backend}: a blur of 40 steps by {step} between neighboring pixels"
        );
        expect_true!(
            flat.count() < 60,
            "{backend}: a blur of 40 is flat between neighboring pixels along its slope"
        );
        checked += 1;
    };
    let scene = || {
        let mut canvas = Canvas::new(Extent2D::new(256, 256));
        canvas.clear(Color::BLACK);
        canvas.save_layer(Layer::opacity(1.0).with_blur_xy(40.0, 40.0));
        canvas
            .draw_rect(
                emblema_core::Rect::new(64.0, 64.0, 192.0, 192.0),
                &Paint::fill(Color::WHITE),
            )
            .expect("rect");
        canvas.restore();
        canvas.finish()
    };
    let format = PixelFormat::Rgba8Unorm;
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        let pixels =
            emblema_core::render_offscreen_into::<VulkanHal>(&mut ctx, &scene(), &[], format);
        check(pixels.expect("drawn"), "vulkan");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        let pixels =
            emblema_core::render_offscreen_into::<GlesHal>(&mut ctx, &scene(), &[], format);
        check(pixels.expect("drawn"), "gles");
    }
    expect_true!(checked > 0, "no device drew the blur");
}
