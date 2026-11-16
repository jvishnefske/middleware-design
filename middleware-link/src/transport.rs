//! Link frames carried in WebSocket binary messages.
//!
//! Joins [`crate::protocol`] and [`crate::ws`]: one link frame
//! (header plus payload) is sent as exactly one final, binary WebSocket
//! frame, and a received WebSocket frame is accepted as a link message only
//! if it is final, binary and contains exactly one valid link frame
//! (REQ-LNK-011).
//!
//! The largest WebSocket frame this produces is [`MAX_WS_MESSAGE_LEN`]
//! bytes, which is also a sufficient `max_payload` for
//! [`decode_frame`](crate::ws::decode_frame) on the link.
//!
//! # Traceability
//!
//! - REQ-LNK-011: one header and one payload per WebSocket binary message

use crate::protocol::{self, FrameHeader, LinkError, LinkMessage, MAX_FRAME_LEN};
use crate::ws::frame::{self, Frame, FrameError, FrameHead, Opcode};

/// Largest WebSocket frame carrying one link frame: the largest link frame
/// plus the largest WebSocket header.
pub const MAX_WS_MESSAGE_LEN: usize = MAX_FRAME_LEN + frame::MAX_HEADER_LEN;

/// Errors joining the two layers.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// The link frame was invalid.
    Link(LinkError),
    /// The WebSocket frame could not be written.
    Frame(FrameError),
    /// The WebSocket frame is not a binary data frame.
    NotBinary(Opcode),
    /// The WebSocket frame is a fragment (FIN clear); the link never
    /// fragments.
    Fragmented,
}

/// Encodes `msg` as a link frame wrapped in one final binary WebSocket
/// frame, masked with `mask` when given (client side). Returns the bytes
/// written; `out` of [`MAX_WS_MESSAGE_LEN`] bytes always suffices.
///
/// # Errors
///
/// [`TransportError::Link`] if the link frame cannot be encoded,
/// [`TransportError::Frame`] if `out` is too small.
pub fn encode_ws_message(
    seq: u16,
    msg: &LinkMessage,
    mask: Option<[u8; 4]>,
    out: &mut [u8],
) -> Result<usize, TransportError> {
    let mut link = [0u8; MAX_FRAME_LEN];
    let n = protocol::encode_frame(seq, msg, &mut link).map_err(TransportError::Link)?;
    let payload = link
        .get(..n)
        .ok_or(TransportError::Link(LinkError::BufferTooSmall))?;
    let head = FrameHead {
        fin: true,
        opcode: Opcode::Binary,
        mask,
    };
    frame::encode_frame(head, payload, out).map_err(TransportError::Frame)
}

/// Accepts a decoded WebSocket frame as one link message.
///
/// # Errors
///
/// [`TransportError::NotBinary`] for any opcode but binary,
/// [`TransportError::Fragmented`] if FIN is clear, and
/// [`TransportError::Link`] if the payload is not exactly one link frame.
pub fn decode_ws_message(ws: &Frame<'_>) -> Result<(FrameHeader, LinkMessage), TransportError> {
    if ws.opcode != Opcode::Binary {
        return Err(TransportError::NotBinary(ws.opcode));
    }
    if !ws.fin {
        return Err(TransportError::Fragmented);
    }
    protocol::decode_frame(ws.payload).map_err(TransportError::Link)
}

// test code: a panic is a test failure, which is the intended reporting mechanism
#[cfg_attr(test, allow(clippy::expect_used, clippy::panic))]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Ack, AckStatus, InjectEvent, StateMachineTelemetry};
    use crate::ws::{decode_frame, Parse, Role};

    /// A client-masked InjectEvent and a server Ack each travel as one
    /// binary WebSocket message and decode back on the other side.
    /// Verifies: REQ-LNK-011
    #[test]
    fn link_message_travels_in_one_ws_binary_message() {
        let cases = [
            (
                LinkMessage::InjectEvent(InjectEvent {
                    seq: 9,
                    machine: 1,
                    event: 2,
                }),
                Some([1, 2, 3, 4]),
                Role::Server,
            ),
            (
                LinkMessage::Ack(Ack {
                    seq: 9,
                    status: AckStatus::Accepted,
                }),
                None,
                Role::Client,
            ),
            (
                LinkMessage::StateMachine(StateMachineTelemetry::new(1, 2, 3, 1)),
                None,
                Role::Client,
            ),
        ];
        for (msg, mask, role) in cases {
            let mut link = [0u8; MAX_FRAME_LEN];
            let m = protocol::encode_frame(42, &msg, &mut link).expect("fits");
            let expected = Frame {
                fin: true,
                opcode: Opcode::Binary,
                payload: link.get(..m).expect("m <= len"),
            };
            let mut wire = [0u8; MAX_WS_MESSAGE_LEN];
            let n = encode_ws_message(42, &msg, mask, &mut wire).expect("fits");
            let input = wire.get_mut(..n).expect("n <= len");
            // The received WebSocket frame is exactly one final binary frame
            // holding the (unmasked) link frame, and nothing else.
            assert_eq!(
                decode_frame(input, role, MAX_WS_MESSAGE_LEN),
                Ok(Parse::Complete {
                    value: expected,
                    consumed: n
                })
            );
            let (header, back) = decode_ws_message(&expected).expect("one link frame");
            assert_eq!((header.sequence, back), (42, msg));
        }
    }

    /// Text, control and fragmented WebSocket frames, and a binary frame
    /// holding a link frame plus a stray byte, are not accepted as link
    /// messages.
    /// Verifies: REQ-LNK-011
    #[test]
    fn non_link_ws_frames_are_rejected() {
        let link = [0x83, 0x03, 0x07, 0x02, 0x81, 0x00];
        let text = Frame {
            fin: true,
            opcode: Opcode::Text,
            payload: &link,
        };
        assert_eq!(
            decode_ws_message(&text),
            Err(TransportError::NotBinary(Opcode::Text))
        );
        let ping = Frame {
            opcode: Opcode::Ping,
            ..text
        };
        assert_eq!(
            decode_ws_message(&ping),
            Err(TransportError::NotBinary(Opcode::Ping))
        );
        let fragment = Frame {
            fin: false,
            opcode: Opcode::Binary,
            payload: &link,
        };
        assert_eq!(
            decode_ws_message(&fragment),
            Err(TransportError::Fragmented)
        );
        let ok = Frame {
            fin: true,
            ..fragment
        };
        assert!(decode_ws_message(&ok).is_ok());
        let two = [0x83, 0x03, 0x07, 0x02, 0x81, 0x00, 0x00];
        let padded = Frame {
            payload: &two,
            ..ok
        };
        assert_eq!(
            decode_ws_message(&padded),
            Err(TransportError::Link(LinkError::TrailingBytes))
        );
    }

    /// An output buffer too small for the WebSocket frame is reported.
    /// Verifies: REQ-LNK-022
    #[test]
    fn short_output_is_rejected() {
        let msg = LinkMessage::Ack(Ack {
            seq: 1,
            status: AckStatus::Disabled,
        });
        let mut out = [0u8; 4];
        assert_eq!(
            encode_ws_message(0, &msg, None, &mut out),
            Err(TransportError::Frame(FrameError::BufferTooSmall))
        );
    }
}
