//! # web-core
//!
//! The pure state of the middleware web frontend: everything the browser
//! shows, and every rule for how it changes, with no I/O and no UI toolkit.
//! The eframe shell in `web/` renders [`AppState`], turns user input and
//! WebSocket events into [`Msg`]s, passes them to [`update`] and performs
//! the returned [`Effect`]s. The crate builds for the host and for
//! `wasm32-unknown-unknown`.
//!
//! ## Modules
//!
//! - [`state`]: [`AppState`], [`Msg`], [`Effect`] and the reducer
//!   [`update`]; connection lifecycle ([`Connection`]) and model hash
//!   comparison ([`HashMatch`]).
//! - [`mod@catalog`]: resolves state machine, state and event names to the wire
//!   ids the generated enums use; [`enabled_events`].
//! - [`mod@layout`]: deterministic layered diagram layout ([`layout()`]).
//! - [`telemetry`]: bounded telemetry history.
//! - [`events`]: bounded log of injected events matched to Acks by
//!   sequence number.
//! - [`traces`]: requirement and trace tables for the model view.
//! - [`ring`]: the fixed-capacity [`Ring`] buffer behind both.
//!
//! ## Traceability
//! - REQ-LNK-040: pure reducer ([`state`])
//! - REQ-LNK-041: hash match/mismatch ([`state::AppState::hash_match`])
//! - REQ-LNK-042: deterministic layout ([`mod@layout`])
//! - REQ-LNK-043: enabled events per state ([`mod@catalog`])
//! - REQ-LNK-044: bounded history and seq/Ack matching ([`ring`],
//!   [`telemetry`], [`events`])

pub mod catalog;
pub mod events;
pub mod layout;
pub mod ring;
pub mod state;
pub mod telemetry;
pub mod traces;

pub use catalog::{
    catalog, enabled_events, EnabledEvent, EventId, MachineId, MachineInfo, StateId,
};
pub use layout::{layout, Layout};
pub use ring::Ring;
pub use state::{update, AppState, Connection, Effect, HashMatch, Msg};
