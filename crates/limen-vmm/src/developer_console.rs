//! Nonblocking recovery terminal. Terminal bytes never enter VMM logs.
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    io::{ErrorKind, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct ConsoleSocket {
    listener: UnixListener,
    client: Option<UnixStream>,
    output: VecDeque<u8>,
    path: PathBuf,
}

impl ConsoleSocket {
    #[allow(clippy::verbose_bit_mask)] // Octal Unix permissions express the security check directly.
    pub(crate) fn bind(path: &Path) -> Result<Self> {
        let parent = path
            .parent()
            .context("console socket needs a private parent directory")?;
        let metadata = std::fs::metadata(parent)?;
        ensure!(
            metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "console socket parent must be private (0700): {}",
            parent.display()
        );
        // Never unlink another running VM's socket, or an unexpected file.
        let listener = UnixListener::bind(path).with_context(|| {
            format!(
                "cannot bind recovery console {}; remove a stale socket only after its VM exits",
                path.display()
            )
        })?;
        let socket = Self {
            listener,
            client: None,
            output: VecDeque::new(),
            path: path.to_owned(),
        };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        socket.listener.set_nonblocking(true)?;
        Ok(socket)
    }

    pub(crate) fn poll(&mut self, output: &[u8]) -> Result<Vec<u8>> {
        self.output.extend(output);
        // A detached or slow terminal must never block or grow the VM.
        if self.output.len() > 65_536 {
            self.output.drain(..self.output.len() - 65_536);
        }
        if self.client.is_none() {
            match self.listener.accept() {
                Ok((client, _)) => {
                    client.set_nonblocking(true)?;
                    self.client = Some(client);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error).context("accepting recovery console failed"),
            }
        }
        let mut input = vec![0; 4096];
        if let Some(client) = self.client.as_mut() {
            match client.read(&mut input) {
                Ok(0) => {
                    self.client = None;
                    input.clear();
                }
                Ok(count) => input.truncate(count),
                Err(error) if error.kind() == ErrorKind::WouldBlock => input.clear(),
                Err(_) => {
                    self.client = None;
                    input.clear();
                }
            }
        } else {
            input.clear();
        }
        if let Some(client) = self.client.as_mut() {
            match client.write(self.output.make_contiguous()) {
                Ok(count) => {
                    self.output.drain(..count);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(_) => self.client = None,
            }
        }
        Ok(input)
    }
}

impl Drop for ConsoleSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_socket_bidirectional_and_cleanup() {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.path().join("console.sock");
        let mut socket = ConsoleSocket::bind(&path).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(ConsoleSocket::bind(&path).is_err());
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        client.write_all(b"limen\n").unwrap();
        assert_eq!(socket.poll(b"login: ").unwrap(), b"limen\n");
        let mut prompt = [0; 7];
        client.read_exact(&mut prompt).unwrap();
        assert_eq!(&prompt, b"login: ");
        drop(socket);
        assert!(!path.exists());
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ConsoleSocket::bind(&path).is_err());
    }
}
