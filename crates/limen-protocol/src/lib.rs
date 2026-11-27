//! Versioned, bounded control protocol between the macOS host and Linux guest.
//!
//! The transport is any ordered byte stream. The first implementation uses
//! stdio, and the VM implementation will attach the same stream to
//! virtio-console.

use limen_core::{GuestDisplayReport, RuntimeCapabilities, SteamLibraryReport};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use thiserror::Error;
mod gamepad;
pub use gamepad::{GamepadSnapshot, GamepadState, stick_axis, trigger_axis, valid_gamepads};

pub const PROTOCOL_VERSION: u16 = 2;
pub const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Session-scoped compositor handles, never caller-supplied process IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestWindow {
    pub id: String,
    pub title: String,
    pub app_id: String,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fullscreen: Option<bool>,
    pub can_terminate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum WindowRequest {
    /// Host ingress only: the VMM consumes this before compositor dispatch.
    SetGamepads {
        pads: GamepadSnapshot,
    },
    List,
    Activate {
        id: String,
    },
    Close {
        id: String,
    },
    Terminate {
        id: String,
    },
    ShowDesktop,
    /// Refresh the bounded guest inventory without restarting the VM.
    RefreshLibrary,
    /// Send only after a fresh report advertises `steam_launch_supported`.
    LaunchSteam {
        app_id: u32,
        request_id: u64,
    },
    /// Resolve an inventory identity inside the guest, never a host command.
    /// Send only when the guest advertises `app_launch_supported`.
    LaunchApp {
        title_id: String,
        request_id: u64,
    },
    /// Open the guest's file chooser. Selecting a file adds it; it does not run.
    /// Send only when the guest advertises `app_add_supported`.
    AddApp {
        request_id: u64,
    },
    /// Link a reported unresolved install using a guest-owned file chooser.
    /// Never a path/command; requires `app_link_supported` from a fresh report.
    LinkApp {
        discovery_id: String,
        request_id: u64,
    },
    /// Send only when a fresh report contains `guest_controls`.
    ReadGuestControls,
    SetGuestControl {
        control: GuestControl,
        value: u8,
        request_id: u64,
    },
    /// Opt-in guest shell client; unavailable on the shipping compositor.
    Overview,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Independent optional services on the versioned wire.
pub struct WindowReport {
    /// Compositor fullscreen ownership, independent of focus. Unknown/failed
    /// observations must not authorize a host-driven guest modeset.
    #[serde(default)]
    pub display_mode_owned: Option<bool>,
    /// Set by the VMM only after negotiating the uinput bridge with the agent.
    #[serde(default)]
    pub gamepads_supported: bool,
    pub windows: Vec<GuestWindow>,
    pub message: String,
    #[serde(default)]
    pub error: bool,
    /// Older agents drop these fields, keeping new actions off their wire.
    #[serde(default)]
    pub steam_launch_supported: bool,
    #[serde(default)]
    pub steam_launch_result: Option<SteamLaunchResult>,
    #[serde(default)]
    pub library_refresh_supported: bool,
    #[serde(default)]
    pub steam_library: Option<Box<SteamLibraryReport>>,
    #[serde(default)]
    pub app_launch_supported: bool,
    #[serde(default)]
    pub app_add_supported: bool,
    #[serde(default)]
    pub app_link_supported: bool,
    /// Omitted on routine polls; Some(empty) explicitly clears the catalogue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<Vec<LibraryApp>>,
    /// Separate from executable inventory so older hosts can ignore these rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_apps: Option<Vec<UnresolvedApp>>,
    #[serde(default)]
    pub app_result: Option<AppRequestResult>,
    #[serde(default)]
    pub guest_controls: Option<GuestControlsReport>,
}

impl WindowReport {
    /// Only a successful compositor observation can release display ownership.
    #[must_use]
    pub fn display_ownership(&self) -> Option<bool> {
        if self.error {
            None
        } else {
            self.display_mode_owned
        }
    }
}

#[cfg(test)]
mod display_ownership_tests {
    use super::WindowReport;

    #[test]
    fn old_and_failed_reports_cannot_claim_the_desktop_is_free() {
        let old: WindowReport = serde_json::from_str(r#"{"windows":[],"message":""}"#).unwrap();
        assert_eq!(old.display_ownership(), None);
        for owned in [None, Some(false), Some(true)] {
            let report = WindowReport {
                display_mode_owned: owned,
                ..Default::default()
            };
            let wire = serde_json::to_vec(&report).unwrap();
            assert_eq!(
                serde_json::from_slice::<WindowReport>(&wire).unwrap(),
                report
            );
            assert_eq!(report.display_ownership(), owned);
            assert_eq!(
                WindowReport {
                    error: true,
                    ..report
                }
                .display_ownership(),
                None
            );
        }
    }
}

/// A Steam URI handoff, not evidence that the game started or rendered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamLaunchResult {
    pub request_id: u64,
    pub app_id: u32,
    pub message: String,
    pub error: bool,
}

/// Windows-program inventory. Executable paths, prefix locations and launcher
/// arguments stay in the guest; the host can request only a reported identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryApp {
    pub title_id: String,
    pub display_name: String,
    pub installation_state: limen_core::AppInstallationState,
    pub sources: Vec<AppSource>,
}

/// A known install record with no identified executable; never launchable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnresolvedApp {
    pub discovery_id: String,
    pub display_name: String,
    pub sources: Vec<AppSource>,
}

impl UnresolvedApp {
    #[must_use]
    pub fn as_library_app(&self) -> LibraryApp {
        LibraryApp {
            title_id: self.discovery_id.clone(),
            display_name: self.display_name.clone(),
            installation_state: limen_core::AppInstallationState::NeedsSetup,
            sources: self.sources.clone(),
        }
    }
}

#[must_use]
pub fn valid_unresolved_app(app: &UnresolvedApp) -> bool {
    valid_discovery_app_id(&app.discovery_id) && valid_library_app(&app.as_library_app())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppSource {
    SteamShortcut,
    WindowsInstaller,
    StartMenu,
    Epic,
    Gog,
    Ea,
    BattleNet,
    Ubisoft,
    Itch,
    Portable,
    Added,
}

impl AppSource {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SteamShortcut => "Steam shortcut",
            Self::WindowsInstaller => "Windows installer",
            Self::StartMenu => "Start Menu",
            Self::Epic => "Epic Games",
            Self::Gog => "GOG Galaxy",
            Self::Ea => "EA app",
            Self::BattleNet => "Battle.net",
            Self::Ubisoft => "Ubisoft Connect",
            Self::Itch => "itch",
            Self::Portable => "Opened from the desktop",
            Self::Added => "Added by you",
        }
    }
}

/// A chooser/launch handoff result is not proof that a program rendered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRequestResult {
    pub request_id: u64,
    pub title_id: Option<String>,
    pub message: String,
    pub error: bool,
}

#[must_use]
pub fn valid_library_app_id(id: &str) -> bool {
    id.strip_prefix("exe-").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// Discovery identities cannot be used as executable/settings identities.
#[must_use]
pub fn valid_discovery_app_id(id: &str) -> bool {
    id.strip_prefix("discovery-").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

#[must_use]
pub fn valid_library_app(app: &LibraryApp) -> bool {
    (valid_library_app_id(&app.title_id)
        || (valid_discovery_app_id(&app.title_id)
            && app.installation_state == limen_core::AppInstallationState::NeedsSetup))
        && !app.display_name.trim().is_empty()
        && app.display_name.len() <= 120
        && !app.display_name.chars().any(char::is_control)
        && !app.sources.is_empty()
        && app.sources.len() <= 16
}

/// Controls of the guest's services, never the host's output devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuestControl {
    Volume,
    Brightness,
}

impl GuestControl {
    #[must_use]
    pub const fn accepts(self, value: u8) -> bool {
        value <= 100 && (matches!(self, Self::Volume) || value >= 20)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestControlsReport {
    pub volume: Option<u8>,
    pub brightness: Option<u8>,
    /// Age at report time, so a fresh window heartbeat cannot freshen old values.
    pub sample_age_ms: Option<u64>,
    pub results: Vec<GuestControlResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestControlResult {
    pub request_id: u64,
    pub control: GuestControl,
    pub value: u8,
    pub message: String,
    pub error: bool,
}

const MAGIC: [u8; 4] = *b"ASTR";
const HEADER_BYTES: usize = 12;
const MAX_FRAME_BYTES: usize = HEADER_BYTES + MAX_PAYLOAD_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "direction", content = "message", rename_all = "kebab-case")]
pub enum Message {
    Request(Request),
    Response(Response),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: u64,
    pub command: RequestCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "kebab-case")]
pub enum RequestCommand {
    SetGamepads {
        pads: GamepadSnapshot,
    },
    WindowControl {
        request: WindowRequest,
    },
    Hello {
        host_version: String,
        minimum_protocol: u16,
        maximum_protocol: u16,
        /// Only return newer feature names when this host can decode them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        requested_features: Vec<AgentFeature>,
        /// Separate opt-in field: older agents ignore unknown Hello fields,
        /// but cannot decode a new enum value in `requested_features`.
        #[serde(default)]
        gamepad_forwarding: bool,
    },
    GetCapabilities,
    GetSteamLibrary,
    GetClipboardText,
    GetDisplayReport,
    SetClipboardText {
        text: String,
    },
    Shutdown,
    Ping {
        nonce: u64,
    },
}

/// Optional commands supported by a guest agent after the base protocol hello.
///
/// A host must not send an optional command unless the connected agent listed
/// it. This allows a newer VMM to keep booting an older bundled guest safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentFeature {
    Gamepads,
    WindowControl,
    WindowOverview,
    SteamLibrary,
    ClipboardText,
    DisplayReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub id: u64,
    pub body: ResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ResponseBody {
    Success { payload: ResponsePayload },
    Error { error: RemoteError },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "kebab-case")]
pub enum ResponsePayload {
    GamepadsSet,
    WindowControl {
        report: Box<WindowReport>,
    },
    Hello {
        agent_version: String,
        protocol_version: u16,
        #[serde(default)]
        features: Vec<AgentFeature>,
    },
    Capabilities {
        capabilities: Box<RuntimeCapabilities>,
    },
    SteamLibrary {
        library: Box<SteamLibraryReport>,
    },
    ClipboardText {
        text: String,
    },
    ClipboardTextSet,
    DisplayReport {
        report: Option<Box<GuestDisplayReport>>,
    },
    ShutdownAccepted,
    Pong {
        nonce: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("transport I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("invalid protocol frame magic")]
    InvalidMagic,
    #[error("protocol version {0} is unsupported; expected {PROTOCOL_VERSION}")]
    UnsupportedVersion(u16),
    #[error("protocol frame declares {declared} payload bytes; maximum is {maximum}")]
    Oversized { declared: usize, maximum: usize },
    #[error("protocol payload is invalid JSON: {0}")]
    InvalidPayload(#[from] serde_json::Error),
    #[error("protocol decoder buffered {buffered} bytes; maximum is {maximum}")]
    BufferLimit { buffered: usize, maximum: usize },
}

/// Incremental decoder for transports whose receive buffers do not preserve
/// protocol-frame boundaries.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffered: Vec<u8>,
}

impl FrameDecoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the next ordered fragment to the decoder.
    ///
    /// The bound is one complete maximum-sized frame. Callers should drain
    /// complete messages with [`Self::next_message`] between fragments.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::BufferLimit`] if the fragment would grow the
    /// undecoded buffer beyond one maximum-sized frame.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), ProtocolError> {
        let buffered =
            self.buffered
                .len()
                .checked_add(bytes.len())
                .ok_or(ProtocolError::BufferLimit {
                    buffered: usize::MAX,
                    maximum: MAX_FRAME_BYTES,
                })?;
        if buffered > MAX_FRAME_BYTES {
            return Err(ProtocolError::BufferLimit {
                buffered,
                maximum: MAX_FRAME_BYTES,
            });
        }
        self.buffered.extend_from_slice(bytes);
        Ok(())
    }

    /// Returns the next complete message, or `None` when another fragment is
    /// required. Malformed headers are rejected as soon as they are complete.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed headers, unsupported versions,
    /// oversized payloads, or invalid JSON.
    pub fn next_message(&mut self) -> Result<Option<Message>, ProtocolError> {
        if self.buffered.len() < HEADER_BYTES {
            return Ok(None);
        }
        validate_header(&self.buffered[..HEADER_BYTES])?;
        let declared = payload_length(&self.buffered[..HEADER_BYTES])?;
        let frame_bytes = HEADER_BYTES + declared;
        if self.buffered.len() < frame_bytes {
            return Ok(None);
        }
        let message = serde_json::from_slice(&self.buffered[HEADER_BYTES..frame_bytes])?;
        self.buffered.drain(..frame_bytes);
        Ok(Some(message))
    }

    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        self.buffered.len()
    }
}

/// Writes one complete message to an ordered byte stream.
///
/// # Errors
///
/// Returns an error when serialization fails, the payload exceeds the protocol
/// limit, or the transport cannot accept the complete frame.
pub fn write_message(writer: &mut impl Write, message: &Message) -> Result<(), ProtocolError> {
    let frame = encode_message(message)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Encodes one complete message for a transport that queues owned byte
/// buffers instead of implementing [`Write`].
///
/// # Errors
///
/// Returns an error when serialization fails or the payload exceeds the
/// protocol limit.
pub fn encode_message(message: &Message) -> Result<Vec<u8>, ProtocolError> {
    let payload = serde_json::to_vec(message)?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(ProtocolError::Oversized {
            declared: payload.len(),
            maximum: MAX_PAYLOAD_BYTES,
        });
    }
    let payload_length = u32::try_from(payload.len()).map_err(|_| ProtocolError::Oversized {
        declared: payload.len(),
        maximum: MAX_PAYLOAD_BYTES,
    })?;

    let mut header = [0_u8; HEADER_BYTES];
    header[0..4].copy_from_slice(&MAGIC);
    header[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    header[6..8].copy_from_slice(&0_u16.to_be_bytes());
    header[8..12].copy_from_slice(&payload_length.to_be_bytes());
    let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Reads one complete message from an ordered byte stream.
///
/// Clean EOF before the next frame returns `Ok(None)`. EOF inside a frame is a
/// transport error.
///
/// # Errors
///
/// Returns an error for malformed headers, unsupported versions, oversized
/// payloads, invalid JSON, or transport failures.
pub fn read_message(reader: &mut impl Read) -> Result<Option<Message>, ProtocolError> {
    let mut header = [0_u8; HEADER_BYTES];
    match reader.read(&mut header[..1]) {
        Ok(0) => return Ok(None),
        Ok(_) => reader.read_exact(&mut header[1..])?,
        Err(error) => return Err(error.into()),
    }

    validate_header(&header)?;
    let declared = payload_length(&header)?;

    let mut payload = vec![0_u8; declared];
    reader.read_exact(&mut payload)?;
    Ok(Some(serde_json::from_slice(&payload)?))
}

fn validate_header(header: &[u8]) -> Result<(), ProtocolError> {
    debug_assert!(header.len() >= HEADER_BYTES);
    if header[0..4] != MAGIC || header[6..8] != [0, 0] {
        return Err(ProtocolError::InvalidMagic);
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let _ = payload_length(header)?;
    Ok(())
}

fn payload_length(header: &[u8]) -> Result<usize, ProtocolError> {
    debug_assert!(header.len() >= HEADER_BYTES);
    let declared = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if declared > MAX_PAYLOAD_BYTES {
        return Err(ProtocolError::Oversized {
            declared,
            maximum: MAX_PAYLOAD_BYTES,
        });
    }
    Ok(declared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use limen_core::SteamLibraryReport;
    use std::io::Cursor;

    #[test]
    fn unresolved_installs_do_not_change_the_older_app_wire_schema() {
        #[derive(Deserialize)]
        struct OlderReport {
            windows: Vec<GuestWindow>,
            apps: Option<Vec<LibraryApp>>,
        }
        let app = UnresolvedApp {
            discovery_id: format!("discovery-{}", "c".repeat(64)),
            display_name: "Installed app".into(),
            sources: vec![AppSource::Ea],
        };
        assert!(valid_unresolved_app(&app));
        let report = WindowReport {
            apps: Some(Vec::new()),
            unresolved_apps: Some(vec![app]),
            ..Default::default()
        };
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("needs-setup"));
        let older: OlderReport = serde_json::from_str(&json).unwrap();
        assert!(older.windows.is_empty() && older.apps.unwrap().is_empty());
        let old: WindowReport = serde_json::from_str(r#"{"windows":[],"message":""}"#).unwrap();
        assert!(old.unresolved_apps.is_none());
    }

    #[test]
    fn discovery_identity_is_inventory_only_and_never_claims_ready() {
        let mut app = LibraryApp {
            title_id: format!("discovery-{}", "a".repeat(64)),
            display_name: "Installed app".into(),
            installation_state: limen_core::AppInstallationState::NeedsSetup,
            sources: vec![AppSource::Ubisoft],
        };
        assert!(valid_library_app(&app));
        assert!(!valid_library_app_id(&app.title_id));
        app.installation_state = limen_core::AppInstallationState::Installed;
        assert!(!valid_library_app(&app));
        for id in ["discovery-../app", "discovery-", "discovery-ABC"] {
            assert!(!valid_discovery_app_id(id));
        }
    }

    #[test]
    fn app_inventory_and_actions_are_absent_on_old_guests() {
        let report: WindowReport = serde_json::from_str(r#"{"windows":[],"message":""}"#).unwrap();
        assert!(
            !report.app_launch_supported && !report.app_add_supported && !report.app_link_supported
        );
        assert!(report.apps.is_none() && report.app_result.is_none());
        let app = LibraryApp {
            title_id: format!("exe-{}", "a".repeat(64)),
            display_name: "Portable app".into(),
            installation_state: limen_core::AppInstallationState::Installed,
            sources: vec![AppSource::WindowsInstaller, AppSource::StartMenu],
        };
        assert!(valid_library_app(&app));
        let json = serde_json::to_value(&app).unwrap();
        assert!(json.get("path").is_none() && json.get("prefix").is_none());
        assert_eq!(serde_json::from_value::<LibraryApp>(json).unwrap(), app);
        for title_id in [
            "exe-../program",
            "steam-480",
            "exe-ABC",
            "",
            "exe-$(command)",
        ] {
            assert!(!valid_library_app_id(title_id));
        }
        for request in [
            WindowRequest::LaunchApp {
                title_id: app.title_id,
                request_id: 42,
            },
            WindowRequest::AddApp { request_id: 43 },
            WindowRequest::LinkApp {
                discovery_id: format!("discovery-{}", "a".repeat(64)),
                request_id: 44,
            },
        ] {
            let json = serde_json::to_vec(&request).unwrap();
            assert_eq!(
                serde_json::from_slice::<WindowRequest>(&json).unwrap(),
                request
            );
        }
    }

    #[test]
    fn guest_controls_old_report_does_not_advertise_new_actions() {
        let report: WindowReport = serde_json::from_str(r#"{"windows":[],"message":""}"#).unwrap();
        assert!(report.guest_controls.is_none());
        for (control, value) in [(GuestControl::Volume, 0), (GuestControl::Brightness, 20)] {
            let request = WindowRequest::SetGuestControl {
                control,
                value,
                request_id: 42,
            };
            let json = serde_json::to_value(&request).unwrap();
            assert_eq!(json["action"], "set-guest-control");
            assert_eq!(
                serde_json::from_value::<WindowRequest>(json).unwrap(),
                request
            );
        }
        assert!(!GuestControl::Brightness.accepts(19));
        assert!(!GuestControl::Volume.accepts(101));
    }

    #[test]
    fn guest_controls_report_preserves_optional_samples_and_correlated_results() {
        let report = WindowReport {
            guest_controls: Some(GuestControlsReport {
                volume: None,
                brightness: Some(80),
                sample_age_ms: Some(25),
                results: vec![GuestControlResult {
                    request_id: 42,
                    control: GuestControl::Volume,
                    value: 50,
                    message: "No audio sink".into(),
                    error: true,
                }],
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(serde_json::from_str::<WindowReport>(&json).unwrap(), report);
    }

    #[test]
    fn overview_uses_window_control_without_input_events() {
        let request = Message::Request(Request {
            id: 42,
            command: RequestCommand::WindowControl {
                request: WindowRequest::Overview,
            },
        });
        let encoded = encode_message(&request).unwrap();
        let decoded = read_message(&mut Cursor::new(encoded)).unwrap();
        assert_eq!(decoded, Some(request));
    }

    #[test]
    fn legacy_hello_requests_no_new_feature_names() {
        let hello: RequestCommand = serde_json::from_str(
            r#"{"name":"hello","host_version":"test-build","minimum_protocol":2,"maximum_protocol":2}"#,
        )
        .unwrap();
        let RequestCommand::Hello {
            requested_features, ..
        } = &hello
        else {
            panic!("expected hello");
        };
        assert!(requested_features.is_empty());
        assert!(
            serde_json::to_value(hello)
                .unwrap()
                .get("requested_features")
                .is_none()
        );
    }

    #[test]
    fn gamepad_opt_in_decodes_with_the_previous_hello_schema() {
        // The old agent's internally tagged enum ignores unknown variant
        // fields, while its enum-valued feature list rejects unknown names.
        #[derive(Debug, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        enum OldFeature {
            WindowOverview,
        }
        #[derive(Deserialize)]
        #[serde(tag = "name", rename_all = "kebab-case")]
        enum OldCommand {
            Hello {
                host_version: String,
                minimum_protocol: u16,
                maximum_protocol: u16,
                requested_features: Vec<OldFeature>,
            },
        }
        let hello = RequestCommand::Hello {
            host_version: "new-host".into(),
            minimum_protocol: PROTOCOL_VERSION,
            maximum_protocol: PROTOCOL_VERSION,
            requested_features: vec![AgentFeature::WindowOverview],
            gamepad_forwarding: true,
        };
        let encoded = serde_json::to_vec(&hello).unwrap();
        let OldCommand::Hello {
            host_version,
            minimum_protocol,
            maximum_protocol,
            requested_features,
        } = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(host_version, "new-host");
        assert_eq!(
            (minimum_protocol, maximum_protocol),
            (PROTOCOL_VERSION, PROTOCOL_VERSION)
        );
        assert!(matches!(
            requested_features.as_slice(),
            [OldFeature::WindowOverview]
        ));
        let mut bad: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        bad["requested_features"] = serde_json::json!(["gamepads"]);
        assert!(serde_json::from_value::<OldCommand>(bad).is_err());
    }

    fn ping() -> Message {
        Message::Request(Request {
            id: 42,
            command: RequestCommand::Ping { nonce: 7 },
        })
    }

    #[test]
    fn round_trips_the_optional_steam_library_response() {
        let message = Message::Response(Response {
            id: 3,
            body: ResponseBody::Success {
                payload: ResponsePayload::SteamLibrary {
                    library: Box::new(SteamLibraryReport::unavailable()),
                },
            },
        });
        let encoded = encode_message(&message).unwrap();
        assert_eq!(
            read_message(&mut Cursor::new(encoded)).unwrap(),
            Some(message)
        );
    }

    #[test]
    fn round_trips_a_message() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &ping()).unwrap();
        assert_eq!(read_message(&mut Cursor::new(bytes)).unwrap(), Some(ping()));
    }

    #[test]
    fn clean_eof_is_not_an_error() {
        assert_eq!(read_message(&mut Cursor::new(Vec::new())).unwrap(), None);
    }

    #[test]
    fn rejects_an_oversized_frame_before_allocating_it() {
        let mut header = [0_u8; HEADER_BYTES];
        header[0..4].copy_from_slice(&MAGIC);
        header[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        let declared = u32::try_from(MAX_PAYLOAD_BYTES + 1).unwrap();
        header[8..12].copy_from_slice(&declared.to_be_bytes());
        let error = read_message(&mut Cursor::new(header)).unwrap_err();
        assert!(matches!(error, ProtocolError::Oversized { .. }));
    }

    #[test]
    fn rejects_an_unsupported_frame_version() {
        let mut header = [0_u8; HEADER_BYTES];
        header[0..4].copy_from_slice(&MAGIC);
        header[4..6].copy_from_slice(&(PROTOCOL_VERSION + 1).to_be_bytes());
        let error = read_message(&mut Cursor::new(header)).unwrap_err();
        assert!(matches!(error, ProtocolError::UnsupportedVersion(_)));
    }

    #[test]
    fn incrementally_decodes_every_possible_split() {
        let frame = encode_message(&ping()).unwrap();
        for split in 0..=frame.len() {
            let mut decoder = FrameDecoder::new();
            decoder.push(&frame[..split]).unwrap();
            assert_eq!(
                decoder.next_message().unwrap(),
                (split == frame.len()).then(ping)
            );
            decoder.push(&frame[split..]).unwrap();
            if split != frame.len() {
                assert_eq!(decoder.next_message().unwrap(), Some(ping()));
            }
            assert_eq!(decoder.buffered_bytes(), 0);
        }
    }

    #[test]
    fn incrementally_decodes_back_to_back_frames() {
        let mut bytes = encode_message(&ping()).unwrap();
        bytes.extend_from_slice(&encode_message(&ping()).unwrap());
        let first_len = encode_message(&ping()).unwrap().len();
        let mut decoder = FrameDecoder::new();
        decoder.push(&bytes[..first_len]).unwrap();
        assert_eq!(decoder.next_message().unwrap(), Some(ping()));
        decoder.push(&bytes[first_len..]).unwrap();
        assert_eq!(decoder.next_message().unwrap(), Some(ping()));
        assert_eq!(decoder.next_message().unwrap(), None);
    }

    #[test]
    fn incremental_decoder_is_bounded() {
        let mut decoder = FrameDecoder::new();
        let error = decoder.push(&vec![0; MAX_FRAME_BYTES + 1]).unwrap_err();
        assert!(matches!(error, ProtocolError::BufferLimit { .. }));
    }
}
