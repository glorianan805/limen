use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use flate2::read::GzDecoder;
use limen_core::{ClipboardSharing, DisplayPreferences, ResizePolicy, RetinaScale, SharedFolder};
#[cfg(target_os = "macos")]
use limen_disk_lease::{DiskAccess, DiskSession};
#[cfg(all(target_os = "macos", feature = "venus"))]
use limen_vmm::venus_host_smoke;
use limen_vmm::{ControlMode, DirectBootRequest, boot_direct, probe_direct};
use tempfile::NamedTempFile;

#[cfg(target_os = "macos")]
mod macos;
mod renderer;

#[derive(Debug, Parser)]
#[command(name = "limen-vmm", about = "Limen's replaceable VM bootstrap backend")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)] // Parsed once on the CLI stack, never queued or copied.
enum Command {
    /// Boot an ARM64 Linux kernel using Apple's Virtualization framework.
    Boot {
        /// Uncompressed Linux kernel or EFI-stub kernel image.
        #[arg(long)]
        kernel: PathBuf,

        /// Optional initial RAM filesystem.
        #[arg(long)]
        initrd: Option<PathBuf>,

        /// Optional raw disk image attached as the first virtio block device.
        #[arg(long)]
        disk: Option<PathBuf>,

        /// Attach the disk read-only.
        #[arg(long, requires = "disk")]
        disk_read_only: bool,

        /// Attach a second serial device and negotiate with limen-agent.
        #[arg(long, requires = "disk")]
        control: bool,

        /// Ask the guest to power off after reporting capabilities.
        #[arg(long, requires = "control", conflicts_with = "keep_control_session")]
        shutdown_after_probe: bool,

        /// Keep the negotiated guest-control channel alive for an app-owned VM.
        #[arg(long, requires = "control")]
        keep_control_session: bool,

        /// Kernel command line.
        #[arg(long, default_value = "console=hvc0 rdinit=/bin/sh")]
        command_line: String,

        /// Virtual CPU count.
        #[arg(long, default_value_t = 2)]
        cpus: usize,

        /// Guest memory in mebibytes.
        #[arg(long, default_value_t = 1024)]
        memory_mib: u64,

        /// Validate the complete VM configuration without starting it.
        #[arg(long)]
        validate_only: bool,
    },

    /// Convert a distro kernel into the raw ARM64 Image expected by Apple.
    PrepareKernel {
        /// Raw Image or ARM64 EFI zboot wrapper.
        #[arg(long)]
        input: PathBuf,

        /// New raw Image path. Existing files are not overwritten.
        #[arg(long)]
        output: PathBuf,
    },

    /// Exercise the direct Hypervisor.framework VM, memory, and vCPU path.
    HvfProbe {
        /// Guest memory to allocate and map, in mebibytes.
        #[arg(long, default_value_t = 16)]
        memory_mib: u64,
    },

    /// Exercise the live 4 KiB HVF external-mapping lifecycle without booting a guest.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    HvfMappingProbe,

    /// Boot a raw ARM64 Linux kernel through Limen's direct HVF backend.
    HvfBoot {
        /// Raw ARM64 Linux Image.
        #[arg(long)]
        kernel: PathBuf,

        /// Initial RAM filesystem containing /direct-init.
        #[arg(long)]
        initrd: PathBuf,

        /// Optional writable raw disk exposed as a virtio block device.
        #[arg(long)]
        disk: Option<PathBuf>,

        /// Attach a two-port virtio console and negotiate with limen-agent.
        #[arg(long, requires = "disk")]
        control: bool,

        /// Attach Limen's 2D virtio-gpu device.
        #[arg(long)]
        gpu: bool,

        /// Enable native Venus/MoltenVK and Neptune/DXMT acceleration.
        #[arg(long, alias = "venus", requires = "gpu")]
        graphics: bool,

        /// Present the guest scanout in a native Metal-backed macOS window.
        #[arg(long, requires = "gpu")]
        display: bool,

        /// Initial guest display width in pixels. Applies only with --display.
        #[arg(long, default_value_t = 1280, requires = "display")]
        display_width: u16,

        /// Initial guest display height in pixels. Applies only with --display.
        #[arg(long, default_value_t = 720, requires = "display")]
        display_height: u16,

        /// Map guest pixels to standard or Retina `AppKit` points. Applies only with --display.
        #[arg(long, default_value = "retina", value_parser = ["standard", "retina"], requires = "display")]
        display_retina: String,

        /// Start the native presentation window in macOS full screen.
        #[arg(long, requires = "display")]
        display_fullscreen: bool,

        /// Guest presentation refresh target recorded for the launch. Applies only with --display.
        #[arg(long, default_value_t = 60, requires = "display")]
        display_refresh_hz: u16,

        /// Keep a fixed window or scale the guest display as its window is resized.
        #[arg(long, default_value = "follow-window", value_parser = ["fixed", "follow-window"], requires = "display")]
        display_resize_policy: String,

        /// Attach keyboard, relative-pointer, and gamepad virtio-input devices.
        #[arg(long)]
        input: bool,

        /// Attach a virtio-net device backed by Limen's deterministic test peer.
        #[arg(long, conflicts_with = "internet")]
        network: bool,

        /// Attach a rootless libslirp NAT-backed virtio-net device with Internet access.
        #[arg(long, conflicts_with = "network")]
        internet: bool,

        /// Let the NAT reach local-network devices (LAN play). Without it the
        /// guest reaches only Internet destinations; the Mac's loopback and
        /// metadata addresses are blocked either way.
        #[arg(long, requires = "internet")]
        local_network: bool,

        /// Forward TCP localhost only to the guest SSH server; fails if busy.
        #[arg(long, requires = "internet", value_parser = clap::value_parser!(u16).range(1..))]
        ssh_port: Option<u16>,

        /// Expose a private recovery login terminal on this Unix socket.
        #[arg(long)]
        console_socket: Option<PathBuf>,

        /// Attach a stereo virtio-snd playback device.
        #[arg(long)]
        audio: bool,

        /// Share plain text clipboard in the selected direction.
        #[arg(long, default_value = "off", value_parser = ["off", "mac-to-linux", "linux-to-mac", "bidirectional"])]
        clipboard: String,

        /// Share a Mac folder with the guest as NAME=PATH (virtio-fs). The
        /// guest sees it at /mnt/mac/Shared/NAME. Repeatable.
        #[arg(long = "share", value_name = "NAME=PATH")]
        shares: Vec<String>,

        /// Like --share, but the guest cannot change the folder.
        #[arg(long = "share-read-only", value_name = "NAME=PATH")]
        read_only_shares: Vec<String>,

        /// Watch this share-list file (written by Limen.app) and add or
        /// remove shares while the guest runs.
        #[arg(long, value_name = "PATH")]
        shared_folders_file: Option<PathBuf>,

        /// Ask the guest to power off after reporting capabilities.
        #[arg(long, requires = "control", conflicts_with = "keep_control_session")]
        shutdown_after_probe: bool,

        /// Keep the negotiated guest-control channel alive for an app-owned VM.
        #[arg(long, requires = "control")]
        keep_control_session: bool,

        /// Let the launching app own force-stop while alive; bound shutdown
        /// after its death. Limen also bounds its normal Quit path.
        #[arg(long)]
        host_owns_force_stop: bool,

        /// Kernel command line.
        #[arg(
            long,
            default_value = "console=ttyAMA0 earlycon=pl011,mmio32,0x0b000000 rdinit=/direct-init"
        )]
        command_line: String,

        /// Guest memory in mebibytes. The current fixed boot layout needs 256 MiB.
        #[arg(long, default_value_t = 256)]
        memory_mib: u64,

        /// Virtual CPU count.
        #[arg(long, default_value_t = 1)]
        cpus: usize,

        /// Serial text that proves the requested boot stage was reached.
        #[arg(long, default_value = "LIMEN_DIRECT_BOOT_OK")]
        success_marker: String,

        /// Keep servicing devices after the marker until the guest reaches PSCI `SYSTEM_OFF`.
        /// This is required for an app-owned long-running control session.
        #[arg(long)]
        wait_for_poweroff: bool,
    },

    /// Exercise the crash-isolated renderer process contract.
    RendererSmoke {
        /// Native limen-renderer executable to launch.
        #[arg(long)]
        renderer: PathBuf,

        /// Also prove a deliberate renderer crash does not terminate the VMM.
        #[arg(long)]
        verify_crash_isolation: bool,
    },

    /// Verify that a separately running bundled VMM process can acquire
    /// an app-registered presentation `IOSurface` through the XPC broker.
    #[cfg(target_os = "macos")]
    XpcPresentationProbe {
        #[arg(long)]
        session: String,
        #[arg(long)]
        width: u32,
        #[arg(long)]
        height: u32,
        #[arg(long)]
        expect_refresh: bool,
    },

    /// Initialize native Venus and Neptune backends and inspect both capsets.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    VenusHostSmoke,
}

#[allow(clippy::too_many_lines)]
fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Boot {
            kernel,
            initrd,
            disk,
            disk_read_only,
            control,
            shutdown_after_probe,
            keep_control_session,
            command_line,
            cpus,
            memory_mib,
            validate_only,
        } => {
            validate_file(&kernel, "kernel")?;
            validate_raw_arm64_kernel(&kernel)?;
            if let Some(path) = &initrd {
                validate_file(path, "initrd")?;
            }
            if let Some(path) = &disk {
                validate_disk(path)?;
            }
            if cpus == 0 {
                bail!("--cpus must be at least 1");
            }
            if memory_mib == 0 {
                bail!("--memory-mib must be at least 1");
            }

            let disk = disk.map(|path| DiskRequest {
                path,
                read_only: disk_read_only,
            });
            let control = if shutdown_after_probe {
                ControlMode::ProbeAndShutdown
            } else if keep_control_session {
                ControlMode::Enabled
            } else if control {
                ControlMode::Probe
            } else {
                ControlMode::Disabled
            };

            let boot = BootRequest {
                kernel,
                initrd,
                disk,
                control,
                command_line,
                cpus,
                memory_bytes: memory_mib
                    .checked_mul(1024 * 1024)
                    .context("--memory-mib is too large")?,
                validate_only,
            };
            run(&boot)
        }
        Command::PrepareKernel { input, output } => {
            validate_file(&input, "input kernel")?;
            prepare_kernel(&input, &output)
        }
        Command::HvfProbe { memory_mib } => {
            let memory_bytes = memory_mib
                .checked_mul(1024 * 1024)
                .context("--memory-mib is too large")?;
            if memory_bytes == 0 {
                bail!("--memory-mib must be at least 1");
            }
            run_hvf_probe(
                memory_bytes
                    .try_into()
                    .context("guest memory does not fit the host address space")?,
            )
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        Command::HvfMappingProbe => {
            limen_vmm::mapping_probe()?;
            println!("direct Hypervisor.framework 4 KiB mapping lifecycle passed");
            Ok(())
        }
        Command::HvfBoot {
            kernel,
            initrd,
            disk,
            control,
            gpu,
            graphics,
            display,
            display_width,
            display_height,
            display_retina,
            display_fullscreen,
            display_refresh_hz,
            display_resize_policy,
            input,
            network,
            internet,
            local_network,
            ssh_port,
            console_socket,
            audio,
            clipboard,
            shares,
            read_only_shares,
            shared_folders_file,
            shutdown_after_probe,
            keep_control_session,
            host_owns_force_stop,
            command_line,
            memory_mib,
            cpus,
            success_marker,
            wait_for_poweroff,
        } => {
            validate_file(&kernel, "kernel")?;
            validate_raw_arm64_kernel(&kernel)?;
            validate_file(&initrd, "initrd")?;
            if let Some(path) = &disk {
                validate_disk(path)?;
            }
            if success_marker.is_empty() {
                bail!("--success-marker must not be empty");
            }
            if cpus == 0 {
                bail!("--cpus must be at least 1");
            }
            let memory_bytes = memory_mib
                .checked_mul(1024 * 1024)
                .context("--memory-mib is too large")?;
            let command_line = with_host_epoch(command_line)?;
            let display = display.then(|| DisplayPreferences {
                fullscreen: display_fullscreen,
                width: display_width,
                height: display_height,
                retina_scale: parse_retina_scale(&display_retina),
                refresh_hz: display_refresh_hz,
                resize_policy: parse_resize_policy(&display_resize_policy),
                display_id: None,
            });
            if let Some(configuration) = &display {
                configuration.validate()?;
            }
            run_hvf_boot(&DirectBootRequest {
                kernel,
                initrd,
                disk,
                control: if shutdown_after_probe {
                    ControlMode::ProbeAndShutdown
                } else if keep_control_session {
                    ControlMode::Enabled
                } else if control {
                    ControlMode::Probe
                } else {
                    ControlMode::Disabled
                },
                gpu,
                graphics,
                display,
                input,
                network,
                internet,
                local_network,
                ssh_port,
                console_socket,
                audio,
                clipboard: parse_clipboard(&clipboard),
                shared_folders: parse_shares(&shares, &read_only_shares)?,
                shared_folders_file,
                command_line,
                memory_bytes,
                cpus,
                success_marker,
                wait_for_poweroff,
                host_owns_force_stop,
            })
        }
        Command::RendererSmoke {
            renderer,
            verify_crash_isolation,
        } => {
            validate_file(&renderer, "renderer")?;
            renderer::smoke(&renderer, verify_crash_isolation)
        }
        #[cfg(target_os = "macos")]
        Command::XpcPresentationProbe {
            session,
            width,
            height,
            expect_refresh,
        } => {
            let client = limen_xpc::PresentationClient::connect()
                .map_err(anyhow::Error::msg)
                .context("VMM probe could not connect to the presentation broker")?;
            eprintln!("VMM probe presentation broker pid: {}", client.peer_pid());
            if expect_refresh {
                let events = limen_xpc::VmmEventPump::start(client.clone(), session.clone())
                    .map_err(anyhow::Error::msg)?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                for expected in [
                    limen_xpc::VmmEvent::Resize { width, height },
                    limen_xpc::VmmEvent::RefreshRate { hz: 120 },
                    limen_xpc::VmmEvent::ClipboardMode { mode: 2 },
                ] {
                    let event = loop {
                        if let Some(event) = events.try_next().map_err(anyhow::Error::msg)? {
                            break event;
                        }
                        anyhow::ensure!(std::time::Instant::now() < deadline, "host event missed");
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    };
                    if event != expected {
                        bail!("live refresh broker event was lost or reordered: {event:?}");
                    }
                }
                println!("cross-process live refresh coalescing and ordering passed");
            }
            let surface = client
                .acquire_surface(&session, 0)
                .map_err(anyhow::Error::msg)
                .context("VMM probe could not acquire Home's presentation surface")?;
            if surface.width() != width || surface.height() != height {
                bail!(
                    "presentation surface dimensions differ: expected {width}x{height}, got {}x{}",
                    surface.width(),
                    surface.height()
                );
            }
            println!(
                "cross-process presentation acquisition passed: {}x{}",
                surface.width(),
                surface.height()
            );
            client
                .clear_presentation(&session)
                .map_err(anyhow::Error::msg)?;
            println!("cross-process clear notification passed");
            Ok(())
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        Command::VenusHostSmoke => venus_host_smoke(),
    }
}

fn parse_retina_scale(value: &str) -> RetinaScale {
    match value {
        "standard" => RetinaScale::Standard,
        "retina" => RetinaScale::Retina,
        // clap validates this adapter-only field before this point.
        _ => unreachable!("clap accepted an unsupported Retina scale"),
    }
}

fn parse_clipboard(value: &str) -> ClipboardSharing {
    match value {
        "mac-to-linux" => ClipboardSharing::MacToLinux,
        "linux-to-mac" => ClipboardSharing::LinuxToMac,
        "bidirectional" => ClipboardSharing::Bidirectional,
        _ => ClipboardSharing::Off,
    }
}

fn parse_shares(shares: &[String], read_only_shares: &[String]) -> Result<Vec<SharedFolder>> {
    let parse = |value: &String, read_only: bool| {
        let (name, path) = value
            .split_once('=')
            .with_context(|| format!("--share expects NAME=PATH, got {value:?}"))?;
        Ok(SharedFolder {
            name: name.to_owned(),
            path: std::path::absolute(path)
                .with_context(|| format!("could not resolve shared folder path {path:?}"))?,
            read_only,
        })
    };
    shares
        .iter()
        .map(|value| parse(value, false))
        .chain(read_only_shares.iter().map(|value| parse(value, true)))
        .collect()
}

fn parse_resize_policy(value: &str) -> ResizePolicy {
    match value {
        "fixed" => ResizePolicy::Fixed,
        "follow-window" => ResizePolicy::FollowWindow,
        // clap validates this adapter-only field before this point.
        _ => unreachable!("clap accepted an unsupported resize policy"),
    }
}

fn run_hvf_probe(memory_bytes: usize) -> Result<()> {
    let report = probe_direct(memory_bytes)?;
    println!("direct Hypervisor.framework probe passed");
    println!("maximum vCPUs: {}", report.maximum_vcpus);
    println!("HVF IPA granule: {} KiB", report.ipa_granule_bytes / 1024);
    println!("created vCPU: {}", report.vcpu_id);
    println!(
        "guest memory: {} MiB at {:#x}",
        report.memory_bytes / (1024 * 1024),
        report.guest_ram_base
    );
    println!("vCPU exit state available: {}", report.exit_state_available);
    Ok(())
}

fn with_host_epoch(command_line: String) -> Result<String> {
    if command_line
        .split_ascii_whitespace()
        .any(|argument| argument.starts_with("limen.host_epoch="))
    {
        return Ok(command_line);
    }
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("host clock is before the Unix epoch")?
        .as_secs();
    Ok(format!("{command_line} limen.host_epoch={epoch}"))
}

fn run_hvf_boot(boot: &DirectBootRequest) -> Result<()> {
    let report = boot_direct(boot)?;
    println!();
    println!("direct ARM64 Linux boot passed");
    println!("vCPU: {}", report.vcpu_id);
    println!("completion: {}", report.completion);
    println!("serial bytes observed: {}", report.serial_bytes);
    Ok(())
}

#[derive(Debug)]
struct BootRequest {
    kernel: PathBuf,
    initrd: Option<PathBuf>,
    disk: Option<DiskRequest>,
    control: ControlMode,
    command_line: String,
    cpus: usize,
    memory_bytes: u64,
    validate_only: bool,
}

#[derive(Debug)]
struct DiskRequest {
    path: PathBuf,
    read_only: bool,
}

fn validate_disk(path: &Path) -> Result<()> {
    validate_file(path, "disk")?;
    let bytes = std::fs::metadata(path)?.len();
    if bytes == 0 || bytes % 512 != 0 {
        bail!(
            "raw disk size must be a non-zero multiple of 512 bytes: {} has {bytes} bytes",
            path.display()
        );
    }
    Ok(())
}

fn validate_file(path: &Path, label: &str) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("could not read {label} at {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", path.display());
    }
    Ok(())
}

const ARM64_IMAGE_MAGIC_OFFSET: usize = 0x38;
const ARM64_IMAGE_MAGIC: [u8; 4] = *b"ARMd";
const ZBOOT_HEADER_LEN: usize = 32;

fn validate_raw_arm64_kernel(path: &Path) -> Result<()> {
    let mut header = [0_u8; 64];
    File::open(path)
        .with_context(|| format!("could not open kernel {}", path.display()))?
        .read_exact(&mut header)
        .with_context(|| format!("kernel is too short: {}", path.display()))?;

    if header[ARM64_IMAGE_MAGIC_OFFSET..ARM64_IMAGE_MAGIC_OFFSET + 4] == ARM64_IMAGE_MAGIC {
        return Ok(());
    }
    if parse_zboot_header(&header).is_some() {
        bail!(
            "kernel is an EFI zboot wrapper, not a raw ARM64 Image; run `limen-vmm prepare-kernel --input {} --output <Image path>` first",
            path.display()
        );
    }
    bail!(
        "kernel does not contain the ARM64 Image magic at offset 0x38: {}",
        path.display()
    )
}

fn parse_zboot_header(header: &[u8]) -> Option<(u64, u64)> {
    if header.len() < ZBOOT_HEADER_LEN
        || header[0..2] != *b"MZ"
        || header[4..8] != *b"zimg"
        || header[24..28] != *b"gzip"
    {
        return None;
    }

    let offset = u32::from_le_bytes(header[8..12].try_into().ok()?).into();
    let size = u32::from_le_bytes(header[12..16].try_into().ok()?).into();
    Some((offset, size))
}

fn prepare_kernel(input: &Path, output: &Path) -> Result<()> {
    if output.exists() {
        bail!(
            "refusing to overwrite existing output: {}",
            output.display()
        );
    }
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        bail!("output directory does not exist: {}", parent.display());
    }

    let mut source = File::open(input)
        .with_context(|| format!("could not open input kernel {}", input.display()))?;
    let mut header = [0_u8; 64];
    source
        .read_exact(&mut header)
        .with_context(|| format!("input kernel is too short: {}", input.display()))?;

    let mut temporary = NamedTempFile::new_in(parent)
        .with_context(|| format!("could not create temporary file in {}", parent.display()))?;

    let format = if header[ARM64_IMAGE_MAGIC_OFFSET..ARM64_IMAGE_MAGIC_OFFSET + 4]
        == ARM64_IMAGE_MAGIC
    {
        source.seek(SeekFrom::Start(0))?;
        std::io::copy(&mut source, &mut temporary).context("could not copy raw kernel")?;
        "raw ARM64 Image"
    } else if let Some((offset, size)) = parse_zboot_header(&header) {
        let file_size = source.metadata()?.len();
        let payload_end = offset
            .checked_add(size)
            .context("zboot payload range overflows")?;
        if offset < ZBOOT_HEADER_LEN as u64 || payload_end > file_size {
            bail!(
                "zboot payload range {offset}..{payload_end} is outside the {file_size}-byte input"
            );
        }

        source.seek(SeekFrom::Start(offset))?;
        let payload = source.take(size);
        let mut decoder = GzDecoder::new(payload);
        std::io::copy(&mut decoder, &mut temporary)
            .context("could not decompress zboot payload")?;
        "EFI zboot/gzip"
    } else {
        bail!("unsupported kernel format: {}", input.display());
    };

    temporary.flush()?;
    temporary.as_file_mut().seek(SeekFrom::Start(0))?;
    let mut output_header = [0_u8; 64];
    temporary
        .as_file_mut()
        .read_exact(&mut output_header)
        .context("prepared kernel is too short")?;
    if output_header[ARM64_IMAGE_MAGIC_OFFSET..ARM64_IMAGE_MAGIC_OFFSET + 4] != ARM64_IMAGE_MAGIC {
        bail!("prepared kernel is not a raw ARM64 Image");
    }

    let bytes = temporary.as_file().metadata()?.len();
    temporary
        .persist(output)
        .map_err(|error| error.error)
        .with_context(|| format!("could not persist prepared kernel to {}", output.display()))?;
    println!("prepared {format} as {} ({bytes} bytes)", output.display());
    Ok(())
}

#[cfg(target_os = "macos")]
fn run(boot: &BootRequest) -> Result<()> {
    let mut disk_session = boot
        .disk
        .as_ref()
        .map(|disk| {
            let access = if disk.read_only || boot.validate_only {
                DiskAccess::ReadOnly
            } else {
                DiskAccess::Writable
            };
            let mut session = DiskSession::open(&disk.path, access)?;
            if access == DiskAccess::Writable {
                session.activate_mutable()?;
            }
            Ok::<_, anyhow::Error>(session)
        })
        .transpose()?;
    let result = macos::run(boot);
    if result.is_ok()
        && let Some(session) = disk_session.take()
    {
        session.finish_clean()?;
    }
    result
}

#[cfg(not(target_os = "macos"))]
fn run(boot: &BootRequest) -> Result<()> {
    let _ = (
        &boot.kernel,
        &boot.initrd,
        boot.disk.as_ref().map(|disk| (&disk.path, disk.read_only)),
        boot.control,
        &boot.command_line,
        boot.cpus,
        boot.memory_bytes,
        boot.validate_only,
    );
    bail!("the Virtualization.framework backend only runs on macOS")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_conversion_is_binary_mebibytes() {
        assert_eq!(1024_u64.checked_mul(1024 * 1024), Some(1_073_741_824));
    }

    #[test]
    fn parses_arm64_zboot_header() {
        let mut header = [0_u8; 64];
        header[0..2].copy_from_slice(b"MZ");
        header[4..8].copy_from_slice(b"zimg");
        header[8..12].copy_from_slice(&51_832_u32.to_le_bytes());
        header[12..16].copy_from_slice(&10_326_648_u32.to_le_bytes());
        header[24..28].copy_from_slice(b"gzip");

        assert_eq!(parse_zboot_header(&header), Some((51_832, 10_326_648)));
    }

    #[test]
    fn rejects_similar_non_zboot_header() {
        let mut header = [0_u8; 64];
        header[0..2].copy_from_slice(b"MZ");
        header[4..8].copy_from_slice(b"zimg");
        header[24..28].copy_from_slice(b"lz4 ");

        assert_eq!(parse_zboot_header(&header), None);
    }
}
