//! A caller's fragment program, on both backends.
//!
//! The picture is the point but not the reason. A runtime effect is a pipeline
//! built at run time from a module this renderer did not know about, and the
//! two backends build one by quite different means: a Vulkan pipeline from
//! SPIR-V, keyed alongside the blend mode and sample count, against a GL
//! program linked from source and bound like any other state. Both have to
//! reach the same picture from the same effect, which is what says the
//! interface is the interface rather than one backend's habit.

use emblema_hal::workarounds::{Reason, Setting, Workaround, Workarounds};
use emblema_hal::{
    Batch, BlendMode, Extent2D, Hal, HalContext, Material, PassDescriptor, PixelFormat,
    RuntimeProgram, TextureDescriptor,
};
use emblema_hal_gles::GlesConfig;
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

/// The identity, as a runtime effect's mapping is packed: for a draw whose
/// program does not read its position, which is every one here.
const NO_MAPPING: [f32; 12] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0,
];

const SIZE: Extent2D = Extent2D {
    width: 32,
    height: 32,
};
const FULL: [[f32; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

fn program() -> RuntimeProgram {
    RuntimeProgram {
        spirv: emblema_shaders::EFFECT_SPV.to_vec(),
        glsl_es: emblema_shaders::EFFECT_FS_GLSL.to_string(),
    }
}

fn uniforms(threshold: f32) -> Vec<f32> {
    let mut out = vec![0.0; emblema_hal::RUNTIME_FLOATS];
    out[0..4].copy_from_slice(&[1.0, 0.0, 0.0, 1.0]);
    out[4..8].copy_from_slice(&[0.0, 0.0, 1.0, 1.0]);
    out[20] = threshold;
    out
}

fn render<H: Hal>(ctx: &mut H::Context, id: u32) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    let mut batch = Batch::new();
    batch
        .push(
            &FULL,
            &QUAD,
            Material::Runtime {
                program: id,
                uniforms: uniforms(0.25),
                to_local: NO_MAPPING,
                textures: [None; emblema_hal::MAX_EFFECT_TEXTURES],
                sampling: emblema_hal::Sampling::Linear,
            },
            BlendMode::Src,
        )
        .expect("push");
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
        .expect("target");
    ctx.submit_batch(
        &mut target,
        &batch,
        PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]),
    )
    .expect("submit");
    let pixels = ctx.read_texture(&mut target).expect("readback");
    ctx.destroy_texture(target);
    pixels
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIZE.width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

#[test]
fn the_same_effect_draws_the_same_picture_on_both_backends() {
    let mut ran = 0;
    let mut pictures: Vec<(&str, Vec<u8>)> = Vec::new();

    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        let id = ctx
            .register_program(&program())
            .expect("register on vulkan");
        pictures.push(("vulkan", render::<VulkanHal>(&mut ctx, id)));
        ran += 1;
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        let id = ctx.register_program(&program()).expect("register on gles");
        pictures.push(("gles", render::<GlesHal>(&mut ctx, id)));
        ran += 1;
    }
    if ran == 0 {
        eprintln!("skipping: no backend available");
        return;
    }

    for (backend, pixels) in &pictures {
        // A threshold of a quarter falls at pixel twenty of thirty-two.
        assert_eq!(
            pixel(pixels, 8, 16),
            [255, 0, 0, 255],
            "{backend}: left of the caller's split"
        );
        assert_eq!(
            pixel(pixels, 28, 16),
            [0, 0, 255, 255],
            "{backend}: right of it"
        );
    }

    if let [(_, a), (_, b)] = pictures.as_slice() {
        assert_eq!(a, b, "the two backends drew the same effect differently");
    }
}

/// An effect reading 1,552 floats from the effect block, its colors at the
/// block's two ends, at the threshold in its first float.
fn wide(threshold: f32, far: [f32; 4], near: [f32; 4]) -> Vec<f32> {
    let mut out = vec![0.0; emblema_hal::RUNTIME_FLOATS];
    out[0] = threshold;
    out[4..8].copy_from_slice(&near);
    out[emblema_hal::RUNTIME_FLOATS - 4..].copy_from_slice(&far);
    out
}

fn render_wide<H: Hal>(ctx: &mut H::Context, id: u32) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    // Two draws of the one program in one batch, each over half the target
    // and wholly left of its threshold, so each shows its own far end: what
    // each draw's own offset into the effect block reads.
    let left = [[-1.0, -1.0], [0.0, -1.0], [0.0, 1.0], [-1.0, 1.0]];
    let right = [[0.0, -1.0], [1.0, -1.0], [1.0, 1.0], [0.0, 1.0]];
    let mut batch = Batch::new();
    for (quad, far) in [(left, [0.0, 1.0, 0.0, 1.0]), (right, [1.0, 1.0, 0.0, 1.0])] {
        batch
            .push(
                &quad,
                &QUAD,
                Material::Runtime {
                    program: id,
                    uniforms: wide(2.0, far, [1.0, 0.0, 0.0, 1.0]),
                    to_local: NO_MAPPING,
                    textures: [None; emblema_hal::MAX_EFFECT_TEXTURES],
                    sampling: emblema_hal::Sampling::Linear,
                },
                BlendMode::Src,
            )
            .expect("push");
    }
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
        .expect("target");
    ctx.submit_batch(
        &mut target,
        &batch,
        PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]),
    )
    .expect("submit");
    let pixels = ctx.read_texture(&mut target).expect("readback");
    ctx.destroy_texture(target);
    pixels
}

fn wide_program() -> RuntimeProgram {
    RuntimeProgram {
        spirv: emblema_shaders::EFFECT_WIDE_SPV.to_vec(),
        glsl_es: emblema_shaders::EFFECT_WIDE_FS_GLSL.to_string(),
    }
}

#[test]
fn an_effect_reads_every_float_of_the_effect_block_on_both_backends() {
    let mut pictures: Vec<(&str, Vec<u8>)> = Vec::new();
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        let id = ctx
            .register_program(&wide_program())
            .expect("register on vulkan");
        pictures.push(("vulkan", render_wide::<VulkanHal>(&mut ctx, id)));
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        let id = ctx
            .register_program(&wide_program())
            .expect("register on gles");
        pictures.push(("gles", render_wide::<GlesHal>(&mut ctx, id)));
    }
    if pictures.is_empty() {
        eprintln!("skipping: no backend available");
        return;
    }
    for (backend, pixels) in &pictures {
        assert_eq!(
            pixel(pixels, 8, 16),
            [0, 255, 0, 255],
            "{backend}: the first draw's last floats"
        );
        assert_eq!(
            pixel(pixels, 24, 16),
            [255, 255, 0, 255],
            "{backend}: the second draw's"
        );
    }
}

/// Two draws of one program over the same two-texel texture, magnified across
/// the target: the half from clip y -1 to 0 asking for nearest reads, the
/// other for linear ones. Read back, the first is rows sixteen and down and the
/// second rows up to fifteen, on both backends.
///
/// One batch, so the two share every texture slot and differ only in the
/// sampler -- which on Vulkan is a second descriptor set for the same images,
/// and on GLES a sampler object bound for one draw and unbound for the next.
fn render_sampled<H: Hal>(ctx: &mut H::Context, id: u32) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    let mut source = ctx
        .create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(2, 1),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("source");
    ctx.write_texture(&mut source, &[255, 0, 0, 255, 0, 0, 255, 255])
        .expect("upload");
    // Opaque white, so the picture is the texture's own.
    let mut tint = vec![0.0; emblema_hal::RUNTIME_FLOATS];
    tint[0..4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);

    let near = [[-1.0, -1.0], [1.0, -1.0], [1.0, 0.0], [-1.0, 0.0]];
    let far = [[-1.0, 0.0], [1.0, 0.0], [1.0, 1.0], [-1.0, 1.0]];
    let mut batch = Batch::new();
    // Nearest first, so the linear draw after it shows the sampler was put
    // back rather than left bound.
    for (quad, sampling) in [
        (near, emblema_hal::Sampling::Nearest),
        (far, emblema_hal::Sampling::Linear),
    ] {
        batch
            .push(
                &quad,
                &QUAD,
                Material::Runtime {
                    program: id,
                    uniforms: tint.clone(),
                    to_local: NO_MAPPING,
                    textures: [Some(0), None, None, None],
                    sampling,
                },
                BlendMode::Src,
            )
            .expect("push");
    }
    let mut target = ctx
        .create_texture(&TextureDescriptor::offscreen(SIZE, PixelFormat::Rgba8Unorm))
        .expect("target");
    ctx.submit_batch_textured(
        &mut target,
        &batch,
        PassDescriptor::clear([0.0, 0.0, 0.0, 1.0]),
        &[&source],
    )
    .expect("submit");
    let pixels = ctx.read_texture(&mut target).expect("readback");
    ctx.destroy_texture(target);
    ctx.destroy_texture(source);
    pixels
}

fn image_program() -> RuntimeProgram {
    RuntimeProgram {
        spirv: emblema_shaders::EFFECT_IMAGE_SPV.to_vec(),
        glsl_es: emblema_shaders::EFFECT_IMAGE_FS_GLSL.to_string(),
    }
}

#[test]
fn a_program_reads_its_texture_through_the_sampling_it_asked_for() {
    // The program maps the target across the texture, so its two texels are
    // magnified sixteen times and the middle of the target falls between
    // them. Nearest reads one texel or the other there; linear blends them.
    let mut pictures: Vec<(&str, Vec<u8>)> = Vec::new();
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        let id = ctx
            .register_program(&image_program())
            .expect("register on vulkan");
        pictures.push(("vulkan", render_sampled::<VulkanHal>(&mut ctx, id)));
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        let id = ctx
            .register_program(&image_program())
            .expect("register on gles");
        pictures.push(("gles", render_sampled::<GlesHal>(&mut ctx, id)));
    }
    if pictures.is_empty() {
        eprintln!("skipping: no backend available");
        return;
    }
    for (backend, pixels) in &pictures {
        let red = |x, y| pixel(pixels, x, y)[0];
        // Either side of the middle, where linear has blended well away from
        // both texels and nearest has not blended at all.
        assert_eq!(red(13, 24), 255, "{backend}: nearest, left of the middle");
        assert_eq!(red(18, 24), 0, "{backend}: nearest, right of it");
        for x in [13, 18] {
            assert!(
                (40..=215).contains(&red(x, 8)),
                "{backend}: linear blends the two texels at {x}, read {}",
                red(x, 8)
            );
        }
    }
    // Exactly alike where nothing was filtered. Where it was, a byte apart is
    // each driver's own rounding of the same blend: lavapipe and Panfrost's GL
    // disagree by one in a few texels of the linear half.
    if let [(_, a), (_, b)] = pictures.as_slice() {
        let half = (SIZE.width * SIZE.height * 2) as usize;
        assert_eq!(
            a[half..],
            b[half..],
            "the two backends read the nearest half differently"
        );
        let apart = a[..half]
            .iter()
            .zip(&b[..half])
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        assert!(
            apart <= 2,
            "the two backends blended the linear half {apart} apart"
        );
    }
}

/// Each effect drawn by a context that keeps its uniform-block arrays live, as
/// one on a Vivante driver does, against one that compiles the caller's source
/// as given: the same bytes.
///
/// The rewrite adds reads on a branch no fragment takes, so nothing it adds
/// should reach a pixel. This is where that is checked away from the board,
/// on whatever GLES is here that does not need the rewrite.
///
/// On a driver that needs it the comparison is not made. A setting is what
/// the application says, so the context told `Off` compiles the source as
/// given there too, and that is the draw the workaround exists to prevent:
/// on a Vivante driver it writes past a block of the driver's heap, and
/// took this program down with a segfault. There is no picture drawn without
/// the rewrite to compare with on such a driver.
///
/// Nor where the environment decides it, which outranks what a context is
/// told: both contexts are then the same, and the comparison says nothing.
#[test]
fn keeping_block_arrays_live_changes_no_pixel() {
    let Ok(as_decided) = keeping_arrays(Setting::Auto) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    let decision = as_decided
        .workarounds()
        .iter()
        .find(|d| d.workaround == Workaround::KeepUniformArrays)
        .copied()
        .expect("a GLES context decides this one");
    drop(as_decided);
    if decision.active || decision.reason == Reason::Environment {
        eprintln!(
            "skipping: {decision}, so there are not two pictures to compare, and \
             a draw without it on a driver that needs it is the fault it prevents"
        );
        return;
    }
    type Render = fn(&mut emblema_hal_gles::GlesContext, u32) -> Vec<u8>;
    let cases: [(&str, RuntimeProgram, Render); 3] = [
        ("effect", program(), render::<GlesHal>),
        ("effect_wide", wide_program(), render_wide::<GlesHal>),
        ("effect_image", image_program(), render_sampled::<GlesHal>),
    ];
    for (name, effect, draw) in cases {
        let mut pictures = Vec::new();
        for keep in [false, true] {
            let Ok(mut ctx) = keeping_arrays(if keep { Setting::On } else { Setting::Off }) else {
                eprintln!("skipping: no GLES context");
                return;
            };
            let id = ctx.register_program(&effect).expect("register");
            pictures.push(draw(&mut ctx, id));
        }
        assert!(
            pictures[0] == pictures[1],
            "{name}: keeping its arrays live changed the picture"
        );
    }
}

fn keeping_arrays(setting: Setting) -> emblema_hal::Result<GlesValidated> {
    GlesValidated::with_config(GlesConfig {
        target: DisplayTarget::Surfaceless,
        workarounds: Workarounds::default().set(Workaround::KeepUniformArrays, setting),
        ..Default::default()
    })
}

/// Every effect the corpus registers links once its arrays are kept live:
/// the added `main` and reads are GLSL ES the driver accepts, for each shape of
/// block those effects declare.
#[test]
fn every_fixture_effect_links_with_its_arrays_kept_live() {
    let Ok(mut ctx) = keeping_arrays(Setting::On) else {
        eprintln!("skipping: no GLES context");
        return;
    };
    for (name, glsl_es) in [
        ("effect", emblema_shaders::EFFECT_FS_GLSL),
        ("effect_image", emblema_shaders::EFFECT_IMAGE_FS_GLSL),
        ("effect_local", emblema_shaders::EFFECT_LOCAL_FS_GLSL),
        ("effect_mesh_uv", emblema_shaders::EFFECT_MESH_UV_FS_GLSL),
        (
            "effect_two_images",
            emblema_shaders::EFFECT_TWO_IMAGES_FS_GLSL,
        ),
        ("effect_wide", emblema_shaders::EFFECT_WIDE_FS_GLSL),
    ] {
        let effect = RuntimeProgram {
            spirv: Vec::new(),
            glsl_es: glsl_es.to_string(),
        };
        ctx.register_program(&effect)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}
