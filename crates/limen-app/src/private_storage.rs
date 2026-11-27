//! Private-by-construction host storage for personal machine state.
//!
//! Disks, generation records, update journals, backups and diagnostics can
//! hold Steam state, saves and SSH host keys. Their protection must not depend
//! on the process umask, an archive member's mode or a parent directory, so
//! every private directory is 0700 and every private file is 0600 after it is
//! created, copied or found from an older build. Repairs change only the mode
//! bits; file contents are never opened for writing.

use anyhow::{Context, Result, bail};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) const PRIVATE_DIR_MODE: u32 = 0o700;
pub(crate) const PRIVATE_FILE_MODE: u32 = 0o600;

fn current_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// Create `path` (and missing ancestors) as 0700, or repair an existing
/// directory owned by this user to 0700. Symlinked ancestors, non-directories
/// and directories owned by another account are refused.
///
/// # Errors
/// Returns an error for unsafe paths or a failed creation/repair.
pub(crate) fn private_dir(path: &Path) -> Result<()> {
    crate::storage_retention::real_path(path)?;
    // Newly created components get 0700 & !umask, which is 0700 for every
    // umask. Existing ancestors outside the private root are left unchanged.
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIR_MODE)
        .create(path)
        .with_context(|| format!("could not create private folder {}", path.display()))?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("private storage path is not a folder: {}", path.display());
    }
    repair_mode(path, &metadata, PRIVATE_DIR_MODE)
}

/// Repair an existing private regular file to 0600 without following a
/// symlink and without touching its contents. A missing file is not an error.
///
/// # Errors
/// Refuses symlinks, special files and files owned by another account.
pub(crate) fn private_file(path: &Path) -> Result<()> {
    use rustix::fs::{Mode, OFlags};
    // No-follow and nonblocking: a symlink or FIFO is refused, never opened.
    let file = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(error) => {
            return Err(std::io::Error::from(error))
                .with_context(|| format!("could not inspect private file {}", path.display()));
        }
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!(
            "private storage path is not a regular file: {}",
            path.display()
        );
    }
    if metadata.uid() != current_uid() {
        bail!(
            "private file belongs to another account: {}",
            path.display()
        );
    }
    if metadata.mode() & 0o777 != PRIVATE_FILE_MODE {
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("could not make {} private", path.display()))?;
    }
    Ok(())
}

/// Create a new private file (never replacing an existing path) as 0600.
///
/// # Errors
/// Returns an error if the path exists or cannot be created.
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)?;
    // The create mode is already masked to 0600 or less; make it exact.
    file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    Ok(file)
}

/// Validate a chosen or default data root: create/repair it as a private
/// folder, require this account's ownership and refuse an access-control list
/// that grants anything to another account.
///
/// # Errors
/// Returns a short, user-facing reason when the location cannot be private.
pub(crate) fn validate_private_root(path: &Path) -> Result<()> {
    private_dir(path)?;
    if acl_grants_access(path)? {
        bail!(
            "Limen can’t keep its data private in {}. Remove extra sharing permissions from that folder or choose another location.",
            path.display()
        );
    }
    Ok(())
}

fn repair_mode(path: &Path, metadata: &fs::Metadata, mode: u32) -> Result<()> {
    if metadata.uid() != current_uid() {
        bail!(
            "private storage folder belongs to another account: {}",
            path.display()
        );
    }
    if metadata.mode() & 0o777 != mode {
        // No-follow was checked just above; a concurrent swap needs write
        // access to an ancestor that `real_path` already required to be real.
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("could not make {} private", path.display()))?;
    }
    Ok(())
}

/// macOS extended ACLs can grant other accounts access regardless of the
/// POSIX mode bits. Deny entries (such as `~/Library`'s "everyone deny
/// delete") never widen access and are allowed.
#[cfg(target_os = "macos")]
fn acl_grants_access(path: &Path) -> Result<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    const ACL_FIRST_ENTRY: libc::c_int = 0;
    const ACL_NEXT_ENTRY: libc::c_int = -1;
    const ACL_EXTENDED_ALLOW: libc::c_int = 1;
    unsafe extern "C" {
        fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_get_entry(
            acl: *mut libc::c_void,
            entry_id: libc::c_int,
            entry: *mut *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_get_tag_type(entry: *mut libc::c_void, tag: *mut libc::c_int) -> libc::c_int;
        fn acl_free(object: *mut libc::c_void) -> libc::c_int;
    }
    let raw = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `raw` is a valid C string for the duration of the call.
    let acl = unsafe { acl_get_link_np(raw.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        // ENOENT means "no extended ACL" for an existing path.
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Ok(false),
            _ => Err(error).context("could not inspect folder sharing permissions"),
        };
    }
    let mut grants = false;
    let mut which = ACL_FIRST_ENTRY;
    loop {
        let mut entry = std::ptr::null_mut();
        // SAFETY: `acl` is a live ACL returned above; `entry` is an out pointer.
        if unsafe { acl_get_entry(acl, which, &raw mut entry) } != 0 {
            break;
        }
        which = ACL_NEXT_ENTRY;
        let mut tag = 0;
        // SAFETY: `entry` belongs to `acl`, which is still live.
        if unsafe { acl_get_tag_type(entry, &raw mut tag) } == 0 && tag == ACL_EXTENDED_ALLOW {
            grants = true;
            break;
        }
    }
    // SAFETY: frees the ACL returned by `acl_get_link_np` exactly once.
    unsafe { acl_free(acl) };
    Ok(grants)
}

#[cfg(not(target_os = "macos"))]
#[allow(clippy::unnecessary_wraps)]
fn acl_grants_access(_path: &Path) -> Result<bool> {
    // Development and CI hosts: POSIX modes/ownership are still enforced.
    Ok(false)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Run `f` with a process umask, restoring the previous value. Tests that
    /// change the umask hold this lock so they don't race each other.
    pub(crate) fn with_umask<T>(mask: u32, f: impl FnOnce() -> T) -> T {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous =
            rustix::process::umask(rustix::fs::Mode::from_raw_mode(mask.try_into().unwrap()));
        let result = f();
        rustix::process::umask(previous);
        result
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn private_helpers_ignore_the_umask() {
        for mask in [0o022, 0o000] {
            with_umask(mask, || {
                let root = tempfile::tempdir().unwrap();
                let nested = root.path().join("a/b/c");
                private_dir(&nested).unwrap();
                for path in ["a", "a/b", "a/b/c"] {
                    assert_eq!(mode(&root.path().join(path)), 0o700, "umask {mask:o}");
                }
                let file = nested.join("disk.ext4");
                drop(create_private_file(&file).unwrap());
                assert_eq!(mode(&file), 0o600, "umask {mask:o}");
                assert!(create_private_file(&file).is_err());
            });
        }
    }

    #[test]
    fn upgrade_repair_changes_only_modes() {
        with_umask(0o022, || {
            let root = tempfile::tempdir().unwrap();
            let directory = root.path().join("machines");
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
            let disk = directory.join("runtime.ext4");
            fs::write(&disk, b"personal bytes").unwrap();
            fs::set_permissions(&disk, fs::Permissions::from_mode(0o644)).unwrap();
            let before = fs::metadata(&disk).unwrap();
            private_dir(&directory).unwrap();
            private_file(&disk).unwrap();
            assert_eq!(mode(&directory), 0o700);
            assert_eq!(mode(&disk), 0o600);
            assert_eq!(fs::read(&disk).unwrap(), b"personal bytes");
            let after = fs::metadata(&disk).unwrap();
            assert_eq!((before.ino(), before.mtime()), (after.ino(), after.mtime()));
            // Missing files are fine; symlinks and special files are refused.
            private_file(&directory.join("missing")).unwrap();
            std::os::unix::fs::symlink(&disk, directory.join("link")).unwrap();
            assert!(private_file(&directory.join("link")).is_err());
            assert!(private_dir(&directory.join("link")).is_err());
            assert_eq!(mode(&disk), 0o600);
        });
    }

    #[test]
    fn private_root_refuses_symlinked_ancestors_and_files() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, root.path().join("alias")).unwrap();
        assert!(validate_private_root(&root.path().join("alias/data")).is_err());
        fs::write(root.path().join("file"), b"").unwrap();
        assert!(validate_private_root(&root.path().join("file")).is_err());
        validate_private_root(&real.join("data")).unwrap();
        assert_eq!(mode(&real.join("data")), 0o700);
    }
}
