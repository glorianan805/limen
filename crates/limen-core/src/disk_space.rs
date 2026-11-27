//! Host storage policy shared by the VMM and the native session window.

use serde::{Deserialize, Serialize};

pub const DISK_SPACE_PREFIX: &str = "LIMEN_DISK_SPACE:";
/// Limen warns below this, shortly before Linux writes would pause. A
/// 20 GiB warning was shown constantly on an 8 GB Air with 12 GB free
/// (2026-11-15), so it now sits just above the pause level.
pub const DISK_SPACE_WARNING_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Linux disk writes pause while the Mac has less than this free, so the
/// Linux disk can use nearly all free space but never fills the Mac: macOS
/// still needs some room for swap and caches.
pub const DISK_SPACE_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Paused writes continue on their own once this much is free; Resume
/// retries sooner, but still never writes into the reserve.
pub const DISK_SPACE_RETRY_BYTES: u64 = DISK_SPACE_RESERVE_BYTES + 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSpaceReport {
    pub available_bytes: Option<u64>,
    pub paused: bool,
}

impl DiskSpaceReport {
    #[must_use]
    pub fn notice(self) -> Option<String> {
        if self.paused {
            return Some("Your Mac is almost out of space.\nLimen is paused so your Mac keeps room to work. Keep Limen open, free up space on your Mac, then choose Resume.".into());
        }
        self.available_bytes
            .filter(|bytes| *bytes < DISK_SPACE_WARNING_BYTES)
            .map(|bytes| format!(
                "Your Mac is almost out of space ({}.{} GB free). Free up space soon, or games will pause.",
                bytes / 1_000_000_000,
                bytes / 100_000_000 % 10
            ))
    }

    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        serde_json::from_str(line.strip_prefix(DISK_SPACE_PREFIX)?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_boundary_and_pause_priority() {
        assert!(
            DiskSpaceReport {
                available_bytes: Some(DISK_SPACE_WARNING_BYTES),
                paused: false
            }
            .notice()
            .is_none()
        );
        assert!(
            DiskSpaceReport {
                available_bytes: Some(DISK_SPACE_WARNING_BYTES - 1),
                paused: false
            }
            .notice()
            .unwrap()
            .contains("almost out of space")
        );
        assert!(
            DiskSpaceReport {
                available_bytes: Some(u64::MAX),
                paused: true
            }
            .notice()
            .unwrap()
            .contains("Resume")
        );
        assert!(
            DiskSpaceReport {
                available_bytes: None,
                paused: true
            }
            .notice()
            .is_some()
        );
        assert!(DiskSpaceReport::from_log_line("LIMEN_DISK_SPACE:garbage").is_none());
    }
}
