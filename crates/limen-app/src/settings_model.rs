//! Native Settings state backed solely by `limen-core` preferences.

use crate::bundle_resources::BundleResources;
use crate::settings_resources::{HostResources, choices};
use anyhow::{Context, Result, bail};
use limen_core::{
    AppPreferences, ClipboardSharing, FexCachePolicy, GraphicsCatalogue, GraphicsOption,
    GraphicsOptionValue, PreferencesStore, ResizePolicy, RetinaScale, resolve_graphics_preferences,
};
use std::path::{Path, PathBuf};

const DISPLAY_PRESETS: &[(u16, u16)] = &[(1280, 720), (1920, 1080), (2560, 1440)];
const REFRESH_PRESETS: &[u16] = &[30, 60, 120];
pub const API_FAMILIES: [limen_core::GraphicsApiFamily; 7] = [
    limen_core::GraphicsApiFamily::D3d8,
    limen_core::GraphicsApiFamily::D3d9,
    limen_core::GraphicsApiFamily::D3d10,
    limen_core::GraphicsApiFamily::D3d11,
    limen_core::GraphicsApiFamily::D3d12,
    limen_core::GraphicsApiFamily::Vulkan,
    limen_core::GraphicsApiFamily::OpenGl,
];
/// Linux disk sizes in GiB. The disk only grows; 32 is the size it's built at.
pub(crate) const DISK_SIZE_PRESETS: [u32; 6] = [32, 64, 128, 256, 512, 1024];
/// The smallest and largest Linux disk Settings accepts, in GiB. The window
/// also caps it at the Mac drive's size (`storage_capacity::largest_disk_gib`).
pub const DISK_SIZE_MIN_GIB: u32 = limen_core::MIN_DISK_GIB;
pub const DISK_SIZE_MAX_GIB: u32 = limen_core::MAX_DISK_GIB;

/// A catalogue option in the form the native Settings view needs to render it.
///
/// The option remains typed all the way through `select_graphics_option`; the
/// strings here are labels only, never raw environment-variable values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsOptionSetting {
    pub id: String,
    pub label: String,
    pub description: String,
    pub values: Vec<String>,
    pub selected_index: usize,
    pub supported: bool,
    pub restart_required: bool,
}

/// Controller-facing Settings data. It has no `AppKit`, VMM, or disk ownership.
/// The window merely edits this state and saves it through `PreferencesStore`.
pub struct SettingsModel {
    store: PreferencesStore,
    catalogue: GraphicsCatalogue,
    preferences: AppPreferences,
    capabilities: Option<limen_core::RuntimeCapabilities>,
    prerelease: Option<serde_json::Value>,
    host: HostResources,
    // Invalid resource fields are displayed verbatim. Valid placeholders used
    // by the graphics resolver cannot be saved/launched until corrected.
    invalid_resources: [Option<String>; 3],
    bundled_cgl: bool,
}

impl SettingsModel {
    #[must_use]
    pub fn catalogue(&self) -> &GraphicsCatalogue {
        &self.catalogue
    }
    /// Preview title choices through the exact Settings availability guards.
    #[must_use]
    pub fn with_title(mut self, title: Option<&limen_core::TitlePreferences>) -> Self {
        if let Some(title) = title {
            let mut overrides = std::collections::BTreeMap::new();
            if let Some(id) = &title.graphics.stack
                && let Some(stack) = self.catalogue.stacks.iter().find(|s| &s.id == id)
            {
                for api in &stack.requirements.api_families {
                    if !stack.api_blockers.contains_key(api) {
                        overrides.insert(*api, id.clone());
                    }
                }
            }
            overrides.extend(title.graphics.api_stacks.clone());
            for (api, id) in &overrides {
                if self.catalogue.stacks.iter().any(|s| {
                    &s.id == id
                        && s.launchable
                        && s.requirements.api_families.contains(api)
                        && !s.api_blockers.contains_key(api)
                        && crate::vm_service::desktop_api_route_compatible(
                            self.preferences.graphics.desktop,
                            *api,
                            s,
                        )
                }) {
                    self.preferences
                        .graphics
                        .api_stacks
                        .insert(*api, id.clone());
                }
            }
        }
        self
    }
    pub fn set_capabilities(&mut self, capabilities: Option<&limen_core::RuntimeCapabilities>) {
        self.capabilities = capabilities.cloned();
    }

    /// Fill missing API choices using the report's supported defaults.
    /// A report can be incomplete or describe a different runtime. It must
    /// never replace an explicit saved choice merely because that choice is
    /// unavailable now. Launch and picker validation still report availability.
    /// No report means no change, and a failed save restores all preferences.
    /// # Errors
    /// Returns preference-validation or persistence failures.
    pub fn repair_unsupported_api_choices(&mut self) -> Result<Option<String>> {
        if self.capabilities.is_none() {
            return Ok(None);
        }
        let previous = self.preferences.clone();
        let mut changed = Vec::new();
        for (api, default) in FRESH_API_STACKS {
            let choices = self.api_stack_choices(api);
            let saved = self.preferences.graphics.stack_for_api(api);
            if saved.is_some() || choices.is_empty() {
                continue;
            }
            let recommended: Vec<_> = choices
                .iter()
                .filter(|s| crate::vm_service::api_route_warning(api, &s.id).is_none())
                .collect();
            let Some(replacement) = recommended
                .iter()
                .find(|s| s.id == default)
                .or_else(|| recommended.first())
            else {
                continue;
            };
            let id = replacement.id.clone();
            self.preferences.graphics.api_stacks.insert(api, id);
            changed.push(api_display_name(api));
        }
        if changed.is_empty() {
            return Ok(None);
        }
        if let Err(error) = self.save() {
            self.preferences = previous;
            return Err(error);
        }
        Ok(Some(format!(
            "{} reset to supported defaults.",
            changed.join(", ")
        )))
    }
    /// Each picker names a complete implemented path. No API choice modifies
    /// the separately selected desktop profile.
    #[must_use]
    pub fn api_stack_choices(
        &self,
        api: limen_core::GraphicsApiFamily,
    ) -> Vec<&limen_core::GraphicsStack> {
        if self.api_unavailable_reason(api).is_some() {
            return Vec::new();
        }
        self.api_stack_entries(api)
            .into_iter()
            .filter(|stack| self.api_stack_rejection(api, stack).is_none())
            .collect()
    }

    /// All catalogue routes for diagnostic inventories, never picker indices.
    #[must_use]
    pub fn api_stack_entries(
        &self,
        _api: limen_core::GraphicsApiFamily,
    ) -> Vec<&limen_core::GraphicsStack> {
        self.catalogue.stacks.iter().collect()
    }

    #[must_use]
    pub fn api_stack_rejection(
        &self,
        api: limen_core::GraphicsApiFamily,
        stack: &limen_core::GraphicsStack,
    ) -> Option<String> {
        if let Some(reason) = self.api_unavailable_reason(api) {
            return Some(reason.to_owned());
        }
        if stack.host_target == "cgl" && !self.bundled_cgl {
            return Some("not included in this app".into());
        }
        if !stack.requirements.api_families.contains(&api) {
            return Some("doesn’t support this API".to_owned());
        }
        if !crate::vm_service::player_api_route(stack, api) {
            return Some("Choose another graphics option.".into());
        }
        if !stack.launchable {
            return Some(
                stack
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| "not available yet".to_owned()),
            );
        }
        if let Some(reason) = stack.api_blockers.get(&api) {
            return Some(reason.clone());
        }
        if self
            .restricted_api_stacks()
            .is_some_and(|stacks| stacks[api_key(api)].as_str() != Some(stack.id.as_str()))
        {
            return Some("not available in this version".to_owned());
        }
        if !self.api_choice_is_session_compatible(api, stack) {
            return Some("needs different Desktop graphics".to_owned());
        }
        let Some(capabilities) = &self.capabilities else {
            // The catalogue and shipped-resource guards above are useful
            // before the first boot too. A report refines these provisional
            // choices; launching still requires capabilities.
            let saved = self.preferences.graphics.stack_for_api(api);
            let default = FRESH_API_STACKS
                .iter()
                .find(|(key, _)| *key == api)
                .map(|(_, id)| *id);
            return (Some(stack.id.as_str()) != saved && Some(stack.id.as_str()) != default)
                .then(|| "start Limen to check availability".into());
        };
        let reasons = self
            .catalogue
            .stack_capability_rejections(stack, capabilities);
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }

    #[must_use]
    pub fn api_unavailable_reason(
        &self,
        api: limen_core::GraphicsApiFamily,
    ) -> Option<&'static str> {
        if self
            .restricted_api_stacks()
            .is_some_and(|stacks| stacks[api_key(api)].is_null())
        {
            return Some("Not available in this version");
        }
        None
    }

    fn api_choice_is_session_compatible(
        &self,
        api: limen_core::GraphicsApiFamily,
        stack: &limen_core::GraphicsStack,
    ) -> bool {
        use limen_core::DesktopProfile;
        let desktop = self.preferences.graphics.desktop;
        // A VirGL route needs its own desktop's host GL. Neptune currently
        // passes the live input/resize check on Zink; Venus can use either desktop.
        if desktop != DesktopProfile::Unselected
            && !crate::vm_service::desktop_api_route_compatible(desktop, api, stack)
        {
            return false;
        }
        let mut preferences = self.preferences.clone();
        Self::assign_api_stack(&mut preferences, api, Some(stack.id.clone()));
        limen_core::resolve_graphics_preferences(&self.catalogue, &preferences, None)
            .ok()
            .and_then(|selection| {
                self.catalogue
                    .stacks
                    .iter()
                    .find(|s| s.id == selection.stack)
            })
            .is_some_and(|launch| {
                (preferences.graphics.desktop == limen_core::DesktopProfile::Unselected
                    || crate::vm_service::validate_desktop_stack(
                        &preferences,
                        launch,
                        &self.catalogue,
                    )
                    .is_ok())
                    && limen_core::resolve_session_host_vulkan_lane(
                        &self.catalogue,
                        &preferences,
                        launch,
                    )
                    .is_ok()
            })
    }

    fn assign_api_stack(
        preferences: &mut AppPreferences,
        api: limen_core::GraphicsApiFamily,
        id: Option<String>,
    ) {
        if let Some(id) = id {
            preferences.graphics.api_stacks.insert(api, id);
        } else {
            preferences.graphics.api_stacks.remove(&api);
        }
    }

    #[must_use]
    pub fn selected_desktop_index(&self) -> usize {
        match self.preferences.graphics.desktop {
            limen_core::DesktopProfile::Unselected => 0,
            limen_core::DesktopProfile::VirglAngle => 1,
            limen_core::DesktopProfile::VirglCgl => 2,
            limen_core::DesktopProfile::ZinkVenusKosmickrisp => 3,
        }
    }

    #[must_use]
    pub fn desktop_labels() -> [&'static str; 4] {
        [
            "Choose Desktop graphics",
            "OpenGL 2.1 (Most compatible)",
            "OpenGL 4.1 · Apple OpenGL",
            "Vulkan · KosmicKrisp",
        ]
    }

    #[must_use]
    pub fn desktop_choices(&self) -> Vec<usize> {
        let Some(capabilities) = &self.capabilities else {
            let saved = self.selected_desktop_index();
            return if saved == 0 || (saved == 2 && !self.bundled_cgl) {
                Vec::new()
            } else {
                vec![saved]
            };
        };
        [
            (1, "wined3d-gl"),
            (2, "virgl-cgl"),
            (3, "wined3d-zink-kosmickrisp"),
        ]
        .into_iter()
        .filter(|(index, id)| {
            (*index != 2 || self.bundled_cgl)
                && self.choice_unavailable_reason("desktop", *index).is_none()
                && self
                    .catalogue
                    .stacks
                    .iter()
                    .find(|s| s.id == *id)
                    .is_some_and(|s| {
                        s.launchable
                            && self
                                .catalogue
                                .stack_capability_rejections(s, capabilities)
                                .is_empty()
                    })
        })
        .map(|(index, _)| index)
        .collect()
    }

    #[must_use]
    pub fn desktop_choice_labels(&self) -> Vec<&'static str> {
        self.desktop_choices()
            .iter()
            .map(|index| Self::desktop_labels()[*index])
            .collect()
    }

    #[must_use]
    pub fn selected_desktop_choice_index(&self) -> Option<usize> {
        self.desktop_choices()
            .iter()
            .position(|index| *index == self.selected_desktop_index())
    }

    /// # Errors
    /// Rejects an index outside the currently supported desktop profiles.
    pub fn select_desktop_choice(&mut self, index: usize) -> Result<()> {
        let profile = *self
            .desktop_choices()
            .get(index)
            .context("no supported desktop profile")?;
        self.switch_desktop_profile(profile)
    }

    /// Read-only inventory from the same model used to populate Settings.
    /// Eligibility is not a qualification result: callers must record live
    /// acceptance separately, using capabilities from the selected runtime.
    ///
    /// # Errors
    /// Returns an error if the selected stack's options cannot be resolved.
    pub fn acceptance_inventory(&self) -> Result<serde_json::Value> {
        use limen_core::GraphicsApiFamily;
        let api_rows: Vec<_> = [
            GraphicsApiFamily::D3d8,
            GraphicsApiFamily::D3d9,
            GraphicsApiFamily::D3d10,
            GraphicsApiFamily::D3d11,
            GraphicsApiFamily::Vulkan,
            GraphicsApiFamily::OpenGl,
            GraphicsApiFamily::D3d12,
        ]
        .into_iter()
        .map(|api| {
            let choices: Vec<_> = self
                .api_stack_entries(api)
                .into_iter()
                .map(|stack| {
                    serde_json::json!({"id": stack.id, "host_target": stack.host_target,
                    "transport": stack.transport, "api_families": stack.requirements.api_families,
                    "status": stack.status, "selectable": self.api_stack_rejection(api, stack).is_none(),
                    "disabled_reason": self.api_stack_rejection(api, stack)})
                })
                .collect();
            serde_json::json!({"api": api, "labels": self.api_stack_labels(api),
                "disabled_reason": self.api_unavailable_reason(api),
                "enabled": !self.api_stack_choices(api).is_empty(), "choices": choices})
        })
        .collect();
        let options: Vec<_> = self
            .graphics_option_settings()?
            .into_iter()
            .map(|option| {
                let availability: Vec<_> = (0..option.values.len()).map(|index| {
                    let reason = self.choice_unavailable_reason(&option.id, index);
                    serde_json::json!({"index": index, "enabled": option.supported && reason.is_none(), "disabled_reason": reason})
                }).collect();
                serde_json::json!({"id": option.id, "values": option.values,
                "enabled": option.supported, "value_availability": availability,
                "restart_required": option.restart_required})
            })
            .collect();
        Ok(serde_json::json!({
            "preferences": self.preferences,
            "capabilities_supplied": self.capabilities.is_some(),
            "desktop": Self::desktop_labels(), "visible_desktop_indices": self.desktop_choices(), "api_rows": api_rows, "options": options,
            "resolution": self.resolution_choice_labels(), "retina": Self::retina_scale_labels(),
            "fullscreen": Self::fullscreen_labels(), "resize": Self::resize_policy_labels(),
            "refresh_target": Self::refresh_target_labels(), "cpu_cores": self.cpu_labels(), "memory_mib": self.memory_labels(), "graphics_memory": self.graphics_memory_labels(), "resource_notice": self.resource_notice(), "disk_size": self.disk_size_choice_labels(),
            "network_audio_input": Self::enabled_labels(), "clipboard": Self::clipboard_labels(),
            "fex_cache": Self::fex_cache_policy_labels(), "game_logs": Self::game_log_labels(),
            "sharing": {"access": Self::shared_folder_access_labels(), "maximum_folders": 8},
            "no_separate_ui_picker": ["host driver lane", "objective"],
            "qualified": false
            ,"prerelease_policy": self.prerelease
        }))
    }

    /// # Errors
    /// Rejects unknown desktop choices. Zink glamor is not qualified yet.
    pub fn select_desktop_profile(&mut self, index: usize) -> Result<()> {
        self.preferences.graphics.desktop = match index {
            0 => limen_core::DesktopProfile::Unselected,
            1 => limen_core::DesktopProfile::VirglAngle,
            2 => limen_core::DesktopProfile::VirglCgl,
            3 => limen_core::DesktopProfile::ZinkVenusKosmickrisp,
            _ => anyhow::bail!("unknown desktop profile"),
        };
        Ok(())
    }

    /// Change only routes whose `VirGL` host cannot serve the new desktop.
    /// Independent API choices and compatibility options remain intact.
    ///
    /// # Errors
    /// Rejects unknown indices or an invalid resulting graphics selection.
    pub fn switch_desktop_profile(&mut self, index: usize) -> Result<()> {
        use limen_core::{DesktopProfile, GraphicsApiFamily};
        self.select_desktop_profile(index)?;
        let desktop = self.preferences.graphics.desktop;
        if desktop == DesktopProfile::Unselected {
            return Ok(());
        }
        let gl = match desktop {
            DesktopProfile::VirglCgl => "virgl-cgl",
            DesktopProfile::ZinkVenusKosmickrisp => "wined3d-zink-kosmickrisp",
            DesktopProfile::VirglAngle => "wined3d-gl",
            DesktopProfile::Unselected => unreachable!(),
        };
        for (api, id) in &mut self.preferences.graphics.api_stacks {
            let stack = self
                .catalogue
                .stacks
                .iter()
                .find(|stack| stack.id == *id)
                .with_context(|| format!("Unknown saved route {id}"))?;
            if !crate::vm_service::desktop_api_route_compatible(desktop, *api, stack) {
                if *api == GraphicsApiFamily::OpenGl {
                    gl
                } else {
                    "dxvk-kosmickrisp"
                }
                .clone_into(id);
            }
        }
        crate::vm_service::validate_desktop_stack(
            &self.preferences,
            self.selected_graphics_stack()?,
            &self.catalogue,
        )?;
        limen_core::resolve_session_host_vulkan_lane(
            &self.catalogue,
            &self.preferences,
            self.selected_graphics_stack()?,
        )?;
        Ok(())
    }

    /// Describe exactly which saved routes a desktop change adjusted.
    #[must_use]
    pub fn desktop_switch_summary(&self, previous: &AppPreferences) -> Option<String> {
        if previous.graphics.desktop == self.preferences.graphics.desktop {
            return None;
        }
        let apis: Vec<_> = self
            .preferences
            .graphics
            .api_stacks
            .iter()
            .filter(|(api, id)| previous.graphics.api_stacks.get(api) != Some(id))
            .map(|(api, _)| api_display_name(*api))
            .collect();
        (!apis.is_empty()).then(|| format!("{} reset to match Desktop graphics.", apis.join(", ")))
    }

    #[must_use]
    pub fn api_stack_labels(&self, api: limen_core::GraphicsApiFamily) -> Vec<String> {
        let choices = self.api_stack_choices(api);
        if choices.is_empty() {
            return Vec::new();
        }
        choices
            .iter()
            .map(|stack| api_stack_label(api, stack))
            .collect()
    }

    #[must_use]
    /// One-based model index; zero means no supported saved selection. Native
    /// pickers contain concrete choices only and translate this at the edge.
    pub fn selected_api_stack_index(&self, api: limen_core::GraphicsApiFamily) -> usize {
        let id = self.preferences.graphics.stack_for_api(api);
        self.api_stack_choices(api)
            .iter()
            .position(|stack| Some(stack.id.as_str()) == id)
            .map_or(0, |index| index + 1)
    }

    /// # Errors
    /// Rejects stale picker indices and incompatible session host drivers.
    pub fn select_api_stack(
        &mut self,
        api: limen_core::GraphicsApiFamily,
        index: usize,
    ) -> Result<()> {
        if self.api_stack_choices(api).is_empty() {
            bail!("Start Limen to check graphics support.");
        }
        let id = if index == 0 {
            None
        } else {
            Some(
                self.api_stack_choices(api)
                    .get(index - 1)
                    .context("no implemented stack for this API")?
                    .id
                    .clone(),
            )
        };
        if self.preferences.graphics.api_stacks.get(&api) == id.as_ref() {
            return Ok(());
        }
        if let Some(id) = &id {
            let stack = self
                .catalogue
                .stacks
                .iter()
                .find(|s| &s.id == id)
                .context("unknown route")?;
            if let Some(reason) = self.api_stack_rejection(api, stack) {
                bail!("{reason}");
            }
        }
        let previous = self.preferences.clone();
        Self::assign_api_stack(&mut self.preferences, api, id);
        let result = self.selected_graphics_stack().and_then(|stack| {
            if self.preferences.graphics.desktop != limen_core::DesktopProfile::Unselected {
                crate::vm_service::validate_desktop_stack(
                    &self.preferences,
                    stack,
                    &self.catalogue,
                )?;
            }
            limen_core::resolve_session_host_vulkan_lane(&self.catalogue, &self.preferences, stack)
                .map_err(Into::into)
        });
        if let Err(error) = result {
            self.preferences = previous;
            return Err(error);
        }
        Ok(())
    }
    /// Open global preferences below an absolute Application Support directory.
    ///
    /// # Errors
    ///
    /// Returns an error for unreadable/invalid catalogue or preferences data,
    /// or for a relative application-support root.
    pub fn open(application_support: PathBuf, catalogue_path: &Path) -> Result<Self> {
        Self::open_with_host(
            application_support,
            catalogue_path,
            HostResources::detect()?,
        )
    }

    fn open_with_host(
        application_support: PathBuf,
        catalogue_path: &Path,
        host: HostResources,
    ) -> Result<Self> {
        let store = PreferencesStore::new(application_support)?;
        let catalogue_source = std::fs::read_to_string(catalogue_path).with_context(|| {
            format!(
                "could not read graphics catalogue {}",
                catalogue_path.display()
            )
        })?;
        let catalogue = GraphicsCatalogue::from_toml(&catalogue_source)?;
        let bundled_cgl = catalogue_path
            .ancestors()
            .nth(3)
            .filter(|contents| contents.join("MacOS/Limen").is_file())
            .is_none_or(|contents| {
                BundleResources::from_executable(&contents.join("MacOS/Limen"))
                    .is_ok_and(|resources| resources.cgl_launch_artifacts().is_ok())
            });
        let policy_path = catalogue_path.with_file_name("prerelease-settings.json");
        let prerelease = if policy_path.is_file() {
            Some(serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(policy_path)?,
            )?)
        } else {
            None
        };
        let (mut preferences, invalid_resources) = load_resource_preferences(&store)?;
        if !store.app_preferences_path().exists() {
            preferences = fresh_preferences(host, prerelease.as_ref())?;
            store.save_app(&preferences)?;
        }
        resolve_graphics_preferences(&catalogue, &preferences, None)?;
        Ok(Self {
            store,
            catalogue,
            preferences,
            capabilities: None,
            prerelease,
            host,
            invalid_resources,
            bundled_cgl,
        })
    }

    #[must_use]
    pub fn display_summary(&self) -> String {
        let display = &self.preferences.display;
        let scale = match display.retina_scale {
            RetinaScale::Standard => "Standard",
            RetinaScale::Retina => "Retina",
        };
        let resize = match display.resize_policy {
            ResizePolicy::Fixed => "Fixed resolution",
            ResizePolicy::FollowWindow => "Matches window size",
        };
        format!(
            "{} × {} · {scale} · {resize} · {} Hz{}",
            display.width,
            display.height,
            display.refresh_hz,
            if display.fullscreen {
                " · Full screen"
            } else {
                ""
            },
        )
    }

    #[must_use]
    pub fn vm_summary(&self) -> String {
        let vm = &self.preferences.vm;
        format!(
            "{} CPU cores · {} memory · {} graphics memory · Network {} · Audio {} · Input {} · Clipboard: {} · Shared folders: {} · Translation cache: {}",
            self.invalid_resources[0]
                .clone()
                .unwrap_or_else(|| vm.cpus.to_string()),
            self.invalid_resources[1].as_ref().map_or_else(
                || crate::storage_capacity::memory_label(vm.memory_mib),
                |raw| format!("invalid ({raw})")
            ),
            self.invalid_resources[2].as_ref().map_or_else(
                || crate::storage_capacity::memory_label(
                    self.host
                        .effective_graphics_memory_mib(vm.memory_mib, vm.graphics_memory_mib)
                ),
                |raw| format!("invalid ({raw})")
            ),
            if vm.networking { "on" } else { "off" },
            if vm.audio { "on" } else { "off" },
            if vm.input { "on" } else { "off" },
            Self::clipboard_labels()[self.selected_clipboard_index()],
            vm.shared_folders.len(),
            match vm.fex_cache_policy {
                FexCachePolicy::Disabled => "off",
                FexCachePolicy::EphemeralBounded => "on",
            },
        )
    }

    /// Describe the selected named stack without offering component versions.
    ///
    /// # Errors
    ///
    /// Returns an error if saved settings cannot resolve to the catalogue.
    pub fn graphics_summary(&self) -> Result<String> {
        let stack = self.selected_graphics_stack()?;
        Ok(format!(
            "{} · {:?} · {} / {} / {}",
            stack.label,
            stack.status,
            stack.translator_label,
            stack.transport_label,
            stack.host_driver,
        ))
    }

    /// Borrow the currently saved global preferences for a one-time VM start.
    #[must_use]
    pub fn preferences(&self) -> &AppPreferences {
        &self.preferences
    }

    #[must_use]
    pub fn update_channel_index(&self) -> usize {
        match self.preferences.updates.channel {
            limen_core::updates::UpdateChannel::Stable => 0,
            limen_core::updates::UpdateChannel::Beta => 1,
            limen_core::updates::UpdateChannel::Alpha => 2,
        }
    }

    /// Change which release channels can be offered.
    ///
    /// # Errors
    /// Returns an error when the picker index is unknown.
    pub fn select_update_channel(&mut self, index: usize) -> Result<()> {
        self.preferences.updates.channel = match index {
            0 => limen_core::updates::UpdateChannel::Stable,
            1 => limen_core::updates::UpdateChannel::Beta,
            2 => limen_core::updates::UpdateChannel::Alpha,
            _ => bail!("unknown update channel"),
        };
        Ok(())
    }

    /// Opt in or out of checking when the app starts.
    ///
    /// # Errors
    /// Returns an error when the picker index is unknown.
    pub fn select_update_checks(&mut self, index: usize) -> Result<()> {
        if index > 1 {
            bail!("unknown update check setting");
        }
        self.preferences.updates.check_at_startup = index == 1;
        Ok(())
    }

    /// Resolve the complete named graphics stack selected for the next start.
    ///
    /// # Errors
    ///
    /// Returns an error when the persisted choice does not resolve against the
    /// shared catalogue. It never accepts an arbitrary component combination.
    pub fn selected_graphics_stack(&self) -> Result<&limen_core::GraphicsStack> {
        let resolved = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        self.catalogue
            .stacks
            .iter()
            .find(|candidate| candidate.id == resolved.stack)
            .context("resolved graphics stack disappeared from catalogue")
    }

    /// Labels for the native stack picker, in the catalogue's stable order.
    /// These are complete paths, not separately selectable component versions.
    #[must_use]
    pub fn graphics_stack_labels(&self) -> Vec<String> {
        self.catalogue
            .stacks
            .iter()
            .map(|stack| {
                let label = friendly_stack_label(&stack.label);
                if !stack.launchable {
                    format!("{label} (Unavailable)")
                } else if stack.status == limen_core::GraphicsStackStatus::Diagnostic {
                    format!("{label} (Troubleshooting)")
                } else {
                    label
                }
            })
            .collect()
    }

    /// Labels of changed catalogue options that a running VM can't pick up,
    /// so Settings can say a restart is needed instead of implying it applied.
    ///
    /// # Errors
    ///
    /// Returns an error when the saved graphics selection cannot be resolved.
    pub fn restart_required_changes(&self, previous: &AppPreferences) -> Result<Vec<String>> {
        Ok(self
            .graphics_option_settings()?
            .into_iter()
            .filter(|option| {
                option.restart_required
                    && previous.graphics.option_values.get(&option.id)
                        != self.preferences.graphics.option_values.get(&option.id)
            })
            .map(|option| option.label)
            .collect())
    }

    /// Return every option declared by the shared catalogue, in stable
    /// catalogue order. Options not supported by the selected stack remain in
    /// the list but are marked unavailable so a stack change cannot make the
    /// Settings layout jump or silently discard a control.
    ///
    /// # Errors
    ///
    /// Returns an error when the saved graphics selection cannot be resolved
    /// against the bundled catalogue.
    pub fn graphics_option_settings(&self) -> Result<Vec<GraphicsOptionSetting>> {
        let resolved = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        let stack = self
            .catalogue
            .stacks
            .iter()
            .find(|candidate| candidate.id == resolved.stack)
            .context("resolved graphics stack disappeared from catalogue")?;

        let mut options: Vec<GraphicsOptionSetting> = self
            .catalogue
            .options
            .iter()
            .map(|(id, option)| {
                let supported = stack.options.iter().any(|candidate| candidate == id);
                let values = option_values(id, option);
                let selected = resolved
                    .option_values
                    .get(id)
                    .and_then(|value| option_value_index(option, value))
                    .unwrap_or_else(|| default_option_index(option));
                Ok(GraphicsOptionSetting {
                    id: id.clone(),
                    label: option_label(option).to_owned(),
                    description: option_description(option).to_owned(),
                    values,
                    selected_index: selected,
                    supported,
                    restart_required: option_restart_required(option),
                })
            })
            .collect::<Result<_>>()?;
        let path = self.store.app_preferences_path();
        let root = path.parent().context("missing preferences root")?;
        let pref = crate::prepared_shaders::preferences(root)?;
        options.push(GraphicsOptionSetting{id:"download-prepared-shaders".into(),label:"Download Prepared Shaders".into(),description:"Gets shaders other players already prepared, so games stutter less the first time you play.".into(),values:vec!["On".into(),"Off".into()],selected_index:usize::from(!pref.download),supported:true,restart_required:false});
        options.push(GraphicsOptionSetting {
            id: "share-prepared-shaders".into(),
            label: "Share Shaders".into(),
            description: "Sends the shaders your games prepare on this Mac, so other players can get them. Nothing personal is included. Each game can change this in the Library.".into(),
            values: vec!["On".into(), "Off".into()],
            selected_index: usize::from(!pref.share_default),
            supported: true,
            restart_required: false,
        });
        Ok(options)
    }

    #[must_use]
    pub fn resolution_labels() -> Vec<String> {
        DISPLAY_PRESETS
            .iter()
            .map(|(width, height)| format!("{width} × {height}"))
            .collect()
    }

    fn resolution_choices(&self) -> Vec<(u16, u16)> {
        let saved = (
            self.preferences.display.width,
            self.preferences.display.height,
        );
        let mut values = DISPLAY_PRESETS.to_vec();
        if !values.contains(&saved) {
            values.push(saved);
        }
        values
    }

    #[must_use]
    pub fn resolution_choice_labels(&self) -> Vec<String> {
        self.resolution_choices()
            .iter()
            .map(|(width, height)| {
                let custom = if DISPLAY_PRESETS.contains(&(*width, *height)) {
                    ""
                } else {
                    " (custom)"
                };
                format!("{width} × {height}{custom}")
            })
            .collect()
    }

    #[must_use]
    pub fn retina_scale_labels() -> [&'static str; 2] {
        ["Standard (1×)", "Retina (2×)"]
    }

    #[must_use]
    pub fn fullscreen_labels() -> [&'static str; 2] {
        ["Windowed", "Full Screen"]
    }

    #[must_use]
    pub fn resize_policy_labels() -> [&'static str; 2] {
        ["Match Window Size", "Fixed Resolution"]
    }

    #[must_use]
    pub fn refresh_target_labels() -> Vec<String> {
        REFRESH_PRESETS
            .iter()
            .map(|refresh| format!("{refresh} Hz"))
            .collect()
    }

    #[must_use]
    pub fn cpu_labels(&self) -> Vec<String> {
        self.cpu_choices().0
    }

    #[must_use]
    pub fn memory_labels(&self) -> Vec<String> {
        self.memory_choices().0
    }

    fn cpu_choices(&self) -> (Vec<String>, Vec<u32>, usize) {
        let saved = u32::from(self.preferences.vm.cpus);
        let raw = self.invalid_resources[0]
            .clone()
            .or_else(|| (!(1..=self.host.max_cpus()).contains(&saved)).then(|| saved.to_string()));
        choices((1..=self.host.max_cpus()).collect(), saved, raw.as_deref())
    }

    fn memory_choices(&self) -> (Vec<String>, Vec<u32>, usize) {
        let saved = self.preferences.vm.memory_mib;
        let maximum = self.host.max_memory_mib();
        let raw = self.invalid_resources[1]
            .clone()
            .or_else(|| (!(1024..=maximum).contains(&saved)).then(|| saved.to_string()));
        let mut values: Vec<_> = (1024..=maximum).step_by(1024).collect();
        // The Mac's own default is off the whole-GB grid on small Macs (3.5 GB
        // on 8 GB), so offer it and the largest size explicitly.
        for extra in [maximum, self.host.default_memory_mib()] {
            if (1024..=maximum).contains(&extra) && !values.contains(&extra) {
                values.push(extra);
            }
        }
        values.sort_unstable();
        let (mut labels, values, selected) = choices(values, saved, raw.as_deref());
        for (label, mib) in labels.iter_mut().zip(&values) {
            *label = crate::storage_capacity::memory_label(*mib);
        }
        (labels, values, selected)
    }

    #[must_use]
    pub fn graphics_memory_labels(&self) -> Vec<String> {
        self.graphics_memory_choices().0
    }

    #[must_use]
    pub fn selected_graphics_memory_index(&self) -> usize {
        self.graphics_memory_choices().2
    }

    /// Automatic first, then the sizes that fit beside the chosen memory.
    /// A saved size that no longer fits gets the warning row, never a
    /// silent replacement.
    fn graphics_memory_choices(&self) -> (Vec<String>, Vec<u32>, usize) {
        let guest = self.preferences.vm.memory_mib;
        let saved = self.preferences.vm.graphics_memory_mib;
        let mut values = vec![limen_core::AUTOMATIC_GRAPHICS_MEMORY];
        values.extend(self.host.graphics_memory_presets(guest));
        let raw = self.invalid_resources[2].clone().or_else(|| {
            (saved != limen_core::AUTOMATIC_GRAPHICS_MEMORY
                && !self.host.memory_pair_fits(guest, saved))
            .then(|| crate::storage_capacity::memory_label(saved))
        });
        let (mut labels, values, selected) = choices(values, saved, raw.as_deref());
        for (label, mib) in labels.iter_mut().zip(&values) {
            *label = if *mib == limen_core::AUTOMATIC_GRAPHICS_MEMORY {
                format!(
                    "Automatic ({})",
                    crate::storage_capacity::memory_label(
                        self.host.automatic_graphics_memory_mib(guest)
                    )
                )
            } else {
                crate::storage_capacity::memory_label(*mib)
            };
        }
        (labels, values, selected)
    }

    /// Also used before the next VM start: invalid saved values never launch.
    /// # Errors
    /// Requires explicit correction of every invalid resource field.
    pub fn validate_vm_resources(&self) -> Result<()> {
        anyhow::ensure!(
            self.invalid_resources.iter().all(Option::is_none)
                && (1..=self.host.max_cpus()).contains(&u32::from(self.preferences.vm.cpus))
                && (1024..=self.host.max_memory_mib()).contains(&self.preferences.vm.memory_mib),
            "The CPU or memory setting doesn’t fit this Mac, which allows 1–{} cores and 1 GB–{} of memory. Choose new values in Settings. Changes are not saved until both are valid.",
            self.host.max_cpus(),
            crate::storage_capacity::memory_label(self.host.max_memory_mib())
        );
        let guest = self.preferences.vm.memory_mib;
        anyhow::ensure!(
            self.host
                .memory_pair_fits(guest, self.preferences.vm.graphics_memory_mib),
            "Memory and graphics memory together leave too little for macOS. With {} of memory, choose up to {} of graphics memory, or Automatic. Changes are not saved until both fit.",
            crate::storage_capacity::memory_label(guest),
            crate::storage_capacity::memory_label(self.host.graphics_memory_limit_mib(guest))
        );
        Ok(())
    }

    #[must_use]
    pub fn resource_notice(&self) -> String {
        let rule = format!(
            "Limen can use up to {} of this Mac’s {} cores and {} of its {} memory, leaving the rest for macOS. Games’ graphics memory comes from the same memory. Changes apply the next time Limen starts.",
            self.host.max_cpus(),
            self.host.cores,
            crate::storage_capacity::memory_label(self.host.max_memory_mib()),
            crate::storage_capacity::memory_label(self.host.memory_mib)
        );
        match self.validate_vm_resources() {
            Ok(()) => rule,
            Err(error) => format!("{error}\n{rule}"),
        }
    }

    #[must_use]
    pub fn disk_size_labels() -> Vec<String> {
        DISK_SIZE_PRESETS
            .iter()
            .map(|gib| crate::storage_capacity::disk_size_label(*gib))
            .collect()
    }

    #[must_use]
    pub fn enabled_labels() -> [&'static str; 2] {
        ["Off", "On"]
    }

    #[must_use]
    pub fn clipboard_labels() -> [&'static str; 4] {
        ["Off", "Mac → Limen", "Limen → Mac", "Both Directions"]
    }

    #[must_use]
    pub fn fex_cache_policy_labels() -> [&'static str; 2] {
        ["Off (Recommended)", "On (256 MB, Cleared at Restart)"]
    }

    #[must_use]
    pub fn selected_resolution_index(&self) -> usize {
        DISPLAY_PRESETS
            .iter()
            .position(|candidate| {
                *candidate
                    == (
                        self.preferences.display.width,
                        self.preferences.display.height,
                    )
            })
            .unwrap_or(DISPLAY_PRESETS.len())
    }

    #[must_use]
    pub fn selected_retina_scale_index(&self) -> usize {
        usize::from(matches!(
            self.preferences.display.retina_scale,
            RetinaScale::Retina
        ))
    }

    #[must_use]
    pub fn selected_fullscreen_index(&self) -> usize {
        usize::from(self.preferences.display.fullscreen)
    }

    #[must_use]
    pub fn selected_resize_policy_index(&self) -> usize {
        usize::from(matches!(
            self.preferences.display.resize_policy,
            ResizePolicy::Fixed
        ))
    }

    #[must_use]
    pub fn selected_refresh_target_index(&self) -> usize {
        REFRESH_PRESETS
            .iter()
            .position(|candidate| *candidate == self.preferences.display.refresh_hz)
            .unwrap_or(0)
    }

    #[must_use]
    pub fn selected_cpu_index(&self) -> usize {
        self.cpu_choices().2
    }

    #[must_use]
    pub fn selected_memory_index(&self) -> usize {
        self.memory_choices().2
    }

    fn disk_size_choices(&self) -> Vec<u32> {
        let mut values = DISK_SIZE_PRESETS.to_vec();
        if !values.contains(&self.preferences.vm.disk_gib) {
            values.push(self.preferences.vm.disk_gib);
        }
        values
    }

    #[must_use]
    pub fn disk_size_choice_labels(&self) -> Vec<String> {
        let mut labels = Self::disk_size_labels();
        if !DISK_SIZE_PRESETS.contains(&self.preferences.vm.disk_gib) {
            labels.push(format!(
                "{} (Custom)",
                crate::storage_capacity::disk_size_label(self.preferences.vm.disk_gib)
            ));
        }
        labels
    }

    #[must_use]
    pub fn selected_disk_size_index(&self) -> usize {
        DISK_SIZE_PRESETS
            .iter()
            .position(|gib| *gib == self.preferences.vm.disk_gib)
            .unwrap_or(DISK_SIZE_PRESETS.len())
    }

    #[must_use]
    pub fn selected_networking_index(&self) -> usize {
        usize::from(self.preferences.vm.networking)
    }

    /// Local-network access for the guest: 0 is off (the default), 1 is on.
    #[must_use]
    pub fn selected_local_network_index(&self) -> usize {
        usize::from(self.preferences.vm.local_network)
    }

    /// # Errors
    /// Rejects unknown picker values.
    pub fn select_local_network(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.local_network = enabled_from_index(index, "local network")?;
        Ok(())
    }

    #[must_use]
    pub fn selected_developer_ssh_index(&self) -> usize {
        usize::from(self.preferences.vm.developer_ssh)
    }

    #[must_use]
    pub fn selected_developer_console_index(&self) -> usize {
        usize::from(self.preferences.vm.developer_console)
    }

    /// # Errors
    /// Rejects unknown picker values.
    pub fn select_developer_ssh(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.developer_ssh = enabled_from_index(index, "developer SSH")?;
        Ok(())
    }

    /// # Errors
    /// Rejects unknown picker values.
    pub fn select_developer_console(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.developer_console = enabled_from_index(index, "developer console")?;
        Ok(())
    }

    #[must_use]
    pub fn selected_audio_index(&self) -> usize {
        usize::from(self.preferences.vm.audio)
    }

    #[must_use]
    pub fn selected_input_index(&self) -> usize {
        usize::from(self.preferences.vm.input)
    }

    #[must_use]
    pub fn selected_clipboard_index(&self) -> usize {
        match self.preferences.vm.clipboard {
            ClipboardSharing::Off => 0,
            ClipboardSharing::MacToLinux => 1,
            ClipboardSharing::LinuxToMac => 2,
            ClipboardSharing::Bidirectional => 3,
        }
    }

    #[must_use]
    pub fn selected_fex_cache_policy_index(&self) -> usize {
        usize::from(matches!(
            self.preferences.vm.fex_cache_policy,
            FexCachePolicy::EphemeralBounded
        ))
    }

    /// Current drawable-depth picker index, if the selected stack supports it.
    /// The picker is intentionally absent for a stack without this typed option.
    ///
    /// # Errors
    ///
    /// Returns an error when the stack has no drawable-depth option or its
    /// persisted value cannot be resolved.
    pub fn selected_drawable_depth_index(&self) -> Result<usize> {
        let resolved = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        match resolved.option_values.get("drawable-count") {
            Some(GraphicsOptionValue::Integer(2)) => Ok(0),
            Some(GraphicsOptionValue::Integer(3)) => Ok(1),
            Some(GraphicsOptionValue::Integer(value)) => {
                bail!("unsupported selected drawable depth {value}")
            }
            _ => bail!("selected stack has no typed drawable-depth option"),
        }
    }

    #[must_use]
    pub fn drawable_depth_labels() -> [&'static str; 2] {
        ["2 drawables", "3 drawables"]
    }

    #[must_use]
    pub fn selected_graphics_diagnostics_index(&self) -> usize {
        usize::from(matches!(
            self.preferences
                .graphics
                .option_values
                .get("graphics-debug"),
            Some(GraphicsOptionValue::Boolean(true))
        ))
    }

    /// Select an explicit display preset rather than cycling a hidden order.
    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_resolution(&mut self, index: usize) -> Result<()> {
        let (width, height) = *self
            .resolution_choices()
            .get(index)
            .context("selected display resolution is no longer available")?;
        (
            self.preferences.display.width,
            self.preferences.display.height,
        ) = (width, height);
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_retina_scale(&mut self, index: usize) -> Result<()> {
        self.preferences.display.retina_scale = match index {
            0 => RetinaScale::Standard,
            1 => RetinaScale::Retina,
            _ => bail!("selected display scale is no longer available"),
        };
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_fullscreen(&mut self, index: usize) -> Result<()> {
        self.preferences.display.fullscreen = match index {
            0 => false,
            1 => true,
            _ => bail!("selected window mode is no longer available"),
        };
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_resize_policy(&mut self, index: usize) -> Result<()> {
        self.preferences.display.resize_policy = match index {
            0 => ResizePolicy::FollowWindow,
            1 => ResizePolicy::Fixed,
            _ => bail!("selected resize policy is no longer available"),
        };
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_refresh_target(&mut self, index: usize) -> Result<()> {
        self.preferences.display.refresh_hz = *REFRESH_PRESETS
            .get(index)
            .context("selected refresh target is no longer available")?;
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_cpu_cores(&mut self, index: usize) -> Result<()> {
        let cpus = *self
            .cpu_choices()
            .1
            .get(index)
            .context("Choose a valid CPU core count")?;
        self.preferences.vm.cpus = u8::try_from(cpus)?;
        self.invalid_resources[0] = None;
        Ok(())
    }

    /// Select memory without changing CPU cores.
    /// # Errors
    /// Rejects invalid and stale picker entries.
    pub fn select_memory(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.memory_mib = *self
            .memory_choices()
            .1
            .get(index)
            .context("Choose a valid memory size")?;
        self.invalid_resources[1] = None;
        Ok(())
    }

    /// Choose graphics memory (Automatic or a size) without changing memory.
    /// # Errors
    /// Rejects invalid and stale picker entries.
    pub fn select_graphics_memory(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.graphics_memory_mib = *self
            .graphics_memory_choices()
            .1
            .get(index)
            .context("Choose a valid graphics memory size")?;
        self.invalid_resources[2] = None;
        Ok(())
    }

    /// Choose the Linux disk size. It takes effect at the next VM start and
    /// never shrinks an existing disk.
    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_disk_size(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.disk_gib = *self
            .disk_size_choices()
            .get(index)
            .context("selected disk size is no longer available")?;
        Ok(())
    }

    /// Set the Linux disk to a typed size. Like `select_disk_size`, it takes
    /// effect at the next VM start; the caller rejects sizes below the disk
    /// that already exists, since a disk never shrinks.
    ///
    /// # Errors
    ///
    /// Returns an error outside 32 GiB to 4 TiB.
    pub fn set_disk_size_gib(&mut self, gib: u32) -> Result<()> {
        anyhow::ensure!(
            (DISK_SIZE_MIN_GIB..=DISK_SIZE_MAX_GIB).contains(&gib),
            "Choose a size from {} to {}.",
            crate::storage_capacity::disk_size_label(DISK_SIZE_MIN_GIB),
            crate::storage_capacity::disk_size_label(DISK_SIZE_MAX_GIB),
        );
        self.preferences.vm.disk_gib = gib;
        Ok(())
    }

    #[must_use]
    pub fn disk_size_gib(&self) -> u32 {
        self.preferences.vm.disk_gib
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_networking(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.networking = enabled_from_index(index, "networking")?;
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_audio(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.audio = enabled_from_index(index, "audio")?;
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_input(&mut self, index: usize) -> Result<()> {
        let enabled = enabled_from_index(index, "input")?;
        anyhow::ensure!(
            enabled,
            "Limen needs keyboard and mouse input, so it can’t be turned off."
        );
        self.preferences.vm.input = enabled;
        Ok(())
    }

    /// One line per shared folder for the Sharing picker.
    #[must_use]
    pub fn shared_folder_labels(&self) -> Vec<String> {
        let folders = &self.preferences.vm.shared_folders;
        if folders.is_empty() {
            return vec!["No shared folders".to_owned()];
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        folders
            .iter()
            .map(|folder| {
                let path = home
                    .as_deref()
                    .and_then(|home| folder.path.strip_prefix(home).ok())
                    .map_or_else(
                        || folder.path.display().to_string(),
                        |relative| format!("~/{}", relative.display()),
                    );
                format!(
                    "{} — {path}{}",
                    folder.guest_path(),
                    if folder.read_only { " (read only)" } else { "" }
                )
            })
            .collect()
    }

    #[must_use]
    pub fn shared_folder_access_labels() -> [&'static str; 2] {
        ["Read and Write", "Read Only"]
    }

    #[must_use]
    pub fn shared_folder_access_index(&self, folder: usize) -> usize {
        self.preferences
            .vm
            .shared_folders
            .get(folder)
            .map_or(0, |folder| usize::from(folder.read_only))
    }

    /// Share another Mac folder, named after the folder itself.
    ///
    /// # Errors
    ///
    /// Rejects a relative path, a folder that is already shared, or a list
    /// that is already full.
    pub fn add_shared_folder(&mut self, path: PathBuf) -> Result<usize> {
        let folders = &self.preferences.vm.shared_folders;
        if let Some(existing) = folders.iter().find(|folder| folder.path == path) {
            bail!(
                "{} is already shared as “{}”.",
                path.display(),
                existing.guest_path()
            );
        }
        if folders.len() >= limen_core::MAX_SHARED_FOLDERS {
            bail!(
                "Limen can share up to {} folders. Remove one to add another.",
                limen_core::MAX_SHARED_FOLDERS
            );
        }
        let folder = limen_core::SharedFolder {
            name: limen_core::SharedFolder::suggested_name(&path, folders),
            path,
            read_only: false,
        };
        let mut candidate = folders.clone();
        candidate.push(folder);
        limen_core::SharedFolder::validate_all(&candidate)?;
        self.preferences.vm.shared_folders = candidate;
        Ok(self.preferences.vm.shared_folders.len() - 1)
    }

    /// # Errors
    /// Rejects a stale picker index.
    pub fn remove_shared_folder(&mut self, index: usize) -> Result<()> {
        if index >= self.preferences.vm.shared_folders.len() {
            bail!("that shared folder is no longer in the list");
        }
        self.preferences.vm.shared_folders.remove(index);
        Ok(())
    }

    /// # Errors
    /// Rejects a stale folder or access index.
    pub fn select_shared_folder_access(&mut self, folder: usize, access: usize) -> Result<()> {
        let folder = self
            .preferences
            .vm
            .shared_folders
            .get_mut(folder)
            .context("that shared folder is no longer in the list")?;
        folder.read_only = match access {
            0 => false,
            1 => true,
            _ => bail!("selected access is no longer available"),
        };
        Ok(())
    }

    /// Select which way plain text may cross the host/guest clipboard.
    ///
    /// # Errors
    /// Returns an error for an unavailable picker index.
    pub fn select_clipboard(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.clipboard = match index {
            0 => ClipboardSharing::Off,
            1 => ClipboardSharing::MacToLinux,
            2 => ClipboardSharing::LinuxToMac,
            3 => ClipboardSharing::Bidirectional,
            _ => bail!("selected clipboard direction is no longer available"),
        };
        Ok(())
    }

    /// Select the only two cache policies the guest implements. The bounded
    /// mode is diagnostic and disappears at guest shutdown.
    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_game_logs(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.game_logs = match index {
            0 => limen_core::GameLogs::Verbose,
            1 => limen_core::GameLogs::Minimal,
            _ => bail!("selected game-log level is no longer available"),
        };
        Ok(())
    }

    #[must_use]
    pub fn game_log_labels() -> [&'static str; 2] {
        ["Detailed for Every App (Slower)", "Minimal (Recommended)"]
    }

    #[must_use]
    pub fn selected_game_logs_index(&self) -> usize {
        usize::from(self.preferences.vm.game_logs == limen_core::GameLogs::Minimal)
    }

    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_fex_cache_policy(&mut self, index: usize) -> Result<()> {
        self.preferences.vm.fex_cache_policy = match index {
            0 => FexCachePolicy::Disabled,
            1 => FexCachePolicy::EphemeralBounded,
            _ => bail!("selected FEX cache policy is no longer available"),
        };
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index or a stack without a
    /// drawable-depth option.
    pub fn select_drawable_depth(&mut self, index: usize) -> Result<()> {
        let value = match index {
            0 => 2,
            1 => 3,
            _ => bail!("selected drawable depth is no longer available"),
        };
        let resolved = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        if !resolved.option_values.contains_key("drawable-count") {
            bail!("selected stack has no typed drawable-depth option");
        }
        self.preferences.graphics.option_values.insert(
            "drawable-count".to_owned(),
            GraphicsOptionValue::Integer(value),
        );
        Ok(())
    }

    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable picker index.
    pub fn select_graphics_diagnostics(&mut self, index: usize) -> Result<()> {
        self.select_graphics_option("graphics-debug", index)
    }

    /// Apply one catalogue option selected by its stable ID.
    ///
    /// The selected stack must declare the option. Integer options use the
    /// catalogue's exact value list and booleans use Off/On, so future options
    /// can be added to the manifest-backed catalogue without another Settings
    /// implementation branch.
    ///
    /// # Errors
    ///
    /// Returns an error when the selected stack does not support the option,
    /// the option is absent from the catalogue, or the picker index is invalid.
    pub fn select_graphics_option(&mut self, option_id: &str, index: usize) -> Result<()> {
        if option_id == "download-prepared-shaders" {
            anyhow::ensure!(index <= 1, "invalid prepared shader choice");
            let path = self.store.app_preferences_path();
            let root = path.parent().context("missing preferences root")?;
            let mut pref = crate::prepared_shaders::preferences(root)?;
            pref.download = index == 0;
            return crate::prepared_shaders::save(root, &pref);
        }
        if option_id == "share-prepared-shaders" {
            anyhow::ensure!(index <= 1, "invalid shader sharing choice");
            let path = self.store.app_preferences_path();
            let root = path.parent().context("missing preferences root")?;
            let mut pref = crate::prepared_shaders::preferences(root)?;
            pref.share_default = index == 0;
            return crate::prepared_shaders::save(root, &pref);
        }
        let resolved = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        let stack = self
            .catalogue
            .stacks
            .iter()
            .find(|candidate| candidate.id == resolved.stack)
            .context("resolved graphics stack disappeared from catalogue")?;
        if !stack.options.iter().any(|candidate| candidate == option_id) {
            bail!("selected stack does not support graphics option {option_id:?}");
        }
        let option =
            self.catalogue.options.get(option_id).with_context(|| {
                format!("graphics option {option_id:?} is not in the catalogue")
            })?;
        let value = option_value_at(option, index).with_context(|| {
            format!("selected value for graphics option {option_id:?} is unavailable")
        })?;
        self.preferences
            .graphics
            .option_values
            .insert(option_id.to_owned(), value);
        // Keep the model transactional: an invalid catalogue edit cannot be
        // persisted just because it was selected through the UI.
        resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        Ok(())
    }

    /// Index of the resolved stack in [`Self::graphics_stack_labels`].
    ///
    /// # Errors
    ///
    /// Returns an error when persisted preferences no longer resolve against
    /// the shared catalogue.
    pub fn selected_graphics_stack_index(&self) -> Result<usize> {
        let current = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?.stack;
        self.catalogue
            .stacks
            .iter()
            .position(|candidate| candidate.id == current)
            .context("resolved graphics stack disappeared from catalogue")
    }

    /// Select one complete stack from the native picker.
    ///
    /// # Errors
    ///
    /// Returns an error for an out-of-range picker value rather than treating
    /// it as a backend name or silently keeping the old stack.
    pub fn select_graphics_stack(&mut self, index: usize) -> Result<()> {
        let stack = self
            .catalogue
            .stacks
            .get(index)
            .context("selected graphics stack is no longer in the catalogue")?;
        anyhow::ensure!(
            !Self::vulkan_only(stack),
            "{} works only with Vulkan apps. Choose it under Vulkan.",
            stack.label
        );
        anyhow::ensure!(
            stack.launchable,
            "{}",
            stack
                .unavailable_reason
                .as_deref()
                .unwrap_or("This graphics option isn’t available yet.")
        );
        anyhow::ensure!(
            crate::vm_service::player_graphics_route(stack),
            "Choose another graphics option."
        );
        self.preferences
            .graphics
            .api_stacks
            .insert(limen_core::GraphicsApiFamily::D3d11, stack.id.clone());
        Ok(())
    }

    /// Move to the next supported initial guest resolution.
    pub fn cycle_resolution(&mut self) {
        let display = &mut self.preferences.display;
        let current = (display.width, display.height);
        let next = DISPLAY_PRESETS
            .iter()
            .position(|candidate| *candidate == current)
            .map_or(0, |index| (index + 1) % DISPLAY_PRESETS.len());
        (display.width, display.height) = DISPLAY_PRESETS[next];
    }

    pub fn toggle_retina_scale(&mut self) {
        self.preferences.display.retina_scale = match self.preferences.display.retina_scale {
            RetinaScale::Standard => RetinaScale::Retina,
            RetinaScale::Retina => RetinaScale::Standard,
        };
    }

    pub fn toggle_fullscreen(&mut self) {
        self.preferences.display.fullscreen = !self.preferences.display.fullscreen;
    }

    pub fn toggle_resize_policy(&mut self) {
        self.preferences.display.resize_policy = match self.preferences.display.resize_policy {
            ResizePolicy::Fixed => ResizePolicy::FollowWindow,
            ResizePolicy::FollowWindow => ResizePolicy::Fixed,
        };
    }

    /// Move to the next guest mode/presenter target, applied at next launch.
    /// This does not switch the physical macOS panel mode.
    pub fn cycle_refresh_target(&mut self) {
        let display = &mut self.preferences.display;
        let next = REFRESH_PRESETS
            .iter()
            .position(|candidate| *candidate == display.refresh_hz)
            .map_or(0, |index| (index + 1) % REFRESH_PRESETS.len());
        display.refresh_hz = REFRESH_PRESETS[next];
    }

    /// Move through complete manifest-backed stacks, never component versions.
    ///
    /// # Errors
    ///
    /// Returns an error if the current saved stack cannot resolve.
    pub fn cycle_graphics_stack(&mut self) -> Result<()> {
        let count = self.catalogue.stacks.len();
        let current = self.selected_graphics_stack_index()?;
        // Vulkan-only routes (Venus to a host driver) aren't game stacks.
        let next = (1..=count)
            .map(|step| (current + step) % count)
            .find(|&index| !Self::vulkan_only(&self.catalogue.stacks[index]))
            .unwrap_or(current);
        self.select_graphics_stack(next)
    }

    fn vulkan_only(stack: &limen_core::GraphicsStack) -> bool {
        stack.requirements.api_families == [limen_core::GraphicsApiFamily::Vulkan]
    }

    /// Toggle the selected stack's supported Metal drawable depth.
    ///
    /// # Errors
    ///
    /// Returns an error when the stack does not expose a typed drawable-depth
    /// option or its current resolved values are invalid.
    pub fn cycle_drawable_depth(&mut self) -> Result<()> {
        let current = resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        let current_depth = match current.option_values.get("drawable-count") {
            Some(GraphicsOptionValue::Integer(value)) => *value,
            _ => bail!("selected stack has no typed drawable-depth option"),
        };
        let next = if current_depth == 2 { 3 } else { 2 };
        self.preferences.graphics.option_values.insert(
            "drawable-count".to_owned(),
            GraphicsOptionValue::Integer(next),
        );
        Ok(())
    }

    pub fn toggle_graphics_diagnostics(&mut self) {
        let enabled = matches!(
            self.preferences
                .graphics
                .option_values
                .get("graphics-debug"),
            Some(GraphicsOptionValue::Boolean(true))
        );
        self.preferences.graphics.option_values.insert(
            "graphics-debug".to_owned(),
            GraphicsOptionValue::Boolean(!enabled),
        );
    }

    pub fn toggle_networking(&mut self) {
        self.preferences.vm.networking = !self.preferences.vm.networking;
    }

    pub fn toggle_audio(&mut self) {
        self.preferences.vm.audio = !self.preferences.vm.audio;
    }

    pub fn toggle_input(&mut self) {
        self.preferences.vm.input = !self.preferences.vm.input;
    }

    /// Apply a Settings action and persist it as one transaction. While resource
    /// corrections are incomplete, keep edits in memory and leave the file
    /// untouched; callers must display `validate_vm_resources`' pending notice.
    ///
    /// # Errors
    /// Returns the action or save error. A rejected choice must not remain in
    /// the live model that Home will use for its next launch.
    pub fn change_and_save(&mut self, change: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let previous = self.preferences.clone();
        let previous_invalid = self.invalid_resources.clone();
        let result = change(self).and_then(|()| {
            // Let both invalid fields be corrected one at a time. Keep the
            // original file intact until all resource choices are valid.
            if self.validate_vm_resources().is_err() {
                return Ok(());
            }
            self.save()
        });
        if result.is_err() {
            self.preferences = previous;
            self.invalid_resources = previous_invalid;
        }
        result
    }

    /// Save atomically after checking the same typed resolver a launch uses.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid settings, catalogue mismatch, or a failed
    /// atomic preference write.
    pub fn save(&self) -> Result<()> {
        self.validate_vm_resources()?;
        self.validate_prerelease_choices()?;
        self.preferences.validate()?;
        resolve_graphics_preferences(&self.catalogue, &self.preferences, None)?;
        if self.preferences.graphics.desktop != limen_core::DesktopProfile::Unselected {
            crate::vm_service::validate_desktop_stack(
                &self.preferences,
                self.selected_graphics_stack()?,
                &self.catalogue,
            )?;
        }
        limen_core::resolve_session_host_vulkan_lane(
            &self.catalogue,
            &self.preferences,
            self.selected_graphics_stack()?,
        )?;
        self.store.save_app(&self.preferences)?;
        Ok(())
    }

    /// Bundled rc policy restricts choices before saving, without changing the
    /// developer catalogue. The same reasons drive disabled native menu items.
    #[must_use]
    pub fn choice_unavailable_reason(&self, group: &str, index: usize) -> Option<&str> {
        let policy = self.prerelease.as_ref()?;
        let entry = &policy["pickers"][group];
        if entry.is_null()
            || entry["indices"]
                .as_array()?
                .iter()
                .any(|value| value.as_u64() == u64::try_from(index).ok())
        {
            return None;
        }
        entry["reason"].as_str()
    }

    fn validate_prerelease_choices(&self) -> Result<()> {
        if self.prerelease.is_none() {
            return Ok(());
        }
        if let Some(reason) = self.sharing_unavailable_reason() {
            anyhow::ensure!(self.preferences.vm.shared_folders.is_empty(), "{reason}");
        }
        for (group, index) in self.selected_picker_indices() {
            if let Some(reason) = self.choice_unavailable_reason(group, index) {
                bail!("{reason}");
            }
        }
        if let Some(stacks) = self.restricted_api_stacks() {
            for api in [
                limen_core::GraphicsApiFamily::D3d11,
                limen_core::GraphicsApiFamily::OpenGl,
                limen_core::GraphicsApiFamily::Vulkan,
                limen_core::GraphicsApiFamily::D3d12,
            ] {
                anyhow::ensure!(
                    self.preferences.graphics.stack_for_api(api) == stacks[api_key(api)].as_str(),
                    "This version of Limen uses a fixed graphics option for {}.",
                    api_display_name(api)
                );
            }
            anyhow::ensure!(
                self.preferences
                    .graphics
                    .api_stacks
                    .keys()
                    .all(|api| stacks[api_key(*api)].is_string()),
                "This version of Limen doesn’t support that graphics API."
            );
        }
        for option in self.graphics_option_settings()? {
            if let Some(reason) = self.choice_unavailable_reason(&option.id, option.selected_index)
            {
                bail!("{reason}");
            }
        }
        Ok(())
    }

    /// A policy without `api_stacks` seeds fresh defaults but leaves every
    /// launchable API stack selectable, for builds meant to test each option.
    fn restricted_api_stacks(&self) -> Option<&serde_json::Value> {
        self.prerelease
            .as_ref()
            .map(|policy| &policy["api_stacks"])
            .filter(|stacks| !stacks.is_null())
    }

    #[must_use]
    pub fn sharing_unavailable_reason(&self) -> Option<&str> {
        self.prerelease.as_ref()?["sharing_disabled_reason"].as_str()
    }

    fn selected_picker_indices(&self) -> [(&str, usize); 18] {
        [
            ("desktop", self.selected_desktop_index()),
            ("resolution", self.selected_resolution_index()),
            ("retina", self.selected_retina_scale_index()),
            ("fullscreen", self.selected_fullscreen_index()),
            ("resize", self.selected_resize_policy_index()),
            ("refresh", self.selected_refresh_target_index()),
            ("cpu_cores", self.selected_cpu_index()),
            ("memory_mib", self.selected_memory_index()),
            ("graphics_memory", self.selected_graphics_memory_index()),
            ("disk", self.selected_disk_size_index()),
            ("network", self.selected_networking_index()),
            ("developer_ssh", self.selected_developer_ssh_index()),
            ("developer_console", self.selected_developer_console_index()),
            ("audio", self.selected_audio_index()),
            ("input", self.selected_input_index()),
            ("clipboard", self.selected_clipboard_index()),
            ("fex", self.selected_fex_cache_policy_index()),
            ("game_logs", self.selected_game_logs_index()),
        ]
    }
}

/// The routes a fresh install starts with: every API on the `KosmicKrisp`
/// host driver, with `MoltenVK` available as the native Vulkan fallback. The
/// pre-release library was played on these; all remain experimental.
const FRESH_API_STACKS: [(limen_core::GraphicsApiFamily, &str); 7] = [
    (limen_core::GraphicsApiFamily::D3d8, "dxvk-kosmickrisp"),
    (limen_core::GraphicsApiFamily::D3d9, "dxvk-kosmickrisp"),
    (limen_core::GraphicsApiFamily::D3d10, "dxvk-kosmickrisp"),
    (limen_core::GraphicsApiFamily::D3d11, "dxvk-kosmickrisp"),
    (
        limen_core::GraphicsApiFamily::D3d12,
        "vkd3d-proton-kosmickrisp",
    ),
    (
        limen_core::GraphicsApiFamily::OpenGl,
        "wined3d-zink-kosmickrisp",
    ),
    (limen_core::GraphicsApiFamily::Vulkan, "venus-kosmickrisp"),
];

/// Saved once on first launch, so later Limen defaults or a RAM upgrade
/// never silently change an existing machine. A policy that restricts API
/// stacks seeds exactly its own list instead.
fn fresh_preferences(
    host: HostResources,
    prerelease: Option<&serde_json::Value>,
) -> Result<AppPreferences> {
    let mut preferences = AppPreferences::default();
    preferences.vm.cpus = host.default_cpus();
    preferences.vm.memory_mib = host.default_memory_mib();
    preferences.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
    let restricted = prerelease
        .and_then(|policy| policy["api_stacks"].as_object())
        .map(|stacks| {
            stacks
                .iter()
                .map(|(api, id)| {
                    Ok((
                        serde_json::from_value(serde_json::Value::String(api.clone()))?,
                        id.as_str()
                            .context("policy API stack must be a string")?
                            .to_owned(),
                    ))
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    preferences.graphics.api_stacks = restricted.map_or_else(
        || {
            FRESH_API_STACKS
                .iter()
                .map(|(api, id)| (*api, (*id).to_owned()))
                .collect()
        },
        |stacks| stacks.into_iter().collect(),
    );
    Ok(preferences)
}

/// Recover only invalid CPU/memory fields. All other schema validation stays
/// strict; the original file remains untouched until the player fixes both.
fn load_resource_preferences(
    store: &PreferencesStore,
) -> Result<(AppPreferences, [Option<String>; 3])> {
    let path = store.app_preferences_path();
    if !path.exists() {
        return Ok((store.load_app()?, [None, None, None]));
    }
    let source = std::fs::read_to_string(path)?;
    let mut document: toml::Value = toml::from_str(&source)?;
    let mut invalid = [None, None, None];
    if let Some(vm) = document.get_mut("vm").and_then(toml::Value::as_table_mut) {
        for (index, name, min, max, default) in [
            (0, "cpus", 1, 64, 4),
            (1, "memory_mib", 1024, i64::from(u32::MAX), 8192),
        ] {
            if let Some(value) = vm.get(name)
                && !value
                    .as_integer()
                    .is_some_and(|number| (min..=max).contains(&number))
            {
                invalid[index] = Some(value.to_string());
                vm.insert(name.into(), toml::Value::Integer(default));
            }
        }
        // 0 is Automatic; explicit sizes have their own range.
        if let Some(value) = vm.get("graphics_memory_mib")
            && !value.as_integer().is_some_and(|number| {
                number == i64::from(limen_core::AUTOMATIC_GRAPHICS_MEMORY)
                    || (i64::from(limen_core::MIN_GRAPHICS_MEMORY_MIB)
                        ..=i64::from(limen_core::MAX_GRAPHICS_MEMORY_MIB))
                        .contains(&number)
            })
        {
            invalid[2] = Some(value.to_string());
            vm.insert(
                "graphics_memory_mib".into(),
                toml::Value::Integer(i64::from(limen_core::AUTOMATIC_GRAPHICS_MEMORY)),
            );
        }
    }
    Ok((
        AppPreferences::from_toml(&toml::to_string(&document)?)?,
        invalid,
    ))
}

#[must_use]
pub fn api_display_name(api: limen_core::GraphicsApiFamily) -> &'static str {
    use limen_core::GraphicsApiFamily;
    match api {
        GraphicsApiFamily::D3d8 => "Direct3D 8",
        GraphicsApiFamily::D3d9 => "Direct3D 9",
        GraphicsApiFamily::D3d10 => "Direct3D 10",
        GraphicsApiFamily::D3d11 => "Direct3D 11",
        GraphicsApiFamily::D3d12 => "Direct3D 12",
        GraphicsApiFamily::Vulkan => "Vulkan",
        GraphicsApiFamily::OpenGl => "OpenGL",
    }
}

/// The short name a player picks from: translator and Mac graphics driver,
/// e.g. `DXVK · KosmicKrisp`. Transports appear only to tell apart two
/// choices that would otherwise read the same.
#[must_use]
pub fn friendly_stack_label(label: &str) -> String {
    let parts: Vec<&str> = label.split(" / ").map(str::trim).collect();
    let translator = match parts.first().copied().unwrap_or_default() {
        "Neptune" | "DXMT" => return "DXMT".into(),
        "Venus" | "Vulkan" => "Vulkan",
        "OpenGL" => "OpenGL",
        name if name.starts_with("Wine vkd3d") => "Wine vkd3d",
        name => name,
    };
    let zink = parts.iter().any(|part| part.ends_with("Zink"));
    let gfxstream = parts.contains(&"gfxstream");
    let driver = parts.last().copied().unwrap_or_default();
    let driver = match driver {
        "LLVMpipe" | "Lavapipe" => "Software",
        "KosmicKrisp" | "MoltenVK" | "MoltenVK (fallback)" | "ANGLE" | "Apple OpenGL" => driver,
        _ => "",
    };
    let mut name = translator.to_owned();
    if zink && translator != "Zink" {
        name.push_str(" (Zink)");
    }
    if !driver.is_empty() && parts.len() > 1 {
        name.push_str(" · ");
        name.push_str(driver);
    }
    if gfxstream {
        name.push_str(" · gfxstream");
    }
    name
}

/// Picker label: the short name, plus a warning where one applies. Status
/// words like "Experimental" add nothing when every choice carries them.
#[must_use]
pub fn api_stack_label(
    api: limen_core::GraphicsApiFamily,
    stack: &limen_core::GraphicsStack,
) -> String {
    let suffix = if crate::vm_service::api_route_warning(api, &stack.id).is_some() {
        " (Not recommended)"
    } else if stack.status == limen_core::GraphicsStackStatus::Diagnostic {
        " (Troubleshooting)"
    } else {
        ""
    };
    format!("{}{suffix}", friendly_stack_label(&stack.label))
}

fn api_key(api: limen_core::GraphicsApiFamily) -> &'static str {
    use limen_core::GraphicsApiFamily;
    match api {
        GraphicsApiFamily::D3d11 => "d3d11",
        GraphicsApiFamily::OpenGl => "open-gl",
        GraphicsApiFamily::Vulkan => "vulkan",
        GraphicsApiFamily::D3d12 => "d3d12",
        _ => "unsupported",
    }
}

fn option_label(option: &GraphicsOption) -> &str {
    match option {
        GraphicsOption::Integer { label, .. }
        | GraphicsOption::Boolean { label, .. }
        | GraphicsOption::Choice { label, .. } => label,
    }
}

fn option_description(option: &GraphicsOption) -> &str {
    match option {
        GraphicsOption::Integer { description, .. }
        | GraphicsOption::Boolean { description, .. }
        | GraphicsOption::Choice { description, .. } => description,
    }
}

fn option_restart_required(option: &GraphicsOption) -> bool {
    match option {
        GraphicsOption::Integer {
            restart_required, ..
        }
        | GraphicsOption::Boolean {
            restart_required, ..
        }
        | GraphicsOption::Choice {
            restart_required, ..
        } => *restart_required,
    }
}

/// Display text for an option's values, in catalogue order. Only the text
/// changes; saved values stay the catalogue's own.
pub(crate) fn option_values(id: &str, option: &GraphicsOption) -> Vec<String> {
    match option {
        GraphicsOption::Integer { values, .. } => values
            .iter()
            .map(|value| match (id, value) {
                ("drawable-count", 2) => "2 frames (more responsive)".to_owned(),
                ("drawable-count", 3) => "3 frames (smoother)".to_owned(),
                _ => value.to_string(),
            })
            .collect(),
        GraphicsOption::Boolean { .. } => vec!["Off".to_owned(), "On".to_owned()],
        GraphicsOption::Choice { values, .. } => values
            .iter()
            .map(|value| {
                match value.as_str() {
                    "actual" if values.iter().any(|value| value == "amd-rx-6800") => "This Mac",
                    "actual" => "Off",
                    "12_0" => "12.0",
                    "12_1" => "12.1",
                    "amd-rx-6800" => "AMD Radeon RX 6800",
                    "nvidia-rtx-3070" => "NVIDIA GeForce RTX 3070",
                    "intel-arc-a770" => "Intel Arc A770",
                    "display" => "Match display",
                    "unlimited" => "Unlimited",
                    _ => value,
                }
                .to_owned()
            })
            .collect(),
    }
}

fn default_option_index(option: &GraphicsOption) -> usize {
    match option {
        GraphicsOption::Integer {
            values, default, ..
        } => values
            .iter()
            .position(|value| value == default)
            .unwrap_or(0),
        GraphicsOption::Boolean { default, .. } => usize::from(*default),
        GraphicsOption::Choice {
            values, default, ..
        } => values
            .iter()
            .position(|value| value == default)
            .unwrap_or(0),
    }
}

fn option_value_index(option: &GraphicsOption, value: &GraphicsOptionValue) -> Option<usize> {
    match (option, value) {
        (GraphicsOption::Integer { values, .. }, GraphicsOptionValue::Integer(value)) => {
            values.iter().position(|candidate| candidate == value)
        }
        (GraphicsOption::Boolean { .. }, GraphicsOptionValue::Boolean(value)) => {
            Some(usize::from(*value))
        }
        (GraphicsOption::Choice { values, .. }, GraphicsOptionValue::Choice(value)) => {
            values.iter().position(|candidate| candidate == value)
        }
        _ => None,
    }
}

fn option_value_at(option: &GraphicsOption, index: usize) -> Option<GraphicsOptionValue> {
    match option {
        GraphicsOption::Integer { values, .. } => {
            values.get(index).copied().map(GraphicsOptionValue::Integer)
        }
        GraphicsOption::Boolean { .. } => match index {
            0 => Some(GraphicsOptionValue::Boolean(false)),
            1 => Some(GraphicsOptionValue::Boolean(true)),
            _ => None,
        },
        GraphicsOption::Choice { values, .. } => {
            values.get(index).cloned().map(GraphicsOptionValue::Choice)
        }
    }
}

fn enabled_from_index(index: usize, setting: &str) -> Result<bool> {
    match index {
        0 => Ok(false),
        1 => Ok(true),
        _ => bail!("selected {setting} value is no longer available"),
    }
}

#[must_use]
pub fn default_application_support(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Limen")
}

/// Locate the bundle resource catalogue, falling back to the development tree.
///
/// # Errors
///
/// Returns an error if neither the executable's bundle resource nor the
/// checked-out development catalogue exists.
pub fn default_catalogue_path() -> Result<PathBuf> {
    if let Ok(executable) = std::env::current_exe()
        && let Ok(resources) = BundleResources::from_executable(&executable)
    {
        return Ok(resources.graphics_catalogue());
    }
    #[cfg(any(test, debug_assertions, feature = "developer-tools"))]
    {
        let development_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../config/graphics-catalogue-product.toml");
        if development_path.is_file() {
            return Ok(development_path);
        }
    }
    bail!("graphics catalogue is missing from the app bundle")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const TEST_HOST: HostResources = HostResources {
        cores: 16,
        memory_mib: 65_536,
        gpu_working_set_mib: 49_152,
    };

    fn resource_model(root: &Path) -> SettingsModel {
        SettingsModel::open_with_host(
            root.to_owned(),
            &default_catalogue_path().unwrap(),
            TEST_HOST,
        )
        .unwrap()
    }

    #[test]
    fn an_8_gb_mac_can_always_choose_its_default_memory() {
        let directory = tempdir().unwrap();
        let mut model = SettingsModel::open_with_host(
            directory.path().to_owned(),
            &default_catalogue_path().unwrap(),
            HostResources {
                cores: 8,
                memory_mib: 8192,
                gpu_working_set_mib: 5461,
            },
        )
        .unwrap();
        assert_eq!(model.preferences().vm.memory_mib, 3584);
        model.preferences.vm.memory_mib = 1024;
        let (labels, values, _) = model.memory_choices();
        assert_eq!(values, [1024, 2048, 3072, 3584, 4096]);
        assert_eq!(labels[3], "3.5 GB");
    }

    #[test]
    fn update_choices_default_off_and_persist_without_changing_games() {
        let (mut model, root) = model();
        assert_eq!(model.update_channel_index(), 0);
        assert!(!model.preferences().updates.check_at_startup);
        let graphics = model.preferences().graphics.clone();
        model.select_update_channel(2).unwrap();
        model.select_update_checks(1).unwrap();
        model.save().unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.update_channel_index(), 2);
        assert!(reopened.preferences().updates.check_at_startup);
        assert_eq!(reopened.preferences().graphics, graphics);
        assert!(model.select_update_channel(3).is_err());
        assert!(model.select_update_checks(2).is_err());
    }

    #[test]
    fn capability_refresh_preserves_explicit_api_choices_across_reopen() {
        use limen_core::GraphicsApiFamily;
        let (mut model, root) = model();
        model.select_desktop_profile(3).unwrap();
        for api in API_FAMILIES {
            let id = match api {
                GraphicsApiFamily::D3d12 => "vkd3d-proton-kosmickrisp",
                GraphicsApiFamily::Vulkan => "venus-kosmickrisp",
                GraphicsApiFamily::OpenGl => "wined3d-zink-kosmickrisp",
                _ => "dxvk-kosmickrisp",
            };
            model.preferences.graphics.api_stacks.insert(api, id.into());
        }
        model.save().unwrap();
        let saved = model.preferences().clone();
        let source = std::fs::read_to_string(root.join("preferences.toml")).unwrap();
        assert!(model.repair_unsupported_api_choices().unwrap().is_none());
        let caps =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        model.set_capabilities(Some(&caps));
        assert!(model.repair_unsupported_api_choices().unwrap().is_none());
        assert_eq!(model.preferences(), &saved);
        assert_eq!(
            std::fs::read_to_string(root.join("preferences.toml")).unwrap(),
            source
        );
        let mut reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        reopened.set_capabilities(Some(&caps));
        assert!(reopened.repair_unsupported_api_choices().unwrap().is_none());
        assert_eq!(reopened.preferences(), &saved);
    }

    #[test]
    fn resource_defaults_and_all_legacy_presets_load_exactly() {
        let root = tempdir().unwrap();
        let model = resource_model(root.path());
        assert_eq!(
            (model.preferences.vm.cpus, model.preferences.vm.memory_mib),
            (8, 16_384)
        );
        assert_eq!(
            resource_model(root.path()).preferences(),
            model.preferences()
        );
        for (cpus, memory_mib) in [(2, 4096), (4, 8192), (8, 16_384)] {
            let mut preferences = AppPreferences::default();
            preferences.vm.cpus = cpus;
            preferences.vm.memory_mib = memory_mib;
            let source = toml::to_string(&preferences).unwrap();
            std::fs::write(root.path().join("preferences.toml"), &source).unwrap();
            let model = resource_model(root.path());
            assert_eq!(model.preferences(), &preferences);
            assert_eq!(
                model.cpu_labels()[model.selected_cpu_index()],
                cpus.to_string()
            );
            assert_eq!(
                model.memory_labels()[model.selected_memory_index()],
                crate::storage_capacity::memory_label(memory_mib)
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join("preferences.toml")).unwrap(),
                source
            );
            model.save().unwrap();
            assert_eq!(resource_model(root.path()).preferences(), &preferences);
        }
    }

    #[test]
    fn resource_choices_are_independent_and_round_trip() {
        let root = tempdir().unwrap();
        let mut model = resource_model(root.path());
        for cpu in [0, 3, 13] {
            for memory in [0, 7, 15, 47] {
                let old_memory = model.preferences.vm.memory_mib;
                model
                    .change_and_save(|model| model.select_cpu_cores(cpu))
                    .unwrap();
                assert_eq!(model.preferences.vm.memory_mib, old_memory);
                let old_cpu = model.preferences.vm.cpus;
                model
                    .change_and_save(|model| model.select_memory(memory))
                    .unwrap();
                assert_eq!(model.preferences.vm.cpus, old_cpu);
                assert_eq!(
                    resource_model(root.path()).preferences(),
                    model.preferences()
                );
            }
        }
        assert!(model.select_cpu_cores(14).is_err());
        assert!(model.select_memory(48).is_err());
        // Arbitrary valid saved MiB values keep their exact selected value.
        model.preferences.vm.memory_mib = 9001;
        model.save().unwrap();
        let model = resource_model(root.path());
        assert_eq!(
            model.memory_labels()[model.selected_memory_index()],
            "8.7 GB"
        );
        assert_eq!(model.preferences.vm.memory_mib, 9001);
    }

    #[test]
    fn graphics_memory_is_automatic_by_default_and_never_overcommits_unified_memory() {
        let root = tempdir().unwrap();
        let mut model = resource_model(root.path());
        // 64 GB test Mac with 16 GB of Linux memory: Automatic is what the
        // macOS reserve leaves (64 - 16 - 16 = 32 GB) and isn't written.
        model
            .change_and_save(|model| {
                model.preferences.vm.memory_mib = 16_384;
                Ok(())
            })
            .unwrap();
        assert_eq!(model.selected_graphics_memory_index(), 0);
        assert_eq!(model.graphics_memory_labels()[0], "Automatic (32 GB)");
        assert!(
            !std::fs::read_to_string(model.store.app_preferences_path())
                .unwrap()
                .contains("graphics_memory_mib")
        );
        // Every size offered fits; choosing one round-trips exactly.
        let labels = model.graphics_memory_labels();
        assert_eq!(labels.last().map(String::as_str), Some("32 GB"));
        let index = labels.iter().position(|label| label == "4 GB").unwrap();
        model
            .change_and_save(|model| model.select_graphics_memory(index))
            .unwrap();
        assert_eq!(model.preferences.vm.graphics_memory_mib, 4096);
        let reopened = resource_model(root.path());
        assert_eq!(reopened.preferences(), model.preferences());
        assert!(reopened.vm_summary().contains("4 GB graphics memory"));
        // Raising Linux memory past what leaves room for a chosen size keeps
        // the file and shows the pair as needing a correction.
        let big = model
            .graphics_memory_labels()
            .iter()
            .position(|label| label == "32 GB")
            .unwrap();
        model
            .change_and_save(|model| model.select_graphics_memory(big))
            .unwrap();
        let largest = model.memory_choices().1.len() - 1;
        model
            .change_and_save(|model| model.select_memory(largest))
            .unwrap();
        assert!(model.validate_vm_resources().is_err());
        assert!(
            model
                .resource_notice()
                .contains("leave too little for macOS")
        );
        assert!(
            model.graphics_memory_labels()[model.selected_graphics_memory_index()]
                .starts_with("Saved: 32 GB")
        );
        assert_eq!(
            resource_model(root.path())
                .preferences
                .vm
                .graphics_memory_mib,
            32_768
        );
        model
            .change_and_save(|model| model.select_graphics_memory(0))
            .unwrap();
        assert!(model.validate_vm_resources().is_ok());
        assert_eq!(
            resource_model(root.path()).preferences.vm.memory_mib,
            model.preferences.vm.memory_mib
        );
    }

    #[test]
    fn invalid_saved_graphics_memory_is_visible_until_corrected() {
        let root = tempdir().unwrap();
        let path = resource_model(root.path()).store.app_preferences_path();
        let source = std::fs::read_to_string(&path)
            .unwrap()
            .replace("memory_mib = ", "graphics_memory_mib = 100\nmemory_mib = ");
        std::fs::write(&path, &source).unwrap();
        let mut model = resource_model(root.path());
        assert!(model.validate_vm_resources().is_err());
        assert!(model.vm_summary().contains("invalid (100)"));
        model
            .change_and_save(|model| model.select_graphics_memory(0))
            .unwrap();
        assert!(model.validate_vm_resources().is_ok());
        assert_eq!(
            resource_model(root.path())
                .preferences
                .vm
                .graphics_memory_mib,
            0
        );
    }

    #[test]
    fn resource_invalid_fields_are_visible_and_require_explicit_correction() {
        for (cpu, memory) in [
            ("0", "0"),
            ("65", "512"),
            ("9999", "-1"),
            ("'oops'", "1.5"),
            ("16", "65536"),
        ] {
            let root = tempdir().unwrap();
            let source = toml::to_string(&AppPreferences::default())
                .unwrap()
                .replace("cpus = 4", &format!("cpus = {cpu}"))
                .replace("memory_mib = 8192", &format!("memory_mib = {memory}"));
            let path = root.path().join("preferences.toml");
            std::fs::write(&path, &source).unwrap();
            let mut model = resource_model(root.path());
            assert!(model.cpu_labels()[model.selected_cpu_index()].contains("Saved:"));
            assert!(model.memory_labels()[model.selected_memory_index()].contains("Saved:"));
            assert!(model.resource_notice().contains("Changes are not saved"));
            assert!(model.vm_summary().contains(cpu.trim_matches('\'')));
            assert!(model.save().is_err());
            assert!(model.select_cpu_cores(model.selected_cpu_index()).is_err());
            model
                .change_and_save(|model| model.select_cpu_cores(3))
                .unwrap();
            assert!(model.save().is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
            model
                .change_and_save(|model| model.select_memory(7))
                .unwrap();
            assert!(model.validate_vm_resources().is_ok());
            let restored = resource_model(root.path());
            assert_eq!(
                (
                    restored.preferences.vm.cpus,
                    restored.preferences.vm.memory_mib
                ),
                (4, 8192)
            );
            assert!(!restored.resource_notice().contains("not saved"));
        }
    }

    #[test]
    fn resource_correction_save_failure_restores_warning() {
        let root = tempdir().unwrap();
        let source = toml::to_string(&AppPreferences::default())
            .unwrap()
            .replace("cpus = 4", "cpus = -1");
        std::fs::write(root.path().join("preferences.toml"), source).unwrap();
        let mut model = resource_model(root.path());
        // Force a reliable atomic-write failure, even when tests run as root.
        std::fs::remove_file(root.path().join("preferences.toml")).unwrap();
        std::fs::create_dir(root.path().join("preferences.toml")).unwrap();
        assert!(
            model
                .change_and_save(|model| model.select_cpu_cores(3))
                .is_err()
        );
        assert!(model.cpu_labels()[model.selected_cpu_index()].contains("Saved: -1"));
    }

    #[test]
    fn resource_defaults_are_not_clamped_on_a_small_host() {
        let small = HostResources {
            cores: 4,
            memory_mib: 8192,
            gpu_working_set_mib: 5461,
        };
        let open = |root: &Path| {
            SettingsModel::open_with_host(
                root.to_owned(),
                &default_catalogue_path().unwrap(),
                small,
            )
            .unwrap()
        };
        let fresh = tempdir().unwrap();
        let model = open(fresh.path());
        // 8 GB: 3.5 GB of Linux memory and Automatic (2 GB) graphics memory.
        assert_eq!(
            (
                model.preferences.vm.cpus,
                model.preferences.vm.memory_mib,
                model.preferences.vm.graphics_memory_mib
            ),
            (2, 3584, 0)
        );
        assert_eq!(model.graphics_memory_labels()[0], "Automatic (2 GB)");
        model.save().unwrap();
        // A file saved on a bigger Mac keeps its values for the player to fix.
        let root = tempdir().unwrap();
        let mut preferences = AppPreferences::default();
        preferences.vm.cpus = 4;
        preferences.vm.memory_mib = 8192;
        PreferencesStore::new(root.path().to_owned())
            .unwrap()
            .save_app(&preferences)
            .unwrap();
        let model = open(root.path());
        assert_eq!(
            (model.preferences.vm.cpus, model.preferences.vm.memory_mib),
            (4, 8192)
        );
        assert!(model.cpu_labels()[model.selected_cpu_index()].contains("Saved: 4"));
        assert!(model.memory_labels()[model.selected_memory_index()].contains("Saved: 8192"));
        assert!(model.save().is_err());
    }

    #[test]
    fn first_launch_seeds_routes_desktop_and_light_logging_once() {
        let root = tempdir().unwrap();
        let model = resource_model(root.path());
        let graphics = &model.preferences().graphics;
        assert_eq!(
            graphics.desktop,
            limen_core::DesktopProfile::ZinkVenusKosmickrisp
        );
        for (api, id) in FRESH_API_STACKS {
            assert_eq!(graphics.stack_for_api(api), Some(id));
        }
        assert_eq!(
            graphics.stack_for_api(limen_core::GraphicsApiFamily::Vulkan),
            Some("venus-kosmickrisp")
        );
        assert_eq!(
            model.preferences().vm.game_logs,
            limen_core::GameLogs::Minimal
        );
        assert_eq!(
            model.preferences().vm.disk_gib,
            limen_core::DEFAULT_DISK_GIB
        );
        model.save().unwrap();
        // The seed is written once; a later different host doesn't rewrite it.
        let reopened = SettingsModel::open_with_host(
            root.path().to_owned(),
            &default_catalogue_path().unwrap(),
            HostResources {
                cores: 8,
                memory_mib: 16_384,
                gpu_working_set_mib: 10_922,
            },
        )
        .unwrap();
        assert_eq!(reopened.preferences(), model.preferences());
    }

    #[test]
    fn saved_native_vulkan_fallback_survives_new_defaults() {
        let (mut model, root) = model();
        model.preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::Vulkan,
            "venus-moltenvk".into(),
        );
        model.save().unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(
            reopened
                .preferences()
                .graphics
                .stack_for_api(limen_core::GraphicsApiFamily::Vulkan),
            Some("venus-moltenvk")
        );
        assert!(
            reopened
                .api_stack_labels(limen_core::GraphicsApiFamily::Vulkan)
                .iter()
                .any(|label| label == "Vulkan · MoltenVK (fallback)")
        );
    }

    /// An existing machine whose saved preferences made no choices yet;
    /// a first launch is covered by `first_launch_seeds_*` instead.
    fn model() -> (SettingsModel, PathBuf) {
        let directory = tempdir().unwrap();
        let root = directory.keep();
        PreferencesStore::new(root.clone())
            .unwrap()
            .save_app(&AppPreferences::default())
            .unwrap();
        let model = SettingsModel::open(root.clone(), &default_catalogue_path().unwrap()).unwrap();
        (model, root)
    }

    #[test]
    fn audit_api_changes_preserve_options_and_same_route_is_noop() {
        use limen_core::{GraphicsApiFamily, RuntimeCapabilities};
        let (mut model, root) = model();
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxvk-moltenvk".to_owned());
        model.select_graphics_option("drawable-count", 0).unwrap();
        model.select_graphics_option("graphics-debug", 1).unwrap();
        model.select_graphics_option("reported-gpu", 1).unwrap();
        model
            .select_graphics_option("d3d12-shader-model-66", 1)
            .unwrap();
        model
            .select_graphics_option("d3d12-claimed-feature-level", 2)
            .unwrap();
        let before = model.preferences.clone();
        let current = model.selected_api_stack_index(GraphicsApiFamily::D3d11);
        // Selecting the provisional saved/default row remains a no-op.
        model
            .select_api_stack(GraphicsApiFamily::D3d11, current)
            .unwrap();
        assert_eq!(model.preferences, before);

        let capabilities: RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        model.set_capabilities(Some(&capabilities));
        let index = model
            .api_stack_choices(GraphicsApiFamily::D3d11)
            .iter()
            .position(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap();
        model
            .change_and_save(|model| model.select_api_stack(GraphicsApiFamily::D3d11, index + 1))
            .unwrap();
        assert_eq!(
            model.preferences.graphics.option_values,
            before.graphics.option_values
        );
        let legacy_index = model
            .catalogue
            .stacks
            .iter()
            .position(|s| s.id == "dxvk-kosmickrisp")
            .unwrap();
        model.select_graphics_stack(legacy_index).unwrap();
        assert_eq!(
            model.preferences.graphics.option_values,
            before.graphics.option_values
        );
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.preferences(), model.preferences());

        let software = model
            .catalogue
            .stacks
            .iter()
            .position(|stack| stack.id == "wined3d-llvmpipe")
            .unwrap();
        let before = model.preferences.clone();
        let error = model
            .change_and_save(|model| model.select_graphics_stack(software))
            .unwrap_err();
        assert!(error.to_string().contains("Choose another graphics option"));
        assert_eq!(model.preferences, before);
    }

    #[test]
    fn audit_desktop_change_keeps_other_apis_and_lists_only_adjusted_route() {
        use limen_core::{DesktopProfile, GraphicsApiFamily};
        let (mut model, root) = model();
        model.preferences.graphics.desktop = DesktopProfile::VirglCgl;
        model.preferences.graphics.api_stacks = [
            (GraphicsApiFamily::D3d11, "dxvk-kosmickrisp".to_owned()),
            (GraphicsApiFamily::OpenGl, "virgl-cgl".to_owned()),
            (
                GraphicsApiFamily::D3d12,
                "vkd3d-proton-kosmickrisp".to_owned(),
            ),
            (GraphicsApiFamily::Vulkan, "venus-moltenvk".to_owned()),
        ]
        .into();
        model
            .select_graphics_option("d3d12-shader-model-66", 1)
            .unwrap();
        let before = model.preferences.clone();
        model
            .change_and_save(|model| model.switch_desktop_profile(1))
            .unwrap();
        assert_eq!(
            model.preferences.graphics.api_stacks[&GraphicsApiFamily::OpenGl],
            "wined3d-gl"
        );
        for api in [
            GraphicsApiFamily::D3d11,
            GraphicsApiFamily::D3d12,
            GraphicsApiFamily::Vulkan,
        ] {
            assert_eq!(
                model.preferences.graphics.api_stacks[&api],
                before.graphics.api_stacks[&api]
            );
        }
        assert_eq!(
            model.preferences.graphics.option_values,
            before.graphics.option_values
        );
        assert_eq!(
            model.desktop_switch_summary(&before).unwrap(),
            "OpenGL reset to match Desktop graphics."
        );
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.preferences(), model.preferences());
    }

    #[test]
    fn audit_nonrepresentative_api_conflict_fails_save_and_start() {
        use limen_core::{DesktopProfile, GraphicsApiFamily};
        let (mut model, root) = model();
        let saved = std::fs::read_to_string(root.join("preferences.toml")).unwrap();
        model.preferences.graphics.desktop = DesktopProfile::VirglCgl;
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxvk-kosmickrisp".to_owned());
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::OpenGl, "wined3d-gl".to_owned());
        assert!(
            model
                .save()
                .unwrap_err()
                .to_string()
                .contains("WineD3D / VirGL / ANGLE")
        );
        assert!(
            crate::vm_service::validate_start_settings(
                model.preferences(),
                model.selected_graphics_stack().unwrap()
            )
            .unwrap_err()
            .to_string()
            .contains("WineD3D / VirGL / ANGLE")
        );
        assert_eq!(
            std::fs::read_to_string(root.join("preferences.toml")).unwrap(),
            saved
        );
    }

    #[test]
    fn typed_disk_sizes_are_bounded_and_kept_exactly() {
        let (mut model, _root) = model();
        assert!(model.set_disk_size_gib(DISK_SIZE_MIN_GIB - 1).is_err());
        assert!(model.set_disk_size_gib(DISK_SIZE_MAX_GIB + 1).is_err());
        model.set_disk_size_gib(559).unwrap();
        assert_eq!(model.disk_size_gib(), 559);
        assert_eq!(
            model.disk_size_choice_labels()[model.selected_disk_size_index()],
            "600 GB (Custom)"
        );
    }

    #[test]
    fn audit_custom_resolution_and_disk_choices_are_exact_and_persist() {
        let (mut model, root) = model();
        model.preferences.display.width = 1600;
        model.preferences.display.height = 900;
        model.preferences.vm.disk_gib = 96;
        assert_eq!(
            model.resolution_choice_labels()[model.selected_resolution_index()],
            "1600 × 900 (custom)"
        );
        assert_eq!(
            model.disk_size_choice_labels()[model.selected_disk_size_index()],
            "103 GB (Custom)"
        );
        model
            .select_resolution(model.selected_resolution_index())
            .unwrap();
        model
            .select_disk_size(model.selected_disk_size_index())
            .unwrap();
        model
            .change_and_save(|model| model.select_audio(0))
            .unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(
            (
                reopened.preferences.display.width,
                reopened.preferences.display.height,
                reopened.preferences.vm.disk_gib
            ),
            (1600, 900, 96)
        );
        assert_eq!(
            reopened.resolution_choice_labels()[reopened.selected_resolution_index()],
            "1600 × 900 (custom)"
        );
        assert_eq!(
            reopened.disk_size_choice_labels()[reopened.selected_disk_size_index()],
            "103 GB (Custom)"
        );
    }

    #[test]
    fn local_network_access_defaults_off_and_persists() {
        let (mut model, root) = model();
        assert_eq!(model.selected_local_network_index(), 0);
        model.select_desktop_profile(1).unwrap();
        model
            .change_and_save(|model| model.select_local_network(1))
            .unwrap();
        assert!(model.select_local_network(2).is_err());
        let reopened =
            SettingsModel::open(root.clone(), &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.selected_local_network_index(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn developer_access_defaults_off_and_persists_both_switches() {
        let (mut model, root) = model();
        assert_eq!(model.selected_developer_ssh_index(), 0);
        assert_eq!(model.selected_developer_console_index(), 0);
        model.select_desktop_profile(1).unwrap();
        model
            .change_and_save(|model| model.select_developer_ssh(1))
            .unwrap();
        model
            .change_and_save(|model| model.select_developer_console(1))
            .unwrap();
        assert!(model.select_developer_ssh(2).is_err());
        assert!(model.select_developer_console(2).is_err());
        let reopened =
            SettingsModel::open(root.clone(), &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.selected_developer_ssh_index(), 1);
        assert_eq!(reopened.selected_developer_console_index(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rc2_policy_rejects_unqualified_settings_without_saving_them() {
        let root = tempdir().unwrap();
        let catalogue = root.path().join("graphics-catalogue.toml");
        std::fs::copy(default_catalogue_path().unwrap(), &catalogue).unwrap();
        std::fs::write(
            root.path().join("prerelease-settings.json"),
            include_str!("../tests/fixtures/settings-policy.json"),
        )
        .unwrap();
        let mut model = SettingsModel::open(root.path().join("data"), &catalogue).unwrap();
        let capabilities: limen_core::RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/zink-capabilities.json")).unwrap();
        model.set_capabilities(Some(&capabilities));
        // Retain the saved 2560x1440 Retina preference.
        model.preferences.display.width = 2560;
        model.preferences.display.height = 1440;
        model.preferences.display.retina_scale = limen_core::RetinaScale::Retina;
        // ...and the then-fixed 4-core/8 GiB VM with verbose game logs.
        model.preferences.vm.cpus = 4;
        model.preferences.vm.memory_mib = 8192;
        model.preferences.vm.game_logs = limen_core::GameLogs::Verbose;
        model.save().unwrap();
        let before = model.preferences.clone();
        assert!(
            model
                .change_and_save(|model| model.select_cpu_cores(1))
                .is_err()
        );
        assert!(
            model
                .change_and_save(|model| model.select_memory(3))
                .is_err()
        );
        assert!(
            model
                .change_and_save(|model| model.switch_desktop_profile(2))
                .unwrap_err()
                .to_string()
                .contains("isn’t ready for games")
        );
        assert_eq!(model.preferences, before);
        assert!(
            model
                .change_and_save(|model| model.select_retina_scale(0))
                .is_err()
        );
        assert!(
            model
                .change_and_save(|model| model.select_graphics_option("drawable-count", 0))
                .is_err()
        );
        assert!(
            model
                .change_and_save(|model| model.select_fex_cache_policy(1))
                .is_err()
        );
        assert!(
            model
                .change_and_save(
                    |model| model.select_api_stack(limen_core::GraphicsApiFamily::D3d11, 0)
                )
                .is_err()
        );
        assert_eq!(model.preferences, before);
        assert!(
            model
                .api_stack_choices(limen_core::GraphicsApiFamily::Vulkan)
                .is_empty()
        );
        assert_eq!(
            model
                .api_stack_choices(limen_core::GraphicsApiFamily::D3d11)
                .len(),
            1
        );
        for index in 0..4 {
            model
                .change_and_save(|model| model.select_clipboard(index))
                .unwrap();
        }
        assert_eq!(model.store.load_app().unwrap(), model.preferences);
        assert!(model.acceptance_inventory().unwrap()["prerelease_policy"].is_object());
    }

    #[test]
    fn test_all_policy_seeds_zink_but_respects_live_quarantines() {
        let root = tempdir().unwrap();
        let catalogue = root.path().join("graphics-catalogue.toml");
        std::fs::copy(default_catalogue_path().unwrap(), &catalogue).unwrap();
        std::fs::write(
            root.path().join("prerelease-settings.json"),
            include_str!("../../../config/prerelease-settings-test-all.json"),
        )
        .unwrap();
        let mut model = SettingsModel::open(root.path().join("data"), &catalogue).unwrap();
        assert_eq!(
            model.preferences.graphics.desktop,
            limen_core::DesktopProfile::ZinkVenusKosmickrisp
        );
        let capabilities: limen_core::RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/zink-capabilities.json")).unwrap();
        model.set_capabilities(Some(&capabilities));
        model.save().unwrap();
        assert!(
            !model
                .api_stack_choices(limen_core::GraphicsApiFamily::D3d11)
                .is_empty()
        );
        assert!(model.choice_unavailable_reason("desktop", 2).is_none());
        assert!(model.choice_unavailable_reason("input", 0).is_some());
        assert!(model.choice_unavailable_reason("input", 1).is_none());
        model
            .change_and_save(|model| model.select_retina_scale(0))
            .unwrap();
        model
            .change_and_save(|model| model.select_fex_cache_policy(1))
            .unwrap();
    }

    #[test]
    fn cgl_desktop_offers_dxvk_for_d3d11() {
        use limen_core::GraphicsApiFamily;
        let (mut model, _) = model();
        model.select_desktop_profile(2).unwrap();
        let capabilities: limen_core::RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/zink-capabilities.json")).unwrap();
        model.set_capabilities(Some(&capabilities));
        // the CGL desktop imports Venus frames.
        let choices = model.api_stack_choices(GraphicsApiFamily::D3d11);
        assert!(choices.iter().any(|stack| stack.transport == "venus"));
        assert!(
            choices
                .iter()
                .all(|stack| stack.transport != "virgl" || stack.host_target == "cgl")
        );
        assert!(
            model
                .api_unavailable_reason(GraphicsApiFamily::D3d11)
                .is_none()
        );
    }

    #[test]
    fn rejected_settings_action_restores_live_and_saved_preferences() {
        let (mut model, root) = model();
        model.select_desktop_profile(1).unwrap();
        model.save().unwrap();
        let previous = model.preferences().clone();
        // The desktop needs virtual input devices, so Input Off is rejected.
        assert!(
            model
                .change_and_save(|model| model.select_input(0))
                .is_err()
        );
        assert_eq!(model.preferences(), &previous);
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.preferences(), &previous);
    }

    #[test]
    fn save_rejects_desktop_transport_conflicts_before_persistence() {
        let (mut model, root) = model();
        let saved = std::fs::read_to_string(root.join("preferences.toml")).unwrap();
        model.select_desktop_profile(2).unwrap();
        model.preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "wined3d-gl".to_owned(),
        );
        assert!(
            model.save().is_err(),
            "CGL desktop saved with an ANGLE VirGL stack"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("preferences.toml")).unwrap(),
            saved
        );
        model.preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "wined3d-gl".to_owned(),
        );
        model.select_desktop_profile(3).unwrap();
        assert!(
            model.save().is_err(),
            "Zink desktop saved with VirGL API stack"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("preferences.toml")).unwrap(),
            saved
        );
    }

    #[test]
    fn desktop_input_off_is_rejected_without_changing_saved_preferences() {
        let (mut model, root) = model();
        model.switch_desktop_profile(3).unwrap();
        model.save().unwrap();
        let before = model.preferences().clone();
        let error = model
            .change_and_save(|model| model.select_input(0))
            .unwrap_err();
        assert!(error.to_string().contains("keyboard and mouse"));
        assert_eq!(model.preferences(), &before);
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.preferences(), &before);
    }

    #[test]
    fn every_desktop_switch_saves_a_boot_compatible_selection() {
        for first in 1..=3 {
            for second in 1..=3 {
                let (mut model, root) = model();
                model
                    .change_and_save(|model| model.switch_desktop_profile(first))
                    .unwrap();
                let before = model.preferences().clone();
                model
                    .change_and_save(|model| model.switch_desktop_profile(second))
                    .unwrap();
                assert_eq!(model.selected_desktop_index(), second);
                crate::vm_service::validate_desktop_stack(
                    model.preferences(),
                    model.selected_graphics_stack().unwrap(),
                    &model.catalogue,
                )
                .unwrap();
                if first == second {
                    assert_eq!(model.preferences(), &before);
                }
                let reopened =
                    SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
                assert_eq!(model.preferences(), reopened.preferences());
            }
        }
    }

    /// Synthetic policy control, never reported as probed hardware support.
    /// Satisfy each launchable stack's declared capability contract so no
    /// currently unavailable host lane can hide a route from the product test.
    fn route_matrix_capabilities(
        model: &SettingsModel,
        synthetic: bool,
    ) -> limen_core::RuntimeCapabilities {
        let mut capabilities: limen_core::RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/zink-capabilities.json")).unwrap();
        if synthetic {
            for stack in model
                .catalogue
                .stacks
                .iter()
                .filter(|stack| stack.launchable)
            {
                let backend = capabilities.backends.get_mut(&stack.backend).unwrap();
                backend.available = true;
                if !backend.translators.contains(&stack.translator) {
                    backend.translators.push(stack.translator);
                }
                backend
                    .features
                    .extend(stack.requirements.backend_features.clone());
                if let Some(vulkan) = backend.vulkan.as_mut() {
                    let req = &stack.requirements;
                    if let Some(minimum) = req.minimum_vulkan_api {
                        vulkan.api_version = vulkan.api_version.max(minimum);
                    }
                    vulkan.features.extend(req.vulkan_features.clone());
                    vulkan.extensions.extend(req.vulkan_extensions.clone());
                    vulkan.properties.extend(req.vulkan_properties.clone());
                    for (name, value) in &req.minimum_vulkan_limits {
                        vulkan
                            .limits
                            .entry(name.clone())
                            .and_modify(|old| *old = (*old).max(*value))
                            .or_insert(*value);
                    }
                }
            }
        }
        capabilities
    }

    #[test]
    fn every_selectable_seven_api_route_product_is_boot_compatible() {
        use limen_core::GraphicsApiFamily;
        const APIS: [GraphicsApiFamily; 7] = [
            GraphicsApiFamily::D3d8,
            GraphicsApiFamily::D3d9,
            GraphicsApiFamily::D3d10,
            GraphicsApiFamily::D3d11,
            GraphicsApiFamily::D3d12,
            GraphicsApiFamily::OpenGl,
            GraphicsApiFamily::Vulkan,
        ];
        fn walk(
            model: &mut SettingsModel,
            depth: usize,
            seen: &mut std::collections::BTreeSet<(GraphicsApiFamily, String)>,
        ) -> usize {
            if depth == APIS.len() {
                let stack = model.selected_graphics_stack().unwrap();
                crate::vm_service::validate_desktop_stack(
                    model.preferences(),
                    stack,
                    &model.catalogue,
                )
                .unwrap();
                limen_core::resolve_session_host_vulkan_lane(
                    &model.catalogue,
                    model.preferences(),
                    stack,
                )
                .unwrap();
                return 1;
            }
            let api = APIS[depth];
            let before = model.preferences.clone();
            let mut count = 0;
            let choices: Vec<_> = model
                .api_stack_choices(api)
                .iter()
                .map(|s| s.id.clone())
                .collect();
            // Include Automatic and every visible route. Rejections are checked
            // separately against the complete catalogue below.
            for choice in 0..=choices.len() {
                let offered = !choices.is_empty();
                let result = model.select_api_stack(api, choice);
                if offered {
                    result.unwrap();
                    if choice > 0 {
                        seen.insert((api, choices[choice - 1].clone()));
                    }
                    count += walk(model, depth + 1, seen);
                } else {
                    assert!(result.is_err(), "disabled route accepted: {api:?}/{choice}");
                    assert_eq!(model.preferences, before);
                }
                model.preferences = before.clone();
            }
            count
        }
        let mut total = 0;
        let mut seen = std::collections::BTreeSet::new();
        for synthetic in [false, true] {
            for desktop in 1..=3 {
                let (mut model, root) = model();
                model.switch_desktop_profile(desktop).unwrap();
                let capabilities = route_matrix_capabilities(&model, synthetic);
                model.set_capabilities(Some(&capabilities));
                // Exercise all optional routes; don't let seeded choices hide a dimension.
                model.preferences.graphics.api_stacks.clear();
                let count = walk(&mut model, 0, &mut seen);
                eprintln!(
                    "synthetic={synthetic} desktop {desktop}: {count} selectable seven-API route combinations"
                );
                total += count;
                std::fs::remove_dir_all(root).unwrap();
            }
        }
        let (model, root) = model();
        for stack in model
            .catalogue
            .stacks
            .iter()
            .filter(|stack| stack.launchable && crate::vm_service::player_graphics_route(stack))
        {
            for api in &stack.requirements.api_families {
                if !stack.api_blockers.contains_key(api)
                    && crate::vm_service::player_api_route(stack, *api)
                {
                    assert!(
                        seen.contains(&(*api, stack.id.clone())),
                        "route missing from matrix: {api:?}/{}",
                        stack.id
                    );
                }
            }
        }
        std::fs::remove_dir_all(root).unwrap();
        assert!(total > 1000, "route matrix unexpectedly shrank: {total}");
    }

    #[test]
    fn compatibility_option_products_preserve_routes_and_host_lanes() {
        fn check(model: &SettingsModel) -> usize {
            let stack = model.selected_graphics_stack().unwrap();
            resolve_graphics_preferences(&model.catalogue, model.preferences(), None).unwrap();
            crate::vm_service::validate_desktop_stack(model.preferences(), stack, &model.catalogue)
                .unwrap();
            limen_core::resolve_session_host_vulkan_lane(
                &model.catalogue,
                model.preferences(),
                stack,
            )
            .unwrap();
            1
        }
        // Every pair of option values on every route: any two options that
        // conflict show up, without walking the full product of all options.
        fn option_pairs(model: &mut SettingsModel) -> usize {
            let options: Vec<_> = model
                .graphics_option_settings()
                .unwrap()
                .into_iter()
                .filter(|option| option.supported)
                .map(|option| (option.id, option.values.len()))
                .collect();
            let before = model.preferences.clone();
            let mut count = check(model);
            let mut select = |model: &mut SettingsModel, choices: &[(&str, usize)]| {
                for &(id, choice) in choices {
                    model.select_graphics_option(id, choice).unwrap();
                    assert_eq!(
                        model.preferences.graphics.api_stacks,
                        before.graphics.api_stacks
                    );
                }
                count += check(model);
                model.preferences = before.clone();
            };
            for (first, (a, a_values)) in options.iter().enumerate() {
                for a_choice in 0..*a_values {
                    select(model, &[(a, a_choice)]);
                    for (b, b_values) in &options[first + 1..] {
                        for b_choice in 0..*b_values {
                            select(model, &[(a, a_choice), (b, b_choice)]);
                        }
                    }
                }
            }
            count
        }
        let mut count = 0;
        for synthetic in [false, true] {
            for desktop in 1..=3 {
                let (mut model, root) = model();
                model.switch_desktop_profile(desktop).unwrap();
                let capabilities = route_matrix_capabilities(&model, synthetic);
                model.set_capabilities(Some(&capabilities));
                let ids: Vec<_> = model
                    .api_stack_choices(limen_core::GraphicsApiFamily::D3d11)
                    .iter()
                    .map(|s| s.id.clone())
                    .collect();
                for id in ids {
                    let before = model.preferences.clone();
                    let choice = model
                        .api_stack_choices(limen_core::GraphicsApiFamily::D3d11)
                        .iter()
                        .position(|s| s.id == id)
                        .unwrap()
                        + 1;
                    model
                        .select_api_stack(limen_core::GraphicsApiFamily::D3d11, choice)
                        .unwrap();
                    count += option_pairs(&mut model);
                    model.preferences = before;
                }
                std::fs::remove_dir_all(root).unwrap();
            }
        }
        eprintln!("{count} route/compatibility-option products");
        assert!(count >= 1000);
    }

    /// `base`, plus each choice of one field and of every two fields.
    fn value_pairs(sizes: &[usize], base: &[usize]) -> Vec<Vec<usize>> {
        let mut combinations = vec![base.to_vec()];
        for first in 0..sizes.len() {
            for second in first + 1..sizes.len() {
                for a in 0..sizes[first] {
                    for b in 0..sizes[second] {
                        let mut combination = base.to_vec();
                        combination[first] = a;
                        combination[second] = b;
                        combinations.push(combination);
                    }
                }
            }
        }
        combinations
    }

    #[test]
    fn non_graphics_picker_product_round_trips_for_each_desktop() {
        const INPUT: usize = 9;
        type Selector = fn(&mut SettingsModel, usize) -> Result<()>;
        let fields: &[(usize, Selector)] = &[
            (
                SettingsModel::resolution_labels().len(),
                SettingsModel::select_resolution,
            ),
            (
                SettingsModel::retina_scale_labels().len(),
                SettingsModel::select_retina_scale,
            ),
            (
                SettingsModel::fullscreen_labels().len(),
                SettingsModel::select_fullscreen,
            ),
            (
                SettingsModel::resize_policy_labels().len(),
                SettingsModel::select_resize_policy,
            ),
            (
                SettingsModel::refresh_target_labels().len(),
                SettingsModel::select_refresh_target,
            ),
            (3, SettingsModel::select_cpu_cores),
            (1, SettingsModel::select_memory),
            (
                SettingsModel::enabled_labels().len(),
                SettingsModel::select_networking,
            ),
            (
                SettingsModel::enabled_labels().len(),
                SettingsModel::select_audio,
            ),
            (
                SettingsModel::enabled_labels().len(),
                SettingsModel::select_input,
            ),
            (
                SettingsModel::clipboard_labels().len(),
                SettingsModel::select_clipboard,
            ),
            (
                SettingsModel::fex_cache_policy_labels().len(),
                SettingsModel::select_fex_cache_policy,
            ),
            (
                SettingsModel::disk_size_labels().len(),
                SettingsModel::select_disk_size,
            ),
            (
                SettingsModel::game_log_labels().len(),
                SettingsModel::select_game_logs,
            ),
        ];
        let count = fields.iter().map(|(count, _)| count).product::<usize>();
        assert_eq!(count, 165_888);
        // Every pair of values across two pickers, others at a valid base:
        // pickers that conflict show up without walking all 165,888 products.
        let mut base = vec![0; fields.len()];
        base[INPUT] = 1;
        let sizes: Vec<_> = fields.iter().map(|(size, _)| *size).collect();
        let combinations = value_pairs(&sizes, &base);
        for desktop in 1..=3 {
            let (mut model, _) = model();
            model.switch_desktop_profile(desktop).unwrap();
            for combination in &combinations {
                for (field, (&choice, (_, select))) in combination.iter().zip(fields).enumerate() {
                    if field == INPUT && choice == 0 {
                        // Rejected UI value still gets schema round-trip coverage.
                        assert!(select(&mut model, 0).is_err());
                        model.preferences.vm.input = false;
                    } else {
                        select(&mut model, choice).unwrap();
                    }
                }
                model.preferences().validate().unwrap();
                let validation = crate::vm_service::validate_desktop_stack(
                    model.preferences(),
                    model.selected_graphics_stack().unwrap(),
                    &model.catalogue,
                );
                if model.preferences.vm.input {
                    validation.unwrap();
                } else {
                    assert!(
                        validation
                            .unwrap_err()
                            .to_string()
                            .contains("keyboard and mouse")
                    );
                }
                let source = toml::to_string(model.preferences()).unwrap();
                assert_eq!(
                    AppPreferences::from_toml(&source).unwrap(),
                    *model.preferences()
                );
            }
        }
    }

    #[test]
    fn shared_folders_add_name_toggle_remove_and_persist() {
        let (mut model, root) = model();
        assert_eq!(model.shared_folder_labels(), ["No shared folders"]);
        let games = PathBuf::from("/Volumes/Games/LimenTestGames");
        assert_eq!(model.add_shared_folder(games.clone()).unwrap(), 0);
        assert!(
            model.add_shared_folder(games.clone()).is_err(),
            "duplicate path"
        );
        let other = PathBuf::from("/Volumes/Other/LimenTestGames");
        assert_eq!(model.add_shared_folder(other).unwrap(), 1);
        assert!(model.add_shared_folder(PathBuf::from("relative")).is_err());
        model.select_shared_folder_access(1, 1).unwrap();
        assert_eq!(model.shared_folder_access_index(1), 1);
        assert_eq!(
            model.shared_folder_labels(),
            [
                "/mnt/mac/Shared/LimenTestGames — /Volumes/Games/LimenTestGames",
                "/mnt/mac/Shared/LimenTestGames-2 — /Volumes/Other/LimenTestGames (read only)",
            ]
        );
        model.save().unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(
            reopened.preferences().vm.shared_folders,
            model.preferences().vm.shared_folders
        );
        model.remove_shared_folder(0).unwrap();
        assert_eq!(
            model.preferences().vm.shared_folders[0].name,
            "LimenTestGames-2"
        );
        assert!(model.remove_shared_folder(5).is_err());
        assert!(model.select_shared_folder_access(0, 2).is_err());
    }

    #[test]
    fn current_guest_report_reaches_the_zink_session_api_picker() {
        use crate::vm_output::VmOutputIngress;
        use limen_core::{DesktopProfile, GraphicsApiFamily, RuntimeCapabilities};
        use std::io::Cursor;

        let payload = include_str!("../tests/fixtures/runtime5-capabilities.json");
        let source = format!("LIMEN_CAPABILITIES_REPORT:{}\n", payload.trim());
        let mut ingress = VmOutputIngress::new(Cursor::new(source), Cursor::new(Vec::<u8>::new()));
        let lines = ingress.drain_after_process_exit();
        let report = lines
            .iter()
            .find_map(|line| line.line.strip_prefix("LIMEN_CAPABILITIES_REPORT:"))
            .expect("the real guest report must reach the controller intact");
        let capabilities: RuntimeCapabilities = serde_json::from_str(report).unwrap();
        let (mut model, _root) = model();
        model.preferences.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        model.set_capabilities(Some(&capabilities));
        assert!(
            model
                .api_stack_choices(GraphicsApiFamily::D3d11)
                .iter()
                .any(|stack| stack.id == "dxvk-kosmickrisp")
        );
    }

    #[test]
    fn api_picker_shows_defaults_then_refines_with_guest_capabilities() {
        use limen_core::{GraphicsApiFamily, RuntimeCapabilities};
        let (mut model, root) = model();
        assert!(
            model
                .api_stack_choices(GraphicsApiFamily::D3d11)
                .iter()
                .any(|s| s.id == "dxvk-kosmickrisp")
        );
        let mut capabilities: RuntimeCapabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        capabilities
            .backends
            .get_mut(&limen_core::GraphicsBackend::ZinkVenusKosmicKrisp)
            .unwrap()
            .available = false;
        capabilities
            .backends
            .get_mut(&limen_core::GraphicsBackend::NeptuneDxmt)
            .unwrap()
            .features
            .retain(|feature| feature != "arm64ec");
        model.set_capabilities(Some(&capabilities));
        assert!(
            !model
                .api_stack_choices(GraphicsApiFamily::D3d11)
                .iter()
                .any(|stack| stack.id == "dxmt")
        );
        capabilities
            .backends
            .get_mut(&limen_core::GraphicsBackend::NeptuneDxmt)
            .unwrap()
            .features
            .push("arm64ec".to_owned());
        model.set_capabilities(Some(&capabilities));
        let index = model
            .api_stack_choices(GraphicsApiFamily::D3d11)
            .iter()
            .position(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap()
            + 1;
        model
            .select_api_stack(GraphicsApiFamily::D3d11, index)
            .unwrap();
        model.save().unwrap();
        assert_eq!(
            model
                .preferences()
                .graphics
                .stack_for_api(GraphicsApiFamily::D3d11),
            Some("dxvk-kosmickrisp")
        );
        assert_eq!(
            model.preferences().graphics.desktop,
            limen_core::DesktopProfile::Unselected
        );
        let text = std::fs::read_to_string(root.join("preferences.toml")).unwrap();
        assert!(!text.contains("\nstack ="));
        assert!(
            !model
                .api_stack_choices(GraphicsApiFamily::OpenGl)
                .iter()
                .any(|stack| stack.id == "wined3d-zink-kosmickrisp")
        );
        let vulkan = capabilities.backends[&limen_core::GraphicsBackend::VenusMoltenVk]
            .vulkan
            .clone();
        let zink = capabilities
            .backends
            .get_mut(&limen_core::GraphicsBackend::ZinkVenusKosmicKrisp)
            .unwrap();
        zink.available = true;
        zink.features = vec![
            "opengl".to_owned(),
            "vulkan".to_owned(),
            "virtio-gpu".to_owned(),
        ];
        zink.vulkan = vulkan;
        zink.translators = vec![limen_core::ApiTranslator::WineD3d];
        model.set_capabilities(Some(&capabilities));
        assert!(
            model
                .api_stack_choices(GraphicsApiFamily::OpenGl)
                .iter()
                .any(|stack| stack.id == "wined3d-zink-kosmickrisp")
        );
    }

    #[test]
    fn live_failures_are_filtered_and_profile_switch_resets_neptune() {
        use limen_core::GraphicsApiFamily;
        let (mut model, _) = model();
        let capabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        model.set_capabilities(Some(&capabilities));
        model.select_desktop_profile(3).unwrap();
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxmt".into());
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d9, "wined3d-llvmpipe".into());
        model.switch_desktop_profile(1).unwrap();
        assert_eq!(
            model.preferences.graphics.api_stacks[&GraphicsApiFamily::D3d11],
            "dxvk-kosmickrisp"
        );
        assert!(
            !model
                .api_stack_choices(GraphicsApiFamily::D3d11)
                .iter()
                .any(|s| s.id == "dxmt")
        );
        assert!(
            !model
                .api_stack_choices(GraphicsApiFamily::D3d10)
                .iter()
                .any(|s| s.id == "wined3d-gl")
        );
        assert_eq!(
            model.preferences.graphics.api_stacks[&GraphicsApiFamily::D3d9],
            "dxvk-kosmickrisp"
        );
        assert!(
            !model
                .api_stack_choices(GraphicsApiFamily::D3d9)
                .iter()
                .any(|s| s.id == "wined3d-llvmpipe")
        );
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d9, "wined3d-llvmpipe".into());
        assert!(
            model.save().is_err(),
            "save accepted the quarantined ANGLE pairing"
        );
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d9, "dxvk-kosmickrisp".into());
        model.switch_desktop_profile(3).unwrap();
        assert!(
            !model
                .api_stack_choices(GraphicsApiFamily::D3d9)
                .iter()
                .any(|s| s.id == "wined3d-llvmpipe")
        );
        assert!(
            model
                .api_stack_choices(GraphicsApiFamily::D3d11)
                .iter()
                .any(|s| s.id == "dxmt")
        );
    }

    #[test]
    fn api_choices_allow_another_host_driver_per_process() {
        use limen_core::GraphicsApiFamily;
        let (mut model, _) = model();
        model
            .preferences
            .graphics
            .api_stacks
            .insert(GraphicsApiFamily::D3d11, "dxvk-moltenvk".to_owned());
        let find = |id: &str| model.catalogue.stacks.iter().find(|s| s.id == id).unwrap();
        assert!(model.api_choice_is_session_compatible(
            GraphicsApiFamily::D3d12,
            find("wine-vkd3d-moltenvk"),
        ));
        // each process names its own host Vulkan driver.
        assert!(model.api_choice_is_session_compatible(
            GraphicsApiFamily::D3d12,
            find("wine-vkd3d-kosmickrisp"),
        ));
        assert!(model.api_choice_is_session_compatible(
            GraphicsApiFamily::OpenGl,
            find("wined3d-zink-kosmickrisp"),
        ));
    }

    #[test]
    fn zink_desktop_offers_moltenvk_but_filters_legacy_gl_choices() {
        use limen_core::GraphicsApiFamily;
        let (mut model, _) = model();
        model.select_desktop_profile(3).unwrap();
        let find = |id: &str| model.catalogue.stacks.iter().find(|s| s.id == id).unwrap();
        assert!(
            model.api_choice_is_session_compatible(
                GraphicsApiFamily::D3d11,
                find("dxvk-kosmickrisp"),
            )
        );
        assert!(
            model
                .api_choice_is_session_compatible(GraphicsApiFamily::D3d11, find("dxvk-moltenvk"),)
        );
        assert!(
            !model.api_choice_is_session_compatible(GraphicsApiFamily::OpenGl, find("wined3d-gl"),)
        );
    }

    #[test]
    fn unavailable_saved_api_choice_is_hidden_and_preserved_until_capabilities_arrive() {
        use limen_core::GraphicsApiFamily;
        let (mut model, _) = model();
        model.preferences.graphics.api_stacks.insert(
            GraphicsApiFamily::OpenGl,
            "wined3d-zink-kosmickrisp".to_owned(),
        );
        assert!(!model.api_stack_labels(GraphicsApiFamily::OpenGl).is_empty());
        assert_eq!(
            model
                .preferences
                .graphics
                .stack_for_api(GraphicsApiFamily::OpenGl),
            Some("wined3d-zink-kosmickrisp")
        );
        // Merely presenting defaults preserves the unavailable saved choice.
        assert_eq!(
            model
                .preferences
                .graphics
                .stack_for_api(GraphicsApiFamily::OpenGl),
            Some("wined3d-zink-kosmickrisp")
        );
    }

    #[test]
    fn legacy_desktop_requires_an_explicit_saved_choice() {
        let (mut model, root) = model();
        assert_eq!(model.selected_desktop_index(), 0);
        model.select_desktop_profile(1).unwrap();
        model.save().unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.selected_desktop_index(), 1);
        model.select_desktop_profile(2).unwrap();
        assert_eq!(model.selected_desktop_index(), 2);
        assert!(model.select_desktop_profile(4).is_err());
        assert_eq!(model.selected_desktop_index(), 2);
    }

    #[test]
    fn experimental_zink_desktop_round_trips_without_changing_api_choices() {
        let (mut model, root) = model();
        model.preferences.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "dxvk-kosmickrisp".to_owned(),
        );
        let api_choices = model.preferences.graphics.api_stacks.clone();
        model.select_desktop_profile(3).unwrap();
        model.save().unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.selected_desktop_index(), 3);
        assert_eq!(reopened.preferences.graphics.api_stacks, api_choices);
    }

    #[test]
    fn zink_desktop_keeps_moltenvk_choices_without_rewriting_them() {
        let (mut model, root) = model();
        model.select_desktop_profile(3).unwrap();
        model.save().unwrap();
        let reopened = SettingsModel::open(root, &default_catalogue_path().unwrap()).unwrap();
        assert_eq!(reopened.selected_desktop_index(), 3);
        assert_eq!(
            reopened.preferences.graphics.api_stacks,
            model.preferences.graphics.api_stacks
        );
    }

    #[test]
    fn changes_are_typed_and_saved_through_the_shared_store() {
        let (mut model, root) = model();
        let initial = model.display_summary();
        model.cycle_resolution();
        model.toggle_retina_scale();
        model.toggle_fullscreen();
        model.toggle_resize_policy();
        model.cycle_refresh_target();
        model.cycle_graphics_stack().unwrap();
        model.cycle_drawable_depth().unwrap();
        model.toggle_graphics_diagnostics();
        model.select_cpu_cores(1).unwrap();
        model.toggle_networking();
        model.toggle_audio();
        model.save().unwrap();
        assert_ne!(model.display_summary(), initial);
        assert!(model.graphics_summary().unwrap().contains('/'));
        let saved = std::fs::read_to_string(root.join("preferences.toml")).unwrap();
        let restored = AppPreferences::from_toml(&saved).unwrap();
        assert!(restored.display.fullscreen);
        assert_eq!(restored.display.refresh_hz, 120);
        assert_ne!(restored.vm.cpus, 4);
        assert!(!restored.vm.audio);
        assert!(restored.vm.input);
    }

    #[test]
    fn picker_selects_only_catalogue_stacks() {
        let (mut model, _root) = model();
        assert_eq!(model.graphics_stack_labels().len(), 29);
        let index = model
            .catalogue
            .stacks
            .iter()
            .position(|s| s.id == "dxmt")
            .unwrap();
        model.select_graphics_stack(index).unwrap();
        assert_eq!(model.selected_graphics_stack().unwrap().id, "dxmt");
        let index = model
            .catalogue
            .stacks
            .iter()
            .position(|s| s.id == "wined3d-gl")
            .unwrap();
        model.select_graphics_stack(index).unwrap();
        assert_eq!(model.selected_graphics_stack().unwrap().id, "wined3d-gl");
        assert!(model.selected_drawable_depth_index().is_ok());
        for id in ["dxvk-gfxstream-moltenvk", "dxvk-gfxstream-kosmickrisp"] {
            let index = model
                .catalogue
                .stacks
                .iter()
                .position(|s| s.id == id)
                .unwrap();
            assert!(model.select_graphics_stack(index).is_err());
        }
        assert_eq!(model.selected_graphics_stack().unwrap().id, "wined3d-gl");
    }

    #[test]
    fn software_routes_stay_in_the_developer_catalogue_but_cannot_be_saved_or_booted() {
        use limen_core::{DesktopProfile, GraphicsApiFamily};
        let (mut model, _) = model();
        let capabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        model.set_capabilities(Some(&capabilities));
        let software: Vec<_> = model
            .catalogue
            .stacks
            .iter()
            .enumerate()
            .filter(|(_, stack)| stack.host_target == "cpu-diagnostic")
            .map(|(index, stack)| (index, stack.clone()))
            .collect();
        assert_eq!(software.len(), 6);
        for desktop in [
            DesktopProfile::VirglAngle,
            DesktopProfile::ZinkVenusKosmickrisp,
        ] {
            model.preferences.graphics.desktop = desktop;
            for (index, stack) in &software {
                for &api in &stack.requirements.api_families {
                    assert!(
                        !model
                            .api_stack_choices(api)
                            .iter()
                            .any(|s| s.id == stack.id)
                    );
                    assert!(model.api_stack_rejection(api, stack).is_some());
                    model
                        .preferences
                        .graphics
                        .api_stacks
                        .insert(api, stack.id.clone());
                    assert!(model.save().is_err());
                    assert!(
                        crate::vm_service::validate_desktop_stack(
                            &model.preferences,
                            stack,
                            &model.catalogue
                        )
                        .is_err()
                    );
                    model.preferences.graphics.api_stacks.remove(&api);
                }
                assert!(model.select_graphics_stack(*index).is_err());
            }
            assert!(!model.api_stack_choices(GraphicsApiFamily::D3d11).is_empty());
        }
    }

    #[test]
    fn experimental_routes_never_become_automatic_defaults() {
        use limen_core::GraphicsApiFamily;
        let (mut model, _) = model();
        let capabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        model.select_desktop_profile(3).unwrap();
        model.set_capabilities(Some(&capabilities));
        model.repair_unsupported_api_choices().unwrap();
        let api = GraphicsApiFamily::D3d11;
        // Make the only available D3D11 choices the two working, warned routes.
        // A missing/invalid default must not automatically pick either one.
        for stack in &mut model.catalogue.stacks {
            if crate::vm_service::api_route_warning(api, &stack.id).is_none() {
                stack.requirements.api_families.retain(|key| *key != api);
            }
        }
        assert_eq!(model.api_stack_choices(api).len(), 2);
        let before = model
            .preferences
            .graphics
            .stack_for_api(api)
            .unwrap()
            .to_owned();
        model.repair_unsupported_api_choices().unwrap();
        assert_eq!(
            model.preferences.graphics.stack_for_api(api),
            Some(before.as_str())
        );
        model.preferences.graphics.api_stacks.remove(&api);
        model
            .catalogue
            .default_api_stacks
            .insert(api, "dxmt".into());
        assert!(
            crate::vm_service::api_profiles(&model.catalogue, &model.preferences, "kosmickrisp")
                .iter()
                .any(|(key, route)| *key == "d3d11" && route.is_none())
        );
    }

    #[test]
    fn working_routes_are_labeled_saved_and_launched_without_becoming_defaults() {
        use limen_core::{DesktopProfile, GraphicsApiFamily};
        let (mut model, root) = model();
        let capabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        model.set_capabilities(Some(&capabilities));
        for desktop in [
            DesktopProfile::VirglAngle,
            DesktopProfile::ZinkVenusKosmickrisp,
        ] {
            model.preferences.graphics.desktop = desktop;
            for id in ["dxmt", "wined3d-zink-kosmickrisp"] {
                assert!(
                    model
                        .catalogue
                        .stacks
                        .iter()
                        .find(|stack| stack.id == id)
                        .unwrap()
                        .launchable
                );
                let api = GraphicsApiFamily::D3d11;
                let index = model.api_stack_choices(api).iter().position(|s| s.id == id);
                if desktop == DesktopProfile::VirglAngle && id == "dxmt" {
                    assert!(index.is_none(), "DXMT still requires the Zink desktop");
                    continue;
                }
                let index = index.unwrap();
                assert!(model.api_stack_labels(api)[index].ends_with("(Not recommended)"));
                assert!(crate::vm_service::api_route_warning(api, id).is_some());
                assert!(!FRESH_API_STACKS.contains(&(api, id)));
                assert_ne!(
                    model
                        .catalogue
                        .default_api_stacks
                        .get(&api)
                        .map(String::as_str),
                    Some(id)
                );
                model
                    .preferences
                    .graphics
                    .api_stacks
                    .insert(GraphicsApiFamily::D3d11, id.into());
                model.save().unwrap();
                model.repair_unsupported_api_choices().unwrap();
                assert_eq!(model.preferences.graphics.stack_for_api(api), Some(id));
                let reopened =
                    SettingsModel::open(root.clone(), &default_catalogue_path().unwrap()).unwrap();
                assert_eq!(reopened.preferences.graphics.stack_for_api(api), Some(id));
                let profiles = crate::vm_service::api_profiles(
                    &model.catalogue,
                    &model.preferences,
                    "kosmickrisp",
                );
                assert!(
                    profiles
                        .iter()
                        .any(|(api, route)| *api == "d3d11" && route.is_some_and(|s| s.id == id))
                );
                model
                    .preferences
                    .graphics
                    .api_stacks
                    .remove(&GraphicsApiFamily::D3d11);
            }
            for api in [
                GraphicsApiFamily::D3d8,
                GraphicsApiFamily::D3d9,
                GraphicsApiFamily::D3d10,
                GraphicsApiFamily::OpenGl,
            ] {
                assert!(
                    model
                        .api_stack_choices(api)
                        .iter()
                        .any(|stack| stack.id == "wined3d-zink-kosmickrisp")
                );
            }
        }
    }

    #[test]
    fn only_options_a_running_vm_cannot_pick_up_ask_for_a_restart() {
        let (mut model, _root) = model();
        let previous = model.preferences().clone();
        model
            .select_graphics_option("d3d12-feature-level-12", 0)
            .unwrap();
        model.select_graphics_option("reported-gpu", 1).unwrap();
        assert!(
            model
                .restart_required_changes(&previous)
                .unwrap()
                .is_empty()
        );
        let previous = model.preferences().clone();
        model.select_graphics_option("drawable-count", 0).unwrap();
        assert_eq!(
            model.restart_required_changes(&previous).unwrap(),
            ["Frame buffering"]
        );
    }

    #[test]
    fn graphics_controls_follow_the_catalogue_and_apply_by_id() {
        let (mut model, _root) = model();
        let options = model.graphics_option_settings().unwrap();
        assert_eq!(
            options
                .iter()
                .map(|option| option.id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "d3d12-claimed-feature-level",
                "d3d12-feature-level-12",
                "d3d12-shader-model-66",
                "drawable-count",
                "frame-rate-limit",
                "graphics-debug",
                "reported-gpu",
                "download-prepared-shaders",
                "share-prepared-shaders",
            ]
        );
        assert!(options.iter().all(|option| option.supported));
        // A claimed level is a spoof, so it defaults to the honest answer.
        assert_eq!(options[0].values, ["Off", "12.0", "12.1"]);
        assert_eq!(options[0].selected_index, 0);
        assert_eq!(options[1].values, ["Off", "On"]);
        // Honest feature level 12_0 through strict sparse residency is on.
        assert_eq!(options[1].selected_index, 1);
        assert_eq!(
            options[3].values,
            ["2 frames (more responsive)", "3 frames (smoother)"]
        );
        assert_eq!(options[3].selected_index, 1);
        // Games are capped at the display's refresh rate unless asked not to.
        assert_eq!(options[4].values, ["Match display", "Unlimited"]);
        assert_eq!(options[4].selected_index, 0);
        // A named choice renders a readable label, defaulting to the
        // real adapter rather than any substituted identity.
        assert_eq!(
            options[6].values,
            [
                "This Mac",
                "AMD Radeon RX 6800",
                "NVIDIA GeForce RTX 3070",
                "Intel Arc A770"
            ]
        );
        assert_eq!(options[6].selected_index, 0);
        model.select_graphics_option("drawable-count", 0).unwrap();
        model.select_graphics_option("graphics-debug", 1).unwrap();
        model.select_graphics_option("reported-gpu", 1).unwrap();
        model.select_graphics_option("frame-rate-limit", 1).unwrap();
        model
            .select_graphics_option("d3d12-claimed-feature-level", 2)
            .unwrap();
        let selected = model.graphics_option_settings().unwrap();
        assert_eq!(selected[0].selected_index, 2);
        assert_eq!(selected[3].selected_index, 0);
        assert_eq!(selected[4].selected_index, 1);
        assert_eq!(selected[5].selected_index, 1);
        assert_eq!(selected[6].selected_index, 1);
        assert!(model.select_graphics_option("missing", 0).is_err());
        assert!(model.select_graphics_option("reported-gpu", 9).is_err());
        assert!(
            model
                .select_graphics_option("d3d12-claimed-feature-level", 3)
                .is_err()
        );
    }

    #[test]
    fn explicit_preference_pickers_save_exact_visible_values() {
        let (mut model, root) = model();
        model.select_cpu_cores(7).unwrap();
        model.select_memory(15).unwrap();
        model.select_networking(0).unwrap();
        model.select_audio(0).unwrap();
        model.select_input(1).unwrap();
        model.select_clipboard(3).unwrap();
        model.select_fex_cache_policy(1).unwrap();
        model.select_resolution(2).unwrap();
        model.select_retina_scale(0).unwrap();
        model.select_fullscreen(1).unwrap();
        model.select_resize_policy(1).unwrap();
        model.select_refresh_target(2).unwrap();
        model.select_graphics_stack(1).unwrap();
        model.select_drawable_depth(0).unwrap();
        model.select_graphics_diagnostics(1).unwrap();
        model.save().unwrap();

        assert_eq!(model.selected_cpu_index(), 7);
        assert_eq!(model.selected_memory_index(), 15);
        assert_eq!(model.selected_resolution_index(), 2);
        assert_eq!(model.selected_retina_scale_index(), 0);
        assert_eq!(model.selected_fullscreen_index(), 1);
        assert_eq!(model.selected_resize_policy_index(), 1);
        assert_eq!(model.selected_refresh_target_index(), 2);
        assert_eq!(model.selected_drawable_depth_index().unwrap(), 0);
        assert_eq!(model.selected_fex_cache_policy_index(), 1);
        assert_eq!(model.selected_clipboard_index(), 3);
        let saved = std::fs::read_to_string(root.join("preferences.toml")).unwrap();
        let restored = AppPreferences::from_toml(&saved).unwrap();
        assert_eq!((restored.vm.cpus, restored.vm.memory_mib), (8, 16_384));
        assert_eq!(
            (restored.display.width, restored.display.height),
            (2560, 1440)
        );
        assert!(restored.display.fullscreen);
        assert_eq!(restored.display.refresh_hz, 120);
        assert_eq!(
            restored.vm.fex_cache_policy,
            FexCachePolicy::EphemeralBounded
        );
        assert_eq!(restored.vm.clipboard, ClipboardSharing::Bidirectional);
        assert!(model.select_clipboard(4).is_err());
    }
}
