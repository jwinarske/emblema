# Changelog

This file starts at the point there was a version on a registry to anchor it
to. Everything before that is in the commit history, which is written to be
read: a commit here explains why a change is shaped the way it is rather than
restating what moved.

Dates are the day a version reached crates.io.

## Unreleased

**A frame of many passes is drawn whole on Mesa's driver for PowerVR.** On a BeaglePlay a frame
of 33 passes or more, as one with many large advanced blends has, came out with parts missing
about one time in three: the kernel's driver drops commands that do not fit its queue, and the
GPU is reset. There emblema now hands such a frame over in several submissions of at most 16
passes. That driver waits in each for the one before, so submitting a long frame takes until
all but its last part is drawn. The workaround is `split-long-submissions`, on for that driver.
What the `gpu` module submits is not split. `VulkanContext::submissions` counts a frame handed
over in parts as one.

**A window on VeriSilicon's Vulkan driver can grow.** On an i.MX 8M Plus that driver gives the
size of the last swapchain as the most any surface allows, so a window on Wayland could be made
smaller and never larger again: what was drawn into it was cut off. The limit is now the
device's own there. The workaround is `ignore-surface-size-limit`, on for that driver, and the
validation layer, which believes the driver, reports
`VUID-VkSwapchainCreateInfoKHR-pNext-07781` for each swapchain larger than the last.
`swapchain_extent` in `emblema-present-vk` is new: the size emblema gives a swapchain, for a
caller that makes its own.

**A frame that uploads more than 32 MiB no longer allocates it again every time.** On Vulkan
the upload buffers kept between submissions were held to 32 MiB, so a frame that used a little
more had one freed and made again each time: on a Raspberry Pi 5, 9 ms for one of 24 MiB.
Vertices, indices and materials of sizes that drawing used a few submissions before are now
kept besides, up to 96 MiB with the rest. Images' buffers are still held to 32, and every
buffer is still freed once 16 submissions have finished without it.
`VulkanContext::kept_upload_bytes` can be up to 96 MiB for it.

**Filling a path far from the origin no longer panics.** With an arc of no height in it, from
coordinates of about 16,000 on, or as a plain polygon from about two million, a path could
index lyon's spans out of bounds, in a release build as well. Rarely: about one in 55,000
shapes made to do it. `lyon_tessellation` 1.0.23 is required now, with which none of them does.
Other fills have the triangles they had, but for a few as far away, where lyon's own errors
were handled differently.

**Strokes wider than their segments have fewer spikes.** Where a line's segments are shorter
than its width, the inside of a corner could stick out of the stroke, by over 3 pixels at a
width of 20 and by more with a miter join. Between straight segments it no longer does; some
curves still do it. Such strokes look different for it, a few with a miter join cover a little
less than they did, and a translucent one can be darker at such a corner, where more of it is
drawn twice. All of it comes with the same version of lyon.

**Layers on a `Bgra8Unorm` frame are `Bgra8Unorm`.** They were `Rgba8Unorm`, and since a
pipeline is made for one format, whatever a layer held was built a second time for the order
of the channels alone. On an i.MX 8M Plus, where one takes 0.3 s, the first partly repainted
frame of an application took 2.08 s and takes 0.11. Now a layer and the frame share
pipelines, and what `prepare_pipelines` builds for `Bgra8Unorm` serves its layers as well:
an application that prepared `Rgba8Unorm` for those too can leave that out. A ten-bit frame
still has `Rgba8Unorm` layers, to be prepared for by themselves. A caller of
`execute_layers` gets this from `PixelFormat::intermediate`.

**A pass after a cut is drawn as the part of the target it changes.** A blend the shader does,
or a backdrop filter, ends the pass under it, and the next one began by drawing the whole
picture again however little followed. Where what follows lies in a box of at most half the
target, that box is now drawn by itself and copied into the picture. One Rive animation takes
17.4 ms of a Raspberry Pi 5's GPU a frame, from 19.1, and 60.4 of a Pi 4's, from 69.5. The
picture is the same but for a level of rounding here and there and a few samples on edges.
`Recording::passes` can therefore hold a pass smaller than the picture it makes: a caller who
runs the passes itself, rather than by `execute` and the calls beside it, has to look at
`Batch::lands`, or to ask for whole passes with `Canvas::keep_passes_whole`. New: `HalContext::record_copy_into`, which a backend from elsewhere has to have
for such a recording.

**Pixels written into a part of a texture no longer wipe what lies beside it on a Raspberry
Pi.** Its Vulkan driver, V3DV, could lose pixels next to a copy made of whole tiles of the GPU's,
far into a large texture: 64x64 pixels written at (1856, 1856) of a 2048x2048 texture took
12,288 others with them. `write_texture_region` and the `gpu` module's copies into a texture
now make such a copy in two. A write of 64x64 takes 0.07 ms more on a Pi 5 and 0.17 on a Pi 4,
and one of 512x512 0.2 and 0.5. Nor does a copy between compressed textures of the `gpu` module
write past its region there, as it did where a side was no power of two in blocks; it is made in
a copy for each, from three for 256 texels to some hundred for 4092. What can't be had so is
refused there: one texel or block by itself in the last corner of a large texture, where that
begins on a tile, and between compressed textures a part that takes in a block cut short by the
edge, which the driver left out. The workaround is `split-copies-onto-tiles`, on for that driver.

**How many memory blocks a run used can be told from how many it held.**
`memory_blocks_peak` counts a held block whether or not anything was ever in it, so a
program that held what its last run said held it for good. `memory_blocks_used_peak`, on
`Context` and `VulkanContext`, leaves those out and is what to pass to `hold_memory_blocks`
on a later run; `VulkanContext::memory_blocks_used` is how many there are now.

**Holding memory blocks costs one allocation for each.** `hold_memory_blocks` on a context
in use could make two blocks to hold one more, or make one and hold none. It now has at
least as many as asked, those in use among them, and makes only what is missing, so a
program can also raise the count by one between frames. A held block had 64 KiB nothing
else could use, and now has none. Where the driver has no memory for something else, an
image too large for a block perhaps, held blocks with nothing in them are given back one by
one until it has; `VulkanContext::release_empty_blocks` gives them all back. Held blocks
take no more than half of a heap.

**A memory block that empties is kept for the next frame.** A block was given back to the
driver as soon as nothing was in it, unless it was the last of its kind, so a frame whose
textures took one block more than what lives between frames had one made and freed every
time. One emptied block of each memory type is now kept, until work finishes ten seconds or
more later. A Rive animation that did so at 1280x720 takes 21.7 ms a frame on a Mali-G610
where it took 23.9, with no more memory taken at the most. It counts in `memory_reserved`,
and `release_idle_buffers`, `release_upload_buffers`, `release_pass_buffers` and an
allocation that finds no memory give it back at once.

**A draw under a path clip covers little more than the clip.** The stencil refuses what a
draw covers outside its clip, and each pixel refused costs the GPU something. A draw is now
kept by scissors to where the clip's shape lies, in bands of rows where that is worth the
extra draws, and a clip is undone by its own shape where that is less than the box around
it. A Rive animation of many clipped shapes takes 19.1 ms of GPU time a frame on a
Raspberry Pi 5 at 1280x720 where it took 23.7, and 67.7 on a Pi 4 where it took 76.4, for
0.4 and 2 ms more of recording it. One of fewer takes 6.4 where it took 6.9, and 17.5 where
it took 18.6. The picture is the same. `Batch::confine_to_clips` does it, for a program
that builds its own batches.

**A clip that changes nothing is not drawn.** `clip_path` recorded a draw into the
stencil for any path, and `restore` another that undoes it. Outside a layer, neither is
recorded now for a rectangle around the whole target, or around the scissor in force,
which is how an animation clips to its artboard. A clip that is made again right after
it was left, by the same path under the same transform and scissor, takes back the draw
that undid it, so shapes drawn one by one behind one mask draw the mask once. A Rive
animation of many masked shapes takes 34.5 ms of GPU time a frame on a Raspberry Pi 5 where
it took 43.4, and one of fewer 6.0 where it took 7.6. The picture is the same, but for an opaque
fill of the whole target behind such a clip: it is now seen to be one, and a `Multiply`
over it is then blended by the device, which can be a level off.

**What is hidden whole is not drawn.** An advanced blend that the shader does ends the pass
and starts another, which begins by drawing all there was again. Where the blend covers the
whole target, as a wash of light over a picture does, that is no longer drawn: the blend
has read it already and writes the finished color. Images and shapes with a shader of their
own that lie wholly under an opaque rectangle on the axes are left out as well, where only
colors and gradients were. A Rive animation with such a wash takes 23.8 ms of GPU
time a frame on a Raspberry Pi 5 at 1280x720 where it took 25.0.

**Gradients of two colors cost less to draw.** The shader for the commonest gradients drew
two to four colors, and a GPU that runs both ways of a choice paid for four whatever a
gradient had. One of two now has a pipeline or program without the rest. On a
Raspberry Pi 5 a Rive animation of many shapes takes 25.0 ms of GPU time a frame where it
took 26.4, and one that is mostly gradients 3.4 where it took 4.3.
`prepare_pipelines` builds both, 20 pipelines at one sample and four where it built 16,
in 4 ms more there, and 10 ms more on GLES; an application that prepares nothing compiles
one more for its first gradient of the other kind. A gradient the shader blends with what
is under it is as before, and so is any on GLES under `keep-uniform-arrays`.

**Large shapes in advanced blend modes cost less to draw.** Where the device cannot
blend by `Multiply`, `Overlay`, `SoftLight` and the like itself, the shader does, and
that shader held all fifteen modes. It now holds the draw's own alone, on Vulkan and
GLES. A Rive animation with two such shapes over the whole screen takes 26.5 ms of GPU
time a frame on a Raspberry Pi 5 where it took 35.0. The first draw in each mode compiles
that mode, in less time than all of them together took; an application that draws with
several compiles as many. `prepare_variant` and `prepare_variant_at` with
`reads_destination` compile every one, which took three to eight times as long there as
the one shader did, and the new `prepare_blend` compiles one.

**Memory the GPU may be using is not freed after a wait that failed.** On Vulkan a
wait for a submission can fail for want of memory, which says nothing of whether
the GPU is done. Waiting submissions, retiring a deferred one, recording a lost
device, and destroying or rebuilding a swapchain then freed what the work used all
the same. They now wait another way, and again until the GPU is done or lost, however long
that takes. A loss that such a wait finds is recorded with the context. No crash
from it was reported.

**A window's swapchain gets the memory kept for later draws.** Where the driver had
no memory for a new swapchain, as a window was resized, making it failed, though
the context was keeping buffers for later draws and readbacks. They are now given
back, and the swapchain is asked for once more, by which time the old one's images
have gone too. `VulkanContext::hold_memory_blocks` gives them back as well where
there is no memory for a block, before it holds fewer than asked. No failure from
either was reported.

**A lost device that a submission's fence finds is known to the context.** Where
`wait` or `is_signaled` on a `VulkanFence`, or `DrmScanoutTarget::wait_for_rendering`,
was the first to be told that the GPU was lost, `is_lost` went on answering `false`
until the context's own next call, unless the application passed the loss on with
`mark_lost`. It no longer has to.

**An idle application can free its upload buffers and keep the one pictures are
exported through.** `Context::release_upload_buffers` frees both, so an application
that calls it when it has nothing to draw paid for the export's buffer each time,
if its pictures were exported seconds apart from a screen that was not moving.
`Context::release_idle_buffers`, and the same on `VulkanContext`, leaves that one
until it has been unused for ten seconds, and returns how much of that is left:
call it again then, and after each later export, since nothing else frees it while
nothing is drawn.

**A lost device that a `SubmissionWaiter` finds is known to the context.** Waiting
on another thread, it was told of the loss and `VulkanContext::is_lost` was not,
until the context's own next call ran into it. An application that calls
`mark_lost` for what a waiter returns no longer has to.

**A window's swapchain can be made once with what it needs.**
`SwapchainTarget::set_keep_contents` and `SwapchainTarget::set_pre_rotation` make
the swapchain again, so an application that turned one on for a new window paid for
two. `SwapchainTarget::with_options` takes both as the target is made. On a
Raspberry Pi 5, that second swapchain took 14 ms for a 1280x720 Wayland window and
28 ms for a 1280x1440 one.

**Pictures drawn in another format than the frame's share its multisample
buffer.** On Vulkan a pass's multisample buffer was kept for one format, so a
picture drawn in eight bits between the frames of a ten-bit display had one made
for it, and again after each second or so without one. Targets of one size and
sample count now go through one buffer's memory where their pixels are the same
size, such as `Rgba8Unorm`, `Bgra8Unorm` and `Rgb10A2Unorm`. On a Raspberry Pi 5,
drawing a 1280x1440 picture and starting its read, now and then between frames of
another format, takes 9.3 ms where it took 19.6, and 28 MiB less is held.

**A display target can keep the buffers its whole frames are drawn through.** An
application that repaints only what changed draws through small buffers, and the
full-size ones were freed after a second or so without a whole frame, which then
made them again. `SwapchainTarget::set_keep_pass_buffers` and
`DrmScanoutTarget::set_keep_pass_buffers`, off by default, keep those of the
target's size, through a resize too. They make nothing ahead of the first whole
frame, and `VulkanContext::release_pass_buffers` still frees them.
`VulkanContext::hold_pass_buffers` does the same for any other target, for as long
as the caller has the `PassBufferHold` it returns. An image shared with a display
or another device now also has these buffers freed for it where memory is short.

**A lost device that a pending read finds is known to the context.** Where
`PendingRead::wait` or `PendingRead::finish` was the first to be told that the GPU
was lost, `Context::is_lost` went on answering `false` until another call ran into
it, and an application that was not drawing never heard of it. `is_lost` now
counts what its reads were told. `PendingRead` has not been in a release.

**The Vulkan call that finds the GPU lost says so.** The context's submission or
wait that was first to be told returned `Error::Backend`, with the loss only in its
text, and `Error::DeviceLost` came from the calls after it. It is now
`Error::DeviceLost` from the first. This had been so since 0.7.0.

**Dropping a context waits for all of its `gpu` work.** It gave ten seconds to
what it was still waiting for, such as texture writes and dropped submissions, and
then freed what they used whether or not the device had finished. A device that
took longer would have been using freed memory; no such crash was reported. It now
waits until the device has finished or is lost, and so for as long as a driver lets
a shader that never ends run.

**Reading images back again and again costs less on Vulkan.** Each
`Context::read_image` made a buffer and freed it, and where no memory block had
room, that was a block taken from the driver and given back. The buffer is now
kept for the next read of its size. On a Raspberry Pi 5 with 16 MiB blocks, a
1280x1440 image takes 5.9 ms where it took 14.0. The first read costs what it did,
and so does one where a block had room, 5.9 ms. One buffer is kept, of at most
32 MiB, and with it the block it is in, until more than 60 frames have finished
without it over at least ten seconds: there, a picture exported every second or two
took 3.2 ms of the drawing thread, where 8.7 with the buffer kept for one second.
An application that reads once and stops
drawing holds it until it calls `release_upload_buffers`, which frees it too.
`VulkanContext::kept_readback_bytes` says how large it is.

**A picture can be read back without holding the thread that draws.**
`Context::read_deferred` and `Context::read_image_deferred` start a read and
return a `PendingRead` at once. It can be sent to another thread, which waits
for the device and copies the bytes out there. The surface or image may be drawn
into, written or destroyed meanwhile, and the bytes are what it held when the
read was started. On a Raspberry Pi 5, for a 1280x1440 image, the call holds its
thread for 0.02 ms where `read_image` holds it for about 6, and the bytes arrive as
soon. Where no memory block has room for the first read, making one is still on
the calling thread. Up to eight may be pending on Vulkan. On GLES, where a
context belongs to one thread, the call reads and waits as before. In
`emblema-hal-vulkan` it is `VulkanContext::read_texture_deferred`.

**A picture can be drawn without waiting for the GPU.** `Context::draw_with_images`
waits on Vulkan until the GPU has drawn the surface, which holds the thread that
calls it. `Context::draw_deferred` records the picture, which goes to the GPU with
the next submission the context makes, such as the read that
`Context::read_deferred` starts. The images it draws may be written or destroyed
before that, and after such a read; its documentation says when to wait. On a
Raspberry Pi 5, drawing a still 1280x1440 picture to export it holds fl-engine's
drawing thread for 0.5 ms where it held it for 7.2, and the bytes arrive as soon. A
picture of many large layers can still be waited for. In `emblema-core` it is
`execute_recorded`.

**A second frame can wait in line for the display.** `DrmScanoutTarget` gives
the display one frame at a time, and waits until it is shown before it gives the
next, so one that takes too long holds up the one after.
`DrmScanoutTarget::set_frame_in_line` lets a second wait behind the first. It is
off unless turned on, since each frame is then shown up to one frame later: good
for an animation, and not for what follows a finger. fl-engine measured it on a
Raspberry Pi 4 at 1280x1440, on Rive files, with a ring of four against one of
three without it: 39.0 frames a second where there were 35.9, and 43.0 where
there were 39.7, with the median time from submission to screen up from 59 to
76 ms, and from 53 to 70. Where the GPU was the limit it gained nothing, 27.4
both ways, and that time went from 95 to 129 ms.

It needs an output that says it takes two, by the new
`ScanoutOutput::commits_ahead`. That answers one unless an output says
otherwise, so an output outside this workspace goes on as it was. `KmsOutput`
takes one, and turning this on is refused there.

### Fixed

- `emblema-hal-vulkan`: a submission that fails while a texture is destroyed is
  reported, by the next submission. Destroying one can submit what was recorded, and
  where that failed the pictures and uploads in it were dropped and nothing said so.
- `emblema-hal-vulkan`: every texture that work used can go on being used after its
  submission failed, holding what it held before: one drawn into, sampled, copied,
  written or read. The next use named a layout the texture was not in, which is
  undefined, and returned no error.
- `emblema-hal-vulkan`: the destroyed textures held for pictures read without waiting
  are bounded for all of them together. Those that recorded work still uses, a picture's
  layers above all, are held until it is done, to 64 MiB for each submission or a
  thirty-second of the device's memory if that is less, and up to eight reads could each
  hold that. Now all of them stay within twice that, and past it destroying another
  waits for the oldest read. For a texture destroyed after its read was started the
  bound is twice what it was, and where it has to wait it waits for the oldest reads,
  and no more than it takes, instead of for every one.
- `emblema-hal-vulkan`: the multisample and stencil buffers of pictures read without
  waiting are bounded for all of them together. A pass holds its buffers until it is
  done, and only those of work not submitted yet were counted, so up to eight reads of
  pictures with layers of many sizes could hold as many sets. Now a pass that needs a
  buffer of another size waits for the oldest read where the buffers in use would take
  more than 512 MiB, or an eighth of the device's memory if that is less, and reads
  hold enough that nothing else uses. Layers of the same sizes share their buffers and
  wait for nothing, as before. What one picture or the frames in flight take by
  themselves is not bounded by this, nor are buffers kept for the next frame.
- `emblema-hal-vulkan`: an image shared as a dma-buf, imported or made to be
  exported, is cleared by a pass where nothing is drawn into it, as a display frame
  is. It was cleared by a copy, which it was not made for: drawing a recording that
  only clears into one was a validation error, though the pixels were right on the
  drivers it was seen on. A wrapped image is cleared so too, except by `clear_texture`,
  which goes on needing one made to be copied to. `write_texture` into a shared image
  is now refused, as `copy_texture` is, and so is `clear_texture` of one imported to
  be sampled: write an ordinary texture and draw it into the shared one.
- `emblema-hal-vulkan`: a pass that clears its target comes after work outside emblema
  that left it in a layout such as `GENERAL`, by `VulkanTexture::assume_layout` or
  `wrap_image`. It was ordered after a copy, a draw or a pass and nothing else, so
  what was cleared could be written over.
- `emblema-hal-vulkan`: a pass that clears its target waits for a copy still
  reading the target. Only a texture copied with `record_copy_texture`, and then
  drawn over before anything had waited for the copy, could meet this.
- `emblema-present-drm`: a resize that fails while making its new buffers can be
  asked for again. It left the buffers made before the failure in place, so the
  same size asked for again reported success with too few of them, and a later
  frame could time out waiting for one. It now leaves none, frames are refused at
  once, and the next resize or `recover` makes them all.
- `emblema-present-drm`: a resize on a lost context is refused before it touches
  anything, so the screen keeps the last frame. A resize that makes the buffers
  again after a failed `recover` keeps the refresh rate. One on a recovered
  context no longer has `completed_serial` stop short of the lost device's work.

## 0.10.0 — 2026-12-28

Eighty-eight pull requests past 0.9.2, #487 to #628. Most of them make a frame
cost less, on a Raspberry Pi above all: flat fills, gradients, layers and blurs
have cheaper shaders, small blends and path clips cost what they cover and not
the whole target, and backdrops that lie apart share one copy of it. The rest
put right pictures that came out wrong, hold less memory, and give a display
target ways to be asked without waiting.

It is 0.10.0 because `emblema-hal`, `emblema-shaders`, `emblema-hal-vulkan` and
`emblema-hal-gles` break a direct dependent, as `cargo semver-checks` finds
against 0.9.2. In the `emblema` crate itself it finds nothing removed, but the
types below are reached through it too.

### What breaks

- `emblema-hal`, new values of enums that a `match` may name in full:
  `MaterialVariant::Gradient`, `PlainImage` and `OneColor`, `Sampling::Halving`,
  `BlendFactor::OneMinusSrcColor` and `Capability::MixedBlendFactors`. Where
  they went in, the values after them have other numbers.
- `emblema-hal`, new public fields, so a struct literal that names every field
  stops compiling: `BatchDraw::destination_region`, `dither_from`, `pieces`,
  `onto_opaque` and `offset`, `ShaderVariant::places_dither`,
  `TextureDescriptor::lasting` and `Capabilities::mixed_blend_factors`.
- `emblema-hal`: `HalContext` requires `write_texture_region` and
  `copy_texture`.
- `emblema-hal`: `BatchDraw::to_uniform_sampling` takes whether the device
  blends the target, and its closure answers with a `SampledTexture`, not an
  extent.
- `emblema-hal`: `BlendMode::factors` answers for `Screen`, where it gave `None`
  for every advanced mode. Ask `is_advanced` whether a mode is one.
  `Capability::ALL` has fifteen values, from fourteen.
- `execute_layers`, on Vulkan, returns with the layers recorded and not yet
  submitted. The next submission takes them; a caller that makes none, or that
  submits to `raw_queue` itself, calls `finish_recorded` first.
- `emblema-shaders`: `SolidKinds` has ten values, from five: `Gradients`,
  `PlainImages`, `PlacedCore`, `PlacedGradients` and `OneColor` are new.
  `SolidVariant::COUNT` is 120, from 60, and `overrides()` has twelve entries,
  from eight.
- `emblema-hal-vulkan`: `ContextConfig` has a new field, `workarounds`, and
  `sample_destination` is gone; set `Workaround::SampleDestination` to
  `Setting::On`. `sampling::Bindings::destroy` is now `release` and takes the
  context by `&mut`.
- `emblema-hal-gles`: `GlesConfig` has a new field, `workarounds`. The
  environment variable `EMBLEMA_GLES_KEEP_V3D_ADVANCED_BLEND` is gone; use
  `EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off`.
- A backend outside this workspace has more to follow than the compiler says: it
  puts a draw where `BatchDraw::offset` says, blends by
  `BlendMode::factors_on_opaque` where `onto_opaque` is set, draws with the
  `Placed` shaders where `ShaderVariant::places_dither` is set, and binds a
  nearest sampler where `Material::binds_nearest_sampler` says yes, which it now
  does for images and meshes too. One that packs its own uniforms passes on
  `destination_region` and `dither_from`.

`FrameSerial` moved to `emblema-present` and is still found where it was.

### What to check when upgrading

- **Advanced blend modes through GLES** on Mesa's radeonsi, which is any AMD GPU
  there, and on Mesa's Panfrost on a Mali-T860 or Mali-G52. The driver's own are
  wrong, so `advanced_blend` is now false, and a canvas is refused these modes,
  all but `Screen`, unless it is made
  `with_advanced_blends_in_shader(!capabilities.advanced_blend)`.
- **Calls that are now errors.** Drawing twice into one acquired frame of a
  `SwapchainTarget`; on Vulkan, a pass into a texture made without
  `usage.render_target`; a texture with more mip levels than its size has, or
  with both mip levels and samples; a deferred submission with a blend mode the
  device cannot do; and on an i.MX 8M Plus, importing a dma-buf to draw into and
  `DrmScanoutTarget::with_gbm`.
- **Pipelines prepared ahead.** A flat fill is `MaterialVariant::OneColor` where
  it was `Core`, a plain gradient of two to four stops is `Gradient` where it was
  `Core`, and a layer or a plain image is `PlainImage` where it was `Image`.
  `prepare_pipelines` builds the first two itself. A variant left out of a list
  for `prepare_variant` changes no picture: it compiles in the frame that first
  needs it.
- **A Mali-G52 under Mesa's PanVK** needs a call to be right: give each canvas
  `with_mixed_blend_factors(capabilities.mixed_blend_factors)`.
- **A canvas that blends in the shader**, on a float target that holds colors
  outside zero to one, or a 32-bit float one the device cannot blend, has to be
  given `Canvas::with_advanced_blend_factors(false)`.
- **`Error::Timeout` from a window.** `SwapchainTarget::reconfigure`,
  `set_pre_rotation`, `set_keep_contents`, and an acquisition that has to
  rebuild, answer it when the frames in flight take more than 5 seconds, and can
  be called again. `acquire` answers it, where it was
  `Error::Backend`, when the display gives back no image in time.
- **`draw_points`** follows Impeller in four things that show, among them that a
  butt cap draws a square and a width of zero draws nothing.
- **Memory.** The default Vulkan blocks are 32 MiB, down from 256 MiB for the
  device and 64 MiB for the host. An application that uploads or reads back
  images of about that size every frame may want larger ones.
- **A batch read after recording.** For most plain fills the color is on the
  vertices, premultiplied, and the `Material` is white.
- **On Windows**, `DevicePreference::Auto` takes a GPU's own driver over Dozen,
  so it can choose another device than before.
- **Size.** The built-in shaders are about 1 MB larger for each backend built in.

### Drawing that costs less

**One color is drawn by a shader of its own, and a clip's mask by none.** Both
went through the shader that also draws glyphs and the rarer gradients. V3D runs
both sides of nearly every branch, so a flat fill paid for all of it, and a mask
for that and wrote no color. GPU time a frame, on displays of 1280x1440:

| Rive file | Raspberry Pi 4 | Raspberry Pi 5 |
|---|---|---|
| hero | 44.0 ms, now 25.6 | 11.4, now 9.9 |
| rewards | 56.6, now 36.6 | 14.0, now 11.0 |
| hunter_x_v2 | 263, now 172 | 63.3, now 47.5 |
| tiger | 129, now 66 | 36.4, now 28.2 |

`MaterialVariant` has a new value, `OneColor`, which `Material::Solid` asks for
where it asked for `Core`; `ShaderVariant::ONE_COLOR` is the plain one. Prepare
it where you prepared `CORE` for flat fills. `prepare_pipelines` builds it,
four pipelines more, or two at one sample. The picture is the same, to a
rounding step through GLES on a target of floats or of ten bits. Text between
fills is now a change of pipeline each way: nothing measurable through Vulkan,
and about 10 us each on a Raspberry Pi 4 through GLES. On GLES a mask is drawn by the one-color
shader, a program there having to have a fragment stage. Vivante's drivers
crash with either half of this, and Mesa's KosmicKrisp leaves pixels clipped
after such a mask is undone: under a new workaround, `shade-stencil-masks`, a
mask keeps its fragment stage on both, and under `keep-uniform-arrays` GLES
draws one color as before.

**A strip blended in an advanced mode no longer costs a pass over the whole
target.** What is under a small shape is drawn again into a small texture in
place of cutting the pass, and a shape longer than 512 pixels was never small.
Now one about 115 pixels deep or less can be, across the target or down it,
where the texture for it is no more than a quarter of the target. Two such
textures at most between cuts, each holding what strips fit in it, and none in
a layer.

**Plain fills of different colors are one draw.** A fill's color goes on its
vertices, and draws that follow one another and differ in nothing else are
joined once the pass is finished (`Batch::join_draws`). On a Raspberry Pi 5 the
Rive file tiger went from 14,000 draws a frame to 256, from 28 to 21 ms of GPU
time, and from 6.7 to 7.2 frames a second. What reads a plain fill's color from
`BatchDraw::material` now finds white there for most, and the color,
premultiplied, in `Vertex::color`.

**A shape blended where it cannot be seen no longer costs a pass.** Where the
shader blends an advanced mode, a draw needs a copy of what is under it, which
is a pass over the whole target. The copy was made before asking whether the
draw shows at all. A shape or a line that lies off the target, or outside the
scissor or a shaped clip in force, is now left out first. Not in a layer, not
on a frame that was never cleared, and not for a blurred or filtered paint,
points, glyphs, sprites or meshes, which still make the copy.

**`Screen` no longer copies what is under it.** Its formula is blend factors
on premultiplied color, so the blend unit does it on every device: a canvas that
blends the advanced modes in the shader cuts no pass for a fill or a layer
composite in `Screen`, and a device without the advanced-blend extension no
longer refuses it. A stroke and a mesh, whose triangles can overlap, still read
a copy on such a canvas, which blends them once. New are
`BlendFactor::OneMinusSrcColor` and `BlendMode::needs_advanced_equation`, which
is what to ask of a mode before using it on a device without the extension:
`is_advanced` still says yes to `Screen`. A canvas whose target holds colors
outside zero to one, or is a 32-bit float one the device cannot blend, should
turn this off with the new `Canvas::with_advanced_blend_factors`: the blend unit
does not hold a color to that range as the shader does, and does not blend the
other at all.

**`Multiply` no longer copies what is under it where that is opaque.** Over an
opaque destination it has blend factors as well, and a canvas that blends the
advanced modes in the shader leaves it to the blend unit where it can tell that
its target is opaque: cleared to an opaque color, or covered by an opaque
`draw_rect` with nothing clipping it, with nothing drawn since that can lower its
alpha. Elsewhere, and for strokes and meshes, it reads a copy as before. A
`Batch` recorded by hand says so with `Batch::set_onto_opaque`; `BatchDraw` has a
new field, `onto_opaque`, and `BlendMode` two new questions,
`factors_on_opaque` and `keeps_opaque`.

**A small draw in an advanced blend mode no longer costs a pass over the whole
target.** Where the canvas blends these modes in the shader it cut its pass
for nearly every such draw among others, to copy what was under it. For one of
up to 512 pixels a side it now draws again, into a texture that size, the
draws so far that show there. Forty-seven small overlays in a 1920x1080 frame:
86 to 3.9 ms on RADV and
423 to 12 on a Raspberry Pi 5. Where the shapes under one come to about as
much as the whole target, the pass is cut as before. `BatchDraw` has `destination_region`, which says what
part of the target the texture under a draw holds, and a backend outside this
workspace that packs its own uniforms has it to pass on.

**Small draws in advanced blend modes share the passes that read what is under
them.** Each had a small pass of its own, most of whose texture was empty. The
parts of shapes that lie apart are now drawn in one, and a shape over another
has its part in a later one: 48 specks in twelve heaps of four are 4 passes
where they were 48, for the same picture. On a Raspberry Pi 5 at 1280x1440 two
Rive animations drawn by a Flutter engine on this renderer went from 40.1 to
44.2 and from 56.5 to 60.0 frames a second, the second being the display's rate.
`BatchDraw` has a new field, `offset`, and `Batch` new methods `place` and
`append`. Breaking for a caller that builds a `BatchDraw` field by field, and
for a backend outside this workspace, which has to put the draw where `offset`
says.

**A backdrop filter or an advanced blend mode reads the last copy of the
target where it still can.** Both read what is under them from a copy, which
the canvas makes by ending its pass and drawing the whole target again into a
new one: 5.6 ms of a frame at 1920x1080 on a Raspberry Pi 5, each time. The
copy still holds what is under a later read wherever nothing has been drawn
since, so a batch now notes where its draws land after a copy, and a panel of
frosted glass or a shape in an advanced mode that lies clear of all of them
reads the earlier copy. On that board, drawing sixteen shapes in `Multiply`
that are apart went from 130 ms to 9.4 ms and four from 24.7 ms to 8.1 ms,
and three panels of blurred backdrop from 29.0 ms to 17.8 ms. One of either
costs what it did, and so does one drawn over something newer than the last
copy.

It applies to a rectangle, a rounded one, an oval, a circle, a line, a path,
a nine-patch and a layer's composite, filled or stroked under an affine
transform, and to a backdrop filter that reads its own region. A draw in
perspective, a paint that blurs or filters, glyphs, points, sprites and a
mesh cut as before unless nothing at all has been drawn since the last copy,
and so do a shared backdrop (`Layer::with_backdrop_id`) and a filter that is
sized by its input.

The picture can differ along an antialiased edge that a later draw crosses.
What is drawn after a cut blends with the resolved pixel, and with fewer
cuts more of it blends sample by sample, as it always has in a frame with no
cut. Where the later draw's own edge lies along the earlier one the
difference is large, fifty levels of 255 in a pixel of a scene made to show
it, and elsewhere it is a level or two.

For a recorder using `Batch` itself: `Batch::note_copy` says when a copy was
made and `Batch::copy_serving` whether it still holds what is under a box.
A draw in an advanced mode is now given the slot named by
`Batch::read_destination_from` only where nothing had been drawn under it
between the copy and the naming, and is refused like one with no slot
otherwise; name the slot again for each call that reads it. A recorder that
never calls `note_copy` is treated as before: each naming is of a new copy.

**A layer, and an image drawn plainly, costs less a pixel to draw.** One
clamped at its edges and read linearly or at the nearest texel, as every
composited layer is, has a shader of its own, `MaterialVariant::PlainImage`.
The shader for images holds every tile mode and quality, and V3D runs both
sides of nearly every branch, so a layer paid for a bicubic it did not use. A
pass that is cut, for a backdrop filter or for a large draw in an advanced
blend mode, begins by drawing a layer over its whole target. At 1280x1440 on a
Raspberry Pi 5 a cut costs 4.6 ms where it cost 6.8, and a frame of eight
layers of that size takes 55 ms where it took 68; on an i.MX 8M Plus, 29 where
it was 79, and 475 where it was 866. The pictures are the same to a rounding
step.

An application that builds its pipelines ahead with `prepare_variant` asks for
`PlainImage` where it asked for `Image`, and for both if it also draws images
tiled or read by another quality.

**Gradients cost about half as much on a Raspberry Pi 5.** A linear or a radial
gradient of two to four stops, clamped past its ends, now has a shader of its
own (`MaterialVariant::Gradient`). Over 1280x1440 pixels a radial one went from
7.5 ms with two stops, and 10.1 with four, to 3.8. Every other gradient is
drawn as it was: the other tile modes, more than four stops, sweep, conical,
and one read at a mesh's coordinates. `prepare_pipelines` builds the new shader
too, so a first frame with plain gradients still compiles nothing.

An application that names variants for `prepare_variant` should check its list.
Wherever it names `Core` and draws one of these gradients the same way, with a
filter, a tint blend or an advanced blend mode done in the shader
(`reads_destination`, on a canvas made `with_advanced_blends_in_shader`), it now
needs `Gradient` with the same fields as well. So does one that prepares plain
`Core` itself and never calls `prepare_pipelines`. A variant left out changes no
picture: it compiles in the frame that first needs it.

**A gradient of more than four stops is baked once, not once a draw.** Such a
gradient is tabulated into a ramp, and every draw using it baked the ramp to
find it was already there. It is now found by its stops. A hundred rectangles
sharing one gradient of 24 stops: 5.4 to 2.7 ms a frame on a Raspberry Pi 5,
2.9 to 0.21 ms of it recording. A plain rectangle filled edge to
edge along its own axis usually takes no ramp and is as it was (#526).

**A blur reads its layer about half as often.** Two taps along an axis are
one read placed between them, and a tap's weight comes from the one before it
and not from an exponential. On a Raspberry Pi 5 a frame of one 1920x1080
layer takes about a quarter less at a deviation of 4 and over a third less at
8, 60 ms to 37 in one session and 76 to 50 in another. A
pixel is up to 3 levels of 255 from what it was, and nearly all are what they
were. A blur turned off the target's axes keeps a read to a tap, and so does
one of a 32-bit float layer where the device cannot filter that. A turned one
gains about a tenth on that board and is a tenth slower at one deviation of
the four measured on a GC7000UL (#515).

A backend outside this workspace answers `BatchDraw::to_uniform_sampling` with
a `SampledTexture`, the texture's extent and whether it is filtered, where it
gave the extent alone. One that gives no answer for a blur draws it as before.

**A blur wider than a deviation of eight is run on a smaller copy.** A blur
pass reads a tap for every texel of its radius, and until now the image was
only made smaller once the radius outgrew the thirty-two taps a pass may
take, at a deviation of about nineteen. The blurs just under that were the
most expensive there were. Now the image is halved, and halved again, until
the deviation left is eight or less. A full-screen blurred layer at 1920 by
1080 on a Raspberry Pi 5, Vulkan, in milliseconds: a deviation of twelve
takes 17 where it took 85, nineteen 11 where 21, twenty-four 11 where 25,
forty-eight 11 where 14. The picture stays within six levels of
255 of the same blur at full size, measured on hard edges, on lines a texel
wide and on single points.

- A recording of a blur between eight and nineteen has one pass more than it
  had, or two, and the deviation its blur passes carry is the reduced one.
- **Fixed with it:** the smaller copy lost detail it should have averaged
  when the layer was an odd number of texels across, which is as often as
  not. Lines a pixel wide behind a blur of thirty came out as bands near
  black where they should have been an even gray. The copy is now made with
  four reads a texel, `Sampling::Halving`, which is also there for an image
  drawn at about half its size without a mip chain. Along an axis that is
  not being made smaller it is one read, as `Sampling::Linear` is.

**A layer with nothing on its target is not rendered.** A layer is narrowed
to what was drawn in it, and one that was empty, or held only what lay
outside its target, kept the whole size it was opened with: a target cleared
and composited to no effect. Four such in a 1920x1080 frame made it 10.8 ms
on RADV; it now takes what the frame does without them, under 1 ms. Left out
only where an empty layer is nothing: not under a destructive blend mode, a
filter over the layer or a color filter on the layer, nor where its geometry
cannot be bounded (#526).

**Leaving a path clip costs the clip's size, not the target's.** A path clip
is a draw into the stencil, and `restore` undid it with a draw over the whole
target for each level left. It is now a draw over the box of what the clip
drew, and none where the clip lay off the target. A hundred draws each under
its own path clip in a 1920x1080 frame: 25.8 to 2.1 ms on RADV, and 73.5 to
2.4 ms with three clips each. `clip_out_rect` gains nothing, its shape
being the target with a hole, and a clip under a perspective that reaches
the vanishing line is undone over the whole target as before (#526).

**A draw outside the clip is not recorded.** A rectangle, a path, a line, a
rounded rectangle, a circle or an oval that lies wholly outside the clip
rectangle in force, or outside the target, was tessellated and submitted all
the same, and the GPU threw every fragment away: most of a list as it scrolls.
The canvas now leaves such a draw out, and of a run of glyphs the ones that
lie outside. It decides from a box around the draw that takes in a stroke's
drawn width and the reach of its miters, against the scissor or the target,
which is what the GPU confines the draw to. Left as they were: anything drawn
inside a layer, whose size follows what is drawn into it; a draw under a
perspective transform; one with a mask blur or an image filter; meshes and
sprites; and a shaped clip (`clip_path`) is not used to decide.

**Opaque rectangles that do not overlap no longer multiply a frame's draws.**
The pass that keeps a draw from writing pixels a later opaque draw covers took
every draw to reach the whole target, and cut it around every opaque rectangle
drawn after it, wherever the two were. A hundred opaque squares apart, each its
own color, were 1762 draws. A draw is now cut only around the rectangles lying
over the pixels its own geometry reaches, and keeps only the pieces it reaches;
rectangles that share an edge are not cut around each other either. On a
Raspberry Pi 5 at 1920x1080 those hundred squares went from 6.23 ms to
1.92 ms, four hundred from 23 ms to 3.2 ms, and the bench's stacked
interface from 3.22 ms to 2.89 ms (131 draws to 40). No pixel changes
(#525).

**Points drawn one at a time cut the pass once.** `draw_points` draws each
point on its own where the paint is not one color or has a mask blur. Where
the advanced modes are blended in the shader (`with_advanced_blends_in_shader`)
each of those draws cut the pass to read what was under it, a copy of the
target for every point of the call. Such a call is now drawn into a layer,
as one whose pieces overlap is, whether or not its points do, which is one cut: 24 points in a gradient
were 25 passes and are 3. In a blend unit a draw each costs no pass, and
points that are apart are drawn as before. A gradient drawn through the layer
is dithered before it is blended, where one drawn without it is dithered
after, and comes out a few levels apart: six under `Hue`.

**Filled and stroked paths can be kept from frame to frame.** A canvas lasts
one frame and tessellates everything drawn into it, so a path that never
changes was flattened and triangulated again every frame. `TessellationCache`
keeps the triangles: make one, keep it, and give each frame's canvas a clone
with `Canvas::with_tessellation_cache`. The recording is the same with or without.
A hundred and sixty concave stars of seventy-two points record in 0.58 ms
where they took 4.13 on a Raspberry Pi 5, against 1.6 ms to draw them; of
twelve points, in 0.14 ms where 0.46; a hundred and sixty rounded rectangles
as paths in 0.22 ms where 0.28 to 0.35. A frame of rectangles, gradients and
shapes drawn from a distance field gains nothing, having next to nothing to
tessellate: 0.03 ms either way.

- A stroke is kept by its width, cap, join and miter limit, and by the
  flattening tolerance. On a desktop, stroking a path of ten cubics takes 4.7
  us and finding it again 0.3; one that changes every frame costs 1 to 2%
  more than it did, and a line of two points 12%. 78 strokes drawn 64 times
  over record in 13 ms where 35 on a Raspberry Pi 5.
- The key of a fill is the path, point for point, its fill rule, and for a
  path with curves the flattening tolerance, which follows the scale it is
  drawn at; a path of straight lines is kept once for every scale. Where it is
  drawn is not part of it.
- It holds 4 MiB unless made with `TessellationCache::with_budget`, and past
  that discards what was used longest ago. The budget counts triangles and
  keys, not the table that finds them. `stats` reports entries, bytes,
  hits, misses and evictions.
- A path is kept the second time it is asked for, so a path that changes
  every frame costs a hash and pushes nothing out.
- Where a frame draws more than the budget holds, what is kept stays and the
  rest is made each frame.
- Not kept: fills of fewer than seven verbs, all of them straight, which are
  quicker to make than to find; and one of more than a quarter of the budget.
- It also remembers how much was recorded with it, and the next canvas given
  it starts with room for as much, given back where less than half was used.

Without a cache nothing changes.

**A path can be sized ahead.** `PathBuilder::with_capacity(verbs, points)`
reserves room for a caller that knows how much is coming. It is a hint: a path
may outgrow it, and no more than 4096 of either is reserved.

**A frame with layers is one submission on Vulkan.** Each layer used to be
submitted and waited for before the next was recorded, with the GPU idle in
between (#490). `execute`, `execute_deferred` and `SwapchainTarget` now record
the layers and any gradient texture, and send them with the root in one
submission, under its one fence. `execute` still returns when the frame is
done; `execute_deferred` and `SwapchainTarget` no longer wait for the frame's
layers. GLES is as it was.

A multisampled or clipped pass holds its buffers until the frame is done, where
each layer's were freed or used again before the next. Layers of one size share
them. A frame that needs more than nine sizes, its layers', its root's and those of
the small parts it draws again counted together, is submitted in parts, each
waited for.

For a caller of the HAL:
- `execute_layers` returns with the layers recorded. The next submission takes
  them, a readback included. A caller that makes none calls `finish_recorded`.
- `HalContext` has `record_batch_textured`, `record_write_texture` and
  `finish_recorded`, each with a default, so a backend outside this workspace
  still builds.
- Destroying a texture while something is recorded doesn't wait. One that nothing
  recorded uses is freed at once, and one that is used goes when that has run.
  Where something recorded uses it, it waits still for a texture of the `gpu`
  module's, one wrapped with `wrap_image`, one whose memory was imported or can
  be exported, and where 64 textures are being kept, or a
  thirty-second of the device's memory and at most 64 MiB of them.
- A caller using `raw_queue` while something is recorded calls `finish_recorded`
  first.
- A deferred submission now refuses a blend mode the device can't do, as the
  waiting one does.
- `VulkanContext::submissions` counts them.

**A texture keeps its views, and a context its command buffers.** On Vulkan a
pass made a view of its target, a view of each texture it sampled, a framebuffer
and a command buffer, and destroyed them when its submission finished. A desktop
driver does each in a fraction of a microsecond. Vivante's takes 59 for a view
and 40 for a command buffer, and a Mali-G57 12 and 14. A texture now keeps the view it is rendered into, the view it is
sampled through, and a framebuffer for each render pass that attaches it alone,
until it is destroyed; a pass with a multisample or stencil buffer still makes
its framebuffer. A context keeps up to 64 command buffers that finished
submissions recorded into, and loads the entry points a completion fence is
exported through once and not for every submission. An image a texture only
wraps keeps nothing, since nothing is told when it goes.

Recording a pass that samples two textures, in a frame of twenty layers, took
235 microseconds on an i.MX 8M Plus and now takes between 52 and 65; on a Fire
Max 11 it took 89 to 92 and now takes 55 to 58, in two runs of three. A Raspberry
Pi 5 and a desktop show no change. `VulkanTexture::kept_views` and `VulkanContext::spare_command_buffers`
say what is kept.

**A frame loop makes no descriptor pools once it has settled.** Every pass made
one for its materials and another for the images it samples, and destroyed both
after. They are kept now, as many as were lately in use at once, and their sets
written again. `release_pass_buffers` gives them back too. Qualcomm's driver on a
Snapdragon X takes 125 microseconds to make one: 1.9 ms of the 2.2 it took to
send a frame of 14 passes. `VulkanContext::descriptor_pools_made` counts them.

**A Flutter GPU draw no longer costs more the longer an application runs.**
Every buffer, texture and program remembers the submissions using it, so
that one destroyed or written under a submission is kept or copied. The ones
that had finished were forgotten only when something asked who was using the
resource: a destroy, and for a buffer a write, a read or a copy. So what a
scene draws with every frame remembered every frame there had been, and each
draw looked through all of them for its own: for the program and for every
vertex buffer, index buffer, uniform range and texture. On a Fire Max 11
running flutter_scene's car, the part of forty-six draws that holds those
lookups took 0.5 ms at the start of a ninety-five second run and 2.3 ms at
its end with the thread held on a fast core, and 2.1 ms growing to 10.3
where the scheduler put it; everything else a draw does stayed as it was.
The finished ones are now forgotten whenever a new submission first uses the
resource, and a draw finds its own submission first. The same run's
forty-six draws then take 2.7 ms from start to end where they took 4.7 ms
growing to 13.7, and 0.59 ms on a fast core where 1.1 growing to 2.9; the
scene holds about 20 frames a second to the end of the run where it fell
from 16 to under 14. The memory they took,
eight to twenty-four bytes a resource a submission, no longer grows either.

### Pictures that change, and faults fixed

**`draw_points` draws what Impeller does.** Four things change, each checked
against Impeller's source at Flutter 3.50.2. `PointMode::Polygon` is a line from
each point to the next, each with its own caps and no join; it was one path
through the points, with joins, and a miter reached past each corner. A
translucent polygon is now darker where two of its lines overlap, and a polygon
costs what its lines do: under an advanced blend mode or a mask blur that is a
draw, or a pass, for each segment where it was a few for the whole. A point with
a butt cap is a square, as with a square cap; it drew nothing. A point of width
zero is not drawn; it was a point one pixel across. And an image filter on the
paint filters the points together, once; each point was filtered on its own. A
caller that wants the joined run draws a path. A mask blur is still applied to
each point.

**Points, sprites and glyphs of one call are blended once, together.** In an
advanced blend mode every piece of a `draw_points`, `draw_atlas` or
`draw_glyphs` call blended with what was under the call on its own, so where a
later piece was transparent over an earlier one it put back what had been
under both. A call whose pieces overlap is now drawn into a layer, each piece
over the last, and the layer is blended with what is under the call by the
mode, once: what Impeller does with an entity, and one more pass for the call
however many pieces it has and however they lie, the points drawn one at a
time for a gradient or a mask blur among them. Under `Multiply` on a
background of 204 where one point gives 71, two points of one call that
overlap give 71 there too. A call for each point gives 25. A call whose pieces are apart is one draw as it was, unless it has more
pieces than are compared to find that out, and so is every call in an
ordinary mode. `draw_vertices` draws a mesh as given, and sprites
under an image filter or a mask blur are still filtered together. A call that
fails, for a glyph its atlas doesn't hold, has drawn nothing.

**Points, sprites and glyphs of one call no longer erase each other in an advanced
mode.** Where a later one was transparent, over its neighbor's box, it wrote back
what had been there before the call, and letters lost parts. In the shader
(`with_advanced_blends_in_shader`) the blend unit adds what shows through such
a draw now, so it is asked for `SrcOver` there where it was asked for `Src`, and `prepare_variant`
builds both for a variant that reads its destination, twice the pipelines. A 32-bit float target the
device can't blend still gets the whole result from the shader. In a GLES driver's own modes without the coherent extension, a
pixel with no alpha is left out, but not in a caller's own program, and an edge
that is partly covered can still undo part of a neighbor. `BatchDraw` has a new field, `pieces`, and
`BatchDraw::to_uniform_sampling` takes whether the device blends the target.

**A shape blends with one of the same paint drawn just before it, in an advanced
mode.** On a GLES driver without `GL_KHR_blend_equation_advanced_coherent`,
radeonsi for one, the second of two overlapping shapes blended with what was under
both, as if the first were not there. They were sent as one draw. Where they may
overlap each is its own now, as two of different paints were. That costs a draw
each on Vulkan too, where they were right.

**A runtime effect blends by an advanced mode in the shader.** With
`with_advanced_blends_in_shader`, a draw filled by a caller's program ignored
an advanced blend mode: the mode is computed by the built-in fragment shader
and a program has its own, so the effect replaced what was under it and
nothing said so. Such a draw now goes into a layer that is composited by the
mode, a shape and a mesh alike, as a shape already did for a color filter. That is
a layer for each such draw. Where the device's blend unit has the modes
nothing changes. The layer such a shape is drawn into, for a color filter or an
image filter as well, now reaches as far as a mitered corner, a square cap and a mask
blur do: each was cut off at the layer's edge. And a pass that such a layer is
composited into is antialiased where the draw asked to be, so a path clip around it
keeps its smooth edge.

**An image or a mesh read at the nearest texel is read through a nearest
sampler.** So is a layer at its own size, and what a cut pass held when it is
drawn back. They went through the linear sampler at a texel's center, which on
Imagination's BXE-4-32 mixes in up to a level of the neighbor: a layer spilled
over its edge, and a frame of many cuts was up to 13 levels off.
`Material::binds_nearest_sampler` now answers true for them, and a backend
outside this workspace has to follow it, since the shader no longer snaps the
coordinate. The Rive file hunter_x_v2 takes 3% less GPU time on a Raspberry
Pi 4 and 2% less on a Pi 5; hero and rewards take the same.

**A gradient in a layer is dithered by where it is on the frame.** The dither
repeats every eight pixels from the corner of the pass, and a layer's pass
starts at its content or its stated bounds, so the pattern moved with whatever
else the layer held: it shimmered as content moved, and a frame drawn in part
differed from the same frame drawn whole. Each draw now carries where its pass
starts (`BatchDraw::dither_from`, a new field). Upstream does not do this. A
layer moved by a matrix, or a recording drawn into another somewhere else,
still takes its pattern along.

A gradient whose pass starts off a multiple of eight, as most layers do, has
shaders of its own for this (`ShaderVariant::places_dither`, a new field), and
every other gradient the shader it had. So the first one compiles a pipeline,
unless `prepare_variant` was asked for it ahead of time.

**A circle about a pixel across no longer flickers or disappears.** A circle
or rounded rectangle drawn by the shader took the width of its edge by
differencing its distance between neighboring pixels, which around a shape
smaller than they are apart is no slope at all. A circle of radius 0.3 was a
whole pixel at some places on the pixel grid and nothing at 5 places in 64;
one of radius 0.5 was nothing at 1 in 64. The width now comes from how fast
the position changes across a pixel and which way the distance grows, as the
points of `draw_points` have had it since #547, and such a circle is drawn at
every place: with 1.3 to 2.8 times its area of ink at radius 0.3, and up to
1.5 times at radius 0.5. Smaller ones can still miss: radius 0.2 at 1 place
in 256.

Larger shapes change too. Round ones of about 100 pixels and up are the same
to within three levels. Corner pixels of square-cornered fills and strokes,
where the old difference was zero across the corner's diagonal and the edge
hard, change by up to 127 levels, and circles under a scale that differs
between the axes by up to 64. Against an eight-by-eight supersampled
reference the mean error is the same or lower under every transform tried,
and two devices that disagreed in 4,829 of 5,058 scenes now do in 66. A
rectangle with square corners a pixel across is drawn as triangles and is as
it was: nothing where it covers no pixel's center.

**A small point or ellipse is drawn on every pixel corner.** A round point or an
ellipse about a pixel across, centered on the corner four pixels share, was
drawn at some such corners and not at others: one in four of a grid of one-pixel
points on whole coordinates was missing. The edge's width was taken by
differencing the shape's function across the pixel, and at such a corner the
difference is zero. It is now taken by the chain rule from how fast the position
changes, which is the same everywhere. An edge pixel of a larger point or
ellipse can differ by a few levels, toward the exact coverage.

**A layer keeps its edges in a multisampled pass on GLES.** On GLES, with an
advanced blend mode done by the blend unit, a layer composited by such a mode
into a pass that anything had made multisampled came out with its edges a
pixel soft: by 23 levels under `Multiply` on Mesa's radeonsi (26.3.2), which
shades such a pass once a sample; the layer was read through a linear filter
at each sample's place. llvmpipe does not, and never showed it. A layer composited at its own size on the target's pixels is
now read at the nearest texel, which is the same texel at a pixel's center
and at its samples. A layer placed by a matrix, or scaled up from the smaller
pass a wide blur ends on, is filtered as before. Every backend and every mode
takes the change; in the pictures compared, nothing but those cases moved by
more than a level.

**A layer under a perspective that crosses the vanishing line keeps its
content.** The bound a layer is narrowed to took a vertex behind the viewer
for one in front, and came out somewhere nothing is drawn: a rectangle from
x = 50 to 200 under `w = 1 - x/100` in a 160x120 frame was narrowed to 100
pixels of width and lost 5820 pixels a direct draw shows. Such a layer now
keeps the size it was opened with (#526).

**A layer off the target overwrites nothing.** A layer whose bounds are
wholly off its target is given the whole target, so that a wrong bound loses
no drawing. In a mode that writes where the layer is empty, such as `Src` or
`DstIn`, or under a color filter or a program over the whole layer, it then
wrote all of it. A shape with a mask blur or an image filter is drawn in such
a layer, so one past the edge of the frame could erase the frame. These layers
are now left out, and so is a recolored layer whose drawing is all off the
target (#598).

**A mask blur under an image filter keeps its halo.** The layer the filter
works on was sized for the shape without its blur, which cut the halo off
beside a shape partly off the target. A stroke's miter was cut off the same
way for a limit under 2 or without end.

**A backdrop filter off the target filters nothing.** A layer that filters
its backdrop and is given bounds wholly off its target, as a frosted panel
moved past the edge of the frame is, filtered the whole target. What is drawn
in such a layer is still kept, unless its blend mode or color filter would
write past those bounds: then nothing of it is. A panel stated by a clip was
right already (#595).

**A texture with mip levels can be drawn into between samplings.** A pass that
clears its target moved the level it renders into to the attachment layout and
left the other levels where they were, while the backend tracks one layout for
the image. The next transition, for sampling, then named a layout those levels
were not in, and Vulkan leaves the contents of such levels undefined. Every
call succeeded; only the validation layer reported it. A pass into a texture
with more than one level now moves every level from the layout it is in, and
the levels it does not draw keep their contents. The pass still draws the
first level only: the smaller levels are not made again from it. A pass that
presents is refused for such a texture, with `Error::Unsupported`.

**A texture that cannot be a pass's target is refused as one on Vulkan.** An
image of a `gpu` texture (`gpu_texture_image`), lent to be sampled, was taken
as the target of a 2D pass and by `clear_texture`, which changed its layout
behind the module that tracks it; and a texture made without
`usage.render_target` was taken too, for a framebuffer over an image never
made to be drawn into. Each is `Error::Unsupported` now, before anything is
recorded, as the GLES backend already answered for the second. That includes
a pass that draws nothing and only clears, which the waiting form took for a
texture made only to be sampled; `clear_texture` still clears one. An image
of a `gpu` texture is refused by `transition_for_present` as well. On GLES a
multisampled pass refused this way no longer leaks its multisample buffer.

**`create_texture` refuses more mip levels than the size has.** A
`TextureDescriptor::mip_levels` above `mip_levels_for(extent)` went to the
driver, and Vulkan does not require a driver to handle one: RADV aborted the
process inside `vkCreateImage` for a 1080x1920 texture asked for 12 levels.
Both backends now return `Error::LimitExceeded` with the count the size
allows. More than one level for a texture of several samples, which is the
same kind of request, is `Error::Unsupported`.

### Windows and displays

**A swapchain that could not be made again does not stay broken.** The old one
is retired by the attempt, and `SwapchainTarget` went on naming it, so every
later attempt could fail too. It is destroyed now, and the next acquisition
makes another, at the size asked for. `reconfigure` with a frame acquired and
not drawn gives that frame up without leaving its semaphore signaled for a
later one. And a rebuild waits 5 seconds at most for the frames in flight, then
answers `Error::Timeout` and can be tried again, where a GPU that hung held it,
and `try_acquire`, for ever. `destroy` still waits for as long as it takes
(#615).

**Turning an Android device while frames are drawn no longer loses the
Vulkan device.** `SwapchainTarget` waited for the frames in flight after it had
made the new swapchain, and making it may free the old one's images, as
Android 11 does. A frame still drawing into one lost the device: on a
Mali-G57 the window went black and stayed so. It now waits first, and says so
if the wait finds the device lost. A rebuild that fails partway is made again
by the next acquisition, which could panic before.

**A frame for a turned Android display can be drawn turned.** The swapchain
asks for upright images and leaves the turning to the compositor, which on a
Fire Max 11 (Mali-G57) in landscape cost a missed refresh: a light frame was
presented every 21 to 24 ms, against 16.7 in portrait.
`SwapchainTarget::set_pre_rotation` makes the images the way the panel lies
and gives them the surface's transform; the caller makes its canvas at
`extent()`, concatenates `SwapchainTarget::pre_rotation()` first and lays the
frame out in `SwapchainTarget::surface_extent()`. The same frame is then
presented every 16.7 ms in every orientation. Off by default, and nothing
changes for a surface that is not turned. The Android example uses it (#524).

**A target says how old the picture in an image is.**
`PresentTarget::buffer_age`, read between acquiring a frame and drawing it, is
how many presents ago the image was last presented, and zero where what it
holds is not known: a frame drawn and never shown, images made again, a
recovery. A caller that repaints only what changed draws over the image what
the last so many frames changed, and the whole frame at zero. On a swapchain
it is zero until `SwapchainTarget::set_keep_contents` is on, which makes the
swapchain without leave for the window system to drop covered pixels. The
DRM target needs no setting. The default is zero, so a target written outside
this workspace goes on as it was. "Repainting only what changed" in
`docs/architecture.md` has how such a frame is drawn and what it costs.

**A frame can be asked for without waiting.** `PresentTarget::try_acquire`
is `acquire` that answers `None` where `acquire` would wait: for the frame
that last used a slot to finish, or for the display to give an image back or
flip away from one. No frame is acquired after a `None`, so a thread with
other work for the device does some and asks again; `acquire` is still what
names a frame or a display that never comes back as a timeout. The swapchain target
looks at the fence and asks the engine with a timeout of zero, and the DRM
target takes the events that have arrived and waits for none. Other targets
have the default, which is `acquire`. What a platform's swapchain does with
a zero timeout is its own, and was not measured on Android.

**A window says which frames the GPU has finished.** `SwapchainTarget` numbers
each frame submitted with a `FrameSerial`, as `DrmScanoutTarget` does:
`last_serial()` names the latest, `completed_serial()` gives the newest the GPU
is done with, without waiting, and `wait_for_serial()` waits for one. An image a
frame reads can be tagged with the first and freed when the second reaches it.
`FrameSerial` is now in `emblema-present`; `emblema-present-drm` still exports
it, and `emblema-present-vk` does too.

Drawing a second time into one acquired frame of a `SwapchainTarget` is now
refused. It waited on a semaphore nothing would signal again.

**A window can show a frame that draws nothing.** `SwapchainTarget` refused a
recording with an empty root, so an application with a blank screen had no first
frame. It now shows its background color, as `DrmScanoutTarget` does, and a
deferred submission of an empty batch on Vulkan clears and returns a fence.

A frame whose canvas was never cleared changed its window image's layout before
the display had handed the image over. The change now waits for that.

`SwapchainTarget::acquire` returns `Error::Timeout` where the display gives back
no image in time, as a compositor may for a window it is not showing. It was
`Error::Backend`, with only the text to tell it by. When `completed_serial()`
equals `last_serial()` the GPU has finished, and the display is what holds them.

**A display target retires its finished frames when asked.**
`PresentTarget::retire_finished_frames` retires the frames the device has
finished, without waiting and without acquiring another, on the swapchain and
DRM targets; it does nothing on the others. A target retired a frame only on
its way to the next, so what the last two or three frames' submissions used,
an upload buffer among it, stayed with them for as long as an application
was idle, where `release_upload_buffers` could not reach it. An upload taken
by an earlier frame was already retired by the frames after it, which is the
usual case: this is for the ones drawn last. Call it once idle, after the
device has had time to finish, and before `release_upload_buffers`: a frame just
presented is usually not finished, and one not finished is left for the next
call or the next acquire. It returns how many were left. Nothing is retired
on a lost device. A frame retired this way is not waited for by the acquire
that reuses its slot, so `throttle_waits` does not count it (#566).

**Displays that take no format modifiers.** `imx-drm`, on the i.MX 8M Plus, is
one. `KmsOutput` found no formats on such a display, so no target could be made
for it, and it described every framebuffer with a flag the kernel refuses there.
It now offers the plane's formats in the linear layout and leaves the flag out.
A buffer in any other layout, or with none stated, is refused with an error;
before, one with none stated ended the process.

**Drawing into an imported dma-buf on the i.MX 8M Plus is an error.** NXP's
Vulkan driver (Vivante GC7000UL, 6.4.11.p4) accepts the import and the draw, but
nothing drawn reaches the buffer, and a display shows what it held before.
Reading the image back through Vulkan returns the right picture, so a readback
does not show the fault. `import_texture` now refuses there, and so does
`DrmScanoutTarget::with_gbm`, which draws into such imports. Earlier versions of
the driver are taken to have the same fault. Vulkan still has no way to a
display on that board without a compositor: the display refuses the memory
Vulkan allocates itself. No other device refuses anything new.

**GLES opens on Android, and a test run without GLES says so.**
`DisplayTarget::DefaultDisplay` is Android's default EGL display, and what
`DisplayTarget::Surfaceless` falls back to there. Android has neither of the
other two, so no GLES context could be made. It is refused on other
platforms.

`emblema_hal_gles::Validated`, which tests use, prints `GLES NOT TESTED` when
there is no context, where the test harness does not hide it, and panics
where `EMBLEMA_REQUIRE_GLES=1`.

**On Windows a GPU's own driver is taken over Dozen.** Dozen is Mesa's Vulkan on
Direct3D 12, which can be installed beside the GPU's own driver. Both looked
alike to `DevicePreference::Auto`, so the order they were listed in decided. On a
Snapdragon X it chose Dozen, which took about twice as long to send a frame of 14
passes: 4.3 ms, where Qualcomm's driver takes 2.2. Dozen is still used where
there is no other driver for that kind of GPU, and `DevicePreference::Index` or
`Uuid` still names a device outright.

### Memory, uploads and pipelines

**The default memory blocks are 32 MiB, down from 256 MiB and 64 MiB.** A Vulkan
context holds what it uses rounded up to whole blocks of each kind of memory, and
keeps the last block of a kind when it empties, so a 256 MiB block left up to
that much unused. Measured through fl-engine on a Fire Max 11 (Mali-G57) with
fixed blocks of 16, 32 and 64 MiB, against blocks it sized itself from what an
earlier run had used, up to the old default: a gallery using 101 MiB reserved
103, 133 and 165 where it reserved 224; Wonderous, using 290 to 335, reserved
323 to 348, 399 and 421 where it reserved 448 on a first run and 768 on later
ones; flutter_scene's Car, using about 255, reserved 262, 254 and 293 to 357
where it reserved 336 to 488. Median frame times did not change.

What it costs is a block made more often, in the frame that first needs it. The
longest draw in Wonderous, once or a few times while it loaded, went from 5 ms to
13 to 20 ms on that tablet with 16 MiB blocks, and on a Raspberry Pi 4, whose
driver fills a block as it is made, from 15 ms to 57 to 59 ms with 32 MiB ones.
An image over 16 MiB, or over 8 for one made to be kept, now has memory of its
own from the driver, where it was placed in a block: about 1 ms to make and free a 3840x2160 one on RADV, where it
was a microsecond. An upload of up to 32 MiB does not pay for the smaller block,
since upload buffers are kept: a 3840x2160 write on a Raspberry Pi 5 takes 12 to
13 ms with 32 MiB blocks as with 256.

Two things do pay, on a device with one kind of memory, where they were placed
in the 256 MiB block and now take memory from the driver and give it back each
time. An upload over 32 MiB is not kept: a 4096x4096 write on lavapipe went from
10 ms to 32 ms. And the buffer a readback goes through is not kept at all: a
3840x2160 one, 31.6 MiB, no longer fits a block that holds anything else, and
went from 3.6 ms to 12.6 ms. A device with host memory of its own, RADV, shows
neither. An embedder that reads back or uploads at those sizes every frame on
such a device sets larger blocks.

An embedder that passed its own `MemoryBlocks` sees no change; one that relied on
the default and wants the old sizes passes
`MemoryBlocks { device: 256 << 20, host: 64 << 20 }`.

**A large texture no longer leaves half a block empty.** On Vulkan, every image
was placed in one of the allocator's blocks, so two just over half a block could
not share one and each took a block of its own. A Flutter homescreen whose
animation holds 120 mipmapped frames of 1080x1920 held 3.05 GB of GPU memory in
24 MiB blocks, against Impeller's 1.99 GB. An image larger than half the block it
would go in now has memory of its own, as AMD's Vulkan Memory Allocator does it,
and fl-engine measured 2.00 GB for the same screen. 120 such textures alone, in
24 MiB blocks on RADV, reserve 1456 MiB where they reserved 2880. It matters most
on an application's first run, before its blocks are sized from what it used.
Once half of the driver's `maxMemoryAllocationCount` are such allocations, and on
a Vulkan 1.0 device, images go into blocks as before.
`VulkanContext::dedicated_allocations` says how many there are.

**Images made to be kept no longer leave a quarter of each memory block
unused.** On Vulkan an image of a third to a half of a block fits two to a block,
and the rest of the block stays empty. 120 mipmapped images of 1080x1920,
12.1 MiB each on RADV, reserved 1952 MiB where the images are 1457 MiB; they now reserve 1489 MiB,
the images and one block of upload staging. `TextureDescriptor` has a new
field, `lasting`, which says a texture is made to be kept, and such a texture
has memory of its own above a quarter of a block. `TextureDescriptor::sampled`
and `mipmapped` set it, and so do `Context::create_image` and
`create_mipmapped_image`; `TextureDescriptor::offscreen` does not, since a
target made for one frame is better placed in a block: a 1920x1080 layer
target given memory of its own each frame cost 3.5 ms on a Raspberry Pi 5.
A surface turned into an image, and a Flutter GPU texture, are placed as
before. Breaking for a caller that builds a `TextureDescriptor` field by
field (#583).

**Upload buffers are kept between submissions.** On Vulkan every pass made a
buffer each for its vertices, its indices and its materials, and every texture
write one for its pixels: created, memory allocated and bound, and all of it
undone when the submission finished. A buffer is now kept when its submission
finishes and handed to the next upload of its size, sizes being rounded up to one
of four in each doubling up to 4 MiB and to a multiple of 1 MiB above. What is kept is held
to 32 MiB. A buffer is freed once 16 submissions have finished without it, when
`release_pass_buffers` is called, and when an allocation fails, which is then
tried again. `VulkanContext::kept_upload_bytes` says how much is kept;
`memory_used` counts it as the host's, where it showed nothing once a write had
returned.

It matters most where an upload is over half of a memory block on a device with
one kind of memory, which took a block from the driver and gave it back for each
upload. Writing a 3840x2160 texture on lavapipe took 3.1 ms with 256 MiB blocks
and 11.0 ms with 32 MiB ones; it now takes 3.2 ms with either. A 1920x1080 write
with 16 MiB blocks went from 2.1 ms to 0.3 ms.

**Kept upload buffers can be given back on their own.**
`VulkanContext::release_upload_buffers` frees the upload buffers kept
between submissions, up to 32 MiB, and leaves the kept multisample and
stencil buffers and descriptor pools, which `release_pass_buffers` frees
with them. The kept buffers age by finished submissions only, so an
application that loaded a large image and then stopped drawing held them
for as long as it was idle. `Context::release_upload_buffers` is the same,
and does nothing on GLES (#563).

**A frame with layers of many sizes keeps its multisample buffers.** On
Vulkan a pass's multisample and stencil buffers are kept for the next frame,
by size, but only two of each were once the frame was finished. A frame with
layers of three sizes or more, drawn once the one before had finished, made
the others again every time. What a frame used is now kept, up to nine of
each. At 1920x1080 and four samples, a frame of six large clipped layers of
six sizes takes 15.1 ms where it took 27.3 on a Raspberry Pi 5, where making
them again took a block of memory from the driver every frame. Frames of up
to four such layers take what they did there. An application whose layers
change size every frame can hold more between frames than it did, for as long
as it goes on.

A buffer that 60 submissions have finished without, over at least a second,
is freed, where the last two stayed until another size pushed them out: 28 MiB on that board after one
1920x1080 frame, however long the application then drew smaller ones. The
idle ones are also given back when the context's memory blocks cannot grow.

Textures destroyed while recorded work still uses them are held up to a
thirty-second of the device's memory, and at most the 64 MiB it was.

**A pass's multisample and stencil buffers take lazily allocated memory.**
Both are cleared when their pass begins and discarded when it ends, so a
tiling GPU never has to write them out of the tile. On Vulkan they are now
transient attachments with lazily allocated memory, where the driver lists
it: memory the driver commits only if it is needed. They were ordinary
allocations from the context's blocks, and at 2000x1200 and four samples the
color buffer alone is 36.6 MiB. A device without such memory, as a desktop GPU
is, places them in the blocks as before. `lazily_allocated_pass_buffer_bytes`
on the Vulkan context says how much is held this way, and
`lazily_allocated_pass_buffer_commitment` how much of it the driver says it
has backed; neither is in `memory_used` or `memory_reserved`.

**Memory blocks can be held from the start.** `VulkanContext::hold_memory_blocks`
takes a `HeldBlocks` of how many device and host blocks to hold: the missing
ones are made in that call and kept when nothing is in them, so a later frame
places its textures, uploads and buffers into blocks already made. With
small blocks that making was the longest draw as an application loaded (19 to
21 ms where 3 to 7 was, on a Raspberry Pi 5 with 16 MiB blocks, as fl-engine
measured). Blocks beyond the count are made and given back as before, asking
for fewer lets the rest go, and a recovered context holds what the lost one
did. A held block counts in `memory_reserved`; each has 64 KiB nothing else
can use. `held_memory_blocks` says how many are held, `Context::hold_memory_blocks`
is the same for an application that does not name its backend, and `MOST_HELD`
(64) bounds a count. Some things still take memory from the driver in a frame:
an image over half a block, or over a quarter for one made to be kept, which
has memory of its own; an upload within
64 KiB of a block's size; a readback on a device that keeps what the host
reads in another memory type, as RADV does; and whatever is beyond the count.
Whether it removes those milliseconds on a board is not measured here yet
(#554).

**A context says how many memory blocks it has had.**
`VulkanContext::memory_blocks_peak` gives the most device and host blocks
there have been at once, as a `HeldBlocks`: what to pass to
`hold_memory_blocks` on a later run, which until now nothing reported.
`memory_blocks` is the count at the moment. Only a block one held could
stand in for is counted: held blocks are, and memory an image or a buffer has
to itself is not (an image over half a block, or a quarter for one made to be kept, an upload
over a whole one), nor
a block only readbacks are in on a device that reads through other memory
than it writes (RADV), nor a block the allocator keeps empty. A block is of
the kind of the first thing placed in it, so where textures and buffers share
blocks each is counted once. A run that holds what the last one said can say
one more, since a held block has 64 KiB less room, and the run after holds
that. `Context` has both,
`None` on GLES (#562).

**`VulkanContext::memory_reserved` no longer builds a report.** It asked the
allocator for a report of every live allocation, names copied, to read one sum
from it. It now sums the blocks' sizes and allocates nothing, so an embedder can
ask every frame. `VulkanContext::memory_reserved_peak` is the most it has been
since the context was made or last recovered, kept where memory is allocated, so
a block made and given back between two frames is counted.

**A new glyph is uploaded as its own rectangle, and an atlas can give memory
back.** `Atlas` said only that something had changed, and the one texture
write took every pixel, so one new glyph sent the whole atlas to the device
again: 1 to 16 MiB for a few hundred bytes.

- `Atlas::dirty_rect` is one rectangle around everything changed since
  `mark_clean`, and `Atlas::dirty_texels` that rectangle with its texels,
  tightly packed. After a repack or a change of size it is the whole atlas.
  A texture is written whole once, and by rectangle after that.
- `Context::write_image_region` writes a rectangle of an image, as does
  `write_texture_region` on the HAL (a new required method of `HalContext`),
  on `VulkanContext`, with `record_write_texture_region` beside it, and on
  `GlesContext`. A rectangle outside the texture is refused, one with no area
  writes nothing, and mip levels are made again.
- `Atlas::trim` discards what the frame has not asked for and halves the
  atlas while what is left would fill at most half of the smaller one, never
  to below the size it was made with; `shrinks` counts the halvings. The
  atlas discards for itself only when full and never halves for itself, so
  one that doubled for text long gone kept its size for good. **After a
  `trim`, `Atlas::size` can be smaller**, and every glyph kept has moved.
- An insertion that a compaction did not make room for now grows the atlas,
  where it was refused as full with room left to grow into.

Not measured on a device. The atlas still keeps its texels on the heap, which
is what it repacks from.

**An image can be copied into another on the device.** `Context::copy_image`
copies one image's pixels into another of the same size and format without
bringing them back to the host, and where the target was made with
`create_mipmapped_image` its mip levels are all made from the copy, as
`write_image` makes them. So an image can be uploaded without a chain, a quarter
less memory, and given one when it is first drawn smaller than it is, after
its decoded pixels have been let go of (#580). On the backends it is
`copy_texture`, and `record_copy_texture` on Vulkan goes with the next
submission, behind a write of its source recorded before it;
`Context::copy_image` submits and waits, as `write_image` does. Breaking for a
type that implements `HalContext`, which has `copy_texture` to provide.

**A deferred submission can be waited for from another thread.**
`Submission::waiter` gives a `SubmissionWaiter`, which is `Send`, `Sync` and
`Clone`, and whose `wait` asks the device what `VulkanContext::gpu_wait` asks,
without the context. An application that keeps its context on one thread
could only ask from that thread, between whatever else it was doing there. A
waiter goes on answering after the submission is retired or dropped and after
the context is gone. Retiring is still the context's.

A submission and its waiters share the device until the context has released
the submission. One kept past its context therefore keeps the device until it
and its waiters are dropped, and its fence is destroyed with it, where the
validation layer used to report a fence left on a destroyed device.

**One pipeline can be prepared at a time.** `Context::prepare_variant_at`, and
the same on `VulkanContext` and `GlesContext`, builds one variant for one kind of
pass: at one sample count, with a clip or without. `prepare_pipelines` is still
what builds the two that draw a clip's mask. It is for a driver that compiles
every pipeline afresh. One that compiles a shader once spends nearly all of
`prepare_variant` on the first of its four: Qualcomm's on a Snapdragon X takes 5
to 44 ms for that one and under half a millisecond for each other.

**Flutter GPU pipelines are built through the saved pipeline cache.** The
`gpu` module's pipelines, those a `PipelineJob` builds on another thread and
those a draw builds for itself, were compiled with no cache, so
`pipeline_cache_data` held only the 2D renderer's and a driver with no disk
cache of its own compiled every one of them again on each run. They are built
through the context's cache now, and `load_pipeline_cache` gives a later run
what they compiled. A cache loaded while a job made earlier is still building
does not wait for it: what was loaded becomes the context's cache, the job
keeps the one it was made with, and the two are merged once the job is done,
when what it built is kept.

**A debug build and a release build embed the same shaders.** The SPIR-V built
into `emblema-shaders` carried names in a debug build and not in a release
one, because the translator adds them by default only when it is
itself built with debug assertions. The shader snapshot tests described the
debug modules and failed in a release build, and an application shipped
modules no test had compared. Neither profile carries them now, which is what
release builds have always had; a capture in a tool such as RenderDoc shows
ids where a debug build showed names.

### Drivers that draw wrong

**Driver workarounds can be turned on and off.** What emblema does differently on
a driver that draws wrong was fixed in the code, and drivers change. Each such
workaround now has a name, and a registry says which driver needs which, up to
which version. An application overrides it with `Workarounds`, in
`emblema::ContextConfig` or in either backend's, or from text with
`Workarounds::parse`; `EMBLEMA_WORKAROUNDS` overrides both for a run.
`Context::workarounds()` says what is on and why, `driver_version()` what the
versions were compared with, and `cargo xtask report` prints both.
`docs/driver-workarounds.md` lists them. What a driver gets is as it was, but where
an entry here says otherwise. Breaking:
- The Vulkan backend's `ContextConfig` and `GlesConfig` have a new field,
  `workarounds`, so a struct literal without `..` stops compiling.
- `ContextConfig::sample_destination` is gone: set `Workaround::SampleDestination`
  to `Setting::On`.
- `EMBLEMA_GLES_KEEP_V3D_ADVANCED_BLEND` is gone: use
  `EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off`.

**`SrcATop`, `DstATop`, `Xor` and `Multiply` are right on Mesa's PanVK on a
Mali-G52, for a canvas told of it.** Where a pass is multisampled that driver
draws a mode wrong, and differently each time, whose two blend factors scale by
different things. `Capabilities::mixed_blend_factors` is false there, and a
canvas given it with the new `Canvas::with_mixed_blend_factors` blends those
modes in the shader. **An application has to make that call**: without it nothing
changes. It costs what an advanced mode does on a device without the extension,
and a runtime effect in `DstATop` is left as it was. The new workaround is
`avoid-mixed-blend-factors`. New
are `BlendFactors::mixed` and `BlendMode::mixes_factors`. A `Batch` given a
destination by hand now has those modes read it. Breaking for a caller that
builds a `Capabilities` field by field or matches every `Capability`.

**Advanced blend modes are right on a Mali-G52 through GLES.** With the equations
of Mesa's Panfrost there (25.0.7), a shape at four samples had a seam where its
triangles meet, and a layer composited by one was 5 to 54 levels off, each in 13
of the 15 modes. `avoid-advanced-blend` is on for that GPU, as for the
Mali-T860, so `advanced_blend` is false and a canvas made
`with_advanced_blends_in_shader` draws those modes right, most of them from a
copy of what is under the draw. One made without it is refused them there now,
all but `Screen`. Arm's own driver keeps its equations: on a Mali-G57 it has
neither fault.

**Advanced blend modes have no seam on a Mali-T860.** Panfrost's
`GL_KHR_blend_equation_advanced` there (Mesa 24.0.2) blends some samples twice
where a shape's two triangles meet, at four samples: a faint diagonal line, up to
42 levels off. `avoid-advanced-blend` is on for that GPU, so `advanced_blend` is
false, and a canvas made `with_advanced_blends_in_shader` draws those modes right.
One made without it is refused them there now, all but `Screen`.

**GLES on Mesa's radeonsi does without the driver's advanced blend modes.**
`avoid-advanced-blend` is now on there. A draw blended by one of the driver's
modes in a multisampled pass was not the same picture from one frame to the
next: its own edge 15 levels from Vulkan's and llvmpipe's on the first frame a
context drew and 48 on a frame after one with such a draw, where the
antialiased edge of whatever was under it was lost as well, by 65. Measured on
Mesa 26.3.2. A canvas made `with_advanced_blends_in_shader` blends them in the
shader there now, at the cost of a copy of the target for each such draw, and
is the same picture on every frame; any other canvas is refused them, all but
`Screen`, as on a device without the extension. Set `avoid-advanced-blend=off` to have the
driver's modes back.

**`Hue` drawn in the shader is right on a PowerVR through GLES.** A draw
transparent somewhere came out wrong there, by up to 204 levels, on a BXE-4-32
(VisionFive 2): its compiler does not seem to keep to the branch that led a
color without saturation around a division by zero. That one is gone.

**A GLES framebuffer that comes out incomplete says why.** The error names what
the driver had recorded since the last check, "out of memory" where it was
that, with the size and the sample count. On the PowerVR BXE-4-32 (VisionFive 2) a second warning of the
shader compiler is kept as a warning in a checked context, the one on a
"gradient calculation inside a conditional block" (#621): the condition is the
same for every fragment of a draw.

## 0.9.2 — 2026-12-18

Two pull requests past 0.9.1: #482 and #485, both for callers of the `gpu`
module of `emblema-hal-vulkan`. #482 lets a caller build a pipeline on a thread
of its own, and #485 refuses a draw that crashed on the i.MX 8M Plus. Nothing
changes for a caller of `emblema`, `Canvas` and the backends here. `cargo
semver-checks` against 0.9.1 finds no change that needs more than a patch
release in any of the fourteen crates.

**Building a pipeline without stopping.** A `gpu` draw whose pipeline is
missing builds it in the call. fl-engine measured one flutter_scene fragment
shader at about 148 s on a Raspberry Pi 5, in which the thread that draws can
do nothing else (#481). Now (#482):
- `gpu_has_pipeline` asks whether a program has a pipeline for a `DrawState`
  and a kind of pass (`PassFormats`), without building one.
- `gpu_pipeline_job` gives a `PipelineJob`, which is `Send`. The caller runs it
  on a thread of its own; emblema starts none. Several may run at once.
- `gpu_keep_pipeline` takes the `BuiltPipeline` back, and draws find it. If
  the build failed, it returns that error.

Jobs under way count against the pipelines a program may have. A context
dropped meanwhile waits for none of them: the device is destroyed by the last
to share it, and `PipelineJob`'s documentation says how to end a process that
has one running. A shader may now be destroyed before a program made from it.
A caller that makes no jobs sees `gpu_draw` as it was.

fl-engine ran flutter_scene's Dice Shadows on a Pi 5 at 1280x1440 from an empty
Mesa cache, with two jobs at a time. Frames went on while the two largest
pipelines built, at a median of 33 ms for the first 20 s and then 50 ms, with
the board throttling at 85 C; the longest gap was 417 ms, in the first second.
Building all 35 pipelines took 304 s, against 483 s one at a time. When the 3D
first drew there was one gap of 1.58 s, and how much of it is the first use of
the new pipelines was not measured.

**A vertex stage that reads a render target.** NXP's Vulkan driver for the
i.MX 8M Plus (Vivante GC7000UL, 6.4.11.p4) ends the process in `vkCmdDraw` when
a vertex shader reads a texture made as a render target, of color or of depth,
drawn to or not (#483). Such a draw is now an error there, and
`gpu::Limits::vertex_reads_render_targets` says so ahead of time (#485). Earlier
versions of the driver are taken to have the same fault. Any other texture is
still read in the vertex stage, and a render target in the fragment stage.
Where the vertex shader only declares the texture, the draw goes ahead. A
vertex shader that asks only for a render target's size is refused, though the
driver would draw it. No other device refuses anything new.

**Line numbers in a shader.** On every device, a line number in a SPIR-V
module's debug information could be mistaken for a sampler the shader reads,
and a draw or a program refused for the shape of a texture it never samples.
Line numbers are now skipped (#485).

## 0.9.1 — 2026-12-17

Four pull requests past 0.9.0: #473, #475, #476 and #478. #475 fixes drawing
with the `gpu` module on a Raspberry Pi 4 and 5, where a Pi 5 drew skinned
models cut up along the tiles, and #476 makes that fix cheaper. #478 makes
drawing an image faster. Nothing changes for a caller of `emblema`, `Canvas`
and the backends here, and `cargo semver-checks` against 0.9.0 finds no change
that needs more than a patch release in any of the fourteen crates. One change
alters what a renderer backend written outside this workspace may do; none is
known, so this is 0.9.1 and not 0.10.0, and it is listed first.

**What changes, for a backend outside this workspace.**
- The images variant of the built-in shader (`SolidKinds::Images`) draws
  images and nothing else: it no longer carries the core, so a solid color, a
  gradient or a glyph sent to it is drawn as an image. Choose the variant from
  the draw's material, as `BatchDraw::shader_variant` does, and only an image
  asks for it (#477, #478).

**A barrier V3DV loses between submissions.** Mesa's V3DV, on a Raspberry Pi 4
and 5, dropped a pipeline barrier still pending when a submission ended, so
the next could bin its geometry from a texture not yet written. In
flutter_scene on a Pi 5, a skinned model's vertex stage samples its joint
matrices from such a texture, and the model came out in pieces; on a Pi 4 a
test shows the same fault (#474). On Broadcom's vendor id, each recording of
the `gpu` module's, and a 2D frame that draws one of its textures, now opens
with a barrier that repeats the lost one (#475). #476 split it in two, since
V3DV holds back the geometry of every draw for a barrier that names the vertex
stages: the opening one leaves them out, and each `gpu` pass has its own for
them, on one image, so only a pass whose vertex stage samples a texture waits.
While a copy into a buffer may be unfinished it covers all memory, as a draw
may read the buffer for its vertices. Mesa has fixed the lost barrier, in
a1afc781189, but V3DV still ignores a pass's dependency on what is outside it,
so the barriers stay on every Mesa version.

What it costs, measured by fl-engine on a Pi 5 at 1280x1440, in frames a
second: flutter_scene's fscene example runs at 34.1 and its Toon example at
60.0, the display's limit. With #475 alone they ran at 33.6 and 57.1. fscene
ran at 42.2 with 0.9.0, timed on an earlier run, drawing much of the model in
pieces; Toon was not timed with it. The image the pass
barrier names is the context's one-pixel placeholder, which a 2D frame already
makes; on V3DV it is now made with the first `gpu` texture instead, by a
submission that is waited for.

**Images skip the rest of the shader.** A pipeline for images alone samples
the image directly and leaves out the solid color, gradient and glyph code that
every image draw passed through. Its translations are about 2,000 SPIR-V words
smaller. fl-engine measured flutter_scene's Car on a Pi 5: the 2D work of a
frame took 5.9 ms of GPU time against 7.4, one run each, and a 3D picture 32.9
ms on average against 35.6, four runs each (#478). Every one of the 60 shader
variants is a new translation. A Vulkan pipeline cache saved from 0.9.0 still
loads, but none of its built-in pipelines match, so each compiles once, and the
old entries stay in what is saved next.

**Board records.** The nearest sampler of #470, run on the i.MX 8M Plus's
GC7000UL (`docs/on-a-board.md`) and a Fire Max 11's Mali-G57
(`docs/on-android.md`) (#473), and the V3DV barrier's results and timing
(`docs/on-a-board.md`).

## 0.9.0 — 2026-12-10

Twenty-one pull requests past 0.8.1: #439, #441 to #443, #448 to #451, #454 to
#459, #461, #464 to #466 and #468 to #470. emblema now runs on Apple-silicon
macOS through KosmicKrisp and on Android through the NDK, and a DRM scanout
target says which of its frames the GPU has finished. Four fix drawing on the
i.MX 8M Plus's GC7000UL (#439, #449, #451, #454), and with #450 public_api
passes 302 of 302 on its Vulkan. Changes in `emblema-shaders` and
`emblema-hal-vulkan` break a direct dependent, two of them found by
`cargo semver-checks`, so this is 0.9.0. A caller of the `emblema` facade that
builds `ContextConfig` with `..Default::default()` and does not use
`emblema::vulkan::sampling` needs no change.

**What breaks, for a direct dependent, or a caller using them through
`emblema::vulkan`.**
- `emblema-shaders`: `SolidVariant::destination` is an
  `emblema_shaders::Destination`, not a `bool`. `SolidVariant::COUNT` is 60,
  from 40, so `SOLID_VARIANT_SPV` and `SOLID_VARIANT_FS_GLSL` hold 60, and
  `SolidVariant::index` numbers the variants afresh. `overrides()` has eight
  entries, from seven (#454).
- `emblema-hal-vulkan`: `ContextConfig` has a new public field,
  `sample_destination`, so a struct literal without `..` stops compiling
  (#454). `sampling::create_placeholder_binding` takes five parameters, from
  four (#470).
- `emblema-hal-vulkan`: the layout `sampling::create_descriptor_layout` makes
  declares a second sampler at `sampling::DESTINATION_SAMPLER_BINDING` (5), and
  `solid.wgsl` declares it too. A caller that allocates sets against that layout
  sizes its pool for two samplers and writes binding 5; a backend outside this
  workspace that builds its own layout for the built-in shader declares it
  (#470).
- On every platform, a build of `emblema-hal-vulkan` without `sync-file`
  reports `export_sync_file` and `import_sync_file` false, and one without
  `dma-buf` reports `dma_buf.import` and `foreign_acquire` false. KosmicKrisp
  on macOS offers the fd extensions, which had made them look available. The
  facade turns both features on for Linux (#443).

**Added.**
- `emblema-present-drm` (`emblema::drm`): `DrmScanoutTarget` numbers each
  submission with a `FrameSerial`. `last_serial()` names the latest;
  `completed_serial(ctx)` says, without waiting, the newest serial that has
  finished along with every earlier one; and `wait_for_serial(ctx, serial)`
  waits for one, bounded. A submit that fails takes no serial, and a frame
  retired unfinished is never reported finished. Dropping a target waits for
  nothing, and `destroy` waits a bounded time without saying whether it ran
  out, so call `wait_for_serial(last_serial())` first (#456).
- Android: emblema builds with the NDK (r28c, API 29 and up), presents to an
  `ANativeWindow` upright in either orientation, and runs its suites in an
  emulator and on a Mali-G57 tablet. The C library has a SONAME on Android only.
  `emblema-hal-gles`'s `gbm` feature is refused there, as on every other
  non-Linux target (#457, #461, #464).
- macOS and iOS: `emblema_present_vk::create_metal_surface`, also
  `emblema::wsi::create_metal_surface`, for a caller's `CAMetalLayer` (#443).
- `SwapchainTarget::stale_rebuilds` counts the swapchain rebuilds the
  presentation engine forced, not those asked for with `reconfigure`, so a
  swapchain rebuilt before every frame can be seen (#459).
- `emblema_shaders::Destination` (`None`, `Fetched`, `Sampled`; non-exhaustive)
  (#454); `emblema_shaders::SOLID_VS_SPV`, the built-in shader's vertex stage
  alone, also listed in `MODULES` (#449);
  `emblema_hal_vulkan::sampling::DESTINATION_SAMPLER_BINDING` (#470).

**What answers differently.**
- `SwapchainTarget` asks for `preTransform = IDENTITY` wherever the surface
  supports it, instead of `currentTransform`, so the compositor rotates a
  rotated display. A suboptimal report caused only by that difference no longer
  rebuilds the swapchain. On Linux, Windows and macOS the surface already
  reports identity, so nothing changes there (#457).
- Portability enumeration is enabled wherever the loader offers it, `Auto`
  prefers a conformant driver over a portability one of the same kind, and
  `VK_KHR_portability_subset` is enabled when offered, so a context can be made
  with the Vulkan SDK's defaults on macOS. `create_headless_surface` refuses a
  surface the device cannot present to (#443).
- The host memory block size is raised to the device's unless a 16x16 RGBA8
  optimal image can use a device-local type the host cannot map, where every
  type the device lists was checked. On gfxstream over SwiftShader, a texture
  larger than a host block now shares a block instead of taking an allocation
  of its own (#469).
- Where the destination is sampled (`Destination::Sampled`: the GC7000UL's
  Vulkan driver, or `ContextConfig::sample_destination`), the read goes through
  a nearest sampler at its own binding. Forced on a Mali-G57 and on SwiftShader,
  the linear sampler had mixed in about 1/255 of the neighboring pixel. Not yet
  run on the GC7000UL (#470).
- A conic is split by the closed form of its midpoint error, not a
  subtraction, and the rounded superellipse takes its transcendentals from the
  `libm` crate, not the system's, so it is the same outline on every platform.
  `round-superellipse` costs 302 vertices and 894 indices, from 305 and 903
  (#448).
- On the PowerVR BXE-4-32 (VisionFive 2), the GLES compiler's "Interface block
  type in this shader" warning on the advanced-blend output is kept as a
  warning, so a checked context no longer reports errors there (#442).

**Fixed, on the i.MX 8M Plus's GC7000UL.**
- On Vulkan, images drew as flat colors, and meshes, blurs, morphology and
  layers failed: the solid shader passed a member of a structure parameter
  straight to a call, which Vivante's compiler mishandles. It passes none now,
  and a test reads the SPIR-V to keep it so (#439).
- On Vulkan, every runtime effect read its own position as (0, 0). Each
  pipeline's vertex stage now comes from a module holding only the vertex
  entry point (#449).
- On GLES, a Multiply layer read the wrong alpha after its first render. Each
  pass now unbinds the program before its draws (#451).
- On Vulkan, advanced blend modes blended in the shader were wrong on every
  render. The destination is read with a sampled read placed by the fragment
  position on that driver, and `blend_tint` unpremultiplies with an `if` per
  operand on every device (#454).

**Tooling and tests.** CI runs the suites on a self-hosted Apple-silicon Mac
through KosmicKrisp and on Android in an x86-64 emulator under SwiftShader
(#455, #458, #464). `cargo xtask verify` and `gate` build off Linux, and
`cargo xtask report` prints the backend's error when no Vulkan device can be
made (#443, #458). `cargo xtask bundle-macos` packages a built program as a
macOS app with the Vulkan loader and KosmicKrisp bundled (#465, #466). The
rotated difference clip allows the vertex snapping the specifications allow,
and the gradient routes are bounded by the device's sub-pixel grid (#450,
#468). docs/on-a-board.md records V3D's advanced blend fault as the driver's
(#441).

## 0.8.1 — 2026-12-08

Two merges past 0.8.0: #434 and #435. Both fix drawing on the i.MX 8M Plus's
GC7000UL under Vivante's Vulkan driver, found running Flutter's new_gallery
through fl-engine: images were sampled at their center, and a path clip drawn
right after an unclipped draw admitted nothing. With both, new_gallery's frame
there matches RADV's to within edge antialiasing. Nothing changes for a caller
of `emblema`, `Canvas` and the backends here. One change breaks a renderer
backend written outside this workspace; none is known, so this is 0.8.1 and not
0.9.0, and it is listed first.

**What breaks, for a backend outside this workspace.**
- The shader no longer asks a texture its size: it reads the new
  `layout::TEXTURE_SIZE`, which `BatchDraw::to_uniform` leaves at zero. An
  image or a mesh draw packed with `to_uniform` still compiles and draws
  wrongly. Pack those with the new `BatchDraw::to_uniform_sampling`, which
  writes the bound texture's size, as both backends here do (#434).

**An image's texture size comes from the paint block.** The shader read each
texture's size with `textureDimensions`, and on the GC7000UL Vivante's driver
answered one by one for a four-by-four image at each of its three levels, so
every sample landed at the image's center: a checkerboard drew as its average
color. Both backends now write the width and height of the texture bound at an
image's or a mesh's slot into `layout::TEXTURE_SIZE` (`stops[3].xy`, which
neither kind uses) at submission, and `solid.wgsl` reads it from there. One
shader still serves every backend (#433, #434).

**A path clip after an unclipped draw, on Vivante's Vulkan.** The Vulkan
backend set the stencil reference only when its value changed. Once a pass has
a stencil buffer, an unclipped draw and a clip at the first depth both use
reference 0 with different pipelines, so the set was skipped for the clip's.
Vulkan keeps that state across a bind, but on the GC7000UL the clip then
admitted nothing. The backend now sets the reference again after every
pipeline bind, at most one command per bind on every device. The new test
`a_path_clip_after_an_unclipped_draw_still_admits_its_inside` covers that
order (#432, #435).

## 0.8.0 — 2026-12-07

Twenty-three merges past 0.7.1: #395, #398 to #400, #402 to #404, #406 to
#409, #412 to #418, #420, #421, #424, #425 and #429. emblema now builds on
Windows, and Linux-only code moved behind Cargo features. For a crate that
depends on `emblema-hal`, `emblema-hal-vulkan`, `emblema-hal-gles` or
`emblema-present-vk` directly, that removes API or window surfaces unless a
feature is turned on, so this is 0.8.0. The `emblema` facade turns on the Linux
capabilities and surfaces for Linux, so its API there is what it was. Also: a
probe of what a device does with a stencil write mask, Flutter GPU textures
that keep their image views, wide circle and oval strokes filled, Vivante's
GLES drawing again, and V3D's GLES advanced blends declined.

**What breaks, for a direct dependent.**
- `emblema-hal`: `ExternalImageDesc`, `DmaBufPlane`,
  `TextureDescriptor::external` and `HalContext`'s `export_texture`,
  `import_texture` and `import_sampled_texture` need the `dma-buf` feature;
  `HalFence::export_sync_file` needs `sync-file` (#395).
- `emblema-hal-vulkan`: the `external` module, dedicated texture memory and
  `VulkanContext`'s `create_exportable_texture`, `import_texture`,
  `import_sampled_texture`, `texture_modifier` and `export_texture` need
  `dma-buf`. Without it, `create_exportable_texture` called through
  `HalContext` returns `Error::Unsupported`, on Linux too (#395).
- `emblema-hal-vulkan` and `emblema-present-vk`: `surface_extensions()` lists a
  window system's surface extension only with its feature, `wayland`, `x11`
  (xcb and xlib), `win32`, `metal-surface` or `android`, where it always listed
  Wayland's and X11's. Without one, `create_window_surface` returns
  `Error::Unsupported`. `VK_EXT_headless_surface` is always listed (#395).
- `emblema-hal-gles`: `DisplayTarget::Gbm` reports the target unsupported
  without the new `gbm` feature, and libgbm is loaded only with it (#395).
- Each feature is refused with a `compile_error!` on a target that cannot have
  it.
- Through the facade, Android gets `dma-buf`, `sync-file` and the Android
  surface: `DisplayTarget::Gbm` is unsupported there, and the Wayland and X11
  surface extensions are not listed. On macOS the facade no longer has
  `Context::import_image` or the dma-buf types (#395).

**What answers differently.**
- On a GLES context whose `GL_RENDERER` begins `V3D ` (Raspberry Pi 4 and 5),
  `Capabilities::advanced_blend` is false. A canvas made
  `with_advanced_blends_in_shader` blends those modes in the shader; a
  recording that draws one without it gets `Error::Unsupported`, where the
  picture was wrong. `EMBLEMA_GLES_KEEP_V3D_ADVANCED_BLEND` keeps the driver's
  blends, for measurement only (#429).
- On Vivante's GLES (i.MX 8M Plus), solid colors, gradients, images, meshes and
  the blur and morphology passes drew nothing, and now draw (#420).
- A circle stroked at least as wide as its diameter, and an oval at least as
  wide as its shorter axis, are filled out to the stroke's outer edge. Their
  pixels change, a solid antialiased one's too; a dashed stroke and one under a
  pixel wide stay strokes (#417, #418).
- With the `gpu` feature, the first draw that writes stencil through a mask
  holding bits back, or through a back mask unlike the front's, measures its
  depth and stencil format if that has not been measured: one small
  submission, waited for, with the open recording set aside meanwhile. A
  device found to have a fault has those draws refused, where only the two
  drivers named for it did, and `gpu_limits` says what was measured (#414).
- A refused DRM commit leaves the frame acquired and its fence kept, where the
  fence was dropped and the slot looked free while the GPU drew into it. A
  retry waits on the CPU. `HalFence` may refuse a second export, and a Vulkan
  fence's sync_file does. A frame drawn again keeps the fences it replaced and
  retires them with the last. `cpu_waits` counts only commits the display
  took. A fence wait that ran out before a commit is `Error::Timeout`, where
  the half-drawn buffer went to the display (#399).

**Windows.** The workspace, without `emblema-present-drm`, builds and passes
clippy natively on `aarch64-pc-windows-msvc` in CI, and its tests run there on
lavapipe; a Linux job type-checks it for that target. The facade picks
capabilities and surfaces per target. `emblema-present-vk`'s
`create_window_surface`, reached as `emblema::wsi::create_window_surface`, makes
a `VkSurfaceKHR` for a `raw-window-handle` window. `docs/architecture.md` has a
table of platforms and the README how to build on Windows; `docs/on-a-board.md`
has a run on a Snapdragon X through Dozen. The C API's exports are read with
`object`, so an MSVC build's are checked (#395, #398, #400, #402, #403, #406,
#407, #409). Android is type-checked in CI for both its targets (#425).

**Measuring stencil write masks.** `VulkanContext::gpu_measure_stencil_write_masks`
measures, ahead of time, each of S8, D24S8 and D32S8 that the device draws into
and that has not been measured, for a caller that would rather pay before its
first frame. The probe draws into a small target of the format and reads back
what each mask did. A probe that cannot see what it drew, or that the device
will not be set up for, is taken as both faults. One that times out, or finds
the device lost or out of memory, is the caller's error, and that format is
measured again when next asked for (#414, #415).

**A Flutter GPU texture keeps its views.** With the `gpu` feature, a texture
keeps one image view for each level and slice attached and one to sample
through, and the context keeps a framebuffer for each set of attachments,
where each pass made them again. On lavapipe, a pass begun behind a long draw
took about 2.5 s and takes about 4 microseconds. `gpu_framebuffer_count` says
how many are kept (#408, #405). What still waits on lavapipe of Mesa 26.2, and
does not on Mesa main, is in `docs/on-a-board.md` (#413, #416).

**Vivante's GLES.** The built-in fragment shader carried coverage in a
module-scope variable, which the GC7000UL's compiler reads as zero after a call
to a function that has a store to it anywhere, taken or not. It is a local now;
nothing computed changes. `emblema_shaders::GLSL_SOURCES` lists every GLSL ES
source the crate emits (#420, #419).

**Also.** The C API's design for device loss is in `docs/architecture.md`
(#412). Paths past a wait that times out are tested (#421). A GLES difference
on radeonsi was traced, by measurement, to its inline-uniforms variant (#424).
Two board tests that were wrong were corrected (#404).

## 0.7.1 — 2026-12-05

Five merges past 0.7.0: #386 and #388 to #391. Nothing breaks: each addition is
a field or a variant of a type that 0.7.0 made `#[non_exhaustive]` for this.
Three are what fl-engine's Flutter GPU asked for: the size of the device's own
memory, textures made holding zeros, and texture arrays. Two come from running
0.7.0's GLES backend on an i.MX 8M Plus. Three things answer differently than
in 0.7.0, two from texture arrays and one on Vivante, and are listed first.

**What answers differently.**
- `TextureType::from_index(4)`, `flutter_gpu`'s `texture2DArray`, is
  `TextureType::Texture2DArray`, where it was `Texture2D`; `gpu_texture_image`
  refuses it whatever its layer count, as it refuses any texture of layers
  (#391).
- A draw that binds a texture of another shape than its shader's sampler (an
  array or a cube through a `sampler2D`, a single-layer 2D texture or a cube
  through a `sampler2DArray`) is refused with `Error::Unsupported`, where what
  it read was undefined; so is a program whose two stages use one binding as
  different shapes. Shaders are read when they are made for the shape of each
  combined sampler of set 0 their entry point's code reaches; a sampler the
  reader cannot place is not checked (#391).
- On a driver whose `GL_VENDOR` names Vivante, `GlesContext::register_program`
  refuses with `Error::Backend` a program it cannot read safely, where it
  compiled it; see below (#388).

**The size of the device's own memory.** `GpuSupport::device_local_memory` is
the size in bytes of the device's largest `DEVICE_LOCAL` heap, its whole size
and not what is free in it, 0 on GLES, for a caller sizing what it asks of the
device. On a board whose GPU shares the system's memory it is the share the GPU
may use: 904 MiB of an i.MX 8M Plus's 3.5 GiB, 1 GiB of a BeaglePlay's 2 GiB,
1.92 GiB of an RK3566's 4 GiB, 15.3 GiB of an SA8155P's 16 GiB (#386).

**A texture can be made holding zeros.** `TextureDescriptor::zeroed`, false by
default, clears every level and slice when the texture is made, and the texture
counts as written: it may be sampled, loaded as an attachment, copied from,
read back or made an image of before anything has written it, and reads zeros.
A zeroed texture that is transient, multisampled, compressed, or of a format
the device cannot copy into (`FormatSupport::transfer`) is refused by name. The
clear is submitted on its own and not waited for, as `gpu_write_texture`'s
writes are, and counts toward `MAX_PENDING_WRITES` (64) with them: past that,
making one waits for the oldest, and is refused with `Error::Timeout`, having
made nothing, if the device has not run it in time (#390, #385).

**Texture arrays.** `TextureType::Texture2DArray` is a 2D texture of one or
more layers, sampled through a 2D-array view whatever its layer count, so a
`sampler2DArray` reads even a one-layer array. A `Texture2D` of several layers
is sampled as an array, as in 0.7.0. `GpuSupport::texture_arrays` says so: true
on every Vulkan device, false on GLES (#391, #379).

**On Vivante's GLES, a program's uniform-block arrays are kept whole.** On the
i.MX 8M Plus's GC7000UL, a fragment program that reads only some elements of a
uniform block's array at constant indices made the driver read and write past a
heap block, which surfaced as segfaults and `munmap_chunk()` aborts. Where
`GL_VENDOR` names Vivante, `GlesContext::register_program` rewrites the
program's GLSL ES so every element of each such array stays in use; the
pictures are unchanged. Every program is read first, whether or not it has such
an array, and one it cannot read safely is refused with `Error::Backend` and
the reason: for instance a name beginning `emblema_`, a `#define` that declares
or names part of the interface, a `\` continuation outside a directive, a
struct or block inside `#if`, a block array without a literal size, or a
rewrite adding more than 256 KiB of source or 4,096 reads. Vulkan is untouched
(#388).

**One GBM device for each render node, kept for the process.** Vivante's
`libEGL` destroys each GBM device again from an exit handler, after the
application has. The GLES backend now keeps one GBM device for each render node
for the life of the process, and every GBM context shares its EGL display
(#389).

## 0.7.0 — 2026-12-04

Fourteen merges past 0.6.4: #367 to #374, #376 to #378, #380, #381 and #383. It
is a minor release because it breaks callers, once, on purpose. Most of it is
what fl-engine's Flutter GPU needs: a vertex buffer read once an instance, a
depth and stencil attachment at a level and slice, anisotropic sampling, and a
runtime image filter that says how it reads its input. The rest is a device
that can be lost and made again, and what running 0.6.4 on a Pi 4 and an RK3566
found. Nothing is removed.

**What breaks, and how to build against it.**
- `VertexBufferLayout` gains `step` (#372).
- `DepthStencilAttachment` gains `level` and `slice`; `transient()` sets both
  to 0 (#373).
- `ImageFilter::Runtime` and `Material::Runtime` each gain `sampling` (#374).
- `DmaBufSupport` gains `foreign_acquire`, and `Capability` gains
  `ForeignAcquire` (#371) and `SamplerAnisotropy` (#380), so an exhaustive
  match on it needs the two arms, and `Capability::ALL` is a
  `[Capability; 14]` where it was a `[Capability; 12]`.
- The `gpu` module's `TextureType`, `TextureDescriptor` and
  `SamplerDescriptor`, and `emblema-hal`'s `GpuSupport`, are
  `#[non_exhaustive]`. Outside their crates, build them from a starting value
  and set the fields, which all stay public: `TextureDescriptor::sampled` for a
  texture, `Default` for `SamplerDescriptor` and `GpuSupport`. A match on
  `TextureType` needs a wildcard arm. This is what lets texture arrays and
  later additions to these types come in a 0.7.x release instead of 0.8.0
  (#378).
- `emblema_hal_vulkan::sampling::Bindings::set_for`, backend plumbing, takes
  a `&BatchDraw` where it took an array of texture slots (#374).
- Some calls answer with a different `Error`: a device loss is `DeviceLost`
  where the 2D renderer's submit, a fence's status, its sync-file export and
  the swapchain said `Backend` (#376); `KmsOutput::import_dmabuf` says
  `Unsupported` where the display declines the memory, where it said
  `Backend` (#368); a swapchain frame wait that times out says `Timeout`
  (#376); and destroying a handle made by another context is dropped rather
  than freed through the wrong device (#377).

**A vertex buffer can be read once an instance.** `VertexBufferLayout::step`,
`VertexStep::Vertex` or `VertexStep::Instance`, is the binding's input rate.
A buffer read once an instance must hold the instance count times its stride
past its offset, indexed or not, and a draw that would read past that is
refused with `LimitExceeded`. `VertexLayout::buffer` gives a binding's whole
layout (#372).

**Depth and stencil draw into one level and slice, as color does.** A
`DepthStencilAttachment`'s `level` and `slice` are refused past its texture's
levels or slices, the pass takes that level's size, and a load is refused
where that level and slice hold nothing or where the driver loads the base
instead (`GpuSupport::subresource_load`). That one subresource is marked
written when it is stored (#373).

**A gpu sampler can filter anisotropically.**
`SamplerDescriptor::max_anisotropy` is 1 by default, which is none, as 0 is.
The device is made with the feature where it has it, and
`GpuSupport::max_sampler_anisotropy` reports its limit in whole steps, 0 where
the feature is off, as on GLES. A draw that binds a sampler past the limit is
refused with `LimitExceeded` before anything else is done, not clamped.
`Capability::SamplerAnisotropy` withholds the feature (#380).

**A program filtering a layer says how it reads its input.**
`ImageFilter::Runtime`'s `sampling` matches `dart:ui`'s `ImageFilter.shader`
and its `filterQuality`, whose default is none. Nearest reads the nearest
texel of the base level. Every other mode reads through the linear sampler,
as Impeller maps them, since a sampler has no bicubic.
`Material::binds_nearest_sampler` tells a backend which to bind. Before this
the input was read through the linear sampler; it only looked nearest because
a filter pass is the size of its source. The catalog's scenes state linear
and draw what they drew (#374).

**A lost device is refused fast, and can be made again.**
- A `VK_ERROR_DEVICE_LOST` from a queue submission or a fence wait is
  recorded on the context. From then on, every call that would use the
  device returns `Error::DeviceLost` without asking the driver, across the 2D
  renderer, external images and the `gpu` module. Releasing still releases,
  and a fence wait answers at once, so dropping the context does not wait out
  a timeout. The 2D renderer's submit, and a fence's status and sync-file
  export, name a loss as `DeviceLost` where they said `Backend`. `is_lost()`
  says so, on the Vulkan context, `HalContext` and `emblema::Context`, and
  `VulkanContext::mark_lost()` records a loss the context could not see. The
  swapchain refuses acquire and present on a lost context, and a swapchain
  frame wait that times out returns `Error::Timeout` and keeps its fence,
  where it waited without a bound (#376).
- `recover()` makes the device again on the same physical device and
  instance, with the same configuration, so a surface made from that instance
  survives. Registered runtime programs keep their ids, and the pipeline
  cache is carried over where the lost device still gives it up. What the
  caller made does not come back: each handle carries a tag naming the device
  that made it, and one from a lost device is refused with `DeviceLost`
  wherever it is used. Destroying it still goes to the device that made it,
  which the context keeps, retired, until nothing of the caller's is left;
  `retired_devices()` says how many it holds. `DeviceToken` (from
  `device_token()`, checked with `has_device()` and `device_by_token()`) is
  that tag for a caller's own Vulkan objects; `VulkanContext::wrap_image()`
  wraps a swapchain image under it; and `release_retired()` lets go of a
  retired device without waiting for the next frame (#377).
- `emblema::Context` and `HalContext` gain `mark_lost()` and `recover()`,
  `HalContext` gains `recoveries()` and `emblema::Context` gains
  `retired_devices()`, `HalContext`'s with defaults, so code written over
  either backend can use them; a GLES context ignores the mark and refuses to
  recover by name. The DRM scanout target keeps the display's last frame
  through a reset: a loss on its own fence marks the context lost, a frame on a
  lost context or from a ring made before the recovery is refused at acquire
  and at present, and `DrmScanoutTarget::recover(ctx)` builds the ring again on
  the new device at the same format and layout. The buffers the display may be
  showing keep their framebuffers until a flip replaces them, so a reset is not
  a black screen; `held_framebuffers()` says how many it holds. If the rebuild
  fails, the target holds no ring and refuses frames until it is recovered
  again or destroyed. An opt-in test resets a board's GPU; on the RK3566 under
  PanVK, panfrost resets a hung GPU about half a second in but the driver
  reports the work as done, not as lost, so the loss is seen only where the
  caller learns of it another way and calls `mark_lost()`; `recover()` then
  made the device again there in about 225 ms (#381).

**An imported frame is acquired from the foreign queue.** A dma-buf imported
to be sampled is recorded as `UNDEFINED`, as it is created, where it was
recorded as `PREINITIALIZED`, which the validation layer refuses. Where the
device offers `VK_EXT_queue_family_foreign`, now asked for with the other
external memory extensions, the first transition acquires it from
`VK_QUEUE_FAMILY_FOREIGN_EXT` out of `GENERAL`, which is what keeps a foreign
producer's contents. `DmaBufSupport::foreign_acquire` says whether it does.
Without the extension the first transition starts from `UNDEFINED`, which
kept the frame on every driver measured and promises nothing (#371).

**Scanout on a Pi 4 and an RK3566.**
- A Pi 4's vc4 declines memory v3d allocated, which it cannot scan out
  without an IOMMU. `KmsOutput::import_dmabuf` now reports that as
  `Error::Unsupported` naming `with_gbm`, where it was "Invalid argument",
  and closes what it had imported. `DrmScanoutTarget::new` and `with_gbm`
  release the ring built so far when a buffer is refused. A resize rebuilds a
  renderer-allocated ring at the negotiated layout, where it used linear
  (#368).
- The RK3566's display plane takes XR24, not AR24, so under Mesa 26.3's PanVK
  no scanout target could be built. `render_formats` now follows each
  eight-bit code with alpha by its opaque twin at the same layouts, XR24 after
  AR24 and XB24 after AB24, and the target gives the display each buffer
  under the code it negotiated (#370).

**A draw that changes state finds its pipeline for less.** The pipeline table
looks a draw's state up by a view of it, copying a key only when a pipeline
is built, and hashes with a multiply and rotate per word. Draws alternating
between two states recorded in 364 ns where they took 457 on an RDNA2
integrated GPU, and in 143 ns where they took 195 on lavapipe (#369).

**Excused validation warnings no longer fail `prepare`'s clean check.** The
UpdateAfterBind messages kept as warnings since 0.6.4 failed two of its
tests on the devices that report them (#367).

**The golden test runs from a binary copied to a board.** It takes
`EMBLEMA_GOLDEN_IMAGES`, naming the `tests/golden` directory, as the shader
snapshots and cost baseline take theirs (#383).

## 0.6.4 — 2026-12-03

Nine merges past 0.6.3: #355 to #362, and #365. One is new API that
fl-engine's `Texture.asImage` needs; the others come from running 0.6.3 on two
boards, an i.MX 8M Plus (VeriSilicon GC7000UL) and an SA8155P (Qualcomm
Adreno 640). One method and two fields of `gpu::Limits` are new, behind the
`gpu` feature; `VulkanContext::has_instance_extension` beside
`has_extension`, and an `EXCUSED` constant in each backend's validation log,
are new without it. Nothing is removed. Three things a caller of 0.6.3 could do
are now refused. One was undefined before: writing or reading back, with the
renderer's own calls, an image that is another module's texture. The other
two drew the wrong picture on the one device each is refused on: a stencil
write mask on the GC7000UL, and a back face's own stencil write mask on the
Adreno 640.

**The 2D renderer draws a `gpu` texture as an image.**
`VulkanContext::gpu_texture_image` gives a `VulkanTexture` over a texture of
the `gpu` module's, to draw as any image is drawn, with nothing copied:
`flutter_gpu`'s `Texture.asImage`. It borrows the texture, as a swapchain
image is borrowed, so destroying it releases nothing; the caller keeps the
texture past every frame that draws the image, and draws it between the
module's submissions and not within one. It is refused for a texture that is
not a single-sampled 2D one a shader reads, one nothing has written or
drawn, one a recording not yet submitted uses, and a format the renderer has
no image of. It has every level only where each has been written. The
renderer's `write_image` and `read_image` are refused for such an image:
they would leave the texture in a layout only the borrowed handle knew of
(#355).

**A surface extension is asked for before it is called into.**
`create_headless_surface` said it returned `Unsupported` where the loader
does not offer `VK_EXT_headless_surface`, and never asked; on an instance
without the extension the call aborted the process. On the i.MX 8M Plus,
whose driver offers only `VK_KHR_surface` and `VK_KHR_wayland_surface`, that
took down two test suites whole. The context keeps the instance extensions
it was made with, `has_instance_extension` asks for one, and the headless
surface, `SwapchainTarget::new` and `destroy_surface` each refuse or do
nothing without theirs (#356).

**A stencil write mask is refused where the device writes every bit.** On
the i.MX 8M Plus's GC7000UL, with driver 6.4.11, stencil is written through
no write mask at all, whether the mask is set while recording or built into
the pipeline. A mask cannot be emulated, so there a draw that would write
through a mask holding back any of the eight bits is refused with
`Error::Unsupported`; a face whose every outcome keeps the value writes
nothing and is drawn with. `Limits::stencil_write_mask` says which devices.
The device is named by vendor, device id and driver version together, so no
other Vivante GPU and no later driver is taken to have the fault without
having been measured (#357, #362). The test of each face's own mask, which
draws through a partial one, skips there and says so (#365).

**A back face's own stencil write mask is refused on the Adreno 640.**
Qualcomm's Vulkan driver 512.649.0 for it writes both faces' stencil through
the front face's write mask. A draw whose back face changes stencil through
a mask that is not the front's is refused there with `Error::Unsupported`,
and `Limits::stencil_write_mask_per_face` says which devices. Named by
vendor, device id and driver version, as above. The 2D renderer never gives
the faces different masks and draws as it did (#360).

**The 2D renderer's pipelines are made on the Adreno 640.** Qualcomm's
shader compiler stopped on every one of them, with `ERROR_UNKNOWN`: it takes
the names naga gives a module's varyings as symbols, and these sources name
an input and an output alike. The varyings are now left unnamed in the
SPIR-V. A name has no meaning there, so nothing any driver runs changes
(#358).

**The validation layer's UpdateAfterBind objections are excused where the
device earns them.** Mesa's pvr on a BeaglePlay and VeriSilicon's driver on
the i.MX 8M Plus report every UpdateAfterBind descriptor limit as 0, and the
layer then calls any pipeline layout with a binding an error, though nothing
here makes a set that updates after binding. Where a device reports such a
limit below the ordinary one beside it, a validated context keeps that
message as a warning that begins "[not an error here: " and the reason.
Every other error, on those devices too, is still one (#359, #336).

**The Adreno 640's GLES packing note is a warning.** Its GLES driver sends
"Packing allocations for resource %p", a performance note, at high severity,
and a validated context fails on any high-severity message. From that
renderer, with that text, source and type, it is kept as a warning that
begins the same way, with the reason. Each backend's log names that
beginning as `EXCUSED` (#361).

## 0.6.3 — 2026-12-02

Four merges past 0.6.2, each closing an issue the review of fl-engine's move
to 0.6.2 or a board run raised: #349, #350, #351 and #352. Two fields of
`gpu::Limits` are new, behind the `gpu` feature; nothing is removed, and the
2D renderer draws what it drew. Two things a caller of 0.6.2 could do are
now refused, and each was undefined before: blending a pass's color
attachments differently on a device that cannot, and reading a level or
slice nothing has written.

**Color attachments blend differently where the device can.** A
`DrawState` has a blend entry for each color attachment, and Vulkan takes
entries that differ only with `independentBlend`, which the device was never
made with: a pass of two attachments with one blended and one not was
invalid usage nothing refused. A state with fewer entries than the pass has
attachments is padded with the default, so a caller reached it without
meaning to. The feature is enabled where the device has it, and
`Limits::independent_blend` says so; where it is not, a draw whose entries
differ, those left at the default counted, is refused with
`Error::Unsupported` (#347).

**The largest a pass may be, for a caller to ask.** `gpu_begin_pass`
refused a pass past the device's framebuffer limits, and `gpu::Limits` gave
the viewport's and not these. `Limits::max_framebuffer_dimensions` gives
them, and the function's documentation says it refuses such a size (#348).

**What has been written is known for each level and slice.** A read, a copy
out or a load of a level was refused only if nothing had written the
texture at all; once anything had, every other level and slice read as
whatever its memory held. Each is now refused by name until a write, a copy
into any part of it, a pass that stores to it or a resolve has reached it.
Sampling is still checked for the texture alone, since a binding is a view
of every level (#333).

**A Vulkan test suite that can make no context fails.** Every device test
skipped when it could not make a context, so a suite whose every context
failed passed having run nothing, as on an RK3588 whose validation layer
would not load. The default device not being there is now a failure that
says why; `EMBLEMA_NO_VULKAN=1` says a machine has no Vulkan and turns them
back into skips. Nothing published changes (#331).

## 0.6.2 — 2026-12-02

One merge past 0.6.1, #344, again for fl-engine's Flutter GPU: fewer
pipelines for what a caller varies, a bound on how many a program keeps, the
device's limits for a caller to ask, and a draw that is recorded faster. One
function and one type are new, behind the `gpu` feature; nothing is removed,
and the 2D renderer draws what it drew. A program held to 1,024 pipelines is
the one thing a caller of 0.6.1 can meet as a refusal.

**A stencil mask is a draw's, not a pipeline's.** `DrawState`'s stencil read
and write masks are set as a draw is recorded, as its reference already was,
and are no longer part of what a pipeline is built for. A caller that changes
a mask per draw gets one pipeline where it got one for each mask.

**A pipeline is for a kind of pass, not for one render pass object.** A
pipeline was built for each render pass object a program was drawn in, and
there is one of those for every way a pass loads, stores and lays out its
attachments. Vulkan lets a pipeline be drawn with in any pass whose
attachments have the same formats and sample counts, so one is now built for
those and shared: a program drawn into a target that is cleared in one pass
and loaded in the next has one pipeline for a state where it had two.

**The pipelines kept for one program are held to 1,024.** Each state and kind
of pass a program is drawn with makes a pipeline, compiled when the draw is
recorded and kept until the program is destroyed, and nothing bounded how
many. A draw that would make one more is refused with
`Error::LimitExceeded`; the draws before it stand and the pipelines it has
are still drawn with. This is the one thing here a caller of 0.6.1 can meet
as a refusal: a program drawn with every pairing of a few blend, depth and
cull states has a hundred or two, and one given a new state for every draw
is what the limit is for.

**What the device takes, for a caller to ask.** `VulkanContext::gpu_limits`
gives a new `gpu::Limits`: the most color attachments, the largest viewport
and how far out one may be placed, the longest uniform range and the
alignment its offset needs, and the pipelines kept for a program. Each is
still checked here. A caller that refuses a thing at its own API, as
fl-engine does for Flutter GPU, can refuse exactly what the device would.

**Recording a draw of the same state as the one before costs half what it
did.** The device's limits were read from the driver on every pass, draw,
program and texture; they are read once when the context is made. A draw
copied the device's table of functions, and its own state to look its
pipeline up; it borrows the one, and compares the other with the draw
before. Over 20,000 draws of one state, without the validation layer, a draw
recorded in 247 ns on an RDNA2 integrated GPU records in 107, and on lavapipe
186 ns became 103, with the calls that set the masks added. Draws that
alternate between two states cost what they did, about 460 ns on that GPU
and 190 on lavapipe: there the driver's own work on a change of pipeline is
most of it. With the validation layer a draw costs some 2,800 ns either way.

## 0.6.1 — 2026-12-02

One merge past 0.6.0, #337, for fl-engine's Flutter GPU, which draws through a
viewport turned over as Impeller does. One function is new, behind the `gpu`
feature; nothing is removed, and the 2D renderer draws what it drew. What is
newly refused was undefined in the driver before.

**A viewport can be turned over.** A `gpu::Viewport` with a negative `height`
draws upside down: `y` is the edge the bottom of clip space lands on, and the
viewport reaches up from it. A caller whose clip space has `y` up, as OpenGL's
and Metal's does, draws through one; Impeller does it for Flutter GPU on
Vulkan, so fl-engine has to. It is core from Vulkan 1.1. A 1.0 device is now
made with `VK_KHR_maintenance1` where it has it, and
`VulkanContext::gpu_flips_viewports` says whether a device takes one: every
device but a 1.0 one without the extension, where a draw with one is refused.
A viewport of no height is still refused, and one above zero draws as before.

**More of what a caller can get wrong with a number is refused.** A viewport
is checked against the device's `viewportBoundsRange`, not only its largest
size, so one placed further out than the device allows is an error and not
undefined. A depth clear value outside zero to one, or one that is not a
number, is refused when the pass begins, whether or not the depth is cleared:
the device is given it either way. A vertex buffer's stride and a
vertex attribute's offset are checked against the device's limits when a
program is made. Each was passed to the driver as it was given. And on a 1.0
device made with `VK_KHR_maintenance1`, whether a format can be copied is read
from the bits that extension gives it, as it is from 1.1.

## 0.6.0 — 2026-12-01

Twelve merges past 0.5.0, #317 to #328. They add what a 3D API over the
Vulkan backend needs, which fl-engine's Flutter GPU is built on: what the
device offers such a caller, and a `gpu` module of buffers, textures, programs,
passes, draws, copies and submissions that are not waited for. A context now
runs at the highest Vulkan version its loader and device share, with a path
for each version down to 1.0. The 2D renderer draws what it drew. New fields
on `Capabilities` and `ContextConfig` and new `Capability` variants break a
struct literal or an exhaustive `match`, so the version is 0.6.0 rather than
0.5.1. Nothing is removed or changes meaning.

### A device for a caller that builds its own pipelines

**What the device offers a 3D API over it.** `Capabilities::gpu` is a new
`GpuSupport`. It says whether the device was made with extended dynamic state
(its first two parts), push descriptors, pipeline robustness and polygon modes
other than fill,
whether a memory type is lazily allocated, and the alignment a uniform range's
offset needs. The 2D renderer uses none of these, since it builds every
pipeline it draws with. They are for a caller that builds pipelines from
someone else's shaders and sets their state per draw, as Flutter GPU does, so
that caller can pick a path for each device instead of finding out from a
validation error. GLES reports none of them. Each has a `Capability` variant to
withhold it, so a fallback can be tested on a device that has the feature.

**Robust buffer access for one pipeline, or the whole device.** A shader that
reads a buffer outside its bounds gets a defined value, not undefined behavior,
under either. `GpuSupport::pipeline_robustness` says that
`VK_EXT_pipeline_robustness` is enabled, so a pipeline can ask for it for
itself alone. `ContextConfig::robust_buffer_access` turns it on for every
pipeline on the device, and is for a device without the extension. It is off by
default, and it has a real cost: with it on, the bench's shader-heavy rows ran
21 to 35 percent slower on a Raspberry Pi 4's V3D, and about 3 percent slower
on the VisionFive 2's PowerVR. `cargo xtask bench --robust-buffer-access`
measures this on any device.

**Dynamic rendering.** `GpuSupport::dynamic_rendering` says a pass can begin
on image views, with no render pass or framebuffer objects, from core 1.3 or
from `VK_KHR_dynamic_rendering` below it.

**Buffers and textures an application describes.** `vulkan::gpu`, behind the
new `gpu` feature, makes them on the context's own device, so a texture made
there is one the 2D renderer can sample without a copy. Its `PixelFormat`,
`StorageMode` and `TextureType` list what `flutter_gpu`'s do, in the same
order. A `Buffer` is written and read through its mapping. A `Texture` has mip
levels, array layers or a cube's six faces, depth and stencil formats, four
samples, and a transient mode that takes lazily allocated memory where the
device has it. `gpu_write_texture` and `gpu_read_texture` replace and read one
level of one slice. Every range and every combination is checked first, and
a wrong one is an error that names it: nothing reaches the driver on a
caller's arithmetic. `gpu_format_support` says what the device can do with a
format. The feature is off by default while the API is new; pipelines and
passes come next.

**Programs, passes and draws.** The same module now draws. A `Shader` is made
from SPIR-V, checked first for a header, instructions that stay inside the
module and the entry point asked for. A `Program` is a vertex and fragment
pair with what they read, as `flutter_gpu`'s `RenderPipeline` is. A pass takes
color attachments, each a level and a slice of a texture with a load and a
store action and an optional resolve from four samples, and depth and stencil.
A `Draw` is whole: its program, its `DrawState` (primitive, polygon mode,
culling, winding, blending per attachment, depth and stencil), its buffers,
uniform ranges and textures, its viewport, scissor and counts. A pipeline is
built for each state a program is drawn with and kept, as Impeller builds one
per descriptor, so this works the same on a device with no dynamic state. Its
shaders get robust buffer access for that pipeline alone where the device has
`VK_EXT_pipeline_robustness`.

Every draw is checked before anything is recorded: the vertices and indices it
reads are inside their buffers, each uniform range is aligned and inside its
buffer, each binding the program has is given once, a sampled texture has been
written and is not the pass's own target. A pass whose attachments differ in
size, repeat a texture, load what was never written or store what is
transient is refused. Each refusal names what was wrong, and the recording
goes on.

**Submissions that are not waited for.** `gpu_submit_deferred` gives back a
`Submission` at once; `gpu_wait` asks whether the device has finished it, with
a timeout, and `gpu_retire` releases what it held. `gpu_submit` is the two
together, as before. Each buffer, texture and program remembers every
recording and submission that uses it and is not over, and until the last of
them is:

- one destroyed is kept, and released then. `gpu_kept_count` says how many
  are;
- bytes of a buffer that one of them reads are not written under it: the
  buffer is given new memory holding what it held and the write. Use is
  tracked by byte range, so a buffer filled from front to back as draws are
  recorded, which is how an application keeps a frame's uniforms, is written
  in place every time;
- a texture is not copied to or from while the recording is still being made,
  since the recording has its layout in its commands already; once submitted,
  the queue orders the copy behind it.

One recording is open at a time, so recordings reach the queue in the order
they were made, which the tracking of layouts depends on. A recording that is
given up did nothing: each texture it moved is tracked where it was before,
which `gpu_discard` did not do when it arrived. `gpu_retire` waits ten seconds
and no longer; a submission the device has not finished by then is a timeout
and is taken over by the context, which releases it when the device does
finish. A recording or a submission that is dropped is cleaned up after the
same way, and a context that goes gives the device those ten seconds first.

**Copies.** `gpu_copy_buffer_to_texture`, `gpu_copy_texture_to_buffer` and
`gpu_copy_texture_to_texture` record a copy with a submission's other
commands, outside a pass, as `flutter_gpu`'s `CommandBuffer` does. A
`TextureRegion` names a rectangle of one level of one slice. Each is checked
first: the region inside its level, on block boundaries for a compressed
format, the bytes inside the buffer at an offset that is whole texels, the two
regions of a texture copy the same size and format, and a source that has been
written. A copy into part of a compressed texture is whole blocks: a block cut
short by the level's edge is written with its level and can be copied out on
its own, and copied in on its own it is refused, since V3DV on a Raspberry
Pi 5 leaves such a block zeroed.

The bytes a copy from a texture is to fill are the device's until its
submission is retired: reading them is refused, since they are not yet what
the copy will put there, and so is writing them, or anything else that would
give the buffer new memory and leave the copy filling the old. Once filled
they are visible to whatever reads them next, a later copy or a draw in the
same recording, with the ordering stated for the device.

**A texture write is not waited for.** `gpu_write_texture` waited for the
device, behind everything already on the queue, so a texture rewritten while a
frame was still being drawn held up its caller for that frame. The copy now
goes on the queue and the context finishes with it when the device has; what
is submitted next sees what was written. No more than `MAX_PENDING_WRITES`
wait at once. `gpu_read_texture` still waits, since the bytes are what was
asked for, and now for no more than ten seconds. `gpu_settle` waits, up to a
timeout, for everything the context is waiting on itself, for a caller that
wants what it destroyed gone at a point of its choosing.

**The HDR ASTC formats are unsupported below 1.3.** `gpu_format_support`
asked every device about all thirty formats. The two HDR ASTC ones exist below
1.3 only with an extension that is not enabled: asking was invalid on a 1.2
driver, and Adreno 640 at 1.1 answered that it samples them, so a texture was
made in a format the device was never set up for. A device running below 1.3
is no longer asked and they are unsupported there; one at 1.3, where they are
core, answers for them as before.

**A pass states what it waits for and what waits for it.** On a device without
dynamic rendering a pass is a render pass object, and it moves each attachment
to its resting layout as it ends. Its dependencies were left to the defaults,
which order that move before nothing: a draw in the next pass that sampled
what this one drew read an image whose transition it had not been told to wait
for. The validation layer of 2023 on an RK3566 reported it; the layers of 2025
and 2026 on six other devices do not. Both ends of the pass are now stated,
against a texture being sampled, copied or attached again.

**A load one driver gets wrong is refused.** Mesa's `pvr`, on a BeaglePlay,
begins a pass that loads an attachment's contents with the contents of its
texture's base level and first slice, whichever level, cube face or array
layer is attached. `GpuSupport::subresource_load` is false on that driver,
and a pass that would load anything but the base is refused there. Clearing
and drawing into any level or slice are right on it, and unaffected.

### The highest Vulkan version, with a path for each

**A context runs at the highest version it can.** The instance used to ask for
1.1, so a 1.3 driver ran as a 1.1 one. It now asks for the highest that the
loader and this build allow (1.3, which is as far as `ash` 0.38 goes), and
each device runs at the lower of that and its own version, which
`VulkanContext::api_version` reports as an `ApiVersion`. A feature 1.3 made
core comes from core there and from its extension below 1.3. `GpuSupport` says
what can be used, not where it came from.

**A cap, so each version's path is tested on one machine.**
`ContextConfig::max_api_version` runs a context at no more than the version
given. lavapipe or a 1.3 GPU capped at 1.0, 1.1 or 1.2 takes the paths a
driver of that version takes, and a device test walks every cap on both.

**A Vulkan 1.0 device gets the 1.0 set.** PanVK on a Mali-G52 is one. It was
made with extensions that each need 1.1 and probed with 1.1 queries, and the
validation layer refused it. It is now made with only the swapchain extension
and reports every capability those extensions back as false. Its UUID reads as
all zeros and its render node as none, and `DevicePreference::Uuid` matches
no device by all zeros.

**The loader and its drivers stay loaded.** A context loaded the Vulkan
loader and unloaded it when dropped, and the loader unloads each driver when
no instance exists. On a Jetson Orin, whose loader also loads the driver again
on every scan, NVIDIA's driver took static thread-local space each time that
glibc never returns, and after a few dozen contexts in one process every new
one was refused as `ERROR_INCOMPATIBLE_DRIVER`. The loader is now loaded once
for the process, with one instance that enables nothing held open so the
drivers stay loaded with it. A process that makes one context is unchanged.

## 0.5.0 — 2026-11-30

One merge past 0.4.7. #314 lets a drawn surface be sampled as an image without
a copy, which fl-engine's `Picture.toImageSync` and `Scene.toImageSync` are
drawn with, and adds the two 32-bit float formats Flutter's
`Picture.toImageSync` can ask for, with what each device can do with them. It
adds variants to `PixelFormat` and `Capability` and fields to `Capabilities`,
which breaks an exhaustive `match` or a struct literal, so the version is 0.5.0
rather than 0.4.8. Nothing is removed or changes meaning.

### Snapshots and data textures

**A drawn surface is an image, without a copy.** `Surface::into_image` hands
the surface's texture over as an `Image` a later draw samples, which is what a
snapshot is: a picture drawn once and drawn again many times. Every surface is
made able to be sampled, so nothing refuses it, and the device keeps what it
draws in order on both backends. `Context::read_image` reads an image back, as
`Context::read` reads a surface. fl-engine's `Picture.toImageSync` and
`Scene.toImageSync` are drawn this way; without it a snapshot was a readback
and an upload, a wait for the device and the pixels across the bus twice.

**`PixelFormat::Rgba32Float` and `PixelFormat::R32Float`.** Flutter's
`Picture.toImageSync` takes `TargetPixelFormat.rgbaFloat32` and `rFloat32`, and
Impeller renders into those formats: data rather than color, values outside
zero to one and full single precision, for a shader to read back as numbers.
Each device says what it can do with them in `Capabilities::rgba32_float` and
`r32_float`: render, blend, filter. A target it cannot blend is written rather
than blended; an image it cannot filter is read at the nearest texel; a target
it cannot draw into, and a mip chain, are refused by name. `Capability` gains
`Float32RenderTargets`, `Float32Blend` and `Float32Filter`, so a test withholds
each on a device that has it.

## 0.4.7 — 2026-11-30

Two merges past 0.4.6. #311 lets a runtime effect take the 1,552 floats
Flutter allows a fragment program, from a block of its own, which three
shaders written for Flutter apps needed and fl-engine could not draw; and
#310 carries the upstream notices of the code ported from Impeller and Skia,
and packages the license with every crate. Nothing is removed: an effect
declared as before reads what it did, so a patch release.

### Runtime effects

**An effect may take 1,552 floats, Flutter's limit, from a block of its
own.** `RUNTIME_FLOATS` was 52, the material block less the mapping the
vertex stage reads, and three of 205 shaders written for Flutter apps take
68 or 72. An effect's floats now also travel in the effect block, group 1,
binding 1 of the material set, packed at each effect's own length after the
draws' materials and bound with a range of `EFFECT_BYTES` (6,208). A draw
that is not an effect uploads nothing more. The first 52 floats stay in the
material block, so an effect declared at binding 0 reads what it did: nothing
is removed. On GLES the block is the one named `Effect_block_<N>Fragment`.
`Batch::effect_block` is what both backends pack from.

### Licensing

**Every published crate carries the license, and ported code its upstream
notice.** A packaged crate held its README and its sources and no LICENSE,
though BSD-3-Clause's first condition is that a copy of the source keeps it;
each crate now packages the root LICENSE. The shadow tessellator, the
rounded superellipse, the canvas's blurred rounded rectangle and shadow
color, and `solid.wgsl`'s dither matrix are ported from Impeller and Skia,
and each now says so with the upstream notice; `LICENSE-THIRD-PARTY`
reproduces the Flutter Engine's and Skia's licenses and lists the files
under each, and the three crates holding such code package it. `gbm.rs` no
longer declares a license of its own.

## 0.4.6 — 2026-11-29

Two merges past 0.4.5, both found against Impeller through fl-engine's
`ImageFilter.shader` and `ImageFilter.matrix` goldens, and both change
what a caller sees: #306 narrows a layer to exactly the pixels its content
touches, and #307 hands a clipped backdrop's filter the whole parent where
upstream does. Nothing is removed, so a patch release.

### Layers

**A layer narrowed to its content is that content's size.** The bound is
read back from the draws' clip-space vertices, and the round trip lands a
few ulps off the pixel edge a vertex was placed on: under a scale of two in
a frame 1600 wide, a rectangle from 10 came back from 19.99998, and rounding
out from there took a whole column the draw never touched. An image filter
over the layer was handed an input a pixel wider than upstream's, its edge
texels transparent. A coordinate within 1/256 of a pixel edge is now taken
as on it; no sample lies between.

### Backdrops

**A program filtering a backdrop reads the whole parent.** A backdrop's
capture is cropped to the layer's region before it is filtered, which a
blur or a morphology does not notice. A caller's program does: it is told
its input's size, and upstream's `Canvas::SaveLayer` hands it the whole
flipped parent, so the clip is a window onto a picture of the parent.
Cropped, the same program drew a different picture in every clip. A filter
holding a program, alone or anywhere in a composition, now runs over the
whole capture, as a shared backdrop's filter already did.

**A matrix moving a clipped backdrop fills it from outside the clip.** The
matrix moves the image, so the region fills from wherever the matrix brings
it, and upstream reads the whole parent for it too. Cropped, what came from
outside the clip was transparent and the ground showed through unmoved.

## 0.4.5 — 2026-11-29

Seven merges past 0.4.4. Two change what a caller sees: #301, a layer's
hidden draws culled in the space their geometry is in, and #302, the
GLES backend reporting the dma-buf support it has, which is none. #303
adds a `gbm` feature to the facade. The rest is documentation and an
example. Nothing is removed, so a patch release.

### Layers

**A narrowed layer no longer loses pixels to the cull.** A layer that
narrows to its content is drawn through a viewport into a smaller
target, and its draws' hidden parts were culled after the narrowing,
against the narrowed extent, so what an opaque draw covers was measured
in a space its geometry was not in and the cull took away pixels nothing
covered. fl-engine found it as a rectangle missing from stripes under an
opaque circle, in an `Opacity` layer and an `ImageFiltered` one alike.
The cull now runs first, and the narrowing moves the scissors it wrote.

### GLES

**`Capabilities::dma_buf` is all false on GLES.** The three flags
followed the EGL extensions, and the backend implements none of the
operations they promise, so a caller that believed them found out late:
`DrmScanoutTarget::with_gbm` allocated a ring and failed at the first
import, and `new` failed negotiating against an empty format list with
an error that said nothing about GLES. Both now refuse at the check.
`supports_scanout` is false for GLES, which is the truth.

### Features

**`emblema` has a `gbm` feature.** It forwards to
`emblema-present-drm/gbm` and implies `drm`, so a caller of the facade
reaches `DrmScanoutTarget::with_gbm` without depending on the DRM crate
directly. Off by default, because `drmkit-gbm` needs Rust 1.94.1 and
the workspace's floor is 1.85. Vulkan only: a GBM buffer reaches the
renderer by import.

### Documentation

**docs.rs labels each item with the feature it needs**, on `emblema`
and `emblema-present-drm`, and the DRM crate's page now builds with
`gbm` on, so the `gbm` module and `with_gbm` appear there at all.
`docs/architecture.md` describes GBM as it has been since 0.3.0. The
README gains an animated showcase, a quick start and a feature table;
`crates/emblema/examples/showcase.rs` renders it. How to build, check
and release moved to `CONTRIBUTING.md`.

## 0.4.4 — 2026-11-28

One merge past 0.4.3: #294, a runtime effect handed its own position.
Two changes break a caller who builds `Material::Runtime` directly or
packs more than 52 floats; nothing published depends on either, so it is
a patch release.

### Runtime effects

**A runtime effect is handed its position in the draw's own space.** The
shared vertex stage writes a fourth varying, `local` at location 3: where
the fragment is in the space the draw's geometry was placed from, before
the transform. That is what Flutter's `FlutterFragCoord()` returns, so a
Flutter shader can run as an effect, which fl-engine's `FragmentProgram`
needs. It is exact under perspective. A filter pass is handed the pass's
own pixels, from its top-left corner.

**`RUNTIME_FLOATS` is 52, and `Material::Runtime` has a `to_local`
field.** The varying is computed from the inverse of the draw's
placement, which takes the block's last twelve floats,
`layout::RUNTIME_TO_LOCAL`; the canvas fills it. A caller building
`Material::Runtime` directly supplies the mapping, and one packing more
than 52 floats has the rest dropped.

**An effect's floats are its own.** Until now every draw had its filter
code, tint blend, dither and opacity written over the block's last four
floats after the material packed them, and a mesh a flag over float 20,
effects included: an effect never had all 64. An effect's block is now
exactly what its material packed.

## 0.4.3 — 2026-11-25

Two merges past 0.4.2: #290, the test kit's catalog drawn with the
advanced blends in the shader where the device's blend unit has none,
and #291, an image over another producer's dma-buf. Additive API, so a
patch release.

### Images

**`Context::import_image` samples a dma-buf.** It takes an
`ExternalImageDesc` -- the planes, the DRM fourcc and the modifier --
that a camera, a decoder or a renderer on a device of its own made, and
gives an image drawn as one written from host memory is. fl-engine's
`Texture` widget is the first user. `VulkanContext::import_texture`
imported only a render target, which a shader cannot read;
`import_sampled_texture` asks the device whether it samples that format
at that layout first, and the image's first transition keeps the
producer's pixels. A producer's later frames into the same buffer are
read through the same image, with no ownership transfer from the foreign
queue: right for linear and uncompressed layouts.
`HalContext::import_sampled_texture` is new, unsupported on GLES for
now, and emblema re-exports `DmaBufPlane`, `ExternalImageDesc`, `Fourcc`
and `Modifier`.

### Tests

**The catalog's advanced blends are drawn in the shader where the
device cannot.** Since 0.4.2 no Vulkan device here had the modes in its
blend unit, and 41 catalog scenes were skipped. `render_scene` now
records for the device it renders on (`record_scene_for`), an advanced
blend counts as one more store in a scene's tolerance, and the equation
check asks every backend for all 29 modes.

## 0.4.2 — 2026-11-22

One merge past 0.4.1, #287, found by fl-engine's blend-mode golden on
lavapipe.

### Blending

**lavapipe's advanced blend ops are left unused.** On lavapipe (Mesa
26.2.7), a pipeline whose blend op is an advanced mode gives every fragment
the provoking vertex's inputs rather than interpolating them. A solid fill
reads none and came out right, so the equation checks passed; a shape, a
gradient or an image reads its position from one, and a circle under
`multiply` covered nothing. `Capabilities::advanced_blend` is now false on
Mesa's CPU device, and a canvas made `with_advanced_blends_in_shader`
blends the modes in the shader there, as on every board. A new test draws a
circle and a gradient under each advanced mode through the blend unit and
through the shader on each device that has the modes, and asks they agree.

What lavapipe no longer covers in this suite: the advanced modes'
equations on Vulkan (GLES still checks all 29) and the 41 advanced catalog
scenes on Vulkan, which are recorded without in-shader blending.

## 0.4.1 — 2026-11-22

One merge past 0.4.0, #284, found preparing fl-engine's pipelines for the
Raspberry Pi 4.

### Pipelines

**A variant that reads its destination is prepared with the blend its draws
use.** A draw that blends an advanced mode in the shader asks the blend unit
for `Src`, so its pipeline is keyed by `Src`. Vulkan's `prepare_variant` built
every variant's source-over pipelines, so one with `reads_destination` built
four pipelines no draw used, and the first advanced draw on a device without
advanced blending still built its own: on a Pi 4 with Mesa's shader cache
empty, about 630 ms in a frame. They are now the `Src` ones. GLES sets
blending as state and links the same program either way, so it is unchanged.

## 0.4.0 — 2026-11-21

Two merges past 0.3.9, both found running fl-engine's Wonderous on a
Raspberry Pi 4's touch panel: the GBM scanout path's buffers fit what the
renderer reads past them, and the advanced blend modes are blended in the
shader on a device whose blend unit has none of them. The second adds public
fields to three structs whose fields were all public, which breaks a caller
building one by its literal, so the version is 0.4.0 rather than 0.3.10.

### Scanout

**A GBM buffer is imported one row taller where the renderer needs it.** On
a split render/display device the display's card allocates the ring through
GBM and the renderer imports it. v3dv asks 64 bytes past an image's last row
for its texture unit's readahead whenever the image may be copied from, and
refuses a dma-buf smaller than that. The Pi 4's 800x480 DSI panel is a whole
number of pages, so GBM's buffers were exactly the rows and the ring could
not be built. Where the renderer refuses a linear buffer, it is allocated
again one row taller and imported at the mode's extent; the display is given
the mode's height, so the row is never scanned out. A tiled buffer, whose
layout may depend on its height, is refused as before, and a device whose
first import succeeds allocates nothing more.

### Blend modes

**The advanced modes are blended in the shader where the device cannot.**
None of Mesa's V3D, Panfrost or PowerVR Vulkan drivers offers
`VK_EXT_blend_operation_advanced`, so on those devices a draw or a layer
composite under `multiply` through `luminosity` was refused. A canvas made
`with_advanced_blends_in_shader(true)` cuts its pass before such a draw, as a
backdrop does, and the draw reads the cut back as its destination: the
shader loads the texel under the fragment and evaluates the mode by the same
function a mesh's tint blend uses, and the blend unit replaces what the draw
covers with the result. Held to the specification's equations within the
blend unit's own one unit, on Vulkan and GLES, for a draw and for a group.
One full-target redraw per such draw is the cost, so it is off unless asked
for; a device with the extension does better without it, and a canvas not
asked refuses the modes there as before.

### API

Added: `Canvas::with_advanced_blends_in_shader`; `BatchDraw::destination`,
`BatchDraw::texture_slots` and `BatchDraw::unit_blend`;
`Batch::read_destination_from`, `Batch::destination_fresh` and
`Batch::forget_destination`. **Breaking**: the new public fields
`BatchDraw::destination`, `ShaderVariant::reads_destination` and
`SolidVariant::destination`, for code that builds one of those by its
literal. `SolidVariant::COUNT` is 40, from 20, and `SolidVariant::overrides`
returns seven pairs, with `DST_READ` the seventh.

## 0.3.9 — 2026-11-20

Two merges past 0.3.8, both found by fl-engine's dart:ui filters against the
stock engine's goldens: a paint's color filter applied before coverage, and a
bounded backdrop that filters what is behind it.

### Color filters

**A color filter colors the shape, not the quad it is drawn on.** The
analytic shapes (circle, oval, rounded rectangle), the rounded-rectangle
blur, the shadow mesh and glyphs folded their coverage into the color before
the paint's filter saw it. A filter that does not keep transparent black so
-- a translucent tint blended `SrcOver`, `multiply`, `screen`, an advanced
mode, a matrix with an offset -- colored every fragment of the shape's quad:
a tinted square around each circle. The filter now acts on the paint's color
and coverage is applied after it, as `dart:ui` states and upstream's
distance-field shapes do. Without a filter the product is the same one.

### Backdrops

**A bounded backdrop filters what is behind it.** A backdrop layer without an
id filters into a target the size of its region, and each filter pass maps a
full-target quad onto all of what it reads, so the region held the whole
capture shrunk into it: every frosted panel a miniature of the frame. The
region's rectangle is cropped out of the capture first, in a pass of the
region's size, and the filter runs over that. One pass more per such
backdrop. The two corpus goldens of a bounded backdrop had recorded the
shrunk picture and are regenerated.

No API changes.

## 0.3.8 — 2026-11-20

One merge past 0.3.7: frames in flight share their pass's multisample and
stencil buffers.

### What a frame loop holds

**One pair of pass buffers, however many frames are in flight.** A deferred
submission took the multisample color buffer and the stencil buffer it
rendered through out of what the context keeps, and gave them back when its
fence retired, so each frame in flight had its own. Every pass clears both at
its start and discards them at its end, and nothing in one is read by another.
A frame loop three deep held three of each: at 3840x2160 and four samples,
127 MiB apiece, 760 MiB where 254 does, and on a Pi 5 each one more was a
memory block made in the frame that first needed it, 80 ms.

The context now keeps one of each by extent, format and sample count, shared
by every submission using it, and frees one only when none is.
`release_pass_buffers` frees the idle ones at once and those in use when their
fences retire. The render pass's dependency from outside the pass makes the
attachment writes of every pass before it available, where it only waited for
them: a shared buffer's clear is a write after the last pass's write.

On a Pi 5 (V3D) with fl-engine, the GPU memory a Flutter app holds: at
1280x1440, 64 MiB with no layers where it was 122, and 92 after a hover and two
taps where it was 148; at 3840x2160, 278 and 626 where they were 626 and 1138.

No API changes. `pass_buffers_kept` counts the buffers in use as well as the
idle ones.

## 0.3.7 — 2026-11-20

One merge past 0.3.6: what a context has allocated, and the most it has at
once.

### What a context holds

**How large the blocks needed to be can be known.** 0.3.5 let an embedder say
how large the memory blocks are, and nothing said how large they needed to be:
`memory_reserved` is the blocks themselves. A context now counts what it
allocates from them, by the two kinds the blocks have, and keeps the most of
each it has held at once. An embedder that keeps that figure from one run can
size the next by it. On a Pi 5 at 1280x1440, a Flutter app with no layers
allocated 86 MiB at the most and one after a hover 114, where the blocks given
had been 128.

Every allocation and release goes through the context's own two functions,
which add and subtract; asking the allocator for a report walks every block,
too much to do in a frame. Memory an image is imported or exported with is not
from a block and is not counted.

### New

**`VulkanContext::memory_used`** and **`VulkanContext::memory_peak`**, each a
**`MemoryUse`** of `device` and `host` bytes, and **`Context::memory_peak`**,
`None` on GLES.

## 0.3.6 — 2026-11-19

One merge past 0.3.5, and a fix to what 0.3.5 added.

### What a context holds

**A texture is placed in a device block on a device with one kind of memory.**
`MemoryBlocks` says a texture goes in a block of `device` and what the host
writes through in one of `host`. The allocator sizes a block by its memory
type, the host's size for a type the host can map, and a device whose every
type is mapped, V3D's single one or lavapipe's, has no other: its textures came
from host blocks. With a small `host`, which 0.3.5 made it possible to ask for,
a texture larger than it had an allocation of its own, made in the frame that
first drew with it.

On a Pi 5, a Flutter counter given 128 and 8 MiB drew its first frame in 9.6 ms
where 0.3.4 took 0.9. Where no memory type is the device's alone, the larger of
the two sizes is now the size of every block: the first draw is 0.9 ms again,
and the longest draw of a hover and two taps 0.9 ms where it was 18.7, and 20.5
with the default sizes, the layers a hover makes no longer needing a block of
their own. A device with a type of its own is as it was, and so is a caller
that gives no sizes.

## 0.3.5 — 2026-11-19

One merge past 0.3.4: the blocks a context takes device memory in.

### What a context holds

**The allocator's block sizes are the ones it is given.** A Vulkan context
takes memory from the driver a block at a time, 256 MiB for textures and
64 MiB for what the host writes through. gpu-allocator 0.27.0 dropped any
other size it was handed and kept its defaults, so there was nothing to set.
It is 0.28 now, with its Vulkan feature alone, and keeps them.

That matters where a driver backs a block with pages when it is made. On a
VisionFive 2 `vkAllocateMemory` costs about 0.45 ms a megabyte: a display's
first texture took 100 ms and its first write 38, and a Flutter counter using
57 MiB held 320. With blocks of 64 and 8 MiB the same start-up takes 14 ms and
holds 75 MiB, and no frame of a hover and two taps is longer. With 32 MiB or
less a second block is made during a frame, which then took 24 to 42 ms.

The default is unchanged, 256 and 64 MiB: a caller that does not ask gets what
it had.

### New

**`MemoryBlocks`**, the two sizes in bytes, and **`Context::with_memory`** and
**`VulkanContext::with_memory`**, which make a context with them. Each size is
held between 4 MiB and 256 MiB and rounded up to 4 MiB. Blocks are fixed and do
not grow; something larger than a block has one of its own. GLES takes the
type and ignores it, its driver placing memory itself.

**`VulkanContext::memory_reserved`** says how much has been taken from the
driver, which is more than what textures and buffers occupy.

## 0.3.4 — 2026-11-18

One merge past 0.3.3: what preparing ahead of a first frame builds.

### What a first draw costs

**A clip's mask is prepared as a canvas draws it.** `prepare_pipelines` built
the two pipelines a mask is drawn with source-over. A canvas draws a mask with
`Src`, and the blend is part of a pipeline's key, so the two prepared were
never used and a canvas's first clip built its own. They are built with `Src`
now; the count prepared is the same.

**One more variant of the shader can be prepared.** `prepare_pipelines` builds
the core variant alone, which every frame needs. A Flutter counter's first
frame, pointer and click also draw with the shape variant and the image
variant, and where the driver compiles on first use each was a frame that
waited. On a VisionFive 2 with nothing kept, a step that prepared the three
variants for the display's format left that run's longest frame at 11.5 ms; it
was 755 with the core variant prepared alone. A pipeline is built for its
target's format, and that board's driver keeps it by that: what is prepared for
another format is compiled again.

### New

**`Context::prepare_variant`**, and the same on `VulkanContext` and
`GlesContext`, builds the source-over pipelines of one variant of the built-in
shader, at one sample and at the count given, with a stencil and without. Each
variant is a compile of its own, so it goes with a step that prepares once and
keeps what the driver compiled, not with every start. A runtime program's
variant is refused: it is built by the draw that names it.

**`MaterialVariant` and `ShaderVariant`** are exported from `emblema`, to name
one.

## 0.3.3 — 2026-11-18

One merge past 0.3.2: what a pipeline's first build costs where the driver
keeps nothing.

### What a first draw costs

**Pipelines are built through a cache a caller can keep.** A pipeline is
compiled by the driver the first time it is built. Mesa keeps what it compiled
on disk by itself; IMG's driver keeps nothing, and on a VisionFive 2 -- a
PowerVR BXE-4-32 -- each first build is most of a second, in whichever frame
first draws with it, in every run: a button's first highlight arrived after the
pointer had left. Every pipeline is now built through a `VkPipelineCache` the
context makes at its first use, and its contents can be read out and handed
back in a later process. On that board, with one earlier run's bytes loaded,
the longest frame of a pointer moved onto a button and clicked went from
792 ms to 11, and the eight pipelines `prepare_pipelines` builds from 1,577 ms
to 335.

This crate reads and writes no files: where the bytes are kept is the
caller's.

### New

**`VulkanContext::pipeline_cache_data`** gives what the driver has compiled for
the context's pipelines, as the driver's own bytes.

**`VulkanContext::load_pipeline_cache`** takes those bytes back, before the
first pipeline is built for it to matter, and says whether it did. Bytes are
handed to the driver only if they begin with the header of this device and
this driver build and are no longer than **`PIPELINE_CACHE_LIMIT`**; a driver
update makes an older cache one that is refused, and so is the 20 bytes
lavapipe gives for a cache it does not keep.

## 0.3.2 — 2026-11-18

One merge past 0.3.1, and the rest of what a frame costs on a small GPU: the
wait for it.

### What a frame costs

**A submission that is not waited for takes a multisampled or clipped pass.**
`submit_batch_deferred_synchronized` hands a frame to the GPU and returns its
fence, for a display to wait on in the kernel before the flip; it refused a
pass with more than one sample, so a renderer that antialiases by multisampling
could only use the submission that waits. It now takes the pass's multisample
and stencil buffers from the ones the context keeps, holds them on the fence
while the GPU draws, and puts them back when the fence retires. A multisampled
pass must clear, as it must on the waiting path; one that preserves is still
refused.

On a VisionFive 2 at 1280x720 and four samples, with the display taking the
fence on every commit but the one that sets the mode, the thread that submits
went from 8.9 ms a frame to 2.2 for one rectangle and from 9.2 to 2.3 for a
screen of changing text. Retiring the frame before costs about 1.1 ms where
the next buffer is picked up, so the thread has about 6 ms more of a 16.7 ms
frame than it had.

**`DrmScanoutTarget::submit_recording` takes a recording that draws nothing.**
A frame with an empty root pass has nothing to fence; it is executed and waited
for, where it was an error.

### New

**`DrmScanoutTarget::wait_for_rendering`** waits for every frame the ring has
handed to the GPU. A caller that submits without waiting calls it before it
destroys or rewrites a texture a frame in flight may be sampling: a glyph
atlas about to take new glyphs, an image about to be dropped.

## 0.3.1 — 2026-11-17

One merge past 0.3.0, and one thing: what a frame costs on a small GPU.

### What a frame costs

**A pass's multisample and stencil buffers are kept between submissions.** A
multisampled pass renders into a color buffer it resolves out of, and a clipped
one into a stencil buffer, and both were allocated and freed inside every
submission. On a VisionFive 2 -- a PowerVR BXE-4-32 under IMG's Vulkan driver
-- at 1280x720 and four samples that was 3.5 ms of a submission that took
12 ms and whose GPU work took 5.5. A Vulkan context now keeps up to two of
each, by extent, format and sample count, the least recently used freed to make
room. On that board a submission of one rectangle went from 12.0 ms to 8.8, a
screen of changing text from 12.5 to 9.2, and the text screen from missing one
blank in eight at 60 Hz to missing none.

The pass still clears both and stores neither, so nothing carries over in a
buffer that is used again.

### New

**`VulkanContext::release_pass_buffers`** frees what is kept, for a caller that
has stopped drawing or is about to draw at another size: a kept buffer is its
target's size times its sample count, 33 MB for 1920x1080 at four samples.
**`VulkanContext::pass_buffers_kept`** counts them.

## 0.3.0 — 2026-11-17

A hundred and five merges past 0.2.0. Most of them are one of three things:
what a Flutter engine needs of this renderer and did not have, what a first
frame costs on a board, and four boards' worth of drivers that disagreed with
the specification in ways that had to be named before they could be worked
around. The number moves to 0.3 because the first of those changed public types
and changed what several draws produce.

### What a draw produces, where it differed from upstream

Each of these was found porting `dart:ui` onto this renderer, and each
**changes pixels** for a caller that reached the case.

**Blend modes and tile modes are numbered as upstream numbers them.**
`BlendMode` is `#[repr(u8)]` with Impeller's and `dart:ui`'s discriminants,
which moves `Multiply` to 24; `TileMode` is clamp, repeat, mirror, decal, where
`Decal` and `Mirror` were exchanged. Nothing here read either discriminant, so
nothing drew wrongly, but a port converting by position got a neighboring mode
with no error to say so.

**A shadow falls in device pixels.** `draw_shadow` translated by the elevation
in local units, so under a scale of two the shadow landed twice as far down and
under a rotation it fell along the rotated axis. Upstream pre-concatenates the
translation, and now so does this.

**A colored, blurred rounded rectangle is premultiplied.** The analytic route
returned a straight color under a fractional alpha. Black hides that entirely,
which is why the shadow tests had passed.

**A sweep gradient measures its angle from the positive X axis**, in one turn,
so a direction before the start is below zero and the tile mode decides it. It
agreed with upstream only for a sweep starting at zero.

**A tint blends the paint over the per-vertex or per-sprite color**, the order
`dart:ui` states for `drawVertices` and `drawAtlas`. **And an atlas or a mesh
fades after that blend**, not before: `BatchDraw::opacity` carries the paint's
alpha to where upstream applies it.

**A paint's opacity reaches every shader**, as `dart:ui`'s alpha does.

**A blurred convex path is a shadow mesh.** An oval that is not a circle, a
rounded rectangle with unequal corners and any other convex outline were drawn
into a blurred layer in three passes. `emblema_geometry::shadow` builds
upstream's mesh instead.

### New

**A shader takes a local transform.** `Paint::with_shader_transform` places an
image or a gradient by a full matrix, perspective row kept, as `dart:ui`'s
`ImageShader` and `Gradient` do.

**An image tiles each axis by its own mode.** `Shader::Image`,
`Material::Image` and `Material::Mesh` carry `tile: [x, y]`;
`with_tile_modes(x, y)` sets each and `with_tile_mode` still sets both.

**A glyph key carries its subpixel bucket.** `GlyphKey::subpixel` keeps two
offsets of one glyph apart in the atlas. What a bucket means is the caller's.

**A context can be pointed at one GPU.** `DevicePreference::Uuid` and
`DevicePreference::RenderNode` name a device the way a compositor names it, so
a host that shares frames with one renders on the same card.

**`VulkanTexture::assume_layout`** lets a caller that wrote a texture with its
own Vulkan work say which layout it left the image in. It records no barrier.

**A GBM display target and a GBM scanout ring.** `DisplayTarget::Gbm` gets a
GLES display from a render node, for the vendor stacks that have no surfaceless
platform, and `DrmScanoutTarget::with_gbm` presents from buffers GBM allocates,
for a device that cannot allocate its own. `ScanoutOutput::device_fd` is the
seam, defaulted. Behind the `gbm` feature, because drmkit-gbm's toolchain floor
is above this workspace's 1.85.

**`prepare_pipelines`** builds the pipelines a first frame needs before it.

### What a frame costs

**The built-in shader is compiled per variant**, with what a draw cannot reach
taken out: twenty variants of `solid.wgsl` for both backends, picked by
`BatchDraw::shader_variant`. On a Raspberry Pi 5 with an empty shader cache,
`prepare_pipelines` went from 3.6 s to 113 ms, and the frames are faster too:
the bench rows came down 12 to 36 per cent through Vulkan and 34 to 62 through
GLES. An RK3566's first frames went from six to eight seconds to one or two.

**A rounded fill is tessellated once the pass is multisampled**, and keeps the
distance field before that. A filled rectangle is tessellated; a stroked one is
still evaluated.

**An atlas owns its memory from the start**, so its footprint no longer creeps
up as glyphs arrive and reads as a leak in a soak.

### Fixed

**Ten-bit scanout had its red and blue exchanged.** `Rgb10A2Unorm` is Vulkan's
`A2B10G10R10` and was named `XR30` to KMS, where its bits are `XB30`. It scans
out as `XBGR2101010` now, and `XR30` has no render format. Found by reading a
frame back from a Raspberry Pi 5's card.

**A resize against a real display controller works.** `reconfigure` rebuilt the
ring at any extent and the present after it failed with `ENOSPC`.

**Export describes every plane the modifier declares**, not plane zero alone,
so a device's own multi-plane export can be imported again.

**Whether a device exports a sync_file, and which formats it exports as a
dma-buf, is asked of the device** and no longer read off its extension list.
Both were wrong on a Vivante GC7000UL and one on an older llvmpipe.

**A finite width of 3.4e38 no longer becomes an extent of `u32::MAX`.** A layer
whose region widens past what an extent can hold is refused.

**The Vulkan backend runs on a Vivante GC7000UL.** Two defects in that driver
are stepped around without changing a pixel: its shader compiler crashed on a
composite built from a value parameter, and it took `VK_REMAINING_MIP_LEVELS`
for a literal count.

### What the suite checks

A writeback connector is asked what the display controller composited, and the
answer is compared with an offscreen render. A resize storm, a soak of the
scanout ring and of the corpus, an oracle for the ear clipper, an allocation
ceiling on the hostile-input tests, and one lock across the test binaries that
take a card.

### Known, and recorded rather than worked around

Two instabilities in GLES advanced blending on Mesa drivers, reduced as far as
a reproducer in C, and what five vendor stacks do with the export queries, are
in `docs/on-a-board.md` with their measurements.

## 0.2.0 — 2026-10-05

The first release under the `emblema` names. `impeller-rs 0.1.0` and its thirteen
`impeller-*` crates stay on the registry as the record of what shipped on
2026-09-21; this is a hundred and two merges later and the names it publishes
under are new, so the number starts again rather than continuing theirs.

### The rename, and the filters

**The project is `emblema`.** It was `impeller-rs`, a name that read as a port of
upstream Impeller and set the expectation this renderer is measured against
upstream's output. It is not one: it targets devices where upstream's
stencil-then-cover route is not the fastest available, and `docs/non-parity.md`
records where it diverges on purpose. Every crate is `emblema-*`, the facade is
`emblema`, and the three environment variables this workspace owns are
`EMBLEMA_DRM_CARD`, `EMBLEMA_SHADER_SNAPSHOTS` and `EMBLEMA_COST_BASELINE`.

What keeps the upstream name is what upstream names: `emblema-capi` still builds
`libimpeller.so` against `impeller.h`, because the C ABI is upstream's and a
consumer loads it by that name. `ImpellerGetVersion` and `IMPELLER_VERSION` are
part of that ABI and are unchanged.

**A morphology radius is a length in the caller's space, as upstream's is.** It
was device pixels, alone among this renderer's lengths, on the recorded grounds
that upstream had no morphology to be in parity with -- and upstream has `dilate`
and `erode`, whose radius `entity.GetTransform() * effect_transform.Basis()`
scales at the pass. `Layer::scaled_by` now converts it with the sigmas and
`ImageFilter::scaled_by` converts a dilation handed over as a filter, so the two
spellings agree. **This changes what a scaled dilate or erode draws**: under a
scale of two a radius of eight now reaches sixteen device pixels rather than
eight.

The rounding moved with it. A structuring element is a set of sample positions
and there is no half of one, but the positions are device texels and the caller
states a local length, so rounding at construction rounded the wrong quantity --
1.5 at a scale of three became two and then six, naming positions at four and a
half. `Morphology::applied_radius` rounds where the device radius is known, and
is now the one place the value is finalized.

**And the conversion is now per axis, which closes the rest of it.** That radius
was converted by one factor -- `max_scale_of`, the larger of the two transformed
basis lengths -- and the passes walked the target's own axes. Upstream transforms
one direction vector per pass and takes a length from each. `axis_scales_of` now
takes the lengths separately, as upstream's `ExtractScale` does, and
`morphology_passes` walks `BlurBasis`'s directions the way `blur_passes` already
did. **This changes what a dilate or erode draws under an anisotropic scale or a
rotation**: radii of eight and three under `scale(2, 5)` reach sixteen and fifteen
rather than forty and fifteen, and a rotated dilation spreads along the caller's
axes rather than the screen's. Under a shear or perspective the basis does not
decompose and both fall back to the target's axes, which `docs/non-parity.md` 17
records as what remains.

**A blur's deviations scale per axis too, which closes the pair.** They took the
single largest factor, so a layer blurred with deviations of six and two recorded the
same sigmas under `scale(2, 3)` as under `scale(3, 2)` -- two transforms that
transpose each other producing one picture, because one number cannot tell them
apart. Each component now takes the length of its own transformed basis vector, as
upstream's `ExtractScale` does: twelve and six one way, eighteen and four the other.
**This changes what a blurred layer draws under an anisotropic scale.**

**A backdrop blur is converted per axis too, and the field did not have to change.**
`Layer::backdrop_blur` is one `f32` and `with_backdrop_blur` takes one sigma, which is
the right thing for a caller to state: it means a blur round in *their* space. A round
blur under a transform whose axes scale differently is an oval in device space, and the
defect was converting it to a single number of device pixels -- so a frosted panel came
out round at the larger factor on both axes while the same deviations on the layer
stretched. The field now stays in the caller's space and `open_layer` converts it where
it becomes an `ImageFilter::Blur`, which has two components to hold the answer. **This
changes what a backdrop blur draws under an anisotropic scale**: six under `scale(2, 3)`
reaches twelve across and eighteen down rather than eighteen on both. The public API is
unchanged, and `docs/non-parity.md` 20 is closed.

`emblema_present_drm::pacing` counts the vertical blanks a frame loop did not land
on, from the sequence the kernel reports with each completed flip -- which the event
loop previously discarded. `KmsOutput` gains `pacing`, `exact_frame_nanos` and
`framebuffer_count`, all inherent so the published `OutputEvent` keeps its shape, and
the panel example reports the ledger and can be made to miss on demand.

What that measures on a board is now settled at both ring depths. A Pi 5 latches every
vertical blank at sixty a second on both display controllers at `DEPTH=2`, where the
ring cannot hold a finished buffer back to absorb a frame that overran -- so the figure
is a statement about the renderer and not about the ring. Growing the scene separates
the two depths sharply, which is what says the shallower ring was a real constraint
rather than an inert knob. `docs/on-a-board.md` has the tables and the preconditions.

Two fixes came with it. The panel example destroyed a frame's layer targets while the
GPU could still be sampling them, which the validation layer reports as
`VUID-vkDestroyImage-image-01000` and which `submit_recording` exists to prevent. And
a comment in the atomic-commit path called the fence-on-commit path unverified, when
two devices demonstrate it.

**A composed image filter nested deeper than 256 is refused rather than fatal.**
Everything that reads a composition walks it recursively -- `peel`, `covering`,
`is_identity`, `scaled_by` -- as does the pass building after it, so a deep enough
`ImageFilter::Compose` took the process down instead of returning an error: a debug
build serviced two thousand and forty-eight levels and died at three thousand and
seventy-two. The limit is checked iteratively, so the check cannot overflow on the
input it exists to refuse, and it costs the limit rather than the filter's size.
Each level also costs a pass, so the accepted depth is already a recording of two
hundred and sixty passes. Not covered, and documented as such: a composition is a
chain of `Box`es, so building one deep enough overflows the stack when it is
*dropped*, in the caller's own code, before anything here sees it.

**A dash pattern finer than the curve is flattened to no longer hangs.** `walk`
counts intervals rather than distance, and `Dash::is_usable` cannot see how the
intervals compare with the path -- so a period of `f32::MIN_POSITIVE` over a
hundred-unit line asked for around ten to the fortieth dashes. It never got
there: the position the intervals accumulate into stops advancing at about
`2e-31`, where adding one falls below the last bit of an `f32`, and from there the
loop emitted geometry forever without moving. `dash_path` now returns such a path
unchanged, on the same terms as an unusable pattern, and `walk` refuses an
interval that cannot move the position it is added to so that termination does not
depend on the caller's tolerance.

The same loop had a second way not to end, and `is_usable` is why it was missed:
it sums the intervals as the caller gave them, while `Dash::cycle` doubles an
odd-length pattern so it alternates, so the total the walk runs against can be
twice the total that was checked. `[f32::MAX, 118.0, 370.0]` sums to `f32::MAX`
and doubles to infinity; `phase.rem_euclid(inf)` is infinity, and the loop that
normalizes the phase subtracted intervals from it forever. A non-finite period is
now refused, and that loop guards its own progress rather than trusting a check
made against a different sum. Found by generating a `Paint` field by field,
which is also new: nothing generated one before, and three of its fields are
sanitized by a builder and public anyway.

**Every spelling of "filter this" now measures its lengths in the same space.**
A caller's blur sigma is stated in the space they were drawing in, and
`Layer::scaled_by` converted the fields a `Copy` layer carries while nothing
converted the `ImageFilter` handed alongside them. So under a scale of two an
eight-pixel blur came out as sixteen device pixels through `Layer::with_blur`,
`Paint::with_image_filter` and `Layer::backdrop_blur`, and as eight through
`Canvas::save_layer_filtered` and `Canvas::save_layer_backdrop`. The third of
those against the fourth is what makes it a defect rather than two conventions:
both hand an `ImageFilter::Blur` to a layer, and only the one that becomes a
layer on the way was scaled. `ImageFilter::scaled_by` closes it, reaching through
a `Compose` into both halves. A morphology radius is still device pixels in every
spelling, which is non-parity 17 and is now asserted to be the same in both
rather than merely divergent in one.

A corpus scene pins what space a morphology radius is in. `dilate` and `erode`
measure in device pixels here and nothing scales them, where upstream's radius is
a local length the transform scales at the pass -- so a dilated layer under a
scale of two spreads twice as far there. `layer-dilated-under-scale` is the same
cross at half the size under that scale, landing on the pixels the unscaled scene
covers, so the dilation distance is all that can separate the pair, and
`the_dilation_under_a_scale_reaches_twice_as_far` reads the radius out of the
recording. The divergence is recorded as non-parity 17; the test is written to
fail if the convention is flipped rather than to endorse it.

**A morphology radius no longer decides how many passes a recording holds.**
`morphology_passes` emits one pass per `MORPHOLOGY_TAPS` texels of radius and
nothing bounded the radius above, so `Morphology::dilate(1e6, 1e6)` recorded
sixty-two thousand passes and `1e20` exhausted memory -- through the documented
constructor, whose sanitizing rejects only what is negative or not finite. A
`Morphology` built as a struct literal could also carry infinity, which the pass
loop never came back from. `Morphology::applied_radius` clamps to the extent of
the target axis, which cannot change a picture: a window reaching as far as the
target is wide already spans it. Found by a generated `Layer`.

Generated canvas operation sequences and generated `Layer`s in
`emblema`'s hostile-input suite, which is what found the above. Up to forty
calls whose order is hostile -- unbalanced restores, clips under a degenerate
transform, layers left open at `finish` -- and every `Layer` field, built as a
struct literal so a new field breaks the build rather than going quietly
uncovered.

dma-buf negotiation gets generated input on both halves. The `IN_FORMATS` parser
is put through blobs built the way the kernel lays one out and then corrupted --
truncated anywhere, given a version that does not exist, and given a header
claiming arrays the bytes do not hold -- asserting it advertises only formats and
modifiers those bytes carry. `negotiate` is put through generated pairs of
advertised sets, asserting an agreed layout is one both sides listed and that a
refusal means nothing asked for was shared. `proptest` rather than a fuzzer, for
the toolchain reason `docs/architecture.md` already records.

`Capability` and `Withheld` in `emblema-hal`, and a `withheld` field on
`ContextConfig` and `GlesConfig`, so a context can be built lacking a capability
the device has. Test support: the refusal paths and the branches that decide
whether to skip could previously only run on a machine whose device lacked the
thing, and one test said as much about itself. `Validated::without` is the call a
test makes.

Withholding only, which is soundness rather than preference -- a Vulkan device is
created without the advanced-blend features structure when that capability is
false, so granting one would mean pipelines built against a device that never
enabled the feature. `docs/architecture.md` has the rest, including why a
restricted context must not reach the corpus.

Additive, so nothing a caller has written changes. `Capability` is not
`#[non_exhaustive]`: the backends are separate crates and a wildcard arm would let
one honor a new variant while the other ignored it, which means adding a variant
later is a breaking change. That is written down beside the type.

### What a frame costs

**A draw that a later opaque draw covers is no longer drawn.** `Batch` confines
each draw to the pixels nothing above it replaces, by scissor rather than by
reordering — depth was measured first and ruled out, which
`docs/non-parity.md` 21 records along with why. On a Pi 5, three runs a side:
`stacked interface` goes from 16.074 ms to **5.198** under Vulkan and 17.304 to
**6.134** on GLES; `stacked, plus panels` from 13.686 to **4.478** and 14.977 to
**5.195**. Two thirds of the frame, sixty-two frames a second to a hundred and
ninety-three. `full frame, mixed content` is the control and does not move, its
cards being rounded and so not occluders. Nothing about the API changes and no
picture changes; `culling_hidden_pixels_changes_no_pixel` is what says so, and
`Canvas::keep_hidden_draws` turns it off for that comparison.

**A small simple contour is triangulated by ear clipping rather than by a
sweep.** Verified simple first — a quadratic edge-pair test — and sent to `lyon`
when it is not, so fill rules are untouched. The bench's twelve-point concave
recording goes 0.175 ms to 0.118, a third off. The cap is sixteen points, taken
from where proving a contour simple overtakes what the sweep costs on this
project's reference A76 rather than on a workstation, which puts it at twenty
there and thirty on x86-64.

**A rectangle's fill is tessellated rather than evaluated from a distance
field.** Upstream's `FillRectGeometry` emits a four-vertex strip for the same
reason, and the measurement is the one that decided it: multisampling a rect
fill costs 1.23x on V3D and 2.62x on PowerVR, not the four an analytic route was
avoiding. Strokes stay analytic.

**An axis-aligned gradient on a rectangle is interpolated across vertices.**
Upstream tries the same path before its uniform walk. One quad per pair of stops
carries the stop colors and the rasterizer interpolates, so no fragment
evaluates a gradient and a five-stop wash bakes no 256-texel ramp. It applies
where the endpoints are the rectangle's own edges, the stops share one alpha, and
the tile mode is `Clamp` — the last two because the two routes genuinely differ
otherwise, by 58 and 56 of 255 respectively, both measured. Elsewhere the
fragment walk runs as before.

### Fixed

**A translucent vertex-colored mesh was treated as an occluder, and the picture
was wrong by 128 of 255.** `draw_vertices` builds an opaque `Material::Solid`
under `Modulate` with per-vertex colors that multiply it, which the occluder
predicate admitted on the reasoning that a solid fill carries no per-vertex
color. An indexed quad of translucent vertices culled the draw beneath it. The
predicate reads the vertex colors now and refuses any that is not white.

**Dithering is a property of the material rather than of the shader's reading of
it.** It was decided in the fragment stage by testing the material kind against
the four gradient kinds, which made the route and not the intent the thing being
asked — and a second route to a gradient under another kind stopped dithering
without saying so. No picture changes.

### What the suite checks

The corpus is pinned as images now (`tests/golden/`), which is the first
comparison here against something other than another render of this renderer.
Generated scenes are executed on a device rather than stopping at the recording,
and four comparisons that were written by hand for one change each are
properties over generated input: that culling changes no pixel, that the two
gradient routes agree, that the two backends agree, and that a scene renders the
same after other frames have run. Flattening's tolerance is asserted as a bound
for the first time, in device space as well as path space.

### Known, and recorded rather than worked around

`cargo xtask gate --software` is clean again on a machine whose lavapipe reports
advanced blending. Two driver defects are why it needs probes to stay that way:
a group composited under an advanced blend writes nothing on lavapipe, which is
reduced in bare `ash` and filed as mesa/mesa work item 16243, and a multisampled
layer holding a mask-blurred advanced-blend draw renders differently on GLES
depending on what preceded it, which is reproduced and open.
`docs/on-a-board.md` has both. A Vivante GC7000UL segfaults in its own SPIR-V
front end on one of this renderer's fragment shaders, reduced to a 192-word
module with no project code in it.

### Also

`cargo xtask release` prints the order the fourteen crates publish in and what
each step needs, with tests holding the two ways a manifest can make a crate
unpublishable while the workspace still builds.

## 0.1.0 — 2026-09-21

Everything, because this is the first version with an API. So this section holds the
whole project rather than a delta, and `docs/parity.md` and
`docs/playground-parity.md` describe its state far better than a list could — both
are checked by tests, so neither can drift from the code without failing the build.

Fourteen of the workspace's seventeen crates go. `xtask` is this repository's
tooling; `emblema-testkit` exists to test this workspace and its API is shaped by
that; `emblema-capi` produces a shared library that C consumers obtain from a build
rather than from cargo. Each says so in its own manifest, and each is one line from
changing its mind.

This section used to carry a list of what stood between here and a first release
with an API. It had one entry, `drawRSuperellipse` and `clipRSuperellipse`, and
it stayed on the list for a while after both were written -- which is the
duplication the paragraph above rules out. `docs/parity.md` says what is built,
a test checks that it says so truly, and a copy of that claim kept by hand here
is the same claim without the check. So there is no list.

An atlas tint in `Plus` saturates in the shader rather than at the target, and that
is now a recorded deviation rather than an accident. `blend_tint`'s arm for the mode
is `min(src + dst, 1)` while the hardware path reaches it as `One, One`, so the same
mode answers differently depending on whether a draw carries the blend on its paint
or as a per-sprite tint. The clamp was removed to make the two agree and put back
after benching a Pi 5: it costs 2.4 per cent on the Vulkan distance-field row and
1.2 on the GLES full frame, and buys agreement only on a floating-point target,
which nothing here presents. §13 of `docs/non-parity.md` records it with the
measurements.

A hairline drawn through `draw_line` lands on a pixel rather than between two. A
line one pixel wide whose center sits on a pixel boundary covers half of each row
it straddles, so it drew gray and two pixels soft where upstream draws it crisp:
`LineGeometry::GetPositionBuffer` carries the endpoints into device space, drops
the transform and rounds the constant coordinate to a pixel's middle. Gated as
upstream gates it, on a width of exactly zero and a transform that is a
translation and a scale, and narrower in one way -- a paint wanting a layer keeps
the ordinary path, since a mask blur's sigma is stated in user space and this
draws in device space. A two-point path is not snapped, there or here.

A point smaller than a pixel covers one, and a width of zero is a point. Upstream
widens a point field's radius to `max(radius, 0.5 / max_basis)` and refuses only a
negative one, so the smallest point it draws covers a whole pixel; this renderer
drew nothing at zero and drew a sub-pixel point at whatever the sample grid gave
it. Nothing is dimmed to pay for the widening, which is upstream's rule as well
and the opposite of what a thin stroke gets: a point's area already falls away as
the square of its radius.

A stroke width of zero is a hairline. `dart:ui` documents `Paint.strokeWidth` as
defaulting to zero and zero as "a hairline width", and Impeller widens it to the
thinnest line the device can draw at full coverage -- an explicit exception at the
top of `ComputeStrokeAlphaCoverage` rather than something falling out of the
dimming. This renderer read it as no stroke, on the reasoning that a width
animating to nothing should fade out rather than jump back to full at the end. The
default settled it: a Flutter app that strokes without setting a width drew a
hairline there and nothing here, which is not an edge a caller opts into. So the
jump comes with the rule. `Paint::is_visible` answers true for a zero-width
stroke now, and `StrokeStyle` grew `can_draw` beside `is_visible` to keep the two
questions apart -- the tessellator still cannot build a stroke of no width, and a
caller's zero is widened before it gets there.

A color filter that recolors nothing no longer costs a pass. `ImageFilter::Color`
reported itself the identity only when it wrapped `ColorFilter::None`, so a blend
in `Dst` mode -- return the destination untouched -- and an identity color matrix
each routed the draw through an offscreen and resampled it coming back, to arrive
at what they were handed. It asks `ColorFilter::is_identity` now, which knows all
three.

`ColorFilter::blend` no longer answers a `Result`. It never failed: a mode that
is affine in the destination becomes a matrix and every other mode becomes
`ColorFilter::Blend`, evaluated per fragment against the constant. Its own
documentation said the advanced modes were "refused rather than approximated",
which the code has never done, and eighteen call sites carried an `expect` that
could not fire -- several with messages stating the opposite of what the branch
they were on does. A caller drops the `expect`.

A stencil clip survives the pass a backdrop filter cuts. A backdrop cannot
sample the attachment it is writing, so the pass stops there and what follows
begins by drawing it back in -- which restored the color and not the stencil. A
stencil belongs to a pass, so with a clip of a shape a scissor cannot express in
force, every draw after a backdrop filter tested for a depth no pixel in the new
pass held and landed nowhere. The narrowings are made again in the pass that
follows the cut, at the depths they were made at. Fixed alongside it: on GLES a
pass that does not clear its color did not clear its stencil either, so a
rebuilt clip tested against whatever the renderbuffer was allocated with and the
same frame drew differently between runs. Every pass clears its stencil now,
which is what the Vulkan render pass already did.

A backdrop filter may be a matrix. `save_layer_backdrop` refused one, on the
reasoning that a filter is a pass and a pass that moves its image needs a target
sized for where the image went. The first half holds of every other filter and
the second does not follow: a backdrop is seeded rather than composited, and the
target it is seeded into is the layer's own -- fixed before the filter is
consulted, and the same size whatever the matrix says. So the matrix folds into
the mapping that seed already draws through, and costs no pass. Outside the
moved image the seed names no texel and the target shows through, rather than
the edge smeared across the gap. A matrix inside a composition is still refused,
having no seed to fold into, and so is one with no inverse or with a projection.

A layer whose matrix will move its result records over the pre-image of what the
frame can see, not only over the frame. A shape drawn outside the frame and
translated back into view used to be gone before the matrix ran; it arrives now.
It costs no memory: the pass's extent still comes from the content's own bounds,
so a magnifying inverse widens where a draw may land without allocating where no
draw went. A matrix with no inverse, or one carrying the region across the
vanishing line, keeps the old behavior, and a layer given explicit bounds is
unchanged.

A stroked rectangle with square corners is drawn by the distance field rather
than by the tessellator, where before only a round join was. An outline is the
difference of two offset shapes now instead of a band around one: a rectangle
grown by half a width is a rectangle, its corner still square, where the band's
outer edge at a vertex is an arc. `Material::RoundedRect` carries an
`outer_radius`, which the join decides and the shader cannot. A bevel is still
tessellated -- it cuts the corner off, which no offset of this shape does.

Two consequences worth stating. A translucent wide stroke with a miter no longer
covers a pixel twice, which is most of §13 of `docs/non-parity.md`. And every
pixel of the catalog and corpus is unchanged, since every stroke that was
already analytic had a radius, and for a radius the two formulations agree.

A mesh's texture coordinates are read by any shader, not only an image. A
gradient on a textured mesh takes its coordinate from the vertices, which is
what `dart:ui` means by them; the material is built without the geometry's
transform in that case, since the vertices have already applied it, and the
shader runs the same mapping on the coordinate that it runs on a fragment's
position. A caller's program is still refused, with a message saying why: a
program replaces the fragment shader and takes its coordinate from the fragment,
so there is nowhere for a per-vertex one to arrive. A solid paint now accepts
coordinates it cannot show, as upstream does.

A layer given both explicit bounds and an image filter sizes its target for the
filter's spread. It was sized for the layer's own blur and morphology only, so a
blur handed over as the layer's filter stopped dead at a stated bound where the
same blur set on the layer carried ten pixels past it -- two spellings of one
thing giving two pictures. A layer without stated bounds was always right, being
sized by a narrowing that already asks the filter how far it reaches.

`ColorFilter::blend` accepts every mode `ColorFilter.mode` takes, where it
refused the advanced ones. The affine modes still become a `ColorFilter::Matrix`
and cost the shader nothing beyond the multiply it was already doing; the rest
become a new `ColorFilter::Blend { color, mode }`, which the shader evaluates
per fragment against the constant using the same function a mesh's per-vertex
tint goes through. It blends against a constant rather than against the frame,
so unlike the same mode set on the paint it needs no framebuffer fetch and no
extension, and is available wherever the shader compiles.

A blur turns with the transform it was stated under. `dart:ui` states a
deviation per axis in the caller's own space, and the two separable passes now
run along the directions that space's axes point in once the transform has been
applied rather than along the target's -- so a quarter turn transposes the
picture exactly. Upstream reaches the same Gaussian by removing the rotation and
blurring in an un-rotated space, which is not available to a recorded pass with
a device-space target; §15 of `docs/non-parity.md` keeps the difference and what
it costs. A transform with perspective, or a shear, still falls back to the
target's axes.

A mask blur drawn with `BlendMode::Clear` erases by the blur's falloff rather
than clearing the layer's bounding rectangle, where the shape is a rounded
rectangle, a circle or an oval. `Clear` is the one coverage-ignoring mode the
evaluated blur admits, because on a coverage it means `dst * (1 - c)` --
`DstOut` against a white source, exact because `Clear` discards the source color
by definition. Upstream makes the same special case in the same one place. The
other six such modes, and `Clear` over a shape with no evaluated blur, still
take the layer route and still clear their bounds: §15 of
`docs/non-parity.md`.

`ImageFilter::Blur` carries `sigma_x` and `sigma_y` where it carried one
`sigma`, because `dart:ui`'s `ImageFilter.blur` takes both and upstream passes
both through. `ImageFilter::blur(sigma)` is the isotropic case and is what every
existing call site became; `ImageFilter::blur_xy` states the two. `Layer::blur`
is a `Vec2` for the same reason, with `Layer::with_blur` setting both and
`Layer::with_blur_xy` stating them apart. A pass whose deviation is zero is
skipped rather than run as an identity, which is what keeps a blur along one
axis from resampling the other. The passes run along the target's own axes, so
a blur whose deviations differ does not turn with a rotation -- §14 of
`docs/non-parity.md` has the measurement and what fixing it would take.

`Color` stores sRGB-encoded components rather than linear light. `Color::srgb`
keeps what it is given, `Color::linear` encodes on the way in, and `to_array`
hands back what is stored. Anything that decomposed a color and rebuilt it needs
`Color::srgb` on the way back, not `Color::linear` -- rebuilding with the latter
now applies the transfer function a second time. Render targets are plain
unsigned normalized formats for the same reason: an sRGB target would encode
what is already encoded.

`BatchDraw::to_uniform` takes the format it is about to be drawn into. Only the
backend knows that, and it is what decides a gradient's dither; the same
recording drawn into an eight-bit surface and a float one wants different
answers, so it could not have been a property of the recording.

`transform` was on that list too, taking a 2D affine where `dart:ui` takes a 4×4
and so admits perspective, and was described as a deliberate design limit
rather than an omission. That was an assertion with no argument behind it,
unlike the superellipse decision beside it, and it is no longer true either way:
`concat_4x4` takes the same matrix `dart:ui` does.

Two things that a caller writing a runtime effect has to know about, and the
only reason they are not compatibility breaks is that nothing has been
published. An effect declares the paint's uniform block by hand, and `to_local`
grew from one vector to three so that a paint's mapping can carry perspective --
so `params` and everything after it moved. And an effect's program is linked
from this renderer's own vertex stage, whose varying at location zero is now a
three-component homogeneous clip position rather than a two-component one; an
effect reading it divides by the third component to get where it used to be.

Color states which primaries it is against. `Color` carries a `ColorSpace` --
sRGB, extended sRGB, or Display P3 -- and converts between them, matching what
`dart:ui` does; `Color::display_p3` states one exactly, which for a saturated
red means components outside zero to one, because the sRGB primaries describe a
smaller triangle than P3's. Nothing between the paint and the target clamps, so
those components reach a floating-point surface intact, through layers,
gradients and filters.

The GLES backend has the advanced blend modes. It reports
`GL_KHR_blend_equation_advanced` as the capability now rather than refusing the
fifteen modes outright, so the same picture reaches both backends -- 29 of 29
modes are checked against the compositing equations on GLES where 14 were.
Nothing about the API changed; a caller that was refused is not.

A blur's sigma is in the space the drawing is in and scales with the transform,
where it used to be in device pixels. `Paint::with_mask_blur`,
`Layer::with_blur` and `Layer::with_backdrop_blur` all change meaning: the same
number under a scale of three is now three times the blur, which is what
`dart:ui` states and what upstream does. `draw_shadow` divides by the scale to
cancel it, so a shadow's softness is unchanged -- also upstream's arrangement.

`drawPoints` in `PointMode::Points` records one draw where it recorded one per
point. The dots carry their centers on the vertices rather than in the paint, so
they share a material; the edge is unchanged, to the byte. A paint that is not a
single solid color, or one carrying a mask blur or an image filter, keeps the
per-point route.

`drawImageNine` records one draw where it recorded nine. The patches carry
their texture coordinates on the vertices rather than each carrying a source
rectangle of its own, with a half-texel inset standing in for the clamping a
per-draw source rectangle used to give. The picture is unchanged, to the byte.

A rounded superellipse costs a quarter of the geometry it did. The
conic-to-quadratic conversion subdivided until the curve's *weight* was near
one, which is a proxy that doubles its output per step; it now stops when the
approximation error itself is small enough, at the same relative tolerance. The
outline moves by a few thousandths at its tangent extremes, which is four
pixels of a hundred-and-twenty-eight-square frame.

A stroke of any width tessellates. `Paint::stroke(color, 1e30)` with a round
join used to overflow the stack inside the tessellation dependency, which no
caller can catch, and a `MAX_STROKE_WIDTH` bound refused such widths rather than
hand them over. That defect is fixed upstream in `lyon_tessellation` 1.0.21,
which the workspace now requires, so the bound is removed and `MAX_STROKE_WIDTH`
is gone from the public API — `dart:ui` states no maximum stroke width and
neither does upstream, and a limit nobody else has needs a reason that outlived
the crash. Widths past about a thousand million lose precision rather than being
refused, which `docs/architecture.md` measures.

A path is bounded before it is tessellated. A coordinate past two to the
twenty-fourth is refused rather than drawn, because past that a float cannot
name a pixel and because a stroke at a larger one grows without bound -- three
verbs at `1e15` used to stroke to thirty-one million vertices. A tolerance that
is not a positive length falls back to the default rather than being passed to
a dependency that asserts on it. `Path::is_within_tessellation_range` and
`MAX_COORDINATE` are new and public.

The workspace denies `unwrap`, `panic!`, `todo!` and `unimplemented!` in
shipping code, and `unsafe_op_in_unsafe_fn` everywhere. Nothing in the public
API changed; a handful of internal `unwrap`s became `expect`s that say what
they are relying on.

A stroked rectangle keeps its join. `draw_rect` and `draw_rrect` at a radius of
zero handed a stroked shape to the fragment-evaluated route, whose stroke band
rounds a vertex whatever the join says, so a rectangular border came out with
rounded corners. They tessellate now unless the caller asked for a round join.

A stroke narrower than a device pixel draws differently. It is widened to one
pixel and dimmed by `clamp(2 * scaled_width, 0, 1)`, which is upstream's
arithmetic with upstream's constants, so a thin line fades with its width
instead of quantizing against the sample grid -- before this a stroke of 0.18
device pixels and one of 0.3 laid down the same ink and one of 0.15 laid down
none. A width of zero still draws nothing, which is the one part of upstream's
rule this renderer does not take and is `docs/parity.md`'s `strokeWidth` row.
`Material::with_opacity` and `StrokeStyle::with_width` are new and public.

A layer says which backdrop it filters. `Layer::with_backdrop_id` is `dart:ui`'s
`backdropId`: layers naming one filter the image captured the first time it was
used rather than each capturing afresh, which is a different picture wherever
they overlap and one capture instead of one per layer. `Layer` gains a public
field for it, so a struct literal naming every field by hand needs the new one;
`Layer::default` and the builders do not change.

Presenting a wide gamut is not built and is not claimed. The swapchain and the
scanout path are untouched, because the devices available for testing are a
software rasterizer and a virtual display controller and a Display P3 surface
cannot be exercised on either.

Two more signature changes, again breaks only because nothing has been
published. `execute_layers` takes the format its intermediates should use, so
that a layer can hold what the frame it composites into holds; `execute` derives
it and none of *its* callers change. And `Context::read` was documented as
returning tightly packed RGBA8 when it has always returned whatever the surface
format packs -- eight bytes per pixel for a floating-point surface, as four
half-floats.

Four defects were found and fixed on the way, none of which needed wide gamut to
be worth fixing. Both sRGB transfer functions compared the signed value against
the knee where the standard means the magnitude, so every negative component
took the near-black linear segment. The GLES backend built a color attachment
for every texture it created regardless of what the caller asked for, which
turns a sampling-only texture into a creation failure for any format that is
filterable and not renderable. Its transfer paths named the channel layout from
the format and the component type from a literal. And a gradient of more than
four stops was tabulated through eight bits, so adding a stop that changed
nothing about a gradient changed the picture by twenty-four levels once a color
filter brought the difference back into view.

## 0.0.0 — 2026-08-22

A placeholder holding the name, containing no API.

Published because `impeller` on crates.io belongs to an unrelated crate that
got there first, so the name this project actually builds under needed
claiming before it went the same way. The version is `0.0.0` so that it sorts
below anything real and `cargo add impeller-rs` will not resolve to it once a
release exists.
