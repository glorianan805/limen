use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Host-only failure record; independent of the guest game's exit status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphicsSessionFailure {
    pub stage: FailureStage,
    pub message: String,
}

pub const GRAPHICS_FAILURE_PREFIX: &str = "LIMEN_GRAPHICS_SESSION_FAILED:";

/// Host stderr only, after confirmed guest poweroff and disk-lease cleanup.
pub const CLEAN_GUEST_POWEROFF_MARKER: &str = "LIMEN_GUEST_CLEAN_POWEROFF";

/// Host stderr only, printed by the VMM immediately before it first opens its
/// disk image. A VMM that exits with a cleanly ended stderr without this line
/// never opened the disk, so nothing can have written to it.
pub const DISK_OPENING_MARKER: &str = "LIMEN_VMM_DISK_OPENING";

pub const GRAPHICS_CONTEXT_FAILURE_PREFIX: &str = "LIMEN_GRAPHICS_CONTEXT_LOST:";

/// One program's renderer failed while the VM and desktop remain alive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphicsContextFailure {
    pub context: u32,
    #[serde(default)]
    pub message: String,
}

impl GraphicsContextFailure {
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let failure: Self =
            serde_json::from_str(line.strip_prefix(GRAPHICS_CONTEXT_FAILURE_PREFIX)?).ok()?;
        (failure.context != 0).then_some(failure)
    }
}

/// VMM-observed terminal guest failure, separate from renderer/game failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestSessionFailure {
    pub message: String,
}

pub const GUEST_FAILURE_PREFIX: &str = "LIMEN_GUEST_SESSION_FAILED:";

impl GuestSessionFailure {
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let failure: Self = serde_json::from_str(line.strip_prefix(GUEST_FAILURE_PREFIX)?).ok()?;
        (!failure.message.trim().is_empty()).then_some(failure)
    }
}

impl GraphicsSessionFailure {
    /// Decode a supported host failure, rejecting empty or unrelated stages.
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let failure: Self =
            serde_json::from_str(line.strip_prefix(GRAPHICS_FAILURE_PREFIX)?).ok()?;
        (matches!(
            failure.stage,
            FailureStage::Renderer | FailureStage::Display
        ) && !failure.message.trim().is_empty())
        .then_some(failure)
    }
}

/// the player-visible lifecycle of the one Limen machine owned by the app.
///
/// This deliberately contains no process handles, disk paths, or renderer
/// objects. The macOS controller owns those resources; the state machine keeps
/// its views from conflating a process launch, usable desktop, game, and
/// recoverable failure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum VmLifecycleState {
    #[default]
    Stopped,
    PreparingDisk,
    Booting,
    DesktopReady,
    GameRunning {
        title_id: String,
    },
    Stopping,
    Failed {
        stage: FailureStage,
        message: String,
    },
}

/// Which independently recoverable boundary reported a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureStage {
    /// The saved Settings cannot start a session; nothing was touched.
    Settings,
    Disk,
    Vm,
    Guest,
    Renderer,
    Display,
    Steam,
    Game,
}

/// An observation or user request that changes the app lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmLifecycleEvent {
    StartRequested,
    DiskPrepared,
    DesktopReady,
    LaunchGame {
        title_id: String,
    },
    GameExited,
    StopRequested,
    Stopped,
    Failed {
        stage: FailureStage,
        message: String,
    },
    Recover,
}

/// Data-only state machine consumed by the native app controller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmLifecycle {
    state: VmLifecycleState,
}

impl VmLifecycle {
    /// Create an initially stopped Limen machine lifecycle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the exact state that a Home, Library, or Diagnostics view should show.
    #[must_use]
    pub fn state(&self) -> &VmLifecycleState {
        &self.state
    }

    /// Apply one user request or service observation.
    ///
    /// The transition changes no VM, disk, prefix, or renderer state itself;
    /// the controller performs that work before reporting the corresponding
    /// event. This keeps disk safety and VMM ownership outside the UI model.
    ///
    /// # Errors
    ///
    /// Returns an error when the event would claim a lifecycle change that the
    /// controller has not reached, or it names an unsafe game title ID.
    pub fn apply(&mut self, event: VmLifecycleEvent) -> Result<(), LifecycleError> {
        let next = match (&self.state, event) {
            (VmLifecycleState::Stopped, VmLifecycleEvent::StartRequested) => {
                VmLifecycleState::PreparingDisk
            }
            (VmLifecycleState::PreparingDisk, VmLifecycleEvent::DiskPrepared) => {
                VmLifecycleState::Booting
            }
            (VmLifecycleState::Booting, VmLifecycleEvent::DesktopReady)
            | (VmLifecycleState::GameRunning { .. }, VmLifecycleEvent::GameExited) => {
                VmLifecycleState::DesktopReady
            }
            (VmLifecycleState::DesktopReady, VmLifecycleEvent::LaunchGame { title_id })
                if valid_title_id(&title_id) =>
            {
                VmLifecycleState::GameRunning { title_id }
            }
            (
                VmLifecycleState::PreparingDisk
                | VmLifecycleState::Booting
                | VmLifecycleState::DesktopReady
                | VmLifecycleState::GameRunning { .. },
                VmLifecycleEvent::StopRequested,
            ) => VmLifecycleState::Stopping,
            (VmLifecycleState::Stopping, VmLifecycleEvent::Stopped) => VmLifecycleState::Stopped,
            (VmLifecycleState::Failed { .. }, VmLifecycleEvent::Recover) => {
                VmLifecycleState::Stopped
            }
            (_, VmLifecycleEvent::Failed { stage, message }) if !message.trim().is_empty() => {
                VmLifecycleState::Failed { stage, message }
            }
            (_, event) => {
                return Err(LifecycleError::InvalidTransition {
                    state: self.state.clone(),
                    event,
                });
            }
        };
        self.state = next;
        Ok(())
    }
}

fn valid_title_id(title_id: &str) -> bool {
    !title_id.trim().is_empty()
        && title_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// A controller attempted to claim a lifecycle change that has not happened.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LifecycleError {
    #[error("cannot apply {event:?} while Limen is {state:?}")]
    InvalidTransition {
        state: VmLifecycleState,
        event: VmLifecycleEvent,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_failure_records_reject_invalid_ids_and_accept_old_context_only_records() {
        assert!(
            GraphicsContextFailure::from_log_line(
                "LIMEN_GRAPHICS_CONTEXT_LOST:{\"context\":24,\"message\":\"worker exited\"}"
            )
            .is_some()
        );
        assert!(
            GraphicsContextFailure::from_log_line("LIMEN_GRAPHICS_CONTEXT_LOST:{\"context\":25}")
                .is_some()
        );
        for text in [
            "{}",
            "{\"context\":0}",
            "{\"context\":-1}",
            "{\"context\":4294967296}",
        ] {
            assert!(
                GraphicsContextFailure::from_log_line(&format!(
                    "{GRAPHICS_CONTEXT_FAILURE_PREFIX}{text}"
                ))
                .is_none()
            );
        }
    }

    #[test]
    fn graphics_failure_round_trip_preserves_multiline_diagnostics() {
        let failure = GraphicsSessionFailure {
            stage: FailureStage::Renderer,
            message: "worker died\nMetal error: \"InvalidResource\"".to_owned(),
        };
        let line = format!(
            "{GRAPHICS_FAILURE_PREFIX}{}",
            serde_json::to_string(&failure).unwrap()
        );
        assert_eq!(GraphicsSessionFailure::from_log_line(&line), Some(failure));
    }

    #[test]
    fn graphics_failure_rejects_malformed_empty_and_unrelated_events() {
        for source in [
            "not-json",
            r#"{"stage":"renderer","message":" "}"#,
            r#"{"stage":"game","message":"failed"}"#,
        ] {
            assert!(
                GraphicsSessionFailure::from_log_line(&format!(
                    "{GRAPHICS_FAILURE_PREFIX}{source}"
                ))
                .is_none()
            );
        }
    }

    #[test]
    fn separates_a_live_desktop_from_a_running_game_and_clean_shutdown() {
        let mut lifecycle = VmLifecycle::new();
        lifecycle.apply(VmLifecycleEvent::StartRequested).unwrap();
        lifecycle.apply(VmLifecycleEvent::DiskPrepared).unwrap();
        lifecycle.apply(VmLifecycleEvent::DesktopReady).unwrap();
        assert_eq!(lifecycle.state(), &VmLifecycleState::DesktopReady);

        lifecycle
            .apply(VmLifecycleEvent::LaunchGame {
                title_id: "steam-480".to_owned(),
            })
            .unwrap();
        lifecycle.apply(VmLifecycleEvent::GameExited).unwrap();
        lifecycle.apply(VmLifecycleEvent::StopRequested).unwrap();
        lifecycle.apply(VmLifecycleEvent::Stopped).unwrap();
        assert_eq!(lifecycle.state(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn failures_are_visible_and_recovery_does_not_claim_a_running_vm() {
        let mut lifecycle = VmLifecycle::new();
        lifecycle.apply(VmLifecycleEvent::StartRequested).unwrap();
        lifecycle
            .apply(VmLifecycleEvent::Failed {
                stage: FailureStage::Renderer,
                message: "renderer worker exited".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            lifecycle.state(),
            VmLifecycleState::Failed {
                stage: FailureStage::Renderer,
                ..
            }
        ));
        lifecycle.apply(VmLifecycleEvent::Recover).unwrap();
        assert_eq!(lifecycle.state(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn refuses_a_game_before_desktop_readiness_or_an_unsafe_title_identifier() {
        let mut lifecycle = VmLifecycle::new();
        assert!(matches!(
            lifecycle.apply(VmLifecycleEvent::LaunchGame {
                title_id: "steam-480".to_owned(),
            }),
            Err(LifecycleError::InvalidTransition { .. })
        ));

        lifecycle.apply(VmLifecycleEvent::StartRequested).unwrap();
        lifecycle.apply(VmLifecycleEvent::DiskPrepared).unwrap();
        lifecycle.apply(VmLifecycleEvent::DesktopReady).unwrap();
        assert!(matches!(
            lifecycle.apply(VmLifecycleEvent::LaunchGame {
                title_id: "../other-prefix".to_owned(),
            }),
            Err(LifecycleError::InvalidTransition { .. })
        ));
    }
}
