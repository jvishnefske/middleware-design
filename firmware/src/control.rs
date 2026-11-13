//! Fixed-rate control loop (placeholder for the `middleware-device` core).
//!
//! [`control_task`] runs alone on its own executor on core 1 (see
//! `main.rs`), ticking at [`CONTROL_HZ`] with an [`embassy_time::Ticker`].
//! Ticker deadlines are absolute, so a late tick does not accumulate drift.
//! Each tick:
//!
//! 1. drains up to [`EVENT_CAPACITY`] pending events from
//!    [`crate::ipc::EVENTS`] with `try_receive` (never awaits the link);
//! 2. calls the pure [`ControlState::step`];
//! 3. publishes the resulting [`Telemetry`] with drop-oldest semantics via
//!    [`crate::ipc::publish_telemetry`].
//!
//! # Integration point: `middleware-device`
//!
//! [`ControlState`] and [`ControlState::step`] stand in for the device
//! core's state type and its pure `step(state, inputs) -> (state, outputs)`
//! function. When that crate exists, replace `ControlState` with its state,
//! map drained [`ControlEvent`]s to its inputs and its outputs to
//! [`Telemetry`]; the task shell stays as is.

use embassy_time::{Duration, Ticker};
use heapless::Vec;

use crate::ipc::{publish_telemetry, ControlEvent, Published, Telemetry, EVENTS, EVENT_CAPACITY};

/// Control loop rate.
pub const CONTROL_HZ: u64 = 100;

/// Placeholder control state: a tick counter and an applied-event count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ControlState {
    /// Ticks executed so far (wrapping).
    seq: u32,
    /// Events applied so far (saturating).
    events_applied: u32,
    /// Last injected value per the most recent event, for the heartbeat.
    last_value: i32,
}

impl ControlState {
    /// Initial state at boot.
    pub const fn new() -> Self {
        Self {
            seq: 0,
            events_applied: 0,
            last_value: 0,
        }
    }

    /// Advances one tick: applies `events` in order and emits telemetry.
    ///
    /// Pure: no I/O, no time source, bounded by `events.len()`.
    pub fn step(self, events: &[ControlEvent]) -> (Self, Telemetry) {
        let last_value = events
            .iter()
            .fold(self.last_value, |_, event| match *event {
                ControlEvent::Inject { signal: _, value } => value,
            });
        let applied = u32::try_from(events.len()).unwrap_or(u32::MAX);
        let next = Self {
            seq: self.seq.wrapping_add(1),
            events_applied: self.events_applied.saturating_add(applied),
            last_value,
        };
        let telemetry = Telemetry {
            seq: next.seq,
            events_applied: next.events_applied,
        };
        (next, telemetry)
    }
}

/// Takes at most [`EVENT_CAPACITY`] queued events without waiting.
fn drain_events() -> Vec<ControlEvent, EVENT_CAPACITY> {
    let mut events = Vec::new();
    for _ in 0..EVENT_CAPACITY {
        match EVENTS.try_receive() {
            Ok(event) => {
                if events.push(event).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    events
}

/// The fixed-rate control loop. Runs on core 1's executor only.
#[embassy_executor::task]
pub async fn control_task() -> ! {
    let mut ticker = Ticker::every(Duration::from_hz(CONTROL_HZ));
    let mut state = ControlState::new();
    defmt::info!("control: running at {} Hz on core 1", CONTROL_HZ);
    loop {
        ticker.next().await;
        let events = drain_events();
        let (next, telemetry) = state.step(&events);
        state = next;
        if publish_telemetry(telemetry) != Published::Queued {
            defmt::trace!("control: telemetry queue full, oldest dropped");
        }
        if telemetry.seq % u32::try_from(CONTROL_HZ).unwrap_or(1) == 0 {
            defmt::debug!(
                "control: heartbeat {} (last value {})",
                telemetry,
                state.last_value
            );
        }
    }
}
