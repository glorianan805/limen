//! Where each runtime file's bytes sit inside a seed image.
//!
//! An in-place update used to unpack the whole seed (about 5 GB on the Mac)
//! only to compare it with the installed runtime and copy out the few files
//! that changed; an 8 GB Mac with 5.7 GB free could not take a 1 MB update
//! (2026-11-16). The index is made when the runtime is built and ships in the
//! signed app bundle beside the runtime requirement it belongs to. With it an
//! update knows the new runtime's files without the image, and copies only the
//! changed ones straight out of the compressed seed in one pass.
//!
//! Nothing here is trusted for content: the index names the seed archive it
//! describes by hash, every extent is bounded against the image, and each
//! extracted file must hash to the value the index records before it is used.

use crate::setup_control::SetupControl;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub(crate) const FORMAT_VERSION: u32 = 1;
/// Decompressed size bound: about 150 bytes for each of at most 524,288 entries.
const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 524_288;
const TAR_BLOCK: usize = 512;
const SEED_MEMBER: &str = "runtime-root.ext4";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeedIndex {
    pub format_version: u32,
    /// SHA-256 of the `.tar.zst` seed archive this index describes.
    pub seed_archive_sha256: String,
    pub image_bytes: u64,
    pub block_bytes: u64,
    pub entries: Vec<IndexEntry>,
}

/// One path under the update's owned roots. Short keys keep 100,000 entries small.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexEntry {
    #[serde(rename = "p")]
    pub path: String,
    #[serde(rename = "u")]
    pub uid: u32,
    #[serde(rename = "g")]
    pub gid: u32,
    /// `d` directory, `l` symlink (with `t`), `f` file (with `m`, `s`, `h`, `x`).
    #[serde(rename = "k")]
    pub kind: String,
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(rename = "m", default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(rename = "s", default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(rename = "h", default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// `[file block, image block, blocks]` runs in file order; gaps are holes.
    #[serde(rename = "x", default, skip_serializing_if = "Vec::is_empty")]
    pub extents: Vec<[u64; 3]>,
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Check that a file's extents are ordered, inside the image and inside the file.
///
/// # Errors
/// Rejects an empty, overlapping or out-of-order run, one outside the image,
/// and one that starts at or past the end of the file.
pub(crate) fn validate_extents(
    extents: &[[u64; 3]],
    block: u64,
    size: u64,
    image_bytes: u64,
) -> Result<()> {
    let mut next = 0_u64;
    for [logical, physical, blocks] in extents.iter().copied() {
        let end = logical.checked_add(blocks).context("extent overflow")?;
        let physical_end = physical
            .checked_add(blocks)
            .and_then(|n| n.checked_mul(block))
            .context("extent overflow")?;
        let start_byte = logical.checked_mul(block).context("extent overflow")?;
        if blocks == 0 || logical < next || physical_end > image_bytes || start_byte >= size {
            bail!("runtime file extent is invalid");
        }
        next = end;
    }
    Ok(())
}

impl SeedIndex {
    /// Validate a parsed index against the seed archive it must describe.
    ///
    /// # Errors
    /// Rejects another format or seed, an impossible geometry, duplicate or
    /// unsorted paths, a malformed entry and any extent outside its file or
    /// the image.
    pub(crate) fn validate(&self, seed_archive_sha256: &str) -> Result<()> {
        if self.format_version != FORMAT_VERSION {
            bail!("unsupported runtime seed index format");
        }
        if self.seed_archive_sha256 != seed_archive_sha256 {
            bail!("runtime seed index describes another seed");
        }
        if !self.block_bytes.is_power_of_two()
            || !(1024..=65536).contains(&self.block_bytes)
            || self.image_bytes == 0
            || !self.image_bytes.is_multiple_of(self.block_bytes)
            || self.entries.is_empty()
            || self.entries.len() > MAX_ENTRIES
        {
            bail!("runtime seed index geometry is invalid");
        }
        let mut previous: Option<&str> = None;
        for entry in &self.entries {
            if previous.is_some_and(|last| last >= entry.path.as_str())
                || !entry.path.starts_with('/')
                || entry.path.len() > 4096
            {
                bail!("runtime seed index paths are invalid");
            }
            previous = Some(&entry.path);
            let file = entry.mode.is_some() || entry.size.is_some() || entry.sha256.is_some();
            let valid = match entry.kind.as_str() {
                "d" => entry.target.is_none() && !file && entry.extents.is_empty(),
                "l" => entry.target.is_some() && !file && entry.extents.is_empty(),
                "f" => {
                    entry.target.is_none()
                        && entry.mode.is_some()
                        && entry.sha256.as_deref().is_some_and(is_sha256)
                        && entry.size.is_some()
                }
                _ => false,
            };
            if !valid {
                bail!("runtime seed index entry is invalid: {}", entry.path);
            }
            if let Some(size) = entry.size {
                validate_extents(&entry.extents, self.block_bytes, size, self.image_bytes)
                    .with_context(|| format!("runtime seed index entry {}", entry.path))?;
            }
        }
        Ok(())
    }
}

/// Read and validate a zstd-compressed index for the seed with this hash.
///
/// # Errors
/// Fails if the file cannot be decompressed within its bounds, isn't the
/// expected JSON, or doesn't validate against `seed_archive_sha256`.
pub(crate) fn load(path: &Path, seed_archive_sha256: &str) -> Result<SeedIndex> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        bail!("runtime seed index isn't a regular file");
    }
    let mut command = crate::archive_tool::tool_command("zstd")?;
    command.arg("-qdc").arg("--").arg(path);
    let bytes = limen_host_tools::debugfs::run_bounded(
        &mut command,
        MAX_INDEX_BYTES,
        Duration::from_secs(120),
    )
    .context("could not read the runtime seed index")?;
    let index: SeedIndex =
        serde_json::from_slice(&bytes).context("runtime seed index is invalid JSON")?;
    index.validate(seed_archive_sha256)?;
    Ok(index)
}

/// Write `index` as compact JSON compressed with zstd, replacing `output`.
///
/// # Errors
/// Fails if the temporary file cannot be written or compressed.
pub(crate) fn store(index: &SeedIndex, output: &Path) -> Result<()> {
    let directory = output.parent().context("seed index has no directory")?;
    let plain = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(std::io::BufWriter::new(plain.as_file()), index)?;
    plain.as_file().sync_all()?;
    let packed = tempfile::NamedTempFile::new_in(directory)?;
    // One thread and a fixed level: the same index always gives the same bytes.
    let status = crate::archive_tool::tool_command("zstd")?
        .args(["-q", "-19", "--single-thread", "-f", "-o"])
        .arg(packed.path())
        .arg("--")
        .arg(plain.path())
        .status()?;
    if !status.success() {
        bail!("could not compress the runtime seed index");
    }
    File::open(packed.path())?.sync_all()?;
    packed.persist(output)?;
    Ok(())
}

/// SHA-256 of a file read through its extents from an open image.
///
/// # Errors
/// Fails on invalid extents or a short read.
pub(crate) fn hash_through_extents(
    image: &File,
    block: u64,
    size: u64,
    extents: &[[u64; 3]],
    image_bytes: u64,
) -> Result<String> {
    validate_extents(extents, block, size, image_bytes)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let zeros = vec![0_u8; 64 * 1024];
    let mut position = 0_u64;
    let pad = |hash: &mut Sha256, mut count: u64| {
        while count > 0 {
            let step = count.min(zeros.len() as u64);
            hash.update(&zeros[..usize::try_from(step).unwrap_or(zeros.len())]);
            count -= step;
        }
    };
    for [logical, physical, blocks] in extents.iter().copied() {
        let start = logical * block;
        pad(&mut hash, start - position);
        let length = (blocks * block).min(size - start);
        let mut done = 0_u64;
        while done < length {
            let step = usize::try_from((length - done).min(buffer.len() as u64))?;
            image.read_exact_at(&mut buffer[..step], physical * block + done)?;
            hash.update(&buffer[..step]);
            done += step as u64;
        }
        position = start + length;
    }
    pad(&mut hash, size - position);
    Ok(format!("{:x}", hash.finalize()))
}

/// The member name and size from one tar header block.
fn tar_member(header: &[u8]) -> Result<(String, u64)> {
    let name = header[..100].split(|b| *b == 0).next().unwrap_or_default();
    let field = &header[124..136];
    let size = if field[0] & 0x80 != 0 {
        // GNU base-256: big-endian after the marker bit; sizes over 8 GiB.
        let mut value = u64::from(field[0] & 0x7f);
        for byte in &field[1..] {
            value = value
                .checked_mul(256)
                .and_then(|n| n.checked_add(u64::from(*byte)))
                .context("seed archive member size overflow")?;
        }
        value
    } else {
        let text = std::str::from_utf8(field)
            .context("seed archive member size is invalid")?
            .trim_matches(|c: char| c == '\0' || c == ' ');
        u64::from_str_radix(text, 8).context("seed archive member size is invalid")?
    };
    Ok((String::from_utf8_lossy(name).into_owned(), size))
}

struct Segment {
    start: u64,
    length: u64,
    file: usize,
    offset: u64,
}

/// Copy the given files out of the compressed seed without unpacking it.
///
/// The seed is decompressed once as a stream. Bytes that belong to a wanted
/// file's extents are written to that file at their place; everything else is
/// read and dropped, and the stream is closed after the last wanted byte.
/// Each destination is created private and sized first, so a hole stays a
/// hole. The caller must verify every file's hash afterwards.
///
/// # Errors
/// Fails on cancellation, a seed whose first member isn't the image the
/// index describes, a short stream, or a write error.
pub(crate) fn extract(
    archive: &Path,
    index: &SeedIndex,
    wanted: &[(PathBuf, &IndexEntry)],
    control: &SetupControl,
) -> Result<()> {
    let block = index.block_bytes;
    let mut segments = Vec::new();
    for (number, (destination, entry)) in wanted.iter().enumerate() {
        let size = entry.size.context("seed index entry isn't a file")?;
        validate_extents(&entry.extents, block, size, index.image_bytes)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(destination)?
            .set_len(size)?;
        for [logical, physical, blocks] in entry.extents.iter().copied() {
            let offset = logical * block;
            segments.push(Segment {
                start: physical * block,
                length: (blocks * block).min(size - offset),
                file: number,
                offset,
            });
        }
    }
    if segments.is_empty() {
        return Ok(());
    }
    segments.sort_by_key(|segment| (segment.start, segment.length));
    let last_byte = segments
        .iter()
        .map(|segment| segment.start + segment.length)
        .max()
        .unwrap_or(0);
    let mut child = crate::archive_tool::tool_command("zstd")?
        .args(["-qdcf", "--"])
        .arg(archive)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start the seed reader")?;
    let result = (|| -> Result<()> {
        let mut stream = child.stdout.take().context("seed reader has no output")?;
        let mut header = [0_u8; TAR_BLOCK];
        stream
            .read_exact(&mut header)
            .context("seed archive is truncated")?;
        let (name, size) = tar_member(&header)?;
        if name != SEED_MEMBER || size != index.image_bytes {
            bail!("seed archive doesn't start with the indexed image");
        }
        let mut buffer = vec![0_u8; 4 * 1024 * 1024];
        let mut position = 0_u64;
        let mut next = 0_usize;
        let mut active: Vec<usize> = Vec::new();
        // Extraction follows image order, so few files are open at once;
        // drop all handles if fragmentation ever makes that untrue.
        let mut open: std::collections::HashMap<usize, File> = std::collections::HashMap::new();
        while position < last_byte {
            control.check_cancelled()?;
            let want = usize::try_from((last_byte - position).min(buffer.len() as u64))?;
            let count = stream.read(&mut buffer[..want])?;
            if count == 0 {
                bail!("seed archive ended before the indexed files");
            }
            let end = position + count as u64;
            while next < segments.len() && segments[next].start < end {
                active.push(next);
                next += 1;
            }
            let mut index_in_active = 0;
            while index_in_active < active.len() {
                let segment = &segments[active[index_in_active]];
                let from = segment.start.max(position);
                let to = (segment.start + segment.length).min(end);
                if from < to {
                    if open.len() >= 128 && !open.contains_key(&segment.file) {
                        open.clear();
                    }
                    let file = match open.entry(segment.file) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
                            OpenOptions::new()
                                .write(true)
                                .open(&wanted[segment.file].0)?,
                        ),
                    };
                    file.write_all_at(
                        &buffer[usize::try_from(from - position)?..usize::try_from(to - position)?],
                        segment.offset + (from - segment.start),
                    )?;
                }
                if segment.start + segment.length <= end {
                    active.swap_remove(index_in_active);
                } else {
                    index_in_active += 1;
                }
            }
            position = end;
        }
        Ok(())
    })();
    // The reader is stopped early on purpose; its exit status says nothing.
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, extents: Vec<[u64; 3]>, content: &[u8]) -> IndexEntry {
        IndexEntry {
            path: path.into(),
            uid: 0,
            gid: 0,
            kind: "f".into(),
            target: None,
            mode: Some(0o644),
            size: Some(size),
            sha256: Some(format!("{:x}", Sha256::digest(content))),
            extents,
        }
    }

    fn index(entries: Vec<IndexEntry>) -> SeedIndex {
        SeedIndex {
            format_version: FORMAT_VERSION,
            seed_archive_sha256: "a".repeat(64),
            image_bytes: 64 * 4096,
            block_bytes: 4096,
            entries,
        }
    }

    /// A 64-block image with recognisable bytes, wrapped as the seed archive.
    fn seed(directory: &Path, base256: bool) -> (PathBuf, Vec<u8>) {
        let image: Vec<u8> = (0..64 * 4096_u32)
            .map(|n| u8::try_from(n % 251).unwrap() ^ u8::try_from((n / 4096) % 256).unwrap())
            .collect();
        let mut header = [0_u8; TAR_BLOCK];
        header[..SEED_MEMBER.len()].copy_from_slice(SEED_MEMBER.as_bytes());
        if base256 {
            header[124] = 0x80;
            header[128..136].copy_from_slice(&(image.len() as u64).to_be_bytes());
        } else {
            header[124..135].copy_from_slice(format!("{:011o}", image.len()).as_bytes());
        }
        let tar = directory.join("seed.tar");
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(&image);
        bytes.extend_from_slice(&[0_u8; 2 * TAR_BLOCK]);
        fs::write(&tar, bytes).unwrap();
        let archive = directory.join("seed.tar.zst");
        assert!(
            crate::archive_tool::tool_command("zstd")
                .unwrap()
                .args(["-q", "-f", "-o"])
                .arg(&archive)
                .arg(&tar)
                .status()
                .unwrap()
                .success()
        );
        (archive, image)
    }

    #[test]
    fn changed_files_come_out_of_the_compressed_seed_with_their_holes() {
        for base256 in [false, true] {
            let work = tempfile::tempdir().unwrap();
            let (archive, image) = seed(work.path(), base256);
            // Fragmented, with a hole at file block 1, ending mid-block.
            let mut sparse = image[40 * 4096..41 * 4096].to_vec();
            sparse.extend_from_slice(&[0_u8; 4096]);
            sparse.extend_from_slice(&image[7 * 4096..7 * 4096 + 100]);
            let whole = image[20 * 4096..23 * 4096].to_vec();
            let entries = vec![
                file("/opt/limen/a", 0, vec![], b""),
                file(
                    "/opt/limen/b",
                    2 * 4096 + 100,
                    vec![[0, 40, 1], [2, 7, 1]],
                    &sparse,
                ),
                file("/opt/limen/c", 3 * 4096, vec![[0, 20, 3]], &whole),
                // A second name for the same blocks, as a hard link has.
                file("/opt/limen/d", 3 * 4096, vec![[0, 20, 3]], &whole),
            ];
            let index = index(entries);
            index.validate(&"a".repeat(64)).unwrap();
            let wanted: Vec<_> = index
                .entries
                .iter()
                .enumerate()
                .map(|(number, entry)| (work.path().join(format!("out-{number}")), entry))
                .collect();
            extract(&archive, &index, &wanted, &SetupControl::default()).unwrap();
            for (path, entry) in &wanted {
                let bytes = fs::read(path).unwrap();
                assert_eq!(bytes.len() as u64, entry.size.unwrap(), "{}", entry.path);
                assert_eq!(
                    format!("{:x}", Sha256::digest(&bytes)),
                    entry.sha256.clone().unwrap(),
                    "{}",
                    entry.path
                );
            }
            // The same bytes read through the extents from the unpacked image.
            let unpacked = work.path().join("image");
            fs::write(&unpacked, &image).unwrap();
            let handle = File::open(&unpacked).unwrap();
            for entry in &index.entries {
                assert_eq!(
                    hash_through_extents(
                        &handle,
                        4096,
                        entry.size.unwrap(),
                        &entry.extents,
                        index.image_bytes
                    )
                    .unwrap(),
                    entry.sha256.clone().unwrap()
                );
            }
        }
    }

    #[test]
    fn an_index_for_another_seed_or_with_unsafe_extents_is_refused() {
        let good = index(vec![file("/opt/limen/a", 4096, vec![[0, 3, 1]], b"")]);
        good.validate(&"a".repeat(64)).unwrap();
        assert!(good.validate(&"b".repeat(64)).is_err());
        for extents in [
            vec![[0, 64, 1]],           // past the image
            vec![[1, 3, 1]],            // starts at the end of a one-block file
            vec![[0, 3, 0]],            // empty
            vec![[0, 3, 2], [1, 9, 1]], // overlapping
            vec![[0, u64::MAX, 2]],     // overflow
        ] {
            let bad = index(vec![file("/opt/limen/a", 4096, extents.clone(), b"")]);
            assert!(bad.validate(&"a".repeat(64)).is_err(), "{extents:?}");
        }
        let mut unsorted = index(vec![
            file("/opt/limen/b", 0, vec![], b""),
            file("/opt/limen/a", 0, vec![], b""),
        ]);
        assert!(unsorted.validate(&"a".repeat(64)).is_err());
        unsorted.entries.swap(0, 1);
        unsorted.validate(&"a".repeat(64)).unwrap();
        let mut directory = index(vec![file("/opt/limen/a", 0, vec![], b"")]);
        directory.entries[0].kind = "d".into();
        assert!(directory.validate(&"a".repeat(64)).is_err());
    }

    #[test]
    fn a_seed_that_is_not_the_indexed_image_is_refused_before_any_write() {
        let work = tempfile::tempdir().unwrap();
        let (archive, image) = seed(work.path(), false);
        let mut other = index(vec![file(
            "/opt/limen/a",
            4096,
            vec![[0, 3, 1]],
            &image[3 * 4096..4 * 4096],
        )]);
        other.image_bytes = 128 * 4096;
        let wanted = vec![(work.path().join("out"), &other.entries[0])];
        assert!(extract(&archive, &other, &wanted, &SetupControl::default()).is_err());
        assert_eq!(fs::metadata(work.path().join("out")).unwrap().len(), 4096);
        assert!(
            fs::read(work.path().join("out"))
                .unwrap()
                .iter()
                .all(|byte| *byte == 0)
        );
    }

    #[test]
    fn the_stored_index_round_trips() {
        let work = tempfile::tempdir().unwrap();
        let original = index(vec![
            IndexEntry {
                path: "/opt".into(),
                uid: 0,
                gid: 0,
                kind: "d".into(),
                target: None,
                mode: None,
                size: None,
                sha256: None,
                extents: vec![],
            },
            file("/opt/limen", 5000, vec![[0, 9, 2]], b"x"),
        ]);
        let path = work.path().join("index.json.zst");
        store(&original, &path).unwrap();
        assert_eq!(load(&path, &"a".repeat(64)).unwrap(), original);
        assert!(load(&path, &"c".repeat(64)).is_err());
    }
}
