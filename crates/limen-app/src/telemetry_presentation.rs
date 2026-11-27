//! Plain session labels and bounded, local-only report inputs for `AppKit`.
use crate::telemetry::{Outcome, SessionRecord};
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[must_use]
pub fn length(record: &SessionRecord) -> String {
    let seconds = record.duration_ms / 1000;
    if seconds < 60 {
        format!("{seconds} sec")
    } else {
        format!("{} min", seconds / 60)
    }
}

#[must_use]
pub fn outcome(record: &SessionRecord) -> String {
    // A recovered interruption or an earlier graphics fault must not hide a
    // later explicit crash. All observations remain in the report.
    let has = |class| record.outcomes.iter().any(|v| v.class == class);
    if has(Outcome::GameCrash) {
        "Crashed".into()
    } else if has(Outcome::Hang) {
        "Stopped responding".into()
    } else if has(Outcome::LaunchFailure) {
        "Couldn’t start".into()
    } else if has(Outcome::OutOfMemory) {
        "Ran out of memory".into()
    } else if has(Outcome::RendererFailure) {
        "Graphics stopped working".into()
    } else if has(Outcome::VmFailure) {
        "Limen stopped unexpectedly".into()
    } else if has(Outcome::CompileWorkerCrash) {
        "Graphics had a problem".into()
    } else if !record.finalized {
        format!("Playing · {}", length(record))
    } else if has(Outcome::Interrupted) {
        "Interrupted".into()
    } else if has(Outcome::CleanExit) {
        format!("Played {}", length(record))
    } else {
        "Session ended".into()
    }
}

#[must_use]
pub fn can_retry(record: &SessionRecord) -> bool {
    record
        .outcomes
        .iter()
        .any(|v| !matches!(v.class, Outcome::CleanExit | Outcome::Interrupted))
}

#[must_use]
#[allow(clippy::cast_precision_loss)] // Display-only aggregate rate.
pub fn frame_rate(record: &SessionRecord) -> String {
    let Some(timing) = &record.performance.game_frame_times else {
        return "Frame rate unavailable".into();
    };
    if timing.total_us == 0 || timing.samples == 0 {
        return "Frame rate unavailable".into();
    }
    // Only a labelled source is a frame rate; the source itself stays in the
    // report's details.
    if record.performance.frame_time_source.is_none() {
        return "Frame rate unavailable".into();
    }
    format!(
        "Average {:.0} fps",
        timing.samples as f64 * 1_000_000.0 / timing.total_us as f64
    )
}

/// The loader's process choice is separate from a dynamically loaded-library
/// observation. Keep that distinction in the label and retain each child.
#[must_use]
pub fn graphics_choice(record: &SessionRecord) -> String {
    let rows: Vec<_> = record
        .route
        .actual
        .iter()
        .filter_map(|(key, value)| {
            let name = key.strip_prefix("process:")?;
            let mut fields = value.split('|');
            let family = match fields.next()? {
                "dxvk" => "DXVK",
                "dxmt" => "DXMT",
                "wined3d" => "WineD3D",
                _ => return None,
            };
            let driver = match fields.next()? {
                "kosmickrisp" => " · KosmicKrisp",
                "moltenvk" => " · MoltenVK",
                "lavapipe" => " · Software",
                "" => "",
                _ => return None,
            };
            let reason = match fields.next()? {
                "d3d12-dxgi-rule" => {
                    " It also requests Direct3D 12, which needs this graphics setting."
                }
                "mixed-apis-d3d11-route-lacks-d3d10" => {
                    " It also requests Direct3D 10, which needs this graphics setting."
                }
                "d3d10-selection"
                | "d3d11-selection"
                | "mixed-apis-d3d11-route-supports-d3d10"
                | "standalone-d3d8"
                | "standalone-d3d9" => "",
                _ => return None,
            };
            Some(format!("{name}: {family}{driver}.{reason}"))
        })
        .collect();
    if rows.is_empty() {
        "The graphics used weren’t recorded.".into()
    } else {
        rows.join("\n")
    }
}

/// Shader preparation counts and first-use waits, for developers.
#[must_use]
pub fn graphics_preparation(record: &SessionRecord) -> Option<String> {
    let counts = record.route.compiler.as_ref()?;
    let mut rows = vec![format!(
        "Graphics preparation: {} converted, {} compatibility, {} internal stages; {} failed.",
        counts.msc, counts.msl, counts.meta_msl, counts.failed
    )];
    for (reason, wait) in &counts.first_use_waits {
        use limen_core::PipelineWaitReason as Reason;
        let label = match reason {
            Reason::OcclusionPrecise => "Counted visibility checks",
            Reason::OcclusionBoolean => "Visibility checks",
            Reason::PipelineStatistics => "Graphics counters",
            Reason::Compute => "Compute effects",
            Reason::Meta => "Internal graphics work",
            Reason::Xfb => "Geometry capture",
            Reason::BoundedTimeout => "Brief effect waits",
            Reason::SkipDisabled => "Effects with skipping off",
            Reason::TargetNotRepeated => "Protected one-off effects",
            Reason::Ready => "Effects ready within the wait limit",
            _ => "Other effect waits",
        };
        rows.push(format!(
            "{label}: {} waits, {:.1} ms total, {:.1} ms longest; {} over 50 ms.",
            wait.count,
            std::time::Duration::from_nanos(wait.total_ns).as_secs_f64() * 1000.0,
            std::time::Duration::from_nanos(wait.max_ns).as_secs_f64() * 1000.0,
            wait.over_50_ms
        ));
    }
    Some(rows.join("\n"))
}

/// A plain overview of the frozen report; full technical fields and exact
/// bytes remain available through Details. No unsanitized source text enters.
#[must_use]
pub fn report_overview(preview: &crate::telemetry_store::ReportPreview) -> String {
    use std::fmt::Write;
    let Ok(value) = serde_json::from_str::<serde_json::Value>(preview.contents()) else {
        return String::new();
    };
    let mut output = String::new();
    if let Ok(record) = serde_json::from_value::<SessionRecord>(value["summary"].clone()) {
        let _ = writeln!(
            output,
            "{} · {}\n{}\n",
            outcome(&record),
            length(&record),
            frame_rate(&record)
        );
    }
    let description = value["description"].as_str().unwrap_or_default();
    if !description.is_empty() {
        let _ = writeln!(output, "Description\n{description}\n");
    }
    if let Some(logs) = value["logs"].as_object() {
        let _ = writeln!(output, "Recent logs");
        if logs.is_empty() {
            let _ = writeln!(output, "No logs available.");
        }
        for (index, (name, text)) in logs.iter().enumerate() {
            let name = if name.is_empty() {
                format!("Log {}", index + 1)
            } else {
                name.clone()
            };
            let _ = writeln!(output, "\n{name}\n{}", text.as_str().unwrap_or_default());
        }
    }
    if value.get("screenshot").is_some() {
        let _ = writeln!(output, "\nScreenshot included below.");
    }
    let _ = writeln!(
        output,
        "\nDetails shows the app’s settings and all technical information included in the report."
    );
    output
}

/// Read fixed app-owned files only; no recursive collection, symlinks or FIFO.
/// # Errors
/// Returns read errors for an existing input or rejects an unsafe input.
pub fn log_tail(path: &Path) -> Result<Option<(String, String)>> {
    crate::storage_retention::real_path(path)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut file = fs::File::from(rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "report log is not a regular file");
    file.seek(SeekFrom::Start(metadata.len().saturating_sub(65536)))?;
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes)?;
    Ok(Some((
        String::new(),
        String::from_utf8_lossy(&bytes).into_owned(),
    )))
}

/// Expiring one-game request. The guest claims its nonce once before enabling
/// diagnostics; it never changes Steam's compatibility selection or the prefix.
/// # Errors
/// Returns an error for an invalid game ID or an unwritable settings share.
pub fn request_diagnostics(disk: &Path, app_id: u32, now: u64) -> Result<()> {
    use std::io::Write;
    ensure!(app_id > 0 && app_id != 480, "invalid diagnostics game");
    let directory = crate::vm_service::guest_settings_dir(disk);
    crate::storage_retention::real_path(&directory)?;
    fs::create_dir_all(&directory)?;
    let mut file = tempfile::NamedTempFile::new_in(&directory)?;
    let nonce = file
        .path()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    serde_json::to_writer(
        &mut file,
        &serde_json::json!({"version":1,"app_id":app_id,"created":now,"nonce":nonce}),
    )?;
    file.flush()?;
    file.persist(directory.join("diagnostics-next-launch.json"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record() -> SessionRecord {
        serde_json::from_value(serde_json::json!({"schema_version":1,"finalized":true,"session_id":"0".repeat(32),"started_unix_seconds":100,"duration_ms":2_520_000,
            "identity":{"steam_app_id":230_410,"executable_name":"game.exe","executable_sha256":null,"process_role":"game"},
            "route":{"requested":{},"actual":{},"spoofs":{},"lean":null,"graphics_pipeline_library":null},"versions":{},"outcomes":[],"windows_exception":null,"performance":{},"wsi":null,"unavailable":[]})).unwrap()
    }
    #[test]
    fn history_explains_the_d3d12_child_without_claiming_the_launcher_route() {
        let mut record = record();
        assert_eq!(
            graphics_choice(&record),
            "The graphics used weren’t recorded."
        );
        record.route.actual.insert(
            "process:Launcher.exe".into(),
            "dxmt||d3d11-selection".into(),
        );
        record.route.actual.insert(
            "process:Warframe.x64.exe".into(),
            "dxvk|kosmickrisp|d3d12-dxgi-rule".into(),
        );
        assert_eq!(
            graphics_choice(&record),
            "Launcher.exe: DXMT.\nWarframe.x64.exe: DXVK · KosmicKrisp. It also requests Direct3D 12, which needs this graphics setting."
        );
    }

    #[test]
    fn history_uses_plain_outcomes_and_only_labelled_game_rates() {
        let mut record = record();
        record.outcome(Outcome::CleanExit, 0, "fixture");
        assert_eq!(outcome(&record), "Played 42 min");
        assert!(!can_retry(&record));
        for (class, text) in [
            (Outcome::GameCrash, "Crashed"),
            (Outcome::Hang, "Stopped responding"),
            (Outcome::LaunchFailure, "Couldn’t start"),
            (Outcome::OutOfMemory, "Ran out of memory"),
            (Outcome::RendererFailure, "Graphics stopped working"),
            (Outcome::CompileWorkerCrash, "Graphics had a problem"),
            (Outcome::VmFailure, "Limen stopped unexpectedly"),
            (Outcome::Interrupted, "Interrupted"),
        ] {
            record.outcomes.clear();
            record.outcome(class, 0, "fixture");
            assert_eq!(outcome(&record), text);
            assert_eq!(can_retry(&record), class != Outcome::Interrupted);
        }
        record.finalized = false;
        assert!(!can_retry(&record));
        record.outcome(Outcome::Hang, 0, "fixture");
        assert!(can_retry(&record));
        let mut histogram = crate::telemetry::TimingHistogram::default();
        for _ in 0..100 {
            histogram.observe_us(10_000);
        }
        record.performance.game_frame_times = histogram.summary();
        assert_eq!(frame_rate(&record), "Frame rate unavailable");
        record.performance.frame_time_source =
            Some(crate::telemetry::FrameTimeSource::VenusQueuePresentCall);
        assert_eq!(frame_rate(&record), "Average 100 fps");
    }
    #[test]
    fn reports_save_the_frozen_preview_and_optional_attachment_without_transport() {
        use crate::telemetry_store::ReportPreview;
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("output.log");
        std::fs::write(
            &log,
            concat!(
                "Alice /",
                "Users/Alice/Game\n76561198012345678\n192.168.1.4\ntoken=secret"
            ),
        )
        .unwrap();
        let logs = vec![log_tail(&log).unwrap().unwrap()];
        let png = b"\x89PNG\r\n\x1a\nfixture";
        let preview = ReportPreview::create(&record(), &logs, "Alice’s problem", &["Alice".into()])
            .unwrap()
            .with_screenshot(png)
            .unwrap();
        for private in [
            "Alice",
            concat!("/", "Users/"),
            "76561198012345678",
            "192.168.1.4",
            "secret",
        ] {
            assert!(!preview.contents().contains(private), "{private}");
            assert!(!report_overview(&preview).contains(private), "{private}");
        }
        assert!(report_overview(&preview).contains(" · 42 min"));
        assert!(!report_overview(&preview).contains("schema_version"));
        let path = dir.path().join("report.json");
        preview.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), preview.contents());
        // Saving again replaces the file the player chose in the save panel.
        std::fs::write(&path, "older report").unwrap();
        preview.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), preview.contents());
        // A symlink at the destination is replaced, never written through.
        let elsewhere = dir.path().join("elsewhere.txt");
        std::fs::write(&elsewhere, "untouched").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        preview.save(&link).unwrap();
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
        assert!(
            !std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let value: serde_json::Value = serde_json::from_str(preview.contents()).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(value["screenshot"]["base64"].as_str().unwrap())
                .unwrap(),
            png
        );
        assert!(
            ReportPreview::create(&record(), &[], "", &[])
                .unwrap()
                .with_screenshot(b"not png")
                .is_err()
        );
    }
    #[test]
    fn log_tails_are_bounded_and_diagnostics_requests_are_game_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("output.log");
        std::fs::write(&log, vec![b'a'; 100_000]).unwrap();
        assert_eq!(log_tail(&log).unwrap().unwrap().1.len(), 65536);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&log, &link).unwrap();
        assert!(log_tail(&link).is_err());
        assert!(log_tail(dir.path()).is_err());
        let disk = dir.path().join("disk.ext4");
        request_diagnostics(&disk, 230_410, 100).unwrap();
        let value: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                crate::vm_service::guest_settings_dir(&disk).join("diagnostics-next-launch.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(value["app_id"], 230_410);
        assert_eq!(value["created"], 100);
        assert!(request_diagnostics(&disk, 480, 100).is_err());
    }
}
