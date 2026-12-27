//! An application's settings for driver workarounds reach each backend, and each
//! backend says what it decided.
//!
//! Which driver needs which is checked beside each backend's registry. These are
//! about a context on whatever device is here, so they ask for what the registry
//! would not do by itself. What each changes is checked beside each context.

use emblema_hal::workarounds::{Decision, Reason, Setting, Workaround, Workarounds, ENVIRONMENT};
use emblema_hal_gles::{DisplayTarget, GlesConfig, Validated as GlesValidated};
use emblema_hal_vulkan::{ContextConfig, VulkanContext};

fn of(decisions: &[Decision], workaround: Workaround) -> Decision {
    let found = decisions.iter().find(|d| d.workaround == workaround);
    *found.expect("the backend decides this workaround")
}

/// Set in the environment, the settings here would be overridden by it.
fn overridden() -> bool {
    let set = std::env::var_os(ENVIRONMENT).is_some();
    if set {
        eprintln!("skipping: {ENVIRONMENT} is set");
    }
    set
}

const BOTH: [(Setting, bool); 2] = [(Setting::On, true), (Setting::Off, false)];

#[test]
fn a_vulkan_context_does_as_it_is_told_and_says_so() {
    if overridden() {
        return;
    }
    let Ok(plain) = VulkanContext::with_config(ContextConfig::default()) else {
        eprintln!("skipping: no Vulkan device");
        return;
    };
    let known: Vec<_> = plain.workarounds().iter().map(|d| d.workaround).collect();
    drop(plain);
    for (setting, active) in BOTH {
        let mut workarounds = Workarounds::default();
        for &workaround in &known {
            workarounds = workarounds.set(workaround, setting);
        }
        let mut ctx = VulkanContext::with_config(ContextConfig {
            workarounds,
            ..Default::default()
        })
        .expect("a context");
        for again in [false, true] {
            if again {
                // The device made in place of a lost one is made the same way.
                ctx.recover().expect("recover");
            }
            for &workaround in &known {
                let decision = of(ctx.workarounds(), workaround);
                assert_eq!(
                    (decision.active, decision.reason),
                    (active, Reason::Application),
                    "{workaround}, recovered {again}"
                );
            }
            if active {
                assert!(!ctx.capabilities().advanced_blend, "recovered {again}");
                assert!(
                    !ctx.capabilities().gpu.subresource_load,
                    "recovered {again}"
                );
            }
        }
    }
}

#[test]
fn a_gles_context_does_as_it_is_told_and_says_so() {
    if overridden() {
        return;
    }
    let make = |workarounds| {
        GlesValidated::with_config(GlesConfig {
            target: DisplayTarget::Surfaceless,
            workarounds,
            ..Default::default()
        })
    };
    if let Err(e) = make(Workarounds::default()) {
        eprintln!("skipping: no GLES context: {e}");
        return;
    }
    for (setting, active) in BOTH {
        for workaround in [
            Workaround::AvoidAdvancedBlend,
            Workaround::KeepUniformArrays,
        ] {
            let ctx = make(Workarounds::default().set(workaround, setting)).expect("a context");
            let decision = of(ctx.workarounds(), workaround);
            assert_eq!(
                (decision.active, decision.reason),
                (active, Reason::Application),
                "{workaround}"
            );
            if active && workaround == Workaround::AvoidAdvancedBlend {
                assert!(!ctx.capabilities().advanced_blend);
            }
        }
    }
}
