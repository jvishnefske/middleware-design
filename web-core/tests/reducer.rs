//! Reducer tests: every [`Msg`] variant, hash comparison, real and garbage
//! frames, sequence/Ack matching and model diagnostics.
//!
//! # Traceability
//! - REQ-LNK-040, REQ-LNK-041, REQ-LNK-043, REQ-LNK-044

// test code: a panic is a test failure, the intended reporting mechanism
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)
)]

use middleware_link::protocol::{
    encode_frame, Ack, AckStatus, ControlTelemetry, FirmwareVersion, Heartbeat, Hello, InjectEvent,
    LinkError, LinkMessage, PidTelemetry, StateMachineTelemetry, MAX_FRAME_LEN,
};
use middleware_model::Stage;
use web_core::events::{EventStatus, ACK_TIMEOUT_MS};
use web_core::state::{InjectRefusal, ModelStatus, CHECK_DEBOUNCE_MS, SIMULATOR_URL};
use web_core::{update, AppState, Connection, Effect, EventId, HashMatch, MachineId, Msg, StateId};

const EXAMPLE: &str = include_str!("../../examples/attitude_controller.yaml");
const URL: &str = "ws://127.0.0.1:8765/ws";

fn frame(seq: u16, msg: LinkMessage) -> Vec<u8> {
    let mut buf = [0u8; MAX_FRAME_LEN];
    let n = encode_frame(seq, &msg, &mut buf).unwrap();
    buf[..n].to_vec()
}

fn hello(hash: u64) -> Vec<u8> {
    frame(
        0,
        LinkMessage::Hello(Hello {
            model_hash: hash,
            fw_version: FirmwareVersion {
                major: 0,
                minor: 1,
                patch: 0,
            },
            machine_count: 1,
        }),
    )
}

/// Applies messages in order, collecting every effect.
fn run(state: AppState, msgs: Vec<Msg>) -> (AppState, Vec<Effect>) {
    msgs.into_iter()
        .fold((state, Vec::new()), |(s, mut all), m| {
            let (s, effects) = update(s, m);
            all.extend(effects);
            (s, all)
        })
}

fn loaded() -> AppState {
    run(
        AppState::default(),
        vec![Msg::ModelLoaded {
            name: "attitude_controller.yaml".to_string(),
            text: EXAMPLE.to_string(),
        }],
    )
    .0
}

fn model_hash() -> u64 {
    middleware_model::model_hash(EXAMPLE.as_bytes())
}

/// Loaded model, connected, Hello with the matching hash received.
fn connected() -> AppState {
    run(
        loaded(),
        vec![
            Msg::ConnectRequested(URL.to_string()),
            Msg::Connected,
            Msg::BinaryReceived(hello(model_hash())),
        ],
    )
    .0
}

/// Edits the model text and ticks past the debounce period, so the edit is
/// checked.
fn edit(state: AppState, text: String) -> (AppState, Vec<Effect>) {
    let now_ms = state.now_ms.saturating_add(CHECK_DEBOUNCE_MS);
    run(
        state,
        vec![Msg::ModelTextChanged(text), Msg::Tick { now_ms }],
    )
}

fn inject(event: u16) -> Msg {
    Msg::InjectRequested {
        machine: MachineId(0),
        event: EventId(event),
    }
}

/// Verifies: REQ-LNK-040
#[test]
fn default_state_is_disconnected_with_simulator_address() {
    let s = AppState::default();
    assert_eq!(s.connection, Connection::Disconnected);
    assert_eq!(s.address, SIMULATOR_URL);
    assert!(matches!(s.model.status, ModelStatus::Empty));
    assert_eq!(s.hash_match(), HashMatch::NoModel);
}

/// Verifies: REQ-LNK-040
#[test]
fn model_loaded_stores_the_checked_model_and_derived_views() {
    let s = loaded();
    assert_eq!(s.model.name, "attitude_controller.yaml");
    let m = s.model.loaded().unwrap();
    assert_eq!(m.checked().hash(), model_hash());
    assert_eq!(m.machines().len(), 1);
    assert_eq!(m.layouts().len(), 1);
    assert!(m.source().unwrap().contains("pub mod attitude_control"));
}

/// A broken model yields diagnostics carrying JSON pointers.
/// Verifies: REQ-LNK-040
#[test]
fn broken_model_text_yields_located_diagnostics() {
    let broken = EXAMPLE.replace("kind: active", "kind: reactive");
    let (s, effects) = edit(loaded(), broken.clone());
    assert!(effects.is_empty());
    assert_eq!(
        s.model.name, "attitude_controller.yaml",
        "name kept on edit"
    );
    assert_eq!(s.model.text, broken);
    let ModelStatus::Invalid(d) = &s.model.status else {
        panic!("expected diagnostics");
    };
    assert!(d.iter().all(|x| x.stage == Stage::Schema), "{:?}", d);
    assert!(
        d.iter()
            .any(|x| x.pointer.as_deref() == Some("/components/0/kind")),
        "{:?}",
        d
    );
    assert_eq!(s.hash_match(), HashMatch::NoModel);

    let (s, _) = edit(s, "  \n".to_string());
    assert!(matches!(s.model.status, ModelStatus::Empty));
}

/// A model that passes the checks but has more state machines than a `u8`
/// machine id addresses is reported as a generate-stage diagnostic, not
/// loaded.
/// Verifies: REQ-LNK-040
#[test]
fn model_with_more_than_256_machines_is_invalid() {
    let mut yaml = String::from(
        "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u8\n      variants: [A]\nstate_machines:\n",
    );
    for i in 0..257 {
        yaml.push_str(&format!(
            "  - name: M{}\n    state_type: S\n    initial_state: A\n    events: S\n    states:\n      - name: A\n    transitions: []\n",
            i
        ));
    }
    let (s, effects) = update(
        AppState::default(),
        Msg::ModelLoaded {
            name: "wide.yaml".to_string(),
            text: yaml,
        },
    );
    assert!(effects.is_empty());
    let ModelStatus::Invalid(d) = &s.model.status else {
        panic!("expected diagnostics");
    };
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].stage, Stage::Generate);
    assert_eq!(d[0].pointer, None);
    assert_eq!(d[0].message, "more than 256 state machines");
    assert_eq!(s.hash_match(), HashMatch::NoModel);
}

/// Verifies: REQ-LNK-040
#[test]
fn address_changed_sets_the_field_only() {
    let (s, effects) = update(
        AppState::default(),
        Msg::AddressChanged("ws://x/ws".to_string()),
    );
    assert_eq!(s.address, "ws://x/ws");
    assert_eq!(s.connection, Connection::Disconnected);
    assert!(effects.is_empty());
}

/// Verifies: REQ-LNK-040
#[test]
fn connect_lifecycle() {
    let (s, effects) = update(loaded(), Msg::ConnectRequested(URL.to_string()));
    assert_eq!(effects, vec![Effect::Connect(URL.to_string())]);
    assert_eq!(
        s.connection,
        Connection::Connecting {
            url: URL.to_string()
        }
    );
    let (s, effects) = update(s, Msg::Connected);
    assert!(effects.is_empty());
    assert_eq!(
        s.connection,
        Connection::Connected {
            url: URL.to_string(),
            hello: None
        }
    );
    assert_eq!(s.hash_match(), HashMatch::NoDevice);

    // Reconnecting closes the open link first and starts a fresh session.
    let (s, _) = update(s, Msg::BinaryReceived(hello(1)));
    let (s, effects) = update(s, Msg::ConnectRequested("ws://b/ws".to_string()));
    assert_eq!(
        effects,
        vec![Effect::Disconnect, Effect::Connect("ws://b/ws".to_string())]
    );
    assert_eq!(s.address, "ws://b/ws");
    assert_eq!(s.stats.frames, 0);
    assert_eq!(s.hello(), None);
}

/// Verifies: REQ-LNK-040
#[test]
fn connected_is_ignored_unless_connecting() {
    let (s, _) = update(AppState::default(), Msg::Connected);
    assert_eq!(s.connection, Connection::Disconnected);
}

/// Verifies: REQ-LNK-040
#[test]
fn socket_failure_and_user_disconnect() {
    let (s, _) = run(
        AppState::default(),
        vec![
            Msg::ConnectRequested(URL.to_string()),
            Msg::Disconnected {
                reason: "refused".to_string(),
            },
        ],
    );
    assert_eq!(
        s.connection,
        Connection::Failed {
            reason: "refused".to_string()
        }
    );
    // A close report after the user disconnected changes nothing.
    let (s, effects) = update(connected(), Msg::DisconnectRequested);
    assert_eq!(effects, vec![Effect::Disconnect]);
    assert_eq!(s.connection, Connection::Disconnected);
    let (s, _) = update(
        s,
        Msg::Disconnected {
            reason: "closed".to_string(),
        },
    );
    assert_eq!(s.connection, Connection::Disconnected);
    let (_, effects) = update(s, Msg::DisconnectRequested);
    assert!(effects.is_empty());
}

/// Verifies: REQ-LNK-041
#[test]
fn hello_hash_match_and_mismatch() {
    assert_eq!(connected().hash_match(), HashMatch::Match);
    let (s, _) = update(connected(), Msg::BinaryReceived(hello(0xdead_beef)));
    assert_eq!(
        s.hash_match(),
        HashMatch::Mismatch {
            device: 0xdead_beef,
            model: model_hash()
        }
    );
    // Editing the model by one byte breaks the match.
    let (s, _) = edit(connected(), format!("{}\n", EXAMPLE));
    assert!(matches!(s.hash_match(), HashMatch::Mismatch { .. }));
    assert_eq!(s.hello().map(|h| h.fw_version.minor), Some(1));
}

/// Real frames from `encode_frame` update telemetry.
/// Verifies: REQ-LNK-040, REQ-LNK-044
#[test]
fn telemetry_frames_are_decoded_and_recorded() {
    let (s, _) = run(
        connected(),
        vec![
            Msg::BinaryReceived(frame(
                1,
                LinkMessage::Control(ControlTelemetry::new(100, 1.0, 0.5, 0.25, 0.5)),
            )),
            Msg::BinaryReceived(frame(
                2,
                LinkMessage::Pid(PidTelemetry::new(0.1, 0.2, 0.3, true)),
            )),
            Msg::BinaryReceived(frame(
                3,
                LinkMessage::StateMachine(StateMachineTelemetry::new(2, 50, 90, 0)),
            )),
            Msg::BinaryReceived(frame(
                4,
                LinkMessage::Heartbeat(Heartbeat { uptime_ms: 777 }),
            )),
        ],
    );
    assert_eq!(s.stats.frames, 5);
    assert_eq!(s.stats.decode_errors, 0);
    assert_eq!(s.telemetry.control.len(), 1);
    assert_eq!(s.telemetry.pid.latest().map(|p| p.timestamp_ms), Some(100));
    assert_eq!(s.telemetry.state_of(MachineId(0)), Some(StateId(2)));
    assert_eq!(s.telemetry.last_heartbeat_ms, Some(777));
}

/// Garbage, truncated and padded frames are counted, never panic.
/// Verifies: REQ-LNK-040
#[test]
fn garbage_frames_are_counted() {
    let good = hello(1);
    let truncated = good[..good.len() - 1].to_vec();
    let mut padded = good.clone();
    padded.push(0);
    let garbage: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0xff; 40],
        vec![0x83, 0x09, 0x00, 0x00],
        truncated,
        padded,
    ];
    let count = garbage.len();
    let s = garbage
        .into_iter()
        .fold(connected(), |s, g| update(s, Msg::BinaryReceived(g)).0);
    assert_eq!(s.stats.decode_errors, u64::try_from(count).unwrap());
    assert_eq!(s.stats.last_error, Some(LinkError::TrailingBytes));
    assert_eq!(s.stats.frames, 1, "only the Hello decoded");
    assert_eq!(s.hash_match(), HashMatch::Match);

    // Every byte value as a one-byte frame, and every prefix of a frame.
    let s = (0u8..=255)
        .map(|b| vec![b])
        .chain((0..good.len()).map(|n| good[..n].to_vec()))
        .fold(connected(), |s, g| update(s, Msg::BinaryReceived(g)).0);
    assert!(s.stats.decode_errors > 250);
}

/// Verifies: REQ-LNK-040
#[test]
fn frames_while_disconnected_and_device_bound_messages_are_unexpected() {
    let (s, _) = update(AppState::default(), Msg::BinaryReceived(hello(1)));
    assert_eq!(s.stats.unexpected, 1);
    assert_eq!(s.stats.frames, 0);
    let (s, _) = update(
        connected(),
        Msg::BinaryReceived(frame(
            0,
            LinkMessage::InjectEvent(InjectEvent {
                seq: 0,
                machine: 0,
                event: 0,
            }),
        )),
    );
    assert_eq!(s.stats.unexpected, 1);
}

/// Inject sends the encoded frame, and the Ack is matched by seq.
/// Verifies: REQ-LNK-043, REQ-LNK-044
#[test]
fn inject_sends_frame_and_ack_matches_by_seq() {
    let (s, effects) = update(connected(), inject(0));
    let expected = frame(
        0,
        LinkMessage::InjectEvent(InjectEvent {
            seq: 0,
            machine: 0,
            event: 0,
        }),
    );
    assert_eq!(effects, vec![Effect::Send(expected)]);
    assert_eq!(s.next_seq, 1);
    assert_eq!(s.events.pending(), 1);
    assert_eq!(s.last_refusal, None);

    let ack = |seq, status| Msg::BinaryReceived(frame(seq, LinkMessage::Ack(Ack { seq, status })));
    let (s, _) = run(
        s,
        vec![
            ack(7, AckStatus::Accepted),
            ack(0, AckStatus::Accepted),
            ack(0, AckStatus::Accepted),
        ],
    );
    assert_eq!(
        s.stats.unknown_acks, 2,
        "seq 7 never sent; seq 0 answered twice"
    );
    let rec = s.events.iter().next().unwrap();
    assert_eq!(rec.status, EventStatus::Acked(AckStatus::Accepted));
    assert_eq!((rec.machine, rec.event), (MachineId(0), EventId(0)));
}

/// Verifies: REQ-LNK-044
#[test]
fn tick_times_out_pending_events() {
    let (s, _) = run(connected(), vec![Msg::Tick { now_ms: 1000 }, inject(0)]);
    assert_eq!(s.events.iter().next().map(|r| r.sent_ms), Some(1000));
    let (s, _) = update(
        s,
        Msg::Tick {
            now_ms: 1000 + ACK_TIMEOUT_MS - 1,
        },
    );
    assert_eq!(s.events.pending(), 1);
    let (s, _) = update(
        s,
        Msg::Tick {
            now_ms: 1000 + ACK_TIMEOUT_MS,
        },
    );
    assert_eq!(s.now_ms, 1000 + ACK_TIMEOUT_MS);
    assert_eq!(
        s.events.iter().next().map(|r| r.status),
        Some(EventStatus::TimedOut)
    );
    // A late Ack is unknown.
    let (s, _) = update(
        s,
        Msg::BinaryReceived(frame(
            0,
            LinkMessage::Ack(Ack {
                seq: 0,
                status: AckStatus::Accepted,
            }),
        )),
    );
    assert_eq!(s.stats.unknown_acks, 1);
}

/// Verifies: REQ-LNK-044
#[test]
fn link_loss_abandons_pending_events() {
    let (s, _) = run(
        connected(),
        vec![
            inject(0),
            Msg::Disconnected {
                reason: "reset".to_string(),
            },
        ],
    );
    assert_eq!(
        s.events.iter().next().map(|r| r.status),
        Some(EventStatus::Abandoned)
    );
}

/// Only events enabled in the current state are sent.
/// Verifies: REQ-LNK-043
#[test]
fn inject_refusals() {
    let refused = |s: AppState, m: Msg| {
        let (s, effects) = update(s, m);
        assert!(effects.is_empty());
        assert_eq!(s.events.len(), 0);
        s.last_refusal
    };
    assert_eq!(
        refused(loaded(), inject(0)),
        Some(InjectRefusal::NotConnected)
    );
    let bare = run(
        AppState::default(),
        vec![Msg::ConnectRequested(URL.to_string()), Msg::Connected],
    )
    .0;
    assert_eq!(refused(bare, inject(0)), Some(InjectRefusal::NoModel));
    assert_eq!(
        refused(
            connected(),
            Msg::InjectRequested {
                machine: MachineId(1),
                event: EventId(0)
            }
        ),
        Some(InjectRefusal::UnknownMachine)
    );
    assert_eq!(
        refused(connected(), inject(6)),
        Some(InjectRefusal::UnknownEvent)
    );
    // Start is not enabled in Initializing (the state before telemetry).
    assert_eq!(
        refused(connected(), inject(1)),
        Some(InjectRefusal::NotEnabled {
            machine: MachineId(0),
            state: StateId(0)
        })
    );
    // Once telemetry says Ready, Start is offered (guarded) and sent.
    let (s, _) = update(
        connected(),
        Msg::BinaryReceived(frame(
            1,
            LinkMessage::StateMachine(StateMachineTelemetry::new(1, 0, 0, 0)),
        )),
    );
    let m = s
        .model
        .loaded()
        .unwrap()
        .machine(MachineId(0))
        .unwrap()
        .clone();
    assert_eq!(s.current_state(&m), StateId(1));
    let offered: Vec<(u16, bool)> = s
        .offered_events(&m)
        .iter()
        .map(|e| (e.event.0, e.guarded))
        .collect();
    assert_eq!(offered, vec![(1, true), (5, false)]);
    let (s, effects) = update(s, inject(1));
    assert_eq!(effects.len(), 1);
    assert_eq!(s.last_refusal, None);
}

/// Sequence numbers wrap after u16::MAX.
/// Verifies: REQ-LNK-044
#[test]
fn sequence_numbers_wrap() {
    let s = AppState {
        next_seq: u16::MAX,
        ..connected()
    };
    let (s, _) = update(s, inject(0));
    assert_eq!(s.next_seq, 0);
    assert_eq!(s.events.iter().next().map(|r| r.seq), Some(u16::MAX));
}

/// The reducer is a function: equal inputs give equal outputs.
/// Verifies: REQ-LNK-040
#[test]
fn reducer_is_deterministic() {
    let msgs = || {
        vec![
            Msg::Tick { now_ms: 5 },
            inject(0),
            Msg::BinaryReceived(vec![1, 2, 3]),
            Msg::Tick { now_ms: 5000 },
        ]
    };
    let (a, ea) = run(connected(), msgs());
    let (b, eb) = run(connected(), msgs());
    assert_eq!(ea, eb);
    assert_eq!(a.connection, b.connection);
    assert_eq!(a.events, b.events);
    assert_eq!(a.stats, b.stats);
    assert_eq!(a.telemetry, b.telemetry);
}

/// An edit is stored but not checked before the editor has been quiet for
/// the debounce period.
/// Verifies: REQ-LNK-040
#[test]
fn model_edit_is_not_checked_before_the_quiet_period() {
    let broken = EXAMPLE.replace("kind: active", "kind: reactive");
    let (s, effects) = run(
        loaded(),
        vec![
            Msg::Tick { now_ms: 1000 },
            Msg::ModelTextChanged(broken.clone()),
        ],
    );
    assert!(effects.is_empty());
    assert_eq!(s.model.text, broken);
    assert!(matches!(
        s.model.status,
        ModelStatus::Pending { edited_ms: 1000 }
    ));
    assert!(s.model.loaded().is_none(), "unchecked text is not a model");
    assert_eq!(s.model.check_due_in(1000), Some(CHECK_DEBOUNCE_MS));
    let (s, _) = update(
        s,
        Msg::Tick {
            now_ms: 1000 + CHECK_DEBOUNCE_MS - 1,
        },
    );
    assert!(matches!(s.model.status, ModelStatus::Pending { .. }));
    assert_eq!(s.model.check_due_in(s.now_ms), Some(1));
}

/// The first tick after the quiet period checks the text exactly once; a
/// later tick leaves the checked status alone.
/// Verifies: REQ-LNK-040
#[test]
fn model_edit_is_checked_once_after_the_quiet_period() {
    let broken = EXAMPLE.replace("kind: active", "kind: reactive");
    let (s, _) = run(
        loaded(),
        vec![
            Msg::Tick { now_ms: 1000 },
            Msg::ModelTextChanged(broken),
            Msg::Tick {
                now_ms: 1000 + CHECK_DEBOUNCE_MS,
            },
        ],
    );
    let ModelStatus::Invalid(first) = &s.model.status else {
        panic!("expected diagnostics, got {:?}", s.model.status);
    };
    let first = first.clone();
    assert_eq!(s.model.check_due_in(s.now_ms), None);
    let (s, _) = update(
        s,
        Msg::Tick {
            now_ms: 1000 + 10 * CHECK_DEBOUNCE_MS,
        },
    );
    let ModelStatus::Invalid(second) = &s.model.status else {
        panic!("expected diagnostics, got {:?}", s.model.status);
    };
    assert_eq!(first, *second);

    // A valid edit becomes a loaded model the same way.
    let (s, _) = edit(s, EXAMPLE.to_string());
    assert_eq!(
        s.model.loaded().map(|m| m.checked().hash()),
        Some(model_hash())
    );
}

/// An edit during the wait restarts the quiet period.
/// Verifies: REQ-LNK-040
#[test]
fn model_edit_during_the_wait_restarts_the_timer() {
    let (s, _) = run(
        loaded(),
        vec![
            Msg::Tick { now_ms: 1000 },
            Msg::ModelTextChanged(format!("{}#a\n", EXAMPLE)),
            Msg::Tick { now_ms: 1200 },
            Msg::ModelTextChanged(format!("{}#ab\n", EXAMPLE)),
            Msg::Tick {
                now_ms: 1000 + CHECK_DEBOUNCE_MS,
            },
        ],
    );
    assert!(matches!(
        s.model.status,
        ModelStatus::Pending { edited_ms: 1200 }
    ));
    let (s, _) = update(
        s,
        Msg::Tick {
            now_ms: 1200 + CHECK_DEBOUNCE_MS,
        },
    );
    let m = s.model.loaded().unwrap();
    assert_eq!(
        m.checked().hash(),
        middleware_model::model_hash(format!("{}#ab\n", EXAMPLE).as_bytes()),
        "the latest text is the one checked"
    );
}

/// Loading a model checks it at once, without waiting for a tick, and
/// replaces a pending edit.
/// Verifies: REQ-LNK-040
#[test]
fn model_loaded_is_checked_immediately() {
    let (s, _) = run(
        AppState::default(),
        vec![
            Msg::Tick { now_ms: 1000 },
            Msg::ModelTextChanged("garbage: [".to_string()),
            Msg::ModelLoaded {
                name: "attitude_controller.yaml".to_string(),
                text: EXAMPLE.to_string(),
            },
        ],
    );
    assert_eq!(s.now_ms, 1000);
    assert_eq!(s.model.check_due_in(s.now_ms), None);
    assert_eq!(
        s.model.loaded().map(|m| m.checked().hash()),
        Some(model_hash())
    );
}
