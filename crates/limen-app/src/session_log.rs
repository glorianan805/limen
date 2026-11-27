//! Private, rotating diagnostics. Never serialize launch environments or control tokens.
use anyhow::{Context, Result};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const PART_BYTES: u64 = 2 * 1024 * 1024;
const PARTS: usize = 4;
const SESSIONS: usize = 10;
const MARKER_BYTES: u64 = 512 * 1024;
/// Status lines the app parses at a high rate (every pipeline, every
/// second). `output.log` keeps them; the marker summary would otherwise be
/// rewritten for each one once it is full.
const STATUS_MARKERS: [&str; 6] = [
    "LIMEN_SHADER_COMPILE:",
    "LIMEN_PIPELINE_EVENT:",
    "LIMEN_METAL_CACHE:",
    "LIMEN_GPL:",
    "LIMEN_WINDOW_REPORT:",
    "LIMEN_DISPLAY_REPORT:",
];

#[derive(Debug, Clone)]
pub(crate) struct SessionLog {
    path: PathBuf,
    writer: Arc<Mutex<Writer>>,
}
#[derive(Debug)]
struct Writer {
    file: File,
    bytes: u64,
    limit: u64,
    private_block: bool,
    markers: File,
    marker_bytes: u64,
    marker_head: Vec<u8>,
    marker_tail: std::collections::VecDeque<Vec<u8>>,
    marker_head_sealed: bool,
    marker_rewrites: u64,
}

/// Omit whole lines containing credential fields. Arbitrary user text isn't
/// collected by the app; input tracing is not enabled for ordinary sessions.
pub(crate) fn redact(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if [
        "token",
        "password",
        "passwd",
        "secret",
        "authorization",
        "cookie",
        "private key",
        "private_key",
        "api_key",
        "apikey",
        "credential",
    ]
    .iter()
    .any(|word| lower.contains(word))
        || line.split_whitespace().any(|part| {
            part.split_once("://").is_some_and(|(_, rest)| {
                rest.split('/')
                    .next()
                    .is_some_and(|authority| authority.contains('@'))
            })
        })
    {
        "[credential-bearing diagnostic omitted]".into()
    } else {
        line.to_owned()
    }
}

impl SessionLog {
    pub(crate) fn create(root: &Path) -> Result<Self> {
        crate::private_storage::private_dir(root)?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = root.join(format!("session-{stamp:020}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let file = private_file(&path.join("output.log"))?;
        let markers = private_file(&path.join("markers.log"))?;
        prune_sessions(root)?;
        Ok(Self {
            path,
            writer: Arc::new(Mutex::new(Writer {
                file,
                bytes: 0,
                limit: PART_BYTES,
                private_block: false,
                markers,
                marker_bytes: 0,
                marker_head: Vec::new(),
                marker_tail: std::collections::VecDeque::new(),
                marker_head_sealed: false,
                marker_rewrites: 0,
            })),
        })
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn capabilities(
        &self,
        capabilities: &limen_core::RuntimeCapabilities,
    ) -> Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(self.path.join("capabilities.json"))?;
        serde_json::to_writer_pretty(&mut file, capabilities)?;
        Ok(())
    }
    pub(crate) fn line(&self, stream: &str, line: &str) -> Result<()> {
        let mut w = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("session log lock poisoned"))?;
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
            w.private_block = true;
        }
        let safe = if w.private_block {
            "[private key material omitted]".into()
        } else {
            redact(line)
        };
        if line.contains("-----END ") && line.contains("PRIVATE KEY-----") {
            w.private_block = false;
        }
        let text = format!("[{stream}] {safe}\n");
        if is_marker(line) {
            persist_marker(&mut w, text.as_bytes())?;
        }
        if w.bytes + text.len() as u64 > w.limit {
            w.file.flush()?;
            let last = self.path.join(format!("output.{}.log", PARTS - 1));
            if last.exists() {
                fs::remove_file(last)?;
            }
            for part in (1..PARTS - 1).rev() {
                let from = self.path.join(format!("output.{part}.log"));
                if from.exists() {
                    fs::rename(from, self.path.join(format!("output.{}.log", part + 1)))?;
                }
            }
            fs::rename(self.path.join("output.log"), self.path.join("output.1.log"))?;
            w.file = private_file(&self.path.join("output.log"))?;
            w.bytes = 0;
        }
        w.file
            .write_all(text.as_bytes())
            .context("could not persist session output")?;
        w.bytes += text.len() as u64;
        Ok(())
    }
    pub(crate) fn summary(&self, text: &str) -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(self.path.join("session.txt"))?;
        let mut private_block = false;
        let safe = text
            .lines()
            .map(|line| {
                if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
                    private_block = true;
                }
                let safe = if private_block {
                    "[private key material omitted]".into()
                } else {
                    redact(line)
                };
                if line.contains("-----END ") && line.contains("PRIVATE KEY-----") {
                    private_block = false;
                }
                safe
            })
            .collect::<Vec<_>>()
            .join("\n");
        file.write_all(safe.as_bytes())?;
        file.sync_data()?;
        Ok(())
    }
}

pub(crate) fn prune_sessions(root: &Path) -> Result<()> {
    crate::storage_retention::real_path(root)?;
    if !root.try_exists()? {
        return Ok(());
    }
    let mut sessions = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && known_session(&entry.path())? {
            sessions.push(entry);
        }
    }
    sessions.sort_by_key(std::fs::DirEntry::file_name);
    let remove = sessions.len().saturating_sub(SESSIONS);
    for entry in sessions.into_iter().take(remove) {
        crate::storage_retention::remove(&entry.path())?;
    }
    Ok(())
}

/// The VM session log folder a game session ran in: the newest kept folder
/// created at or before `started_unix_seconds`. `None` once it was pruned.
pub(crate) fn folder_for(root: &Path, started_unix_seconds: u64) -> Result<Option<PathBuf>> {
    crate::storage_retention::real_path(root)?;
    if !root.try_exists()? {
        return Ok(None);
    }
    let limit = u128::from(started_unix_seconds).saturating_add(1) * 1_000_000_000;
    let mut best: Option<(u128, PathBuf)> = None;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !known_session(&entry.path())? {
            continue;
        }
        let stamp = entry
            .file_name()
            .to_str()
            .and_then(|n| n.strip_prefix("session-"))
            .and_then(|n| n.split_once('-'))
            .and_then(|(stamp, _)| stamp.parse::<u128>().ok());
        if let Some(stamp) = stamp.filter(|stamp| *stamp < limit)
            && best.as_ref().is_none_or(|(newest, _)| stamp > *newest)
        {
            best = Some((stamp, entry.path()));
        }
    }
    Ok(best.map(|(_, path)| path))
}

fn known_session(path: &Path) -> Result<bool> {
    let Some(name) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("session-"))
    else {
        return Ok(false);
    };
    if !name.split_once('-').is_some_and(|(stamp, pid)| {
        stamp.len() >= 20
            && stamp.bytes().all(|c| c.is_ascii_digit())
            && !pid.is_empty()
            && pid.bytes().all(|c| c.is_ascii_digit())
    }) {
        return Ok(false);
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if !entry.file_type()?.is_file()
            || !entry.file_name().to_str().is_some_and(|n| {
                [
                    "output.log",
                    "output.1.log",
                    "output.2.log",
                    "output.3.log",
                    "markers.log",
                    "session.txt",
                    "capabilities.json",
                ]
                .contains(&n)
            })
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn persist_marker(w: &mut Writer, text: &[u8]) -> std::io::Result<()> {
    if text.len() as u64 > MARKER_BYTES / 2 {
        return Ok(());
    }
    if !w.marker_head_sealed && (w.marker_head.len() + text.len()) as u64 <= MARKER_BYTES / 4 {
        w.marker_head.extend_from_slice(text);
    } else {
        w.marker_head_sealed = true;
        w.marker_tail.push_back(text.to_vec());
    }
    w.marker_bytes += text.len() as u64;
    if w.marker_bytes > MARKER_BYTES {
        // Trim a quarter at once: one rewrite per 128 KiB of markers, not one
        // per line on the thread that drains the VMM's output pipe.
        while w.marker_bytes > MARKER_BYTES * 3 / 4 {
            let Some(old) = w.marker_tail.pop_front() else {
                break;
            };
            w.marker_bytes -= old.len() as u64;
        }
        let mut retained = w.marker_head.clone();
        for line in &w.marker_tail {
            retained.extend_from_slice(line);
        }
        w.marker_rewrites += 1;
        w.markers.set_len(0)?;
        w.markers.seek(SeekFrom::Start(0))?;
        w.markers.write_all(&retained)
    } else {
        w.markers.write_all(text)
    }
}

fn is_marker(line: &str) -> bool {
    let line = line.trim_start();
    (line.starts_with("LIMEN_") && !STATUS_MARKERS.iter().any(|status| line.starts_with(status)))
        || limen_core::GuestSessionFailure::from_log_line(line).is_some()
}
fn private_file(path: &Path) -> std::io::Result<File> {
    crate::private_storage::create_private_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn session_rotation_preserves_unknown_and_symlinked_entries() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..12 {
            let path = root.path().join(format!("session-{n:020}-123"));
            fs::create_dir(&path).unwrap();
            fs::write(path.join("output.log"), b"diagnostic").unwrap();
        }
        let unknown = root.path().join("session-unknown");
        fs::create_dir(&unknown).unwrap();
        let malformed = root.path().join("session-00000000000000000000-456");
        fs::create_dir(&malformed).unwrap();
        fs::write(malformed.join("save.dat"), b"save").unwrap();
        let linked = root.path().join("session-00000000000000000000-789");
        std::os::unix::fs::symlink(&unknown, &linked).unwrap();
        prune_sessions(root.path()).unwrap();
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 13);
        assert!(unknown.exists());
        assert!(malformed.join("save.dat").exists());
        assert!(linked.is_symlink());
    }
    #[test]
    fn a_game_session_finds_the_log_folder_it_ran_in() {
        let root = tempfile::tempdir().unwrap();
        for (seconds, pid) in [(1_000_u128, 1), (2_000, 2), (3_000, 3)] {
            let path = root
                .path()
                .join(format!("session-{:020}-{pid}", seconds * 1_000_000_000 + 5));
            fs::create_dir(&path).unwrap();
            fs::write(path.join("output.log"), b"diagnostic").unwrap();
        }
        let found = |started| {
            folder_for(root.path(), started)
                .unwrap()
                .map(|p| p.file_name().unwrap().to_owned())
        };
        assert_eq!(found(2_500).unwrap(), "session-00000002000000000005-2");
        assert_eq!(found(2_000).unwrap(), "session-00000002000000000005-2");
        assert_eq!(found(9_000).unwrap(), "session-00000003000000000005-3");
        assert_eq!(found(999), None);
        assert_eq!(
            folder_for(&root.path().join("missing"), 2_500).unwrap(),
            None
        );
    }
    #[test]
    fn markers_survive_frame_rotation_and_have_a_separate_size_cap() {
        let root = tempfile::tempdir().unwrap();
        let log = SessionLog::create(root.path()).unwrap();
        log.writer.lock().unwrap().limit = 80;
        log.line("stdout", "LIMEN_MEMORY_READY:zram=1").unwrap();
        log.line("stdout", "LIMEN_WARNING:password=hidden").unwrap();
        for _ in 0..40 {
            log.line("stdout", "frame presented").unwrap();
        }
        let text = fs::read_to_string(log.path.join("markers.log")).unwrap();
        assert!(text.contains("LIMEN_MEMORY_READY"));
        assert!(text.contains("omitted"));
        assert!(!text.contains("hidden"));
        assert!(!text.contains("frame presented"));
        for _ in 0..200 {
            log.line("stdout", &format!("LIMEN_TEST:{}", "x".repeat(4096)))
                .unwrap();
        }
        log.line("stdout", "LIMEN_LINUX_SHELL_FAILED:late failure")
            .unwrap();
        let markers = fs::read_to_string(log.path.join("markers.log")).unwrap();
        assert!(markers.contains("LIMEN_MEMORY_READY"));
        assert!(markers.contains("late failure"));
        assert!(fs::metadata(log.path.join("markers.log")).unwrap().len() <= MARKER_BYTES);
    }
    #[test]
    fn a_full_marker_log_is_rewritten_rarely_and_skips_status_lines() {
        let root = tempfile::tempdir().unwrap();
        let log = SessionLog::create(root.path()).unwrap();
        let line = format!("LIMEN_TEST:{}", "x".repeat(1000));
        for _ in 0..2000 {
            log.line("stderr", &line).unwrap();
        }
        // ~2 MB of markers through a 512 KiB cap: a handful of rewrites.
        let rewrites = log.writer.lock().unwrap().marker_rewrites;
        assert!((1..=16).contains(&rewrites), "{rewrites} rewrites");
        for status in STATUS_MARKERS {
            log.line("stderr", &format!("{status}{{}}")).unwrap();
        }
        let markers = fs::read_to_string(log.path.join("markers.log")).unwrap();
        assert!(
            STATUS_MARKERS
                .iter()
                .all(|status| !markers.contains(status))
        );
        let output = fs::read_to_string(log.path.join("output.log")).unwrap();
        assert!(STATUS_MARKERS.iter().all(|status| output.contains(status)));
    }
    #[test]
    fn capability_refresh_replaces_the_previous_json_report() {
        let root = tempfile::tempdir().unwrap();
        let log = SessionLog::create(root.path()).unwrap();
        let mut capabilities = limen_core::RuntimeCapabilities::from_toml(include_str!(
            "../../../examples/capabilities.toml"
        ))
        .unwrap();
        log.capabilities(&capabilities).unwrap();
        capabilities.backends.clear();
        log.capabilities(&capabilities).unwrap();
        let saved: limen_core::RuntimeCapabilities =
            serde_json::from_slice(&fs::read(log.path.join("capabilities.json")).unwrap()).unwrap();
        assert!(saved.backends.is_empty());
    }
    #[test]
    fn rotates_streams_retains_final_failure_and_redacts_secrets() {
        let root = tempfile::tempdir().unwrap();
        let log = SessionLog::create(root.path()).unwrap();
        log.writer.lock().unwrap().limit = 80;
        for _ in 0..10 {
            log.line("stderr", "renderer worker diagnostic repeated")
                .unwrap();
        }
        log.line("stdout", "password=do-not-save").unwrap();
        log.summary("Renderer failed: worker disconnected").unwrap();
        let text = fs::read_to_string(log.path.join("output.log")).unwrap();
        assert!(text.contains("omitted"));
        assert!(!text.contains("do-not-save"));
        assert!(log.path.join("output.3.log").exists());
        assert!(!log.path.join("output.4.log").exists());
        assert!(
            fs::read_to_string(log.path.join("session.txt"))
                .unwrap()
                .contains("worker disconnected")
        );
        assert_eq!(
            fs::metadata(log.path.join("output.log"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[test]
    fn retains_ten_sessions_without_removing_unrelated_files() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("keep"), "user").unwrap();
        for _ in 0..12 {
            SessionLog::create(root.path()).unwrap();
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 11);
        assert!(root.path().join("keep").exists());
        assert_eq!(
            redact("Authorization: Bearer abc"),
            "[credential-bearing diagnostic omitted]"
        );
        assert_eq!(
            redact("https://alice:hunter2@server/path"),
            "[credential-bearing diagnostic omitted]"
        );
        let log = SessionLog::create(root.path()).unwrap();
        for line in [
            concat!("-----BEGIN ", "PRIVATE KEY-----"),
            "keybody",
            "-----END PRIVATE KEY-----",
        ] {
            log.line("stderr", line).unwrap();
        }
        assert!(
            !fs::read_to_string(log.path.join("output.log"))
                .unwrap()
                .contains("keybody")
        );
        log.summary(concat!(
            "failure\n-----BEGIN ",
            "PRIVATE KEY-----\nkeybody\n-----END PRIVATE KEY-----"
        ))
        .unwrap();
        assert!(
            !fs::read_to_string(log.path.join("session.txt"))
                .unwrap()
                .contains("keybody")
        );
    }
}
