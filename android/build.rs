//! Gives `libmain.so` a soname, which bionic requires of every native library
//! from API level 23 and rustc does not give a `cdylib`. The C API's own
//! `build.rs` does the same for `libimpeller.so`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libmain.so");
    }
}
