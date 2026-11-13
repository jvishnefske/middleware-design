//! Tests of the `device-sim` binary itself: exit codes and messages for
//! `--help`, bad arguments and an address already in use, and a served
//! session from the real executable on an ephemeral localhost port.
//!
//! Only `127.0.0.1` sockets created here are used. Every wait is bounded,
//! and the served process is killed when the test ends.
//!
//! # Traceability
//! - REQ-LNK-034: the simulator binary serves the link over a real
//!   WebSocket on localhost

// Test code: a panic is a test failure, which is the intended reporting mechanism.
#![cfg_attr(
    test,
    allow(clippy::expect_used, clippy::panic, clippy::indexing_slicing)
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use device_sim::args::USAGE;
use middleware_link::protocol::LinkMessage;
use middleware_link::transport::decode_ws_message;
use middleware_link::ws::handshake::{parse_upgrade_response, write_upgrade_request};
use middleware_link::ws::{decode_frame, Parse, Role, WebSocketKey};

const BIN: &str = env!("CARGO_BIN_EXE_device-sim");
const DEADLINE: Duration = Duration::from_secs(10);

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("run device-sim")
}

/// Kills the child when dropped, so a failing assertion cannot leak it.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `--help` prints the usage on stdout and exits 0.
/// Verifies: REQ-LNK-034
#[test]
fn help_prints_usage() {
    let out = run(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), USAGE);
}

/// A bad argument is reported with the usage on stderr, exit code 2.
/// Verifies: REQ-LNK-034
#[test]
fn bad_argument_exits_2() {
    let out = run(&["--decimate", "0"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.starts_with("device-sim: invalid value for --decimate: 0\n"),
        "{err}"
    );
    assert!(err.contains(USAGE), "{err}");
    assert!(out.stdout.is_empty());
}

/// An address that cannot be bound (here one this test holds) is reported
/// and the process exits 1 without serving.
/// Verifies: REQ-LNK-034
#[test]
fn address_in_use_exits_1() {
    let held = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = held.local_addr().expect("local addr").to_string();
    let out = run(&["--addr", &addr]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.starts_with(&format!("device-sim: cannot listen on {addr}: ")),
        "{err}"
    );
    assert!(out.stdout.is_empty());
}

/// Started on an ephemeral port, the binary prints the bound `ws://` URL
/// and the allowlist (including `--allow-origin`), and a client connecting
/// there receives a Hello.
/// Verifies: REQ-LNK-034
#[test]
fn serves_hello_on_printed_address() {
    let child = Command::new(BIN)
        .args(["--addr", "127.0.0.1:0", "--allow-origin", "http://x:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn device-sim");
    let mut running = Running(child);
    let stdout = running.0.stdout.take().expect("piped stdout");
    let mut lines = BufReader::new(stdout).lines();
    let first = lines.next().expect("listening line").expect("utf-8");
    let url = first
        .strip_prefix("device-sim listening on ws://")
        .expect("listening line format");
    let addr = url.strip_suffix("/ws").expect("ws path").to_owned();
    assert!(addr.starts_with("127.0.0.1:"), "{addr}");
    let second = lines.next().expect("origins line").expect("utf-8");
    assert_eq!(
        second,
        "allowed origins: http://127.0.0.1:8080, http://localhost:8080, http://x:1"
    );

    let mut stream = TcpStream::connect(&addr).expect("connect to printed address");
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("timeout");
    let key = WebSocketKey::from_nonce([6; 16]);
    let mut req = [0u8; 512];
    let n = write_upgrade_request(&addr, "/ws", &key, &mut req).expect("request fits");
    stream.write_all(&req[..n]).expect("send upgrade");

    let deadline = Instant::now() + DEADLINE;
    let mut buf = Vec::new();
    let mut handshaken = false;
    loop {
        assert!(Instant::now() < deadline, "no Hello before the deadline");
        if !handshaken {
            if let Parse::Complete { consumed, .. } =
                parse_upgrade_response(&buf, &key).expect("valid 101")
            {
                buf.drain(..consumed);
                handshaken = true;
            }
        }
        if handshaken {
            if let Parse::Complete { value, .. } =
                decode_frame(&mut buf, Role::Client, 1024).expect("valid frame")
            {
                let (_, msg) = decode_ws_message(&value).expect("link frame");
                assert!(matches!(msg, LinkMessage::Hello(_)), "{msg:?}");
                return;
            }
        }
        let mut chunk = [0u8; 512];
        match stream.read(&mut chunk) {
            Ok(0) => panic!("server closed"),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => {}
        }
    }
}
