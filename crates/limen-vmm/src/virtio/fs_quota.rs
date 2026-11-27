//! Accounting for Limen's internal writable shares. User-selected shares keep
//! their existing policy. This ledger owns live inode charges, including files
//! unlinked while open; hard links do not duplicate the byte charge.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{Attr, EIO, ENOSPC, errno, host_statvfs};

pub(super) type FileId = (u64, u64);

pub(super) fn file_id(metadata: &Attr) -> FileId {
    metadata.id()
}

fn data_bytes(metadata: &Attr) -> u64 {
    if metadata.is_file() || metadata.is_symlink() {
        metadata.len()
    } else {
        0
    }
}

pub(super) type Limits = limen_core::SharedFolderStorageLimits;

#[derive(Default)]
struct Inode {
    bytes: u64,
    paths: usize,
    handles: usize,
}

pub(super) struct Quota {
    pub root: PathBuf,
    pub limits: Limits,
    pub bytes: u64,
    paths: HashMap<PathBuf, FileId>,
    inodes: HashMap<FileId, Inode>,
    space: Option<(Instant, u64)>,
    // An oversized or unreadable initial inventory never permits unchecked
    // growth. Reads and cleanup remain possible; a later rescan can recover.
    incomplete: bool,
    last_inventory: Instant,
}

impl Quota {
    pub fn new(root: PathBuf, limits: Limits) -> Self {
        let mut quota = Self {
            root,
            limits,
            bytes: 0,
            paths: HashMap::new(),
            inodes: HashMap::new(),
            space: None,
            incomplete: false,
            last_inventory: Instant::now(),
        };
        quota.scan();
        quota
    }

    fn scan(&mut self) {
        // Keep unlinked-open charges and their handle counts across a rescan.
        self.space = None;
        self.paths.clear();
        for inode in self.inodes.values_mut() {
            inode.paths = 0;
        }
        self.inodes.retain(|_, inode| inode.handles != 0);
        self.bytes = self
            .inodes
            .values()
            .fold(0_u64, |total, inode| total.saturating_add(inode.bytes));
        self.incomplete = false;
        self.last_inventory = Instant::now();
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            let Ok(entries) = fs::read_dir(self.root.join(&relative)) else {
                self.incomplete = true;
                break;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    self.incomplete = true;
                    break;
                };
                let path = relative.join(entry.file_name());
                let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                    self.incomplete = true;
                    break;
                };
                self.observe_path(&path, &Attr::from_metadata(&metadata));
                // One extra entry proves exhaustion without allowing an
                // unbounded host-memory inventory of a preexisting huge tree.
                if self.paths.len() > self.limits.entries {
                    self.incomplete = true;
                    break;
                }
                if metadata.is_dir() {
                    pending.push(path);
                }
            }
            if self.incomplete {
                break;
            }
        }
    }

    pub fn observe_path(&mut self, path: &Path, metadata: &Attr) {
        if path.as_os_str().is_empty() {
            return;
        }
        let id = file_id(metadata);
        if self.paths.get(path) != Some(&id) {
            self.remove_path(path);
            if self.paths.len() >= self.limits.entries.saturating_add(1) {
                // Reads of a preexisting oversized tree must not grow the ledger
                // without bound. Growth stays denied until a complete rescan.
                self.incomplete = true;
                return;
            }
            self.paths.insert(path.to_owned(), id);
            self.inodes.entry(id).or_default().paths += 1;
        }
        self.observe(metadata);
    }

    pub fn observe(&mut self, metadata: &Attr) {
        let bytes = data_bytes(metadata);
        let Some(inode) = self.inodes.get_mut(&file_id(metadata)) else {
            return;
        };
        let before = inode.bytes;
        inode.bytes = bytes;
        self.bytes = self.bytes.saturating_sub(before).saturating_add(bytes);
        self.consume_space(bytes.saturating_sub(before));
    }

    pub fn opened(&mut self, metadata: &Attr) -> FileId {
        let id = file_id(metadata);
        self.inodes.entry(id).or_default().handles += 1;
        self.observe(metadata);
        id
    }

    pub fn closed(&mut self, id: FileId) {
        if let Some(inode) = self.inodes.get_mut(&id) {
            inode.handles = inode.handles.saturating_sub(1);
        }
        self.remove_unused(id);
    }

    fn remove_unused(&mut self, id: FileId) {
        if self
            .inodes
            .get(&id)
            .is_some_and(|inode| inode.paths == 0 && inode.handles == 0)
            && let Some(inode) = self.inodes.remove(&id)
        {
            self.bytes = self.bytes.saturating_sub(inode.bytes);
        }
    }

    pub fn remove_path(&mut self, path: &Path) {
        if let Some(id) = self.paths.remove(path) {
            if let Some(inode) = self.inodes.get_mut(&id) {
                inode.paths = inode.paths.saturating_sub(1);
            }
            self.remove_unused(id);
        }
    }

    pub fn renamed(&mut self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        let moved: Vec<_> = self
            .paths
            .iter()
            .filter(|(path, _)| path.starts_with(from))
            .map(|(path, id)| (path.clone(), *id))
            .collect();
        let replaced: Vec<_> = self
            .paths
            .keys()
            .filter(|path| path.starts_with(to))
            .cloned()
            .collect();
        for path in replaced {
            self.remove_path(&path);
        }
        for (path, id) in moved {
            self.paths.remove(&path);
            self.paths.insert(
                to.join(path.strip_prefix(from).expect("filtered prefix")),
                id,
            );
        }
    }

    fn recover_inventory(&mut self) {
        if self.incomplete && self.last_inventory.elapsed() >= Duration::from_secs(1) {
            self.scan();
        }
    }

    pub fn check_create(
        &mut self,
        path: &Path,
        existing: Option<&Attr>,
        bytes: u64,
    ) -> Result<(), i32> {
        self.recover_inventory();
        if let Some(metadata) = existing {
            self.observe_path(path, metadata);
            return Ok(());
        }
        if self.incomplete
            || self.paths.len() >= self.limits.entries
            || self
                .bytes
                .checked_add(bytes)
                .is_none_or(|total| total > self.limits.bytes)
        {
            return Err(ENOSPC);
        }
        self.check_space(bytes.saturating_add(4096))
    }

    pub fn created(&mut self, path: &Path, metadata: &Attr) {
        if path.as_os_str().is_empty() {
            return;
        }
        let new_entry = !self.paths.contains_key(path);
        self.observe_path(path, metadata);
        if new_entry {
            self.consume_space(4096);
        }
    }

    pub fn check_size(&mut self, metadata: &Attr, size: u64) -> Result<(), i32> {
        self.recover_inventory();
        self.observe(metadata);
        let growth = size.saturating_sub(data_bytes(metadata));
        if growth == 0 {
            return Ok(());
        }
        if self.incomplete
            || self
                .bytes
                .checked_add(growth)
                .is_none_or(|total| total > self.limits.bytes)
        {
            return Err(ENOSPC);
        }
        self.check_space(growth)
    }

    fn check_space(&mut self, growth: u64) -> Result<(), i32> {
        if self
            .space
            .is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(1))
        {
            let stats = host_statvfs(&self.root).map_err(|error| errno(&error))?;
            let available = stats
                .available
                .checked_mul(u64::from(stats.fragment_size))
                .ok_or(EIO)?;
            self.space = Some((Instant::now(), available));
        }
        let available = self.space.map_or(0, |(_, available)| available);
        if available
            .checked_sub(growth)
            .is_none_or(|remaining| remaining < self.limits.reserve)
        {
            Err(ENOSPC)
        } else {
            Ok(())
        }
    }

    fn consume_space(&mut self, bytes: u64) {
        if let Some((_, available)) = &mut self.space {
            *available = available.saturating_sub(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(bytes: u64, entries: usize) -> Limits {
        Limits {
            bytes,
            entries,
            reserve: 0,
        }
    }

    fn attr(path: &Path) -> Attr {
        Attr::from_metadata(&fs::metadata(path).unwrap())
    }

    #[test]
    fn inventory_includes_nested_files_and_counts_hard_links_once() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::write(root.join("a"), b"12345678").unwrap();
        fs::hard_link(root.join("a"), root.join("alias")).unwrap();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/b"), b"1234").unwrap();
        let mut quota = Quota::new(root.to_owned(), limits(12, 4));
        assert_eq!(quota.bytes, 12);
        assert_eq!(quota.paths.len(), 4);
        assert!(!quota.incomplete);
        let metadata = attr(&root.join("a"));
        assert_eq!(quota.check_size(&metadata, 9), Err(ENOSPC));
        assert_eq!(quota.check_create(Path::new("new"), None, 0), Err(ENOSPC));
        fs::remove_file(root.join("alias")).unwrap();
        quota.remove_path(Path::new("alias"));
        assert_eq!(quota.bytes, 12);
        assert!(quota.check_create(Path::new("new"), None, 0).is_ok());
    }

    #[test]
    fn oversized_inventory_stays_bounded_and_recovers_after_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for index in 0..32 {
            fs::write(root.join(index.to_string()), b"x").unwrap();
        }
        let mut quota = Quota::new(root.to_owned(), limits(100, 2));
        assert!(quota.incomplete);
        for index in 0..32 {
            let path = PathBuf::from(index.to_string());
            let metadata = attr(&root.join(&path));
            quota.observe_path(&path, &metadata);
            assert!(quota.paths.len() <= 3);
            assert!(quota.inodes.len() <= 3);
        }
        let metadata = attr(&root.join("31"));
        let id = quota.opened(&metadata);
        assert_eq!(quota.check_size(&metadata, 2), Err(ENOSPC));
        quota.closed(id);
        for index in 1..32 {
            fs::remove_file(root.join(index.to_string())).unwrap();
        }
        quota.last_inventory = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
        assert!(quota.check_create(Path::new("new"), None, 0).is_ok());
        assert!(!quota.incomplete);
        assert_eq!(quota.bytes, 1);
        assert_eq!(quota.paths.len(), 1);
    }

    #[test]
    fn cached_space_reserves_are_debited_by_successful_growth() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a");
        let file = fs::File::create(&path).unwrap();
        let mut quota = Quota::new(directory.path().to_owned(), limits(100, 4));
        quota.limits.reserve = 5;
        quota.space = Some((Instant::now(), 20));
        assert!(quota.check_size(&Attr::of(&file).unwrap(), 15).is_ok());
        file.set_len(15).unwrap();
        quota.observe(&Attr::of(&file).unwrap());
        assert_eq!(quota.check_size(&Attr::of(&file).unwrap(), 16), Err(ENOSPC));
        assert!(quota.check_size(&Attr::of(&file).unwrap(), 0).is_ok());
        quota.limits.reserve = 0;
        quota.space = Some((Instant::now(), 0));
        assert_eq!(quota.check_size(&Attr::of(&file).unwrap(), 16), Err(ENOSPC));
        assert_eq!(file.metadata().unwrap().len(), 15);
    }
}
