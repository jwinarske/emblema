# Driver workarounds

Some drivers draw wrong, or crash, when asked for something they say they can do.
Where that was measured, emblema does it another way on that driver, or refuses it
with an error. Each such workaround has a name, and an application can turn any of
them on or off.

## Seeing what is on

`cargo xtask report` prints the driver's version and each workaround that a rule, the
application or the environment had a say in. A program can print the same:

```rust
for decision in ctx.workarounds() {
    println!("{decision}");
}
// avoid-advanced-blend on: needed on Mesa's V3D
```

## Changing it

In the application, for a driver that has been fixed or one emblema has not met:

```rust
use emblema::workarounds::{Setting, Workaround, Workarounds};

let ctx = emblema::Context::with_config(emblema::ContextConfig {
    workarounds: Workarounds::default()
        .set(Workaround::AvoidAdvancedBlend, Setting::Off)
        .set(Workaround::RepeatPendingBarriers, Setting::On),
    ..Default::default()
})?;
```

From text, which an application can keep in a configuration file of its own.
emblema reads no file itself:

```rust
let workarounds = Workarounds::parse("avoid-advanced-blend=off,repeat-pending-barriers=on")?;
```

For one run, without building again:

```sh
EMBLEMA_WORKAROUNDS=avoid-advanced-blend=off ./app
```

`on` and `off` hold whatever the driver. `auto`, the default, is what the registry
says. One for the `gpu` module or for dma-bufs is reported in a build without them
too, where it has nothing to change. The application overrides the registry, and the environment overrides the
application. A name that does not exist is an error, not ignored.

## What there is

| name | what it does | backend | on by default for |
|---|---|---|---|
| `avoid-advanced-blend` | does without the driver's advanced blend modes; a canvas made `with_advanced_blends_in_shader` blends them in the shader, and any other is refused them | both | lavapipe; GLES on Mesa's V3D; GLES on Mesa's Panfrost on a Mali-T860 and a Mali-G52; GLES on Mesa's radeonsi |
| `refuse-subresource-loads` | reports that a pass can't keep what is in a level or slice other than the first | Vulkan | Mesa's driver for PowerVR |
| `repeat-pending-barriers` | records a submission's last barrier again in the next | Vulkan, `gpu` module | Mesa's V3DV |
| `refuse-stencil-write-masks` | refuses a stencil write mask that holds bits back | Vulkan, `gpu` module | VeriSilicon's driver on a GC7000UL, up to 6.4.11 |
| `refuse-separate-stencil-write-masks` | refuses two faces with different stencil write masks | Vulkan, `gpu` module | Qualcomm's driver on an Adreno 640, up to 512.649.0 |
| `refuse-vertex-reads-of-targets` | refuses a vertex stage that reads a texture made to be drawn into | Vulkan, `gpu` module | VeriSilicon's driver on a GC7000UL, up to 6.4.11 |
| `sample-destination` | samples what is under an advanced blend done in the shader, rather than fetching it | Vulkan | VeriSilicon's driver on a GC7000UL, up to 6.4.11 |
| `refuse-draws-into-imports` | refuses to draw into an imported dma-buf | Vulkan | VeriSilicon's driver on a GC7000UL, up to 6.4.11 |
| `keep-uniform-arrays` | keeps every array in a runtime program's uniform block in use; refuses a program whose source it can't rewrite, such as one using names that begin `emblema_`; and draws one color with the core shader | GLES | Vivante's drivers |
| `avoid-mixed-blend-factors` | reports that `SrcATop`, `DstATop`, `Xor`, and `Multiply` over an opaque target, are not for the blend unit; a canvas made `with_mixed_blend_factors(false)` blends them in the shader | both | Vulkan on Mesa's PanVK on a Mali-G52 |
| `shade-stencil-masks` | gives the draw of a clip's mask a fragment stage it has no use for | Vulkan | VeriSilicon's drivers, Mesa's KosmicKrisp |
| `split-copies-onto-tiles` | records a copy into a part of a large texture in two where the part is made of whole tiles of the GPU's, and one between compressed textures in parts whose sides are powers of two; refuses a single texel or block for a texture's last corner that begins on a tile, and between compressed textures a part with a block that the edge cuts short | Vulkan | Mesa's V3DV |
| `split-long-submissions` | hands what goes to the GPU together over in several submissions of a few passes each; what the `gpu` module submits stays whole | Vulkan | Mesa's driver for PowerVR |
| `ignore-surface-size-limit` | takes the largest swapchain a window may have from the device and not from what the window system's surface reports, where the surface leaves the size to the swapchain | Vulkan | VeriSilicon's drivers |

`avoid-mixed-blend-factors` needs the application's help, since a canvas does not
know its device. Give it what the device reports:

```rust
let canvas = Canvas::new(extent)
    .with_advanced_blends_in_shader(!ctx.capabilities().advanced_blend)
    .with_mixed_blend_factors(ctx.capabilities().mixed_blend_factors);
```

Three of them keep a driver from going wrong in memory. **With
`refuse-vertex-reads-of-targets`, `keep-uniform-arrays` or `shade-stencil-masks`
off on a driver that needs it, the process can crash.** emblema does as it is told.

`split-long-submissions` covers what emblema's own drawing submits. An application
that draws with the `gpu` module decides for itself how many passes go in one
submission: on a BeaglePlay with Linux 6.18.66 up to 29 were always drawn, and from
33 on some were lost.

Nor does it cover the GLES backend where Mesa runs OpenGL ES over that driver, through
zink, as its 26.3.3 does there. Frames of many passes lose some in the same way, and
`LIBGL_ALWAYS_SOFTWARE=1` draws them right, on the CPU.

With `ignore-surface-size-limit` the validation layer reports
`VUID-VkSwapchainCreateInfoKHR-pNext-07781` for each swapchain larger than the last
one made, in the same window or another, since it goes by what the driver told it.
An application that makes its swapchains itself gets the size from
`emblema_present_vk::swapchain_extent`, `emblema::wsi::swapchain_extent` from the
facade.

With either of the two about stencil write masks off, emblema does not take the
fault for granted, and still measures the device the first time a draw needs the
answer, as it does on one it has no rule for. If the device draws the mask wrong,
the draw is refused.

## Adding a rule

The rules are in `src/workarounds.rs` of each backend, each beside what was
measured. One says how to tell the driver, which workaround it needs, and for which
versions:

- `UpTo` the latest version measured to be wrong, where a test says if a later
  driver has the fault still. A later driver gets the benefit of the doubt.
- `All`, where a later version is as likely to be wrong and the workaround costs
  little next to a wrong picture. Give it a version once one is measured to be
  right.

A new workaround also needs a name in `emblema_hal::workarounds`. Names don't
change once released, since a configuration may hold them.
