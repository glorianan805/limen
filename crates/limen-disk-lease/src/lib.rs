//! Cross-process ownership and quarantine state for Limen guest disks.
//!
//! [`DiskSession`] is the single Rust ownership contract. Every disk use takes
//! the same path-derived OS lease. Writable sessions additionally persist an
//! active/unclean marker before mutation can begin, and only a verified clean
//! completion by the process that acquired the lease may remove that marker.

use anyhow::{Context, Result, bail};
use rustix::fs::{FlockOperation, flock};
#[cfg(test)]
use rustix::io::{FdFlags, fcntl_getfd};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::os::fd::AsRawFd;
use std::{
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::{
        fd::{AsFd, RawFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Environment variable used to pass the exact writer lease through `exec`.
pub const LEASE_FD_ENV: &str = "LIMEN_DISK_LEASE_FD";

const LOCK_DIRECTORY_NAME: &str = "limen-disk-locks";
const LOCK_FILE_SUFFIX: &str = ".lock";
const UNCLEAN_MARKER_SUFFIX: &str = ".limen-unclean";

/// Whether this session may mutate the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskAccess {
    ReadOnly,
    Writable,
}

impl DiskAccess {
    #[must_use]
    pub const fn requires_unclean_marker(self) -> bool {
        matches!(self, Self::Writable)
    }
}

/// Which process acquired the underlying OS lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskLeaseOwnership {
    Inherited,
    Local,
}

/// Persistent state that decides whether a new writable session may begin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskReuseState {
    Reusable,
    Quarantined,
}

/// Read-only snapshot of the ownership/quarantine state for one disk path.
///
/// This deliberately does not create a lock file or change quarantine state.
/// It exists so callers can present recovery/ownership state without parsing
/// human-readable errors from [`DiskSession::acquire`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskInspection {
    Available { reuse_state: DiskReuseState },
    OwnedElsewhere,
    UnsafeIdentity { message: String },
    InspectionError { message: String },
}

/// One process's complete ownership contract for a guest disk.
///
/// Local writable sessions start reserved but not active. This lets a launcher
/// serialize first creation and validation before it arms the unclean marker.
/// Call [`Self::activate_mutable`] immediately before a writer can start.
///
/// Dropping an active writable session is deliberately *not* clean completion:
/// the marker remains so crashes and uncertain exits fail closed.
#[derive(Debug)]
pub struct DiskSession {
    disk_path: PathBuf,
    access: DiskAccess,
    lease: SessionLease,
    marker_active: bool,
    file_identity: Option<DiskFileIdentity>,
}

/// Exclusive ownership of an already-quarantined disk during explicit recovery.
///
/// This is deliberately narrower than a normal writable [`DiskSession`]. It can
/// only be acquired while the quarantine marker is present, keeps the same
/// cross-process lease for the entire recovery attempt, and is the only Rust API
/// that may clear an existing quarantine marker. The clear is coupled to a
/// caller-supplied durable finalization step so a record-finalization failure
/// restores quarantine before ownership is released.
#[derive(Debug)]
pub struct DiskRecoverySession {
    session: DiskSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiskFileIdentity {
    device: u64,
    inode: u64,
}

#[derive(Debug)]
enum SessionLease {
    Inherited { file: File },
    Local(DiskLease),
}

impl DiskSession {
    /// Acquire a new process-local lease for a disk.
    ///
    /// Launchers should use this constructor so an unrelated inherited-lease
    /// environment variable can never change who owns their disk session.
    ///
    /// # Errors
    ///
    /// Returns an error for a conflicting owner, unsafe path identity, or a
    /// quarantined disk requested for writable use.
    pub fn acquire(disk_path: &Path, access: DiskAccess) -> Result<Self> {
        Self::open_with_inherited_fd(disk_path, access, None)
    }

    /// Reserve a disk using the process-local lease or a validated inherited
    /// lease advertised by [`LEASE_FD_ENV`].
    ///
    /// A quarantined disk rejects a new writable owner. Read-only/validation
    /// use is allowed while quarantined, but still takes the exclusive OS lease
    /// so it cannot race a live writer.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed inherited state, a conflicting owner,
    /// or a quarantined disk requested for new writable use.
    pub fn open(disk_path: &Path, access: DiskAccess) -> Result<Self> {
        Self::open_with_inherited_fd(disk_path, access, inherited_lease_fd()?)
    }

    fn open_with_inherited_fd(
        disk_path: &Path,
        access: DiskAccess,
        inherited_fd: Option<RawFd>,
    ) -> Result<Self> {
        Self::open_with_inherited_fd_policy(disk_path, access, inherited_fd, false)
    }

    fn open_with_inherited_fd_policy(
        disk_path: &Path,
        access: DiskAccess,
        inherited_fd: Option<RawFd>,
        allow_quarantined_writable: bool,
    ) -> Result<Self> {
        let disk_path = disk_identity_path(disk_path)?;
        let file_identity = current_disk_file_identity(&disk_path)?;
        if let Some(fd) = inherited_fd {
            let inherited_file = inherited_lease_file(&disk_path, fd)?;
            let marker_active = access.requires_unclean_marker();
            if marker_active
                && disk_reuse_state_absolute(&disk_path)? != DiskReuseState::Quarantined
            {
                bail!(
                    "inherited writable lease for {} is missing its active/unclean marker",
                    disk_path.display()
                );
            }
            return Ok(Self {
                disk_path,
                access,
                lease: SessionLease::Inherited {
                    file: inherited_file,
                },
                marker_active,
                file_identity,
            });
        }

        let lease = DiskLease::acquire(&disk_path)?;
        if access.requires_unclean_marker()
            && disk_reuse_state_absolute(&disk_path)? == DiskReuseState::Quarantined
            && !allow_quarantined_writable
        {
            bail!(
                "disk is quarantined after an active or unclean session: {}; inspect/recover it before writable reuse",
                disk_path.display()
            );
        }
        Ok(Self {
            disk_path,
            access,
            lease: SessionLease::Local(lease),
            marker_active: false,
            file_identity,
        })
    }

    #[must_use]
    pub fn disk_path(&self) -> &Path {
        &self.disk_path
    }

    #[must_use]
    pub const fn access(&self) -> DiskAccess {
        self.access
    }

    #[must_use]
    pub const fn requires_unclean_marker(&self) -> bool {
        self.access.requires_unclean_marker()
    }

    #[must_use]
    pub fn lease_ownership(&self) -> DiskLeaseOwnership {
        match &self.lease {
            SessionLease::Inherited { .. } => DiskLeaseOwnership::Inherited,
            SessionLease::Local(_) => DiskLeaseOwnership::Local,
        }
    }

    #[must_use]
    pub const fn marker_active(&self) -> bool {
        self.marker_active
    }

    /// Observe the persistent marker without changing it.
    ///
    /// # Errors
    ///
    /// Returns an error when marker metadata cannot be inspected.
    pub fn reuse_state(&self) -> Result<DiskReuseState> {
        disk_reuse_state_absolute(&self.disk_path)
    }

    /// Revalidate the exact file identity captured when this lease was taken.
    ///
    /// This detects a path replacement even when the replacement has the same
    /// canonical pathname. It is intended for long-running recovery and
    /// shutdown boundaries where clearing quarantine for a different inode
    /// would be unsafe.
    ///
    /// # Errors
    ///
    /// Returns an error if the pathname, device, or inode no longer matches the
    /// disk this session originally leased.
    pub fn validate_identity(&self) -> Result<()> {
        let current_path = disk_identity_path(&self.disk_path)?;
        if current_path != self.disk_path {
            bail!(
                "disk path identity changed after the lease was acquired: expected {}, found {}",
                self.disk_path.display(),
                current_path.display()
            );
        }
        let current_identity = current_disk_file_identity(&self.disk_path)?;
        if current_identity != self.file_identity {
            bail!(
                "disk file identity changed after the lease was acquired: {}",
                self.disk_path.display()
            );
        }
        Ok(())
    }

    /// Arm the persistent marker before a writable session can mutate the disk.
    ///
    /// This is idempotent for an already-active inherited or local writable
    /// session. It is invalid for a read-only/validation session.
    ///
    /// # Errors
    ///
    /// Returns an error if the session is read-only or the marker cannot be
    /// durably written.
    pub fn activate_mutable(&mut self) -> Result<()> {
        if self.access != DiskAccess::Writable {
            bail!("cannot activate mutation for a read-only disk session");
        }
        if self.marker_active {
            return Ok(());
        }
        let current_identity = disk_identity_path(&self.disk_path)?;
        if current_identity != self.disk_path {
            bail!(
                "disk path identity changed after the lease was acquired: expected {}, found {}",
                self.disk_path.display(),
                current_identity.display()
            );
        }
        let current_file_identity = current_disk_file_identity(&self.disk_path)?;
        if let Some(expected) = self.file_identity {
            if Some(expected) != current_file_identity {
                bail!(
                    "disk file identity changed before mutation began: {}",
                    self.disk_path.display()
                );
            }
        } else if let Some(current_file_identity) = current_file_identity {
            self.file_identity = Some(current_file_identity);
        }
        match &self.lease {
            SessionLease::Inherited { .. } => {
                bail!("inherited writable disk session was not marked active by its owner")
            }
            SessionLease::Local(_) => {
                write_unclean_marker(&self.disk_path)?;
                self.marker_active = true;
                Ok(())
            }
        }
    }

    /// Create a temporary child handoff for this lease.
    ///
    /// The session's primary descriptor remains `CLOEXEC`. The handoff file is
    /// mapped to the child's stdin by `Command`, avoiding a process-global
    /// window where an unrelated concurrent spawn could inherit the lease.
    ///
    /// # Errors
    ///
    /// Returns an error if descriptor flags cannot be read or changed.
    pub fn prepare_child_inheritance(&self) -> Result<ChildLeaseInheritance> {
        let source = match &self.lease {
            SessionLease::Inherited { file } => file,
            SessionLease::Local(lease) => &lease.file,
        };
        let file = source
            .try_clone()
            .context("could not duplicate disk lease for child inheritance")?;
        Ok(ChildLeaseInheritance { file })
    }

    /// Finish after a verified clean teardown, or after proving that no writer
    /// process was successfully started.
    ///
    /// Only the process that locally acquired and activated a writable lease
    /// removes the marker. An inherited child never clears its parent's marker.
    ///
    /// # Errors
    ///
    /// Returns an error if an owned active marker cannot be removed.
    pub fn finish_clean(mut self) -> Result<()> {
        if self.marker_active && matches!(&self.lease, SessionLease::Local(_)) {
            self.validate_identity()?;
            clear_unclean_marker(&self.disk_path)?;
            self.marker_active = false;
        }
        Ok(())
    }

    /// Finalize maintenance metadata while retaining exclusive ownership.
    /// Finalization runs before marker clearing, so a crash cannot leave an
    /// update intent eligible for metadata restoration beside a bootable disk.
    /// # Errors
    /// Returns identity, marker or finalization errors.
    pub fn finish_clean_with(mut self, finalize: impl FnOnce() -> Result<()>) -> Result<()> {
        self.validate_identity()?;
        if !self.marker_active || !matches!(&self.lease, SessionLease::Local(_)) {
            bail!("maintenance finalization requires an active local writable session");
        }
        finalize()?;
        self.validate_identity()?;
        clear_unclean_marker(&self.disk_path)?;
        self.marker_active = false;
        Ok(())
    }

    /// Finish an uncertain, failed, or forced session without clearing
    /// quarantine. Consuming the value releases any locally owned OS lease.
    pub fn finish_uncertain(self) {
        drop(self);
    }

    #[cfg(test)]
    fn raw_fd(&self) -> RawFd {
        match &self.lease {
            SessionLease::Inherited { file } => file.as_raw_fd(),
            SessionLease::Local(lease) => lease.file.as_raw_fd(),
        }
    }
}

impl DiskRecoverySession {
    /// Keep the exclusive lease in a recovery utility even if its owner dies.
    /// # Errors
    /// Returns identity/quarantine or descriptor duplication errors.
    pub fn prepare_child_inheritance(&self) -> Result<ChildLeaseInheritance> {
        self.verify_identity_and_quarantine()?;
        self.session.prepare_child_inheritance()
    }
    /// Acquire exclusive recovery ownership of an existing quarantined disk.
    ///
    /// # Errors
    ///
    /// Returns an error for live ownership, unsafe identity, missing quarantine,
    /// or a non-regular/missing disk.
    pub fn acquire(disk_path: &Path) -> Result<Self> {
        let session = DiskSession::open_with_inherited_fd_policy(
            disk_path,
            DiskAccess::Writable,
            None,
            true,
        )?;
        if session.reuse_state()? != DiskReuseState::Quarantined {
            bail!(
                "explicit recovery requires a quarantined disk: {}",
                session.disk_path().display()
            );
        }
        let metadata = fs::metadata(session.disk_path()).with_context(|| {
            format!(
                "could not inspect quarantined disk {}",
                session.disk_path().display()
            )
        })?;
        if !metadata.is_file() {
            bail!(
                "quarantined recovery target is not a regular file: {}",
                session.disk_path().display()
            );
        }
        Ok(Self { session })
    }

    #[must_use]
    pub fn disk_path(&self) -> &Path {
        self.session.disk_path()
    }

    /// Revalidate both path identity and the original file object while the
    /// exclusive recovery lease is held.
    ///
    /// # Errors
    ///
    /// Returns an error if the path is replaced, aliased, removed, or loses its
    /// quarantine marker during recovery.
    pub fn verify_identity_and_quarantine(&self) -> Result<()> {
        self.session.validate_identity()?;
        if self.session.reuse_state()? != DiskReuseState::Quarantined {
            bail!(
                "disk quarantine state changed during recovery: {}",
                self.session.disk_path().display()
            );
        }
        Ok(())
    }

    /// Clear quarantine after verified recovery and durably finalize the
    /// caller's recovery record while this lease is still held.
    ///
    /// Finalize while quarantine still blocks all VM starts, then clear it.
    /// Failure leaves quarantine in place. There is no raw clear primitive.
    ///
    /// # Errors
    ///
    /// Returns an error if identity/quarantine changed, marker clearing fails,
    /// or finalization fails.
    pub fn complete_verified_recovery(
        self,
        finalize_recovered_record: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.verify_identity_and_quarantine()?;
        finalize_recovered_record()
            .context("recovery record finalization failed; disk remains quarantined")?;
        self.verify_identity_and_quarantine()?;
        clear_unclean_marker(self.session.disk_path())?;
        Ok(())
    }
}

/// RAII scope for passing a duplicated disk lease through one child spawn.
#[derive(Debug)]
pub struct ChildLeaseInheritance {
    file: File,
}

impl ChildLeaseInheritance {
    /// # Errors
    /// Returns an error if the lease descriptor cannot be duplicated.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
        })
    }
    /// Map the lease to child stdin using the shared protocol key.
    ///
    /// Consuming the handoff transfers its file into `Command`; no descriptor
    /// in the parent has `CLOEXEC` cleared.
    pub fn configure_command(self, command: &mut Command) {
        command.stdin(Stdio::from(self.file));
        command.env(LEASE_FD_ENV, rustix::stdio::raw_stdin().to_string());
    }
}

/// Inspect whether a persistent active/unclean marker exists for a disk.
///
/// # Errors
///
/// Returns an error when marker metadata cannot be inspected.
pub fn disk_reuse_state(disk_path: &Path) -> Result<DiskReuseState> {
    disk_reuse_state_absolute(&disk_identity_path(disk_path)?)
}

/// Inspect ownership and quarantine without creating files or mutating state.
///
/// The result is intentionally typed: ownership contention and unsafe disk
/// identity are application states, not strings for callers to interpret.
#[must_use]
pub fn inspect_disk(disk_path: &Path) -> DiskInspection {
    let identity = match inspect_disk_identity(disk_path) {
        DiskIdentityInspection::Resolved(path) => path,
        DiskIdentityInspection::Unsafe(message) => {
            return DiskInspection::UnsafeIdentity { message };
        }
        DiskIdentityInspection::Error(message) => {
            return DiskInspection::InspectionError { message };
        }
    };
    let reuse_state = match disk_reuse_state_absolute(&identity) {
        Ok(state) => state,
        Err(error) => {
            return DiskInspection::InspectionError {
                message: format!("{error:#}"),
            };
        }
    };
    let lock_path = lock_path_for_identity(&identity);
    let file = match OpenOptions::new().read(true).write(true).open(&lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DiskInspection::Available { reuse_state };
        }
        Err(error) => {
            return DiskInspection::InspectionError {
                message: format!(
                    "could not inspect disk lease {}: {error}",
                    lock_path.display()
                ),
            };
        }
    };
    // A shared probe never makes a concurrent inspection or owner look busy.
    match flock(file.as_fd(), FlockOperation::NonBlockingLockShared) {
        Ok(()) => DiskInspection::Available { reuse_state },
        Err(error)
            if error == rustix::io::Errno::WOULDBLOCK || error == rustix::io::Errno::AGAIN =>
        {
            DiskInspection::OwnedElsewhere
        }
        Err(error) => DiskInspection::InspectionError {
            message: format!(
                "could not inspect ownership of disk {}: {error}",
                identity.display()
            ),
        },
    }
}

/// Persistent marker path for an active or unclean session.
#[must_use]
pub fn dirty_marker_path(disk_path: &Path) -> PathBuf {
    let mut name = disk_path.file_name().unwrap_or_default().to_os_string();
    name.push(UNCLEAN_MARKER_SUFFIX);
    disk_path.with_file_name(name)
}

#[derive(Debug)]
struct DiskLease {
    file: File,
}

impl DiskLease {
    fn acquire(disk_path: &Path) -> Result<Self> {
        let lock_path = lock_path_for_identity(disk_path);
        let parent = lock_path
            .parent()
            .context("disk lease path has no parent directory")?;
        fs::create_dir_all(parent).with_context(|| {
            format!("could not create disk-lease directory {}", parent.display())
        })?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("could not open disk lease {}", lock_path.display()))?;
        lock_exclusive_after_release_grace(&file).with_context(|| {
            format!(
                "disk is already owned by another Limen process: {}",
                disk_path.display()
            )
        })?;
        Ok(Self { file })
    }
}

/// How long a just-released lease may still look held.
///
/// XNU copies the whole descriptor table into a child before closing its
/// `CLOEXEC` entries, so a process spawned on any thread briefly references a
/// lease this process has already dropped, and a concurrent inspection holds
/// a momentary shared lock. A real owner holds the lease far longer.
const RELEASE_GRACE: Duration = Duration::from_millis(250);

fn lock_exclusive_after_release_grace(file: &File) -> rustix::io::Result<()> {
    let deadline = Instant::now() + RELEASE_GRACE;
    loop {
        match flock(file.as_fd(), FlockOperation::NonBlockingLockExclusive) {
            Err(error)
                if (error == rustix::io::Errno::WOULDBLOCK
                    || error == rustix::io::Errno::AGAIN)
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
}

fn inherited_lease_fd() -> Result<Option<RawFd>> {
    let Some(value) = env::var_os(LEASE_FD_ENV) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .context("inherited disk-lease fd is not valid UTF-8")?;
    let fd: RawFd = value
        .parse()
        .with_context(|| format!("invalid inherited disk-lease fd: {value}"))?;
    if fd < 0 {
        bail!("inherited disk-lease fd must be non-negative");
    }
    Ok(Some(fd))
}

fn inherited_lease_file(disk_path: &Path, fd: RawFd) -> Result<File> {
    let expected = lock_path_for_identity(disk_path);
    let expected_metadata = fs::metadata(&expected).with_context(|| {
        format!(
            "could not inspect expected disk lease {}",
            expected.display()
        )
    })?;
    let inherited = PathBuf::from(format!("/dev/fd/{fd}"));
    let inherited_file = File::open(&inherited)
        .with_context(|| format!("inherited disk-lease fd {fd} is not open"))?;
    let inherited_metadata = inherited_file
        .metadata()
        .with_context(|| format!("could not inspect inherited disk-lease fd {fd}"))?;
    if expected_metadata.dev() != inherited_metadata.dev()
        || expected_metadata.ino() != inherited_metadata.ino()
    {
        bail!(
            "inherited disk-lease fd {fd} does not match the lease for {}",
            disk_path.display()
        );
    }
    if fd == rustix::stdio::raw_stdin() {
        let dev_null = File::open("/dev/null")
            .context("could not open /dev/null while finalizing inherited disk-lease handoff")?;
        rustix::stdio::dup2_stdin(&dev_null)
            .context("could not release inherited disk lease from VMM stdin")?;
    }
    Ok(inherited_file)
}

fn disk_reuse_state_absolute(disk_path: &Path) -> Result<DiskReuseState> {
    let marker = dirty_marker_path(disk_path);
    match fs::metadata(&marker) {
        Ok(_) => Ok(DiskReuseState::Quarantined),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DiskReuseState::Reusable),
        Err(error) => Err(error).with_context(|| {
            format!(
                "could not inspect disk quarantine marker {}",
                marker.display()
            )
        }),
    }
}

fn write_unclean_marker(disk_path: &Path) -> Result<()> {
    let marker = dirty_marker_path(disk_path);
    if let Some(parent) = marker.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "could not create disk marker directory {}",
                parent.display()
            )
        })?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&marker)
        .with_context(|| {
            format!(
                "could not write disk quarantine marker {}",
                marker.display()
            )
        })?;
    writeln!(file, "limen-session-state=unclean")?;
    writeln!(file, "disk={}", disk_path.display())?;
    writeln!(
        file,
        "reason=mutable disk session active or not yet verified clean"
    )?;
    file.sync_all()
        .with_context(|| format!("could not sync disk quarantine marker {}", marker.display()))?;
    Ok(())
}

fn clear_unclean_marker(disk_path: &Path) -> Result<()> {
    let marker = dirty_marker_path(disk_path);
    match fs::remove_file(&marker) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "could not clear disk quarantine marker {}",
                marker.display()
            )
        }),
    }
}

fn lock_path_for_identity(disk_path: &Path) -> PathBuf {
    let bytes = disk_path.as_os_str().as_encoded_bytes();
    let digest = Sha256::digest(bytes);
    let mut name = String::with_capacity(digest.len() * 2 + LOCK_FILE_SUFFIX.len());
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut name, "{byte:02x}").expect("writing to String cannot fail");
    }
    name.push_str(LOCK_FILE_SUFFIX);
    env::temp_dir().join(LOCK_DIRECTORY_NAME).join(name)
}

fn disk_identity_path(path: &Path) -> Result<PathBuf> {
    match inspect_disk_identity(path) {
        DiskIdentityInspection::Resolved(path) => Ok(path),
        DiskIdentityInspection::Unsafe(message) | DiskIdentityInspection::Error(message) => {
            bail!(message)
        }
    }
}

#[derive(Debug)]
enum DiskIdentityInspection {
    Resolved(PathBuf),
    Unsafe(String),
    Error(String),
}

fn inspect_disk_identity(path: &Path) -> DiskIdentityInspection {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        let current = match env::current_dir() {
            Ok(current) => current,
            Err(error) => {
                return DiskIdentityInspection::Error(format!(
                    "could not resolve current directory for disk lease: {error}"
                ));
            }
        };
        current.join(path)
    };
    match fs::canonicalize(&absolute) {
        Ok(canonical) => match unsafe_identity_reason(&canonical) {
            Ok(Some(message)) => DiskIdentityInspection::Unsafe(message),
            Ok(None) => DiskIdentityInspection::Resolved(canonical),
            Err(error) => DiskIdentityInspection::Error(format!("{error:#}")),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match canonicalize_missing_path(&absolute) {
                Ok(path) => DiskIdentityInspection::Resolved(path),
                Err(error) => DiskIdentityInspection::Error(format!("{error:#}")),
            }
        }
        Err(error) => DiskIdentityInspection::Error(format!(
            "could not resolve disk path {}: {error}",
            absolute.display()
        )),
    }
}

fn canonicalize_missing_path(path: &Path) -> Result<PathBuf> {
    let mut ancestor = path;
    let mut missing = Vec::<OsString>::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(mut canonical) => {
                for component in missing.iter().rev() {
                    canonical.push(component);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let component = ancestor.file_name().with_context(|| {
                    format!("could not resolve missing disk path {}", path.display())
                })?;
                missing.push(component.to_os_string());
                ancestor = ancestor.parent().with_context(|| {
                    format!("could not resolve missing disk path {}", path.display())
                })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "could not resolve disk path ancestor {}",
                        ancestor.display()
                    )
                });
            }
        }
    }
}

fn unsafe_identity_reason(path: &Path) -> Result<Option<String>> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("could not inspect disk path identity {}", path.display()))?;
    if metadata.is_file() && metadata.nlink() > 1 {
        return Ok(Some(format!(
            "refusing disk path with multiple hard-link aliases: {}",
            path.display()
        )));
    }
    Ok(None)
}

fn current_disk_file_identity(path: &Path) -> Result<Option<DiskFileIdentity>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(DiskFileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error)
            .with_context(|| format!("could not inspect disk file identity {}", path.display())),
    }
}

#[cfg(test)]
fn fd_flags(file: &File) -> Result<FdFlags> {
    fcntl_getfd(file.as_fd()).context("could not read disk-lease fd flags")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    const INHERITED_STDIO_HELPER_DISK_ENV: &str = "LIMEN_DISK_LEASE_TEST_HELPER_DISK";

    fn reacquire_after_concurrent_forks_quiesce(disk: &Path) -> DiskSession {
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match DiskSession::open_with_inherited_fd(disk, DiskAccess::Writable, None) {
                Ok(session) => return session,
                Err(_error) if Instant::now() < deadline => {
                    // macOS flock state is inherited across fork. A different
                    // test thread spawning a child may transiently retain this
                    // CLOEXEC fd until that child reaches exec.
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("lease did not release after fork/exec quiesced: {error:#}"),
            }
        }
    }

    #[test]
    fn rejects_a_second_owner_for_the_same_disk_path() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let first = DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).unwrap();
        let SessionLease::Local(first_lease) = &first.lease else {
            unreachable!("locally opened test session must own its lease")
        };
        assert!(
            fd_flags(&first_lease.file)
                .unwrap()
                .contains(FdFlags::CLOEXEC),
            "primary lease fd must never be inherited across exec"
        );
        assert!(DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).is_err());
        drop(first);
        reacquire_after_concurrent_forks_quiesce(&disk);
    }

    #[test]
    fn a_lease_released_moments_ago_can_be_acquired() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let first = DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            drop(first);
        });
        // Inspection must never make the owner or a waiting acquirer look busy.
        assert_eq!(inspect_disk(&disk), DiskInspection::OwnedElsewhere);
        DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).unwrap();
        release.join().unwrap();
    }

    #[test]
    fn uncertain_writable_completion_quarantines_but_read_only_can_inspect() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut session =
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).unwrap();
        assert_eq!(session.reuse_state().unwrap(), DiskReuseState::Reusable);
        session.activate_mutable().unwrap();
        assert_eq!(session.reuse_state().unwrap(), DiskReuseState::Quarantined);
        session.finish_uncertain();

        assert!(DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).is_err());
        let read_only =
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::ReadOnly, None).unwrap();
        assert_eq!(
            read_only.reuse_state().unwrap(),
            DiskReuseState::Quarantined
        );
        read_only.finish_clean().unwrap();
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn verified_clean_local_completion_clears_quarantine() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut session =
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).unwrap();
        session.activate_mutable().unwrap();
        session.finish_clean().unwrap();
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
    }

    #[test]
    fn inherited_writable_session_requires_parent_marker_and_never_clears_it() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut parent =
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, None).unwrap();
        let fd = parent.raw_fd();

        assert!(
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, Some(fd)).is_err()
        );
        parent.activate_mutable().unwrap();
        let child =
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::Writable, Some(fd)).unwrap();
        assert_eq!(child.lease_ownership(), DiskLeaseOwnership::Inherited);
        assert!(child.marker_active());
        child.finish_clean().unwrap();
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );

        parent.finish_clean().unwrap();
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
    }

    #[test]
    fn inherited_fd_must_match_the_exact_path_lease() {
        let directory = tempdir().unwrap();
        let first_disk = directory.path().join("first.ext4");
        let second_disk = directory.path().join("second.ext4");
        let first =
            DiskSession::open_with_inherited_fd(&first_disk, DiskAccess::ReadOnly, None).unwrap();
        let _second =
            DiskSession::open_with_inherited_fd(&second_disk, DiskAccess::ReadOnly, None).unwrap();
        assert!(
            DiskSession::open_with_inherited_fd(
                &second_disk,
                DiskAccess::ReadOnly,
                Some(first.raw_fd())
            )
            .is_err()
        );
    }

    #[test]
    fn child_inheritance_never_changes_the_primary_descriptor_flags() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let session =
            DiskSession::open_with_inherited_fd(&disk, DiskAccess::ReadOnly, None).unwrap();
        let SessionLease::Local(lease) = &session.lease else {
            unreachable!("test session must own its lease")
        };
        let original = fd_flags(&lease.file).unwrap();
        let inheritance = session.prepare_child_inheritance().unwrap();
        assert_eq!(fd_flags(&lease.file).unwrap(), original);
        assert!(
            fd_flags(&inheritance.file)
                .unwrap()
                .contains(FdFlags::CLOEXEC)
        );
        drop(inheritance);
        assert_eq!(fd_flags(&lease.file).unwrap(), original);
    }

    #[test]
    fn symlink_aliases_resolve_to_one_lock_identity() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let alias = directory.path().join("runtime-alias.ext4");
        fs::write(&disk, b"disk").unwrap();
        symlink(&disk, &alias).unwrap();

        let _owner = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap();
        assert!(DiskSession::acquire(&alias, DiskAccess::ReadOnly).is_err());
    }

    #[test]
    fn missing_disk_under_a_symlinked_parent_has_one_lock_identity() {
        let directory = tempdir().unwrap();
        let real_parent = directory.path().join("real");
        let alias_parent = directory.path().join("alias");
        fs::create_dir(&real_parent).unwrap();
        symlink(&real_parent, &alias_parent).unwrap();
        let real_disk = real_parent.join("runtime.ext4");
        let alias_disk = alias_parent.join("runtime.ext4");

        let _owner = DiskSession::acquire(&alias_disk, DiskAccess::ReadOnly).unwrap();
        assert!(DiskSession::acquire(&real_disk, DiskAccess::ReadOnly).is_err());
    }

    #[test]
    fn hard_link_aliases_are_rejected_fail_closed() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let alias = directory.path().join("runtime-hardlink.ext4");
        fs::write(&disk, b"disk").unwrap();
        fs::hard_link(&disk, &alias).unwrap();

        let error = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap_err();
        assert!(error.to_string().contains("hard-link aliases"));
    }

    #[test]
    fn mutable_activation_rejects_a_hard_link_added_after_reservation() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let alias = directory.path().join("runtime-hardlink.ext4");
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        fs::write(&disk, b"disk").unwrap();
        fs::hard_link(&disk, &alias).unwrap();

        let error = session.activate_mutable().unwrap_err();

        assert!(error.to_string().contains("hard-link aliases"));
        assert!(!dirty_marker_path(&disk).exists());
    }

    #[test]
    fn mutable_activation_rejects_a_symlink_replacement_after_reservation() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let replacement = directory.path().join("replacement.ext4");
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        fs::write(&replacement, b"disk").unwrap();
        symlink(&replacement, &disk).unwrap();

        let error = session.activate_mutable().unwrap_err();

        assert!(error.to_string().contains("disk path identity changed"));
        assert!(!dirty_marker_path(&disk).exists());
    }

    #[test]
    fn child_inheritance_survives_exec_without_exporting_the_primary_fd() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let session = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap();
        let SessionLease::Local(lease) = &session.lease else {
            unreachable!("test session must own its lease")
        };
        let primary_flags = fd_flags(&lease.file).unwrap();
        let inheritance = session.prepare_child_inheritance().unwrap();
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "test \"$LIMEN_DISK_LEASE_FD\" = 0 && test -e /dev/fd/0",
        ]);
        inheritance.configure_command(&mut command);

        let status = command.status().unwrap();

        assert!(status.success());
        assert_eq!(fd_flags(&lease.file).unwrap(), primary_flags);
    }

    #[test]
    fn inherited_child_fd_keeps_the_lease_alive_after_parent_session_drop() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let session = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap();
        let inheritance = session.prepare_child_inheritance().unwrap();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 1"]);
        inheritance.configure_command(&mut command);
        let mut child = command.spawn().unwrap();
        drop(command);

        drop(session);
        assert!(DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err());

        assert!(child.wait().unwrap().success());
        reacquire_after_concurrent_forks_quiesce(&disk);
    }

    #[test]
    fn inherited_stdio_handoff_does_not_leak_lease_to_descendant() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let session = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap();
        let inheritance = session.prepare_child_inheritance().unwrap();
        let mut helper = Command::new(std::env::current_exe().unwrap());
        helper
            .args([
                "--ignored",
                "--exact",
                "tests::inherited_stdio_helper_rearms_cloexec_before_descendant_spawn",
            ])
            .env(INHERITED_STDIO_HELPER_DISK_ENV, &disk);
        inheritance.configure_command(&mut helper);

        let status = helper.status().unwrap();
        drop(helper);
        assert!(status.success());
        drop(session);

        // The helper intentionally leaves a one-second descendant alive. If
        // fd 0 or the helper's owned duplicate leaked across that exec, this
        // bounded reacquire would remain blocked until the descendant exited.
        reacquire_after_concurrent_forks_quiesce(&disk);
    }

    #[test]
    #[ignore = "subprocess helper for inherited_stdio_handoff_does_not_leak_lease_to_descendant"]
    fn inherited_stdio_helper_rearms_cloexec_before_descendant_spawn() {
        let Some(disk) = std::env::var_os(INHERITED_STDIO_HELPER_DISK_ENV) else {
            return;
        };
        let session = DiskSession::open(Path::new(&disk), DiskAccess::ReadOnly).unwrap();
        let SessionLease::Inherited { file } = &session.lease else {
            panic!("stdio helper must consume the inherited lease")
        };
        assert!(
            fd_flags(file).unwrap().contains(FdFlags::CLOEXEC),
            "VMM-owned duplicate must not leak to helper processes"
        );

        let status = Command::new("/bin/sh")
            .args(["-c", "sleep 1 </dev/null >/dev/null 2>&1 &"])
            .status()
            .unwrap();
        assert!(status.success());
        drop(session);
    }

    #[test]
    fn read_only_inspection_does_not_create_a_lock_file() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let identity = disk_identity_path(&disk).unwrap();
        let lock = lock_path_for_identity(&identity);
        let _ = fs::remove_file(&lock);

        assert_eq!(
            inspect_disk(&disk),
            DiskInspection::Available {
                reuse_state: DiskReuseState::Reusable
            }
        );
        assert!(!lock.exists());
        assert!(!disk.exists());
    }

    #[test]
    fn inspection_distinguishes_live_owner_from_quarantine() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        session.activate_mutable().unwrap();

        assert_eq!(inspect_disk(&disk), DiskInspection::OwnedElsewhere);
        session.finish_uncertain();
        assert_eq!(
            inspect_disk(&disk),
            DiskInspection::Available {
                reuse_state: DiskReuseState::Quarantined
            }
        );
    }

    #[test]
    fn inspection_reports_unsafe_identity_without_acquiring_it() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let alias = directory.path().join("runtime-alias.ext4");
        fs::write(&disk, b"disk").unwrap();
        fs::hard_link(&disk, &alias).unwrap();

        assert!(matches!(
            inspect_disk(&disk),
            DiskInspection::UnsafeIdentity { .. }
        ));
    }

    #[test]
    fn maintenance_finalization_retains_lease_and_restores_quarantine_on_failure() {
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk.ext4");
        fs::write(&disk, vec![0; 4096]).unwrap();
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        session.activate_mutable().unwrap();
        assert!(
            session
                .finish_clean_with(|| {
                    assert!(DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err());
                    bail!("metadata sync failed")
                })
                .is_err()
        );
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
        DiskRecoverySession::acquire(&disk)
            .unwrap()
            .complete_verified_recovery(|| Ok(()))
            .unwrap();
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        session.activate_mutable().unwrap();
        session
            .finish_clean_with(|| {
                assert!(DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err());
                Ok(())
            })
            .unwrap();
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
    }
}
