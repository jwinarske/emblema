//! The drivers this backend works around, and what was measured on each.
//!
//! See [`emblema_hal::workarounds`] for how a rule, the application and the
//! environment decide between them.

use emblema_hal::workarounds::{Decision, Rule, Versions, Workaround, Workarounds};

/// What a rule can tell a driver by.
struct Driver {
    /// `GL_VENDOR`.
    vendor: String,
    /// `GL_RENDERER`.
    renderer: String,
}

const KNOWN: &[Workaround] = &[
    Workaround::AvoidAdvancedBlend,
    Workaround::KeepUniformArrays,
    Workaround::AvoidMixedBlendFactors,
];

const RULES: &[Rule<Driver>] = &[
    // `GL_KHR_blend_equation_advanced` and its coherent form on Mesa's V3D. On a
    // Raspberry Pi 4 (V3D 4.2) and 5 (V3D 7.1), a scene compositing a layer by an
    // advanced mode through the extension rendered wrong and differently from one
    // render to the next: a channel the scene has nowhere at 255, alpha 165 over
    // an opaque background. Measured 2026-12-07 on Mesa 26.2.2, 26.2.8 and main
    // (42ebaf851fe). A `glFinish` after every pass, clearing every new texture,
    // unbinding every texture and a barrier before every advanced draw each
    // changed nothing. Without the extension the canvas blends those modes in the
    // shader against a copy of the target, and every variant of the scene read 0
    // levels between renders. Issue #426 has the measurements.
    //
    // What is established is that this backend's use of the extension renders
    // wrong on V3D, not that the driver is at fault: a C reproducer with nothing
    // of emblema's in it has not shown it yet, and #426 keeps that open. Mesa's
    // source offers the extension on any driver with coherent framebuffer fetch,
    // which V3D has, and lowers each equation into the fragment shader. That is
    // read from the source, not measured.
    //
    // By `GL_RENDERER`, which Mesa's V3D reports as `V3D <version>`. That is any
    // V3D, where only 4.2 and 7.1 were measured.
    Rule {
        workaround: Workaround::AvoidAdvancedBlend,
        driver: "Mesa's V3D",
        applies: |d| d.renderer.starts_with("V3D "),
        versions: Versions::All,
    },
    // The same on Mesa's Panfrost on a Mali-T860. There, at four samples, some
    // samples are blended twice where a shape's two triangles meet: a faint
    // diagonal seam, up to 42 levels from the equation. Measured 2026-12-20 on a
    // PinePhone Pro with Mesa 24.0.2. At one sample it is right, and so is
    // llvmpipe of the same Mesa at four. The whole extension is done without all
    // the same, since a context answers for it once and frames are drawn at four.
    //
    // The T860 alone, the one measured: `Mali-T860 (Panfrost)`, or with the
    // number of cores, `Mali-T860 MC4 (Panfrost)`, as later Mesa writes it. Every
    // version, since none is known to be right: not needed, this costs a redraw
    // of the target for each such draw, and needed and missing, the picture is
    // wrong. `an_advanced_fill_has_no_seam_between_its_triangles`, with this off,
    // says whether a Mesa still has it.
    Rule {
        workaround: Workaround::AvoidAdvancedBlend,
        driver: "Mesa's Panfrost on a Mali-T860",
        applies: |d| d.renderer.starts_with("Mali-T860 ") && d.renderer.ends_with("(Panfrost)"),
        versions: Versions::All,
    },
    // The same on the same driver on a Mali-G52, measured 2026-12-26 on an
    // RK3566 with Mesa 25.0.7 installed. At four samples a rectangle and a
    // circle are apart from themselves inside in 13 of the 15 modes, by up to
    // 28 levels in `Overlay`, within a level of the T860's figures. A layer
    // composited by one is 5 to 54 levels off, in 13 as well, the same each
    // time. Blended in the shader both are right, and so are the modes with
    // blend factors, given to the unit. Arm's own driver on a Mali-G57 has
    // neither fault with its equations. Why is not known, nor whether the
    // driver or this backend is at fault. Every revision and every version,
    // as above, and the same tests say whether a Mesa still has it.
    Rule {
        workaround: Workaround::AvoidAdvancedBlend,
        driver: "Mesa's Panfrost on a Mali-G52",
        applies: |d| d.renderer.starts_with("Mali-G52 ") && d.renderer.ends_with("(Panfrost)"),
        versions: Versions::All,
    },
    // The same on Mesa's radeonsi, where a draw blended by an advanced equation
    // in a multisampled pass is not the same picture from one frame to the
    // next, and is the picture blending in the shader gives on none of them.
    // Measured 2026-12-22 on Mesa 26.3.2 (an AMD Raphael's own GPU), a circle
    // in `Multiply` over an antialiased triangle at four samples: on the first
    // frame a context draws, and on a frame after one with no advanced draw,
    // the circle's own edge is 15 levels from the shader's, Vulkan's and
    // llvmpipe's, which agree; on a frame after one that had an advanced draw
    // it is 48 off, and the triangle's edge under the circle's quad is lost,
    // 65 off. A layer composited by such a mode at four samples is 19 to 24
    // off on every frame. Setting the blend equation back between passes
    // changed nothing. Asking for a shading of each sample for those draws
    // made every frame the first frame's picture, which is steady and still
    // 15 off. At one sample it is right. Issues #556 and #550; #422 was the
    // same driver and the same ingredients.
    //
    // Why is not known. Mesa lowers the equations into the fragment shader
    // with a read of the framebuffer, read from its source and not measured,
    // which would fit a shading rate that follows stale state.
    //
    // By `GL_RENDERER`, which radeonsi writes as `<GPU> (radeonsi, ...)`. Any
    // GPU it drives, where one was measured, and every version, since none is
    // known to be right. `an_advanced_draw_in_a_multisampled_pass_is_the_same_after_any_frame`,
    // with this off, says whether a Mesa still has it.
    Rule {
        workaround: Workaround::AvoidAdvancedBlend,
        driver: "Mesa's radeonsi",
        applies: |d| d.renderer.contains("(radeonsi,"),
        versions: Versions::All,
    },
    // A Vivante driver writes past a heap block when a program reads only part of
    // an array in a uniform block; see `crate::live_arrays`.
    Rule {
        workaround: Workaround::KeepUniformArrays,
        driver: "a Vivante driver",
        applies: |d| d.vendor.contains("Vivante"),
        versions: Versions::All,
    },
];

/// Mesa's version out of `GL_VERSION`, which is
/// `OpenGL ES 3.1 Mesa 24.0.2 (git-...)`. `None` for any other driver, each of
/// which writes its own in a way of its own.
fn mesa_version(version: &str) -> Option<[u32; 3]> {
    let (_, mesa) = version.split_once("Mesa ")?;
    let end = mesa
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(mesa.len());
    let mut parts = mesa[..end].split('.').map(|part| part.parse().ok());
    let major = parts.next()??;
    let mut next = || parts.next().flatten().unwrap_or(0);
    Some([major, next(), next()])
}

/// The driver's version, where it is known, and what is decided for it about
/// each workaround.
pub(crate) fn decide(
    vendor: &str,
    renderer: &str,
    version: &str,
    application: Workarounds,
    environment: Workarounds,
) -> (Option<[u32; 3]>, Vec<Decision>) {
    let version = mesa_version(version);
    let decisions = emblema_hal::workarounds::decide(
        KNOWN,
        RULES,
        &Driver {
            vendor: vendor.into(),
            renderer: renderer.into(),
        },
        version,
        application,
        environment,
    );
    (version, decisions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn needs(vendor: &str, renderer: &str) -> Vec<Workaround> {
        let none = Workarounds::default();
        let (_, decisions) = decide(vendor, renderer, "OpenGL ES 3.1", none, none);
        assert_eq!(decisions.len(), KNOWN.len());
        decisions
            .into_iter()
            .filter(|d| d.active)
            .map(|d| d.workaround)
            .collect()
    }

    #[test]
    fn only_the_drivers_measured_wrong_do_without_the_advanced_equations() {
        for wrong in [
            "V3D 4.2.14.0",
            "V3D 7.1.7.0",
            "V3D 4.2",
            "Mali-T860 (Panfrost)",
            "Mali-T860 MC4 (Panfrost)",
            "Mali-G52 (Panfrost)",
            "Mali-G52 r1 MC1 (Panfrost)",
            "AMD Radeon RX 7900 XTX (radeonsi, navi31, LLVM 21.1.8, DRM 3.64)",
            "AMD Ryzen 9 9950X 16-Core Processor (radeonsi, raphael_mendocino, ACO, DRM 3.64, 7.3.9)",
        ] {
            assert_eq!(
                needs("Mesa", wrong),
                [Workaround::AvoidAdvancedBlend],
                "{wrong}"
            );
        }
        for other in [
            "llvmpipe (LLVM 21.1.8, 256 bits)",
            // The same GPU under another driver, and one that only names it.
            "zink Vulkan 1.4(AMD Radeon RX 7900 XTX (RADV NAVI31) (MESA_RADV))",
            "radeonsi",
            "Mali-G57 (Panfrost)",
            "Mali-G520 (Panfrost)",
            "zink Vulkan 1.4(Mali-G52 r1 MC1 (MESA_PANVK))",
            // Arm's own driver for the same GPUs, which was not measured.
            "Mali-T860",
            "Mali-G52",
            "PowerVR B-Series BXE-4-32",
            // The Pi 0 to 3's driver, which names V3D but is not it.
            "VC4 V3D 2.1",
            // Zink over V3D's Vulkan driver, which was not measured.
            "zink Vulkan 1.3(V3D 7.1.7.0 (MESA_V3DV))",
            "Vivante GC7000UL",
            "",
        ] {
            assert_eq!(needs("Mesa", other), [], "{other}");
        }
    }

    #[test]
    fn a_vivante_driver_keeps_its_uniform_arrays() {
        assert_eq!(
            needs("Vivante Corporation", "Vivante GC7000UL"),
            [Workaround::KeepUniformArrays]
        );
    }

    #[test]
    fn a_version_is_read_from_mesa_alone() {
        for (text, version) in [
            ("OpenGL ES 3.1 Mesa 24.0.2", Some([24, 0, 2])),
            (
                "OpenGL ES 3.2 Mesa 27.0.0-devel (git-5cc8e63bf9)",
                Some([27, 0, 0]),
            ),
            ("OpenGL ES 3.2 Mesa 26.2", Some([26, 2, 0])),
            ("OpenGL ES 3.2 Mesa devel", None),
            ("OpenGL ES 3.1 V6.4.11.p4.1190909", None),
            ("", None),
        ] {
            assert_eq!(mesa_version(text), version, "{text}");
        }
    }
}
