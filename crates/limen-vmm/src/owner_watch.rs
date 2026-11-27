//! Last-resort lifetime bound for an app/service-owned VMM. This thread does
//! not depend on the vCPU coordinator, renderer, guest, or `AppKit` making progress.
//! Forced exit leaves the disk's existing unclean marker and inherited lease
//! intact until the kernel closes this process's descriptors.

use anyhow::{Context, Result, ensure};
use std::{
    sync::mpsc::{self, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const OWNER_LOSS_GRACE: Duration = Duration::from_secs(45);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

pub(crate) struct OwnerWatch {
    cancel: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl OwnerWatch {
    pub(crate) fn start(request_shutdown: impl Fn() + Send + 'static) -> Result<Self> {
        // The launcher records its PID before spawn so even death before this
        // thread starts is detected. getppid alone would adopt launchd as owner.
        let owner = std::env::var("LIMEN_VMM_OWNER_PID")
            .ok()
            .map(|pid| pid.parse::<i32>())
            .transpose()
            .context("invalid VMM owner PID")?
            .unwrap_or_else(|| unsafe { libc::getppid() });
        ensure!(owner > 1, "app-owned VMM has no live launching owner");
        Self::start_for_owner(owner, OWNER_LOSS_GRACE, request_shutdown)
    }

    fn start_for_owner(
        owner: i32,
        grace: Duration,
        request_shutdown: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let (cancel, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("vmm-owner-watch".into())
            .spawn(move || {
                let mut deadline = None;
                loop {
                    // Reparenting is permanent, so PID reuse cannot hide loss.
                    if deadline.is_none() && unsafe { libc::getppid() } != owner {
                        deadline = Some(Instant::now() + grace);
                        request_shutdown();
                    }
                    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        // Don't run host teardown or remove quarantine when
                        // Linux hasn't proven poweroff. SIGTERM only asks Linux
                        // again; use the same SIGKILL as the app's Force Stop.
                        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
                    }
                    if receiver.recv_timeout(POLL_INTERVAL) != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            })
            .context("could not start VMM owner watchdog")?;
        Ok(Self {
            cancel,
            worker: Some(worker),
        })
    }
}

impl Drop for OwnerWatch {
    fn drop(&mut self) {
        let _ = self.cancel.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::ExitStatusExt, process::Command};

    #[test]
    fn living_owner_does_not_request_shutdown_and_watch_cancels() {
        let (sender, receiver) = mpsc::channel();
        let watch =
            OwnerWatch::start_for_owner(unsafe { libc::getppid() }, Duration::ZERO, move || {
                let _ = sender.send(());
            })
            .unwrap();
        thread::sleep(POLL_INTERVAL * 2);
        assert!(receiver.try_recv().is_err());
        drop(watch);
    }

    #[test]
    fn lost_owner_kills_even_when_main_thread_is_stuck() {
        const CHILD: &str = "LIMEN_TEST_OWNER_LOSS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let _watch = OwnerWatch::start_for_owner(0, Duration::from_millis(100), || {}).unwrap();
            loop {
                thread::park();
            }
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "owner_watch::tests::lost_owner_kills_even_when_main_thread_is_stuck",
            ])
            .env(CHILD, "1")
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.signal(), Some(libc::SIGKILL));
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("owner watchdog failed to stop stuck process");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn owner_loss_first_allows_graceful_shutdown() {
        let (sender, receiver) = mpsc::channel();
        let watch = OwnerWatch::start_for_owner(0, Duration::from_secs(5), move || {
            sender.send(()).unwrap();
        })
        .unwrap();
        receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(watch); // Normal poweroff cancels the force deadline.
    }
}
