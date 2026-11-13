//! Simulated plant and PID telemetry terms.
//!
//! The plant is a single-axis attitude whose rate is proportional to the
//! controller output (a first-order integrating plant):
//!
//! `d(angle)/dt = PLANT_GAIN * u`, with `u` in `[-1, 1]` from the PID.
//!
//! It is integrated with forward Euler over each tick. With the
//! `pitch_pid` gains (Kp 1.5, Ki 0.05, Kd 0.3) and `PLANT_GAIN` 2 rad/s the
//! closed loop is a first-order lag with a time constant of about
//! `(1 + Kd * PLANT_GAIN) / (Kp * PLANT_GAIN)` ≈ 0.53 s, so the angle
//! settles on the setpoint within a few seconds and an integrating plant
//! leaves no steady-state error. At a 10 ms tick the discrete loop is
//! stable (`Kd * PLANT_GAIN` = 0.6 < 1).
//!
//! Values are `f32`, the documented floating-point deviation; a step that
//! would make the angle non-finite leaves it unchanged.
//!
//! # Traceability
//!
//! - REQ-LNK-030: plant advance and PID telemetry for one tick

use middleware::control::PidController;
use middleware_link::protocol::PidTelemetry;

use crate::Millis;

/// Plant rate per unit of controller output, in rad/s.
pub const PLANT_GAIN: f32 = 2.0;

/// Largest tick, in milliseconds, used for the PID and plant; longer
/// periods are capped to this.
pub const MAX_DT_MS: u16 = u16::MAX;

/// A duration in seconds, converted from a tick period.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default)]
pub struct Seconds(f32);

impl Seconds {
    /// `dt` in seconds, after capping at [`MAX_DT_MS`]. Exact for whole
    /// milliseconds up to the cap, since every `u16` is an exact `f32`.
    pub fn from_millis(dt: Millis) -> Self {
        let ms = u16::try_from(dt.0).unwrap_or(MAX_DT_MS);
        Self(f32::from(ms) / 1000.0)
    }

    /// The value in seconds.
    pub fn get(self) -> f32 {
        self.0
    }
}

/// Plant state: the attitude angle in radians.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Plant {
    angle: f32,
}

impl Plant {
    /// Plant at rest at 0 rad.
    pub const fn new() -> Self {
        Self { angle: 0.0 }
    }

    /// Plant at `angle` radians.
    pub const fn at(angle: f32) -> Self {
        Self { angle }
    }

    /// Attitude angle in radians.
    pub fn angle(&self) -> f32 {
        self.angle
    }

    /// The plant after applying output `u` for `dt`.
    pub fn advance(self, u: f32, dt: Seconds) -> Self {
        let next = self.angle + PLANT_GAIN * u * dt.get();
        if next.is_finite() {
            Self { angle: next }
        } else {
            self
        }
    }
}

/// P, I and D contributions of the update that turned `before` into
/// `after` for `setpoint` and `measurement` over `dt`, and whether the
/// output limits clipped their sum.
///
/// Mirrors `PidController::update`: P is `Kp * error`, I is `Ki` times the
/// clamped integral after the update, and D is `-Kd` times the measurement
/// rate (0 when `before` had no previous measurement).
pub fn pid_terms(
    before: &PidController,
    after: &PidController,
    setpoint: f32,
    measurement: f32,
    dt: Seconds,
) -> PidTelemetry {
    let gains = after.gains();
    let limits = after.limits();
    let p = gains.kp * (setpoint - measurement);
    let i = gains.ki * after.state().integral;
    let d = match before.state().prev_measurement {
        Some(prev) => -gains.kd * (measurement - prev) / dt.get(),
        None => 0.0,
    };
    let raw = p + i + d;
    let saturated = raw > limits.output_max || raw < limits.output_min;
    PidTelemetry::new(p, i, d, saturated)
}
