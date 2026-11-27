use crate::{ClipboardSharing, DisplayPreferences, SharedFolder};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// Optional guest-agent control channel policy shared by launch planners and
/// the native VMM. This is launch data, not a VMM implementation detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMode {
    Disabled,
    /// Keep the guest-control channel available for a long-running app-owned
    /// VM. The host completes the capability handshake but does not end the
    /// boot; a later explicit host stop requests guest shutdown.
    Enabled,
    Probe,
    ProbeAndShutdown,
}

/// Immutable direct-HVF launch contract. Keeping this in the lightweight core
/// crate lets Limen.app construct a validated child command without linking
/// `Hypervisor.framework`, renderer, `VirGL`, `EGL`, or Metal VMM implementation
/// dependencies into the GUI process.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct DirectBootRequest {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub disk: Option<PathBuf>,
    pub control: ControlMode,
    pub gpu: bool,
    pub graphics: bool,
    pub display: Option<DisplayPreferences>,
    pub input: bool,
    pub network: bool,
    pub internet: bool,
    /// Allow local-network destinations through the Internet NAT. See
    /// `limen_core::guest_network`; off blocks them.
    pub local_network: bool,
    /// TCP 127.0.0.1:port to 10.0.2.15:22. No configurable bind address.
    pub ssh_port: Option<u16>,
    /// Private local recovery terminal, independent of the guest agent.
    pub console_socket: Option<PathBuf>,
    pub audio: bool,
    pub clipboard: ClipboardSharing,
    /// Mac folders shared with the guest at boot.
    pub shared_folders: Vec<SharedFolder>,
    /// A share list the VMM watches while running; edits to it add and
    /// remove shares live. With it the share device is attached even when
    /// no folder is shared yet.
    pub shared_folders_file: Option<PathBuf>,
    pub command_line: String,
    pub memory_bytes: u64,
    pub cpus: usize,
    pub success_marker: String,
    pub wait_for_poweroff: bool,
    /// The owning app controls force-stop while it lives (Quit has a deadline).
    /// The VMM watches the launching owner and bounds shutdown after owner loss.
    pub host_owns_force_stop: bool,
}

impl DirectBootRequest {
    /// Validate inputs that must be rejected before a VM or disk is touched.
    ///
    /// # Errors
    ///
    /// Returns an error for missing/non-regular artifacts, unsafe device
    /// combinations, or invalid VM/display bounds.
    pub fn validate(&self) -> Result<()> {
        validate_regular_file(&self.kernel, "kernel")?;
        validate_regular_file(&self.initrd, "initrd")?;
        if let Some(disk) = &self.disk {
            validate_disk(disk)?;
        }
        if self.cpus == 0 {
            bail!("vCPU count must be at least one");
        }
        if self.memory_bytes == 0 {
            bail!("guest memory must be greater than zero");
        }
        if self.success_marker.trim().is_empty() {
            bail!("success marker must not be empty");
        }
        if self.graphics && !self.gpu {
            bail!("graphics acceleration requires the virtio GPU device");
        }
        if self.display.is_some() && !self.gpu {
            bail!("native display presentation requires the virtio GPU device");
        }
        if self.network && self.internet {
            bail!("deterministic network and Internet NAT cannot both be enabled");
        }
        if self.local_network && !self.internet {
            bail!("local-network access requires Internet NAT");
        }
        if self.ssh_port.is_some() && (!self.internet || self.ssh_port == Some(0)) {
            bail!("SSH requires Internet NAT and a nonzero localhost port");
        }
        if self.clipboard != ClipboardSharing::Off
            && (self.control != ControlMode::Enabled || self.display.is_none())
        {
            bail!("clipboard sharing requires an interactive display and guest control channel");
        }
        if let Some(display) = &self.display {
            display.validate()?;
        }
        SharedFolder::validate_entries(&self.shared_folders)?;
        for folder in &self.shared_folders {
            let metadata = std::fs::metadata(&folder.path).with_context(|| {
                format!(
                    "shared folder {:?} is not available at {}",
                    folder.name,
                    folder.path.display()
                )
            })?;
            if !metadata.is_dir() {
                bail!(
                    "shared folder {:?} is not a directory: {}",
                    folder.name,
                    folder.path.display()
                );
            }
        }
        Ok(())
    }
}

fn validate_regular_file(path: &Path, label: &str) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("could not read {label} at {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", path.display());
    }
    Ok(())
}

fn validate_disk(path: &Path) -> Result<()> {
    validate_regular_file(path, "disk")?;
    let bytes = std::fs::metadata(path)?.len();
    if bytes == 0 || bytes % 512 != 0 {
        bail!(
            "raw disk size must be a non-zero multiple of 512 bytes: {} has {bytes} bytes",
            path.display()
        );
    }
    Ok(())
}
