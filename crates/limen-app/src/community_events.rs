//! Separate, small consent-gated events. IDs never contain host/account data.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rating {
    Perfect,
    Playable,
    Issues,
    Broken,
}
impl Rating {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Perfect => "Perfect",
            Self::Playable => "Playable",
            Self::Issues => "Issues",
            Self::Broken => "Broken",
        }
    }
    pub const ALL: [Self; 4] = [Self::Perfect, Self::Playable, Self::Issues, Self::Broken];
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatingEvent {
    pub schema_version: u32,
    pub event_id: String,
    pub rating: Rating,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SetupStep {
    SetupStarted,
    RuntimeDownloaded,
    LinuxStarted,
    SteamSignedIn,
    FirstGameLaunched,
    FirstFrameShown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SetupFailure {
    Download,
    Storage,
    Network,
    Vm,
    Steam,
    Launch,
    Renderer,
    Other,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupEvent {
    pub schema_version: u32,
    pub install_id: String,
    pub step: SetupStep,
    pub elapsed_seconds: u64,
    pub failure_kind: Option<SetupFailure>,
    pub steam_signed_in: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "event",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum CommunityEvent {
    Rating(RatingEvent),
    Setup(SetupEvent),
}
impl CommunityEvent {
    #[must_use]
    pub fn endpoint(&self) -> &'static str {
        match self {
            Self::Rating(_) => "ratings",
            Self::Setup(_) => "setup-events",
        }
    }
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Rating(r) => format!("rating-{}", r.event_id),
            Self::Setup(s) => format!("setup-{}-{:?}", s.install_id, s.step),
        }
    }
    /// # Errors
    /// Returns an error only if serializing the fixed event type fails.
    pub fn body(&self) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::Rating(r) => serde_json::to_vec(r),
            Self::Setup(s) => serde_json::to_vec(s),
        }
    }
}

/// UTC calendar month, without transmitting a date or depending on locale.
#[must_use]
pub fn month_id(seconds: u64) -> u64 {
    let z = seconds / 86400 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    year * 12 + month - 1
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_rotation_and_fixed_event_shape() {
        assert_eq!(month_id(0), 1970 * 12);
        assert_eq!(month_id(31 * 86400), 1970 * 12 + 1);
        assert_eq!(month_id(59 * 86400), 1970 * 12 + 2);
        assert!(
            serde_json::from_str::<RatingEvent>(
                r#"{"schema_version":1,"event_id":"test","rating":"perfect","extra":0}"#
            )
            .is_err()
        );
        let event = CommunityEvent::Rating(RatingEvent {
            schema_version: 1,
            event_id: "a".repeat(32),
            rating: Rating::Playable,
        });
        assert_eq!(event.endpoint(), "ratings");
        assert!(
            !String::from_utf8(event.body().unwrap())
                .unwrap()
                .contains("install_id")
        );
    }
}
