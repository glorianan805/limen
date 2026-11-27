//! Versioned Linux runtime installation outside the signed macOS app bundle.
//!
//! Host executables and dylibs remain inside `Limen.app`. The Linux kernel,
//! initrd, and immutable guest seed are distributed as one separately versioned
//! package, downloaded into Caches and atomically installed into Application
//! Support. Personal machine disks are never stored in this runtime tree.

use crate::{
    archive_tool::tar_command,
    setup_control::{SetupControl, SetupProgress},
    storage_capacity::{DOWNLOAD_MARGIN_BYTES, INSTALL_MARGIN_BYTES, require_available_bytes},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Output},
};

const RUNTIME_FORMAT_VERSION: u32 = 1;
const MANIFEST_NAME: &str = "manifest.json";
const RECEIPT_NAME: &str = ".limen-runtime-receipt.json";
const KERNEL_PATH: &str = "kernel/Image";
const INITRD_PATH: &str = "initrd/initramfs-limen";
const GUEST_SEED_PATH: &str = "guest-seed/runtime-root.ext4.tar.zst";
const NOTICES_PATH: &str = "third-party/notices.json";
const MAX_NOTICES_BYTES: u64 = 16 * 1024 * 1024;
/// Upper bound on a runtime package's expanded member bytes. The package holds
/// a kernel, initrd, notices and the still-compressed guest seed (about 1 GB
/// in Runtime 5); the manifest's exact sizes are only checked after extraction.
const MAX_EXPANDED_PACKAGE_BYTES: u64 = 8 * 1024 * 1024 * 1024;

#[path = "runtime_delta.rs"]
mod delta;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDelta {
    pub from_package_sha256: String,
    pub from_seed_sha256: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub workspace_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<RuntimePart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeRequirement {
    pub format_version: u32,
    pub runtime_version: String,
    pub package_url: String,
    pub package_sha256: String,
    pub package_size: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub package_parts: Vec<RuntimePart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_delta: Option<RuntimeDelta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePart {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

impl RuntimeRequirement {
    /// Load the small requirement record shipped in the signed app bundle.
    ///
    /// # Errors
    /// Returns an error for malformed or unsupported requirements.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)
            .with_context(|| format!("could not read runtime requirement {}", path.display()))?;
        let requirement: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid runtime requirement {}", path.display()))?;
        requirement.validate()?;
        Ok(requirement)
    }

    /// Prefer the signed bundle's optional package, retaining its pinned hash.
    /// Package verification still runs in the installation worker before extraction.
    ///
    /// # Errors
    /// Returns an error for invalid requirements or a nonregular embedded package.
    pub fn load_bundle(path: &Path) -> Result<Self> {
        let mut requirement = Self::load(path)?;
        let resources = path
            .parent()
            .and_then(Path::parent)
            .context("runtime requirement has no Resources directory")?;
        let package = resources.join("runtime-package.tar.zst");
        match fs::symlink_metadata(&package) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    bail!("embedded runtime package is not a regular file");
                }
                let absolute = package.canonicalize()?;
                let value = absolute
                    .to_str()
                    .context("embedded package path is not UTF-8")?;
                let mut url = String::from("file://");
                for byte in value.bytes() {
                    if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                        url.push(char::from(byte));
                    } else {
                        use std::fmt::Write;
                        write!(&mut url, "%{byte:02X}")?;
                    }
                }
                requirement.package_url = url;
                requirement.package_parts.clear();
                requirement.package_delta = None;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(requirement)
    }

    fn validate(&self) -> Result<()> {
        if self.format_version != RUNTIME_FORMAT_VERSION {
            bail!(
                "unsupported Limen runtime requirement format {}",
                self.format_version
            );
        }
        validate_version(&self.runtime_version)?;
        validate_sha256(&self.package_sha256)?;
        if let Some(delta) = &self.package_delta {
            validate_sha256(&delta.from_package_sha256)?;
            validate_sha256(&delta.from_seed_sha256)?;
            if self.runtime_version != "5"
                || delta.size >= self.package_size
                || delta.workspace_bytes == 0
                || delta.workspace_bytes > 256 * 1024_u64.pow(3)
                || delta.sha256.get(..16) == self.package_sha256.get(..16)
            {
                bail!("invalid runtime delta bounds or identity");
            }
            delta
                .download_requirement(&self.runtime_version)
                .validate()?;
        }
        if self.package_size == 0 {
            bail!("runtime package size must be non-zero");
        }
        if !self.package_parts.is_empty() {
            let mut total = 0_u64;
            if self.package_parts.len() > 128 {
                bail!("runtime has too many download parts");
            }
            for part in &self.package_parts {
                validate_sha256(&part.sha256)?;
                if part.size == 0
                    || !(part.url.starts_with("https://") || part.url.starts_with("file://"))
                {
                    bail!("invalid runtime download part");
                }
                total = total
                    .checked_add(part.size)
                    .context("runtime part sizes overflow")?;
            }
            if total != self.package_size {
                bail!("runtime part sizes do not match package size");
            }
        }
        if !(self.package_url.starts_with("https://") || self.package_url.starts_with("file://")) {
            bail!("runtime package URL must use https:// or file://");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RuntimeFileRecord {
    path: String,
    sha256: String,
    size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RuntimeManifest {
    format_version: u32,
    runtime_version: String,
    #[serde(deserialize_with = "deserialize_runtime_files")]
    files: BTreeMap<String, RuntimeFileRecord>,
}

fn deserialize_runtime_files<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, RuntimeFileRecord>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct UniqueFiles;
    impl<'de> serde::de::Visitor<'de> for UniqueFiles {
        type Value = BTreeMap<String, RuntimeFileRecord>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("unique runtime file records")
        }

        fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
        where
            M: serde::de::MapAccess<'de>,
        {
            let mut files = BTreeMap::new();
            while let Some((key, record)) = map.next_entry::<String, RuntimeFileRecord>()? {
                if files.insert(key.clone(), record).is_some() {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate runtime file record {key}"
                    )));
                }
            }
            Ok(files)
        }
    }
    deserializer.deserialize_map(UniqueFiles)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RuntimeReceipt {
    format_version: u32,
    runtime_version: String,
    package_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeResources {
    root: PathBuf,
    version: String,
}

impl RuntimeResources {
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn kernel(&self) -> PathBuf {
        self.root.join(KERNEL_PATH)
    }

    #[must_use]
    pub fn initrd(&self) -> PathBuf {
        self.root.join(INITRD_PATH)
    }

    #[must_use]
    pub fn guest_seed(&self) -> PathBuf {
        self.root.join(GUEST_SEED_PATH)
    }

    /// Original third-party notice payload, absent in older runtime packages.
    #[must_use]
    pub fn third_party_notices(&self) -> Option<PathBuf> {
        let path = self.root.join(NOTICES_PATH);
        path.is_file().then_some(path)
    }

    /// Hash of the seed from the verified installed manifest.
    ///
    /// # Errors
    /// Rejects an invalid manifest or missing seed record.
    pub fn guest_seed_sha256(&self) -> Result<String> {
        let manifest: RuntimeManifest =
            serde_json::from_slice(&fs::read(self.root.join(MANIFEST_NAME))?)?;
        let seed = manifest
            .files
            .get("guest_seed")
            .context("runtime has no seed identity")?;
        validate_sha256(&seed.sha256)?;
        Ok(seed.sha256.clone())
    }

    #[cfg(test)]
    pub(crate) fn from_test_root(root: PathBuf, version: &str) -> Self {
        Self {
            root,
            version: version.to_owned(),
        }
    }
}

/// Optional retention failures after the selected machine passed validation.
#[derive(Debug, Default)]
pub struct StorageMaintenance {
    pub warnings: Vec<String>,
}

impl StorageMaintenance {
    fn attempt<T>(&mut self, operation: &str, result: Result<T>) {
        if let Err(error) = result {
            self.warnings.push(format!("{operation}: {error:#}"));
        }
    }
}

/// Owns downloaded runtime packages and installed immutable runtime versions.
#[derive(Debug, Clone)]
pub struct RuntimeStore {
    root: PathBuf,
    cache: PathBuf,
    requirement: RuntimeRequirement,
}

impl RuntimeStore {
    /// Create a runtime store below validated, absolute app-owned roots.
    ///
    /// # Errors
    /// Returns an error for relative roots or an invalid requirement.
    pub fn new(
        application_support: &Path,
        cache_root: &Path,
        requirement: RuntimeRequirement,
    ) -> Result<Self> {
        if !application_support.is_absolute() || !cache_root.is_absolute() {
            bail!("Limen runtime storage roots must be absolute");
        }
        requirement.validate()?;
        Ok(Self {
            root: application_support.join("runtime"),
            cache: cache_root.join("runtime-downloads"),
            requirement,
        })
    }

    #[must_use]
    pub fn required_version(&self) -> &str {
        &self.requirement.runtime_version
    }

    #[must_use]
    pub fn installed_path(&self) -> PathBuf {
        // Runtime 5 updates preserve immutable packages side by side. Older
        // runtime versions retain their existing version-only contract.
        self.root.join(if self.requirement.runtime_version == "5" {
            format!("5-{}", self.requirement.package_sha256)
        } else {
            self.requirement.runtime_version.clone()
        })
    }

    /// Resolve the required runtime if it was already installed and verified.
    ///
    /// # Errors
    /// Returns an error if an installed runtime exists but is incomplete or does
    /// not match the receipt created from this app's pinned package.
    pub fn installed(&self) -> Result<Option<RuntimeResources>> {
        let root = self.installed_path();
        match fs::symlink_metadata(&root) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not inspect installed runtime {}", root.display())
                });
            }
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                bail!(
                    "installed runtime is not a real directory: {}",
                    root.display()
                );
            }
            Ok(_) => {}
        }
        validate_installed_runtime(&root, &self.requirement)?;
        Ok(Some(RuntimeResources {
            root,
            version: self.requirement.runtime_version.clone(),
        }))
    }

    /// Retire complete installed runtime generations that are neither required
    /// by this build nor referenced by the personal machine.
    ///
    /// Unknown, malformed, symlinked, or incomplete entries are preserved for
    /// explicit inspection instead of being treated as disposable cache.
    ///
    /// # Errors
    /// Returns an error only when enumerating or removing a verified,
    /// unreferenced generation fails.
    #[cfg(test)]
    fn prune_unreferenced_versions(
        &self,
        machine_runtime_version: Option<&str>,
    ) -> Result<Vec<String>> {
        let metadata = match fs::symlink_metadata(&self.root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not inspect runtime root {}", self.root.display())
                });
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!(
                "runtime root is not a real directory: {}",
                self.root.display()
            );
        }

        let mut retired = Vec::new();
        for entry in fs::read_dir(&self.root)
            .with_context(|| format!("could not enumerate runtime root {}", self.root.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            let Some(version) = name.to_str() else {
                continue;
            };
            if validate_version(version).is_err()
                || version == self.requirement.runtime_version
                || machine_runtime_version == Some(version)
            {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            if validate_retirable_runtime(&path, version).is_err() {
                continue;
            }
            fs::remove_dir_all(&path).with_context(|| {
                format!("could not retire unreferenced runtime {}", path.display())
            })?;
            retired.push(version.to_owned());
        }
        if !retired.is_empty() {
            File::open(&self.root)?
                .sync_all()
                .context("could not sync runtime retention changes")?;
        }
        retired.sort();
        Ok(retired)
    }

    /// Retire immutable build-hash packages after their last disk/backup record
    /// is removed. The current app package and every referenced seed survive.
    /// # Errors
    /// Rejects ambiguous machine records, pending updates and filesystem errors.
    pub fn prune_machine_payloads(
        &self,
        disks: &crate::disk_store::DiskStore,
    ) -> Result<Vec<String>> {
        let _lease = limen_disk_lease::DiskSession::acquire(
            &disks.default_disk_path(),
            limen_disk_lease::DiskAccess::ReadOnly,
        )?;
        self.check_cleanup_state(disks)?;
        self.prune_payloads_locked(disks)
    }

    fn check_cleanup_state(&self, disks: &crate::disk_store::DiskStore) -> Result<()> {
        crate::storage_retention::real_path(disks.data_root())?;
        crate::storage_retention::real_path(&disks.default_machine_record_path())?;
        crate::storage_retention::real_path(&self.root)?;
        if matches!(
            disks.inspect_default_disk(),
            crate::disk_store::DefaultDiskFileState::Invalid { .. }
                | crate::disk_store::DefaultDiskFileState::InspectionError { .. }
        ) {
            bail!("Limen can’t clean up storage until its disk problem is fixed.");
        }
        if crate::runtime_migration::has_pending_update(disks) {
            bail!("Finish the interrupted update before cleaning up storage.");
        }
        if limen_disk_lease::disk_reuse_state(&disks.default_disk_path())?
            != limen_disk_lease::DiskReuseState::Reusable
        {
            bail!("Repair Limen’s disk before cleaning up storage.");
        }
        Ok(())
    }

    /// Reclaim reproducible app data and log optional retention warnings.
    /// # Errors
    /// Busy, quarantined, pending or ambiguous machines remain hard failures.
    pub fn maintain_storage(&self, disks: &crate::disk_store::DiskStore) -> Result<()> {
        for warning in self.maintain_storage_with_warnings(disks)?.warnings {
            eprintln!("Limen storage warning: {warning}");
        }
        Ok(())
    }

    /// Validate and bind the selected runtime before optional retention.
    /// One exclusive lease covers both phases. Cleanup failures are retryable
    /// warnings; they cannot turn a successfully prepared machine into failure.
    /// # Errors
    /// Required disk state, reference and runtime identity checks still fail.
    pub fn maintain_storage_with_warnings(
        &self,
        disks: &crate::disk_store::DiskStore,
    ) -> Result<StorageMaintenance> {
        let _lease = limen_disk_lease::DiskSession::acquire(
            &disks.default_disk_path(),
            limen_disk_lease::DiskAccess::ReadOnly,
        )?;
        self.check_cleanup_state(disks)?;
        // Validate every reference before removing even unrelated staging.
        disks.runtime_references()?;
        if let Some(runtime) = self.installed()? {
            disks.bind_runtime_package(&self.requirement, &runtime.guest_seed_sha256()?)?;
        }
        let references = disks.runtime_references()?;
        let machine_record = disks.default_machine_record_path();
        let machine_parent = machine_record.parent().context("machine has no parent")?;
        let mut maintenance = StorageMaintenance::default();
        maintenance.attempt(
            "Leftover update files",
            crate::storage_retention::abandoned_update(
                &machine_record.with_file_name("runtime-update"),
            ),
        );
        maintenance.attempt(
            "Leftover setup files",
            crate::storage_retention::seed_staging(machine_parent),
        );
        maintenance.attempt("Older Limen versions", self.prune_payloads_locked(disks));
        maintenance.attempt("Old downloads", self.prune_downloads());
        maintenance.attempt(
            "Windows component downloads",
            crate::storage_retention::dependency_downloads(
                &disks
                    .default_disk_path()
                    .with_file_name("dependency-downloads"),
            ),
        );
        maintenance.attempt(
            "Game logs",
            crate::storage_retention::game_logs(&crate::vm_service::game_logs_dir(
                &disks.default_disk_path(),
            )),
        );
        maintenance.attempt(
            "Session logs",
            crate::session_log::prune_sessions(&disks.session_logs_root()),
        );
        // Retention cannot downgrade a changed reference or recovery state to
        // a warning, even if a cleanup operation failed at the same time.
        self.check_cleanup_state(disks)?;
        self.installed()?;
        if disks.runtime_references()? != references {
            bail!("machine references changed during runtime cleanup");
        }
        Ok(maintenance)
    }

    fn prune_payloads_locked(&self, disks: &crate::disk_store::DiskStore) -> Result<Vec<String>> {
        let references = disks.runtime_references()?;
        if !self.root.try_exists()? {
            return Ok(Vec::new());
        }
        let mut retired = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if path == self.installed_path() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(".install-") {
                if name
                    .strip_prefix(".install-")
                    .is_some_and(|s| s.len() == 6 && s.bytes().all(|c| c.is_ascii_alphanumeric()))
                    && runtime_tree_known(&path).is_ok()
                    && fs::read(path.join(".limen-install-staging")).is_ok_and(|v| v == b"1\n")
                {
                    crate::storage_retention::remove(&path)?;
                    retired.push(name.into());
                }
                continue;
            }
            let version = if let Some(hash) = name.strip_prefix("5-") {
                if validate_sha256(hash).is_err() {
                    continue;
                }
                "5"
            } else {
                name
            };
            if validate_version(version).is_err() {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                continue;
            }
            // Unknown or modified directories aren't ours to remove.
            if validate_retirable_runtime(&path, version).is_err() {
                continue;
            }
            let resources = RuntimeResources {
                root: path.clone(),
                version: version.into(),
            };
            let seed = resources.guest_seed_sha256()?;
            let receipt: RuntimeReceipt =
                serde_json::from_slice(&fs::read(path.join(RECEIPT_NAME))?)?;
            if references.iter().any(|r| {
                r.version == version
                    && r.seed.as_ref().is_none_or(|s| s == &seed)
                    && r.package
                        .as_ref()
                        .is_none_or(|p| p == &receipt.package_sha256)
            }) {
                continue;
            }
            if disks.runtime_references()? != references {
                bail!("machine references changed during runtime cleanup");
            }
            crate::storage_retention::remove(&path)?;
            retired.push(name.into());
        }
        if !retired.is_empty() {
            File::open(&self.root)?.sync_all()?;
        }
        retired.sort();
        Ok(retired)
    }

    fn prune_downloads(&self) -> Result<()> {
        crate::storage_retention::real_path(&self.cache)?;
        if !self.cache.try_exists()? {
            return Ok(());
        }
        let mut current = BTreeSet::from([format!(
            "LimenRuntime-{}-{}.tar.zst",
            self.requirement.runtime_version,
            &self.requirement.package_sha256[..16]
        )]);
        current.extend(self.requirement.package_parts.iter().map(|part| {
            format!(
                "LimenRuntimePart-{}-{}.tar.zst",
                self.requirement.runtime_version,
                &part.sha256[..16]
            )
        }));
        if let Some(delta) = &self.requirement.package_delta {
            current.insert(format!(
                "LimenRuntime-{}-{}.tar.zst",
                self.required_version(),
                &delta.sha256[..16]
            ));
            current.extend(delta.parts.iter().map(|part| {
                format!(
                    "LimenRuntimePart-{}-{}.tar.zst",
                    self.required_version(),
                    &part.sha256[..16]
                )
            }));
        }
        let installed = self.installed()?.is_some();
        for entry in fs::read_dir(&self.cache)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let base = name.strip_suffix(".partial").unwrap_or(name);
            let recognized = base
                .strip_prefix("LimenRuntime-")
                .or_else(|| base.strip_prefix("LimenRuntimePart-"))
                .and_then(|s| s.strip_suffix(".tar.zst"))
                .and_then(|s| s.rsplit_once('-'))
                .is_some_and(|(v, h)| {
                    validate_version(v).is_ok()
                        && h.len() == 16
                        && h.bytes().all(|b| b.is_ascii_hexdigit())
                });
            if recognized && entry.file_type()?.is_file() && (!current.contains(base) || installed)
            {
                crate::storage_retention::remove(&entry.path())?;
            }
        }
        Ok(())
    }

    /// Ensure the pinned runtime package is cached, verified, and installed.
    ///
    /// This function performs blocking network/disk I/O and is intended for the
    /// app's existing background preparation worker, never the `AppKit` main thread.
    ///
    /// # Errors
    /// Returns an error without publishing a partial runtime when download,
    /// integrity verification, extraction, or validation fails.
    pub fn ensure_installed(&self) -> Result<RuntimeResources> {
        self.ensure_installed_with_control(&SetupControl::default())
    }

    /// Install with cancellable worker-owned I/O and actual download progress.
    ///
    /// # Errors
    /// Returns an error on cancellation or any failed download/install check.
    /// Cancellation never removes an already installed runtime or personal disk.
    pub fn ensure_installed_with_control(
        &self,
        control: &SetupControl,
    ) -> Result<RuntimeResources> {
        control.check_cancelled()?;
        if let Some(runtime) = self.installed()? {
            return Ok(runtime);
        }
        if let Some(runtime) = self.try_delta(control)? {
            return Ok(runtime);
        }
        let package = self.ensure_cached_package(control)?;
        let runtime = self.install_package(&package, control)?;
        // The package is staging, not user state. Keeping another compressed
        // copy after an atomic install only wastes disk space and makes Caches
        // look like persistent VM storage. A later reinstall can re-download
        // the package from the pinned URL.
        match crate::storage_retention::remove(&package) {
            Ok(()) => {}
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
            Err(error) => eprintln!(
                "could not remove installed Limen runtime download {}: {error}",
                package.display()
            ),
        }
        Ok(runtime)
    }

    fn ensure_cached_package(&self, control: &SetupControl) -> Result<PathBuf> {
        fs::create_dir_all(&self.cache)
            .with_context(|| format!("could not create runtime cache {}", self.cache.display()))?;
        let short_hash = &self.requirement.package_sha256[..16];
        let destination = self.cache.join(format!(
            "LimenRuntime-{}-{short_hash}.tar.zst",
            self.requirement.runtime_version
        ));
        if destination.exists() {
            if verify_package_with_control(&destination, &self.requirement, control).is_ok() {
                return Ok(destination);
            }
            control.check_cancelled()?;
            fs::remove_file(&destination).with_context(|| {
                format!(
                    "could not discard invalid cached runtime {}",
                    destination.display()
                )
            })?;
        }

        let partial = self.cache.join(format!(
            "LimenRuntime-{}-{short_hash}.tar.zst.partial",
            self.requirement.runtime_version
        ));
        self.prepare_partial_download(&partial, control)?;
        if verify_package_with_control(&partial, &self.requirement, control).is_err() {
            control.check_cancelled()?;
            self.download_partial(&partial, control)?;
        }
        control.set_progress(SetupProgress::Verifying);
        if let Err(error) = verify_package_with_control(&partial, &self.requirement, control) {
            control.check_cancelled()?;
            let _ = fs::remove_file(&partial);
            return Err(error)
                .context("The download was damaged or incomplete. Check your internet connection and try again.");
        }
        self.publish_cached_package(&partial, &destination)?;
        Ok(destination)
    }

    fn prepare_partial_download(&self, partial: &Path, control: &SetupControl) -> Result<()> {
        control.check_cancelled()?;
        match fs::symlink_metadata(partial) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                bail!(
                    "runtime partial download is not a regular file: {}",
                    partial.display()
                );
            }
            Ok(metadata) if metadata.len() > self.requirement.package_size => {
                fs::remove_file(partial).with_context(|| {
                    format!(
                        "could not discard oversized runtime partial {}",
                        partial.display()
                    )
                })?;
            }
            Ok(metadata) if metadata.len() == self.requirement.package_size => {
                if verify_package_with_control(partial, &self.requirement, control).is_err() {
                    control.check_cancelled()?;
                    fs::remove_file(partial).with_context(|| {
                        format!(
                            "could not discard invalid runtime partial {}",
                            partial.display()
                        )
                    })?;
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                File::create(partial).with_context(|| {
                    format!("could not create runtime partial {}", partial.display())
                })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not inspect runtime partial {}", partial.display())
                });
            }
        }

        if !partial.exists() {
            File::create(partial).with_context(|| {
                format!("could not create runtime partial {}", partial.display())
            })?;
        }
        Ok(())
    }

    fn download_partial(&self, partial: &Path, control: &SetupControl) -> Result<()> {
        if !self.requirement.package_parts.is_empty() {
            return self.download_parts(partial, control);
        }
        self.download_partial_with(partial, control, |command| {
            control.run(command, Some((partial, self.requirement.package_size)))
        })
    }

    fn download_parts(&self, partial: &Path, control: &SetupControl) -> Result<()> {
        let mut completed = 0_u64;
        // Bounded prefetch keeps cancellation/reaping under SetupControl. A
        // repeated content hash uses the serial path to avoid concurrent writers.
        let unique = self
            .requirement
            .package_parts
            .iter()
            .map(|p| &p.sha256[..16])
            .collect::<BTreeSet<_>>()
            .len()
            == self.requirement.package_parts.len();
        for (index, part) in self.requirement.package_parts.iter().enumerate() {
            let end = completed + part.size;
            if fs::metadata(partial)?.len() >= end {
                completed = end;
                continue;
            }
            // A crash while appending leaves an incomplete part. Keep complete
            // parts and resume the separate, verified chunk instead.
            File::options()
                .write(true)
                .open(partial)?
                .set_len(completed)?;
            if unique && index % 4 == 0 {
                self.prefetch_parts(index, completed, control)?;
            }
            let requirement = RuntimeRequirement {
                format_version: RUNTIME_FORMAT_VERSION,
                runtime_version: self.requirement.runtime_version.clone(),
                package_url: part.url.clone(),
                package_sha256: part.sha256.clone(),
                package_size: part.size,
                package_parts: Vec::new(),
                package_delta: None,
            };
            let store = Self {
                requirement,
                root: self.root.clone(),
                cache: self.cache.clone(),
            };
            let chunk = self.cache.join(format!(
                "LimenRuntimePart-{}-{}.tar.zst.partial",
                store.required_version(),
                &part.sha256[..16]
            ));
            store.prepare_partial_download(&chunk, control)?;
            if verify_package_with_control(&chunk, &store.requirement, control).is_err() {
                store.download_partial_with(&chunk, control, |command| {
                    control.run_download_part(
                        command,
                        &chunk,
                        completed,
                        self.requirement.package_size,
                        &[],
                    )
                })?;
            }
            if let Err(error) = verify_package_with_control(&chunk, &store.requirement, control) {
                control.check_cancelled()?;
                fs::remove_file(&chunk)?;
                return Err(error).context("runtime download part failed verification");
            }
            require_available_bytes(
                &self.cache,
                part.size.saturating_add(DOWNLOAD_MARGIN_BYTES),
                "download Limen",
            )?;
            let mut source = File::open(&chunk)?;
            let mut destination = File::options().append(true).open(partial)?;
            let mut buffer = vec![0_u8; 1024 * 1024];
            loop {
                control.check_cancelled()?;
                let count = source.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                std::io::Write::write_all(&mut destination, &buffer[..count])?;
                control.set_progress(SetupProgress::Downloading {
                    received: destination.metadata()?.len(),
                    total: self.requirement.package_size,
                });
            }
            destination.sync_all()?;
            fs::remove_file(chunk)?;
            completed = end;
        }
        Ok(())
    }

    fn prefetch_parts(&self, index: usize, completed: u64, control: &SetupControl) -> Result<()> {
        let mut jobs = Vec::new();
        for part in self.requirement.package_parts.iter().skip(index).take(4) {
            let chunk = self.cache.join(format!(
                "LimenRuntimePart-{}-{}.tar.zst.partial",
                self.required_version(),
                &part.sha256[..16]
            ));
            let store = Self {
                requirement: RuntimeRequirement {
                    format_version: RUNTIME_FORMAT_VERSION,
                    runtime_version: self.requirement.runtime_version.clone(),
                    package_url: part.url.clone(),
                    package_sha256: part.sha256.clone(),
                    package_size: part.size,
                    package_parts: Vec::new(),
                    package_delta: None,
                },
                root: self.root.clone(),
                cache: self.cache.clone(),
            };
            jobs.push((store, chunk));
        }
        let progress: Vec<_> = jobs
            .iter()
            .map(|(s, p)| (p.clone(), s.requirement.package_size))
            .collect();
        let extra = progress.iter().map(|(_, size)| size).sum::<u64>();
        require_available_bytes(
            &self.cache,
            extra.saturating_add(DOWNLOAD_MARGIN_BYTES),
            "download Limen",
        )?;
        std::thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .iter()
                .map(|(store, chunk)| {
                    let progress = &progress;
                    scope.spawn(move || -> Result<()> {
                        store.prepare_partial_download(chunk, control)?;
                        if verify_package_with_control(chunk, &store.requirement, control).is_err()
                        {
                            control.check_cancelled()?;
                            store.download_partial_with(chunk, control, |command| {
                                control.run_download_part(
                                    command,
                                    chunk,
                                    completed,
                                    self.requirement.package_size,
                                    progress,
                                )
                            })?;
                        }
                        verify_package_with_control(chunk, &store.requirement, control)
                    })
                })
                .collect();
            // Join every worker, including on failure: no downloader can outlive
            // the setup lease or keep writing after cancellation. Assembly
            // below reports failures in order and retains earlier verified parts.
            for handle in handles {
                match handle.join() {
                    Ok(Err(error)) => control.log(&format!("Part prefetch: {error:#}")),
                    Err(_) => bail!("runtime part download worker panicked"),
                    Ok(Ok(())) => {}
                }
            }
            control.check_cancelled()
        })
    }

    fn download_partial_with(
        &self,
        partial: &Path,
        control: &SetupControl,
        mut run: impl FnMut(&mut Command) -> Result<Output>,
    ) -> Result<()> {
        let mut restarted = false;
        loop {
            control.check_cancelled()?;
            let received = fs::metadata(partial)?.len();
            control.set_progress(SetupProgress::Downloading {
                received,
                total: self.requirement.package_size,
            });
            let remaining = self.requirement.package_size.saturating_sub(received);
            let required = remaining.saturating_add(DOWNLOAD_MARGIN_BYTES);
            require_available_bytes(&self.cache, required, "download Limen")?;
            let mut command = limen_host_tools::env::command("/usr/bin/curl");
            command
                .args([
                    // Ignore ~/.curlrc first: it could add a proxy, output or option.
                    "--disable",
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--proto",
                    "=https,file",
                    "--proto-redir",
                    "=https",
                    "--connect-timeout",
                    "30",
                    "--speed-time",
                    "60",
                    "--speed-limit",
                    "1024",
                    "--write-out",
                    "%{http_code}",
                    "--max-filesize",
                ])
                .arg(self.requirement.package_size.to_string());
            if received > 0 {
                command.args(["--continue-at", "-"]);
            }
            command
                .arg("--output")
                .arg(partial)
                .arg(&self.requirement.package_url);
            let output =
                run(&mut command).context("could not start the macOS runtime downloader")?;
            if output.status.success() {
                return Ok(());
            }
            // curl 33 means the server refused resume. With --fail, an HTTP
            // 416 instead exits 22. Retry exactly once from zero, retaining TLS,
            // protocol, size and final SHA-256 verification on the new request.
            // Network/TLS/404 errors retain resumable bytes, never loop here.
            let range_refused = output.status.code() == Some(33)
                || (output.status.code() == Some(22)
                    && String::from_utf8_lossy(&output.stdout).trim() == "416");
            if !restarted && received > 0 && range_refused {
                control.check_cancelled()?;
                File::options().write(true).open(partial)?.set_len(0)?;
                restarted = true;
                continue;
            }
            bail!(
                "Limen couldn’t download what it needs. Check your internet connection and try again. ({})",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }

    fn publish_cached_package(&self, partial: &Path, destination: &Path) -> Result<()> {
        match fs::hard_link(partial, destination) {
            Ok(()) => {
                fs::remove_file(partial).with_context(|| {
                    format!("could not retire runtime partial {}", partial.display())
                })?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                verify_package(destination, &self.requirement)?;
                fs::remove_file(partial).with_context(|| {
                    format!("could not retire runtime partial {}", partial.display())
                })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "could not publish cached runtime package {}",
                        destination.display()
                    )
                });
            }
        }
        Ok(())
    }

    fn install_package(&self, package: &Path, control: &SetupControl) -> Result<RuntimeResources> {
        control.set_progress(SetupProgress::Verifying);
        verify_package_with_control(package, &self.requirement, control)?;
        fs::create_dir_all(&self.root)
            .with_context(|| format!("could not create runtime root {}", self.root.display()))?;
        let required = self
            .requirement
            .package_size
            .saturating_add(INSTALL_MARGIN_BYTES);
        require_available_bytes(&self.root, required, "install Limen")?;
        if let Some(runtime) = self.installed()? {
            return Ok(runtime);
        }

        let summary = validate_archive_members(package, control)?;
        require_available_bytes(
            &self.root,
            summary.expanded_bytes.saturating_add(INSTALL_MARGIN_BYTES),
            "install Limen",
        )?;
        let staging = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&self.root)
            .context("could not allocate runtime staging directory")?;
        fs::write(staging.path().join(".limen-install-staging"), b"1\n")?;
        control.set_progress(SetupProgress::Installing);
        let mut extract = tar_command()?;
        extract
            .arg("-xf")
            .arg(package)
            .arg("-C")
            .arg(staging.path());
        crate::archive_preflight::bounded_extraction(&mut extract, &summary);
        let output = control
            .run(&mut extract, None)
            .context("could not start the Limen runtime extractor")?;
        if !output.status.success() {
            bail!(
                "could not extract Limen runtime: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        validate_extracted_runtime(
            staging.path(),
            &self.requirement.runtime_version,
            true,
            control,
        )?;
        self.publish_staged_runtime(staging, control)
    }

    fn publish_staged_runtime(
        &self,
        staging: tempfile::TempDir,
        control: &SetupControl,
    ) -> Result<RuntimeResources> {
        let receipt = RuntimeReceipt {
            format_version: RUNTIME_FORMAT_VERSION,
            runtime_version: self.requirement.runtime_version.clone(),
            package_sha256: self.requirement.package_sha256.clone(),
        };
        fs::write(
            staging.path().join(RECEIPT_NAME),
            serde_json::to_vec_pretty(&receipt)?,
        )
        .context("could not write runtime installation receipt")?;

        // Flush verified content and its directories before publication. The
        // receipt must not survive an interrupted install without its files.
        for member in [
            KERNEL_PATH,
            INITRD_PATH,
            GUEST_SEED_PATH,
            MANIFEST_NAME,
            RECEIPT_NAME,
        ] {
            control.check_cancelled()?;
            File::open(staging.path().join(member))?.sync_all()?;
        }
        if staging.path().join(NOTICES_PATH).is_file() {
            File::open(staging.path().join(NOTICES_PATH))?.sync_all()?;
            File::open(staging.path().join("third-party"))?.sync_all()?;
        }
        for directory in ["kernel", "initrd", "guest-seed", ""] {
            File::open(staging.path().join(directory))?.sync_all()?;
        }

        control.check_cancelled()?;
        let staged_path = staging.keep();
        let destination = self.installed_path();
        match fs::rename(&staged_path, &destination) {
            Ok(()) => File::open(&self.root)?
                .sync_all()
                .context("could not sync installed runtime directory")?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_dir_all(&staged_path).with_context(|| {
                    format!(
                        "could not remove superseded staging runtime {}",
                        staged_path.display()
                    )
                })?;
            }
            Err(error) => {
                let _ = fs::remove_dir_all(&staged_path);
                return Err(error).with_context(|| {
                    format!(
                        "could not atomically install runtime {}",
                        destination.display()
                    )
                });
            }
        }
        self.installed()?
            .context("runtime installation completed without an installed runtime")
    }
}

fn verify_package(path: &Path, requirement: &RuntimeRequirement) -> Result<()> {
    verify_package_with_control(path, requirement, &SetupControl::default())
}

fn verify_package_with_control(
    path: &Path,
    requirement: &RuntimeRequirement,
    control: &SetupControl,
) -> Result<()> {
    control.check_cancelled()?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect runtime package {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("runtime package is not a regular file: {}", path.display());
    }
    if metadata.len() != requirement.package_size {
        bail!(
            "runtime package size mismatch: expected {}, got {}",
            requirement.package_size,
            metadata.len()
        );
    }
    let actual = sha256_file_with_control(path, control)?;
    if actual != requirement.package_sha256 {
        bail!("runtime package checksum mismatch");
    }
    Ok(())
}

/// Structured member check before extraction: exactly the required regular
/// files, no folders, links or special entries, and a bounded expanded size.
fn validate_archive_members(
    package: &Path,
    control: &SetupControl,
) -> Result<crate::archive_preflight::ArchiveSummary> {
    let summary = crate::archive_preflight::preflight(
        package,
        &crate::archive_preflight::ArchiveLimits {
            max_entries: 8,
            max_expanded_bytes: MAX_EXPANDED_PACKAGE_BYTES,
            max_depth: 2,
            allow_directories: false,
            allow_links: false,
        },
        control,
    )
    .context("could not inspect Limen runtime archive")?;
    let expected = BTreeSet::from([MANIFEST_NAME, KERNEL_PATH, INITRD_PATH, GUEST_SEED_PATH]);
    let mut actual = BTreeSet::new();
    for member in summary.names() {
        validate_relative_member(member)?;
        if !expected.contains(member) && member != NOTICES_PATH {
            bail!("runtime archive contains unexpected member {member}");
        }
        // Preflight already rejects duplicates; keep this set exact anyway.
        if !actual.insert(member) {
            bail!("runtime archive contains duplicate member {member}");
        }
    }
    actual.remove(NOTICES_PATH);
    if actual != expected {
        bail!("runtime archive does not contain exactly the required runtime files");
    }
    Ok(summary)
}

fn validate_extracted_runtime(
    root: &Path,
    version: &str,
    verify_hashes: bool,
    control: &SetupControl,
) -> Result<()> {
    control.check_cancelled()?;
    let manifest_path = root.join(MANIFEST_NAME);
    let manifest: RuntimeManifest =
        serde_json::from_slice(&fs::read(&manifest_path).with_context(|| {
            format!(
                "could not read runtime manifest {}",
                manifest_path.display()
            )
        })?)
        .context("runtime manifest is invalid JSON")?;
    if manifest.format_version != RUNTIME_FORMAT_VERSION || manifest.runtime_version != version {
        bail!("runtime manifest version does not match the required runtime");
    }
    let mut required = vec![
        ("kernel", KERNEL_PATH),
        ("initrd", INITRD_PATH),
        ("guest_seed", GUEST_SEED_PATH),
    ];
    if manifest.files.contains_key("notices") {
        required.push(("notices", NOTICES_PATH));
    } else if fs::symlink_metadata(root.join(NOTICES_PATH)).is_ok() {
        bail!("runtime notices are not bound to the manifest");
    }
    if manifest.files.len() != required.len() {
        bail!("runtime manifest contains an unexpected file set");
    }
    for (key, expected_path) in required {
        let record = manifest
            .files
            .get(key)
            .with_context(|| format!("runtime manifest is missing {key}"))?;
        if record.path != expected_path {
            bail!("runtime manifest path for {key} is invalid");
        }
        validate_sha256(&record.sha256)?;
        if record.size == 0 || (key == "notices" && record.size > MAX_NOTICES_BYTES) {
            bail!("runtime file size for {key} is invalid");
        }
        let path = root.join(&record.path);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("runtime file is missing: {}", path.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() != record.size
        {
            bail!("runtime file metadata is invalid: {}", path.display());
        }
        if verify_hashes && sha256_file_with_control(&path, control)? != record.sha256 {
            bail!("runtime file checksum mismatch: {}", path.display());
        }
        if key == "notices" && verify_hashes {
            let value: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)
                .context("runtime notices are invalid JSON")?;
            if !value.is_object() {
                bail!("runtime notices must be a JSON object");
            }
        }
    }
    Ok(())
}

fn validate_installed_runtime(root: &Path, requirement: &RuntimeRequirement) -> Result<()> {
    validate_extracted_runtime(
        root,
        &requirement.runtime_version,
        false,
        &SetupControl::default(),
    )?;
    let receipt_path = root.join(RECEIPT_NAME);
    let receipt: RuntimeReceipt =
        serde_json::from_slice(&fs::read(&receipt_path).with_context(|| {
            format!("could not read runtime receipt {}", receipt_path.display())
        })?)
        .context("runtime receipt is invalid JSON")?;
    if receipt.format_version != RUNTIME_FORMAT_VERSION
        || receipt.runtime_version != requirement.runtime_version
        || receipt.package_sha256 != requirement.package_sha256
    {
        bail!("installed runtime receipt does not match this Limen build");
    }
    Ok(())
}

fn validate_retirable_runtime(root: &Path, version: &str) -> Result<()> {
    runtime_tree_known(root)?;
    validate_extracted_runtime(root, version, true, &SetupControl::default())?;
    let receipt_path = root.join(RECEIPT_NAME);
    let metadata = fs::symlink_metadata(&receipt_path).with_context(|| {
        format!(
            "could not inspect runtime receipt {}",
            receipt_path.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 4096 {
        bail!("runtime receipt is not a small regular file");
    }
    let receipt: RuntimeReceipt = serde_json::from_slice(&fs::read(&receipt_path)?)
        .context("runtime receipt is invalid JSON")?;
    if receipt.format_version != RUNTIME_FORMAT_VERSION || receipt.runtime_version != version {
        bail!("runtime receipt does not identify this generation");
    }
    validate_sha256(&receipt.package_sha256)?;
    if let Some(hash) = root
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("5-"))
        && hash != receipt.package_sha256
    {
        bail!("runtime name doesn't match its receipt");
    }
    Ok(())
}

fn runtime_tree_known(root: &Path) -> Result<()> {
    crate::storage_retention::real_path(root)?;
    crate::storage_retention::tree_bytes(root)?;
    let allowed = [
        MANIFEST_NAME,
        RECEIPT_NAME,
        KERNEL_PATH,
        INITRD_PATH,
        GUEST_SEED_PATH,
        // Packages carry their notices since late October; without this every
        // newer runtime looked unknown and none was ever retired (2026-11-15).
        NOTICES_PATH,
    ];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("unknown runtime entry")?;
        if entry.file_type()?.is_file()
            && (allowed.contains(&name)
                || (name == ".limen-install-staging"
                    && fs::read(entry.path()).is_ok_and(|v| v == b"1\n")))
        {
            continue;
        }
        if !entry.file_type()?.is_dir()
            || !["kernel", "initrd", "guest-seed", "third-party"].contains(&name)
        {
            bail!("unknown runtime entry");
        }
        for child in fs::read_dir(entry.path())? {
            let child = child?;
            let relative = format!("{name}/{}", child.file_name().to_string_lossy());
            if !child.file_type()?.is_file() || !allowed.contains(&relative.as_str()) {
                bail!("unknown runtime content");
            }
        }
    }
    Ok(())
}

fn validate_version(version: &str) -> Result<()> {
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

fn validate_sha256(value: &str) -> Result<()> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid SHA-256 value");
    }
    Ok(())
}

fn validate_relative_member(member: &str) -> Result<()> {
    let path = Path::new(member);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!("unsafe runtime archive member {member}");
    }
    Ok(())
}

#[cfg(test)]
fn sha256_file(path: &Path) -> Result<String> {
    sha256_file_with_control(path, &SetupControl::default())
}

fn sha256_file_with_control(path: &Path, control: &SetupControl) -> Result<String> {
    let mut file = File::open(path)
        .with_context(|| format!("could not open {} for hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024].into_boxed_slice();
    loop {
        control.check_cancelled()?;
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("could not hash {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_package_source(root: &Path, version: &str) {
        for (path, bytes) in [
            (KERNEL_PATH, b"kernel".as_slice()),
            (INITRD_PATH, b"initrd".as_slice()),
            (GUEST_SEED_PATH, b"seed".as_slice()),
        ] {
            let destination = root.join(path);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::write(destination, bytes).unwrap();
        }
        let files = BTreeMap::from([
            (
                "kernel".to_owned(),
                RuntimeFileRecord {
                    path: KERNEL_PATH.to_owned(),
                    sha256: sha256_file(&root.join(KERNEL_PATH)).unwrap(),
                    size: fs::metadata(root.join(KERNEL_PATH)).unwrap().len(),
                },
            ),
            (
                "initrd".to_owned(),
                RuntimeFileRecord {
                    path: INITRD_PATH.to_owned(),
                    sha256: sha256_file(&root.join(INITRD_PATH)).unwrap(),
                    size: fs::metadata(root.join(INITRD_PATH)).unwrap().len(),
                },
            ),
            (
                "guest_seed".to_owned(),
                RuntimeFileRecord {
                    path: GUEST_SEED_PATH.to_owned(),
                    sha256: sha256_file(&root.join(GUEST_SEED_PATH)).unwrap(),
                    size: fs::metadata(root.join(GUEST_SEED_PATH)).unwrap().len(),
                },
            ),
        ]);
        let manifest = RuntimeManifest {
            format_version: RUNTIME_FORMAT_VERSION,
            runtime_version: version.to_owned(),
            files,
        };
        fs::write(
            root.join(MANIFEST_NAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn package_fixture(directory: &Path, version: &str) -> (PathBuf, RuntimeRequirement) {
        let source = directory.join("source");
        fs::create_dir_all(&source).unwrap();
        write_package_source(&source, version);
        let package = directory.join("runtime.tar.zst");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(&source)
                .args(["-caf"])
                .arg(&package)
                .args([MANIFEST_NAME, KERNEL_PATH, INITRD_PATH, GUEST_SEED_PATH])
                .status()
                .unwrap()
                .success()
        );
        let requirement = RuntimeRequirement {
            format_version: RUNTIME_FORMAT_VERSION,
            runtime_version: version.to_owned(),
            package_url: format!("file://{}", package.display()),
            package_sha256: sha256_file(&package).unwrap(),
            package_size: fs::metadata(&package).unwrap().len(),
            package_parts: Vec::new(),
            package_delta: None,
        };
        (package, requirement)
    }

    fn write_notice_fixture(root: &Path, bytes: &[u8]) {
        let path = root.join(NOTICES_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let mut manifest: RuntimeManifest =
            serde_json::from_slice(&fs::read(root.join(MANIFEST_NAME)).unwrap()).unwrap();
        manifest.files.insert(
            "notices".to_owned(),
            RuntimeFileRecord {
                path: NOTICES_PATH.to_owned(),
                sha256: sha256_file(&path).unwrap(),
                size: bytes.len() as u64,
            },
        );
        fs::write(
            root.join(MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn padded_compressed_archive_drains_and_hidden_members_are_rejected() {
        let directory = tempdir().unwrap();
        let (package, _) = package_fixture(directory.path(), "padding");
        let decoded = Command::new("zstd")
            .args(["-dc"])
            .arg(&package)
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let mut bytes = decoded.stdout;
        bytes.resize(bytes.len() + 1024 * 1024, 0);
        let padded = directory.path().join("padded.tar");
        fs::write(&padded, &bytes).unwrap();
        assert!(validate_archive_members(&padded, &SetupControl::default()).is_ok());
        let compressed = directory.path().join("padded.tar.zst");
        assert!(
            Command::new("zstd")
                .arg("-q")
                .arg(&padded)
                .arg("-o")
                .arg(&compressed)
                .status()
                .unwrap()
                .success()
        );
        assert!(validate_archive_members(&compressed, &SetupControl::default()).is_ok());
        let extra = directory.path().join("extra.tar");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-cf")
                .arg(&extra)
                .arg("-C")
                .arg(directory.path().join("source"))
                .arg(MANIFEST_NAME)
                .status()
                .unwrap()
                .success()
        );
        bytes.extend(fs::read(extra).unwrap());
        fs::write(&padded, bytes).unwrap();
        assert!(validate_archive_members(&padded, &SetupControl::default()).is_err());
    }

    #[test]
    fn runtime_notices_tool_package_installs_losslessly() {
        let directory = tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir_all(&source).unwrap();
        write_package_source(&source, "notices-v1");
        let original = b"{\"schema_version\":1,\"original_files\":{\"COPYING\":{\"encoding\":\"base64\",\"data\":\"Y29weXJpZ2h0DQo=\"}}}\n";
        write_notice_fixture(&source, original);
        let package = directory.path().join("runtime.tar.zst");
        let tool =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/runtime_release_gate.py");
        let output = Command::new("python3")
            .arg("-B")
            .arg(tool)
            .args(["pack-stage", "--stage"])
            .arg(&source)
            .arg("--output")
            .arg(&package)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requirement = RuntimeRequirement {
            format_version: RUNTIME_FORMAT_VERSION,
            runtime_version: "notices-v1".to_owned(),
            package_url: format!("file://{}", package.display()),
            package_sha256: sha256_file(&package).unwrap(),
            package_size: fs::metadata(&package).unwrap().len(),
            package_parts: Vec::new(),
            package_delta: None,
        };
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement,
        )
        .unwrap();
        let installed = store.ensure_installed().unwrap();
        assert_eq!(
            fs::read(installed.third_party_notices().unwrap()).unwrap(),
            original
        );
        assert_eq!(fs::read(installed.kernel()).unwrap(), b"kernel");
        assert_eq!(
            store.installed().unwrap().unwrap().third_party_notices(),
            Some(installed.root().join(NOTICES_PATH)),
        );

        // Once superseded, a runtime with notices is retired like any other;
        // the notices folder once made every newer runtime look unknown.
        let (_package2, requirement2) = package_fixture(&directory.path().join("v2"), "notices-v2");
        let next = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement2,
        )
        .unwrap();
        next.ensure_installed().unwrap();
        assert_eq!(
            next.prune_unreferenced_versions(None).unwrap(),
            vec!["notices-v1"]
        );
        assert!(!installed.root().exists());
    }

    #[test]
    fn runtime_notices_old_package_stays_compatible() {
        let directory = tempdir().unwrap();
        let (_, requirement) = package_fixture(directory.path(), "notices-old");
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement,
        )
        .unwrap();
        assert!(
            store
                .ensure_installed()
                .unwrap()
                .third_party_notices()
                .is_none()
        );
    }

    #[test]
    fn runtime_notices_reject_unbound_changed_and_oversized_payloads() {
        let directory = tempdir().unwrap();
        let root = directory.path();
        write_package_source(root, "notices-validation");
        fs::create_dir_all(root.join("third-party")).unwrap();
        fs::write(root.join(NOTICES_PATH), b"{\"a\":1}").unwrap();
        let check = || {
            validate_extracted_runtime(root, "notices-validation", true, &SetupControl::default())
        };
        assert!(check().unwrap_err().to_string().contains("not bound"));
        write_notice_fixture(root, b"{\"a\":1}");
        fs::write(root.join(NOTICES_PATH), b"{\"b\":2}").unwrap();
        assert!(check().unwrap_err().to_string().contains("checksum"));
        write_notice_fixture(root, b"{}");
        let mut manifest: RuntimeManifest =
            serde_json::from_slice(&fs::read(root.join(MANIFEST_NAME)).unwrap()).unwrap();
        manifest.files.get_mut("notices").unwrap().size = MAX_NOTICES_BYTES + 1;
        fs::write(
            root.join(MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(check().unwrap_err().to_string().contains("size"));
        manifest.files.get_mut("notices").unwrap().size = 2;
        manifest.files.get_mut("notices").unwrap().path = "../notices.json".to_owned();
        fs::write(
            root.join(MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(check().unwrap_err().to_string().contains("path"));
    }

    #[test]
    fn runtime_notices_duplicate_manifest_records_are_rejected() {
        let json = r#"{"format_version":1,"runtime_version":"1","files":{
            "notices":{"path":"third-party/notices.json","sha256":"a","size":1},
            "notices":{"path":"third-party/notices.json","sha256":"b","size":2}
        }}"#;
        assert!(serde_json::from_str::<RuntimeManifest>(json).is_err());
    }

    #[test]
    fn embedded_package_installs_after_bundle_move_with_spaces() {
        let directory = tempdir().unwrap();
        let (package, requirement) = package_fixture(directory.path(), "5");
        let resources = directory.path().join("Moved Limen.app/Contents/Resources");
        fs::create_dir_all(resources.join("config")).unwrap();
        fs::copy(package, resources.join("runtime-package.tar.zst")).unwrap();
        let path = resources.join("config/runtime-requirement.json");
        fs::write(&path, serde_json::to_vec(&requirement).unwrap()).unwrap();
        let loaded = RuntimeRequirement::load_bundle(&path).unwrap();
        assert!(loaded.package_url.contains("Moved%20Limen.app"));
        assert_eq!(loaded.package_sha256, requirement.package_sha256);
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            loaded,
        )
        .unwrap();
        assert_eq!(
            fs::read(store.ensure_installed().unwrap().kernel()).unwrap(),
            b"kernel"
        );
    }

    #[test]
    fn embedded_package_rejects_symlinks() {
        let directory = tempdir().unwrap();
        let (package, requirement) = package_fixture(directory.path(), "5");
        let resources = directory.path().join("Contents/Resources");
        fs::create_dir_all(resources.join("config")).unwrap();
        std::os::unix::fs::symlink(package, resources.join("runtime-package.tar.zst")).unwrap();
        let path = resources.join("config/runtime-requirement.json");
        fs::write(&path, serde_json::to_vec(&requirement).unwrap()).unwrap();
        assert!(RuntimeRequirement::load_bundle(&path).is_err());
    }

    #[test]
    fn requirement_without_embedded_package_retains_external_url() {
        let directory = tempdir().unwrap();
        let (_, requirement) = package_fixture(directory.path(), "5");
        let resources = directory.path().join("Contents/Resources");
        fs::create_dir_all(resources.join("config")).unwrap();
        let path = resources.join("config/runtime-requirement.json");
        fs::write(&path, serde_json::to_vec(&requirement).unwrap()).unwrap();
        assert_eq!(RuntimeRequirement::load_bundle(&path).unwrap(), requirement);
    }

    #[test]
    fn installs_runtime_outside_app_support_machine_state() {
        let directory = tempdir().unwrap();
        let (_package, requirement) = package_fixture(directory.path(), "test-1");
        let support = directory.path().join("Application Support/Limen");
        let cache = directory.path().join("Caches/Limen");
        let store = RuntimeStore::new(&support, &cache, requirement).unwrap();
        let runtime = store.ensure_installed().unwrap();
        assert_eq!(runtime.root(), support.join("runtime/test-1"));
        assert_eq!(fs::read(runtime.kernel()).unwrap(), b"kernel");
        assert!(cache.join("runtime-downloads").is_dir());
        assert_eq!(
            fs::read_dir(cache.join("runtime-downloads"))
                .unwrap()
                .count(),
            0
        );
        assert!(!support.join("machines").exists());
    }

    #[test]
    fn reuses_verified_runtime_without_redownloading() {
        let directory = tempdir().unwrap();
        let (package, requirement) = package_fixture(directory.path(), "test-2");
        let support = directory.path().join("support");
        let cache = directory.path().join("cache");
        let store = RuntimeStore::new(&support, &cache, requirement).unwrap();
        let first = store.ensure_installed().unwrap();
        fs::remove_file(package).unwrap();
        let second = store.ensure_installed().unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn retention_prunes_only_verified_unreferenced_generations() {
        let directory = tempdir().unwrap();
        let support = directory.path().join("support");
        let cache = directory.path().join("cache");

        let (_package1, requirement1) = package_fixture(&directory.path().join("v1"), "runtime-1");
        let store1 = RuntimeStore::new(&support, &cache, requirement1).unwrap();
        store1.ensure_installed().unwrap();

        let (_package2, requirement2) = package_fixture(&directory.path().join("v2"), "runtime-2");
        let store2 = RuntimeStore::new(&support, &cache, requirement2).unwrap();
        store2.ensure_installed().unwrap();

        let unknown = support.join("runtime/unknown");
        fs::create_dir_all(&unknown).unwrap();
        fs::write(unknown.join("unreviewed"), b"preserve").unwrap();

        assert!(
            store2
                .prune_unreferenced_versions(Some("runtime-1"))
                .unwrap()
                .is_empty()
        );
        assert!(support.join("runtime/runtime-1").is_dir());
        assert!(support.join("runtime/runtime-2").is_dir());

        assert_eq!(
            store2.prune_unreferenced_versions(None).unwrap(),
            vec!["runtime-1"]
        );
        assert!(!support.join("runtime/runtime-1").exists());
        assert!(support.join("runtime/runtime-2").is_dir());
        assert!(unknown.join("unreviewed").is_file());
    }

    #[test]
    fn resumes_an_interrupted_cached_runtime_download() {
        let directory = tempdir().unwrap();
        let (package, requirement) = package_fixture(directory.path(), "resume-1");
        let support = directory.path().join("support");
        let cache = directory.path().join("cache");
        let store = RuntimeStore::new(&support, &cache, requirement.clone()).unwrap();
        let download_dir = cache.join("runtime-downloads");
        fs::create_dir_all(&download_dir).unwrap();
        let short_hash = &requirement.package_sha256[..16];
        let partial = download_dir.join(format!(
            "LimenRuntime-{}-{short_hash}.tar.zst.partial",
            requirement.runtime_version
        ));
        let bytes = fs::read(&package).unwrap();
        fs::write(&partial, &bytes[..bytes.len() / 2]).unwrap();

        let runtime = store.ensure_installed().unwrap();
        assert_eq!(runtime.version(), "resume-1");
        assert!(!partial.exists());
        assert!(download_dir.read_dir().unwrap().next().is_none());
    }

    #[test]
    fn refused_range_restarts_once_and_keeps_package_verification() {
        use std::os::unix::process::ExitStatusExt;
        for (code, http) in [(33, "200"), (22, "416")] {
            let directory = tempdir().unwrap();
            let (package, requirement) = package_fixture(directory.path(), "range-retry");
            let partial = directory.path().join("partial");
            fs::write(&partial, b"old partial").unwrap();
            let store = RuntimeStore::new(
                &directory.path().join("support"),
                &directory.path().join("cache"),
                requirement.clone(),
            )
            .unwrap();
            let mut attempts = 0;
            store
                .download_partial_with(&partial, &SetupControl::default(), |command| {
                    attempts += 1;
                    let args: Vec<_> = command
                        .get_args()
                        .map(|arg| arg.to_string_lossy())
                        .collect();
                    assert!(args.iter().any(|arg| arg == "=https,file"));
                    assert!(!args.iter().any(|arg| arg == "--insecure"));
                    assert_eq!(args.iter().any(|arg| arg == "--continue-at"), attempts == 1);
                    if attempts == 2 {
                        assert_eq!(fs::metadata(&partial)?.len(), 0);
                        fs::copy(&package, &partial)?;
                    }
                    Ok(Output {
                        status: std::process::ExitStatus::from_raw(if attempts == 1 {
                            code << 8
                        } else {
                            0
                        }),
                        stdout: http.as_bytes().to_vec(),
                        stderr: b"fixture range refused".to_vec(),
                    })
                })
                .unwrap();
            assert_eq!(attempts, 2);
            verify_package(&partial, &requirement).unwrap();
            assert!(!store.installed_path().exists());
        }
    }

    #[test]
    fn non_range_errors_and_cancellation_never_discard_resumable_bytes() {
        use std::os::unix::process::ExitStatusExt;
        for (code, http, cancel) in [(22, "404", false), (60, "000", false), (33, "200", true)] {
            let directory = tempdir().unwrap();
            let (_, requirement) = package_fixture(directory.path(), "range-cancel");
            let partial = directory.path().join("partial");
            fs::write(&partial, b"preserved bytes").unwrap();
            let store = RuntimeStore::new(
                &directory.path().join("support"),
                &directory.path().join("cache"),
                requirement,
            )
            .unwrap();
            let control = SetupControl::default();
            let mut attempts = 0;
            assert!(
                store
                    .download_partial_with(&partial, &control, |_| {
                        attempts += 1;
                        if cancel {
                            control.cancel();
                        }
                        Ok(Output {
                            status: std::process::ExitStatus::from_raw(code << 8),
                            stdout: http.as_bytes().to_vec(),
                            stderr: b"fixture error".to_vec(),
                        })
                    })
                    .is_err()
            );
            assert_eq!(attempts, 1);
            assert_eq!(fs::read(partial).unwrap(), b"preserved bytes");
        }
    }

    #[test]
    fn corrupt_partial_is_discarded_then_next_attempt_succeeds() {
        let directory = tempdir().unwrap();
        let (_, requirement) = package_fixture(directory.path(), "corrupt-retry");
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement.clone(),
        )
        .unwrap();
        fs::create_dir_all(&store.cache).unwrap();
        let partial = store.cache.join(format!(
            "LimenRuntime-corrupt-retry-{}.tar.zst.partial",
            &requirement.package_sha256[..16]
        ));
        fs::write(&partial, b"bad prefix").unwrap();
        assert!(store.ensure_installed().is_err());
        assert!(!partial.exists());
        assert!(!store.installed_path().exists());
        assert_eq!(store.ensure_installed().unwrap().version(), "corrupt-retry");
    }

    #[test]
    fn newer_runtime_is_side_by_side_and_never_replaces_personal_machine_state() {
        let directory = tempdir().unwrap();
        let support = directory.path().join("Application Support/Limen");
        let cache = directory.path().join("Caches/Limen");
        let machine = support.join("machines/default/runtime.ext4");
        fs::create_dir_all(machine.parent().unwrap()).unwrap();
        fs::write(&machine, b"personal machine state").unwrap();

        let v1_directory = directory.path().join("v1");
        let v2_directory = directory.path().join("v2");
        fs::create_dir_all(&v1_directory).unwrap();
        fs::create_dir_all(&v2_directory).unwrap();
        let (_v1_package, v1_requirement) = package_fixture(&v1_directory, "runtime-1");
        let (_v2_package, v2_requirement) = package_fixture(&v2_directory, "runtime-2");

        let v1 = RuntimeStore::new(&support, &cache, v1_requirement)
            .unwrap()
            .ensure_installed()
            .unwrap();
        let v2 = RuntimeStore::new(&support, &cache, v2_requirement)
            .unwrap()
            .ensure_installed()
            .unwrap();

        assert_eq!(v1.root(), support.join("runtime/runtime-1"));
        assert_eq!(v2.root(), support.join("runtime/runtime-2"));
        assert!(v1.root().is_dir());
        assert!(v2.root().is_dir());
        assert_eq!(fs::read(&machine).unwrap(), b"personal machine state");
    }

    #[test]
    fn rejects_tampered_package() {
        let directory = tempdir().unwrap();
        let (package, requirement) = package_fixture(directory.path(), "test-3");
        fs::write(&package, b"tampered").unwrap();
        assert!(verify_package(&package, &requirement).is_err());
    }

    #[test]
    fn requirement_rejects_untrusted_url_scheme() {
        let requirement = RuntimeRequirement {
            format_version: 1,
            runtime_version: "test".to_owned(),
            package_url: "http://example.invalid/runtime".to_owned(),
            package_sha256: "0".repeat(64),
            package_size: 1,
            package_parts: Vec::new(),
            package_delta: None,
        };
        assert!(requirement.validate().is_err());
    }

    #[test]
    fn parallel_parts_keep_verified_later_chunks_for_retry() {
        let directory = tempdir().unwrap();
        let mut requirement = RuntimeRequirement {
            format_version: 1,
            runtime_version: "parallel-retry".to_owned(),
            package_url: "file:///unused".to_owned(),
            package_sha256: "0".repeat(64),
            package_size: 0,
            package_parts: Vec::new(),
            package_delta: None,
        };
        let mut expected = Vec::new();
        let mut sources = Vec::new();
        for index in 0..6_u8 {
            let data = vec![index; 8192];
            let source = directory.path().join(format!("source-{index}"));
            fs::write(&source, &data).unwrap();
            requirement.package_parts.push(RuntimePart {
                url: format!("file://{}", source.display()),
                size: data.len() as u64,
                sha256: sha256_file(&source).unwrap(),
            });
            requirement.package_size += data.len() as u64;
            expected.extend(data);
            sources.push(source);
        }
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement.clone(),
        )
        .unwrap();
        fs::create_dir_all(&store.cache).unwrap();
        let partial = store.cache.join("assembly.partial");
        fs::write(&partial, []).unwrap();
        fs::remove_file(&sources[1]).unwrap();
        assert!(
            store
                .download_parts(&partial, &SetupControl::default())
                .is_err()
        );
        assert_eq!(fs::read(&partial).unwrap(), expected[..8192]);
        // Later workers completed despite the missing second source. Resume
        // must use those verified bytes even if the server loses them now.
        fs::remove_file(&sources[2]).unwrap();
        fs::remove_file(&sources[3]).unwrap();
        fs::write(&sources[1], vec![1; 8192]).unwrap();
        store
            .download_parts(&partial, &SetupControl::default())
            .unwrap();
        assert_eq!(fs::read(partial).unwrap(), expected);
    }

    #[test]
    fn repeated_part_hashes_do_not_race_a_shared_chunk_file() {
        let directory = tempdir().unwrap();
        let source = directory.path().join("source");
        fs::write(&source, b"repeated").unwrap();
        let part = RuntimePart {
            url: format!("file://{}", source.display()),
            size: 8,
            sha256: sha256_file(&source).unwrap(),
        };
        let requirement = RuntimeRequirement {
            format_version: 1,
            runtime_version: "repeat".to_owned(),
            package_url: "file:///unused".to_owned(),
            package_sha256: "0".repeat(64),
            package_size: 40,
            package_parts: vec![part; 5],
            package_delta: None,
        };
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement,
        )
        .unwrap();
        fs::create_dir_all(&store.cache).unwrap();
        let partial = store.cache.join("assembly.partial");
        fs::write(&partial, []).unwrap();
        store
            .download_parts(&partial, &SetupControl::default())
            .unwrap();
        assert_eq!(fs::read(partial).unwrap(), b"repeated".repeat(5));
    }

    #[test]
    fn single_part_download_keeps_chunk_and_assembly_paths_distinct() {
        let directory = tempdir().unwrap();
        let (_package, mut requirement) = package_fixture(directory.path(), "one-part");
        requirement.package_parts.push(RuntimePart {
            url: requirement.package_url.clone(),
            size: requirement.package_size,
            sha256: requirement.package_sha256.clone(),
        });
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement,
        )
        .unwrap();
        assert_eq!(store.ensure_installed().unwrap().version(), "one-part");
        assert!(store.cache.read_dir().unwrap().next().is_none());
    }

    #[test]
    fn multipart_download_resumes_assembly_and_verifies_each_part() {
        let directory = tempdir().unwrap();
        let (package, mut requirement) = package_fixture(directory.path(), "multipart");
        let bytes = fs::read(&package).unwrap();
        let split = bytes.len() / 2;
        for (index, data) in [&bytes[..split], &bytes[split..]].into_iter().enumerate() {
            let path = directory.path().join(format!("part{index}"));
            fs::write(&path, data).unwrap();
            requirement.package_parts.push(RuntimePart {
                url: format!("file://{}", path.display()),
                size: data.len() as u64,
                sha256: sha256_file(&path).unwrap(),
            });
        }
        // Only the individual release assets exist at the server.
        fs::remove_file(package).unwrap();
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement.clone(),
        )
        .unwrap();
        fs::create_dir_all(&store.cache).unwrap();
        let resumable_chunk = store.cache.join(format!(
            "LimenRuntimePart-multipart-{}.tar.zst.partial",
            &requirement.package_parts[1].sha256[..16]
        ));
        fs::write(&resumable_chunk, &bytes[split..split + 3]).unwrap();
        store.prune_downloads().unwrap();
        assert!(resumable_chunk.exists());
        let partial = store.cache.join(format!(
            "LimenRuntime-multipart-{}.tar.zst.partial",
            &requirement.package_sha256[..16]
        ));
        // Complete first part plus interrupted append of the second.
        fs::write(&partial, &bytes[..split + 3]).unwrap();
        let second = directory.path().join("part1");
        let original = fs::read(&second).unwrap();
        fs::write(&second, vec![0; original.len()]).unwrap();
        assert!(store.ensure_installed().is_err());
        assert_eq!(fs::read(&partial).unwrap(), bytes[..split]);
        assert!(!store.installed_path().exists());
        fs::write(second, original).unwrap();
        assert_eq!(store.ensure_installed().unwrap().version(), "multipart");
        assert!(store.cache.read_dir().unwrap().next().is_none());
    }

    #[test]
    fn cache_purge_does_not_delete_or_redownload_an_installed_runtime() {
        let directory = tempdir().unwrap();
        let (package, requirement) = package_fixture(directory.path(), "cache-purge");
        let support = directory.path().join("support");
        let cache = directory.path().join("cache");
        let store = RuntimeStore::new(&support, &cache, requirement).unwrap();
        let runtime = store.ensure_installed().unwrap();
        fs::remove_dir_all(&cache).unwrap();
        fs::remove_file(package).unwrap();
        assert_eq!(store.ensure_installed().unwrap(), runtime);
        assert!(!cache.exists());
    }

    #[test]
    fn cancellation_preserves_resumable_bytes_and_publishes_nothing() {
        let directory = tempdir().unwrap();
        let (_, requirement) = package_fixture(directory.path(), "cancelled");
        let store = RuntimeStore::new(
            &directory.path().join("support"),
            &directory.path().join("cache"),
            requirement,
        )
        .unwrap();
        fs::create_dir_all(&store.cache).unwrap();
        let partial = store.cache.join(format!(
            "LimenRuntime-cancelled-{}.tar.zst.partial",
            &store.requirement.package_sha256[..16]
        ));
        fs::write(&partial, b"existing partial download").unwrap();
        let control = SetupControl::default();
        control.cancel();
        assert!(store.ensure_installed_with_control(&control).is_err());
        assert_eq!(fs::read(partial).unwrap(), b"existing partial download");
        assert!(!store.installed_path().exists());
    }

    #[test]
    fn runtime5_builds_install_side_by_side_and_verify_each_seed() {
        let directory = tempdir().unwrap();
        let (package, mut requirement) = package_fixture(directory.path(), "5");
        let support = directory.path().join("support");
        let cache = directory.path().join("cache");
        let first = RuntimeStore::new(&support, &cache, requirement.clone())
            .unwrap()
            .ensure_installed()
            .unwrap();
        let source = directory.path().join("source");
        fs::write(source.join(GUEST_SEED_PATH), b"next seed").unwrap();
        let mut manifest: RuntimeManifest =
            serde_json::from_slice(&fs::read(source.join(MANIFEST_NAME)).unwrap()).unwrap();
        manifest.files.get_mut("guest_seed").unwrap().sha256 =
            sha256_file(&source.join(GUEST_SEED_PATH)).unwrap();
        manifest.files.get_mut("guest_seed").unwrap().size = 9;
        fs::write(
            source.join(MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(&source)
                .arg("-caf")
                .arg(&package)
                .args([MANIFEST_NAME, KERNEL_PATH, INITRD_PATH, GUEST_SEED_PATH])
                .status()
                .unwrap()
                .success()
        );
        requirement.package_sha256 = sha256_file(&package).unwrap();
        requirement.package_size = fs::metadata(&package).unwrap().len();
        let second_store = RuntimeStore::new(&support, &cache, requirement).unwrap();
        let second = second_store.ensure_installed().unwrap();
        assert_ne!(first.root(), second.root());
        assert_eq!(fs::read(first.guest_seed()).unwrap(), b"seed");
        assert_eq!(fs::read(second.guest_seed()).unwrap(), b"next seed");
        assert_ne!(
            first.guest_seed_sha256().unwrap(),
            second.guest_seed_sha256().unwrap()
        );
        let disks = crate::disk_store::DiskStore::new(support).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, vec![0; 4096]).unwrap();
        fs::write(disks.default_machine_record_path(), serde_json::to_vec(&serde_json::json!({
            "format_version":4,"source_runtime_version":"5","disk_filename":"runtime.ext4","seed_sha256":second.guest_seed_sha256().unwrap()
        })).unwrap()).unwrap();
        let legacy = disk.with_file_name(format!("runtime-5-{}.machine.json", "a".repeat(64)));
        fs::write(&legacy, serde_json::to_vec(&serde_json::json!({
            "format_version":3,"source_runtime_version":"5","disk_filename":format!("runtime-5-{}.ext4", "a".repeat(64)),"seed_sha256":first.guest_seed_sha256().unwrap()
        })).unwrap()).unwrap();
        let old_disk = legacy.with_extension("ext4");
        // The old record's disk_filename, not the sidecar extension, names it.
        let old_disk = old_disk.with_file_name(format!("runtime-5-{}.ext4", "a".repeat(64)));
        fs::write(&old_disk, b"retained original disk").unwrap();
        let pending = disk.with_file_name("runtime-update");
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join("intent.json"), b"interrupted").unwrap();
        assert!(second_store.prune_machine_payloads(&disks).is_err());
        assert!(first.root().exists());
        fs::remove_dir_all(&pending).unwrap();
        let lease =
            limen_disk_lease::DiskSession::acquire(&disk, limen_disk_lease::DiskAccess::ReadOnly)
                .unwrap();
        assert!(second_store.maintain_storage(&disks).is_err());
        drop(lease);
        assert!(
            second_store
                .prune_machine_payloads(&disks)
                .unwrap()
                .is_empty()
        );
        // A record without a retained original no longer offers rollback.
        fs::remove_file(&old_disk).unwrap();
        assert_eq!(
            second_store.prune_machine_payloads(&disks).unwrap(),
            vec![first.root().file_name().unwrap().to_str().unwrap()]
        );
        assert!(!first.root().exists());
        assert!(second.root().exists());
        assert!(legacy.exists());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Exercise the production retention entry point across lifecycle transitions.
    fn maintenance_keeps_selected_and_real_backup_and_preserves_unknown_payloads() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let support = root.path().join("support");
        let cache = root.path().join("cache");
        let mut stores = Vec::new();
        let mut runtimes = Vec::new();
        for version in ["selected", "backup", "app"] {
            let fixture = root.path().join(version);
            fs::create_dir(&fixture).unwrap();
            let (_, requirement) = package_fixture(&fixture, version);
            let store = RuntimeStore::new(&support, &cache, requirement).unwrap();
            runtimes.push(store.ensure_installed().unwrap());
            stores.push(store);
        }
        let store = &stores[2];
        let disks = crate::disk_store::DiskStore::new(support).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        let mut personal = vec![0; 4096];
        personal[..24].copy_from_slice(b"personal saved game disk");
        fs::write(&disk, &personal).unwrap();
        fs::write(
            disks.default_machine_record_path(),
            br#"{"format_version":1,"source_runtime_version":"selected"}"#,
        )
        .unwrap();
        let backup = disk.with_file_name("update-backup.ext4");
        let backup_record = disk.with_file_name("update-backup.json");
        fs::write(&backup, b"optional saved game disk backup").unwrap();
        fs::write(
            &backup_record,
            br#"{"machine_record":{"format_version":1,"source_runtime_version":"backup"}}"#,
        )
        .unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(runtimes.iter().all(|r| r.root().exists()));
        // A stray selection record without a backup disk cannot enable rollback.
        fs::remove_file(&backup).unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(!runtimes[1].root().exists());
        assert!(runtimes[0].root().exists());
        assert!(runtimes[2].root().exists());
        assert!(backup_record.exists());
        fs::write(
            disks.default_machine_record_path(),
            br#"{"format_version":1,"source_runtime_version":"app"}"#,
        )
        .unwrap();
        let selected = runtimes[0].root();
        let extra = selected.join("personal-note");
        fs::write(&extra, b"unknown").unwrap();
        let installed_seed = runtimes[0].guest_seed();
        let kernel = runtimes[0].kernel();
        store.maintain_storage(&disks).unwrap();
        assert!(selected.exists());
        fs::remove_file(extra).unwrap();
        fs::write(&kernel, b"BROKEN").unwrap(); // Same length; checksum must catch this.
        store.maintain_storage(&disks).unwrap();
        assert!(selected.exists());
        fs::write(&kernel, b"kernel").unwrap();
        fs::remove_file(&installed_seed).unwrap();
        symlink(runtimes[2].guest_seed(), &installed_seed).unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(selected.exists());
        fs::remove_file(&installed_seed).unwrap();
        fs::write(&installed_seed, b"seed").unwrap();
        let stage = disk.with_file_name("runtime-update");
        fs::create_dir_all(stage.join("verified")).unwrap();
        fs::write(
            stage.join("verified/.tmpABC123"),
            b"temporary inspection output",
        )
        .unwrap();
        fs::write(stage.join("writes.blocks"), b"staged update").unwrap();
        symlink(root.path().join("missing"), stage.join("intent.json")).unwrap();
        assert!(store.maintain_storage(&disks).is_err());
        assert!(stage.join("writes.blocks").exists());
        assert!(selected.exists());
        fs::remove_file(stage.join("intent.json")).unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(!stage.exists());
        assert!(!selected.exists());
        assert_eq!(fs::read(disk).unwrap(), personal);
    }

    #[test]
    fn maintenance_warns_on_failed_cache_deletion_and_retries_after_binding() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempdir().unwrap();
        let (_, requirement) = package_fixture(root.path(), "5");
        let support = root.path().join("support");
        let store = RuntimeStore::new(&support, &root.path().join("cache"), requirement).unwrap();
        let runtime = store.ensure_installed().unwrap();
        let disks = crate::disk_store::DiskStore::new(support).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        let personal = vec![42; 4096];
        fs::write(&disk, &personal).unwrap();
        fs::write(
            disks.default_machine_record_path(),
            serde_json::to_vec(&serde_json::json!({
                "format_version": 4, "source_runtime_version": "5",
                "disk_filename": "runtime.ext4", "seed_sha256": runtime.guest_seed_sha256().unwrap(),
            })).unwrap(),
        ).unwrap();
        let obsolete = store
            .cache
            .join(format!("LimenRuntime-5-{}.tar.zst", "0".repeat(16)));
        fs::write(&obsolete, b"old download").unwrap();
        let permissions = fs::metadata(&store.cache).unwrap().permissions();
        fs::set_permissions(&store.cache, fs::Permissions::from_mode(0o555)).unwrap();
        let result = store.maintain_storage_with_warnings(&disks);
        fs::set_permissions(&store.cache, permissions).unwrap();

        let maintenance = result.unwrap();
        assert_eq!(maintenance.warnings.len(), 1);
        assert!(maintenance.warnings[0].contains("Old downloads"));
        assert!(obsolete.exists());
        assert!(store.installed().unwrap().is_some());
        assert_eq!(fs::read(&disk).unwrap(), personal);
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(disks.default_machine_record_path()).unwrap())
                .unwrap();
        assert_eq!(
            record["runtime_package_sha256"],
            store.requirement.package_sha256
        );
        assert!(
            store
                .maintain_storage_with_warnings(&disks)
                .unwrap()
                .warnings
                .is_empty()
        );
        assert!(!obsolete.exists());
    }

    #[test]
    fn maintenance_keeps_reference_update_and_runtime_failures_fatal() {
        let root = tempdir().unwrap();
        let (_, requirement) = package_fixture(root.path(), "5");
        let support = root.path().join("support");
        let store = RuntimeStore::new(&support, &root.path().join("cache"), requirement).unwrap();
        let runtime = store.ensure_installed().unwrap();
        let disks = crate::disk_store::DiskStore::new(support).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, vec![42; 4096]).unwrap();
        let record = serde_json::to_vec(&serde_json::json!({
            "format_version": 4, "source_runtime_version": "5",
            "disk_filename": "runtime.ext4", "seed_sha256": runtime.guest_seed_sha256().unwrap(),
        }))
        .unwrap();
        let obsolete = store
            .cache
            .join(format!("LimenRuntime-5-{}.tar.zst", "0".repeat(16)));
        fs::write(&obsolete, b"old download").unwrap();
        fs::write(disks.default_machine_record_path(), b"broken reference").unwrap();
        assert!(store.maintain_storage_with_warnings(&disks).is_err());
        assert!(obsolete.exists());

        fs::write(disks.default_machine_record_path(), &record).unwrap();
        let pending = disk.with_file_name("runtime-update");
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join("intent.json"), b"interrupted").unwrap();
        assert!(store.maintain_storage_with_warnings(&disks).is_err());
        assert!(obsolete.exists());
        fs::remove_dir_all(pending).unwrap();

        fs::remove_file(runtime.kernel()).unwrap();
        assert!(store.maintain_storage_with_warnings(&disks).is_err());
        assert!(obsolete.exists());
    }

    #[test]
    fn maintenance_prunes_obsolete_downloads_and_only_marked_install_staging() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let (_, requirement) = package_fixture(root.path(), "5");
        let store = RuntimeStore::new(
            &root.path().join("support"),
            &root.path().join("cache"),
            requirement,
        )
        .unwrap();
        let disks = crate::disk_store::DiskStore::new(root.path().join("support")).unwrap();
        fs::create_dir_all(&store.cache).unwrap();
        fs::create_dir_all(&store.root).unwrap();
        let obsolete = store
            .cache
            .join(format!("LimenRuntime-5-{}.tar.zst.partial", "0".repeat(16)));
        let current = store.cache.join(format!(
            "LimenRuntime-5-{}.tar.zst.partial",
            &store.requirement.package_sha256[..16]
        ));
        fs::write(&obsolete, b"obsolete partial").unwrap();
        fs::write(&current, b"resumable partial").unwrap();
        let unknown = store.cache.join("unknown.tar.zst");
        fs::write(&unknown, b"unknown").unwrap();
        let linked = store
            .cache
            .join(format!("LimenRuntime-5-{}.tar.zst", "1".repeat(16)));
        symlink(&unknown, &linked).unwrap();
        let marked = store.root.join(".install-ABC123");
        fs::create_dir(&marked).unwrap();
        fs::write(marked.join(".limen-install-staging"), b"1\n").unwrap();
        let unmarked = store.root.join(".tmpABC123");
        fs::create_dir(&unmarked).unwrap();
        fs::write(unmarked.join("unknown"), b"unknown").unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(!obsolete.exists());
        assert!(current.exists());
        assert!(unknown.exists());
        assert!(linked.is_symlink());
        assert!(!marked.exists());
        assert!(unmarked.exists());
        fs::remove_file(&current).unwrap(); // The synthetic partial isn't a real package prefix.
        store.ensure_installed().unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(!current.exists());
    }

    #[test]
    fn same_seed_kernel_updates_retain_only_the_selected_package() {
        let root = tempdir().unwrap();
        let (package, mut requirement) = package_fixture(root.path(), "5");
        let old_package_hash = requirement.package_sha256.clone();
        let support = root.path().join("support");
        let cache = root.path().join("cache");
        let first = RuntimeStore::new(&support, &cache, requirement.clone())
            .unwrap()
            .ensure_installed()
            .unwrap();
        let source = root.path().join("source");
        fs::write(source.join(KERNEL_PATH), b"new kernel").unwrap();
        let mut manifest: RuntimeManifest =
            serde_json::from_slice(&fs::read(source.join(MANIFEST_NAME)).unwrap()).unwrap();
        let record = manifest.files.get_mut("kernel").unwrap();
        record.sha256 = sha256_file(&source.join(KERNEL_PATH)).unwrap();
        record.size = 10;
        fs::write(
            source.join(MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(&source)
                .arg("-caf")
                .arg(&package)
                .args([MANIFEST_NAME, KERNEL_PATH, INITRD_PATH, GUEST_SEED_PATH])
                .status()
                .unwrap()
                .success()
        );
        requirement.package_sha256 = sha256_file(&package).unwrap();
        requirement.package_size = fs::metadata(&package).unwrap().len();
        let store = RuntimeStore::new(&support, &cache, requirement.clone()).unwrap();
        let second = store.ensure_installed().unwrap();
        assert_eq!(
            first.guest_seed_sha256().unwrap(),
            second.guest_seed_sha256().unwrap()
        );
        let disks = crate::disk_store::DiskStore::new(support).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, vec![0; 4096]).unwrap();
        let previous = serde_json::json!({"format_version":4,"source_runtime_version":"5","disk_filename":"runtime.ext4","seed_sha256":second.guest_seed_sha256().unwrap(),"runtime_package_sha256":old_package_hash});
        fs::write(
            disks.default_machine_record_path(),
            serde_json::to_vec(&previous).unwrap(),
        )
        .unwrap();
        fs::copy(&disk, disk.with_file_name("update-backup.ext4")).unwrap();
        fs::write(
            disk.with_file_name("update-backup.json"),
            serde_json::to_vec(&serde_json::json!({"disk":disk, "machine_record":previous}))
                .unwrap(),
        )
        .unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(first.root().exists()); // Exact old package needed by the backup, even with an identical seed.
        crate::machine_storage::delete_update_backup(&disks).unwrap();
        store.maintain_storage(&disks).unwrap();
        assert!(!first.root().exists());
        assert!(second.root().exists());
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(disks.default_machine_record_path()).unwrap())
                .unwrap();
        assert_eq!(record["runtime_package_sha256"], requirement.package_sha256);
    }

    #[test]
    fn same_version_different_package_is_not_silently_overwritten() {
        let directory = tempdir().unwrap();
        let (_, mut requirement) = package_fixture(directory.path(), "immutable");
        let support = directory.path().join("support");
        let cache = directory.path().join("cache");
        let store = RuntimeStore::new(&support, &cache, requirement.clone()).unwrap();
        let runtime = store.ensure_installed().unwrap();
        requirement.package_sha256 = "0".repeat(64);
        let changed = RuntimeStore::new(&support, &cache, requirement).unwrap();
        assert!(changed.ensure_installed().is_err());
        assert_eq!(fs::read(runtime.kernel()).unwrap(), b"kernel");
    }

    #[test]
    fn duplicate_archive_members_are_rejected() {
        let directory = tempdir().unwrap();
        let (_, _) = package_fixture(directory.path(), "duplicates");
        let package = directory.path().join("duplicates.tar.zst");
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(directory.path().join("source"))
                .arg("-caf")
                .arg(&package)
                .args([
                    MANIFEST_NAME,
                    KERNEL_PATH,
                    INITRD_PATH,
                    GUEST_SEED_PATH,
                    MANIFEST_NAME
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(validate_archive_members(&package, &SetupControl::default()).is_err());
    }

    #[test]
    fn crafted_runtime_archives_are_rejected_before_extraction() {
        use crate::archive_preflight::tests::Crafted;
        let directory = tempdir().unwrap();
        let base = || {
            Crafted::new()
                .entry(MANIFEST_NAME, b'0', "", b"{}")
                .entry(INITRD_PATH, b'0', "", b"i")
                .entry(GUEST_SEED_PATH, b'0', "", b"s")
        };
        let cases = [
            (
                "symlink",
                base().entry(KERNEL_PATH, b'2', "/etc/passwd", b"").finish(),
            ),
            (
                "hardlink",
                base().entry(KERNEL_PATH, b'1', MANIFEST_NAME, b"").finish(),
            ),
            ("device", base().entry(KERNEL_PATH, b'3', "", b"").finish()),
            ("fifo", base().entry(KERNEL_PATH, b'6', "", b"").finish()),
            (
                "folder",
                base()
                    .entry("kernel/", b'5', "", b"")
                    .entry(KERNEL_PATH, b'0', "", b"k")
                    .finish(),
            ),
            (
                "absolute",
                base().entry("/kernel/Image", b'0', "", b"k").finish(),
            ),
            (
                "dotdot",
                base().entry("kernel/../../Image", b'0', "", b"k").finish(),
            ),
        ];
        for (name, bytes) in cases {
            let package = directory.path().join(format!("{name}.tar"));
            fs::write(&package, bytes).unwrap();
            assert!(
                validate_archive_members(&package, &SetupControl::default()).is_err(),
                "{name}"
            );
        }
        let package = directory.path().join("valid.tar");
        fs::write(&package, base().entry(KERNEL_PATH, b'0', "", b"k").finish()).unwrap();
        let summary = validate_archive_members(&package, &SetupControl::default()).unwrap();
        assert_eq!(summary.expanded_bytes, 5);
    }

    #[test]
    fn runtime_versions_must_name_a_child_directory() {
        for version in [".", "..", "../1", "/1", ""] {
            assert!(validate_version(version).is_err(), "{version}");
        }
        assert!(validate_version("1.0-test").is_ok());
    }
}
