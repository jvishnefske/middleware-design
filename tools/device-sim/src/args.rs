//! Command-line parsing for `device-sim`, with std only.
//!
//! ```text
//! device-sim [--addr <ip:port>] [--decimate <n>] [--allow-origin <origin>]... [--help]
//! ```
//!
//! - `--addr`: listen address, default [`DEFAULT_ADDR`].
//! - `--decimate`: send telemetry every n-th 10 ms tick, n >= 1, default
//!   [`DEFAULT_DECIMATE`].
//! - `--allow-origin`: add one browser origin (for example
//!   `http://127.0.0.1:3000`) to the allowlist; repeatable. The defaults in
//!   [`DEFAULT_ORIGINS`] are always allowed.
//!
//! Parsing is a pure function from the argument list to a [`Command`].
//!
//! # Traceability
//! - REQ-LNK-023: allowed origins are configuration
//! - REQ-LNK-034: listen address defaults to localhost

use std::fmt;
use std::net::SocketAddr;
use std::num::NonZeroU32;

use middleware_device::FirmwareVersion;

/// Default listen address.
pub const DEFAULT_ADDR: &str = "127.0.0.1:8765";

/// Default telemetry decimation (20 Hz at a 100 Hz tick).
pub const DEFAULT_DECIMATE: u32 = 5;

/// Origins always allowed: the frontend dev server's default addresses.
pub const DEFAULT_ORIGINS: [&str; 2] = ["http://127.0.0.1:8080", "http://localhost:8080"];

/// Largest number of concurrent sessions.
pub const MAX_SESSIONS: usize = 4;

/// Usage text printed for `--help` and after an argument error.
pub const USAGE: &str =
    "usage: device-sim [--addr <ip:port>] [--decimate <n>] [--allow-origin <origin>]... [--help]";

/// Simulator configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Address `main` binds.
    pub addr: SocketAddr,
    /// Telemetry is sent every `decimate`-th tick.
    pub decimate: NonZeroU32,
    /// Exact `Origin` values accepted from browsers.
    pub allowed_origins: Vec<String>,
    /// Version reported in `Hello`.
    pub fw: FirmwareVersion,
    /// Concurrent session cap.
    pub max_sessions: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            addr: SocketAddr::from(([127, 0, 0, 1], 8765)),
            decimate: NonZeroU32::MIN.saturating_add(DEFAULT_DECIMATE - 1),
            allowed_origins: DEFAULT_ORIGINS.iter().map(|o| (*o).to_owned()).collect(),
            fw: firmware_version(env!("CARGO_PKG_VERSION")).unwrap_or(FALLBACK_VERSION),
            max_sessions: MAX_SESSIONS,
        }
    }
}

impl Config {
    /// The allowlist in the form `check_origin` takes.
    pub fn origin_list(&self) -> Vec<&[u8]> {
        self.allowed_origins.iter().map(|o| o.as_bytes()).collect()
    }
}

/// Version used if the package version is not `major.minor.patch`.
pub const FALLBACK_VERSION: FirmwareVersion = FirmwareVersion {
    major: 0,
    minor: 1,
    patch: 0,
};

/// Parses `major.minor.patch` (each a `u16`; anything after a `-` or `+`
/// in the patch is ignored).
pub fn firmware_version(text: &str) -> Option<FirmwareVersion> {
    let mut parts = text.splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_text = parts.next()?;
    let patch = patch_text
        .split(['-', '+'])
        .next()
        .unwrap_or(patch_text)
        .parse()
        .ok()?;
    Some(FirmwareVersion {
        major,
        minor,
        patch,
    })
}

/// What `main` should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Serve with this configuration.
    Run(Config),
    /// Print [`USAGE`] and exit.
    Help,
}

/// Argument errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgError {
    /// A flag was given without its value.
    MissingValue(&'static str),
    /// A flag's value could not be parsed.
    InvalidValue(&'static str, String),
    /// An unrecognised argument.
    Unknown(String),
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgError::MissingValue(flag) => write!(f, "{flag} needs a value"),
            ArgError::InvalidValue(flag, v) => write!(f, "invalid value for {flag}: {v}"),
            ArgError::Unknown(a) => write!(f, "unknown argument: {a}"),
        }
    }
}

impl std::error::Error for ArgError {}

/// Parses the arguments after the program name.
///
/// # Errors
/// [`ArgError`] for an unknown flag, a missing value, an unparsable
/// address, a decimation of 0 or not a number, or an empty origin.
pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Command, ArgError> {
    let mut cfg = Config::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--addr" => {
                let v = args.next().ok_or(ArgError::MissingValue("--addr"))?;
                cfg.addr = v
                    .parse()
                    .map_err(|_| ArgError::InvalidValue("--addr", v.clone()))?;
            }
            "--decimate" => {
                let v = args.next().ok_or(ArgError::MissingValue("--decimate"))?;
                cfg.decimate = v
                    .parse()
                    .map_err(|_| ArgError::InvalidValue("--decimate", v.clone()))?;
            }
            "--allow-origin" => {
                let v = args
                    .next()
                    .ok_or(ArgError::MissingValue("--allow-origin"))?;
                if v.is_empty() || v.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(ArgError::InvalidValue("--allow-origin", v));
                }
                cfg.allowed_origins.push(v);
            }
            _ => return Err(ArgError::Unknown(arg)),
        }
    }
    Ok(Command::Run(cfg))
}
