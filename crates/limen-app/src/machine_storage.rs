//! Machine storage policy shared by setup, recovery and native Settings.

use crate::{
    disk_store::DiskStore,
    runtime_migration::write_json,
    storage_capacity::{
        MACHINE_MARGIN_BYTES, available_bytes, human_bytes, require_available_bytes,
    },
};
use anyhow::{Context, Result, bail};
use limen_disk_lease::{DiskAccess, DiskReuseState, DiskSession, disk_reuse_state};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoragePolicy {
    keep_backup_before_updates: bool,
}

fn policy_path(disks: &DiskStore) -> PathBuf {
    disks
        .default_machine_record_path()
        .with_file_name("storage-policy.json")
}

/// # Errors
/// Rejects unreadable or malformed saved policy; a missing policy defaults off.
pub fn keeps_update_backup(disks: &DiskStore) -> Result<bool> {
    match fs::read(policy_path(disks)) {
        Ok(bytes) => {
            Ok(serde_json::from_slice::<StoragePolicy>(&bytes)?.keep_backup_before_updates)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// # Errors
/// Returns a persistence error. This changes only the next update's policy.
pub fn set_update_backup(disks: &DiskStore, enabled: bool) -> Result<()> {
    let path = policy_path(disks);
    crate::private_storage::private_dir(path.parent().context("policy has no parent")?)?;
    write_json(
        &path,
        &StoragePolicy {
            keep_backup_before_updates: enabled,
        },
    )
}

fn backup_path(disks: &DiskStore) -> PathBuf {
    disks
        .default_machine_record_path()
        .with_file_name("update-backup.ext4")
}

/// An APFS clone can pin the source's allocated blocks as the selected disk
/// changes. Sparse holes have no old blocks to retain. Compressed source files
/// conservatively use logical size because allocation can expand on rewrite.
pub(crate) fn backup_retention_bytes(source: &Path) -> Result<u64> {
    let metadata = fs::metadata(source)?;
    #[cfg(target_os = "macos")]
    if std::os::macos::fs::MetadataExt::st_flags(&metadata) & 0x20 != 0 {
        return Ok(metadata.len());
    }
    metadata
        .blocks()
        .checked_mul(512)
        .context("backup allocation overflow")
}

pub(crate) fn new_backup_budget(disks: &DiskStore, source: &Path) -> Result<u64> {
    if !keeps_update_backup(disks)? {
        return Ok(0);
    }
    match fs::symlink_metadata(backup_path(disks)) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(0),
        Ok(_) => bail!("unsafe update backup"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            backup_retention_bytes(source)
        }
        Err(error) => Err(error.into()),
    }
}

/// Caller holds the selected disk's exclusive lease, before its first write.
pub(crate) fn ensure_update_backup(
    disks: &DiskStore,
    disk: &Path,
    lease: limen_disk_lease::ChildLeaseInheritance,
) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(backup_path(disks)) {
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            bail!("unsafe update backup");
        }
        let record_path = backup_path(disks).with_extension("json");
        let record_metadata = fs::symlink_metadata(&record_path).context(
            "The update backup is incomplete. Delete it in Settings → General → Storage, then try again.",
        )?;
        if !record_metadata.is_file()
            || record_metadata.file_type().is_symlink()
            || record_metadata.len() > 16384
        {
            bail!("unsafe update backup record");
        }
        let record: serde_json::Value = serde_json::from_slice(&fs::read(record_path)?)?;
        if record["disk"].as_str() != disk.to_str() {
            bail!(
                "The update backup belongs to a different disk. Delete it in Settings → General → Storage, then try again."
            );
        }
        return Ok(());
    }
    if !keeps_update_backup(disks)? {
        return Ok(());
    }
    clone_backup(disk, &backup_path(disks), lease)?;
    write_json(
        &backup_path(disks).with_extension("json"),
        &serde_json::json!({
            "disk": disk, "machine_record": serde_json::from_slice::<serde_json::Value>(&fs::read(disks.default_machine_record_path())?)?
        }),
    )
}

pub(crate) fn clone_backup(
    source: &Path,
    destination: &Path,
    lease: limen_disk_lease::ChildLeaseInheritance,
) -> Result<()> {
    require_available_bytes(
        source,
        backup_retention_bytes(source)?
            .checked_add(MACHINE_MARGIN_BYTES)
            .context("backup size overflow")?,
        "keep a full backup",
    )?;
    if destination.try_exists()? {
        bail!("backup destination already exists");
    }
    let mut command = limen_host_tools::env::command("/bin/cp");
    command.arg("-c").arg(source).arg(destination);
    lease.configure_command(&mut command);
    let output = command.output()?;
    if !output.status.success() {
        if destination.try_exists()? {
            fs::remove_file(destination)?;
        }
        bail!(
            "Limen couldn’t make a backup: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // An APFS clone keeps the source's mode; force the backup private.
    crate::private_storage::private_file(destination)?;
    fs::File::open(destination)?.sync_all()?;
    fs::File::open(destination.parent().context("backup has no parent")?)?.sync_all()?;
    Ok(())
}

/// Whether an update backup exists to delete.
#[must_use]
pub fn has_update_backup(disks: &DiskStore) -> bool {
    fs::symlink_metadata(backup_path(disks)).is_ok_and(|m| m.is_file())
}

/// # Errors
/// Returns filesystem inspection errors. Allocated size includes shared APFS
/// blocks: macOS doesn't expose a reliable per-file exclusive-block count.
pub fn storage_summary(disks: &DiskStore) -> Result<String> {
    let disk = disks.default_disk_path();
    let size = match fs::symlink_metadata(backup_path(disks)) {
        Ok(m) if m.is_file() && !m.file_type().is_symlink() => {
            human_bytes(m.blocks().saturating_mul(512))
        }
        Ok(_) => bail!("unsafe update backup"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "None".into(),
        Err(e) => return Err(e.into()),
    };
    let usage = match fs::metadata(&disk) {
        Ok(m) => format!(
            "Limen disk: {} used of {} · ",
            human_bytes(m.blocks().saturating_mul(512)),
            human_bytes(m.len())
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    Ok(format!(
        "{usage}Mac free: {} · Backup: {size}",
        human_bytes(available_bytes(&disk)?)
    ))
}

/// # Errors
/// Returns an error if the Mac filesystem's free space cannot be inspected.
pub fn free_space_summary(path: &Path) -> Result<String> {
    Ok(format!("Mac free: {}", human_bytes(available_bytes(path)?)))
}

/// # Errors
/// Refuses deletion while a VM or update owns the disk, or an update is pending.
pub fn delete_update_backup(disks: &DiskStore) -> Result<()> {
    let _lease = DiskSession::acquire(&disks.default_disk_path(), DiskAccess::ReadOnly)?;
    if crate::runtime_migration::has_pending_update(disks) {
        bail!("Finish the update before deleting its backup.");
    }
    remove_backup(disks)
}

fn remove_backup(disks: &DiskStore) -> Result<()> {
    for path in [
        backup_path(disks),
        backup_path(disks).with_extension("json"),
    ] {
        if path.try_exists()? {
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                bail!("unsafe backup path");
            }
            crate::storage_retention::remove(&path)?;
        }
    }
    Ok(())
}

/// Create compact QCOW2 metadata. Upstream's read-only planning pass skips
/// uninitialized inode groups and unused table tails; its maximum output
/// offset sets the hard file bound and Mac space requirement before repair.
pub(crate) fn preserve_metadata(
    tool: &Path,
    disk: &Path,
    destination: &Path,
    lease: limen_disk_lease::ChildLeaseInheritance,
) -> Result<()> {
    use std::io::{BufRead, Seek};
    let mut planning = tempfile::tempfile()?;
    let scratch =
        tempfile::NamedTempFile::new_in(destination.parent().context("metadata has no parent")?)?;
    let mut command = limen_host_tools::env::parser_command(tool);
    command
        .args(["-Q", "-n"])
        .arg(disk)
        .arg(scratch.path())
        .stdout(planning.try_clone()?);
    lease.try_clone()?.configure_command(&mut command);
    let planned = command
        .output()
        .context("could not plan filesystem metadata preservation")?;
    if !planned.status.success() || metadata_errors(&planned.stderr) {
        bail!(
            "Limen couldn’t prepare a backup, so the disk wasn’t changed: {}",
            String::from_utf8_lossy(&planned.stderr)
        );
    }
    planning.rewind()?;
    let mut limit = 0_u64;
    for line in std::io::BufReader::new(planning).lines() {
        if let Some(end) = line?.strip_prefix("Limen metadata end: ") {
            limit = limit.max(end.parse()?);
        }
    }
    if limit == 0 || limit > fs::metadata(disk)?.len().saturating_mul(2) {
        bail!(
            "Limen couldn’t prepare a backup, so the disk wasn’t changed. Reinstall Limen and try again."
        );
    }
    // Round the resource limit up to bash's KiB units. Reserve the same amount
    // again for in-place metadata repairs, plus normal working space.
    let limit = limit.div_ceil(1024) * 1024;
    require_available_bytes(
        destination,
        limit
            .checked_mul(2)
            .and_then(|n| n.checked_add(MACHINE_MARGIN_BYTES))
            .context("metadata space overflow")?,
        "back up and repair the disk",
    )?;
    // A pre_exec hook would make std fork instead of posix_spawn, and macOS
    // flock state is shared with a forked child until exec, so another
    // thread's CLOEXEC disk lease briefly appears owned elsewhere. Let bash
    // (not POSIX mode: 1024-byte units) set the soft and hard limits instead.
    // The helper environment carries no BASH_ENV start-up file and no
    // POSIXLY_CORRECT, which would switch ulimit to 512-byte units.
    let mut command = limen_host_tools::env::parser_command("/bin/bash");
    command
        .arg("-c")
        .arg(format!("ulimit -f {} && exec \"$0\" \"$@\"", limit / 1024))
        .arg(tool);
    command.arg("-Q");
    command.arg(disk).arg(destination);
    lease.configure_command(&mut command);
    let output = command
        .output()
        .context("could not start bundled metadata backup tool")?;
    if !output.status.success() {
        if destination.try_exists()? {
            fs::remove_file(destination)?;
        }
        bail!(
            "Limen couldn’t back up the disk (up to {}), so it wasn’t changed: {}",
            human_bytes(limit),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    if metadata_errors(&output.stderr) {
        bail!(
            "The disk backup reported errors, so the disk wasn’t changed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let metadata = fs::symlink_metadata(destination)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() == 0
        || metadata.len() > limit
    {
        bail!("The disk backup isn’t usable, so the disk wasn’t changed.");
    }
    fs::File::open(destination)?.sync_all()?;
    fs::File::open(
        destination
            .parent()
            .context("metadata backup has no parent")?,
    )?
    .sync_all()?;
    Ok(())
}

fn metadata_errors(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr)
        .lines()
        .any(|line| !line.trim().is_empty() && !line.starts_with("e2image "))
}

/// Only call after this app has observed a successful boot and clean shutdown.
/// # Errors
/// Refuses a live, quarantined or incomplete-update disk.
pub fn after_clean_shutdown(disks: &DiskStore) -> Result<()> {
    if disk_reuse_state(&disks.default_disk_path())? != DiskReuseState::Reusable {
        bail!("disk did not shut down cleanly");
    }
    delete_update_backup(disks)
}

/// # Errors
/// Reports malformed old selection records or unavailable storage information.
pub fn legacy_summary(disks: &DiskStore) -> Result<Option<String>> {
    let files = disks.legacy_generation_files()?;
    if files.is_empty() {
        return Ok(None);
    }
    let allocated = files.iter().try_fold(0_u64, |sum, path| -> Result<u64> {
        Ok(sum.saturating_add(fs::symlink_metadata(path)?.blocks().saturating_mul(512)))
    })?;
    Ok(Some(format!(
        "Earlier versions of Limen kept a full copy of its disk with each \
         update. Limen now updates in place, so these copies are no longer \
         needed.\n\n\
         Deleting them frees up to {}. Your games and saves aren’t affected, \
         and you can do this later in Settings → General → Storage.",
        human_bytes(allocated)
    )))
}

/// Delete only validated old generations, with every disk leased until all
/// records are removed. A restart can finish cleanup after any deletion.
/// # Errors
/// Refuses live disks, pending updates and changed selection metadata.
pub fn delete_legacy_generations(disks: &DiskStore) -> Result<()> {
    let selected = disks.default_disk_path();
    let selected_lease = DiskSession::acquire(&selected, DiskAccess::ReadOnly)?;
    let metadata = fs::symlink_metadata(&selected)
        .context("Limen’s disk is missing, so old copies were kept. Repair the disk first.")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() == 0
        || selected_lease.reuse_state()? != DiskReuseState::Reusable
    {
        bail!("Repair Limen’s disk before deleting old copies.");
    }
    if crate::runtime_migration::has_pending_update(disks) {
        bail!("Finish the update before cleaning up.");
    }
    let files = disks.legacy_generation_files()?;
    let _leases = files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "ext4"))
        .map(|path| DiskSession::acquire(path, DiskAccess::ReadOnly))
        .collect::<Result<Vec<_>>>()?;
    if disks.default_disk_path() != selected || disks.legacy_generation_files()? != files {
        bail!("machine selection changed during cleanup");
    }
    // Disk first, then receipts/selection backups. Retention remains conservative
    // across interruption; machine.json always keeps pointing to the same disk.
    for path in files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "ext4"))
    {
        crate::storage_retention::remove(path)?;
    }
    for path in files
        .iter()
        .filter(|p| p.extension().is_none_or(|e| e != "ext4"))
    {
        crate::storage_retention::remove(path)?;
    }
    fs::File::open(selected.parent().context("disk has no parent")?)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_defaults_off_and_policy_survives_reopen() {
        let root = tempfile::tempdir().unwrap();
        let disks = DiskStore::new(root.path().into()).unwrap();
        assert!(!keeps_update_backup(&disks).unwrap());
        set_update_backup(&disks, true).unwrap();
        assert!(keeps_update_backup(&DiskStore::new(root.path().into()).unwrap()).unwrap());
        set_update_backup(&disks, false).unwrap();
        assert!(!keeps_update_backup(&disks).unwrap());
    }

    #[test]
    fn sparse_backup_budget_counts_allocated_blocks_instead_of_virtual_capacity() {
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk");
        fs::File::create(&disk)
            .unwrap()
            .set_len(128 * 1024 * 1024 * 1024)
            .unwrap();
        assert!(backup_retention_bytes(&disk).unwrap() < 1024 * 1024);
    }

    #[test]
    fn cleanup_keeps_selected_disk_and_releases_runtime4_retention() {
        let root = tempfile::tempdir().unwrap();
        let disks = DiskStore::new(root.path().into()).unwrap();
        let parent = disks.default_disk_path().parent().unwrap().to_owned();
        fs::create_dir_all(&parent).unwrap();
        let old = parent.join("runtime.ext4");
        let selected = parent.join("runtime-5.ext4");
        fs::write(&old, vec![1; 4096]).unwrap();
        fs::write(&selected, vec![2; 4096]).unwrap();
        fs::write(parent.join("machine.json"), b"{\"format_version\":2,\"source_runtime_version\":\"5\",\"disk_filename\":\"runtime-5.ext4\"}").unwrap();
        fs::write(
            parent.join("runtime-4.machine.json"),
            b"{\"format_version\":1,\"source_runtime_version\":\"4\"}",
        )
        .unwrap();
        fs::write(old.with_extension("migration.json"), b"old receipt").unwrap();
        let machine_record = fs::read(disks.default_machine_record_path()).unwrap();
        assert_eq!(
            disks.retained_runtime_version().unwrap().as_deref(),
            Some("4")
        );
        let held = DiskSession::acquire(&old, DiskAccess::ReadOnly).unwrap();
        assert!(delete_legacy_generations(&disks).is_err());
        assert!(old.exists());
        drop(held);
        fs::rename(&selected, selected.with_extension("temporarily-missing")).unwrap();
        assert!(delete_legacy_generations(&disks).is_err());
        assert!(old.exists());
        fs::rename(selected.with_extension("temporarily-missing"), &selected).unwrap();
        delete_legacy_generations(&disks).unwrap();
        assert!(!old.exists());
        assert!(!parent.join("runtime-4.machine.json").exists());
        assert!(!old.with_extension("migration.json").exists());
        assert_eq!(fs::read(&selected).unwrap(), vec![2; 4096]);
        assert_eq!(
            fs::read(disks.default_machine_record_path()).unwrap(),
            machine_record
        );
        assert_eq!(
            disks.retained_runtime_version().unwrap().as_deref(),
            Some("5")
        );
        delete_legacy_generations(&disks).unwrap();
    }

    #[test]
    fn backup_delete_refuses_a_live_or_pending_update_disk() {
        let root = tempfile::tempdir().unwrap();
        let disks = DiskStore::new(root.path().into()).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, vec![0; 4096]).unwrap();
        fs::write(backup_path(&disks), b"backup").unwrap();
        let mut held = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        held.activate_mutable().unwrap();
        assert!(delete_update_backup(&disks).is_err());
        assert!(backup_path(&disks).exists());
        held.finish_clean().unwrap();
        let intent = disk.with_file_name("runtime-update/intent.json");
        fs::create_dir_all(intent.parent().unwrap()).unwrap();
        fs::write(&intent, b"{}").unwrap();
        assert!(delete_update_backup(&disks).is_err());
        assert!(backup_path(&disks).exists());
        fs::remove_file(intent).unwrap();
        delete_update_backup(&disks).unwrap();
        assert!(!backup_path(&disks).exists());
    }

    #[test]
    fn metadata_tool_runs_with_planned_size_limit_and_inherited_lease() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("runtime.ext4");
        fs::write(&disk, vec![0; 4096]).unwrap();
        let tool = root.path().join("fake-e2image");
        fs::write(
            &tool,
            "#!/bin/bash\n\
             test \"$LIMEN_DISK_LEASE_FD\" = 0 && test -f /dev/fd/0 || exit 3\n\
             if [[ $2 == -n ]]; then echo 'Limen metadata end: 4096'; else ulimit -Hf > \"$3\"; fi\n",
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let destination = root.path().join("metadata.e2i");
        let lease = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        preserve_metadata(
            &tool,
            &disk,
            &destination,
            lease.prepare_child_inheritance().unwrap(),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&destination).unwrap(), "4\n");
    }

    #[test]
    fn metadata_plan_above_four_gib_uses_its_own_hard_limit() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("runtime.ext4");
        fs::File::create(&disk)
            .unwrap()
            .set_len(512 * 1024 * 1024 * 1024)
            .unwrap();
        let tool = root.path().join("fixture-e2image");
        // Test resource-limit plumbing with a sparse output, not a 5 GiB
        // allocation. Real format/content checks are covered by ext4 fixtures.
        fs::write(&tool, "#!/bin/bash\nif [[ $2 == -n ]]; then echo 'Limen metadata end: 5368709120'; else printf x | /bin/dd of=\"$3\" bs=1 seek=5368709119 count=1 2>/dev/null; fi\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let destination = root.path().join("metadata.qcow2");
        let lease = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        preserve_metadata(
            &tool,
            &disk,
            &destination,
            lease.prepare_child_inheritance().unwrap(),
        )
        .unwrap();
        let metadata = fs::metadata(destination).unwrap();
        assert_eq!(metadata.len(), 5 * 1024 * 1024 * 1024);
        assert!(metadata.blocks() * 512 < 1024 * 1024);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn opted_in_backup_keeps_old_bytes_until_confirmed_clean_stop() {
        let root = tempfile::tempdir().unwrap();
        let disks = DiskStore::new(root.path().into()).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, vec![1; 4096]).unwrap();
        fs::write(
            disks.default_machine_record_path(),
            b"{\"format_version\":1,\"source_runtime_version\":\"5\"}",
        )
        .unwrap();
        set_update_backup(&disks, true).unwrap();
        let mut lease = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        ensure_update_backup(&disks, &disk, lease.prepare_child_inheritance().unwrap()).unwrap();
        lease.activate_mutable().unwrap();
        fs::write(&disk, vec![2; 4096]).unwrap();
        ensure_update_backup(&disks, &disk, lease.prepare_child_inheritance().unwrap()).unwrap();
        assert_eq!(fs::read(backup_path(&disks)).unwrap(), vec![1; 4096]);
        assert!(after_clean_shutdown(&disks).is_err());
        lease.finish_clean().unwrap(); // Caller simulates the app's confirmed clean shutdown.
        after_clean_shutdown(&disks).unwrap();
        assert!(!backup_path(&disks).exists());
        assert!(!backup_path(&disks).with_extension("json").exists());
        assert!(keeps_update_backup(&disks).unwrap());
        assert_eq!(fs::read(disk).unwrap(), vec![2; 4096]);
    }
}
