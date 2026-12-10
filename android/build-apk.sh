#!/usr/bin/env bash
# Build, package and sign the frame app as an APK, with no Gradle.
#
#   android/build-apk.sh [x86_64|arm64-v8a] [out.apk]
#
# x86_64 is what an emulator on an x86-64 host runs; arm64-v8a is a device.
# Needs ANDROID_HOME (or ~/Android/Sdk) with the NDK below, build-tools 35 or
# later (zipalign's -P for 16 KB pages) and the android-34 platform. Signs
# with the SDK's debug keystore, making one if there is none: this is for
# installing with adb, not for publishing.
set -euo pipefail

abi=${1:-x86_64}
here=$(cd "$(dirname "$0")" && pwd)
out=${2:-$here/../target/android-app/emblema-frame-$abi.apk}
sdk=${ANDROID_HOME:-$HOME/Android/Sdk}
ndk_version=${NDK_VERSION:-28.2.13676358}
build_tools=${BUILD_TOOLS:-35.0.0}
platform=${PLATFORM:-android-34}
api=29

case $abi in
  x86_64) triple=x86_64-linux-android ;;
  arm64-v8a) triple=aarch64-linux-android ;;
  *) echo "unknown ABI $abi: x86_64 or arm64-v8a" >&2; exit 2 ;;
esac

bin=$sdk/ndk/$ndk_version/toolchains/llvm/prebuilt/linux-x86_64/bin
tools=$sdk/build-tools/$build_tools
jar=$sdk/platforms/$platform/android.jar
# The NDK's prebuilt host directory is named for Linux: this script is.
for f in "$bin/clang" "$tools/aapt2" "$tools/zipalign" "$tools/apksigner" "$jar"; do
  [ -e "$f" ] || { echo "missing $f" >&2; exit 1; }
done
for tool in zip java keytool; do
  command -v "$tool" > /dev/null || { echo "missing $tool on PATH" >&2; exit 1; }
done

upper=$(echo "${triple//-/_}" | tr a-z A-Z)
export "CARGO_TARGET_${upper}_LINKER=$bin/$triple$api-clang"
export "CC_${triple//-/_}=$bin/$triple$api-clang"
export "AR_${triple//-/_}=$bin/llvm-ar"
# From the repository, so rustup takes the toolchain rust-toolchain.toml
# pins rather than whatever is the default where the script was run.
(cd "$here/.." && cargo build --release --locked --manifest-path android/Cargo.toml \
  --target "$triple" --target-dir target/android-app)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/lib/$abi"
"$bin/llvm-strip" -o "$work/lib/$abi/libmain.so" \
  "$here/../target/android-app/$triple/release/libmain.so"
# What zipalign cannot see: the library's own LOAD segments aligned to the
# 16 KB pages current Android uses, which an older NDK does not do.
for a in $("$bin/llvm-readelf" -lW "$work/lib/$abi/libmain.so" | awk '$1 == "LOAD" { print $NF }'); do
  (( a >= 16384 )) || { echo "libmain.so has a LOAD segment aligned to $a" >&2; exit 1; }
done

"$tools/aapt2" link -o "$work/unaligned.apk" \
  --manifest "$here/apk/AndroidManifest.xml" -I "$jar"
# Stored, not deflated: with extractNativeLibs false the library is mapped
# straight out of the APK, which needs it uncompressed and page-aligned.
(cd "$work" && zip -q -0 -r unaligned.apk lib)
"$tools/zipalign" -f -P 16 4 "$work/unaligned.apk" "$work/aligned.apk"

keystore=$HOME/.android/debug.keystore
if [ ! -f "$keystore" ]; then
  mkdir -p "$(dirname "$keystore")"
  keytool -genkeypair -keystore "$keystore" -storepass android -keypass android \
    -alias androiddebugkey -dname "CN=Android Debug,O=Android,C=US" \
    -keyalg RSA -keysize 2048 -validity 10000
fi
mkdir -p "$(dirname "$out")"
"$tools/apksigner" sign --ks "$keystore" --ks-pass pass:android \
  --key-pass pass:android --out "$out" "$work/aligned.apk"
"$tools/zipalign" -c -P 16 4 "$out"
echo "$out"
