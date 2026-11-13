#![no_std]
//! # middleware-device
//!
//! The pure device core shared by the RP2040 firmware and the std device
//! simulator (`tools/device-sim`). It owns no hardware and does no I/O: the
//! caller supplies the elapsed tick period and any injected event, and gets
//! back the next [`DeviceState`] and the telemetry for that tick.
//!
//! ## Model
//!
//! `examples/attitude_controller.yaml` is expanded with
//! `middleware_model!` into [`attitude_control`]. The device runs its single
//! state machine, `ControllerStateMachine` (machine id 0, so
//! [`MACHINE_COUNT`] is 1), and the `pitch_pid` math block's gains and
//! limits. [`MODEL_HASH`] is the generated hash, reported in [`hello`].
//!
//! ## One tick ([`step`])
//!
//! With `now = elapsed + dt`, in this order:
//!
//! 1. **Calibration.** The `sensors_calibrated` guard is true once
//!    `now >= CALIBRATION_MS`. The `fault_resolved` guard is true once the
//!    machine has been in `Fault` for at least `FAULT_RESOLVE_MS`.
//! 2. **Automatic transition.** In `Initializing`, once calibrated, the
//!    device feeds `Initialize` to the generated `step` itself, so the
//!    machine reaches `Ready` without any request. This is the only event
//!    the device generates; every other transition is injected.
//! 3. **Injected event** (`Inputs::inject`), validated and passed only
//!    through the generated `step` (REQ-LNK-031):
//!    - `machine >= MACHINE_COUNT`, or an `event` that is no
//!      `SystemEvent` discriminant: [`AckStatus::OutOfRange`], nothing runs;
//!    - the generated `step` reports `Remained` (a guard was false) or
//!      `Ignored` (no row for this state and event):
//!      [`AckStatus::RejectedByFsm`], the state is unchanged;
//!    - a transition fired: [`AckStatus::Accepted`].
//!
//!    The core never produces [`AckStatus::Disabled`]; a firmware built
//!    without event injection answers that itself.
//! 4. **Control law.** The model's hooks say when the controller runs:
//!    `Active` has `on_enter: enable_control` and
//!    `on_exit: disable_control`, so the PID runs exactly while the machine
//!    is in `Active`. `enable_control` and `prepare_control_loop` (entering
//!    `Ready`) reset the PID, so every activation starts from a clean
//!    integrator. In every other state the output is 0 and the PID
//!    telemetry terms are 0.
//! 5. **Plant.** The output drives the [`plant`] for `dt`.
//! 6. **Telemetry** for `now`: control (measurement is the angle the PID
//!    saw, before the plant moved), PID terms, and state machine telemetry
//!    with `state_id = SystemState::to_repr`, machine 0, time in state and
//!    the timestamp of the last transition (0 until the first one).
//!
//! The remaining hook actions keep bookkeeping only: `arm_actuators` /
//! `disarm_actuators` set [`DeviceState::armed`], `log_fault` counts
//! faults, `initialize_sensors` and `cleanup_resources` do nothing
//! (`Initializing` is never re-entered and `Shutdown` has no outgoing
//! transition).
//!
//! ## Injectable events from each state (after calibration)
//!
//! | state | accepted | rejected by FSM |
//! |---|---|---|
//! | `Initializing` | `Initialize` (skips the wait) | all others |
//! | `Ready` | `Start` (guard: calibrated), `ShutdownRequest` | `Start` before calibration, others |
//! | `Active` | `Stop`, `FaultDetected`, `ShutdownRequest` | others |
//! | `Fault` | `FaultCleared` after `FAULT_RESOLVE_MS`, `ShutdownRequest` | `FaultCleared` earlier, others |
//! | `Shutdown` | none | all |
//!
//! ## Time
//!
//! [`Millis`] is the tick period. Elapsed time is a saturating `u64` of
//! milliseconds. For the PID and plant `dt` is converted to seconds after
//! capping it at 65 535 ms; a zero `dt` makes the PID refuse the update, in
//! which case the output is 0 and the PID state is kept.
//!
//! ## Platform
//!
//! `#![no_std]`, no heap, no `unsafe`, no panics; every loop is bounded by
//! the generated transition table. The control law and plant use `f32`, the
//! documented "floating point on an FPU-less target" deviation in
//! `design.md`; no float is compared for equality. `tests/nostd_build.rs`
//! builds the crate for `thumbv6m-none-eabi`.
//!
//! ## Traceability
//!
//! - REQ-LNK-030: [`step`] advances plant, PID and state machine by one tick
//!   and fills that tick's telemetry
//! - REQ-LNK-031: injected events are acknowledged and pass only through
//!   the generated `step` ([`fsm`])

pub mod fsm;
pub mod plant;

/// Code generated from `examples/attitude_controller.yaml`.
///
/// The generated module and math block names (`PITCH_PID`) are not snake
/// case, the documented "style lints in generated code" deviation; only
/// those style lints are relaxed here.
#[allow(non_snake_case, clippy::type_complexity)]
mod model {
    middleware_codegen::middleware_model!("../../examples/attitude_controller.yaml");
}

pub use model::attitude_control;

use attitude_control::SystemState;
use middleware::control::{ControlBlock, PidController, PidGains, PidLimits};
use middleware_link::protocol::{Ack, AckStatus, Hello, InjectEvent};
pub use middleware_link::protocol::{
    ControlTelemetry, FirmwareVersion, PidTelemetry, StateMachineTelemetry,
};

use fsm::HookState;
use plant::{Plant, Seconds};

/// A duration in whole milliseconds; the tick period passed to [`step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Millis(pub u32);

/// Number of state machines in the model; valid `InjectEvent::machine`
/// values are `0..MACHINE_COUNT`.
pub const MACHINE_COUNT: u8 = 1;

/// Machine id of `ControllerStateMachine`, reported in state machine
/// telemetry.
pub const CONTROLLER_MACHINE: u8 = 0;

/// FNV-1a 64 hash of the model this core was generated from.
pub const MODEL_HASH: u64 = attitude_control::MODEL_HASH;

/// Time since start after which `sensors_calibrated` is true.
pub const CALIBRATION_MS: u64 = 500;

/// Time in `Fault` after which `fault_resolved` is true.
pub const FAULT_RESOLVE_MS: u64 = 1_000;

/// Pitch setpoint the controller tracks, in radians.
pub const SETPOINT_RAD: f32 = 0.2;

/// The `pitch_pid` controller with the model's gains and limits. The
/// runtime PID has a symmetric integral clamp, `INTEGRAL_MAX`; the model's
/// `integral_min` is its negation.
const PID: PidController = PidController::new(
    PidGains::new(
        attitude_control::PITCH_PID::KP,
        attitude_control::PITCH_PID::KI,
        attitude_control::PITCH_PID::KD,
    ),
    PidLimits::new(
        attitude_control::PITCH_PID::OUTPUT_MIN,
        attitude_control::PITCH_PID::OUTPUT_MAX,
        attitude_control::PITCH_PID::INTEGRAL_MAX,
    ),
);

/// Complete device state, passed and returned by value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceState {
    fsm: SystemState,
    hooks: HookState,
    pid: PidController,
    plant: Plant,
    elapsed_ms: u64,
    last_transition_ms: u64,
}

impl DeviceState {
    /// Power-on state: `Initializing`, plant at 0 rad, PID reset, time 0.
    pub const fn new() -> Self {
        Self {
            fsm: attitude_control::ControllerStateMachine::INITIAL_STATE,
            hooks: HookState::new(),
            pid: PID,
            plant: Plant::new(),
            elapsed_ms: 0,
            last_transition_ms: 0,
        }
    }

    /// Current state of `ControllerStateMachine`.
    pub fn fsm_state(&self) -> SystemState {
        self.fsm
    }

    /// Milliseconds since start.
    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }

    /// Milliseconds since the last transition (or since start).
    pub fn time_in_state_ms(&self) -> u64 {
        self.elapsed_ms.saturating_sub(self.last_transition_ms)
    }

    /// Timestamp of the last transition; 0 before the first.
    pub fn last_transition_ms(&self) -> u64 {
        self.last_transition_ms
    }

    /// Plant attitude angle in radians.
    pub fn angle(&self) -> f32 {
        self.plant.angle()
    }

    /// True between `arm_actuators` and `disarm_actuators`.
    pub fn armed(&self) -> bool {
        self.hooks.armed
    }

    /// True between `enable_control` and `disable_control`, that is while
    /// the machine is in `Active`.
    pub fn control_enabled(&self) -> bool {
        self.hooks.control_enabled
    }

    /// Number of `log_fault` calls (entries into `Fault`), saturating.
    pub fn fault_count(&self) -> u16 {
        self.hooks.faults
    }
}

impl Default for DeviceState {
    fn default() -> Self {
        Self::new()
    }
}

/// Inputs for one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Inputs {
    /// Event to inject this tick, answered by `Outputs::ack`.
    pub inject: Option<InjectEvent>,
}

/// Telemetry and replies produced by one tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outputs {
    /// Setpoint, measurement, output and error for this tick.
    pub control: ControlTelemetry,
    /// PID terms for this tick (all 0 when the controller is not running).
    pub pid: PidTelemetry,
    /// `ControllerStateMachine` state after this tick.
    pub state_machine: StateMachineTelemetry,
    /// Reply to `Inputs::inject`, present exactly when an event was
    /// injected.
    pub ack: Option<Ack>,
}

/// Advances the device by one tick of length `dt`; see the crate
/// documentation for the order of operations.
pub fn step(state: DeviceState, inputs: Inputs, dt: Millis) -> (DeviceState, Outputs) {
    let now = state.elapsed_ms.saturating_add(u64::from(dt.0));
    let state = DeviceState {
        elapsed_ms: now,
        ..state
    };

    let state = apply(state, fsm::auto_event(state.fsm, now));
    let (state, ack) = match inputs.inject {
        None => (state, None),
        Some(request) => {
            let (state, status) = inject(state, request);
            (
                state,
                Some(Ack {
                    seq: request.seq,
                    status,
                }),
            )
        }
    };

    let (hooks, pid) = if state.hooks.pid_reset {
        (
            HookState {
                pid_reset: false,
                ..state.hooks
            },
            state.pid.reset(),
        )
    } else {
        (state.hooks, state.pid)
    };

    let measurement = state.plant.angle();
    let dt_s = Seconds::from_millis(dt);
    let (pid, output, pid_telemetry) = if hooks.control_enabled {
        control(pid, measurement, dt_s)
    } else {
        (pid, 0.0, PidTelemetry::new(0.0, 0.0, 0.0, false))
    };
    let plant = state.plant.advance(output, dt_s);

    let next = DeviceState {
        hooks,
        pid,
        plant,
        ..state
    };
    let outputs = Outputs {
        control: ControlTelemetry::new(
            now,
            SETPOINT_RAD,
            measurement,
            output,
            SETPOINT_RAD - measurement,
        ),
        pid: pid_telemetry,
        state_machine: StateMachineTelemetry::new(
            u16::from(next.fsm.to_repr()),
            next.time_in_state_ms(),
            next.last_transition_ms,
            CONTROLLER_MACHINE,
        ),
        ack,
    };
    (next, outputs)
}

/// The session greeting for firmware version `fw`.
pub fn hello(fw: FirmwareVersion) -> Hello {
    Hello {
        model_hash: MODEL_HASH,
        fw_version: fw,
        machine_count: MACHINE_COUNT,
    }
}

/// Feeds `event` (if any) to the generated `step` with guards evaluated at
/// the current time, recording the transition time when one fires.
fn apply(state: DeviceState, event: Option<attitude_control::SystemEvent>) -> DeviceState {
    match event {
        None => state,
        Some(event) => inject_valid(state, event).0,
    }
}

/// Validates and applies one injected event.
fn inject(state: DeviceState, request: InjectEvent) -> (DeviceState, AckStatus) {
    match fsm::decode_event(request) {
        None => (state, AckStatus::OutOfRange),
        Some(event) => {
            let (state, fired) = inject_valid(state, event);
            let status = if fired {
                AckStatus::Accepted
            } else {
                AckStatus::RejectedByFsm
            };
            (state, status)
        }
    }
}

/// Applies a known event; returns the new state and whether a transition
/// fired.
fn inject_valid(state: DeviceState, event: attitude_control::SystemEvent) -> (DeviceState, bool) {
    let guards = fsm::guards(state.fsm, state.elapsed_ms, state.time_in_state_ms());
    let hooks = state.hooks.with_guards(guards);
    match fsm::apply_event(state.fsm, event, hooks) {
        None => (state, false),
        Some((fsm_state, hooks)) => (
            DeviceState {
                fsm: fsm_state,
                hooks,
                last_transition_ms: state.elapsed_ms,
                ..state
            },
            true,
        ),
    }
}

/// Runs one PID update on `measurement`; a refused update (zero `dt`)
/// yields output 0 and keeps the PID state.
fn control(
    pid: PidController,
    measurement: f32,
    dt: Seconds,
) -> (PidController, f32, PidTelemetry) {
    match pid.update((SETPOINT_RAD, measurement), dt.get()) {
        Ok((next, output)) => {
            let terms = plant::pid_terms(&pid, &next, SETPOINT_RAD, measurement, dt);
            (next, output, terms)
        }
        Err(_) => (pid, 0.0, PidTelemetry::new(0.0, 0.0, 0.0, false)),
    }
}
