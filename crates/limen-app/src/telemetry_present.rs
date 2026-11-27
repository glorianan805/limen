//! Bounded cumulative Venus API / Neptune WSI call snapshots, separate from scanout.
use crate::telemetry::{
    FrameTimeSource, HangWatchdog, Performance, TimingHistogram, WsiObservations,
};
use crate::telemetry_store::valid_id;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Histogram {
    bins: Vec<u64>,
    total_us: u64,
    maximum_us: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsiSnapshot {
    swapchains_created: u64,
    swapchains_replaced: u64,
    swapchains_destroyed: u64,
    last_created_present_mode: u8,
    created_present_modes: [u64; 8],
    dynamic_present_modes: [u64; 8],
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresentSnapshot {
    schema_version: u32,
    producer: String,
    pub session_id: String,
    pid: u32,
    device: u64,
    sequence: u64,
    sample_monotonic_ns: u64,
    completed: bool,
    app_name: String,
    present_calls: u64,
    present_successes: u64,
    present_errors: u64,
    first_present_ns: u64,
    last_present_ns: u64,
    intervals: Histogram,
    durations: Histogram,
    wsi: Option<WsiSnapshot>,
}

#[derive(Debug)]
struct Stream {
    snapshot: PresentSnapshot,
    intervals: TimingHistogram,
    durations: TimingHistogram,
    received: Duration,
}

#[derive(Debug, Default)]
pub(crate) struct PresentStreams {
    streams: BTreeMap<String, Stream>,
    selected: Option<String>,
    // A stream once matched to the focused game stays chosen over helpers
    // (launchers, overlays) that keep presenting after the game stops.
    focused_choice: Option<String>,
    watchdog_sequence: Option<(String, u64)>,
}

/// Match the producer's bounded basename to labwc's focused app identity only.
/// Titles and substring matches would misattribute launchers or other windows.
fn same_app(a: &str, b: &str) -> bool {
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

impl PresentStreams {
    pub fn matches_app(&self, name: &str) -> bool {
        self.streams
            .values()
            .any(|stream| same_app(&stream.snapshot.app_name, name))
    }

    pub fn wsi(&self) -> Option<WsiObservations> {
        const MODES: [&str; 8] = [
            "immediate",
            "mailbox",
            "fifo",
            "fifo-relaxed",
            "shared-demand",
            "shared-continuous",
            "fifo-latest-ready",
            "other",
        ];
        let source = self
            .streams
            .get(self.selected.as_ref()?)?
            .snapshot
            .wsi
            .as_ref()?;
        let convert = |counts: [u64; 8]| {
            MODES
                .iter()
                .zip(counts)
                .filter(|(_, n)| *n > 0)
                .map(|(name, count)| ((*name).to_owned(), count))
                .collect()
        };
        Some(WsiObservations {
            swapchains_created: source.swapchains_created,
            swapchains_replaced: source.swapchains_replaced,
            swapchains_destroyed: source.swapchains_destroyed,
            live_swapchain_objects: source
                .swapchains_created
                .saturating_sub(source.swapchains_destroyed),
            last_created_present_mode: MODES[usize::from(source.last_created_present_mode.min(7))]
                .into(),
            created_present_modes: convert(source.created_present_modes),
            dynamic_present_modes: convert(source.dynamic_present_modes),
        })
    }

    pub fn first_present_ms(&self, started_ns: Option<u64>) -> Option<u64> {
        let first = self
            .streams
            .get(self.selected.as_ref()?)?
            .snapshot
            .first_present_ns;
        let elapsed = first.checked_sub(started_ns?)?;
        (first > 0 && elapsed <= 2_678_400_000_000_000).then_some(elapsed / 1_000_000)
    }

    pub fn observe(
        &mut self,
        name: &str,
        mut snapshot: PresentSnapshot,
        now: Duration,
    ) -> Result<()> {
        let namespace = match snapshot.producer.as_str() {
            "venus-queue-present-call" => "",
            "neptune-wsi-present-call" => {
                // Unix WSI does not observe a PE application basename or Vulkan
                // modes. Never accept an inherited/guessed foreground identity.
                ensure!(
                    snapshot.app_name.is_empty() && snapshot.wsi.is_none(),
                    "unsupported Neptune metadata"
                );
                ".npt"
            }
            _ => anyhow::bail!("unsupported present producer"),
        };
        ensure!(
            snapshot.schema_version == 1
                && valid_id(&snapshot.session_id)
                && snapshot.pid > 0
                && snapshot.device < 16
                && name
                    == format!(
                        "{}.{}{namespace}.{}.present.json",
                        snapshot.session_id, snapshot.pid, snapshot.device
                    ),
            "invalid present stream identity"
        );
        ensure!(
            snapshot.app_name.len() <= 256
                && snapshot
                    .app_name
                    .bytes()
                    .all(|b| b.is_ascii_graphic() || b == b' ')
                && !snapshot.app_name.contains(['/', '\\']),
            "invalid present application name"
        );
        ensure!(
            snapshot.sequence > 0
                && snapshot.sequence <= 1_000_000_000
                && snapshot.present_calls <= 1_000_000_000_000
                && snapshot.present_successes <= 1_000_000_000_000
                && snapshot.present_errors <= 1_000_000_000_000
                && snapshot.first_present_ns <= snapshot.last_present_ns
                && snapshot.last_present_ns <= snapshot.sample_monotonic_ns,
            "invalid present counters"
        );
        if let Some(previous) = self.streams.get(name) {
            // A repeated snapshot is not a fresh heartbeat. Reject regression.
            if snapshot.sequence == previous.snapshot.sequence {
                return Ok(());
            }
            ensure!(
                snapshot.sequence > previous.snapshot.sequence
                    && (snapshot.sample_monotonic_ns > previous.snapshot.sample_monotonic_ns
                        || (snapshot.completed
                            && !previous.snapshot.completed
                            && snapshot.sample_monotonic_ns
                                == previous.snapshot.sample_monotonic_ns))
                    && (!previous.snapshot.completed || snapshot.completed)
                    && snapshot.present_calls >= previous.snapshot.present_calls
                    && snapshot.present_successes >= previous.snapshot.present_successes
                    && snapshot.present_errors >= previous.snapshot.present_errors,
                "present stream regressed"
            );
        } else {
            ensure!(
                self.streams.len() < 16,
                "too many present streams for one launch"
            );
        }
        let intervals = TimingHistogram::from_snapshot(
            std::mem::take(&mut snapshot.intervals.bins),
            snapshot.intervals.total_us,
            snapshot.intervals.maximum_us,
        )
        .ok_or_else(|| anyhow::anyhow!("invalid present interval histogram"))?;
        let durations = TimingHistogram::from_snapshot(
            std::mem::take(&mut snapshot.durations.bins),
            snapshot.durations.total_us,
            snapshot.durations.maximum_us,
        )
        .ok_or_else(|| anyhow::anyhow!("invalid present duration histogram"))?;
        self.streams.insert(
            name.to_owned(),
            Stream {
                snapshot,
                intervals,
                durations,
                received: now,
            },
        );
        Ok(())
    }

    pub fn apply(
        &mut self,
        performance: &mut Performance,
        unavailable: &mut Vec<String>,
        watchdog: &mut HangWatchdog,
        now: Duration,
        foreground: Option<&str>,
    ) {
        let presenting = self
            .streams
            .iter()
            .filter(|(_, stream)| stream.snapshot.present_calls > 0)
            .collect::<Vec<_>>();
        let focused = presenting
            .iter()
            .filter(|(_, stream)| {
                foreground.is_some_and(|app| same_app(app, &stream.snapshot.app_name))
            })
            .copied()
            .collect::<Vec<_>>();
        let live = presenting
            .iter()
            .filter(|(_, stream)| {
                !stream.snapshot.completed
                    && now.saturating_sub(stream.received) <= Duration::from_secs(3)
            })
            .copied()
            .collect::<Vec<_>>();
        if focused.len() == 1 {
            self.focused_choice = Some(focused[0].0.clone());
        }
        let kept = self
            .focused_choice
            .as_ref()
            .filter(|name| presenting.iter().any(|(candidate, _)| candidate == name));
        let choice = if focused.len() == 1 {
            Some(focused[0].0.clone())
        } else if let Some(name) = kept {
            Some(name.clone())
        } else if live.len() == 1 {
            Some(live[0].0.clone())
        } else if presenting.len() == 1 {
            Some(presenting[0].0.clone())
        } else if live.is_empty() {
            // Preserve a previously unambiguous game when all devices finish.
            self.selected.clone()
        } else {
            None
        };
        let Some(name) = choice else {
            self.selected = None;
            self.watchdog_sequence = None;
            if presenting.len() > 1 {
                performance.frame_time_source = None;
                performance.game_frame_times = None;
                performance.present_call_durations = None;
                performance.present_calls = None;
                performance.present_successes = None;
                performance.present_errors = None;
                if !unavailable.iter().any(|v| v == "ambiguous present streams") {
                    unavailable.push("ambiguous present streams".into());
                }
            }
            *watchdog = HangWatchdog::default();
            return;
        };
        let Some(stream) = self.streams.get(&name) else {
            return;
        };
        let snapshot = &stream.snapshot;
        self.selected = Some(name.clone());
        performance.frame_time_source = Some(match snapshot.producer.as_str() {
            "neptune-wsi-present-call" => FrameTimeSource::NeptuneWsiPresentCall,
            _ => FrameTimeSource::VenusQueuePresentCall, // validated during observe
        });
        unavailable.retain(|v| v != "Neptune foreground identity");
        if performance.frame_time_source == Some(FrameTimeSource::NeptuneWsiPresentCall) {
            unavailable.push("Neptune foreground identity".into());
        }
        performance.game_frame_times = stream.intervals.summary();
        performance.present_call_durations = stream.durations.summary();
        performance.present_calls = Some(snapshot.present_calls);
        performance.present_successes = Some(snapshot.present_successes);
        performance.present_errors = Some(snapshot.present_errors);
        // A call may contain multiple swapchains. Calls/successes are not image
        // counts, and none of these counters establish a displayed frame.
        performance.frames_presented = None;
        // Host presentation separately records whether this launch reached
        // a displayed drawable. Present-call snapshots cannot overwrite it.
        unavailable.retain(|v| v != "game-present producer" && v != "ambiguous present streams");
        let foreground = foreground.is_some_and(|app| same_app(app, &snapshot.app_name));
        let alive =
            !snapshot.completed && now.saturating_sub(stream.received) <= Duration::from_secs(3);
        if !foreground || !alive {
            *watchdog = HangWatchdog::default();
            self.watchdog_sequence = None;
        } else if self.watchdog_sequence.as_ref() != Some(&(name.clone(), snapshot.sequence)) {
            watchdog.observe(&name, stream.received, true, true, snapshot.present_calls);
            self.watchdog_sequence = Some((name, snapshot.sequence));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_exit_completion_keeps_last_sample_and_does_not_revive() {
        let id = "0123456789abcdef0123456789abcdef";
        let name = format!("{id}.42.0.present.json");
        let mut streams = PresentStreams::default();
        let mut live = snapshot(id, 42, 100, 1);
        live.app_name = "PathOfExileSteam.exe".into();
        streams
            .observe(&name, live, Duration::from_secs(2))
            .unwrap();
        let mut final_sample = snapshot(id, 42, 100, 1);
        final_sample.app_name = "PathOfExileSteam.exe".into();
        final_sample.sequence = 2;
        final_sample.completed = true;
        streams
            .observe(&name, final_sample, Duration::from_secs(4))
            .unwrap();
        assert!(streams.streams[&name].snapshot.completed);
        assert_eq!(streams.streams[&name].snapshot.present_calls, 100);
        let mut revival = snapshot(id, 42, 100, 3);
        revival.app_name = "PathOfExileSteam.exe".into();
        assert!(
            streams
                .observe(&name, revival, Duration::from_secs(6))
                .is_err()
        );
    }
    fn snapshot(id: &str, pid: u32, calls: u64, sequence: u64) -> PresentSnapshot {
        let mut bins = vec![0_u64; 1024];
        bins[13 * 32 + 7] = calls.saturating_sub(1); // 9984..10239 us
        serde_json::from_value(serde_json::json!({
            "schema_version":1, "producer":"venus-queue-present-call",
            "session_id":id, "pid":pid, "device":0, "sequence":sequence,
            "sample_monotonic_ns":(sequence + 1) * 2_000_000_000_u64,
            "completed":false,"app_name":"Warframe.exe","present_calls":calls,
            "present_successes":calls,"present_errors":0,
            "first_present_ns":1,"last_present_ns":calls * 10_000_000,
            "intervals":{"bins":bins,"total_us":calls.saturating_sub(1)*10_000,"maximum_us":10_000},
            "durations":{"bins":vec![0_u64;1024],"total_us":0,"maximum_us":0}
        }))
        .unwrap()
    }
    #[test]
    fn cumulative_samples_do_not_double_count_or_claim_displayed_frames() {
        let id = "0123456789abcdef0123456789abcdef";
        let name = format!("{id}.42.0.present.json");
        let mut streams = PresentStreams::default();
        let mut performance = Performance::default();
        let mut unavailable = vec![
            "game-present producer".into(),
            "displayed-frame producer".into(),
        ];
        let mut watchdog = HangWatchdog::default();
        for second in (0..=12).step_by(2) {
            streams
                .observe(
                    &name,
                    snapshot(id, 42, 100, second / 2 + 1),
                    Duration::from_secs(second),
                )
                .unwrap();
            streams.apply(
                &mut performance,
                &mut unavailable,
                &mut watchdog,
                Duration::from_secs(second),
                Some("Warframe.exe"),
            );
        }
        assert_eq!(performance.present_calls, Some(100));
        assert_eq!(performance.game_frame_times.as_ref().unwrap().samples, 99);
        assert_eq!(
            performance.frame_time_source,
            Some(FrameTimeSource::VenusQueuePresentCall)
        );
        assert_eq!(performance.frames_shown, None);
        assert_eq!(performance.frames_presented, None);
        assert!(watchdog.poll(Duration::from_secs(12)));
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::from_secs(20),
            Some("Warframe.exe"),
        );
        assert!(!watchdog.poll(Duration::from_secs(20)));
        assert!(unavailable.contains(&"displayed-frame producer".into()));
        assert!(
            streams
                .observe(&name, snapshot(id, 42, 99, 9), Duration::from_secs(22))
                .is_err()
        );
    }
    #[test]
    fn neptune_uses_a_distinct_namespace_and_cannot_claim_foreground_or_display() {
        let id = "0123456789abcdef0123456789abcdef";
        let name = format!("{id}.42.npt.0.present.json");
        let mut streams = PresentStreams::default();
        let mut performance = Performance::default();
        let mut unavailable = vec![
            "game-present producer".into(),
            "displayed-frame producer".into(),
        ];
        let mut watchdog = HangWatchdog::default();
        for second in (0..=12).step_by(2) {
            let mut sample = snapshot(id, 42, 100, second / 2 + 1);
            sample.producer = "neptune-wsi-present-call".into();
            sample.app_name.clear();
            streams
                .observe(&name, sample, Duration::from_secs(second))
                .unwrap();
            streams.apply(
                &mut performance,
                &mut unavailable,
                &mut watchdog,
                Duration::from_secs(second),
                Some("Warframe.exe"),
            );
        }
        assert_eq!(
            performance.frame_time_source,
            Some(FrameTimeSource::NeptuneWsiPresentCall)
        );
        assert_eq!(performance.present_calls, Some(100));
        assert_eq!(performance.game_frame_times.as_ref().unwrap().samples, 99);
        assert!(performance.frames_shown.is_none() && performance.frames_presented.is_none());
        assert!(
            performance.present_to_display.is_none() && performance.pipeline_creations.is_none()
        );
        assert!(
            performance.compile_metal_build.is_none() && performance.pipeline_cache_hits.is_none()
        );
        assert!(streams.wsi().is_none());
        assert!(!watchdog.poll(Duration::from_secs(12)));
        assert!(unavailable.contains(&"Neptune foreground identity".into()));
        assert!(unavailable.contains(&"displayed-frame producer".into()));

        let mut masquerading = snapshot(id, 42, 101, 8);
        masquerading.producer = "neptune-wsi-present-call".into();
        // An inherited launcher's name is not evidence about its descendants.
        assert!(
            streams
                .observe(&name, masquerading, Duration::from_secs(14))
                .is_err()
        );
        let mut wrong_name = snapshot(id, 42, 101, 8);
        wrong_name.producer = "neptune-wsi-present-call".into();
        wrong_name.app_name.clear();
        assert!(
            streams
                .observe(
                    &format!("{id}.42.0.present.json"),
                    wrong_name,
                    Duration::from_secs(14)
                )
                .is_err()
        );
        let mut unknown = snapshot(id, 42, 101, 8);
        unknown.producer = "desktop-surface-commit".into();
        assert!(
            streams
                .observe(&name, unknown, Duration::from_secs(14))
                .is_err()
        );
    }

    #[test]
    fn venus_and_neptune_in_one_process_are_never_merged() {
        let id = "0123456789abcdef0123456789abcdef";
        let mut streams = PresentStreams::default();
        streams
            .observe(
                &format!("{id}.42.0.present.json"),
                snapshot(id, 42, 100, 1),
                Duration::ZERO,
            )
            .unwrap();
        let mut sample = snapshot(id, 42, 200, 1);
        sample.producer = "neptune-wsi-present-call".into();
        sample.app_name.clear();
        streams
            .observe(
                &format!("{id}.42.npt.0.present.json"),
                sample,
                Duration::ZERO,
            )
            .unwrap();
        let mut performance = Performance::default();
        let mut unavailable = Vec::new();
        let mut watchdog = HangWatchdog::default();
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::ZERO,
            None,
        );
        assert!(performance.present_calls.is_none());
        assert!(unavailable.contains(&"ambiguous present streams".into()));
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::ZERO,
            Some("Warframe.exe"),
        );
        assert_eq!(
            performance.frame_time_source,
            Some(FrameTimeSource::VenusQueuePresentCall)
        );
        assert_eq!(performance.present_calls, Some(100)); // never 300
    }

    #[test]
    fn focused_game_is_kept_when_only_a_helper_keeps_presenting() {
        let id = "0123456789abcdef0123456789abcdef";
        let mut streams = PresentStreams::default();
        let mut helper = snapshot(id, 41, 10, 1);
        helper.app_name = "SocialClubHelper.exe".into();
        let helper_name = format!("{id}.41.0.present.json");
        let game_name = format!("{id}.42.0.present.json");
        streams
            .observe(&helper_name, helper, Duration::ZERO)
            .unwrap();
        streams
            .observe(&game_name, snapshot(id, 42, 100, 1), Duration::ZERO)
            .unwrap();
        let mut performance = Performance::default();
        let mut unavailable = Vec::new();
        let mut watchdog = HangWatchdog::default();
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::ZERO,
            Some("Warframe.exe"),
        );
        assert_eq!(performance.present_calls, Some(100));
        // The game exits; its overlay keeps presenting and takes focus.
        let mut game = snapshot(id, 42, 100, 2);
        game.completed = true;
        streams
            .observe(&game_name, game, Duration::from_secs(10))
            .unwrap();
        let mut helper = snapshot(id, 41, 20, 2);
        helper.app_name = "SocialClubHelper.exe".into();
        streams
            .observe(&helper_name, helper, Duration::from_secs(10))
            .unwrap();
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::from_secs(10),
            Some("steamwebhelper"),
        );
        assert_eq!(performance.present_calls, Some(100));
    }

    #[test]
    fn multiple_live_processes_require_an_exact_foreground_match() {
        let id = "0123456789abcdef0123456789abcdef";
        let mut streams = PresentStreams::default();
        let mut launcher = snapshot(id, 41, 10, 1);
        launcher.app_name = "Launcher.exe".into();
        streams
            .observe(&format!("{id}.41.0.present.json"), launcher, Duration::ZERO)
            .unwrap();
        streams
            .observe(
                &format!("{id}.42.0.present.json"),
                snapshot(id, 42, 100, 1),
                Duration::ZERO,
            )
            .unwrap();
        let mut performance = Performance::default();
        let mut unavailable = Vec::new();
        let mut watchdog = HangWatchdog::default();
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::ZERO,
            None,
        );
        assert_eq!(performance.present_calls, None);
        assert!(unavailable.contains(&"ambiguous present streams".into()));
        streams.apply(
            &mut performance,
            &mut unavailable,
            &mut watchdog,
            Duration::ZERO,
            Some("warframe.exe"),
        );
        assert_eq!(performance.present_calls, Some(100));
        let mut invalid = snapshot(id, 42, 100, 2);
        invalid.intervals.bins = vec![0; 1023];
        assert!(
            streams
                .observe(
                    &format!("{id}.42.0.present.json"),
                    invalid,
                    Duration::from_secs(2)
                )
                .is_err()
        );
        assert!(
            streams
                .observe(
                    &format!("{id}.99.0.present.json"),
                    snapshot(id, 42, 100, 2),
                    Duration::from_secs(2)
                )
                .is_err()
        );
    }
}
