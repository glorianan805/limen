use anyhow::Result;
use std::time::{Duration, Instant};

use crate::virgl::{RendererFence, RendererFenceStatus, VirglRenderer};

/// Why a renderer fence exists determines how it may retire.
///
/// Both policies retire by polling from the coordinator. They differ in what
/// becomes legal after completion: a guest response may enter the used ring,
/// while a presentation-readiness fence permits sampling the producer texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FenceRetirementPolicy {
    DeferredGuestResponse,
    PresentationReadiness,
}

pub(super) struct FenceRetirement {
    fence: RendererFence,
    policy: FenceRetirementPolicy,
    wait_reported: bool,
    wait_ended: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FenceRetirementStatus {
    /// Producer work is incomplete. Keep the previous known-good frame and
    /// leave the new guest response pending.
    Pending,
    /// Producer work is complete. The new surface may now replace the
    /// previous known-good frame.
    Complete,
}

impl FenceRetirementStatus {
    pub(super) const fn permits_new_presentation(self) -> bool {
        matches!(self, Self::Complete)
    }
}

impl FenceRetirement {
    pub(super) const fn new(fence: RendererFence, policy: FenceRetirementPolicy) -> Self {
        Self {
            fence,
            policy,
            wait_reported: false,
            wait_ended: false,
        }
    }

    pub(super) fn poll(&self, renderer: &VirglRenderer) -> Result<FenceRetirementStatus> {
        match renderer.poll_fence(self.fence)? {
            RendererFenceStatus::Pending => Ok(FenceRetirementStatus::Pending),
            RendererFenceStatus::Complete => Ok(FenceRetirementStatus::Complete),
        }
    }

    /// Report a long wait once, without consuming or failing the fence.
    pub(super) fn take_long_wait(&mut self, now: Instant) -> bool {
        if self.wait_reported || self.fence.waiting_for(now) < Duration::from_secs(5) {
            return false;
        }
        self.wait_reported = true;
        true
    }

    pub(super) fn take_wait_end(&mut self) -> bool {
        self.wait_reported && !std::mem::replace(&mut self.wait_ended, true)
    }

    pub(super) const fn policy(&self) -> FenceRetirementPolicy {
        self.policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_wait_is_reported_once_and_never_permits_presentation() {
        let mut retirement = FenceRetirement::new(
            RendererFence::test_context(21, 0, 98),
            FenceRetirementPolicy::DeferredGuestResponse,
        );
        let now = Instant::now();
        assert!(!retirement.take_long_wait(now));
        assert!(retirement.take_long_wait(now + Duration::from_secs(6)));
        assert!(!retirement.take_long_wait(now + Duration::from_secs(1800)));
        assert!(retirement.take_wait_end());
        assert!(!retirement.take_wait_end());
        assert!(!retirement.take_long_wait(now + Duration::from_secs(3600)));
        assert!(!FenceRetirementStatus::Pending.permits_new_presentation());
    }

    #[test]
    fn retirement_policies_are_distinct_contracts() {
        assert_ne!(
            FenceRetirementPolicy::DeferredGuestResponse,
            FenceRetirementPolicy::PresentationReadiness
        );
    }

    #[test]
    fn only_completed_producer_work_can_replace_the_known_good_frame() {
        assert!(!FenceRetirementStatus::Pending.permits_new_presentation());
        assert!(FenceRetirementStatus::Complete.permits_new_presentation());
    }
}
