//! Fixed-rate control loop hosting the device core.
//!
//! [`control_task`] runs alone on its own executor on core 1 (see
//! `main.rs`), ticking at [`CONTROL_HZ`] (100 Hz) with an
//! [`embassy_time::Ticker`]. Ticker deadlines are absolute, so a late tick
//! does not accumulate drift. Each tick:
//!
//! 1. takes at most one pending `InjectEvent` from [`crate::ipc::EVENTS`]
//!    with `try_receive` (never awaits the link);
//! 2. calls the pure `device::step(state, inputs, Millis(10))`;
//! 3. forwards `Outputs::ack`, if any, to [`crate::ipc::ACKS`] on every
//!    tick;
//! 4. on every [`TELEMETRY_DECIMATION`]-th tick (20 Hz) publishes the
//!    control, PID and state machine telemetry to
//!    [`crate::ipc::TELEMETRY`].
//!
//! Both publishes are drop-oldest and never block (see [`crate::ipc`]).
//!
//! # Device core
//!
//! `device` is an alias for the `middleware-device` crate, the pure device
//! core (generated model, PID, plant, state machine). The core answers
//! injects with `Accepted`, `RejectedByFsm` or `OutOfRange`; it never
//! produces `Disabled`, which the link answers itself when the
//! `event-injection` feature is off. [`hello`] builds the session greeting
//! from the core's model hash and machine count.

use embassy_time::{Duration, Ticker};
use middleware_device as device;
use middleware_link::protocol::{FirmwareVersion, Hello};

use crate::ipc::{publish_ack, publish_telemetry, Published, TelemetryItem, EVENTS};

/// Control loop rate.
pub const CONTROL_HZ: u64 = 100;

/// Telemetry rate over the link.
pub const TELEMETRY_HZ: u64 = 20;

/// Control ticks per telemetry sample.
pub const TELEMETRY_DECIMATION: u32 = 5;

const _: () = assert!(CONTROL_HZ == TELEMETRY_HZ * 5);

/// Time step handed to `step`: 1000 / [`CONTROL_HZ`] ms.
const DT: device::Millis = device::Millis(10);

/// Whether telemetry is published on control tick `tick`.
pub const fn telemetry_due(tick: u32) -> bool {
    tick.is_multiple_of(TELEMETRY_DECIMATION)
}

/// Firmware version from this crate's `Cargo.toml`.
fn firmware_version() -> FirmwareVersion {
    FirmwareVersion {
        major: env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap_or(0),
        minor: env!("CARGO_PKG_VERSION_MINOR").parse().unwrap_or(0),
        patch: env!("CARGO_PKG_VERSION_PATCH").parse().unwrap_or(0),
    }
}

/// The `Hello` sent at the start of every link session. Pure; safe to
/// call from the link on core 0.
pub fn hello() -> Hello {
    device::hello(firmware_version())
}

/// Logs a lossy publish at trace level.
fn note_loss(what: &str, published: Published) {
    if published != Published::Queued {
        defmt::trace!("control: {=str} queue full: {}", what, published);
    }
}

/// The fixed-rate control loop. Runs on core 1's executor only.
#[embassy_executor::task]
pub async fn control_task() -> ! {
    let mut ticker = Ticker::every(Duration::from_hz(CONTROL_HZ));
    let mut state = device::DeviceState::new();
    let mut tick: u32 = 0;
    defmt::info!(
        "control: {} Hz on core 1, telemetry {} Hz",
        CONTROL_HZ,
        TELEMETRY_HZ
    );
    loop {
        ticker.next().await;
        let inputs = device::Inputs {
            inject: EVENTS.try_receive().ok(),
        };
        let (next, outputs) = device::step(state, inputs, DT);
        state = next;
        if let Some(ack) = outputs.ack {
            note_loss("ack", publish_ack(ack));
        }
        if telemetry_due(tick) {
            note_loss(
                "telemetry",
                publish_telemetry(TelemetryItem::Control(outputs.control)),
            );
            note_loss(
                "telemetry",
                publish_telemetry(TelemetryItem::Pid(outputs.pid)),
            );
            note_loss(
                "telemetry",
                publish_telemetry(TelemetryItem::StateMachine(outputs.state_machine)),
            );
        }
        tick = tick.wrapping_add(1);
    }
}
