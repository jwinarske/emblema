//! Pipelines of the `gpu` module built on another thread: that a draw finds
//! what a job built, for every kind of pass, and what becomes of a job when
//! its program, its device or its context goes while it is under way.
//!
//! A job "under way" here is mostly one made and not yet run. It holds then
//! what it holds while it runs, and is run after whatever was destroyed, so
//! that the order is the same each time: a job that did not keep something
//! would give the driver a destroyed object, and the validation layer, which
//! every context here has, would say so.

#![cfg(feature = "gpu")]
// A failed assumption in a test should stop the run; the workspace denies a
// panic because a *library* must not.
#![allow(clippy::panic)]

mod common;

use std::sync::Arc;
use std::thread;

use emblema_hal::Error;
use emblema_hal_vulkan::gpu::{
    BuiltPipeline, ColorAttachment, ColorBlend, ColorFormat, CullMode, DepthStencilAttachment,
    Draw, DrawState, PassFormats, PassTarget, PipelineJob, PixelFormat, Program, Shader,
    ShaderStage, StorageMode, StoreAction, Texture, TextureDescriptor, TextureType,
    VertexAttribute, VertexBufferBinding, VertexBufferLayout, VertexFormat, VertexLayout,
    VertexStep,
};
use emblema_hal_vulkan::{ApiVersion, ContextConfig, DevicePreference, Validated};

const SIZE: u32 = 16;
const COLOR: PixelFormat = PixelFormat::R8G8B8A8Unorm;
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// One color attachment, not multisampled.
const PLAIN: PassFormats<'static> = PassFormats {
    colors: &[ColorFormat::new(COLOR)],
    depth_stencil: None,
    sample_count: 1,
};

/// A validated context on each device here, at its own version and capped
/// at 1.0.
fn contexts() -> Vec<Validated> {
    let mut all = Vec::new();
    for device in [DevicePreference::Auto, DevicePreference::Software] {
        for cap in [None, Some(ApiVersion::V1_0)] {
            match Validated::with_config(ContextConfig {
                device,
                max_api_version: cap,
                ..Default::default()
            }) {
                Ok(ctx) => all.push(common::with_a_texture_made(ctx)),
                Err(e) => common::unmade(device, e),
            }
        }
    }
    all
}

/// Whether `load_pipeline_cache` takes these bytes back: not what a driver
/// that keeps nothing gives, which is short of a cache's header (20 bytes
/// from some builds of lavapipe, a bare header of 32 from others).
fn taken(data: &[u8]) -> bool {
    data.len() >= 32
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

fn shaders(ctx: &mut Validated) -> [Shader; 2] {
    let vertex = words(include_bytes!("gpu_shaders/flat.vert.spv"));
    let fragment = words(include_bytes!("gpu_shaders/flat.frag.spv"));
    [
        ctx.gpu_create_shader(ShaderStage::Vertex, &vertex, "main")
            .expect("a vertex shader"),
        ctx.gpu_create_shader(ShaderStage::Fragment, &fragment, "main")
            .expect("a fragment shader"),
    ]
}

/// A program that draws a position and a color per vertex. Its shaders are
/// destroyed as soon as it is made.
fn flat(ctx: &mut Validated) -> Program {
    let [vertex, fragment] = shaders(ctx);
    let program = ctx
        .gpu_create_program(
            &vertex,
            &fragment,
            VertexLayout {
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
            },
            Vec::new(),
        )
        .expect("a program");
    ctx.gpu_destroy_shader(vertex);
    ctx.gpu_destroy_shader(fragment);
    program
}

fn attachment(ctx: &mut Validated, format: PixelFormat, samples: u32) -> Texture {
    let mut desc = TextureDescriptor::sampled(format, SIZE, SIZE);
    desc.render_target = true;
    if samples > 1 || format.is_depth_stencil() {
        desc.storage = StorageMode::DeviceTransient;
        desc.shader_read = false;
    }
    if samples > 1 {
        desc.sample_count = samples;
        desc.ty = TextureType::Texture2DMultisample;
    }
    ctx.gpu_create_texture(&desc).expect("an attachment")
}

/// Draw a red square over all of `target`, which is one pass, and wait.
fn draw(ctx: &mut Validated, program: &Program, state: &DrawState, target: &PassTarget<'_>) {
    try_draw(ctx, program, state, target).expect("a draw");
}

fn try_draw(
    ctx: &mut Validated,
    program: &Program,
    state: &DrawState,
    target: &PassTarget<'_>,
) -> emblema_hal::Result<()> {
    let corners = [
        (-1., -1.),
        (1., -1.),
        (-1., 1.),
        (1., -1.),
        (1., 1.),
        (-1., 1.),
    ];
    let bytes: Vec<u8> = corners
        .iter()
        .flat_map(|(x, y)| [*x, *y, 0.5, RED[0], RED[1], RED[2], RED[3]])
        .flat_map(f32::to_le_bytes)
        .collect();
    let mut vertices = ctx
        .gpu_create_buffer(StorageMode::HostVisible, bytes.len() as u64)
        .expect("a buffer");
    ctx.gpu_write_buffer(&mut vertices, 0, &bytes)
        .expect("written");
    let mut encoder = ctx.gpu_begin().expect("a recording");
    ctx.gpu_begin_pass(&mut encoder, target).expect("a pass");
    let drawn = ctx.gpu_draw(
        &mut encoder,
        &Draw {
            program,
            state,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: &vertices,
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
    );
    ctx.gpu_end_pass(&mut encoder).expect("the pass's end");
    ctx.gpu_submit(encoder).expect("submitted");
    ctx.gpu_destroy_buffer(vertices);
    drawn
}

fn on_a_thread(job: PipelineJob) -> BuiltPipeline {
    thread::spawn(move || job.run())
        .join()
        .expect("the job's thread")
}

fn is_lost<T>(result: emblema_hal::Result<T>, what: &str) {
    assert!(matches!(result, Err(Error::DeviceLost)), "{what}");
}

fn culled() -> DrawState {
    DrawState {
        cull_mode: CullMode::BackFace,
        ..DrawState::default()
    }
}

/// For each kind of pass, a job's pipeline is the one a draw in a real pass
/// of that kind asks for: the draw builds none, and draws.
#[test]
fn a_draw_finds_what_a_job_built_for_its_kind_of_pass() {
    for mut ctx in contexts() {
        let depth = [PixelFormat::D24UnormS8Uint, PixelFormat::D32FloatS8Uint]
            .into_iter()
            .find(|f| ctx.gpu_format_support(*f).depth_stencil_target)
            .expect("a depth and stencil format");
        let program = flat(&mut ctx);
        let state = DrawState::default();
        let mut built = 0;
        for (samples, with_depth) in [(1, false), (1, true), (4, false), (4, true)] {
            if !ctx.capabilities().sample_counts.supports(samples) {
                continue;
            }
            let colors = [ColorFormat {
                format: COLOR,
                resolved: samples > 1,
            }];
            let pass = PassFormats {
                colors: &colors,
                depth_stencil: with_depth.then_some(depth),
                sample_count: samples,
            };
            assert!(!ctx.gpu_has_pipeline(&program, &state, &pass).unwrap());
            let job = ctx
                .gpu_pipeline_job(&program, &state, &pass)
                .expect("a job");
            // Not until it has been given back.
            assert!(!ctx.gpu_has_pipeline(&program, &state, &pass).unwrap());
            let pipeline = on_a_thread(job);
            assert!(!ctx.gpu_has_pipeline(&program, &state, &pass).unwrap());
            assert!(ctx.gpu_keep_pipeline(pipeline).expect("kept"));
            assert!(ctx.gpu_has_pipeline(&program, &state, &pass).unwrap());
            assert!(!ctx.gpu_has_pipeline(&program, &culled(), &pass).unwrap());
            built += 1;
            assert_eq!(ctx.gpu_pipeline_count(), built);

            let shown = attachment(&mut ctx, COLOR, 1);
            let many = (samples > 1).then(|| attachment(&mut ctx, COLOR, samples));
            let zed = with_depth.then(|| attachment(&mut ctx, depth, samples));
            let color = match &many {
                Some(many) => ColorAttachment {
                    resolve: Some(&shown),
                    store: StoreAction::MultisampleResolve,
                    ..ColorAttachment::cleared(many, BLUE)
                },
                None => ColorAttachment::cleared(&shown, BLUE),
            };
            let target = PassTarget {
                colors: vec![color],
                depth_stencil: zed.as_ref().map(DepthStencilAttachment::transient),
            };
            draw(&mut ctx, &program, &state, &target);
            assert_eq!(
                ctx.gpu_pipeline_count(),
                built,
                "the draw built one: {samples} samples, depth {with_depth}"
            );
            let pixels = ctx.gpu_read_texture(&shown, 0, 0).expect("read back");
            assert!(
                pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]),
                "{samples} samples, depth {with_depth}"
            );
            for texture in [Some(shown), many, zed].into_iter().flatten() {
                ctx.gpu_destroy_texture(texture);
            }
        }
        ctx.gpu_destroy_program(program);
        assert_eq!(ctx.gpu_pipeline_count(), 0);
    }
}

/// Several jobs run at once, for one program and while the context draws
/// with it, and each builds its own.
#[test]
fn jobs_run_at_once_while_the_context_draws() {
    for mut ctx in contexts() {
        let program = flat(&mut ctx);
        let states: Vec<DrawState> = (1..=4u8)
            .map(|n| DrawState {
                depth_write: n & 1 != 0,
                cull_mode: if n & 2 != 0 {
                    CullMode::BackFace
                } else {
                    CullMode::FrontFace
                },
                blend: vec![ColorBlend {
                    enabled: n == 4,
                    ..ColorBlend::default()
                }],
                ..DrawState::default()
            })
            .collect();
        let jobs: Vec<_> = states
            .iter()
            .map(|state| {
                let job = ctx
                    .gpu_pipeline_job(&program, state, &PLAIN)
                    .expect("a job");
                thread::spawn(move || job.run())
            })
            .collect();
        let shown = attachment(&mut ctx, COLOR, 1);
        let target = PassTarget {
            colors: vec![ColorAttachment::cleared(&shown, BLUE)],
            depth_stencil: None,
        };
        for _ in 0..4 {
            draw(&mut ctx, &program, &DrawState::default(), &target);
        }
        for job in jobs {
            let built = job.join().expect("the job's thread");
            assert!(ctx.gpu_keep_pipeline(built).expect("kept"));
        }
        assert_eq!(ctx.gpu_pipeline_count(), 1 + states.len());
        for state in &states {
            assert!(ctx.gpu_has_pipeline(&program, state, &PLAIN).unwrap());
            draw(&mut ctx, &program, state, &target);
        }
        assert_eq!(ctx.gpu_pipeline_count(), 1 + states.len());
        ctx.gpu_destroy_texture(shown);
        ctx.gpu_destroy_program(program);
    }
}

/// The same pipeline built twice, by two jobs or by a job and a draw, is
/// kept once: the first stays, and the second is destroyed.
#[test]
fn the_same_pipeline_built_twice_is_kept_once() {
    for mut ctx in contexts() {
        let program = flat(&mut ctx);
        let state = DrawState::default();
        let first = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let second = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let third = ctx.gpu_pipeline_job(&program, &culled(), &PLAIN).unwrap();
        let (first, second) = (on_a_thread(first), on_a_thread(second));
        assert!(ctx.gpu_keep_pipeline(first).expect("the first"));
        assert!(ctx.gpu_keep_pipeline(second).expect("the second"));
        assert_eq!(ctx.gpu_pipeline_count(), 1);

        // A draw builds it while the job does.
        let shown = attachment(&mut ctx, COLOR, 1);
        let target = PassTarget {
            colors: vec![ColorAttachment::cleared(&shown, BLUE)],
            depth_stencil: None,
        };
        draw(&mut ctx, &program, &culled(), &target);
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        assert!(ctx
            .gpu_keep_pipeline(on_a_thread(third))
            .expect("the third"));
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        draw(&mut ctx, &program, &culled(), &target);
        draw(&mut ctx, &program, &state, &target);
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        ctx.gpu_destroy_texture(shown);
        ctx.gpu_destroy_program(program);
    }
}

/// What a job compiles is in the context's cache, and so is what a draw
/// builds for itself: a later run loads it and compiles neither (#514).
#[test]
fn what_a_job_built_is_in_the_context_s_cache() {
    for mut ctx in contexts() {
        assert!(ctx.pipeline_cache_data().expect("data").is_empty());
        let program = flat(&mut ctx);
        let state = DrawState::default();
        // Making a job makes the cache, with nothing in it yet.
        let job = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let empty = ctx.pipeline_cache_data().expect("data").len();
        assert!(ctx.gpu_keep_pipeline(on_a_thread(job)).expect("kept"));
        let after_a_job = ctx.pipeline_cache_data().expect("data");
        // Another pipeline, built by the draw that needs it.
        let shown = attachment(&mut ctx, COLOR, 1);
        let target = PassTarget {
            colors: vec![ColorAttachment::cleared(&shown, BLUE)],
            depth_stencil: None,
        };
        draw(&mut ctx, &program, &culled(), &target);
        let after_a_draw = ctx.pipeline_cache_data().expect("data");
        eprintln!(
            "pipeline cache: {empty} bytes empty, {} after a job, {} after a draw",
            after_a_job.len(),
            after_a_draw.len()
        );
        // A driver that keeps nothing (lavapipe) gives the same bytes
        // whatever was built, and there is nothing to see of it. One whose
        // cache grew at the draw keeps what it compiles, and has to have
        // kept the job's as well.
        if after_a_draw.len() > empty {
            assert!(
                after_a_job.len() > empty,
                "the job left the cache at {empty} bytes"
            );
        } else {
            eprintln!("this driver keeps no pipeline cache");
        }
        // And it is a cache the device takes back.
        assert_eq!(
            ctx.load_pipeline_cache(&after_a_draw).expect("loaded"),
            taken(&after_a_draw)
        );
        ctx.gpu_destroy_texture(shown);
        ctx.gpu_destroy_program(program);
    }
}

/// A saved cache loaded while a job made earlier has yet to build: the load
/// does not wait for it and takes its place, the job builds through the
/// cache it was made with, and what it compiled is in the context's cache
/// once it is done and the context has built again.
#[test]
fn a_cache_is_loaded_before_a_job_made_earlier_has_run() {
    // A second context of each kind, to learn what the driver's cache does
    // when nothing is loaded: how large it is with the first pipeline in
    // it, and whether the second makes it larger. Not every driver's does:
    // one that keeps compiled shaders and not pipelines has nothing to add
    // for a pipeline that differs only in its culling.
    for (mut ctx, mut plain) in contexts().into_iter().zip(contexts()) {
        let second_grows = {
            let program = flat(&mut plain);
            let shown = attachment(&mut plain, COLOR, 1);
            let target = PassTarget {
                colors: vec![ColorAttachment::cleared(&shown, BLUE)],
                depth_stencil: None,
            };
            draw(&mut plain, &program, &DrawState::default(), &target);
            let one = plain.pipeline_cache_data().expect("data").len();
            draw(&mut plain, &program, &culled(), &target);
            let two = plain.pipeline_cache_data().expect("data").len();
            plain.gpu_destroy_texture(shown);
            plain.gpu_destroy_program(program);
            two > one
        };
        drop(plain);
        let program = flat(&mut ctx);
        let state = DrawState::default();
        let shown = attachment(&mut ctx, COLOR, 1);
        let target = PassTarget {
            colors: vec![ColorAttachment::cleared(&shown, BLUE)],
            depth_stencil: None,
        };
        // Something to save, and to load back.
        let job = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let empty = ctx.pipeline_cache_data().expect("data").len();
        assert!(ctx.gpu_keep_pipeline(on_a_thread(job)).expect("kept"));
        let saved = ctx.pipeline_cache_data().expect("data");

        // A job that holds the context's cache, and a load under it.
        let held = ctx.gpu_pipeline_job(&program, &culled(), &PLAIN).unwrap();
        assert_eq!(
            ctx.load_pipeline_cache(&saved).expect("load"),
            taken(&saved)
        );
        // Loaded again with the job still unrun: merged into that one.
        assert_eq!(
            ctx.load_pipeline_cache(&saved).expect("load"),
            taken(&saved)
        );
        assert!(ctx.gpu_keep_pipeline(on_a_thread(held)).expect("kept"));
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        // Both draw, and the draws are where the two caches are merged.
        draw(&mut ctx, &program, &culled(), &target);
        draw(&mut ctx, &program, &state, &target);
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        let merged = ctx.pipeline_cache_data().expect("data");
        eprintln!(
            "pipeline cache: {empty} bytes empty, {} saved, {} after the late job",
            saved.len(),
            merged.len()
        );
        if second_grows {
            assert!(
                merged.len() > saved.len(),
                "the late job's pipeline is not in the cache"
            );
        } else {
            eprintln!("a second pipeline adds nothing to this driver's cache");
        }
        assert_eq!(
            ctx.load_pipeline_cache(&merged).expect("load"),
            taken(&merged)
        );
        ctx.gpu_destroy_texture(shown);
        ctx.gpu_destroy_program(program);
    }
}

/// Caches loaded on the context's thread while jobs build on others:
/// nothing waits, every job finishes, and what they built draws.
#[test]
fn caches_are_loaded_while_jobs_build() {
    for mut ctx in contexts() {
        let program = flat(&mut ctx);
        let state = DrawState::default();
        let built = on_a_thread(ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap());
        assert!(ctx.gpu_keep_pipeline(built).expect("kept"));
        let saved = ctx.pipeline_cache_data().expect("data");

        let mut running = Vec::new();
        for _ in 0..8 {
            let job = ctx.gpu_pipeline_job(&program, &culled(), &PLAIN).unwrap();
            running.push(thread::spawn(move || job.run()));
            assert_eq!(
                ctx.load_pipeline_cache(&saved).expect("load"),
                taken(&saved)
            );
        }
        for built in running {
            let built = built.join().expect("a job ran");
            ctx.gpu_keep_pipeline(built).expect("kept or turned away");
        }
        assert_eq!(ctx.gpu_pipeline_count(), 2);

        let shown = attachment(&mut ctx, COLOR, 1);
        let target = PassTarget {
            colors: vec![ColorAttachment::cleared(&shown, BLUE)],
            depth_stencil: None,
        };
        draw(&mut ctx, &program, &culled(), &target);
        draw(&mut ctx, &program, &state, &target);
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        // Still a cache the device writes and takes.
        let saved = ctx.pipeline_cache_data().expect("data");
        assert_eq!(
            ctx.load_pipeline_cache(&saved).expect("load"),
            taken(&saved)
        );
        ctx.gpu_destroy_texture(shown);
        ctx.gpu_destroy_program(program);
    }
}

/// A program destroyed with a job under way: the job still builds, from
/// shaders and layouts that stay for it, and what it built is turned away.
#[test]
fn a_program_destroyed_under_a_job_turns_its_pipeline_away() {
    for mut ctx in contexts() {
        let state = DrawState::default();
        let program = flat(&mut ctx);
        let before = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let built = on_a_thread(ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap());
        let unrun = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        ctx.gpu_destroy_program(program);
        // Another program made since is not taken for it.
        let other = flat(&mut ctx);
        assert!(!ctx.gpu_keep_pipeline(built).expect("not an error"));
        assert!(!ctx
            .gpu_keep_pipeline(on_a_thread(before))
            .expect("not an error"));
        drop(unrun);
        assert_eq!(ctx.gpu_pipeline_count(), 0);
        assert!(!ctx.gpu_has_pipeline(&other, &state, &PLAIN).unwrap());
        ctx.gpu_destroy_program(other);
    }
}

/// Jobs count against the most pipelines a program may have, for another
/// job and for a draw, until they are given back or dropped.
#[test]
fn jobs_count_against_a_programs_pipelines() {
    for mut ctx in contexts() {
        ctx.gpu_hold_programs_to(2);
        let program = flat(&mut ctx);
        let shown = attachment(&mut ctx, COLOR, 1);
        let target = PassTarget {
            colors: vec![ColorAttachment::cleared(&shown, BLUE)],
            depth_stencil: None,
        };
        let state = DrawState::default();
        let full = |result: emblema_hal::Result<()>| {
            assert!(matches!(
                result,
                Err(Error::LimitExceeded {
                    requested: 3,
                    limit: 2,
                    ..
                })
            ));
        };
        let first = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let second = ctx.gpu_pipeline_job(&program, &culled(), &PLAIN).unwrap();
        full(ctx.gpu_pipeline_job(&program, &state, &PLAIN).map(drop));
        full(try_draw(&mut ctx, &program, &state, &target));
        // Built and not given back, it still counts; kept, it counts once.
        let first = on_a_thread(first);
        full(ctx.gpu_pipeline_job(&program, &state, &PLAIN).map(drop));
        assert!(ctx.gpu_keep_pipeline(first).unwrap());
        full(ctx.gpu_pipeline_job(&program, &state, &PLAIN).map(drop));
        // Dropped unrun, it does not, and neither does one built and dropped.
        drop(second);
        drop(on_a_thread(
            ctx.gpu_pipeline_job(&program, &culled(), &PLAIN).unwrap(),
        ));
        draw(&mut ctx, &program, &culled(), &target);
        assert_eq!(ctx.gpu_pipeline_count(), 2);
        ctx.gpu_destroy_texture(shown);
        ctx.gpu_destroy_program(program);
    }
}

/// What a job built for a device since lost is refused, whether the context
/// has been recovered or not, and the lost device goes when the job does.
#[test]
fn a_device_lost_under_a_job_refuses_its_pipeline() {
    for mut ctx in contexts() {
        let state = DrawState::default();
        let program = flat(&mut ctx);
        let lost = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        let replaced = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        ctx.mark_lost();
        is_lost(
            ctx.gpu_pipeline_job(&program, &state, &PLAIN),
            "a job on a lost device",
        );
        is_lost(
            ctx.gpu_has_pipeline(&program, &state, &PLAIN),
            "asking a lost device",
        );
        is_lost(ctx.gpu_keep_pipeline(on_a_thread(lost)), "before recovery");
        ctx.recover().expect("a device made again");
        ctx.gpu_destroy_program(program);
        // A job is not a handle that keeps the old context and its memory.
        assert_eq!(ctx.retired_devices(), 0);

        // The new device's first program has the old one's number.
        let program = flat(&mut ctx);
        is_lost(
            ctx.gpu_keep_pipeline(on_a_thread(replaced)),
            "after recovery",
        );
        assert_eq!(ctx.gpu_pipeline_count(), 0);
        let job = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
        assert!(ctx.gpu_keep_pipeline(on_a_thread(job)).expect("kept"));
        ctx.gpu_destroy_program(program);
    }
}

/// A context dropped with jobs under way goes at once, and the device and
/// the instance stay for them: the jobs build, what they built is destroyed,
/// and the last of them takes the device and the instance.
#[test]
fn a_context_dropped_under_jobs_leaves_them_the_device() {
    for mut ctx in contexts() {
        let log = ctx.validation_log();
        let program = flat(&mut ctx);
        let first = ctx
            .gpu_pipeline_job(&program, &DrawState::default(), &PLAIN)
            .unwrap();
        let second = ctx.gpu_pipeline_job(&program, &culled(), &PLAIN).unwrap();
        ctx.gpu_destroy_program(program);
        drop(ctx);
        // The instance holds the log its messenger writes to, so the count
        // says whether it is still there.
        assert!(Arc::strong_count(&log) > 1, "the instance went under a job");
        let first = on_a_thread(first);
        drop(first);
        assert!(Arc::strong_count(&log) > 1, "the instance went under a job");
        thread::spawn(move || drop(second.run()))
            .join()
            .expect("the last job's thread");
        assert_eq!(Arc::strong_count(&log), 1, "the instance was left");
        // Everything after the context's own teardown, which `Validated`
        // has checked: the builds, and the device's end.
        let said = log.errors();
        assert!(said.is_empty(), "{said:?}");
    }
}

/// The same with the builds running as the context goes, and not in step
/// with it: whichever thread is last, the context's among them, takes the
/// device.
#[test]
fn a_context_dropped_while_jobs_run_leaves_nothing() {
    for mut ctx in contexts() {
        let log = ctx.validation_log();
        let program = flat(&mut ctx);
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let state = DrawState {
                    depth_write: n % 2 == 0,
                    ..culled()
                };
                let job = ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap();
                thread::spawn(move || drop(job.run()))
            })
            .collect();
        ctx.gpu_destroy_program(program);
        drop(ctx);
        for thread in threads {
            thread.join().expect("a job's thread");
        }
        assert_eq!(Arc::strong_count(&log), 1, "the instance was left");
        let said = log.errors();
        assert!(said.is_empty(), "{said:?}");
    }
}

/// A device retired by a recovery and still used by a job outlives the
/// context too, and the instance outlives both.
#[test]
fn a_retired_device_s_job_outlives_the_context() {
    for mut ctx in contexts() {
        let log = ctx.validation_log();
        let program = flat(&mut ctx);
        let job = ctx
            .gpu_pipeline_job(&program, &DrawState::default(), &PLAIN)
            .unwrap();
        ctx.gpu_destroy_program(program);
        ctx.recover().expect("a device made again");
        drop(ctx);
        assert!(Arc::strong_count(&log) > 1, "the instance went under a job");
        drop(on_a_thread(job));
        assert_eq!(Arc::strong_count(&log), 1, "the instance was left");
        let said = log.errors();
        assert!(said.is_empty(), "{said:?}");
    }
}

/// A program dropped and never destroyed is left to the context, as any
/// handle is, and its shaders with it.
#[test]
fn a_program_dropped_and_not_destroyed_goes_with_the_context() {
    for mut ctx in contexts() {
        let program = flat(&mut ctx);
        let job = ctx
            .gpu_pipeline_job(&program, &DrawState::default(), &PLAIN)
            .unwrap();
        drop(program);
        assert!(ctx.gpu_keep_pipeline(on_a_thread(job)).expect("kept"));
        assert_eq!(ctx.gpu_pipeline_count(), 1);
    }
}

/// A kind of pass the device has none of is refused before a job is made,
/// and so is a program or a result from another context.
#[test]
fn a_job_that_could_not_be_drawn_with_is_refused() {
    for mut ctx in contexts() {
        let program = flat(&mut ctx);
        let state = DrawState::default();
        let mut refused = |colors: &[ColorFormat], depth_stencil, sample_count, why: &str| {
            let pass = PassFormats {
                colors,
                depth_stencil,
                sample_count,
            };
            match ctx.gpu_pipeline_job(&program, &state, &pass) {
                Err(Error::Unsupported(_)) if colors.len() <= 1 => {}
                Err(Error::LimitExceeded { .. }) if colors.len() > 1 => {}
                other => panic!("{why}: {other:?}"),
            }
        };
        let color = ColorFormat::new(COLOR);
        let depth = PixelFormat::D32FloatS8Uint;
        refused(&[], None, 1, "nothing to draw into");
        refused(&[color], None, 0, "no samples");
        // Counts a device may have and a texture here cannot.
        refused(&[color], None, 2, "two samples");
        refused(&[color], None, 8, "eight samples");
        refused(&[ColorFormat::new(depth)], None, 1, "depth as a color");
        refused(&[color], Some(COLOR), 1, "a color as depth");
        refused(&vec![color; 1000], None, 1, "a thousand attachments");
        let resolved = ColorFormat {
            resolved: true,
            ..color
        };
        refused(&[resolved], None, 1, "a resolve of one sample");

        // Two attachments that blend differently, on a device without that.
        ctx.gpu_withhold_independent_blend();
        let blending = DrawState {
            blend: vec![ColorBlend {
                enabled: true,
                ..ColorBlend::default()
            }],
            ..DrawState::default()
        };
        let two = PassFormats {
            colors: &[color, color],
            ..PLAIN
        };
        assert!(matches!(
            ctx.gpu_pipeline_job(&program, &blending, &two),
            Err(Error::Unsupported(_))
        ));
        assert!(ctx.gpu_pipeline_job(&program, &state, &two).is_ok());

        if let Ok(mut other) = Validated::with_config(ContextConfig::default()) {
            is_lost(
                other.gpu_pipeline_job(&program, &state, &PLAIN),
                "another context's program",
            );
            let built = on_a_thread(ctx.gpu_pipeline_job(&program, &state, &PLAIN).unwrap());
            is_lost(other.gpu_keep_pipeline(built), "another context's pipeline");
        }
        ctx.gpu_destroy_program(program);
    }
}
