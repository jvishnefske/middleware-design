//! Requirements-based tests of `device-sim` argument parsing.
//!
//! # Traceability
//! - REQ-LNK-023: allowed origins are configuration, and malformed origins
//!   are refused
//! - REQ-LNK-034: listen address defaults to localhost

// Test code: a panic is a test failure, which is the intended reporting mechanism.
#![cfg_attr(test, allow(clippy::panic))]

use device_sim::args::{
    firmware_version, parse_args, ArgError, Command, Config, DEFAULT_ADDR, DEFAULT_DECIMATE,
    DEFAULT_ORIGINS, MAX_SESSIONS,
};
use middleware_device::FirmwareVersion;

fn parse(args: &[&str]) -> Result<Command, ArgError> {
    parse_args(args.iter().map(|s| (*s).to_owned()))
}

/// The configuration a successful parse runs with; any other outcome is
/// returned as the error message.
fn run(args: &[&str]) -> Result<Config, String> {
    match parse(args) {
        Ok(Command::Run(cfg)) => Ok(cfg),
        other => Err(format!("expected Run, got {other:?}")),
    }
}

/// Defaults: localhost:8765, decimate 5, the two dev-server origins,
/// the package version.
/// Verifies: REQ-LNK-023, REQ-LNK-034
#[test]
fn defaults() {
    let cfg = run(&[]);
    assert_eq!(cfg, Ok(Config::default()));
    let cfg = Config::default();
    assert_eq!(cfg.addr.to_string(), DEFAULT_ADDR);
    assert!(cfg.addr.ip().is_loopback());
    assert_eq!(cfg.decimate.get(), DEFAULT_DECIMATE);
    assert_eq!(cfg.allowed_origins, DEFAULT_ORIGINS);
    assert_eq!(Some(cfg.fw), firmware_version(env!("CARGO_PKG_VERSION")));
    assert_eq!(cfg.max_sessions, MAX_SESSIONS);
    assert_eq!(
        cfg.origin_list(),
        [&b"http://127.0.0.1:8080"[..], &b"http://localhost:8080"[..]]
    );
}

/// Flags override defaults; `--allow-origin` is repeatable and additive;
/// `--help` and `-h` ask for usage wherever they appear.
/// Verifies: REQ-LNK-023
#[test]
fn flags() {
    let cfg = run(&[
        "--addr",
        "127.0.0.1:9000",
        "--decimate",
        "1",
        "--allow-origin",
        "http://a:1",
        "--allow-origin",
        "http://b:2",
    ])
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.addr.port(), 9000);
    assert_eq!(cfg.decimate.get(), 1);
    assert_eq!(
        cfg.allowed_origins,
        [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://a:1",
            "http://b:2"
        ]
    );
    assert_eq!(parse(&["--help"]), Ok(Command::Help));
    assert_eq!(parse(&["-h"]), Ok(Command::Help));
    assert_eq!(parse(&["--decimate", "2", "-h"]), Ok(Command::Help));
}

/// Every flag reports a missing value; numbers and addresses must parse;
/// decimation 0 is refused; unknown arguments are reported verbatim.
/// Verifies: REQ-LNK-034
#[test]
fn value_errors() {
    for flag in ["--addr", "--decimate", "--allow-origin"] {
        assert!(matches!(parse(&[flag]), Err(ArgError::MissingValue(f)) if f == flag));
    }
    assert_eq!(
        parse(&["--decimate", "0"]),
        Err(ArgError::InvalidValue("--decimate", "0".to_owned()))
    );
    assert_eq!(
        parse(&["--decimate", "x"]),
        Err(ArgError::InvalidValue("--decimate", "x".to_owned()))
    );
    assert_eq!(
        parse(&["--addr", "nope"]),
        Err(ArgError::InvalidValue("--addr", "nope".to_owned()))
    );
    assert_eq!(parse(&["-x"]), Err(ArgError::Unknown("-x".to_owned())));
}

/// An allowed origin must be non-empty and free of whitespace and control
/// characters (each checked on its own), since it is compared byte for
/// byte with the request's `Origin` header.
/// Verifies: REQ-LNK-023
#[test]
fn malformed_origins_refused() {
    for bad in ["", "a b", "http://a\u{7f}", "http://a\u{1}:1"] {
        assert_eq!(
            parse(&["--allow-origin", bad]),
            Err(ArgError::InvalidValue("--allow-origin", bad.to_owned())),
            "{bad:?}"
        );
    }
    assert!(run(&["--allow-origin", "x"]).is_ok());
}

/// Error messages name the flag and the offending value.
/// Verifies: REQ-LNK-034
#[test]
fn error_messages() {
    assert_eq!(
        ArgError::MissingValue("--addr").to_string(),
        "--addr needs a value"
    );
    assert_eq!(
        ArgError::InvalidValue("--decimate", "0".to_owned()).to_string(),
        "invalid value for --decimate: 0"
    );
    assert_eq!(
        ArgError::Unknown("-x".to_owned()).to_string(),
        "unknown argument: -x"
    );
}

/// `major.minor.patch` parses with any pre-release or build suffix on the
/// patch; anything shorter or non-numeric does not.
/// Verifies: REQ-LNK-034
#[test]
fn version_parsing() {
    let v123 = Some(FirmwareVersion {
        major: 1,
        minor: 2,
        patch: 3,
    });
    assert_eq!(firmware_version("1.2.3-rc.1"), v123);
    assert_eq!(firmware_version("1.2.3+build"), v123);
    assert_eq!(firmware_version("1.2.3"), v123);
    assert_eq!(firmware_version("1.2"), None);
    assert_eq!(firmware_version("x.2.3"), None);
    assert_eq!(firmware_version("1.x.3"), None);
    assert_eq!(firmware_version("1.2.x"), None);
}
