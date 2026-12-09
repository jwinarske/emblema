# Running the suite on a Mac

emblema runs on Apple-silicon macOS through **KosmicKrisp**, Mesa's
Vulkan-on-Metal driver, and not through MoltenVK. It is the same family as the
drivers on the boards -- PanVK, pvr, lavapipe -- and, unlike MoltenVK, it is
conformant: Vulkan 1.4, and an ordinary driver to the loader rather than a
portability one. Nothing here is a Metal backend; the renderer draws through
the Vulkan HAL as it does everywhere else, and Metal is what KosmicKrisp draws
with underneath.

Everything below was measured on an Apple M5 Pro, macOS 27.2, with LunarG's
Vulkan SDK 1.4.363.1, on 2026-12-08 (#387).

## What it needs

- **Apple silicon and macOS 26 or later.** KosmicKrisp needs Metal 4. No Intel
  Mac, and no iOS yet.
- **LunarG's macOS Vulkan SDK**, 1.4.363.1 or later. KosmicKrisp is in the
  SDK's core from that version: the separate `com.lunarg.vulkan.kosmic`
  component the older guides describe is no longer listed. The loader, the
  validation layer and `vulkaninfo` come with it.
- **The pinned toolchain**, which `rust-toolchain.toml` names and `rustup`
  installs on first use. No C toolchain beyond what Xcode's command-line tools
  already give the linker.

The SDK installs without its window, into a directory of your choosing:

```sh
unzip vulkansdk-macos-1.4.363.1.zip
vulkansdk-macOS-1.4.363.1.app/Contents/MacOS/vulkansdk-macOS-1.4.363.1 \
  --root ~/VulkanSDK/1.4.363.1 --accept-licenses --default-answer \
  --confirm-command install com.lunarg.vulkan.core
source ~/VulkanSDK/1.4.363.1/setup-env.sh
```

`setup-env.sh` puts the loader where `ash` will find it and points the loader
at the SDK's drivers and layers. Leaving out `com.lunarg.vulkan.usr`, the
"system global installation", is deliberate: it is the one component that
writes outside the SDK's directory and needs `sudo`, and nothing here needs it.

## Running it

```sh
cargo xtask report      # the devices, and what each can do
cargo xtask verify      # the suite, with its skips named
cargo xtask gate        # everything a commit needs
```

Off Linux, `verify` and `gate` leave `emblema-present-drm` out of every
workspace step, and `gate` skips the `drm` and `gbm` feature sets. DRM/KMS
scanout is Linux's, and the crate turns on dma-buf and `sync_file`, which
refuse to compile anywhere else. Both say so in their output. Before #387 they
did not leave it out, and the suite did not build on a Mac: the census read
"0 passed, 0 failed".

## Two drivers, one GPU

The SDK installs MoltenVK beside KosmicKrisp, so the loader finds the same GPU
twice. `cargo xtask report` lists both, MoltenVK first:

```
vulkan:0  Apple M5 Pro  vulkan 1.3.357    (MoltenVK)
vulkan:1  Apple M5 Pro  vulkan 1.4.363    (KosmicKrisp)
```

A context made with `DevicePreference::Auto` takes KosmicKrisp. Among devices
of one kind, `Auto` prefers one that does not offer
`VK_KHR_portability_subset`, which is how a conformant driver and a
portability one tell themselves apart. `DevicePreference::Index(0)` is
MoltenVK, and a context can be made on it, with `VK_KHR_portability_subset`
enabled as the specification requires; the suite has not been run there.

To keep MoltenVK out altogether, name KosmicKrisp's manifest alone:

```sh
export VK_DRIVER_FILES=$VULKAN_SDK/share/vulkan/icd.d/libkosmickrisp_icd.json
```

That was needed once and is not now. The loader lists every driver's instance
extensions, MoltenVK's included, but hides portability drivers from an instance
that does not enable `VK_KHR_portability_enumeration`. MoltenVK offers
`VK_EXT_headless_surface` and KosmicKrisp does not, so the context asked for
an extension the instance then refused, and no context could be made at all
until `VK_DRIVER_FILES` hid MoltenVK. The context now enables portability
enumeration wherever the loader offers it, so the extensions it is offered and
the drivers it gets agree.

## What KosmicKrisp offers

Of what this backend asks for: `VK_KHR_swapchain`, advanced blending, both
extended dynamic state extensions, push descriptors, pipeline robustness and
dynamic rendering, all present. Advanced blending is the blend unit's, coherent,
in every mode: the census compares all 29 against the equations and evaluates
none in the shader. Sample counts 1, 2, 4 and 8, and float render targets.

What it does not offer, and what that means here:

- **No `VK_KHR_portability_subset`.** It is conformant, so there is nothing to
  enable.
- **No `VK_EXT_headless_surface`.** The swapchain tests present into a
  `CAMetalLayer` instead, one with no window behind it, through
  `emblema_present_vk::create_metal_surface`; see below. The facade's own
  swapchain test, `wsi_reachable`, uses the headless surface and skips.
- **No dma-buf, and no `sync_file`.** Both are Linux-kernel mechanisms, and
  the `emblema` facade turns their features on for Linux and Android only.
  KosmicKrisp does offer `VK_KHR_external_fence_fd` and
  `VK_KHR_external_semaphore_fd`, which Mesa's common code provides, and
  `Capabilities` reported `sync_file` export and import as available on a
  build that had no call to use them with. Both are now false wherever the
  build lacks the feature.
- **No GLES.** There is no EGL on macOS. The GLES backend compiles and finds no
  display, and its tests skip.

## Presenting

There is no headless surface, so a window is how anything is presented. A
caller with a `winit` window uses `emblema::wsi::create_window_surface` with
the window's handles, as on Linux; ash-window finds or makes the view's
`CAMetalLayer`. A caller that owns its layer -- an embedder with its own view
-- passes it to `create_metal_surface`. Creating windows stays the caller's
business either way.

A layer is sized by its `bounds`, and the surface dictates its extent as a
window's does. One thing found doing it: a `CAMetalLayer` left at its default
bounds, zero by zero, reports no current extent, and then KosmicKrisp calls
every present suboptimal, so every frame rebuilt the swapchain. A layer in a
window has the window's bounds and does not meet this. The tests give theirs
bounds, and resize it, as a window resize would, where they test
reconfiguring.

## What the suite says

`cargo xtask verify` with both drivers installed and none named:

```
1348 passed, 0 failed
    compared 29 of 29 blend modes against the equations on vulkan/auto, 0 in the shader
    compared 30 group composites against the equations on vulkan/auto
    drew 438 of 438 catalog scenes across 1 device(s)
527 skipped
```

No validation errors. The same with `VK_DRIVER_FILES` naming KosmicKrisp
alone.

Until #444 one test failed here, and only here:
`every_corpus_scene_costs_what_it_was_recorded_as` had `round-superellipse`
at 304 vertices where Linux recorded 305. Apple's libm and glibc can differ
in the last bit of a `powf`, and the conic splitting in
`PathBuilder::conic_to` turned that into a vertex: it measured its error by
subtracting two midpoints that agreed to all but a few bits, so the decision
was mostly rounding. It now uses the difference's closed form, and the count
no longer moves with the last bit of its input. The superellipse also takes
its transcendental functions from the `libm` crate, not the system's, so its
outline is the same arithmetic on macOS, Linux and Windows.

Most of the skips are the software reference and GLES, which a Mac has
neither of: the comparisons against a software device have nothing to compare
with. The frame-loop property, which used to ask for the software device
alone and so ran nothing here, now falls back to the default device and holds
byte for byte on KosmicKrisp.

## CI

The `macos` job in `.github/workflows/ci.yml` builds and lints the workspace
on GitHub's Apple-silicon macOS 26 runner, installs the SDK, and asks
`cargo xtask report` for a device. Nothing published says KosmicKrisp works in
a hosted runner's virtual machine, whose Metal may not be Metal 4. Where it
finds a device the job runs the suite. Where it does not, it says so in a
warning and stops, rather than passing a suite that did not run.

On its first run, on #443, it found none: KosmicKrisp makes no Vulkan device
on the hosted runner, so CI covers the macOS build and nothing that draws.
Running the suites needs a self-hosted Apple-silicon runner (#445).
