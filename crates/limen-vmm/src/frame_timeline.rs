//! Opt-in fence-response timestamps in the same fixed-record format as Venus.
//! Registration uses the guest context name; ordinary contexts allocate nothing.
#![allow(unsafe_code)]

use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{File, OpenOptions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::Path,
    sync::{Mutex, OnceLock},
};

const ROWS: u64 = 65_536;
const HEADER: u64 = 4096;
const ROW_BYTES: u64 = 96;

struct Writer {
    file: File,
    sequence: u64,
}

#[derive(Default)]
struct Writers {
    contexts: BTreeMap<u32, (std::path::PathBuf, String)>,
    sessions: BTreeMap<String, Writer>,
}

static WRITERS: OnceLock<Mutex<Writers>> = OnceLock::new();

fn session(name: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(name).ok()?;
    let (_, id) = name.rsplit_once(":ft=")?;
    (id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then_some(id)
}

fn writer(directory: &Path, id: &str) -> Option<Writer> {
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(directory)
        .ok()?;
    for slot in 0..12 {
        let name = CString::new(format!("{id}.ft{slot}.bin")).ok()?;
        // SAFETY: parent remains open, name is NUL-terminated, and O_EXCL
        // creates a new regular file without following a guest-made symlink.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            continue;
        }
        // SAFETY: openat returned a new owned descriptor above.
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(HEADER + ROWS * ROW_BYTES).ok()?;
        let header = format!(
            "{{\"schema\":1,\"pid\":{},\"stream\":\"signal\",\"clock\":\"mach\",\"rows\":{ROWS}}}\n",
            std::process::id()
        );
        file.write_all_at(header.as_bytes(), 0).ok()?;
        return Some(Writer { file, sequence: 0 });
    }
    None
}

pub(crate) fn register(context: u32, name: &[u8]) {
    let Some(id) = session(name) else { return };
    let Some(root) = std::env::var_os("LIMEN_FRAME_TIMELINE_SESSIONS") else {
        return;
    };
    if let Ok(mut writers) = WRITERS.get_or_init(Default::default).lock() {
        writers
            .contexts
            .insert(context, (root.into(), id.to_owned()));
    }
}

pub(crate) fn unregister(context: u32) {
    if let Some(writers) = WRITERS.get()
        && let Ok(mut writers) = writers.lock()
    {
        writers.contexts.remove(&context);
    }
}

/// Called after the used-ring response and its guest interrupt are published.
pub(crate) fn signal(context: u32, ring: u32, fence: u64) {
    if fence == 0 {
        return;
    }
    let Some(writers) = WRITERS.get() else { return };
    let Ok(mut writers) = writers.lock() else {
        return;
    };
    let Some((root, id)) = writers.contexts.get(&context).cloned() else {
        return;
    };
    if !writers.sessions.contains_key(&id) {
        let Some(writer) = writer(&root, &id) else {
            return;
        };
        writers.sessions.insert(id.clone(), writer);
    }
    let Some(writer) = writers.sessions.get_mut(&id) else {
        return;
    };
    let mut clock = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut thread = 0;
    // SAFETY: Both outputs point to initialized writable local values.
    let status = unsafe {
        libc::pthread_threadid_np(0, &raw mut thread);
        libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &raw mut clock)
    };
    if status != 0 {
        return;
    }
    let (Ok(seconds), Ok(nanos)) = (u64::try_from(clock.tv_sec), u64::try_from(clock.tv_nsec))
    else {
        return;
    };
    let ns = seconds * 1_000_000_000 + nanos;
    writer.sequence += 1;
    let seq = writer.sequence;
    let values = [
        seq,
        ns,
        thread,
        16,
        0,
        0,
        u64::from(context),
        u64::from(ring),
        fence,
        0,
        0,
        seq,
    ];
    let mut bytes = [0_u8; 96];
    for (chunk, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(values) {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    // A failed diagnostic write never changes guest fence delivery.
    let _ = writer
        .file
        .write_all_at(&bytes, HEADER + ((seq - 1) % ROWS) * ROW_BYTES);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_directory_symlinks_are_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = root.path().join("sessions");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        assert!(writer(&link, "0123456789abcdef0123456789abcdef").is_none());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_complete_lowercase_session_tags_opt_in() {
        assert_eq!(
            session(b"limen-lane=kosmickrisp:ft=0123456789abcdef0123456789abcdef"),
            Some("0123456789abcdef0123456789abcdef")
        );
        for name in [
            b"normal".as_slice(),
            b":ft=bad",
            b":ft=0123456789abcdef0123456789abcdeF",
            b":ft=0123456789abcdef0123456789abcdef:extra",
        ] {
            assert_eq!(session(name), None);
        }
    }
}
