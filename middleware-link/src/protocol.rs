//! Device link protocol: typed messages and one-frame-per-message codec.
//!
//! Every link message travels as one *frame*: the CBOR-encoded
//! [`FrameHeader`] from `middleware` followed immediately by the
//! CBOR-encoded payload. The header's `msg_type` selects the payload type and
//! its `payload_len` is the exact payload size in bytes. On the WebSocket
//! transport one binary message carries exactly one frame (REQ-LNK-011).
//!
//! # Message set
//!
//! The wire ids are [`MessageType`], re-exported from `middleware` so the
//! telemetry stream and the link share one closed set:
//!
//! | id | [`MessageType`]          | [`LinkMessage`] variant | direction        |
//! |----|--------------------------|-------------------------|------------------|
//! | 0  | `ControlTelemetry`       | `Control`               | device → browser |
//! | 1  | `PidTelemetry`           | `Pid`                   | device → browser |
//! | 2  | `StateMachineTelemetry`  | `StateMachine`          | device → browser |
//! | 3  | `Heartbeat`              | `Heartbeat`             | device → browser |
//! | 4  | `Command`                | `InjectEvent`           | browser → device |
//! | 5  | `Ack`                    | `Ack`                   | device → browser |
//! | 6  | `Hello`                  | `Hello`                 | device → browser |
//!
//! The mapping is total in both directions, so [`LinkMessage::message_type`]
//! and [`decode_frame`] agree on every id; any other id is rejected with
//! [`LinkError::UnknownMessageType`].
//!
//! # Limits
//!
//! - [`MAX_HEADER_LEN`] (8 bytes): the largest encoded header.
//! - [`MAX_PAYLOAD_LEN`] (64 bytes): payload scratch space used by
//!   [`encode_frame`]; the largest current payload (`ControlTelemetry`) is
//!   30 bytes.
//! - [`MAX_FRAME_LEN`] = header + payload: an output buffer of this size
//!   always holds any frame.
//!
//! # Traceability
//!
//! - REQ-LNK-010: Hello, Heartbeat, InjectEvent and Ack messages, CBOR
//!   encoded with minicbor, round-trip exactly
//! - REQ-LNK-011: one header plus one payload per frame; truncated, padded
//!   or mismatched frames are rejected
//! - REQ-LNK-012: no heap; all buffers are caller slices or fixed arrays

use minicbor::{Decode, Decoder, Encode};

pub use middleware::telemetry::{
    ControlTelemetry, FrameHeader, MessageType, PidTelemetry, StateMachineTelemetry,
};

/// Largest encoded [`FrameHeader`]: array head, one-byte type and two
/// three-byte `u16` values.
pub const MAX_HEADER_LEN: usize = 8;

/// Largest payload [`encode_frame`] accepts. Every [`LinkMessage`] variant
/// fits with room to spare (the largest, `Control`, is 30 bytes).
pub const MAX_PAYLOAD_LEN: usize = 64;

/// Output size that always holds one encoded frame.
pub const MAX_FRAME_LEN: usize = MAX_HEADER_LEN + MAX_PAYLOAD_LEN;

/// Firmware version reported in [`Hello`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct FirmwareVersion {
    /// Incompatible protocol or behaviour changes.
    #[n(0)]
    pub major: u16,
    /// Backwards-compatible additions.
    #[n(1)]
    pub minor: u16,
    /// Fixes only.
    #[n(2)]
    pub patch: u16,
}

/// First message the device sends on a new link session.
///
/// The browser compares `model_hash` with the hash of the model it has
/// loaded and warns on a mismatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct Hello {
    /// FNV-1a 64 hash of the model the firmware was generated from.
    #[n(0)]
    pub model_hash: u64,
    /// Firmware version.
    #[n(1)]
    pub fw_version: FirmwareVersion,
    /// Number of state machines in the model; valid `machine` ids are
    /// `0..machine_count`.
    #[n(2)]
    pub machine_count: u8,
}

/// Periodic keepalive from the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct Heartbeat {
    /// Milliseconds since the device started.
    #[n(0)]
    pub uptime_ms: u64,
}

/// Browser request to feed one event into one state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct InjectEvent {
    /// Request id chosen by the browser; echoed in the matching [`Ack`].
    #[n(0)]
    pub seq: u16,
    /// Target state machine index.
    #[n(1)]
    pub machine: u8,
    /// Event discriminant of the target machine's generated event enum.
    #[n(2)]
    pub event: u16,
}

/// Outcome of an [`InjectEvent`] request.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cbor(index_only)]
pub enum AckStatus {
    /// The event was passed to the state machine and it took a transition.
    #[n(0)]
    Accepted,
    /// The state machine has no transition for this event in its current
    /// state, or a guard blocked it.
    #[n(1)]
    RejectedByFsm,
    /// `machine` or `event` is not a valid index for this model.
    #[n(2)]
    OutOfRange,
    /// The firmware was built without the `event-injection` feature.
    #[n(3)]
    Disabled,
}

/// Device reply to an [`InjectEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct Ack {
    /// `seq` of the request being answered.
    #[n(0)]
    pub seq: u16,
    /// Outcome.
    #[n(1)]
    pub status: AckStatus,
}

/// Every message that can travel over the link, one variant per
/// [`MessageType`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LinkMessage {
    /// Control loop telemetry (`MessageType::ControlTelemetry`).
    Control(ControlTelemetry),
    /// PID internals (`MessageType::PidTelemetry`).
    Pid(PidTelemetry),
    /// State machine telemetry (`MessageType::StateMachineTelemetry`).
    StateMachine(StateMachineTelemetry),
    /// Keepalive (`MessageType::Heartbeat`).
    Heartbeat(Heartbeat),
    /// Event injection request (`MessageType::Command`).
    InjectEvent(InjectEvent),
    /// Injection reply (`MessageType::Ack`).
    Ack(Ack),
    /// Session greeting (`MessageType::Hello`).
    Hello(Hello),
}

impl LinkMessage {
    /// Wire id carried in the frame header for this message.
    pub fn message_type(&self) -> MessageType {
        match self {
            LinkMessage::Control(_) => MessageType::ControlTelemetry,
            LinkMessage::Pid(_) => MessageType::PidTelemetry,
            LinkMessage::StateMachine(_) => MessageType::StateMachineTelemetry,
            LinkMessage::Heartbeat(_) => MessageType::Heartbeat,
            LinkMessage::InjectEvent(_) => MessageType::Command,
            LinkMessage::Ack(_) => MessageType::Ack,
            LinkMessage::Hello(_) => MessageType::Hello,
        }
    }
}

/// Errors from [`encode_frame`] and [`decode_frame`].
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    /// The output buffer cannot hold the encoded frame.
    BufferTooSmall,
    /// The payload does not fit in [`MAX_PAYLOAD_LEN`].
    PayloadTooLarge,
    /// The input ends before the header or the declared payload is complete.
    Truncated,
    /// Bytes remain after the declared payload, or the payload's CBOR value
    /// ends before `payload_len` bytes.
    TrailingBytes,
    /// The header names a message id outside [`MessageType`].
    UnknownMessageType(u8),
    /// The header or payload is not the expected CBOR shape.
    Malformed,
}

/// Encodes `msg` as one frame (header then payload) into `out`.
///
/// Returns the number of bytes written. `out` of [`MAX_FRAME_LEN`] bytes is
/// always large enough.
///
/// # Errors
///
/// - [`LinkError::PayloadTooLarge`] if the payload exceeds
///   [`MAX_PAYLOAD_LEN`].
/// - [`LinkError::BufferTooSmall`] if `out` cannot hold the frame. Bytes
///   already written to `out` are then meaningless.
/// - [`LinkError::Malformed`] if a message's `Encode` implementation fails
///   for a reason other than space.
pub fn encode_frame(seq: u16, msg: &LinkMessage, out: &mut [u8]) -> Result<usize, LinkError> {
    let mut payload = [0u8; MAX_PAYLOAD_LEN];
    let payload_len = match msg {
        LinkMessage::Control(m) => encode_into(m, &mut payload),
        LinkMessage::Pid(m) => encode_into(m, &mut payload),
        LinkMessage::StateMachine(m) => encode_into(m, &mut payload),
        LinkMessage::Heartbeat(m) => encode_into(m, &mut payload),
        LinkMessage::InjectEvent(m) => encode_into(m, &mut payload),
        LinkMessage::Ack(m) => encode_into(m, &mut payload),
        LinkMessage::Hello(m) => encode_into(m, &mut payload),
    }
    .map_err(|e| match e {
        LinkError::BufferTooSmall => LinkError::PayloadTooLarge,
        other => other,
    })?;
    let payload_bytes = payload
        .get(..payload_len)
        .ok_or(LinkError::PayloadTooLarge)?;
    let wire_len = u16::try_from(payload_len).map_err(|_| LinkError::PayloadTooLarge)?;
    let header = FrameHeader::new(msg.message_type(), seq, wire_len);
    let header_len = encode_into(&header, out)?;
    let end = header_len
        .checked_add(payload_len)
        .ok_or(LinkError::BufferTooSmall)?;
    let dest = out
        .get_mut(header_len..end)
        .ok_or(LinkError::BufferTooSmall)?;
    dest.copy_from_slice(payload_bytes);
    Ok(end)
}

/// Decodes one complete frame occupying all of `bytes`.
///
/// # Errors
///
/// - [`LinkError::Truncated`] if `bytes` ends inside the header or before
///   `payload_len` payload bytes.
/// - [`LinkError::TrailingBytes`] if more than `payload_len` bytes follow
///   the header, or the payload value is shorter than `payload_len`.
/// - [`LinkError::UnknownMessageType`] for an id outside [`MessageType`].
/// - [`LinkError::Malformed`] for any other CBOR shape error.
pub fn decode_frame(bytes: &[u8]) -> Result<(FrameHeader, LinkMessage), LinkError> {
    let (header, header_len) = decode_header(bytes)?;
    let payload = bytes.get(header_len..).ok_or(LinkError::Truncated)?;
    let declared = usize::from(header.payload_len);
    if payload.len() < declared {
        return Err(LinkError::Truncated);
    }
    if payload.len() > declared {
        return Err(LinkError::TrailingBytes);
    }
    let mut d = Decoder::new(payload);
    let msg = match header.msg_type {
        MessageType::ControlTelemetry => d.decode().map(LinkMessage::Control),
        MessageType::PidTelemetry => d.decode().map(LinkMessage::Pid),
        MessageType::StateMachineTelemetry => d.decode().map(LinkMessage::StateMachine),
        MessageType::Heartbeat => d.decode().map(LinkMessage::Heartbeat),
        MessageType::Command => d.decode().map(LinkMessage::InjectEvent),
        MessageType::Ack => d.decode().map(LinkMessage::Ack),
        MessageType::Hello => d.decode().map(LinkMessage::Hello),
    }
    // The length already matched, so running out of input here means the
    // header's length disagrees with the payload's own structure.
    .map_err(|_| LinkError::Malformed)?;
    if d.position() != payload.len() {
        return Err(LinkError::TrailingBytes);
    }
    Ok((header, msg))
}

/// Decodes the header at the start of `bytes`, returning it and its encoded
/// length. Reads the same layout `FrameHeader`'s derived `Encode` writes
/// (a definite array of three: type index, sequence, payload length), and
/// reports an undefined type index as [`LinkError::UnknownMessageType`]
/// rather than a generic decode error.
fn decode_header(bytes: &[u8]) -> Result<(FrameHeader, usize), LinkError> {
    let mut d = Decoder::new(bytes);
    if d.array().map_err(map_decode_error)? != Some(3) {
        return Err(LinkError::Malformed);
    }
    let raw_type = d.u8().map_err(map_decode_error)?;
    let msg_type = MessageType::from_u8(raw_type).ok_or(LinkError::UnknownMessageType(raw_type))?;
    let sequence = d.u16().map_err(map_decode_error)?;
    let payload_len = d.u16().map_err(map_decode_error)?;
    Ok((
        FrameHeader::new(msg_type, sequence, payload_len),
        d.position(),
    ))
}

/// Maps a minicbor decode error to a link error: end of input means the
/// frame is truncated, anything else is a shape error.
fn map_decode_error(e: minicbor::decode::Error) -> LinkError {
    if e.is_end_of_input() {
        LinkError::Truncated
    } else {
        LinkError::Malformed
    }
}

/// CBOR-encodes `value` into the front of `out` and returns its length.
fn encode_into<T: Encode<()>>(value: &T, out: &mut [u8]) -> Result<usize, LinkError> {
    let capacity = out.len();
    let mut encoder = minicbor::Encoder::new(&mut *out);
    encoder.encode(value).map_err(|e| {
        if e.is_write() {
            LinkError::BufferTooSmall
        } else {
            LinkError::Malformed
        }
    })?;
    capacity
        .checked_sub(encoder.writer().len())
        .ok_or(LinkError::BufferTooSmall)
}

// test code: a panic is a test failure, which is the intended reporting
// mechanism; float_cmp is not needed because messages compare via PartialEq
// on bit-identical round trips.
#[cfg_attr(test, allow(clippy::expect_used, clippy::panic))]
#[cfg(test)]
mod tests {
    use super::*;

    /// One maximal-valued instance of every message type.
    fn all_messages() -> [LinkMessage; 7] {
        [
            LinkMessage::Control(ControlTelemetry::new(
                u64::MAX,
                f32::MAX,
                f32::MIN,
                -1.5,
                0.25,
            )),
            LinkMessage::Pid(PidTelemetry::new(1.0, -2.0, f32::MAX, true)),
            LinkMessage::StateMachine(StateMachineTelemetry::new(
                u16::MAX,
                u64::MAX,
                u64::MAX,
                u8::MAX,
            )),
            LinkMessage::Heartbeat(Heartbeat {
                uptime_ms: u64::MAX,
            }),
            LinkMessage::InjectEvent(InjectEvent {
                seq: u16::MAX,
                machine: u8::MAX,
                event: u16::MAX,
            }),
            LinkMessage::Ack(Ack {
                seq: u16::MAX,
                status: AckStatus::Disabled,
            }),
            LinkMessage::Hello(Hello {
                model_hash: u64::MAX,
                fw_version: FirmwareVersion {
                    major: u16::MAX,
                    minor: u16::MAX,
                    patch: u16::MAX,
                },
                machine_count: u8::MAX,
            }),
        ]
    }

    fn encode(seq: u16, msg: &LinkMessage) -> ([u8; MAX_FRAME_LEN], usize) {
        let mut buf = [0u8; MAX_FRAME_LEN];
        let n = encode_frame(seq, msg, &mut buf).expect("fits in MAX_FRAME_LEN");
        (buf, n)
    }

    /// Every message, at maximal field values, encodes into a
    /// `MAX_FRAME_LEN` buffer and decodes back to an equal message with the
    /// right header type, sequence and payload length.
    /// Verifies: REQ-LNK-010, REQ-LNK-011
    #[test]
    fn every_message_round_trips_through_a_frame() {
        for (seq, msg) in (0u16..).zip(all_messages()) {
            let (buf, n) = encode(seq, &msg);
            let frame = buf.get(..n).expect("n <= buf");
            let (header, back) = decode_frame(frame).expect("decodes");
            assert_eq!(back, msg);
            assert_eq!(header.msg_type, msg.message_type());
            assert_eq!(header.sequence, seq);
            assert!(usize::from(header.payload_len) <= MAX_PAYLOAD_LEN);
        }
    }

    /// Hello, Heartbeat, InjectEvent and Ack round-trip at zero and at
    /// maximal values, and each AckStatus survives.
    /// Verifies: REQ-LNK-010
    #[test]
    fn link_messages_round_trip_at_boundaries() {
        let mut cases = [LinkMessage::Heartbeat(Heartbeat { uptime_ms: 0 }); 10];
        let statuses = [
            AckStatus::Accepted,
            AckStatus::RejectedByFsm,
            AckStatus::OutOfRange,
            AckStatus::Disabled,
        ];
        for (slot, status) in cases.iter_mut().zip(statuses) {
            *slot = LinkMessage::Ack(Ack { seq: 0, status });
        }
        let rest = [
            LinkMessage::Hello(Hello {
                model_hash: 0,
                fw_version: FirmwareVersion {
                    major: 0,
                    minor: 0,
                    patch: 0,
                },
                machine_count: 0,
            }),
            LinkMessage::Hello(Hello {
                model_hash: 0xcbf2_9ce4_8422_2325,
                fw_version: FirmwareVersion {
                    major: 1,
                    minor: 2,
                    patch: 3,
                },
                machine_count: 2,
            }),
            LinkMessage::InjectEvent(InjectEvent {
                seq: 0,
                machine: 0,
                event: 0,
            }),
            LinkMessage::InjectEvent(InjectEvent {
                seq: 1,
                machine: 1,
                event: 300,
            }),
            LinkMessage::Heartbeat(Heartbeat { uptime_ms: 1 }),
        ];
        for (slot, msg) in cases.iter_mut().skip(statuses.len()).zip(rest) {
            *slot = msg;
        }
        for msg in cases {
            let (buf, n) = encode(u16::MAX, &msg);
            let (_, back) = decode_frame(buf.get(..n).expect("n <= buf")).expect("decodes");
            assert_eq!(back, msg);
        }
    }

    /// Exact wire bytes: `Heartbeat { uptime_ms: 1000 }` with sequence 7 is
    /// header `[3, 7, 4]` = `83 03 07 04` followed by payload `[1000]` =
    /// `81 19 03 e8`. `Ack { seq: 0x0102, status: RejectedByFsm }` with
    /// sequence 0 is `83 05 00 05` + `82 19 01 02 01`.
    /// Verifies: REQ-LNK-010, REQ-LNK-011
    #[test]
    fn exact_frame_bytes() {
        let (buf, n) = encode(7, &LinkMessage::Heartbeat(Heartbeat { uptime_ms: 1000 }));
        assert_eq!(
            buf.get(..n),
            Some(&[0x83, 0x03, 0x07, 0x04, 0x81, 0x19, 0x03, 0xe8][..])
        );
        let ack = LinkMessage::Ack(Ack {
            seq: 0x0102,
            status: AckStatus::RejectedByFsm,
        });
        let (buf, n) = encode(0, &ack);
        assert_eq!(
            buf.get(..n),
            Some(&[0x83, 0x05, 0x00, 0x05, 0x82, 0x19, 0x01, 0x02, 0x01][..])
        );
    }

    /// The hand-written header reader agrees with `FrameHeader`'s derived
    /// `Decode` on every message type.
    /// Verifies: REQ-LNK-011
    #[test]
    fn header_reader_matches_derived_decoder() {
        for msg in all_messages() {
            let (buf, n) = encode(0x1234, &msg);
            let frame = buf.get(..n).expect("n <= buf");
            let (header, len) = decode_header(frame).expect("header decodes");
            let mut d = Decoder::new(frame);
            let derived: FrameHeader = d.decode().expect("derived decode");
            assert_eq!(header, derived);
            assert_eq!(len, d.position());
        }
    }

    /// Fault injection: every strict prefix of every encoded frame, from the
    /// empty slice to one byte short, is rejected as truncated.
    /// Verifies: REQ-LNK-011
    #[test]
    fn every_truncation_is_rejected() {
        for msg in all_messages() {
            let (buf, n) = encode(1, &msg);
            for cut in 0..n {
                let got = decode_frame(buf.get(..cut).expect("cut < n"));
                assert_eq!(got, Err(LinkError::Truncated), "{msg:?} cut at {cut}/{n}");
            }
        }
    }

    /// Fault injection: one or more bytes after the declared payload are
    /// rejected; so is a header whose length is larger than the payload's
    /// CBOR value (padding inside the declared length).
    /// Verifies: REQ-LNK-011
    #[test]
    fn trailing_bytes_are_rejected() {
        let msg = LinkMessage::Heartbeat(Heartbeat { uptime_ms: 1000 });
        let (mut buf, n) = encode(7, &msg);
        for extra in 1..=4 {
            let frame = buf.get(..n + extra).expect("buf has room");
            assert_eq!(decode_frame(frame), Err(LinkError::TrailingBytes));
        }
        // Declare 5 payload bytes and append one padding byte.
        *buf.get_mut(3).expect("length byte") = 0x05;
        *buf.get_mut(n).expect("room") = 0x00;
        let padded = buf.get(..n + 1).expect("room");
        assert_eq!(decode_frame(padded), Err(LinkError::TrailingBytes));
    }

    /// Fault injection: a header whose length is shorter than the payload's
    /// CBOR value, so the value runs past the declared end, is malformed.
    /// Verifies: REQ-LNK-011
    #[test]
    fn short_declared_length_is_rejected() {
        // Header says 3 payload bytes; payload [1000] needs 4.
        let frame = [0x83, 0x03, 0x07, 0x03, 0x81, 0x19, 0x03];
        assert_eq!(decode_frame(&frame), Err(LinkError::Malformed));
    }

    /// Fault injection: undefined message ids (7 and `u8::MAX`) are rejected
    /// as unknown; a non-array header or a payload of the wrong type is
    /// malformed.
    /// Verifies: REQ-LNK-011
    #[test]
    fn unknown_type_and_bad_shape_are_rejected() {
        let unknown = [0x83, 0x07, 0x00, 0x00];
        assert_eq!(
            decode_frame(&unknown),
            Err(LinkError::UnknownMessageType(7))
        );
        let unknown_max = [0x83, 0x18, 0xff, 0x00, 0x00];
        assert_eq!(
            decode_frame(&unknown_max),
            Err(LinkError::UnknownMessageType(u8::MAX))
        );
        // array(2) header
        assert_eq!(decode_frame(&[0x82, 0x03, 0x00]), Err(LinkError::Malformed));
        // map instead of array
        assert_eq!(decode_frame(&[0xa0]), Err(LinkError::Malformed));
        // Heartbeat payload [true] instead of [u64]
        let wrong = [0x83, 0x03, 0x00, 0x02, 0x81, 0xf5];
        assert_eq!(decode_frame(&wrong), Err(LinkError::Malformed));
        // Ack status index 4 is not an AckStatus
        let bad_status = [0x83, 0x05, 0x00, 0x03, 0x82, 0x00, 0x04];
        assert_eq!(decode_frame(&bad_status), Err(LinkError::Malformed));
    }

    /// An output buffer one byte short of the frame is reported, never
    /// overrun; the exact size succeeds.
    /// Verifies: REQ-LNK-011, REQ-LNK-012
    #[test]
    fn small_output_buffer_is_reported() {
        for msg in all_messages() {
            let (_, n) = encode(0, &msg);
            let mut exact = [0u8; MAX_FRAME_LEN];
            let exact = exact.get_mut(..n).expect("n <= MAX");
            assert_eq!(encode_frame(0, &msg, exact), Ok(n));
            let mut short = [0u8; MAX_FRAME_LEN];
            let short = short.get_mut(..n - 1).expect("n >= 1");
            assert_eq!(encode_frame(0, &msg, short), Err(LinkError::BufferTooSmall));
        }
    }

    /// Boundary: an output buffer too short for the frame header itself,
    /// from empty to one byte short of the header, is reported as
    /// `BufferTooSmall` rather than overrun.
    /// Verifies: REQ-LNK-011, REQ-LNK-012
    #[test]
    fn output_shorter_than_header_is_reported() {
        for msg in all_messages() {
            let (buf, n) = encode(0, &msg);
            let (header, _) = decode_frame(buf.get(..n).expect("n <= buf")).expect("decodes");
            let header_len = n - usize::from(header.payload_len);
            for len in 0..header_len {
                let mut out = [0u8; MAX_HEADER_LEN];
                let short = out.get_mut(..len).expect("len < MAX_HEADER_LEN");
                assert_eq!(encode_frame(0, &msg, short), Err(LinkError::BufferTooSmall));
            }
        }
    }

    /// A value that writes one byte and then fails on purpose, for a reason
    /// other than space.
    struct HalfEncodable;

    impl Encode<()> for HalfEncodable {
        fn encode<W: minicbor::encode::Write>(
            &self,
            e: &mut minicbor::Encoder<W>,
            _: &mut (),
        ) -> Result<(), minicbor::encode::Error<W::Error>> {
            e.u8(0)?;
            Err(minicbor::encode::Error::message("not encodable"))
        }
    }

    /// Fault injection on the encoder's error mapping: a write that does not
    /// fit is `BufferTooSmall`, while an `Encode` failure for any other
    /// reason is `Malformed`, not a buffer-size error.
    /// Verifies: REQ-LNK-010, REQ-LNK-012
    #[test]
    fn encode_failures_are_classified() {
        assert_eq!(
            encode_into(&HalfEncodable, &mut []),
            Err(LinkError::BufferTooSmall)
        );
        let mut out = [0u8; MAX_FRAME_LEN];
        assert_eq!(
            encode_into(&HalfEncodable, &mut out),
            Err(LinkError::Malformed)
        );
    }

    /// The message-type mapping is a bijection onto `MessageType`: each of
    /// the seven ids is produced by exactly one variant.
    /// Verifies: REQ-LNK-010
    #[test]
    fn message_type_mapping_is_total() {
        let mut seen = [false; 7];
        for msg in all_messages() {
            let id = usize::from(msg.message_type().to_u8());
            let slot = seen.get_mut(id).expect("id < 7");
            assert!(!*slot, "id {id} produced twice");
            *slot = true;
        }
        assert!(seen.iter().all(|s| *s));
    }
}
