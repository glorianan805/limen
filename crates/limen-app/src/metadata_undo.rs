//! Write-scoped undo/redo for offline ext4 updates. libext2fs first runs on a
//! read-only-base overlay. Seal only changed sectors and their before-images,
//! then replay on the leased, quarantined disk. No whole-filesystem snapshot.
//! The QCOW2 reader below remains solely to resume format-1 update intents
//! produced by earlier apps, including their saved zero-metadata ranges.

use crate::setup_control::SetupControl;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs::File, os::unix::fs::FileExt, path::Path};

pub(crate) const LEGACY_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

// Limits the update's write set, never the filesystem's capacity/inode tables.
pub(crate) const MAX_WRITE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const SECTOR: u64 = 4096;
const SECTOR_SIZE: usize = 4096;
const RECORD: u64 = 8 + SECTOR;
const HEADER: u64 = 16;

/// An unpatched debugfs cannot open this pseudo-device and fails closed.
pub(crate) fn overlay_device(overlay: &Path, disk: &Path) -> Result<std::path::PathBuf> {
    let overlay = overlay.to_str().context("overlay path isn't UTF-8")?;
    let disk = disk.to_str().context("disk path isn't UTF-8")?;
    if [overlay, disk]
        .iter()
        .any(|s| s.contains(':') || s.chars().any(char::is_control))
    {
        bail!("unsupported character in block overlay path");
    }
    Ok(format!("limen-overlay-v1:{overlay}:{disk}").into())
}

pub(crate) fn create_overlay(path: &Path, disk_size: u64) -> Result<()> {
    use std::io::Write;
    let mut file = File::options().write(true).create_new(true).open(path)?;
    file.write_all(b"LMOV0001")?;
    file.write_all(&disk_size.to_le_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn block_plan(file: &File, disk_size: u64) -> Result<BTreeMap<u64, u64>> {
    let header = read::<16>(file, 0)?;
    let length = file.metadata()?.len();
    if &header[..8] != b"LMOV0001"
        || u64::from_le_bytes(header[8..].try_into()?) != disk_size
        || disk_size == 0
        || !disk_size.is_multiple_of(SECTOR)
        || length < HEADER
        || !(length - HEADER).is_multiple_of(RECORD)
        || (length - HEADER) / RECORD > MAX_WRITE_BYTES / SECTOR
    {
        bail!("invalid saved update block journal");
    }
    let mut blocks = BTreeMap::new();
    for slot in 0..(length - HEADER) / RECORD {
        let at = HEADER + slot * RECORD;
        let offset = u64::from_le_bytes(read::<8>(file, at)?);
        if !offset.is_multiple_of(SECTOR)
            || offset > disk_size - SECTOR
            || blocks.insert(offset, at + 8).is_some()
        {
            bail!("invalid or duplicate saved update block");
        }
    }
    Ok(blocks)
}

/// Save exact before-images, including data reused after unlink and allocation.
/// Both files and their directory are synced before the caller publishes intent.
/// No personal-disk writer exists during this preparation.
pub(crate) fn seal_blocks(
    overlay: &Path,
    undo: &Path,
    disk: &Path,
    control: &SetupControl,
) -> Result<u64> {
    use std::io::Write;
    let source = File::open(overlay)?;
    let base = File::open(disk)?;
    let size = base.metadata()?.len();
    let plan = block_plan(&source, size)?;
    crate::storage_capacity::require_available_bytes(
        undo,
        u64::try_from(plan.len())? * (SECTOR + RECORD)
            + crate::storage_capacity::MACHINE_MARGIN_BYTES,
        "update Limen",
    )?;
    create_overlay(undo, size)?;
    let mut before = File::options().append(true).open(undo)?;
    let mut buffer = [0; SECTOR_SIZE];
    let mut written = [0; SECTOR_SIZE];
    let mut compact =
        tempfile::NamedTempFile::new_in(overlay.parent().context("overlay has no parent")?)?;
    compact.write_all(b"LMOV0001")?;
    compact.write_all(&size.to_le_bytes())?;
    for (offset, from) in plan {
        control.check_cancelled()?;
        base.read_exact_at(&mut buffer, offset)?;
        source.read_exact_at(&mut written, from)?;
        // libext2fs flushes some unchanged group descriptors/bitmaps. They
        // aren't part of the final disk write set and need no before-image.
        if buffer == written {
            continue;
        }
        before.write_all(&offset.to_le_bytes())?;
        before.write_all(&buffer)?;
        compact.write_all(&offset.to_le_bytes())?;
        compact.write_all(&written)?;
    }
    before.sync_all()?;
    compact.as_file().sync_all()?;
    compact.persist(overlay).map_err(|error| error.error)?;
    File::open(undo.parent().context("journal has no parent")?)?.sync_all()?;
    File::open(overlay.parent().context("overlay has no parent")?)?.sync_all()?;
    validate_block_pair(undo, overlay, size)
}

pub(crate) fn validate_block_pair(undo: &Path, after: &Path, size: u64) -> Result<u64> {
    let before = block_plan(&File::open(undo)?, size)?;
    let after = block_plan(&File::open(after)?, size)?;
    if before.keys().ne(after.keys()) {
        bail!("before/after update block sets differ");
    }
    Ok(u64::try_from(before.len())? * SECTOR)
}

/// Replaying either side is repeatable, including a crash partway through undo.
/// The caller verifies the complete file hash and pair BEFORE opening a writer.
pub(crate) fn replay_blocks(path: &Path, disk: &Path, control: &SetupControl) -> Result<()> {
    let source = File::open(path)?;
    let size = std::fs::metadata(disk)?.len();
    let plan = block_plan(&source, size)?;
    let target = File::options().write(true).open(disk)?;
    let mut buffer = [0; SECTOR_SIZE];
    #[cfg(test)]
    let stride = if control.injects_interruptions() && plan.len() <= 16 {
        1
    } else {
        256
    };
    #[cfg(not(test))]
    let stride = 256;
    for (index, (offset, from)) in plan.into_iter().enumerate() {
        control.check_cancelled()?;
        source.read_exact_at(&mut buffer, from)?;
        target.write_all_at(&buffer, offset)?;
        // Exercise partial disk application without making one checkpoint per
        // block a fixture-size-dependent number of whole update scenarios.
        if index.is_multiple_of(stride) {
            control.checkpoint("update block group written")?;
        }
    }
    target.sync_all()?;
    control.checkpoint("update block journal synced")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ZeroRange {
    offset: u64,
    length: u64,
}

fn read<const N: usize>(file: &File, offset: u64) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes)
}
struct MetadataImage {
    block: u64,
    virtual_size: u64,
    represented: BTreeMap<u64, u64>,
}

fn image_plan(file: &File, disk_size: u64) -> Result<MetadataImage> {
    let header = read::<72>(file, 0)?;
    let be32 = |at| u32::from_be_bytes(header[at..at + 4].try_into().expect("fixed field"));
    let be64 = |at| u64::from_be_bytes(header[at..at + 8].try_into().expect("fixed field"));
    let bits = be32(20);
    if &header[..4] != b"QFI\xfb"
        || be32(4) != 2
        || be64(8) != 0
        || be32(16) != 0
        || !(10..=16).contains(&bits)
        || be64(24) == 0
        || be64(24) > disk_size
        || be32(32) != 0
        || be32(60) != 0
        || be64(64) != 0
    {
        bail!("unsupported saved filesystem metadata image");
    }
    let length = file.metadata()?.len();
    if length > LEGACY_LIMIT {
        bail!("metadata image exceeds its limit");
    }
    let block = 1_u64 << bits;
    let virtual_size = be64(24);
    let l1_count = u64::from(be32(36));
    let l1_offset = be64(40);
    let covered = block
        .checked_mul(block / 8)
        .context("metadata geometry overflow")?;
    if l1_count != virtual_size.div_ceil(covered) || l1_count > 1024 * 1024 {
        bail!("invalid metadata L1 size");
    }
    let checked_offset = |entry: u64, size: u64| -> Result<u64> {
        // e2image emits uncompressed clusters; reject every other flag/format.
        let offset = entry & !(1_u64 << 63);
        if offset == 0
            || !offset.is_multiple_of(block)
            || offset.checked_add(size).is_none_or(|end| end > length)
        {
            bail!("invalid saved metadata cluster");
        }
        Ok(offset)
    };
    checked_offset(l1_offset, l1_count * 8)?;
    let mut represented = BTreeMap::new();
    let mut total_tables = 0_u64;
    for l1 in 0..l1_count {
        let entry = u64::from_be_bytes(read::<8>(file, l1_offset + l1 * 8)?);
        if entry == 0 {
            continue;
        }
        total_tables += block;
        if total_tables > LEGACY_LIMIT {
            bail!("metadata tables exceed their size limit");
        }
        let l2 = checked_offset(entry, block)?;
        let mut table = vec![0; usize::try_from(block)?];
        file.read_exact_at(&mut table, l2)?;
        for (index, bytes) in table.as_chunks::<8>().0.iter().enumerate() {
            let entry = u64::from_be_bytes(*bytes);
            if entry == 0 {
                continue;
            }
            let source = checked_offset(entry, block)?;
            let destination = l1 * covered + u64::try_from(index)? * block;
            if destination
                .checked_add(block)
                .is_none_or(|end| end > virtual_size)
            {
                bail!("metadata writes beyond disk");
            }
            represented.insert(destination, source);
            if u64::try_from(represented.len())? * block > LEGACY_LIMIT {
                bail!("metadata restore exceeds its limit");
            }
        }
    }
    if !represented.contains_key(&(1024 / block * block)) {
        bail!("saved metadata lacks superblock cluster");
    }
    Ok(MetadataImage {
        block,
        virtual_size,
        represented,
    })
}

pub(crate) fn validate(image: &Path, disk_size: u64) -> Result<()> {
    image_plan(&File::open(image)?, disk_size)?;
    Ok(())
}

/// The caller holds an active exclusive disk lease and has checked image hash.
/// Every write is repeatable after a second interruption, including restoration.
pub(crate) fn restore(
    image: &Path,
    disk: &Path,
    zeros: &[ZeroRange],
    control: &SetupControl,
) -> Result<()> {
    let source = File::open(image)?;
    let target = File::options().read(true).write(true).open(disk)?;
    let size = target.metadata()?.len();
    let plan = image_plan(&source, size)?;
    let mut total = 0_u64;
    for range in zeros {
        total = total
            .checked_add(range.length)
            .context("metadata range overflow")?;
        if range.offset % plan.block != 0
            || range.length % plan.block != 0
            || total > LEGACY_LIMIT
            || range
                .offset
                .checked_add(range.length)
                .is_none_or(|end| end > plan.virtual_size)
        {
            bail!("invalid zero metadata range");
        }
    }
    let mut buffer = vec![0; usize::try_from(plan.block)?];
    let mut existing = buffer.clone();
    for range in zeros {
        for at in (range.offset..range.offset + range.length).step_by(usize::try_from(plan.block)?)
        {
            if plan.represented.contains_key(&at) {
                continue;
            }
            control.check_cancelled()?;
            target.read_exact_at(&mut existing, at)?;
            if existing != buffer {
                target.write_all_at(&buffer, at)?;
            }
            #[cfg(test)]
            if control.injects_interruptions() {
                control.checkpoint("zero metadata block restored")?;
            }
        }
    }
    for (at, from) in plan.represented {
        control.check_cancelled()?;
        source.read_exact_at(&mut buffer, from)?;
        target.read_exact_at(&mut existing, at)?;
        if existing != buffer {
            target.write_all_at(&buffer, at)?;
        }
        #[cfg(test)]
        if control.injects_interruptions() {
            control.checkpoint("saved metadata block restored")?;
        }
    }
    target.sync_all()?;
    control.checkpoint("filesystem metadata restored")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn block_journal_recovers_after_each_data_write_and_each_undo_write() {
        use std::io::Write;
        for fail_at in 0..=3 {
            let root = tempfile::tempdir().unwrap();
            let disk = root.path().join("disk");
            let writes = root.path().join("writes");
            let undo = root.path().join("before");
            let original = vec![0x73; 4 * SECTOR_SIZE];
            fs::write(&disk, &original).unwrap();
            create_overlay(&writes, original.len() as u64).unwrap();
            let mut file = File::options().append(true).open(&writes).unwrap();
            for block in [0, 2, 3] {
                file.write_all(&(block * SECTOR).to_le_bytes()).unwrap();
                file.write_all(&[0x41; SECTOR_SIZE]).unwrap();
            }
            file.write_all(&SECTOR.to_le_bytes()).unwrap();
            file.write_all(&[0x73; SECTOR_SIZE]).unwrap();
            assert_eq!(
                seal_blocks(&writes, &undo, &disk, &SetupControl::default()).unwrap(),
                3 * SECTOR
            );
            assert_eq!(fs::metadata(&writes).unwrap().len(), HEADER + 3 * RECORD);
            assert_eq!(fs::read(&disk).unwrap(), original);
            assert!(
                replay_blocks(&writes, &disk, &SetupControl::fail_at_checkpoint(fail_at)).is_err()
            );
            assert!(
                replay_blocks(&undo, &disk, &SetupControl::fail_at_checkpoint(fail_at)).is_err()
            );
            replay_blocks(&undo, &disk, &SetupControl::default()).unwrap();
            assert_eq!(fs::read(&disk).unwrap(), original);
            replay_blocks(&writes, &disk, &SetupControl::default()).unwrap();
            let after = fs::read(&disk).unwrap();
            assert_eq!(&after[SECTOR_SIZE..2 * SECTOR_SIZE], &[0x73; SECTOR_SIZE]);
            assert_eq!(&after[..SECTOR_SIZE], &[0x41; SECTOR_SIZE]);
        }
    }

    #[test]
    fn malformed_block_journals_and_mismatched_pairs_never_open_a_disk_writer() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk");
        let writes = root.path().join("writes");
        let undo = root.path().join("before");
        let original = vec![0x73; 4 * SECTOR_SIZE];
        fs::write(&disk, &original).unwrap();
        for offset in [1, original.len() as u64, u64::MAX] {
            let _ = fs::remove_file(&writes);
            create_overlay(&writes, original.len() as u64).unwrap();
            let mut file = File::options().append(true).open(&writes).unwrap();
            file.write_all(&offset.to_le_bytes()).unwrap();
            file.write_all(&[0; SECTOR_SIZE]).unwrap();
            assert!(replay_blocks(&writes, &disk, &SetupControl::default()).is_err());
            assert_eq!(fs::read(&disk).unwrap(), original);
        }
        fs::remove_file(&writes).unwrap();
        create_overlay(&writes, original.len() as u64).unwrap();
        seal_blocks(&writes, &undo, &disk, &SetupControl::default()).unwrap();
        let mut file = File::options().append(true).open(&writes).unwrap();
        file.write_all(&0_u64.to_le_bytes()).unwrap();
        file.write_all(&[0; SECTOR_SIZE]).unwrap();
        assert!(validate_block_pair(&undo, &writes, original.len() as u64).is_err());
        file.write_all(&0_u64.to_le_bytes()).unwrap();
        file.write_all(&[0; SECTOR_SIZE]).unwrap();
        assert!(replay_blocks(&writes, &disk, &SetupControl::default()).is_err());
        file.set_len(HEADER + RECORD - 1).unwrap();
        assert!(replay_blocks(&writes, &disk, &SetupControl::default()).is_err());
        assert_eq!(fs::read(&disk).unwrap(), original);
    }

    fn image() -> Vec<u8> {
        let mut data = vec![0; 5 * 4096];
        data[..4].copy_from_slice(b"QFI\xfb");
        data[4..8].copy_from_slice(&2_u32.to_be_bytes());
        data[20..24].copy_from_slice(&12_u32.to_be_bytes());
        data[24..32].copy_from_slice(&(4 * 4096_u64).to_be_bytes());
        data[36..40].copy_from_slice(&1_u32.to_be_bytes());
        data[40..48].copy_from_slice(&4096_u64.to_be_bytes());
        data[4096..4104].copy_from_slice(&((1_u64 << 63) | 8192).to_be_bytes());
        data[8192..8200].copy_from_slice(&((1_u64 << 63) | 0x3000).to_be_bytes());
        data[8208..8216].copy_from_slice(&((1_u64 << 63) | 16384).to_be_bytes());
        data[12288..16384].fill(0x41);
        data[16384..].fill(0x42);
        data
    }

    #[test]
    fn metadata_restore_resumes_after_every_block_without_touching_game_data() {
        for fail_at in 0..=3 {
            let work = tempfile::tempdir().unwrap();
            let snapshot = work.path().join("metadata");
            let disk = work.path().join("disk");
            fs::write(&snapshot, image()).unwrap();
            fs::write(&disk, vec![0x7f; 4 * 4096]).unwrap();
            let zeros = [ZeroRange {
                offset: 4096,
                length: 4096,
            }];
            let error = restore(
                &snapshot,
                &disk,
                &zeros,
                &SetupControl::fail_at_checkpoint(fail_at),
            )
            .unwrap_err();
            assert!(error.to_string().contains("injected interruption"));
            restore(&snapshot, &disk, &zeros, &SetupControl::default()).unwrap();
            let after = fs::read(&disk).unwrap();
            assert_eq!(after.len(), 4 * 4096);
            assert_eq!(&after[..4096], vec![0x41; 4096]);
            assert_eq!(&after[4096..8192], vec![0; 4096]);
            assert_eq!(&after[8192..12288], vec![0x42; 4096]);
            assert_eq!(&after[12288..], vec![0x7f; 4096]);
        }
    }

    #[test]
    fn malformed_or_unsupported_metadata_never_starts_restoration() {
        let work = tempfile::tempdir().unwrap();
        let snapshot = work.path().join("metadata");
        let disk = work.path().join("disk");
        let original = vec![0x7f; 4 * 4096];
        fs::write(&disk, &original).unwrap();
        for (offset, value) in [(7, 3), (15, 1), (23, 63), (35, 1), (63, 1), (8192, 0x40)] {
            let mut data = image();
            data[offset] = value;
            fs::write(&snapshot, &data).unwrap();
            assert!(restore(&snapshot, &disk, &[], &SetupControl::default()).is_err());
            assert_eq!(fs::read(&disk).unwrap(), original);
        }
        fs::write(&snapshot, &image()[..8192]).unwrap();
        assert!(restore(&snapshot, &disk, &[], &SetupControl::default()).is_err());
        assert_eq!(fs::read(disk).unwrap(), original);
    }

    #[test]
    fn filesystem_metadata_can_restore_inside_a_larger_grown_backing_file() {
        let work = tempfile::tempdir().unwrap();
        let snapshot = work.path().join("metadata");
        let disk = work.path().join("disk");
        fs::write(&snapshot, image()).unwrap();
        fs::write(&disk, vec![0x7f; 5 * 4096]).unwrap();
        restore(&snapshot, &disk, &[], &SetupControl::default()).unwrap();
        let after = fs::read(disk).unwrap();
        assert_eq!(after.len(), 5 * 4096);
        assert_eq!(&after[4 * 4096..], vec![0x7f; 4096]);
    }
}
