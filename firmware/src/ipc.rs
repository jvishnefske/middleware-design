//! Bounded channels and message types between the control core and the link.
//!
//! Two static [`Channel`]s with [`CriticalSectionRawMutex`] connect the
//! control task (core 1) and the WebSocket task (core 0). On the RP2040 the
//! `critical-section` implementation provided by embassy-rp takes a hardware
//! spinlock and masks interrupts, so the channels are safe across cores. Each
//! critical section only copies one small `Copy` message, so the time either
//! core can be held off is a few dozen cycles and independent of link load.
//!
//! | Channel       | Direction     | Capacity               | Full-queue policy |
//! |---------------|---------------|------------------------|-------------------|
//! | [`TELEMETRY`] | control -> ws | [`TELEMETRY_CAPACITY`] | drop oldest       |
//! | [`EVENTS`]    | ws -> control | [`EVENT_CAPACITY`]     | reject newest     |
//!
//! Neither side ever awaits the other's progress:
//!
//! - Control publishes with [`publish_telemetry`], which uses `try_send` and,
//!   when the queue is full, discards the oldest sample and retries. A slow or
//!   disconnected link therefore only loses old telemetry; it can never stall
//!   the control loop.
//! - The link submits events with `try_send` only (`submit_event`, compiled
//!   only with the `event-injection` feature); a full queue is answered to the client with [`AckStatus::QueueFull`].
//!   Control drains at most [`EVENT_CAPACITY`] events per tick with
//!   `try_receive`.
//!
//! The message types are placeholders for the `middleware-device` core's
//! input/output types and will be replaced by them.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, TrySendError};

/// Telemetry queue depth: 8 samples, i.e. 80 ms of history at 100 Hz.
pub const TELEMETRY_CAPACITY: usize = 8;

/// Event queue depth: at most this many events are applied per control tick.
pub const EVENT_CAPACITY: usize = 4;

/// One control-loop output sample (placeholder heartbeat).
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub struct Telemetry {
    /// Control tick counter, wraps at `u32::MAX`.
    pub seq: u32,
    /// Total events applied by control since boot (saturating).
    pub events_applied: u32,
}

/// An input injected into the control loop from the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum ControlEvent {
    /// Set model signal `signal` to `value` (placeholder shape until the
    /// `middleware-device` event type exists).
    #[expect(
        dead_code,
        reason = "constructed by link::codec::decode_request once middleware-link is integrated"
    )]
    Inject {
        /// Signal identifier.
        signal: u16,
        /// Raw value.
        value: i32,
    },
}

/// Status the link reports back for an InjectEvent request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum AckStatus {
    /// Queued for the next control tick.
    #[cfg_attr(
        not(feature = "event-injection"),
        expect(
            dead_code,
            reason = "only produced by ipc::submit_event (event-injection)"
        )
    )]
    Accepted,
    /// The firmware was built without the `event-injection` feature.
    #[cfg_attr(
        feature = "event-injection",
        expect(dead_code, reason = "only produced when event-injection is off")
    )]
    Disabled,
    /// The event queue was full; the event was not queued.
    #[cfg_attr(
        not(feature = "event-injection"),
        expect(
            dead_code,
            reason = "only produced by ipc::submit_event (event-injection)"
        )
    )]
    QueueFull,
}

/// Outcome of [`publish_telemetry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum Published {
    /// Queued without loss.
    Queued,
    /// The queue was full; the oldest sample was discarded to make room.
    ReplacedOldest,
    /// The queue stayed full even after discarding (only possible if the
    /// consumer raced us); this sample was dropped.
    Dropped,
}

/// Control -> link telemetry queue.
pub static TELEMETRY: Channel<CriticalSectionRawMutex, Telemetry, TELEMETRY_CAPACITY> =
    Channel::new();

/// Link -> control event queue.
pub static EVENTS: Channel<CriticalSectionRawMutex, ControlEvent, EVENT_CAPACITY> = Channel::new();

/// Publishes a telemetry sample without ever blocking (drop-oldest).
pub fn publish_telemetry(sample: Telemetry) -> Published {
    match TELEMETRY.try_send(sample) {
        Ok(()) => Published::Queued,
        Err(TrySendError::Full(sample)) => {
            // Discard the oldest queued sample; an `Err` here just means the
            // link drained it first, which also makes room.
            let _ = TELEMETRY.try_receive();
            match TELEMETRY.try_send(sample) {
                Ok(()) => Published::ReplacedOldest,
                Err(TrySendError::Full(_)) => Published::Dropped,
            }
        }
    }
}

/// Offers an event to control without blocking.
///
/// Only compiled with the `event-injection` feature; without it the link
/// never touches [`EVENTS`] and answers [`AckStatus::Disabled`].
#[cfg(feature = "event-injection")]
pub fn submit_event(event: ControlEvent) -> AckStatus {
    match EVENTS.try_send(event) {
        Ok(()) => AckStatus::Accepted,
        Err(TrySendError::Full(_)) => AckStatus::QueueFull,
    }
}
