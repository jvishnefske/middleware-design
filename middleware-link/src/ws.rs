//! Pure, allocation-free WebSocket (RFC 6455) codec.
//!
//! This module performs no I/O. Every function takes the bytes received so
//! far, or a caller-owned output slice, and returns a value; the firmware,
//! the std simulator and the browser-side tests each wrap it in their own
//! socket loop.
//!
//! - [`handshake`]: HTTP upgrade request/response parse and write, and the
//!   `Sec-WebSocket-Accept` key (SHA-1 via `sha1_smol`, base64 by a bounded
//!   in-crate encoder).
//! - [`frame`]: frame header encode/decode with the 7/16/64-bit length forms,
//!   masking, a closed [`frame::Opcode`] set and a caller-chosen
//!   payload limit.
//!
//! Incremental input is handled by [`Parse`]: a decoder returns
//! [`Parse::Incomplete`] when it needs more bytes, the decoded value and the
//! number of bytes it used when complete, or an error. Limits are enforced
//! as early as possible, so oversize input is refused rather than buffered.
//!
//! # Traceability
//!
//! - REQ-LNK-020: upgrade request parse and accept key ([`handshake`])
//! - REQ-LNK-021: frame lengths, masked and unmasked ([`frame`])
//! - REQ-LNK-022: oversize handshakes and frames rejected ([`handshake`],
//!   [`frame`])

mod base64;
pub mod frame;
pub mod handshake;

pub use frame::{
    apply_mask, decode_frame, encode_frame, Frame, FrameError, FrameHead, Opcode, Role,
};
pub use handshake::{
    accept_key, parse_upgrade_request, parse_upgrade_response, write_upgrade_request,
    write_upgrade_response, AcceptKey, HandshakeError, UpgradeRequest, WebSocketKey,
};

/// Result of feeding the bytes received so far to an incremental decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parse<T> {
    /// More bytes are needed; nothing was consumed.
    Incomplete,
    /// A complete item was decoded.
    Complete {
        /// The decoded item.
        value: T,
        /// Bytes of input it occupied; any further bytes start the next item.
        consumed: usize,
    },
}
