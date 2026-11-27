//! Host-side game lifecycle ingestion; never depends on Steam's stdout routing.
use crate::{
    telemetry::{
        FrameTimeSource, HangWatchdog, Outcome, Performance, RouteSummary, SCHEMA_VERSION,
        SessionIdentity, SessionRecord, TimingHistogram,
    },
    telemetry_present::{PresentSnapshot, PresentStreams},
    telemetry_store::{TelemetryStore, valid_id},
};
use anyhow::{Context, Result, ensure};
use limen_core::beneath;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::OsStr,
    io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Entries read from the guest session directory per poll.
const MAX_HANDOFF_ENTRIES: usize = 4096;

/// Guest sessions tracked at once; a further new session ID is refused
/// until one ends. Real launches are a handful at a time.
const MAX_ACTIVE_SESSIONS: usize = 64;
/// Finished session IDs remembered so a late update cannot reopen them.
/// The oldest are forgotten first; this is far above one app session's
/// real launches but keeps a guest minting IDs from growing it forever.
const MAX_FINISHED_SESSIONS: usize = 4 * MAX_HANDOFF_ENTRIES;

/// The opened guest session directory and its candidate handoff files.
type HandoffFiles = (OwnedFd, Vec<(String, beneath::EntryInfo)>);
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestSession {
    schema_version: u32,
    session_id: String,
    started_unix_seconds: u64,
    started_monotonic_ns: Option<u64>,
    duration_ms: u64,
    steam_app_id: Option<u32>,
    #[serde(default)]
    title_id: Option<String>,
    executable_name: String,
    process_role: String,
    requested_route: String,
    lean: Option<bool>,
    graphics_pipeline_library: Option<bool>,
    #[serde(default)]
    background_shader_mode: Option<limen_core::BackgroundShaderMode>,
    #[serde(default)]
    compute_at_load: Option<bool>,
    #[serde(default)]
    faster_shader_preparation: Option<bool>,
    // Local diagnostic state; never copied into the shared telemetry schema.
    #[serde(default, rename = "frame_timeline")]
    _frame_timeline: Option<bool>,
    #[serde(default)]
    cold_draws: Option<limen_core::ColdDrawPolicy>,
    status: Option<i32>,
    #[serde(default)]
    game_exited: bool,
    windows_exception: Option<String>,
    #[serde(default)]
    launch_failure: bool,
    #[serde(default)]
    process_routes: Vec<ProcessRoute>,
    #[serde(default)]
    launcher_helpers_closed: Vec<ClosedLauncherHelper>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosedLauncherHelper {
    program: String,
    pid: u32,
    action: String,
}

impl GuestSession {
    fn validate(&self, name: &str) -> Result<()> {
        ensure!(
            self.schema_version == SCHEMA_VERSION
                && valid_id(&self.session_id)
                && name == self.session_id,
            "invalid guest session identity"
        );
        ensure!(
            self.executable_name.len() <= 256
                && !self.executable_name.contains(['/', '\\'])
                && !self.executable_name.chars().any(char::is_control),
            "invalid executable basename"
        );
        ensure!(
            self.requested_route.len() <= 96 && self.process_role.len() <= 32,
            "oversized guest route"
        );
        ensure!(
            self.launcher_helpers_closed.len() <= 128
                && self.launcher_helpers_closed.iter().all(|helper| {
                    helper.pid > 1
                        && matches!(helper.action.as_str(), "close" | "kill")
                        && !helper.program.is_empty()
                        && helper.program.len() <= 120
                        && !helper.program.contains(['/', '\\'])
                        && !helper.program.chars().any(char::is_control)
                }),
            "invalid launcher helper cleanup"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessRoute {
    program: String,
    family: String,
    device: String,
    reason: String,
}

#[derive(Debug)]
struct Active {
    record: SessionRecord,
    started: Instant,
    watchdog: HangWatchdog,
    frame_intervals: TimingHistogram,
    last_present: Option<Duration>,
    present_streams: PresentStreams,
    guest_started_ns: Option<u64>,
    last_checkpoint: Instant,
}

#[derive(Debug)]
pub struct SessionTelemetry {
    store: TelemetryStore,
    /// Host-owned Logs share root; `sessions/` below it is guest-written.
    game_logs: PathBuf,
    active: BTreeMap<String, Active>,
    finished: BTreeSet<String>,
    finished_order: VecDeque<String>,
    seen: BTreeMap<String, (u64, SystemTime)>,
    versions: BTreeMap<String, String>,
    requested: RouteSummary,
    last_poll: Option<Instant>,
    foreground: Option<(String, Duration)>,
    started: Instant,
    pub last_error: Option<String>,
    upload_wakeup: Option<crate::telemetry_upload::UploadWakeup>,
    compile_observations: BTreeMap<(u32, u32, String), limen_core::CompileCounts>,
    compile_accounted: BTreeMap<(u32, u32, String), limen_core::CompileCounts>,
    displayed_count: u64,
    guest_oom_count: u64,
    host_stopping: bool,
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn record_cold_draw_policy(route: &mut RouteSummary, event: &GuestSession) {
    if let Some(faster) = event.faster_shader_preparation {
        route
            .requested
            .insert("faster-shader-preparation".into(), faster.to_string());
        if let Some(compiler) = &mut route.compiler_policy {
            compiler.faster_shader_preparation = Some(faster);
            compiler.warm_workers = Some(faster);
            compiler.prune_emulation = Some(faster);
            compiler.observed_emulation = Some(faster);
            compiler.compile_qos = Some(faster);
            compiler.maximize_compilation = faster;
            if let Some(tasks) = &mut compiler.metal_tasks {
                tasks.asynchronous &= faster;
            }
            if let Some(futures) = &mut compiler.pipeline_futures {
                futures.enabled = faster;
                futures.guest_creation = Some(if faster {
                    limen_core::PipelineGuestCreation::Tracked
                } else {
                    limen_core::PipelineGuestCreation::Sync
                });
            }
        }
    }
    if let Some(enabled) = event.compute_at_load {
        route
            .requested
            .insert("compute-at-load".into(), enabled.to_string());
        if let Some(compiler) = &mut route.compiler_policy {
            compiler.compute_at_load = Some(enabled);
        }
    }
    if let Some(mode) = event.background_shader_mode {
        route.requested.insert(
            "background-shader-preparation".into(),
            mode.driver_value().into(),
        );
        if let Some(compiler) = &mut route.compiler_policy {
            compiler.background_shader_mode = Some(mode);
        }
    }
    let Some(policy) = event.cold_draws.filter(|p| p.wait_ms <= 100) else {
        return;
    };
    if let Some(compiler) = &mut route.compiler_policy {
        compiler.cold_draws = Some(policy);
        if policy.mode != limen_core::ColdDrawMode::Off
            && let Some(futures) = &mut compiler.pipeline_futures
        {
            futures.enabled = true;
            futures.guest_creation = Some(limen_core::PipelineGuestCreation::Tracked);
        }
    }
    route.requested.insert(
        "cold-scene-effects".into(),
        policy.mode.driver_value().into(),
    );
    route
        .requested
        .insert("cold-scene-wait-ms".into(), policy.wait_ms.to_string());
    route.requested.insert(
        "cold-scene-protect".into(),
        policy.repeated_targets_only.to_string(),
    );
    route.requested.insert(
        "cold-scene-occlusion".into(),
        policy.skip_occlusion.to_string(),
    );
}

fn record_process_routes(record: &mut SessionRecord, routes: Vec<ProcessRoute>) -> Result<()> {
    ensure!(routes.len() <= 16, "too many process routes");
    for route in routes {
        ensure!(
            route.program.len() <= 120
                && route.program.to_ascii_lowercase().ends_with(".exe")
                && route
                    .program
                    .chars()
                    .all(|c| c.is_alphanumeric() || " _.()+-".contains(c))
                && matches!(route.family.as_str(), "dxvk" | "dxmt" | "wined3d")
                && matches!(
                    route.device.as_str(),
                    "" | "kosmickrisp" | "moltenvk" | "lavapipe"
                )
                && matches!(
                    route.reason.as_str(),
                    "d3d11-selection"
                        | "d3d10-selection"
                        | "d3d12-dxgi-rule"
                        | "mixed-apis-d3d11-route-lacks-d3d10"
                        | "mixed-apis-d3d11-route-supports-d3d10"
                        | "standalone-d3d8"
                        | "standalone-d3d9"
                ),
            "invalid process route"
        );
        record.route.actual.insert(
            format!("process:{}", route.program),
            format!("{}|{}|{}", route.family, route.device, route.reason),
        );
    }
    Ok(())
}

/// Capture the host's published selection once, at the first launch handoff.
/// This is local metadata, not a new upload field. The upload additionally
/// requires matching loader evidence before using a concrete requested route.
fn captured_title_profiles(control: &Path, event: &GuestSession) -> BTreeMap<String, String> {
    let path = control
        .with_file_name("guest-settings")
        .join(crate::title_routes::TITLE_ROUTES_FILE);
    let read = || -> Option<BTreeMap<String, String>> {
        let info = std::fs::symlink_metadata(&path).ok()?;
        if !info.is_file() || info.len() > 4 * 1024 * 1024 {
            return None;
        }
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        if value["schema_version"] != 3 {
            return None;
        }
        let id = event
            .steam_app_id
            .map(|id| id.to_string())
            .or_else(|| event.title_id.clone())?;
        let title = &value["titles"][&id];
        let profiles = if title.is_null() {
            &value["profiles"]
        } else {
            &title["profiles"]
        };
        Some(
            crate::settings_model::API_FAMILIES
                .into_iter()
                .filter_map(|api| {
                    let name = format!("{api:?}").to_lowercase();
                    let profile =
                        profiles[format!("LIMEN_API_{}_PROFILE", name.to_uppercase())].as_str()?;
                    Some((format!("api-{name}"), profile.to_owned()))
                })
                .collect(),
        )
    };
    read().unwrap_or_default()
}

impl SessionTelemetry {
    /// # Errors
    ///
    /// Returns an error when the game log path or an ancestor is a symlink, or
    /// when existing session records or local summaries cannot be read or
    /// saved.
    pub fn new(
        store: TelemetryStore,
        game_logs: &Path,
        runtime_version: &str,
        route: RouteSummary,
    ) -> Result<Self> {
        crate::storage_retention::real_path(game_logs)?;
        let mut telemetry = Self {
            host_stopping: false,
            store,
            game_logs: game_logs.to_owned(),
            active: BTreeMap::new(),
            finished: BTreeSet::new(),
            finished_order: VecDeque::new(),
            seen: BTreeMap::new(),
            versions: BTreeMap::from([
                ("limen".into(), env!("CARGO_PKG_VERSION").into()),
                ("runtime".into(), runtime_version.into()),
                ("first-displayed-frame-observer".into(), "1".into()),
                ("force-stopped".into(), "false".into()),
            ]),
            requested: route,
            last_poll: None,
            foreground: None,
            started: Instant::now(),
            last_error: None,
            upload_wakeup: None,
            compile_observations: BTreeMap::new(),
            compile_accounted: BTreeMap::new(),
            displayed_count: 0,
            guest_oom_count: 0,
        };
        // Do not replay records belonging to previous guest boots. Existing
        // unfinished local summaries are separately closed as interrupted.
        if let Some((_, files)) = telemetry.source_files()? {
            for (name, info) in files {
                telemetry.seen.insert(name, (info.len, info.modified));
            }
        }
        for mut record in telemetry
            .store
            .sessions()?
            .into_iter()
            .filter(|r| !r.finalized)
        {
            if crate::app_health::recorded(telemetry.store.data_root(), &record.versions) {
                record.versions.insert("limen-failed".into(), "true".into());
            }
            record.outcome(
                Outcome::Interrupted,
                record.duration_ms,
                "previous app session ended without a final game observation",
            );
            telemetry
                .store
                .save_session(&record, true, unix_seconds())?;
        }
        Ok(telemetry)
    }

    pub(crate) fn set_upload_wakeup(
        &mut self,
        wakeup: Option<crate::telemetry_upload::UploadWakeup>,
    ) {
        self.upload_wakeup = wakeup;
        // Includes unfinished records recovered/finalized by the constructor.
        if let Some(wakeup) = &self.upload_wakeup {
            wakeup.notify();
        }
    }

    /// The guest's session directory and its candidate handoff files, read
    /// from the share root without following any guest-controlled link.
    fn source_files(&self) -> Result<Option<HandoffFiles>> {
        crate::storage_retention::real_path(&self.game_logs)?;
        let root = match beneath::open_root(&self.game_logs) {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let source = match beneath::open_dir(&root, OsStr::new("sessions")) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut result = Vec::new();
        for entry in beneath::list(&source, MAX_HANDOFF_ENTRIES)?.entries {
            let Some(name) = entry.name.to_str() else {
                continue;
            };
            let session_id = name.split('.').next().unwrap_or_default();
            if valid_id(session_id)
                && name.len() <= 128
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.')
                && Path::new(name).extension().is_some_and(|v| v == "json")
                && let Ok(info) = beneath::stat(&source, &entry.name)
                && info.kind == beneath::Kind::File
            {
                result.push((name.to_owned(), info));
            }
        }
        Ok(Some((source, result)))
    }

    fn read_handoff(source: &OwnedFd, name: &str, maximum: u64) -> Result<Vec<u8>> {
        // The share is guest-controlled: the opened descriptor must be a
        // regular file reached without links, and the read itself is bounded,
        // even if the file changes after directory enumeration.
        beneath::read_file(source, OsStr::new(name), maximum).map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidData {
                anyhow::anyhow!("oversized guest telemetry handoff {name}")
            } else {
                anyhow::anyhow!("unreadable guest telemetry handoff {name}: {error}")
            }
        })
    }

    /// Fresh labwc app identity is only foreground evidence. Surface commits
    /// and whole-desktop rendering never feed game frame counters.
    pub fn observe_foreground(&mut self, app_name: Option<&str>) {
        self.foreground = app_name
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(|name| (name.to_owned(), self.started.elapsed()));
        if self.foreground.is_none() {
            for active in self.active.values_mut() {
                active.watchdog = HangWatchdog::default();
            }
        }
    }

    /// Poll at most once per second, outside render/ring threads. Lifecycle
    /// reads are <=16 KiB, present snapshots <=64 KiB, and streams <=16/launch.
    ///
    /// # Errors
    ///
    /// Returns an error when the session directory cannot be listed or a
    /// session checkpoint cannot be saved.
    fn observe_host_conditions(&mut self) -> Result<()> {
        let pressure = crate::community_insights::memory_pressure();
        let thermal = crate::community_insights::thermal_pressure();
        for active in self.active.values_mut() {
            if let Some(pressure) = pressure {
                let was = active
                    .record
                    .versions
                    .insert("memory-pressure-active".into(), pressure.to_string())
                    .is_some_and(|s| s == "true");
                let count = active
                    .record
                    .versions
                    .get("memory-pressure-events")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0)
                    .saturating_add(u32::from(pressure && !was));
                active
                    .record
                    .versions
                    .insert("memory-pressure-events".into(), count.to_string());
            }
            if let Some(thermal) = thermal {
                let mut conditions: crate::community_insights::Conditions = active
                    .record
                    .versions
                    .get("conditions")
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                conditions.thermal_pressure =
                    Some(thermal || conditions.thermal_pressure.unwrap_or(false));
                active
                    .record
                    .versions
                    .insert("conditions".into(), serde_json::to_string(&conditions)?);
            }
        }
        Ok(())
    }

    /// # Errors
    /// Returns a handoff, checkpoint or local measurement persistence error.
    #[allow(clippy::too_many_lines)] // Read handoffs, join counters, then finalize in that order.
    pub fn poll(&mut self) -> Result<()> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SteamStatus {
            schema_version: u32,
            signed_in: bool,
        }
        let now = Instant::now();
        if self
            .last_poll
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return Ok(());
        }
        self.last_poll = Some(now);
        let steam_status = (|| -> Result<SteamStatus> {
            let directory =
                beneath::open_root(self.game_logs.parent().context("missing machine root")?)?;
            let directory = beneath::open_dirs(
                &directory,
                Path::new("dependency-downloads/prepared-shaders"),
            )?;
            Ok(serde_json::from_slice(&beneath::read_file(
                &directory,
                OsStr::new("steam-status.json"),
                1024,
            )?)?)
        })();
        if let Ok(status) = steam_status
            && status.schema_version == 1
        {
            let _ = self.store.setup_step(
                crate::community_events::SetupStep::SteamSignedIn,
                if status.signed_in {
                    None
                } else {
                    Some(crate::community_events::SetupFailure::Steam)
                },
                Some(status.signed_in),
                unix_seconds(),
            );
        }
        self.observe_guest_health();
        self.observe_host_conditions()?;
        let mut endings = Vec::new();
        let mut snapshots = Vec::new();
        let (source, files) = match self.source_files()? {
            Some((source, files)) => (Some(source), files),
            None => (None, Vec::new()),
        };
        // Forget files that are gone, so churning names cannot grow the cache
        // past one capped listing.
        self.seen
            .retain(|name, _| files.iter().any(|(listed, _)| listed == name));
        for (name, info) in files {
            let Some(source) = &source else { break };
            let stamp = (info.len, info.modified);
            if self.seen.get(&name) == Some(&stamp) {
                continue;
            }
            // Remember malformed files too; one bad guest must not consume the
            // entire collector every poll or block other games' summaries.
            self.seen.insert(name.clone(), stamp);
            let parsed = (|| -> Result<()> {
                if name.ends_with(".present.json") {
                    let snapshot: PresentSnapshot =
                        serde_json::from_slice(&Self::read_handoff(source, &name, 65536)?)?;
                    snapshots.push((name.clone(), snapshot));
                } else if let Some(id) = name.strip_suffix(".json").filter(|id| valid_id(id)) {
                    let event: GuestSession =
                        serde_json::from_slice(&Self::read_handoff(source, &name, 16384)?)?;
                    if event.status.is_some() || event.game_exited {
                        // A short game may start and finish between host polls.
                        // Establish identity before ingesting its final counters.
                        let mut start = event.clone();
                        start.status = None;
                        start.game_exited = false;
                        start.windows_exception = None;
                        self.observe_guest(id, start, now)?;
                        endings.push((id.to_owned(), event));
                    } else {
                        self.observe_guest(id, event, now)?;
                    }
                }
                Ok(())
            })();
            if let Err(error) = parsed {
                self.last_error = Some(error.to_string());
            }
        }
        let elapsed = self.started.elapsed();
        for (name, snapshot) in snapshots {
            if let Some(active) = self.active.get_mut(&snapshot.session_id)
                && let Err(error) = active.present_streams.observe(&name, snapshot, elapsed)
            {
                self.last_error = Some(error.to_string());
            }
        }
        // The child's own launch-scoped stream also supplies identity when
        // its API has no D3D loader marker. Join before closing short games.
        self.sync_compiles();
        let foreground = self
            .foreground
            .as_ref()
            .filter(|(_, at)| elapsed.saturating_sub(*at) <= Duration::from_secs(3))
            .map(|(name, _)| name.as_str());
        for active in self.active.values_mut() {
            active.present_streams.apply(
                &mut active.record.performance,
                &mut active.record.unavailable,
                &mut active.watchdog,
                elapsed,
                foreground,
            );
            if !active.record.versions.contains_key("first-displayed-frame") {
                active.record.performance.time_to_first_frame_ms = active
                    .present_streams
                    .first_present_ms(active.guest_started_ns);
            }
            active.record.wsi = active.present_streams.wsi();
            let new_hang = active.watchdog.poll(elapsed);
            if new_hang {
                active.record.outcome(Outcome::Hang, u64::try_from(active.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "foreground app matched; fresh Venus worker heartbeats; present-call counter unchanged for at least 10 seconds");
            }
            active.record.duration_ms =
                u64::try_from(active.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            if new_hang || now.duration_since(active.last_checkpoint) >= Duration::from_secs(5) {
                self.store
                    .save_session(&active.record, false, unix_seconds())?;
                active.last_checkpoint = now;
            }
        }
        // Device teardown publishes on the worker before the game wrapper
        // records exit. Ingest counters first regardless of directory order.
        for (name, event) in endings {
            self.observe_guest(&name, event, now)?;
        }
        Ok(())
    }

    /// Refuse a new session ID once `MAX_ACTIVE_SESSIONS` are open.
    fn admit(&self, name: &str) -> Result<()> {
        ensure!(
            self.active.contains_key(name) || self.active.len() < MAX_ACTIVE_SESSIONS,
            "too many concurrent guest sessions; ignoring {name}"
        );
        Ok(())
    }

    /// Remember a finished ID, forgetting the oldest past the cap.
    fn remember_finished(&mut self, name: &str) {
        if self.finished.insert(name.to_owned()) {
            self.finished_order.push_back(name.to_owned());
        }
        while self.finished_order.len() > MAX_FINISHED_SESSIONS {
            if let Some(oldest) = self.finished_order.pop_front() {
                self.finished.remove(&oldest);
            }
        }
    }

    #[allow(clippy::too_many_lines)] // One handoff updates its launch capture, routes and lifecycle together.
    fn observe_guest(&mut self, name: &str, event: GuestSession, now: Instant) -> Result<()> {
        event.validate(name)?;
        if self.finished.contains(name) {
            return Ok(());
        }
        self.admit(name)?;
        if !self.active.contains_key(name)
            && event.steam_app_id.is_some_and(|id| id > 0 && id != 480)
        {
            let _ = self.store.setup_step(
                crate::community_events::SetupStep::FirstGameLaunched,
                None,
                None,
                unix_seconds(),
            );
            if let Some(wakeup) = &self.upload_wakeup {
                wakeup.notify();
            }
        }
        let setting_changes = if self.active.contains_key(name) {
            None
        } else {
            self.store.take_settings_changes(event.steam_app_id).ok()
        };
        let requested_profiles =
            if !self.active.contains_key(name) && event.requested_route == "composed" {
                captured_title_profiles(&self.game_logs, &event)
            } else {
                BTreeMap::new()
            };
        let active = self.active.entry(name.to_owned()).or_insert_with(|| {
            let mut route = self.requested.clone();
            route.requested.extend(requested_profiles);
            record_cold_draw_policy(&mut route, &event);
            if let Some(title) = &event.title_id
                && crate::game_settings::valid_title(title)
            {
                route.requested.insert("title_id".into(), title.clone());
            }
            if !event.requested_route.is_empty() {
                route
                    .requested
                    .insert("stack".into(), event.requested_route.clone());
            }
            route.lean = event.lean;
            route.graphics_pipeline_library = event.graphics_pipeline_library;
            Active {
                record: SessionRecord {
                    schema_version: 1,
                    finalized: false,
                    session_id: name.to_owned(),
                    started_unix_seconds: event.started_unix_seconds,
                    duration_ms: event.duration_ms,
                    identity: SessionIdentity {
                        steam_app_id: event.steam_app_id.filter(|id| *id > 0 && *id != 480),
                        executable_name: Some(event.executable_name.clone()),
                        executable_sha256: None,
                        process_role: event.process_role.clone(),
                    },
                    route,
                    versions: {
                        let mut versions = self.versions.clone();
                        if let Some(id) = crate::app_health::current_run() {
                            versions.insert("limen-run-id".into(), id.into());
                        }
                        if let Some(changes) = setting_changes
                            && let Ok(value) = serde_json::to_string(&changes)
                        {
                            versions.insert("setting-changes".into(), value);
                        }
                        let mut conditions = crate::community_insights::conditions();
                        if let Some(display) = versions.get("display-conditions").and_then(|s| {
                            serde_json::from_str::<crate::community_insights::Conditions>(s).ok()
                        }) {
                            conditions.resolution = display.resolution;
                            conditions.refresh = display.refresh;
                            conditions.window = display.window;
                        }
                        if let Ok(value) = serde_json::to_string(&conditions) {
                            versions.insert("conditions".into(), value);
                        }
                        versions
                    },
                    outcomes: Vec::new(),
                    windows_exception: None,
                    performance: Performance::default(),
                    wsi: None,
                    unavailable: vec![
                        "game-present producer".into(),
                        "displayed-frame producer".into(),
                        "compile stage counters".into(),
                        "CPU/GPU/memory counters".into(),
                        "actual loaded graphics route".into(),
                    ],
                },
                started: now,
                watchdog: HangWatchdog::default(),
                frame_intervals: TimingHistogram::default(),
                last_present: None,
                present_streams: PresentStreams::default(),
                guest_started_ns: event.started_monotonic_ns,
                last_checkpoint: now,
            }
        });
        active.record.duration_ms = event.duration_ms;
        for helper in &event.launcher_helpers_closed {
            // Diagnostic metadata only; the existing History layout is unchanged.
            active.record.route.actual.insert(
                format!("launcher-helper:{}:{}", helper.pid, helper.action),
                helper.program.clone(),
            );
        }
        record_process_routes(&mut active.record, event.process_routes)?;
        active.record.windows_exception = event
            .windows_exception
            .filter(|code| code.len() == 8 && code.bytes().all(|b| b.is_ascii_hexdigit()));
        if event.status.is_some() || event.game_exited {
            let has_frame = active
                .record
                .performance
                .frames_shown
                .is_some_and(|n| n > 0)
                || active.record.versions.contains_key("first-displayed-frame");
            let outcome = if self.host_stopping {
                Outcome::Interrupted
            } else if event.launch_failure || (event.duration_ms < 30_000 && !has_frame) {
                Outcome::LaunchFailure
            } else if event.status.is_some_and(|status| status != 0)
                || active.record.windows_exception.is_some()
            {
                Outcome::GameCrash
            } else if event.status == Some(0) {
                Outcome::CleanExit
            } else {
                Outcome::Interrupted
            };
            if !has_frame && matches!(outcome, Outcome::LaunchFailure | Outcome::GameCrash) {
                let _ = self.store.setup_step(
                    crate::community_events::SetupStep::FirstFrameShown,
                    Some(crate::community_events::SetupFailure::Launch),
                    None,
                    unix_seconds(),
                );
            }
            active.record.outcome(
                outcome,
                event.duration_ms,
                &event.status.map_or_else(
                    || "game process exited; exit status unavailable; launcher may still be running".into(),
                    |status| {
                        let source = if event.game_exited { "game process" } else { "Wine command" };
                        format!("{source} exit status={status}; exception evidence is separate")
                    },
                ),
            );
            self.store
                .save_session(&active.record, true, unix_seconds())?;
            if let Some(wakeup) = &self.upload_wakeup {
                wakeup.notify();
            }
            self.active.remove(name);
            self.remember_finished(name);
        } else {
            self.store
                .save_session(&active.record, false, unix_seconds())?;
        }
        Ok(())
    }

    /// Feed actual per-game API presents from an aggregate producer, using its
    /// monotonic clock. Call outside the rendering thread. Surface commits or
    /// whole-desktop frame completions must not call this method.
    pub fn observe_game_present(&mut self, session_id: &str, presented_at: Duration) {
        let Some(active) = self.active.get_mut(session_id) else {
            return;
        };
        if let Some(previous) = active.last_present
            && let Some(interval) = presented_at.checked_sub(previous)
        {
            active.frame_intervals.observe(interval);
        }
        if active
            .last_present
            .is_some_and(|previous| presented_at <= previous)
        {
            return;
        }
        active.last_present = Some(presented_at);
        let performance = &mut active.record.performance;
        performance.frames_presented =
            Some(performance.frames_presented.unwrap_or(0).saturating_add(1));
        performance
            .time_to_first_frame_ms
            .get_or_insert(u64::try_from(active.started.elapsed().as_millis()).unwrap_or(u64::MAX));
        performance.game_frame_times = active.frame_intervals.summary();
        performance.frame_time_source = Some(FrameTimeSource::GamePresent);
        active
            .record
            .unavailable
            .retain(|v| v != "game-present producer");
    }

    /// Foreground/alive data must come from a fresh, session-matched process
    /// observation. Merely having a Steam wrapper or VMM alive is insufficient.
    pub fn observe_liveness(&mut self, session_id: &str, alive: bool, foreground: bool) {
        let Some(active) = self.active.get_mut(session_id) else {
            return;
        };
        let Some(frames) = active.record.performance.frames_presented else {
            return;
        };
        active.watchdog.observe(
            session_id,
            self.started.elapsed(),
            alive,
            foreground,
            frames,
        );
    }

    pub fn observe_log(&mut self, line: &str) {
        let class = if line.starts_with("LIMEN_GRAPHICS_SESSION_FAILED:")
            || line.contains("fatal ring command stream error")
            || line.contains("VK_ERROR_DEVICE_LOST")
        {
            Some(Outcome::RendererFailure)
        } else if line.contains("LIMEN_KK_MSC worker_failed ") {
            Some(Outcome::CompileWorkerCrash)
        } else if line.starts_with("LIMEN_MEMORY_NOTICE:") {
            Some(Outcome::OutOfMemory)
        } else if line.starts_with("LIMEN_GRAPHICS_PROFILE_REJECTED:")
            || line.starts_with("LIMEN_GRAPHICS_ROUTE_REJECTED:")
        {
            Some(Outcome::LaunchFailure)
        } else {
            None
        };
        // Unscoped text cannot attribute a failure to one of several games.
        if self.active.len() != 1 {
            return;
        }
        if let Some(class) = class
            && let Some(active) = self.active.values_mut().next()
        {
            if class == Outcome::OutOfMemory {
                let program = line
                    .strip_prefix("LIMEN_MEMORY_NOTICE:")
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                    .and_then(|value| {
                        value
                            .get("program")
                            .and_then(|name| name.as_str())
                            .map(str::to_owned)
                    });
                if !program.as_ref().is_some_and(|name| {
                    active
                        .record
                        .identity
                        .executable_name
                        .as_ref()
                        .is_some_and(|exe| exe.eq_ignore_ascii_case(name))
                }) {
                    return;
                }
            }
            active.record.outcome(
                class,
                u64::try_from(active.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "host failure marker; game exit tracked independently",
            );
        }
    }

    pub(crate) fn observe_compiles(
        &mut self,
        observations: &BTreeMap<(u32, u32, String), limen_core::CompileCounts>,
    ) {
        self.compile_observations.clone_from(observations);
        self.sync_compiles();
    }

    pub(crate) fn configure_compiler(&mut self, plan: &crate::vm_service::VmLaunchPlan) {
        let get = |key| {
            plan.environment
                .get(std::ffi::OsStr::new(key))
                .and_then(|v| v.to_str())
        };
        let compiler = match get("LIMEN_KK_SHADER_COMPILER") {
            Some("msc") => limen_core::ShaderCompiler::Msc,
            Some("msl") => limen_core::ShaderCompiler::Msl,
            _ => return,
        };
        let Some(workers) = get("LIMEN_KK_MSC_WORKERS")
            .and_then(|v| v.parse::<u8>().ok())
            .filter(|v| *v <= 16)
        else {
            return;
        };
        let lean = match get("LIMEN_KK_MSC_LEAN") {
            Some("1") => true,
            Some("0") => false,
            _ => return,
        };
        let maximize_compilation = match get("LIMEN_KK_MAXIMIZE_COMPILATION") {
            Some("1") => true,
            Some("0") => false,
            _ => return,
        };
        let boolean = |name| match get(name) {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        };
        let pipeline_futures = (|| {
            Some(crate::telemetry::PipelineFuturePolicy {
                enabled: boolean("LIMEN_KK_PIPELINE_FUTURES")?,
                threads: get("LIMEN_KK_PIPELINE_THREADS")?
                    .parse::<u8>()
                    .ok()
                    .filter(|v| *v <= 16)?,
                promote: boolean("LIMEN_KK_PIPELINE_PROMOTE")?,
                dedupe: boolean("LIMEN_KK_PIPELINE_DEDUPE")?,
                guest_creation: match get("VN_LIMEN_PIPELINE_CREATE") {
                    Some("sync") => Some(limen_core::PipelineGuestCreation::Sync),
                    Some("upstream-async") => {
                        Some(limen_core::PipelineGuestCreation::UpstreamAsync)
                    }
                    Some("tracked") => Some(limen_core::PipelineGuestCreation::Tracked),
                    _ => None,
                },
            })
        })();
        self.requested.compiler_policy = Some(crate::telemetry::CompilerPolicy {
            background_shader_mode: None,
            compute_at_load: None,
            faster_shader_preparation: None,
            query_audit: boolean("LIMEN_KK_QUERY_AUDIT"),
            cold_draws: None,
            observed_emulation: match get("LIMEN_KK_MSC_OBSERVED") {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            compile_qos: match get("LIMEN_KK_COMPILE_QOS") {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            compiler,
            workers,
            lean,
            maximize_compilation,
            pipeline_futures,
            warm_workers: match get("LIMEN_KK_MSC_WARM_WORKERS") {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            prune_emulation: match get("LIMEN_KK_MSC_PRUNE") {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            flexible_pipelines: match get("LIMEN_KK_FLEXIBLE_PIPELINES") {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            metal_tasks: (|| {
                Some(crate::telemetry::MetalTaskPolicy {
                    asynchronous: match get("LIMEN_KK_METAL_ASYNC") {
                        Some("1") => true,
                        Some("0") => false,
                        _ => return None,
                    },
                    inflight: get("LIMEN_KK_METAL_INFLIGHT")?
                        .parse::<u8>()
                        .ok()
                        .filter(|v| *v <= 64)?,
                })
            })(),
        });
    }

    fn sync_compiles(&mut self) {
        for (key, counts) in &self.compile_observations {
            let name = &key.2;
            let matching: Vec<_> = self
                .active
                .iter_mut()
                .filter(|(_, active)| {
                    active.present_streams.matches_app(name)
                        || active
                            .record
                            .identity
                            .executable_name
                            .as_ref()
                            .is_some_and(|exe| exe.eq_ignore_ascii_case(name))
                        || active.record.route.actual.keys().any(|key| {
                            key.strip_prefix("process:")
                                .is_some_and(|exe| exe.eq_ignore_ascii_case(name))
                        })
                })
                .collect();
            if matching.len() != 1 {
                continue;
            }
            let (_, active) = matching.into_iter().next().expect("one matching session");
            let previous = self.compile_accounted.entry(key.clone()).or_default();
            if previous == counts {
                continue;
            }
            active
                .record
                .route
                .compiler
                .get_or_insert_default()
                .add_delta(counts, previous);
            previous.clone_from(counts);
            active
                .record
                .unavailable
                .retain(|v| v != "compile stage counters");
        }
    }

    /// Record an explicit host shutdown before final guest exit handoffs.
    fn observe_guest_health(&mut self) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Health {
            schema_version: u32,
            out_of_memory_events: u64,
        }
        let read = (|| -> Result<Health> {
            let directory =
                beneath::open_root(self.game_logs.parent().context("missing machine root")?)?;
            let directory = beneath::open_dirs(
                &directory,
                Path::new("dependency-downloads/prepared-shaders"),
            )?;
            Ok(serde_json::from_slice(&beneath::read_file(
                &directory,
                OsStr::new("health.json"),
                1024,
            )?)?)
        })();
        let Ok(health) = read else { return };
        if health.schema_version != 1 || health.out_of_memory_events > 1_000_000 {
            return;
        }
        let delta = health
            .out_of_memory_events
            .saturating_sub(self.guest_oom_count);
        self.guest_oom_count = health.out_of_memory_events;
        for active in self.active.values_mut() {
            let previous = active
                .record
                .versions
                .get("out-of-memory-events")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            active.record.versions.insert(
                "out-of-memory-events".into(),
                previous.saturating_add(delta).min(1_000_000).to_string(),
            );
        }
    }

    /// Local only: lets an old route failure retire after a runtime update.
    /// The upload summary carries approved fields, never this key.
    pub fn set_runtime_build(&mut self, build: &str) {
        self.versions.insert(
            crate::game_settings::RUNTIME_BUILD_KEY.into(),
            build.chars().take(16).collect(),
        );
    }

    pub fn mark_host_stopping(&mut self) {
        self.host_stopping = true;
    }

    pub fn mark_force_stopping(&mut self) {
        self.mark_host_stopping();
        for active in self.active.values_mut() {
            active
                .record
                .versions
                .insert("force-stopped".into(), "true".into());
        }
    }

    pub fn desktop_ready(&mut self) {
        self.versions.insert(
            "vm-start-ms".into(),
            self.started.elapsed().as_millis().to_string(),
        );
        let _ = self.store.setup_step(
            crate::community_events::SetupStep::LinuxStarted,
            None,
            None,
            unix_seconds(),
        );
        if let Some(wakeup) = &self.upload_wakeup {
            wakeup.notify();
        }
    }

    /// A presented Mac drawable, an active matching Steam window and a
    /// launch-scoped game Present are all required. This attributes first
    /// display; it doesn't claim that the game drew correct pixels.
    pub fn observe_displayed(
        &mut self,
        count: u64,
        windows: Option<&limen_protocol::WindowReport>,
    ) {
        let changed = count > self.displayed_count;
        self.displayed_count = count;
        if !changed {
            return;
        }
        for active in self.active.values_mut() {
            if active.record.performance.time_to_first_frame_ms.is_none()
                || active.record.versions.contains_key("first-displayed-frame")
            {
                continue;
            }
            let matching = active.record.identity.steam_app_id.is_some_and(|id| {
                windows.is_some_and(|r| {
                    r.windows
                        .iter()
                        .any(|w| w.active && w.app_id == format!("steam_app_{id}"))
                })
            });
            if !matching {
                continue;
            }
            active
                .record
                .versions
                .insert("first-displayed-frame".into(), "true".into());
            active.record.performance.time_to_first_frame_ms =
                Some(u64::try_from(active.started.elapsed().as_millis()).unwrap_or(u64::MAX));
            active
                .record
                .unavailable
                .retain(|s| s != "displayed-frame producer");
            let _ = self.store.setup_step(
                crate::community_events::SetupStep::FirstFrameShown,
                None,
                None,
                unix_seconds(),
            );
            if let Some(wakeup) = &self.upload_wakeup {
                wakeup.notify();
            }
        }
    }

    pub fn observe_display_conditions(
        &mut self,
        report: Option<&limen_core::GuestDisplayReport>,
        windows: Option<&limen_protocol::WindowReport>,
    ) {
        use crate::community_insights::{Conditions, RefreshClass, ResolutionClass, WindowClass};
        let conditions = Conditions {
            resolution: report.map(|r| {
                if u64::from(r.width) * u64::from(r.height) <= 1920 * 1080 {
                    ResolutionClass::UpTo1080p
                } else if u64::from(r.width) * u64::from(r.height) <= 2560 * 1440 {
                    ResolutionClass::P1440
                } else {
                    ResolutionClass::K4OrMore
                }
            }),
            refresh: report.map(|r| {
                if r.refresh_millihz <= 60_500 {
                    RefreshClass::UpTo60
                } else if r.refresh_millihz <= 120_500 {
                    RefreshClass::UpTo120
                } else {
                    RefreshClass::Over120
                }
            }),
            window: None,
            ..Conditions::default()
        };
        if let Ok(value) = serde_json::to_string(&conditions) {
            self.versions.insert("display-conditions".into(), value);
        }
        for active in self.active.values_mut() {
            let fullscreen = active
                .record
                .identity
                .steam_app_id
                .and_then(|id| {
                    windows.and_then(|r| {
                        r.windows
                            .iter()
                            .find(|w| w.app_id == format!("steam_app_{id}"))
                    })
                })
                .and_then(|w| w.fullscreen);
            let mut observed: Conditions = active
                .record
                .versions
                .get("conditions")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            observed.resolution = conditions.resolution;
            observed.refresh = conditions.refresh;
            observed.window = fullscreen.map(|f| {
                if f {
                    WindowClass::Fullscreen
                } else {
                    WindowClass::Windowed
                }
            });
            if let Ok(value) = serde_json::to_string(&observed) {
                active.record.versions.insert("conditions".into(), value);
            }
        }
    }

    /// # Errors
    ///
    /// Returns an error when the final poll fails or a finished session
    /// summary cannot be saved.
    pub fn finish_vm(&mut self, clean: bool) -> Result<()> {
        // Capture a final guest exit file even when the last regular poll was
        // less than a second ago.
        self.last_poll = None;
        self.poll()?;
        for (_, mut active) in std::mem::take(&mut self.active) {
            active.record.duration_ms =
                u64::try_from(active.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            active.record.outcome(
                if clean || self.host_stopping {
                    Outcome::Interrupted
                } else {
                    Outcome::VmFailure
                },
                active.record.duration_ms,
                "VM ended without a final game exit observation",
            );
            self.store
                .save_session(&active.record, true, unix_seconds())?;
            if let Some(wakeup) = &self.upload_wakeup {
                wakeup.notify();
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn active_records(&self) -> Vec<&SessionRecord> {
        self.active.values().map(|active| &active.record).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captures_the_title_request_at_first_handoff_and_does_not_follow_later_edits() {
        let root = tempfile::tempdir().unwrap();
        let control = root.path().join("guest-control");
        let settings = root.path().join("guest-settings");
        std::fs::create_dir_all(&settings).unwrap();
        let path = settings.join(crate::title_routes::TITLE_ROUTES_FILE);
        std::fs::write(&path, br#"{"schema_version":3,"profiles":{"LIMEN_API_D3D11_PROFILE":"dxvk-moltenvk"},"titles":{"7":{"profiles":{"LIMEN_API_D3D11_PROFILE":"dxvk-kosmickrisp"}}}}"#).unwrap();
        let event: GuestSession = serde_json::from_value(serde_json::json!({
            "schema_version":1,"session_id":"a".repeat(32),"started_unix_seconds":100,
            "duration_ms":1000,"steam_app_id":7,"executable_name":"game.exe",
            "process_role":"game","requested_route":"composed","status":null
        }))
        .unwrap();
        let store = TelemetryStore::open(root.path()).unwrap();
        let mut runtime =
            SessionTelemetry::new(store, &control, "5", RouteSummary::default()).unwrap();
        runtime
            .observe_guest(&event.session_id, event.clone(), Instant::now())
            .unwrap();
        std::fs::write(
            &path,
            br#"{"schema_version":3,"profiles":{"LIMEN_API_D3D11_PROFILE":"dxmt"}}"#,
        )
        .unwrap();
        runtime
            .observe_guest(&event.session_id, event.clone(), Instant::now())
            .unwrap();
        assert_eq!(
            runtime.active_records()[0].route.requested["api-d3d11"],
            "dxvk-kosmickrisp"
        );
    }
    use crate::telemetry::ConsentChoice;
    use std::fs;
    #[test]
    fn handoff_cache_forgets_removed_files_and_never_follows_a_swapped_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let logs = dir.path().join("logs");
        let source = logs.join("sessions");
        fs::create_dir_all(&source).unwrap();
        let mut runtime =
            SessionTelemetry::new(store, &logs, "test", RouteSummary::default()).unwrap();
        // A guest churning distinct malformed names: each is remembered once,
        // and forgotten when it disappears.
        for round in 0..20 {
            let name = format!("{:032x}.json", round + 1);
            fs::write(source.join(&name), b"{").unwrap();
            runtime.last_poll = None;
            runtime.poll().unwrap();
            assert_eq!(runtime.seen.len(), 1, "round {round}");
            fs::remove_file(source.join(&name)).unwrap();
        }
        runtime.last_poll = None;
        runtime.poll().unwrap();
        assert!(runtime.seen.is_empty());

        // Replacing the guest-written directory with a link elsewhere is an
        // error, never a read of the other directory.
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join(format!("{}.json", "c".repeat(32))), b"{}").unwrap();
        fs::rename(&source, logs.join("old-sessions")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &source).unwrap();
        runtime.last_poll = None;
        assert!(runtime.poll().is_err());
        assert!(runtime.seen.is_empty());
    }

    #[test]
    fn a_guest_minting_session_ids_cannot_grow_active_or_finished_records_forever() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let logs = dir.path().join("logs");
        let source = logs.join("sessions");
        fs::create_dir_all(&source).unwrap();
        let mut runtime =
            SessionTelemetry::new(store, &logs, "test", RouteSummary::default()).unwrap();
        let handoff = |id: &str| {
            serde_json::json!({
                "schema_version":1,"session_id":id,"started_unix_seconds":100,
                "duration_ms":1000,"steam_app_id":12210,"executable_name":"Game.exe",
                "process_role":"game","requested_route":"composed","status":null
            })
        };
        for index in 0..MAX_ACTIVE_SESSIONS + 6 {
            let id = format!("{:032x}", index + 1);
            fs::write(
                source.join(format!("{id}.json")),
                serde_json::to_vec(&handoff(&id)).unwrap(),
            )
            .unwrap();
        }
        runtime.poll().unwrap();
        assert_eq!(runtime.active_records().len(), MAX_ACTIVE_SESSIONS);
        assert!(
            runtime
                .last_error
                .as_ref()
                .is_some_and(|error| error.contains("too many concurrent guest sessions"))
        );

        // Pretend many earlier sessions already ended (IDs unlike the active ones).
        for index in 0..MAX_FINISHED_SESSIONS + 3 {
            let id = format!("f{index:031x}");
            if runtime.finished.insert(id.clone()) {
                runtime.finished_order.push_back(id);
            }
        }
        let mut ended = handoff(&format!("{:032x}", 1));
        ended["game_exited"] = true.into();
        runtime
            .observe_guest(
                &format!("{:032x}", 1),
                serde_json::from_value(ended).unwrap(),
                Instant::now(),
            )
            .unwrap();
        assert_eq!(runtime.finished.len(), MAX_FINISHED_SESSIONS);
        assert_eq!(runtime.finished_order.len(), MAX_FINISHED_SESSIONS);
        assert!(runtime.finished.contains(&format!("{:032x}", 1)));
        assert!(!runtime.finished.contains(&format!("f{:031x}", 0)));
        assert_eq!(runtime.active_records().len(), MAX_ACTIVE_SESSIONS - 1);
    }

    #[test]
    fn gta_child_compiles_and_new_launch_survive_lingering_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let logs = dir.path().join("logs");
        let mut runtime =
            SessionTelemetry::new(store.clone(), &logs, "test", RouteSummary::default()).unwrap();
        let source = logs.join("sessions");
        fs::create_dir_all(&source).unwrap();
        let gta = "a".repeat(32);
        let tomb = "b".repeat(32);
        let mut handoff = serde_json::json!({
            "schema_version":1,"session_id":gta,"started_unix_seconds":100,
            "duration_ms":1000,"steam_app_id":12210,"executable_name":"PlayGTAIV.exe",
            "process_role":"game","requested_route":"composed","status":null,
            "frame_timeline":true,
            "process_routes":[{"program":"GTAIV.exe","family":"dxvk",
                "device":"kosmickrisp","reason":"standalone-d3d9"}]
        });
        let write = |id: &str, value: &serde_json::Value| {
            fs::write(
                source.join(format!("{id}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        };
        runtime.observe_compiles(&BTreeMap::from([(
            (42, 21, "GTAIV.exe".into()),
            limen_core::CompileCounts {
                msc: 27,
                ..Default::default()
            },
        )]));
        write(&gta, &handoff);
        runtime.poll().unwrap();
        let record = runtime.active_records()[0];
        assert_eq!(record.route.compiler.as_ref().unwrap().msc, 27);
        assert!(crate::telemetry_presentation::graphics_choice(record).contains("GTAIV.exe"));
        // A second launch receives a record even while the first is active.
        let mut next = handoff.clone();
        next["session_id"] = tomb.clone().into();
        next["steam_app_id"] = 750_920.into();
        next["executable_name"] = "SOTTR.exe".into();
        next["process_routes"] = serde_json::json!([]);
        write(&tomb, &next);
        runtime.last_poll = None;
        runtime.poll().unwrap();
        assert_eq!(runtime.active_records().len(), 2);
        handoff["game_exited"] = true.into();
        handoff["duration_ms"] = 5000.into();
        write(&gta, &handoff);
        runtime.last_poll = None;
        runtime.poll().unwrap();
        assert_eq!(runtime.active_records().len(), 1);
        let saved = store.sessions().unwrap();
        let game = saved.iter().find(|r| r.session_id == gta).unwrap();
        assert!(game.finalized);
        assert_eq!(game.duration_ms, 5000);
        assert_eq!(game.route.compiler.as_ref().unwrap().msc, 27);
        assert_eq!(game.primary_outcome(), Some(Outcome::LaunchFailure)); // short exit, no frame
        // A late helper exit/update must not resurrect the first session.
        handoff["game_exited"] = false.into();
        handoff["status"] = 0.into();
        write(&gta, &handoff);
        runtime.last_poll = None;
        runtime.poll().unwrap();
        assert_eq!(runtime.active_records().len(), 1);
        assert_eq!(store.sessions().unwrap().len(), 2);
        assert!(runtime.last_error.is_none());
    }
    #[test]
    fn faster_preparation_does_not_enable_a_disabled_metal_api_in_history() {
        let mut route = RouteSummary {
            compiler_policy: Some(
                serde_json::from_value(serde_json::json!({
                    "compiler": "msc", "workers": 4, "lean": true,
                    "maximize_compilation": true,
                    "metal_tasks": {"asynchronous": false, "inflight": 0},
                    "pipeline_futures": {"enabled": false, "threads": 4,
                        "promote": true, "dedupe": true, "guest_creation": "sync"}
                }))
                .unwrap(),
            ),
            ..RouteSummary::default()
        };
        let mut start = event("faster", None, None);
        start.faster_shader_preparation = Some(true);
        record_cold_draw_policy(&mut route, &start);
        let policy = route.compiler_policy.unwrap();
        assert_eq!(policy.faster_shader_preparation, Some(true));
        assert!(!policy.metal_tasks.unwrap().asynchronous);
        assert!(policy.pipeline_futures.unwrap().enabled);
    }
    #[test]
    fn non_warframe_baseline_and_independent_skip_choice_reach_history() {
        let mut route = RouteSummary {
            compiler_policy: Some(
                serde_json::from_value(serde_json::json!({
                    "compiler": "msc", "workers": 4, "lean": true,
                    "maximize_compilation": true,
                    "metal_tasks": {"asynchronous": true, "inflight": 0},
                    "pipeline_futures": {"enabled": true, "threads": 4,
                        "promote": true, "dedupe": true, "guest_creation": "tracked"}
                }))
                .unwrap(),
            ),
            ..RouteSummary::default()
        };
        let mut start = event("baseline", None, None);
        start.steam_app_id = Some(231_250);
        start.title_id = Some("steam-231250".into());
        start.faster_shader_preparation = Some(false);
        start.cold_draws = Some(limen_core::ColdDrawPolicy::default());
        record_cold_draw_policy(&mut route, &start);
        let policy = route.compiler_policy.as_ref().unwrap();
        assert!(!policy.maximize_compilation);
        assert!(!policy.metal_tasks.as_ref().unwrap().asynchronous);
        assert!(!policy.pipeline_futures.as_ref().unwrap().enabled);
        assert_eq!(
            policy.pipeline_futures.as_ref().unwrap().guest_creation,
            Some(limen_core::PipelineGuestCreation::Sync)
        );
        start.cold_draws.as_mut().unwrap().mode = limen_core::ColdDrawMode::SkipUntilReady;
        record_cold_draw_policy(&mut route, &start);
        let policy = route.compiler_policy.unwrap();
        assert_eq!(policy.faster_shader_preparation, Some(false));
        assert!(!policy.maximize_compilation);
        assert!(policy.pipeline_futures.as_ref().unwrap().enabled);
        assert_eq!(route.requested["faster-shader-preparation"], "false");
        assert_eq!(route.requested["cold-scene-effects"], "skip-until-ready");
    }
    fn event(id: &str, status: Option<i32>, exception: Option<&str>) -> GuestSession {
        GuestSession {
            schema_version: 1,
            session_id: id.into(),
            started_unix_seconds: 100,
            started_monotonic_ns: Some(1000),
            duration_ms: 120_000,
            steam_app_id: Some(230_410),
            title_id: Some("steam-230410".into()),
            executable_name: "Warframe.exe".into(),
            process_role: "game".into(),
            requested_route: "dxvk-kosmickrisp".into(),
            lean: Some(true),
            graphics_pipeline_library: Some(false),
            background_shader_mode: None,
            compute_at_load: None,
            faster_shader_preparation: None,
            cold_draws: None,
            status,
            _frame_timeline: None,
            game_exited: false,
            windows_exception: exception.map(str::to_owned),
            launch_failure: false,
            process_routes: Vec::new(),
            launcher_helpers_closed: Vec::new(),
        }
    }
    #[test]
    fn launcher_cleanup_keeps_game_exit_and_helper_names_in_final_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let mut runtime = SessionTelemetry::new(
            store.clone(),
            &dir.path().join("share"),
            "test",
            RouteSummary::default(),
        )
        .unwrap();
        let id = "a".repeat(32);
        let now = Instant::now();
        let mut final_event = event(&id, Some(37), None);
        final_event.game_exited = true;
        final_event.launcher_helpers_closed = vec![ClosedLauncherHelper {
            program: "SocialClubHelper.exe".into(),
            pid: 43,
            action: "kill".into(),
        }];
        runtime
            .observe_guest(&id, final_event.clone(), now)
            .unwrap();
        let saved = store.sessions().unwrap().remove(0);
        assert!(saved.finalized);
        assert_eq!(
            saved.route.actual["launcher-helper:43:kill"],
            "SocialClubHelper.exe"
        );
        assert!(
            saved.outcomes[0]
                .evidence
                .contains("game process exit status=37")
        );
        final_event.status = Some(1); // late helper status cannot replace the game
        runtime
            .observe_guest(&id, final_event.clone(), now)
            .unwrap();
        assert_eq!(store.sessions().unwrap().remove(0), saved);
        final_event.launcher_helpers_closed[0].program = "../steam.exe".into();
        assert!(final_event.validate(&id).is_err());
    }

    #[test]
    fn compiler_policy_and_launcher_child_counts_reach_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let mut runtime = SessionTelemetry::new(
            store.clone(),
            &dir.path().join("logs"),
            "test-build",
            RouteSummary::default(),
        )
        .unwrap();
        let plan = crate::vm_service::VmLaunchPlan {
            executable: "unused".into(),
            arguments: Vec::new(),
            environment: [
                ("LIMEN_KK_SHADER_COMPILER", "msc"),
                ("LIMEN_KK_MSC_WORKERS", "0"),
                ("LIMEN_KK_MSC_LEAN", "1"),
                ("LIMEN_KK_MSC_WARM_WORKERS", "1"),
                ("LIMEN_KK_MSC_PRUNE", "1"),
                ("LIMEN_KK_MAXIMIZE_COMPILATION", "0"),
                ("LIMEN_KK_COMPILE_QOS", "1"),
                ("LIMEN_KK_MSC_OBSERVED", "1"),
                ("LIMEN_KK_METAL_ASYNC", "1"),
                ("LIMEN_KK_METAL_INFLIGHT", "4"),
                ("LIMEN_KK_FLEXIBLE_PIPELINES", "1"),
                ("LIMEN_KK_PIPELINE_FUTURES", "1"),
                ("LIMEN_KK_PIPELINE_THREADS", "8"),
                ("LIMEN_KK_PIPELINE_PROMOTE", "0"),
                ("LIMEN_KK_PIPELINE_DEDUPE", "1"),
                ("VN_LIMEN_PIPELINE_CREATE", "tracked"),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        };
        runtime.configure_compiler(&plan);
        let id = "a".repeat(32);
        let mut start = event(&id, None, None);
        start.cold_draws = Some(limen_core::ColdDrawPolicy {
            mode: limen_core::ColdDrawMode::Bounded,
            skip_occlusion: true,
            ..limen_core::ColdDrawPolicy::default()
        });
        start.executable_name = "Launcher.exe".into();
        start.background_shader_mode = Some(limen_core::BackgroundShaderMode::Auto);
        start.compute_at_load = Some(true);
        start.process_routes.push(ProcessRoute {
            program: "Warframe.x64.exe".into(),
            family: "dxvk".into(),
            device: "kosmickrisp".into(),
            reason: "d3d12-dxgi-rule".into(),
        });
        runtime
            .observe_guest(&id, start.clone(), Instant::now())
            .unwrap();
        runtime.observe_compiles(&BTreeMap::from([(
            (42, 21, "warframe.X64.exe".into()),
            limen_core::CompileCounts {
                msc: 7,
                ..Default::default()
            },
        )]));
        start.status = Some(0);
        runtime.observe_guest(&id, start, Instant::now()).unwrap();
        let saved = store.sessions().unwrap().remove(0);
        let upload = saved.upload_event().unwrap();
        assert_eq!(upload.compiler.unwrap().msc, 7);
        let policy = upload.compiler_policy.unwrap();
        assert_eq!(policy.compute_at_load, Some(true));
        assert_eq!(
            policy.background_shader_mode,
            Some(limen_core::BackgroundShaderMode::Auto)
        );
        assert_eq!(policy.compiler, limen_core::ShaderCompiler::Msc);
        assert_eq!(policy.workers, 0);
        assert!(policy.lean);
        assert!(!policy.maximize_compilation);
        let metal = policy.metal_tasks.unwrap();
        assert!(metal.asynchronous);
        assert_eq!(metal.inflight, 4);
        assert_eq!(policy.flexible_pipelines, Some(true));
        assert_eq!(policy.warm_workers, Some(true));
        assert_eq!(policy.prune_emulation, Some(true));
        assert_eq!(policy.compile_qos, Some(true));
        assert_eq!(policy.observed_emulation, Some(true));
        assert_eq!(
            policy.cold_draws.map(|p| p.mode),
            Some(limen_core::ColdDrawMode::Bounded)
        );
        assert_eq!(policy.cold_draws.map(|p| p.skip_occlusion), Some(true));
        let futures = policy.pipeline_futures.unwrap();
        assert!(futures.enabled);
        assert_eq!(futures.threads, 8);
        assert!(!futures.promote && futures.dedupe);
        assert_eq!(
            futures.guest_creation,
            Some(limen_core::PipelineGuestCreation::Tracked)
        );
    }

    #[test]
    fn compiler_counts_wait_for_identity_and_are_not_recounted_after_exit() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let mut runtime = SessionTelemetry::new(
            store.clone(),
            &dir.path().join("logs"),
            "test-build",
            RouteSummary::default(),
        )
        .unwrap();
        let mut observations = BTreeMap::from([
            (
                (42, 21, "Warframe.exe".into()),
                limen_core::CompileCounts {
                    msc: 4,
                    ..Default::default()
                },
            ),
            (
                (43, 22, "steam.exe".into()),
                limen_core::CompileCounts {
                    msc: 50,
                    ..Default::default()
                },
            ),
        ]);
        runtime.observe_compiles(&observations);
        let first = "a".repeat(32);
        runtime
            .observe_guest(&first, event(&first, None, None), Instant::now())
            .unwrap();
        runtime.observe_compiles(&observations);
        runtime.observe_compiles(&observations);
        assert_eq!(
            runtime.active_records()[0]
                .route
                .compiler
                .as_ref()
                .unwrap()
                .msc,
            4
        );
        observations
            .get_mut(&(42, 21, "Warframe.exe".into()))
            .unwrap()
            .msc += 2;
        runtime.observe_compiles(&observations);
        let record = &runtime.active_records()[0];
        assert_eq!(record.route.compiler.as_ref().unwrap().msc, 6);
        assert_eq!(record.upload_event().map(|e| e.compiler), None); // No outcome yet.
        runtime
            .observe_guest(&first, event(&first, Some(0), None), Instant::now())
            .unwrap();
        let saved = store.sessions().unwrap();
        let saved = saved.iter().find(|r| r.session_id == first).unwrap();
        assert_eq!(
            saved.upload_event().unwrap().compiler.as_ref().unwrap().msc,
            6
        );
        let second = "b".repeat(32);
        runtime
            .observe_guest(&second, event(&second, None, None), Instant::now())
            .unwrap();
        runtime.observe_compiles(&observations);
        assert!(runtime.active_records()[0].route.compiler.is_none());
    }

    #[test]
    fn process_choices_reach_history_without_claiming_loaded_drivers() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let logs = dir.path().join("logs");
        let mut runtime =
            SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default())
                .unwrap();
        let id = "a".repeat(32);
        let mut ended = event(&id, Some(0), None);
        ended.process_routes.push(ProcessRoute {
            program: "Warframe.x64.exe".into(),
            family: "dxvk".into(),
            device: "kosmickrisp".into(),
            reason: "d3d12-dxgi-rule".into(),
        });
        ended.process_routes.push(ProcessRoute {
            program: "game_win64.exe".into(),
            family: "dxvk".into(),
            device: "kosmickrisp".into(),
            reason: "standalone-d3d9".into(),
        });
        runtime.observe_guest(&id, ended, Instant::now()).unwrap();
        let record = store
            .sessions()
            .unwrap()
            .into_iter()
            .find(|r| r.session_id == id)
            .unwrap();
        assert_eq!(
            record.route.actual["process:Warframe.x64.exe"],
            "dxvk|kosmickrisp|d3d12-dxgi-rule"
        );
        assert!(!record.route.actual.contains_key("stack"));
        assert!(
            record
                .unavailable
                .iter()
                .any(|v| v == "actual loaded graphics route")
        );
        assert!(crate::telemetry_presentation::graphics_choice(&record).contains("Direct3D 12"));
    }

    #[test]
    fn final_guest_and_present_snapshots_join_before_finalizing() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        store.set_consent(ConsentChoice::Declined, 1).unwrap();
        let logs = dir.path().join("logs");
        let mut runtime =
            SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default())
                .unwrap();
        let source = logs.join("sessions");
        fs::create_dir_all(&source).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let event = serde_json::json!({
            "schema_version":1,"session_id":id,"started_unix_seconds":100,
            "started_monotonic_ns":1_000_000,"duration_ms":1234,"steam_app_id":230_410,
            "executable_name":"Launcher.exe","process_role":"game",
            "requested_route":"dxvk-kosmickrisp","lean":true,
            "graphics_pipeline_library":false,"status":0,"windows_exception":null
        });
        let mut bins = vec![0; 1024];
        bins[13 * 32 + 7] = 999;
        let present = serde_json::json!({
            "schema_version":1,"producer":"venus-queue-present-call","session_id":id,
            "pid":42,"device":0,"sequence":2,"sample_monotonic_ns":12_000_000_000_u64,
            "completed":true,"app_name":"Warframe.x64.exe","present_calls":1000,
            "present_successes":1000,"present_errors":0,
            "first_present_ns":1_000_000_000,"last_present_ns":11_000_000_000_u64,
            "intervals":{"bins":bins,"total_us":9_990_000,"maximum_us":10_000},
            "durations":{"bins":vec![0;1024],"total_us":0,"maximum_us":0},
            "wsi":{"swapchains_created":2,"swapchains_replaced":1,"swapchains_destroyed":2,
                "last_created_present_mode":0,"created_present_modes":[1,0,1,0,0,0,0,0],
                "dynamic_present_modes":[0,1,0,0,0,0,0,0]}
        });
        // Intentionally write the final lifecycle first, then the counters.
        fs::write(
            source.join(format!("{id}.json")),
            serde_json::to_vec(&event).unwrap(),
        )
        .unwrap();
        fs::write(
            source.join(format!("{id}.42.0.present.json")),
            serde_json::to_vec(&present).unwrap(),
        )
        .unwrap();
        fs::write(
            source.join("1123456789abcdef0123456789abcdef.44.0.present.json"),
            vec![b'x'; 65537],
        )
        .unwrap();
        runtime.observe_compiles(&BTreeMap::from([(
            (42, 21, "Warframe.x64.exe".into()),
            limen_core::CompileCounts {
                msc: 5,
                ..Default::default()
            },
        )]));
        runtime.poll().unwrap();
        assert!(runtime.active_records().is_empty());
        assert!(
            runtime
                .last_error
                .as_ref()
                .is_some_and(|s| s.contains("oversized"))
        );
        let record = store.sessions().unwrap().remove(0);
        assert!(record.finalized);
        // Successful Present calls without a displayed Mac drawable cannot
        // rescue an otherwise no-frame, sub-30-second launch.
        assert_eq!(record.primary_outcome(), Some(Outcome::LaunchFailure));
        assert_eq!(record.duration_ms, 1234);
        assert_eq!(record.route.compiler.as_ref().unwrap().msc, 5);
        assert_eq!(record.performance.present_calls, Some(1000));
        assert_eq!(record.performance.time_to_first_frame_ms, Some(999));
        assert_eq!(
            record
                .performance
                .game_frame_times
                .as_ref()
                .unwrap()
                .samples,
            999
        );
        assert_eq!(record.performance.frames_shown, None);
        let wsi = record.wsi.as_ref().unwrap();
        assert_eq!(wsi.last_created_present_mode, "immediate");
        assert_eq!(wsi.live_swapchain_objects, 0);
        assert_eq!(wsi.created_present_modes.get("fifo"), Some(&1));
        assert_eq!(wsi.dynamic_present_modes.get("mailbox"), Some(&1));
        let automatic = serde_json::to_string(&record.upload_event().unwrap()).unwrap();
        assert!(!automatic.contains("swapchain"));
        assert!(!automatic.contains("Warframe.exe"));
    }

    #[test]
    fn unfinished_session_with_an_earlier_failure_is_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        store.set_consent(ConsentChoice::Declined, 1).unwrap();
        let logs = dir.path().join("logs");
        let mut runtime =
            SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default())
                .unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        runtime
            .observe_guest(id, event(id, None, None), Instant::now())
            .unwrap();
        runtime.observe_log("LIMEN_KK_MSC worker_failed pid=42");
        store
            .save_session(runtime.active_records()[0], false, 200)
            .unwrap();
        drop(runtime);
        SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default()).unwrap();
        let record = store.sessions().unwrap().remove(0);
        assert!(record.finalized);
        assert_eq!(record.primary_outcome(), Some(Outcome::CompileWorkerCrash));
        assert_eq!(record.outcomes[1].class, Outcome::Interrupted);
        assert_eq!(
            record.upload_event().unwrap().health.unwrap().limen_failed,
            None
        );
    }

    #[test]
    fn recovered_positive_app_failure_is_coarse_and_keeps_the_game_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        store.set_consent(ConsentChoice::Declined, 1).unwrap();
        let logs = dir.path().join("logs");
        let mut runtime =
            SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default())
                .unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        runtime
            .observe_guest(id, event(id, None, None), Instant::now())
            .unwrap();
        let mut record = runtime.active_records()[0].clone();
        record
            .versions
            .insert("limen-run-id".into(), "a".repeat(32));
        store.save_session(&record, false, 200).unwrap();
        let directory = dir.path().join("app-health");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(
            directory.join("a".repeat(32)),
            b"limen-main-thread-panic-v1\n",
        )
        .unwrap();
        drop(runtime);
        SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default()).unwrap();
        let record = store.sessions().unwrap().remove(0);
        assert_eq!(record.primary_outcome(), Some(Outcome::Interrupted));
        let upload = record.upload_event().unwrap();
        assert_eq!(upload.health.as_ref().unwrap().limen_failed, Some(true));
        assert!(
            !serde_json::to_string(&upload)
                .unwrap()
                .contains("limen-run-id")
        );
    }

    #[test]
    fn game_exit_renderer_failure_and_vm_failure_remain_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        store.set_consent(ConsentChoice::Declined, 1).unwrap();
        let mut runtime = SessionTelemetry::new(
            store.clone(),
            &dir.path().join("logs"),
            "test-build",
            RouteSummary::default(),
        )
        .unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        runtime
            .observe_guest(id, event(id, None, None), Instant::now())
            .unwrap();
        assert!(runtime.active_records()[0].route.actual.is_empty());
        assert!(
            runtime.active_records()[0]
                .performance
                .game_frame_times
                .is_none()
        );
        runtime.observe_log("LIMEN_GRAPHICS_SESSION_FAILED:device lost");
        runtime
            .observe_guest(id, event(id, Some(5), Some("c000001d")), Instant::now())
            .unwrap();
        let record = store.sessions().unwrap().remove(0);
        assert_eq!(record.primary_outcome(), Some(Outcome::RendererFailure));
        assert_eq!(record.outcomes[1].class, Outcome::GameCrash);
        let second = "1123456789abcdef0123456789abcdef";
        runtime
            .observe_guest(second, event(second, None, None), Instant::now())
            .unwrap();
        runtime.finish_vm(false).unwrap();
        assert!(
            store
                .sessions()
                .unwrap()
                .iter()
                .any(|r| r.primary_outcome() == Some(Outcome::VmFailure))
        );
    }
    #[test]
    fn true_present_producer_is_required_for_frame_metrics_and_watchdog() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let mut runtime = SessionTelemetry::new(
            store,
            &dir.path().join("logs"),
            "test-build",
            RouteSummary::default(),
        )
        .unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        runtime
            .observe_guest(id, event(id, None, None), Instant::now())
            .unwrap();
        runtime.observe_liveness(id, true, true);
        assert!(
            runtime.active_records()[0]
                .performance
                .frames_presented
                .is_none()
        );
        for frame in 0..100 {
            runtime.observe_game_present(id, Duration::from_micros(frame * 10_000));
        }
        let performance = &runtime.active_records()[0].performance;
        assert_eq!(performance.frames_presented, Some(100));
        assert_eq!(performance.game_frame_times.as_ref().unwrap().samples, 99);
    }

    #[test]
    fn forced_outcome_fixtures_keep_failures_separate_from_exit_status() {
        for (marker, expected) in [
            (
                "LIMEN_GRAPHICS_PROFILE_REJECTED:test",
                Outcome::LaunchFailure,
            ),
            ("VK_ERROR_DEVICE_LOST", Outcome::RendererFailure),
            (
                "LIMEN_KK_MSC worker_failed pid=42",
                Outcome::CompileWorkerCrash,
            ),
            (
                "LIMEN_MEMORY_NOTICE:{\"program\":\"Warframe.exe\"}",
                Outcome::OutOfMemory,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = TelemetryStore::open(dir.path()).unwrap();
            let mut runtime = SessionTelemetry::new(
                store.clone(),
                &dir.path().join("logs"),
                "fixture",
                RouteSummary::default(),
            )
            .unwrap();
            let id = "0123456789abcdef0123456789abcdef";
            runtime
                .observe_guest(id, event(id, None, None), Instant::now())
                .unwrap();
            runtime.observe_log(marker);
            runtime
                .observe_guest(id, event(id, Some(0), None), Instant::now())
                .unwrap();
            let record = store.sessions().unwrap().remove(0);
            assert_eq!(record.primary_outcome(), Some(expected));
            assert_eq!(record.outcomes[1].class, Outcome::CleanExit);
            assert!(record.finalized);
        }
        for (status, exception, launch_failure, expected) in [
            (0, None, false, Outcome::CleanExit),
            (5, Some("c0000005"), false, Outcome::GameCrash),
            (137, None, false, Outcome::GameCrash),
            (2, None, true, Outcome::LaunchFailure),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = TelemetryStore::open(dir.path()).unwrap();
            let mut runtime = SessionTelemetry::new(
                store.clone(),
                &dir.path().join("logs"),
                "fixture",
                RouteSummary::default(),
            )
            .unwrap();
            let id = "0123456789abcdef0123456789abcdef";
            let mut ending = event(id, Some(status), exception);
            ending.launch_failure = launch_failure;
            runtime.observe_guest(id, ending, Instant::now()).unwrap();
            assert_eq!(
                store.sessions().unwrap()[0].primary_outcome(),
                Some(expected)
            );
        }
    }

    #[test]
    fn self_abort_short_no_frame_and_host_stop_are_different() {
        for (status, duration, stopped, expected) in [
            (3, 300_000, false, Outcome::GameCrash),
            (3, 6_000, false, Outcome::LaunchFailure),
            (0, 6_000, false, Outcome::LaunchFailure),
            (0, 30_000, false, Outcome::CleanExit),
            (3, 6_000, true, Outcome::Interrupted),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = TelemetryStore::open(dir.path()).unwrap();
            let mut runtime = SessionTelemetry::new(
                store.clone(),
                &dir.path().join("logs"),
                "fixture",
                RouteSummary::default(),
            )
            .unwrap();
            let id = "0123456789abcdef0123456789abcdef";
            let mut ending = event(id, Some(status), None);
            ending.duration_ms = duration;
            if stopped {
                runtime.mark_host_stopping();
            }
            runtime.observe_guest(id, ending, Instant::now()).unwrap();
            assert_eq!(
                store.sessions().unwrap()[0].primary_outcome(),
                Some(expected)
            );
        }
    }

    #[test]
    fn displayed_frame_requires_a_new_drawable_and_matching_active_game() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let mut runtime = SessionTelemetry::new(
            store.clone(),
            &dir.path().join("logs"),
            "fixture",
            RouteSummary::default(),
        )
        .unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        runtime.observe_displayed(10, None);
        runtime
            .observe_guest(id, event(id, None, None), Instant::now())
            .unwrap();
        runtime
            .active
            .get_mut(id)
            .unwrap()
            .record
            .performance
            .time_to_first_frame_ms = Some(1);
        let windows:limen_protocol::WindowReport=serde_json::from_value(serde_json::json!({"message":"","windows":[{"id":"fixture:1","title":"Game","app_id":"steam_app_230410","active":true,"can_terminate":false}]})).unwrap();
        runtime.observe_displayed(10, Some(&windows));
        assert_eq!(runtime.active[id].record.performance.frames_shown, None);
        runtime.observe_displayed(11, None);
        assert_eq!(runtime.active[id].record.performance.frames_shown, None);
        runtime.observe_displayed(12, Some(&windows));
        assert_eq!(
            runtime.active[id]
                .record
                .versions
                .get("first-displayed-frame")
                .map(String::as_str),
            Some("true")
        );
        assert_eq!(runtime.active[id].record.performance.frames_shown, None); // No invented total frame count.
        runtime
            .observe_guest(id, event(id, Some(0), None), Instant::now())
            .unwrap();
        assert_eq!(
            store.sessions().unwrap()[0].primary_outcome(),
            Some(Outcome::CleanExit)
        );
    }

    #[test]
    fn fresh_foreground_stall_is_checkpointed_but_background_and_desktop_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let logs = dir.path().join("logs");
        let mut runtime =
            SessionTelemetry::new(store.clone(), &logs, "fixture", RouteSummary::default())
                .unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        runtime
            .observe_guest(id, event(id, None, None), Instant::now())
            .unwrap();
        let source = logs.join("sessions");
        fs::create_dir_all(&source).unwrap();
        for second in 0..=24_u64 {
            runtime.started = Instant::now()
                .checked_sub(Duration::from_secs(second))
                .unwrap();
            runtime.last_poll = None;
            runtime.observe_foreground(Some(if second < 12 {
                "desktop"
            } else {
                "Warframe.exe"
            }));
            let snapshot = serde_json::json!({
                "schema_version":1,"producer":"venus-queue-present-call","session_id":id,
                "pid":42,"device":0,"sequence":second + 1,"sample_monotonic_ns":(second + 1)*1_000_000_000,
                "completed":false,"app_name":"Warframe.exe","present_calls":10,
                "present_successes":10,"present_errors":0,"first_present_ns":1,"last_present_ns":2,
                "intervals":{"bins":vec![0;1024],"total_us":0,"maximum_us":0},
                "durations":{"bins":vec![0;1024],"total_us":0,"maximum_us":0}
            });
            fs::write(
                source.join(format!("{id}.42.0.present.json")),
                serde_json::to_vec(&snapshot).unwrap(),
            )
            .unwrap();
            runtime.poll().unwrap();
            if second < 22 {
                assert!(runtime.active_records()[0].outcomes.is_empty());
            }
        }
        let record = store.sessions().unwrap().remove(0);
        assert_eq!(record.primary_outcome(), Some(Outcome::Hang));
        assert!(!record.finalized);
        assert_eq!(record.performance.frames_shown, None);
        assert_eq!(record.performance.frames_presented, None);
    }
}
