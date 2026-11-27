//! Seatbelt policy for the native renderer process tree (ISO-01 step 1).
//!
//! libvirglrenderer, inside the VMM, starts the render server by executing
//! `RENDER_SERVER_EXEC_PATH`. When the renderer sandbox is enabled, that path
//! names this launcher instead. The launcher derives a deny-by-default
//! profile from the environment it is given, applies it to itself and then
//! executes the real server named by [`SERVER_VAR`]. Seatbelt is inherited
//! across fork, exec and `posix_spawn`, so every Venus/Neptune worker and the
//! `KosmicKrisp` MSC compile worker run under the same profile.
//!
//! The policy is derived from the same variables the renderer already reads
//! (loader paths, Vulkan libraries, cache and diagnostic directories), so the
//! app and the developer launcher share one source of truth. Read access is
//! limited to those library roots and system paths; write access to the
//! renderer's caches and explicitly named diagnostic outputs. No user share,
//! disk image or network access is granted.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt::Write as _,
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};

/// Selects the sandbox mode. Absent or `off` means the launcher is not used.
pub const MODE_VAR: &str = "LIMEN_RENDERER_SANDBOX";
/// Absolute path of the real `virgl_render_server` to execute.
pub const SERVER_VAR: &str = "LIMEN_RENDERER_SANDBOX_SERVER";
/// Extra colon-separated read-only directories for diagnostics.
pub const EXTRA_READ_VAR: &str = "LIMEN_RENDERER_SANDBOX_READ";
/// Extra colon-separated writable directories for diagnostics.
pub const EXTRA_WRITE_VAR: &str = "LIMEN_RENDERER_SANDBOX_WRITE";
/// The variable libvirglrenderer's proxy executes.
pub const RENDER_SERVER_EXEC_PATH: &str = "RENDER_SERVER_EXEC_PATH";
/// Prefix of every stderr record the launcher writes.
pub const LOG_PREFIX: &str = "LIMEN_RENDERER_SANDBOX";

/// Static rules shipped with the launcher binary. Embedding them means the
/// signed launcher, not a writable resource, decides the profile.
pub const STATIC_PROFILE: &str = include_str!("../../../config/macos/renderer-sandbox.sb");

/// Directory loader variables. Their entries become read-only roots.
const LOADER_DIRECTORY_VARS: &[&str] = &[
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FALLBACK_FRAMEWORK_PATH",
];
/// Single native library files the renderer opens; their directories become
/// read-only roots. `VIRGL_VULKAN_LIBRARY_<LANE>` is matched by prefix.
const LIBRARY_FILE_VARS: &[&str] = &[
    "VIRGL_VULKAN_LIBRARY",
    "NPT_D3D11_LIBRARY_PATH",
    "NPT_DXGI_LIBRARY_PATH",
    "LIMEN_KK_MSC_DYLIB",
];
const VULKAN_LIBRARY_PREFIX: &str = "VIRGL_VULKAN_LIBRARY_";
/// Colon-separated Vulkan ICD manifests read by the loader.
const MANIFEST_VARS: &[&str] = &["VK_DRIVER_FILES", "VK_ICD_FILENAMES"];
/// Individual input files the renderer reads.
const READ_FILE_VARS: &[&str] = &["LIMEN_KK_GPL_POLICY_FILE"];
/// Writable directories the patched renderer and drivers use.
const WRITE_DIRECTORY_VARS: &[&str] = &[
    "LIMEN_FRAME_TIMELINE_DIR",
    "LIMEN_RENDERER_DEVICE_LOSS_DIR",
    "LIMEN_KK_MSC_DUMP_DIR",
];
/// Writable diagnostic files.
const WRITE_FILE_VARS: &[&str] = &[
    "LIMEN_MVK_RESOURCE_TRACE_FILE",
    "LIMEN_MVK_SEMAPHORE_TRACE_FILE",
    "DYLD_PRINT_TO_FILE",
];
/// Venus persistent pipeline cache root; `0` disables it. When unset the
/// renderer uses `$HOME/Library/Caches/Limen/Shaders/v1`
/// (`tools/limen_pipeline_cache.h`); keep these in step.
const PIPELINE_CACHE_VAR: &str = "LIMEN_VKR_CACHE_DIR";
const PIPELINE_CACHE_DEFAULT: &str = "Library/Caches/Limen/Shaders/v1";
/// `KosmicKrisp` resolves its compile worker relative to its own library
/// (`patches/kosmickrisp/0120-msc-worker-fault-containment.patch`); the app
/// bundle places it beside the server.
const MSC_WORKER: &str = "limen-msc-compile-worker";
/// Metal's per-user shader caches below `DARWIN_USER_CACHE_DIR`.
const METAL_CACHE_DIRECTORIES: &[&str] = &["com.apple.metal", "com.apple.metalfe"];

/// What the launcher does with the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The launcher is not used; the server runs unsandboxed as before.
    Off,
    /// Apply the profile with an allowing default that reports every
    /// operation the explicit rules do not cover.
    Report,
    /// Apply the profile with a denying default.
    Enforce,
}

impl Mode {
    /// Parse the [`MODE_VAR`] value.
    ///
    /// # Errors
    /// Rejects anything other than `off`, `report` or `enforce`.
    pub fn parse(value: Option<&OsStr>) -> Result<Self, PolicyError> {
        match value.map(OsStr::to_str) {
            None | Some(Some("off")) => Ok(Self::Off),
            Some(Some("report")) => Ok(Self::Report),
            Some(Some("enforce")) => Ok(Self::Enforce),
            Some(other) => Err(PolicyError::Mode(other.unwrap_or("<non-UTF-8>").to_owned())),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Report => "report",
            Self::Enforce => "enforce",
        }
    }
}

/// A rejected launch configuration. The launcher fails closed on all of them.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("{MODE_VAR} must be off, report or enforce, not {0:?}")]
    Mode(String),
    #[error("{MODE_VAR} is off; point {RENDER_SERVER_EXEC_PATH} at the server instead")]
    Disabled,
    #[error("{SERVER_VAR} is not set")]
    MissingServer,
    #[error("{name} path must be absolute: {path}")]
    Relative { name: String, path: String },
    #[error("{name} path cannot be embedded in a sandbox profile: {path}")]
    Unrepresentable { name: String, path: String },
    #[error("{name} path {path} could not be resolved: {reason}")]
    Unresolved {
        name: String,
        path: String,
        reason: String,
    },
    #[error("{SERVER_VAR} names the sandbox launcher itself: {0}")]
    Recursive(String),
    #[error("Vulkan manifest {path} is invalid: {reason}")]
    Manifest { path: String, reason: String },
}

/// Host facts that do not come from the environment.
#[derive(Debug, Clone, Default)]
pub struct Host {
    /// `confstr(_CS_DARWIN_USER_CACHE_DIR)`, when known.
    pub darwin_user_cache: Option<PathBuf>,
}

/// The resolved allowlist for one launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub mode: Mode,
    pub server: PathBuf,
    pub read_roots: BTreeSet<PathBuf>,
    pub read_files: BTreeSet<PathBuf>,
    pub write_roots: BTreeSet<PathBuf>,
    pub write_files: BTreeSet<PathBuf>,
    pub exec: BTreeSet<PathBuf>,
}

type Environment = BTreeMap<OsString, OsString>;

impl Policy {
    /// Build the policy from the launcher's environment.
    ///
    /// # Errors
    /// Fails when the mode is off or invalid, the server is missing, or any
    /// named path is relative, unresolvable or cannot be quoted in SBPL.
    pub fn from_environment(environment: &Environment, host: &Host) -> Result<Self, PolicyError> {
        let mode = Mode::parse(
            environment
                .get(OsStr::new(MODE_VAR))
                .map(OsString::as_os_str),
        )?;
        if mode == Mode::Off {
            return Err(PolicyError::Disabled);
        }
        let server = environment
            .get(OsStr::new(SERVER_VAR))
            .ok_or(PolicyError::MissingServer)?;
        let server = resolve(SERVER_VAR, Path::new(server))?;
        let mut policy = Self {
            mode,
            server: server.clone(),
            read_roots: BTreeSet::new(),
            read_files: BTreeSet::new(),
            write_roots: BTreeSet::new(),
            write_files: BTreeSet::new(),
            exec: BTreeSet::from([server.clone()]),
        };
        if let Some(directory) = server.parent() {
            policy.read_roots.insert(directory.to_owned());
            policy.exec.insert(directory.join(MSC_WORKER));
        }
        for &name in LOADER_DIRECTORY_VARS {
            for entry in list(environment, name) {
                policy.read_roots.insert(resolve(name, &entry)?);
            }
        }
        for (name, value) in environment {
            let Some(name) = name.to_str() else { continue };
            if LIBRARY_FILE_VARS.contains(&name) || name.starts_with(VULKAN_LIBRARY_PREFIX) {
                policy.add_library(name, Path::new(value))?;
            }
        }
        for &name in MANIFEST_VARS {
            for manifest in list(environment, name) {
                policy.add_manifest(name, &manifest)?;
            }
        }
        for &name in READ_FILE_VARS {
            if let Some(value) = environment.get(OsStr::new(name)) {
                policy.read_files.insert(resolve(name, Path::new(value))?);
            }
        }
        for entry in list(environment, EXTRA_READ_VAR) {
            policy.read_roots.insert(resolve(EXTRA_READ_VAR, &entry)?);
        }
        policy.add_writable(environment, host)?;
        Ok(policy)
    }

    fn add_library(&mut self, name: &str, library: &Path) -> Result<(), PolicyError> {
        let resolved = resolve(name, library)?;
        // dyld opens the named path and the driver resolves its own real path;
        // both directories must be readable when a symlink crosses them.
        for path in [absolute(name, library)?, resolved.clone()] {
            if let Some(directory) = path.parent() {
                self.read_roots.insert(directory.to_owned());
            }
        }
        if let Some(root) = resolved.parent().and_then(Path::parent) {
            self.exec.insert(root.join("bin").join(MSC_WORKER));
        }
        Ok(())
    }

    fn add_manifest(&mut self, name: &str, manifest: &Path) -> Result<(), PolicyError> {
        let resolved = resolve(name, manifest)?;
        self.read_files.insert(resolved.clone());
        let failure = |reason: String| PolicyError::Manifest {
            path: resolved.display().to_string(),
            reason,
        };
        let bytes = std::fs::read(&resolved).map_err(|error| failure(error.to_string()))?;
        let document: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| failure(error.to_string()))?;
        let library = document
            .pointer("/ICD/library_path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| failure("ICD.library_path is missing".to_owned()))?;
        let library = Path::new(library);
        if library.is_absolute() {
            self.add_library(name, library)
        } else if library.components().count() > 1 {
            let directory = resolved.parent().unwrap_or(Path::new("/"));
            self.add_library(name, &directory.join(library))
        } else {
            // A bare file name is a dyld search, covered by the loader roots.
            Ok(())
        }
    }

    fn add_writable(&mut self, environment: &Environment, host: &Host) -> Result<(), PolicyError> {
        for &name in WRITE_DIRECTORY_VARS {
            if let Some(value) = environment.get(OsStr::new(name)) {
                self.write_roots.insert(resolve(name, Path::new(value))?);
            }
        }
        for &name in WRITE_FILE_VARS {
            if let Some(value) = environment.get(OsStr::new(name)) {
                self.write_files.insert(resolve(name, Path::new(value))?);
            }
        }
        match environment.get(OsStr::new(PIPELINE_CACHE_VAR)) {
            Some(value) if value == "0" => {}
            Some(value) => {
                self.write_roots
                    .insert(resolve(PIPELINE_CACHE_VAR, Path::new(value))?);
            }
            None => {
                // The renderer silently disables the cache without an
                // absolute HOME, so the sandbox grants nothing either.
                if let Some(home) = environment.get(OsStr::new("HOME"))
                    && Path::new(home).is_absolute()
                {
                    let cache = Path::new(home).join(PIPELINE_CACHE_DEFAULT);
                    self.write_roots.insert(resolve("HOME", &cache)?);
                }
            }
        }
        if let Some(cache) = &host.darwin_user_cache {
            for directory in METAL_CACHE_DIRECTORIES {
                self.write_roots
                    .insert(resolve("DARWIN_USER_CACHE_DIR", &cache.join(directory))?);
            }
        }
        for entry in list(environment, EXTRA_WRITE_VAR) {
            self.write_roots.insert(resolve(EXTRA_WRITE_VAR, &entry)?);
        }
        Ok(())
    }

    /// Render the complete SBPL profile.
    #[must_use]
    pub fn profile(&self) -> String {
        let mut profile = String::from("(version 1)\n");
        let _ = writeln!(
            profile,
            ";; Limen renderer sandbox, mode {}",
            self.mode.as_str()
        );
        profile.push_str(match self.mode {
            Mode::Report => "(allow default (with report))\n",
            Mode::Off | Mode::Enforce => "(deny default)\n",
        });
        profile.push_str(STATIC_PROFILE);
        profile.push_str("\n;; Generated from the launch environment.\n");
        // dyld maps non-system libraries executable; writable roots never are.
        rule(
            &mut profile,
            "file-read* file-map-executable",
            "subpath",
            &self.read_roots,
        );
        rule(&mut profile, "file-read*", "literal", &self.read_files);
        rule(
            &mut profile,
            "file-read* file-write*",
            "subpath",
            &self.write_roots,
        );
        rule(
            &mut profile,
            "file-read* file-write*",
            "literal",
            &self.write_files,
        );
        rule(
            &mut profile,
            "process-exec file-read* file-map-executable",
            "literal",
            &self.exec,
        );
        // dyld and realpath walk every ancestor of the granted paths.
        let ancestors: BTreeSet<PathBuf> = self
            .read_roots
            .iter()
            .chain(&self.read_files)
            .chain(&self.write_roots)
            .chain(&self.write_files)
            .chain(&self.exec)
            .flat_map(|path| path.ancestors().skip(1).map(Path::to_owned))
            .collect();
        rule(&mut profile, "file-read-metadata", "literal", &ancestors);
        profile
    }

    /// SHA-256 of [`Policy::profile`], recorded with every launch.
    #[must_use]
    pub fn profile_sha256(&self) -> String {
        let digest = Sha256::digest(self.profile().as_bytes());
        digest
            .iter()
            .fold(String::with_capacity(64), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
    }

    /// One-line launch record for the renderer's stderr.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "mode={}:profile_sha256={}:server={}:read_roots={}:read_files={}:write_roots={}:write_files={}:exec={}",
            self.mode.as_str(),
            self.profile_sha256(),
            self.server.display(),
            self.read_roots.len(),
            self.read_files.len(),
            self.write_roots.len(),
            self.write_files.len(),
            self.exec.len(),
        )
    }
}

fn rule(profile: &mut String, operations: &str, filter: &str, paths: &BTreeSet<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let _ = writeln!(profile, "(allow {operations}");
    for path in paths {
        // Every path was checked by `representable` when it was resolved.
        let _ = writeln!(profile, "    ({filter} \"{}\")", path.display());
    }
    profile.push_str(")\n");
}

fn list(environment: &Environment, name: &str) -> Vec<PathBuf> {
    environment
        .get(OsStr::new(name))
        .map(|value| {
            std::env::split_paths(value)
                .filter(|entry| !entry.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn absolute(name: &str, path: &Path) -> Result<PathBuf, PolicyError> {
    if !path.is_absolute() {
        return Err(PolicyError::Relative {
            name: name.to_owned(),
            path: path.display().to_string(),
        });
    }
    representable(name, path)?;
    Ok(path.to_owned())
}

/// Resolve symlinks in the longest existing prefix, because Seatbelt matches
/// real vnode paths (`/tmp` is `/private/tmp`). A missing suffix, such as a
/// cache directory the renderer creates later, is appended unchanged but may
/// not contain `..`.
///
/// # Errors
/// Rejects relative or unrepresentable paths and unresolvable prefixes.
pub fn resolve(name: &str, path: &Path) -> Result<PathBuf, PolicyError> {
    let path = absolute(name, path)?;
    let mut existing = path.as_path();
    let mut missing = Vec::new();
    let resolved = loop {
        match std::fs::canonicalize(existing) {
            Ok(resolved) => break resolved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(file)) = (existing.parent(), existing.file_name()) else {
                    return Err(unresolved(name, &path, &error.to_string()));
                };
                missing.push(file.to_owned());
                existing = parent;
            }
            Err(error) => return Err(unresolved(name, &path, &error.to_string())),
        }
    };
    let mut resolved = resolved;
    for component in missing.iter().rev() {
        if Path::new(component)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(unresolved(
                name,
                &path,
                "missing suffix is not a plain name",
            ));
        }
        resolved.push(component);
    }
    representable(name, &resolved)?;
    Ok(resolved)
}

fn unresolved(name: &str, path: &Path, reason: &str) -> PolicyError {
    PolicyError::Unresolved {
        name: name.to_owned(),
        path: path.display().to_string(),
        reason: reason.to_owned(),
    }
}

/// SBPL string literals are double-quoted with backslash escapes. Rather than
/// escape, refuse anything that would need it.
fn representable(name: &str, path: &Path) -> Result<(), PolicyError> {
    let reject = || PolicyError::Unrepresentable {
        name: name.to_owned(),
        path: path.display().to_string(),
    };
    let text = path.to_str().ok_or_else(reject)?;
    if text
        .chars()
        .any(|c| c == '"' || c == '\\' || c.is_control())
    {
        return Err(reject());
    }
    Ok(())
}

/// Ensure the configured server is not this launcher, which would loop.
///
/// # Errors
/// Returns [`PolicyError::Recursive`] when both resolve to the same file.
pub fn check_not_launcher(policy: &Policy, launcher: &Path) -> Result<(), PolicyError> {
    match std::fs::canonicalize(launcher) {
        Ok(launcher) if launcher == policy.server => {
            Err(PolicyError::Recursive(policy.server.display().to_string()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(pairs: &[(&str, &Path)]) -> Environment {
        pairs
            .iter()
            .map(|(key, value)| (OsString::from(key), value.as_os_str().to_owned()))
            .collect()
    }

    /// Rule lines, ignoring `;;` comments, that start with `prefix`.
    fn rules<'a>(profile: &'a str, prefix: &str) -> Vec<&'a str> {
        profile
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with(prefix))
            .collect()
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        root: PathBuf,
        server: PathBuf,
    }

    fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let server = root.join("bundle/MacOS/virgl_render_server");
        std::fs::create_dir_all(server.parent().unwrap()).unwrap();
        std::fs::write(&server, b"").unwrap();
        Fixture {
            _directory: directory,
            root,
            server,
        }
    }

    fn base(fixture: &Fixture, mode: &str) -> Environment {
        let mut environment = environment(&[(SERVER_VAR, &fixture.server)]);
        environment.insert(MODE_VAR.into(), mode.into());
        environment
    }

    #[test]
    fn mode_defaults_off_and_rejects_unknown_values() {
        assert_eq!(Mode::parse(None), Ok(Mode::Off));
        assert_eq!(Mode::parse(Some(OsStr::new("off"))), Ok(Mode::Off));
        assert_eq!(Mode::parse(Some(OsStr::new("report"))), Ok(Mode::Report));
        assert_eq!(Mode::parse(Some(OsStr::new("enforce"))), Ok(Mode::Enforce));
        assert!(Mode::parse(Some(OsStr::new("1"))).is_err());
        assert!(Mode::parse(Some(OsStr::new("Enforce"))).is_err());
    }

    #[test]
    fn off_or_missing_server_fails_closed() {
        let fixture = fixture();
        let host = Host::default();
        assert_eq!(
            Policy::from_environment(&base(&fixture, "off"), &host),
            Err(PolicyError::Disabled)
        );
        let mut environment = base(&fixture, "enforce");
        environment.remove(OsStr::new(SERVER_VAR));
        assert_eq!(
            Policy::from_environment(&environment, &host),
            Err(PolicyError::MissingServer)
        );
    }

    #[test]
    fn enforce_profile_denies_by_default_and_grants_only_derived_paths() {
        let fixture = fixture();
        let frameworks = fixture.root.join("bundle/Frameworks");
        std::fs::create_dir_all(&frameworks).unwrap();
        let moltenvk = frameworks.join("libMoltenVK.dylib");
        std::fs::write(&moltenvk, b"").unwrap();
        let home = fixture.root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut environment = base(&fixture, "enforce");
        environment.insert("DYLD_LIBRARY_PATH".into(), frameworks.clone().into());
        environment.insert("VIRGL_VULKAN_LIBRARY_MOLTENVK".into(), moltenvk.into());
        environment.insert("HOME".into(), home.clone().into());
        environment.insert(
            "UNRELATED_PATH".into(),
            concat!("/Us", "ers/someone/Documents").into(),
        );
        let host = Host {
            darwin_user_cache: Some(fixture.root.join("var/C")),
        };
        let policy = Policy::from_environment(&environment, &host).unwrap();
        let profile = policy.profile();

        assert!(profile.starts_with("(version 1)\n"));
        assert_eq!(rules(&profile, "(deny default"), ["(deny default)"]);
        assert!(rules(&profile, "(allow default").is_empty());
        assert!(profile.contains(STATIC_PROFILE));
        assert!(
            rules(&profile, "(allow network").is_empty(),
            "no network rule may be granted"
        );
        assert!(!profile.contains(concat!("/Us", "ers/someone")));
        assert!(policy.read_roots.contains(&frameworks));
        assert!(policy.read_roots.contains(fixture.server.parent().unwrap()));
        assert!(
            policy
                .write_roots
                .contains(&home.join(PIPELINE_CACHE_DEFAULT))
        );
        assert!(
            policy
                .write_roots
                .contains(&fixture.root.join("var/C/com.apple.metal"))
        );
        assert!(!policy.write_roots.iter().any(|root| root == &home));
        assert!(policy.exec.contains(&fixture.server));
        assert!(
            policy
                .exec
                .contains(&fixture.root.join("bundle/bin").join(MSC_WORKER))
        );
        assert!(
            policy
                .exec
                .contains(&fixture.root.join("bundle/MacOS").join(MSC_WORKER))
        );
        assert!(profile.contains("(allow process-exec file-read* file-map-executable\n"));
        assert!(
            rules(
                &profile,
                "(allow file-read* file-write* file-map-executable"
            )
            .is_empty(),
            "writable roots must not be executable"
        );
        assert!(profile.contains(&format!("(literal \"{}\")", fixture.server.display())));
        // Ancestors get metadata only, never contents.
        assert!(profile.contains(&format!("(literal \"{}\")", fixture.root.display())));
        assert!(!profile.contains(&format!("(subpath \"{}\")", fixture.root.display())));
        assert_eq!(policy.profile_sha256().len(), 64);
        assert!(policy.summary().starts_with("mode=enforce:profile_sha256="));
    }

    #[test]
    fn report_profile_allows_by_default_with_reporting() {
        let fixture = fixture();
        let policy = Policy::from_environment(&base(&fixture, "report"), &Host::default()).unwrap();
        let profile = policy.profile();
        assert_eq!(
            rules(&profile, "(allow default"),
            ["(allow default (with report))"]
        );
        assert!(rules(&profile, "(deny default").is_empty());
    }

    #[test]
    fn pipeline_cache_follows_renderer_rules() {
        let fixture = fixture();
        let mut environment = base(&fixture, "enforce");
        environment.insert(PIPELINE_CACHE_VAR.into(), "0".into());
        environment.insert("HOME".into(), fixture.root.clone().into());
        let policy = Policy::from_environment(&environment, &Host::default()).unwrap();
        assert!(policy.write_roots.is_empty());

        let cache = fixture.root.join("explicit-cache");
        environment.insert(PIPELINE_CACHE_VAR.into(), cache.clone().into());
        let policy = Policy::from_environment(&environment, &Host::default()).unwrap();
        assert_eq!(policy.write_roots, BTreeSet::from([cache]));

        environment.remove(OsStr::new(PIPELINE_CACHE_VAR));
        environment.insert("HOME".into(), "relative".into());
        let policy = Policy::from_environment(&environment, &Host::default()).unwrap();
        assert!(policy.write_roots.is_empty());
    }

    #[test]
    fn manifest_library_directory_is_readable() {
        let fixture = fixture();
        let kk = fixture.root.join("kosmickrisp");
        std::fs::create_dir_all(kk.join("icd.d")).unwrap();
        std::fs::create_dir_all(kk.join("lib")).unwrap();
        std::fs::write(kk.join("lib/libvulkan_kosmickrisp.dylib"), b"").unwrap();
        let manifest = kk.join("icd.d/kosmickrisp.json");
        std::fs::write(
            &manifest,
            br#"{"file_format_version":"1.0.0","ICD":{"library_path":"../lib/libvulkan_kosmickrisp.dylib"}}"#,
        )
        .unwrap();
        let mut environment = base(&fixture, "enforce");
        environment.insert("VK_DRIVER_FILES".into(), manifest.clone().into());
        let policy = Policy::from_environment(&environment, &Host::default()).unwrap();
        assert!(policy.read_files.contains(&manifest));
        assert!(policy.read_roots.contains(&kk.join("lib")));
        assert!(policy.exec.contains(&kk.join("bin").join(MSC_WORKER)));

        std::fs::write(&manifest, b"{}").unwrap();
        assert!(matches!(
            Policy::from_environment(&environment, &Host::default()),
            Err(PolicyError::Manifest { .. })
        ));
    }

    #[test]
    fn symlinked_paths_resolve_to_their_real_location() {
        let fixture = fixture();
        let real = fixture.root.join("real-lib");
        std::fs::create_dir_all(&real).unwrap();
        let link = fixture.root.join("link-lib");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut environment = base(&fixture, "enforce");
        environment.insert("DYLD_LIBRARY_PATH".into(), link.into());
        let policy = Policy::from_environment(&environment, &Host::default()).unwrap();
        assert!(policy.read_roots.contains(&real));
    }

    #[test]
    fn unsafe_paths_are_rejected_not_escaped() {
        let fixture = fixture();
        for bad in [
            "relative/lib",
            "/tmp/with\"quote",
            "/tmp/back\\slash",
            "/tmp/new\nline",
        ] {
            let mut environment = base(&fixture, "enforce");
            environment.insert("DYLD_LIBRARY_PATH".into(), bad.into());
            assert!(
                Policy::from_environment(&environment, &Host::default()).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let mut environment = base(&fixture, "enforce");
        environment.insert(
            EXTRA_WRITE_VAR.into(),
            fixture.root.join("missing/../escape").into(),
        );
        assert!(Policy::from_environment(&environment, &Host::default()).is_err());
    }

    #[test]
    fn launcher_cannot_name_itself_as_server() {
        let fixture = fixture();
        let policy =
            Policy::from_environment(&base(&fixture, "enforce"), &Host::default()).unwrap();
        assert!(check_not_launcher(&policy, &fixture.server).is_err());
        assert!(check_not_launcher(&policy, &fixture.root).is_ok());
    }
}
