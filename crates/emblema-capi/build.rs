//! Gives the shared library a `DT_SONAME` on Android.
//!
//! rustc names no soname for a `cdylib`. Bionic's notes for NDK developers
//! say every native library must have one, enforced from API level 23: the
//! linker falls back to the file name when it is missing, and a `DT_NEEDED`
//! entry is meant to match the needed library's soname. The name given is the
//! one the artifact already has, so linking against `libimpeller.so` and
//! `dlopen`ing it name the same library. On the API 34 emulator both builds,
//! with and without one, load from a shell program and answer
//! `ImpellerGetVersion`; the soname is for the rule, not a failure seen.
//!
//! Only Android, deliberately. The Linux library has shipped without a soname
//! since 0.1.0, and giving it one changes what a consumer's link records,
//! which is a decision for that platform and not a side effect of this one.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libimpeller.so");
    }
}
