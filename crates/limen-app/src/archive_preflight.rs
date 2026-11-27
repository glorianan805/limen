//! Structured preflight of a tar archive before the system tar extracts it.
//!
//! A newline-delimited `tar -t` listing is not an archive model: it hides
//! member types, link targets and sizes. This reader parses the (optionally
//! zstd-compressed) header stream itself and rejects, before anything is
//! written: absolute or `..` paths, duplicates, device nodes, FIFOs, sparse
//! and other special entries, symlinks/hardlinks whose targets leave the
//! package, members below a symlink, and more entries, depth or expanded bytes
//! than the caller allows. It keeps reading past end-of-archive blocks, as
//! macOS tar does with `read_concatenated_archives`, so hidden members after
//! padding are checked too.
//!
//! Extraction still uses the existing system tar. [`bounded_extraction`] caps
//! the size of every file that tar writes at the largest declared member, so a
//! header that tar interprets differently from this parser cannot expand past
//! the preflighted limit.

use crate::{archive_tool::tool_command, setup_control::SetupControl};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    process::Command,
};

const BLOCK: usize = 512;
const MAX_NAME_BYTES: usize = 4096;
const MAX_EXTENDED_HEADER_BYTES: u64 = 64 * 1024;
const MAX_LINK_HOPS: usize = 40;

/// What an archive may contain. Every limit is enforced before extraction.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ArchiveLimits {
    pub max_entries: usize,
    pub max_expanded_bytes: u64,
    pub max_depth: usize,
    pub allow_directories: bool,
    pub allow_links: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File { size: u64 },
    Directory,
    Symlink { target: String },
    Hardlink { target: String },
}

/// The validated archive model, in archive order with normalized paths.
#[derive(Debug, Default)]
pub(crate) struct ArchiveSummary {
    pub entries: Vec<(String, EntryKind)>,
    pub expanded_bytes: u64,
    pub largest_file: u64,
}

impl ArchiveSummary {
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(name, _)| name.as_str())
    }
}

/// Parse and validate `archive` without writing anything.
///
/// # Errors
/// Any malformed header, unsupported entry type or limit violation.
pub(crate) fn preflight(
    archive: &Path,
    limits: &ArchiveLimits,
    control: &SetupControl,
) -> Result<ArchiveSummary> {
    control.check_cancelled()?;
    let mut magic = [0_u8; 4];
    let count = std::fs::File::open(archive)
        .with_context(|| format!("could not open archive {}", archive.display()))?
        .read(&mut magic)?;
    if count == 4 && magic == [0x28, 0xb5, 0x2f, 0xfd] {
        let mut command = tool_command("zstd")?;
        command
            .args(["-q", "-d", "-c", "--long=31", "--"])
            .arg(archive);
        control
            .stream_stdout(&mut command, |stdout| parse(stdout, limits, Some(control)))
            .context("archive could not be checked")
    } else {
        let file = std::fs::File::open(archive)?;
        parse(file, limits, Some(control))
    }
}

/// Configure a system-tar extraction so no written file can exceed the
/// largest regular member that preflight accepted.
pub(crate) fn bounded_extraction(command: &mut Command, summary: &ArchiveSummary) {
    use std::os::unix::process::CommandExt;
    // tar writes in whole blocks; allow the final partial block.
    let limit = summary
        .largest_file
        .saturating_add(BLOCK as u64)
        .max(BLOCK as u64);
    // SAFETY: setrlimit is async-signal-safe and touches only the child.
    unsafe {
        command.pre_exec(move || {
            rustix::process::setrlimit(
                rustix::process::Resource::Fsize,
                rustix::process::Rlimit {
                    current: Some(limit),
                    maximum: Some(limit),
                },
            )
            .map_err(std::io::Error::from)
        });
    }
}

#[derive(Default)]
struct Pending {
    path: Option<String>,
    link: Option<String>,
    size: Option<u64>,
}

#[allow(clippy::too_many_lines)] // One pass owns header state, limits and link bookkeeping.
pub(crate) fn parse(
    mut input: impl Read,
    limits: &ArchiveLimits,
    control: Option<&SetupControl>,
) -> Result<ArchiveSummary> {
    let mut summary = ArchiveSummary::default();
    let mut seen = BTreeSet::new();
    let mut kinds: BTreeMap<String, EntryKind> = BTreeMap::new();
    let mut pending = Pending::default();
    let mut header = [0_u8; BLOCK];
    let mut members = 0_usize;
    loop {
        if let Some(control) = control {
            control.check_cancelled()?;
        }
        if !read_block(&mut input, &mut header)? {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            // End-of-archive padding; keep scanning for concatenated members.
            ensure!(
                pending.path.is_none() && pending.link.is_none() && pending.size.is_none(),
                "archive ends inside an extended header"
            );
            continue;
        }
        verify_checksum(&header)?;
        let flag = header[156];
        let size = pending
            .size
            .take()
            .map_or_else(|| numeric(&header[124..136]), Ok)?;
        match flag {
            b'x' => {
                let data = read_extended(&mut input, size)?;
                apply_pax(&data, &mut pending)?;
                continue;
            }
            b'L' | b'K' => {
                let data = read_extended(&mut input, size)?;
                let value = c_string(&data)?;
                if flag == b'L' {
                    pending.path = Some(value);
                } else {
                    pending.link = Some(value);
                }
                continue;
            }
            b'g' => bail!("archive uses an unsupported global header"),
            _ => {}
        }
        let raw_name = match pending.path.take() {
            Some(name) => name,
            None => header_name(&header)?,
        };
        let raw_link = match pending.link.take() {
            Some(link) => link,
            None => c_string(&header[157..257])?,
        };
        members += 1;
        ensure!(
            members <= limits.max_entries,
            "archive has too many entries"
        );
        let name = normalize(&raw_name, limits.max_depth)?;
        let kind = match flag {
            b'0' | 0 => EntryKind::File { size },
            b'5' => EntryKind::Directory,
            b'2' => EntryKind::Symlink { target: raw_link },
            b'1' => EntryKind::Hardlink {
                target: normalize(&raw_link, limits.max_depth)?,
            },
            b'3' | b'4' => bail!("archive contains a device node: {name}"),
            b'6' => bail!("archive contains a FIFO: {name}"),
            b'S' => bail!("archive contains a sparse member: {name}"),
            other => bail!(
                "archive member {name} has unsupported type {:?}",
                char::from(other)
            ),
        };
        // Directory/link entries carry no data; anything else is malformed.
        if !matches!(kind, EntryKind::File { .. }) {
            ensure!(size == 0, "archive member {name} has unexpected data");
        }
        if name.is_empty() {
            // The package root itself ("./"). Only a directory may name it.
            ensure!(kind == EntryKind::Directory, "archive root is not a folder");
            continue;
        }
        match &kind {
            EntryKind::File { size } => {
                summary.expanded_bytes = summary.expanded_bytes.saturating_add(*size);
                summary.largest_file = summary.largest_file.max(*size);
                ensure!(
                    summary.expanded_bytes <= limits.max_expanded_bytes,
                    "archive expands beyond its allowed size"
                );
            }
            EntryKind::Directory => ensure!(
                limits.allow_directories,
                "archive contains an unexpected folder: {name}"
            ),
            EntryKind::Symlink { target } => {
                ensure!(limits.allow_links, "archive contains a link: {name}");
                ensure!(
                    !target.is_empty() && !target.starts_with('/') && !target.contains('\0'),
                    "archive link {name} has an absolute or empty target"
                );
            }
            EntryKind::Hardlink { target } => {
                ensure!(limits.allow_links, "archive contains a link: {name}");
                ensure!(
                    matches!(kinds.get(target), Some(EntryKind::File { .. })),
                    "archive hard link {name} does not name an earlier file"
                );
            }
        }
        // Writing below a symlink member would follow it during extraction.
        let mut ancestor = name.as_str();
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            ensure!(
                !matches!(kinds.get(parent), Some(EntryKind::Symlink { .. })),
                "archive member {name} is below a link"
            );
            ancestor = parent;
        }
        ensure!(
            seen.insert(name.clone()),
            "archive contains duplicate member {name}"
        );
        kinds.insert(name.clone(), kind.clone());
        summary.entries.push((name, kind));
        skip_data(&mut input, size)?;
    }
    ensure!(
        pending.path.is_none() && pending.link.is_none() && pending.size.is_none(),
        "archive ends inside an extended header"
    );
    for (name, kind) in &summary.entries {
        if let EntryKind::Symlink { target } = kind {
            resolve_contained(name, target, &kinds, limits.max_depth)
                .with_context(|| format!("archive link {name} escapes the package"))?;
        }
    }
    Ok(summary)
}

/// Resolve a symlink like the filesystem would, expanding other archive
/// symlinks on the way, and require every step to stay inside the package.
fn resolve_contained(
    name: &str,
    target: &str,
    kinds: &BTreeMap<String, EntryKind>,
    max_depth: usize,
) -> Result<()> {
    let mut stack: Vec<String> = name.split('/').map(str::to_owned).collect();
    stack.pop();
    let mut queue: Vec<String> = target.rsplit('/').map(str::to_owned).collect();
    let mut hops = 0;
    while let Some(part) = queue.pop() {
        match part.as_str() {
            "" | "." => {}
            ".." => {
                ensure!(stack.pop().is_some(), "link leaves the package");
            }
            _ => {
                stack.push(part);
                ensure!(stack.len() <= max_depth, "link is too deep");
                let current = stack.join("/");
                if let Some(EntryKind::Symlink { target }) = kinds.get(&current) {
                    hops += 1;
                    ensure!(hops <= MAX_LINK_HOPS, "too many nested links");
                    ensure!(!target.starts_with('/'), "link leaves the package");
                    stack.pop();
                    queue.extend(target.rsplit('/').map(str::to_owned));
                }
            }
        }
    }
    Ok(())
}

/// Normalize a member path: no absolute paths, no `..`, no NUL/control
/// characters; `.` components and a trailing slash are dropped.
fn normalize(raw: &str, max_depth: usize) -> Result<String> {
    ensure!(
        raw.len() <= MAX_NAME_BYTES,
        "archive member name is too long"
    );
    ensure!(!raw.starts_with('/'), "archive member {raw:?} is absolute");
    ensure!(
        !raw.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\'),
        "archive member {raw:?} has an unsupported character"
    );
    let mut parts = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => bail!("archive member {raw:?} leaves the package"),
            _ => parts.push(part),
        }
    }
    ensure!(
        parts.len() <= max_depth,
        "archive member {raw:?} is too deep"
    );
    Ok(parts.join("/"))
}

fn read_block(input: &mut impl Read, block: &mut [u8; BLOCK]) -> Result<bool> {
    let mut filled = 0;
    while filled < BLOCK {
        let count = input.read(&mut block[filled..])?;
        if count == 0 {
            ensure!(filled == 0, "archive is truncated");
            return Ok(false);
        }
        filled += count;
    }
    Ok(true)
}

fn padded(size: u64) -> Result<u64> {
    size.checked_add(BLOCK as u64 - 1)
        .map(|value| value / BLOCK as u64 * BLOCK as u64)
        .context("archive member size overflows")
}

fn skip_data(input: &mut impl Read, size: u64) -> Result<()> {
    let length = padded(size)?;
    let copied = std::io::copy(&mut input.take(length), &mut std::io::sink())?;
    ensure!(copied == length, "archive is truncated");
    Ok(())
}

fn read_extended(input: &mut impl Read, size: u64) -> Result<Vec<u8>> {
    ensure!(
        size <= MAX_EXTENDED_HEADER_BYTES,
        "archive extended header is too large"
    );
    let length = usize::try_from(padded(size)?)?;
    let mut data = vec![0; length];
    input
        .read_exact(&mut data)
        .context("archive is truncated")?;
    data.truncate(usize::try_from(size)?);
    Ok(data)
}

fn apply_pax(data: &[u8], pending: &mut Pending) -> Result<()> {
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .context("malformed archive extended header")?;
        let length: usize = std::str::from_utf8(&rest[..space])?
            .parse()
            .context("malformed archive extended header")?;
        ensure!(
            length > space + 1 && length <= rest.len() && rest[length - 1] == b'\n',
            "malformed archive extended header"
        );
        let record = std::str::from_utf8(&rest[space + 1..length - 1])
            .context("archive extended header is not UTF-8")?;
        let (key, value) = record
            .split_once('=')
            .context("malformed archive extended header")?;
        match key {
            "path" => pending.path = Some(value.to_owned()),
            "linkpath" => pending.link = Some(value.to_owned()),
            "size" => pending.size = Some(value.parse().context("invalid archive size")?),
            _ if key.starts_with("GNU.sparse") => bail!("archive contains a sparse member"),
            _ => {}
        }
        rest = &rest[length..];
    }
    Ok(())
}

fn verify_checksum(header: &[u8; BLOCK]) -> Result<()> {
    let expected = numeric(&header[148..156])?;
    let actual: u64 = header
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                u64::from(b' ')
            } else {
                u64::from(byte)
            }
        })
        .sum();
    ensure!(actual == expected, "archive header checksum mismatch");
    Ok(())
}

/// Octal (NUL/space terminated) or GNU base-256 numeric field.
fn numeric(field: &[u8]) -> Result<u64> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        ensure!(
            field[0] == 0x80,
            "archive uses a negative or oversized number"
        );
        let mut value = 0_u64;
        for &byte in &field[1..] {
            value = value
                .checked_mul(256)
                .and_then(|v| v.checked_add(u64::from(byte)))
                .context("archive number overflows")?;
        }
        return Ok(value);
    }
    let text = std::str::from_utf8(field)?.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).context("archive has an invalid numeric field")
}

fn c_string(bytes: &[u8]) -> Result<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Ok(std::str::from_utf8(&bytes[..end])
        .context("archive member name is not UTF-8")?
        .to_owned())
}

fn header_name(header: &[u8; BLOCK]) -> Result<String> {
    let name = c_string(&header[..100])?;
    // Only POSIX ustar uses the prefix field; GNU reuses that area.
    if &header[257..263] == b"ustar\0" {
        let prefix = c_string(&header[345..500])?;
        if !prefix.is_empty() {
            return Ok(format!("{prefix}/{name}"));
        }
    }
    Ok(name)
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::needless_pass_by_value)]
pub(crate) mod tests {
    use super::*;

    /// Minimal tar writer for crafted archives that normal tools refuse to make.
    pub(crate) struct Crafted(pub Vec<u8>);

    impl Crafted {
        pub(crate) fn new() -> Self {
            Self(Vec::new())
        }
        pub(crate) fn entry(mut self, name: &str, flag: u8, link: &str, data: &[u8]) -> Self {
            self.header(name, flag, link, data.len() as u64);
            self.0.extend_from_slice(data);
            self.0
                .resize(padded(self.0.len() as u64).unwrap() as usize, 0);
            self
        }
        pub(crate) fn lying(mut self, name: &str, declared: u64, data: &[u8]) -> Self {
            self.header(name, b'0', "", declared);
            self.0.extend_from_slice(data);
            self.0
                .resize(padded(self.0.len() as u64).unwrap() as usize, 0);
            self
        }
        fn header(&mut self, name: &str, flag: u8, link: &str, size: u64) {
            let mut header = [0_u8; BLOCK];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..107].copy_from_slice(b"0000644");
            header[108..115].copy_from_slice(b"0000000");
            header[116..123].copy_from_slice(b"0000000");
            header[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
            header[136..147].copy_from_slice(b"00000000000");
            header[156] = flag;
            header[157..157 + link.len()].copy_from_slice(link.as_bytes());
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            header[148..156].fill(b' ');
            let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
            header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            self.0.extend_from_slice(&header);
        }
        pub(crate) fn finish(mut self) -> Vec<u8> {
            self.0.extend_from_slice(&[0; BLOCK * 2]);
            self.0
        }
    }

    pub(crate) const PACKAGE: ArchiveLimits = ArchiveLimits {
        max_entries: 100,
        max_expanded_bytes: 4096,
        max_depth: 16,
        allow_directories: true,
        allow_links: true,
    };

    fn check(archive: Vec<u8>) -> Result<ArchiveSummary> {
        parse(archive.as_slice(), &PACKAGE, None)
    }

    fn rejected(archive: Vec<u8>, reason: &str) {
        let error = format!("{:#}", check(archive).unwrap_err());
        assert!(error.contains(reason), "{error}");
    }

    #[test]
    fn contained_links_directories_and_files_are_accepted() {
        let summary = check(
            Crafted::new()
                .entry("./", b'5', "", b"")
                .entry("usr/lib/", b'5', "", b"")
                .entry("usr/lib/libx.so.1", b'0', "", b"abc")
                .entry("usr/lib/libx.so", b'2', "libx.so.1", b"")
                .entry("usr/lib64", b'2', "lib", b"")
                .entry("usr/bin/../", b'5', "", b"")
                .entry("hard", b'1', "usr/lib/libx.so.1", b"")
                .finish(),
        );
        let error = summary.unwrap_err().to_string();
        assert!(error.contains("leaves the package"), "{error}");
        let summary = check(
            Crafted::new()
                .entry("./", b'5', "", b"")
                .entry("usr/lib/", b'5', "", b"")
                .entry("usr/lib/libx.so.1", b'0', "", b"abc")
                .entry("usr/lib/libx.so", b'2', "libx.so.1", b"")
                .entry("usr/lib64", b'2', "lib", b"")
                .entry("up", b'2', "usr/lib/../lib/libx.so", b"")
                .entry("hard", b'1', "usr/lib/libx.so.1", b"")
                .finish(),
        )
        .unwrap();
        assert_eq!(summary.expanded_bytes, 3);
        assert_eq!(summary.largest_file, 3);
        assert_eq!(summary.entries.len(), 6);
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        rejected(
            Crafted::new().entry("/etc/x", b'0', "", b"").finish(),
            "absolute",
        );
        rejected(
            Crafted::new().entry("a/../../x", b'0', "", b"").finish(),
            "leaves",
        );
        rejected(
            Crafted::new().entry("a\nb", b'0', "", b"").finish(),
            "character",
        );
        rejected(
            Crafted::new()
                .entry("a", b'0', "", b"1")
                .entry("./a", b'0', "", b"2")
                .finish(),
            "duplicate",
        );
    }

    #[test]
    fn special_entries_are_rejected() {
        rejected(
            Crafted::new().entry("dev", b'3', "", b"").finish(),
            "device",
        );
        rejected(
            Crafted::new().entry("blk", b'4', "", b"").finish(),
            "device",
        );
        rejected(Crafted::new().entry("fifo", b'6', "", b"").finish(), "FIFO");
        rejected(
            Crafted::new().entry("sparse", b'S', "", b"").finish(),
            "sparse",
        );
        rejected(
            Crafted::new().entry("odd", b'7', "", b"").finish(),
            "unsupported",
        );
    }

    #[test]
    fn escaping_links_are_rejected() {
        rejected(
            Crafted::new().entry("l", b'2', "/etc/passwd", b"").finish(),
            "absolute",
        );
        rejected(
            Crafted::new().entry("a/l", b'2', "../../x", b"").finish(),
            "escapes",
        );
        // Each link looks contained alone; together they climb out.
        rejected(
            Crafted::new()
                .entry("d1/d2/s", b'2', "../..", b"")
                .entry("t", b'2', "d1/d2/s/../x", b"")
                .finish(),
            "escapes",
        );
        rejected(
            Crafted::new().entry("h", b'1', "/etc/passwd", b"").finish(),
            "absolute",
        );
        rejected(
            Crafted::new().entry("h", b'1', "../x", b"").finish(),
            "leaves",
        );
        rejected(
            Crafted::new().entry("h", b'1', "missing", b"").finish(),
            "earlier file",
        );
        rejected(
            Crafted::new()
                .entry("lib", b'2', "real", b"")
                .entry("lib/evil", b'0', "", b"x")
                .finish(),
            "below a link",
        );
    }

    #[test]
    fn expanded_size_entry_count_and_hidden_members_are_bounded() {
        rejected(
            Crafted::new().entry("big", b'0', "", &[1; 5000]).finish(),
            "allowed size",
        );
        let mut many = Crafted::new();
        for index in 0..=PACKAGE.max_entries {
            many = many.entry(&format!("f{index}"), b'0', "", b"");
        }
        rejected(many.finish(), "too many");
        // A member hidden after end-of-archive padding is still inspected.
        let mut hidden = Crafted::new().entry("a", b'0', "", b"1").finish();
        hidden.extend(Crafted::new().entry("/abs", b'0', "", b"").finish());
        rejected(hidden, "absolute");
        // A header that claims more data than the stream holds is truncated.
        rejected(Crafted::new().lying("liar", 4000, b"short").0, "truncated");
        let mut corrupt = Crafted::new().entry("a", b'0', "", b"1").finish();
        corrupt[0] = b'b';
        rejected(corrupt, "checksum");
    }

    #[test]
    fn pax_size_and_sparse_keys_are_honoured() {
        let record = |key: &str, value: &str| {
            let body = format!(" {key}={value}\n");
            let mut length = body.len() + 1;
            if format!("{length}{body}").len() != length {
                length += 1;
            }
            format!("{length}{body}")
        };
        let sparse = record("GNU.sparse.major", "1");
        rejected(
            Crafted::new()
                .entry("pax", b'x', "", sparse.as_bytes())
                .entry("x", b'0', "", b"")
                .finish(),
            "sparse",
        );
        let path = record("path", "/abs/name");
        rejected(
            Crafted::new()
                .entry("pax", b'x', "", path.as_bytes())
                .entry("x", b'0', "", b"")
                .finish(),
            "absolute",
        );
        rejected(Crafted::new().entry("g", b'g', "", b"").finish(), "global");
    }

    #[test]
    fn bounded_extraction_kills_a_writer_past_the_declared_size() {
        let directory = tempfile::tempdir().unwrap();
        let summary = ArchiveSummary {
            largest_file: 1024,
            ..ArchiveSummary::default()
        };
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("head -c 1048576 /dev/zero > big")
            .current_dir(directory.path());
        bounded_extraction(&mut command, &summary);
        assert!(!command.status().unwrap().success());
        assert!(
            std::fs::metadata(directory.path().join("big"))
                .unwrap()
                .len()
                <= 1536
        );
    }
}
