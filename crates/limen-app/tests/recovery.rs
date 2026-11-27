use limen_app::{
    disk_recovery::{DiskRecoveryRequired, VmDiskState},
    disk_store::DiskStore,
    vm_controller::VmController,
};
use limen_disk_lease::{DiskAccess, DiskSession};
use std::{fs, path::Path};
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

#[test]
fn missing_disk_query_is_non_mutating_and_creatable() {
    let (_directory, store) = store();
    let disk = store.default_disk_path();
    let controller = VmController::new();

    assert_eq!(
        controller.default_disk_state(&store),
        VmDiskState::MissingCanCreate { path: disk.clone() }
    );
    assert!(!disk.exists());
}

#[test]
fn quarantine_is_typed_for_state_start_refusal_and_recovery_handoff() {
    let (_directory, store) = store();
    let disk = store.default_disk_path();
    write_disk(&disk);
    let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
    session.activate_mutable().unwrap();
    session.finish_uncertain();

    let mut controller = VmController::new();
    assert_eq!(
        controller.default_disk_state(&store),
        VmDiskState::Quarantined { path: disk.clone() }
    );

    let error = controller
        .validate_default_disk_for_start(&store)
        .unwrap_err();
    let recovery = error
        .downcast_ref::<DiskRecoveryRequired>()
        .expect("quarantine refusal must remain typed");
    assert_eq!(recovery.path(), disk);
    assert_eq!(controller.recovery_target(&store).unwrap().path(), disk);
}

#[test]
fn live_owner_takes_precedence_over_quarantine_marker() {
    let (_directory, store) = store();
    let disk = store.default_disk_path();
    write_disk(&disk);
    let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
    session.activate_mutable().unwrap();
    let controller = VmController::new();

    assert_eq!(
        controller.default_disk_state(&store),
        VmDiskState::InUse { path: disk.clone() }
    );
    assert!(controller.recovery_target(&store).is_err());

    session.finish_uncertain();
    assert_eq!(
        controller.default_disk_state(&store),
        VmDiskState::Quarantined { path: disk }
    );
}

#[test]
fn hard_link_alias_is_invalid_identity_not_a_recovery_state() {
    let (_directory, store) = store();
    let disk = store.default_disk_path();
    write_disk(&disk);
    fs::hard_link(&disk, disk.with_file_name("alias.ext4")).unwrap();
    let controller = VmController::new();

    assert!(matches!(
        controller.default_disk_state(&store),
        VmDiskState::InvalidIdentity { .. }
    ));
}
