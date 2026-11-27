//! Fixed-capacity histories for guest-produced output.
//!
//! A guest can write console or control output for as long as it runs, so a
//! host consumer keeps only what it uses: the newest bytes ([`ByteTail`]),
//! whether known markers have appeared ([`MarkerScanner`]), and a bounded
//! queue with a deliberate eviction order ([`BoundedQueue`]). Each counts
//! what it discarded so callers can report truncation instead of hiding it.

use std::collections::VecDeque;

/// The newest `capacity` bytes of a stream, plus the total ever written.
#[derive(Debug, Clone)]
pub struct ByteTail {
    bytes: VecDeque<u8>,
    capacity: usize,
    total: u64,
}

impl ByteTail {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::with_capacity(capacity.min(64 * 1024)),
            capacity,
            total: 0,
        }
    }

    pub fn push(&mut self, byte: u8) {
        self.total = self.total.saturating_add(1);
        if self.capacity == 0 {
            return;
        }
        if self.bytes.len() == self.capacity {
            self.bytes.pop_front();
        }
        self.bytes.push_back(byte);
    }

    pub fn extend(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.push(*byte);
        }
    }

    /// Every byte ever pushed, retained or not.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }

    /// Bytes pushed but no longer retained.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.total - self.bytes.len() as u64
    }

    #[must_use]
    pub fn ends_with(&self, suffix: &[u8]) -> bool {
        suffix.len() <= self.bytes.len()
            && self
                .bytes
                .iter()
                .rev()
                .zip(suffix.iter().rev())
                .all(|(left, right)| left == right)
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
}

/// Incremental detection of fixed byte markers in an unbounded stream.
///
/// Memory is the longest marker, not the stream: each pushed byte is checked
/// against every marker's suffix once, and a marker that has appeared stays
/// latched.
#[derive(Debug, Clone)]
pub struct MarkerScanner {
    markers: Vec<Vec<u8>>,
    seen: Vec<bool>,
    window: ByteTail,
}

impl MarkerScanner {
    /// Empty markers never match.
    #[must_use]
    pub fn new<I, M>(markers: I) -> Self
    where
        I: IntoIterator<Item = M>,
        M: AsRef<[u8]>,
    {
        let markers: Vec<Vec<u8>> = markers
            .into_iter()
            .map(|marker| marker.as_ref().to_vec())
            .collect();
        let longest = markers.iter().map(Vec::len).max().unwrap_or(0);
        Self {
            seen: vec![false; markers.len()],
            markers,
            window: ByteTail::new(longest),
        }
    }

    /// Push one byte; returns the index of every marker it completed. Every
    /// latch is updated before returning, whatever the caller does with the
    /// result. The vector allocates only when a marker completes.
    pub fn push(&mut self, byte: u8) -> Vec<usize> {
        self.window.push(byte);
        let mut completed = Vec::new();
        for (index, (marker, seen)) in self.markers.iter().zip(&mut self.seen).enumerate() {
            if !marker.is_empty() && self.window.ends_with(marker) {
                *seen = true;
                completed.push(index);
            }
        }
        completed
    }

    /// Whether marker `index` has appeared at any point so far.
    #[must_use]
    pub fn seen(&self, index: usize) -> bool {
        self.seen.get(index).copied().unwrap_or(false)
    }

    /// Bytes scanned so far.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.window.total()
    }
}

/// How a queued item survives when the queue is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Retention {
    /// Evicted first, oldest first.
    Ordinary,
    /// Evicted only when nothing ordinary remains; then the newest such item
    /// is refused, so the first lifecycle evidence is the one kept.
    Keep,
}

/// A FIFO bounded by item count and total weight (for example bytes).
///
/// When a push would exceed either bound, the oldest [`Retention::Ordinary`]
/// items are evicted. If only [`Retention::Keep`] items remain, the incoming
/// item is refused. Every eviction or refusal is counted in
/// [`BoundedQueue::take_dropped`].
#[derive(Debug, Clone)]
pub struct BoundedQueue<T> {
    items: VecDeque<(T, Retention, usize)>,
    max_items: usize,
    max_weight: usize,
    weight: usize,
    dropped: u64,
}

impl<T> BoundedQueue<T> {
    #[must_use]
    pub fn new(max_items: usize, max_weight: usize) -> Self {
        Self {
            items: VecDeque::new(),
            max_items,
            max_weight,
            weight: 0,
            dropped: 0,
        }
    }

    fn fits(&self, weight: usize) -> bool {
        self.items.len() < self.max_items
            && self
                .weight
                .checked_add(weight)
                .is_some_and(|total| total <= self.max_weight)
    }

    /// Queue `item`. Returns false when it was refused.
    pub fn push(&mut self, item: T, retention: Retention, weight: usize) -> bool {
        if weight > self.max_weight || self.max_items == 0 {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        while !self.fits(weight) {
            let Some(oldest) = self
                .items
                .iter()
                .position(|(_, kept, _)| *kept == Retention::Ordinary)
            else {
                self.dropped = self.dropped.saturating_add(1);
                return false;
            };
            if let Some((_, _, evicted)) = self.items.remove(oldest) {
                self.weight -= evicted;
            }
            self.dropped = self.dropped.saturating_add(1);
        }
        self.weight += weight;
        self.items.push_back((item, retention, weight));
        true
    }

    /// Replace the newest queued item `matches` accepts, keeping its place;
    /// queue `item` normally when none does. A latest-state report uses this
    /// so a stream of snapshots occupies one slot. A superseded snapshot is
    /// not counted as dropped.
    pub fn replace_or_push(
        &mut self,
        item: T,
        retention: Retention,
        weight: usize,
        matches: impl Fn(&T) -> bool,
    ) -> bool {
        if let Some(slot) = self
            .items
            .iter()
            .rposition(|(queued, _, _)| matches(queued))
        {
            let old = self.items[slot].2;
            let others = self.weight - old;
            if others
                .checked_add(weight)
                .is_some_and(|total| total <= self.max_weight)
            {
                self.items[slot] = (item, retention.max(self.items[slot].1), weight);
                self.weight = others + weight;
                return true;
            }
        }
        self.push(item, retention, weight)
    }

    /// Queued items in order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter().map(|(item, _, _)| item)
    }

    /// Remove and return every queued item in order.
    pub fn drain(&mut self) -> Vec<T> {
        self.weight = 0;
        self.items.drain(..).map(|(item, _, _)| item).collect()
    }

    /// Items evicted or refused since the last call.
    pub fn take_dropped(&mut self) -> u64 {
        std::mem::take(&mut self.dropped)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_newest_bytes_and_counts_the_rest() {
        let mut tail = ByteTail::new(4);
        tail.extend(b"abcdef");
        assert_eq!(tail.to_vec(), b"cdef");
        assert_eq!((tail.total(), tail.dropped()), (6, 2));
        assert!(tail.ends_with(b"def"));
        assert!(!tail.ends_with(b"abcdef"));
        let mut empty = ByteTail::new(0);
        empty.extend(b"xyz");
        assert_eq!((empty.total(), empty.dropped()), (3, 3));
    }

    #[test]
    fn markers_split_across_writes_are_found_in_constant_memory() {
        let mut scanner = MarkerScanner::new([&b"READY"[..], b"GO", b""]);
        let mut completed = Vec::new();
        for byte in b"noise RE".iter().chain(b"ADY more G").chain(b"O") {
            completed.extend(scanner.push(*byte));
        }
        assert_eq!(completed, [0, 1]);
        assert!(scanner.seen(0) && scanner.seen(1) && !scanner.seen(2) && !scanner.seen(9));
        // A long stream keeps the window at the longest marker.
        for _ in 0..100_000 {
            assert!(scanner.push(b'x').is_empty());
        }
        assert_eq!(scanner.window.to_vec().len(), 5);
        assert!(scanner.seen(0));
        assert_eq!(scanner.total(), 19 + 100_000);
    }

    #[test]
    fn markers_completing_on_the_same_byte_all_latch() {
        let mut scanner = MarkerScanner::new([&b"AB"[..], b"B"]);
        let _ = scanner.push(b'A');
        assert_eq!(scanner.push(b'B'), [0, 1]);
        assert!(scanner.seen(0) && scanner.seen(1));
    }

    #[test]
    fn queue_evicts_ordinary_items_before_kept_lifecycle_items() {
        let mut queue = BoundedQueue::new(3, 100);
        assert!(queue.push("ready", Retention::Keep, 1));
        assert!(queue.push("a", Retention::Ordinary, 1));
        assert!(queue.push("b", Retention::Ordinary, 1));
        assert!(queue.push("c", Retention::Ordinary, 1));
        assert!(queue.push("poweroff", Retention::Keep, 1));
        assert_eq!(queue.take_dropped(), 2);
        assert_eq!(queue.drain(), ["ready", "c", "poweroff"]);
        assert!(queue.is_empty());
    }

    #[test]
    fn a_full_queue_of_kept_items_refuses_new_ones_and_counts_them() {
        let mut queue = BoundedQueue::new(2, 100);
        assert!(queue.push(1, Retention::Keep, 1));
        assert!(queue.push(2, Retention::Keep, 1));
        assert!(!queue.push(3, Retention::Keep, 1));
        assert!(!queue.push(4, Retention::Ordinary, 1));
        assert_eq!(queue.take_dropped(), 2);
        assert_eq!(queue.take_dropped(), 0);
        assert_eq!(queue.drain(), [1, 2]);
    }

    #[test]
    fn weight_bounds_bytes_and_latest_state_reports_share_one_slot() {
        let mut queue = BoundedQueue::new(100, 10);
        assert!(!queue.push("too large", Retention::Keep, 11));
        assert!(queue.push("report-1", Retention::Ordinary, 6));
        assert!(queue.push("line", Retention::Ordinary, 2));
        assert!(
            queue.replace_or_push("report-2", Retention::Ordinary, 7, |item| {
                item.starts_with("report")
            })
        );
        assert_eq!(queue.len(), 2);
        // Weight 7 + 2 + 3 > 10: the oldest ordinary item makes room.
        assert!(queue.push("tail", Retention::Ordinary, 3));
        assert_eq!(queue.drain(), ["line", "tail"]);
        // The oversized refusal and the eviction; replacement supersedes.
        assert_eq!(queue.take_dropped(), 2);
    }
}
