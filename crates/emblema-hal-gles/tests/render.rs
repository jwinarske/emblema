//! Offscreen rendering on the GLES backend.
//!
//! The assertions here are deliberately the same shape as the Vulkan ones —
//! exact pixel positions, exact channel values, computed blend results — so a
//! divergence between the backends shows up as a specific failing property
//! rather than as two suites that merely happen to pass.

use emblema_hal::{
    Batch, BlendMode, ClipState, ColorFilter, Extent2D, Material, MaterialVariant, PassDescriptor,
    PixelFormat, ShaderVariant, Stop, TextureDescriptor, TileMode, Vertex,
};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesTexture};

const SIZE: u32 = 32;
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn context() -> Option<GlesValidated> {
    match GlesValidated::new(DisplayTarget::Surfaceless) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            eprintln!("skipping: no usable GLES context ({e})");
            None
        }
    }
}

fn target(ctx: &mut GlesValidated) -> GlesTexture {
    ctx.create_texture(&TextureDescriptor::offscreen(
        Extent2D::new(SIZE, SIZE),
        PixelFormat::Rgba8Unorm,
    ))
    .expect("texture")
}

const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

/// A quad covering a horizontal band of clip space.
fn band(y0: f32, y1: f32) -> [[f32; 2]; 4] {
    [[-1.0, y0], [1.0, y0], [1.0, y1], [-1.0, y1]]
}

fn render(ctx: &mut GlesValidated, batch: &Batch) -> Vec<u8> {
    let mut tex = target(ctx);
    ctx.submit_batch(&mut tex, batch, PassDescriptor::clear(BLACK))
        .expect("submit");
    let pixels = ctx.read_texture(&mut tex).expect("readback");
    ctx.destroy_texture(tex);
    pixels
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIZE + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

#[test]
fn a_full_quad_covers_the_target_in_the_paint_color() {
    let Some(mut ctx) = context() else { return };
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    let pixels = render(&mut ctx, &batch);

    assert!(
        pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]),
        "expected a solid red target"
    );
}

#[test]
fn each_channel_of_the_paint_arrives_independently() {
    let Some(mut ctx) = context() else { return };
    // The paint reaches the shader through a lowered uniform rather than a push
    // constant, so this checks the lowering as much as the draw.
    for (color, expected) in [
        ([1.0, 0.0, 0.0, 1.0], [255, 0, 0, 255]),
        ([0.0, 1.0, 0.0, 1.0], [0, 255, 0, 255]),
        ([0.0, 0.0, 1.0, 1.0], [0, 0, 255, 255]),
    ] {
        let mut batch = Batch::new();
        batch
            .push(&FULL, &QUAD, Material::solid(color), BlendMode::Src)
            .expect("push");
        let pixels = render(&mut ctx, &batch);
        assert_eq!(pixel(&pixels, 4, 4), expected, "for {color:?}");
    }
}

#[test]
fn clip_space_follows_the_wgsl_convention_with_y_up() {
    let Some(mut ctx) = context() else { return };
    // Clip Y in [-1, 0] is the lower half under the WGSL convention, so it must
    // land at the bottom of the image, which is exactly what the Vulkan backend
    // asserts. Framebuffer origins differ between the two APIs and the shader
    // translator cancels the difference, so no correction is applied on
    // readback; adding one would mirror the image, which this catches.
    let mut batch = Batch::new();
    batch
        .push(
            &band(-1.0, 0.0),
            &QUAD,
            Material::solid([1.0, 1.0, 1.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    let pixels = render(&mut ctx, &batch);

    assert_eq!(pixel(&pixels, SIZE / 2, SIZE - 2)[0], 255, "bottom covered");
    assert_eq!(pixel(&pixels, SIZE / 2, 2)[0], 0, "top untouched");
}

#[test]
fn source_over_blends_against_what_is_already_there() {
    let Some(mut ctx) = context() else { return };
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([0.0, 0.0, 1.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 0.5]),
            BlendMode::SrcOver,
        )
        .expect("push");
    let pixels = render(&mut ctx, &batch);

    // The same arithmetic the Vulkan backend is held to: premultiplied source
    // over opaque blue gives half red, half blue, opaque.
    let got = pixel(&pixels, SIZE / 2, SIZE / 2);
    for (channel, want) in got.iter().zip([128u8, 0, 128, 255]) {
        assert!(
            (*channel as i32 - want as i32).abs() <= 1,
            "got {got:?}, expected about [128, 0, 128, 255]"
        );
    }
}

#[test]
fn draws_within_a_batch_keep_their_order() {
    let Some(mut ctx) = context() else { return };
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    batch
        .push(
            &band(-1.0, 0.0),
            &QUAD,
            Material::solid([0.0, 1.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    let pixels = render(&mut ctx, &batch);

    // Second draw wins where they overlap, first survives where they do not.
    assert_eq!(pixel(&pixels, SIZE / 2, SIZE - 2), [0, 255, 0, 255]);
    assert_eq!(pixel(&pixels, SIZE / 2, 2), [255, 0, 0, 255]);
}

#[test]
fn index_offsets_address_each_draw_correctly() {
    let Some(mut ctx) = context() else { return };
    // Every draw after the first is offset into shared buffers, and GL takes
    // that offset in bytes rather than in indices. Getting the unit wrong draws
    // the first shape repeatedly, which two differently placed bands catch.
    let mut batch = Batch::new();
    batch
        .push(
            &band(-1.0, -0.5),
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    batch
        .push(
            &band(0.5, 1.0),
            &QUAD,
            Material::solid([0.0, 1.0, 0.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    let pixels = render(&mut ctx, &batch);

    assert_eq!(
        pixel(&pixels, SIZE / 2, SIZE - 2),
        [255, 0, 0, 255],
        "first"
    );
    assert_eq!(pixel(&pixels, SIZE / 2, 1), [0, 255, 0, 255], "second");
    // And the middle stays as cleared, or the two draws overlapped.
    assert_eq!(pixel(&pixels, SIZE / 2, SIZE / 2), [0, 0, 0, 255], "middle");
}

/// `glTexStorage2D` answers more levels than the size has with an error and
/// leaves the texture without storage; refused before it, with the count.
#[test]
fn more_mip_levels_than_the_size_has_are_refused_before_the_driver() {
    let Some(mut ctx) = context() else { return };
    let mut desc = TextureDescriptor::mipmapped(Extent2D::new(1080, 1920), PixelFormat::Rgba8Unorm);
    assert_eq!(desc.mip_levels, 11);
    let whole = ctx.create_texture(&desc).expect("a complete chain");
    ctx.destroy_texture(whole);
    desc.mip_levels = 12;
    match ctx.create_texture(&desc) {
        Err(emblema_hal::Error::LimitExceeded {
            requested, limit, ..
        }) => assert_eq!((requested, limit), (12, 11)),
        other => panic!("expected LimitExceeded, got {other:?}", other = other.err()),
    }
}

#[test]
fn an_empty_batch_still_clears() {
    let Some(mut ctx) = context() else { return };
    let batch = Batch::new();
    let mut tex = target(&mut ctx);
    ctx.submit_batch(
        &mut tex,
        &batch,
        PassDescriptor::clear([0.0, 0.0, 1.0, 1.0]),
    )
    .expect("submit");
    let pixels = ctx.read_texture(&mut tex).expect("readback");
    ctx.destroy_texture(tex);
    assert_eq!(pixel(&pixels, 0, 0), [0, 0, 255, 255]);
}

/// A triangle with a shallow edge, so partial coverage is measurable.
///
/// Not 45 degrees: sample patterns are symmetric about the diagonal, so an
/// exactly diagonal edge yields only zero, half, or full coverage no matter how
/// many samples are taken.
const SHALLOW: [[f32; 2]; 3] = [[-1.0, -1.0], [1.0, -1.0], [-1.0, 0.35]];

fn render_at(ctx: &mut GlesValidated, samples: u32) -> Vec<u8> {
    let mut batch = Batch::new();
    batch
        .push(
            &SHALLOW,
            &[0, 1, 2],
            Material::solid([1.0, 1.0, 1.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    let mut tex = target(ctx);
    ctx.submit_batch(
        &mut tex,
        &batch,
        PassDescriptor::clear(BLACK).with_samples(samples),
    )
    .expect("submit");
    let pixels = ctx.read_texture(&mut tex).expect("readback");
    ctx.destroy_texture(tex);
    pixels
}

fn partial_coverage(pixels: &[u8]) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|p| p[0] > 0 && p[0] < 255)
        .count()
}

#[test]
fn multisampling_produces_partial_coverage_along_the_edge() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: 4x not supported");
        return;
    }
    assert_eq!(partial_coverage(&render_at(&mut ctx, 1)), 0, "aliased");
    let partial = partial_coverage(&render_at(&mut ctx, 4));
    assert!(
        partial >= SIZE as usize / 2,
        "expected partial coverage along the edge, got {partial} pixels"
    );
}

#[test]
fn every_advertised_sample_count_is_one_the_driver_honors() {
    let Some(mut ctx) = context() else { return };
    // `RenderbufferStorageMultisample` rounds an unsupported request up to the
    // next count the format supports and reports no error, so a capability mask
    // that guesses is not caught by anything a rendered pixel could show: the
    // image is correct and costs twice what was budgeted.
    //
    // The mask used to be built by taking every power of two up to
    // `MAX_SAMPLES`. Both drivers available here contradict that -- llvmpipe
    // has no 2x and radeonsi no 1x multisample -- so this asks the backend to
    // actually allocate at every count it advertises. It fails on a mask that
    // claims a count the driver would silently substitute.
    let advertised: Vec<u32> = [1u32, 2, 4, 8, 16]
        .into_iter()
        .filter(|n| ctx.capabilities().sample_counts.supports(*n))
        .collect();
    assert!(
        advertised.contains(&1),
        "single-sampled should always be available, got {advertised:?}"
    );
    for samples in advertised {
        let pixels = render_at(&mut ctx, samples);
        assert_eq!(
            pixels.len(),
            (SIZE * SIZE * 4) as usize,
            "{samples}x did not render a full target"
        );
    }
}

#[test]
fn the_requested_sample_count_is_actually_used() {
    let Some(mut ctx) = context() else { return };
    // Resolving N samples yields at most N+1 distinct levels, so rendering at a
    // lower count than requested shows up as too few levels. The resolve here
    // is a blit rather than a render-pass attachment, so this checks a
    // genuinely different mechanism from the Vulkan side.
    //
    // The upper bound holds only because the backend refuses a pass whose
    // realized sample count differs from the requested one. Without that it is
    // not a property GLES offers: a driver may allocate more samples than it
    // was asked for, and llvmpipe does, which made this fail there.
    let mut seen = Vec::new();
    for samples in [1u32, 2, 4] {
        if !ctx.capabilities().sample_counts.supports(samples) {
            continue;
        }
        let pixels = render_at(&mut ctx, samples);
        let levels = pixels
            .chunks_exact(4)
            .map(|p| p[0])
            .collect::<std::collections::BTreeSet<u8>>()
            .len();
        assert!(
            levels <= samples as usize + 1,
            "{samples}x produced {levels} levels, more than resolving {samples} samples allows"
        );
        seen.push((samples, levels));
    }
    let best = seen.last().copied().expect("at least one count");
    assert!(best.1 > 2, "{}x produced only {} levels", best.0, best.1);
}

#[test]
fn a_multisampled_pass_that_would_preserve_is_refused() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        return;
    }
    let mut batch = Batch::new();
    batch
        .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
        .expect("push");
    let mut tex = target(&mut ctx);
    // Blitting single-sample into multisample is not legal, so there is no way
    // to seed the buffer with what the target held. The Vulkan backend refuses
    // for the same reason, which makes this a property of the technique rather
    // than of one backend.
    let result = ctx.submit_batch(&mut tex, &batch, PassDescriptor::preserve().with_samples(4));
    assert!(result.is_err());
    ctx.destroy_texture(tex);
}

#[test]
fn an_unsupported_sample_count_is_refused() {
    let Some(mut ctx) = context() else { return };
    let mut batch = Batch::new();
    batch
        .push(&FULL, &QUAD, Material::solid([1.0; 4]), BlendMode::Src)
        .expect("push");
    let mut tex = target(&mut ctx);
    for samples in [3u32, 128] {
        let result = ctx.submit_batch(
            &mut tex,
            &batch,
            PassDescriptor::clear(BLACK).with_samples(samples),
        );
        assert!(result.is_err(), "{samples}x should be refused");
    }
    ctx.destroy_texture(tex);
}

#[test]
fn textures_can_be_created_and_destroyed_repeatedly() {
    let Some(mut ctx) = context() else { return };
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([0.0, 1.0, 1.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");
    for i in 0..16 {
        let pixels = render(&mut ctx, &batch);
        assert_eq!(pixel(&pixels, 0, 0), [0, 255, 255, 255], "iteration {i}");
    }
}

/// A multisampled pass that preserves is refused, and the refusal is useful.
///
/// Both backends decline this. Vulkan's suite has said so for as long as the
/// refusal has existed; this backend's did not, and neither checked what the
/// refusal actually said -- which is how the message came to describe only the
/// operation it could not perform. A caller meets it through the front door,
/// antialiasing being on by default, a fresh canvas having no background and a
/// stroked line having only triangles, so what the message names is the whole
/// of what they have to go on.
///
/// The restriction belongs to the technique rather than to either backend, so
/// the Vulkan suite asserts the same property in the same shape.
#[test]
fn a_multisampled_pass_that_preserves_is_refused_with_both_remedies_named() {
    let Some(mut ctx) = context() else { return };
    if !ctx.capabilities().sample_counts.supports(4) {
        eprintln!("skipping: 4x not supported");
        return;
    }
    let mut tex = target(&mut ctx);
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::solid([1.0, 1.0, 1.0, 1.0]),
            BlendMode::Src,
        )
        .expect("push");

    let outcome = ctx.submit_batch(
        &mut tex,
        &batch,
        PassDescriptor {
            clear: None,
            samples: 4,
            viewport: None,
        },
    );
    let Err(emblema_hal::Error::Unsupported(message)) = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(
        message.contains("clear color") && message.contains("one sample"),
        "the refusal names neither remedy: {message}"
    );

    // Each remedy on its own, so neither is merely mentioned.
    ctx.submit_batch(
        &mut tex,
        &batch,
        PassDescriptor {
            clear: Some(BLACK),
            samples: 4,
            viewport: None,
        },
    )
    .expect("clearing makes it drawable");
    ctx.submit_batch(
        &mut tex,
        &batch,
        PassDescriptor {
            clear: None,
            samples: 1,
            viewport: None,
        },
    )
    .expect("one sample makes it drawable");
    ctx.destroy_texture(tex);
}

#[test]
fn a_prepared_context_draws_what_an_unprepared_one_does() {
    // Two programs serve every draw here, so preparing links them and nothing
    // else; what it must not do is leave state a first draw then trips over.
    let Some(mut cold) = context() else { return };
    let Some(mut warm) = context() else { return };
    warm.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare");
    warm.prepare_pipelines(PixelFormat::Rgba8Unorm, 4)
        .expect("prepare again");
    // One more variant linked ahead, twice, and a caller's program refused.
    let shape = ShaderVariant {
        material: MaterialVariant::Shape,
        ..ShaderVariant::CORE
    };
    warm.prepare_variant(PixelFormat::Rgba8Unorm, 4, shape)
        .expect("prepare a variant");
    warm.prepare_variant(PixelFormat::Rgba8Unorm, 4, shape)
        .expect("prepare it again");
    warm.prepare_variant_at(PixelFormat::Rgba8Unorm, 4, true, shape)
        .expect("prepare a part of it");
    let runtime = ShaderVariant {
        material: MaterialVariant::Runtime,
        ..ShaderVariant::CORE
    };
    assert!(warm
        .prepare_variant(PixelFormat::Rgba8Unorm, 4, runtime)
        .is_err());
    let mut batch = Batch::new();
    batch
        .push(
            &band(-0.5, 0.5),
            &QUAD,
            Material::solid([1.0, 0.0, 0.0, 0.5]),
            BlendMode::SrcOver,
        )
        .expect("push");
    for gradient in clamped_gradients() {
        batch
            .push(&band(-0.9, 0.2), &QUAD, gradient, BlendMode::SrcOver)
            .expect("push");
    }
    assert_eq!(render(&mut warm, &batch), render(&mut cold, &batch));
}

/// Gradients of two to four stops, linear and radial, whose parameter runs
/// past both ends of the target.
fn clamped_gradients() -> Vec<Material> {
    let colors = [
        [0.9, 0.3, 0.1, 0.8],
        [0.1, 0.6, 0.9, 0.4],
        [0.2, 0.9, 0.3, 1.0],
        [0.7, 0.1, 0.8, 0.0],
    ];
    // Uneven, and not at zero and one, so a segment read with its neighbor's
    // offsets or colors shows, and so does a color not held past an end.
    // Then two stops in one place, and stops out of order.
    let offsets: [&[f32]; 5] = [
        &[0.2, 0.8],
        &[0.1, 0.3, 0.9],
        &[0.1, 0.25, 0.7, 0.9],
        &[0.1, 0.5013, 0.5013, 0.9],
        &[0.6, 0.3, 0.8, 0.5],
    ];
    // Turned and off center, and wide enough to pass one on every side.
    let to_local = [1.4, 0.3, 0.0, 0.0, -0.2, 1.2, 0.0, 0.0, 0.1, -0.2, 1.0, 0.0];
    let mut out = Vec::new();
    for offsets in offsets {
        let stops: Vec<Stop> = colors
            .iter()
            .zip(offsets)
            .map(|(&color, &offset)| Stop::new(color, offset))
            .collect();
        out.push(Material::LinearGradient {
            axis: [0.9, 0.5],
            to_local,
            stops: stops.clone(),
            ramp: None,
            tile: TileMode::Clamp,
        });
        out.push(Material::RadialGradient {
            to_local,
            stops,
            ramp: None,
            tile: TileMode::Clamp,
        });
    }
    out
}

/// The gradient shader and the core draw one gradient alike.
///
/// The commonest gradients have a shader of their own (`simple_gradient` in
/// solid.wgsl), which states the core's arithmetic again without its branches,
/// and the dither with it. A gradient read at texture coordinates is still the
/// core's, so one read at coordinates that are the fragment's own position is
/// the same picture by the other route. Within one level, because two drivers'
/// compilers may round the two differently: the dither alone moves a color by
/// up to two.
#[test]
fn the_gradient_shader_draws_what_the_core_does() {
    let Some(mut ctx) = context() else { return };
    for material in clamped_gradients() {
        let draw = |at_coordinates: bool| {
            let vertices = FULL.map(|p| Vertex {
                uv: p,
                ..Vertex::at(p)
            });
            let mut batch = Batch::new();
            batch
                .push_mesh_tinted(
                    &vertices,
                    &QUAD,
                    material.clone(),
                    ColorFilter::None,
                    BlendMode::SrcOver,
                    None,
                    ClipState::default(),
                    BlendMode::Modulate,
                    1.0,
                    at_coordinates,
                )
                .expect("push");
            let wanted = if at_coordinates {
                MaterialVariant::Core
            } else {
                MaterialVariant::Gradient
            };
            assert_eq!(batch.draws()[0].shader_variant().material, wanted);
            batch
        };
        let own = render(&mut ctx, &draw(false));
        let core = render(&mut ctx, &draw(true));
        let apart = own.iter().zip(&core).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(apart <= Some(1), "{apart:?} levels apart for {material:?}");
        // Rounding reaches a value here and there; a wrong bit in the dither
        // moves many by that same one level.
        let differ = own.iter().zip(&core).filter(|(a, b)| a != b).count();
        assert!(
            differ * 50 <= own.len(),
            "{differ} of {} values differ for {material:?}",
            own.len()
        );
        // Something was drawn, and it is not one color.
        assert!(own.chunks(4).any(|p| p != &own[..4]), "{material:?}");
    }
}
