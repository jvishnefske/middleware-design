//! Evidence that the model check builds for `wasm32-unknown-unknown`.
//!
//! [`builds_for_wasm32_unknown_unknown`] runs `cargo build -p
//! middleware-model --target wasm32-unknown-unknown` as a subprocess, and
//! [`builds_for_wasm32_unknown_unknown_without_pretty`] runs the same build
//! with `--no-default-features` (no `syn` / `prettyplease`). Both build in
//! the separate target directory `target/wasm-check` (cargo serialises the
//! two on its lock), so neither waits on the build lock held by the outer
//! `cargo test`. The outer build's instrumentation and
//! wrapper settings are removed from the environment, so a run under
//! `cargo llvm-cov` or `cargo clippy` does not leak into the cross build;
//! `RUSTFLAGS` in particular must not be inherited, because it would replace
//! the `getrandom_backend="wasm_js"` cfg set in the workspace
//! `.cargo/config.toml`.
//!
//! If the target's standard library is not installed the test prints a note
//! and passes without building; the requirement then has no evidence from
//! that run.
//!
//! # Traceability
//! - REQ-LNK-004: The model check builds for wasm32-unknown-unknown

// test code: a panic is a test failure, the intended reporting mechanism
#![cfg_attr(test, allow(clippy::expect_used))]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The browser target.
const TARGET: &str = "wasm32-unknown-unknown";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .expect("middleware-model sits one level below the workspace root")
}

/// A `cargo` command for the workspace without the outer build's
/// flags, wrappers and target settings.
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

/// Whether rustup reports the target as installed; `false` if rustup
/// cannot be run.
fn target_installed() -> bool {
    Command::new("rustup")
        .env_remove("RUSTUP_TOOLCHAIN")
        .args(["target", "list", "--installed"])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|l| l.trim() == TARGET)
        })
        .unwrap_or(false)
}

/// Builds `middleware-model` for [`TARGET`] with `extra` cargo arguments
/// and asserts the rlib was produced. Skips (with a note) if the target is
/// not installed.
fn assert_builds_for_wasm(extra: &[&str]) {
    if !target_installed() {
        println!(
            "note: Rust target {TARGET} is not installed (`rustup target add {TARGET}`); \
             skipping the REQ-LNK-004 build check"
        );
        return;
    }
    let root = workspace_root();
    let target_dir = root.join("target").join("wasm-check");
    let out = clean_cargo(&root)
        .args([
            "build",
            "--locked",
            "-p",
            "middleware-model",
            "--target",
            TARGET,
        ])
        .args(extra)
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .expect("spawning cargo");
    assert!(
        out.status.success(),
        "cargo build --target {TARGET} {extra:?} failed ({}):\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let rlib = target_dir
        .join(TARGET)
        .join("debug")
        .join("libmiddleware_model.rlib");
    assert!(rlib.is_file(), "expected build output {}", rlib.display());
}

/// Verifies: REQ-LNK-004
#[test]
fn builds_for_wasm32_unknown_unknown() {
    assert_builds_for_wasm(&[]);
}

/// Verifies: REQ-LNK-004
///
/// Builds without the `pretty` feature, the configuration the browser
/// frontend uses to keep `syn` / `prettyplease` out of its wasm.
#[test]
fn builds_for_wasm32_unknown_unknown_without_pretty() {
    assert_builds_for_wasm(&["--no-default-features"]);
}
