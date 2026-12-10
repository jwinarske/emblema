# What `cargo xtask bundle-macos` copies into an app's licenses

A macOS app that bundles the Vulkan loader and KosmicKrisp redistributes both,
and has to carry their licenses. LunarG's SDK ships no license texts for its
components, only a pointer to its online registry, so these were taken from
upstream on 2026-12-10 (#447):

| file | component | license | from |
|---|---|---|---|
| `vulkan-loader-LICENSE.txt` | the Vulkan loader, `libvulkan.1.dylib` | Apache-2.0 | `LICENSE.txt` of KhronosGroup/Vulkan-Loader at tag `vulkan-sdk-1.4.363.0`, verbatim |
| `kosmickrisp-LICENSE.txt` | KosmicKrisp, `libvulkan_kosmickrisp.dylib` | MIT | the license text of Mesa's `licenses/MIT` at commit `2ec10c03466e`, with the copyright holders named in the 133 source files of `src/kosmickrisp` there, every one that declares a license declaring MIT |

**What this does not cover.** The KosmicKrisp in the SDK was built from
commit `269a955c89`, which is not in upstream Mesa, and the driver library also
holds Mesa code from outside `src/kosmickrisp`: the common Vulkan runtime, the
NIR compiler and utilities. Most of Mesa is MIT, and individual files may carry
other licenses. Before shipping an app, check these against LunarG's licensing
registry for the SDK version in use; this is a starting point, not an audit.

The text files are copied as they are. The usage header of Mesa's `MIT` file,
which carries an SPDX tag, is left out: every source in this repository
declares BSD-3-Clause, and `xtask/tests/licensing.rs` holds it to that.
