//! The catalog's state and event ids equal the generated enums' `to_repr`.
//!
//! Expands the attitude model with `middleware_model!` and compares every
//! variant's discriminant with the id [`web_core::catalog`] assigns to the
//! variant's name, so the browser and the firmware agree on the wire ids.
//!
//! # Traceability
//! - REQ-LNK-043: injected event ids are the device's event discriminants

// test code: a panic is a test failure, the intended reporting mechanism
#![cfg_attr(test, allow(clippy::unwrap_used))]

middleware_codegen::middleware_model!("../../examples/attitude_controller.yaml");

use attitude_control::{SystemEvent, SystemState};
use web_core::{catalog, EventId, StateId};

const EXAMPLE: &str = include_str!("../../examples/attitude_controller.yaml");

/// Verifies: REQ-LNK-043
#[test]
fn ids_equal_generated_discriminants() {
    let checked = middleware_model::check(EXAMPLE).unwrap();
    let machine = catalog(checked.model()).unwrap().remove(0);
    assert_eq!(machine.state_names.len(), SystemState::COUNT);
    assert_eq!(machine.event_names.len(), SystemEvent::COUNT);
    for state in SystemState::ALL {
        let name = format!("{:?}", state);
        assert_eq!(
            machine.state_id(&name),
            Some(StateId(u16::from(state.to_repr()))),
            "{}",
            name
        );
    }
    for event in SystemEvent::ALL {
        let name = format!("{:?}", event);
        assert_eq!(
            machine.event_id(&name),
            Some(EventId(u16::from(event.to_repr()))),
            "{}",
            name
        );
    }
    assert_eq!(attitude_control::MODEL_HASH, checked.hash());
}
