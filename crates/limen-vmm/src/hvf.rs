#![allow(unsafe_code)]

use std::{
    collections::VecDeque,
    ffi::{c_char, c_void},
    fs,
    io::{self, Read, Write},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "venus")]
use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use limen_core::{ClipboardSharing, DisplayPreferences};

fn report_graphics_failure(stage: limen_core::FailureStage, message: &str) {
    let failure = limen_core::GraphicsSessionFailure {
        stage,
        message: message.to_owned(),
    };
    // Serialize before teardown: cleanup errors must not erase the first cause.
    if let Ok(json) = serde_json::to_string(&failure) {
        eprintln!("{}{json}", limen_core::GRAPHICS_FAILURE_PREFIX);
    }
}
use limen_protocol::{
    AgentFeature, FrameDecoder, Message, PROTOCOL_VERSION, Request, RequestCommand, Response,
    ResponseBody, ResponsePayload, encode_message,
};

use crate::{
    ControlMode, DirectBootRequest,
    clipboard::{HostClipboard, PasteboardChange},
    embedded_presentation::EmbeddedPresentationSink,
    machine::{
        self, DTB_START, DeviceTree, GICD_START, GICR_START, INITRD_START, RAM_START, UART_SIZE,
        UART_START, VIRTIO_BALLOON_SIZE, VIRTIO_BALLOON_SPI_OFFSET, VIRTIO_BALLOON_START,
        VIRTIO_BLOCK_SIZE, VIRTIO_BLOCK_SPI_OFFSET, VIRTIO_BLOCK_START, VIRTIO_CONSOLE_SIZE,
        VIRTIO_CONSOLE_SPI_OFFSET, VIRTIO_CONSOLE_START, VIRTIO_FS_SIZE, VIRTIO_FS_SPI_OFFSET,
        VIRTIO_FS_START, VIRTIO_GPU_SIZE, VIRTIO_GPU_SPI_OFFSET, VIRTIO_GPU_START,
        VIRTIO_INPUT_SIZE, VIRTIO_INPUT_SPI_OFFSETS, VIRTIO_INPUT_STARTS, VIRTIO_NET_SIZE,
        VIRTIO_NET_SPI_OFFSET, VIRTIO_NET_START, VIRTIO_SOUND_SIZE, VIRTIO_SOUND_SPI_OFFSET,
        VIRTIO_SOUND_START,
    },
    presentation::MetalWindowSink,
    shutdown::{HostShutdownPolicy, ShutdownCoordinator},
    virtio::{
        BalloonDevice, BlockDevice, ConsoleDevice, FsDevice, GpuDevice, GuestAddressSpace,
        HostInputEvent, HostPresentationEvent, InputDevice, InterruptLine, NetDevice,
        ShareListWatcher, SoundDevice,
    },
};

const GUEST_RAM_BASE: u64 = RAM_START;
const HV_SUCCESS: i32 = 0;
const HV_IPA_GRANULE_4KB: u32 = 0;
const HVF_IPA_GRANULE_BYTES: usize = 4 * 1024;
const HV_MEMORY_READ: u64 = 1 << 0;
const HV_MEMORY_WRITE: u64 = 1 << 1;
const HV_MEMORY_EXEC: u64 = 1 << 2;
#[cfg(feature = "venus")]
const PROT_READ: i32 = 0x1;
#[cfg(feature = "venus")]
const PROT_WRITE: i32 = 0x2;
#[cfg(feature = "venus")]
const MAP_PRIVATE: i32 = 0x2;
#[cfg(feature = "venus")]
const MAP_ANON: i32 = 0x1000;
const HV_EXIT_REASON_CANCELED: u32 = 0;
const HV_EXIT_REASON_EXCEPTION: u32 = 1;
const HV_EXIT_REASON_VTIMER_ACTIVATED: u32 = 2;
const HV_REG_PC: u32 = 31;
const HV_REG_CPSR: u32 = 34;
const HV_SYS_REG_MPIDR_EL1: u16 = 0xc005;
const HV_SYS_REG_ACTLR_EL1: u16 = 0xc081;
const HV_SYS_REG_SCTLR_EL1: u16 = 0xc080;
const PSTATE_EL1H_DAIF_MASKED: u64 = 0x3c5;
const ESR_EC_HVC_AARCH64: u64 = 0x16;
const CONTROL_READY_MARKER: &[u8] = b"LIMEN_CONTROL_READY";
const INPUT_READY_MARKER: &[u8] = b"LIMEN_INPUT_READY";
// The guest bounds Wine server termination separately (up to 14 seconds)
// before display teardown, sync and poweroff. Leave time for those steps,
// including when a dead renderer has stalled Wine during game shutdown.
const SHUTDOWN_ESCALATION_TIMEOUT: Duration = Duration::from_secs(60);
const COORDINATOR_WAKE_INTERVAL: Duration = Duration::from_millis(8);
const GPU_PENDING_WORK_WAKE_MIN: Duration = Duration::from_micros(100);
const GPU_PENDING_WORK_WAKE_MAX: Duration = Duration::from_millis(2);
// Do not make libslirp inherit the graphics completion spin-up cadence. Guest
// TX is handled synchronously by the virtio queue; this bounds only unsolicited
// host->guest socket polling while the GPU coordinator is waking frequently.
const NETWORK_POLL_INTERVAL: Duration = Duration::from_millis(2);
const MAX_PRESENTATION_STALL_TIMEOUT: Duration = Duration::from_secs(60 * 60);

// The coordinator manually services Cocoa/Metal instead of entering NSApplication's
// run loop. Drain temporary Objective-C objects at each graphics service boundary;
// owned Retained objects in the presenter and GPU device survive this scope.
fn host_graphics_scope<R>(
    work: impl for<'pool> FnOnce(objc2::rc::AutoreleasePool<'pool>) -> R,
) -> R {
    objc2::rc::autoreleasepool(work)
}

const SIGTERM: i32 = 15;
const SIGNAL_ERROR: usize = usize::MAX;

// SIGTERM is the native controller's request for a clean guest shutdown. The
// handler does only the async-signal-safe atomic store; the coordinator later
// serializes the normal guest-agent request on its own thread.
static GRACEFUL_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static STORAGE_RESUME_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn request_storage_resume(_signal: i32) {
    STORAGE_RESUME_REQUESTED.store(true, Ordering::Release);
}

fn install_storage_resume_signal_handler() -> Result<()> {
    STORAGE_RESUME_REQUESTED.store(false, Ordering::Release);
    // SAFETY: installed before vCPU threads; the handler only sets an atomic.
    if unsafe { signal(libc::SIGUSR2, request_storage_resume as *const () as usize) }
        == SIGNAL_ERROR
    {
        bail!(
            "could not install storage resume handler: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

extern "C" fn request_graceful_stop(_signal: i32) {
    GRACEFUL_STOP_REQUESTED.store(true, Ordering::Release);
}

#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    fn signal(signal: i32, handler: usize) -> usize;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn hv_vm_get_max_vcpu_count(max_vcpu_count: *mut u32) -> i32;
    fn hv_vm_create(config: *mut c_void) -> i32;
    fn hv_vm_destroy() -> i32;
    fn hv_vm_allocate(address: *mut *mut c_void, size: usize, flags: u64) -> i32;
    fn hv_vm_deallocate(address: *mut c_void, size: usize) -> i32;
    fn hv_vm_map(address: *mut c_void, ipa: u64, size: usize, flags: u64) -> i32;
    fn hv_vm_unmap(ipa: u64, size: usize) -> i32;
    #[cfg(feature = "venus")]
    fn hv_vm_protect(ipa: u64, size: usize, flags: u64) -> i32;
    fn hv_gic_get_distributor_size(size: *mut usize) -> i32;
    fn hv_gic_get_distributor_base_alignment(alignment: *mut usize) -> i32;
    fn hv_gic_get_redistributor_size(size: *mut usize) -> i32;
    fn hv_gic_get_redistributor_region_size(size: *mut usize) -> i32;
    fn hv_gic_get_redistributor_base_alignment(alignment: *mut usize) -> i32;
    fn hv_gic_config_create() -> *mut c_void;
    fn hv_gic_config_set_distributor_base(config: *mut c_void, address: u64) -> i32;
    fn hv_gic_config_set_redistributor_base(config: *mut c_void, address: u64) -> i32;
    fn hv_gic_create(config: *mut c_void) -> i32;
    fn hv_gic_set_spi(intid: u32, level: bool) -> i32;
    fn hv_gic_get_redistributor_base(vcpu: u64, address: *mut u64) -> i32;
    fn os_release(object: *mut c_void);
    fn hv_vcpu_create(vcpu: *mut u64, exit: *mut *mut c_void, config: *mut c_void) -> i32;
    fn hv_vcpu_destroy(vcpu: u64) -> i32;
    fn hv_vcpu_get_reg(vcpu: u64, reg: u32, value: *mut u64) -> i32;
    fn hv_vcpu_set_reg(vcpu: u64, reg: u32, value: u64) -> i32;
    fn hv_vcpu_get_sys_reg(vcpu: u64, reg: u16, value: *mut u64) -> i32;
    fn hv_vcpu_set_sys_reg(vcpu: u64, reg: u16, value: u64) -> i32;
    fn hv_vcpu_run(vcpu: u64) -> i32;
    fn hv_vcpus_exit(vcpus: *mut u64, vcpu_count: u32) -> i32;
}

fn install_graceful_stop_signal_handler() -> Result<()> {
    GRACEFUL_STOP_REQUESTED.store(false, Ordering::Release);
    // SAFETY: This direct-VMM process installs one minimal handler before it
    // starts vCPU threads. The handler only stores to an atomic flag.
    let previous = unsafe { signal(SIGTERM, request_graceful_stop as *const () as usize) };
    if previous == SIGNAL_ERROR {
        bail!(
            "could not install the graceful shutdown signal handler: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[cfg(feature = "venus")]
#[link(name = "System")]
unsafe extern "C" {
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: i32,
        flags: i32,
        file_descriptor: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(address: *mut c_void, length: usize) -> i32;
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VcpuExitException {
    syndrome: u64,
    virtual_address: u64,
    physical_address: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VcpuExit {
    reason: u32,
    exception: VcpuExitException,
}

#[derive(Debug)]
pub(crate) struct ProbeReport {
    pub(crate) maximum_vcpus: u32,
    pub(crate) ipa_granule_bytes: usize,
    pub(crate) memory_bytes: usize,
    pub(crate) guest_ram_base: u64,
    pub(crate) vcpu_id: u64,
    pub(crate) exit_state_available: bool,
}

#[derive(Debug)]
pub(crate) struct BootReport {
    pub(crate) vcpu_id: u64,
    pub(crate) completion: &'static str,
    pub(crate) serial_bytes: usize,
    pub(crate) guest_powered_off: bool,
    pub(crate) failure: Option<String>,
}

struct CpuRunReport {
    vcpu_id: u64,
    completion: &'static str,
    guest_powered_off: bool,
    failure: Option<String>,
}

pub(crate) fn probe(memory_bytes: usize) -> Result<ProbeReport> {
    let mut vm = VirtualMachine::create()?;
    let maximum_vcpus = vm.maximum_vcpus()?;
    let mut memory = GuestMemory::allocate(memory_bytes, GUEST_RAM_BASE)?;
    let mut vcpu = VirtualCpu::create()?;

    let report = ProbeReport {
        maximum_vcpus,
        ipa_granule_bytes: vm.ipa_granule_bytes(),
        memory_bytes,
        guest_ram_base: GUEST_RAM_BASE,
        vcpu_id: vcpu.id,
        exit_state_available: !vcpu.exit_state.is_null(),
    };

    vcpu.destroy()?;
    memory.destroy()?;
    vm.destroy()?;
    Ok(report)
}

/// Exercise the exact 4 KiB external-mapping lifecycle that Venus uses.
///
/// This creates no guest disk or renderer process. It checks the live
/// Hypervisor.framework calls for an offset mapping, adjacent mapping,
/// permission transition, explicit unmap/remap, and destruction of a still
/// live neighbour mapping.
#[cfg(feature = "venus")]
pub(crate) fn mapping_probe() -> Result<()> {
    const EXTERNAL_IPA: u64 = 0xe_0000_1000;
    let page = HVF_IPA_GRANULE_BYTES;
    let mut vm = VirtualMachine::create()?;
    // Host allocation granularity is separate from the 4 KiB IPA granule.
    // Hypervisor.framework may require this backing allocation to be 16 KiB.
    let mut guest_memory = GuestMemory::allocate(16 * 1024, GUEST_RAM_BASE)?;
    let host_memory = HostMapping::allocate(page * 2)?;

    let result: Result<()> = (|| {
        guest_memory.map_external(EXTERNAL_IPA, host_memory.address as usize, page)?;
        guest_memory.map_external(
            EXTERNAL_IPA + page as u64,
            host_memory.address as usize + page,
            page,
        )?;
        guest_memory.protect_external(EXTERNAL_IPA, page, HV_MEMORY_READ)?;
        guest_memory.protect_external(EXTERNAL_IPA, page, HV_MEMORY_READ | HV_MEMORY_WRITE)?;
        // STR and STP exercise both a decodable scalar abort and an ISV=0
        // pair-store abort. Neither may be mistaken for MMIO or advance PC.
        for (name, instruction, words) in [
            ("str", 0xf900_0001_u32, 1),
            ("stp", 0xa900_0401, 2),
            ("stlr", 0xc89f_fc01, 1),
        ] {
            probe_protected_store(
                &mut guest_memory,
                &host_memory,
                EXTERNAL_IPA,
                instruction,
                words,
            )?;
            eprintln!("HVF protected {name}: write fault, unchanged PC, retry wrote exact bytes");
        }
        guest_memory.unmap_external(EXTERNAL_IPA, page)?;
        guest_memory.map_external(EXTERNAL_IPA, host_memory.address as usize, page)?;
        guest_memory.unmap_external(EXTERNAL_IPA, page)?;
        // Leave the adjacent page installed: `destroy` must tear it down.
        Ok(())
    })();
    let cleanup = guest_memory.destroy().and_then(|()| vm.destroy());
    result?;
    cleanup?;
    Ok(())
}

#[cfg(feature = "venus")]
fn probe_protected_store(
    memory: &mut GuestMemory,
    host: &HostMapping,
    address: u64,
    instruction: u32,
    words: usize,
) -> Result<()> {
    let page = HVF_IPA_GRANULE_BYTES;
    let value = 0x0123_4567_89ab_cdef_u64;
    let mut vcpu = VirtualCpu::create()?;
    let result = (|| {
        memory.write(GUEST_RAM_BASE, &instruction.to_le_bytes())?;
        memory.write(GUEST_RAM_BASE + 4, &0xd400_0002_u32.to_le_bytes())?; // HVC #0
        // SAFETY: `host` owns at least two mapped pages for the whole probe.
        unsafe {
            std::ptr::write_bytes(host.address.cast::<u8>(), 0, page);
        }
        let sctlr = vcpu.get_sys_reg(HV_SYS_REG_SCTLR_EL1)?;
        prepare_vcpu_start(&vcpu, 0, GUEST_RAM_BASE, [address, value, 0, 0], sctlr & !1)?;
        memory.protect_external(address, page, HV_MEMORY_READ)?;
        vcpu.run()?;
        let exit = vcpu.exit()?;
        if exit.reason != HV_EXIT_REASON_EXCEPTION
            || !presenter_write_fault(exit.exception.syndrome, exit.exception.physical_address)
            || vcpu.get_reg(HV_REG_PC)? != GUEST_RAM_BASE
        {
            bail!("protected store did not fault before advancing PC: {exit:?}");
        }
        eprintln!(
            "HVF protected store fault: syndrome={:#x}, ISV={}, IPA={:#x}",
            exit.exception.syndrome,
            (exit.exception.syndrome >> 24) & 1,
            exit.exception.physical_address
        );
        // SAFETY: The stopped vCPU and probe exclusively own these pages.
        let before = unsafe { std::slice::from_raw_parts(host.address.cast::<u8>(), words * 8) };
        if before.iter().any(|byte| *byte != 0) {
            bail!("protected store partially wrote before its abort");
        }
        memory.protect_external(address, page, HV_MEMORY_READ | HV_MEMORY_WRITE)?;
        vcpu.run()?;
        let exit = vcpu.exit()?;
        if exit.reason != HV_EXIT_REASON_EXCEPTION
            || (exit.exception.syndrome >> 26) & 0x3f != ESR_EC_HVC_AARCH64
        {
            bail!("retried protected store did not reach HVC: {exit:?}");
        }
        // SAFETY: The owned mapping is live and the vCPU stopped at HVC.
        let bytes = unsafe { std::slice::from_raw_parts(host.address.cast::<u8>(), words * 8) };
        for word in bytes.as_chunks::<8>().0 {
            if *word != value.to_le_bytes() {
                bail!("retried store changed the wrong bytes");
            }
        }
        Ok(())
    })();
    let cleanup = vcpu.destroy();
    result?;
    cleanup
}

#[allow(clippy::too_many_lines)]
pub(crate) fn boot(request: &DirectBootRequest) -> Result<BootReport> {
    if request.control == ControlMode::Enabled {
        install_graceful_stop_signal_handler()?;
    }
    let _owner_watch = request
        .host_owns_force_stop
        .then(|| {
            crate::owner_watch::OwnerWatch::start(|| {
                GRACEFUL_STOP_REQUESTED.store(true, Ordering::Release);
            })
        })
        .transpose()?;
    let hardware_tso =
        debug_hardware_tso(std::env::var("LIMEN_DEBUG_DISABLE_TSO").ok().as_deref())?;
    let advertise_tso = experimental_tso_abi(
        std::env::var("LIMEN_EXPERIMENTAL_TSO_ABI").ok().as_deref(),
        hardware_tso,
    )?;
    let memory_bytes: usize = request
        .memory_bytes
        .try_into()
        .context("guest memory does not fit the host address space")?;
    let kernel = fs::read(&request.kernel)
        .with_context(|| format!("could not read kernel {}", request.kernel.display()))?;
    let initrd = fs::read(&request.initrd)
        .with_context(|| format!("could not read initrd {}", request.initrd.display()))?;
    let mut vm = VirtualMachine::create()?;
    let maximum_vcpus = vm.maximum_vcpus()?;
    let requested_vcpus: u32 = request
        .cpus
        .try_into()
        .context("requested vCPU count does not fit u32")?;
    if requested_vcpus > maximum_vcpus {
        bail!(
            "requested {} vCPUs, but Hypervisor.framework supports at most {maximum_vcpus}",
            request.cpus
        );
    }
    let gic = GicLayout::query()?;
    let advertised_gicr_size = gic.redistributor_size_for(request.cpus)?;
    let kernel_start = kernel_entry(&kernel)?;
    let initrd_end = checked_end(INITRD_START, initrd.len(), "initrd")?;
    // The gamepad and automatic input have no production source: expose them
    // only in the existing explicit device-smoke fixture.
    let inject_scripted_input =
        command_line_has_flag(&request.command_line, "limen.device_smoke=1");
    let free_page_reporting = free_page_reporting_enabled(&request.command_line)?;
    let dtb = machine::build_device_tree(&DeviceTree {
        cpu_count: request.cpus,
        memory_size: request.memory_bytes,
        command_line: &request.command_line,
        always_on_tso: advertise_tso,
        initrd: Some((INITRD_START, initrd_end)),
        gicd_size: gic.distributor_size as u64,
        gicr_size: advertised_gicr_size,
        has_block_device: request.disk.is_some(),
        has_console_device: request.control != ControlMode::Disabled
            || request.console_socket.is_some(),
        has_gpu_device: request.gpu,
        has_input_devices: request.input,
        has_gamepad_device: request.input && inject_scripted_input,
        has_network_device: request.network || request.internet,
        has_sound_device: request.audio,
        has_shared_folders_device: !request.shared_folders.is_empty()
            || request.shared_folders_file.is_some(),
        has_balloon_device: free_page_reporting,
    })?;
    validate_boot_layout(
        memory_bytes,
        kernel_start,
        kernel.len(),
        initrd.len(),
        dtb.len(),
    )?;

    vm.create_gic(&gic)?;
    let mut memory = GuestMemory::allocate_with(memory_bytes, GUEST_RAM_BASE, free_page_reporting)?;
    memory.write(kernel_start, &kernel)?;
    memory.write(INITRD_START, &initrd)?;
    memory.write(DTB_START, &dtb)?;
    if request.disk.is_some() {
        // The app clears its unclean-disk marker after a failed start only if
        // this line never appeared; print it before the first open.
        eprintln!("{}", limen_core::DISK_OPENING_MARKER);
    }
    let mut block = request.disk.as_deref().map(BlockDevice::open).transpose()?;
    let mut console = if let Some(path) = &request.console_socket {
        Some(ConsoleDevice::with_recovery(path)?)
    } else {
        (request.control != ControlMode::Disabled).then(ConsoleDevice::new)
    };
    let mut gpu = if request.gpu {
        Some(create_gpu(
            request.graphics,
            request.display.as_ref(),
            request.memory_bytes,
        )?)
    } else {
        None
    };
    let mut inputs = request
        .input
        .then(|| InputDevice::for_guest(inject_scripted_input));
    let mut network = if request.internet {
        Some(NetDevice::internet(
            request.ssh_port,
            request.local_network,
        )?)
    } else {
        request.network.then(NetDevice::deterministic)
    };
    let mut sound = request.audio.then(SoundDevice::host_output);
    let mut balloon = free_page_reporting.then(BalloonDevice::free_page_reporting);
    let mut shares = (!request.shared_folders.is_empty() || request.shared_folders_file.is_some())
        .then(|| FsDevice::new(&request.shared_folders))
        .transpose()?;
    for folder in &request.shared_folders {
        eprintln!(
            "sharing {} with the guest as {}{}",
            folder.path.display(),
            folder.guest_path(),
            if folder.read_only { " (read-only)" } else { "" }
        );
    }
    let mut share_watcher = request
        .shared_folders_file
        .as_deref()
        .map(ShareListWatcher::new);
    let mut control = DirectControl::new(request.control, request.clipboard);
    install_storage_resume_signal_handler()?;

    eprintln!(
        "starting direct guest: {} vCPUs, {} MiB, {} KiB HVF IPA; kernel={kernel_start:#x}, initrd={INITRD_START:#x}, dtb={DTB_START:#x}",
        request.cpus,
        memory_bytes / (1024 * 1024),
        vm.ipa_granule_bytes() / 1024,
    );
    let mut serial = SerialOutput::new(&request.success_marker);
    let presentation_stall_timeout = parse_presentation_stall_timeout(&request.command_line)?;
    let run_result = run_vcpus(
        request.cpus,
        kernel_start,
        &mut memory,
        &mut block,
        &mut console,
        &mut gpu,
        &mut inputs,
        &mut network,
        &mut sound,
        &mut balloon,
        &mut shares,
        &mut share_watcher,
        &mut control,
        &mut serial,
        request.display.is_some(),
        request.wait_for_poweroff,
        if request.host_owns_force_stop {
            HostShutdownPolicy::AppForceStop
        } else {
            HostShutdownPolicy::Escalate
        },
        inject_scripted_input,
        presentation_stall_timeout,
        hardware_tso,
    );
    let mut cleanup_result = Ok(());
    if let Some(gpu) = gpu.as_mut()
        && let Err(error) = gpu.shutdown(&mut memory)
        && cleanup_result.is_ok()
    {
        cleanup_result = Err(error);
    }
    if let Some(sound) = sound.as_mut()
        && let Err(error) = sound.shutdown()
        && cleanup_result.is_ok()
    {
        cleanup_result = Err(error);
    }
    drop(gpu);
    if let Err(error) = memory.destroy()
        && cleanup_result.is_ok()
    {
        cleanup_result = Err(error);
    }
    if let Err(error) = vm.destroy()
        && cleanup_result.is_ok()
    {
        cleanup_result = Err(error);
    }
    let mut run = run_result?;
    if let Err(error) = cleanup_result {
        if !run.guest_powered_off {
            return Err(error);
        }
        // Renderer teardown can fail after the guest made its disk read-only
        // and powered off. Keep that failure without turning it into disk loss.
        let previous = run.failure.take().unwrap_or_default();
        run.failure = Some(format!("{previous}; host teardown failed: {error:#}"));
    }
    let report = BootReport {
        vcpu_id: run.vcpu_id,
        completion: run.completion,
        serial_bytes: serial.bytes_written(),
        guest_powered_off: run.guest_powered_off,
        failure: run.failure,
    };
    Ok(report)
}

fn create_gpu(
    graphics: bool,
    display: Option<&DisplayPreferences>,
    guest_memory_bytes: u64,
) -> Result<GpuDevice> {
    let frame_sink = display
        .map(|display| {
            if let Some(session_id) = std::env::var_os("LIMEN_PRESENTATION_SESSION") {
                let session_id = session_id
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("LIMEN_PRESENTATION_SESSION is not UTF-8"))?;
                let configuration_id = std::env::var("LIMEN_PRESENTATION_CONFIGURATION")
                    .context("embedded presentation is missing its configuration identity")?;
                EmbeddedPresentationSink::create(display, session_id, configuration_id)
            } else {
                MetalWindowSink::create(display)
            }
        })
        .transpose()?;
    let mut gpu = if graphics {
        #[cfg(feature = "venus")]
        {
            if let Some(frame_sink) = frame_sink {
                GpuDevice::new_graphics_with_frame_sink(frame_sink)
            } else {
                GpuDevice::new_graphics()
            }
        }
        #[cfg(not(feature = "venus"))]
        bail!("--graphics requires building limen-vmm with the venus feature");
    } else {
        Ok::<GpuDevice, anyhow::Error>(
            frame_sink.map_or_else(GpuDevice::new, GpuDevice::new_with_frame_sink),
        )
    }?;
    gpu.set_guest_memory_budget(guest_memory_bytes)?;
    if let Some(display) = display {
        gpu.set_initial_display_mode(u32::from(display.width), u32::from(display.height));
        gpu.set_display_refresh_hz(display.refresh_hz);
    }
    Ok(gpu)
}

fn command_line_has_flag(command_line: &str, flag: &str) -> bool {
    command_line
        .split_ascii_whitespace()
        .any(|argument| argument == flag)
}

/// Parse the opt-in game-validation watchdog. A normal interactive desktop is
/// allowed to be visually idle, so this is never inferred from the presence of
/// a graphics device. The timer begins only after the first host-presented
/// frame; long initial loading therefore remains a separate condition.
/// Free-page reporting is on unless `limen.free_page_reporting=0`.
fn free_page_reporting_enabled(command_line: &str) -> Result<bool> {
    const PREFIX: &str = "limen.free_page_reporting=";
    let mut values = command_line
        .split_ascii_whitespace()
        .filter_map(|argument| argument.strip_prefix(PREFIX));
    let enabled = match values.next() {
        None | Some("1") => true,
        Some("0") => false,
        Some(value) => bail!("limen.free_page_reporting must be 0 or 1, got {value:?}"),
    };
    if values.next().is_some() {
        bail!("limen.free_page_reporting was specified more than once");
    }
    Ok(enabled)
}

fn parse_presentation_stall_timeout(command_line: &str) -> Result<Option<Duration>> {
    const PREFIX: &str = "limen.presentation_stall_seconds=";
    let mut values = command_line
        .split_ascii_whitespace()
        .filter_map(|argument| argument.strip_prefix(PREFIX));
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        bail!("presentation stall timeout was specified more than once");
    }
    let seconds = value
        .parse::<u64>()
        .with_context(|| format!("invalid presentation stall timeout {value:?}"))?;
    if seconds == 0 || seconds > MAX_PRESENTATION_STALL_TIMEOUT.as_secs() {
        bail!(
            "presentation stall timeout must be between 1 and {} seconds",
            MAX_PRESENTATION_STALL_TIMEOUT.as_secs()
        );
    }
    Ok(Some(Duration::from_secs(seconds)))
}

fn checked_end(start: u64, len: usize, label: &str) -> Result<u64> {
    start
        .checked_add(len as u64)
        .with_context(|| format!("{label} address range overflows"))
}

fn kernel_entry(kernel: &[u8]) -> Result<u64> {
    let text_offset = kernel
        .get(8..16)
        .context("kernel is too short to contain an ARM64 Image header")?;
    let text_offset = u64::from_le_bytes(
        text_offset
            .try_into()
            .expect("the ARM64 Image text_offset field is eight bytes"),
    );
    RAM_START
        .checked_add(text_offset)
        .context("kernel text offset overflows the guest address space")
}

fn validate_boot_layout(
    memory_bytes: usize,
    kernel_start: u64,
    kernel_bytes: usize,
    initrd_bytes: usize,
    dtb_bytes: usize,
) -> Result<()> {
    let ram_end = checked_end(RAM_START, memory_bytes, "guest RAM")?;
    let kernel_end = checked_end(kernel_start, kernel_bytes, "kernel")?;
    let initrd_end = checked_end(INITRD_START, initrd_bytes, "initrd")?;
    let dtb_end = checked_end(DTB_START, dtb_bytes, "device tree")?;
    if kernel_end > INITRD_START {
        bail!("kernel ends at {kernel_end:#x}, overlapping initrd at {INITRD_START:#x}");
    }
    if initrd_end > DTB_START {
        bail!("initrd ends at {initrd_end:#x}, overlapping device tree at {DTB_START:#x}");
    }
    if dtb_end > ram_end {
        bail!("device tree ends at {dtb_end:#x}, past guest RAM end {ram_end:#x}");
    }
    Ok(())
}

struct GicLayout {
    distributor_size: usize,
    redistributor_size: usize,
    redistributor_region_size: usize,
    distributor_alignment: usize,
    redistributor_alignment: usize,
}

impl GicLayout {
    fn query() -> Result<Self> {
        let distributor_size =
            query_size("hv_gic_get_distributor_size", hv_gic_get_distributor_size)?;
        let redistributor_size = query_size(
            "hv_gic_get_redistributor_size",
            hv_gic_get_redistributor_size,
        )?;
        let redistributor_region_size = query_size(
            "hv_gic_get_redistributor_region_size",
            hv_gic_get_redistributor_region_size,
        )?;
        let distributor_alignment = query_size(
            "hv_gic_get_distributor_base_alignment",
            hv_gic_get_distributor_base_alignment,
        )?;
        let redistributor_alignment = query_size(
            "hv_gic_get_redistributor_base_alignment",
            hv_gic_get_redistributor_base_alignment,
        )?;
        if !GICD_START.is_multiple_of(distributor_alignment as u64) {
            bail!("GIC distributor base is not aligned to {distributor_alignment:#x}");
        }
        if !GICR_START.is_multiple_of(redistributor_alignment as u64) {
            bail!("GIC redistributor base is not aligned to {redistributor_alignment:#x}");
        }
        if GICD_START + distributor_size as u64 > GICR_START {
            bail!("GIC distributor overlaps the redistributor region");
        }
        if GICR_START + redistributor_region_size as u64 > UART_START {
            bail!(
                "GIC redistributor region {GICR_START:#x}..{:#x} overlaps the UART at {UART_START:#x}",
                GICR_START + redistributor_region_size as u64
            );
        }
        Ok(Self {
            distributor_size,
            redistributor_size,
            redistributor_region_size,
            distributor_alignment,
            redistributor_alignment,
        })
    }

    fn redistributor_size_for(&self, cpu_count: usize) -> Result<u64> {
        let size = self
            .redistributor_size
            .checked_mul(cpu_count)
            .context("GIC redistributor size overflows")?;
        if size > self.redistributor_region_size {
            bail!(
                "{cpu_count} vCPUs need {size:#x} bytes of GIC redistributors, but the host region has {:#x}",
                self.redistributor_region_size
            );
        }
        Ok(size as u64)
    }
}

fn query_size(operation: &str, query: unsafe extern "C" fn(*mut usize) -> i32) -> Result<usize> {
    let mut value = 0;
    // SAFETY: `value` is valid writable storage for this synchronous call.
    check(operation, unsafe { query(&raw mut value) })?;
    if value == 0 {
        bail!("{operation} returned zero")
    }
    Ok(value)
}

/// Guest UART output. Every byte is forwarded to stdout (the app's bounded
/// log pump owns retention); the VMM keeps no history beyond the longest
/// marker, so a guest printing forever costs constant memory and each byte
/// is scanned once instead of re-searching everything printed so far.
struct SerialOutput {
    markers: limen_core::bounded::MarkerScanner,
    goal_reached: bool,
    guest_failure: crate::guest_failure::GuestFailureMonitor,
}

impl SerialOutput {
    const SUCCESS: usize = 0;
    const CONTROL_READY: usize = 1;
    const INPUT_READY: usize = 2;

    fn new(marker: &str) -> Self {
        Self {
            markers: limen_core::bounded::MarkerScanner::new([
                marker.as_bytes(),
                CONTROL_READY_MARKER,
                INPUT_READY_MARKER,
            ]),
            goal_reached: false,
            guest_failure: crate::guest_failure::GuestFailureMonitor::default(),
        }
    }

    fn write(&mut self, byte: u8) -> Result<bool> {
        io::stdout().write_all(&[byte])?;
        io::stdout().flush()?;
        self.guest_failure.push(byte);
        let matched = self.markers.push(byte).contains(&Self::SUCCESS);
        self.goal_reached |= matched;
        Ok(matched)
    }

    fn control_ready(&self) -> bool {
        self.markers.seen(Self::CONTROL_READY)
    }

    fn input_ready(&self) -> bool {
        self.markers.seen(Self::INPUT_READY)
    }

    fn bytes_written(&self) -> usize {
        usize::try_from(self.markers.total()).unwrap_or(usize::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlStage {
    WaitingForPort,
    AwaitHello,
    AwaitCapabilities,
    AwaitSteamLibrary,
    AwaitShutdown,
    WaitingForPoweroff,
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlPolicy {
    Probe,
    ProbeAndShutdown,
    KeepRunning,
}

impl ControlPolicy {
    const fn from_mode(mode: ControlMode) -> Self {
        match mode {
            ControlMode::Disabled | ControlMode::Probe => Self::Probe,
            ControlMode::ProbeAndShutdown => Self::ProbeAndShutdown,
            ControlMode::Enabled => Self::KeepRunning,
        }
    }

    const fn keeps_running(self) -> bool {
        matches!(self, Self::KeepRunning)
    }

    const fn shuts_down_after_probe(self) -> bool {
        matches!(self, Self::ProbeAndShutdown)
    }
}

#[allow(clippy::struct_excessive_bools)] // Negotiated optional agent features and one-time log suppression.
struct DirectControl {
    supports_gamepads: bool,
    gamepads: limen_protocol::GamepadSnapshot,
    gamepad_pending: bool,
    gamepad_dirty: bool,
    gamepad_last_poll: Instant,
    gamepad_received: Option<Instant>,
    queued_window_commands: VecDeque<limen_protocol::WindowRequest>,
    policy: ControlPolicy,
    stage: ControlStage,
    decoder: FrameDecoder,
    library_requested: bool,
    supports_steam_library: bool,
    supports_clipboard: bool,
    supports_display_report: bool,
    window_commands: Option<Receiver<limen_protocol::WindowRequest>>,
    supports_window_control: bool,
    supports_window_overview: bool,
    window_pending: bool,
    window_last_poll: Instant,
    /// Unchanged polled lists are re-sent only as a heartbeat, inside the
    /// app's 5 s freshness window; each one is a full JSON line.
    window_command_pending: bool,
    window_last_report: Option<(String, Instant)>,
    display_mode_owned: Option<bool>,
    display_mode_ownership_changed: bool,
    display_report_pending: bool,
    display_report_last_poll: Instant,
    display_report: Option<limen_core::GuestDisplayReport>,
    display_report_changed: bool,
    clipboard_mode: ClipboardSharing,
    clipboard: Option<HostClipboard>,
    clipboard_pending: Option<ClipboardPending>,
    clipboard_drop_pending_response: bool,
    clipboard_next_id: u64,
    clipboard_last_poll: Instant,
    clipboard_last_guest_text: Option<String>,
    clipboard_last_mac_text: Option<String>,
    clipboard_retry_mac_text: Option<String>,
    clipboard_error_logged: bool,
}

enum ClipboardPending {
    Get { id: u64 },
    Set { id: u64, text: String },
}

fn window_response_report(body: &ResponseBody) -> limen_protocol::WindowReport {
    match body {
        ResponseBody::Success {
            payload: ResponsePayload::WindowControl { report },
        } => report.as_ref().clone(),
        ResponseBody::Error { error } => limen_protocol::WindowReport {
            message: error.message.clone(),
            error: true,
            ..Default::default()
        },
        ResponseBody::Success { .. } => limen_protocol::WindowReport {
            message: "Unexpected guest window response".into(),
            error: true,
            ..Default::default()
        },
    }
}

// The app uses a private socket, independent of disk-lease stdin. Developer
// harnesses can still use stdin. Forward over the negotiated
// virtio-console agent channel; never turn these requests into input events.
fn window_command_ingress() -> Option<Receiver<limen_protocol::WindowRequest>> {
    std::env::var_os("LIMEN_HOST_WINDOW_CONTROL")?;
    let (tx, rx) = mpsc::sync_channel(8);
    thread::spawn(move || {
        let mut input: Box<dyn io::BufRead> =
            if let Some(path) = std::env::var_os("LIMEN_HOST_WINDOW_CONTROL_SOCKET") {
                match std::os::unix::net::UnixStream::connect(path) {
                    Ok(stream) => Box::new(io::BufReader::new(stream)),
                    Err(error) => {
                        eprintln!("Guest window control socket connection failed: {error}");
                        return;
                    }
                }
            } else {
                Box::new(io::BufReader::new(io::stdin()))
            };
        loop {
            let mut line = Vec::new();
            // Bound even malformed callers before allocating a whole line.
            for byte in input.by_ref().bytes().take(4097) {
                let Ok(byte) = byte else { return };
                if byte == b'\n' {
                    break;
                }
                line.push(byte);
            }
            if line.is_empty() || line.len() > 4096 {
                return;
            }
            let Ok(request) = serde_json::from_slice(&line) else {
                return;
            };
            if tx.send(request).is_err() {
                return;
            }
        }
    });
    Some(rx)
}

impl DirectControl {
    fn new(mode: ControlMode, clipboard_mode: ClipboardSharing) -> Option<Self> {
        (mode != ControlMode::Disabled).then_some(Self {
            supports_gamepads: false,
            gamepads: [None; 4],
            gamepad_pending: false,
            gamepad_dirty: false,
            gamepad_last_poll: Instant::now(),
            gamepad_received: None,
            queued_window_commands: VecDeque::new(),
            policy: ControlPolicy::from_mode(mode),
            stage: ControlStage::WaitingForPort,
            decoder: FrameDecoder::new(),
            library_requested: false,
            supports_steam_library: false,
            supports_clipboard: false,
            supports_display_report: false,
            window_commands: window_command_ingress(),
            supports_window_control: false,
            supports_window_overview: false,
            window_pending: false,
            window_last_poll: Instant::now(),
            window_command_pending: false,
            window_last_report: None,
            display_mode_owned: None,
            display_mode_ownership_changed: false,
            display_report_pending: false,
            display_report_last_poll: Instant::now(),
            display_report: None,
            display_report_changed: false,
            clipboard_mode,
            clipboard: (clipboard_mode != ClipboardSharing::Off).then(HostClipboard::new),
            clipboard_pending: None,
            clipboard_drop_pending_response: false,
            clipboard_next_id: 100,
            clipboard_last_poll: Instant::now(),
            clipboard_last_guest_text: None,
            clipboard_last_mac_text: None,
            clipboard_retry_mac_text: None,
            clipboard_error_logged: false,
        })
    }

    fn set_clipboard_mode(&mut self, mode: ClipboardSharing) {
        if self.clipboard_mode == mode {
            return;
        }
        // Changing direction starts a fresh baseline on both sides. A request
        // already sent to the guest may finish, but its response must not
        // publish clipboard text after the player revokes that direction.
        self.clipboard_drop_pending_response = self.clipboard_pending.is_some();
        self.clipboard_mode = mode;
        self.clipboard = (mode != ClipboardSharing::Off).then(HostClipboard::new);
        self.clipboard_last_guest_text = None;
        self.clipboard_last_mac_text = None;
        self.clipboard_retry_mac_text = None;
        self.clipboard_error_logged = false;
        self.clipboard_last_poll = Instant::now()
            .checked_sub(Duration::from_millis(400))
            .unwrap_or_else(Instant::now);
    }

    fn poll(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
        agent_ready: bool,
    ) -> Result<bool> {
        let console_output = console.take_output(0)?;
        if !console_output.is_empty() {
            io::stdout().write_all(&console_output)?;
            io::stdout().flush()?;
        }

        if self.stage == ControlStage::WaitingForPort && console.guest_open(1) && agent_ready {
            let hello = Message::Request(Request {
                id: 1,
                command: RequestCommand::Hello {
                    host_version: env!("CARGO_PKG_VERSION").to_owned(),
                    minimum_protocol: PROTOCOL_VERSION,
                    maximum_protocol: PROTOCOL_VERSION,
                    requested_features: vec![AgentFeature::WindowOverview],
                    gamepad_forwarding: true,
                },
            });
            queue_message(console, memory, &hello)?;
            self.stage = ControlStage::AwaitHello;
        }

        let output = console.take_output(1)?;
        if !output.is_empty() {
            self.decoder.push(&output)?;
        }
        while let Some(message) = self.decoder.next_message()? {
            let Message::Response(response) = message else {
                bail!("guest control agent sent a request to the host");
            };
            self.handle_response(console, memory, &response)?;
        }
        self.poll_clipboard(console, memory)?;
        self.drain_host_commands();
        self.poll_gamepads(console, memory)?;
        if self.stage == ControlStage::Complete
            && self.supports_window_control
            && self.window_commands.is_some()
            && !self.window_pending
        {
            let command = self.queued_window_commands.pop_front();
            let command = if command == Some(limen_protocol::WindowRequest::Overview)
                && !self.supports_window_overview
            {
                let report = limen_protocol::WindowReport {
                    message: "Guest agent has no window overview support".into(),
                    error: true,
                    ..Default::default()
                };
                eprintln!("LIMEN_WINDOW_REPORT:{}", serde_json::to_string(&report)?);
                None
            } else {
                command
            };
            let commanded = command.is_some();
            if commanded || self.window_last_poll.elapsed() >= Duration::from_secs(1) {
                queue_message(
                    console,
                    memory,
                    &Message::Request(Request {
                        id: u64::MAX - 1,
                        command: RequestCommand::WindowControl {
                            request: command.unwrap_or(limen_protocol::WindowRequest::List),
                        },
                    }),
                )?;
                self.window_command_pending = commanded;
                self.window_pending = true;
                self.window_last_poll = Instant::now();
            }
        }
        if self.stage == ControlStage::Complete
            && self.supports_display_report
            && !self.display_report_pending
            && self.display_report_last_poll.elapsed() >= Duration::from_millis(500)
        {
            queue_message(
                console,
                memory,
                &Message::Request(Request {
                    id: u64::MAX,
                    command: RequestCommand::GetDisplayReport,
                }),
            )?;
            self.display_report_pending = true;
            self.display_report_last_poll = Instant::now();
        }
        Ok(self.stage == ControlStage::Complete)
    }

    fn drain_host_commands(&mut self) {
        // Drain controller traffic independently of compositor replies. Keep
        // only the latest snapshot, avoiding a backlog of old stick positions.
        if let Some(commands) = &self.window_commands {
            while self.queued_window_commands.len() < 8 {
                let Ok(command) = commands.try_recv() else {
                    break;
                };
                if let limen_protocol::WindowRequest::SetGamepads { pads } = command {
                    if limen_protocol::valid_gamepads(&pads) {
                        self.gamepads = pads;
                        self.gamepad_dirty = true;
                        self.gamepad_received = Some(Instant::now());
                    }
                } else {
                    self.queued_window_commands.push_back(command);
                }
            }
        }
    }

    fn poll_gamepads(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if self.stage == ControlStage::Complete
            && self.supports_gamepads
            && !self.gamepad_pending
            && self.gamepad_last_poll.elapsed() >= Duration::from_millis(8)
            && (self.gamepad_dirty
                || self.gamepad_last_poll.elapsed() >= Duration::from_millis(250))
            && self.gamepad_received.is_some()
        {
            // A dead/disconnected UI must release devices even while the VM lives.
            if self
                .gamepad_received
                .is_some_and(|last| last.elapsed() > Duration::from_secs(1))
            {
                self.gamepads = [None; 4];
                self.gamepad_received = None;
            }
            queue_message(
                console,
                memory,
                &Message::Request(Request {
                    id: u64::MAX - 2,
                    command: RequestCommand::SetGamepads {
                        pads: self.gamepads,
                    },
                }),
            )?;
            self.gamepad_pending = true;
            self.gamepad_dirty = false;
            self.gamepad_last_poll = Instant::now();
        }
        Ok(())
    }

    fn handle_gamepad_response(&mut self, response: &Response) -> bool {
        if self.gamepad_pending && response.id == u64::MAX - 2 {
            self.gamepad_pending = false;
            if let ResponseBody::Error { error } = &response.body {
                eprintln!("LIMEN_GAMEPAD_ERROR:{}", error.message);
                self.supports_gamepads = false;
            }
            return true;
        }
        false
    }

    fn observe_window_response(&mut self, response: &Response) -> Result<()> {
        self.window_pending = false;
        let mut report = window_response_report(&response.body);
        self.display_mode_owned = report.display_ownership();
        self.display_mode_ownership_changed = true;
        report.gamepads_supported = self.supports_gamepads;
        let report = serde_json::to_string(&report)?;
        let repeat = self
            .window_last_report
            .as_ref()
            .is_some_and(|(last, at)| *last == report && at.elapsed() < Duration::from_secs(4));
        if self.window_command_pending || !repeat {
            eprintln!("LIMEN_WINDOW_REPORT:{report}");
            self.window_last_report = Some((report, Instant::now()));
        }
        self.window_command_pending = false;
        Ok(())
    }

    fn handle_response(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
        response: &Response,
    ) -> Result<()> {
        if self.handle_gamepad_response(response) {
            return Ok(());
        }
        if self.window_pending && response.id == u64::MAX - 1 {
            return self.observe_window_response(response);
        }
        if self.display_report_pending && response.id == u64::MAX {
            self.display_report_pending = false;
            if let ResponseBody::Success {
                payload: ResponsePayload::DisplayReport { report },
            } = &response.body
            {
                let report = report
                    .as_deref()
                    .filter(|report| report.is_valid())
                    .cloned();
                if self.display_report != report {
                    eprintln!("LIMEN_DISPLAY_REPORT:{}", serde_json::to_string(&report)?);
                    self.display_report = report;
                    self.display_report_changed = true;
                }
            } else {
                eprintln!("LIMEN_DISPLAY_REPORT_UNAVAILABLE:guest rejected telemetry request");
            }
            return Ok(());
        }
        if self.handle_clipboard_response(response)? {
            return Ok(());
        }
        let expected_id = match self.stage {
            ControlStage::AwaitHello => 1,
            ControlStage::AwaitCapabilities => 2,
            ControlStage::AwaitSteamLibrary => 3,
            ControlStage::AwaitShutdown => {
                if self.library_requested {
                    4
                } else {
                    3
                }
            }
            stage => bail!("guest sent a control response while host was in {stage:?}"),
        };
        if response.id != expected_id {
            bail!(
                "guest response ID {} does not match request {expected_id}",
                response.id
            );
        }

        match (self.stage, &response.body) {
            (
                ControlStage::AwaitHello,
                ResponseBody::Success {
                    payload:
                        ResponsePayload::Hello {
                            agent_version,
                            protocol_version,
                            features,
                        },
                },
            ) => self.handle_hello(console, memory, agent_version, *protocol_version, features)?,
            (
                ControlStage::AwaitCapabilities,
                ResponseBody::Success {
                    payload: ResponsePayload::Capabilities { capabilities },
                },
            ) => self.handle_capabilities(console, memory, capabilities)?,
            (
                ControlStage::AwaitSteamLibrary,
                ResponseBody::Success {
                    payload: ResponsePayload::SteamLibrary { library },
                },
            ) => self.handle_steam_library(console, memory, library)?,
            (
                ControlStage::AwaitShutdown,
                ResponseBody::Success {
                    payload: ResponsePayload::ShutdownAccepted,
                },
            ) => {
                eprintln!("direct guest accepted shutdown request");
                self.stage = ControlStage::WaitingForPoweroff;
            }
            // A Steam manifest being rewritten or an unusual library, or a
            // failed capability probe, must not end a running session
            // (2026-11-16 audit: this exited the VMM and quarantined the
            // disk). Continue without that report; probe runs stay strict.
            (
                stage @ (ControlStage::AwaitSteamLibrary | ControlStage::AwaitCapabilities),
                ResponseBody::Error { error },
            ) if self.policy.keeps_running() => {
                eprintln!(
                    "guest control {stage:?} failed ({}: {}); continuing without that report",
                    error.code, error.message
                );
                self.stage = ControlStage::Complete;
            }
            (_, ResponseBody::Error { error }) => {
                bail!("guest control error {}: {}", error.code, error.message)
            }
            (stage, _) => bail!("unexpected control response in {stage:?}"),
        }
        Ok(())
    }

    fn handle_hello(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
        agent_version: &str,
        protocol_version: u16,
        features: &[AgentFeature],
    ) -> Result<()> {
        self.supports_display_report = features.contains(&AgentFeature::DisplayReport);
        self.supports_gamepads = features.contains(&AgentFeature::Gamepads);
        self.supports_window_control = features.contains(&AgentFeature::WindowControl);
        self.supports_window_overview = features.contains(&AgentFeature::WindowOverview);
        if !self.supports_display_report {
            eprintln!(
                "LIMEN_DISPLAY_REPORT_UNAVAILABLE:guest agent has no display telemetry; refresh and app fps cannot be confirmed"
            );
        }
        if protocol_version != PROTOCOL_VERSION {
            bail!("agent selected protocol {protocol_version}, expected {PROTOCOL_VERSION}");
        }
        eprintln!("direct control connected: protocol {protocol_version}, agent {agent_version}");
        self.supports_steam_library = features.contains(&AgentFeature::SteamLibrary);
        self.supports_clipboard = features.contains(&AgentFeature::ClipboardText);
        queue_message(
            console,
            memory,
            &Message::Request(Request {
                id: 2,
                command: RequestCommand::GetCapabilities,
            }),
        )?;
        self.stage = ControlStage::AwaitCapabilities;
        Ok(())
    }

    fn handle_capabilities(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
        capabilities: &limen_core::RuntimeCapabilities,
    ) -> Result<()> {
        let report = serde_json::to_string(&capabilities.selection_projection())
            .context("could not serialize bounded guest capability report")?;
        eprintln!("LIMEN_CAPABILITIES_REPORT:{report}");
        for (backend, capability) in &capabilities.backends {
            if !capability.available {
                eprintln!(
                    "direct guest backend unavailable: {backend}: {}",
                    bounded_backend_diagnostics(&capability.diagnostics)
                );
            }
        }
        let guest = capabilities
            .guest
            .as_ref()
            .context("capability response omitted guest information")?;
        eprintln!(
            "direct guest capabilities: runtime={}, arch={}, kernel={}, ntsync={}, fex={}, backends={}",
            capabilities
                .runtime_bundle
                .as_deref()
                .unwrap_or("unverified"),
            guest.architecture,
            guest.kernel_release,
            guest.ntsync_available,
            guest.fex.is_some(),
            capabilities.backends.len()
        );
        if self.policy.keeps_running() && self.supports_steam_library {
            queue_message(
                console,
                memory,
                &Message::Request(Request {
                    id: 3,
                    command: RequestCommand::GetSteamLibrary,
                }),
            )?;
            self.library_requested = true;
            self.stage = ControlStage::AwaitSteamLibrary;
        } else if self.policy.shuts_down_after_probe() {
            self.queue_shutdown(console, memory, 3)?;
        } else {
            self.stage = ControlStage::Complete;
        }
        Ok(())
    }

    fn handle_steam_library(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
        library: &limen_core::SteamLibraryReport,
    ) -> Result<()> {
        let report = serde_json::to_string(&library)
            .context("could not serialize guest Steam library report")?;
        eprintln!("LIMEN_STEAM_LIBRARY_REPORT:{report}");
        if self.policy.shuts_down_after_probe() {
            self.queue_shutdown(console, memory, 4)?;
        } else {
            self.stage = ControlStage::Complete;
        }
        Ok(())
    }

    fn queue_shutdown(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
        request_id: u64,
    ) -> Result<()> {
        queue_message(
            console,
            memory,
            &Message::Request(Request {
                id: request_id,
                command: RequestCommand::Shutdown,
            }),
        )?;
        self.stage = ControlStage::AwaitShutdown;
        Ok(())
    }

    fn poll_clipboard(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        const POLL_INTERVAL: Duration = Duration::from_millis(400);
        const MAX_TEXT_BYTES: usize = 64 * 1024;
        if self.stage != ControlStage::Complete
            || self.clipboard_mode == ClipboardSharing::Off
            || !self.supports_clipboard
            || self.clipboard_pending.is_some()
            || self.clipboard_last_poll.elapsed() < POLL_INTERVAL
        {
            return Ok(());
        }
        self.clipboard_last_poll = Instant::now();
        let id = self.clipboard_next_id;
        self.clipboard_next_id = self.clipboard_next_id.wrapping_add(1);
        if self.clipboard_mode.allows_mac_to_linux() {
            let changed = self
                .clipboard
                .as_mut()
                .map_or(PasteboardChange::Unchanged, HostClipboard::changed_text);
            let text = match changed {
                PasteboardChange::Text(text) => {
                    self.clipboard_retry_mac_text = None;
                    Some(text)
                }
                PasteboardChange::NonText => {
                    self.clipboard_retry_mac_text = None;
                    None
                }
                PasteboardChange::Unchanged => self.clipboard_retry_mac_text.take(),
            };
            if let Some(text) = text {
                if text.len() <= MAX_TEXT_BYTES {
                    queue_message(
                        console,
                        memory,
                        &Message::Request(Request {
                            id,
                            command: RequestCommand::SetClipboardText { text: text.clone() },
                        }),
                    )?;
                    self.clipboard_pending = Some(ClipboardPending::Set { id, text });
                } else {
                    eprintln!("clipboard text exceeded 64 KiB; skipped Mac to Linux transfer");
                }
                return Ok(());
            }
        }
        if self.clipboard_mode.allows_linux_to_mac() {
            queue_message(
                console,
                memory,
                &Message::Request(Request {
                    id,
                    command: RequestCommand::GetClipboardText,
                }),
            )?;
            self.clipboard_pending = Some(ClipboardPending::Get { id });
        }
        Ok(())
    }

    fn handle_clipboard_response(&mut self, response: &Response) -> Result<bool> {
        let Some(pending) = self.clipboard_pending.as_ref() else {
            return Ok(false);
        };
        let expected_id = match pending {
            ClipboardPending::Get { id } | ClipboardPending::Set { id, .. } => *id,
        };
        if response.id != expected_id {
            return Ok(false);
        }
        let pending = self
            .clipboard_pending
            .take()
            .expect("matched clipboard request");
        if self.clipboard_drop_pending_response {
            self.clipboard_drop_pending_response = false;
            return Ok(true);
        }
        match (pending, &response.body) {
            (
                ClipboardPending::Set { text, .. },
                ResponseBody::Success {
                    payload: ResponsePayload::ClipboardTextSet,
                },
            ) => {
                self.clipboard_last_guest_text = Some(text.clone());
                self.clipboard_last_mac_text = Some(text);
                self.clipboard_error_logged = false;
            }
            (
                ClipboardPending::Get { .. },
                ResponseBody::Success {
                    payload: ResponsePayload::ClipboardText { text },
                },
            ) => {
                self.clipboard_error_logged = false;
                let first_read = self.clipboard_last_guest_text.is_none();
                let changed = self.clipboard_last_guest_text.as_ref() != Some(text);
                if text.len() > 64 * 1024 {
                    if changed {
                        eprintln!("clipboard text exceeded 64 KiB; skipped Linux to Mac transfer");
                    }
                } else if !first_read
                    && (changed || self.clipboard_last_mac_text.as_ref() != Some(text))
                    && let Some(clipboard) = self.clipboard.as_mut()
                {
                    if clipboard.set_text(text) {
                        self.clipboard_last_mac_text = Some(text.clone());
                    } else {
                        eprintln!("could not update Mac text clipboard");
                    }
                }
                self.clipboard_last_guest_text = Some(text.clone());
            }
            (ClipboardPending::Set { text, .. }, ResponseBody::Error { error }) => {
                if !self.clipboard_error_logged {
                    eprintln!("guest clipboard write unavailable: {}", error.code);
                    self.clipboard_error_logged = true;
                }
                self.clipboard_retry_mac_text = Some(text);
            }
            (ClipboardPending::Get { .. }, ResponseBody::Error { error }) => {
                if !self.clipboard_error_logged {
                    eprintln!("guest clipboard read unavailable: {}", error.code);
                    self.clipboard_error_logged = true;
                }
            }
            _ => bail!("unexpected clipboard response type"),
        }
        Ok(true)
    }

    fn shutdown_accepted(&self) -> bool {
        self.stage == ControlStage::WaitingForPoweroff
    }

    fn completes_boot_after_probe(&self) -> bool {
        self.stage == ControlStage::Complete && !self.policy.keeps_running()
    }

    fn request_shutdown(
        &mut self,
        console: &mut ConsoleDevice,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<bool> {
        if self.stage != ControlStage::Complete || self.clipboard_pending.is_some() {
            return Ok(false);
        }
        queue_message(
            console,
            memory,
            &Message::Request(Request {
                id: if self.library_requested { 4 } else { 3 },
                command: RequestCommand::Shutdown,
            }),
        )?;
        self.stage = ControlStage::AwaitShutdown;
        eprintln!("direct host requested graceful guest shutdown");
        Ok(true)
    }
}

#[cfg(test)]
mod gamepad_transport_tests {
    use super::*;
    use limen_protocol::{GamepadState, WindowRequest};

    #[test]
    fn controller_snapshots_coalesce_without_blocking_window_commands() {
        let mut control = DirectControl::new(ControlMode::Enabled, ClipboardSharing::Off).unwrap();
        let (sender, receiver) = mpsc::sync_channel(8);
        control.window_commands = Some(receiver);
        sender
            .send(WindowRequest::SetGamepads {
                pads: [Some(GamepadState::default()); 4],
            })
            .unwrap();
        sender.send(WindowRequest::ShowDesktop).unwrap();
        sender
            .send(WindowRequest::SetGamepads { pads: [None; 4] })
            .unwrap();
        sender.send(WindowRequest::List).unwrap();
        control.drain_host_commands();
        assert_eq!(control.gamepads, [None; 4]);
        assert!(control.gamepad_dirty);
        assert!(control.gamepad_received.is_some());
        assert_eq!(
            control.queued_window_commands.iter().collect::<Vec<_>>(),
            [&WindowRequest::ShowDesktop, &WindowRequest::List]
        );
    }

    #[test]
    fn invalid_snapshots_and_rejected_guest_support_cannot_forward_input() {
        let mut control = DirectControl::new(ControlMode::Enabled, ClipboardSharing::Off).unwrap();
        let (sender, receiver) = mpsc::sync_channel(8);
        control.window_commands = Some(receiver);
        let invalid = GamepadState {
            buttons: 0x8000,
            ..GamepadState::default()
        };
        sender
            .send(WindowRequest::SetGamepads {
                pads: [Some(invalid); 4],
            })
            .unwrap();
        control.drain_host_commands();
        assert_eq!(control.gamepads, [None; 4]);
        assert!(!control.gamepad_dirty);
        control.supports_gamepads = true;
        control.gamepad_pending = true;
        let response = Response {
            id: u64::MAX - 2,
            body: ResponseBody::Error {
                error: limen_protocol::RemoteError {
                    code: "unavailable".into(),
                    message: "offline fixture".into(),
                    retryable: false,
                },
            },
        };
        assert!(control.handle_gamepad_response(&response));
        assert!(!control.supports_gamepads);
        assert!(!control.gamepad_pending);
    }
}

/// Keep detailed probe failures in the host log without letting a failed guest
/// command turn the control channel into an unbounded log transport.
fn bounded_backend_diagnostics(diagnostics: &[String]) -> String {
    const MAX_DIAGNOSTICS: usize = 3;
    const MAX_CHARS_PER_DIAGNOSTIC: usize = 320;

    let details = diagnostics
        .iter()
        .take(MAX_DIAGNOSTICS)
        .map(|diagnostic| {
            let mut value = diagnostic
                .chars()
                .take(MAX_CHARS_PER_DIAGNOSTIC)
                .collect::<String>();
            if diagnostic.chars().count() > MAX_CHARS_PER_DIAGNOSTIC {
                value.push('…');
            }
            value
        })
        .collect::<Vec<_>>();
    if details.is_empty() {
        "no diagnostic supplied".to_owned()
    } else {
        details.join("; ")
    }
}

fn queue_message(
    console: &mut ConsoleDevice,
    memory: &mut impl GuestAddressSpace,
    message: &Message,
) -> Result<()> {
    let frame = encode_message(message)?;
    console.queue_input(1, &frame, memory)
}

#[derive(Debug)]
enum CpuEvent {
    #[cfg(feature = "venus")]
    RendererCompletion,
    /// The disk flush worker finished; the loop publishes it on this pass.
    StorageCompletion,
    Ready {
        index: usize,
        id: u64,
        redistributor: u64,
    },
    Exit {
        index: usize,
        kind: CpuExitKind,
    },
    Failed {
        index: usize,
        error: String,
    },
}

#[derive(Debug)]
enum CpuExitKind {
    #[cfg(feature = "venus")]
    PresenterWrite {
        address: u64,
    },
    Hvc {
        function: u64,
        arguments: [u64; 3],
    },
    Mmio {
        exception: VcpuExitException,
        write_value: Option<u64>,
        /// The vCPU already resumed; the coordinator must not send `Resume`.
        posted: bool,
    },
}

/// Virtio-mmio `QueueNotify` has no read value and no completion the driver
/// waits for in the same instruction, so it is posted like a PCI write (or a
/// KVM ioeventfd): the coordinator services it in channel order while the
/// writing vCPU continues. Waiting meant two thread handoffs per kick and a
/// vCPU stalled for the whole device service, including host file I/O for
/// virtio-fs and virtio-blk.
const VIRTIO_MMIO_QUEUE_NOTIFY: u64 = 0x050;

fn posted_notifies_enabled(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("0") => Ok(true),
        Some("1") => Ok(false),
        Some(value) => bail!("LIMEN_DEBUG_SYNC_VIRTIO_NOTIFY must be 0 or 1, got {value:?}"),
    }
}

fn precise_timers_enabled(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("0") => Ok(true),
        Some("1") => Ok(false),
        Some(value) => bail!("LIMEN_DEBUG_COARSE_VCPU_TIMERS must be 0 or 1, got {value:?}"),
    }
}

fn is_posted_mmio_write(address: u64, syndrome: u64, write_value: Option<u64>) -> bool {
    let starts = [
        VIRTIO_BLOCK_START,
        VIRTIO_CONSOLE_START,
        VIRTIO_GPU_START,
        VIRTIO_INPUT_STARTS[0],
        VIRTIO_INPUT_STARTS[1],
        VIRTIO_INPUT_STARTS[2],
        VIRTIO_INPUT_STARTS[3],
        VIRTIO_NET_START,
        VIRTIO_SOUND_START,
        VIRTIO_FS_START,
        VIRTIO_BALLOON_START,
    ];
    write_value.is_some()
        && syndrome & (1 << 24) != 0
        && (syndrome >> 22) & 0x3 == 2
        && starts
            .iter()
            .any(|start| address == start + VIRTIO_MMIO_QUEUE_NOTIFY)
}

const VIRTIO_MMIO_INTERRUPT_STATUS: u64 = 0x060;
const VIRTIO_MMIO_INTERRUPT_ACK: u64 = 0x064;

/// Each present virtio device's interrupt line, by MMIO base address.
type InterruptLines = Arc<[(u64, Arc<InterruptLine>)]>;

/// The first `hv_gic_set_spi` failure on any thread; the device loop reports it.
static GIC_LEVEL_FAILURE: AtomicI32 = AtomicI32::new(0);

fn local_interrupt_registers_enabled(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("0") => Ok(true),
        Some("1") => Ok(false),
        Some(value) => {
            bail!("LIMEN_DEBUG_SYNC_VIRTIO_INTERRUPT must be 0 or 1, got {value:?}")
        }
    }
}

/// Publish a virtio device's interrupt level to the GIC whenever it changes.
fn bind_interrupt_line(spi_offset: u32, line: &InterruptLine) {
    const GIC_SPI_BASE: u32 = 32;
    let intid = GIC_SPI_BASE + spi_offset;
    line.bind(Box::new(move |asserted| {
        // SAFETY: The native GIC is active for the VM and `intid` is the SPI
        // advertised for this device in Limen's generated FDT.
        let result = unsafe { hv_gic_set_spi(intid, asserted) };
        if result != 0 {
            let _ =
                GIC_LEVEL_FAILURE.compare_exchange(0, result, Ordering::AcqRel, Ordering::Acquire);
        }
    }));
}

/// A 32-bit `InterruptStatus` read (`false`) or `InterruptACK` write (`true`)
/// of a virtio-mmio device, and that device's line.
///
/// Linux touches both registers on every device interrupt. Routing them
/// through the device loop stalled the interrupted vCPU for two thread
/// handoffs each time: about 65% of vCPU 0's wall time in a DX12 game at
/// 2,600 GPU interrupts per second.
fn interrupt_register_access(
    lines: &[(u64, Arc<InterruptLine>)],
    address: u64,
    syndrome: u64,
) -> Option<(&InterruptLine, bool)> {
    let valid = syndrome & (1 << 24) != 0;
    let word = (syndrome >> 22) & 0x3 == 2;
    let sign_extended = syndrome & (1 << 21) != 0;
    if !valid || !word || sign_extended {
        return None;
    }
    let is_write = syndrome & (1 << 6) != 0;
    let offset = if is_write {
        VIRTIO_MMIO_INTERRUPT_ACK
    } else {
        VIRTIO_MMIO_INTERRUPT_STATUS
    };
    lines
        .iter()
        .find(|(start, _)| address == start + offset)
        .map(|(_, line)| (&**line, is_write))
}

/// Serve an interrupt register on the faulting vCPU's thread. Returns false
/// for every other access.
fn serve_interrupt_register(
    vcpu: &VirtualCpu,
    lines: &[(u64, Arc<InterruptLine>)],
    address: u64,
    syndrome: u64,
) -> Result<bool> {
    let Some((line, is_write)) = interrupt_register_access(lines, address, syndrome) else {
        return Ok(false);
    };
    let register = mmio_target_register(syndrome)?;
    if is_write {
        let value = truncate_mmio_write_value(read_gpr(vcpu, register)?, syndrome);
        line.acknowledge(u32::try_from(value).context("32-bit MMIO value does not fit u32")?);
    } else {
        write_gpr(vcpu, register, u64::from(line.status()))?;
    }
    Ok(true)
}

#[cfg(feature = "venus")]
fn presenter_write_fault(syndrome: u64, address: u64) -> bool {
    syndrome & (1 << 6) != 0
        // HVF can report hv_vm_protect write denial as a translation fault
        // (observed DFSC=5), not only an architectural permission fault.
        && matches!(syndrome & 0x3f, 0x04..=0x07 | 0x0c..=0x0f)
        && GpuDevice::is_blob_mapping_address(address)
}

#[derive(Debug)]
enum CpuCommand {
    Start {
        pc: u64,
        arguments: [u64; 4],
    },
    Resume {
        register: Option<(u32, u64)>,
        advance_pc: bool,
    },
    Park,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuPowerState {
    Off,
    On,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_vcpus(
    cpu_count: usize,
    kernel_start: u64,
    memory: &mut GuestMemory,
    block: &mut Option<BlockDevice>,
    console: &mut Option<ConsoleDevice>,
    gpu: &mut Option<GpuDevice>,
    inputs: &mut Option<[Option<InputDevice>; 4]>,
    network: &mut Option<NetDevice>,
    sound: &mut Option<SoundDevice>,
    balloon: &mut Option<BalloonDevice>,
    shares: &mut Option<FsDevice>,
    share_watcher: &mut Option<ShareListWatcher>,
    control: &mut Option<DirectControl>,
    serial: &mut SerialOutput,
    display: bool,
    wait_for_poweroff: bool,
    host_shutdown_policy: HostShutdownPolicy,
    inject_scripted_input: bool,
    presentation_stall_timeout: Option<Duration>,
    hardware_tso: GuestMemoryModel,
) -> Result<CpuRunReport> {
    let stopping = Arc::new(AtomicBool::new(false));
    let live_ids = Arc::new(Mutex::new(Vec::with_capacity(cpu_count)));
    let (event_sender, event_receiver) = mpsc::channel();
    // The callbacks' weak handles must not keep the CPU event channel alive
    // after every worker exits; the receiver still detects disconnection.
    let event_sender = Arc::new(event_sender);
    if let Some(block) = block.as_mut() {
        let sender = Arc::downgrade(&event_sender);
        block.flush_in_background(Box::new(move || {
            if let Some(sender) = sender.upgrade() {
                let _ = sender.send(CpuEvent::StorageCompletion);
            }
        }))?;
    }
    #[cfg(feature = "venus")]
    if let Some(gpu) = gpu.as_ref() {
        let sender = Arc::downgrade(&event_sender);
        gpu.set_renderer_wakeup(Some(Box::new(move || {
            if let Some(sender) = sender.upgrade() {
                let _ = sender.send(CpuEvent::RendererCompletion);
            }
        })));
    }

    let mut bound_lines = Vec::new();
    let mut add_line = |start: u64, spi_offset: u32, line: Arc<InterruptLine>| {
        bound_lines.push((start, spi_offset, line));
    };
    if let Some(device) = block.as_ref() {
        add_line(
            VIRTIO_BLOCK_START,
            VIRTIO_BLOCK_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    if let Some(device) = console.as_ref() {
        add_line(
            VIRTIO_CONSOLE_START,
            VIRTIO_CONSOLE_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    if let Some(device) = gpu.as_ref() {
        add_line(
            VIRTIO_GPU_START,
            VIRTIO_GPU_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    for (index, device) in inputs.iter().flatten().enumerate() {
        if let Some(device) = device {
            add_line(
                VIRTIO_INPUT_STARTS[index],
                VIRTIO_INPUT_SPI_OFFSETS[index],
                device.interrupt_line(),
            );
        }
    }
    if let Some(device) = network.as_ref() {
        add_line(
            VIRTIO_NET_START,
            VIRTIO_NET_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    if let Some(device) = balloon.as_ref() {
        add_line(
            VIRTIO_BALLOON_START,
            VIRTIO_BALLOON_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    if let Some(device) = sound.as_ref() {
        add_line(
            VIRTIO_SOUND_START,
            VIRTIO_SOUND_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    if let Some(device) = shares.as_ref() {
        add_line(
            VIRTIO_FS_START,
            VIRTIO_FS_SPI_OFFSET,
            device.interrupt_line(),
        );
    }
    let interrupt_lines: InterruptLines = bound_lines
        .iter()
        .map(|(start, _, line)| (*start, Arc::clone(line)))
        .collect();

    thread::scope(|scope| -> Result<CpuRunReport> {
        let mut command_senders = Vec::with_capacity(cpu_count);
        let mut workers = Vec::with_capacity(cpu_count);
        for index in 0..cpu_count {
            let (command_sender, command_receiver) = mpsc::channel();
            command_senders.push(command_sender);
            let event_sender = event_sender.clone();
            let stopping = Arc::clone(&stopping);
            let live_ids = Arc::clone(&live_ids);
            let interrupt_lines = Arc::clone(&interrupt_lines);
            let worker = thread::Builder::new().name(format!("vcpu-{index}"));
            let worker = worker
                .spawn_scoped(scope, move || {
                    let result = run_vcpu_worker(
                        index,
                        &event_sender,
                        &command_receiver,
                        &stopping,
                        &live_ids,
                        hardware_tso,
                        &interrupt_lines,
                    );
                    if let Err(error) = &result {
                        let _ = event_sender.send(CpuEvent::Failed {
                            index,
                            error: format!("{error:#}"),
                        });
                    }
                    result
                })
                .with_context(|| format!("start the thread of vCPU {index}"))?;
            workers.push(worker);
        }
        drop(event_sender);

        let coordinator_result = (|| -> Result<CpuRunReport> {
            let mut vcpu_ids = vec![None; cpu_count];
            let mut redistributors = vec![None; cpu_count];
            while vcpu_ids.iter().any(Option::is_none) {
                match event_receiver
                    .recv()
                    .context("vCPU workers exited during creation")?
                {
                    #[cfg(feature = "venus")]
                    CpuEvent::RendererCompletion => {}
                    CpuEvent::StorageCompletion => {}
                    CpuEvent::Ready {
                        index,
                        id,
                        redistributor,
                    } => {
                        if index >= cpu_count || vcpu_ids[index].replace(id).is_some() {
                            bail!("duplicate or invalid ready event from vCPU {index}");
                        }
                        redistributors[index] = Some(redistributor);
                    }
                    CpuEvent::Failed { index, error } => {
                        bail!("vCPU {index} failed during creation: {error}")
                    }
                    CpuEvent::Exit { index, .. } => {
                        bail!("vCPU {index} ran before all vCPUs were created")
                    }
                }
            }

            validate_redistributors(&redistributors)?;
            // From here each device publishes its own level when it changes,
            // from whichever thread raised or acknowledged it.
            for (_, spi_offset, line) in &bound_lines {
                bind_interrupt_line(*spi_offset, line);
            }
            command_senders[0]
                .send(CpuCommand::Start {
                    pc: kernel_start,
                    arguments: [DTB_START, 0, 0, 0],
                })
                .context("could not start boot vCPU")?;
            let mut states = vec![CpuPowerState::Off; cpu_count];
            #[cfg(feature = "venus")]
            let mut presenter_writers = vec![None; cpu_count];
            states[0] = CpuPowerState::On;
            let mut completion = None;
            let mut inputs_injected = false;
            let mut host_input = VecDeque::<HostInputEvent>::new();
            let mut was_storage_paused = false;
            // Every host-originated stop, including renderer/presentation
            // failure, flows through this coordinator. A dead renderer still
            // leaves the guest a bounded chance to flush and power off.
            let mut shutdown =
                ShutdownCoordinator::new(SHUTDOWN_ESCALATION_TIMEOUT, host_shutdown_policy);
            let mut guest_failure_reported = false;
            let mut gpu_pending_wake = GPU_PENDING_WORK_WAKE_MIN;
            let mut last_network_poll = Instant::now()
                .checked_sub(NETWORK_POLL_INTERVAL)
                .unwrap_or_else(Instant::now);

            while completion.is_none() {
                check("hv_gic_set_spi", GIC_LEVEL_FAILURE.load(Ordering::Acquire))?;
                if let Some(block) = block.as_mut() {
                    let profile = crate::profiling::span("loop.block", 0);
                    block.service_pending_work(memory)?;
                    drop(profile);
                    block.service_storage(
                        memory,
                        STORAGE_RESUME_REQUESTED.swap(false, Ordering::AcqRel),
                    )?;
                }
                let storage_paused = block.as_ref().is_some_and(BlockDevice::storage_paused);
                if storage_paused && !was_storage_paused {
                    // The guest is about to stall on storage while the player
                    // sees a pause prompt: nothing they held should stay down.
                    host_input.push_back(HostInputEvent::ReleaseAll);
                }
                was_storage_paused = storage_paused;
                shutdown.set_storage_paused(storage_paused, Instant::now());
                if let Some(reason) = serial.guest_failure.failure.as_ref() {
                    let error = format!("guest startup/runtime failed: {reason}");
                    if !guest_failure_reported {
                        shutdown.request_guest_failure(error.clone(), Instant::now());
                        let failure = limen_core::GuestSessionFailure {
                            message: error.clone(),
                        };
                        eprintln!(
                            "{}{}",
                            limen_core::GUEST_FAILURE_PREFIX,
                            serde_json::to_string(&failure)?
                        );
                        guest_failure_reported = true;
                    }
                    if serial.guest_failure.panicked {
                        bail!("guest kernel panicked; disk requires verification: {error}");
                    }
                }
                if GRACEFUL_STOP_REQUESTED.swap(false, Ordering::AcqRel)
                    && shutdown.request_host_shutdown(Instant::now())
                {
                    eprintln!("host requested controlled guest shutdown");
                }
                if let Some(gpu) = gpu.as_mut() {
                    let profile = crate::profiling::span("loop.gpu_pending", 0);
                    host_graphics_scope(|_| gpu.service_pending_work(memory))?;
                    drop(profile);
                    #[cfg(feature = "venus")]
                    for (index, address) in presenter_writers.iter_mut().enumerate() {
                        if address.is_some_and(|(address, _)| !gpu.presenter_write_blocked(address))
                        {
                            let (write_address, generation) = address.expect("checked writer");
                            if !memory.external_write_retryable(write_address)
                                || memory.external_mapping_generation(write_address)
                                    != Some(generation)
                            {
                                bail!(
                                    "presenter source mapping disappeared while a CPU write was parked"
                                );
                            }
                            command_senders[index]
                                .send(CpuCommand::Resume {
                                    register: None,
                                    advance_pc: false,
                                })
                                .context("could not retry presenter source write")?;
                            *address = None;
                        }
                    }
                }
                if let (Some(watcher), Some(device)) = (share_watcher.as_mut(), shares.as_mut()) {
                    watcher.poll(device);
                }
                if let Some(device) = shares.as_mut() {
                    let profile = crate::profiling::span("loop.shares", 0);
                    device.service_pending_work(memory)?;
                    drop(profile);
                }
                let wake_interval = if gpu.as_ref().is_some_and(GpuDevice::has_pending_work) {
                    let interval = gpu_pending_wake;
                    gpu_pending_wake = gpu_pending_wake
                        .saturating_mul(2)
                        .min(GPU_PENDING_WORK_WAKE_MAX);
                    interval
                } else {
                    gpu_pending_wake = GPU_PENDING_WORK_WAKE_MIN;
                    COORDINATOR_WAKE_INTERVAL
                };
                // The idle coordinator's 8 ms sleep must not turn the 2 ms
                // network poll interval into an 8 ms one. Graphics wakeups
                // remain independent and may still wake us sooner.
                let wake_interval = if network.is_some() {
                    wake_interval
                        .min(NETWORK_POLL_INTERVAL.saturating_sub(last_network_poll.elapsed()))
                } else {
                    wake_interval
                };
                // Yield between storage batches, but do not wait for another
                // guest kick before servicing descriptors already available.
                let wake_interval = if block.as_ref().is_some_and(BlockDevice::has_pending_work)
                    || shares.as_ref().is_some_and(FsDevice::has_pending_work)
                {
                    Duration::ZERO
                } else {
                    wake_interval
                };
                let profile = crate::profiling::span("loop.wait", 0);
                let event = match event_receiver.recv_timeout(wake_interval) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => {
                        bail!("all vCPU workers stopped")
                    }
                };
                drop(profile);
                let _iteration = crate::profiling::span("loop.work", 0);
                if let Some(gpu) = gpu.as_mut() {
                    if display && shutdown.should_pump_presentation() {
                        let profile = crate::profiling::span("loop.host_events", 0);
                        let host_event =
                            host_graphics_scope(|_| gpu.pump_host_events(&mut host_input));
                        drop(profile);
                        match host_event {
                            Ok(HostPresentationEvent::Continue) => {}
                            Ok(
                                HostPresentationEvent::Resize { .. }
                                | HostPresentationEvent::RefreshRate { .. },
                            ) => {
                                unreachable!("GpuDevice consumes host display events internally")
                            }
                            Ok(HostPresentationEvent::ClipboardMode { mode }) => {
                                let mode = match mode {
                                    0 => ClipboardSharing::Off,
                                    1 => ClipboardSharing::MacToLinux,
                                    2 => ClipboardSharing::LinuxToMac,
                                    3 => ClipboardSharing::Bidirectional,
                                    _ => bail!(
                                        "presentation broker sent an invalid clipboard direction"
                                    ),
                                };
                                control
                                    .as_mut()
                                    .context("clipboard change requires guest control")?
                                    .set_clipboard_mode(mode);
                            }
                            Ok(HostPresentationEvent::CloseRequested) => {
                                if control.is_none() || console.is_none() {
                                    bail!(
                                        "display window closed without an active guest shutdown control path"
                                    );
                                }
                                if shutdown.request_window_close(Instant::now()) {
                                    eprintln!(
                                        "display window closed; requesting controlled guest shutdown"
                                    );
                                }
                            }
                            Err(error) => {
                                report_graphics_failure(
                                    limen_core::FailureStage::Display,
                                    &format!(
                                        "host presentation event processing failed: {error:#}"
                                    ),
                                );
                                if !graphics_failure_can_drain_guest(
                                    control.is_some() && console.is_some(),
                                    wait_for_poweroff,
                                ) {
                                    return Err(error)
                                        .context("host presentation event processing failed");
                                }
                                let error =
                                    format!("host presentation event processing failed: {error:#}");
                                if shutdown.request_graphics_failure(error.clone(), Instant::now())
                                {
                                    gpu.fail_graphics_session()?;
                                    eprintln!(
                                        "graphics session failed; requesting controlled guest shutdown: {error}"
                                    );
                                }
                            }
                        }
                    }
                    let profile = crate::profiling::span("loop.gpu_health", 0);
                    let health = if shutdown.terminal_failure().is_none() {
                        gpu.check_graphics_health()
                    } else {
                        Ok(())
                    };
                    drop(profile);
                    if let Err(error) = health {
                        report_graphics_failure(
                            limen_core::FailureStage::Renderer,
                            &format!("{error:#}"),
                        );
                        if !graphics_failure_can_drain_guest(
                            control.is_some() && console.is_some(),
                            wait_for_poweroff,
                        ) {
                            return Err(error).context("accelerated graphics session failed");
                        }
                        let error = format!("{error:#}");
                        if shutdown.request_graphics_failure(error.clone(), Instant::now()) {
                            gpu.fail_graphics_session()?;
                            eprintln!(
                                "accelerated graphics session failed; allowing guest shutdown to complete: {error}"
                            );
                        }
                    }
                    if shutdown.terminal_failure().is_none()
                        && !block.as_ref().is_some_and(BlockDevice::storage_paused)
                        && let Some(timeout) = presentation_stall_timeout
                        && let Some(idle) = gpu.presentation_idle_for(Instant::now())
                        && idle >= timeout
                    {
                        let error = format!(
                            "guest presentation stalled for {} seconds after a successful frame",
                            idle.as_secs()
                        );
                        eprintln!(
                            "graphics session failed; requesting controlled guest shutdown: {error}"
                        );
                        if shutdown.request_graphics_failure(error.clone(), Instant::now()) {
                            report_graphics_failure(limen_core::FailureStage::Display, &error);
                            gpu.fail_graphics_session()?;
                        }
                    }
                }
                if let Some(error) = shutdown.escalation_error(Instant::now()) {
                    bail!("{error}");
                }
                if let Some(inputs) = inputs.as_mut() {
                    while let Some(host_event) = host_input.pop_front() {
                        for input in inputs.iter_mut().flatten() {
                            input.inject_host_event(host_event, memory)?;
                        }
                    }
                } else {
                    host_input.clear();
                }
                if let Some(network) = network.as_mut() {
                    let now = Instant::now();
                    if now.duration_since(last_network_poll) >= NETWORK_POLL_INTERVAL {
                        let profile = crate::profiling::span("loop.net_pump", 0);
                        network.pump_backend(memory)?;
                        drop(profile);
                        last_network_poll = now;
                    }
                }
                if let Some(console) = console.as_mut() {
                    console.poll_recovery(memory)?;
                }
                if completion.is_none()
                    && let (Some(control), Some(console)) = (control.as_mut(), console.as_mut())
                {
                    let probe_completed = control.poll(console, memory, serial.control_ready())?;
                    if control.display_mode_ownership_changed {
                        control.display_mode_ownership_changed = false;
                        if let Some(gpu) = gpu.as_mut() {
                            gpu.update_display_ownership(control.display_mode_owned)?;
                        }
                    }
                    if control.display_report_changed {
                        control.display_report_changed = false;
                        if let (Some(gpu), Some(report)) =
                            (gpu.as_mut(), control.display_report.as_ref())
                        {
                            gpu.update_guest_display(report);
                        }
                    }
                    if shutdown.guest_shutdown_pending()
                        && control.request_shutdown(console, memory)?
                    {
                        shutdown.guest_shutdown_accepted();
                        if shutdown.terminal_failure().is_some() {
                            eprintln!(
                                "graphics session failure shutdown request accepted by guest control channel"
                            );
                        } else {
                            eprintln!("controlled guest shutdown request accepted");
                        }
                    }
                    if probe_completed && control.completes_boot_after_probe() {
                        completion = Some("control protocol capability probe completed");
                    }
                }
                if let Some(event) = event {
                    match event {
                        #[cfg(feature = "venus")]
                        CpuEvent::RendererCompletion => {
                            let _profile = crate::profiling::span("loop.gpu_completion", 0);
                            if let Some(gpu) = gpu.as_mut() {
                                gpu.service_pending_work(memory)?;
                            }
                            gpu_pending_wake = GPU_PENDING_WORK_WAKE_MIN;
                        }
                        CpuEvent::StorageCompletion => {}
                        CpuEvent::Ready { index, .. } => {
                            bail!("duplicate ready event from vCPU {index}")
                        }
                        CpuEvent::Failed { index, error } => bail!("vCPU {index} failed: {error}"),
                        CpuEvent::Exit {
                            index,
                            kind:
                                CpuExitKind::Hvc {
                                    function,
                                    arguments,
                                },
                        } => {
                            if accepts_workload_poweroff(
                                function,
                                wait_for_poweroff,
                                serial.goal_reached,
                            ) {
                                completion = Some("workload completed and guest powered off");
                                shutdown.guest_powered_off();
                                continue;
                            }
                            completion = handle_psci(
                                index,
                                function,
                                arguments,
                                memory,
                                control.as_ref(),
                                &mut states,
                                &command_senders,
                            )?;
                            if completion.is_some() {
                                shutdown.guest_powered_off();
                            }
                        }
                        #[cfg(feature = "venus")]
                        CpuEvent::Exit {
                            index,
                            kind: CpuExitKind::PresenterWrite { address },
                        } => {
                            if gpu
                                .as_ref()
                                .is_some_and(|gpu| gpu.presenter_write_blocked(address))
                            {
                                let generation = memory
                                    .external_mapping_generation(address)
                                    .context("presenter writer has no external mapping")?;
                                presenter_writers[index] = Some((address, generation));
                            } else {
                                if !memory.external_write_retryable(address) {
                                    bail!(
                                        "untracked write fault in host-visible GPU aperture at {address:#x}"
                                    );
                                }
                                command_senders[index]
                                    .send(CpuCommand::Resume {
                                        register: None,
                                        advance_pc: false,
                                    })
                                    .context("could not retry completed presenter write")?;
                            }
                        }
                        CpuEvent::Exit {
                            index,
                            kind:
                                CpuExitKind::Mmio {
                                    exception,
                                    write_value,
                                    posted,
                                },
                        } => {
                            let _profile = crate::profiling::span("loop.mmio", 0);
                            let result = host_graphics_scope(|_| {
                                handle_mmio_access(
                                    &exception,
                                    write_value,
                                    memory,
                                    block,
                                    console,
                                    gpu,
                                    inputs,
                                    network,
                                    sound,
                                    balloon,
                                    shares,
                                    serial,
                                )
                            })?;
                            if !posted {
                                let register = mmio_target_register(exception.syndrome)?;
                                command_senders[index]
                                    .send(CpuCommand::Resume {
                                        register: result.read_value.map(|value| (register, value)),
                                        advance_pc: true,
                                    })
                                    .with_context(|| format!("could not resume vCPU {index}"))?;
                            }
                            if result.marker_seen && control.is_none() && !wait_for_poweroff {
                                completion = Some("serial boot marker observed");
                            }
                        }
                    }
                }

                if inject_scripted_input
                    && !inputs_injected
                    && serial.input_ready()
                    && let Some(inputs) = inputs.as_mut()
                {
                    for input in inputs.iter_mut().flatten() {
                        input.inject_scripted_events(memory)?;
                    }
                    inputs_injected = true;
                }
                if let Some(sound) = sound.as_mut() {
                    sound.service_pending_work(memory)?;
                }
            }

            let ids = vcpu_ids
                .into_iter()
                .map(|id| id.expect("all vCPU IDs were collected"))
                .collect::<Vec<_>>();
            Ok(CpuRunReport {
                vcpu_id: ids[0],
                completion: completion.expect("loop exits only with a completion reason"),
                guest_powered_off: shutdown.has_powered_off(),
                failure: shutdown.terminal_failure().map(str::to_owned),
            })
        })();

        #[cfg(feature = "venus")]
        if let Some(gpu) = gpu.as_ref() {
            gpu.set_renderer_wakeup(None);
        }
        stopping.store(true, Ordering::Release);
        let live_ids = live_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let cleanup_result = cancel_vcpus(&live_ids);
        for sender in &command_senders {
            let _ = sender.send(CpuCommand::Stop);
        }
        let mut join_result = Ok(());
        for worker in workers {
            let result = worker
                .join()
                .map_err(|_| anyhow::anyhow!("vCPU worker panicked"))
                .and_then(|result| result);
            if join_result.is_ok() {
                join_result = result;
            }
        }

        let report = coordinator_result?;
        cleanup_result?;
        join_result?;
        Ok(report)
    })
}

#[allow(clippy::too_many_lines)]
fn run_vcpu_worker(
    index: usize,
    event_sender: &Sender<CpuEvent>,
    command_receiver: &Receiver<CpuCommand>,
    stopping: &AtomicBool,
    live_ids: &Mutex<Vec<u64>>,
    hardware_tso: GuestMemoryModel,
    interrupt_lines: &[(u64, Arc<InterruptLine>)],
) -> Result<()> {
    let mut vcpu = VirtualCpu::create()?;
    live_ids
        .lock()
        .map_err(|_| anyhow::anyhow!("live vCPU ID lock is poisoned"))?
        .push(vcpu.id);
    let mpidr: u64 = index.try_into().context("vCPU index does not fit MPIDR")?;
    vcpu.set_sys_reg(HV_SYS_REG_MPIDR_EL1, mpidr)?;
    configure_memory_model(&vcpu, index, hardware_tso)?;
    let reset_sctlr = vcpu.get_sys_reg(HV_SYS_REG_SCTLR_EL1)?;
    vcpu.set_reg(HV_REG_CPSR, PSTATE_EL1H_DAIF_MASKED)?;
    // A halted vCPU waits for its next guest timer on this thread.
    let precise_timers = precise_timers_enabled(
        std::env::var("LIMEN_DEBUG_COARSE_VCPU_TIMERS")
            .ok()
            .as_deref(),
    )?;
    let coarse =
        (index == 0 && crate::profiling::enabled()).then(crate::host_timing::sleep_overshoot);
    if precise_timers && let Err(code) = crate::host_timing::request_precise_thread_timers() {
        eprintln!("vCPU {index}: could not request precise timers: Mach error {code}");
    }
    if let Some(coarse) = coarse {
        let precise = crate::host_timing::sleep_overshoot();
        eprintln!(
            "LIMEN_HOST_TIMERS precise={precise_timers} overshoot_us_100us_1ms_4ms before={:?} after={:?}",
            coarse.map(|d| d.as_micros()),
            precise.map(|d| d.as_micros()),
        );
    }
    let post_notifies = posted_notifies_enabled(
        std::env::var("LIMEN_DEBUG_SYNC_VIRTIO_NOTIFY")
            .ok()
            .as_deref(),
    )?;
    let serve_interrupt_registers = local_interrupt_registers_enabled(
        std::env::var("LIMEN_DEBUG_SYNC_VIRTIO_INTERRUPT")
            .ok()
            .as_deref(),
    )?;
    let mut redistributor = 0_u64;
    // SAFETY: The GIC exists, the vCPU is live on its owning thread, and its
    // MPIDR affinity was set immediately above.
    check("hv_gic_get_redistributor_base", unsafe {
        hv_gic_get_redistributor_base(vcpu.id, &raw mut redistributor)
    })?;
    event_sender
        .send(CpuEvent::Ready {
            index,
            id: vcpu.id,
            redistributor,
        })
        .context("vCPU coordinator stopped during creation")?;

    'worker: loop {
        let command = command_receiver
            .recv()
            .context("vCPU coordinator closed command channel")?;
        let CpuCommand::Start { pc, arguments } = command else {
            match command {
                CpuCommand::Stop => break,
                CpuCommand::Park => continue,
                CpuCommand::Resume { .. } => {
                    bail!("vCPU {index} received resume while powered off")
                }
                CpuCommand::Start { .. } => unreachable!(),
            }
        };
        configure_memory_model(&vcpu, index, hardware_tso)?;
        prepare_vcpu_start(&vcpu, index, pc, arguments, reset_sctlr)?;

        loop {
            // Cancellation can race a timer/sysreg exit. Don't re-enter the
            // guest indefinitely waiting specifically for a CANCELED exit.
            if stopping.load(Ordering::Acquire) {
                break 'worker;
            }
            vcpu.run()?;
            if stopping.load(Ordering::Acquire) {
                break 'worker;
            }
            let exit = vcpu.exit()?;
            match exit.reason {
                HV_EXIT_REASON_EXCEPTION => {
                    let syndrome = exit.exception.syndrome;
                    let exception_class = (syndrome >> 26) & 0x3f;
                    let kind = match exception_class {
                        ESR_EC_HVC_AARCH64 => CpuExitKind::Hvc {
                            function: vcpu.get_reg(0)?,
                            arguments: [vcpu.get_reg(1)?, vcpu.get_reg(2)?, vcpu.get_reg(3)?],
                        },
                        0x18 => {
                            handle_sysreg(&vcpu, syndrome)?;
                            continue;
                        }
                        #[cfg(feature = "venus")]
                        0x24 | 0x25
                            if presenter_write_fault(syndrome, exit.exception.physical_address) =>
                        {
                            // Permission faults may have ISV=0 (SIMD/atomic
                            // stores). Retry the complete instruction; don't
                            // decode it as a register-sized MMIO access.
                            CpuExitKind::PresenterWrite {
                                address: exit.exception.physical_address,
                            }
                        }
                        0x24 | 0x25
                            if serve_interrupt_registers
                                && serve_interrupt_register(
                                    &vcpu,
                                    interrupt_lines,
                                    exit.exception.physical_address,
                                    syndrome,
                                )? =>
                        {
                            advance_pc(&vcpu)?;
                            continue;
                        }
                        0x24 | 0x25 => {
                            let write_value = mmio_write_value(&vcpu, syndrome)?;
                            CpuExitKind::Mmio {
                                exception: exit.exception,
                                write_value,
                                posted: post_notifies
                                    && is_posted_mmio_write(
                                        exit.exception.physical_address,
                                        syndrome,
                                        write_value,
                                    ),
                            }
                        }
                        _ => {
                            let pc = vcpu.get_reg(HV_REG_PC)?;
                            bail!(
                                "unhandled vCPU {index} exception: ec={exception_class:#x}, esr={syndrome:#x}, pc={pc:#x}, ipa={:#x}",
                                exit.exception.physical_address
                            );
                        }
                    };
                    let posted = matches!(kind, CpuExitKind::Mmio { posted: true, .. });
                    event_sender
                        .send(CpuEvent::Exit { index, kind })
                        .context("vCPU coordinator stopped while handling an exit")?;
                    if posted {
                        advance_pc(&vcpu)?;
                        continue;
                    }
                    match command_receiver
                        .recv()
                        .context("vCPU coordinator closed command channel")?
                    {
                        CpuCommand::Resume {
                            register,
                            advance_pc: should_advance_pc,
                        } => {
                            if let Some((register, value)) = register {
                                write_gpr(&vcpu, register, value)?;
                            }
                            if should_advance_pc {
                                advance_pc(&vcpu)?;
                            }
                        }
                        CpuCommand::Park => continue 'worker,
                        CpuCommand::Stop => break 'worker,
                        CpuCommand::Start { .. } => {
                            bail!("vCPU {index} received start while already running")
                        }
                    }
                }
                HV_EXIT_REASON_VTIMER_ACTIVATED => {}
                HV_EXIT_REASON_CANCELED if stopping.load(Ordering::Acquire) => break 'worker,
                HV_EXIT_REASON_CANCELED => {
                    bail!("vCPU {index} execution was canceled unexpectedly")
                }
                reason => bail!("unexpected vCPU {index} exit reason {reason}"),
            }
        }
    }

    vcpu.destroy()
}

/// Only an explicit diagnostic opt-out may weaken the default memory model.
/// Reject misspellings instead of producing mislabeled ordering measurements.
fn debug_hardware_tso(disable: Option<&str>) -> Result<GuestMemoryModel> {
    match disable {
        None | Some("0") => Ok(GuestMemoryModel::Tso),
        Some("1") => Ok(GuestMemoryModel::Weak),
        Some(value) => bail!("LIMEN_DEBUG_DISABLE_TSO must be 0 or 1, got {value:?}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuestMemoryModel {
    Tso,
    Weak,
}

fn experimental_tso_abi(enable: Option<&str>, mode: GuestMemoryModel) -> Result<bool> {
    match enable {
        None | Some("0") => Ok(false),
        Some("1") if mode == GuestMemoryModel::Tso => Ok(true),
        Some("1") => bail!("cannot advertise the TSO ABI with EnTSO disabled"),
        Some(value) => bail!("LIMEN_EXPERIMENTAL_TSO_ABI must be 0 or 1, got {value:?}"),
    }
}

fn configure_memory_model(vcpu: &VirtualCpu, index: usize, mode: GuestMemoryModel) -> Result<()> {
    let actlr = if mode == GuestMemoryModel::Tso {
        1 << 1
    } else {
        0
    };
    vcpu.set_sys_reg(HV_SYS_REG_ACTLR_EL1, actlr)?;
    let mut actual_actlr = 0;
    // SAFETY: The vCPU is live and owned by this thread; the output is valid.
    check("hv_vcpu_get_sys_reg(ACTLR_EL1)", unsafe {
        hv_vcpu_get_sys_reg(vcpu.id, HV_SYS_REG_ACTLR_EL1, &raw mut actual_actlr)
    })?;
    if actual_actlr != actlr {
        bail!("vCPU {index} ACTLR_EL1 readback {actual_actlr:#x} differs from {actlr:#x}");
    }
    eprintln!("vCPU {index}: ACTLR_EL1={actual_actlr:#x} before first guest entry");
    Ok(())
}

fn prepare_vcpu_start(
    vcpu: &VirtualCpu,
    index: usize,
    pc: u64,
    arguments: [u64; 4],
    reset_sctlr: u64,
) -> Result<()> {
    eprintln!(
        "vCPU {index}: start pc={pc:#x}, SCTLR_EL1={:#x} -> {reset_sctlr:#x}",
        vcpu.get_sys_reg(HV_SYS_REG_SCTLR_EL1)?
    );
    // PSCI CPU_ON re-enters a physical Linux secondary entry point. CPU_OFF
    // parked this same HVF vCPU with the kernel's MMU still enabled. Restore
    // the creation-time SCTLR before entry; keep the independent EnTSO mode.
    vcpu.set_sys_reg(HV_SYS_REG_SCTLR_EL1, reset_sctlr)?;
    vcpu.set_reg(HV_REG_CPSR, PSTATE_EL1H_DAIF_MASKED)?;
    vcpu.set_reg(HV_REG_PC, pc)?;
    for (register, value) in arguments.into_iter().enumerate() {
        vcpu.set_reg(
            register
                .try_into()
                .expect("four argument registers fit u32"),
            value,
        )?;
    }
    Ok(())
}

fn advance_pc(vcpu: &VirtualCpu) -> Result<()> {
    let pc = vcpu.get_reg(HV_REG_PC)?;
    vcpu.set_reg(HV_REG_PC, pc + 4)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrappedSystemRegister {
    op0: u64,
    op1: u64,
    crn: u64,
    crm: u64,
    op2: u64,
}

fn decode_sysreg(syndrome: u64) -> (TrappedSystemRegister, u32, bool) {
    let iss = syndrome & 0x01ff_ffff;
    (
        TrappedSystemRegister {
            op0: (iss >> 20) & 0x3,
            op1: (iss >> 14) & 0x7,
            crn: (iss >> 10) & 0xf,
            crm: (iss >> 1) & 0xf,
            op2: (iss >> 17) & 0x7,
        },
        ((iss >> 5) & 0x1f) as u32,
        (iss & 1) != 0,
    )
}

fn handle_sysreg(vcpu: &VirtualCpu, syndrome: u64) -> Result<()> {
    const ID_AA64ISAR2_EL1: TrappedSystemRegister = TrappedSystemRegister {
        op0: 3,
        op1: 0,
        crn: 0,
        crm: 6,
        op2: 2,
    };
    const MDSCR_EL1: TrappedSystemRegister = TrappedSystemRegister {
        op0: 2,
        op1: 0,
        crn: 0,
        crm: 2,
        op2: 2,
    };
    const OSDLR_EL1: TrappedSystemRegister = TrappedSystemRegister {
        op0: 2,
        op1: 0,
        crn: 1,
        crm: 3,
        op2: 4,
    };
    const OSLAR_EL1: TrappedSystemRegister = TrappedSystemRegister {
        op0: 2,
        op1: 0,
        crn: 1,
        crm: 0,
        op2: 4,
    };

    let (register, target, is_read) = decode_sysreg(syndrome);
    let known_debug_register = matches!(register, MDSCR_EL1 | OSDLR_EL1 | OSLAR_EL1);
    if is_read && (known_debug_register || register == ID_AA64ISAR2_EL1) {
        write_gpr(vcpu, target, 0)?;
    } else if !is_read && known_debug_register {
        // Limen does not expose guest debug facilities in this first boot
        // slice. Linux may still lock or initialize their architectural
        // registers, so accept those writes without changing host state.
    } else {
        let pc = vcpu.get_reg(HV_REG_PC)?;
        bail!(
            "unhandled system-register trap: {register:?}, target=x{target}, {}, esr={syndrome:#x}, pc={pc:#x}",
            if is_read { "read" } else { "write" }
        );
    }

    let pc = vcpu.get_reg(HV_REG_PC)?;
    vcpu.set_reg(HV_REG_PC, pc + 4)
}

fn accepts_workload_poweroff(function: u64, wait_for_poweroff: bool, goal_reached: bool) -> bool {
    const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
    function == PSCI_SYSTEM_OFF && wait_for_poweroff && goal_reached
}

fn accepts_control_poweroff(function: u64, shutdown_accepted: bool) -> bool {
    function == 0x8400_0008 && shutdown_accepted
}

fn graphics_failure_can_drain_guest(control_available: bool, wait_for_poweroff: bool) -> bool {
    // An autonomous workload owns its shutdown too. A renderer error must not
    // destroy the VM while PID 1 is stopping clients and remounting the root.
    // The coordinator retains the renderer failure and enforces the existing
    // shutdown deadline; a successful guest exit cannot hide that failure.
    control_available || wait_for_poweroff
}

#[allow(clippy::too_many_arguments)]
fn handle_psci(
    cpu_index: usize,
    function: u64,
    arguments: [u64; 3],
    memory: &GuestMemory,
    control: Option<&DirectControl>,
    states: &mut [CpuPowerState],
    command_senders: &[Sender<CpuCommand>],
) -> Result<Option<&'static str>> {
    const PSCI_VERSION: u64 = 0x8400_0000;
    const PSCI_CPU_OFF: u64 = 0x8400_0002;
    const PSCI_CPU_ON_64: u64 = 0xc400_0003;
    const PSCI_AFFINITY_INFO_64: u64 = 0xc400_0004;
    const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
    const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;
    const PSCI_FEATURES: u64 = 0x8400_000a;
    const PSCI_VERSION_0_2: u64 = 0x0000_0002;
    const PSCI_NOT_SUPPORTED: u64 = u64::MAX;
    const PSCI_INVALID_PARAMETERS: u64 = u64::MAX - 1;
    const PSCI_ALREADY_ON: u64 = u64::MAX - 3;
    const PSCI_AFFINITY_ON: u64 = 0;
    const PSCI_AFFINITY_OFF: u64 = 1;

    if matches!(function, PSCI_SYSTEM_OFF | PSCI_SYSTEM_RESET) {
        if accepts_control_poweroff(
            function,
            control.is_some_and(DirectControl::shutdown_accepted),
        ) {
            return Ok(Some("control protocol completed and guest powered off"));
        }
        bail!("guest requested system shutdown before completing the boot goal");
    }

    if function == PSCI_CPU_OFF {
        states[cpu_index] = CpuPowerState::Off;
        command_senders[cpu_index]
            .send(CpuCommand::Park)
            .with_context(|| format!("could not park vCPU {cpu_index}"))?;
        return Ok(None);
    }

    let result = match function {
        PSCI_VERSION => PSCI_VERSION_0_2,
        PSCI_CPU_ON_64 => {
            let Some(target) = affinity_index(arguments[0], states.len()) else {
                send_psci_result(cpu_index, PSCI_INVALID_PARAMETERS, command_senders)?;
                return Ok(None);
            };
            if states[target] == CpuPowerState::On {
                PSCI_ALREADY_ON
            } else if memory
                .checked_offset(arguments[1], 4, "secondary CPU entry")
                .is_err()
            {
                PSCI_INVALID_PARAMETERS
            } else {
                command_senders[target]
                    .send(CpuCommand::Start {
                        pc: arguments[1],
                        arguments: [arguments[2], 0, 0, 0],
                    })
                    .with_context(|| format!("could not start vCPU {target}"))?;
                states[target] = CpuPowerState::On;
                0
            }
        }
        PSCI_AFFINITY_INFO_64 if arguments[1] == 0 => {
            let Some(target) = affinity_index(arguments[0], states.len()) else {
                send_psci_result(cpu_index, PSCI_INVALID_PARAMETERS, command_senders)?;
                return Ok(None);
            };
            match states[target] {
                CpuPowerState::On => PSCI_AFFINITY_ON,
                CpuPowerState::Off => PSCI_AFFINITY_OFF,
            }
        }
        PSCI_FEATURES => match arguments[0] {
            PSCI_VERSION
            | PSCI_CPU_OFF
            | PSCI_CPU_ON_64
            | PSCI_AFFINITY_INFO_64
            | PSCI_SYSTEM_OFF
            | PSCI_SYSTEM_RESET
            | PSCI_FEATURES => 0,
            _ => PSCI_NOT_SUPPORTED,
        },
        _ => PSCI_NOT_SUPPORTED,
    };
    send_psci_result(cpu_index, result, command_senders)?;
    Ok(None)
}

fn send_psci_result(
    cpu_index: usize,
    result: u64,
    command_senders: &[Sender<CpuCommand>],
) -> Result<()> {
    command_senders[cpu_index]
        .send(CpuCommand::Resume {
            register: Some((0, result)),
            advance_pc: false,
        })
        .with_context(|| format!("could not resume vCPU {cpu_index} after PSCI"))
}

fn affinity_index(mpidr: u64, cpu_count: usize) -> Option<usize> {
    if mpidr & !0xff != 0 {
        return None;
    }
    usize::try_from(mpidr)
        .ok()
        .filter(|index| *index < cpu_count)
}

struct MmioResult {
    read_value: Option<u64>,
    marker_seen: bool,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn handle_mmio_access(
    exception: &VcpuExitException,
    write_value: Option<u64>,
    memory: &mut GuestMemory,
    block: &mut Option<BlockDevice>,
    console: &mut Option<ConsoleDevice>,
    gpu: &mut Option<GpuDevice>,
    inputs: &mut Option<[Option<InputDevice>; 4]>,
    network: &mut Option<NetDevice>,
    sound: &mut Option<SoundDevice>,
    balloon: &mut Option<BalloonDevice>,
    shares: &mut Option<FsDevice>,
    serial: &mut SerialOutput,
) -> Result<MmioResult> {
    let syndrome = exception.syndrome;
    if (syndrome & (1 << 24)) == 0 {
        bail!("MMIO data abort has no valid instruction syndrome: {syndrome:#x}");
    }
    let address = exception.physical_address;
    let is_uart = (UART_START..UART_START + UART_SIZE).contains(&address);
    let is_block = (VIRTIO_BLOCK_START..VIRTIO_BLOCK_START + VIRTIO_BLOCK_SIZE).contains(&address)
        && block.is_some();
    let is_console = (VIRTIO_CONSOLE_START..VIRTIO_CONSOLE_START + VIRTIO_CONSOLE_SIZE)
        .contains(&address)
        && console.is_some();
    let is_gpu =
        (VIRTIO_GPU_START..VIRTIO_GPU_START + VIRTIO_GPU_SIZE).contains(&address) && gpu.is_some();
    let input_index = VIRTIO_INPUT_STARTS
        .iter()
        .enumerate()
        .find_map(|(index, start)| {
            ((*start..*start + VIRTIO_INPUT_SIZE).contains(&address)
                && inputs
                    .as_ref()
                    .is_some_and(|devices| devices[index].is_some()))
            .then_some(index)
        });
    let is_network = (VIRTIO_NET_START..VIRTIO_NET_START + VIRTIO_NET_SIZE).contains(&address)
        && network.is_some();
    let is_sound = (VIRTIO_SOUND_START..VIRTIO_SOUND_START + VIRTIO_SOUND_SIZE).contains(&address)
        && sound.is_some();
    let is_share =
        (VIRTIO_FS_START..VIRTIO_FS_START + VIRTIO_FS_SIZE).contains(&address) && shares.is_some();
    let is_balloon = (VIRTIO_BALLOON_START..VIRTIO_BALLOON_START + VIRTIO_BALLOON_SIZE)
        .contains(&address)
        && balloon.is_some();
    if !is_uart
        && !is_block
        && !is_console
        && !is_gpu
        && input_index.is_none()
        && !is_network
        && !is_sound
        && !is_share
        && !is_balloon
    {
        bail!("unhandled MMIO at {address:#x}, esr={syndrome:#x}");
    }

    let is_write = ((syndrome >> 6) & 1) != 0;
    let size = 1_usize << ((syndrome >> 22) & 0x3);
    if !matches!(size, 1 | 2 | 4 | 8) {
        bail!("invalid MMIO access size {size}");
    }
    if is_write != write_value.is_some() {
        bail!("MMIO access direction does not match captured register value");
    }
    let mut marker_seen = false;
    let mut read_value = None;
    if is_uart {
        let offset = address - UART_START;
        if is_write {
            let value = write_value.expect("validated MMIO write value");
            if offset == 0 {
                marker_seen = serial.write(value.to_le_bytes()[0])?;
            }
        } else {
            read_value = Some(match offset {
                0x18 => (1 << 7) | (1 << 4),
                _ => 0,
            });
        }
    } else if is_block {
        let block = block
            .as_mut()
            .expect("block address requires a block device");
        let offset = address - VIRTIO_BLOCK_START;
        if is_write {
            block.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(block.read(offset, size)?);
        }
    } else if is_console {
        let console = console
            .as_mut()
            .expect("console address requires a console device");
        let offset = address - VIRTIO_CONSOLE_START;
        if is_write {
            console.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(console.read(offset, size)?);
        }
    } else if is_gpu {
        let gpu = gpu.as_mut().expect("GPU address requires a GPU device");
        let offset = address - VIRTIO_GPU_START;
        if is_write {
            gpu.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(gpu.read(offset, size)?);
        }
    } else if let Some(index) = input_index {
        let input = inputs.as_mut().expect("input address requires devices")[index]
            .as_mut()
            .expect("input address requires an enabled device");
        let offset = address - VIRTIO_INPUT_STARTS[index];
        if is_write {
            input.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(input.read(offset, size)?);
        }
    } else if is_network {
        let network = network
            .as_mut()
            .expect("network address requires a network device");
        let offset = address - VIRTIO_NET_START;
        if is_write {
            network.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(network.read(offset, size)?);
        }
    } else if is_share {
        let share = shares
            .as_mut()
            .expect("share address requires the shared-folders device");
        let offset = address - VIRTIO_FS_START;
        if is_write {
            share.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(share.read(offset, size)?);
        }
    } else if is_balloon {
        let balloon = balloon
            .as_mut()
            .expect("balloon address requires a balloon device");
        let offset = address - VIRTIO_BALLOON_START;
        if is_write {
            balloon.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(balloon.read(offset, size)?);
        }
    } else {
        let sound = sound
            .as_mut()
            .expect("sound address requires a sound device");
        let offset = address - VIRTIO_SOUND_START;
        if is_write {
            sound.write(
                offset,
                size,
                write_value.expect("validated MMIO write value"),
                memory,
            )?;
        } else {
            read_value = Some(sound.read(offset, size)?);
        }
    }
    Ok(MmioResult {
        read_value,
        marker_seen,
    })
}

fn mmio_target_register(syndrome: u64) -> Result<u32> {
    if syndrome & (1 << 24) == 0 {
        bail!("MMIO data abort has no valid instruction syndrome: {syndrome:#x}");
    }
    Ok(((syndrome >> 16) & 0x1f) as u32)
}

fn mmio_write_value(vcpu: &VirtualCpu, syndrome: u64) -> Result<Option<u64>> {
    let register = mmio_target_register(syndrome)?;
    (((syndrome >> 6) & 1) != 0)
        .then(|| read_gpr(vcpu, register).map(|value| truncate_mmio_write_value(value, syndrome)))
        .transpose()
}

fn truncate_mmio_write_value(value: u64, syndrome: u64) -> u64 {
    let bytes = 1_u32 << ((syndrome >> 22) & 0x3);
    if bytes == 8 {
        value
    } else {
        value & ((1_u64 << (bytes * 8)) - 1)
    }
}

fn validate_redistributors(redistributors: &[Option<u64>]) -> Result<()> {
    let stride = query_size(
        "hv_gic_get_redistributor_size",
        hv_gic_get_redistributor_size,
    )? as u64;
    let mut addresses = redistributors
        .iter()
        .copied()
        .collect::<Option<Vec<_>>>()
        .context("a vCPU omitted its GIC redistributor address")?;
    addresses.sort_unstable();
    for (index, address) in addresses.into_iter().enumerate() {
        let expected = GICR_START + u64::try_from(index).expect("vCPU index fits u64") * stride;
        if address != expected {
            bail!(
                "vCPU redistributor layout is not contiguous: slot {index} is {address:#x}, expected {expected:#x}"
            );
        }
    }
    Ok(())
}

fn cancel_vcpus(ids: &[u64]) -> Result<()> {
    let mut first_error = None;
    for id in ids {
        let mut id = *id;
        // SAFETY: The ID was returned by `hv_vcpu_create`. A one-element
        // writable array remains valid for this synchronous cancellation.
        let result = unsafe { hv_vcpus_exit(&raw mut id, 1) };
        if result != HV_SUCCESS && first_error.is_none() {
            first_error = Some(result);
        }
    }
    if let Some(result) = first_error {
        check("hv_vcpus_exit", result)?;
    }
    Ok(())
}

fn read_gpr(vcpu: &VirtualCpu, register: u32) -> Result<u64> {
    if register == 31 {
        Ok(0)
    } else {
        vcpu.get_reg(register)
    }
}

fn write_gpr(vcpu: &VirtualCpu, register: u32, value: u64) -> Result<()> {
    if register == 31 {
        Ok(())
    } else {
        vcpu.set_reg(register, value)
    }
}

type HvVmConfigCreate = unsafe extern "C" fn() -> *mut c_void;
type HvVmConfigSetIpaGranule = unsafe extern "C" fn(*mut c_void, u32) -> i32;
type HvVmConfigGetIpaGranule = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;

/// Hypervisor.framework added explicit IPA-granule configuration in macOS 26.
/// Resolve those symbols at runtime so older supported hosts receive a useful
/// error instead of failing while the dynamic loader starts Limen.
struct VmConfigApi {
    create: HvVmConfigCreate,
    set_ipa_granule: HvVmConfigSetIpaGranule,
    get_ipa_granule: HvVmConfigGetIpaGranule,
}

impl VmConfigApi {
    fn load() -> Result<Self> {
        // Darwin defines RTLD_DEFAULT as the reserved handle `((void *)-2)`.
        // Hypervisor.framework is already strongly linked for the direct HVF
        // backend, so this only asks whether this host exports the macOS 26
        // configuration entry points.
        let handle = (-2_isize) as *mut c_void;
        let create = load_hvf_symbol(handle, b"hv_vm_config_create\0")?;
        let set_ipa_granule = load_hvf_symbol(handle, b"hv_vm_config_set_ipa_granule\0")?;
        let get_ipa_granule = load_hvf_symbol(handle, b"hv_vm_config_get_ipa_granule\0")?;
        // SAFETY: Each symbol name above has the exact signature declared in
        // Apple's hv_vm_config.h. `dlsym` returned a non-null function address.
        Ok(Self {
            create: unsafe { std::mem::transmute::<*mut c_void, HvVmConfigCreate>(create) },
            set_ipa_granule: unsafe {
                std::mem::transmute::<*mut c_void, HvVmConfigSetIpaGranule>(set_ipa_granule)
            },
            get_ipa_granule: unsafe {
                std::mem::transmute::<*mut c_void, HvVmConfigGetIpaGranule>(get_ipa_granule)
            },
        })
    }
}

fn load_hvf_symbol(handle: *mut c_void, symbol: &'static [u8]) -> Result<*mut c_void> {
    debug_assert_eq!(symbol.last(), Some(&0));
    // SAFETY: `handle` is Darwin's documented RTLD_DEFAULT pseudo-handle and
    // `symbol` is a static, NUL-terminated C string.
    let address = unsafe { dlsym(handle, symbol.as_ptr().cast()) };
    if address.is_null() {
        let symbol = std::str::from_utf8(&symbol[..symbol.len() - 1])?;
        bail!(
            "{symbol} is unavailable; explicit 4 KiB IPA configuration requires macOS 26.0 or later"
        );
    }
    Ok(address)
}

struct VmConfig {
    object: *mut c_void,
    ipa_granule_bytes: usize,
}

impl VmConfig {
    fn create_4k_ipa() -> Result<Self> {
        let api = VmConfigApi::load()?;
        // SAFETY: The resolved Hypervisor.framework constructor takes no
        // inputs and returns one retained configuration object on success.
        let object = unsafe { (api.create)() };
        if object.is_null() {
            bail!("hv_vm_config_create returned null")
        }
        let mut config = Self {
            object,
            ipa_granule_bytes: 0,
        };

        // SAFETY: `object` is a live VM configuration and 4 KiB is one of
        // the two values in Apple's `hv_ipa_granule_t` enum.
        check("hv_vm_config_set_ipa_granule(4 KiB)", unsafe {
            (api.set_ipa_granule)(config.object, HV_IPA_GRANULE_4KB)
        })?;
        let mut granule = u32::MAX;
        // SAFETY: `object` remains live and `granule` is writable output
        // storage for this synchronous framework call.
        check("hv_vm_config_get_ipa_granule", unsafe {
            (api.get_ipa_granule)(config.object, &raw mut granule)
        })?;
        validate_ipa_granule(granule)?;

        config.ipa_granule_bytes = HVF_IPA_GRANULE_BYTES;
        Ok(config)
    }
}

impl Drop for VmConfig {
    fn drop(&mut self) {
        // SAFETY: `object` is the single retained reference returned by
        // `hv_vm_config_create` and is released exactly once here.
        unsafe { os_release(self.object) };
    }
}

fn validate_ipa_granule(granule: u32) -> Result<()> {
    if granule == HV_IPA_GRANULE_4KB {
        return Ok(());
    }
    let requested_kib = HVF_IPA_GRANULE_BYTES / 1024;
    bail!(
        "Hypervisor.framework accepted the {requested_kib} KiB IPA request but reported granule value {granule}; refusing to map a guest with an unknown IPA granule"
    )
}

struct VirtualMachine {
    active: bool,
    ipa_granule_bytes: usize,
}

impl VirtualMachine {
    fn create() -> Result<Self> {
        let config = VmConfig::create_4k_ipa()?;
        // SAFETY: `config` was checked to contain the explicit 4 KiB IPA
        // setting. This process owns the single VM until `destroy`.
        check("hv_vm_create", unsafe { hv_vm_create(config.object) })?;
        Ok(Self {
            active: true,
            ipa_granule_bytes: config.ipa_granule_bytes,
        })
    }

    fn ipa_granule_bytes(&self) -> usize {
        self.ipa_granule_bytes
    }

    fn maximum_vcpus(&self) -> Result<u32> {
        debug_assert!(self.active);
        let mut count = 0_u32;
        // SAFETY: `count` is valid writable storage for the duration of the
        // call and a VM is active.
        check("hv_vm_get_max_vcpu_count", unsafe {
            hv_vm_get_max_vcpu_count(&raw mut count)
        })?;
        Ok(count)
    }

    fn create_gic(&self, layout: &GicLayout) -> Result<()> {
        debug_assert!(self.active);
        debug_assert_ne!(layout.distributor_alignment, 0);
        debug_assert_ne!(layout.redistributor_alignment, 0);
        let config = GicConfig::create()?;
        // SAFETY: `config` is live, both addresses were checked against the
        // alignments reported by Hypervisor.framework, and the VM is active.
        check("hv_gic_config_set_distributor_base", unsafe {
            hv_gic_config_set_distributor_base(config.object, GICD_START)
        })?;
        // SAFETY: Same ownership and alignment argument as above.
        check("hv_gic_config_set_redistributor_base", unsafe {
            hv_gic_config_set_redistributor_base(config.object, GICR_START)
        })?;
        // SAFETY: The VM exists, no vCPU has been created, and the live config
        // contains non-overlapping distributor and redistributor regions.
        check("hv_gic_create", unsafe { hv_gic_create(config.object) })?;
        Ok(())
    }

    fn destroy(&mut self) -> Result<()> {
        if self.active {
            // SAFETY: All vCPUs and mappings are destroyed before this method
            // is called by `probe`.
            check("hv_vm_destroy", unsafe { hv_vm_destroy() })?;
            self.active = false;
        }
        Ok(())
    }
}

struct GicConfig {
    object: *mut c_void,
}

impl GicConfig {
    fn create() -> Result<Self> {
        // SAFETY: This constructor has no inputs and returns an owned OS
        // object, which `Drop` releases with `os_release`.
        let object = unsafe { hv_gic_config_create() };
        if object.is_null() {
            bail!("hv_gic_config_create returned null")
        }
        Ok(Self { object })
    }
}

impl Drop for GicConfig {
    fn drop(&mut self) {
        // SAFETY: `object` is the single retained reference returned by
        // `hv_gic_config_create` and is released exactly once here.
        unsafe { os_release(self.object) };
    }
}

impl Drop for VirtualMachine {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Best-effort cleanup for the VM owned by this process.
            let _ = unsafe { hv_vm_destroy() };
        }
    }
}

struct GuestMemory {
    address: *mut c_void,
    size: usize,
    guest_address: u64,
    mapped: bool,
    allocated: bool,
    /// Plain anonymous memory (mmap) rather than `hv_vm_allocate`. Only
    /// anonymous memory honours `MADV_FREE_REUSABLE`, which free-page
    /// reporting needs; `hv_vm_allocate` memory ignores every madvise.
    anonymous: bool,
    #[cfg(feature = "venus")]
    external_mappings: ExternalMappings,
}

#[cfg(feature = "venus")]
struct HostMapping {
    address: *mut c_void,
    length: usize,
}

#[cfg(feature = "venus")]
impl HostMapping {
    fn allocate(length: usize) -> Result<Self> {
        // SAFETY: Anonymous private mappings return a page-aligned, owned
        // region or `MAP_FAILED`; it remains live until this value drops.
        let address = unsafe {
            mmap(
                ptr::null_mut(),
                length,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANON,
                -1,
                0,
            )
        };
        if address == (-1_isize) as *mut c_void {
            bail!("mmap could not allocate {length} bytes for the HVF mapping probe");
        }
        Ok(Self { address, length })
    }
}

#[cfg(feature = "venus")]
impl Drop for HostMapping {
    fn drop(&mut self) {
        // SAFETY: This is the exact anonymous region returned by `mmap`.
        let _ = unsafe { munmap(self.address, self.length) };
    }
}

#[cfg(feature = "venus")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalMapping {
    length: usize,
    flags: u64,
    generation: u64,
}

#[cfg(feature = "venus")]
/// Tracks mappings which are owned by a renderer rather than guest RAM.
///
/// This deliberately records exact IPA ranges rather than rounded allocation
/// tails. That makes teardown and a later remap unambiguous at the selected
/// 4 KiB IPA granule.
#[cfg(feature = "venus")]
#[derive(Default)]
struct ExternalMappings(BTreeMap<u64, ExternalMapping>, u64);

#[cfg(feature = "venus")]
impl ExternalMappings {
    fn insert(&mut self, address: u64, length: usize, flags: u64) -> Result<()> {
        validate_external_range(address, length)?;
        let end = checked_end(address, length, "external guest mapping")?;
        if self.0.iter().any(|(&start, mapping)| {
            let mapped_end = start + mapping.length as u64;
            address < mapped_end && start < end
        }) {
            bail!("external guest mapping overlaps an existing mapping");
        }
        self.1 = self
            .1
            .checked_add(1)
            .context("external mapping generation exhausted")?;
        self.0.insert(
            address,
            ExternalMapping {
                length,
                flags,
                generation: self.1,
            },
        );
        Ok(())
    }

    fn overlaps(&self, address: u64, length: usize) -> bool {
        let end = address.saturating_add(length as u64);
        self.0.iter().any(|(&start, mapping)| {
            address < start.saturating_add(mapping.length as u64) && start < end
        })
    }

    fn get(&self, address: u64, length: usize) -> Result<ExternalMapping> {
        let Some(mapping) = self.0.get(&address).copied() else {
            bail!("external guest mapping at {address:#x} does not exist");
        };
        if mapping.length != length {
            bail!("external guest mapping length does not match its mapping");
        }
        Ok(mapping)
    }

    fn remove(&mut self, address: u64, length: usize) -> Result<ExternalMapping> {
        self.get(address, length)?;
        // `get` above establishes the exact key is live, so this cannot fail.
        Ok(self
            .0
            .remove(&address)
            .expect("checked external mapping exists"))
    }

    fn protect(&mut self, address: u64, length: usize, flags: u64) -> Result<()> {
        validate_memory_flags(flags)?;
        let mapping = self.get(address, length)?;
        self.0.insert(address, ExternalMapping { flags, ..mapping });
        Ok(())
    }

    fn take_all(&mut self) -> BTreeMap<u64, ExternalMapping> {
        std::mem::take(&mut self.0)
    }
}

#[cfg(feature = "venus")]
fn validate_external_range(address: u64, length: usize) -> Result<()> {
    if length == 0
        || !address.is_multiple_of(HVF_IPA_GRANULE_BYTES as u64)
        || !length.is_multiple_of(HVF_IPA_GRANULE_BYTES)
    {
        bail!(
            "external HVF mapping requires 4 KiB-aligned address and length: guest={address:#x}, length={length:#x}"
        );
    }
    checked_end(address, length, "external guest mapping")?;
    Ok(())
}

#[cfg(feature = "venus")]
fn validate_memory_flags(flags: u64) -> Result<()> {
    let allowed = HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC;
    if flags == 0 || flags & !allowed != 0 {
        bail!("external HVF mapping permissions must be a non-empty READ/WRITE/EXEC set");
    }
    Ok(())
}

impl GuestMemory {
    #[cfg(feature = "venus")]
    fn external_mapping_generation(&self, address: u64) -> Option<u64> {
        self.external_mappings
            .0
            .range(..=address)
            .next_back()
            .and_then(|(&start, mapping)| {
                (address - start < mapping.length as u64).then_some(mapping.generation)
            })
    }
    #[cfg(feature = "venus")]
    fn external_write_retryable(&self, address: u64) -> bool {
        self.external_mappings
            .0
            .range(..=address)
            .next_back()
            .is_some_and(|(&start, mapping)| {
                address - start < mapping.length as u64 && mapping.flags & HV_MEMORY_WRITE != 0
            })
    }
    fn allocate(size: usize, guest_address: u64) -> Result<Self> {
        Self::allocate_with(size, guest_address, false)
    }

    fn allocate_with(size: usize, guest_address: u64, anonymous: bool) -> Result<Self> {
        if size == 0 {
            bail!("guest memory must not be empty");
        }
        let mut address = ptr::null_mut();
        if anonymous {
            // SAFETY: an anonymous private mapping returns a page-aligned
            // region owned by this value, or MAP_FAILED.
            address = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if address == libc::MAP_FAILED {
                bail!(
                    "could not reserve {size} bytes of guest memory: {}",
                    std::io::Error::last_os_error()
                );
            }
        } else {
            // SAFETY: `address` is valid output storage. Hypervisor.framework
            // allocates page-aligned anonymous memory owned by this process.
            check("hv_vm_allocate", unsafe {
                hv_vm_allocate(&raw mut address, size, 0)
            })?;
            if address.is_null() {
                bail!("hv_vm_allocate succeeded without returning an address");
            }
        }

        let flags = HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC;
        // SAFETY: `address` and `size` describe the allocation returned above;
        // the guest address is page aligned and the VM is active.
        let result = unsafe { hv_vm_map(address, guest_address, size, flags) };
        if result != HV_SUCCESS {
            // SAFETY: Mapping failed, so only the allocation needs cleanup.
            unsafe { release_guest_allocation(address, size, anonymous) };
            check("hv_vm_map", result)?;
        }

        Ok(Self {
            address,
            size,
            guest_address,
            mapped: true,
            allocated: true,
            anonymous,
            #[cfg(feature = "venus")]
            external_mappings: ExternalMappings::default(),
        })
    }

    fn destroy(&mut self) -> Result<()> {
        #[cfg(feature = "venus")]
        for (guest_address, mapping) in self.external_mappings.take_all() {
            // SAFETY: Each exact range was successfully installed by
            // `map_external` and has not otherwise been removed.
            check("hv_vm_unmap external mapping", unsafe {
                hv_vm_unmap(guest_address, mapping.length)
            })?;
        }
        if self.mapped {
            // SAFETY: This exact guest range was mapped by `allocate`.
            check("hv_vm_unmap", unsafe {
                hv_vm_unmap(self.guest_address, self.size)
            })?;
            self.mapped = false;
        }
        if self.allocated {
            // SAFETY: This exact host allocation was made by `allocate_with`
            // and is no longer mapped.
            if unsafe { release_guest_allocation(self.address, self.size, self.anonymous) } != 0 {
                bail!("could not release guest memory");
            }
            self.allocated = false;
        }
        Ok(())
    }

    fn write(&mut self, guest_address: u64, bytes: &[u8]) -> Result<()> {
        let offset = self.checked_offset(guest_address, bytes.len(), "write")?;
        // SAFETY: The checked range lies within the live host allocation and
        // `bytes` is a distinct valid source slice.
        unsafe {
            ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.address.cast::<u8>().add(offset),
                bytes.len(),
            );
        }
        Ok(())
    }

    fn read(&self, guest_address: u64, bytes: &mut [u8]) -> Result<()> {
        let offset = self.checked_offset(guest_address, bytes.len(), "read")?;
        // SAFETY: The checked range lies within the live host allocation and
        // `bytes` is a distinct valid destination slice.
        unsafe {
            ptr::copy_nonoverlapping(
                self.address.cast::<u8>().add(offset),
                bytes.as_mut_ptr(),
                bytes.len(),
            );
        }
        Ok(())
    }

    fn checked_offset(&self, guest_address: u64, length: usize, operation: &str) -> Result<usize> {
        let offset = guest_address
            .checked_sub(self.guest_address)
            .with_context(|| format!("guest {operation} starts before RAM: {guest_address:#x}"))?;
        let offset: usize = offset
            .try_into()
            .with_context(|| format!("guest {operation} offset does not fit host address space"))?;
        let end = offset
            .checked_add(length)
            .with_context(|| format!("guest {operation} range overflows"))?;
        if end > self.size {
            bail!(
                "guest {operation} {guest_address:#x}..{:#x} exceeds RAM ending at {:#x}",
                guest_address + length as u64,
                self.guest_address + self.size as u64
            );
        }
        Ok(offset)
    }
}

impl GuestAddressSpace for GuestMemory {
    fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
        Self::read(self, address, bytes)
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
        Self::write(self, address, bytes)
    }

    fn discard_free_range(&mut self, address: u64, length: u64) -> Result<u64> {
        let length = usize::try_from(length).context("free-page report length overflows")?;
        let offset = self.checked_offset(address, length, "free-page discard")?;
        #[cfg(feature = "venus")]
        if self.external_mappings.overlaps(address, length) {
            bail!("free-page report overlaps a renderer mapping at {address:#x}");
        }
        // SAFETY: sysconf has no preconditions.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
            .ok()
            .filter(|page| page.is_power_of_two())
            .context("could not read the host page size")?;
        let host = self.address.cast::<u8>() as usize + offset;
        let Some((skip, bytes)) = crate::virtio::covered_host_pages(host, length, page) else {
            return Ok(0);
        };
        // SAFETY: the range lies inside the live guest RAM allocation and
        // covers only whole host pages of a block the guest reported free.
        // MADV_FREE_REUSABLE lets macOS reclaim the pages at once and drops
        // them from this process's footprint; the guest's next touch faults
        // in a fresh page through the HVF mapping.
        //
        // Pages the guest touched stay entered in its stage-2 tables, so
        // madvise alone leaves them resident. Unmapping the range drops those
        // entries; the guest never touches a reported block before the
        // acknowledgement, so remapping it before acknowledging is safe.
        let guest = address + skip as u64;
        let flags = HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC;
        // SAFETY: the range is inside guest RAM, which `allocate_with` mapped
        // with `flags`, and is restored below before returning.
        check("hv_vm_unmap free range", unsafe {
            hv_vm_unmap(guest, bytes)
        })?;
        let result = unsafe {
            libc::madvise(
                (host + skip) as *mut libc::c_void,
                bytes,
                libc::MADV_FREE_REUSABLE,
            )
        };
        let advise_error = std::io::Error::last_os_error();
        // The pages are gone now. MADV_FREE_REUSE ends the reusable state so
        // the guest's next touches are charged to this process again;
        // without it macOS undercounts refilled guest memory.
        if result == 0 {
            // SAFETY: same live range as above.
            unsafe {
                libc::madvise(
                    (host + skip) as *mut libc::c_void,
                    bytes,
                    libc::MADV_FREE_REUSE,
                );
            }
        }
        // SAFETY: the same live host range is mapped back at its own IPA.
        check("hv_vm_map free range", unsafe {
            hv_vm_map((host + skip) as *mut c_void, guest, bytes, flags)
        })?;
        if result != 0 {
            bail!("madvise(MADV_FREE_REUSABLE) failed: {advise_error}");
        }
        Ok(bytes as u64)
    }

    #[cfg(feature = "venus")]
    fn host_address(&self, address: u64, length: usize) -> Result<usize> {
        let offset = self.checked_offset(address, length, "host-address lookup")?;
        Ok(self.address.cast::<u8>() as usize + offset)
    }

    #[cfg(feature = "venus")]
    fn map_external(&mut self, address: u64, host_address: usize, length: usize) -> Result<()> {
        if !host_address.is_multiple_of(HVF_IPA_GRANULE_BYTES) {
            bail!(
                "external HVF mapping requires a 4 KiB-aligned host address: host={host_address:#x}"
            );
        }
        self.external_mappings
            .insert(address, length, HV_MEMORY_READ | HV_MEMORY_WRITE)?;
        // SAFETY: The renderer returned a page-aligned live host mapping and
        // the checked guest range does not overlap another external mapping.
        let map_result = check("hv_vm_map external mapping", unsafe {
            hv_vm_map(
                host_address as *mut c_void,
                address,
                length,
                HV_MEMORY_READ | HV_MEMORY_WRITE,
            )
        });
        if let Err(error) = map_result {
            // The framework did not receive ownership, so leave no stale
            // record that would make a safe retry or teardown impossible.
            let _ = self.external_mappings.remove(address, length);
            return Err(error);
        }
        Ok(())
    }

    #[cfg(feature = "venus")]
    fn unmap_external(&mut self, address: u64, length: usize) -> Result<()> {
        self.external_mappings.get(address, length)?;
        // SAFETY: This exact range was successfully installed by
        // `map_external` and remains mapped.
        check("hv_vm_unmap external mapping", unsafe {
            hv_vm_unmap(address, length)
        })?;
        self.external_mappings.remove(address, length)?;
        Ok(())
    }

    #[cfg(feature = "venus")]
    fn protect_external(&mut self, address: u64, length: usize, flags: u64) -> Result<()> {
        self.external_mappings.get(address, length)?;
        validate_memory_flags(flags)?;
        // SAFETY: The exact live external mapping is page aligned and the
        // checked range is the one Hypervisor.framework currently owns.
        check("hv_vm_protect external mapping", unsafe {
            hv_vm_protect(address, length, flags)
        })?;
        self.external_mappings.protect(address, length, flags)
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        #[cfg(feature = "venus")]
        for (&guest_address, mapping) in &self.external_mappings.0 {
            // SAFETY: Best-effort cleanup for exact live external mappings.
            let _ = unsafe { hv_vm_unmap(guest_address, mapping.length) };
        }
        #[cfg(feature = "venus")]
        self.external_mappings.0.clear();
        if self.mapped {
            // SAFETY: Best-effort cleanup of the mapping owned by this value.
            if unsafe { hv_vm_unmap(self.guest_address, self.size) } == HV_SUCCESS {
                self.mapped = false;
            }
        }
        if self.allocated && !self.mapped {
            // SAFETY: Best-effort cleanup of the allocation owned by this
            // value after successfully removing its mapping.
            let _ = unsafe { release_guest_allocation(self.address, self.size, self.anonymous) };
        }
    }
}

/// Free guest RAM made by `GuestMemory::allocate_with`; returns 0 on success.
///
/// # Safety
/// `address`/`size` must be exactly one live allocation of that kind that is
/// no longer mapped into the VM.
unsafe fn release_guest_allocation(address: *mut c_void, size: usize, anonymous: bool) -> i32 {
    if anonymous {
        // SAFETY: guaranteed by the caller.
        unsafe { libc::munmap(address, size) }
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { hv_vm_deallocate(address, size) }
    }
}

struct VirtualCpu {
    id: u64,
    exit_state: *mut c_void,
    active: bool,
}

impl VirtualCpu {
    fn get_sys_reg(&self, register: u16) -> Result<u64> {
        let mut value = 0;
        // SAFETY: The live vCPU belongs to this thread and output is valid.
        check("hv_vcpu_get_sys_reg", unsafe {
            hv_vcpu_get_sys_reg(self.id, register, &raw mut value)
        })?;
        Ok(value)
    }

    fn create() -> Result<Self> {
        let mut id = 0_u64;
        let mut exit_state = ptr::null_mut();
        // SAFETY: Both output pointers are valid. A null configuration asks
        // for the documented default vCPU configuration.
        check("hv_vcpu_create", unsafe {
            hv_vcpu_create(&raw mut id, &raw mut exit_state, ptr::null_mut())
        })?;
        Ok(Self {
            id,
            exit_state,
            active: true,
        })
    }

    fn destroy(&mut self) -> Result<()> {
        if self.active {
            // SAFETY: The vCPU was created and is destroyed on its owning
            // thread before the VM is destroyed.
            check("hv_vcpu_destroy", unsafe { hv_vcpu_destroy(self.id) })?;
            self.active = false;
        }
        Ok(())
    }

    fn get_reg(&self, register: u32) -> Result<u64> {
        debug_assert!(self.active);
        let mut value = 0;
        // SAFETY: The vCPU is active on its owning thread and `value` is valid
        // writable storage for the synchronous call.
        check("hv_vcpu_get_reg", unsafe {
            hv_vcpu_get_reg(self.id, register, &raw mut value)
        })?;
        Ok(value)
    }

    fn set_reg(&self, register: u32, value: u64) -> Result<()> {
        debug_assert!(self.active);
        // SAFETY: The vCPU is active on its owning thread and `register` is a
        // Hypervisor.framework ARM general-purpose register identifier.
        check("hv_vcpu_set_reg", unsafe {
            hv_vcpu_set_reg(self.id, register, value)
        })
    }

    fn set_sys_reg(&self, register: u16, value: u64) -> Result<()> {
        debug_assert!(self.active);
        // SAFETY: The vCPU is active on its owning thread and `register` is a
        // documented Hypervisor.framework ARM system-register identifier.
        check("hv_vcpu_set_sys_reg", unsafe {
            hv_vcpu_set_sys_reg(self.id, register, value)
        })
    }

    fn run(&self) -> Result<()> {
        debug_assert!(self.active);
        // SAFETY: The vCPU is active and run on the same thread that created
        // it. The VM, GIC, and guest memory outlive this call.
        check("hv_vcpu_run", unsafe { hv_vcpu_run(self.id) })
    }

    fn exit(&self) -> Result<VcpuExit> {
        if self.exit_state.is_null() {
            bail!("vCPU has no exit-state pointer")
        }
        // SAFETY: Hypervisor.framework owns this pointer for the vCPU's
        // lifetime and updates it before each successful `hv_vcpu_run` return.
        Ok(unsafe { *self.exit_state.cast::<VcpuExit>() })
    }
}

impl Drop for VirtualCpu {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Best-effort cleanup on the vCPU's owning thread.
            let _ = unsafe { hv_vcpu_destroy(self.id) };
        }
    }
}

fn check(operation: &str, result: i32) -> Result<()> {
    if result == HV_SUCCESS {
        return Ok(());
    }
    let unsigned = u32::from_ne_bytes(result.to_ne_bytes());
    Err(anyhow::anyhow!(
        "{operation} failed with Hypervisor.framework status 0x{unsigned:08x}"
    ))
    .with_context(|| match unsigned {
        0xfae9_4007 => "the process may be missing the virtualization entitlement",
        0xfae9_400f => "the requested operation is unsupported on this host",
        _ => "direct Hypervisor.framework operation failed",
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn coarse_vcpu_timers_are_an_explicit_diagnostic() {
        use super::precise_timers_enabled;
        assert!(precise_timers_enabled(None).unwrap());
        assert!(precise_timers_enabled(Some("0")).unwrap());
        assert!(!precise_timers_enabled(Some("1")).unwrap());
        assert!(precise_timers_enabled(Some("on")).is_err());
    }

    #[test]
    fn precise_thread_timers_can_be_requested() {
        assert_eq!(crate::host_timing::request_precise_thread_timers(), Ok(()));
    }

    #[test]
    fn only_32_bit_virtio_queue_notify_writes_are_posted() {
        use super::{
            VIRTIO_BALLOON_START, VIRTIO_BLOCK_START, VIRTIO_FS_START, VIRTIO_GPU_START,
            VIRTIO_INPUT_STARTS, is_posted_mmio_write,
        };
        // ISV, SAS=word, WnR
        let write32 = (1_u64 << 24) | (2 << 22) | (1 << 6);
        for start in [
            VIRTIO_BLOCK_START,
            VIRTIO_GPU_START,
            VIRTIO_BALLOON_START,
            VIRTIO_INPUT_STARTS[3],
            VIRTIO_FS_START,
        ] {
            assert!(is_posted_mmio_write(start + 0x50, write32, Some(0)));
            // Reads, other registers, other widths and ISV=0 keep waiting.
            assert!(!is_posted_mmio_write(
                start + 0x50,
                write32 & !(1 << 6),
                None
            ));
            assert!(!is_posted_mmio_write(start + 0x70, write32, Some(0)));
            assert!(!is_posted_mmio_write(start + 0x64, write32, Some(1)));
            assert!(!is_posted_mmio_write(
                start + 0x50,
                (1 << 24) | (1 << 6),
                Some(0)
            ));
            assert!(!is_posted_mmio_write(
                start + 0x50,
                write32 & !(1 << 24),
                Some(0)
            ));
        }
        // UART and unmapped addresses never post.
        assert!(!is_posted_mmio_write(super::UART_START, write32, Some(0)));
        assert!(!is_posted_mmio_write(0x0c00_b050, write32, Some(0)));
    }

    #[test]
    fn synchronous_virtio_notify_is_an_explicit_diagnostic() {
        use super::posted_notifies_enabled;
        assert!(posted_notifies_enabled(None).unwrap());
        assert!(posted_notifies_enabled(Some("0")).unwrap());
        assert!(!posted_notifies_enabled(Some("1")).unwrap());
        assert!(posted_notifies_enabled(Some("yes")).is_err());
    }

    #[test]
    fn interrupt_registers_are_served_from_the_device_line() {
        use std::sync::Arc;

        use super::{
            InterruptLine, VIRTIO_BLOCK_START, VIRTIO_GPU_START, interrupt_register_access,
        };
        let block = Arc::new(InterruptLine::default());
        let gpu = Arc::new(InterruptLine::default());
        let lines = [
            (VIRTIO_BLOCK_START, Arc::clone(&block)),
            (VIRTIO_GPU_START, Arc::clone(&gpu)),
        ];
        // ISV, SAS=word; WnR selects InterruptACK.
        let read32 = (1_u64 << 24) | (2 << 22);
        let write32 = read32 | (1 << 6);
        gpu.raise(1);

        let (line, is_write) =
            interrupt_register_access(&lines, VIRTIO_GPU_START + 0x60, read32).unwrap();
        assert!(!is_write);
        assert_eq!(line.status(), 1);
        let (line, is_write) =
            interrupt_register_access(&lines, VIRTIO_GPU_START + 0x64, write32).unwrap();
        assert!(is_write);
        line.acknowledge(1);
        assert_eq!(gpu.status(), 0);
        assert_eq!(block.status(), 0);

        // The wrong direction, other registers, other widths, sign extension,
        // ISV=0 and absent devices all go to the device loop.
        for (address, syndrome) in [
            (VIRTIO_GPU_START + 0x60, write32),
            (VIRTIO_GPU_START + 0x64, read32),
            (VIRTIO_GPU_START + 0x70, read32),
            (VIRTIO_GPU_START + 0x60, (1 << 24) | (3 << 22)),
            (VIRTIO_GPU_START + 0x60, read32 | (1 << 21)),
            (VIRTIO_GPU_START + 0x60, read32 & !(1 << 24)),
            (super::VIRTIO_FS_START + 0x60, read32),
            (super::UART_START, read32),
        ] {
            assert!(interrupt_register_access(&lines, address, syndrome).is_none());
        }
    }

    #[test]
    fn interrupt_registers_through_the_device_loop_is_an_explicit_diagnostic() {
        use super::local_interrupt_registers_enabled;
        assert!(local_interrupt_registers_enabled(None).unwrap());
        assert!(local_interrupt_registers_enabled(Some("0")).unwrap());
        assert!(!local_interrupt_registers_enabled(Some("1")).unwrap());
        assert!(local_interrupt_registers_enabled(Some("yes")).is_err());
    }

    #[test]
    fn graphics_service_scope_drains_temporary_objects_and_preserves_owned_objects() {
        use objc2::{
            rc::{Retained, Weak},
            runtime::NSObject,
        };

        let (temporary, owned, owned_weak) = super::host_graphics_scope(|pool| {
            let temporary = NSObject::new();
            let weak = Weak::new(&*temporary);
            // SAFETY: This is the innermost pool; the borrowed object never
            // escapes it. Only its zeroing weak reference crosses the scope.
            let _ = unsafe { Retained::autorelease(temporary, pool) };
            assert!(weak.load().is_some());
            let owned = NSObject::new();
            let owned_weak = Weak::new(&*owned);
            (weak, owned, owned_weak)
        });
        assert!(temporary.load().is_none());
        assert!(owned_weak.load().is_some());
        drop(owned);
        assert!(owned_weak.load().is_none());
    }

    #[cfg(feature = "venus")]
    #[test]
    fn protected_blob_store_faults_include_hvf_translation_and_isv_zero() {
        let address = 0xe_0000_1000;
        assert!(super::presenter_write_fault(0x93c1_8045, address));
        assert!(super::presenter_write_fault(0x9200_0045, address));
        assert!(super::presenter_write_fault(0x9200_004f, address));
        assert!(!super::presenter_write_fault(0x9200_0005, address));
        assert!(!super::presenter_write_fault(
            0x9200_0045,
            super::GUEST_RAM_BASE
        ));
        assert!(!super::presenter_write_fault(0x9200_0061, address));
    }
    #[test]
    fn experimental_tso_abi_requires_enabled_hardware_and_explicit_opt_in() {
        use super::GuestMemoryModel::{Tso, Weak};
        assert!(!super::experimental_tso_abi(None, Tso).unwrap());
        assert!(!super::experimental_tso_abi(Some("0"), Tso).unwrap());
        assert!(super::experimental_tso_abi(Some("1"), Tso).unwrap());
        assert!(super::experimental_tso_abi(Some("1"), Weak).is_err());
        assert!(super::experimental_tso_abi(Some("true"), Tso).is_err());
    }

    #[test]
    fn hardware_tso_requires_explicit_diagnostic_opt_out() {
        assert_eq!(
            super::debug_hardware_tso(None).unwrap(),
            super::GuestMemoryModel::Tso
        );
        assert_eq!(
            super::debug_hardware_tso(Some("0")).unwrap(),
            super::GuestMemoryModel::Tso
        );
        assert_eq!(
            super::debug_hardware_tso(Some("1")).unwrap(),
            super::GuestMemoryModel::Weak
        );
        assert!(super::debug_hardware_tso(Some("true")).is_err());
    }

    use super::*;

    #[test]
    fn turning_clipboard_off_ignores_an_in_flight_guest_read() {
        let mut control = DirectControl::new(ControlMode::Enabled, ClipboardSharing::Off).unwrap();
        control.clipboard = Some(HostClipboard::private_for_test());
        control.clipboard_mode = ClipboardSharing::LinuxToMac;
        control.clipboard_last_guest_text = Some("old".to_owned());
        control.clipboard_pending = Some(ClipboardPending::Get { id: 100 });
        control.set_clipboard_mode(ClipboardSharing::Off);
        assert!(control.clipboard.is_none());
        assert!(control.clipboard_last_guest_text.is_none());
        let response = Response {
            id: 100,
            body: ResponseBody::Success {
                payload: ResponsePayload::ClipboardText {
                    text: "new".to_owned(),
                },
            },
        };
        assert!(control.handle_clipboard_response(&response).unwrap());
        assert!(control.clipboard_pending.is_none());
        assert!(control.clipboard_last_guest_text.is_none());
    }

    #[test]
    fn guest_text_retries_after_a_mac_pasteboard_write_failure() {
        let mut control = DirectControl::new(ControlMode::Enabled, ClipboardSharing::Off).unwrap();
        control.clipboard = Some(HostClipboard::private_for_test());
        control.clipboard_mode = ClipboardSharing::LinuxToMac;
        control.clipboard_last_guest_text = Some("retry me".to_owned());
        control.clipboard_pending = Some(ClipboardPending::Get { id: 100 });
        let response = Response {
            id: 100,
            body: ResponseBody::Success {
                payload: ResponsePayload::ClipboardText {
                    text: "retry me".to_owned(),
                },
            },
        };
        assert!(control.handle_clipboard_response(&response).unwrap());
        assert_eq!(control.clipboard_last_mac_text.as_deref(), Some("retry me"));
        assert_eq!(
            control
                .clipboard
                .as_ref()
                .unwrap()
                .text_for_test()
                .as_deref(),
            Some("retry me")
        );
    }

    #[test]
    fn scripted_input_requires_the_explicit_device_smoke_flag() {
        assert!(command_line_has_flag(
            "console=ttyAMA0 limen.device_smoke=1 limen.linux_shell=1",
            "limen.device_smoke=1"
        ));
        assert!(!command_line_has_flag(
            "console=ttyAMA0 limen.linux_shell=1 limen.linux_shell_test=1",
            "limen.device_smoke=1"
        ));
        assert!(!command_line_has_flag(
            "limen.device_smoke=10",
            "limen.device_smoke=1"
        ));
    }

    #[test]
    fn presentation_stall_watchdog_is_explicit_and_bounded() {
        assert_eq!(
            parse_presentation_stall_timeout("console=ttyAMA0").unwrap(),
            None
        );
        assert_eq!(
            parse_presentation_stall_timeout(
                "limen.proton_game=1 limen.presentation_stall_seconds=45"
            )
            .unwrap(),
            Some(Duration::from_secs(45))
        );
        assert!(parse_presentation_stall_timeout("limen.presentation_stall_seconds=0").is_err());
        assert!(
            parse_presentation_stall_timeout("limen.presentation_stall_seconds=invalid").is_err()
        );
        assert!(
            parse_presentation_stall_timeout(
                "limen.presentation_stall_seconds=30 limen.presentation_stall_seconds=60"
            )
            .is_err()
        );
    }

    #[test]
    fn workload_poweroff_requires_success_and_never_accepts_reset() {
        assert!(accepts_workload_poweroff(0x8400_0008, true, true));
        assert!(!accepts_workload_poweroff(0x8400_0008, true, false));
        assert!(!accepts_workload_poweroff(0x8400_0008, false, true));
        assert!(!accepts_workload_poweroff(0x8400_0009, true, true));
        assert!(accepts_control_poweroff(0x8400_0008, true));
        assert!(!accepts_control_poweroff(0x8400_0008, false));
        assert!(!accepts_control_poweroff(0x8400_0009, true));
    }

    #[test]
    fn renderer_loss_does_not_abort_a_guest_poweroff_wait() {
        assert!(graphics_failure_can_drain_guest(false, true));
        assert!(graphics_failure_can_drain_guest(true, false));
        assert!(!graphics_failure_can_drain_guest(false, false));
    }

    #[test]
    fn guest_ram_base_is_page_aligned() {
        assert_eq!(GUEST_RAM_BASE % HVF_IPA_GRANULE_BYTES as u64, 0);
    }

    #[test]
    fn only_accepts_the_requested_4k_ipa_granule() {
        assert!(validate_ipa_granule(HV_IPA_GRANULE_4KB).is_ok());
        let error = validate_ipa_granule(1).unwrap_err();
        assert!(error.to_string().contains("reported granule value 1"));
    }

    #[cfg(feature = "venus")]
    #[test]
    fn external_mapping_registry_accepts_4k_offsets_and_neighbours() {
        let page = HVF_IPA_GRANULE_BYTES;
        let mut mappings = ExternalMappings::default();
        mappings
            .insert(0xe_0000_1000, page, HV_MEMORY_READ | HV_MEMORY_WRITE)
            .unwrap();
        mappings
            .insert(0xe_0000_2000, page, HV_MEMORY_READ | HV_MEMORY_WRITE)
            .unwrap();

        assert_eq!(mappings.0.len(), 2);
        assert!(
            mappings
                .insert(0xe_0000_1800, page, HV_MEMORY_READ)
                .unwrap_err()
                .to_string()
                .contains("4 KiB-aligned")
        );
        assert!(
            mappings
                .insert(0xe_0000_1000, page, HV_MEMORY_READ)
                .unwrap_err()
                .to_string()
                .contains("overlaps")
        );
    }

    #[cfg(feature = "venus")]
    #[test]
    fn external_mapping_registry_tracks_protection_unmap_and_remap() {
        let page = HVF_IPA_GRANULE_BYTES;
        let address = 0xe_0000_3000;
        let mut mappings = ExternalMappings::default();
        mappings
            .insert(address, page, HV_MEMORY_READ | HV_MEMORY_WRITE)
            .unwrap();
        let first_generation = mappings.get(address, page).unwrap().generation;
        mappings.protect(address, page, HV_MEMORY_READ).unwrap();
        assert_eq!(
            mappings.get(address, page).unwrap().generation,
            first_generation
        );
        assert_eq!(mappings.get(address, page).unwrap().flags, HV_MEMORY_READ);
        assert!(
            mappings
                .remove(address, page * 2)
                .unwrap_err()
                .to_string()
                .contains("length does not match")
        );
        assert_eq!(mappings.remove(address, page).unwrap().length, page);
        mappings.insert(address, page, HV_MEMORY_READ).unwrap();
        assert_ne!(
            mappings.get(address, page).unwrap().generation,
            first_generation
        );
        assert_eq!(mappings.take_all().len(), 1);
        assert!(mappings.0.is_empty());
    }

    #[cfg(feature = "venus")]
    #[test]
    fn external_mapping_registry_rejects_overflow_and_invalid_permissions() {
        let page = HVF_IPA_GRANULE_BYTES;
        let mut mappings = ExternalMappings::default();
        let last_page = u64::MAX - (page as u64 - 1);
        assert!(
            mappings
                .insert(last_page, page, HV_MEMORY_READ)
                .unwrap_err()
                .to_string()
                .contains("overflows")
        );
        mappings
            .insert(0xe_0000_4000, page, HV_MEMORY_READ)
            .unwrap();
        assert!(
            mappings
                .protect(0xe_0000_4000, page, 0)
                .unwrap_err()
                .to_string()
                .contains("non-empty")
        );
    }

    #[test]
    fn configures_4k_ipa_without_creating_a_vm() {
        match VmConfig::create_4k_ipa() {
            Ok(_config) => {}
            Err(error) if error.to_string().contains("requires macOS 26.0 or later") => {}
            Err(error) => panic!("4 KiB IPA configuration failed: {error:#}"),
        }
    }

    #[test]
    fn decodes_osdlr_write_trap() {
        let (register, target, is_read) = decode_sysreg(0x6228_07e6);
        assert_eq!(
            register,
            TrappedSystemRegister {
                op0: 2,
                op1: 0,
                crn: 1,
                crm: 3,
                op2: 4,
            }
        );
        assert_eq!(target, 31);
        assert!(!is_read);
    }

    #[test]
    fn uses_arm64_image_text_offset() {
        let mut header = [0_u8; 64];
        header[8..16].copy_from_slice(&0x80000_u64.to_le_bytes());
        assert_eq!(kernel_entry(&header).unwrap(), RAM_START + 0x80000);
    }

    #[test]
    fn maps_flat_mpidr_affinities_to_cpu_indexes() {
        assert_eq!(affinity_index(0, 4), Some(0));
        assert_eq!(affinity_index(3, 4), Some(3));
        assert_eq!(affinity_index(4, 4), None);
        assert_eq!(affinity_index(0x100, 4), None);
    }

    #[test]
    fn truncates_mmio_store_registers_to_the_access_width() {
        let value = 0xfeed_face_dead_beef;
        assert_eq!(truncate_mmio_write_value(value, 0 << 22), 0xef);
        assert_eq!(truncate_mmio_write_value(value, 1 << 22), 0xbeef);
        assert_eq!(truncate_mmio_write_value(value, 2 << 22), 0xdead_beef);
        assert_eq!(truncate_mmio_write_value(value, 3 << 22), value);
    }
}
