//! Pure helpers for the build-artefact commands `cargo xtask web` and
//! `cargo xtask firmware`.
//!
//! Nothing here performs I/O. The shell in `main.rs` walks directories,
//! spawns `trunk`, `cargo` and size tools, and hands their results in as plain
//! data:
//!
//! - [`summarize_dist`] totals the `(path, size)` entries of `web/dist` and
//!   lists every `*.wasm` file, sorted by path;
//! - [`package_name`] reads `[package] name` from a `Cargo.toml`, which names
//!   the firmware ELF;
//! - [`firmware_elf`] is the ELF's path relative to the firmware directory;
//! - [`parse_berkeley_size`] reads `.text/.data/.bss` from the Berkeley-format
//!   output of `arm-none-eabi-size` or `rust-size`;
//! - [`leaks_into_nested_build`] says which environment variables of the outer
//!   `cargo xtask` invocation must be removed before building a different
//!   workspace or target, mirroring the `clean_cargo` helpers in
//!   `middleware-link/tests/nostd_build.rs` and
//!   `middleware-model/tests/wasm_build.rs`, plus `RUSTUP_TOOLCHAIN`, `RUSTC`
//!   and `RUSTDOC` so the nested build's own `rust-toolchain.toml` applies.
//!
//! Byte counts are shown with a KiB figure to one decimal place computed in
//! integer arithmetic (rounded down).

use std::fmt;

/// Target triple of the RP2040 firmware.
pub const FIRMWARE_TARGET: &str = "thumbv6m-none-eabi";

/// Sizes of one `web/dist` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistEntry {
    /// Path relative to `web/dist`, with `/` separators.
    pub path: String,
    /// File size in bytes.
    pub bytes: u64,
}

/// Summary of a `web/dist` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistSummary {
    /// Number of files.
    pub files: usize,
    /// Sum of all file sizes in bytes.
    pub total_bytes: u64,
    /// Every `*.wasm` file, sorted by path.
    pub wasm: Vec<DistEntry>,
}

/// Totals `entries` and picks out the `*.wasm` files.
pub fn summarize_dist(entries: &[DistEntry]) -> DistSummary {
    let total_bytes = entries
        .iter()
        .fold(0_u64, |acc, e| acc.saturating_add(e.bytes));
    let mut wasm: Vec<DistEntry> = entries
        .iter()
        .filter(|e| e.path.ends_with(".wasm"))
        .cloned()
        .collect();
    wasm.sort_by(|a, b| a.path.cmp(&b.path));
    DistSummary {
        files: entries.len(),
        total_bytes,
        wasm,
    }
}

impl fmt::Display for DistSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "web/dist: {} file(s), {} total",
            self.files,
            Bytes(self.total_bytes)
        )?;
        if self.wasm.is_empty() {
            write!(f, "\n  (no .wasm files)")?;
        }
        for e in &self.wasm {
            write!(f, "\n  {}: {}", e.path, Bytes(e.bytes))?;
        }
        Ok(())
    }
}

/// A byte count rendered as `N bytes (K.k KiB)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bytes(pub u64);

impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = self.0.saturating_mul(10) / 1024;
        write!(f, "{} bytes ({}.{} KiB)", self.0, tenths / 10, tenths % 10)
    }
}

/// Why [`package_name`] found no name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoPackageName;

impl fmt::Display for NoPackageName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("no `name = \"...\"` in the `[package]` table")
    }
}

/// The `name` key of the `[package]` table of a `Cargo.toml`.
///
/// Recognises the plain `name = "value"` form on its own line inside the
/// `[package]` table; comments after the value are ignored.
pub fn package_name(manifest: &str) -> Result<String, NoPackageName> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "name" {
            continue;
        }
        let value = value.trim();
        let name = value
            .strip_prefix('"')
            .and_then(|rest| rest.split_once('"'))
            .map(|(name, _)| name);
        return match name {
            Some(n) if !n.is_empty() => Ok(n.to_owned()),
            _ => Err(NoPackageName),
        };
    }
    Err(NoPackageName)
}

/// The release ELF of binary `bin`, relative to the firmware directory.
pub fn firmware_elf(bin: &str) -> String {
    format!("target/{FIRMWARE_TARGET}/release/{bin}")
}

/// Section sizes in bytes, as printed by a Berkeley-format `size` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionSizes {
    /// `.text` plus read-only data.
    pub text: u64,
    /// Initialised RAM (`.data`).
    pub data: u64,
    /// Zeroed RAM (`.bss`).
    pub bss: u64,
}

impl fmt::Display for SectionSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            ".text {}, .data {}, .bss {}",
            Bytes(self.text),
            Bytes(self.data),
            Bytes(self.bss)
        )
    }
}

/// Parses Berkeley `size` output: a header starting `text data bss`
/// followed by a row whose first three columns are those sizes.
///
/// Returns `None` when the output does not have that shape.
pub fn parse_berkeley_size(output: &str) -> Option<SectionSizes> {
    let mut lines = output.lines();
    lines.find(|l| {
        let mut cols = l.split_whitespace();
        cols.next() == Some("text") && cols.next() == Some("data") && cols.next() == Some("bss")
    })?;
    let row = lines.find(|l| !l.trim().is_empty())?;
    let mut cols = row.split_whitespace().map(str::parse::<u64>);
    let text = cols.next()?.ok()?;
    let data = cols.next()?.ok()?;
    let bss = cols.next()?.ok()?;
    Some(SectionSizes { text, data, bss })
}

/// Whether environment variable `key`, set by the outer `cargo xtask`
/// invocation, must be removed before building another workspace or target.
pub fn leaks_into_nested_build(key: &str) -> bool {
    key.ends_with("RUSTFLAGS")
        || matches!(
            key,
            "RUSTDOCFLAGS"
                | "RUSTC"
                | "RUSTDOC"
                | "RUSTC_WRAPPER"
                | "RUSTC_WORKSPACE_WRAPPER"
                | "RUSTUP_TOOLCHAIN"
                | "LLVM_PROFILE_FILE"
                | "CARGO_TARGET_DIR"
                | "CARGO_BUILD_TARGET"
                | "CARGO_MAKEFLAGS"
        )
        || key.starts_with("CARGO_LLVM_COV")
        || key.starts_with("__CARGO")
}

#[cfg(test)]
// Test code: panicking on a failed expectation is the point of a test.
#[cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic
    )
)]
mod tests {
    use super::*;

    fn entry(path: &str, bytes: u64) -> DistEntry {
        DistEntry {
            path: path.to_owned(),
            bytes,
        }
    }

    #[test]
    fn dist_summary_totals_all_files_and_sorts_wasm() {
        let s = summarize_dist(&[
            entry("index.html", 1000),
            entry("web-b_bg.wasm", 2048),
            entry("web.js", 500),
            entry("assets/a.wasm", 1024),
        ]);
        assert_eq!(s.files, 4);
        assert_eq!(s.total_bytes, 4572);
        assert_eq!(
            s.wasm,
            vec![entry("assets/a.wasm", 1024), entry("web-b_bg.wasm", 2048)]
        );
        assert_eq!(
            s.to_string(),
            "web/dist: 4 file(s), 4572 bytes (4.4 KiB) total\n  \
             assets/a.wasm: 1024 bytes (1.0 KiB)\n  \
             web-b_bg.wasm: 2048 bytes (2.0 KiB)"
        );
    }

    #[test]
    fn dist_summary_of_empty_dir_says_no_wasm() {
        let s = summarize_dist(&[]);
        assert_eq!(s.total_bytes, 0);
        assert_eq!(
            s.to_string(),
            "web/dist: 0 file(s), 0 bytes (0.0 KiB) total\n  (no .wasm files)"
        );
    }

    #[test]
    fn dist_total_saturates() {
        let s = summarize_dist(&[entry("a", u64::MAX), entry("b", 1)]);
        assert_eq!(s.total_bytes, u64::MAX);
    }

    #[test]
    fn bytes_render_kib_rounded_down() {
        assert_eq!(Bytes(1023).to_string(), "1023 bytes (0.9 KiB)");
        assert_eq!(Bytes(1536).to_string(), "1536 bytes (1.5 KiB)");
        assert_eq!(Bytes(1_048_576).to_string(), "1048576 bytes (1024.0 KiB)");
    }

    #[test]
    fn package_name_reads_package_table_only() {
        let manifest = "\
# comment
[workspace]
name = \"not-this\"

[package]
version = \"0.1.0\"
name = \"middleware-firmware\" # trailing comment

[[bin]]
name = \"other\"
";
        assert_eq!(package_name(manifest), Ok("middleware-firmware".to_owned()));
    }

    #[test]
    fn package_name_missing_or_malformed_is_an_error() {
        assert_eq!(
            package_name("[package]\nversion = \"1\"\n"),
            Err(NoPackageName)
        );
        assert_eq!(package_name("[bin]\nname = \"x\"\n"), Err(NoPackageName));
        assert_eq!(package_name("[package]\nname = x\n"), Err(NoPackageName));
        assert_eq!(package_name("[package]\nname = \"\"\n"), Err(NoPackageName));
        assert_eq!(package_name(""), Err(NoPackageName));
        assert!(NoPackageName.to_string().contains("[package]"));
    }

    #[test]
    fn package_name_of_the_real_firmware_manifest() {
        let manifest = include_str!("../../firmware/Cargo.toml");
        assert_eq!(package_name(manifest), Ok("middleware-firmware".to_owned()));
    }

    #[test]
    fn firmware_elf_path_uses_the_rp2040_target() {
        assert_eq!(firmware_elf("fw"), "target/thumbv6m-none-eabi/release/fw");
    }

    #[test]
    fn parses_berkeley_size_output() {
        let out = "   text\t   data\t    bss\t    dec\t    hex\tfilename\n  \
                   61234\t    120\t  20480\t  81834\t  13faa\tfw\n";
        let sizes = parse_berkeley_size(out).unwrap();
        assert_eq!(
            sizes,
            SectionSizes {
                text: 61234,
                data: 120,
                bss: 20480
            }
        );
        assert_eq!(
            sizes.to_string(),
            ".text 61234 bytes (59.7 KiB), .data 120 bytes (0.1 KiB), \
             .bss 20480 bytes (20.0 KiB)"
        );
    }

    #[test]
    fn rejects_non_berkeley_size_output() {
        assert_eq!(parse_berkeley_size(""), None);
        assert_eq!(parse_berkeley_size("section size addr\n.text 10 0\n"), None);
        assert_eq!(parse_berkeley_size("text data bss\n"), None);
        assert_eq!(parse_berkeley_size("text data bss\n1 2\n"), None);
        assert_eq!(parse_berkeley_size("text data bss\n1 x 3\n"), None);
    }

    #[test]
    fn strips_outer_build_settings_only() {
        for key in [
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_TARGET_THUMBV6M_NONE_EABI_RUSTFLAGS",
            "RUSTDOCFLAGS",
            "RUSTC",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "RUSTUP_TOOLCHAIN",
            "LLVM_PROFILE_FILE",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_TARGET",
            "CARGO_MAKEFLAGS",
            "CARGO_LLVM_COV_TARGET_DIR",
            "__CARGO_FIX_PLZ",
        ] {
            assert!(leaks_into_nested_build(key), "{key}");
        }
        for key in ["PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "DEFMT_LOG"] {
            assert!(!leaks_into_nested_build(key), "{key}");
        }
    }
}
