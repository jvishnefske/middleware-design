#![no_std]
//! # middleware-link
//!
//! The device-to-browser link: a typed message protocol and a pure
//! WebSocket codec, shared by the firmware, the std device simulator and
//! the browser frontend (built for `wasm32-unknown-unknown`).
//!
//! ## Layers
//!
//! - [`protocol`]: the link messages ([`protocol::LinkMessage`]: `Hello`,
//!   `Heartbeat`, `InjectEvent`, `Ack` and the three `middleware`
//!   telemetry messages), CBOR-encoded with minicbor behind `middleware`'s
//!   `FrameHeader`. [`protocol::encode_frame`] and
//!   [`protocol::decode_frame`] map one message to one frame and reject
//!   truncated, padded, mismatched or unknown frames.
//! - [`ws`]: RFC 6455 opening handshake and frame codec over byte slices,
//!   with incremental decoding via [`ws::Parse`].
//! - [`transport`]: one link frame per final binary WebSocket message.
//!
//! The crate does no I/O, holds no state between calls and has no entropy
//! source: callers own sockets and buffers and supply client nonces and
//! masking keys.
//!
//! ## Fixed limits
//!
//! | constant | value | meaning |
//! |---|---|---|
//! | [`protocol::MAX_PAYLOAD_LEN`] | 64 | largest link payload |
//! | [`protocol::MAX_FRAME_LEN`] | 72 | largest link frame |
//! | [`transport::MAX_WS_MESSAGE_LEN`] | 86 | largest WebSocket frame carrying a link frame |
//! | [`ws::handshake::MAX_HANDSHAKE_LEN`] | 1024 | largest HTTP upgrade header block |
//! | [`ws::handshake::UPGRADE_RESPONSE_LEN`] | 129 | the 101 response |
//! | [`ws::frame::MAX_HEADER_LEN`] | 14 | largest WebSocket frame header |
//!
//! Exceeding any limit is an error value, never truncation or a panic. The
//! WebSocket payload limit is a parameter of [`ws::decode_frame`], so the
//! device can pass [`transport::MAX_WS_MESSAGE_LEN`] while a std tool may
//! allow more.
//!
//! ## Platform
//!
//! `#![no_std]`, no `alloc`, no `unsafe`; every loop is bounded by an input
//! or output slice length. Evidence that it builds for `thumbv6m-none-eabi`
//! and `wasm32-unknown-unknown` with no `std` or `alloc` feature in its
//! dependency graph is in `tests/nostd_build.rs`.
//!
//! ## Cargo features
//!
//! - `defmt` (off by default): derives `defmt::Format` (defmt 0.3, the
//!   version the RP2040 firmware uses) for the public error and status
//!   enums [`protocol::LinkError`], [`protocol::AckStatus`],
//!   [`transport::TransportError`], [`ws::frame::FrameError`],
//!   [`ws::frame::Opcode`] and [`ws::handshake::HandshakeError`], so
//!   firmware can log them with `{}` instead of `defmt::Debug2Format`.
//!   The feature adds no `std` or `alloc` dependency; its thumbv6m build is
//!   checked in `tests/nostd_build.rs`.
//!
//! ## Traceability
//!
//! - REQ-LNK-010: link messages round-trip ([`protocol`])
//! - REQ-LNK-011: one frame per WebSocket binary message ([`protocol`],
//!   [`transport`])
//! - REQ-LNK-012: no_std and allocation-free (this crate root,
//!   `tests/nostd_build.rs`)
//! - REQ-LNK-020: upgrade parse and accept key ([`ws::handshake`])
//! - REQ-LNK-021: frame length forms, masking ([`ws::frame`])
//! - REQ-LNK-022: oversize input rejected ([`ws`], [`protocol`])

mod cursor;
pub mod protocol;
pub mod transport;
pub mod ws;
