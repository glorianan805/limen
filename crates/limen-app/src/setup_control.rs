//! Bounded progress and cancellation for first-use runtime preparation.
//!
//! Only the preparation worker spawns/owns these child processes. The `AppKit`
//! thread reads one latest status and requests cancellation without blocking.

use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Most output a setup utility's result may carry back to the app.
const MAX_CAPTURE_BYTES: u64 = 4 * 1024 * 1024;
/// Most diagnostic output a setup utility may write while it runs. Helpers
/// write to private temporary files that are only read back up to
/// `MAX_CAPTURE_BYTES` afterwards, so this limit is checked on every poll:
/// a corrupt input that makes tar, debugfs or e2fsck print forever is
/// stopped instead of filling the Mac's disk. Filtered stderr may contain
/// many ignorable lines, hence the headroom over the read-back limit.
const MAX_PRODUCED_DIAGNOSTIC_BYTES: u64 = 16 * MAX_CAPTURE_BYTES;
const EXCESSIVE_OUTPUT: &str = "Limen setup utility produced excessive diagnostic output";

/// Fail once a running helper's captured output passes its limit.
fn check_produced(file: &fs::File, limit: u64) -> Result<()> {
    if file.metadata()?.len() > limit {
        bail!(EXCESSIVE_OUTPUT);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct ParallelDownloadProgress<'a> {
    parts: &'a [(PathBuf, u64)],
    completed: u64,
    total: u64,
}

/// Resolve a setup click against the current main-thread state, not the state
/// from an earlier drawing/accessibility snapshot. In particular, a late Cancel
/// after completion must never become a second Start and replace a live relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupAction {
    Ignore,
    Cancel,
    Resume,
}

impl SetupAction {
    #[must_use]
    #[allow(clippy::fn_params_excessive_bools)] // Independent AppKit snapshot flags; all combinations tested.
    pub const fn resolve(
        visible: bool,
        preparing: bool,
        owns_process: bool,
        terminating: bool,
    ) -> Self {
        if !visible || owns_process || terminating {
            Self::Ignore
        } else if preparing {
            Self::Cancel
        } else {
            Self::Resume
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SetupProgress {
    #[default]
    Checking,
    Downloading {
        received: u64,
        total: u64,
    },
    Verifying,
    Installing,
    CreatingMachine,
    MigratingMachine {
        source: u8,
        target: u8,
    },
    /// Counts describe this phase only; zero total means work is still being discovered.
    UpdatingMachine {
        phase: &'static str,
        completed: u64,
        total: u64,
        bytes: bool,
    },
    Cancelling,
}

impl SetupProgress {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Checking => "Getting ready…".to_owned(),
            Self::Downloading { received, total } if *total > 0 => format!(
                "Downloading… {} of {} MB ({}%)",
                received.min(total) / 1_000_000,
                total.div_ceil(1_000_000),
                percent(*received, *total),
            ),
            Self::Downloading { .. } => "Downloading Limen…".to_owned(),
            Self::Verifying => "Verifying download…".to_owned(),
            Self::Installing => "Installing…".to_owned(),
            Self::CreatingMachine => "Setting up Limen…".to_owned(),
            Self::MigratingMachine { .. } => "Updating Limen…".to_owned(),
            Self::UpdatingMachine {
                phase,
                completed,
                total,
                bytes,
            } => {
                if *total == 0 && *completed == 0 {
                    format!("{phase}…")
                } else if *total == 0 {
                    format!("{phase}… {completed} so far")
                } else if *bytes {
                    format!("{phase}… {}%", percent(*completed, *total))
                } else {
                    format!("{phase}… {completed} of {total}")
                }
            }
            Self::Cancelling => "Cancelling…".to_owned(),
        }
    }
}

fn percent(completed: u64, total: u64) -> u64 {
    u64::try_from(u128::from(completed.min(total)) * 100 / u128::from(total.max(1))).unwrap_or(100)
}

/// An acknowledged worker cancellation, distinct from a late Cancel request.
#[derive(Debug)]
pub struct SetupCancelled;

impl std::fmt::Display for SetupCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Setup was cancelled.")
    }
}

impl std::error::Error for SetupCancelled {}

/// Preserve the worker's actual cause and last phase across the UI channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFailure {
    pub message: String,
    pub cancelled: bool,
}

#[derive(Debug, Default)]
struct SetupState {
    cancelled: AtomicBool,
    progress: Mutex<SetupProgress>,
    work_progress: Mutex<SetupProgress>,
    log: Mutex<Option<crate::session_log::SessionLog>>,
    started: Option<std::time::Instant>,
    child_lease: Mutex<Option<limen_disk_lease::ChildLeaseInheritance>>,
    #[cfg(test)]
    failure_checkpoint: Mutex<Option<usize>>,
}

/// Cloneable control shared by exactly one preparation worker and its UI owner.
#[derive(Debug, Clone, Default)]
pub struct SetupControl(Arc<SetupState>);

pub(crate) struct SetupLease {
    control: SetupControl,
}

impl Drop for SetupLease {
    fn drop(&mut self) {
        self.control
            .0
            .child_lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

impl SetupControl {
    pub(crate) fn has_disk_lease(&self) -> bool {
        self.0
            .child_lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// All utilities in this maintenance scope inherit ownership, including a
    /// seed extractor that might otherwise outlive a crashed preparation worker.
    pub(crate) fn bind_disk_lease(
        &self,
        lease: limen_disk_lease::ChildLeaseInheritance,
    ) -> Result<SetupLease> {
        let mut current = self
            .0
            .child_lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.is_some() {
            bail!("preparation already owns a disk lease");
        }
        *current = Some(lease);
        Ok(SetupLease {
            control: self.clone(),
        })
    }
    #[cfg(test)]
    pub(crate) fn fail_at_checkpoint(index: usize) -> Self {
        let control = Self::default();
        *control.0.failure_checkpoint.lock().unwrap() = Some(index);
        control
    }

    #[cfg(test)]
    pub(crate) fn injects_interruptions(&self) -> bool {
        self.0.failure_checkpoint.lock().unwrap().is_some()
    }

    pub(crate) fn checkpoint(&self, name: &str) -> Result<()> {
        self.check_cancelled()?;
        // A test subprocess exits without Rust destructors to model an app
        // crash (including loss of the lease owner), not just an error return.
        #[cfg(test)]
        if std::env::var("LIMEN_TEST_UPDATE_CRASH_AT").as_deref() == Ok(name) {
            std::process::exit(73);
        }
        #[cfg(test)]
        if let Some(remaining) = self.0.failure_checkpoint.lock().unwrap().as_mut() {
            if *remaining == 0 {
                bail!("injected interruption: {name}");
            }
            *remaining -= 1;
        }
        self.log(&format!("Checkpoint: {name}"));
        Ok(())
    }
    /// Persist preparation diagnostics even when no VMM is started.
    ///
    /// # Errors
    /// Returns an error if the private rotating log cannot be created.
    pub fn with_log(root: &Path) -> Result<Self> {
        Ok(Self(Arc::new(SetupState {
            log: Mutex::new(Some(crate::session_log::SessionLog::create(root)?)),
            started: Some(std::time::Instant::now()),
            ..SetupState::default()
        })))
    }

    pub fn log(&self, message: &str) {
        if let Some(log) = self
            .0
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && let Err(error) = log.line(
                "setup",
                &format!(
                    "elapsed_ms={} {message}",
                    self.0
                        .started
                        .map_or(0, |started| started.elapsed().as_millis())
                ),
            )
        {
            eprintln!("could not write setup log: {error:#}");
        }
    }

    #[must_use]
    pub fn log_path(&self) -> Option<std::path::PathBuf> {
        self.0
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|log| log.path().to_owned())
    }

    pub(crate) fn phase(&self, phase: &'static str, total: u64, bytes: bool) {
        self.set_progress(SetupProgress::UpdatingMachine {
            phase,
            completed: 0,
            total,
            bytes,
        });
    }

    pub(crate) fn advance(&self, completed: u64) {
        if let SetupProgress::UpdatingMachine {
            phase,
            total,
            bytes,
            ..
        } = self.progress()
        {
            self.set_progress(SetupProgress::UpdatingMachine {
                phase,
                completed,
                total,
                bytes,
            });
        }
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
        self.set_progress(SetupProgress::Cancelling);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn progress(&self) -> SetupProgress {
        self.0
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_progress(&self, progress: SetupProgress) {
        if !matches!(progress, SetupProgress::Cancelling) {
            *self
                .0
                .work_progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = progress.clone();
        }
        // Once cancelled, a late worker update must not replace the UI notice.
        let mut status = self
            .0
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = if self.is_cancelled() {
            SetupProgress::Cancelling
        } else {
            progress
        };
        let same_phase = match (&*status, &next) {
            (
                SetupProgress::UpdatingMachine { phase: old, .. },
                SetupProgress::UpdatingMachine { phase: new, .. },
            ) => old == new,
            (old, new) => old == new,
        };
        if !same_phase {
            self.log(&format!("Phase: {}", next.message()));
        }
        *status = next;
    }

    /// # Errors
    /// Returns an error when the player has requested cancellation.
    pub fn check_cancelled(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(SetupCancelled.into());
        }
        Ok(())
    }

    #[must_use]
    pub fn failure(&self, error: &anyhow::Error) -> SetupFailure {
        let phase = self
            .0
            .work_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .message();
        let mut message = format!("Last step: {phase}\n{error:#}");
        if let Some(path) = self.log_path() {
            use std::fmt::Write;
            let _ = write!(message, "\nSetup log: {}", path.display());
        }
        self.log(&format!("Preparation stopped: {message}"));
        SetupFailure {
            message,
            cancelled: error.is::<SetupCancelled>(),
        }
    }

    /// Execute a preparation utility, polling only on the worker thread.
    ///
    /// Temporary output files avoid pipe deadlock. Captured output is bounded;
    /// these are non-verbose curl/tar invocations, not general shell commands.
    /// The optional progress path reports actual downloaded bytes, never an
    /// invented time-based percentage.
    ///
    /// # Errors
    /// Returns an error on spawn/wait/capture failure, excess output, or user
    /// cancellation. An owned child is killed and reaped on every early return.
    pub fn run(&self, command: &mut Command, download: Option<(&Path, u64)>) -> Result<Output> {
        self.run_filtered(command, download, |_| false)
    }

    /// Stream a bounded binary decoder into a cancellable caller-owned sink.
    /// The isolated process group is killed and reaped before joining the sink
    /// on every early return, including a decoder retaining stdout in a child.
    pub(crate) fn stream_stdout<T: Send>(
        &self,
        command: &mut Command,
        consume: impl FnOnce(std::process::ChildStdout) -> Result<T> + Send,
    ) -> Result<T> {
        use std::os::unix::process::CommandExt;
        self.check_cancelled()?;
        let mut stderr = tempfile::tempfile()?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr.try_clone()?))
            .process_group(0);
        if let Some(lease) = self
            .0
            .child_lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            lease.try_clone()?.configure_command(command);
        }
        std::thread::scope(|scope| {
            let child = command.spawn()?;
            let mut owned = StreamChild(child);
            let stdout = owned.0.stdout.take().context("decoder stdout missing")?;
            let mut reader = Some(scope.spawn(move || consume(stdout)));
            let mut value = None;
            let status = loop {
                self.check_cancelled()?;
                // Dropping `owned` on this error stops the decoder's group.
                check_produced(&stderr, MAX_PRODUCED_DIAGNOSTIC_BYTES)?;
                if reader
                    .as_ref()
                    .is_some_and(std::thread::ScopedJoinHandle::is_finished)
                {
                    value = Some(
                        reader
                            .take()
                            .unwrap()
                            .join()
                            .map_err(|_| anyhow::anyhow!("decoder sink panicked"))??,
                    );
                }
                if let Some(status) = owned.0.try_wait()? {
                    // Descendants must not keep the output pipe or disk lease.
                    owned.stop_group();
                    break status;
                }
                thread::sleep(PROCESS_POLL_INTERVAL);
            };
            if let Some(reader) = reader {
                value = Some(
                    reader
                        .join()
                        .map_err(|_| anyhow::anyhow!("decoder sink panicked"))??,
                );
            }
            self.check_cancelled()?;
            stderr.seek(SeekFrom::Start(0))?;
            let mut message = String::new();
            stderr
                .take(MAX_CAPTURE_BYTES)
                .read_to_string(&mut message)?;
            if !status.success() {
                bail!("decoder failed: {message}");
            }
            value.context("decoder produced no result")
        })
    }

    pub(crate) fn run_filtered(
        &self,
        command: &mut Command,
        download: Option<(&Path, u64)>,
        ignore_stderr: fn(&str) -> bool,
    ) -> Result<Output> {
        self.run_monitored(
            command,
            download.map(|(path, total)| (path, total, 0)),
            ignore_stderr,
            None,
        )
    }

    pub(crate) fn run_download_part(
        &self,
        command: &mut Command,
        path: &Path,
        completed: u64,
        total: u64,
        parts: &[(PathBuf, u64)],
    ) -> Result<Output> {
        self.run_monitored(
            command,
            Some((path, total, completed)),
            |_| false,
            (!parts.is_empty()).then_some(ParallelDownloadProgress {
                parts,
                completed,
                total,
            }),
        )
    }

    fn run_monitored(
        &self,
        command: &mut Command,
        download: Option<(&Path, u64, u64)>,
        ignore_stderr: fn(&str) -> bool,
        parallel_progress: Option<ParallelDownloadProgress<'_>>,
    ) -> Result<Output> {
        use std::os::unix::process::CommandExt;
        self.check_cancelled()?;
        let mut stdout = tempfile::tempfile().context("could not allocate setup stdout")?;
        let mut stderr = tempfile::tempfile().context("could not allocate setup stderr")?;
        // Its own group, so descendants (a shell's `yes`, say) stop with it.
        command.stdin(Stdio::null()).process_group(0);
        if let Some(lease) = self
            .0
            .child_lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            lease.try_clone()?.configure_command(command);
        }
        let child = command
            .stdout(Stdio::from(stdout.try_clone()?))
            .stderr(Stdio::from(stderr.try_clone()?))
            .spawn()
            .context("could not start Limen setup utility")?;
        let mut owned = SetupChild(Some(child));
        let status = loop {
            self.check_cancelled()?;
            // Returning drops `owned`, which kills and reaps the child. More
            // stdout than can be returned is already a failure, so stop at
            // that limit rather than after the child finishes.
            check_produced(&stdout, MAX_CAPTURE_BYTES)?;
            check_produced(&stderr, MAX_PRODUCED_DIAGNOSTIC_BYTES)?;
            if let Some(ParallelDownloadProgress {
                parts,
                completed,
                total,
            }) = &parallel_progress
            {
                let received = parts.iter().fold(*completed, |sum, (path, size)| {
                    sum.saturating_add(fs::metadata(path).map_or(0, |m| m.len()).min(*size))
                });
                self.set_progress(SetupProgress::Downloading {
                    received: received.min(*total),
                    total: *total,
                });
            } else if let Some((path, total, completed)) = download {
                let received = completed
                    .saturating_add(fs::metadata(path).map_or(0, |metadata| metadata.len()));
                self.set_progress(SetupProgress::Downloading {
                    received: received.min(total),
                    total,
                });
            }
            if let Some(status) = owned
                .0
                .as_mut()
                .context("setup child was released before completion")?
                .try_wait()?
            {
                // Descendants must not keep writing into the capture files.
                owned.stop_group();
                owned.0.take();
                break status;
            }
            thread::sleep(PROCESS_POLL_INTERVAL);
        };
        stdout.seek(SeekFrom::Start(0))?;
        stderr.seek(SeekFrom::Start(0))?;
        let mut out = Vec::new();
        stdout.take(MAX_CAPTURE_BYTES + 1).read_to_end(&mut out)?;
        let err = filtered_capture(stderr, ignore_stderr)?;
        if out.len() as u64 > MAX_CAPTURE_BYTES {
            bail!(EXCESSIVE_OUTPUT);
        }
        Ok(Output {
            status,
            stdout: out,
            stderr: err,
        })
    }
}

fn filtered_capture(input: impl Read, ignore: fn(&str) -> bool) -> Result<Vec<u8>> {
    let mut reader = BufReader::new(input);
    let mut result = Vec::new();
    loop {
        let mut line = Vec::new();
        // Bound each line before deciding whether it may be ignored, and keep
        // the original capture limit for every other diagnostic.
        let size = reader
            .by_ref()
            .take(MAX_CAPTURE_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            return Ok(result);
        }
        if size as u64 > MAX_CAPTURE_BYTES {
            bail!(EXCESSIVE_OUTPUT);
        }
        if !std::str::from_utf8(&line).is_ok_and(ignore) {
            result.extend(line);
        }
        if result.len() as u64 > MAX_CAPTURE_BYTES {
            bail!(EXCESSIVE_OUTPUT);
        }
    }
}

fn kill_group(child: &Child) {
    if let Ok(pid) = i32::try_from(child.id())
        && let Some(pid) = rustix::process::Pid::from_raw(pid)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

struct SetupChild(Option<Child>);
impl SetupChild {
    fn stop_group(&self) {
        if let Some(child) = &self.0 {
            kill_group(child);
        }
    }
}
impl Drop for SetupChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            kill_group(&child);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct StreamChild(Child);
impl StreamChild {
    fn stop_group(&self) {
        kill_group(&self.0);
    }
}
impl Drop for StreamChild {
    fn drop(&mut self) {
        self.stop_group();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn child_retains_disk_lease_after_setup_worker_is_killed() {
        use limen_disk_lease::{DiskAccess, DiskRecoverySession, DiskSession};
        if let Some(root) = std::env::var_os("LIMEN_SETUP_LEASE_TEST_CHILD") {
            let root = std::path::PathBuf::from(root);
            let mut lease = DiskSession::acquire(&root.join("disk"), DiskAccess::Writable).unwrap();
            lease.activate_mutable().unwrap();
            let control = SetupControl::default();
            let _binding = control
                .bind_disk_lease(lease.prepare_child_inheritance().unwrap())
                .unwrap();
            control
                .run(
                    Command::new("/bin/sh")
                        .args([
                            "-c",
                            "printf ready > \"$1\"; exec /bin/sleep 3",
                            "lease-child",
                        ])
                        .arg(root.join("ready")),
                    None,
                )
                .unwrap();
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk");
        fs::write(&disk, vec![0; 4096]).unwrap();
        let mut worker = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "setup_control::tests::child_retains_disk_lease_after_setup_worker_is_killed",
            ])
            .env("LIMEN_SETUP_LEASE_TEST_CHILD", root.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.path().join("ready").exists() {
            if Instant::now() >= deadline {
                let _ = worker.kill();
                let _ = worker.wait();
                panic!("utility didn't start");
            }
            thread::sleep(Duration::from_millis(10));
        }
        worker.kill().unwrap();
        worker.wait().unwrap(); // Only the artificial setup worker, never a VM.
        assert!(
            DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err(),
            "orphan utility lost the exclusive lease"
        );
        while DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err() {
            assert!(Instant::now() < deadline + Duration::from_secs(3));
            thread::sleep(Duration::from_millis(10));
        }
        DiskRecoverySession::acquire(&disk)
            .unwrap()
            .complete_verified_recovery(|| Ok(()))
            .unwrap();
    }

    #[test]
    fn phase_changes_are_logged_once_and_counts_and_cancellation_stay_visible() {
        let root = tempfile::tempdir().unwrap();
        let control = SetupControl::with_log(root.path()).unwrap();
        control.phase("Clone game disk", 1, false);
        control.advance(1);
        control.phase("Verify updated disk", 4 * 1024 * 1024, true);
        control.advance(2 * 1024 * 1024);
        assert_eq!(control.progress().message(), "Verify updated disk… 50%");
        let log = fs::read_to_string(control.log_path().unwrap().join("output.log")).unwrap();
        assert_eq!(log.matches("Phase: Clone game disk").count(), 1);
        assert!(log.contains("Phase: Verify updated disk"));
        let elapsed: Vec<u128> = log
            .lines()
            .map(|line| {
                line.strip_prefix("[setup] elapsed_ms=")
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect();
        assert_eq!(elapsed.len(), 2);
        assert!(elapsed[1] >= elapsed[0]);
        control.cancel();
        control.phase("Switch to checked disk", 1, false);
        assert_eq!(control.progress(), SetupProgress::Cancelling);
    }

    #[test]
    fn filtered_capture_keeps_errors_and_bounds_unfiltered_and_single_line_output() {
        let limit = usize::try_from(MAX_CAPTURE_BYTES).unwrap();
        let warnings = "expected warning\n".repeat(limit) + "real error\n";
        assert_eq!(
            filtered_capture(warnings.as_bytes(), |s| s == "expected warning\n").unwrap(),
            b"real error\n"
        );
        assert!(filtered_capture(warnings.as_bytes(), |_| false).is_err());
        assert!(filtered_capture(vec![b'x'; limit + 1].as_slice(), |_| true).is_err());
    }

    #[test]
    fn late_or_hidden_setup_actions_cannot_restart_an_owned_vm() {
        for visible in [false, true] {
            for preparing in [false, true] {
                for owns_process in [false, true] {
                    for terminating in [false, true] {
                        let action =
                            SetupAction::resolve(visible, preparing, owns_process, terminating);
                        let expected = if !visible || owns_process || terminating {
                            SetupAction::Ignore
                        } else if preparing {
                            SetupAction::Cancel
                        } else {
                            SetupAction::Resume
                        };
                        assert_eq!(action, expected);
                    }
                }
            }
        }
        // The visible Cancel was observed before the worker completed; the
        // delayed event arrives after auto-boot has claimed the VMM/relay.
        assert_eq!(
            SetupAction::resolve(true, true, false, false),
            SetupAction::Cancel
        );
        assert_eq!(
            SetupAction::resolve(false, false, true, false),
            SetupAction::Ignore
        );
    }

    #[test]
    fn visible_state_late_cancel_keeps_the_original_failure_and_phase() {
        let control = SetupControl::default();
        control.phase("Writing system blocks", 10, true);
        let failure = anyhow::anyhow!("source read failed");
        control.cancel();
        let outcome = control.failure(&failure);
        assert!(!outcome.cancelled);
        assert!(outcome.message.contains("source read failed"));
        assert!(outcome.message.contains("Writing system blocks"));
        assert_eq!(control.progress(), SetupProgress::Cancelling);
    }

    #[test]
    fn visible_state_acknowledged_cancellation_preserves_context_and_phase() {
        let control = SetupControl::default();
        control.set_progress(SetupProgress::Verifying);
        control.cancel();
        let error = control
            .check_cancelled()
            .context("checking the downloaded archive")
            .unwrap_err();
        let outcome = control.failure(&error);
        assert!(outcome.cancelled);
        assert!(outcome.message.contains("checking the downloaded archive"));
        assert!(outcome.message.contains("Verifying download"));
        assert!(outcome.message.contains("Setup was cancelled."));
        let unrelated = control.failure(&anyhow::anyhow!("Setup was cancelled."));
        assert!(
            !unrelated.cancelled,
            "display text alone is not a cancellation outcome"
        );
    }

    #[test]
    fn streaming_cancel_reaps_a_decoder_and_its_stdout_holder() {
        let control = SetupControl::default();
        let worker = control.clone();
        let began = Instant::now();
        let handle = thread::spawn(move || {
            worker.stream_stdout(
                Command::new("/bin/sh").args(["-c", "sleep 20 & wait"]),
                |mut source| {
                    let mut data = Vec::new();
                    source.read_to_end(&mut data)?;
                    Ok(data)
                },
            )
        });
        thread::sleep(Duration::from_millis(100));
        control.cancel();
        assert!(handle.join().unwrap().is_err());
        assert!(began.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn parallel_downloads_report_aggregate_bytes_and_share_cancellation() {
        let directory = tempfile::tempdir().unwrap();
        let paths = [
            (directory.path().join("one"), 3),
            (directory.path().join("two"), 4),
        ];
        fs::write(&paths[0].0, b"abc").unwrap();
        fs::write(&paths[1].0, b"defg").unwrap();
        let control = SetupControl::default();
        control
            .run_download_part(
                Command::new("/bin/sleep").arg("0.02"),
                &paths[0].0,
                2,
                10,
                &paths,
            )
            .unwrap();
        assert_eq!(
            control.progress(),
            SetupProgress::Downloading {
                received: 9,
                total: 10
            }
        );
        let began = std::time::Instant::now();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let control = &control;
                    scope.spawn(move || control.run(Command::new("/bin/sleep").arg("20"), None))
                })
                .collect();
            std::thread::sleep(Duration::from_millis(100));
            control.cancel();
            for handle in handles {
                assert!(handle.join().unwrap().is_err());
            }
        });
        assert!(began.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn cancellation_is_shared_and_progress_cannot_overwrite_it() {
        let control = SetupControl::default();
        let worker = control.clone();
        control.cancel();
        worker.set_progress(SetupProgress::Verifying);
        assert!(worker.check_cancelled().is_err());
        assert_eq!(worker.progress(), SetupProgress::Cancelling);
    }

    #[test]
    fn command_output_and_status_are_preserved() {
        let control = SetupControl::default();
        let output = control
            .run(
                Command::new("/bin/sh").args(["-c", "printf ok; printf warning >&2; exit 7"]),
                None,
            )
            .unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"ok");
        assert_eq!(output.stderr, b"warning");
    }

    /// Run `operation` on a worker; fail (after cancelling) rather than hang.
    fn finishes_promptly<T: Send + 'static>(
        control: &SetupControl,
        operation: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (sent, received) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || sent.send(operation()).unwrap());
        let result = received.recv_timeout(Duration::from_secs(20));
        if result.is_err() {
            control.cancel();
        }
        worker.join().unwrap();
        result.expect("a helper writing endless diagnostics was not stopped")
    }

    #[test]
    fn endless_helper_diagnostics_are_stopped_while_the_helper_runs() {
        for script in ["yes diagnostic >&2", "yes output"] {
            let control = SetupControl::default();
            let worker = control.clone();
            let error = finishes_promptly(&control, move || {
                worker.run(Command::new("/bin/sh").args(["-c", script]), None)
            })
            .unwrap_err();
            assert_eq!(error.to_string(), EXCESSIVE_OUTPUT, "{script}");
        }
        let control = SetupControl::default();
        let worker = control.clone();
        let error = finishes_promptly(&control, move || {
            worker.stream_stdout(
                Command::new("/bin/sh").args(["-c", "yes diagnostic >&2"]),
                |mut source| {
                    let mut data = Vec::new();
                    source.read_to_end(&mut data)?;
                    Ok(data)
                },
            )
        })
        .unwrap_err();
        assert_eq!(error.to_string(), EXCESSIVE_OUTPUT);
    }

    #[test]
    fn stopping_a_helper_also_stops_its_descendants() {
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("writer.pid");
        let script = format!(
            "yes diagnostic >&2 & echo $! > '{}'; wait",
            pid_file.display()
        );
        let control = SetupControl::default();
        let worker = control.clone();
        let error = finishes_promptly(&control, move || {
            worker.run(Command::new("/bin/sh").args(["-c", &script]), None)
        })
        .unwrap_err();
        assert_eq!(error.to_string(), EXCESSIVE_OUTPUT);
        let pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while rustix::process::test_kill_process(pid).is_ok() {
            assert!(
                Instant::now() < deadline,
                "the helper's writer kept running"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn cancellation_reaps_the_owned_setup_child_promptly() {
        let control = SetupControl::default();
        let worker = control.clone();
        let started = Instant::now();
        let handle = thread::spawn(move || worker.run(Command::new("/bin/sleep").arg("20"), None));
        thread::sleep(Duration::from_millis(150));
        control.cancel();
        assert!(handle.join().unwrap().is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn pre_cancelled_command_never_runs() {
        let control = SetupControl::default();
        control.cancel();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("must-not-exist");
        assert!(
            control
                .run(Command::new("/usr/bin/touch").arg(&path), None)
                .is_err()
        );
        assert!(!path.exists());
    }
}
