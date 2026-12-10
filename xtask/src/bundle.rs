//! `bundle-macos`: put a program, the Vulkan loader and KosmicKrisp in an app
//! bundle that runs with no SDK installed (#447).
//!
//! Nothing in emblema changes for this. `ash` opens the loader by its bare name,
//! `libvulkan.dylib`, and dyld looks a bare name up in the executable's rpaths;
//! the loader in turn finds driver manifests in the bundle's
//! `Contents/Resources/vulkan/icd.d`, as it does for the SDK's own `vkcube.app`.
//! So the layout is the whole of it:
//!
//! ```text
//! Name.app/Contents/
//!   Info.plist
//!   MacOS/<program>                 + rpath @executable_path/../Frameworks
//!   Frameworks/libvulkan.1.dylib    the loader
//!   Frameworks/libvulkan.dylib      -> libvulkan.1.dylib, the name ash opens
//!   Frameworks/libvulkan_kosmickrisp.dylib
//!   Resources/vulkan/icd.d/libkosmickrisp_icd.json
//!   Resources/licenses/             the loader's and KosmicKrisp's
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

/// What a bundle is made from.
#[derive(Debug, PartialEq)]
pub struct Options {
    pub program: PathBuf,
    pub out: PathBuf,
    pub identifier: Option<String>,
    /// A signing identity, or `-` for an ad-hoc signature.
    pub sign: String,
    /// The SDK's `macOS` directory; `$VULKAN_SDK` when not given.
    pub sdk: Option<PathBuf>,
}

/// `bundle-macos <program> <Name.app> [--id ID] [--sign IDENTITY] [--sdk DIR]`.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut positional = Vec::new();
    let (mut identifier, mut sign, mut sdk) = (None, "-".to_string(), None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match arg.as_str() {
            "--id" => identifier = Some(value("--id")?),
            "--sign" => sign = value("--sign")?,
            "--sdk" => sdk = Some(PathBuf::from(value("--sdk")?)),
            flag if flag.starts_with("--") => return Err(format!("no such option: {flag}")),
            path => positional.push(PathBuf::from(path)),
        }
    }
    let [program, out] = <[PathBuf; 2]>::try_from(positional)
        .map_err(|_| "give the program and the bundle to make, as <program> <Name.app>")?;
    if out.extension().is_none_or(|e| e != "app") {
        return Err(format!("{} does not end in .app", out.display()));
    }
    Ok(Options {
        program,
        out,
        identifier,
        sign,
        sdk,
    })
}

/// The bundle's `Info.plist`.
pub fn info_plist(executable: &str, identifier: &str, name: &str) -> String {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>{}</string>
  <key>CFBundleIdentifier</key><string>{}</string>
  <key>CFBundleName</key><string>{}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{}</string>
  <key>LSMinimumSystemVersion</key><string>26.0</string>
</dict>
</plist>
"#,
        escape(executable),
        escape(identifier),
        escape(name),
        env!("CARGO_PKG_VERSION"),
    )
}

/// KosmicKrisp's driver manifest, pointing from `Resources/vulkan/icd.d` to the
/// driver in `Frameworks`, at the API version the SDK's own manifest gives.
pub fn icd_manifest(api_version: &str) -> String {
    format!(
        r#"{{
    "ICD": {{
        "api_version": "{api_version}",
        "library_path": "../../../Frameworks/libvulkan_kosmickrisp.dylib"
    }},
    "file_format_version": "1.0.0"
}}
"#
    )
}

/// The `api_version` field of a driver manifest, read without a JSON parser:
/// the SDK's file is three keys deep and this is the one string wanted.
fn manifest_api_version(manifest: &str) -> Option<&str> {
    let after = &manifest[manifest.find("\"api_version\"")? + "\"api_version\"".len()..];
    let open = after.find('"')? + 1;
    let close = open + after[open..].find('"')?;
    Some(&after[open..close])
}

/// The license texts every bundle carries; see `xtask/assets/macos-bundle`.
const LICENSES: [(&str, &str); 2] = [
    (
        "vulkan-loader-LICENSE.txt",
        include_str!("../assets/macos-bundle/vulkan-loader-LICENSE.txt"),
    ),
    (
        "kosmickrisp-LICENSE.txt",
        include_str!("../assets/macos-bundle/kosmickrisp-LICENSE.txt"),
    ),
];

/// Make the bundle. Returns what was made, for the terminal.
pub fn run(options: &Options) -> Result<String, String> {
    if !cfg!(target_os = "macos") {
        return Err("bundle-macos runs on macOS: it uses install_name_tool and codesign".into());
    }
    let sdk = match &options.sdk {
        Some(dir) => dir.clone(),
        None => std::env::var_os("VULKAN_SDK")
            .map(PathBuf::from)
            .ok_or("no SDK: set VULKAN_SDK, as setup-env.sh does, or pass --sdk")?,
    };
    let loader = sdk.join("lib/libvulkan.1.dylib");
    let driver = sdk.join("lib/libvulkan_kosmickrisp.dylib");
    let sdk_manifest = sdk.join("share/vulkan/icd.d/libkosmickrisp_icd.json");
    for needed in [&options.program, &loader, &driver, &sdk_manifest] {
        if !needed.is_file() {
            return Err(format!("{} is missing", needed.display()));
        }
    }
    let manifest_text = read(&sdk_manifest)?;
    let api_version = manifest_api_version(&manifest_text)
        .ok_or_else(|| format!("{} gives no api_version", sdk_manifest.display()))?;

    let executable = options
        .program
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the program's name is not text")?
        .to_string();
    let name = options
        .out
        .file_stem()
        .and_then(|n| n.to_str())
        .ok_or("the bundle's name is not text")?
        .to_string();
    let identifier = options.identifier.clone().unwrap_or_else(|| {
        let tail: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("org.emblema.{}", tail.to_lowercase())
    });

    // Replaced only if it is already a bundle, so a mistyped path cannot remove
    // anything else.
    if options.out.exists() {
        if !options.out.join("Contents/Info.plist").is_file() {
            return Err(format!(
                "{} exists and is not an app bundle; not replacing it",
                options.out.display()
            ));
        }
        std::fs::remove_dir_all(&options.out).map_err(|e| io("removing", &options.out, e))?;
    }
    let contents = options.out.join("Contents");
    let (macos, frameworks) = (contents.join("MacOS"), contents.join("Frameworks"));
    let (icd, licenses) = (
        contents.join("Resources/vulkan/icd.d"),
        contents.join("Resources/licenses"),
    );
    for dir in [&macos, &frameworks, &icd, &licenses] {
        std::fs::create_dir_all(dir).map_err(|e| io("creating", dir, e))?;
    }

    let bundled_program = macos.join(&executable);
    copy(&options.program, &bundled_program)?;
    tool(
        "install_name_tool",
        &[
            "-add_rpath".as_ref(),
            "@executable_path/../Frameworks".as_ref(),
            bundled_program.as_os_str(),
        ],
    )?;
    // The SDK's libvulkan.1.dylib is a link; `copy` follows it to the file.
    copy(&loader, &frameworks.join("libvulkan.1.dylib"))?;
    link("libvulkan.1.dylib", &frameworks.join("libvulkan.dylib"))?;
    copy(&driver, &frameworks.join("libvulkan_kosmickrisp.dylib"))?;
    write(
        &icd.join("libkosmickrisp_icd.json"),
        &icd_manifest(api_version),
    )?;
    write(
        &contents.join("Info.plist"),
        &info_plist(&executable, &identifier, &name),
    )?;
    for (file, text) in LICENSES {
        write(&licenses.join(file), text)?;
    }

    // Ad hoc, the dylibs keep LunarG's signatures and only the app is signed,
    // which is what was run (#447). With an identity, the dylibs are signed
    // with it too, since a hardened runtime's library validation refuses a
    // library from another team; that path is untested here, for want of one.
    if options.sign != "-" {
        for dylib in ["libvulkan.1.dylib", "libvulkan_kosmickrisp.dylib"] {
            let path = frameworks.join(dylib);
            tool(
                "codesign",
                &[
                    "--force".as_ref(),
                    "--sign".as_ref(),
                    options.sign.as_ref(),
                    path.as_os_str(),
                ],
            )?;
        }
    }
    tool(
        "codesign",
        &[
            "--force".as_ref(),
            "--sign".as_ref(),
            options.sign.as_ref(),
            options.out.as_os_str(),
        ],
    )?;
    tool(
        "codesign",
        &[
            "--verify".as_ref(),
            "--strict".as_ref(),
            options.out.as_os_str(),
        ],
    )?;

    Ok(format!(
        "made {}\n  program   {executable}, rpath @executable_path/../Frameworks\n  \
         loader    Frameworks/libvulkan.1.dylib, from {}\n  \
         driver    Frameworks/libvulkan_kosmickrisp.dylib, API {api_version}\n  \
         licenses  Resources/licenses\n  \
         signed    {}, and the signature verifies\n",
        options.out.display(),
        sdk.display(),
        if options.sign == "-" {
            "ad hoc".to_string()
        } else {
            format!("as {}", options.sign)
        },
    ))
}

fn io(what: &str, path: &Path, e: std::io::Error) -> String {
    format!("{what} {}: {e}", path.display())
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| io("reading", path, e))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| io("writing", path, e))
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| io("copying", from, e))
}

/// A relative symbolic link. Only macOS gets this far; the other branch is
/// here because `xtask` is built on Windows too.
#[cfg(unix)]
fn link(target: &str, at: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, at).map_err(|e| io("linking", at, e))
}

#[cfg(not(unix))]
fn link(_: &str, at: &Path) -> Result<(), String> {
    Err(format!("cannot link {} off Unix", at.display()))
}

fn tool(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("running {program}: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{program} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn the_program_and_the_bundle_are_both_needed_and_the_bundle_ends_in_app() {
        assert!(parse(&args(&["showcase"])).is_err());
        assert!(parse(&args(&["showcase", "Showcase"])).is_err());
        let options = parse(&args(&[
            "target/showcase",
            "out/Showcase.app",
            "--sign",
            "Developer ID Application: Someone",
        ]))
        .expect("parses");
        assert_eq!(options.program, PathBuf::from("target/showcase"));
        assert_eq!(options.out, PathBuf::from("out/Showcase.app"));
        assert_eq!(options.sign, "Developer ID Application: Someone");
        assert!(parse(&args(&["a", "b.app", "--sign"])).is_err());
        assert!(parse(&args(&["a", "b.app", "--quiet"])).is_err());
    }

    #[test]
    fn a_signature_is_ad_hoc_unless_an_identity_is_named() {
        let options = parse(&args(&["a", "b.app"])).expect("parses");
        assert_eq!(options.sign, "-");
    }

    #[test]
    fn the_manifest_points_from_resources_to_frameworks() {
        let manifest = icd_manifest("1.4.0");
        assert!(manifest
            .contains(r#""library_path": "../../../Frameworks/libvulkan_kosmickrisp.dylib""#));
        assert_eq!(manifest_api_version(&manifest), Some("1.4.0"));
    }

    #[test]
    fn the_api_version_is_read_from_the_sdks_own_manifest() {
        let sdk = r#"{
    "ICD": {
        "api_version": "1.4.0",
        "library_path": "../../../lib/libvulkan_kosmickrisp.dylib"
    },
    "file_format_version": "1.0.0"
}"#;
        assert_eq!(manifest_api_version(sdk), Some("1.4.0"));
        assert_eq!(manifest_api_version("{}"), None);
    }

    #[test]
    fn the_plist_escapes_what_it_is_given() {
        let plist = info_plist("show<case>", "org.emblema.a&b", "A & B");
        assert!(plist.contains("<string>show&lt;case&gt;</string>"));
        assert!(plist.contains("<string>org.emblema.a&amp;b</string>"));
        assert!(plist.contains("<string>A &amp; B</string>"));
    }

    #[test]
    fn every_bundle_carries_both_licenses() {
        assert!(LICENSES[0].1.contains("Apache License"));
        assert!(LICENSES[1].1.contains("MIT License"));
        assert!(LICENSES[1].1.contains("Copyright (c) LunarG, Inc."));
    }
}
