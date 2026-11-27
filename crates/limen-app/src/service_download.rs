//! Bounded service reads through the same hardened, cancellable curl runner.
use anyhow::{Result, ensure};
use std::{path::Path, time::Duration};
pub(crate) fn base() -> Option<&'static str> {
    crate::telemetry_upload::APPROVED_SUMMARY_ENDPOINT.and_then(|s| s.strip_suffix("/v1/events"))
}
pub(crate) fn fetch(
    directory: &Path,
    path: &str,
    max: u64,
    allowed: &dyn Fn() -> bool,
) -> Result<tempfile::NamedTempFile> {
    let base = base().ok_or_else(|| anyhow::anyhow!("service unavailable"))?;
    let endpoint = format!("{base}{path}");
    crate::telemetry_store::validate_endpoint(&endpoint)?;
    crate::private_storage::private_dir(directory)?;
    let file = tempfile::NamedTempFile::new_in(directory)?;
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
            "180",
            "--max-redirs",
            "0",
            "--limit-rate",
            "4m",
            "--max-filesize",
            &max.to_string(),
            "--output",
        ])
        .arg(file.path())
        .args(["--write-out", "%{http_code}"])
        .arg(endpoint);
    let status =
        crate::telemetry_store::run_curl(&mut command, &[], allowed, Duration::from_secs(181))?;
    ensure!(
        status == 200 && file.as_file().metadata()?.len() <= max,
        "service download rejected"
    );
    Ok(file)
}
