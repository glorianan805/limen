//! Deadline policy for the native audio output queue (VM-06).
//!
//! The `AudioToolbox` bridge waits for a free native buffer before copying a
//! guest PCM period. That wait runs on the VMM coordinator, which also
//! services input, storage and shutdown, so it must be bounded: a broken
//! output callback may cost one short deadline, never a VM hang. While the
//! callback makes no progress, later writes do not wait at all; their PCM is
//! dropped and counted as consumed so the guest's period clock keeps moving
//! and its ALSA stream does not wedge. Waiting resumes as soon as the native
//! completion counter advances. This module has no macOS dependency so it
//! can be tested on any host.

use std::time::Duration;

/// Longest a single guest PCM write may wait for a native buffer. A healthy
/// 48 kHz stereo queue frees a 16 KiB buffer about every 85 ms.
pub(crate) const WRITE_DEADLINE: Duration = Duration::from_millis(250);

/// Outcome of one write, for logging transitions only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StallChange {
    /// The output stopped consuming; PCM is being dropped.
    Started,
    /// The output consumed again after a stall.
    Recovered,
}

#[derive(Debug, Default)]
pub(crate) struct OutputDeadline {
    /// Native completed-byte count observed when the last write timed out.
    stalled_at: Option<u64>,
    /// Guest PCM bytes dropped because the native queue had no free buffer.
    dropped: u64,
}

impl OutputDeadline {
    /// How long the next write may wait, given the native completion count.
    pub(crate) fn timeout(&self, native_completed: u64) -> Duration {
        if self.stalled_at == Some(native_completed) {
            Duration::ZERO
        } else {
            WRITE_DEADLINE
        }
    }

    /// Record a write of `requested` bytes of which the native queue took
    /// `accepted` before its deadline.
    pub(crate) fn finish(
        &mut self,
        native_completed: u64,
        requested: usize,
        accepted: usize,
    ) -> Option<StallChange> {
        let missing = requested.saturating_sub(accepted);
        if missing == 0 {
            return self.stalled_at.take().map(|_| StallChange::Recovered);
        }
        self.dropped = self
            .dropped
            .saturating_add(u64::try_from(missing).unwrap_or(u64::MAX));
        // A brief recovery followed by another timeout is still one stall.
        self.stalled_at
            .replace(native_completed)
            .is_none()
            .then_some(StallChange::Started)
    }

    /// Bytes the guest may treat as consumed: real completions plus drops.
    pub(crate) fn completed(&self, native_completed: u64) -> u64 {
        native_completed.saturating_add(self.dropped)
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_writes_always_get_the_full_deadline() {
        let mut deadline = OutputDeadline::default();
        for completed in [0, 16_384, 32_768] {
            assert_eq!(deadline.timeout(completed), WRITE_DEADLINE);
            assert_eq!(deadline.finish(completed, 4_096, 4_096), None);
        }
        assert_eq!(deadline.completed(32_768), 32_768);
    }

    #[test]
    fn a_dead_callback_costs_one_deadline_then_writes_stop_waiting() {
        let mut deadline = OutputDeadline::default();
        assert_eq!(deadline.timeout(100), WRITE_DEADLINE);
        assert_eq!(
            deadline.finish(100, 4_096, 1_000),
            Some(StallChange::Started)
        );
        for _ in 0..10 {
            assert_eq!(deadline.timeout(100), Duration::ZERO);
            assert_eq!(deadline.finish(100, 4_096, 0), None);
        }
        // Dropped PCM still advances the guest's completion clock.
        assert_eq!(deadline.dropped(), 3_096 + 10 * 4_096);
        assert_eq!(deadline.completed(100), 100 + 3_096 + 10 * 4_096);
    }

    #[test]
    fn progress_restores_waiting_and_reports_recovery() {
        let mut deadline = OutputDeadline::default();
        deadline.finish(0, 4_096, 0);
        assert_eq!(deadline.timeout(0), Duration::ZERO);
        assert_eq!(deadline.timeout(16_384), WRITE_DEADLINE);
        assert_eq!(
            deadline.finish(16_384, 4_096, 4_096),
            Some(StallChange::Recovered)
        );
        assert_eq!(deadline.timeout(16_384), WRITE_DEADLINE);
    }
}
