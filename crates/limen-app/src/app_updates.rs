//! Read signed release feeds and fetch offered disk images into a private
//! folder, checked against the signed size and SHA-256. Nothing downloaded is
//! installed, opened or executed here; the player installs it from Finder.
use anyhow::{Context, Result, bail};
use limen_core::updates::{
    UpdateChannel, UpdateFeed, UpdateHistory, release_tag, verify_download, verify_feed,
};
use serde::Deserialize;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfig {
    pub repository: String,
    pub public_key: String,
    pub key_id: String,
    pub current_version: String,
}

/// Private per-user folder for the update record and verified disk images.
fn updates_dir(application_support: &Path) -> Result<PathBuf> {
    let directory = application_support.join("app-updates");
    crate::private_storage::private_dir(&directory)?;
    Ok(directory)
}

fn fetch(url: &str, limit: u64) -> Result<Vec<u8>> {
    let file = tempfile::NamedTempFile::new()?;
    if !curl(url, limit, file.path(), "30")? || file.as_file().metadata()?.len() > limit {
        bail!("update feed download failed");
    }
    Ok(fs::read(file.path())?)
}

/// HTTPS-only download with bounded size; a stalled transfer is abandoned.
fn curl(url: &str, limit: u64, output: &Path, max_time: &str) -> Result<bool> {
    let status = limen_host_tools::env::command("/usr/bin/curl")
        .args([
            // Ignore ~/.curlrc first: it could add a proxy, output or option.
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--speed-limit",
            "1024",
            "--speed-time",
            "60",
            "--max-time",
        ])
        .arg(max_time)
        .arg("--max-filesize")
        .arg(limit.to_string())
        .arg("--user-agent")
        .arg("Limen-Update-Check")
        .arg("--output")
        .arg(output)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    Ok(status.success())
}

fn load_history(path: &Path) -> Result<UpdateHistory> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).context("invalid update history")?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(UpdateHistory::default()),
        Err(error) => Err(error.into()),
    }
}

fn save_history(path: &Path, history: &UpdateHistory) -> Result<()> {
    let directory = path.parent().context("invalid update history path")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&serde_json::to_vec(history)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Download a verified offer into Limen's private update folder and check its
/// exact signed size and SHA-256 before returning the path to reveal. A
/// mismatching or partial file is deleted and never shown to the player.
///
/// # Errors
/// Returns an error on network failure or when the bytes differ from the offer.
pub fn download(application_support: &Path, offer: &UpdateFeed) -> Result<PathBuf> {
    // The version is SemVer-checked against the signed tag, so it is a safe
    // file name component.
    release_tag(&offer.tag).map_err(anyhow::Error::msg)?;
    let directory = updates_dir(application_support)?;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Earlier verified images and partial files left by an interrupted run.
        if (name.starts_with("Limen-") && name.ends_with(".dmg")) || name.starts_with(".tmp") {
            fs::remove_file(entry.path())?;
        }
    }
    let partial = tempfile::NamedTempFile::new_in(&directory)?;
    if !curl(&offer.download_url, offer.size, partial.path(), "7200")? {
        bail!("update download failed");
    }
    verify_download(offer, fs::File::open(partial.path())?).map_err(anyhow::Error::msg)?;
    let target = directory.join(format!("Limen-{}.dmg", offer.version));
    partial.persist(&target)?;
    Ok(target)
}

/// All network locations are derived from signed-in-app configuration and tags.
/// The release-list response only discovers candidates; it cannot authorize one.
/// A verified offer below the highest one already seen for this channel is
/// refused (see `UpdateHistory`); a higher one is recorded first.
///
/// # Errors
/// Returns an error on network, trust, configuration or feed validation failures.
pub fn check(
    config_path: &Path,
    application_support: &Path,
    channel: UpdateChannel,
) -> Result<Option<UpdateFeed>> {
    let config: UpdateConfig = serde_json::from_slice(&fs::read(config_path)?)?;
    if config.repository.split('/').count() != 2
        || !config
            .repository
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
    {
        bail!("invalid update repository");
    }
    let mut releases = Vec::new();
    for page in 1..=10 {
        let response = fetch(
            &format!(
                "https://api.github.com/repos/{}/releases?per_page=100&page={page}",
                config.repository
            ),
            1024 * 1024,
        )?;
        let document: serde_json::Value = serde_json::from_slice(&response)?;
        let rows = document.as_array().context("invalid release list")?;
        releases.extend(rows.iter().cloned());
        if rows.len() < 100 {
            break;
        }
        if page == 10 {
            bail!("release catalogue exceeds the update check limit");
        }
    }
    let mut candidates = releases
        .iter()
        .filter(|row| row["draft"] == false)
        .filter_map(|row| {
            let tag = row["tag_name"].as_str()?;
            let (version, actual) = release_tag(tag).ok()?;
            channel
                .accepts(actual)
                .then_some((version, tag.to_owned(), actual))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let Some((version, tag, actual)) = candidates.first() else {
        return Ok(None);
    };
    let installed = release_tag(&format!("v{}", config.current_version))
        .map_err(anyhow::Error::msg)?
        .0;
    if version <= &installed {
        return Ok(None);
    }
    let base = format!(
        "https://github.com/{}/releases/download/{tag}/{}",
        config.repository,
        actual.name()
    );
    let bytes = fetch(&format!("{base}.json"), 65536)?;
    let signature = String::from_utf8(fetch(&format!("{base}.json.sig"), 4096)?)?;
    let feed = verify_feed(
        &bytes,
        &signature,
        &config.public_key,
        &config.key_id,
        &config.repository,
        channel,
        &config.current_version,
        now,
    )
    .map_err(anyhow::Error::msg)?;
    if let Some(offer) = &feed
        && &offer.tag != tag
    {
        bail!("feed does not match discovered release");
    }
    if let Some(offer) = &feed {
        let path = updates_dir(application_support)?.join("history.json");
        let mut history = load_history(&path)?;
        if history.admit(channel, offer).map_err(anyhow::Error::msg)? {
            save_history(&path, &history)?;
        }
    }
    Ok(feed)
}
