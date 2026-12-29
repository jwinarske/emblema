# Building for Android

emblema builds and links for Android with the NDK. Its suites run on the
Android emulator, in CI as well as by hand, and on a Mali tablet, and a
NativeActivity presents to an Android window on the emulator and the tablet
(#423). The GLES backend opens Android's default display, and its suites run
offscreen on the tablet.

The emulator figures below were measured on 2026-12-09 with NDK r28c
(28.2.13676358), against an API 34 x86-64 emulator image
(`sdk_gphone64_x86_64`, Android 14), emulator 37.2.12.0. The device figures
are in [On a device](#on-a-device).

## What it needs

- **The NDK, r28c.** CI pins the same version. r28 aligns shared libraries to
  16 KB by default, which current Android requires of an APK's libraries.
- **API level 29 or later.** Android requires Vulkan 1.1 of 64-bit devices
  from Android 10 (API 29), and the renderer asks for 1.1, so that is the
  floor. The NDK's clang wrappers carry the level in their names.
- **The Rust targets**: `rustup target add aarch64-linux-android
  x86_64-linux-android`. The first is the device target and the second is
  what an emulator on an x86-64 host runs.

## Building

No `cargo-ndk` and no `.cargo/config.toml` entry: cargo is pointed at the
NDK's clang through the environment, which is what CI does too.

```sh
ndk=$ANDROID_HOME/ndk/28.2.13676358/toolchains/llvm/prebuilt/linux-x86_64/bin
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$ndk/aarch64-linux-android29-clang \
       CC_aarch64_linux_android=$ndk/aarch64-linux-android29-clang \
       AR_aarch64_linux_android=$ndk/llvm-ar
cargo build --workspace --all-targets --target aarch64-linux-android
```

For the emulator, the same with `x86_64` in place of `aarch64`. The whole
workspace builds and links for both targets with warnings refused, clippy
included, and so does every feature axis of the facade.

### The C library

`libimpeller.so` comes out with every `LOAD` segment aligned to 16 KB,
`libc.so` and `libdl.so` as its only dependencies, and `ImpellerGetVersion`
exported. rustc gives a `cdylib` no soname. Bionic's notes for NDK developers
say every native library must have one from API level 23, so the C API's
`build.rs` names it `libimpeller.so` on Android, and only there.

A small C program built with the NDK's clang `dlopen`s the library on the
emulator, finds `ImpellerGetVersion` and gets `0x20404000` back. It does so
with and without the soname: the soname is there for the rule, not for a
failure seen.

## Running the suites on the emulator

There is no `cargo test` on Android. As on the boards, the test binaries are
cross-built, pushed with `adb` to `/data/local/tmp`, and run from the shell,
which reaches Vulkan without an activity.

```sh
emulator -avd <avd> -no-window -no-audio -no-boot-anim -no-snapshot -gpu host
cargo test --workspace --no-run --target x86_64-linux-android
cargo test -p emblema --features gpu --no-run --target x86_64-linux-android
cargo test -p emblema-hal-vulkan --features gpu --no-run --target x86_64-linux-android
```

Strip the binaries before pushing them (`llvm-strip` from the NDK): unstripped
they come to 2.8 GB, stripped to 420 MB. Run each binary with
`--test-threads=1`, with `TMPDIR=/data/local/tmp`. Suites that read files
from the source tree need them pushed and named, as on the boards:

```sh
EMBLEMA_SHADER_SNAPSHOTS=/data/local/tmp/e/tree/shader-snapshots \
EMBLEMA_GOLDEN_IMAGES=/data/local/tmp/e/tree/golden \
EMBLEMA_COST_BASELINE=/data/local/tmp/e/tree/cost-baseline.txt
```

### What the emulator offers

With `-gpu host` the guest's Vulkan is gfxstream, forwarding to the host's
driver. `cargo xtask report`, cross-built and run in the guest, says:

```
vulkan:0 (vulkan)
  device            AMD Ryzen 9 9950X 16-Core Processor (RADV RAPHAEL_MENDOCINO)
  driver            vulkan 1.3.0
  max texture       16384
  sample counts     1, 2, 4, 8
  advanced blend    no
  dma-buf           import no, export no, modifiers no
  sync_file         export yes, import yes
  scanout           no
  float targets     yes
  render formats    0
```

The host offers 1.4.354; gfxstream offers the guest 1.3. dma-buf import and
export are absent, as #423 expected of Android drivers. The suites that need
them say `skipping: this device cannot allocate exportable images` and count
as passed, as on any device without them. There was no `gles`
entry when this was run: see
[GLES, and a run without it](#gles-and-a-run-without-it).

### What the suite says

120 test binaries, 1,915 tests. 1,884 pass, the named skips among them. The
31 that fail are the four
suites that check the repository on the build host -- `documentation` (21),
`xtask` (5), `licensing` (3) and `dependencies` (2) -- reading `docs/`,
`crates/` and the manifests, which are not on the device. They are host
checks and have nothing to say on a target.

The Vulkan suites pass on gfxstream: `gpu` 7/7, `gpu_draw` 63/63,
`gpu_image` 7/7, the device-loss suites, and the 2D renderer's `end_to_end`.

The golden corpus does not run. It compares against the software
rasterizer's images and asks for a software device, and gfxstream reports the
host's GPU as hardware. The test says `skipping: no software reference` and
passes, as it does on any board without lavapipe.

`-gpu swiftshader_indirect`, the mode a machine without a GPU would use,
crashed the emulator (a segfault in `qemu-system-x86_64-headless`) twice on
this host before the guest finished booting. On a hosted CI runner it boots,
and CI runs the suites there: see [CI](#ci).

## On a device

An Amazon Fire Max 11 (`KFSNWI`): MediaTek MT8188, Android 11 (API 30), with
a Mali-G57 MC2 on Arm's own driver, libmali r26p0. The same day, the same NDK,
for `aarch64-linux-android`: this is the first place the aarch64 build ran.
The binaries were pushed and run as on the emulator above. `cargo xtask
report`, cross-built and run on the tablet, says:

```
vulkan:0 (vulkan)
  device            Mali-G57 MC2
  driver            vulkan 1.1.131
  max texture       16383
  sample counts     1, 4, 8
  advanced blend    no
  dma-buf           import no, export no, modifiers yes
  sync_file         export no, import no
  scanout           no
  float targets     yes
  render formats    0
```

Vulkan 1.1, the floor the renderer asks for. The tablet has no validation
layer, so the suites that use it say `the validation layer is unavailable,
so API use went unchecked`.

120 test binaries, 1,917 tests: the emulator's 1,915 and the two swapchain
tests that presenting added. 1,885 pass, the named skips among them; the
golden corpus skips for want of a software device, as on the emulator. 31 of
the 32 failures are the host checks the emulator fails too: `documentation`
(21), `xtask` (5), `licensing` (3) and `dependencies` (2). The Vulkan suites
pass: `gpu` 7/7, `gpu_draw` 63/63, `gpu_image` 7/7, `end_to_end` 9/9, and the
device-loss suites.

The other failure is
`blend_modes::a_destination_read_in_the_shader_lands_on_each_pixel`, in its
`vulkan, sampled` arm only. That arm forces the sampled destination read, the
one only the GC7000UL's driver uses (#452). The read goes through the linear
sampler and picks up about 1/255 of the neighboring pixel once the
coordinate passes about a quarter of the target. Mali itself fetches the
destination, which is exact, so nothing it draws is affected. The sampled
read now goes through a nearest sampler of its own (#460). With that, on
2026-12-15 at 406823f, `blend_modes` passes 14 of 14 here, the named skips
among them, and the stripes are exact in the `vulkan, sampled` arm too.

The frame app (`android/build-apk.sh arm64-v8a`) presents at 1200x2000 in
portrait and 2000x1200 in landscape, upright both ways. With the tablet
locked it presented four frames, lost the window to the lock screen, and kept
its context: the lock screen takes the window as going to the background does.

## Presenting to a window

`android/` is a NativeActivity that presents a frame to the activity's
`ANativeWindow` through the facade alone: `wsi::create_window_surface` and a
`SwapchainTarget`. It is outside the workspace, as the playground is, because
the glue it needs (`android-activity`) is no business of the library's.
`android/build-apk.sh` builds, packages and signs it with no Gradle, and
`android/README.md` says how to install and run it.

On the API 34 emulator it presents at 1080x2400 in portrait and 2272x1080 in
landscape, upright both ways. The context is made once. When the activity
goes to the background Android takes the window away, and the swapchain and
surface are destroyed with it; when it comes back they are made again on the
new window, with the same context.

**Rotation.** The swapchain used to pass the surface's `currentTransform` as
its `preTransform`. On a display turned to landscape that is a 90-degree
rotation, and passing it on says the frame was drawn already rotated. The
renderer draws upright, so the compositor rotated it a second time and
stretched it to fit. The swapchain now asks for the identity transform
wherever the surface offers it, which every Android surface does, and the
compositor does the rotating, at the cost of a pass on a rotated display.

Android then reports every frame suboptimal while the display stays rotated,
since the swapchain's transform is not the display's. Rebuilding on that
rebuilt the swapchain before every frame: 120 rebuilds in 120 frames in
landscape, 3.3 s where portrait took 2.0. So a suboptimal report is let go
when the chosen transform is all that differs and the size has not changed,
and rebuilds otherwise, as before. Drawing 120 frames back to back again
after the change: landscape rebuilds once, at the turn itself, and then not
at all, and takes 2.2 s; portrait is unchanged.

**Drawing the frame turned.** Leaving the rotation to the compositor costs
more than a pass on the Fire Max 11 (Mali-G57 MC2, 2000x1200 at 60 Hz). The
example, drawing its frame over and over, presented one every 16.7 ms in
portrait, the way the panel lies, and one every 21 to 24 ms in landscape:
frames missed a refresh. The surface query that a suboptimal report costs,
twice a frame, took 6 to 7 microseconds and is not the reason.

`SwapchainTarget::set_pre_rotation` hands the turning to the caller. The
swapchain's images are then made the panel's way round and take the surface's
transform; the caller makes its canvas at the image's size
(`PresentTarget::extent`), puts `SwapchainTarget::pre_rotation` ahead of
everything it draws, and lays the frame out in
`SwapchainTarget::surface_extent`. Nothing else in the renderer changes: the
turn is an ordinary transform, exact quarter turns, and a frame drawn through
it is the upright frame turned, to the bit outside a gradient's dither. With
it on, the example presents every 16.7 ms in all four orientations, upright
in each. It is off unless asked for. The example asks as it makes the target,
with `SwapchainTarget::with_options`, so that one swapchain is made and not two.

Not measured: a frame heavy enough that the two routes could differ in GPU
time, and any device but this one.

**Turning it while frames are drawn** used to lose the device and leave the
window black. Vulkan lets `vkCreateSwapchainKHR` free the images of the
swapchain named as the old one, and Android 11 does. `SwapchainTarget` waited
for the frames in flight only after that call, so a frame presented a few
milliseconds earlier was still drawing into one of them. It now waits first.
On the tablet the example then went through three runs of 12 turns between the
four orientations, where before it failed in every run.

## What is not done

- **GLES in an application.** The backend opens Android's default display
  (`DisplayTarget::DefaultDisplay`) and the suites run on it offscreen. A
  window through GLES has not been tried there.
- **Other GPUs.** One Mali on Arm's driver is measured. Adreno, PowerVR,
  and Mesa's Turnip and PanVK on Android are not.
- **`AHardwareBuffer`**, Android's own buffer sharing
  (`VK_ANDROID_external_memory_android_hardware_buffer`), is not used and is
  out of #423's scope.

## CI

The `android` job in `.github/workflows/ci.yml` installs NDK r28c through the
SDK manager, then for `aarch64-linux-android` and `x86_64-linux-android`:

- builds and links the workspace, every Cargo target of every crate;
- builds every feature axis of the facade, and `gbm`;
- runs clippy with warnings refused;
- reads `libimpeller.so` and fails unless every `LOAD` segment is aligned to
  16 KB, its soname is `libimpeller.so`, and it exports `ImpellerGetVersion`.

### GLES, and a run without it

Android's EGL has neither Mesa's surfaceless platform nor GBM, so until the
default display was a target every GLES test there skipped and passed. A test
that finds no context still passes, but where it asks through
`emblema_hal_gles::Validated`, as most do, its process now prints `GLES NOT
TESTED` with the reason, past the harness's capture, and
`EMBLEMA_REQUIRE_GLES=1` makes it fail. The facade's own tests ask through the
facade and still skip quietly; `cargo xtask report` says whether there is a
GLES device at all. The `verify` job and the emulator job
set it. On a board, set it for any run meant to cover GLES.

The emulator job asks for ANGLE in the guest (`-feature GuestAngle`), over the
same SwiftShader. Without it the guest made no GLES context. ANGLE files a note
that reading pixels stalls the GPU at high severity, which the driver-message
check would count as an error; that note alone is excused, on ANGLE alone.

On the Fire Max 11 (Mali-G57 MC2, Arm's driver, OpenGL ES 3.2) with it set,
2026-12-26, the test kit's and the GLES backend's 42 binaries ran and two tests
failed. `the_pieces_of_one_call_do_not_erase_each_other` is #605.
`the_shader_blends_them_as_the_unit_does` compares two ways of blending; they
agree to one level inside a shape and differ by up to 13 on some pixels at
an edge, alike on Vulkan and GLES. Only a device with the
`avoid-mixed-blend-factors` workaround takes the second way, and this one
does not.

### The suites in the emulator

The `android-emulator` job runs them on every change, in an API 34 x86-64
emulator on a hosted runner, which has KVM and no GPU. The guest's Vulkan
comes from the emulator's own software renderers, and a probe on the runner
on 2026-12-10 (emulator 37.3.10.0) found all three modes boot. The job takes
whatever emulator and image the SDK offers when it runs, so this table can
drift; the job checks by name that the guest's device is SwiftShader before
it runs anything, and fails if not.

| `-gpu` | guest's device | samples |
|---|---|---|
| `swiftshader_indirect` | SwiftShader Device (Subzero), Vulkan 1.3 | 1, 4 |
| `guest` | llvmpipe (LLVM 21.1.8), Vulkan 1.3 | 1, 4, 8 |
| `host` | llvmpipe (LLVM 21.1.8), Vulkan 1.3 | 1, 4, 8 |

`guest` and `host` both give the guest the lavapipe the emulator bundles, not
the runner's, and lavapipe is what the `verify` job runs on already. The job
uses SwiftShader, a second CPU implementation. None of the three offers
advanced blending, dma-buf or `sync_file`.

The job builds the test binaries as above, leaves out the four suites that
read the repository (`documentation`, `licensing`, `dependencies` and
`xtask`), boots the emulator, and runs the other 116 one thread each. Build,
boot and run took 16 minutes on the first run. The guest has no validation
layer, so the suites that use one say so and run unchecked, as on the
tablet.

SwiftShader found four tests that failed there and nowhere CI ran before. All
four are fixed, and the job skips nothing.

Two were in `gradient_routes`, whose two routes differed by two levels
(#463). SwiftShader snaps vertices to a sixteenth of a pixel, the coarsest
Vulkan allows, where lavapipe snaps to a 256th, and the interpolated route has
a vertex at every stop. The tests now allow what the device's own grid can move
a stop by, which on lavapipe is under a level, and run here.

On a Linux host the emulator's SwiftShader also runs as an ordinary Vulkan
driver: `VK_ICD_FILENAMES=$ANDROID_HOME/emulator/lib64/vulkan/vk_swiftshader_icd.json`
puts it under any suite. #463 was reproduced and fixed that way.

`a_texture_is_placed_in_a_device_block_on_any_device` failed too: an 8 MiB
texture got an allocation of its own (#462). gfxstream over SwiftShader lists
two memory types, one the host maps and one it cannot, and a color image may
use only the first. The context sized its blocks from the types the device lists,
saw one the host cannot map, and kept the host's small block size for the type
every texture lands in. It now asks a small image which types a texture can
reach, and the test runs here.

`a_destination_read_in_the_shader_lands_on_each_pixel` failed in its sampled
arm, as on the Mali tablet (#460): the sampled destination read went through
the linear sampler and mixed in the neighboring pixel. It now has a nearest
sampler of its own, and the test runs here.

It also found the golden corpus taking SwiftShader for its reference. The
corpus asks for a software device, and its images are lavapipe's renders, at
lavapipe's tolerances, so 10 of 64 scenes failed against another rasterizer.
The test now compares on lavapipe alone and skips on any other CPU device, as
it does on a board without one.

The device results above were run by hand.
