//! Passes and draws of the `gpu` module, drawn into a texture and read
//! back: what a draw covers, what depth, stencil, blending, culling and a
//! scissor do to it, what a shader reads from a uniform and a texture, and
//! every draw that names something it should not, refused. Each context is
//! validated, so a call the layer objects to fails the test that made it.
//!
//! The shaders are the GLSL in `gpu_shaders`, compiled to the SPIR-V beside
//! it by `gpu_shaders/build.sh`.

#![cfg(feature = "gpu")]

mod common;

use emblema_hal::Error;
use emblema_hal_vulkan::gpu::{
    Binding, BindingKind, Buffer, ColorAttachment, ColorBlend, CompareFunction, CullMode,
    DepthStencilAttachment, Draw, DrawState, IndexBinding, IndexType, LoadAction, MinMagFilter,
    MipFilter, PassTarget, PixelFormat, PolygonMode, Program, SamplerAddressMode,
    SamplerDescriptor, Scissor, Shader, ShaderStage, StencilOperation, StorageMode, StoreAction,
    Texture, TextureBinding, TextureDescriptor, TextureRegion, TextureType, UniformBinding,
    VertexAttribute, VertexBufferBinding, VertexBufferLayout, VertexFormat, VertexLayout,
    VertexStep, Viewport, WindingOrder,
};
use emblema_hal_vulkan::{ApiVersion, ContextConfig, DevicePreference, Validated};

const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const SIZE: u32 = 16;

/// A validated context on each device here, at its own version and capped
/// at 1.0, where the context is made by a different path.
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

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A program and the shaders it was made from, which must outlive it.
struct Made {
    program: Program,
    shaders: [Shader; 2],
}

impl Made {
    fn destroy(self, ctx: &mut Validated) {
        ctx.gpu_destroy_program(self.program);
        for shader in self.shaders {
            ctx.gpu_destroy_shader(shader);
        }
    }
}

fn make(
    ctx: &mut Validated,
    vertex: &[u8],
    fragment: &[u8],
    layout: VertexLayout,
    bindings: Vec<Binding>,
) -> Made {
    let vs = ctx
        .gpu_create_shader(ShaderStage::Vertex, &words(vertex), "main")
        .expect("a vertex shader");
    let fs = ctx
        .gpu_create_shader(ShaderStage::Fragment, &words(fragment), "main")
        .expect("a fragment shader");
    let program = ctx
        .gpu_create_program(&vs, &fs, layout, bindings)
        .expect("a program");
    Made {
        program,
        shaders: [vs, fs],
    }
}

/// Position and color per vertex: seven floats.
fn flat_layout() -> VertexLayout {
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
    }
}

/// A program that draws [`flat_layout`]'s vertices as they are.
fn flat(ctx: &mut Validated) -> Made {
    make(
        ctx,
        include_bytes!("gpu_shaders/flat.vert.spv"),
        include_bytes!("gpu_shaders/flat.frag.spv"),
        flat_layout(),
        Vec::new(),
    )
}

/// A uniform block both stages read at binding 0, a texture at binding 1.
fn textured(ctx: &mut Validated) -> Made {
    textured_with(ctx, include_bytes!("gpu_shaders/textured.frag.spv"))
}

/// [`textured`]'s vertex stage with another fragment stage that reads the
/// same block at binding 0 and samples a texture at binding 1.
fn textured_with(ctx: &mut Validated, fragment: &[u8]) -> Made {
    make(
        ctx,
        include_bytes!("gpu_shaders/textured.vert.spv"),
        fragment,
        textured_layout(),
        textured_bindings(false),
    )
}

fn textured_layout() -> VertexLayout {
    VertexLayout {
        buffers: vec![VertexBufferLayout {
            binding: 0,
            stride: 16,
            step: VertexStep::Vertex,
        }],
        attributes: vec![
            VertexAttribute {
                location: 0,
                binding: 0,
                format: VertexFormat::Float2,
                offset: 0,
            },
            VertexAttribute {
                location: 1,
                binding: 0,
                format: VertexFormat::Float2,
                offset: 8,
            },
        ],
    }
}

/// A block both stages read at 0, and a texture at 1 that the fragment
/// stage samples, and the vertex stage too where `vertex_samples`.
fn textured_bindings(vertex_samples: bool) -> Vec<Binding> {
    vec![
        Binding {
            binding: 0,
            kind: BindingKind::UniformBuffer,
            vertex: true,
            fragment: true,
        },
        Binding {
            binding: 1,
            kind: BindingKind::SampledTexture,
            vertex: vertex_samples,
            fragment: true,
        },
    ]
}

fn buffer_of(ctx: &mut Validated, bytes: &[u8]) -> Buffer {
    let mut buffer = ctx
        .gpu_create_buffer(StorageMode::HostVisible, bytes.len() as u64)
        .expect("a buffer");
    ctx.gpu_write_buffer(&mut buffer, 0, bytes)
        .expect("its bytes");
    buffer
}

/// Two triangles covering `x0..x1` by `y0..y1` at depth `z`, wound
/// clockwise as the target is seen, in one color: six vertices of
/// [`flat`]'s layout.
fn rect(x0: f32, y0: f32, x1: f32, y1: f32, z: f32, color: [f32; 4]) -> Vec<u8> {
    let corner = |x: f32, y: f32| [x, y, z, color[0], color[1], color[2], color[3]];
    let corners = [
        corner(x0, y0),
        corner(x1, y0),
        corner(x1, y1),
        corner(x0, y0),
        corner(x1, y1),
        corner(x0, y1),
    ];
    floats(&corners.concat())
}

fn full(z: f32, color: [f32; 4]) -> Vec<u8> {
    rect(-1.0, -1.0, 1.0, 1.0, z, color)
}

/// A color target that is also sampled, so that it can be read back and
/// drawn with.
fn target(ctx: &mut Validated, width: u32, height: u32) -> Texture {
    ctx.gpu_create_texture(&{
        let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, width, height);
        d.render_target = true;
        d
    })
    .expect("a color target")
}

/// The depth and stencil format this device draws into.
fn depth_format(ctx: &Validated) -> PixelFormat {
    [PixelFormat::D24UnormS8Uint, PixelFormat::D32FloatS8Uint]
        .into_iter()
        .find(|f| ctx.gpu_format_support(*f).depth_stencil_target)
        .expect("one of the two combined depth and stencil formats")
}

fn depth_target(ctx: &mut Validated, width: u32, height: u32, samples: u32) -> Texture {
    let format = depth_format(ctx);
    ctx.gpu_create_texture(&{
        let mut d = TextureDescriptor::sampled(format, width, height);
        d.storage = StorageMode::DeviceTransient;
        d.sample_count = samples;
        d.ty = if samples == 4 {
            TextureType::Texture2DMultisample
        } else {
            TextureType::Texture2D
        };
        d.render_target = true;
        d.shader_read = false;
        d
    })
    .expect("a depth target")
}

/// The texel at `x`, `y` of a level read back as RGBA8.
fn texel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn bytes_of(color: [f32; 4]) -> [u8; 4] {
    color.map(|c| (c * 255.0).round() as u8)
}

fn close(a: [u8; 4], b: [u8; 4], by: u8) -> bool {
    a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= by)
}

/// Draws of [`flat`]'s vertices into a pass over `colors`, cleared to blue,
/// in order, each with its own state; then the first color read back.
struct FlatDraw<'a> {
    vertices: &'a [u8],
    state: DrawState,
    viewport: Option<Viewport>,
    scissor: Option<Scissor>,
    stencil_reference: u32,
}

impl<'a> FlatDraw<'a> {
    fn of(vertices: &'a [u8]) -> Self {
        Self {
            vertices,
            state: DrawState::default(),
            viewport: None,
            scissor: None,
            stencil_reference: 0,
        }
    }
}

fn draw_flat(ctx: &mut Validated, depth: bool, draws: &[FlatDraw<'_>]) -> Vec<u8> {
    let made = flat(ctx);
    let color = target(ctx, SIZE, SIZE);
    let depth_texture = depth.then(|| depth_target(ctx, SIZE, SIZE, 1));
    let buffers: Vec<Buffer> = draws.iter().map(|d| buffer_of(ctx, d.vertices)).collect();

    let mut encoder = ctx.gpu_begin().expect("an encoder");
    ctx.gpu_begin_pass(
        &mut encoder,
        &PassTarget {
            colors: vec![ColorAttachment::cleared(&color, BLUE)],
            depth_stencil: depth_texture
                .as_ref()
                .map(DepthStencilAttachment::transient),
        },
    )
    .expect("a pass");
    for (draw, buffer) in draws.iter().zip(&buffers) {
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &made.program,
                state: &draw.state,
                vertex_buffers: &[VertexBufferBinding {
                    binding: 0,
                    buffer,
                    offset: 0,
                }],
                indices: None,
                uniforms: &[],
                textures: &[],
                viewport: draw.viewport,
                scissor: draw.scissor,
                stencil_reference: draw.stencil_reference,
                first: 0,
                count: (draw.vertices.len() / 28) as u32,
                instance_count: 1,
            },
        )
        .expect("a draw");
    }
    ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
    ctx.gpu_submit(encoder).expect("submitted");

    let pixels = ctx.gpu_read_texture(&color, 0, 0).expect("read back");
    for buffer in buffers {
        ctx.gpu_destroy_buffer(buffer);
    }
    if let Some(depth_texture) = depth_texture {
        ctx.gpu_destroy_texture(depth_texture);
    }
    ctx.gpu_destroy_texture(color);
    made.destroy(ctx);
    pixels
}

#[test]
fn a_draw_colors_what_it_covers_and_the_clear_shows_elsewhere() {
    for mut ctx in contexts() {
        let before = ctx.memory_used();
        let left = rect(-1.0, -1.0, 0.0, 1.0, 0.5, RED);
        let pixels = draw_flat(&mut ctx, false, &[FlatDraw::of(&left)]);
        for y in [0, 7, 15] {
            assert_eq!(texel(&pixels, SIZE, 3, y), bytes_of(RED), "left, row {y}");
            assert_eq!(
                texel(&pixels, SIZE, 12, y),
                bytes_of(BLUE),
                "right, row {y}"
            );
        }
        // Up to the middle and not past it: the edge is on a texel boundary.
        assert_eq!(texel(&pixels, SIZE, 7, 8), bytes_of(RED));
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(BLUE));
        assert_eq!(
            ctx.gpu_pipeline_count(),
            0,
            "a destroyed program left a pipeline"
        );
        assert_eq!(ctx.memory_used(), before);
    }
}

/// [`flat`]'s shaders with the position read once a vertex and the color
/// once an instance, from two buffers.
fn instanced(ctx: &mut Validated) -> Made {
    make(
        ctx,
        include_bytes!("gpu_shaders/flat.vert.spv"),
        include_bytes!("gpu_shaders/flat.frag.spv"),
        VertexLayout {
            buffers: vec![
                VertexBufferLayout {
                    binding: 0,
                    stride: 12,
                    step: VertexStep::Vertex,
                },
                VertexBufferLayout {
                    binding: 1,
                    stride: 16,
                    step: VertexStep::Instance,
                },
            ],
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    binding: 0,
                    format: VertexFormat::Float3,
                    offset: 0,
                },
                VertexAttribute {
                    location: 1,
                    binding: 1,
                    format: VertexFormat::Float4,
                    offset: 0,
                },
            ],
        },
        Vec::new(),
    )
}

/// A buffer read once an instance gives every vertex of an instance the
/// same element, and the next instance the next one: one instance of a
/// covering quad shows the first color, and a second over it the second.
/// Read once a vertex, the six vertices would take six colors where the
/// buffer holds three, and the draw would be refused.
#[test]
fn a_buffer_read_once_an_instance_gives_each_instance_its_own_element() {
    for mut ctx in contexts() {
        let made = instanced(&mut ctx);
        let corners: Vec<f32> = [
            [-1.0, -1.0],
            [1.0, -1.0],
            [1.0, 1.0],
            [-1.0, -1.0],
            [1.0, 1.0],
            [-1.0, 1.0],
        ]
        .iter()
        .flat_map(|[x, y]| [*x, *y, 0.5])
        .collect();
        let positions = buffer_of(&mut ctx, &floats(&corners));
        let colors = buffer_of(&mut ctx, &floats(&[RED, GREEN, BLUE].concat()));
        let color = target(&mut ctx, SIZE, SIZE);
        let state = DrawState::default();

        for (instances, shown) in [(1, RED), (2, GREEN)] {
            let mut encoder = ctx.gpu_begin().expect("an encoder");
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(&color, [0.0; 4])],
                    depth_stencil: None,
                },
            )
            .expect("a pass");
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
                    vertex_buffers: &[
                        VertexBufferBinding {
                            binding: 0,
                            buffer: &positions,
                            offset: 0,
                        },
                        VertexBufferBinding {
                            binding: 1,
                            buffer: &colors,
                            offset: 0,
                        },
                    ],
                    indices: None,
                    uniforms: &[],
                    textures: &[],
                    viewport: None,
                    scissor: None,
                    stencil_reference: 0,
                    first: 0,
                    count: 6,
                    instance_count: instances,
                },
            )
            .expect("an instanced draw");
            ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
            ctx.gpu_submit(encoder).expect("submitted");
            let pixels = ctx.gpu_read_texture(&color, 0, 0).expect("read back");
            for (x, y) in [(0, 0), (15, 0), (8, 8), (0, 15), (15, 15)] {
                assert_eq!(
                    texel(&pixels, SIZE, x, y),
                    bytes_of(shown),
                    "{instances} instance(s), at ({x}, {y})"
                );
            }
        }

        ctx.gpu_destroy_texture(color);
        ctx.gpu_destroy_buffer(colors);
        ctx.gpu_destroy_buffer(positions);
        made.destroy(&mut ctx);
    }
}

/// A buffer read once an instance is read `instance_count` times its
/// stride from its offset, with indices or without, and a draw that would
/// read past its end is refused naming the instances; one at the end
/// exactly is drawn.
#[test]
fn a_draw_reading_instances_past_their_buffer_is_refused() {
    for mut ctx in contexts() {
        let made = instanced(&mut ctx);
        let positions = buffer_of(&mut ctx, &floats(&[0.0; 18]));
        // Three colors.
        let colors = buffer_of(&mut ctx, &floats(&[0.0; 12]));
        let indices = buffer_of(&mut ctx, &[0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0]);
        let color = target(&mut ctx, SIZE, SIZE);
        let state = DrawState::default();
        let bound = |offset| {
            [
                VertexBufferBinding {
                    binding: 0,
                    buffer: &positions,
                    offset: 0,
                },
                VertexBufferBinding {
                    binding: 1,
                    buffer: &colors,
                    offset,
                },
            ]
        };
        let at_start = bound(0);
        let one_in = bound(16);
        let draw = Draw {
            program: &made.program,
            state: &state,
            vertex_buffers: &at_start,
            indices: None,
            uniforms: &[],
            textures: &[],
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            first: 0,
            count: 6,
            instance_count: 3,
        };
        let indexed = Draw {
            indices: Some(IndexBinding {
                buffer: &indices,
                offset: 0,
                ty: IndexType::Int16,
            }),
            ..draw
        };

        let mut encoder = ctx.gpu_begin().expect("an encoder");
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, [0.0; 4])],
                depth_stencil: None,
            },
        )
        .expect("a pass");
        for (what, draw) in [
            (
                "a fourth instance",
                Draw {
                    instance_count: 4,
                    ..draw
                },
            ),
            (
                "a fourth instance, indexed",
                Draw {
                    instance_count: 4,
                    ..indexed
                },
            ),
            (
                "three instances from the second",
                Draw {
                    vertex_buffers: &one_in,
                    ..draw
                },
            ),
            (
                "the most instances there can be",
                Draw {
                    instance_count: u32::MAX,
                    ..indexed
                },
            ),
        ] {
            match ctx.gpu_draw(&mut encoder, &draw) {
                Err(Error::LimitExceeded { what: said, .. }) => {
                    assert!(said.contains("instances"), "{what}: refused as {said}")
                }
                other => panic!("{what}: {other:?}"),
            }
        }
        ctx.gpu_draw(&mut encoder, &draw)
            .expect("three instances of three colors");
        ctx.gpu_draw(&mut encoder, &indexed)
            .expect("three instances of three colors, indexed");
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                vertex_buffers: &one_in,
                instance_count: 2,
                ..draw
            },
        )
        .expect("two instances from the second color");
        ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
        ctx.gpu_submit(encoder).expect("submitted");

        ctx.gpu_destroy_texture(color);
        ctx.gpu_destroy_buffer(indices);
        ctx.gpu_destroy_buffer(colors);
        ctx.gpu_destroy_buffer(positions);
        made.destroy(&mut ctx);
    }
}

/// With a depth test, the nearer of two draws shows whichever was drawn
/// first; without one, the later does.
#[test]
fn depth_decides_which_draw_shows() {
    for mut ctx in contexts() {
        let near = full(0.25, GREEN);
        let far = full(0.75, RED);
        let tested = || DrawState {
            depth_write: true,
            depth_compare: CompareFunction::Less,
            ..DrawState::default()
        };
        let with = |v| FlatDraw {
            state: tested(),
            ..FlatDraw::of(v)
        };
        let pixels = draw_flat(&mut ctx, true, &[with(&near), with(&far)]);
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(GREEN), "near first");
        let pixels = draw_flat(&mut ctx, true, &[with(&far), with(&near)]);
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(GREEN), "near last");

        let pixels = draw_flat(&mut ctx, true, &[FlatDraw::of(&near), FlatDraw::of(&far)]);
        assert_eq!(
            texel(&pixels, SIZE, 8, 8),
            bytes_of(RED),
            "untested, later wins"
        );
        // And asking for a depth test in a pass with no depth attachment is
        // a pass with no depth test, as it is upstream.
        let pixels = draw_flat(&mut ctx, false, &[with(&near), with(&far)]);
        assert_eq!(
            texel(&pixels, SIZE, 8, 8),
            bytes_of(RED),
            "no depth attachment"
        );
    }
}

/// Depth drawn at a level and a slice past the first, as a color
/// attachment can be: a level the size of the color target is attached,
/// the slice attached is the one tested and kept, and another slice of the
/// same level is its own. Loading each slice back is checked where the
/// driver loads the right one; elsewhere such a load is refused.
#[test]
fn a_pass_tests_depth_at_one_level_and_slice() {
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let format = depth_format(&ctx);
        let depth = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(format, SIZE * 2, SIZE * 2);
                d.render_target = true;
                d.shader_read = false;
                d.mip_levels = 2;
                d.layers = 2;
                d
            })
            .expect("a depth texture of two levels and two layers");
        let color = target(&mut ctx, SIZE, SIZE);
        let near = buffer_of(&mut ctx, &full(0.25, GREEN));
        let far = buffer_of(&mut ctx, &full(0.75, RED));
        let between = buffer_of(&mut ctx, &full(0.5, GREEN));
        let loads = ctx.capabilities().gpu.subresource_load;

        // One pass over the color target and the depth at `level`, `slice`:
        // cleared to the far plane or loaded, kept, and one draw tested
        // against it. What shows in the middle.
        let mut pass = |slice: u32, load: bool, vertices: &Buffer, write: bool| {
            let state = DrawState {
                depth_write: write,
                depth_compare: CompareFunction::Less,
                ..DrawState::default()
            };
            let mut encoder = ctx.gpu_begin().expect("an encoder");
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(&color, BLUE)],
                    depth_stencil: Some(DepthStencilAttachment {
                        level: 1,
                        slice,
                        depth_load: if load {
                            LoadAction::Load
                        } else {
                            LoadAction::Clear
                        },
                        depth_store: StoreAction::Store,
                        stencil_store: StoreAction::Store,
                        ..DepthStencilAttachment::transient(&depth)
                    }),
                },
            )
            .expect("a pass at level 1");
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: vertices,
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
            ctx.gpu_submit(encoder).expect("submitted");
            let pixels = ctx.gpu_read_texture(&color, 0, 0).expect("read back");
            texel(&pixels, SIZE, 8, 8)
        };

        // Slice 1 cleared, and the near draw written into it.
        assert_eq!(pass(1, false, &near, true), bytes_of(GREEN), "slice 1");
        // Slice 0 cleared: the far draw passes, as nothing nearer is there.
        assert_eq!(pass(0, false, &far, true), bytes_of(RED), "slice 0");
        if loads {
            // Between the two: in front of slice 0's far depth and behind
            // slice 1's near one. Had the passes shared a slice, or the base
            // level been loaded, both would answer alike.
            assert_eq!(
                pass(1, true, &between, false),
                bytes_of(BLUE),
                "slice 1 kept the near depth"
            );
            assert_eq!(
                pass(0, true, &between, false),
                bytes_of(GREEN),
                "slice 0 kept the far depth"
            );
        }

        ctx.gpu_destroy_buffer(between);
        ctx.gpu_destroy_buffer(far);
        ctx.gpu_destroy_buffer(near);
        ctx.gpu_destroy_texture(color);
        ctx.gpu_destroy_texture(depth);
        made.destroy(&mut ctx);
    }
}

/// A face is discarded by its winding, and which winding is the front is
/// the state's to say.
#[test]
fn culling_discards_faces_by_their_winding() {
    for mut ctx in contexts() {
        let quad = full(0.5, RED);
        let culled = |cull_mode, winding| FlatDraw {
            state: DrawState {
                cull_mode,
                winding,
                ..DrawState::default()
            },
            ..FlatDraw::of(&quad)
        };
        // `rect` winds clockwise as seen, so with clockwise fronts these
        // are front faces.
        for (cull, winding, shows) in [
            (CullMode::None, WindingOrder::Clockwise, true),
            (CullMode::BackFace, WindingOrder::Clockwise, true),
            (CullMode::FrontFace, WindingOrder::Clockwise, false),
            (CullMode::BackFace, WindingOrder::CounterClockwise, false),
            (CullMode::FrontFace, WindingOrder::CounterClockwise, true),
        ] {
            let pixels = draw_flat(&mut ctx, false, &[culled(cull, winding)]);
            assert_eq!(
                texel(&pixels, SIZE, 8, 8),
                bytes_of(if shows { RED } else { BLUE }),
                "{cull:?} with {winding:?} fronts"
            );
        }
    }
}

/// Blending combines a draw with what is under it by the state's equation,
/// and a draw with blending off replaces it.
#[test]
fn blending_combines_a_draw_with_what_is_under_it() {
    for mut ctx in contexts() {
        // Premultiplied half red over opaque blue, source over.
        let half = full(0.5, [0.5, 0.0, 0.0, 0.5]);
        let blended = FlatDraw {
            state: DrawState {
                blend: vec![ColorBlend {
                    enabled: true,
                    ..ColorBlend::default()
                }],
                ..DrawState::default()
            },
            ..FlatDraw::of(&half)
        };
        let pixels = draw_flat(&mut ctx, false, &[blended]);
        assert!(
            close(texel(&pixels, SIZE, 8, 8), [128, 0, 128, 255], 1),
            "{:?}",
            texel(&pixels, SIZE, 8, 8)
        );
        let pixels = draw_flat(&mut ctx, false, &[FlatDraw::of(&half)]);
        assert!(
            close(texel(&pixels, SIZE, 8, 8), [128, 0, 0, 128], 1),
            "{:?}",
            texel(&pixels, SIZE, 8, 8)
        );
    }
}

/// One draw writes a stencil value where it lands and a second is kept to
/// where that value is, by the reference each is given.
#[test]
fn stencil_keeps_a_draw_to_where_another_marked() {
    for mut ctx in contexts() {
        let left = rect(-1.0, -1.0, 0.0, 1.0, 0.5, GREEN);
        let everywhere = full(0.5, RED);
        let mut mark = DrawState::default();
        mark.stencil_front.depth_stencil_pass = StencilOperation::SetToReferenceValue;
        mark.stencil_back = mark.stencil_front;
        let mut only_marked = DrawState::default();
        only_marked.stencil_front.compare = CompareFunction::Equal;
        only_marked.stencil_back = only_marked.stencil_front;

        let pixels = draw_flat(
            &mut ctx,
            true,
            &[
                FlatDraw {
                    state: mark.clone(),
                    stencil_reference: 5,
                    ..FlatDraw::of(&left)
                },
                FlatDraw {
                    state: only_marked.clone(),
                    stencil_reference: 5,
                    ..FlatDraw::of(&everywhere)
                },
            ],
        );
        assert_eq!(texel(&pixels, SIZE, 3, 8), bytes_of(RED), "marked");
        assert_eq!(texel(&pixels, SIZE, 12, 8), bytes_of(BLUE), "not marked");

        // Another reference matches nowhere the first wrote, and matches
        // the cleared zero everywhere else.
        let pixels = draw_flat(
            &mut ctx,
            true,
            &[
                FlatDraw {
                    state: mark,
                    stencil_reference: 5,
                    ..FlatDraw::of(&left)
                },
                FlatDraw {
                    state: only_marked,
                    stencil_reference: 0,
                    ..FlatDraw::of(&everywhere)
                },
            ],
        );
        assert_eq!(
            texel(&pixels, SIZE, 3, 8),
            bytes_of(GREEN),
            "marked 5, asked 0"
        );
        assert_eq!(
            texel(&pixels, SIZE, 12, 8),
            bytes_of(RED),
            "cleared 0, asked 0"
        );
    }
}

/// A scissor keeps a draw inside it, and one reaching past the target is
/// clipped to the target and not refused.
#[test]
fn a_scissor_keeps_a_draw_inside_it() {
    for mut ctx in contexts() {
        let quad = full(0.5, RED);
        let inside = |scissor| FlatDraw {
            scissor: Some(scissor),
            ..FlatDraw::of(&quad)
        };
        let pixels = draw_flat(
            &mut ctx,
            false,
            &[inside(Scissor {
                x: 4,
                y: 2,
                width: 6,
                height: 3,
            })],
        );
        assert_eq!(texel(&pixels, SIZE, 4, 2), bytes_of(RED));
        assert_eq!(texel(&pixels, SIZE, 9, 4), bytes_of(RED));
        for (x, y) in [(3, 2), (10, 4), (4, 1), (9, 5)] {
            assert_eq!(texel(&pixels, SIZE, x, y), bytes_of(BLUE), "{x},{y}");
        }
        let pixels = draw_flat(
            &mut ctx,
            false,
            &[inside(Scissor {
                x: 12,
                y: 12,
                width: u32::MAX,
                height: 1000,
            })],
        );
        assert_eq!(texel(&pixels, SIZE, 15, 15), bytes_of(RED));
        assert_eq!(texel(&pixels, SIZE, 11, 15), bytes_of(BLUE));
        let pixels = draw_flat(
            &mut ctx,
            false,
            &[inside(Scissor {
                x: 400,
                y: 0,
                width: 4,
                height: 4,
            })],
        );
        assert_eq!(
            texel(&pixels, SIZE, 15, 0),
            bytes_of(BLUE),
            "wholly outside"
        );
    }
}

/// A viewport places a draw in part of the target, and one of negative
/// height turns it over: the half of clip space with `y` above zero lands in
/// the lower rows with a height above zero, as Vulkan has it, and in the
/// upper rows with the same viewport turned over, as OpenGL and Metal have
/// it. Which way a triangle winds turns over with it.
#[test]
fn a_viewport_places_a_draw_and_a_negative_height_turns_it_over() {
    for mut ctx in contexts() {
        let size = SIZE as f32;
        // Clip space's `y` from 0 to 1, across all of `x`.
        let half = rect(-1.0, 0.0, 1.0, 1.0, 0.5, RED);
        let whole = Viewport {
            x: 0.0,
            y: 0.0,
            width: size,
            height: size,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let turned = Viewport {
            y: size,
            height: -size,
            ..whole
        };
        let with = |viewport, state: DrawState| FlatDraw {
            viewport: Some(viewport),
            state,
            ..FlatDraw::of(&half)
        };
        let rows = |pixels: &[u8]| {
            (
                texel(pixels, SIZE, 8, 2) == bytes_of(RED),
                texel(pixels, SIZE, 8, 13) == bytes_of(RED),
            )
        };

        let pixels = draw_flat(&mut ctx, false, &[with(whole, DrawState::default())]);
        assert_eq!(rows(&pixels), (false, true), "y above zero is below");
        assert_eq!(texel(&pixels, SIZE, 8, 2), bytes_of(BLUE));

        if !ctx.gpu_flips_viewports() {
            // A 1.0 device without `VK_KHR_maintenance1`: refused, and the
            // rest is not this device's to show.
            let made = flat(&mut ctx);
            let color = target(&mut ctx, SIZE, SIZE);
            let buffer = buffer_of(&mut ctx, &half);
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(&color, BLUE)],
                    depth_stencil: None,
                },
            )
            .unwrap();
            let state = DrawState::default();
            let refused = ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: &buffer,
                        offset: 0,
                    }],
                    indices: None,
                    uniforms: &[],
                    textures: &[],
                    viewport: Some(turned),
                    scissor: None,
                    stencil_reference: 0,
                    first: 0,
                    count: 6,
                    instance_count: 1,
                },
            );
            assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
            ctx.gpu_discard(encoder);
            ctx.gpu_destroy_buffer(buffer);
            ctx.gpu_destroy_texture(color);
            made.destroy(&mut ctx);
            eprintln!("this device takes no viewport of negative height");
            continue;
        }
        let pixels = draw_flat(&mut ctx, false, &[with(turned, DrawState::default())]);
        assert_eq!(rows(&pixels), (true, false), "turned over, it is above");
        assert_eq!(texel(&pixels, SIZE, 8, 13), bytes_of(BLUE));
        // The boundary is the middle row either way.
        assert_eq!(texel(&pixels, SIZE, 8, 7), bytes_of(RED));
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(BLUE));

        // The winding is judged in the target, so it turns over too: what
        // one viewport culls as a back face the other draws.
        let culled = |winding| DrawState {
            cull_mode: CullMode::BackFace,
            winding,
            ..DrawState::default()
        };
        let drawn = |ctx: &mut Validated, viewport, winding| {
            let pixels = draw_flat(ctx, false, &[with(viewport, culled(winding))]);
            let (above, below) = rows(&pixels);
            above || below
        };
        let upright = drawn(&mut ctx, whole, WindingOrder::Clockwise);
        assert_eq!(
            drawn(&mut ctx, whole, WindingOrder::CounterClockwise),
            !upright
        );
        assert_eq!(drawn(&mut ctx, turned, WindingOrder::Clockwise), !upright);
        assert_eq!(
            drawn(&mut ctx, turned, WindingOrder::CounterClockwise),
            upright
        );

        // A viewport smaller than the target, turned over: the same half of
        // it, and nothing outside it.
        let quarter = Viewport {
            x: 8.0,
            y: 8.0,
            width: 8.0,
            height: -8.0,
            ..whole
        };
        let pixels = draw_flat(&mut ctx, false, &[with(quarter, DrawState::default())]);
        assert_eq!(texel(&pixels, SIZE, 12, 1), bytes_of(RED));
        assert_eq!(texel(&pixels, SIZE, 12, 6), bytes_of(BLUE));
        for (x, y) in [(4, 1), (12, 12), (4, 12)] {
            assert_eq!(texel(&pixels, SIZE, x, y), bytes_of(BLUE), "{x},{y}");
        }
    }
}

/// The corners of a quad of [`textured`]'s layout, with a texture
/// coordinate at each: position and uv, four vertices for an indexed draw.
fn uv_quad() -> Vec<u8> {
    floats(&[
        -1.0, -1.0, 0.0, 0.0, //
        1.0, -1.0, 1.0, 0.0, //
        1.0, 1.0, 1.0, 1.0, //
        -1.0, 1.0, 0.0, 1.0,
    ])
}

/// The uniform block of [`textured`]: a tint, then an offset and a scale.
fn info(tint: [f32; 4], offset: [f32; 2], scale: [f32; 2]) -> Vec<u8> {
    floats(&[
        tint[0], tint[1], tint[2], tint[3], offset[0], offset[1], scale[0], scale[1],
    ])
}

/// A two by two texture: red, green on top; blue, white below.
fn four_colors(ctx: &mut Validated) -> Texture {
    let texture = ctx
        .gpu_create_texture(&TextureDescriptor::sampled(
            PixelFormat::R8G8B8A8Unorm,
            2,
            2,
        ))
        .expect("a texture");
    #[rustfmt::skip]
    let texels = [
        255, 0, 0, 255,   0, 255, 0, 255,
        0, 0, 255, 255,   255, 255, 255, 255,
    ];
    ctx.gpu_write_texture(&texture, 0, 0, &texels)
        .expect("its texels");
    texture
}

/// An indexed draw reads its vertices through its indices, its placement
/// and tint from a range of a uniform buffer that is not at the buffer's
/// start, and its color from a texture.
#[test]
fn a_draw_reads_its_indices_its_uniforms_and_its_texture() {
    for mut ctx in contexts() {
        let made = textured(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let texture = four_colors(&mut ctx);
        let vertices = buffer_of(&mut ctx, &uv_quad());
        // Sixteen-bit indices after two the draw skips, and thirty-two-bit.
        let short: Vec<u8> = [9u16, 9, 0, 1, 2, 0, 2, 3]
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect();
        let long: Vec<u8> = [0u32, 1, 2, 0, 2, 3]
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect();
        let short = buffer_of(&mut ctx, &short);
        let long = buffer_of(&mut ctx, &long);

        // Two blocks in one buffer, the second at the first offset past the
        // first that the device allows a uniform range to start at.
        let alignment =
            u64::from(ctx.capabilities().gpu.min_uniform_buffer_offset_alignment).max(1);
        let second = 32u64.div_ceil(alignment) * alignment;
        let mut blocks = vec![0u8; second as usize + 32];
        blocks[..32].copy_from_slice(&info([1.0; 4], [0.0, 0.0], [1.0, 1.0]));
        // Half the brightness, in the right half of the target.
        blocks[second as usize..].copy_from_slice(&info(
            [0.5, 0.5, 0.5, 1.0],
            [0.5, 0.0],
            [0.5, 1.0],
        ));
        let uniforms = buffer_of(&mut ctx, &blocks);

        let state = DrawState::default();
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        for (indices, first, offset) in [
            (
                IndexBinding {
                    buffer: &short,
                    offset: 0,
                    ty: IndexType::Int16,
                },
                2,
                0,
            ),
            (
                IndexBinding {
                    buffer: &long,
                    offset: 0,
                    ty: IndexType::Int32,
                },
                0,
                second,
            ),
        ] {
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: &vertices,
                        offset: 0,
                    }],
                    indices: Some(indices),
                    uniforms: &[UniformBinding {
                        binding: 0,
                        buffer: &uniforms,
                        offset,
                        length: 32,
                    }],
                    textures: &[TextureBinding {
                        binding: 1,
                        texture: &texture,
                        sampler: SamplerDescriptor::default(),
                    }],
                    viewport: None,
                    scissor: None,
                    stencil_reference: 0,
                    first,
                    count: 6,
                    instance_count: 1,
                },
            )
            .expect("an indexed draw");
        }
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        assert_eq!(ctx.gpu_pipeline_count(), 1, "one state, one pipeline");

        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        // The first draw: the texture's four texels, a quadrant each.
        assert_eq!(texel(&pixels, SIZE, 2, 2), [255, 0, 0, 255]);
        assert_eq!(texel(&pixels, SIZE, 2, 13), [0, 0, 255, 255]);
        // The second, over the right half: the same four, squeezed into it
        // and at half the brightness.
        for (x, y, want) in [
            (9, 2, [128, 0, 0, 255]),
            (14, 2, [0, 128, 0, 255]),
            (9, 13, [0, 0, 128, 255]),
            (14, 13, [128, 128, 128, 255]),
        ] {
            assert!(
                close(texel(&pixels, SIZE, x, y), want, 1),
                "{x},{y}: {:?}",
                texel(&pixels, SIZE, x, y)
            );
        }

        for buffer in [vertices, short, long, uniforms] {
            ctx.gpu_destroy_buffer(buffer);
        }
        ctx.gpu_destroy_texture(texture);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// Draw the whole target with `made`, sampling `texture` at binding 1 with
/// `x` as the tint's first float, and read it back; or the draw's refusal,
/// with the recording given up. `array.frag` takes `x` as the layer it
/// samples, and the others multiply red by it.
fn sampled_through(
    ctx: &mut Validated,
    made: &Made,
    texture: &Texture,
    x: f32,
) -> Result<Vec<u8>, Error> {
    let color = target(ctx, SIZE, SIZE);
    let vertices = buffer_of(ctx, &uv_quad());
    let indices: Vec<u8> = [0u16, 1, 2, 0, 2, 3]
        .iter()
        .flat_map(|i| i.to_le_bytes())
        .collect();
    let indices = buffer_of(ctx, &indices);
    let uniforms = buffer_of(ctx, &info([x, 1.0, 1.0, 1.0], [0.0, 0.0], [1.0, 1.0]));
    let state = DrawState::default();
    let mut encoder = ctx.gpu_begin().expect("an encoder");
    ctx.gpu_begin_pass(
        &mut encoder,
        &PassTarget {
            colors: vec![ColorAttachment::cleared(&color, BLUE)],
            depth_stencil: None,
        },
    )
    .expect("a pass");
    let drawn = ctx.gpu_draw(
        &mut encoder,
        &Draw {
            program: &made.program,
            state: &state,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: &vertices,
                offset: 0,
            }],
            indices: Some(IndexBinding {
                buffer: &indices,
                offset: 0,
                ty: IndexType::Int16,
            }),
            uniforms: &[UniformBinding {
                binding: 0,
                buffer: &uniforms,
                offset: 0,
                length: 32,
            }],
            textures: &[TextureBinding {
                binding: 1,
                texture,
                sampler: SamplerDescriptor::default(),
            }],
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            first: 0,
            count: 6,
            instance_count: 1,
        },
    );
    let result = match drawn {
        Ok(()) => {
            ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
            ctx.gpu_submit(encoder).expect("submitted");
            Ok(ctx.gpu_read_texture(&color, 0, 0).expect("read back"))
        }
        Err(e) => {
            ctx.gpu_discard(encoder);
            Err(e)
        }
    };
    for buffer in [vertices, indices, uniforms] {
        ctx.gpu_destroy_buffer(buffer);
    }
    ctx.gpu_destroy_texture(color);
    result
}

/// A texture of `ty` and `layers`, 2 by 2, each slice one solid color.
fn solid_slices(ctx: &mut Validated, ty: TextureType, layers: u32, colors: &[[f32; 4]]) -> Texture {
    let texture = ctx
        .gpu_create_texture(&{
            let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 2, 2);
            d.ty = ty;
            d.layers = layers;
            d
        })
        .expect("a texture");
    for (slice, color) in colors.iter().enumerate() {
        ctx.gpu_write_texture(&texture, 0, slice as u32, &bytes_of(*color).repeat(4))
            .expect("its slice");
    }
    texture
}

/// A texture array is sampled by a `sampler2DArray` at the layer the
/// shader asks for, even an array of one layer; a 2D texture of layers is
/// sampled the same way. A texture is refused by name where the shader's
/// sampler is of another shape -- an array or a cube through a `sampler2D`,
/// a 2D texture of one layer through a `sampler2DArray` -- rather than drawn
/// through a view the draw would be undefined with.
#[test]
fn a_texture_array_is_sampled_by_layer_and_only_as_an_array() {
    let other_shape = |result: Result<Vec<u8>, Error>, what: &str| match result {
        Err(Error::Unsupported(why)) if why.contains("another shape") => {}
        other => panic!("{what}: {:?}", other.map(|p| p[..4].to_vec())),
    };
    let shows = |result: Result<Vec<u8>, Error>, color: [f32; 4], what: &str| {
        let pixels = result.unwrap_or_else(|e| panic!("{what}: {e}"));
        for (x, y) in [(2, 2), (13, 13)] {
            assert_eq!(
                texel(&pixels, SIZE, x, y),
                bytes_of(color),
                "{what} at {x},{y}"
            );
        }
    };
    let white = [1.0; 4];
    for mut ctx in contexts() {
        assert!(ctx.capabilities().gpu.texture_arrays);
        let flat_sampler = textured(&mut ctx);
        let array_sampler = textured_with(&mut ctx, include_bytes!("gpu_shaders/array.frag.spv"));
        let cube_sampler = textured_with(&mut ctx, include_bytes!("gpu_shaders/cube.frag.spv"));

        let array = solid_slices(
            &mut ctx,
            TextureType::Texture2DArray,
            3,
            &[RED, GREEN, white],
        );
        for (layer, color) in [(0.0, RED), (1.0, GREEN), (2.0, white)] {
            let result = sampled_through(&mut ctx, &array_sampler, &array, layer);
            shows(result, color, &format!("layer {layer} of an array"));
        }
        let result = sampled_through(&mut ctx, &flat_sampler, &array, 1.0);
        other_shape(result, "an array through a sampler2D");

        let one = solid_slices(&mut ctx, TextureType::Texture2DArray, 1, &[GREEN]);
        let result = sampled_through(&mut ctx, &array_sampler, &one, 0.0);
        shows(result, GREEN, "an array of one layer");
        let result = sampled_through(&mut ctx, &flat_sampler, &one, 1.0);
        other_shape(result, "an array of one layer through a sampler2D");

        let layered = solid_slices(&mut ctx, TextureType::Texture2D, 2, &[RED, white]);
        let result = sampled_through(&mut ctx, &array_sampler, &layered, 1.0);
        shows(result, white, "layer 1 of a 2D texture of layers");
        let result = sampled_through(&mut ctx, &flat_sampler, &layered, 1.0);
        other_shape(result, "a 2D texture of layers through a sampler2D");

        let flat = solid_slices(&mut ctx, TextureType::Texture2D, 1, &[RED]);
        let result = sampled_through(&mut ctx, &flat_sampler, &flat, 1.0);
        shows(result, RED, "a 2D texture");
        let result = sampled_through(&mut ctx, &array_sampler, &flat, 0.0);
        other_shape(result, "a 2D texture of one layer through a sampler2DArray");

        let cube = solid_slices(&mut ctx, TextureType::Cube, 1, &[GREEN; 6]);
        let result = sampled_through(&mut ctx, &cube_sampler, &cube, 1.0);
        shows(result, GREEN, "a cube");
        let result = sampled_through(&mut ctx, &flat_sampler, &cube, 1.0);
        other_shape(result, "a cube through a sampler2D");
        let result = sampled_through(&mut ctx, &array_sampler, &cube, 0.0);
        other_shape(result, "a cube through a sampler2DArray");

        for texture in [array, one, layered, flat, cube] {
            ctx.gpu_destroy_texture(texture);
        }
        for made in [flat_sampler, array_sampler, cube_sampler] {
            made.destroy(&mut ctx);
        }
    }
}

/// A program whose two stages sample one binding as different shapes is
/// refused, and one whose stages agree is made.
#[test]
fn a_binding_two_stages_sample_as_different_shapes_is_refused() {
    for mut ctx in contexts() {
        let vertex = ctx
            .gpu_create_shader(
                ShaderStage::Vertex,
                &words(include_bytes!("gpu_shaders/sampling.vert.spv")),
                "main",
            )
            .unwrap();
        let mut fragments = Vec::new();
        for (bytes, agrees) in [
            (&include_bytes!("gpu_shaders/textured.frag.spv")[..], true),
            (&include_bytes!("gpu_shaders/array.frag.spv")[..], false),
        ] {
            let fragment = ctx
                .gpu_create_shader(ShaderStage::Fragment, &words(bytes), "main")
                .unwrap();
            match ctx.gpu_create_program(
                &vertex,
                &fragment,
                textured_layout(),
                textured_bindings(true),
            ) {
                Ok(program) if agrees => ctx.gpu_destroy_program(program),
                Err(Error::Unsupported(why)) if !agrees => {
                    assert!(why.contains("different shapes"), "{why}")
                }
                other => panic!("agrees {agrees}: {:?}", other.map(|_| ())),
            }
            fragments.push(fragment);
        }
        for fragment in fragments {
            ctx.gpu_destroy_shader(fragment);
        }
        ctx.gpu_destroy_shader(vertex);
    }
}

/// What one pass draws, the next samples, in one submission; and a pass
/// draws into a level and a cube face without disturbing the others.
#[test]
fn a_pass_draws_into_one_level_or_face_and_the_next_pass_samples_it() {
    for mut ctx in contexts() {
        let flat = flat(&mut ctx);
        let textured = textured(&mut ctx);
        let cube = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 8, 8);
                d.ty = TextureType::Cube;
                d.render_target = true;
                d.mip_levels = 2;
                d
            })
            .unwrap();
        // Every face of both levels holds something before the pass, so a
        // pass that touched more than its own would show.
        for level in 0..2 {
            let size = cube.descriptor().level_extent(level);
            for face in 0..6 {
                let gray = vec![40 + face as u8; (size.0 * size.1 * 4) as usize];
                ctx.gpu_write_texture(&cube, level, face, &gray).unwrap();
            }
        }
        let first = target(&mut ctx, SIZE, SIZE);
        let second = target(&mut ctx, SIZE, SIZE);
        let green = buffer_of(&mut ctx, &full(0.5, GREEN));
        let quad = buffer_of(&mut ctx, &uv_quad());
        let indices: Vec<u8> = [0u16, 1, 2, 0, 2, 3]
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect();
        let indices = buffer_of(&mut ctx, &indices);
        let block = buffer_of(
            &mut ctx,
            &info([1.0, 1.0, 1.0, 1.0], [0.0, 0.0], [1.0, 1.0]),
        );
        let state = DrawState::default();
        let draw_green = |buffer| Draw {
            program: &flat.program,
            state: &state,
            vertex_buffers: buffer,
            indices: None,
            uniforms: &[],
            textures: &[],
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            first: 0,
            count: 6,
            instance_count: 1,
        };
        let green_buffer = [VertexBufferBinding {
            binding: 0,
            buffer: &green,
            offset: 0,
        }];

        let mut encoder = ctx.gpu_begin().unwrap();
        // Level 1 of face 3 of the cube, loading what it held, where the
        // driver loads the right thing; where it does not, that pass is
        // refused, and this one clears.
        let loads = ctx.capabilities().gpu.subresource_load;
        let face_pass = |load| PassTarget {
            colors: vec![ColorAttachment {
                level: 1,
                slice: 3,
                load,
                ..ColorAttachment::cleared(&cube, BLUE)
            }],
            depth_stencil: None,
        };
        if !loads {
            assert!(
                matches!(
                    ctx.gpu_begin_pass(&mut encoder, &face_pass(LoadAction::Load)),
                    Err(Error::Unsupported(_))
                ),
                "a load this driver gets wrong was accepted"
            );
        }
        ctx.gpu_begin_pass(
            &mut encoder,
            &face_pass(if loads {
                LoadAction::Load
            } else {
                LoadAction::Clear
            }),
        )
        .unwrap();
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                scissor: Some(Scissor {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 4,
                }),
                ..draw_green(&green_buffer)
            },
        )
        .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();
        // Green into the first target, which the next pass samples.
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&first, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_draw(&mut encoder, &draw_green(&green_buffer))
            .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&second, RED)],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &textured.program,
                state: &state,
                vertex_buffers: &[VertexBufferBinding {
                    binding: 0,
                    buffer: &quad,
                    offset: 0,
                }],
                indices: Some(IndexBinding {
                    buffer: &indices,
                    offset: 0,
                    ty: IndexType::Int16,
                }),
                uniforms: &[UniformBinding {
                    binding: 0,
                    buffer: &block,
                    offset: 0,
                    length: 32,
                }],
                textures: &[TextureBinding {
                    binding: 1,
                    texture: &first,
                    sampler: SamplerDescriptor::default(),
                }],
                viewport: None,
                scissor: None,
                stencil_reference: 0,
                first: 0,
                count: 6,
                instance_count: 1,
            },
        )
        .expect("a draw sampling the target of the pass before");
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();

        let sampled = ctx.gpu_read_texture(&second, 0, 0).unwrap();
        assert_eq!(texel(&sampled, SIZE, 8, 8), bytes_of(GREEN));

        let face = ctx.gpu_read_texture(&cube, 1, 3).unwrap();
        assert_eq!(texel(&face, 4, 0, 0), bytes_of(GREEN), "drawn");
        assert_eq!(
            texel(&face, 4, 3, 3),
            if loads { [43; 4] } else { bytes_of(BLUE) },
            "outside the scissor: what was loaded, or cleared"
        );
        for (level, slice) in [(0, 3), (1, 2), (1, 4), (0, 0)] {
            let other = ctx.gpu_read_texture(&cube, level, slice).unwrap();
            assert!(
                other.iter().all(|b| *b == 40 + slice as u8),
                "level {level} face {slice} was disturbed"
            );
        }

        for buffer in [green, quad, indices, block] {
            ctx.gpu_destroy_buffer(buffer);
        }
        for texture in [cube, first, second] {
            ctx.gpu_destroy_texture(texture);
        }
        flat.destroy(&mut ctx);
        textured.destroy(&mut ctx);
    }
}

/// Four samples resolve to one: a texel an edge crosses is between the two
/// colors, and one inside either is exactly its color.
#[test]
fn a_multisampled_pass_resolves_its_edges() {
    for mut ctx in contexts() {
        if !ctx.capabilities().sample_counts.supports(4) {
            eprintln!("skipping: no four-sample attachments");
            continue;
        }
        let made = flat(&mut ctx);
        let samples = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
                d.storage = StorageMode::DeviceTransient;
                d.sample_count = 4;
                d.ty = TextureType::Texture2DMultisample;
                d.render_target = true;
                d.shader_read = false;
                d
            })
            .expect("a multisampled target");
        let resolved = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 4);
        // One triangle whose long edge runs corner to corner.
        let triangle = floats(
            &[
                [-1.0, -1.0, 0.5, 1.0, 0.0, 0.0, 1.0],
                [1.0, -1.0, 0.5, 1.0, 0.0, 0.0, 1.0],
                [-1.0, 1.0, 0.5, 1.0, 0.0, 0.0, 1.0],
            ]
            .concat(),
        );
        let vertices = buffer_of(&mut ctx, &triangle);
        let state = DrawState::default();

        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment {
                    resolve: Some(&resolved),
                    store: StoreAction::MultisampleResolve,
                    ..ColorAttachment::cleared(&samples, BLUE)
                }],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .expect("a multisampled pass");
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &made.program,
                state: &state,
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
                count: 3,
                instance_count: 1,
            },
        )
        .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();

        let pixels = ctx.gpu_read_texture(&resolved, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 2, 2), bytes_of(RED), "inside");
        assert_eq!(texel(&pixels, SIZE, 13, 13), bytes_of(BLUE), "outside");
        // On the diagonal: some of its samples each side.
        let edge = texel(&pixels, SIZE, 8, 7);
        assert!(
            edge[0] > 0 && edge[0] < 255 && edge[2] > 0 && edge[2] < 255,
            "the edge texel is {edge:?}, not a mix"
        );

        ctx.gpu_destroy_buffer(vertices);
        for texture in [samples, resolved, depth] {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
    }
}

/// A unit cube's 36 vertices, a position and a normal each, faces in the
/// order -Z, +Z, -X, +X, -Y, +Y.
fn cube() -> Vec<u8> {
    let mut vertices = Vec::new();
    for (axis, sign) in [
        (2, -1.0f32),
        (2, 1.0),
        (0, -1.0),
        (0, 1.0),
        (1, -1.0),
        (1, 1.0),
    ] {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        let corner = |a: f32, b: f32| {
            let mut p = [0.0f32; 3];
            p[axis] = 0.5 * sign;
            p[u] = a;
            p[v] = b;
            p
        };
        let mut normal = [0.0f32; 3];
        normal[axis] = sign;
        for (a, b) in [
            (-0.5, -0.5),
            (0.5, -0.5),
            (0.5, 0.5),
            (-0.5, -0.5),
            (0.5, 0.5),
            (-0.5, 0.5),
        ] {
            vertices.extend(corner(a, b));
            vertices.extend(normal);
        }
    }
    floats(&vertices)
}

/// A lit cube, drawn with depth into a texture and read back: the milestone
/// the plan for this module names. The face nearest the eye is drawn first
/// and the ones behind it after, so that only the depth test puts the right
/// one in the middle of the picture, and its brightness is the one its
/// normal and the light give.
#[test]
fn a_lit_cube_shows_its_nearest_face() {
    for mut ctx in contexts() {
        let made = make(
            &mut ctx,
            include_bytes!("gpu_shaders/lit.vert.spv"),
            include_bytes!("gpu_shaders/lit.frag.spv"),
            VertexLayout {
                buffers: vec![VertexBufferLayout {
                    binding: 0,
                    stride: 24,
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
                        format: VertexFormat::Float3,
                        offset: 12,
                    },
                ],
            },
            vec![Binding {
                binding: 0,
                kind: BindingKind::UniformBuffer,
                vertex: true,
                fragment: true,
            }],
        );
        // Turned about Y, then about X, halved, and moved to the middle of
        // the depth range. Column-major, as GLSL reads it.
        let (sy, cy) = 30f32.to_radians().sin_cos();
        let (sx, cx) = 20f32.to_radians().sin_cos();
        let rotation = [
            [cy, sx * sy, -cx * sy],
            [0.0, cx, sx],
            [sy, -sx * cy, cx * cy],
        ];
        let mut scene = Vec::new();
        for column in rotation {
            scene.extend(column.map(|v| v * 0.5));
            scene.push(0.0);
        }
        scene.extend([0.0, 0.0, 0.5, 1.0]);
        // Toward the eye, which looks along +Z.
        scene.extend([0.0, 0.0, -1.0, 0.0]);

        // The face the middle of the picture shows is the one whose normal,
        // turned, points most at the eye; and its brightness is how much.
        let turned_z =
            |n: [f32; 3]| n[0] * rotation[0][2] + n[1] * rotation[1][2] + n[2] * rotation[2][2];
        let nearest = [
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 1.0],
            [-1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 1.0, 0.0],
        ]
        .map(turned_z)
        .into_iter()
        .fold(f32::MAX, f32::min);
        let lit = (-nearest * 255.0).round() as u8;
        assert!(lit > 150, "the test's own arithmetic: {lit}");

        let color = target(&mut ctx, 64, 64);
        let depth = depth_target(&mut ctx, 64, 64, 1);
        let vertices = buffer_of(&mut ctx, &cube());
        let uniforms = buffer_of(&mut ctx, &floats(&scene));
        let vertex_buffers = [VertexBufferBinding {
            binding: 0,
            buffer: &vertices,
            offset: 0,
        }];
        let uniform_ranges = [UniformBinding {
            binding: 0,
            buffer: &uniforms,
            offset: 0,
            length: 80,
        }];
        let mut middle = |state: &DrawState| {
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(&color, BLUE)],
                    depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
                },
            )
            .unwrap();
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state,
                    vertex_buffers: &vertex_buffers,
                    indices: None,
                    uniforms: &uniform_ranges,
                    textures: &[],
                    viewport: None,
                    scissor: None,
                    stencil_reference: 0,
                    first: 0,
                    count: 36,
                    instance_count: 1,
                },
            )
            .expect("the cube");
            ctx.gpu_end_pass(&mut encoder).unwrap();
            ctx.gpu_submit(encoder).unwrap();
            let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
            (texel(&pixels, 64, 32, 32), texel(&pixels, 64, 2, 2))
        };

        let (center, corner) = middle(&DrawState {
            depth_write: true,
            depth_compare: CompareFunction::Less,
            ..DrawState::default()
        });
        assert!(
            close(center, [lit, lit, lit, 255], 2),
            "the middle is {center:?}, and the nearest face is {lit}"
        );
        assert_eq!(corner, bytes_of(BLUE), "the cube does not reach the corner");

        // Without the test the last face drawn over the middle shows, and
        // that one faces away: unlit.
        let (center, _) = middle(&DrawState::default());
        assert!(
            close(center, [0, 0, 0, 255], 2),
            "untested, the middle is {center:?}"
        );

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_buffer(uniforms);
        ctx.gpu_destroy_texture(color);
        ctx.gpu_destroy_texture(depth);
        made.destroy(&mut ctx);
    }
}

/// A pipeline is built for each state a program is drawn with and kept:
/// the same state again builds nothing, and the program's end takes them.
#[test]
fn a_pipeline_is_built_once_for_each_state() {
    for mut ctx in contexts() {
        let quad = full(0.5, RED);
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &quad);
        let states = [
            DrawState::default(),
            DrawState::default(),
            DrawState {
                cull_mode: CullMode::BackFace,
                ..DrawState::default()
            },
            // One blend entry, at its default, is the state with none: the
            // pass has one color attachment either way.
            DrawState {
                blend: vec![ColorBlend::default()],
                ..DrawState::default()
            },
        ];
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        for state in &states {
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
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
            )
            .unwrap();
        }
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        assert_eq!(ctx.gpu_pipeline_count(), 2);

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_pipeline_count(), 0);
    }
}

/// Every draw that names something it should not is refused before the
/// driver sees it, the recording goes on, and what was recorded still
/// submits.
#[test]
fn a_draw_that_names_what_it_should_not_is_refused() {
    for mut ctx in contexts() {
        let flat = flat(&mut ctx);
        let textured = textured(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let unwritten = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                2,
                2,
            ))
            .unwrap();
        let written = four_colors(&mut ctx);
        let six = buffer_of(&mut ctx, &full(0.5, RED));
        let quad = buffer_of(&mut ctx, &uv_quad());
        let indices = buffer_of(&mut ctx, &[0, 0, 1, 0, 2, 0]);
        let block = buffer_of(&mut ctx, &[0u8; 64]);
        let state = DrawState::default();

        let flat_draw = Draw {
            program: &flat.program,
            state: &state,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: &six,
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
        };
        let uniform = UniformBinding {
            binding: 0,
            buffer: &block,
            offset: 0,
            length: 32,
        };
        let sampled = TextureBinding {
            binding: 1,
            texture: &written,
            sampler: SamplerDescriptor::default(),
        };
        let textured_draw = Draw {
            program: &textured.program,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: &quad,
                offset: 0,
            }],
            indices: Some(IndexBinding {
                buffer: &indices,
                offset: 0,
                ty: IndexType::Int16,
            }),
            uniforms: &[uniform],
            textures: &[sampled],
            count: 3,
            ..flat_draw
        };

        let mut encoder = ctx.gpu_begin().unwrap();
        assert!(
            matches!(
                ctx.gpu_draw(&mut encoder, &flat_draw),
                Err(Error::Unsupported(_))
            ),
            "a draw outside a pass"
        );
        assert!(ctx.gpu_end_pass(&mut encoder).is_err(), "no pass to end");
        let pass = PassTarget {
            colors: vec![ColorAttachment::cleared(&color, BLUE)],
            depth_stencil: None,
        };
        ctx.gpu_begin_pass(&mut encoder, &pass).unwrap();
        assert!(
            ctx.gpu_begin_pass(&mut encoder, &pass).is_err(),
            "a pass in a pass"
        );

        let aligned = ctx.capabilities().gpu.min_uniform_buffer_offset_alignment > 1;
        let fills_only = !ctx.capabilities().gpu.fill_mode_non_solid;
        let mut refused = |what: &str, draw: Draw<'_>| {
            assert!(
                ctx.gpu_draw(&mut encoder, &draw).is_err(),
                "{what} was accepted"
            );
        };
        // Vertices: one past the six the buffer holds, by count, by first,
        // by offset, and with numbers that overflow.
        refused(
            "a seventh vertex",
            Draw {
                count: 7,
                ..flat_draw
            },
        );
        refused(
            "a first past the end",
            Draw {
                first: 1,
                ..flat_draw
            },
        );
        refused(
            "an offset past the end",
            Draw {
                vertex_buffers: &[VertexBufferBinding {
                    binding: 0,
                    buffer: &six,
                    offset: 1,
                }],
                ..flat_draw
            },
        );
        refused(
            "an overflowing range",
            Draw {
                first: u32::MAX,
                count: u32::MAX,
                ..flat_draw
            },
        );
        refused(
            "no vertex buffer",
            Draw {
                vertex_buffers: &[],
                ..flat_draw
            },
        );
        refused(
            "a vertex buffer for a slot the program lacks",
            Draw {
                vertex_buffers: &[VertexBufferBinding {
                    binding: 3,
                    buffer: &six,
                    offset: 0,
                }],
                ..flat_draw
            },
        );
        refused(
            "no instances",
            Draw {
                instance_count: 0,
                ..flat_draw
            },
        );

        // Indices: a fourth of the three the buffer holds, and an offset
        // that splits one.
        refused(
            "a fourth index",
            Draw {
                count: 4,
                ..textured_draw
            },
        );
        refused(
            "an index offset that splits an index",
            Draw {
                indices: Some(IndexBinding {
                    buffer: &indices,
                    offset: 1,
                    ty: IndexType::Int16,
                }),
                count: 2,
                ..textured_draw
            },
        );
        // Thirty-two-bit indices are four bytes each: one, of the six bytes.
        refused(
            "wide indices past the end",
            Draw {
                indices: Some(IndexBinding {
                    buffer: &indices,
                    offset: 0,
                    ty: IndexType::Int32,
                }),
                count: 2,
                ..textured_draw
            },
        );

        // Bindings: each one the program has, once, and nothing else.
        refused(
            "no uniform",
            Draw {
                uniforms: &[],
                ..textured_draw
            },
        );
        refused(
            "no texture",
            Draw {
                textures: &[],
                ..textured_draw
            },
        );
        refused(
            "a uniform at a binding that is the texture's",
            Draw {
                uniforms: &[UniformBinding {
                    binding: 1,
                    ..uniform
                }],
                ..textured_draw
            },
        );
        refused(
            "a uniform range past its buffer",
            Draw {
                uniforms: &[UniformBinding {
                    length: 65,
                    ..uniform
                }],
                ..textured_draw
            },
        );
        refused(
            "an empty uniform range",
            Draw {
                uniforms: &[UniformBinding {
                    length: 0,
                    ..uniform
                }],
                ..textured_draw
            },
        );
        if aligned {
            refused(
                "a misaligned uniform range",
                Draw {
                    uniforms: &[UniformBinding {
                        offset: 1,
                        ..uniform
                    }],
                    ..textured_draw
                },
            );
        }
        refused(
            "a texture nothing has written",
            Draw {
                textures: &[TextureBinding {
                    texture: &unwritten,
                    ..sampled
                }],
                ..textured_draw
            },
        );
        refused(
            "the pass's own target, sampled",
            Draw {
                textures: &[TextureBinding {
                    texture: &color,
                    ..sampled
                }],
                ..textured_draw
            },
        );
        refused(
            "bindings for a program that has none",
            Draw {
                uniforms: &[uniform],
                ..flat_draw
            },
        );
        let whole = Viewport {
            x: 0.0,
            y: 0.0,
            width: SIZE as f32,
            height: SIZE as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        for (what, viewport) in [
            (
                "a viewport of no height",
                Viewport {
                    height: 0.0,
                    ..whole
                },
            ),
            (
                "a viewport of no width",
                Viewport {
                    width: 0.0,
                    ..whole
                },
            ),
            (
                "a viewport of negative width",
                Viewport {
                    width: -(SIZE as f32),
                    ..whole
                },
            ),
            (
                "a viewport that is not a number",
                Viewport {
                    y: f32::NAN,
                    ..whole
                },
            ),
            (
                "a viewport without end",
                Viewport {
                    height: f32::NEG_INFINITY,
                    ..whole
                },
            ),
            (
                "a viewport further out than any device's bounds",
                Viewport { x: 1.0e9, ..whole },
            ),
            (
                "a viewport turned over from further up than any device's bounds",
                Viewport {
                    y: -1.0e9,
                    height: -(SIZE as f32),
                    ..whole
                },
            ),
            (
                "a viewport whose depth is past one",
                Viewport {
                    max_depth: 1.5,
                    ..whole
                },
            ),
        ] {
            refused(
                what,
                Draw {
                    viewport: Some(viewport),
                    ..flat_draw
                },
            );
        }
        if fills_only {
            let lines = DrawState {
                polygon_mode: PolygonMode::Line,
                ..DrawState::default()
            };
            refused(
                "a polygon mode the device lacks",
                Draw {
                    state: &lines,
                    ..flat_draw
                },
            );
        }

        // Nothing drawn is a draw, and records nothing; and after all the
        // refusals the pass still takes one that is right, and submits.
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                count: 0,
                ..flat_draw
            },
        )
        .expect("a draw of nothing");
        ctx.gpu_draw(&mut encoder, &flat_draw).expect("a good draw");
        ctx.gpu_draw(&mut encoder, &textured_draw)
            .expect("a good textured draw");
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).expect("submitted after refusals");

        for buffer in [six, quad, indices, block] {
            ctx.gpu_destroy_buffer(buffer);
        }
        for texture in [color, unwritten, written] {
            ctx.gpu_destroy_texture(texture);
        }
        flat.destroy(&mut ctx);
        textured.destroy(&mut ctx);
    }
}

/// A pass over attachments that do not make one is refused, a submission
/// with a pass left open is refused and released, and a recording can be
/// given up.
#[test]
fn a_pass_that_is_not_one_is_refused() {
    for mut ctx in contexts() {
        let color = target(&mut ctx, SIZE, SIZE);
        let smaller = target(&mut ctx, 8, 8);
        let sampled_only = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                SIZE,
                SIZE,
            ))
            .unwrap();
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let before = ctx.memory_used();

        let mut encoder = ctx.gpu_begin().unwrap();
        let mut refused = |what: &str, target: PassTarget<'_>| {
            assert!(
                ctx.gpu_begin_pass(&mut encoder, &target).is_err(),
                "{what} was accepted"
            );
        };
        let cleared = ColorAttachment::cleared(&color, BLUE);
        refused("no attachments", PassTarget::default());
        refused(
            "two sizes",
            PassTarget {
                colors: vec![cleared, ColorAttachment::cleared(&smaller, BLUE)],
                depth_stencil: None,
            },
        );
        refused(
            "one texture twice",
            PassTarget {
                colors: vec![cleared, cleared],
                depth_stencil: None,
            },
        );
        refused(
            "a texture not made to be drawn into",
            PassTarget {
                colors: vec![ColorAttachment::cleared(&sampled_only, BLUE)],
                depth_stencil: None,
            },
        );
        refused(
            "a depth texture as a color",
            PassTarget {
                colors: vec![ColorAttachment::cleared(&depth, BLUE)],
                depth_stencil: None,
            },
        );
        refused(
            "a color texture as depth",
            PassTarget {
                colors: Vec::new(),
                depth_stencil: Some(DepthStencilAttachment::transient(&color)),
            },
        );
        refused(
            "a level the texture lacks",
            PassTarget {
                colors: vec![ColorAttachment {
                    level: 1,
                    ..cleared
                }],
                depth_stencil: None,
            },
        );
        refused(
            "a load of what was never written",
            PassTarget {
                colors: vec![ColorAttachment {
                    load: LoadAction::Load,
                    ..cleared
                }],
                depth_stencil: None,
            },
        );
        refused(
            "a resolve from one sample",
            PassTarget {
                colors: vec![ColorAttachment {
                    resolve: Some(&smaller),
                    store: StoreAction::MultisampleResolve,
                    ..cleared
                }],
                depth_stencil: None,
            },
        );
        refused(
            "a resolving store with nowhere to resolve to",
            PassTarget {
                colors: vec![ColorAttachment {
                    store: StoreAction::StoreAndMultisampleResolve,
                    ..cleared
                }],
                depth_stencil: None,
            },
        );
        // Cleared or not: the device is given the value either way.
        for depth_load in [LoadAction::Clear, LoadAction::DontCare] {
            for depth_clear in [-0.25, 1.5, f32::NAN, f32::INFINITY] {
                refused(
                    "a depth clear value outside zero to one",
                    PassTarget {
                        colors: vec![cleared],
                        depth_stencil: Some(DepthStencilAttachment {
                            depth_load,
                            depth_clear,
                            ..DepthStencilAttachment::transient(&depth)
                        }),
                    },
                );
            }
        }
        refused(
            "a transient attachment stored",
            PassTarget {
                colors: vec![cleared],
                depth_stencil: Some(DepthStencilAttachment {
                    depth_store: StoreAction::Store,
                    ..DepthStencilAttachment::transient(&depth)
                }),
            },
        );
        refused(
            "a depth level the texture lacks",
            PassTarget {
                colors: vec![cleared],
                depth_stencil: Some(DepthStencilAttachment {
                    level: 1,
                    ..DepthStencilAttachment::transient(&depth)
                }),
            },
        );
        refused(
            "a depth slice the texture lacks",
            PassTarget {
                colors: vec![cleared],
                depth_stencil: Some(DepthStencilAttachment {
                    slice: 1,
                    ..DepthStencilAttachment::transient(&depth)
                }),
            },
        );

        // A pass left open: the submission is refused, and what it held is
        // released, as the validation layer checks when the context goes.
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![cleared],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .expect("a pass that is one");
        assert!(matches!(
            ctx.gpu_submit(encoder),
            Err(Error::Unsupported(_))
        ));

        // And one given up, in a pass and out of one.
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![cleared],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_discard(encoder);
        let encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_discard(encoder);

        assert_eq!(ctx.memory_used(), before);
        for texture in [color, smaller, sampled_only, depth] {
            ctx.gpu_destroy_texture(texture);
        }
    }
}

/// A shader that is not one is refused before the driver is given it, and
/// so is a program made of the wrong stages or a layout that contradicts
/// itself.
#[test]
fn a_shader_or_program_that_is_not_one_is_refused() {
    for mut ctx in contexts() {
        let vertex = words(include_bytes!("gpu_shaders/flat.vert.spv"));
        let fragment = words(include_bytes!("gpu_shaders/flat.frag.spv"));
        for (what, stage, module, entry) in [
            ("no words", ShaderStage::Vertex, &[][..], "main"),
            (
                "not SPIR-V",
                ShaderStage::Vertex,
                &[1, 2, 3, 4, 5, 6][..],
                "main",
            ),
            (
                "a truncated module",
                ShaderStage::Vertex,
                &vertex[..vertex.len() - 3],
                "main",
            ),
            (
                "the wrong stage",
                ShaderStage::Fragment,
                &vertex[..],
                "main",
            ),
            (
                "no such entry point",
                ShaderStage::Vertex,
                &vertex[..],
                "start",
            ),
        ] {
            assert!(
                ctx.gpu_create_shader(stage, module, entry).is_err(),
                "{what} was accepted"
            );
        }
        let vs = ctx
            .gpu_create_shader(ShaderStage::Vertex, &vertex, "main")
            .unwrap();
        let fs = ctx
            .gpu_create_shader(ShaderStage::Fragment, &fragment, "main")
            .unwrap();
        assert!(
            ctx.gpu_create_program(&fs, &vs, VertexLayout::default(), Vec::new())
                .is_err(),
            "stages the wrong way round"
        );
        let twice = Binding {
            binding: 0,
            kind: BindingKind::UniformBuffer,
            vertex: true,
            fragment: false,
        };
        assert!(
            ctx.gpu_create_program(&vs, &fs, VertexLayout::default(), vec![twice, twice])
                .is_err(),
            "a binding named twice"
        );
        assert!(
            ctx.gpu_create_program(
                &vs,
                &fs,
                VertexLayout::default(),
                vec![Binding {
                    vertex: false,
                    ..twice
                }]
            )
            .is_err(),
            "a binding neither stage reads"
        );
        assert!(
            ctx.gpu_create_program(
                &vs,
                &fs,
                VertexLayout {
                    buffers: Vec::new(),
                    attributes: vec![VertexAttribute {
                        location: 0,
                        binding: 0,
                        format: VertexFormat::Float3,
                        offset: 0
                    }],
                },
                Vec::new()
            )
            .is_err(),
            "an attribute with no buffer"
        );
        // A stride one past what the device takes, where that is a
        // number, is refused before the driver sees it. An offset past its
        // limit lies outside the vertex on most devices, which is refused
        // for that; the limit's own check is unit-tested beside it.
        let limits = unsafe {
            ctx.raw_instance()
                .get_physical_device_properties(ctx.raw_physical_device())
        }
        .limits;
        if let Some(stride) = limits.max_vertex_input_binding_stride.checked_add(1) {
            let layout = VertexLayout {
                buffers: vec![VertexBufferLayout {
                    binding: 0,
                    stride,
                    step: VertexStep::Vertex,
                }],
                attributes: vec![VertexAttribute {
                    location: 0,
                    binding: 0,
                    format: VertexFormat::Float3,
                    offset: 0,
                }],
            };
            assert!(
                ctx.gpu_create_program(&vs, &fs, layout, Vec::new())
                    .is_err(),
                "a stride of {stride}"
            );
        }
        ctx.gpu_destroy_shader(vs);
        ctx.gpu_destroy_shader(fs);
    }
}

/// On a driver that loads the wrong contents into an attachment that is not
/// its texture's base level and first slice, such a load is refused, color
/// or depth and stencil, and everything short of it is not: a load of the
/// base, and a clear of any level or slice. Withheld here, since the driver that has the defect is
/// Mesa's `pvr` and the refusal has to be tested where there is none.
#[test]
fn a_load_the_driver_would_get_wrong_is_refused() {
    use emblema_hal::{Capability, Withheld};
    for device in [DevicePreference::Auto, DevicePreference::Software] {
        let Ok(mut ctx) = Validated::with_config(ContextConfig {
            device,
            withheld: Withheld::of(Capability::SubresourceLoad),
            ..Default::default()
        }) else {
            continue;
        };
        assert!(!ctx.capabilities().gpu.subresource_load);
        let texture = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 8, 8);
                d.render_target = true;
                d.mip_levels = 2;
                d.layers = 2;
                d
            })
            .unwrap();
        for level in 0..2 {
            let (w, h) = texture.descriptor().level_extent(level);
            for slice in 0..2 {
                let bytes = vec![7u8; (w * h * 4) as usize];
                ctx.gpu_write_texture(&texture, level, slice, &bytes)
                    .unwrap();
            }
        }
        let pass = |level, slice, load| PassTarget {
            colors: vec![ColorAttachment {
                level,
                slice,
                load,
                ..ColorAttachment::cleared(&texture, BLUE)
            }],
            depth_stencil: None,
        };
        let mut encoder = ctx.gpu_begin().unwrap();
        for (level, slice) in [(1, 0), (0, 1), (1, 1)] {
            assert!(
                matches!(
                    ctx.gpu_begin_pass(&mut encoder, &pass(level, slice, LoadAction::Load)),
                    Err(Error::Unsupported(_))
                ),
                "a load of level {level} slice {slice}"
            );
            ctx.gpu_begin_pass(&mut encoder, &pass(level, slice, LoadAction::Clear))
                .expect("a clear of any level and slice");
            ctx.gpu_end_pass(&mut encoder).unwrap();
        }
        ctx.gpu_begin_pass(&mut encoder, &pass(0, 0, LoadAction::Load))
            .expect("a load of the base level's first slice");
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        // The base was loaded and kept; the last one cleared was cleared.
        assert_eq!(ctx.gpu_read_texture(&texture, 0, 0).unwrap()[..4], [7; 4]);
        assert_eq!(
            ctx.gpu_read_texture(&texture, 1, 1).unwrap()[..4],
            bytes_of(BLUE)
        );
        ctx.gpu_destroy_texture(texture);

        // The same of a depth and stencil attachment, for depth and for
        // stencil, once each level and slice holds something: stored first,
        // so that the refusal is this one and not that of loading nothing.
        let format = depth_format(&ctx);
        let depth = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(format, 8, 8);
                d.render_target = true;
                d.shader_read = false;
                d.mip_levels = 2;
                d.layers = 2;
                d
            })
            .unwrap();
        let depth_pass = |level, slice, depth_load, stencil_load| PassTarget {
            colors: Vec::new(),
            depth_stencil: Some(DepthStencilAttachment {
                level,
                slice,
                depth_load,
                stencil_load,
                depth_store: StoreAction::Store,
                stencil_store: StoreAction::Store,
                ..DepthStencilAttachment::transient(&depth)
            }),
        };
        let clear = LoadAction::Clear;
        let mut encoder = ctx.gpu_begin().unwrap();
        for (level, slice) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            ctx.gpu_begin_pass(&mut encoder, &depth_pass(level, slice, clear, clear))
                .expect("a clear of any level and slice");
            ctx.gpu_end_pass(&mut encoder).unwrap();
        }
        for (level, slice) in [(1, 0), (0, 1), (1, 1)] {
            for (depth_load, stencil_load) in [(LoadAction::Load, clear), (clear, LoadAction::Load)]
            {
                assert!(
                    matches!(
                        ctx.gpu_begin_pass(
                            &mut encoder,
                            &depth_pass(level, slice, depth_load, stencil_load)
                        ),
                        Err(Error::Unsupported(why)) if why.contains("loads the base")
                    ),
                    "a depth {depth_load:?}, stencil {stencil_load:?} of level {level} \
                     slice {slice}"
                );
            }
        }
        ctx.gpu_begin_pass(
            &mut encoder,
            &depth_pass(0, 0, LoadAction::Load, LoadAction::Load),
        )
        .expect("a depth and stencil load of the base level's first slice");
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        ctx.gpu_destroy_texture(depth);
    }
}

/// One draw of [`flat`]'s six vertices from `vertices` into a pass over
/// `color`, cleared to blue, recorded into `encoder`.
fn record_flat(
    ctx: &mut Validated,
    encoder: &mut emblema_hal_vulkan::gpu::Encoder,
    program: &Program,
    vertices: &Buffer,
    color: &Texture,
) {
    let state = DrawState::default();
    ctx.gpu_begin_pass(
        encoder,
        &PassTarget {
            colors: vec![ColorAttachment::cleared(color, BLUE)],
            depth_stencil: None,
        },
    )
    .expect("a pass");
    ctx.gpu_draw(
        encoder,
        &Draw {
            program,
            state: &state,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: vertices,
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
    ctx.gpu_end_pass(encoder).expect("the pass ended");
}

/// A submission is not waited for: it says when the device has finished,
/// and what it drew is there once it has.
#[test]
fn a_deferred_submission_finishes_on_its_own() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        let submission = ctx.gpu_submit_deferred(encoder).expect("submitted");
        // Asked without waiting, it has an answer either way; given time,
        // the answer is yes.
        ctx.gpu_wait(&submission, Duration::ZERO).expect("asked");
        assert!(
            ctx.gpu_wait(&submission, Duration::from_secs(30)).unwrap(),
            "a small pass took more than thirty seconds"
        );
        ctx.gpu_retire(submission).expect("retired");
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A waiter goes to another thread, which blocks on the submission while
/// this one goes on using the context (#565).
#[test]
fn a_submission_is_waited_for_from_another_thread() {
    use std::time::Duration;
    fn sendable<T: Send + Sync + Clone + 'static>(_: &T) {}
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let other = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        let submission = ctx.gpu_submit_deferred(encoder).expect("submitted");
        let waiter = submission.waiter();
        sendable(&waiter);
        let helper = std::thread::spawn({
            let waiter = waiter.clone();
            move || waiter.wait(Duration::from_secs(30))
        });
        // The context is not waited for by the helper: it records and
        // submits meanwhile.
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &other);
        ctx.gpu_submit(encoder)
            .expect("a second submission meanwhile");
        assert!(
            helper.join().expect("the helper ran").expect("waited"),
            "a small pass took more than thirty seconds"
        );
        // What the helper learned is what the context says, without a wait.
        assert!(ctx.gpu_wait(&submission, Duration::ZERO).unwrap());
        assert!(submission.waiter().wait(Duration::ZERO).unwrap());
        ctx.gpu_retire(submission).expect("retired");
        // Retired: the fence is gone, and the answer is not.
        assert!(waiter.wait(Duration::ZERO).unwrap());
        assert!(waiter.wait(Duration::from_secs(1)).unwrap());
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));
        for texture in [color, other] {
            ctx.gpu_destroy_texture(texture);
        }
        ctx.gpu_destroy_buffer(vertices);
        made.destroy(&mut ctx);
    }
}

/// Helpers ask in short waits, over and over, while the context retires the
/// submission under them: the fence is destroyed with none of them on it.
/// The validation layer, which these contexts run under, reports a fence
/// destroyed while another thread waits on it.
#[test]
fn a_submission_is_retired_while_it_is_waited_for() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        for round in 0..40 {
            let mut encoder = ctx.gpu_begin().unwrap();
            record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
            let submission = ctx.gpu_submit_deferred(encoder).expect("submitted");
            let waiter = submission.waiter();
            let helpers: Vec<_> = (0..3)
                .map(|_| {
                    let waiter = waiter.clone();
                    std::thread::spawn(move || {
                        let started = std::time::Instant::now();
                        while !waiter.wait(Duration::from_micros(50)).expect("waited") {
                            assert!(started.elapsed() < Duration::from_secs(30));
                        }
                    })
                })
                .collect();
            // Every other round the submission is dropped instead, and the
            // context releases it when next asked for anything, which it is
            // while the helpers are still asking.
            if round % 2 == 0 {
                ctx.gpu_retire(submission).expect("retired");
            } else {
                drop(submission);
                while helpers.iter().any(|helper| !helper.is_finished()) {
                    let encoder = ctx.gpu_begin().expect("a recording");
                    ctx.gpu_discard(encoder);
                }
            }
            for helper in helpers {
                helper.join().expect("a helper finished");
            }
        }
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A waiter kept past its context answers that the submission is over, and
/// so does one asked for only then. A submission kept past it with a waiter
/// keeps the device, and its fence is destroyed before the device is, which
/// the validation layer would report otherwise.
#[test]
fn a_waiter_outlives_its_context() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let mut submissions = Vec::new();
        for _ in 0..3 {
            let mut encoder = ctx.gpu_begin().unwrap();
            record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
            submissions.push(ctx.gpu_submit_deferred(encoder).expect("submitted"));
        }
        let kept = submissions.pop().expect("three");
        let dropped = submissions.pop().expect("two");
        let retired = submissions.pop().expect("one");
        let waiters = [kept.waiter(), dropped.waiter(), retired.waiter()];
        drop(dropped);
        ctx.gpu_retire(retired).expect("retired");
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
        let log = ctx.validation_log();
        drop(ctx);
        for waiter in &waiters {
            assert!(waiter.wait(Duration::from_secs(5)).expect("asked"));
        }
        // The same submission asked again, from another thread.
        let again = kept.waiter();
        let helper = std::thread::spawn(move || again.wait(Duration::from_secs(5)));
        assert!(helper.join().expect("the helper ran").expect("asked"));
        // The device goes here, after the fence nothing else destroyed.
        drop(kept);
        drop(waiters);
        assert!(
            log.is_clean(),
            "the device went with something of it left: {:?}",
            log.messages()
        );
    }
}

/// A submission kept past its context, with no waiter asked for until
/// then: it keeps the device, answers that it finished, which the context
/// waited for on its way, and leaves nothing on the device when it goes.
#[test]
fn a_submission_kept_past_its_context_takes_its_fence_with_it() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let encoder = ctx.gpu_begin().expect("a recording");
        let kept = ctx.gpu_submit_deferred(encoder).expect("submitted");
        let log = ctx.validation_log();
        // The wrapper checks the log here, the device still alive.
        drop(ctx);
        let late = kept.waiter();
        assert!(late.wait(Duration::ZERO).expect("asked"));
        let helper = std::thread::spawn(move || late.wait(Duration::from_secs(5)));
        assert!(helper.join().expect("the helper ran").expect("asked"));
        drop(kept);
        assert!(
            log.is_clean(),
            "the device went with something of it left: {:?}",
            log.messages()
        );
    }
}

/// A vertex stage reads what the submission before it wrote, with nothing
/// waited for between them: the barrier that ends the first covers the
/// second.
///
/// What is read decides which half of the target the geometry lands in, and
/// changes every time. The target is several tiles wide, so a device that
/// bins geometry before the write has landed files it under the other half's
/// tiles, and the half it belongs in comes out without it (#474: Mesa's
/// V3DV). The texture is large so that writing it takes a while.
#[test]
fn a_vertex_stage_reads_what_the_submission_before_it_wrote() {
    const WIDE: u32 = 256;
    const SOURCE: u32 = 1024;
    for mut ctx in contexts() {
        // Here the source has to be a render target, and a device that
        // cannot read one says so; see the test of what is refused then.
        if !ctx.gpu_limits().vertex_reads_render_targets {
            eprintln!(
                "skipping {}: its vertex stage cannot read a render target",
                ctx.capabilities().device_name
            );
            continue;
        }
        let flat = flat(&mut ctx);
        let placed = make(
            &mut ctx,
            include_bytes!("gpu_shaders/placed.vert.spv"),
            include_bytes!("gpu_shaders/flat.frag.spv"),
            flat_layout(),
            vec![Binding {
                binding: 0,
                kind: BindingKind::SampledTexture,
                vertex: true,
                fragment: false,
            }],
        );
        let source = target(&mut ctx, SOURCE, SOURCE);
        let color = target(&mut ctx, WIDE, WIDE);
        let other = target(&mut ctx, SIZE, SIZE);
        let quad = buffer_of(&mut ctx, &full(0.5, RED));
        let sides = [BLUE, RED].map(|c| buffer_of(&mut ctx, &full(0.5, c)));
        let texels = [0u8, 255].map(|v| vec![v; (SOURCE * SOURCE * 4) as usize]);
        let state = DrawState::default();
        let mut wrong = Vec::new();
        // Filled by a write, by a pass submitted before or by one in the same
        // recording; and read by the pass after it or by the second after it,
        // whose own wait a first that reads no texture in its vertex stage
        // must not use up.
        let written = (false, "written");
        let drawn = (true, "drawn before");
        let here = (true, "drawn in the same recording");
        let cases = [written, drawn, here].map(|how| [(how, false), (how, true)]);
        for ((drawn, how), behind) in cases.into_iter().flatten() {
            let same = how == here.1;
            for round in 0..16 {
                let right = round % 2;
                let mut before = None;
                if !drawn {
                    ctx.gpu_write_texture(&source, 0, 0, &texels[right])
                        .expect("its texels");
                }
                let mut encoder = ctx.gpu_begin().unwrap();
                if drawn {
                    record_flat(
                        &mut ctx,
                        &mut encoder,
                        &flat.program,
                        &sides[right],
                        &source,
                    );
                }
                if drawn && !same {
                    before = Some(ctx.gpu_submit_deferred(encoder).expect("submitted"));
                    encoder = ctx.gpu_begin().unwrap();
                }
                if behind {
                    record_flat(&mut ctx, &mut encoder, &flat.program, &quad, &other);
                }
                ctx.gpu_begin_pass(
                    &mut encoder,
                    &PassTarget {
                        colors: vec![ColorAttachment::cleared(&color, BLUE)],
                        depth_stencil: None,
                    },
                )
                .unwrap();
                ctx.gpu_draw(
                    &mut encoder,
                    &Draw {
                        program: &placed.program,
                        state: &state,
                        vertex_buffers: &[VertexBufferBinding {
                            binding: 0,
                            buffer: &quad,
                            offset: 0,
                        }],
                        indices: None,
                        uniforms: &[],
                        textures: &[TextureBinding {
                            binding: 0,
                            texture: &source,
                            sampler: SamplerDescriptor::default(),
                        }],
                        viewport: None,
                        scissor: None,
                        stencil_reference: 0,
                        first: 0,
                        count: 6,
                        instance_count: 1,
                    },
                )
                .expect("a draw");
                ctx.gpu_end_pass(&mut encoder).unwrap();
                let after = ctx.gpu_submit_deferred(encoder).expect("submitted");
                for submission in before.into_iter().chain([after]) {
                    ctx.gpu_retire(submission).expect("retired");
                }
                let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
                let off = (0..WIDE * WIDE)
                    .filter(|i| {
                        let (x, y) = (i % WIDE, i / WIDE);
                        let covered = (x >= WIDE / 2) == (right == 1);
                        let want = bytes_of(if covered { RED } else { BLUE });
                        texel(&pixels, WIDE, x, y) != want
                    })
                    .count();
                if off != 0 {
                    let pass = if behind { "second pass" } else { "first pass" };
                    wrong.push((how, pass, round, off));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{}: (how the texture was filled, what read it, round, pixels wrong): {wrong:?}",
            ctx.capabilities().device_name
        );
        for buffer in sides.into_iter().chain([quad]) {
            ctx.gpu_destroy_buffer(buffer);
        }
        ctx.gpu_destroy_texture(source);
        ctx.gpu_destroy_texture(other);
        ctx.gpu_destroy_texture(color);
        placed.destroy(&mut ctx);
        flat.destroy(&mut ctx);
    }
}

/// Where a vertex stage cannot read a texture made as a render target, a draw
/// that would is refused before the driver sees it, and nothing else is: the
/// vertex stage reads any other texture, and the fragment stage reads a
/// render target, whether or not the vertex stage declares it too.
#[test]
fn a_vertex_stage_s_read_of_a_render_target_is_refused_where_it_crashes() {
    for mut ctx in contexts() {
        ctx.gpu_withhold_vertex_reads_of_render_targets();
        assert!(!ctx.gpu_limits().vertex_reads_render_targets);
        let at_zero = |vertex, fragment| {
            vec![Binding {
                binding: 0,
                kind: BindingKind::SampledTexture,
                vertex,
                fragment,
            }]
        };
        let placed = make(
            &mut ctx,
            include_bytes!("gpu_shaders/placed.vert.spv"),
            include_bytes!("gpu_shaders/flat.frag.spv"),
            flat_layout(),
            at_zero(true, false),
        );
        let tinted = make(
            &mut ctx,
            include_bytes!("gpu_shaders/declared.vert.spv"),
            include_bytes!("gpu_shaders/tinted.frag.spv"),
            flat_layout(),
            at_zero(true, true),
        );
        let color = target(&mut ctx, SIZE, SIZE);
        let drawn = target(&mut ctx, SIZE, SIZE);
        let plain = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                SIZE,
                SIZE,
            ))
            .expect("a texture that is no render target");
        let white = vec![255; (SIZE * SIZE * 4) as usize];
        for texture in [&drawn, &plain] {
            ctx.gpu_write_texture(texture, 0, 0, &white).unwrap();
        }
        let quad = buffer_of(&mut ctx, &full(0.5, RED));
        // Depth is a render target like color. Cleared to 1, it reads as red.
        // Not on the GC7000UL, which samples none of these formats: a layer
        // on the board measured says it does, to one query and not another,
        // and the validation layer asks the other and reports the texture.
        let samples_depth = !ctx.capabilities().device_name.starts_with("VeriSilicon");
        let format = [PixelFormat::D24UnormS8Uint, PixelFormat::D32FloatS8Uint]
            .into_iter()
            .find(|&format| {
                let support = ctx.gpu_format_support(format);
                support.depth_stencil_target && (support.sampled || !samples_depth)
            })
            .expect("a depth format that can be sampled");
        let mut desc = TextureDescriptor::sampled(format, SIZE, SIZE);
        desc.render_target = true;
        desc.shader_read = samples_depth;
        let depth = ctx.gpu_create_texture(&desc).expect("a depth target");
        let mut encoder = ctx.gpu_begin().unwrap();
        let mut attached = DepthStencilAttachment::transient(&depth);
        attached.depth_store = StoreAction::Store;
        attached.depth_clear = 1.0;
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![],
                depth_stencil: Some(attached),
            },
        )
        .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).expect("submitted");

        // Each program with each texture, whether it is refused, and what is
        // at the left of the target when it is not; the right is red.
        for (made, texture, refused, left) in [
            (&placed, &drawn, true, BLUE),
            (&placed, &depth, true, BLUE),
            (&placed, &plain, false, BLUE),
            (&tinted, &drawn, false, RED),
            (&tinted, &depth, false, RED),
            (&tinted, &plain, false, RED),
        ] {
            if !samples_depth && std::ptr::eq(texture, &depth) {
                continue;
            }
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(&color, BLUE)],
                    depth_stencil: None,
                },
            )
            .unwrap();
            let result = ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &DrawState::default(),
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: &quad,
                        offset: 0,
                    }],
                    indices: None,
                    uniforms: &[],
                    textures: &[TextureBinding {
                        binding: 0,
                        texture,
                        sampler: SamplerDescriptor::default(),
                    }],
                    viewport: None,
                    scissor: None,
                    stencil_reference: 0,
                    first: 0,
                    count: 6,
                    instance_count: 1,
                },
            );
            assert_eq!(matches!(result, Err(Error::Unsupported(_))), refused);
            ctx.gpu_end_pass(&mut encoder).unwrap();
            ctx.gpu_submit(encoder).expect("submitted");
            if refused {
                continue;
            }
            result.expect("a draw");
            let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
            assert_eq!(texel(&pixels, SIZE, 2, 8), bytes_of(left));
            assert_eq!(texel(&pixels, SIZE, 13, 8), bytes_of(RED));
        }
        ctx.gpu_destroy_buffer(quad);
        for texture in [color, drawn, depth, plain] {
            ctx.gpu_destroy_texture(texture);
        }
        placed.destroy(&mut ctx);
        tinted.destroy(&mut ctx);
    }
}

/// A draw reads the vertices the submission before it copied into their
/// buffer, with nothing waited for between them, as
/// `a_vertex_stage_reads_what_the_submission_before_it_wrote` does a
/// texture's texels: they are the last of a large copy, and put the geometry
/// in the other half of the target every time (#474).
#[test]
fn a_draw_reads_the_vertices_the_submission_before_it_copied() {
    const WIDE: u32 = 256;
    const SOURCE: u32 = 1024;
    for mut ctx in contexts() {
        let flat = flat(&mut ctx);
        let color = target(&mut ctx, WIDE, WIDE);
        let size = (SOURCE * SOURCE * 4) as usize;
        let halves = [
            rect(-1.0, -1.0, 0.0, 1.0, 0.5, RED),
            rect(0.0, -1.0, 1.0, 1.0, 0.5, RED),
        ];
        let first = size - halves[0].len();
        let sources = halves.map(|vertices| {
            let mut texels = vec![0u8; size];
            texels[first..].copy_from_slice(&vertices);
            let source = target(&mut ctx, SOURCE, SOURCE);
            ctx.gpu_write_texture(&source, 0, 0, &texels)
                .expect("its texels");
            source
        });
        let vertices = buffer_of(&mut ctx, &vec![0u8; size]);
        let state = DrawState::default();
        let mut wrong = Vec::new();
        for round in 0..16 {
            let right = round % 2;
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_copy_texture_to_buffer(
                &mut encoder,
                &sources[right],
                TextureRegion::whole(&sources[right], 0, 0),
                &vertices,
                0,
            )
            .expect("a copy");
            let copy = ctx.gpu_submit_deferred(encoder).expect("submitted");
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(&color, BLUE)],
                    depth_stencil: None,
                },
            )
            .unwrap();
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &flat.program,
                    state: &state,
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: &vertices,
                        offset: first as u64,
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
            ctx.gpu_end_pass(&mut encoder).unwrap();
            let after = ctx.gpu_submit_deferred(encoder).expect("submitted");
            for submission in [copy, after] {
                ctx.gpu_retire(submission).expect("retired");
            }
            let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
            let off = (0..WIDE * WIDE)
                .filter(|i| {
                    let (x, y) = (i % WIDE, i / WIDE);
                    let covered = (x >= WIDE / 2) == (right == 1);
                    texel(&pixels, WIDE, x, y) != bytes_of(if covered { RED } else { BLUE })
                })
                .count();
            if off != 0 {
                wrong.push((round, off));
            }
        }
        assert!(
            wrong.is_empty(),
            "{}: (round, pixels wrong): {wrong:?}",
            ctx.capabilities().device_name
        );
        ctx.gpu_destroy_buffer(vertices);
        for texture in sources.into_iter().chain([color]) {
            ctx.gpu_destroy_texture(texture);
        }
        flat.destroy(&mut ctx);
    }
}

/// What a recording or an unfinished submission used is kept when it is
/// destroyed, and released when that one is over: the picture is right,
/// the layer sees nothing destroyed in use, and the memory comes back.
#[test]
fn what_a_submission_uses_outlives_its_destruction() {
    for mut ctx in contexts() {
        let before = ctx.memory_used();
        let flat_made = flat(&mut ctx);
        let textured_made = textured(&mut ctx);
        let first = target(&mut ctx, SIZE, SIZE);
        let second = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, GREEN));
        let quad = buffer_of(&mut ctx, &uv_quad());
        let indices: Vec<u8> = [0u16, 1, 2, 0, 2, 3]
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect();
        let indices = buffer_of(&mut ctx, &indices);
        let block = buffer_of(&mut ctx, &info([1.0; 4], [0.0, 0.0], [1.0, 1.0]));
        let state = DrawState::default();

        // Green into the first target, then the first target sampled into
        // the second: every kind of thing a draw uses.
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(
            &mut ctx,
            &mut encoder,
            &flat_made.program,
            &vertices,
            &first,
        );
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&second, RED)],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &textured_made.program,
                state: &state,
                vertex_buffers: &[VertexBufferBinding {
                    binding: 0,
                    buffer: &quad,
                    offset: 0,
                }],
                indices: Some(IndexBinding {
                    buffer: &indices,
                    offset: 0,
                    ty: IndexType::Int16,
                }),
                uniforms: &[UniformBinding {
                    binding: 0,
                    buffer: &block,
                    offset: 0,
                    length: 32,
                }],
                textures: &[TextureBinding {
                    binding: 1,
                    texture: &first,
                    sampler: SamplerDescriptor::default(),
                }],
                viewport: None,
                scissor: None,
                stencil_reference: 0,
                first: 0,
                count: 6,
                instance_count: 1,
            },
        )
        .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();

        // Half destroyed while it is still being recorded, half after it is
        // submitted and before it is retired.
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_buffer(quad);
        flat_made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_kept_count(), 3, "two buffers and a program");
        let submission = ctx.gpu_submit_deferred(encoder).unwrap();
        ctx.gpu_destroy_buffer(indices);
        ctx.gpu_destroy_buffer(block);
        ctx.gpu_destroy_texture(first);
        textured_made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_kept_count(), 7);
        assert!(ctx.memory_used() != before, "kept, so still counted");

        ctx.gpu_retire(submission).unwrap();
        assert_eq!(ctx.gpu_kept_count(), 0);
        let pixels = ctx.gpu_read_texture(&second, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(GREEN));
        ctx.gpu_destroy_texture(second);
        assert_eq!(ctx.memory_used(), before);

        // Something nothing unfinished uses goes at once.
        let idle = buffer_of(&mut ctx, &[1, 2, 3, 4]);
        ctx.gpu_destroy_buffer(idle);
        assert_eq!(ctx.gpu_kept_count(), 0);
        assert_eq!(ctx.memory_used(), before);

        // And a recording given up releases what was kept for it.
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_kept_count(), 3);
        ctx.gpu_discard(encoder);
        assert_eq!(ctx.gpu_kept_count(), 0);
        assert_eq!(ctx.memory_used(), before);
    }
}

/// A buffer written after a draw was recorded with it does not change what
/// that draw reads: each draw sees the buffer as it was when the draw was
/// recorded, whether the write comes while recording or after submitting.
#[test]
fn a_write_does_not_reach_a_draw_already_recorded() {
    for mut ctx in contexts() {
        let before = ctx.memory_used();
        let made = flat(&mut ctx);
        let targets: Vec<Texture> = (0..3).map(|_| target(&mut ctx, SIZE, SIZE)).collect();
        let mut vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let whole = vertices.size();

        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(
            &mut ctx,
            &mut encoder,
            &made.program,
            &vertices,
            &targets[0],
        );
        // While still recording: the whole buffer, in green.
        ctx.gpu_write_buffer(&mut vertices, 0, &full(0.5, GREEN))
            .unwrap();
        assert_eq!(ctx.gpu_kept_count(), 1, "the memory the first draw reads");
        record_flat(
            &mut ctx,
            &mut encoder,
            &made.program,
            &vertices,
            &targets[1],
        );
        let first = ctx.gpu_submit_deferred(encoder).unwrap();

        // After submitting: only the first vertex's color, so the rest of
        // what the buffer held has to come with it. White in one corner.
        ctx.gpu_write_buffer(&mut vertices, 12, &floats(&[1.0, 1.0, 1.0, 1.0]))
            .unwrap();
        assert_eq!(vertices.size(), whole);
        assert_eq!(ctx.gpu_kept_count(), 2);
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(
            &mut ctx,
            &mut encoder,
            &made.program,
            &vertices,
            &targets[2],
        );
        let second = ctx.gpu_submit_deferred(encoder).unwrap();

        ctx.gpu_retire(first).unwrap();
        ctx.gpu_retire(second).unwrap();
        assert_eq!(ctx.gpu_kept_count(), 0);

        let read = |ctx: &mut Validated, index: usize| {
            ctx.gpu_read_texture(&targets[index], 0, 0).unwrap()
        };
        let pixels = read(&mut ctx, 0);
        assert_eq!(
            texel(&pixels, SIZE, 12, 12),
            bytes_of(RED),
            "recorded before any write"
        );
        let pixels = read(&mut ctx, 1);
        assert_eq!(
            texel(&pixels, SIZE, 12, 12),
            bytes_of(GREEN),
            "after the first"
        );
        assert_eq!(texel(&pixels, SIZE, 0, 0), bytes_of(GREEN));
        let pixels = read(&mut ctx, 2);
        // The rewritten vertex is one corner of the upper right triangle
        // only. The lower left one, which it is no part of, is the green the
        // buffer held; the upper right one runs toward white at that corner.
        assert_eq!(
            texel(&pixels, SIZE, 2, 13),
            bytes_of(GREEN),
            "what it held, kept"
        );
        let corner = texel(&pixels, SIZE, 2, 0);
        assert!(
            corner[0] > 200 && corner[1] == 255 && corner[2] > 200,
            "the rewritten corner is {corner:?}"
        );

        // With nothing unfinished, a write is in place: nothing is kept.
        ctx.gpu_write_buffer(&mut vertices, 0, &full(0.5, RED))
            .unwrap();
        assert_eq!(ctx.gpu_kept_count(), 0);

        ctx.gpu_destroy_buffer(vertices);
        for texture in targets {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
        assert_eq!(ctx.memory_used(), before);
    }
}

/// A texture that a recording not yet submitted uses is not copied to or
/// from: the recording has its layout in its commands already. Once the
/// recording is submitted the queue orders the two, and the copy is taken.
#[test]
fn a_texture_a_recording_uses_is_not_copied_under_it() {
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let texels = vec![9u8; (SIZE * SIZE * 4) as usize];

        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        assert!(matches!(
            ctx.gpu_write_texture(&color, 0, 0, &texels),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            ctx.gpu_read_texture(&color, 0, 0),
            Err(Error::Unsupported(_))
        ));
        let submission = ctx.gpu_submit_deferred(encoder).unwrap();
        // Submitted and not retired: the read is queued behind the pass,
        // and sees what it drew.
        let pixels = ctx
            .gpu_read_texture(&color, 0, 0)
            .expect("a read behind the pass");
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));
        ctx.gpu_write_texture(&color, 0, 0, &texels)
            .expect("a write behind the pass");
        ctx.gpu_retire(submission).unwrap();
        assert_eq!(ctx.gpu_read_texture(&color, 0, 0).unwrap()[..4], [9; 4]);

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A frame loop: each frame rewrites its vertices, draws, submits without
/// waiting, and retires the frame before. Memory does not grow with the
/// number of frames, and the last frame shows the last write.
#[test]
fn a_frame_loop_keeps_no_more_than_a_frame_of_memory() {
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let mut vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let mut pending = None;
        let mut peak_kept = 0;
        let mut after_warm_up = None;
        for frame in 0..200u32 {
            let shade = (frame % 256) as f32 / 255.0;
            ctx.gpu_write_buffer(&mut vertices, 0, &full(0.5, [shade, 0.0, 0.0, 1.0]))
                .unwrap();
            let mut encoder = ctx.gpu_begin().unwrap();
            record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
            let submission = ctx.gpu_submit_deferred(encoder).unwrap();
            if let Some(previous) = pending.replace(submission) {
                ctx.gpu_retire(previous).unwrap();
            }
            peak_kept = peak_kept.max(ctx.gpu_kept_count());
            if frame == 20 {
                after_warm_up = Some(ctx.memory_used());
            }
        }
        // One frame is always unfinished, so each write but the first finds
        // the buffer in use and one old copy waits for the frame before.
        assert!(peak_kept <= 2, "{peak_kept} old buffers were kept at once");
        assert_eq!(
            Some(ctx.memory_used()),
            after_warm_up,
            "memory in use moved between frame 20 and frame 200"
        );
        ctx.gpu_retire(pending.take().unwrap()).unwrap();
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), [199, 0, 0, 255]);
        assert_eq!(ctx.gpu_pipeline_count(), 1);

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_kept_count(), 0);
    }
}

/// One draw of three of [`flat`]'s vertices, read from `offset` of
/// `vertices`, in the open pass.
fn draw_three(
    ctx: &mut Validated,
    encoder: &mut emblema_hal_vulkan::gpu::Encoder,
    program: &Program,
    vertices: &Buffer,
    offset: u64,
) {
    let state = DrawState::default();
    ctx.gpu_draw(
        encoder,
        &Draw {
            program,
            state: &state,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: vertices,
                offset,
            }],
            indices: None,
            uniforms: &[],
            textures: &[],
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            first: 0,
            count: 3,
            instance_count: 1,
        },
    )
    .expect("a draw");
}

/// What a submission the device has not finished reads is kept when a later
/// recording that also read it is given up. Remembering only the last user
/// released it then, under the submission: the layer reported the buffer
/// destroyed while a command buffer used it.
#[test]
fn giving_up_a_recording_frees_nothing_an_earlier_submission_reads() {
    for mut ctx in contexts() {
        let before = ctx.memory_used();
        let made = flat(&mut ctx);
        let first = target(&mut ctx, SIZE, SIZE);
        let second = target(&mut ctx, SIZE, SIZE);
        let destroyed = buffer_of(&mut ctx, &full(0.5, RED));
        let mut written = buffer_of(&mut ctx, &full(0.5, RED));

        // Both buffers drawn by a submission that is not retired, then by a
        // recording.
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &destroyed, &first);
        record_flat(&mut ctx, &mut encoder, &made.program, &written, &second);
        let pending = ctx.gpu_submit_deferred(encoder).unwrap();
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &destroyed, &first);
        record_flat(&mut ctx, &mut encoder, &made.program, &written, &second);

        ctx.gpu_destroy_buffer(destroyed);
        assert_eq!(ctx.gpu_kept_count(), 1);
        ctx.gpu_discard(encoder);
        assert_eq!(
            ctx.gpu_kept_count(),
            1,
            "given up by the recording, and still read by the submission"
        );
        // And a write to the other still finds it read, by the submission
        // alone now, and goes to new memory.
        ctx.gpu_write_buffer(&mut written, 0, &full(0.5, GREEN))
            .unwrap();
        assert_eq!(ctx.gpu_kept_count(), 2);

        ctx.gpu_retire(pending).unwrap();
        assert_eq!(ctx.gpu_kept_count(), 0);
        let pixels = ctx.gpu_read_texture(&second, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED), "as recorded");

        ctx.gpu_destroy_buffer(written);
        ctx.gpu_destroy_texture(first);
        ctx.gpu_destroy_texture(second);
        made.destroy(&mut ctx);
        assert_eq!(ctx.memory_used(), before);
    }
}

/// The same of a texture and a program, which remember their users as a
/// buffer remembers its readers: destroyed under a submission and a
/// recording, they are kept when the recording is given up, until the
/// submission is over. A second recording's first use of them is where
/// the users that are over are forgotten, and the submission is not one.
#[test]
fn giving_up_a_recording_frees_no_texture_or_program_of_an_earlier_submission() {
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let first = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        // Used and finished with, twice, so that there is something to
        // forget.
        for _ in 0..2 {
            let mut encoder = ctx.gpu_begin().unwrap();
            record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &first);
            ctx.gpu_submit(encoder).unwrap();
        }
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &first);
        let pending = ctx.gpu_submit_deferred(encoder).unwrap();
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &first);

        ctx.gpu_destroy_texture(first);
        let Made { program, shaders } = made;
        ctx.gpu_destroy_program(program);
        assert_eq!(ctx.gpu_kept_count(), 2);
        ctx.gpu_discard(encoder);
        assert_eq!(
            ctx.gpu_kept_count(),
            2,
            "given up by the recording, and still used by the submission"
        );
        ctx.gpu_retire(pending).unwrap();
        assert_eq!(ctx.gpu_kept_count(), 0);
        ctx.gpu_destroy_buffer(vertices);
        for shader in shaders {
            ctx.gpu_destroy_shader(shader);
        }
    }
}

/// A recording that is given up did nothing, and that includes moving a
/// texture's layout: a texture whose only pass was given up is still one
/// nothing has drawn, and one that held something still holds it.
#[test]
fn giving_up_a_recording_leaves_each_texture_as_it_was() {
    for mut ctx in contexts() {
        let fresh = target(&mut ctx, SIZE, SIZE);
        let held = target(&mut ctx, SIZE, SIZE);
        let texels = vec![77u8; (SIZE * SIZE * 4) as usize];
        ctx.gpu_write_texture(&held, 0, 0, &texels).unwrap();

        let mut encoder = ctx.gpu_begin().unwrap();
        for texture in [&fresh, &held] {
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(texture, BLUE)],
                    depth_stencil: None,
                },
            )
            .unwrap();
            ctx.gpu_end_pass(&mut encoder).unwrap();
        }
        ctx.gpu_discard(encoder);

        assert!(
            matches!(
                ctx.gpu_read_texture(&fresh, 0, 0),
                Err(Error::Unsupported(_))
            ),
            "a texture whose only pass was given up was read as if drawn"
        );
        assert_eq!(
            ctx.gpu_read_texture(&held, 0, 0).unwrap(),
            texels,
            "a texture whose pass was given up lost what it held"
        );
        // And both are still good for a pass that does happen.
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![
                    ColorAttachment::cleared(&fresh, RED),
                    ColorAttachment {
                        load: LoadAction::Load,
                        ..ColorAttachment::cleared(&held, BLUE)
                    },
                ],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        assert_eq!(
            ctx.gpu_read_texture(&fresh, 0, 0).unwrap()[..4],
            bytes_of(RED)
        );
        assert_eq!(ctx.gpu_read_texture(&held, 0, 0).unwrap(), texels);

        ctx.gpu_destroy_texture(fresh);
        ctx.gpu_destroy_texture(held);
    }
}

/// A buffer filled from front to back as draws are recorded, each draw
/// reading what was just written, is written in place every time: no write
/// touches bytes a draw reads. This is how an application keeps a frame's
/// uniforms, and by buffer rather than by range each write after the first
/// draw copied the whole buffer.
#[test]
fn a_write_to_bytes_no_draw_reads_is_made_in_place() {
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        // Room for a hundred triangles, three vertices of 28 bytes each.
        let triangle = 84u64;
        let mut vertices = ctx
            .gpu_create_buffer(StorageMode::HostVisible, 100 * triangle)
            .unwrap();
        let corner = floats(
            &[
                [-1.0, -1.0, 0.5, 1.0, 0.0, 0.0, 1.0],
                [1.0, -1.0, 0.5, 1.0, 0.0, 0.0, 1.0],
                [-1.0, 1.0, 0.5, 1.0, 0.0, 0.0, 1.0],
            ]
            .concat(),
        );
        let used = ctx.memory_used();

        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        for index in 0..100 {
            ctx.gpu_write_buffer(&mut vertices, index * triangle, &corner)
                .unwrap();
            draw_three(
                &mut ctx,
                &mut encoder,
                &made.program,
                &vertices,
                index * triangle,
            );
        }
        assert_eq!(
            ctx.gpu_kept_count(),
            0,
            "a write in place copied the buffer"
        );
        assert_eq!(ctx.memory_used(), used);
        ctx.gpu_end_pass(&mut encoder).unwrap();
        let pending = ctx.gpu_submit_deferred(encoder).unwrap();

        // The next frame starts at the front again, where the frame before
        // is still reading: that one write does get memory of its own.
        ctx.gpu_write_buffer(&mut vertices, 0, &corner).unwrap();
        assert_eq!(ctx.gpu_kept_count(), 1);
        // And past everything the frame before read, in place again.
        ctx.gpu_retire(pending).unwrap();
        assert_eq!(ctx.gpu_kept_count(), 0);
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 2, 2), bytes_of(RED));

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// One recording is open at a time: a second is refused until the first is
/// submitted or given up, and then is not.
#[test]
fn a_second_recording_waits_for_the_first() {
    for mut ctx in contexts() {
        let first = ctx.gpu_begin().unwrap();
        assert!(matches!(ctx.gpu_begin(), Err(Error::Unsupported(_))));
        ctx.gpu_discard(first);
        let second = ctx.gpu_begin().expect("after the first was given up");
        assert!(ctx.gpu_begin().is_err());
        let submission = ctx.gpu_submit_deferred(second).unwrap();
        // Submitted and not retired is not open.
        let third = ctx.gpu_begin().expect("after the second was submitted");
        ctx.gpu_discard(third);
        ctx.gpu_retire(submission).unwrap();
    }
}

/// A recording or a submission that is dropped, not given up or retired, is
/// cleaned up after by the context: the next recording begins, textures are
/// as they were, what was kept is released once the device has finished,
/// and the layer finds nothing left behind when the context goes.
#[test]
fn a_dropped_recording_or_submission_is_cleaned_up_after() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));

        // Dropped while a pass is open.
        let mut encoder = ctx.gpu_begin().unwrap();
        let state = DrawState::default();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &made.program,
                state: &state,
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
        )
        .unwrap();
        drop(encoder);
        // The next thing asked of the context finds it and gives it up.
        let mut encoder = ctx.gpu_begin().expect("after one was dropped");
        assert!(
            matches!(
                ctx.gpu_read_texture(&color, 0, 0),
                Err(Error::Unsupported(_))
            ),
            "the dropped recording's pass counted as drawn"
        );

        // Dropped once submitted: the context takes it over, and keeps what
        // it uses until the device is done.
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        let submission = ctx.gpu_submit_deferred(encoder).unwrap();
        ctx.gpu_destroy_buffer(vertices);
        drop(submission);
        // Each begin looks; within thirty seconds the device has finished.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_discard(encoder);
            if ctx.gpu_adopted_count() == 0 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never finished");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(ctx.gpu_kept_count(), 0);
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED), "it did run");

        // And one still unfinished when the context goes is waited for.
        let vertices = buffer_of(&mut ctx, &full(0.5, GREEN));
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        drop(ctx.gpu_submit_deferred(encoder).unwrap());
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A read the device does not finish in time is a timeout, and the context
/// takes its copy over: the command buffer, the fence and the bytes it was
/// copying into are kept until the device has finished, and released then.
/// The texture is as it was, so the next read returns what it holds, and a
/// texture destroyed meanwhile outlives the copy that reads it.
///
/// No device here can be made to take ten seconds over a copy, so the wait
/// is told to end as a timeout, and what timed out is held unfinished until
/// the test lets go (`gpu_time_out_waits`): what is read in between is then
/// what the timeout left, however fast the device really was.
#[test]
fn a_read_that_times_out_leaves_its_copy_to_the_context() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let color = target(&mut ctx, SIZE, SIZE);
        let texels: Vec<u8> = (0..SIZE * SIZE * 4).map(|i| (i % 251) as u8).collect();
        ctx.gpu_write_texture(&color, 0, 0, &texels).unwrap();
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (0, 0));

        ctx.gpu_time_out_waits(1);
        match ctx.gpu_read_texture(&color, 0, 0) {
            Err(Error::Timeout { what }) => assert_eq!(what, "a texture read to finish"),
            other => panic!("a read that timed out returned {other:?}"),
        }
        assert_eq!(ctx.gpu_adopted_count(), 1, "the copy, taken over");
        assert_eq!(ctx.gpu_kept_count(), 1, "the bytes it copies into");
        // Still the device's, so a settle that runs out of time says so and
        // releases nothing.
        assert!(!ctx.gpu_settle(Duration::from_millis(20)).unwrap());
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (1, 1));

        // The texture is where it was, and readable, with the first copy
        // not over.
        let read = ctx.gpu_read_texture(&color, 0, 0).expect("the next read");
        assert_eq!(read, texels);
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (1, 1));

        // Destroyed now, it is kept for the copy that still reads it.
        ctx.gpu_destroy_texture(color);
        assert_eq!(ctx.gpu_kept_count(), 2, "the texture, and the bytes");

        // And all of it is released once the device is done.
        ctx.gpu_release_timed_out_waits();
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (0, 0));

        // One still with the context when it goes is waited for there, and
        // the layer finds nothing left behind.
        let color = target(&mut ctx, SIZE, SIZE);
        ctx.gpu_write_texture(&color, 0, 0, &texels).unwrap();
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());
        ctx.gpu_time_out_waits(1);
        assert!(matches!(
            ctx.gpu_read_texture(&color, 0, 0),
            Err(Error::Timeout { .. })
        ));
        ctx.gpu_destroy_texture(color);
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (1, 2));
    }
}

/// A retire the device does not finish in time is a timeout too, and the
/// context takes the submission over the same way: what it used is kept
/// until the device is done, and released then.
#[test]
fn a_retire_that_times_out_leaves_the_submission_to_the_context() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        let submission = ctx.gpu_submit_deferred(encoder).unwrap();
        ctx.gpu_destroy_buffer(vertices);

        ctx.gpu_time_out_waits(1);
        match ctx.gpu_retire(submission) {
            Err(Error::Timeout { what }) => assert_eq!(what, "a submission to finish"),
            other => panic!("a retire that timed out returned {other:?}"),
        }
        assert_eq!(ctx.gpu_adopted_count(), 1, "the submission, taken over");
        assert_eq!(ctx.gpu_kept_count(), 1, "the vertices it reads");
        // The next recording begins and ends with it still unfinished, and
        // releases nothing of it.
        let encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_discard(encoder);
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (1, 1));

        ctx.gpu_release_timed_out_waits();
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (0, 0));
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A texture write waits for room among what the context is already waiting
/// on, and a wait for room that times out is a timeout that writes nothing
/// and gives up none of what was waited on.
#[test]
fn a_write_that_times_out_waiting_for_room_gives_up_nothing() {
    use std::time::Duration;
    // How many the context waits on before a write waits for the oldest.
    const ROOM: u32 = emblema_hal_vulkan::gpu::MAX_PENDING_WRITES as u32;
    for mut ctx in contexts() {
        let color = target(&mut ctx, SIZE, SIZE);
        let first = vec![0x11u8; (SIZE * SIZE * 4) as usize];
        let second = vec![0x77u8; (SIZE * SIZE * 4) as usize];
        ctx.gpu_write_texture(&color, 0, 0, &first).unwrap();
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());

        // Fill the room with reads that timed out.
        ctx.gpu_time_out_waits(ROOM);
        for _ in 0..ROOM {
            assert!(matches!(
                ctx.gpu_read_texture(&color, 0, 0),
                Err(Error::Timeout { .. })
            ));
        }
        assert_eq!(ctx.gpu_adopted_count(), ROOM as usize);

        match ctx.gpu_write_texture(&color, 0, 0, &second) {
            Err(Error::Timeout { what }) => assert_eq!(
                what,
                "the device to finish earlier texture writes and clears"
            ),
            other => panic!("a write with no room returned {other:?}"),
        }
        assert_eq!(ctx.gpu_adopted_count(), ROOM as usize, "none given up");
        assert_eq!(ctx.gpu_kept_count(), ROOM as usize, "each read's bytes");

        ctx.gpu_release_timed_out_waits();
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());
        assert_eq!((ctx.gpu_adopted_count(), ctx.gpu_kept_count()), (0, 0));
        // The write that timed out wrote nothing; the next one does.
        assert_eq!(ctx.gpu_read_texture(&color, 0, 0).unwrap(), first);
        ctx.gpu_write_texture(&color, 0, 0, &second).unwrap();
        assert_eq!(ctx.gpu_read_texture(&color, 0, 0).unwrap(), second);
        ctx.gpu_destroy_texture(color);
    }
}

/// Distinct bytes for a `width` by `height` RGBA8 rectangle: each texel
/// holds its own position, so a copy that lands a texel off shows.
fn positions(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            bytes.extend([x as u8, y as u8, seed, 255]);
        }
    }
    bytes
}

/// A copy from a buffer lands in the region named and nowhere else, a copy
/// between textures moves a rectangle to another place, level and slice,
/// and a copy to a buffer reads back what is there: all three recorded in
/// one submission, in order.
#[test]
fn copies_move_what_they_name_and_nothing_else() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        let source = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                8,
                8,
            ))
            .unwrap();
        let destination = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 16, 16);
                d.mip_levels = 2;
                d.layers = 3;
                d
            })
            .unwrap();
        ctx.gpu_write_texture(&source, 0, 0, &[9u8; 8 * 8 * 4])
            .unwrap();
        for level in 0..2 {
            let (w, h) = destination.descriptor().level_extent(level);
            for slice in 0..3 {
                let fill = vec![50 + slice as u8; (w * h * 4) as usize];
                ctx.gpu_write_texture(&destination, level, slice, &fill)
                    .unwrap();
            }
        }

        // A 4 by 2 rectangle of bytes, after 16 bytes the copy skips.
        let rectangle = positions(4, 2, 200);
        let mut bytes = vec![0u8; 16];
        bytes.extend(&rectangle);
        let upload = buffer_of(&mut ctx, &bytes);
        let download = ctx
            .gpu_create_buffer(StorageMode::HostVisible, 8 + 4 * 2 * 4)
            .unwrap();

        let placed = TextureRegion {
            x: 3,
            y: 5,
            width: 4,
            height: 2,
            level: 0,
            slice: 0,
        };
        let moved = TextureRegion {
            x: 2,
            y: 1,
            width: 4,
            height: 2,
            level: 1,
            slice: 2,
        };
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_buffer_to_texture(&mut encoder, &upload, 16, &source, placed)
            .expect("buffer to texture");
        ctx.gpu_copy_texture_to_texture(&mut encoder, &source, placed, &destination, moved)
            .expect("texture to texture");
        ctx.gpu_copy_texture_to_buffer(&mut encoder, &destination, moved, &download, 8)
            .expect("texture to buffer");
        ctx.gpu_submit(encoder).unwrap();

        assert_eq!(
            ctx.gpu_read_buffer(&download, 8, 32).unwrap(),
            rectangle,
            "what came back is what went in"
        );
        let level0 = ctx.gpu_read_texture(&source, 0, 0).unwrap();
        for y in 0..8 {
            for x in 0..8 {
                let inside = (3..7).contains(&x) && (5..7).contains(&y);
                let want = if inside {
                    [(x - 3) as u8, (y - 5) as u8, 200, 255]
                } else {
                    [9; 4]
                };
                assert_eq!(texel(&level0, 8, x, y), want, "source {x},{y}");
            }
        }
        let landed = ctx.gpu_read_texture(&destination, 1, 2).unwrap();
        assert_eq!(texel(&landed, 8, 2, 1), [0, 0, 200, 255]);
        assert_eq!(texel(&landed, 8, 5, 2), [3, 1, 200, 255]);
        assert_eq!(texel(&landed, 8, 1, 1), [52; 4], "left of it");
        assert_eq!(texel(&landed, 8, 6, 2), [52; 4], "right of it");
        // No other level or slice was touched.
        for (level, slice) in [(0, 2), (1, 1), (1, 0), (0, 0)] {
            let other = ctx.gpu_read_texture(&destination, level, slice).unwrap();
            assert!(
                other.iter().all(|b| *b == 50 + slice as u8),
                "level {level} slice {slice} was disturbed"
            );
        }

        ctx.gpu_destroy_buffer(upload);
        ctx.gpu_destroy_buffer(download);
        ctx.gpu_destroy_texture(source);
        ctx.gpu_destroy_texture(destination);
    }
}

/// Every copy that names what is not there is refused, with nothing
/// recorded: the recording still submits.
#[test]
fn a_copy_that_names_what_is_not_there_is_refused() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let written = four_colors(&mut ctx);
        let unwritten = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                2,
                2,
            ))
            .unwrap();
        let other_format = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(PixelFormat::R8Unorm, 2, 2))
            .unwrap();
        let same_format = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                4,
                4,
            ))
            .unwrap();
        let buffer = buffer_of(&mut ctx, &[0u8; 64]);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let whole = TextureRegion::whole(&written, 0, 0);
        let region = |x, y, width, height| TextureRegion {
            x,
            y,
            width,
            height,
            level: 0,
            slice: 0,
        };

        let mut encoder = ctx.gpu_begin().unwrap();
        // Regions: past the right, past the bottom, empty, overflowing, and
        // on a level or slice the texture lacks.
        for bad in [
            region(1, 0, 2, 2),
            region(0, 1, 2, 2),
            region(0, 0, 0, 1),
            region(u32::MAX, 0, 2, 1),
            TextureRegion { level: 1, ..whole },
            TextureRegion { slice: 1, ..whole },
        ] {
            assert!(
                ctx.gpu_copy_buffer_to_texture(&mut encoder, &buffer, 0, &written, bad)
                    .is_err(),
                "{bad:?} was accepted"
            );
        }
        // Bytes: the 16 a 2 by 2 region holds do not fit from 52, and an
        // offset that splits a texel.
        assert!(ctx
            .gpu_copy_buffer_to_texture(&mut encoder, &buffer, 52, &written, whole)
            .is_err());
        assert!(ctx
            .gpu_copy_texture_to_buffer(&mut encoder, &written, whole, &buffer, 2)
            .is_err());
        assert!(ctx
            .gpu_copy_texture_to_buffer(&mut encoder, &written, whole, &buffer, u64::MAX)
            .is_err());
        // Sources nothing has written.
        assert!(ctx
            .gpu_copy_texture_to_buffer(&mut encoder, &unwritten, whole, &buffer, 0)
            .is_err());
        assert!(ctx
            .gpu_copy_texture_to_texture(&mut encoder, &unwritten, whole, &same_format, whole)
            .is_err());
        // Two formats, two sizes, one texture.
        assert!(ctx
            .gpu_copy_texture_to_texture(&mut encoder, &written, whole, &other_format, whole)
            .is_err());
        assert!(ctx
            .gpu_copy_texture_to_texture(
                &mut encoder,
                &written,
                whole,
                &same_format,
                region(0, 0, 1, 1)
            )
            .is_err());
        assert!(ctx
            .gpu_copy_texture_to_texture(&mut encoder, &written, whole, &written, whole)
            .is_err());
        // And nothing but draws inside a pass.
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        assert!(ctx
            .gpu_copy_buffer_to_texture(&mut encoder, &buffer, 0, &written, whole)
            .is_err());
        assert!(ctx
            .gpu_copy_texture_to_texture(&mut encoder, &written, whole, &same_format, whole)
            .is_err());
        ctx.gpu_end_pass(&mut encoder).unwrap();

        // After all of which a copy that is right is taken, and it submits.
        ctx.gpu_copy_texture_to_texture(
            &mut encoder,
            &written,
            whole,
            &same_format,
            region(2, 2, 2, 2),
        )
        .expect("a good copy");
        ctx.gpu_submit(encoder).expect("submitted after refusals");

        ctx.gpu_destroy_buffer(buffer);
        ctx.gpu_destroy_buffer(vertices);
        for texture in [color, written, unwritten, other_format, same_format] {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
    }
}

/// A texture write does not wait for the device: it goes on the queue
/// behind what is there, the context finishes with it when the device has,
/// and what is submitted next sees what was written. A copy recorded and
/// then given up leaves its textures as they were.
#[test]
fn a_texture_write_is_not_waited_for() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    use std::time::Duration;
    for mut ctx in contexts() {
        assert!(ctx.gpu_settle(Duration::from_secs(30)).unwrap());
        let before = ctx.memory_used();
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let texture = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                4,
                4,
            ))
            .unwrap();
        let download = ctx
            .gpu_create_buffer(StorageMode::HostVisible, 4 * 4 * 4)
            .unwrap();
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));

        // Behind a submission that is not retired, and twice over.
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        let pending = ctx.gpu_submit_deferred(encoder).unwrap();
        ctx.gpu_write_texture(&texture, 0, 0, &[1u8; 64]).unwrap();
        ctx.gpu_write_texture(&texture, 0, 0, &positions(4, 4, 7))
            .unwrap();

        // What is recorded next reads the second.
        let whole = TextureRegion::whole(&texture, 0, 0);
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_texture_to_buffer(&mut encoder, &texture, whole, &download, 0)
            .unwrap();
        ctx.gpu_submit(encoder).unwrap();
        assert_eq!(
            ctx.gpu_read_buffer(&download, 0, 64).unwrap(),
            positions(4, 4, 7)
        );
        ctx.gpu_retire(pending).unwrap();

        // A copy into it that is given up changed nothing, and did not
        // leave it thought to be anywhere it is not.
        let upload = buffer_of(&mut ctx, &[255u8; 64]);
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_buffer_to_texture(&mut encoder, &upload, 0, &texture, whole)
            .unwrap();
        ctx.gpu_discard(encoder);
        assert_eq!(
            ctx.gpu_read_texture(&texture, 0, 0).unwrap(),
            positions(4, 4, 7)
        );

        // Destroyed straight after a write, it is kept for the write, and
        // gone once the device has run it.
        ctx.gpu_write_texture(&texture, 0, 0, &[3u8; 64]).unwrap();
        ctx.gpu_destroy_texture(texture);
        ctx.gpu_destroy_texture(color);
        ctx.gpu_destroy_buffer(upload);
        ctx.gpu_destroy_buffer(download);
        ctx.gpu_destroy_buffer(vertices);
        made.destroy(&mut ctx);
        assert!(
            ctx.gpu_settle(Duration::from_secs(30)).unwrap(),
            "a write took more than thirty seconds"
        );
        assert_eq!(ctx.gpu_adopted_count(), 0);
        assert_eq!(ctx.gpu_kept_count(), 0);
        assert_eq!(ctx.memory_used(), before);
    }
}

/// The bytes a copy from a texture is to fill are the device's until the
/// copy is over: they cannot be read as if it had run, or written under
/// it. Written, the buffer was given new memory and the copy filled the
/// old, so that what the texture held never reached the buffer.
#[test]
fn a_copy_into_a_buffer_is_not_read_or_written_before_it_lands() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        let texture = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                4,
                4,
            ))
            .unwrap();
        ctx.gpu_write_texture(&texture, 0, 0, &[7u8; 64]).unwrap();
        let other = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                4,
                4,
            ))
            .unwrap();
        // The copy fills the first 64 bytes; the next 64 are read by a
        // copy the other way; the last 64 nothing touches.
        let mut buffer = buffer_of(&mut ctx, &[1u8; 192]);
        let whole = TextureRegion::whole(&texture, 0, 0);
        // The write to the texture above may still be waiting, with what it
        // holds: counted from here.
        let kept = ctx.gpu_kept_count();

        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_texture_to_buffer(&mut encoder, &texture, whole, &buffer, 0)
            .unwrap();
        ctx.gpu_copy_buffer_to_texture(&mut encoder, &buffer, 64, &other, whole)
            .unwrap();
        let refused = |result: Result<(), Error>| matches!(result, Err(Error::Unsupported(_)));
        // While it is still being recorded, and so has certainly not run.
        assert!(matches!(
            ctx.gpu_read_buffer(&buffer, 0, 4),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            ctx.gpu_read_buffer(&buffer, 60, 8),
            Err(Error::Unsupported(_))
        ));
        assert!(refused(ctx.gpu_write_buffer(&mut buffer, 0, &[9; 4])));
        assert!(refused(ctx.gpu_write_buffer(&mut buffer, 63, &[9; 2])));
        // Bytes the other copy reads would need new memory, which would
        // leave the first copy filling the old: refused as well.
        assert!(refused(ctx.gpu_write_buffer(&mut buffer, 64, &[9; 4])));
        // Bytes nothing unfinished touches are read and written in place.
        assert_eq!(ctx.gpu_read_buffer(&buffer, 128, 4).unwrap(), [1; 4]);
        ctx.gpu_write_buffer(&mut buffer, 128, &[5; 4])
            .expect("bytes nothing uses");
        assert!(
            ctx.gpu_kept_count() <= kept,
            "a refused write replaced the buffer"
        );

        // Submitted and not retired is still not over.
        let submission = ctx.gpu_submit_deferred(encoder).unwrap();
        assert!(ctx.gpu_read_buffer(&buffer, 0, 4).is_err());
        assert!(refused(ctx.gpu_write_buffer(&mut buffer, 0, &[9; 4])));
        ctx.gpu_retire(submission).unwrap();

        // Over: what the texture held is in the buffer, and it is the
        // application's again.
        assert_eq!(ctx.gpu_read_buffer(&buffer, 0, 64).unwrap(), [7u8; 64]);
        assert_eq!(ctx.gpu_read_buffer(&buffer, 128, 4).unwrap(), [5; 4]);
        ctx.gpu_write_buffer(&mut buffer, 0, &[9; 4])
            .expect("after the copy");
        assert_eq!(
            ctx.gpu_read_buffer(&buffer, 0, 8).unwrap(),
            [9, 9, 9, 9, 7, 7, 7, 7]
        );
        assert_eq!(ctx.gpu_read_texture(&other, 0, 0).unwrap(), [1u8; 64]);

        ctx.gpu_destroy_buffer(buffer);
        ctx.gpu_destroy_texture(texture);
        ctx.gpu_destroy_texture(other);
    }
}

/// A block of a compressed texture is copied in and out whole, a region
/// that does not sit on blocks is refused, and a stencil texture and a
/// buffer the host cannot see copy as the others do.
#[test]
fn copies_of_blocks_of_stencil_and_through_a_private_buffer() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        let name = ctx.capabilities().device_name.clone();
        let region = |x, y, width, height| TextureRegion {
            x,
            y,
            width,
            height,
            level: 0,
            slice: 0,
        };

        // BC1: nine blocks of eight bytes in a 12 by 12 texture.
        if ctx.gpu_format_support(PixelFormat::Bc1RgbaUnorm).sampled {
            let texture = ctx
                .gpu_create_texture(&TextureDescriptor::sampled(
                    PixelFormat::Bc1RgbaUnorm,
                    12,
                    12,
                ))
                .unwrap();
            let blocks: Vec<u8> = (0..72).collect();
            ctx.gpu_write_texture(&texture, 0, 0, &blocks).unwrap();
            let one: Vec<u8> = (200..208).collect();
            let upload = buffer_of(&mut ctx, &one);
            let download = ctx.gpu_create_buffer(StorageMode::HostVisible, 16).unwrap();
            let mut encoder = ctx.gpu_begin().unwrap();
            // The middle block replaced, then it and its right neighbor
            // read back.
            ctx.gpu_copy_buffer_to_texture(&mut encoder, &upload, 0, &texture, region(4, 4, 4, 4))
                .expect("one block in");
            ctx.gpu_copy_texture_to_buffer(
                &mut encoder,
                &texture,
                region(4, 4, 8, 4),
                &download,
                0,
            )
            .expect("two blocks out");
            for off_block in [region(2, 4, 4, 4), region(4, 1, 4, 4), region(4, 4, 3, 4)] {
                assert!(
                    ctx.gpu_copy_texture_to_buffer(&mut encoder, &texture, off_block, &download, 0)
                        .is_err(),
                    "{name}: {off_block:?} is not on blocks"
                );
            }
            // An offset that splits a block's eight bytes.
            assert!(ctx
                .gpu_copy_texture_to_buffer(
                    &mut encoder,
                    &texture,
                    region(4, 4, 4, 4),
                    &download,
                    4
                )
                .is_err());
            ctx.gpu_submit(encoder).unwrap();
            let back = ctx.gpu_read_buffer(&download, 0, 16).unwrap();
            assert_eq!(back[..8], one[..], "{name}: the block written");
            assert_eq!(back[8..], blocks[40..48], "{name}: its neighbor, untouched");
            ctx.gpu_destroy_buffer(upload);
            ctx.gpu_destroy_buffer(download);
            ctx.gpu_destroy_texture(texture);
        } else {
            eprintln!("{name}: no BC1 to copy");
        }

        // Stencil: one byte a texel, at an offset that is a multiple of
        // four.
        let stencil = ctx.gpu_create_texture(&{
            let mut d = TextureDescriptor::sampled(PixelFormat::S8Uint, 4, 4);
            d.render_target = true;
            d.shader_read = false;
            d
        });
        match stencil {
            Ok(stencil) => {
                let values: Vec<u8> = (0..16).collect();
                let mut bytes = vec![0u8; 4];
                bytes.extend(&values);
                let upload = buffer_of(&mut ctx, &bytes);
                let download = ctx.gpu_create_buffer(StorageMode::HostVisible, 16).unwrap();
                let whole = TextureRegion::whole(&stencil, 0, 0);
                let mut encoder = ctx.gpu_begin().unwrap();
                assert!(
                    ctx.gpu_copy_buffer_to_texture(
                        &mut encoder,
                        &upload,
                        2,
                        &stencil,
                        region(0, 0, 2, 1)
                    )
                    .is_err(),
                    "{name}: a stencil copy from an offset that is not a multiple of four"
                );
                ctx.gpu_copy_buffer_to_texture(&mut encoder, &upload, 4, &stencil, whole)
                    .expect("stencil in");
                ctx.gpu_copy_texture_to_buffer(&mut encoder, &stencil, whole, &download, 0)
                    .expect("stencil out");
                ctx.gpu_submit(encoder).unwrap();
                assert_eq!(
                    ctx.gpu_read_buffer(&download, 0, 16).unwrap(),
                    values,
                    "{name}"
                );
                ctx.gpu_destroy_buffer(upload);
                ctx.gpu_destroy_buffer(download);
                ctx.gpu_destroy_texture(stencil);
            }
            Err(e) => eprintln!("{name}: no stencil-only texture to copy ({e})"),
        }

        // Through a buffer the host cannot see: texture to it, it to
        // another texture, all on the device.
        let from = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                4,
                4,
            ))
            .unwrap();
        let to = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                4,
                4,
            ))
            .unwrap();
        ctx.gpu_write_texture(&from, 0, 0, &positions(4, 4, 99))
            .unwrap();
        let private = ctx
            .gpu_create_buffer(StorageMode::DevicePrivate, 64)
            .unwrap();
        let whole = TextureRegion::whole(&from, 0, 0);
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_texture_to_buffer(&mut encoder, &from, whole, &private, 0)
            .unwrap();
        ctx.gpu_copy_buffer_to_texture(&mut encoder, &private, 0, &to, whole)
            .unwrap();
        ctx.gpu_submit(encoder).unwrap();
        assert_eq!(
            ctx.gpu_read_texture(&to, 0, 0).unwrap(),
            positions(4, 4, 99),
            "{name}"
        );
        assert!(
            matches!(
                ctx.gpu_read_buffer(&private, 0, 4),
                Err(Error::Unsupported(_))
            ),
            "{name}: a private buffer was read from the host"
        );
        ctx.gpu_destroy_buffer(private);
        ctx.gpu_destroy_texture(from);
        ctx.gpu_destroy_texture(to);
    }
}

/// At the edge of a compressed texture whose size is not a whole number of
/// blocks, a block cut short by the edge is written with its level and
/// copied out on its own, and is not copied in on its own: that is refused
/// on every device, since on one it leaves the block zeroed.
#[test]
fn a_block_cut_short_by_the_edge_is_written_with_its_level() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        if !ctx.gpu_format_support(PixelFormat::Bc1RgbaUnorm).sampled {
            continue;
        }
        let name = ctx.capabilities().device_name.clone();
        // Four blocks each: the right and bottom ones are cut to two
        // texels, to one, and, of nine, to two.
        for (size, blocks_a_side) in [(6u32, 2u32), (5, 2), (10, 3)] {
            let texture = ctx
                .gpu_create_texture(&TextureDescriptor::sampled(
                    PixelFormat::Bc1RgbaUnorm,
                    size,
                    size,
                ))
                .unwrap();
            let count = blocks_a_side * blocks_a_side;
            let blocks: Vec<u8> = (0..count * 8).map(|i| i as u8 + 1).collect();
            ctx.gpu_write_texture(&texture, 0, 0, &blocks)
                .expect("the level, cut blocks and all");
            assert_eq!(
                ctx.gpu_read_texture(&texture, 0, 0).unwrap(),
                blocks,
                "{name}: {size} a side, read whole"
            );

            let edge = (blocks_a_side - 1) * 4;
            let corner = TextureRegion {
                x: edge,
                y: edge,
                width: size - edge,
                height: size - edge,
                level: 0,
                slice: 0,
            };
            let upload = buffer_of(&mut ctx, &[9u8; 8]);
            let download = ctx.gpu_create_buffer(StorageMode::HostVisible, 8).unwrap();
            let mut encoder = ctx.gpu_begin().unwrap();
            assert!(
                matches!(
                    ctx.gpu_copy_buffer_to_texture(&mut encoder, &upload, 0, &texture, corner),
                    Err(Error::Unsupported(_))
                ),
                "{name}: a cut block was copied in on its own"
            );
            ctx.gpu_copy_texture_to_buffer(&mut encoder, &texture, corner, &download, 0)
                .expect("a cut block out");
            // One that stops short of the edge is not a block at all.
            assert!(ctx
                .gpu_copy_texture_to_buffer(
                    &mut encoder,
                    &texture,
                    TextureRegion {
                        x: 0,
                        y: 0,
                        width: 3,
                        height: 4,
                        level: 0,
                        slice: 0
                    },
                    &download,
                    0
                )
                .is_err());
            ctx.gpu_submit(encoder).unwrap();
            assert_eq!(
                ctx.gpu_read_buffer(&download, 0, 8).unwrap(),
                blocks[blocks.len() - 8..],
                "{name}: {size} a side, the corner block copied out"
            );
            ctx.gpu_destroy_buffer(upload);
            ctx.gpu_destroy_buffer(download);
            ctx.gpu_destroy_texture(texture);
        }
    }
}

/// However many textures are written at once, no more than
/// [`MAX_PENDING_WRITES`] copies wait for the device at a time, and every
/// one of them lands.
#[test]
fn a_burst_of_texture_writes_holds_a_bounded_number_of_copies() {
    use emblema_hal_vulkan::gpu::MAX_PENDING_WRITES;
    use std::time::Duration;
    for mut ctx in contexts() {
        let count = MAX_PENDING_WRITES * 4;
        let textures: Vec<Texture> = (0..count)
            .map(|_| {
                ctx.gpu_create_texture(&TextureDescriptor::sampled(
                    PixelFormat::R8G8B8A8Unorm,
                    8,
                    8,
                ))
                .unwrap()
            })
            .collect();
        let mut most = 0;
        for (index, texture) in textures.iter().enumerate() {
            ctx.gpu_write_texture(texture, 0, 0, &[index as u8; 256])
                .unwrap();
            most = most.max(ctx.gpu_adopted_count());
        }
        assert!(
            most <= MAX_PENDING_WRITES,
            "{most} writes waited at once, of {MAX_PENDING_WRITES} allowed"
        );
        assert!(ctx.gpu_settle(Duration::from_secs(60)).unwrap());
        for (index, texture) in textures.iter().enumerate().step_by(37) {
            assert_eq!(
                ctx.gpu_read_texture(texture, 0, 0).unwrap()[..4],
                [index as u8; 4],
                "write {index}"
            );
        }
        for texture in textures {
            ctx.gpu_destroy_texture(texture);
        }
    }
}

/// Vertices that reach their buffer by a copy from a texture are drawn by
/// the same recording: the copy's bytes are there for the draw, with the
/// ordering between them stated, which the layer checks. A buffer has no
/// layout to carry that ordering as a texture's does, and none was stated.
#[test]
fn a_draw_reads_what_a_copy_in_the_same_recording_wrote() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        if !ctx.gpu_format_support(PixelFormat::R32Float).sampled {
            continue;
        }
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        // Six vertices of seven floats, as a texture 42 texels wide and one
        // float a texel.
        let vertices = full(0.5, GREEN);
        assert_eq!(vertices.len(), 42 * 4);
        let carrier = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(PixelFormat::R32Float, 42, 1))
            .unwrap();
        ctx.gpu_write_texture(&carrier, 0, 0, &vertices).unwrap();
        // Device private: nothing but the copy ever fills it.
        let buffer = ctx
            .gpu_create_buffer(StorageMode::DevicePrivate, vertices.len() as u64)
            .unwrap();

        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_texture_to_buffer(
            &mut encoder,
            &carrier,
            TextureRegion::whole(&carrier, 0, 0),
            &buffer,
            0,
        )
        .unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &buffer, &color);
        ctx.gpu_submit(encoder).unwrap();

        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(GREEN));
        assert_eq!(texel(&pixels, SIZE, 0, 15), bytes_of(GREEN));

        ctx.gpu_destroy_buffer(buffer);
        ctx.gpu_destroy_texture(carrier);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A stencil mask is the draw's, as the reference is: it does what it
/// says, and a draw that changes one is not given a pipeline of its own.
#[test]
fn a_stencil_mask_is_the_draw_s_and_makes_no_pipeline() {
    for mut ctx in contexts() {
        let left = rect(-1.0, -1.0, 0.0, 1.0, 0.5, GREEN);
        let everywhere = full(0.5, RED);
        let mut mark = DrawState::default();
        mark.stencil_front.depth_stencil_pass = StencilOperation::SetToReferenceValue;
        mark.stencil_back = mark.stencil_front;
        let mut only_marked = DrawState::default();
        only_marked.stencil_front.compare = CompareFunction::Equal;
        only_marked.stencil_back = only_marked.stencil_front;
        let with = |state: &DrawState, read: u32, write: u32| {
            let mut state = state.clone();
            for face in [&mut state.stencil_front, &mut state.stencil_back] {
                face.read_mask = read;
                face.write_mask = write;
            }
            state
        };
        let marked_then_asked =
            |ctx: &mut Validated, marking: DrawState, asking: DrawState, asked| {
                let pixels = draw_flat(
                    ctx,
                    true,
                    &[
                        FlatDraw {
                            state: marking,
                            stencil_reference: 5,
                            ..FlatDraw::of(&left)
                        },
                        FlatDraw {
                            state: asking,
                            stencil_reference: asked,
                            ..FlatDraw::of(&everywhere)
                        },
                    ],
                );
                (
                    texel(&pixels, SIZE, 3, 8) == bytes_of(RED),
                    texel(&pixels, SIZE, 12, 8) == bytes_of(RED),
                )
            };

        // A device that writes every bit whatever the mask refuses these
        // draws, which `a_stencil_write_mask_is_refused_where_every_bit_is_written`
        // checks; the read mask below is honored everywhere.
        let masks = ctx.gpu_limits().stencil_write_mask;
        if !masks {
            eprintln!("skipping: this device writes every stencil bit whatever the mask");
        }
        // The write mask: of the 5 that is written only its 4 lands, so
        // what is marked equals 4 and not 5.
        let wrote_four = with(&mark, !0, 4);
        if masks {
            assert_eq!(
                marked_then_asked(&mut ctx, wrote_four.clone(), only_marked.clone(), 4),
                (true, false)
            );
            assert_eq!(
                marked_then_asked(&mut ctx, wrote_four, only_marked.clone(), 5),
                (false, false)
            );
        }
        // The read mask: 5 is marked, and through a mask of 1 it equals 1,
        // where the cleared 0 beside it does not.
        assert_eq!(
            marked_then_asked(&mut ctx, mark.clone(), with(&only_marked, 1, !0), 1),
            (true, false)
        );
        assert_eq!(
            marked_then_asked(&mut ctx, mark.clone(), only_marked.clone(), 1),
            (false, false),
            "unmasked, 5 is not 1"
        );

        // Each face has its own. A quad wound each way marks with the one
        // reference through two write masks, so the two halves hold
        // different values, whichever way round the device has the faces.
        let right_backwards: Vec<u8> = rect(0.0, -1.0, 1.0, 1.0, 0.5, GREEN)
            .chunks_exact(28)
            .rev()
            .flatten()
            .copied()
            .collect();
        let mut two_faced = mark.clone();
        two_faced.stencil_front.write_mask = 4;
        two_faced.stencil_back.write_mask = 1;
        let holds = |ctx: &mut Validated, asked: u32| {
            let pixels = draw_flat(
                ctx,
                true,
                &[
                    FlatDraw {
                        state: two_faced.clone(),
                        stencil_reference: 5,
                        ..FlatDraw::of(&left)
                    },
                    FlatDraw {
                        state: two_faced.clone(),
                        stencil_reference: 5,
                        ..FlatDraw::of(&right_backwards)
                    },
                    FlatDraw {
                        state: only_marked.clone(),
                        stencil_reference: asked,
                        ..FlatDraw::of(&everywhere)
                    },
                ],
            );
            (
                texel(&pixels, SIZE, 3, 8) == bytes_of(RED),
                texel(&pixels, SIZE, 12, 8) == bytes_of(RED),
            )
        };
        // A device that uses the front face's mask for both refuses these
        // draws, which `a_back_face_s_own_stencil_write_mask_is_refused_where_the_front_s_is_used`
        // checks.
        let per_face = ctx.gpu_limits().stencil_write_mask_per_face;
        if masks && !per_face {
            eprintln!("skipping: this device writes both faces' stencil through the front's mask");
        }
        if masks && per_face {
            let (four, one) = (holds(&mut ctx, 4), holds(&mut ctx, 1));
            assert!(
                (four, one) == ((true, false), (false, true))
                    || (four, one) == ((false, true), (true, false)),
                "one half holds 4 and the other 1: {four:?} {one:?}"
            );
            assert_eq!(holds(&mut ctx, 5), (false, false), "neither holds all of 5");
        }

        // And eight masks are one pipeline.
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let vertices = buffer_of(&mut ctx, &everywhere);
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .unwrap();
        for mask in 0..8u32 {
            let state = with(&only_marked, 1 << mask, 0xff >> mask);
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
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
                    stencil_reference: mask,
                    first: 0,
                    count: 6,
                    instance_count: 1,
                },
            )
            .unwrap();
        }
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        assert_eq!(ctx.gpu_pipeline_count(), 1);
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(depth);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A pipeline is built for a state and a kind of pass, and drawn with in
/// every pass of that kind: what a pass does to its attachments on the way
/// in and out makes none, and a pass with other attachments makes its own.
/// The draw before is no guide to the draw after where either differs.
#[test]
fn a_pipeline_is_for_a_state_and_a_kind_of_pass() {
    for mut ctx in contexts() {
        let quad = full(0.5, RED);
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let vertices = buffer_of(&mut ctx, &quad);
        let plain = DrawState::default();
        let culled = DrawState {
            cull_mode: CullMode::BackFace,
            ..DrawState::default()
        };
        let mut encoder = ctx.gpu_begin().unwrap();
        let draw = |ctx: &mut Validated, encoder: &mut _, state: &DrawState| {
            ctx.gpu_draw(
                encoder,
                &Draw {
                    program: &made.program,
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
            )
            .expect("a draw");
        };
        let cleared = ColorAttachment::cleared(&color, BLUE);

        // One state after another and back, in one pass: two pipelines.
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![cleared],
                depth_stencil: None,
            },
        )
        .unwrap();
        for state in [&plain, &plain, &culled, &plain] {
            draw(&mut ctx, &mut encoder, state);
        }
        ctx.gpu_end_pass(&mut encoder).unwrap();
        assert_eq!(ctx.gpu_pipeline_count(), 2);

        // The same attachment loaded and not cleared is a different render
        // pass object and the same kind of pass: no pipeline more.
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment {
                    load: LoadAction::Load,
                    ..cleared
                }],
                depth_stencil: None,
            },
        )
        .unwrap();
        draw(&mut ctx, &mut encoder, &plain);
        draw(&mut ctx, &mut encoder, &culled);
        ctx.gpu_end_pass(&mut encoder).unwrap();
        assert_eq!(ctx.gpu_pipeline_count(), 2);

        // With depth beside it, it is another kind, and the state that was
        // drawn last in the pass before is built again for it.
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![cleared],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .unwrap();
        draw(&mut ctx, &mut encoder, &culled);
        ctx.gpu_end_pass(&mut encoder).unwrap();
        assert_eq!(ctx.gpu_pipeline_count(), 3);
        ctx.gpu_submit(encoder).expect("submitted");

        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(depth);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// The pipelines kept for one program are held to a number: a draw that
/// would make one more is refused and says so, the draws before it stand,
/// and the program's pipelines go with it.
#[test]
fn a_program_s_pipelines_are_held_to_a_number() {
    use emblema_hal_vulkan::gpu::{BlendFactor, BlendOperation};
    for mut ctx in contexts() {
        assert_eq!(ctx.gpu_limits().max_pipelines_per_program, 1024);
        // A thousand pipelines are not compiled to show what the next one
        // meets: the same limit, set lower.
        ctx.gpu_hold_programs_to(12);
        let limit = ctx.gpu_limits().max_pipelines_per_program as usize;
        assert_eq!(limit, 12);
        let quad = full(0.5, RED);
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let vertices = buffer_of(&mut ctx, &quad);
        // More different blend states than the limit.
        let mut states = Vec::new();
        for operation in [BlendOperation::Add, BlendOperation::Subtract] {
            for source in BlendFactor::ALL {
                for destination in BlendFactor::ALL {
                    states.push(DrawState {
                        blend: vec![ColorBlend {
                            enabled: true,
                            color_operation: operation,
                            source_color: *source,
                            destination_color: *destination,
                            ..ColorBlend::default()
                        }],
                        ..DrawState::default()
                    });
                }
            }
        }
        assert!(states.len() > limit);

        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        let mut draw = |ctx: &mut Validated, state: &DrawState| {
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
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
            )
        };
        for state in &states[..limit] {
            draw(&mut ctx, state).expect("a pipeline under the limit");
        }
        assert_eq!(ctx.gpu_pipeline_count(), limit);
        assert!(matches!(
            draw(&mut ctx, &states[limit]),
            Err(Error::LimitExceeded { .. })
        ));
        assert_eq!(ctx.gpu_pipeline_count(), limit);
        // One it has already is still drawn with, the last and the first.
        draw(&mut ctx, &states[limit - 1]).expect("the last one made");
        draw(&mut ctx, &states[0]).expect("the first one made");
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_pipeline_count(), 0);
    }
}

/// The limits a caller is given are the device's: at least what every
/// Vulkan device has, and what a pass and a draw are held to.
#[test]
fn the_limits_given_are_the_device_s() {
    for ctx in contexts() {
        let limits = ctx.gpu_limits();
        let device = unsafe {
            ctx.raw_instance()
                .get_physical_device_properties(ctx.raw_physical_device())
        }
        .limits;
        assert_eq!(limits.max_color_attachments, device.max_color_attachments);
        assert_eq!(
            limits.max_framebuffer_dimensions,
            [device.max_framebuffer_width, device.max_framebuffer_height]
        );
        assert_eq!(
            limits.max_viewport_dimensions,
            device.max_viewport_dimensions
        );
        assert_eq!(limits.viewport_bounds_range, device.viewport_bounds_range);
        assert_eq!(
            limits.max_uniform_buffer_range,
            device.max_uniform_buffer_range
        );
        assert!(limits.max_color_attachments >= 4);
        assert!(limits.max_framebuffer_dimensions.iter().all(|d| *d >= 4096));
        assert!(limits.max_viewport_dimensions.iter().all(|d| *d >= 4096));
        assert!(limits.max_uniform_buffer_range >= 16384);
        assert_eq!(
            limits.min_uniform_buffer_offset_alignment,
            device.min_uniform_buffer_offset_alignment
        );
        assert!(limits.max_pipelines_per_program >= 1);
        let features = unsafe {
            ctx.raw_instance()
                .get_physical_device_features(ctx.raw_physical_device())
        };
        assert_eq!(limits.independent_blend, features.independent_blend != 0);
        let properties = unsafe {
            ctx.raw_instance()
                .get_physical_device_properties(ctx.raw_physical_device())
        };
        // VeriSilicon's on the GC7000UL, up to driver 6.4.11, is the one
        // that does not; no other Vivante GPU is.
        let gc7000ul_up_to_6_4_11 = properties.vendor_id == 0x10002
            && properties.device_id == 0x7000_6204
            && properties.driver_version <= (6 << 22) | (4 << 12) | 11;
        assert_eq!(limits.stencil_write_mask, !gc7000ul_up_to_6_4_11);
        // Qualcomm's on an Adreno 640, up to driver 512.649.0, is the one
        // whose faces share the front's write mask; no other Adreno is.
        let adreno_640_up_to_512_649 = properties.vendor_id == 0x5143
            && properties.device_id == 0x0604_0001
            && properties.driver_version <= (512 << 22) | (649 << 12);
        assert_eq!(
            limits.stencil_write_mask_per_face,
            !adreno_640_up_to_512_649
        );
    }
}

/// Color attachments of one pass blend differently where the device has
/// `independentBlend`, including where the state gives fewer entries than
/// the pass has attachments and the rest are the default. Where the device
/// has not, such a draw is refused, and one whose entries are the same is
/// not: Vulkan takes those on every device.
#[test]
fn color_attachments_blend_differently_only_where_the_device_can() {
    for mut ctx in contexts() {
        let flat = flat(&mut ctx);
        let layout = flat.program.vertex_layout().clone();
        let made = make(
            &mut ctx,
            include_bytes!("gpu_shaders/flat.vert.spv"),
            include_bytes!("gpu_shaders/pair.frag.spv"),
            layout,
            Vec::new(),
        );
        flat.destroy(&mut ctx);
        let first = target(&mut ctx, SIZE, SIZE);
        let second = target(&mut ctx, SIZE, SIZE);
        // Half of red over blue, premultiplied.
        let half = [0.5, 0.0, 0.0, 0.5];
        let vertices = buffer_of(&mut ctx, &full(0.5, half));
        let over = ColorBlend {
            enabled: true,
            ..ColorBlend::default()
        };
        let with = |blend: &[ColorBlend]| DrawState {
            blend: blend.to_vec(),
            ..DrawState::default()
        };
        let draw = |ctx: &mut Validated, colors: &[&Texture], state: &DrawState| {
            let mut encoder = ctx.gpu_begin().expect("an encoder");
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: colors
                        .iter()
                        .map(|color| ColorAttachment::cleared(color, BLUE))
                        .collect(),
                    depth_stencil: None,
                },
            )
            .expect("a pass");
            let drawn = ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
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
            ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
            ctx.gpu_submit(encoder).expect("submitted");
            drawn
        };
        let blended = [128, 0, 128, 255];
        let replaced = bytes_of(half);
        let shows = |ctx: &mut Validated, texture: &Texture, expected: [u8; 4], what: &str| {
            let pixels = ctx.gpu_read_texture(texture, 0, 0).expect("read back");
            let got = texel(&pixels, SIZE, 8, 8);
            assert!(close(got, expected, 1), "{what}: {got:?}, not {expected:?}");
        };

        let short = with(&[over]);
        let differ = with(&[ColorBlend::default(), over]);
        if ctx.gpu_limits().independent_blend {
            draw(&mut ctx, &[&first, &second], &short).expect("one entry of two");
            shows(&mut ctx, &first, blended, "the entry given");
            shows(&mut ctx, &second, replaced, "the entry left at the default");
            draw(&mut ctx, &[&first, &second], &differ).expect("two that differ");
            shows(&mut ctx, &first, replaced, "the first of two");
            shows(&mut ctx, &second, blended, "the second of two");
        } else {
            eprintln!("skipping: no independent blending on this device");
        }

        ctx.gpu_withhold_independent_blend();
        assert!(!ctx.gpu_limits().independent_blend);
        let pipelines = ctx.gpu_pipeline_count();
        for state in [&short, &differ] {
            assert!(
                matches!(
                    draw(&mut ctx, &[&first, &second], state),
                    Err(Error::Unsupported(_))
                ),
                "entries that differ were accepted"
            );
        }
        assert_eq!(ctx.gpu_pipeline_count(), pipelines);
        draw(&mut ctx, &[&first, &second], &with(&[over, over])).expect("two the same");
        shows(&mut ctx, &first, blended, "the first of two the same");
        shows(&mut ctx, &second, blended, "the second of two the same");
        draw(&mut ctx, &[&first, &second], &with(&[])).expect("none, so both the default");
        shows(&mut ctx, &second, replaced, "both the default");
        // An entry past the pass's last attachment is no attachment's.
        draw(
            &mut ctx,
            &[&first, &second],
            &with(&[over, over, ColorBlend::default()]),
        )
        .expect("a third entry for two attachments");
        shows(&mut ctx, &second, blended, "two and one to spare");

        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(first);
        ctx.gpu_destroy_texture(second);
        made.destroy(&mut ctx);
    }
}

/// What has been written is known for each level and slice: a read, a copy
/// out or a load of one nothing has written is refused by name, where
/// another of the same texture has been. Each way of writing one marks it
/// and no other -- a write, a copy in, a pass that stores, a resolve -- and
/// a recording given up marks nothing.
#[test]
fn a_level_or_slice_nothing_has_written_is_refused_where_another_has_been() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    for mut ctx in contexts() {
        let texture = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
                d.render_target = true;
                d.mip_levels = 2;
                d.layers = 2;
                d
            })
            .unwrap();
        let other = target(&mut ctx, SIZE, SIZE);
        let written = |ctx: &mut Validated, texture: &Texture, level: u32, slice: u32| match ctx
            .gpu_read_texture(texture, level, slice)
        {
            Ok(_) => true,
            Err(Error::Unsupported(_)) => false,
            Err(e) => panic!("level {level}, slice {slice}: {e}"),
        };
        let all = [(0, 0), (0, 1), (1, 0), (1, 1)];
        let only = |ctx: &mut Validated, marked: &[(u32, u32)], what: &str| {
            for (level, slice) in all {
                assert_eq!(
                    written(ctx, &texture, level, slice),
                    marked.contains(&(level, slice)),
                    "after {what}: level {level}, slice {slice}"
                );
            }
        };
        only(&mut ctx, &[], "nothing");

        // A write.
        ctx.gpu_write_texture(&texture, 0, 0, &[40u8; (SIZE * SIZE * 4) as usize])
            .unwrap();
        only(&mut ctx, &[(0, 0)], "a write");

        // Copies out of one nothing has written, and a load of it.
        let half = SIZE / 2;
        let buffer = buffer_of(&mut ctx, &vec![60u8; (half * half * 4) as usize]);
        let mut encoder = ctx.gpu_begin().unwrap();
        assert!(matches!(
            ctx.gpu_copy_texture_to_buffer(
                &mut encoder,
                &texture,
                TextureRegion::whole(&texture, 1, 1),
                &buffer,
                0
            ),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            ctx.gpu_copy_texture_to_texture(
                &mut encoder,
                &texture,
                TextureRegion::whole(&texture, 0, 1),
                &other,
                TextureRegion::whole(&other, 0, 0)
            ),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment {
                        level: 1,
                        slice: 1,
                        load: LoadAction::Load,
                        ..ColorAttachment::cleared(&texture, BLUE)
                    }],
                    depth_stencil: None,
                },
            ),
            Err(Error::Unsupported(_))
        ));

        // A copy in, of part of a level, which counts for the level.
        ctx.gpu_copy_buffer_to_texture(
            &mut encoder,
            &buffer,
            0,
            &texture,
            TextureRegion {
                width: half / 2,
                height: half / 2,
                ..TextureRegion::whole(&texture, 1, 0)
            },
        )
        .unwrap();
        // A pass that stores to a slice, and one that does not to another.
        for (slice, store) in [(1, StoreAction::Store), (0, StoreAction::DontCare)] {
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment {
                        level: 1,
                        slice,
                        store,
                        ..ColorAttachment::cleared(&texture, RED)
                    }],
                    depth_stencil: None,
                },
            )
            .unwrap();
            ctx.gpu_end_pass(&mut encoder).unwrap();
        }
        // A copy from a texture to another.
        ctx.gpu_copy_texture_to_texture(
            &mut encoder,
            &texture,
            TextureRegion::whole(&texture, 0, 0),
            &other,
            TextureRegion::whole(&other, 0, 0),
        )
        .unwrap();
        ctx.gpu_submit(encoder).unwrap();
        only(&mut ctx, &[(0, 0), (1, 0), (1, 1)], "a copy in and a pass");
        assert_eq!(
            ctx.gpu_read_texture(&texture, 1, 1).unwrap()[..4],
            bytes_of(RED)
        );
        assert_eq!(ctx.gpu_read_texture(&other, 0, 0).unwrap()[..4], [40; 4]);

        // Given up: the slice it stored to is as unwritten as it was.
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment {
                    slice: 1,
                    ..ColorAttachment::cleared(&texture, GREEN)
                }],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_discard(encoder);
        only(&mut ctx, &[(0, 0), (1, 0), (1, 1)], "a pass given up");

        // A resolve writes its target and not the multisampled texture,
        // which keeps nothing.
        if ctx.capabilities().sample_counts.supports(4) {
            let samples = ctx
                .gpu_create_texture(&{
                    let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
                    d.storage = StorageMode::DeviceTransient;
                    d.sample_count = 4;
                    d.ty = TextureType::Texture2DMultisample;
                    d.render_target = true;
                    d.shader_read = false;
                    d
                })
                .unwrap();
            let resolved = target(&mut ctx, SIZE, SIZE);
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment {
                        resolve: Some(&resolved),
                        store: StoreAction::MultisampleResolve,
                        ..ColorAttachment::cleared(&samples, GREEN)
                    }],
                    depth_stencil: None,
                },
            )
            .unwrap();
            ctx.gpu_end_pass(&mut encoder).unwrap();
            ctx.gpu_submit(encoder).unwrap();
            assert!(written(&mut ctx, &resolved, 0, 0), "the resolve's target");
            ctx.gpu_destroy_texture(resolved);
            ctx.gpu_destroy_texture(samples);
        } else {
            eprintln!("skipping the resolve: no four-sample attachments");
        }

        ctx.gpu_destroy_buffer(buffer);
        ctx.gpu_destroy_texture(other);
        ctx.gpu_destroy_texture(texture);
    }
}

/// A texture made zeroed holds zeros in every level and slice from the
/// start, so every path refused for one nothing has written gives zeros
/// instead: reading it back, copying from it, loading it as an attachment
/// and sampling it. A depth and stencil one loads a depth of 0 and a
/// stencil of 0.
///
/// Fresh memory is often zero already, which would pass with no clear at
/// all. So each zeroed texture is made just after one of the same shape
/// is filled with something else and released, and takes over its memory
/// where the allocator hands it back.
#[test]
fn a_zeroed_texture_reads_as_zeros_everywhere_an_unwritten_one_is_refused() {
    use emblema_hal_vulkan::gpu::TextureRegion;
    use std::time::Duration;
    // A texture of `desc`'s shape, not zeroed, filled with 0xA5 in every
    // level and slice, a depth of 1 and a stencil of 0xFF, then released.
    let dirty = |ctx: &mut Validated, desc: TextureDescriptor| {
        let texture = ctx.gpu_create_texture(&desc).unwrap();
        if desc.format.is_depth_stencil() && desc.render_target {
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![],
                    depth_stencil: Some(DepthStencilAttachment {
                        depth_store: StoreAction::Store,
                        stencil_store: StoreAction::Store,
                        stencil_clear: 0xFF,
                        ..DepthStencilAttachment::transient(&texture)
                    }),
                },
            )
            .unwrap();
            ctx.gpu_end_pass(&mut encoder).unwrap();
            ctx.gpu_submit(encoder).unwrap();
        } else {
            for level in 0..desc.mip_levels {
                let (w, h) = desc.level_extent(level);
                let size = desc.format.level_size(w, h).unwrap() as usize;
                for slice in 0..desc.slice_count() {
                    ctx.gpu_write_texture(&texture, level, slice, &vec![0xA5; size])
                        .unwrap();
                }
            }
        }
        ctx.gpu_destroy_texture(texture);
        assert!(ctx.gpu_settle(Duration::from_secs(10)).unwrap());
    };
    let zeroed = |ctx: &mut Validated, mut desc: TextureDescriptor| {
        dirty(ctx, desc);
        desc.zeroed = true;
        ctx.gpu_create_texture(&desc).unwrap()
    };
    for mut ctx in contexts() {
        let level = |l: u32| (SIZE >> l) as usize;
        let zeros = |l: u32| vec![0u8; level(l) * level(l) * 4];

        // Every level and slice of an array, and every face of a cube, read
        // back as zeros.
        let array = zeroed(&mut ctx, {
            let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
            d.render_target = true;
            d.mip_levels = 3;
            d.layers = 2;
            d
        });
        let cube = zeroed(&mut ctx, {
            let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
            d.ty = TextureType::Cube;
            d.mip_levels = 2;
            d
        });
        for (texture, levels, slices) in [(&array, 3, 2), (&cube, 2, 6)] {
            for l in 0..levels {
                for slice in 0..slices {
                    assert_eq!(
                        ctx.gpu_read_texture(texture, l, slice).unwrap(),
                        zeros(l),
                        "level {l}, slice {slice}"
                    );
                }
            }
        }

        // Copied from, into a buffer and into another texture, and loaded
        // as an attachment and stored, at a level and slice past the first
        // where the driver can load one.
        let size = (level(1) * level(1) * 4) as u64;
        let download = buffer_of(&mut ctx, &vec![77u8; size as usize]);
        // Filled first, so that the copy into it is seen.
        let other = target(&mut ctx, SIZE, SIZE);
        ctx.gpu_write_texture(&other, 0, 0, &vec![40u8; (SIZE * SIZE * 4) as usize])
            .unwrap();
        let color = target(&mut ctx, SIZE, SIZE);
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_copy_texture_to_buffer(
            &mut encoder,
            &array,
            TextureRegion::whole(&array, 1, 1),
            &download,
            0,
        )
        .expect("a copy out of a zeroed level");
        ctx.gpu_copy_texture_to_texture(
            &mut encoder,
            &cube,
            TextureRegion::whole(&cube, 0, 5),
            &other,
            TextureRegion::whole(&other, 0, 0),
        )
        .expect("a copy from a zeroed face");
        // A level past the base where the driver can load one. Where it
        // cannot -- Mesa's `pvr` loads the base into whichever is attached --
        // the load of that level is refused for the driver's reason, not for
        // the level being unwritten, and the base is loaded instead.
        let loaded = |level, slice| PassTarget {
            colors: vec![ColorAttachment {
                level,
                slice,
                load: LoadAction::Load,
                ..ColorAttachment::cleared(&array, BLUE)
            }],
            depth_stencil: None,
        };
        let stored = if ctx.capabilities().gpu.subresource_load {
            ctx.gpu_begin_pass(&mut encoder, &loaded(2, 1))
                .expect("a load of a zeroed level");
            (2, 1)
        } else {
            assert!(
                matches!(
                    ctx.gpu_begin_pass(&mut encoder, &loaded(2, 1)),
                    Err(Error::Unsupported(why)) if why.contains("loads the base")
                ),
                "a load of a zeroed level this driver cannot load"
            );
            ctx.gpu_begin_pass(&mut encoder, &loaded(0, 0))
                .expect("a load of a zeroed base level");
            (0, 0)
        };
        ctx.gpu_end_pass(&mut encoder).unwrap();

        // Sampled: the textured program's tint of 1 passes the texel
        // through, and with no blend it lands as it is.
        let made = textured(&mut ctx);
        let vertices = buffer_of(&mut ctx, &uv_quad());
        let uniforms = buffer_of(&mut ctx, &info([1.0; 4], [0.0, 0.0], [1.0, 1.0]));
        let indices: Vec<u8> = [0u16, 1, 2, 0, 2, 3]
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect();
        let indices = buffer_of(&mut ctx, &indices);
        let sampled = zeroed(
            &mut ctx,
            TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 2, 2),
        );
        let state = DrawState::default();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        ctx.gpu_draw(
            &mut encoder,
            &Draw {
                program: &made.program,
                state: &state,
                vertex_buffers: &[VertexBufferBinding {
                    binding: 0,
                    buffer: &vertices,
                    offset: 0,
                }],
                indices: Some(IndexBinding {
                    buffer: &indices,
                    offset: 0,
                    ty: IndexType::Int16,
                }),
                uniforms: &[UniformBinding {
                    binding: 0,
                    buffer: &uniforms,
                    offset: 0,
                    length: 32,
                }],
                textures: &[TextureBinding {
                    binding: 1,
                    texture: &sampled,
                    sampler: SamplerDescriptor::default(),
                }],
                viewport: None,
                scissor: None,
                stencil_reference: 0,
                first: 0,
                count: 6,
                instance_count: 1,
            },
        )
        .expect("a draw sampling a zeroed texture");
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();

        assert_eq!(
            ctx.gpu_read_buffer(&download, 0, size).unwrap(),
            zeros(1),
            "the copy into a buffer"
        );
        assert_eq!(
            ctx.gpu_read_texture(&other, 0, 0).unwrap(),
            zeros(0),
            "the copy into a texture"
        );
        assert_eq!(
            ctx.gpu_read_texture(&array, stored.0, stored.1).unwrap(),
            zeros(stored.0),
            "the level loaded and stored"
        );
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        for (x, y) in [(2, 2), (13, 2), (2, 13), (13, 13)] {
            assert_eq!(texel(&pixels, SIZE, x, y), [0; 4], "sampled at {x},{y}");
        }

        // Depth and stencil, loaded: a draw kept only where it is farther
        // than what was loaded shows at a depth of 0.001, so what was
        // loaded is below it; and a stencil test against 0 passes
        // everywhere and against 1 nowhere.
        let format = depth_format(&ctx);
        if ctx.gpu_format_support(format).transfer {
            let depth = zeroed(&mut ctx, {
                let mut d = TextureDescriptor::sampled(format, SIZE, SIZE);
                d.render_target = true;
                d.shader_read = false;
                d
            });
            let flat = flat(&mut ctx);
            let quad = buffer_of(&mut ctx, &full(0.001, RED));
            let depth_tested = DrawState {
                depth_compare: CompareFunction::Greater,
                ..DrawState::default()
            };
            let mut stencil_tested = DrawState::default();
            stencil_tested.stencil_front.compare = CompareFunction::Equal;
            stencil_tested.stencil_back = stencil_tested.stencil_front;
            for (state, reference, want, what) in [
                (
                    &depth_tested,
                    0,
                    RED,
                    "z 0.001 is farther than the depth loaded",
                ),
                (&stencil_tested, 0, RED, "stencil 0 matches 0"),
                (&stencil_tested, 1, BLUE, "stencil 0 does not match 1"),
            ] {
                let mut encoder = ctx.gpu_begin().unwrap();
                ctx.gpu_begin_pass(
                    &mut encoder,
                    &PassTarget {
                        colors: vec![ColorAttachment::cleared(&color, BLUE)],
                        depth_stencil: Some(DepthStencilAttachment {
                            depth_load: LoadAction::Load,
                            stencil_load: LoadAction::Load,
                            ..DepthStencilAttachment::transient(&depth)
                        }),
                    },
                )
                .expect("a load of a zeroed depth and stencil texture");
                ctx.gpu_draw(
                    &mut encoder,
                    &Draw {
                        program: &flat.program,
                        state,
                        vertex_buffers: &[VertexBufferBinding {
                            binding: 0,
                            buffer: &quad,
                            offset: 0,
                        }],
                        indices: None,
                        uniforms: &[],
                        textures: &[],
                        viewport: None,
                        scissor: None,
                        stencil_reference: reference,
                        first: 0,
                        count: 6,
                        instance_count: 1,
                    },
                )
                .unwrap();
                ctx.gpu_end_pass(&mut encoder).unwrap();
                ctx.gpu_submit(encoder).unwrap();
                let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
                assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(want), "{what}");
            }
            ctx.gpu_destroy_buffer(quad);
            ctx.gpu_destroy_texture(depth);
            flat.destroy(&mut ctx);
        } else {
            eprintln!("skipping depth and stencil: the device cannot clear {format:?}");
        }

        // A stencil-only texture reads back, where the device has one.
        if ctx.gpu_format_support(PixelFormat::S8Uint).transfer {
            let stencil = zeroed(&mut ctx, {
                let mut d = TextureDescriptor::sampled(PixelFormat::S8Uint, SIZE, SIZE);
                d.shader_read = false;
                d
            });
            assert_eq!(
                ctx.gpu_read_texture(&stencil, 0, 0).unwrap(),
                vec![0u8; (SIZE * SIZE) as usize],
                "a stencil-only texture"
            );
            ctx.gpu_destroy_texture(stencil);
        } else {
            eprintln!("skipping the stencil-only read back: the device cannot clear S8Uint");
        }

        for buffer in [download, vertices, uniforms, indices] {
            ctx.gpu_destroy_buffer(buffer);
        }
        for texture in [array, cube, other, color, sampled] {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
    }
}

/// Asking for a zeroed texture that cannot be cleared, or whose clear would
/// mean nothing, is refused by name and not ignored: a transient one, a
/// multisampled one and a compressed one.
#[test]
fn a_zeroed_texture_that_cannot_be_is_refused() {
    for mut ctx in contexts() {
        let mut transient = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
        transient.storage = StorageMode::DeviceTransient;
        transient.render_target = true;
        transient.shader_read = false;
        let mut multisampled = transient;
        multisampled.storage = StorageMode::DevicePrivate;
        multisampled.ty = TextureType::Texture2DMultisample;
        multisampled.sample_count = 4;
        let compressed = TextureDescriptor::sampled(PixelFormat::Bc1RgbaUnorm, SIZE, SIZE);
        for (mut desc, what) in [
            (transient, "zeroed transient"),
            (multisampled, "zeroed multisampled"),
            (compressed, "zeroed compressed"),
        ] {
            desc.zeroed = true;
            match ctx.gpu_create_texture(&desc) {
                Err(Error::Unsupported(why)) => {
                    assert!(why.contains(what), "{what}: refused for {why}")
                }
                other => panic!("{what}: {other:?}"),
            }
        }
    }
}

/// A stencil write mask holding back some of the eight bits is refused
/// where the device writes them all, and nothing else about stencil is.
///
/// Found on an i.MX 8M Plus, whose VeriSilicon driver wrote a reference of
/// 5 whole through masks of 4, 1 and 0, set while recording or built into
/// the pipeline; the compare mask and the reference it honors. A mask that
/// holds bits back on a face whose every outcome keeps the value writes
/// nothing, and is drawn with.
#[test]
fn a_stencil_write_mask_is_refused_where_every_bit_is_written() {
    for mut ctx in contexts() {
        ctx.gpu_withhold_stencil_write_mask();
        assert!(!ctx.gpu_limits().stencil_write_mask);
        let quad = full(0.5, RED);
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let vertices = buffer_of(&mut ctx, &quad);
        let face = |write_mask: u32, op: StencilOperation| {
            let mut state = DrawState::default();
            state.stencil_front.depth_stencil_pass = op;
            state.stencil_front.write_mask = write_mask;
            state.stencil_back = state.stencil_front;
            state
        };
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .unwrap();
        let pipelines = ctx.gpu_pipeline_count();
        for (state, accepted, what) in [
            (
                face(4, StencilOperation::SetToReferenceValue),
                false,
                "a mask of 4",
            ),
            (
                face(0, StencilOperation::IncrementClamp),
                false,
                "a mask of none",
            ),
            (
                face(0xff, StencilOperation::SetToReferenceValue),
                true,
                "all eight bits",
            ),
            (face(!0, StencilOperation::Invert), true, "every bit"),
            (
                face(4, StencilOperation::Keep),
                true,
                "a mask on a face that keeps",
            ),
        ] {
            let drawn = ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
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
                    stencil_reference: 5,
                    first: 0,
                    count: 6,
                    instance_count: 1,
                },
            );
            if accepted {
                drawn.unwrap_or_else(|e| panic!("{what} was refused: {e}"));
            } else {
                assert!(
                    matches!(drawn, Err(Error::Unsupported(_))),
                    "{what} was accepted"
                );
            }
        }
        // The two refused made no pipeline; the three accepted, one each,
        // their operations being three.
        assert_eq!(ctx.gpu_pipeline_count(), pipelines + 3);
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(depth);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// A back face writing stencil through a mask other than the front face's
/// is refused where the device uses the front's for both, and nothing else
/// about stencil is.
///
/// Found on an SA8155P, whose Adreno 640 driver wrote both faces of a quad
/// wound each way through the front's mask, set while recording in either
/// order or built into the pipeline; each face's operations it honors. A
/// back face that keeps the value writes nothing whatever its mask, and a
/// front face's mask alone is the device's to honor, so both are drawn with.
///
/// Not on a device that writes every bit whatever the mask: there the masks
/// drawn with here, 4 on both faces and 4 on a front over a back that keeps,
/// are refused for that first, and nothing here could tell the two refusals
/// apart. `a_stencil_write_mask_is_refused_where_every_bit_is_written` is the
/// test of that one. The check is the same code on every device, so where
/// this test skips it has run elsewhere.
#[test]
fn a_back_face_s_own_stencil_write_mask_is_refused_where_the_front_s_is_used() {
    for mut ctx in contexts() {
        if !ctx.gpu_limits().stencil_write_mask {
            eprintln!("skipping: this device writes every stencil bit whatever the mask");
            continue;
        }
        ctx.gpu_withhold_stencil_write_mask_per_face();
        assert!(!ctx.gpu_limits().stencil_write_mask_per_face);
        let quad = full(0.5, RED);
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let vertices = buffer_of(&mut ctx, &quad);
        let faces = |front: u32, back: u32, back_op: StencilOperation| {
            let mut state = DrawState::default();
            state.stencil_front.depth_stencil_pass = StencilOperation::SetToReferenceValue;
            state.stencil_front.write_mask = front;
            state.stencil_back.depth_stencil_pass = back_op;
            state.stencil_back.write_mask = back;
            state
        };
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .unwrap();
        let pipelines = ctx.gpu_pipeline_count();
        for (state, accepted, what) in [
            (
                faces(4, 1, StencilOperation::SetToReferenceValue),
                false,
                "a back mask of 1 under a front mask of 4",
            ),
            (
                faces(!0, 0, StencilOperation::IncrementClamp),
                false,
                "a back mask of none under a front mask of every bit",
            ),
            (
                faces(4, 4, StencilOperation::SetToReferenceValue),
                true,
                "the same mask on both",
            ),
            (
                faces(0xff, !0, StencilOperation::Invert),
                true,
                "masks that differ only past the eighth bit",
            ),
            (
                faces(4, 1, StencilOperation::Keep),
                true,
                "a mask of its own on a back face that keeps",
            ),
        ] {
            let drawn = ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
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
                    stencil_reference: 5,
                    first: 0,
                    count: 6,
                    instance_count: 1,
                },
            );
            if accepted {
                drawn.unwrap_or_else(|e| panic!("{what} was refused: {e}"));
            } else {
                assert!(
                    matches!(drawn, Err(Error::Unsupported(_))),
                    "{what} was accepted"
                );
            }
        }
        // The two refused made no pipeline; the three accepted, one each,
        // their back faces' operations being three.
        assert_eq!(ctx.gpu_pipeline_count(), pipelines + 3);
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_texture(depth);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// Each mip level of a 64-texel square in a color of its own, so the level a
/// sample came from can be read back from its color.
const LEVEL_COLORS: [[u8; 4]; 7] = [
    [255, 0, 0, 255],
    [0, 255, 0, 255],
    [0, 0, 255, 255],
    [255, 255, 0, 255],
    [0, 255, 255, 255],
    [255, 0, 255, 255],
    [255, 255, 255, 255],
];

/// The level whose color `texel` is nearest.
fn level_of(texel: [u8; 4]) -> usize {
    let distance = |c: &[u8; 4]| -> u32 {
        c.iter()
            .zip(&texel)
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum()
    };
    (0..LEVEL_COLORS.len())
        .min_by_key(|&level| distance(&LEVEL_COLORS[level]))
        .expect("levels")
}

/// The level a full-target quad samples from a mip chain in [`LEVEL_COLORS`]
/// with `max_anisotropy`, where its coordinates run eight times as fast
/// across as down: 32 texels a pixel across, 4 down.
fn sampled_level(ctx: &mut Validated, max_anisotropy: u32) -> emblema_hal::Result<usize> {
    let textured = textured(ctx);
    let chain = ctx
        .gpu_create_texture(&{
            let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, 64, 64);
            d.mip_levels = 7;
            d
        })
        .expect("a mip chain");
    for (level, color) in LEVEL_COLORS.iter().enumerate() {
        let (w, h) = chain.descriptor().level_extent(level as u32);
        let texels: Vec<u8> = color.repeat((w * h) as usize);
        ctx.gpu_write_texture(&chain, level as u32, 0, &texels)
            .expect("a level");
    }
    let made = target(ctx, SIZE, SIZE);
    let quad = buffer_of(
        ctx,
        &floats(&[
            -1.0, -1.0, 0.0, 0.0, //
            1.0, -1.0, 8.0, 0.0, //
            1.0, 1.0, 8.0, 1.0, //
            -1.0, 1.0, 0.0, 1.0,
        ]),
    );
    let indices: Vec<u8> = [0u16, 1, 2, 0, 2, 3]
        .iter()
        .flat_map(|i| i.to_le_bytes())
        .collect();
    let indices = buffer_of(ctx, &indices);
    let block = buffer_of(ctx, &info([1.0; 4], [0.0, 0.0], [1.0, 1.0]));
    // Linear within a level, the nearest level: each level is one color, so
    // what comes back names the level and is not a blend of two.
    let mut sampler = SamplerDescriptor::default();
    sampler.min_filter = MinMagFilter::Linear;
    sampler.mag_filter = MinMagFilter::Linear;
    sampler.mip_filter = MipFilter::Nearest;
    sampler.width_address_mode = SamplerAddressMode::Repeat;
    sampler.max_anisotropy = max_anisotropy;
    let state = DrawState::default();

    let pipelines = ctx.gpu_pipeline_count();
    let mut encoder = ctx.gpu_begin().expect("an encoder");
    let drawn = ctx
        .gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&made, [0.0; 4])],
                depth_stencil: None,
            },
        )
        .and_then(|()| {
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &textured.program,
                    state: &state,
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: &quad,
                        offset: 0,
                    }],
                    indices: Some(IndexBinding {
                        buffer: &indices,
                        offset: 0,
                        ty: IndexType::Int16,
                    }),
                    uniforms: &[UniformBinding {
                        binding: 0,
                        buffer: &block,
                        offset: 0,
                        length: 32,
                    }],
                    textures: &[TextureBinding {
                        binding: 1,
                        texture: &chain,
                        sampler,
                    }],
                    viewport: None,
                    scissor: None,
                    stencil_reference: 0,
                    first: 0,
                    count: 6,
                    instance_count: 1,
                },
            )
        });
    let result = match drawn {
        Ok(()) => {
            ctx.gpu_end_pass(&mut encoder).expect("end");
            ctx.gpu_submit(encoder).expect("submit");
            let pixels = ctx.gpu_read_texture(&made, 0, 0).expect("readback");
            Ok(level_of(texel(&pixels, SIZE, SIZE / 2, SIZE / 2)))
        }
        Err(e) => {
            // Refused with nothing done: no pipeline built for a draw that
            // never happens, and the pass still open to end and submit.
            assert_eq!(
                ctx.gpu_pipeline_count(),
                pipelines,
                "a refused draw built a pipeline"
            );
            ctx.gpu_end_pass(&mut encoder).expect("the pass ends");
            ctx.gpu_submit(encoder).expect("and is submitted, empty");
            Err(e)
        }
    };
    for buffer in [quad, indices, block] {
        ctx.gpu_destroy_buffer(buffer);
    }
    for texture in [chain, made] {
        ctx.gpu_destroy_texture(texture);
    }
    textured.destroy(ctx);
    result
}

/// With anisotropy, a footprint eight times as long as it is wide is
/// sampled from the level its width needs, not its length: base level 5
/// becomes level 2 at eight or more, and at most 4 at the least a device
/// with the feature has. Without it, from level 5.
///
/// The spec leaves how anisotropic filtering approximates the footprint to
/// the implementation, so the bounds are a level wide either way. A driver
/// set to force anisotropy on every sampler -- a debug override, not a
/// default -- fails the first assertion, and is saying so correctly.
#[test]
fn an_anisotropic_sampler_reads_a_stretched_footprint_from_a_finer_level() {
    for mut ctx in contexts() {
        let limit = ctx.capabilities().gpu.max_sampler_anisotropy;
        let without = sampled_level(&mut ctx, 1).expect("a sampler without anisotropy");
        assert!(
            without >= 5,
            "without anisotropy the long axis picks the level: got {without}"
        );
        if limit < 2 {
            eprintln!("skipping the anisotropic draw: the device has none");
            continue;
        }
        let with = sampled_level(&mut ctx, limit.min(16)).expect("an anisotropic sampler");
        assert!(
            with <= 4,
            "at {} the short axis picks the level: got {with}",
            limit.min(16)
        );
        // 0 is none as well.
        assert_eq!(sampled_level(&mut ctx, 0).unwrap(), without);
    }
}

/// More than the device allows is refused, by name, rather than clamped.
#[test]
fn a_sampler_past_the_devices_anisotropy_is_refused() {
    for mut ctx in contexts() {
        let limit = ctx.capabilities().gpu.max_sampler_anisotropy;
        match sampled_level(&mut ctx, limit.max(1) + 1) {
            Err(Error::LimitExceeded {
                what: "sampler anisotropy",
                requested,
                ..
            }) => assert_eq!(requested, u64::from(limit.max(1) + 1)),
            other => panic!("one past {limit} was not refused: {:?}", other.map(|_| ())),
        }
    }
}

/// A device made without the feature reports none and refuses any, and the
/// validation layer sees no sampler ask for what the device lacks.
#[test]
fn a_device_without_anisotropy_refuses_any() {
    // The default device, so a context that cannot be made is a failure
    // where Vulkan is expected rather than a quiet skip.
    let mut ctx = match Validated::without(
        DevicePreference::Auto,
        emblema_hal::Capability::SamplerAnisotropy,
    ) {
        Ok(ctx) => ctx,
        Err(e) => return common::unmade(DevicePreference::Auto, e),
    };
    assert_eq!(ctx.capabilities().gpu.max_sampler_anisotropy, 0);
    assert!(matches!(
        sampled_level(&mut ctx, 2),
        Err(Error::LimitExceeded {
            what: "sampler anisotropy",
            limit: 1,
            ..
        })
    ));
    assert!(sampled_level(&mut ctx, 1).unwrap() >= 5);
}

/// A pass on attachments an earlier pass was on makes no image view and no
/// framebuffer, and neither does a draw sampling a texture an earlier draw
/// sampled: each is made once and kept with its texture (#405).
///
/// Kept because making one is not free, and on lavapipe of Mesa 26.2 not
/// prompt: it makes no view until its queue thread has finished drawing, so
/// a pass begun while an earlier submission was drawing waited for that
/// drawing.
#[test]
fn a_pass_or_a_draw_repeated_makes_no_view_and_no_framebuffer() {
    for mut ctx in contexts() {
        let made = textured(&mut ctx);
        let texture = four_colors(&mut ctx);
        let color = ctx
            .gpu_create_texture(&{
                let mut d = TextureDescriptor::sampled(PixelFormat::R8G8B8A8Unorm, SIZE, SIZE);
                d.render_target = true;
                d.mip_levels = 2;
                d
            })
            .expect("a color target of two levels");
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let before = ctx.gpu_views_and_framebuffers_made();
        assert_eq!(ctx.gpu_framebuffer_count(), 0);

        let pass = |ctx: &mut Validated,
                    color: &Texture,
                    depth: Option<&Texture>,
                    load: LoadAction,
                    level: u32| {
            let mut encoder = ctx.gpu_begin().expect("an encoder");
            ctx.gpu_begin_pass(
                &mut encoder,
                &PassTarget {
                    colors: vec![ColorAttachment {
                        level,
                        load,
                        ..ColorAttachment::cleared(color, BLUE)
                    }],
                    depth_stencil: depth.map(DepthStencilAttachment::transient),
                },
            )
            .expect("a pass");
            ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
            ctx.gpu_submit(encoder).expect("submitted");
        };
        let since = |ctx: &Validated| {
            let now = ctx.gpu_views_and_framebuffers_made();
            (now.0 - before.0, now.1 - before.1)
        };

        // The first pass makes a view of each attachment and a framebuffer
        // of the two.
        pass(&mut ctx, &color, Some(&depth), LoadAction::Clear, 0);
        assert_eq!(since(&ctx), (2, 1), "the first pass");
        // The same again, in another submission, makes nothing.
        pass(&mut ctx, &color, Some(&depth), LoadAction::Clear, 0);
        assert_eq!(since(&ctx), (2, 1), "the same pass again");
        // Nor does one that loads where that cleared: another render pass
        // object, and one the same framebuffer serves.
        pass(&mut ctx, &color, Some(&depth), LoadAction::Load, 0);
        assert_eq!(
            since(&ctx),
            (2, 1),
            "a pass that loads the same attachments"
        );
        assert_eq!(ctx.gpu_framebuffer_count(), 1);
        // The color alone is another set of attachments: its view is there
        // already, and the framebuffer is new.
        pass(&mut ctx, &color, None, LoadAction::Load, 0);
        assert_eq!(since(&ctx), (2, 2), "the color without the depth");
        // And another level is another view.
        pass(&mut ctx, &color, None, LoadAction::Clear, 1);
        assert_eq!(since(&ctx), (3, 3), "another level");
        // Loaded, where the driver can load a level past the base; Mesa's
        // `pvr` cannot, and is refused it.
        let again = if ctx.capabilities().gpu.subresource_load {
            LoadAction::Load
        } else {
            LoadAction::Clear
        };
        pass(&mut ctx, &color, None, again, 1);
        assert_eq!(since(&ctx), (3, 3), "that level again");
        assert_eq!(ctx.gpu_framebuffer_count(), 3);

        // A texture is sampled through one view however many draws and
        // submissions sample it. Each call makes a target of its own, and
        // so a view and a framebuffer of that, which go with the target.
        let drawn = ctx.gpu_views_and_framebuffers_made();
        for _ in 0..3 {
            let pixels = sampled_through(&mut ctx, &made, &texture, 1.0).expect("a draw");
            assert_eq!(texel(&pixels, SIZE, 2, 2), bytes_of(RED));
        }
        let now = ctx.gpu_views_and_framebuffers_made();
        assert_eq!(
            (now.0 - drawn.0, now.1 - drawn.1),
            (4, 3),
            "one view of the sampled texture, and a view and a framebuffer of each target"
        );
        assert_eq!(ctx.gpu_framebuffer_count(), 3, "each target's went with it");

        // A texture's framebuffers go with it, at once, and leave those of
        // the textures that are still here.
        ctx.gpu_destroy_texture(depth);
        assert_eq!(
            ctx.gpu_framebuffer_count(),
            2,
            "the one with the depth is gone"
        );
        // What is left still draws, through what was kept.
        pass(&mut ctx, &color, None, LoadAction::Load, 0);
        assert_eq!(ctx.gpu_views_and_framebuffers_made(), now);
        ctx.gpu_destroy_texture(color);
        assert_eq!(ctx.gpu_framebuffer_count(), 0);
        ctx.gpu_destroy_texture(texture);
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_kept_count(), 0);
    }
}

/// A texture destroyed while a submission is still drawing to it keeps its
/// views and its framebuffer until that submission is over, and a pass
/// begun meanwhile on another texture makes its own.
///
/// The framebuffer leaves the table when the texture is destroyed, not when
/// it is released: a view made later may be given the handle a destroyed
/// one had, and would find the dead framebuffer under it.
#[test]
fn a_texture_destroyed_under_a_submission_keeps_its_views_until_it_is_over() {
    for mut ctx in contexts() {
        let made = flat(&mut ctx);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let before = ctx.memory_used();

        // Many times over, so that handles are reused where a driver reuses
        // them, each texture destroyed with its submission unfinished.
        let mut submissions = Vec::new();
        for _ in 0..8 {
            let color = target(&mut ctx, SIZE, SIZE);
            let mut encoder = ctx.gpu_begin().unwrap();
            record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
            let submission = ctx.gpu_submit_deferred(encoder).expect("submitted");
            assert_eq!(ctx.gpu_framebuffer_count(), 1);
            ctx.gpu_destroy_texture(color);
            assert_eq!(
                ctx.gpu_framebuffer_count(),
                0,
                "a destroyed texture's framebuffer was left to be found"
            );
            submissions.push(submission);
        }
        for submission in submissions {
            ctx.gpu_retire(submission).expect("retired");
        }
        assert_eq!(ctx.gpu_kept_count(), 0);
        assert_eq!(ctx.memory_used(), before);

        // A recording given up after its pass keeps what the pass made, for
        // the pass that follows on the same texture.
        let color = target(&mut ctx, SIZE, SIZE);
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        ctx.gpu_discard(encoder);
        let kept = ctx.gpu_views_and_framebuffers_made();
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &vertices, &color);
        ctx.gpu_submit(encoder).expect("submitted");
        assert_eq!(ctx.gpu_views_and_framebuffers_made(), kept);
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));

        ctx.gpu_destroy_texture(color);
        ctx.gpu_destroy_buffer(vertices);
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_framebuffer_count(), 0);
    }
}

/// A pass on attachments drawn to before is begun without waiting for an
/// earlier submission that is still drawing (#405).
///
/// lavapipe is where it waited: at Mesa 26.2 it makes no image view until
/// its queue thread has finished drawing, and a pass made one for each
/// attachment. A lavapipe built from Mesa main since does not wait whether
/// or not a view is made, and this passes there either way. So it
/// is lavapipe that is held to it, by name; on any other device this runs
/// and asserts nothing about time. The first submission is long enough to
/// be drawing still when the second pass has begun -- about a second of a
/// software rasterizer's time against the microseconds a pass takes -- and
/// where it has finished before the pass is even asked for, nothing is
/// claimed.
///
/// Only a pass repeated is spared the wait. The first pass on a texture,
/// and the first draw to sample one, still make a view.
#[test]
fn a_pass_begun_behind_a_long_draw_does_not_wait_for_it() {
    use std::time::Duration;
    for mut ctx in contexts() {
        let lavapipe = common::is_lavapipe(&ctx.capabilities().device_name);
        let made = flat(&mut ctx);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));
        let long = target(&mut ctx, 64, 64);
        let short = target(&mut ctx, SIZE, SIZE);
        let state = DrawState::default();
        let record = |ctx: &mut Validated,
                      encoder: &mut emblema_hal_vulkan::gpu::Encoder,
                      color: &Texture,
                      instances: u32| {
            ctx.gpu_begin_pass(
                encoder,
                &PassTarget {
                    colors: vec![ColorAttachment::cleared(color, BLUE)],
                    depth_stencil: None,
                },
            )
            .expect("a pass");
            ctx.gpu_draw(
                encoder,
                &Draw {
                    program: &made.program,
                    state: &state,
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
                    instance_count: instances,
                },
            )
            .expect("a draw");
            ctx.gpu_end_pass(encoder).expect("the pass ended");
        };
        // Both passes once, so that what follows makes nothing new.
        for color in [&long, &short] {
            let mut encoder = ctx.gpu_begin().unwrap();
            record(&mut ctx, &mut encoder, color, 1);
            ctx.gpu_submit(encoder).expect("submitted");
        }
        let made_before = ctx.gpu_views_and_framebuffers_made();

        // Every instance covers the target: on a software rasterizer, long.
        // How long is the machine's to say -- a board's lavapipe is many
        // times slower than a desktop's -- so a short draw is timed first
        // and the long one sized from it, to about a second: long against
        // the microseconds a pass takes, and against a test thread kept
        // off its core for a while, and short enough to run everywhere. A
        // hardware device is given few, having nothing to show here.
        let instances = if lavapipe {
            const TRIAL: u32 = 50_000;
            let mut encoder = ctx.gpu_begin().unwrap();
            record(&mut ctx, &mut encoder, &long, TRIAL);
            let started = std::time::Instant::now();
            ctx.gpu_submit(encoder).expect("submitted");
            let trial = started.elapsed().as_secs_f64().max(1e-6);
            ((f64::from(TRIAL) / trial) as u32).clamp(TRIAL, 40_000_000)
        } else {
            1_000
        };
        let mut encoder = ctx.gpu_begin().unwrap();
        record(&mut ctx, &mut encoder, &long, instances);
        let first = ctx.gpu_submit_deferred(encoder).expect("submitted");
        let drawing_before = !ctx.gpu_wait(&first, Duration::ZERO).expect("asked");

        let mut encoder = ctx.gpu_begin().unwrap();
        record(&mut ctx, &mut encoder, &short, 1);
        let drawing_after = !ctx.gpu_wait(&first, Duration::ZERO).expect("asked");
        let second = ctx.gpu_submit_deferred(encoder).expect("submitted");

        assert_eq!(
            ctx.gpu_views_and_framebuffers_made(),
            made_before,
            "a pass repeated made a view or a framebuffer"
        );
        if lavapipe && drawing_before {
            assert!(
                drawing_after,
                "the first submission had finished by the time the second pass was \
                 recorded: the pass waited for it"
            );
        } else if lavapipe {
            eprintln!("skipping: the long draw had finished before the pass was begun");
        }

        assert!(ctx.gpu_wait(&first, Duration::from_secs(120)).unwrap());
        ctx.gpu_retire(first).expect("retired");
        ctx.gpu_retire(second).expect("retired");
        let pixels = ctx.gpu_read_texture(&short, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 8, 8), bytes_of(RED));
        for texture in [long, short] {
            ctx.gpu_destroy_texture(texture);
        }
        ctx.gpu_destroy_buffer(vertices);
        made.destroy(&mut ctx);
    }
}

/// The three formats with a stencil, those this device draws into.
fn stencil_formats(ctx: &Validated) -> Vec<PixelFormat> {
    [
        PixelFormat::S8Uint,
        PixelFormat::D24UnormS8Uint,
        PixelFormat::D32FloatS8Uint,
    ]
    .into_iter()
    .filter(|f| ctx.gpu_format_support(*f).depth_stencil_target)
    .collect()
}

/// What the probe finds a device does with a stencil write mask is what the
/// device was named for, on every format it has: on the two drivers known
/// to have a fault the probe finds it, and on every other it finds none
/// (#363). A device that fails this has a fault nobody had measured, which
/// the probe now refuses the draws for, or is named for one it has lost.
#[test]
fn the_stencil_write_mask_probe_agrees_with_the_devices_named() {
    for mut ctx in contexts() {
        let named = ctx.gpu_limits();
        let formats = stencil_formats(&ctx);
        assert!(!formats.is_empty(), "no format with a stencil to draw into");
        for format in &formats {
            assert_eq!(ctx.gpu_measured_stencil_write_masks(*format), None);
        }
        ctx.gpu_measure_stencil_write_masks().expect("measured");
        for format in &formats {
            let (masked, per_face) = ctx
                .gpu_measured_stencil_write_masks(*format)
                .expect("a format measured");
            eprintln!(
                "{}: {format:?}: a write mask holds bits back: {masked}; \
                 each face has its own: {per_face}",
                ctx.capabilities().device_name
            );
            assert_eq!(
                masked, named.stencil_write_mask,
                "{format:?}: whether a write mask holds bits back"
            );
            // Where every bit is written the faces cannot be told apart,
            // and are not measured.
            if masked {
                assert_eq!(
                    per_face, named.stencil_write_mask_per_face,
                    "{format:?}: whether each face has its own write mask"
                );
            }
        }
        let after = ctx.gpu_limits();
        assert_eq!(
            (after.stencil_write_mask, after.stencil_write_mask_per_face),
            (named.stencil_write_mask, named.stencil_write_mask_per_face)
        );
        // Measured once: asked again, nothing is drawn.
        let made = ctx.gpu_views_and_framebuffers_made();
        ctx.gpu_measure_stencil_write_masks().expect("measured");
        assert_eq!(ctx.gpu_views_and_framebuffers_made(), made);
        assert_eq!(ctx.gpu_kept_count(), 0);
        assert_eq!(ctx.gpu_framebuffer_count(), 0);
        assert_eq!(ctx.gpu_pipeline_count(), 0);
    }
}

/// One draw of six of `vertices` in the open pass, marking stencil with the
/// reference 5 through `front` and `back`, or drawing where it equals
/// `asked`.
fn stencil_draw(
    ctx: &mut Validated,
    encoder: &mut emblema_hal_vulkan::gpu::Encoder,
    program: &Program,
    vertices: &Buffer,
    marks: Option<(u32, u32)>,
    asked: u32,
) -> Result<(), Error> {
    let mut state = DrawState::default();
    match marks {
        Some((front, back)) => {
            state.stencil_front.depth_stencil_pass = StencilOperation::SetToReferenceValue;
            state.stencil_back = state.stencil_front;
            state.stencil_front.write_mask = front;
            state.stencil_back.write_mask = back;
        }
        None => {
            state.stencil_front.compare = CompareFunction::Equal;
            state.stencil_back = state.stencil_front;
        }
    }
    ctx.gpu_draw(
        encoder,
        &Draw {
            program,
            state: &state,
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: vertices,
                offset: 0,
            }],
            indices: None,
            uniforms: &[],
            textures: &[],
            viewport: None,
            scissor: None,
            stencil_reference: if marks.is_some() { 5 } else { asked },
            first: 0,
            count: 6,
            instance_count: 1,
        },
    )
}

/// The first draw that writes stencil through a mask measures its pass's
/// format before it is judged, inside the recording it is part of, which
/// goes on as if nothing had happened: what it used is kept, a buffer
/// destroyed under it among that, it is still the one recording, and it
/// draws what it recorded (#363).
#[test]
fn a_draw_through_a_stencil_write_mask_measures_its_format_first() {
    for mut ctx in contexts() {
        let named = ctx.gpu_limits();
        if !named.stencil_write_mask {
            eprintln!("skipping: this device is named for writing every stencil bit");
            continue;
        }
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let format = depth_format(&ctx);
        let left = buffer_of(&mut ctx, &rect(-1.0, -1.0, 0.0, 1.0, 0.5, GREEN));
        let everywhere = buffer_of(&mut ctx, &full(0.5, RED));
        let unmarked = buffer_of(&mut ctx, &full(0.5, BLUE));

        // A submission the device has not been asked about, in flight
        // while the probe makes its own.
        let other = target(&mut ctx, SIZE, SIZE);
        let mut encoder = ctx.gpu_begin().unwrap();
        record_flat(&mut ctx, &mut encoder, &made.program, &everywhere, &other);
        let earlier = ctx.gpu_submit_deferred(encoder).expect("submitted");

        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
            },
        )
        .expect("a pass");
        // A draw that needs no mask measures nothing.
        stencil_draw(&mut ctx, &mut encoder, &made.program, &unmarked, None, 9).expect("a draw");
        assert_eq!(ctx.gpu_measured_stencil_write_masks(format), None);
        // What that draw read is destroyed, and kept for the recording.
        ctx.gpu_destroy_buffer(unmarked);
        assert_eq!(ctx.gpu_kept_count(), 1);

        stencil_draw(
            &mut ctx,
            &mut encoder,
            &made.program,
            &left,
            Some((4, 4)),
            0,
        )
        .expect("a draw through a write mask");
        assert_eq!(
            ctx.gpu_measured_stencil_write_masks(format),
            Some((true, named.stencil_write_mask_per_face)),
            "the pass's format, measured"
        );
        for other in stencil_formats(&ctx) {
            if other != format {
                assert_eq!(ctx.gpu_measured_stencil_write_masks(other), None);
            }
        }
        assert_eq!(
            ctx.gpu_kept_count(),
            1,
            "what the recording used was released under it, or the probe left something"
        );
        assert!(
            matches!(ctx.gpu_begin(), Err(Error::Unsupported(_))),
            "the recording is no longer the one open"
        );
        // Measured once: the next such draw draws nothing first.
        let views = ctx.gpu_views_and_framebuffers_made();
        stencil_draw(
            &mut ctx,
            &mut encoder,
            &made.program,
            &left,
            Some((4, 4)),
            0,
        )
        .expect("the same draw again");
        assert_eq!(ctx.gpu_views_and_framebuffers_made(), views);
        stencil_draw(&mut ctx, &mut encoder, &made.program, &everywhere, None, 4).expect("a draw");
        ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
        ctx.gpu_submit(encoder).expect("submitted");
        assert_eq!(ctx.gpu_kept_count(), 0);

        // Of the 5 written through 4, 4 is there: red where it was marked.
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        assert_eq!(texel(&pixels, SIZE, 3, 8), bytes_of(RED));
        assert_eq!(texel(&pixels, SIZE, 12, 8), bytes_of(BLUE));

        ctx.gpu_retire(earlier).expect("retired");
        for buffer in [left, everywhere] {
            ctx.gpu_destroy_buffer(buffer);
        }
        for texture in [color, depth, other] {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
    }
}

/// A fault the probe finds is a draw refused, on a device nobody named: the
/// probe is made to draw as if this device had each of the two known, and
/// then the draws that fault would get wrong are refused and the limits say
/// why, and the draws it would get right are not.
#[test]
fn a_stencil_fault_the_probe_finds_refuses_the_draws_it_would_get_wrong() {
    for mut ctx in contexts() {
        let named = ctx.gpu_limits();
        if !named.stencil_write_mask || !named.stencil_write_mask_per_face {
            eprintln!("skipping: this device is named for a stencil write mask fault");
            continue;
        }
        let made = flat(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let depth = depth_target(&mut ctx, SIZE, SIZE, 1);
        let format = depth_format(&ctx);
        let vertices = buffer_of(&mut ctx, &full(0.5, RED));

        // What is refused, of a whole mask, a partial one for both faces,
        // and one for each face, with the limits afterwards.
        let refused =
            |ctx: &mut Validated, every_bit: bool, front_for_both: bool, nothing: bool| {
                ctx.gpu_probe_stencil_as_if(every_bit, front_for_both, nothing);
                let mut encoder = ctx.gpu_begin().unwrap();
                ctx.gpu_begin_pass(
                    &mut encoder,
                    &PassTarget {
                        colors: vec![ColorAttachment::cleared(&color, BLUE)],
                        depth_stencil: Some(DepthStencilAttachment::transient(&depth)),
                    },
                )
                .expect("a pass");
                let answers = [(!0, !0), (4, 4), (4, 1)].map(|masks| {
                    match stencil_draw(ctx, &mut encoder, &made.program, &vertices, Some(masks), 0)
                    {
                        Ok(()) => false,
                        Err(Error::Unsupported(_)) => true,
                        Err(e) => panic!("a draw failed otherwise: {e}"),
                    }
                });
                ctx.gpu_end_pass(&mut encoder).expect("the pass ended");
                ctx.gpu_submit(encoder).expect("submitted");
                let limits = ctx.gpu_limits();
                (
                    answers,
                    ctx.gpu_measured_stencil_write_masks(format),
                    (
                        limits.stencil_write_mask,
                        limits.stencil_write_mask_per_face,
                    ),
                )
            };

        assert_eq!(
            refused(&mut ctx, true, false, false),
            ([false, true, true], Some((false, true)), (false, true)),
            "as if every bit were written"
        );
        assert_eq!(
            refused(&mut ctx, false, true, false),
            ([false, false, true], Some((true, false)), (true, false)),
            "as if both faces wrote through the front's mask"
        );
        assert_eq!(
            refused(&mut ctx, false, false, true),
            ([false, true, true], Some((false, false)), (false, false)),
            "as if the probe could not see what it drew: taken as both faults"
        );
        assert_eq!(
            refused(&mut ctx, false, false, false),
            ([false, false, false], Some((true, true)), (true, true)),
            "as the device is"
        );

        ctx.gpu_destroy_buffer(vertices);
        for texture in [color, depth] {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
        assert_eq!(ctx.gpu_kept_count(), 0);
    }
}

/// A lost context measures nothing and says so.
#[test]
fn a_lost_context_does_not_measure_stencil_write_masks() {
    for mut ctx in contexts() {
        ctx.mark_lost();
        assert!(matches!(
            ctx.gpu_measure_stencil_write_masks(),
            Err(Error::DeviceLost)
        ));
        for format in stencil_formats(&ctx) {
            assert_eq!(ctx.gpu_measured_stencil_write_masks(format), None);
        }
    }
}

/// A recording dropped, and not yet given up by the context, is not what
/// measuring sets aside and takes up again: the context records afterwards.
#[test]
fn measuring_stencil_write_masks_after_a_dropped_recording_leaves_none_open() {
    for mut ctx in contexts() {
        drop(ctx.gpu_begin().expect("an encoder"));
        ctx.gpu_measure_stencil_write_masks().expect("measured");
        let encoder = ctx.gpu_begin().expect("a recording after measuring");
        ctx.gpu_discard(encoder);
        assert_eq!(ctx.gpu_kept_count(), 0);
    }
}

fn sets_made(ctx: &Validated) -> u64 {
    ctx.gpu_descriptor_sets_and_pools_made().0
}

fn pools_made(ctx: &Validated) -> u64 {
    ctx.gpu_descriptor_sets_and_pools_made().1
}

/// A full-target quad of [`textured`] reading the block at `offset` and
/// `texture` through `sampler`.
#[allow(clippy::too_many_arguments)]
fn draw_block(
    ctx: &mut Validated,
    encoder: &mut emblema_hal_vulkan::gpu::Encoder,
    made: &Made,
    vertices: &Buffer,
    uniforms: &Buffer,
    (offset, length): (u64, u64),
    texture: &Texture,
    sampler: SamplerDescriptor,
) {
    ctx.gpu_draw(
        encoder,
        &Draw {
            program: &made.program,
            state: &DrawState::default(),
            vertex_buffers: &[VertexBufferBinding {
                binding: 0,
                buffer: vertices,
                offset: 0,
            }],
            indices: None,
            uniforms: &[UniformBinding {
                binding: 0,
                buffer: uniforms,
                offset,
                length,
            }],
            textures: &[TextureBinding {
                binding: 1,
                texture,
                sampler,
            }],
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            first: 0,
            count: 6,
            instance_count: 1,
        },
    )
    .expect("a draw");
}

/// Draws of one recording that read the same buffers and textures through
/// the same program share a descriptor set, wherever in the buffer each
/// reads, and each reads its own block. Another texture, another sampler
/// or another buffer is another set, and so is another recording.
#[test]
fn draws_that_bind_the_same_share_a_set_and_read_their_own_blocks() {
    for shared in [true, false] {
        draws_read_their_own_blocks(shared);
    }
}

/// With `shared` false, as on a device that binds too few uniform buffers
/// by offset: a set for each range, and the same pixels.
fn draws_read_their_own_blocks(shared: bool) {
    for mut ctx in contexts() {
        if !shared {
            ctx.gpu_withhold_dynamic_uniforms();
        }
        let made = textured(&mut ctx);
        // The same shaders as another program: another layout's sets.
        let twin = textured(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let white = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                1,
                1,
            ))
            .expect("on a working device");
        ctx.gpu_write_texture(&white, 0, 0, &[255; 4])
            .expect("on a working device");
        let gray = ctx
            .gpu_create_texture(&TextureDescriptor::sampled(
                PixelFormat::R8G8B8A8Unorm,
                1,
                1,
            ))
            .expect("on a working device");
        ctx.gpu_write_texture(&gray, 0, 0, &[128, 128, 128, 255])
            .expect("on a working device");
        // Two triangles, not indexed.
        let quad: Vec<f32> = vec![
            -1.0, -1.0, 0.0, 0.0, 1.0, -1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, //
            -1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 0.0, 1.0,
        ];
        let vertices = buffer_of(&mut ctx, &floats(&quad));

        // Sixteen blocks, each a column of the target and a color of its
        // own, as far apart as the device makes uniform ranges start.
        let alignment =
            u64::from(ctx.capabilities().gpu.min_uniform_buffer_offset_alignment).max(1);
        let slot = 32u64.div_ceil(alignment) * alignment;
        let shade = |i: u32| (i * 16 + 8) as f32 / 255.0;
        let mut blocks = vec![0u8; (slot * 16) as usize];
        for i in 0..16u32 {
            let at = (u64::from(i) * slot) as usize;
            blocks[at..at + 32].copy_from_slice(&info(
                [shade(i), 1.0 - shade(i), 1.0, 1.0],
                [-1.0 + (i as f32 + 0.5) / 8.0, 0.0],
                [1.0 / 16.0, 1.0],
            ));
        }
        let uniforms = buffer_of(&mut ctx, &blocks);
        let other = buffer_of(&mut ctx, &blocks);
        let nearest = SamplerDescriptor::default();
        let mut repeating = SamplerDescriptor::default();
        repeating.width_address_mode = SamplerAddressMode::Repeat;

        let before = sets_made(&ctx);
        let mut encoder = ctx.gpu_begin().expect("on a working device");
        let pass = PassTarget {
            colors: vec![ColorAttachment::cleared(&color, BLUE)],
            depth_stencil: None,
        };
        ctx.gpu_begin_pass(&mut encoder, &pass)
            .expect("on a working device");
        // Back to front, so that the order of the blocks is not the order
        // of the draws.
        for i in (0..16u64).rev() {
            draw_block(
                &mut ctx,
                &mut encoder,
                &made,
                &vertices,
                &uniforms,
                (i * slot, 32),
                &white,
                nearest,
            );
        }
        assert_eq!(
            sets_made(&ctx) - before,
            if shared { 1 } else { 16 },
            "sixteen draws of one buffer and one texture"
        );
        let shared_before = sets_made(&ctx);
        // What is not the same: a texture, a sampler, a buffer, a length, a
        // program. And then the first again, which is still kept.
        let block = (0, 32);
        draw_block(
            &mut ctx,
            &mut encoder,
            &made,
            &vertices,
            &uniforms,
            block,
            &gray,
            nearest,
        );
        draw_block(
            &mut ctx,
            &mut encoder,
            &made,
            &vertices,
            &uniforms,
            block,
            &gray,
            repeating,
        );
        draw_block(
            &mut ctx,
            &mut encoder,
            &made,
            &vertices,
            &other,
            block,
            &gray,
            nearest,
        );
        draw_block(
            &mut ctx,
            &mut encoder,
            &made,
            &vertices,
            &other,
            (0, 48),
            &gray,
            nearest,
        );
        draw_block(
            &mut ctx,
            &mut encoder,
            &twin,
            &vertices,
            &other,
            block,
            &gray,
            nearest,
        );
        assert_eq!(sets_made(&ctx) - shared_before, 5);
        draw_block(
            &mut ctx,
            &mut encoder,
            &made,
            &vertices,
            &uniforms,
            block,
            &white,
            nearest,
        );
        draw_block(
            &mut ctx,
            &mut encoder,
            &made,
            &vertices,
            &other,
            block,
            &gray,
            nearest,
        );
        assert_eq!(sets_made(&ctx) - shared_before, 5, "kept for the recording");
        ctx.gpu_end_pass(&mut encoder).expect("on a working device");
        ctx.gpu_submit(encoder).expect("on a working device");

        let pixels = ctx
            .gpu_read_texture(&color, 0, 0)
            .expect("on a working device");
        for i in 1..16u32 {
            let want = [(i * 16 + 8) as u8, 255 - (i * 16 + 8) as u8, 255, 255];
            for y in [0, 9, 15] {
                assert!(
                    close(texel(&pixels, SIZE, i, y), want, 1),
                    "column {i}: {:?}, not {want:?}",
                    texel(&pixels, SIZE, i, y)
                );
            }
        }
        // The first column was drawn over last through the gray texture.
        assert!(close(texel(&pixels, SIZE, 0, 4), [4, 124, 128, 255], 1));

        // A set is a recording's: the next one makes its own, from the
        // pool the first has given back.
        let before = sets_made(&ctx);
        let pools = pools_made(&ctx);
        assert_eq!(pools, 1, "one pool so far");
        for _ in 0..3 {
            let mut encoder = ctx.gpu_begin().expect("on a working device");
            ctx.gpu_begin_pass(&mut encoder, &pass)
                .expect("on a working device");
            draw_block(
                &mut ctx,
                &mut encoder,
                &made,
                &vertices,
                &uniforms,
                (slot * 5, 32),
                &gray,
                nearest,
            );
            ctx.gpu_end_pass(&mut encoder).expect("on a working device");
            ctx.gpu_submit(encoder).expect("on a working device");
        }
        assert_eq!(sets_made(&ctx) - before, 3);
        assert_eq!(pools_made(&ctx), pools, "the first recording's, given back");
        let pixels = ctx
            .gpu_read_texture(&color, 0, 0)
            .expect("on a working device");
        assert!(close(texel(&pixels, SIZE, 5, 4), [44, 84, 128, 255], 1));

        for buffer in [vertices, uniforms, other] {
            ctx.gpu_destroy_buffer(buffer);
        }
        for texture in [white, gray, color] {
            ctx.gpu_destroy_texture(texture);
        }
        made.destroy(&mut ctx);
        twin.destroy(&mut ctx);
    }
}

/// More sets in one recording than a pool holds, recording after recording:
/// pools follow one another, are given back, and serve again.
#[test]
fn a_recording_of_more_sets_than_a_pool_holds_draws_them_all() {
    for mut ctx in contexts() {
        let made = textured(&mut ctx);
        let color = target(&mut ctx, SIZE, SIZE);
        let quad: Vec<f32> = vec![
            -1.0, -1.0, 0.0, 0.0, 1.0, -1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, //
            -1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 0.0, 1.0,
        ];
        let vertices = buffer_of(&mut ctx, &floats(&quad));
        // 150 textures, each a set: three pools of 64. Each is one texel
        // whose red and green say which it is.
        let textures: Vec<Texture> = (0..150u32)
            .map(|i| {
                let texture = ctx
                    .gpu_create_texture(&TextureDescriptor::sampled(
                        PixelFormat::R8G8B8A8Unorm,
                        1,
                        1,
                    ))
                    .unwrap();
                ctx.gpu_write_texture(&texture, 0, 0, &[i as u8, 255 - i as u8, 0, 255])
                    .unwrap();
                texture
            })
            .collect();
        // One block: the whole of one pixel's column, moved by the viewport.
        let uniforms = buffer_of(&mut ctx, &info([1.0; 4], [0.0, 0.0], [1.0, 1.0]));
        let pass = PassTarget {
            colors: vec![ColorAttachment::cleared(&color, BLUE)],
            depth_stencil: None,
        };
        for round in 0..3u32 {
            let before = sets_made(&ctx);
            let mut encoder = ctx.gpu_begin().unwrap();
            ctx.gpu_begin_pass(&mut encoder, &pass).unwrap();
            for (i, texture) in textures.iter().enumerate() {
                let i = i as u32;
                ctx.gpu_draw(
                    &mut encoder,
                    &Draw {
                        program: &made.program,
                        state: &DrawState::default(),
                        vertex_buffers: &[VertexBufferBinding {
                            binding: 0,
                            buffer: &vertices,
                            offset: 0,
                        }],
                        indices: None,
                        uniforms: &[UniformBinding {
                            binding: 0,
                            buffer: &uniforms,
                            offset: 0,
                            length: 32,
                        }],
                        textures: &[TextureBinding {
                            binding: 1,
                            texture,
                            sampler: SamplerDescriptor::default(),
                        }],
                        viewport: None,
                        // One pixel each, the last 150 of the target's 256
                        // taking turns with the round.
                        scissor: Some(Scissor {
                            x: (i + round) % SIZE,
                            y: ((i + round) / SIZE) % SIZE,
                            width: 1,
                            height: 1,
                        }),
                        stencil_reference: 0,
                        first: 0,
                        count: 6,
                        instance_count: 1,
                    },
                )
                .expect("a draw");
            }
            ctx.gpu_end_pass(&mut encoder).unwrap();
            ctx.gpu_submit(encoder).unwrap();
            assert_eq!(sets_made(&ctx) - before, 150);
            // Sixty-four sets a pool: three, made by the first recording
            // and used by the ones after.
            assert_eq!(pools_made(&ctx), 3, "round {round}");
            let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
            for i in 0..150u32 {
                let (x, y) = ((i + round) % SIZE, ((i + round) / SIZE) % SIZE);
                assert_eq!(
                    texel(&pixels, SIZE, x, y),
                    [i as u8, 255 - i as u8, 0, 255],
                    "round {round}, texture {i}"
                );
            }
        }
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_buffer(uniforms);
        for texture in textures {
            ctx.gpu_destroy_texture(texture);
        }
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}

/// Two uniform blocks, each at an offset of its own and listed by the draw
/// in the other order than their bindings: each is read where the draw said.
#[test]
fn each_of_two_uniform_blocks_is_read_at_its_own_offset() {
    for mut ctx in contexts() {
        let made = make(
            &mut ctx,
            include_bytes!("gpu_shaders/blocks.vert.spv"),
            include_bytes!("gpu_shaders/blocks.frag.spv"),
            textured_layout(),
            vec![
                Binding {
                    binding: 0,
                    kind: BindingKind::UniformBuffer,
                    vertex: false,
                    fragment: true,
                },
                Binding {
                    binding: 2,
                    kind: BindingKind::UniformBuffer,
                    vertex: true,
                    fragment: false,
                },
            ],
        );
        let color = target(&mut ctx, SIZE, SIZE);
        let quad: Vec<f32> = vec![
            -1.0, -1.0, 0.0, 0.0, 1.0, -1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, //
            -1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 0.0, 1.0,
        ];
        let vertices = buffer_of(&mut ctx, &floats(&quad));
        let alignment =
            u64::from(ctx.capabilities().gpu.min_uniform_buffer_offset_alignment).max(1);
        let slot = 16u64.div_ceil(alignment) * alignment;
        // One buffer of both kinds of block: four colors, then four places,
        // a quarter of the target each. Read as the other kind, a color is
        // no place and a place no color.
        let colors = [
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [0.0, 1.0, 1.0, 1.0f32],
        ];
        let places = [[-0.5, -0.5], [0.5, -0.5], [-0.5, 0.5], [0.5, 0.5f32]];
        let mut blocks = vec![0u8; (slot * 8) as usize];
        for i in 0..4 {
            let at = (i as u64 * slot) as usize;
            blocks[at..at + 16].copy_from_slice(&floats(&colors[i]));
            let at = ((4 + i as u64) * slot) as usize;
            blocks[at..at + 16].copy_from_slice(&floats(&[places[i][0], places[i][1], 0.5, 0.5]));
        }
        let uniforms = buffer_of(&mut ctx, &blocks);

        let before = sets_made(&ctx);
        let mut encoder = ctx.gpu_begin().unwrap();
        ctx.gpu_begin_pass(
            &mut encoder,
            &PassTarget {
                colors: vec![ColorAttachment::cleared(&color, BLUE)],
                depth_stencil: None,
            },
        )
        .unwrap();
        // Color i at place 3 - i.
        for i in 0..4u64 {
            let place = UniformBinding {
                binding: 2,
                buffer: &uniforms,
                offset: (4 + 3 - i) * slot,
                length: 16,
            };
            let tint = UniformBinding {
                binding: 0,
                buffer: &uniforms,
                offset: i * slot,
                length: 16,
            };
            // In both orders, which bind the same.
            let listed = if i % 2 == 0 {
                [place, tint]
            } else {
                [tint, place]
            };
            ctx.gpu_draw(
                &mut encoder,
                &Draw {
                    program: &made.program,
                    state: &DrawState::default(),
                    vertex_buffers: &[VertexBufferBinding {
                        binding: 0,
                        buffer: &vertices,
                        offset: 0,
                    }],
                    indices: None,
                    uniforms: &listed,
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
        }
        ctx.gpu_end_pass(&mut encoder).unwrap();
        ctx.gpu_submit(encoder).unwrap();
        // One for each order the draws listed them in.
        assert_eq!(sets_made(&ctx) - before, 2);
        let pixels = ctx.gpu_read_texture(&color, 0, 0).unwrap();
        for (i, want) in [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [255, 255, 0, 255],
            [0, 255, 255, 255u8],
        ]
        .into_iter()
        .enumerate()
        {
            let place = 3 - i as u32;
            let (x, y) = (4 + 8 * (place % 2), 4 + 8 * (place / 2));
            assert_eq!(texel(&pixels, SIZE, x, y), want, "color {i}");
        }
        ctx.gpu_destroy_buffer(vertices);
        ctx.gpu_destroy_buffer(uniforms);
        ctx.gpu_destroy_texture(color);
        made.destroy(&mut ctx);
    }
}
