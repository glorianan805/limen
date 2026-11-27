//! Keep the app responsive while it owns a VMM, including graceful shutdown.

#[cfg(target_os = "macos")]
use {
    objc2::{rc::Retained, runtime::ProtocolObject},
    objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, ns_string},
};

#[derive(Debug)]
pub(crate) struct SessionActivity {
    #[cfg(target_os = "macos")]
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl SessionActivity {
    pub(crate) fn begin() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            token: NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                activity_options(),
                ns_string!("Running a virtual machine session"),
            ),
        }
    }
}

#[cfg(target_os = "macos")]
fn activity_options() -> NSActivityOptions {
    // UserInitiated itself includes IdleSystemSleepDisabled. Use Apple's
    // sleep-allowing variant so the player's Mac sleep settings still apply.
    NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical
}

#[cfg(target_os = "macos")]
impl Drop for SessionActivity {
    fn drop(&mut self) {
        // SAFETY: this is the unmodified token returned by beginActivity above;
        // its owning guard ends it exactly once when the process is released.
        unsafe { NSProcessInfo::processInfo().endActivity(&self.token) };
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn session_activity_keeps_latency_without_preventing_idle_sleep() {
        let options = activity_options();
        assert!(options.contains(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep));
        assert!(options.contains(NSActivityOptions::LatencyCritical));
        assert!(!options.intersects(
            NSActivityOptions::IdleSystemSleepDisabled
                | NSActivityOptions::IdleDisplaySleepDisabled
        ));
        let activity = SessionActivity::begin();
        drop(activity);
    }
}
