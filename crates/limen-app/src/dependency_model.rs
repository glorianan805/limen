//! Per-title component reports and next-launch requests on the dependency share.
//!
//! Only a hash of the guest prefix identity crosses the share. Requests cannot
//! name a guest path. A guest consumes one only for that observed title/prefix.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const COMPONENTS: &[&str] = &["vcrun2022", "d3dx9", "dotnet48", "xna40", "physx"];

/// Confirmed installer blockers in the pinned native ARM64 Runtime 5.
/// The product name a player recognises for a component verb.
#[must_use]
pub fn component_label(verb: &str) -> String {
    if let Some(version) = verb.strip_prefix("vcrun") {
        return format!("Microsoft Visual C++ {version}");
    }
    if verb.starts_with("d3dx9") {
        return "DirectX 9".to_owned();
    }
    match verb {
        "d3dcompiler_43" | "d3dcompiler_47" => "DirectX Shader Compiler",
        "dotnet40" => ".NET Framework 4.0",
        "dotnet48" => ".NET Framework 4.8",
        "xna40" => "XNA Framework 4.0",
        "physx" => "NVIDIA PhysX",
        "openal" => "OpenAL",
        "xact" | "xact_x64" => "DirectX Audio (XACT)",
        other => other,
    }
    .to_owned()
}

/// A game's last component change, in plain words.
#[must_use]
pub fn last_result_label(result: &str) -> &str {
    match result {
        "Prefix observed" => "No changes yet",
        other => other,
    }
}

#[must_use]
pub fn component_blocker(verb: &str) -> Option<&'static str> {
    match verb {
        "physx" => Some("NVIDIA’s PhysX installer doesn’t support Apple silicon yet."),
        _ => None,
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyReport {
    pub format: u32,
    pub appid: u32,
    pub prefix_id: String,
    pub installed: Vec<String>,
    pub last_result: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyRequest {
    pub format: u32,
    pub appid: u32,
    pub prefix_id: String,
    pub action: &'static str,
    pub verbs: Vec<String>,
}

pub struct DependencyModel {
    root: PathBuf,
}

impl DependencyModel {
    #[must_use]
    pub fn for_disk(disk: &Path) -> Self {
        Self {
            root: disk.with_file_name("dependency-downloads"),
        }
    }

    /// Read a capped, validated guest component report.
    ///
    /// # Errors
    /// Rejects unsafe files, malformed reports and title/prefix mismatches.
    pub fn report(&self, title: &str) -> Result<Option<DependencyReport>> {
        let appid = crate::vm_service::steam_app_id(title)?;
        let path = self.root.join("titles").join(format!("{appid}.json"));
        if !path.exists() {
            return Ok(None);
        }
        regular_directory(&self.root)?;
        regular_directory(&self.root.join("titles"))?;
        let metadata = std::fs::symlink_metadata(&path)?;
        ensure!(
            metadata.file_type().is_file() && metadata.len() <= 32768,
            "invalid dependency report file"
        );
        let report: DependencyReport = serde_json::from_slice(&std::fs::read(path)?)?;
        ensure!(
            report.format == 1 && report.appid == appid,
            "dependency report identity mismatch"
        );
        ensure!(
            report.prefix_id.len() == 64 && report.prefix_id.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid prefix identity"
        );
        ensure!(
            report.installed.len() <= 128
                && report
                    .installed
                    .iter()
                    .all(|item| item.len() <= 128 && !item.chars().any(char::is_control)),
            "invalid component list"
        );
        ensure!(
            report.last_result.len() <= 512 && !report.last_result.chars().any(char::is_control),
            "invalid dependency result"
        );
        Ok(Some(report))
    }

    /// Queue a visible action for the next launch of the observed prefix.
    /// Reset backs up the prefix in the guest; it never erases the old pfx.
    ///
    /// # Errors
    /// Requires an observed prefix, an allowed verb and no pending request.
    pub fn queue(&self, title: &str, verb: Option<&str>, expected_prefix: &str) -> Result<()> {
        let report = self
            .report(title)?
            .context("Play this game once, then try again.")?;
        ensure!(
            report.prefix_id == expected_prefix,
            "This game’s setup changed. Review the action and try again."
        );
        if let Some(verb) = verb {
            ensure!(COMPONENTS.contains(&verb), "unsupported component");
            if let Some(reason) = component_blocker(verb) {
                anyhow::bail!("{reason}");
            }
        }
        let directory = self.root.join("requests");
        std::fs::create_dir_all(&directory)?;
        regular_directory(&directory)?;
        let target = directory.join(format!("{}.json", report.appid));
        ensure!(
            !target.exists(),
            "A change is already waiting for this game’s next launch."
        );
        let request = DependencyRequest {
            format: 1,
            appid: report.appid,
            prefix_id: report.prefix_id,
            action: if verb.is_some() { "install" } else { "reset" },
            verbs: verb.into_iter().map(str::to_owned).collect(),
        };
        let temporary = directory.join(format!(".{}-{}.tmp", report.appid, std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(&request)?)?;
        file.sync_all()?;
        // Don't silently replace a request made concurrently by another app.
        std::fs::hard_link(&temporary, &target)
            .context("A change is already waiting for this game’s next launch.")?;
        std::fs::remove_file(temporary)?;
        Ok(())
    }
}

impl DependencyModel {
    /// Cancel an unclaimed next-launch action.
    ///
    /// # Errors
    /// Rejects unsafe directories, invalid titles and nonregular requests.
    pub fn cancel(&self, title: &str) -> Result<()> {
        let appid = crate::vm_service::steam_app_id(title)?;
        let directory = self.root.join("requests");
        if !directory.exists() {
            return Ok(());
        }
        regular_directory(&self.root)?;
        regular_directory(&directory)?;
        let path = directory.join(format!("{appid}.json"));
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            ensure!(metadata.file_type().is_file(), "unsafe dependency request");
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

fn regular_directory(path: &Path) -> Result<()> {
    ensure!(
        std::fs::symlink_metadata(path)?.file_type().is_dir(),
        "dependency share directory must not be a symlink"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requests_require_a_valid_observed_prefix_and_never_name_a_guest_path() {
        let temp = tempfile::tempdir().unwrap();
        let model = DependencyModel::for_disk(&temp.path().join("runtime.ext4"));
        assert!(
            model
                .queue("steam-123", Some("physx"), &"a".repeat(64))
                .is_err()
        );
        std::fs::create_dir_all(model.root.join("titles")).unwrap();
        let report = serde_json::json!({"format":1,"appid":123,"prefix_id":"a".repeat(64),"installed":["physx"],"last_result":"installed"});
        std::fs::write(
            model.root.join("titles/123.json"),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        assert!(
            model
                .queue("steam-123", Some("renderer=gdi"), &"a".repeat(64))
                .is_err()
        );
        assert!(model.queue("steam-123", None, &"b".repeat(64)).is_err());
        model.queue("steam-123", None, &"a".repeat(64)).unwrap();
        let request = std::fs::read_to_string(model.root.join("requests/123.json")).unwrap();
        assert!(request.contains("\"reset\""));
        assert!(!request.contains("/home/"));
        assert!(
            model
                .queue("steam-123", Some("physx"), &"a".repeat(64))
                .is_err()
        );
        model.cancel("steam-123").unwrap();
        for verb in ["dotnet48", "xna40"] {
            model
                .queue("steam-123", Some(verb), &"a".repeat(64))
                .unwrap();
            model.cancel("steam-123").unwrap();
        }
        let error = model
            .queue("steam-123", Some("physx"), &"a".repeat(64))
            .unwrap_err();
        assert!(error.to_string().contains("PhysX"));
        assert!(!model.root.join("requests/123.json").exists());
        model
            .queue("steam-123", Some("vcrun2022"), &"a".repeat(64))
            .unwrap();
        assert!(model.report("steam-../123").is_err());
    }
}
