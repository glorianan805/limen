//! Guest-observed display mode and focused root-surface buffer submissions.
//! Desktop repaints and app submissions deliberately have separate clocks.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestDisplayReport {
    pub compositor_pid: u32,
    pub sample_ms: u64,
    pub width: u32,
    pub height: u32,
    pub refresh_millihz: u32,
    #[serde(default)]
    pub flip_pacing: bool,
    pub focus_generation: u64,
    pub app_name: String,
    pub buffer_commits: u64,
}

impl GuestDisplayReport {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.compositor_pid > 0
            && self.width > 0
            && self.height > 0
            && self.width <= 16_384
            && self.height <= 16_384
            && self.refresh_millihz > 0
            && self.refresh_millihz <= 1_000_000
            && self.app_name.len() <= 512
            && !self.app_name.chars().any(char::is_control)
    }
}

/// A short-lived observation, reset when the compositor or focus changes.
/// Repeated reads of one sample never keep dead telemetry alive.
#[derive(Debug, Default)]
pub struct DisplayTelemetry {
    report: Option<GuestDisplayReport>,
    received: Option<Instant>,
    app_fps: Option<f64>,
}

impl DisplayTelemetry {
    /// Require a new compositor sample after a host mode request. Keep the
    /// previous identity so re-reading an old report cannot confirm the change.
    pub fn invalidate(&mut self) {
        self.received = None;
        self.app_fps = None;
    }

    pub fn update(&mut self, report: GuestDisplayReport, now: Instant) {
        if !report.is_valid() {
            return;
        }
        if self.report.as_ref().is_some_and(|old| {
            old.compositor_pid == report.compositor_pid && old.sample_ms == report.sample_ms
        }) {
            return;
        }
        self.app_fps = self.report.as_ref().and_then(|old| {
            if old.compositor_pid != report.compositor_pid
                || old.focus_generation != report.focus_generation
                || old.app_name != report.app_name
                || report.app_name.is_empty()
            {
                return None;
            }
            let elapsed = report.sample_ms.checked_sub(old.sample_ms)?;
            let frames = report.buffer_commits.checked_sub(old.buffer_commits)?;
            if !(100..=2000).contains(&elapsed) {
                return None;
            }
            Some(
                f64::from(u32::try_from(frames).ok()?) * 1000.0
                    / f64::from(u32::try_from(elapsed).ok()?),
            )
        });
        self.report = Some(report);
        self.received = Some(now);
    }

    fn fresh_report(&self, now: Instant) -> Option<&GuestDisplayReport> {
        self.received.filter(|received| {
            now.saturating_duration_since(*received) <= Duration::from_secs(2)
        })?;
        self.report.as_ref()
    }

    #[must_use]
    pub fn rate_warning(&self, requested_hz: u16, now: Instant) -> Option<String> {
        let Some(report) = self.fresh_report(now) else {
            return Some(format!(
                "Guest refresh unavailable (requested {requested_hz} Hz)"
            ));
        };
        if report
            .refresh_millihz
            .abs_diff(u32::from(requested_hz) * 1000)
            > 100
        {
            return Some(format!(
                "Guest {:.2} Hz; requested {requested_hz} Hz",
                f64::from(report.refresh_millihz) / 1000.0
            ));
        }
        if !report.flip_pacing {
            return Some(format!(
                "Guest {requested_hz} Hz; page-flip pacing unavailable"
            ));
        }
        None
    }

    /// The same check as [`Self::rate_warning`], worded for a status notice.
    #[must_use]
    pub fn rate_notice(&self, requested_hz: u16, now: Instant) -> Option<String> {
        let Some(report) = self.fresh_report(now) else {
            return Some(format!(
                "Limen couldn’t confirm the {requested_hz} Hz refresh rate."
            ));
        };
        if report
            .refresh_millihz
            .abs_diff(u32::from(requested_hz) * 1000)
            > 100
        {
            return Some(format!(
                "The display is running at {:.0} Hz instead of {requested_hz} Hz.",
                f64::from(report.refresh_millihz) / 1000.0
            ));
        }
        if !report.flip_pacing {
            return Some(format!(
                "The display is at {requested_hz} Hz, but motion may not be perfectly smooth."
            ));
        }
        None
    }

    #[must_use]
    pub fn overlay_text(&self, requested_hz: u16, now: Instant) -> String {
        let rate = self.rate_warning(requested_hz, now).unwrap_or_else(|| {
            format!("Guest {requested_hz} Hz · presenter target {requested_hz} Hz")
        });
        let app = match self.fresh_report(now) {
            Some(report) if !report.app_name.is_empty() => {
                let fps = self
                    .app_fps
                    .map_or_else(|| "sampling…".into(), |fps| format!("{fps:.1} surface fps"));
                let name: String = report.app_name.chars().take(36).collect();
                let suffix = if report.app_name.chars().count() > 36 {
                    "…"
                } else {
                    ""
                };
                format!("App: {name}{suffix} · {fps}")
            }
            Some(_) => "App: no focused window".into(),
            None => "App: unavailable (guest telemetry missing)".into(),
        };
        format!("{app}\n{rate}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn report(frames: u64, ms: u64) -> GuestDisplayReport {
        GuestDisplayReport {
            compositor_pid: 40,
            sample_ms: ms,
            width: 1280,
            height: 720,
            refresh_millihz: 30_000,
            flip_pacing: true,
            focus_generation: 1,
            app_name: "GTA IV".into(),
            buffer_commits: frames,
        }
    }
    #[test]
    fn rate_change_needs_a_new_compositor_sample() {
        let now = Instant::now();
        let mut state = DisplayTelemetry::default();
        state.update(report(1, 500), now);
        assert!(state.rate_warning(30, now).is_none());
        state.invalidate();
        state.update(report(1, 500), now);
        assert!(state.rate_warning(30, now).unwrap().contains("unavailable"));
        assert!(
            state
                .rate_notice(30, now)
                .unwrap()
                .contains("couldn’t confirm")
        );
        state.update(report(2, 1000), now);
        assert!(state.rate_warning(30, now).is_none());
    }

    #[test]
    fn app_counts_are_independent_of_desktop_and_expire_when_stale() {
        let mut state = DisplayTelemetry::default();
        let now = Instant::now();
        state.update(report(0, 500), now);
        state.update(report(7, 1500), now);
        assert!(
            state
                .overlay_text(30, now)
                .contains("GTA IV · 7.0 surface fps")
        );
        state.update(report(7, 2000), now);
        assert!(state.overlay_text(30, now).contains("0.0 surface fps"));
        state.update(report(7, 2000), now + Duration::from_secs(3));
        assert!(
            state
                .overlay_text(30, now + Duration::from_secs(3))
                .contains("unavailable")
        );
    }
    #[test]
    fn focus_restart_counter_reset_and_rate_mismatch_are_visible() {
        let now = Instant::now();
        let mut state = DisplayTelemetry::default();
        state.update(report(40, 500), now);
        let mut next = report(90, 1000);
        next.focus_generation = 2;
        next.app_name = "Terminal".into();
        state.update(next, now);
        assert!(state.overlay_text(120, now).contains("Terminal · sampling"));
        assert!(
            state
                .rate_warning(120, now)
                .unwrap()
                .contains("Guest 30.00")
        );
        state.update(report(1, 1500), now);
        assert!(state.overlay_text(30, now).contains("sampling"));
        let mut next = report(1, 500);
        next.compositor_pid = 41;
        next.flip_pacing = false;
        state.update(next, now);
        assert!(
            state
                .rate_warning(30, now)
                .unwrap()
                .contains("pacing unavailable")
        );
    }
}
