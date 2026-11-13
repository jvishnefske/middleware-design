//! Telemetry history received from the device.
//!
//! [`Telemetry`] holds the last [`HISTORY`] samples of each stream in a
//! [`Ring`], the latest state reported by each machine, and the latest
//! heartbeat. The `record_*` methods are pure transitions: each takes the
//! history and one telemetry message and returns the new history.
//!
//! PID telemetry carries no timestamp, so each PID sample is stamped with
//! the timestamp of the most recent control sample (0 before the first).
//!
//! # Traceability
//! - REQ-LNK-044: telemetry history is held in bounded ring buffers

use std::collections::BTreeMap;

use middleware_link::protocol::{ControlTelemetry, PidTelemetry, StateMachineTelemetry};

use crate::catalog::{MachineId, StateId};
use crate::ring::Ring;

/// Samples kept per telemetry stream.
pub const HISTORY: usize = 512;

/// One control loop sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlSample {
    /// Device timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Setpoint.
    pub setpoint: f32,
    /// Measurement.
    pub measurement: f32,
    /// Controller output.
    pub output: f32,
    /// Error (setpoint minus measurement).
    pub error: f32,
}

/// One PID internals sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PidSample {
    /// Timestamp of the latest control sample when this arrived.
    pub timestamp_ms: u64,
    /// Proportional term.
    pub p_term: f32,
    /// Integral term.
    pub i_term: f32,
    /// Derivative term.
    pub d_term: f32,
    /// Whether the output saturated.
    pub saturated: bool,
}

/// One state machine report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateSample {
    /// Reporting machine.
    pub machine: MachineId,
    /// Current state.
    pub state: StateId,
    /// Time spent in the state, in milliseconds.
    pub state_duration_ms: u64,
    /// Device timestamp of the last transition, in milliseconds.
    pub last_transition_ms: u64,
}

/// Bounded telemetry history.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Telemetry {
    /// Control loop samples, oldest first.
    pub control: Ring<ControlSample, HISTORY>,
    /// PID samples, oldest first.
    pub pid: Ring<PidSample, HISTORY>,
    /// State changes, oldest first: a report is appended only when its
    /// machine's state differs from the previous report.
    pub state_changes: Ring<StateSample, HISTORY>,
    /// Latest report per machine.
    pub current: BTreeMap<MachineId, StateSample>,
    /// Device uptime from the latest heartbeat.
    pub last_heartbeat_ms: Option<u64>,
}

impl Telemetry {
    /// Records a control sample.
    pub fn record_control(self, m: &ControlTelemetry) -> Self {
        Self {
            control: self.control.push(ControlSample {
                timestamp_ms: m.timestamp_ms,
                setpoint: m.setpoint,
                measurement: m.measurement,
                output: m.output,
                error: m.error,
            }),
            ..self
        }
    }

    /// Records a PID sample.
    pub fn record_pid(self, m: &PidTelemetry) -> Self {
        let timestamp_ms = self.control.latest().map_or(0, |c| c.timestamp_ms);
        Self {
            pid: self.pid.push(PidSample {
                timestamp_ms,
                p_term: m.p_term,
                i_term: m.i_term,
                d_term: m.d_term,
                saturated: m.saturated,
            }),
            ..self
        }
    }

    /// Records a state machine report.
    pub fn record_state(self, m: &StateMachineTelemetry) -> Self {
        let sample = StateSample {
            machine: MachineId(m.machine),
            state: StateId(m.state_id),
            state_duration_ms: m.state_duration_ms,
            last_transition_ms: m.last_transition,
        };
        let changed = self
            .current
            .get(&sample.machine)
            .is_none_or(|prev| prev.state != sample.state);
        let state_changes = if changed {
            self.state_changes.push(sample)
        } else {
            self.state_changes
        };
        let mut current = self.current;
        current.insert(sample.machine, sample);
        Self {
            state_changes,
            current,
            ..self
        }
    }

    /// Records a heartbeat.
    pub fn record_heartbeat(self, uptime_ms: u64) -> Self {
        Self {
            last_heartbeat_ms: Some(uptime_ms),
            ..self
        }
    }

    /// Latest reported state of `machine`.
    pub fn state_of(&self, machine: MachineId) -> Option<StateId> {
        self.current.get(&machine).map(|s| s.state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-LNK-044
    #[test]
    fn every_stream_is_bounded() {
        let t = (0..2000u64).fold(Telemetry::default(), |t, i| {
            let state = u16::try_from(i % 3).unwrap_or(0);
            t.record_control(&ControlTelemetry::new(i, 1.0, 0.5, 0.25, 0.5))
                .record_pid(&PidTelemetry::new(0.1, 0.2, 0.3, false))
                .record_state(&StateMachineTelemetry::new(state, i, i, 0))
        });
        assert_eq!(t.control.len(), HISTORY);
        assert_eq!(t.pid.len(), HISTORY);
        assert_eq!(t.state_changes.len(), HISTORY);
        assert_eq!(t.control.latest().map(|c| c.timestamp_ms), Some(1999));
        assert_eq!(t.pid.latest().map(|p| p.timestamp_ms), Some(1999));
        assert_eq!(t.state_of(MachineId(0)), Some(StateId(1999 % 3)));
    }

    #[test]
    fn repeated_state_reports_are_not_changes() {
        let t = Telemetry::default()
            .record_state(&StateMachineTelemetry::new(1, 0, 0, 0))
            .record_state(&StateMachineTelemetry::new(1, 10, 0, 0))
            .record_state(&StateMachineTelemetry::new(2, 0, 20, 0))
            .record_state(&StateMachineTelemetry::new(1, 0, 0, 1))
            .record_heartbeat(42);
        assert_eq!(t.state_changes.len(), 3);
        assert_eq!(t.current.len(), 2);
        assert_eq!(t.state_of(MachineId(0)), Some(StateId(2)));
        assert_eq!(t.state_of(MachineId(9)), None);
        assert_eq!(t.last_heartbeat_ms, Some(42));
    }
}
