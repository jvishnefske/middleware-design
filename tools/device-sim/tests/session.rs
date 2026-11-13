//! Requirements-based tests of the simulator's pure session core: the
//! handshake decision, client frame classification, the per-session state
//! machine, frame encoding, and the tick-schedule and I/O-error decisions
//! the socket shell delegates to it.
//!
//! # Traceability
//! - REQ-LNK-023: Origin check before the 101 reply
//! - REQ-LNK-034: link session over WebSocket

// Test code: a panic is a test failure, which is the intended reporting mechanism.
#![cfg_attr(
    test,
    allow(clippy::expect_used, clippy::panic, clippy::indexing_slicing)
)]

use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use device_sim::session::{
    classify, drain_frames, encode, handshake, is_read_timeout, is_transient_accept_error,
    next_tick, read_wait, Handshake, Incoming, Outgoing, Rejection, Session, HEARTBEAT_TICKS,
    INJECT_QUEUE, MAX_CLIENT_PAYLOAD, MIN_WAIT, TICK,
};
use middleware_device::attitude_control::{SystemEvent, SystemState};
use middleware_device::{DeviceState, FirmwareVersion};
use middleware_link::protocol::{AckStatus, Heartbeat, InjectEvent, LinkMessage};
use middleware_link::transport::{
    decode_ws_message, encode_ws_message, TransportError, MAX_WS_MESSAGE_LEN,
};
use middleware_link::ws::frame::{encode_frame, FrameHead, Opcode};
use middleware_link::ws::handshake::{write_upgrade_request, MAX_HANDSHAKE_LEN};
use middleware_link::ws::{decode_frame, HandshakeError, Parse, Role, WebSocketKey};

const ORIGINS: [&[u8]; 1] = [b"http://localhost:8080"];
const MASK: [u8; 4] = [9, 8, 7, 6];

fn request(path: &str, origin: Option<&str>) -> Vec<u8> {
    let key = WebSocketKey::from_nonce([7; 16]);
    let mut buf = [0u8; 512];
    let n = write_upgrade_request("127.0.0.1", path, &key, &mut buf).expect("fits");
    let mut text = buf[..n - 2].to_vec();
    if let Some(o) = origin {
        text.extend_from_slice(format!("Origin: {o}\r\n").as_bytes());
    }
    text.extend_from_slice(b"\r\n");
    text
}

fn five() -> NonZeroU32 {
    NonZeroU32::new(5).expect("nonzero")
}

fn inject(seq: u16) -> Incoming {
    Incoming::Link(LinkMessage::InjectEvent(InjectEvent {
        seq,
        machine: 0,
        event: u16::from(SystemEvent::Start.to_repr()),
    }))
}

/// One masked client frame carrying `payload`.
fn client_frame(opcode: Opcode, payload: &[u8]) -> Vec<u8> {
    let mut out = [0u8; 256];
    let n = encode_frame(FrameHead::client(opcode, MASK), payload, &mut out).expect("encode");
    out[..n].to_vec()
}

/// Decodes `bytes` (as the client would) and classifies the frame.
fn classify_bytes(bytes: &[u8]) -> Incoming {
    let mut buf = bytes.to_vec();
    match decode_frame(&mut buf, Role::Server, MAX_CLIENT_PAYLOAD) {
        Ok(Parse::Complete { value, .. }) => classify(&value),
        other => panic!("not one complete frame: {other:?}"),
    }
}

/// Handshake decisions: incomplete, 101 with consumed length for no
/// Origin and for an allowed one, 403 for another origin, 404 for
/// another path, 400 for garbage.
/// Verifies: REQ-LNK-023, REQ-LNK-034
#[test]
fn handshake_decisions() {
    let ok = request("/ws", None);
    assert_eq!(handshake(&ok[..10], &ORIGINS), Handshake::Incomplete);
    let mut with_tail = ok.clone();
    with_tail.extend_from_slice(&[0x82, 0x80]);
    match handshake(&with_tail, &ORIGINS) {
        Handshake::Accept { response, consumed } => {
            assert!(response.starts_with(b"HTTP/1.1 101 "));
            assert_eq!(consumed, ok.len());
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        handshake(&request("/ws", Some("http://localhost:8080")), &ORIGINS),
        Handshake::Accept { .. }
    ));
    match handshake(&request("/ws", Some("http://evil.example")), &ORIGINS) {
        Handshake::Reject { response, reason } => {
            assert_eq!(reason, Rejection::ForbiddenOrigin);
            assert!(response.starts_with(b"HTTP/1.1 403 Forbidden\r\n"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        handshake(&request("/other", None), &ORIGINS),
        Handshake::Reject {
            reason: Rejection::NotFound,
            ..
        }
    ));
    assert!(matches!(
        handshake(b"POST / HTTP/1.1\r\n\r\n", &ORIGINS),
        Handshake::Reject {
            reason: Rejection::BadRequest(_),
            ..
        }
    ));
}

/// The path is compared without its query string, so `/ws?x=1` is served
/// and `/wsx` is not.
/// Verifies: REQ-LNK-034
#[test]
fn handshake_path_ignores_query() {
    assert!(matches!(
        handshake(&request("/ws?token=1", None), &ORIGINS),
        Handshake::Accept { .. }
    ));
    assert!(matches!(
        handshake(&request("/wsx", None), &ORIGINS),
        Handshake::Reject {
            reason: Rejection::NotFound,
            ..
        }
    ));
}

/// The handshake buffer is bounded: `MAX_HANDSHAKE_LEN` bytes without a
/// header terminator are refused with 400 (`TooLarge`) rather than read
/// further, and one byte fewer is still incomplete.
/// Verifies: REQ-LNK-034
#[test]
fn oversize_handshake_refused_at_limit() {
    let mut big = b"GET /ws HTTP/1.1\r\nX-Pad: ".to_vec();
    big.resize(MAX_HANDSHAKE_LEN - 1, b'a');
    assert_eq!(handshake(&big, &ORIGINS), Handshake::Incomplete);
    big.push(b'a');
    match handshake(&big, &ORIGINS) {
        Handshake::Reject { response, reason } => {
            assert_eq!(reason, Rejection::BadRequest(HandshakeError::TooLarge));
            assert!(response.starts_with(b"HTTP/1.1 400 Bad Request\r\n"));
        }
        other => panic!("{other:?}"),
    }
}

/// Every rejection is a complete, empty-bodied HTTP response that closes
/// the connection, with the documented status.
/// Verifies: REQ-LNK-023, REQ-LNK-034
#[test]
fn rejection_responses() {
    for (reason, status) in [
        (
            Rejection::BadRequest(HandshakeError::TooLarge),
            "400 Bad Request",
        ),
        (Rejection::NotFound, "404 Not Found"),
        (Rejection::ForbiddenOrigin, "403 Forbidden"),
        (Rejection::Busy, "503 Service Unavailable"),
    ] {
        let expected =
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert_eq!(reason.response(), expected.into_bytes(), "{reason:?}");
    }
}

/// Client frames: a binary link frame is a link message, a binary frame
/// that is not a link frame is invalid, Ping and Close keep their payload,
/// and text, pong and continuation frames are ignored.
/// Verifies: REQ-LNK-034
#[test]
fn classify_client_frames() {
    let msg = LinkMessage::Heartbeat(Heartbeat { uptime_ms: 5 });
    let mut wire = [0u8; MAX_WS_MESSAGE_LEN];
    let n = encode_ws_message(0, &msg, Some(MASK), &mut wire).expect("fits");
    assert_eq!(classify_bytes(&wire[..n]), Incoming::Link(msg));
    assert!(matches!(
        classify_bytes(&client_frame(Opcode::Binary, b"garbage")),
        Incoming::Invalid(_)
    ));
    assert_eq!(
        classify_bytes(&client_frame(Opcode::Ping, b"hi")),
        Incoming::Ping(b"hi".to_vec())
    );
    assert_eq!(
        classify_bytes(&client_frame(Opcode::Close, &[3, 232])),
        Incoming::Close(vec![3, 232])
    );
    assert_eq!(
        classify_bytes(&client_frame(Opcode::Text, b"t")),
        Incoming::Ignored
    );
    assert_eq!(
        classify_bytes(&client_frame(Opcode::Pong, b"p")),
        Incoming::Ignored
    );
}

/// A fresh session is at power-on with no ticks; ticks count up and the
/// device advances by `TICK` each.
/// Verifies: REQ-LNK-034
#[test]
fn session_starts_at_power_on() {
    let s = Session::new(five());
    assert_eq!(s.device(), &DeviceState::new());
    assert_eq!(s.ticks(), 0);
    assert_eq!(s.pending(), 0);
    assert!(!s.is_closed());
    let (s, _) = s.on_tick();
    let (s, _) = s.on_tick();
    assert_eq!(s.ticks(), 2);
    assert_eq!(s.device().elapsed_ms(), 2 * u64::from(TICK.0));
}

/// Telemetry every 5th tick, heartbeat every 100th, Ack first on the
/// tick that applied an injection.
/// Verifies: REQ-LNK-034
#[test]
fn tick_schedule() {
    let mut s = Session::new(five());
    let mut counts = [0usize; 3];
    for t in 1..=HEARTBEAT_TICKS {
        let (next, frames) = s.on_tick();
        s = next;
        let telemetry = frames
            .iter()
            .filter(|f| matches!(f, Outgoing::Link(LinkMessage::StateMachine(_))))
            .count();
        assert_eq!(telemetry, usize::from(t.is_multiple_of(5)));
        counts[0] += telemetry;
        counts[1] += frames
            .iter()
            .filter(|f| matches!(f, Outgoing::Link(LinkMessage::Heartbeat(_))))
            .count();
        counts[2] += frames.len();
    }
    assert_eq!(counts, [20, 1, 61]);
    assert_eq!(s.device().fsm_state(), SystemState::Ready);
    let (s, frames) = s.on_incoming(inject(3));
    assert!(frames.is_empty());
    assert_eq!(s.pending(), 1);
    let (s, frames) = s.on_tick();
    assert_eq!(s.pending(), 0);
    match frames.first() {
        Some(Outgoing::Link(LinkMessage::Ack(ack))) => {
            assert_eq!((ack.seq, ack.status), (3, AckStatus::Accepted));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.device().fsm_state(), SystemState::Active);
}

/// Ping → Pong with the same payload; Close → Close echoing the status
/// code; an invalid binary frame → Close 1002; the queue is bounded.
/// Verifies: REQ-LNK-034
#[test]
fn control_frames_and_errors() {
    let s = Session::new(five());
    let (s, out) = s.on_incoming(Incoming::Ping(b"hi".to_vec()));
    assert_eq!(out, vec![Outgoing::Pong(b"hi".to_vec())]);
    let (closed, out) = s.clone().on_incoming(Incoming::Close(vec![3, 232, b'x']));
    assert!(closed.is_closed());
    assert_eq!(out, vec![Outgoing::Close(vec![3, 232])]);
    let (closed, out) = s.clone().on_incoming(Incoming::Close(Vec::new()));
    assert!(closed.is_closed());
    assert_eq!(out, vec![Outgoing::Close(Vec::new())]);
    let (closed, out) = s
        .clone()
        .on_incoming(Incoming::Invalid(TransportError::Fragmented));
    assert!(closed.is_closed());
    assert_eq!(out, vec![Outgoing::Close(vec![0x03, 0xEA])]);
    let mut s = s;
    for seq in 0..20 {
        s = s.on_incoming(inject(seq)).0;
    }
    assert_eq!(s.pending(), INJECT_QUEUE);
}

/// Link messages other than `InjectEvent`, and ignored frames, change
/// nothing and send nothing.
/// Verifies: REQ-LNK-034
#[test]
fn other_link_messages_and_ignored_frames_are_no_ops() {
    let s = Session::new(five());
    let heartbeat = Incoming::Link(LinkMessage::Heartbeat(Heartbeat { uptime_ms: 1 }));
    let (after, out) = s.clone().on_incoming(heartbeat);
    assert_eq!(after, s);
    assert!(out.is_empty());
    let (after, out) = s.clone().on_incoming(Incoming::Ignored);
    assert_eq!(after, s);
    assert!(out.is_empty());
}

/// Frames split across reads are kept until complete; several frames
/// in one read are all handled; an unmasked client frame closes with
/// 1002.
/// Verifies: REQ-LNK-034
#[test]
fn drain_handles_partial_and_multiple_frames() {
    let msg = LinkMessage::InjectEvent(InjectEvent {
        seq: 1,
        machine: 0,
        event: 1,
    });
    let mut wire = [0u8; MAX_WS_MESSAGE_LEN];
    let n = encode_ws_message(0, &msg, Some(MASK), &mut wire).expect("fits");
    let mut rx = wire[..n - 1].to_vec();
    let (s, out) = drain_frames(Session::new(five()), &mut rx);
    assert!(out.is_empty());
    assert_eq!(s.pending(), 0);
    assert_eq!(rx.len(), n - 1);
    rx.push(wire[n - 1]);
    rx.extend_from_slice(&wire[..n]);
    let (s, out) = drain_frames(s, &mut rx);
    assert!(out.is_empty());
    assert_eq!(s.pending(), 2);
    assert!(rx.is_empty());

    let mut unmasked = [0u8; MAX_WS_MESSAGE_LEN];
    let n = encode_ws_message(0, &msg, None, &mut unmasked).expect("fits");
    let mut rx = unmasked[..n].to_vec();
    let (s, out) = drain_frames(s, &mut rx);
    assert!(s.is_closed());
    assert!(rx.is_empty());
    assert_eq!(out, vec![Outgoing::Close(vec![0x03, 0xEA])]);
}

/// Once a Close is answered, frames after it are left unread.
/// Verifies: REQ-LNK-034
#[test]
fn drain_stops_after_close() {
    let mut rx = client_frame(Opcode::Close, &[3, 232]);
    let ping = client_frame(Opcode::Ping, b"late");
    rx.extend_from_slice(&ping);
    let (s, out) = drain_frames(Session::new(five()), &mut rx);
    assert!(s.is_closed());
    assert_eq!(out, vec![Outgoing::Close(vec![3, 232])]);
    assert_eq!(rx, ping);
    let (_, out) = drain_frames(s, &mut rx);
    assert!(out.is_empty());
}

/// Encoded frames decode back on the client side.
/// Verifies: REQ-LNK-034
#[test]
fn encode_round_trips() {
    let hello = Session::greeting(FirmwareVersion {
        major: 1,
        minor: 0,
        patch: 0,
    });
    let mut bytes = encode(7, &hello).expect("encodes");
    let value = match decode_frame(&mut bytes, Role::Client, MAX_CLIENT_PAYLOAD) {
        Ok(Parse::Complete { value, .. }) => value,
        other => panic!("complete frame: {other:?}"),
    };
    let (header, msg) = decode_ws_message(&value).expect("link frame");
    assert_eq!(header.sequence, 7);
    assert_eq!(Outgoing::Link(msg), hello);
    for (out, opcode) in [
        (Outgoing::Pong(b"p".to_vec()), Opcode::Pong),
        (Outgoing::Close(vec![3, 232]), Opcode::Close),
    ] {
        let mut bytes = encode(0, &out).expect("encodes");
        match decode_frame(&mut bytes, Role::Client, MAX_CLIENT_PAYLOAD) {
            Ok(Parse::Complete { value, .. }) => assert_eq!(value.opcode, opcode),
            other => panic!("complete frame: {other:?}"),
        }
    }
}

/// A control payload over the 125-byte limit cannot be encoded and is
/// reported as an error, not truncated.
/// Verifies: REQ-LNK-034
#[test]
fn encode_rejects_oversize_control_payload() {
    let big = vec![0u8; MAX_CLIENT_PAYLOAD + 1];
    assert!(encode(0, &Outgoing::Pong(big.clone())).is_err());
    assert!(encode(0, &Outgoing::Close(big)).is_err());
}

/// On time, the deadline moves on by exactly one period; once the host is
/// more than a period late, it restarts one period after now.
/// Verifies: REQ-LNK-034
#[test]
fn tick_deadline_keeps_schedule_and_restarts_when_late() {
    let period = Duration::from_millis(10);
    let t0 = Instant::now();
    assert_eq!(next_tick(t0, t0, period), t0 + period);
    // Boundary: exactly one period late is still on schedule.
    assert_eq!(next_tick(t0, t0 + period, period), t0 + period);
    assert_eq!(
        next_tick(t0, t0 + period + Duration::from_millis(1), period),
        t0 + period + Duration::from_millis(1) + period
    );
    assert_eq!(next_tick(t0, t0 + 5 * period, period), t0 + 6 * period);
}

/// The read timeout is the time left to the deadline, floored at
/// `MIN_WAIT` when the deadline is near or already past.
/// Verifies: REQ-LNK-034
#[test]
fn read_wait_is_time_left_with_floor() {
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    assert_eq!(read_wait(t0, t0 + ms(7)), ms(7));
    assert_eq!(read_wait(t0, t0 + MIN_WAIT), MIN_WAIT);
    assert_eq!(read_wait(t0, t0), MIN_WAIT);
    assert_eq!(read_wait(t0 + ms(3), t0), MIN_WAIT);
}

/// Only aborted/reset connections, interrupts and would-block are retried
/// by the accept loop; only timeouts and interrupts keep a session reading.
/// Verifies: REQ-LNK-034
#[test]
fn io_error_classification() {
    for kind in [
        ErrorKind::ConnectionAborted,
        ErrorKind::ConnectionReset,
        ErrorKind::Interrupted,
        ErrorKind::WouldBlock,
    ] {
        assert!(is_transient_accept_error(kind), "{kind:?}");
    }
    for kind in [
        ErrorKind::TimedOut,
        ErrorKind::PermissionDenied,
        ErrorKind::OutOfMemory,
        ErrorKind::Other,
    ] {
        assert!(!is_transient_accept_error(kind), "{kind:?}");
    }
    for kind in [
        ErrorKind::WouldBlock,
        ErrorKind::TimedOut,
        ErrorKind::Interrupted,
    ] {
        assert!(is_read_timeout(kind), "{kind:?}");
    }
    for kind in [
        ErrorKind::ConnectionReset,
        ErrorKind::ConnectionAborted,
        ErrorKind::BrokenPipe,
        ErrorKind::UnexpectedEof,
    ] {
        assert!(!is_read_timeout(kind), "{kind:?}");
    }
}
