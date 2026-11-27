//! Background controller reproduction, with a fresh data root and no app UI.
use anyhow::{Result, ensure};
use limen_app::{
    bundle_resources::BundleResources,
    disk_store::DiskStore,
    runtime_store::{RuntimeRequirement, RuntimeStore},
    settings_model::SettingsModel,
    vm_controller::{VmController, VmProcessObservation},
};
use limen_core::{AppPreferences, DesktopProfile, GraphicsApiFamily, GraphicsCatalogue};
use std::os::unix::fs::FileExt;
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

#[allow(clippy::too_many_lines)] // Linear, developer-only reproduction with explicit stop/fsck checkpoints.
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let resume_cgl = args.len() == 3 && args[2] == "--resume-cgl";
    let renderer_only = args.len() == 3 && args[2] == "--acceptance-renderer-loss";
    let acceptance = args.len() == 3 && args[2] == "--acceptance" || renderer_only;
    ensure!(
        args.len() == 2 || resume_cgl || acceptance,
        "usage: session_diagnostics BUNDLE FRESH_RESULTS_ROOT [--resume-cgl|--acceptance|--acceptance-renderer-loss]"
    );
    let root = PathBuf::from(&args[1]);
    ensure!(
        root.is_absolute() && (resume_cgl || !root.exists()),
        "root must be fresh and absolute"
    );
    let results = std::env::current_dir()?
        .join("build/results")
        .canonicalize()?;
    ensure!(
        root.parent().unwrap().canonicalize()?.starts_with(results),
        "root must be under checkout results"
    );
    ensure!(
        !root.starts_with(std::env::current_dir()?.join("build/results/prerelease-20261011")),
        "the player's pre-release root is protected"
    );
    if !resume_cgl {
        fs::create_dir(&root)?;
    }
    let resources =
        BundleResources::from_executable(&PathBuf::from(&args[0]).join("Contents/MacOS/Limen"))?;
    let support = root.join("data");
    let runtime = RuntimeStore::new(
        &support,
        &root.join("cache"),
        RuntimeRequirement::load_bundle(&resources.runtime_requirement())?,
    )?
    .ensure_installed()?;
    let disks = DiskStore::new(support.clone())?;
    let catalogue =
        GraphicsCatalogue::from_toml(&fs::read_to_string(resources.graphics_catalogue())?)?;
    let mut controller = VmController::new();
    let mut arms = vec![
        (
            "zink",
            DesktopProfile::ZinkVenusKosmickrisp,
            "dxvk-kosmickrisp",
        ),
        // Desktop presentation is independent of the Windows API route.
        // Settings chooses this same hardware D3D11 route on the CGL desktop.
        ("cgl", DesktopProfile::VirglCgl, "dxvk-kosmickrisp"),
    ];
    if acceptance {
        arms.insert(1, ("angle", DesktopProfile::VirglAngle, "dxvk-kosmickrisp"));
        arms.push((
            "renderer-loss",
            DesktopProfile::ZinkVenusKosmickrisp,
            "dxvk-kosmickrisp",
        ));
    }
    let policy_path = resources
        .graphics_catalogue()
        .with_file_name("prerelease-settings.json");
    let restricted = policy_path.is_file()
        && !serde_json::from_slice::<serde_json::Value>(&fs::read(policy_path)?)?["api_stacks"]
            .is_null();
    if restricted {
        arms.retain(|(_, desktop, _)| *desktop == DesktopProfile::ZinkVenusKosmickrisp);
        if acceptance && !renderer_only {
            arms.insert(
                1,
                (
                    "zink-restart",
                    DesktopProfile::ZinkVenusKosmickrisp,
                    "dxvk-kosmickrisp",
                ),
            );
        }
    }
    for (name, desktop, stack_id) in arms {
        if renderer_only && name != "renderer-loss" {
            continue;
        }
        if resume_cgl && name == "zink" {
            continue;
        }
        let mut preferences = AppPreferences::from_toml("schema_version = 2\n")?;
        preferences.graphics.desktop = desktop;
        preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, stack_id.into());
        if acceptance {
            let mut settings =
                SettingsModel::open(support.clone(), &resources.graphics_catalogue())?;
            let index = match desktop {
                DesktopProfile::VirglAngle => 1,
                DesktopProfile::VirglCgl => 2,
                DesktopProfile::ZinkVenusKosmickrisp => 3,
                DesktopProfile::Unselected => unreachable!(),
            };
            settings.change_and_save(|model| model.switch_desktop_profile(index))?;
            if restricted {
                settings.change_and_save(|model| {
                    model.select_clipboard(usize::from(name == "zink-restart") * 3)
                })?;
            }
            let reopened = SettingsModel::open(support.clone(), &resources.graphics_catalogue())?;
            preferences = reopened.preferences().clone();
            ensure!(
                preferences.graphics.desktop == desktop,
                "desktop preference did not persist"
            );
            fs::write(
                root.join(format!("{name}-preferences.toml")),
                toml::to_string_pretty(&preferences)?,
            )?;
        }
        let stack = catalogue.stacks.iter().find(|s| s.id == stack_id).unwrap();
        controller.prepare_and_start(&resources, &runtime, &disks, &preferences, stack)?;
        let vmm_pid = owned_vmm_pid(&root)?;
        fs::write(root.join("vmm.pid"), vmm_pid.to_string())?;
        let start = Instant::now();
        let mut stopped = false;
        let mut injected = false;
        loop {
            match controller.poll()? {
                VmProcessObservation::Exited(status) => {
                    fs::write(
                        root.join(format!("{name}-result.txt")),
                        format!("{status}\n{}\n", controller.failure_notice()),
                    )?;
                    println!("{name}: {status}; {:?}", controller.session_log_path());
                    if name == "renderer-loss" {
                        let notice = controller.failure_notice();
                        ensure!(
                            injected && notice.contains("Graphics stopped working"),
                            "renderer failure was not visible: {notice}"
                        );
                        ensure!(
                            controller
                                .session_log_path()
                                .is_some_and(|p| notice.contains(&p.display().to_string())),
                            "failure notice omitted session log path"
                        );
                    } else {
                        ensure!(
                            status.success(),
                            "{name} failed: {}",
                            controller.failure_notice()
                        );
                    }
                    break;
                }
                VmProcessObservation::Running => {}
            }
            if !stopped && start.elapsed() > Duration::from_secs(25) {
                if name == "renderer-loss" && !injected {
                    if controller
                        .logs()
                        .iter()
                        .any(|line| line.line.contains("LIMEN_LINUX_SHELL_READY"))
                    {
                        let pid = owned_renderer_worker(&root)?;
                        fs::write(root.join("renderer-loss-worker.txt"), format!("{pid}\n"))?;
                        ensure!(
                            std::process::Command::new("kill")
                                .args(["-KILL", &pid.to_string()])
                                .status()?
                                .success(),
                            "owned renderer injection failed"
                        );
                        injected = true;
                    }
                } else if name != "renderer-loss"
                    || (injected && start.elapsed() > Duration::from_secs(35))
                {
                    if name == "renderer-loss" {
                        // Keep the recorded renderer failure while asking the
                        // owned VMM's normal signal handler to power off.
                        ensure!(
                            std::process::Command::new("kill")
                                .args(["-TERM", &vmm_pid.to_string()])
                                .status()?
                                .success(),
                            "owned VMM graceful shutdown request failed"
                        );
                    } else {
                        controller.request_graceful_stop()?;
                    }
                    stopped = true;
                }
            }
            if !stopped && start.elapsed() > Duration::from_secs(90) {
                // Keep polling/draining the owned child while it powers off.
                // Returning here would drop its pipe readers and orphan it.
                controller.request_graceful_stop()?;
                stopped = true;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(180),
                "shutdown timed out; leave owned VM and disk intact for diagnosis"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let output = std::process::Command::new(resources.e2fsck())
            .args(["-fn"])
            .arg(disks.default_disk_path())
            .output()?;
        fs::write(
            root.join(format!("{name}-fsck.txt")),
            [&output.stdout[..], &output.stderr[..]].concat(),
        )?;
        ensure!(output.status.success(), "offline fsck failed");
        let mut superblock = [0_u8; 1024];
        fs::File::open(disks.default_disk_path())?.read_exact_at(&mut superblock, 1024)?;
        ensure!(
            u16::from_le_bytes(superblock[58..60].try_into()?) & 1 != 0
                && u32::from_le_bytes(superblock[96..100].try_into()?) & 4 == 0
                && u32::from_le_bytes(superblock[232..236].try_into()?) == 0,
            "guest disk has an unclean superblock, unreplayed journal or orphan list"
        );
    }
    Ok(())
}

/// Select only a context worker descended from this harness's owned VMM.
fn owned_renderer_worker(root: &std::path::Path) -> Result<u32> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,args="])
        .output()?;
    let source = String::from_utf8(output.stdout)?;
    let rows: Vec<_> = source
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((
                fields.next()?.parse::<u32>().ok()?,
                fields.next()?.parse::<u32>().ok()?,
                fields.collect::<Vec<_>>().join(" "),
            ))
        })
        .collect();
    let vmm = owned_vmm_pid(root)?;
    let server = rows
        .iter()
        .find(|(_, parent, command)| {
            *parent == vmm && command.contains("/Contents/MacOS/virgl_render_server ")
        })
        .ok_or_else(|| anyhow::anyhow!("owned render server was not identified"))?
        .0;
    rows.iter()
        .find(|(_, parent, command)| *parent == server && command.contains("virgl_render_server"))
        .map(|row| row.0)
        .ok_or_else(|| anyhow::anyhow!("owned context worker was not identified"))
}

fn owned_vmm_pid(root: &std::path::Path) -> Result<u32> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,args="])
        .output()?;
    let source = String::from_utf8(output.stdout)?;
    let rows: Vec<_> = source
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((
                fields.next()?.parse::<u32>().ok()?,
                fields.next()?.parse::<u32>().ok()?,
                fields.collect::<Vec<_>>().join(" "),
            ))
        })
        .collect();
    rows.iter()
        .find(|(_, parent, command)| {
            *parent == std::process::id()
                && command.contains("/Contents/MacOS/limen-vmm")
                && command.contains(" hvf-boot ")
                && command.contains(&root.display().to_string())
        })
        .map(|row| row.0)
        .ok_or_else(|| anyhow::anyhow!("owned VMM was not identified"))
}
