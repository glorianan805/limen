//! Native, fail-closed recovery for quarantined Limen VM disks.
//!
//! This module owns filesystem inspection, preservation and repair policy. The
//! VM controller only proves that it owns no child and hands over a typed
//! [`VmDiskRecoveryTarget`](crate::disk_recovery::VmDiskRecoveryTarget).

use crate::{bundle_resources::BundleResources, disk_recovery::VmDiskRecoveryTarget};
use anyhow::{Context, Result, bail};
use limen_disk_lease::{DiskRecoverySession, DiskReuseState, disk_reuse_state};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

const RECOVERY_RECORD_SCHEMA_VERSION: u32 = 1;
static ATTEMPT_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Shared with `tools/ext4_image.py`. A zero e2fsck status alone isn't a verdict:
/// read-only checks can decline summary repairs and skip journal replay at zero.
#[derive(Deserialize)]
struct VerdictContract {
    version: u32,
    superblock_offset: u64,
    superblock_size: usize,
    fields: Vec<VerdictField>,
    passes: Vec<String>,
    reject: Vec<String>,
}

#[derive(Deserialize)]
struct VerdictField {
    name: String,
    offset: usize,
    width: usize,
    required: u32,
    forbidden: u32,
    allowed: u32,
}

#[derive(Debug, Clone, Serialize)]
struct DiskVerdict {
    contract_version: u32,
    raw_exit_status: Option<i32>,
    clean: bool,
    reasons: Vec<String>,
    superblock: std::collections::BTreeMap<String, u32>,
}

fn disk_verdict(disk: &Path, output: &Output) -> DiskVerdict {
    let contract: VerdictContract =
        serde_json::from_str(include_str!("../../../tools/ext4_verdict.json"))
            .expect("embedded disk verdict contract");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = text.replace(disk.to_string_lossy().as_ref(), "[image]");
    let lower = text.to_lowercase();
    let mut reasons = Vec::new();
    for marker in &contract.reject {
        if lower.contains(marker) {
            reasons.push(format!("diagnostic: {marker}"));
        }
    }
    let mut position = 0;
    for heading in &contract.passes {
        if let Some(found) = text[position..].find(heading) {
            position += found + heading.len();
        } else {
            reasons.push(format!("incomplete check: {heading}"));
            break;
        }
    }
    if !text[position..]
        .lines()
        .any(|line| line.contains(" files (") && line.contains("), ") && line.ends_with(" blocks"))
    {
        reasons.push("missing final filesystem summary".to_owned());
    }
    if output.status.code() != Some(0) {
        reasons.push(format!("e2fsck exit status: {:?}", output.status.code()));
    }
    let mut superblock = std::collections::BTreeMap::new();
    let read = (|| -> std::io::Result<Vec<u8>> {
        let mut file = fs::File::open(disk)?;
        file.seek(SeekFrom::Start(contract.superblock_offset))?;
        let mut block = vec![0; contract.superblock_size];
        file.read_exact(&mut block)?;
        Ok(block)
    })();
    match read {
        Ok(block) => {
            for field in &contract.fields {
                let mut bytes = [0; 4];
                bytes[..field.width]
                    .copy_from_slice(&block[field.offset..field.offset + field.width]);
                let value = u32::from_le_bytes(bytes);
                superblock.insert(field.name.clone(), value);
                if value & field.required != field.required
                    || value & field.forbidden != 0
                    || value & !field.allowed != 0
                    || (field.name == "magic" && value != field.required)
                {
                    reasons.push(format!("superblock {}: 0x{value:x}", field.name));
                }
            }
        }
        Err(error) => reasons.push(format!("superblock unreadable: {error}")),
    }
    DiskVerdict {
        contract_version: contract.version,
        raw_exit_status: output.status.code(),
        clean: reasons.is_empty(),
        reasons,
        superblock,
    }
}

pub(crate) fn filesystem_clean(disk: &Path, output: &Output) -> bool {
    disk_verdict(disk, output).clean
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiskRecoveryOperation {
    Inspect,
    Preserve,
    Recover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskRecoveryStage {
    AcquiringLease,
    InspectingFilesystem,
    PersistingRecord,
    PreservingCopy,
    PreservingMetadata,
    RepairingFilesystem,
    VerifyingFilesystem,
    ClearingQuarantine,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskRecoveryResult {
    pub operation: DiskRecoveryOperation,
    pub source_disk: PathBuf,
    pub recovery_copy: Option<PathBuf>,
    pub metadata_backup: Option<PathBuf>,
    pub record_path: Option<PathBuf>,
    pub pre_check_status: Option<i32>,
    pub repair_required: Option<bool>,
    pub repair_ran: bool,
    pub repair_status: Option<i32>,
    pub post_check_status: Option<i32>,
    pub quarantine_cleared: bool,
    pub remains_quarantined: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncDiskRecoveryState {
    Idle,
    Running {
        operation: DiskRecoveryOperation,
        stage: DiskRecoveryStage,
    },
    Succeeded(DiskRecoveryResult),
    Interrupted {
        operation: DiskRecoveryOperation,
        stage: DiskRecoveryStage,
    },
    Failed {
        operation: DiskRecoveryOperation,
        message: String,
        remains_quarantined: bool,
    },
}

impl AsyncDiskRecoveryState {
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    /// Human-readable native-UI summary derived only from typed recovery state.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Idle => "No disk check is running.".to_owned(),
            Self::Running { operation, stage } => {
                format!("{}… {}.", running_label(*operation), stage_label(*stage))
            }
            Self::Succeeded(result) => match result.operation {
                DiskRecoveryOperation::Inspect => format!(
                    "Disk check finished. {}",
                    repair_advice(result.repair_required)
                ),
                DiskRecoveryOperation::Preserve => format!(
                    "Backup saved{}. {}",
                    result
                        .recovery_copy
                        .as_deref()
                        .map_or_else(String::new, |path| format!(" to {}", path.display())),
                    repair_advice(result.repair_required)
                ),
                DiskRecoveryOperation::Recover => {
                    "Disk repaired. You can start Limen again.".to_owned()
                }
            },
            Self::Interrupted { operation, .. } => format!(
                "{} stopped unexpectedly. Choose Check Disk again to continue.",
                operation_label(*operation),
            ),
            Self::Failed {
                operation,
                message,
                remains_quarantined,
            } => format!(
                "{} failed: {message}.{}",
                operation_label(*operation),
                if *remains_quarantined {
                    " The disk still needs a repair."
                } else {
                    ""
                }
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecoveryDestinationPolicy {
    root: PathBuf,
}

impl RecoveryDestinationPolicy {
    /// Use an app-owned absolute directory for persistent recovery artifacts.
    ///
    /// # Errors
    ///
    /// Returns an error for a relative root.
    pub fn app_owned(root: PathBuf) -> Result<Self> {
        if !root.is_absolute() {
            bail!(
                "recovery artifact root must be absolute: {}",
                root.display()
            );
        }
        Ok(Self { root })
    }

    fn directory_for(&self, source: &Path) -> PathBuf {
        let stem = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("vm-disk")
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                    character
                } else {
                    '_'
                }
            })
            .collect::<String>();
        self.root.join(format!("{stem}-recovery"))
    }
}

#[derive(Debug, Clone)]
pub struct DiskRecoveryService {
    e2fsck: PathBuf,
    e2image: PathBuf,
    destinations: RecoveryDestinationPolicy,
    clone_program: PathBuf,
    fail_final_record: bool,
}

impl DiskRecoveryService {
    /// Bind recovery permanently to the e2fsck shipped inside this app bundle.
    ///
    /// # Errors
    ///
    /// Returns an error if the helper is not the expected regular executable
    /// inside this bundle.
    pub fn new(
        resources: &BundleResources,
        destinations: RecoveryDestinationPolicy,
    ) -> Result<Self> {
        let e2fsck = resources.validated_e2fsck()?;
        let e2image = e2fsck.with_file_name("e2image");
        validate_executable(&e2image, "bundled e2image")?;
        Ok(Self {
            e2fsck,
            e2image,
            destinations,
            clone_program: PathBuf::from("/bin/cp"),
            fail_final_record: false,
        })
    }

    /// Run one explicit recovery operation synchronously on the calling worker
    /// thread. Native UI code should use [`AsyncDiskRecovery`] instead.
    ///
    /// # Errors
    ///
    /// Returns an error without clearing quarantine unless the full Recover
    /// state machine reaches verified clean completion.
    pub fn run(
        &self,
        operation: DiskRecoveryOperation,
        target: &VmDiskRecoveryTarget,
        mut progress: impl FnMut(DiskRecoveryStage),
    ) -> Result<DiskRecoveryResult> {
        progress(DiskRecoveryStage::AcquiringLease);
        let recovery = DiskRecoverySession::acquire(target.path())?;
        require_existing_nonempty_disk(recovery.disk_path())?;
        match operation {
            DiskRecoveryOperation::Inspect => self.inspect(&recovery, progress),
            DiskRecoveryOperation::Preserve => self.preserve(&recovery, progress),
            DiskRecoveryOperation::Recover => self.recover(recovery, progress),
        }
    }

    fn inspect(
        &self,
        recovery: &DiskRecoverySession,
        mut progress: impl FnMut(DiskRecoveryStage),
    ) -> Result<DiskRecoveryResult> {
        progress(DiskRecoveryStage::InspectingFilesystem);
        recovery.verify_identity_and_quarantine()?;
        let check = self.run_e2fsck(recovery, false)?;
        recovery.verify_identity_and_quarantine()?;
        let status = check.status.code();
        Ok(DiskRecoveryResult {
            operation: DiskRecoveryOperation::Inspect,
            source_disk: recovery.disk_path().to_owned(),
            recovery_copy: None,
            metadata_backup: None,
            record_path: None,
            pre_check_status: status,
            repair_required: status.and_then(|status| {
                precheck_repair_required(status, disk_verdict(recovery.disk_path(), &check).clean)
            }),
            repair_ran: false,
            repair_status: None,
            post_check_status: None,
            quarantine_cleared: false,
            remains_quarantined: true,
        })
    }

    fn preserve(
        &self,
        recovery: &DiskRecoverySession,
        mut progress: impl FnMut(DiskRecoveryStage),
    ) -> Result<DiskRecoveryResult> {
        let paths = self.attempt_paths(DiskRecoveryOperation::Preserve, recovery.disk_path())?;
        let mut record = RecoveryRecord::new(
            DiskRecoveryOperation::Preserve,
            recovery.disk_path(),
            &paths.record,
        )?;
        progress(DiskRecoveryStage::InspectingFilesystem);
        recovery.verify_identity_and_quarantine()?;
        let precheck = match self.run_e2fsck(recovery, false) {
            Ok(check) => {
                recovery.verify_identity_and_quarantine()?;
                record.pre_check_status = check.status.code();
                record.pre_disk_verdict = Some(disk_verdict(recovery.disk_path(), &check));
                Some(check)
            }
            Err(error) => {
                record.pre_check_error = Some(format!("{error:#}"));
                None
            }
        };
        progress(DiskRecoveryStage::PersistingRecord);
        write_record(&paths.record, &record)?;
        if let Some(precheck) = precheck
            && let Err(error) = write_process_log(&paths.pre_log, &precheck)
        {
            return Self::fail_record(&paths.record, &mut record, error);
        }
        progress(DiskRecoveryStage::PreservingCopy);
        let copy = match self.preserve_copy(recovery, &paths.copy) {
            Ok(copy) => copy,
            Err(error) => {
                "failed".clone_into(&mut record.outcome);
                record.failure_reason = Some(format!("{error:#}"));
                let _ = write_record(&paths.record, &record);
                return Err(error);
            }
        };
        record.recovery_copy_path = Some(copy.clone());
        "preserved".clone_into(&mut record.outcome);
        write_record(&paths.record, &record)?;
        Ok(DiskRecoveryResult {
            operation: DiskRecoveryOperation::Preserve,
            source_disk: recovery.disk_path().to_owned(),
            recovery_copy: Some(copy),
            metadata_backup: None,
            record_path: Some(paths.record),
            pre_check_status: record.pre_check_status,
            repair_required: record.pre_check_status.and_then(|status| {
                precheck_repair_required(
                    status,
                    record
                        .pre_disk_verdict
                        .as_ref()
                        .is_some_and(|verdict| verdict.clean),
                )
            }),
            repair_ran: false,
            repair_status: None,
            post_check_status: None,
            quarantine_cleared: false,
            remains_quarantined: true,
        })
    }

    fn recover(
        &self,
        recovery: DiskRecoverySession,
        mut progress: impl FnMut(DiskRecoveryStage),
    ) -> Result<DiskRecoveryResult> {
        // Preen performs only safe metadata repairs; it stops for repairs that
        // require a human decision, including cloning multiply-claimed file
        // blocks. Budget metadata output and metadata writes, not a game copy.
        let paths = self.attempt_paths(DiskRecoveryOperation::Recover, recovery.disk_path())?;
        let mut record = RecoveryRecord::new(
            DiskRecoveryOperation::Recover,
            recovery.disk_path(),
            &paths.record,
        )?;

        progress(DiskRecoveryStage::InspectingFilesystem);
        recovery.verify_identity_and_quarantine()?;
        let precheck = match self.run_e2fsck(&recovery, false) {
            Ok(check) => check,
            Err(error) => return Self::fail_record(&paths.record, &mut record, error),
        };
        record.pre_check_status = precheck.status.code();
        recovery.verify_identity_and_quarantine()?;
        record.pre_disk_verdict = Some(disk_verdict(recovery.disk_path(), &precheck));
        progress(DiskRecoveryStage::PersistingRecord);
        write_record(&paths.record, &record)?;
        if let Err(error) = write_process_log(&paths.pre_log, &precheck) {
            return Self::fail_record(&paths.record, &mut record, error);
        }

        progress(DiskRecoveryStage::PreservingMetadata);
        let metadata = paths.copy.with_extension("metadata.qcow2");
        let copy = match crate::machine_storage::preserve_metadata(
            &self.e2image,
            recovery.disk_path(),
            &metadata,
            recovery.prepare_child_inheritance()?,
        ) {
            Ok(()) => metadata,
            Err(error) => return Self::fail_record(&paths.record, &mut record, error),
        };
        record.metadata_backup_path = Some(copy.clone());
        "preserved".clone_into(&mut record.outcome);
        write_record(&paths.record, &record)?;

        let Some(pre_status) = precheck.status.code() else {
            return Self::fail_record(
                &paths.record,
                &mut record,
                anyhow::anyhow!("e2fsck pre-check terminated without an exit status"),
            );
        };
        self.repair_if_required(
            &recovery,
            &paths,
            &copy,
            pre_status,
            &mut record,
            &mut progress,
        )?;
        self.verify_recovered_filesystem(&recovery, &paths, &mut record, &mut progress)?;
        self.finalize_verified_recovery(recovery, &paths, &mut record, &mut progress)?;

        Ok(DiskRecoveryResult {
            operation: DiskRecoveryOperation::Recover,
            source_disk: target_source(&record),
            recovery_copy: None,
            metadata_backup: Some(copy),
            record_path: Some(paths.record),
            pre_check_status: record.pre_check_status,
            repair_required: record.pre_check_status.and_then(|status| {
                precheck_repair_required(
                    status,
                    record
                        .pre_disk_verdict
                        .as_ref()
                        .is_some_and(|verdict| verdict.clean),
                )
            }),
            repair_ran: record.repair_ran,
            repair_status: record.repair_status,
            post_check_status: record.post_check_status,
            quarantine_cleared: true,
            remains_quarantined: false,
        })
    }

    fn repair_if_required(
        &self,
        recovery: &DiskRecoverySession,
        paths: &AttemptPaths,
        copy: &Path,
        pre_status: i32,
        record: &mut RecoveryRecord,
        progress: &mut impl FnMut(DiskRecoveryStage),
    ) -> Result<()> {
        if record
            .pre_disk_verdict
            .as_ref()
            .is_some_and(|verdict| verdict.clean)
        {
            return Ok(());
        }
        if !(0..=7).contains(&pre_status) {
            return Self::fail_record(
                &paths.record,
                record,
                anyhow::anyhow!(
                    "read-only filesystem inspection failed operationally with status {pre_status}; refusing write-capable repair"
                ),
            );
        }
        progress(DiskRecoveryStage::RepairingFilesystem);
        recovery.verify_identity_and_quarantine()?;
        if !copy.is_file() {
            return Self::fail_record(
                &paths.record,
                record,
                anyhow::anyhow!(
                    "refusing write-capable filesystem repair without preserved metadata: {}",
                    copy.display()
                ),
            );
        }
        let repaired = match self.run_e2fsck(recovery, true) {
            Ok(repaired) => repaired,
            Err(error) => return Self::fail_record(&paths.record, record, error),
        };
        record.repair_ran = true;
        record.repair_status = repaired.status.code();
        write_record(&paths.record, record)?;
        if let Err(error) = write_process_log(&paths.repair_log, &repaired) {
            return Self::fail_record(&paths.record, record, error);
        }
        let Some(repair_status) = repaired.status.code() else {
            return Self::fail_record(
                &paths.record,
                record,
                anyhow::anyhow!("write-capable e2fsck terminated without an exit status"),
            );
        };
        if !matches!(repair_status, 0..=2) {
            return Self::fail_record(
                &paths.record,
                record,
                anyhow::anyhow!("write-capable fsck failed with status {repair_status}"),
            );
        }
        Ok(())
    }

    fn verify_recovered_filesystem(
        &self,
        recovery: &DiskRecoverySession,
        paths: &AttemptPaths,
        record: &mut RecoveryRecord,
        progress: &mut impl FnMut(DiskRecoveryStage),
    ) -> Result<()> {
        progress(DiskRecoveryStage::VerifyingFilesystem);
        recovery.verify_identity_and_quarantine()?;
        let postcheck = match self.run_e2fsck(recovery, false) {
            Ok(check) => check,
            Err(error) => return Self::fail_record(&paths.record, record, error),
        };
        record.post_check_status = postcheck.status.code();
        recovery.verify_identity_and_quarantine()?;
        record.post_disk_verdict = Some(disk_verdict(recovery.disk_path(), &postcheck));
        write_record(&paths.record, record)?;
        if let Err(error) = write_process_log(&paths.post_log, &postcheck) {
            return Self::fail_record(&paths.record, record, error);
        }
        let Some(post_status) = postcheck.status.code() else {
            return Self::fail_record(
                &paths.record,
                record,
                anyhow::anyhow!("final e2fsck verification terminated without an exit status"),
            );
        };
        if !record
            .post_disk_verdict
            .as_ref()
            .is_some_and(|verdict| verdict.clean)
        {
            return Self::fail_record(
                &paths.record,
                record,
                anyhow::anyhow!(
                    "post-recovery read-only fsck failed with status {post_status}: {:?}",
                    record
                        .post_disk_verdict
                        .as_ref()
                        .map(|verdict| &verdict.reasons)
                ),
            );
        }
        Ok(())
    }

    fn finalize_verified_recovery(
        &self,
        recovery: DiskRecoverySession,
        paths: &AttemptPaths,
        record: &mut RecoveryRecord,
        progress: &mut impl FnMut(DiskRecoveryStage),
    ) -> Result<()> {
        recovery.verify_identity_and_quarantine()?;
        "verified-clean-pending-clear".clone_into(&mut record.outcome);
        progress(DiskRecoveryStage::PersistingRecord);
        write_record(&paths.record, record)?;

        progress(DiskRecoveryStage::ClearingQuarantine);
        let mut recovered_record = record.clone();
        recovered_record.quarantine_cleared = true;
        "recovered".clone_into(&mut recovered_record.outcome);
        let record_path = paths.record.clone();
        let fail_final_record = self.inject_final_record_failure();
        recovery.complete_verified_recovery(move || {
            if fail_final_record {
                bail!("injected final recovery-record failure");
            }
            write_record(&record_path, &recovered_record)
        })?;
        record.quarantine_cleared = true;
        "recovered".clone_into(&mut record.outcome);
        Ok(())
    }

    fn inject_final_record_failure(&self) -> bool {
        self.fail_final_record
    }

    fn fail_record<T>(path: &Path, record: &mut RecoveryRecord, error: anyhow::Error) -> Result<T> {
        "failed".clone_into(&mut record.outcome);
        record.failure_reason = Some(format!("{error:#}"));
        let _ = write_record(path, record);
        Err(error)
    }

    fn e2fsck_command(&self, disk: &Path, repair: bool) -> Command {
        let flag = if repair { "-fp" } else { "-fn" };
        let mut command = limen_host_tools::env::parser_command(&self.e2fsck);
        command.arg(flag);
        command
            .args([
                "-E",
                if repair {
                    "fixes_only,no_optimize_extents"
                } else {
                    "no_optimize_extents"
                },
            ])
            .arg(disk);
        command
    }

    fn run_e2fsck(&self, recovery: &DiskRecoverySession, repair: bool) -> Result<Output> {
        let mut command = self.e2fsck_command(recovery.disk_path(), repair);
        recovery
            .prepare_child_inheritance()?
            .configure_command(&mut command);
        command
            .output()
            .with_context(|| format!("could not run bundled e2fsck {}", self.e2fsck.display()))
    }

    fn preserve_copy(&self, recovery: &DiskRecoverySession, destination: &Path) -> Result<PathBuf> {
        recovery.verify_identity_and_quarantine()?;
        crate::storage_capacity::require_available_bytes(
            destination,
            crate::machine_storage::backup_retention_bytes(recovery.disk_path())?
                .checked_add(crate::storage_capacity::MACHINE_MARGIN_BYTES)
                .context("backup size overflow")?,
            "back up the disk before repairing it",
        )?;
        crate::private_storage::private_dir(
            destination
                .parent()
                .context("recovery copy path has no parent")?,
        )?;
        let mut command = limen_host_tools::env::command(&self.clone_program);
        command.arg("-c").arg(recovery.disk_path()).arg(destination);
        recovery
            .prepare_child_inheritance()?
            .configure_command(&mut command);
        let output = command.output().with_context(|| {
            format!(
                "could not request copy-on-write recovery clone with {}",
                self.clone_program.display()
            )
        })?;
        if !output.status.success() {
            bail!(
                "copy-on-write recovery preservation failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let metadata = fs::metadata(destination).with_context(|| {
            format!("recovery copy was not created at {}", destination.display())
        })?;
        if !metadata.is_file() || metadata.len() == 0 {
            bail!(
                "recovery copy is not a non-empty regular file: {}",
                destination.display()
            );
        }
        // A clone keeps the source's mode; the full disk copy stays private.
        crate::private_storage::private_file(destination)?;
        Ok(destination.to_owned())
    }

    fn attempt_paths(
        &self,
        operation: DiskRecoveryOperation,
        source: &Path,
    ) -> Result<AttemptPaths> {
        let directory = self.destinations.directory_for(source);
        crate::private_storage::private_dir(&directory).with_context(|| {
            format!(
                "could not create recovery directory {}",
                directory.display()
            )
        })?;
        let sequence = ATTEMPT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock is before the Unix epoch")?
            .as_nanos();
        let label = match operation {
            DiskRecoveryOperation::Inspect => "inspect",
            DiskRecoveryOperation::Preserve => "preserve",
            DiskRecoveryOperation::Recover => "recover",
        };
        let attempt = format!("{label}-{nanos}-{}-{sequence}", std::process::id());
        Ok(AttemptPaths {
            record: directory.join(format!("{attempt}.json")),
            copy: directory.join(format!("{attempt}.ext4")),
            pre_log: directory.join(format!("{attempt}-pre-fsck.log")),
            repair_log: directory.join(format!("{attempt}-repair.log")),
            post_log: directory.join(format!("{attempt}-post-fsck.log")),
        })
    }

    #[cfg(test)]
    fn new_for_test(e2fsck: PathBuf, destinations: RecoveryDestinationPolicy) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        validate_executable(&e2fsck, "test e2fsck")?;
        fs::create_dir_all(&destinations.root)?;
        let mut e2image = e2fsck.with_file_name("e2image");
        if !e2image.exists() {
            e2image = destinations.root.join("fixture-e2image");
            fs::write(
                &e2image,
                "#!/bin/bash\nif [[ $2 == -n ]]; then echo \"Limen metadata end: $(/usr/bin/stat -f %z \"$3\")\"; else exec /bin/cp \"$2\" \"$3\"; fi\n",
            )?;
            fs::set_permissions(&e2image, fs::Permissions::from_mode(0o755))?;
        }
        Ok(Self {
            e2fsck,
            // Unit fixtures use a tiny synthetic filesystem header. Real-ext4
            // integration tests exercise the actual bundled e2image.
            e2image,
            destinations,
            clone_program: PathBuf::from("/bin/cp"),
            fail_final_record: false,
        })
    }
}

#[derive(Debug)]
pub struct AsyncDiskRecovery {
    state: AsyncDiskRecoveryState,
    receiver: Option<Receiver<WorkerEvent>>,
}

impl Default for AsyncDiskRecovery {
    fn default() -> Self {
        Self {
            state: AsyncDiskRecoveryState::Idle,
            receiver: None,
        }
    }
}

impl AsyncDiskRecovery {
    #[must_use]
    pub fn state(&self) -> &AsyncDiskRecoveryState {
        &self.state
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.state.is_running()
    }

    /// Refuse a VM start while a recovery worker still owns the disk.
    ///
    /// # Errors
    ///
    /// Returns an error while recovery is active.
    pub fn ensure_vm_start_allowed(&mut self) -> Result<()> {
        self.poll();
        if self.is_active() {
            bail!("disk recovery is active; wait for it to finish before starting the VM");
        }
        Ok(())
    }

    /// Start one recovery worker. A second simultaneous attempt is refused.
    ///
    /// # Errors
    ///
    /// Returns an error if another recovery operation is still active.
    pub fn start(
        &mut self,
        service: Arc<DiskRecoveryService>,
        operation: DiskRecoveryOperation,
        target: VmDiskRecoveryTarget,
    ) -> Result<()> {
        self.poll();
        if self.is_active() {
            bail!("a disk recovery operation is already running");
        }
        let source = target.path().to_owned();
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        self.state = AsyncDiskRecoveryState::Running {
            operation,
            stage: DiskRecoveryStage::AcquiringLease,
        };
        thread::spawn(move || {
            let progress_sender = sender.clone();
            let result = service.run(operation, &target, move |stage| {
                let _ = progress_sender.send(WorkerEvent::Progress { operation, stage });
            });
            let event = match result {
                Ok(result) => WorkerEvent::Finished(Ok(result)),
                Err(error) => WorkerEvent::Finished(Err(WorkerFailure {
                    operation,
                    message: format!("{error:#}"),
                    source,
                })),
            };
            let _ = sender.send(event);
        });
        Ok(())
    }

    pub fn poll(&mut self) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok(WorkerEvent::Progress { operation, stage }) => {
                    self.state = AsyncDiskRecoveryState::Running { operation, stage };
                }
                Ok(WorkerEvent::Finished(Ok(result))) => {
                    self.state = AsyncDiskRecoveryState::Succeeded(result);
                    break;
                }
                Ok(WorkerEvent::Finished(Err(failure))) => {
                    self.state = AsyncDiskRecoveryState::Failed {
                        operation: failure.operation,
                        remains_quarantined: matches!(
                            disk_reuse_state(&failure.source),
                            Ok(DiskReuseState::Quarantined)
                        ),
                        message: failure.message,
                    };
                    break;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    if let AsyncDiskRecoveryState::Running { operation, stage } = self.state {
                        self.state = AsyncDiskRecoveryState::Interrupted { operation, stage };
                    }
                    break;
                }
            }
        }
        self.receiver = None;
    }
}

#[derive(Debug)]
enum WorkerEvent {
    Progress {
        operation: DiskRecoveryOperation,
        stage: DiskRecoveryStage,
    },
    Finished(std::result::Result<DiskRecoveryResult, WorkerFailure>),
}

#[derive(Debug)]
struct WorkerFailure {
    operation: DiskRecoveryOperation,
    message: String,
    source: PathBuf,
}

#[derive(Debug)]
struct AttemptPaths {
    record: PathBuf,
    copy: PathBuf,
    pre_log: PathBuf,
    repair_log: PathBuf,
    post_log: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
struct RecoveryRecord {
    schema_version: u32,
    operation: DiskRecoveryOperation,
    timestamp: u128,
    canonical_source_disk: PathBuf,
    original_quarantine_state: &'static str,
    recovery_copy_path: Option<PathBuf>,
    metadata_backup_path: Option<PathBuf>,
    record_path: PathBuf,
    pre_check_status: Option<i32>,
    pre_disk_verdict: Option<DiskVerdict>,
    pre_check_error: Option<String>,
    repair_ran: bool,
    repair_status: Option<i32>,
    post_check_status: Option<i32>,
    post_disk_verdict: Option<DiskVerdict>,
    quarantine_cleared: bool,
    outcome: String,
    failure_reason: Option<String>,
}

impl RecoveryRecord {
    fn new(operation: DiskRecoveryOperation, source: &Path, record_path: &Path) -> Result<Self> {
        Ok(Self {
            schema_version: RECOVERY_RECORD_SCHEMA_VERSION,
            operation,
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock is before the Unix epoch")?
                .as_millis(),
            canonical_source_disk: source.to_owned(),
            original_quarantine_state: "quarantined",
            recovery_copy_path: None,
            metadata_backup_path: None,
            record_path: record_path.to_owned(),
            pre_check_status: None,
            pre_disk_verdict: None,
            pre_check_error: None,
            repair_ran: false,
            repair_status: None,
            post_check_status: None,
            post_disk_verdict: None,
            quarantine_cleared: false,
            outcome: "started".to_owned(),
            failure_reason: None,
        })
    }
}

fn target_source(record: &RecoveryRecord) -> PathBuf {
    record.canonical_source_disk.clone()
}

fn precheck_repair_required(status: i32, clean: bool) -> Option<bool> {
    match status {
        0..=7 => Some(!clean),
        _ => None,
    }
}

fn operation_label(operation: DiskRecoveryOperation) -> &'static str {
    match operation {
        DiskRecoveryOperation::Inspect => "Disk check",
        DiskRecoveryOperation::Preserve => "Backup",
        DiskRecoveryOperation::Recover => "Repair",
    }
}

fn running_label(operation: DiskRecoveryOperation) -> &'static str {
    match operation {
        DiskRecoveryOperation::Inspect => "Checking the disk",
        DiskRecoveryOperation::Preserve => "Backing up",
        DiskRecoveryOperation::Recover => "Repairing",
    }
}

fn stage_label(stage: DiskRecoveryStage) -> &'static str {
    match stage {
        DiskRecoveryStage::AcquiringLease => "Getting ready",
        DiskRecoveryStage::InspectingFilesystem => "Looking for problems",
        DiskRecoveryStage::PersistingRecord => "Saving progress",
        DiskRecoveryStage::PreservingCopy => "Saving a backup copy first",
        DiskRecoveryStage::PreservingMetadata => "Backing up disk information",
        DiskRecoveryStage::RepairingFilesystem => "Fixing problems",
        DiskRecoveryStage::VerifyingFilesystem => "Checking the repair",
        DiskRecoveryStage::ClearingQuarantine => "Finishing up",
    }
}

fn repair_advice(repair_required: Option<bool>) -> &'static str {
    match repair_required {
        Some(true) => "Limen found problems. Choose Recover to repair the disk.",
        Some(false) => "No problems were found. Choose Recover to finish and start Limen again.",
        None => {
            "The check couldn’t tell whether the disk needs repair. Choose Recover to repair it."
        }
    }
}

fn require_existing_nonempty_disk(path: &Path) -> Result<()> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("could not inspect recovery disk {}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        bail!(
            "recovery disk is not a non-empty regular file: {}",
            path.display()
        );
    }
    Ok(())
}

fn validate_executable(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {label} at {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
        bail!(
            "{label} is not a non-empty regular file: {}",
            path.display()
        );
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        bail!("{label} is not executable: {}", path.display());
    }
    Ok(())
}

fn write_record(path: &Path, record: &RecoveryRecord) -> Result<()> {
    let parent = path
        .parent()
        .context("recovery record path has no parent")?;
    crate::private_storage::private_dir(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("record"),
        std::process::id()
    ));
    let encoded = serde_json::to_vec_pretty(record).context("could not encode recovery record")?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .with_context(|| format!("could not write recovery record {}", temporary.display()))?;
    file.write_all(&encoded)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temporary, path).with_context(|| {
        format!(
            "could not atomically install recovery record {}",
            path.display()
        )
    })?;
    Ok(())
}

fn write_process_log(path: &Path, output: &Output) -> Result<()> {
    let mut bytes = Vec::with_capacity(output.stdout.len() + output.stderr.len());
    bytes.extend_from_slice(&output.stdout);
    bytes.extend_from_slice(&output.stderr);
    fs::write(path, bytes).with_context(|| format!("could not write fsck log {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_state_recovery_disconnect_completes_without_claiming_disk_health() {
        let (sender, receiver) = mpsc::channel();
        let operation = DiskRecoveryOperation::Recover;
        let mut recovery = AsyncDiskRecovery {
            state: AsyncDiskRecoveryState::Running {
                operation,
                stage: DiskRecoveryStage::AcquiringLease,
            },
            receiver: Some(receiver),
        };
        recovery.poll();
        assert!(
            recovery.is_active(),
            "an empty live channel is still running"
        );
        sender
            .send(WorkerEvent::Progress {
                operation,
                stage: DiskRecoveryStage::RepairingFilesystem,
            })
            .unwrap();
        drop(sender);
        recovery.poll();
        assert!(!recovery.is_active());
        assert!(recovery.receiver.is_none());
        assert_eq!(
            recovery.state(),
            &AsyncDiskRecoveryState::Interrupted {
                operation,
                stage: DiskRecoveryStage::RepairingFilesystem,
            }
        );
        assert!(recovery.state().summary().contains("Check Disk again"));
    }

    #[test]
    fn visible_state_completed_recovery_survives_sender_disconnection() {
        let (sender, receiver) = mpsc::channel();
        let result = DiskRecoveryResult {
            operation: DiskRecoveryOperation::Inspect,
            source_disk: PathBuf::from("/synthetic/not-opened.ext4"),
            recovery_copy: None,
            metadata_backup: None,
            record_path: None,
            pre_check_status: Some(0),
            repair_required: Some(false),
            repair_ran: false,
            repair_status: None,
            post_check_status: None,
            quarantine_cleared: false,
            remains_quarantined: true,
        };
        sender
            .send(WorkerEvent::Finished(Ok(result.clone())))
            .unwrap();
        drop(sender);
        let mut recovery = AsyncDiskRecovery {
            state: AsyncDiskRecoveryState::Running {
                operation: DiskRecoveryOperation::Inspect,
                stage: DiskRecoveryStage::InspectingFilesystem,
            },
            receiver: Some(receiver),
        };
        recovery.poll();
        assert_eq!(recovery.state(), &AsyncDiskRecoveryState::Succeeded(result));
        assert!(recovery.receiver.is_none());
    }
    use crate::disk_recovery::VmDiskRecoveryTarget;
    use limen_disk_lease::{DiskAccess, DiskSession};
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    #[derive(Deserialize)]
    struct RealCase {
        name: String,
        commands: Vec<String>,
        clean: bool,
        status: i32,
    }

    #[test]
    fn real_ext4_verdict_and_native_recovery_share_python_fixtures() {
        let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/runtime/ext4-tools");
        if !runtime.join("dev-bin/mke2fs").is_file() {
            eprintln!("real ext4 fixtures unavailable; run scripts/build-ext4-tools-host");
            return;
        }
        let cases: Vec<RealCase> = serde_json::from_str(include_str!(
            "../../../tools/tests/fixtures/ext4_cases.json"
        ))
        .unwrap();
        for case in cases {
            let directory = tempdir().unwrap();
            let disk = directory.path().join(format!("{}.ext4", case.name));
            fs::File::create(&disk)
                .unwrap()
                .set_len(32 * 1024 * 1024)
                .unwrap();
            let formatted = Command::new(runtime.join("dev-bin/mke2fs"))
                .args(["-q", "-F", "-t", "ext4", "-O", "^metadata_csum"])
                .arg(&disk)
                .output()
                .unwrap();
            assert!(formatted.status.success());
            for command in case.commands {
                let changed = Command::new(runtime.join("dev-bin/debugfs"))
                    .args(["-w", "-R", &command])
                    .arg(&disk)
                    .output()
                    .unwrap();
                assert!(changed.status.success());
            }
            let before = fs::read(&disk).unwrap();
            quarantine(&disk);
            let service = DiskRecoveryService::new_for_test(
                runtime.join("bin/e2fsck"),
                RecoveryDestinationPolicy::app_owned(directory.path().join("recovery")).unwrap(),
            )
            .unwrap();
            let check = service.e2fsck_command(&disk, false).output().unwrap();
            assert_eq!(check.status.code(), Some(case.status), "{}", case.name);
            assert_eq!(
                disk_verdict(&disk, &check).clean,
                case.clean,
                "{}",
                case.name
            );
            assert_eq!(fs::read(&disk).unwrap(), before);
            let result = service
                .run(
                    DiskRecoveryOperation::Recover,
                    &VmDiskRecoveryTarget::new(disk.clone()),
                    |_| {},
                )
                .unwrap();
            assert_eq!(result.repair_ran, !case.clean, "{}", case.name);
            assert_eq!(
                &fs::read(result.metadata_backup.unwrap()).unwrap()[..4],
                b"QFI\xfb"
            );
            assert!(result.recovery_copy.is_none());
            assert!(result.quarantine_cleared);
            assert!(
                disk_verdict(
                    &disk,
                    &service.e2fsck_command(&disk, false).output().unwrap()
                )
                .clean
            );
        }
    }

    #[test]
    fn status_zero_with_dirty_superblock_never_clears_quarantine() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let mut bytes = fs::read(&disk).unwrap();
        bytes[1120..1124].copy_from_slice(&4_u32.to_le_bytes());
        fs::write(&disk, bytes).unwrap();
        let result = service(directory.path(), &[0, 0, 0]).run(
            DiskRecoveryOperation::Recover,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("counter"))
                .unwrap()
                .trim(),
            "3"
        );
    }

    fn quarantine(path: &Path) {
        let mut session = DiskSession::acquire(path, DiskAccess::Writable).unwrap();
        session.activate_mutable().unwrap();
        session.finish_uncertain();
    }

    fn scripted_checker(directory: &Path, statuses: &[i32]) -> PathBuf {
        let path = directory.join("e2fsck");
        let counter = directory.join("counter");
        let statuses = statuses
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        let contract: VerdictContract =
            serde_json::from_str(include_str!("../../../tools/ext4_verdict.json")).unwrap();
        let transcript = format!(
            "{}\nfixture: 12/8192 files (0.0% non-contiguous), 6970/32768 blocks",
            contract.passes.join("\n")
        );
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nset -- {statuses}\nn=0\n[ -f '{}' ] && n=$(cat '{}')\nn=$((n+1))\necho $n > '{}'\neval status=\\${{$n}}\nprintf '%s\\n' '{transcript}'\nexit $status\n",
                counter.display(), counter.display(), counter.display()
            ),
        )
        .unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn service(root: &Path, statuses: &[i32]) -> DiskRecoveryService {
        let checker = scripted_checker(root, statuses);
        DiskRecoveryService::new_for_test(
            checker,
            RecoveryDestinationPolicy::app_owned(root.join("recovery")).unwrap(),
        )
        .unwrap()
    }

    fn disk(root: &Path) -> PathBuf {
        let disk = root.join("runtime.ext4");
        let mut bytes = vec![0_u8; 4096];
        bytes[1080..1082].copy_from_slice(&0xef53_u16.to_le_bytes());
        bytes[1082..1084].copy_from_slice(&1_u16.to_le_bytes());
        fs::write(&disk, bytes).unwrap();
        quarantine(&disk);
        disk
    }

    #[test]
    fn quarantined_clean_disk_preserves_skips_write_repair_and_clears() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let result = service(directory.path(), &[0, 0])
            .run(
                DiskRecoveryOperation::Recover,
                &VmDiskRecoveryTarget::new(disk.clone()),
                |_| {},
            )
            .unwrap();
        assert!(!result.repair_ran);
        assert_eq!(result.post_check_status, Some(0));
        assert!(result.metadata_backup.as_ref().unwrap().is_file());
        assert!(result.recovery_copy.is_none());
        assert!(!result.remains_quarantined);
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);

        let record_path = result.record_path.as_ref().unwrap();
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(record_path).unwrap()).unwrap();
        assert_eq!(record["schema_version"], RECOVERY_RECORD_SCHEMA_VERSION);
        assert_eq!(record["operation"], "recover");
        assert!(record["timestamp"].as_u64().is_some());
        let canonical_disk = fs::canonicalize(&disk).unwrap();
        assert_eq!(
            record["canonical_source_disk"].as_str(),
            Some(canonical_disk.to_str().unwrap())
        );
        assert_eq!(record["original_quarantine_state"], "quarantined");
        assert_eq!(
            record["metadata_backup_path"],
            result
                .metadata_backup
                .as_ref()
                .unwrap()
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(
            record["record_path"].as_str(),
            Some(record_path.to_str().unwrap())
        );
        assert_eq!(record["pre_check_status"], 0);
        assert_eq!(record["pre_check_error"], serde_json::Value::Null);
        assert_eq!(record["repair_ran"], false);
        assert_eq!(record["repair_status"], serde_json::Value::Null);
        assert_eq!(record["post_check_status"], 0);
        assert_eq!(record["quarantine_cleared"], true);
        assert_eq!(record["outcome"], "recovered");
        assert_eq!(record["failure_reason"], serde_json::Value::Null);
    }

    #[test]
    fn repair_status_one_and_two_both_reach_final_verification() {
        for repair_status in [1, 2] {
            let directory = tempdir().unwrap();
            let disk = disk(directory.path());
            let result = service(directory.path(), &[4, repair_status, 0])
                .run(
                    DiskRecoveryOperation::Recover,
                    &VmDiskRecoveryTarget::new(disk),
                    |_| {},
                )
                .unwrap();
            assert!(result.repair_ran);
            assert_eq!(result.repair_status, Some(repair_status));
            assert_eq!(result.post_check_status, Some(0));
        }
    }

    #[test]
    fn repair_status_four_or_eight_fails_and_retains_quarantine() {
        for repair_status in [4, 8] {
            let directory = tempdir().unwrap();
            let disk = disk(directory.path());
            let result = service(directory.path(), &[4, repair_status]).run(
                DiskRecoveryOperation::Recover,
                &VmDiskRecoveryTarget::new(disk.clone()),
                |_| {},
            );
            assert!(result.is_err());
            assert_eq!(
                disk_reuse_state(&disk).unwrap(),
                DiskReuseState::Quarantined
            );
        }
    }

    #[test]
    fn final_postcheck_failure_retains_quarantine() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let result = service(directory.path(), &[4, 1, 4]).run(
            DiskRecoveryOperation::Recover,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn operational_precheck_failure_never_starts_repair() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let result = service(directory.path(), &[8]).run(
            DiskRecoveryOperation::Recover,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn identity_replacement_after_preservation_fails_closed() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let mut replaced = false;
        let result = service(directory.path(), &[4]).run(
            DiskRecoveryOperation::Recover,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |stage| {
                if stage == DiskRecoveryStage::RepairingFilesystem && !replaced {
                    let old = disk.with_extension("old");
                    fs::rename(&disk, old).unwrap();
                    fs::write(&disk, vec![9_u8; 4096]).unwrap();
                    replaced = true;
                }
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn preservation_failure_never_invokes_repair() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let checker = scripted_checker(directory.path(), &[4, 0]);
        let mut service = DiskRecoveryService::new_for_test(
            checker,
            RecoveryDestinationPolicy::app_owned(directory.path().join("recovery")).unwrap(),
        )
        .unwrap();
        service.e2image = directory.path().join("missing-e2image");
        let result = service.run(
            DiskRecoveryOperation::Recover,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(directory.path().join("counter"))
                .unwrap()
                .trim(),
            "1"
        );
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn final_record_failure_restores_quarantine() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let mut service = service(directory.path(), &[0, 0]);
        service.fail_final_record = true;
        let result = service.run(
            DiskRecoveryOperation::Recover,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn async_boundary_refuses_simultaneous_attempts() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let service = Arc::new(service(directory.path(), &[0]));
        let mut async_recovery = AsyncDiskRecovery::default();
        async_recovery
            .start(
                service.clone(),
                DiskRecoveryOperation::Inspect,
                VmDiskRecoveryTarget::new(disk.clone()),
            )
            .unwrap();
        assert!(
            async_recovery
                .start(
                    service,
                    DiskRecoveryOperation::Inspect,
                    VmDiskRecoveryTarget::new(disk),
                )
                .is_err()
        );
    }

    #[test]
    fn live_owner_refuses_native_recovery() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        fs::write(&disk, vec![7_u8; 4096]).unwrap();
        let mut owner = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        owner.activate_mutable().unwrap();
        let result = service(directory.path(), &[0]).run(
            DiskRecoveryOperation::Inspect,
            &VmDiskRecoveryTarget::new(disk.clone()),
            |_| {},
        );
        assert!(result.is_err());
        owner.finish_uncertain();
    }

    #[test]
    fn hard_link_identity_refuses_native_recovery() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        fs::hard_link(&disk, directory.path().join("alias.ext4")).unwrap();
        let result = service(directory.path(), &[0]).run(
            DiskRecoveryOperation::Inspect,
            &VmDiskRecoveryTarget::new(disk),
            |_| {},
        );
        assert!(result.is_err());
    }

    #[test]
    fn active_async_recovery_blocks_vm_start_gate() {
        let directory = tempdir().unwrap();
        let disk = disk(directory.path());
        let service = Arc::new(service(directory.path(), &[0]));
        let mut async_recovery = AsyncDiskRecovery::default();
        async_recovery
            .start(
                service,
                DiskRecoveryOperation::Inspect,
                VmDiskRecoveryTarget::new(disk),
            )
            .unwrap();
        assert!(async_recovery.ensure_vm_start_allowed().is_err());
    }

    #[test]
    fn async_state_drives_success_and_failure_ui_summaries() {
        use std::{thread, time::Duration};

        let success_directory = tempdir().unwrap();
        let success_disk = disk(success_directory.path());
        let mut successful = AsyncDiskRecovery::default();
        successful
            .start(
                Arc::new(service(success_directory.path(), &[0])),
                DiskRecoveryOperation::Inspect,
                VmDiskRecoveryTarget::new(success_disk),
            )
            .unwrap();
        for _ in 0..100 {
            successful.poll();
            if !successful.is_active() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            successful.state(),
            AsyncDiskRecoveryState::Succeeded(_)
        ));
        assert!(successful.state().summary().contains("Disk check finished"));

        let failure_directory = tempdir().unwrap();
        let failure_disk = disk(failure_directory.path());
        let mut failed = AsyncDiskRecovery::default();
        failed
            .start(
                Arc::new(service(failure_directory.path(), &[8])),
                DiskRecoveryOperation::Recover,
                VmDiskRecoveryTarget::new(failure_disk),
            )
            .unwrap();
        for _ in 0..100 {
            failed.poll();
            if !failed.is_active() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            failed.state(),
            AsyncDiskRecoveryState::Failed { .. }
        ));
        let summary = failed.state().summary();
        assert!(summary.contains("Repair failed"));
        assert!(summary.contains("still needs a repair"));
    }
}
