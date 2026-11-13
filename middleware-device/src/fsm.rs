//! `ControllerStateMachine` glue: the device's `Hooks` implementation,
//! guard evaluation, wire-to-event decoding and the single call site of the
//! generated `step`.
//!
//! [`HookState`] is a small `Copy` value. [`apply_event`] copies it, lets
//! the generated `step` mutate the copy through the `Hooks` trait, and
//! returns the copy only if a transition fired, so a rejected event leaves
//! both the machine state and the hook state exactly as they were.
//!
//! Guards are plain fields of [`HookState`], set by [`HookState::with_guards`]
//! from [`guards`] (a pure function of state and time) before each event,
//! so guard methods have no side effects and are deterministic.
//!
//! The `Hooks::Error` type is [`core::convert::Infallible`]: no device
//! action can fail, and the generated `StepError` is matched away without a
//! panic path.
//!
//! # Traceability
//!
//! - REQ-LNK-031: events are decoded with the generated `from_repr` and
//!   applied only through the generated `step`

use core::convert::Infallible;

use crate::attitude_control::{ControllerStateMachine as Fsm, SystemEvent, SystemState};
use crate::{CALIBRATION_MS, FAULT_RESOLVE_MS, MACHINE_COUNT};
use middleware_link::protocol::InjectEvent;

/// Values of the model's two guards at one instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Guards {
    /// `sensors_calibrated`.
    pub calibrated: bool,
    /// `fault_resolved`.
    pub fault_resolved: bool,
}

/// Guard values for machine state `state` at time `now_ms`, having been in
/// that state for `in_state_ms`.
///
/// `sensors_calibrated` holds from [`CALIBRATION_MS`] after start;
/// `fault_resolved` holds after [`FAULT_RESOLVE_MS`] in `Fault`.
pub fn guards(state: SystemState, now_ms: u64, in_state_ms: u64) -> Guards {
    Guards {
        calibrated: now_ms >= CALIBRATION_MS,
        fault_resolved: state == SystemState::Fault && in_state_ms >= FAULT_RESOLVE_MS,
    }
}

/// The event the device feeds itself this tick: `Initialize` once the
/// sensors are calibrated while still `Initializing`, otherwise none.
pub fn auto_event(state: SystemState, now_ms: u64) -> Option<SystemEvent> {
    if state == SystemState::Initializing && now_ms >= CALIBRATION_MS {
        Some(SystemEvent::Initialize)
    } else {
        None
    }
}

/// Maps a wire request to a model event, or `None` if `machine` is not
/// below [`MACHINE_COUNT`] or `event` is not a `SystemEvent` discriminant.
pub fn decode_event(request: InjectEvent) -> Option<SystemEvent> {
    if request.machine >= MACHINE_COUNT {
        return None;
    }
    u8::try_from(request.event)
        .ok()
        .and_then(SystemEvent::from_repr)
}

/// Guard inputs and the bookkeeping the model's actions update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookState {
    /// Current guard values.
    pub guards: Guards,
    /// Set by `enable_control`, cleared by `disable_control`.
    pub control_enabled: bool,
    /// Set by `arm_actuators`, cleared by `disarm_actuators`.
    pub armed: bool,
    /// Set by `enable_control` and `prepare_control_loop`; the tick resets
    /// the PID and clears it.
    pub pid_reset: bool,
    /// `log_fault` calls, saturating.
    pub faults: u16,
}

impl HookState {
    /// Power-on hook state: all flags clear, no faults.
    pub const fn new() -> Self {
        Self {
            guards: Guards {
                calibrated: false,
                fault_resolved: false,
            },
            control_enabled: false,
            armed: false,
            pid_reset: false,
            faults: 0,
        }
    }

    /// The same state with guard values replaced.
    pub fn with_guards(self, guards: Guards) -> Self {
        Self { guards, ..self }
    }
}

impl Default for HookState {
    fn default() -> Self {
        Self::new()
    }
}

impl Fsm::Hooks for HookState {
    type Error = Infallible;

    fn sensors_calibrated(&self) -> bool {
        self.guards.calibrated
    }
    fn fault_resolved(&self) -> bool {
        self.guards.fault_resolved
    }
    fn initialize_sensors(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
    fn prepare_control_loop(&mut self) -> Result<(), Infallible> {
        self.pid_reset = true;
        Ok(())
    }
    fn enable_control(&mut self) -> Result<(), Infallible> {
        self.control_enabled = true;
        self.pid_reset = true;
        Ok(())
    }
    fn disable_control(&mut self) -> Result<(), Infallible> {
        self.control_enabled = false;
        Ok(())
    }
    fn log_fault(&mut self) -> Result<(), Infallible> {
        self.faults = self.faults.saturating_add(1);
        Ok(())
    }
    fn cleanup_resources(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
    fn arm_actuators(&mut self) -> Result<(), Infallible> {
        self.armed = true;
        Ok(())
    }
    fn disarm_actuators(&mut self) -> Result<(), Infallible> {
        self.armed = false;
        Ok(())
    }
}

/// Runs the generated `step` for `event` in `state`.
///
/// Returns the new machine state and hook state if a transition fired, or
/// `None` if the generated `step` reported `Remained` (guard false) or
/// `Ignored` (no matching row).
pub fn apply_event(
    state: SystemState,
    event: SystemEvent,
    hooks: HookState,
) -> Option<(SystemState, HookState)> {
    let mut scratch = hooks;
    match Fsm::step(state, event, &mut scratch) {
        Ok((next, Fsm::Outcome::Transitioned { .. })) => Some((next, scratch)),
        Ok((_, Fsm::Outcome::Remained | Fsm::Outcome::Ignored)) => None,
        Err(
            Fsm::StepError::ExitFailed(never)
            | Fsm::StepError::ActionFailed(never)
            | Fsm::StepError::EntryFailed(never),
        ) => match never {},
    }
}
