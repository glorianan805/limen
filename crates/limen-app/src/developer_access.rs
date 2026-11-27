//! Opt-in local developer credentials and discoverable running-session metadata.
use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// Deliberately away from 22 and the conventional 2222/22xx SSH-alternate
/// ports, so a Limen session never shares a known-hosts entry with another
/// local VM, and below macOS's ephemeral range (49152) so an outbound socket
/// cannot take it first.
pub const SSH_PORT: u16 = 38722;

#[must_use]
pub fn directory(root: &Path) -> PathBuf {
    root.join("DeveloperAccess")
}

#[must_use]
pub fn ssh_command(root: &Path) -> String {
    format!(
        "ssh -o IdentitiesOnly=yes -i {} -p {SSH_PORT} limen@127.0.0.1",
        shell_quote(&directory(root).join("id_ed25519").to_string_lossy())
    )
}

#[must_use]
pub fn console_command(root: &Path) -> String {
    format!(
        "socat - {}",
        shell_quote(&format!(
            "UNIX-CONNECT:{}",
            directory(root).join("console.sock").display()
        ))
    )
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Prepare only when a developer option is enabled. Never read/log private key bytes.
///
/// # Errors
/// Returns failures creating private storage, generating the key, or publishing its public half.
pub fn prepare(root: &Path, settings: &Path, ssh: bool) -> Result<()> {
    let directory = directory(root);
    std::fs::create_dir_all(&directory)?;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    if !ssh {
        return Ok(());
    }
    let key = directory.join("id_ed25519");
    if !key.exists() {
        // Generate privately then publish without overwriting an existing identity.
        let temporary = tempfile::tempdir_in(&directory)?;
        let generated = temporary.path().join("key");
        let output = limen_host_tools::env::command("/usr/bin/ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "limen-local-developer",
                "-f",
            ])
            .arg(&generated)
            .output()
            .context("could not run ssh-keygen")?;
        ensure!(
            output.status.success(),
            "could not generate the developer SSH key"
        );
        std::fs::hard_link(&generated, &key).context("could not publish the developer SSH key")?;
    }
    ensure!(
        std::fs::symlink_metadata(&key)?.file_type().is_file(),
        "developer SSH key must be a regular file"
    );
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    // Derive the public key from the persisted identity, so interrupted first
    // setup or a replaced .pub can never leave a mismatched pair.
    let public = limen_host_tools::env::command("/usr/bin/ssh-keygen")
        .args(["-y", "-f"])
        .arg(&key)
        .output()?;
    ensure!(
        public.status.success() && public.stdout.starts_with(b"ssh-ed25519 "),
        "developer SSH identity is not a usable ed25519 key"
    );
    atomic_write(&directory.join("id_ed25519.pub"), &public.stdout, 0o600)?;
    std::fs::create_dir_all(settings)?;
    atomic_write(&settings.join("developer-ssh.pub"), &public.stdout, 0o644)?;
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    file.write_all(bytes)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn publish_running(
    plan: &crate::vm_service::VmLaunchPlan,
    pid: u32,
) -> Result<Option<PathBuf>> {
    let Some(root) = plan
        .environment
        .get(std::ffi::OsStr::new("LIMEN_DEVELOPER_ROOT"))
    else {
        return Ok(None);
    };
    let root = Path::new(root);
    let argument = |name: &str| {
        plan.arguments
            .windows(2)
            .find(|pair| pair[0] == name)
            .map(|pair| &pair[1])
    };
    let port = argument("--ssh-port").and_then(|port| port.to_str()?.parse::<u16>().ok());
    let value = serde_json::json!({"pid": pid, "port": port,
            "key": directory(root).join("id_ed25519"),
            "console": argument("--console-socket").map(PathBuf::from)});
    let path = directory(root).join("running.json");
    atomic_write(&path, &serde_json::to_vec(&value)?, 0o600)?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_are_private_persistent_and_share_only_public_bytes() {
        let root = tempfile::tempdir().unwrap();
        let settings = root.path().join("settings");
        prepare(root.path(), &settings, true).unwrap();
        let key = directory(root.path()).join("id_ed25519");
        let first = std::fs::read(&key).unwrap();
        prepare(root.path(), &settings, true).unwrap();
        assert_eq!(first, std::fs::read(&key).unwrap());
        assert_eq!(
            std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_dir(&settings).unwrap().count(), 1);
        assert!(
            std::fs::read(settings.join("developer-ssh.pub"))
                .unwrap()
                .starts_with(b"ssh-ed25519 ")
        );
    }
}
