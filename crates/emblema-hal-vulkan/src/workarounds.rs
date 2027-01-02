//! The drivers this backend works around, and what was measured on each.
//!
//! See [`emblema_hal::workarounds`] for how a rule, the application and the
//! environment decide between them.
//!
//! The GC7000UL's and the Adreno 640's rules name vendor, device and driver
//! version together, so that no other GPU of theirs, and no later driver for
//! this one, is taken to have a fault without having been measured. Earlier
//! drivers for the same GPU are taken to share it: a refusal where the call
//! would have worked costs a clear error, and one accepted where it does not
//! costs a wrong picture.
//!
//! Not the driver id for VeriSilicon's, which reports `DRIVER_ID_MESA_RADV`,
//! Mesa's AMD driver, under the driver name `VERISILICON`. Nor the device name,
//! which is "VeriSilicon " and nothing more.

use ash::vk;
use emblema_hal::workarounds::{Decision, Rule, Versions, Workaround, Workarounds};

use crate::device::{device_name, ApiVersion};

/// What a rule can tell a driver by.
struct Driver {
    vendor: u32,
    device: u32,
    kind: vk::PhysicalDeviceType,
    name: String,
    /// `None` below Vulkan 1.2, where it cannot be asked.
    id: Option<vk::DriverId>,
}

/// Broadcom's PCI vendor id, which V3DV reports.
const BROADCOM: u32 = 0x14e4;
/// Mesa's vendor id, which its drivers report where there is no PCI vendor.
const MESA: u32 = 0x10005;
/// Qualcomm's PCI vendor id.
const QUALCOMM: u32 = 0x5143;
/// `VK_DRIVER_ID_MESA_KOSMICKRISP`, which `ash` has no name for yet.
const KOSMICKRISP: vk::DriverId = vk::DriverId::from_raw(28);
/// VeriSilicon's vendor id, from Khronos's registry rather than PCI's.
const VERISILICON: u32 = 0x10002;

/// The i.MX 8M Plus's GC7000UL, as VeriSilicon's driver reports it: the chip
/// and its revision, 0x6204.
fn gc7000ul(d: &Driver) -> bool {
    d.vendor == VERISILICON && d.device == 0x7000_6204
}

/// Mesa's driver for PowerVR, or a driver for it that cannot say whose it is.
fn mesa_powervr(d: &Driver) -> bool {
    match d.id {
        Some(id) => id == vk::DriverId::IMAGINATION_OPEN_SOURCE_MESA,
        None => d.name.contains("PowerVR"),
    }
}

const GC7000UL: &str = "VeriSilicon's driver on a GC7000UL";

/// The workarounds this backend has. All of them, whatever it was built with, so
/// that what is reported for a driver does not depend on that: one for the `gpu`
/// module or for dma-bufs has nothing to change in a build without them.
const KNOWN: &[Workaround] = &[
    Workaround::AvoidAdvancedBlend,
    Workaround::RefuseSubresourceLoads,
    Workaround::RepeatPendingBarriers,
    Workaround::RefuseStencilWriteMasks,
    Workaround::RefuseSeparateStencilWriteMasks,
    Workaround::RefuseVertexReadsOfTargets,
    Workaround::SampleDestination,
    Workaround::RefuseDrawsIntoImports,
    Workaround::AvoidMixedBlendFactors,
    Workaround::ShadeStencilMasks,
    Workaround::SplitCopiesOntoTiles,
    Workaround::SplitLongSubmissions,
    Workaround::IgnoreSurfaceSizeLimit,
];

const RULES: &[Rule<Driver>] = &[
    // Whether this device's advanced blend ops make every fragment input flat.
    //
    // lavapipe, Mesa's CPU driver (measured on Mesa 26.2.7): a pipeline whose
    // blend op is an advanced mode gives each fragment the provoking vertex's
    // varyings rather than interpolating them. A solid color reads none and is
    // right, so the equation checks pass; a gradient, an image or a shape reads
    // its position from one, and a circle under `multiply` covered nothing. The
    // same shader under source-over, and under the same mode on llvmpipe's GLES,
    // interpolates. Mesa's only CPU Vulkan driver is lavapipe, so the vendor and
    // the device type name it. Without the modes there, a canvas blends them in
    // the shader, as it does on every board.
    //
    // With this off on Mesa 26.3.2 the fault no longer shows: the shapes and
    // gradients of `blend_modes` and the scenes of `catalog` and `golden` pass
    // through the blend unit (2026-12-20). Every version still, until it is known
    // which one changed.
    Rule {
        workaround: Workaround::AvoidAdvancedBlend,
        driver: "lavapipe",
        applies: |d| d.vendor == MESA && d.kind == vk::PhysicalDeviceType::CPU,
        versions: Versions::All,
    },
    // Whether this driver loads the wrong contents into an attachment that is
    // not its texture's base level and first slice.
    //
    // Mesa's `pvr` (measured on a BeaglePlay's AXE-1-16M, Mesa 26.0.8): a pass
    // whose attachment is level 1, or cube face 3, or array layer 2, with a load
    // operation of `LOAD`, begins with the contents of level 0's first slice.
    // `CLEAR` on the same attachment is right, a draw into it lands in it, and
    // no other level or slice is disturbed; lavapipe on the same board, through
    // the same binary, loads the right contents. The driver says of itself that
    // it is "not a conformant Vulkan implementation, testing use only".
    //
    // Named by its driver id, which is the one thing that tells it from
    // Imagination's own driver on the same hardware family. That id is read with
    // a 1.2 query; below 1.2 it cannot be, and a PowerVR device is then taken to
    // be this driver, since refusing a load that would have worked costs a clear
    // error and accepting one that does not costs a wrong picture.
    Rule {
        workaround: Workaround::RefuseSubresourceLoads,
        driver: "Mesa's driver for PowerVR",
        applies: mesa_powervr,
        versions: Versions::All,
    },
    // Whether a submission of many passes loses some of them.
    //
    // Mesa's `pvr` on Linux's `powervr` (measured on a BeaglePlay's AXE-1-16M,
    // Linux 6.18.66, with Mesa 26.3.3 and a build of its main branch, #673): up
    // to 29 passes in one submission are always drawn, and from 33 on commands
    // are dropped, the GPU is reset, and about one picture in three has parts
    // missing. The kernel has a queue of 32 KiB for each context, and a command
    // that does not fit it then is left out (`pvr_cccb_write_command_with_header`
    // in pvr_cccb.c, which warns of it). Why what should hold it back until it
    // fits does not, is not known. In submissions of 16 none of 97 passes was
    // dropped, nor of four frames of 65 one after another.
    //
    // That rests on Mesa as well: its `vkQueueSubmit` begins by waiting for what
    // the submission before it gave the GPU (`pvr_clear_last_submits_syncs` in
    // pvr_arch_queue.c), so the queue is empty for each. Several batches in one
    // call are no help, and made as many wrong: Mesa joins them
    // (`vk_queue_submits_merge`). Should it stop waiting, `long_frames` in the
    // testkit says whether this is still enough.
    //
    // The fault is the kernel's, whose version cannot be asked here, and the
    // code is the same in 7.4. So every version, and not Imagination's own
    // driver, which has a kernel driver of its own.
    Rule {
        workaround: Workaround::SplitLongSubmissions,
        driver: "Mesa's driver for PowerVR",
        applies: mesa_powervr,
        versions: Versions::All,
    },
    // Whether this driver loses a barrier still pending when a submission ends,
    // so that the next submission does not wait for what it covers.
    //
    // Mesa's V3DV before a1afc781189, "v3dv: store pending barriers for next
    // submissions" (2026-11-25, marked for 26.3). Measured on a Raspberry Pi 4
    // with Mesa 26.2.8 and a Pi 5 with 26.2.2: geometry placed by a vertex stage
    // that samples what the submission before wrote or drew went missing, and
    // skinned models came out cut up along the tiles (#474). The binning running
    // before the write is done explains both.
    //
    // Named by vendor alone, which a 1.0 query reads. Not by version, since
    // which releases have the fix is not established: where it is not needed,
    // this costs one barrier a command buffer, and where it is needed and
    // missing, the picture is wrong.
    Rule {
        workaround: Workaround::RepeatPendingBarriers,
        driver: "Mesa's V3DV",
        applies: |d| d.vendor == BROADCOM,
        versions: Versions::All,
    },
    // Whether a copy into a part of an image wipes what lies beside the part.
    //
    // Mesa's V3DV, measured on a Raspberry Pi 5 with 26.2.2 and on a Pi 4: a
    // 128x128 image copied to (1728, 832) of a 1920x1080 one also changed the
    // 64 rows above the part, over its whole width. The driver draws such a
    // copy as a pass, and leaves out loading what the target holds where the
    // part begins on a tile. The hardware draws whole supertiles, though, at
    // most 256 to a frame, so of several tiles each where the part reaches far
    // into a large image, and those of the tiles outside the part are stored
    // with nothing loaded. The code is the same in Mesa's main branch of
    // 2026-12-26 (`can_skip_tlb_load` in v3dv_meta_copy.c). Pixels written
    // from a buffer go the same way: 64x64 of them at (1856, 1856) of a
    // 2048x2048 image wiped the other three tiles of their supertile. A copy
    // that begins off a tile, or ends off one short of the image's edge, has
    // them loaded and is right, and so is each of the two this makes.
    //
    // A copy between compressed images is rounded up besides, to powers of two
    // in blocks (`copy_image_blit`), and writes that much of them.
    //
    // Named by vendor and not by version, there being none that is right.
    Rule {
        workaround: Workaround::SplitCopiesOntoTiles,
        driver: "Mesa's V3DV",
        applies: |d| d.vendor == BROADCOM,
        versions: Versions::All,
    },
    // Whether this driver writes every bit of stencil whatever the write mask.
    //
    // VeriSilicon's own (measured on an i.MX 8M Plus's GC7000UL, driver
    // 6.4.11.p2.745085, Vulkan 1.3.0): a write mask of 4, of 1 and of 0 each
    // wrote the whole reference of 5, whether the mask was set while recording
    // or built into the pipeline. The compare mask and the reference are
    // honored. The validation layer says nothing.
    //
    // A later driver that still has it fails
    // `a_stencil_mask_is_the_draw_s_and_makes_no_pipeline`, which says so.
    Rule {
        workaround: Workaround::RefuseStencilWriteMasks,
        driver: GC7000UL,
        applies: gc7000ul,
        versions: Versions::UpTo([6, 4, 11]),
    },
    // Whether this driver crashes recording a draw whose vertex stage reads an
    // image created with `COLOR_ATTACHMENT` or `DEPTH_STENCIL_ATTACHMENT` usage.
    //
    // VeriSilicon's own, measured on an i.MX 8M Plus's GC7000UL, driver
    // 6.4.11.p4.1190909 (#483): `vkCmdDraw` reads through a pointer that looks
    // never set. The same image without the usage is read, and so is the same
    // image in the fragment stage. A vertex stage that only declares the image
    // is enough where the fragment stage reads it and the binding is visible to
    // both; `gpu_create_program` then leaves the vertex stage out. A view
    // limited to `SAMPLED` makes no difference, nor does the validation layer.
    //
    // A later driver that has it ends the process in
    // `a_vertex_stage_reads_what_the_submission_before_it_wrote`.
    Rule {
        workaround: Workaround::RefuseVertexReadsOfTargets,
        driver: GC7000UL,
        applies: gc7000ul,
        versions: Versions::UpTo([6, 4, 11]),
    },
    // Whether this driver's texel fetch reads, from pixels a pass's clear wrote,
    // the memory under the clear.
    //
    // VeriSilicon's own (measured on an i.MX 8M Plus's GC7000UL, driver
    // 6.4.11.p4.1190909, Vulkan 1.3.0): a texture a pass cleared and stored,
    // then fetched by the next pass's fragment stage, read what an earlier
    // render had left in that memory where the clear had written, and right
    // where a draw had. Sampling the same texture read the clear. Clearing with
    // `vkCmdClearAttachments` instead of the load operation made no difference,
    // and the validation layer says nothing (#452).
    //
    // The one fetch this renderer makes is of the destination an advanced mode
    // blends against in the shader, which is such a texture, so where this holds
    // the backend asks for the variants that sample it
    // (`emblema_shaders::Destination::Sampled`). A later driver that still has
    // it fails
    // `every_advanced_mode_blends_in_the_shader_where_the_device_cannot`.
    Rule {
        workaround: Workaround::SampleDestination,
        driver: GC7000UL,
        applies: gc7000ul,
        versions: Versions::UpTo([6, 4, 11]),
    },
    // Whether making a graphics pipeline with no fragment stage crashes this
    // driver.
    //
    // VeriSilicon's own, measured on an i.MX 8M Plus's GC7000UL, driver
    // 6.4.11.p4.1190909: `vkCreateGraphicsPipelines` for a pipeline that only
    // steps the stencil, with a vertex stage alone, segfaults inside the
    // driver. So does one whose fragment stage gives one color, under a color
    // write mask of zero. With the core shader's stage it is made and draws
    // right.
    //
    // Every device of theirs and every version, though one was measured: where
    // it is not needed this costs what each mask cost before, and where it is
    // needed and missing, the process crashes at its first clip.
    Rule {
        workaround: Workaround::ShadeStencilMasks,
        driver: "VeriSilicon's driver",
        applies: |d| d.vendor == VERISILICON,
        versions: Versions::All,
    },
    // Whether a mask drawn with no fragment stage leaves the stencil wrong.
    //
    // Mesa's KosmicKrisp, of the 1.4.363.1 SDK, on an Apple M5 Pro: pixels
    // stayed clipped after the clip was undone, 2645 of one path's in
    // `clip_undo`. It gives such a pipeline an empty stage of its own, since
    // Metal needs one; why the stencil then comes out wrong was not found. Every
    // version, since it costs what a mask cost before and the fault is a wrong
    // picture.
    Rule {
        workaround: Workaround::ShadeStencilMasks,
        driver: "Mesa's KosmicKrisp",
        applies: |d| d.id == Some(KOSMICKRISP),
        versions: Versions::All,
    },
    // Whether the largest swapchain a surface is said to allow is only the size
    // of the last one made.
    //
    // VeriSilicon's own, measured on an i.MX 8M Plus's GC7000UL, driver
    // 6.4.11.p4.1190909, in windows on Wayland: once the process has made a
    // swapchain, `maxImageExtent` is that one's size, for every surface, a new
    // one too, while `currentExtent` says the swapchain decides. Before the
    // first it is `u32::MAX`. Kept to, a window can shrink and never grow.
    // Swapchains made larger than it were whole, to their far corners.
    //
    // Every device of theirs and every version, though one was measured: it is
    // the window system's side of the driver, and a limit that is right is the
    // device's own or near it, which is what this goes by instead. The
    // validation layer objects to such a swapchain
    // (VUID-VkSwapchainCreateInfoKHR-pNext-07781), going by what it was told.
    Rule {
        workaround: Workaround::IgnoreSurfaceSizeLimit,
        driver: "VeriSilicon's driver",
        applies: |d| d.vendor == VERISILICON,
        versions: Versions::All,
    },
    // Whether what this driver draws into an imported dma-buf never reaches the
    // buffer's memory.
    //
    // VeriSilicon's own, measured on an i.MX 8M Plus's GC7000UL, driver
    // 6.4.11.p4.1190909: a pattern drawn into a dumb buffer of the display's and
    // into one from the `linux,cma` heap left both all zero, at 1280x720,
    // 1920x1080 and 3840x2160, at one sample and four, with the LINEAR modifier
    // and with LINEAR tiling. The import, the draw and the submission all
    // succeed. Reading the image back through Vulkan returns the pattern, every
    // pixel of it, so a readback cannot show this: only the memory itself does,
    // or the display, which shows whatever the buffer held before.
    //
    // A later driver that still has it fails
    // `what_is_drawn_into_an_imported_buffer_is_in_its_memory`, where that test
    // can open a dma-buf heap; it skips where it can't.
    Rule {
        workaround: Workaround::RefuseDrawsIntoImports,
        driver: GC7000UL,
        applies: gc7000ul,
        versions: Versions::UpTo([6, 4, 11]),
    },
    // Whether this driver writes both faces' stencil through the front face's
    // write mask.
    //
    // Qualcomm's own on an Adreno 640 (measured on an SA8155P, driver 512.649.0
    // of 2025-02-13, Vulkan 1.1.128): a quad wound each way, with a front mask
    // of 4 and a back mask of 1, left 4 in both, and swapping the masks left 1
    // in both. It is the same whether the masks are set while recording, in
    // either order, or built into the pipeline. Each face's operations and the
    // facing itself are honored, and so is a back face that keeps the value; the
    // validation layer says nothing.
    //
    // A later driver that still has it fails
    // `a_stencil_mask_is_the_draw_s_and_makes_no_pipeline`, which says so.
    Rule {
        workaround: Workaround::RefuseSeparateStencilWriteMasks,
        driver: "Qualcomm's driver on an Adreno 640",
        applies: |d| d.vendor == QUALCOMM && d.device == 0x0604_0001,
        versions: Versions::UpTo([512, 649, 0]),
    },
    // Whether this driver draws a mode wrong whose two factors scale by
    // different things (`BlendFactors::mixed`), in a multisampled pass.
    //
    // Mesa's PanVK on a Mali-G52, measured on an RK3566 with Mesa main of
    // 2026-12-04 (3cab3758c7) and 2026-12-26 (b5233740dc): `SrcATop`, `DstATop`,
    // `Xor`, and `Multiply` by its factors over an opaque target, left some
    // 1,650 pixels wrong inside 64 shapes on a 400x400 target, others at each
    // render. At one sample they are right, and at four so are `SrcOver`,
    // `Plus`, `Modulate`, `Screen`, and `Multiply` blended in the shader. The
    // blend unit has one multiplier, and Mesa's source gives a mode it has no
    // form for to a shader the driver makes; that is what the wrong modes share
    // and the right ones do not. In a larger scene the kernel reported faults
    // in fragment jobs (`INSTR_INVALID_ENC`), of which Vulkan says nothing. The
    // validation layer has no complaint.
    //
    // The G52 alone, the one measured. Every version, since none is known to be
    // right. `modes_with_mixed_factors_are_right_when_smoothed`, with this off,
    // says whether a Mesa still has it.
    Rule {
        workaround: Workaround::AvoidMixedBlendFactors,
        driver: "Mesa's PanVK on a Mali-G52",
        applies: |d| {
            d.name.starts_with("Mali-G52") && d.id.is_none_or(|id| id == vk::DriverId::MESA_PANVK)
        },
        versions: Versions::All,
    },
];

/// A `driverVersion` taken apart as `VK_MAKE_VERSION` puts one together.
///
/// In the same order as the numbers themselves, so a driver that packs its
/// version another way still compares as it would whole.
fn unpack(version: u32) -> [u32; 3] {
    [version >> 22, (version >> 12) & 0x3ff, version & 0xfff]
}

/// The driver's version, and what is decided for it about each workaround.
pub(crate) fn decide(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    api: ApiVersion,
    application: Workarounds,
    environment: Workarounds,
) -> ([u32; 3], Vec<Decision>) {
    let props = unsafe { instance.get_physical_device_properties(physical_device) };
    let id = (api >= ApiVersion::V1_2).then(|| {
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
        unsafe { instance.get_physical_device_properties2(physical_device, &mut properties2) };
        driver.driver_id
    });
    let driver = Driver {
        vendor: props.vendor_id,
        device: props.device_id,
        kind: props.device_type,
        name: device_name(&props),
        id,
    };
    let version = unpack(props.driver_version);
    let decisions = emblema_hal::workarounds::decide(
        KNOWN,
        RULES,
        &driver,
        Some(version),
        application,
        environment,
    );
    (version, decisions)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the registry alone turns on for a driver.
    fn needs(
        (vendor, device): (u32, u32),
        kind: vk::PhysicalDeviceType,
        name: &str,
        id: Option<vk::DriverId>,
        version: [u32; 3],
    ) -> Vec<Workaround> {
        let driver = Driver {
            vendor,
            device,
            kind,
            name: name.into(),
            id,
        };
        let none = Workarounds::default();
        emblema_hal::workarounds::decide(KNOWN, RULES, &driver, Some(version), none, none)
            .into_iter()
            .filter(|d| d.active)
            .map(|d| d.workaround)
            .collect()
    }

    const INTEGRATED: vk::PhysicalDeviceType = vk::PhysicalDeviceType::INTEGRATED_GPU;

    #[test]
    fn each_driver_gets_what_was_measured_on_it_and_no_other() {
        use Workaround::*;
        let mesa = Some(vk::DriverId::MESA_V3DV);

        let vsi = |device, version| {
            let radv = Some(vk::DriverId::MESA_RADV);
            needs(
                (VERISILICON, device),
                INTEGRATED,
                "VeriSilicon ",
                radv,
                version,
            )
        };
        let faults = [
            RefuseStencilWriteMasks,
            RefuseVertexReadsOfTargets,
            SampleDestination,
            RefuseDrawsIntoImports,
            ShadeStencilMasks,
            IgnoreSurfaceSizeLimit,
        ];
        let any = [ShadeStencilMasks, IgnoreSurfaceSizeLimit];
        assert_eq!(vsi(0x7000_6204, [6, 4, 11]), faults);
        assert_eq!(vsi(0x7000_6204, [6, 4, 3]), faults);
        assert_eq!(vsi(0x7000_6204, [6, 4, 12]), any);
        assert_eq!(vsi(0x8000_6204, [6, 4, 11]), any);

        let adreno = |device, version| {
            let id = Some(vk::DriverId::QUALCOMM_PROPRIETARY);
            needs((0x5143, device), INTEGRATED, "Adreno (TM) 640", id, version)
        };
        let shared = [RefuseSeparateStencilWriteMasks];
        assert_eq!(adreno(0x0604_0001, [512, 649, 0]), shared);
        assert_eq!(adreno(0x0604_0001, [512, 650, 0]), []);
        assert_eq!(adreno(0x0605_0001, [512, 649, 0]), []);

        assert_eq!(
            needs(
                (0x14e4, 0x55701c33),
                INTEGRATED,
                "V3D 7.1.7.0",
                mesa,
                [99, 0, 0]
            ),
            [RepeatPendingBarriers, SplitCopiesOntoTiles]
        );

        let cpu = vk::PhysicalDeviceType::CPU;
        let llvmpipe = Some(vk::DriverId::MESA_LLVMPIPE);
        assert_eq!(
            needs((MESA, 0), cpu, "llvmpipe", llvmpipe, [0, 0, 1]),
            [AvoidAdvancedBlend]
        );
        // PanVK reports the same vendor, and is a GPU's driver.
        let panvk = Some(vk::DriverId::MESA_PANVK);
        let mali = |name, id| needs((MESA, 0), INTEGRATED, name, id, [26, 0, 0]);
        let mixed = [AvoidMixedBlendFactors];
        assert_eq!(mali("Mali-G52 r1 MC1", panvk), mixed);
        assert_eq!(mali("Mali-G52 r1 MC1", None), mixed);
        assert_eq!(mali("Mali-G610", panvk), []);
        // Arm's own driver for the same GPU, which was not measured.
        let arm = Some(vk::DriverId::ARM_PROPRIETARY);
        assert_eq!(mali("Mali-G52", arm), []);

        // By the driver alone: MoltenVK drives the same GPU.
        let apple = |id| {
            needs(
                (0x106b, 1),
                INTEGRATED,
                "Apple M5 Pro",
                Some(id),
                [26, 2, 99],
            )
        };
        assert_eq!(apple(KOSMICKRISP), [ShadeStencilMasks]);
        assert_eq!(apple(vk::DriverId::MOLTENVK), []);

        // By the driver's id where it can be asked, and by name where not.
        let powervr = |id| needs((0x1010, 1), INTEGRATED, "PowerVR A-Series", id, [26, 0, 8]);
        let open = vk::DriverId::IMAGINATION_OPEN_SOURCE_MESA;
        let closed = vk::DriverId::IMAGINATION_PROPRIETARY;
        let faults = [RefuseSubresourceLoads, SplitLongSubmissions];
        assert_eq!(powervr(Some(open)), faults);
        assert_eq!(powervr(Some(closed)), []);
        assert_eq!(powervr(None), faults);
    }

    #[test]
    fn a_version_comes_apart_in_order() {
        assert_eq!(unpack((6 << 22) | (4 << 12) | 11), [6, 4, 11]);
        assert_eq!(unpack((512 << 22) | (649 << 12)), [512, 649, 0]);
        let mut last = [0; 3];
        for version in [1, 0xfff, 0x1000, 0x3f_ffff, 0x40_0000, u32::MAX] {
            assert!(unpack(version) > last, "{version:#x}");
            last = unpack(version);
        }
    }
}
