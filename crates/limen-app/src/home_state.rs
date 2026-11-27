//! Main-window lifecycle text and actions, independent of `AppKit` repainting.

use crate::disk_recovery::VmDiskState;
use limen_core::{FailureStage, VmLifecycleState};

#[derive(Debug, Default)]
pub struct HomeState {
    refused_start: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Independent enabled/visible controls, not lifecycle state.
pub struct HomeStatus {
    pub notice: Option<String>,
    pub check_disk: bool,
    pub recover: bool,
    pub open_settings: bool,
    pub force_stop: bool,
    pub can_start: bool,
}

impl HomeState {
    #[must_use]
    pub fn has_refused_start(&self) -> bool {
        self.refused_start.is_some()
    }

    pub fn refuse_start(&mut self, reason: String) {
        self.refused_start = Some(reason);
    }

    /// Only an explicit start/recovery action dismisses a refused-start reason.
    pub fn user_acted(&mut self) {
        self.refused_start = None;
    }

    #[must_use]
    #[allow(clippy::too_many_arguments)] // Explicit projection of controller/recovery state.
    #[allow(clippy::fn_params_excessive_bools)] // Independent controller/recovery observations.
    pub fn status(
        &self,
        disk: &VmDiskState,
        lifecycle: &VmLifecycleState,
        owns_process: bool,
        preparing: bool,
        recovery_active: bool,
        force_stop: bool,
        failure: &str,
    ) -> HomeStatus {
        let stopped = !owns_process && !preparing;
        let quarantined = stopped && matches!(disk, VmDiskState::Quarantined { .. });
        let settings_failed = stopped
            && matches!(
                lifecycle,
                VmLifecycleState::Failed {
                    stage: FailureStage::Settings,
                    ..
                }
            );
        let notice = if force_stop && owns_process {
            Some("Limen is taking a while to shut down. Keep waiting, or choose Force Stop.\nForce Stop can interrupt files being saved, so Limen will need to repair its disk before you play again.".into())
        } else if stopped && recovery_active {
            // Recovery holds the disk itself, so the disk reads as in use.
            Some("Repairing Limen’s disk…\nThis can take a few minutes.".into())
        } else if quarantined {
            Some(self.refused_start.as_ref().map_or_else(
                || "Limen’s disk needs repair before it can start.\nChoose Check Disk to look for problems, or Recover to repair it.".into(),
                |reason| format!("{reason}\nChoose Check Disk or Recover.")))
        } else if stopped {
            Some(self.refused_start.clone().unwrap_or_else(|| {
                match disk {
                    VmDiskState::InUse { .. } => {
                        "Limen’s disk is in use by another app. Quit that app, then choose Start."
                            .into()
                    }
                    VmDiskState::InvalidIdentity { message, .. }
                    | VmDiskState::InspectionError { message, .. } => {
                        format!("Limen can’t use its disk: {message}")
                    }
                    _ if matches!(lifecycle, VmLifecycleState::Failed { .. }) => failure.into(),
                    _ => "Limen is off.\nChoose Start to turn it on.".into(),
                }
            }))
        } else {
            None
        };
        HomeStatus {
            notice,
            check_disk: quarantined,
            recover: quarantined && !recovery_active,
            open_settings: settings_failed && !quarantined,
            force_stop: owns_process && force_stop,
            can_start: stopped
                && !recovery_active
                && matches!(
                    disk,
                    VmDiskState::Available { .. } | VmDiskState::MissingCanCreate { .. }
                ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn status(state: &HomeState, disk: &VmDiskState) -> HomeStatus {
        state.status(
            disk,
            &VmLifecycleState::Stopped,
            false,
            false,
            false,
            false,
            "",
        )
    }

    #[test]
    fn stopped_quarantine_always_offers_recovery_and_blocks_play() {
        let disk = VmDiskState::Quarantined {
            path: PathBuf::from("/test/disk"),
        };
        let mut home = HomeState::default();
        home.refuse_start("Quarantined: cannot start.".into());
        for _ in 0..3 {
            let view = status(&home, &disk);
            assert!(view.notice.unwrap().contains("Quarantined: cannot start."));
            assert!(view.check_disk && view.recover && !view.can_start);
        }
        home.user_acted();
        assert!(status(&home, &disk).check_disk);
        let failed = home.status(
            &disk,
            &VmLifecycleState::Failed {
                stage: FailureStage::Settings,
                message: "settings rejected".into(),
            },
            false,
            false,
            false,
            false,
            "settings rejected",
        );
        assert!(failed.check_disk && failed.recover && !failed.open_settings);
    }

    #[test]
    fn unrelated_refreshes_cannot_dismiss_a_start_refusal() {
        let disk = VmDiskState::Available {
            path: PathBuf::from("/test/disk"),
        };
        let mut home = HomeState::default();
        home.refuse_start("Runtime is missing its VMM.".into());
        assert!(home.has_refused_start());
        assert_eq!(
            status(&home, &disk).notice.as_deref(),
            Some("Runtime is missing its VMM.")
        );
        home.user_acted();
        assert!(!home.has_refused_start());
        assert!(
            status(&home, &disk)
                .notice
                .unwrap()
                .contains("Limen is off")
        );
    }

    #[test]
    fn live_process_cannot_recover_but_can_offer_explicit_force_stop() {
        let disk = VmDiskState::Quarantined {
            path: PathBuf::from("/test/disk"),
        };
        let view = HomeState::default().status(
            &disk,
            &VmLifecycleState::Stopping,
            true,
            false,
            false,
            true,
            "",
        );
        assert!(view.force_stop);
        assert!(!view.check_disk && !view.recover && !view.can_start);
        assert!(view.notice.unwrap().contains("interrupt files being saved"));
        let recovering = HomeState::default().status(
            &disk,
            &VmLifecycleState::Stopped,
            false,
            false,
            true,
            false,
            "",
        );
        assert!(recovering.check_disk && !recovering.recover && !recovering.can_start);
        assert!(recovering.notice.unwrap().starts_with("Repairing"));
        let held_by_recovery = HomeState::default().status(
            &VmDiskState::InUse {
                path: PathBuf::from("/test/disk"),
            },
            &VmLifecycleState::Stopped,
            false,
            false,
            true,
            false,
            "",
        );
        let notice = held_by_recovery.notice.unwrap();
        assert!(notice.starts_with("Repairing") && !notice.contains("another app"));
        assert!(!held_by_recovery.can_start);
    }
}
