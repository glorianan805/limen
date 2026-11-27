//! Process-owned resources for one spawned VMM child.
//!
//! A `VmmProcess` is retained until the child has actually been observed or
//! reaped. Its disk session and output ingress cannot disappear independently.

#[path = "session_activity.rs"]
mod session_activity;

use crate::vm_output::{EvidenceReader, VmOutputBatch, VmOutputIngress};
use anyhow::{Context, Result, bail};
use limen_disk_lease::DiskSession;
use std::process::{Child, ExitStatus};

unsafe extern "C" {
    fn kill(process_id: i32, signal: i32) -> i32;
}

const SIGTERM: i32 = 15;
#[cfg(target_os = "macos")]
const SIGUSR2: i32 = 31;
#[cfg(not(target_os = "macos"))]
const SIGUSR2: i32 = 12;

/// Private command transport, independent of the disk lease on child stdin.
/// The directory is mode 0700; descriptors stay CLOEXEC in the parent. Accept
/// lazily so guest startup never blocks the native UI thread.
#[derive(Debug)]
pub(crate) struct WindowCommandPipe {
    _directory: tempfile::TempDir,
    listener: std::os::unix::net::UnixListener,
    stream: Option<std::os::unix::net::UnixStream>,
}

impl WindowCommandPipe {
    pub(crate) fn configure(command: &mut std::process::Command) -> Result<Self> {
        // macOS sockaddr_un is short; the default per-user temp path can fill it.
        let directory = tempfile::Builder::new()
            .prefix("limen-wc-")
            .tempdir_in("/tmp")?;
        let path = directory.path().join("commands");
        let listener = std::os::unix::net::UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        command.env("LIMEN_HOST_WINDOW_CONTROL_SOCKET", &path);
        Ok(Self {
            _directory: directory,
            listener,
            stream: None,
        })
    }

    fn writer(&mut self) -> Result<&mut std::os::unix::net::UnixStream> {
        if self.stream.is_none() {
            let (stream, _) = self
                .listener
                .accept()
                .context("Window controls aren’t ready yet. Try again in a moment.")?;
            stream.set_nonblocking(false)?;
            stream.set_write_timeout(Some(std::time::Duration::from_millis(100)))?;
            self.stream = Some(stream);
        }
        self.stream
            .as_mut()
            .context("Window controls aren’t available right now.")
    }
}

#[cfg(test)]
mod window_command_tests {
    use super::*;
    use limen_disk_lease::DiskAccess;
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn persistent_disk_lease_and_window_command_pipe_survive_spawn_together() {
        for lease_first in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let disk = directory.path().join("persistent.ext4");
            std::fs::write(&disk, b"test disk").unwrap();
            let session = DiskSession::acquire(&disk, DiskAccess::ReadOnly).unwrap();
            let mut command = Command::new("/usr/bin/python3");
            command
                .args([
                    "-c",
                    r"
import os, socket, sys
assert os.environ['LIMEN_DISK_LEASE_FD'] == '0'
assert os.fstat(0).st_ino > 0
s = socket.socket(socket.AF_UNIX)
s.connect(os.environ['LIMEN_HOST_WINDOW_CONTROL_SOCKET'])
with s.makefile('rb') as source:
    sys.stdout.buffer.write(source.readline())
",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            let inheritance = session.prepare_child_inheritance().unwrap();
            let pipe = if lease_first {
                inheritance.configure_command(&mut command);
                WindowCommandPipe::configure(&mut command).unwrap()
            } else {
                let pipe = WindowCommandPipe::configure(&mut command).unwrap();
                inheritance.configure_command(&mut command);
                pipe
            };
            let child = command.spawn().unwrap();
            drop(command);
            let mut process = VmmProcess::new(child, Some(session));
            process.set_window_commands(pipe);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if process
                    .window_request(&limen_protocol::WindowRequest::List)
                    .is_ok()
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "child command pipe never connected"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut output = String::new();
            process
                .child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut output)
                .unwrap();
            assert!(process.child.wait().unwrap().success());
            let received: limen_protocol::WindowRequest = serde_json::from_str(&output).unwrap();
            assert!(matches!(received, limen_protocol::WindowRequest::List));
            assert!(DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err());
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum TerminationFault {
    Kill,
    Wait,
}

#[derive(Debug)]
pub(crate) struct VmmProcess {
    child: Child,
    _activity: session_activity::SessionActivity,
    window_commands: Option<WindowCommandPipe>,
    disk_session: Option<DiskSession>,
    output: Option<VmOutputIngress>,
    developer_access: Option<DeveloperAccessFile>,
    #[cfg(test)]
    termination_fault: Option<TerminationFault>,
}

impl VmmProcess {
    pub(crate) fn window_request(&mut self, request: &limen_protocol::WindowRequest) -> Result<()> {
        use std::io::Write;
        let input = self
            .window_commands
            .as_mut()
            .context("Window controls aren’t available right now.")?
            .writer()?;
        let mut bytes = serde_json::to_vec(request)?;
        anyhow::ensure!(bytes.len() <= 4096, "Window request exceeds limit");
        bytes.push(b'\n');
        input.write_all(&bytes)?;
        Ok(())
    }
    pub(crate) fn new(child: Child, disk_session: Option<DiskSession>) -> Self {
        Self {
            child,
            _activity: session_activity::SessionActivity::begin(),
            window_commands: None,
            disk_session,
            output: None,
            developer_access: None,
            #[cfg(test)]
            termination_fault: None,
        }
    }

    pub(crate) fn set_window_commands(&mut self, pipe: WindowCommandPipe) {
        self.window_commands = Some(pipe);
    }

    pub(crate) fn publish_developer_access(
        &mut self,
        publish: impl FnOnce(u32) -> Result<Option<std::path::PathBuf>>,
    ) -> Result<()> {
        self.developer_access = publish(self.child.id())?.map(DeveloperAccessFile);
        Ok(())
    }

    pub(crate) fn start_output_capture(
        &mut self,
        log: Option<crate::session_log::SessionLog>,
    ) -> Result<()> {
        if self.child.stdout.is_none() || self.child.stderr.is_none() {
            bail!("VMM child output pipes were not captured");
        }
        let stdout = self
            .child
            .stdout
            .take()
            .context("VMM child stdout was not captured")?;
        let stderr = self
            .child
            .stderr
            .take()
            .context("VMM child stderr was not captured")?;
        let stdout = EvidenceReader::from_environment(stdout, "LIMEN_VM_STDOUT_EVIDENCE")?;
        let stderr = EvidenceReader::from_environment(stderr, "LIMEN_VM_STDERR_EVIDENCE")?;
        self.output = Some(VmOutputIngress::with_log(stdout, stderr, log));
        Ok(())
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub(crate) fn request_graceful_stop(&self) -> Result<i32> {
        let process_id: i32 = self
            .child
            .id()
            .try_into()
            .context("VMM process ID does not fit the host signal API")?;
        // SAFETY: process_id comes from the live child this object owns. The
        // VMM handles SIGTERM as a guest-shutdown request, not the forced kill.
        if unsafe { kill(process_id, SIGTERM) } != 0 {
            return Err(anyhow::Error::from(std::io::Error::last_os_error()));
        }
        Ok(process_id)
    }

    pub(crate) fn request_storage_resume(&self) -> Result<()> {
        let process_id = i32::try_from(self.child.id())?;
        // SAFETY: PID belongs to the child retained by this controller. Direct
        // VMM installs SIGUSR2 before it can emit a storage pause report.
        if unsafe { kill(process_id, SIGUSR2) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    pub(crate) fn force_terminate(&mut self) -> Result<ExitStatus> {
        #[cfg(test)]
        let fault = self.termination_fault.take();
        if let Some(status) = self
            .child
            .try_wait()
            .context("could not observe VMM process before force-stop")?
        {
            return Ok(status);
        }
        #[cfg(test)]
        if matches!(fault, Some(TerminationFault::Kill)) {
            bail!("injected kill failure");
        }
        self.child
            .kill()
            .context("could not terminate VMM process")?;
        #[cfg(test)]
        if matches!(fault, Some(TerminationFault::Wait)) {
            bail!("injected wait failure");
        }
        self.child
            .wait()
            .context("could not reap terminated VMM process")
    }

    #[cfg(test)]
    pub(crate) fn inject_termination_fault(&mut self, fault: TerminationFault) {
        self.termination_fault = Some(fault);
    }

    pub(crate) fn drain_output(&self) -> VmOutputBatch {
        self.output
            .as_ref()
            .map(VmOutputIngress::drain_batch_bounded)
            .unwrap_or_default()
    }

    pub(crate) fn drain_output_after_exit(&mut self) -> VmOutputBatch {
        self.output
            .as_mut()
            .map(VmOutputIngress::drain_batch_after_process_exit)
            .unwrap_or_default()
    }

    /// The VMM exited without ever opening its disk (see
    /// [`VmOutputIngress::vmm_never_opened_disk`]). Call after the final drain.
    pub(crate) fn vmm_never_opened_disk(&self) -> bool {
        self.output
            .as_ref()
            .is_some_and(VmOutputIngress::vmm_never_opened_disk)
    }

    pub(crate) fn has_disk_session(&self) -> bool {
        self.disk_session.is_some()
    }

    pub(crate) fn finish_clean(self) -> Result<()> {
        if let Some(session) = self.disk_session {
            session.finish_clean()?;
        }
        Ok(())
    }

    pub(crate) fn finish_uncertain(self) {
        if let Some(session) = self.disk_session {
            session.finish_uncertain();
        }
    }
}

#[derive(Debug)]
struct DeveloperAccessFile(std::path::PathBuf);

impl Drop for DeveloperAccessFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
