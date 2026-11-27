//! Presentation-ready Library text with no `AppKit` ownership.
//!
//! Keeping this mapping separate makes the native window a consumer of the
//! shared Library model, rather than a second source of graphics policy.

use crate::library_model::{LibraryGraphicsStack, LibrarySnapshot, LibraryTitle};
use limen_core::SteamClientEvidence;

/// IDs and labels actually displayed by the native popups. Callbacks use this
/// snapshot, never an index into a newer guest report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryMenus {
    pub titles: Vec<(String, String)>,
    pub selected_title_id: Option<String>,
    pub stacks: Vec<crate::library_model::LibraryStackChoice>,
}

impl LibraryMenus {
    #[must_use]
    pub fn from_snapshot(snapshot: &LibrarySnapshot, selected: Option<&str>) -> Self {
        let LibrarySnapshot::Reported(report) = snapshot else {
            return Self::default();
        };
        let title = selected
            .and_then(|id| report.titles.iter().find(|title| title.title_id == id))
            .or_else(|| report.titles.first());
        Self {
            titles: report
                .titles
                .iter()
                .map(|title| {
                    let label = if title.installation_state
                        == limen_core::AppInstallationState::NeedsSetup
                    {
                        format!("{} — Needs setup", title.display_name)
                    } else if title.graphics.is_err() {
                        format!("{} — needs reset", title.display_name)
                    } else {
                        title.display_name.clone()
                    };
                    (title.title_id.clone(), label)
                })
                .collect(),
            selected_title_id: title.map(|title| title.title_id.clone()),
            stacks: title.map_or_else(Vec::new, |title| {
                if title.installation_state == limen_core::AppInstallationState::NeedsSetup {
                    Vec::new()
                } else if title.graphics.is_err() {
                    vec![crate::library_model::LibraryStackChoice {
                        id: None,
                        label: "Saved settings can’t be read".into(),
                        enabled: false,
                        selected: true,
                    }]
                } else {
                    report.stack_choices(title)
                }
            }),
        }
    }
}

/// The complete text needed by the small native Library window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPresentation {
    pub summary: String,
    pub graphics_stacks: Vec<String>,
    pub titles: Vec<String>,
}

impl LibraryPresentation {
    /// Format a model snapshot without hiding unavailability or substituting a
    /// different graphics stack.
    #[must_use]
    pub fn from_snapshot(snapshot: &LibrarySnapshot) -> Self {
        match snapshot {
            LibrarySnapshot::NotReported => Self {
                summary: "Start Limen to see your apps.".to_owned(),
                graphics_stacks: Vec::new(),
                titles: Vec::new(),
            },
            LibrarySnapshot::Reported(report) => Self {
                summary: library_summary(
                    &report.client,
                    report
                        .titles
                        .iter()
                        .filter(|title| {
                            title.installation_state == limen_core::AppInstallationState::Installed
                        })
                        .count(),
                    report
                        .titles
                        .iter()
                        .filter(|t| t.title_id.starts_with("exe-"))
                        .count(),
                    report.installed_bytes,
                ),
                graphics_stacks: report
                    .graphics_stacks
                    .iter()
                    .map(graphics_stack_line)
                    .collect(),
                titles: report.titles.iter().map(title_line).collect(),
            },
        }
    }
}

fn library_summary(
    client: &SteamClientEvidence,
    title_count: usize,
    app_count: usize,
    installed_bytes: u64,
) -> String {
    if app_count > 0 {
        let apps = if title_count == 1 {
            "1 app".into()
        } else {
            format!("{title_count} apps")
        };
        return apps;
    }
    match client {
        SteamClientEvidence::NotInstalled => "Steam isn’t installed.".to_owned(),
        SteamClientEvidence::Staged => {
            "Steam is ready. Open Steam on the desktop and sign in to finish setting it up."
                .to_owned()
        }
        SteamClientEvidence::Installed {
            recorded_account_count,
        } => {
            let games = match title_count {
                0 => "No apps installed".to_owned(),
                1 => "1 app installed".to_owned(),
                count => format!("{count} apps installed"),
            };
            let account = if *recorded_account_count == 0 {
                " · Not signed in to Steam"
            } else {
                ""
            };
            format!("{games} · {}{account}", byte_count_label(installed_bytes))
        }
    }
}

fn graphics_stack_line(stack: &LibraryGraphicsStack) -> String {
    let state = if stack.selectable {
        "Available"
    } else {
        "Unavailable"
    };
    let status = match stack.status {
        limen_core::GraphicsStackStatus::Stable => "",
        limen_core::GraphicsStackStatus::Experimental => " (experimental)",
        limen_core::GraphicsStackStatus::Diagnostic => " (troubleshooting only)",
    };
    let reason = if stack.reasons.is_empty() {
        String::new()
    } else {
        format!(" — {}", stack.reasons.join("; "))
    };
    format!("{}{status}: {state}{reason}", stack.label)
}

fn title_line(title: &LibraryTitle) -> String {
    if title.installation_state != limen_core::AppInstallationState::Installed {
        return format!(
            "{} · {}",
            title.display_name,
            title.installation_state.label()
        );
    }
    if let Err(error) = &title.graphics {
        return format!(
            "{} · {} · {}. Open App Settings… and choose Reset to Defaults.",
            title.display_name,
            byte_count_label(title.installed_bytes),
            error
                .lines()
                .next()
                .unwrap_or("Its graphics settings can’t be read"),
        );
    }
    let policy = title.requested_stack.as_ref().map_or_else(
        || "Uses your default graphics settings".to_owned(),
        |stack| format!("Uses {stack} for this app where supported"),
    );
    format!(
        "{} · {} · {policy}",
        title.display_name,
        byte_count_label(title.installed_bytes)
    )
}

/// Complete saved policy for the Library's selected-title details dialog.
#[must_use]
pub fn title_route_details(title: &LibraryTitle) -> String {
    if title.installation_state == limen_core::AppInstallationState::NeedsSetup {
        return format!(
            "{} · Needs setup\nSource: {}\n\nChoose this app’s executable to finish setup.",
            title.display_name,
            title.sources.join(", ")
        );
    }
    if let Err(error) = &title.graphics {
        return format!("{error}\nOpen App Settings… and choose Reset to Defaults.");
    }
    let mut lines = vec![
        title_line(title),
        format!("Source: {}", title.sources.join(", ")),
        String::new(),
        "Graphics used at next launch:".into(),
    ];
    lines.extend(title.api_routes.iter().map(|route| {
        format!(
            "{}: {} ({})",
            route.api,
            route.stack.as_deref().unwrap_or("Not available"),
            if route.title_override {
                "this app"
            } else {
                "default"
            },
        )
    }));
    lines.push("\nChanges apply the next time the app starts.".into());
    lines.join("\n")
}

/// Play history for one app, derived from local session records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayStats {
    pub last_played_unix: Option<u64>,
    pub total_seconds: u64,
}

/// Sum local sessions per Library id. Steam sessions match their app id;
/// other apps match the title id the launcher recorded.
#[must_use]
pub fn play_stats(
    sessions: &[crate::telemetry::SessionRecord],
) -> std::collections::BTreeMap<String, PlayStats> {
    let mut stats = std::collections::BTreeMap::<String, PlayStats>::new();
    for session in sessions {
        let Some(id) = session
            .identity
            .steam_app_id
            .map(|appid| format!("steam-{appid}"))
            .or_else(|| session.route.requested.get("title_id").cloned())
        else {
            continue;
        };
        let entry = stats.entry(id).or_default();
        entry.total_seconds += session.duration_ms / 1000;
        entry.last_played_unix = entry
            .last_played_unix
            .max(Some(session.started_unix_seconds));
    }
    stats
}

/// What the Library's main button does for the selected app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryPrimary {
    Play,
    Starting,
    Running,
    ChooseApp,
    Unavailable,
}

impl LibraryPrimary {
    #[must_use]
    pub fn title(&self) -> &'static str {
        match self {
            Self::Play | Self::Unavailable => "Play",
            Self::Starting => "Starting…",
            Self::Running => "Running",
            Self::ChooseApp => "Choose App…",
        }
    }

    #[must_use]
    pub fn enabled(&self) -> bool {
        matches!(self, Self::Play | Self::ChooseApp)
    }
}

/// Live state the Library window combines with the guest report.
#[derive(Debug, Clone, Default)]
pub struct LibraryLive<'a> {
    pub now_unix: u64,
    pub stats: std::collections::BTreeMap<String, PlayStats>,
    pub running: Vec<String>,
    pub starting: Option<&'a str>,
    /// Observed API names per title, e.g. `d3d11`.
    pub detected_apis: std::collections::BTreeMap<String, Vec<String>>,
    /// The guest can launch, add or link apps right now.
    pub guest_ready: bool,
    pub shutting_down: bool,
}

/// One sidebar row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRow {
    pub id: String,
    pub name: String,
    pub status: String,
}

/// Everything the detail pane shows for one app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryDetail {
    pub id: String,
    pub name: String,
    pub source: String,
    pub facts: Vec<(&'static str, String)>,
    pub primary: LibraryPrimary,
    /// One short sentence under the button, only when something needs saying.
    pub note: Option<String>,
    pub can_open_settings: bool,
}

/// Sidebar rows: recently played first, then by name, filtered by `search`.
#[must_use]
pub fn library_rows(
    snapshot: &LibrarySnapshot,
    live: &LibraryLive<'_>,
    search: &str,
) -> Vec<LibraryRow> {
    let LibrarySnapshot::Reported(report) = snapshot else {
        return Vec::new();
    };
    let needle = search.trim().to_lowercase();
    let mut titles: Vec<&LibraryTitle> = report
        .titles
        .iter()
        .filter(|title| needle.is_empty() || title.display_name.to_lowercase().contains(&needle))
        .collect();
    titles.sort_by(|a, b| {
        let last = |t: &LibraryTitle| live.stats.get(&t.title_id).and_then(|s| s.last_played_unix);
        last(b).cmp(&last(a)).then_with(|| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
        })
    });
    titles
        .into_iter()
        .map(|title| LibraryRow {
            id: title.title_id.clone(),
            name: title.display_name.clone(),
            status: row_status(title, live),
        })
        .collect()
}

fn row_status(title: &LibraryTitle, live: &LibraryLive<'_>) -> String {
    if live.running.iter().any(|id| id == &title.title_id) {
        return "Running".into();
    }
    if live.starting == Some(title.title_id.as_str()) {
        return "Starting…".into();
    }
    if title.installation_state != limen_core::AppInstallationState::Installed {
        return title.installation_state.label().into();
    }
    if title.graphics.is_err() {
        return "Settings need a reset".into();
    }
    if let Some(last) = live
        .stats
        .get(&title.title_id)
        .and_then(|stats| stats.last_played_unix)
    {
        return format!(
            "Played {}",
            relative_day(last, live.now_unix).to_lowercase()
        );
    }
    if title.installed_bytes > 0 {
        byte_count_label(title.installed_bytes)
    } else {
        "Installed".into()
    }
}

/// Detail pane for one app.
#[must_use]
pub fn library_detail(title: &LibraryTitle, live: &LibraryLive<'_>) -> LibraryDetail {
    use limen_core::AppInstallationState as State;
    let steam = title.title_id.starts_with("steam-");
    let source = if title.sources.is_empty() {
        if steam {
            "Steam".into()
        } else {
            "Added by you".into()
        }
    } else {
        title.sources.join(", ")
    };
    let mut facts = Vec::new();
    let stats = live.stats.get(&title.title_id).copied().unwrap_or_default();
    if let Some(last) = stats.last_played_unix {
        facts.push(("Last played", relative_day(last, live.now_unix)));
    }
    if stats.total_seconds >= 60 {
        facts.push(("Play time", duration_label(stats.total_seconds)));
    }
    if title.installed_bytes > 0 {
        facts.push(("Size", byte_count_label(title.installed_bytes)));
    }
    if let Some(graphics) = graphics_fact(title, live) {
        facts.push(("Graphics", graphics));
    }
    if title.uses_title_override && title.graphics.is_ok() {
        facts.push(("Settings", "Custom".into()));
    }
    let running = live.running.iter().any(|id| id == &title.title_id);
    let (primary, note) = if title.installation_state == State::NeedsSetup {
        if live.guest_ready {
            (
                LibraryPrimary::ChooseApp,
                Some("Choose this app’s program to finish setting it up.".into()),
            )
        } else {
            (
                LibraryPrimary::Unavailable,
                Some("Start Limen, then choose this app’s program to finish setting it up.".into()),
            )
        }
    } else if running {
        (LibraryPrimary::Running, None)
    } else if live.starting == Some(title.title_id.as_str()) {
        (LibraryPrimary::Starting, None)
    } else if live.shutting_down {
        (
            LibraryPrimary::Unavailable,
            Some("Limen is shutting down.".into()),
        )
    } else if title.graphics.is_err() {
        (
            LibraryPrimary::Unavailable,
            Some(
                "This app’s settings can’t be read. Open App Settings… and choose Reset to Defaults."
                    .into(),
            ),
        )
    } else if title.installation_state != State::Installed {
        let why = match title.installation_state {
            State::Downloading => "This app is still downloading in Steam.",
            State::NeedsUpdate => "Update this app in Steam first.",
            State::Missing => "This app’s files are missing. Reinstall it to play.",
            _ => "This app isn’t ready yet.",
        };
        (LibraryPrimary::Unavailable, Some(why.into()))
    } else if live.starting.is_some() {
        (
            LibraryPrimary::Unavailable,
            Some("Another app is starting.".into()),
        )
    } else if !steam && !live.guest_ready {
        (
            LibraryPrimary::Unavailable,
            Some("Start Limen to play this app.".into()),
        )
    } else {
        (LibraryPrimary::Play, None)
    };
    LibraryDetail {
        id: title.title_id.clone(),
        name: title.display_name.clone(),
        source,
        facts,
        primary,
        note,
        can_open_settings: title.installation_state != State::NeedsSetup,
    }
}

/// The empty or not-ready Library, when no app can be shown.
#[must_use]
pub fn library_empty_state(snapshot: &LibrarySnapshot, search: &str) -> (String, String) {
    match snapshot {
        LibrarySnapshot::NotReported => (
            "Your apps appear here".into(),
            "Start Limen to see the apps installed in it.".into(),
        ),
        LibrarySnapshot::Reported(report) if !report.titles.is_empty() => (
            "No matches".into(),
            format!("No app matches “{}”.", search.trim()),
        ),
        LibrarySnapshot::Reported(report) => match &report.client {
            SteamClientEvidence::NotInstalled
            | SteamClientEvidence::Staged
            | SteamClientEvidence::Installed {
                recorded_account_count: 0,
            } => (
                "No apps yet".into(),
                "Sign in to Steam on the Limen desktop to install apps, or add a Windows app."
                    .into(),
            ),
            SteamClientEvidence::Installed { .. } => (
                "No apps yet".into(),
                "Install apps in Steam on the Limen desktop, or add a Windows app.".into(),
            ),
        },
    }
}

/// The translator a player recognises for a catalogue stack id.
#[must_use]
pub fn translator_name(stack_id: &str) -> &'static str {
    if stack_id.starts_with("dxvk") {
        "DXVK"
    } else if stack_id.starts_with("dxmt") || stack_id.starts_with("neptune") {
        "DXMT"
    } else if stack_id.starts_with("wined3d") {
        "WineD3D"
    } else if stack_id.starts_with("vkd3d-proton") {
        "VKD3D-Proton"
    } else if stack_id.starts_with("vkd3d") || stack_id.starts_with("wine-vkd3d") {
        "Wine vkd3d"
    } else if stack_id.starts_with("opengl")
        || stack_id.starts_with("virgl")
        || stack_id.contains("zink")
    {
        "OpenGL"
    } else if stack_id.starts_with("venus") {
        "Vulkan"
    } else {
        "Software"
    }
}

fn graphics_fact(title: &LibraryTitle, live: &LibraryLive<'_>) -> Option<String> {
    let apis = live.detected_apis.get(&title.title_id)?;
    let mut names: Vec<String> = Vec::new();
    for api in apis {
        let Some(route) = title
            .api_routes
            .iter()
            .find(|route| route.api.eq_ignore_ascii_case(api))
        else {
            continue;
        };
        let Some(stack) = route.stack.as_deref() else {
            continue;
        };
        let name = translator_name(stack).to_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    (!names.is_empty()).then(|| names.join(" · "))
}

fn relative_day(unix: u64, now: u64) -> String {
    const DAY: u64 = 86_400;
    // Calendar days in local time would need the host time zone; whole
    // elapsed days are close enough for "Today", "Yesterday" and "N days ago".
    let days = now.saturating_sub(unix) / DAY;
    match days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=13 => format!("{days} days ago"),
        14..=59 => format!("{} weeks ago", days / 7),
        _ => format!("{} months ago", days / 30),
    }
}

fn duration_label(seconds: u64) -> String {
    let minutes = seconds / 60;
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes < 600 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{} h", minutes / 60)
    }
}

fn byte_count_label(bytes: u64) -> String {
    crate::storage_capacity::human_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_model::{LibraryGraphicsStack, LibraryReport, LibraryTitle};
    use limen_core::{
        GraphicsStackStatus, ResolvedGraphicsPreferences, SelectionObjective, SteamClientEvidence,
    };
    use std::collections::BTreeMap;

    #[test]
    fn reports_guest_readiness_instead_of_claiming_an_unreported_library_is_empty() {
        assert_eq!(
            LibraryPresentation::from_snapshot(&LibrarySnapshot::NotReported).summary,
            "Start Limen to see your apps."
        );
    }

    #[test]
    fn preserves_unavailable_stack_reason_and_explicit_title_choice() {
        let snapshot = LibrarySnapshot::Reported(LibraryReport {
            client: SteamClientEvidence::Installed {
                recorded_account_count: 1,
            },
            installed_bytes: 2 * 1024 * 1024,
            graphics_stacks: vec![LibraryGraphicsStack {
                id: "dxvk-kosmickrisp".to_owned(),
                label: "DXVK / Venus / KosmicKrisp".to_owned(),
                status: GraphicsStackStatus::Experimental,
                selectable: false,
                reasons: vec!["KosmicKrisp feature missing".to_owned()],
            }],
            titles: vec![LibraryTitle {
                title_id: "steam-480".to_owned(),
                display_name: "Spacewar".to_owned(),
                installed_bytes: 100,
                installation_state: limen_core::AppInstallationState::Installed,
                sources: vec!["Steam".into()],
                graphics: Ok(ResolvedGraphicsPreferences {
                    stack: "neptune-dxmt".to_owned(),
                    objective: SelectionObjective::Compatibility,
                    option_values: BTreeMap::default(),
                }),
                uses_title_override: true,
                requested_stack: Some("neptune-dxmt".into()),
                api_routes: vec![],
            }],
        });

        let presentation = LibraryPresentation::from_snapshot(&snapshot);
        assert!(presentation.graphics_stacks[0].contains("Unavailable"));
        assert!(presentation.graphics_stacks[0].contains("KosmicKrisp feature missing"));
        assert!(presentation.titles[0].contains("neptune-dxmt"));
        assert!(presentation.titles[0].contains("for this app"));
    }

    fn title(id: &str, name: &str, state: limen_core::AppInstallationState) -> LibraryTitle {
        LibraryTitle {
            title_id: id.into(),
            display_name: name.into(),
            installed_bytes: 3 * 1024 * 1024 * 1024,
            installation_state: state,
            sources: vec![],
            graphics: Ok(ResolvedGraphicsPreferences {
                stack: "dxvk-kosmickrisp".into(),
                objective: SelectionObjective::Compatibility,
                option_values: BTreeMap::default(),
            }),
            uses_title_override: false,
            requested_stack: None,
            api_routes: vec![crate::library_model::LibraryApiRoute {
                api: "D3D11".into(),
                stack: Some("dxvk-kosmickrisp".into()),
                title_override: false,
            }],
        }
    }

    fn report(titles: Vec<LibraryTitle>) -> LibrarySnapshot {
        LibrarySnapshot::Reported(LibraryReport {
            client: SteamClientEvidence::Installed {
                recorded_account_count: 1,
            },
            installed_bytes: 0,
            graphics_stacks: vec![],
            titles,
        })
    }

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn rows_put_recently_played_first_and_filter_by_name() {
        use limen_core::AppInstallationState::Installed;
        let snapshot = report(vec![
            title("steam-1", "Alpha", Installed),
            title("steam-2", "Beta", Installed),
            title("steam-3", "Gamma", Installed),
        ]);
        let mut live = LibraryLive {
            now_unix: NOW,
            ..LibraryLive::default()
        };
        live.stats.insert(
            "steam-3".into(),
            PlayStats {
                last_played_unix: Some(NOW - 86_400),
                total_seconds: 7_500,
            },
        );
        let rows = library_rows(&snapshot, &live, "");
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["Gamma", "Alpha", "Beta"]
        );
        assert_eq!(rows[0].status, "Played yesterday");
        assert_eq!(rows[1].status, "3.2 GB");
        assert_eq!(library_rows(&snapshot, &live, " bet").len(), 1);
        assert_eq!(library_empty_state(&snapshot, "zzz").0, "No matches");
    }

    #[test]
    fn detail_shows_facts_and_only_one_honest_primary_action() {
        use limen_core::AppInstallationState::{Downloading, Installed, NeedsSetup};
        let mut live = LibraryLive {
            now_unix: NOW,
            ..LibraryLive::default()
        };
        live.stats.insert(
            "steam-1".into(),
            PlayStats {
                last_played_unix: Some(NOW - 3 * 86_400),
                total_seconds: 7_500,
            },
        );
        live.detected_apis
            .insert("steam-1".into(), vec!["d3d11".into()]);
        let detail = library_detail(&title("steam-1", "Alpha", Installed), &live);
        assert_eq!(detail.primary, LibraryPrimary::Play);
        assert_eq!(detail.source, "Steam");
        assert_eq!(
            detail.facts,
            vec![
                ("Last played", "3 days ago".to_owned()),
                ("Play time", "2 h 5 min".to_owned()),
                ("Size", "3.2 GB".to_owned()),
                ("Graphics", "DXVK".to_owned()),
            ]
        );
        live.running.push("steam-1".into());
        assert_eq!(
            library_detail(&title("steam-1", "Alpha", Installed), &live).primary,
            LibraryPrimary::Running
        );
        let downloading = library_detail(&title("steam-2", "Beta", Downloading), &live);
        assert!(!downloading.primary.enabled());
        assert!(downloading.note.unwrap().contains("downloading"));
        let exe = library_detail(&title("exe-1", "Tool", Installed), &live);
        assert_eq!(exe.primary, LibraryPrimary::Unavailable);
        assert_eq!(exe.source, "Added by you");
        live.guest_ready = true;
        assert_eq!(
            library_detail(&title("exe-1", "Tool", Installed), &live).primary,
            LibraryPrimary::Play
        );
        let setup = library_detail(&title("discovery-1", "Launcher", NeedsSetup), &live);
        assert_eq!(setup.primary, LibraryPrimary::ChooseApp);
        assert!(!setup.can_open_settings);
    }

    #[test]
    fn empty_states_name_the_next_step() {
        assert_eq!(
            library_empty_state(&LibrarySnapshot::NotReported, "").1,
            "Start Limen to see the apps installed in it."
        );
        assert!(
            library_empty_state(&report(vec![]), "")
                .1
                .contains("Install apps in Steam")
        );
    }
}
