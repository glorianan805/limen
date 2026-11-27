//! Reviewed startup choices plus one anonymous, all-games daily download.
//! Recommendations never mutate saved preferences. The launch-policy publisher
//! and Settings use this same selector, with the same capability/failure guards.
use anyhow::{Result, ensure};
use limen_core::{
    AppPreferences, GraphicsCatalogue, PreferencesStore, RuntimeCapabilities,
    TitleGraphicsOverrides, TitlePreferences,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const DAY: u64 = 86_400;
static CHANGED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    generated: String,
    window_days: u16,
    games: Vec<Game>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Game {
    steam_app_id: u32,
    #[serde(deserialize_with = "nullable")]
    working: Option<Choice>,
    #[serde(deserialize_with = "nullable")]
    popular: Option<Choice>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    settings: PlayerSettings,
    sessions: u32,
    worked: f64,
    #[serde(deserialize_with = "nullable")]
    median: Option<Band>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlayerSettings {
    #[serde(deserialize_with = "nullable")]
    route: Option<String>,
    #[serde(deserialize_with = "nullable")]
    faster_shader_preparation: Option<bool>,
    #[serde(deserialize_with = "nullable")]
    background_shader_mode: Option<String>,
    #[serde(deserialize_with = "nullable")]
    compute_at_load: Option<bool>,
    #[serde(deserialize_with = "nullable")]
    cold_draws: Option<(String, u8, bool, bool)>,
}
fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
enum Band {
    #[serde(rename = "under-20")]
    Under20,
    #[serde(rename = "20-30")]
    F20,
    #[serde(rename = "30-45")]
    F30,
    #[serde(rename = "45-60")]
    F45,
    #[serde(rename = "60-90")]
    F60,
    #[serde(rename = "90-up")]
    F90,
}
impl Band {
    fn label(self) -> &'static str {
        match self {
            Self::Under20 => "under 20",
            Self::F20 => "20–30",
            Self::F30 => "30–45",
            Self::F45 => "45–60",
            Self::F60 => "60–90",
            Self::F90 => "90+",
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestedList {
    games: Vec<Tested>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tested {
    title_id: String,
    settings: TitleGraphicsOverrides,
    result: TestedResult,
    band: Option<Band>,
    date: String,
    evidence: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TestedResult {
    Runs,
    RunsWithIssues,
}

#[derive(Clone, Debug)]
pub struct Recommendation {
    pub settings: TitleGraphicsOverrides,
    pub source: &'static str,
    pub source_line: String,
    pub route_summary: String,
}

fn tested() -> Result<TestedList> {
    let list: TestedList = toml::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/title-recommendations.toml"
    )))?;
    ensure!(
        list.games.iter().all(|g| g.date.len() == 10
            && Path::new(&g.evidence)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            && !g.evidence.contains('/')
            && !g.evidence.contains("..")),
        "invalid tested-list review reference"
    );
    Ok(list)
}

/// Strict wire shape, bounded counts and identities. Unknown option *values*
/// are retained here and rejected per combination by the catalogue selector.
/// # Errors
/// Rejects oversized, malformed, duplicate or out-of-range documents.
pub fn parse(bytes: &[u8]) -> Result<Document> {
    ensure!(bytes.len() as u64 <= MAX_BYTES, "recommendations too large");
    let doc: Document = serde_json::from_slice(bytes)?;
    ensure!(
        doc.window_days == 90 && doc.games.len() <= 2000,
        "invalid recommendations window or size"
    );
    let time = doc.generated.as_bytes();
    ensure!(
        time.len() == 24
            && time[4] == b'-'
            && time[7] == b'-'
            && time[10] == b'T'
            && time[13] == b':'
            && time[16] == b':'
            && time[19] == b'.'
            && time[23] == b'Z'
            && time
                .iter()
                .enumerate()
                .all(|(i, b)| matches!(i, 4 | 7 | 10 | 13 | 16 | 19 | 23) || b.is_ascii_digit()),
        "invalid generated time"
    );
    let part = |start, end| doc.generated[start..end].parse::<u16>().unwrap_or(0);
    let year = part(0, 4);
    let month = part(5, 7);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    ensure!(
        year > 0
            && (1..=12).contains(&month)
            && (1..=days).contains(&part(8, 10))
            && part(11, 13) < 24
            && part(14, 16) < 60
            && part(17, 19) < 60,
        "invalid generated date"
    );
    let mut ids = BTreeSet::new();
    for game in &doc.games {
        ensure!(
            game.steam_app_id != 0 && game.steam_app_id != 480 && ids.insert(game.steam_app_id),
            "invalid or repeated game"
        );
        for choice in [&game.working, &game.popular].into_iter().flatten() {
            ensure!(
                choice.sessions > 0
                    && choice.worked.is_finite()
                    && (0.0..=1.0).contains(&choice.worked)
                    && choice
                        .settings
                        .route
                        .as_ref()
                        .is_none_or(|route| route.len() <= 80),
                "invalid recommendation counts"
            );
        }
        ensure!(
            game.working.as_ref().is_none_or(|c| c.worked > 0.0),
            "nonworking recommendation"
        );
    }
    Ok(doc)
}

impl PlayerSettings {
    fn overrides(&self, catalogue: &GraphicsCatalogue) -> Option<TitleGraphicsOverrides> {
        let stack = catalogue
            .stacks
            .iter()
            .find(|s| Some(s.id.as_str()) == self.route.as_deref())?;
        let background_shader_mode = match self.background_shader_mode.as_deref() {
            None => None,
            Some("off") => Some(limen_core::BackgroundShaderMode::Off),
            Some("on") => Some(limen_core::BackgroundShaderMode::On),
            Some("auto") => Some(limen_core::BackgroundShaderMode::Auto),
            Some(_) => return None,
        };
        let cold_draws = if let Some((mode, wait_ms, repeated_targets_only, skip_occlusion)) =
            &self.cold_draws
        {
            if ![0, 1, 2, 5, 10, 16, 33, 100].contains(wait_ms) {
                return None;
            }
            Some(limen_core::ColdDrawPolicy {
                mode: match mode.as_str() {
                    "off" => limen_core::ColdDrawMode::Off,
                    "skip-until-ready" => limen_core::ColdDrawMode::SkipUntilReady,
                    "bounded" => limen_core::ColdDrawMode::Bounded,
                    _ => return None,
                },
                wait_ms: *wait_ms,
                repeated_targets_only: *repeated_targets_only,
                skip_occlusion: *skip_occlusion,
            })
        } else {
            None
        };
        Some(TitleGraphicsOverrides {
            api_stacks: stack
                .requirements
                .api_families
                .iter()
                .filter(|api| !stack.api_blockers.contains_key(api))
                .map(|api| (*api, stack.id.clone()))
                .collect(),
            faster_shader_preparation: self.faster_shader_preparation,
            background_shader_mode,
            compute_at_load: self.compute_at_load,
            cold_draws,
            ..Default::default()
        })
    }
}

/// Saved explicit choices mean Customize. Empty/default records still inherit.
#[must_use]
pub fn customized(title: Option<&TitlePreferences>) -> bool {
    title.is_some_and(|t| t.graphics != TitleGraphicsOverrides::default())
}

fn supported(
    settings: &TitleGraphicsOverrides,
    title_id: &str,
    catalogue: &GraphicsCatalogue,
    app: &AppPreferences,
    caps: Option<&RuntimeCapabilities>,
    sessions: &[crate::telemetry::SessionRecord],
    menu: Option<&crate::settings_model::SettingsModel>,
) -> bool {
    !settings.api_stacks.is_empty()
        && settings.api_stacks.iter().all(|(api, id)| {
            catalogue.stacks.iter().any(|s| {
                &s.id == id
                    && s.launchable
                    && s.requirements.api_families.contains(api)
                    && !s.api_blockers.contains_key(api)
                    && crate::vm_service::api_route_warning(*api, id).is_none()
                    && crate::vm_service::player_api_route(s, *api)
                    && menu.is_none_or(|m| m.api_stack_rejection(*api, s).is_none())
                    && crate::vm_service::desktop_api_route_compatible(
                        app.graphics.desktop,
                        *api,
                        s,
                    )
                    && caps.is_none_or(|c| catalogue.stack_capability_rejections(s, c).is_empty())
                    && !crate::game_settings::failed_on_route(sessions, title_id, id, *api)
            })
        })
        && limen_core::resolve_graphics_preferences(
            catalogue,
            app,
            Some(&TitlePreferences {
                schema_version: 1,
                title_id: title_id.into(),
                graphics: settings.clone(),
            }),
        )
        .is_ok()
}

fn select(
    title_id: &str,
    doc: Option<&Document>,
    catalogue: &GraphicsCatalogue,
    app: &AppPreferences,
    caps: Option<&RuntimeCapabilities>,
    sessions: &[crate::telemetry::SessionRecord],
    menu: Option<&crate::settings_model::SettingsModel>,
) -> Option<Recommendation> {
    let player = doc
        .and_then(|d| {
            d.games
                .iter()
                .find(|g| title_id == format!("steam-{}", g.steam_app_id))
        })
        .and_then(|g| g.working.as_ref())
        .and_then(|c| Some((c, c.settings.overrides(catalogue)?)))
        .filter(|(_, s)| supported(s, title_id, catalogue, app, caps, sessions, menu));
    let tested = tested()
        .ok()?
        .games
        .into_iter()
        .find(|g| g.title_id == title_id)
        .filter(|g| supported(&g.settings, title_id, catalogue, app, caps, sessions, menu));
    let use_player = player
        .as_ref()
        .is_some_and(|(c, _)| c.sessions >= 20 || tested.is_none());
    let (settings, source, mut line, band) = if use_player {
        let (c, s) = player?;
        (
            s,
            "players",
            format!(
                "Worked in {:.0}% of {} players' sessions.",
                c.worked * 100.0,
                c.sessions
            ),
            c.median,
        )
    } else {
        let t = tested?;
        (
            t.settings,
            "tested",
            match t.result {
                TestedResult::Runs => "Tested by Limen.",
                TestedResult::RunsWithIssues => "Tested by Limen. Runs with some issues.",
            }
            .into(),
            t.band,
        )
    };
    if let Some(band) = band {
        use std::fmt::Write;
        let _ = write!(line, " Usually {} fps.", band.label());
    }
    let labels: BTreeSet<_> = settings
        .api_stacks
        .iter()
        .filter_map(|(api, id)| {
            catalogue
                .stacks
                .iter()
                .find(|s| &s.id == id)
                .map(|s| crate::settings_model::api_stack_label(*api, s))
        })
        .collect();
    Some(Recommendation {
        settings,
        source,
        source_line: line,
        route_summary: labels.into_iter().collect::<Vec<_>>().join("; "),
    })
}

fn cache_name() -> &'static str {
    #[cfg(feature = "developer-tools")]
    if std::env::var_os("LIMEN_DEVELOPER_RECOMMENDATIONS").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        return "developer-title-recommendations";
    }
    "title-recommendations"
}
fn cache_path(root: &Path) -> PathBuf {
    root.join("cache").join(format!("{}.json", cache_name()))
}
fn read_document(root: &Path) -> Option<Document> {
    let path = cache_path(root);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    parse(&fs::read(path).ok()?).ok()
}

/// Local-only selection; never waits for a network request.
/// # Errors
/// Returns a preference or history read error.
pub fn recommendation(
    root: &Path,
    title_id: &str,
    catalogue: &GraphicsCatalogue,
    caps: Option<&RuntimeCapabilities>,
) -> Result<Option<Recommendation>> {
    let app = PreferencesStore::new(root.to_owned())?.load_app()?;
    let sessions = crate::telemetry_store::TelemetryStore::open(root)?.sessions()?;
    let menu = availability_menu(root, caps)?;
    Ok(select(
        title_id,
        read_document(root).as_ref(),
        catalogue,
        &app,
        caps,
        &sessions,
        menu.as_ref(),
    ))
}

fn availability_menu(
    root: &Path,
    caps: Option<&RuntimeCapabilities>,
) -> Result<Option<crate::settings_model::SettingsModel>> {
    let resources = std::env::current_exe()
        .ok()
        .and_then(|path| crate::bundle_resources::BundleResources::from_executable(&path).ok());
    let Some(resources) = resources else {
        return Ok(None);
    };
    let mut menu = crate::settings_model::SettingsModel::open(
        root.to_owned(),
        &resources.graphics_catalogue(),
    )?;
    menu.set_capabilities(caps);
    Ok(Some(menu))
}

/// Resolve without saving; explicit player overrides always win.
/// # Errors
/// Returns malformed saved preferences or history errors.
pub fn effective_title(
    root: &Path,
    title_id: &str,
    catalogue: &GraphicsCatalogue,
    caps: Option<&RuntimeCapabilities>,
) -> Result<Option<TitlePreferences>> {
    let saved = PreferencesStore::new(root.to_owned())?.load_title(title_id)?;
    if customized(saved.as_ref()) {
        return Ok(saved);
    }
    Ok(
        recommendation(root, title_id, catalogue, caps)?.map(|r| TitlePreferences {
            schema_version: 1,
            title_id: title_id.into(),
            graphics: r.settings,
        }),
    )
}

/// Include titles without a preference directory, so Steam/desktop launches
/// get recommendations too, rather than only Library's Play button.
pub(crate) fn title_ids(root: &Path) -> Vec<String> {
    let mut ids: BTreeSet<_> = tested()
        .map(|t| t.games.into_iter().map(|g| g.title_id).collect())
        .unwrap_or_default();
    if let Some(doc) = read_document(root) {
        ids.extend(
            doc.games
                .into_iter()
                .map(|g| format!("steam-{}", g.steam_app_id)),
        );
    }
    ids.into_iter().collect()
}

pub(crate) fn all(
    root: &Path,
    catalogue: &GraphicsCatalogue,
    caps: Option<&RuntimeCapabilities>,
) -> Result<std::collections::BTreeMap<String, Recommendation>> {
    let app = PreferencesStore::new(root.to_owned())?.load_app()?;
    let sessions = crate::telemetry_store::TelemetryStore::open(root)?.sessions()?;
    let doc = read_document(root);
    let menu = availability_menu(root, caps)?;
    Ok(title_ids(root)
        .into_iter()
        .filter_map(|id| {
            select(
                &id,
                doc.as_ref(),
                catalogue,
                &app,
                caps,
                &sessions,
                menu.as_ref(),
            )
            .map(|r| (id, r))
        })
        .collect())
}

#[must_use]
pub fn take_changed() -> bool {
    CHANGED.swap(false, Ordering::AcqRel)
}

fn fresh(last: u64, now: u64) -> bool {
    now >= last && now - last < DAY
}
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn refresh_once(root: &Path, now: u64, download: impl FnOnce() -> Result<()>) -> Result<bool> {
    let marker = root
        .join("cache")
        .join(format!("{}-attempt.json", cache_name()));
    let last = fs::read(&marker)
        .ok()
        .and_then(|s| serde_json::from_slice::<u64>(&s).ok())
        .unwrap_or(0);
    if fresh(last, now) {
        return Ok(false);
    }
    crate::private_storage::private_dir(&root.join("cache"))?;
    // Persist attempts, including failures, to avoid retry storms on restarts.
    crate::telemetry_store::atomic_json(&marker, &now)?;
    download()?;
    Ok(true)
}

fn fetch(root: &Path, endpoint: &str, token: Option<&str>) -> Result<()> {
    crate::telemetry_store::validate_endpoint(endpoint)?;
    let dir = root.join("cache");
    crate::private_storage::private_dir(&dir)?;
    let temporary = tempfile::NamedTempFile::new_in(&dir)?;
    let mut command = limen_host_tools::env::command("/usr/bin/curl");
    command
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--connect-timeout",
            "5",
            "--max-time",
            "15",
            "--max-redirs",
            "0",
            "--max-filesize",
            &MAX_BYTES.to_string(),
            "--output",
        ])
        .arg(temporary.path())
        .args(["--write-out", "%{http_code}"]);
    if let Some(token) = token {
        ensure!(
            token.len() >= 32 && token.len() <= 512 && !token.chars().any(char::is_control),
            "invalid developer token"
        );
        // Secret travels through stdin, never argv, logs, or the cache.
        command.args(["--header", "@-"]);
    }
    command.arg(endpoint);
    let header = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\n"));
    let status = crate::telemetry_store::run_curl(
        &mut command,
        header.as_bytes(),
        &|| true,
        Duration::from_secs(16),
    )?;
    ensure!(status == 200, "recommendations download failed");
    let mut bytes = Vec::new();
    temporary
        .reopen()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    parse(&bytes)?;
    temporary.persist(cache_path(root))?;
    CHANGED.store(true, Ordering::Release);
    Ok(())
}

/// One independent background reader per app-state root, including when
/// sharing is off. Startup and subsequent attempts are at most once per day;
/// failures retain the last good document. No UI or launch waits on curl.
pub fn start(root: PathBuf) {
    let Some(base) = crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT
        .and_then(|s| s.strip_suffix("/v1/events"))
    else {
        return;
    };
    let endpoint = format!("{base}/v1/recommendations");
    let _ = std::thread::Builder::new()
        .name("limen-recommendations".into())
        .spawn(move || {
            loop {
                let now = unix_now();
                let _ = refresh_once(&root, now, || {
                    #[cfg(feature = "developer-tools")]
                    let admin = developer_token();
                    #[cfg(not(feature = "developer-tools"))]
                    let admin: Option<String> = None;
                    let address = if admin.is_some() {
                        endpoint.replace("/v1/recommendations", "/v1/admin/recommendations")
                    } else {
                        endpoint.clone()
                    };
                    fetch(&root, &address, admin.as_deref())
                });
                std::thread::sleep(Duration::from_secs(60));
            }
        });
}

#[cfg(feature = "developer-tools")]
fn developer_token() -> Option<String> {
    if std::env::var_os("LIMEN_DEVELOPER_RECOMMENDATIONS").as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        return None;
    }
    let path = PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/Application Support/LimenDeveloper/telemetry-admin-token");
    let mut bytes = String::new();
    fs::File::open(path)
        .ok()?
        .take(513)
        .read_to_string(&mut bytes)
        .ok()?;
    Some(bytes.trim().to_owned())
}

/// Developer-only synchronous check, for an explicitly named disposable root.
/// The public and admin copies use different cache names; releases compile
/// neither this entry point nor the token reader.
/// # Errors
/// Returns invalid-root, missing-endpoint, network or strict-document failures.
#[cfg(feature = "developer-tools")]
pub fn developer_refresh(root: &Path) -> Result<()> {
    ensure!(root.is_absolute(), "provide an absolute app-state root");
    let base = crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT
        .and_then(|s| s.strip_suffix("/v1/events"))
        .ok_or_else(|| anyhow::anyhow!("build has no service address"))?;
    let admin = developer_token();
    let endpoint = format!(
        "{base}/v1/{}recommendations",
        if admin.is_some() { "admin/" } else { "" }
    );
    refresh_once(root, unix_now(), || {
        fetch(root, &endpoint, admin.as_deref())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use limen_core::{DesktopProfile, GraphicsApiFamily};
    use serde_json::json;

    fn catalogue() -> GraphicsCatalogue {
        GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap()
    }
    fn app() -> AppPreferences {
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        app
    }
    fn document(id: u32, sessions: u32, route: &str) -> Document {
        parse(&serde_json::to_vec(&json!({"generated":"2026-11-03T12:00:00.000Z", "window_days":90,"games":[{"steam_app_id":id,"popular":null,"working":{
            "settings":{"route":route,"faster_shader_preparation":true,"background_shader_mode":"off","compute_at_load":null,"cold_draws":["bounded",10,false,false]},
            "sessions":sessions,"worked":0.8,"median":"45-60"
        }}]})).unwrap()).unwrap()
    }
    #[test]
    fn tested_list_matches_the_product_catalogue_and_repository_evidence() {
        let cat = catalogue();
        let app = app();
        let mut ids = BTreeSet::new();
        let original: TestedList =
            toml::from_str(include_str!("../../../config/title-recommendations.toml")).unwrap();
        let compiled = tested().unwrap();
        assert_eq!(compiled.games.len(), original.games.len());
        for (game, built) in original.games.into_iter().zip(compiled.games) {
            assert_eq!(game.settings, built.settings);
            assert_eq!(
                Path::new(&game.evidence).file_name().unwrap(),
                built.evidence.as_str()
            );
            assert!(ids.insert(game.title_id.clone()));
            assert!(crate::game_settings::valid_title(&game.title_id));
            assert!(
                supported(&game.settings, &game.title_id, &cat, &app, None, &[], None),
                "{}",
                game.title_id
            );
            assert_eq!(game.date.len(), 10);
            assert!(
                !game.evidence.contains('/')
                    || Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../..")
                        .join(game.evidence)
                        .is_file()
            );
        }
    }
    #[test]
    fn precedence_players_twenty_then_tested_then_small_players_then_defaults() {
        let cat = catalogue();
        let app = app();
        let low = document(238_960, 19, "dxvk-moltenvk");
        let high = document(238_960, 20, "dxvk-moltenvk");
        assert_eq!(
            select("steam-238960", Some(&low), &cat, &app, None, &[], None)
                .unwrap()
                .source,
            "tested"
        );
        let selected = select("steam-238960", Some(&high), &cat, &app, None, &[], None).unwrap();
        assert_eq!(selected.source, "players");
        assert_eq!(
            selected.source_line,
            "Worked in 80% of 20 players' sessions. Usually 45–60 fps."
        );
        assert_eq!(
            select(
                "steam-7",
                Some(&document(7, 5, "dxvk-moltenvk")),
                &cat,
                &app,
                None,
                &[],
                None
            )
            .unwrap()
            .source,
            "players"
        );
        assert!(select("steam-8", None, &cat, &app, None, &[], None).is_none());
    }
    #[test]
    fn unknown_unavailable_or_unoffered_settings_are_ignored_without_coercion() {
        let cat = catalogue();
        let app = app();
        for route in ["unknown-route", "dxmt", "dxvk-lavapipe"] {
            assert!(
                select(
                    "steam-7",
                    Some(&document(7, 20, route)),
                    &cat,
                    &app,
                    None,
                    &[],
                    None
                )
                .is_none(),
                "{route}"
            );
        }
        let mut doc = document(7, 20, "dxvk-moltenvk");
        doc.games[0].working.as_mut().unwrap().settings.route = None;
        let bytes = serde_json::to_vec(&doc).unwrap();
        assert!(parse(&bytes).is_ok());
        assert!(select("steam-7", Some(&doc), &cat, &app, None, &[], None).is_none());
        doc.games[0].working.as_mut().unwrap().settings.route = Some("dxvk-moltenvk".into());
        doc.games[0]
            .working
            .as_mut()
            .unwrap()
            .settings
            .background_shader_mode = Some("future".into());
        assert!(select("steam-7", Some(&doc), &cat, &app, None, &[], None).is_none());
        let caps: RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        let mut broken = cat.clone();
        broken
            .stacks
            .iter_mut()
            .find(|s| s.id == "dxvk-moltenvk")
            .unwrap()
            .launchable = false;
        assert!(
            select(
                "steam-7",
                Some(&document(7, 20, "dxvk-moltenvk")),
                &broken,
                &app,
                Some(&caps),
                &[],
                None
            )
            .is_none()
        );
    }
    #[test]
    fn custom_choices_win_and_reset_returns_to_recommendations_without_saving_them() {
        let root = tempfile::tempdir().unwrap();
        let cat = catalogue();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        store.save_app(&app()).unwrap();
        let saved = TitlePreferences {
            schema_version: 1,
            title_id: "steam-238960".into(),
            graphics: TitleGraphicsOverrides {
                api_stacks: [(GraphicsApiFamily::D3d11, "dxvk-moltenvk".into())].into(),
                ..Default::default()
            },
        };
        store.save_title(&saved).unwrap();
        assert_eq!(
            effective_title(root.path(), &saved.title_id, &cat, None).unwrap(),
            Some(saved.clone())
        );
        store.remove_title(&saved.title_id).unwrap();
        assert_eq!(
            effective_title(root.path(), &saved.title_id, &cat, None)
                .unwrap()
                .unwrap()
                .graphics
                .api_stacks[&GraphicsApiFamily::D3d11],
            "dxvk-kosmickrisp"
        );
        assert!(store.load_title(&saved.title_id).unwrap().is_none());
    }
    #[test]
    fn a_known_failed_recommendation_is_ignored_and_explicit_off_stays_custom() {
        use crate::telemetry::{
            Outcome, OutcomeEvent, Performance, RouteSummary, SessionIdentity, SessionRecord,
        };
        let sessions = [SessionRecord {
            schema_version: 1,
            finalized: true,
            session_id: "a".repeat(32),
            started_unix_seconds: 100,
            duration_ms: 1000,
            identity: SessionIdentity {
                steam_app_id: Some(238_960),
                executable_name: None,
                executable_sha256: None,
                process_role: "game".into(),
            },
            route: RouteSummary {
                actual: [("stack".into(), "dxvk-kosmickrisp".into())].into(),
                ..Default::default()
            },
            versions: std::collections::BTreeMap::default(),
            outcomes: vec![OutcomeEvent {
                class: Outcome::GameCrash,
                elapsed_ms: 1000,
                evidence: "fixture".into(),
            }],
            windows_exception: None,
            performance: Performance::default(),
            wsi: None,
            unavailable: vec![],
        }];
        assert!(
            select(
                "steam-238960",
                None,
                &catalogue(),
                &app(),
                None,
                &sessions,
                None
            )
            .is_none()
        );
        let mut saved = TitlePreferences {
            schema_version: 1,
            title_id: "steam-238960".into(),
            graphics: TitleGraphicsOverrides::default(),
        };
        assert!(!customized(Some(&saved)));
        saved.graphics.background_shader_mode = Some(limen_core::BackgroundShaderMode::Off);
        assert!(customized(Some(&saved)));
    }
    #[test]
    fn strict_shape_limits_values_and_duplicate_ids() {
        let good = serde_json::to_value(document(7, 20, "dxvk-moltenvk")).unwrap();
        for bad in [
            {
                let mut v = good.clone();
                v["extra"] = true.into();
                v
            },
            {
                let mut v = good.clone();
                v["games"][0]["working"]["settings"]["extra"] = true.into();
                v
            },
            {
                let mut v = good.clone();
                v["games"][0]["working"]["sessions"] = 0.into();
                v
            },
            {
                let mut v = good.clone();
                v["games"][0]["working"]["worked"] = 1.01.into();
                v
            },
            {
                let mut v = good.clone();
                v["games"][0]["working"]
                    .as_object_mut()
                    .unwrap()
                    .remove("median");
                v
            },
            {
                let mut v = good.clone();
                v["games"][0]["working"]["median"] = "future".into();
                v
            },
            {
                let mut v = good.clone();
                v["games"]
                    .as_array_mut()
                    .unwrap()
                    .push(good["games"][0].clone());
                v
            },
        ] {
            assert!(parse(&serde_json::to_vec(&bad).unwrap()).is_err(), "{bad}");
        }
        assert!(parse(&vec![b' '; usize::try_from(MAX_BYTES).unwrap() + 1]).is_err());
    }
    #[test]
    fn cache_age_and_failed_download_keep_the_previous_document() {
        let root = tempfile::tempdir().unwrap();
        let now = 10 * DAY;
        crate::private_storage::private_dir(&root.path().join("cache")).unwrap();
        let old = document(7, 20, "dxvk-moltenvk");
        crate::telemetry_store::atomic_json(&cache_path(root.path()), &old).unwrap();
        assert!(refresh_once(root.path(), now, || anyhow::bail!("offline")).is_err());
        assert_eq!(
            read_document(root.path()).unwrap().games[0]
                .working
                .as_ref()
                .unwrap()
                .sessions,
            20
        );
        assert!(!refresh_once(root.path(), now + DAY - 1, || panic!("early retry")).unwrap());
        assert!(refresh_once(root.path(), now + DAY, || Ok(())).unwrap());
        assert!(!fresh(now + 1, now));
        fs::write(cache_path(root.path()), b"malformed").unwrap();
        assert!(read_document(root.path()).is_none());
    }
    #[test]
    fn steam_and_desktop_launches_publish_recommendations_without_saved_overrides() {
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let app = app();
        store.save_app(&app).unwrap();
        let disk = root.path().join("machine.ext4");
        let share = crate::vm_service::guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        fs::write(
            share.join(crate::vm_service::GRAPHICS_ROUTES_FILE),
            format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop),
        )
        .unwrap();
        crate::title_routes::publish(root.path(), &disk, &catalogue()).unwrap();
        let snapshot: serde_json::Value = serde_json::from_slice(
            &fs::read(share.join(crate::title_routes::TITLE_ROUTES_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            snapshot["titles"]["238960"]["profiles"]["LIMEN_API_D3D11_PROFILE"],
            "dxvk-kosmickrisp"
        );
        assert!(!store.titles_directory().exists());
    }
}
