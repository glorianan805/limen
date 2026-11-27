//! App orchestration for one Limen VM session.
//!
//! The native UI talks to this module, never directly to a child process or
//! guest disk. Process/resource mechanics live in `vm_process`, bounded output
//! ingress lives in `vm_output`, and this controller keeps lifecycle intent,
//! report interpretation, and user-facing observations together.

pub use crate::vm_output::{VmLogLine, VmLogStream};
use crate::{
    bundle_resources::BundleResources,
    disk_recovery::{
        DiskRecoveryRequired, VmDiskRecoveryTarget, VmDiskState, inspect_default_vm_disk,
    },
    disk_store::DiskStore,
    runtime_store::RuntimeResources,
    vm_output::MAX_RETAINED_LOG_LINES,
    vm_process::VmmProcess,
    vm_service::{
        PreparedDirectBoot, VmLaunchPlan, prepare_default_direct_boot, prepare_steam_direct_boot,
    },
};
use anyhow::{Context, Result, bail};
use limen_core::{
    AppPreferences, FailureStage, GraphicsStack, RuntimeCapabilities, SteamLibraryReport,
    VmLifecycle, VmLifecycleEvent, VmLifecycleState,
};
use limen_disk_lease::{DiskAccess, DiskSession};
use limen_xpc::PresentationRelay;
use std::{
    collections::VecDeque,
    fmt::Write as _,
    path::PathBuf,
    process::{ExitStatus, Stdio},
    time::{Duration, Instant},
};

const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(30);
const QUIT_STOP_TIMEOUT: Duration = Duration::from_secs(45);

/// A process observation that a Home or Diagnostics view can render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmProcessObservation {
    Running,
    Exited(ExitStatus),
}

/// Orchestrates the process-owned resources for Limen's one app VM.
#[derive(Debug, Default)]
pub struct VmController {
    lifecycle: VmLifecycle,
    process: Option<VmmProcess>,
    logs: VecDeque<VmLogLine>,
    capabilities: Option<RuntimeCapabilities>,
    steam_library: Option<SteamLibraryReport>,
    display_report: Option<limen_core::GuestDisplayReport>,
    windows: Option<limen_protocol::WindowReport>,
    window_report_at: Option<Instant>,
    window_close: Option<(String, Instant)>,
    window_notice: Option<String>,
    window_service_error: Option<String>,
    revision: u64,
    library_revision: u64,
    steam_launch_sequence: u64,
    last_steam_launch: Option<(u32, Instant)>,
    last_app_launch: Option<(String, Instant)>,
    session_logs_root: Option<PathBuf>,
    session_log: Option<crate::session_log::SessionLog>,
    session_selection: String,
    session_catalogue: Option<limen_core::GraphicsCatalogue>,
    stop_requested_at: Option<Instant>,
    quit_requested_at: Option<Instant>,
    force_stop_offered: bool,
    clean_guest_poweroff: bool,
    program_renderer_failure: Option<limen_core::GraphicsContextFailure>,
    desktop_restarting: bool,
    shader_activity: crate::shader_activity::ShaderActivity,
    last_shader_notice: Option<String>,
    disk_space: Option<limen_core::DiskSpaceReport>,
    developer_access_error: Option<String>,
    session_telemetry: Option<crate::telemetry_runtime::SessionTelemetry>,
    telemetry_upload: Option<crate::telemetry_upload::UploadWorker>,
}

impl VmController {
    /// Resume the existing queue after restart, including History ratings while
    /// Linux is off. No transport starts before the current sharing decision.
    /// # Errors
    /// Returns a local consent or worker creation error.
    pub fn resume_summary_uploads(&mut self, root: &std::path::Path) -> Result<()> {
        let store = crate::telemetry_store::TelemetryStore::open(root)?;
        if store.consent()?.choice != crate::telemetry::ConsentChoice::Granted {
            return Ok(());
        }
        if self.telemetry_upload.is_none() {
            self.telemetry_upload = crate::telemetry_upload::UploadWorker::start(
                store,
                crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT,
            )?;
        }
        self.wake_telemetry_upload();
        Ok(())
    }
    /// Wake the existing consent-gated queue after an explicit local rating.
    pub fn wake_telemetry_upload(&self) {
        if let Some(worker) = &self.telemetry_upload {
            worker.wakeup().notify();
        }
    }
    #[must_use]
    pub fn guest_windows(&self) -> Option<&limen_protocol::WindowReport> {
        self.window_report_at
            .filter(|at| at.elapsed() < Duration::from_secs(5))?;
        self.windows.as_ref().filter(|report| !report.error)
    }

    /// Controls are independent of the compositor's window-list health.
    #[must_use]
    pub fn guest_controls(&self) -> Option<&limen_protocol::GuestControlsReport> {
        self.window_report_at
            .filter(|at| at.elapsed() < Duration::from_secs(5))?;
        self.windows.as_ref()?.guest_controls.as_ref()
    }

    /// App inventory and chooser support do not depend on the window-list bridge.
    #[must_use]
    pub fn guest_app_inventory(&self) -> Option<&limen_protocol::WindowReport> {
        self.window_report_at
            .filter(|at| at.elapsed() < Duration::from_secs(5))?;
        self.windows.as_ref()
    }

    #[must_use]
    pub fn window_notice(&self) -> Option<&str> {
        self.window_service_error
            .as_deref()
            .or(self.window_notice.as_deref())
    }

    #[must_use]
    pub fn window_terminate_available(&self) -> Option<&str> {
        let (id, started) = self.window_close.as_ref()?;
        (started.elapsed() >= Duration::from_secs(5)
            && self
                .guest_windows()?
                .windows
                .iter()
                .any(|w| w.id == *id && w.can_terminate))
        .then_some(id.as_str())
    }

    /// Forward only after this VMM and guest negotiate controller support.
    ///
    /// # Errors
    /// Rejects invalid controls, shutdown, missing support or a broken transport.
    pub fn send_gamepads(&mut self, pads: limen_protocol::GamepadSnapshot) -> Result<()> {
        anyhow::ensure!(
            self.gamepads_available(),
            "Controller support needs an update."
        );
        anyhow::ensure!(
            limen_protocol::valid_gamepads(&pads),
            "invalid controller state"
        );
        anyhow::ensure!(self.stop_requested_at.is_none(), "Limen is shutting down.");
        self.process
            .as_mut()
            .context("Limen isn’t running.")?
            .window_request(&limen_protocol::WindowRequest::SetGamepads { pads })
    }

    /// Controller support is independent of compositor window-list failures.
    #[must_use]
    pub fn gamepads_available(&self) -> bool {
        self.window_report_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
            && self
                .windows
                .as_ref()
                .is_some_and(|report| report.gamepads_supported)
    }

    fn validate_app_request(&self, request: &limen_protocol::WindowRequest) -> Result<()> {
        if let limen_protocol::WindowRequest::LaunchApp {
            title_id,
            request_id,
        } = request
        {
            anyhow::ensure!(
                limen_protocol::valid_library_app_id(title_id) && *request_id != 0,
                "Invalid app launch identity"
            );
            let report = self
                .guest_app_inventory()
                .context("App controls aren’t available yet.")?;
            anyhow::ensure!(
                report.app_launch_supported,
                "Limen needs an update to start this app from the Library."
            );
            anyhow::ensure!(
                report
                    .apps
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|app| app.title_id == *title_id
                        && limen_protocol::valid_library_app(app)
                        && app.installation_state == limen_core::AppInstallationState::Installed),
                "This app is missing or isn’t ready. Check that it’s installed, then try again."
            );
            anyhow::ensure!(self.stop_requested_at.is_none(), "Limen is shutting down.");
            anyhow::ensure!(
                self.last_app_launch
                    .as_ref()
                    .is_none_or(|(previous, at)| previous != title_id
                        || at.elapsed() >= Duration::from_secs(5)),
                "This app is already starting. Check its window on the desktop."
            );
        }
        if let limen_protocol::WindowRequest::AddApp { request_id } = request {
            anyhow::ensure!(*request_id != 0, "Invalid Add App request identity");
            anyhow::ensure!(
                self.guest_app_inventory()
                    .is_some_and(|report| report.app_add_supported),
                "Limen needs an update to add apps from the Library."
            );
            anyhow::ensure!(self.stop_requested_at.is_none(), "Limen is shutting down.");
        }
        if let limen_protocol::WindowRequest::LinkApp {
            discovery_id,
            request_id,
        } = request
        {
            anyhow::ensure!(
                limen_protocol::valid_discovery_app_id(discovery_id) && *request_id != 0,
                "Invalid installed app identity"
            );
            let report = self
                .guest_app_inventory()
                .context("App controls aren’t available yet.")?;
            anyhow::ensure!(
                report.app_link_supported,
                "Update Limen to link installed apps."
            );
            anyhow::ensure!(
                report
                    .unresolved_apps
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|app| &app.discovery_id == discovery_id
                        && limen_protocol::valid_unresolved_app(app)),
                "This install changed. Restart Limen to update the Library, then try again."
            );
            anyhow::ensure!(self.stop_requested_at.is_none(), "Limen is shutting down.");
        }
        Ok(())
    }

    /// Send a compositor request over the owned VMM's control pipe.
    ///
    /// # Errors
    /// Returns an error if the guest has no fresh window report or transport.
    pub fn request_window(&mut self, request: &limen_protocol::WindowRequest) -> Result<()> {
        if let limen_protocol::WindowRequest::SetGamepads { pads } = request {
            return self.send_gamepads(*pads);
        }
        if matches!(
            request,
            limen_protocol::WindowRequest::ReadGuestControls
                | limen_protocol::WindowRequest::SetGuestControl { .. }
        ) {
            anyhow::ensure!(
                self.guest_controls().is_some(),
                "Volume and brightness aren’t available yet. Start or update Limen, then try again."
            );
            anyhow::ensure!(self.stop_requested_at.is_none(), "Limen is shutting down.");
        } else if matches!(
            request,
            limen_protocol::WindowRequest::LaunchApp { .. }
                | limen_protocol::WindowRequest::AddApp { .. }
                | limen_protocol::WindowRequest::LinkApp { .. }
        ) {
            self.validate_app_request(request)?;
        } else {
            anyhow::ensure!(
                self.guest_windows().is_some(),
                "Window controls aren’t available right now."
            );
        }
        if let limen_protocol::WindowRequest::SetGuestControl {
            control,
            value,
            request_id,
        } = request
        {
            anyhow::ensure!(
                control.accepts(*value) && *request_id != 0,
                "Invalid guest control request"
            );
        }
        if matches!(request, limen_protocol::WindowRequest::RefreshLibrary) {
            anyhow::ensure!(
                self.guest_windows()
                    .is_some_and(|report| report.library_refresh_supported),
                "Limen can’t refresh the Library yet. Update Limen or restart it, then try again."
            );
        }
        if let limen_protocol::WindowRequest::LaunchSteam { app_id, request_id } = request {
            anyhow::ensure!(
                *app_id != 0 && *request_id != 0,
                "Invalid Steam launch identity"
            );
            anyhow::ensure!(
                self.guest_windows()
                    .is_some_and(|report| report.steam_launch_supported),
                "Limen needs an update to start apps from the Library. Start this app from Steam on the desktop instead."
            );
            anyhow::ensure!(
                self.steam_library.as_ref().is_some_and(|library| library
                    .titles
                    .iter()
                    .any(|title| title.title_id == format!("steam-{app_id}"))),
                "This app is no longer installed."
            );
            anyhow::ensure!(self.stop_requested_at.is_none(), "Limen is shutting down.");
            anyhow::ensure!(
                self.last_steam_launch
                    .is_none_or(|(previous, at)| previous != *app_id
                        || at.elapsed() >= Duration::from_secs(5)),
                "This app was just sent to Steam. Check Steam on the desktop."
            );
        }
        if let limen_protocol::WindowRequest::Terminate { id } = request {
            anyhow::ensure!(
                self.window_terminate_available() == Some(id.as_str()),
                "Close must time out before termination is offered"
            );
        }
        self.process
            .as_mut()
            .context("Limen isn’t running.")?
            .window_request(request)?;
        if let limen_protocol::WindowRequest::LaunchSteam { app_id, .. } = request {
            self.last_steam_launch = Some((*app_id, Instant::now()));
        }
        if let limen_protocol::WindowRequest::LaunchApp { title_id, .. } = request {
            self.last_app_launch = Some((title_id.clone(), Instant::now()));
        }
        if let limen_protocol::WindowRequest::Close { id } = request
            && self
                .window_close
                .as_ref()
                .is_none_or(|(pending, _)| pending != id)
        {
            self.window_close = Some((id.clone(), Instant::now()));
            self.window_notice = Some("Asked the app to close. Waiting up to five seconds…".into());
        }
        Ok(())
    }
    /// Request Steam in the existing desktop without restarting presentation.
    ///
    /// # Errors
    /// Requires fresh negotiated support, an installed `AppID` and a live pipe.
    pub fn request_steam_launch(&mut self, app_id: u32) -> Result<u64> {
        self.steam_launch_sequence = self.steam_launch_sequence.wrapping_add(1).max(1);
        let request_id = self.steam_launch_sequence;
        self.request_window(&limen_protocol::WindowRequest::LaunchSteam { app_id, request_id })?;
        Ok(request_id)
    }

    /// Request a reported Windows program without sending paths or arguments.
    ///
    /// # Errors
    /// Refuses old guests, unknown/missing apps, stale reports or no transport.
    pub fn request_app_launch(&mut self, title_id: &str) -> Result<u64> {
        self.steam_launch_sequence = self.steam_launch_sequence.wrapping_add(1).max(1);
        let request_id = self.steam_launch_sequence;
        self.request_window(&limen_protocol::WindowRequest::LaunchApp {
            title_id: title_id.to_owned(),
            request_id,
        })?;
        Ok(request_id)
    }

    /// Open the guest file chooser; selecting a program never executes it.
    ///
    /// # Errors
    /// Refuses old guests, stale reports, shutdown or unavailable transport.
    pub fn request_add_app(&mut self) -> Result<u64> {
        self.steam_launch_sequence = self.steam_launch_sequence.wrapping_add(1).max(1);
        let request_id = self.steam_launch_sequence;
        self.request_window(&limen_protocol::WindowRequest::AddApp { request_id })?;
        Ok(request_id)
    }

    /// Link a fresh unresolved install without accepting a host path or command.
    ///
    /// # Errors
    /// Refuses old guests, stale/unknown identities, shutdown or no transport.
    pub fn request_link_app(&mut self, discovery_id: &str) -> Result<u64> {
        self.steam_launch_sequence = self.steam_launch_sequence.wrapping_add(1).max(1);
        let request_id = self.steam_launch_sequence;
        self.request_window(&limen_protocol::WindowRequest::LinkApp {
            discovery_id: discovery_id.into(),
            request_id,
        })?;
        Ok(request_id)
    }

    /// Only inventory/capability changes invalidate Library menus.
    #[must_use]
    pub const fn library_revision(&self) -> u64 {
        self.library_revision
    }

    #[must_use]
    pub fn developer_access_error(&self) -> Option<&str> {
        self.developer_access_error.as_deref()
    }
    /// Configure persistent diagnostics before starting a session.
    ///
    /// # Errors
    /// Refuses changing the destination of a live session or a relative root.
    pub fn set_session_logs_root(&mut self, root: PathBuf) -> Result<()> {
        anyhow::ensure!(
            !self.owns_process() && root.is_absolute(),
            "session log root must be absolute and set before boot"
        );
        self.session_logs_root = Some(root);
        Ok(())
    }

    #[must_use]
    /// The log folder of the VM session a game session ran in, if still kept.
    pub fn session_log_for(&self, started_unix_seconds: u64) -> Option<PathBuf> {
        let root = self.session_logs_root.as_ref()?;
        crate::session_log::folder_for(root, started_unix_seconds).unwrap_or_else(|error| {
            eprintln!("Session log lookup failed: {error:#}");
            None
        })
    }
    pub fn session_log_path(&self) -> Option<&std::path::Path> {
        self.session_log
            .as_ref()
            .map(crate::session_log::SessionLog::path)
    }

    // Diagnostics are optional. A failed create/append/summary must never
    // strand startup or hide the final process observation.
    fn start_session_log(&mut self) {
        self.session_log = None;
        if let Some(root) = &self.session_logs_root {
            match crate::session_log::SessionLog::create(root) {
                Ok(log) => self.session_log = Some(log),
                Err(error) => self.session_log_warning("create session log", &error),
            }
        }
    }

    fn with_session_log(
        &mut self,
        operation: &str,
        write: impl FnOnce(&crate::session_log::SessionLog) -> Result<()>,
    ) {
        if let Some(log) = &self.session_log
            && let Err(error) = write(log)
        {
            self.session_log_warning(operation, &error);
        }
    }

    fn session_log_warning(&mut self, operation: &str, error: &anyhow::Error) {
        let line = format!(
            "Session log warning ({operation}): {}",
            crate::session_log::redact(&format!("{error:#}"))
        );
        eprintln!("{line}");
        self.logs.push_back(VmLogLine {
            stream: VmLogStream::StandardError,
            line,
        });
        if self.logs.len() > MAX_RETAINED_LOG_LINES {
            self.logs.pop_front();
        }
        self.bump_revision();
    }

    fn persist_session_summary(&mut self, summary: &str) {
        self.with_session_log("write session summary", |log| log.summary(summary));
    }

    fn record_disk_growth(&mut self, from: u64, to: u64) {
        self.with_session_log("append disk growth", |log| {
            log.line(
                "disk",
                &format!("grew the Linux disk from {from} to {to} bytes"),
            )
        });
    }

    /// Persist app-side presentation diagnostics alongside the child's output.
    pub fn record_session_diagnostic(&self, message: &str) {
        if let Some(log) = &self.session_log
            && let Err(error) = log.line("app", message)
        {
            eprintln!("Session log write failed: {error}");
        }
    }

    /// Explain the actual failing layer, retaining its diagnostic and log path.
    #[must_use]
    pub fn failure_notice(&self) -> String {
        let reason = match self.lifecycle.state() {
            VmLifecycleState::Failed { stage, message } => {
                let headline = match stage {
                    FailureStage::Vm => "Limen stopped unexpectedly.",
                    FailureStage::Renderer => "Graphics stopped working.",
                    FailureStage::Display => "The display stopped working.",
                    FailureStage::Settings => "Limen couldn’t start with the current settings.",
                    FailureStage::Disk => "Limen ran into a problem with its disk.",
                    FailureStage::Guest => "The Limen desktop stopped unexpectedly.",
                    FailureStage::Steam => "Steam ran into a problem.",
                    FailureStage::Game => "The game ran into a problem.",
                };
                let safe = crate::session_log::redact(message);
                let excerpt: String = safe.chars().take(400).collect();
                format!(
                    "{headline}\nDetails: {excerpt}{}",
                    if safe.chars().count() > 400 {
                        "…"
                    } else {
                        ""
                    }
                )
            }
            _ => "Limen stopped without reporting a problem.".into(),
        };
        self.session_log_path().map_or(reason.clone(), |path| {
            format!("{reason}\nSession log: {}", path.display())
        })
    }
    /// A contained program failure must not replace the desktop lifecycle.
    #[must_use]
    pub fn program_renderer_failure_notice(&self) -> Option<String> {
        if let Some(notice) = self.desktop_restart_notice() {
            return Some(notice.into());
        }
        self.program_renderer_failure.as_ref().map(|failure| {
            format!(
                "A program’s graphics stopped working (context {}). The desktop is still running.",
                failure.context
            )
        })
    }

    #[must_use]
    pub fn desktop_restart_notice(&self) -> Option<&'static str> {
        self.desktop_restarting.then_some("Desktop is restarting")
    }

    #[must_use]
    pub fn shader_activity_notice(&self) -> Option<String> {
        self.shader_activity.notice(Instant::now())
    }

    /// The compile/renderer-wait notice for the Home card, unless hidden.
    #[must_use]
    pub fn shader_activity_card_notice(&self) -> Option<String> {
        self.shader_activity.card_notice(Instant::now())
    }

    /// Hide the current compile/renderer-wait notice from the Home card. The
    /// window subtitle keeps reporting it.
    pub fn hide_shader_activity_card(&mut self) {
        self.shader_activity.hide_card(Instant::now());
    }

    #[must_use]
    pub fn disk_space_notice(&self) -> Option<String> {
        self.disk_space
            .and_then(limen_core::DiskSpaceReport::notice)
    }

    #[must_use]
    pub fn disk_io_paused(&self) -> bool {
        self.owns_process() && self.disk_space.is_some_and(|report| report.paused)
    }

    /// Retry the held host storage operation; only the VMM can confirm success.
    /// # Errors
    /// Returns an error if no paused child exists or signaling fails.
    pub fn resume_disk_io(&self) -> Result<()> {
        anyhow::ensure!(self.disk_io_paused(), "Limen isn’t paused.");
        self.process
            .as_ref()
            .context("no VMM child")?
            .request_storage_resume()?;
        self.record_session_diagnostic("Resume disk I/O requested.");
        Ok(())
    }

    fn update_shader_notice_at(&mut self, now: Instant) {
        let notice = self.shader_activity.notice(now);
        if notice != self.last_shader_notice {
            self.record_session_diagnostic(
                notice
                    .as_deref()
                    .unwrap_or("Shader compilation notice cleared."),
            );
            self.last_shader_notice = notice;
            self.bump_revision();
        }
    }

    /// Create a controller with no guest process or mutable-disk operation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the state the app must show rather than inferring one from a PID.
    #[must_use]
    pub fn lifecycle(&self) -> &VmLifecycleState {
        self.lifecycle.state()
    }

    /// Return the retained tail of VMM output for the Diagnostics view.
    #[must_use]
    pub fn logs(&self) -> &VecDeque<VmLogLine> {
        &self.logs
    }

    /// Return the last bounded Steam inventory the active guest reported.
    ///
    /// Absence means the guest did not advertise or complete the optional
    /// report; it never means Steam is unavailable or signed out.
    #[must_use]
    pub fn steam_library(&self) -> Option<&SteamLibraryReport> {
        self.steam_library.as_ref()
    }

    #[must_use]
    pub fn display_report(&self) -> Option<&limen_core::GuestDisplayReport> {
        self.display_report.as_ref()
    }

    /// Return the last bounded capability projection emitted by the active
    /// guest. Absence is not a negative capability result.
    #[must_use]
    pub fn capabilities(&self) -> Option<&RuntimeCapabilities> {
        self.capabilities.as_ref()
    }

    /// Monotonic generation of lifecycle/capability/library state that native
    /// UI surfaces render. Health polling may continue without repainting when
    /// this value is unchanged.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Whether the app still owns a VMM child process, regardless of lifecycle
    /// label. Recovery UI uses this to stay unavailable until process ownership
    /// is fully gone.
    #[must_use]
    pub fn owns_process(&self) -> bool {
        self.process.is_some()
    }

    /// A timeout offers an action; it never terminates the guest by itself.
    #[must_use]
    pub fn force_stop_available(&self) -> bool {
        self.owns_process()
            && (self.force_stop_offered
                || matches!(self.lifecycle(), VmLifecycleState::Failed { .. }))
    }

    fn update_stop_timeout_at(&mut self, now: Instant) {
        if self.owns_process()
            && !self.force_stop_offered
            && self
                .stop_requested_at
                .is_some_and(|start| now.saturating_duration_since(start) >= GRACEFUL_STOP_TIMEOUT)
        {
            self.force_stop_offered = true;
            self.bump_revision();
        }
    }

    /// Inspect the app-owned default VM disk without starting or mutating it.
    #[must_use]
    pub fn default_disk_state(&self, disks: &DiskStore) -> VmDiskState {
        if self
            .process
            .as_ref()
            .is_some_and(VmmProcess::has_disk_session)
        {
            return VmDiskState::InUse {
                path: disks.default_disk_path(),
            };
        }
        inspect_default_vm_disk(disks)
    }

    /// Produce the handoff token a future explicit recovery backend will use.
    ///
    /// This proves the controller owns no process and that the disk is
    /// quarantined at inspection time. It performs no repair and clears no
    /// quarantine state.
    ///
    /// # Errors
    ///
    /// Returns an error while a process is owned or when the disk is not in a
    /// recoverable quarantined state.
    pub fn recovery_target(&self, disks: &DiskStore) -> Result<VmDiskRecoveryTarget> {
        if self.process.is_some() {
            bail!("cannot hand off a VM disk for recovery while a VMM child is still owned");
        }
        match self.default_disk_state(disks) {
            VmDiskState::Quarantined { path } => Ok(VmDiskRecoveryTarget::new(path)),
            VmDiskState::InUse { path } => {
                bail!(
                    "VM disk is currently owned and cannot be recovered: {}",
                    path.display()
                )
            }
            VmDiskState::InvalidIdentity { message, .. }
            | VmDiskState::InspectionError { message, .. } => bail!(message),
            VmDiskState::Available { path } | VmDiskState::MissingCanCreate { path } => {
                bail!("VM disk does not require recovery: {}", path.display())
            }
        }
    }

    /// Prepare the app-owned disk and start one VMM child without blocking UI.
    ///
    /// # Errors
    ///
    /// Returns an error after recording the correct disk or VMM failure stage.
    /// It refuses a second start while a live child remains owned by this
    /// controller and never changes a disk after the child is started.
    pub fn prepare_and_start(
        &mut self,
        resources: &BundleResources,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        preferences: &AppPreferences,
        stack: &GraphicsStack,
    ) -> Result<PreparedDirectBoot> {
        self.prepare_and_start_with(
            resources,
            runtime,
            disks,
            preferences,
            stack,
            false,
            None,
            None,
        )
    }

    /// Start the ordinary desktop through Home's app-owned presentation
    /// session.  These two values are process-local launch metadata only; the
    /// VMM still receives its `IOSurface` capabilities through the XPC broker.
    ///
    /// # Errors
    /// Returns lifecycle, disk preparation, presentation inheritance or child
    /// launch errors without releasing ownership of a live child or disk.
    #[allow(clippy::too_many_arguments)] // Explicit adapter to the existing launch contract.
    pub fn prepare_and_start_embedded(
        &mut self,
        resources: &BundleResources,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        preferences: &AppPreferences,
        stack: &GraphicsStack,
        presentation_session: &str,
        presentation_configuration: &str,
        presentation_relay: &PresentationRelay,
    ) -> Result<PreparedDirectBoot> {
        self.prepare_and_start_with(
            resources,
            runtime,
            disks,
            preferences,
            stack,
            false,
            None,
            Some((
                presentation_session,
                presentation_configuration,
                presentation_relay,
            )),
        )
    }

    /// Prepare and start a fresh desktop session that opens the native Steam
    /// client.  This is used only after the Library has resolved a reported,
    /// eligible title stack; the VMM remains unaware of title preferences.
    ///
    /// # Errors
    ///
    /// Returns the same lifecycle, disk, or VMM-start errors as a normal
    /// desktop start.
    pub fn prepare_and_start_steam(
        &mut self,
        resources: &BundleResources,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        preferences: &AppPreferences,
        stack: &GraphicsStack,
    ) -> Result<PreparedDirectBoot> {
        self.prepare_and_start_with(
            resources,
            runtime,
            disks,
            preferences,
            stack,
            true,
            None,
            None,
        )
    }

    /// Start the Steam-first desktop through Home's embedded presentation
    /// session.
    ///
    /// # Errors
    /// Returns the same lifecycle, disk and presentation errors as the
    /// ordinary embedded desktop launch.
    #[allow(clippy::too_many_arguments)] // Explicit adapter to the existing launch contract.
    pub fn prepare_and_start_steam_embedded(
        &mut self,
        resources: &BundleResources,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        preferences: &AppPreferences,
        stack: &GraphicsStack,
        presentation_session: &str,
        presentation_configuration: &str,
        presentation_relay: &PresentationRelay,
    ) -> Result<PreparedDirectBoot> {
        self.prepare_and_start_with(
            resources,
            runtime,
            disks,
            preferences,
            stack,
            true,
            None,
            Some((
                presentation_session,
                presentation_configuration,
                presentation_relay,
            )),
        )
    }

    /// Start a guest-observed title through Home with an explicit next-session stack.
    ///
    /// # Errors
    /// Rejects invalid IDs and duplicate starts before acquiring disk or presenter state.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_and_start_title_embedded(
        &mut self,
        resources: &BundleResources,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        preferences: &AppPreferences,
        stack: &GraphicsStack,
        title_id: &str,
        presentation_session: &str,
        presentation_configuration: &str,
        presentation_relay: &PresentationRelay,
    ) -> Result<PreparedDirectBoot> {
        crate::vm_service::steam_app_id(title_id)?;
        self.prepare_and_start_with(
            resources,
            runtime,
            disks,
            preferences,
            stack,
            true,
            Some(title_id),
            Some((
                presentation_session,
                presentation_configuration,
                presentation_relay,
            )),
        )
    }

    /// Opens the telemetry store, requires a consent decision, and starts the
    /// upload worker and local session telemetry for this launch.
    fn start_session_telemetry(
        &mut self,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        stack: &GraphicsStack,
    ) -> Result<()> {
        let telemetry_store = crate::telemetry_store::TelemetryStore::open(disks.data_root())?;
        // Typed ConsentRequired lets the native first-start surface ask an
        // unselected Yes/No question before any disk preparation or VM boot.
        telemetry_store.require_decision()?;
        // Keep retries alive while the desktop is stopped. Changing data roots
        // cancels the old worker, retaining it until child cleanup completes.
        if self
            .telemetry_upload
            .as_ref()
            .is_some_and(|worker| !worker.is_for_store(&telemetry_store))
            && !self.poll_telemetry_shutdown()
        {
            bail!("Limen is still finishing up. Try again in a moment.");
        }
        if self.telemetry_upload.is_none() {
            self.telemetry_upload = match crate::telemetry_upload::UploadWorker::start(
                telemetry_store.clone(),
                crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT,
            ) {
                Ok(worker) => worker,
                Err(error) => {
                    eprintln!("Automatic telemetry scheduler unavailable: {error:#}");
                    None
                }
            };
        }
        let route = crate::telemetry::RouteSummary {
            requested: std::collections::BTreeMap::from([("stack".into(), stack.id.clone())]),
            ..Default::default()
        };
        self.session_telemetry = match crate::telemetry_runtime::SessionTelemetry::new(
            telemetry_store,
            &crate::vm_service::guest_control_dir(&disks.default_disk_path()),
            runtime.version(),
            route,
        ) {
            Ok(mut telemetry) => {
                if let Ok(build) = runtime.guest_seed_sha256() {
                    telemetry.set_runtime_build(&build);
                }
                telemetry.set_upload_wakeup(
                    self.telemetry_upload
                        .as_ref()
                        .map(crate::telemetry_upload::UploadWorker::wakeup),
                );
                Some(telemetry)
            }
            Err(error) => {
                eprintln!("Local session telemetry unavailable: {error:#}");
                None
            }
        };
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // Keeps host/runtime/disk ownership explicit at the launch boundary.
    fn prepare_and_start_with(
        &mut self,
        resources: &BundleResources,
        runtime: &RuntimeResources,
        disks: &DiskStore,
        preferences: &AppPreferences,
        stack: &GraphicsStack,
        launch_steam: bool,
        title_id: Option<&str>,
        presentation: Option<(&str, &str, &PresentationRelay)>,
    ) -> Result<PreparedDirectBoot> {
        self.ensure_stopped()?;
        self.start_session_telemetry(runtime, disks, stack)?;
        self.set_session_logs_root(disks.session_logs_root())?;
        self.start_session_log();
        self.session_catalogue = Some(limen_core::GraphicsCatalogue::from_toml(
            &std::fs::read_to_string(resources.graphics_catalogue())?,
        )?);
        self.session_selection = format!(
            "Desktop: {:?}\nSelected stack: {}",
            preferences.graphics.desktop, stack.id
        );
        for (api, id) in &preferences.graphics.api_stacks {
            let _ = write!(self.session_selection, "\n{api:?}: {id}");
        }
        self.persist_session_summary(&format!("{}\nPreparing session", self.session_selection));
        self.validate_default_disk_for_start(disks)?;
        self.lifecycle.apply(VmLifecycleEvent::StartRequested)?;
        // A Settings problem is reported as one before the disk is leased, so
        // the app offers Settings rather than disk recovery.
        if let Err(error) = crate::vm_service::validate_start_settings(preferences, stack) {
            return Err(self.fail(FailureStage::Settings, &error));
        }
        let disk_path = disks.default_disk_path();
        let disk_session = match DiskSession::acquire(&disk_path, DiskAccess::Writable) {
            Ok(session) => session,
            Err(error) => {
                // The read-only preflight and the actual lease acquisition are
                // intentionally separate. Re-inspect on failure so a
                // quarantine created in that race remains a typed recovery
                // refusal rather than degrading into a generic string error.
                if let VmDiskState::Quarantined { path } = self.default_disk_state(disks) {
                    return Err(self.fail_recovery_required(path));
                }
                return Err(self.fail(FailureStage::Disk, &error));
            }
        };
        let mut prepared = match if let Some(title_id) = title_id {
            crate::vm_service::prepare_title_direct_boot(
                resources,
                runtime,
                disks,
                preferences,
                stack,
                title_id,
            )
        } else if launch_steam {
            prepare_steam_direct_boot(resources, runtime, disks, preferences, stack)
        } else {
            prepare_default_direct_boot(resources, runtime, disks, preferences, stack)
        } {
            Ok(prepared) => prepared,
            Err(error) => return Err(self.fail(FailureStage::Disk, &error)),
        };
        // The VMM watches this file for Settings changes while it runs; start
        // it from the same list the boot request carries.
        if let Some(file) = &prepared.request.shared_folders_file
            && let Err(error) =
                limen_core::SharedFolder::write_live_list(file, &prepared.request.shared_folders)
        {
            let error =
                anyhow::Error::from(error).context("could not write the shared-folder list");
            return Err(self.fail(FailureStage::Disk, &error));
        }
        // Settings > Disk size takes effect here, under the writable lease
        // and before the VM opens the disk; Linux grows its filesystem at boot.
        match crate::disk_store::grow_disk(&disk_path, preferences.vm.disk_gib) {
            Ok(crate::disk_store::DiskGrowth::Grown { from, to }) => {
                self.record_disk_growth(from, to);
            }
            Ok(crate::disk_store::DiskGrowth::Unchanged { .. }) => {}
            // Not enough room on the Mac is fixed in Settings, not by recovery.
            Err(error) => return Err(self.fail(FailureStage::Settings, &error)),
        }
        if let Some((session, configuration, _)) = presentation {
            if session.is_empty() || configuration.is_empty() {
                let error = anyhow::anyhow!("embedded presentation launch metadata is empty");
                return Err(self.fail(FailureStage::Vm, &error));
            }
            prepared
                .launch
                .environment
                .insert("LIMEN_PRESENTATION_SESSION".into(), session.into());
            prepared.launch.environment.insert(
                "LIMEN_PRESENTATION_CONFIGURATION".into(),
                configuration.into(),
            );
        }
        self.lifecycle.apply(VmLifecycleEvent::DiskPrepared)?;
        self.start_plan_with_disk_session(
            &prepared.launch,
            disk_session,
            presentation.map(|(_, _, relay)| relay),
        )?;
        Ok(prepared)
    }

    /// Start a prevalidated VMM child after a controller has prepared its disk.
    ///
    /// This public seam keeps subprocess behaviour testable without creating a
    /// VM. It is valid only in the `Booting` lifecycle state.
    ///
    /// # Errors
    ///
    /// Returns an error when the lifecycle does not already own a prepared
    /// disk, the command cannot start, or another child is still live.
    pub fn start_plan(&mut self, plan: &VmLaunchPlan) -> Result<()> {
        anyhow::ensure!(
            !self.owns_process(),
            "Limen already owns a running VMM child"
        );
        self.session_selection.clear();
        self.start_session_log();
        self.start_plan_inner(plan, None, None)
    }

    fn start_plan_with_disk_session(
        &mut self,
        plan: &VmLaunchPlan,
        disk_session: DiskSession,
        presentation_relay: Option<&PresentationRelay>,
    ) -> Result<()> {
        self.start_plan_inner(plan, Some(disk_session), presentation_relay)
    }

    #[allow(clippy::too_many_lines)] // Keep spawn and rollback ownership in one transaction.
    fn start_plan_inner(
        &mut self,
        plan: &VmLaunchPlan,
        mut disk_session: Option<DiskSession>,
        presentation_relay: Option<&PresentationRelay>,
    ) -> Result<()> {
        if self.process.is_some() {
            bail!("Limen already owns a running VMM child");
        }
        if !matches!(self.lifecycle.state(), VmLifecycleState::Booting) {
            bail!("a VMM child may start only after disk preparation");
        }
        let mut command = plan.command();
        if let Some(telemetry) = &mut self.session_telemetry {
            telemetry.configure_compiler(plan);
        }
        if self.session_logs_root.is_some() {
            // Only backend selectors and known driver paths; never dump argv,
            // environment, shared folders, guest-control credentials or title data.
            self.session_selection.push('\n');
            self.session_selection.push_str(
                &plan
                    .arguments
                    .iter()
                    .filter_map(|s| s.to_str())
                    .flat_map(str::split_whitespace)
                    .filter(|s| {
                        s.starts_with("limen.desktop")
                            || s.starts_with("limen.api_profile_")
                            || s.starts_with("limen.vulkan_lane=")
                            || s.starts_with("limen.graphics_profile=")
                            || s.starts_with("limen.virgl_host_gl=")
                            || s.starts_with("limen.graphics_memory_mib=")
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            for key in [
                "VIRGL_VULKAN_LIBRARY",
                "RENDER_SERVER_EXEC_PATH",
                "LIMEN_KK_SHADER_COMPILER",
                "LIMEN_KK_MSC_WORKERS",
                "LIMEN_KK_MSC_LEAN",
                "LIMEN_KK_MAXIMIZE_COMPILATION",
            ] {
                if let Some(value) = plan.environment.get(std::ffi::OsStr::new(key)) {
                    let _ = write!(
                        self.session_selection,
                        "\n{key}={}",
                        value.to_string_lossy()
                    );
                }
            }
            self.persist_session_summary(&format!("{}\nStarting VMM", self.session_selection));
        }
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .env("LIMEN_VMM_OWNER_PID", std::process::id().to_string())
            .env("LIMEN_HOST_WINDOW_CONTROL", "1");
        let window_commands = crate::vm_process::WindowCommandPipe::configure(&mut command)
            .map_err(|error| self.fail(FailureStage::Vm, &error))?;
        if let Some(session) = disk_session.as_mut()
            && let Err(error) = session.activate_mutable()
        {
            return Err(self.fail(FailureStage::Disk, &error));
        }
        let inheritance = match disk_session
            .as_ref()
            .map(DiskSession::prepare_child_inheritance)
            .transpose()
        {
            Ok(inheritance) => inheritance,
            Err(error) => {
                if let Some(session) = disk_session.take()
                    && let Err(clean_error) = session.finish_clean()
                {
                    let combined = anyhow::anyhow!(
                        "could not prepare disk-lease inheritance: {error:#}; also could not clear the unstarted mutable session: {clean_error:#}"
                    );
                    return Err(self.fail(FailureStage::Disk, &combined));
                }
                return Err(self.fail(FailureStage::Disk, &error));
            }
        };
        if let Some(inheritance) = inheritance {
            inheritance.configure_command(&mut command);
        }
        let presentation_inheritance = match presentation_relay
            .map(|relay| relay.prepare_child(&mut command))
            .transpose()
        {
            Ok(inheritance) => inheritance,
            Err(error) => {
                if let Some(session) = disk_session.take()
                    && let Err(clean_error) = session.finish_clean()
                {
                    let combined = anyhow::anyhow!(
                        "could not prepare presentation child inheritance: {error}; also could not clear the unstarted mutable session: {clean_error:#}"
                    );
                    return Err(self.fail(FailureStage::Disk, &combined));
                }
                let error =
                    anyhow::anyhow!("could not prepare presentation child inheritance: {error}");
                return Err(self.fail(FailureStage::Vm, &error));
            }
        };
        let spawned = command
            .spawn()
            .with_context(|| format!("could not start VMM {}", plan.executable.display()));
        let restore = presentation_inheritance
            .map(limen_xpc::PresentationSpawnGuard::restore)
            .transpose();
        drop(command);
        if let Err(restore_error) = restore {
            match spawned {
                Ok(child) => {
                    let mut process = VmmProcess::new(child, disk_session);
                    process.set_window_commands(window_commands);
                    self.adopt_started_process(process);
                    let error = anyhow::anyhow!(
                        "could not restore the parent's presentation inheritance after VMM spawn: {restore_error}"
                    );
                    return Err(self.fail_started_process(&error));
                }
                Err(spawn_error) => {
                    if let Some(session) = disk_session.take()
                        && let Err(clean_error) = session.finish_clean()
                    {
                        let combined = anyhow::anyhow!(
                            "{spawn_error:#}; presentation inheritance restore also failed ({restore_error}); clearing the unstarted mutable session failed too ({clean_error:#})"
                        );
                        return Err(self.fail(FailureStage::Disk, &combined));
                    }
                    let error = anyhow::anyhow!(
                        "{spawn_error:#}; presentation inheritance restore also failed: {restore_error}"
                    );
                    return Err(self.fail(FailureStage::Vm, &error));
                }
            }
        }
        let child = match spawned {
            Ok(child) => child,
            Err(error) => {
                if let Some(session) = disk_session.take()
                    && let Err(clean_error) = session.finish_clean()
                {
                    let combined = anyhow::anyhow!(
                        "{error:#}; the VMM never started, but clearing its mutable disk session also failed: {clean_error:#}"
                    );
                    return Err(self.fail(FailureStage::Disk, &combined));
                }
                return Err(self.fail(FailureStage::Vm, &error));
            }
        };
        let mut process = VmmProcess::new(child, disk_session);
        process.set_window_commands(window_commands);
        self.initialize_started_process(process, plan)
    }

    fn adopt_started_process(&mut self, process: VmmProcess) {
        self.process = Some(process);
        self.quit_requested_at = None;
        self.clean_guest_poweroff = false;
        self.program_renderer_failure = None;
        self.desktop_restarting = false;
        self.shader_activity = crate::shader_activity::ShaderActivity::default();
        self.last_shader_notice = None;
        self.disk_space = None;
        self.developer_access_error = None;
        self.windows = None;
        self.window_report_at = None;
        self.window_close = None;
        self.window_notice = None;
        self.window_service_error = None;
        self.capabilities = None;
        self.steam_library = None;
        self.last_steam_launch = None;
        self.last_app_launch = None;
        self.library_revision = self.library_revision.wrapping_add(1);
        self.display_report = None;
    }

    fn initialize_started_process(
        &mut self,
        process: VmmProcess,
        plan: &VmLaunchPlan,
    ) -> Result<()> {
        self.adopt_started_process(process);
        let process = self
            .process
            .as_mut()
            .expect("just adopted the spawned child");
        let error = process
            .start_output_capture(self.session_log.clone())
            .context("could not capture VMM output")
            .and_then(|()| {
                process
                    .publish_developer_access(|pid| {
                        crate::developer_access::publish_running(plan, pid)
                    })
                    .context("could not publish VMM developer access")
            })
            .err();
        if let Some(error) = error {
            return Err(self.fail_started_process(&error));
        }
        Ok(())
    }

    fn fail_started_process(&mut self, original: &anyhow::Error) -> anyhow::Error {
        // Startup already owns a child and possibly a mutable disk. Use the
        // ordinary nonblocking shutdown/poll path: retain both until reaped,
        // keep the original failure, and never assume the disk is clean.
        let error = match self.request_graceful_stop() {
            Ok(()) => anyhow::anyhow!(
                "{original:#}; requested shutdown of the started VMM; waiting for its exit"
            ),
            Err(stop_error) => anyhow::anyhow!(
                "{original:#}; also could not request VMM shutdown: {stop_error:#}; the child remains owned; use Force Stop if it does not exit"
            ),
        };
        self.fail(FailureStage::Vm, &error)
    }

    /// Observe whether the VMM is still alive without blocking the app thread.
    ///
    /// A zero exit is a clean VMM stop; a nonzero exit is a visible VMM
    /// failure. Neither is treated as proof that the guest desktop became
    /// ready.
    ///
    /// # Errors
    ///
    /// Returns an error if process observation itself fails.
    pub fn poll(&mut self) -> Result<VmProcessObservation> {
        self.poll_session_telemetry();
        self.drain_logs()?;
        if let Some((id, started)) = &self.window_close {
            if self
                .guest_windows()
                .is_some_and(|r| !r.windows.iter().any(|w| w.id == *id))
            {
                self.window_close = None;
                self.window_notice = Some("Window closed.".into());
            } else if started.elapsed() >= Duration::from_secs(5) {
                self.window_notice = Some(if self.window_terminate_available().is_some() {
                    "The app hasn’t closed. Choose Close Window again to force it to quit. Unsaved progress may be lost."
                } else {
                    "The app hasn’t closed, and Limen can’t safely force it to quit. Use the Windows menu to switch away."
                }.into());
            }
        }
        self.update_shader_notice_at(Instant::now());
        self.update_stop_timeout_at(Instant::now());
        let Some(process) = self.process.as_mut() else {
            bail!("Limen has no VMM child to observe");
        };
        let status = process
            .try_wait()
            .context("could not observe VMM process")?;
        let Some(status) = status else {
            if self.quit_deadline_reached(Instant::now()) {
                return self
                    .force_stop_with_status()
                    .map(VmProcessObservation::Exited);
            }
            return Ok(VmProcessObservation::Running);
        };
        let final_lines = self
            .process
            .as_mut()
            .context("observed VMM process ownership disappeared before final output drain")?
            .drain_output_after_exit();
        self.apply_output_batch(final_lines)?;
        self.finish_session_telemetry(status.success() || self.clean_guest_poweroff);
        let had_recorded_failure =
            matches!(self.lifecycle.state(), VmLifecycleState::Failed { .. });
        let process = self
            .process
            .take()
            .context("observed VMM process ownership disappeared before cleanup")?;
        if self.clean_guest_poweroff || (status.success() && !had_recorded_failure) {
            if let Err(error) = process.finish_clean() {
                return Err(self.fail(FailureStage::Disk, &error));
            }
        } else if process.vmm_never_opened_disk() {
            // Failed before opening the disk (for example a missing system
            // library on an older macOS): nothing wrote to it, so don't ask
            // the person to repair it.
            eprintln!("Limen VMM exited before opening its disk; the disk is unchanged");
            if let Err(error) = process.finish_clean() {
                return Err(self.fail(FailureStage::Disk, &error));
            }
        } else {
            process.finish_uncertain();
        }
        if status.success() && !had_recorded_failure {
            self.transition_to_stopped()?;
        } else if !status.success() && !had_recorded_failure {
            let diagnostic = self.failure_diagnostic_tail();
            let message = diagnostic.map_or_else(
                || format!("VMM exited unsuccessfully: {status}"),
                |diagnostic| format!("VMM exited unsuccessfully: {status}; {diagnostic}"),
            );
            self.lifecycle.apply(VmLifecycleEvent::Failed {
                stage: FailureStage::Vm,
                message,
            })?;
        }
        // Process ownership changed even when no final guest line arrived.
        self.persist_session_summary(&format!(
            "{}\nVMM {status}\n{}",
            self.session_selection,
            match self.lifecycle.state() {
                VmLifecycleState::Failed { stage, message } =>
                    format!("{stage:?} failed: {message}"),
                _ => "Guest shutdown completed.".into(),
            }
        ));
        // Home must repaint its stopped/failure state after the VMM disappears.
        self.bump_revision();
        Ok(VmProcessObservation::Exited(status))
    }

    /// Record a guest readiness observation from the future control/log bridge.
    ///
    /// This does not guess readiness merely because the VMM process exists.
    ///
    /// # Errors
    ///
    /// Returns an error unless the VMM is currently booting.
    pub fn report_desktop_ready(&mut self) -> Result<()> {
        self.lifecycle.apply(VmLifecycleEvent::DesktopReady)?;
        Ok(())
    }

    /// Ask the long-running VMM to request a normal guest-agent shutdown.
    ///
    /// `SIGTERM` is not treated as process termination by an app-owned VMM:
    /// its signal handler queues the authenticated guest-control shutdown and
    /// waits for the guest's regular power-off. `force_stop` remains the
    /// recovery path when that conversation cannot complete.
    ///
    /// # Errors
    ///
    /// Returns an error if no VMM is running or the signal cannot be delivered.
    pub fn request_graceful_stop(&mut self) -> Result<()> {
        let Some(process) = self.process.as_ref() else {
            bail!("Limen isn’t running.");
        };
        if matches!(self.lifecycle.state(), VmLifecycleState::Stopping) {
            return Ok(());
        }
        if !matches!(
            self.lifecycle.state(),
            VmLifecycleState::Booting
                | VmLifecycleState::DesktopReady
                | VmLifecycleState::GameRunning { .. }
        ) {
            bail!("Limen can shut down only while it’s starting or running.");
        }
        self.lifecycle.apply(VmLifecycleEvent::StopRequested)?;
        self.stop_requested_at = Some(Instant::now());
        if let Some(telemetry) = &mut self.session_telemetry {
            telemetry.mark_host_stopping();
        }
        self.force_stop_offered = false;
        let process_id = match process.request_graceful_stop() {
            Ok(process_id) => process_id,
            Err(error) => return Err(self.fail(FailureStage::Vm, &error)),
        };
        eprintln!("Limen requested graceful guest shutdown for VMM process {process_id}");
        self.bump_revision();
        Ok(())
    }

    /// Quit owns a bounded shutdown even if a previous Stop or failure is pending.
    /// Repeated Quit requests cannot postpone the deadline. Ordinary Stop still
    /// lets the player choose whether to force-stop after its warning.
    pub fn request_quit(&mut self) {
        self.quit_requested_at.get_or_insert_with(Instant::now);
        if self.process.is_some()
            && let Err(error) = self.request_graceful_stop()
        {
            // Failed lifecycle states can still own a live child. Try the
            // signal directly and retain the deadline even if delivery fails.
            eprintln!("quit graceful shutdown: {error:#}");
            if let Some(process) = &self.process {
                let _ = process.request_graceful_stop();
            }
        }
    }

    fn quit_deadline_reached(&self, now: Instant) -> bool {
        self.quit_requested_at
            .is_some_and(|start| now.saturating_duration_since(start) >= QUIT_STOP_TIMEOUT)
    }

    /// Force-stop a VMM that cannot be shut down through the guest control path.
    ///
    /// Used by explicit Force Stop and by Quit after its graceful deadline.
    ///
    /// # Errors
    ///
    /// Returns an error if no child exists or it cannot be terminated/reaped.
    pub fn force_stop(&mut self) -> Result<()> {
        self.force_stop_with_status().map(|_| ())
    }

    fn force_stop_with_status(&mut self) -> Result<ExitStatus> {
        if self.process.is_none() {
            bail!("Limen isn’t running.");
        }
        if let Some(telemetry) = &mut self.session_telemetry {
            telemetry.mark_force_stopping();
        }
        if !matches!(
            self.lifecycle.state(),
            VmLifecycleState::Stopping | VmLifecycleState::Failed { .. }
        ) {
            self.lifecycle.apply(VmLifecycleEvent::StopRequested)?;
        }
        let result = self
            .process
            .as_mut()
            .context("force-stop process ownership disappeared after validation")?
            .force_terminate();
        let status = match result {
            Ok(status) => status,
            Err(error) => {
                return Err(self.fail(FailureStage::Vm, &error));
            }
        };
        let final_lines = self
            .process
            .as_mut()
            .context("force-stopped VMM process ownership disappeared before final output drain")?
            .drain_output_after_exit();
        self.apply_output_batch(final_lines)?;
        let process = self
            .process
            .take()
            .context("force-stopped VMM process ownership disappeared before cleanup")?;
        process.finish_uncertain();
        self.finish_session_telemetry(false);
        self.transition_to_stopped()?;
        self.persist_session_summary(&format!(
            "{}\nVMM {status}\nForce-stopped; disk quarantined.",
            self.session_selection
        ));
        eprintln!("Limen force-stopped VMM process: {status}");
        Ok(status)
    }

    fn ensure_stopped(&mut self) -> Result<()> {
        if self.process.is_some() {
            bail!("Limen is still running. Wait for it to stop, then try again.");
        }
        if matches!(self.lifecycle.state(), VmLifecycleState::Failed { .. }) {
            self.lifecycle.apply(VmLifecycleEvent::Recover)?;
        }
        if !matches!(self.lifecycle.state(), VmLifecycleState::Stopped) {
            bail!("Limen is already running.");
        }
        Ok(())
    }

    /// Validate the current default-disk state for a normal VM start.
    ///
    /// A quarantine refusal preserves a typed [`DiskRecoveryRequired`] inside
    /// the returned anyhow error so callers can distinguish recovery from an
    /// ordinary disk failure without parsing text.
    ///
    /// # Errors
    ///
    /// Returns an error for quarantine, live ownership, unsafe identity, or
    /// inspection failure.
    pub fn validate_default_disk_for_start(&mut self, disks: &DiskStore) -> Result<()> {
        match self.default_disk_state(disks) {
            VmDiskState::Available { .. } | VmDiskState::MissingCanCreate { .. } => Ok(()),
            VmDiskState::Quarantined { path } => Err(self.fail_recovery_required(path)),
            VmDiskState::InUse { path } => {
                let error = anyhow::anyhow!(
                    "VM disk is currently owned by another live process: {}",
                    path.display()
                );
                Err(self.fail(FailureStage::Disk, &error))
            }
            VmDiskState::InvalidIdentity { message, .. }
            | VmDiskState::InspectionError { message, .. } => {
                let error = anyhow::anyhow!(message);
                Err(self.fail(FailureStage::Disk, &error))
            }
        }
    }

    fn transition_to_stopped(&mut self) -> Result<()> {
        self.quit_requested_at = None;
        self.stop_requested_at = None;
        self.force_stop_offered = false;
        let before = self.lifecycle.state().clone();
        match self.lifecycle.state() {
            VmLifecycleState::Stopping => {
                self.lifecycle.apply(VmLifecycleEvent::Stopped)?;
            }
            VmLifecycleState::Failed { .. } => {
                // Preserve Failed while a process remains live. Once it has
                // actually been reaped, recovery can truthfully return to
                // Stopped without inventing a second stop transition.
                self.lifecycle.apply(VmLifecycleEvent::Recover)?;
            }
            VmLifecycleState::Stopped => {}
            _ => {
                self.lifecycle.apply(VmLifecycleEvent::StopRequested)?;
                self.lifecycle.apply(VmLifecycleEvent::Stopped)?;
            }
        }
        if self.lifecycle.state() != &before {
            self.bump_revision();
        }
        Ok(())
    }

    /// Active local summaries for the native per-game history surface. Missing
    /// counters remain None until an actual source supplies them.
    #[must_use]
    pub fn active_session_records(&self) -> Vec<&crate::telemetry::SessionRecord> {
        self.session_telemetry
            .as_ref()
            .map_or_else(Vec::new, |telemetry| telemetry.active_records())
    }

    /// Nonblocking native-termination gate, called after VM/session finalization.
    /// Return true only after the uploader has cancelled and reaped its child.
    #[must_use]
    pub fn poll_telemetry_shutdown(&mut self) -> bool {
        if let Some(worker) = self.telemetry_upload.as_mut() {
            worker.request_shutdown();
            if !worker.shutdown_complete() {
                return false;
            }
        }
        self.telemetry_upload = None;
        true
    }

    #[cfg(test)]
    pub(crate) fn set_telemetry_upload_for_test(
        &mut self,
        worker: crate::telemetry_upload::UploadWorker,
    ) {
        self.telemetry_upload = Some(worker);
    }

    fn poll_session_telemetry(&mut self) {
        if let Some(telemetry) = &mut self.session_telemetry {
            telemetry
                .observe_display_conditions(self.display_report.as_ref(), self.windows.as_ref());
            if let Err(error) = telemetry.poll() {
                let message = format!("{error:#}");
                if telemetry.last_error.as_ref() != Some(&message) {
                    eprintln!("Local session telemetry: {message}");
                    telemetry.last_error = Some(message);
                }
            } else {
                telemetry.last_error = None;
            }
        }
    }
    pub fn observe_displayed(&mut self, count: u64) {
        if let Some(telemetry) = &mut self.session_telemetry {
            telemetry.observe_displayed(count, self.windows.as_ref());
        }
    }

    fn finish_session_telemetry(&mut self, clean: bool) {
        if let Some(mut telemetry) = self.session_telemetry.take()
            && let Err(error) = telemetry.finish_vm(clean)
        {
            eprintln!("Could not finish local session records: {error:#}");
        }
    }

    fn drain_logs(&mut self) -> Result<()> {
        let lines = self
            .process
            .as_ref()
            .map(VmmProcess::drain_output)
            .unwrap_or_default();
        self.apply_output_batch(lines)
    }

    fn apply_output_batch(&mut self, batch: crate::vm_output::VmOutputBatch) -> Result<()> {
        self.apply_log_lines(batch.lines)?;
        if let Some(activity) = batch.activity {
            if let Some(telemetry) = &mut self.session_telemetry {
                telemetry.observe_compiles(&activity.compiles);
            }
            self.shader_activity.apply_ingress_snapshot(activity);
        }
        Ok(())
    }

    fn observe_host_context_event(&mut self, line: &VmLogLine) -> bool {
        if line.stream != VmLogStream::StandardError {
            return false;
        }
        if line.line == limen_core::CLEAN_GUEST_POWEROFF_MARKER {
            self.clean_guest_poweroff = true;
        }
        if let Some(report) = limen_core::DiskSpaceReport::from_log_line(&line.line) {
            self.disk_space = Some(report);
            return true;
        }
        if let Some(failure) = limen_core::GraphicsContextFailure::from_log_line(&line.line) {
            self.shader_activity.lost(failure.context);
            self.program_renderer_failure = Some(failure);
            return true;
        }
        if let Some(event) = limen_core::PipelineEvent::from_log_line(&line.line) {
            self.shader_activity.pipeline(event, Instant::now());
            return true;
        }
        if let Some(event) = limen_core::RendererActivity::from_log_line(&line.line) {
            if event.kind == limen_core::RendererActivityKind::Created
                && self
                    .program_renderer_failure
                    .as_ref()
                    .is_some_and(|failure| failure.context == event.context)
            {
                self.program_renderer_failure = None;
            }
            self.shader_activity.renderer(event, Instant::now());
            return true;
        }
        false
    }

    fn observe_window_report(&mut self, line: &VmLogLine) -> bool {
        if line.stream != VmLogStream::StandardError {
            return false;
        }
        let Some(mut report) = line
            .line
            .strip_prefix("LIMEN_WINDOW_REPORT:")
            .and_then(|source| serde_json::from_str::<limen_protocol::WindowReport>(source).ok())
        else {
            return false;
        };
        if report.apps.is_none() {
            report.apps = self
                .windows
                .as_ref()
                .and_then(|previous| previous.apps.clone());
        }
        if report.unresolved_apps.is_none() {
            report.unresolved_apps = self
                .windows
                .as_ref()
                .and_then(|previous| previous.unresolved_apps.clone());
        }
        if report.apps.as_ref().is_some_and(|apps| {
            apps.len() > 1024 || !apps.iter().all(limen_protocol::valid_library_app)
        }) || report.unresolved_apps.as_ref().is_some_and(|apps| {
            apps.len() > 1024 || !apps.iter().all(limen_protocol::valid_unresolved_app)
        }) || report.apps.as_ref().map_or(0, Vec::len)
            + report.unresolved_apps.as_ref().map_or(0, Vec::len)
            > 1024
        {
            report.apps = Some(Vec::new());
            report.unresolved_apps = Some(Vec::new());
            report.app_launch_supported = false;
            report.app_add_supported = false;
            report.app_link_supported = false;
            report.message =
                "Couldn’t read the app list. If this keeps happening, restart Limen.".into();
            report.error = true;
        }
        let has_app_inventory = report.apps.is_some()
            || report.unresolved_apps.is_some()
            || report.app_launch_supported
            || report.app_add_supported
            || report.app_link_supported;
        if self.windows.as_ref().map_or(has_app_inventory, |previous| {
            previous.apps != report.apps
                || previous.unresolved_apps != report.unresolved_apps
                || previous.app_launch_supported != report.app_launch_supported
                || previous.app_add_supported != report.app_add_supported
                || previous.app_link_supported != report.app_link_supported
        }) {
            self.library_revision = self.library_revision.wrapping_add(1);
        }
        self.window_service_error = report.error.then(|| report.message.clone());
        if let Some(result) = &report.steam_launch_result
            && result.error
        {
            self.window_notice = Some(result.message.clone());
        }
        if let Some(result) = &report.app_result
            && result.error
        {
            self.window_notice = Some(result.message.clone());
        }
        if let Some(library) = &report.steam_library {
            if self.steam_library.as_ref() != Some(library.as_ref()) {
                self.library_revision = self.library_revision.wrapping_add(1);
            }
            self.steam_library = Some(library.as_ref().clone());
        }
        self.windows = Some(report);
        self.window_report_at = Some(Instant::now());
        true
    }

    fn observe_desktop_recovery(&mut self, line: &str) -> bool {
        let line = line.trim_start_matches("\u{1b}[0m");
        if line.starts_with("LIMEN_DESKTOP_RESTARTING:") {
            self.desktop_restarting = true;
        } else if line == "LIMEN_DESKTOP_RECOVERED" || crate::vm_output::is_desktop_ready_line(line)
        {
            self.desktop_restarting = false;
        } else {
            return false;
        }
        true
    }

    fn apply_log_lines(&mut self, lines: Vec<VmLogLine>) -> Result<()> {
        for line in lines {
            if let Some(telemetry) = &mut self.session_telemetry {
                telemetry.observe_log(&line.line);
            }
            let mut visible_change = self.observe_host_context_event(&line);
            visible_change |= self.observe_desktop_recovery(&line.line);
            if line.line.starts_with("LIMEN_SSH_FAILED:")
                || line.line.starts_with("LIMEN_CONSOLE_FAILED:")
            {
                self.developer_access_error =
                    Some(format!("Developer shell unavailable: {}", line.line));
                visible_change = true;
            }
            if let Some(failure) = limen_core::GuestSessionFailure::from_log_line(&line.line)
                && line.stream == VmLogStream::StandardError
                && !matches!(self.lifecycle.state(), VmLifecycleState::Failed { .. })
            {
                self.lifecycle.apply(VmLifecycleEvent::Failed {
                    stage: FailureStage::Guest,
                    message: failure.message,
                })?;
                visible_change = true;
            }
            if let Some(failure) = limen_core::GraphicsSessionFailure::from_log_line(&line.line)
                && line.stream == VmLogStream::StandardError
                && !matches!(
                    self.lifecycle.state(),
                    VmLifecycleState::Failed {
                        stage: FailureStage::Renderer | FailureStage::Display,
                        ..
                    }
                )
            {
                self.lifecycle.apply(VmLifecycleEvent::Failed {
                    stage: failure.stage,
                    message: failure.message,
                })?;
                visible_change = true;
            }
            // The serial console can leave its SGR reset immediately before
            // the marker. Keep the retained log raw and still require the
            // complete marker, rather than inferring readiness from windows.
            if crate::vm_output::is_desktop_ready_line(&line.line)
                && matches!(self.lifecycle.state(), VmLifecycleState::Booting)
            {
                self.lifecycle.apply(VmLifecycleEvent::DesktopReady)?;
                if let Some(telemetry) = &mut self.session_telemetry {
                    telemetry.desktop_ready();
                }
                visible_change = true;
            }
            if line.line.starts_with("LIMEN_LINUX_SHELL_FAILED:")
                && !matches!(self.lifecycle.state(), VmLifecycleState::Failed { .. })
            {
                self.lifecycle.apply(VmLifecycleEvent::Failed {
                    stage: FailureStage::Guest,
                    message: line.line.clone(),
                })?;
                visible_change = true;
            }
            visible_change |= self.observe_window_report(&line);
            if let Some(source) = line.line.strip_prefix("LIMEN_DISPLAY_REPORT:")
                && let Ok(report) =
                    serde_json::from_str::<Option<limen_core::GuestDisplayReport>>(source)
            {
                self.observe_display_progress(report);
            }
            if let Some(report) = line
                .line
                .strip_prefix("LIMEN_STEAM_LIBRARY_REPORT:")
                .and_then(|source| serde_json::from_str::<SteamLibraryReport>(source).ok())
            {
                if self.steam_library.as_ref() != Some(&report) {
                    self.library_revision = self.library_revision.wrapping_add(1);
                }
                self.steam_library = Some(report);
                visible_change = true;
            }
            if let Some(capabilities) = line
                .line
                .strip_prefix("LIMEN_CAPABILITIES_REPORT:")
                .and_then(|source| serde_json::from_str::<RuntimeCapabilities>(source).ok())
            {
                // A full Mac may reject diagnostics too. Keep consuming this
                // batch so a later pause/resume report reaches Home.
                self.persist_session_capabilities(&capabilities)
                    .unwrap_or_else(|error| {
                        eprintln!("Could not save session capabilities: {error:#}");
                    });
                if self.capabilities.as_ref() != Some(&capabilities) {
                    self.library_revision = self.library_revision.wrapping_add(1);
                }
                self.capabilities = Some(capabilities);
                visible_change = true;
            }
            if visible_change {
                self.bump_revision();
            }
            self.logs.push_back(line);
            if self.logs.len() > MAX_RETAINED_LOG_LINES {
                self.logs.pop_front();
            }
        }
        Ok(())
    }

    fn persist_session_capabilities(&self, capabilities: &RuntimeCapabilities) -> Result<()> {
        let Some(log) = &self.session_log else {
            return Ok(());
        };
        log.capabilities(capabilities)?;
        if let Some(catalogue) = &self.session_catalogue {
            for stack in &catalogue.stacks {
                let reasons = catalogue.stack_capability_rejections(stack, capabilities);
                if !reasons.is_empty() {
                    log.line(
                        "graphics",
                        &format!(
                            "LIMEN_GRAPHICS_ROUTE_REJECTED:{}:{}",
                            stack.id,
                            reasons.join("; ")
                        ),
                    )?;
                }
            }
        }
        Ok(())
    }

    fn observe_display_progress(&mut self, report: Option<limen_core::GuestDisplayReport>) {
        let report = report.filter(limen_core::GuestDisplayReport::is_valid);
        let fresh_identity = report.as_ref().is_some_and(|new| {
            self.display_report.as_ref().is_none_or(|old| {
                new.compositor_pid != old.compositor_pid || new.sample_ms > old.sample_ms
            })
        });
        if (report.is_none() || fresh_identity)
            && let Some(telemetry) = &mut self.session_telemetry
        {
            // Only fresh foreground identity; commits are not game presents.
            telemetry.observe_foreground(report.as_ref().map(|r| r.app_name.as_str()));
        }
        if let Some(new) = &report
            && self.display_report.as_ref().is_some_and(|old| {
                old.compositor_pid == new.compositor_pid
                    && old.focus_generation == new.focus_generation
                    && old.app_name == new.app_name
                    && new.sample_ms > old.sample_ms
                    && new.buffer_commits > old.buffer_commits
            })
        {
            self.shader_activity
                .app_frame(&new.app_name, Instant::now());
        }
        self.display_report = report;
    }

    fn failure_diagnostic_tail(&self) -> Option<String> {
        let mut lines = self
            .logs
            .iter()
            .rev()
            .filter(|line| {
                line.stream == VmLogStream::StandardError && !line.line.trim().is_empty()
            })
            .take(4)
            .map(|line| crate::session_log::redact(&line.line))
            .collect::<Vec<_>>();
        lines.reverse();
        if lines.is_empty() {
            return None;
        }
        let joined = lines.join(" | ");
        let mut chars = joined.chars();
        let abbreviated = chars.by_ref().take(2_000).collect::<String>();
        if chars.next().is_some() {
            Some(format!("{abbreviated}…"))
        } else {
            Some(abbreviated)
        }
    }

    fn fail(&mut self, stage: FailureStage, error: &anyhow::Error) -> anyhow::Error {
        let message = format!("{error:#}");
        if let Some(log) = &self.session_log {
            let _ = log.summary(&format!(
                "{}\n{stage:?} failed: {message}",
                self.session_selection
            ));
        }
        // A failure transition is accepted from every meaningful active state.
        // If the caller made an impossible request before StartRequested, keep
        // the original error rather than hiding it behind a lifecycle error.
        if self
            .lifecycle
            .apply(VmLifecycleEvent::Failed {
                stage,
                message: message.clone(),
            })
            .is_ok()
        {
            self.bump_revision();
        }
        anyhow::anyhow!(message)
    }

    fn fail_recovery_required(&mut self, path: PathBuf) -> anyhow::Error {
        let error = anyhow::Error::new(DiskRecoveryRequired::new(path));
        let message = format!("{error:#}");
        if let Some(log) = &self.session_log {
            let _ = log.summary(&format!(
                "{}\nDisk recovery required: {message}",
                self.session_selection
            ));
        }
        if self
            .lifecycle
            .apply(VmLifecycleEvent::Failed {
                stage: FailureStage::Disk,
                message,
            })
            .is_ok()
        {
            self.bump_revision();
        }
        error
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn telemetry_consent_precedes_disk_preparation_and_process_start() {
        use crate::{
            bundle_resources::BundleResources, disk_store::DiskStore,
            runtime_store::RuntimeResources,
        };
        use limen_core::AppPreferences;
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let contents = executable.parent().unwrap().parent().unwrap();
        for name in [
            "Resources/config/graphics-catalogue.toml",
            "Resources/config/runtime-requirement.json",
            "Resources/ext4-tools/bin/e2fsck",
            "MacOS/limen-vmm",
            "XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service",
            "MacOS/virgl_render_server",
            "Frameworks/libMoltenVK.dylib",
            "Frameworks/libvulkan_kosmickrisp.dylib",
            "Frameworks/libvulkan.1.dylib",
            "Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json",
            "Frameworks/libdxmt-native.dylib",
        ] {
            let path = contents.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"not-executable-test-fixture").unwrap();
        }
        let resources = BundleResources::from_executable(&executable).unwrap();
        let runtime =
            RuntimeResources::from_test_root(directory.path().join("missing-runtime"), "test");
        let disks = DiskStore::new(directory.path().join("data")).unwrap();
        let catalogue = limen_core::GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue.toml"
        ))
        .unwrap();
        let mut controller = super::VmController::new();
        let error = controller
            .prepare_and_start(
                &resources,
                &runtime,
                &disks,
                &AppPreferences::default(),
                catalogue.stacks.first().unwrap(),
            )
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<crate::telemetry::ConsentRequired>()
                .is_some()
        );
        assert!(!controller.owns_process());
        assert!(!disks.default_disk_path().exists());
        assert!(!disks.data_root().exists());
    }

    #[test]
    fn app_launch_requires_fresh_inventory_and_never_accepts_paths() {
        use limen_core::AppInstallationState;
        use limen_protocol::{AppSource, LibraryApp, WindowReport};
        let mut controller = super::VmController::new();
        let id = format!("exe-{}", "a".repeat(64));
        controller.windows = Some(WindowReport::default());
        controller.window_report_at = Some(Instant::now());
        assert!(
            controller
                .request_app_launch(&id)
                .unwrap_err()
                .to_string()
                .contains("needs an update")
        );
        assert!(
            controller
                .request_add_app()
                .unwrap_err()
                .to_string()
                .contains("needs an update")
        );
        controller.windows = Some(WindowReport {
            app_launch_supported: true,
            app_add_supported: true,
            apps: Some(vec![LibraryApp {
                title_id: id.clone(),
                display_name: "Installed program".into(),
                installation_state: AppInstallationState::Missing,
                sources: vec![AppSource::WindowsInstaller],
            }]),
            error: true, // a broken compositor list must not disable the chooser
            ..Default::default()
        });
        assert!(
            controller
                .request_app_launch("/tmp/program.exe")
                .unwrap_err()
                .to_string()
                .contains("identity")
        );
        assert!(
            controller
                .request_app_launch(&id)
                .unwrap_err()
                .to_string()
                .contains("missing")
        );
        controller.windows.as_mut().unwrap().apps.as_mut().unwrap()[0].installation_state =
            AppInstallationState::Installed;
        // The inventory passes; only the deliberately absent test transport refuses.
        assert!(
            controller
                .request_app_launch(&id)
                .unwrap_err()
                .to_string()
                .contains("isn’t running")
        );
        assert!(
            controller
                .request_add_app()
                .unwrap_err()
                .to_string()
                .contains("isn’t running")
        );
        controller.last_app_launch = Some((id.clone(), Instant::now()));
        assert!(
            controller
                .request_app_launch(&id)
                .unwrap_err()
                .to_string()
                .contains("already starting")
        );
        controller.window_report_at = Instant::now().checked_sub(Duration::from_secs(6));
        assert!(
            controller
                .request_app_launch(&id)
                .unwrap_err()
                .to_string()
                .contains("aren’t available")
        );
    }

    #[test]
    fn linking_requires_a_fresh_supported_unresolved_install() {
        use limen_protocol::{AppSource, UnresolvedApp, WindowReport, WindowRequest};
        let mut controller = super::VmController::new();
        let id = format!("discovery-{}", "a".repeat(64));
        let request = WindowRequest::LinkApp {
            discovery_id: id.clone(),
            request_id: 1,
        };
        controller.windows = Some(WindowReport {
            app_add_supported: true,
            unresolved_apps: Some(vec![UnresolvedApp {
                discovery_id: id.clone(),
                display_name: "App".into(),
                sources: vec![AppSource::Ea],
            }]),
            ..Default::default()
        });
        controller.window_report_at = Some(std::time::Instant::now());
        assert!(controller.validate_app_request(&request).is_err()); // Old helper.
        controller.windows.as_mut().unwrap().app_link_supported = true;
        assert!(controller.validate_app_request(&request).is_ok());
        for discovery_id in ["../app".into(), format!("discovery-{}", "b".repeat(64))] {
            assert!(
                controller
                    .validate_app_request(&WindowRequest::LinkApp {
                        discovery_id,
                        request_id: 2
                    })
                    .is_err()
            );
        }
        assert!(
            controller
                .validate_app_request(&WindowRequest::LinkApp {
                    discovery_id: id,
                    request_id: 0
                })
                .is_err()
        );
        controller.window_report_at = Some(
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(6))
                .expect("test clock range"),
        );
        assert!(controller.validate_app_request(&request).is_err());
        controller.window_report_at = Some(std::time::Instant::now());
        controller.stop_requested_at = Some(std::time::Instant::now());
        assert!(controller.validate_app_request(&request).is_err());
    }

    #[test]
    fn window_service_error_clears_on_recovery_without_losing_action_notice() {
        use limen_protocol::WindowReport;
        let mut controller = super::VmController::new();
        let line = |report: WindowReport| crate::vm_output::VmLogLine {
            stream: crate::vm_output::VmLogStream::StandardError,
            line: format!(
                "LIMEN_WINDOW_REPORT:{}",
                serde_json::to_string(&report).unwrap()
            ),
        };
        let unavailable =
            "Guest window control unavailable: No such file or directory (os error 2)";
        controller
            .apply_log_lines(vec![line(WindowReport {
                error: true,
                message: unavailable.into(),
                ..Default::default()
            })])
            .unwrap();
        assert_eq!(controller.window_notice(), Some(unavailable));
        controller
            .apply_log_lines(vec![line(WindowReport::default())])
            .unwrap();
        assert_eq!(controller.window_notice(), None);
        assert!(controller.guest_windows().is_some());

        controller.window_notice = Some("Window closed.".into());
        controller
            .apply_log_lines(vec![line(WindowReport {
                error: true,
                message: unavailable.into(),
                ..Default::default()
            })])
            .unwrap();
        assert_eq!(controller.window_notice(), Some(unavailable));
        controller
            .apply_log_lines(vec![line(WindowReport::default())])
            .unwrap();
        assert_eq!(controller.window_notice(), Some("Window closed."));
    }

    #[test]
    fn unresolved_inventory_preserves_deltas_and_rejects_bad_ids() {
        use limen_protocol::{AppSource, UnresolvedApp, WindowReport};
        let mut controller = super::VmController::new();
        let mut report = WindowReport {
            unresolved_apps: Some(vec![UnresolvedApp {
                discovery_id: format!("discovery-{}", "c".repeat(64)),
                display_name: "Installed app".into(),
                sources: vec![AppSource::Ea],
            }]),
            ..Default::default()
        };
        let line = |report: &WindowReport| crate::vm_output::VmLogLine {
            stream: crate::vm_output::VmLogStream::StandardError,
            line: format!(
                "LIMEN_WINDOW_REPORT:{}",
                serde_json::to_string(report).unwrap()
            ),
        };
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        let revision = controller.library_revision();
        let mut delta = report.clone();
        delta.unresolved_apps = None;
        controller.apply_log_lines(vec![line(&delta)]).unwrap();
        assert_eq!(controller.library_revision(), revision);
        assert_eq!(
            controller
                .guest_app_inventory()
                .unwrap()
                .unresolved_apps
                .as_ref()
                .unwrap()
                .len(),
            1
        );
        report.unresolved_apps.as_mut().unwrap()[0].discovery_id = "exe-not-a-discovery".into();
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        let rejected = controller.guest_app_inventory().unwrap();
        assert!(rejected.error && rejected.unresolved_apps.as_ref().unwrap().is_empty());
        report.unresolved_apps = Some(Vec::new());
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        assert!(
            controller
                .guest_app_inventory()
                .unwrap()
                .unresolved_apps
                .as_ref()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn app_inventory_changes_invalidate_menus_but_results_do_not() {
        use limen_protocol::{AppRequestResult, AppSource, LibraryApp, WindowReport};
        let mut controller = super::VmController::new();
        let mut report = WindowReport {
            app_launch_supported: true,
            app_add_supported: true,
            apps: Some(vec![LibraryApp {
                title_id: format!("exe-{}", "b".repeat(64)),
                display_name: "Portable".into(),
                installation_state: limen_core::AppInstallationState::Installed,
                sources: vec![AppSource::Added],
            }]),
            ..Default::default()
        };
        let line = |report: &WindowReport| crate::vm_output::VmLogLine {
            stream: crate::vm_output::VmLogStream::StandardError,
            line: format!(
                "LIMEN_WINDOW_REPORT:{}",
                serde_json::to_string(report).unwrap()
            ),
        };
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        let revision = controller.library_revision();
        let mut delta = report.clone();
        delta.apps = None;
        controller.apply_log_lines(vec![line(&delta)]).unwrap();
        assert_eq!(controller.library_revision(), revision);
        assert_eq!(
            controller
                .guest_app_inventory()
                .unwrap()
                .apps
                .as_ref()
                .unwrap()
                .len(),
            1
        );
        report.app_result = Some(AppRequestResult {
            request_id: 42,
            title_id: None,
            message: "Chooser closed".into(),
            error: false,
        });
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        assert_eq!(controller.library_revision(), revision);
        report.apps.as_mut().unwrap()[0].installation_state =
            limen_core::AppInstallationState::Missing;
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        assert_eq!(controller.library_revision(), revision + 1);
        report.apps.as_mut().unwrap()[0].title_id = "exe-../../escape".into();
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        let rejected = controller.guest_app_inventory().unwrap();
        assert!(
            rejected.apps.as_ref().unwrap().is_empty()
                && !rejected.app_launch_supported
                && !rejected.app_add_supported
        );
        report.apps = Some(Vec::new());
        controller.apply_log_lines(vec![line(&report)]).unwrap();
        assert!(
            controller
                .guest_app_inventory()
                .unwrap()
                .apps
                .as_ref()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn guest_controls_require_fresh_capability_before_any_transport() {
        use limen_protocol::{GuestControl, GuestControlsReport, WindowReport, WindowRequest};
        let mut controller = super::VmController::new();
        controller.windows = Some(WindowReport::default());
        controller.window_report_at = Some(std::time::Instant::now());
        assert!(
            controller
                .request_window(&WindowRequest::ReadGuestControls)
                .unwrap_err()
                .to_string()
                .contains("Start or update")
        );
        controller.windows.as_mut().unwrap().guest_controls = Some(GuestControlsReport::default());
        // A compositor-list failure does not turn off independent guest controls.
        controller.windows.as_mut().unwrap().error = true;
        assert!(controller.guest_controls().is_some());
        assert!(controller.guest_windows().is_none());
        assert!(
            controller
                .request_window(&WindowRequest::SetGuestControl {
                    control: GuestControl::Brightness,
                    value: 19,
                    request_id: 1,
                })
                .unwrap_err()
                .to_string()
                .contains("Invalid guest control")
        );
        controller.window_report_at =
            std::time::Instant::now().checked_sub(std::time::Duration::from_secs(6));
        assert!(controller.guest_controls().is_none());
        assert!(
            controller
                .request_window(&WindowRequest::ReadGuestControls)
                .unwrap_err()
                .to_string()
                .contains("Start or update")
        );
    }

    #[test]
    fn gamepads_require_fresh_negotiated_support_independently_of_window_lists() {
        let mut controller = super::VmController::new();
        assert!(!controller.gamepads_available());
        assert!(controller.send_gamepads([None; 4]).is_err());
        controller.windows = Some(limen_protocol::WindowReport {
            gamepads_supported: true,
            error: true,
            ..Default::default()
        });
        controller.window_report_at = Some(Instant::now());
        assert!(controller.gamepads_available());
        controller.window_report_at = Instant::now().checked_sub(Duration::from_secs(6));
        assert!(!controller.gamepads_available());
    }

    #[test]
    fn guest_controls_samples_do_not_invalidate_library_menus() {
        let mut controller = super::VmController::new();
        let revision = controller.library_revision();
        for value in [40, 75] {
            let report = limen_protocol::WindowReport {
                guest_controls: Some(limen_protocol::GuestControlsReport {
                    volume: Some(value),
                    sample_age_ms: Some(0),
                    ..Default::default()
                }),
                ..Default::default()
            };
            controller
                .apply_log_lines(vec![crate::vm_output::VmLogLine {
                    stream: crate::vm_output::VmLogStream::StandardError,
                    line: format!(
                        "LIMEN_WINDOW_REPORT:{}",
                        serde_json::to_string(&report).unwrap()
                    ),
                }])
                .unwrap();
            assert_eq!(controller.guest_controls().unwrap().volume, Some(value));
            assert_eq!(controller.library_revision(), revision);
        }
    }

    #[test]
    fn library_lifecycle_only_inventory_and_capabilities_invalidate_menus() {
        let mut controller = super::VmController::new();
        let mut library = limen_core::SteamLibraryReport::unavailable();
        let inventory = |report: &limen_core::SteamLibraryReport| crate::vm_output::VmLogLine {
            stream: crate::vm_output::VmLogStream::StandardError,
            line: format!(
                "LIMEN_STEAM_LIBRARY_REPORT:{}",
                serde_json::to_string(report).unwrap()
            ),
        };
        controller
            .apply_log_lines(vec![inventory(&library)])
            .unwrap();
        let first = controller.library_revision();
        controller
            .apply_log_lines(vec![inventory(&library)])
            .unwrap();
        controller
            .apply_log_lines(vec![crate::vm_output::VmLogLine {
                stream: crate::vm_output::VmLogStream::StandardError,
                line: r#"LIMEN_WINDOW_REPORT:{"windows":[],"message":"progress"}"#.into(),
            }])
            .unwrap();
        assert_eq!(controller.library_revision(), first);
        library.titles.push(limen_core::SteamInstalledTitle {
            title_id: "steam-480".into(),
            display_name: "Spacewar".into(),
            installed_bytes: 1,
            installation_state: limen_core::AppInstallationState::Installed,
        });
        let report = limen_protocol::WindowReport {
            steam_library: Some(Box::new(library.clone())),
            library_refresh_supported: true,
            ..Default::default()
        };
        controller
            .apply_log_lines(vec![crate::vm_output::VmLogLine {
                stream: crate::vm_output::VmLogStream::StandardError,
                line: format!(
                    "LIMEN_WINDOW_REPORT:{}",
                    serde_json::to_string(&report).unwrap()
                ),
            }])
            .unwrap();
        assert_eq!(controller.library_revision(), first + 1);
        assert_eq!(controller.steam_library(), Some(&library));
    }

    #[test]
    fn library_lifecycle_old_guest_and_duplicate_requests_refuse_before_transport() {
        let mut controller = super::VmController::new();
        controller.windows = Some(limen_protocol::WindowReport::default());
        controller.window_report_at = Some(std::time::Instant::now());
        assert!(
            controller
                .request_steam_launch(480)
                .unwrap_err()
                .to_string()
                .contains("needs an update")
        );
        assert!(
            controller
                .request_window(&limen_protocol::WindowRequest::RefreshLibrary)
                .unwrap_err()
                .to_string()
                .contains("can’t refresh")
        );
        controller.windows.as_mut().unwrap().steam_launch_supported = true;
        let mut library = limen_core::SteamLibraryReport::unavailable();
        library.titles.push(limen_core::SteamInstalledTitle {
            title_id: "steam-480".into(),
            display_name: "Spacewar".into(),
            installed_bytes: 1,
            installation_state: limen_core::AppInstallationState::Installed,
        });
        controller.steam_library = Some(library);
        controller.last_steam_launch = Some((480, std::time::Instant::now()));
        assert!(
            controller
                .request_steam_launch(480)
                .unwrap_err()
                .to_string()
                .contains("just sent")
        );
        assert!(
            controller
                .request_steam_launch(20)
                .unwrap_err()
                .to_string()
                .contains("no longer installed")
        );
        assert!(!controller.owns_process());
    }

    #[test]
    fn termination_requires_fresh_report_same_handle_and_elapsed_close() {
        use limen_protocol::{GuestWindow, WindowReport};
        let mut controller = super::VmController::new();
        controller.windows = Some(WindowReport {
            windows: vec![GuestWindow {
                fullscreen: None,
                id: "session:1".into(),
                title: "Game".into(),
                app_id: "game.exe".into(),
                active: true,
                can_terminate: true,
            }],
            ..Default::default()
        });
        controller.window_report_at = Some(std::time::Instant::now());
        assert!(controller.window_terminate_available().is_none());
        controller.window_close = Some(("session:1".into(), std::time::Instant::now()));
        assert!(controller.window_terminate_available().is_none());
        controller.window_close.as_mut().unwrap().1 -= std::time::Duration::from_secs(6);
        assert_eq!(controller.window_terminate_available(), Some("session:1"));
        controller.window_close.as_mut().unwrap().0 = "previous-session:1".into();
        assert!(controller.window_terminate_available().is_none());
        controller.window_close.as_mut().unwrap().0 = "session:1".into();
        controller.window_report_at =
            std::time::Instant::now().checked_sub(std::time::Duration::from_secs(6));
        assert!(controller.guest_windows().is_none());
        assert!(controller.window_terminate_available().is_none());
    }

    #[test]
    fn guest_stdout_cannot_spoof_window_control_reports() {
        let mut controller = super::VmController::new();
        let line = "LIMEN_WINDOW_REPORT:{\"windows\":[],\"message\":\"\"}";
        controller
            .apply_log_lines(vec![crate::vm_output::VmLogLine {
                stream: crate::vm_output::VmLogStream::StandardOutput,
                line: line.into(),
            }])
            .unwrap();
        assert!(controller.guest_windows().is_none());
        controller
            .apply_log_lines(vec![crate::vm_output::VmLogLine {
                stream: crate::vm_output::VmLogStream::StandardError,
                line: line.into(),
            }])
            .unwrap();
        assert!(controller.guest_windows().is_some());
    }

    #[test]
    fn force_quit_accepts_compositor_resolved_windows_and_refuses_unknown_processes() {
        // The host receives capability/handle identity, never a PID. Native
        // peers and duplicate-title X11 handles follow the same confirmation
        // gate; a helper refusal must not be overridden by host inference.
        for app_id in ["native.app", "duplicate.exe"] {
            let mut controller = super::VmController::new();
            controller.window_close = Some((
                "session:1".into(),
                std::time::Instant::now()
                    .checked_sub(std::time::Duration::from_secs(6))
                    .unwrap(),
            ));
            for (can_terminate, expected) in [(true, Some("session:1")), (false, None)] {
                let report = format!(
                    "LIMEN_WINDOW_REPORT:{{\"windows\":[{{\"id\":\"session:1\",\"title\":\"Same title\",\"app_id\":\"{app_id}\",\"active\":true,\"can_terminate\":{can_terminate}}}],\"message\":\"\"}}"
                );
                controller
                    .apply_log_lines(vec![crate::vm_output::VmLogLine {
                        stream: crate::vm_output::VmLogStream::StandardError,
                        line: report,
                    }])
                    .unwrap();
                assert_eq!(controller.window_terminate_available(), expected);
            }
        }
    }
    use super::*;

    #[test]
    fn developer_service_failure_remains_visible_after_later_logs() {
        let mut controller = booting_controller();
        controller
            .apply_log_lines(vec![
                VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: "LIMEN_SSH_FAILED:{\"message\":\"public key missing\"}".into(),
                },
                VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: "LIMEN_LINUX_SHELL_READY".into(),
                },
                VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: "ordinary later log".into(),
                },
            ])
            .unwrap();
        assert!(
            controller
                .developer_access_error()
                .unwrap()
                .contains("public key missing")
        );
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::DesktopReady
        ));
    }

    #[test]
    fn diagnostic_write_failure_cannot_drop_a_later_storage_pause() {
        let directory = tempfile::tempdir().unwrap();
        let log = crate::session_log::SessionLog::create(directory.path()).unwrap();
        // A deterministic host write failure at the same fallible boundary
        // as ENOSPC, without filling the developer's real data volume.
        std::fs::create_dir(log.path().join("capabilities.json")).unwrap();
        let mut controller = VmController::new();
        controller.session_log = Some(log);
        controller
            .apply_log_lines(vec![
                VmLogLine {
                    stream: VmLogStream::StandardError,
                    line: "LIMEN_CAPABILITIES_REPORT:{\"schema_version\":1}".into(),
                },
                VmLogLine {
                    stream: VmLogStream::StandardError,
                    line: "LIMEN_DISK_SPACE:{\"available_bytes\":0,\"paused\":true}".into(),
                },
            ])
            .unwrap();
        assert!(controller.capabilities().is_some());
        assert!(controller.disk_space_notice().unwrap().contains("Resume"));
    }

    #[test]
    fn host_storage_reports_change_notice_without_failing_the_vm() {
        let mut controller = VmController::new();
        for (paused, available) in [(false, 1), (true, 0), (false, u64::MAX)] {
            let report = limen_core::DiskSpaceReport {
                available_bytes: Some(available),
                paused,
            };
            let line = format!(
                "{}{}",
                limen_core::DISK_SPACE_PREFIX,
                serde_json::to_string(&report).unwrap()
            );
            // Guest stdout cannot impersonate host storage state.
            let previous = controller.disk_space;
            controller
                .apply_log_lines(vec![VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: line.clone(),
                }])
                .unwrap();
            assert_eq!(controller.disk_space, previous);
            let before = controller.revision();
            controller
                .apply_log_lines(vec![VmLogLine {
                    stream: VmLogStream::StandardError,
                    line,
                }])
                .unwrap();
            assert!(controller.revision() > before);
            assert_eq!(controller.disk_space, Some(report));
            assert_eq!(
                controller.disk_space_notice().is_some(),
                available < limen_core::DISK_SPACE_WARNING_BYTES || paused
            );
            assert!(!matches!(
                controller.lifecycle(),
                VmLifecycleState::Failed { .. }
            ));
        }
        assert!(controller.resume_disk_io().is_err());
    }

    #[test]
    fn compile_notice_repaints_when_time_passes_without_another_log_line() {
        let mut controller = VmController::new();
        let now = Instant::now();
        controller.shader_activity.pipeline(
            limen_core::PipelineEvent {
                context: 21,
                worker: 42,
                operation: 1,
                count: 1,
                begin: true,
                host_ns: 0,
                result: 0,
                thread: None,
                ring: None,
                timestamp_ns: None,
            },
            now,
        );
        controller.update_shader_notice_at(now);
        let before = controller.revision();
        controller.update_shader_notice_at(now + Duration::from_secs(3));
        assert!(
            controller
                .last_shader_notice
                .as_ref()
                .unwrap()
                .contains("Preparing graphics…")
        );
        assert_eq!(controller.revision(), before + 1);
        controller.update_shader_notice_at(now + Duration::from_secs(4));
        assert_eq!(controller.revision(), before + 1);
        controller.shader_activity.lost(21);
        controller.update_shader_notice_at(now + Duration::from_secs(5));
        assert!(controller.last_shader_notice.is_none());
        assert_eq!(controller.revision(), before + 2);
    }

    #[test]
    fn guest_stdout_cannot_claim_host_pipeline_activity() {
        let mut controller = VmController::new();
        let event = limen_core::PipelineEvent {
            context: 21,
            worker: 42,
            operation: 1,
            count: 1,
            begin: true,
            host_ns: 0,
            result: 0,
            thread: None,
            ring: None,
            timestamp_ns: None,
        };
        let line = format!(
            "{}{}",
            limen_core::PIPELINE_EVENT_PREFIX,
            serde_json::to_string(&event).unwrap()
        );
        assert!(!controller.observe_host_context_event(&VmLogLine {
            stream: VmLogStream::StandardOutput,
            line: line.clone()
        }));
        assert!(
            controller
                .shader_activity
                .notice(Instant::now() + Duration::from_secs(3))
                .is_none()
        );
        assert!(controller.observe_host_context_event(&VmLogLine {
            stream: VmLogStream::StandardError,
            line
        }));
        assert!(
            controller
                .shader_activity
                .notice(Instant::now() + Duration::from_secs(3))
                .is_some()
        );
    }
    #[test]
    fn coalesced_output_applies_latest_context_lifetime_after_reliable_errors() {
        let source = concat!(
            "LIMEN_RENDERER_ACTIVITY:{\"context\":21,\"kind\":\"created\",\"name\":\"old.exe\"}\n",
            "LIMEN_PIPELINE_EVENT:{\"context\":21,\"worker\":42,\"operation\":1,\"count\":2,\"begin\":true,\"host_ns\":0,\"result\":0}\n",
            "LIMEN_GRAPHICS_CONTEXT_LOST:{\"context\":21,\"message\":\"worker died\"}\n",
            "LIMEN_RENDERER_ACTIVITY:{\"context\":21,\"kind\":\"created\",\"name\":\"new.exe\"}\n",
            "LIMEN_PIPELINE_EVENT:{\"context\":21,\"worker\":43,\"operation\":1,\"count\":3,\"begin\":true,\"host_ns\":0,\"result\":0}\n"
        );
        let mut ingress =
            crate::vm_output::VmOutputIngress::new(std::io::empty(), std::io::Cursor::new(source));
        let batch = ingress.drain_batch_after_process_exit();
        let mut controller = VmController::new();
        controller.apply_output_batch(batch).unwrap();
        assert!(controller.program_renderer_failure.is_none());
        assert_eq!(controller.shader_activity.pipeline_totals(), (3, 0, 0));
        let notice = controller
            .shader_activity
            .notice(Instant::now() + Duration::from_secs(3))
            .unwrap();
        assert!(notice.contains("new.exe"));
        assert!(!notice.contains("old.exe"));
    }
    use crate::vm_process::TerminationFault;
    use limen_disk_lease::{DiskReuseState, disk_reuse_state, inspect_disk};
    use std::{
        collections::BTreeMap,
        ffi::OsString,
        path::{Path, PathBuf},
        thread,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    /// A fake VMM that announces its disk open on stderr, as the real one
    /// does before `BlockDevice::open`, then runs `script`.
    fn opened_disk_then(script: &str) -> String {
        format!("echo '{}' >&2; {script}", limen_core::DISK_OPENING_MARKER)
    }

    fn shell_plan(script: &str) -> VmLaunchPlan {
        VmLaunchPlan {
            executable: PathBuf::from("/bin/sh"),
            arguments: vec![OsString::from("-c"), OsString::from(script)],
            environment: BTreeMap::default(),
        }
    }

    fn booting_controller() -> VmController {
        let mut controller = VmController::new();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::StartRequested)
            .unwrap();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::DiskPrepared)
            .unwrap();
        controller
    }

    #[test]
    fn resume_action_signals_its_owned_child_and_waits_for_host_confirmation() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(
                r#"
            resumed='LIMEN_DISK_SPACE:{"available_bytes":30000000000,"paused":false}'
            trap 'echo "$resumed" >&2; exit 0' USR2
            echo 'LIMEN_DISK_SPACE:{"available_bytes":0,"paused":true}' >&2
            while :; do sleep 0.01; done
        "#,
            ))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !controller.disk_io_paused() && Instant::now() < deadline {
            controller.poll().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        if !controller.disk_io_paused() {
            controller.force_stop().unwrap();
            panic!("child did not report its disk pause");
        }
        controller.resume_disk_io().unwrap();
        // Sending the signal alone must not clear the pause notice.
        assert!(controller.disk_io_paused());
        while controller.owns_process() && Instant::now() < deadline {
            controller.poll().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        if controller.owns_process() {
            controller.force_stop().unwrap();
            panic!("Resume did not reach the owned child's SIGUSR2 handler");
        }
        assert!(controller.disk_space_notice().is_none());
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
    }

    fn writable_session(path: &Path) -> DiskSession {
        DiskSession::acquire(path, DiskAccess::Writable).unwrap()
    }

    fn default_store(directory: &tempfile::TempDir) -> DiskStore {
        DiskStore::new(directory.path().join("Application Support")).unwrap()
    }

    fn write_default_disk(store: &DiskStore) -> PathBuf {
        let disk = store.default_disk_path();
        std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
        std::fs::write(&disk, vec![7_u8; 512]).unwrap();
        disk
    }

    fn wait_for_default_disk_state(
        controller: &VmController,
        store: &DiskStore,
        expected: &VmDiskState,
    ) {
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let actual = controller.default_disk_state(store);
            if actual == *expected {
                return;
            }
            if Instant::now() >= deadline {
                assert_eq!(&actual, expected);
            }
            // macOS flock state is inherited across fork. Parallel tests that
            // spawn children can transiently retain a CLOEXEC lease until the
            // child reaches exec, so assert the stable state after quiescence.
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn quarantine(path: &Path) {
        let mut session = writable_session(path);
        session.activate_mutable().unwrap();
        session.finish_uncertain();
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match inspect_disk(path) {
                limen_disk_lease::DiskInspection::Available {
                    reuse_state: DiskReuseState::Quarantined,
                } => break,
                limen_disk_lease::DiskInspection::OwnedElsewhere if Instant::now() < deadline => {
                    // macOS flock state is inherited across fork. Parallel
                    // child-spawning tests may retain the just-dropped
                    // CLOEXEC lease until exec completes.
                    thread::sleep(Duration::from_millis(1));
                }
                state => panic!("quarantined test disk did not quiesce: {state:?}"),
            }
        }
    }

    fn poll_until_exit(controller: &mut VmController) -> VmProcessObservation {
        loop {
            match controller.poll().unwrap() {
                VmProcessObservation::Running => thread::sleep(Duration::from_millis(5)),
                observation @ VmProcessObservation::Exited(_) => return observation,
            }
        }
    }

    fn post_spawn_stub(
        root: &Path,
        capture_output: bool,
        ignore_shutdown: bool,
        disk_session: DiskSession,
    ) -> VmmProcess {
        let ready = root.join("stub-ready");
        let mut command = std::process::Command::new("/usr/bin/python3");
        command
            .args([
                "-c",
                r"
import pathlib, signal, sys

def stop(*_):
    print(sys.argv[3], file=sys.stderr, flush=True)
    raise SystemExit(0)

signal.signal(signal.SIGTERM, signal.SIG_IGN if sys.argv[2] == 'ignore' else stop)
pathlib.Path(sys.argv[1]).touch()
while True:
    signal.pause()
",
            ])
            .arg(&ready)
            .arg(if ignore_shutdown { "ignore" } else { "stop" })
            .arg(limen_core::CLEAN_GUEST_POWEROFF_MARKER)
            .stdin(Stdio::null())
            .stdout(if capture_output {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        // A loaded CI runner can take seconds to start Python; this only waits
        // for readiness and times nothing.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if !ready.exists() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("startup stub did not install its signal handler");
        }
        VmmProcess::new(child, Some(disk_session))
    }

    #[test]
    fn post_spawn_failures_request_shutdown_and_reap_before_retry() {
        for capture_output in [false, true] {
            let root = tempdir().unwrap();
            let disk = root.path().join("stub-disk");
            std::fs::write(&disk, b"owned stub disk").unwrap();
            let mut session = writable_session(&disk);
            session.activate_mutable().unwrap();
            let process = post_spawn_stub(root.path(), capture_output, false, session);
            let mut plan = shell_plan("unused");
            let blocked = root.path().join("blocked-developer-root");
            std::fs::write(&blocked, b"not a directory").unwrap();
            plan.environment
                .insert("LIMEN_DEVELOPER_ROOT".into(), blocked.into_os_string());
            let mut controller = booting_controller();
            let error = controller
                .initialize_started_process(process, &plan)
                .unwrap_err();
            let original = if capture_output {
                "could not publish VMM developer access"
            } else {
                "VMM child output pipes were not captured"
            };
            assert!(error.to_string().contains(original));
            assert!(controller.owns_process());
            assert!(controller.stop_requested_at.is_some());
            assert!(controller.ensure_stopped().is_err());
            let deadline = Instant::now() + Duration::from_secs(3);
            while controller.owns_process() && Instant::now() < deadline {
                controller.poll().unwrap();
                thread::sleep(Duration::from_millis(5));
            }
            if controller.owns_process() {
                controller.force_stop().unwrap();
                panic!("startup failure did not stop its owned child");
            }
            assert!(matches!(
                controller.lifecycle(),
                VmLifecycleState::Failed { message, .. } if message.contains(original)
            ));
            assert_eq!(
                disk_reuse_state(&disk).unwrap(),
                if capture_output {
                    DiskReuseState::Reusable // The captured clean-shutdown marker was observed.
                } else {
                    DiskReuseState::Quarantined // Exit zero alone cannot prove a failed startup clean.
                }
            );
            controller.ensure_stopped().unwrap();
            assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
        }
    }

    #[test]
    fn post_spawn_shutdown_that_does_not_finish_keeps_child_and_failure_owned() {
        let root = tempdir().unwrap();
        let disk = root.path().join("stub-disk");
        std::fs::write(&disk, b"owned stub disk").unwrap();
        let mut session = writable_session(&disk);
        session.activate_mutable().unwrap();
        let process = post_spawn_stub(root.path(), true, true, session);
        let mut plan = shell_plan("unused");
        plan.environment.insert(
            "LIMEN_DEVELOPER_ROOT".into(),
            root.path().join("missing").into_os_string(),
        );
        let mut controller = booting_controller();
        let error = controller
            .initialize_started_process(process, &plan)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("could not publish VMM developer access")
        );
        assert!(matches!(
            controller.poll().unwrap(),
            VmProcessObservation::Running
        ));
        assert!(controller.owns_process());
        assert!(controller.ensure_stopped().is_err());
        assert!(DiskSession::acquire(&disk, DiskAccess::ReadOnly).is_err());
        assert!(controller.force_stop_available());
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed { message, .. }
                if message.contains("could not publish VMM developer access")
        ));
        controller.force_stop().unwrap();
        assert!(!controller.owns_process());
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn session_log_create_failure_preserves_spawn_error_and_allows_retry() {
        let root = tempdir().unwrap();
        let blocked = root.path().join("blocked-logs");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let mut controller = booting_controller();
        controller.set_session_logs_root(blocked.clone()).unwrap();
        let missing_plan = VmLaunchPlan {
            executable: root.path().join("missing-vmm"),
            arguments: Vec::new(),
            environment: BTreeMap::new(),
        };

        let error = controller.start_plan(&missing_plan).unwrap_err();
        assert!(error.to_string().contains("could not start VMM"));
        assert!(controller.logs().iter().any(|line| {
            line.line
                .contains("Session log warning (create session log)")
        }));
        assert!(!controller.owns_process());
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed { stage: FailureStage::Vm, message }
                if message.contains("could not start VMM")
        ));
        // The same recovery used by Play/ordinary Quit is available.
        controller.ensure_stopped().unwrap();
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);

        std::fs::remove_file(blocked).unwrap();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::StartRequested)
            .unwrap();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::DiskPrepared)
            .unwrap();
        controller.start_plan(&shell_plan("exit 0")).unwrap();
        poll_until_exit(&mut controller);
        assert!(controller.session_log_path().is_some());
        assert!(!controller.owns_process());
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn session_summary_failure_does_not_strand_start_or_final_observation() {
        let root = tempdir().unwrap();
        let mut controller = booting_controller();
        controller
            .set_session_logs_root(root.path().to_owned())
            .unwrap();
        controller.start_session_log();
        let log = controller.session_log.as_ref().unwrap();
        std::fs::create_dir(log.path().join("session.txt")).unwrap();

        // Use the same prepared-session seam as normal startup, keeping the
        // damaged destination rather than creating a new log for this fixture.
        controller
            .start_plan_inner(&shell_plan("exit 0"), None, None)
            .unwrap();
        assert!(matches!(
            poll_until_exit(&mut controller),
            VmProcessObservation::Exited(status) if status.success()
        ));
        assert!(controller.logs().iter().any(|line| {
            line.line
                .contains("Session log warning (write session summary)")
        }));
        assert!(!controller.owns_process());
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
        controller.ensure_stopped().unwrap();
    }

    #[test]
    fn session_log_append_failure_allows_disk_preparation_to_finish() {
        let root = tempdir().unwrap();
        let mut controller = VmController::new();
        controller
            .set_session_logs_root(root.path().to_owned())
            .unwrap();
        controller.start_session_log();
        let log = controller.session_log.as_ref().unwrap();
        // Fill one production-size part, then make the next rotation's old
        // part undeletable as a file. The append fails through real file I/O.
        log.line("fixture", &"x".repeat(2 * 1024 * 1024)).unwrap();
        std::fs::create_dir(log.path().join("output.3.log")).unwrap();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::StartRequested)
            .unwrap();

        controller.record_disk_growth(1024, 2048);
        assert!(controller.logs().iter().any(|line| {
            line.line
                .contains("Session log warning (append disk growth)")
        }));
        controller
            .lifecycle
            .apply(VmLifecycleEvent::DiskPrepared)
            .unwrap();
        controller
            .start_plan_inner(&shell_plan("exit 0"), None, None)
            .unwrap();
        poll_until_exit(&mut controller);
        assert!(!controller.owns_process());
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn init_failure_is_visible_and_persisted_as_guest_failure() {
        let root = tempfile::tempdir().unwrap();
        let mut controller = booting_controller();
        controller
            .set_session_logs_root(root.path().join("Logs"))
            .unwrap();
        controller.start_plan(&shell_plan(
            "printf '%s\\n' 'LIMEN_GUEST_SESSION_FAILED:{\"message\":\"guest startup/runtime failed: zink-artifact-provenance\"}' >&2; exit 1",
        )).unwrap();
        poll_until_exit(&mut controller);
        let notice = controller.failure_notice();
        assert!(notice.contains("desktop stopped unexpectedly"));
        assert!(notice.contains("zink-artifact-provenance"));
        let path = controller.session_log_path().unwrap();
        assert!(notice.contains(&path.display().to_string()));
        let summary = std::fs::read_to_string(path.join("session.txt")).unwrap();
        assert!(summary.contains("zink-artifact-provenance"));
    }

    #[test]
    fn persistent_session_records_both_streams_and_failure_without_launch_secrets() {
        let root = tempfile::tempdir().unwrap();
        let mut controller = booting_controller();
        controller
            .set_session_logs_root(root.path().join("Logs"))
            .unwrap();
        let mut plan = shell_plan(
            "printf '%s\\n' 'guest poweroff'; printf '%s\\n' 'renderer worker failed' 'password=never-save' >&2; exit 1",
        );
        plan.environment
            .insert("CONTROL_TOKEN".into(), "never-save-env".into());
        controller.start_plan(&plan).unwrap();
        poll_until_exit(&mut controller);
        let path = controller.session_log_path().unwrap();
        let log = std::fs::read_to_string(path.join("output.log")).unwrap();
        assert!(log.contains("[stdout] guest poweroff"));
        assert!(log.contains("[stderr] renderer worker failed"));
        assert!(!log.contains("never-save"));
        let summary = std::fs::read_to_string(path.join("session.txt")).unwrap();
        assert!(summary.contains("VMM exit status: 1"));
        assert!(!summary.contains("never-save-env"));
        let notice = controller.failure_notice();
        assert!(notice.contains("Limen stopped unexpectedly."));
        assert!(notice.contains(&path.display().to_string()));
    }

    #[test]
    fn renderer_failure_survives_guest_failure_and_successful_child_exit() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan(
            "printf '%s\\n' 'LIMEN_GRAPHICS_SESSION_FAILED:{\"stage\":\"renderer\",\"message\":\"worker 42 died\"}' >&2; printf '%s\\n' 'LIMEN_LINUX_SHELL_FAILED:shutdown'; exit 0",
        )).unwrap();
        poll_until_exit(&mut controller);
        assert_eq!(
            controller.lifecycle(),
            &VmLifecycleState::Failed {
                stage: FailureStage::Renderer,
                message: "worker 42 died".to_owned(),
            }
        );
    }

    #[test]
    fn guest_output_cannot_claim_a_host_renderer_failure() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan(
            "printf '%s\\n' 'LIMEN_GRAPHICS_SESSION_FAILED:{\"stage\":\"renderer\",\"message\":\"not a host event\"}'; exit 0",
        )).unwrap();
        poll_until_exit(&mut controller);
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn contained_context_failure_is_visible_without_failing_or_stopping_the_desktop() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("echo LIMEN_LINUX_SHELL_READY; echo 'LIMEN_GRAPHICS_CONTEXT_LOST:{\"context\":24,\"message\":\"worker exited\"}' >&2; exec sleep 60")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert_eq!(controller.poll().unwrap(), VmProcessObservation::Running);
            if matches!(controller.lifecycle(), VmLifecycleState::DesktopReady)
                && controller.program_renderer_failure_notice().is_some()
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            controller
                .program_renderer_failure_notice()
                .unwrap()
                .contains("context 24")
        );
        assert!(!controller.force_stop_available());
        controller.force_stop().unwrap();
    }

    #[test]
    fn clean_child_exit_becomes_stopped_without_claiming_desktop_ready() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("exit 0")).unwrap();
        let observation = poll_until_exit(&mut controller);
        assert!(matches!(observation, VmProcessObservation::Exited(status) if status.success()));
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn desktop_ready_accepts_serial_reset_but_not_embedded_marker() {
        for marker in [
            "LIMEN_LINUX_SHELL_READY",
            "\u{1b}[0mLIMEN_LINUX_SHELL_READY",
        ] {
            let mut controller = booting_controller();
            controller
                .apply_log_lines(vec![VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: marker.into(),
                }])
                .unwrap();
            assert_eq!(controller.lifecycle(), &VmLifecycleState::DesktopReady);
            assert_eq!(controller.logs().back().unwrap().line, marker);
        }
        for line in [
            "noise LIMEN_LINUX_SHELL_READY",
            "\u{1b}[0mLIMEN_LINUX_SHELL_READY:failed",
        ] {
            let mut controller = booting_controller();
            controller
                .apply_log_lines(vec![VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: line.into(),
                }])
                .unwrap();
            assert_ne!(controller.lifecycle(), &VmLifecycleState::DesktopReady);
        }
    }

    #[test]
    fn desktop_restart_notice_keeps_lifecycle_and_clears_when_recovered() {
        let mut controller = booting_controller();
        for marker in ["LIMEN_LINUX_SHELL_READY", "LIMEN_DESKTOP_RESTARTING:labwc"] {
            controller
                .apply_log_lines(vec![VmLogLine {
                    stream: VmLogStream::StandardOutput,
                    line: marker.into(),
                }])
                .unwrap();
        }
        assert_eq!(controller.lifecycle(), &VmLifecycleState::DesktopReady);
        assert_eq!(
            controller.program_renderer_failure_notice().as_deref(),
            Some("Desktop is restarting")
        );
        controller
            .apply_log_lines(vec![VmLogLine {
                stream: VmLogStream::StandardOutput,
                line: "LIMEN_DESKTOP_RECOVERED".into(),
            }])
            .unwrap();
        assert_eq!(controller.lifecycle(), &VmLifecycleState::DesktopReady);
        assert!(controller.program_renderer_failure_notice().is_none());
    }

    #[test]
    fn desktop_ready_requires_the_existing_guest_readiness_marker() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(
                "printf '%s\\n' LIMEN_LINUX_SHELL_READY; sleep 1; exit 0",
            ))
            .unwrap();
        for _ in 0..100 {
            let _ = controller.poll().unwrap();
            if matches!(controller.lifecycle(), VmLifecycleState::DesktopReady) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(controller.lifecycle(), &VmLifecycleState::DesktopReady);
        assert!(
            controller
                .logs()
                .iter()
                .any(|line| line.line == "LIMEN_LINUX_SHELL_READY")
        );
        controller.force_stop().unwrap();
    }

    #[test]
    fn records_only_a_well_formed_vmm_steam_library_report() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(&format!(
                "printf '%s\\n' 'LIMEN_STEAM_LIBRARY_REPORT:{{\"schema_version\":{},\"client\":{{\"state\":\"not-installed\"}},\"titles\":[],\"installed_bytes\":0}}'; sleep 1",
                limen_core::STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
            )))
            .unwrap();
        for _ in 0..100 {
            let _ = controller.poll().unwrap();
            if controller.steam_library().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            controller.steam_library(),
            Some(&SteamLibraryReport::unavailable())
        );
        controller.force_stop().unwrap();
    }

    #[test]
    fn records_only_a_well_formed_bounded_capability_report() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(
                "printf '%s\\n' 'LIMEN_CAPABILITIES_REPORT:{\"schema_version\":1,\"runtime_bundle\":\"test\",\"backends\":{}}'; sleep 1",
            ))
            .unwrap();
        for _ in 0..100 {
            let _ = controller.poll().unwrap();
            if controller.capabilities().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            controller
                .capabilities()
                .and_then(|capabilities| capabilities.runtime_bundle.as_deref()),
            Some("test")
        );
        controller.force_stop().unwrap();
    }

    #[test]
    fn failed_child_exit_is_visible_as_vm_failure() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(
                "printf '%s\n' 'embedded presentation setup failed' >&2; exit 17",
            ))
            .unwrap();
        let revision_before_exit = controller.revision();
        loop {
            if matches!(controller.poll().unwrap(), VmProcessObservation::Exited(_)) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed {
                stage: FailureStage::Vm,
                message,
            } if message.contains("exit status: 17")
                && message.contains("embedded presentation setup failed")
        ));
        assert!(controller.revision() > revision_before_exit);
    }

    #[test]
    fn graceful_stop_requests_term_and_waits_for_a_clean_child_exit() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan("trap 'exit 0' TERM; while :; do sleep 1; done"))
            .unwrap();
        controller.report_desktop_ready().unwrap();
        thread::sleep(Duration::from_millis(20));
        controller.request_graceful_stop().unwrap();
        controller.request_graceful_stop().unwrap();
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopping);
        for _ in 0..100 {
            if matches!(controller.poll().unwrap(), VmProcessObservation::Exited(_)) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
        assert!(!controller.force_stop_available());
    }

    #[test]
    fn shutdown_timeout_offers_force_stop_without_killing_or_resetting_deadline() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan("trap '' TERM; while :; do sleep 1; done"))
            .unwrap();
        thread::sleep(Duration::from_millis(20));
        controller.request_graceful_stop().unwrap();
        let requested = controller.stop_requested_at.unwrap();
        controller.request_graceful_stop().unwrap();
        assert_eq!(controller.stop_requested_at, Some(requested));
        controller.update_stop_timeout_at(
            requested + GRACEFUL_STOP_TIMEOUT.saturating_sub(Duration::from_millis(1)),
        );
        assert!(!controller.force_stop_available());
        let revision = controller.revision();
        controller.update_stop_timeout_at(requested + GRACEFUL_STOP_TIMEOUT);
        assert!(controller.force_stop_available());
        assert!(controller.revision() > revision);
        assert!(matches!(
            controller.poll().unwrap(),
            VmProcessObservation::Running
        ));
        assert!(controller.owns_process());
        controller.force_stop().unwrap();
        assert!(!controller.force_stop_available());
        assert!(!controller.owns_process());
    }

    #[test]
    fn quit_reaps_graceful_child_before_its_deadline() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        let mut session = writable_session(&disk);
        session.activate_mutable().unwrap();
        let mut process = post_spawn_stub(directory.path(), true, false, session);
        process.start_output_capture(None).unwrap();
        controller.adopt_started_process(process);
        controller.request_quit();
        let deadline = controller.quit_requested_at;
        controller.request_quit();
        assert_eq!(controller.quit_requested_at, deadline);
        assert!(
            matches!(poll_until_exit(&mut controller), VmProcessObservation::Exited(s) if s.success())
        );
        assert!(!controller.owns_process());
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
    }

    #[test]
    fn quit_bounds_stuck_and_previously_failed_children_and_keeps_quarantine() {
        for failed in [false, true] {
            let directory = tempdir().unwrap();
            let disk = directory.path().join("runtime.ext4");
            let mut controller = booting_controller();
            let mut session = writable_session(&disk);
            session.activate_mutable().unwrap();
            let process = post_spawn_stub(directory.path(), true, true, session);
            controller.adopt_started_process(process);
            if failed {
                controller.fail(FailureStage::Vm, &anyhow::anyhow!("prior failure"));
            } else {
                controller.request_graceful_stop().unwrap();
            }
            controller.request_quit();
            let requested = controller.quit_requested_at.unwrap();
            assert!(!controller.quit_deadline_reached(
                requested + QUIT_STOP_TIMEOUT.saturating_sub(Duration::from_millis(1))
            ));
            assert!(controller.quit_deadline_reached(requested + QUIT_STOP_TIMEOUT));
            controller.quit_requested_at =
                Some(Instant::now().checked_sub(QUIT_STOP_TIMEOUT).unwrap());
            assert!(
                matches!(controller.poll().unwrap(), VmProcessObservation::Exited(s) if !s.success())
            );
            assert!(!controller.owns_process());
            assert_eq!(
                disk_reuse_state(&disk).unwrap(),
                DiskReuseState::Quarantined
            );
        }
    }

    #[test]
    fn forced_stop_is_explicit_and_reaps_the_child() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("sleep 60")).unwrap();
        controller.force_stop().unwrap();
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
        assert!(controller.poll().is_err());
    }

    #[test]
    fn force_stop_escalates_an_existing_graceful_stop_without_losing_the_child() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan("trap '' TERM; while :; do sleep 1; done"))
            .unwrap();
        controller.report_desktop_ready().unwrap();
        controller.request_graceful_stop().unwrap();
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopping);

        controller.force_stop().unwrap();

        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
        assert!(controller.process.is_none());
    }

    #[test]
    fn force_stop_reaps_a_live_child_after_a_recorded_failure() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("sleep 60")).unwrap();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::Failed {
                stage: FailureStage::Renderer,
                message: "renderer worker exited".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed {
                stage: FailureStage::Renderer,
                ..
            }
        ));

        controller.force_stop().unwrap();

        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
        assert!(controller.process.is_none());
    }

    #[test]
    fn a_live_child_blocks_a_second_start() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("sleep 60")).unwrap();

        assert!(controller.start_plan(&shell_plan("exit 0")).is_err());
        assert!(controller.process.is_some());

        controller.force_stop().unwrap();
    }

    #[test]
    fn kill_failure_keeps_the_live_child_owned_for_retry() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("sleep 60")).unwrap();
        controller
            .process
            .as_mut()
            .unwrap()
            .inject_termination_fault(TerminationFault::Kill);

        let error = controller.force_stop().unwrap_err();

        assert!(error.to_string().contains("injected kill failure"));
        assert!(controller.process.is_some());
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed { .. }
        ));
        controller.force_stop().unwrap();
        assert!(controller.process.is_none());
    }

    #[test]
    fn wait_failure_keeps_a_still_live_child_owned_for_retry() {
        let mut controller = booting_controller();
        controller.start_plan(&shell_plan("sleep 60")).unwrap();
        controller
            .process
            .as_mut()
            .unwrap()
            .inject_termination_fault(TerminationFault::Wait);

        let error = controller.force_stop().unwrap_err();

        assert!(error.to_string().contains("injected wait failure"));
        assert!(controller.process.is_some());
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed { .. }
        ));
        controller.force_stop().unwrap();
        assert!(controller.process.is_none());
    }

    #[test]
    fn clean_reaped_child_clears_its_owned_disk_quarantine() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(&shell_plan("exit 0"), writable_session(&disk), None)
            .unwrap();

        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
        let observation = poll_until_exit(&mut controller);

        assert!(matches!(observation, VmProcessObservation::Exited(status) if status.success()));
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
    }

    #[test]
    fn a_vmm_that_fails_before_opening_its_disk_leaves_it_reusable() {
        // Air, 2026-11-15: dyld couldn't load the VMM on macOS 26, and the app
        // then said the disk needed repair although nothing had touched it.
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(
                &shell_plan("echo 'dyld: Symbol not found' >&2; exit 134"),
                writable_session(&disk),
                None,
            )
            .unwrap();

        let _ = poll_until_exit(&mut controller);

        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed { .. }
        ));
    }

    #[test]
    fn an_unfinished_vmm_stderr_keeps_quarantine() {
        // A descendant still holds stderr, so the marker's absence isn't proven.
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(
                &shell_plan("sleep 5 >&2 & exit 17"),
                writable_session(&disk),
                None,
            )
            .unwrap();
        let _ = poll_until_exit(&mut controller);
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn failed_child_exit_keeps_its_disk_quarantined() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(
                &shell_plan(&opened_disk_then("exit 17")),
                writable_session(&disk),
                None,
            )
            .unwrap();

        let _ = poll_until_exit(&mut controller);

        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed { .. }
        ));
    }

    #[test]
    fn renderer_failure_with_confirmed_poweroff_clears_disk_but_keeps_failure() {
        for status in [0, 1] {
            let directory = tempdir().unwrap();
            let disk = directory.path().join("runtime.ext4");
            let mut controller = booting_controller();
            controller.start_plan_with_disk_session(&shell_plan(&format!(
                "echo 'LIMEN_GRAPHICS_SESSION_FAILED:{{\"stage\":\"renderer\",\"message\":\"game worker died\"}}' >&2; echo '{}' >&2; exit {status}",
                limen_core::CLEAN_GUEST_POWEROFF_MARKER,
            )), writable_session(&disk), None).unwrap();
            poll_until_exit(&mut controller);
            assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
            assert!(
                matches!(controller.lifecycle(), VmLifecycleState::Failed { stage: FailureStage::Renderer, message } if message == "game worker died")
            );
        }
    }

    #[test]
    fn guest_cannot_spoof_clean_poweroff_or_clear_a_new_session() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller.clean_guest_poweroff = true; // Previous session's observation.
        controller
            .start_plan_with_disk_session(
                &shell_plan(&opened_disk_then(&format!(
                    "echo '{}'; exit 1",
                    limen_core::CLEAN_GUEST_POWEROFF_MARKER
                ))),
                writable_session(&disk),
                None,
            )
            .unwrap();
        poll_until_exit(&mut controller);
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn force_stop_never_clears_disk_quarantine() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(
                &shell_plan("exec sleep 60"),
                writable_session(&disk),
                None,
            )
            .unwrap();

        controller.force_stop().unwrap();

        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn spawn_failure_clears_a_session_that_never_had_a_writer() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        let missing_plan = VmLaunchPlan {
            executable: directory.path().join("missing-vmm"),
            arguments: Vec::new(),
            environment: BTreeMap::new(),
        };

        assert!(
            controller
                .start_plan_with_disk_session(&missing_plan, writable_session(&disk), None)
                .is_err()
        );

        assert!(controller.process.is_none());
        assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
    }

    #[test]
    fn recorded_failure_prevents_a_zero_exit_from_clearing_quarantine() {
        let directory = tempdir().unwrap();
        let disk = directory.path().join("runtime.ext4");
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(
                &shell_plan(&opened_disk_then("exit 0")),
                writable_session(&disk),
                None,
            )
            .unwrap();
        controller
            .lifecycle
            .apply(VmLifecycleEvent::Failed {
                stage: FailureStage::Renderer,
                message: "renderer failed before VMM exit".to_owned(),
            })
            .unwrap();

        let _ = poll_until_exit(&mut controller);

        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed {
                stage: FailureStage::Renderer,
                ..
            }
        ));
        assert_eq!(
            disk_reuse_state(&disk).unwrap(),
            DiskReuseState::Quarantined
        );
    }

    #[test]
    fn bounded_log_ingress_preserves_control_lines_under_noise() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(
                "i=0; while [ $i -lt 2000 ]; do echo noise-$i; i=$((i+1)); done; echo LIMEN_LINUX_SHELL_READY; sleep 60",
            ))
            .unwrap();

        for _ in 0..100 {
            let _ = controller.poll().unwrap();
            if matches!(controller.lifecycle(), VmLifecycleState::DesktopReady) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(controller.lifecycle(), &VmLifecycleState::DesktopReady);
        assert!(controller.logs().len() <= MAX_RETAINED_LOG_LINES);
        assert!(
            controller
                .logs()
                .iter()
                .any(|line| line.line == "LIMEN_LINUX_SHELL_READY")
        );
        controller.force_stop().unwrap();
    }

    #[test]
    fn final_control_report_is_processed_before_clean_exit_cleanup() {
        let mut controller = booting_controller();
        controller
            .start_plan(&shell_plan(
                "i=0; while [ $i -lt 2000 ]; do echo noise-$i; i=$((i+1)); done; printf '%s\\n' 'LIMEN_CAPABILITIES_REPORT:{\"schema_version\":1,\"runtime_bundle\":\"final\",\"backends\":{}}'; exit 0",
            ))
            .unwrap();

        let observation = poll_until_exit(&mut controller);

        assert!(matches!(observation, VmProcessObservation::Exited(status) if status.success()));
        assert_eq!(
            controller
                .capabilities()
                .and_then(|capabilities| capabilities.runtime_bundle.as_deref()),
            Some("final")
        );
        assert_eq!(controller.lifecycle(), &VmLifecycleState::Stopped);
    }

    #[test]
    fn stopped_controller_exposes_quarantine_and_recovery_target() {
        let directory = tempdir().unwrap();
        let store = default_store(&directory);
        let disk = write_default_disk(&store);
        quarantine(&disk);
        let controller = VmController::new();

        assert_eq!(
            controller.default_disk_state(&store),
            VmDiskState::Quarantined { path: disk.clone() }
        );
        assert_eq!(controller.recovery_target(&store).unwrap().path(), disk);
    }

    #[test]
    fn normal_start_preflight_returns_typed_recovery_required_error() {
        let directory = tempdir().unwrap();
        let store = default_store(&directory);
        let disk = write_default_disk(&store);
        quarantine(&disk);
        let mut controller = VmController::new();

        let error = controller
            .validate_default_disk_for_start(&store)
            .unwrap_err();

        let recovery = error
            .downcast_ref::<DiskRecoveryRequired>()
            .expect("quarantine refusal must remain typed");
        assert_eq!(recovery.path(), disk);
        assert!(matches!(
            controller.lifecycle(),
            VmLifecycleState::Failed {
                stage: FailureStage::Disk,
                ..
            }
        ));
    }

    #[test]
    fn disk_state_refreshes_to_available_after_clean_child_exit() {
        let directory = tempdir().unwrap();
        let store = default_store(&directory);
        let disk = write_default_disk(&store);
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(&shell_plan("exit 0"), writable_session(&disk), None)
            .unwrap();

        assert_eq!(
            controller.default_disk_state(&store),
            VmDiskState::InUse { path: disk.clone() }
        );
        let _ = poll_until_exit(&mut controller);
        wait_for_default_disk_state(&controller, &store, &VmDiskState::Available { path: disk });
    }

    #[test]
    fn disk_state_refreshes_to_quarantined_after_force_stop() {
        let directory = tempdir().unwrap();
        let store = default_store(&directory);
        let disk = write_default_disk(&store);
        let mut controller = booting_controller();
        controller
            .start_plan_with_disk_session(
                &shell_plan("exec sleep 60"),
                writable_session(&disk),
                None,
            )
            .unwrap();

        assert!(controller.recovery_target(&store).is_err());
        controller.force_stop().unwrap();

        wait_for_default_disk_state(
            &controller,
            &store,
            &VmDiskState::Quarantined { path: disk.clone() },
        );
        assert_eq!(controller.recovery_target(&store).unwrap().path(), disk);
    }
}
