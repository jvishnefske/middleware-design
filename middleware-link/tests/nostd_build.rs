//! # no_std and allocation-free evidence for `middleware-link` (REQ-LNK-012)
//!
//! Host-side checks, modelled on `checks/nostd-gen/tests/platform.rs`:
//!
//! 1. **Target builds.** `cargo build -p middleware-link` for the reference
//!    `thumbv6m-none-eabi` target and for `wasm32-unknown-unknown` (the
//!    browser), each as a subprocess in its own target directory under
//!    `target/link-nostd-check`, so it never waits on the build lock held by
//!    the outer `cargo test`. Neither target is allowed to be missing. The
//!    thumbv6m build is also run with the optional `defmt` feature, as the
//!    firmware uses it.
//! 2. **Dependency features.** `cargo tree` on the thumbv6m target, with
//!    and without the `defmt` feature, must show no package enabling a
//!    `std` or `alloc` feature.
//! 3. **Source scan.** No non-comment line in `src/` names `alloc`, `std::`,
//!    `Vec`, `String`, `Box` or `unsafe`, and `lib.rs` starts with
//!    `#![no_std]`. The scan is line based: it skips `//` comment lines and
//!    stops at the first `#[cfg(test)]` in each file, which in this crate
//!    always opens the trailing test module.
//!
//! An rlib build alone does not prove the absence of `alloc`, since `alloc`
//! exists for both targets; checks 2 and 3 cover that.

// Test code: a panic is a test failure, which is the intended reporting mechanism.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const THUMB: &str = "thumbv6m-none-eabi";
const WASM: &str = "wasm32-unknown-unknown";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .expect("middleware-link sits one level below the workspace root")
}

/// A `cargo` command for the workspace with the outer build's
/// instrumentation and wrapper settings removed, so a run under
/// `cargo llvm-cov` or `cargo clippy` does not leak into the cross build.
fn clean_cargo(root: &Path) -> Command {
    // The rustup `cargo` proxy with the toolchain override removed, so the
    // cross build uses the default (shipping) toolchain even when the tests
    // run under the pinned coverage nightly, which has no cross targets.
    let mut cmd = Command::new("cargo");
    cmd.env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("RUSTC")
        .env_remove("RUSTDOC");
    cmd.current_dir(root);
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy().into_owned();
        let leaks = key.ends_with("RUSTFLAGS")
            || key == "RUSTDOCFLAGS"
            || key == "RUSTC_WRAPPER"
            || key == "RUSTC_WORKSPACE_WRAPPER"
            || key == "LLVM_PROFILE_FILE"
            || key == "CARGO_TARGET_DIR"
            || key == "CARGO_BUILD_TARGET"
            || key == "CARGO_MAKEFLAGS"
            || key.starts_with("CARGO_LLVM_COV")
            || key.starts_with("__CARGO");
        if leaks {
            cmd.env_remove(&key);
        }
    }
    cmd
}

/// Fails loudly (rather than skipping) when `target` is not installed.
fn require_target_installed(target: &str) {
    let out = Command::new("rustup")
        .env_remove("RUSTUP_TOOLCHAIN")
        .args(["target", "list", "--installed"])
        .output()
        .expect("running `rustup target list --installed`; rustup is required for this check");
    let installed = String::from_utf8_lossy(&out.stdout);
    assert!(
        installed.lines().any(|l| l.trim() == target),
        "Rust target {target} is not installed; run `rustup target add {target}`. \
         This check verifies REQ-LNK-012 and must not be skipped."
    );
}

/// Builds `middleware-link` for `target` with the given extra cargo
/// arguments (such as `["--features", "defmt"]`).
fn build_for(target: &str, extra: &[&str]) {
    require_target_installed(target);
    let root = workspace_root();
    let target_dir = root.join("target").join("link-nostd-check");
    let out = clean_cargo(&root)
        .args([
            "build",
            "--locked",
            "-p",
            "middleware-link",
            "--target",
            target,
        ])
        .args(extra)
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .expect("spawning cargo");
    assert!(
        out.status.success(),
        "cargo build --target {target} {extra:?} failed ({}):\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let rlib = target_dir
        .join(target)
        .join("debug")
        .join("libmiddleware_link.rlib");
    assert!(rlib.is_file(), "expected build output {}", rlib.display());
}

/// Builds the crate for the reference Cortex-M0+ target, which has no `std`.
/// Verifies: REQ-LNK-012
#[test]
fn builds_for_thumbv6m_without_std() {
    build_for(THUMB, &[]);
}

/// Builds the crate for the reference Cortex-M0+ target with the optional
/// `defmt` feature the firmware enables.
/// Verifies: REQ-LNK-012
#[test]
fn builds_for_thumbv6m_with_defmt_feature() {
    build_for(THUMB, &["--features", "defmt"]);
}

/// Builds the crate for the browser target used by the frontend.
/// Verifies: REQ-LNK-012
#[test]
fn builds_for_wasm32_unknown_unknown() {
    build_for(WASM, &[]);
}

/// No package in the thumbv6m dependency graph of `middleware-link`
/// enables a `std` or `alloc` feature.
/// Verifies: REQ-LNK-012
#[test]
fn dependency_graph_has_no_std_or_alloc_feature() {
    check_dependency_graph(
        &[],
        &["middleware-link", "middleware", "minicbor", "sha1_smol"],
    );
}

/// As [`dependency_graph_has_no_std_or_alloc_feature`], with the optional
/// `defmt` feature enabled.
/// Verifies: REQ-LNK-012
#[test]
fn dependency_graph_with_defmt_has_no_std_or_alloc_feature() {
    check_dependency_graph(
        &["--features", "defmt"],
        &[
            "middleware-link",
            "middleware",
            "minicbor",
            "sha1_smol",
            "defmt",
        ],
    );
}

/// Runs `cargo tree` for the thumbv6m target with `extra` arguments,
/// asserts that no package enables `std` or `alloc`, and that every name in
/// `expected` appears in the graph.
fn check_dependency_graph(extra: &[&str], expected: &[&str]) {
    let root = workspace_root();
    let out = clean_cargo(&root)
        .args([
            "tree",
            "--locked",
            "-p",
            "middleware-link",
            "--target",
            THUMB,
            "-e",
            "normal,no-proc-macro",
            "--prefix",
            "none",
            "-f",
            "{p}|{f}",
        ])
        .args(extra)
        .output()
        .expect("spawning cargo tree");
    assert!(
        out.status.success(),
        "cargo tree failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut packages = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (pkg, features) = line.split_once('|').expect("format {p}|{f}");
        let name = pkg.split_whitespace().next().unwrap_or_default().to_owned();
        for f in features.trim_end_matches(" (*)").split(',').map(str::trim) {
            assert!(
                f != "std" && f != "alloc",
                "{name} enables `{f}` on {THUMB}"
            );
        }
        packages.push(name);
    }
    for &expected in expected {
        assert!(
            packages.iter().any(|p| p == expected),
            "cargo tree output lacks {expected}: {text}"
        );
    }
}

/// Non-test source names no heap type, `alloc`, `std` path or `unsafe`, and
/// the crate root declares `#![no_std]`.
/// Verifies: REQ-LNK-012
#[test]
fn source_has_no_heap_std_or_unsafe() {
    let src = workspace_root().join("middleware-link").join("src");
    let lib = fs::read_to_string(src.join("lib.rs")).expect("reading lib.rs");
    assert!(
        lib.starts_with("#![no_std]"),
        "lib.rs must start with #![no_std]"
    );
    let files = [
        "lib.rs",
        "cursor.rs",
        "protocol.rs",
        "transport.rs",
        "ws.rs",
        "ws/base64.rs",
        "ws/frame.rs",
        "ws/handshake.rs",
    ];
    // Guard against a new module escaping the scan.
    let mut on_disk = Vec::new();
    for dir in [src.clone(), src.join("ws")] {
        for entry in fs::read_dir(&dir).expect("reading src dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().is_some_and(|e| e == "rs") {
                let rel = path.strip_prefix(&src).expect("under src");
                on_disk.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    on_disk.sort();
    let mut listed: Vec<String> = files.iter().map(|s| (*s).to_owned()).collect();
    listed.sort();
    assert_eq!(on_disk, listed, "update the scanned file list");

    let banned = [
        "extern crate alloc",
        "alloc::",
        "std::",
        "Vec<",
        "String",
        "Box<",
        "unsafe",
    ];
    for file in files {
        let text = fs::read_to_string(src.join(file)).expect("reading source");
        for (no, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("#[cfg(test)]") {
                break;
            }
            if line.trim_start().starts_with("//") {
                continue;
            }
            for word in banned {
                assert!(
                    !line.contains(word),
                    "{file}:{}: `{word}` in non-test code: {line}",
                    no + 1
                );
            }
        }
    }
}
