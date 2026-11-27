//! Guest-only toolbar control state. A requested value is not an acknowledgement.

use limen_protocol::{GuestControl, GuestControlResult, GuestControlsReport, WindowRequest};
use std::time::{Duration, Instant};

const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
struct Pending {
    request_id: u64,
    value: u8,
    started: Instant,
}

#[derive(Debug, Default)]
struct Slot {
    pending: Option<Pending>,
    message: Option<String>,
    failed: bool,
}

#[derive(Debug, Default)]
pub struct GuestControlsModel {
    sequence: u64,
    slots: [Slot; 2],
}

#[derive(Debug, PartialEq, Eq)]
pub struct GuestControlView {
    pub value: Option<u8>,
    pub enabled: bool,
    pub message: String,
}

const fn index(control: GuestControl) -> usize {
    match control {
        GuestControl::Volume => 0,
        GuestControl::Brightness => 1,
    }
}

const fn name(control: GuestControl) -> &'static str {
    match control {
        GuestControl::Volume => "volume",
        GuestControl::Brightness => "brightness",
    }
}

const fn title(control: GuestControl) -> &'static str {
    match control {
        GuestControl::Volume => "Volume",
        GuestControl::Brightness => "Brightness",
    }
}

fn observed(report: &GuestControlsReport, control: GuestControl) -> Option<u8> {
    report.sample_age_ms.filter(|age| *age <= 3000)?;
    match control {
        GuestControl::Volume => report.volume,
        GuestControl::Brightness => report.brightness,
    }
    .filter(|value| control.accepts(*value))
}

impl GuestControlsModel {
    /// Start one change only when that guest service has a valid current value.
    ///
    /// # Errors
    /// Rejects unsupported services, invalid values and another pending change.
    pub fn begin(
        &mut self,
        control: GuestControl,
        value: u8,
        report: Option<&GuestControlsReport>,
        now: Instant,
    ) -> Result<WindowRequest, String> {
        if !control.accepts(value) {
            return Err(format!("That {} level isn’t valid.", name(control)));
        }
        if report
            .and_then(|report| observed(report, control))
            .is_none()
        {
            return Err(format!(
                "{} control isn’t available right now.",
                title(control)
            ));
        }
        let slot = &mut self.slots[index(control)];
        if slot.pending.is_some() {
            return Err(format!(
                "Wait for the current {} change to finish.",
                name(control)
            ));
        }
        let previous = report
            .into_iter()
            .flat_map(|report| &report.results)
            .map(|result| result.request_id)
            .max()
            .unwrap_or(0);
        self.sequence = self.sequence.max(previous).wrapping_add(1).max(1);
        slot.pending = Some(Pending {
            request_id: self.sequence,
            value,
            started: now,
        });
        slot.message = None;
        slot.failed = false;
        Ok(WindowRequest::SetGuestControl {
            control,
            value,
            request_id: self.sequence,
        })
    }

    /// Consume only the completion for this control's current request.
    pub fn observe(&mut self, report: Option<&GuestControlsReport>, now: Instant) {
        for control in [GuestControl::Volume, GuestControl::Brightness] {
            let slot = &mut self.slots[index(control)];
            let Some(pending) = &slot.pending else {
                continue;
            };
            let result = report.and_then(|report| {
                report.results.iter().find(|result| {
                    result.control == control
                        && result.request_id == pending.request_id
                        && result.value == pending.value
                })
            });
            if let Some(result) = result {
                slot.message = Some(result_message(result));
                slot.failed = result.error;
                slot.pending = None;
            } else if now.saturating_duration_since(pending.started) >= REPLY_TIMEOUT {
                slot.failed = true;
                slot.message = Some(format!(
                    "No reply for the {} change. Check it on the Limen desktop, then try again.",
                    name(control)
                ));
                slot.pending = None;
            }
        }
    }

    /// Keep a transport error visible without claiming the guest applied a value.
    pub fn failed(&mut self, control: GuestControl, message: &str) {
        let slot = &mut self.slots[index(control)];
        slot.pending = None;
        slot.message = Some(format!("Couldn’t change {}: {message}", name(control)));
        slot.failed = true;
    }

    #[must_use]
    pub fn view(
        &self,
        control: GuestControl,
        report: Option<&GuestControlsReport>,
    ) -> GuestControlView {
        let slot = &self.slots[index(control)];
        let current = report.and_then(|report| observed(report, control));
        let message = if report.is_none() {
            "Start Limen to adjust volume and brightness.".into()
        } else if let Some(pending) = &slot.pending {
            format!("Applying {}%…", pending.value)
        } else if let Some(message) = &slot.message
            && (slot.failed || current.is_some())
        {
            message.clone()
        } else if current.is_none() {
            if report.is_some_and(|report| report.sample_age_ms.is_none_or(|age| age > 3000)) {
                format!("Checking the current {}…", name(control))
            } else {
                match control {
                    GuestControl::Volume => {
                        "Sound isn’t available. Check sound on the Limen desktop.".into()
                    }
                    GuestControl::Brightness => {
                        "Brightness isn’t available. Use Quick Settings on the Limen desktop."
                            .into()
                    }
                }
            }
        } else {
            match control {
                GuestControl::Volume => "Changes Limen’s volume, not your Mac’s".into(),
                GuestControl::Brightness => "Dims Limen’s display, not your Mac’s".into(),
            }
        };
        GuestControlView {
            value: slot
                .pending
                .as_ref()
                .map(|pending| pending.value)
                .or(current),
            enabled: current.is_some() && slot.pending.is_none(),
            message,
        }
    }
}

fn result_message(result: &GuestControlResult) -> String {
    if result.error {
        format!(
            "Couldn’t change {}: {}",
            name(result.control),
            result.message
        )
    } else {
        format!("{} updated", title(result.control))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopened_host_uses_a_new_identity_after_the_guest_last_result() {
        let mut report = report();
        report.results.push(GuestControlResult {
            request_id: 99,
            control: GuestControl::Volume,
            value: 70,
            message: "Previous host request".into(),
            error: false,
        });
        let mut model = GuestControlsModel::default();
        let request = model
            .begin(GuestControl::Volume, 50, Some(&report), Instant::now())
            .unwrap();
        assert!(matches!(
            request,
            WindowRequest::SetGuestControl {
                request_id: 100,
                ..
            }
        ));
    }

    fn report() -> GuestControlsReport {
        GuestControlsReport {
            volume: Some(70),
            brightness: Some(90),
            sample_age_ms: Some(0),
            results: Vec::new(),
        }
    }

    fn result(request: &WindowRequest, error: bool) -> GuestControlResult {
        let WindowRequest::SetGuestControl {
            control,
            value,
            request_id,
        } = *request
        else {
            panic!("control request");
        };
        GuestControlResult {
            control,
            value,
            request_id,
            message: if error { "service failed" } else { "applied" }.into(),
            error,
        }
    }

    #[test]
    fn unsupported_runtime_and_missing_service_reject_changes() {
        let mut model = GuestControlsModel::default();
        let now = Instant::now();
        assert!(model.begin(GuestControl::Volume, 50, None, now).is_err());
        let mut report = report();
        report.volume = None;
        assert!(
            model
                .begin(GuestControl::Volume, 50, Some(&report), now)
                .is_err()
        );
        assert!(
            model
                .begin(GuestControl::Brightness, 50, Some(&report), now)
                .is_ok()
        );
    }

    #[test]
    fn invalid_values_do_not_allocate_a_request() {
        let mut model = GuestControlsModel::default();
        let report = report();
        let now = Instant::now();
        assert!(
            model
                .begin(GuestControl::Volume, 101, Some(&report), now)
                .is_err()
        );
        assert!(
            model
                .begin(GuestControl::Brightness, 19, Some(&report), now)
                .is_err()
        );
        assert_eq!(model.sequence, 0);
    }

    #[test]
    fn stale_reply_does_not_replace_pending_value() {
        let mut model = GuestControlsModel::default();
        let mut report = report();
        let now = Instant::now();
        let request = model
            .begin(GuestControl::Volume, 30, Some(&report), now)
            .unwrap();
        let mut stale = result(&request, false);
        stale.request_id += 1;
        report.results.push(stale);
        model.observe(Some(&report), now);
        let view = model.view(GuestControl::Volume, Some(&report));
        assert_eq!(view.value, Some(30));
        assert!(!view.enabled);
        assert_eq!(view.message, "Applying 30%…");
    }

    #[test]
    fn matching_reply_releases_control_to_observed_guest_state() {
        let mut model = GuestControlsModel::default();
        let mut report = report();
        let now = Instant::now();
        let request = model
            .begin(GuestControl::Volume, 30, Some(&report), now)
            .unwrap();
        report.volume = Some(30);
        report.results.push(result(&request, false));
        model.observe(Some(&report), now);
        let view = model.view(GuestControl::Volume, Some(&report));
        assert!(view.enabled);
        assert_eq!(view.value, Some(30));
        report.volume = Some(45);
        assert_eq!(
            model.view(GuestControl::Volume, Some(&report)).value,
            Some(45)
        );
    }

    #[test]
    fn two_controls_keep_independent_acknowledgements() {
        let mut model = GuestControlsModel::default();
        let mut report = report();
        let now = Instant::now();
        let volume = model
            .begin(GuestControl::Volume, 20, Some(&report), now)
            .unwrap();
        let brightness = model
            .begin(GuestControl::Brightness, 40, Some(&report), now)
            .unwrap();
        report.results.push(result(&brightness, false));
        model.observe(Some(&report), now);
        assert!(!model.view(GuestControl::Volume, Some(&report)).enabled);
        assert!(model.view(GuestControl::Brightness, Some(&report)).enabled);
        report.results.push(result(&volume, false));
        model.observe(Some(&report), now);
        assert!(model.view(GuestControl::Volume, Some(&report)).enabled);
    }

    #[test]
    fn guest_and_transport_failures_remain_visible() {
        let mut model = GuestControlsModel::default();
        let mut report = report();
        let now = Instant::now();
        let request = model
            .begin(GuestControl::Volume, 20, Some(&report), now)
            .unwrap();
        report.results.push(result(&request, true));
        model.observe(Some(&report), now);
        let view = model.view(GuestControl::Volume, Some(&report));
        assert!(view.message.contains("service failed"));
        assert_eq!(view.value, Some(70));
        model.failed(GuestControl::Brightness, "pipe closed");
        assert!(
            model
                .view(GuestControl::Brightness, Some(&report))
                .message
                .contains("pipe closed")
        );
    }

    #[test]
    fn missing_reply_expires_instead_of_disabling_control_forever() {
        let mut model = GuestControlsModel::default();
        let report = report();
        let now = Instant::now();
        model
            .begin(GuestControl::Volume, 20, Some(&report), now)
            .unwrap();
        model.observe(Some(&report), now + REPLY_TIMEOUT);
        let view = model.view(GuestControl::Volume, Some(&report));
        assert!(view.enabled);
        assert!(view.message.contains("No reply"));
        assert_eq!(view.value, Some(70));
    }

    #[test]
    fn a_new_window_heartbeat_cannot_freshen_old_control_values() {
        let model = GuestControlsModel::default();
        let mut report = report();
        report.sample_age_ms = Some(3001);
        assert!(!model.view(GuestControl::Volume, Some(&report)).enabled);
        report.sample_age_ms = None;
        assert!(!model.view(GuestControl::Brightness, Some(&report)).enabled);
    }

    #[test]
    fn malformed_guest_values_are_never_enabled() {
        let model = GuestControlsModel::default();
        let mut report = report();
        report.volume = Some(255);
        report.brightness = Some(0);
        assert!(!model.view(GuestControl::Volume, Some(&report)).enabled);
        assert!(!model.view(GuestControl::Brightness, Some(&report)).enabled);
    }
}
