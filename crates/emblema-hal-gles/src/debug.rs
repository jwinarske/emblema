//! Capturing driver diagnostics so tests can assert on them.
//!
//! The counterpart of the Vulkan backend's validation log, and here for the
//! same reason: a diagnostic that only reaches stderr is noticed when somebody
//! happens to look, and code that misuses the API can pass an entire suite
//! while appearing to work.
//!
//! What is available differs from Vulkan in kind. There is no layer to load —
//! `GL_KHR_debug` is the driver reporting on itself, which every GLES 3.2
//! implementation offers and Mesa implements well. It reports API errors,
//! undefined behavior, and portability problems, which is narrower than a
//! validation layer: it does not track object lifetimes or synchronization.
//! What it does cover is exactly what this backend is most likely to get
//! wrong, since GLES is a state machine and most mistakes here are a call made
//! with the wrong state bound.
//!
//! Messages are requested synchronously, so one arrives inside the call that
//! caused it rather than at some later flush. That costs time, which is why it
//! is off unless asked for, and it is what makes a captured message point at
//! the code responsible.

use std::sync::{Arc, Mutex};

/// One diagnostic from the driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugMessage {
    pub severity: DebugSeverity,
    /// The driver's message id, which identifies the diagnostic across runs.
    pub id: u32,
    pub message: String,
}

/// How serious the driver considers a message.
///
/// The same three levels the Vulkan side reports, mapped from `GL_DEBUG_SEVERITY_*`
/// so that a test asserting "no errors" means the same thing on both backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DebugSeverity {
    Info,
    Warning,
    Error,
}

impl DebugSeverity {
    /// Classify a `GL_DEBUG_SEVERITY_*` value.
    ///
    /// High is an error: the enumeration reserves it for API errors,
    /// undefined behavior, and other cases where the program is wrong rather
    /// than merely slow. Medium is a warning, which covers deprecation and
    /// portability. Low and notification are information.
    pub fn from_gl(severity: u32) -> Self {
        match severity {
            glow::DEBUG_SEVERITY_HIGH => Self::Error,
            glow::DEBUG_SEVERITY_MEDIUM => Self::Warning,
            _ => Self::Info,
        }
    }
}

/// What begins a message that is kept, at warning severity, in place of
/// the error the driver called it, followed by why and a closing `]`.
pub const EXCUSED: &str = "[not an error here: ";

/// The Adreno 640's renderer string, all of it.
const ADRENO_640: &str = "Adreno (TM) 640";

/// The VisionFive 2's GPU, as Imagination's driver names it, all of it.
const BXE_4_32: &str = "PowerVR B-Series BXE-4-32";

/// What the shader compiler on the BXE-4-32 says that is no error here, after
/// its "For Shader N, " and "WARNING: S:L: ", word for word: it stops there.
const BXE_4_32_WARNINGS: [&str; 2] = [
    "Interface block type in this shader",
    "Calls to any function that may require a gradient calculation inside a \
     conditional block may return undefined results",
];

/// What begins ANGLE's renderer string, before the device it runs on.
const ANGLE: &str = "ANGLE (";

/// What ANGLE says when pixels are read back, word for word.
const ANGLE_READ_PIXELS: &str = "GPU stall due to ReadPixels";

/// What ANGLE adds to a performance note it has given a few times already.
const ANGLE_LAST_TIME: &str = " (this message will no longer repeat)";

/// The renderers with a message excused, read once per context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Renderer {
    Angle,
    Adreno640,
    Bxe432,
    Other,
}

impl Renderer {
    fn of(name: &str) -> Self {
        match name {
            ADRENO_640 => Self::Adreno640,
            BXE_4_32 => Self::Bxe432,
            _ if name.starts_with(ANGLE) => Self::Angle,
            _ => Self::Other,
        }
    }
}

/// Whether `text` is one of the BXE-4-32 compiler's [`BXE_4_32_WARNINGS`], in
/// the form they take: "For Shader N, WARNING: S:L: " and the words, with or
/// without the newline they end with there.
fn is_bxe_4_32_warning(text: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let Some(rest) = text.strip_prefix("For Shader ") else {
        return false;
    };
    let Some((shader, rest)) = rest.split_once(", WARNING: ") else {
        return false;
    };
    let Some((place, words)) = rest.split_once(": ") else {
        return false;
    };
    let Some((string, line)) = place.split_once(':') else {
        return false;
    };
    digits(shader)
        && digits(string)
        && digits(line)
        && BXE_4_32_WARNINGS.contains(&words.strip_suffix('\n').unwrap_or(words))
}

/// The one message Qualcomm's driver on the Adreno 640 files as an error
/// that is not one, word for word: its `%p` is never filled in.
const ADRENO_640_PACKING: &str = "Packing allocations for resource %p";

/// A driver message as it is kept.
///
/// As the driver gave it, but for four, of three drivers. Qualcomm's GLES
/// driver on the Adreno 640 (measured on an SA8155P, compiler E031.40.08.02,
/// whose `GL_VERSION` is "OpenGL ES 3.2 " and names no driver version)
/// reports "Packing allocations for resource %p" at high severity, from
/// `GL_DEBUG_SOURCE_OTHER` with `GL_DEBUG_TYPE_PERFORMANCE`. A performance
/// note is not an API error or undefined behavior, which is what high
/// severity is for; every catalog scene drawn there drew right with it. It is
/// kept, as a warning whose text begins with [`EXCUSED`].
///
/// Imagination's GLES driver on the VisionFive 2's BXE-4-32 (`GL_VERSION`
/// "OpenGL ES 3.2 build 1.19@6345021", the newest in StarFive's driver
/// repository on 2026-12-08) files a shader compiler warning at high
/// severity, from `GL_DEBUG_SOURCE_SHADER_COMPILER` with
/// `GL_DEBUG_TYPE_OTHER`. It warns "Interface block type in this shader",
/// and no more, about `layout(blend_support_all_equations) out;`, the
/// declaration `GL_KHR_blend_equation_advanced` requires before a shader may
/// be blended by one of its equations (#428). Every legal spelling of it gets
/// that warning, and putting the qualifier on the output variable instead
/// fails to compile. The shader compiles, and `frame_loop`'s pixel checks
/// pass with it there. It is kept, as a warning whose text begins with
/// [`EXCUSED`].
///
/// The same compiler warns the same way that a "gradient calculation inside a
/// conditional block may return undefined results" (#621). It names the two
/// derivatives `sampled` in `solid.wgsl` takes under its test of the sampling
/// mode, in the image and mesh variants. They would be undefined where the
/// condition differed between the fragments of a draw, and it is read from
/// the paint, which does not: naga's uniformity analysis, which naga leaves
/// off for fragment shaders, passes the shader when it is turned on and made
/// to look at calls as well (2026-12-27). It says nothing for a shader changed
/// since, nor for a caller's own effect, which this driver compiles too: where
/// one has a derivative under a condition that does differ, the warning is
/// right, and excused all the same. Kept as the other is.
///
/// ANGLE on Vulkan (measured in the Android emulator, "ANGLE
/// 2.1.24303") reports "GPU stall due to ReadPixels" at high severity with
/// `GL_DEBUG_TYPE_PERFORMANCE` whenever pixels are read back, which a test does
/// to look at its picture. It is a note on speed, and the pictures were right.
/// It is kept, as a warning whose text begins with [`EXCUSED`].
///
/// Only there: the renderer must be that one exactly, so no other Adreno
/// or PowerVR is taken to have it without having been measured, and the
/// message must be that one from that source with that type. Anything else
/// at high severity, from these drivers too, is still an error.
fn kept(
    renderer: Renderer,
    source: u32,
    kind: u32,
    id: u32,
    severity: u32,
    text: &str,
) -> DebugMessage {
    if renderer == Renderer::Bxe432
        && source == glow::DEBUG_SOURCE_SHADER_COMPILER
        && kind == glow::DEBUG_TYPE_OTHER
        && severity == glow::DEBUG_SEVERITY_HIGH
        && is_bxe_4_32_warning(text)
    {
        return DebugMessage {
            severity: DebugSeverity::Warning,
            id,
            message: format!(
                "{EXCUSED}a shader compiler warning the BXE-4-32's driver filed at high severity] {text}"
            ),
        };
    }
    if renderer == Renderer::Adreno640
        && source == glow::DEBUG_SOURCE_OTHER
        && kind == glow::DEBUG_TYPE_PERFORMANCE
        && severity == glow::DEBUG_SEVERITY_HIGH
        && text == ADRENO_640_PACKING
    {
        return DebugMessage {
            severity: DebugSeverity::Warning,
            id,
            message: format!(
                "{EXCUSED}a performance note the Adreno 640's driver files at high severity] {text}"
            ),
        };
    }
    if renderer == Renderer::Angle
        && kind == glow::DEBUG_TYPE_PERFORMANCE
        && severity == glow::DEBUG_SEVERITY_HIGH
        && text.strip_suffix(ANGLE_LAST_TIME).unwrap_or(text) == ANGLE_READ_PIXELS
    {
        return DebugMessage {
            severity: DebugSeverity::Warning,
            id,
            message: format!("{EXCUSED}a performance note ANGLE files at high severity] {text}"),
        };
    }
    DebugMessage {
        severity: DebugSeverity::from_gl(severity),
        id,
        message: text.to_string(),
    }
}

/// Messages collected from the driver for the lifetime of a context.
#[derive(Debug, Default)]
pub struct DebugLog {
    messages: Mutex<Vec<DebugMessage>>,
}

impl DebugLog {
    pub fn record(&self, message: DebugMessage) {
        // A poisoned lock means a previous callback panicked. Dropping the
        // message beats panicking again inside a driver callback, where
        // unwinding across the boundary is undefined.
        if let Ok(mut guard) = self.messages.lock() {
            guard.push(message);
        }
    }

    pub fn messages(&self) -> Vec<DebugMessage> {
        self.messages.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Messages at error severity, which are the ones that fail a test.
    pub fn errors(&self) -> Vec<DebugMessage> {
        self.messages()
            .into_iter()
            .filter(|m| m.severity == DebugSeverity::Error)
            .collect()
    }

    pub fn is_clean(&self) -> bool {
        self.errors().is_empty()
    }
}

/// Turn on synchronous debug output and route it into `log`.
///
/// Returns false where the driver offers no debug output, which is not an
/// error: the context works, and what a caller loses is the checking rather
/// than the rendering.
///
/// # Safety
///
/// `gl` must be current on this thread.
pub unsafe fn install(gl: &mut glow::Context, log: Arc<DebugLog>) -> bool {
    // SAFETY: the caller guarantees what the `# Safety` note on this
    // function requires; every operation below needs exactly that and
    // nothing more.
    unsafe {
        use glow::HasContext as _;

        // Synchronous, so the callback runs inside the call that caused the
        // message. Without it the driver may batch, and a message that arrives
        // later names no useful place.
        gl.enable(glow::DEBUG_OUTPUT);
        gl.enable(glow::DEBUG_OUTPUT_SYNCHRONOUS);
        // Everything, then let the log filter. Asking the driver to drop
        // categories here would mean deciding what matters before seeing it.
        gl.debug_message_control(glow::DONT_CARE, glow::DONT_CARE, glow::DONT_CARE, &[], true);
        // Read once here, so the callback compares a value and not a string.
        let renderer = Renderer::of(&gl.get_parameter_string(glow::RENDERER));
        gl.debug_message_callback(move |source, kind, id, severity, text| {
            log.record(kept(renderer, source, kind, id, severity, text));
        });
        true
    }
}

/// A context that asserts the driver reported nothing when it goes out of scope.
///
/// The counterpart of the Vulkan backend's guard, and the same argument: a
/// context that turns diagnostics on and never reads them is indistinguishable
/// from one that left them off, and a check written out in every test is one
/// some test will be missing.
///
/// Derefs to the context, so code that takes a [`GlesContext`] is unchanged.
///
/// [`GlesContext`]: crate::GlesContext
pub struct Validated(std::mem::ManuallyDrop<crate::GlesContext>);

impl Validated {
    /// A context with debug output requested, or whatever went wrong instead.
    ///
    /// Panics where `EMBLEMA_WORKAROUNDS` can't be read. A test takes an error
    /// here for a missing device and skips, and a misspelled name would pass.
    /// The error is also reported on standard error, and is a panic where
    /// `EMBLEMA_REQUIRE_GLES=1` says there must be a device.
    pub fn new(target: crate::DisplayTarget) -> emblema_hal::Result<Self> {
        Self::with_config(crate::GlesConfig {
            target,
            ..Default::default()
        })
    }

    /// A context made from `config`, with the driver's messages captured
    /// whatever `config` says about it.
    pub fn with_config(config: crate::GlesConfig) -> emblema_hal::Result<Self> {
        emblema_hal::workarounds::Workarounds::from_environment().expect("EMBLEMA_WORKAROUNDS");
        crate::GlesContext::with_config(crate::GlesConfig {
            debug: true,
            ..config
        })
        .inspect_err(|e| report_missing(config.target, e))
        .map(|ctx| Self(std::mem::ManuallyDrop::new(ctx)))
    }

    /// The same, built without the capabilities named.
    ///
    /// The Vulkan backend's constructor of this name says what it is for. Here
    /// too the `Result` shape matches [`Self::new`], so a caller's skip line does
    /// not change.
    pub fn without(
        target: crate::DisplayTarget,
        withheld: impl Into<emblema_hal::Withheld>,
    ) -> emblema_hal::Result<Self> {
        Self::with_config(crate::GlesConfig {
            target,
            withheld: withheld.into(),
            ..Default::default()
        })
    }
}

/// Say that a test's GLES half did not run, where a passing run shows it.
///
/// A test takes the error for a machine with no GLES and passes, and the test
/// harness keeps what a passing test prints to itself. So the line goes to
/// standard error directly, once a process, and `EMBLEMA_REQUIRE_GLES=1` makes
/// it a failure for a run that is meant to have GLES. Only tests of GBM itself
/// ask for a GBM display, and its absence says nothing of the others.
fn report_missing(target: crate::DisplayTarget, error: &emblema_hal::Error) {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    if target == crate::DisplayTarget::Gbm {
        return;
    }
    let required = std::env::var_os("EMBLEMA_REQUIRE_GLES").is_some_and(|v| v == "1");
    assert!(
        !required,
        "EMBLEMA_REQUIRE_GLES is set and there is no GLES context on {target:?}: {error}"
    );
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        let _ = writeln!(
            std::io::stderr(),
            "GLES NOT TESTED: no context on {target:?} ({error})"
        );
    }
}

impl std::ops::Deref for Validated {
    type Target = crate::GlesContext;

    fn deref(&self) -> &crate::GlesContext {
        &self.0
    }
}

impl std::ops::DerefMut for Validated {
    fn deref_mut(&mut self) -> &mut crate::GlesContext {
        &mut self.0
    }
}

impl Drop for Validated {
    fn drop(&mut self) {
        // Dropped here rather than after this body, matching the other backend
        // and for a reason that holds on this one too. A context deletes its
        // program, its buffers and its placeholder while it is still current,
        // so an error raised by any of those reaches the debug callback -- and
        // a check written in the ordinary arrangement runs before all of it.
        //
        // What does not carry over is the fault that motivated it there. GL has
        // no object tracking, so nothing reports an object outliving its
        // context; destroying the EGL context releases what it owns and there
        // is no undefined behavior to report. This covers the deletions
        // themselves, which is less, and is what there is.
        let panicking = std::thread::panicking();
        let active = self.0.debug_active();
        let log = self.0.debug_log();
        // SAFETY: this is the only place the context is dropped, `Drop::drop`
        // runs once, and nothing reads the field afterward.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.0) };

        // A test that is already failing keeps its own message: panicking here
        // while the first panic unwinds aborts the process and loses it.
        if panicking {
            return;
        }
        if !active {
            eprintln!("skipping: this driver reports no diagnostics, so API use went unchecked");
            return;
        }
        let errors: Vec<_> = log
            .messages()
            .into_iter()
            .filter(|message| message.severity == DebugSeverity::Error)
            .collect();
        assert!(errors.is_empty(), "driver reported errors: {errors:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_angle_s_note_on_reading_pixels_is_excused_and_only_there() {
        let (api, perf, high) = (
            glow::DEBUG_SOURCE_API,
            glow::DEBUG_TYPE_PERFORMANCE,
            glow::DEBUG_SEVERITY_HIGH,
        );
        let angle = Renderer::of("ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device))");
        assert_eq!(angle, Renderer::Angle);
        let last = format!("{ANGLE_READ_PIXELS}{ANGLE_LAST_TIME}");
        for text in [ANGLE_READ_PIXELS, &last] {
            let excused = kept(angle, api, perf, 0, high, text);
            assert_eq!(excused.severity, DebugSeverity::Warning);
            assert!(excused.message.starts_with(EXCUSED) && excused.message.ends_with(text));
        }
        // Anywhere else, or anything else, is what the driver said.
        for (renderer, kind, text) in [
            (Renderer::Other, perf, ANGLE_READ_PIXELS),
            (Renderer::Adreno640, perf, ANGLE_READ_PIXELS),
            (angle, glow::DEBUG_TYPE_ERROR, ANGLE_READ_PIXELS),
            (angle, perf, "GPU stall due to something else"),
        ] {
            let message = kept(renderer, api, kind, 0, high, text);
            assert_eq!(
                message.severity,
                DebugSeverity::Error,
                "{renderer:?} {text}"
            );
        }
    }

    #[test]
    fn only_the_adreno_640_s_packing_note_is_excused_and_only_there() {
        let (other, perf, high) = (
            glow::DEBUG_SOURCE_OTHER,
            glow::DEBUG_TYPE_PERFORMANCE,
            glow::DEBUG_SEVERITY_HIGH,
        );
        let adreno = Renderer::Adreno640;
        let excused = kept(adreno, other, perf, 0x7fff_ffff, high, ADRENO_640_PACKING);
        assert_eq!(excused.severity, DebugSeverity::Warning);
        assert!(excused.message.starts_with(EXCUSED));
        assert!(excused.message.ends_with(ADRENO_640_PACKING));
        assert_eq!(excused.id, 0x7fff_ffff);
        // Anywhere else, or anything else, is what the driver said.
        for (renderer, source, kind, text) in [
            (Renderer::Other, other, perf, ADRENO_640_PACKING),
            (Renderer::Bxe432, other, perf, ADRENO_640_PACKING),
            (adreno, glow::DEBUG_SOURCE_API, perf, ADRENO_640_PACKING),
            (adreno, other, glow::DEBUG_TYPE_ERROR, ADRENO_640_PACKING),
            (
                adreno,
                other,
                perf,
                "Packing allocations for resource 0x1234",
            ),
            (adreno, other, perf, "GL_INVALID_OPERATION"),
        ] {
            let message = kept(renderer, source, kind, 1, high, text);
            assert_eq!(message.severity, DebugSeverity::Error, "{text}");
            assert_eq!(message.message, text);
        }
        // And a lower severity is not raised.
        let medium = kept(adreno, other, perf, 1, glow::DEBUG_SEVERITY_MEDIUM, "x");
        assert_eq!(medium.severity, DebugSeverity::Warning);
        assert_eq!(medium.message, "x");
    }

    #[test]
    fn only_two_warnings_of_the_bxe_4_32_s_are_excused_and_only_there() {
        let (compiler, other, high) = (
            glow::DEBUG_SOURCE_SHADER_COMPILER,
            glow::DEBUG_TYPE_OTHER,
            glow::DEBUG_SEVERITY_HIGH,
        );
        let bxe = Renderer::Bxe432;
        // As the board gave it, newline and all, and without the newline.
        for text in [
            "For Shader 6, WARNING: 0:3: Interface block type in this shader\n",
            "For Shader 36, WARNING: 0:4: Interface block type in this shader",
            "For Shader 51, WARNING: 0:222: Calls to any function that may require a \
             gradient calculation inside a conditional block may return undefined results\n",
        ] {
            let excused = kept(bxe, compiler, other, 0, high, text);
            assert_eq!(excused.severity, DebugSeverity::Warning, "{text}");
            assert!(excused.message.starts_with(EXCUSED));
            assert!(excused.message.ends_with(text));
        }
        let warning = "For Shader 6, WARNING: 0:3: Interface block type in this shader\n";
        // Anywhere else, or anything else, is what the driver said.
        for (renderer, source, kind, text) in [
            (Renderer::Other, compiler, other, warning),
            (Renderer::Adreno640, compiler, other, warning),
            (bxe, glow::DEBUG_SOURCE_API, other, warning),
            (bxe, compiler, glow::DEBUG_TYPE_ERROR, warning),
            (
                bxe,
                compiler,
                other,
                "For Shader 6, ERROR: 0:3: Interface block type in this shader\n",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader 6, WARNING: 0:3: Interface block type in this shader, and more",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader x, WARNING: 0:3: Interface block type in this shader",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader 6, WARNING: 0:3: something else",
            ),
            (bxe, compiler, other, "Interface block type in this shader"),
            (
                Renderer::Other,
                compiler,
                other,
                "For Shader 51, WARNING: 0:222: Calls to any function that may require a \
                 gradient calculation inside a conditional block may return undefined results\n",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader 51, WARNING: 0:222: Calls to any function that may require a \
                 gradient calculation inside a conditional block\n",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader 6, WARNING: 0:3: Interface block type in this shader\r\n",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader 6, WARNING: 0:3: Interface block type in this shader\n\n",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader , WARNING: 0:3: Interface block type in this shader",
            ),
            (
                bxe,
                compiler,
                other,
                "For Shader 6, WARNING: 0:3:4: Interface block type in this shader",
            ),
        ] {
            let message = kept(renderer, source, kind, 1, high, text);
            assert_eq!(message.severity, DebugSeverity::Error, "{text}");
            assert_eq!(message.message, text);
        }
        // And a lower severity is not raised.
        let medium = kept(
            bxe,
            compiler,
            other,
            1,
            glow::DEBUG_SEVERITY_MEDIUM,
            warning,
        );
        assert_eq!(medium.severity, DebugSeverity::Warning);
        assert_eq!(medium.message, warning);
        assert_eq!(Renderer::of(BXE_4_32), bxe);
        assert_eq!(
            Renderer::of("PowerVR B-Series BXE-4-32 MC1"),
            Renderer::Other
        );
    }

    #[test]
    fn severity_maps_the_way_the_vulkan_side_does() {
        // The two backends' logs are read by the same kind of assertion, so a
        // level that meant something different on each would make "no errors"
        // two different claims.
        assert_eq!(
            DebugSeverity::from_gl(glow::DEBUG_SEVERITY_HIGH),
            DebugSeverity::Error
        );
        assert_eq!(
            DebugSeverity::from_gl(glow::DEBUG_SEVERITY_MEDIUM),
            DebugSeverity::Warning
        );
        assert_eq!(
            DebugSeverity::from_gl(glow::DEBUG_SEVERITY_LOW),
            DebugSeverity::Info
        );
        assert_eq!(
            DebugSeverity::from_gl(glow::DEBUG_SEVERITY_NOTIFICATION),
            DebugSeverity::Info
        );
    }

    #[test]
    fn a_log_reports_only_errors_as_unclean() {
        let log = DebugLog::default();
        log.record(DebugMessage {
            severity: DebugSeverity::Warning,
            id: 1,
            message: "deprecated".into(),
        });
        assert!(log.is_clean(), "a warning is not a failure");
        log.record(DebugMessage {
            severity: DebugSeverity::Error,
            id: 2,
            message: "invalid operation".into(),
        });
        assert!(!log.is_clean());
        assert_eq!(log.errors().len(), 1);
        assert_eq!(log.messages().len(), 2);
    }
}
