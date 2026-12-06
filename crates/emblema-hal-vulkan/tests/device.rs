//! Device bring-up against whatever drivers this machine has.
//!
//! These tests need a Vulkan loader and at least one device. Where neither
//! exists they fail, unless the run says this machine has no Vulkan by
//! setting `EMBLEMA_NO_VULKAN`: they used to skip, and a run whose every
//! context failed then passed having tested nothing (#331). `common` has it.

mod common;

use emblema_hal::Capability;
use emblema_hal_vulkan::Validated;
use emblema_hal_vulkan::{ApiVersion, DevicePreference};

/// Create a context, or `None` where [`common::unmade`] skips.
fn context(preference: DevicePreference) -> Option<Validated> {
    match Validated::new(preference) {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            common::unmade(preference, e);
            None
        }
    }
}

/// lavapipe, Mesa's software rasterizer, which the positive controls here are
/// written against: it offers every extension and the newest version, so a
/// feature it reports confirms the reporting rather than two falses agreeing.
/// Keyed on the device name rather than `Capabilities::software`, because
/// another software rasterizer -- WARP through Dozen on Windows -- is software
/// too and need not offer the same set, which is its answer to measure and not
/// a failure of these tests.
fn is_lavapipe(device_name: &str) -> bool {
    device_name.contains("llvmpipe")
}

#[test]
fn a_context_reports_coherent_capabilities() {
    let Some(ctx) = context(DevicePreference::Auto) else {
        return;
    };
    let caps = ctx.capabilities();
    eprintln!("device: {} ({})", caps.device_name, caps.driver_name);

    assert!(
        !caps.device_name.is_empty(),
        "a device that cannot name itself makes every report fingerprint useless"
    );
    assert!(
        caps.max_texture_size >= 4096,
        "got {}",
        caps.max_texture_size
    );

    // Single-sampled rendering is universally supported; a device reporting
    // otherwise has a mask decoded wrong.
    assert!(caps.sample_counts.supports(1));
    assert!(caps.sample_counts.max() >= 1);
    assert!(caps.sample_counts.max().is_power_of_two());
}

/// Every Vulkan device has a device-local heap: the specification requires
/// at least one. Its size is what the driver reports, which no test here can
/// know, so only that it is there and plausible is asserted.
#[test]
fn a_device_reports_its_largest_device_local_heap() {
    let Some(ctx) = context(DevicePreference::Auto) else {
        return;
    };
    let caps = ctx.capabilities();
    let bytes = caps.gpu.device_local_memory;
    eprintln!(
        "  {}: largest device-local heap {bytes} bytes ({:.2} GiB)",
        caps.device_name,
        bytes as f64 / f64::from(1u32 << 30)
    );
    assert!(
        bytes >= 16 << 20,
        "{} reports a largest device-local heap of {bytes} bytes",
        caps.device_name
    );
}

#[test]
fn capability_flags_are_internally_consistent() {
    let Some(ctx) = context(DevicePreference::Auto) else {
        return;
    };
    let caps = ctx.capabilities();

    // Self-allocated scanout requires both export and explicit modifiers.
    // Reporting the composite true while a component is false would send the
    // presentation layer down a path the driver cannot support.
    if caps.dma_buf.can_allocate_scanout() {
        assert!(caps.dma_buf.export);
        assert!(caps.dma_buf.modifiers);
    }

    // The extension backing each flag must actually have been enabled, or the
    // flag is a promise the device cannot keep.
    // Export is a semaphore operation and import is a fence one, so the two
    // flags come from different extensions rather than one covering both.
    //
    // An implication and not an equality. These two stopped being equalities
    // when they stopped being read off the extension list: the device is asked
    // whether it exports a `SYNC_FD` as well, and a GC7000UL enables
    // `VK_KHR_external_semaphore_fd` while exporting nothing. Asserting the
    // converse made that device fail a test about our own consistency.
    //
    // What the equality also caught, and this does not, is a device query that
    // regressed to false everywhere -- every test in `sync.rs` would skip and
    // nothing would fail. `a_device_that_cannot_export_a_sync_file_really_cannot`
    // closes that from the other side.
    assert!(
        !caps.sync.export_sync_file || ctx.has_extension("VK_KHR_external_semaphore_fd"),
        "the capability exports a sync_file without the extension that backs it"
    );
    assert!(
        !caps.sync.import_sync_file || ctx.has_extension("VK_KHR_external_fence_fd"),
        "the capability imports a sync_file without the extension that backs it"
    );
    assert_eq!(
        caps.dma_buf.modifiers,
        ctx.has_extension("VK_EXT_image_drm_format_modifier")
    );
}

/// The two `sync_file` flags say what the device says, not what its extension
/// list says.
///
/// This is the assertion the pair above gave up. They used to be equalities
/// against `has_extension`, which is wrong in one direction -- a GC7000UL
/// enables `VK_KHR_external_semaphore_fd` and exports nothing -- so they are
/// implications now, and an implication cannot catch a device query that
/// regressed to false everywhere. Every test in `sync.rs` skips on a false
/// flag, so that regression would be silent.
///
/// Asking Vulkan again, here, is what catches it: a second instance, the same
/// physical device found by its UUID, and the same two-part question the
/// capability asks. The flag has to equal the extension *and* the device's own
/// answer, which is the real rule and is stronger than either equality was.
#[test]
fn the_sync_flags_say_what_the_device_says() {
    let Some(ctx) = context(DevicePreference::Auto) else {
        return;
    };
    let caps = ctx.capabilities();
    let uuid = ctx.device_uuid();

    // SAFETY: the loader, instance and every chained structure below outlive
    // the calls they are passed to, and the instance is destroyed at the end.
    unsafe {
        let Ok(entry) = ash::Entry::load() else {
            eprintln!("skipping: no Vulkan loader");
            return;
        };
        let app = ash::vk::ApplicationInfo::default().api_version(ash::vk::API_VERSION_1_1);
        let instance = entry
            .create_instance(
                &ash::vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )
            .expect("create_instance");

        let same = instance
            .enumerate_physical_devices()
            .expect("enumerate_physical_devices")
            .into_iter()
            .find(|pd| {
                let mut id = ash::vk::PhysicalDeviceIDProperties::default();
                let mut p = ash::vk::PhysicalDeviceProperties2::default().push_next(&mut id);
                instance.get_physical_device_properties2(*pd, &mut p);
                id.device_uuid == uuid
            });
        let Some(pd) = same else {
            // A loader that hands a second instance a different set of devices
            // is a thing that happens; there is nothing to compare against.
            eprintln!("skipping: the context's device is not in a second instance");
            instance.destroy_instance(None);
            return;
        };

        let semaphore_info = ash::vk::PhysicalDeviceExternalSemaphoreInfo::default()
            .handle_type(ash::vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let mut semaphore = ash::vk::ExternalSemaphoreProperties::default();
        instance.get_physical_device_external_semaphore_properties(
            pd,
            &semaphore_info,
            &mut semaphore,
        );
        let device_exports = semaphore
            .external_semaphore_features
            .contains(ash::vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
            && semaphore
                .compatible_handle_types
                .contains(ash::vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);

        let fence_info = ash::vk::PhysicalDeviceExternalFenceInfo::default()
            .handle_type(ash::vk::ExternalFenceHandleTypeFlags::SYNC_FD);
        let mut fence = ash::vk::ExternalFenceProperties::default();
        instance.get_physical_device_external_fence_properties(pd, &fence_info, &mut fence);
        let device_imports = fence
            .external_fence_features
            .contains(ash::vk::ExternalFenceFeatureFlags::IMPORTABLE)
            && fence
                .compatible_handle_types
                .contains(ash::vk::ExternalFenceHandleTypeFlags::SYNC_FD);

        instance.destroy_instance(None);

        assert_eq!(
            caps.sync.export_sync_file,
            ctx.has_extension("VK_KHR_external_semaphore_fd") && device_exports,
            "export_sync_file disagrees with the device: extension {}, device {device_exports}",
            ctx.has_extension("VK_KHR_external_semaphore_fd")
        );
        assert_eq!(
            caps.sync.import_sync_file,
            ctx.has_extension("VK_KHR_external_fence_fd") && device_imports,
            "import_sync_file disagrees with the device: extension {}, device {device_imports}",
            ctx.has_extension("VK_KHR_external_fence_fd")
        );
    }
}

/// Withholding advanced blending produces a device that has not got the
/// extension, rather than one that has it and says otherwise.
///
/// This is the assertion the mechanism exists to earn. `Capabilities` already has
/// unit tests for the refusal itself, against a hand-built value, so a test here
/// that only checked the capability reads false would prove nothing those do not.
/// What cannot be reached from a synthesized `Capabilities` is whether the *device*
/// was built without the thing -- and that is what makes the refusal the real one
/// rather than a flag disagreeing with its driver.
///
/// It is also the guard against a later simplification. Clearing the field after
/// detection would satisfy every other assertion in this file and would leave
/// `enabled_extensions` saying the device has an extension the capability denies.
/// Some paths read that set instead of the capability, so the two must agree.
#[test]
fn withholding_advanced_blend_leaves_the_extension_out_of_the_device() {
    const EXTENSION: &str = "VK_EXT_blend_operation_advanced";

    // Whichever device here has the thing, rather than whichever one is
    // preferred. Asking only `Auto` is how the test this mechanism replaces came
    // to run nowhere: on this machine the preferred device reports no advanced
    // blending and the software one does, so a search finds a device to withhold
    // from where a preference finds none. The same mistake, caught in the test
    // written to fix it.
    let capable = [DevicePreference::Auto, DevicePreference::Software]
        .into_iter()
        .find(|preference| {
            Validated::new(*preference)
                .map(|ctx| {
                    let has = ctx.capabilities().advanced_blend;
                    // The positive control, and not decoration: without it a
                    // later reading cannot tell a working restriction from a
                    // device that never had the extension.
                    assert!(
                        !has || ctx.has_extension(EXTENSION),
                        "a device reports advanced blending without the extension"
                    );
                    has
                })
                .unwrap_or(false)
        });
    let Some(preference) = capable else {
        eprintln!("skipping: no device here has advanced blending to withhold");
        return;
    };

    let restricted = Validated::without(preference, Capability::AdvancedBlend)
        .expect("a device that was just created can be created again");
    assert!(
        !restricted.capabilities().advanced_blend,
        "advanced blending survived being withheld"
    );
    assert!(
        !restricted.has_extension(EXTENSION),
        "the capability reads false while the extension is still enabled, so the \
         device and what it says about itself disagree"
    );
}

/// A restricted device still reports flags that match its own extensions.
///
/// The same three pairs the test above this file's middle asserts for an ordinary
/// device, re-run against a restricted one. That makes the argument for taking the
/// extension out -- rather than overruling the answer afterwards -- an executable
/// claim rather than a paragraph in a commit message.
#[test]
fn a_restricted_device_reports_flags_that_match_its_extensions() {
    let ctx = match Validated::without(DevicePreference::Auto, Capability::AdvancedBlend) {
        Ok(ctx) => ctx,
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            return;
        }
    };
    // Withholding something the device never had is a no-op, which is exactly
    // what makes this safe to run on any device: the pairs below hold either way.
    let caps = ctx.capabilities();

    // Implications, for the reason the test above gives at length. The
    // modifier pair below stays an equality: that flag is the extension and
    // nothing else, so the equality is the claim.
    assert!(
        !caps.sync.export_sync_file || ctx.has_extension("VK_KHR_external_semaphore_fd"),
        "the capability exports a sync_file without the extension that backs it"
    );
    assert!(
        !caps.sync.import_sync_file || ctx.has_extension("VK_KHR_external_fence_fd"),
        "the capability imports a sync_file without the extension that backs it"
    );
    assert_eq!(
        caps.dma_buf.modifiers,
        ctx.has_extension("VK_EXT_image_drm_format_modifier")
    );

    // And the withholding reached nothing it was not asked to reach. A
    // subtraction that took a dependency with it would show up here.
    assert!(
        ctx.has_extension("VK_KHR_swapchain") || is_lavapipe(&caps.device_name),
        "withholding advanced blending cost the swapchain extension"
    );
}

#[test]
fn scanout_and_explicit_sync_are_reported_independently() {
    let Some(ctx) = context(DevicePreference::Auto) else {
        return;
    };
    let caps = ctx.capabilities();
    eprintln!(
        "scanout={} explicit_sync={} import={} export={} modifiers={}",
        caps.supports_scanout(),
        caps.sync.supports_explicit_scanout(),
        caps.dma_buf.import,
        caps.dma_buf.export,
        caps.dma_buf.modifiers,
    );

    // A device can be scanout-capable without fence export; that combination
    // selects the CPU-wait fallback rather than disabling the DRM path, so
    // neither flag may be derived from the other. What says so is the pair of
    // extension checks in the test above, since the two flags come from
    // different extensions.
    //
    // This used to close with an assertion that could not fail.
    // `supports_scanout` is `can_allocate_scanout() || import`, so guarding it
    // with `if !supports_scanout()` and then asserting `!can_allocate_scanout()`
    // asserts the second half of a disjunction already known to be false --
    // entailed by the definition, on any device, whatever the driver does. It
    // read as coverage of the relationship and was none, and the relationship it
    // appeared to cover is held by `import_only_devices_still_support_scanout` in
    // `emblema_hal::capabilities`, which needs no device: import alone makes the
    // composite true while `can_allocate_scanout` stays false, which is the one
    // direction that is not entailed.
    //
    // So what is left here is a report rather than a check, and the print above is
    // the point of it -- what this machine's device actually offers, named in the
    // output where a later reader of a board run can see it. Said plainly because
    // a test whose body is one `eprintln!` looks like something half-written
    // unless it says it is not.
}

#[test]
fn the_software_rasterizer_is_selectable_as_the_reference_device() {
    match Validated::new(DevicePreference::Software) {
        Ok(ctx) => {
            let caps = ctx.capabilities();
            eprintln!("software device: {}", caps.device_name);
            // The golden corpus is compared against this device, so it has to
            // be usable for real rendering, not merely enumerable.
            assert!(caps.max_texture_size >= 4096);
            assert!(caps.sample_counts.supports(1));
        }
        Err(e) => eprintln!("skipping: no software rasterizer ({e})"),
    }
}

#[test]
fn an_out_of_range_device_index_is_an_error_rather_than_a_panic() {
    // Device indices come from configuration and command lines, so an invalid
    // one must surface as an error the caller can report.
    let result = Validated::new(DevicePreference::Index(9999));
    assert!(result.is_err());
}

#[test]
fn contexts_can_be_created_and_dropped_repeatedly() {
    if context(DevicePreference::Auto).is_none() {
        return;
    }
    // Teardown order is instance-after-device; getting it wrong tends to show
    // up as a crash on the second cycle rather than the first.
    for _ in 0..3 {
        let ctx = Validated::new(DevicePreference::Auto).expect("device was available");
        assert!(!ctx.capabilities().device_name.is_empty());
    }
}

/// A device that was there for the first context is there for the hundredth
/// in the same process.
///
/// On a Jetson Orin it was not: each context loaded NVIDIA's driver again,
/// a dozen times with that board's loader, and each load took static
/// thread-local space that is never given back, until the driver could not
/// be loaded and every instance was refused. Nothing here noticed, because
/// a test that finds no device skips, and that is what the refusals looked
/// like. So this one does not skip past the first: once a device has been
/// seen, not finding it again is the failure. Without validation, so that
/// the count is of contexts and not of the layer's own loading.
#[test]
fn a_device_stays_available_however_many_contexts_are_made() {
    use emblema_hal_vulkan::VulkanContext;
    let first = match VulkanContext::new(DevicePreference::Auto) {
        Ok(first) => first,
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            return;
        }
    };
    let name = first.capabilities().device_name.clone();
    drop(first);
    for made in 1..100 {
        let ctx = VulkanContext::new(DevicePreference::Auto)
            .unwrap_or_else(|e| panic!("{name} was refused after {made} contexts: {e}"));
        assert_eq!(ctx.capabilities().device_name, name);
    }
}

#[test]
fn enabled_extensions_carry_their_dependencies() {
    let Some(ctx) = context(DevicePreference::Auto) else {
        return;
    };

    // The specification requires every dependency of an enabled extension to
    // be enabled too, and a device created without them is invalid even though
    // it appears to work. This only shows up under a validation layer, so the
    // invariant is asserted directly here instead.
    if ctx.has_extension("VK_EXT_image_drm_format_modifier") {
        assert!(
            ctx.has_extension("VK_KHR_image_format_list"),
            "the modifier extension requires VK_KHR_image_format_list on a 1.1 baseline"
        );
    }
    if ctx.has_extension("VK_EXT_external_memory_dma_buf") {
        assert!(
            ctx.has_extension("VK_KHR_external_memory_fd"),
            "dma-buf external memory requires the fd extension"
        );
    }
}

/// A device asked for by UUID is the device that comes back.
///
/// The round trip is the test: learn a UUID from a context, ask for that UUID, and the second context
/// must report the same one. A selector that ignored the preference and fell through to `Auto` would
/// pass on a single-device machine and fail on any other, so the device count is reported and the
/// multi-device case is where this has teeth -- `vkEnumeratePhysicalDevices` on this desktop answers
/// two.
#[test]
fn a_device_asked_for_by_uuid_is_the_one_returned() {
    let Some(first) = context(DevicePreference::Auto) else {
        return;
    };
    let wanted = first.device_uuid();
    if wanted == [0u8; 16] {
        // All zeros has two causes and they point opposite ways: this side's
        // `properties2` chain never reached the device, or the driver reports
        // nothing. The software reference tells them apart, because a broken
        // chain is broken for every device while a driver gap is not.
        //
        // PanVK on a Mali-G52 is the driver that made this necessary: it
        // reports zeros where llvmpipe on the same board, through the same
        // binary, reports a real one. `docs/on-a-board.md` has it.
        match context(DevicePreference::Software) {
            Some(reference) if reference.device_uuid() != [0u8; 16] => {
                eprintln!(
                    "skipping: {} reports an all-zero uuid, so it cannot be \
                     asked for by one -- the software reference reports a real \
                     uuid through this same chain, so this is the driver",
                    first.capabilities().device_name
                );
                return;
            }
            // Both zero, or no reference to compare against. Either way nothing
            // here has shown the chain works, so this does not get to blame a
            // driver -- it fails, and says what would tell the two apart.
            other => panic!(
                "{} reports an all-zero uuid, and {} -- so this cannot say \
                 whether the properties2 chain reached the device or the driver \
                 reports nothing. Run this against a device whose uuid is known \
                 good, or with the software ICD available, to tell them apart",
                first.capabilities().device_name,
                match other {
                    Some(_) => "the software reference reports one too",
                    None => "there is no software reference here to compare with",
                }
            ),
        }
    }
    eprintln!("auto picked {wanted:02x?}");

    let Some(again) = context(DevicePreference::Uuid(wanted)) else {
        panic!("the uuid just reported was refused");
    };
    assert_eq!(
        again.device_uuid(),
        wanted,
        "asking for a uuid returned a different device"
    );
    assert_eq!(
        again.capabilities().device_name,
        first.capabilities().device_name,
        "the same uuid named two different devices"
    );
}

/// Every device enumerated has a distinct UUID, and each can be asked for by name.
///
/// The part that makes the test above mean something on a machine with more than one device: if two
/// devices shared a UUID, or if asking by UUID always answered the same one, this notices. Walks the
/// enumeration by index -- which is exactly the unstable thing `Uuid` exists to replace, and is the
/// right tool for *discovering* what is present.
#[test]
fn each_device_can_be_named_by_its_own_uuid() {
    let mut seen: Vec<[u8; 16]> = Vec::new();
    for index in 0..8 {
        let Ok(ctx) = emblema_hal_vulkan::Validated::new(DevicePreference::Index(index)) else {
            break;
        };
        let uuid = ctx.device_uuid();
        let name = ctx.capabilities().device_name.clone();
        drop(ctx);
        // Not known: a 1.0 device, or a driver that reports nothing. Zeros
        // name no device, which the next test checks.
        if uuid == [0u8; 16] {
            eprintln!("device {index} ({name}) reports no uuid");
            continue;
        }

        // Asked for by its own uuid, it must come back -- and be the same device.
        let Ok(again) = emblema_hal_vulkan::Validated::new(DevicePreference::Uuid(uuid)) else {
            panic!("device {index} ({name}) would not answer to its own uuid {uuid:02x?}");
        };
        assert_eq!(again.device_uuid(), uuid, "device {index} ({name})");
        seen.push(uuid);
    }
    if seen.is_empty() {
        common::no_vulkan("no device at any index");
        return;
    }
    eprintln!("{} device(s): {seen:02x?}", seen.len());

    let mut sorted = seen.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        seen.len(),
        "two devices reported the same uuid, so a uuid does not name one"
    );
}

/// An all-zero UUID, which is what a device that cannot say reports, names no device.
#[test]
fn an_all_zero_uuid_names_no_device() {
    if context(DevicePreference::Auto).is_none() {
        return;
    }
    if let Ok(ctx) = emblema_hal_vulkan::Validated::new(DevicePreference::Uuid([0; 16])) {
        panic!(
            "an all-zero uuid was answered by {}",
            ctx.capabilities().device_name
        );
    }
}

/// A UUID no device has is an error, not a fallback.
///
/// The whole point of asking for a particular GPU is that the wrong one does not work. Handing back
/// another would fail later at a dma-buf import, somewhere with nothing to say about why -- so the
/// refusal belongs here, and it names what is present so the caller can see what it should have asked
/// for.
#[test]
fn an_unknown_uuid_is_refused_rather_than_substituted() {
    if context(DevicePreference::Auto).is_none() {
        return;
    }
    // Not any real device's: a UUID is 16 bytes and this is all ones.
    let absent = [0xffu8; 16];
    match emblema_hal_vulkan::Validated::new(DevicePreference::Uuid(absent)) {
        Ok(ctx) => panic!(
            "an absent uuid was substituted with {}",
            ctx.capabilities().device_name
        ),
        Err(why) => {
            let said = format!("{why}");
            assert!(
                said.contains("uuid"),
                "the refusal does not mention the uuid: {said}"
            );
            // The message lists what is present, which is what a caller needs to correct the call.
            assert!(
                said.contains("present"),
                "the refusal does not say what was available: {said}"
            );
            eprintln!("refused as expected: {said}");
        }
    }
}

/// A render node asked for by device number is the device that comes back, where one is reported.
///
/// Skips where the driver has no `VK_EXT_physical_device_drm` -- lavapipe does not -- because then
/// there is no node to ask for and nothing to assert. That is the honest shape: the extension is how
/// this is read, so a driver without it can never match, and the refusal below covers the case where
/// a caller asks anyway.
#[test]
fn a_device_asked_for_by_render_node_is_the_one_returned() {
    let Some(first) = context(DevicePreference::Auto) else {
        return;
    };
    let Some((major, minor)) = first.render_node() else {
        eprintln!("skipping: this device reports no DRM render node");
        return;
    };
    eprintln!("auto picked render node {major}:{minor}");

    let Some(again) = context(DevicePreference::RenderNode { major, minor }) else {
        panic!("the render node just reported was refused");
    };
    assert_eq!(again.render_node(), Some((major, minor)));
    assert_eq!(
        again.device_uuid(),
        first.device_uuid(),
        "the same render node named two different devices"
    );
}

/// A render node no device has is an error, not a fallback.
#[test]
fn an_unknown_render_node_is_refused() {
    if context(DevicePreference::Auto).is_none() {
        return;
    }
    // No DRM device is numbered this: minors run from 0 and majors are allocated low.
    match emblema_hal_vulkan::Validated::new(DevicePreference::RenderNode {
        major: 9999,
        minor: 9999,
    }) {
        Ok(ctx) => panic!(
            "an absent render node was substituted with {}",
            ctx.capabilities().device_name
        ),
        Err(why) => {
            let said = format!("{why}");
            assert!(
                said.contains("render node"),
                "the refusal does not mention the render node: {said}"
            );
            eprintln!("refused as expected: {said}");
        }
    }
}

/// Render node `0:0` matches nothing, which is the trap in reading a chained struct.
///
/// `VkPhysicalDeviceDrmPropertiesEXT` is only filled by a driver that supports
/// `VK_EXT_physical_device_drm`. Chaining it onto a driver that does not leaves it at its default, and
/// a default of zero reads as render node `0:0` -- so a caller asking for `0:0` would be handed
/// whichever device ignored the struct. The extension is checked by name first, and this is what says
/// so.
///
/// `0:0` is not a real DRM node either: minors are allocated from 0 within a major, and major 0 is not
/// DRM's.
#[test]
fn render_node_zero_matches_nothing() {
    if context(DevicePreference::Auto).is_none() {
        return;
    }
    match emblema_hal_vulkan::Validated::new(DevicePreference::RenderNode { major: 0, minor: 0 }) {
        Ok(ctx) => panic!(
            "render node 0:0 matched {}, so a driver without the extension was read as zero",
            ctx.capabilities().device_name
        ),
        Err(why) => eprintln!("refused as expected: {why}"),
    }
}

/// The features a caller building its own pipelines uses: each reported only
/// with the extension that backs it, and the second part of extended dynamic
/// state only with the first. `robustBufferAccess` is off unless asked for.
#[test]
fn gpu_features_are_reported_with_the_extensions_that_back_them() {
    for preference in [DevicePreference::Auto, DevicePreference::Software] {
        let Some(ctx) = context(preference) else {
            return;
        };
        let caps = ctx.capabilities();
        let gpu = caps.gpu;
        eprintln!("{}: {gpu:?}", caps.device_name);
        // Core from 1.3, and from the extension below it.
        let core_1_3 = ctx.api_version() >= ApiVersion::V1_3;
        assert_eq!(
            gpu.extended_dynamic_state,
            core_1_3 || ctx.has_extension("VK_EXT_extended_dynamic_state"),
            "the first part of extended dynamic state, its version and its extension disagree"
        );
        assert!(
            !gpu.extended_dynamic_state2
                || (gpu.extended_dynamic_state
                    && (core_1_3 || ctx.has_extension("VK_EXT_extended_dynamic_state2"))),
            "the second part of extended dynamic state without the first, 1.3 or its extension"
        );
        assert!(
            !gpu.dynamic_rendering || core_1_3 || ctx.has_extension("VK_KHR_dynamic_rendering"),
            "dynamic rendering below 1.3 without its extension"
        );
        assert_eq!(
            gpu.push_descriptor,
            ctx.has_extension("VK_KHR_push_descriptor")
        );
        assert!(
            !gpu.pipeline_robustness || ctx.has_extension("VK_EXT_pipeline_robustness"),
            "pipeline robustness without its extension"
        );
        assert!(
            !gpu.robust_buffer_access,
            "robustBufferAccess was enabled without being asked for"
        );
        assert!(
            gpu.min_uniform_buffer_offset_alignment.is_power_of_two(),
            "got {}",
            gpu.min_uniform_buffer_offset_alignment
        );
        // lavapipe has had these since well before any Mesa this runs on, so
        // on it this is a positive control rather than a pair of agreeing
        // falses. Keyed on it being lavapipe, not merely software: WARP through
        // Dozen is a software rasterizer too and reports a different set. Not
        // pipeline robustness: Mesa 22's lavapipe, on a Debian 12 board, lacks
        // it.
        if is_lavapipe(&caps.device_name) {
            assert!(gpu.extended_dynamic_state && gpu.extended_dynamic_state2);
            assert!(gpu.push_descriptor && gpu.fill_mode_non_solid);
            // lavapipe loads what an attachment held, wherever in its
            // texture the attachment is.
            assert!(gpu.subresource_load);
        }
    }
}

/// Asked for, `robustBufferAccess` is enabled wherever the device has it,
/// and the device is made without complaint from the layer.
#[test]
fn robust_buffer_access_is_enabled_when_asked_for() {
    let Ok(ctx) = Validated::with_config(emblema_hal_vulkan::ContextConfig {
        device: DevicePreference::Software,
        robust_buffer_access: true,
        ..Default::default()
    }) else {
        eprintln!("skipping: no software Vulkan device");
        return;
    };
    // Core in 1.0 and offered by every driver this project runs on, lavapipe
    // included.
    assert!(ctx.capabilities().gpu.robust_buffer_access);
}

/// Each GPU feature withheld leaves the device without it, on a device that
/// has it, and touches no other.
#[test]
fn withholding_a_gpu_feature_leaves_it_out_of_the_device() {
    let Some(full) = context(DevicePreference::Software) else {
        return;
    };
    let full = full.capabilities().gpu;
    if !(full.extended_dynamic_state
        && full.extended_dynamic_state2
        && full.push_descriptor
        && full.fill_mode_non_solid)
    {
        eprintln!("skipping: the software device lacks a GPU feature to withhold");
        return;
    }
    for (capability, extensions) in [
        (
            Capability::ExtendedDynamicState,
            &[
                "VK_EXT_extended_dynamic_state",
                "VK_EXT_extended_dynamic_state2",
            ][..],
        ),
        (
            Capability::ExtendedDynamicState2,
            &["VK_EXT_extended_dynamic_state2"][..],
        ),
        (Capability::PushDescriptor, &["VK_KHR_push_descriptor"][..]),
        (Capability::FillModeNonSolid, &[][..]),
        (
            Capability::PipelineRobustness,
            &["VK_EXT_pipeline_robustness"][..],
        ),
        (Capability::SubresourceLoad, &[][..]),
        (Capability::SamplerAnisotropy, &[][..]),
    ] {
        if (capability == Capability::PipelineRobustness && !full.pipeline_robustness)
            || (capability == Capability::SamplerAnisotropy && full.max_sampler_anisotropy == 0)
        {
            eprintln!("skipping {capability:?}: the software device lacks it");
            continue;
        }
        let ctx = Validated::without(DevicePreference::Software, capability)
            .expect("a device that was just created can be created again");
        let gpu = ctx.capabilities().gpu;
        for name in extensions {
            assert!(
                !ctx.has_extension(name),
                "{capability:?}: {name} is still enabled"
            );
        }
        let expected = match capability {
            Capability::ExtendedDynamicState => {
                let mut g = full;
                g.extended_dynamic_state = false;
                g.extended_dynamic_state2 = false;
                g
            }
            Capability::ExtendedDynamicState2 => {
                let mut g = full;
                g.extended_dynamic_state2 = false;
                g
            }
            Capability::PushDescriptor => {
                let mut g = full;
                g.push_descriptor = false;
                g
            }
            Capability::PipelineRobustness => {
                let mut g = full;
                g.pipeline_robustness = false;
                g
            }
            Capability::SubresourceLoad => {
                let mut g = full;
                g.subresource_load = false;
                g
            }
            Capability::SamplerAnisotropy => {
                let mut g = full;
                g.max_sampler_anisotropy = 0;
                g
            }
            _ => {
                let mut g = full;
                g.fill_mode_non_solid = false;
                g
            }
        };
        assert_eq!(gpu, expected, "{capability:?}");
    }
}

/// A device whose API version is 1.0 is made with the 1.0 set of
/// extensions, and reports nothing they back: no GPU features, no dma-buf,
/// no sync file, no advanced blending, no render node and no uuid. The
/// layer would otherwise reject the 1.1 query behind each. PanVK on a
/// Mali-G52 is one.
#[test]
fn a_vulkan_1_0_device_reports_no_gpu_features() {
    for preference in [DevicePreference::Auto, DevicePreference::Software] {
        let Some(ctx) = context(preference) else {
            return;
        };
        if !ctx.capabilities().driver_name.starts_with("vulkan 1.0") {
            continue;
        }
        let caps = ctx.capabilities();
        let gpu = caps.gpu;
        assert!(
            !(gpu.extended_dynamic_state || gpu.push_descriptor || gpu.pipeline_robustness),
            "{gpu:?}"
        );
        assert!(!(caps.dma_buf.import || caps.dma_buf.export || caps.dma_buf.modifiers));
        assert!(!(caps.sync.export_sync_file || caps.sync.import_sync_file));
        assert!(!caps.advanced_blend);
        assert_eq!(ctx.render_node(), None);
        assert_eq!(ctx.device_uuid(), [0u8; 16]);
    }
}

/// A context capped at each API version runs at no more than the cap, is
/// made without complaint from the layer, and takes that version's path to
/// each feature: none of them at 1.0, the extensions at 1.1 and 1.2, core at
/// 1.3. On lavapipe, which offers every extension and 1.4, each tier is a
/// positive control, so the paths a 1.0, 1.1 or 1.2 driver takes are all
/// exercised on one machine.
#[test]
fn each_api_version_takes_its_own_path_to_each_feature() {
    for preference in [DevicePreference::Auto, DevicePreference::Software] {
        let Some(uncapped) = context(preference) else {
            return;
        };
        let highest = uncapped.api_version();
        let name = uncapped.capabilities().device_name.clone();
        // The positive control below is lavapipe's; another software rasterizer
        // need not take the same path, so this is keyed on the device, not on
        // `Capabilities::software`.
        let lavapipe = is_lavapipe(&name);
        drop(uncapped);
        assert!(highest <= ApiVersion::HIGHEST, "{name} runs at {highest}");

        for cap in ApiVersion::ALL {
            let ctx = Validated::with_config(emblema_hal_vulkan::ContextConfig {
                device: preference,
                max_api_version: Some(cap),
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("{name} capped at {cap}: {e}"));
            let version = ctx.api_version();
            assert_eq!(version, cap.min(highest), "{name} capped at {cap}");
            let gpu = ctx.capabilities().gpu;
            eprintln!("{name} at {version}: {gpu:?}");

            if version < ApiVersion::V1_1 {
                assert!(
                    !(gpu.extended_dynamic_state
                        || gpu.dynamic_rendering
                        || gpu.push_descriptor
                        || gpu.pipeline_robustness),
                    "{name} at {version}: {gpu:?}"
                );
                assert_eq!(ctx.device_uuid(), [0u8; 16], "{name} at {version}");
                continue;
            }
            assert_ne!(ctx.device_uuid(), [0u8; 16], "{name} at {version}");
            if version >= ApiVersion::V1_3 {
                assert!(
                    gpu.extended_dynamic_state && gpu.extended_dynamic_state2,
                    "{name} at {version}: core 1.3 has both parts"
                );
                assert!(gpu.dynamic_rendering, "{name} at {version}");
            }
            if lavapipe {
                // lavapipe offers each extension, so below 1.3 they are
                // where the features come from.
                assert!(
                    gpu.extended_dynamic_state && gpu.extended_dynamic_state2,
                    "{name} at {version}: {gpu:?}"
                );
                assert!(
                    gpu.dynamic_rendering && gpu.push_descriptor,
                    "{name} at {version}"
                );
            }
        }
    }
}

/// Withheld, dynamic rendering is absent at 1.3, where it is core and there
/// is no extension to leave out, as well as below it.
#[test]
fn withholding_dynamic_rendering_holds_at_every_version() {
    use emblema_hal::Withheld;
    for cap in [ApiVersion::V1_1, ApiVersion::V1_3] {
        let Ok(ctx) = Validated::with_config(emblema_hal_vulkan::ContextConfig {
            device: DevicePreference::Software,
            max_api_version: Some(cap),
            withheld: Withheld::of(Capability::DynamicRendering),
            ..Default::default()
        }) else {
            eprintln!("skipping: no software Vulkan device");
            return;
        };
        assert!(!ctx.capabilities().gpu.dynamic_rendering, "at {cap}");
        assert!(!ctx.has_extension("VK_KHR_dynamic_rendering"), "at {cap}");
    }
}
