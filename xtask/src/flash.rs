//! Pure core of `cargo xtask flash`: flashing the RP2040 firmware through a
//! SEGGER J-Link PRO reached over IP with `JLinkExe` (probe-rs cannot drive
//! a J-Link over IP).
//!
//! Nothing here performs I/O. The shell in `main.rs` writes the command-file
//! text built here to a temporary file, runs `JLinkExe` with
//! [`jlink_exe_args`], and hands its standard output back to
//! [`parse_identify_output`] or [`check_flash_output`]:
//!
//! - [`identify_command_file`] connects, halts, reads the 32-bit SYSINFO
//!   `CHIP_ID` register at [`CHIP_ID_ADDR`] with `mem32`, resumes with `g` and
//!   exits with `qc`. It writes nothing to the target.
//! - [`flash_command_file`] resets (`r`), programs the ELF (`loadfile`),
//!   resets again, starts the core (`g`) and exits (`qc`).
//! - [`ChipId`] decodes `CHIP_ID`: bits `[11:0]` MANUFACTURER, bits `[27:12]`
//!   PART and bits `[31:28]` REVISION. [`ChipId::is_rp2040`] requires
//!   MANUFACTURER `0x927` and PART `0x0002`; flash mode refuses any other
//!   chip.
//! - [`find_failure`] scans `JLinkExe` output for failure indicators. A probe
//!   held by another J-Link session ("in use") is reported as the distinct
//!   [`JLinkFailure::ProbeInUse`]; "Cannot connect", "Could not open" and any
//!   line containing "error" or "failed" (case-insensitive) are failures too.
//! - [`rtt_logger_args`] are the arguments for `JLinkRTTLogger`, which the
//!   shell runs in the foreground after a successful flash when `--rtt` is
//!   given. The logged channel-0 bytes are raw defmt frames; decoding them
//!   needs `defmt-print` with the firmware ELF.
//!
//! `JLinkExe` prints a `mem32` result as `<ADDR> = <VALUE>` in hexadecimal
//! without a `0x` prefix (for example `40000000 = 20000927`). The parser
//! accepts any spacing around `=`, either letter case, an optional `0x`
//! prefix and a leading `J-Link>` prompt on the same line.

use std::ffi::OsString;
use std::fmt;
use std::net::Ipv4Addr;
use std::path::Path;

/// `JLinkExe` executable name, looked up on `PATH`.
pub const JLINK_EXE: &str = "JLinkExe";

/// `JLinkRTTLogger` executable name, looked up on `PATH`.
pub const JLINK_RTT_LOGGER: &str = "JLinkRTTLogger";

/// J-Link device name of the RP2040's first Cortex-M0+ core.
pub const DEVICE: &str = "RP2040_M0_0";

/// Debug interface.
pub const INTERFACE: &str = "SWD";

/// SWD clock in kHz.
pub const SPEED_KHZ: &str = "4000";

/// Address of the RP2040 SYSINFO `CHIP_ID` register.
pub const CHIP_ID_ADDR: u32 = 0x4000_0000;

/// JEP106-derived MANUFACTURER field of Raspberry Pi silicon.
pub const RP2040_MANUFACTURER: u32 = 0x927;

/// PART field of the RP2040.
pub const RP2040_PART: u32 = 0x0002;

/// A decoded SYSINFO `CHIP_ID` register value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipId(u32);

impl ChipId {
    /// Wraps a raw register value.
    pub fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw 32-bit value.
    pub fn raw(self) -> u32 {
        self.0
    }

    /// Bits `[11:0]`.
    pub fn manufacturer(self) -> u32 {
        self.0 & 0xFFF
    }

    /// Bits `[27:12]`.
    pub fn part(self) -> u32 {
        (self.0 >> 12) & 0xFFFF
    }

    /// Bits `[31:28]`.
    pub fn revision(self) -> u32 {
        self.0 >> 28
    }

    /// Whether MANUFACTURER and PART identify an RP2040 (any revision).
    pub fn is_rp2040(self) -> bool {
        self.manufacturer() == RP2040_MANUFACTURER && self.part() == RP2040_PART
    }
}

impl fmt::Display for ChipId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CHIP_ID 0x{:08X}: manufacturer 0x{:03X}, part 0x{:04X}, revision {}{}",
            self.raw(),
            self.manufacturer(),
            self.part(),
            self.revision(),
            if self.is_rp2040() {
                " (RP2040)"
            } else {
                " (not an RP2040)"
            }
        )
    }
}

/// A failure reported in `JLinkExe` output, or the absence of the expected
/// result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JLinkFailure {
    /// The probe is held by another session (another `JLinkExe`, a GDB
    /// server, an IDE).
    ProbeInUse(String),
    /// The probe or the target could not be reached or opened.
    CannotConnect(String),
    /// Any other line reporting an error or failure.
    Error(String),
    /// No `mem32` result line for [`CHIP_ID_ADDR`] in identify output.
    NoChipId,
}

impl fmt::Display for JLinkFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProbeInUse(line) => write!(
                f,
                "J-Link probe is in use by another session \
                 (close other J-Link tools and retry): {line}"
            ),
            Self::CannotConnect(line) => {
                write!(f, "cannot connect to the J-Link or the target: {line}")
            }
            Self::Error(line) => write!(f, "JLinkExe reported an error: {line}"),
            Self::NoChipId => write!(
                f,
                "JLinkExe output has no `mem32` result for 0x{CHIP_ID_ADDR:08X}"
            ),
        }
    }
}

/// A firmware path that cannot be written into a command file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeCommandPath(pub String);

impl fmt::Display for UnsafeCommandPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "path `{}` cannot be used in a J-Link command file \
             (it is not UTF-8 or contains a line break or `\"`)",
            self.0
        )
    }
}

/// Command file for identify mode: connect, halt, read `CHIP_ID`, resume,
/// exit. Writes nothing to the target.
pub fn identify_command_file() -> String {
    format!("connect\nh\nmem32 0x{CHIP_ID_ADDR:08X} 1\ng\nqc\n")
}

/// Command file for flash mode: reset, program `elf`, reset, go, exit.
///
/// The path is written in double quotes. A path that is not UTF-8 or
/// contains a line break or `"` is rejected, since it would change the
/// command file's meaning.
pub fn flash_command_file(elf: &Path) -> Result<String, UnsafeCommandPath> {
    let text = elf
        .to_str()
        .ok_or_else(|| UnsafeCommandPath(elf.to_string_lossy().into_owned()))?;
    if text.contains(['\n', '\r', '"']) {
        return Err(UnsafeCommandPath(text.to_owned()));
    }
    Ok(format!("r\nloadfile \"{text}\"\nr\ng\nqc\n"))
}

/// Arguments for `JLinkExe` running `command_file` on the probe at `ip`.
pub fn jlink_exe_args(ip: Ipv4Addr, command_file: &Path) -> Vec<OsString> {
    let fixed = [
        "-nogui",
        "1",
        "-ip",
        &ip.to_string(),
        "-device",
        DEVICE,
        "-if",
        INTERFACE,
        "-speed",
        SPEED_KHZ,
        "-autoconnect",
        "1",
        "-CommandFile",
    ]
    .map(OsString::from);
    fixed
        .into_iter()
        .chain([command_file.as_os_str().to_owned()])
        .collect()
}

/// Arguments for `JLinkRTTLogger` logging RTT channel 0 of the target behind
/// the probe at `ip` into `out`.
pub fn rtt_logger_args(ip: Ipv4Addr, out: &Path) -> Vec<OsString> {
    let fixed = [
        "-ip",
        &ip.to_string(),
        "-Device",
        DEVICE,
        "-If",
        INTERFACE,
        "-Speed",
        SPEED_KHZ,
        "-RTTChannel",
        "0",
    ]
    .map(OsString::from);
    fixed
        .into_iter()
        .chain([out.as_os_str().to_owned()])
        .collect()
}

/// The first failure indicator in `output`, if any. A probe-in-use line wins
/// over every other indicator, wherever it appears.
pub fn find_failure(output: &str) -> Option<JLinkFailure> {
    let lines = || output.lines().map(str::trim);
    let lower = |line: &str| line.to_ascii_lowercase();
    if let Some(line) = lines().find(|l| lower(l).contains("in use")) {
        return Some(JLinkFailure::ProbeInUse(line.to_owned()));
    }
    lines().find_map(|line| {
        let l = lower(line);
        if l.contains("cannot connect") || l.contains("could not open") {
            Some(JLinkFailure::CannotConnect(line.to_owned()))
        } else if l.contains("error") || l.contains("failed") {
            Some(JLinkFailure::Error(line.to_owned()))
        } else {
            None
        }
    })
}

/// Result of a flash run: `Ok` unless [`find_failure`] finds an indicator.
pub fn check_flash_output(output: &str) -> Result<(), JLinkFailure> {
    find_failure(output).map_or(Ok(()), Err)
}

/// The `CHIP_ID` read by an identify run. Failure indicators take precedence
/// over a result line.
pub fn parse_identify_output(output: &str) -> Result<ChipId, JLinkFailure> {
    if let Some(failure) = find_failure(output) {
        return Err(failure);
    }
    output
        .lines()
        .find_map(|line| mem32_value(line, CHIP_ID_ADDR))
        .map(ChipId::new)
        .ok_or(JLinkFailure::NoChipId)
}

/// The first value of a `mem32` result line for `addr`, if `line` is one.
fn mem32_value(line: &str, addr: u32) -> Option<u32> {
    let (left, right) = line.split_once('=')?;
    let left_addr = left.split_whitespace().last()?;
    let left_addr = left_addr.rsplit('>').next()?;
    if parse_hex(left_addr)? != addr {
        return None;
    }
    parse_hex(right.split_whitespace().next()?)
}

/// Parses 1-8 hexadecimal digits with an optional `0x`/`0X` prefix.
fn parse_hex(text: &str) -> Option<u32> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let valid = (1..=8).contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_hexdigit());
    if valid {
        u32::from_str_radix(digits, 16).ok()
    } else {
        None
    }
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
    use std::path::PathBuf;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 50);

    #[test]
    fn identify_command_file_reads_chip_id_and_writes_nothing() {
        assert_eq!(
            identify_command_file(),
            "connect\nh\nmem32 0x40000000 1\ng\nqc\n"
        );
        let text = identify_command_file();
        for write_cmd in ["loadfile", "w1", "w2", "w4", "erase", "r\n"] {
            assert!(!text.contains(write_cmd), "{write_cmd}");
        }
    }

    #[test]
    fn flash_command_file_resets_loads_and_runs() {
        let elf = PathBuf::from("/ws/firmware/target/thumbv6m-none-eabi/release/fw");
        assert_eq!(
            flash_command_file(&elf),
            Ok(
                "r\nloadfile \"/ws/firmware/target/thumbv6m-none-eabi/release/fw\"\nr\ng\nqc\n"
                    .to_owned()
            )
        );
        assert_eq!(
            flash_command_file(Path::new("/a b/fw")),
            Ok("r\nloadfile \"/a b/fw\"\nr\ng\nqc\n".to_owned())
        );
    }

    #[test]
    fn flash_command_file_rejects_injecting_paths() {
        assert!(flash_command_file(Path::new("/x\nerase")).is_err());
        assert!(flash_command_file(Path::new("/x\r\nerase")).is_err());
        assert!(flash_command_file(Path::new("/x\"y")).is_err());
    }

    #[test]
    fn jlink_exe_args_match_documented_invocation() {
        let args = jlink_exe_args(IP, Path::new("/tmp/cmd.jlink"));
        let expected = [
            "-nogui",
            "1",
            "-ip",
            "192.168.1.50",
            "-device",
            "RP2040_M0_0",
            "-if",
            "SWD",
            "-speed",
            "4000",
            "-autoconnect",
            "1",
            "-CommandFile",
            "/tmp/cmd.jlink",
        ]
        .map(OsString::from);
        assert_eq!(args, expected);
    }

    #[test]
    fn rtt_logger_args_match_documented_invocation() {
        let args = rtt_logger_args(IP, Path::new("rtt.log"));
        let expected = [
            "-ip",
            "192.168.1.50",
            "-Device",
            "RP2040_M0_0",
            "-If",
            "SWD",
            "-Speed",
            "4000",
            "-RTTChannel",
            "0",
            "rtt.log",
        ]
        .map(OsString::from);
        assert_eq!(args, expected);
    }

    #[test]
    fn decodes_rp2040_chip_id() {
        let id = ChipId::new(0x2000_2927);
        assert_eq!(id.manufacturer(), 0x927);
        assert_eq!(id.part(), 0x0002);
        assert_eq!(id.revision(), 2);
        assert!(id.is_rp2040());
        assert_eq!(
            id.to_string(),
            "CHIP_ID 0x20002927: manufacturer 0x927, part 0x0002, revision 2 (RP2040)"
        );
        assert!(ChipId::new(0x1000_2927).is_rp2040());
    }

    #[test]
    fn rejects_wrong_manufacturer_or_part() {
        let wrong_mfr = ChipId::new(0x2000_2477);
        assert_eq!(wrong_mfr.manufacturer(), 0x477);
        assert!(!wrong_mfr.is_rp2040());
        let wrong_part = ChipId::new(0x2000_4927);
        assert_eq!(wrong_part.part(), 0x0004);
        assert!(!wrong_part.is_rp2040());
        assert!(wrong_part.to_string().ends_with("(not an RP2040)"));
    }

    #[test]
    fn parses_mem32_line_tolerantly() {
        let out = "SEGGER J-Link Commander V9.94\n\
                   Cortex-M0 identified.\n\
                   J-Link>mem32 0x40000000 1\n\
                   40000000 = 20002927 \n\
                   J-Link>g\n";
        assert_eq!(parse_identify_output(out), Ok(ChipId::new(0x2000_2927)));
        for line in [
            "40000000=20002927",
            "  0x40000000   =   0x20002927",
            "40000000 = 20002927 ",
            "J-Link>40000000 = 20002927",
        ] {
            assert_eq!(
                parse_identify_output(line),
                Ok(ChipId::new(0x2000_2927)),
                "{line}"
            );
        }
        assert_eq!(
            parse_identify_output("40000000 = 2000a927"),
            Ok(ChipId::new(0x2000_A927))
        );
    }

    #[test]
    fn identify_output_without_result_is_no_chip_id() {
        assert_eq!(parse_identify_output(""), Err(JLinkFailure::NoChipId));
        assert_eq!(
            parse_identify_output("40000004 = 20002927\nJ-Link>mem32 0x40000000 1\n"),
            Err(JLinkFailure::NoChipId)
        );
        assert_eq!(
            parse_identify_output("40000000 = zz"),
            Err(JLinkFailure::NoChipId)
        );
        assert_eq!(
            parse_identify_output("40000000 = 123456789"),
            Err(JLinkFailure::NoChipId)
        );
    }

    #[test]
    fn detects_probe_in_use_distinctly() {
        let out = "Connecting to J-Link via IP...FAILED: J-Link is in use by another process\n";
        let failure = parse_identify_output(out).unwrap_err();
        assert!(matches!(failure, JLinkFailure::ProbeInUse(_)));
        assert!(failure.to_string().contains("in use by another session"));
        assert!(matches!(
            check_flash_output(&format!("40000000 = 20002927\n{out}")),
            Err(JLinkFailure::ProbeInUse(_))
        ));
    }

    #[test]
    fn detects_connection_and_error_lines() {
        assert!(matches!(
            parse_identify_output(
                "Connecting to J-Link via IP...FAILED: Cannot connect to J-Link."
            ),
            Err(JLinkFailure::CannotConnect(_))
        ));
        assert!(matches!(
            check_flash_output("Could not open J-Link."),
            Err(JLinkFailure::CannotConnect(_))
        ));
        assert!(matches!(
            check_flash_output("****** Error: Failed to download RAMCode."),
            Err(JLinkFailure::Error(_))
        ));
        assert!(matches!(
            check_flash_output("ERROR while programming flash"),
            Err(JLinkFailure::Error(_))
        ));
        assert!(matches!(
            parse_identify_output("Cannot connect to target.\n40000000 = 20002927"),
            Err(JLinkFailure::CannotConnect(_))
        ));
    }

    #[test]
    fn clean_flash_output_is_ok() {
        let out = "Connecting to J-Link via IP...O.K.\n\
                   Device \"RP2040_M0_0\" selected.\n\
                   Downloading file [fw]...\n\
                   O.K.\n\
                   Script processing completed.\n";
        assert_eq!(check_flash_output(out), Ok(()));
    }
}
