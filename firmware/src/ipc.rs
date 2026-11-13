//! Bounded channels between the control core and the link.
//!
//! Three static [`Channel`]s with [`CriticalSectionRawMutex`] connect the
//! control task (core 1) and the WebSocket task (core 0). On the RP2040 the
//! `critical-section` implementation provided by embassy-rp takes a hardware
//! spinlock and masks interrupts, so the channels are safe across cores. Each
//! critical section copies one small `Copy` message, so the time either core
//! can be held off is short and independent of link load.
//!
//! | Channel       | Direction     | Item              | Capacity               | Full-queue policy |
//! |---------------|---------------|-------------------|------------------------|-------------------|
//! | [`TELEMETRY`] | control -> ws | [`TelemetryItem`] | [`TELEMETRY_CAPACITY`] | drop oldest       |
//! | [`ACKS`]      | control -> ws | `Ack`             | [`ACK_CAPACITY`]       | drop oldest       |
//! | [`EVENTS`]    | ws -> control | `InjectEvent`     | [`EVENT_CAPACITY`]     | reject newest     |
//!
//! Acks travel on their own channel rather than as a telemetry variant, so
//! a burst of telemetry can never push an Ack out of a drop-oldest queue;
//! the link also serves [`ACKS`] before [`TELEMETRY`].
//!
//! Neither side ever awaits the other's progress:
//!
//! - Control publishes with [`publish_telemetry`] and [`publish_ack`], which
//!   use `try_send` and, when the queue is full, discard the oldest entry and
//!   retry. A slow or disconnected link therefore only loses old messages; it
//!   can never stall the control loop.
//! - The link submits events with `try_send` only (`submit_event`, compiled
//!   only with the `event-injection` feature). Control takes at most one
//!   event per tick with `try_receive`, because the device core's `Inputs`
//!   carries a single `Option<InjectEvent>`.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, TrySendError};
use middleware_link::protocol::{
    Ack, ControlTelemetry, InjectEvent, LinkMessage, PidTelemetry, StateMachineTelemetry,
};

/// Telemetry queue depth: 12 items, i.e. four 20 Hz samples of the three
/// telemetry messages (200 ms of history).
pub const TELEMETRY_CAPACITY: usize = 12;

/// Ack queue depth. At most one Ack is produced per control tick.
pub const ACK_CAPACITY: usize = 4;

/// Event queue depth: 40 ms of backlog at one event per 100 Hz tick.
pub const EVENT_CAPACITY: usize = 4;

/// One telemetry message from the device core's `Outputs`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TelemetryItem {
    /// Control loop telemetry.
    Control(ControlTelemetry),
    /// PID internals.
    Pid(PidTelemetry),
    /// State machine telemetry.
    StateMachine(StateMachineTelemetry),
}

impl TelemetryItem {
    /// The link message carrying this item.
    pub const fn into_link_message(self) -> LinkMessage {
        match self {
            Self::Control(t) => LinkMessage::Control(t),
            Self::Pid(t) => LinkMessage::Pid(t),
            Self::StateMachine(t) => LinkMessage::StateMachine(t),
        }
    }
}

/// Outcome of a drop-oldest publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum Published {
    /// Queued without loss.
    Queued,
    /// The queue was full; the oldest entry was discarded to make room.
    ReplacedOldest,
    /// The queue stayed full even after discarding (only possible if the
    /// consumer raced us); this entry was dropped.
    Dropped,
}

/// Control -> link telemetry queue.
pub static TELEMETRY: Channel<CriticalSectionRawMutex, TelemetryItem, TELEMETRY_CAPACITY> =
    Channel::new();

/// Control -> link Ack queue.
pub static ACKS: Channel<CriticalSectionRawMutex, Ack, ACK_CAPACITY> = Channel::new();

/// Link -> control event queue.
pub static EVENTS: Channel<CriticalSectionRawMutex, InjectEvent, EVENT_CAPACITY> = Channel::new();

/// Sends without ever blocking; when full, discards the oldest entry once
/// and retries.
fn publish_drop_oldest<T, const N: usize>(
    channel: &Channel<CriticalSectionRawMutex, T, N>,
    item: T,
) -> Published {
    match channel.try_send(item) {
        Ok(()) => Published::Queued,
        Err(TrySendError::Full(item)) => {
            // An `Err` here means the link drained it first, which also
            // makes room.
            let _ = channel.try_receive();
            match channel.try_send(item) {
                Ok(()) => Published::ReplacedOldest,
                Err(TrySendError::Full(_)) => Published::Dropped,
            }
        }
    }
}

/// Publishes a telemetry item (drop-oldest, never blocks).
pub fn publish_telemetry(item: TelemetryItem) -> Published {
    publish_drop_oldest(&TELEMETRY, item)
}

/// Publishes an Ack (drop-oldest, never blocks).
pub fn publish_ack(ack: Ack) -> Published {
    publish_drop_oldest(&ACKS, ack)
}

/// Discards everything queued for the link. Called at the start of a
/// session so a new client does not receive stale telemetry or Acks for
/// another client's requests. Bounded by the channel capacities.
pub fn discard_stale_outbound() {
    for _ in 0..TELEMETRY_CAPACITY {
        if TELEMETRY.try_receive().is_err() {
            break;
        }
    }
    for _ in 0..ACK_CAPACITY {
        if ACKS.try_receive().is_err() {
            break;
        }
    }
}

/// Offers an event to control without blocking. Returns `false` if the
/// queue is full.
///
/// Only compiled with the `event-injection` feature; without it the link
/// never touches [`EVENTS`] and answers `Ack(Disabled)` itself.
#[cfg(feature = "event-injection")]
pub fn submit_event(event: InjectEvent) -> bool {
    EVENTS.try_send(event).is_ok()
}
