//! # device-sim
//!
//! A hardware-free stand-in for the board: it runs the same pure device
//! core as the firmware (`middleware_device::step`) and serves the device
//! link (`middleware_link`) over a real WebSocket on localhost, so the
//! browser frontend can be developed and tested without an RP2040.
//!
//! ## Behaviour
//!
//! - Listens on `127.0.0.1:8765` by default (`--addr`), WebSocket path
//!   `/ws`. Any other path gets `404 Not Found`.
//! - **Origin allowlist** (REQ-LNK-023). Right after the upgrade request is
//!   parsed and before the `101` reply, the request's `Origin` is checked
//!   with `middleware_link::ws::handshake::check_origin`. A request without
//!   `Origin` comes from a non-browser client and is allowed. A present
//!   `Origin` must equal one of the allowed origins
//!   (`http://127.0.0.1:8080` and `http://localhost:8080`, the
//!   `trunk serve` defaults, plus every `--allow-origin`), otherwise the
//!   reply is `403 Forbidden` and the connection is closed without a
//!   `Hello`. This stops an unrelated web page in the user's browser from
//!   opening the link and injecting events (cross-site WebSocket
//!   hijacking).
//! - Each accepted connection gets its own device state, starting from
//!   power-on, so sessions are independent and a reconnect restarts the
//!   device. At most [`args::MAX_SESSIONS`] sessions run at once; further
//!   connections get `503 Service Unavailable`.
//! - Per session: `Hello` first, then a 100 Hz tick ([`session::TICK`]);
//!   `StateMachine`, `Control` and `Pid` telemetry every `--decimate`-th
//!   tick (default 5, i.e. 20 Hz), `Heartbeat` once per simulated second.
//!   Simulated time advances by exactly 10 ms per tick, so telemetry is
//!   deterministic even if the host scheduler is late.
//! - Client frames are read between ticks. An `InjectEvent` is queued and
//!   applied on the next tick, whose `Ack` is sent before that tick's
//!   telemetry. Ping is answered with Pong, Close with Close.
//!
//! ## Layout (functional core, imperative shell)
//!
//! - [`args`]: command-line parsing into a [`Config`], pure.
//! - [`session`]: handshake decision, frame classification, the per-session
//!   state machine, frame encoding, the tick deadline and read timeout, and
//!   the I/O error classification, all pure functions over bytes and
//!   values.
//! - [`server`]: the thin socket and thread layer ([`serve`]).
//!
//! ## Traceability
//!
//! - REQ-LNK-023: Origin allowlist before the 101 reply ([`session`],
//!   [`server`])
//! - REQ-LNK-034: link protocol served over a real WebSocket on localhost
//!   (`tests/sim_link.rs`)

pub mod args;
pub mod server;
pub mod session;

pub use args::Config;
pub use server::serve;
