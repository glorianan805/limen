use anyhow::{Context, Result, bail};
use clap::Parser;
use limen_core::{
    RuntimeCapabilities, STEAM_LIBRARY_REPORT_SCHEMA_VERSION, SteamClientEvidence,
    SteamInstalledTitle, SteamLibraryReport,
};
use limen_protocol::{
    AgentFeature, Message, PROTOCOL_VERSION, RemoteError, Request, RequestCommand, Response,
    ResponseBody, ResponsePayload, read_message, write_message,
};
use std::{
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MAX_CLIPBOARD_TEXT_BYTES: usize = 64 * 1024;

#[cfg(target_os = "linux")]
fn set_gamepads(pads: &limen_protocol::GamepadSnapshot) -> Result<(), String> {
    let send = || -> Result<()> {
        use std::os::unix::net::UnixStream;
        anyhow::ensure!(
            limen_protocol::valid_gamepads(pads),
            "invalid controller state"
        );
        let mut stream = UnixStream::connect("/run/limen/gamepads.sock")?;
        stream.set_read_timeout(Some(std::time::Duration::from_millis(100)))?;
        stream.set_write_timeout(Some(std::time::Duration::from_millis(100)))?;
        stream.write_all(&serde_json::to_vec(pads)?)?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut reply = String::new();
        stream.take(1024).read_to_string(&mut reply)?;
        anyhow::ensure!(reply == "ok", "controller bridge: {reply}");
        Ok(())
    };
    send().map_err(|error| format!("{error:#}"))
}

#[cfg(not(target_os = "linux"))]
fn set_gamepads(_: &limen_protocol::GamepadSnapshot) -> Result<(), String> {
    Err("controller forwarding requires Linux".into())
}

#[cfg(target_os = "linux")]
fn window_control(
    request: &limen_protocol::WindowRequest,
) -> Result<limen_protocol::WindowReport, String> {
    use std::os::unix::net::UnixStream;
    let run = || -> Result<limen_protocol::WindowReport> {
        let mut stream = UnixStream::connect("/run/user/1000/limen-windows.sock")?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(std::time::Duration::from_secs(1)))?;
        let mut bytes = serde_json::to_vec(request)?;
        anyhow::ensure!(bytes.len() <= 4096, "window request too large");
        bytes.push(b'\n');
        stream.write_all(&bytes)?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut bytes = Vec::new();
        stream.take(512 * 1024 + 1).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= 512 * 1024, "window report too large");
        Ok(serde_json::from_slice(&bytes)?)
    };
    run().map_err(|error| format!("Guest window control unavailable: {error:#}"))
}

#[cfg(not(target_os = "linux"))]
fn window_control(
    _: &limen_protocol::WindowRequest,
) -> Result<limen_protocol::WindowReport, String> {
    Err("Window control requires the Linux desktop".into())
}

fn read_display_report(path: &Path, pacing: &Path) -> Option<Box<limen_core::GuestDisplayReport>> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.modified().ok()?.elapsed().ok()? > std::time::Duration::from_secs(2) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let mut report: limen_core::GuestDisplayReport = serde_json::from_slice(&bytes).ok()?;
    report.flip_pacing = std::fs::read_to_string(pacing).is_ok_and(|value| value.trim() == "Y")
        && !pacing.parent().is_some_and(|parent| {
            std::fs::read_to_string(parent.join("limen_scanout_release"))
                .is_ok_and(|value| value.trim() == "Y")
        });
    report.is_valid().then(|| Box::new(report))
}

fn clipboard_command(output: bool) -> Command {
    let mut command = Command::new("timeout");
    command.args(["-k", "1", "2", "su", "-s", "/bin/sh", "limen", "-c"]);
    let wayland = Path::new("/run/user/1000/wayland-0").exists();
    command.arg(if wayland && output {
        "XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-0 wl-paste --no-newline"
    } else if wayland {
        "XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-0 wl-copy"
    } else if output {
        "DISPLAY=:99 xclip -selection clipboard -o -t UTF8_STRING"
    } else {
        "DISPLAY=:99 xclip -selection clipboard -i -t UTF8_STRING"
    });
    command.stderr(Stdio::null());
    command
}

fn read_clipboard_text() -> Result<String, String> {
    let mut child = clipboard_command(true)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start guest clipboard reader: {error}"))?;
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .expect("clipboard reader has piped stdout")
        .take((MAX_CLIPBOARD_TEXT_BYTES + 1) as u64)
        .read_to_end(&mut bytes);
    let status = child
        .wait()
        .map_err(|error| format!("could not finish guest clipboard read: {error}"))?;
    result.map_err(|error| format!("could not read guest clipboard: {error}"))?;
    if !status.success() {
        return Err("guest clipboard is unavailable".to_owned());
    }
    if bytes.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err("guest clipboard text exceeds 64 KiB".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "guest clipboard is not UTF-8 text".to_owned())
}

fn write_clipboard_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err("Mac clipboard text exceeds 64 KiB".to_owned());
    }
    let mut child = clipboard_command(false)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start guest clipboard writer: {error}"))?;
    child
        .stdin
        .take()
        .expect("clipboard writer has piped stdin")
        .write_all(text.as_bytes())
        .map_err(|error| format!("could not send guest clipboard text: {error}"))?;
    let status = child
        .wait()
        .map_err(|error| format!("could not finish guest clipboard write: {error}"))?;
    if !status.success() {
        return Err("guest clipboard is unavailable".to_owned());
    }
    Ok(())
}

#[derive(Debug, Parser)]
#[command(
    name = "limen-agent",
    version,
    about = "Limen Linux guest control agent"
)]
struct Cli {
    /// Capability probe executable installed in the guest.
    #[arg(long, default_value = "/usr/local/bin/limen-probe")]
    probe: PathBuf,
    /// Pinned runtime manifest installed in the guest.
    #[arg(long, default_value = "/usr/local/share/limen/runtime-manifest.toml")]
    manifest: PathBuf,
    /// Steam root owned by the unprivileged desktop account.
    #[arg(long, default_value = "/home/limen/.local/share/Steam")]
    steam_root: PathBuf,
}

trait CapabilitySource {
    fn load(&mut self) -> Result<RuntimeCapabilities, String>;
}

trait SteamLibrarySource {
    fn load(&mut self) -> Result<SteamLibraryReport, String>;
}

struct CommandCapabilitySource {
    probe: PathBuf,
    manifest: PathBuf,
}

struct FilesystemSteamLibrarySource {
    steam: PathBuf,
    home: PathBuf,
    staged_client: PathBuf,
}

impl FilesystemSteamLibrarySource {
    const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
    const MAX_TITLES: usize = 512;

    fn export_title_icon(&self, title: &SteamInstalledTitle) {
        let share = Path::new("/mnt/mac/Shared/LimenLogs/title-icons");
        if !share.parent().is_some_and(Path::is_dir) {
            return;
        }
        let Some(appid) = title.title_id.strip_prefix("steam-") else {
            return;
        };
        for size in [32, 48, 64, 128, 256] {
            let source = self.home.join(format!(
                ".local/share/icons/hicolor/{size}x{size}/apps/steam_icon_{appid}.png"
            ));
            let Ok(metadata) = std::fs::symlink_metadata(&source) else {
                continue;
            };
            if !metadata.file_type().is_file() || metadata.len() > 1024 * 1024 {
                continue;
            }
            if let Err(error) = std::fs::create_dir_all(share).and_then(|()| {
                std::fs::copy(&source, share.join(format!("{}.png", title.title_id))).map(|_| ())
            }) {
                eprintln!("Steam title icon: {error}");
            }
            return;
        }
        for extension in ["jpg", "png"] {
            let source = self
                .steam
                .join(format!("appcache/librarycache/{appid}_icon.{extension}"));
            let Ok(metadata) = std::fs::symlink_metadata(&source) else {
                continue;
            };
            if metadata.file_type().is_file() && metadata.len() <= 1024 * 1024 {
                if let Err(error) = std::fs::create_dir_all(share).and_then(|()| {
                    std::fs::copy(
                        &source,
                        share.join(format!("{}.{extension}", title.title_id)),
                    )
                    .map(|_| ())
                }) {
                    eprintln!("Steam title icon: {error}");
                }
                return;
            }
        }
    }

    fn staged_client_present(&self) -> bool {
        self.staged_client.join("steamrtarm64/steam").is_file()
    }

    fn steamapps_directories(&self) -> Result<Vec<PathBuf>, String> {
        let home = std::fs::canonicalize(&self.home)
            .map_err(|error| format!("could not resolve guest home: {error}"))?;
        let primary = self.steam.join("steamapps");
        let mut directories = Vec::new();
        add_steamapps_directory(&mut directories, &primary, &home);
        let library_folders = primary.join("libraryfolders.vdf");
        match std::fs::symlink_metadata(&library_folders) {
            Ok(metadata) if !metadata.is_file() || metadata.len() > 1024 * 1024 => {
                return Err(
                    "Steam library folders must be a regular file no larger than 1 MiB".into(),
                );
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("could not inspect Steam library folders: {error}"));
            }
            _ => {}
        }
        let source = match std::fs::read_to_string(&library_folders) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(directories),
            Err(error) => return Err(format!("could not read Steam library folders: {error}")),
        };
        for path in vdf_values(&source, "path") {
            if directories.len() >= 64 {
                return Err("Steam lists more than 64 libraries".into());
            }
            let candidate = PathBuf::from(path).join("steamapps");
            add_steamapps_directory(&mut directories, &candidate, &home);
        }
        Ok(directories)
    }
}

impl SteamLibrarySource for FilesystemSteamLibrarySource {
    fn load(&mut self) -> Result<SteamLibraryReport, String> {
        let client = self.steam.join("steamrtarm64/steam");
        if !client.is_file() {
            return Ok(SteamLibraryReport {
                schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
                client: if self.staged_client_present() {
                    SteamClientEvidence::Staged
                } else {
                    SteamClientEvidence::NotInstalled
                },
                titles: Vec::new(),
                installed_bytes: 0,
            });
        }
        let recorded_account_count =
            match std::fs::read_to_string(self.steam.join("config/loginusers.vdf")) {
                Ok(source) => {
                    u16::try_from(vdf_values(&source, "AccountName").len()).unwrap_or(u16::MAX)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                Err(error) => {
                    return Err(format!("could not read Steam account evidence: {error}"));
                }
            };
        let mut titles: Vec<SteamInstalledTitle> = Vec::new();
        for steamapps in self.steamapps_directories()? {
            let entries = std::fs::read_dir(&steamapps)
                .map_err(|error| format!("could not inspect Steam library: {error}"))?;
            for entry in entries {
                if titles.len() == Self::MAX_TITLES {
                    return Err(format!(
                        "Steam library has more than {} titles",
                        Self::MAX_TITLES
                    ));
                }
                let entry =
                    entry.map_err(|error| format!("could not inspect Steam manifest: {error}"))?;
                let file_name = entry.file_name();
                let Some(file_name) = file_name.to_str() else {
                    continue;
                };
                if !file_name.starts_with("appmanifest_")
                    || !Path::new(file_name)
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("acf"))
                {
                    continue;
                }
                let metadata = std::fs::symlink_metadata(entry.path()).map_err(|error| {
                    format!("could not inspect Steam manifest metadata: {error}")
                })?;
                if !metadata.is_file() || metadata.len() > Self::MAX_MANIFEST_BYTES {
                    continue;
                }
                let source = std::fs::read_to_string(entry.path())
                    .map_err(|error| format!("could not read Steam manifest: {error}"))?;
                if is_steam_compatibility_package(&steamapps, &source) {
                    continue;
                }
                if let Some(title) = parse_installed_title(&source)
                    && !titles
                        .iter()
                        .any(|existing| existing.title_id == title.title_id)
                {
                    self.export_title_icon(&title);
                    titles.push(title);
                }
            }
        }
        titles.sort_by(|left, right| left.title_id.cmp(&right.title_id));
        let installed_bytes = titles
            .iter()
            .try_fold(0_u64, |total, title| {
                total.checked_add(title.installed_bytes)
            })
            .ok_or_else(|| "Steam installed size overflowed u64".to_owned())?;
        Ok(SteamLibraryReport {
            schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
            client: SteamClientEvidence::Installed {
                recorded_account_count,
            },
            titles,
            installed_bytes,
        })
    }
}

fn add_steamapps_directory(directories: &mut Vec<PathBuf>, path: &Path, _home: &Path) {
    let Ok(path) = std::fs::canonicalize(path) else {
        return;
    };
    if path.is_dir() && !directories.contains(&path) {
        directories.push(path);
    }
}

fn parse_installed_title(source: &str) -> Option<SteamInstalledTitle> {
    let app_id = vdf_values(source, "appid").into_iter().next()?;
    let numeric_id = app_id.parse::<u32>().ok()?;
    if numeric_id == 0 || numeric_id.to_string() != app_id {
        return None;
    }
    let packages: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
        serde_json::from_str(include_str!("../../../config/steam-runtime-packages.json"))
            .expect("bundled Steam tool IDs are valid JSON");
    if packages.values().any(|group| group.contains_key(&app_id)) {
        return None;
    }
    let display_name = vdf_values(source, "name").into_iter().next().map_or_else(
        || format!("Steam app {app_id}"),
        |name| truncate_text(&name, 256),
    );
    let installed_bytes = vdf_values(source, "SizeOnDisk")
        .into_iter()
        .next()
        .and_then(|size| size.parse().ok())
        .unwrap_or(0);
    Some(SteamInstalledTitle {
        title_id: format!("steam-{app_id}"),
        display_name,
        installed_bytes,
        installation_state: steam_installation_state(source),
    })
}

fn is_steam_compatibility_package(steamapps: &Path, source: &str) -> bool {
    let Some(directory) = vdf_values(source, "installdir").into_iter().next() else {
        return false;
    };
    if directory.is_empty()
        || matches!(directory.as_str(), "." | "..")
        || directory.contains(['/', '\\'])
    {
        return false;
    }
    let install = steamapps.join("common").join(directory);
    ["toolmanifest.vdf", "compatibilitytool.vdf"]
        .iter()
        .any(|name| {
            std::fs::symlink_metadata(install.join(name)).is_ok_and(|metadata| metadata.is_file())
        })
}

fn steam_installation_state(source: &str) -> limen_core::AppInstallationState {
    use limen_core::AppInstallationState;
    let flags = vdf_values(source, "StateFlags")
        .first()
        .and_then(|value| value.parse::<u32>().ok());
    match flags {
        // Running is compatible with fully installed; update bits are not.
        Some(4 | 68) => AppInstallationState::Installed,
        Some(flags) if flags & ((1 << 8) | (1 << 10) | (0x1f << 19)) != 0 => {
            AppInstallationState::Downloading
        }
        Some(flags) if flags & ((1 << 1) | (1 << 9)) != 0 => AppInstallationState::NeedsUpdate,
        Some(flags) if flags & (1 | (1 << 5) | (1 << 7) | (1 << 11)) != 0 => {
            AppInstallationState::Missing
        }
        _ => AppInstallationState::Unknown,
    }
}

fn vdf_values(source: &str, wanted_key: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let values = quoted_fields(line);
            (values.first().is_some_and(|key| key == wanted_key))
                .then(|| values.get(1).cloned())
                .flatten()
        })
        .collect()
}

fn quoted_fields(line: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut value = String::new();
    let mut in_quote = false;
    let mut escaped = false;
    for character in line.chars() {
        if !in_quote {
            if character == '"' {
                in_quote = true;
                value.clear();
            }
            continue;
        }
        if escaped {
            value.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            values.push(value.clone());
            in_quote = false;
        } else {
            value.push(character);
        }
    }
    values
}

fn truncate_text(value: &str, maximum_bytes: usize) -> String {
    value
        .char_indices()
        .take_while(|(index, character)| *index + character.len_utf8() <= maximum_bytes)
        .map(|(_, character)| character)
        .collect()
}

impl CapabilitySource for CommandCapabilitySource {
    fn load(&mut self) -> Result<RuntimeCapabilities, String> {
        let output = Command::new(&self.probe)
            .arg("--manifest")
            .arg(&self.manifest)
            .arg("--format")
            .arg("json")
            .output()
            .map_err(|error| format!("cannot execute {}: {error}", self.probe.display()))?;
        if !output.status.success() {
            return Err(format!(
                "capability probe exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("capability probe returned invalid JSON: {error}"))
    }
}

#[derive(Default)]
struct AgentSession {
    handshake_complete: bool,
    gamepads_enabled: bool,
    capabilities: Option<RuntimeCapabilities>,
    shutdown_requested: bool,
}

impl AgentSession {
    #[allow(clippy::too_many_lines)] // One dispatcher keeps negotiated commands and handshake guards together.
    fn handle(
        &mut self,
        request: &Request,
        source: &mut impl CapabilitySource,
        libraries: &mut impl SteamLibrarySource,
    ) -> Response {
        let id = request.id;
        let body = match &request.command {
            RequestCommand::Hello {
                host_version: _,
                minimum_protocol,
                maximum_protocol,
                requested_features,
                gamepad_forwarding,
            } => {
                if minimum_protocol > maximum_protocol
                    || !(*minimum_protocol..=*maximum_protocol).contains(&PROTOCOL_VERSION)
                {
                    error(
                        "incompatible-protocol",
                        format!(
                            "host accepts protocol {minimum_protocol}..={maximum_protocol}; agent requires {PROTOCOL_VERSION}"
                        ),
                        false,
                    )
                } else {
                    self.handshake_complete = true;
                    let mut features = vec![
                        AgentFeature::WindowControl,
                        AgentFeature::SteamLibrary,
                        AgentFeature::ClipboardText,
                        AgentFeature::DisplayReport,
                    ];
                    if requested_features.contains(&AgentFeature::WindowOverview) {
                        features.push(AgentFeature::WindowOverview);
                    }
                    self.gamepads_enabled =
                        *gamepad_forwarding && Path::new("/run/limen/gamepads.sock").exists();
                    if self.gamepads_enabled {
                        features.push(AgentFeature::Gamepads);
                    }
                    success(ResponsePayload::Hello {
                        agent_version: env!("CARGO_PKG_VERSION").to_owned(),
                        protocol_version: PROTOCOL_VERSION,
                        features,
                    })
                }
            }
            RequestCommand::SetGamepads { pads } => {
                if !self.handshake_complete {
                    error(
                        "handshake-required",
                        "send hello before controller input".into(),
                        false,
                    )
                } else if !self.gamepads_enabled {
                    error(
                        "unsupported-feature",
                        "controller forwarding was not negotiated".into(),
                        false,
                    )
                } else {
                    match set_gamepads(pads) {
                        Ok(()) => success(ResponsePayload::GamepadsSet),
                        Err(message) => error("gamepads-unavailable", message, true),
                    }
                }
            }
            RequestCommand::WindowControl { .. } if !self.handshake_complete => error(
                "handshake-required",
                "send hello before managing windows".into(),
                false,
            ),
            RequestCommand::WindowControl {
                request: limen_protocol::WindowRequest::RefreshLibrary,
            } => match libraries.load() {
                Ok(library) => {
                    let mut report = window_control(&limen_protocol::WindowRequest::RefreshLibrary)
                        .unwrap_or_default();
                    report.library_refresh_supported = true;
                    report.steam_library = Some(Box::new(library));
                    report.message = "Library refreshed.".into();
                    success(ResponsePayload::WindowControl {
                        report: Box::new(report),
                    })
                }
                Err(message) => error("steam-library-failed", message, true),
            },
            RequestCommand::WindowControl { request } => match window_control(request) {
                Ok(mut report) => {
                    report.library_refresh_supported = true;
                    success(ResponsePayload::WindowControl {
                        report: Box::new(report),
                    })
                }
                Err(message) => error("window-control-unavailable", message, true),
            },
            RequestCommand::GetCapabilities if !self.handshake_complete => error(
                "handshake-required",
                "send hello before requesting guest capabilities".to_owned(),
                false,
            ),
            RequestCommand::GetCapabilities => {
                let capabilities = match self.capabilities.clone() {
                    Some(capabilities) => Ok(capabilities),
                    None => source.load().inspect(|capabilities| {
                        self.capabilities = Some(capabilities.clone());
                    }),
                };
                match capabilities {
                    Ok(capabilities) => success(ResponsePayload::Capabilities {
                        capabilities: Box::new(capabilities),
                    }),
                    Err(message) => error("probe-failed", message, true),
                }
            }
            RequestCommand::GetSteamLibrary if !self.handshake_complete => error(
                "handshake-required",
                "send hello before requesting Steam library state".to_owned(),
                false,
            ),
            RequestCommand::GetSteamLibrary => match libraries.load() {
                Ok(library) => success(ResponsePayload::SteamLibrary {
                    library: Box::new(library),
                }),
                Err(message) => error("steam-library-failed", message, true),
            },
            RequestCommand::GetClipboardText if !self.handshake_complete => error(
                "handshake-required",
                "send hello before requesting guest clipboard".to_owned(),
                false,
            ),
            RequestCommand::GetClipboardText => match read_clipboard_text() {
                Ok(text) => success(ResponsePayload::ClipboardText { text }),
                Err(message) => error("clipboard-read-failed", message, true),
            },
            RequestCommand::GetDisplayReport if !self.handshake_complete => error(
                "handshake-required",
                "send hello before requesting display telemetry".into(),
                false,
            ),
            RequestCommand::GetDisplayReport => success(ResponsePayload::DisplayReport {
                report: read_display_report(
                    Path::new("/run/user/1000/limen-app-frames.json"),
                    Path::new("/sys/module/virtio_gpu/parameters/limen_refresh"),
                ),
            }),
            RequestCommand::SetClipboardText { .. } if !self.handshake_complete => error(
                "handshake-required",
                "send hello before setting guest clipboard".to_owned(),
                false,
            ),
            RequestCommand::SetClipboardText { text } => match write_clipboard_text(text) {
                Ok(()) => success(ResponsePayload::ClipboardTextSet),
                Err(message) => error("clipboard-write-failed", message, true),
            },
            RequestCommand::Shutdown if !self.handshake_complete => error(
                "handshake-required",
                "send hello before requesting guest shutdown".to_owned(),
                false,
            ),
            RequestCommand::Shutdown => {
                self.shutdown_requested = true;
                success(ResponsePayload::ShutdownAccepted)
            }
            RequestCommand::Ping { nonce } => success(ResponsePayload::Pong { nonce: *nonce }),
        };
        Response { id, body }
    }
}

fn main() -> Result<()> {
    if !cfg!(target_os = "linux") {
        bail!("limen-agent must run inside the Linux guest");
    }

    let cli = Cli::parse();
    ensure_absolute(&cli.probe, "probe")?;
    ensure_absolute(&cli.manifest, "manifest")?;
    ensure_absolute(&cli.steam_root, "steam root")?;

    let mut source = CommandCapabilitySource {
        probe: cli.probe,
        manifest: cli.manifest,
    };
    let mut session = AgentSession::default();
    let mut libraries = FilesystemSteamLibrarySource {
        steam: cli.steam_root,
        home: PathBuf::from("/home/limen"),
        staged_client: PathBuf::from("/opt/limen/steam-client"),
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    serve(
        &mut reader,
        &mut writer,
        &mut session,
        &mut source,
        &mut libraries,
    )?;
    if session.shutdown_requested {
        if runtime_init_owns_shutdown(&std::fs::read_to_string("/proc/cmdline")?) {
            // PID 1 owns the desktop process group and the only safe root
            // remount sequence. Ask it to end the session; it will flush and
            // power off after Openbox/Xorg have actually stopped.
            std::fs::create_dir_all("/run/limen")
                .context("failed to create runtime control directory")?;
            let status = Command::new("/bin/touch")
                .arg("/run/limen/control.shutdown")
                .status()
                .context("failed to record guest shutdown request for runtime init")?;
            if !status.success() {
                bail!("runtime-init shutdown request exited with {status}");
            }
            return Ok(());
        }
        // The production Debian guest deliberately has no init supervisor or
        // `/sbin/poweroff`; its runtime entrypoint already uses BusyBox for
        // the final, guest-local PSCI poweroff. The bootstrap Alpine image
        // carries the same BusyBox applet, so this is the one portable guest
        // shutdown contract rather than a distro-specific fallback. Remount
        // root read-only before PSCI poweroff: a successful process exit is
        // not enough if it leaves the player's Steam disk needing recovery.
        let sync_status = Command::new("/bin/busybox")
            .arg("sync")
            .status()
            .context("failed to sync guest state before poweroff")?;
        if !sync_status.success() {
            bail!("guest sync exited with {sync_status}");
        }
        // Debian's util-linux mount helper preserves the existing root mount
        // source correctly here. BusyBox resolves it as `/dev/vda` and rejects
        // the live root as busy, despite accepting the same command syntax.
        let remount_status = Command::new("/bin/mount")
            .args(["-o", "remount,ro", "/"])
            .status()
            .context("failed to remount guest root read-only before poweroff")?;
        if !remount_status.success() {
            bail!("guest root remount exited with {remount_status}");
        }
        let status = Command::new("/bin/busybox")
            .args(["poweroff", "-f"])
            .status()
            .context("failed to execute BusyBox guest poweroff")?;
        if !status.success() {
            bail!("BusyBox guest poweroff exited with {status}");
        }
    }
    Ok(())
}

/// Whether runtime PID 1 owns the live processes and the durable root teardown.
/// The control agent must never remount a root filesystem beneath an active
/// desktop or Proton process tree.
fn runtime_init_owns_shutdown(command_line: &str) -> bool {
    command_line.contains("limen.linux_shell=1") || command_line.contains("limen.runtime_control=1")
}

fn serve(
    reader: &mut impl Read,
    writer: &mut impl Write,
    session: &mut AgentSession,
    source: &mut impl CapabilitySource,
    libraries: &mut impl SteamLibrarySource,
) -> Result<()> {
    while let Some(message) = read_message(reader).context("failed to read host request")? {
        let Message::Request(request) = message else {
            bail!("guest agent received a response from the host");
        };
        let response = Message::Response(session.handle(&request, source, libraries));
        write_message(writer, &response).context("failed to write guest response")?;
        if session.shutdown_requested {
            break;
        }
    }
    Ok(())
}

fn ensure_absolute(path: &Path, name: &str) -> Result<()> {
    if !path.is_absolute() {
        bail!("{name} path must be absolute: {}", path.display());
    }
    Ok(())
}

fn success(payload: ResponsePayload) -> ResponseBody {
    ResponseBody::Success { payload }
}

fn error(code: &str, message: String, retryable: bool) -> ResponseBody {
    ResponseBody::Error {
        error: RemoteError {
            code: code.to_owned(),
            message,
            retryable,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, io::Cursor};
    use tempfile::tempdir;

    struct FakeSource {
        calls: usize,
    }

    impl CapabilitySource for FakeSource {
        fn load(&mut self) -> Result<RuntimeCapabilities, String> {
            self.calls += 1;
            Ok(RuntimeCapabilities {
                schema_version: 1,
                runtime_bundle: Some("test".to_owned()),
                guest: None,
                backends: BTreeMap::new(),
            })
        }
    }

    #[derive(Default)]
    struct FakeLibrarySource {
        calls: usize,
    }

    impl SteamLibrarySource for FakeLibrarySource {
        fn load(&mut self) -> Result<SteamLibraryReport, String> {
            self.calls += 1;
            Ok(SteamLibraryReport::unavailable())
        }
    }

    fn request(id: u64, command: RequestCommand) -> Request {
        Request { id, command }
    }

    #[test]
    fn library_lifecycle_refresh_requires_handshake_and_reads_a_new_inventory() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let command = || {
            request(
                7,
                RequestCommand::WindowControl {
                    request: limen_protocol::WindowRequest::RefreshLibrary,
                },
            )
        };
        let response = session.handle(&command(), &mut source, &mut libraries);
        assert!(matches!(response.body, ResponseBody::Error { .. }));
        assert_eq!(libraries.calls, 0);
        session.handshake_complete = true;
        for expected_calls in [1, 2] {
            let response = session.handle(&command(), &mut source, &mut libraries);
            let ResponseBody::Success {
                payload: ResponsePayload::WindowControl { report },
            } = response.body
            else {
                panic!("expected refreshed inventory");
            };
            assert!(report.library_refresh_supported);
            assert_eq!(
                report.steam_library.as_deref(),
                Some(&SteamLibraryReport::unavailable())
            );
            assert_eq!(libraries.calls, expected_calls);
        }
    }

    fn write_manifest(path: &Path, app_id: &str, name: &str, size: &str) {
        std::fs::write(
            path,
            format!(
                "\"AppState\"\n{{\n  \"appid\" \"{app_id}\"\n  \"name\" \"{name}\"\n  \"StateFlags\" \"4\"\n  \"SizeOnDisk\" \"{size}\"\n}}\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn installed_state_handles_updates_running_and_missing_flags() {
        use limen_core::AppInstallationState;
        for (flags, expected) in [
            ("4", AppInstallationState::Installed),
            ("68", AppInstallationState::Installed),
            ("6", AppInstallationState::NeedsUpdate),
            ("516", AppInstallationState::NeedsUpdate),
            ("1048580", AppInstallationState::Downloading),
            ("260", AppInstallationState::Downloading),
            ("1", AppInstallationState::Missing),
            ("36", AppInstallationState::Missing),
            ("0", AppInstallationState::Unknown),
            ("broken", AppInstallationState::Unknown),
        ] {
            let source = format!("\"appid\" \"231250\"\n\"StateFlags\" \"{flags}\"\n");
            assert_eq!(
                parse_installed_title(&source).unwrap().installation_state,
                expected
            );
        }
        assert_eq!(
            parse_installed_title("\"appid\" \"231250\"")
                .unwrap()
                .installation_state,
            AppInstallationState::Unknown
        );
        for appid in [
            "228980",
            "4427310",
            "4628740",
            "3127680",
            "0",
            "00480",
            "4294967296",
        ] {
            assert!(
                parse_installed_title(&format!("\"appid\" \"{appid}\"\n\"StateFlags\" \"4\"\n"))
                    .is_none()
            );
        }
        // Steam marks this playable benchmark Tool too; it is not a runtime package.
        assert!(parse_installed_title("\"appid\" \"3132990\"\n\"StateFlags\" \"4\"\n").is_some());
    }

    #[test]
    fn compatibility_manifests_hide_future_runtime_packages_without_name_guesses() {
        let directory = tempdir().unwrap();
        let steamapps = directory.path();
        let install = steamapps.join("common/Future Runtime");
        std::fs::create_dir_all(&install).unwrap();
        let source = "\"installdir\" \"Future Runtime\"";
        assert!(!is_steam_compatibility_package(steamapps, source));
        std::fs::write(install.join("toolmanifest.vdf"), "metadata").unwrap();
        assert!(is_steam_compatibility_package(steamapps, source));
        assert!(!is_steam_compatibility_package(
            steamapps,
            "\"installdir\" \"../Future Runtime\""
        ));
        assert!(!is_steam_compatibility_package(
            steamapps,
            "\"installdir\" \"..\\\\Future Runtime\""
        ));
    }

    #[test]
    fn reports_only_bounded_guest_observed_library_data() {
        let temporary = tempdir().unwrap();
        let home = temporary.path().join("home");
        let steam = home.join(".local/share/Steam");
        let primary = steam.join("steamapps");
        let second_library = temporary.path().join("external/SteamLibrary");
        std::fs::create_dir_all(steam.join("steamrtarm64")).unwrap();
        std::fs::create_dir_all(steam.join("config")).unwrap();
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(second_library.join("steamapps")).unwrap();
        std::fs::write(steam.join("steamrtarm64/steam"), "client").unwrap();
        std::fs::write(
            steam.join("config/loginusers.vdf"),
            "\"AccountName\" \"first\"\n\"AccountName\" \"second\"\n",
        )
        .unwrap();
        std::fs::write(
            primary.join("libraryfolders.vdf"),
            format!("\"path\" \"{}\"\n", second_library.display()),
        )
        .unwrap();
        write_manifest(
            &primary.join("appmanifest_480.acf"),
            "480",
            "Spacewar",
            "100",
        );
        write_manifest(
            &second_library.join("steamapps/appmanifest_570.acf"),
            "570",
            "Dota 2",
            "200",
        );
        let mut source = FilesystemSteamLibrarySource {
            steam,
            home,
            staged_client: temporary.path().join("no-staged-client"),
        };

        assert_eq!(
            source.load().unwrap(),
            SteamLibraryReport {
                schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
                client: SteamClientEvidence::Installed {
                    recorded_account_count: 2,
                },
                titles: vec![
                    SteamInstalledTitle {
                        title_id: "steam-480".to_owned(),
                        display_name: "Spacewar".to_owned(),
                        installed_bytes: 100,
                        installation_state: limen_core::AppInstallationState::Installed,
                    },
                    SteamInstalledTitle {
                        title_id: "steam-570".to_owned(),
                        display_name: "Dota 2".to_owned(),
                        installed_bytes: 200,
                        installation_state: limen_core::AppInstallationState::Installed,
                    },
                ],
                installed_bytes: 300,
            }
        );
    }

    #[test]
    fn missing_client_is_not_reported_as_a_signed_in_empty_library() {
        let temporary = tempdir().unwrap();
        let home = temporary.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut source = FilesystemSteamLibrarySource {
            steam: home.join(".local/share/Steam"),
            home,
            staged_client: temporary.path().join("no-staged-client"),
        };
        assert_eq!(source.load().unwrap(), SteamLibraryReport::unavailable());
    }

    #[test]
    fn staged_client_is_distinct_from_an_absent_client() {
        let temporary = tempdir().unwrap();
        let home = temporary.path().join("home");
        let staged = temporary.path().join("steam-client");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(staged.join("steamrtarm64")).unwrap();
        std::fs::write(staged.join("steamrtarm64/steam"), "client").unwrap();
        let mut source = FilesystemSteamLibrarySource {
            steam: home.join(".local/share/Steam"),
            home,
            staged_client: staged,
        };
        assert_eq!(
            source.load().unwrap(),
            SteamLibraryReport {
                schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
                client: SteamClientEvidence::Staged,
                titles: Vec::new(),
                installed_bytes: 0,
            }
        );
    }

    #[test]
    fn runtime_entrypoint_owns_shutdown_for_desktop_and_game_sessions() {
        assert!(runtime_init_owns_shutdown(
            "console=ttyAMA0 limen.linux_shell=1 limen.control=1"
        ));
        assert!(runtime_init_owns_shutdown(
            "console=ttyAMA0 limen.proton_game=1 limen.runtime_control=1"
        ));
        assert!(!runtime_init_owns_shutdown(
            "console=ttyAMA0 limen.control=1"
        ));
    }

    #[test]
    fn requires_handshake_before_probe() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let response = session.handle(
            &request(1, RequestCommand::GetCapabilities),
            &mut source,
            &mut libraries,
        );
        let ResponseBody::Error { error } = response.body else {
            panic!("expected an error response");
        };
        assert_eq!(error.code, "handshake-required");
        assert_eq!(source.calls, 0);
    }

    #[test]
    fn negotiates_and_caches_capabilities() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let hello = RequestCommand::Hello {
            host_version: "test-host".to_owned(),
            minimum_protocol: PROTOCOL_VERSION,
            maximum_protocol: PROTOCOL_VERSION,
            gamepad_forwarding: false,
            requested_features: vec![],
        };
        let response = session.handle(&request(1, hello), &mut source, &mut libraries);
        assert!(matches!(response.body, ResponseBody::Success { .. }));

        for id in [2, 3] {
            let response = session.handle(
                &request(id, RequestCommand::GetCapabilities),
                &mut source,
                &mut libraries,
            );
            assert!(matches!(response.body, ResponseBody::Success { .. }));
        }
        assert_eq!(source.calls, 1);
    }

    #[test]
    fn overview_feature_is_never_sent_to_an_unaware_host() {
        for wants_overview in [false, true] {
            let mut session = AgentSession::default();
            let mut source = FakeSource { calls: 0 };
            let mut libraries = FakeLibrarySource::default();
            let response = session.handle(
                &request(
                    1,
                    RequestCommand::Hello {
                        host_version: "test-host".into(),
                        minimum_protocol: PROTOCOL_VERSION,
                        maximum_protocol: PROTOCOL_VERSION,
                        gamepad_forwarding: false,
                        requested_features: if wants_overview {
                            vec![AgentFeature::WindowOverview]
                        } else {
                            vec![]
                        },
                    },
                ),
                &mut source,
                &mut libraries,
            );
            let ResponseBody::Success {
                payload: ResponsePayload::Hello { features, .. },
            } = response.body
            else {
                panic!("expected a hello response");
            };
            assert!(features.contains(&AgentFeature::WindowControl));
            assert!(!features.contains(&AgentFeature::Gamepads));
            assert_eq!(
                features.contains(&AgentFeature::WindowOverview),
                wants_overview
            );
        }
    }

    #[test]
    fn gamepad_input_requires_handshake_and_explicit_opt_in() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let input = request(99, RequestCommand::SetGamepads { pads: [None; 4] });
        let response = session.handle(&input, &mut source, &mut libraries);
        assert!(
            matches!(response.body, ResponseBody::Error { error } if error.code == "handshake-required")
        );
        session.handshake_complete = true;
        let response = session.handle(&input, &mut source, &mut libraries);
        assert!(
            matches!(response.body, ResponseBody::Error { error } if error.code == "unsupported-feature")
        );
    }

    #[test]
    fn rejects_incompatible_protocol_ranges() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let response = session.handle(
            &request(
                1,
                RequestCommand::Hello {
                    host_version: "future".to_owned(),
                    minimum_protocol: PROTOCOL_VERSION + 1,
                    maximum_protocol: PROTOCOL_VERSION + 3,
                    gamepad_forwarding: false,
                    requested_features: vec![],
                },
            ),
            &mut source,
            &mut libraries,
        );
        let ResponseBody::Error { error } = response.body else {
            panic!("expected an error response");
        };
        assert_eq!(error.code, "incompatible-protocol");
    }

    #[test]
    fn ping_does_not_require_a_handshake() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let response = session.handle(
            &request(7, RequestCommand::Ping { nonce: 99 }),
            &mut source,
            &mut libraries,
        );
        assert!(matches!(
            response.body,
            ResponseBody::Success {
                payload: ResponsePayload::Pong { nonce: 99 }
            }
        ));
    }

    #[test]
    fn shutdown_requires_handshake_and_sets_session_state() {
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        let response = session.handle(
            &request(1, RequestCommand::Shutdown),
            &mut source,
            &mut libraries,
        );
        assert!(matches!(response.body, ResponseBody::Error { .. }));
        assert!(!session.shutdown_requested);

        let hello = RequestCommand::Hello {
            host_version: "test-host".to_owned(),
            minimum_protocol: PROTOCOL_VERSION,
            maximum_protocol: PROTOCOL_VERSION,
            gamepad_forwarding: false,
            requested_features: vec![],
        };
        session.handle(&request(2, hello), &mut source, &mut libraries);
        let response = session.handle(
            &request(3, RequestCommand::Shutdown),
            &mut source,
            &mut libraries,
        );
        assert!(matches!(
            response.body,
            ResponseBody::Success {
                payload: ResponsePayload::ShutdownAccepted
            }
        ));
        assert!(session.shutdown_requested);
    }

    #[test]
    fn serves_a_framed_session_end_to_end() {
        let mut input = Vec::new();
        for request in [
            request(
                1,
                RequestCommand::Hello {
                    host_version: "test-host".to_owned(),
                    minimum_protocol: PROTOCOL_VERSION,
                    maximum_protocol: PROTOCOL_VERSION,
                    gamepad_forwarding: false,
                    requested_features: vec![],
                },
            ),
            request(2, RequestCommand::GetCapabilities),
            request(3, RequestCommand::Ping { nonce: 88 }),
        ] {
            write_message(&mut input, &Message::Request(request)).unwrap();
        }

        let mut output = Vec::new();
        let mut session = AgentSession::default();
        let mut source = FakeSource { calls: 0 };
        let mut libraries = FakeLibrarySource::default();
        serve(
            &mut Cursor::new(input),
            &mut output,
            &mut session,
            &mut source,
            &mut libraries,
        )
        .unwrap();

        let mut responses = Cursor::new(output);
        for expected_id in [1, 2, 3] {
            let Some(Message::Response(response)) = read_message(&mut responses).unwrap() else {
                panic!("expected response {expected_id}");
            };
            assert_eq!(response.id, expected_id);
            assert!(matches!(response.body, ResponseBody::Success { .. }));
        }
        assert!(read_message(&mut responses).unwrap().is_none());
        assert_eq!(source.calls, 1);
    }
    #[test]
    fn display_samples_require_fresh_bounded_data_and_actual_kernel_pacing() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("display.json");
        let pacing = temporary.path().join("pacing");
        let sample = r#"{"compositor_pid":40,"sample_ms":500,"width":1280,"height":720,"refresh_millihz":120000,"focus_generation":1,"app_name":"GTA IV","buffer_commits":7}"#;
        std::fs::write(&path, sample).unwrap();
        assert!(
            !super::read_display_report(&path, &pacing)
                .unwrap()
                .flip_pacing
        );
        std::fs::write(&pacing, "Y\n").unwrap();
        assert!(
            super::read_display_report(&path, &pacing)
                .unwrap()
                .flip_pacing
        );
        std::fs::write(temporary.path().join("limen_scanout_release"), "Y\n").unwrap();
        assert!(
            !super::read_display_report(&path, &pacing)
                .unwrap()
                .flip_pacing
        );
        std::fs::remove_file(temporary.path().join("limen_scanout_release")).unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3))
            .unwrap();
        assert!(super::read_display_report(&path, &pacing).is_none());
        std::fs::write(&path, "x".repeat(4097)).unwrap();
        assert!(super::read_display_report(&path, &pacing).is_none());
    }
}
