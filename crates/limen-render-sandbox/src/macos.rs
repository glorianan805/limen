//! Seatbelt and `confstr` FFI. This is the only unsafe code in the crate.
#![allow(unsafe_code)]

use std::{
    ffi::{CStr, CString, OsString, c_char, c_int},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
};

unsafe extern "C" {
    // <sandbox.h>. Deprecated for App Store use but supported; flags 0 means
    // `profile` is SBPL source, as `sandbox-exec -p` uses it.
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
    // libsystem_sandbox: nonzero when `pid` already runs under a profile.
    fn sandbox_check(pid: libc::pid_t, operation: *const c_char, filter_type: c_int, ...) -> c_int;
}

/// Whether this process already has a sandbox, for example when a renderer
/// worker re-enters the launcher.
pub(crate) fn is_sandboxed() -> bool {
    // SAFETY: A null operation with SANDBOX_FILTER_NONE (0) only queries
    // whether the process has a profile; no variadic argument is read.
    unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) != 0 }
}

/// Apply `profile` to this process and everything it later executes.
pub(crate) fn apply(profile: &str) -> Result<(), String> {
    let source = CString::new(profile).map_err(|_| "profile contains NUL".to_owned())?;
    let mut error = std::ptr::null_mut();
    // SAFETY: `source` is a valid NUL-terminated string for the call, and
    // `error` is a valid out-pointer that sandbox_init sets on failure.
    let status = unsafe { sandbox_init(source.as_ptr(), 0, &raw mut error) };
    if status == 0 {
        return Ok(());
    }
    let message = if error.is_null() {
        format!("sandbox_init returned {status}")
    } else {
        // SAFETY: On failure sandbox_init returns a NUL-terminated message
        // that we own until sandbox_free_error.
        let text = unsafe { CStr::from_ptr(error) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: `error` came from sandbox_init and is freed exactly once.
        unsafe { sandbox_free_error(error) };
        text
    };
    Err(message)
}

/// `confstr(_CS_DARWIN_USER_CACHE_DIR)`, the parent of Metal's shader caches.
pub(crate) fn darwin_user_cache() -> Option<PathBuf> {
    let mut buffer = vec![0_u8; usize::try_from(libc::PATH_MAX).unwrap_or(1024)];
    // SAFETY: `buffer` is writable for its full length.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if length == 0 || length > buffer.len() {
        return None;
    }
    buffer.truncate(length - 1);
    Some(PathBuf::from(OsString::from_vec(buffer)))
}

/// Replace this process with `server`, keeping the inherited descriptors,
/// signal dispositions and mask exactly as libvirglrenderer left them.
/// `std::process::Command` would reset SIGPIPE to its default, which the VMM
/// child previously inherited as ignored.
pub(crate) fn exec(
    server: &std::path::Path,
    arguments: &[OsString],
    environment: &[OsString],
) -> String {
    use std::os::unix::ffi::OsStrExt;
    let cstring =
        |bytes: &[u8]| CString::new(bytes).map_err(|_| "argument contains NUL".to_owned());
    let build = || -> Result<(CString, Vec<CString>, Vec<CString>), String> {
        let path = cstring(server.as_os_str().as_bytes())?;
        let mut argv = vec![path.clone()];
        for argument in arguments {
            argv.push(cstring(argument.as_bytes())?);
        }
        let envp = environment
            .iter()
            .map(|entry| cstring(entry.as_bytes()))
            .collect::<Result<_, _>>()?;
        Ok((path, argv, envp))
    };
    let (path, argv, envp) = match build() {
        Ok(parts) => parts,
        Err(error) => return error,
    };
    let argv_pointers: Vec<*const c_char> = argv
        .iter()
        .map(|argument| argument.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    let envp_pointers: Vec<*const c_char> = envp
        .iter()
        .map(|entry| entry.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    // SAFETY: Every pointer names a NUL-terminated string owned by `argv`,
    // `envp` or `path`, all alive across the call; both arrays end in null.
    unsafe {
        libc::execve(
            path.as_ptr(),
            argv_pointers.as_ptr(),
            envp_pointers.as_ptr(),
        )
    };
    format!(
        "execve {} failed: {}",
        server.display(),
        std::io::Error::last_os_error()
    )
}
