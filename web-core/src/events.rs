//! Injected events and their acknowledgements.
//!
//! Every injected event gets a sequence number and an [`EventRecord`] in a
//! bounded [`EventLog`]. The device answers with an `Ack` carrying the same
//! sequence number. [`EventLog::acknowledge`] matches the newest pending
//! record with that number; an `Ack` that matches no pending record (never
//! sent, already answered, timed out or evicted) is reported as
//! [`AckMatch::Unknown`]. [`EventLog::expire`] marks records still pending
//! after [`ACK_TIMEOUT_MS`] as timed out, and [`EventLog::abandon`] marks
//! every pending record abandoned when the link drops.
//!
//! # Traceability
//! - REQ-LNK-044: each injected event is matched to its Ack by sequence
//!   number, in a bounded table

use middleware_link::protocol::AckStatus;

use crate::catalog::{EventId, MachineId};
use crate::ring::Ring;

/// Records kept in the event log.
pub const EVENT_LOG_LEN: usize = 64;

/// How long an event may wait for its Ack, in milliseconds.
pub const ACK_TIMEOUT_MS: u64 = 2000;

/// Lifecycle of one injected event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventStatus {
    /// Sent, waiting for the Ack.
    Pending,
    /// The device answered.
    Acked(AckStatus),
    /// No Ack within [`ACK_TIMEOUT_MS`].
    TimedOut,
    /// The link closed before the Ack arrived.
    Abandoned,
}

/// One injected event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventRecord {
    /// Sequence number sent in `InjectEvent` and the frame header.
    pub seq: u16,
    /// Target machine.
    pub machine: MachineId,
    /// Injected event.
    pub event: EventId,
    /// Shell clock when sent, in milliseconds.
    pub sent_ms: u64,
    /// Current status.
    pub status: EventStatus,
}

/// Result of matching an Ack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckMatch {
    /// A pending record had this sequence number and is now acknowledged.
    Matched,
    /// No pending record had this sequence number.
    Unknown,
}

/// Bounded log of injected events, oldest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventLog {
    records: Ring<EventRecord, EVENT_LOG_LEN>,
}

impl EventLog {
    /// Appends a pending record, evicting the oldest when full.
    pub fn send(self, seq: u16, machine: MachineId, event: EventId, now_ms: u64) -> Self {
        Self {
            records: self.records.push(EventRecord {
                seq,
                machine,
                event,
                sent_ms: now_ms,
                status: EventStatus::Pending,
            }),
        }
    }

    /// Applies an Ack to the newest pending record with sequence `seq`.
    pub fn acknowledge(self, seq: u16, status: AckStatus) -> (Self, AckMatch) {
        let target = self
            .records
            .iter()
            .rposition(|r| r.seq == seq && r.status == EventStatus::Pending);
        match target {
            None => (self, AckMatch::Unknown),
            Some(index) => {
                let mut i = 0usize;
                let records = self.records.map(|r| {
                    let hit = i == index;
                    i = i.saturating_add(1);
                    if hit {
                        EventRecord {
                            status: EventStatus::Acked(status),
                            ..r
                        }
                    } else {
                        r
                    }
                });
                (Self { records }, AckMatch::Matched)
            }
        }
    }

    /// Marks records pending for at least [`ACK_TIMEOUT_MS`] as timed out.
    pub fn expire(self, now_ms: u64) -> Self {
        Self {
            records: self.records.map(|r| {
                if r.status == EventStatus::Pending
                    && now_ms.saturating_sub(r.sent_ms) >= ACK_TIMEOUT_MS
                {
                    EventRecord {
                        status: EventStatus::TimedOut,
                        ..r
                    }
                } else {
                    r
                }
            }),
        }
    }

    /// Marks every pending record abandoned.
    pub fn abandon(self) -> Self {
        Self {
            records: self.records.map(|r| {
                if r.status == EventStatus::Pending {
                    EventRecord {
                        status: EventStatus::Abandoned,
                        ..r
                    }
                } else {
                    r
                }
            }),
        }
    }

    /// Records, oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &EventRecord> + ExactSizeIterator {
        self.records.iter()
    }

    /// Number of records held, at most [`EVENT_LOG_LEN`].
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Number of records still waiting for an Ack.
    pub fn pending(&self) -> usize {
        self.records
            .iter()
            .filter(|r| r.status == EventStatus::Pending)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses(log: &EventLog) -> Vec<(u16, EventStatus)> {
        log.iter().map(|r| (r.seq, r.status)).collect()
    }

    /// Verifies: REQ-LNK-044
    #[test]
    fn acks_match_by_sequence_number() {
        let log = EventLog::default()
            .send(1, MachineId(0), EventId(0), 0)
            .send(2, MachineId(0), EventId(1), 0);
        let (log, m) = log.acknowledge(2, AckStatus::RejectedByFsm);
        assert_eq!(m, AckMatch::Matched);
        let (log, m) = log.acknowledge(1, AckStatus::Accepted);
        assert_eq!(m, AckMatch::Matched);
        assert_eq!(
            statuses(&log),
            vec![
                (1, EventStatus::Acked(AckStatus::Accepted)),
                (2, EventStatus::Acked(AckStatus::RejectedByFsm)),
            ]
        );
        assert_eq!(log.pending(), 0);
    }

    /// Verifies: REQ-LNK-044
    #[test]
    fn unknown_duplicate_and_late_acks_are_unknown() {
        let log = EventLog::default().send(5, MachineId(0), EventId(0), 100);
        let (log, m) = log.acknowledge(9, AckStatus::Accepted);
        assert_eq!(m, AckMatch::Unknown);
        let (log, _) = log.acknowledge(5, AckStatus::Accepted);
        let (log, m) = log.acknowledge(5, AckStatus::Accepted);
        assert_eq!(m, AckMatch::Unknown);
        let log = log.send(6, MachineId(0), EventId(0), 100).expire(2100);
        let (log, m) = log.acknowledge(6, AckStatus::Accepted);
        assert_eq!(m, AckMatch::Unknown);
        assert_eq!(
            statuses(&log),
            vec![
                (5, EventStatus::Acked(AckStatus::Accepted)),
                (6, EventStatus::TimedOut)
            ]
        );
    }

    /// Verifies: REQ-LNK-044
    #[test]
    fn expiry_waits_for_the_full_timeout() {
        let log = EventLog::default().send(1, MachineId(0), EventId(0), 1000);
        assert_eq!(log.clone().expire(2999).pending(), 1);
        assert_eq!(
            statuses(&log.expire(3000)),
            vec![(1, EventStatus::TimedOut)]
        );
    }

    /// Verifies: REQ-LNK-044
    #[test]
    fn log_is_bounded_and_abandon_clears_pending() {
        let log = (0..200u16).fold(EventLog::default(), |log, s| {
            log.send(s, MachineId(0), EventId(0), 0)
        });
        assert_eq!(log.len(), EVENT_LOG_LEN);
        let (log, m) = log.acknowledge(0, AckStatus::Accepted);
        assert_eq!(m, AckMatch::Unknown, "evicted record cannot match");
        let log = log.abandon();
        assert_eq!(log.pending(), 0);
        assert!(log.iter().all(|r| r.status == EventStatus::Abandoned));
        assert!(!log.is_empty());
    }

    /// Settled records keep their outcome: an Ack touches only its own
    /// record, and expiry and link loss change only pending ones.
    /// Verifies: REQ-LNK-044
    #[test]
    fn settled_records_survive_expiry_and_abandon() {
        let log = EventLog::default()
            .send(1, MachineId(0), EventId(0), 0)
            .send(2, MachineId(0), EventId(1), 0)
            .send(3, MachineId(0), EventId(2), 2000);
        assert!(!log.is_empty());
        assert!(EventLog::default().is_empty());
        let (log, m) = log.acknowledge(1, AckStatus::Accepted);
        assert_eq!(m, AckMatch::Matched);
        let log = log.expire(ACK_TIMEOUT_MS);
        assert_eq!(
            statuses(&log),
            vec![
                (1, EventStatus::Acked(AckStatus::Accepted)),
                (2, EventStatus::TimedOut),
                (3, EventStatus::Pending),
            ]
        );
        assert_eq!(
            statuses(&log.abandon()),
            vec![
                (1, EventStatus::Acked(AckStatus::Accepted)),
                (2, EventStatus::TimedOut),
                (3, EventStatus::Abandoned),
            ]
        );
    }
}
