//! Safe ownership of the app's one mutable default guest disk.
//!
//! Owns disk locations and selection/legacy records. Lifecycle mutations use
//! the shared disk lease; `runtime_migration` owns in-place runtime-file writes.

use crate::{
    archive_tool::tar_command, setup_control::SetupControl,
    storage_capacity::require_available_bytes,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const MACHINE_RECORD_FORMAT_VERSION: u32 = 1;
/// Free space left after the seed is unpacked. The VM pauses Linux writes
/// near `DISK_SPACE_RESERVE_BYTES` and resumes above this level, so a new
/// machine can start and run instead of pausing on its first boot.
const SETUP_HEADROOM_BYTES: u64 = limen_core::DISK_SPACE_RETRY_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineRecord {
    format_version: u32,
    source_runtime_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk_filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seed_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_package_sha256: Option<String>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RuntimeReference {
    pub version: String,
    pub seed: Option<String>,
    pub package: Option<String>,
}

/// Result of preparing the one app-owned default machine disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedDisk {
    Created(PathBuf),
    Existing(PathBuf),
}

/// Non-mutating state of the app-owned default disk file itself.
///
/// Lease ownership and quarantine are intentionally not represented here;
/// those belong to the shared disk-session contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultDiskFileState {
    Missing(PathBuf),
    Ready(PathBuf),
    Invalid { path: PathBuf, message: String },
    InspectionError { path: PathBuf, message: String },
}

/// Mutable-disk location owned by the native app controller.
#[derive(Debug, Clone)]
pub struct DiskStore {
    root: PathBuf,
}

impl DiskStore {
    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.root
    }
    /// Persistent diagnostics owned by this app's data root.
    #[must_use]
    pub fn session_logs_root(&self) -> PathBuf {
        self.root.join("Logs")
    }
    /// Create a store below an absolute Application Support root.
    ///
    /// # Errors
    ///
    /// Returns an error for a relative root, which would risk placing mutable
    /// state beside a bundle or in an arbitrary working directory.
    pub fn new(root: PathBuf) -> Result<Self> {
        if !root.is_absolute() {
            bail!(
                "Application Support root must be absolute: {}",
                root.display()
            );
        }
        Ok(Self { root })
    }

    #[must_use]
    pub fn default_disk_path(&self) -> PathBuf {
        let parent = self.root.join("machines/default");
        let record_path = parent.join("machine.json");
        let selected = fs::symlink_metadata(&record_path)
            .ok()
            .filter(|metadata| {
                metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() <= 4096
            })
            .and_then(|_| fs::read(&record_path).ok())
            .and_then(|bytes| serde_json::from_slice::<MachineRecord>(&bytes).ok())
            .filter(valid_selection)
            .and_then(|record| record.disk_filename);
        parent.join(selected.as_deref().unwrap_or("runtime.ext4"))
    }

    #[must_use]
    pub fn default_machine_record_path(&self) -> PathBuf {
        self.root.join("machines/default/machine.json")
    }

    /// Return the runtime generation recorded for the default personal machine.
    ///
    /// A disk without a record is deliberately an error rather than an
    /// unreferenced machine: runtime retention must never delete the only
    /// generation that might still be needed to inspect or migrate that disk.
    ///
    /// # Errors
    /// Returns an error for malformed records or an existing disk with unknown
    /// provenance.
    pub fn recorded_runtime_version(&self) -> Result<Option<String>> {
        let path = self.default_machine_record_path();
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if matches!(self.inspect_default_disk(), DefaultDiskFileState::Ready(_)) {
                    bail!(
                        "existing Limen machine has no runtime-generation record at {}; explicit migration is required",
                        path.display()
                    );
                }
                return Ok(None);
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not inspect machine record {}", path.display())
                });
            }
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    || !metadata.is_file()
                    || metadata.len() > 4096 =>
            {
                bail!("Limen machine record is invalid: {}", path.display());
            }
            Ok(_) => {}
        }
        let record: MachineRecord = serde_json::from_slice(
            &fs::read(&path)
                .with_context(|| format!("could not read machine record {}", path.display()))?,
        )
        .with_context(|| format!("invalid machine record {}", path.display()))?;
        if !valid_selection(&record) {
            bail!(
                "unsupported Limen machine record format {}",
                record.format_version
            );
        }
        validate_runtime_version(&record.source_runtime_version)?;
        Ok(Some(record.source_runtime_version))
    }

    /// Inspect the default disk path without creating, replacing, or opening it.
    #[must_use]
    pub fn inspect_default_disk(&self) -> DefaultDiskFileState {
        inspect_disk_file(&self.default_disk_path())
    }

    /// Clone the immutable seed once, or leave a prior user disk untouched.
    ///
    /// The fast path requests an APFS copy-on-write clone through macOS `cp`.
    /// If cloning is unavailable, it falls back to a regular private copy; in
    /// either case `persist_noclobber` prevents a concurrent first launch from
    /// replacing an existing disk.
    ///
    /// # Errors
    ///
    /// Returns an error without altering an existing destination disk when the
    /// seed is invalid, the destination is not a regular file, or cloning/copy
    /// cannot complete.
    pub fn prepare_default_disk(&self, seed: &Path) -> Result<PreparedDisk> {
        validate_disk(seed, "immutable guest seed")?;
        self.secure_storage()?;
        let destination = self.default_disk_path();
        if let Some(existing) = existing_disk(&destination)? {
            return Ok(PreparedDisk::Existing(existing));
        }
        let parent = destination
            .parent()
            .context("the app-owned default disk path has no parent")?;
        let temporary = NamedTempFile::new_in(parent).with_context(|| {
            format!(
                "could not allocate a temporary disk in {}",
                parent.display()
            )
        })?;
        clone_or_copy(seed, temporary.path())?;
        validate_disk(temporary.path(), "prepared guest disk")?;
        match temporary.persist_noclobber(&destination) {
            Ok(_) => Ok(PreparedDisk::Created(destination)),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = existing_disk(&destination)?.context(
                    "another launch created an invalid default disk while this clone was prepared",
                )?;
                Ok(PreparedDisk::Existing(existing))
            }
            Err(error) => Err(error.error).with_context(|| {
                format!(
                    "could not atomically install prepared guest disk at {}",
                    destination.display()
                )
            }),
        }
    }

    /// Materialize the app's signed sparse seed archive once, or preserve an
    /// existing personal disk unchanged.
    ///
    /// The versioned runtime stores the immutable ext4 seed as a canonical
    /// tar archive outside `Limen.app`. BSD tar restores zero blocks as holes
    /// inside a temporary directory on the same filesystem; an atomic hard-link
    /// install then preserves the original no-clobber first-launch contract.
    ///
    /// # Errors
    ///
    /// Returns an error without changing an existing disk when the archive is
    /// unsafe, extraction fails, the member is not a regular sector-aligned
    /// image, or the final same-filesystem install fails.
    pub fn prepare_default_disk_from_archive(
        &self,
        archive: &Path,
        runtime_version: &str,
    ) -> Result<PreparedDisk> {
        self.prepare_default_disk_with_control(archive, runtime_version, &SetupControl::default())
    }

    /// Create the machine with worker-owned, cancellable extraction.
    ///
    /// # Errors
    /// Cancellation or preparation failure leaves the personal disk untouched.
    #[allow(clippy::too_many_lines)] // Keep first-use publication and its lease/child lifetime in one transaction.
    pub fn prepare_default_disk_with_control(
        &self,
        archive: &Path,
        runtime_version: &str,
        control: &SetupControl,
    ) -> Result<PreparedDisk> {
        control.check_cancelled()?;
        validate_archive(archive)?;
        validate_runtime_version(runtime_version)?;
        self.secure_storage()?;
        let destination = self.default_disk_path();
        if let Some(existing) = existing_disk(&destination)? {
            if runtime_version == "5" && self.recorded_runtime_version()?.as_deref() == Some("4") {
                let resources = crate::bundle_resources::BundleResources::from_executable(&std::env::current_exe()?)
                    .context("Runtime 4 -> 5 requires the native bundle migration tools; explicit migration is required")?;
                return crate::runtime_migration::migrate_4_to_5(
                    self,
                    archive,
                    &crate::runtime_migration::MigrationTools {
                        debugfs: resources.debugfs(),
                        e2fsck: resources.e2fsck(),
                    },
                    control,
                );
            }
            self.verify_machine_runtime(runtime_version)?;
            return Ok(PreparedDisk::Existing(existing));
        }
        // A record can remain if first-use publication was interrupted before
        // the disk was linked. Reuse only that exact runtime generation.
        let lease = limen_disk_lease::DiskSession::acquire(
            &destination,
            limen_disk_lease::DiskAccess::ReadOnly,
        )?;
        // Migration's seed extraction already inherits the outer machine's
        // lease; that also prevents cleanup while an orphan extractor runs.
        let _child_lease = if control.has_disk_lease() {
            None
        } else {
            Some(control.bind_disk_lease(lease.prepare_child_inheritance()?)?)
        };
        self.verify_interrupted_creation(runtime_version, archive, control)?;
        let parent = destination
            .parent()
            .context("the app-owned default disk path has no parent")?;
        let machine_size = guest_seed_logical_size(archive, control)?;
        // The seed is a mostly empty 32 GiB image that unpacks with holes, so
        // reserve what its filesystem holds, not its logical size.
        let estimate = guest_seed_space_estimate(archive, machine_size, parent, control)?;
        let required = estimate
            .checked_add(SETUP_HEADROOM_BYTES)
            .context("personal machine size exceeded the supported range")?;
        require_available_bytes(parent, required, "set up Limen")?;
        let temporary = tempfile::Builder::new()
            .prefix(".seed-")
            .tempdir_in(parent)
            .with_context(|| {
                format!(
                    "could not allocate a temporary guest-seed directory in {}",
                    parent.display()
                )
            })?;
        fs::write(temporary.path().join(".limen-seed-staging"), b"1\n")?;
        control.phase("Unpacking files", machine_size, true);
        let extracted = temporary.path().join("runtime-root.ext4");
        // The published hard link shares this inode, so the personal disk is
        // 0600 from the start.
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&extracted)
                .context("could not create the personal environment")?
        };
        let mut extractor = tar_command()?;
        extractor.arg("-xOf").arg(archive).arg("runtime-root.ext4");
        control.stream_stdout(&mut extractor, |stream| {
            write_sparse_seed(stream, &file, machine_size, parent, estimate, control)
        })?;
        validate_disk(&extracted, "extracted guest seed")?;
        crate::private_storage::private_file(&extracted)?;
        file.sync_all()
            .context("could not sync the prepared personal environment")?;
        drop(file);
        control.check_cancelled()?;
        // Publish the synced generation record first, so an interrupted
        // transaction cannot leave a bootable disk with unknown provenance.
        // A record without a disk is safely resumable by this method.
        let seed_sha256 = if runtime_version == "5" {
            Some(crate::runtime_migration::digest(archive, control)?)
        } else {
            None
        };
        self.install_machine_record(runtime_version, seed_sha256)?;
        match fs::hard_link(&extracted, &destination) {
            Ok(()) => {
                fs::File::open(parent)?
                    .sync_all()
                    .context("could not sync the published personal environment")?;
                Ok(PreparedDisk::Created(destination))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = existing_disk(&destination)?.context(
                    "another launch created an invalid default disk while this seed was extracted",
                )?;
                self.verify_machine_runtime(runtime_version)?;
                Ok(PreparedDisk::Existing(existing))
            }
            Err(error) => Err(error).with_context(|| {
                format!(
                    "could not atomically install extracted guest disk at {}",
                    destination.display()
                )
            }),
        }
    }

    /// Make the data root and machine folder private, and repair the modes
    /// of personal files left by older builds without touching their bytes.
    ///
    /// The data root may be a chosen location; it must belong to this account
    /// and must not carry an ACL that grants other accounts access.
    ///
    /// # Errors
    /// Refuses an unsafe root or machine folder. A single entry that can't be
    /// repaired is reported but does not block the player's machine.
    pub fn secure_storage(&self) -> Result<()> {
        crate::private_storage::validate_private_root(&self.root)?;
        let machine = self
            .default_machine_record_path()
            .parent()
            .context("the app-owned machine record has no parent")?
            .to_owned();
        crate::private_storage::private_dir(&machine)?;
        // Disks, records, backups and share roots sit directly in the machine
        // folder; the update journal is one level below. Guest-owned content
        // inside the shares keeps its modes and is protected by these folders.
        let mut pending = vec![machine];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory)? {
                let path = entry?.path();
                let metadata = fs::symlink_metadata(&path)?;
                let result = if metadata.is_dir() {
                    if path
                        .file_name()
                        .is_some_and(|name| name == "runtime-update")
                    {
                        pending.push(path.clone());
                    }
                    crate::private_storage::private_dir(&path)
                } else if metadata.is_file() {
                    crate::private_storage::private_file(&path)
                } else {
                    Ok(())
                };
                if let Err(error) = result {
                    eprintln!("Limen could not make {} private: {error:#}", path.display());
                }
            }
        }
        Ok(())
    }

    fn verify_interrupted_creation(
        &self,
        version: &str,
        archive: &Path,
        control: &SetupControl,
    ) -> Result<()> {
        if self.default_machine_record_path().try_exists()? {
            self.verify_machine_runtime(version)?;
            if let Some(seed) = self.recorded_seed_sha256()?
                && crate::runtime_migration::digest(archive, control)? != seed
            {
                bail!("interrupted machine creation belongs to a different seed");
            }
        }
        Ok(())
    }

    fn install_machine_record(
        &self,
        runtime_version: &str,
        seed_sha256: Option<String>,
    ) -> Result<()> {
        let destination = self.default_machine_record_path();
        let parent = destination
            .parent()
            .context("the app-owned machine record has no parent")?;
        let mut temporary = NamedTempFile::new_in(parent).with_context(|| {
            format!("could not allocate machine record in {}", parent.display())
        })?;
        serde_json::to_writer_pretty(
            temporary.as_file_mut(),
            &MachineRecord {
                format_version: MACHINE_RECORD_FORMAT_VERSION,
                source_runtime_version: runtime_version.to_owned(),
                disk_filename: None,
                seed_sha256,
                runtime_package_sha256: None,
            },
        )
        .context("could not serialize Limen machine record")?;
        temporary
            .write_all(b"\n")
            .context("could not finish Limen machine record")?;
        temporary
            .as_file_mut()
            .sync_all()
            .context("could not sync Limen machine record")?;
        match temporary.persist_noclobber(&destination) {
            Ok(_) => fs::File::open(parent)?
                .sync_all()
                .context("could not sync the published machine record"),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.verify_machine_runtime(runtime_version)
            }
            Err(error) => Err(error.error).with_context(|| {
                format!("could not publish machine record {}", destination.display())
            }),
        }
    }

    /// Seed identity recorded only after a complete, checked refresh.
    ///
    /// # Errors
    /// Rejects an unreadable or invalid machine record.
    pub fn recorded_seed_sha256(&self) -> Result<Option<String>> {
        self.recorded_runtime_version()?;
        let record: MachineRecord =
            serde_json::from_slice(&fs::read(self.default_machine_record_path())?)?;
        Ok(record.seed_sha256)
    }

    pub(crate) fn record_in_place_runtime5(&self, original: &Path, seed: &str) -> Result<()> {
        if self.default_disk_path() != original {
            bail!("machine generation changed while refresh was prepared");
        }
        let record = self.default_machine_record_path();
        let next = MachineRecord {
            format_version: 4,
            source_runtime_version: "5".into(),
            disk_filename: Some(
                original
                    .file_name()
                    .context("disk has no filename")?
                    .to_str()
                    .context("disk filename isn't UTF-8")?
                    .into(),
            ),
            seed_sha256: Some(seed.into()),
            runtime_package_sha256: None,
        };
        if !valid_selection(&next) {
            bail!("invalid refreshed machine selection");
        }
        crate::runtime_migration::write_json(&record, &next)?;
        // These sidecars describe an immutable generation that has just been
        // updated in place. They can no longer select a valid rollback state.
        let mut obsolete = vec![
            original.with_extension("machine.json"),
            original.with_extension("migration.json"),
        ];
        if original
            .file_name()
            .is_some_and(|name| name == "runtime.ext4")
        {
            obsolete.push(original.with_file_name("runtime-4.machine.json"));
        }
        for path in obsolete {
            if path.try_exists()? {
                let metadata = fs::symlink_metadata(&path)?;
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    bail!("unsafe obsolete generation record");
                }
                crate::storage_retention::remove(&path)?;
            }
        }
        fs::File::open(record.parent().context("machine record has no parent")?)?.sync_all()?;
        Ok(())
    }

    /// Keep the rollback runtime installed while its original disk is retained.
    ///
    /// # Errors
    /// Returns an error if the retained record cannot be inspected or the
    /// currently selected machine has invalid generation metadata.
    pub fn retained_runtime_version(&self) -> Result<Option<String>> {
        if self
            .root
            .join("machines/default/runtime-4.machine.json")
            .try_exists()?
        {
            Ok(Some("4".into()))
        } else {
            self.recorded_runtime_version()
        }
    }

    /// Files belonging to historical copy-based generations. The selected disk
    /// is never a candidate. Only validated app-written selection records may
    /// name a disk; unknown files and directories are left alone.
    /// # Errors
    /// Rejects unsafe records or disk paths instead of following symlinks.
    pub fn legacy_generation_files(&self) -> Result<Vec<PathBuf>> {
        let selected = self.default_disk_path();
        let parent = selected.parent().context("disk has no parent")?;
        if !parent.try_exists()? {
            return Ok(Vec::new());
        }
        self.recorded_runtime_version()?;
        let mut files = Vec::new();
        for item in fs::read_dir(parent)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name != "runtime.machine.json"
                && (!name.starts_with("runtime-") || !name.ends_with(".machine.json"))
            {
                continue;
            }
            let path = item.path();
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 4096 {
                bail!("unsafe old generation record: {}", path.display());
            }
            let record: MachineRecord = serde_json::from_slice(&fs::read(&path)?)?;
            if !valid_selection(&record) {
                bail!("invalid old generation record");
            }
            validate_runtime_version(&record.source_runtime_version)?;
            let disk = parent.join(record.disk_filename.as_deref().unwrap_or("runtime.ext4"));
            if disk == selected {
                files.push(path);
                let receipt = disk.with_extension("migration.json");
                if receipt.try_exists()? {
                    let metadata = fs::symlink_metadata(&receipt)?;
                    if !metadata.is_file() || metadata.file_type().is_symlink() {
                        bail!("unsafe selected generation receipt");
                    }
                    files.push(receipt);
                }
                continue;
            }
            for candidate in [
                disk.clone(),
                disk.with_extension("migration.json"),
                limen_disk_lease::dirty_marker_path(&disk),
                path,
            ] {
                match fs::symlink_metadata(&candidate) {
                    Ok(m) if m.is_file() && !m.file_type().is_symlink() => files.push(candidate),
                    Ok(_) => bail!("unsafe old generation path"),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Runtime packages referenced by the selected disk, retained old disks and an
    /// optional update backup. A legacy Runtime-5 record without a seed keeps
    /// all Runtime-5 packages until that disk's record is removed.
    pub(crate) fn runtime_references(&self) -> Result<Vec<RuntimeReference>> {
        self.recorded_runtime_version()?;
        let mut records = Vec::new();
        let mut referenced_disks = std::collections::BTreeSet::new();
        let parent = self
            .default_machine_record_path()
            .parent()
            .context("machine has no parent")?
            .to_owned();
        if !parent.try_exists()? {
            return Ok(records);
        }
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name != "machine.json"
                && name != "runtime.machine.json"
                && !(name.starts_with("runtime-") && name.ends_with(".machine.json"))
                && name != "update-backup.json"
            {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 16384 {
                bail!("unsafe runtime reference");
            }
            let bytes = fs::read(path)?;
            let record: MachineRecord = if name == "update-backup.json" {
                let json: serde_json::Value = serde_json::from_slice(&bytes)?;
                serde_json::from_value(json["machine_record"].clone())?
            } else {
                serde_json::from_slice(&bytes)?
            };
            if !valid_selection(&record)
                || validate_runtime_version(&record.source_runtime_version).is_err()
            {
                bail!("invalid runtime reference");
            }
            let referenced_disk = if name == "update-backup.json" {
                parent.join("update-backup.ext4")
            } else {
                parent.join(record.disk_filename.as_deref().unwrap_or("runtime.ext4"))
            };
            crate::storage_retention::real_path(&referenced_disk)?;
            match fs::symlink_metadata(&referenced_disk) {
                Ok(m) if m.is_file() && m.len() > 0 => {}
                Ok(_) => bail!("unsafe referenced disk"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && name != "machine.json" => {
                    continue;
                }
                // A first-use record is published before the selected disk.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            referenced_disks.insert(referenced_disk.clone());
            // A historical sidecar of the selected disk stops describing a
            // rollback as soon as that disk is refreshed in place.
            if name != "machine.json"
                && name != "update-backup.json"
                && referenced_disk == self.default_disk_path()
            {
                continue;
            }
            records.push(RuntimeReference {
                version: record.source_runtime_version,
                seed: record.seed_sha256,
                package: record.runtime_package_sha256,
            });
        }
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            if entry.path().extension().is_some_and(|e| e == "ext4")
                && !referenced_disks.contains(&entry.path())
            {
                bail!(
                    "disk without a selection record; preserve runtime packages until its provenance is known: {}",
                    entry.path().display()
                );
            }
        }
        records.sort();
        records.dedup();
        Ok(records)
    }

    /// Caller holds the exclusive selected-disk lease. Bind the boot package
    /// only when its seed already matches the fully committed disk selection.
    /// A seed hash alone can't distinguish kernel/initrd-only package updates.
    pub(crate) fn bind_runtime_package(
        &self,
        requirement: &crate::runtime_store::RuntimeRequirement,
        seed: &str,
    ) -> Result<()> {
        if self.recorded_runtime_version()?.as_deref() != Some(&requirement.runtime_version) {
            return Ok(());
        }
        let path = self.default_machine_record_path();
        let mut record: MachineRecord = serde_json::from_slice(&fs::read(&path)?)?;
        if record.seed_sha256.as_deref() == Some(seed)
            && record.runtime_package_sha256.as_deref() != Some(&requirement.package_sha256)
        {
            record.runtime_package_sha256 = Some(requirement.package_sha256.clone());
            crate::runtime_migration::write_json(&path, &record)?;
        }
        Ok(())
    }

    fn verify_machine_runtime(&self, runtime_version: &str) -> Result<()> {
        let recorded = self.recorded_runtime_version()?.with_context(|| {
            format!(
                "existing Limen machine has no runtime-generation record at {}; explicit migration is required",
                self.default_machine_record_path().display()
            )
        })?;
        if recorded != runtime_version {
            bail!(
                "personal environment was created with Limen Runtime {recorded}; Runtime {runtime_version} requires an explicit migration"
            );
        }
        Ok(())
    }
}

/// Unpack the seed stream into a new, unpublished `file`, writing only the
/// 4 KiB blocks that hold data. APFS zero-fills a short hole in front of a
/// write, so the gap back to the previous data is punched after each write;
/// the file never holds much more than its data. Free space is rechecked as
/// it grows. Never run this on an existing personal disk.
fn write_sparse_seed(
    mut input: impl std::io::Read,
    file: &fs::File,
    logical: u64,
    parent: &Path,
    estimate: u64,
    control: &SetupControl,
) -> Result<()> {
    use std::os::unix::fs::FileExt;
    const BLOCK: usize = 4096;
    const RECHECK_BYTES: u64 = 256 * 1024 * 1024;
    // Writes past the end of file can allocate the gap before them too.
    file.set_len(logical)
        .context("could not size the personal environment")?;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut position = 0_u64;
    let mut data_end = 0_u64;
    let mut written = 0_u64;
    let mut next_check = RECHECK_BYTES;
    loop {
        control.check_cancelled()?;
        let filled = fill_buffer(&mut input, &mut buffer)?;
        if filled == 0 {
            break;
        }
        let chunk = &buffer[..filled];
        let end = position
            .checked_add(filled as u64)
            .filter(|end| *end <= logical)
            .context("guest seed was larger than its archive listing")?;
        let is_data = |at: usize| {
            chunk[at..(at + BLOCK).min(filled)]
                .iter()
                .any(|&byte| byte != 0)
        };
        let mut start = 0;
        while start < filled {
            let data = is_data(start);
            let mut stop = (start + BLOCK).min(filled);
            while stop < filled && is_data(stop) == data {
                stop = (stop + BLOCK).min(filled);
            }
            if data {
                let offset = position + start as u64;
                file.write_all_at(&chunk[start..stop], offset)
                    .context("could not write the personal environment")?;
                if offset > data_end {
                    punch_seed_hole(file, data_end, offset - data_end)?;
                }
                data_end = position + stop as u64;
                written += (stop - start) as u64;
            }
            start = stop;
        }
        position = end;
        control.advance(position);
        if written >= next_check {
            // The estimate bounds a sealed seed's data. This stops a seed or
            // drive that behaves otherwise before it fills the Mac.
            require_available_bytes(
                parent,
                estimate
                    .saturating_sub(written)
                    .saturating_add(SETUP_HEADROOM_BYTES),
                "set up Limen",
            )?;
            next_check = written.saturating_add(RECHECK_BYTES);
        }
    }
    if position != logical {
        bail!("guest seed ended before its archive listing size");
    }
    Ok(())
}

fn fill_buffer(input: &mut impl std::io::Read, buffer: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("could not read the guest seed"),
        }
    }
    Ok(filled)
}

#[cfg(target_os = "macos")]
fn punch_seed_hole(file: &fs::File, offset: u64, length: u64) -> Result<()> {
    use std::os::fd::AsRawFd;
    let argument = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: libc::off_t::try_from(offset)?,
        fp_length: libc::off_t::try_from(length)?,
    };
    // SAFETY: the writable descriptor and the initialized argument remain
    // valid for this call. The range contains only verified zero blocks.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &argument) };
    if result == -1 {
        let error = std::io::Error::last_os_error();
        // Other writable filesystems may lack hole punching. Keeping their
        // allocated zero blocks preserves the exact disk contents.
        if error.raw_os_error() != Some(libc::ENOTSUP) {
            return Err(error).context("could not reclaim empty seed blocks");
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn punch_seed_hole(_file: &fs::File, _offset: u64, _length: u64) -> Result<()> {
    Ok(())
}

fn valid_selection(record: &MachineRecord) -> bool {
    if record
        .runtime_package_sha256
        .as_deref()
        .is_some_and(|s| !valid_hash(s))
    {
        return false;
    }
    match record.format_version {
        4 => {
            record.source_runtime_version == "5"
                && record.seed_sha256.as_deref().is_some_and(valid_hash)
                && record.disk_filename.as_deref().is_some_and(|name| {
                    name == "runtime.ext4"
                        || name == "runtime-5.ext4"
                        || name
                            .strip_prefix("runtime-5-")
                            .and_then(|s| s.strip_suffix(".ext4"))
                            .is_some_and(valid_hash)
                })
        }
        1 => record.disk_filename.is_none() && record.seed_sha256.as_deref().is_none_or(valid_hash),
        2 => {
            record.source_runtime_version == "5"
                && record.disk_filename.as_deref() == Some("runtime-5.ext4")
        }
        3 => {
            record.source_runtime_version == "5"
                && record.seed_sha256.as_deref().is_some_and(valid_hash)
                && record.disk_filename.as_deref().is_some_and(|name| {
                    name.strip_prefix("runtime-5-")
                        .and_then(|s| s.strip_suffix(".ext4"))
                        .is_some_and(valid_hash)
                })
        }
        _ => false,
    }
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_archive(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).with_context(|| {
        format!(
            "could not inspect immutable guest seed archive {}",
            path.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
        bail!(
            "immutable guest seed archive is not a non-empty regular file: {}",
            path.display()
        );
    }
    Ok(())
}

fn validate_runtime_version(version: &str) -> Result<()> {
    if version.is_empty()
        || matches!(version, "." | "..")
        || version.len() > 64
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        bail!("invalid runtime version {version:?}");
    }
    Ok(())
}

fn existing_disk(path: &Path) -> Result<Option<PathBuf>> {
    match inspect_disk_file(path) {
        DefaultDiskFileState::Missing(_) => Ok(None),
        DefaultDiskFileState::Ready(path) => Ok(Some(path)),
        DefaultDiskFileState::Invalid { message, .. }
        | DefaultDiskFileState::InspectionError { message, .. } => bail!(message),
    }
}

fn inspect_disk_file(path: &Path) -> DefaultDiskFileState {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => DefaultDiskFileState::Invalid {
            path: path.to_owned(),
            message: format!(
                "refusing symlink as app-owned guest disk: {}",
                path.display()
            ),
        },
        Ok(metadata) if metadata.is_file() => match validate_disk(path, "existing guest disk") {
            Ok(()) => DefaultDiskFileState::Ready(path.to_owned()),
            Err(error) => DefaultDiskFileState::Invalid {
                path: path.to_owned(),
                message: format!("{error:#}"),
            },
        },
        Ok(_) => DefaultDiskFileState::Invalid {
            path: path.to_owned(),
            message: format!(
                "app-owned guest disk is not a regular file: {}",
                path.display()
            ),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            DefaultDiskFileState::Missing(path.to_owned())
        }
        Err(error) => DefaultDiskFileState::InspectionError {
            path: path.to_owned(),
            message: format!("could not inspect disk {}: {error}", path.display()),
        },
    }
}

fn validate_disk(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("could not read {label} at {}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() % 512 != 0 {
        bail!(
            "{label} is not a non-empty sector-aligned regular file: {}",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn guest_seed_logical_size(archive: &Path, control: &SetupControl) -> Result<u64> {
    control.check_cancelled()?;
    let output = control
        .run(
            tar_command()?
                .arg("--numeric-owner")
                .arg("-tvf")
                .arg(archive),
            None,
        )
        .context("could not inspect the expanded personal-machine size")?;
    if !output.status.success() {
        bail!(
            "could not inspect the expanded personal-machine size: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let listing =
        String::from_utf8(output.stdout).context("guest-seed archive listing was not UTF-8")?;
    let mut matches = listing
        .lines()
        .filter(|line| line.split_whitespace().last() == Some("runtime-root.ext4"));
    let line = matches
        .next()
        .context("guest-seed archive did not list runtime-root.ext4")?;
    if matches.next().is_some() {
        bail!("guest-seed archive listed runtime-root.ext4 more than once");
    }
    parse_verbose_tar_size(line)
}

/// Space unpacking the seed takes: the blocks its ext4 filesystem uses, read
/// from the archive's first 4 KiB. A sealed seed's free blocks are zero, so
/// this bounds its data. It is the full logical size on a drive without
/// sparse files, or for a seed without a readable ext4 summary.
pub(crate) fn guest_seed_space_estimate(
    archive: &Path,
    logical: u64,
    destination: &Path,
    control: &SetupControl,
) -> Result<u64> {
    if !supports_holes(destination) {
        control.log("Seed space: the drive has no sparse files; reserving the full size");
        return Ok(logical);
    }
    let mut command = crate::archive_tool::tool_command("/bin/sh")?;
    // Positional parameters keep the path out of shell source. head closes the
    // pipe after the tar header and the ext4 superblock; -f passes an
    // uncompressed archive through.
    command
        .args(["-c", "zstd -qdcf -- \"$1\" | head -c 4096", "limen-seed"])
        .arg(archive);
    let output = control.run(&mut command, None)?;
    if let Some(used) = seed_used_bytes(&output.stdout, logical) {
        control.log(&format!("Seed space: {used} of {logical} bytes in use"));
        Ok(used)
    } else {
        control.log("Seed space: no ext4 summary in the seed; reserving the full size");
        Ok(logical)
    }
}

/// The ext4 used bytes in a seed archive's decompressed first 4 KiB: a tar
/// header for `runtime-root.ext4`, then the image, superblock at byte 1024.
fn seed_used_bytes(head: &[u8], logical: u64) -> Option<u64> {
    if !head.starts_with(b"runtime-root.ext4\0") {
        return None;
    }
    let superblock = head.get(512 + 1024..512 + 2048)?;
    let word = |at: usize| {
        u64::from(u32::from_le_bytes([
            superblock[at],
            superblock[at + 1],
            superblock[at + 2],
            superblock[at + 3],
        ]))
    };
    if superblock[0x38..0x3a] != [0x53, 0xef] || word(0x18) > 6 {
        return None;
    }
    let block = 1024_u64 << word(0x18);
    // INCOMPAT_64BIT adds the high halves of the block counts.
    let wide = word(0x60) & 0x80 != 0;
    let count = |low: usize, high: usize| word(low) | if wide { word(high) << 32 } else { 0 };
    let blocks = count(0x04, 0x150);
    let free = count(0x0c, 0x158);
    if blocks.checked_mul(block)? != logical || free > blocks {
        return None;
    }
    (blocks - free).checked_mul(block)
}

#[cfg(target_os = "macos")]
fn supports_holes(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(existing) = path.ancestors().find(|candidate| candidate.exists()) else {
        return false;
    };
    let Ok(name) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `name` is a valid NUL-terminated path for the duration of the call.
    unsafe { libc::pathconf(name.as_ptr(), libc::_PC_MIN_HOLE_SIZE) > 0 }
}

#[cfg(not(target_os = "macos"))]
fn supports_holes(_path: &Path) -> bool {
    false
}

fn parse_verbose_tar_size(line: &str) -> Result<u64> {
    // The production member is an ext4 disk, so its byte length is by far the
    // largest all-decimal field in both BSD-tar and GNU-tar verbose layouts.
    // This avoids depending on locale-specific month/date rendering.
    let size = line
        .split_whitespace()
        .filter_map(|field| field.parse::<u64>().ok())
        .max()
        .context("could not locate a size field in the guest-seed archive listing")?;
    if size == 0 || size % 512 != 0 {
        bail!("guest-seed archive declares an invalid personal-machine size");
    }
    Ok(size)
}

pub(crate) fn clone_or_copy(source: &Path, destination: &Path) -> Result<()> {
    let output = limen_host_tools::env::command("/bin/cp")
        .arg("-c")
        .arg(source)
        .arg(destination)
        .output()
        .context("could not request an APFS copy-on-write guest-disk clone")?;
    if !output.status.success() {
        fs::copy(source, destination).with_context(|| {
            format!(
                "APFS clone failed ({}) and regular guest-disk copy also failed",
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })?;
    }
    // Both a clone and `fs::copy` carry the source's mode bits.
    crate::private_storage::private_file(destination)
}

/// What [`grow_disk`] did to the Linux disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskGrowth {
    Unchanged { bytes: u64 },
    Grown { from: u64, to: u64 },
}

fn growth_capacity(available: u64, gib: u32) -> Result<()> {
    const GIB: u64 = 1024 * 1024 * 1024;
    // Sparse set_len needs no reservation. Leave 1 GiB for filesystem
    // metadata and boot-time ext4 growth, independently of the chosen maximum.
    let required = GIB;
    if available >= required {
        return Ok(());
    }
    bail!(
        "To make Limen’s disk {}, free up at least {} on your Mac and try again. Your disk hasn’t changed.",
        crate::storage_capacity::disk_size_label(gib),
        crate::storage_capacity::human_bytes(required - available),
    )
}

/// Grow the Linux disk file to `gib` GiB, never shrinking it. The guest
/// grows its filesystem to match at boot (`limen-grow-root`).
///
/// Call only while holding the disk's writable lease and before the VM
/// starts. The new space is a sparse hole, so it costs nothing until Linux
/// writes to it. The size may exceed the Mac's free space but not its drive;
/// only a fixed 1 GiB of current free space is required, and the VMM pauses
/// Linux writes before the Mac falls below `DISK_SPACE_RESERVE_BYTES`.
///
/// # Errors
/// Fails without changing the file when the Mac lacks the space, or when
/// the file can't be resized.
pub fn grow_disk(path: &Path, gib: u32) -> Result<DiskGrowth> {
    const GIB: u64 = 1024 * 1024 * 1024;
    let target = u64::from(gib) * GIB;
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| format!("Couldn’t open Limen’s disk at {}.", path.display()))?;
    let metadata = file.metadata()?;
    let current = metadata.len();
    if target <= current {
        return Ok(DiskGrowth::Unchanged { bytes: current });
    }
    let largest = crate::storage_capacity::largest_disk_gib(path)?;
    if gib > largest {
        bail!(
            "Limen’s disk can be up to {}, the size of your Mac’s drive. Choose a smaller size in Settings. Your disk hasn’t changed.",
            crate::storage_capacity::disk_size_label(largest),
        );
    }
    growth_capacity(crate::storage_capacity::available_bytes(path)?, gib)?;
    file.set_len(target).with_context(|| {
        format!(
            "Couldn’t make Limen’s disk {}.",
            crate::storage_capacity::disk_size_label(gib)
        )
    })?;
    file.sync_all()?;
    Ok(DiskGrowth::Grown {
        from: current,
        to: target,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn sparse_growth_requires_only_a_fixed_margin_for_every_preset() {
        const GIB: u64 = 1024 * 1024 * 1024;
        for preset in crate::settings_model::DISK_SIZE_PRESETS {
            assert!(growth_capacity(GIB, preset).is_ok());
            assert!(growth_capacity(GIB - 1, preset).is_err());
        }
        let message = growth_capacity(0, 1024).unwrap_err().to_string();
        assert!(message.contains("free up at least 1.0 GB"));
        assert!(message.contains("hasn’t changed"));
    }
    #[test]
    fn disk_grows_sparsely_and_never_shrinks() {
        use std::os::unix::fs::MetadataExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.ext4");
        let file = fs::File::create(&path).unwrap();
        file.set_len(32 * 1024 * 1024 * 1024).unwrap();
        drop(file);

        assert_eq!(
            grow_disk(&path, 32).unwrap(),
            DiskGrowth::Unchanged {
                bytes: 32 * 1024 * 1024 * 1024
            }
        );
        assert_eq!(
            grow_disk(&path, 64).unwrap(),
            DiskGrowth::Grown {
                from: 32 * 1024 * 1024 * 1024,
                to: 64 * 1024 * 1024 * 1024
            }
        );
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.len(), 64 * 1024 * 1024 * 1024);
        // Sparse: growing allocated nothing.
        assert!(metadata.blocks() * 512 < 1024 * 1024);
        assert_eq!(
            grow_disk(&path, 48).unwrap(),
            DiskGrowth::Unchanged {
                bytes: 64 * 1024 * 1024 * 1024
            }
        );
    }

    #[test]
    fn disk_growth_allows_a_maximum_larger_than_mac_free_space() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.ext4");
        fs::File::create(&path)
            .unwrap()
            .set_len(1024 * 1024)
            .unwrap();
        // Up to the size of the drive that holds it, whatever is free.
        let largest = crate::storage_capacity::largest_disk_gib(&path).unwrap();
        let size = largest.min(limen_core::MAX_DISK_GIB);
        grow_disk(&path, size).unwrap();
        let bytes = u64::from(size) * 1024_u64.pow(3);
        assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
        // But never beyond it.
        if largest < limen_core::MAX_DISK_GIB {
            let message = grow_disk(&path, largest + 1).unwrap_err().to_string();
            assert!(message.contains("size of your Mac’s drive"), "{message}");
            assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
        }
    }

    use super::*;
    use std::io::{Seek, SeekFrom, Write};
    use std::process::Command;
    use tempfile::tempdir;

    fn write_disk(path: &Path, marker: u8) {
        fs::write(path, vec![marker; 512]).unwrap();
    }

    #[test]
    fn creates_once_then_preserves_the_existing_user_disk() {
        let directory = tempdir().unwrap();
        let seed = directory.path().join("seed.ext4");
        write_disk(&seed, 7);
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        let disk = store.default_disk_path();
        assert_eq!(
            store.prepare_default_disk(&seed).unwrap(),
            PreparedDisk::Created(disk.clone())
        );
        assert_eq!(fs::read(&disk).unwrap(), vec![7; 512]);
        write_disk(&disk, 9);
        assert_eq!(
            store.prepare_default_disk(&seed).unwrap(),
            PreparedDisk::Existing(disk.clone())
        );
        assert_eq!(fs::read(&disk).unwrap(), vec![9; 512]);
        assert_eq!(fs::read(seed).unwrap(), vec![7; 512]);
    }

    fn ext4_head(logical: u64, free_blocks: u64) -> Vec<u8> {
        let mut head = vec![0_u8; 4096];
        head[..17].copy_from_slice(b"runtime-root.ext4");
        let superblock = &mut head[512 + 1024..512 + 2048];
        let blocks = logical / 4096;
        superblock[0x04..0x08]
            .copy_from_slice(&u32::try_from(blocks & 0xffff_ffff).unwrap().to_le_bytes());
        superblock[0x0c..0x10].copy_from_slice(
            &u32::try_from(free_blocks & 0xffff_ffff)
                .unwrap()
                .to_le_bytes(),
        );
        superblock[0x18..0x1c].copy_from_slice(&2_u32.to_le_bytes());
        superblock[0x38..0x3a].copy_from_slice(&0xef53_u16.to_le_bytes());
        superblock[0x60..0x64].copy_from_slice(&0x80_u32.to_le_bytes());
        superblock[0x150..0x154].copy_from_slice(&((blocks >> 32) as u32).to_le_bytes());
        superblock[0x158..0x15c].copy_from_slice(&((free_blocks >> 32) as u32).to_le_bytes());
        head
    }

    #[test]
    fn seed_space_estimate_counts_the_blocks_ext4_uses() {
        // The shipped seed: 32 GiB logical, 4.57 GiB in use.
        let logical = 32 * 1024 * 1024 * 1024;
        let head = ext4_head(logical, 7_189_938);
        assert_eq!(seed_used_bytes(&head, logical), Some(1_198_670 * 4096));
        // A seed whose size disagrees with its listing, or that isn't the
        // ext4 member, gets no estimate and reserves the full size.
        assert_eq!(seed_used_bytes(&head, logical + 4096), None);
        assert_eq!(seed_used_bytes(&head[..2048], logical), None);
        let mut other = head.clone();
        other[..4].copy_from_slice(b"boot");
        assert_eq!(seed_used_bytes(&other, logical), None);
        let mut corrupt = head;
        corrupt[512 + 1024 + 0x38] = 0;
        assert_eq!(seed_used_bytes(&corrupt, logical), None);
    }

    #[test]
    fn seed_space_estimate_reads_only_the_archive_head() {
        let directory = tempdir().unwrap();
        let source_directory = tempdir().unwrap();
        let logical = 64 * 1024 * 1024;
        let mut bytes = vec![0_u8; usize::try_from(logical).unwrap()];
        bytes[1024..2048].copy_from_slice(&ext4_head(logical, 15_000)[512 + 1024..512 + 2048]);
        fs::write(source_directory.path().join("runtime-root.ext4"), &bytes).unwrap();
        let archive = directory.path().join("seed.tar");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("--format=ustar")
                .arg("-cf")
                .arg(&archive)
                .arg("-C")
                .arg(source_directory.path())
                .arg("runtime-root.ext4")
                .status()
                .unwrap()
                .success()
        );
        let control = SetupControl::default();
        let expected = if cfg!(target_os = "macos") {
            (16_384 - 15_000) * 4096
        } else {
            logical
        };
        assert_eq!(
            guest_seed_space_estimate(&archive, logical, directory.path(), &control).unwrap(),
            expected
        );
    }

    #[test]
    fn ordinary_tar_seed_preserves_bytes_without_allocating_zero_blocks() {
        let directory = tempdir().unwrap();
        let source_directory = tempdir().unwrap();
        // APFS can fully allocate small files despite sparse seeks. Use a
        // large enough ordinary member to expose the zero-block regression.
        let mut bytes = vec![0_u8; 64 * 1024 * 1024];
        for offset in (4 * 1024 * 1024..48 * 1024 * 1024).step_by(4 * 1024 * 1024) {
            bytes[offset..offset + 5].copy_from_slice(b"LIMEN");
        }
        fs::write(source_directory.path().join("runtime-root.ext4"), &bytes).unwrap();
        // USTAR has no sparse map. This reproduces the canonical seed's
        // ordinary member rather than relying on tar's sparse-input detection.
        let archive = directory.path().join("ordinary.tar");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("--format=ustar")
                .arg("-cf")
                .arg(&archive)
                .arg("-C")
                .arg(source_directory.path())
                .arg("runtime-root.ext4")
                .status()
                .unwrap()
                .success()
        );
        let store = DiskStore::new(directory.path().join("state")).unwrap();
        store
            .prepare_default_disk_from_archive(&archive, "runtime-1")
            .unwrap();
        let disk = store.default_disk_path();
        assert_eq!(fs::read(&disk).unwrap(), bytes);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            assert!(fs::metadata(disk).unwrap().blocks() * 512 < 16 * 1024 * 1024);
        }
    }

    #[test]
    fn sparse_archive_materializes_once_then_preserves_user_disk() {
        let directory = tempdir().unwrap();
        let source_directory = tempdir().unwrap();
        let source = source_directory.path().join("runtime-root.ext4");
        let file = fs::File::create(&source).unwrap();
        file.set_len(16 * 1024 * 1024).unwrap();
        let mut file = file;
        file.seek(SeekFrom::Start(4 * 1024 * 1024)).unwrap();
        file.write_all(b"LIMEN").unwrap();
        let archive = directory.path().join("seed.tar.zst");
        let status = Command::new("/usr/bin/tar")
            .arg("-C")
            .arg(source_directory.path())
            .arg("-caf")
            .arg(&archive)
            .arg("runtime-root.ext4")
            .status()
            .unwrap();
        assert!(status.success());

        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        let disk = store.default_disk_path();
        assert_eq!(
            store
                .prepare_default_disk_from_archive(&archive, "runtime-1")
                .unwrap(),
            PreparedDisk::Created(disk.clone())
        );
        assert_eq!(fs::metadata(&disk).unwrap().len(), 16 * 1024 * 1024);
        fs::write(&disk, vec![9_u8; 512]).unwrap();
        assert_eq!(
            store
                .prepare_default_disk_from_archive(&archive, "runtime-1")
                .unwrap(),
            PreparedDisk::Existing(disk.clone())
        );
        assert_eq!(fs::read(&disk).unwrap(), vec![9_u8; 512]);
        let record: MachineRecord =
            serde_json::from_slice(&fs::read(store.default_machine_record_path()).unwrap())
                .unwrap();
        assert_eq!(record.source_runtime_version, "runtime-1");
    }

    #[test]
    fn runtime_change_requires_explicit_machine_migration() {
        let directory = tempdir().unwrap();
        let source_directory = tempdir().unwrap();
        let source = source_directory.path().join("runtime-root.ext4");
        write_disk(&source, 7);
        let archive = directory.path().join("seed.tar.zst");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(source_directory.path())
                .arg("-caf")
                .arg(&archive)
                .arg("runtime-root.ext4")
                .status()
                .unwrap()
                .success()
        );
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        store
            .prepare_default_disk_from_archive(&archive, "runtime-1")
            .unwrap();
        let before = fs::read(store.default_disk_path()).unwrap();
        let error = store
            .prepare_default_disk_from_archive(&archive, "runtime-2")
            .unwrap_err();
        assert!(format!("{error:#}").contains("explicit migration"));
        assert_eq!(fs::read(store.default_disk_path()).unwrap(), before);
    }

    #[test]
    fn existing_disk_without_generation_record_fails_closed() {
        let directory = tempdir().unwrap();
        let source_directory = tempdir().unwrap();
        let source = source_directory.path().join("runtime-root.ext4");
        write_disk(&source, 7);
        let archive = directory.path().join("seed.tar.zst");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(source_directory.path())
                .arg("-caf")
                .arg(&archive)
                .arg("runtime-root.ext4")
                .status()
                .unwrap()
                .success()
        );
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        fs::create_dir_all(store.default_disk_path().parent().unwrap()).unwrap();
        fs::copy(&source, store.default_disk_path()).unwrap();
        let error = store
            .prepare_default_disk_from_archive(&archive, "runtime-1")
            .unwrap_err();
        assert!(format!("{error:#}").contains("explicit migration"));
    }

    fn archive_fixture(directory: &Path) -> PathBuf {
        let source = directory.join("source");
        fs::create_dir_all(&source).unwrap();
        write_disk(&source.join("runtime-root.ext4"), 7);
        let archive = directory.join("seed.tar.zst");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(source)
                .arg("-caf")
                .arg(&archive)
                .arg("runtime-root.ext4")
                .status()
                .unwrap()
                .success()
        );
        archive
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn new_machine_state_is_private_under_any_umask() {
        use std::os::unix::fs::PermissionsExt;
        for mask in [0o022, 0o000] {
            crate::private_storage::tests::with_umask(mask, || {
                let directory = tempdir().unwrap();
                // The seed archive member is world-readable, like older seeds.
                let archive = archive_fixture(directory.path());
                let store = DiskStore::new(directory.path().join("support")).unwrap();
                store
                    .prepare_default_disk_from_archive(&archive, "runtime-1")
                    .unwrap();
                let disk = store.default_disk_path();
                assert_eq!(mode(&disk), 0o600, "umask {mask:o}");
                assert_eq!(mode(&store.default_machine_record_path()), 0o600);
                for folder in ["", "machines", "machines/default"] {
                    assert_eq!(mode(&store.data_root().join(folder)), 0o700, "{folder}");
                }
                // The clone/copy path must not inherit a public seed mode.
                let seed = directory.path().join("seed.ext4");
                write_disk(&seed, 7);
                fs::set_permissions(&seed, fs::Permissions::from_mode(0o644)).unwrap();
                let other = DiskStore::new(directory.path().join("other")).unwrap();
                other.prepare_default_disk(&seed).unwrap();
                assert_eq!(mode(&other.default_disk_path()), 0o600, "umask {mask:o}");
            });
        }
    }

    #[test]
    fn upgrade_repairs_modes_without_touching_disk_bytes() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempdir().unwrap();
        let archive = archive_fixture(directory.path());
        let store = DiskStore::new(directory.path().join("support")).unwrap();
        store
            .prepare_default_disk_from_archive(&archive, "runtime-1")
            .unwrap();
        let disk = store.default_disk_path();
        let parent = disk.parent().unwrap().to_owned();
        write_disk(&disk, 9);
        let backup = parent.join("update-backup.ext4");
        let journal = parent.join("runtime-update");
        fs::create_dir(&journal).unwrap();
        fs::write(journal.join("intent.json"), b"{}").unwrap();
        fs::write(&backup, vec![3; 512]).unwrap();
        for path in [&disk, &backup, &journal.join("intent.json")] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        for path in [store.data_root(), &parent, &journal] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(
            store
                .prepare_default_disk_from_archive(&archive, "runtime-1")
                .unwrap(),
            PreparedDisk::Existing(disk.clone())
        );
        for path in [&disk, &backup, &journal.join("intent.json")] {
            assert_eq!(mode(path), 0o600, "{}", path.display());
        }
        for path in [store.data_root(), &parent, &journal] {
            assert_eq!(mode(path), 0o700, "{}", path.display());
        }
        assert_eq!(fs::read(&disk).unwrap(), vec![9; 512]);
        assert_eq!(fs::read(&backup).unwrap(), vec![3; 512]);
    }

    #[test]
    fn data_root_owned_by_another_account_is_refused() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("chosen");
        fs::create_dir(&root).unwrap();
        if rustix::process::getuid().is_root() {
            std::os::unix::fs::chown(&root, Some(4242), None).unwrap();
            let store = DiskStore::new(root.clone()).unwrap();
            let error = store.secure_storage().unwrap_err();
            assert!(
                format!("{error:#}").contains("another account"),
                "{error:#}"
            );
        }
        let link = directory.path().join("alias");
        std::os::unix::fs::symlink(directory.path(), &link).unwrap();
        assert!(
            DiskStore::new(link.join("x"))
                .unwrap()
                .secure_storage()
                .is_err()
        );
    }

    #[test]
    fn verbose_tar_size_parser_handles_bsd_and_gnu_layouts() {
        assert_eq!(
            parse_verbose_tar_size(
                "-rw-------  0 501    20 34359738368 Sep 26 18:22 runtime-root.ext4"
            )
            .unwrap(),
            34_359_738_368
        );
        assert_eq!(
            parse_verbose_tar_size(
                "-rw------- user/group 16777216 2026-09-26 18:22 runtime-root.ext4"
            )
            .unwrap(),
            16_777_216
        );
    }

    #[test]
    fn archive_fixture_reports_expanded_machine_size_before_extraction() {
        let directory = tempdir().unwrap();
        let archive = archive_fixture(directory.path());
        assert_eq!(
            guest_seed_logical_size(&archive, &SetupControl::default()).unwrap(),
            512
        );
    }

    #[test]
    fn interrupted_record_first_publication_can_resume() {
        let directory = tempdir().unwrap();
        let archive = archive_fixture(directory.path());
        let store = DiskStore::new(directory.path().join("support")).unwrap();
        fs::create_dir_all(store.default_disk_path().parent().unwrap()).unwrap();
        store.install_machine_record("runtime-1", None).unwrap();
        assert!(!store.default_disk_path().exists());
        assert!(matches!(
            store
                .prepare_default_disk_from_archive(&archive, "runtime-1")
                .unwrap(),
            PreparedDisk::Created(_)
        ));
        store.verify_machine_runtime("runtime-1").unwrap();
        assert_eq!(fs::read(store.default_disk_path()).unwrap(), vec![7; 512]);
    }

    #[test]
    fn conflicting_record_never_publishes_an_unlabelled_disk() {
        let directory = tempdir().unwrap();
        let archive = archive_fixture(directory.path());
        let store = DiskStore::new(directory.path().join("support")).unwrap();
        fs::create_dir_all(store.default_disk_path().parent().unwrap()).unwrap();
        store.install_machine_record("runtime-1", None).unwrap();
        assert!(
            store
                .prepare_default_disk_from_archive(&archive, "runtime-2")
                .is_err()
        );
        assert!(!store.default_disk_path().exists());
        store.verify_machine_runtime("runtime-1").unwrap();
    }

    #[test]
    fn cancelled_preparation_never_creates_machine_state() {
        let directory = tempdir().unwrap();
        let archive = archive_fixture(directory.path());
        let store = DiskStore::new(directory.path().join("support")).unwrap();
        let control = SetupControl::default();
        control.cancel();
        assert!(
            store
                .prepare_default_disk_with_control(&archive, "1", &control)
                .is_err()
        );
        assert!(!store.default_disk_path().exists());
        assert!(!store.default_machine_record_path().exists());
    }

    #[test]
    fn refuses_a_symlink_in_place_of_the_user_disk() {
        use std::os::unix::fs::symlink;

        let directory = tempdir().unwrap();
        let seed = directory.path().join("seed.ext4");
        write_disk(&seed, 7);
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        let disk = store.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        symlink(&seed, &disk).unwrap();
        assert!(store.prepare_default_disk(&seed).is_err());
    }

    #[test]
    fn inspection_is_typed_and_never_creates_a_missing_disk() {
        let directory = tempdir().unwrap();
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        let disk = store.default_disk_path();

        assert_eq!(
            store.inspect_default_disk(),
            DefaultDiskFileState::Missing(disk.clone())
        );
        assert!(!disk.exists());
    }

    #[test]
    fn inspection_reports_unsafe_symlink_without_following_it() {
        use std::os::unix::fs::symlink;

        let directory = tempdir().unwrap();
        let seed = directory.path().join("seed.ext4");
        write_disk(&seed, 7);
        let store = DiskStore::new(directory.path().join("Application Support")).unwrap();
        let disk = store.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        symlink(&seed, &disk).unwrap();

        assert!(matches!(
            store.inspect_default_disk(),
            DefaultDiskFileState::Invalid { .. }
        ));
    }
}
