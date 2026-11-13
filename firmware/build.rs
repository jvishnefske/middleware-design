//! Build script for the middleware RP2040 firmware.
//!
//! Copies `memory.x` into `OUT_DIR`, adds it to the linker search path and
//! passes the cortex-m-rt / defmt linker scripts (`-Tlink.x`, `-Tdefmt.x`)
//! plus `--nmagic` (flash sections need not be page aligned). Runs on the
//! host; failures are reported as `Err` so cargo prints them.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR not set")?);
    fs::write(out.join("memory.x"), include_bytes!("memory.x"))?;
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rerun-if-changed=build.rs");

    println!("cargo:rustc-link-arg-bins=--nmagic");
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rustc-link-arg-bins=-Tdefmt.x");
    Ok(())
}
