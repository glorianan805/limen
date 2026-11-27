use std::cell::RefCell;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use limen_protocol::{
    Message, PROTOCOL_VERSION, Request, RequestCommand, Response, ResponseBody, ResponsePayload,
    read_message, write_message,
};
use objc2::{AnyThread, ClassType, rc::Retained};
use objc2_foundation::{NSArray, NSDate, NSFileHandle, NSRunLoop, NSString, NSURL};
use objc2_virtualization::{
    VZDiskImageStorageDeviceAttachment, VZFileHandleSerialPortAttachment, VZLinuxBootLoader,
    VZSerialPortConfiguration, VZVirtioBlockDeviceConfiguration,
    VZVirtioConsoleDeviceSerialPortConfiguration, VZVirtualMachine, VZVirtualMachineConfiguration,
    VZVirtualMachineState,
};

use crate::{BootRequest, ControlMode};

// Apple's Objective-C API exposes constructors and message sends as unsafe.
// Keep that exception on this one function instead of weakening the crate.
#[allow(unsafe_code)]
#[allow(clippy::too_many_lines)]
pub(super) fn run(boot: &BootRequest) -> Result<()> {
    let kernel_url = file_url(&boot.kernel, "kernel")?;
    let initrd_url = boot
        .initrd
        .as_deref()
        .map(|path| file_url(path, "initrd"))
        .transpose()?;
    let command_line = NSString::from_str(&boot.command_line);
    let disk_url = boot
        .disk
        .as_ref()
        .map(|disk| file_url(&disk.path, "disk"))
        .transpose()?;
    let (mut control_host, control_guest) = if boot.control == ControlMode::Disabled {
        (None, None)
    } else {
        let (host_writer, guest_reader) =
            UnixStream::pair().context("could not create control input channel")?;
        let (guest_writer, host_reader) =
            UnixStream::pair().context("could not create control output channel")?;
        (
            Some((host_reader, host_writer)),
            Some((guest_reader, guest_writer)),
        )
    };

    // SAFETY: Every Objective-C object below is created through its documented
    // initializer, retained by objc2, and used on this main thread. The only
    // unchecked relationship is a concrete Virtualization.framework class
    // passed to an API expecting its declared superclass.
    unsafe {
        if !VZVirtualMachine::isSupported() {
            bail!("Virtualization.framework reports that virtualization is unavailable");
        }

        let loader = VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &kernel_url);
        loader.setCommandLine(&command_line);
        loader.setInitialRamdiskURL(initrd_url.as_deref());

        let input = NSFileHandle::fileHandleWithStandardInput();
        let output = NSFileHandle::fileHandleWithStandardOutput();
        let attachment =
            VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                VZFileHandleSerialPortAttachment::alloc(),
                Some(&input),
                Some(&output),
            );
        let serial = VZVirtioConsoleDeviceSerialPortConfiguration::init(
            VZVirtioConsoleDeviceSerialPortConfiguration::alloc(),
        );
        serial.setAttachment(Some(attachment.as_super()));
        let mut serial_ports: Vec<Retained<VZSerialPortConfiguration>> = vec![serial.into_super()];

        if let Some((guest_reader, guest_writer)) = &control_guest {
            let read_handle = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                NSFileHandle::alloc(),
                guest_reader.as_raw_fd(),
                false,
            );
            let write_handle = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                NSFileHandle::alloc(),
                guest_writer.as_raw_fd(),
                false,
            );
            let attachment =
                VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                    VZFileHandleSerialPortAttachment::alloc(),
                    Some(&read_handle),
                    Some(&write_handle),
                );
            let serial = VZVirtioConsoleDeviceSerialPortConfiguration::init(
                VZVirtioConsoleDeviceSerialPortConfiguration::alloc(),
            );
            serial.setAttachment(Some(attachment.as_super()));
            serial_ports.push(serial.into_super());
        }
        let serial_ports = NSArray::from_retained_slice(&serial_ports);

        let config = VZVirtualMachineConfiguration::new();
        config.setBootLoader(Some(loader.as_super()));
        config.setCPUCount(boot.cpus);
        config.setMemorySize(boot.memory_bytes);
        config.setSerialPorts(&serial_ports);
        if let Some(disk_url) = disk_url {
            let attachment = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &disk_url,
                boot.disk.as_ref().is_some_and(|disk| disk.read_only),
            )
            .map_err(|error| anyhow!("could not attach disk image: {error}"))?;
            let block = VZVirtioBlockDeviceConfiguration::initWithAttachment(
                VZVirtioBlockDeviceConfiguration::alloc(),
                attachment.as_super(),
            );
            let storage_devices = NSArray::arrayWithObject(block.as_super());
            config.setStorageDevices(&storage_devices);
        }
        config
            .validateWithError()
            .map_err(|error| anyhow!("invalid VM configuration: {error}"))?;

        if boot.validate_only {
            println!(
                "configuration valid: {} vCPU(s), {} MiB",
                boot.cpus,
                boot.memory_bytes / (1024 * 1024)
            );
            return Ok(());
        }

        eprintln!(
            "starting guest: {} vCPU(s), {} MiB; press Ctrl-C to stop",
            boot.cpus,
            boot.memory_bytes / (1024 * 1024)
        );

        let vm = VZVirtualMachine::initWithConfiguration(VZVirtualMachine::alloc(), &config);
        let start_result = Rc::new(RefCell::new(None));
        let callback_result = Rc::clone(&start_result);
        let completion = RcBlock::new(move |error: *mut objc2_foundation::NSError| {
            if error.is_null() {
                *callback_result.borrow_mut() = Some(Ok(()));
            } else {
                // The framework owns this NSError for the duration of the
                // completion callback, so a shared borrow is valid here.
                *callback_result.borrow_mut() = Some(Err(format!("{}", *error)));
            }
        });
        vm.startWithCompletionHandler(&completion);

        // VZVirtualMachine uses the main queue by default. Running the main
        // run loop services the start callback while `vm` remains retained.
        let run_loop = NSRunLoop::currentRunLoop();
        while start_result.borrow().is_none() {
            run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
        }
        if let Some(Err(error)) = start_result.borrow_mut().take() {
            bail!("guest failed to start: {error}");
        }

        eprintln!("guest started");
        if let Some((reader, writer)) = control_host.take() {
            let shutdown_after_probe = boot.control == ControlMode::ProbeAndShutdown;
            std::thread::spawn(move || {
                if let Err(error) = run_control_session(reader, writer, shutdown_after_probe) {
                    eprintln!("control failed: {error:#}");
                }
            });
        }
        loop {
            run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
            match vm.state() {
                VZVirtualMachineState::Stopped => {
                    eprintln!("guest stopped");
                    break;
                }
                VZVirtualMachineState::Error => bail!("guest entered the VM error state"),
                _ => {}
            }
        }
    }

    Ok(())
}

fn run_control_session(
    mut reader: UnixStream,
    mut writer: UnixStream,
    shutdown_after_probe: bool,
) -> Result<()> {
    reader
        .set_read_timeout(Some(Duration::from_secs(15)))
        .context("could not set control read timeout")?;
    // The serial device exists before init has switched it from canonical TTY
    // mode and exec'd the agent. Avoid feeding binary framing into that gap.
    std::thread::sleep(Duration::from_secs(1));

    let hello = Message::Request(Request {
        id: 1,
        command: RequestCommand::Hello {
            host_version: env!("CARGO_PKG_VERSION").to_owned(),
            minimum_protocol: PROTOCOL_VERSION,
            maximum_protocol: PROTOCOL_VERSION,
            gamepad_forwarding: false,
            requested_features: vec![],
        },
    });
    write_message(&mut writer, &hello).context("could not send hello")?;
    let response = read_response(&mut reader, 1)?;
    let ResponseBody::Success {
        payload:
            ResponsePayload::Hello {
                agent_version,
                protocol_version,
                ..
            },
    } = response.body
    else {
        bail!("agent returned an unexpected hello response: {response:?}");
    };
    eprintln!("control connected: protocol {protocol_version}, agent {agent_version}");

    let capabilities = Message::Request(Request {
        id: 2,
        command: RequestCommand::GetCapabilities,
    });
    write_message(&mut writer, &capabilities).context("could not request capabilities")?;
    let response = read_response(&mut reader, 2)?;
    let ResponseBody::Success {
        payload: ResponsePayload::Capabilities { capabilities },
    } = response.body
    else {
        bail!("agent returned an unexpected capability response: {response:?}");
    };

    let guest = capabilities
        .guest
        .as_ref()
        .context("capability response omitted guest information")?;
    eprintln!(
        "guest capabilities: runtime={}, arch={}, kernel={}, ntsync={}, fex={}, backends={}",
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

    if shutdown_after_probe {
        let shutdown = Message::Request(Request {
            id: 3,
            command: RequestCommand::Shutdown,
        });
        write_message(&mut writer, &shutdown).context("could not request guest shutdown")?;
        let response = read_response(&mut reader, 3)?;
        if !matches!(
            response.body,
            ResponseBody::Success {
                payload: ResponsePayload::ShutdownAccepted
            }
        ) {
            bail!("agent returned an unexpected shutdown response: {response:?}");
        }
        eprintln!("guest accepted shutdown request");
    }
    Ok(())
}

fn read_response(stream: &mut UnixStream, expected_id: u64) -> Result<Response> {
    let message = read_message(stream)
        .context("could not read control response")?
        .context("control channel closed before the response")?;
    let Message::Response(response) = message else {
        bail!("agent sent a request to the host");
    };
    if response.id != expected_id {
        bail!(
            "agent response ID {} does not match request {expected_id}",
            response.id
        );
    }
    Ok(response)
}

fn file_url(path: &Path, label: &str) -> Result<objc2::rc::Retained<NSURL>> {
    let absolute = path
        .canonicalize()
        .with_context(|| format!("could not resolve {label} path {}", path.display()))?;
    let text = absolute
        .to_str()
        .with_context(|| format!("{label} path is not valid UTF-8: {}", absolute.display()))?;
    Ok(NSURL::fileURLWithPath(&NSString::from_str(text)))
}
