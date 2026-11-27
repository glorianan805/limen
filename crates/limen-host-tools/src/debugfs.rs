//! Bounded parsing of e2fsprogs `debugfs` output from guest-written disks.
//!
//! The guest's root account can write any byte into its own ext4 image, so a
//! filename, symlink target, directory tree or inode field read back on the
//! host is untrusted input. Every parser here bounds what it accepts and
//! returns an error rather than guessing or panicking:
//!
//! - one inode's fields come from their own lines (`Inode:`/`Type:`/`Mode:` on
//!   the first line, `User:`/`Group:`/`Size:` on theirs), never from a search
//!   of the whole reply, so text inside a symlink target cannot change the
//!   inode's type or owner;
//! - names, paths, symlink targets and path depth have fixed limits;
//! - a reply that holds more or fewer responses than requests is rejected, so
//!   a name containing debugfs's prompt cannot shift one inode's reply onto
//!   another path;
//! - [`read_file`] bounds the bytes it reads and the time it waits.
//!
//! The caller still bounds total entries and bytes for a whole walk (see
//! `runtime_migration::inspect`), and the tool's own captured output.

use crate::env::parser_command;
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

/// ext4's own filename limit.
pub const MAX_NAME_BYTES: usize = 255;
/// Longest guest path the host will name in a debugfs command (`PATH_MAX`
/// less its terminator).
pub const MAX_PATH_BYTES: usize = 4095;
/// Deepest guest path a walk descends to. Runtime-owned trees are far
/// shallower; each level costs one debugfs round, so this also bounds a walk
/// of a deliberately deep chain of directories.
pub const MAX_DEPTH: usize = 128;
/// Longest symlink target, as on Linux.
pub const MAX_LINK_BYTES: u64 = 4095;
/// Permission, set-id and sticky bits; `stat` prints no type bits in `Mode:`.
pub const MAX_MODE: u32 = 0o7777;

/// Quote one path in debugfs's command language.
///
/// Process argv quoting does not protect a tool's own command language:
/// a quote, backslash or control character could end the argument or the
/// command. Those are rejected, never escaped.
///
/// # Errors
/// Rejects non-UTF-8 paths, unsupported characters and over-long paths.
pub fn quote(path: &Path) -> Result<String> {
    let text = path.to_str().context("migration path isn't UTF-8")?;
    if text
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\')
    {
        bail!("unsupported character in migration path");
    }
    if text.len() > MAX_PATH_BYTES {
        bail!("migration path exceeds {MAX_PATH_BYTES} bytes");
    }
    Ok(format!("\"{text}\""))
}

/// Split one `debugfs -f` reply into a body per request, in order.
///
/// # Errors
/// Fails unless the reply holds exactly one echoed response per request.
pub fn split_responses(stdout: &str, requests: &[String]) -> Result<Vec<String>> {
    let sections: Vec<_> = stdout.split("debugfs: ").skip(1).collect();
    if sections.len() != requests.len() {
        bail!(
            "incomplete debugfs inspection: {} responses for {} requests",
            sections.len(),
            requests.len()
        );
    }
    sections
        .iter()
        .zip(requests)
        .map(|(section, request)| {
            let (echo, body) = section
                .split_once('\n')
                .context("missing debugfs response")?;
            if echo != request {
                bail!("unexpected debugfs response");
            }
            Ok(body.to_owned())
        })
        .collect()
}

/// The first diagnostic line that is a real failure. A missing path is
/// expected for optional roots and ancestors; debugfs often exits zero on a
/// command error, so every other line counts.
#[must_use]
pub fn unexpected_stderr(stderr: &str) -> Option<&str> {
    stderr.lines().find(|line| {
        !line.starts_with("debugfs ")
            && !line.contains("File not found by ext2_lookup")
            && !line.trim().is_empty()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InodeKind {
    Directory,
    Regular,
    Symlink,
    /// A FIFO, socket, device or anything else debugfs names.
    Other(String),
}

/// The fields Limen uses from one `stat` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub inode: u64,
    pub kind: InodeKind,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    /// A target stored in the inode itself. A longer target lives in a data
    /// block and must be read with `dump`, bounded by [`MAX_LINK_BYTES`].
    pub fast_link: Option<String>,
}

fn field<'a>(tokens: &[&'a str], key: &str) -> Result<&'a str> {
    tokens
        .iter()
        .position(|token| *token == key)
        .and_then(|index| tokens.get(index + 1))
        .copied()
        .with_context(|| format!("missing runtime {key} field"))
}

fn number<T: std::str::FromStr>(tokens: &[&str], key: &str) -> Result<T> {
    field(tokens, key)?
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid runtime {key} field"))
}

/// Parse one `stat` body. An empty body is a missing path (debugfs reports
/// that on stderr) and returns `None`.
///
/// # Errors
/// Rejects a reply that doesn't start with its inode line, missing or
/// malformed fields, an out-of-range mode, or an unsafe fast symlink target.
pub fn parse_stat(body: &str) -> Result<Option<Stat>> {
    if body.trim().is_empty() {
        return Ok(None);
    }
    let mut lines = body.lines();
    let first = lines.next().unwrap_or_default();
    let header = first
        .strip_prefix("Inode: ")
        .context("unexpected debugfs stat output")?;
    let (inode, rest) = header
        .trim_start()
        .split_once(char::is_whitespace)
        .context("missing runtime Inode: field")?;
    let inode = inode.parse().context("invalid runtime Inode: field")?;
    let kind = rest
        .trim_start()
        .strip_prefix("Type: ")
        .and_then(|rest| rest.split_once("Mode:"))
        .map(|(kind, _)| kind.trim())
        .context("missing runtime Type: field")?;
    let kind = match kind {
        "directory" => InodeKind::Directory,
        "regular" => InodeKind::Regular,
        "symlink" | "symbolic link" => InodeKind::Symlink,
        other => InodeKind::Other(other.to_owned()),
    };
    let tokens: Vec<_> = first.split_whitespace().collect();
    let mode = u32::from_str_radix(field(&tokens, "Mode:")?, 8)
        .ok()
        .filter(|mode| *mode <= MAX_MODE)
        .context("invalid runtime Mode: field")?;
    // Owners and size share one line; the first one is the inode's own.
    let owner_line = lines
        .clone()
        .find(|line| line.starts_with("User:"))
        .context("missing runtime User: field")?;
    let tokens: Vec<_> = owner_line.split_whitespace().collect();
    let fast_link = lines
        .find_map(|line| line.strip_prefix("Fast link dest: "))
        .map(|dest| {
            dest.strip_prefix('"')
                .and_then(|dest| dest.strip_suffix('"'))
                .context("unsupported runtime symlink target")
                .and_then(|dest| link_target(dest.as_bytes()))
        })
        .transpose()?;
    if fast_link.is_some() && kind != InodeKind::Symlink {
        bail!("runtime inode has a link target but isn't a symlink");
    }
    Ok(Some(Stat {
        inode,
        kind,
        mode,
        uid: number(&tokens, "User:")?,
        gid: number(&tokens, "Group:")?,
        size: number(&tokens, "Size:")?,
        fast_link,
    }))
}

/// One run of a file's blocks: `blocks` filesystem blocks starting at file
/// block `logical` are stored at image block `physical`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub logical: u64,
    pub physical: u64,
    pub blocks: u64,
}

/// Parse the data extents from one `stat` body, in file order.
///
/// A file block no extent covers is a hole and reads as zeros. Extent-tree
/// blocks (`ETB`) hold no file data and are skipped.
///
/// # Errors
/// Rejects anything but plain initialized extents: a block-mapped inode
/// (`BLOCKS:`), an uninitialized extent, an unknown item, or runs that are
/// empty, out of order or overlapping. A caller then has no map for the file
/// rather than a wrong one.
pub fn parse_extents(body: &str) -> Result<Vec<Extent>> {
    let mut lines = body.lines();
    if body.lines().any(|line| line.trim() == "BLOCKS:") {
        bail!("runtime inode uses a block map, not extents");
    }
    if !lines.any(|line| line.trim() == "EXTENTS:") {
        return Ok(Vec::new());
    }
    let runs = lines.next().unwrap_or_default().trim();
    let mut extents: Vec<Extent> = Vec::new();
    for item in runs.split(", ").filter(|item| !item.is_empty()) {
        let (range, location) = item
            .strip_prefix('(')
            .and_then(|item| item.split_once("):"))
            .with_context(|| format!("unsupported runtime extent: {}", printable(item)))?;
        if range.starts_with("ETB") && range[3..].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pair = |text: &str| -> Result<(u64, u64)> {
            let (from, to) = text.split_once('-').unwrap_or((text, text));
            let parse = |value: &str| {
                value
                    .parse::<u64>()
                    .ok()
                    .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
                    .with_context(|| format!("unsupported runtime extent: {}", printable(item)))
            };
            Ok((parse(from)?, parse(to)?))
        };
        let (first, last) = pair(range)?;
        let (start, end) = pair(location)?;
        if last < first || end < start || last - first != end - start {
            bail!("inconsistent runtime extent: {}", printable(item));
        }
        if extents
            .last()
            .is_some_and(|previous| first < previous.logical + previous.blocks)
        {
            bail!("runtime extents are out of order: {}", printable(item));
        }
        extents.push(Extent {
            logical: first,
            physical: start,
            blocks: last - first + 1,
        });
    }
    Ok(extents)
}

/// Validate a symlink target read from the image.
///
/// A target is only compared here; writing one back goes through [`quote`],
/// which also refuses quotes and backslashes. Control characters are refused
/// now, because a newline would end the `Fast link dest:` line early.
///
/// # Errors
/// Rejects empty, over-long or non-UTF-8 targets and control characters.
pub fn link_target(bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_LINK_BYTES {
        bail!("runtime symlink target length is unsupported");
    }
    let text = std::str::from_utf8(bytes).context("runtime symlink target isn't UTF-8")?;
    if text.chars().any(char::is_control) {
        bail!("unsupported character in runtime symlink target");
    }
    Ok(text.to_owned())
}

/// One `ls -p` entry other than `.`, `..` and deleted (inode 0) slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub inode: u64,
    pub name: String,
}

/// Parse one `ls -p` body: `/inode/mode/uid/gid/name/size/` per line.
///
/// # Errors
/// Rejects a line with the wrong shape, an invalid inode number, and an empty,
/// over-long or unquotable name.
pub fn parse_listing(body: &str) -> Result<Vec<DirEntry>> {
    let mut entries = Vec::new();
    for line in body.lines().filter(|line| !line.is_empty()) {
        let fields: Vec<_> = line.split('/').collect();
        if fields.len() != 8 || !fields[0].is_empty() || !fields[7].is_empty() {
            bail!("unsupported runtime directory entry: {}", printable(line));
        }
        let inode: u64 = fields[1]
            .parse()
            .with_context(|| format!("invalid runtime directory entry: {}", printable(line)))?;
        let name = fields[5];
        if inode == 0 || name == "." || name == ".." {
            continue;
        }
        if name.is_empty() {
            bail!("empty runtime filename");
        }
        if name.len() > MAX_NAME_BYTES {
            bail!("runtime filename exceeds {MAX_NAME_BYTES} bytes");
        }
        quote(Path::new(name))?;
        entries.push(DirEntry {
            inode,
            name: name.to_owned(),
        });
    }
    Ok(entries)
}

/// A directory entry's absolute guest path, within the path and depth limits.
///
/// # Errors
/// Rejects an over-long or over-deep path, or one [`quote`] refuses.
pub fn child_path(directory: &str, name: &str) -> Result<String> {
    let path = format!("{directory}/{name}");
    if path.split('/').filter(|part| !part.is_empty()).count() > MAX_DEPTH {
        bail!("runtime tree is deeper than {MAX_DEPTH} directories");
    }
    quote(Path::new(&path))?;
    Ok(path)
}

/// Keep a diagnostic line short and free of control characters.
fn printable(line: &str) -> String {
    line.chars()
        .take(160)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Run a parser with its stdout bounded to `limit` bytes and its run time to
/// `deadline`. Stderr is drained and discarded so it cannot fill a pipe or a
/// disk. The child is killed and reaped on every early return.
///
/// # Errors
/// Fails if the tool cannot start, exceeds either bound, or exits non-zero.
pub fn run_bounded(command: &mut Command, limit: u64, deadline: Duration) -> Result<Vec<u8>> {
    struct Owned(std::process::Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }
    let started = Instant::now();
    let mut child = Owned(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not start the filesystem tool")?,
    );
    let stdout = child.0.stdout.take().context("tool stdout missing")?;
    let mut stderr = child.0.stderr.take().context("tool stderr missing")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let drain = std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    // The reader finishes at end of output or one byte past the limit.
    // Stdout closes when the tool exits, unless a descendant still holds it.
    while !reader.is_finished() {
        if started.elapsed() >= deadline {
            bail!("filesystem tool did not finish within {deadline:?}");
        }
        std::thread::sleep(POLL);
    }
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("filesystem tool reader panicked"))??;
    if bytes.len() as u64 > limit {
        bail!("filesystem tool output exceeds {limit} bytes");
    }
    let status: ExitStatus = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if started.elapsed() >= deadline {
            bail!("filesystem tool did not finish within {deadline:?}");
        }
        std::thread::sleep(POLL);
    };
    ensure!(status.success(), "filesystem tool failed: {status}");
    // The stderr drain is detached; a descendant holding it can't block us.
    drop(drain);
    Ok(bytes)
}

const POLL: Duration = Duration::from_millis(5);

/// Longest `stat` reply [`read_file`] accepts. A small file's reply is about
/// 1 KiB; a heavily fragmented one lists more extents but stays far below.
pub const MAX_STAT_REPLY_BYTES: u64 = 1024 * 1024;
/// How long one offline read may take, including opening the image.
pub const READ_DEADLINE: Duration = Duration::from_secs(120);

/// Read one regular guest file from an offline image, at most `max_bytes`.
///
/// # Errors
/// Fails if the path is missing, isn't a regular file, is larger than
/// `max_bytes`, or debugfs exceeds its output or time bound.
pub fn read_file(debugfs: &Path, disk: &Path, path: &str, max_bytes: u64) -> Result<Vec<u8>> {
    let guest = quote(Path::new(path))?;
    let reply = run_bounded(
        parser_command(debugfs)
            .arg("-R")
            .arg(format!("stat {guest}"))
            .arg(disk),
        MAX_STAT_REPLY_BYTES,
        READ_DEADLINE,
    )
    .with_context(|| format!("could not inspect {path} in the Linux disk"))?;
    let stat = parse_stat(&String::from_utf8_lossy(&reply))?
        .with_context(|| format!("{path} is missing from the Linux disk"))?;
    ensure!(
        stat.kind == InodeKind::Regular,
        "{path} isn't a regular file in the Linux disk"
    );
    ensure!(
        stat.size <= max_bytes,
        "{path} in the Linux disk is larger than {max_bytes} bytes"
    );
    let bytes = run_bounded(
        parser_command(debugfs)
            .arg("-R")
            .arg(format!("cat {guest}"))
            .arg(disk),
        stat.size,
        READ_DEADLINE,
    )
    .with_context(|| format!("could not read {path} from the Linux disk"))?;
    ensure!(
        bytes.len() as u64 == stat.size,
        "{path} changed while it was read from the Linux disk"
    );
    Ok(bytes)
}

#[cfg(test)]
#[path = "debugfs_tests.rs"]
mod tests;
