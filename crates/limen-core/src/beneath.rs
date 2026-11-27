//! Descriptor-relative, no-follow access to guest-controlled directory trees.
//!
//! Limen's shares let the guest create, rename and replace entries the Mac
//! later reads or changes. A path that is checked and then reopened by name
//! can be redirected between the two steps, and a final-component-only
//! `O_NOFOLLOW` does not stop a renamed parent directory. These helpers
//! resolve every guest-controlled component from an already-open directory
//! descriptor, one name at a time, and never follow a symlink.
//!
//! - [`open_root`] opens the trusted, host-owned directory a share or record
//!   tree starts at. Host symlinks above it (for example macOS `/var`) are the
//!   host's business; the root itself must be a directory.
//! - [`open_dir`]/[`open_dirs`] step into guest-controlled directories. Each
//!   step is `openat(parent, name, O_DIRECTORY | O_NOFOLLOW)`, with
//!   `O_NOFOLLOW_ANY` instead on macOS, so a symlink anywhere fails with `ELOOP`.
//!   Names must be single components: no `.`/`..`, separators or NUL.
//! - [`read_file`] opens one regular file without following it, without
//!   blocking on a FIFO, validates the descriptor and reads at most
//!   `limit + 1` bytes, so a growing or oversized file is rejected rather
//!   than buffered.
//! - [`list`] stops after a fixed number of entries before anything is
//!   collected or sorted.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::fs::{AtFlags, Mode, OFlags};

/// Flags every guest-controlled open carries: never follow, never adopt a
/// controlling terminal, close on exec. macOS refuses a symlink in any
/// component (`O_NOFOLLOW_ANY`), which backs up the component-wise walk; it
/// rejects `O_NOFOLLOW` combined with `O_NOFOLLOW_ANY` with `EINVAL`.
#[must_use]
pub fn no_follow() -> OFlags {
    #[cfg(target_vendor = "apple")]
    let follow = OFlags::NOFOLLOW_ANY;
    #[cfg(not(target_vendor = "apple"))]
    let follow = OFlags::NOFOLLOW;
    follow | OFlags::NOCTTY | OFlags::CLOEXEC
}

/// True for one ordinary path component the guest may name.
#[must_use]
pub fn is_component(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes != b"."
        && bytes != b".."
        && !bytes.contains(&b'/')
        && !bytes.contains(&0)
}

fn component(name: &OsStr) -> io::Result<&OsStr> {
    if is_component(name) {
        Ok(name)
    } else {
        Err(io::Error::from(io::ErrorKind::InvalidInput))
    }
}

/// Open a trusted host directory that a guest-controlled tree hangs from.
///
/// # Errors
/// Returns the open error, or `NotADirectory` when the path is something else.
pub fn open_root(path: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// Step into one guest-controlled directory without following it.
///
/// # Errors
/// `InvalidInput` for a name that is not one component; `ELOOP`/`ENOTDIR`
/// when the entry is a symlink or not a directory; other open errors.
pub fn open_dir(parent: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
    let name = component(name)?;
    match rustix::fs::openat(
        &parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | no_follow(),
        Mode::empty(),
    ) {
        Ok(directory) => Ok(directory),
        // Linux reports a refused symlink with O_DIRECTORY as ENOTDIR. Report
        // ELOOP on every host so a refused link reads the same to the guest.
        Err(rustix::io::Errno::NOTDIR)
            if rustix::fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|stat| {
                rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Symlink
            }) =>
        {
            Err(rustix::io::Errno::LOOP.into())
        }
        Err(error) => Err(error.into()),
    }
}

/// Walk `relative` (normal components only) from `root`. An empty path
/// returns a new descriptor for `root` itself.
///
/// # Errors
/// `InvalidInput` for `..`, `.`, absolute or prefixed components; otherwise
/// the first [`open_dir`] failure.
pub fn open_dirs(root: impl AsFd, relative: &Path) -> io::Result<OwnedFd> {
    let mut current = rustix::fs::openat(
        root,
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    for name in relative {
        current = open_dir(&current, name)?;
    }
    Ok(current)
}

/// What a directory entry is, from a no-follow stat or a directory listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    Symlink,
    Other,
}

impl Kind {
    fn from_type(kind: rustix::fs::FileType) -> Self {
        match kind {
            rustix::fs::FileType::RegularFile => Self::File,
            rustix::fs::FileType::Directory => Self::Directory,
            rustix::fs::FileType::Symlink => Self::Symlink,
            _ => Self::Other,
        }
    }
}

/// No-follow facts about one entry, read relative to its parent descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryInfo {
    pub kind: Kind,
    pub len: u64,
    pub modified: SystemTime,
}

/// `fstatat(parent, name, AT_SYMLINK_NOFOLLOW)`.
///
/// # Errors
/// `InvalidInput` for a non-component name; otherwise the stat error.
pub fn stat(parent: impl AsFd, name: &OsStr) -> io::Result<EntryInfo> {
    let stat = rustix::fs::statat(parent, component(name)?, AtFlags::SYMLINK_NOFOLLOW)?;
    // Platform field widths differ; these are the same conversions std uses.
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::unnecessary_cast
    )]
    let (len, seconds, nanos) = (
        stat.st_size as u64,
        stat.st_mtime as i64,
        stat.st_mtime_nsec as i64,
    );
    let nanos = Duration::from_nanos(u64::try_from(nanos).unwrap_or(0));
    let whole = Duration::from_secs(seconds.unsigned_abs());
    let modified = if seconds >= 0 {
        UNIX_EPOCH.checked_add(whole + nanos)
    } else {
        UNIX_EPOCH
            .checked_sub(whole)
            .and_then(|time| time.checked_add(nanos))
    }
    .unwrap_or(UNIX_EPOCH);
    Ok(EntryInfo {
        kind: Kind::from_type(rustix::fs::FileType::from_raw_mode(stat.st_mode)),
        len,
        modified,
    })
}

/// Open one regular file read-only without following it or waiting on a
/// FIFO. The opened descriptor, not an earlier listing, decides its type.
///
/// # Errors
/// `InvalidInput` for a non-component name or a non-regular file.
pub fn open_file(parent: impl AsFd, name: &OsStr) -> io::Result<File> {
    let file = File::from(rustix::fs::openat(
        parent,
        component(name)?,
        OFlags::RDONLY | OFlags::NONBLOCK | no_follow(),
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "guest record is not a regular file",
        ));
    }
    Ok(file)
}

/// Read at most `limit` bytes from `input`; more is an error, never a
/// silently shortened record.
///
/// # Errors
/// `InvalidData` when the input holds more than `limit` bytes.
pub fn read_limited(input: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("guest record exceeds {limit} bytes"),
        ));
    }
    Ok(bytes)
}

/// [`open_file`] then [`read_limited`].
///
/// # Errors
/// As those two functions.
pub fn read_file(parent: impl AsFd, name: &OsStr, limit: u64) -> io::Result<Vec<u8>> {
    read_limited(open_file(parent, name)?, limit)
}

/// One listed entry. `kind` comes from the directory and is advisory;
/// opening the entry is the authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
}

/// A bounded directory listing in directory order.
#[derive(Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// More entries existed than `max_entries`; the rest were not read.
    pub truncated: bool,
}

/// List at most `max_entries` entries (excluding `.` and `..`).
///
/// # Errors
/// Returns a directory read error. Names that are not single components
/// cannot occur in a real directory and are skipped.
pub fn list(dir: impl AsFd, max_entries: usize) -> io::Result<Listing> {
    let mut listing = Listing::default();
    for entry in rustix::fs::Dir::read_from(dir)? {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if !is_component(name) {
            continue;
        }
        if listing.entries.len() == max_entries {
            listing.truncated = true;
            break;
        }
        listing.entries.push(Entry {
            name: name.to_owned(),
            kind: Kind::from_type(entry.file_type()),
        });
    }
    Ok(listing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tree() -> (tempfile::TempDir, OwnedFd) {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("share")).unwrap();
        let root = open_root(&directory.path().join("share")).unwrap();
        (directory, root)
    }

    #[test]
    fn only_single_components_are_names() {
        for good in ["a", "a.json", "..a", "a..", " "] {
            assert!(is_component(OsStr::new(good)), "{good}");
        }
        for bad in ["", ".", "..", "a/b", "/", "a\0b"] {
            assert!(!is_component(OsStr::new(bad)), "{bad:?}");
        }
        let (_directory, root) = tree();
        for bad in ["..", "a/../b", "/etc"] {
            assert_eq!(
                open_dirs(&root, Path::new(bad)).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn a_symlinked_parent_cannot_redirect_a_walk() {
        let (directory, root) = tree();
        let share = directory.path().join("share");
        let outside = directory.path().join("outside");
        fs::create_dir_all(outside.join("inner")).unwrap();
        fs::write(outside.join("inner/secret"), b"secret").unwrap();
        fs::create_dir_all(share.join("dir/inner")).unwrap();
        fs::write(share.join("dir/inner/secret"), b"mine").unwrap();
        let inner = open_dirs(&root, Path::new("dir/inner")).unwrap();
        assert_eq!(
            read_file(&inner, OsStr::new("secret"), 16).unwrap(),
            b"mine"
        );

        // A path-based open with only a final-component O_NOFOLLOW would now
        // read `outside`; the component walk refuses the swapped parent.
        fs::rename(share.join("dir"), share.join("old")).unwrap();
        std::os::unix::fs::symlink(&outside, share.join("dir")).unwrap();
        assert!(
            rustix::fs::open(
                share.join("dir/inner/secret"),
                OFlags::RDONLY | OFlags::NOFOLLOW,
                Mode::empty()
            )
            .is_ok(),
            "fixture: the host path now resolves outside the share"
        );
        let error = open_dirs(&root, Path::new("dir/inner")).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );
        // A descriptor opened before the swap still names the original tree.
        assert_eq!(
            read_file(&inner, OsStr::new("secret"), 16).unwrap(),
            b"mine"
        );
    }

    #[test]
    fn records_are_regular_bounded_and_never_followed() {
        let (directory, root) = tree();
        let share = directory.path().join("share");
        fs::write(share.join("small"), b"12345678").unwrap();
        fs::write(share.join("large"), vec![b'x'; 9]).unwrap();
        fs::write(directory.path().join("secret"), b"host").unwrap();
        std::os::unix::fs::symlink(directory.path().join("secret"), share.join("link")).unwrap();
        fs::create_dir(share.join("dir")).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(share.join("fifo"))
                .status()
                .is_ok_and(|status| status.success())
        );

        assert_eq!(
            read_file(&root, OsStr::new("small"), 8).unwrap(),
            b"12345678"
        );
        assert_eq!(
            read_file(&root, OsStr::new("large"), 8).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_file(&root, OsStr::new("link"), 8)
                .unwrap_err()
                .raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );
        // Neither a directory nor a FIFO with no writer is read (or waited on).
        for name in ["dir", "fifo"] {
            assert_eq!(
                read_file(&root, OsStr::new(name), 8).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{name}"
            );
        }
        assert_eq!(stat(&root, OsStr::new("link")).unwrap().kind, Kind::Symlink);
        assert_eq!(stat(&root, OsStr::new("small")).unwrap().len, 8);
    }

    #[test]
    fn a_growing_reader_stops_one_byte_past_the_limit() {
        let mut endless = io::repeat(b'x');
        let error = read_limited(&mut endless, 4096).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(read_limited(&b"abc"[..], 3).unwrap(), b"abc");
    }

    #[test]
    fn listings_stop_before_collecting_every_entry() {
        let (directory, root) = tree();
        for index in 0..10 {
            fs::write(directory.path().join(format!("share/{index}")), b"").unwrap();
        }
        let listing = list(&root, 4).unwrap();
        assert_eq!(listing.entries.len(), 4);
        assert!(listing.truncated);
        let listing = list(&root, 10).unwrap();
        assert_eq!(listing.entries.len(), 10);
        assert!(!listing.truncated);
        assert!(listing.entries.iter().all(|entry| entry.kind == Kind::File));
    }
}
