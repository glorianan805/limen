//! Small data-only launch requests on the Settings and Control shares.
//! Guest filenames never become host paths; replies are scoped to a launch nonce.
//!
//! The Control share is guest-writable. Its record directories and files are
//! read with `limen_core::beneath`: from the host-owned share root, one
//! no-follow component at a time, each record a regular file read with a
//! hard size limit, and each listing capped before anything is sorted. A
//! malformed record is skipped; it never stops the other records.
use anyhow::{Context, Result, ensure};
use limen_core::beneath;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs, io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Largest observation or route-prompt record the guest may hand the Mac.
const MAX_RECORD_BYTES: u64 = 16 * 1024;
/// Entries read from one record directory before the rest are ignored.
const MAX_RECORD_ENTRIES: usize = 2048;
/// Newest route prompts examined per poll.
const MAX_PROMPTS_CHECKED: usize = 256;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedTitle {
    pub title_id: String,
    pub name: String,
    pub apis: Vec<String>,
    #[serde(default)]
    pub process_apis: Vec<Vec<String>>,
}

#[must_use]
pub fn valid_title(id: &str) -> bool {
    crate::vm_service::steam_app_id(id).is_ok() || crate::title_routes::valid_executable_id(id)
}

fn read_small<T: serde::de::DeserializeOwned>(dir: &OwnedFd, name: &OsStr) -> Result<T> {
    Ok(serde_json::from_slice(&beneath::read_file(
        dir,
        name,
        MAX_RECORD_BYTES,
    )?)?)
}

/// Open the guest-written record directory `name` on the Control share.
/// `None` when the share or the directory does not exist yet.
fn control_records(disk: &Path, name: &str) -> Result<Option<OwnedFd>> {
    let root = match beneath::open_root(&crate::vm_service::guest_control_dir(disk)) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match beneath::open_dir(&root, OsStr::new(name)) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(anyhow::Error::from(error).context(format!("invalid {name} record directory")))
        }
    }
}

/// # Errors
/// Returns filesystem errors for the record directory itself; malformed
/// records are skipped.
pub fn observations(disk: &Path) -> Result<Vec<ObservedTitle>> {
    let Some(dir) = control_records(disk, "titles")? else {
        return Ok(Vec::new());
    };
    let mut titles = Vec::new();
    for entry in beneath::list(&dir, MAX_RECORD_ENTRIES)?.entries {
        let Ok(title) = read_small::<ObservedTitle>(&dir, &entry.name) else {
            continue;
        };
        if valid_title(&title.title_id)
            && title.name.len() <= 120
            && !title.name.chars().any(char::is_control)
            && title.apis.len() <= 7
            && title.apis.iter().all(|s| {
                matches!(
                    s.as_str(),
                    "d3d8" | "d3d9" | "d3d10" | "d3d11" | "d3d12" | "opengl" | "vulkan"
                )
            })
            && title.process_apis.len() <= 16
            && title
                .process_apis
                .iter()
                .all(|group| group.len() <= 7 && group.iter().all(|api| api_family(api).is_some()))
        {
            titles.push(title);
        }
    }
    Ok(titles)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePrompt {
    pub title_id: String,
    pub requested: String,
    pub alternative: String,
    #[serde(default = "default_api")]
    pub api: String,
}

fn default_api() -> String {
    "d3d11".into()
}

#[must_use]
pub fn api_family(name: &str) -> Option<limen_core::GraphicsApiFamily> {
    crate::settings_model::API_FAMILIES
        .into_iter()
        .find(|api| format!("{api:?}").eq_ignore_ascii_case(name))
}

/// Shared D3D10/11 DLL family required by an observed mixed-API title.
/// This recommends a choice; it never applies one or claims it works.
#[must_use]
pub fn coherent_shared_stack(apis: &[String], p10: &str, p11: &str, p12: &str) -> Option<String> {
    let uses = |api| apis.iter().any(|s| s == api);
    if uses("d3d12") {
        if let Some(lane) = p12.strip_prefix("vkd3d-proton-") {
            Some(format!("dxvk-{lane}"))
        } else {
            p12.strip_prefix("wine-vkd3d-").map(|lane| {
                if lane == "lavapipe" {
                    "wined3d-llvmpipe".into()
                } else {
                    format!("wined3d-zink-{lane}")
                }
            })
        }
    } else if uses("d3d10") && uses("d3d11") {
        Some(if p11 == "dxmt" { p10 } else { p11 }.into())
    } else {
        None
    }
}

pub struct PendingPrompt {
    pub token: String,
    pub request: RoutePrompt,
    pub response: PathBuf,
}

/// Unioned title APIs don't imply a shared process (a launcher may use D3D12).
#[must_use]
pub fn conflicting_shared_stack(
    groups: &[Vec<String>],
    api: limen_core::GraphicsApiFamily,
    current: &str,
    p10: &str,
    p11: &str,
    p12: &str,
) -> Option<String> {
    if !matches!(
        api,
        limen_core::GraphicsApiFamily::D3d10 | limen_core::GraphicsApiFamily::D3d11
    ) {
        return None;
    }
    let name = format!("{api:?}").to_ascii_lowercase();
    groups
        .iter()
        .filter(|group| group.contains(&name))
        .find_map(|group| {
            coherent_shared_stack(group, p10, p11, p12).filter(|required| required != current)
        })
}

/// Session version key holding the runtime build a session ran on.
pub const RUNTIME_BUILD_KEY: &str = "runtime-build";

/// A failed route is a reason to ask, never evidence that another route works.
///
/// Only the newest finished session on the route counts, and only when it ran
/// on the runtime build of the newest recorded session: a later clean exit or
/// a runtime update retires an old failure (a 24 Oct RE4 timeout kept asking
/// on 7 Nov although later builds had changed the D3D12 path).
#[must_use]
pub fn failed_on_route(
    sessions: &[crate::telemetry::SessionRecord],
    title: &str,
    stack: &str,
    api: limen_core::GraphicsApiFamily,
) -> bool {
    use crate::telemetry::Outcome;
    fn build(s: &crate::telemetry::SessionRecord) -> Option<&String> {
        s.versions.get(RUNTIME_BUILD_KEY)
    }
    let appid = crate::vm_service::steam_app_id(title).ok();
    let family = if stack.starts_with("dxvk") || stack.starts_with("vkd3d-proton") {
        "dxvk"
    } else if stack == "dxmt" {
        "dxmt"
    } else if stack.starts_with("wined3d") || stack.starts_with("wine-vkd3d") || stack == "llvmpipe"
    {
        "wined3d"
    } else {
        "unknown"
    };
    let device = if stack.contains("kosmickrisp") {
        "kosmickrisp"
    } else if stack.contains("moltenvk") {
        "moltenvk"
    } else if stack.ends_with("-lavapipe") {
        "lavapipe"
    } else {
        ""
    };
    let current_build = sessions
        .iter()
        .max_by_key(|s| s.started_unix_seconds)
        .and_then(build);
    let failed = |s: &crate::telemetry::SessionRecord| {
        s.outcomes.iter().any(|e| {
            matches!(
                e.class,
                Outcome::LaunchFailure
                    | Outcome::GameCrash
                    | Outcome::Hang
                    | Outcome::RendererFailure
            )
        })
    };
    let decisive = |s: &crate::telemetry::SessionRecord| {
        failed(s) || s.outcomes.iter().any(|e| e.class == Outcome::CleanExit)
    };
    sessions
        .iter()
        .filter(|s| {
            appid.is_some() && s.identity.steam_app_id == appid
                || s.route
                    .requested
                    .get("title_id")
                    .is_some_and(|id| id == title)
        })
        .filter(|s| {
            s.route
                .actual
                .get("stack")
                .is_some_and(|actual| actual == stack)
                || s.route.actual.values().any(|actual| {
                    if !actual.starts_with(&format!("{family}|{device}|")) {
                        return false;
                    }
                    let reason = actual.rsplit('|').next().unwrap_or_default();
                    match api {
                        limen_core::GraphicsApiFamily::D3d11 => {
                            reason == "d3d11-selection" || reason.starts_with("mixed-apis")
                        }
                        limen_core::GraphicsApiFamily::D3d10 => {
                            reason == "d3d10-selection" || reason.starts_with("mixed-apis")
                        }
                        limen_core::GraphicsApiFamily::D3d12 => reason == "d3d12-dxgi-rule",
                        _ => false,
                    }
                })
        })
        .filter(|s| s.finalized && decisive(s))
        .max_by_key(|s| s.started_unix_seconds)
        .is_some_and(|s| failed(s) && build(s) == current_build)
}

/// A replacement for a failed route that keeps every shared D3D10/11 DLL
/// family coherent with the title's other routes. A D3D12 game's secondary
/// D3D11 device must stay on the D3D12 lane, so no D3D11-only switch is offered.
#[must_use]
pub fn coherent_alternative<'a>(
    choices: &'a [(String, String)],
    requested: &str,
    api: limen_core::GraphicsApiFamily,
    process_apis: &[Vec<String>],
    current: [&str; 3],
) -> Option<&'a str> {
    use limen_core::GraphicsApiFamily as Api;
    let fits = |id: &str| {
        let [mut p10, mut p11, mut p12] = current;
        match api {
            Api::D3d10 => p10 = id,
            Api::D3d11 => p11 = id,
            Api::D3d12 => p12 = id,
            _ => {}
        }
        conflicting_shared_stack(process_apis, Api::D3d10, p10, p10, p11, p12).is_none()
            && conflicting_shared_stack(process_apis, Api::D3d11, p11, p10, p11, p12).is_none()
    };
    let usable = |(id, label): &&(String, String)| {
        !id.is_empty() && id != requested && label != "Saved Choice Unavailable" && fits(id)
    };
    choices
        .iter()
        .filter(usable)
        .find(|(id, _)| id.starts_with("dxvk"))
        .or_else(|| choices.iter().find(usable))
        .map(|(id, _)| id.as_str())
}

/// # Errors
/// Returns a history read error. Only actually observed routes enter this map.
pub fn failed_routes(
    root: &Path,
    catalogue: &limen_core::GraphicsCatalogue,
) -> Result<std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<String>>>> {
    let sessions = crate::telemetry_store::TelemetryStore::open(root)?.sessions()?;
    let mut failed = std::collections::BTreeMap::new();
    for title in sessions
        .iter()
        .filter_map(|s| {
            s.identity
                .steam_app_id
                .map(|id| format!("steam-{id}"))
                .or_else(|| {
                    s.route
                        .requested
                        .get("title_id")
                        .filter(|id| valid_title(id))
                        .cloned()
                })
        })
        .collect::<std::collections::BTreeSet<_>>()
    {
        let id = title;
        let mut apis = std::collections::BTreeMap::new();
        for api in crate::settings_model::API_FAMILIES {
            let routes: Vec<_> = catalogue
                .stacks
                .iter()
                .filter(|s| {
                    s.requirements.api_families.contains(&api)
                        && failed_on_route(&sessions, &id, &s.id, api)
                })
                .map(|s| s.graphics_profile.clone())
                .collect();
            if !routes.is_empty() {
                apis.insert(format!("{api:?}").to_uppercase(), routes);
            }
        }
        if !apis.is_empty() {
            failed.insert(id, apis);
        }
    }
    Ok(failed)
}

/// One-launch choices expire and are consumed once in the guest. They don't
/// turn an unchecked Remember box into a persistent title override.
/// # Errors
/// Returns a preference-share write error.
pub fn queue_once(
    disk: &Path,
    title: &str,
    api: limen_core::GraphicsApiFamily,
    profile: &str,
) -> Result<()> {
    ensure!(valid_title(title), "invalid title");
    let dir = crate::vm_service::guest_settings_dir(disk);
    fs::create_dir_all(&dir)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    let token = file
        .path()
        .file_name()
        .context("missing nonce")?
        .to_string_lossy()
        .into_owned();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs();
    let value = serde_json::json!({"token":token,"expires":now + 120,"profile":profile,"api":format!("{api:?}").to_uppercase()});
    std::io::Write::write_all(&mut file, &serde_json::to_vec(&value)?)?;
    file.persist(dir.join(format!("route-once-{title}.json")))?;
    Ok(())
}

/// # Errors
/// Returns filesystem errors for the prompt directory itself. Malformed, old,
/// oversized or unscoped requests are skipped.
pub fn pending(disk: &Path) -> Result<Option<PendingPrompt>> {
    let Some(directory) = control_records(disk, "route-prompts")? else {
        return Ok(None);
    };
    // Cap the listing, keep only well-formed names, and only then stat and
    // sort, newest first.
    let mut candidates = Vec::new();
    for entry in beneath::list(&directory, MAX_RECORD_ENTRIES)?.entries {
        let Some(token) = entry.name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        if token.len() != 32 || !token.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(info) = beneath::stat(&directory, &entry.name) else {
            continue;
        };
        if info.kind == beneath::Kind::File {
            candidates.push((info.modified, token.to_owned()));
        }
    }
    candidates.sort_by(|left, right| right.cmp(left));
    for (modified, token) in candidates.into_iter().take(MAX_PROMPTS_CHECKED) {
        let response =
            crate::vm_service::guest_settings_dir(disk).join(format!("route-answer-{token}"));
        if response.exists() {
            continue;
        }
        if SystemTime::now()
            .duration_since(modified)
            .unwrap_or(Duration::MAX)
            > Duration::from_secs(120)
        {
            continue;
        }
        let Ok(request) =
            read_small::<RoutePrompt>(&directory, OsStr::new(&format!("{token}.json")))
        else {
            continue;
        };
        if !valid_title(&request.title_id)
            || request.requested.len() > 80
            || request.alternative.len() > 80
        {
            continue;
        }
        return Ok(Some(PendingPrompt {
            token,
            request,
            response,
        }));
    }
    Ok(None)
}

impl PendingPrompt {
    /// # Errors
    /// Returns a filesystem error; never writes a partial answer.
    pub fn answer(&self, switch: bool) -> Result<()> {
        self.answer_profile(switch, "")
    }

    /// # Errors
    /// Returns a share write failure; profile comes only from the catalogue.
    pub fn answer_profile(&self, switch: bool, profile: &str) -> Result<()> {
        let dir = self.response.parent().context("answer has no directory")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        let response = if switch && !profile.is_empty() {
            format!("S\n{profile}")
        } else if switch {
            "S".into()
        } else {
            "K".into()
        };
        std::io::Write::write_all(&mut file, response.as_bytes())?;
        file.persist(&self.response)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_api_recommendations_keep_the_selected_d3d12_family_and_driver() {
        use limen_core::GraphicsApiFamily::D3d11;
        let separate = vec![vec!["d3d11".into()], vec!["d3d12".into()]];
        assert!(
            conflicting_shared_stack(
                &separate,
                D3d11,
                "dxmt",
                "dxvk-kosmickrisp",
                "dxmt",
                "vkd3d-proton-kosmickrisp"
            )
            .is_none()
        );
        let mixed = vec![vec!["d3d11".into(), "d3d12".into()]];
        assert_eq!(
            conflicting_shared_stack(
                &mixed,
                D3d11,
                "dxmt",
                "dxvk-kosmickrisp",
                "dxmt",
                "vkd3d-proton-kosmickrisp"
            )
            .as_deref(),
            Some("dxvk-kosmickrisp")
        );
        let apis = vec!["d3d11".into(), "d3d12".into()];
        assert_eq!(
            coherent_shared_stack(&apis, "dxvk-kosmickrisp", "dxmt", "wine-vkd3d-kosmickrisp")
                .as_deref(),
            Some("wined3d-zink-kosmickrisp")
        );
        assert_eq!(
            coherent_shared_stack(
                &apis,
                "dxvk-kosmickrisp",
                "dxvk-kosmickrisp",
                "vkd3d-proton-moltenvk"
            )
            .as_deref(),
            Some("dxvk-moltenvk")
        );
        assert_eq!(
            coherent_shared_stack(&apis, "dxvk-kosmickrisp", "dxmt", "wine-vkd3d-lavapipe")
                .as_deref(),
            Some("wined3d-llvmpipe")
        );
    }
    #[test]
    fn a_requested_route_never_counts_as_a_failed_actual_route() {
        use crate::telemetry::{
            Outcome, OutcomeEvent, Performance, RouteSummary, SessionIdentity, SessionRecord,
        };
        use limen_core::GraphicsApiFamily;
        use std::collections::BTreeMap;
        let mut record = SessionRecord {
            schema_version: 1,
            finalized: true,
            session_id: "12345678123456781234567812345678".into(),
            started_unix_seconds: 1,
            duration_ms: 1,
            identity: SessionIdentity {
                steam_app_id: Some(480),
                executable_name: Some("game.exe".into()),
                executable_sha256: None,
                process_role: "game".into(),
            },
            route: RouteSummary {
                requested: BTreeMap::from([("stack".into(), "dxmt".into())]),
                ..Default::default()
            },
            versions: BTreeMap::new(),
            outcomes: vec![OutcomeEvent {
                class: Outcome::GameCrash,
                elapsed_ms: 1,
                evidence: "exception".into(),
            }],
            windows_exception: None,
            performance: Performance::default(),
            wsi: None,
            unavailable: Vec::new(),
        };
        assert!(!failed_on_route(
            &[record.clone()],
            "steam-480",
            "dxmt",
            GraphicsApiFamily::D3d11
        ));
        record.route.actual.insert(
            "process:game.exe".into(),
            "dxvk|kosmickrisp|d3d12-dxgi-rule".into(),
        );
        assert!(!failed_on_route(
            &[record.clone()],
            "steam-480",
            "dxmt",
            GraphicsApiFamily::D3d11
        ));
        assert!(!failed_on_route(
            &[record.clone()],
            "steam-480",
            "dxvk-kosmickrisp",
            GraphicsApiFamily::D3d11
        ));
        assert!(failed_on_route(
            &[record.clone()],
            "steam-480",
            "vkd3d-proton-kosmickrisp",
            GraphicsApiFamily::D3d12
        ));
        for (actual, stack, api) in [
            (
                "wined3d|kosmickrisp|d3d12-dxgi-rule",
                "wine-vkd3d-kosmickrisp",
                GraphicsApiFamily::D3d12,
            ),
            (
                "wined3d|lavapipe|d3d12-dxgi-rule",
                "wine-vkd3d-lavapipe",
                GraphicsApiFamily::D3d12,
            ),
            (
                "dxvk|lavapipe|d3d11-selection",
                "dxvk-lavapipe",
                GraphicsApiFamily::D3d11,
            ),
        ] {
            record
                .route
                .actual
                .insert("process:game.exe".into(), actual.into());
            assert!(failed_on_route(&[record.clone()], "steam-480", stack, api));
            assert!(!failed_on_route(
                &[record.clone()],
                "steam-480",
                "dxvk-moltenvk",
                api
            ));
        }
        record.outcomes[0].class = Outcome::CleanExit;
        assert!(!failed_on_route(
            &[record],
            "steam-480",
            "vkd3d-proton-kosmickrisp",
            GraphicsApiFamily::D3d12
        ));
    }
    #[test]
    fn an_old_route_failure_retires_after_a_runtime_update_or_clean_run() {
        use crate::telemetry::{
            Outcome, OutcomeEvent, Performance, RouteSummary, SessionIdentity, SessionRecord,
        };
        use limen_core::GraphicsApiFamily;
        use std::collections::BTreeMap;
        let session = |appid, start, build: &str, class| SessionRecord {
            schema_version: 1,
            finalized: true,
            session_id: format!("{start:032}"),
            started_unix_seconds: start,
            duration_ms: 1,
            identity: SessionIdentity {
                steam_app_id: Some(appid),
                executable_name: Some("game.exe".into()),
                executable_sha256: None,
                process_role: "game".into(),
            },
            route: RouteSummary {
                actual: BTreeMap::from([(
                    "process:game.exe".into(),
                    "dxvk|kosmickrisp|d3d11-selection".into(),
                )]),
                ..Default::default()
            },
            versions: BTreeMap::from([(RUNTIME_BUILD_KEY.into(), build.into())]),
            outcomes: vec![OutcomeEvent {
                class,
                elapsed_ms: 1,
                evidence: String::new(),
            }],
            windows_exception: None,
            performance: Performance::default(),
            wsi: None,
            unavailable: Vec::new(),
        };
        let failed = |sessions: &[SessionRecord]| {
            failed_on_route(
                sessions,
                "steam-480",
                "dxvk-kosmickrisp",
                GraphicsApiFamily::D3d11,
            )
        };
        let failure = session(480, 1, "old", Outcome::RendererFailure);
        assert!(failed(std::slice::from_ref(&failure)));
        // Another game ran on a newer runtime: the old failure no longer asks.
        assert!(!failed(&[
            failure.clone(),
            session(10, 2, "new", Outcome::CleanExit)
        ]));
        // A failure on the current runtime still asks.
        let current = session(480, 3, "new", Outcome::RendererFailure);
        assert!(failed(&[failure.clone(), current.clone()]));
        // A later clean exit on the same route retires it; an interrupted
        // session is not evidence either way.
        assert!(!failed(&[
            current.clone(),
            session(480, 4, "new", Outcome::CleanExit)
        ]));
        assert!(failed(&[
            current,
            session(480, 4, "new", Outcome::Interrupted)
        ]));
    }

    #[test]
    fn a_failed_route_is_replaced_only_within_the_shared_dll_family() {
        use limen_core::GraphicsApiFamily;
        let choices: Vec<(String, String)> = [
            "dxvk-kosmickrisp",
            "dxvk-moltenvk",
            "dxmt",
            "wined3d-zink-kosmickrisp",
        ]
        .map(|id| (id.to_string(), id.to_string()))
        .into();
        let current = [
            "dxvk-kosmickrisp",
            "dxvk-kosmickrisp",
            "vkd3d-proton-kosmickrisp",
        ];
        // RE4's D3D12 process also opens D3D11: no D3D11-only switch exists.
        let mixed = vec![vec!["d3d11".to_string(), "d3d12".to_string()]];
        assert_eq!(
            coherent_alternative(
                &choices,
                "dxvk-kosmickrisp",
                GraphicsApiFamily::D3d11,
                &mixed,
                current
            ),
            None
        );
        // A D3D11-only process may move to the other lane.
        let alone = vec![vec!["d3d11".to_string()]];
        assert_eq!(
            coherent_alternative(
                &choices,
                "dxvk-kosmickrisp",
                GraphicsApiFamily::D3d11,
                &alone,
                current
            ),
            Some("dxvk-moltenvk")
        );
    }

    #[test]
    fn guest_records_are_bounded_regular_files_reached_without_links() {
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk.ext4");
        let control = crate::vm_service::guest_control_dir(&disk);
        let titles = control.join("titles");
        fs::create_dir_all(&titles).unwrap();
        let record = |id: &str| {
            format!(r#"{{"title_id":"{id}","name":"Game","apis":["d3d11"]}}"#).into_bytes()
        };
        fs::write(titles.join("good.json"), record("steam-480")).unwrap();
        let mut large = record("steam-481");
        large.resize(usize::try_from(MAX_RECORD_BYTES).unwrap() + 1, b' ');
        fs::write(titles.join("large.json"), large).unwrap();
        let outside = root.path().join("outside.json");
        fs::write(&outside, record("steam-482")).unwrap();
        std::os::unix::fs::symlink(&outside, titles.join("link.json")).unwrap();
        fs::write(titles.join("broken.json"), b"{").unwrap();
        let ids: Vec<_> = observations(&disk)
            .unwrap()
            .into_iter()
            .map(|title| title.title_id)
            .collect();
        assert_eq!(ids, ["steam-480"]);

        // A guest that swaps the record directory for a link to elsewhere
        // gets an error, not a read of the other directory.
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("other.json"), record("steam-483")).unwrap();
        fs::rename(&titles, control.join("old-titles")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &titles).unwrap();
        assert!(observations(&disk).is_err());
        fs::remove_file(&titles).unwrap();
        assert!(observations(&disk).unwrap().is_empty());
    }

    #[test]
    fn malformed_prompts_are_skipped_without_hiding_a_valid_one() {
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk.ext4");
        fs::create_dir_all(crate::vm_service::guest_settings_dir(&disk)).unwrap();
        let queue = crate::vm_service::guest_control_dir(&disk).join("route-prompts");
        fs::create_dir_all(&queue).unwrap();
        let valid = "12345678123456781234567812345678";
        fs::write(
            queue.join(format!("{valid}.json")),
            br#"{"title_id":"steam-480","requested":"dxmt","alternative":"dxvk-kosmickrisp"}"#,
        )
        .unwrap();
        // Written later, so examined first: an invalid title used to fail
        // the whole poll.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            queue.join("ffffffffffffffffffffffffffffffff.json"),
            br#"{"title_id":"../../preferences","requested":"dxmt","alternative":"dxvk"}"#,
        )
        .unwrap();
        fs::create_dir(queue.join("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.json")).unwrap();
        for index in 0..100 {
            fs::write(queue.join(format!("noise-{index}")), b"").unwrap();
        }
        assert_eq!(pending(&disk).unwrap().unwrap().token, valid);
    }

    #[test]
    fn prompt_answers_are_nonce_scoped_and_never_implicit() {
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("disk.ext4");
        fs::create_dir_all(crate::vm_service::guest_settings_dir(&disk)).unwrap();
        let queue = crate::vm_service::guest_control_dir(&disk).join("route-prompts");
        fs::create_dir_all(&queue).unwrap();
        let token = "12345678123456781234567812345678";
        fs::write(
            queue.join(format!("{token}.json")),
            br#"{"title_id":"steam-480","requested":"dxmt","alternative":"dxvk-kosmickrisp"}"#,
        )
        .unwrap();
        let prompt = pending(&disk).unwrap().unwrap();
        assert!(!prompt.response.exists());
        prompt.answer(false).unwrap();
        assert_eq!(fs::read(&prompt.response).unwrap(), b"K");
        assert!(pending(&disk).unwrap().is_none());
        fs::remove_file(&prompt.response).unwrap();
        pending(&disk).unwrap().unwrap().answer(true).unwrap();
        assert_eq!(fs::read(&prompt.response).unwrap(), b"S");
        assert!(!valid_title("../../preferences"));
    }
}
