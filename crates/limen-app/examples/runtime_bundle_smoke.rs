//! Developer-only bundle/runtime smoke. Never starts the app or uses its default storage.
use anyhow::{Context, Result, bail, ensure};
use limen_app::{
    bundle_resources::BundleResources,
    disk_store::DiskStore,
    runtime_store::{RuntimeRequirement, RuntimeStore},
    vm_service::{build_bundle_launch_plan, prepare_default_direct_boot},
};
use limen_core::{AppPreferences, GraphicsCatalogue, resolve_graphics_preferences};
use limen_disk_lease::{DiskAccess, DiskSession};
use objc2::rc::Retained;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::NSString;
use std::{
    fs,
    path::PathBuf,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args
        .first()
        .is_some_and(|arg| arg == "--settings-inventory")
    {
        ensure!(
            args.len() == 4,
            "usage: runtime_bundle_smoke --settings-inventory BUNDLE NEW_RESULTS_ROOT CAPABILITIES_JSON_OR_DASH"
        );
        return settings_inventory(&args[1..]);
    }
    run_bundle_smoke(&args)
}

fn run_bundle_smoke(args: &[std::ffi::OsString]) -> Result<()> {
    ensure!(
        args.len() == 2,
        "usage: runtime_bundle_smoke BUNDLE NEW_RESULTS_ROOT"
    );
    let bundle = PathBuf::from(&args[0]).canonicalize()?;
    let requested = PathBuf::from(&args[1]);
    let checkout_results = std::env::current_dir()?
        .join("build/results")
        .canonicalize()?;
    ensure!(!requested.exists(), "smoke root must be new");
    let parent = requested
        .parent()
        .context("missing parent")?
        .canonicalize()?;
    ensure!(
        parent.starts_with(&checkout_results),
        "root must be below checkout build/results"
    );
    let root = parent.join(requested.file_name().context("missing filename")?);
    fs::create_dir(&root)?;
    let resources = BundleResources::from_executable(&bundle.join("Contents/MacOS/Limen"))?;
    let requirement = RuntimeRequirement::load_bundle(&resources.runtime_requirement())?;
    let support = root.join("support");
    // Explicit historical desktop control unless the caller supplies the
    // preferences a candidate bundle will actually start with.
    let supplied = std::env::var_os("LIMEN_SMOKE_PREFERENCES");
    let preferences = match &supplied {
        Some(path) => smoke_preferences(&PathBuf::from(path))?,
        None => {
            AppPreferences::from_toml("schema_version = 2\n[graphics]\ndesktop = 'virgl-angle'\n")?
        }
    };
    let runtime =
        RuntimeStore::new(&support, &root.join("cache"), requirement)?.ensure_installed()?;
    let disks = DiskStore::new(support)?;
    let catalogue =
        GraphicsCatalogue::from_toml(&fs::read_to_string(resources.graphics_catalogue())?)?;
    let resolved = resolve_graphics_preferences(&catalogue, &preferences, None)?;
    let stack = catalogue
        .stacks
        .iter()
        .find(|stack| stack.id == resolved.stack)
        .ok_or_else(|| anyhow::anyhow!("missing stack"))?;
    let mut prepared =
        prepare_default_direct_boot(&resources, &runtime, &disks, &preferences, stack)?;
    if supplied.is_none() {
        prepared.request.command_line.push_str(" limen.desktop=x11");
    }
    let plan = build_bundle_launch_plan(&resources, &preferences, stack, &prepared.request)?;
    if let Some(file) = &prepared.request.shared_folders_file {
        limen_core::SharedFolder::write_live_list(file, &prepared.request.shared_folders)?;
    }
    fs::write(root.join("launch.txt"), format!("{plan:#?}\n"))?;
    let workflows = stage_workflows(&disks.default_disk_path(), &root)?;
    let manifest = single_icd_manifest(&plan.environment, &root)?;
    let mut lease = DiskSession::acquire(&disks.default_disk_path(), DiskAccess::Writable)?;
    // Match VmController: the writable lease owns host growth before boot,
    // and limen-grow-root grows the mounted filesystem inside the guest.
    let growth =
        limen_app::disk_store::grow_disk(&disks.default_disk_path(), preferences.vm.disk_gib)?;
    fs::write(root.join("disk-growth.txt"), format!("{growth:?}\n"))?;
    lease.activate_mutable()?;
    let mut command = plan.command();
    let clipboard = PrivateClipboard::from_environment(&mut command);
    command
        .env("DYLD_PRINT_LIBRARIES", "1")
        .env("VK_DRIVER_FILES", &manifest)
        .stdin(Stdio::piped())
        .stdout(fs::File::create(root.join("vmm.stdout"))?)
        .stderr(fs::File::create(root.join("vmm.stderr"))?);
    lease
        .prepare_child_inheritance()?
        .configure_command(&mut command);
    let mut child = command.spawn()?;
    fs::write(root.join("vmm.pid"), child.id().to_string())?;
    println!("owned VMM pid={} root={}", child.id(), root.display());
    // Full acceptance also runs three game windows and two mixed-route groups.
    // A busy Mac can exceed 25 minutes without any individual check hanging.
    let deadline = Instant::now() + Duration::from_secs(if workflows { 3600 } else { 90 });
    let done = std::env::var_os("LIMEN_SMOKE_WORKFLOW_DONE").map(PathBuf::from);
    let mut clipboard_state = (false, None);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            bail!("VMM exited before smoke finished: {status}");
        }
        if workflows && done.as_ref().is_some_and(|path| path.is_file()) {
            break;
        }
        if let (Some(clipboard), Some(share)) = (
            clipboard.as_ref(),
            done.as_ref().and_then(|path| path.parent()),
        ) {
            clipboard.drive(share, &root, &mut clipboard_state)?;
        }
        thread::sleep(Duration::from_secs(1));
    }
    stop(&mut child, &root)?;
    lease.finish_clean()?;
    ensure!(
        !workflows || done.as_ref().is_some_and(|path| path.is_file()),
        "guest workflow deadline expired before its completion marker; partial results are not a completed smoke"
    );
    Ok(())
}

fn drive_private_clipboard(
    board: &NSPasteboard,
    mode: &str,
    share: &std::path::Path,
    root: &std::path::Path,
    board_name: &str,
    state: &mut (bool, Option<Instant>),
) -> Result<()> {
    let phase = fs::read_to_string(share.join("phase")).unwrap_or_default();
    let text_type = NSString::from_str("public.utf8-plain-text");
    if phase == "clipboard-host-to-guest" && !state.0 {
        // Drain the fixture's earlier guest publication before writing the
        // next host value. Otherwise bidirectional mirroring can deliver that
        // older guest value after this write and overwrite the host fixture.
        if matches!(mode, "linux-to-mac" | "bidirectional")
            && board
                .stringForType(&text_type)
                .is_none_or(|value| value.to_string() != "Limen guest initial Ω")
        {
            return Ok(());
        }
        if matches!(mode, "linux-to-mac" | "bidirectional") {
            fs::write(share.join("clipboard-initial-host-ack"), "ready\n")?;
        }
        board.clearContents();
        ensure!(
            board.setString_forType(&NSString::from_str("Limen Mac fixture Ω"), &text_type),
            "private pasteboard write failed"
        );
        fs::write(share.join("clipboard-host-ready"), "ready\n")?;
        fs::write(root.join("private-pasteboard.txt"), board_name)?;
        state.0 = true;
    }
    if phase == "clipboard-guest-to-host" && !share.join("clipboard-host-result.json").exists() {
        let started = state.1.get_or_insert_with(Instant::now);
        let expected = if matches!(mode, "linux-to-mac" | "bidirectional") {
            "Limen guest fixture 日本語"
        } else {
            "Limen Mac fixture Ω"
        };
        let matches = board
            .stringForType(&text_type)
            .is_some_and(|value| value.to_string() == expected);
        if started.elapsed() >= Duration::from_secs(3) && matches
            || started.elapsed() >= Duration::from_secs(15)
        {
            fs::write(
                share.join("clipboard-host-result.json"),
                serde_json::to_vec_pretty(
                    &serde_json::json!({"passed": matches, "mode": mode, "private_pasteboard": true}),
                )?,
            )?;
        }
    }
    Ok(())
}

struct PrivateClipboard {
    mode: String,
    name: String,
    board: Retained<NSPasteboard>,
}

impl PrivateClipboard {
    fn drive(
        &self,
        share: &std::path::Path,
        root: &std::path::Path,
        state: &mut (bool, Option<Instant>),
    ) -> Result<()> {
        drive_private_clipboard(&self.board, &self.mode, share, root, &self.name, state)
    }

    fn from_environment(command: &mut std::process::Command) -> Option<Self> {
        let mode = std::env::var("LIMEN_SMOKE_CLIPBOARD_MODE").ok()?;
        let name = format!("dev.limen.test.prerelease.{}", std::process::id());
        command.env("LIMEN_TEST_PASTEBOARD", &name);
        let board = NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
        Some(Self { mode, name, board })
    }
}

fn stage_workflows(disk: &std::path::Path, root: &std::path::Path) -> Result<bool> {
    let workflows = std::env::var_os("LIMEN_SMOKE_GUEST_WORKFLOWS").is_some();
    if workflows {
        let status = std::process::Command::new("python3")
            .arg("tools/prerelease_guest_stage.py")
            .arg(disk)
            .arg(root)
            .status()?;
        ensure!(status.success(), "guest workflow staging failed");
    }
    Ok(workflows)
}

fn smoke_preferences(path: &std::path::Path) -> Result<AppPreferences> {
    let source = fs::read_to_string(path)?;
    if path
        .extension()
        .is_some_and(|extension| extension == "json")
    {
        let preferences: AppPreferences = serde_json::from_str(&source)?;
        preferences.validate()?;
        Ok(preferences)
    } else {
        Ok(AppPreferences::from_toml(&source)?)
    }
}

// Inventory uses the production SettingsModel and the supplied guest report;
// it never starts a VM or reads a personal data root. This is not acceptance.
fn settings_inventory(args: &[std::ffi::OsString]) -> Result<()> {
    use limen_app::settings_model::SettingsModel;
    use limen_core::{DesktopProfile, GraphicsApiFamily, PreferencesStore, RuntimeCapabilities};
    let bundle = PathBuf::from(&args[0]).canonicalize()?;
    let requested = PathBuf::from(&args[1]);
    let results = std::env::current_dir()?
        .join("build/results")
        .canonicalize()?;
    ensure!(!requested.exists(), "inventory root must be new");
    let parent = requested
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing parent"))?
        .canonicalize()?;
    ensure!(
        parent.starts_with(&results),
        "inventory root must be below build/results"
    );
    let root = parent.join(
        requested
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("missing name"))?,
    );
    fs::create_dir(&root)?;
    let resources = BundleResources::from_executable(&bundle.join("Contents/MacOS/Limen"))?;
    let catalogue =
        GraphicsCatalogue::from_toml(&fs::read_to_string(resources.graphics_catalogue())?)?;
    let capabilities: Option<RuntimeCapabilities> = if args[2] == "-" {
        None
    } else {
        Some(serde_json::from_str(&fs::read_to_string(&args[2])?)?)
    };
    let mut profiles = Vec::new();
    for desktop in [
        DesktopProfile::VirglAngle,
        DesktopProfile::VirglCgl,
        DesktopProfile::ZinkVenusKosmickrisp,
    ] {
        for stack in catalogue.stacks.iter().filter(|stack| {
            stack.launchable
                && stack
                    .requirements
                    .api_families
                    .contains(&GraphicsApiFamily::D3d11)
        }) {
            let support = root.join(format!("{}-{}", profiles.len(), stack.id));
            let mut preferences = AppPreferences::default();
            let policy_path = resources
                .graphics_catalogue()
                .with_file_name("prerelease-settings.json");
            if policy_path.is_file() {
                let policy: serde_json::Value = serde_json::from_slice(&fs::read(policy_path)?)?;
                // A policy without api_stacks leaves every stack selectable.
                if !policy["api_stacks"].is_null() {
                    preferences.graphics.api_stacks =
                        serde_json::from_value(policy["api_stacks"].clone())?;
                }
            }
            preferences.graphics.desktop = desktop;
            preferences
                .graphics
                .api_stacks
                .insert(GraphicsApiFamily::D3d11, stack.id.clone());
            PreferencesStore::new(support.clone())?.save_app(&preferences)?;
            let mut model = SettingsModel::open(support, &resources.graphics_catalogue())?;
            model.set_capabilities(capabilities.as_ref());
            let save_error = model.save().err().map(|error| format!("{error:#}"));
            let settings = model.acceptance_inventory()?;
            let primary_offered = model
                .api_stack_choices(GraphicsApiFamily::D3d11)
                .iter()
                .any(|choice| choice.id == stack.id);
            let mut combinations = Vec::new();
            if save_error.is_none() && primary_offered {
                inventory_api_combinations(&mut model, 0, &mut combinations)?;
            }
            profiles.push(
                serde_json::json!({"save_error": save_error, "primary_offered": primary_offered,
                "settings": settings, "api_option_combinations": combinations}),
            );
        }
    }
    let output = serde_json::json!({"schema_version": 1, "bundle": bundle,
        "capabilities_source": args[2].to_string_lossy(), "profiles": profiles,
        "qualification": "not-run", "warning": "Eligibility and save checks are not live acceptance"});
    fs::write(
        root.join("settings-inventory.json"),
        serde_json::to_vec_pretty(&output)?,
    )?;
    println!("{}", root.join("settings-inventory.json").display());
    Ok(())
}

fn inventory_api_combinations(
    model: &mut limen_app::settings_model::SettingsModel,
    index: usize,
    output: &mut Vec<serde_json::Value>,
) -> Result<()> {
    use limen_core::GraphicsApiFamily;
    let apis = [
        GraphicsApiFamily::Vulkan,
        GraphicsApiFamily::OpenGl,
        GraphicsApiFamily::D3d12,
    ];
    let Some(api) = apis.get(index).copied() else {
        return inventory_option_combinations(model, 0, output);
    };
    let ids: Vec<_> = std::iter::once(None)
        .chain(
            model
                .api_stack_choices(api)
                .iter()
                .map(|stack| Some(stack.id.clone())),
        )
        .collect();
    for id in ids {
        let choice = id.as_ref().map_or(Some(0), |id| {
            model
                .api_stack_entries(api)
                .iter()
                .position(|stack| stack.id == *id)
                .map(|position| position + 1)
        });
        let Some(choice) = choice else {
            continue;
        };
        let group = match api {
            GraphicsApiFamily::OpenGl => "open-gl",
            GraphicsApiFamily::Vulkan => "vulkan",
            GraphicsApiFamily::D3d12 => "d3d12",
            _ => unreachable!(),
        };
        if model.choice_unavailable_reason(group, choice).is_some() {
            continue;
        }
        if model.select_api_stack(api, choice).is_ok() {
            inventory_api_combinations(model, index + 1, output)?;
        }
        model.select_api_stack(api, 0)?;
    }
    Ok(())
}

fn inventory_option_combinations(
    model: &mut limen_app::settings_model::SettingsModel,
    index: usize,
    output: &mut Vec<serde_json::Value>,
) -> Result<()> {
    let options = model.graphics_option_settings()?;
    let Some(option) = options.get(index) else {
        let save_error = model.save().err().map(|error| format!("{error:#}"));
        output.push(
            serde_json::json!({"preferences": model.preferences(), "save_error": save_error,
            "workflows": "not-run"}),
        );
        return Ok(());
    };
    if !option.supported {
        return inventory_option_combinations(model, index + 1, output);
    }
    for choice in 0..option.values.len() {
        if model
            .choice_unavailable_reason(&option.id, choice)
            .is_some()
        {
            continue;
        }
        model.select_graphics_option(&option.id, choice)?;
        inventory_option_combinations(model, index + 1, output)?;
    }
    model.select_graphics_option(&option.id, option.selected_index)?;
    Ok(())
}

// A KosmicKrisp plan names the Vulkan loader as its library and already pins
// one ICD manifest; pointing another manifest at the loader recurses.
fn single_icd_manifest(
    environment: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    root: &std::path::Path,
) -> Result<PathBuf> {
    if let Some(planned) = environment.get(std::ffi::OsStr::new("VK_DRIVER_FILES")) {
        return Ok(PathBuf::from(planned));
    }
    let driver = environment
        .get(std::ffi::OsStr::new("VIRGL_VULKAN_LIBRARY"))
        .ok_or_else(|| anyhow::anyhow!("missing driver"))?
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("driver path isn't UTF-8"))?;
    let manifest = root.join("single-icd.json");
    fs::write(
        &manifest,
        serde_json::to_vec_pretty(
            &serde_json::json!({"file_format_version":"1.0.0","ICD":{"library_path":driver,"api_version":"1.4.0"}}),
        )?,
    )?;
    Ok(manifest)
}

fn stop(child: &mut std::process::Child, root: &std::path::Path) -> Result<()> {
    let pid = rustix::process::Pid::from_raw(i32::try_from(child.id())?)
        .ok_or_else(|| anyhow::anyhow!("invalid pid"))?;
    rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait()? {
            fs::write(root.join("exit.txt"), status.to_string())?;
            ensure!(
                status.success(),
                "VMM exit {status}; disk remains quarantined"
            );
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "graceful shutdown timed out; VMM left running, disk quarantined"
        );
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_fixture_waits_for_earlier_guest_publication() {
        for mode in ["bidirectional", "linux-to-mac", "mac-to-linux", "off"] {
            let directory = tempfile::tempdir().unwrap();
            let name = format!("dev.limen.test.fixture-ack.{}.{mode}", std::process::id());
            let board = NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
            let text_type = NSString::from_str("public.utf8-plain-text");
            board.clearContents();
            fs::write(directory.path().join("phase"), "clipboard-host-to-guest").unwrap();
            let mut state = (false, None);
            drive_private_clipboard(
                &board,
                mode,
                directory.path(),
                directory.path(),
                &name,
                &mut state,
            )
            .unwrap();
            let needs_ack = matches!(mode, "bidirectional" | "linux-to-mac");
            assert_eq!(state.0, !needs_ack);
            assert_eq!(
                directory.path().join("clipboard-host-ready").exists(),
                !needs_ack
            );
            if needs_ack {
                assert!(
                    board.setString_forType(
                        &NSString::from_str("Limen guest initial Ω"),
                        &text_type,
                    )
                );
                drive_private_clipboard(
                    &board,
                    mode,
                    directory.path(),
                    directory.path(),
                    &name,
                    &mut state,
                )
                .unwrap();
                assert!(state.0);
                assert!(directory.path().join("clipboard-initial-host-ack").exists());
                assert_eq!(
                    board.stringForType(&text_type).unwrap().to_string(),
                    "Limen Mac fixture Ω"
                );
            }
            board.clearContents();
        }
    }
}
