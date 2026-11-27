//! Optional, independently versioned Linux graphics provider and title choices.
//!
//! The app-signed requirement pins the package URL, byte counts and SHA-256.
//! Published versions live on the existing read-only Settings share; the VM
//! never executes these x86 files on macOS. Steam consumes choice generations
//! only after a normal client exit. Removing the package requires a stopped VM.
use crate::{
    archive_tool::tar_command,
    setup_control::{SetupControl, SetupProgress},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

pub const DESCRIPTION: &str = "Lets games with a Linux version run it instead of the Windows one.";
pub const DOWNLOAD_HINT: &str = "Download Linux Games in Settings → General → Storage to use this.";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub schema_version: u32,
    pub url: String,
    pub sha256: String,
    pub download_bytes: u64,
    pub installed_bytes: u64,
}

impl Requirement {
    /// Read the immutable requirement from the signed app bundle.
    /// # Errors
    /// Rejects unknown schemas, protocols, zero sizes and malformed checksums.
    pub fn read(path: &Path) -> Result<Self> {
        let requirement: Self = read_json(path, 4096)?;
        requirement.validate()?;
        Ok(requirement)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1
                && valid_hash(&self.sha256)
                && (self.url.starts_with("https://") || self.url.starts_with("file://"))
                && self.download_bytes > 0
                && self.installed_bytes > 0,
            "invalid Linux Games requirement"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Version {
    #[default]
    Windows,
    Linux,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    schema_version: u32,
    generation: String,
    pub installed: Option<String>,
    pub versions: BTreeMap<String, Version>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema_version: 1,
            generation: generation(),
            installed: None,
            versions: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
pub struct LinuxGames {
    settings: PathBuf,
    logs: PathBuf,
}

impl LinuxGames {
    #[must_use]
    pub fn for_disk(disk: &Path) -> Self {
        Self {
            settings: crate::vm_service::guest_settings_dir(disk),
            logs: disk.with_file_name("game-logs"),
        }
    }

    /// # Errors
    /// Rejects invalid or unsafe state instead of silently losing title choices.
    pub fn state(&self) -> Result<State> {
        crate::storage_retention::real_path(&self.settings)?;
        let path = self.settings.join("linux-games.json");
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(State::default());
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let state: State = read_json(&path, 65536)?;
        ensure!(
            state.schema_version == 1
                && state.generation.len() == 32
                && state.generation.bytes().all(|v| v.is_ascii_hexdigit())
                && state.installed.as_deref().is_none_or(valid_hash)
                && state.versions.len() <= 512
                && state.versions.keys().all(|id| valid_appid(id)),
            "invalid Linux Games state"
        );
        Ok(state)
    }

    /// # Errors
    /// Invalid state or missing published files is an error.
    pub fn installed(&self) -> Result<bool> {
        Ok(self.state()?.installed.is_some_and(|hash| {
            self.package_root(&hash)
                .join("graphics_provider.json")
                .is_file()
        }))
    }

    /// Resume an interrupted download on the next app launch.
    /// # Errors
    /// Rejects unsafe partial files and malformed signed requirements.
    pub fn has_partial_download(&self, requirement: &Requirement) -> Result<bool> {
        requirement.validate()?;
        crate::storage_retention::real_path(&self.settings)?;
        let partial = self
            .settings
            .join("linux-games")
            .join(format!("{}.part", requirement.sha256));
        match fs::symlink_metadata(&partial) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
            Ok(_) => {
                regular_file(&partial, requirement.download_bytes)?;
                Ok(fs::metadata(partial)?.len() > 0)
            }
        }
    }

    /// The picker requires positive Steam platform evidence, never a guess.
    /// # Errors
    /// Malformed/nonregular guest metadata is rejected.
    pub fn supports_linux(&self, title: &str) -> Result<bool> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Builds {
            schema_version: u32,
            linux: Vec<String>,
        }
        let appid = crate::vm_service::steam_app_id(title)?.to_string();
        let path = self.logs.join("steam-builds.json");
        if !path.exists() {
            return Ok(false);
        }
        let builds: Builds = read_json(&path, 32768)?;
        ensure!(
            builds.schema_version == 1
                && builds.linux.len() <= 512
                && builds.linux.iter().all(|id| valid_appid(id)),
            "invalid Steam platform report"
        );
        Ok(builds.linux.contains(&appid))
    }

    /// # Errors
    /// Linux requires both a published package and positive title metadata.
    pub fn select(&self, title: &str, version: Version) -> Result<()> {
        let appid = crate::vm_service::steam_app_id(title)?.to_string();
        if version == Version::Linux {
            ensure!(
                self.supports_linux(title)? && self.installed()?,
                "Linux Games is unavailable"
            );
        }
        let mut state = self.state()?;
        state.versions.insert(appid, version);
        self.save(state)
    }

    /// Download/resume, verify, extract, then atomically publish a new version.
    /// Existing files/choices survive any failure. A newer signed requirement
    /// updates the package through this same path without changing selections.
    /// # Errors
    /// Any I/O, cancellation, capacity, integrity or extraction failure.
    pub fn install(&self, requirement: &Requirement, control: &SetupControl) -> Result<()> {
        self.install_with_download_config(requirement, control, |_| {})
    }

    // Tests supply a private CA to this command only; production uses curl's
    // ordinary trust store and the same HTTPS redirect policy as app_updates.
    #[allow(clippy::too_many_lines)] // One transaction owns download, verification and atomic publication.
    fn install_with_download_config(
        &self,
        requirement: &Requirement,
        control: &SetupControl,
        configure: impl Fn(&mut Command),
    ) -> Result<()> {
        requirement.validate()?;
        crate::storage_retention::real_path(&self.settings)?;
        let directory = self.settings.join("linux-games");
        fs::create_dir_all(&directory)?;
        regular_directory(&self.settings)?;
        regular_directory(&directory)?;
        let partial = directory.join(format!("{}.part", requirement.sha256));
        if partial.exists() {
            regular_file(&partial, u64::MAX)?;
        }
        crate::storage_capacity::require_available_bytes(
            &directory,
            requirement
                .download_bytes
                .saturating_add(requirement.installed_bytes)
                .saturating_add(64 * 1024 * 1024),
            "download Linux Games",
        )?;
        let mut restarted = false;
        loop {
            let received = fs::metadata(&partial).map_or(0, |m| m.len());
            if received == requirement.download_bytes {
                break;
            }
            ensure!(
                received < requirement.download_bytes,
                "invalid Linux Games partial size"
            );
            let mut command = limen_host_tools::env::command("/usr/bin/curl");
            command
                .args([
                    // Ignore ~/.curlrc first: it could add a proxy, output or option.
                    "--disable",
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--proto",
                    "=https,file",
                    "--proto-redir",
                    "=https",
                    "--connect-timeout",
                    "30",
                    "--speed-time",
                    "60",
                    "--speed-limit",
                    "1024",
                    "--write-out",
                    "%{http_code}",
                    "--max-filesize",
                ])
                .arg(requirement.download_bytes.to_string())
                .arg("--output")
                .arg(&partial);
            if received > 0 {
                command.args(["--continue-at", "-"]);
            }
            command.arg(&requirement.url);
            configure(&mut command);
            let result = control.run(&mut command, Some((&partial, requirement.download_bytes)))?;
            if result.status.success() {
                break;
            }
            if !restarted && received > 0 && result.status.code() == Some(33) {
                fs::write(&partial, [])?;
                restarted = true;
                continue;
            }
            anyhow::bail!(
                "Linux Games download failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        control.set_progress(SetupProgress::Verifying);
        let mut file = fs::File::open(&partial)?;
        let mut digest = Sha256::new();
        let mut bytes = vec![0; 65536];
        loop {
            control.check_cancelled()?;
            let count = file.read(&mut bytes)?;
            if count == 0 {
                break;
            }
            digest.update(&bytes[..count]);
        }
        if fs::metadata(&partial)?.len() != requirement.download_bytes
            || format!("{:x}", digest.finalize()) != requirement.sha256
        {
            fs::remove_file(&partial)?;
            anyhow::bail!("Linux Games checksum mismatch");
        }
        let versions = directory.join("versions");
        fs::create_dir_all(&versions)?;
        regular_directory(&versions)?;
        let staging = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&versions)?;
        // Check every member's type, path, link target and the expanded size
        // against the signed requirement before anything is written.
        let summary = crate::archive_preflight::preflight(
            &partial,
            &package_limits(requirement.installed_bytes),
            control,
        )
        .context("invalid Linux Games archive")?;
        control.set_progress(SetupProgress::Installing);
        let mut extract = tar_command()?;
        extract
            .arg("-xf")
            .arg(&partial)
            .arg("-C")
            .arg(staging.path());
        crate::archive_preflight::bounded_extraction(&mut extract, &summary);
        let result = control.run(&mut extract, None)?;
        ensure!(result.status.success(), "Linux Games extraction failed");
        validate_tree(staging.path(), staging.path())?;
        ensure!(
            staging.path().join("graphics_provider.json").is_file(),
            "missing Linux graphics provider"
        );
        for abi in ["x86_64-linux-gnu", "i386-linux-gnu"] {
            ensure!(
                staging
                    .path()
                    .join(format!("usr/lib/{abi}/libvulkan_virtio.so"))
                    .is_file(),
                "missing Linux graphics ABI"
            );
        }
        let destination = self.package_root(&requirement.sha256);
        if !destination.exists() {
            fs::rename(staging.path(), &destination)?;
        }
        let mut state = self.state()?;
        state.installed = Some(requirement.sha256.clone());
        self.save(state)?;
        fs::remove_file(partial)?;
        Ok(())
    }

    /// Caller must prove its VM is stopped: no loaded `RootFS` can be unlinked.
    /// Choices are changed before deleting bytes, so an interrupted removal
    /// still returns every managed Linux title to Windows at the next start.
    /// # Errors
    /// Refuses an active VM, unsafe paths or failed state publication/deletion.
    pub fn remove(&self, vm_stopped: bool) -> Result<()> {
        ensure!(vm_stopped, "Linux Games is in use");
        let mut state = self.state()?;
        state.installed = None;
        for version in state.versions.values_mut() {
            *version = Version::Windows;
        }
        self.save(state)?;
        let directory = self.settings.join("linux-games");
        if directory.exists() {
            regular_directory(&directory)?;
            fs::remove_dir_all(directory)?;
        }
        Ok(())
    }

    /// Retire old immutable versions after their VM has released every file.
    /// # Errors
    /// Rejects unsafe version directories or a failed deletion.
    pub fn prune_versions(&self, vm_stopped: bool) -> Result<()> {
        if !vm_stopped {
            return Ok(());
        }
        let active = self.state()?.installed;
        let versions = self.settings.join("linux-games/versions");
        if !versions.exists() {
            return Ok(());
        }
        regular_directory(&versions)?;
        for entry in fs::read_dir(versions)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if valid_hash(name) && active.as_deref() != Some(name) {
                regular_directory(&entry.path())?;
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    fn package_root(&self, hash: &str) -> PathBuf {
        self.settings.join("linux-games/versions").join(hash)
    }

    fn save(&self, mut state: State) -> Result<()> {
        fs::create_dir_all(&self.settings)?;
        regular_directory(&self.settings)?;
        state.generation = generation();
        let mut temporary = tempfile::NamedTempFile::new_in(&self.settings)?;
        serde_json::to_writer(&mut temporary, &state)?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        temporary.persist(self.settings.join("linux-games.json"))?;
        Ok(())
    }
}

fn generation() -> String {
    let unique = format!("{}-{:?}", std::process::id(), std::time::SystemTime::now());
    format!("{:x}", Sha256::digest(unique.as_bytes()))[..32].into()
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn valid_appid(value: &str) -> bool {
    !value.starts_with('0') && value.parse::<u32>().is_ok_and(|id| id > 0)
}
fn regular_directory(path: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.file_type().is_dir(),
        "unsafe Linux Games directory"
    );
    Ok(())
}
fn regular_file(path: &Path, max: u64) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(
        info.file_type().is_file() && info.len() <= max,
        "invalid Linux Games file"
    );
    Ok(())
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path, limit: u64) -> Result<T> {
    regular_file(path, limit)?;
    serde_json::from_slice(&fs::read(path)?).context("invalid Linux Games JSON")
}
/// Linux Games legitimately carries folders and contained library links.
/// The signed requirement's `installed_bytes` bounds the regular-file bytes.
fn package_limits(installed_bytes: u64) -> crate::archive_preflight::ArchiveLimits {
    crate::archive_preflight::ArchiveLimits {
        max_entries: 65_536,
        max_expanded_bytes: installed_bytes,
        max_depth: 64,
        allow_directories: true,
        allow_links: true,
    }
}

// Defence in depth after extraction: preflight already rejected escaping
// links and special entries, and this re-checks what tar actually wrote.
fn validate_tree(root: &Path, directory: &Path) -> Result<()> {
    let base = root.canonicalize()?;
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let info = fs::symlink_metadata(&path)?;
        if info.file_type().is_symlink() {
            ensure!(
                path.canonicalize()?.starts_with(&base),
                "Linux Games link escapes package"
            );
        } else if info.is_dir() {
            validate_tree(root, &path)?;
        } else {
            ensure!(info.is_file(), "unsupported Linux Games file type");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "linux_games_https_tests.rs"]
mod https_tests;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn package(root: &Path, name: &str) -> Requirement {
        let payload = root.join(name);
        fs::create_dir_all(&payload).unwrap();
        fs::write(payload.join("graphics_provider.json"), "{}").unwrap();
        for abi in ["x86_64-linux-gnu", "i386-linux-gnu"] {
            let path = payload.join(format!("usr/lib/{abi}"));
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("libvulkan_virtio.so"), name.as_bytes()).unwrap();
        }
        let archive = root.join(format!("{name}.tar"));
        assert!(
            Command::new("/usr/bin/tar")
                .arg("-cf")
                .arg(&archive)
                .arg("-C")
                .arg(&payload)
                .arg(".")
                .status()
                .unwrap()
                .success()
        );
        Requirement {
            schema_version: 1,
            url: format!("file://{}", archive.display()),
            sha256: format!("{:x}", Sha256::digest(fs::read(&archive).unwrap())),
            download_bytes: fs::metadata(archive).unwrap().len(),
            installed_bytes: 1024,
        }
    }

    #[test]
    fn optional_install_update_failure_and_remove_preserve_choices_and_require_integrity() {
        let temp = tempfile::tempdir().unwrap();
        let linux = LinuxGames::for_disk(&temp.path().join("machine/runtime.ext4"));
        fs::create_dir_all(&linux.logs).unwrap();
        fs::write(
            linux.logs.join("steam-builds.json"),
            br#"{"schema_version":1,"linux":["380840"]}"#,
        )
        .unwrap();
        assert_eq!(linux.state().unwrap().versions.get("380840"), None);
        assert!(linux.select("steam-380840", Version::Linux).is_err());
        let first = package(temp.path(), "first");
        linux.install(&first, &SetupControl::default()).unwrap();
        assert!(linux.installed().unwrap());
        assert!(linux.select("steam-440", Version::Linux).is_err());
        linux.select("steam-380840", Version::Linux).unwrap();
        let second = package(temp.path(), "second");
        linux.install(&second, &SetupControl::default()).unwrap();
        assert_eq!(linux.state().unwrap().versions["380840"], Version::Linux);
        linux.prune_versions(false).unwrap();
        assert!(linux.package_root(&first.sha256).exists());
        linux.prune_versions(true).unwrap();
        assert!(!linux.package_root(&first.sha256).exists());
        assert!(linux.package_root(&second.sha256).exists());
        let mut corrupt = first.clone();
        corrupt.sha256 = "a".repeat(64);
        assert!(linux.install(&corrupt, &SetupControl::default()).is_err());
        assert_eq!(linux.state().unwrap().installed, Some(second.sha256));
        assert!(linux.remove(false).is_err());
        assert!(linux.installed().unwrap());
        linux.remove(true).unwrap();
        assert!(!linux.installed().unwrap());
        assert_eq!(linux.state().unwrap().versions["380840"], Version::Windows);
        assert!(!linux.settings.join("linux-games").exists());
    }

    fn crafted_requirement(root: &Path, name: &str, archive: &[u8], installed: u64) -> Requirement {
        let path = root.join(format!("{name}.tar"));
        fs::write(&path, archive).unwrap();
        Requirement {
            schema_version: 1,
            url: format!("file://{}", path.display()),
            sha256: format!("{:x}", Sha256::digest(archive)),
            download_bytes: archive.len() as u64,
            installed_bytes: installed,
        }
    }

    #[test]
    fn crafted_archives_are_rejected_before_extraction() {
        use crate::archive_preflight::tests::Crafted;
        let valid = || {
            Crafted::new()
                .entry("graphics_provider.json", b'0', "", b"{}")
                .entry(
                    "usr/lib/x86_64-linux-gnu/libvulkan_virtio.so",
                    b'0',
                    "",
                    b"a",
                )
                .entry("usr/lib/i386-linux-gnu/libvulkan_virtio.so", b'0', "", b"b")
        };
        let temp = tempfile::tempdir().unwrap();
        let linux = LinuxGames::for_disk(&temp.path().join("machine/runtime.ext4"));
        let cases = [
            (
                "absolute",
                valid().entry("/tmp/limen-escape", b'0', "", b"x").finish(),
                1024,
            ),
            (
                "dotdot",
                valid().entry("../escape", b'0', "", b"x").finish(),
                1024,
            ),
            (
                "symlink",
                valid().entry("out", b'2', "/etc", b"").finish(),
                1024,
            ),
            (
                "relative-link",
                valid().entry("a/out", b'2', "../../x", b"").finish(),
                1024,
            ),
            (
                "hardlink",
                valid().entry("h", b'1', "/etc/passwd", b"").finish(),
                1024,
            ),
            ("device", valid().entry("dev", b'3', "", b"").finish(), 1024),
            ("fifo", valid().entry("fifo", b'6', "", b"").finish(), 1024),
            (
                "through-link",
                valid()
                    .entry("l", b'2', "usr", b"")
                    .entry("l/x", b'0', "", b"x")
                    .finish(),
                1024,
            ),
            (
                "too-large",
                valid().entry("big", b'0', "", &[0; 2048]).finish(),
                1024,
            ),
        ];
        for (name, archive, installed) in cases {
            let requirement = crafted_requirement(temp.path(), name, &archive, installed);
            let error = linux
                .install(&requirement, &SetupControl::default())
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("invalid Linux Games archive"),
                "{name}: {error:#}"
            );
            // Nothing was extracted or published, and no choice changed.
            let versions = linux.settings.join("linux-games/versions");
            assert_eq!(fs::read_dir(&versions).unwrap().count(), 0, "{name}");
            assert!(!linux.installed().unwrap());
        }
        assert!(!Path::new("/tmp/limen-escape").exists());
        let requirement = crafted_requirement(temp.path(), "valid", &valid().finish(), 1024);
        linux
            .install(&requirement, &SetupControl::default())
            .unwrap();
        assert!(linux.installed().unwrap());
    }

    #[test]
    fn package_validation_rejects_links_outside_the_read_only_provider() {
        let temp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/etc/passwd", temp.path().join("outside")).unwrap();
        assert!(validate_tree(temp.path(), temp.path()).is_err());
    }
}
