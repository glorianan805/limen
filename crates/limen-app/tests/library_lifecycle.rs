//! CPU-only Library identities and asynchronous Steam handoff coverage.
use limen_app::{
    library_model::{
        LibraryGraphicsStack, LibraryLaunchIntent, LibraryLaunchStep, LibraryReport,
        LibrarySnapshot, LibraryTitle,
    },
    library_presentation::LibraryMenus,
};
use limen_core::{
    GraphicsStackStatus, ResolvedGraphicsPreferences, SelectionObjective, SteamClientEvidence,
    SteamInstalledTitle, SteamLibraryReport,
};
use limen_protocol::{SteamLaunchResult, WindowReport, WindowRequest};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

fn guest() -> SteamLibraryReport {
    SteamLibraryReport {
        titles: vec![SteamInstalledTitle {
            title_id: "steam-480".into(),
            display_name: "Spacewar".into(),
            installed_bytes: 100,
            installation_state: limen_core::AppInstallationState::Installed,
        }],
        ..SteamLibraryReport::unavailable()
    }
}

fn desktop() -> WindowReport {
    WindowReport {
        steam_launch_supported: true,
        ..Default::default()
    }
}

fn intent() -> LibraryLaunchIntent {
    LibraryLaunchIntent::new("steam-480".into(), "Spacewar".into()).unwrap()
}

fn snapshot() -> LibrarySnapshot {
    LibrarySnapshot::Reported(LibraryReport {
        client: SteamClientEvidence::Staged,
        installed_bytes: 100,
        graphics_stacks: vec![LibraryGraphicsStack {
            id: "route".into(),
            label: "Route".into(),
            status: GraphicsStackStatus::Experimental,
            selectable: false,
            reasons: vec!["missing feature".into()],
        }],
        titles: vec![LibraryTitle {
            title_id: "steam-480".into(),
            display_name: "Spacewar".into(),
            installed_bytes: 100,
            installation_state: limen_core::AppInstallationState::Installed,
            sources: vec!["Steam".into()],
            graphics: Ok(ResolvedGraphicsPreferences {
                stack: "route".into(),
                objective: SelectionObjective::Compatibility,
                option_values: BTreeMap::new(),
            }),
            uses_title_override: true,
            requested_stack: Some("route".into()),
            api_routes: vec![],
        }],
    })
}

#[test]
fn library_lifecycle_popup_ids_stay_bound_to_the_displayed_snapshot() {
    let old = snapshot();
    let displayed = LibraryMenus::from_snapshot(&old, Some("steam-480"));
    assert_eq!(
        displayed,
        LibraryMenus::from_snapshot(&old, Some("steam-480"))
    );
    let LibrarySnapshot::Reported(mut report) = old else {
        unreachable!()
    };
    let mut installed = report.titles[0].clone();
    installed.title_id = "steam-20".into();
    installed.display_name = "New title".into();
    report.titles.insert(0, installed);
    let refreshed =
        LibraryMenus::from_snapshot(&LibrarySnapshot::Reported(report), Some("steam-480"));
    assert_eq!(displayed.titles[0].0, "steam-480");
    assert_eq!(refreshed.titles[0].0, "steam-20");
    assert_eq!(refreshed.selected_title_id.as_deref(), Some("steam-480"));
    assert_eq!(displayed.stacks, refreshed.stacks);
}

#[test]
fn library_lifecycle_saved_unavailable_and_empty_rows_are_honest() {
    let menus = LibraryMenus::from_snapshot(&snapshot(), None);
    assert_eq!(menus.stacks[0].id.as_deref(), Some("route"));
    assert!(menus.stacks[0].selected && !menus.stacks[0].enabled);
    assert!(menus.stacks[0].label.contains("unavailable"));
    assert_eq!(
        LibraryMenus::from_snapshot(&LibrarySnapshot::NotReported, Some("steam-480")),
        LibraryMenus::default()
    );
}

#[test]
fn library_lifecycle_steam_ids_are_canonical_and_bounded() {
    for id in [
        "steam-0",
        "steam-0480",
        "steam-4294967296",
        "steam-480;touch /tmp/no",
        "480",
    ] {
        assert!(
            LibraryLaunchIntent::new(id.into(), "title".into()).is_err(),
            "{id}"
        );
    }
}

#[test]
fn library_lifecycle_one_intent_waits_through_setup_then_correlates_handoff() {
    let now = Instant::now();
    let mut launch = intent();
    assert_eq!(
        launch.advance(now, true, false, None, None).unwrap(),
        LibraryLaunchStep::Wait
    );
    let ready = now + Duration::from_secs(3600);
    assert_eq!(
        launch.advance(ready, true, false, None, None).unwrap(),
        LibraryLaunchStep::Wait
    );
    assert_eq!(
        launch.advance(ready, false, true, None, None).unwrap(),
        LibraryLaunchStep::Wait
    );
    assert_eq!(
        launch
            .advance(ready, false, true, Some(&guest()), Some(&desktop()))
            .unwrap(),
        LibraryLaunchStep::SendSteam(480)
    );
    launch.sent(42);
    let mut report = desktop();
    report.steam_launch_result = Some(SteamLaunchResult {
        request_id: 41,
        app_id: 480,
        message: "old request".into(),
        error: false,
    });
    assert_eq!(
        launch
            .advance(ready, false, true, Some(&guest()), Some(&report))
            .unwrap(),
        LibraryLaunchStep::Wait
    );
    report.steam_launch_result.as_mut().unwrap().request_id = 42;
    report.steam_launch_result.as_mut().unwrap().message =
        "Request accepted; game unconfirmed".into();
    assert_eq!(
        launch
            .advance(ready, false, true, Some(&guest()), Some(&report))
            .unwrap(),
        LibraryLaunchStep::Finished("Request accepted; game unconfirmed".into())
    );
}

#[test]
fn library_lifecycle_timeout_never_replays_a_possibly_delivered_request() {
    let now = Instant::now();
    let mut launch = intent();
    launch
        .advance(now, false, true, Some(&guest()), Some(&desktop()))
        .unwrap();
    launch.sent(3);
    assert_eq!(
        launch
            .advance(
                now + Duration::from_secs(59),
                false,
                true,
                Some(&guest()),
                Some(&desktop())
            )
            .unwrap(),
        LibraryLaunchStep::Wait
    );
    let error = launch
        .advance(
            now + Duration::from_secs(60),
            false,
            true,
            Some(&guest()),
            Some(&desktop()),
        )
        .unwrap_err();
    assert!(error.to_string().contains("may already be starting"));
}

#[test]
fn library_lifecycle_old_guest_removed_title_and_stopped_session_refuse() {
    let now = Instant::now();
    assert!(
        intent()
            .advance(
                now,
                false,
                true,
                Some(&guest()),
                Some(&WindowReport::default())
            )
            .is_err()
    );
    assert!(
        intent()
            .advance(
                now,
                false,
                true,
                Some(&SteamLibraryReport::unavailable()),
                Some(&desktop())
            )
            .is_err()
    );
    assert!(
        intent()
            .advance(now, false, false, Some(&guest()), Some(&desktop()))
            .is_err()
    );
}

#[test]
fn library_lifecycle_guest_failure_is_preserved() {
    let now = Instant::now();
    let mut launch = intent();
    launch.sent(1);
    let report = WindowReport {
        steam_launch_result: Some(SteamLaunchResult {
            request_id: 1,
            app_id: 480,
            error: true,
            message: "Steam exited 7".into(),
        }),
        ..desktop()
    };
    assert_eq!(
        launch
            .advance(now, false, true, Some(&guest()), Some(&report))
            .unwrap_err()
            .to_string(),
        "Steam exited 7"
    );
}

#[test]
fn library_lifecycle_old_reports_do_not_enable_new_commands() {
    let old: WindowReport =
        serde_json::from_str(r#"{"windows":[],"message":"","error":false}"#).unwrap();
    assert!(!old.steam_launch_supported && !old.library_refresh_supported);
    assert!(old.steam_library.is_none() && old.steam_launch_result.is_none());
    for request in [
        WindowRequest::LaunchSteam {
            app_id: 480,
            request_id: 1,
        },
        WindowRequest::RefreshLibrary,
    ] {
        assert_eq!(
            serde_json::from_slice::<WindowRequest>(&serde_json::to_vec(&request).unwrap())
                .unwrap(),
            request
        );
    }
}
