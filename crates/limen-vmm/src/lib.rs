//! Typed direct-HVF launch service shared by the CLI and `Limen.app`.
//!
//! The caller owns policy, disk selection, preferences, and lifecycle. This
//! crate owns only virtual hardware and the direct native ARM64 VM boundary.

use anyhow::Result;
#[cfg(not(target_os = "macos"))]
use anyhow::bail;
#[cfg(test)]
use limen_core::DisplayPreferences;
pub use limen_core::{ControlMode, DirectBootRequest};
#[cfg(unix)]
mod developer_console;
#[cfg(target_os = "macos")]
use limen_disk_lease::{DiskAccess, DiskSession};

#[cfg(target_os = "macos")]
mod angle_copy;
/// Platform-neutral deadline policy for the native audio output queue.
#[cfg(any(test, target_os = "macos"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod audio_deadline;
#[cfg(target_os = "macos")]
mod clipboard;
#[cfg(target_os = "macos")]
mod embedded_presentation;
#[cfg(target_os = "macos")]
mod gfxstream_image;

/// Native correctness fixture using the real developer Metal presenter.
/// The parent owns a ready gfxstream acquisition until this child exits.
/// No VM, input, profiling, or window activation is performed.
///
/// # Errors
/// Reports invalid inherited storage/layout, GPU read failure, or timeout.
#[cfg(target_os = "macos")]
pub fn check_gfxstream_presenter(fd: i32, metadata: &std::path::Path) -> Result<()> {
    gfxstream_image::check_presenter(fd, metadata)
}
/// Drive native Vulkan releases through the experimental scanout scheduler.
///
/// # Errors
/// Reports unsupported layouts, renderer failure, or presentation failure.
#[cfg(all(target_os = "macos", feature = "venus"))]
pub fn check_gfxstream_scanout() -> Result<()> {
    virtio::scanout_check::run()
}
#[cfg(all(target_os = "macos", feature = "venus"))]
mod frame_timeline;
#[cfg(target_os = "macos")]
mod guest_failure;
#[cfg(target_os = "macos")]
mod host_timing;
#[cfg(target_os = "macos")]
mod hvf;
/// Platform-neutral bounded input queue used by the virtio-input device.
#[cfg(any(test, target_os = "macos"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod input_state;
#[cfg(target_os = "macos")]
mod iosurface;
#[cfg(target_os = "macos")]
mod machine;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod owner_watch;
#[cfg(target_os = "macos")]
mod png;
#[cfg(target_os = "macos")]
mod presentation;
#[cfg(target_os = "macos")]
mod profiling;
#[cfg(target_os = "macos")]
mod shutdown;
#[cfg(all(target_os = "macos", feature = "venus"))]
mod virgl;
#[cfg(target_os = "macos")]
mod virtio;

/// Observable outcome of a clean direct-HVF boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootReport {
    pub vcpu_id: u64,
    pub completion: &'static str,
    pub serial_bytes: usize,
}

/// Boot the typed request through the direct Hypervisor.framework backend.
///
/// # Errors
///
/// Returns validation, Hypervisor.framework, device, guest boot, or completion
/// errors. It does not substitute a different VMM or graphics path.
pub fn boot_direct(request: &DirectBootRequest) -> Result<BootReport> {
    request.validate()?;
    #[cfg(target_os = "macos")]
    {
        let mut disk_session = request
            .disk
            .as_deref()
            .map(|disk| {
                let mut session = DiskSession::open(disk, DiskAccess::Writable)?;
                session.activate_mutable()?;
                Ok::<_, anyhow::Error>(session)
            })
            .transpose()?;
        let outcome = hvf::boot(request);
        profiling::flush();
        let report = outcome?;
        if report.guest_powered_off
            && let Some(session) = disk_session.take()
        {
            session.finish_clean()?;
            eprintln!("{}", limen_core::CLEAN_GUEST_POWEROFF_MARKER);
        }
        if let Some(error) = report.failure {
            anyhow::bail!("session failed after controlled guest shutdown: {error}");
        }
        Ok(BootReport {
            vcpu_id: report.vcpu_id,
            completion: report.completion,
            serial_bytes: report.serial_bytes,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = request;
        bail!("the direct Hypervisor.framework backend only runs on macOS")
    }
}

/// Small no-disk Hypervisor.framework readiness report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    pub maximum_vcpus: u32,
    pub ipa_granule_bytes: usize,
    pub memory_bytes: usize,
    pub guest_ram_base: u64,
    pub vcpu_id: u64,
    pub exit_state_available: bool,
}

///
/// # Errors
///
/// Returns an error when the requested allocation or direct
/// `Hypervisor.framework` readiness check fails.
pub fn probe_direct(memory_bytes: usize) -> Result<ProbeReport> {
    #[cfg(target_os = "macos")]
    {
        let report = hvf::probe(memory_bytes)?;
        Ok(ProbeReport {
            maximum_vcpus: report.maximum_vcpus,
            ipa_granule_bytes: report.ipa_granule_bytes,
            memory_bytes: report.memory_bytes,
            guest_ram_base: report.guest_ram_base,
            vcpu_id: report.vcpu_id,
            exit_state_available: report.exit_state_available,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = memory_bytes;
        bail!("the direct Hypervisor.framework backend only runs on macOS")
    }
}

#[cfg(all(target_os = "macos", feature = "venus"))]
/// Exercise the pinned native `VirGL` renderer without booting a guest.
///
/// # Errors
///
/// Returns an error if the renderer, its ANGLE context, or a queried capset
/// cannot be initialized.
pub fn venus_host_smoke() -> Result<()> {
    virgl::host_smoke()
}

#[cfg(all(target_os = "macos", feature = "venus"))]
/// Exercise the live 4 KiB external mapping lifecycle without booting a guest.
///
/// # Errors
///
/// Returns an error when the external mapping cannot be created, protected,
/// unmapped, or released by `Hypervisor.framework`.
pub fn mapping_probe() -> Result<()> {
    hvf::mapping_probe()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn request(root: &std::path::Path) -> DirectBootRequest {
        let kernel = root.join("Image");
        let initrd = root.join("initrd");
        std::fs::write(&kernel, b"kernel").unwrap();
        std::fs::write(&initrd, b"initrd").unwrap();
        DirectBootRequest {
            kernel,
            initrd,
            disk: None,
            control: ControlMode::Disabled,
            gpu: true,
            graphics: true,
            display: Some(DisplayPreferences::default()),
            input: true,
            network: false,
            internet: true,
            local_network: false,
            ssh_port: None,
            console_socket: None,
            audio: true,
            clipboard: limen_core::ClipboardSharing::Off,
            shared_folders: Vec::new(),
            shared_folders_file: None,
            command_line: "console=ttyAMA0".to_owned(),
            memory_bytes: 1024 * 1024 * 1024,
            cpus: 4,
            success_marker: "READY".to_owned(),
            wait_for_poweroff: true,
            host_owns_force_stop: false,
        }
    }

    #[test]
    fn request_rejects_conflicting_networks_and_invalid_display_dependencies() {
        let directory = tempdir().unwrap();
        let mut request = request(directory.path());
        request.network = true;
        assert!(
            request
                .validate()
                .unwrap_err()
                .to_string()
                .contains("cannot both")
        );
        request.network = false;
        request.gpu = false;
        assert!(
            request
                .validate()
                .unwrap_err()
                .to_string()
                .contains("requires the virtio GPU")
        );
    }

    #[test]
    fn clipboard_requires_the_interactive_controlled_desktop() {
        let directory = tempdir().unwrap();
        let mut request = request(directory.path());
        request.clipboard = limen_core::ClipboardSharing::Bidirectional;
        assert!(
            request
                .validate()
                .unwrap_err()
                .to_string()
                .contains("clipboard sharing")
        );
        request.control = ControlMode::Enabled;
        assert!(request.validate().is_ok());
        request.display = None;
        assert!(
            request
                .validate()
                .unwrap_err()
                .to_string()
                .contains("clipboard sharing")
        );
    }
}
