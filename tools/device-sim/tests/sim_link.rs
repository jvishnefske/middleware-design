//! End-to-end tests of the simulator over a real localhost WebSocket.
//!
//! Each test binds its own server to `127.0.0.1:0` (an ephemeral port),
//! runs `device_sim::serve` on a detached thread, and talks to it with a
//! std `TcpStream` client built from `middleware-link`'s client handshake
//! helpers and masked client frames. Every wait is bounded by a deadline,
//! so a misbehaving server fails the test instead of hanging it.
//!
//! # Traceability
//! - REQ-LNK-023: Origin allowlist (403 and no Hello for a foreign origin)
//! - REQ-LNK-034: link protocol served over a real WebSocket on localhost

// Test code: a panic is a test failure, which is the intended reporting mechanism.
#![cfg_attr(
    test,
    allow(clippy::expect_used, clippy::panic, clippy::indexing_slicing)
)]

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use device_sim::Config;
use middleware_device::attitude_control::{SystemEvent, SystemState};
use middleware_link::protocol::{AckStatus, InjectEvent, LinkMessage};
use middleware_link::transport::{decode_ws_message, encode_ws_message, MAX_WS_MESSAGE_LEN};
use middleware_link::ws::frame::{encode_frame, FrameHead, Opcode};
use middleware_link::ws::handshake::{parse_upgrade_response, write_upgrade_request};
use middleware_link::ws::{decode_frame, Parse, Role, WebSocketKey};

const DEADLINE: Duration = Duration::from_secs(10);
const MASK: [u8; 4] = [0x11, 0x22, 0x33, 0x44];

fn start_server(cfg: Config) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral localhost port");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || device_sim::serve(listener, cfg));
    addr
}

/// A received server frame, owned.
#[derive(Debug)]
enum Rx {
    Link(LinkMessage),
    Control(Opcode, Vec<u8>),
}

struct Client {
    stream: TcpStream,
    buf: Vec<u8>,
    deadline: Instant,
}

impl Client {
    /// Connects and sends `request` (raw upgrade bytes).
    fn raw(addr: SocketAddr, request: &[u8]) -> Self {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("timeout");
        stream.write_all(request).expect("send upgrade");
        Self {
            stream,
            buf: Vec::new(),
            deadline: Instant::now() + DEADLINE,
        }
    }

    /// Reads more bytes; false on EOF.
    fn fill(&mut self) -> bool {
        assert!(Instant::now() < self.deadline, "test deadline passed");
        let mut chunk = [0u8; 1024];
        match self.stream.read(&mut chunk) {
            Ok(0) => false,
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                true
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => true,
            Err(e) if e.kind() == ErrorKind::ConnectionReset => false,
            Err(e) => panic!("read: {e}"),
        }
    }

    /// Reads until EOF and returns everything received.
    fn read_to_close(&mut self) -> Vec<u8> {
        while self.fill() {}
        std::mem::take(&mut self.buf)
    }

    /// Connects with the library's request writer plus optional extra
    /// header lines, and completes the handshake.
    fn connect(addr: SocketAddr, extra_headers: &str) -> Self {
        let key = WebSocketKey::from_nonce([0x5a; 16]);
        let mut client = Self::raw(addr, &request(addr, &key, extra_headers));
        loop {
            match parse_upgrade_response(&client.buf, &key).expect("valid 101 response") {
                Parse::Complete { consumed, .. } => {
                    client.buf.drain(..consumed);
                    return client;
                }
                Parse::Incomplete => assert!(client.fill(), "closed during handshake"),
            }
        }
    }

    fn next(&mut self) -> Rx {
        loop {
            let parsed = decode_frame(&mut self.buf, Role::Client, 1024).expect("valid frame");
            if let Parse::Complete { value, consumed } = parsed {
                let rx = if value.opcode == Opcode::Binary {
                    Rx::Link(decode_ws_message(&value).expect("one link frame").1)
                } else {
                    Rx::Control(value.opcode, value.payload.to_vec())
                };
                self.buf.drain(..consumed);
                return rx;
            }
            assert!(self.fill(), "server closed the connection");
        }
    }

    fn next_link(&mut self) -> LinkMessage {
        match self.next() {
            Rx::Link(m) => m,
            other => panic!("expected a link message, got {other:?}"),
        }
    }

    fn send_link(&mut self, msg: &LinkMessage) {
        let mut out = [0u8; MAX_WS_MESSAGE_LEN];
        let n = encode_ws_message(0, msg, Some(MASK), &mut out).expect("encode");
        self.stream.write_all(&out[..n]).expect("send");
    }

    fn send_control(&mut self, opcode: Opcode, payload: &[u8]) {
        let mut out = [0u8; 256];
        let n = encode_frame(FrameHead::client(opcode, MASK), payload, &mut out).expect("encode");
        self.stream.write_all(&out[..n]).expect("send");
    }

    fn inject(&mut self, seq: u16, machine: u8, event: u16) {
        self.send_link(&LinkMessage::InjectEvent(InjectEvent {
            seq,
            machine,
            event,
        }));
    }

    /// Skips messages until the Ack for `seq`, returning its status.
    fn ack(&mut self, seq: u16) -> AckStatus {
        loop {
            if let LinkMessage::Ack(a) = self.next_link() {
                if a.seq == seq {
                    return a.status;
                }
            }
        }
    }

    /// Skips messages until the next StateMachine telemetry, returning its
    /// state id.
    fn next_state(&mut self) -> u16 {
        loop {
            if let LinkMessage::StateMachine(t) = self.next_link() {
                return t.state_id;
            }
        }
    }
}

fn request(addr: SocketAddr, key: &WebSocketKey, extra_headers: &str) -> Vec<u8> {
    let host = addr.to_string();
    let mut buf = [0u8; 512];
    let n = write_upgrade_request(&host, "/ws", key, &mut buf).expect("request fits");
    // Insert extra headers before the terminating blank line.
    let mut bytes = buf[..n - 2].to_vec();
    bytes.extend_from_slice(extra_headers.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    bytes
}

fn state_id(s: SystemState) -> u16 {
    u16::from(s.to_repr())
}

/// Full session: 101, Hello with the model hash, telemetry with increasing
/// timestamps, automatic move to Ready, an accepted Start (Ack, then
/// Active in the next StateMachine telemetry), out-of-range injections,
/// Ping/Pong and Close/Close.
/// Verifies: REQ-LNK-034
#[test]
fn session_over_real_websocket() {
    let addr = start_server(Config::default());
    let mut c = Client::connect(addr, "");

    match c.next_link() {
        LinkMessage::Hello(h) => {
            assert_eq!(h.model_hash, middleware_device::MODEL_HASH);
            assert_eq!(h.machine_count, middleware_device::MACHINE_COUNT);
        }
        other => panic!("first message must be Hello, got {other:?}"),
    }

    // Telemetry flows with strictly increasing timestamps until Ready.
    let mut last_ts = 0u64;
    let mut controls = 0;
    let mut ready = false;
    while !ready {
        match c.next_link() {
            LinkMessage::Control(t) => {
                assert!(t.timestamp_ms > last_ts, "timestamps must increase");
                last_ts = t.timestamp_ms;
                controls += 1;
            }
            LinkMessage::StateMachine(t) => {
                assert_eq!(t.machine, 0);
                ready = t.state_id == state_id(SystemState::Ready);
            }
            LinkMessage::Pid(_) | LinkMessage::Heartbeat(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(controls >= 2, "telemetry arrived before Ready");

    c.inject(42, 0, u16::from(SystemEvent::Start.to_repr()));
    assert_eq!(c.ack(42), AckStatus::Accepted);
    assert_eq!(c.next_state(), state_id(SystemState::Active));

    c.inject(43, 7, u16::from(SystemEvent::Stop.to_repr()));
    assert_eq!(c.ack(43), AckStatus::OutOfRange);
    c.inject(44, 0, 999);
    assert_eq!(c.ack(44), AckStatus::OutOfRange);
    c.inject(45, 0, u16::from(SystemEvent::Initialize.to_repr()));
    assert_eq!(c.ack(45), AckStatus::RejectedByFsm);
    assert_eq!(c.next_state(), state_id(SystemState::Active));

    c.send_control(Opcode::Ping, b"ping!");
    loop {
        if let Rx::Control(Opcode::Pong, payload) = c.next() {
            assert_eq!(payload, b"ping!");
            break;
        }
    }
    c.send_control(Opcode::Close, &1000u16.to_be_bytes());
    loop {
        if let Rx::Control(Opcode::Close, payload) = c.next() {
            assert_eq!(payload, 1000u16.to_be_bytes());
            break;
        }
    }
    let rest = c.read_to_close();
    assert!(rest.len() < 1024, "server stops sending after Close");
}

/// A browser upgrade from a foreign origin gets 403 and the connection is
/// closed without a Hello or any WebSocket frame.
/// Verifies: REQ-LNK-023, REQ-LNK-034
#[test]
fn foreign_origin_is_refused() {
    let addr = start_server(Config::default());
    let key = WebSocketKey::from_nonce([1; 16]);
    let mut c = Client::raw(
        addr,
        &request(addr, &key, "Origin: http://evil.example\r\n"),
    );
    let reply = c.read_to_close();
    let text = String::from_utf8_lossy(&reply);
    assert!(text.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{text}");
    let end = text.find("\r\n\r\n").expect("complete response") + 4;
    assert_eq!(reply.len(), end, "nothing follows the 403");
}

/// An allowed browser origin (a default and one added with
/// `--allow-origin`) connects and receives Hello.
/// Verifies: REQ-LNK-023, REQ-LNK-034
#[test]
fn allowed_origin_connects() {
    let mut cfg = Config::default();
    cfg.allowed_origins.push("http://127.0.0.1:3000".to_owned());
    let addr = start_server(cfg);
    for origin in ["http://localhost:8080", "http://127.0.0.1:3000"] {
        let mut c = Client::connect(addr, &format!("Origin: {origin}\r\n"));
        assert!(matches!(c.next_link(), LinkMessage::Hello(_)), "{origin}");
    }
}

/// Paths other than /ws get 404; connections beyond the session cap get
/// 503 while earlier sessions keep running.
/// Verifies: REQ-LNK-034
#[test]
fn wrong_path_and_session_cap() {
    let cfg = Config {
        max_sessions: 1,
        ..Config::default()
    };
    let addr = start_server(cfg);
    let key = WebSocketKey::from_nonce([2; 16]);
    let mut buf = [0u8; 512];
    let n = write_upgrade_request(&addr.to_string(), "/nope", &key, &mut buf).expect("fits");
    let reply = Client::raw(addr, &buf[..n]).read_to_close();
    assert!(reply.starts_with(b"HTTP/1.1 404 "));
    // The refused session's thread ends just after closing the socket;
    // give it a moment so it no longer counts against the cap.
    thread::sleep(Duration::from_millis(100));

    let mut first = Client::connect(addr, "");
    assert!(matches!(first.next_link(), LinkMessage::Hello(_)));
    let reply = Client::raw(addr, &request(addr, &key, "")).read_to_close();
    assert!(reply.starts_with(b"HTTP/1.1 503 "));
    assert!(matches!(
        first.next_link(),
        LinkMessage::StateMachine(_) | LinkMessage::Control(_) | LinkMessage::Pid(_)
    ));
}

/// A client that connects and leaves without sending a request is dropped
/// quietly, and the server keeps serving.
/// Verifies: REQ-LNK-034
#[test]
fn client_leaving_before_request_is_dropped() {
    let addr = start_server(Config::default());
    drop(TcpStream::connect(addr).expect("connect"));
    let mut c = Client::connect(addr, "");
    assert!(matches!(c.next_link(), LinkMessage::Hello(_)));
}

/// An upgrade request split across writes is buffered until complete, and
/// WebSocket data sent in the same write as its end is handled after the
/// Hello (a Ping there is answered with a Pong).
/// Verifies: REQ-LNK-034
#[test]
fn split_request_and_data_after_it() {
    let addr = start_server(Config::default());
    let key = WebSocketKey::from_nonce([3; 16]);
    let req = request(addr, &key, "");
    let (head, tail) = req.split_at(req.len() / 2);
    let mut c = Client::raw(addr, head);
    c.stream.set_nodelay(true).expect("nodelay");
    // Give the server time to read and judge the first half on its own.
    thread::sleep(Duration::from_millis(100));
    let mut rest = tail.to_vec();
    let mut ping = [0u8; 16];
    let n =
        encode_frame(FrameHead::client(Opcode::Ping, MASK), b"early", &mut ping).expect("encode");
    rest.extend_from_slice(&ping[..n]);
    c.stream.write_all(&rest).expect("send rest");
    loop {
        match parse_upgrade_response(&c.buf, &key).expect("valid 101 response") {
            Parse::Complete { consumed, .. } => {
                c.buf.drain(..consumed);
                break;
            }
            Parse::Incomplete => assert!(c.fill(), "closed during handshake"),
        }
    }
    assert!(matches!(c.next_link(), LinkMessage::Hello(_)));
    loop {
        match c.next() {
            Rx::Control(Opcode::Pong, payload) => {
                assert_eq!(payload, b"early");
                break;
            }
            Rx::Control(opcode, _) => panic!("unexpected {opcode:?}"),
            Rx::Link(_) => {}
        }
    }
}

/// A client that resets the connection mid-session (closing with unread
/// data, which makes the kernel send RST) ends only that session: its slot
/// is freed and the next client gets a Hello rather than 503.
/// Verifies: REQ-LNK-034
#[test]
fn reset_mid_session_frees_its_slot() {
    let cfg = Config {
        max_sessions: 1,
        decimate: std::num::NonZeroU32::MIN,
        ..Config::default()
    };
    let addr = start_server(cfg);
    let mut first = Client::connect(addr, "");
    assert!(matches!(first.next_link(), LinkMessage::Hello(_)));
    // Let telemetry pile up unread, then close: the unread bytes turn the
    // close into a reset.
    thread::sleep(Duration::from_millis(100));
    drop(first);

    let key = WebSocketKey::from_nonce([4; 16]);
    let deadline = Instant::now() + DEADLINE;
    loop {
        assert!(Instant::now() < deadline, "slot never freed");
        let mut c = Client::raw(addr, &request(addr, &key, ""));
        while c.buf.len() < 12 && c.fill() {}
        if c.buf.starts_with(b"HTTP/1.1 101 ") {
            break;
        }
        assert!(c.buf.starts_with(b"HTTP/1.1 503 "), "{:?}", c.buf);
        thread::sleep(Duration::from_millis(20));
    }
}
