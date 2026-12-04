//! A real device loss: a shader that never ends, the kernel driver's watchdog
//! resetting the GPU under it, and the context recovering and drawing again.
//!
//! Everything else about a loss is tested by marking the context lost
//! (`device_lost.rs`), which is what a driver's report does to it. This is the
//! part a mark cannot stand in for: what a driver does with a real reset,
//! through the waits this crate makes, and that the context draws after it.
//!
//! A driver may report the reset as a loss, and then the context is
//! recovered and must draw. It may instead call the hung draw done, with
//! its work thrown away and nothing said: panfrost with PanVK on a Mali-G52
//! (an RK3566) does, half a second in, which is its job timeout. Nothing can
//! tell that from a draw that finished, so then the same context must draw
//! on; and it is recovered after, by hand, to show that a device made again
//! on that GPU draws too.
//!
//! It runs only when asked, with `EMBLEMA_RESET_THE_GPU=1`, and only on a
//! hardware device. A GPU reset stops everything on that GPU, a display's
//! compositor included, and the kernel logs it as a fault. On a software
//! device there is no watchdog at all, and the shader would spin a CPU thread
//! for as long as the process lived.

#![cfg(feature = "gpu")]

use std::time::{Duration, Instant};

use emblema_hal::Error;
use emblema_hal_vulkan::gpu::{
    Buffer, ColorAttachment, Draw, DrawState, PassTarget, PixelFormat, Program, Shader,
    ShaderStage, StorageMode, Texture, TextureDescriptor, VertexAttribute, VertexBufferBinding,
    VertexBufferLayout, VertexFormat, VertexLayout, VertexStep,
};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext};

const SIZE: u32 = 16;
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// How long the hung draw is given to be reset. Kernel watchdogs fire in
/// well under a second to a few seconds; one that has not in this long is
/// not going to, and the test says so rather than waiting on.
const RESET_WITHIN: Duration = Duration::from_secs(30);

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A full-target quad of the flat program's vertices in one color.
fn full(color: [f32; 4]) -> Vec<u8> {
    let corner = |x: f32, y: f32| [x, y, 0.0, color[0], color[1], color[2], color[3]];
    floats(
        &[
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ]
        .concat(),
    )
}

struct Made {
    program: Program,
    shaders: [Shader; 2],
    target: Texture,
    vertices: Buffer,
}

impl Made {
    fn new(ctx: &mut VulkanContext, fragment: &[u8], color: [f32; 4]) -> Self {
        let vs = ctx
            .gpu_create_shader(
                ShaderStage::Vertex,
                &words(include_bytes!("gpu_shaders/flat.vert.spv")),
                "main",
            )
            .expect("a vertex shader");
        let fs = ctx
            .gpu_create_shader(ShaderStage::Fragment, &words(fragment), "main")
            .expect("a fragment shader");
        let layout = VertexLayout {
            buffers: vec![VertexBufferLayout {
                binding: 0,
                stride: 28,
                step: VertexStep::Vertex,
            }],
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    binding: 0,
                    format: VertexFormat::Float3,
                    offset: 0,
                },
                VertexAttribute {
                    location: 1,
                    binding: 0,
                    format: VertexFormat::Float4,
                    offset: 12,
                },
            ],
        };
        let program = ctx
            .gpu_create_program(&vs, &fs, layout, Vec::new())
            .expect("a program");
        let target = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
                d.render_target = true;
                d
            })
            .expect("a color target");
        let bytes = full(color);
        let mut vertices = ctx
            .gpu_create_buffer(StorageMode::HostVisible, bytes.len() as u64)
            .expect("a buffer");
        ctx.gpu_write_buffer(&mut vertices, 0, &bytes)
            .expect("its vertices");
        Self {
            program,
            shaders: [vs, fs],
            target,
            vertices,
        }
    }

    /// Record the quad over a target cleared to blue.
    fn encode(&self, ctx: &mut VulkanContext) -> emblema_hal_vulkan::gpu::Encoder {
        let mut encoder = ctx.gpu_begin().expect("an encoder");
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&self.target, BLUE)],
                depth_stencil: None,
            },
        )
        .expect("a pass");
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &self.program,
                state: &DrawState::default(),
                vertex_buffers: &[VertexBufferBinding {
                    binding: 0,
                    buffer: &self.vertices,
                    offset: 0,
                }],
                indices: None,
                uniforms: &[],
                textures: &[],
                viewport: None,
                scissor: None,
                stencil_reference: 0,
                first: 0,
                count: 6,
                instance_count: 1,
            },
        )
        .expect("a draw");
        ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
        encoder
    }

    fn destroy(self, ctx: &mut VulkanContext) {
        ctx.gpu_destroy_buffer(self.vertices);
        ctx.gpu_destroy_texture(self.target);
        ctx.gpu_destroy_program(self.program);
        for shader in self.shaders {
            ctx.gpu_destroy_shader(shader);
        }
    }
}

/// Draw red over blue and say whether red is what came back.
fn draws_red(ctx: &mut VulkanContext) -> bool {
    let made = Made::new(ctx, include_bytes!("gpu_shaders/flat.frag.spv"), RED);
    let encoder = made.encode(ctx);
    ctx.gpu_submit(encoder).expect("submitted");
    let pixels = ctx.gpu_read_texture(&made.target, 0, 0).expect("read back");
    made.destroy(ctx);
    pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255])
}

#[test]
fn a_gpu_reset_is_survived_and_the_device_made_again() {
    if std::env::var_os("EMBLEMA_RESET_THE_GPU").is_none() {
        eprintln!("skipping: resets the GPU; set EMBLEMA_RESET_THE_GPU=1 to run it");
        return;
    }
    let mut ctx = match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        ..Default::default()
    }) {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("skipping: no Vulkan device ({e})");
            return;
        }
    };
    let device = ctx.capabilities().device_name.clone();
    assert!(
        !ctx.capabilities().software,
        "{device} is a software device: it has no watchdog, and the hung draw would never end"
    );
    assert!(
        draws_red(&mut ctx),
        "{device} drew wrongly before the reset"
    );

    // The draw that never ends, submitted without waiting, then waited for
    // as a frame loop waits: by the submission.
    let hung = Made::new(&mut ctx, include_bytes!("gpu_shaders/hang.frag.spv"), RED);
    let encoder = hung.encode(&mut ctx);
    let started = Instant::now();
    let submission = ctx.gpu_submit_deferred(encoder).expect("submitted");
    let waited = loop {
        match ctx.gpu_wait(&submission, Duration::from_millis(100)) {
            Ok(false) if started.elapsed() < RESET_WITHIN => continue,
            other => break other,
        }
    };
    let after = started.elapsed();
    eprintln!("  {device}: the hung draw ended after {after:?} with {waited:?}");
    match waited {
        Err(Error::DeviceLost) => {
            assert!(
                ctx.is_lost(),
                "the wait saw the loss and the context did not record it"
            );
            // Releasing what the lost device made needs nothing from it.
            assert!(matches!(ctx.gpu_retire(submission), Err(Error::DeviceLost)));
            hung.destroy(&mut ctx);
        }
        // The driver reset the GPU and reported the draw done: the work was
        // thrown away and nothing says so, which is what panfrost does on a
        // Mali-G52 with PanVK. Nothing here can tell that from a draw that
        // finished, so the context is not lost, and the question is only
        // whether it draws on -- the display survives the reset if it does.
        Ok(true) => {
            eprintln!(
                "  {device}: the driver reset the GPU without reporting a loss; checking that \
                 the context draws on"
            );
            assert!(!ctx.is_lost());
            ctx.gpu_retire(submission)
                .expect("a draw the driver called done");
            hung.destroy(&mut ctx);
            assert!(
                draws_red(&mut ctx),
                "{device} drew wrongly after a reset it did not report"
            );
            assert!(
                renderer_draws_green(&mut ctx),
                "{device}'s renderer drew wrongly after a reset it did not report"
            );
            // A caller that learns of the reset another way can still make
            // the device again, and that is the path the rest of this test
            // takes.
            ctx.mark_lost();
        }
        Ok(false) => panic!(
            "{device} neither reset nor reported a loss within {RESET_WITHIN:?}; the GPU is \
             probably still hung"
        ),
        Err(e) => panic!("{device}: waiting for the hung draw gave {e}, not a loss"),
    }

    let recovering = Instant::now();
    ctx.recover().expect("made again after a real reset");
    eprintln!("  {device}: recovered in {:?}", recovering.elapsed());
    assert!(!ctx.is_lost());
    assert_eq!(
        ctx.retired_devices(),
        0,
        "the lost device outlived what it made"
    );

    // The new device draws, through the gpu module and through the renderer.
    assert!(
        draws_red(&mut ctx),
        "{device} drew wrongly after recovering"
    );
    assert!(
        renderer_draws_green(&mut ctx),
        "{device}'s renderer drew wrongly after recovering"
    );
}

/// Draw green through the 2D renderer and say whether green came back.
fn renderer_draws_green(ctx: &mut VulkanContext) -> bool {
    let mut texture = ctx
        .create_texture(&emblema_hal::TextureDescriptor::offscreen(
            emblema_hal::Extent2D::new(SIZE, SIZE),
            emblema_hal::PixelFormat::Rgba8Unorm,
        ))
        .expect("a texture");
    let mut batch = emblema_hal::Batch::new();
    batch
        .push(
            &[[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
            &[0, 1, 2, 0, 2, 3],
            emblema_hal::Material::solid([0.0, 1.0, 0.0, 1.0]),
            emblema_hal::BlendMode::Src,
        )
        .expect("push");
    ctx.submit_batch(
        &mut texture,
        &batch,
        emblema_hal::PassDescriptor::clear([0.0; 4]),
    )
    .expect("the renderer draws");
    let pixels = ctx.read_texture(&mut texture).expect("read back");
    ctx.destroy_texture(texture);
    pixels.chunks_exact(4).all(|p| p == [0, 255, 0, 255])
}
