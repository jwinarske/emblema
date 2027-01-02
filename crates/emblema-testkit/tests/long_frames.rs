//! A frame of many passes is drawn whole (#673).
//!
//! Each fill here is blended in the shader and reads what is under it, so it
//! cuts the pass. On a BeaglePlay, Mesa's driver for PowerVR drew parts of such
//! a frame and not others from 33 passes in one submission on, about one time in
//! three, which `Workaround::SplitLongSubmissions` is for. The driver decides
//! here whether that is on, so this fails on one that needs it and is not known
//! to. Every pass covers the target with one color, so a part left out shows.

use emblema_core::{BlendMode, Canvas, Color, Extent2D, Paint, Recording, Rect};
use emblema_hal::{PixelFormat, TextureDescriptor};
use emblema_hal_vulkan::{DevicePreference, Validated, VulkanHal};

const SIDE: u32 = 192;

fn recording(fills: usize) -> Recording {
    let mut canvas = Canvas::new(Extent2D::new(SIDE, SIDE)).with_advanced_blends_in_shader(true);
    canvas.clear(Color::srgb(0.2, 0.4, 0.6, 1.0));
    for i in 0..fills {
        let color = Color::srgb(0.9, 0.1 * (i % 9) as f32, 0.2, 0.3);
        let paint = Paint::fill(color).with_blend(BlendMode::SoftLight);
        canvas
            .draw_rect(
                Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
                &paint.with_anti_alias(false),
            )
            .expect("a fill");
    }
    canvas.finish()
}

/// By itself, and with others that nothing waited for before it.
#[test]
fn a_frame_of_many_passes_is_drawn_whole() {
    let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
        eprintln!("skipping: no Vulkan device");
        return;
    };
    let long = recording(64);
    assert_eq!(long.passes.len(), 65, "each fill cuts the pass");
    let desc = TextureDescriptor::offscreen(long.extent, PixelFormat::Rgba8Unorm);
    let mut first = None;
    for in_flight in [1, 1, 1, 1, 4, 4] {
        let mut reads = Vec::new();
        for _ in 0..in_flight {
            let mut picture = ctx.create_texture(&desc).expect("a target");
            emblema_core::execute_recorded::<VulkanHal>(&mut ctx, &mut picture, &long, &[])
                .expect("draw");
            let read = ctx.read_texture_deferred(&mut picture).expect("read");
            reads.push((picture, read));
        }
        for (picture, read) in reads {
            let bytes = read.finish().expect("finish");
            let color: [u8; 4] = bytes[..4].try_into().expect("a pixel");
            let wrong = bytes.chunks_exact(4).filter(|&p| p != color).count();
            assert_eq!(wrong, 0, "{in_flight} in flight: pixels unlike the first");
            assert_eq!(*first.get_or_insert(color), color, "{in_flight} in flight");
            ctx.destroy_texture(picture);
        }
    }
    assert_eq!(first.map(|color| color[3]), Some(255));
}
