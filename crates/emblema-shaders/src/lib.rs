//! Shader sources and the artifacts built from them.
//!
//! One WGSL source tree is the single source of truth. `build.rs` runs naga
//! over it to produce SPIR-V for Vulkan, and can emit GLSL, MSL, and HLSL for
//! backends that do not exist yet, from the same source and with no C++ shader
//! toolchain anywhere in the build.
//!
//! Translation happens at build time, so nothing here parses shaders at
//! runtime and no shader compiler ships in the binary. That is what makes
//! "all pipelines compiled ahead of time, no compilation jank" achievable
//! rather than aspirational.

include!(concat!(env!("OUT_DIR"), "/shaders.rs"));

use std::borrow::Cow;

mod variant;
pub use variant::{Destination, SolidKinds, SolidVariant, ANY_STOPS, NO_MODE};

impl SolidVariant {
    /// This variant's SPIR-V, both stages. One that reads its destination
    /// blends by the mode each draw brings, and holds every one of them:
    /// [`Self::spirv_with`] is the one to draw with.
    pub fn spirv(self) -> &'static [u32] {
        SOLID_VARIANT_SPV[self.index()]
    }

    /// [`Self::spirv`] for fewer draws, which cost less for it: with a `mode`
    /// (`BlendMode::code`), those that blend by it with what is under them, and
    /// with `two_stops`, gradients of two stops. Either is nothing to a variant
    /// that does no such thing.
    pub fn spirv_with(self, mode: Option<u32>, two_stops: bool) -> Cow<'static, [u32]> {
        let words = self.spirv();
        let given = self.given(mode, two_stops);
        if given.is_empty() {
            return Cow::Borrowed(words);
        }
        // Each the one constant of its value, which the build step checked
        // there is: a module's other words are far below them.
        let put = |word: &u32| {
            let of = given.iter().find(|(stands, _)| stands == word);
            of.map_or(*word, |(_, value)| *value)
        };
        Cow::Owned(words.iter().map(put).collect())
    }

    /// The numbers to put in this variant, each with the one it replaces.
    fn given(self, mode: Option<u32>, two_stops: bool) -> Vec<(u32, u32)> {
        let mode = mode.filter(|_| self.destination.reads());
        let stops = (two_stops && self.draws_gradients_alone()).then_some(2);
        let given = [(NO_MODE, mode), (ANY_STOPS, stops)];
        given
            .into_iter()
            .filter_map(|(stands, value)| value.map(|value| (stands, value)))
            .collect()
    }

    /// This variant's fragment stage in GLSL ES 300. The vertex stage is
    /// [`SOLID_VS_GLSL`] for every variant. One that reads its destination
    /// holds every mode, as [`Self::spirv`] says:
    /// [`Self::fragment_glsl_with`] holds one.
    pub fn fragment_glsl(self) -> &'static str {
        SOLID_VARIANT_FS_GLSL[self.index()]
    }

    /// [`Self::fragment_glsl`], as [`Self::spirv_with`] is to
    /// [`Self::spirv`].
    pub fn fragment_glsl_with(self, mode: Option<u32>, two_stops: bool) -> Cow<'static, str> {
        let mut source = Cow::Borrowed(self.fragment_glsl());
        for (stands, value) in self.given(mode, two_stops) {
            source = Cow::Owned(source.replace(&stands.to_string(), &value.to_string()));
        }
        source
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_target_is_generated_from_the_same_source() {
        // A shader that translated to one target and silently not the other
        // would leave a backend rendering something stale. Both are generated
        // from one source in the same build step, and both must be present.
        assert!(super::SOLID_VS_GLSL.contains("#version 300 es"));
        assert!(super::SOLID_FS_GLSL.contains("#version 300 es"));
        assert!(!super::SOLID_SPV.is_empty());
    }

    #[test]
    fn the_glsl_carries_the_paint_block_under_the_name_the_backend_looks_up() {
        // The GLES backend asks for this block by name and assigns its binding
        // point, so the name is part of the contract rather than an
        // implementation detail. It was `_push_constant_binding_fs` while the
        // paint traveled as a push constant, and this test is what said so.
        assert!(
            super::SOLID_FS_GLSL.contains("uniform Paint_block_0Fragment"),
            "the paint block is missing or renamed:\n{}",
            super::SOLID_FS_GLSL
        );
    }

    #[test]
    fn the_paint_block_states_the_layout_rather_than_taking_the_default() {
        // A uniform block with no qualifier is `shared`, whose member offsets
        // the implementation chooses and a caller is expected to ask for. Both
        // backends write the bytes themselves, so the layout has to be the one
        // every implementation agrees on. The translator will not write the
        // qualifier for GLSL ES 3.00, so the build step adds it -- and this is
        // what fails if that ever stops happening.
        assert!(
            super::SOLID_FS_GLSL.contains("layout(std140) uniform Paint_block_"),
            "the paint block would be laid out at the driver's discretion:\n{}",
            super::SOLID_FS_GLSL
        );
    }

    #[test]
    fn both_targets_adjust_clip_space_the_same_way() {
        // The vertex stage negates Y for both targets, which is what makes one
        // WGSL source produce matching orientation on backends whose
        // framebuffer origins disagree. If only one target adjusted, output
        // would be mirrored on the other.
        assert!(
            super::SOLID_VS_GLSL.contains("-gl_Position.y"),
            "the GLSL stage does not adjust clip space:\n{}",
            super::SOLID_VS_GLSL
        );
    }

    #[test]
    fn spirv_is_well_formed() {
        // The SPIR-V magic number. A mismatch means the generator emitted
        // something other than a module, or emitted it byte-swapped.
        assert_eq!(super::SOLID_SPV.first().copied(), Some(0x0723_0203));
        // Header is five words; anything at or below that is an empty module.
        assert!(super::SOLID_SPV.len() > 5, "module is header-only");
    }

    /// No module builds a vector out of a shader function's parameter.
    ///
    /// A driver workaround with teeth. Vivante's SPIR-V decoder segfaults
    /// inside `vkCreate*Pipelines` on an `OpCompositeConstruct`, in a
    /// non-entry-point function, one of whose operands is a value parameter or
    /// a component extracted from one. `docs/on-a-board.md` has the rule and
    /// the probe that established it; `solid.wgsl` carries a `var` at each of
    /// the eight places it used to happen or would.
    ///
    /// Those `var`s look like noise and will be tidied away by someone who
    /// does not know, which is what this is for. It reads the built SPIR-V
    /// rather than the WGSL, because what matters is what naga emitted.
    #[test]
    fn the_shader_builds_no_vector_from_a_parameter() {
        for (name, words) in super::MODULES {
            let mut entries = Vec::new();
            let mut derived = Vec::new();
            let mut current = 0u32;
            let mut found = Vec::new();
            let mut i = 5;
            while i < words.len() {
                let (count, op) = ((words[i] >> 16) as usize, words[i] & 0xFFFF);
                if count == 0 {
                    break;
                }
                match op {
                    // OpEntryPoint, OpFunction, OpFunctionParameter
                    15 => entries.push(words[i + 2]),
                    54 => current = words[i + 2],
                    55 => derived.push(words[i + 2]),
                    // Anything that carries a parameter's value forward:
                    // extract, shuffle, access chain.
                    81 | 79 | 65 | 66 if count >= 4 => {
                        if words[i + 3..i + count].iter().any(|o| derived.contains(o)) {
                            derived.push(words[i + 2]);
                        }
                    }
                    // OpCompositeConstruct, outside an entry point
                    80 if count >= 4 && !entries.contains(&current) => {
                        if words[i + 3..i + count].iter().any(|o| derived.contains(o)) {
                            found.push(words[i + 2]);
                        }
                    }
                    _ => {}
                }
                i += count;
            }
            assert!(
                found.is_empty(),
                "{name} builds {} vector(s) from a function parameter, which \
                 segfaults one driver's pipeline compiler. Put the operand in \
                 a `var` first, as the rest of {name} does.",
                found.len()
            );
        }
    }

    /// How many texels a module fetches (`OpImageFetch`).
    fn fetches(words: &[u32]) -> usize {
        let mut fetches = 0;
        let mut i = 5;
        while i < words.len() {
            let (count, op) = ((words[i] >> 16) as usize, words[i] & 0xFFFF);
            if count == 0 {
                break;
            }
            if op == 95 {
                fetches += 1;
            }
            i += count;
        }
        fetches
    }

    /// A variant that samples its destination fetches nothing, and one that
    /// fetches it does exactly that.
    ///
    /// A driver workaround with teeth. On Vivante's Vulkan driver (GC7000UL),
    /// fetching pixels that a pass's clear wrote returned the memory under the
    /// clear, left there by an earlier render, while sampling the same texture
    /// was right (#452). The Vulkan backend asks that device for the sampled
    /// variants, so a fetch left in one would bring the fault back there; and
    /// every other device keeps the exact fetch. Like the tests above, it reads
    /// the built SPIR-V.
    #[test]
    fn only_the_fetched_destination_variants_fetch() {
        use super::{Destination, SolidVariant};
        for variant in SolidVariant::every() {
            let wanted = usize::from(variant.destination == Destination::Fetched);
            assert_eq!(
                fetches(variant.spirv()),
                wanted,
                "{variant:?} fetches a texel {} time(s), and should {wanted} time(s). \
                 Its destination is read as `Destination` says, and nothing else \
                 in solid.wgsl fetches.",
                fetches(variant.spirv()),
            );
        }
    }

    /// A variant that reads its destination blends by the mode it was asked
    /// for and carries no other, and every other variant is as it was built.
    ///
    /// One left with [`super::NO_MODE`] would draw the same and cost what
    /// holding every mode does, with nothing to say so.
    #[test]
    fn a_variant_that_blends_is_given_its_mode() {
        for variant in super::SolidVariant::every() {
            let (words, source) = (variant.spirv(), variant.fragment_glsl());
            let given = variant.spirv_with(Some(22), false);
            let changed: Vec<_> = (0..words.len())
                .filter(|i| words[*i] != given[*i])
                .collect();
            let given_source = variant.fragment_glsl_with(Some(22), false);
            assert_eq!(given.len(), words.len());
            if variant.destination.reads() {
                assert_eq!(changed.len(), 1, "{variant:?}");
                assert_eq!(given[changed[0]], 22, "{variant:?}");
                assert!(given_source.contains("const int DST_MODE = 22;"));
                assert!(!given_source.contains(&super::NO_MODE.to_string()));
            } else {
                assert!(changed.is_empty(), "{variant:?}");
                assert_eq!(given_source, source);
            }
        }
    }

    /// The same for two stops, which a variant that draws gradients alone can
    /// be given, and beside a mode.
    #[test]
    fn a_gradient_variant_can_be_given_two_stops() {
        for variant in super::SolidVariant::every() {
            let source = variant.fragment_glsl();
            let words = variant.spirv();
            let gradients = variant.draws_gradients_alone();
            let any = super::ANY_STOPS;
            assert_eq!(words.contains(&any), gradients, "{variant:?}");
            assert_eq!(variant.spirv_with(None, false), words, "{variant:?}");
            assert_eq!(variant.fragment_glsl_with(None, false), source);

            let two = variant.spirv_with(None, true);
            let changed: Vec<_> = (0..words.len()).filter(|i| words[*i] != two[*i]).collect();
            assert_eq!(changed.len(), usize::from(gradients), "{variant:?}");
            assert!(changed.iter().all(|i| two[*i] == 2), "{variant:?}");
            let two_source = variant.fragment_glsl_with(None, true);
            assert_eq!(two_source.contains("const int STOPS = 2;"), gradients);

            let both = variant.spirv_with(Some(22), true);
            assert!(!both.contains(&any) && !both.contains(&super::NO_MODE));
            let both = variant.fragment_glsl_with(Some(22), true);
            assert!(!both.contains(&any.to_string()));
            assert!(!both.contains(&super::NO_MODE.to_string()));
        }
    }

    /// The vertex stage Vulkan draws with has one variable at each binding,
    /// and is the vertex stage alone.
    ///
    /// A driver workaround with teeth. `solid.wgsl` declares the paint buffer
    /// twice at set 1, binding 0: `paint` for the fragment stage and
    /// `effect_mapping` for the vertex stage. With both in one module,
    /// Vivante's Vulkan driver (GC7000UL) read the vertex stage's as zeros,
    /// and every runtime effect was handed the position (0, 0) (#440).
    /// `SOLID_VS_SPV` exists so that the vertex stage comes from a module
    /// without the other; this fails if it ever carries both again.
    #[test]
    fn the_vertex_module_declares_each_binding_once() {
        let words = super::SOLID_VS_SPV;
        let mut sets = Vec::new();
        let mut bindings = Vec::new();
        let mut entry_points = Vec::new();
        let mut i = 5;
        while i < words.len() {
            let (count, op) = ((words[i] >> 16) as usize, words[i] & 0xFFFF);
            assert!(count > 0, "a zero-length instruction at word {i}");
            match op {
                // OpEntryPoint: execution model, function, name.
                15 => entry_points.push(words[i + 1]),
                // OpDecorate: target, DescriptorSet (34) or Binding (33).
                71 if count >= 4 && words[i + 2] == 34 => sets.push((words[i + 1], words[i + 3])),
                71 if count >= 4 && words[i + 2] == 33 => {
                    bindings.push((words[i + 1], words[i + 3]))
                }
                _ => {}
            }
            i += count;
        }
        // Vertex is execution model 0.
        assert_eq!(entry_points, [0], "the module should hold vs_main alone");
        let mut slots: Vec<(u32, u32)> = bindings
            .iter()
            .map(|&(target, binding)| {
                let set = sets
                    .iter()
                    .find(|&&(t, _)| t == target)
                    .map(|&(_, set)| set)
                    .expect("a binding without a descriptor set");
                (set, binding)
            })
            .collect();
        assert!(
            slots.contains(&(1, 0)),
            "the vertex stage no longer reads the paint buffer, so this \
             check has nothing to check"
        );
        let declared = slots.len();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(
            slots.len(),
            declared,
            "two variables share a binding in the vertex module, which one \
             driver reads as zeros"
        );
    }

    /// No function passes a member of a structure parameter to another.
    ///
    /// A driver workaround with teeth. Run without an inlining layer,
    /// Vivante's Vulkan compiler (GC7000UL) gave `sample_image` the same
    /// `in.clip` at every fragment when `shade` passed that member of its
    /// `VertexOutput` parameter directly, and `blend_tint` a wrong tint when
    /// `fs_main` passed `in.tint`. Ninety-one of the 94 tests that failed
    /// there pass once each argument is copied into a `var` first (#438). A
    /// whole structure and a component of a vector parameter both arrived
    /// intact, so this looks only at members of a structure: a parameter, or
    /// the one an entry point builds from its inputs.
    ///
    /// It follows a member through extracts, shuffles and access chains only,
    /// not through a copy, a select, a phi or a pointer parameter, because
    /// naga emits none of those for `f(in.member)`. It reads the built SPIR-V
    /// rather than the WGSL, because what matters is what naga emitted.
    /// The two image variants, the two for the commonest gradients and the one
    /// for one color leave `shade`, and the core with it, out of their fragment stage, which is the
    /// point of them; every other variant keeps it. That the whole shader does
    /// too is `sources.rs`'s to hold.
    #[test]
    fn only_the_image_and_gradient_variants_leave_shade_out() {
        for variant in super::SolidVariant::every() {
            let alone = matches!(
                variant.kinds,
                super::SolidKinds::Images
                    | super::SolidKinds::PlainImages
                    | super::SolidKinds::Gradients
                    | super::SolidKinds::PlacedGradients
                    | super::SolidKinds::OneColor
            );
            assert_eq!(
                variant.fragment_glsl().contains("shade("),
                !alone,
                "{variant:?}"
            );
        }
    }

    #[test]
    fn the_shader_passes_no_member_of_a_parameter_to_a_call() {
        for (name, words) in super::MODULES {
            let mut structures = Vec::new();
            let mut parameters = Vec::new();
            let mut extracted = Vec::new();
            let mut found = 0;
            let mut i = 5;
            while i < words.len() {
                let (count, op) = ((words[i] >> 16) as usize, words[i] & 0xFFFF);
                if count == 0 {
                    break;
                }
                match op {
                    // OpTypeStruct
                    30 => structures.push(words[i + 1]),
                    // A structure parameter, or a structure an entry point
                    // builds from its inputs: OpFunctionParameter,
                    // OpCompositeConstruct.
                    55 | 80 if structures.contains(&words[i + 1]) => {
                        parameters.push(words[i + 2]);
                    }
                    // A piece of a parameter, or of a piece of one: extract,
                    // shuffle, access chain.
                    81 | 79 | 65 | 66 if count >= 4 => {
                        if words[i + 3..i + count]
                            .iter()
                            .any(|o| parameters.contains(o) || extracted.contains(o))
                        {
                            extracted.push(words[i + 2]);
                        }
                    }
                    // OpFunctionCall: type, result, function, arguments.
                    57 if count >= 5 => {
                        found += words[i + 4..i + count]
                            .iter()
                            .filter(|a| extracted.contains(a))
                            .count();
                    }
                    _ => {}
                }
                i += count;
            }
            assert_eq!(
                found, 0,
                "{name} passes {found} member(s) of a structure parameter to \
                 a call, which one driver's compiler passes wrongly. Put the \
                 argument in a `var` first, as `shade` does."
            );
        }
    }

    /// No stage of any shader here keeps a variable at module scope.
    ///
    /// A driver workaround with teeth. The built-in fragment stage carried a
    /// shape's coverage from `shade` to `fs_main` in one, initialized to one
    /// and written only by the arms that measure a coverage. The GLSL compiler
    /// of Vivante's GLES driver read it as zero in `fs_main` on every draw
    /// whose arm did not write it, so a draw in a solid color or a gradient
    /// drew nothing on an i.MX 8M Plus, with no error. `docs/on-a-board.md`
    /// has what was measured. It reads the GLSL rather than the WGSL, because
    /// what matters is what the translator emitted.
    #[test]
    fn no_stage_keeps_a_variable_at_module_scope() {
        fn kept(glsl: &str) -> Vec<&str> {
            // What may open a declaration at column zero that ends where it
            // starts. Anything else that does is a variable, whatever its
            // type: a struct's name is not one a list of types would hold.
            const QUALIFIERS: [&str; 7] = [
                "const ", "uniform ", "layout", "smooth ", "flat ", "in ", "out ",
            ];
            glsl.lines()
                .filter(|line| {
                    line.starts_with(|c: char| c.is_ascii_alphabetic())
                        && line.trim_end().ends_with(';')
                        && !line.starts_with("precision ")
                        && !QUALIFIERS.iter().any(|q| line.starts_with(q))
                })
                .collect()
        }
        // What it is looking for, so a translator that words it another way
        // is noticed rather than passed.
        assert_eq!(
            kept(
                "precision highp float;\nconst float a = 1.0;\nfloat b = 1.0;\n\
                 S s = S(0.0);\nfloat f(float x) {\n    float c = x;\n}"
            ),
            ["float b = 1.0;", "S s = S(0.0);"]
        );
        // Both stages of every module and each variant's fragment stage, from
        // the table the build step writes.
        assert!(super::GLSL_SOURCES.len() > super::SolidVariant::COUNT + 2);
        for (name, glsl) in super::GLSL_SOURCES {
            let found = kept(glsl);
            assert!(found.is_empty(), "{name} keeps {found:?} at module scope");
        }
    }

    /// Each variant carries the functions its parts need and none of the
    /// others'.
    ///
    /// A variant is only worth having if the parts it turns off are gone from
    /// what a driver compiles; resolved but left in, they would cost every
    /// driver the seconds the variants exist to save, and every picture would
    /// still be right. So this reads the GLSL each variant ships for the
    /// function that roots each part.
    #[test]
    fn each_variant_carries_only_the_parts_it_names() {
        use super::{SolidKinds, SolidVariant};
        type Wanted = fn(SolidVariant) -> bool;
        let parts: [(&str, Wanted); 11] = [
            ("vec4 sample_image(", |v: SolidVariant| {
                v.kinds == SolidKinds::Images
            }),
            ("vec4 plain_image(", |v: SolidVariant| {
                v.kinds == SolidKinds::PlainImages
            }),
            ("vec4 sample_mesh(", |v: SolidVariant| {
                v.kinds == SolidKinds::Meshes
            }),
            ("float rounded_rect_coverage(", |v: SolidVariant| {
                v.kinds == SolidKinds::Shapes
            }),
            ("vec4 blur_along_axis(", |v: SolidVariant| {
                v.kinds == SolidKinds::Passes
            }),
            ("vec4 simple_gradient(", |v: SolidVariant| {
                matches!(v.kinds, SolidKinds::Gradients | SolidKinds::PlacedGradients)
            }),
            // A gradient that starts on the dither's tile pays for no other.
            ("vec4 dithered_placed(", |v: SolidVariant| {
                matches!(
                    v.kinds,
                    SolidKinds::PlacedCore | SolidKinds::PlacedGradients
                )
            }),
            ("vec4 dithered(", |v: SolidVariant| {
                !matches!(
                    v.kinds,
                    SolidKinds::Gradients
                        | SolidKinds::PlainImages
                        | SolidKinds::OneColor
                        | SolidKinds::PlacedCore
                        | SolidKinds::PlacedGradients
                )
            }),
            ("vec4 dithered_gradient(", |v: SolidVariant| {
                v.kinds == SolidKinds::Gradients
            }),
            ("vec4 filtered(", |v: SolidVariant| v.filters),
            // The blend filter calls the tint's blend function, and so does a
            // draw blending with its destination, so a variant that does
            // either carries it whether or not it blends a tint.
            ("vec4 blend_tint(", |v: SolidVariant| {
                v.tint_blends || v.filters || v.destination.reads()
            }),
        ];
        let mut seen = 0;
        for variant in SolidVariant::every() {
            let glsl = variant.fragment_glsl();
            for (function, wanted) in parts {
                let declared = glsl.contains(function);
                assert_eq!(
                    declared,
                    wanted(variant),
                    "{variant:?}: `{function}` is {} its GLSL",
                    if declared { "in" } else { "missing from" }
                );
            }
            seen += 1;
        }
        assert_eq!(seen, SolidVariant::COUNT);
        // And the whole form keeps everything, since it is the one the tests
        // read as the source.
        for (function, _) in parts {
            assert!(super::SOLID_FS_GLSL.contains(function));
        }
    }
}
