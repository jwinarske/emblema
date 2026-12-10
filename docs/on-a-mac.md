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
  `emblema_present_vk::create_metal_surface`; see below. So does the
  facade's own swapchain test, `wsi_reachable`, which skipped here until
  #446.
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

### A real window

The playground opens a `winit` window and presents to it through
`create_window_surface` on KosmicKrisp. Its resize sweep,
`EMBLEMA_PLAYGROUND_SWEEP=1 cargo run` from `playground/`, resizes the window
through seven sizes, draws 30 frames at each, and prints what presenting cost.
On the M5 Pro, 2026-12-09 (#446):

```
      asked      window   swapchain presented stale rebuilds      throttle   reconfigures
   1024x640    1024x640    1024x640        30              0            28              2
    400x900     400x900     400x900        60              0            56              3
  1600x1000   1600x1000   1600x1000        90              0            84              4
    333x217     333x217     333x217       120              0           112              5
   1280x720    1280x720    1280x720       150              0           140              6
    900x400     900x400     900x400       180              0           168              7
    768x768     768x768     768x768       210              0           196              8
```

The swapchain follows the window at every size, and the presentation engine
never called it stale: `SwapchainTarget::stale_rebuilds` stays at zero over
210 frames, where a rebuild before every frame is what the zero-bounds layer
and Android in landscape (#423) both did. Each resize costs the one
reconfigure the playground asks for; the first is the `Resized` winit sends
at startup. The throttle waits are FIFO pacing to the display's 120 Hz.

The picture is right at every size, too. With `EMBLEMA_PLAYGROUND_CAPTURE` set
the sweep writes the last frame at each size, read back from the swapchain
image before it is presented. The scene, `rect-fill`, is fitted into the
window at its own aspect and centered, and its white rectangle lands where that
puts it to within its antialiased edge: x 273 to 750 and y 81 to 558 at 1024 by
640, where a scale of five puts it at 272 to 752 and 80 to 560, and likewise at
the other six sizes.

The display was an LG at 2560 by 1440 and a scale of one, so a Retina scale of
two is not measured here, nor is moving the window between displays.
## Shipping an app

An app built on emblema can carry the Vulkan loader and KosmicKrisp inside its
bundle and run on a Mac with no SDK installed, as LunarG recommends (#447).
Nothing in emblema changes for it. `ash` opens the loader by its bare name,
`libvulkan.dylib`, and dyld looks a bare name up in the executable's rpaths;
the loader looks for driver manifests in the bundle's
`Contents/Resources/vulkan/icd.d`, which is how the SDK's own `vkcube.app`
finds MoltenVK. So the layout is all there is to it:

```
Name.app/Contents/
  Info.plist
  MacOS/<program>                          rpath @executable_path/../Frameworks
  Frameworks/libvulkan.1.dylib             the loader
  Frameworks/libvulkan.dylib               -> libvulkan.1.dylib, the name ash opens
  Frameworks/libvulkan_kosmickrisp.dylib   KosmicKrisp
  Resources/vulkan/icd.d/libkosmickrisp_icd.json
  Resources/licenses/                      the loader's and KosmicKrisp's
```

`cargo xtask bundle-macos <program> <Name.app>` makes it from a built program
and the SDK `VULKAN_SDK` names, and signs it ad hoc. KosmicKrisp depends on
nothing outside macOS, so the two libraries are all that travels. MoltenVK is
not bundled: the app gets the conformant driver and only that one.

Tried on the M5 Pro with the `showcase` example, run with every variable that
could point at the SDK removed and no loader anywhere else on the machine.
dyld loaded the bundle's `libvulkan.1.dylib` and the loader the bundle's
KosmicKrisp, and the picture was byte for byte the one drawn through the SDK.
The `macos-suites` CI job does the same on every run.

**Signing.** Ad hoc, which is what was tried, the two libraries keep LunarG's
signatures and only the app is signed. A Developer ID build is different, and
untested here for want of an identity: LunarG signs both libraries with its
own team and with library validation, and an app with a hardened runtime, which
notarization requires, refuses a library from another team. So
`--sign <identity>` signs the libraries with the app's identity as well. The
alternative is the `com.apple.security.cs.disable-library-validation`
entitlement, which weakens the app's own protection for the sake of two files.

**Licenses.** The loader is Apache-2.0 and KosmicKrisp MIT, and each bundle
carries both texts in `Resources/licenses`. LunarG's SDK ships no license
texts, so they were taken from upstream; `xtask/assets/macos-bundle/README.md`
says from where, and what they do not cover. The driver library holds Mesa code
beyond KosmicKrisp's own, so check them against LunarG's licensing registry
before shipping.

A windowed app bundles the same way. The playground, bundled and launched with
`open` as a user would launch it, with nothing in launchd's environment naming
the SDK, loaded the bundle's loader and KosmicKrisp and ran its resize sweep
with the same counts as through the SDK, and the seven frames it captured were
byte for byte the ones captured through the SDK (2026-12-10).

A shell has to be in the desktop's `Aqua` session to try that. One in
launchd's `Background` domain, as a session started from elsewhere can be, still
draws offscreen on KosmicKrisp, and can open no window, by hand or through
`open`; `launchctl managername` says which it is.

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
on the hosted runner. So that job builds, and the suites run in a second one.

### The self-hosted runner

`macos-suites` runs `cargo xtask report` and `cargo xtask verify` on a real
Apple-silicon Mac, with KosmicKrisp named alone (#445). It targets a runner
labeled `kosmickrisp` and is off until the repository variable
`KOSMICKRISP_RUNNER` is `true`. A job whose runner is missing waits a day in
the queue and holds every pull request open meanwhile, so the variable is how
the Mac is added and how it is taken away.

It runs for pushes to `main`, manual runs, and pull requests from branches in
this repository. A fork's pull request skips it altogether. A self-hosted
runner executes whatever the workflow says, on somebody's machine, with its
account's access, so the runner gets an account of its own.

Setting one up:

1. **A standard macOS account for the runner alone**, not an administrator,
   in System Settings, Users & Groups. Nothing of yours goes in it: no SSH
   keys, no credentials, no access to your home directory.
2. **Logged in, and kept logged in.** Metal reaches the GPU only from a
   logged-in session. A runner started outside one finds no device, and the
   job fails saying so. Fast user switching keeps the session alive alongside
   your own. Keep the Mac awake while it serves CI.
3. **The tools, in that account.** The Xcode command-line tools are system-wide
   and already there if `xcode-select -p` answers. Install `rustup` in the
   runner account (`curl --proto '=https' -sSf https://sh.rustup.rs | sh`). The
   job installs the pinned toolchain itself, and the SDK on its first run,
   into `~/ci-cache` (about 1.5 GB), after checking LunarG's SHA-256.
4. **Register it.** In the repository's Settings, Actions, Runners, New
   self-hosted runner, macOS, ARM64: follow the download steps in the runner
   account, then configure it with the extra label:

   ```sh
   ./config.sh --url https://github.com/jwinarske/emblema --token <token> \
     --labels kosmickrisp
   ./svc.sh install && ./svc.sh start
   ```

   `self-hosted`, `macOS` and `ARM64` are added by default. `svc.sh` installs a
   launch agent, which runs in the account's logged-in session, as Metal needs.

   Run all of this in a Terminal opened in the runner account's own desktop
   session, reached by fast user switching, not through `su`, `sudo -u` or
   ssh from yours. The runner keeps the `PATH` it was configured with in
   `~/actions-runner/.path`. Configured from your shell, it carries your home
   directory into every job, and a job log that names it (a `permission
   denied` on a path under your home) is the sign. Writing the runner
   account's own environment back, by running `./env.sh` from that Terminal
   (it rewrites `.path` and `.env`) and then `./svc.sh stop` and `start`,
   puts it right.
5. **Turn the job on.** Settings, Secrets and variables, Actions, Variables:
   `KOSMICKRISP_RUNNER` = `true`.
6. **Hold forks back anyway.** Settings, Actions, General: require approval
   for workflow runs from outside contributors. The job already skips forks;
   this covers a workflow change that forgets to.
7. **Check it.** Run the `ci` workflow by hand on `main`. The job's "Report
   the device" step should list KosmicKrisp, and "Test on KosmicKrisp" ends
   with the census.

To take the Mac away, unset `KOSMICKRISP_RUNNER` first, then stop the service
(`./svc.sh stop`).

### When the job finds no device

"Report the device" prints the reason under `cargo xtask report`'s output.
Two have been seen:

- **The loader is not found.** `ash` loads `libvulkan.dylib` by name, and
  here `DYLD_LIBRARY_PATH` is what points that at the SDK. macOS strips `DYLD_*` variables
  from the environment of a system binary, and every step runs `/bin/bash`,
  so the variable set through `GITHUB_ENV` never reached cargo: the first
  runs on this Mac failed this way, and read as a missing GPU (#445). The steps
  now export it inside their own scripts, after bash has started. By hand,
  `source setup-env.sh` does the same. The hosted runner's "no device" is not
  this: its `vulkaninfo`, which finds the loader through its own rpath, finds
  no GPU either.
- **Metal has no GPU**, in a runner started outside a logged-in session, or
  after a reboot before the runner account has logged in again. Automatic
  login for the runner account avoids the second; macOS does not allow it
  while FileVault is on.
