//! The modes whose two blend factors scale by different things, which one
//! driver draws wrong in a multisampled pass
//! (`Capabilities::mixed_blend_factors`): given to the blend unit where the
//! device says it may be, and to the shader where not, they come out right,
//! and the two ways are one picture.

use emblema_core::{
    BlendMode, Canvas, Color, Extent2D, Layer, LineCap, Paint, PathBuilder, PointMode, Recording,
    Rect, Shader, StrokeStyle, Style, TextureSource, Vec2, VertexMode, Vertices,
};
use emblema_hal::{Capability, Hal, HalContext, Material, PixelFormat};
use emblema_hal_gles::Validated as GlesValidated;
use emblema_hal_gles::{DisplayTarget, GlesHal};
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{DevicePreference, VulkanHal};

const SIDE: u32 = 400;

const MODES: [BlendMode; 4] = [
    BlendMode::Multiply,
    BlendMode::SrcATop,
    BlendMode::DstATop,
    BlendMode::Xor,
];

/// Shapes by `mode`, apart from one another, over an opaque ground or in a
/// layer over shapes with holes between them.
fn scene(mode: BlendMode, smooth: bool, layer: bool, mixed: bool) -> Recording {
    let mut canvas = Canvas::new(Extent2D::new(SIDE, SIDE))
        .with_advanced_blends_in_shader(true)
        .with_mixed_blend_factors(mixed);
    canvas.clear(Color::srgb(0.85, 0.8, 0.7, 1.0));
    if layer {
        canvas.save_layer(Layer::default());
        for i in 0..5 {
            let at = 80.0 * i as f32;
            let color = Color::srgb(0.2, 0.7, 0.3, 0.3 + 0.15 * i as f32);
            let paint = Paint::fill(color).with_anti_alias(smooth);
            canvas
                .draw_rect(Rect::new(at, 0.0, at + 55.0, SIDE as f32), &paint)
                .expect("a rect");
        }
    }
    for i in 0..64u32 {
        let at = Vec2::new((i % 8) as f32, (i / 8) as f32) * 48.0 + Vec2::splat(8.0);
        let color = Color::srgb(0.1 + 0.1 * (i % 8) as f32, 0.4, 0.9, 0.7);
        let paint = Paint::fill(color).with_blend(mode).with_anti_alias(smooth);
        let whole = Rect::new(at.x, at.y, at.x + 38.0, at.y + 36.0);
        match i % 5 {
            0 | 1 => {
                let mut b = PathBuilder::new();
                b.move_to(at);
                b.line_to(at + Vec2::new(40.0, 6.0));
                b.line_to(at + Vec2::new(34.0, 40.0));
                b.line_to(at + Vec2::new(4.0, 33.0));
                b.close();
                canvas.draw_path(&b.build(), &paint).expect("a path")
            }
            2 => canvas.draw_rect(whole, &paint).expect("a rect"),
            3 => canvas
                .draw_circle(at + Vec2::splat(20.0), 17.0, &paint)
                .expect("a circle"),
            _ => {
                let stroke = Style::Stroke(StrokeStyle::new(20.0));
                let points = [at + Vec2::splat(20.0)];
                canvas
                    .draw_points(PointMode::Points, &points, &paint.with_style(stroke))
                    .expect("a point")
            }
        };
    }
    if layer {
        canvas.restore();
    }
    canvas.finish()
}

fn render<H: Hal>(ctx: &mut H::Context, recording: &Recording) -> Vec<u8>
where
    H::Context: HalContext<Hal = H>,
{
    emblema_core::render_offscreen_into::<H>(ctx, recording, &[], PixelFormat::Rgba8Unorm)
        .expect("the recording renders")
}

/// How many pixels of `smooth` are not `hard`'s, of those whose neighbors in
/// `hard` are all like them: inside a shape or outside every one, where all
/// the samples of a pixel are alike.
fn wrong(hard: &[u8], smooth: &[u8]) -> usize {
    let side = SIDE as usize;
    let at = |x: usize, y: usize| &hard[(y * side + x) * 4..][..4];
    let mut wrong = 0;
    for y in 1..side - 1 {
        for x in 1..side - 1 {
            let here = at(x, y);
            let flat = (0..9).all(|i| at(x + i % 3 - 1, y + i / 3 - 1) == here);
            let there = &smooth[(y * side + x) * 4..][..4];
            wrong += usize::from(flat && here.iter().zip(there).any(|(a, b)| a.abs_diff(*b) > 2));
        }
    }
    wrong
}

fn right_when_smoothed<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    let mixed = ctx.capabilities().mixed_blend_factors;
    for mode in MODES {
        for layer in [false, true] {
            let hard = render::<H>(ctx, &scene(mode, false, layer, mixed));
            let smooth = scene(mode, true, layer, mixed);
            for _ in 0..3 {
                let wrong = wrong(&hard, &render::<H>(ctx, &smooth));
                assert_eq!(wrong, 0, "{backend}, {mode}, layer {layer}, unit {mixed}");
            }
        }
    }
}

/// Fails on a driver that gets them wrong and that the registry does not name,
/// or with its workaround off.
#[test]
fn modes_with_mixed_factors_are_right_when_smoothed() {
    match Validated::new(DevicePreference::Auto) {
        Ok(mut ctx) => right_when_smoothed::<VulkanHal>(&mut ctx, "vulkan"),
        Err(_) => eprintln!("no Vulkan device; not run"),
    }
    match GlesValidated::new(DisplayTarget::Surfaceless) {
        Ok(mut ctx) => right_when_smoothed::<GlesHal>(&mut ctx, "gles"),
        Err(_) => eprintln!("no GLES device; not run"),
    }
}

/// At one sample, where no driver is known to be wrong.
fn one_picture<H: Hal>(ctx: &mut H::Context, backend: &str)
where
    H::Context: HalContext<Hal = H>,
{
    for mode in MODES {
        for layer in [false, true] {
            let [unit, shader] =
                [true, false].map(|mixed| render::<H>(ctx, &scene(mode, false, layer, mixed)));
            let worst = unit.iter().zip(&shader).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(
                worst <= Some(2),
                "{backend}, {mode}, layer {layer}: {worst:?}"
            );
        }
    }
}

#[test]
fn the_shader_blends_them_as_the_unit_does() {
    match Validated::without(DevicePreference::Auto, Capability::AdvancedBlend) {
        Ok(mut ctx) => one_picture::<VulkanHal>(&mut ctx, "vulkan"),
        Err(_) => eprintln!("no Vulkan device; not run"),
    }
    match GlesValidated::without(DisplayTarget::Surfaceless, Capability::AdvancedBlend) {
        Ok(mut ctx) => one_picture::<GlesHal>(&mut ctx, "gles"),
        Err(_) => eprintln!("no GLES device; not run"),
    }
}

/// Every draw by such a mode reads a copy where the unit may not have it, and
/// none does where it may, with the advanced modes in the shader or not.
#[test]
fn only_a_canvas_told_of_it_reads_a_copy() {
    for mode in [BlendMode::SrcATop, BlendMode::DstATop, BlendMode::Xor] {
        for in_shader in [false, true] {
            for mixed in [false, true] {
                let mut canvas = Canvas::new(Extent2D::new(SIDE, SIDE))
                    .with_advanced_blends_in_shader(in_shader)
                    .with_mixed_blend_factors(mixed);
                canvas.clear(Color::WHITE);
                let paint = Paint::fill(Color::srgb(0.5, 0.2, 0.1, 0.5));
                let rect = Rect::new(10.0, 10.0, 300.0, 300.0);
                canvas.draw_rect(rect, &paint).expect("a rect");
                let by = paint.clone().with_blend(mode);
                canvas.draw_rect(rect, &by).expect("a rect");
                canvas.save_layer(Layer::default().with_blend(mode));
                canvas.draw_rect(rect, &paint).expect("a rect");
                canvas.restore();
                let recording = canvas.finish();
                let root = recording.passes.last().expect("a pass");
                let reads = root
                    .batch
                    .draws()
                    .iter()
                    .filter(|d| d.destination.is_some());
                let copied = root
                    .sources
                    .iter()
                    .any(|source| matches!(source, TextureSource::Layer(_)));
                let by_unit = recording
                    .passes
                    .iter()
                    .flat_map(|pass| pass.batch.draws())
                    .filter(|draw| draw.blend == mode && draw.destination.is_none())
                    .count();
                assert!(copied);
                assert_eq!(by_unit, if mixed { 2 } else { 0 }, "{mode}, {in_shader}");
                assert_eq!(reads.count(), usize::from(!mixed), "{mode}, {in_shader}");
            }
        }
    }
}

/// A canvas told that the unit gets them wrong, over an opaque ground.
fn told() -> Canvas {
    let mut canvas = Canvas::new(Extent2D::new(SIDE, SIDE))
        .with_advanced_blends_in_shader(true)
        .with_mixed_blend_factors(false);
    canvas.clear(Color::WHITE);
    canvas
}

/// Two triangles over one another, the later one transparent, and two that lie
/// apart: where the later draws nothing, the earlier stays.
fn mesh_scene(mode: BlendMode, mixed: bool) -> Recording {
    let mut canvas = told().with_mixed_blend_factors(mixed);
    canvas.clear(Color::srgb(0.85, 0.8, 0.7, 1.0));
    let corners = [(20.0, 20.0), (200.0, 30.0), (60.0, 180.0)];
    let at = |by: f32| corners.map(|(x, y)| Vec2::new(x + by, y + by));
    let positions = [at(0.0), at(25.0), at(180.0)].concat();
    let colors = [
        [Color::srgb(0.1, 0.5, 0.9, 0.8); 3],
        [Color::srgb(0.0, 0.0, 0.0, 0.0); 3],
        [Color::srgb(0.7, 0.2, 0.1, 0.6); 3],
    ]
    .concat();
    let indices = (0..9).collect();
    let mesh = Vertices::full(
        VertexMode::Triangles,
        positions,
        Vec::new(),
        colors,
        indices,
    )
    .expect("a mesh");
    let paint = Paint::fill(Color::WHITE).with_blend(mode);
    canvas.draw_vertices(&mesh, &paint).expect("a mesh");
    canvas.finish()
}

#[test]
fn a_transparent_triangle_leaves_what_an_earlier_one_drew() {
    fn check<H: Hal>(ctx: &mut H::Context, backend: &str)
    where
        H::Context: HalContext<Hal = H>,
    {
        for mode in [BlendMode::SrcATop, BlendMode::Xor] {
            let [unit, shader] =
                [true, false].map(|mixed| render::<H>(ctx, &mesh_scene(mode, mixed)));
            let worst = unit.iter().zip(&shader).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(worst <= Some(2), "{backend}, {mode}: {worst:?}");
        }
    }
    if let Ok(mut ctx) = Validated::new(DevicePreference::Auto) {
        check::<VulkanHal>(&mut ctx, "vulkan");
    }
    if let Ok(mut ctx) = GlesValidated::new(DisplayTarget::Surfaceless) {
        check::<GlesHal>(&mut ctx, "gles");
    }
}

/// Points that overlap are a layer composited once, but in `DstATop`, whose
/// composite would erase what is between them.
#[test]
fn overlapping_points_go_into_a_layer_but_not_to_erase() {
    for (mode, layer) in [
        (BlendMode::SrcATop, true),
        (BlendMode::Xor, true),
        (BlendMode::DstATop, false),
    ] {
        let mut canvas = told();
        let mut stroke = StrokeStyle::new(40.0);
        stroke.cap = LineCap::Round;
        let paint = Paint::fill(Color::srgb(0.5, 0.2, 0.1, 0.5))
            .with_blend(mode)
            .with_style(Style::Stroke(stroke));
        let points = [Vec2::splat(100.0), Vec2::splat(120.0)];
        canvas
            .draw_points(PointMode::Points, &points, &paint)
            .expect("points");
        let recording = canvas.finish();
        let drawn_apart = recording
            .passes
            .iter()
            .flat_map(|pass| pass.batch.draws())
            .any(|draw| draw.blend == BlendMode::SrcOver);
        assert_eq!(drawn_apart, layer, "{mode}");
    }
}

/// A frame that starts from what its target held has one sample, and nothing
/// here to draw again: what is in it is left to the unit, in one pass.
#[test]
fn a_frame_that_is_not_cleared_is_not_cut() {
    for mode in [BlendMode::SrcATop, BlendMode::DstATop, BlendMode::Xor] {
        let mut canvas = Canvas::new(Extent2D::new(SIDE, SIDE))
            .with_advanced_blends_in_shader(true)
            .with_mixed_blend_factors(false);
        let paint = Paint::fill(Color::srgb(0.5, 0.2, 0.1, 0.5)).with_blend(mode);
        canvas
            .draw_rect(Rect::new(10.0, 10.0, 50.0, 50.0), &paint)
            .expect("a rect");
        let recording = canvas.finish();
        assert_eq!(recording.passes.len(), 1, "{mode}");
        let draws = recording.root().batch.draws();
        assert!(draws.iter().all(|draw| draw.destination.is_none()));
        assert_eq!(recording.root().descriptor.clear, None);
    }
}

/// A caller's program goes into a layer for the shader to blend, but in
/// `DstATop`, which the unit then has.
#[test]
fn a_program_is_blended_in_a_layer_but_not_to_erase() {
    for (mode, by_unit) in [
        (BlendMode::SrcATop, false),
        (BlendMode::Xor, false),
        (BlendMode::DstATop, true),
    ] {
        let mut canvas = told();
        let shader = Shader::RuntimeEffect {
            program: 1,
            uniforms: vec![1.0, 0.0, 0.0, 1.0],
            images: Default::default(),
        };
        let paint = Paint::fill(Color::WHITE)
            .with_shader(shader)
            .with_blend(mode);
        canvas
            .draw_rect(Rect::new(10.0, 10.0, 300.0, 300.0), &paint)
            .expect("an effect");
        let recording = canvas.finish();
        let programs = recording
            .passes
            .iter()
            .flat_map(|pass| pass.batch.draws())
            .filter(|draw| matches!(draw.material, Material::Runtime { .. }));
        for draw in programs {
            assert_eq!(draw.blend == mode, by_unit, "{mode}");
            assert!(draw.destination.is_none(), "{mode}");
            assert_eq!(draw.unit_blend(), draw.blend, "{mode}");
        }
    }
}

/// Nor does `Multiply` reach the unit by its factors.
#[test]
fn multiply_on_opaque_is_not_the_units() {
    for in_shader in [false, true] {
        let mut canvas = told().with_advanced_blends_in_shader(in_shader);
        let paint = Paint::fill(Color::srgb(0.5, 0.2, 0.1, 0.5)).with_blend(BlendMode::Multiply);
        canvas
            .draw_rect(Rect::new(10.0, 10.0, 300.0, 300.0), &paint)
            .expect("a rect");
        let recording = canvas.finish();
        let draws = recording.root().batch.draws();
        assert!(draws.iter().all(|draw| !draw.onto_opaque), "{in_shader}");
    }
}
