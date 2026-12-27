//! What the WGSL sources say about themselves, before naga sees them.
//!
//! Distinct from the snapshots beside this, which pin what naga *produced*.
//! This asks a question about the input, and it exists because the one thing
//! that would have answered it does not: naga emits an uncalled function into
//! the GLSL rather than dropping it, so a helper nothing calls is code every
//! GLES driver compiles for the life of the program.

// Reached from a helper rather than from a test body, so clippy's test-code
// exemption does not see it.
#![allow(clippy::panic)]

include!(concat!(env!("OUT_DIR"), "/sources.rs"));

/// Every WGSL source, by file name.
///
/// From the build rather than from the directory, and the reason is a board: a
/// test binary is cross-built and copied to a device with no source tree, where
/// `CARGO_MANIFEST_DIR` names a path on the machine that compiled it. `build.rs`
/// walks the directory once for both jobs, so a shader added to it is covered
/// here without being added anywhere.
fn sources() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = SHADER_SOURCES
        .iter()
        .map(|(name, text)| ((*name).to_string(), (*text).to_string()))
        .collect();
    assert!(!out.is_empty(), "the build emitted no shader sources");
    out.sort();
    out
}

/// Comments name functions, so they have to go before anything is counted.
///
/// This file's own convention makes that necessary rather than tidy: a
/// function's doc comment usually names the function under it, and half the
/// prose in `solid.wgsl` names one function while explaining another.
fn without_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every function is called, or is a stage the pipeline enters at.
///
/// A shader is not a program with a linker that drops what nothing reaches.
/// Measured here: `outline_if_asked` in `solid.wgsl` was written with no
/// caller and stayed that way from the commit that added it, and naga put it
/// in the GLSL every time -- two hundred and seven bytes of source and
/// seventy-eight words of SPIR-V that every driver parsed and no fragment ever
/// ran. `docs/on-a-board.md` records that this shader's cost is a step
/// function of its size, which is what makes that worth a test rather than a
/// tidy-up.
///
/// A chain of dead functions is caught one link at a time: a helper called
/// only from an uncalled function still reads as called here. That is the
/// direction to be wrong in -- removing the root makes the next run name the
/// next one -- and it is the whole of what this does not catch.
#[test]
fn every_function_in_a_shader_is_either_called_or_a_stage() {
    let mut dead = Vec::new();
    for (name, source) in sources() {
        let body = without_comments(&source);
        for (index, line) in body.lines().enumerate() {
            let Some(rest) = line.strip_prefix("fn ") else {
                continue;
            };
            let Some(function) = rest.split('(').next() else {
                continue;
            };
            // A stage is entered by the pipeline rather than called, and is
            // marked as one on the line above.
            let entry = index
                .checked_sub(1)
                .and_then(|previous| body.lines().nth(previous))
                .is_some_and(|previous| {
                    previous.contains("@vertex") || previous.contains("@fragment")
                });
            if entry {
                continue;
            }
            let calls = body.matches(&format!("{function}(")).count() - 1;
            if calls == 0 {
                dead.push(format!("{name}: {function}"));
            }
        }
    }
    assert!(
        dead.is_empty(),
        "these shader functions are never called, and naga emits them anyway:\n  {}",
        dead.join("\n  ")
    );
}

/// Every material kind the renderer can ask for is one the shader answers, and
/// the other way round.
///
/// Two lists that have to agree and nothing making them: `Material::kind` in
/// `emblema-hal` names fourteen codes, and `shade` in `solid.wgsl` decides
/// what to do with a number. A code with no arm draws whatever the fall-through
/// leaves, which is a wrong picture rather than an error. An arm with no code
/// is a branch no fragment reaches, which the test above would not catch --
/// dead code inside a live function rather than a function nothing calls.
///
/// The dispatch is read for the numbers it tests against rather than for its
/// shape, because it has two shapes and has had three. A `switch` names its
/// arms as `case 4:`; the gradients ahead of it are an `if` chain comparing
/// against half-integers, because they share a tail the switch cannot; and the
/// solid case is a bare early return. What is common to all of them is that the
/// number appears, so that is what is looked for.
#[test]
fn the_shader_answers_for_every_material_kind_and_no_others() {
    use emblema_hal::material::kind;

    // Written out rather than derived, because there is nothing to derive
    // from: these are `pub const f32` in a module, and a module is not
    // enumerable. The count is asserted below so that a constant added there
    // and not here is caught rather than silently uncovered.
    let named: [(&str, f32); 15] = [
        ("SOLID", kind::SOLID),
        ("LINEAR", kind::LINEAR),
        ("RADIAL", kind::RADIAL),
        ("SWEEP", kind::SWEEP),
        ("IMAGE", kind::IMAGE),
        ("GLYPH", kind::GLYPH),
        ("BLUR", kind::BLUR),
        ("ROUNDED_RECT", kind::ROUNDED_RECT),
        ("ELLIPSE", kind::ELLIPSE),
        ("CONICAL", kind::CONICAL),
        ("MESH", kind::MESH),
        ("MORPHOLOGY", kind::MORPHOLOGY),
        ("ROUNDED_RECT_BLUR", kind::ROUNDED_RECT_BLUR),
        ("POINT_FIELD", kind::POINT_FIELD),
        ("SHADOW_MESH", kind::SHADOW_MESH),
    ];

    let solid = sources()
        .into_iter()
        .find(|(name, _)| name == "solid.wgsl")
        .expect("solid.wgsl");
    let body = without_comments(&solid.1);
    let dispatch = body
        .split_once("fn shade(")
        .expect("solid.wgsl has a `shade`")
        .1;

    // A kind is answered if the dispatch tests against it: as `case 7:` in the
    // switch, or as the half-integers either side of it in the chain before.
    let answered = |code: f32| {
        let n = code as i32;
        dispatch.contains(&format!("case {n}:"))
            || (dispatch.contains(&format!("kind > {}.5", n - 1))
                && dispatch.contains(&format!("kind < {n}.5")))
            || (n == 0 && dispatch.contains("kind < 0.5"))
    };

    let unanswered: Vec<&str> = named
        .iter()
        .filter(|(_, code)| !answered(*code))
        .map(|(name, _)| *name)
        .collect();
    assert!(
        unanswered.is_empty(),
        "the shader has no arm for {unanswered:?}, so a draw asking for one \
         gets whatever the fall-through leaves"
    );

    // And the other way: every `case` in the switch is a code something can
    // ask for. The chain before it is not read for this, since its bounds are
    // a range rather than a value and a spurious one would have to be written
    // deliberately.
    let mut orphans = Vec::new();
    for (index, _) in dispatch.match_indices("case ") {
        let rest = &dispatch[index + "case ".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(code) = digits.parse::<i32>() else {
            continue;
        };
        if !named.iter().any(|(_, c)| *c as i32 == code) {
            orphans.push(code);
        }
    }
    assert!(
        orphans.is_empty(),
        "the shader has arms for {orphans:?}, which no material kind names -- \
         a branch every driver compiles and no fragment reaches"
    );

    // And the list above is the whole of `kind` rather than a sample of it,
    // which is the assertion that keeps the two before it honest. Read from the
    // module's own source, because a list checked against itself cannot fail:
    // the first version of this compared the highest code it had been given
    // against the length of the list it had been given, and adding a constant
    // to `emblema-hal` passed it.
    //
    // `include_str!` rather than a read, for the reason `sources` gives.
    const MATERIAL: &str = include_str!("../../emblema-hal/src/material.rs");
    let module = MATERIAL
        .split_once("pub mod kind {")
        .expect("a `kind` module")
        .1
        .split_once("\n}")
        .expect("the end of it")
        .0;
    let declared: Vec<&str> = module
        .lines()
        .filter_map(|line| line.trim().strip_prefix("pub const "))
        .filter_map(|rest| rest.split(':').next())
        .collect();
    let missing: Vec<&str> = declared
        .iter()
        .filter(|name| !named.iter().any(|(known, _)| known == *name))
        .copied()
        .collect();
    assert!(
        missing.is_empty(),
        "`emblema_hal::material::kind` declares {missing:?}, which the list in \
         this test does not name -- so nothing here asks whether the shader \
         answers for them"
    );
}

// A member is `name: vec4<f32>,` or `name: array<vec4<f32>, N>,`. Both are
// four floats a slot, which is the arrangement the block is built on and
// the reason it can be copied in without writing padding.
fn members(block: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for line in block.lines() {
        let line = line.trim();
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let floats = if rest.contains("array<vec4<f32>") {
            let count: usize = rest
                .rsplit(',')
                .nth(1)
                .and_then(|n| n.trim().trim_end_matches('>').trim().parse().ok())
                .unwrap_or_else(|| panic!("cannot read the length of `{line}`"));
            4 * count
        } else if rest.contains("vec4<f32>") {
            4
        } else {
            panic!("`{line}` is not a four-component slot, which this block is made of");
        };
        out.push((name.to_string(), floats));
    }
    out
}

/// The paint block, as four shaders declare it and as the renderer packs it.
///
/// This is the most consequential pair of lists in the tree and had nothing
/// holding it together. `emblema_hal::material::layout` names the float offset
/// each part of a material is written at; the `Paint` block in the WGSL names
/// what the shader reads there. A member inserted, reordered or resized on one
/// side and not the other does not fail to build and does not fail to render --
/// every draw simply reads the wrong floats, and what that looks like depends
/// on which kinds a scene happens to use.
///
/// Every source declares it, not two. A caller's fragment program replaces this
/// renderer's shader outright and reads the same uniform block, so the fixture
/// effects declare it too and say in their own comments that they are declaring
/// the same one. Nothing was checking that they still were. The exception is
/// `effect_wide.wgsl`, the one effect reading the effect block at binding 1
/// instead, which `the_wide_effect_reads_the_effect_block` holds to it.
///
/// What is compared is the members and their widths rather than the prose
/// around them, since the comments differ between the four on purpose -- the
/// renderer's block explains the arrangement and a caller's does not need to.
#[test]
fn every_shader_declares_the_paint_block_the_renderer_packs() {
    use emblema_hal::material::{layout, MATERIAL_FLOATS};

    let mut declarations: Vec<(String, Vec<(String, usize)>)> = Vec::new();
    let sources: Vec<_> = sources()
        .into_iter()
        .filter(|(name, _)| name != "effect_wide.wgsl")
        .collect();
    for (name, source) in &sources {
        let body = without_comments(source);
        let Some((_, rest)) = body.split_once("struct Paint {") else {
            continue;
        };
        let block = rest.split_once('}').expect("the end of the block").0;
        declarations.push((name.clone(), members(block)));
    }
    // Every source declares it, which is the count that matters rather than a
    // number: the renderer's own shader and every stand-in for a caller's,
    // because a program is a pipeline here only if it declares the block the
    // renderer packs.
    assert_eq!(
        declarations.len(),
        sources.len(),
        "every shader declares the paint block; these do not: {:?}",
        sources
            .iter()
            .map(|(name, _)| name.clone())
            .filter(|name| !declarations.iter().any(|(n, _)| n == name))
            .collect::<Vec<_>>()
    );

    // `solid.wgsl` is the reference rather than whichever sorted first: it is
    // the renderer's own block, and the other three are a caller's copy of it.
    let reference = &declarations
        .iter()
        .find(|(name, _)| name == "solid.wgsl")
        .expect("solid.wgsl declares the paint block")
        .1;
    for (name, other) in &declarations {
        assert_eq!(
            other, reference,
            "{name} declares the paint block differently from solid.wgsl, so a \
             draw through one reads floats the other did not write"
        );
    }

    // The offsets, cumulative from zero, against what the renderer packs to.
    // The correspondence is by hand because the two vocabularies differ -- the
    // block's `recolor` is the renderer's `FILTER` -- and it is checked for
    // completeness below rather than trusted.
    let expected: [(&str, &str, usize); 8] = [
        ("stops", "STOPS", layout::STOPS),
        ("offsets", "OFFSETS", layout::OFFSETS),
        ("geometry", "GEOMETRY", layout::GEOMETRY),
        ("to_local", "TO_LOCAL", layout::TO_LOCAL),
        ("params", "PARAMS", layout::PARAMS),
        ("recolor", "FILTER", layout::FILTER),
        ("filter_offset", "FILTER_OFFSET", layout::FILTER_OFFSET),
        ("filter_params", "FILTER_PARAMS", layout::FILTER_PARAMS),
    ];
    let mut at = 0usize;
    for (index, (member, floats)) in reference.iter().enumerate() {
        let (declared, constant, offset) = expected
            .get(index)
            .unwrap_or_else(|| panic!("the block has a member `{member}` this test does not name"));
        assert_eq!(member, declared, "member {index} of the paint block");
        assert_eq!(
            at, *offset,
            "`{member}` sits at float {at} in the shader and `layout::{constant}` \
             says {offset}"
        );
        at += floats;
    }
    assert_eq!(
        reference.len(),
        expected.len(),
        "the block declares {} members and this test names {}",
        reference.len(),
        expected.len()
    );
    assert_eq!(
        at, MATERIAL_FLOATS,
        "the block is {at} floats and `MATERIAL_FLOATS` is {MATERIAL_FLOATS}"
    );

    // And every constant in `layout` is accounted for, so one added there is
    // classified rather than quietly uncovered. `DITHER` and `OPACITY` name no
    // member of their own: each is a float inside `filter_params`, which their
    // own documentation says.
    const MATERIAL: &str = include_str!("../../emblema-hal/src/material.rs");
    let module = MATERIAL
        .split_once("pub mod layout {")
        .expect("a `layout` module")
        .1
        .split_once("\n}")
        .expect("the end of it")
        .0;
    for line in module.lines() {
        let Some(rest) = line.trim().strip_prefix("pub const ") else {
            continue;
        };
        let Some(name) = rest.split(':').next() else {
            continue;
        };
        // `DITHER` and `OPACITY` name no member of their own -- each is a
        // float inside `filter_params` -- so there is nothing here to match
        // them against. Their places are asserted where the numbers are,
        // beside the constants themselves, and at compile time: two constants
        // compared in a test is an assertion that cannot fail.
        if name == "DITHER" || name == "OPACITY" {
            continue;
        }
        // Not the paint's either: the vertex stage's view of the same buffer,
        // checked against `EffectMapping` below.
        if name == "RUNTIME_TO_LOCAL" {
            continue;
        }
        // The padding of `to_local`'s three columns, read where a draw blends
        // with what is under it and asserted to be read from there.
        if name == "DESTINATION_REGION" {
            let (_, solid) = crate::sources()
                .into_iter()
                .find(|(name, _)| name == "solid.wgsl")
                .expect("solid.wgsl");
            for (column, at) in layout::DESTINATION_REGION.into_iter().enumerate() {
                assert_eq!(at, layout::TO_LOCAL + 4 * column + 3);
            }
            for read in [
                "let corner = vec2<f32>(paint.to_local[0].w, paint.to_local[1].w);",
                "let packed_size = paint.to_local[2].w;",
            ] {
                assert!(solid.contains(read), "solid.wgsl does not say `{read}`");
            }
            continue;
        }
        // Two floats inside `stops`, the last stop's first two, which an image
        // and a mesh have no use for. The shader reads them in one place, and
        // that place is asserted to be where the constant says.
        // A blur's own use of the parameters' last float, which other kinds
        // read as something else: matched where the blur reads it.
        if name == "BLUR_PAIRS" {
            assert_eq!(layout::BLUR_PAIRS, layout::PARAMS + 3);
            let (_, solid) = crate::sources()
                .into_iter()
                .find(|(name, _)| name == "solid.wgsl")
                .expect("solid.wgsl");
            let from = solid.find("fn blur_along_axis(").expect("the blur");
            let body = &solid[from..];
            let body = &body[..body.find("\n}").expect("its end")];
            assert!(
                body.contains("paint.params.w"),
                "the blur does not read `params.w`, where `layout::BLUR_PAIRS` is"
            );
            continue;
        }
        // The four floats of the stop positions, in the shader for plain
        // images; no image has stops.
        if name == "IMAGE_BOUNDS" {
            assert_eq!(layout::IMAGE_BOUNDS, layout::OFFSETS);
            let (_, solid) = crate::sources()
                .into_iter()
                .find(|(name, _)| name == "solid.wgsl")
                .expect("solid.wgsl");
            let plain = solid
                .split_once("fn plain_image(")
                .and_then(|(_, rest)| rest.split_once("\n}"))
                .expect("solid.wgsl has a `plain_image`")
                .0;
            assert!(
                plain.contains("let bounds = paint.offsets;"),
                "a plain image is not held to `paint.offsets`, where \
                 `layout::IMAGE_BOUNDS` is"
            );
            continue;
        }
        // In slots a gradient leaves free.
        if name == "DITHER_FROM" {
            assert_eq!(layout::DITHER_FROM, layout::GEOMETRY);
            let (_, solid) = crate::sources()
                .into_iter()
                .find(|(name, _)| name == "solid.wgsl")
                .expect("solid.wgsl");
            let body = solid
                .split_once("fn dithered_placed(")
                .and_then(|(_, rest)| rest.split_once("\n}"))
                .expect("solid.wgsl has the dither")
                .0;
            assert!(
                body.contains("let start = bitcast<vec2<u32>>(paint.geometry.xy);"),
                "`dithered_placed` does not read `geometry.xy`, where \
                 `layout::DITHER_FROM` is"
            );
            continue;
        }
        if name == "TEXTURE_SIZE" {
            let (_, solid) = crate::sources()
                .into_iter()
                .find(|(name, _)| name == "solid.wgsl")
                .expect("solid.wgsl");
            let stop = (layout::TEXTURE_SIZE - layout::STOPS) / 4;
            assert_eq!((layout::TEXTURE_SIZE - layout::STOPS) % 4, 0);
            assert!(
                solid.contains(&format!("return paint.stops[{stop}].xy;")),
                "`texture_size` in solid.wgsl does not read `stops[{stop}].xy`, \
                 where `layout::TEXTURE_SIZE` puts the size"
            );
            continue;
        }
        assert!(
            expected.iter().any(|(_, constant, _)| *constant == name),
            "`layout::{name}` is not matched to a member of the paint block here, \
             so nothing asks whether the shader reads it where the renderer wrote it"
        );
    }
}

/// The vertex stage's view of the paint buffer puts a runtime effect's mapping
/// where the renderer packs it.
///
/// `EffectMapping` is the same buffer as `Paint`, declared apart so that the
/// vertex stage names none of the fragment stage's helpers. Nothing else would
/// notice the two disagreeing: the vertex stage would map by whatever floats
/// sat where it looked, and an effect would be handed a position that was
/// wrong by exactly the difference.
#[test]
fn the_vertex_stage_reads_the_mapping_where_the_renderer_packs_it() {
    use emblema_hal::material::{layout, MATERIAL_FLOATS};
    let solid = sources()
        .into_iter()
        .find(|(name, _)| name == "solid.wgsl")
        .expect("solid.wgsl")
        .1;
    let body = without_comments(&solid);
    let block = body
        .split_once("struct EffectMapping {")
        .expect("solid.wgsl declares the vertex stage's view")
        .1
        .split_once('}')
        .expect("the end of it")
        .0;
    let declared = members(block);
    assert_eq!(
        declared,
        vec![
            ("skipped".to_string(), layout::RUNTIME_TO_LOCAL),
            (
                "to_local".to_string(),
                MATERIAL_FLOATS - layout::RUNTIME_TO_LOCAL
            ),
        ],
        "`EffectMapping` skips {:?} floats and `layout::RUNTIME_TO_LOCAL` is {}",
        declared.first().map(|(_, floats)| floats),
        layout::RUNTIME_TO_LOCAL
    );
}

/// Every color-filter code the renderer can write is one the shader tells
/// apart from its neighbors.
///
/// A different hazard from the material kinds beside it, and one this module
/// invites. `filtered` dispatches by threshold rather than by arm -- `kind >
/// 2.5` and not `case 3:` -- because most of the codes above a line share a
/// route and the line is what matters. That makes adding a code silent in a way
/// a missing `case` is not: a sixth filter would fall into the fifth's branch
/// and be applied as a blend, with nothing failing anywhere.
///
/// So what is checked is that consecutive codes are separated. For every code
/// but the first there must be a threshold at the half-integer below it, which
/// is the only thing that can tell it from the code beneath.
///
/// And `is_straight` is checked against the shader rather than described as
/// agreeing with it. Its own documentation says the boundary lives there "where
/// both can cite it", which is the right arrangement and was still two
/// expressions with nothing comparing them.
#[test]
fn the_shader_tells_every_color_filter_from_its_neighbors() {
    use emblema_hal::material::filter;

    const MATERIAL: &str = include_str!("../../emblema-hal/src/material.rs");
    let module = MATERIAL
        .split_once("pub mod filter {")
        .expect("a `filter` module")
        .1
        .split_once("\n}")
        .expect("the end of it")
        .0;
    let codes: Vec<(String, f32)> = module
        .lines()
        .filter_map(|line| line.trim().strip_prefix("pub const "))
        .filter_map(|rest| {
            let (name, value) = rest.split_once(": f32 = ")?;
            Some((name.to_string(), value.trim_end_matches(';').parse().ok()?))
        })
        .collect();
    assert!(
        codes.len() >= 2,
        "expected the filter codes to be read from the module, got {codes:?}"
    );

    let solid = sources()
        .into_iter()
        .find(|(name, _)| name == "solid.wgsl")
        .expect("solid.wgsl");
    let body = without_comments(&solid.1);
    let dispatch = body
        .split_once("fn filtered(")
        .expect("solid.wgsl has a `filtered`")
        .1
        .split_once("\nfn ")
        .expect("the end of it")
        .0;

    for (name, code) in &codes {
        if *code == 0.0 {
            continue;
        }
        let separator = format!("{}.5", *code as i32 - 1);
        assert!(
            dispatch.contains(&separator),
            "nothing in `filtered` tests against {separator}, so `filter::{name}` \
             is indistinguishable from the code below it and takes its branch"
        );
    }

    // The straight/premultiplied boundary, stated in two places and now
    // compared. The shader reads straight color where it says `kind > 1.5` and
    // has not already returned for the blend above; `is_straight` has to say
    // the same of every code.
    for (name, code) in &codes {
        let shader_says = *code > 1.5 && *code < filter::BLEND;
        assert_eq!(
            filter::is_straight(*code),
            shader_says,
            "`is_straight` and the shader disagree about `filter::{name}`"
        );
    }
}

/// Every material asks for the variant whose part guards its arm.
///
/// Two lists again with nothing making them agree: `Material::variant`, which
/// picks the pipeline a draw is built with, and the override each arm of
/// `shade` sits behind. A material sent to a variant without its arm falls
/// through to a solid color -- on both backends alike, so no comparison
/// between them would notice. This reads the arm's guard from the source and
/// the kind from the packed material, so it holds for the kinds a scene
/// happens not to draw.
///
/// The images variant leaves `shade` out and draws every fragment as an
/// image (`fs_main`), so for it one kind is all there may be: one arm behind
/// `IMAGES`, and one kind among the materials that ask for it. The gradients
/// variant leaves it out too and tells its two kinds, linear and radial,
/// apart by itself, so they are all that may ask for it.
#[test]
fn every_material_asks_for_the_variant_that_carries_its_arm() {
    use emblema_hal::material::{self, layout};
    use emblema_hal::{Material, MaterialVariant, Sampling, Stop, TileMode};

    let to_local = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let stops = || {
        vec![
            Stop::new([1.0, 0.0, 0.0, 1.0], 0.0),
            Stop::new([0.0, 0.0, 1.0, 1.0], 1.0),
        ]
    };
    let color = [0.2, 0.4, 0.6, 1.0];
    // Every material the built-in shader draws. `Runtime` is not one: a
    // caller's program replaces the fragment stage.
    let materials = vec![
        Material::Solid(color),
        Material::VertexGradient,
        Material::LinearGradient {
            axis: [1.0, 0.0],
            to_local,
            stops: stops(),
            ramp: None,
            tile: TileMode::Clamp,
        },
        Material::RadialGradient {
            to_local,
            stops: stops(),
            ramp: None,
            tile: TileMode::Clamp,
        },
        Material::SweepGradient {
            to_local,
            start_angle: 0.0,
            end_angle: 1.0,
            stops: stops(),
            ramp: None,
            tile: TileMode::Clamp,
        },
        Material::ConicalGradient {
            to_local,
            start_radius: 0.0,
            radius_delta: 1.0,
            separation: 1.0,
            stops: stops(),
            ramp: None,
            tile: TileMode::Clamp,
        },
        Material::Mesh {
            slot: 0,
            alpha: 1.0,
            tint: [1.0; 4],
            tile: [TileMode::Clamp; 2],
            sampling: Sampling::Linear,
        },
        Material::Image {
            to_local,
            slot: 0,
            alpha: 1.0,
            tile: [TileMode::Clamp; 2],
            sampling: Sampling::Linear,
            source: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
        },
        Material::Image {
            to_local,
            slot: 0,
            alpha: 1.0,
            tile: [TileMode::Repeat; 2],
            sampling: Sampling::Linear,
            source: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
        },
        Material::RoundedRect {
            color,
            half_size: [1.0, 1.0],
            to_local,
            radius: 0.5,
            outer_radius: 0.5,
            stroke: 0.0,
        },
        Material::RoundedRectBlur {
            color,
            to_local,
            adjust: [0.0, 0.0],
            r1: 0.5,
            exponent: 2.0,
            s_inv: 1.0,
            min_edge: 1.0,
            scale: 1.0,
        },
        Material::Ellipse {
            color,
            half_size: [1.0, 1.0],
            to_local,
            stroke: 0.0,
        },
        Material::Blur {
            to_local,
            slot: 0,
            step: [1.0, 0.0],
            sigma: 1.0,
        },
        Material::Morphology {
            to_local,
            slot: 0,
            step: [1.0, 0.0],
            radius: 1.0,
            dilate: true,
        },
        Material::Glyph { color, slot: 0 },
        Material::PointField { color },
        Material::ShadowMesh { color },
    ];

    let solid = sources()
        .into_iter()
        .find(|(name, _)| name == "solid.wgsl")
        .expect("solid.wgsl");
    let body = without_comments(&solid.1);
    let dispatch = body
        .split_once("fn shade(")
        .expect("solid.wgsl has a `shade`")
        .1;
    let dispatch = dispatch.split_once("\nfn ").map_or(dispatch, |(d, _)| d);

    // The override an arm of the switch sits behind, written as
    // `case 7: { if (SHAPES) {`; `None` for a kind with no arm there, which is
    // a core kind answered ahead of the switch.
    let guard = |code: i32| -> Option<String> {
        let (_, arm) = dispatch.split_once(&format!("case {code}:"))?;
        let arm = arm.trim_start().strip_prefix('{')?.trim_start();
        let condition = arm.strip_prefix("if (")?;
        let (name, _) = condition.split_once(')')?;
        Some(name.trim().to_owned())
    };

    let mut seen = std::collections::HashSet::new();
    for material in &materials {
        let code = material.to_uniform()[layout::PARAMS + 1].round() as i32;
        let want = match material.variant() {
            // `shade` draws these in its core too, for the tile modes and
            // ramps the gradients variant leaves to it.
            // And one color, which the one-color variant draws without it.
            MaterialVariant::Core | MaterialVariant::Gradient | MaterialVariant::OneColor => None,
            // `shade` draws a plain image too, behind the same part.
            MaterialVariant::Image | MaterialVariant::PlainImage => Some("IMAGES"),
            MaterialVariant::Mesh => Some("MESHES"),
            MaterialVariant::Shape => Some("SHAPES"),
            MaterialVariant::Pass => Some("PASSES"),
            MaterialVariant::Runtime => panic!("{material:?} is drawn by a caller's program"),
        };
        let found = guard(code);
        assert_eq!(
            found.as_deref(),
            want,
            "{material:?} (kind {code}) asks for {:?}, and its arm in `shade` is behind {found:?}",
            material.variant()
        );
        seen.insert(code);
    }
    let image_kinds: std::collections::HashSet<i32> = materials
        .iter()
        .filter(|material| material.variant() == MaterialVariant::Image)
        .map(|material| material.to_uniform()[layout::PARAMS + 1].round() as i32)
        .collect();
    assert_eq!(
        image_kinds.len(),
        1,
        "the images variant draws every fragment as an image, and these kinds ask for it: \
         {image_kinds:?}"
    );
    assert_eq!(
        dispatch.matches("if (IMAGES)").count(),
        1,
        "the images variant draws every fragment as an image, and more than one arm of \
         `shade` is behind `IMAGES`"
    );
    // And only the images variant: in the whole shader, and in any set with
    // another material part, a draw may be of another kind.
    let main = body
        .split_once("fn fs_main(")
        .expect("solid.wgsl has an `fs_main`")
        .1;
    let main = main.split_once("\nfn ").map_or(main, |(m, _)| m);
    let shortcut = main
        .lines()
        .find(|line| line.contains("sample_image(") || line.contains("if (IMAGES"))
        .map(str::trim);
    assert_eq!(
        shortcut,
        Some("} else if (IMAGES && !GRADIENTS && !MESHES && !SHAPES && !PASSES) {"),
        "`fs_main` takes the images shortcut where a draw may be of another kind"
    );
    // The same of the gradients variant: linear and radial ask for it and
    // nothing else, and both of `fs_main`'s shortcuts name every other part.
    let gradient_kinds: std::collections::HashSet<i32> = materials
        .iter()
        .filter(|material| material.variant() == MaterialVariant::Gradient)
        .map(|material| material.to_uniform()[layout::PARAMS + 1].round() as i32)
        .collect();
    assert_eq!(
        gradient_kinds,
        [material::kind::LINEAR, material::kind::RADIAL]
            .map(|kind| kind.round() as i32)
            .into(),
        "`simple_gradient` draws a linear or a radial gradient and nothing else"
    );
    let guards: Vec<&str> = main
        .lines()
        .map(str::trim)
        .filter(|line| line.contains("if (GRADIENTS"))
        .collect();
    assert_eq!(
        guards,
        [
            "} else if (GRADIENTS && !IMAGES && !MESHES && !SHAPES && !PASSES) {",
            "} else if (GRADIENTS && !IMAGES && !MESHES && !SHAPES && !PASSES) {",
        ],
        "`fs_main` takes a gradients shortcut where a draw may be of another kind"
    );
    // One kind alone asks for the one-color variant, which draws every
    // fragment as one, and the whole shader never takes its shortcut.
    let color_kinds: std::collections::HashSet<i32> = materials
        .iter()
        .filter(|material| material.variant() == MaterialVariant::OneColor)
        .map(|material| material.to_uniform()[layout::PARAMS + 1].round() as i32)
        .collect();
    assert_eq!(
        color_kinds,
        [material::kind::SOLID.round() as i32].into(),
        "the one-color variant draws a solid color and nothing else"
    );
    assert!(solid.1.contains("override ONE_COLOR: bool = false;"));
    // And of the dither by where a pass starts, which reads as that what an
    // image or a shape keeps for itself.
    assert!(
        main.contains("if (PLACED && !IMAGES && !MESHES && !SHAPES && !PASSES) {"),
        "`fs_main` places the dither where a draw may be of another kind"
    );
    // One material for every kind the renderer has, so a kind added without a
    // material above fails here rather than going unchecked.
    const MATERIAL: &str = include_str!("../../emblema-hal/src/material.rs");
    let declared = MATERIAL
        .split_once("pub mod kind {")
        .expect("a `kind` module")
        .1
        .split_once("\n}")
        .expect("the end of it")
        .0
        .matches("pub const ")
        .count();
    assert_eq!(
        seen.len(),
        declared,
        "`emblema_hal::material::kind` declares {declared} kinds and this test draws {}",
        seen.len()
    );
}

/// The wide effect declares its block where the renderer binds the effect
/// block, group 1, binding 1, at the whole of `RUNTIME_FLOATS`: what its test
/// reads the two ends of.
#[test]
fn the_wide_effect_reads_the_effect_block() {
    let (_, source) = sources()
        .into_iter()
        .find(|(name, _)| name == "effect_wide.wgsl")
        .expect("effect_wide.wgsl");
    let body = without_comments(&source);
    assert!(
        body.contains("@group(1) @binding(1) var<uniform> effect: Effect;"),
        "effect_wide.wgsl does not declare the effect block at group 1, binding 1"
    );
    assert!(
        body.contains(&format!(
            "array<vec4<f32>, {}>",
            emblema_hal::RUNTIME_FLOATS / 4
        )),
        "effect_wide.wgsl's block is not RUNTIME_FLOATS long"
    );
}
