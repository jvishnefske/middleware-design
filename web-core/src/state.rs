//! Application state and the reducer that is its only way to change.
//!
//! [`update`] takes the current [`AppState`] and one [`Msg`] and returns the
//! new state plus the [`Effect`]s the shell must perform. It does no I/O,
//! reads no clock and never panics: the shell turns UI events, WebSocket
//! events and timer ticks into messages, and carries out the effects
//! (open a socket, send bytes, close the socket).
//!
//! # Messages
//!
//! | [`Msg`] | effect on the state | effects |
//! |---|---|---|
//! | `ModelLoaded` | runs `middleware_model::check` at once; stores the diagnostics, or the checked model with its catalog, layouts and generated source | none |
//! | `ModelTextChanged` | stores the text; status becomes [`ModelStatus::Pending`] stamped with the latest clock (the check is debounced) | none |
//! | `AddressChanged` | sets the address field | none |
//! | `ConnectRequested` | `Connecting`; clears telemetry, statistics and the event log | `Disconnect` if a link was open, then `Connect` |
//! | `DisconnectRequested` | `Disconnected`; pending events abandoned | `Disconnect` if a link was open |
//! | `Connected` | `Connecting` becomes `Connected` without a Hello; ignored otherwise | none |
//! | `Disconnected` | `Connecting`/`Connected` becomes `Failed`; pending events abandoned; ignored otherwise | none |
//! | `BinaryReceived` | decodes one link frame; Hello, telemetry, heartbeat and Ack are applied; decode errors are counted and kept as the last error; frames while not connected and device-bound messages are counted as unexpected | none |
//! | `InjectRequested` | checks the request (connected, model loaded, machine and event exist, event enabled in the current state); records a pending event with the next sequence number, or stores the refusal | `Send` with the encoded `InjectEvent` frame |
//! | `Tick` | stores the clock; pending events older than the Ack timeout become `TimedOut`; a pending model edit quiet for [`CHECK_DEBOUNCE_MS`] is checked as for `ModelLoaded` | none |
//!
//! # Traceability
//! - REQ-LNK-040: state changes only through this pure reducer; model
//!   edits are re-checked once the editor is quiet for
//!   [`CHECK_DEBOUNCE_MS`], driven by [`Msg::Tick`]
//! - REQ-LNK-041: [`AppState::hash_match`] compares the device and model
//!   hashes
//! - REQ-LNK-043: injection is refused for events not enabled in the
//!   current state
//! - REQ-LNK-044: bounded telemetry and event log; Acks matched by sequence

use middleware_link::protocol::{
    decode_frame, encode_frame, Hello, InjectEvent, LinkError, LinkMessage, MAX_FRAME_LEN,
};
use middleware_model::{CheckedModel, Diagnostic, Stage};

use crate::catalog::{
    catalog, enabled_events, EnabledEvent, EventId, MachineId, MachineInfo, StateId,
};
use crate::events::{AckMatch, EventLog};
use crate::layout::{layout, Layout};
use crate::telemetry::Telemetry;

/// Address of the local device simulator.
pub const SIMULATOR_URL: &str = "ws://127.0.0.1:8765/ws";
/// Address of the board on its link-local interface.
pub const BOARD_URL: &str = "ws://169.254.1.61:80/ws";

/// How long the model text must go unedited, in milliseconds of the
/// [`Msg::Tick`] clock, before [`Msg::ModelTextChanged`] text is checked.
pub const CHECK_DEBOUNCE_MS: u64 = 300;

/// A model that passed every check, with everything derived from it.
#[derive(Debug, Clone)]
pub struct LoadedModel {
    checked: CheckedModel,
    machines: Vec<MachineInfo>,
    layouts: Vec<Layout>,
    source: Result<String, String>,
}

impl LoadedModel {
    /// The checked model.
    pub fn checked(&self) -> &CheckedModel {
        &self.checked
    }

    /// Catalogued state machines, indexed by machine id.
    pub fn machines(&self) -> &[MachineInfo] {
        &self.machines
    }

    /// One layout per machine, in machine order.
    pub fn layouts(&self) -> &[Layout] {
        &self.layouts
    }

    /// The generated Rust source, or why it could not be formatted.
    pub fn source(&self) -> Result<&str, &str> {
        self.source.as_deref().map_err(String::as_str)
    }

    /// The machine with wire id `id`.
    pub fn machine(&self, id: MachineId) -> Option<&MachineInfo> {
        self.machines.get(usize::from(id.0))
    }
}

/// Result of checking the model text.
#[derive(Debug, Clone)]
pub enum ModelStatus {
    /// No model text.
    Empty,
    /// The text failed a check stage.
    Invalid(Vec<Diagnostic>),
    /// The text is a valid model.
    Loaded(Box<LoadedModel>),
    /// The text was edited and is not checked yet; [`Msg::Tick`] checks it
    /// once [`CHECK_DEBOUNCE_MS`] have passed since the latest edit.
    Pending {
        /// [`Msg::Tick`] clock of the latest edit, in milliseconds.
        edited_ms: u64,
    },
}

/// The model being edited.
#[derive(Debug, Clone)]
pub struct ModelDoc {
    /// Display name, e.g. the file name.
    pub name: String,
    /// The YAML text.
    pub text: String,
    /// Outcome of checking `text`.
    pub status: ModelStatus,
}

impl Default for ModelDoc {
    fn default() -> Self {
        Self {
            name: String::new(),
            text: String::new(),
            status: ModelStatus::Empty,
        }
    }
}

impl ModelDoc {
    /// Checks `text` and builds the document.
    pub fn new(name: String, text: String) -> Self {
        let status = check_text(&text);
        Self { name, text, status }
    }

    /// Stores edited `text` unchecked, as [`ModelStatus::Pending`] stamped
    /// `edited_ms`.
    pub fn edited(name: String, text: String, edited_ms: u64) -> Self {
        Self {
            name,
            text,
            status: ModelStatus::Pending { edited_ms },
        }
    }

    /// The loaded model, if the text is checked and valid.
    pub fn loaded(&self) -> Option<&LoadedModel> {
        match &self.status {
            ModelStatus::Loaded(m) => Some(m),
            ModelStatus::Empty | ModelStatus::Invalid(_) | ModelStatus::Pending { .. } => None,
        }
    }

    /// Milliseconds from `now_ms` until a pending edit is due for checking
    /// (`Some(0)` when it is due now), or `None` when nothing is pending.
    /// The shell uses it to schedule the [`Msg::Tick`] that runs the check.
    pub fn check_due_in(&self, now_ms: u64) -> Option<u64> {
        match self.status {
            ModelStatus::Pending { edited_ms } => {
                Some(CHECK_DEBOUNCE_MS.saturating_sub(now_ms.saturating_sub(edited_ms)))
            }
            ModelStatus::Empty | ModelStatus::Invalid(_) | ModelStatus::Loaded(_) => None,
        }
    }

    /// Checks a pending edit if it is due at `now_ms`; any other document
    /// is returned unchanged.
    fn settle(self, now_ms: u64) -> Self {
        match self.check_due_in(now_ms) {
            Some(0) => Self::new(self.name, self.text),
            Some(_) | None => self,
        }
    }
}

/// Runs the model checks on `text`.
fn check_text(text: &str) -> ModelStatus {
    if text.trim().is_empty() {
        return ModelStatus::Empty;
    }
    match middleware_model::check(text) {
        Err(diagnostics) => ModelStatus::Invalid(diagnostics),
        Ok(checked) => match catalog(checked.model()) {
            Err(e) => ModelStatus::Invalid(vec![Diagnostic {
                stage: Stage::Generate,
                pointer: None,
                message: e.to_string(),
            }]),
            Ok(machines) => {
                let layouts = machines.iter().map(layout).collect();
                let source = checked.source();
                ModelStatus::Loaded(Box::new(LoadedModel {
                    checked,
                    machines,
                    layouts,
                    source,
                }))
            }
        },
    }
}

/// Link lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// No link, none requested.
    Disconnected,
    /// Socket opening.
    Connecting {
        /// Target address.
        url: String,
    },
    /// Socket open.
    Connected {
        /// Target address.
        url: String,
        /// The device's Hello, once received.
        hello: Option<Hello>,
    },
    /// The socket failed to open or closed unexpectedly.
    Failed {
        /// What the shell reported.
        reason: String,
    },
}

impl Connection {
    /// Whether a socket is open or opening.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Connection::Connecting { .. } | Connection::Connected { .. }
        )
    }
}

/// Comparison of the device's model hash with the loaded model's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashMatch {
    /// No valid model is loaded.
    NoModel,
    /// No Hello has been received on the current link.
    NoDevice,
    /// The hashes are equal.
    Match,
    /// The hashes differ.
    Mismatch {
        /// Hash reported by the device.
        device: u64,
        /// Hash of the loaded model text.
        model: u64,
    },
}

/// Link counters for the current session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkStats {
    /// Frames decoded successfully.
    pub frames: u64,
    /// Frames that failed to decode.
    pub decode_errors: u64,
    /// The most recent decode error.
    pub last_error: Option<LinkError>,
    /// Acks whose sequence number matched no pending event.
    pub unknown_acks: u64,
    /// Frames received while not connected, or messages a device never
    /// sends (`InjectEvent`).
    pub unexpected: u64,
}

/// Why an injection request was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectRefusal {
    /// No open link.
    NotConnected,
    /// No valid model is loaded.
    NoModel,
    /// The machine id is not in the model.
    UnknownMachine,
    /// The event id is not in the machine's event enum.
    UnknownEvent,
    /// The event has no transition from the machine's current state.
    NotEnabled {
        /// The target machine.
        machine: MachineId,
        /// The state the event was checked against.
        state: StateId,
    },
    /// The frame could not be encoded.
    Encode(LinkError),
}

/// Everything the frontend shows.
#[derive(Debug, Clone)]
pub struct AppState {
    /// The model being edited.
    pub model: ModelDoc,
    /// The address field.
    pub address: String,
    /// Link lifecycle.
    pub connection: Connection,
    /// Telemetry of the current session.
    pub telemetry: Telemetry,
    /// Injected events of the current session.
    pub events: EventLog,
    /// Sequence number for the next injected event.
    pub next_seq: u16,
    /// Link counters of the current session.
    pub stats: LinkStats,
    /// Outcome of the latest refused injection request; cleared by a
    /// successful one.
    pub last_refusal: Option<InjectRefusal>,
    /// Latest shell clock from [`Msg::Tick`], in milliseconds.
    pub now_ms: u64,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            model: ModelDoc::default(),
            address: SIMULATOR_URL.to_string(),
            connection: Connection::Disconnected,
            telemetry: Telemetry::default(),
            events: EventLog::default(),
            next_seq: 0,
            stats: LinkStats::default(),
            last_refusal: None,
            now_ms: 0,
        }
    }
}

impl AppState {
    /// The device's Hello on the current link.
    pub fn hello(&self) -> Option<&Hello> {
        match &self.connection {
            Connection::Connected { hello, .. } => hello.as_ref(),
            _ => None,
        }
    }

    /// Compares the device's model hash with the loaded model's.
    ///
    /// # Traceability
    /// - REQ-LNK-041: warn on hash mismatch
    pub fn hash_match(&self) -> HashMatch {
        match (self.model.loaded(), self.hello()) {
            (None, _) => HashMatch::NoModel,
            (Some(_), None) => HashMatch::NoDevice,
            (Some(m), Some(h)) if m.checked().hash() == h.model_hash => HashMatch::Match,
            (Some(m), Some(h)) => HashMatch::Mismatch {
                device: h.model_hash,
                model: m.checked().hash(),
            },
        }
    }

    /// The machine's reported state, or its initial state before any
    /// report.
    pub fn current_state(&self, machine: &MachineInfo) -> StateId {
        self.telemetry
            .state_of(machine.id)
            .unwrap_or(machine.initial)
    }

    /// Events offered for injection into `machine` in its current state.
    ///
    /// # Traceability
    /// - REQ-LNK-043: only events with a transition from the current state
    pub fn offered_events(&self, machine: &MachineInfo) -> Vec<EnabledEvent> {
        enabled_events(machine, self.current_state(machine))
    }
}

/// Inputs to the reducer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// A model was loaded from a file or the example; checked at once.
    ModelLoaded {
        /// Display name.
        name: String,
        /// YAML text.
        text: String,
    },
    /// The model text was edited; checked by a later [`Msg::Tick`] once
    /// the editor has been quiet for [`CHECK_DEBOUNCE_MS`].
    ModelTextChanged(String),
    /// The address field was edited.
    AddressChanged(String),
    /// The user asked to connect to an address.
    ConnectRequested(String),
    /// The user asked to disconnect.
    DisconnectRequested,
    /// The socket opened.
    Connected,
    /// The socket failed or closed.
    Disconnected {
        /// The shell's description.
        reason: String,
    },
    /// One binary WebSocket message arrived.
    BinaryReceived(Vec<u8>),
    /// The user asked to inject an event.
    InjectRequested {
        /// Target machine.
        machine: MachineId,
        /// Event to inject.
        event: EventId,
    },
    /// Clock tick from the shell; expires unacknowledged events and runs
    /// a due model check.
    Tick {
        /// Milliseconds on the shell's monotonic clock.
        now_ms: u64,
    },
}

/// I/O the shell performs for the reducer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Open a WebSocket to the address.
    Connect(String),
    /// Send one binary WebSocket message.
    Send(Vec<u8>),
    /// Close the WebSocket.
    Disconnect,
}

/// The reducer: the only way [`AppState`] changes.
///
/// See the module documentation for what each message does.
///
/// # Traceability
/// - REQ-LNK-040: pure reducer from state and message to new state
pub fn update(state: AppState, msg: Msg) -> (AppState, Vec<Effect>) {
    match msg {
        Msg::ModelLoaded { name, text } => (
            AppState {
                model: ModelDoc::new(name, text),
                ..state
            },
            Vec::new(),
        ),
        Msg::ModelTextChanged(text) => {
            let name = state.model.name.clone();
            (
                AppState {
                    model: ModelDoc::edited(name, text, state.now_ms),
                    ..state
                },
                Vec::new(),
            )
        }
        Msg::AddressChanged(address) => (AppState { address, ..state }, Vec::new()),
        Msg::ConnectRequested(url) => connect(state, url),
        Msg::DisconnectRequested => {
            let effects = if state.connection.is_active() {
                vec![Effect::Disconnect]
            } else {
                Vec::new()
            };
            (
                AppState {
                    connection: Connection::Disconnected,
                    events: state.events.abandon(),
                    ..state
                },
                effects,
            )
        }
        Msg::Connected => {
            let connection = match state.connection {
                Connection::Connecting { url } => Connection::Connected { url, hello: None },
                other => other,
            };
            (
                AppState {
                    connection,
                    ..state
                },
                Vec::new(),
            )
        }
        Msg::Disconnected { reason } => {
            if state.connection.is_active() {
                (
                    AppState {
                        connection: Connection::Failed { reason },
                        events: state.events.abandon(),
                        ..state
                    },
                    Vec::new(),
                )
            } else {
                (state, Vec::new())
            }
        }
        Msg::BinaryReceived(bytes) => (receive(state, &bytes), Vec::new()),
        Msg::InjectRequested { machine, event } => inject(state, machine, event),
        Msg::Tick { now_ms } => (
            AppState {
                now_ms,
                events: state.events.expire(now_ms),
                model: state.model.settle(now_ms),
                ..state
            },
            Vec::new(),
        ),
    }
}

/// Starts a new session to `url`, closing any open link first.
fn connect(state: AppState, url: String) -> (AppState, Vec<Effect>) {
    let mut effects = Vec::new();
    if state.connection.is_active() {
        effects.push(Effect::Disconnect);
    }
    effects.push(Effect::Connect(url.clone()));
    (
        AppState {
            address: url.clone(),
            connection: Connection::Connecting { url },
            telemetry: Telemetry::default(),
            events: EventLog::default(),
            stats: LinkStats::default(),
            last_refusal: None,
            ..state
        },
        effects,
    )
}

/// Decodes one frame and applies it.
fn receive(state: AppState, bytes: &[u8]) -> AppState {
    let stats = state.stats;
    if !matches!(state.connection, Connection::Connected { .. }) {
        return AppState {
            stats: LinkStats {
                unexpected: stats.unexpected.saturating_add(1),
                ..stats
            },
            ..state
        };
    }
    let msg = match decode_frame(bytes) {
        Err(e) => {
            return AppState {
                stats: LinkStats {
                    decode_errors: stats.decode_errors.saturating_add(1),
                    last_error: Some(e),
                    ..stats
                },
                ..state
            }
        }
        Ok((_, msg)) => msg,
    };
    let state = AppState {
        stats: LinkStats {
            frames: stats.frames.saturating_add(1),
            ..stats
        },
        ..state
    };
    apply(state, msg)
}

/// Applies one decoded message from the device.
fn apply(state: AppState, msg: LinkMessage) -> AppState {
    match msg {
        LinkMessage::Hello(h) => {
            let connection = match state.connection {
                Connection::Connected { url, .. } => Connection::Connected {
                    url,
                    hello: Some(h),
                },
                other => other,
            };
            AppState {
                connection,
                ..state
            }
        }
        LinkMessage::Control(m) => AppState {
            telemetry: state.telemetry.record_control(&m),
            ..state
        },
        LinkMessage::Pid(m) => AppState {
            telemetry: state.telemetry.record_pid(&m),
            ..state
        },
        LinkMessage::StateMachine(m) => AppState {
            telemetry: state.telemetry.record_state(&m),
            ..state
        },
        LinkMessage::Heartbeat(h) => AppState {
            telemetry: state.telemetry.record_heartbeat(h.uptime_ms),
            ..state
        },
        LinkMessage::Ack(ack) => {
            let (events, matched) = state.events.acknowledge(ack.seq, ack.status);
            let stats = match matched {
                AckMatch::Matched => state.stats,
                AckMatch::Unknown => LinkStats {
                    unknown_acks: state.stats.unknown_acks.saturating_add(1),
                    ..state.stats
                },
            };
            AppState {
                events,
                stats,
                ..state
            }
        }
        LinkMessage::InjectEvent(_) => AppState {
            stats: LinkStats {
                unexpected: state.stats.unexpected.saturating_add(1),
                ..state.stats
            },
            ..state
        },
    }
}

/// Checks an injection request and, if allowed, builds its frame.
fn inject_frame(
    state: &AppState,
    machine: MachineId,
    event: EventId,
) -> Result<Vec<u8>, InjectRefusal> {
    if !matches!(state.connection, Connection::Connected { .. }) {
        return Err(InjectRefusal::NotConnected);
    }
    let loaded = state.model.loaded().ok_or(InjectRefusal::NoModel)?;
    let info = loaded
        .machine(machine)
        .ok_or(InjectRefusal::UnknownMachine)?;
    info.event_name(event).ok_or(InjectRefusal::UnknownEvent)?;
    let current = state.current_state(info);
    if !enabled_events(info, current)
        .iter()
        .any(|e| e.event == event)
    {
        return Err(InjectRefusal::NotEnabled {
            machine,
            state: current,
        });
    }
    let msg = LinkMessage::InjectEvent(InjectEvent {
        seq: state.next_seq,
        machine: machine.0,
        event: event.0,
    });
    let mut buf = [0u8; MAX_FRAME_LEN];
    let len = encode_frame(state.next_seq, &msg, &mut buf).map_err(InjectRefusal::Encode)?;
    buf.get(..len)
        .map(<[u8]>::to_vec)
        .ok_or(InjectRefusal::Encode(LinkError::BufferTooSmall))
}

/// Handles [`Msg::InjectRequested`].
fn inject(state: AppState, machine: MachineId, event: EventId) -> (AppState, Vec<Effect>) {
    match inject_frame(&state, machine, event) {
        Err(refusal) => (
            AppState {
                last_refusal: Some(refusal),
                ..state
            },
            Vec::new(),
        ),
        Ok(frame) => {
            let seq = state.next_seq;
            (
                AppState {
                    events: state.events.send(seq, machine, event, state.now_ms),
                    next_seq: seq.wrapping_add(1),
                    last_refusal: None,
                    ..state
                },
                vec![Effect::Send(frame)],
            )
        }
    }
}
