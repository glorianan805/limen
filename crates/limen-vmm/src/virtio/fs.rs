//! virtio-fs device: shares Mac folders with the guest as a FUSE
//! passthrough filesystem.
//!
//! The guest kernel's `virtiofs` driver sends FUSE requests over the request
//! queue; this device answers them against the host folders. Requests are
//! served synchronously on the device-model thread, like virtio-blk.
//!
//! One device carries every share. Its root is a synthetic, read-only
//! directory with one entry per share, so shares are added and removed while
//! the guest runs by replacing the table (`FsDevice::set_shares`); the guest
//! sees the change once its one-second entry cache expires. Nothing can be
//! created, removed or renamed in that root, so the guest can never delete a
//! shared Mac folder itself.
//!
//! Containment: every node is `<share>/<path>`. When a share is resolved its
//! canonical root is opened once and that directory descriptor is pinned.
//! Every operation walks from the pinned descriptor one component at a time
//! (`limen_core::beneath`: `openat` with `O_DIRECTORY | O_NOFOLLOW`, plus
//! macOS `O_NOFOLLOW_ANY`) to the parent directory, then acts on the final
//! name relative to that parent descriptor: `fstatat(AT_SYMLINK_NOFOLLOW)`,
//! `openat(O_NOFOLLOW)`, `mkdirat`, `unlinkat`, `renameat`, `linkat`,
//! `symlinkat`, `readlinkat` and a no-follow chmod. No host path name is
//! resolved twice, so a symlink the guest created, or a parent a host tool
//! swaps for one between a check and the operation, cannot redirect it
//! outside the share; the swap fails with `ELOOP`. Symlinks inside the share
//! still work: the guest kernel resolves them itself, in its own namespace.
//!
//! Share roots: the pinned descriptor follows the selected folder if it is
//! renamed on the Mac. `ShareListWatcher` re-checks each root path's identity
//! twice a second; when the path now names another directory (the folder was
//! deleted, replaced or moved away) the share is resolved again and treated
//! exactly like repointing it in Settings: open handles and nodes of the old
//! root are revoked, so no operation crosses from one root to another.
//!
//! Ownership: Mac owners have no meaning in the guest, so every file is
//! presented as owned by the desktop account (uid/gid 1000); ownership
//! changes are accepted and ignored. Mode bits pass through, and a read-only
//! share clears the write bits it reports.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use limen_core::{SHARED_FOLDERS_TAG, SharedFolder, beneath};
use rustix::fs::{AtFlags, Mode, OFlags};

use super::{Descriptor, DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};

#[path = "fs_quota.rs"]
mod quota;

const DEVICE_ID: u32 = 26;
const HIPRIO_QUEUE_SIZE: u16 = 128;
// The guest bounds each request's page count by the request-queue size, so a
// larger queue allows larger reads and writes per request.
const REQUEST_QUEUE_SIZE: u16 = 1024;
const TAG_BYTES: usize = 36;
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_WRITE: u32 = 1024 * 1024;
const MAX_PAGES: u16 = 256;
const QUEUE_SERVICE_BUDGET: usize = 16;
const QUEUE_SERVICE_TIME: Duration = Duration::from_millis(1);

const GUEST_OWNER: u32 = 1000;
const ROOT_NODE: u64 = 1;
const TTL: Duration = Duration::from_secs(1);

const IN_HEADER: usize = 40;
const OUT_HEADER: usize = 16;

// FUSE opcodes (include/uapi/linux/fuse.h).
const LOOKUP: u32 = 1;
const FORGET: u32 = 2;
const GETATTR: u32 = 3;
const SETATTR: u32 = 4;
const READLINK: u32 = 5;
const SYMLINK: u32 = 6;
const MKNOD: u32 = 8;
const MKDIR: u32 = 9;
const UNLINK: u32 = 10;
const RMDIR: u32 = 11;
const RENAME: u32 = 12;
const LINK: u32 = 13;
const OPEN: u32 = 14;
const READ: u32 = 15;
const WRITE: u32 = 16;
const STATFS: u32 = 17;
const RELEASE: u32 = 18;
const FSYNC: u32 = 20;
const FLUSH: u32 = 25;
const INIT: u32 = 26;
const OPENDIR: u32 = 27;
const READDIR: u32 = 28;
const RELEASEDIR: u32 = 29;
const FSYNCDIR: u32 = 30;
const ACCESS: u32 = 34;
const CREATE: u32 = 35;
const INTERRUPT: u32 = 36;
const DESTROY: u32 = 38;
const BATCH_FORGET: u32 = 42;
const RENAME2: u32 = 45;
const SYNCFS: u32 = 50;

const FUSE_KERNEL_VERSION: u32 = 7;
const FUSE_KERNEL_MINOR_VERSION: u32 = 31;
const FUSE_ASYNC_READ: u32 = 1 << 0;
const FUSE_BIG_WRITES: u32 = 1 << 5;
const FUSE_AUTO_INVAL_DATA: u32 = 1 << 12;
const FUSE_MAX_PAGES: u32 = 1 << 22;
const FOPEN_KEEP_CACHE: u32 = 1 << 1;
const FUSE_GETATTR_FH: u32 = 1 << 0;

const FATTR_MODE: u32 = 1 << 0;
const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_ATIME_NOW: u32 = 1 << 7;
const FATTR_MTIME_NOW: u32 = 1 << 8;

// Linux open(2) flags as the guest encodes them (arm64 uses the generic set).
const LINUX_O_ACCMODE: u32 = 0o3;
const LINUX_O_WRONLY: u32 = 0o1;
const LINUX_O_RDWR: u32 = 0o2;
const LINUX_O_EXCL: u32 = 0o200;
const LINUX_O_TRUNC: u32 = 0o1000;
const RENAME_NOREPLACE: u32 = 1 << 0;
const LINUX_W_OK: u32 = 2;

const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFLNK: u32 = 0o120_000;

// Linux errno values sent back to the guest.
const EPERM: i32 = 1;
const ENOENT: i32 = 2;
const EIO: i32 = 5;
const ENXIO: i32 = 6;
const EBADF: i32 = 9;
const ENOMEM: i32 = 12;
const EMFILE: i32 = 24;
const EEXIST: i32 = 17;
const EXDEV: i32 = 18;
const EINVAL: i32 = 22;
const EFBIG: i32 = 27;
const ENOSPC: i32 = 28;
const EROFS: i32 = 30;
const ENOSYS: i32 = 38;
const EPROTO: i32 = 71;
const EOVERFLOW: i32 = 75;

type Reply = std::result::Result<Vec<u8>, i32>;

pub(crate) struct FsDevice {
    transport: MmioTransport,
    config: [u8; TAG_BYTES + 4],
    server: FuseServer,
    queue_service_pending: [bool; 2],
    /// The requested folders, re-resolved when a root's identity changes.
    folders: Vec<SharedFolder>,
}

impl FsDevice {
    /// Share `folders` under the one shared-folders tag. Every folder must
    /// exist at boot; each is canonicalized so containment checks never
    /// depend on symlinks above a share.
    pub(crate) fn new(folders: &[SharedFolder]) -> Result<Self> {
        let (shares, problems) = resolve_shares(folders);
        if let Some(problem) = problems.first() {
            bail!("{problem}");
        }
        let tag = SHARED_FOLDERS_TAG.as_bytes();
        let mut config = [0_u8; TAG_BYTES + 4];
        config[..tag.len()].copy_from_slice(tag);
        config[TAG_BYTES..].copy_from_slice(&1_u32.to_le_bytes());
        let mut server = FuseServer::new();
        server.set_shares(shares);
        Ok(Self {
            transport: MmioTransport::new(DEVICE_ID, 0, &[HIPRIO_QUEUE_SIZE, REQUEST_QUEUE_SIZE]),
            config,
            server,
            queue_service_pending: [false; 2],
            folders: folders.to_vec(),
        })
    }

    /// Replace the share table while the guest runs. A folder that is
    /// missing now is left out (and logged) rather than failing the VM.
    pub(crate) fn set_shares(&mut self, folders: &[SharedFolder]) {
        self.folders = folders.to_vec();
        let (shares, problems) = resolve_shares(folders);
        for problem in problems {
            eprintln!("shared folders: {problem}; leaving it out");
        }
        let names: Vec<_> = shares.keys().map(|name| name.to_string_lossy()).collect();
        eprintln!("shared folders now: [{}]", names.join(", "));
        self.server.set_shares(shares);
    }

    /// Re-resolve the shares when a root path no longer names the pinned
    /// directory, so a replaced folder is revoked like a repointed one.
    pub(crate) fn revalidate_shares(&mut self) {
        if let Some(name) = self.server.moved_share() {
            eprintln!(
                "shared folders: {:?} no longer names the folder that was shared; resolving it again",
                name.to_string_lossy()
            );
            let folders = self.folders.clone();
            self.set_shares(&folders);
        }
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        let start = usize::try_from(offset - 0x100).context("config offset does not fit")?;
        if !matches!(size, 1 | 2 | 4) || start + size > self.config.len() {
            bail!("invalid virtio-fs config read: offset={offset:#x}, size={size}");
        }
        let mut value = [0_u8; 8];
        value[..size].copy_from_slice(&self.config[start..start + size]);
        Ok(u64::from_le_bytes(value))
    }

    pub(crate) fn write(
        &mut self,
        offset: u64,
        size: usize,
        value: u64,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if offset >= 0x100 {
            bail!("virtio-fs configuration is read-only");
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-mmio control write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            MmioAction::Reset => {
                self.server.reset();
                self.queue_service_pending = [false; 2];
            }
            MmioAction::Notify(queue_index) => self.process_queue(queue_index, memory)?,
        }
        Ok(())
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        self.queue_service_pending.iter().any(|pending| *pending)
    }

    pub(crate) fn service_pending_work(
        &mut self,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        for queue in 0..2 {
            if self.queue_service_pending[usize::from(queue)] {
                self.process_queue(queue, memory)?;
            }
        }
        Ok(())
    }

    fn process_queue(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        let index = usize::from(queue_index);
        *self
            .queue_service_pending
            .get_mut(index)
            .context("unknown virtio-fs queue")? = false;
        let started = Instant::now();
        for _ in 0..QUEUE_SERVICE_BUDGET {
            let Some(chain) = self
                .transport
                .queue_mut(queue_index)?
                .pop_available(memory)?
            else {
                return Ok(());
            };
            let written = self.process_chain(memory, &chain)?;
            if self
                .transport
                .queue_mut(queue_index)?
                .add_used(memory, chain.head, written)?
            {
                self.transport.raise_used_interrupt();
            }
            if started.elapsed() >= QUEUE_SERVICE_TIME {
                break;
            }
        }
        self.queue_service_pending[index] = true;
        Ok(())
    }

    fn process_chain(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        chain: &DescriptorChain,
    ) -> Result<u32> {
        let split = chain
            .descriptors
            .iter()
            .position(|descriptor| descriptor.writable)
            .unwrap_or(chain.descriptors.len());
        let (readable, writable) = chain.descriptors.split_at(split);
        let request = read_descriptors(memory, readable)?;
        let Some(mut reply) = self.server.handle(&request) else {
            return Ok(0);
        };
        let capacity = descriptor_bytes(writable)?;
        if reply.len() > capacity {
            // A guest that offers too small a buffer gets an I/O error for
            // that request rather than stopping the VM.
            eprintln!(
                "virtio-fs: {}-byte reply does not fit the {capacity}-byte guest buffer",
                reply.len()
            );
            let unique = u64::from_le_bytes(reply[8..16].try_into().expect("reply header"));
            reply = self::reply(unique, -EIO, &[]);
            if reply.len() > capacity {
                return Ok(0);
            }
        }
        write_descriptors(memory, writable, &reply)?;
        u32::try_from(reply.len()).context("virtio-fs reply length exceeds u32")
    }
}

fn descriptor_bytes(descriptors: &[Descriptor]) -> Result<usize> {
    descriptors.iter().try_fold(0_usize, |total, descriptor| {
        let total = total
            .checked_add(usize::try_from(descriptor.length)?)
            .context("descriptor length overflow")?;
        if total > MAX_REQUEST_BYTES {
            bail!("virtio-fs request exceeds {MAX_REQUEST_BYTES} bytes");
        }
        Ok(total)
    })
}

fn read_descriptors(
    memory: &impl GuestAddressSpace,
    descriptors: &[Descriptor],
) -> Result<Vec<u8>> {
    let mut bytes = vec![0_u8; descriptor_bytes(descriptors)?];
    let mut start = 0;
    for descriptor in descriptors {
        let end = start + usize::try_from(descriptor.length)?;
        memory.read(descriptor.address, &mut bytes[start..end])?;
        start = end;
    }
    Ok(bytes)
}

fn write_descriptors(
    memory: &mut impl GuestAddressSpace,
    descriptors: &[Descriptor],
    bytes: &[u8],
) -> Result<()> {
    let mut consumed = 0;
    for descriptor in descriptors {
        if consumed == bytes.len() {
            break;
        }
        let count = usize::try_from(descriptor.length)?.min(bytes.len() - consumed);
        memory.write(descriptor.address, &bytes[consumed..consumed + count])?;
        consumed += count;
    }
    Ok(())
}

/// Watches the share-list file Limen.app rewrites when Settings change and
/// applies it to the running device. Checked at most twice a second from
/// the device-model thread; a bad or missing file is logged and ignored.
pub(crate) struct ShareListWatcher {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
    last_check: Instant,
}

impl ShareListWatcher {
    const INTERVAL: Duration = Duration::from_millis(500);

    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            seen: Self::stamp(path),
            last_check: Instant::now(),
        }
    }

    fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
        let metadata = fs::metadata(path).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    }

    pub(crate) fn poll(&mut self, device: &mut FsDevice) {
        if self.last_check.elapsed() < Self::INTERVAL {
            return;
        }
        self.last_check = Instant::now();
        device.revalidate_shares();
        let stamp = Self::stamp(&self.path);
        if stamp.is_none() || stamp == self.seen {
            return;
        }
        self.seen = stamp;
        match fs::read_to_string(&self.path)
            .map_err(|error| error.to_string())
            .and_then(|source| {
                SharedFolder::parse_live_list(&source).map_err(|error| error.to_string())
            }) {
            Ok(folders) => device.set_shares(&folders),
            Err(error) => eprintln!("shared folders: ignoring {}: {error}", self.path.display()),
        }
    }
}

/// Identity of a share root: its canonical path and the directory it named
/// when it was opened. Handles and nodes remember it, so a root replaced at
/// the same path counts as a different share.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RootKey {
    path: PathBuf,
    id: (u64, u64),
}

#[derive(Debug, Clone)]
struct Share {
    root: PathBuf,
    read_only: bool,
    id: (u64, u64),
    /// The pinned root directory every operation in the share starts from.
    dir: Arc<OwnedFd>,
}

impl PartialEq for Share {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && self.read_only == other.read_only && self.id == other.id
    }
}

impl Eq for Share {}

impl Share {
    /// Pin `root`, which must already be canonical. Opening it no-follow
    /// fails if it was replaced by a symlink after canonicalization.
    fn open(root: PathBuf, read_only: bool) -> io::Result<Self> {
        let dir = rustix::fs::open(
            &root,
            OFlags::RDONLY | OFlags::DIRECTORY | beneath::no_follow(),
            Mode::empty(),
        )?;
        let id = Attr::of(&dir)?.id();
        Ok(Self {
            root,
            read_only,
            id,
            dir: Arc::new(dir),
        })
    }

    fn key(&self) -> RootKey {
        RootKey {
            path: self.root.clone(),
            id: self.id,
        }
    }

    /// Whether the root path still names the pinned directory.
    fn root_moved(&self) -> bool {
        fs::symlink_metadata(&self.root)
            .ok()
            .is_none_or(|metadata| (metadata.dev(), metadata.ino()) != self.id)
    }
}

fn resolve_shares(folders: &[SharedFolder]) -> (BTreeMap<OsString, Share>, Vec<String>) {
    let mut shares = BTreeMap::new();
    let mut problems = Vec::new();
    for folder in folders {
        match fs::canonicalize(&folder.path).and_then(|root| Share::open(root, folder.read_only)) {
            Ok(share) => {
                shares.insert(OsString::from(&folder.name), share);
            }
            Err(error)
                if error.raw_os_error() == Some(rustix::io::Errno::NOTDIR.raw_os_error()) =>
            {
                problems.push(format!(
                    "shared folder {:?} is not a directory: {}",
                    folder.name,
                    folder.path.display()
                ));
            }
            Err(error) => problems.push(format!(
                "shared folder {:?} is not available at {}: {error}",
                folder.name,
                folder.path.display()
            )),
        }
    }
    (shares, problems)
}

struct Node {
    /// `<share>/<path>`; empty for the synthetic root.
    path: PathBuf,
    lookups: u64,
    /// Set when the name was removed; the node then only serves open handles.
    unlinked: bool,
}

struct DirectoryEntry {
    name: OsString,
    ino: u64,
    kind: u32,
}

#[derive(Clone, Copy)]
struct FuseResourceLimits {
    nodes: usize,
    handles: usize,
    directory_bytes: usize,
}

impl Default for FuseResourceLimits {
    fn default() -> Self {
        Self {
            nodes: 65_536,
            handles: 2_048,
            directory_bytes: 32 * 1024 * 1024,
        }
    }
}

fn directory_entry_bytes(entry: &DirectoryEntry) -> usize {
    std::mem::size_of::<DirectoryEntry>() + entry.name.len()
}

enum Handle {
    File {
        file: File,
        share_name: OsString,
        share_root: RootKey,
        read_only: bool,
        quota_id: Option<quota::FileId>,
    },
    Directory {
        entries: Vec<DirectoryEntry>,
        share: Option<(OsString, RootKey)>,
        bytes: usize,
    },
}

/// Attributes of one host entry, read from a descriptor (`fstat`) or
/// relative to its parent descriptor without following it (`fstatat`).
/// Conversions match the ones `std::os::unix::fs::MetadataExt` uses, so an
/// identity read either way compares equal.
#[derive(Debug, Clone, Copy)]
struct Attr {
    dev: u64,
    ino: u64,
    mode: u32,
    nlink: u64,
    rdev: u64,
    size: u64,
    blocks: u64,
    blksize: u64,
    atime: (i64, i64),
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Attr {
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::unnecessary_cast,
        clippy::useless_conversion
    )]
    fn from_stat(stat: &rustix::fs::Stat) -> Self {
        Self {
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
            mode: u32::from(stat.st_mode),
            nlink: u64::from(stat.st_nlink),
            rdev: stat.st_rdev as u64,
            size: stat.st_size as u64,
            blocks: stat.st_blocks as u64,
            blksize: stat.st_blksize as u64,
            atime: (stat.st_atime as i64, stat.st_atime_nsec as i64),
            mtime: (stat.st_mtime as i64, stat.st_mtime_nsec as i64),
            ctime: (stat.st_ctime as i64, stat.st_ctime_nsec as i64),
        }
    }

    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            mode: metadata.mode(),
            nlink: metadata.nlink(),
            rdev: metadata.rdev(),
            size: metadata.size(),
            blocks: metadata.blocks(),
            blksize: metadata.blksize(),
            atime: (metadata.atime(), metadata.atime_nsec()),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn of(file: impl AsFd) -> io::Result<Self> {
        Ok(Self::from_stat(&rustix::fs::fstat(file)?))
    }

    const fn id(&self) -> (u64, u64) {
        (self.dev, self.ino)
    }

    const fn kind(&self) -> u32 {
        self.mode & S_IFMT
    }

    const fn is_file(&self) -> bool {
        self.kind() == S_IFREG
    }

    const fn is_dir(&self) -> bool {
        self.kind() == S_IFDIR
    }

    const fn is_symlink(&self) -> bool {
        self.kind() == S_IFLNK
    }

    const fn len(&self) -> u64 {
        self.size
    }
}

/// One guest-named entry: its parent directory, already reached without
/// following any component, and the final name (`.` for a share root).
struct Target {
    dir: OwnedFd,
    name: OsString,
}

impl Target {
    fn stat(&self) -> io::Result<Attr> {
        Ok(Attr::from_stat(&rustix::fs::statat(
            &self.dir,
            &self.name,
            AtFlags::SYMLINK_NOFOLLOW,
        )?))
    }

    fn openat(&self, flags: OFlags, mode: u32) -> io::Result<File> {
        Ok(File::from(rustix::fs::openat(
            &self.dir,
            &self.name,
            flags | beneath::no_follow(),
            raw_mode(mode),
        )?))
    }
}

/// Permission bits for `openat`/`mkdirat`/`chmod`; the type bits are dropped.
#[allow(clippy::cast_possible_truncation, clippy::unnecessary_cast)]
fn raw_mode(mode: u32) -> Mode {
    Mode::from_raw_mode((mode & 0o7777) as rustix::fs::RawMode)
}

fn sys(error: rustix::io::Errno) -> i32 {
    errno(&error.into())
}

struct FuseServer {
    shares: BTreeMap<OsString, Share>,
    /// Changes whenever the share list does, so the guest refreshes the root.
    root_mtime: SystemTime,
    nodes: HashMap<u64, Node>,
    by_path: HashMap<PathBuf, u64>,
    next_node: u64,
    handles: HashMap<u64, Handle>,
    next_handle: u64,
    limits: FuseResourceLimits,
    directory_bytes: usize,
    quotas: HashMap<OsString, quota::Quota>,
}

/// A little-endian cursor over a request body.
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, count: usize) -> std::result::Result<&'a [u8], i32> {
        if self.0.len() < count {
            return Err(EINVAL);
        }
        let (head, tail) = self.0.split_at(count);
        self.0 = tail;
        Ok(head)
    }

    fn u32(&mut self) -> std::result::Result<u32, i32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> std::result::Result<u64, i32> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn skip(&mut self, count: usize) -> std::result::Result<(), i32> {
        self.take(count).map(|_| ())
    }

    /// A NUL-terminated single path component.
    fn name(&mut self) -> std::result::Result<&'a OsStr, i32> {
        let end = self.0.iter().position(|&byte| byte == 0).ok_or(EINVAL)?;
        let name = &self.0[..end];
        self.0 = &self.0[end + 1..];
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
            return Err(EINVAL);
        }
        Ok(OsStr::from_bytes(name))
    }

    /// A NUL-terminated byte string with no component rules (symlink target).
    fn bytes_until_nul(&mut self) -> std::result::Result<&'a [u8], i32> {
        let end = self.0.iter().position(|&byte| byte == 0).ok_or(EINVAL)?;
        let value = &self.0[..end];
        self.0 = &self.0[end + 1..];
        Ok(value)
    }
}

impl FuseServer {
    fn new() -> Self {
        let mut server = Self {
            shares: BTreeMap::new(),
            root_mtime: SystemTime::now(),
            nodes: HashMap::new(),
            by_path: HashMap::new(),
            next_node: ROOT_NODE + 1,
            handles: HashMap::new(),
            next_handle: 1,
            limits: FuseResourceLimits::default(),
            directory_bytes: 0,
            quotas: HashMap::new(),
        };
        server.reset();
        server
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.by_path.clear();
        let handles: Vec<_> = self.handles.keys().copied().collect();
        for handle in handles {
            self.release_handle(handle);
        }
        self.directory_bytes = 0;
        self.nodes.insert(
            ROOT_NODE,
            Node {
                path: PathBuf::new(),
                lookups: 1,
                unlinked: false,
            },
        );
        self.by_path.insert(PathBuf::new(), ROOT_NODE);
    }

    fn set_shares(&mut self, shares: BTreeMap<OsString, Share>) {
        // Removing or repointing a share revokes already-open host authority.
        // Requests are serialized, so an operation already completed before
        // this table swap stays completed; every later handle use sees EBADF.
        let unchanged = shares == self.shares;
        self.handles.retain(|_, handle| match handle {
            Handle::File {
                share_name,
                share_root,
                read_only,
                ..
            } => {
                let Some(share) = shares.get(share_name.as_os_str()) else {
                    return false;
                };
                if share.key() != *share_root {
                    return false;
                }
                *read_only = share.read_only;
                true
            }
            Handle::Directory {
                share: Some((name, root)),
                ..
            } => shares
                .get(name.as_os_str())
                .is_some_and(|share| share.key() == *root),
            // A root listing is a snapshot of the old share table.
            Handle::Directory { share: None, .. } => unchanged,
        });
        self.directory_bytes = self
            .handles
            .values()
            .map(|handle| match handle {
                Handle::Directory { bytes, .. } => *bytes,
                Handle::File { .. } => 0,
            })
            .sum();
        // Nodes of a share that is gone or now points elsewhere must not
        // reach the new folder.
        let changed: Vec<OsString> = self
            .shares
            .iter()
            .filter(|(name, share)| {
                shares
                    .get(*name)
                    .is_none_or(|replacement| replacement.key() != share.key())
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in changed {
            let stale: Vec<PathBuf> = self
                .by_path
                .keys()
                .filter(|path| path.iter().next() == Some(name.as_os_str()))
                .cloned()
                .collect();
            for path in stale {
                self.detach(&path);
            }
        }
        if shares != self.shares {
            self.root_mtime = SystemTime::now();
        }
        let previous = &self.shares;
        self.quotas.retain(|name, quota| {
            shares.get(name).is_some_and(|share| {
                share.root == quota.root
                    && previous
                        .get(name)
                        .is_some_and(|old| old.key() == share.key())
            })
        });
        for (name, share) in &shares {
            if let Some(limits) = name.to_str().and_then(SharedFolder::storage_limits) {
                self.quotas
                    .entry(name.clone())
                    .or_insert_with(|| quota::Quota::new(share.root.clone(), limits));
            }
        }
        self.shares = shares;
    }

    /// The first share whose root path no longer names its pinned directory.
    fn moved_share(&self) -> Option<OsString> {
        self.shares
            .iter()
            .find(|(_, share)| share.root_moved())
            .map(|(name, _)| name.clone())
    }

    /// Serve one request; `None` means the opcode takes no reply.
    fn handle(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < IN_HEADER {
            eprintln!(
                "virtio-fs: dropped a {}-byte request without a header",
                request.len()
            );
            return None;
        }
        let length = u32::from_le_bytes(request[0..4].try_into().unwrap()) as usize;
        let opcode = u32::from_le_bytes(request[4..8].try_into().unwrap());
        let unique = u64::from_le_bytes(request[8..16].try_into().unwrap());
        let node = u64::from_le_bytes(request[16..24].try_into().unwrap());
        let extension_bytes =
            usize::from(u16::from_le_bytes(request[36..38].try_into().unwrap())) * 8;
        let end = length.min(request.len());
        let body_end = end.saturating_sub(extension_bytes).max(IN_HEADER);
        let mut body = Body(&request[IN_HEADER..body_end]);
        let result = match opcode {
            FORGET => {
                if let Ok(count) = body.u64() {
                    self.forget(node, count);
                }
                return None;
            }
            BATCH_FORGET => {
                self.batch_forget(&mut body);
                return None;
            }
            INTERRUPT => return None,
            INIT => Self::init(&mut body),
            DESTROY => {
                self.reset();
                Ok(Vec::new())
            }
            LOOKUP => body.name().and_then(|name| self.lookup(node, name)),
            GETATTR => self.getattr(node, &mut body),
            SETATTR => self.setattr(node, &mut body),
            READLINK => self.readlink(node),
            SYMLINK => self.symlink(node, &mut body),
            MKNOD => self.mknod(node, &mut body),
            MKDIR => self.mkdir(node, &mut body),
            UNLINK => body.name().and_then(|name| self.remove(node, name, false)),
            RMDIR => body.name().and_then(|name| self.remove(node, name, true)),
            RENAME => self.rename(node, &mut body, false),
            RENAME2 => self.rename(node, &mut body, true),
            LINK => self.link(node, &mut body),
            OPEN => self.open(node, &mut body),
            CREATE => self.create(node, &mut body),
            READ => self.read(&mut body),
            WRITE => self.write(&mut body),
            RELEASE | RELEASEDIR => body.u64().map(|handle| {
                self.release_handle(handle);
                Vec::new()
            }),
            FLUSH | FSYNCDIR | SYNCFS => Ok(Vec::new()),
            FSYNC => self.fsync(&mut body),
            STATFS => self.statfs(node),
            OPENDIR => self.opendir(node),
            READDIR => self.readdir(&mut body),
            ACCESS => self.access(node, &mut body),
            // Extended attributes, locks, fallocate, lseek, copy_file_range,
            // DAX mappings and statx: the guest kernel caches ENOSYS and
            // falls back to its generic behaviour.
            _ => Err(ENOSYS),
        };
        Some(match result {
            Ok(payload) => reply(unique, 0, &payload),
            Err(errno) => reply(unique, -errno, &[]),
        })
    }

    fn init(body: &mut Body<'_>) -> Reply {
        let major = body.u32()?;
        let minor = body.u32()?;
        let max_readahead = body.u32()?;
        let flags = body.u32()?;
        if major != FUSE_KERNEL_VERSION {
            eprintln!("virtio-fs: guest speaks FUSE {major}.{minor}; only 7.x is supported");
            return Err(EPROTO);
        }
        let supported = FUSE_ASYNC_READ | FUSE_BIG_WRITES | FUSE_AUTO_INVAL_DATA | FUSE_MAX_PAGES;
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
        out.extend_from_slice(&minor.min(FUSE_KERNEL_MINOR_VERSION).to_le_bytes());
        out.extend_from_slice(&max_readahead.to_le_bytes());
        out.extend_from_slice(&(flags & supported).to_le_bytes());
        out.extend_from_slice(&64_u16.to_le_bytes()); // max_background
        out.extend_from_slice(&48_u16.to_le_bytes()); // congestion_threshold
        out.extend_from_slice(&MAX_WRITE.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes()); // time_gran: nanoseconds
        out.extend_from_slice(&MAX_PAGES.to_le_bytes());
        out.resize(64, 0);
        Ok(out)
    }

    fn forget(&mut self, node: u64, count: u64) {
        if node == ROOT_NODE {
            return;
        }
        let Some(entry) = self.nodes.get_mut(&node) else {
            return;
        };
        entry.lookups = entry.lookups.saturating_sub(count);
        if entry.lookups == 0 {
            let entry = self.nodes.remove(&node).expect("node exists");
            if self.by_path.get(&entry.path) == Some(&node) {
                self.by_path.remove(&entry.path);
            }
        }
    }

    fn batch_forget(&mut self, body: &mut Body<'_>) {
        let Ok(count) = body.u32() else { return };
        if body.skip(4).is_err() {
            return;
        }
        for _ in 0..count {
            let (Ok(node), Ok(lookups)) = (body.u64(), body.u64()) else {
                return;
            };
            self.forget(node, lookups);
        }
    }

    fn node_path(&self, node: u64) -> std::result::Result<&Path, i32> {
        let entry = self.nodes.get(&node).ok_or(ENOENT)?;
        if entry.unlinked {
            return Err(ENOENT);
        }
        Ok(&entry.path)
    }

    /// The share a `<share>/<path>` node belongs to and the path inside it.
    /// The synthetic root has no share.
    fn split<'p>(&self, relative: &'p Path) -> std::result::Result<(&Share, &'p Path), i32> {
        let mut components = relative.iter();
        let name = components.next().ok_or(EPERM)?;
        let share = self.shares.get(name).ok_or(ENOENT)?;
        Ok((share, components.as_path()))
    }

    /// Resolve a node path to its parent directory descriptor and final
    /// name, walking from the share's pinned root without following any
    /// component. The share root itself resolves to (`root`, `.`).
    fn host_path(&self, relative: &Path) -> std::result::Result<Target, i32> {
        let (share, inner) = self.split(relative)?;
        let parent = inner.parent().unwrap_or(Path::new(""));
        let dir = beneath::open_dirs(share.dir.as_fd(), parent).map_err(|error| errno(&error))?;
        let name = inner
            .file_name()
            .map_or_else(|| OsString::from("."), OsStr::to_owned);
        Ok(Target { dir, name })
    }

    fn child(&self, parent: u64, name: &OsStr) -> std::result::Result<(PathBuf, Target), i32> {
        let relative = self.node_path(parent)?.join(name);
        let host = self.host_path(&relative)?;
        Ok((relative, host))
    }

    /// Like `child`, for creating, removing or renaming an entry: refused in
    /// the synthetic root (whose entries are the shares themselves) and in
    /// a read-only share.
    fn child_to_change(
        &self,
        parent: u64,
        name: &OsStr,
    ) -> std::result::Result<(PathBuf, Target), i32> {
        if self.node_path(parent)?.as_os_str().is_empty() {
            return Err(EPERM);
        }
        let (relative, host) = self.child(parent, name)?;
        self.require_writable(&relative)?;
        Ok((relative, host))
    }

    fn share_name(relative: &Path) -> Option<&OsStr> {
        relative.iter().next()
    }

    /// Only regular files and directories can back guest file operations.
    /// A no-follow stat avoids opening known devices; the descriptor check is
    /// the authority if a host actor replaces the entry before open. NONBLOCK
    /// prevents a replacement FIFO from parking the coordinator while we
    /// check its type, and is cleared again for ordinary I/O.
    fn open_file(target: &Target, flags: OFlags, mode: u32) -> std::result::Result<File, i32> {
        match target.stat() {
            Ok(attr) if !attr.is_file() && !attr.is_dir() && !attr.is_symlink() => {
                return Err(ENXIO);
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(errno(&error)),
            _ => {}
        }
        let file = target
            .openat(flags | OFlags::NONBLOCK, mode)
            .map_err(|error| errno(&error))?;
        let attr = Attr::of(&file).map_err(|error| errno(&error))?;
        if !attr.is_file() && !attr.is_dir() {
            return Err(ENXIO);
        }
        let status = rustix::fs::fcntl_getfl(&file).map_err(sys)?;
        rustix::fs::fcntl_setfl(&file, status - OFlags::NONBLOCK).map_err(sys)?;
        Ok(file)
    }

    fn require_writable(&self, relative: &Path) -> std::result::Result<(), i32> {
        let (share, _) = self.split(relative).map_err(|error| {
            // The synthetic root is read-only.
            if error == EPERM { EROFS } else { error }
        })?;
        if share.read_only { Err(EROFS) } else { Ok(()) }
    }

    fn read_only(&self, relative: &Path) -> bool {
        self.split(relative)
            .map_or(true, |(share, _)| share.read_only)
    }

    /// Return the node for `relative`, adding one lookup reference.
    fn remember(&mut self, relative: PathBuf) -> std::result::Result<u64, i32> {
        if let Some(&node) = self.by_path.get(&relative) {
            let entry = self.nodes.get_mut(&node).expect("indexed node exists");
            entry.lookups = entry.lookups.checked_add(1).ok_or(EOVERFLOW)?;
            return Ok(node);
        }
        if self.nodes.len() >= self.limits.nodes {
            return Err(ENOMEM);
        }
        let node = self.next_node;
        self.next_node = self.next_node.checked_add(1).ok_or(EOVERFLOW)?;
        self.by_path.insert(relative.clone(), node);
        self.nodes.insert(
            node,
            Node {
                path: relative,
                lookups: 1,
                unlinked: false,
            },
        );
        Ok(node)
    }

    fn quota_before_create(
        &mut self,
        relative: &Path,
        host: &Target,
        bytes: u64,
    ) -> std::result::Result<(), i32> {
        if !self.by_path.contains_key(relative) && self.nodes.len() >= self.limits.nodes {
            return Err(ENOMEM);
        }
        let name = Self::share_name(relative).ok_or(EPERM)?;
        if let Some(quota) = self.quotas.get_mut(name) {
            let existing = match host.stat() {
                Ok(attr) => Some(attr),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(errno(&error)),
            };
            quota.check_create(
                relative.strip_prefix(name).map_err(|_| EINVAL)?,
                existing.as_ref(),
                bytes,
            )?;
        }
        Ok(())
    }

    fn quota_observe_path(&mut self, relative: &Path, metadata: &Attr) {
        if let Some(name) = Self::share_name(relative)
            && let Some(quota) = self.quotas.get_mut(name)
            && let Ok(path) = relative.strip_prefix(name)
        {
            quota.created(path, metadata);
        }
    }

    fn resize_file(
        &mut self,
        name: &OsStr,
        path: Option<&Path>,
        file: &File,
        size: u64,
    ) -> std::result::Result<(), i32> {
        let mut quota = self.quotas.get_mut(name);
        if let Some(quota) = quota.as_mut() {
            let metadata = Attr::of(file).map_err(|error| errno(&error))?;
            if let Some(path) = path {
                quota.observe_path(path, &metadata);
            }
            quota.check_size(&metadata, size)?;
        }
        let result = file.set_len(size);
        if let Some(quota) = quota
            && let Ok(metadata) = Attr::of(file)
        {
            quota.observe(&metadata);
        }
        result.map_err(|error| errno(&error))
    }

    fn entry(&mut self, relative: PathBuf, host: &Target) -> Reply {
        let metadata = host.stat().map_err(|error| errno(&error))?;
        self.quota_observe_path(&relative, &metadata);
        let read_only = self.read_only(&relative);
        let node = self.remember(relative)?;
        let mut out = Vec::with_capacity(128);
        out.extend_from_slice(&node.to_le_bytes());
        out.extend_from_slice(&0_u64.to_le_bytes()); // generation
        out.extend_from_slice(&TTL.as_secs().to_le_bytes());
        out.extend_from_slice(&TTL.as_secs().to_le_bytes());
        out.extend_from_slice(&TTL.subsec_nanos().to_le_bytes());
        out.extend_from_slice(&TTL.subsec_nanos().to_le_bytes());
        Self::push_attr(&mut out, &metadata, read_only);
        Ok(out)
    }

    fn attr_header() -> Vec<u8> {
        let mut out = Vec::with_capacity(104);
        out.extend_from_slice(&TTL.as_secs().to_le_bytes());
        out.extend_from_slice(&TTL.subsec_nanos().to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out
    }

    fn attr_reply(metadata: &Attr, read_only: bool) -> Vec<u8> {
        let mut out = Self::attr_header();
        Self::push_attr(&mut out, metadata, read_only);
        out
    }

    /// Attributes of the synthetic root: a read-only directory whose mtime
    /// moves whenever the share list changes.
    fn root_attr_reply(&self) -> Vec<u8> {
        let since = self
            .root_mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut out = Self::attr_header();
        out.extend_from_slice(&ROOT_NODE.to_le_bytes()); // ino
        out.extend_from_slice(&0_u64.to_le_bytes()); // size
        out.extend_from_slice(&0_u64.to_le_bytes()); // blocks
        for _ in 0..3 {
            out.extend_from_slice(&since.as_secs().to_le_bytes());
        }
        for _ in 0..3 {
            out.extend_from_slice(&since.subsec_nanos().to_le_bytes());
        }
        out.extend_from_slice(&(0o040_000_u32 | 0o555).to_le_bytes());
        let links = u32::try_from(self.shares.len() + 2).unwrap_or(u32::MAX);
        out.extend_from_slice(&links.to_le_bytes());
        out.extend_from_slice(&GUEST_OWNER.to_le_bytes());
        out.extend_from_slice(&GUEST_OWNER.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes()); // rdev
        out.extend_from_slice(&4096_u32.to_le_bytes()); // blksize
        out.extend_from_slice(&0_u32.to_le_bytes()); // flags
        out
    }

    fn push_attr(out: &mut Vec<u8>, metadata: &Attr, read_only: bool) {
        let mut mode = metadata.mode;
        if read_only {
            mode &= !0o222;
        }
        let (atime, atime_nanos) = fuse_timestamp_fields(metadata.atime.0, metadata.atime.1);
        let (mtime, mtime_nanos) = fuse_timestamp_fields(metadata.mtime.0, metadata.mtime.1);
        let (ctime, ctime_nanos) = fuse_timestamp_fields(metadata.ctime.0, metadata.ctime.1);
        out.extend_from_slice(&metadata.ino.to_le_bytes());
        out.extend_from_slice(&metadata.size.to_le_bytes());
        out.extend_from_slice(&metadata.blocks.to_le_bytes());
        out.extend_from_slice(&atime.to_le_bytes());
        out.extend_from_slice(&mtime.to_le_bytes());
        out.extend_from_slice(&ctime.to_le_bytes());
        out.extend_from_slice(&atime_nanos.to_le_bytes());
        out.extend_from_slice(&mtime_nanos.to_le_bytes());
        out.extend_from_slice(&ctime_nanos.to_le_bytes());
        out.extend_from_slice(&mode.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(metadata.nlink)
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&GUEST_OWNER.to_le_bytes());
        out.extend_from_slice(&GUEST_OWNER.to_le_bytes());
        out.extend_from_slice(&u32::try_from(metadata.rdev).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(metadata.blksize)
                .unwrap_or(4096)
                .to_le_bytes(),
        );
        out.extend_from_slice(&0_u32.to_le_bytes()); // flags
    }

    fn lookup(&mut self, parent: u64, name: &OsStr) -> Reply {
        let (relative, host) = self.child(parent, name)?;
        self.entry(relative, &host)
    }

    fn metadata(&self, node: u64) -> std::result::Result<Attr, i32> {
        let host = self.host_path(self.node_path(node)?)?;
        host.stat().map_err(|error| errno(&error))
    }

    fn file_handle(&self, handle: u64) -> std::result::Result<&File, i32> {
        match self.handles.get(&handle) {
            Some(Handle::File { file, .. }) => Ok(file),
            _ => Err(EBADF),
        }
    }

    fn writable_file_handle(&self, handle: u64) -> std::result::Result<&File, i32> {
        match self.handles.get(&handle) {
            Some(Handle::File {
                read_only: true, ..
            }) => Err(EROFS),
            Some(Handle::File { file, .. }) => Ok(file),
            _ => Err(EBADF),
        }
    }

    fn check_handle_size(&self, handle: u64, size: u64) -> std::result::Result<(), i32> {
        let Some(Handle::File { share_name, .. }) = self.handles.get(&handle) else {
            return Err(EBADF);
        };
        check_share_file_size(share_name, size)
    }

    fn new_file_handle(&mut self, file: File, relative: &Path) -> std::result::Result<Handle, i32> {
        let (share, _) = self.split(relative)?;
        let share_root = share.key();
        let read_only = share.read_only;
        let share_name = relative.iter().next().ok_or(EPERM)?.to_owned();
        let quota_id = if let Some(quota) = self.quotas.get_mut(&share_name) {
            let metadata = Attr::of(&file).map_err(|error| errno(&error))?;
            quota.observe_path(
                relative.strip_prefix(&share_name).map_err(|_| EINVAL)?,
                &metadata,
            );
            Some(quota.opened(&metadata))
        } else {
            None
        };
        Ok(Handle::File {
            file,
            share_name,
            share_root,
            read_only,
            quota_id,
        })
    }

    fn getattr(&mut self, node: u64, body: &mut Body<'_>) -> Reply {
        let flags = body.u32().unwrap_or(0);
        body.skip(4).ok();
        let handle = body.u64().unwrap_or(0);
        let relative = self.node_path(node)?.to_owned();
        if relative.as_os_str().is_empty() {
            return Ok(self.root_attr_reply());
        }
        let metadata = if flags & FUSE_GETATTR_FH != 0 && self.file_handle(handle).is_ok() {
            Attr::of(self.file_handle(handle)?).map_err(|error| errno(&error))?
        } else {
            self.metadata(node)?
        };
        Ok(Self::attr_reply(&metadata, self.read_only(&relative)))
    }

    fn setattr(&mut self, node: u64, body: &mut Body<'_>) -> Reply {
        let valid = body.u32()?;
        body.skip(4)?;
        let handle = body.u64()?;
        let size = body.u64()?;
        body.skip(8)?; // lock_owner
        let atime = body.u64()?;
        let mtime = body.u64()?;
        body.skip(8)?; // ctime
        let atime_nanos = body.u32()?;
        let mtime_nanos = body.u32()?;
        body.skip(4)?; // ctimensec
        let mode = body.u32()?;
        // Ownership changes (FATTR_UID/GID) are accepted and ignored.
        let touches =
            FATTR_MODE | FATTR_SIZE | FATTR_ATIME | FATTR_MTIME | FATTR_ATIME_NOW | FATTR_MTIME_NOW;
        let relative = self.node_path(node)?.to_owned();
        if relative.as_os_str().is_empty() {
            return if valid & touches == 0 {
                Ok(self.root_attr_reply())
            } else {
                Err(EROFS)
            };
        }
        if valid & touches != 0 {
            self.require_writable(&relative)?;
        }
        let host = self.host_path(&relative)?;
        let is_link = host.stat().is_ok_and(|attr| attr.is_symlink());
        // Validate requested timestamps before chmod/truncate can change the file.
        // Fields omitted by the valid mask are ignored, including their nanoseconds.
        let times = if valid & (FATTR_ATIME | FATTR_MTIME) != 0 && !is_link {
            let mut times = fs::FileTimes::new();
            if valid & FATTR_ATIME != 0 {
                times = times.set_accessed(fuse_timestamp(
                    atime,
                    atime_nanos,
                    valid & FATTR_ATIME_NOW != 0,
                )?);
            }
            if valid & FATTR_MTIME != 0 {
                times = times.set_modified(fuse_timestamp(
                    mtime,
                    mtime_nanos,
                    valid & FATTR_MTIME_NOW != 0,
                )?);
            }
            Some(times)
        } else {
            None
        };
        if valid & FATTR_MODE != 0 && !is_link {
            chmod_no_follow(&host, mode)?;
        }
        if valid & FATTR_SIZE != 0 {
            if valid & FATTR_FH != 0 {
                self.check_handle_size(handle, size)?;
                let Some(Handle::File { share_name, .. }) = self.handles.get(&handle) else {
                    return Err(EBADF);
                };
                let owner = share_name.clone();
                let file = self
                    .writable_file_handle(handle)?
                    .try_clone()
                    .map_err(|error| errno(&error))?;
                self.resize_file(&owner, None, &file, size)?;
            } else {
                let owner = Self::share_name(&relative).ok_or(EPERM)?;
                check_share_file_size(owner, size)?;
                let file = Self::open_file(&host, OFlags::WRONLY, 0)?;
                self.resize_file(
                    owner,
                    Some(relative.strip_prefix(owner).map_err(|_| EINVAL)?),
                    &file,
                    size,
                )?;
            }
        }
        if let Some(times) = times {
            Self::open_file(&host, OFlags::RDONLY, 0)?
                .set_times(times)
                .map_err(|error| errno(&error))?;
        }
        let metadata = host.stat().map_err(|error| errno(&error))?;
        Ok(Self::attr_reply(&metadata, self.read_only(&relative)))
    }

    fn readlink(&mut self, node: u64) -> Reply {
        let host = self.host_path(self.node_path(node)?)?;
        let target = rustix::fs::readlinkat(&host.dir, &host.name, Vec::new()).map_err(sys)?;
        Ok(target.into_bytes())
    }

    fn symlink(&mut self, parent: u64, body: &mut Body<'_>) -> Reply {
        let name = body.name()?;
        let target = OsStr::from_bytes(body.bytes_until_nul()?);
        let (relative, host) = self.child_to_change(parent, name)?;
        self.quota_before_create(&relative, &host, target.len() as u64)?;
        rustix::fs::symlinkat(target, &host.dir, &host.name).map_err(sys)?;
        self.entry(relative, &host)
    }

    fn mknod(&mut self, parent: u64, body: &mut Body<'_>) -> Reply {
        let mode = body.u32()?;
        body.skip(4)?; // rdev
        let umask = body.u32()?;
        body.skip(4)?;
        let name = body.name()?;
        let (relative, host) = self.child_to_change(parent, name)?;
        if mode & S_IFMT != S_IFREG {
            return Err(EPERM);
        }
        self.quota_before_create(&relative, &host, 0)?;
        host.openat(
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            mode & !umask,
        )
        .map_err(|error| errno(&error))?;
        self.entry(relative, &host)
    }

    fn mkdir(&mut self, parent: u64, body: &mut Body<'_>) -> Reply {
        let mode = body.u32()?;
        let umask = body.u32()?;
        let name = body.name()?;
        let (relative, host) = self.child_to_change(parent, name)?;
        self.quota_before_create(&relative, &host, 0)?;
        rustix::fs::mkdirat(&host.dir, &host.name, raw_mode(mode & !umask)).map_err(sys)?;
        self.entry(relative, &host)
    }

    fn detach(&mut self, relative: &Path) {
        if let Some(node) = self.by_path.remove(relative)
            && let Some(entry) = self.nodes.get_mut(&node)
        {
            entry.unlinked = true;
        }
    }

    fn remove(&mut self, parent: u64, name: &OsStr, directory: bool) -> Reply {
        let (relative, host) = self.child_to_change(parent, name)?;
        let flags = if directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        rustix::fs::unlinkat(&host.dir, &host.name, flags).map_err(sys)?;
        self.detach(&relative);
        if let Some(name) = Self::share_name(&relative)
            && let Some(quota) = self.quotas.get_mut(name)
        {
            quota.remove_path(relative.strip_prefix(name).map_err(|_| EINVAL)?);
        }
        Ok(Vec::new())
    }

    fn rename(&mut self, parent: u64, body: &mut Body<'_>, with_flags: bool) -> Reply {
        let new_parent = body.u64()?;
        let flags = if with_flags {
            let flags = body.u32()?;
            body.skip(4)?;
            flags
        } else {
            0
        };
        let old_name = body.name()?;
        let new_name = body.name()?;
        if flags & !RENAME_NOREPLACE != 0 {
            // RENAME_EXCHANGE and RENAME_WHITEOUT are not offered.
            return Err(EINVAL);
        }
        let (old_relative, old_host) = self.child_to_change(parent, old_name)?;
        let (new_relative, new_host) = self.child_to_change(new_parent, new_name)?;
        if Self::share_name(&old_relative) != Self::share_name(&new_relative) {
            return Err(EXDEV);
        }
        let same_inode = old_host
            .stat()
            .ok()
            .zip(new_host.stat().ok())
            .is_some_and(|(old, new)| old.id() == new.id());
        rename_at(&old_host, &new_host, flags & RENAME_NOREPLACE != 0)?;
        if old_relative == new_relative || same_inode {
            return Ok(Vec::new());
        }
        if let Some(name) = Self::share_name(&old_relative)
            && let Some(quota) = self.quotas.get_mut(name)
        {
            quota.renamed(
                old_relative.strip_prefix(name).map_err(|_| EINVAL)?,
                new_relative.strip_prefix(name).map_err(|_| EINVAL)?,
            );
        }
        self.detach(&new_relative);
        // Move the renamed node and everything beneath it.
        let moved: Vec<(PathBuf, u64)> = self
            .by_path
            .iter()
            .filter(|(path, _)| path.starts_with(&old_relative))
            .map(|(path, node)| (path.clone(), *node))
            .collect();
        for (path, node) in moved {
            self.by_path.remove(&path);
            let suffix = path
                .strip_prefix(&old_relative)
                .expect("filtered by prefix");
            let renamed = if suffix.as_os_str().is_empty() {
                new_relative.clone()
            } else {
                new_relative.join(suffix)
            };
            self.nodes
                .get_mut(&node)
                .expect("indexed node exists")
                .path
                .clone_from(&renamed);
            self.by_path.insert(renamed, node);
        }
        Ok(Vec::new())
    }

    fn link(&mut self, parent: u64, body: &mut Body<'_>) -> Reply {
        let source = body.u64()?;
        let name = body.name()?;
        let source_relative = self.node_path(source)?.to_owned();
        let source_host = self.host_path(&source_relative)?;
        let (relative, host) = self.child_to_change(parent, name)?;
        if Self::share_name(&source_relative) != Self::share_name(&relative) {
            return Err(EXDEV);
        }
        self.quota_before_create(&relative, &host, 0)?;
        // linkat without AT_SYMLINK_FOLLOW links a symlink itself, never its target.
        rustix::fs::linkat(
            &source_host.dir,
            &source_host.name,
            &host.dir,
            &host.name,
            AtFlags::empty(),
        )
        .map_err(sys)?;
        self.entry(relative, &host)
    }

    fn ensure_handle_capacity(&self) -> std::result::Result<(), i32> {
        if self.handles.len() >= self.limits.handles {
            Err(EMFILE)
        } else if self.next_handle == u64::MAX {
            Err(EOVERFLOW)
        } else {
            Ok(())
        }
    }

    fn check_directory_bytes(&self, bytes: usize) -> std::result::Result<(), i32> {
        if self
            .directory_bytes
            .checked_add(bytes)
            .is_none_or(|total| total > self.limits.directory_bytes)
        {
            Err(ENOMEM)
        } else {
            Ok(())
        }
    }

    fn release_handle(&mut self, id: u64) {
        match self.handles.remove(&id) {
            Some(Handle::Directory { bytes, .. }) => self.directory_bytes -= bytes,
            Some(Handle::File {
                share_name,
                quota_id: Some(id),
                ..
            }) => {
                if let Some(quota) = self.quotas.get_mut(&share_name) {
                    quota.closed(id);
                }
            }
            _ => {}
        }
    }

    fn open_reply(&mut self, handle: Handle, keep_cache: bool) -> Reply {
        self.ensure_handle_capacity()?;
        let id = self.next_handle;
        self.next_handle = self.next_handle.checked_add(1).ok_or(EOVERFLOW)?;
        if let Handle::Directory { bytes, .. } = &handle {
            self.check_directory_bytes(*bytes)?;
            self.directory_bytes += bytes;
        }
        self.handles.insert(id, handle);
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&(if keep_cache { FOPEN_KEEP_CACHE } else { 0 }).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        Ok(out)
    }

    fn access_flags(&self, relative: &Path, flags: u32) -> std::result::Result<OFlags, i32> {
        match flags & LINUX_O_ACCMODE {
            LINUX_O_WRONLY => {
                self.require_writable(relative)?;
                Ok(OFlags::WRONLY)
            }
            LINUX_O_RDWR => {
                self.require_writable(relative)?;
                Ok(OFlags::RDWR)
            }
            _ => Ok(OFlags::RDONLY),
        }
    }

    fn open(&mut self, node: u64, body: &mut Body<'_>) -> Reply {
        self.ensure_handle_capacity()?;
        let flags = body.u32()?;
        let relative = self.node_path(node)?.to_owned();
        let host = self.host_path(&relative)?;
        let file = Self::open_file(&host, self.access_flags(&relative, flags)?, 0)?;
        if flags & LINUX_O_TRUNC != 0 {
            file.set_len(0).map_err(|error| errno(&error))?;
        }
        // FUSE_AUTO_INVAL_DATA drops cached pages when the file's mtime or
        // size changes, so keeping the page cache across opens is safe.
        let handle = self.new_file_handle(file, &relative)?;
        self.open_reply(handle, true)
    }

    fn create(&mut self, parent: u64, body: &mut Body<'_>) -> Reply {
        self.ensure_handle_capacity()?;
        let flags = body.u32()?;
        let mode = body.u32()?;
        let umask = body.u32()?;
        body.skip(4)?; // open_flags
        let name = body.name()?;
        let (relative, host) = self.child_to_change(parent, name)?;
        self.quota_before_create(&relative, &host, 0)?;
        let mut access = self.access_flags(&relative, flags)?;
        if flags & LINUX_O_ACCMODE == 0 {
            // O_CREAT|O_RDONLY still has to create the file; std's
            // create(true) required write access the same way.
            access = OFlags::RDWR;
        }
        let create = if flags & LINUX_O_EXCL != 0 {
            OFlags::CREATE | OFlags::EXCL
        } else {
            OFlags::CREATE
        };
        let file = Self::open_file(&host, access | create, mode & !umask)?;
        // Do not truncate until the opened descriptor has passed its type check.
        if flags & LINUX_O_TRUNC != 0 {
            file.set_len(0).map_err(|error| errno(&error))?;
        }
        let mut out = self.entry(relative.clone(), &host)?;
        let handle = self.new_file_handle(file, &relative)?;
        out.extend_from_slice(&self.open_reply(handle, true)?);
        Ok(out)
    }

    fn read(&mut self, body: &mut Body<'_>) -> Reply {
        let handle = body.u64()?;
        let offset = body.u64()?;
        let size = body.u32()?.min(MAX_WRITE) as usize;
        let file = self.file_handle(handle)?;
        let mut data = vec![0_u8; size];
        let mut filled = 0;
        while filled < size {
            match file.read_at(&mut data[filled..], offset + filled as u64) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(errno(&error)),
            }
        }
        data.truncate(filled);
        Ok(data)
    }

    fn write(&mut self, body: &mut Body<'_>) -> Reply {
        let handle = body.u64()?;
        let offset = body.u64()?;
        let size = body.u32()? as usize;
        body.skip(4 + 8 + 4 + 4)?; // write_flags, lock_owner, flags, padding
        let data = body.take(size)?;
        let end = offset.checked_add(size as u64).ok_or(EFBIG)?;
        self.check_handle_size(handle, end)?;
        let Some(Handle::File {
            file,
            share_name,
            read_only,
            ..
        }) = self.handles.get(&handle)
        else {
            return Err(EBADF);
        };
        if *read_only {
            return Err(EROFS);
        }
        let mut quota = self.quotas.get_mut(share_name);
        if let Some(quota) = quota.as_mut() {
            let metadata = Attr::of(file).map_err(|error| errno(&error))?;
            quota.check_size(&metadata, end.max(metadata.len()))?;
        }
        let result = file.write_all_at(data, offset);
        // Even an error can follow a partial write: charge the actual size.
        if let Some(quota) = quota
            && let Ok(metadata) = Attr::of(file)
        {
            quota.observe(&metadata);
        }
        result.map_err(|error| errno(&error))?;
        let mut out = Vec::with_capacity(8);
        out.extend_from_slice(&u32::try_from(size).map_err(|_| EINVAL)?.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        Ok(out)
    }

    fn fsync(&mut self, body: &mut Body<'_>) -> Reply {
        let handle = body.u64()?;
        let datasync = body.u32()? & 1 != 0;
        let file = self.file_handle(handle)?;
        if datasync {
            file.sync_data()
        } else {
            file.sync_all()
        }
        .map_err(|error| errno(&error))?;
        Ok(Vec::new())
    }

    fn statfs(&mut self, node: u64) -> Reply {
        // The synthetic root reports the first share's volume.
        let relative = self.node_path(node)?;
        let share = match self.split(relative) {
            Ok((share, _)) => Some(share),
            Err(_) => self.shares.values().next(),
        };
        let stats = match share {
            Some(share) => rustix::fs::fstatvfs(share.dir.as_fd()).map(VolumeStats::from),
            None => rustix::fs::statvfs("/").map(VolumeStats::from),
        }
        .map_err(sys)?;
        let mut out = Vec::with_capacity(80);
        for value in [
            stats.blocks,
            stats.free,
            stats.available,
            stats.files,
            stats.free_files,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&stats.block_size.to_le_bytes());
        out.extend_from_slice(&255_u32.to_le_bytes()); // namelen
        out.extend_from_slice(&stats.fragment_size.to_le_bytes());
        out.resize(80, 0);
        Ok(out)
    }

    fn opendir(&mut self, node: u64) -> Reply {
        self.ensure_handle_capacity()?;
        let relative = self.node_path(node)?.to_owned();
        let dot = |name: &str| DirectoryEntry {
            name: OsString::from(name),
            ino: 0,
            kind: 4,
        };
        if relative.as_os_str().is_empty() {
            let entries: Vec<_> = [dot("."), dot("..")]
                .into_iter()
                .chain(self.shares.keys().map(|name| DirectoryEntry {
                    name: name.clone(),
                    ino: 0,
                    kind: 4,
                }))
                .collect();
            let bytes = entries.iter().map(directory_entry_bytes).sum();
            return self.open_reply(
                Handle::Directory {
                    entries,
                    share: None,
                    bytes,
                },
                false,
            );
        }
        let host = self.host_path(&relative)?;
        // List the opened descriptor, never the path: the directory itself
        // must not be a symlink.
        let directory = if host.name == "." {
            beneath::open_dirs(&host.dir, Path::new(""))
        } else {
            beneath::open_dir(&host.dir, &host.name)
        }
        .map_err(|error| errno(&error))?;
        let mut entries = vec![dot("."), dot("..")];
        let mut bytes: usize = entries.iter().map(directory_entry_bytes).sum();
        self.check_directory_bytes(bytes)?;
        for entry in rustix::fs::Dir::read_from(&directory).map_err(sys)? {
            let entry = entry.map_err(sys)?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }
            let kind = match entry.file_type() {
                rustix::fs::FileType::Directory => 4,
                rustix::fs::FileType::RegularFile => 8,
                rustix::fs::FileType::Symlink => 10,
                rustix::fs::FileType::Fifo => 1,
                rustix::fs::FileType::CharacterDevice => 2,
                rustix::fs::FileType::BlockDevice => 6,
                rustix::fs::FileType::Socket => 12,
                rustix::fs::FileType::Unknown => 0,
            };
            let entry = DirectoryEntry {
                name: name.to_owned(),
                ino: entry.ino(),
                kind,
            };
            bytes = bytes
                .checked_add(directory_entry_bytes(&entry))
                .ok_or(ENOMEM)?;
            self.check_directory_bytes(bytes)?;
            entries.push(entry);
        }
        let (share, _) = self.split(&relative)?;
        let owner = (relative.iter().next().ok_or(EPERM)?.to_owned(), share.key());
        self.open_reply(
            Handle::Directory {
                entries,
                share: Some(owner),
                bytes,
            },
            false,
        )
    }

    fn readdir(&mut self, body: &mut Body<'_>) -> Reply {
        let handle = body.u64()?;
        let offset = usize::try_from(body.u64()?).map_err(|_| EINVAL)?;
        let size = body.u32()?.min(MAX_WRITE) as usize;
        let Some(Handle::Directory { entries, .. }) = self.handles.get(&handle) else {
            return Err(EBADF);
        };
        let mut out = Vec::with_capacity(size.min(64 * 1024));
        for (index, entry) in entries.iter().enumerate().skip(offset) {
            let name = entry.name.as_bytes();
            let record = (24 + name.len()).next_multiple_of(8);
            if out.len() + record > size {
                break;
            }
            out.extend_from_slice(&entry.ino.to_le_bytes());
            out.extend_from_slice(&(index as u64 + 1).to_le_bytes());
            out.extend_from_slice(&u32::try_from(name.len()).map_err(|_| EINVAL)?.to_le_bytes());
            out.extend_from_slice(&entry.kind.to_le_bytes());
            out.extend_from_slice(name);
            out.resize(out.len().next_multiple_of(8), 0);
        }
        Ok(out)
    }

    fn access(&mut self, node: u64, body: &mut Body<'_>) -> Reply {
        let mask = body.u32()?;
        let relative = self.node_path(node)?.to_owned();
        if mask & LINUX_W_OK != 0 && self.read_only(&relative) {
            return Err(EROFS);
        }
        if relative.as_os_str().is_empty() {
            return Ok(Vec::new());
        }
        // Existence is the check; the host enforces permissions on use, and
        // the guest kernel checks execute bits itself.
        self.metadata(node)?;
        Ok(Vec::new())
    }
}

/// FUSE carries signed Unix seconds in a u64 wire field. Nanoseconds are a
/// positive fraction of that second, even before the epoch.
fn fuse_timestamp(seconds: u64, nanos: u32, now: bool) -> std::result::Result<SystemTime, i32> {
    if now {
        return Ok(SystemTime::now());
    }
    if nanos >= 1_000_000_000 {
        return Err(EINVAL);
    }
    let seconds = i64::from_ne_bytes(seconds.to_ne_bytes());
    let time = if seconds < 0 {
        let magnitude = seconds.unsigned_abs();
        let before_epoch = if nanos == 0 {
            Duration::from_secs(magnitude)
        } else {
            Duration::new(magnitude - 1, 1_000_000_000 - nanos)
        };
        UNIX_EPOCH.checked_sub(before_epoch)
    } else {
        UNIX_EPOCH.checked_add(Duration::new(seconds.unsigned_abs(), nanos))
    };
    time.ok_or(EOVERFLOW)
}

/// Darwin can report pre-epoch fractions with negative `tv_nsec`. Normalize to
/// FUSE's floor seconds and positive nanoseconds without clamping negative dates.
fn fuse_timestamp_fields(seconds: i64, nanos: i64) -> (u64, u32) {
    let seconds = i128::from(seconds) + i128::from(nanos.div_euclid(1_000_000_000));
    let Ok(seconds) = i64::try_from(seconds) else {
        return (0, 0);
    };
    (
        u64::from_ne_bytes(seconds.to_ne_bytes()),
        u32::try_from(nanos.rem_euclid(1_000_000_000)).unwrap_or(0),
    )
}

fn check_share_file_size(name: &OsStr, size: u64) -> std::result::Result<(), i32> {
    if name
        .to_str()
        .and_then(SharedFolder::file_size_limit)
        .is_some_and(|limit| size > limit)
    {
        Err(EFBIG)
    } else {
        Ok(())
    }
}

fn reply(unique: u64, error: i32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(OUT_HEADER + payload.len()).expect("FUSE reply fits u32");
    let mut out = Vec::with_capacity(OUT_HEADER + payload.len());
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&error.to_le_bytes());
    out.extend_from_slice(&unique.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Translate a macOS errno into the Linux value the guest expects. The
/// classic values 1-34 agree; most later ones differ. A Linux host (used
/// only to run these tests) already speaks the guest's numbering.
#[cfg(not(target_vendor = "apple"))]
fn errno(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(EIO)
}

/// Translate a macOS errno into the Linux value the guest expects. The
/// classic values 1-34 agree; most later ones differ.
#[cfg(target_vendor = "apple")]
fn errno(error: &io::Error) -> i32 {
    match error.raw_os_error() {
        Some(code @ 1..=34) => code,
        Some(35) => 11,       // EAGAIN
        Some(36) => 115,      // EINPROGRESS
        Some(45 | 102) => 95, // ENOTSUP, EOPNOTSUPP
        Some(60) => 110,      // ETIMEDOUT
        Some(62) => 40,       // ELOOP (O_NOFOLLOW_ANY met a symlink)
        Some(63) => 36,       // ENAMETOOLONG
        Some(66) => 39,       // ENOTEMPTY
        Some(69) => 122,      // EDQUOT
        Some(78) => 38,       // ENOSYS
        Some(84) => 75,       // EOVERFLOW
        Some(89) => 125,      // ECANCELED
        Some(93) => 61,       // ENOATTR -> ENODATA
        _ => EIO,
    }
}

struct VolumeStats {
    blocks: u64,
    free: u64,
    available: u64,
    files: u64,
    free_files: u64,
    block_size: u32,
    fragment_size: u32,
}

impl From<rustix::fs::StatVfs> for VolumeStats {
    fn from(stats: rustix::fs::StatVfs) -> Self {
        Self {
            blocks: stats.f_blocks,
            free: stats.f_bfree,
            available: stats.f_bavail,
            files: stats.f_files,
            free_files: stats.f_ffree,
            block_size: u32::try_from(stats.f_bsize).unwrap_or(4096),
            fragment_size: u32::try_from(stats.f_frsize).unwrap_or(4096),
        }
    }
}

fn host_statvfs(path: &Path) -> io::Result<VolumeStats> {
    Ok(rustix::fs::statvfs(path)?.into())
}

/// Change permission bits without following a symlink that replaced the
/// entry after its type was checked. macOS supports `AT_SYMLINK_NOFOLLOW`
/// for `fchmodat`; Linux (used only to run these tests) does not, so there
/// the entry is opened no-follow and changed through its descriptor.
fn chmod_no_follow(target: &Target, mode: u32) -> std::result::Result<(), i32> {
    #[cfg(target_vendor = "apple")]
    {
        rustix::fs::chmodat(
            &target.dir,
            &target.name,
            raw_mode(mode),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(sys)
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let file = target
            .openat(OFlags::RDONLY | OFlags::NONBLOCK, 0)
            .map_err(|error| errno(&error))?;
        rustix::fs::fchmod(&file, raw_mode(mode)).map_err(sys)
    }
}

/// Rename between two already-resolved parents. `RENAME_NOREPLACE` maps to
/// the atomic exclusive rename (`renameatx_np(RENAME_EXCL)` on macOS); a
/// volume that cannot do that falls back to check-then-rename, as before.
fn rename_at(old: &Target, new: &Target, no_replace: bool) -> std::result::Result<(), i32> {
    if no_replace {
        match rustix::fs::renameat_with(
            &old.dir,
            &old.name,
            &new.dir,
            &new.name,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Err(
                rustix::io::Errno::NOTSUP | rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS,
            ) => {
                if new.stat().is_ok() {
                    return Err(EEXIST);
                }
            }
            result => return result.map_err(sys),
        }
    }
    rustix::fs::renameat(&old.dir, &old.name, &new.dir, &new.name).map_err(sys)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct QueueMemory(Vec<u8>);

    impl GuestAddressSpace for QueueMemory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            let start = usize::try_from(address)?;
            bytes.copy_from_slice(&self.0[start..start + bytes.len()]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            let start = usize::try_from(address)?;
            self.0[start..start + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn filesystem_batches_yield_and_resume_both_queues_without_new_notifications() {
        for index in 0..2 {
            let mut device = FsDevice::new(&[]).unwrap();
            let mut memory = QueueMemory(vec![0; 0x10000]);
            let queue = device.transport.queue_mut(index).unwrap();
            queue.set_size(64).unwrap();
            queue.set_descriptor_low(0x1000).unwrap();
            queue.set_driver_low(0x2000).unwrap();
            queue.set_device_low(0x3000).unwrap();
            queue.set_ready(1).unwrap();
            let count = QUEUE_SERVICE_BUDGET + 3;
            for i in 0..count {
                let address = 0x4000 + u64::try_from(i).unwrap() * 64;
                let request = request(FORGET, 99, &1_u64.to_le_bytes());
                let mut descriptor = address.to_le_bytes().to_vec();
                descriptor.extend(u32::try_from(request.len()).unwrap().to_le_bytes());
                descriptor.extend([0_u8; 4]);
                memory
                    .write(0x1000 + u64::try_from(i).unwrap() * 16, &descriptor)
                    .unwrap();
                memory.write(address, &request).unwrap();
                memory
                    .write(
                        0x2004 + u64::try_from(i).unwrap() * 2,
                        &u16::try_from(i).unwrap().to_le_bytes(),
                    )
                    .unwrap();
            }
            memory
                .write(0x2002, &u16::try_from(count).unwrap().to_le_bytes())
                .unwrap();
            device.process_queue(index, &mut memory).unwrap();
            let used = usize::from(u16::from_le_bytes(
                memory.0[0x3002..0x3004].try_into().unwrap(),
            ));
            assert!((1..=QUEUE_SERVICE_BUDGET).contains(&used));
            assert!(used < count);
            assert!(device.has_pending_work());
            for _ in 0..=count {
                device.service_pending_work(&mut memory).unwrap();
                if !device.has_pending_work() {
                    break;
                }
            }
            assert!(!device.has_pending_work());
            assert_eq!(
                usize::from(u16::from_le_bytes(
                    memory.0[0x3002..0x3004].try_into().unwrap()
                )),
                count
            );
            for i in 0..count {
                assert_eq!(
                    u32::from_le_bytes(
                        memory.0[0x3004 + i * 8..0x3008 + i * 8].try_into().unwrap()
                    ),
                    u32::try_from(i).unwrap()
                );
            }
        }
    }

    fn request(opcode: u32, node: u64, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let length = u32::try_from(IN_HEADER + body.len()).unwrap();
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&opcode.to_le_bytes());
        bytes.extend_from_slice(&7_u64.to_le_bytes());
        bytes.extend_from_slice(&node.to_le_bytes());
        bytes.resize(IN_HEADER, 0);
        bytes.extend_from_slice(body);
        bytes
    }

    fn call(server: &mut FuseServer, opcode: u32, node: u64, body: &[u8]) -> Reply {
        let out = server.handle(&request(opcode, node, body)).expect("reply");
        let error = i32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!(
            u32::from_le_bytes(out[0..4].try_into().unwrap()) as usize,
            out.len()
        );
        if error == 0 {
            Ok(out[OUT_HEADER..].to_vec())
        } else {
            Err(-error)
        }
    }

    fn name(value: &str) -> Vec<u8> {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        bytes
    }

    fn u64_at(bytes: &[u8], offset: usize) -> u64 {
        u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
    }

    fn create(server: &mut FuseServer, parent: u64, file: &str) -> (u64, u64) {
        let mut body = Vec::new();
        for value in [LINUX_O_RDWR, 0o644, 0o022, 0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&name(file));
        let out = call(server, CREATE, parent, &body).unwrap();
        (u64_at(&out, 0), u64_at(&out, 128))
    }

    fn io_body(handle: u64, offset: u64, size: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&handle.to_le_bytes());
        body.extend_from_slice(&offset.to_le_bytes());
        body.extend_from_slice(&size.to_le_bytes());
        body.resize(40, 0);
        body
    }

    /// A server with one share named `s`; returns its node and Mac folder.
    fn server(read_only: bool) -> (tempfile::TempDir, FuseServer, u64, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap().join("share");
        fs::create_dir(&root).unwrap();
        let mut server = FuseServer::new();
        server.set_shares(BTreeMap::from([(
            OsString::from("s"),
            Share::open(root.clone(), read_only).unwrap(),
        )]));
        let share = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name("s")).unwrap(),
            0,
        );
        (directory, server, share, root)
    }

    fn quota_server(bytes: u64, entries: usize) -> (tempfile::TempDir, FuseServer, u64, PathBuf) {
        let (directory, mut server, _, root) = server(false);
        server.set_shares(BTreeMap::from([(
            OsString::from(limen_core::GAME_LOGS_SHARE),
            Share::open(root.clone(), false).unwrap(),
        )]));
        server
            .quotas
            .get_mut(OsStr::new(limen_core::GAME_LOGS_SHARE))
            .unwrap()
            .limits = quota::Limits {
            bytes,
            entries,
            reserve: 0,
        };
        let share = u64_at(
            &call(
                &mut server,
                LOOKUP,
                ROOT_NODE,
                &name(limen_core::GAME_LOGS_SHARE),
            )
            .unwrap(),
            0,
        );
        (directory, server, share, root)
    }

    fn create_body(file: &str) -> Vec<u8> {
        let mut body = Vec::new();
        for value in [LINUX_O_RDWR, 0o644, 0o022, 0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&name(file));
        body
    }

    fn write_bytes(
        server: &mut FuseServer,
        node: u64,
        handle: u64,
        offset: u64,
        data: &[u8],
    ) -> Reply {
        let mut body = io_body(handle, offset, data.len().try_into().unwrap());
        body.extend_from_slice(data);
        call(server, WRITE, node, &body)
    }

    fn truncate_body(handle: Option<u64>, size: u64) -> Vec<u8> {
        let flags = FATTR_SIZE | if handle.is_some() { FATTR_FH } else { 0 };
        let mut body = flags.to_le_bytes().to_vec();
        body.extend_from_slice(&0_u32.to_le_bytes());
        body.extend_from_slice(&handle.unwrap_or(0).to_le_bytes());
        body.extend_from_slice(&size.to_le_bytes());
        body.resize(88, 0);
        body
    }

    #[test]
    fn live_node_and_handle_caps_recover_after_forget_and_release() {
        let (_directory, mut server, share, root) = server(false);
        assert!(server.quotas.is_empty());
        fs::write(root.join("a"), b"a").unwrap();
        fs::write(root.join("b"), b"b").unwrap();
        server.limits.nodes = 3; // root, share and one file
        server.limits.handles = 1;
        let first = u64_at(&call(&mut server, LOOKUP, share, &name("a")).unwrap(), 0);
        assert_eq!(call(&mut server, LOOKUP, share, &name("b")), Err(ENOMEM));
        assert_eq!(
            call(&mut server, CREATE, share, &create_body("new")),
            Err(ENOMEM)
        );
        assert!(!root.join("new").exists());
        assert!(
            server
                .handle(&request(FORGET, first, &1_u64.to_le_bytes()))
                .is_none()
        );
        let second = u64_at(&call(&mut server, LOOKUP, share, &name("b")).unwrap(), 0);
        let handle = u64_at(
            &call(&mut server, OPEN, second, &0_u32.to_le_bytes()).unwrap(),
            0,
        );
        assert_eq!(
            call(&mut server, OPEN, second, &0_u32.to_le_bytes()),
            Err(EMFILE)
        );
        assert_eq!(
            call(&mut server, CREATE, share, &create_body("new")),
            Err(EMFILE)
        );
        assert!(!root.join("new").exists());
        call(&mut server, RELEASE, second, &handle.to_le_bytes()).unwrap();
        let directory = u64_at(&call(&mut server, OPENDIR, share, &[]).unwrap(), 0);
        assert_eq!(
            call(&mut server, OPEN, second, &0_u32.to_le_bytes()),
            Err(EMFILE)
        );
        call(&mut server, RELEASEDIR, share, &directory.to_le_bytes()).unwrap();
        assert!(call(&mut server, OPEN, second, &0_u32.to_le_bytes()).is_ok());
    }

    #[test]
    fn directory_budget_is_aggregate_and_released_on_close_or_revocation() {
        let (_directory, mut server, share, root) = server(false);
        fs::write(root.join("a"), b"").unwrap();
        let listing_bytes = 3 * std::mem::size_of::<DirectoryEntry>() + 4;
        server.limits.directory_bytes = listing_bytes * 2 - 1;
        let handle = u64_at(&call(&mut server, OPENDIR, share, &[]).unwrap(), 0);
        assert_eq!(server.directory_bytes, listing_bytes);
        assert_eq!(call(&mut server, OPENDIR, share, &[]), Err(ENOMEM));
        assert_eq!(server.directory_bytes, listing_bytes);
        assert_eq!(server.handles.len(), 1);
        call(&mut server, RELEASEDIR, share, &handle.to_le_bytes()).unwrap();
        assert_eq!(server.directory_bytes, 0);
        assert!(call(&mut server, OPENDIR, share, &[]).is_ok());
        server.set_shares(BTreeMap::new());
        assert_eq!(server.directory_bytes, 0);
        assert!(server.handles.is_empty());
    }

    #[test]
    fn aggregate_quota_covers_writes_and_both_truncate_paths() {
        let (_directory, mut server, share, root) = quota_server(8, 8);
        let (a, ah) = create(&mut server, share, "a");
        let (b, bh) = create(&mut server, share, "b");
        write_bytes(&mut server, a, ah, 0, b"12345").unwrap();
        write_bytes(&mut server, b, bh, 0, b"678").unwrap();
        assert_eq!(write_bytes(&mut server, b, bh, 3, b"9"), Err(ENOSPC));
        call(&mut server, SETATTR, a, &truncate_body(None, 4)).unwrap();
        write_bytes(&mut server, b, bh, 3, b"9").unwrap();
        assert_eq!(
            call(&mut server, SETATTR, b, &truncate_body(Some(bh), 5)),
            Err(ENOSPC)
        );
        call(&mut server, SETATTR, b, &truncate_body(Some(bh), 2)).unwrap();
        write_bytes(&mut server, a, ah, 4, b"ab").unwrap();
        assert_eq!(fs::read(root.join("a")).unwrap(), b"1234ab");
        assert_eq!(fs::read(root.join("b")).unwrap(), b"67");
    }

    #[test]
    fn handle_truncate_uses_the_handle_owner_quota() {
        let (directory, mut server, share, root) = quota_server(4, 8);
        let (node, handle) = create(&mut server, share, "log");
        write_bytes(&mut server, node, handle, 0, b"full").unwrap();
        let ordinary = fs::canonicalize(directory.path()).unwrap().join("ordinary");
        fs::create_dir(&ordinary).unwrap();
        let mut shares = server.shares.clone();
        shares.insert(
            OsString::from("ordinary"),
            Share::open(ordinary.clone(), false).unwrap(),
        );
        server.set_shares(shares);
        let other_share = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name("ordinary")).unwrap(),
            0,
        );
        let (other_node, _) = create(&mut server, other_share, "save");
        assert_eq!(
            call(
                &mut server,
                SETATTR,
                other_node,
                &truncate_body(Some(handle), 5)
            ),
            Err(ENOSPC)
        );
        assert_eq!(fs::read(root.join("log")).unwrap(), b"full");
        assert_eq!(fs::metadata(ordinary.join("save")).unwrap().len(), 0);
        assert_eq!(
            call(
                &mut server,
                SETATTR,
                node,
                &truncate_body(Some(u64::MAX), 0)
            ),
            Err(EBADF)
        );
    }

    #[test]
    fn unlinked_files_keep_their_charge_until_release_or_device_reset() {
        let (_directory, mut server, share, _root) = quota_server(4, 8);
        let (a, ah) = create(&mut server, share, "a");
        write_bytes(&mut server, a, ah, 0, b"full").unwrap();
        call(&mut server, UNLINK, share, &name("a")).unwrap();
        let (b, bh) = create(&mut server, share, "b");
        assert_eq!(write_bytes(&mut server, b, bh, 0, b"x"), Err(ENOSPC));
        call(&mut server, RELEASE, a, &ah.to_le_bytes()).unwrap();
        write_bytes(&mut server, b, bh, 0, b"next").unwrap();
        call(&mut server, UNLINK, share, &name("b")).unwrap();
        server.reset();
        assert!(server.handles.is_empty());
        let share = u64_at(
            &call(
                &mut server,
                LOOKUP,
                ROOT_NODE,
                &name(limen_core::GAME_LOGS_SHARE),
            )
            .unwrap(),
            0,
        );
        let (c, ch) = create(&mut server, share, "c");
        write_bytes(&mut server, c, ch, 0, b"last").unwrap();
    }

    #[test]
    fn hard_links_and_rename_replacement_keep_live_inode_charges() {
        let (_directory, mut server, share, root) = quota_server(8, 3);
        let (a, ah) = create(&mut server, share, "a");
        let (b, bh) = create(&mut server, share, "b");
        write_bytes(&mut server, a, ah, 0, b"1234").unwrap();
        write_bytes(&mut server, b, bh, 0, b"5678").unwrap();
        let mut link = a.to_le_bytes().to_vec();
        link.extend_from_slice(&name("alias"));
        call(&mut server, LINK, share, &link).unwrap();
        let rename = |old: &str, new: &str| {
            let mut body = share.to_le_bytes().to_vec();
            body.extend_from_slice(&name(old));
            body.extend_from_slice(&name(new));
            body
        };
        call(&mut server, RENAME, share, &rename("a", "alias")).unwrap();
        assert!(root.join("a").exists() && root.join("alias").exists());
        assert_eq!(
            call(&mut server, CREATE, share, &create_body("c")),
            Err(ENOSPC)
        );
        call(&mut server, RENAME, share, &rename("a", "b")).unwrap();
        assert_eq!(write_bytes(&mut server, a, ah, 4, b"x"), Err(ENOSPC));
        call(&mut server, RELEASE, b, &bh.to_le_bytes()).unwrap();
        write_bytes(&mut server, a, ah, 4, b"abcd").unwrap();
        call(&mut server, UNLINK, share, &name("alias")).unwrap();
        call(&mut server, UNLINK, share, &name("b")).unwrap();
        let (c, ch) = create(&mut server, share, "c");
        assert_eq!(write_bytes(&mut server, c, ch, 0, b"x"), Err(ENOSPC));
        call(&mut server, RELEASE, a, &ah.to_le_bytes()).unwrap();
        write_bytes(&mut server, c, ch, 0, b"12345678").unwrap();
    }

    #[test]
    fn entry_quota_covers_directories_symlinks_and_regular_creation() {
        let (_directory, mut server, share, root) = quota_server(100, 2);
        let mkdir = |file: &str| {
            let mut body = 0o755_u32.to_le_bytes().to_vec();
            body.extend_from_slice(&0_u32.to_le_bytes());
            body.extend_from_slice(&name(file));
            body
        };
        call(&mut server, MKDIR, share, &mkdir("cache")).unwrap();
        let mut symlink = name("pointer");
        symlink.extend_from_slice(&name("cache"));
        call(&mut server, SYMLINK, share, &symlink).unwrap();
        assert_eq!(
            call(&mut server, CREATE, share, &create_body("file")),
            Err(ENOSPC)
        );
        assert_eq!(
            call(&mut server, MKDIR, share, &mkdir("extra")),
            Err(ENOSPC)
        );
        let mut regular = (S_IFREG | 0o644).to_le_bytes().to_vec();
        regular.resize(16, 0);
        regular.extend_from_slice(&name("regular"));
        assert_eq!(call(&mut server, MKNOD, share, &regular), Err(ENOSPC));
        call(&mut server, UNLINK, share, &name("pointer")).unwrap();
        create(&mut server, share, "file");
        assert!(root.join("file").exists());
        assert!(!root.join("regular").exists());
    }

    fn create_body_with_flags(flags: u32, filename: &str) -> Vec<u8> {
        let mut body = Vec::new();
        for value in [flags, 0o644, 0o022, 0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&name(filename));
        body
    }

    fn assert_regular_file_behavior(server: &mut FuseServer, share: u64, root: &Path) {
        let (node, handle) = create(server, share, "ordinary");
        let flags = rustix::fs::fcntl_getfl(server.file_handle(handle).unwrap()).unwrap();
        assert!(!flags.contains(OFlags::NONBLOCK));
        let mut write = io_body(handle, 0, 4);
        write.extend_from_slice(b"data");
        call(server, WRITE, node, &write).unwrap();
        let opened = call(server, OPEN, node, &0_u32.to_le_bytes()).unwrap();
        assert_eq!(
            call(server, READ, node, &io_body(u64_at(&opened, 0), 0, 4)).unwrap(),
            b"data",
        );
        std::os::unix::fs::symlink("ordinary", root.join("link")).unwrap();
        let link = u64_at(&call(server, LOOKUP, share, &name("link")).unwrap(), 0);
        assert_eq!(call(server, OPEN, link, &0_u32.to_le_bytes()), Err(40));
        assert_eq!(
            call(
                server,
                CREATE,
                share,
                &create_body_with_flags(LINUX_O_RDWR | LINUX_O_TRUNC, "link")
            ),
            Err(40)
        );
        assert_eq!(fs::read(root.join("ordinary")).unwrap(), b"data");

        call(
            server,
            CREATE,
            share,
            &create_body_with_flags(LINUX_O_RDWR | LINUX_O_TRUNC, "ordinary"),
        )
        .unwrap();
        assert_eq!(fs::metadata(root.join("ordinary")).unwrap().len(), 0);
        fs::create_dir(root.join("directory")).unwrap();
        let directory = u64_at(&call(server, LOOKUP, share, &name("directory")).unwrap(), 0);
        assert_eq!(list(server, directory), [".", ".."]);
        let mut body = vec![0; 88];
        body[0..4].copy_from_slice(&FATTR_MTIME.to_le_bytes());
        call(server, SETATTR, directory, &body).unwrap();
        assert_eq!(
            fs::metadata(root.join("directory"))
                .unwrap()
                .modified()
                .unwrap(),
            UNIX_EPOCH
        );
    }

    #[test]
    fn special_file_opens_return_promptly_without_changing_regular_file_behavior() {
        let (_directory, mut server, share, root) = server(false);
        let fifo = root.join("pipe");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let _socket = std::os::unix::net::UnixListener::bind(root.join("socket")).unwrap();
        let (completed, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for filename in ["pipe", "socket"] {
                let node = u64_at(
                    &call(&mut server, LOOKUP, share, &name(filename)).unwrap(),
                    0,
                );
                let handles = server.handles.len();
                for flags in [
                    0,
                    LINUX_O_WRONLY,
                    LINUX_O_RDWR,
                    LINUX_O_RDWR | LINUX_O_TRUNC,
                ] {
                    assert_eq!(
                        call(&mut server, OPEN, node, &flags.to_le_bytes()),
                        Err(ENXIO)
                    );
                    assert_eq!(
                        call(
                            &mut server,
                            CREATE,
                            share,
                            &create_body_with_flags(flags, filename)
                        ),
                        Err(ENXIO)
                    );
                }
                for flag in [FATTR_SIZE, FATTR_MTIME] {
                    let mut body = vec![0; 88];
                    body[0..4].copy_from_slice(&flag.to_le_bytes());
                    assert_eq!(call(&mut server, SETATTR, node, &body), Err(ENXIO));
                }
                assert_eq!(server.handles.len(), handles);
            }

            assert_regular_file_behavior(&mut server, share, &root);
            completed.send(()).unwrap();
        });
        let result = completion.recv_timeout(Duration::from_secs(2));
        // A regression must fail without abandoning a thread stuck in FIFO open.
        // Only on failure, open an owned peer and keep it alive until reaping.
        let _rescue_peer = if matches!(result, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
            Some(rustix::fs::open(&fifo, OFlags::RDWR | OFlags::NONBLOCK, Mode::empty()).unwrap())
        } else {
            None
        };
        worker.join().unwrap();
        assert!(
            result.is_ok(),
            "special-file request blocked with no FIFO peer"
        );
    }

    fn timestamp_setattr_body(valid: u32, seconds: i64, nanos: u32) -> Vec<u8> {
        let mut body = vec![0; 88];
        body[0..4].copy_from_slice(&valid.to_le_bytes());
        body[32..40].copy_from_slice(&seconds.to_le_bytes());
        body[40..48].copy_from_slice(&seconds.to_le_bytes());
        body[56..60].copy_from_slice(&nanos.to_le_bytes());
        body[60..64].copy_from_slice(&nanos.to_le_bytes());
        body[68..72].copy_from_slice(&0o777_u32.to_le_bytes());
        body
    }

    fn assert_timestamp_flags(
        server: &mut FuseServer,
        node: u64,
        host: &Path,
        unchanged: &fs::Metadata,
    ) {
        // An omitted field is not validated or written, and NOW ignores its payload.
        call(
            server,
            SETATTR,
            node,
            &timestamp_setattr_body(0, i64::MIN, u32::MAX),
        )
        .unwrap();
        assert_eq!(
            fs::metadata(host).unwrap().modified().unwrap(),
            unchanged.modified().unwrap()
        );
        for (flag, now) in [
            (FATTR_ATIME, FATTR_ATIME_NOW),
            (FATTR_MTIME, FATTR_MTIME_NOW),
        ] {
            let previous = fs::metadata(host).unwrap();
            let before = SystemTime::now();
            call(
                server,
                SETATTR,
                node,
                &timestamp_setattr_body(flag | now, i64::MIN, u32::MAX),
            )
            .unwrap();
            let after = SystemTime::now();
            let metadata = fs::metadata(host).unwrap();
            let (changed, omitted) = if flag == FATTR_ATIME {
                (metadata.accessed().unwrap(), metadata.modified().unwrap())
            } else {
                (metadata.modified().unwrap(), metadata.accessed().unwrap())
            };
            assert!(changed >= before && changed <= after);
            assert_eq!(
                omitted,
                if flag == FATTR_ATIME {
                    previous.modified().unwrap()
                } else {
                    previous.accessed().unwrap()
                }
            );
        }
    }

    fn assert_timestamp_endpoints(server: &mut FuseServer, node: u64, root: &Path, host: &Path) {
        // Signed endpoints must not overflow while converting. A filesystem may
        // clamp or reject dates beyond its own range; forward its real errno.
        let control = File::create(root.join("timestamp-control")).unwrap();
        for (seconds, nanos, expected) in [
            (
                i64::MIN,
                0,
                UNIX_EPOCH.checked_sub(Duration::from_secs(1_u64 << 63)),
            ),
            (
                i64::MIN,
                999_999_999,
                UNIX_EPOCH.checked_sub(Duration::new((1_u64 << 63) - 1, 1)),
            ),
            (
                i64::MAX,
                0,
                UNIX_EPOCH.checked_add(Duration::from_secs((1_u64 << 63) - 1)),
            ),
            (
                i64::MAX,
                999_999_999,
                UNIX_EPOCH.checked_add(Duration::new((1_u64 << 63) - 1, 999_999_999)),
            ),
        ] {
            let wire_seconds = u64::from_ne_bytes(seconds.to_ne_bytes());
            assert_eq!(
                fuse_timestamp(wire_seconds, nanos, false),
                expected.ok_or(EOVERFLOW)
            );
            let expected_result = expected.ok_or(EOVERFLOW).and_then(|time| {
                control
                    .set_times(fs::FileTimes::new().set_modified(time))
                    .map_err(|error| errno(&error))
            });
            assert_eq!(
                call(
                    server,
                    SETATTR,
                    node,
                    &timestamp_setattr_body(FATTR_MTIME, seconds, nanos)
                )
                .map(|_| ()),
                expected_result,
            );
            if expected_result.is_ok() {
                assert_eq!(
                    fs::metadata(host).unwrap().modified().unwrap(),
                    control.metadata().unwrap().modified().unwrap(),
                );
            }
        }
    }

    #[test]
    fn setattr_timestamps_preserve_signed_values_flags_and_reject_invalid_fields() {
        let (_directory, mut server, share, root) = server(false);
        let (node, _) = create(&mut server, share, "timestamps");
        let host = root.join("timestamps");
        fs::write(&host, b"unchanged").unwrap();
        for (seconds, nanos, expected) in [
            (0, 0, UNIX_EPOCH),
            (
                1_000_000_000,
                999_999_999,
                UNIX_EPOCH + Duration::new(1_000_000_000, 999_999_999),
            ),
            (-1, 0, UNIX_EPOCH - Duration::from_secs(1)),
            (-1, 250_000_000, UNIX_EPOCH - Duration::from_millis(750)),
            (
                -31_536_000,
                125_000_000,
                UNIX_EPOCH - Duration::new(31_535_999, 875_000_000),
            ),
        ] {
            let out = call(
                &mut server,
                SETATTR,
                node,
                &timestamp_setattr_body(FATTR_ATIME | FATTR_MTIME, seconds, nanos),
            )
            .unwrap();
            let metadata = fs::metadata(&host).unwrap();
            assert_eq!(metadata.accessed().unwrap(), expected);
            assert_eq!(metadata.modified().unwrap(), expected);
            for offset in [40, 48] {
                assert_eq!(
                    u64_at(&out, offset),
                    u64::from_ne_bytes(seconds.to_ne_bytes())
                );
            }
            for offset in [64, 68] {
                assert_eq!(
                    u32::from_le_bytes(out[offset..offset + 4].try_into().unwrap()),
                    nanos
                );
            }
        }

        let unchanged = fs::metadata(&host).unwrap();
        for flag in [FATTR_ATIME, FATTR_MTIME] {
            for (seconds, nanos) in [
                (-1, 1_000_000_000),
                (i64::MAX, 1_000_000_000),
                (i64::MIN, u32::MAX),
                (-1, u32::MAX),
            ] {
                assert_eq!(
                    call(
                        &mut server,
                        SETATTR,
                        node,
                        &timestamp_setattr_body(flag | FATTR_SIZE | FATTR_MODE, seconds, nanos)
                    ),
                    Err(EINVAL),
                );
                let metadata = fs::metadata(&host).unwrap();
                assert_eq!(metadata.len(), unchanged.len());
                assert_eq!(metadata.mode(), unchanged.mode());
                assert_eq!(metadata.accessed().unwrap(), unchanged.accessed().unwrap());
                assert_eq!(metadata.modified().unwrap(), unchanged.modified().unwrap());
            }
        }
        assert_timestamp_flags(&mut server, node, &host, &unchanged);

        assert_timestamp_endpoints(&mut server, node, &root, &host);
    }

    #[test]
    fn diagnostic_share_caps_writes_and_both_truncate_paths_without_limiting_user_shares() {
        let (_directory, mut server, _, root) = server(false);
        let ordinary = server.shares[OsStr::new("s")].clone();
        let logs = limen_core::GAME_LOGS_SHARE;
        server.set_shares(BTreeMap::from([
            (OsString::from("s"), ordinary.clone()),
            (OsString::from(logs), ordinary),
        ]));
        let log_share = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name(logs)).unwrap(),
            0,
        );
        server
            .quotas
            .get_mut(OsStr::new(logs))
            .unwrap()
            .limits
            .reserve = 0;
        let (node, handle) = create(&mut server, log_share, "steam-123.log");
        let limit = SharedFolder::file_size_limit(logs).unwrap();
        let mut write = io_body(handle, limit - 1, 1);
        write.push(b'x');
        assert!(call(&mut server, WRITE, node, &write).is_ok());
        let mut write = io_body(handle, limit, 1);
        write.push(b'y');
        assert_eq!(call(&mut server, WRITE, node, &write), Err(EFBIG));
        assert_eq!(
            fs::metadata(root.join("steam-123.log")).unwrap().len(),
            limit
        );
        for flags in [FATTR_SIZE, FATTR_SIZE | FATTR_FH] {
            let mut body = flags.to_le_bytes().to_vec();
            body.extend_from_slice(&0_u32.to_le_bytes());
            body.extend_from_slice(&handle.to_le_bytes());
            body.extend_from_slice(&(limit + 1).to_le_bytes());
            body.resize(88, 0);
            assert_eq!(call(&mut server, SETATTR, node, &body), Err(EFBIG));
            body[16..24].copy_from_slice(&0_u64.to_le_bytes());
            assert!(call(&mut server, SETATTR, node, &body).is_ok());
        }
        let ordinary_share = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name("s")).unwrap(),
            0,
        );
        let (ordinary_node, ordinary_handle) = create(&mut server, ordinary_share, "save.dat");
        let mut write = io_body(ordinary_handle, limit + 1, 1);
        write.push(b'z');
        assert!(call(&mut server, WRITE, ordinary_node, &write).is_ok());
    }

    #[test]
    fn negotiates_init_within_the_guest_version() {
        let (_directory, mut server, _share, _root) = server(false);
        let mut body = Vec::new();
        for value in [
            7_u32,
            44,
            128 * 1024,
            FUSE_ASYNC_READ | FUSE_MAX_PAGES | (1 << 30),
        ] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.resize(64, 0);
        let out = call(&mut server, INIT, 0, &body).unwrap();
        assert_eq!(out.len(), 64);
        assert_eq!(u32::from_le_bytes(out[0..4].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), 31);
        assert_eq!(
            u32::from_le_bytes(out[12..16].try_into().unwrap()),
            FUSE_ASYNC_READ | FUSE_MAX_PAGES
        );
    }

    #[test]
    fn creates_writes_reads_and_lists_files() {
        let (_directory, mut server, share, root) = server(false);
        let (node, handle) = create(&mut server, share, "save.dat");
        let mut write = io_body(handle, 0, 5);
        write.extend_from_slice(b"hello");
        let out = call(&mut server, WRITE, node, &write).unwrap();
        assert_eq!(u32::from_le_bytes(out[0..4].try_into().unwrap()), 5);
        assert_eq!(
            call(&mut server, READ, node, &io_body(handle, 1, 64)).unwrap(),
            b"ello"
        );
        assert_eq!(fs::read(root.join("save.dat")).unwrap(), b"hello");

        let mut mkdir = Vec::new();
        mkdir.extend_from_slice(&0o755_u32.to_le_bytes());
        mkdir.extend_from_slice(&0o022_u32.to_le_bytes());
        mkdir.extend_from_slice(&name("Saves"));
        call(&mut server, MKDIR, share, &mkdir).unwrap();

        let opened = call(&mut server, OPENDIR, share, &[0; 8]).unwrap();
        let listing = call(
            &mut server,
            READDIR,
            share,
            &io_body(u64_at(&opened, 0), 0, 4096),
        )
        .unwrap();
        let mut names = Vec::new();
        let mut offset = 0;
        while offset < listing.len() {
            let length = u32::from_le_bytes(listing[offset + 16..offset + 20].try_into().unwrap());
            names.push(
                String::from_utf8(listing[offset + 24..offset + 24 + length as usize].to_vec())
                    .unwrap(),
            );
            offset += (24 + length as usize).next_multiple_of(8);
        }
        names.sort();
        assert_eq!(names, [".", "..", "Saves", "save.dat"]);
        // Resuming after the last entry returns nothing more.
        assert!(
            call(
                &mut server,
                READDIR,
                share,
                &io_body(u64_at(&opened, 0), 4, 4096)
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn rename_moves_nodes_beneath_the_renamed_directory() {
        let (_directory, mut server, share, root) = server(false);
        fs::create_dir_all(root.join("game/data")).unwrap();
        fs::write(root.join("game/data/level.pak"), b"pak").unwrap();
        let game = u64_at(&call(&mut server, LOOKUP, share, &name("game")).unwrap(), 0);
        let data = u64_at(&call(&mut server, LOOKUP, game, &name("data")).unwrap(), 0);
        let level = u64_at(
            &call(&mut server, LOOKUP, data, &name("level.pak")).unwrap(),
            0,
        );

        let mut rename = share.to_le_bytes().to_vec();
        rename.extend_from_slice(&name("game"));
        rename.extend_from_slice(&name("renamed"));
        call(&mut server, RENAME, share, &rename).unwrap();

        let attr = call(&mut server, GETATTR, level, &[0; 16]).unwrap();
        assert_eq!(u64_at(&attr, 16 + 8), 3, "size of the moved file");
        assert_eq!(
            server.nodes[&level].path,
            Path::new("s/renamed/data/level.pak")
        );
    }

    #[test]
    fn refuses_to_follow_symlinks_out_of_the_share() {
        let (directory, mut server, share, _root) = server(false);
        let outside = fs::canonicalize(directory.path()).unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret"), b"x").unwrap();

        let mut symlink = name("escape");
        symlink.extend_from_slice(&name(outside.to_str().unwrap()));
        let link = u64_at(&call(&mut server, SYMLINK, share, &symlink).unwrap(), 0);
        assert_eq!(
            call(&mut server, READLINK, link, &[]).unwrap(),
            outside.as_os_str().as_bytes()
        );
        // Neither a lookup through the link nor opening it reaches the target.
        assert_eq!(call(&mut server, LOOKUP, link, &name("secret")), Err(40));
        assert_eq!(call(&mut server, OPEN, link, &[0; 8]), Err(40));
        assert_eq!(call(&mut server, OPENDIR, link, &[0; 8]), Err(40));
        for bad in ["..", ".", "a/b"] {
            assert_eq!(call(&mut server, LOOKUP, share, &name(bad)), Err(EINVAL));
        }
    }

    #[test]
    fn a_replaced_parent_directory_cannot_redirect_a_stale_node() {
        let (directory, mut server, share, root) = server(false);
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/file"), b"x").unwrap();
        let dir = u64_at(&call(&mut server, LOOKUP, share, &name("dir")).unwrap(), 0);
        let file = u64_at(&call(&mut server, LOOKUP, dir, &name("file")).unwrap(), 0);
        // The host side swaps the directory for a symlink to elsewhere.
        let outside = fs::canonicalize(directory.path()).unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), b"secret").unwrap();
        fs::rename(root.join("dir"), root.join("old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();
        assert_eq!(call(&mut server, GETATTR, file, &[0; 16]), Err(40));
        assert_eq!(call(&mut server, OPEN, file, &[0; 8]), Err(40));
    }

    #[test]
    fn metadata_changes_through_a_swapped_parent_never_reach_outside() {
        let (directory, mut server, share, root) = server(false);
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/victim"), b"x").unwrap();
        let dir = u64_at(&call(&mut server, LOOKUP, share, &name("dir")).unwrap(), 0);
        let victim = u64_at(&call(&mut server, LOOKUP, dir, &name("victim")).unwrap(), 0);
        let source = create(&mut server, share, "source").0;
        // A host tool replaces the directory with a symlink to elsewhere after
        // the guest looked it up. A path re-resolved by name would now act on
        // `outside`; every operation must fail with ELOOP instead.
        let outside = fs::canonicalize(directory.path()).unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("victim"), b"keep").unwrap();
        fs::rename(root.join("dir"), root.join("old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();

        let mut mkdir = 0o755_u32.to_le_bytes().to_vec();
        mkdir.extend_from_slice(&0_u32.to_le_bytes());
        mkdir.extend_from_slice(&name("made"));
        let mut symlink = name("made-link");
        symlink.extend_from_slice(&name("anywhere"));
        let mut link = source.to_le_bytes().to_vec();
        link.extend_from_slice(&name("made-hard"));
        let mut rename_in = dir.to_le_bytes().to_vec();
        rename_in.extend_from_slice(&name("source"));
        rename_in.extend_from_slice(&name("moved"));
        let mut rename_out = share.to_le_bytes().to_vec();
        rename_out.extend_from_slice(&name("victim"));
        rename_out.extend_from_slice(&name("taken"));
        let mut chmod = vec![0; 88];
        chmod[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        chmod[68..72].copy_from_slice(&0o777_u32.to_le_bytes());
        for (opcode, node, body) in [
            (MKDIR, dir, mkdir),
            (SYMLINK, dir, symlink),
            (LINK, dir, link),
            (CREATE, dir, create_body("made-file")),
            (UNLINK, dir, name("victim")),
            (RENAME, share, rename_in),
            (RENAME, dir, rename_out),
            (SETATTR, victim, chmod),
            (SETATTR, victim, truncate_body(None, 0)),
            (GETATTR, victim, vec![0; 16]),
            (READLINK, victim, Vec::new()),
            (OPENDIR, dir, vec![0; 8]),
        ] {
            assert_eq!(
                call(&mut server, opcode, node, &body),
                Err(40),
                "opcode {opcode}"
            );
        }
        let names: Vec<_> = fs::read_dir(&outside)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [OsString::from("victim")]);
        assert_eq!(fs::read(outside.join("victim")).unwrap(), b"keep");
        assert_eq!(
            fs::metadata(outside.join("victim")).unwrap().mode() & 0o777,
            fs::metadata(root.join("source")).unwrap().mode() & 0o777
        );
        assert!(root.join("source").exists());
    }

    #[test]
    fn a_parent_swapped_after_resolution_cannot_redirect_the_operation() {
        // The window the review describes: the parent is checked, then a host
        // tool swaps it for a symlink before the operation runs. The resolved
        // target holds the parent descriptor, so the operation still lands in
        // the directory that was checked (now `old`), never in `outside`.
        let (directory, server, _share, root) = server(false);
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/victim"), b"x").unwrap();
        fs::write(root.join("dir/doomed"), b"x").unwrap();
        let outside = fs::canonicalize(directory.path()).unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        for file in ["victim", "doomed"] {
            fs::write(outside.join(file), b"keep").unwrap();
        }
        let victim = server.host_path(Path::new("s/dir/victim")).unwrap();
        let doomed = server.host_path(Path::new("s/dir/doomed")).unwrap();
        let renamed = server.host_path(Path::new("s/dir/renamed")).unwrap();
        let made = server.host_path(Path::new("s/dir/made")).unwrap();
        fs::rename(root.join("dir"), root.join("old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();
        assert!(
            root.join("dir/victim")
                .canonicalize()
                .unwrap()
                .starts_with(&outside),
            "fixture: the old host path now names the outside file"
        );

        chmod_no_follow(&victim, 0o600).unwrap();
        rustix::fs::unlinkat(&doomed.dir, &doomed.name, AtFlags::empty()).unwrap();
        rename_at(&victim, &renamed, true).unwrap();
        rustix::fs::mkdirat(&made.dir, &made.name, raw_mode(0o755)).unwrap();

        assert_eq!(fs::read(outside.join("victim")).unwrap(), b"keep");
        assert_eq!(fs::read(outside.join("doomed")).unwrap(), b"keep");
        assert!(!outside.join("renamed").exists() && !outside.join("made").exists());
        assert_eq!(
            fs::metadata(root.join("old/renamed")).unwrap().mode() & 0o777,
            0o600
        );
        assert!(!root.join("old/doomed").exists());
        assert!(root.join("old/made").is_dir());
    }

    #[test]
    fn a_replaced_share_root_is_detected_and_revoked_like_a_repointed_share() {
        let (directory, mut server, share, root) = server(false);
        fs::write(root.join("kept"), b"old").unwrap();
        let (file, handle) = create(&mut server, share, "open.dat");
        assert_eq!(server.moved_share(), None);
        // Renaming the root on the Mac keeps serving the pinned folder...
        let moved = fs::canonicalize(directory.path()).unwrap().join("moved");
        fs::rename(&root, &moved).unwrap();
        assert!(call(&mut server, LOOKUP, share, &name("kept")).is_ok());
        // ...until the path names a different directory, which is detected
        // and resolved again like repointing the share in Settings.
        fs::create_dir(&root).unwrap();
        fs::write(root.join("new"), b"new").unwrap();
        assert_eq!(server.moved_share(), Some(OsString::from("s")));
        let (shares, problems) = resolve_shares(&[SharedFolder {
            name: "s".into(),
            path: root.clone(),
            read_only: false,
        }]);
        assert!(problems.is_empty());
        server.set_shares(shares);
        assert_eq!(server.moved_share(), None);
        assert_eq!(call(&mut server, GETATTR, file, &[0; 16]), Err(ENOENT));
        let mut write = io_body(handle, 0, 1);
        write.push(b'x');
        assert_eq!(call(&mut server, WRITE, share, &write), Err(EBADF));
        let share = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name("s")).unwrap(),
            0,
        );
        assert_eq!(list(&mut server, share), [".", "..", "new"]);
        assert!(fs::read(moved.join("open.dat")).unwrap().is_empty());
    }

    #[test]
    fn exclusive_rename_refuses_an_existing_name() {
        let (_directory, mut server, share, root) = server(false);
        create(&mut server, share, "a");
        create(&mut server, share, "b");
        let mut rename = share.to_le_bytes().to_vec();
        rename.extend_from_slice(&RENAME_NOREPLACE.to_le_bytes());
        rename.extend_from_slice(&0_u32.to_le_bytes());
        rename.extend_from_slice(&name("a"));
        rename.extend_from_slice(&name("b"));
        assert_eq!(call(&mut server, RENAME2, share, &rename), Err(EEXIST));
        assert!(root.join("a").exists() && root.join("b").exists());
        let mut rename = share.to_le_bytes().to_vec();
        rename.extend_from_slice(&RENAME_NOREPLACE.to_le_bytes());
        rename.extend_from_slice(&0_u32.to_le_bytes());
        rename.extend_from_slice(&name("a"));
        rename.extend_from_slice(&name("c"));
        assert!(call(&mut server, RENAME2, share, &rename).is_ok());
        assert!(!root.join("a").exists() && root.join("c").exists());
    }

    #[test]
    fn read_only_shares_refuse_changes_and_report_no_write_bits() {
        let (_directory, mut server, share, root) = server(true);
        fs::write(root.join("game.exe"), b"MZ").unwrap();
        let entry = call(&mut server, LOOKUP, share, &name("game.exe")).unwrap();
        let mode = u32::from_le_bytes(entry[40 + 60..40 + 64].try_into().unwrap());
        assert_eq!(mode & 0o222, 0);
        let node = u64_at(&entry, 0);
        assert_eq!(
            call(&mut server, OPEN, node, &LINUX_O_RDWR.to_le_bytes()),
            Err(EROFS)
        );
        assert!(call(&mut server, OPEN, node, &[0; 8]).is_ok());
        assert_eq!(
            call(&mut server, UNLINK, share, &name("game.exe")),
            Err(EROFS)
        );
        let mut access = LINUX_W_OK.to_le_bytes().to_vec();
        access.extend_from_slice(&[0; 4]);
        assert_eq!(call(&mut server, ACCESS, node, &access), Err(EROFS));
    }

    #[test]
    fn forget_releases_nodes_and_unlink_detaches_them() {
        let (_directory, mut server, share, _root) = server(false);
        let (node, _) = create(&mut server, share, "temp");
        call(&mut server, UNLINK, share, &name("temp")).unwrap();
        assert_eq!(call(&mut server, GETATTR, node, &[0; 16]), Err(ENOENT));
        // A new file with the same name is a different node.
        let (fresh, _) = create(&mut server, share, "temp");
        assert_ne!(fresh, node);
        assert!(
            server
                .handle(&request(FORGET, node, &1_u64.to_le_bytes()))
                .is_none()
        );
        assert!(!server.nodes.contains_key(&node));
        assert!(server.nodes.contains_key(&fresh));
    }

    #[test]
    fn translates_macos_errno_values() {
        assert_eq!(errno(&io::Error::from_raw_os_error(libc::ENOTEMPTY)), 39);
        assert_eq!(errno(&io::Error::from_raw_os_error(libc::ELOOP)), 40);
        assert_eq!(errno(&io::Error::from_raw_os_error(libc::ENOENT)), ENOENT);
        assert_eq!(errno(&io::Error::other("no code")), EIO);
    }

    #[test]
    fn exposes_the_shared_tag_and_one_request_queue_in_config_space() {
        let device = FsDevice::new(&[]).unwrap();
        assert_eq!(device.read(0x008, 4).unwrap(), u64::from(DEVICE_ID));
        let tag: Vec<u8> = (0..TAG_BYTES as u64)
            .map(|index| u8::try_from(device.read(0x100 + index, 1).unwrap()).unwrap())
            .take_while(|&byte| byte != 0)
            .collect();
        assert_eq!(tag, SHARED_FOLDERS_TAG.as_bytes());
        assert_eq!(device.read(0x100 + TAG_BYTES as u64, 4).unwrap(), 1);
        let missing = SharedFolder {
            name: "gone".to_owned(),
            path: PathBuf::from("/nonexistent/limen-share"),
            read_only: false,
        };
        assert!(FsDevice::new(&[missing]).is_err());
    }

    fn list(server: &mut FuseServer, node: u64) -> Vec<String> {
        let opened = call(server, OPENDIR, node, &[0; 8]).unwrap();
        let listing = call(server, READDIR, node, &io_body(u64_at(&opened, 0), 0, 4096)).unwrap();
        let mut names = Vec::new();
        let mut offset = 0;
        while offset < listing.len() {
            let length =
                u32::from_le_bytes(listing[offset + 16..offset + 20].try_into().unwrap()) as usize;
            names.push(
                String::from_utf8(listing[offset + 24..offset + 24 + length].to_vec()).unwrap(),
            );
            offset += (24 + length).next_multiple_of(8);
        }
        names.sort();
        names
    }

    #[test]
    fn the_root_lists_shares_and_refuses_changes() {
        let (_directory, mut server, share, root) = server(false);
        assert_eq!(list(&mut server, ROOT_NODE), [".", "..", "s"]);
        let attr = call(&mut server, GETATTR, ROOT_NODE, &[0; 16]).unwrap();
        let mode = u32::from_le_bytes(attr[16 + 60..16 + 64].try_into().unwrap());
        assert_eq!(mode, 0o040_555);
        // Removing or renaming a share entry must never touch the Mac folder.
        assert_eq!(call(&mut server, RMDIR, ROOT_NODE, &name("s")), Err(EPERM));
        let mut mkdir = 0o755_u32.to_le_bytes().to_vec();
        mkdir.extend_from_slice(&0_u32.to_le_bytes());
        mkdir.extend_from_slice(&name("new"));
        assert_eq!(call(&mut server, MKDIR, ROOT_NODE, &mkdir), Err(EPERM));
        let mut rename = ROOT_NODE.to_le_bytes().to_vec();
        rename.extend_from_slice(&name("s"));
        rename.extend_from_slice(&name("t"));
        assert_eq!(call(&mut server, RENAME, ROOT_NODE, &rename), Err(EPERM));
        assert!(root.is_dir());
        assert_eq!(
            call(&mut server, LOOKUP, ROOT_NODE, &name("other")),
            Err(ENOENT)
        );
        assert!(call(&mut server, GETATTR, share, &[0; 16]).is_ok());
    }

    #[test]
    fn shares_appear_and_disappear_live() {
        let (directory, mut server, share, root) = server(false);
        fs::write(root.join("save.dat"), b"old").unwrap();
        let file = u64_at(
            &call(&mut server, LOOKUP, share, &name("save.dat")).unwrap(),
            0,
        );
        let (_, handle) = create(&mut server, share, "open.dat");
        let directory_handle = u64_at(&call(&mut server, OPENDIR, share, &[0; 8]).unwrap(), 0);
        let root_handle = u64_at(&call(&mut server, OPENDIR, ROOT_NODE, &[0; 8]).unwrap(), 0);

        let other = fs::canonicalize(directory.path()).unwrap().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("save.dat"), b"new").unwrap();
        server.set_shares(BTreeMap::from([(
            OsString::from("t"),
            Share::open(other.clone(), true).unwrap(),
        )]));
        assert_eq!(list(&mut server, ROOT_NODE), [".", "..", "t"]);
        // Both stale nodes and existing file/directory handles are revoked.
        assert_eq!(call(&mut server, GETATTR, file, &[0; 16]), Err(ENOENT));
        assert_eq!(
            call(&mut server, LOOKUP, ROOT_NODE, &name("s")),
            Err(ENOENT)
        );
        let mut write = io_body(handle, 0, 2);
        write.extend_from_slice(b"ok");
        assert_eq!(call(&mut server, WRITE, share, &write), Err(EBADF));
        assert_eq!(
            call(&mut server, READ, share, &io_body(handle, 0, 2)),
            Err(EBADF)
        );
        assert_eq!(
            call(
                &mut server,
                READDIR,
                share,
                &io_body(directory_handle, 0, 4096)
            ),
            Err(EBADF)
        );
        assert_eq!(
            call(
                &mut server,
                READDIR,
                ROOT_NODE,
                &io_body(root_handle, 0, 4096)
            ),
            Err(EBADF)
        );
        assert!(fs::read(root.join("open.dat")).unwrap().is_empty());

        // Re-pointing a name at another folder never reuses its old nodes.
        server.set_shares(BTreeMap::from([(
            OsString::from("s"),
            Share::open(other, false).unwrap(),
        )]));
        let share = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name("s")).unwrap(),
            0,
        );
        let fresh = u64_at(
            &call(&mut server, LOOKUP, share, &name("save.dat")).unwrap(),
            0,
        );
        assert_ne!(fresh, file);
    }

    #[test]
    fn read_only_flip_blocks_an_existing_writer_without_losing_reads() {
        let (_directory, mut server, share, root) = server(false);
        let (file, handle) = create(&mut server, share, "open.dat");
        fs::write(root.join("open.dat"), b"old").unwrap();
        server.set_shares(BTreeMap::from([(
            OsString::from("s"),
            Share::open(root.clone(), true).unwrap(),
        )]));
        // Linux refreshes attributes before reading through an existing fd.
        // A policy change must preserve both file and parent inode identities.
        assert!(call(&mut server, GETATTR, file, &[0; 16]).is_ok());
        assert!(call(&mut server, GETATTR, share, &[0; 16]).is_ok());
        assert_eq!(
            u64_at(
                &call(&mut server, LOOKUP, share, &name("open.dat")).unwrap(),
                0
            ),
            file
        );
        let mut write = io_body(handle, 0, 3);
        write.extend_from_slice(b"new");
        assert_eq!(call(&mut server, WRITE, share, &write), Err(EROFS));
        assert_eq!(fs::read(root.join("open.dat")).unwrap(), b"old");
        assert_eq!(
            call(&mut server, READ, share, &io_body(handle, 0, 3)).unwrap(),
            b"old"
        );
        server.set_shares(BTreeMap::new());
        assert_eq!(call(&mut server, WRITE, share, &write), Err(EBADF));
        server.set_shares(BTreeMap::from([(
            OsString::from("s"),
            Share::open(root.clone(), false).unwrap(),
        )]));
        assert_eq!(call(&mut server, WRITE, share, &write), Err(EBADF));
        assert_eq!(fs::read(root.join("open.dat")).unwrap(), b"old");
    }

    #[test]
    fn repointing_a_share_does_not_restore_an_old_handles_write_permission() {
        let (_directory, mut server, share, root) = server(false);
        let (_, handle) = create(&mut server, share, "open.dat");
        server.set_shares(BTreeMap::from([(
            OsString::from("s"),
            Share::open(root.clone(), true).unwrap(),
        )]));
        let other = root.with_file_name("other");
        fs::create_dir(&other).unwrap();
        server.set_shares(BTreeMap::from([(
            OsString::from("s"),
            Share::open(other, false).unwrap(),
        )]));
        let mut write = io_body(handle, 0, 3);
        write.extend_from_slice(b"new");
        assert_eq!(call(&mut server, WRITE, share, &write), Err(EBADF));
        assert_eq!(
            call(&mut server, READ, share, &io_body(handle, 0, 3)),
            Err(EBADF)
        );
        assert!(fs::read(root.join("open.dat")).unwrap().is_empty());
    }

    #[test]
    fn renames_and_links_stay_inside_one_share() {
        let (directory, mut server, share, _root) = server(false);
        let other = fs::canonicalize(directory.path()).unwrap().join("other");
        fs::create_dir(&other).unwrap();
        let mut shares = server.shares.clone();
        shares.insert(OsString::from("t"), Share::open(other, false).unwrap());
        server.set_shares(shares);
        let target = u64_at(
            &call(&mut server, LOOKUP, ROOT_NODE, &name("t")).unwrap(),
            0,
        );
        create(&mut server, share, "file");
        let mut rename = target.to_le_bytes().to_vec();
        rename.extend_from_slice(&name("file"));
        rename.extend_from_slice(&name("moved"));
        assert_eq!(call(&mut server, RENAME, share, &rename), Err(EXDEV));
    }
}
