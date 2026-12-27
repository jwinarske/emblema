# Android frame

Present a frame to an Android window, through the `emblema` facade alone.

A NativeActivity with no Java: Android loads `libmain.so` and calls
`android_main`, which makes a Vulkan context, builds a swapchain on the
activity's `ANativeWindow`, and draws a still interface sized to fit the
window. In any orientation, and turned while it runs, the frame is upright,
drawn turned to the way the panel lies so that the compositor shows it as it
is (`SwapchainTarget::set_pre_rotation`). Sending the activity to
the background takes the window away; the swapchain and surface go with it
and are made again on the new window, with the same context.

Outside the workspace, with its own lockfile, for the reason
`Cargo.toml` gives.

## Building

Needs a Linux host, the NDK (r28c, 28.2.13676358, by default), build-tools
35 or later and the `android-34` platform under `$ANDROID_HOME`, and the Rust
targets:

```sh
rustup target add x86_64-linux-android aarch64-linux-android
android/build-apk.sh x86_64        # an emulator on an x86-64 host
android/build-apk.sh arm64-v8a     # a device
```

The APK lands in `target/android-app/`. It is signed with the SDK's debug
keystore, for installing with `adb`, not for publishing.

## Running

```sh
adb install -r target/android-app/emblema-frame-x86_64.apk
adb shell am start -n dev.emblema.frame/android.app.NativeActivity
adb logcat -s emblema
adb exec-out screencap -p > frame.png
```

On an emulator, start it with `-gpu host`: Vulkan then reaches the host's
driver through gfxstream. `docs/on-android.md` has what was measured.
