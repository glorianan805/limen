//! Per-app compilation controls and inherited catalogue defaults.
use crate::settings_model::GraphicsOptionSetting;
use anyhow::{Context, Result, ensure};
use limen_core::{
    BackgroundShaderMode, ColdDrawMode, ColdDrawPolicy, PreferencesStore, TitleGraphicsOverrides,
    TitlePreferences,
};
use std::{fs, io::Write, path::Path};

/// Prepare persistent cache roots before starting isolated renderer processes.
///
/// # Errors
/// Returns an error if the machine's cache or policy directories cannot be created.
pub fn environment(disk: &Path) -> Result<[(std::ffi::OsString, std::ffi::OsString); 7]> {
    let settings = crate::vm_service::guest_settings_dir(disk);
    let machine = disk.parent().unwrap_or_else(|| Path::new("."));
    let policy = machine.join("game-logs/compilation-policies");
    let cache = machine.join("shader-caches");
    fs::create_dir_all(&policy)?;
    for name in ["mesa", "metal", "vkr", "xdg"] {
        fs::create_dir_all(cache.join(name))?;
    }
    Ok([
        ("LIMEN_KK_DRAW_POLICY_FILE", settings.join(POLICY_FILE)),
        ("LIMEN_KK_GPL_POLICY_FILE", settings.join(GPL_POLICY_FILE)),
        ("LIMEN_VKR_COMPILATION_POLICY_DIR", policy),
        ("MESA_SHADER_CACHE_DIR", cache.join("mesa")),
        ("LIMEN_KK_METAL_CACHE_DIR", cache.join("metal")),
        ("LIMEN_VKR_CACHE_DIR", cache.join("vkr")),
        ("XDG_CACHE_HOME", cache.join("xdg")),
    ]
    .map(|(key, path)| (key.into(), path.into_os_string())))
}

pub const POLICY_FILE: &str = "cold-scene-effects.txt";
pub const GPL_POLICY_FILE: &str = "shader-preparation.txt";
pub const OPTION_IDS: [&str; 6] = [
    "cold-scene-effects",
    "cold-scene-wait",
    "cold-scene-protect",
    "background-shader-preparation",
    "cold-scene-occlusion",
    "faster-shader-preparation",
];
const WAITS: [u8; 8] = [0, 1, 2, 5, 10, 16, 33, 100];

pub fn settings(
    title: Option<&str>,
    policy: ColdDrawPolicy,
    background: BackgroundShaderMode,
    faster: bool,
) -> Vec<GraphicsOptionSetting> {
    let row = |id: &str, label: &str, description: &str, values: Vec<String>, selected_index| {
        GraphicsOptionSetting {
            id: id.into(),
            label: label.into(),
            description: description.into(),
            values,
            selected_index,
            supported: title.is_some(),
            restart_required: false,
        }
    };
    vec![
        row(
            OPTION_IDS[5],
            "Faster shader preparation",
            "Prepare effects in the background. Applies when the app next starts.",
            ["On", "Off"].map(str::to_owned).to_vec(),
            usize::from(!faster),
        ),
        row(
            OPTION_IDS[3],
            "Extra shader preparation",
            "Can add pauses. Normally leave Off.",
            ["Off", "On", "Auto"].map(str::to_owned).to_vec(),
            match background {
                BackgroundShaderMode::Off => 0,
                BackgroundShaderMode::On => 1,
                BackgroundShaderMode::Auto => 2,
            },
        ),
        row(
            OPTION_IDS[0],
            "Cold-scene effects",
            "Effects may be briefly missing.",
            ["Off", "Skip until ready", "Wait briefly, then skip"]
                .map(str::to_owned)
                .to_vec(),
            match policy.mode {
                ColdDrawMode::Off => 0,
                ColdDrawMode::SkipUntilReady => 1,
                ColdDrawMode::Bounded => 2,
            },
        ),
        row(
            OPTION_IDS[1],
            "Wait limit",
            "Only applies when waiting briefly before skipping.",
            WAITS.iter().map(|n| format!("{n} ms")).collect(),
            WAITS.iter().position(|n| *n == policy.wait_ms).unwrap_or(4),
        ),
        row(
            OPTION_IDS[2],
            "Protect one-off effects",
            "Wait for effects whose targets haven’t appeared in two frames.",
            ["Off", "On"].map(str::to_owned).to_vec(),
            usize::from(policy.repeated_targets_only),
        ),
        row(
            OPTION_IDS[4],
            "Skip visibility-tested effects",
            "Reduce cold-scene pauses. Objects may briefly disappear while effects prepare.",
            ["Off", "On"].map(str::to_owned).to_vec(),
            usize::from(policy.skip_occlusion),
        ),
    ]
}

/// # Errors
/// Rejects invalid values and damaged preferences before saving.
pub fn save(store: &PreferencesStore, title_id: &str, option: &str, index: usize) -> Result<()> {
    let mut title = store.load_title(title_id)?.unwrap_or(TitlePreferences {
        schema_version: 1,
        title_id: title_id.into(),
        graphics: TitleGraphicsOverrides::default(),
    });
    ensure!(
        title.title_id == title_id,
        "title preference identity mismatch"
    );
    let catalogue = limen_core::GraphicsCatalogue::from_toml(include_str!(
        "../../../config/graphics-catalogue-product.toml"
    ))?;
    let mut policy = effective_policy(&catalogue, Some(title_id), &title.graphics);
    match option {
        "faster-shader-preparation" if index <= 1 => {
            title.graphics.faster_shader_preparation = Some(index == 0);
        }
        "background-shader-preparation" if index <= 2 => {
            title.graphics.background_shaders = index != 0;
            title.graphics.background_shader_mode = Some(match index {
                1 => BackgroundShaderMode::On,
                2 => BackgroundShaderMode::Auto,
                _ => BackgroundShaderMode::Off,
            });
        }
        "cold-scene-effects" => {
            policy.mode = match index {
                0 => ColdDrawMode::Off,
                1 => ColdDrawMode::SkipUntilReady,
                2 => ColdDrawMode::Bounded,
                _ => anyhow::bail!("Choose a cold-scene effects option."),
            }
        }
        "cold-scene-wait" => {
            policy.wait_ms = *WAITS.get(index).context("Choose a wait limit.")?;
        }
        "cold-scene-protect" if index <= 1 => {
            policy.repeated_targets_only = index == 1;
        }
        "cold-scene-occlusion" if index <= 1 => {
            policy.skip_occlusion = index == 1;
        }
        _ => anyhow::bail!("Choose a cold-scene effects option."),
    }
    if option.starts_with("cold-scene-") {
        title.graphics.cold_draws = Some(policy);
    }
    store.save_title(&title)?;
    Ok(())
}

#[must_use]
pub fn effective_policy(
    catalogue: &limen_core::GraphicsCatalogue,
    title_id: Option<&str>,
    graphics: &TitleGraphicsOverrides,
) -> ColdDrawPolicy {
    graphics.cold_draws.unwrap_or_else(|| {
        let mut policy = catalogue.compilation_defaults.cold_draws;
        if title_id == Some("steam-230410") {
            policy.skip_occlusion = catalogue.compilation_defaults.warframe_skip_occlusion;
        }
        policy
    })
}

/// Publish a data-only policy consumed at the next Warframe device creation.
/// # Errors
/// Returns preference, validation or atomic-publication failures.
pub fn publish(root: &Path, disk: &Path) -> Result<()> {
    let store = PreferencesStore::new(root.to_owned())?;
    let title = store.load_title("steam-230410")?;
    let catalogue = limen_core::GraphicsCatalogue::from_toml(include_str!(
        "../../../config/graphics-catalogue-product.toml"
    ))?;
    let policy = effective_policy(
        &catalogue,
        Some("steam-230410"),
        &title
            .as_ref()
            .map(|t| t.graphics.clone())
            .unwrap_or_default(),
    );
    let background = title
        .map(|t| t.graphics.shader_preparation())
        .unwrap_or_default();
    let dir = crate::vm_service::guest_settings_dir(disk);
    fs::create_dir_all(&dir)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    writeln!(
        file,
        "* {} {} {} 0",
        catalogue
            .compilation_defaults
            .cold_draws
            .mode
            .driver_value(),
        catalogue.compilation_defaults.cold_draws.wait_ms,
        if catalogue
            .compilation_defaults
            .cold_draws
            .repeated_targets_only
        {
            2
        } else {
            0
        }
    )?;
    writeln!(
        file,
        "Warframe.x64.exe {} {} {} {}",
        policy.mode.driver_value(),
        policy.wait_ms,
        if policy.repeated_targets_only { 2 } else { 0 },
        u8::from(policy.skip_occlusion)
    )?;
    file.as_file().sync_all()?;
    file.persist(dir.join(POLICY_FILE)).map_err(|e| e.error)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    writeln!(
        file,
        "Warframe.x64.exe {}",
        if background == BackgroundShaderMode::Off {
            "off"
        } else {
            "on"
        }
    )?;
    file.as_file().sync_all()?;
    file.persist(dir.join(GPL_POLICY_FILE))
        .map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn catalogue() -> limen_core::GraphicsCatalogue {
        limen_core::GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap()
    }
    #[test]
    fn app_controls_are_independent_and_reset_to_catalogue_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(temp.path().to_owned()).unwrap();
        let cat = catalogue();
        assert!(cat.compilation_defaults.faster_shader_preparation);
        for id in ["steam-231250", "steam-480"] {
            let rows = settings(
                Some(id),
                effective_policy(&cat, Some(id), &TitleGraphicsOverrides::default()),
                BackgroundShaderMode::Off,
                true,
            );
            assert!(rows.iter().all(|r| r.supported));
            assert_eq!(rows[0].label, "Faster shader preparation");
            save(&store, id, "faster-shader-preparation", 1).unwrap();
            let title = store.load_title(id).unwrap().unwrap();
            assert_eq!(title.graphics.faster_shader_preparation, Some(false));
            assert_eq!(
                effective_policy(&cat, Some(id), &title.graphics).mode,
                ColdDrawMode::SkipUntilReady
            );
            save(&store, id, "cold-scene-effects", 0).unwrap();
            let title = store.load_title(id).unwrap().unwrap();
            assert_eq!(title.graphics.cold_draws.unwrap().mode, ColdDrawMode::Off);
            assert_eq!(title.graphics.faster_shader_preparation, Some(false));
            assert!(save(&store, id, "faster-shader-preparation", 2).is_err());
            store.remove_title(id).unwrap();
            assert_eq!(
                effective_policy(&cat, Some(id), &TitleGraphicsOverrides::default()).mode,
                ColdDrawMode::SkipUntilReady
            );
        }
    }
    #[test]
    fn visibility_exception_is_default_only_for_warframe() {
        let cat = catalogue();
        assert!(
            effective_policy(
                &cat,
                Some("steam-230410"),
                &TitleGraphicsOverrides::default()
            )
            .skip_occlusion
        );
        assert!(
            !effective_policy(
                &cat,
                Some("steam-231250"),
                &TitleGraphicsOverrides::default()
            )
            .skip_occlusion
        );
        let temp = tempfile::tempdir().unwrap();
        let disk = temp.path().join("machines/default/runtime.ext4");
        publish(temp.path(), &disk).unwrap();
        let dir = crate::vm_service::guest_settings_dir(&disk);
        assert_eq!(
            fs::read_to_string(dir.join(POLICY_FILE)).unwrap(),
            "* skip-until-ready 10 0 0\nWarframe.x64.exe skip-until-ready 10 0 1\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join(GPL_POLICY_FILE)).unwrap(),
            "Warframe.x64.exe off\n"
        );
        let environment = environment(&disk).unwrap();
        assert!(
            environment[2]
                .1
                .to_string_lossy()
                .ends_with("game-logs/compilation-policies")
        );
        for (_, path) in &environment[3..] {
            assert!(Path::new(path).is_dir());
            assert!(Path::new(path).starts_with(disk.parent().unwrap().join("shader-caches")));
        }
    }
}
