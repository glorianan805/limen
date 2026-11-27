//! Complete atomic launch policies in the existing read-only Settings share.
use anyhow::{Context, Result, bail};
use limen_core::{
    AppPreferences, GraphicsCatalogue, GraphicsOptionValue, PreferencesStore,
    resolve_graphics_preferences,
};
use serde::Serialize;
use std::{collections::BTreeMap, fs, io::Write, path::Path};

pub const TITLE_ROUTES_FILE: &str = "graphics-title-routes.json";
/// Steam runs a Linux version inside its own container, where only a shell is
/// certain to exist. Limen's Linux compatibility tool reads each app's
/// compilation choices from this flat file. The values mirror what
/// `limen-title-routes` exports for the same app under Proton.
pub const LINUX_TITLE_COMPILATION_FILE: &str = "linux-title-compilation.txt";

#[derive(Serialize)]
struct Snapshot {
    schema_version: u8,
    generation: u64,
    lane: String,
    compilation_defaults: limen_core::CompilationDefaults,
    profiles: BTreeMap<String, String>,
    route_states: BTreeMap<String, crate::vm_service::ApiRouteState>,
    compatibility_options: BTreeMap<String, GraphicsOptionValue>,
    /// Frame limit for DXVK and VKD3D-Proton games: the display's refresh
    /// rate, or 0 for unlimited (Settings > Frame rate).
    frame_rate_limit_hz: u16,
    presentation_defaults: limen_core::PresentationPolicy,
    presentation_apps: BTreeMap<String, limen_core::PresentationPolicy>,
    titles: BTreeMap<String, TitleRoute>,
    failed_routes: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TitleRoute {
    Profiles {
        cold_draws: limen_core::ColdDrawPolicy,
        background_shaders: bool,
        background_shader_mode: limen_core::BackgroundShaderMode,
        compute_at_load: Option<bool>,
        faster_shader_preparation: bool,
        profiles: BTreeMap<String, String>,
        route_states: BTreeMap<String, crate::vm_service::ApiRouteState>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        compatibility_options: BTreeMap<String, GraphicsOptionValue>,
        acknowledged_routes: BTreeMap<String, String>,
    },
    Rejected {
        error: String,
    },
}

fn profiles(
    catalogue: &GraphicsCatalogue,
    preferences: &AppPreferences,
    lane: &str,
) -> BTreeMap<String, String> {
    crate::vm_service::api_profiles(catalogue, preferences, lane)
        .into_iter()
        .map(|(api, stack)| {
            (
                format!("LIMEN_API_{}_PROFILE", api.to_ascii_uppercase()),
                stack.map_or_else(String::new, |stack| stack.graphics_profile.clone()),
            )
        })
        .collect()
}

fn canonical_app_id(title: &str) -> Option<&str> {
    let id = title.strip_prefix("steam-")?;
    let number = id.parse::<u32>().ok()?;
    (number != 0 && number.to_string() == id).then_some(id)
}

fn load_title_preferences(
    store: &PreferencesStore,
    title_id: &str,
) -> Result<Option<limen_core::TitlePreferences>> {
    let path = store.title_preferences_path(title_id)?;
    if let Ok(metadata) = fs::symlink_metadata(&path) {
        anyhow::ensure!(
            metadata.file_type().is_file() && metadata.len() <= 64 * 1024,
            "title preferences must be a regular file no larger than 64 KiB"
        );
    }
    let Some(title) = store.load_title(title_id)? else {
        return Ok(None);
    };
    anyhow::ensure!(
        title.title_id == title_id,
        "title preference identity doesn't match its directory"
    );
    for option in title.graphics.option_values.keys() {
        if !matches!(
            option.as_str(),
            "reported-gpu" | "d3d12-shader-model-66" | "d3d12-claimed-feature-level"
        ) {
            bail!("The {option:?} option applies to all apps. Change it in Settings instead.");
        }
    }
    if !crate::title_recommendations::customized(Some(&title)) {
        return Ok(None);
    }
    Ok(Some(title))
}

/// Games that draw faster than the display only waste power and heat: a
/// 60 Hz Air showed `TrackMania` at 100-150 fps (2026-11-16).
fn frame_rate_limit_hz(options: &BTreeMap<String, GraphicsOptionValue>, refresh_hz: u16) -> u16 {
    match options.get("frame-rate-limit") {
        Some(GraphicsOptionValue::Choice(choice)) if choice == "unlimited" => 0,
        _ => refresh_hz,
    }
}

fn title_route(
    recommendation: Option<&crate::title_recommendations::Recommendation>,
    store: &PreferencesStore,
    title_id: &str,
    catalogue: &GraphicsCatalogue,
    app: &AppPreferences,
    lane: &str,
    capabilities: Option<&limen_core::RuntimeCapabilities>,
) -> Result<Option<TitleRoute>> {
    let Some(title) = load_title_preferences(store, title_id)?.or_else(|| {
        recommendation.map(|r| limen_core::TitlePreferences {
            schema_version: 1,
            title_id: title_id.into(),
            graphics: r.settings.clone(),
        })
    }) else {
        return Ok(None);
    };
    // The shared resolver validates the stored types and catalogue values.
    resolve_graphics_preferences(catalogue, app, Some(&title))?;
    let mut effective = app.clone();
    effective
        .graphics
        .api_stacks
        .extend(title.graphics.api_stacks.clone());
    for id in title.graphics.api_stacks.values() {
        anyhow::ensure!(
            catalogue.stacks.iter().any(|s| &s.id == id),
            "unknown title API route"
        );
    }
    if let Some(id) = &title.graphics.stack {
        let stack = catalogue
            .stacks
            .iter()
            .find(|stack| &stack.id == id)
            .context("unknown title stack")?;
        for api in &stack.requirements.api_families {
            if !title.graphics.api_stacks.contains_key(api) && !stack.api_blockers.contains_key(api)
            {
                effective.graphics.api_stacks.insert(*api, id.clone());
            }
        }
    }
    // Known unavailable choices travel as explicit per-API denials. The guest
    // asks before replacing one; malformed records still reject the title.
    // An option-only record keeps every global per-API route. Only explicit
    // title values travel; absent values continue to inherit session settings.
    let mut selected = profiles(catalogue, &effective, lane);
    let mut states = crate::vm_service::api_route_states(catalogue, &effective, lane);
    for (api, id) in &effective.graphics.api_stacks {
        if let Some(stack) = catalogue.stacks.iter().find(|s| &s.id == id)
            && (!crate::vm_service::desktop_api_route_compatible(app.graphics.desktop, *api, stack)
                || capabilities.is_some_and(|caps| {
                    !catalogue
                        .stack_capability_rejections(stack, caps)
                        .is_empty()
                }))
        {
            let key = format!("LIMEN_API_{}_PROFILE", format!("{api:?}").to_uppercase());
            if let Some(profile) = selected.get_mut(&key) {
                profile.clear();
            }
            if let Some(state) = states.get_mut(&key) {
                state.state = "unavailable";
                state.reason = Some("Choose a setting that works with Desktop graphics.".into());
            }
        }
    }
    Ok(Some(TitleRoute::Profiles {
        cold_draws: crate::cold_compilation::effective_policy(
            catalogue,
            Some(title_id),
            &title.graphics,
        ),
        background_shaders: title.graphics.shader_preparation()
            != limen_core::BackgroundShaderMode::Off,
        background_shader_mode: title.graphics.shader_preparation(),
        compute_at_load: title.graphics.compute_at_load,
        faster_shader_preparation: title
            .graphics
            .faster_shader_preparation
            .unwrap_or(catalogue.compilation_defaults.faster_shader_preparation),
        profiles: selected,
        route_states: states,
        compatibility_options: title.graphics.option_values,
        acknowledged_routes: title
            .graphics
            .acknowledged_routes
            .into_iter()
            .filter_map(|(api, id)| {
                catalogue
                    .stacks
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| (format!("{api:?}").to_lowercase(), s.id.clone()))
            })
            .collect(),
    }))
}

fn title_overrides(
    data_root: &Path,
    store: &PreferencesStore,
    catalogue: &GraphicsCatalogue,
    app: &limen_core::AppPreferences,
    lane: &str,
    capabilities: Option<&limen_core::RuntimeCapabilities>,
) -> Result<BTreeMap<String, TitleRoute>> {
    let mut titles = BTreeMap::new();
    let recommendations = crate::title_recommendations::all(data_root, catalogue, capabilities)?;
    let games = store.titles_directory();
    if games.exists() {
        anyhow::ensure!(
            fs::symlink_metadata(&games)?.file_type().is_dir(),
            "title preference root isn't a regular directory"
        );
        for entry in fs::read_dir(games)? {
            let entry = entry?;
            let title = entry.file_name();
            let Some(title) = title.to_str() else {
                continue;
            };
            let Some(app_id) =
                canonical_app_id(title).or_else(|| valid_executable_id(title).then_some(title))
            else {
                continue;
            };
            let route = if entry.file_type()?.is_dir() {
                match title_route(
                    recommendations.get(title),
                    store,
                    title,
                    catalogue,
                    app,
                    lane,
                    capabilities,
                ) {
                    Ok(Some(route)) => route,
                    Ok(None) => continue,
                    Err(error) => TitleRoute::Rejected {
                        error: format!("{error:#}"),
                    },
                }
            } else {
                TitleRoute::Rejected {
                    error: "title preference directory isn't a regular directory".into(),
                }
            };
            titles.insert(app_id.into(), route);
        }
    }
    for title in recommendations.keys() {
        let Some(id) = canonical_app_id(title)
            .or_else(|| valid_executable_id(title).then_some(title.as_str()))
        else {
            continue;
        };
        if !titles.contains_key(id)
            && let Some(route) = title_route(
                recommendations.get(title),
                store,
                title,
                catalogue,
                app,
                lane,
                capabilities,
            )?
        {
            titles.insert(id.into(), route);
        }
    }
    Ok(titles)
}

fn compilation_lines(
    out: &mut String,
    id: &str,
    faster: bool,
    background: limen_core::BackgroundShaderMode,
    cold: limen_core::ColdDrawPolicy,
) {
    use limen_core::{BackgroundShaderMode, ColdDrawMode};
    use std::fmt::Write as _;
    let skip = cold.mode != ColdDrawMode::Off;
    let flag = |on: bool| if on { "1" } else { "0" };
    let mut values = vec![
        ("LIMEN_FASTER_SHADER_PREPARATION", flag(faster).to_owned()),
        (
            "VN_LIMEN_PIPELINE_CREATE",
            if faster || skip { "tracked" } else { "sync" }.to_owned(),
        ),
        (
            "LIMEN_BACKGROUND_SHADER_PREPARATION",
            flag(background != BackgroundShaderMode::Off).to_owned(),
        ),
        (
            "LIMEN_BACKGROUND_SHADER_MODE",
            background.driver_value().to_owned(),
        ),
        ("VN_LIMEN_DRAW_SKIP", flag(skip).to_owned()),
        ("LIMEN_COLD_DRAW_MODE", cold.mode.driver_value().to_owned()),
        ("LIMEN_COLD_DRAW_WAIT_MS", cold.wait_ms.to_string()),
        (
            "LIMEN_COLD_DRAW_MIN_FRAMES",
            if cold.repeated_targets_only { "2" } else { "0" }.to_owned(),
        ),
        (
            "LIMEN_COLD_DRAW_SKIP_OCCLUSION",
            flag(cold.skip_occlusion).to_owned(),
        ),
    ];
    if skip {
        values.push(("VN_LIMEN_PIPELINE_STATUS", "1".to_owned()));
    }
    for (key, value) in values {
        let _ = writeln!(out, "{id} {key}={value}");
    }
}

/// One `<app ID> <KEY>=<value>` line per choice; `default` lines apply to apps
/// without saved settings, and an app's own lines replace them.
fn linux_title_compilation(
    defaults: &limen_core::CompilationDefaults,
    titles: &BTreeMap<String, TitleRoute>,
    frame_rate_limit_hz: u16,
) -> String {
    // Native Steam tools run inside containers with only a shell guaranteed.
    // Carry the same display limit as the JSON consumed by proton-run.
    let mut out = format!("default LIMEN_FRAME_RATE_LIMIT={frame_rate_limit_hz}\n");
    let off = limen_core::BackgroundShaderMode::Off;
    compilation_lines(
        &mut out,
        "default",
        defaults.faster_shader_preparation,
        off,
        defaults.cold_draws,
    );
    if defaults.warframe_skip_occlusion && !titles.contains_key("230410") {
        let cold = limen_core::ColdDrawPolicy {
            skip_occlusion: true,
            ..defaults.cold_draws
        };
        compilation_lines(
            &mut out,
            "230410",
            defaults.faster_shader_preparation,
            off,
            cold,
        );
    }
    for (id, route) in titles {
        if let TitleRoute::Profiles {
            cold_draws,
            background_shader_mode,
            faster_shader_preparation,
            ..
        } = route
            && id.bytes().all(|c| c.is_ascii_digit())
        {
            compilation_lines(
                &mut out,
                id,
                *faster_shader_preparation,
                *background_shader_mode,
                *cold_draws,
            );
        }
    }
    out
}

fn publish_file(dir: &Path, name: &str, source: &[u8]) -> Result<()> {
    let destination = dir.join(name);
    if fs::read(&destination).is_ok_and(|old| old == source) {
        return Ok(());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    temporary.write_all(source)?;
    temporary
        .as_file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(&destination)
        .map_err(|error| error.error)?;
    Ok(())
}

fn publish_linux_title_compilation(dir: &Path, snapshot: &Snapshot) -> Result<()> {
    let source = linux_title_compilation(
        &snapshot.compilation_defaults,
        &snapshot.titles,
        snapshot.frame_rate_limit_hz,
    );
    publish_file(dir, LINUX_TITLE_COMPILATION_FILE, source.as_bytes())
}

#[must_use]
pub fn valid_executable_id(id: &str) -> bool {
    id.strip_prefix("exe-").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

/// Publish global routes plus all saved Steam overrides as one complete file.
/// Invalid title records reject that title's launch, never select another route.
///
/// # Errors
/// Returns an error on invalid global preferences or snapshot I/O failure.
pub fn publish(
    data_root: &Path,
    disk: &Path,
    catalogue: &GraphicsCatalogue,
) -> Result<crate::vm_service::LiveRoutes> {
    publish_with_capabilities(data_root, disk, catalogue, None)
}

/// # Errors
/// Returns a preference or publication error. Capabilities come from this session.
pub fn publish_with_capabilities(
    data_root: &Path,
    disk: &Path,
    catalogue: &GraphicsCatalogue,
    capabilities: Option<&limen_core::RuntimeCapabilities>,
) -> Result<crate::vm_service::LiveRoutes> {
    use crate::vm_service::{GRAPHICS_ROUTES_FILE, LiveRoutes, guest_settings_dir};
    crate::cold_compilation::publish(data_root, disk)?;
    let store = PreferencesStore::new(data_root.to_owned())?;
    let app = store.load_app()?;
    let dir = guest_settings_dir(disk);
    let Ok(current) = fs::read_to_string(dir.join(GRAPHICS_ROUTES_FILE)) else {
        return Ok(LiveRoutes::NeedsRestart);
    };
    if !current
        .lines()
        .any(|line| line == format!("# desktop={:?}", app.graphics.desktop))
    {
        return Ok(LiveRoutes::NeedsRestart);
    }
    let lane = current
        .lines()
        .find_map(|line| line.strip_prefix("# lane="))
        .context("running routes have no Vulkan lane")?;
    let resolved = resolve_graphics_preferences(catalogue, &app, None)?;
    let stack = catalogue
        .stacks
        .iter()
        .find(|stack| stack.id == resolved.stack)
        .context("unknown global graphics stack")?;
    limen_core::resolve_session_host_vulkan_lane(catalogue, &app, stack)?;
    crate::vm_service::validate_desktop_stack(&app, stack, catalogue)?;
    let destination = dir.join(TITLE_ROUTES_FILE);
    let current_snapshot = match fs::read(&destination) {
        Ok(raw) => Some(raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let generation = current_snapshot
        .as_ref()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(raw).ok())
        .and_then(|value| value["generation"].as_u64())
        .unwrap_or(0);
    // Carry explicit defaults as well as overrides: a live change to actual/off
    // must clear a spoof inherited from the boot environment.
    let mut compatibility_options = BTreeMap::from([
        (
            "reported-gpu".to_owned(),
            GraphicsOptionValue::Choice("actual".into()),
        ),
        (
            "d3d12-shader-model-66".to_owned(),
            GraphicsOptionValue::Boolean(false),
        ),
        (
            "d3d12-claimed-feature-level".to_owned(),
            GraphicsOptionValue::Choice("actual".into()),
        ),
    ]);
    let frame_rate_limit_hz = frame_rate_limit_hz(&resolved.option_values, app.display.refresh_hz);
    compatibility_options.extend(resolved.option_values.into_iter().filter(|(id, _)| {
        matches!(
            id.as_str(),
            "reported-gpu" | "d3d12-shader-model-66" | "d3d12-claimed-feature-level"
        )
    }));
    let mut snapshot = Snapshot {
        schema_version: 3,
        generation,
        lane: lane.to_owned(),
        compilation_defaults: catalogue.compilation_defaults.clone(),
        profiles: profiles(catalogue, &app, lane),
        route_states: crate::vm_service::api_route_states(catalogue, &app, lane),
        compatibility_options,
        frame_rate_limit_hz,
        presentation_defaults: catalogue.presentation_defaults.clone(),
        presentation_apps: catalogue.presentation_apps.clone(),
        titles: BTreeMap::new(),
        failed_routes: crate::game_settings::failed_routes(data_root, catalogue)?,
    };
    snapshot.titles = title_overrides(data_root, &store, catalogue, &app, lane, capabilities)?;
    publish_linux_title_compilation(&dir, &snapshot)?;
    if current_snapshot
        .as_ref()
        .is_some_and(|old| serde_json::to_vec_pretty(&snapshot).is_ok_and(|source| *old == source))
    {
        return Ok(LiveRoutes::Unchanged);
    }
    snapshot.generation = generation
        .checked_add(1)
        .context("graphics policy generation exhausted")?;
    let source = serde_json::to_vec_pretty(&snapshot)?;
    // All validation and fallible preparation precede the single publication.
    let directory = fs::File::open(&dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    temporary.write_all(&source)?;
    temporary
        .as_file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(&destination)
        .map_err(|error| error.error)?;
    if let Err(error) = directory.sync_all() {
        // Rename already delivered the complete generation. Do not report that
        // the running guest retained the old one after a durability warning.
        eprintln!("graphics policy published, but directory sync failed: {error}");
    }
    Ok(LiveRoutes::Applied)
}

/// Publish a Library edit and surface that selected title's rejection to Cocoa.
///
/// # Errors
/// Returns the rejected title's reason or a snapshot publication error.
pub fn publish_selected(
    data_root: &Path,
    disk: &Path,
    title_id: &str,
    catalogue: &GraphicsCatalogue,
) -> Result<crate::vm_service::LiveRoutes> {
    publish_selected_with_capabilities(data_root, disk, title_id, catalogue, None)
}

/// # Errors
/// Returns a malformed title policy or share publication failure.
pub fn publish_selected_with_capabilities(
    data_root: &Path,
    disk: &Path,
    title_id: &str,
    catalogue: &GraphicsCatalogue,
    capabilities: Option<&limen_core::RuntimeCapabilities>,
) -> Result<crate::vm_service::LiveRoutes> {
    let app_id = canonical_app_id(title_id)
        .or_else(|| valid_executable_id(title_id).then_some(title_id))
        .context("Route delivery requires a recognized title ID")?;
    let delivery = publish_with_capabilities(data_root, disk, catalogue, capabilities)?;
    if delivery != crate::vm_service::LiveRoutes::NeedsRestart {
        let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(
            crate::vm_service::guest_settings_dir(disk).join(TITLE_ROUTES_FILE),
        )?)?;
        if let Some(error) = snapshot["titles"][app_id]["error"].as_str() {
            bail!("Your choice was saved, but this game can’t start with it: {error}");
        }
    }
    Ok(delivery)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm_service::{GRAPHICS_ROUTES_FILE, LiveRoutes, guest_settings_dir};
    use limen_core::{DesktopProfile, TitleGraphicsOverrides, TitlePreferences};

    fn catalogue() -> GraphicsCatalogue {
        GraphicsCatalogue::from_toml(include_str!(
            "../../../config/graphics-catalogue-product.toml"
        ))
        .unwrap()
    }

    fn publish(root: &Path, disk: &Path) -> Result<LiveRoutes> {
        super::publish(root, disk, &catalogue())
    }

    fn publish_with_capabilities(
        root: &Path,
        disk: &Path,
        caps: Option<&limen_core::RuntimeCapabilities>,
    ) -> Result<LiveRoutes> {
        super::publish_with_capabilities(root, disk, &catalogue(), caps)
    }

    fn publish_selected(root: &Path, disk: &Path, title: &str) -> Result<LiveRoutes> {
        super::publish_selected(root, disk, title, &catalogue())
    }

    #[test]
    fn publication_keeps_selected_catalogue_presentation_policy_on_every_path() {
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        store.save_app(&app).unwrap();
        let disk = root.path().join("disk.ext4");
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        fs::write(
            share.join(GRAPHICS_ROUTES_FILE),
            format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop),
        )
        .unwrap();
        let read = || -> serde_json::Value {
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap()
        };
        let mut selected = catalogue();
        selected.presentation_defaults.d3d12_overlap = false;
        let mut title = selected.presentation_defaults.clone();
        title.d3d12_overlap = true;
        selected.presentation_apps.insert("2231770".into(), title);
        super::publish(root.path(), &disk, &selected).unwrap();
        assert_eq!(read()["presentation_defaults"]["d3d12_overlap"], false);
        assert_eq!(
            read()["presentation_apps"]["2231770"]["d3d12_overlap"],
            true
        );
        selected.presentation_defaults.d3d12_overlap = true;
        selected
            .presentation_apps
            .get_mut("2231770")
            .unwrap()
            .d3d12_overlap = false;
        super::publish_with_capabilities(root.path(), &disk, &selected, None).unwrap();
        assert_eq!(read()["presentation_defaults"]["d3d12_overlap"], true);
        assert_eq!(
            read()["presentation_apps"]["2231770"]["d3d12_overlap"],
            false
        );
        let generation = read()["generation"].clone();
        assert_eq!(
            super::publish_selected_with_capabilities(
                root.path(),
                &disk,
                "steam-2231770",
                &selected,
                None
            )
            .unwrap(),
            LiveRoutes::Unchanged
        );
        assert_eq!(read()["generation"], generation);
        assert_eq!(
            read()["presentation_apps"]["2231770"]["d3d12_overlap"],
            false
        );
    }

    #[test]
    fn unavailable_title_route_keeps_the_choice_for_the_launch_question() {
        use limen_core::{GraphicsApiFamily, RuntimeCapabilities};
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        store.save_app(&app).unwrap();
        store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-480".into(),
                graphics: TitleGraphicsOverrides {
                    api_stacks: BTreeMap::from([(GraphicsApiFamily::D3d11, "dxmt".into())]),
                    ..Default::default()
                },
            })
            .unwrap();
        let disk = root.path().join("disk.ext4");
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        fs::write(
            share.join(GRAPHICS_ROUTES_FILE),
            format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop),
        )
        .unwrap();
        let caps =
            RuntimeCapabilities::from_toml(include_str!("../../../examples/capabilities.toml"))
                .unwrap()
                .selection_projection();
        publish_with_capabilities(root.path(), &disk, Some(&caps)).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap();
        assert_eq!(
            snapshot["titles"]["480"]["profiles"]["LIMEN_API_D3D11_PROFILE"],
            ""
        );
        assert_eq!(
            snapshot["titles"]["480"]["route_states"]["LIMEN_API_D3D11_PROFILE"]["requested"],
            "dxmt"
        );
        assert_eq!(
            store
                .load_title("steam-480")
                .unwrap()
                .unwrap()
                .graphics
                .api_stacks[&GraphicsApiFamily::D3d11],
            "dxmt"
        );
    }

    #[test]
    fn steam_snapshot_applies_override_and_live_revert_without_changing_global_routes() {
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        app.graphics
            .api_stacks
            .insert(limen_core::GraphicsApiFamily::D3d11, "dxvk-moltenvk".into());
        store.save_app(&app).unwrap();
        let disk = root.path().join("machine.ext4"); // Never opened or mounted.
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        let global = format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop);
        fs::write(share.join(GRAPHICS_ROUTES_FILE), &global).unwrap();
        store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-12210".into(),
                graphics: TitleGraphicsOverrides {
                    stack: Some("dxvk-kosmickrisp".into()),
                    ..TitleGraphicsOverrides::default()
                },
            })
            .unwrap();
        assert_eq!(publish(root.path(), &disk).unwrap(), LiveRoutes::Applied);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap();
        assert_eq!(
            snapshot["titles"]["12210"]["profiles"]["LIMEN_API_D3D11_PROFILE"],
            "dxvk-kosmickrisp"
        );
        assert_eq!(
            snapshot["profiles"]["LIMEN_API_D3D11_PROFILE"],
            "dxvk-moltenvk"
        );
        assert_eq!(snapshot["schema_version"], 3);
        assert_eq!(snapshot["generation"], 1);
        assert_eq!(snapshot["lane"], "kosmickrisp");
        assert_eq!(
            snapshot["route_states"]["LIMEN_API_D3D11_PROFILE"]["state"],
            "selected"
        );
        // Older preferences inherited D3D8–10 from D3D11. A catalogue blocker
        // now travels as a denial and reason, not an empty value to default.
        for api in ["D3D8", "D3D9", "D3D10"] {
            let key = format!("LIMEN_API_{api}_PROFILE");
            assert_eq!(snapshot["profiles"][&key], "");
            assert_eq!(snapshot["route_states"][&key]["state"], "unsupported");
            assert!(
                snapshot["route_states"][&key]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("MoltenVK")
            );
        }
        assert_eq!(
            snapshot["route_states"]["LIMEN_API_OPENGL_PROFILE"]["state"],
            "inherited"
        );
        assert_eq!(publish(root.path(), &disk).unwrap(), LiveRoutes::Unchanged);
        assert_eq!(
            fs::read_to_string(share.join(GRAPHICS_ROUTES_FILE)).unwrap(),
            global
        );
        store.remove_title("steam-12210").unwrap();
        publish(root.path(), &disk).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap();
        assert_eq!(
            snapshot["titles"]["12210"]["profiles"]["LIMEN_API_D3D9_PROFILE"],
            "dxvk-kosmickrisp"
        );
        assert_eq!(snapshot["generation"], 2);
        let mut changed = app;
        changed.graphics.desktop = DesktopProfile::VirglCgl;
        store.save_app(&changed).unwrap();
        assert_eq!(
            publish(root.path(), &disk).unwrap(),
            LiveRoutes::NeedsRestart
        );
    }

    #[test]
    fn linux_title_compilation_matches_what_proton_launches_receive() {
        use limen_core::{BackgroundShaderMode, ColdDrawMode, ColdDrawPolicy};
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        store.save_app(&app).unwrap();
        let disk = root.path().join("machine.ext4");
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        let global = format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop);
        fs::write(share.join(GRAPHICS_ROUTES_FILE), &global).unwrap();
        store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-440".into(),
                graphics: TitleGraphicsOverrides {
                    faster_shader_preparation: Some(false),
                    background_shader_mode: Some(BackgroundShaderMode::Auto),
                    cold_draws: Some(ColdDrawPolicy {
                        mode: ColdDrawMode::Bounded,
                        wait_ms: 20,
                        repeated_targets_only: true,
                        skip_occlusion: false,
                    }),
                    ..TitleGraphicsOverrides::default()
                },
            })
            .unwrap();
        publish(root.path(), &disk).unwrap();
        let flat = fs::read_to_string(share.join(LINUX_TITLE_COMPILATION_FILE)).unwrap();
        assert!(flat.contains(&format!(
            "default LIMEN_FRAME_RATE_LIMIT={}\n",
            app.display.refresh_hz
        )));
        let routes =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guest/runtime/limen-title-routes");
        for id in ["440", "380840", "230410"] {
            let mut expected = BTreeMap::new();
            for owner in ["default", id] {
                for line in flat.lines() {
                    let (line_id, assignment) = line.split_once(' ').unwrap();
                    if line_id == owner {
                        let (key, value) = assignment.split_once('=').unwrap();
                        expected.insert(key.to_owned(), value.to_owned());
                    }
                }
            }
            let output = std::process::Command::new("python3")
                .arg("-I")
                .arg(&routes)
                .arg(share.join(TITLE_ROUTES_FILE))
                .arg(id)
                .env("HOME", root.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let mut actual = BTreeMap::new();
            for line in String::from_utf8(output.stdout).unwrap().lines() {
                let (key, value) = line
                    .strip_prefix("export ")
                    .unwrap()
                    .split_once('=')
                    .unwrap();
                if expected.contains_key(key) {
                    actual.insert(key.to_owned(), value.trim_matches('\'').to_owned());
                }
            }
            assert_eq!(actual, expected, "app {id}");
        }
        assert!(flat.contains("440 LIMEN_COLD_DRAW_MODE=bounded\n"));
        assert!(flat.contains("default LIMEN_COLD_DRAW_MODE=skip-until-ready\n"));
        app.graphics.option_values.insert(
            "frame-rate-limit".to_owned(),
            GraphicsOptionValue::Choice("unlimited".to_owned()),
        );
        store.save_app(&app).unwrap();
        publish(root.path(), &disk).unwrap();
        let flat = fs::read_to_string(share.join(LINUX_TITLE_COMPILATION_FILE)).unwrap();
        assert!(flat.contains("default LIMEN_FRAME_RATE_LIMIT=0\n"));
    }

    #[test]
    fn steam_title_compatibility_options_do_not_require_a_stack_or_change_session_defaults() {
        use limen_core::{GraphicsApiFamily, GraphicsOptionValue};

        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        app.graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxvk-moltenvk".into());
        app.graphics.option_values.insert(
            "reported-gpu".into(),
            GraphicsOptionValue::Choice("amd-rx-6800".into()),
        );
        store.save_app(&app).unwrap();
        let disk = root.path().join("machine.ext4");
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        let global = format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop);
        fs::write(share.join(GRAPHICS_ROUTES_FILE), &global).unwrap();
        let mut title = TitlePreferences {
            schema_version: 1,
            title_id: "steam-7".into(),
            graphics: TitleGraphicsOverrides {
                stack: None,
                cold_draws: None,
                background_shaders: false,
                background_shader_mode: None,
                compute_at_load: None,
                faster_shader_preparation: None,
                api_stacks: BTreeMap::new(),
                acknowledged_routes: BTreeMap::new(),
                option_values: BTreeMap::from([
                    (
                        "reported-gpu".into(),
                        GraphicsOptionValue::Choice("actual".into()),
                    ),
                    (
                        "d3d12-shader-model-66".into(),
                        GraphicsOptionValue::Boolean(false),
                    ),
                    (
                        "d3d12-claimed-feature-level".into(),
                        GraphicsOptionValue::Choice("12_1".into()),
                    ),
                ]),
            },
        };
        store.save_title(&title).unwrap();
        publish_selected(root.path(), &disk, "steam-7").unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap();
        assert_eq!(snapshot["schema_version"], 3);
        assert_eq!(
            snapshot["compatibility_options"]["reported-gpu"],
            "amd-rx-6800"
        );
        assert_eq!(
            snapshot["compatibility_options"]["d3d12-shader-model-66"],
            false
        );
        assert_eq!(
            snapshot["compatibility_options"]["d3d12-claimed-feature-level"],
            "actual"
        );
        let selected = &snapshot["titles"]["7"];
        assert_eq!(selected["profiles"], snapshot["profiles"]);
        assert_eq!(selected["compatibility_options"]["reported-gpu"], "actual");
        assert_eq!(
            selected["compatibility_options"]["d3d12-shader-model-66"],
            false
        );
        assert_eq!(
            selected["compatibility_options"]["d3d12-claimed-feature-level"],
            "12_1"
        );
        assert_eq!(store.load_app().unwrap(), app);
        assert_eq!(
            fs::read_to_string(share.join(GRAPHICS_ROUTES_FILE)).unwrap(),
            global
        );

        // Per-title process options cannot smuggle a session renderer setting
        // through this launch-only delivery path.
        title.title_id = "steam-8".into();
        title
            .graphics
            .option_values
            .insert("drawable-count".into(), GraphicsOptionValue::Integer(3));
        store.save_title(&title).unwrap();
        assert!(publish_selected(root.path(), &disk, "steam-8").is_err());
        store.remove_title("steam-7").unwrap();
        publish(root.path(), &disk).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap();
        assert_eq!(snapshot["schema_version"], 3);
        assert!(snapshot["titles"]["7"].is_null());
        assert!(snapshot["titles"]["8"]["error"].is_string());
    }

    #[test]
    fn invalid_or_failed_policy_preparation_keeps_the_complete_published_generation() {
        use limen_core::GraphicsApiFamily;

        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        app.graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxvk-moltenvk".into());
        store.save_app(&app).unwrap();
        let disk = root.path().join("machine.ext4");
        assert_eq!(
            publish(root.path(), &disk).unwrap(),
            LiveRoutes::NeedsRestart
        );
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        let boot = format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop);
        fs::write(share.join(GRAPHICS_ROUTES_FILE), &boot).unwrap();
        publish(root.path(), &disk).unwrap();
        let destination = share.join(TITLE_ROUTES_FILE);
        let previous = fs::read(&destination).unwrap();

        app.graphics
            .api_stacks
            .insert(GraphicsApiFamily::OpenGl, "wined3d-gl".into());
        store.save_app(&app).unwrap();
        assert!(publish(root.path(), &disk).is_err());
        assert_eq!(fs::read(&destination).unwrap(), previous);
        assert_eq!(
            fs::read_to_string(share.join(GRAPHICS_ROUTES_FILE)).unwrap(),
            boot
        );

        app.graphics.api_stacks.remove(&GraphicsApiFamily::OpenGl);
        store.save_app(&app).unwrap();
        // A later title enumeration failure cannot publish globals separately.
        fs::write(store.titles_directory(), "not a directory").unwrap();
        assert!(publish(root.path(), &disk).is_err());
        assert_eq!(fs::read(&destination).unwrap(), previous);
        fs::remove_file(store.titles_directory()).unwrap();

        let mut exhausted: serde_json::Value = serde_json::from_slice(&previous).unwrap();
        exhausted["generation"] = u64::MAX.into();
        let exhausted = serde_json::to_vec_pretty(&exhausted).unwrap();
        fs::write(&destination, &exhausted).unwrap();
        app.graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxvk-kosmickrisp".into());
        store.save_app(&app).unwrap();
        assert!(publish(root.path(), &disk).is_err());
        assert_eq!(fs::read(&destination).unwrap(), exhausted);
        assert_eq!(
            fs::read_to_string(share.join(GRAPHICS_ROUTES_FILE)).unwrap(),
            boot
        );
    }

    #[test]
    fn malformed_title_is_a_rejection_record_and_cannot_replace_another_titles_route() {
        let root = tempfile::tempdir().unwrap();
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        let store = PreferencesStore::new(root.path().to_owned()).unwrap();
        store.save_app(&app).unwrap();
        let disk = root.path().join("machine.ext4");
        let share = guest_settings_dir(&disk);
        fs::create_dir_all(&share).unwrap();
        fs::write(
            share.join(GRAPHICS_ROUTES_FILE),
            format!("# desktop={:?}\n# lane=kosmickrisp\n", app.graphics.desktop),
        )
        .unwrap();
        for name in [
            "steam-7",
            "steam-0007",
            "steam-0",
            "steam-4294967296",
            "portable-title",
        ] {
            let dir = root.path().join("games").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("preferences.toml"), "bad syntax").unwrap();
        }
        publish(root.path(), &disk).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(share.join(TITLE_ROUTES_FILE)).unwrap()).unwrap();
        assert_eq!(
            snapshot["titles"].as_object().unwrap().len(),
            1 + crate::title_recommendations::title_ids(root.path()).len()
        );
        assert!(snapshot["titles"]["7"]["error"].is_string());
        assert!(publish_selected(root.path(), &disk, "steam-7").is_err());
        assert_eq!(
            publish_selected(root.path(), &disk, "steam-8").unwrap(),
            LiveRoutes::Unchanged
        );
    }

    #[test]
    fn frame_rate_limit_matches_the_display_unless_unlimited() {
        let mut options = BTreeMap::new();
        assert_eq!(frame_rate_limit_hz(&options, 60), 60);
        options.insert(
            "frame-rate-limit".to_owned(),
            GraphicsOptionValue::Choice("display".into()),
        );
        assert_eq!(frame_rate_limit_hz(&options, 120), 120);
        options.insert(
            "frame-rate-limit".to_owned(),
            GraphicsOptionValue::Choice("unlimited".into()),
        );
        assert_eq!(frame_rate_limit_hz(&options, 60), 0);
    }
}
