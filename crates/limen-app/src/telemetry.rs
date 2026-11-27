//! Local session records and anonymous, explicitly consented summaries (report consent policy).
//!
//! This module has no network or render-thread I/O. Unknown measurements remain
//! absent; desktop repaints must never be relabeled as game presents.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

pub const SCHEMA_VERSION: u32 = 1;
/// Version 2 (2026-11-01) adds public per-game totals and the 30-day limit.
/// Version 3 (2026-11-02) discloses the service's daily anonymous sender code
/// (`services/telemetry/src/abuse.ts`). A new version asks everyone again.
pub const PRIVACY_VERSION: u32 = 7;
pub const PRIVACY_NOTICE: &str = "If you share, Limen sends a summary after each game: its Steam ID, how long it ran, whether it started, crashed or hung (with any Windows error code), its frame rate and shader preparation counts, the graphics settings used, the Limen and runtime versions, and a random ID so no summary is counted twice. It also includes your Mac chip family, memory class and macOS major version; VM startup time, app or VM failures, memory pressure and time waiting for shaders; coarse display size and refresh rate, full screen or window, battery or plugged in, Low Power Mode and thermal pressure; route mismatches and counts of settings changes. Unavailable measurements stay empty.\n\nIf you rate a session, its rating is sent with that summary's random ID. Setup progress sends only the step reached, elapsed time and failure kind, with a separate random install ID that changes monthly. Summaries, ratings and setup events never send account details, serial numbers, exact memory, logs, file names or screenshots. To limit misuse, the service turns your internet address into an anonymous code that changes every day and does not keep the address. Totals for each game are public. Individual summaries and setup events are deleted after 30 days.\n\nLimen downloads recommended settings, compatibility results and a prepared-shader list for all games, even if you don't share summaries. Prepared shader downloads tell the service which package you request. These requests send no account details; the service sees your internet address but does not keep it.\n\nShare Shaders is on unless you turn it off in Limen Settings or for a game in the Library. It sends each game's shader recordings, including the game's program name and enabled graphics features, and game-build and graphics versions, checked for personal information, so the developers can prepare shaders for other players. Player uploads are never served directly and are deleted after 30 days.";

/// Whether this build was given the service's address (`LIMEN_TELEMETRY_ENDPOINT`).
/// Without it, sharing is recorded but nothing is ever sent.
#[must_use]
pub fn uploads_built_in() -> bool {
    crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT.is_some()
}

/// The same service's `/v1/reports` address, for reports a tester chooses to
/// send. None when the build has no service address.
#[must_use]
pub fn report_endpoint() -> Option<String> {
    crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT
        .and_then(|events| events.strip_suffix("/v1/events"))
        .map(|base| format!("{base}/v1/reports"))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsentChoice {
    #[default]
    Undecided,
    Declined,
    Granted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentRecord {
    pub schema_version: u32,
    pub privacy_version: u32,
    pub choice: ConsentChoice,
    pub decided_unix_seconds: u64,
}

impl Default for ConsentRecord {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            privacy_version: PRIVACY_VERSION,
            choice: ConsentChoice::Undecided,
            decided_unix_seconds: 0,
        }
    }
}

#[derive(Debug)]
pub struct ConsentRequired;

impl std::fmt::Display for ConsentRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Choose whether to share anonymous summaries, then start Limen.")
    }
}
impl std::error::Error for ConsentRequired {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    CleanExit,
    GameCrash,
    LaunchFailure,
    Hang,
    RendererFailure,
    CompileWorkerCrash,
    OutOfMemory,
    VmFailure,
    /// A stopped VM or interrupted app is not evidence that a game crashed.
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeEvent {
    pub class: Outcome,
    pub elapsed_ms: u64,
    pub evidence: String,
}

/// Aggregate timings, using 32 buckets per power of two (under 3.125% width).
/// No allocation, clock reading, logging, or I/O in `observe()`.
#[derive(Debug, Clone)]
pub struct TimingHistogram {
    buckets: [u64; 1024],
    count: u64,
    total_us: u64,
    maximum_us: u64,
}

impl Default for TimingHistogram {
    fn default() -> Self {
        Self {
            buckets: [0; 1024],
            count: 0,
            total_us: 0,
            maximum_us: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimingSummary {
    pub samples: u64,
    pub total_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub maximum_us: u64,
    /// Reciprocal of the mean duration of the slowest 1%/0.1% of frames.
    /// Only frame-interval users should interpret these as FPS.
    pub one_percent_low_fps: f64,
    pub point_one_percent_low_fps: f64,
    /// Intervals over both 2x the final median and 50 ms.
    pub hitch_count: u64,
}

impl TimingHistogram {
    fn index(us: u64) -> usize {
        let index = if us < 32 {
            us
        } else {
            let us = us.min(u64::from(u32::MAX));
            let power = us.ilog2();
            let base = 1_u64 << power;
            (u64::from(power) * 32 + ((us - base) * 32) / base).min(1023)
        };
        usize::try_from(index).unwrap_or(1023)
    }
    fn representative(index: usize) -> u64 {
        if index < 32 {
            return index as u64;
        }
        let power = index / 32;
        let base = 1_u64 << power;
        base + (base * (index % 32) as u64 / 32) + (base / 64)
    }
    pub fn observe_us(&mut self, us: u64) {
        if us == 0 {
            return;
        }
        let bucket = Self::index(us);
        self.buckets[bucket] = self.buckets[bucket].saturating_add(1);
        self.count = self.count.saturating_add(1);
        self.total_us = self.total_us.saturating_add(us);
        self.maximum_us = self.maximum_us.max(us);
    }
    pub fn observe(&mut self, duration: Duration) {
        self.observe_us(u64::try_from(duration.as_micros()).unwrap_or(u64::MAX));
    }
    pub fn merge(&mut self, other: &Self) {
        for (a, b) in self.buckets.iter_mut().zip(other.buckets) {
            *a = a.saturating_add(b);
        }
        self.count = self.count.saturating_add(other.count);
        self.total_us = self.total_us.saturating_add(other.total_us);
        self.maximum_us = self.maximum_us.max(other.maximum_us);
    }
    /// Reconstruct a bounded cumulative histogram from the guest producer.
    /// Live snapshots use relaxed atomics: bucket/counter totals may describe
    /// adjacent instants. They are summaries, never a synchronization signal.
    pub(crate) fn from_snapshot(buckets: Vec<u64>, total_us: u64, maximum_us: u64) -> Option<Self> {
        let buckets: [u64; 1024] = buckets.try_into().ok()?;
        let count = buckets
            .iter()
            .try_fold(0_u64, |sum, n| sum.checked_add(*n))?;
        if count > 1_000_000_000_000
            || total_us > 1_000_000_000_000_000
            || maximum_us > 604_800_000_000
        {
            return None;
        }
        Some(Self {
            buckets,
            count,
            total_us,
            maximum_us,
        })
    }

    fn percentile(&self, numerator: u64, denominator: u64) -> u64 {
        let rank = self
            .count
            .saturating_mul(numerator)
            .div_ceil(denominator)
            .max(1);
        let mut count = 0_u64;
        for (index, n) in self.buckets.iter().enumerate() {
            count = count.saturating_add(*n);
            if count >= rank {
                return Self::representative(index).min(self.maximum_us);
            }
        }
        self.maximum_us
    }
    #[allow(clippy::cast_precision_loss)] // FPS statistic; sub-ulp error is irrelevant.
    fn slow_fps(&self, divisor: u64) -> f64 {
        let needed = self.count.div_ceil(divisor).max(1);
        let mut remaining = needed;
        let mut total = 0_u128;
        for (index, count) in self.buckets.iter().enumerate().rev() {
            let take = remaining.min(*count);
            total +=
                u128::from(take) * u128::from(Self::representative(index).min(self.maximum_us));
            remaining -= take;
            if remaining == 0 {
                break;
            }
        }
        if total == 0 {
            0.0
        } else {
            1_000_000.0 * needed as f64 / total as f64
        }
    }
    #[must_use]
    pub fn summary(&self) -> Option<TimingSummary> {
        if self.count == 0 {
            return None;
        }
        let median = self.percentile(1, 2);
        let threshold = median.saturating_mul(2).max(50_000);
        Some(TimingSummary {
            samples: self.count,
            total_us: self.total_us,
            p50_us: median,
            p95_us: self.percentile(95, 100),
            p99_us: self.percentile(99, 100),
            maximum_us: self.maximum_us,
            one_percent_low_fps: self.slow_fps(100),
            point_one_percent_low_fps: self.slow_fps(1000),
            hitch_count: self
                .buckets
                .iter()
                .enumerate()
                .filter(|(index, _)| Self::representative(*index) > threshold)
                .map(|(_, count)| count)
                .sum(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameTimeSource {
    VenusQueuePresentCall,
    /// Neptune's queued Unix WSI dispatch, not the game's DXGI call or scanout.
    NeptuneWsiPresentCall,
    /// Reserved for a caller with explicit per-game present identity.
    GamePresent,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Performance {
    /// Per-game producer call intervals, never compositor surface commits.
    pub game_frame_times: Option<TimingSummary>,
    /// Always display this source beside frame timing. API or Unix WSI call
    /// cadence is not swapchain image count or display/scanout cadence.
    pub frame_time_source: Option<FrameTimeSource>,
    pub present_call_durations: Option<TimingSummary>,
    pub present_calls: Option<u64>,
    pub present_successes: Option<u64>,
    pub present_errors: Option<u64>,
    pub present_to_display: Option<TimingSummary>,
    pub frames_presented: Option<u64>,
    pub frames_shown: Option<u64>,
    pub time_to_first_frame_ms: Option<u64>,
    pub pipeline_creations: Option<u64>,
    pub compile_conversion: Option<TimingSummary>,
    pub compile_metal_build: Option<TimingSummary>,
    pub pipeline_cache_hits: Option<u64>,
    pub pipeline_cache_misses: Option<u64>,
    pub msl_fallbacks: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionIdentity {
    pub steam_app_id: Option<u32>,
    /// Local only. Never part of `UploadEvent`.
    pub executable_name: Option<String>,
    pub executable_sha256: Option<String>,
    pub process_role: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSummary {
    pub requested: BTreeMap<String, String>,
    /// Filled only from an observed loader/route report, never copied from `requested`.
    pub actual: BTreeMap<String, String>,
    pub spoofs: BTreeMap<String, String>,
    pub lean: Option<bool>,
    pub graphics_pipeline_library: Option<bool>,
    /// Host-observed stage selections, attributed by renderer worker/thread
    /// and an exact executable name match. None means unobserved, never zero.
    #[serde(default)]
    pub compiler: Option<limen_core::CompileCounts>,
    #[serde(default)]
    /// Requested KK configuration for the VM; path counts above are actual
    /// observations. Other lanes can run in the same VM.
    pub compiler_policy: Option<CompilerPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompilerPolicy {
    pub compiler: limen_core::ShaderCompiler,
    /// Zero selects the driver's automatic CPU budget.
    pub workers: u8,
    pub lean: bool,
    pub maximize_compilation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline_futures: Option<PipelineFuturePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metal_tasks: Option<MetalTaskPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flexible_pipelines: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_workers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_emulation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_emulation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_qos: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_audit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shader_mode: Option<limen_core::BackgroundShaderMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_at_load: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faster_shader_preparation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_draws: Option<limen_core::ColdDrawPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetalTaskPolicy {
    pub asynchronous: bool,
    /// Zero uses the Metal device's advertised count when async is enabled.
    pub inflight: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineFuturePolicy {
    pub enabled: bool,
    pub threads: u8,
    pub promote: bool,
    pub dedupe: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_creation: Option<limen_core::PipelineGuestCreation>,
}

/// Local pacing diagnostics, deliberately absent from `UploadEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WsiObservations {
    pub swapchains_created: u64,
    /// Successful creates with `oldSwapchain != VK_NULL_HANDLE`.
    pub swapchains_replaced: u64,
    pub swapchains_destroyed: u64,
    /// Created minus destroyed, including retired objects not yet destroyed.
    pub live_swapchain_objects: u64,
    pub last_created_present_mode: String,
    pub created_present_modes: BTreeMap<String, u64>,
    /// `VkSwapchainPresentModeInfoKHR` overrides, counted separately from creates.
    pub dynamic_present_modes: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRecord {
    pub schema_version: u32,
    /// An earlier hang/failure can be recorded while the game is still alive.
    #[serde(default)]
    pub finalized: bool,
    pub session_id: String,
    pub started_unix_seconds: u64,
    pub duration_ms: u64,
    pub identity: SessionIdentity,
    pub route: RouteSummary,
    pub versions: BTreeMap<String, String>,
    pub outcomes: Vec<OutcomeEvent>,
    pub windows_exception: Option<String>,
    pub performance: Performance,
    /// Selected stream's WSI diagnostics; raw per-stream files stay local too.
    pub wsi: Option<WsiObservations>,
    /// Missing producers are explicit so dashboards cannot interpret null as zero.
    pub unavailable: Vec<String>,
}

impl SessionRecord {
    #[must_use]
    pub fn primary_outcome(&self) -> Option<Outcome> {
        self.outcomes.first().map(|v| v.class)
    }
    pub fn outcome(&mut self, class: Outcome, elapsed_ms: u64, evidence: &str) {
        if !self.outcomes.iter().any(|v| v.class == class) {
            self.outcomes.push(OutcomeEvent {
                class,
                elapsed_ms,
                evidence: evidence.chars().take(256).collect(),
            });
        }
    }
    /// Strict allowlist: no arbitrary string maps, local IDs, names, paths,
    /// logs or executable hashes can enter automatic network payloads.
    #[must_use]
    pub fn upload_event(&self) -> Option<UploadEvent> {
        let app_id = self
            .identity
            .steam_app_id
            .filter(|id| *id != 0 && *id != 480)?;
        let primary = self.primary_outcome()?;
        Some(UploadEvent {
            schema_version: SCHEMA_VERSION,
            event_id: self.session_id.clone(),
            steam_app_id: app_id,
            duration_seconds: self.duration_ms / 1000,
            outcome: primary,
            outcomes: self.outcomes.iter().map(|v| v.class).collect(),
            app_version: approved_version(self.versions.get("limen")),
            runtime_version: approved_version(self.versions.get("runtime")),
            requested_route: recommendation_route(
                &self.route,
                self.identity.executable_name.as_deref(),
            ),
            actual_route: approved_route(self.route.actual.get("stack")),
            lean: self.route.lean,
            graphics_pipeline_library: self.route.graphics_pipeline_library,
            compiler: self.route.compiler.clone(),
            compiler_policy: self
                .route
                .compiler_policy
                .clone()
                .filter(|p| p.workers <= 16),
            windows_exception: self
                .windows_exception
                .clone()
                .filter(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            performance: {
                let mut performance = self.performance.clone();
                if self.versions.contains_key("first-displayed-frame-observer")
                    && !self.versions.contains_key("first-displayed-frame")
                {
                    performance.time_to_first_frame_ms = None;
                }
                performance
            },
            mac_class: crate::community_insights::mac_class(),
            health: Some(crate::community_insights::SessionHealth {
                limen_failed: self.versions.get("limen-failed").map(|v| v == "true"),
                vm_start_ms: self
                    .versions
                    .get("vm-start-ms")
                    .and_then(|v| v.parse().ok()),
                vm_failed: Some(self.outcomes.iter().any(|o| o.class == Outcome::VmFailure)),
                force_stopped: self.versions.get("force-stopped").map(|v| v == "true"),
                memory_pressure_events: self
                    .versions
                    .get("memory-pressure-events")
                    .and_then(|v| v.parse().ok()),
                out_of_memory_events: self
                    .versions
                    .get("out-of-memory-events")
                    .and_then(|s| s.parse().ok())
                    .or_else(|| {
                        self.outcomes
                            .iter()
                            .any(|o| o.class == Outcome::OutOfMemory)
                            .then_some(1)
                    }),
                shader_wait_us: self
                    .route
                    .compiler
                    .as_ref()
                    .map(|c| c.first_use_waits.values().map(|v| v.total_ns / 1000).sum()),
            }),
            conditions: self
                .versions
                .get("conditions")
                .and_then(|v| serde_json::from_str(v).ok()),
            route_mismatch: route_mismatch(&self.route, self.identity.executable_name.as_deref()),
            setting_changes: self
                .versions
                .get("setting-changes")
                .and_then(|v| serde_json::from_str(v).ok()),
        })
    }
}

fn approved_version(value: Option<&String>) -> Option<String> {
    value
        .filter(|s| {
            s.len() <= 96
                && !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
        })
        .cloned()
}
fn approved_route(value: Option<&String>) -> Option<String> {
    const ROUTES: &[&str] = &[
        "dxmt",
        "dxvk-kosmickrisp",
        "dxvk-moltenvk",
        "vkd3d-proton-kosmickrisp",
        "vkd3d-proton-moltenvk",
        "wine-vkd3d-kosmickrisp",
        "wine-vkd3d-moltenvk",
        "venus-kosmickrisp",
        "venus-moltenvk",
        "wined3d-gl",
        "wined3d-zink-kosmickrisp",
        "wined3d-zink-moltenvk",
        "opengl-zink-kosmickrisp",
        "opengl-zink-moltenvk",
        "opengl-virgl",
        "virgl-cgl",
        "llvmpipe",
        "lavapipe",
        "composed",
    ];
    value.filter(|s| ROUTES.contains(&s.as_str())).cloned()
}

/// Compare a known loader observation with that API's captured launch choice.
fn process_route(route: &RouteSummary, value: &str) -> Option<(&'static str, String, bool)> {
    let (family, tail) = value.split_once('|')?;
    let (device, reason) = tail.split_once('|')?;
    let api = match reason {
        "standalone-d3d8" => "d3d8",
        "standalone-d3d9" => "d3d9",
        "d3d10-selection" => "d3d10",
        "d3d11-selection" => "d3d11",
        "d3d12-dxgi-rule" => "d3d12",
        _ => return None,
    };
    let requested = approved_route(route.requested.get(&format!("api-{api}")))?;
    if family != "dxmt" && !matches!(device, "kosmickrisp" | "moltenvk" | "lavapipe") {
        return None;
    }
    let matches = match family {
        "dxmt" => requested == "dxmt" && device.is_empty(),
        "dxvk" => {
            requested
                == format!(
                    "{}-{device}",
                    if api == "d3d12" {
                        "vkd3d-proton"
                    } else {
                        "dxvk"
                    }
                )
        }
        "wined3d" => {
            requested
                == format!(
                    "{}-{device}",
                    if api == "d3d12" {
                        "wine-vkd3d"
                    } else {
                        "wined3d-zink"
                    }
                )
        }
        _ => return None,
    };
    Some((api, requested, matches))
}

fn route_mismatch(route: &RouteSummary, main: Option<&str>) -> Option<bool> {
    let requested = approved_route(route.requested.get("stack"))?;
    if requested != "composed" {
        return approved_route(route.actual.get("stack"))
            .filter(|a| a != "composed")
            .map(|a| a != requested);
    }
    let mut main_seen = false;
    let mut known = false;
    let mut unknown = false;
    for (key, value) in route
        .actual
        .iter()
        .filter(|(k, _)| k.starts_with("process:"))
    {
        main_seen |= main.is_some_and(|m| key[8..].eq_ignore_ascii_case(m));
        match process_route(route, value) {
            Some((_, _, false)) => return Some(true),
            Some((_, _, true)) => known = true,
            None => unknown = true,
        }
    }
    (known && main_seen && !unknown).then_some(false)
}

/// A composed launch can supply a single requested route only when every
/// observed D3D consumer uses the same API and matches that API's captured
/// launch selection. Mixed APIs, one-launch replacements and missing evidence
/// stay `composed`; never reconstruct old uploads from a guessed actual route.
fn recommendation_route(route: &RouteSummary, main_program: Option<&str>) -> Option<String> {
    let original = approved_route(route.requested.get("stack"));
    if original.as_deref() != Some("composed") {
        return original;
    }
    let mut selected = None;
    let mut selected_api = None;
    let mut saw_main = false;
    for (key, value) in &route.actual {
        if !key.starts_with("process:") {
            continue;
        }
        saw_main |= main_program.is_some_and(|program| key[8..].eq_ignore_ascii_case(program));
        let Some((api, requested, matches)) = process_route(route, value) else {
            return original;
        };
        if !matches
            || selected_api.is_some_and(|previous| previous != api)
            || selected
                .as_ref()
                .is_some_and(|previous| previous != &requested)
        {
            return original;
        }
        selected_api = Some(api);
        selected = Some(requested);
    }
    if saw_main {
        selected.or(original)
    } else {
        original
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadEvent {
    pub schema_version: u32,
    pub event_id: String,
    pub steam_app_id: u32,
    pub duration_seconds: u64,
    pub outcome: Outcome,
    pub outcomes: Vec<Outcome>,
    pub app_version: Option<String>,
    pub runtime_version: Option<String>,
    pub requested_route: Option<String>,
    pub actual_route: Option<String>,
    pub lean: Option<bool>,
    pub graphics_pipeline_library: Option<bool>,
    #[serde(default)]
    pub compiler: Option<limen_core::CompileCounts>,
    #[serde(default)]
    pub compiler_policy: Option<CompilerPolicy>,
    pub windows_exception: Option<String>,
    pub performance: Performance,
    #[serde(default)]
    pub mac_class: Option<crate::community_insights::MacClass>,
    #[serde(default)]
    pub health: Option<crate::community_insights::SessionHealth>,
    #[serde(default)]
    pub conditions: Option<crate::community_insights::Conditions>,
    #[serde(default)]
    pub route_mismatch: Option<bool>,
    #[serde(default)]
    pub setting_changes: Option<crate::community_insights::SettingChanges>,
}

/// A watchdog needs fresh affirmative foreground AND process-alive evidence.
/// Missing heartbeats, background windows and focus changes never imply a hang.
#[derive(Debug, Default)]
pub struct HangWatchdog {
    identity: Option<String>,
    last_sample: Option<Duration>,
    last_frame_at: Option<Duration>,
    frames: u64,
    reported: bool,
}
impl HangWatchdog {
    pub fn observe(
        &mut self,
        identity: &str,
        at: Duration,
        alive: bool,
        foreground: bool,
        frames: u64,
    ) {
        if !alive || !foreground || frames == 0 {
            *self = Self::default();
            return;
        }
        if self.identity.as_deref() != Some(identity)
            || self.last_sample.is_some_and(|previous| at < previous)
            || frames < self.frames
            || self
                .last_sample
                .is_some_and(|previous| at.saturating_sub(previous) > Duration::from_secs(3))
        {
            self.identity = Some(identity.to_owned());
            self.last_frame_at = Some(at);
            self.reported = false;
        } else if frames > self.frames {
            self.last_frame_at = Some(at);
            self.reported = false;
        }
        self.frames = frames;
        self.last_sample = Some(at);
    }
    pub fn poll(&mut self, now: Duration) -> bool {
        let fresh = self
            .last_sample
            .is_some_and(|at| now.saturating_sub(at) <= Duration::from_secs(3));
        let stalled = self
            .last_frame_at
            .is_some_and(|at| now.saturating_sub(at) >= Duration::from_secs(10));
        if fresh && stalled && !self.reported {
            self.reported = true;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn composed_summaries_need_matching_main_loader_and_captured_request() {
        let mut route = RouteSummary {
            requested: BTreeMap::from([
                ("stack".into(), "composed".into()),
                ("api-d3d11".into(), "dxvk-kosmickrisp".into()),
            ]),
            actual: BTreeMap::from([(
                "process:game.exe".into(),
                "dxvk|kosmickrisp|d3d11-selection".into(),
            )]),
            ..Default::default()
        };
        assert_eq!(
            recommendation_route(&route, Some("Game.exe")).as_deref(),
            Some("dxvk-kosmickrisp")
        );
        assert_eq!(
            recommendation_route(&route, Some("launcher.exe")).as_deref(),
            Some("composed")
        );
        assert_eq!(route_mismatch(&route, Some("game.exe")), Some(false));
        route.requested.insert("api-d3d11".into(), "dxmt".into());
        assert_eq!(route_mismatch(&route, Some("game.exe")), Some(true));
        assert_eq!(
            recommendation_route(&route, Some("game.exe")).as_deref(),
            Some("composed")
        );
        route
            .requested
            .insert("api-d3d11".into(), "dxvk-kosmickrisp".into());
        route
            .requested
            .insert("api-d3d12".into(), "vkd3d-proton-kosmickrisp".into());
        route.actual.insert(
            "process:child.exe".into(),
            "dxvk|kosmickrisp|d3d12-dxgi-rule".into(),
        );
        assert_eq!(
            recommendation_route(&route, Some("game.exe")).as_deref(),
            Some("composed")
        );
        assert_eq!(route_mismatch(&route, Some("game.exe")), Some(false));
        route.actual.clear();
        assert_eq!(route_mismatch(&route, Some("game.exe")), None);
        assert_eq!(
            recommendation_route(&route, Some("game.exe")).as_deref(),
            Some("composed")
        );
    }
    /// Every field of an upload, with the words the notice uses for it.
    const NOTICE_FIELDS: &[(&str, &str)] = &[
        ("schema_version", ""),
        ("event_id", "random ID"),
        ("steam_app_id", "Steam ID"),
        ("duration_seconds", "how long it ran"),
        ("outcome", "started, crashed or hung"),
        ("outcomes", "started, crashed or hung"),
        ("windows_exception", "Windows error code"),
        ("performance", "frame rate"),
        ("compiler", "shader preparation counts"),
        ("compiler_policy", "graphics settings"),
        ("requested_route", "graphics settings"),
        ("actual_route", "graphics settings"),
        ("lean", "graphics settings"),
        ("graphics_pipeline_library", "graphics settings"),
        ("app_version", "Limen and runtime versions"),
        ("runtime_version", "Limen and runtime versions"),
        (
            "mac_class",
            "Mac chip family, memory class and macOS major version",
        ),
        ("health", "VM startup time"),
        ("conditions", "coarse display size"),
        ("route_mismatch", "route mismatches"),
        ("setting_changes", "counts of settings changes"),
    ];
    #[test]
    fn privacy_notice_names_every_uploaded_field() {
        // The notice promises the exact list; a new upload field must be
        // added here and to the notice (and PRIVACY_VERSION bumped).
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../services/telemetry/test/fixtures/upload-event-full.json"
        ))
        .unwrap();
        let event: UploadEvent = serde_json::from_value(fixture).unwrap();
        let uploaded = serde_json::to_value(event).unwrap();
        let mut sent: Vec<_> = uploaded.as_object().unwrap().keys().cloned().collect();
        let mut listed: Vec<_> = NOTICE_FIELDS
            .iter()
            .map(|(field, _)| (*field).to_owned())
            .collect();
        sent.sort();
        listed.sort();
        assert_eq!(sent, listed);
        for (field, words) in NOTICE_FIELDS {
            assert!(PRIVACY_NOTICE.contains(words), "{field}: {words}");
        }
    }
    #[test]
    fn privacy_notice_discloses_daily_sender_code() {
        // The service derives a daily sender code from the address; the
        // notice must say so, and the version must ask earlier answers again.
        assert!(PRIVACY_NOTICE.contains("anonymous code that changes every day"));
        const { assert!(PRIVACY_VERSION >= 4) };
    }
    #[test]
    #[allow(clippy::cast_precision_loss)] // Error-bound check over values far below 2^52.
    fn histogram_percentiles_merge_and_slowest_fraction_are_bounded() {
        let mut first = TimingHistogram::default();
        let mut second = TimingHistogram::default();
        for _ in 0..990 {
            first.observe_us(10_000);
        }
        for _ in 0..10 {
            second.observe_us(100_000);
        }
        first.merge(&second);
        let summary = first.summary().unwrap();
        assert_eq!(summary.samples, 1000);
        assert_eq!(summary.total_us, 10_900_000);
        assert!((9800..=10200).contains(&summary.p50_us));
        assert!((9.8..=10.2).contains(&summary.one_percent_low_fps));
        assert_eq!(summary.hitch_count, 10);
        for us in 1..100_000 {
            let estimate = TimingHistogram::representative(TimingHistogram::index(us));
            assert!((estimate.abs_diff(us) as f64) <= (us as f64 * 0.032).max(1.0));
        }
    }
    #[test]
    fn stale_or_background_progress_never_becomes_a_hang() {
        let mut watch = HangWatchdog::default();
        watch.observe("game", Duration::ZERO, true, true, 10);
        assert!(!watch.poll(Duration::from_secs(20)));
        watch.observe("game", Duration::from_secs(20), true, true, 10);
        assert!(!watch.poll(Duration::from_secs(20)));
        for second in 21..=30 {
            watch.observe("game", Duration::from_secs(second), true, true, 10);
        }
        assert!(watch.poll(Duration::from_secs(30)));
        assert!(!watch.poll(Duration::from_secs(31)));
        watch.observe("game", Duration::from_secs(32), true, true, 11);
        assert!(!watch.poll(Duration::from_secs(32)));
        watch.observe("game", Duration::from_secs(40), true, false, 11);
        assert!(!watch.poll(Duration::from_secs(40)));
        watch.observe("other", Duration::from_secs(41), true, true, 1);
        assert!(!watch.poll(Duration::from_secs(41)));
    }

    #[test]
    fn watchdog_does_not_call_loading_or_clock_regression_a_hang() {
        let mut watch = HangWatchdog::default();
        for second in 0..30 {
            watch.observe("game", Duration::from_secs(second), true, true, 0);
            assert!(!watch.poll(Duration::from_secs(second)));
        }
        watch.observe("game", Duration::from_secs(30), true, true, 10);
        watch.observe("game", Duration::from_secs(20), true, true, 10);
        assert!(!watch.poll(Duration::from_secs(20)));
        watch.observe("game", Duration::from_secs(21), false, true, 10);
        assert!(!watch.poll(Duration::from_secs(21)));
    }
}
