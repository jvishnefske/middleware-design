//! WebSocket link task: TCP server on port [`WS_PORT`] (80).
//!
//! [`ws_task`] serves one connection at a time, using `middleware-link` for
//! every protocol decision:
//!
//! 1. Accept a TCP connection and read the HTTP request head into a fixed
//!    `MAX_HANDSHAKE_LEN` (1024) byte buffer, feeding it to
//!    `ws::handshake::parse_upgrade_request` after each read until it
//!    reports a complete request. A head that does not fit is answered
//!    `431`, any other malformed or non-WebSocket request `400`.
//! 2. Check the `Origin` header against [`ALLOWED_ORIGINS`] with
//!    `ws::handshake::check_origin` (REQ-LNK-023, see below). A mismatch is
//!    answered `403 Forbidden` and the connection is closed.
//! 3. Write the `101 Switching Protocols` response
//!    (`write_upgrade_response`), then send `Hello` (from
//!    [`crate::control::hello`]).
//! 4. Run the session ([`serve_session`]). It waits on whichever comes
//!    first, in this priority order: inbound bytes, an Ack from control,
//!    a telemetry item from control, the 1 s heartbeat tick. Outbound
//!    messages are encoded with `transport::encode_ws_message` as one final
//!    binary frame each, unmasked (server role).
//!
//! # Origin allowlist (REQ-LNK-023)
//!
//! A browser lets any web page open a WebSocket to any address, including
//! `ws://169.254.1.61/`, and sends the page's origin in the `Origin`
//! header. To stop cross-site WebSocket hijacking the handshake accepts only
//! the origins in [`ALLOWED_ORIGINS`] (the frontend served by `trunk` on the
//! host: `http://127.0.0.1:8080` and `http://localhost:8080`, compared
//! case-insensitively). A request without `Origin` (a non-browser tool) is
//! allowed. Serving the frontend from a different origin requires editing
//! [`ALLOWED_ORIGINS`] and rebuilding.
//!
//! # Inbound frames
//!
//! Frames are decoded with `ws::frame::decode_frame(buf, Role::Server,
//! max)` (which requires masking and unmasks in place) and classified by
//! the pure [`classify`]:
//!
//! - binary: one link frame via `transport::decode_ws_message`.
//!   `InjectEvent` is routed as below; any other link message from the
//!   browser is logged and ignored.
//! - ping: answered with a pong carrying the same payload.
//! - pong: ignored.
//! - close: answered with a close echoing the status code, then the session
//!   ends.
//! - text, fragmented or malformed frames end the session.
//!
//! # Event injection and Acks
//!
//! Without the `event-injection` feature, [`route_inject`] answers every
//! `InjectEvent` at once with `Ack { status: Disabled }` and the event
//! never reaches control (the `EVENTS` send is compiled out).
//!
//! With the feature, the event is offered to control with a non-blocking
//! `try_send`. Control's device core produces the Ack (`Accepted`,
//! `RejectedByFsm` or `OutOfRange`), which comes back on the `ACKS`
//! channel. If the event queue is full the event is dropped, a defmt
//! warning is logged and **no Ack is sent**: the protocol has no "busy"
//! status, and reusing another status would misreport the cause. The
//! browser's pending-Ack timeout reports the request as lost.
//!
//! # Bounds
//!
//! Every loop is bounded: reads add at least one byte to a finite buffer,
//! writes consume at least one byte, at most [`MAX_FRAMES_PER_READ`] frames
//! are handled per read, and channel draining is bounded by capacity. The
//! session and accept loops run forever by design, each iteration bounded.

use embassy_futures::select::{select4, Either4};
use embassy_net::tcp::TcpSocket;
use embassy_net::Stack;
use embassy_time::{Duration, Instant, Ticker};
use heapless::Vec;
use middleware_link::protocol::{Ack, Heartbeat, InjectEvent, LinkMessage};
use middleware_link::transport::{
    decode_ws_message, encode_ws_message, TransportError, MAX_WS_MESSAGE_LEN,
};
use middleware_link::ws::frame::{MAX_CONTROL_PAYLOAD, MAX_HEADER_LEN};
use middleware_link::ws::handshake::{check_origin, MAX_HANDSHAKE_LEN, UPGRADE_RESPONSE_LEN};
use middleware_link::ws::{
    decode_frame, encode_frame, parse_upgrade_request, write_upgrade_response, Frame, FrameError,
    FrameHead, HandshakeError, Opcode, Parse, Role,
};

use crate::ipc::{discard_stale_outbound, ACKS, TELEMETRY};

/// TCP port the link listens on.
pub const WS_PORT: u16 = 80;

/// Origins allowed to open the link (REQ-LNK-023). Edit to serve the
/// frontend from elsewhere.
pub const ALLOWED_ORIGINS: &[&[u8]] = &[b"http://127.0.0.1:8080", b"http://localhost:8080"];

/// TCP socket receive / transmit buffer sizes.
const SOCKET_BUF: usize = 2048;

/// Largest inbound payload accepted: big enough for any link message
/// ([`MAX_WS_MESSAGE_LEN`]) and any control frame (125 bytes).
const MAX_INBOUND_PAYLOAD: usize = if MAX_WS_MESSAGE_LEN > MAX_CONTROL_PAYLOAD {
    MAX_WS_MESSAGE_LEN
} else {
    MAX_CONTROL_PAYLOAD
};

/// Inbound reassembly buffer: one maximal frame (header + mask + payload)
/// plus the start of the next.
const FRAME_IN_MAX: usize = 256;

const _: () = assert!(FRAME_IN_MAX >= MAX_HEADER_LEN + MAX_INBOUND_PAYLOAD);

/// Outbound scratch buffer: the 101 response, a link message, or a
/// maximal pong.
const FRAME_OUT_MAX: usize = 160;

const _: () = assert!(FRAME_OUT_MAX >= UPGRADE_RESPONSE_LEN);
const _: () = assert!(FRAME_OUT_MAX >= MAX_WS_MESSAGE_LEN);
const _: () = assert!(FRAME_OUT_MAX >= MAX_HEADER_LEN + MAX_CONTROL_PAYLOAD);

/// Upper bound on frames handled per read, to bound time per wakeup.
const MAX_FRAMES_PER_READ: usize = 8;

/// Heartbeat period.
const HEARTBEAT_PERIOD: Duration = Duration::from_secs(1);

/// Idle timeout after which smoltcp aborts the connection, so a stalled
/// client cannot hold the single connection slot forever. Must exceed
/// [`HEARTBEAT_PERIOD`]. Typed with embassy-net's own embassy-time (0.5,
/// aliased `embassy_time_net`).
const SOCKET_TIMEOUT: embassy_time_net::Duration = embassy_time_net::Duration::from_secs(30);

/// Response to a malformed or non-WebSocket request.
const RESPONSE_BAD_REQUEST: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Response to a request from an origin outside [`ALLOWED_ORIGINS`].
const RESPONSE_FORBIDDEN: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Response to a request head larger than `MAX_HANDSHAKE_LEN`.
const RESPONSE_TOO_LARGE: &[u8] = b"HTTP/1.1 431 Request Header Fields Too Large\r\n\
Content-Length: 0\r\nConnection: close\r\n\r\n";

/// Everything that can end a connection. Logged directly with `{}`: the
/// `middleware-link` error types implement `defmt::Format` through that
/// crate's `defmt` feature, and `embassy_net::tcp::Error` through
/// embassy-net's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum LinkError {
    /// The client closed the TCP connection.
    Closed,
    /// The upgrade request was rejected.
    Handshake(HandshakeError),
    /// A WebSocket frame violated RFC 6455 or a size limit.
    Frame(FrameError),
    /// A frame was not exactly one valid link message.
    Transport(TransportError),
    /// A buffer length invariant failed (unreachable by construction).
    Internal,
    /// TCP error from embassy-net.
    Tcp(embassy_net::tcp::Error),
}

/// What to do about one inbound frame. Owns copies of the bytes it needs
/// so the reassembly buffer can be shifted before acting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// The browser asked to inject an event.
    Inject(InjectEvent),
    /// Reply with a pong carrying this payload.
    Ping(Vec<u8, MAX_CONTROL_PAYLOAD>),
    /// Reply with a close carrying this payload (the status code, if any),
    /// then end the session.
    Close(Vec<u8, 2>),
    /// Nothing to do (pong, or a link message the device does not accept).
    Ignore,
}

/// Classifies one decoded frame. Pure.
pub fn classify(frame: &Frame<'_>) -> Result<Inbound, LinkError> {
    match frame.opcode {
        Opcode::Ping => Vec::from_slice(frame.payload)
            .map(Inbound::Ping)
            .map_err(|()| LinkError::Frame(FrameError::ControlFrameTooLong)),
        Opcode::Pong => Ok(Inbound::Ignore),
        Opcode::Close => {
            let code = frame.payload.get(..2).unwrap_or(&[]);
            Vec::from_slice(code)
                .map(Inbound::Close)
                .map_err(|()| LinkError::Internal)
        }
        _ => match decode_ws_message(frame).map_err(LinkError::Transport)? {
            (_, LinkMessage::InjectEvent(event)) => Ok(Inbound::Inject(event)),
            (header, _) => {
                defmt::warn!(
                    "link: ignoring device-bound message type {=u8}",
                    header.msg_type.to_u8()
                );
                Ok(Inbound::Ignore)
            }
        },
    }
}

/// Routes an inject request; returns the Ack to send now, if any.
///
/// Feature `event-injection` off: always `Ack(Disabled)`; the event never
/// reaches control.
#[cfg(not(feature = "event-injection"))]
pub fn route_inject(event: InjectEvent) -> Option<Ack> {
    Some(Ack {
        seq: event.seq,
        status: middleware_link::protocol::AckStatus::Disabled,
    })
}

/// Routes an inject request; returns the Ack to send now, if any.
///
/// Feature `event-injection` on: offer to control. Control sends the Ack;
/// a full queue sends none (the browser times the request out).
#[cfg(feature = "event-injection")]
pub fn route_inject(event: InjectEvent) -> Option<Ack> {
    if !crate::ipc::submit_event(event) {
        defmt::warn!(
            "link: event queue full, dropping inject seq {} (no Ack)",
            event.seq
        );
    }
    None
}

/// Writes all of `data`; every iteration consumes at least one byte.
async fn write_all(socket: &mut TcpSocket<'_>, mut data: &[u8]) -> Result<(), LinkError> {
    while !data.is_empty() {
        let n = socket.write(data).await.map_err(LinkError::Tcp)?;
        if n == 0 {
            return Err(LinkError::Closed);
        }
        data = data.get(n..).unwrap_or(&[]);
    }
    Ok(())
}

/// Outbound side of a session: frame scratch buffer and link sequence
/// counter.
struct Outbound {
    /// Scratch buffer for one encoded frame.
    buf: [u8; FRAME_OUT_MAX],
    /// Link-frame sequence number of the next message (wrapping).
    seq: u16,
}

impl Outbound {
    /// Fresh state for a new session.
    const fn new() -> Self {
        Self {
            buf: [0; FRAME_OUT_MAX],
            seq: 0,
        }
    }

    /// Sends one link message as a binary WebSocket frame.
    async fn message(
        &mut self,
        socket: &mut TcpSocket<'_>,
        msg: &LinkMessage,
    ) -> Result<(), LinkError> {
        let n =
            encode_ws_message(self.seq, msg, None, &mut self.buf).map_err(LinkError::Transport)?;
        self.seq = self.seq.wrapping_add(1);
        write_all(socket, self.buf.get(..n).ok_or(LinkError::Internal)?).await
    }

    /// Sends one control frame (pong or close).
    async fn control(
        &mut self,
        socket: &mut TcpSocket<'_>,
        opcode: Opcode,
        payload: &[u8],
    ) -> Result<(), LinkError> {
        let n = encode_frame(FrameHead::server(opcode), payload, &mut self.buf)
            .map_err(LinkError::Frame)?;
        write_all(socket, self.buf.get(..n).ok_or(LinkError::Internal)?).await
    }
}

/// Whether the session continues after handling inbound frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// Keep serving; the value is the new reassembly fill level.
    Continue(usize),
    /// The client sent a close and it was answered.
    Closed,
}

/// Decodes and handles complete frames in `inbuf[..filled]`, at most
/// [`MAX_FRAMES_PER_READ`] per call, shifting consumed bytes out.
async fn process_frames(
    socket: &mut TcpSocket<'_>,
    inbuf: &mut [u8; FRAME_IN_MAX],
    mut filled: usize,
    out: &mut Outbound,
) -> Result<Flow, LinkError> {
    for _ in 0..MAX_FRAMES_PER_READ {
        let pending = inbuf.get_mut(..filled).ok_or(LinkError::Internal)?;
        let (inbound, consumed) = match decode_frame(pending, Role::Server, MAX_INBOUND_PAYLOAD)
            .map_err(LinkError::Frame)?
        {
            Parse::Incomplete => break,
            Parse::Complete { value, consumed } => (classify(&value)?, consumed),
        };
        if consumed == 0 || consumed > filled {
            return Err(LinkError::Internal);
        }
        inbuf.copy_within(consumed..filled, 0);
        filled = filled.saturating_sub(consumed);
        match inbound {
            Inbound::Inject(event) => {
                if let Some(ack) = route_inject(event) {
                    out.message(socket, &LinkMessage::Ack(ack)).await?;
                }
            }
            Inbound::Ping(payload) => out.control(socket, Opcode::Pong, &payload).await?,
            Inbound::Close(code) => {
                out.control(socket, Opcode::Close, &code).await?;
                return Ok(Flow::Closed);
            }
            Inbound::Ignore => {}
        }
    }
    Ok(Flow::Continue(filled))
}

/// Runs an established WebSocket session until the client closes or an
/// error occurs. `initial` holds stream bytes that arrived with the
/// request head.
async fn serve_session(socket: &mut TcpSocket<'_>, initial: &[u8]) -> Result<(), LinkError> {
    let mut out = Outbound::new();
    discard_stale_outbound();
    out.message(socket, &LinkMessage::Hello(crate::control::hello()))
        .await?;

    let mut inbuf = [0u8; FRAME_IN_MAX];
    let mut filled = initial.len();
    inbuf
        .get_mut(..filled)
        .ok_or(LinkError::Frame(FrameError::PayloadTooLarge {
            len: 0,
            max: FRAME_IN_MAX,
        }))?
        .copy_from_slice(initial);
    let mut heartbeat = Ticker::every(HEARTBEAT_PERIOD);
    loop {
        filled = match process_frames(socket, &mut inbuf, filled, &mut out).await? {
            Flow::Continue(filled) => filled,
            Flow::Closed => return Ok(()),
        };
        // decode_frame rejects payloads above MAX_INBOUND_PAYLOAD, so a
        // full buffer here cannot happen; treat it as an internal error.
        let free = inbuf
            .get_mut(filled..)
            .filter(|f| !f.is_empty())
            .ok_or(LinkError::Internal)?;
        match select4(
            socket.read(free),
            ACKS.receive(),
            TELEMETRY.receive(),
            heartbeat.next(),
        )
        .await
        {
            Either4::First(Ok(0)) => return Err(LinkError::Closed),
            Either4::First(Ok(n)) => filled = filled.saturating_add(n).min(FRAME_IN_MAX),
            Either4::First(Err(e)) => return Err(LinkError::Tcp(e)),
            Either4::Second(ack) => out.message(socket, &LinkMessage::Ack(ack)).await?,
            Either4::Third(item) => out.message(socket, &item.into_link_message()).await?,
            Either4::Fourth(()) => {
                let uptime_ms = Instant::now().as_millis();
                out.message(socket, &LinkMessage::Heartbeat(Heartbeat { uptime_ms }))
                    .await?;
            }
        }
    }
}

/// HTTP response for a handshake failure.
const fn rejection_response(error: HandshakeError) -> &'static [u8] {
    match error {
        HandshakeError::TooLarge => RESPONSE_TOO_LARGE,
        HandshakeError::ForbiddenOrigin => RESPONSE_FORBIDDEN,
        _ => RESPONSE_BAD_REQUEST,
    }
}

/// Validates a complete upgrade request (origin allowlist included) and
/// writes the 101 response into `out`. Pure.
///
/// Returns `Ok(None)` while the head is incomplete, `Ok(Some((response_len,
/// head_len)))` when accepted.
pub fn accept_handshake(
    request: &[u8],
    out: &mut [u8],
) -> Result<Option<(usize, usize)>, HandshakeError> {
    match parse_upgrade_request(request)? {
        Parse::Incomplete => Ok(None),
        Parse::Complete { value, consumed } => {
            check_origin(&value, ALLOWED_ORIGINS)?;
            let n = write_upgrade_response(&value.key, out)?;
            Ok(Some((n, consumed)))
        }
    }
}

/// Handles one accepted connection from request head to close.
async fn handle_connection(socket: &mut TcpSocket<'_>) -> Result<(), LinkError> {
    let mut request = [0u8; MAX_HANDSHAKE_LEN];
    let mut response = [0u8; FRAME_OUT_MAX];
    let mut filled = 0usize;
    // Bounded: each read adds at least one byte, and parse_upgrade_request
    // returns TooLarge once MAX_HANDSHAKE_LEN bytes lack a terminator.
    let (response_len, head_len) = loop {
        let free = request
            .get_mut(filled..)
            .filter(|f| !f.is_empty())
            .ok_or(LinkError::Handshake(HandshakeError::TooLarge))?;
        let n = socket.read(free).await.map_err(LinkError::Tcp)?;
        if n == 0 {
            return Err(LinkError::Closed);
        }
        filled = filled.saturating_add(n).min(MAX_HANDSHAKE_LEN);
        let received = request.get(..filled).ok_or(LinkError::Internal)?;
        match accept_handshake(received, &mut response) {
            Ok(None) => {}
            Ok(Some(lens)) => break lens,
            Err(e) => {
                write_all(socket, rejection_response(e)).await?;
                return Err(LinkError::Handshake(e));
            }
        }
    };
    write_all(
        socket,
        response.get(..response_len).ok_or(LinkError::Internal)?,
    )
    .await?;
    let rest = request.get(head_len..filled).ok_or(LinkError::Internal)?;
    serve_session(socket, rest).await
}

/// Accept loop for the link. One connection at a time; the socket buffers
/// live in this task's future and are reused for every connection.
#[embassy_executor::task]
pub async fn ws_task(stack: Stack<'static>) -> ! {
    stack.wait_config_up().await;
    defmt::info!("link: listening on port {}", WS_PORT);
    let mut rx_buf = [0u8; SOCKET_BUF];
    let mut tx_buf = [0u8; SOCKET_BUF];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx_buf, &mut tx_buf);
        socket.set_timeout(Some(SOCKET_TIMEOUT));
        if let Err(e) = socket.accept(WS_PORT).await {
            defmt::warn!("link: accept failed {}", e);
            continue;
        }
        match handle_connection(&mut socket).await {
            Ok(()) => defmt::info!("link: session closed by client"),
            Err(e) => defmt::warn!("link: connection ended: {}", e),
        }
        socket.close();
        // Let the FIN go out before the socket is dropped and its slot reused.
        if let Err(e) = socket.flush().await {
            defmt::debug!("link: flush on close failed {}", e);
        }
    }
}
