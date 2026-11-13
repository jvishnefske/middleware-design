//! State machine catalog: the id ↔ name mapping the device uses on the wire.
//!
//! The device reports states and accepts events by the discriminants of the
//! generated enums. The generator (`middleware_model::generator`) gives each
//! model enum explicit discriminants `0..COUNT` in the order its `variants`
//! are declared, so a state or event id is the position of the variant in
//! the enum named by the machine's `state_type` or `events`. Machine ids are
//! positions in the model's `state_machines` list, matching
//! `Hello::machine_count`.
//!
//! [`catalog`] turns a [`Model`] into one [`MachineInfo`] per state machine,
//! with every transition resolved to ids. [`enabled_events`] lists the
//! events that have a transition out of a given state; guards cannot be
//! evaluated in the browser, so each event says whether every row for it is
//! guarded.
//!
//! # Traceability
//! - REQ-LNK-043: only events with a transition from the current state are
//!   offered for injection

use std::fmt;

use middleware_model::model::{EnumDef, Model, StateMachine};

/// Index of a state machine in the model's `state_machines` list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MachineId(pub u8);

/// Discriminant of a variant of a machine's state enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StateId(pub u16);

/// Discriminant of a variant of a machine's event enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(pub u16);

/// One transition row with its states and event resolved to ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// Source state.
    pub from: StateId,
    /// Triggering event.
    pub event: EventId,
    /// Target state.
    pub to: StateId,
    /// Guard hook name, if the row is guarded.
    pub guard: Option<String>,
    /// Transition action hook name.
    pub action: Option<String>,
}

/// A state machine with every name resolved to its wire id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineInfo {
    /// Wire id of the machine.
    pub id: MachineId,
    /// Machine name from the model.
    pub name: String,
    /// State enum variant names; the index is the [`StateId`].
    pub state_names: Vec<String>,
    /// Event enum variant names; the index is the [`EventId`].
    pub event_names: Vec<String>,
    /// States in diagram order: the machine's `states` list in declaration
    /// order, then any other state a transition or the initial state names,
    /// in id order.
    pub states: Vec<StateId>,
    /// Initial state.
    pub initial: StateId,
    /// Transition rows in declaration order.
    pub edges: Vec<Edge>,
}

impl MachineInfo {
    /// Name of `state`, if it is a variant of the state enum.
    pub fn state_name(&self, state: StateId) -> Option<&str> {
        self.state_names
            .get(usize::from(state.0))
            .map(String::as_str)
    }

    /// Name of `event`, if it is a variant of the event enum.
    pub fn event_name(&self, event: EventId) -> Option<&str> {
        self.event_names
            .get(usize::from(event.0))
            .map(String::as_str)
    }

    /// Id of the state variant called `name`.
    pub fn state_id(&self, name: &str) -> Option<StateId> {
        position(&self.state_names, name).map(StateId)
    }

    /// Id of the event variant called `name`.
    pub fn event_id(&self, name: &str) -> Option<EventId> {
        position(&self.event_names, name).map(EventId)
    }
}

/// Why a model could not be catalogued. A model that passed
/// `middleware_model::check` never produces [`CatalogError::UnknownEnum`]
/// or [`CatalogError::UnknownVariant`], because the generator rejects the
/// same problems; it can still produce [`CatalogError::TooManyMachines`]
/// and [`CatalogError::TooManyVariants`], which the checks do not bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// More state machines than a `u8` machine id can address.
    TooManyMachines,
    /// A machine's `state_type` or `events` is not a model enum.
    UnknownEnum {
        /// The machine.
        machine: String,
        /// The missing enum name.
        name: String,
    },
    /// A state or event name is not a variant of its enum.
    UnknownVariant {
        /// The machine.
        machine: String,
        /// The variant name.
        name: String,
    },
    /// An enum has more variants than a `u16` id can address.
    TooManyVariants {
        /// The enum name.
        name: String,
    },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::TooManyMachines => write!(f, "more than 256 state machines"),
            CatalogError::UnknownEnum { machine, name } => {
                write!(
                    f,
                    "state machine '{}': '{}' is not a model enum",
                    machine, name
                )
            }
            CatalogError::UnknownVariant { machine, name } => {
                write!(f, "state machine '{}': unknown variant '{}'", machine, name)
            }
            CatalogError::TooManyVariants { name } => {
                write!(f, "enum '{}' has more than 65536 variants", name)
            }
        }
    }
}

/// Position of `name` in `names` as a `u16` id.
fn position(names: &[String], name: &str) -> Option<u16> {
    names
        .iter()
        .position(|n| n == name)
        .and_then(|i| u16::try_from(i).ok())
}

/// Finds the enum `name` and checks its variants fit in `u16` ids.
fn variants(model: &Model, machine: &str, name: &str) -> Result<Vec<String>, CatalogError> {
    let def: &EnumDef = model
        .types
        .enums
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| CatalogError::UnknownEnum {
            machine: machine.to_string(),
            name: name.to_string(),
        })?;
    // Ids run from 0 to `len - 1`, so up to 65536 variants fit in a `u16`.
    if u16::try_from(def.variants.len().saturating_sub(1)).is_err() {
        return Err(CatalogError::TooManyVariants {
            name: name.to_string(),
        });
    }
    Ok(def.variants.clone())
}

/// Builds the catalog entry for one machine.
fn machine_info(
    model: &Model,
    id: MachineId,
    fsm: &StateMachine,
) -> Result<MachineInfo, CatalogError> {
    let state_names = variants(model, &fsm.name, &fsm.state_type)?;
    let event_names = variants(model, &fsm.name, &fsm.events)?;
    let unknown = |name: &str| CatalogError::UnknownVariant {
        machine: fsm.name.clone(),
        name: name.to_string(),
    };
    let state = |name: &str| {
        position(&state_names, name)
            .map(StateId)
            .ok_or_else(|| unknown(name))
    };
    let event = |name: &str| {
        position(&event_names, name)
            .map(EventId)
            .ok_or_else(|| unknown(name))
    };

    let initial = state(&fsm.initial_state)?;
    let edges = fsm
        .transitions
        .iter()
        .map(|t| {
            Ok(Edge {
                from: state(&t.from)?,
                event: event(&t.event)?,
                to: state(&t.to)?,
                guard: t.guard.clone(),
                action: t.action.clone(),
            })
        })
        .collect::<Result<Vec<_>, CatalogError>>()?;
    let declared = fsm
        .states
        .iter()
        .map(|s| state(&s.name))
        .collect::<Result<Vec<_>, CatalogError>>()?;
    let mut referenced: Vec<StateId> = std::iter::once(initial)
        .chain(edges.iter().flat_map(|e| [e.from, e.to]))
        .filter(|s| !declared.contains(s))
        .collect();
    referenced.sort();
    referenced.dedup();
    let states = declared.into_iter().chain(referenced).collect();

    Ok(MachineInfo {
        id,
        name: fsm.name.clone(),
        state_names,
        event_names,
        states,
        initial,
        edges,
    })
}

/// Catalogues every state machine of `model`, in declaration order.
///
/// # Errors
/// Returns the first [`CatalogError`]; see its variants.
pub fn catalog(model: &Model) -> Result<Vec<MachineInfo>, CatalogError> {
    model
        .state_machines
        .iter()
        .enumerate()
        .map(|(i, fsm)| {
            let id = u8::try_from(i).map_err(|_| CatalogError::TooManyMachines)?;
            machine_info(model, MachineId(id), fsm)
        })
        .collect()
}

/// An event that can be injected in the current state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnabledEvent {
    /// The event.
    pub event: EventId,
    /// `true` when every transition row for this event out of the current
    /// state has a guard, so the device may still reject it.
    pub guarded: bool,
}

/// Events with at least one transition out of `current`, in event id
/// order, each listed once.
///
/// # Traceability
/// - REQ-LNK-043: only events with a transition from the current state
pub fn enabled_events(machine: &MachineInfo, current: StateId) -> Vec<EnabledEvent> {
    let mut events: Vec<EnabledEvent> = Vec::new();
    for edge in machine.edges.iter().filter(|e| e.from == current) {
        let unguarded = edge.guard.is_none();
        match events.iter_mut().find(|e| e.event == edge.event) {
            Some(existing) => existing.guarded = existing.guarded && !unguarded,
            None => events.push(EnabledEvent {
                event: edge.event,
                guarded: !unguarded,
            }),
        }
    }
    events.sort_by_key(|e| e.event);
    events
}

#[cfg(test)]
// test code: a panic is a test failure, the intended reporting mechanism
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::indexing_slicing))]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../examples/attitude_controller.yaml");

    fn attitude() -> MachineInfo {
        let checked = middleware_model::check(EXAMPLE).unwrap();
        catalog(checked.model()).unwrap().remove(0)
    }

    fn names(m: &MachineInfo, state: &str) -> Vec<(String, bool)> {
        enabled_events(m, m.state_id(state).unwrap())
            .into_iter()
            .map(|e| (m.event_name(e.event).unwrap().to_string(), e.guarded))
            .collect()
    }

    fn owned(v: &[(&str, bool)]) -> Vec<(String, bool)> {
        v.iter().map(|(n, g)| (n.to_string(), *g)).collect()
    }

    #[test]
    fn attitude_ids_follow_enum_declaration_order() {
        let m = attitude();
        assert_eq!(m.id, MachineId(0));
        assert_eq!(m.name, "ControllerStateMachine");
        assert_eq!(m.initial, StateId(0));
        assert_eq!(m.state_id("Fault"), Some(StateId(3)));
        assert_eq!(m.event_id("ShutdownRequest"), Some(EventId(5)));
        assert_eq!(m.state_name(StateId(4)), Some("Shutdown"));
        assert_eq!(m.state_name(StateId(5)), None);
        assert_eq!(m.event_name(EventId(6)), None);
        assert_eq!(m.edges.len(), 8);
        assert_eq!(
            m.edges[1],
            Edge {
                from: StateId(1),
                event: EventId(1),
                to: StateId(2),
                guard: Some("sensors_calibrated".to_string()),
                action: Some("arm_actuators".to_string()),
            }
        );
    }

    /// Verifies: REQ-LNK-043
    #[test]
    fn enabled_events_per_attitude_state() {
        let m = attitude();
        assert_eq!(names(&m, "Initializing"), owned(&[("Initialize", false)]));
        assert_eq!(
            names(&m, "Ready"),
            owned(&[("Start", true), ("ShutdownRequest", false)])
        );
        assert_eq!(
            names(&m, "Active"),
            owned(&[
                ("Stop", false),
                ("FaultDetected", false),
                ("ShutdownRequest", false)
            ])
        );
        assert_eq!(
            names(&m, "Fault"),
            owned(&[("FaultCleared", true), ("ShutdownRequest", false)])
        );
        assert_eq!(names(&m, "Shutdown"), owned(&[]));
        assert!(enabled_events(&m, StateId(99)).is_empty());
    }

    /// An event with one guarded and one unguarded row is not guarded.
    /// Verifies: REQ-LNK-043
    #[test]
    fn an_unguarded_row_clears_the_guarded_mark() {
        let edge = |guard: Option<&str>| Edge {
            from: StateId(0),
            event: EventId(0),
            to: StateId(1),
            guard: guard.map(str::to_string),
            action: None,
        };
        let m = MachineInfo {
            id: MachineId(0),
            name: "M".to_string(),
            state_names: vec!["A".to_string(), "B".to_string()],
            event_names: vec!["E".to_string()],
            states: vec![StateId(0), StateId(1)],
            initial: StateId(0),
            edges: vec![edge(Some("g")), edge(None)],
        };
        assert_eq!(
            enabled_events(&m, StateId(0)),
            vec![EnabledEvent {
                event: EventId(0),
                guarded: false
            }]
        );
    }

    #[test]
    fn undeclared_but_referenced_states_follow_declared_ones() {
        let yaml = "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u8\n      variants: [A, B, C]\n    - name: E\n      repr: u8\n      variants: [Go]\nstate_machines:\n  - name: M\n    state_type: S\n    initial_state: B\n    events: E\n    states:\n      - name: B\n    transitions:\n      - from: B\n        event: Go\n        to: A\n";
        let model = middleware_model::parser::parse_model(yaml).unwrap();
        let m = catalog(&model).unwrap().remove(0);
        assert_eq!(m.states, vec![StateId(1), StateId(0)]);
    }

    #[test]
    fn unknown_enum_and_variant_are_errors() {
        let base = "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u8\n      variants: [A]\nstate_machines:\n  - name: M\n    state_type: S\n    events: ";
        let model = middleware_model::parser::parse_model(&format!(
            "{}X\n    initial_state: A\n    states: []\n    transitions: []\n",
            base
        ))
        .unwrap();
        assert_eq!(
            catalog(&model),
            Err(CatalogError::UnknownEnum {
                machine: "M".to_string(),
                name: "X".to_string()
            })
        );
        let model = middleware_model::parser::parse_model(&format!(
            "{}S\n    initial_state: Q\n    states: []\n    transitions: []\n",
            base
        ))
        .unwrap();
        let err = catalog(&model).unwrap_err();
        assert_eq!(err.to_string(), "state machine 'M': unknown variant 'Q'");
    }

    /// A guarded row after an unguarded one for the same event leaves the
    /// event unguarded.
    /// Verifies: REQ-LNK-043
    #[test]
    fn a_later_guarded_row_keeps_the_event_unguarded() {
        let edge = |to: u16, guard: Option<&str>| Edge {
            from: StateId(0),
            event: EventId(0),
            to: StateId(to),
            guard: guard.map(str::to_string),
            action: None,
        };
        let m = MachineInfo {
            id: MachineId(0),
            name: "M".to_string(),
            state_names: vec!["A".to_string(), "B".to_string()],
            event_names: vec!["E".to_string()],
            states: vec![StateId(0), StateId(1)],
            initial: StateId(0),
            edges: vec![edge(0, None), edge(1, Some("g"))],
        };
        assert_eq!(
            enabled_events(&m, StateId(0)),
            vec![EnabledEvent {
                event: EventId(0),
                guarded: false
            }]
        );
    }

    /// Model text with one enum `S` of `variants` and `machines` machines
    /// over it.
    fn wide_model(variants: usize, machines: usize) -> Model {
        let names: Vec<String> = (0..variants).map(|i| format!("V{}", i)).collect();
        let mut yaml = format!(
            "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u16\n      variants: [{}]\nstate_machines:\n",
            names.join(", ")
        );
        for i in 0..machines {
            yaml.push_str(&format!(
                "  - name: M{}\n    state_type: S\n    initial_state: V0\n    events: S\n    states: []\n    transitions: []\n",
                i
            ));
        }
        middleware_model::parser::parse_model(&yaml).unwrap()
    }

    /// Machine ids are `u8`: 256 machines fit, the 257th is an error.
    /// Verifies: REQ-LNK-043
    #[test]
    fn more_than_256_machines_is_an_error() {
        let fits = catalog(&wide_model(1, 256)).unwrap();
        assert_eq!(fits.len(), 256);
        assert_eq!(fits[255].id, MachineId(255));
        let err = catalog(&wide_model(1, 257)).unwrap_err();
        assert_eq!(err, CatalogError::TooManyMachines);
        assert_eq!(err.to_string(), "more than 256 state machines");
    }

    /// An enum too wide for `u16` ids is an error.
    /// Verifies: REQ-LNK-043
    #[test]
    fn an_enum_wider_than_u16_ids_is_an_error() {
        let widest = catalog(&wide_model(65_536, 1)).unwrap();
        assert_eq!(widest.first().map(|m| m.state_names.len()), Some(65_536));
        let err = catalog(&wide_model(65_537, 1)).unwrap_err();
        assert_eq!(
            err,
            CatalogError::TooManyVariants {
                name: "S".to_string()
            }
        );
        assert_eq!(err.to_string(), "enum 'S' has more than 65536 variants");
    }

    #[test]
    fn unknown_enum_display_names_machine_and_enum() {
        let err = CatalogError::UnknownEnum {
            machine: "M".to_string(),
            name: "X".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "state machine 'M': 'X' is not a model enum"
        );
    }

    /// A transition naming an event that is not a variant of the event
    /// enum is an error.
    /// Verifies: REQ-LNK-043
    #[test]
    fn unknown_transition_event_is_an_error() {
        let yaml = "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u8\n      variants: [A]\nstate_machines:\n  - name: M\n    state_type: S\n    initial_state: A\n    events: S\n    states: []\n    transitions:\n      - from: A\n        event: Q\n        to: A\n";
        let model = middleware_model::parser::parse_model(yaml).unwrap();
        assert_eq!(
            catalog(&model),
            Err(CatalogError::UnknownVariant {
                machine: "M".to_string(),
                name: "Q".to_string()
            })
        );
    }
}
