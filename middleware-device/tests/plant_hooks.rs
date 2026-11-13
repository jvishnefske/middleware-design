//! Requirements-based tests for the plant, the PID telemetry terms and the
//! device's `Hooks` implementation, called directly rather than through a
//! full `step`, so boundary cases the closed loop never reaches (output
//! saturation above the limit, a non-finite plant step, hooks on states the
//! model never enters or leaves) are exercised.
//!
//! # Traceability
//! - REQ-LNK-030: plant advance and PID telemetry for one tick
//! - REQ-LNK-031: hook actions run only through the generated `step`, and
//!   hooks with no device effect leave the hook state unchanged

// Test code: a panic is a test failure, which is the intended reporting mechanism.
// float_cmp: each expected value is computed with the same operations (or is
// exactly representable), so results are compared bit for bit on purpose.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::float_cmp))]

use middleware::control::{ControlBlock, PidController, PidGains, PidLimits};
use middleware_device::attitude_control::ControllerStateMachine::Hooks;
use middleware_device::fsm::HookState;
use middleware_device::plant::{pid_terms, Plant, Seconds, MAX_DT_MS, PLANT_GAIN};
use middleware_device::{DeviceState, Millis};

/// A P-only controller with output limits of ±1.
fn p_only() -> PidController {
    PidController::new(
        PidGains::new(1.0, 0.0, 0.0),
        PidLimits::new(-1.0, 1.0, 10.0),
    )
}

/// Tick periods convert exactly to seconds; periods past `u16::MAX` ms are
/// capped at [`MAX_DT_MS`].
/// Verifies: REQ-LNK-030
#[test]
fn seconds_from_millis_caps_at_max() {
    assert_eq!(Seconds::from_millis(Millis(0)).get(), 0.0);
    assert_eq!(Seconds::from_millis(Millis(10)).get(), 0.01);
    let cap = f32::from(MAX_DT_MS) / 1000.0;
    assert_eq!(
        Seconds::from_millis(Millis(u32::from(MAX_DT_MS))).get(),
        cap
    );
    assert_eq!(
        Seconds::from_millis(Millis(u32::from(MAX_DT_MS) + 1)).get(),
        cap
    );
    assert_eq!(Seconds::from_millis(Millis(u32::MAX)).get(), cap);
}

/// The plant integrates `PLANT_GAIN * u * dt` from any starting angle.
/// Verifies: REQ-LNK-030
#[test]
fn plant_advances_from_given_angle() {
    let start = Plant::at(0.5);
    assert_eq!(start.angle(), 0.5);
    let dt = Seconds::from_millis(Millis(500));
    let next = start.advance(1.0, dt);
    assert_eq!(next.angle(), 0.5 + PLANT_GAIN * 0.5);
    assert_eq!(next.advance(-1.0, dt).angle(), 0.5);
    assert_eq!(Plant::default(), Plant::new());
    assert_eq!(Plant::new().angle(), 0.0);
}

/// A step that would make the angle non-finite (overflow to infinity, or
/// a NaN output) leaves the plant unchanged.
/// Verifies: REQ-LNK-030
#[test]
fn plant_ignores_non_finite_step() {
    let dt = Seconds::from_millis(Millis(1000));
    let edge = Plant::at(f32::MAX);
    assert_eq!(edge.advance(1.0, dt), edge);
    assert_eq!(Plant::at(-f32::MAX).advance(-1.0, dt), Plant::at(-f32::MAX));
    assert_eq!(Plant::new().advance(f32::NAN, dt), Plant::new());
}

/// The telemetry flags saturation when the raw sum is above the upper
/// limit or below the lower one, and not at or inside the limits.
/// Verifies: REQ-LNK-030
#[test]
fn pid_terms_flag_saturation_on_both_sides() {
    let dt = Seconds::from_millis(Millis(10));
    let pid = p_only();

    let above = pid_terms(&pid, &pid, 5.0, 0.0, dt);
    assert_eq!(above.p_term, 5.0);
    assert!(above.saturated);

    let below = pid_terms(&pid, &pid, -5.0, 0.0, dt);
    assert_eq!(below.p_term, -5.0);
    assert!(below.saturated);

    let at_max = pid_terms(&pid, &pid, 1.0, 0.0, dt);
    assert!(!at_max.saturated);
    let at_min = pid_terms(&pid, &pid, -1.0, 0.0, dt);
    assert!(!at_min.saturated);
}

/// D is `-Kd` times the measurement rate once a previous measurement
/// exists, and 0 on the first update; I is `Ki` times the integral after
/// the update.
/// Verifies: REQ-LNK-030
#[test]
fn pid_terms_mirror_update() {
    let dt = Seconds::from_millis(Millis(100));
    let pid = PidController::new(
        PidGains::new(0.0, 1.0, 1.0),
        PidLimits::new(-10.0, 10.0, 10.0),
    );
    let (first, _) = pid.update((1.0, 0.0), dt.get()).expect("first update");
    let terms = pid_terms(&pid, &first, 1.0, 0.0, dt);
    assert_eq!(terms.d_term, 0.0);
    assert_eq!(terms.i_term, first.state().integral);

    let (second, _) = first.update((1.0, 0.5), dt.get()).expect("second update");
    let terms = pid_terms(&first, &second, 1.0, 0.5, dt);
    assert_eq!(terms.d_term, -0.5 / dt.get());
    assert_eq!(terms.p_term, 0.0);
}

/// `initialize_sensors` (entry of the initial state) and
/// `cleanup_resources` (exit of the terminal state) are never run by the
/// generated `step`, and have no device effect: the hook state is
/// unchanged and they cannot fail.
/// Verifies: REQ-LNK-031
#[test]
fn effect_free_hooks_leave_state_unchanged() {
    let mut hooks = HookState::default();
    assert_eq!(hooks, HookState::new());
    assert_eq!(hooks.initialize_sensors(), Ok(()));
    assert_eq!(hooks, HookState::new());
    assert_eq!(hooks.cleanup_resources(), Ok(()));
    assert_eq!(hooks, HookState::new());
}

/// The default device state is the power-on state.
/// Verifies: REQ-LNK-030
#[test]
fn default_device_state_is_power_on() {
    assert_eq!(DeviceState::default(), DeviceState::new());
}
