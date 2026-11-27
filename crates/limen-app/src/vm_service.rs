//! Translation from resolved app policy to the VMM's typed launch contract.
//!
//! This intentionally starts no process. The future controller owns disk
//! locking, lifecycle transitions, and asynchronous process supervision.

use crate::{
    bundle_resources::{BundleResources, GraphicsLaunchArtifacts},
    disk_store::{DiskStore, PreparedDisk},
    runtime_store::RuntimeResources,
};
use anyhow::{Context, Result, bail};
use limen_core::{
    AppPreferences, ControlMode, DirectBootRequest, GraphicsCatalogue, GraphicsOptionValue,
    GraphicsStack, ResizePolicy, RetinaScale, resolve_graphics_preferences,
};
use objc2_foundation::{NSBundle, NSString};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, ffi::OsString, fmt::Write as _, path::PathBuf, process::Command};

/// Immutable installed Linux runtime locations for one VM start.
#[derive(Debug, Clone)]
pub struct RuntimeArtifacts {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub disk: PathBuf,
}

/// One fully validated launch preparation, before a controller starts a VM.
#[derive(Debug)]
pub struct PreparedDirectBoot {
    pub disk: PreparedDisk,
    pub request: DirectBootRequest,
    pub launch: VmLaunchPlan,
}

/// The exact child-process contract for one direct VMM launch.
///
/// Preferences never contribute executable paths or environment keys. This
/// plan is constructed only from a validated request, a known catalogue stack,
/// and immutable resources inside the app bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmLaunchPlan {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub environment: BTreeMap<OsString, OsString>,
}

impl VmLaunchPlan {
    /// Construct the child command without spawning it.
    #[must_use]
    pub fn command(&self) -> Command {
        // The VMM and its renderer workers get the allowlisted helper
        // environment plus trace switches, never the app's inherited loader,
        // driver or dump variables such as a developer shell's
        // LIMEN_KK_MSC_DUMP_DIR. A diagnostic launch opts in through its
        // explicit plan.
        let mut command = limen_host_tools::env::vmm_command(&self.executable);
        command.args(&self.arguments).envs(&self.environment);
        command
    }
}

/// Combine signed host resources, the separately installed Linux runtime, and
/// app-owned mutable storage into one validated direct-HVF request. This creates
/// a first user disk from the runtime seed when necessary but starts no process
/// and mounts no disk.
///
/// # Errors
///
/// Returns an error if bundle resources, disk preparation, preferences, or the
/// resulting VMM request are invalid. An existing user disk is never replaced.
pub fn prepare_default_direct_boot(
    resources: &BundleResources,
    runtime: &RuntimeResources,
    disks: &DiskStore,
    preferences: &AppPreferences,
    stack: &GraphicsStack,
) -> Result<PreparedDirectBoot> {
    prepare_direct_boot(resources, runtime, disks, preferences, stack, false)
}

/// Prepare an app-owned session that opens the native Steam client after the
/// unprivileged desktop is ready.  The caller has already resolved and checked
/// the title's stack; this function deliberately accepts no raw title ID or
/// Steam configuration path.
///
/// # Errors
///
/// Returns the same disk, preference, or launch validation errors as the
/// ordinary desktop preparation.
pub fn prepare_steam_direct_boot(
    resources: &BundleResources,
    runtime: &RuntimeResources,
    disks: &DiskStore,
    preferences: &AppPreferences,
    stack: &GraphicsStack,
) -> Result<PreparedDirectBoot> {
    prepare_direct_boot(resources, runtime, disks, preferences, stack, true)
}

/// Prepare an installed Steam title in a fresh session with its resolved stack.
///
/// # Errors
/// Rejects malformed title IDs before preparing any mutable disk state.
pub fn prepare_title_direct_boot(
    resources: &BundleResources,
    runtime: &RuntimeResources,
    disks: &DiskStore,
    preferences: &AppPreferences,
    stack: &GraphicsStack,
    title_id: &str,
) -> Result<PreparedDirectBoot> {
    let app_id = steam_app_id(title_id)?;
    let mut prepared = prepare_steam_direct_boot(resources, runtime, disks, preferences, stack)?;
    let helper = limen_host_tools::debugfs::read_file(
        &resources.debugfs(),
        &disks.default_disk_path(),
        "/usr/local/bin/limen-steam-autostart",
        AUTOSTART.len() as u64,
    );
    anyhow::ensure!(
        helper.is_ok_and(|helper| helper == AUTOSTART),
        "this guest lacks the current title-launch helper; rebuild or migrate the developer guest before launching from Library"
    );
    prepared
        .request
        .command_line
        .push_str(" limen.steam_app_id=");
    prepared.request.command_line.push_str(&app_id.to_string());
    prepared.launch = build_bundle_launch_plan(resources, preferences, stack, &prepared.request)?;
    if preferences.vm.developer_ssh || preferences.vm.developer_console {
        prepared.launch.environment.insert(
            "LIMEN_DEVELOPER_ROOT".into(),
            disks.data_root().as_os_str().to_owned(),
        );
    }
    Ok(prepared)
}

/// Convert a guest-observed title ID into a bounded Steam `AppID`.
///
/// # Errors
/// Rejects non-Steam IDs, zero, noncanonical numbers and values outside u32.
pub fn steam_app_id(title_id: &str) -> Result<u32> {
    let value = title_id
        .strip_prefix("steam-")
        .context("expected a Steam title ID")?;
    let app_id: u32 = value.parse().context("invalid Steam AppID")?;
    anyhow::ensure!(
        app_id != 0 && value == app_id.to_string(),
        "invalid Steam AppID"
    );
    Ok(app_id)
}

/// The guest can rewrite its own disk, so offline reads of these guest files
/// are bounded: each helper must equal this build's copy byte for byte.
const AUTOSTART: &[u8] = include_bytes!("../../../guest/runtime/limen-steam-autostart");
const ACCESS: &[u8] = include_bytes!("../../../guest/runtime/limen-developer-access");
const GUEST_MANIFEST_MAX_BYTES: u64 = 1024 * 1024;

fn prepare_direct_boot(
    resources: &BundleResources,
    runtime: &RuntimeResources,
    disks: &DiskStore,
    preferences: &AppPreferences,
    stack: &GraphicsStack,
    launch_steam: bool,
) -> Result<PreparedDirectBoot> {
    if preferences.vm.developer_ssh {
        let port = crate::developer_access::SSH_PORT;
        std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).with_context(|| {
            format!(
                "SSH port 127.0.0.1:{port} is busy; close the other listener or turn off SSH access in Settings → Advanced before starting Linux"
            )
        })?;
    }
    let disk = disks.prepare_default_disk_from_archive(&runtime.guest_seed(), runtime.version())?;
    let disk_path = match &disk {
        PreparedDisk::Created(path) | PreparedDisk::Existing(path) => path.clone(),
    };
    if preferences.vm.developer_ssh || preferences.vm.developer_console {
        let helper = limen_host_tools::debugfs::read_file(
            &resources.debugfs(),
            &disk_path,
            "/usr/local/sbin/limen-developer-access",
            ACCESS.len() as u64,
        );
        anyhow::ensure!(
            helper.is_ok_and(|helper| helper == ACCESS),
            "this guest lacks current developer shell support; update the runtime before enabling SSH or the recovery console"
        );
    }
    if preferences.graphics.desktop == limen_core::DesktopProfile::ZinkVenusKosmickrisp {
        let manifest = limen_host_tools::debugfs::read_file(
            &resources.debugfs(),
            &disk_path,
            "/usr/local/share/limen/runtime-manifest.toml",
            GUEST_MANIFEST_MAX_BYTES,
        )
        .context("could not read Zink desktop guest manifest")?;
        validate_zink_desktop_manifest(std::str::from_utf8(&manifest)?)?;
    }
    let mut request = build_direct_boot_request_with_steam(
        preferences,
        stack,
        RuntimeArtifacts {
            kernel: runtime.kernel(),
            initrd: runtime.initrd(),
            disk: disk_path,
        },
        launch_steam,
    )?;
    if preferences.vm.developer_ssh || preferences.vm.developer_console {
        crate::developer_access::prepare(
            disks.data_root(),
            &guest_settings_dir(
                request
                    .disk
                    .as_deref()
                    .context("boot request has no disk")?,
            ),
            preferences.vm.developer_ssh,
        )?;
        if preferences.vm.developer_console {
            request.console_socket =
                Some(crate::developer_access::directory(disks.data_root()).join("console.sock"));
        }
    }
    let mut launch = build_bundle_launch_plan(resources, preferences, stack, &request)?;
    launch
        .environment
        .extend(crate::cold_compilation::environment(
            request
                .disk
                .as_deref()
                .context("boot request has no disk")?,
        )?);
    if preferences.vm.developer_ssh || preferences.vm.developer_console {
        launch.environment.insert(
            "LIMEN_DEVELOPER_ROOT".into(),
            disks.data_root().as_os_str().to_owned(),
        );
    }
    let catalogue =
        GraphicsCatalogue::from_toml(&std::fs::read_to_string(resources.graphics_catalogue())?)?;
    let disk_for_routes = request
        .disk
        .as_deref()
        .context("boot request has no disk")?;
    crate::title_routes::publish(disks.data_root(), disk_for_routes, &catalogue)?;
    publish_renderer_settings(&catalogue, preferences, disk_for_routes)?;
    launch.environment.insert(
        OsString::from("LIMEN_RENDERER_LIVE_ENV"),
        renderer_settings_file(disk_for_routes).into_os_string(),
    );
    Ok(PreparedDirectBoot {
        disk,
        request,
        launch,
    })
}

fn validate_zink_desktop_manifest(source: &str) -> Result<()> {
    // The VMM verifies the signature and artifact hashes before executing guest
    // code. This earlier capability check also rejects guests whose init predates
    // the required-desktop flag and would otherwise ignore it.
    let manifest = limen_core::RuntimeManifest::from_toml(source)
        .context("The Zink desktop isn’t available in this version of Limen. Choose another Desktop graphics option in Settings → Graphics.")?;
    let desktop = manifest.components.get("zink-desktop");
    let complete = desktop.is_some_and(|component| {
        [
            "libEGL.so.1",
            "libgbm.so.1",
            "libGLESv2.so.2",
            "gbm/dri_gbm.so",
        ]
        .iter()
        .all(|name| {
            let required = format!("/opt/limen/zink/lib/aarch64-linux-gnu/{name}");
            component
                .artifacts
                .iter()
                .any(|artifact| artifact.path == std::path::Path::new(&required))
        })
    });
    anyhow::ensure!(
        complete,
        "The Zink desktop isn’t available in this version of Limen. Choose another Desktop graphics option in Settings → Graphics."
    );
    Ok(())
}

/// Bind one selected named graphics stack to its bundle-owned VMM command.
///
/// The `VIRGL_VULKAN_LIBRARY` and render-server paths are child environment
/// values because virglrenderer consumes them during the VMM process startup.
/// They are not set in the controller process, avoiding process-global state
/// leaks between launches.
///
/// # Errors
///
/// Returns an error for an incomplete bundle, an unsupported lane, or an
/// invalid direct-VMM request before a child process exists.
#[allow(clippy::too_many_lines)] // One renderer environment contract per launch.
pub fn build_bundle_launch_plan(
    resources: &BundleResources,
    preferences: &AppPreferences,
    stack: &GraphicsStack,
    request: &DirectBootRequest,
) -> Result<VmLaunchPlan> {
    request.validate()?;
    let catalogue_source =
        std::fs::read_to_string(resources.graphics_catalogue()).with_context(|| {
            format!(
                "could not read bundled graphics catalogue {}",
                resources.graphics_catalogue().display()
            )
        })?;
    let catalogue = GraphicsCatalogue::from_toml(&catalogue_source)?;
    let resolved = resolve_graphics_preferences(&catalogue, preferences, None)?;
    if resolved.stack != stack.id {
        bail!(
            "resolved graphics stack {} does not match launch stack {}",
            resolved.stack,
            stack.id
        );
    }
    let lane = limen_core::resolve_session_host_vulkan_lane(&catalogue, preferences, stack)?;
    let mut artifacts = resources.graphics_launch_artifacts(&lane)?;
    // The desktop picks the renderer build; programs keep their own routes
    // (process graphics routing), so a DXVK D3D11 choice can run on the CGL desktop.
    let cgl = if preferences.graphics.desktop == limen_core::DesktopProfile::VirglCgl {
        Some(resources.cgl_launch_artifacts()?)
    } else {
        None
    };
    if let Some((_, server, _)) = &cgl {
        artifacts.virgl_render_server.clone_from(server);
    }
    let mut environment = graphics_environment(&resolved.option_values, &artifacts);
    // Compare the VirGL presentation experiment with the same binary,
    // through an explicit developer launch plan.
    if std::env::var_os("LIMEN_VIRGL_ASYNC_PRESENT").is_some_and(|value| value == "1") {
        environment.insert("LIMEN_VIRGL_ASYNC_PRESENT".into(), "1".into());
    }
    if catalogue.venus_loader_trace {
        environment.insert("DYLD_PRINT_LIBRARIES".into(), "1".into());
        // Hardened executables may strip DYLD_* on exec. The Vulkan loader's
        // own driver trace survives that boundary without extra entitlements.
        environment.insert("VK_LOADER_DEBUG".into(), "driver".into());
    }
    environment.insert(
        "LIMEN_VKR_DESCRIPTOR_BATCH".into(),
        u8::from(catalogue.venus_descriptor_batch.unwrap_or(false))
            .to_string()
            .into(),
    );
    environment.insert(
        "LIMEN_VKR_DESCRIPTOR_BATCH_APPS".into(),
        catalogue
            .venus_descriptor_batch_apps
            .iter()
            .map(|(name, enabled)| {
                let hash = name
                    .bytes()
                    .fold(14_695_981_039_346_656_037_u64, |hash, b| {
                        (hash ^ u64::from(b)).wrapping_mul(1_099_511_628_211)
                    });
                format!("{hash:016x}={}", u8::from(*enabled))
            })
            .collect::<Vec<_>>()
            .join(",")
            .into(),
    );
    if let Some(control) = request
        .shared_folders
        .iter()
        .find(|folder| folder.name == limen_core::GAME_LOGS_SHARE)
    {
        environment.insert(
            "LIMEN_FRAME_TIMELINE_SESSIONS".into(),
            control.path.join("sessions").into_os_string(),
        );
    }
    // A game can choose KK even when the session/desktop uses MoltenVK.
    // Resolve this from the signed catalogue, never the invoking shell.
    if let Some(compiler) = catalogue
        .host_vulkan_lanes
        .get("kosmickrisp")
        .and_then(|lane| lane.shader_compiler)
    {
        environment.insert(
            "LIMEN_KK_SHADER_COMPILER".into(),
            compiler.environment_value().into(),
        );
    }
    if let Some(lane) = catalogue.host_vulkan_lanes.get("kosmickrisp") {
        for (key, value) in [
            (
                "LIMEN_KK_COMPILE_QOS",
                lane.compile_qos.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_QUERY_AUDIT",
                lane.query_audit.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_MSC_OBSERVED",
                lane.msc_observed.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_DRAW_SKIP",
                lane.draw_skip.map(|v| v.driver_value().to_owned()),
            ),
            (
                "LIMEN_KK_DRAW_SKIP_WAIT_MS",
                lane.draw_skip_wait_ms.map(|v| v.to_string()),
            ),
            (
                "LIMEN_KK_DRAW_SKIP_MIN_FRAMES",
                lane.draw_skip_min_frames.map(|v| v.to_string()),
            ),
            (
                "LIMEN_KK_DRAW_SKIP_OCCLUSION",
                lane.draw_skip_occlusion.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_MSC_WORKERS",
                lane.msc_workers.map(|v| v.to_string()),
            ),
            (
                "LIMEN_KK_MSC_LEAN",
                lane.msc_lean.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_MSC_WARM_WORKERS",
                lane.msc_warm_workers.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_MSC_PRUNE",
                lane.msc_prune.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_MAXIMIZE_COMPILATION",
                lane.maximize_compilation.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_PIPELINE_FUTURES",
                lane.pipeline_futures.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_METAL_ASYNC",
                lane.metal_async.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_METAL_INFLIGHT",
                lane.metal_inflight.map(|v| v.to_string()),
            ),
            (
                "LIMEN_KK_METAL_CAPTURE",
                lane.metal_capture.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_INDIRECT_COUNT_VERTEX",
                lane.indirect_count_vertex.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_DRAW_UPLOAD_REUSE",
                lane.draw_upload_reuse.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_UNROLL_VERTEX",
                lane.unroll_vertex.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_UNROLL_VERTEX_APPS",
                Some(
                    lane.unroll_vertex_apps
                        .iter()
                        .map(|(name, enabled)| {
                            let hash = name
                                .bytes()
                                .fold(14_695_981_039_346_656_037_u64, |hash, b| {
                                    (hash ^ u64::from(b)).wrapping_mul(1_099_511_628_211)
                                });
                            format!("{hash:016x}={}", u8::from(*enabled))
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                ),
            ),
            (
                "LIMEN_KK_DRAW_UPLOAD_REUSE_APPS",
                Some(
                    lane.draw_upload_reuse_apps
                        .iter()
                        .map(|(name, enabled)| {
                            let hash = name
                                .bytes()
                                .fold(14_695_981_039_346_656_037_u64, |hash, b| {
                                    (hash ^ u64::from(b)).wrapping_mul(1_099_511_628_211)
                                });
                            format!("{hash:016x}={}", u8::from(*enabled))
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                ),
            ),
            (
                "LIMEN_KK_INDIRECT_COUNT_VERTEX_APPS",
                Some(
                    lane.indirect_count_vertex_apps
                        .iter()
                        .map(|(name, enabled)| {
                            let hash = name
                                .bytes()
                                .fold(14_695_981_039_346_656_037_u64, |hash, b| {
                                    (hash ^ u64::from(b)).wrapping_mul(1_099_511_628_211)
                                });
                            format!("{hash:016x}={}", u8::from(*enabled))
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                ),
            ),
            (
                "LIMEN_KK_FLEXIBLE_PIPELINES",
                lane.flexible_pipelines.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_PIPELINE_THREADS",
                lane.pipeline_threads.map(|v| v.to_string()),
            ),
            (
                "LIMEN_KK_PIPELINE_PROMOTE",
                lane.pipeline_promote.map(|v| u8::from(v).to_string()),
            ),
            (
                "LIMEN_KK_PIPELINE_DEDUPE",
                lane.pipeline_dedupe.map(|v| u8::from(v).to_string()),
            ),
            (
                "VN_LIMEN_PIPELINE_CREATE",
                lane.pipeline_guest_creation
                    .map(|v| v.environment_value().to_owned()),
            ),
        ] {
            if let Some(value) = value {
                environment.insert(key.into(), value.into());
            }
        }
    }
    // A fullscreen game may own the current scanout buffer. Display policy
    // belongs here; the VMM must not guess compositor ownership from that buffer.
    environment.insert(
        "LIMEN_DESKTOP_CONTEXT_NAMES".into(),
        desktop_context_names(request).into(),
    );
    environment.insert(
        OsString::from("RENDER_SERVER_EXEC_PATH"),
        artifacts.virgl_render_server.into_os_string(),
    );
    environment.insert(
        OsString::from("VIRGL_VULKAN_LIBRARY"),
        artifacts.vulkan_driver.into_os_string(),
    );
    // a guest context that names its lane gets that
    // driver in its own worker; unnamed contexts keep the session lane.
    for other_lane in ["moltenvk", "kosmickrisp"] {
        let other = resources.graphics_launch_artifacts(other_lane)?;
        environment.insert(
            OsString::from(format!(
                "VIRGL_VULKAN_LIBRARY_{}",
                other_lane.to_ascii_uppercase()
            )),
            other.vulkan_driver.into_os_string(),
        );
        if let Some(manifest) = other.vulkan_driver_files {
            // Only the Vulkan loader reads this; MoltenVK is opened directly.
            environment
                .entry(OsString::from("VK_DRIVER_FILES"))
                .or_insert_with(|| manifest.into_os_string());
            environment
                .entry(OsString::from("MESA_KK_EXPERIMENTAL"))
                .or_insert_with(|| {
                    OsString::from(kosmickrisp_experimental(&resolved.option_values))
                });
        }
    }
    if let Some(manifest) = artifacts.vulkan_driver_files {
        environment.insert(OsString::from("VK_DRIVER_FILES"), manifest.into_os_string());
        environment.insert(
            OsString::from("MESA_KK_EXPERIMENTAL"),
            OsString::from(kosmickrisp_experimental(&resolved.option_values)),
        );
    }
    // Xwayland reads every DRI3 pixmap as BGRX, so on the Zink desktop
    // Neptune converts DXMT's RGBA present images (virglrenderer patch 0023).
    // The VirGL desktops honor the exported format and skip the conversion.
    if preferences.graphics.desktop == limen_core::DesktopProfile::ZinkVenusKosmickrisp {
        environment.insert(OsString::from("LIMEN_NPT_EXPORT_BGRA"), OsString::from("1"));
    }
    if let Some((_, _, libraries)) = &cgl {
        environment.insert(
            OsString::from("DYLD_LIBRARY_PATH"),
            libraries.as_os_str().to_owned(),
        );
    }
    // Signed automation bundles carry an explicit isolated desktop/root. Keep
    // loader diagnostics in child workers even when XPC sanitizes parent env.
    if test_bundle_desktop_backend()?.is_some() {
        environment.insert("DYLD_PRINT_LIBRARIES".into(), "1".into());
        let key = NSString::from_str("LimenTestApplicationSupportRoot");
        let value = NSBundle::mainBundle()
            .objectForInfoDictionaryKey(&key)
            .context("isolated desktop requires its signed test root")?;
        let root = PathBuf::from(
            value
                .downcast_ref::<NSString>()
                .context("invalid signed test root")?
                .to_string(),
        );
        if !root.is_absolute() {
            bail!("signed test root must be absolute");
        }
        environment.insert(
            "DYLD_PRINT_TO_FILE".into(),
            root.join("dyld-loader.log").into_os_string(),
        );
        // CGL is a separate OpenGL-only renderer. Requiring a Vulkan test
        // manifest prevents an isolated CGL bundle from starting at all.
        // The ordinary Venus/ANGLE paths retain their explicit ICD contract.
        configure_test_icd(resources, &mut environment, cgl.is_some())?;
    }
    Ok(VmLaunchPlan {
        executable: cgl.map_or_else(|| resources.vmm(), |(vmm, _, _)| vmm),
        arguments: direct_vmm_arguments(request),
        environment,
    })
}

fn configure_test_icd(
    resources: &BundleResources,
    environment: &mut BTreeMap<OsString, OsString>,
    cgl: bool,
) -> Result<()> {
    if cgl || environment.contains_key(std::ffi::OsStr::new("VK_DRIVER_FILES")) {
        return Ok(());
    }
    let manifest = resources
        .runtime_requirement()
        .with_file_name("test-moltenvk-icd.json");
    anyhow::ensure!(
        manifest.is_file(),
        "isolated bundle lacks its single-driver test manifest"
    );
    environment.insert("VK_DRIVER_FILES".into(), manifest.into_os_string());
    Ok(())
}

fn desktop_context_names(request: &DirectBootRequest) -> &'static str {
    if request
        .command_line
        .split_whitespace()
        .any(|arg| arg == "limen.desktop=labwc")
    {
        "labwc"
    } else {
        "Xorg"
    }
}

// Strict non-resident reads unlock D3D12 FL 12_0 (tiled resources tier 2).
// They are on by default since 2026-11-11 although one sparse CTS case still
// fails on Apple GPUs (KosmicKrisp 0069); the option turns them off per game.
fn kosmickrisp_experimental(
    option_values: &std::collections::BTreeMap<String, GraphicsOptionValue>,
) -> &'static str {
    if matches!(
        option_values.get("d3d12-feature-level-12"),
        Some(GraphicsOptionValue::Boolean(true))
    ) {
        "custom_border,sparse_non_resident_strict"
    } else {
        "custom_border"
    }
}

fn graphics_environment(
    option_values: &std::collections::BTreeMap<String, GraphicsOptionValue>,
    artifacts: &GraphicsLaunchArtifacts,
) -> BTreeMap<OsString, OsString> {
    let mut environment = BTreeMap::new();
    environment.insert(
        OsString::from("MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION"),
        OsString::from("1"),
    );
    // Detroit's cache-save phase otherwise retains gigabytes of MSL source.
    // LZ4 uses MoltenVK's existing compressed archive format.
    environment.insert(
        OsString::from("MVK_CONFIG_SHADER_COMPRESSION_ALGORITHM"),
        OsString::from("3"),
    );
    if let Some(GraphicsOptionValue::Integer(drawable_count)) = option_values.get("drawable-count")
    {
        environment.insert(
            OsString::from("LIMEN_MAX_DRAWABLES"),
            OsString::from(drawable_count.to_string()),
        );
    }
    // Neptune's only host backend is DXMT. Every session gets it, because a
    // D3D11 route switched to DXMT while the VM runs reaches the next launch
    // (graphics-routes.env); without NPT_BACKEND Neptune would advertise
    // D3DMetal's capability bits to that program.
    environment.insert(OsString::from("NPT_BACKEND"), OsString::from("dxmt"));
    environment.insert(
        OsString::from("NPT_D3D11_LIBRARY_PATH"),
        artifacts.dxmt_library.clone().into_os_string(),
    );
    environment.insert(
        OsString::from("NPT_DXGI_LIBRARY_PATH"),
        artifacts.dxmt_library.clone().into_os_string(),
    );
    if matches!(
        option_values.get("graphics-debug"),
        Some(GraphicsOptionValue::Boolean(true))
    ) {
        environment.insert(
            OsString::from("VK_LOADER_DEBUG"),
            OsString::from("error,warn"),
        );
        environment.insert(OsString::from("DXVK_LOG_LEVEL"), OsString::from("debug"));
        environment.insert(OsString::from("LIMEN_VIRGL_TRACE"), OsString::from("1"));
    }
    environment
}

#[allow(clippy::too_many_lines)] // One typed launch contract, including display and developer devices.
fn direct_vmm_arguments(request: &DirectBootRequest) -> Vec<OsString> {
    let mut arguments = vec![OsString::from("hvf-boot")];
    push_path_argument(&mut arguments, "--kernel", &request.kernel);
    push_path_argument(&mut arguments, "--initrd", &request.initrd);
    if let Some(disk) = &request.disk {
        push_path_argument(&mut arguments, "--disk", disk);
    }
    if request.control != ControlMode::Disabled {
        arguments.push(OsString::from("--control"));
    }
    if matches!(request.control, ControlMode::Enabled) {
        arguments.push(OsString::from("--keep-control-session"));
    }
    if matches!(request.control, ControlMode::ProbeAndShutdown) {
        arguments.push(OsString::from("--shutdown-after-probe"));
    }
    if request.host_owns_force_stop {
        arguments.push(OsString::from("--host-owns-force-stop"));
    }
    if request.gpu {
        arguments.push(OsString::from("--gpu"));
    }
    if request.graphics {
        arguments.push(OsString::from("--graphics"));
    }
    if let Some(display) = &request.display {
        arguments.push(OsString::from("--display"));
        push_argument(&mut arguments, "--display-width", display.width.to_string());
        push_argument(
            &mut arguments,
            "--display-height",
            display.height.to_string(),
        );
        push_argument(
            &mut arguments,
            "--display-retina",
            match display.retina_scale {
                RetinaScale::Standard => "standard",
                RetinaScale::Retina => "retina",
            },
        );
        if display.fullscreen {
            arguments.push(OsString::from("--display-fullscreen"));
        }
        push_argument(
            &mut arguments,
            "--display-refresh-hz",
            display.refresh_hz.to_string(),
        );
        push_argument(
            &mut arguments,
            "--display-resize-policy",
            match display.resize_policy {
                ResizePolicy::Fixed => "fixed",
                ResizePolicy::FollowWindow => "follow-window",
            },
        );
    }
    if request.input {
        arguments.push(OsString::from("--input"));
    }
    if request.network {
        arguments.push(OsString::from("--network"));
    }
    if request.internet {
        arguments.push(OsString::from("--internet"));
    }
    if request.local_network {
        arguments.push(OsString::from("--local-network"));
    }
    if let Some(port) = request.ssh_port {
        push_argument(&mut arguments, "--ssh-port", port.to_string());
    }
    if let Some(path) = &request.console_socket {
        push_path_argument(&mut arguments, "--console-socket", path);
    }
    if request.audio {
        arguments.push(OsString::from("--audio"));
    }
    push_argument(&mut arguments, "--clipboard", request.clipboard.cli_value());
    if let Some(file) = &request.shared_folders_file {
        push_path_argument(&mut arguments, "--shared-folders-file", file);
    }
    for folder in &request.shared_folders {
        let mut value = OsString::from(format!("{}=", folder.name));
        value.push(folder.path.as_os_str());
        push_argument(
            &mut arguments,
            if folder.read_only {
                "--share-read-only"
            } else {
                "--share"
            },
            value,
        );
    }
    push_argument(&mut arguments, "--command-line", &request.command_line);
    push_argument(
        &mut arguments,
        "--memory-mib",
        (request.memory_bytes / (1024 * 1024)).to_string(),
    );
    push_argument(&mut arguments, "--cpus", request.cpus.to_string());
    push_argument(&mut arguments, "--success-marker", &request.success_marker);
    if request.wait_for_poweroff {
        arguments.push(OsString::from("--wait-for-poweroff"));
    }
    arguments
}

fn push_path_argument(arguments: &mut Vec<OsString>, name: &str, value: &std::path::Path) {
    arguments.push(OsString::from(name));
    arguments.push(value.as_os_str().to_owned());
}

fn push_argument(arguments: &mut Vec<OsString>, name: &str, value: impl Into<OsString>) {
    arguments.push(OsString::from(name));
    arguments.push(value.into());
}

/// Build the exact direct-HVF request from saved app preferences and one
/// resolved catalogue stack. No raw backend name or version string is accepted.
///
/// # Errors
///
/// Returns an error when preferences, artifacts, or the resulting VMM request
/// fail their shared validation rules.
pub fn build_direct_boot_request(
    preferences: &AppPreferences,
    stack: &GraphicsStack,
    artifacts: RuntimeArtifacts,
) -> Result<DirectBootRequest> {
    build_direct_boot_request_with_steam(preferences, stack, artifacts, false)
}

/// Graphics memory for this boot: Linux RAM and the GPU share the Mac's
/// unified memory, and the guest's Vulkan heaps and DXGI report this size
/// (Settings > Graphics memory). Automatic is sized from the Mac's RAM; an
/// explicit size that no longer fits (fewer GB than when it was chosen) is
/// reduced to what fits. `None` only when the Mac's memory can't be read and
/// Automatic is selected: the guest then keeps the driver's own heaps.
fn boot_graphics_memory_mib(vm: &limen_core::VmPreferences) -> Option<u32> {
    match crate::settings_resources::HostResources::detect() {
        Ok(host) => {
            let effective =
                host.effective_graphics_memory_mib(vm.memory_mib, vm.graphics_memory_mib);
            Some(
                effective
                    .min(host.graphics_memory_limit_mib(vm.memory_mib))
                    .max(limen_core::MIN_GRAPHICS_MEMORY_MIB),
            )
        }
        Err(_) => (vm.graphics_memory_mib != limen_core::AUTOMATIC_GRAPHICS_MEMORY)
            .then_some(vm.graphics_memory_mib),
    }
}

/// Build a direct-HVF request and, when requested by the Library title path,
/// ask the guest to open its native Steam client after the desktop starts.
/// This is a boolean launch intent, not a user-controlled kernel fragment.
///
/// # Errors
///
/// Returns an error when preferences, artifacts, or the resulting VMM request
/// fail their shared validation rules.
#[allow(clippy::too_many_lines)] // Keep the complete boot snapshot together.
pub fn build_direct_boot_request_with_steam(
    preferences: &AppPreferences,
    stack: &GraphicsStack,
    artifacts: RuntimeArtifacts,
    launch_steam: bool,
) -> Result<DirectBootRequest> {
    preferences.validate()?;
    anyhow::ensure!(
        !preferences.vm.developer_ssh || preferences.vm.networking,
        "SSH access needs Internet access turned on. Turn it on in Settings → General, then restart Limen."
    );
    let catalogue = GraphicsCatalogue::from_toml(include_str!(
        "../../../config/graphics-catalogue-product.toml"
    ))?;
    let zink_desktop = validate_desktop_stack(preferences, stack, &catalogue)?;
    let host_lane = limen_core::resolve_session_host_vulkan_lane(&catalogue, preferences, stack)?;
    let memory_bytes = u64::from(preferences.vm.memory_mib)
        .checked_mul(1024 * 1024)
        .context("configured VM memory is too large")?;
    // `discard` hands blocks back to the Mac as Linux frees them; the disk
    // device punches matching holes. Trimming only at boot left Steam's
    // freed update and staging files (4.8 GiB) allocated on an 8 GB Air
    // until Limen paused for space (2026-11-16).
    let mut command_line = format!(
        "console=ttyAMA0 loglevel=3 root=/dev/vda rootfstype=ext4 rootflags=discard rw \
init=/sbin/limen-runtime-init arm64.nosve arm64.nosme \
limen.linux_shell=1 limen.internet={} \
limen.desktop_profile={} limen.graphics_profile={} limen.vulkan_lane={} \
limen.vulkan_lane_qualified={} limen.fex_cache={} limen.cache_key={} limen.control=1",
        u8::from(preferences.vm.networking),
        if zink_desktop {
            "opengl-zink-kosmickrisp"
        } else {
            "opengl-virgl"
        },
        stack.graphics_profile,
        host_lane,
        u8::from(zink_desktop),
        preferences.vm.fex_cache_policy.kernel_value(),
        boot_local_cache_key(preferences, stack)?,
    );
    command_line.push_str(match preferences.display.retina_scale {
        limen_core::RetinaScale::Standard => " limen.desktop_scale=1",
        limen_core::RetinaScale::Retina => " limen.desktop_scale=2",
    });
    if let Some(graphics_mib) = boot_graphics_memory_mib(&preferences.vm) {
        write!(command_line, " limen.graphics_memory_mib={graphics_mib}")?;
    }
    command_line.push_str(
        if preferences.graphics.desktop == limen_core::DesktopProfile::VirglCgl {
            " limen.virgl_host_gl=cgl"
        } else {
            " limen.virgl_host_gl=angle"
        },
    );
    // Unknown `NAME=value` kernel arguments become init's environment and
    // reach every desktop client. Qt 6 on X11 otherwise scales fonts by
    // Xft.dpi on top of QT_SCALE_FACTOR, making Qt windows (the file manager)
    // 4x at the 2x desktop. Runtime 4 sessions predate the guest-side fix in
    // limen-desktop-session, so the host supplies it; 96 is right at 1x too.
    command_line.push_str(" QT_FONT_DPI=96");
    if let Some(mode) = catalogue
        .host_vulkan_lanes
        .get("kosmickrisp")
        .and_then(|lane| lane.pipeline_guest_creation)
    {
        command_line.push_str(" VN_LIMEN_PIPELINE_CREATE=");
        command_line.push_str(mode.environment_value());
    }
    // Renderer-sync fences alone cannot report a deferred host compile error.
    // Keep Venus's logical-device status probe paired with the host futures
    // policy, including games routed to KK from another desktop lane.
    if catalogue
        .host_vulkan_lanes
        .get("kosmickrisp")
        .and_then(|lane| lane.pipeline_futures)
        == Some(true)
    {
        command_line.push_str(" VN_LIMEN_PIPELINE_STATUS=1");
    }
    // Show the Mac's local time on the desktop clock and to games; without
    // TZ the guest uses UTC.
    if let Some(zone) = std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|target| time_zone_name(&target))
    {
        command_line.push_str(" TZ=");
        command_line.push_str(&zone);
    }
    // A directory alone doesn't enable Proton logging. Expose the Mac sink
    // even with Minimal logs, including Steam tools that bypass our wrapper.
    command_line.push_str(" PROTON_LOG_DIR=");
    command_line.push_str(GAME_LOG_DIR);
    if preferences.vm.game_logs == limen_core::GameLogs::Verbose {
        // Keep Proton's normal Wine/translator log without FEX's expensive
        // per-fault debug output. Both pinned launchers recognize -fex and
        // append it to WINEDEBUG without removing the normal Wine channels.
        command_line.push_str(" PROTON_LOG=-fex");
        command_line.push_str(" LIMEN_CRASH_DIAGNOSTICS=1 LIMEN_GAME_LOG_DIR=");
        command_line.push_str(LAUNCHER_LOG_DIR);
    }
    append_api_profiles(&mut command_line, &catalogue, preferences, &host_lane)?;
    append_compatibility_options(
        &mut command_line,
        &resolve_graphics_preferences(&catalogue, preferences, None)?.option_values,
    )?;
    if zink_desktop {
        anyhow::ensure!(
            test_bundle_desktop_backend()?.is_none_or(|desktop| desktop == "labwc"),
            "experimental Zink desktop requires labwc, not the isolated X11 override"
        );
        command_line.push_str(" limen.desktop=labwc limen.labwc_renderer=gles2 limen.require_zink_desktop=1 LIMEN_VENUS_WSI_RENDERABLE_MODIFIERS=1");
    } else if let Some(desktop) = test_bundle_desktop_backend()? {
        command_line.push_str(match desktop.as_str() {
            "labwc" => " limen.desktop=labwc",
            "x11" => " limen.desktop=x11",
            _ => unreachable!("test bundle desktop backend was validated"),
        });
    }
    if launch_steam {
        command_line.push_str(" limen.launch_steam=1");
    }
    if preferences.vm.developer_ssh {
        write!(
            command_line,
            " limen.ssh_port={}",
            crate::developer_access::SSH_PORT
        )?;
    }
    if preferences.vm.developer_console {
        command_line.push_str(" limen.developer_console=1");
    }
    let live_shares = shared_folders_file(&artifacts.disk);
    let shared_folders = served_shared_folders(preferences, &artifacts.disk)?;
    let request = DirectBootRequest {
        kernel: artifacts.kernel,
        initrd: artifacts.initrd,
        disk: Some(artifacts.disk),
        // The controller keeps the control channel open for normal shutdown.
        control: ControlMode::Enabled,
        gpu: true,
        graphics: true,
        display: Some(preferences.display.clone()),
        input: preferences.vm.input,
        network: false,
        internet: preferences.vm.networking,
        local_network: preferences.vm.networking && preferences.vm.local_network,
        ssh_port: preferences
            .vm
            .developer_ssh
            .then_some(crate::developer_access::SSH_PORT),
        console_socket: None,
        audio: preferences.vm.audio,
        clipboard: preferences.vm.clipboard,
        shared_folders,
        shared_folders_file: Some(live_shares),
        command_line,
        memory_bytes,
        cpus: usize::from(preferences.vm.cpus),
        success_marker: "LIMEN_RUNTIME_COMPLETE".to_owned(),
        wait_for_poweroff: true,
        // Home offers Force Stop after its own timeout; the VMM must not
        // end an unanswered shutdown request without that user choice.
        host_owns_force_stop: true,
    };
    request.validate()?;
    // The running guest rereads its per-API routes from here at each launch.
    write_graphics_routes(
        &guest_settings_dir(
            request
                .disk
                .as_deref()
                .context("boot request has no disk")?,
        ),
        &graphics_routes_source(&catalogue, preferences, &host_lane),
    )?;
    Ok(request)
}

/// Check the saved Settings against the selected stack before any disk work.
///
/// # Errors
///
/// Returns the same error a boot request would, in words the player can act on.
pub(crate) fn validate_start_settings(
    preferences: &AppPreferences,
    stack: &GraphicsStack,
) -> Result<()> {
    preferences.validate()?;
    let catalogue = GraphicsCatalogue::from_toml(include_str!(
        "../../../config/graphics-catalogue-product.toml"
    ))?;
    validate_desktop_stack(preferences, stack, &catalogue)?;
    Ok(())
}

pub(crate) fn desktop_route_compatible(
    desktop: limen_core::DesktopProfile,
    stack: &GraphicsStack,
) -> bool {
    if !player_graphics_route(stack) {
        return false;
    }
    // Neptune requires the Zink desktop for reliable presentation.
    if stack.transport == "neptune" {
        return desktop == limen_core::DesktopProfile::ZinkVenusKosmickrisp;
    }
    stack.transport != "virgl"
        || (desktop != limen_core::DesktopProfile::ZinkVenusKosmickrisp
            && (desktop == limen_core::DesktopProfile::VirglCgl) == (stack.host_target == "cgl"))
}

/// CPU renderers remain available to the developer launcher for diagnosis.
/// Player gates are stricter than the developer catalogue's launch contract.
pub(crate) fn player_graphics_route(stack: &GraphicsStack) -> bool {
    stack.host_target != "cpu-diagnostic"
}

pub(crate) fn player_api_route(stack: &GraphicsStack, _api: limen_core::GraphicsApiFamily) -> bool {
    player_graphics_route(stack)
}

/// Working hardware routes stay selectable despite quality/performance defects.
/// The warning also excludes them from automatic replacement/default selection.
#[must_use]
pub fn api_route_warning(api: limen_core::GraphicsApiFamily, id: &str) -> Option<&'static str> {
    match id {
        "dxmt" => Some("Some scenes may render incorrectly."),
        "wined3d-zink-kosmickrisp" if api == limen_core::GraphicsApiFamily::D3d11 => {
            Some("Low performance in recent tests.")
        }
        _ => None,
    }
}

pub(crate) fn desktop_api_route_compatible(
    desktop: limen_core::DesktopProfile,
    api: limen_core::GraphicsApiFamily,
    stack: &GraphicsStack,
) -> bool {
    player_api_route(stack, api)
        && desktop_route_compatible(desktop, stack)
        // 2026-10-24: this ANGLE pairing hung with diagnostic loader tracing.
        // Its normal control passes, but keep it out until the hang is explained.
        && !(desktop == limen_core::DesktopProfile::VirglAngle
            && api == limen_core::GraphicsApiFamily::D3d9
            && stack.id == "wined3d-llvmpipe")
}

pub(crate) fn validate_desktop_stack(
    preferences: &AppPreferences,
    stack: &GraphicsStack,
    catalogue: &GraphicsCatalogue,
) -> Result<bool> {
    anyhow::ensure!(
        preferences.vm.input,
        "Limen needs keyboard and mouse input. Turn on Keyboard and mouse in Settings, then try again."
    );
    anyhow::ensure!(
        preferences.graphics.desktop != limen_core::DesktopProfile::Unselected,
        "Choose Desktop graphics in Settings → Graphics, then start Limen."
    );
    for route in std::iter::once(Ok((None, stack))).chain(
        preferences.graphics.api_stacks.iter().map(|(api, id)| {
            catalogue
                .stacks
                .iter()
                .find(|route| route.id == *id)
                .map(|route| (Some(*api), route))
                .with_context(|| format!("Unknown saved route {id}"))
        }),
    ) {
        let (api, route) = route?;
        anyhow::ensure!(
            player_graphics_route(route),
            "Choose another graphics option in Settings."
        );
        anyhow::ensure!(
            api.map_or_else(
                || desktop_route_compatible(preferences.graphics.desktop, route),
                |api| desktop_api_route_compatible(preferences.graphics.desktop, api, route),
            ),
            "{} doesn’t work with the selected Desktop graphics. Choose another option for either in Settings → Graphics.",
            route.label
        );
    }
    Ok(preferences.graphics.desktop == limen_core::DesktopProfile::ZinkVenusKosmickrisp)
}

/// The guest's per-API route variables, in kernel-parameter order.
const API_ROUTES: [(limen_core::GraphicsApiFamily, &str); 7] = [
    (limen_core::GraphicsApiFamily::Vulkan, "vulkan"),
    (limen_core::GraphicsApiFamily::OpenGl, "opengl"),
    (limen_core::GraphicsApiFamily::D3d8, "d3d8"),
    (limen_core::GraphicsApiFamily::D3d9, "d3d9"),
    (limen_core::GraphicsApiFamily::D3d10, "d3d10"),
    (limen_core::GraphicsApiFamily::D3d11, "d3d11"),
    (limen_core::GraphicsApiFamily::D3d12, "d3d12"),
];

/// Each API's guest graphics profile, or `None` where no route is chosen.
pub(crate) fn api_profiles<'a>(
    catalogue: &'a GraphicsCatalogue,
    preferences: &AppPreferences,
    host_lane: &str,
) -> Vec<(&'static str, Option<&'a GraphicsStack>)> {
    API_ROUTES
        .iter()
        .map(|&(api, name)| {
            // OpenGL programs on the CGL desktop default to Apple's OpenGL.
            let cgl_gl_default = (preferences.graphics.desktop
                == limen_core::DesktopProfile::VirglCgl
                && api == limen_core::GraphicsApiFamily::OpenGl)
                .then_some("virgl-cgl");
            let id = preferences
                .graphics
                .launch_override
                .as_deref()
                .filter(|id| {
                    catalogue.stacks.iter().any(|choice| {
                        choice.id == *id
                            && choice.requirements.api_families.contains(&api)
                            && !choice.api_blockers.contains_key(&api)
                    })
                })
                .or_else(|| preferences.graphics.stack_for_api(api))
                .or(cgl_gl_default)
                .or_else(|| {
                    catalogue
                        .default_api_stacks
                        .get(&api)
                        .map(String::as_str)
                        .filter(|id| {
                            catalogue.stacks.iter().any(|choice| {
                                choice.id == *id
                                    && api_route_warning(api, id).is_none()
                                    && (choice.transport != "venus"
                                        || choice.host_vulkan_lane == host_lane)
                            })
                        })
                });
            let stack = id.and_then(|id| {
                catalogue.stacks.iter().find(|choice| {
                    choice.id == id
                        && choice.launchable
                        && player_api_route(choice, api)
                        && choice.requirements.api_families.contains(&api)
                        && !choice.api_blockers.contains_key(&api)
                })
            });
            (name, stack)
        })
        .collect()
}

#[derive(serde::Serialize)]
pub(crate) struct ApiRouteState {
    pub(crate) state: &'static str,
    pub(crate) requested: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// Preserve the host's route decision, including why an API has no route.
pub(crate) fn api_route_states(
    catalogue: &GraphicsCatalogue,
    preferences: &AppPreferences,
    host_lane: &str,
) -> std::collections::BTreeMap<String, ApiRouteState> {
    API_ROUTES
        .iter()
        .zip(api_profiles(catalogue, preferences, host_lane))
        .map(|(&(api, _), (name, stack))| {
            let route = if let Some(stack) = stack {
                ApiRouteState {
                    state: if preferences.graphics.api_stacks.contains_key(&api)
                        || preferences.graphics.launch_override.as_deref()
                            == Some(stack.id.as_str())
                    {
                        "selected"
                    } else {
                        "inherited"
                    },
                    requested: Some(stack.id.clone()),
                    reason: None,
                }
            } else {
                let requested = preferences
                    .graphics
                    .stack_for_api(api)
                    .or_else(|| catalogue.default_api_stacks.get(&api).map(String::as_str));
                let candidate =
                    requested.and_then(|id| catalogue.stacks.iter().find(|stack| stack.id == id));
                let (state, reason) = if let Some(stack) = candidate {
                    if let Some(reason) = stack.api_blockers.get(&api) {
                        ("unsupported", reason.clone())
                    } else if !stack.requirements.api_families.contains(&api) {
                        (
                            "unsupported",
                            format!("{} has no {api:?} implementation", stack.id),
                        )
                    } else {
                        (
                            "unavailable",
                            stack
                                .unavailable_reason
                                .clone()
                                .unwrap_or_else(|| "No route available in this session".to_owned()),
                        )
                    }
                } else {
                    (
                        "unavailable",
                        requested.map_or_else(
                            || "No route selected and no available API default".to_owned(),
                            |id| format!("Unknown saved route {id}"),
                        ),
                    )
                };
                ApiRouteState {
                    state,
                    requested: requested.map(str::to_owned),
                    reason: Some(reason),
                }
            };
            (
                format!("LIMEN_API_{}_PROFILE", name.to_ascii_uppercase()),
                route,
            )
        })
        .collect()
}

// A game's adapter check can reject an Apple GPU outright. DXVK already
// substitutes a PC identity for D3D9; these ids cover DXGI, so D3D11 and
// D3D12 titles see the same. The guest logs whichever identity it applied.
fn reported_gpu_ids(choice: &str) -> Option<&'static str> {
    match choice {
        "amd-rx-6800" => Some("1002:73bf"),
        "nvidia-rtx-3070" => Some("10de:2484"),
        "intel-arc-a770" => Some("8086:56a0"),
        _ => None,
    }
}

fn append_compatibility_options(
    command_line: &mut String,
    option_values: &std::collections::BTreeMap<String, GraphicsOptionValue>,
) -> Result<()> {
    if let Some(GraphicsOptionValue::Choice(choice)) = option_values.get("reported-gpu")
        && let Some(ids) = reported_gpu_ids(choice)
    {
        write!(command_line, " limen.reported_gpu={ids}")?;
    }
    // Metal has no 64-bit atomics, so VKD3D-Proton settles on shader model
    // 6.5. Reporting 6.6 lets a game past a version check; a shader that
    // really uses those atomics still fails, which is why this is opt-in.
    if matches!(
        option_values.get("d3d12-shader-model-66"),
        Some(GraphicsOptionValue::Boolean(true))
    ) {
        command_line.push_str(" limen.d3d12_shader_model=6_6");
    }
    // VKD3D-Proton's feature-level override sets the caps a level requires
    // whatever the driver reports: 12_1 claims rasterizer ordered views and
    // conservative rasterization tier 1, neither of which KosmicKrisp has.
    // This is a spoof for a game that checks the level, not a capability.
    if let Some(GraphicsOptionValue::Choice(level)) =
        option_values.get("d3d12-claimed-feature-level")
        && claimed_feature_level(level).is_some()
    {
        write!(command_line, " limen.d3d12_feature_level={level}")?;
    }
    Ok(())
}

/// The `VKD3D_FEATURE_LEVEL` words this option is allowed to produce. Anything
/// else, including `actual`, leaves the variable unset.
fn claimed_feature_level(choice: &str) -> Option<&'static str> {
    match choice {
        "12_0" => Some("12_0"),
        "12_1" => Some("12_1"),
        _ => None,
    }
}

fn append_api_profiles(
    command_line: &mut String,
    catalogue: &GraphicsCatalogue,
    preferences: &AppPreferences,
    host_lane: &str,
) -> Result<()> {
    for (name, stack) in api_profiles(catalogue, preferences, host_lane) {
        if let Some(stack) = stack {
            write!(
                command_line,
                " limen.api_profile_{name}={}",
                stack.graphics_profile
            )?;
        }
    }
    Ok(())
}

/// The file in Limen's settings share that hands per-API routes to a running
/// guest. `proton-run` reads it at every launch.
pub const GRAPHICS_ROUTES_FILE: &str = "graphics-routes.env";

/// The Mac folder behind Limen's read-only settings share: next to the disk.
#[must_use]
pub fn guest_settings_dir(disk: &std::path::Path) -> PathBuf {
    disk.with_file_name("guest-settings")
}

/// How a Settings save reached a running guest's graphics routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRoutes {
    /// Programs opened from now on use the saved routes.
    Applied,
    /// The routes didn't change.
    Unchanged,
    /// The saved desktop differs from the running one; restart to apply.
    NeedsRestart,
}

fn graphics_routes_source(
    catalogue: &GraphicsCatalogue,
    preferences: &AppPreferences,
    host_lane: &str,
) -> String {
    let mut source = format!(
        "# Boot binding and legacy launch policy; live changes use graphics-title-routes.json.\n\
# desktop={:?}\n# lane={host_lane}\nLIMEN_VULKAN_LANE={host_lane}\n",
        preferences.graphics.desktop
    );
    for (name, stack) in api_profiles(catalogue, preferences, host_lane) {
        // An explicit empty value denies the API instead of choosing a default.
        let _ = writeln!(
            source,
            "LIMEN_API_{}_PROFILE={}",
            name.to_ascii_uppercase(),
            stack.map_or("", |stack| stack.graphics_profile.as_str())
        );
    }
    source
}

fn write_graphics_routes(dir: &std::path::Path, source: &str) -> Result<()> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("could not create guest settings folder {}", dir.display()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    temporary.write_all(source.as_bytes())?;
    temporary.flush()?;
    // The share is read-only to the guest; make the file readable there.
    temporary
        .as_file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    temporary
        .persist(dir.join(GRAPHICS_ROUTES_FILE))
        .map_err(|error| error.error)?;
    Ok(())
}

/// Read the guest desktop selected by an isolated, signed test bundle.
///
/// The production default and personal disks are unaffected. `LaunchServices`
/// and command-line launches read the same signed Info.plist value.
///
/// # Errors
///
/// Returns an error if the bundle contains a malformed or unsupported value.
pub fn test_bundle_desktop_backend() -> Result<Option<String>> {
    let key = NSString::from_str("LimenTestDesktopBackend");
    let Some(value) = NSBundle::mainBundle().objectForInfoDictionaryKey(&key) else {
        return Ok(None);
    };
    let desktop = value
        .downcast_ref::<NSString>()
        .context("LimenTestDesktopBackend must be a string")?
        .to_string();
    match desktop.as_str() {
        "labwc" | "x11" => Ok(Some(desktop)),
        _ => bail!("unsupported LimenTestDesktopBackend: {desktop}"),
    }
}

/// Return a stable, non-secret namespace for the guest's boot-local FEX
/// diagnostic cache. It includes all saved launch settings and the complete
/// selected stack, so two incompatible requested launches never share a tmpfs
/// cache inside a boot. The guest discards that namespace at shutdown.
/// The preferences that identify a launch. Shared folders change live and
/// game logging says nothing about graphics, so neither alters cache or
/// presentation identity.
fn identity_preferences(preferences: &AppPreferences) -> AppPreferences {
    let mut preferences = preferences.clone();
    preferences.vm.shared_folders.clear();
    preferences.vm.game_logs = limen_core::GameLogs::default();
    preferences.vm.developer_ssh = false;
    preferences.vm.developer_console = false;
    preferences
}

/// Where Proton writes game logs inside Linux when verbose logs are on: the
/// Limen log share, so logs reach the Mac as they are written.
pub const GAME_LOG_DIR: &str = "/mnt/mac/Shared/LimenLogs/proton";
/// Where the guest launcher (`limen-open-exe`) writes its own logs.
pub const LAUNCHER_LOG_DIR: &str = "/mnt/mac/Shared/LimenLogs/launcher";

/// The Mac folder behind the Limen log share: next to the VM's disk.
#[must_use]
pub fn game_logs_dir(disk: &std::path::Path) -> std::path::PathBuf {
    disk.with_file_name("game-logs")
}

/// Launch bookkeeping must never consume the diagnostics quota.
#[must_use]
pub fn guest_control_dir(disk: &std::path::Path) -> PathBuf {
    disk.with_file_name("guest-control")
}

/// The share list a VM serves: the player's folders, Limen's read-only
/// settings share, and a log share for bounded native crash records. Minimal
/// logging disables verbose Wine logs, while crash records remain available.
///
/// # Errors
///
/// Returns an error if the log folder cannot be created.
pub fn served_shared_folders(
    preferences: &AppPreferences,
    disk: &std::path::Path,
) -> Result<Vec<limen_core::SharedFolder>> {
    let mut folders = preferences.vm.shared_folders.clone();
    let settings = guest_settings_dir(disk);
    std::fs::create_dir_all(&settings).with_context(|| {
        format!(
            "could not create guest settings folder {}",
            settings.display()
        )
    })?;
    folders.push(limen_core::SharedFolder {
        name: limen_core::SETTINGS_SHARE.to_owned(),
        path: settings,
        read_only: true,
    });
    let dependencies = disk.with_file_name("dependency-downloads");
    crate::private_storage::private_dir(&dependencies).with_context(|| {
        format!(
            "could not create dependency download cache {}",
            dependencies.display()
        )
    })?;
    folders.push(limen_core::SharedFolder {
        name: limen_core::DEPENDENCIES_SHARE.to_owned(),
        path: dependencies,
        read_only: false,
    });
    let prepared = disk.with_file_name("prepared-shaders");
    crate::private_storage::private_dir(&prepared)?;
    folders.push(limen_core::SharedFolder {
        name: limen_core::PREPARED_SHADERS_SHARE.to_owned(),
        path: prepared,
        read_only: true,
    });
    let logs = game_logs_dir(disk);
    crate::game_crashes::prune_diagnostics(&logs);
    let control = guest_control_dir(disk);
    crate::private_storage::private_dir(&control)?;
    folders.push(limen_core::SharedFolder {
        name: limen_core::CONTROL_SHARE.to_owned(),
        path: control,
        read_only: false,
    });
    // Crash cores and Proton logs can hold account data (SAFE-03).
    crate::private_storage::private_dir(&logs)
        .with_context(|| format!("could not create game log folder {}", logs.display()))?;
    folders.push(limen_core::SharedFolder {
        name: limen_core::GAME_LOGS_SHARE.to_owned(),
        path: logs,
        read_only: false,
    });
    Ok(folders)
}

/// Where a VM's live renderer settings live: next to its disk. Each renderer
/// worker started for a new app reads it (virglrenderer patch 0054).
#[must_use]
pub fn renderer_settings_file(disk: &std::path::Path) -> std::path::PathBuf {
    disk.with_file_name("renderer-settings.env")
}

/// The allow-listed renderer environment for apps started from now on.
#[must_use]
pub fn renderer_settings(
    option_values: &std::collections::BTreeMap<String, GraphicsOptionValue>,
) -> String {
    let debug = matches!(
        option_values.get("graphics-debug"),
        Some(GraphicsOptionValue::Boolean(true))
    );
    format!(
        "MESA_KK_EXPERIMENTAL={}\nVK_LOADER_DEBUG={}\nLIMEN_VIRGL_TRACE={}\n",
        kosmickrisp_experimental(option_values),
        if debug { "error,warn" } else { "" },
        if debug { "1" } else { "" },
    )
}

/// Write the renderer settings that new app workers read. Returns whether
/// the file changed, so Settings can say the change applies to new apps.
///
/// # Errors
///
/// Returns an error when the options can't be resolved or the file written.
pub fn publish_renderer_settings(
    catalogue: &GraphicsCatalogue,
    preferences: &AppPreferences,
    disk: &std::path::Path,
) -> Result<bool> {
    let resolved = resolve_graphics_preferences(catalogue, preferences, None)?;
    let body = renderer_settings(&resolved.option_values);
    let path = renderer_settings_file(disk);
    if std::fs::read_to_string(&path).is_ok_and(|current| current == body) {
        return Ok(false);
    }
    let temporary = path.with_extension("env.partial");
    std::fs::write(&temporary, &body)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    std::fs::rename(&temporary, &path)
        .with_context(|| format!("could not publish {}", path.display()))?;
    Ok(true)
}

/// Where a VM's live share list lives: next to its disk.
#[must_use]
pub fn shared_folders_file(disk: &std::path::Path) -> std::path::PathBuf {
    disk.with_file_name("shared-folders.toml")
}

/// The IANA zone name from a `/etc/localtime` link target, if it is a plain
/// name that is safe on the kernel command line.
fn time_zone_name(target: &std::path::Path) -> Option<String> {
    let target = target.to_str()?;
    let (_, zone) = target.split_once("/zoneinfo/")?;
    (!zone.is_empty()
        && !zone.starts_with('/')
        && !zone.contains("..")
        && zone
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/_+-".contains(&byte)))
    .then(|| zone.to_owned())
}

fn boot_local_cache_key(preferences: &AppPreferences, stack: &GraphicsStack) -> Result<String> {
    let preferences = toml::to_string(&identity_preferences(preferences))
        .context("could not serialize cache identity")?;
    let mut hasher = Sha256::new();
    hasher.update(b"limen-fex-cache-v1\0");
    hasher.update(stack.id.as_bytes());
    hasher.update(b"\0");
    hasher.update(preferences.as_bytes());
    Ok(format!("sha256-{:x}", hasher.finalize()))
}

/// Stable identity for one complete app-requested launch configuration.
///
/// Home and the presentation worker carry this value with every ready frame so
/// a late frame from an older VM/session can never be displayed as though it
/// belonged to the current launch.  The value is intentionally non-secret and
/// contains only a hash of the already saved preferences plus the selected
/// catalogue stack.
///
/// # Errors
/// Returns an error if the typed preferences cannot be serialized for hashing.
pub fn presentation_configuration_identity(
    preferences: &AppPreferences,
    stack: &GraphicsStack,
) -> Result<String> {
    let preferences = toml::to_string(&identity_preferences(preferences))
        .context("could not serialize presentation identity")?;
    let mut hasher = Sha256::new();
    hasher.update(b"limen-presentation-v1\0");
    hasher.update(stack.id.as_bytes());
    hasher.update(b"\0");
    hasher.update(preferences.as_bytes());
    Ok(format!("sha256-{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {

    #[test]
    fn time_zone_name_accepts_only_plain_zone_names() {
        use std::path::Path;
        assert_eq!(
            time_zone_name(Path::new("/var/db/timezone/zoneinfo/America/Los_Angeles")).as_deref(),
            Some("America/Los_Angeles")
        );
        assert_eq!(
            time_zone_name(Path::new("/usr/share/zoneinfo/Etc/GMT+8")).as_deref(),
            Some("Etc/GMT+8")
        );
        assert_eq!(time_zone_name(Path::new("/etc/localtime.custom")), None);
        assert_eq!(
            time_zone_name(Path::new("/zoneinfo/../../etc/passwd")),
            None
        );
        assert_eq!(time_zone_name(Path::new("/zoneinfo/A B")), None);
    }
    #[test]
    fn isolated_cgl_launch_does_not_require_a_vulkan_manifest() {
        let root = tempfile::tempdir().unwrap();
        let resources =
            complete_bundle_resources(&root.path().join("Limen.app/Contents/MacOS/Limen"));
        let mut environment = std::collections::BTreeMap::new();
        super::configure_test_icd(&resources, &mut environment, true).unwrap();
        assert!(!environment.contains_key(std::ffi::OsStr::new("VK_DRIVER_FILES")));
        assert!(super::configure_test_icd(&resources, &mut environment, false).is_err());
    }
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn steam_title_ids_are_canonical_nonzero_app_ids() {
        assert_eq!(super::steam_app_id("steam-480").unwrap(), 480);
        assert_eq!(super::steam_app_id("steam-4294967295").unwrap(), u32::MAX);
        for invalid in [
            "steam-0",
            "steam-0480",
            "steam-+480",
            "steam-4294967296",
            "steam-480 x",
            "game-480",
        ] {
            assert!(
                super::steam_app_id(invalid).is_err(),
                "accepted {invalid:?}"
            );
        }
    }
    use super::*;
    use limen_core::GraphicsCatalogue;

    #[test]
    fn renderer_settings_follow_live_options_and_publish_only_changes() {
        let mut values = BTreeMap::new();
        assert_eq!(
            renderer_settings(&values),
            "MESA_KK_EXPERIMENTAL=custom_border\nVK_LOADER_DEBUG=\nLIMEN_VIRGL_TRACE=\n"
        );
        values.insert(
            "d3d12-feature-level-12".to_owned(),
            GraphicsOptionValue::Boolean(true),
        );
        values.insert(
            "graphics-debug".to_owned(),
            GraphicsOptionValue::Boolean(true),
        );
        assert_eq!(
            renderer_settings(&values),
            "MESA_KK_EXPERIMENTAL=custom_border,sparse_non_resident_strict\nVK_LOADER_DEBUG=error,warn\nLIMEN_VIRGL_TRACE=1\n"
        );
        let root = tempfile::tempdir().unwrap();
        let disk = root.path().join("runtime.ext4");
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let preferences = AppPreferences::default();
        assert!(publish_renderer_settings(&catalogue, &preferences, &disk).unwrap());
        assert!(!publish_renderer_settings(&catalogue, &preferences, &disk).unwrap());
        assert!(
            std::fs::read_to_string(renderer_settings_file(&disk))
                .unwrap()
                .contains("sparse_non_resident_strict")
        );
    }

    #[test]
    fn launch_command_drops_inherited_shader_dumps_and_keeps_explicit_capture() {
        let mut plan = VmLaunchPlan {
            executable: PathBuf::from("/unused/limen-vmm"),
            arguments: vec![],
            environment: BTreeMap::new(),
        };
        let command = plan.command();
        let environment: BTreeMap<_, _> = command.get_envs().collect();
        let key = std::ffi::OsStr::new("LIMEN_KK_MSC_DUMP_DIR");
        // The environment is cleared, so only allowlisted keys are set.
        assert!(!environment.contains_key(key));
        assert!(environment.keys().all(|name| {
            *name == "PATH"
                || limen_host_tools::env::INHERITED
                    .iter()
                    .chain(limen_host_tools::env::VMM_DIAGNOSTICS)
                    .any(|allowed| name == allowed)
        }));

        plan.environment
            .insert(key.into(), OsString::from("/diagnostic/dumps"));
        let diagnostic = plan.command();
        let environment: BTreeMap<_, _> = diagnostic.get_envs().collect();
        assert_eq!(
            environment.get(key),
            Some(&Some(std::ffi::OsStr::new("/diagnostic/dumps")))
        );
    }

    #[test]
    fn api_defaults_are_scoped_to_the_session_driver() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let preferences = AppPreferences::default();
        let mut command_line = String::new();
        append_api_profiles(&mut command_line, &catalogue, &preferences, "kosmickrisp").unwrap();
        assert!(command_line.contains("limen.api_profile_opengl=wined3d-zink-kosmickrisp"));
        assert!(!command_line.contains("limen.api_profile_d3d11="));
        command_line.clear();
        append_api_profiles(&mut command_line, &catalogue, &preferences, "moltenvk").unwrap();
        assert!(command_line.contains("limen.api_profile_d3d11=dxvk-moltenvk"));
        assert!(!command_line.contains("limen.api_profile_opengl="));
    }

    #[test]
    fn compatibility_options_reach_the_guest_only_when_chosen() {
        let mut option_values = std::collections::BTreeMap::new();
        let mut command_line = String::new();
        append_compatibility_options(&mut command_line, &option_values).unwrap();
        assert!(command_line.is_empty());

        // The real adapter is the default and must add nothing to a launch.
        option_values.insert(
            "reported-gpu".to_owned(),
            GraphicsOptionValue::Choice("actual".to_owned()),
        );
        append_compatibility_options(&mut command_line, &option_values).unwrap();
        assert!(command_line.is_empty());

        option_values.insert(
            "reported-gpu".to_owned(),
            GraphicsOptionValue::Choice("amd-rx-6800".to_owned()),
        );
        option_values.insert(
            "d3d12-shader-model-66".to_owned(),
            GraphicsOptionValue::Boolean(true),
        );
        append_compatibility_options(&mut command_line, &option_values).unwrap();
        assert_eq!(
            command_line,
            " limen.reported_gpu=1002:73bf limen.d3d12_shader_model=6_6"
        );
        // A claimed level is a separate opt-in; the real level adds nothing.
        option_values.insert(
            "d3d12-claimed-feature-level".to_owned(),
            GraphicsOptionValue::Choice("actual".to_owned()),
        );
        command_line.clear();
        append_compatibility_options(&mut command_line, &option_values).unwrap();
        assert_eq!(
            command_line,
            " limen.reported_gpu=1002:73bf limen.d3d12_shader_model=6_6"
        );

        option_values.insert(
            "d3d12-claimed-feature-level".to_owned(),
            GraphicsOptionValue::Choice("12_1".to_owned()),
        );
        command_line.clear();
        append_compatibility_options(&mut command_line, &option_values).unwrap();
        assert_eq!(
            command_line,
            concat!(
                " limen.reported_gpu=1002:73bf",
                " limen.d3d12_shader_model=6_6",
                " limen.d3d12_feature_level=12_1",
            )
        );

        // Each identity is catalogue vocabulary, never free text from a UI.
        assert_eq!(reported_gpu_ids("nvidia-rtx-3070"), Some("10de:2484"));
        assert_eq!(reported_gpu_ids("intel-arc-a770"), Some("8086:56a0"));
        assert_eq!(reported_gpu_ids("actual"), None);
        assert_eq!(reported_gpu_ids("rm -rf"), None);
        assert_eq!(claimed_feature_level("12_0"), Some("12_0"));
        assert_eq!(claimed_feature_level("actual"), None);
        assert_eq!(claimed_feature_level("12_2"), None);
    }

    #[test]
    fn fresh_preferences_cannot_silently_start_a_virgl_desktop() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let error = build_direct_boot_request(
            &AppPreferences::default(),
            &catalogue.stacks[0],
            RuntimeArtifacts {
                kernel: "/missing/Image".into(),
                initrd: "/missing/initrd".into(),
                disk: "/missing/disk".into(),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("Choose Desktop graphics"));
    }

    #[test]
    fn experimental_title_override_launches_without_rewriting_api_defaults() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "dxvk-moltenvk".to_owned(),
        );
        preferences.graphics.launch_override = Some("dxmt".to_owned());
        let mut command_line = String::new();
        append_api_profiles(&mut command_line, &catalogue, &preferences, "moltenvk").unwrap();
        assert!(command_line.contains("limen.api_profile_d3d11=dxmt"));
        // The restored route still has no D3D10 transport.
        assert!(!command_line.contains("limen.api_profile_d3d10="));
        assert_eq!(
            preferences
                .graphics
                .stack_for_api(limen_core::GraphicsApiFamily::D3d11),
            Some("dxvk-moltenvk")
        );
        assert!(
            !toml::to_string(&preferences)
                .unwrap()
                .contains("launch_override")
        );
    }
    use tempfile::tempdir;

    fn preferences_with_legacy_desktop() -> AppPreferences {
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::VirglAngle;
        preferences
    }

    #[test]
    fn zink_desktop_boot_selects_labwc_and_one_kosmickrisp_lane() {
        let directory = tempdir().unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("Image"),
            initrd: directory.path().join("initrd"),
            disk: directory.path().join("runtime.ext4"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        preferences
            .graphics
            .api_stacks
            .insert(limen_core::GraphicsApiFamily::D3d11, stack.id.clone());
        let request =
            build_direct_boot_request_with_steam(&preferences, stack, artifacts, true).unwrap();
        let arguments: Vec<_> = request.command_line.split_whitespace().collect();
        for expected in [
            "limen.desktop_profile=opengl-zink-kosmickrisp",
            "limen.desktop=labwc",
            "limen.labwc_renderer=gles2",
            "limen.vulkan_lane=kosmickrisp",
            "limen.vulkan_lane_qualified=1",
            "limen.require_zink_desktop=1",
            "LIMEN_VENUS_WSI_RENDERABLE_MODIFIERS=1",
            "limen.launch_steam=1",
        ] {
            assert!(arguments.contains(&expected), "missing {expected}");
        }
        assert!(!arguments.contains(&"limen.desktop_profile=opengl-virgl"));
        let resources =
            complete_bundle_resources(&directory.path().join("Limen.app/Contents/MacOS/Limen"));
        let plan = build_bundle_launch_plan(&resources, &preferences, stack, &request).unwrap();
        assert_eq!(
            plan.environment
                .get(std::ffi::OsStr::new("LIMEN_DESKTOP_CONTEXT_NAMES")),
            Some(&OsString::from("labwc"))
        );
    }

    #[test]
    fn boot_routes_bind_the_desktop_and_use_a_read_only_settings_share() {
        let directory = tempdir().unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("Image"),
            initrd: directory.path().join("initrd"),
            disk: directory.path().join("runtime.ext4"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let disk = artifacts.disk.clone();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        let request =
            build_direct_boot_request_with_steam(&preferences, stack, artifacts, false).unwrap();
        let routes = guest_settings_dir(&disk).join(GRAPHICS_ROUTES_FILE);
        let booted = std::fs::read_to_string(&routes).unwrap();
        assert!(booted.contains("# desktop=ZinkVenusKosmickrisp\n# lane=kosmickrisp\n"));
        assert!(booted.contains("\nLIMEN_VULKAN_LANE=kosmickrisp\n"));
        // The file matches the boot parameters: D3D11 follows the lane's DXVK.
        assert!(booted.contains("LIMEN_API_OPENGL_PROFILE=wined3d-zink-kosmickrisp\n"));
        assert!(booted.contains("LIMEN_API_D3D11_PROFILE=\n"));
        // The guest sees it through a read-only Limen share.
        assert!(
            request
                .shared_folders
                .iter()
                .any(|folder| folder.name == limen_core::SETTINGS_SHARE
                    && folder.read_only
                    && folder.path == guest_settings_dir(&disk))
        );
    }

    #[test]
    fn zink_desktop_accepts_an_explicit_moltenvk_launch_on_its_own_lane() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-moltenvk")
            .unwrap();
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        let directory = tempdir().unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("unused"),
            initrd: directory.path().join("unused"),
            disk: directory.path().join("unused"),
        };
        // the desktop stays on KosmicKrisp and the game's
        // own process names MoltenVK, so the lanes no longer conflict. The
        // fake artifacts fail later, at the kernel read.
        let error = build_direct_boot_request(&preferences, stack, artifacts).unwrap_err();
        assert!(
            !error.to_string().contains("choose one driver"),
            "{error:#}"
        );
        assert!(error.to_string().contains("kernel"), "{error:#}");
    }

    #[test]
    fn vulkan_choice_routes_vulkan_programs_without_moving_the_session_driver() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let d3d11 = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::VirglAngle;
        preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::Vulkan,
            "venus-moltenvk".to_owned(),
        );
        preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "dxvk-kosmickrisp".to_owned(),
        );

        let lane =
            limen_core::resolve_session_host_vulkan_lane(&catalogue, &preferences, d3d11).unwrap();
        assert_eq!(lane, "kosmickrisp");
        let profiles = api_profiles(&catalogue, &preferences, &lane);
        let profile = |name: &str| {
            profiles
                .iter()
                .find(|(api, _)| *api == name)
                .and_then(|(_, stack)| stack.map(|stack| stack.graphics_profile.as_str()))
        };
        assert_eq!(profile("vulkan"), Some("venus-moltenvk"));
        assert_eq!(profile("d3d11"), Some("dxvk-kosmickrisp"));
    }

    #[test]
    fn start_settings_check_reports_an_unselected_desktop() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::Unselected;

        let error = validate_start_settings(&preferences, stack).unwrap_err();

        assert!(
            error.to_string().contains("Settings → Graphics"),
            "{error:#}"
        );
    }

    #[test]
    fn zink_desktop_rejects_an_explicit_virgl_api_selection() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        preferences
            .graphics
            .api_stacks
            .insert(limen_core::GraphicsApiFamily::OpenGl, "wined3d-gl".into());

        let error = validate_desktop_stack(&preferences, stack, &catalogue).unwrap_err();

        assert!(
            error.to_string().contains(
                "WineD3D / VirGL / ANGLE doesn’t work with the selected Desktop graphics"
            ),
            "{error:#}"
        );
        assert_eq!(
            preferences
                .graphics
                .stack_for_api(limen_core::GraphicsApiFamily::OpenGl),
            Some("wined3d-gl")
        );
    }

    fn desktop_component_manifest(names: &[&str]) -> String {
        let component = limen_core::RuntimeComponent {
            version: "test".into(),
            source_repository: "https://example.com/mesa".into(),
            source_revision: "test-revision".into(),
            patches: Vec::new(),
            artifacts: names
                .iter()
                .map(|name| limen_core::RuntimeArtifact {
                    path: format!("/opt/limen/zink/lib/aarch64-linux-gnu/{name}").into(),
                    sha256: "0".repeat(64),
                })
                .collect(),
        };
        toml::to_string(&limen_core::RuntimeManifest {
            schema_version: 1,
            id: "desktop-test".into(),
            components: BTreeMap::from([("zink-desktop".into(), component)]),
            backends: BTreeMap::new(),
        })
        .unwrap()
    }

    #[test]
    fn zink_desktop_rejects_an_older_guest_manifest_before_boot() {
        let source = "schema_version = 1\nid = 'older-runtime'\n";

        let error = validate_zink_desktop_manifest(source).unwrap_err();

        assert!(error.to_string().contains("Zink desktop isn’t available"));
    }

    #[test]
    fn zink_desktop_rejects_a_partial_desktop_component() {
        let source = desktop_component_manifest(&["libEGL.so.1"]);

        assert!(validate_zink_desktop_manifest(&source).is_err());
    }

    #[test]
    fn zink_desktop_accepts_the_complete_desktop_component() {
        let source = desktop_component_manifest(&[
            "libEGL.so.1",
            "libgbm.so.1",
            "libGLESv2.so.2",
            "gbm/dri_gbm.so",
        ]);

        validate_zink_desktop_manifest(&source).unwrap();
    }

    #[test]
    fn graphics_memory_reaches_the_guest_and_never_exceeds_what_fits() {
        let host = crate::settings_resources::HostResources::detect().unwrap();
        let mut vm = limen_core::VmPreferences {
            memory_mib: 4096,
            ..Default::default()
        };
        assert_eq!(
            boot_graphics_memory_mib(&vm),
            Some(host.automatic_graphics_memory_mib(4096))
        );
        vm.graphics_memory_mib = 1024;
        assert_eq!(boot_graphics_memory_mib(&vm), Some(1024));
        // The boot request carries it to the guest kernel.
        let directory = tempdir().unwrap();
        let base = valid_request(directory.path());
        let artifacts = RuntimeArtifacts {
            kernel: base.kernel,
            initrd: base.initrd,
            disk: base.disk.unwrap(),
        };
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences.vm.graphics_memory_mib = 1024;
        let request =
            build_direct_boot_request(&preferences, catalogue.stacks.first().unwrap(), artifacts)
                .unwrap();
        assert!(
            request
                .command_line
                .split_whitespace()
                .any(|argument| argument == "limen.graphics_memory_mib=1024")
        );
        // A size chosen on a larger Mac is reduced to what fits here.
        vm.graphics_memory_mib = limen_core::MAX_GRAPHICS_MEMORY_MIB;
        assert_eq!(
            boot_graphics_memory_mib(&vm),
            Some(host.graphics_memory_limit_mib(4096))
        );
    }

    #[test]
    fn app_preferences_become_one_validated_direct_vmm_request() {
        let directory = tempdir().unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("Image"),
            initrd: directory.path().join("initrd"),
            disk: directory.path().join("runtime.ext4"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue.stacks.first().unwrap();
        let artifacts_for_quiet = artifacts.clone();
        let request =
            build_direct_boot_request(&preferences_with_legacy_desktop(), stack, artifacts)
                .unwrap();
        assert_eq!(
            request.display,
            Some(preferences_with_legacy_desktop().display)
        );
        assert!(
            request
                .command_line
                .contains("limen.graphics_profile=dxvk-moltenvk")
        );
        assert!(request.command_line.contains("limen.fex_cache=disabled"));
        assert!(
            request
                .command_line
                .contains("limen.desktop_profile=opengl-virgl")
        );
        assert!(request.command_line.contains("limen.cache_key=sha256-"));
        assert!(request.command_line.contains("limen.control=1"));
        assert!(request.command_line.contains(" QT_FONT_DPI=96"));
        assert!(
            request
                .command_line
                .contains(" VN_LIMEN_PIPELINE_CREATE=tracked")
        );
        assert!(request.command_line.contains(" VN_LIMEN_PIPELINE_STATUS=1"));
        // Minimal logs are the default; the Mac log sink is still exposed.
        assert!(!request.command_line.contains(" PROTON_LOG="));
        assert!(!request.command_line.contains(" LIMEN_CRASH_DIAGNOSTICS=1"));
        assert!(
            request
                .command_line
                .contains(" PROTON_LOG_DIR=/mnt/mac/Shared/LimenLogs/proton")
        );
        let mut verbose = preferences_with_legacy_desktop();
        verbose.vm.game_logs = limen_core::GameLogs::Verbose;
        let verbose_request =
            build_direct_boot_request(&verbose, stack, artifacts_for_quiet).unwrap();
        assert!(verbose_request.command_line.contains(" PROTON_LOG=-fex"));
        assert!(
            verbose_request
                .command_line
                .contains(" LIMEN_CRASH_DIAGNOSTICS=1")
        );
        let crash_logs = request
            .shared_folders
            .iter()
            .find(|folder| folder.name == limen_core::GAME_LOGS_SHARE)
            .unwrap();
        assert!(crash_logs.path.is_dir() && !crash_logs.read_only);
        assert_eq!(request.control, ControlMode::Enabled);
        let arguments = direct_vmm_arguments(&request);
        assert!(arguments.contains(&OsString::from("--control")));
        assert!(arguments.contains(&OsString::from("--keep-control-session")));
        assert!(arguments.contains(&OsString::from("--host-owns-force-stop")));
        assert!(arguments.contains(&OsString::from("--clipboard")));
        assert!(arguments.contains(&OsString::from("off")));
        // Local-network access is off unless the player turns it on.
        assert!(!request.local_network);
        assert!(!arguments.contains(&OsString::from("--local-network")));
        // Dependency downloads are always shared, even with game logs off.
        let share = arguments.iter().position(|a| a == "--share").unwrap();
        assert!(
            arguments[share + 1]
                .to_string_lossy()
                .starts_with("LimenDependencies=")
        );
        assert_eq!(arguments.iter().filter(|a| *a == "--share").count(), 3);
        assert!(
            arguments
                .iter()
                .any(|a| a.to_string_lossy().starts_with("LimenLogs="))
        );
        let dependencies = request
            .shared_folders
            .iter()
            .find(|folder| folder.name == limen_core::DEPENDENCIES_SHARE)
            .unwrap();
        assert!(dependencies.path.is_dir());
        assert!(!dependencies.read_only);
        assert!(request.shared_folders[0].path.is_dir());
        assert!(
            request
                .command_line
                .contains("PROTON_LOG_DIR=/mnt/mac/Shared/LimenLogs/proton")
        );
    }

    #[test]
    fn developer_access_is_opt_in_and_arguments_have_no_bind_address() {
        let directory = tempdir().unwrap();
        let mut request = valid_request(directory.path());
        let off = direct_vmm_arguments(&request);
        assert!(
            !off.iter()
                .any(|arg| arg == "--ssh-port" || arg == "--console-socket")
        );
        request.ssh_port = Some(crate::developer_access::SSH_PORT);
        request.console_socket = Some(directory.path().join("console.sock"));
        let arguments = direct_vmm_arguments(&request);
        let port = crate::developer_access::SSH_PORT.to_string();
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair[0] == "--ssh-port" && pair[1] == port.as_str())
        );
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair[0] == "--console-socket"
                    && pair[1] == directory.path().join("console.sock"))
        );
        assert!(!arguments.iter().any(|arg| arg == "0.0.0.0"));
        request.internet = false;
        assert!(
            request
                .validate()
                .unwrap_err()
                .to_string()
                .contains("SSH requires")
        );
        request.internet = true;
        request.ssh_port = Some(0);
        assert!(request.validate().is_err());
        request.ssh_port = None;
        request.internet = false;
        request.local_network = true;
        assert!(
            request
                .validate()
                .unwrap_err()
                .to_string()
                .contains("local-network access requires Internet NAT")
        );
    }

    #[test]
    fn local_network_access_reaches_the_vmm_only_with_networking() {
        let directory = tempdir().unwrap();
        let base = valid_request(directory.path());
        let artifacts = RuntimeArtifacts {
            kernel: base.kernel,
            initrd: base.initrd,
            disk: base.disk.unwrap(),
        };
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue.stacks.first().unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences.vm.local_network = true;
        let request = build_direct_boot_request(&preferences, stack, artifacts.clone()).unwrap();
        assert!(request.local_network);
        assert!(direct_vmm_arguments(&request).contains(&OsString::from("--local-network")));
        preferences.vm.networking = false;
        let request = build_direct_boot_request(&preferences, stack, artifacts).unwrap();
        assert!(!request.local_network);
        assert!(!direct_vmm_arguments(&request).contains(&OsString::from("--local-network")));
    }

    #[test]
    fn developer_settings_reach_the_guest_boot_snapshot() {
        let directory = tempdir().unwrap();
        let base = valid_request(directory.path());
        let artifacts = RuntimeArtifacts {
            kernel: base.kernel,
            initrd: base.initrd,
            disk: base.disk.unwrap(),
        };
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences.vm.developer_ssh = true;
        preferences.vm.developer_console = true;
        let request = build_direct_boot_request(
            &preferences,
            catalogue.stacks.first().unwrap(),
            artifacts.clone(),
        )
        .unwrap();
        assert_eq!(request.ssh_port, Some(crate::developer_access::SSH_PORT));
        assert!(request.command_line.contains(&format!(
            "limen.ssh_port={}",
            crate::developer_access::SSH_PORT
        )));
        assert!(request.command_line.contains("limen.developer_console=1"));
        preferences.vm.networking = false;
        assert!(
            build_direct_boot_request(&preferences, catalogue.stacks.first().unwrap(), artifacts)
                .unwrap_err()
                .to_string()
                .contains("Internet access turned on")
        );
    }

    #[test]
    fn shared_folders_become_vmm_share_arguments_and_must_exist() {
        let directory = tempdir().unwrap();
        let games = directory.path().join("Games Folder");
        std::fs::create_dir(&games).unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("kernel"),
            initrd: directory.path().join("initrd"),
            disk: directory.path().join("disk"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue.stacks.first().unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences.vm.shared_folders = vec![
            limen_core::SharedFolder {
                name: "games".to_owned(),
                path: games.clone(),
                read_only: false,
            },
            limen_core::SharedFolder {
                name: "media".to_owned(),
                path: directory.path().to_owned(),
                read_only: true,
            },
        ];
        let request = build_direct_boot_request(&preferences, stack, artifacts.clone()).unwrap();
        let arguments = direct_vmm_arguments(&request);
        let mut games_argument = OsString::from("games=");
        games_argument.push(&games);
        let share = arguments.iter().position(|a| a == "--share").unwrap();
        assert_eq!(arguments[share + 1], games_argument);
        let read_only = arguments
            .iter()
            .position(|a| a == "--share-read-only")
            .unwrap();
        assert!(
            arguments[read_only + 1]
                .to_string_lossy()
                .starts_with("media=")
        );

        std::fs::remove_dir(&games).unwrap();
        let error = build_direct_boot_request(&preferences, stack, artifacts).unwrap_err();
        assert!(format!("{error:#}").contains("shared folder \"games\""));
    }

    #[test]
    fn title_session_requests_steam_without_accepting_a_raw_guest_command() {
        let directory = tempdir().unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("Image"),
            initrd: directory.path().join("initrd"),
            disk: directory.path().join("runtime.ext4"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let request = build_direct_boot_request_with_steam(
            &preferences_with_legacy_desktop(),
            catalogue.stacks.first().unwrap(),
            artifacts,
            true,
        )
        .unwrap();
        assert!(request.command_line.contains("limen.launch_steam=1"));
    }

    #[test]
    fn bounded_fex_cache_gets_a_stable_isolated_launch_namespace() {
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue.stacks.first().unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences.vm.fex_cache_policy = limen_core::FexCachePolicy::EphemeralBounded;
        let first = boot_local_cache_key(&preferences, stack).unwrap();
        let second = boot_local_cache_key(&preferences, stack).unwrap();
        preferences.display.width = 1920;
        let changed_display = boot_local_cache_key(&preferences, stack).unwrap();
        assert_eq!(first, second);
        assert_ne!(first, changed_display);
        assert!(first.starts_with("sha256-"));
    }

    #[test]
    fn fex_cache_policy_is_consumed_by_launch_and_identity() {
        let directory = tempdir().unwrap();
        let artifacts = RuntimeArtifacts {
            kernel: directory.path().join("Image"),
            initrd: directory.path().join("initrd"),
            disk: directory.path().join("runtime.ext4"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue.stacks.first().unwrap();
        let disabled = preferences_with_legacy_desktop();
        let mut bounded = disabled.clone();
        bounded.vm.fex_cache_policy = limen_core::FexCachePolicy::EphemeralBounded;

        let disabled_request =
            build_direct_boot_request(&disabled, stack, artifacts.clone()).unwrap();
        let bounded_request = build_direct_boot_request(&bounded, stack, artifacts).unwrap();
        assert!(
            disabled_request
                .command_line
                .contains("limen.fex_cache=disabled")
        );
        assert!(
            bounded_request
                .command_line
                .contains("limen.fex_cache=ephemeral-bounded")
        );
        assert_ne!(
            boot_local_cache_key(&disabled, stack).unwrap(),
            boot_local_cache_key(&bounded, stack).unwrap()
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Complete bundle/runtime boundary fixture is intentionally explicit.
    fn bundle_resources_and_disk_store_produce_one_safe_launch_request() {
        let directory = tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let contents = executable.parent().unwrap().parent().unwrap();
        for (path, bytes) in [
            (
                contents.join("Resources/config/graphics-catalogue.toml"),
                include_str!("../../../config/graphics-catalogue-product.toml").as_bytes(),
            ),
            (
                contents.join("Resources/config/runtime-requirement.json"),
                b"runtime-requirement".as_slice(),
            ),
            (
                contents.join("Resources/ext4-tools/bin/e2fsck"),
                b"e2fsck".as_slice(),
            ),
            (contents.join("MacOS/limen-vmm"), b"vmm".as_slice()),
            (
                contents.join("XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service"),
                b"xpc-service".as_slice(),
            ),
            (
                contents.join("MacOS/virgl_render_server"),
                b"render-server".as_slice(),
            ),
            (
                contents.join("Frameworks/libMoltenVK.dylib"),
                b"moltenvk".as_slice(),
            ),
            (
                contents.join("Frameworks/libvulkan_kosmickrisp.dylib"),
                b"kosmickrisp".as_slice(),
            ),
            (
                contents.join("Frameworks/libvulkan.1.dylib"),
                b"vulkan-loader".as_slice(),
            ),
            (
                contents.join("Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json"),
                b"{\"ICD\":{\"library_path\":\"../../../Frameworks/libvulkan_kosmickrisp.dylib\"}}"
                    .as_slice(),
            ),
            (
                contents.join("Frameworks/libdxmt-native.dylib"),
                b"dxmt".as_slice(),
            ),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let runtime_root = directory.path().join("runtime/test-1");
        std::fs::create_dir_all(runtime_root.join("kernel")).unwrap();
        std::fs::create_dir_all(runtime_root.join("initrd")).unwrap();
        std::fs::write(runtime_root.join("kernel/Image"), b"kernel").unwrap();
        std::fs::write(runtime_root.join("initrd/initramfs-limen"), b"initrd").unwrap();
        let seed_directory = tempdir().unwrap();
        std::fs::write(
            seed_directory.path().join("runtime-root.ext4"),
            vec![0_u8; 512],
        )
        .unwrap();
        let seed_archive = runtime_root.join("guest-seed/runtime-root.ext4.tar.zst");
        std::fs::create_dir_all(seed_archive.parent().unwrap()).unwrap();
        assert!(
            std::process::Command::new("/usr/bin/tar")
                .arg("-C")
                .arg(seed_directory.path())
                .arg("-czf")
                .arg(&seed_archive)
                .arg("runtime-root.ext4")
                .status()
                .unwrap()
                .success()
        );
        let runtime = RuntimeResources::from_test_root(runtime_root, "test-1");
        let resources = BundleResources::from_executable(&executable).unwrap();
        let disks = DiskStore::new(directory.path().join("Application Support")).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let prepared = prepare_default_direct_boot(
            &resources,
            &runtime,
            &disks,
            &preferences_with_legacy_desktop(),
            catalogue.stacks.first().unwrap(),
        )
        .unwrap();
        assert!(matches!(prepared.disk, PreparedDisk::Created(_)));
        assert_eq!(prepared.request.disk, Some(disks.default_disk_path()));
        assert_eq!(prepared.request.initrd, runtime.initrd());
        assert_eq!(prepared.launch.executable, resources.vmm());
        assert_eq!(
            prepared
                .launch
                .environment
                .get(&OsString::from("VIRGL_VULKAN_LIBRARY")),
            Some(&resources.moltenvk_library().into_os_string())
        );
        let before = std::fs::read(disks.default_disk_path()).unwrap();
        assert!(
            prepare_title_direct_boot(
                &resources,
                &runtime,
                &disks,
                &preferences_with_legacy_desktop(),
                catalogue.stacks.first().unwrap(),
                "steam-480",
            )
            .is_err()
        );
        // This launch-plan fixture contains a small fake disk, not ext4.
        // Supply the offline inspector's exact helper bytes after checking
        // that missing inspection support refuses the launch.
        let helper = directory.path().join("title-helper");
        std::fs::write(
            &helper,
            include_bytes!("../../../guest/runtime/limen-steam-autostart"),
        )
        .unwrap();
        std::fs::create_dir_all(resources.debugfs().parent().unwrap()).unwrap();
        // The bounded reader asks `stat` before `cat`, so answer both the way
        // debugfs 1.47 does for a regular file of the helper's size.
        let size = include_bytes!("../../../guest/runtime/limen-steam-autostart").len();
        std::fs::write(
            resources.debugfs(),
            format!(
                "#!/bin/sh\ncase \"$2\" in\nstat*) printf 'Inode: 14   Type: regular    Mode:  0755   Flags: 0x80000\\nUser:     0   Group:     0   Project:     0   Size: {size}\\nLinks: 1   Blockcount: 8\\n' ;;\n*) exec /bin/cat '{}' ;;\nesac\n",
                helper.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(resources.debugfs(), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let title = prepare_title_direct_boot(
            &resources,
            &runtime,
            &disks,
            &preferences_with_legacy_desktop(),
            catalogue.stacks.first().unwrap(),
            "steam-480",
        )
        .unwrap();
        assert!(matches!(title.disk, PreparedDisk::Existing(_)));
        assert_eq!(std::fs::read(disks.default_disk_path()).unwrap(), before);
        assert!(
            title
                .request
                .command_line
                .contains("limen.launch_steam=1 limen.steam_app_id=480")
        );
        assert!(title.launch.arguments.iter().any(|argument| {
            argument
                .to_string_lossy()
                .contains("limen.steam_app_id=480")
        }));
    }

    #[test]
    fn kosmickrisp_stack_isolated_to_its_child_vmm_environment() {
        let directory = tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let resources = complete_bundle_resources(&executable);
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|candidate| candidate.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        let api_stacks = &mut preferences.graphics.api_stacks;
        api_stacks.insert(limen_core::GraphicsApiFamily::D3d11, stack.id.clone());
        let request = valid_request(directory.path());
        let plan = build_bundle_launch_plan(&resources, &preferences, stack, &request).unwrap();

        for (key, value) in [
            ("LIMEN_KK_SHADER_COMPILER", "msc"),
            ("LIMEN_KK_MSC_WORKERS", "0"),
            ("LIMEN_KK_MSC_LEAN", "1"),
            ("LIMEN_KK_MAXIMIZE_COMPILATION", "1"),
            ("LIMEN_KK_COMPILE_QOS", "1"),
            ("LIMEN_KK_MSC_OBSERVED", "1"),
            ("LIMEN_KK_METAL_ASYNC", "1"),
            ("LIMEN_KK_METAL_INFLIGHT", "0"),
            ("LIMEN_KK_METAL_CAPTURE", "1"),
            ("LIMEN_KK_FLEXIBLE_PIPELINES", "0"),
            ("LIMEN_KK_MSC_WARM_WORKERS", "1"),
            ("LIMEN_KK_MSC_PRUNE", "1"),
            ("LIMEN_KK_PIPELINE_FUTURES", "1"),
            ("LIMEN_KK_PIPELINE_THREADS", "0"),
            ("LIMEN_KK_PIPELINE_PROMOTE", "1"),
            ("LIMEN_KK_PIPELINE_DEDUPE", "1"),
            ("VN_LIMEN_PIPELINE_CREATE", "tracked"),
        ] {
            assert_eq!(
                plan.environment.get(&OsString::from(key)),
                Some(&OsString::from(value))
            );
        }
        assert_eq!(
            plan.environment
                .get(&OsString::from("VIRGL_VULKAN_LIBRARY")),
            Some(&resources.kosmickrisp_loader().into_os_string())
        );
        assert_eq!(
            plan.environment.get(&OsString::from("VK_DRIVER_FILES")),
            Some(&resources.kosmickrisp_icd_manifest().into_os_string())
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("MESA_KK_EXPERIMENTAL")),
            Some(&OsString::from("custom_border,sparse_non_resident_strict"))
        );
        preferences.graphics.option_values.insert(
            "d3d12-feature-level-12".to_owned(),
            GraphicsOptionValue::Boolean(false),
        );
        let relaxed = build_bundle_launch_plan(&resources, &preferences, stack, &request).unwrap();
        assert_eq!(
            relaxed
                .environment
                .get(&OsString::from("MESA_KK_EXPERIMENTAL")),
            Some(&OsString::from("custom_border"))
        );
        preferences
            .graphics
            .option_values
            .remove("d3d12-feature-level-12");

        assert_eq!(
            plan.environment
                .get(&OsString::from("RENDER_SERVER_EXEC_PATH")),
            Some(&resources.virgl_render_server().into_os_string())
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("MVK_CONFIG_SHADER_COMPRESSION_ALGORITHM")),
            Some(&OsString::from("3"))
        );
        // A DXVK session still serves DXMT to a route switched while it runs.
        assert_eq!(
            plan.environment.get(&OsString::from("NPT_BACKEND")),
            Some(&OsString::from("dxmt"))
        );
        // The VirGL desktop honors Neptune's export format; no conversion.
        assert!(
            !plan
                .environment
                .contains_key(&OsString::from("LIMEN_NPT_EXPORT_BGRA"))
        );
        assert!(
            plan.arguments
                .contains(&OsString::from("--wait-for-poweroff"))
        );

        preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        let plan = build_bundle_launch_plan(&resources, &preferences, stack, &request).unwrap();
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_NPT_EXPORT_BGRA")),
            Some(&OsString::from("1"))
        );
    }

    #[test]
    fn draw_count_app_override_reaches_only_the_renderer_child() {
        let directory = tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let resources = complete_bundle_resources(&executable);
        let path = executable
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("Resources/config/graphics-catalogue.toml");
        let source = std::fs::read_to_string(&path)
            .unwrap()
            .replace(
                "indirect_count_vertex_apps = {}",
                "indirect_count_vertex_apps = { \"limen-draw-count-probe\" = false }",
            )
            .replace(
                "draw_upload_reuse_apps = {}",
                "draw_upload_reuse_apps = { \"limen-draw-count-probe\" = false }",
            )
            .replace(
                "unroll_vertex_apps = {}",
                "unroll_vertex_apps = { \"limen-draw-count-probe\" = false }",
            )
            .replace(
                "venus_descriptor_batch_apps = {}",
                "venus_descriptor_batch_apps = { \"limen-draw-count-probe\" = false }",
            )
            .replace("venus_loader_trace = false", "venus_loader_trace = true");
        std::fs::write(&path, &source).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(&source).unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences
            .graphics
            .api_stacks
            .insert(limen_core::GraphicsApiFamily::D3d11, stack.id.clone());
        let plan = build_bundle_launch_plan(
            &resources,
            &preferences,
            stack,
            &valid_request(directory.path()),
        )
        .unwrap();
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_KK_INDIRECT_COUNT_VERTEX_APPS")),
            Some(&OsString::from("0e10199883a4aff2=0"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_KK_INDIRECT_COUNT_VERTEX")),
            Some(&OsString::from("1"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_KK_DRAW_UPLOAD_REUSE_APPS")),
            Some(&OsString::from("0e10199883a4aff2=0"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_KK_DRAW_UPLOAD_REUSE")),
            Some(&OsString::from("1"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_KK_UNROLL_VERTEX_APPS")),
            Some(&OsString::from("0e10199883a4aff2=0"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_KK_UNROLL_VERTEX")),
            Some(&OsString::from("1"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_VKR_DESCRIPTOR_BATCH")),
            Some(&OsString::from("0"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("LIMEN_VKR_DESCRIPTOR_BATCH_APPS")),
            Some(&OsString::from("0e10199883a4aff2=0"))
        );
        assert_eq!(
            plan.environment.get(&OsString::from("VK_LOADER_DEBUG")),
            Some(&OsString::from("driver"))
        );
    }

    #[test]
    fn dxmt_stack_gets_only_its_catalogue_owned_component_paths() {
        let directory = tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let resources = complete_bundle_resources(&executable);
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        let stack = catalogue
            .stacks
            .iter()
            .find(|candidate| candidate.id == "dxmt")
            .unwrap();
        let mut preferences = preferences_with_legacy_desktop();
        preferences
            .graphics
            .api_stacks
            .insert(limen_core::GraphicsApiFamily::D3d11, stack.id.clone());
        preferences
            .graphics
            .option_values
            .insert("drawable-count".to_owned(), GraphicsOptionValue::Integer(2));
        preferences.graphics.option_values.insert(
            "graphics-debug".to_owned(),
            GraphicsOptionValue::Boolean(true),
        );

        let plan = build_bundle_launch_plan(
            &resources,
            &preferences,
            stack,
            &valid_request(directory.path()),
        )
        .unwrap();

        assert_eq!(
            plan.environment.get(&OsString::from("NPT_BACKEND")),
            Some(&OsString::from("dxmt"))
        );
        assert_eq!(
            plan.environment.get(&OsString::from("LIMEN_MAX_DRAWABLES")),
            Some(&OsString::from("2"))
        );
        assert_eq!(
            plan.environment
                .get(&OsString::from("NPT_D3D11_LIBRARY_PATH")),
            Some(&resources.dxmt_library().into_os_string())
        );
        assert_eq!(
            plan.environment.get(&OsString::from("VK_LOADER_DEBUG")),
            Some(&OsString::from("error,warn"))
        );
        assert_eq!(
            plan.environment.get(&OsString::from("LIMEN_VIRGL_TRACE")),
            Some(&OsString::from("1"))
        );
    }

    fn complete_bundle_resources(executable: &std::path::Path) -> BundleResources {
        let contents = executable.parent().unwrap().parent().unwrap();
        for path in [
            contents.join("Resources/config/graphics-catalogue.toml"),
            contents.join("Resources/config/runtime-requirement.json"),
            contents.join("Resources/ext4-tools/bin/e2fsck"),
            contents.join("MacOS/limen-vmm"),
            contents.join("XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service"),
            contents.join("MacOS/virgl_render_server"),
            contents.join("Frameworks/libMoltenVK.dylib"),
            contents.join("Frameworks/libvulkan_kosmickrisp.dylib"),
            contents.join("Frameworks/libvulkan.1.dylib"),
            contents.join("Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json"),
            contents.join("Frameworks/libdxmt-native.dylib"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let contents = if path
                .file_name()
                .is_some_and(|name| name == "graphics-catalogue.toml")
            {
                include_str!("../../../config/graphics-catalogue-product.toml").as_bytes()
            } else {
                b"resource"
            };
            std::fs::write(path, contents).unwrap();
        }
        BundleResources::from_executable(executable).unwrap()
    }

    fn valid_request(directory: &std::path::Path) -> DirectBootRequest {
        let artifacts = RuntimeArtifacts {
            kernel: directory.join("kernel"),
            initrd: directory.join("initrd"),
            disk: directory.join("disk"),
        };
        std::fs::write(&artifacts.kernel, b"kernel").unwrap();
        std::fs::write(&artifacts.initrd, b"initrd").unwrap();
        std::fs::write(&artifacts.disk, vec![0_u8; 512]).unwrap();
        let catalogue = GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap();
        build_direct_boot_request(
            &preferences_with_legacy_desktop(),
            catalogue.stacks.first().unwrap(),
            artifacts,
        )
        .unwrap()
    }
}
