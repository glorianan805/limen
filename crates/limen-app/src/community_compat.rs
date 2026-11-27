//! Public aggregates only. Never use a developer token for player hints.
use anyhow::Result;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[derive(Deserialize)]
struct Catalogue {
    games: Vec<Game>,
    #[serde(default)]
    anti_cheat: Vec<Cheat>,
}
#[derive(Deserialize)]
struct Cheat {
    app_id: u32,
    status: String,
}
#[derive(Deserialize)]
struct Game {
    steam_app_id: u32,
    #[serde(default)]
    newly_working: Option<Improvement>,
}
#[derive(Deserialize)]
struct Improvement {
    since_version: String,
}
fn read(root: &Path) -> Option<Catalogue> {
    let b = std::fs::read(root.join("cache").join("community.json")).ok()?;
    if b.len() > 4 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&b).ok()
}
#[must_use]
pub fn blocked(root: &Path, id: &str) -> bool {
    let Some(id) = id
        .strip_prefix("steam-")
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return false;
    };
    read(root).is_some_and(|d| {
        d.anti_cheat
            .iter()
            .any(|c| c.app_id == id && c.status == "blocked")
    })
}
#[must_use]
pub fn improved(root: &Path, id: &str) -> bool {
    let Some(id) = id
        .strip_prefix("steam-")
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return false;
    };
    let played = crate::telemetry_store::TelemetryStore::open(root)
        .and_then(|s| s.sessions())
        .is_ok_and(|sessions| {
            sessions.iter().any(|s| {
                s.identity.steam_app_id == Some(id)
                    && s.versions
                        .get("limen")
                        .is_some_and(|v| v != env!("CARGO_PKG_VERSION"))
            })
        });
    played
        && read(root).is_some_and(|d| {
            d.games.iter().any(|g| {
                g.steam_app_id == id
                    && g.newly_working
                        .as_ref()
                        .is_some_and(|i| i.since_version == env!("CARGO_PKG_VERSION"))
            })
        })
}
fn refresh(root: &Path) -> Result<()> {
    let cache = root.join("cache");
    let path = cache.join("community-attempt.json");
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let last = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<u64>(&b).ok())
        .unwrap_or(0);
    if now.saturating_sub(last) < 86400 {
        return Ok(());
    }
    crate::telemetry_store::atomic_json(&path, &now)?;
    let file = crate::service_download::fetch(&cache, "/v1/compat", 4 * 1024 * 1024, &|| true)?;
    let parsed: Catalogue = serde_json::from_slice(&std::fs::read(file.path())?)?;
    anyhow::ensure!(
        parsed.games.len() <= 2000 && parsed.anti_cheat.len() <= 10000,
        "community catalogue too large"
    );
    file.persist(cache.join("community.json"))?;
    Ok(())
}
pub fn start(root: PathBuf) {
    if crate::service_download::base().is_none() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("limen-community".into())
        .spawn(move || {
            loop {
                let _ = refresh(&root);
                std::thread::park_timeout(Duration::from_secs(86400));
            }
        });
}
