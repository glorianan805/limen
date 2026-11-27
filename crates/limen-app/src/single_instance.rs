//! One GUI controller per login user, independent of bundle or guest-disk path.
//!
//! The advisory lock is acquired BEFORE opening preferences or preparing a VM.
//! A second launch only queues a fixed activation message. Socket delivery can
//! precede `AppKit` startup; the owning main thread drains it when Home is ready.
//! The kernel releases the lock on exit/crash. Never unlink the lock inode.

use anyhow::{Context, Result, bail};
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use std::{
    fs::{self, DirBuilder, File},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        net::UnixDatagram,
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const ACTIVATE: &[u8] = b"show-main-window-v1";

#[derive(Debug)]
pub enum InstanceLaunch {
    Primary(SingleInstance),
    Activated { pid: u32 },
}

#[derive(Debug)]
pub struct SingleInstance {
    // RAII lifetime, not a PID file, is the source of truth for ownership.
    _lock: File,
    activation: UnixDatagram,
    socket_path: PathBuf,
}

impl SingleInstance {
    /// Acquire the player's GUI lease or activate its existing owner.
    ///
    /// # Errors
    /// Refuses unsafe paths or an unresponsive/incomplete activation endpoint.
    /// No failure path starts a second VM as a fallback.
    pub fn acquire() -> Result<InstanceLaunch> {
        // A short path also avoids Darwin's 104-byte Unix socket address limit.
        let uid = rustix::process::getuid().as_raw();
        // Keep the original lock namespace across the Limen rebrand so a
        // pre-rename build and a new build cannot accidentally own two VMs.
        Self::acquire_at(&PathBuf::from(format!("/tmp/limen-app-{uid}")))
    }

    fn acquire_at(root: &Path) -> Result<InstanceLaunch> {
        match DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("could not create app instance directory"),
        }
        let uid = rustix::process::getuid().as_raw();
        let metadata = fs::symlink_metadata(root)?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            bail!("app instance directory must be private and owned by this user");
        }
        let fd = open(
            root.join("owner.lock"),
            OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )?;
        let mut lock = File::from(fd);
        let metadata = lock.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.nlink() != 1
            || metadata.mode() & 0o077 != 0
        {
            bail!("invalid app instance lock file");
        }
        let socket_path = root.join("activate.sock");
        let sender = UnixDatagram::unbound()?;
        sender.set_nonblocking(true)?;
        let started = Instant::now();
        loop {
            match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Self::become_primary(lock, socket_path),
                Err(rustix::io::Errno::WOULDBLOCK) => {}
                Err(error) => return Err(error).context("could not acquire app instance lock"),
            }
            lock.seek(SeekFrom::Start(0))?;
            let mut record = String::new();
            (&lock).take(32).read_to_string(&mut record)?;
            if let Ok(pid) = record.trim().parse::<u32>()
                && pid > 0
                && sender.send_to(ACTIVATE, &socket_path).is_ok()
            {
                return Ok(InstanceLaunch::Activated { pid });
            }
            if started.elapsed() >= Duration::from_secs(3) {
                bail!("Limen is already starting. Wait a moment, then try again.");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn become_primary(mut lock: File, socket_path: PathBuf) -> Result<InstanceLaunch> {
        match fs::symlink_metadata(&socket_path) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&socket_path)?,
            Ok(_) => bail!("refusing to replace a non-socket app activation path"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("could not inspect app activation path"),
        }
        let activation = UnixDatagram::bind(&socket_path)?;
        activation.set_nonblocking(true)?;
        lock.set_len(0)?;
        lock.seek(SeekFrom::Start(0))?;
        writeln!(lock, "{}", std::process::id())?;
        Ok(InstanceLaunch::Primary(Self {
            _lock: lock,
            activation,
            socket_path,
        }))
    }

    /// Coalesce pending requests; call only on the UI thread's lifecycle tick.
    ///
    /// # Errors
    /// Reports an unexpected local socket error instead of blocking the UI.
    pub fn take_activation(&self) -> Result<bool> {
        let mut requested = false;
        let mut bytes = [0_u8; 64];
        for _ in 0..32 {
            match self.activation.recv(&mut bytes) {
                Ok(length) => requested |= &bytes[..length] == ACTIVATE,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error).context("could not read app activation request"),
            }
        }
        Ok(requested)
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // Remove the socket while we still hold the lock, never after takeover.
        let _ = fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn primary(root: &Path) -> SingleInstance {
        match SingleInstance::acquire_at(root).unwrap() {
            InstanceLaunch::Primary(guard) => guard,
            InstanceLaunch::Activated { .. } => panic!("expected primary owner"),
        }
    }

    #[test]
    fn second_launch_queues_focus_instead_of_becoming_primary() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("instance");
        let guard = primary(&root);
        assert!(!guard.take_activation().unwrap());
        assert!(matches!(SingleInstance::acquire_at(&root).unwrap(),
            InstanceLaunch::Activated { pid } if pid == std::process::id()));
        assert!(guard.take_activation().unwrap());
        assert!(!guard.take_activation().unwrap());
    }

    #[test]
    fn activation_survives_ui_not_yet_started_and_clicks_are_coalesced() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("instance");
        let guard = primary(&root);
        for _ in 0..4 {
            assert!(matches!(
                SingleInstance::acquire_at(&root).unwrap(),
                InstanceLaunch::Activated { .. }
            ));
        }
        assert!(guard.take_activation().unwrap());
        assert!(!guard.take_activation().unwrap());
    }

    #[test]
    fn release_allows_relaunch_without_removing_lock_inode() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("instance");
        let guard = primary(&root);
        let inode = fs::metadata(root.join("owner.lock")).unwrap().ino();
        drop(guard);
        let _next = primary(&root);
        assert_eq!(fs::metadata(root.join("owner.lock")).unwrap().ino(), inode);
    }

    #[test]
    fn stale_socket_is_recovered_but_non_socket_is_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("instance");
        drop(primary(&root));
        let stale = UnixDatagram::bind(root.join("activate.sock")).unwrap();
        drop(stale);
        drop(primary(&root));
        fs::write(root.join("activate.sock"), "preserve").unwrap();
        assert!(SingleInstance::acquire_at(&root).is_err());
        assert_eq!(
            fs::read_to_string(root.join("activate.sock")).unwrap(),
            "preserve"
        );
    }

    #[test]
    fn arbitrary_datagrams_do_not_trigger_activation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("instance");
        let guard = primary(&root);
        UnixDatagram::unbound()
            .unwrap()
            .send_to(b"not-a-command", root.join("activate.sock"))
            .unwrap();
        assert!(!guard.take_activation().unwrap());
    }
}
