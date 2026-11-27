//! Read-only route inventory from the actual Settings model and guest probe.
use anyhow::{Result, ensure};
use limen_app::settings_model::SettingsModel;
use limen_core::{AppPreferences, DesktopProfile, PreferencesStore, RuntimeCapabilities};
use std::{fs, path::PathBuf};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    ensure!(
        args.len() == 3,
        "usage: route_matrix CATALOGUE GUEST_CAPABILITIES NEW_RESULTS_ROOT"
    );
    let catalogue = PathBuf::from(&args[0]);
    let capability_path = PathBuf::from(&args[1]);
    let root = PathBuf::from(&args[2]);
    ensure!(!root.exists(), "inventory root must be new");
    fs::create_dir_all(&root)?;
    let mut rows = Vec::new();
    for (name, desktop) in [
        ("zink", DesktopProfile::ZinkVenusKosmickrisp),
        ("angle", DesktopProfile::VirglAngle),
        ("cgl", DesktopProfile::VirglCgl),
    ] {
        let report = if capability_path.is_dir() {
            capability_path.join(format!("{name}.json"))
        } else {
            capability_path.clone()
        };
        let capabilities: RuntimeCapabilities = serde_json::from_slice(&fs::read(report)?)?;
        let support = root.join(name);
        let mut preferences = AppPreferences::default();
        preferences.graphics.desktop = desktop;
        PreferencesStore::new(support.clone())?.save_app(&preferences)?;
        let mut model = SettingsModel::open(support, &catalogue)?;
        model.set_capabilities(Some(&capabilities));
        rows.push(serde_json::json!({"desktop": name, "settings": model.acceptance_inventory()?}));
    }
    println!("{}", serde_json::to_string_pretty(&rows)?);
    Ok(())
}
