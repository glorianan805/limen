//! One environment contract for every host helper the app starts.
//!
//! A helper (curl, tar, zstd, e2fsck, debugfs, e2image, cp, ssh-keygen, the
//! VMM) gets a cleared environment, a fixed system `PATH` and only the
//! variables named here. Nothing else the app inherited from Finder, a
//! developer shell or a test harness reaches it: no `DYLD_*` loader overrides,
//! no `BASH_ENV`/`ENV` shell start-up files, no `CURL_HOME`/proxy or Vulkan
//! loader overrides, no stray Limen diagnostics such as compile dumps. A
//! variable a helper needs is set explicitly by its call site or launch plan.
//!
//! Build each helper with [`command`], [`parser_command`] or [`vmm_command`]
//! instead of `std::process::Command::new`. These only clear and set
//! variables, so `std` keeps using `posix_spawn`; never add a `pre_exec` hook
//! here (see `machine_storage::preserve_metadata`).

use std::{
    ffi::{OsStr, OsString},
    process::Command,
};

/// The only search path a helper gets. Callers that need the app's own tool
/// directory first (bundled `zstd` for bsdtar) prepend it explicitly.
pub const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Session identity, private temporary directory and text encoding. These
/// name the player's own home and temporary directory, never code to load.
/// `__CF_USER_TEXT_ENCODING` and the locale keep `pbcopy` and Foundation
/// tools encoding non-ASCII text correctly.
pub const INHERITED: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "__CF_USER_TEXT_ENCODING",
];

/// Diagnostic switches the VMM (and the renderer worker it starts, which
/// inherits its environment) reads from a developer or harness launch of the
/// app, for example `tools/check_prerelease.py`. Each only enables logging or
/// an offscreen window; none names a path, library, dump directory or a
/// behavior change that would invalidate a comparison. Those
/// (`LIMEN_VIRGL_LIB_DIR`, `LIMEN_KK_MSC_DUMP_DIR`, `DYLD_LIBRARY_PATH`,
/// `VK_DRIVER_FILES`, `LIMEN_PRESENTATION_DIAGNOSTIC_UNSYNC`, ...) reach the
/// VMM only through its explicit launch plan. `DYLD_PRINT_LIBRARIES` prints
/// the loaded libraries and loads nothing; `AGENTS.md` asks for that trace.
pub const VMM_DIAGNOSTICS: &[&str] = &[
    "DYLD_PRINT_LIBRARIES",
    "RUST_BACKTRACE",
    "LIMEN_AUDIO_TRACE",
    "LIMEN_BACKGROUND_WINDOW",
    "LIMEN_FENCE_TRACE",
    "LIMEN_GPU_FLUSH_GAPS",
    "LIMEN_GPU_FLUSH_INTERVALS",
    "LIMEN_GRAPHICS_TRACE",
    "LIMEN_KK_CACHE_LOG",
    "LIMEN_KK_CACHE_TIMING",
    "LIMEN_KK_MSC_WORKER_PROFILE",
    "LIMEN_INPUT_TRACE",
    "LIMEN_PRESENTATION_TRACE",
    "LIMEN_PROFILE",
    "LIMEN_STATS_OVERLAY",
    "LIMEN_VIRGL_TRACE",
];

/// The environment a helper starts with, from the app's own `inherited`
/// variables: [`INHERITED`], any `extra` names, and [`SYSTEM_PATH`].
#[must_use]
pub fn allowed_environment(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    extra: &[&str],
) -> Vec<(OsString, OsString)> {
    let mut allowed: Vec<_> = inherited
        .into_iter()
        .filter(|(key, _)| {
            key.to_str()
                .is_some_and(|key| INHERITED.contains(&key) || extra.contains(&key))
        })
        .collect();
    allowed.push(("PATH".into(), SYSTEM_PATH.into()));
    allowed
}

fn with_environment(program: impl AsRef<OsStr>, extra: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(allowed_environment(std::env::vars_os(), extra));
    command
}

/// A helper command with the allowlisted environment.
#[must_use]
pub fn command(program: impl AsRef<OsStr>) -> Command {
    with_environment(program, &[])
}

/// A helper whose diagnostics Limen parses (e2fsck, debugfs, e2image): the
/// allowlisted environment with the C locale, so messages are untranslated.
#[must_use]
pub fn parser_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = command(program);
    command.env("LC_ALL", "C").env("LANG", "C");
    command
}

/// The VMM, or a developer probe of it: the allowlisted environment plus
/// [`VMM_DIAGNOSTICS`]. Its launch plan adds everything else it needs.
#[must_use]
pub fn vmm_command(program: impl AsRef<OsStr>) -> Command {
    with_environment(program, VMM_DIAGNOSTICS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn pairs(values: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        values
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    const HOSTILE: &[(&str, &str)] = &[
        ("HOME", concat!("/Us", "ers/tester")),
        ("TMPDIR", "/var/folders/xy/T/"),
        ("PATH", "/opt/homebrew/bin:/usr/bin"),
        ("DYLD_INSERT_LIBRARIES", "/tmp/inject.dylib"),
        ("DYLD_LIBRARY_PATH", "/opt/homebrew/lib"),
        ("DYLD_PRINT_LIBRARIES", "1"),
        ("BASH_ENV", "/tmp/startup.sh"),
        ("ENV", "/tmp/startup.sh"),
        ("CURL_HOME", "/tmp/curlrc"),
        ("https_proxy", "http://proxy.invalid"),
        (
            "VK_ICD_FILENAMES",
            "/opt/homebrew/etc/vulkan/icd.d/MoltenVK_icd.json",
        ),
        ("VK_INSTANCE_LAYERS", "VK_LAYER_capture"),
        ("LIMEN_KK_MSC_DUMP_DIR", "/tmp/dumps"),
        ("LIMEN_VIRGL_LIB_DIR", "/tmp/virgl"),
        ("LIMEN_GRAPHICS_TRACE", "1"),
        ("PYTHONPATH", "/tmp/py"),
    ];

    #[test]
    fn helpers_keep_only_session_identity_and_a_fixed_path() {
        let allowed: BTreeMap<_, _> = allowed_environment(pairs(HOSTILE), &[])
            .into_iter()
            .collect();
        let expected: BTreeMap<OsString, OsString> = pairs(&[
            ("HOME", concat!("/Us", "ers/tester")),
            ("TMPDIR", "/var/folders/xy/T/"),
            ("PATH", SYSTEM_PATH),
        ])
        .into_iter()
        .collect();
        assert_eq!(allowed, expected);
    }

    #[test]
    fn the_vmm_keeps_trace_switches_but_never_paths_or_loader_overrides() {
        let allowed: BTreeMap<_, _> = allowed_environment(pairs(HOSTILE), VMM_DIAGNOSTICS)
            .into_iter()
            .collect();
        for kept in ["HOME", "LIMEN_GRAPHICS_TRACE", "DYLD_PRINT_LIBRARIES"] {
            assert!(allowed.contains_key(OsStr::new(kept)), "{kept}");
        }
        for dropped in [
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
            "LIMEN_KK_MSC_DUMP_DIR",
            "LIMEN_VIRGL_LIB_DIR",
            "VK_ICD_FILENAMES",
            "BASH_ENV",
            "CURL_HOME",
        ] {
            assert!(!allowed.contains_key(OsStr::new(dropped)), "{dropped}");
        }
        assert_eq!(allowed[OsStr::new("PATH")], OsStr::new(SYSTEM_PATH));
        // Nothing that names a file to load or write passes as a diagnostic.
        for name in VMM_DIAGNOSTICS {
            assert!(
                !name.ends_with("_DIR") && !name.ends_with("_PATH") && !name.ends_with("_FILE"),
                "{name}"
            );
        }
    }

    /// The test process inherits `CARGO_*` and the developer's own variables;
    /// a helper must see none of them.
    #[test]
    fn a_spawned_helper_sees_only_the_allowlisted_environment() {
        for mut helper in [command("/usr/bin/env"), parser_command("/usr/bin/env")] {
            let output = helper.output().unwrap();
            assert!(output.status.success());
            let text = String::from_utf8(output.stdout).unwrap();
            let mut path = None;
            for line in text.lines() {
                let (key, value) = line.split_once('=').unwrap();
                if key == "PATH" {
                    path = Some(value.to_owned());
                }
                assert!(
                    key == "PATH" || INHERITED.contains(&key),
                    "helper inherited {key}"
                );
            }
            assert_eq!(path.as_deref(), Some(SYSTEM_PATH));
        }
        let parser = parser_command("/usr/bin/env").output().unwrap();
        let text = String::from_utf8(parser.stdout).unwrap();
        assert!(text.lines().any(|line| line == "LC_ALL=C"));
    }
}
