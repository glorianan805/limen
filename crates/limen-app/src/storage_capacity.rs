//! Filesystem-capacity checks for first-use/runtime preparation.

use anyhow::{Context, Result, bail};
use rustix::fs::statvfs;
use std::path::Path;

pub(crate) const DOWNLOAD_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const INSTALL_MARGIN_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MACHINE_MARGIN_BYTES: u64 = 512 * 1024 * 1024;

pub(crate) fn available_bytes(path: &Path) -> Result<u64> {
    let existing = path
        .ancestors()
        .find(|candidate| candidate.exists())
        .context("capacity target has no existing filesystem ancestor")?;
    let stats = statvfs(existing)
        .with_context(|| format!("could not inspect free space at {}", existing.display()))?;
    let fragment = if stats.f_frsize == 0 {
        stats.f_bsize
    } else {
        stats.f_frsize
    };
    stats
        .f_bavail
        .checked_mul(fragment)
        .context("filesystem free-space value overflowed u64")
}

/// The largest Linux disk Settings offers for a disk at `path`: the size of
/// the Mac drive that holds it, up to `limen_core::MAX_DISK_GIB`. The disk is
/// sparse and may be bigger than the free space; the VMM pauses Linux writes
/// before the Mac fills (`limen_core::DISK_SPACE_RESERVE_BYTES`).
///
/// # Errors
/// Fails when the drive can't be inspected.
pub fn largest_disk_gib(path: &Path) -> Result<u32> {
    let existing = path
        .ancestors()
        .find(|candidate| candidate.exists())
        .context("disk path has no existing filesystem ancestor")?;
    let stats = statvfs(existing)
        .with_context(|| format!("could not inspect the drive at {}", existing.display()))?;
    let fragment = if stats.f_frsize == 0 {
        stats.f_bsize
    } else {
        stats.f_frsize
    };
    Ok(drive_limit_gib(stats.f_blocks.saturating_mul(fragment)))
}

fn drive_limit_gib(drive_bytes: u64) -> u32 {
    let gib = drive_bytes / (1024 * 1024 * 1024);
    u32::try_from(gib).map_or(limen_core::MAX_DISK_GIB, |gib| {
        gib.min(limen_core::MAX_DISK_GIB)
    })
}

pub(crate) fn require_available_bytes(path: &Path, required: u64, phase: &str) -> Result<()> {
    let available = available_bytes(path)?;
    require_capacity(available, required, phase, path)
}

fn require_capacity(available: u64, required: u64, phase: &str, _path: &Path) -> Result<()> {
    if available >= required {
        return Ok(());
    }
    bail!(
        "There isn’t enough free space on your Mac to {phase}. Limen needs about {}, but only {} is available. Free up some space and try again.",
        human_bytes(required),
        human_bytes(available),
    )
}

/// Decimal units, matching how Finder reports sizes.
#[must_use]
pub fn human_bytes(bytes: u64) -> String {
    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;
    if bytes >= GB {
        let whole = bytes / GB;
        let tenth = (bytes % GB).saturating_mul(10) / GB;
        format!("{whole}.{tenth} GB")
    } else {
        format!("{} MB", bytes.div_ceil(MB))
    }
}

/// A disk size held in GiB, shown in Finder's decimal units.
#[must_use]
pub fn disk_size_label(gib: u32) -> String {
    const TB: u64 = 1_000_000_000_000;
    const GB: u64 = 1_000_000_000;
    let bytes = u64::from(gib) * 1024 * 1024 * 1024;
    if bytes >= TB {
        let tenths = (bytes * 10 + TB / 2) / TB;
        format!("{}.{} TB", tenths / 10, tenths % 10)
    } else {
        format!("{} GB", (bytes + GB / 2) / GB)
    }
}

/// The unit a disk size is typed in. Decimal, as Finder shows sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskUnit {
    Gigabytes,
    Terabytes,
}

impl DiskUnit {
    const fn bytes(self) -> f64 {
        match self {
            Self::Gigabytes => 1e9,
            Self::Terabytes => 1e12,
        }
    }

    /// The unit a size reads best in.
    #[must_use]
    pub fn for_gib(gib: u32) -> Self {
        if u64::from(gib) * 1024 * 1024 * 1024 >= 1_000_000_000_000 {
            Self::Terabytes
        } else {
            Self::Gigabytes
        }
    }
}

/// The GiB a typed size needs, rounded up so the disk is never smaller
/// than asked. `None` for an empty, negative or absurd value.
#[must_use]
pub fn disk_gib_from(value: f64, unit: DiskUnit) -> Option<u32> {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let gib = (value * unit.bytes() / GIB - 1e-9).ceil();
    // Saturating float-to-int: out-of-range sizes are rejected below.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (gib <= f64::from(u32::MAX)).then_some(gib as u32)
}

/// A GiB size in `unit`: whole gigabytes, or terabytes to one decimal.
#[must_use]
pub fn disk_size_in(gib: u32, unit: DiskUnit) -> f64 {
    let value = f64::from(gib) * 1024.0 * 1024.0 * 1024.0 / unit.bytes();
    match unit {
        DiskUnit::Gigabytes => value.round(),
        DiskUnit::Terabytes => (value * 10.0).round() / 10.0,
    }
}

/// A memory size held in MiB, shown the way macOS labels a Mac's memory
/// (binary units named GB, as in About This Mac).
#[must_use]
pub fn memory_label(mib: impl Into<u64>) -> String {
    let mib = mib.into();
    if mib % 1024 == 0 {
        format!("{} GB", mib / 1024)
    } else {
        let tenths = mib * 10 / 1024;
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typed_disk_sizes_round_trip_and_never_come_out_smaller() {
        use super::{DiskUnit, disk_gib_from, disk_size_in, disk_size_label};
        for typed in [32.0, 100.0, 550.0, 600.0, 750.0, 999.0] {
            let gib = disk_gib_from(typed, DiskUnit::Gigabytes).unwrap();
            assert!(f64::from(gib) * 1_073_741_824.0 >= typed * 1e9);
            assert!((disk_size_in(gib, DiskUnit::Gigabytes) - typed).abs() <= 1.0);
        }
        // The 512 GiB disk reads as Finder shows it.
        assert!((disk_size_in(512, DiskUnit::Gigabytes) - 550.0).abs() < f64::EPSILON);
        assert_eq!(disk_size_label(512), "550 GB");
        let gib = disk_gib_from(1.5, DiskUnit::Terabytes).unwrap();
        assert!((disk_size_in(gib, DiskUnit::Terabytes) - 1.5).abs() < f64::EPSILON);
        assert_eq!(DiskUnit::for_gib(512), DiskUnit::Gigabytes);
        assert_eq!(DiskUnit::for_gib(1024), DiskUnit::Terabytes);
        for bad in [0.0, -5.0, f64::NAN, f64::INFINITY, 1e30] {
            assert_eq!(disk_gib_from(bad, DiskUnit::Gigabytes), None, "{bad}");
        }
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn largest_disk_is_the_drive_size_up_to_the_format_limit() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(drive_limit_gib(994 * GIB + GIB / 2), 994);
        assert_eq!(drive_limit_gib(8 * 1024 * GIB), limen_core::MAX_DISK_GIB);
        assert_eq!(drive_limit_gib(u64::MAX), limen_core::MAX_DISK_GIB);
        let directory = tempdir().unwrap();
        let limit = largest_disk_gib(&directory.path().join("missing/disk.ext4")).unwrap();
        assert!((1..=limen_core::MAX_DISK_GIB).contains(&limit));
    }

    #[test]
    fn capacity_failure_names_phase_and_amounts() {
        let error = require_capacity(
            2 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            "create the personal Limen machine",
            Path::new("/example"),
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("create the personal Limen machine"));
        assert!(message.contains("5.3 GB"));
        assert!(message.contains("2.1 GB"));
        assert!(!message.contains("/example"));
    }

    #[test]
    fn size_labels_use_honest_units() {
        assert_eq!(disk_size_label(32), "34 GB");
        assert_eq!(disk_size_label(128), "137 GB");
        assert_eq!(disk_size_label(1024), "1.1 TB");
        assert_eq!(memory_label(8192_u32), "8 GB");
        assert_eq!(memory_label(9001_u32), "8.7 GB");
    }

    #[test]
    fn capacity_success_accepts_exact_boundary() {
        require_capacity(4096, 4096, "test", Path::new("/example")).unwrap();
    }

    #[test]
    fn available_space_is_reported_for_real_and_not_yet_created_paths() {
        let directory = tempdir().unwrap();
        assert!(available_bytes(directory.path()).unwrap() > 0);
        assert!(
            available_bytes(&directory.path().join("future/cache/runtime-downloads")).unwrap() > 0
        );
    }
}
