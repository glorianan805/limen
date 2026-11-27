#![cfg(target_os = "macos")]

use limen_app::{
    bundle_resources::BundleResources,
    disk_recovery_service::{
        DiskRecoveryOperation, DiskRecoveryService, RecoveryDestinationPolicy,
    },
    disk_store::DiskStore,
    vm_controller::VmController,
};
use limen_disk_lease::{DiskAccess, DiskReuseState, DiskSession, disk_reuse_state};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::tempdir;

fn required_path(name: &str) -> PathBuf {
    std::env::var_os(name).map_or_else(
        || panic!("{name} must name a disposable test tool"),
        PathBuf::from,
    )
}

fn format_ext4(mke2fs: &Path, disk: &Path) {
    let file = fs::File::create(disk).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);
    let formatted = Command::new(mke2fs)
        .args(["-F", "-t", "ext4"])
        .arg(disk)
        .output()
        .unwrap();
    assert!(
        formatted.status.success(),
        "mke2fs failed: {}",
        String::from_utf8_lossy(&formatted.stderr)
    );
}

fn quarantine(disk: &Path) {
    let mut session = DiskSession::acquire(disk, DiskAccess::Writable).unwrap();
    session.activate_mutable().unwrap();
    session.finish_uncertain();
    assert_eq!(disk_reuse_state(disk).unwrap(), DiskReuseState::Quarantined);
}

/// End-to-end native recovery using the actual e2fsck embedded in a disposable
/// signed Limen.app. `mke2fs` is a development-only fixture generator; the
/// recovery path itself resolves no checkout, Homebrew, PATH, or Python tool.
#[test]
#[ignore = "requires a disposable built Limen.app and staged development mke2fs"]
fn bundled_helper_recovers_real_disposable_ext4_without_python_or_homebrew() {
    let app_executable = required_path("LIMEN_TEST_BUNDLE_EXECUTABLE");
    let mke2fs = required_path("LIMEN_TEST_MKE2FS");

    let temporary = tempdir().unwrap();
    let application_support = temporary.path().join("Application Support/Limen");
    let disks = DiskStore::new(application_support).unwrap();
    let disk = disks.default_disk_path();
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    format_ext4(&mke2fs, &disk);
    quarantine(&disk);

    let controller = VmController::new();
    let target = controller.recovery_target(&disks).unwrap();
    let resources = BundleResources::from_executable(&app_executable).unwrap();
    let service = DiskRecoveryService::new(
        &resources,
        RecoveryDestinationPolicy::app_owned(temporary.path().join("recovery")).unwrap(),
    )
    .unwrap();
    let result = service
        .run(DiskRecoveryOperation::Recover, &target, |_| {})
        .unwrap();

    assert_eq!(result.pre_check_status, Some(0));
    assert!(!result.repair_ran);
    assert_eq!(result.post_check_status, Some(0));
    assert!(result.quarantine_cleared);
    assert!(!result.remains_quarantined);
    assert!(result.metadata_backup.as_ref().unwrap().is_file());
    assert!(result.recovery_copy.is_none());
    assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
}

/// A real repair-needed image proves preservation happens before the first
/// write-capable e2fsck and that final read-only verification gates quarantine
/// clearing. `debugfs` is used only to manufacture disposable test corruption.
#[test]
#[ignore = "requires a disposable built Limen.app plus staged mke2fs/debugfs"]
fn bundled_helper_preserves_repairs_and_verifies_real_ext4_corruption() {
    let app_executable = required_path("LIMEN_TEST_BUNDLE_EXECUTABLE");
    let mke2fs = required_path("LIMEN_TEST_MKE2FS");
    let debugfs = required_path("LIMEN_TEST_DEBUGFS");

    let temporary = tempdir().unwrap();
    let application_support = temporary.path().join("Application Support/Limen");
    let disks = DiskStore::new(application_support).unwrap();
    let disk = disks.default_disk_path();
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    format_ext4(&mke2fs, &disk);

    let create_entry = Command::new(&debugfs)
        .args(["-w", "-R", "write /etc/hosts broken-file"])
        .arg(&disk)
        .output()
        .unwrap();
    assert!(create_entry.status.success());
    let clear_inode = Command::new(&debugfs)
        .args(["-w", "-R", "clri broken-file"])
        .arg(&disk)
        .output()
        .unwrap();
    assert!(clear_inode.status.success());
    quarantine(&disk);

    let controller = VmController::new();
    let target = controller.recovery_target(&disks).unwrap();
    let resources = BundleResources::from_executable(&app_executable).unwrap();
    let checker = resources.validated_e2fsck().unwrap();
    let service = DiskRecoveryService::new(
        &resources,
        RecoveryDestinationPolicy::app_owned(temporary.path().join("recovery")).unwrap(),
    )
    .unwrap();
    let result = service
        .run(DiskRecoveryOperation::Recover, &target, |_| {})
        .unwrap();

    assert_eq!(result.pre_check_status, Some(4));
    assert!(result.repair_ran);
    assert_eq!(result.repair_status, Some(1));
    assert_eq!(result.post_check_status, Some(0));
    assert!(result.quarantine_cleared);
    assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);

    let preserved = result.metadata_backup.unwrap();
    assert!(fs::metadata(&preserved).unwrap().len() < fs::metadata(&disk).unwrap().len());
    assert!(result.recovery_copy.is_none());
    let repaired_check = Command::new(&checker)
        .arg("-fn")
        .arg(&disk)
        .output()
        .unwrap();
    assert_eq!(repaired_check.status.code(), Some(0));
}
