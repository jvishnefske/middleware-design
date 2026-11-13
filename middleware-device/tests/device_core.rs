//! Requirements-based host tests for the device core.
//!
//! Each test drives `middleware_device::step` with 10 ms ticks from power-on
//! and checks the state machine, control loop, plant and telemetry.
//!
//! # Traceability
//! - REQ-LNK-030: one tick advances plant, PID and state machine and fills
//!   that tick's telemetry
//! - REQ-LNK-031: injected events are accepted, rejected by the FSM or out
//!   of range, through the generated `step` only

// Test code: a panic is a test failure, which is the intended reporting mechanism.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic))]

use middleware_device::attitude_control::{
    ControllerStateMachine as Fsm, SystemEvent, SystemState,
};
use middleware_device::{
    hello, step, DeviceState, FirmwareVersion, Inputs, Millis, Outputs, CALIBRATION_MS,
    FAULT_RESOLVE_MS, MACHINE_COUNT, MODEL_HASH, SETPOINT_RAD,
};
use middleware_link::protocol::{AckStatus, InjectEvent};

const TICK: Millis = Millis(10);

fn tick(state: DeviceState) -> (DeviceState, Outputs) {
    step(state, Inputs::default(), TICK)
}

/// Runs `n` plain ticks and returns the last state and outputs.
fn run(state: DeviceState, n: u32) -> (DeviceState, Outputs) {
    let mut s = state;
    let (s1, mut out) = tick(s);
    s = s1;
    for _ in 1..n {
        let (s1, o) = tick(s);
        s = s1;
        out = o;
    }
    (s, out)
}

fn inject(state: DeviceState, seq: u16, machine: u8, event: u16) -> (DeviceState, Outputs) {
    step(
        state,
        Inputs {
            inject: Some(InjectEvent {
                seq,
                machine,
                event,
            }),
        },
        TICK,
    )
}

fn ev(e: SystemEvent) -> u16 {
    u16::from(e.to_repr())
}

/// Ticks until calibration has completed and the machine has moved to
/// `Ready` by itself.
fn ready() -> DeviceState {
    let ticks = u32::try_from(CALIBRATION_MS / 10).expect("small");
    let (s, _) = run(DeviceState::new(), ticks);
    assert_eq!(s.fsm_state(), SystemState::Ready);
    s
}

fn active() -> DeviceState {
    let (s, out) = inject(ready(), 1, 0, ev(SystemEvent::Start));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::Accepted));
    assert_eq!(s.fsm_state(), SystemState::Active);
    s
}

/// Power-on state is the model's initial state and stays there until
/// calibration completes, then moves to Ready on the tick that reaches
/// CALIBRATION_MS; time in state restarts at the transition.
/// Verifies: REQ-LNK-030
#[test]
fn fsm_auto_initializes_after_calibration() {
    let s = DeviceState::new();
    assert_eq!(s.fsm_state(), Fsm::INITIAL_STATE);
    assert_eq!(s.elapsed_ms(), 0);
    let before = u32::try_from(CALIBRATION_MS / 10 - 1).expect("small");
    let (s, out) = run(s, before);
    assert_eq!(s.fsm_state(), SystemState::Initializing);
    assert_eq!(out.state_machine.state_duration_ms, CALIBRATION_MS - 10);
    let (s, out) = tick(s);
    assert_eq!(s.fsm_state(), SystemState::Ready);
    assert_eq!(out.state_machine.state_duration_ms, 0);
    assert_eq!(out.state_machine.last_transition, CALIBRATION_MS);
    let (s, out) = run(s, 7);
    assert_eq!(s.time_in_state_ms(), 70);
    assert_eq!(out.state_machine.state_duration_ms, 70);
    assert_eq!(out.state_machine.last_transition, CALIBRATION_MS);
}

/// Telemetry: state id is the generated `to_repr`, machine is 0, every
/// timestamp equals elapsed time and advances by exactly dt, including for
/// a non-default dt.
/// Verifies: REQ-LNK-030
#[test]
fn telemetry_contents_and_timestamps() {
    let mut s = DeviceState::new();
    let mut expected = 0u64;
    for dt in [10u32, 10, 25, 1, 10] {
        let (next, out) = step(s, Inputs::default(), Millis(dt));
        expected += u64::from(dt);
        assert_eq!(out.control.timestamp_ms, expected);
        assert_eq!(next.elapsed_ms(), expected);
        assert_eq!(
            out.state_machine.state_id,
            u16::from(next.fsm_state().to_repr())
        );
        assert_eq!(out.state_machine.machine, 0);
        assert!(out.ack.is_none());
        s = next;
    }
    let s = active();
    let (_, out) = tick(s);
    assert_eq!(
        out.state_machine.state_id,
        u16::from(SystemState::Active.to_repr())
    );
}

/// In Active the PID drives the plant from 0 rad to the setpoint: after
/// 4 s of 10 ms ticks the error is below 5 mrad, the error decreases
/// overall, and the output stays within the model's limits.
/// Verifies: REQ-LNK-030
#[test]
fn pid_and_plant_converge_in_active() {
    let mut s = active();
    assert!(s.control_enabled());
    let start_error = SETPOINT_RAD - s.angle();
    assert!(start_error > 0.19);
    let mut last = None;
    for _ in 0..400 {
        let (next, out) = tick(s);
        assert!(out.control.output <= 1.0 && out.control.output >= -1.0);
        let e = out.control.setpoint - out.control.measurement;
        assert!((e - out.control.error) < 1e-6 && (out.control.error - e) < 1e-6);
        last = Some(out);
        s = next;
    }
    let out = last.expect("ran");
    let err = SETPOINT_RAD - s.angle();
    assert!(err < 0.005 && err > -0.005, "error {err}");
    assert!(out.control.error < start_error);
    // Steady state: P dominates and the loop is not saturated.
    assert!(!out.pid.saturated);
}

/// Outside Active the output and PID terms are 0 and the plant does not
/// move; the controller is enabled exactly in Active and disabled again
/// after Stop.
/// Verifies: REQ-LNK-030
#[test]
fn control_runs_only_in_active() {
    let (s, out) = run(DeviceState::new(), 20);
    assert!(!s.control_enabled());
    assert!(out.control.output > -1e-9 && out.control.output < 1e-9);
    assert!(!out.pid.saturated);
    let s = active();
    let (s, out) = run(s, 10);
    assert!(out.control.output > 0.0);
    let angle = s.angle();
    assert!(angle > 0.0);
    let (s, out) = inject(s, 2, 0, ev(SystemEvent::Stop));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::Accepted));
    assert_eq!(s.fsm_state(), SystemState::Ready);
    assert!(!s.control_enabled());
    assert!(!s.armed());
    let (s2, out) = run(s, 10);
    assert!(out.control.output > -1e-9 && out.control.output < 1e-9);
    assert!((s2.angle() - s.angle()) < 1e-9 && (s.angle() - s2.angle()) < 1e-9);
}

/// An accepted event changes the state, sets the transition time and is
/// acknowledged with its sequence number.
/// Verifies: REQ-LNK-031
#[test]
fn injected_event_accepted() {
    let s = ready();
    let (s, out) = inject(s, 0xBEEF, 0, ev(SystemEvent::Start));
    let ack = out.ack.expect("ack");
    assert_eq!((ack.seq, ack.status), (0xBEEF, AckStatus::Accepted));
    assert_eq!(s.fsm_state(), SystemState::Active);
    assert!(s.armed());
    assert_eq!(out.state_machine.last_transition, s.elapsed_ms());
    assert_eq!(
        out.state_machine.state_id,
        u16::from(SystemState::Active.to_repr())
    );
}

/// No transition for the event in this state (Start while Initializing)
/// is rejected by the FSM and changes nothing.
/// Verifies: REQ-LNK-031
#[test]
fn injected_event_without_transition_rejected() {
    let (s, _) = tick(DeviceState::new());
    let (s2, out) = inject(s, 3, 0, ev(SystemEvent::Start));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::RejectedByFsm));
    assert_eq!(s2.fsm_state(), SystemState::Initializing);
    assert_eq!(s2.last_transition_ms(), 0);
}

/// Guard false: Initialize injected before calibration is accepted (no
/// guard), but Start in Ready is then blocked by `sensors_calibrated`
/// until CALIBRATION_MS; FaultCleared is blocked by `fault_resolved` until
/// FAULT_RESOLVE_MS in Fault.
/// Verifies: REQ-LNK-031
#[test]
fn injected_event_with_false_guard_rejected() {
    let (s, out) = inject(DeviceState::new(), 1, 0, ev(SystemEvent::Initialize));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::Accepted));
    assert_eq!(s.fsm_state(), SystemState::Ready);
    let (s, out) = inject(s, 2, 0, ev(SystemEvent::Start));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::RejectedByFsm));
    assert_eq!(s.fsm_state(), SystemState::Ready);
    assert!(!s.armed(), "a rejected event runs no action");

    let s = active();
    let (s, out) = inject(s, 3, 0, ev(SystemEvent::FaultDetected));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::Accepted));
    assert_eq!(s.fsm_state(), SystemState::Fault);
    assert_eq!(s.fault_count(), 1);
    assert!(!s.control_enabled());
    let (s, out) = inject(s, 4, 0, ev(SystemEvent::FaultCleared));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::RejectedByFsm));
    assert_eq!(s.fsm_state(), SystemState::Fault);
    let ticks = u32::try_from(FAULT_RESOLVE_MS / 10).expect("small");
    let (s, _) = run(s, ticks);
    let (s, out) = inject(s, 5, 0, ev(SystemEvent::FaultCleared));
    assert_eq!(out.ack.map(|a| a.status), Some(AckStatus::Accepted));
    assert_eq!(s.fsm_state(), SystemState::Ready);
}

/// A machine id at or above MACHINE_COUNT, an event repr past the last
/// variant, and one above u8::MAX are out of range and change nothing.
/// Verifies: REQ-LNK-031
#[test]
fn injected_event_out_of_range() {
    let s = ready();
    let count = u16::try_from(SystemEvent::COUNT).expect("small");
    for (machine, event) in [
        (MACHINE_COUNT, ev(SystemEvent::Start)),
        (u8::MAX, ev(SystemEvent::Start)),
        (0, count),
        (0, 256 + ev(SystemEvent::Start)),
        (0, u16::MAX),
    ] {
        let (s2, out) = inject(s, 9, machine, event);
        let ack = out.ack.expect("ack");
        assert_eq!((ack.seq, ack.status), (9, AckStatus::OutOfRange));
        assert_eq!(s2.fsm_state(), SystemState::Ready);
    }
}

/// Every event from every reachable state yields Accepted exactly when the
/// generated table has a row and its guard holds, so the ack mirrors the
/// generated `step`.
/// Verifies: REQ-LNK-031
#[test]
fn ack_matches_generated_table() {
    let s = ready();
    let (fault, _) = inject(active(), 1, 0, ev(SystemEvent::FaultDetected));
    let (shutdown, _) = inject(s, 1, 0, ev(SystemEvent::ShutdownRequest));
    assert_eq!(shutdown.fsm_state(), SystemState::Shutdown);
    for base in [s, active(), fault, shutdown] {
        for event in SystemEvent::ALL {
            let row = Fsm::find_transition(base.fsm_state(), event);
            let guard_ok = match row.and_then(|r| r.guard) {
                None => true,
                Some(Fsm::Guard::SensorsCalibrated) => true,
                Some(Fsm::Guard::FaultResolved) => false,
            };
            let expected = if row.is_some() && guard_ok {
                AckStatus::Accepted
            } else {
                AckStatus::RejectedByFsm
            };
            let (next, out) = inject(base, 7, 0, ev(event));
            assert_eq!(
                out.ack.map(|a| a.status),
                Some(expected),
                "{:?} in {:?}",
                event,
                base.fsm_state()
            );
            let to = row.map(|r| r.to).filter(|_| guard_ok);
            assert_eq!(next.fsm_state(), to.unwrap_or(base.fsm_state()));
        }
    }
}

/// A zero tick advances nothing in time and the PID refuses it, so the
/// output is 0; the next normal tick continues.
/// Verifies: REQ-LNK-030
#[test]
fn zero_dt_is_harmless() {
    let s = active();
    let (s2, out) = step(s, Inputs::default(), Millis(0));
    assert_eq!(s2.elapsed_ms(), s.elapsed_ms());
    assert!(out.control.output > -1e-9 && out.control.output < 1e-9);
    let (_, out) = tick(s2);
    assert!(out.control.output > 0.0);
}

/// Hello carries the generated model hash, the given firmware version and
/// one machine.
/// Verifies: REQ-LNK-030
#[test]
fn hello_reports_model() {
    let fw = FirmwareVersion {
        major: 1,
        minor: 2,
        patch: 3,
    };
    let h = hello(fw);
    assert_eq!(h.model_hash, MODEL_HASH);
    assert_eq!(MODEL_HASH, middleware_device::attitude_control::MODEL_HASH);
    assert_eq!(h.fw_version, fw);
    assert_eq!(h.machine_count, 1);
}
