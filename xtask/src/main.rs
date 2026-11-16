//! Host-only build automation for the workspace, run as `cargo xtask <cmd>`.
//!
//! This file is the imperative shell: it parses arguments with [`cli`],
//! reads and writes files, spawns tools, prints, and chooses the exit code.
//! All decisions live in the pure [`trace`], [`coverage`], [`artifacts`] and
//! [`flash`] cores.
//!
//! `cargo xtask trace` reads `design.md`, scans every `*.rs` file under the
//! [`SCAN_ROOTS`] (the host workspace crates plus the separate `web/` and
//! `firmware/` workspaces; skipping the [`SKIP_DIRS`] `target/` and `dist/`
//! and every hidden directory; `xtask/` is not a root because its own
//! fixtures contain example tags), writes
//! `docs/traceability.md`, prints any problems as warnings and exits 0.
//!
//! `cargo xtask trace --check` does the same analysis without writing, also
//! fails if `docs/traceability.md` differs from what would be generated, and
//! exits 1 when any problem is found.
//!
//! `cargo xtask coverage` runs `cargo llvm-cov --branch` on the pinned
//! nightly (via `rustup run`) for the measured packages, writes the JSON
//! summary and an HTML report under `target/coverage/`, prints the files that
//! still have uncovered branches, and exits 1 if the totals fall below the
//! thresholds in [`coverage`].
//!
//! `cargo xtask web` runs `trunk build --release` in `web/`, then prints the
//! total size of `web/dist` and the size of each `*.wasm` file in it. A
//! missing `trunk` is a tool error.
//!
//! `cargo xtask firmware [--features event-injection]` runs
//! `cargo build --release` in `firmware/` (whose `.cargo/config.toml` selects
//! `thumbv6m-none-eabi` and whose `rust-toolchain.toml` selects the
//! toolchain), then prints the path and size of the ELF named by
//! `[package] name` in `firmware/Cargo.toml`, plus `.text/.data/.bss` when
//! `arm-none-eabi-size` or `rust-size` is available. A missing size tool only
//! omits the section sizes.
//!
//! Both build commands remove the outer cargo's build settings from the
//! environment first (see [`artifacts::leaks_into_nested_build`]) because
//! they build a different workspace. Neither flashes or touches hardware.
//!
//! `cargo xtask flash --jlink-ip <addr> --identify-only` writes the
//! [`flash::identify_command_file`] text to a file in the system temporary
//! directory, runs `JLinkExe` on it (arguments from [`flash::jlink_exe_args`],
//! output captured and echoed), removes the file, and prints the decoded
//! [`flash::ChipId`]. It writes nothing to the target.
//!
//! `cargo xtask flash --jlink-ip <addr> [--features event-injection]
//! [--rtt <file>]` runs the same identify step and stops with an error unless
//! the chip is an RP2040, then builds the firmware exactly as
//! `cargo xtask firmware` does, then runs `JLinkExe` on the
//! [`flash::flash_command_file`] for the built ELF. Failure indicators in the
//! `JLinkExe` output (see [`flash::find_failure`]) or a non-zero exit status
//! are tool errors; a probe held by another session is reported as such.
//! With `--rtt <file>`, after a successful flash it runs `JLinkRTTLogger` in
//! the foreground with inherited stdio until the user interrupts it (Ctrl-C
//! also ends `cargo xtask`). The file holds raw defmt frames; decode them
//! with `defmt-print -e <elf>`. `--rtt` is not available with
//! `--identify-only`. The J-Link address is never discovered or defaulted.
//!
//! Exit codes: 0 success, 1 traceability problems (check mode) or coverage
//! below threshold, 2 usage, I/O or tool error (including a failed build).

mod artifacts;
mod cli;
mod coverage;
mod flash;
mod trace;

use std::fmt;
use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};

use artifacts::DistEntry;
use cli::{Command, FirmwareFeatures, FlashArgs, FlashMode, TraceMode, UsageError};
use trace::{report, requirements, tests_scan, Problem, ScanResult};

/// Workspace-relative directories scanned for verifying tests.
///
/// `web` and `firmware` are separate cargo workspaces with their own
/// `target/` directories; `web` also has Trunk's `dist/` output. Both are
/// excluded by [`SKIP_DIRS`].
const SCAN_ROOTS: [&str; 10] = [
    "middleware",
    "middleware-model",
    "middleware-codegen",
    "middleware-link",
    "middleware-device",
    "tools",
    "web-core",
    "web",
    "firmware",
    "checks",
];

/// Directory names never descended into, in addition to hidden directories.
const SKIP_DIRS: [&str; 2] = ["target", "dist"];

/// Frontend directory built by `cargo xtask web`.
const WEB_DIR: &str = "web";

/// Firmware workspace built by `cargo xtask firmware`.
const FIRMWARE_DIR: &str = "firmware";

/// Maximum directory nesting below a scan root; bounds the walk.
const MAX_DEPTH: usize = 32;

/// Failures of the shell itself, as opposed to traceability problems.
#[derive(Debug)]
enum XtaskError {
    Usage(UsageError),
    Io {
        path: PathBuf,
        source: io::Error,
    },
    NoWorkspaceRoot,
    TooDeep(PathBuf),
    Tool {
        what: String,
        detail: String,
    },
    Coverage(coverage::CoverageError),
    Manifest {
        path: PathBuf,
        source: artifacts::NoPackageName,
    },
    JLink(flash::JLinkFailure),
    NotRp2040(flash::ChipId),
    CommandPath(flash::UnsafeCommandPath),
}

impl fmt::Display for XtaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(e) => write!(f, "{e}"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::NoWorkspaceRoot => f.write_str("cannot locate workspace root"),
            Self::TooDeep(path) => write!(
                f,
                "{}: directory nesting exceeds {MAX_DEPTH} levels",
                path.display()
            ),
            Self::Tool { what, detail } => write!(f, "{what} failed: {detail}"),
            Self::Coverage(e) => write!(f, "{e}"),
            Self::Manifest { path, source } => write!(f, "{}: {source}", path.display()),
            Self::JLink(e) => write!(f, "{e}"),
            Self::NotRp2040(id) => write!(f, "target is not an RP2040 ({id}); refusing to flash"),
            Self::CommandPath(e) => write!(f, "{e}"),
        }
    }
}

/// Wraps an `io::Error` with the path it concerns.
fn io_err(path: &Path) -> impl FnOnce(io::Error) -> XtaskError + '_ {
    move |source| XtaskError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

/// Dispatches the parsed command.
fn run(args: &[String]) -> Result<ExitCode, XtaskError> {
    match cli::parse(args).map_err(XtaskError::Usage)? {
        Command::Help => {
            println!("{}", cli::USAGE);
            Ok(ExitCode::SUCCESS)
        }
        Command::Trace(mode) => run_trace(&workspace_root()?, mode),
        Command::Coverage => run_coverage(&workspace_root()?),
        Command::Web => run_web(&workspace_root()?),
        Command::Firmware(features) => run_firmware(&workspace_root()?, features),
        Command::Flash(args) => run_flash(&workspace_root()?, args),
    }
}

/// The workspace root: the parent of this crate's manifest directory.
fn workspace_root() -> Result<PathBuf, XtaskError> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or(XtaskError::NoWorkspaceRoot)
}

/// Runs `trace` in the given mode.
fn run_trace(root: &Path, mode: TraceMode) -> Result<ExitCode, XtaskError> {
    let design_path = root.join("design.md");
    let design = fs::read_to_string(&design_path).map_err(io_err(&design_path))?;
    let (reqs, req_problems) = requirements::parse(&design);

    let scan = scan_roots(root)?;
    let generated = report::render(&reqs, &scan.tests);
    let mut problems = trace::analyze(
        &reqs,
        &scan.tests,
        req_problems.into_iter().chain(scan.problems).collect(),
    );

    let report_path = root.join(report::REPORT_PATH);
    match mode {
        TraceMode::Write => {
            if let Some(dir) = report_path.parent() {
                fs::create_dir_all(dir).map_err(io_err(dir))?;
            }
            fs::write(&report_path, &generated).map_err(io_err(&report_path))?;
            println!("wrote {}", report::REPORT_PATH);
        }
        TraceMode::Check => {
            let existing = match fs::read_to_string(&report_path) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(io_err(&report_path)(e)),
            };
            problems.extend(trace::stale_report_problem(
                report::REPORT_PATH,
                existing.as_deref(),
                &generated,
            ));
        }
    }

    print_problems(&problems);
    let summary = trace::summarize(reqs.len(), scan.tests.len(), &problems);
    println!("trace: {summary}");
    match (mode, problems.is_empty()) {
        (TraceMode::Check, false) => {
            eprintln!("trace --check FAILED: {} problem(s)", problems.len());
            Ok(ExitCode::FAILURE)
        }
        (TraceMode::Check, true) => {
            println!("trace --check passed");
            Ok(ExitCode::SUCCESS)
        }
        (TraceMode::Write, _) => Ok(ExitCode::SUCCESS),
    }
}

/// Prints each problem on its own line.
fn print_problems(problems: &[Problem]) {
    if !problems.is_empty() {
        eprintln!("traceability problems:");
    }
    for p in problems {
        eprintln!("  - {p}");
    }
}

/// Scans every `*.rs` file under each existing scan root.
fn scan_roots(root: &Path) -> Result<ScanResult, XtaskError> {
    let mut files = Vec::new();
    for dir in SCAN_ROOTS {
        let path = root.join(dir);
        if path.is_dir() {
            collect_files(
                &path,
                &|p| p.extension().is_some_and(|e| e == "rs"),
                &mut files,
            )?;
        }
    }
    files.sort();
    files.iter().try_fold(ScanResult::default(), |acc, file| {
        let contents = fs::read_to_string(file).map_err(io_err(file))?;
        Ok(acc.merge(tests_scan::scan(&relative(root, file), &contents)))
    })
}

/// Collects the files under `start` accepted by `keep`, iteratively with a
/// bounded depth, never descending into hidden directories or [`SKIP_DIRS`].
fn collect_files(
    start: &Path,
    keep: &impl Fn(&Path) -> bool,
    out: &mut Vec<PathBuf>,
) -> Result<(), XtaskError> {
    let mut stack = vec![(start.to_path_buf(), 0_usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(XtaskError::TooDeep(dir));
        }
        for entry in fs::read_dir(&dir).map_err(io_err(&dir))? {
            let entry = entry.map_err(io_err(&dir))?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(io_err(&path))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if file_type.is_dir() {
                if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_ref()) {
                    stack.push((path, depth.saturating_add(1)));
                }
            } else if file_type.is_file() && keep(&path) {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// `file` relative to `root`, with `/` separators on every platform.
fn relative(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Runs one `cargo llvm-cov` step on the pinned toolchain.
fn llvm_cov(root: &Path, args: &[&str]) -> Result<(), XtaskError> {
    let what = format!(
        "rustup run {} cargo llvm-cov {}",
        coverage::TOOLCHAIN,
        args.join(" ")
    );
    println!("running: {what}");
    let status = process::Command::new("rustup")
        .args(["run", coverage::TOOLCHAIN, "cargo", "llvm-cov"])
        .args(args)
        .current_dir(root)
        .env_remove("RUSTUP_TOOLCHAIN")
        .status()
        .map_err(|e| XtaskError::Tool {
            what: what.clone(),
            detail: e.to_string(),
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(XtaskError::Tool {
            what,
            detail: status.to_string(),
        })
    }
}

/// Measures coverage, writes the reports and applies the thresholds.
fn run_coverage(root: &Path) -> Result<ExitCode, XtaskError> {
    let packages: Vec<&str> = coverage::PACKAGES
        .iter()
        .flat_map(|p| ["--package", p])
        .collect();
    let out_dir = root.join(coverage::OUTPUT_DIR);
    fs::create_dir_all(&out_dir).map_err(io_err(&out_dir))?;
    let summary_path = out_dir.join("summary.json");
    let summary_arg = summary_path.to_string_lossy().into_owned();
    let out_arg = out_dir.to_string_lossy().into_owned();

    llvm_cov(root, &["clean", "--workspace"])?;
    llvm_cov(
        root,
        &[&["--branch", "--no-report"], packages.as_slice()].concat(),
    )?;
    llvm_cov(
        root,
        &[
            &[
                "report",
                "--branch",
                "--json",
                "--summary-only",
                "--output-path",
                &summary_arg,
            ],
            packages.as_slice(),
        ]
        .concat(),
    )?;
    llvm_cov(
        root,
        &[
            &["report", "--branch", "--html", "--output-dir", &out_arg],
            packages.as_slice(),
        ]
        .concat(),
    )?;

    let json = fs::read_to_string(&summary_path).map_err(io_err(&summary_path))?;
    let summary =
        coverage::parse_summary(&json, &root.to_string_lossy()).map_err(XtaskError::Coverage)?;
    let verdict = coverage::evaluate(&summary, coverage::THRESHOLDS);

    for (path, missed, count) in &verdict.branch_gaps {
        println!("  {path}: {missed} of {count} branches not covered");
    }
    println!(
        "coverage: branches {} ({} of {}), lines {} ({} of {})",
        coverage::percent(summary.branches.basis_points()),
        summary.branches.covered,
        summary.branches.count,
        coverage::percent(summary.lines.basis_points()),
        summary.lines.covered,
        summary.lines.count,
    );
    println!(
        "report: {}",
        out_dir.join("html").join("index.html").display()
    );
    println!("summary: {}", summary_path.display());
    if verdict.passed() {
        println!("coverage gate passed");
        Ok(ExitCode::SUCCESS)
    } else {
        for f in &verdict.failures {
            eprintln!("  - {f}");
        }
        eprintln!("coverage gate FAILED");
        Ok(ExitCode::FAILURE)
    }
}

/// A command for `program` run in `dir`, with the outer cargo's build
/// settings removed so they do not leak into a different workspace.
fn clean_command(program: &str, dir: &Path) -> process::Command {
    let mut cmd = process::Command::new(program);
    cmd.current_dir(dir);
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy().into_owned();
        if artifacts::leaks_into_nested_build(&key) {
            cmd.env_remove(&key);
        }
    }
    cmd
}

/// Runs `cmd` to completion, describing it as `what` in errors. A program
/// that is not on `PATH` gets a hint naming `install`.
fn run_tool(mut cmd: process::Command, what: &str, install: &str) -> Result<(), XtaskError> {
    println!("running: {what}");
    let status = cmd.status().map_err(|e| XtaskError::Tool {
        what: what.to_owned(),
        detail: if e.kind() == io::ErrorKind::NotFound {
            format!("not found on PATH ({install})")
        } else {
            e.to_string()
        },
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(XtaskError::Tool {
            what: what.to_owned(),
            detail: status.to_string(),
        })
    }
}

/// Builds the frontend with Trunk and reports the size of `web/dist`.
fn run_web(root: &Path) -> Result<ExitCode, XtaskError> {
    let web = root.join(WEB_DIR);
    let mut cmd = clean_command("trunk", &web);
    cmd.args(["build", "--release"]);
    run_tool(
        cmd,
        "trunk build --release (in web/)",
        "install it with `cargo install trunk`",
    )?;

    let dist = web.join("dist");
    let mut files = Vec::new();
    collect_files(&dist, &|_| true, &mut files)?;
    let entries = files
        .iter()
        .map(|file| {
            let meta = fs::metadata(file).map_err(io_err(file))?;
            Ok(DistEntry {
                path: relative(&dist, file),
                bytes: meta.len(),
            })
        })
        .collect::<Result<Vec<_>, XtaskError>>()?;
    println!("{}", artifacts::summarize_dist(&entries));
    Ok(ExitCode::SUCCESS)
}

/// Builds the RP2040 firmware and reports the ELF's path and size.
fn run_firmware(root: &Path, features: FirmwareFeatures) -> Result<ExitCode, XtaskError> {
    build_firmware(root, features)?;
    Ok(ExitCode::SUCCESS)
}

/// Builds the RP2040 firmware, reports the ELF's path and size, and returns
/// the ELF's absolute path.
fn build_firmware(root: &Path, features: FirmwareFeatures) -> Result<PathBuf, XtaskError> {
    let firmware = root.join(FIRMWARE_DIR);
    let manifest_path = firmware.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
    let bin = artifacts::package_name(&manifest).map_err(|source| XtaskError::Manifest {
        path: manifest_path.clone(),
        source,
    })?;

    // The rustup `cargo` proxy, not `$CARGO`, so `firmware/rust-toolchain.toml`
    // picks the toolchain.
    let mut cmd = clean_command("cargo", &firmware);
    cmd.args(["build", "--release"]);
    let mut what = "cargo build --release".to_owned();
    if let Some(feature) = features.cargo_features() {
        cmd.args(["--features", feature]);
        what.push_str(" --features ");
        what.push_str(feature);
    }
    what.push_str(" (in firmware/)");
    run_tool(cmd, &what, "install Rust via rustup")?;

    let elf_rel = artifacts::firmware_elf(&bin);
    let elf = firmware.join(&elf_rel);
    let meta = fs::metadata(&elf).map_err(io_err(&elf))?;
    println!(
        "firmware ELF: {FIRMWARE_DIR}/{elf_rel}: {}",
        artifacts::Bytes(meta.len())
    );
    match section_sizes(&firmware, &elf) {
        Some(sizes) => println!("  {sizes}"),
        None => println!("  (section sizes unavailable: no arm-none-eabi-size or rust-size)"),
    }
    Ok(elf)
}

/// Identifies the target and, unless identify-only, builds, flashes and
/// optionally logs RTT.
fn run_flash(root: &Path, args: FlashArgs) -> Result<ExitCode, XtaskError> {
    let id = identify(args.jlink_ip)?;
    println!("{id}");
    match args.mode {
        FlashMode::IdentifyOnly => Ok(ExitCode::SUCCESS),
        FlashMode::Program { features, rtt } => {
            if !id.is_rp2040() {
                return Err(XtaskError::NotRp2040(id));
            }
            let elf = build_firmware(root, features)?;
            let script = flash::flash_command_file(&elf).map_err(XtaskError::CommandPath)?;
            let output = run_jlink_exe(args.jlink_ip, "flash", &script)?;
            flash::check_flash_output(&output).map_err(XtaskError::JLink)?;
            println!("flashed {} via J-Link at {}", elf.display(), args.jlink_ip);
            if let Some(out) = rtt {
                run_rtt_logger(args.jlink_ip, &out, &elf)?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Reads the target's `CHIP_ID` with an identify-only `JLinkExe` run.
fn identify(ip: Ipv4Addr) -> Result<flash::ChipId, XtaskError> {
    let output = run_jlink_exe(ip, "identify", &flash::identify_command_file())?;
    flash::parse_identify_output(&output).map_err(XtaskError::JLink)
}

/// Writes `script` to a temporary command file, runs `JLinkExe` on it with
/// stdin closed, echoes and returns its combined stdout and stderr, and
/// removes the file. A spawn failure or non-zero exit status is a tool error
/// (after checking the output for a more specific J-Link failure).
fn run_jlink_exe(ip: Ipv4Addr, step: &str, script: &str) -> Result<String, XtaskError> {
    let path = std::env::temp_dir().join(format!("xtask-jlink-{step}-{}.jlink", process::id()));
    fs::write(&path, script).map_err(io_err(&path))?;
    let what = format!("{} ({step}, J-Link at {ip})", flash::JLINK_EXE);
    println!("running: {what}");
    let result = process::Command::new(flash::JLINK_EXE)
        .args(flash::jlink_exe_args(ip, &path))
        .stdin(process::Stdio::null())
        .output();
    let removed = fs::remove_file(&path).map_err(io_err(&path));
    let out = result.map_err(|e| XtaskError::Tool {
        what: what.clone(),
        detail: if e.kind() == io::ErrorKind::NotFound {
            "not found on PATH (install the SEGGER J-Link software pack)".to_owned()
        } else {
            e.to_string()
        },
    })?;
    removed?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    print!("{text}");
    if out.status.success() {
        Ok(text)
    } else {
        Err(flash::find_failure(&text).map_or_else(
            || XtaskError::Tool {
                what,
                detail: out.status.to_string(),
            },
            XtaskError::JLink,
        ))
    }
}

/// Runs `JLinkRTTLogger` in the foreground, logging RTT channel 0 to `out`
/// until the user interrupts it.
fn run_rtt_logger(ip: Ipv4Addr, out: &Path, elf: &Path) -> Result<(), XtaskError> {
    println!(
        "logging RTT channel 0 to {} (Ctrl-C to stop; decode with `defmt-print -e {}`)",
        out.display(),
        elf.display()
    );
    let mut cmd = process::Command::new(flash::JLINK_RTT_LOGGER);
    cmd.args(flash::rtt_logger_args(ip, out));
    run_tool(
        cmd,
        &format!("{} (J-Link at {ip})", flash::JLINK_RTT_LOGGER),
        "install the SEGGER J-Link software pack",
    )
}

/// Section sizes from the first size tool that runs and prints Berkeley
/// output; `None` when none does. Never an error.
fn section_sizes(firmware: &Path, elf: &Path) -> Option<artifacts::SectionSizes> {
    ["arm-none-eabi-size", "rust-size"].iter().find_map(|tool| {
        let out = clean_command(tool, firmware).arg(elf).output().ok()?;
        if !out.status.success() {
            return None;
        }
        artifacts::parse_berkeley_size(&String::from_utf8_lossy(&out.stdout))
    })
}
