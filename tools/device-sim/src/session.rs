//! Pure session logic: the handshake decision, client frame
//! classification, the per-connection session state and frame encoding.
//!
//! Nothing here touches a socket or reads a clock. [`server`](crate::server)
//! feeds bytes, tick events and clock readings in and writes the returned
//! frames out.
//!
//! # Handshake
//!
//! [`handshake`] takes the bytes received so far and decides, in order:
//! incomplete (read more); malformed or oversize request → `400`; wrong
//! path → `404`; `Origin` present and not allowed → `403` (REQ-LNK-023);
//! otherwise the `101` response and the number of bytes the request
//! occupied (anything after that is already WebSocket data).
//!
//! # Session
//!
//! [`Session`] owns one device state. [`Session::on_tick`] runs one
//! `middleware_device::step` of [`TICK`], taking at most one queued
//! injection, and returns in order: the `Ack` (if an event was injected),
//! then on every `decimate`-th tick `StateMachine`, `Control` and `Pid`
//! telemetry, then on every [`HEARTBEAT_TICKS`]-th tick a `Heartbeat`.
//! [`Session::on_incoming`] queues `InjectEvent`s (at most
//! [`INJECT_QUEUE`]; further ones are dropped until the queue drains),
//! answers Ping with Pong and Close with Close, ignores other data, and
//! closes with status 1002 (protocol error) on an undecodable frame.
//!
//! # Scheduling and I/O decisions
//!
//! [`next_tick`] moves the tick deadline on by one period, restarting the
//! schedule from now if the host has fallen more than a period behind;
//! [`read_wait`] is the read timeout until that deadline, at least
//! [`MIN_WAIT`]. [`is_transient_accept_error`] and [`is_read_timeout`]
//! classify `std::io::ErrorKind`s for the accept loop and the session
//! read loop.
//!
//! # Traceability
//! - REQ-LNK-023: Origin check before the 101 reply
//! - REQ-LNK-034: link session over WebSocket

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use middleware_device::{self as device, DeviceState, FirmwareVersion, Inputs, Millis};
use middleware_link::protocol::{Heartbeat, InjectEvent, LinkMessage};
use middleware_link::transport::{decode_ws_message, encode_ws_message, TransportError};
use middleware_link::ws::frame::{self, Frame, FrameError, FrameHead, Opcode, MAX_CONTROL_PAYLOAD};
use middleware_link::ws::handshake::{
    check_origin, parse_upgrade_request, write_upgrade_response, UPGRADE_RESPONSE_LEN,
};
use middleware_link::ws::{decode_frame, HandshakeError, Parse, Role};

/// Simulated time per tick (100 Hz).
pub const TICK: Millis = Millis(10);

/// Ticks between heartbeats (one simulated second).
pub const HEARTBEAT_TICKS: u64 = 100;

/// Largest number of injections waiting for a tick.
pub const INJECT_QUEUE: usize = 16;

/// WebSocket path served.
pub const WS_PATH: &str = "/ws";

/// Largest client frame payload accepted: the control-frame limit, which
/// is also above the largest link message.
pub const MAX_CLIENT_PAYLOAD: usize = MAX_CONTROL_PAYLOAD;

/// Close status for a protocol error (RFC 6455 §7.4.1).
pub const CLOSE_PROTOCOL_ERROR: u16 = 1002;

/// Shortest read timeout used while waiting for the next tick (a zero
/// timeout is rejected by `set_read_timeout`).
pub const MIN_WAIT: Duration = Duration::from_millis(1);

/// The tick deadline after `scheduled`: one `period` later, or one
/// `period` after `now` if that would already be in the past (the host
/// fell more than a tick behind), so late ticks are not run in a burst.
pub fn next_tick(scheduled: Instant, now: Instant, period: Duration) -> Instant {
    let next = scheduled + period;
    if next < now {
        now + period
    } else {
        next
    }
}

/// Read timeout at `now` while waiting for the tick at `deadline`: the
/// time left, but at least [`MIN_WAIT`].
pub fn read_wait(now: Instant, deadline: Instant) -> Duration {
    deadline.saturating_duration_since(now).max(MIN_WAIT)
}

/// Errors after which `accept` can simply be retried.
pub fn is_transient_accept_error(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::Interrupted
            | ErrorKind::WouldBlock
    )
}

/// Read errors that only mean "no data before the timeout" (or a signal),
/// after which the session loop carries on.
pub fn is_read_timeout(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

/// Outcome of looking at the handshake bytes received so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handshake {
    /// No complete header block yet.
    Incomplete,
    /// Send `response` (the 101) and continue; the request was `consumed`
    /// bytes long.
    Accept {
        /// The `101 Switching Protocols` reply.
        response: Vec<u8>,
        /// Request length; later bytes are WebSocket frames.
        consumed: usize,
    },
    /// Send `response` and close.
    Reject {
        /// A complete HTTP error response.
        response: Vec<u8>,
        /// Why the request was refused.
        reason: Rejection,
    },
}

/// Why a handshake was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Not a valid WebSocket upgrade request (400).
    BadRequest(HandshakeError),
    /// The path is not [`WS_PATH`] (404).
    NotFound,
    /// The `Origin` is not in the allowlist (403).
    ForbiddenOrigin,
    /// The session cap is reached (503).
    Busy,
}

impl Rejection {
    /// The complete HTTP response for this rejection.
    pub fn response(self) -> Vec<u8> {
        let status = match self {
            Rejection::BadRequest(_) => "400 Bad Request",
            Rejection::NotFound => "404 Not Found",
            Rejection::ForbiddenOrigin => "403 Forbidden",
            Rejection::Busy => "503 Service Unavailable",
        };
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    }

    fn reject(self) -> Handshake {
        Handshake::Reject {
            response: self.response(),
            reason: self,
        }
    }
}

/// Decides what to do with the handshake bytes received so far; see the
/// module documentation for the order of checks.
pub fn handshake(buf: &[u8], allowed_origins: &[&[u8]]) -> Handshake {
    let (request, consumed) = match parse_upgrade_request(buf) {
        Ok(Parse::Incomplete) => return Handshake::Incomplete,
        Ok(Parse::Complete { value, consumed }) => (value, consumed),
        Err(e) => return Rejection::BadRequest(e).reject(),
    };
    let path = request.path.split('?').next().unwrap_or(request.path);
    if path != WS_PATH {
        return Rejection::NotFound.reject();
    }
    if check_origin(&request, allowed_origins).is_err() {
        return Rejection::ForbiddenOrigin.reject();
    }
    let mut response = [0u8; UPGRADE_RESPONSE_LEN];
    match write_upgrade_response(&request.key, &mut response) {
        Ok(n) => Handshake::Accept {
            response: response.get(..n).unwrap_or(&response).to_vec(),
            consumed,
        },
        Err(e) => Rejection::BadRequest(e).reject(),
    }
}

/// A client frame reduced to what the session acts on.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A link message in one binary frame.
    Link(LinkMessage),
    /// Ping with its payload.
    Ping(Vec<u8>),
    /// Close with its payload (status code and reason).
    Close(Vec<u8>),
    /// A frame the link does not use (text, pong, continuation).
    Ignored,
    /// A binary frame that is not exactly one link frame.
    Invalid(TransportError),
}

/// Classifies one decoded client frame.
pub fn classify(frame: &Frame<'_>) -> Incoming {
    match frame.opcode {
        Opcode::Binary => match decode_ws_message(frame) {
            Ok((_, msg)) => Incoming::Link(msg),
            Err(e) => Incoming::Invalid(e),
        },
        Opcode::Ping => Incoming::Ping(frame.payload.to_vec()),
        Opcode::Close => Incoming::Close(frame.payload.to_vec()),
        Opcode::Text | Opcode::Pong | Opcode::Continuation => Incoming::Ignored,
    }
}

/// A frame the server sends.
#[derive(Debug, Clone, PartialEq)]
pub enum Outgoing {
    /// A link message in one binary frame.
    Link(LinkMessage),
    /// Pong echoing a ping payload.
    Pong(Vec<u8>),
    /// Close with a payload; the session ends after sending it.
    Close(Vec<u8>),
}

/// Encodes `out` as one unmasked server frame; link messages carry header
/// sequence `seq`.
///
/// # Errors
/// The transport or frame error if the message cannot be encoded (a
/// control payload over 125 bytes, which [`classify`] never produces).
pub fn encode(seq: u16, out: &Outgoing) -> Result<Vec<u8>, TransportError> {
    let mut buf = vec![0u8; MAX_CLIENT_PAYLOAD + frame::MAX_HEADER_LEN];
    let n = match out {
        Outgoing::Link(msg) => encode_ws_message(seq, msg, None, &mut buf)?,
        Outgoing::Pong(p) => frame::encode_frame(FrameHead::server(Opcode::Pong), p, &mut buf)
            .map_err(TransportError::Frame)?,
        Outgoing::Close(p) => frame::encode_frame(FrameHead::server(Opcode::Close), p, &mut buf)
            .map_err(TransportError::Frame)?,
    };
    buf.truncate(n);
    Ok(buf)
}

/// One connection's device and link state.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    device: DeviceState,
    ticks: u64,
    decimate: NonZeroU32,
    pending: VecDeque<InjectEvent>,
    closed: bool,
}

impl Session {
    /// A session with a power-on device, sending telemetry every
    /// `decimate`-th tick.
    pub fn new(decimate: NonZeroU32) -> Self {
        Self {
            device: DeviceState::new(),
            ticks: 0,
            decimate,
            pending: VecDeque::new(),
            closed: false,
        }
    }

    /// The first message of the session.
    pub fn greeting(fw: FirmwareVersion) -> Outgoing {
        Outgoing::Link(LinkMessage::Hello(device::hello(fw)))
    }

    /// The device state after the last tick.
    pub fn device(&self) -> &DeviceState {
        &self.device
    }

    /// Ticks run so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Injections waiting for a tick.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// True once a Close has been sent; the connection should end.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Runs one tick; see the module documentation for the frames returned.
    pub fn on_tick(self) -> (Self, Vec<Outgoing>) {
        let mut pending = self.pending;
        let inputs = Inputs {
            inject: pending.pop_front(),
        };
        let (device, out) = device::step(self.device, inputs, TICK);
        let ticks = self.ticks.saturating_add(1);
        let telemetry = ticks.is_multiple_of(u64::from(self.decimate.get()));
        let heartbeat = ticks.is_multiple_of(HEARTBEAT_TICKS);
        let frames = out
            .ack
            .map(LinkMessage::Ack)
            .into_iter()
            .chain(
                [
                    LinkMessage::StateMachine(out.state_machine),
                    LinkMessage::Control(out.control),
                    LinkMessage::Pid(out.pid),
                ]
                .into_iter()
                .filter(|_| telemetry),
            )
            .chain(
                Some(LinkMessage::Heartbeat(Heartbeat {
                    uptime_ms: device.elapsed_ms(),
                }))
                .filter(|_| heartbeat),
            )
            .map(Outgoing::Link)
            .collect();
        (
            Self {
                device,
                ticks,
                pending,
                ..self
            },
            frames,
        )
    }

    /// Handles one client frame.
    pub fn on_incoming(self, incoming: Incoming) -> (Self, Vec<Outgoing>) {
        match incoming {
            Incoming::Link(LinkMessage::InjectEvent(request)) => {
                let mut pending = self.pending;
                if pending.len() < INJECT_QUEUE {
                    pending.push_back(request);
                }
                (Self { pending, ..self }, Vec::new())
            }
            Incoming::Link(_) | Incoming::Ignored => (self, Vec::new()),
            Incoming::Ping(payload) => (self, vec![Outgoing::Pong(payload)]),
            Incoming::Close(payload) => {
                let echo = payload.get(..2).map(<[u8]>::to_vec).unwrap_or_default();
                self.close(echo)
            }
            Incoming::Invalid(_) => self.protocol_error(),
        }
    }

    /// Ends the session after a WebSocket framing error.
    pub fn on_frame_error(self, _error: FrameError) -> (Self, Vec<Outgoing>) {
        self.protocol_error()
    }

    fn protocol_error(self) -> (Self, Vec<Outgoing>) {
        self.close(CLOSE_PROTOCOL_ERROR.to_be_bytes().to_vec())
    }

    fn close(self, payload: Vec<u8>) -> (Self, Vec<Outgoing>) {
        (
            Self {
                closed: true,
                ..self
            },
            vec![Outgoing::Close(payload)],
        )
    }
}

/// Decodes every complete client frame at the front of `rx`, removes them
/// from it, and feeds them to `session`. Stops at the first incomplete
/// frame or once the session is closed; a framing error closes it.
/// Bounded by `rx.len()`: every frame consumes at least two bytes.
pub fn drain_frames(session: Session, rx: &mut Vec<u8>) -> (Session, Vec<Outgoing>) {
    let mut session = session;
    let mut out = Vec::new();
    while !session.is_closed() {
        let (incoming, consumed) = match decode_frame(rx, Role::Server, MAX_CLIENT_PAYLOAD) {
            Ok(Parse::Incomplete) => break,
            Ok(Parse::Complete { value, consumed }) => (classify(&value), consumed),
            Err(e) => {
                let (s, frames) = session.on_frame_error(e);
                session = s;
                out.extend(frames);
                rx.clear();
                break;
            }
        };
        rx.drain(..consumed.min(rx.len()));
        let (s, frames) = session.on_incoming(incoming);
        session = s;
        out.extend(frames);
    }
    (session, out)
}
