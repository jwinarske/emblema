//! What each crate publishes about its own license, held to the tree.
//!
//! `cargo deny` checks the licenses of everything this workspace depends on
//! and says nothing about the workspace itself. Three things here were wrong
//! for that reason and nobody saw: the crates went to the registry with no
//! license text in them, code ported from Impeller and Skia carried neither
//! project's notice though the README said it did, and one file declared
//! Apache-2.0 inside a crate published as BSD-3-Clause. Each test below is one
//! of those, stated so that it cannot come back unnoticed.

// Reached from a helper rather than from a test body, so clippy's test-code
// exemption does not see it. A failed assumption in a test should stop the
// run; the workspace denies these because a *library* must not.
#![allow(clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The workspace root, which is where every path in this file is relative to.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits inside the workspace")
        .to_path_buf()
}

/// Every crate directory under `crates/`.
fn crate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(repo_root().join("crates"))
        .expect("reading crates/")
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.join("Cargo.toml").is_file())
        .collect();
    dirs.sort();
    assert!(
        dirs.len() > 10,
        "found {} crates under crates/, which is not this workspace",
        dirs.len()
    );
    dirs
}

/// Every text file under `dir`, as `(path, contents)`.
///
/// Symlinks are not followed, so a crate's links to the root's license files
/// are not read as the crate's own sources; files that are not UTF-8 -- the
/// golden images -- are not text and are left out.
fn text_files(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in
            std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
        {
            let entry = entry.expect("a directory entry");
            let kind = entry.file_type().expect("a file type");
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    found.push((path, text));
                }
            }
        }
    }
    found
}

/// Whether `link` is a symlink that lands on `target`.
fn links_to(link: &Path, target: &Path) -> bool {
    link.symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
        && link.canonicalize().ok() == target.canonicalize().ok()
}

/// The upstream notice a ported file carries. The Flutter Engine's is on every
/// port, including those that reached Skia's code through it.
const UPSTREAM_NOTICE: &str = "Copyright 2013 The Flutter Authors. All rights reserved.";

/// The files `LICENSE-THIRD-PARTY` lists as holding ported code.
fn listed_ports() -> BTreeSet<PathBuf> {
    let notices = std::fs::read_to_string(repo_root().join("LICENSE-THIRD-PARTY"))
        .expect("reading LICENSE-THIRD-PARTY");
    notices
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|path| path.starts_with("crates/") && !path.contains(' '))
        .map(|path| repo_root().join(path))
        .collect()
}

#[test]
fn every_crate_packages_the_workspace_license() {
    let root = repo_root().join("LICENSE");
    let missing: Vec<String> = crate_dirs()
        .into_iter()
        .filter(|dir| !links_to(&dir.join("LICENSE"), &root))
        .map(|dir| dir.display().to_string())
        .collect();
    assert!(
        missing.is_empty(),
        "these crates do not link the workspace's LICENSE, so they publish \
         without it: {missing:?}\nFrom each: ln -s ../../LICENSE LICENSE"
    );
}

#[test]
fn a_crate_holding_ported_code_packages_the_upstream_licenses() {
    let notices = repo_root().join("LICENSE-THIRD-PARTY");
    let mut ported = BTreeSet::new();
    for dir in crate_dirs() {
        let ports: Vec<PathBuf> = text_files(&dir)
            .into_iter()
            .filter(|(_, text)| text.contains(UPSTREAM_NOTICE))
            .map(|(path, _)| path)
            .collect();
        if ports.is_empty() {
            continue;
        }
        assert!(
            links_to(&dir.join("LICENSE-THIRD-PARTY"), &notices),
            "{} holds ported code ({ports:?}) and does not link \
             LICENSE-THIRD-PARTY, so it publishes without the upstream \
             licenses. From the crate: ln -s ../../LICENSE-THIRD-PARTY LICENSE-THIRD-PARTY",
            dir.display()
        );
        ported.extend(ports);
    }
    assert!(
        !ported.is_empty(),
        "no file carries the upstream notice, so this test found nothing to check"
    );

    // The list in the notices file and the files carrying the notice are the
    // same set: a port the list omits is one nobody reading LICENSE-THIRD-PARTY
    // learns about, and a listed file that has lost its header has lost the
    // notice the license asks it to keep.
    let listed = listed_ports();
    assert_eq!(
        listed, ported,
        "LICENSE-THIRD-PARTY's \"Ported into\" lists and the files carrying \
         the Flutter Authors' notice disagree"
    );
}

#[test]
fn no_source_declares_a_license_other_than_the_workspaces() {
    let mut contrary = Vec::new();
    for dir in crate_dirs().into_iter().chain([repo_root().join("xtask")]) {
        for (path, text) in text_files(&dir) {
            if path.ends_with("licensing.rs") {
                continue;
            }
            for line in text.lines() {
                if let Some((_, spdx)) = line.split_once("SPDX-License-Identifier:") {
                    if spdx.trim() != "BSD-3-Clause" {
                        contrary.push(format!("{}: {}", path.display(), line.trim()));
                    }
                }
            }
        }
    }
    assert!(
        contrary.is_empty(),
        "every crate publishes as BSD-3-Clause, and these files say otherwise: {contrary:?}"
    );
}
