//! Pipelines built ahead of the first frame.
//!
//! The claim `prepare_pipelines` makes is that the draws a frame starts with
//! find their pipelines already built, so the first frame compiles nothing.
//! The count of pipelines the context holds is how that is seen: a draw that
//! needed a new one would add to it. The pictures are checked too, since a
//! pipeline built against one pass and used with another is only correct if
//! the two passes are compatible, and a mismatch there is a picture, or a
//! validation error, rather than a failure to build.

mod common;

use emblema_hal::{
    Batch, BlendMode, ClipState, ColorFilter, Extent2D, Material, MaterialVariant, PassDescriptor,
    PixelFormat, ShaderVariant, Stop, TextureDescriptor, TileMode,
};
use emblema_hal_vulkan::validation::EXCUSED;
use emblema_hal_vulkan::{ContextConfig, DevicePreference, ValidationSeverity, VulkanContext};

const SIZE: Extent2D = Extent2D::new(32, 32);
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];
const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const INNER: [[f32; 2]; 4] = [[-0.5, -0.25], [0.25, -0.25], [0.25, 0.75], [-0.5, 0.75]];
const HALF_RED: [f32; 4] = [1.0, 0.0, 0.0, 0.5];

fn context() -> Option<VulkanContext> {
    match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            None
        }
    }
}

/// A translucent fill: source-over, no clip.
fn plain() -> Batch {
    let mut batch = Batch::new();
    batch
        .push(&INNER, &QUAD, Material::solid(HALF_RED), BlendMode::SrcOver)
        .expect("push");
    batch
}

/// [`gradient`] of so many stops.
fn gradient_of(count: usize) -> Material {
    let mut material = gradient();
    if let Material::LinearGradient { stops, .. } = &mut material {
        *stops = (0..count)
            .map(|at| Stop::new([at as f32 * 0.25, 0.5, 0.1, 0.8], at as f32 / 3.0))
            .collect();
    }
    material
}

/// A clip narrowed, filled through with `material`, and widened back: every
/// stencil role, the mask drawn with `Src` as a canvas draws it.
fn clipped_with(material: Material) -> Batch {
    let mut batch = Batch::new();
    let mut push = |verts: &[[f32; 2]; 4], material, blend, stencil| {
        batch
            .push_with(
                verts,
                &QUAD,
                material,
                ColorFilter::None,
                blend,
                None,
                stencil,
            )
            .expect("push");
    };
    let mask = || Material::solid([1.0; 4]);
    push(&INNER, mask(), BlendMode::Src, ClipState::narrow(0));
    push(&FULL, material, BlendMode::SrcOver, ClipState::content(1));
    push(&INNER, mask(), BlendMode::Src, ClipState::widen(1));
    batch
}

fn clipped() -> Batch {
    clipped_with(Material::solid(HALF_RED))
}

/// A material of the gradient variant: linear, two stops, clamped.
fn gradient() -> Material {
    Material::LinearGradient {
        axis: [1.0, 0.0],
        to_local: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        stops: vec![Stop::new(HALF_RED, 0.0), Stop::new([0.0; 4], 1.0)],
        ramp: None,
        tile: TileMode::Clamp,
    }
}

/// A material of the shape variant: an ellipse, filled.
fn ellipse() -> Material {
    Material::Ellipse {
        color: HALF_RED,
        half_size: [0.5, 0.5],
        to_local: Default::default(),
        stroke: 0.0,
    }
}

fn render(ctx: &mut VulkanContext, batch: &Batch, samples: u32) -> Vec<u8> {
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
        .expect("texture");
    ctx.submit_batch(
        &mut target,
        batch,
        PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]).with_samples(samples),
    )
    .expect("submit");
    let pixels = ctx.read_texture(&mut target).expect("readback");
    ctx.destroy_texture(target);
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "validation errors: {errors:?}");
    pixels
}

/// Every frame the tests draw, at one sample and at four.
fn frames(ctx: &mut VulkanContext) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for samples in [1, 4] {
        out.push(render(ctx, &plain(), samples));
        out.push(render(ctx, &clipped(), samples));
        for count in 2..=4 {
            let gradient = gradient_of(count);
            out.push(render(ctx, &clipped_with(gradient.clone()), samples));
            let mut plain = Batch::new();
            plain
                .push(&INNER, &QUAD, gradient, BlendMode::SrcOver)
                .expect("push");
            out.push(render(ctx, &plain, samples));
        }
    }
    out
}

#[test]
fn a_prepared_context_builds_nothing_for_a_first_frame() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: no four-sample rendering");
        return;
    }
    assert_eq!(ctx.pipeline_count(), 0);
    ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare");
    // Source-over at one and four samples for one color, the core and the
    // gradients, those of two stops and the others, with no stencil and with
    // one, and the two a clip's mask is drawn with.
    assert_eq!(ctx.pipeline_count(), 20);
    frames(&mut ctx);
    assert_eq!(
        ctx.pipeline_count(),
        20,
        "a first frame built a pipeline prepare_pipelines should have"
    );
}

#[test]
fn a_prepared_variant_builds_nothing_for_its_first_draw() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: no four-sample rendering");
        return;
    }
    ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare");
    let shape = ShaderVariant {
        material: MaterialVariant::Shape,
        ..ShaderVariant::CORE
    };
    ctx.prepare_variant(PixelFormat::Rgba8Unorm, 4, shape)
        .expect("prepare the variant");
    // The variant's source-over at one and four samples, with a stencil and
    // without: four more. A mask has no variant, and was built above.
    assert_eq!(ctx.pipeline_count(), 24);
    ctx.prepare_variant(PixelFormat::Rgba8Unorm, 4, shape)
        .expect("prepare it again");
    assert_eq!(ctx.pipeline_count(), 24);
    for samples in [1, 4] {
        let mut plain = Batch::new();
        plain
            .push(&INNER, &QUAD, ellipse(), BlendMode::SrcOver)
            .expect("push");
        render(&mut ctx, &plain, samples);
        render(&mut ctx, &clipped_with(ellipse()), samples);
    }
    assert_eq!(
        ctx.pipeline_count(),
        24,
        "a shape's first draw built a pipeline prepare_variant should have"
    );

    // A caller's program is built by the draw that names it.
    let runtime = ShaderVariant {
        material: MaterialVariant::Runtime,
        ..ShaderVariant::CORE
    };
    assert!(ctx
        .prepare_variant(PixelFormat::Rgba8Unorm, 4, runtime)
        .is_err());
    assert_eq!(ctx.pipeline_count(), 24);
}

/// One pipeline at a time, and each the one its draw wants.
#[test]
fn a_variant_is_prepared_one_pipeline_at_a_time() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: no four-sample rendering");
        return;
    }
    // Not the masks a clip draws with, which have no variant.
    ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare");
    let shape = ShaderVariant {
        material: MaterialVariant::Shape,
        ..ShaderVariant::CORE
    };
    let mut count = ctx.pipeline_count();
    for samples in [4, 1] {
        for clipped in [false, true] {
            for again in [false, true] {
                ctx.prepare_variant_at(PixelFormat::Rgba8Unorm, samples, clipped, shape)
                    .expect("prepare one");
                count += usize::from(!again);
                assert_eq!(ctx.pipeline_count(), count);
            }
            let batch = if clipped {
                clipped_with(ellipse())
            } else {
                let mut plain = Batch::new();
                plain
                    .push(&INNER, &QUAD, ellipse(), BlendMode::SrcOver)
                    .expect("push");
                plain
            };
            render(&mut ctx, &batch, samples);
            assert_eq!(
                ctx.pipeline_count(),
                count,
                "the draw at {samples} samples, clipped {clipped}, built its own"
            );
        }
    }
    // Which together are what `prepare_variant` builds.
    ctx.prepare_variant(PixelFormat::Rgba8Unorm, 4, shape)
        .expect("prepare the variant");
    assert_eq!(ctx.pipeline_count(), count);

    let runtime = ShaderVariant {
        material: MaterialVariant::Runtime,
        ..ShaderVariant::CORE
    };
    for (samples, shader) in [(4, runtime), (3, shape), (0, shape), (128, shape)] {
        assert!(ctx
            .prepare_variant_at(PixelFormat::Rgba8Unorm, samples, false, shader)
            .is_err());
    }
    assert_eq!(ctx.pipeline_count(), count);
}

/// A clip narrowed, filled through by `blend` reading what is under it from
/// slot 0, and widened back: a canvas's advanced draw on a device whose blend
/// unit has no advanced modes.
fn clipped_reading_destination(blend: BlendMode) -> Batch {
    let mut batch = Batch::new();
    let mask = || Material::solid([1.0; 4]);
    batch
        .push_with(
            &INNER,
            &QUAD,
            mask(),
            ColorFilter::None,
            BlendMode::Src,
            None,
            ClipState::narrow(0),
        )
        .expect("push");
    batch.read_destination_from(0);
    batch
        .push_with(
            &FULL,
            &QUAD,
            Material::solid(HALF_RED),
            ColorFilter::None,
            blend,
            None,
            ClipState::content(1),
        )
        .expect("push");
    batch.forget_destination();
    batch
        .push_with(
            &INNER,
            &QUAD,
            mask(),
            ColorFilter::None,
            BlendMode::Src,
            None,
            ClipState::widen(1),
        )
        .expect("push");
    batch
}

#[test]
fn a_prepared_destination_read_builds_nothing_for_its_first_draw() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: no four-sample rendering");
        return;
    }
    ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare");
    let reads = ShaderVariant {
        reads_destination: true,
        ..ShaderVariant::ONE_COLOR
    };
    ctx.prepare_variant(PixelFormat::Rgba8Unorm, 4, reads)
        .expect("prepare the variant");
    // The variant's `Src` and source-over at one and four samples, with a
    // stencil and without: eight more for each advanced mode, whose shaders
    // hold that mode alone.
    let prepared = 20 + 8 * reads.blends(ctx.capabilities()).len();
    assert_eq!(ctx.pipeline_count(), prepared);
    let mut under = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
        .expect("texture");
    ctx.write_texture(
        &mut under,
        &vec![128; (SIZE.width * SIZE.height * 4) as usize],
    )
    .expect("write");
    // Two advanced modes, each with a pipeline of its own.
    for blend in [BlendMode::Multiply, BlendMode::ColorBurn] {
        for samples in [1, 4] {
            let mut plain = Batch::new();
            plain.read_destination_from(0);
            plain
                .push(&INNER, &QUAD, Material::solid(HALF_RED), blend)
                .expect("push");
            for batch in [plain, clipped_reading_destination(blend)] {
                let mut target = ctx
                    .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
                    .expect("texture");
                ctx.submit_batch_textured(
                    &mut target,
                    &batch,
                    PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]).with_samples(samples),
                    &[&under],
                )
                .expect("submit");
                ctx.destroy_texture(target);
            }
        }
    }
    ctx.destroy_texture(under);
    assert_clean_of_errors(&ctx);
    assert_eq!(
        ctx.pipeline_count(),
        prepared,
        "a destination read's first draw built a pipeline prepare_variant should have"
    );
}

/// One mode prepared is two pipelines, and a draw in it then builds none:
/// where the device gets mixed factors wrong as well, whose modes
/// `prepare_variant` builds there too.
#[test]
fn a_prepared_blend_builds_nothing_for_its_first_draw() {
    use emblema_hal::workarounds::{Setting, Workaround, Workarounds};
    let Ok(mut ctx) = VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        workarounds: Workarounds::default().set(Workaround::AvoidMixedBlendFactors, Setting::On),
        ..Default::default()
    }) else {
        eprintln!("skipping: no Vulkan context");
        return;
    };
    let format = PixelFormat::Rgba8Unorm;
    let modes = [BlendMode::Overlay, BlendMode::Xor];
    // Reading the destination is what the call is for: not asked for here.
    for mode in modes.into_iter().chain(modes) {
        ctx.prepare_blend(format, 1, false, ShaderVariant::ONE_COLOR, mode)
            .expect("prepare a mode");
    }
    assert_eq!(ctx.pipeline_count(), 4);
    let under = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, format))
        .expect("texture");
    let draw = |ctx: &mut VulkanContext| {
        for mode in modes {
            let mut batch = Batch::new();
            batch.read_destination_from(0);
            batch
                .push(&INNER, &QUAD, Material::solid(HALF_RED), mode)
                .expect("push");
            let mut target = ctx
                .create_texture(&TextureDescriptor::offscreen(SIZE, format))
                .expect("texture");
            ctx.submit_batch_textured(
                &mut target,
                &batch,
                PassDescriptor::clear([0.0; 4]),
                &[&under],
            )
            .expect("submit");
            ctx.destroy_texture(target);
        }
    };
    draw(&mut ctx);
    assert_eq!(ctx.pipeline_count(), 4, "a prepared mode's draw built one");
    let reads = ShaderVariant {
        reads_destination: true,
        ..ShaderVariant::ONE_COLOR
    };
    ctx.prepare_variant_at(format, 1, false, reads)
        .expect("prepare them all");
    let decided = !ctx.capabilities().mixed_blend_factors;
    if decided {
        assert_eq!(ctx.pipeline_count(), 2 * (BlendMode::ADVANCED.len() + 3));
    }
    draw(&mut ctx);
    ctx.destroy_texture(under);
    assert_clean_of_errors(&ctx);
}

/// No validation error, the context's whole life.
fn assert_clean_of_errors(ctx: &VulkanContext) {
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "validation errors: {errors:?}");
}

#[test]
fn a_prepared_context_draws_what_an_unprepared_one_does() {
    let Some(mut cold) = context() else { return };
    let Some(mut warm) = context() else { return };
    if !cold.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: no four-sample rendering");
        return;
    }
    warm.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare");
    assert_eq!(frames(&mut warm), frames(&mut cold));
}

/// A gradient of two stops is drawn by a pipeline of its own, and those of
/// three and four by one: with a single one for all, each pixel of the first
/// would pay for the others, and the picture would not say so.
#[test]
fn a_gradient_of_two_stops_has_its_own_pipeline() {
    let Some(mut ctx) = context() else { return };
    for (count, wanted) in [(2, 1), (3, 2), (4, 2), (2, 2)] {
        let mut batch = Batch::new();
        batch
            .push(&INNER, &QUAD, gradient_of(count), BlendMode::SrcOver)
            .expect("push");
        render(&mut ctx, &batch, 1);
        assert_eq!(ctx.pipeline_count(), wanted, "{count} stops");
    }
}

#[test]
fn preparing_again_builds_nothing_more() {
    let Some(mut ctx) = context() else { return };
    ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 1)
        .expect("prepare");
    // One sample only: four with no stencil, and six with.
    assert_eq!(ctx.pipeline_count(), 10);
    ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 1)
        .expect("prepare again");
    assert_eq!(ctx.pipeline_count(), 10);
}

#[test]
fn an_unusable_sample_count_is_refused_and_builds_nothing() {
    let Some(mut ctx) = context() else { return };
    assert!(ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 3).is_err());
    assert!(ctx.prepare_pipelines(PixelFormat::Rgba8Unorm, 128).is_err());
    assert_eq!(ctx.pipeline_count(), 0);
}

/// No validation message at or above a warning, the context's whole life,
/// leaving out the layer errors the context excuses on this device (#336).
/// Those are kept as warnings that begin with [`EXCUSED`] and say why, and
/// they come from the device's reported limits, not from anything here.
fn assert_clean(ctx: &VulkanContext) {
    let bad: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity >= ValidationSeverity::Warning)
        .filter(|m| !m.message.starts_with(EXCUSED))
        .collect();
    assert!(bad.is_empty(), "validation: {bad:?}");
}

#[test]
fn what_the_driver_compiled_is_taken_by_a_later_context() {
    let Some(mut first) = context() else { return };
    assert!(
        first.pipeline_cache_data().expect("data").is_empty(),
        "a context that built nothing has nothing to keep"
    );
    first
        .prepare_pipelines(PixelFormat::Rgba8Unorm, 1)
        .expect("prepare");
    let saved = first.pipeline_cache_data().expect("data");
    assert!(!saved.is_empty());
    let drawn = render(&mut first, &plain(), 1);
    assert_clean(&first);

    let Some(mut second) = context() else { return };
    let taken = second.load_pipeline_cache(&saved).expect("load");
    // A driver that keeps nothing says so with less than a header (lavapipe
    // gives 20 bytes), and that is not a cache to hand back to it.
    assert_eq!(taken, saved.len() >= 32, "{} bytes", saved.len());
    // Loaded is not built: the pipelines are still made, from what was kept.
    assert_eq!(second.pipeline_count(), 0);
    assert_eq!(render(&mut second, &plain(), 1), drawn);
    assert_clean(&second);
}

#[test]
fn what_is_not_this_device_s_cache_is_left_alone() {
    let Some(mut first) = context() else { return };
    first
        .prepare_pipelines(PixelFormat::Rgba8Unorm, 1)
        .expect("prepare");
    let saved = first.pipeline_cache_data().expect("data");
    let drawn = render(&mut first, &plain(), 1);

    if saved.len() < 32 {
        eprintln!("skipping: this driver keeps no pipeline cache");
        return;
    }
    let Some(mut ctx) = context() else { return };
    assert!(!ctx.load_pipeline_cache(&[]).expect("empty"));
    assert!(!ctx.load_pipeline_cache(&[0xff; 31]).expect("short"));
    assert!(!ctx.load_pipeline_cache(&[0xff; 4096]).expect("noise"));
    // Another build of the driver: its UUID differs.
    let mut other = saved.clone();
    other[16] ^= 0xff;
    assert!(!ctx.load_pipeline_cache(&other).expect("another driver"));
    // Another device.
    let mut other = saved;
    other[12] ^= 0xff;
    assert!(!ctx.load_pipeline_cache(&other).expect("another device"));
    // Nothing refused has been handed to the driver, and it draws as before.
    assert_eq!(render(&mut ctx, &plain(), 1), drawn);
    assert_clean(&ctx);
}
