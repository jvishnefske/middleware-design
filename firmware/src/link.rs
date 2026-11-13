//! WebSocket link task: TCP server on port [`WS_PORT`] (80).
//!
//! [`ws_task`] serves one connection at a time:
//!
//! 1. accept a TCP connection;
//! 2. read the HTTP request head into a fixed [`REQUEST_MAX`]-byte buffer
//!    until the blank line (`\r\n\r\n`); a head that does not fit is
//!    rejected with `431`;
//! 3. hand the head to the handshake ([`codec::accept_handshake`]);
//! 4. on success run [`serve_session`]: wait on either inbound bytes or the
//!    next telemetry sample, decode inbound frames into [`LinkRequest`]s and
//!    answer them, encode telemetry into outbound frames.
//!
//! # Integration point: `middleware-link`
//!
//! Every protocol decision is confined to the four functions in [`codec`],
//! which currently return [`LinkError::NotImplemented`]. Until they are
//! wired to `middleware-link` the server answers every request with
//! `501 Not Implemented` and closes, so step 4 is compiled but not reached.
//! To integrate, add `middleware-link` as a path dependency and implement:
//!
//! - [`codec::accept_handshake`]: parse `Sec-WebSocket-Key`, write the
//!   `101 Switching Protocols` response with the accept key;
//! - [`codec::decode_request`]: decode one WebSocket frame (unmask) and its
//!   CBOR payload into a [`LinkRequest`], returning bytes consumed, or
//!   `Ok(None)` if the buffer holds only part of a frame;
//! - [`codec::encode_telemetry`] / [`codec::encode_ack`]: CBOR-encode the
//!   message and wrap it in a binary WebSocket frame.
//!
//! The shell around them (buffers, TCP I/O, channel access, the
//! `event-injection` gate) does not need to change.
//!
//! # Event injection gate
//!
//! [`route_request`] forwards `InjectEvent` to the control core only when
//! the `event-injection` cargo feature is enabled. Without it the
//! `EVENTS` send is compiled out and every inject is answered with
//! [`AckStatus::Disabled`]. The send is always `try_send`, so the link
//! never waits on control (see [`crate::ipc`]).

use embassy_futures::select::{select, Either};
use embassy_net::tcp::TcpSocket;
use embassy_net::Stack;

use crate::ipc::{AckStatus, ControlEvent, TELEMETRY};

/// TCP port the link listens on.
pub const WS_PORT: u16 = 80;

/// Maximum HTTP request head (request line + headers).
pub const REQUEST_MAX: usize = 512;

/// TCP socket receive / transmit buffer sizes.
const SOCKET_BUF: usize = 2048;

/// Inbound frame reassembly buffer; a frame larger than this closes the
/// session with [`LinkError::FrameTooLarge`].
const FRAME_IN_MAX: usize = 512;

/// Outbound frame scratch buffer (handshake response, acks, telemetry).
const FRAME_OUT_MAX: usize = 256;

/// Upper bound on frames decoded from one read, to bound time per wakeup.
const MAX_FRAMES_PER_READ: usize = 8;

/// Idle timeout after which smoltcp aborts the connection, so a stalled
/// client cannot hold the single connection slot forever. Typed with
/// embassy-net's own embassy-time (0.5, aliased `embassy_time_net`).
const SOCKET_TIMEOUT: embassy_time_net::Duration = embassy_time_net::Duration::from_secs(30);

/// Fixed response while the handshake is not implemented.
const RESPONSE_NOT_IMPLEMENTED: &[u8] = b"HTTP/1.1 501 Not Implemented\r\n\
Content-Type: text/plain\r\nContent-Length: 34\r\nConnection: close\r\n\r\n\
middleware-link not integrated yet";

/// Response to a request the handshake rejected.
const RESPONSE_BAD_REQUEST: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Response to a request head larger than [`REQUEST_MAX`].
const RESPONSE_TOO_LARGE: &[u8] = b"HTTP/1.1 431 Request Header Fields Too Large\r\n\
Content-Length: 0\r\nConnection: close\r\n\r\n";

/// A request decoded from the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
#[expect(
    dead_code,
    reason = "constructed by codec::decode_request once middleware-link is integrated"
)]
pub enum LinkRequest {
    /// Inject an event into the control loop (gated by `event-injection`).
    InjectEvent(ControlEvent),
}

/// Everything that can end a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum LinkError {
    /// The `middleware-link` codec is not wired in yet.
    NotImplemented,
    /// The client closed the connection.
    Closed,
    /// The request head did not fit in [`REQUEST_MAX`] bytes.
    RequestTooLarge,
    /// An inbound frame did not fit in the reassembly buffer.
    FrameTooLarge,
    /// The codec reported malformed input or an inconsistent length.
    Protocol,
    /// TCP error from embassy-net.
    Tcp(embassy_net::tcp::Error),
}

/// Protocol codec: the `middleware-link` integration point.
///
/// All four functions are pure (bytes in, bytes out) so the real
/// implementations can be host-tested in `middleware-link`.
pub mod codec {
    use super::{LinkError, LinkRequest};
    use crate::ipc::{AckStatus, Telemetry};

    /// Validates the HTTP upgrade request head and writes the handshake
    /// response into `response`, returning its length.
    ///
    /// INTEGRATION POINT: `middleware-link` handshake parse + accept key.
    pub fn accept_handshake(_request: &[u8], _response: &mut [u8]) -> Result<usize, LinkError> {
        Err(LinkError::NotImplemented)
    }

    /// Decodes one complete frame from the front of `input`.
    ///
    /// Returns `Ok(Some((request, consumed)))` with `0 < consumed <=
    /// input.len()`, `Ok(None)` if more bytes are needed, or an error.
    ///
    /// INTEGRATION POINT: `middleware-link` frame decode + CBOR message.
    pub fn decode_request(_input: &[u8]) -> Result<Option<(LinkRequest, usize)>, LinkError> {
        Err(LinkError::NotImplemented)
    }

    /// Encodes a telemetry sample as one outbound frame into `out`.
    ///
    /// INTEGRATION POINT: `middleware-link` CBOR message + frame encode.
    pub fn encode_telemetry(_sample: &Telemetry, _out: &mut [u8]) -> Result<usize, LinkError> {
        Err(LinkError::NotImplemented)
    }

    /// Encodes an Ack with `status` as one outbound frame into `out`.
    ///
    /// INTEGRATION POINT: `middleware-link` CBOR message + frame encode.
    pub fn encode_ack(_status: AckStatus, _out: &mut [u8]) -> Result<usize, LinkError> {
        Err(LinkError::NotImplemented)
    }
}

/// Returns the length of the request head including the terminating
/// `\r\n\r\n`, or `None` if the terminator is not in `buf` yet.
pub fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .and_then(|i| i.checked_add(4))
}

/// Decides the Ack for a request, forwarding injects to control only when
/// the `event-injection` feature is enabled.
pub fn route_request(request: LinkRequest) -> AckStatus {
    match request {
        LinkRequest::InjectEvent(event) => inject(event),
    }
}

/// Feature gate around the ws -> control send.
#[cfg(feature = "event-injection")]
fn inject(event: ControlEvent) -> AckStatus {
    crate::ipc::submit_event(event)
}

/// Feature gate around the ws -> control send: injection compiled out.
#[cfg(not(feature = "event-injection"))]
fn inject(event: ControlEvent) -> AckStatus {
    defmt::debug!("link: inject {} refused, event-injection disabled", event);
    AckStatus::Disabled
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

/// Reads until the end of the HTTP request head.
///
/// Returns `(head_len, filled)`: bytes `head_len..filled` already belong to
/// the WebSocket stream. Bounded: each read adds at least one byte and the
/// buffer is finite.
async fn read_request(
    socket: &mut TcpSocket<'_>,
    buf: &mut [u8; REQUEST_MAX],
) -> Result<(usize, usize), LinkError> {
    let mut filled = 0usize;
    while let Some(free) = buf.get_mut(filled..).filter(|f| !f.is_empty()) {
        let n = socket.read(free).await.map_err(LinkError::Tcp)?;
        if n == 0 {
            return Err(LinkError::Closed);
        }
        filled = filled.saturating_add(n).min(REQUEST_MAX);
        if let Some(end) = buf.get(..filled).and_then(find_header_end) {
            return Ok((end, filled));
        }
    }
    Err(LinkError::RequestTooLarge)
}

/// Decodes and answers every complete frame in `inbuf[..filled]`, at most
/// [`MAX_FRAMES_PER_READ`] per call. Returns the new fill level after
/// consumed frames are shifted out.
async fn process_frames(
    socket: &mut TcpSocket<'_>,
    inbuf: &mut [u8; FRAME_IN_MAX],
    mut filled: usize,
    out: &mut [u8; FRAME_OUT_MAX],
) -> Result<usize, LinkError> {
    for _ in 0..MAX_FRAMES_PER_READ {
        let pending = inbuf.get(..filled).ok_or(LinkError::Protocol)?;
        let Some((request, consumed)) = codec::decode_request(pending)? else {
            break;
        };
        if consumed == 0 || consumed > filled {
            return Err(LinkError::Protocol);
        }
        let status = route_request(request);
        let n = codec::encode_ack(status, out)?;
        write_all(socket, out.get(..n).ok_or(LinkError::Protocol)?).await?;
        inbuf.copy_within(consumed..filled, 0);
        filled = filled.saturating_sub(consumed);
    }
    Ok(filled)
}

/// Runs an established WebSocket session until the client closes or an
/// error occurs. `initial` holds stream bytes that arrived with the
/// request head.
async fn serve_session(socket: &mut TcpSocket<'_>, initial: &[u8]) -> Result<(), LinkError> {
    let mut inbuf = [0u8; FRAME_IN_MAX];
    let mut out = [0u8; FRAME_OUT_MAX];
    let mut filled = initial.len();
    inbuf
        .get_mut(..filled)
        .ok_or(LinkError::FrameTooLarge)?
        .copy_from_slice(initial);
    loop {
        filled = process_frames(socket, &mut inbuf, filled, &mut out).await?;
        let free = inbuf
            .get_mut(filled..)
            .filter(|f| !f.is_empty())
            .ok_or(LinkError::FrameTooLarge)?;
        match select(socket.read(free), TELEMETRY.receive()).await {
            Either::First(Ok(0)) => return Ok(()),
            Either::First(Ok(n)) => filled = filled.saturating_add(n).min(FRAME_IN_MAX),
            Either::First(Err(e)) => return Err(LinkError::Tcp(e)),
            Either::Second(sample) => {
                let n = codec::encode_telemetry(&sample, &mut out)?;
                write_all(socket, out.get(..n).ok_or(LinkError::Protocol)?).await?;
            }
        }
    }
}

/// Handles one accepted connection from request head to close.
async fn handle_connection(socket: &mut TcpSocket<'_>) -> Result<(), LinkError> {
    let mut request = [0u8; REQUEST_MAX];
    let (head_len, filled) = match read_request(socket, &mut request).await {
        Ok(v) => v,
        Err(LinkError::RequestTooLarge) => {
            write_all(socket, RESPONSE_TOO_LARGE).await?;
            return Err(LinkError::RequestTooLarge);
        }
        Err(e) => return Err(e),
    };
    let head = request.get(..head_len).ok_or(LinkError::Protocol)?;
    let mut response = [0u8; FRAME_OUT_MAX];
    match codec::accept_handshake(head, &mut response) {
        Ok(n) => {
            write_all(socket, response.get(..n).ok_or(LinkError::Protocol)?).await?;
            let rest = request.get(head_len..filled).ok_or(LinkError::Protocol)?;
            serve_session(socket, rest).await
        }
        Err(LinkError::NotImplemented) => write_all(socket, RESPONSE_NOT_IMPLEMENTED).await,
        Err(e) => {
            write_all(socket, RESPONSE_BAD_REQUEST).await?;
            Err(e)
        }
    }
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
            Ok(()) => defmt::info!("link: connection closed"),
            Err(e) => defmt::warn!("link: connection ended: {}", e),
        }
        socket.close();
        // Let the FIN go out before the socket is dropped and its slot reused.
        if let Err(e) = socket.flush().await {
            defmt::debug!("link: flush on close failed {}", e);
        }
    }
}
