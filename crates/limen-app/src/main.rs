#![recursion_limit = "256"]

#[cfg(target_os = "macos")]
mod gamepads;
#[cfg(target_os = "macos")]
mod macos_settings;
#[cfg(target_os = "macos")]
mod presentation_host;
#[cfg(target_os = "macos")]
mod settings_form;
#[cfg(target_os = "macos")]
mod setup_view;

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_lines)] // Entrypoint dispatches independent developer checks before starting AppKit.
fn main() {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--install-shader-package"))
    {
        let result = (|| -> anyhow::Result<()> {
            let arguments: Vec<_> = std::env::args_os().skip(2).collect();
            anyhow::ensure!(
                arguments.len() == 2,
                "provide a package and disposable application-support root"
            );
            let resources = limen_app::bundle_resources::BundleResources::from_executable(
                &std::env::current_exe()?,
            )?;
            let requirement = limen_app::runtime_store::RuntimeRequirement::load_bundle(
                &resources.runtime_requirement(),
            )?;
            limen_app::prepared_shaders::install_package(
                std::path::Path::new(&arguments[1]),
                std::path::Path::new(&arguments[0]),
                &requirement.package_sha256,
            )
        })();
        if let Err(error) = result {
            eprintln!("Shader installation failed: {error:#}");
            std::process::exit(1);
        }
        println!("Prepared shaders installed in the disposable root.");
        return;
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--background-refresh-check"))
    {
        let result = (|| -> anyhow::Result<()> {
            let path = std::env::args_os()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("provide the disposable VM command JSON"))?;
            presentation_host::check_background_refresh(std::path::Path::new(&path))
        })();
        if let Err(error) = result {
            eprintln!("Background refresh check failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--offscreen-capture-release-check"))
    {
        if let Err(error) = presentation_host::check_offscreen_capture_release() {
            eprintln!("Offscreen input check failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--refresh-recommendations"))
    {
        let result = (|| -> anyhow::Result<()> {
            let root = std::env::args_os()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("provide a disposable app-state root"))?;
            limen_app::title_recommendations::developer_refresh(std::path::Path::new(&root))
        })();
        if let Err(error) = result {
            eprintln!("Recommendations check failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--offscreen-ui-check")) {
        let result = (|| -> anyhow::Result<()> {
            let arguments: Vec<_> = std::env::args_os().skip(2).collect();
            anyhow::ensure!(arguments.len() == 1, "provide a test bundle executable");
            macos_settings::check_offscreen(std::path::Path::new(&arguments[0]))
        })();
        if let Err(error) = result {
            eprintln!("Offscreen UI check failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--prepare-runtime-in-test-root"))
    {
        if let Err(error) = limen_app::test_runtime_setup::prepare(std::env::args_os().skip(2)) {
            eprintln!("Isolated runtime preparation failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--xpc-surface-round-trip"))
    {
        match limen_xpc::round_trip_test_surface() {
            Ok(()) => {
                println!("Limen VMM XPC service round-tripped an IOSurface capability");
                return;
            }
            Err(error) => {
                eprintln!("Limen VMM XPC surface transport is unavailable: {error}");
                std::process::exit(1);
            }
        }
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--xpc-presentation-cross-process"))
    {
        match xpc_presentation_cross_process_smoke() {
            Ok(()) => {
                println!("Limen VMM acquired an app-registered IOSurface across processes");
                return;
            }
            Err(error) => {
                eprintln!("Limen cross-process presentation transport failed: {error}");
                std::process::exit(1);
            }
        }
    }
    #[cfg(feature = "developer-tools")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--xpc-service-ping")) {
        match limen_xpc::ping_vmm_service() {
            Ok(pid) => {
                println!("Limen VMM XPC service is reachable (pid {pid})");
                return;
            }
            Err(error) => {
                eprintln!("Limen VMM XPC service is unavailable: {error}");
                std::process::exit(1);
            }
        }
    }
    if let Err(error) = macos_settings::run() {
        eprintln!("Limen could not start: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(all(target_os = "macos", feature = "developer-tools"))]
fn xpc_presentation_cross_process_smoke() -> Result<(), String> {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 32;
    const SESSION: &str = "xpc-cross-process-smoke";

    let client = limen_xpc::PresentationClient::connect()?;
    let surfaces = (0..3)
        .map(|_| limen_xpc::PresentationSurface::new_bgra(WIDTH, HEIGHT))
        .collect::<Result<Vec<_>, _>>()?;
    client.register_session(SESSION, &surfaces)?;
    // Exercise the native broker and inherited relay, without a VM or input.
    // Adjacent rate requests coalesce, while resize/clipboard events survive.
    client.send_resize(SESSION, WIDTH, HEIGHT)?;
    client.send_refresh_rate(SESSION, 30)?;
    client.send_refresh_rate(SESSION, 120)?;
    client.send_clipboard_mode(SESSION, 2)?;
    eprintln!("Home smoke presentation broker pid: {}", client.peer_pid());
    let relay = limen_xpc::PresentationRelay::new(client.clone(), SESSION)?;

    let result = (|| -> Result<(), String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("could not locate Limen executable: {error}"))?;
        let vmm = executable
            .parent()
            .ok_or_else(|| "Limen executable has no MacOS directory".to_owned())?
            .join("limen-vmm");
        let mut command = limen_host_tools::env::vmm_command(&vmm);
        command.args([
            "xpc-presentation-probe",
            "--session",
            SESSION,
            "--width",
            "64",
            "--height",
            "32",
            "--expect-refresh",
        ]);
        let inheritance = relay.prepare_child(&mut command)?;
        let status = command
            .status()
            .map_err(|error| format!("could not launch {}: {error}", vmm.display()));
        let restore = inheritance.restore();
        let status = status?;
        restore?;
        if !status.success() {
            return Err(format!(
                "bundled VMM presentation probe exited with {status}"
            ));
        }
        let (frame, _, cleared) = client.poll_home_updates(SESSION)?;
        if !cleared || frame.is_some() {
            return Err("VMM relay clear was not delivered to Home".to_owned());
        }
        verify_clear_retirement(&client, SESSION, WIDTH, HEIGHT)?;
        eprintln!("cross-process clear retirement and subsequent frame passed");
        Ok(())
    })();

    let unregister = client.unregister_session(SESSION);
    result?;
    unregister?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Limen.app requires macOS");
    std::process::exit(1);
}

#[cfg(all(target_os = "macos", feature = "developer-tools"))]
fn verify_clear_retirement(
    client: &limen_xpc::PresentationClient,
    session: &str,
    width: u32,
    height: u32,
) -> Result<(), String> {
    macro_rules! require {
        ($condition:expr, $message:literal) => {
            if !$condition {
                return Err($message.to_owned());
            }
        };
    }
    let frame = limen_xpc::FrameDescription {
        width,
        height,
        source_x: 0,
        source_y: 0,
        source_width: width,
        source_height: height,
        pixel_format: limen_xpc::PixelFormat::Bgra8Unorm,
    };
    client.frame_ready(session, "clear-probe", 0, 1, &frame)?;
    let (delivered, _, _) = client.poll_home_updates(session)?;
    require!(delivered.is_some(), "probe frame wasn't delivered");
    client.clear_presentation(session)?;
    let (old, _, cleared) = client.poll_home_updates(session)?;
    require!(
        cleared && old.is_none(),
        "clear didn't suppress old Home frame"
    );
    require!(
        !client.slot_available(session, 0)?,
        "clear released a delivered source before completion"
    );
    client.frame_consumed(session, 0, 1)?;
    require!(
        client.slot_available(session, 0)?,
        "completion didn't release the delivered slot"
    );
    client.frame_ready(session, "clear-probe", 0, 2, &frame)?;
    client.clear_presentation(session)?;
    let (old, _, cleared) = client.poll_home_updates(session)?;
    require!(
        cleared && old.is_none(),
        "clear delivered an unpublished old frame"
    );
    require!(
        client.slot_available(session, 0)?,
        "clear didn't retire the unpublished slot"
    );
    require!(
        client
            .frame_ready(session, "clear-probe", 0, 2, &frame)
            .is_err(),
        "retired generation was accepted again"
    );
    client.frame_ready(session, "clear-probe", 0, 3, &frame)?;
    let (new, _, cleared) = client.poll_home_updates(session)?;
    require!(
        !cleared && new.is_some_and(|frame| frame.generation == 3),
        "clear prevented the next valid frame"
    );
    client.frame_consumed(session, 0, 3)?;
    Ok(())
}
