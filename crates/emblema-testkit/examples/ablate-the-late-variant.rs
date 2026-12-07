//! #422's case taken apart: a scene that differs from itself on `radeonsi`.
//!
//! `a_generated_scene_survives_other_frames` found a subject that renders
//! one level differently on GLES after one other frame. This is the shrunk
//! case as the generator left it, with each part removable on its own, the
//! subject's draw and the other frame swept through the eleven advanced
//! modes, the subject with nothing between its two renders (the `alone`
//! variants), and three other scenes that do the same (the `also-` ones).
//!
//! ```text
//! cargo run -p emblema-testkit --example ablate-the-late-variant
//! cargo run -p emblema-testkit --example ablate-the-late-variant -- as-found
//! WAIT_MS=60 cargo run -p emblema-testkit --example ablate-the-late-variant
//! ```
//!
//! Each variant has a context of its own and renders the case three times
//! in it, printing `worst levels/pixels that differ` for each. With the
//! wait only the first of the three differs: by the second, both renders
//! come after the change. With no wait a later one can, where the first was
//! quick. `docs/on-a-board.md` counts runs of this program in which the
//! first differs.
//!
//! **What it shows is that time does it, and nothing else in particular.**
//! `WAIT_MS` waits before the subject's second render. With no wait, the
//! `others-` variants read zero wherever the other frame is quick, which
//! reads like a list of ingredients and is not one: at `WAIT_MS=60` every
//! one of them differs, and so does the subject alone. The driver draws the
//! subject one way at first and another a few milliseconds on, and the
//! other frame was the few milliseconds.
//!
//! **A zero from a variant of the subject does not name an ingredient
//! either.** The difference is rounding at a few pixels, so changing
//! any value can clear it: the subject reads zero without its layer, and
//! `also-no-layer` has none; zero with its draw blending `Multiply`, and
//! `also-no-layer` blends nothing else; zero with `Difference`, which is
//! all `also-difference` has. That is why the test this serves predicts
//! nothing from a scene and looks at a difference when there is one.
//!
//! `MAP=1` prints each pixel that differs with both renders' values, and
//! `AT=x,y;x,y` prints the pixels named from both.

// A probe is a program, and it reports by printing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use emblema_hal::{BlendMode, Hal};
use emblema_hal_gles::{DisplayTarget, GlesHal, Validated as GlesValidated};
use emblema_testkit::scene::Fill;
use emblema_testkit::{render_scene, Item, LayerSpec, Node, Scene, Shape, Transform};

/// The side of every frame, as the generator makes them.
const SIDE: usize = 128;

/// What a variant leaves in.
#[derive(Clone, Copy)]
struct V {
    /// Samples on the subject.
    s_samples: u32,
    /// The subject's layer, which holds one rectangle and has no blur.
    s_layer: bool,
    /// What that layer composites with: `Difference` as found.
    s_layer_blend: BlendMode,
    /// The mask blur on the subject's own draw.
    s_mask_blur: bool,
    /// What that draw blends with: `Overlay` as found.
    s_draw_blend: BlendMode,
    /// Samples on the other frame.
    o_samples: u32,
    /// What the other frame's draw blends with: `Multiply` as found.
    o_draw_blend: BlendMode,
    /// The other frame's layer.
    o_layer: bool,
    /// What that layer composites with: `Multiply` as found.
    o_layer_blend: BlendMode,
    /// The other frame as one ordinary rectangle and nothing else.
    o_plain: bool,
}

/// The case as proptest shrank it.
const F: V = V {
    s_samples: 1,
    s_layer: true,
    s_layer_blend: BlendMode::Difference,
    s_mask_blur: true,
    s_draw_blend: BlendMode::Overlay,
    o_samples: 4,
    o_draw_blend: BlendMode::Multiply,
    o_layer: true,
    o_layer_blend: BlendMode::Multiply,
    o_plain: false,
};
fn rect(min: [f32; 2], max: [f32; 2], c: [f32; 4]) -> Item {
    Item::filled(Shape::Rect { min, max }, Fill::Solid(c))
}
fn layer(spec: LayerSpec, children: Vec<Node>) -> Node {
    Node::Layer {
        layer: Box::new(spec),
        bounds: None,
        transform: Transform::default(),
        children,
    }
}
fn subject(v: V) -> Scene {
    let mut items = Vec::new();
    if v.s_layer {
        items.push(layer(
            LayerSpec::opacity(0.740_460_3).with_blend(v.s_layer_blend),
            vec![Node::Draw(Box::new(rect(
                [2.0, 37.0],
                [39.0, 80.0],
                [0.0, 0.0, 0.578_145_15, 0.749_359_13],
            )))],
        ));
    }
    let mut d =
        rect([8.0, 2.0], [39.0, 56.0], [0.0, 0.0, 0.034_429_677, 1.0]).with_blend(v.s_draw_blend);
    if v.s_mask_blur {
        d = d.with_mask_blur(5.810_851_6);
    }
    items.push(Node::Draw(Box::new(d)));
    Scene::tree("subject", items).with_samples(v.s_samples)
}
fn others(v: V) -> Vec<Scene> {
    if v.o_plain {
        return vec![Scene::tree(
            "other",
            vec![Node::Draw(Box::new(rect(
                [2.0, 2.0],
                [18.0, 18.0],
                [0.0, 0.0, 0.0, 1.0],
            )))],
        )
        .with_samples(v.o_samples)];
    }
    let mut items = vec![Node::Draw(Box::new(
        rect([2.0, 2.0], [18.0, 18.0], [0.0, 0.0, 0.0, 1.0]).with_blend(v.o_draw_blend),
    ))];
    if v.o_layer {
        items.push(layer(
            LayerSpec::opacity(0.3).with_blend(v.o_layer_blend),
            vec![Node::Draw(Box::new(rect(
                [2.0, 2.0],
                [18.0, 18.0],
                [0.0, 0.0, 0.0, 1.0],
            )))],
        ));
    }
    vec![Scene::tree("other", items).with_samples(v.o_samples)]
}
/// The subject, the other frame, the subject again: the worst difference
/// between the two, and how many pixels differ.
fn repeat(
    ctx: &mut <GlesHal as Hal>::Context,
    subject: &Scene,
    others: &[Scene],
) -> Option<(i32, usize)> {
    let first = render_scene::<GlesHal>(ctx, subject).ok()?;
    for other in others {
        let _ = render_scene::<GlesHal>(ctx, other);
    }
    std::thread::sleep(std::time::Duration::from_millis(wait_ms()));
    let again = render_scene::<GlesHal>(ctx, subject).ok()?;
    if std::env::var_os("MAP").is_some() {
        for (i, (x, y)) in first
            .pixels
            .chunks(4)
            .zip(again.pixels.chunks(4))
            .enumerate()
        {
            if x != y {
                println!(
                    "    differs at ({}, {}): first {x:?} again {y:?}",
                    i % SIDE,
                    i / SIDE
                );
            }
        }
    }
    if let Ok(at) = std::env::var("AT") {
        for xy in at.split(';') {
            let mut it = xy.split(',').map(|v| v.parse::<usize>().unwrap());
            let (x, y) = (it.next().unwrap(), it.next().unwrap());
            let i = (y * SIDE + x) * 4;
            println!(
                "    at ({x}, {y}): first {:?} again {:?}",
                &first.pixels[i..i + 4],
                &again.pixels[i..i + 4]
            );
        }
    }
    let d: Vec<i32> = first
        .pixels
        .iter()
        .zip(again.pixels.iter())
        .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
        .collect();
    Some((
        d.iter().copied().max().unwrap_or(0),
        d.chunks(4).filter(|p| p.iter().any(|c| *c != 0)).count(),
    ))
}
/// How long to wait before the subject's second render, from `WAIT_MS`.
fn wait_ms() -> u64 {
    std::env::var("WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// #180's subject, as `a_single_sample_scene_is_disturbed_by_multisampled_frames`
/// has it: a fill, and over it a layer with a blur compositing `Overlay`.
fn the_layer_blur_subject() -> Scene {
    let under = rect(
        [6.0, 26.0],
        [49.0, 43.0],
        [0.547_580_6, 0.339_360_3, 0.171_661_6, 1.0],
    );
    let first = rect(
        [31.0, 21.0],
        [62.0, 42.0],
        [0.822_578_67, 0.279_028_27, 0.669_239_34, 1.0],
    );
    let second = rect(
        [10.0, 23.0],
        [44.0, 64.0],
        [0.167_555_4, 0.442_319_3, 0.497_562_4, 0.772_613_64],
    )
    .with_blend(BlendMode::Overlay);
    Scene::tree(
        "subject",
        vec![
            Node::Draw(Box::new(under)),
            layer(
                LayerSpec::opacity(0.680_524_2)
                    .with_blend(BlendMode::Overlay)
                    .with_blur(3.128_923_4),
                vec![Node::Draw(Box::new(first)), Node::Draw(Box::new(second))],
            ),
        ],
    )
    .with_samples(1)
}

/// Three more scenes that differ from themselves given the wait, found by
/// reviewing the predicate that once named #422's kind: each is outside it.
fn also() -> Vec<(String, Scene, Vec<Scene>)> {
    use BlendMode::{Difference, Multiply, Overlay, Src};
    // No layer, and the only advanced blend is `Multiply`.
    let no_layer = Scene::tree(
        "subject",
        vec![
            Node::Draw(Box::new(rect(
                [39.0, 24.0],
                [67.0, 79.0],
                [0.802_855_6, 0.369_494_05, 0.141_797, 1.0],
            ))),
            Node::Draw(Box::new(
                rect(
                    [6.0, 14.0],
                    [64.0, 34.0],
                    [0.688_008_84, 0.402_411_85, 0.253_103_82, 1.0],
                )
                .with_mask_blur(5.201_339_2)
                .with_blend(Multiply),
            )),
        ],
    );
    // No layer, and the blur is on one draw and the blend on another.
    let split = Scene::tree(
        "subject",
        vec![
            Node::Draw(Box::new(
                rect(
                    [15.0, 34.0],
                    [47.0, 72.0],
                    [0.266_653_3, 0.885_177_9, 0.028_483_28, 1.0],
                )
                .with_mask_blur(5.589_071)
                .with_blend(Src),
            )),
            Node::Draw(Box::new(
                rect(
                    [14.0, 13.0],
                    [41.0, 67.0],
                    [0.992_002_8, 0.180_445_8, 0.712_079_64, 0.658_072_65],
                )
                .with_blend(Overlay),
            )),
        ],
    );
    // A layer and a mask blur, and the only advanced blend is `Difference`.
    let difference = Scene::tree(
        "subject",
        vec![layer(
            LayerSpec::opacity(0.3),
            vec![
                Node::Draw(Box::new(
                    rect([25.0, 2.0], [41.0, 18.0], [0.0, 0.861_690_8, 0.0, 1.0])
                        .with_mask_blur(2.038_313_6),
                )),
                Node::Draw(Box::new(
                    rect(
                        [2.0, 2.0],
                        [25.0, 18.0],
                        [0.0, 0.343_314_77, 0.0, 0.367_672_35],
                    )
                    .with_blend(Difference),
                )),
            ],
        )],
    );
    vec![
        ("also-no-layer".into(), no_layer.with_samples(1), Vec::new()),
        ("also-split".into(), split.with_samples(1), Vec::new()),
        (
            "also-difference".into(),
            difference.with_samples(1),
            Vec::new(),
        ),
    ]
}

fn main() {
    use BlendMode::*;
    let mut vs: Vec<(String, V)> = vec![
        ("as-found".into(), F),
        ("subject-4-samples".into(), V { s_samples: 4, ..F }),
        (
            "subject-no-layer".into(),
            V {
                s_layer: false,
                ..F
            },
        ),
        (
            "subject-layer-srcover".into(),
            V {
                s_layer_blend: SrcOver,
                ..F
            },
        ),
        (
            "subject-no-mask-blur".into(),
            V {
                s_mask_blur: false,
                ..F
            },
        ),
        (
            "subject-draw-srcover".into(),
            V {
                s_draw_blend: SrcOver,
                ..F
            },
        ),
        (
            "subject-no-layer-no-blur".into(),
            V {
                s_layer: false,
                s_mask_blur: false,
                ..F
            },
        ),
        ("others-1-sample".into(), V { o_samples: 1, ..F }),
        ("others-plain-4".into(), V { o_plain: true, ..F }),
        (
            "others-plain-1".into(),
            V {
                o_plain: true,
                o_samples: 1,
                ..F
            },
        ),
        (
            "others-no-layer".into(),
            V {
                o_layer: false,
                ..F
            },
        ),
        (
            "others-draw-srcover".into(),
            V {
                o_draw_blend: SrcOver,
                ..F
            },
        ),
        (
            "others-layer-srcover".into(),
            V {
                o_layer_blend: SrcOver,
                ..F
            },
        ),
        (
            "others-no-advanced".into(),
            V {
                o_draw_blend: SrcOver,
                o_layer_blend: SrcOver,
                ..F
            },
        ),
    ];
    for m in [
        Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight, SoftLight,
        Difference, Exclusion,
    ] {
        vs.push((
            format!("subject-draw-{m:?}"),
            V {
                s_draw_blend: m,
                ..F
            },
        ));
    }
    for m in [
        Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight, SoftLight,
        Difference, Exclusion,
    ] {
        vs.push((
            format!("others-both-{m:?}"),
            V {
                o_draw_blend: m,
                o_layer_blend: m,
                ..F
            },
        ));
    }
    let only = std::env::args().nth(1);
    let mut cases: Vec<(String, Scene, Vec<Scene>)> = vs
        .into_iter()
        .map(|(name, v)| (name, subject(v), others(v)))
        .collect();
    // With nothing between the two renders: what the subject does alone,
    // which is what `WAIT_MS` is for.
    cases.push(("alone".into(), subject(F), Vec::new()));
    cases.push((
        "alone-no-layer".into(),
        subject(V {
            s_layer: false,
            ..F
        }),
        Vec::new(),
    ));
    cases.push((
        "alone-no-mask-blur".into(),
        subject(V {
            s_mask_blur: false,
            ..F
        }),
        Vec::new(),
    ));
    for m in [SrcOver, Multiply, Difference, HardLight] {
        cases.push((
            format!("alone-draw-{m:?}"),
            subject(V {
                s_draw_blend: m,
                ..F
            }),
            Vec::new(),
        ));
    }
    cases.push((
        "alone-4-samples".into(),
        subject(V { s_samples: 4, ..F }),
        Vec::new(),
    ));
    cases.push((
        "layer-blur-subject-alone".into(),
        the_layer_blur_subject(),
        Vec::new(),
    ));
    cases.extend(also());
    for (name, subject, others) in cases {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let Ok(mut gles) = GlesValidated::new(DisplayTarget::Surfaceless) else {
            println!("no GLES");
            return;
        };
        let runs: Vec<String> = (0..3)
            .map(|_| match repeat(&mut gles, &subject, &others) {
                Some((w, n)) => format!("{w}/{n}px"),
                None => "declined".into(),
            })
            .collect();
        println!("{name:<28} {}", runs.join("  "));
    }
}
