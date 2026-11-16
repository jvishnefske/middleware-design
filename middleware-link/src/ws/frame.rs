//! RFC 6455 §5 frame header encode/decode, masking and size limits.
//!
//! [`decode_frame`] works on the bytes received so far and returns
//! [`Parse::Incomplete`] until a whole frame is present, then the frame with
//! its payload unmasked in place. [`encode_frame`] writes one frame, masked
//! when a key is given (client to server) and unmasked otherwise (server to
//! client).
//!
//! # Checks on decode
//!
//! - RSV1..3 must be zero (no extension is negotiated): [`FrameError::ReservedBits`].
//! - Opcodes 3..=7 and 0xB..=0xF are reserved: [`FrameError::ReservedOpcode`].
//! - A server ([`Role::Server`]) requires masked frames, a client requires
//!   unmasked ones (RFC 6455 §5.1).
//! - The length must use the shortest form (§5.2) and the 64-bit form's
//!   most significant bit must be zero.
//! - Control frames (close, ping, pong) must have FIN set and at most 125
//!   payload bytes (§5.5); a close payload cannot be exactly one byte.
//! - The payload must not exceed the caller's `max_payload`. This is checked
//!   as soon as the length field is read, before the payload arrives, so an
//!   oversize frame is refused without buffering it (REQ-LNK-022).
//!
//! Fragmented data messages are decoded frame by frame (FIN and
//! [`Opcode::Continuation`] are reported) but not reassembled; the link
//! protocol sends each message as a single final frame. Text payloads are
//! not UTF-8 validated, since the link uses binary frames only.
//!
//! # Traceability
//!
//! - REQ-LNK-021: 7/16/64-bit lengths, masked and unmasked
//! - REQ-LNK-022: oversize frames rejected with an error

use crate::cursor::{Cursor, Overflow};
use crate::ws::Parse;

/// Largest frame header: 2 bytes, 8-byte extended length, 4-byte mask key.
pub const MAX_HEADER_LEN: usize = 14;

/// Largest payload a control frame may carry.
pub const MAX_CONTROL_PAYLOAD: usize = 125;

/// Frame opcode, the closed set defined by RFC 6455 §5.2.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opcode {
    /// 0x0: continues a fragmented message.
    Continuation,
    /// 0x1: UTF-8 text.
    Text,
    /// 0x2: binary data.
    Binary,
    /// 0x8: connection close.
    Close,
    /// 0x9: ping.
    Ping,
    /// 0xA: pong.
    Pong,
}

impl Opcode {
    /// The 4-bit wire value.
    pub fn to_u8(self) -> u8 {
        match self {
            Opcode::Continuation => 0x0,
            Opcode::Text => 0x1,
            Opcode::Binary => 0x2,
            Opcode::Close => 0x8,
            Opcode::Ping => 0x9,
            Opcode::Pong => 0xA,
        }
    }

    /// True for close, ping and pong.
    pub fn is_control(self) -> bool {
        matches!(self, Opcode::Close | Opcode::Ping | Opcode::Pong)
    }
}

impl TryFrom<u8> for Opcode {
    type Error = FrameError;

    /// Maps a 4-bit wire value to an opcode.
    ///
    /// # Errors
    ///
    /// [`FrameError::ReservedOpcode`] for any value that is not a defined
    /// opcode (including values above 0xF).
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x0 => Ok(Opcode::Continuation),
            0x1 => Ok(Opcode::Text),
            0x2 => Ok(Opcode::Binary),
            0x8 => Ok(Opcode::Close),
            0x9 => Ok(Opcode::Ping),
            0xA => Ok(Opcode::Pong),
            other => Err(FrameError::ReservedOpcode(other)),
        }
    }
}

/// Which end of the connection is decoding, which fixes the masking rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Decoding client-to-server frames: they must be masked.
    Server,
    /// Decoding server-to-client frames: they must not be masked.
    Client,
}

/// Frame-level protocol violations.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// An RSV bit is set.
    ReservedBits,
    /// The opcode is reserved.
    ReservedOpcode(u8),
    /// A server received an unmasked frame.
    MaskRequired,
    /// A client received a masked frame.
    UnexpectedMask,
    /// The length used a longer form than necessary.
    NonMinimalLength,
    /// The 64-bit length has its most significant bit set.
    LengthHighBitSet,
    /// A control frame is fragmented (FIN clear).
    FragmentedControlFrame,
    /// A control frame payload exceeds [`MAX_CONTROL_PAYLOAD`].
    ControlFrameTooLong,
    /// A close frame payload is one byte (it must be 0 or at least 2).
    InvalidClosePayload,
    /// The payload exceeds the caller's limit.
    PayloadTooLarge {
        /// Length declared by the frame (or requested for encoding).
        len: u64,
        /// The limit in force.
        max: usize,
    },
    /// The output buffer cannot hold the encoded frame.
    BufferTooSmall,
}

impl From<Overflow> for FrameError {
    fn from(_: Overflow) -> Self {
        FrameError::BufferTooSmall
    }
}

/// A decoded frame whose payload has been unmasked in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    /// FIN: this is the final fragment of its message.
    pub fin: bool,
    /// Opcode.
    pub opcode: Opcode,
    /// Payload, already unmasked.
    pub payload: &'a [u8],
}

/// Header fields for [`encode_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHead {
    /// FIN bit.
    pub fin: bool,
    /// Opcode.
    pub opcode: Opcode,
    /// Masking key: `Some` for client-to-server frames, `None` for
    /// server-to-client frames.
    pub mask: Option<[u8; 4]>,
}

impl FrameHead {
    /// A final, unmasked frame, as a server sends.
    pub fn server(opcode: Opcode) -> Self {
        Self {
            fin: true,
            opcode,
            mask: None,
        }
    }

    /// A final frame masked with `key`, as a client sends. The caller
    /// supplies the key; RFC 6455 §5.3 asks for it to be unpredictable.
    pub fn client(opcode: Opcode, key: [u8; 4]) -> Self {
        Self {
            fin: true,
            opcode,
            mask: Some(key),
        }
    }
}

/// XORs `data` with the repeating 4-byte `key` (RFC 6455 §5.3). Applying it
/// twice restores the input.
pub fn apply_mask(key: [u8; 4], data: &mut [u8]) {
    for (byte, k) in data.iter_mut().zip(key.iter().cycle()) {
        *byte ^= *k;
    }
}

/// Length of the header [`encode_frame`] writes for `payload_len` bytes.
pub fn header_len(payload_len: usize, masked: bool) -> usize {
    let base = match payload_len {
        0..=125 => 2,
        126..=0xFFFF => 4,
        _ => 10,
    };
    if masked {
        base + 4
    } else {
        base
    }
}

/// Encodes one frame into `out` and returns the number of bytes written.
///
/// The shortest length form is used. With a mask key the payload is
/// written masked; `payload` itself is not modified.
///
/// # Errors
///
/// - [`FrameError::FragmentedControlFrame`] or
///   [`FrameError::ControlFrameTooLong`] for an invalid control frame.
/// - [`FrameError::BufferTooSmall`] if `out` is shorter than
///   [`header_len`] plus the payload.
pub fn encode_frame(head: FrameHead, payload: &[u8], out: &mut [u8]) -> Result<usize, FrameError> {
    if head.opcode.is_control() {
        if !head.fin {
            return Err(FrameError::FragmentedControlFrame);
        }
        if payload.len() > MAX_CONTROL_PAYLOAD {
            return Err(FrameError::ControlFrameTooLong);
        }
    }
    let fin_bit = if head.fin { 0x80 } else { 0x00 };
    let mask_bit = if head.mask.is_some() { 0x80 } else { 0x00 };
    let mut cursor = Cursor::new(out);
    cursor.put_u8(fin_bit | head.opcode.to_u8())?;
    let len = payload.len();
    if let Ok(short) = u8::try_from(len) {
        if usize::from(short) <= MAX_CONTROL_PAYLOAD {
            cursor.put_u8(mask_bit | short)?;
        } else {
            cursor.put_u8(mask_bit | 126)?;
            cursor.put(&u16::from(short).to_be_bytes())?;
        }
    } else if let Ok(medium) = u16::try_from(len) {
        cursor.put_u8(mask_bit | 126)?;
        cursor.put(&medium.to_be_bytes())?;
    } else {
        let long = u64::try_from(len).map_err(|_| FrameError::PayloadTooLarge {
            len: u64::MAX,
            max: usize::MAX,
        })?;
        cursor.put_u8(mask_bit | 127)?;
        cursor.put(&long.to_be_bytes())?;
    }
    if let Some(key) = head.mask {
        cursor.put(&key)?;
    }
    let dest = cursor.reserve(len)?;
    dest.copy_from_slice(payload);
    if let Some(key) = head.mask {
        apply_mask(key, dest);
    }
    Ok(cursor.position())
}

/// Decodes the frame at the start of `buf`, unmasking its payload in place.
///
/// `buf` holds the bytes received so far. Returns [`Parse::Incomplete`]
/// (without modifying `buf`) until the whole frame is present, then the
/// frame and the number of bytes it occupied; bytes after that belong to
/// the next frame.
///
/// # Errors
///
/// Any [`FrameError`] listed in the module documentation. Errors are
/// reported as soon as the offending header field has arrived.
pub fn decode_frame(
    buf: &mut [u8],
    role: Role,
    max_payload: usize,
) -> Result<Parse<Frame<'_>>, FrameError> {
    let (Some(&b0), Some(&b1)) = (buf.first(), buf.get(1)) else {
        return Ok(Parse::Incomplete);
    };
    if b0 & 0x70 != 0 {
        return Err(FrameError::ReservedBits);
    }
    let fin = b0 & 0x80 != 0;
    let opcode = Opcode::try_from(b0 & 0x0F)?;
    let masked = b1 & 0x80 != 0;
    match (role, masked) {
        (Role::Server, false) => return Err(FrameError::MaskRequired),
        (Role::Client, true) => return Err(FrameError::UnexpectedMask),
        _ => {}
    }
    if opcode.is_control() && !fin {
        return Err(FrameError::FragmentedControlFrame);
    }

    let (len, len_end) = match b1 & 0x7F {
        126 => {
            let Some(ext) = buf.get(2..4).and_then(|s| <[u8; 2]>::try_from(s).ok()) else {
                return Ok(Parse::Incomplete);
            };
            let len = u16::from_be_bytes(ext);
            if len < 126 {
                return Err(FrameError::NonMinimalLength);
            }
            (u64::from(len), 4usize)
        }
        127 => {
            let Some(ext) = buf.get(2..10).and_then(|s| <[u8; 8]>::try_from(s).ok()) else {
                return Ok(Parse::Incomplete);
            };
            let len = u64::from_be_bytes(ext);
            if len & (1 << 63) != 0 {
                return Err(FrameError::LengthHighBitSet);
            }
            if len <= 0xFFFF {
                return Err(FrameError::NonMinimalLength);
            }
            (len, 10usize)
        }
        short => (u64::from(short), 2usize),
    };
    if opcode.is_control() && len > 125 {
        return Err(FrameError::ControlFrameTooLong);
    }
    if opcode == Opcode::Close && len == 1 {
        return Err(FrameError::InvalidClosePayload);
    }
    let too_large = FrameError::PayloadTooLarge {
        len,
        max: max_payload,
    };
    let payload_len = usize::try_from(len).map_err(|_| too_large)?;
    if payload_len > max_payload {
        return Err(too_large);
    }

    let mask = if masked {
        let Some(key) = buf
            .get(len_end..len_end + 4)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
        else {
            return Ok(Parse::Incomplete);
        };
        Some(key)
    } else {
        None
    };
    let header_end = if masked { len_end + 4 } else { len_end };
    let total = header_end.checked_add(payload_len).ok_or(too_large)?;
    // `header_end <= total`, so this is `None` exactly when fewer than
    // `total` bytes have arrived.
    let Some(payload) = buf.get_mut(header_end..total) else {
        return Ok(Parse::Incomplete);
    };
    if let Some(key) = mask {
        apply_mask(key, payload);
    }
    Ok(Parse::Complete {
        value: Frame {
            fin,
            opcode,
            payload,
        },
        consumed: total,
    })
}

// test code: a panic is a test failure, which is the intended reporting
// mechanism; fixed vectors are indexed by literals.
#[cfg_attr(
    test,
    allow(clippy::expect_used, clippy::panic, clippy::indexing_slicing)
)]
#[cfg(test)]
mod tests {
    use super::*;

    const MASK: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];

    fn complete(p: Parse<Frame<'_>>) -> (Frame<'_>, usize) {
        match p {
            Parse::Complete { value, consumed } => (value, consumed),
            Parse::Incomplete => panic!("expected a complete frame"),
        }
    }

    fn encode(head: FrameHead, payload: &[u8], out: &mut [u8]) -> usize {
        encode_frame(head, payload, out).expect("fits")
    }

    /// RFC 6455 §5.7: single-frame unmasked text "Hello" is
    /// `81 05 48 65 6c 6c 6f`, both ways.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_unmasked_text_hello() {
        let wire = [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
        let mut out = [0u8; 16];
        let n = encode(FrameHead::server(Opcode::Text), b"Hello", &mut out);
        assert_eq!(&out[..n], &wire);
        let mut buf = wire;
        let (frame, consumed) = complete(decode_frame(&mut buf, Role::Client, 125).expect("valid"));
        assert_eq!(consumed, wire.len());
        assert_eq!(
            frame,
            Frame {
                fin: true,
                opcode: Opcode::Text,
                payload: b"Hello"
            }
        );
    }

    /// RFC 6455 §5.7: single-frame masked text "Hello" is
    /// `81 85 37 fa 21 3d 7f 9f 4d 51 58`, both ways.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_masked_text_hello() {
        let wire = [
            0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
        ];
        let mut out = [0u8; 16];
        let n = encode(FrameHead::client(Opcode::Text, MASK), b"Hello", &mut out);
        assert_eq!(&out[..n], &wire);
        let mut buf = wire;
        let (frame, consumed) = complete(decode_frame(&mut buf, Role::Server, 125).expect("valid"));
        assert_eq!(consumed, wire.len());
        assert_eq!(frame.payload, b"Hello");
        assert_eq!(frame.opcode, Opcode::Text);
    }

    /// RFC 6455 §5.7: fragmented unmasked text "Hel" + "lo" is
    /// `01 03 48 65 6c` then `80 02 6c 6f`; both fragments decode from one
    /// buffer, the first with FIN clear.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_fragmented_text() {
        let mut buf = [0x01, 0x03, 0x48, 0x65, 0x6c, 0x80, 0x02, 0x6c, 0x6f];
        let (first, n) = complete(decode_frame(&mut buf, Role::Client, 125).expect("valid"));
        assert_eq!(
            (first.fin, first.opcode, first.payload),
            (false, Opcode::Text, &b"Hel"[..])
        );
        assert_eq!(n, 5);
        let (second, m) = complete(decode_frame(&mut buf[n..], Role::Client, 125).expect("valid"));
        assert_eq!(
            (second.fin, second.opcode, second.payload),
            (true, Opcode::Continuation, &b"lo"[..])
        );
        assert_eq!(m, 4);
    }

    /// RFC 6455 §5.7: encoding "Hel" with FIN clear and "lo" as a final
    /// continuation gives exactly `01 03 48 65 6c` and `80 02 6c 6f`.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_fragmented_text_encodes() {
        let mut out = [0u8; 16];
        let first = FrameHead {
            fin: false,
            ..FrameHead::server(Opcode::Text)
        };
        let n = encode(first, b"Hel", &mut out);
        assert_eq!(&out[..n], &[0x01, 0x03, 0x48, 0x65, 0x6c]);
        let m = encode(FrameHead::server(Opcode::Continuation), b"lo", &mut out);
        assert_eq!(&out[..m], &[0x80, 0x02, 0x6c, 0x6f]);
    }

    /// RFC 6455 §5.5.1: a close frame with no payload or with a two-byte
    /// status code (1000) is valid; only a one-byte body is refused.
    /// Verifies: REQ-LNK-021
    #[test]
    fn close_frame_with_empty_or_status_payload_decodes() {
        let mut empty = [0x88, 0x00];
        let (frame, n) = complete(decode_frame(&mut empty, Role::Client, 125).expect("valid"));
        assert_eq!(
            (frame.fin, frame.opcode, frame.payload, n),
            (true, Opcode::Close, &[][..], 2)
        );
        let mut status = [0x88, 0x02, 0x03, 0xE8];
        let (frame, n) = complete(decode_frame(&mut status, Role::Client, 125).expect("valid"));
        assert_eq!(
            (frame.opcode, frame.payload, n),
            (Opcode::Close, &[0x03, 0xE8][..], 4)
        );
    }

    /// RFC 6455 §5.7: unmasked ping "Hello" `89 05 ...` and the masked pong
    /// reply `8a 85 37 fa 21 3d 7f 9f 4d 51 58`.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_ping_and_pong() {
        let ping = [0x89, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
        let mut buf = ping;
        let (frame, _) = complete(decode_frame(&mut buf, Role::Client, 125).expect("valid"));
        assert_eq!((frame.opcode, frame.payload), (Opcode::Ping, &b"Hello"[..]));
        let mut out = [0u8; 16];
        let n = encode(
            FrameHead::client(Opcode::Pong, MASK),
            frame.payload,
            &mut out,
        );
        assert_eq!(
            &out[..n],
            &[0x8a, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58]
        );
        let (pong, _) = complete(decode_frame(&mut out[..n], Role::Server, 125).expect("valid"));
        assert_eq!((pong.opcode, pong.payload), (Opcode::Pong, &b"Hello"[..]));
    }

    /// RFC 6455 §5.7: a 256-byte unmasked binary frame uses the 16-bit form
    /// `82 7E 01 00`.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_256_byte_binary_uses_16_bit_length() {
        let payload = [0xA5u8; 256];
        let mut out = [0u8; 300];
        let n = encode(FrameHead::server(Opcode::Binary), &payload, &mut out);
        assert_eq!(n, 4 + 256);
        assert_eq!(&out[..4], &[0x82, 0x7E, 0x01, 0x00]);
        assert_eq!(header_len(256, false), 4);
        let (frame, consumed) =
            complete(decode_frame(&mut out[..n], Role::Client, 256).expect("valid"));
        assert_eq!((frame.payload, consumed), (&payload[..], n));
    }

    /// RFC 6455 §5.7: a 64 KiB unmasked binary frame uses the 64-bit form
    /// `82 7F 00 00 00 00 00 01 00 00`; the masked form round-trips too.
    /// Verifies: REQ-LNK-021
    #[test]
    fn rfc_64k_binary_uses_64_bit_length() {
        const LEN: usize = 65536;
        let mut payload = [0u8; LEN];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = u8::try_from(i % 251).expect("< 256");
        }
        let mut out = [0u8; LEN + MAX_HEADER_LEN];
        let n = encode(FrameHead::server(Opcode::Binary), &payload, &mut out);
        assert_eq!(n, 10 + LEN);
        assert_eq!(
            &out[..10],
            &[0x82, 0x7F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00]
        );
        let (frame, _) = complete(decode_frame(&mut out[..n], Role::Client, LEN).expect("valid"));
        assert_eq!(frame.payload, &payload[..]);

        let n = encode(FrameHead::client(Opcode::Binary, MASK), &payload, &mut out);
        assert_eq!(n, MAX_HEADER_LEN + LEN);
        assert_eq!(out[1], 0xFF);
        let (frame, _) = complete(decode_frame(&mut out[..n], Role::Server, LEN).expect("valid"));
        assert_eq!(frame.payload, &payload[..]);
    }

    /// Length-form boundaries 0, 125, 126, 65535 and 65536, masked and
    /// unmasked, round-trip and use the documented header length.
    /// Verifies: REQ-LNK-021
    #[test]
    fn length_form_boundaries_round_trip() {
        static PAYLOAD: [u8; 65536] = [0x5A; 65536];
        let mut out = [0u8; 65536 + MAX_HEADER_LEN];
        for len in [0usize, 1, 125, 126, 127, 65535, 65536] {
            for (head, role) in [
                (FrameHead::server(Opcode::Binary), Role::Client),
                (FrameHead::client(Opcode::Binary, MASK), Role::Server),
            ] {
                let n = encode(head, &PAYLOAD[..len], &mut out);
                assert_eq!(n, header_len(len, head.mask.is_some()) + len);
                let (frame, consumed) =
                    complete(decode_frame(&mut out[..n], role, 65536).expect("valid"));
                assert_eq!((frame.payload.len(), consumed), (len, n));
                assert!(frame.payload.iter().all(|b| *b == 0x5A));
            }
        }
    }

    /// Incremental decode: every strict prefix of a masked 16-bit-length
    /// frame is incomplete and leaves the buffer untouched; the full frame
    /// then decodes.
    /// Verifies: REQ-LNK-021
    #[test]
    fn partial_input_is_incomplete() {
        let payload = [0x11u8; 200];
        let mut wire = [0u8; 256];
        let n = encode(FrameHead::client(Opcode::Binary, MASK), &payload, &mut wire);
        for cut in 0..n {
            let mut buf = wire;
            let got = decode_frame(&mut buf[..cut], Role::Server, 1024);
            assert_eq!(got, Ok(Parse::Incomplete), "cut {cut}");
            assert_eq!(buf, wire, "incomplete decode modified the buffer");
        }
        let (frame, consumed) =
            complete(decode_frame(&mut wire[..n], Role::Server, 1024).expect("valid"));
        assert_eq!((frame.payload, consumed), (&payload[..], n));
    }

    /// Incremental decode of the 64-bit length form: until all eight
    /// extended length bytes have arrived the frame is incomplete, and the
    /// buffer is left untouched.
    /// Verifies: REQ-LNK-021
    #[test]
    fn partial_64_bit_length_is_incomplete() {
        let header = [0x82, 0x7F, 0, 0, 0, 0, 0, 1, 0, 0];
        for cut in 2..header.len() {
            let mut buf = header;
            let got = decode_frame(&mut buf[..cut], Role::Client, 65536);
            assert_eq!(got, Ok(Parse::Incomplete), "cut {cut}");
            assert_eq!(buf, header, "incomplete decode modified the buffer");
        }
    }

    /// Oversize: a frame whose declared length exceeds the limit is refused
    /// from its header alone (7-, 16- and 64-bit forms, and the largest
    /// legal 64-bit length), before any payload arrives.
    /// Verifies: REQ-LNK-022
    #[test]
    fn oversize_frames_are_rejected_from_the_header() {
        let max = 64usize;
        let cases: [(&[u8], u64); 4] = [
            (&[0x82, 0x41], 65),
            (&[0x82, 0x7E, 0x01, 0x00], 256),
            (&[0x82, 0x7F, 0, 0, 0, 0, 0, 1, 0, 0], 65536),
            (
                &[0x82, 0x7F, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                i64::MAX.unsigned_abs(),
            ),
        ];
        for (header, len) in cases {
            let mut buf = [0u8; 16];
            buf[..header.len()].copy_from_slice(header);
            assert_eq!(
                decode_frame(&mut buf[..header.len()], Role::Client, max),
                Err(FrameError::PayloadTooLarge { len, max })
            );
        }
        // Exactly at the limit is fine.
        let mut out = [0u8; 80];
        let n = encode(FrameHead::server(Opcode::Binary), &[0u8; 64], &mut out);
        assert!(decode_frame(&mut out[..n], Role::Client, max).is_ok());
    }

    /// Encoding into a buffer one byte short is an error, never a truncated
    /// frame.
    /// Verifies: REQ-LNK-022
    #[test]
    fn short_output_buffer_is_rejected() {
        let payload = [0u8; 200];
        let mut out = [0u8; 256];
        let n = encode(FrameHead::client(Opcode::Binary, MASK), &payload, &mut out);
        assert_eq!(
            encode_frame(
                FrameHead::client(Opcode::Binary, MASK),
                &payload,
                &mut out[..n - 1]
            ),
            Err(FrameError::BufferTooSmall)
        );
    }

    /// Fault injection: RSV bits, reserved opcodes, wrong masking for the
    /// role, non-minimal lengths, a set 64-bit MSB and invalid control
    /// frames are each rejected with their own error.
    /// Verifies: REQ-LNK-021
    #[test]
    fn protocol_violations_are_rejected() {
        let cases: [(&[u8], Role, FrameError); 12] = [
            (&[0xC2, 0x00], Role::Client, FrameError::ReservedBits),
            (&[0xA2, 0x00], Role::Client, FrameError::ReservedBits),
            (&[0x92, 0x00], Role::Client, FrameError::ReservedBits),
            (&[0x83, 0x00], Role::Client, FrameError::ReservedOpcode(3)),
            (&[0x8F, 0x00], Role::Client, FrameError::ReservedOpcode(0xF)),
            (&[0x82, 0x00], Role::Server, FrameError::MaskRequired),
            (
                &[0x82, 0x80, 0, 0, 0, 0],
                Role::Client,
                FrameError::UnexpectedMask,
            ),
            (
                &[0x82, 0x7E, 0x00, 0x7D],
                Role::Client,
                FrameError::NonMinimalLength,
            ),
            (
                &[0x82, 0x7F, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF],
                Role::Client,
                FrameError::NonMinimalLength,
            ),
            (
                &[0x82, 0x7F, 0x80, 0, 0, 0, 0, 0, 0, 0],
                Role::Client,
                FrameError::LengthHighBitSet,
            ),
            (
                &[0x09, 0x00],
                Role::Client,
                FrameError::FragmentedControlFrame,
            ),
            (
                &[0x89, 0x7E, 0x00, 0x7E],
                Role::Client,
                FrameError::ControlFrameTooLong,
            ),
        ];
        for (bytes, role, expected) in cases {
            let mut buf = [0u8; 16];
            buf[..bytes.len()].copy_from_slice(bytes);
            let got = decode_frame(&mut buf[..bytes.len()], role, usize::MAX);
            assert_eq!(got, Err(expected), "{bytes:02x?}");
        }
        let mut close1 = [0x88, 0x01, 0x03];
        assert_eq!(
            decode_frame(&mut close1, Role::Client, 125),
            Err(FrameError::InvalidClosePayload)
        );
        let mut out = [0u8; 256];
        let big = [0u8; 126];
        assert_eq!(
            encode_frame(FrameHead::server(Opcode::Ping), &big, &mut out),
            Err(FrameError::ControlFrameTooLong)
        );
        let fragmented = FrameHead {
            fin: false,
            ..FrameHead::server(Opcode::Close)
        };
        assert_eq!(
            encode_frame(fragmented, &[], &mut out),
            Err(FrameError::FragmentedControlFrame)
        );
    }

    /// The opcode set is closed: exactly the six defined 4-bit values map to
    /// an opcode and back; all others, up to `u8::MAX`, are reserved.
    /// Verifies: REQ-LNK-021
    #[test]
    fn opcode_set_is_closed() {
        let mut defined = 0;
        for v in 0..=u8::MAX {
            match Opcode::try_from(v) {
                Ok(op) => {
                    defined += 1;
                    assert_eq!(op.to_u8(), v);
                    assert_eq!(op.is_control(), v >= 8);
                }
                Err(e) => assert_eq!(e, FrameError::ReservedOpcode(v)),
            }
        }
        assert_eq!(defined, 6);
    }

    /// Masking is an involution and uses the key cyclically.
    /// Verifies: REQ-LNK-021
    #[test]
    fn mask_is_involution() {
        let mut data = *b"Hello, world";
        apply_mask(MASK, &mut data);
        assert_eq!(&data[..5], &[0x7f, 0x9f, 0x4d, 0x51, 0x58]);
        apply_mask(MASK, &mut data);
        assert_eq!(&data, b"Hello, world");
    }
}
