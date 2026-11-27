//! Bounded, guest-observed Steam library state for the native Home/Library UI.
//!
//! These records deliberately describe filesystem evidence only. In
//! particular, a recorded account is not treated as a live Steam sign-in and
//! no Steam credentials, account IDs, install paths, or prefix locations cross
//! the host/guest control boundary.

use serde::{Deserialize, Serialize};

/// Version 3 adds per-app readiness. Version 2 introduced immutable-image
/// staging, distinct from a client that is genuinely absent.
pub const STEAM_LIBRARY_REPORT_SCHEMA_VERSION: u32 = 3;

/// Read-only Steam inventory returned by the unprivileged guest's control
/// agent. All title identifiers are safe Limen title IDs (`steam-<appid>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamLibraryReport {
    pub schema_version: u32,
    pub client: SteamClientEvidence,
    pub titles: Vec<SteamInstalledTitle>,
    pub installed_bytes: u64,
}

impl SteamLibraryReport {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
            client: SteamClientEvidence::NotInstalled,
            titles: Vec::new(),
            installed_bytes: 0,
        }
    }
}

/// Evidence the guest can safely report about its Steam client state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SteamClientEvidence {
    NotInstalled,
    /// The verified native ARM64 client is present in the immutable image but
    /// has not yet been copied into the unprivileged desktop account. Launching
    /// the guest's Steam entry point performs that one-time initialization.
    Staged,
    Installed {
        /// Number of account records in Steam's local configuration. This is
        /// intentionally not a user identity and not a claim that the client
        /// is currently authenticated.
        recorded_account_count: u16,
    },
}

/// One installed title reported from Steam's appmanifest files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamInstalledTitle {
    pub title_id: String,
    pub display_name: String,
    pub installed_bytes: u64,
    #[serde(default)]
    pub installation_state: AppInstallationState,
}

/// Filesystem-observed readiness, independent of the selected graphics route.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppInstallationState {
    /// Default keeps older reports readable; new discovery must inspect state.
    #[default]
    Installed,
    Downloading,
    NeedsUpdate,
    Missing,
    Unknown,
    /// A launcher knows this app, but no executable has been identified yet.
    NeedsSetup,
}

impl AppInstallationState {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Installed => "Installed",
            Self::Downloading => "Downloading",
            Self::NeedsUpdate => "Needs an update",
            Self::Missing => "Missing",
            Self::Unknown => "Not ready",
            Self::NeedsSetup => "Needs setup",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_report_never_claims_a_client_or_titles() {
        assert_eq!(
            SteamLibraryReport::unavailable(),
            SteamLibraryReport {
                schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
                client: SteamClientEvidence::NotInstalled,
                titles: Vec::new(),
                installed_bytes: 0,
            }
        );
    }
}
