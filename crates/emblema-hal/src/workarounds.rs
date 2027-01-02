//! What a backend does differently because a driver is wrong, and how an
//! application says otherwise.
//!
//! Each [`Workaround`] has a name and changes one thing. A backend keeps a
//! registry of [`Rule`]s, each saying which driver needs which workaround and up
//! to which version, and that decides by default. Drivers change, and a registry
//! knows only those somebody measured, so an application can set any of them on
//! or off for its own device with [`Workarounds`], without waiting for a release
//! of this library.
//!
//! In order, the last that says anything deciding:
//!
//! 1. the registry;
//! 2. the application, in the backend's configuration;
//! 3. [`ENVIRONMENT`], for testing a device without building again.
//!
//! What was decided for a context, and by which of these, is in the
//! [`Decision`]s it reports.
//!
//! Nothing here reads a file. An application with a configuration of its own can
//! keep the names in it and hand them to [`Workarounds::parse`].

use crate::{Error, Result};

/// The environment variable read when a context is made:
/// `EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off,sample-destination=on`.
///
/// It overrides the application. A name or a setting it does not know fails the
/// making of the context, so that a misspelled one is not a measurement of
/// nothing. A program that takes such a failure for a missing device can ask
/// [`Workarounds::from_environment`] first.
pub const ENVIRONMENT: &str = "EMBLEMA_WORKAROUNDS";

/// One thing a backend does differently for a driver that is wrong.
///
/// Set off on a driver that needs it, one leaves the driver to draw wrong, or
/// worse where it says so. Set on where it is not needed, one costs or refuses
/// what it says and draws the same picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Workaround {
    /// Do without the device's own advanced blend modes, leaving
    /// [`Capabilities::advanced_blend`](crate::Capabilities::advanced_blend)
    /// false. A canvas that blends them in the shader then does; another is
    /// refused them. Both backends.
    AvoidAdvancedBlend,
    /// Report that a pass cannot begin with the contents of an attachment that
    /// is not its texture's first level and slice. Vulkan.
    RefuseSubresourceLoads,
    /// Record a barrier still pending at the end of a submission again in the
    /// next one. Costs a barrier a command buffer. Vulkan, for the `gpu` module.
    RepeatPendingBarriers,
    /// Refuse a draw with a stencil write mask that is not all ones. Vulkan, for
    /// the `gpu` module. Where it is off the device is measured the first time a
    /// draw needs to know, and the draw is refused if the device has the fault.
    RefuseStencilWriteMasks,
    /// Refuse a draw whose two faces have different stencil write masks. Vulkan,
    /// for the `gpu` module. Measured where it is off, as for
    /// [`Self::RefuseStencilWriteMasks`].
    RefuseSeparateStencilWriteMasks,
    /// Refuse a vertex stage that reads a texture which can be drawn into.
    /// Vulkan, for the `gpu` module.
    ///
    /// **Set off on a driver that needs it, the driver crashes the process.**
    RefuseVertexReadsOfTargets,
    /// Sample the destination an advanced mode blends against in the shader,
    /// rather than fetch it. A sampled read may be a rounding step off. Vulkan.
    SampleDestination,
    /// Refuse to draw into an imported dma-buf. Vulkan.
    RefuseDrawsIntoImports,
    /// Keep every array of a runtime program's uniform block in use, whatever
    /// the program reads of it, and draw one color with the core shader and not
    /// its own, which reads a part of one. GLES. Refuses a program whose source
    /// it cannot rewrite for that, one using a name that begins `emblema_`
    /// among them.
    ///
    /// **Set off on a driver that needs it, the driver writes outside its own
    /// memory.**
    KeepUniformArrays,
    /// Leave
    /// [`Capabilities::mixed_blend_factors`](crate::Capabilities::mixed_blend_factors)
    /// false, so that a canvas told of it blends the modes with such factors in
    /// the shader. Both backends.
    AvoidMixedBlendFactors,
    /// Draw a clip's mask, which only steps the stencil, with the core shader's
    /// fragment stage, whose color is not kept. Costs a tiling GPU the shading
    /// of what the masks cover. Vulkan.
    ///
    /// **Set off on a driver that needs it, the driver crashes the process or
    /// leaves pixels clipped that should not be.**
    ShadeStencilMasks,
    /// Record a copy into a part of a large texture, of pixels or of another
    /// texture, in two where the part is made of whole tiles of the GPU's.
    /// Costs a second copy. One between compressed textures is recorded in
    /// parts whose sides are powers of two, in blocks: a few for sides that
    /// are nearly one, and some hundred at the most. Refused is a single texel
    /// or block for the last corner of a texture, where that begins on a tile,
    /// and a part of a compressed texture, from another, that takes in a block
    /// its edge cuts short. Vulkan.
    ///
    /// **Set off on a driver that needs it, such a copy can wipe or write over
    /// what lies beside it.**
    SplitCopiesOntoTiles,
    /// Hand what goes to the GPU together over in several submissions, each of
    /// a few passes, where it is more than that. Costs a submission for each,
    /// which the count of them leaves out, and where the driver waits in one
    /// for the one before, as Mesa's for PowerVR does, the caller waits for all
    /// but the last. Where one of them is refused those before it have been
    /// drawn. What the `gpu` module submits stays whole. Vulkan.
    ///
    /// **Set off on a driver that needs it, the GPU can be reset in the middle
    /// of a frame of many passes, and parts of the picture be missing.**
    SplitLongSubmissions,
    /// Take the largest swapchain a surface reports to be the largest image the
    /// device makes, where the surface leaves its size to the swapchain. The
    /// validation layer reports a swapchain over what the surface said, and set on
    /// for a surface that is right about it, one can be asked for that is not
    /// allowed. Vulkan.
    IgnoreSurfaceSizeLimit,
}

impl Workaround {
    /// Every one, in the order of their bits in [`Workarounds`].
    pub const ALL: &'static [Self] = &[
        Self::AvoidAdvancedBlend,
        Self::RefuseSubresourceLoads,
        Self::RepeatPendingBarriers,
        Self::RefuseStencilWriteMasks,
        Self::RefuseSeparateStencilWriteMasks,
        Self::RefuseVertexReadsOfTargets,
        Self::SampleDestination,
        Self::RefuseDrawsIntoImports,
        Self::KeepUniformArrays,
        Self::AvoidMixedBlendFactors,
        Self::ShadeStencilMasks,
        Self::SplitCopiesOntoTiles,
        Self::SplitLongSubmissions,
        Self::IgnoreSurfaceSizeLimit,
    ];

    /// The name a configuration calls it by, which does not change.
    pub const fn name(self) -> &'static str {
        match self {
            Self::AvoidAdvancedBlend => "avoid-advanced-blend",
            Self::RefuseSubresourceLoads => "refuse-subresource-loads",
            Self::RepeatPendingBarriers => "repeat-pending-barriers",
            Self::RefuseStencilWriteMasks => "refuse-stencil-write-masks",
            Self::RefuseSeparateStencilWriteMasks => "refuse-separate-stencil-write-masks",
            Self::RefuseVertexReadsOfTargets => "refuse-vertex-reads-of-targets",
            Self::SampleDestination => "sample-destination",
            Self::RefuseDrawsIntoImports => "refuse-draws-into-imports",
            Self::KeepUniformArrays => "keep-uniform-arrays",
            Self::AvoidMixedBlendFactors => "avoid-mixed-blend-factors",
            Self::ShadeStencilMasks => "shade-stencil-masks",
            Self::SplitCopiesOntoTiles => "split-copies-onto-tiles",
            Self::SplitLongSubmissions => "split-long-submissions",
            Self::IgnoreSurfaceSizeLimit => "ignore-surface-size-limit",
        }
    }

    /// The one called `name`.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|w| w.name() == name)
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

impl std::fmt::Display for Workaround {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// What to do about one workaround.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Setting {
    /// As the registry says for this driver.
    #[default]
    Auto,
    /// On, whatever the driver.
    On,
    /// Off, whatever the driver.
    Off,
}

/// A setting for each workaround, every one [`Setting::Auto`] by default.
///
/// One set serves both backends: a workaround the backend in use does not have
/// is passed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Workarounds {
    on: u32,
    off: u32,
}

impl Workarounds {
    /// The same, with one set.
    #[must_use]
    pub const fn set(self, workaround: Workaround, setting: Setting) -> Self {
        let bit = workaround.bit();
        let (on, off) = (self.on & !bit, self.off & !bit);
        match setting {
            Setting::Auto => Self { on, off },
            Setting::On => Self { on: on | bit, off },
            Setting::Off => Self { on, off: off | bit },
        }
    }

    /// What one is set to.
    pub const fn get(self, workaround: Workaround) -> Setting {
        let bit = workaround.bit();
        if self.on & bit != 0 {
            Setting::On
        } else if self.off & bit != 0 {
            Setting::Off
        } else {
            Setting::Auto
        }
    }

    /// From text: `name=on`, `name=off` or `name=auto`, separated by commas,
    /// the later of two for one name holding. Spaces around any part are
    /// ignored, and so is an empty part.
    ///
    /// An error names what it does not know. An application that has to accept
    /// the names of a later version can parse each part by itself.
    pub fn parse(text: &str) -> Result<Self> {
        let wrong = |detail: String| Error::Backend {
            backend: "workarounds",
            detail,
        };
        let mut all = Self::default();
        for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (name, setting) = part
                .split_once('=')
                .ok_or_else(|| wrong(format!("{part:?} is not name=on, name=off or name=auto")))?;
            let (name, setting) = (name.trim(), setting.trim());
            let workaround = Workaround::named(name).ok_or_else(|| {
                let known: Vec<_> = Workaround::ALL.iter().map(|w| w.name()).collect();
                let known = known.join(", ");
                wrong(format!(
                    "no workaround is called {name:?}; there are {known}"
                ))
            })?;
            let setting = match setting {
                "on" => Setting::On,
                "off" => Setting::Off,
                "auto" => Setting::Auto,
                other => {
                    return Err(wrong(format!(
                        "{name} is set to {other:?}, not on, off or auto"
                    )))
                }
            };
            all = all.set(workaround, setting);
        }
        Ok(all)
    }

    /// [`Self::parse`] for what the variable holds: an error names the variable,
    /// to tell it from one in the application's own configuration.
    fn from_variable(text: &str) -> Result<Self> {
        Self::parse(text).map_err(|error| match error {
            Error::Backend { detail, .. } => Error::Backend {
                backend: ENVIRONMENT,
                detail,
            },
            other => other,
        })
    }

    /// What [`ENVIRONMENT`] says; nothing where it is not set.
    pub fn from_environment() -> Result<Self> {
        match std::env::var(ENVIRONMENT) {
            Ok(text) => Self::from_variable(&text),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            Err(std::env::VarError::NotUnicode(_)) => Err(Error::Backend {
                backend: ENVIRONMENT,
                detail: "not text".into(),
            }),
        }
    }
}

/// Which versions of a driver a rule is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versions {
    /// All of them: no version is known to be right. A later one is taken to be
    /// wrong as well until somebody measures it, which suits a workaround that
    /// costs little.
    All,
    /// Up to and with this one, the latest measured to be wrong. Later ones are
    /// taken to be right, and a test says so where one is not.
    UpTo([u32; 3]),
}

/// One entry of a backend's registry: a driver, as a backend describes one in
/// `D`, and a workaround it needs.
pub struct Rule<D: 'static> {
    pub workaround: Workaround,
    /// The driver, in words, for whoever reads what was decided.
    pub driver: &'static str,
    pub applies: fn(&D) -> bool,
    pub versions: Versions,
}

/// Why a workaround is on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    /// No rule names this driver.
    NotNeeded,
    /// The registry has this driver, named here, as needing it.
    Driver(&'static str),
    /// The registry has this driver, named here, as needing it up to an earlier
    /// version than this.
    LaterVersion(&'static str),
    /// The application set it.
    Application,
    /// [`ENVIRONMENT`] set it.
    Environment,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotNeeded => f.write_str("no rule for this driver"),
            Self::Driver(driver) => write!(f, "needed on {driver}"),
            Self::LaterVersion(driver) => {
                write!(f, "needed on {driver}, of earlier versions than this")
            }
            Self::Application => f.write_str("set by the application"),
            Self::Environment => write!(f, "set by {ENVIRONMENT}"),
        }
    }
}

/// What was decided about one workaround for one context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Decision {
    pub workaround: Workaround,
    pub active: bool,
    pub reason: Reason,
}

impl std::fmt::Display for Decision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = if self.active { "on" } else { "off" };
        write!(f, "{} {state}: {}", self.workaround, self.reason)
    }
}

/// Decide each of `known`, the workarounds a backend has, for `driver`.
///
/// A driver whose `version` is not known is taken to be one a rule covers. Of
/// several rules for one workaround, any that holds is enough.
pub fn decide<D>(
    known: &[Workaround],
    rules: &[Rule<D>],
    driver: &D,
    version: Option<[u32; 3]>,
    application: Workarounds,
    environment: Workarounds,
) -> Vec<Decision> {
    let by_registry = |workaround| {
        let mut reason = Reason::NotNeeded;
        for rule in rules {
            if rule.workaround != workaround || !(rule.applies)(driver) {
                continue;
            }
            let covered = match (rule.versions, version) {
                (Versions::UpTo(last), Some(version)) => version <= last,
                (Versions::All, _) | (_, None) => true,
            };
            if covered {
                return (true, Reason::Driver(rule.driver));
            }
            reason = Reason::LaterVersion(rule.driver);
        }
        (false, reason)
    };
    known
        .iter()
        .map(|&workaround| {
            let set = |by: Workarounds, reason| match by.get(workaround) {
                Setting::Auto => None,
                Setting::On => Some((true, reason)),
                Setting::Off => Some((false, reason)),
            };
            let (active, reason) = set(environment, Reason::Environment)
                .or_else(|| set(application, Reason::Application))
                .unwrap_or_else(|| by_registry(workaround));
            Decision {
                workaround,
                active,
                reason,
            }
        })
        .collect()
}

/// Whether `decisions` have `workaround` on. One that is not among them is off.
pub fn is_active(decisions: &[Decision], workaround: Workaround) -> bool {
    decisions
        .iter()
        .any(|d| d.workaround == workaround && d.active)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: [Rule<&str>; 3] = [
        Rule {
            workaround: Workaround::SampleDestination,
            driver: "Old",
            applies: |d| *d == "old",
            versions: Versions::UpTo([6, 4, 11]),
        },
        Rule {
            workaround: Workaround::AvoidAdvancedBlend,
            driver: "Old, again",
            applies: |d| *d == "old",
            versions: Versions::UpTo([1, 0, 0]),
        },
        Rule {
            workaround: Workaround::AvoidAdvancedBlend,
            driver: "Any old",
            applies: |d| *d == "old",
            versions: Versions::All,
        },
    ];

    fn one(
        workaround: Workaround,
        driver: &'static str,
        version: Option<[u32; 3]>,
        application: &str,
        environment: &str,
    ) -> (bool, Reason) {
        let decided = decide(
            Workaround::ALL,
            &RULES,
            &driver,
            version,
            Workarounds::parse(application).expect("application"),
            Workarounds::parse(environment).expect("environment"),
        );
        assert_eq!(decided.len(), Workaround::ALL.len());
        let of = decided.iter().find(|d| d.workaround == workaround);
        let of = of.expect("every one is decided");
        assert_eq!(is_active(&decided, workaround), of.active);
        (of.active, of.reason)
    }

    #[test]
    fn a_rule_holds_for_its_driver_up_to_its_version() {
        let sample = |driver, version| one(Workaround::SampleDestination, driver, version, "", "");
        assert_eq!(sample("new", None), (false, Reason::NotNeeded));
        for version in [[6, 4, 11], [6, 4, 2], [5, 99, 99]] {
            assert_eq!(
                sample("old", Some(version)),
                (true, Reason::Driver("Old")),
                "{version:?}"
            );
        }
        for version in [[6, 4, 12], [6, 5, 0], [7, 0, 0]] {
            assert_eq!(
                sample("old", Some(version)),
                (false, Reason::LaterVersion("Old")),
                "{version:?}"
            );
        }
        // Not known: taken to be wrong, since a refusal is plain to see and a
        // wrong picture may not be.
        assert_eq!(sample("old", None), (true, Reason::Driver("Old")));
    }

    #[test]
    fn any_rule_that_holds_is_enough() {
        assert_eq!(
            one(
                Workaround::AvoidAdvancedBlend,
                "old",
                Some([9, 0, 0]),
                "",
                ""
            ),
            (true, Reason::Driver("Any old"))
        );
    }

    #[test]
    fn the_application_overrides_the_registry_and_the_environment_overrides_both() {
        let w = Workaround::SampleDestination;
        let old = Some([6, 0, 0]);
        let off = "sample-destination=off";
        let on = "sample-destination=on";
        assert_eq!(one(w, "old", old, off, ""), (false, Reason::Application));
        assert_eq!(one(w, "new", old, on, ""), (true, Reason::Application));
        assert_eq!(one(w, "old", old, off, on), (true, Reason::Environment));
        assert_eq!(one(w, "old", old, "", off), (false, Reason::Environment));
        // Auto in one leaves it to the one before.
        let auto = "sample-destination=auto";
        assert_eq!(one(w, "old", old, off, auto), (false, Reason::Application));
        assert_eq!(one(w, "old", old, auto, ""), (true, Reason::Driver("Old")));
    }

    #[test]
    fn every_name_reads_back_and_no_two_share_one() {
        for (at, workaround) in Workaround::ALL.iter().copied().enumerate() {
            assert_eq!(workaround as usize, at, "ALL is in the order of the bits");
            assert_eq!(Workaround::named(workaround.name()), Some(workaround));
            for (text, setting) in [("on", Setting::On), ("off", Setting::Off)] {
                let only = Workarounds::parse(&format!("{workaround}={text}")).expect("parse");
                for &other in Workaround::ALL {
                    let want = if other == workaround {
                        setting
                    } else {
                        Setting::Auto
                    };
                    assert_eq!(only.get(other), want, "{workaround}, {other}");
                }
                assert_eq!(
                    only.set(workaround, Setting::Auto),
                    Workarounds::default(),
                    "{workaround}"
                );
            }
        }
    }

    #[test]
    fn text_is_read_loosely_where_it_is_plain_and_refused_where_it_is_not() {
        let read = Workarounds::parse(
            " sample-destination = on ,, avoid-advanced-blend=on,avoid-advanced-blend=off,",
        )
        .expect("parse");
        assert_eq!(read.get(Workaround::SampleDestination), Setting::On);
        assert_eq!(read.get(Workaround::AvoidAdvancedBlend), Setting::Off);
        assert_eq!(
            Workarounds::parse("").expect("empty"),
            Workarounds::default()
        );
        for (text, named) in [
            ("sample-destinaton=on", "sample-destinaton"),
            ("sample-destination", "sample-destination"),
            ("sample-destination=yes", "yes"),
            ("Sample-Destination=on", "Sample-Destination"),
        ] {
            let error = Workarounds::parse(text).expect_err("refused").to_string();
            assert!(error.contains(named), "{text}: {error}");
            assert!(!error.contains(ENVIRONMENT), "{text}: {error}");
            let error = Workarounds::from_variable(text)
                .expect_err("refused")
                .to_string();
            assert!(error.contains(named), "{text}: {error}");
            assert!(error.contains(ENVIRONMENT), "{text}: {error}");
        }
    }
}
