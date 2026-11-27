use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use limen_core::{
    AppPreferences, GameProfile, GraphicsCatalogue, MeasurementRun, RuntimeCapabilities,
    TitlePreferences, resolve_graphics_preferences, select_backend,
};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

mod host_audit;

#[derive(Debug, Parser)]
#[command(
    name = "limen",
    version,
    about = "Inspect and select Limen gaming runtime configurations"
)]
struct Cli {
    #[command(subcommand)]
    command: TopLevel,
}

#[derive(Debug, Subcommand)]
enum TopLevel {
    /// Inspect whether this host can run the planned macOS runtime.
    Doctor(DoctorArgs),
    /// Inspect bundled host code for forbidden architectures.
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Validate profiles and select a compatible graphics backend.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// List named graphics stacks and explain their current eligibility.
    Graphics {
        #[command(subcommand)]
        command: GraphicsCommand,
    },
    /// Validate and resolve the app's global and per-title preferences.
    Preferences {
        #[command(subcommand)]
        command: PreferencesCommand,
    },
    /// Summarize captured performance measurements.
    Metrics {
        #[command(subcommand)]
        command: MetricsCommand,
    },
}

#[derive(Debug, Subcommand)]
enum HostCommand {
    /// Audit Mach-O slices and linked libraries under one or more paths.
    Audit {
        /// Mach-O file or directory to inspect recursively.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct DoctorArgs {
    /// Emit machine-readable JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum ProfileCommand {
    /// Parse and validate a profile.
    Validate { profile: PathBuf },
    /// Select the first compatible backend in profile order.
    Select {
        profile: PathBuf,
        #[arg(long)]
        capabilities: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum GraphicsCommand {
    /// Read the shared stack catalogue against one guest capability report.
    Catalogue {
        catalogue: PathBuf,
        #[arg(long)]
        capabilities: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PreferencesCommand {
    /// Validate global application defaults without changing user state.
    Validate { preferences: PathBuf },
    /// Merge app defaults and an optional title override against the shared catalogue.
    Resolve {
        preferences: PathBuf,
        #[arg(long)]
        catalogue: PathBuf,
        #[arg(long)]
        title: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum MetricsCommand {
    /// Summarize a JSON frame-time capture.
    Summarize {
        run: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct HostReport {
    architecture: String,
    macos_version: Option<String>,
    hypervisor_supported: Option<bool>,
    memory_bytes: Option<u64>,
    ready: bool,
    problems: Vec<String>,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        TopLevel::Doctor(args) => doctor(&args),
        TopLevel::Host { command } => host(command),
        TopLevel::Profile { command } => profile(command),
        TopLevel::Graphics { command } => graphics(command),
        TopLevel::Preferences { command } => preferences(command),
        TopLevel::Metrics { command } => metrics(command),
    }
}

fn host(command: HostCommand) -> Result<()> {
    match command {
        HostCommand::Audit { paths, json } => {
            let report = host_audit::audit(&paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                for artifact in &report.artifacts {
                    println!("artifact: {}", artifact.path.display());
                    println!("  kind: {}", artifact.kind);
                    println!("  architectures: {}", artifact.architectures.join(", "));
                    if let Some(exception) = &artifact.architecture_exception {
                        println!("  architecture exception: {exception}");
                    }
                    for dependency in &artifact.dependencies {
                        println!("  dependency: {dependency}");
                    }
                }
                println!("host architecture policy passed: {}", report.native);
                for problem in &report.problems {
                    println!("problem: {problem}");
                }
            }
            if !report.native {
                bail!("host artifact audit failed");
            }
            Ok(())
        }
    }
}

fn doctor(args: &DoctorArgs) -> Result<()> {
    let architecture = std::env::consts::ARCH.to_owned();
    let macos_version = command_text("sw_vers", &["-productVersion"]);
    let hypervisor_supported =
        command_text("sysctl", &["-n", "kern.hv_support"]).and_then(|value| match value.as_str() {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        });
    let memory_bytes =
        command_text("sysctl", &["-n", "hw.memsize"]).and_then(|value| value.parse().ok());

    let mut problems = Vec::new();
    if architecture != "aarch64" {
        problems.push(format!(
            "Apple silicon is required; Rust reported {architecture}"
        ));
    }
    match macos_version.as_deref().and_then(macos_major) {
        Some(version) if version >= 26 => {}
        Some(version) => problems.push(format!("macOS 26 or newer is required; found {version}")),
        None => problems.push("could not determine the macOS version".to_owned()),
    }
    if hypervisor_supported != Some(true) {
        problems.push("Hypervisor.framework support was not reported by the kernel".to_owned());
    }

    let report = HostReport {
        architecture,
        macos_version,
        hypervisor_supported,
        memory_bytes,
        ready: problems.is_empty(),
        problems,
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("architecture: {}", report.architecture);
        println!(
            "macOS: {}",
            report.macos_version.as_deref().unwrap_or("unknown")
        );
        println!(
            "Hypervisor.framework: {}",
            match report.hypervisor_supported {
                Some(true) => "available",
                Some(false) => "unavailable",
                None => "unknown",
            }
        );
        if let Some(bytes) = report.memory_bytes {
            let gib_tenths = bytes.saturating_mul(10) / 1_073_741_824;
            println!("memory: {}.{} GiB", gib_tenths / 10, gib_tenths % 10);
        }
        println!("ready: {}", report.ready);
        for problem in &report.problems {
            println!("problem: {problem}");
        }
    }

    if !report.ready {
        bail!("host readiness checks failed");
    }
    Ok(())
}

fn profile(command: ProfileCommand) -> Result<()> {
    match command {
        ProfileCommand::Validate { profile } => {
            let profile = load_profile(&profile)?;
            println!(
                "valid: {} ({}, {} backend candidates)",
                profile.id,
                profile.game.name,
                profile.graphics.len()
            );
            Ok(())
        }
        ProfileCommand::Select {
            profile,
            capabilities,
            json,
        } => {
            let profile = load_profile(&profile)?;
            let source = fs::read_to_string(&capabilities)
                .with_context(|| format!("failed to read {}", capabilities.display()))?;
            let capabilities = RuntimeCapabilities::from_toml(&source)
                .with_context(|| format!("failed to parse {}", capabilities.display()))?;
            let report = select_backend(&profile, &capabilities);

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                for decision in &report.decisions {
                    let mark = if decision.accepted {
                        "accept"
                    } else {
                        "reject"
                    };
                    println!(
                        "{mark}: {} — {}",
                        decision.backend,
                        decision.reasons.join("; ")
                    );
                }
                if let Some(selected) = report.selected {
                    println!("selected: {selected}");
                } else {
                    println!("selected: none");
                }
            }

            if report.selected.is_none() {
                bail!("no compatible graphics backend");
            }
            Ok(())
        }
    }
}

fn graphics(command: GraphicsCommand) -> Result<()> {
    match command {
        GraphicsCommand::Catalogue {
            catalogue,
            capabilities,
            json,
        } => {
            let source = fs::read_to_string(&catalogue)
                .with_context(|| format!("failed to read {}", catalogue.display()))?;
            let catalogue = GraphicsCatalogue::from_toml(&source)
                .with_context(|| format!("failed to parse {}", catalogue.display()))?;
            let source = fs::read_to_string(&capabilities)
                .with_context(|| format!("failed to read {}", capabilities.display()))?;
            let capabilities = RuntimeCapabilities::from_toml(&source)
                .with_context(|| format!("failed to parse {}", capabilities.display()))?;
            let report = catalogue.availability(&capabilities);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("default: {}", report.default_stack);
                for stack in report.stacks {
                    let state = if stack.selectable { "select" } else { "reject" };
                    println!("{state}: {} — {}", stack.id, stack.reasons.join("; "));
                }
            }
            Ok(())
        }
    }
}

fn preferences(command: PreferencesCommand) -> Result<()> {
    match command {
        PreferencesCommand::Validate { preferences } => {
            let preferences = load_app_preferences(&preferences)?;
            println!(
                "valid: {} vCPU(s), {} MiB, {}x{} {:?}",
                preferences.vm.cpus,
                preferences.vm.memory_mib,
                preferences.display.width,
                preferences.display.height,
                preferences.display.retina_scale
            );
            Ok(())
        }
        PreferencesCommand::Resolve {
            preferences,
            catalogue,
            title,
            json,
        } => {
            let preferences = load_app_preferences(&preferences)?;
            let source = fs::read_to_string(&catalogue)
                .with_context(|| format!("failed to read {}", catalogue.display()))?;
            let catalogue = GraphicsCatalogue::from_toml(&source)
                .with_context(|| format!("failed to parse {}", catalogue.display()))?;
            let title = title.as_deref().map(load_title_preferences).transpose()?;
            let resolved = resolve_graphics_preferences(&catalogue, &preferences, title.as_ref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&resolved)?);
            } else {
                println!("stack: {}", resolved.stack);
                println!("objective: {:?}", resolved.objective);
                for (name, value) in resolved.option_values {
                    println!("option {name}: {}", serde_json::to_string(&value)?);
                }
            }
            Ok(())
        }
    }
}

fn load_app_preferences(path: &Path) -> Result<AppPreferences> {
    let source =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    AppPreferences::from_toml(&source)
        .with_context(|| format!("failed to parse {}", path.display()))
}

fn load_title_preferences(path: &Path) -> Result<TitlePreferences> {
    let source =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    TitlePreferences::from_toml(&source)
        .with_context(|| format!("failed to parse {}", path.display()))
}

fn metrics(command: MetricsCommand) -> Result<()> {
    match command {
        MetricsCommand::Summarize { run, json } => {
            let source = fs::read_to_string(&run)
                .with_context(|| format!("failed to read {}", run.display()))?;
            let run: MeasurementRun = serde_json::from_str(&source)
                .with_context(|| format!("failed to parse {}", run.display()))?;
            let summary = run.summarize()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                println!("run: {}", summary.run_id);
                println!(
                    "frames: {} over {:.3} s",
                    summary.sample_count, summary.duration_seconds
                );
                println!("average: {:.2} FPS", summary.average_fps);
                println!("1% low: {:.2} FPS", summary.one_percent_low_fps);
                println!(
                    "frame time: p50 {:.2} ms, p95 {:.2} ms, p99 {:.2} ms",
                    summary.p50_frame_ms, summary.p95_frame_ms, summary.p99_frame_ms
                );
                if let (Some(p50), Some(p95)) = (summary.p50_render_ms, summary.p95_render_ms) {
                    println!("render time: p50 {p50:.2} ms, p95 {p95:.2} ms");
                }
                if let (Some(p50), Some(p95)) = (
                    summary.p50_presentation_latency_ms,
                    summary.p95_presentation_latency_ms,
                ) {
                    println!("presentation latency: p50 {p50:.2} ms, p95 {p95:.2} ms");
                }
                if let (Some(p50), Some(p95)) =
                    (summary.p50_present_call_ms, summary.p95_present_call_ms)
                {
                    println!("Present call: p50 {p50:.2} ms, p95 {p95:.2} ms");
                }
                if let Some(cpu) = summary.average_host_cpu_percent {
                    println!("host CPU: {cpu:.1}% average across VMM and renderer");
                }
                if let Some(bytes) = summary.peak_resident_memory_bytes {
                    println!("peak resident memory: {bytes} bytes");
                }
                if let Some(watts) = summary.average_package_power_watts {
                    println!("package power: {watts:.2} W average");
                }
                println!("long frames (>50 ms): {}", summary.long_frames_over_50_ms);
                println!("dropped frames: {}", summary.dropped_frames);
                println!("failures: {}", summary.failure_count);
            }
            Ok(())
        }
    }
}

fn load_profile(path: &Path) -> Result<GameProfile> {
    let source =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    GameProfile::from_toml(&source).with_context(|| format!("invalid profile {}", path.display()))
}

fn command_text(program: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new(program).args(arguments).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn macos_major(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_major_version() {
        assert_eq!(macos_major("27.0"), Some(27));
        assert_eq!(macos_major("not-a-version"), None);
    }
}
