//! Command-line parsing for `cargo xtask`, as a pure function over the
//! argument list.
//!
//! Accepted forms:
//!
//! - `cargo xtask trace` regenerates `docs/traceability.md` and prints
//!   problems;
//! - `cargo xtask trace --check` verifies traceability and that the report is
//!   current, writing nothing;
//! - `cargo xtask coverage` measures branch and line coverage with
//!   `cargo llvm-cov` and fails below the thresholds in `coverage`;
//! - `cargo xtask web` builds the browser frontend with
//!   `trunk build --release` in `web/` and reports the size of `web/dist`;
//! - `cargo xtask firmware [--features event-injection]` builds the RP2040
//!   firmware with `cargo build --release` in `firmware/` and reports the ELF
//!   path and size (neither command flashes anything);
//! - `cargo xtask flash --jlink-ip <addr> [--features event-injection]
//!   [--rtt <file>]` checks the target is an RP2040, builds the firmware and
//!   programs it through a J-Link PRO over IP, optionally logging RTT
//!   channel 0 to `<file>` afterwards;
//! - `cargo xtask flash --jlink-ip <addr> --identify-only` only reads and
//!   prints the target's `CHIP_ID`; it cannot be combined with `--features`
//!   or `--rtt`;
//! - `cargo xtask flash --help` prints usage;
//! - `cargo xtask help`, `--help` or `-h` prints usage.
//!
//! `--jlink-ip` is required and has no default: it is parsed as an
//! [`Ipv4Addr`], so a missing or malformed address is a [`UsageError`] before
//! anything runs. Flash flags may appear in any order, each at most once, and
//! accept both `--flag value` and `--flag=value`.
//!
//! Any other subcommand or flag is a [`UsageError`]. Subcommands are the
//! closed [`Command`] enum, so adding one is a new variant plus a match arm.

use std::fmt;
use std::net::Ipv4Addr;
use std::path::PathBuf;

/// Usage text printed for `help` and after usage errors.
pub const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  trace           regenerate docs/traceability.md and list traceability problems
  trace --check   fail if any traceability problem exists or the report is stale
  coverage        measure branch coverage (pinned nightly) and enforce thresholds
  web             trunk build --release in web/ and report web/dist sizes
  firmware [--features event-injection]
                  cargo build --release in firmware/ and report the ELF size
  flash --jlink-ip <addr> [--features event-injection] [--rtt <file>]
                  check the target is an RP2040 (CHIP_ID), build the firmware
                  and program it with JLinkExe via a J-Link over IP; --rtt then
                  logs RTT channel 0 to <file> with JLinkRTTLogger until Ctrl-C
                  (raw defmt: decode with defmt-print)
  flash --jlink-ip <addr> --identify-only
                  only read and print the target's CHIP_ID; writes nothing
  help            show this message";

/// What `trace` should do with the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceMode {
    /// Rewrite `docs/traceability.md`.
    Write,
    /// Compare against `docs/traceability.md` without writing.
    Check,
}

/// Optional firmware features selectable from the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareFeatures {
    /// The firmware's default feature set.
    Default,
    /// `--features event-injection`.
    EventInjection,
}

impl FirmwareFeatures {
    /// The value to pass to `cargo build --features`, if any.
    pub fn cargo_features(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::EventInjection => Some("event-injection"),
        }
    }
}

/// What `flash` does once connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlashMode {
    /// `--identify-only`: read and print `CHIP_ID`, write nothing.
    IdentifyOnly,
    /// Identify, build with `features`, program, then optionally log RTT.
    Program {
        /// Firmware features to build with.
        features: FirmwareFeatures,
        /// `--rtt <file>`: log RTT channel 0 here after programming.
        rtt: Option<PathBuf>,
    },
}

/// A parsed `flash` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlashArgs {
    /// Address of the J-Link PRO (`--jlink-ip`).
    pub jlink_ip: Ipv4Addr,
    /// Identify only, or program.
    pub mode: FlashMode,
}

/// A parsed subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `trace [--check]`.
    Trace(TraceMode),
    /// `coverage`.
    Coverage,
    /// `web`.
    Web,
    /// `firmware [--features event-injection]`.
    Firmware(FirmwareFeatures),
    /// `flash --jlink-ip <addr> ...`.
    Flash(FlashArgs),
    /// `help`.
    Help,
}

/// A rejected command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\n\n{USAGE}", self.0)
    }
}

/// Parses the arguments after the program name.
pub fn parse<S: AsRef<str>>(args: &[S]) -> Result<Command, UsageError> {
    let mut iter = args.iter().map(AsRef::as_ref);
    let command = match iter.next() {
        None => return Err(UsageError("missing command".to_owned())),
        Some("help" | "--help" | "-h") => Command::Help,
        Some("trace") => parse_trace(&mut iter)?,
        Some("coverage") => Command::Coverage,
        Some("web") => Command::Web,
        Some("firmware") => parse_firmware(&mut iter)?,
        Some("flash") => parse_flash(&mut iter)?,
        Some(other) => return Err(UsageError(format!("unknown command `{other}`"))),
    };
    match iter.next() {
        None => Ok(command),
        Some(extra) => Err(UsageError(format!("unexpected argument `{extra}`"))),
    }
}

/// Parses `trace` flags, consuming at most one argument.
fn parse_trace<'a>(iter: &mut impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    match iter.next() {
        None => Ok(Command::Trace(TraceMode::Write)),
        Some("--check") => Ok(Command::Trace(TraceMode::Check)),
        Some(other) => Err(UsageError(format!(
            "unknown argument `{other}` for `trace`"
        ))),
    }
}

/// Parses `firmware` flags: nothing, or `--features event-injection`
/// (also accepted as `--features=event-injection`).
fn parse_firmware<'a>(iter: &mut impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let feature = match iter.next() {
        None => return Ok(Command::Firmware(FirmwareFeatures::Default)),
        Some("--features") => iter
            .next()
            .ok_or_else(|| UsageError("`--features` for `firmware` needs a value".to_owned()))?,
        Some(other) => match other.strip_prefix("--features=") {
            Some(value) => value,
            None => {
                return Err(UsageError(format!(
                    "unknown argument `{other}` for `firmware`"
                )))
            }
        },
    };
    match feature {
        "event-injection" => Ok(Command::Firmware(FirmwareFeatures::EventInjection)),
        other => Err(UsageError(format!(
            "unknown firmware feature `{other}` (expected `event-injection`)"
        ))),
    }
}

/// Splits `--flag=value` into `("--flag", Some("value"))`; any other
/// argument is returned whole with no inline value.
fn split_inline(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
        _ => (arg, None),
    }
}

/// The value of `flag`: the inline `=value` or else the next argument.
fn flag_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    iter: &mut impl Iterator<Item = &'a str>,
) -> Result<&'a str, UsageError> {
    inline
        .or_else(|| iter.next())
        .ok_or_else(|| UsageError(format!("`{flag}` for `flash` needs a value")))
}

/// Stores `value` in an unset `slot`; a second occurrence is an error.
fn set_once<T>(slot: &mut Option<T>, flag: &str, value: T) -> Result<(), UsageError> {
    if slot.is_some() {
        return Err(UsageError(format!("`{flag}` given more than once")));
    }
    *slot = Some(value);
    Ok(())
}

/// Parses `flash` flags, consuming every remaining argument.
fn parse_flash<'a>(iter: &mut impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let mut ip: Option<Ipv4Addr> = None;
    let mut features: Option<FirmwareFeatures> = None;
    let mut identify_only: Option<()> = None;
    let mut rtt: Option<PathBuf> = None;
    while let Some(arg) = iter.next() {
        let (flag, inline) = split_inline(arg);
        match flag {
            "--help" | "-h" if inline.is_none() => return Ok(Command::Help),
            "--jlink-ip" => {
                let text = flag_value(flag, inline, iter)?;
                let addr = text.parse::<Ipv4Addr>().map_err(|_| {
                    UsageError(format!(
                        "`--jlink-ip` value `{text}` is not an IPv4 address"
                    ))
                })?;
                set_once(&mut ip, flag, addr)?;
            }
            "--features" => {
                let value = flag_value(flag, inline, iter)?;
                let parsed = match value {
                    "event-injection" => FirmwareFeatures::EventInjection,
                    other => {
                        return Err(UsageError(format!(
                            "unknown firmware feature `{other}` (expected `event-injection`)"
                        )))
                    }
                };
                set_once(&mut features, flag, parsed)?;
            }
            "--rtt" => {
                let value = flag_value(flag, inline, iter)?;
                if value.is_empty() {
                    return Err(UsageError("`--rtt` needs a file name".to_owned()));
                }
                set_once(&mut rtt, flag, PathBuf::from(value))?;
            }
            "--identify-only" if inline.is_none() => set_once(&mut identify_only, flag, ())?,
            _ => return Err(UsageError(format!("unknown argument `{arg}` for `flash`"))),
        }
    }
    let jlink_ip = ip.ok_or_else(|| {
        UsageError("`flash` requires `--jlink-ip <addr>` (there is no default)".to_owned())
    })?;
    let mode = match (identify_only, features, rtt) {
        (Some(()), None, None) => FlashMode::IdentifyOnly,
        (Some(()), _, _) => {
            return Err(UsageError(
                "`--identify-only` cannot be combined with `--features` or `--rtt`".to_owned(),
            ))
        }
        (None, features, rtt) => FlashMode::Program {
            features: features.unwrap_or(FirmwareFeatures::Default),
            rtt,
        },
    };
    Ok(Command::Flash(FlashArgs { jlink_ip, mode }))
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

    #[test]
    fn parses_valid_commands() {
        assert_eq!(parse(&["trace"]), Ok(Command::Trace(TraceMode::Write)));
        assert_eq!(
            parse(&["trace", "--check"]),
            Ok(Command::Trace(TraceMode::Check))
        );
        assert_eq!(parse(&["help"]), Ok(Command::Help));
        assert_eq!(parse(&["-h"]), Ok(Command::Help));
        assert_eq!(parse(&["coverage"]), Ok(Command::Coverage));
        assert_eq!(parse(&["web"]), Ok(Command::Web));
    }

    #[test]
    fn parses_firmware_feature_forms() {
        assert_eq!(
            parse(&["firmware"]),
            Ok(Command::Firmware(FirmwareFeatures::Default))
        );
        assert_eq!(
            parse(&["firmware", "--features", "event-injection"]),
            Ok(Command::Firmware(FirmwareFeatures::EventInjection))
        );
        assert_eq!(
            parse(&["firmware", "--features=event-injection"]),
            Ok(Command::Firmware(FirmwareFeatures::EventInjection))
        );
        assert_eq!(FirmwareFeatures::Default.cargo_features(), None);
        assert_eq!(
            FirmwareFeatures::EventInjection.cargo_features(),
            Some("event-injection")
        );
    }

    #[test]
    fn rejects_bad_firmware_and_web_arguments() {
        assert!(parse(&["firmware", "--features"]).is_err());
        assert!(parse(&["firmware", "--features", "bogus"]).is_err());
        assert!(parse(&["firmware", "--features=bogus"]).is_err());
        assert!(parse(&["firmware", "--release"]).is_err());
        assert!(parse(&["firmware", "--features", "event-injection", "x"]).is_err());
        assert!(parse(&["web", "--release"]).is_err());
        let msg = parse(&["firmware", "--features", "bogus"])
            .unwrap_err()
            .to_string();
        assert!(msg.contains("`bogus`"));
    }

    #[test]
    fn rejects_unknown_and_extra_arguments() {
        let empty: [&str; 0] = [];
        assert!(parse(&empty).is_err());
        assert!(parse(&["bogus"]).is_err());
        assert!(parse(&["coverage", "--check"]).is_err());
        assert!(parse(&["trace", "--chek"]).is_err());
        assert!(parse(&["trace", "--check", "x"]).is_err());
        assert!(parse(&["help", "x"]).is_err());
    }

    fn flash(ip: [u8; 4], mode: FlashMode) -> Result<Command, UsageError> {
        Ok(Command::Flash(FlashArgs {
            jlink_ip: Ipv4Addr::from(ip),
            mode,
        }))
    }

    #[test]
    fn parses_flash_forms() {
        let program = |features, rtt: Option<&str>| FlashMode::Program {
            features,
            rtt: rtt.map(PathBuf::from),
        };
        assert_eq!(
            parse(&["flash", "--jlink-ip", "192.168.1.50"]),
            flash([192, 168, 1, 50], program(FirmwareFeatures::Default, None))
        );
        assert_eq!(
            parse(&["flash", "--jlink-ip=10.0.0.2", "--identify-only"]),
            flash([10, 0, 0, 2], FlashMode::IdentifyOnly)
        );
        assert_eq!(
            parse(&[
                "flash",
                "--rtt",
                "rtt.log",
                "--features=event-injection",
                "--jlink-ip",
                "10.0.0.2",
            ]),
            flash(
                [10, 0, 0, 2],
                program(FirmwareFeatures::EventInjection, Some("rtt.log"))
            )
        );
        assert_eq!(parse(&["flash", "--help"]), Ok(Command::Help));
        assert!(
            parse(&["flash", "--jlink-ip", "bad", "-h"]).is_err(),
            "the address is validated as it is read"
        );
    }

    #[test]
    fn flash_requires_a_valid_jlink_ip() {
        let msg = parse(&["flash"]).unwrap_err().to_string();
        assert!(msg.contains("requires `--jlink-ip"));
        assert!(parse(&["flash", "--identify-only"]).is_err());
        assert!(parse(&["flash", "--jlink-ip"]).is_err());
        let msg = parse(&["flash", "--jlink-ip", "192.168.1.300"])
            .unwrap_err()
            .to_string();
        assert!(msg.contains("`192.168.1.300` is not an IPv4 address"));
        assert!(parse(&["flash", "--jlink-ip", "jlink.local"]).is_err());
        assert!(parse(&["flash", "--jlink-ip="]).is_err());
    }

    #[test]
    fn rejects_bad_flash_flags() {
        let ip = ["flash", "--jlink-ip", "10.0.0.2"];
        let with = |extra: &[&'static str]| {
            let args: Vec<&str> = ip.iter().chain(extra).copied().collect();
            parse(&args)
        };
        assert!(with(&["--identify-only", "--rtt", "x.log"]).is_err());
        assert!(with(&["--identify-only", "--features", "event-injection"]).is_err());
        assert!(with(&["--identify-only", "--identify-only"]).is_err());
        assert!(with(&["--identify-only=yes"]).is_err());
        assert!(with(&["--jlink-ip", "10.0.0.3"]).is_err());
        assert!(with(&["--features", "bogus"]).is_err());
        assert!(with(&["--features"]).is_err());
        assert!(with(&["--rtt"]).is_err());
        assert!(with(&["--rtt="]).is_err());
        assert!(with(&["--probe", "usb"]).is_err());
        assert!(with(&["extra"]).is_err());
    }

    #[test]
    fn error_message_names_the_argument_and_shows_usage() {
        let msg = parse(&["bogus"]).unwrap_err().to_string();
        assert!(msg.contains("`bogus`"));
        assert!(msg.contains("usage: cargo xtask"));
    }
}
