//! Fixed-capacity ring buffer.
//!
//! [`Ring<T, N>`] keeps at most `N` items. Pushing onto a full ring drops the
//! oldest item, so memory use never grows past `N` items however long the
//! device streams telemetry. Storage is a `VecDeque` reserved once at
//! construction; the capacity is a type parameter, so a ring's bound is
//! visible in every type that holds one.
//!
//! The API is by value: [`Ring::push`] and [`Ring::map`] take the ring and
//! return the new one, matching the reducer style of [`crate::state`].
//!
//! # Traceability
//! - REQ-LNK-044: telemetry history is held in bounded ring buffers

use std::collections::VecDeque;

/// A FIFO of at most `N` items; the oldest is evicted on overflow.
#[derive(Debug, Clone, PartialEq)]
pub struct Ring<T, const N: usize> {
    items: VecDeque<T>,
}

impl<T, const N: usize> Default for Ring<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Ring<T, N> {
    /// The maximum number of items the ring holds.
    pub const CAPACITY: usize = N;

    /// An empty ring.
    pub fn new() -> Self {
        Self {
            items: VecDeque::with_capacity(N),
        }
    }

    /// Appends `item`, evicting the oldest item first when the ring is full.
    /// A ring with `N == 0` stays empty.
    pub fn push(mut self, item: T) -> Self {
        if N == 0 {
            return self;
        }
        if self.items.len() >= N {
            self.items.pop_front();
        }
        self.items.push_back(item);
        self
    }

    /// Applies `f` to every item, keeping order and length.
    pub fn map(self, f: impl FnMut(T) -> T) -> Self {
        Self {
            items: self.items.into_iter().map(f).collect(),
        }
    }

    /// Number of items held, never more than `N`.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the ring holds no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Items from oldest to newest.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.items.iter()
    }

    /// The newest item.
    pub fn latest(&self) -> Option<&T> {
        self.items.back()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-LNK-044
    #[test]
    fn push_beyond_capacity_keeps_the_newest_n() {
        let ring = (0..1000u32).fold(Ring::<u32, 8>::new(), Ring::push);
        assert_eq!(ring.len(), 8);
        assert_eq!(
            ring.iter().copied().collect::<Vec<_>>(),
            (992..1000).collect::<Vec<_>>()
        );
        assert_eq!(ring.latest(), Some(&999));
    }

    /// Verifies: REQ-LNK-044
    #[test]
    fn zero_capacity_ring_stays_empty() {
        let ring = Ring::<u8, 0>::new().push(1).push(2);
        assert!(ring.is_empty());
        assert_eq!(ring.latest(), None);
    }

    #[test]
    fn map_keeps_order_and_length() {
        let ring = Ring::<u8, 4>::new().push(1).push(2).push(3).map(|x| x * 10);
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), vec![10, 20, 30]);
        assert_eq!(Ring::<u8, 4>::CAPACITY, 4);
    }
}
