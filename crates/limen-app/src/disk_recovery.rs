//! Application-facing VM disk availability and recovery state.
//!
//! This module combines app-owned file policy with the shared lease/quarantine
//! contract. It never clears quarantine and never repairs a filesystem.

use crate::disk_store::{DefaultDiskFileState, DiskStore};
use limen_disk_lease::{DiskInspection, DiskReuseState, inspect_disk};
use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

/// State a native UI can present before attempting to start the VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmDiskState {
    Available { path: PathBuf },
    MissingCanCreate { path: PathBuf },
    Quarantined { path: PathBuf },
    InUse { path: PathBuf },
    InvalidIdentity { path: PathBuf, message: String },
    InspectionError { path: PathBuf, message: String },
}

impl VmDiskState {
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Available { path }
            | Self::MissingCanCreate { path }
            | Self::Quarantined { path }
            | Self::InUse { path }
            | Self::InvalidIdentity { path, .. }
            | Self::InspectionError { path, .. } => path,
        }
    }

    #[must_use]
    pub const fn requires_recovery(&self) -> bool {
        matches!(self, Self::Quarantined { .. })
    }
}

/// Typed launch refusal used when normal start is blocked by quarantine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskRecoveryRequired {
    path: PathBuf,
}

impl DiskRecoveryRequired {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl fmt::Display for DiskRecoveryRequired {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "Limen’s disk needs repair before it can start. Choose Check Disk or Recover.",
        )
    }
}

impl Error for DiskRecoveryRequired {}

/// Opaque handoff token for a future explicit recovery backend.
///
/// Constructing this token proves only that the controller was stopped and the
/// disk was quarantined at inspection time. It performs no filesystem work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmDiskRecoveryTarget {
    path: PathBuf,
}

impl VmDiskRecoveryTarget {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[must_use]
pub fn inspect_default_vm_disk(disks: &DiskStore) -> VmDiskState {
    let file_state = disks.inspect_default_disk();
    let (path, missing) = match file_state {
        DefaultDiskFileState::Missing(path) => (path, true),
        DefaultDiskFileState::Ready(path) => (path, false),
        DefaultDiskFileState::Invalid { path, message } => {
            return VmDiskState::InvalidIdentity { path, message };
        }
        DefaultDiskFileState::InspectionError { path, message } => {
            return VmDiskState::InspectionError { path, message };
        }
    };

    match inspect_disk(&path) {
        DiskInspection::OwnedElsewhere => VmDiskState::InUse { path },
        DiskInspection::UnsafeIdentity { message } => {
            VmDiskState::InvalidIdentity { path, message }
        }
        DiskInspection::InspectionError { message } => {
            VmDiskState::InspectionError { path, message }
        }
        DiskInspection::Available {
            reuse_state: DiskReuseState::Quarantined,
        } => VmDiskState::Quarantined { path },
        DiskInspection::Available {
            reuse_state: DiskReuseState::Reusable,
        } if missing => VmDiskState::MissingCanCreate { path },
        DiskInspection::Available {
            reuse_state: DiskReuseState::Reusable,
        } => VmDiskState::Available { path },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use limen_disk_lease::{DiskAccess, DiskSession};
    use std::fs;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    fn store() -> (tempfile::TempDir, DiskStore) {
        let directory = tempdir().unwrap();
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        (directory, store)
    }

    fn write_disk(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7_u8; 512]).unwrap();
    }

    fn wait_for_disk_state(store: &DiskStore, expected: &VmDiskState) {
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let actual = inspect_default_vm_disk(store);
            if actual == *expected {
                return;
            }
            if Instant::now() >= deadline {
                assert_eq!(&actual, expected);
            }
            // macOS flock ownership is inherited across fork. A parallel test
            // spawning a child can transiently retain a CLOEXEC lease until
            // that child reaches exec, so wait for that safe transient to
            // quiesce rather than weakening production ownership semantics.
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn missing_default_disk_is_creatable_without_creating_it() {
        let (_directory, store) = store();
        let disk = store.default_disk_path();

        assert_eq!(
            inspect_default_vm_disk(&store),
            VmDiskState::MissingCanCreate { path: disk.clone() }
        );
        assert!(!disk.exists());
    }

    #[test]
    fn quarantine_and_live_ownership_are_distinct_states() {
        let (_directory, store) = store();
        let disk = store.default_disk_path();
        write_disk(&disk);
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        session.activate_mutable().unwrap();

        assert_eq!(
            inspect_default_vm_disk(&store),
            VmDiskState::InUse { path: disk.clone() }
        );
        session.finish_uncertain();
        wait_for_disk_state(&store, &VmDiskState::Quarantined { path: disk });
    }

    #[test]
    fn hard_link_alias_is_invalid_not_owned_or_quarantined() {
        let (_directory, store) = store();
        let disk = store.default_disk_path();
        write_disk(&disk);
        fs::hard_link(&disk, disk.with_file_name("alias.ext4")).unwrap();

        assert!(matches!(
            inspect_default_vm_disk(&store),
            VmDiskState::InvalidIdentity { .. }
        ));
    }
}
