//! Read-only data model for Limen's eventual Home/Library view.
//!
//! The model never inspects a guest disk itself. A guest-control report is its
//! only library input, and every displayed graphics choice is resolved by the
//! shared core preference resolver used for a VM launch.

use crate::settings_model::GraphicsOptionSetting;
use anyhow::{Context, Result, bail};
use limen_core::{
    AppPreferences, GraphicsCatalogue, GraphicsOption, GraphicsOptionValue, GraphicsStack,
    GraphicsStackStatus, PreferencesStore, ResolvedGraphicsPreferences, RuntimeCapabilities,
    SteamClientEvidence, SteamLibraryReport, TitleGraphicsOverrides, TitlePreferences,
    resolve_graphics_preferences, resolve_session_host_vulkan_lane,
};
use std::path::{Path, PathBuf};

const TITLE_COMPATIBILITY_OPTIONS: [&str; 3] = [
    "reported-gpu",
    "d3d12-shader-model-66",
    "d3d12-claimed-feature-level",
];

/// API, current menu (identity/label), selected menu index.
pub type TitleApiSetting = (limen_core::GraphicsApiFamily, Vec<(String, String)>, usize);

fn compatibility_values(option: &GraphicsOption) -> Vec<GraphicsOptionValue> {
    match option {
        GraphicsOption::Boolean { .. } => {
            vec![
                GraphicsOptionValue::Boolean(false),
                GraphicsOptionValue::Boolean(true),
            ]
        }
        GraphicsOption::Choice { values, .. } => values
            .iter()
            .cloned()
            .map(GraphicsOptionValue::Choice)
            .collect(),
        GraphicsOption::Integer { values, .. } => values
            .iter()
            .copied()
            .map(GraphicsOptionValue::Integer)
            .collect(),
    }
}

/// Library information in one UI-safe snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibrarySnapshot {
    /// The guest has not supplied library data for this VM session.
    NotReported,
    /// The guest's last bounded, read-only Steam report.
    Reported(LibraryReport),
}

/// Guest-observed library state enriched only with resolved local preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryReport {
    pub client: SteamClientEvidence,
    pub installed_bytes: u64,
    /// Every manifest-defined stack together with its guest-observed
    /// eligibility. A missing capability report never becomes an implicit yes.
    pub graphics_stacks: Vec<LibraryGraphicsStack>,
    pub titles: Vec<LibraryTitle>,
}

/// One named graphics choice a Library view may present for a title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryGraphicsStack {
    pub id: String,
    pub label: String,
    pub status: GraphicsStackStatus,
    pub selectable: bool,
    pub reasons: Vec<String>,
}

/// One guest-installed title and its saved policy; no process route is inferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryTitle {
    pub title_id: String,
    pub display_name: String,
    pub installed_bytes: u64,
    pub installation_state: limen_core::AppInstallationState,
    /// Source labels belong in details, not in the app picker.
    pub sources: Vec<String>,
    /// A failed record has no graphics route; other titles remain resolvable.
    pub graphics: std::result::Result<ResolvedGraphicsPreferences, String>,
    pub uses_title_override: bool,
    /// Only an explicit title stack, never the representative D3D11 default.
    pub requested_stack: Option<String>,
    pub api_routes: Vec<LibraryApiRoute>,
}

/// A preview of the saved policy, not evidence of a running process's route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryApiRoute {
    pub api: String,
    pub stack: Option<String>,
    pub title_override: bool,
}

/// Native popup rows retain an unavailable saved choice and explicit inheritance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryStackChoice {
    pub id: Option<String>,
    pub label: String,
    pub enabled: bool,
    pub selected: bool,
}

impl LibraryReport {
    #[must_use]
    pub fn stack_choices(&self, title: &LibraryTitle) -> Vec<LibraryStackChoice> {
        let saved = title.requested_stack.as_deref();
        let mut rows = Vec::new();
        if saved.is_none() {
            rows.push(LibraryStackChoice {
                id: None,
                label: "Default Graphics Settings".into(),
                enabled: false,
                selected: true,
            });
        }
        for stack in &self.graphics_stacks {
            let selected = saved == Some(stack.id.as_str());
            if !stack.selectable && !selected {
                continue;
            }
            rows.push(LibraryStackChoice {
                id: Some(stack.id.clone()),
                label: if selected && !stack.selectable {
                    format!(
                        "Saved: {} — unavailable ({})",
                        stack.label,
                        stack.reasons.join("; ")
                    )
                } else {
                    stack.label.clone()
                },
                enabled: stack.selectable,
                selected,
            });
        }
        rows
    }
}

/// One user Play intent, retained across ordinary asynchronous desktop setup.
#[derive(Debug)]
pub struct LibraryLaunchIntent {
    pub title_id: String,
    pub display_name: String,
    /// Enable diagnostics only at the eventual Steam handoff, after setup.
    pub diagnostics: bool,
    app_id: u32,
    waiting_since: Option<std::time::Instant>,
    request_id: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LibraryLaunchStep {
    Wait,
    SendSteam(u32),
    Finished(String),
}

impl LibraryLaunchIntent {
    /// # Errors
    /// Rejects noncanonical or out-of-range Steam identities.
    pub fn new(title_id: String, display_name: String) -> Result<Self> {
        Ok(Self {
            app_id: crate::vm_service::steam_app_id(&title_id)?,
            title_id,
            display_name,
            diagnostics: false,
            waiting_since: None,
            request_id: None,
        })
    }

    pub fn sent(&mut self, request_id: u64) {
        self.request_id = Some(request_id);
    }

    /// Poll without launching or retrying a possibly delivered request.
    ///
    /// # Errors
    /// Refuses a stopped session, removed title, old guest, or bounded wait.
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn advance(
        &mut self,
        now: std::time::Instant,
        preparing: bool,
        owns_process: bool,
        library: Option<&SteamLibraryReport>,
        desktop: Option<&limen_protocol::WindowReport>,
    ) -> Result<LibraryLaunchStep> {
        if preparing && !owns_process {
            return Ok(LibraryLaunchStep::Wait);
        }
        anyhow::ensure!(
            owns_process,
            "Limen stopped before the app could start. Choose Play to try again."
        );
        let since = self.waiting_since.get_or_insert(now);
        if let Some(request_id) = self.request_id {
            if let Some(result) = desktop.and_then(|report| report.steam_launch_result.as_ref())
                && result.request_id == request_id
                && result.app_id == self.app_id
            {
                anyhow::ensure!(!result.error, "{}", result.message);
                return Ok(LibraryLaunchStep::Finished(result.message.clone()));
            }
        } else {
            if let Some(library) = library {
                let title = library
                    .titles
                    .iter()
                    .find(|title| title.title_id == self.title_id)
                    .context("This app is no longer installed.")?;
                ensure_app_ready(title)?;
            }
            if let Some(desktop) = desktop {
                anyhow::ensure!(
                    desktop.steam_launch_supported,
                    "Limen needs an update to start apps from the Library. Start this app from Steam on the desktop instead."
                );
                if library.is_some() {
                    return Ok(LibraryLaunchStep::SendSteam(self.app_id));
                }
            }
        }
        anyhow::ensure!(
            now.saturating_duration_since(*since) < std::time::Duration::from_secs(60),
            "Steam didn’t confirm that the app started. Check Steam on the desktop before trying again — it may already be starting."
        );
        Ok(LibraryLaunchStep::Wait)
    }
}

/// The complete, checked configuration for a new VM session dedicated to one
/// installed Steam title.  A renderer belongs to a VM session, so this is not
/// a request to mutate a running Steam process or game's prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleLaunchConfiguration {
    pub title_id: String,
    pub display_name: String,
    pub preferences: AppPreferences,
    pub stack: GraphicsStack,
}

/// One owner for translating a guest report into Library presentation data.
#[derive(Debug, Clone)]
pub struct LibraryModel {
    store: PreferencesStore,
    catalogue: GraphicsCatalogue,
    root: PathBuf,
    catalogue_path: PathBuf,
}

impl LibraryModel {
    fn note_setting_change(&self, title: &str, category: &str) {
        let game = title.strip_prefix("steam-").and_then(|s| s.parse().ok());
        if let Ok(store) = crate::telemetry_store::TelemetryStore::open(&self.root) {
            let _ = store.note_settings_change(game, category);
        }
    }
    /// The same local recommendation used by the launch-policy publisher.
    /// # Errors
    /// Returns preference/history read failures.
    pub fn title_recommendation(
        &self,
        title_id: &str,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<Option<(crate::title_recommendations::Recommendation, bool)>> {
        let saved = self.store.load_title(title_id)?;
        Ok(crate::title_recommendations::recommendation(
            &self.root,
            title_id,
            &self.catalogue,
            capabilities,
        )?
        .and_then(|r| {
            let custom = crate::title_recommendations::customized(saved.as_ref());
            let different = custom && saved.as_ref().is_some_and(|s| s.graphics != r.settings);
            (!custom || different).then_some((r, different))
        }))
    }
    #[must_use]
    pub fn stack_id_for_profile(
        &self,
        api: limen_core::GraphicsApiFamily,
        profile: &str,
    ) -> Option<String> {
        let matching = |s: &&GraphicsStack| s.id == profile || s.graphics_profile == profile;
        self.catalogue
            .stacks
            .iter()
            .filter(matching)
            .find(|s| s.requirements.api_families.contains(&api))
            .or_else(|| self.catalogue.stacks.iter().find(matching))
            .map(|s| s.id.clone())
    }
    /// What "Default" means for each API: the app-wide choice, by short name.
    /// # Errors
    /// Returns malformed preferences or catalogue errors.
    pub fn default_api_stack_labels(
        &self,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<std::collections::BTreeMap<limen_core::GraphicsApiFamily, String>> {
        let mut settings =
            crate::settings_model::SettingsModel::open(self.root.clone(), &self.catalogue_path)?;
        settings.set_capabilities(capabilities);
        Ok(crate::settings_model::API_FAMILIES
            .iter()
            .filter_map(|&api| {
                let id = settings.preferences().graphics.stack_for_api(api)?;
                let stack = self.catalogue.stacks.iter().find(|s| s.id == id)?;
                Some((
                    api,
                    crate::settings_model::friendly_stack_label(&stack.label),
                ))
            })
            .collect())
    }

    /// Per-API controls inherit independently; changing one never pins the others.
    /// # Errors
    /// Returns malformed preferences or catalogue errors.
    pub fn title_api_settings(
        &self,
        title_id: &str,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<Vec<TitleApiSetting>> {
        let title = self.store.load_title(title_id)?;
        let mut settings =
            crate::settings_model::SettingsModel::open(self.root.clone(), &self.catalogue_path)?
                .with_title(title.as_ref());
        settings.set_capabilities(capabilities);
        Ok(crate::settings_model::API_FAMILIES
            .iter()
            .map(|&api| {
                let mut choices = vec![(String::new(), "Use Limen Settings".into())];
                choices.extend(
                    settings
                        .api_stack_choices(api)
                        .into_iter()
                        .map(|s| (s.id.clone(), crate::settings_model::api_stack_label(api, s))),
                );
                let selected = title.as_ref().and_then(|t| {
                    t.graphics.api_stacks.get(&api).or_else(|| {
                        t.graphics.stack.as_ref().filter(|id| {
                            self.catalogue.stacks.iter().any(|s| {
                                &s.id == *id
                                    && s.requirements.api_families.contains(&api)
                                    && !s.api_blockers.contains_key(&api)
                            })
                        })
                    })
                });
                if let Some(saved) = selected
                    && !choices.iter().any(|(id, _)| id == saved)
                {
                    choices.push((saved.clone(), "Saved Choice Unavailable".into()));
                }
                let index = choices
                    .iter()
                    .position(|(id, _)| Some(id) == selected)
                    .unwrap_or(0);
                (api, choices, index)
            })
            .collect())
    }

    /// # Errors
    /// Rejects a route absent from the same menu shown to the player.
    pub fn set_title_api(
        &self,
        title_id: &str,
        api: limen_core::GraphicsApiFamily,
        id: &str,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<()> {
        let rows = self.title_api_settings(title_id, capabilities)?;
        anyhow::ensure!(
            rows.iter().any(|(key, choices, _)| *key == api
                && choices
                    .iter()
                    .any(|(value, label)| value == id && label != "Saved Choice Unavailable")),
            "Choose an available graphics setting."
        );
        let mut title = self
            .store
            .load_title(title_id)?
            .unwrap_or(TitlePreferences {
                schema_version: 1,
                title_id: title_id.into(),
                graphics: TitleGraphicsOverrides::default(),
            });
        // Migrate the old whole-title stack into independent API choices.
        if let Some(legacy) = title.graphics.stack.take() {
            for (key, choices, _) in &rows {
                if choices.iter().any(|(value, _)| value == &legacy) {
                    title
                        .graphics
                        .api_stacks
                        .entry(*key)
                        .or_insert_with(|| legacy.clone());
                }
            }
        }
        if id.is_empty() {
            title.graphics.api_stacks.remove(&api);
        } else {
            title.graphics.api_stacks.insert(api, id.into());
        }
        title.graphics.acknowledged_routes.remove(&api);
        self.store.save_title(&title)?;
        self.note_setting_change(title_id, "graphics");
        Ok(())
    }

    /// # Errors
    /// Returns a preference error. Changing a route or Reset clears this answer.
    pub fn acknowledge_route(
        &self,
        title_id: &str,
        api: limen_core::GraphicsApiFamily,
        route: &str,
    ) -> Result<()> {
        let mut title = self
            .store
            .load_title(title_id)?
            .unwrap_or(TitlePreferences {
                schema_version: 1,
                title_id: title_id.into(),
                graphics: TitleGraphicsOverrides::default(),
            });
        title.graphics.api_stacks.insert(api, route.into());
        title.graphics.acknowledged_routes.insert(api, route.into());
        self.store.save_title(&title)?;
        Ok(())
    }
    /// Open the model against the same persistent settings root as Settings.
    ///
    /// # Errors
    ///
    /// Returns an error when the root or graphics catalogue is invalid.
    pub fn open(application_support: PathBuf, catalogue_path: &Path) -> Result<Self> {
        let store = PreferencesStore::new(application_support.clone())?;
        let catalogue = GraphicsCatalogue::from_toml(&std::fs::read_to_string(catalogue_path)?)?;
        Ok(Self {
            store,
            catalogue,
            root: application_support,
            catalogue_path: catalogue_path.to_owned(),
        })
    }

    /// Merge one guest report with the persisted global and title preferences.
    ///
    /// A failed title record stays visible with its own error and no route.
    /// Other titles remain usable; no default conceals a bad saved choice.
    ///
    /// # Errors
    ///
    /// Returns an error for unreadable or unresolved global preferences.
    pub fn snapshot(&self, guest: Option<&SteamLibraryReport>) -> Result<LibrarySnapshot> {
        self.snapshot_with_capabilities(guest, None)
    }

    /// Merge one guest report and its bounded capability projection with local
    /// preferences. The Library keeps an unavailable requested stack visible
    /// with its reason; it never substitutes a different one.
    ///
    /// # Errors
    ///
    /// Returns an error for unreadable or unresolved global preferences.
    /// Title-local failures are retained in their individual Library entries.
    pub fn snapshot_with_capabilities(
        &self,
        guest: Option<&SteamLibraryReport>,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<LibrarySnapshot> {
        let Some(guest) = guest else {
            return Ok(LibrarySnapshot::NotReported);
        };
        let app = self.store.load_app()?;
        // A title override must not hide an invalid global configuration.
        let global = resolve_graphics_preferences(&self.catalogue, &app, None)?;
        let stack = self
            .catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == global.stack)
            .context("unknown global graphics stack")?;
        let lane = resolve_session_host_vulkan_lane(&self.catalogue, &app, stack)?;
        let titles = guest
            .titles
            .iter()
            .map(|title| self.resolve_title(&app, &title.title_id, title, &lane))
            .collect();
        Ok(LibrarySnapshot::Reported(LibraryReport {
            client: guest.client.clone(),
            installed_bytes: guest.installed_bytes,
            graphics_stacks: self.graphics_stacks(capabilities),
            titles,
        }))
    }

    /// Merge guest-discovered programs with Steam and old desktop observations.
    /// The current guest's readiness and name replace stale observations of
    /// the same executable. Paths and launch arguments never reach this model.
    ///
    /// # Errors
    /// Rejects malformed or duplicate app identities and invalid preferences.
    pub fn snapshot_with_apps(
        &self,
        guest: Option<&SteamLibraryReport>,
        apps: Option<&[limen_protocol::LibraryApp]>,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<LibrarySnapshot> {
        let Some(apps) = apps else {
            return self.snapshot_with_capabilities(guest, capabilities);
        };
        anyhow::ensure!(apps.len() <= 1024, "Too many apps in the Library report");
        let mut seen = std::collections::BTreeSet::new();
        let mut inventory = guest
            .cloned()
            .unwrap_or_else(SteamLibraryReport::unavailable);
        for app in apps {
            anyhow::ensure!(
                limen_protocol::valid_library_app(app) && seen.insert(&app.title_id),
                "Invalid or duplicate app in the Library report"
            );
            if limen_protocol::valid_discovery_app_id(&app.title_id) {
                continue;
            }
            inventory
                .titles
                .retain(|title| title.title_id != app.title_id);
            inventory.titles.push(limen_core::SteamInstalledTitle {
                title_id: app.title_id.clone(),
                display_name: app.display_name.clone(),
                installed_bytes: 0,
                installation_state: app.installation_state,
            });
        }
        let mut snapshot = self.snapshot_with_capabilities(Some(&inventory), capabilities)?;
        if let LibrarySnapshot::Reported(report) = &mut snapshot {
            // Source-record identities describe unresolved installs, never an
            // executable. Don't load/create title preferences for these IDs.
            report.titles.extend(
                apps.iter()
                    .filter(|app| limen_protocol::valid_discovery_app_id(&app.title_id))
                    .map(|app| LibraryTitle {
                        title_id: app.title_id.clone(),
                        display_name: app.display_name.clone(),
                        installed_bytes: 0,
                        installation_state: app.installation_state,
                        sources: Vec::new(),
                        graphics: Err("Choose this app’s executable to finish setup.".into()),
                        uses_title_override: false,
                        requested_stack: None,
                        api_routes: Vec::new(),
                    }),
            );
            for title in &mut report.titles {
                if let Some(app) = apps.iter().find(|app| app.title_id == title.title_id) {
                    title.sources = app
                        .sources
                        .iter()
                        .map(|source| source.label().into())
                        .collect();
                    title.sources.sort();
                    title.sources.dedup();
                }
            }
            report.titles.sort_by_cached_key(|title| {
                (title.display_name.to_lowercase(), title.title_id.clone())
            });
        }
        Ok(snapshot)
    }

    /// Persist one explicit title stack only after the guest has proved that
    /// exact translator/backend relation selectable. This writes title-only
    /// settings and never mutates the game's prefix, saves, cache, or disk.
    ///
    /// # Errors
    ///
    /// Returns an error for a missing capability report, unknown or rejected
    /// stack, an unsafe title ID, or a title override that cannot resolve.
    pub fn set_title_graphics_stack(
        &self,
        title_id: &str,
        stack_id: &str,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<()> {
        let Some(capabilities) = capabilities else {
            bail!(
                "Limen hasn’t finished checking this Mac’s graphics support. Start Limen, then try again in a moment."
            );
        };
        let stack = self
            .catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == stack_id)
            .with_context(|| format!("unknown graphics stack {stack_id:?}"))?;
        let reasons = self
            .catalogue
            .stack_capability_rejections(stack, capabilities);
        if !reasons.is_empty() {
            bail!(
                "{} isn’t available on this Mac: {}",
                stack.label,
                reasons.join("; ")
            );
        }

        let app = self.store.load_app()?;
        let mut title = self
            .store
            .load_title(title_id)?
            .unwrap_or(TitlePreferences {
                schema_version: 1,
                title_id: title_id.to_owned(),
                graphics: TitleGraphicsOverrides::default(),
            });
        title.graphics.stack = Some(stack_id.to_owned());
        resolve_graphics_preferences(&self.catalogue, &app, Some(&title))?;
        self.store.save_title(&title)?;
        Ok(())
    }

    fn compatibility_option(&self, option_id: &str) -> Result<&GraphicsOption> {
        anyhow::ensure!(
            TITLE_COMPATIBILITY_OPTIONS.contains(&option_id),
            "option {option_id:?} is not a per-title compatibility choice"
        );
        self.catalogue.options.get(option_id).with_context(|| {
            format!("compatibility option {option_id:?} is absent from the catalogue")
        })
    }

    /// Catalogue-backed controls for the selected title. Index zero means
    /// inherit; explicit actual/false remains a separate saved choice.
    ///
    /// # Errors
    /// Returns an error for invalid saved preferences or catalogue values.
    pub fn title_compatibility_settings(
        &self,
        title_id: Option<&str>,
    ) -> Result<Vec<GraphicsOptionSetting>> {
        self.title_compatibility_settings_with_capabilities(title_id, None)
    }

    /// # Errors
    /// Returns preference/history failures while resolving the launch choices.
    pub fn title_compatibility_settings_with_capabilities(
        &self,
        title_id: Option<&str>,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Result<Vec<GraphicsOptionSetting>> {
        let title = title_id
            .map(|id| {
                crate::title_recommendations::effective_title(
                    &self.root,
                    id,
                    &self.catalogue,
                    capabilities,
                )
            })
            .transpose()?
            .flatten();
        self.compatibility_settings_for(title_id, title.as_ref())
    }

    /// The same controls as [`Self::title_compatibility_settings`] with this
    /// title's saved overrides removed: what Reset would show.
    ///
    /// # Errors
    /// Returns an error for invalid app preferences or catalogue values.
    pub fn title_default_settings(&self, title_id: &str) -> Result<Vec<GraphicsOptionSetting>> {
        let title = crate::title_recommendations::recommendation(
            &self.root,
            title_id,
            &self.catalogue,
            None,
        )?
        .map(|r| TitlePreferences {
            schema_version: 1,
            title_id: title_id.into(),
            graphics: r.settings,
        });
        self.compatibility_settings_for(Some(title_id), title.as_ref())
    }

    fn compatibility_settings_for(
        &self,
        title_id: Option<&str>,
        title: Option<&limen_core::TitlePreferences>,
    ) -> Result<Vec<GraphicsOptionSetting>> {
        let title = title.cloned();
        let app = self.store.load_app()?;
        if let (Some(id), Some(title)) = (title_id, &title) {
            anyhow::ensure!(
                title.title_id == id,
                "title preference identity doesn’t match its directory"
            );
        }
        let resolved = resolve_graphics_preferences(&self.catalogue, &app, title.as_ref())?;
        let mut settings = TITLE_COMPATIBILITY_OPTIONS
            .iter()
            .map(|id| {
                let option = self.compatibility_option(id)?;
                let (label, description) = match option {
                    GraphicsOption::Boolean {
                        label, description, ..
                    }
                    | GraphicsOption::Choice {
                        label, description, ..
                    }
                    | GraphicsOption::Integer {
                        label, description, ..
                    } => (label, description),
                };
                let choices = compatibility_values(option);
                let selected_index = title
                    .as_ref()
                    .and_then(|title| title.graphics.option_values.get(*id))
                    .and_then(|value| choices.iter().position(|choice| choice == value))
                    .map_or(0, |index| index + 1);
                let mut values = vec!["Use Limen Settings".to_owned()];
                values.extend(crate::settings_model::option_values(id, option));
                Ok(GraphicsOptionSetting {
                    id: (*id).to_owned(),
                    label: label.clone(),
                    description: description.clone(),
                    values,
                    selected_index,
                    supported: resolved.option_values.contains_key(*id),
                    restart_required: false,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        settings.extend(crate::cold_compilation::settings(
            title_id,
            title.as_ref().map_or_else(
                || {
                    crate::cold_compilation::effective_policy(
                        &self.catalogue,
                        title_id,
                        &TitleGraphicsOverrides::default(),
                    )
                },
                |t| {
                    crate::cold_compilation::effective_policy(
                        &self.catalogue,
                        title_id,
                        &t.graphics,
                    )
                },
            ),
            title
                .as_ref()
                .map(|t| t.graphics.shader_preparation())
                .unwrap_or_default(),
            title
                .as_ref()
                .and_then(|t| t.graphics.faster_shader_preparation)
                .unwrap_or(
                    self.catalogue
                        .compilation_defaults
                        .faster_shader_preparation,
                ),
        ));
        let app = title_id
            .and_then(|t| t.strip_prefix("steam-"))
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|id| *id > 0 && *id != 480);
        let sharing = crate::prepared_shaders::preferences(&self.root)?.sharing;
        settings.push(GraphicsOptionSetting {
            id: "share-shaders".into(),
            label: "Share Shaders".into(),
            description: "Sends the shaders this game prepares on your Mac, so other players can get them. Nothing personal is included.".into(),
            values: vec!["Use Limen Settings".into(), "Off".into(), "On".into()],
            selected_index: match app.and_then(|a| sharing.get(&a)) {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            },
            supported: app.is_some(),
            restart_required: false,
        });
        settings.sort_by_key(|option| match option.id.as_str() {
            "faster-shader-preparation" => 0,
            "cold-scene-effects" => 1,
            _ => 2,
        });
        Ok(settings)
    }

    /// Save one title-local compatibility choice. Inherit removes only that
    /// option; the title's stack and other options remain intact.
    ///
    /// # Errors
    /// Rejects unsupported options, stale picker indices, invalid title
    /// identities or values, and preference-store failures before saving.
    pub fn set_title_compatibility_option(
        &self,
        title_id: &str,
        option_id: &str,
        index: usize,
    ) -> Result<()> {
        if option_id == "share-shaders" {
            anyhow::ensure!(index <= 2, "invalid shader sharing choice");
            let app = title_id
                .strip_prefix("steam-")
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|id| *id > 0 && *id != 480)
                .context("shader sharing needs a Steam game")?;
            let mut pref = crate::prepared_shaders::preferences(&self.root)?;
            if index == 0 {
                pref.sharing.remove(&app);
            } else {
                pref.sharing.insert(app, index == 2);
            }
            return crate::prepared_shaders::save(&self.root, &pref);
        }
        if crate::cold_compilation::OPTION_IDS.contains(&option_id) {
            crate::cold_compilation::save(&self.store, title_id, option_id, index)?;
            self.note_setting_change(title_id, "compilation");
            return Ok(());
        }
        let values = compatibility_values(self.compatibility_option(option_id)?);
        let value = if index == 0 {
            None
        } else {
            Some(
                values
                    .get(index - 1)
                    .context("selected compatibility value is unavailable")?
                    .clone(),
            )
        };
        let app = self.store.load_app()?;
        let mut title = self
            .store
            .load_title(title_id)?
            .unwrap_or(TitlePreferences {
                schema_version: 1,
                title_id: title_id.to_owned(),
                graphics: TitleGraphicsOverrides::default(),
            });
        anyhow::ensure!(
            title.title_id == title_id,
            "title preference identity doesn’t match its directory"
        );
        if let Some(value) = value {
            title
                .graphics
                .option_values
                .insert(option_id.to_owned(), value);
        } else {
            title.graphics.option_values.remove(option_id);
        }
        resolve_graphics_preferences(&self.catalogue, &app, Some(&title))?;
        if title.graphics.stack.is_none()
            && title.graphics.api_stacks.is_empty()
            && title.graphics.option_values.is_empty()
            && title.graphics.cold_draws.is_none()
            && title.graphics.faster_shader_preparation.is_none()
            && title.graphics.shader_preparation() == limen_core::BackgroundShaderMode::Off
        {
            self.store.remove_title(title_id)?;
        } else {
            self.store.save_title(&title)?;
        }
        self.note_setting_change(title_id, "graphics");
        Ok(())
    }

    /// Remove only a title's explicit graphics settings, returning it to the
    /// app default without touching any game-owned state.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe title ID or persistence failure.
    pub fn revert_title_graphics_stack(&self, title_id: &str) -> Result<()> {
        self.store.remove_title(title_id)?;
        Ok(())
    }

    /// Resolve one guest-installed title into the exact preferences for its
    /// next VM session.  The guest report is the authority for installation
    /// and capability eligibility; a saved host preference alone is never
    /// enough to start an unqualified stack.
    ///
    /// # Errors
    ///
    /// Returns an error when the title is not in the latest guest report, the
    /// guest has not supplied capability data, or the resolved stack is not
    /// selectable for that guest.
    pub fn launch_configuration(
        &self,
        guest: Option<&SteamLibraryReport>,
        capabilities: Option<&RuntimeCapabilities>,
        title_id: &str,
    ) -> Result<TitleLaunchConfiguration> {
        let guest = guest.context("Start Limen first so it can find your apps.")?;
        let installed = guest
            .titles
            .iter()
            .find(|title| title.title_id == title_id)
            .context("This app is no longer installed.")?;
        ensure_app_ready(installed)?;
        let capabilities =
            capabilities.context("Limen hasn’t finished checking this Mac’s graphics support. Start Limen, then try again in a moment.")?;
        let app = self.store.load_app()?;
        let title = crate::title_recommendations::effective_title(
            &self.root,
            title_id,
            &self.catalogue,
            Some(capabilities),
        )?;
        let resolved = resolve_graphics_preferences(&self.catalogue, &app, title.as_ref())?;
        let eligible = self
            .catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == resolved.stack)
            .with_context(|| format!("resolved graphics stack {:?} is unknown", resolved.stack))?;
        let reasons = self
            .catalogue
            .stack_capability_rejections(eligible, capabilities);
        if !reasons.is_empty() {
            bail!(
                "{} isn’t available on this Mac: {}. Choose another graphics option for this app.",
                eligible.label,
                reasons.join("; ")
            );
        }
        let stack = self
            .catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == resolved.stack)
            .cloned()
            .context("resolved graphics stack disappeared from the catalogue")?;

        // `vm_service` consumes one AppPreferences instance for a VM start.
        // Materialize the shared resolver's result once here rather than
        // teaching the launcher a second title-override merge rule.
        let mut preferences = app;
        preferences.graphics.launch_override = Some(resolved.stack);
        preferences.graphics.objective = resolved.objective;
        preferences.graphics.option_values = resolved.option_values;
        Ok(TitleLaunchConfiguration {
            title_id: installed.title_id.clone(),
            display_name: installed.display_name.clone(),
            preferences,
            stack,
        })
    }

    fn graphics_stacks(
        &self,
        capabilities: Option<&RuntimeCapabilities>,
    ) -> Vec<LibraryGraphicsStack> {
        self.catalogue
            .stacks
            .iter()
            .map(|stack| {
                let reasons = capabilities.map_or_else(
                    || vec!["start Limen to check".to_owned()],
                    |capabilities| {
                        self.catalogue
                            .stack_capability_rejections(stack, capabilities)
                    },
                );
                LibraryGraphicsStack {
                    id: stack.id.clone(),
                    label: stack.label.clone(),
                    status: stack.status,
                    selectable: reasons.is_empty(),
                    reasons,
                }
            })
            .collect()
    }

    fn resolve_title(
        &self,
        app: &AppPreferences,
        title_id: &str,
        title: &limen_core::SteamInstalledTitle,
        lane: &str,
    ) -> LibraryTitle {
        let resolved = (|| -> Result<_> {
            let preferences = self.store.load_title(title_id)?;
            if let Some(preferences) = &preferences
                && preferences.title_id != title_id
            {
                bail!("title preference identity does not match {title_id:?}");
            }
            let graphics =
                resolve_graphics_preferences(&self.catalogue, app, preferences.as_ref())?;
            let requested_stack = preferences
                .as_ref()
                .and_then(|preferences| preferences.graphics.stack.clone());
            let mut effective = app.clone();
            if let Some(title) = &preferences {
                effective
                    .graphics
                    .api_stacks
                    .extend(title.graphics.api_stacks.clone());
            }
            if requested_stack.is_some() {
                effective
                    .graphics
                    .launch_override
                    .clone_from(&requested_stack);
            }
            let api_routes = crate::vm_service::api_profiles(&self.catalogue, &effective, lane)
                .into_iter()
                .map(|(api, stack)| LibraryApiRoute {
                    api: if api == "opengl" {
                        "OpenGL".into()
                    } else if api == "vulkan" {
                        "Vulkan".into()
                    } else {
                        api.to_ascii_uppercase()
                    },
                    title_override: preferences.as_ref().is_some_and(|p| {
                        p.graphics
                            .api_stacks
                            .keys()
                            .any(|key| format!("{key:?}").eq_ignore_ascii_case(api))
                    }) || requested_stack.as_ref().is_some_and(|id| {
                        self.catalogue.stacks.iter().any(|candidate| {
                            &candidate.id == id
                                && candidate
                                    .requirements
                                    .api_families
                                    .iter()
                                    .any(|key| format!("{key:?}").eq_ignore_ascii_case(api))
                        })
                    }),
                    stack: stack.map(|stack| stack.id.clone()),
                })
                .collect();
            Ok((graphics, preferences.is_some(), requested_stack, api_routes))
        })();
        let (graphics, uses_title_override, requested_stack, api_routes) = match resolved {
            Ok((graphics, uses_title_override, requested_stack, api_routes)) => (
                Ok(graphics),
                uses_title_override,
                requested_stack,
                api_routes,
            ),
            Err(error) => (Err(format!("{error:#}")), true, None, Vec::new()),
        };
        LibraryTitle {
            title_id: title.title_id.clone(),
            display_name: title.display_name.clone(),
            installed_bytes: title.installed_bytes,
            installation_state: title.installation_state,
            sources: vec![if title.title_id.starts_with("steam-") {
                "Steam".into()
            } else {
                "Opened from the desktop".into()
            }],
            graphics,
            uses_title_override,
            requested_stack,
            api_routes,
        }
    }
}

fn ensure_app_ready(title: &limen_core::SteamInstalledTitle) -> Result<()> {
    anyhow::ensure!(
        title.installation_state == limen_core::AppInstallationState::Installed,
        "{}: {}. Check its launcher on the desktop.",
        title.display_name,
        title.installation_state.label()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use limen_core::{
        STEAM_LIBRARY_REPORT_SCHEMA_VERSION, SteamClientEvidence, SteamInstalledTitle,
        SteamLibraryReport, TitleGraphicsOverrides,
    };
    use std::collections::BTreeMap;
    use tempfile::tempdir;

    #[test]
    fn legacy_dxmt_title_only_selects_the_apis_it_implements() {
        let root = tempdir().unwrap();
        let model = model(root.path().to_owned());
        let mut app = AppPreferences::default();
        app.graphics.desktop = limen_core::DesktopProfile::ZinkVenusKosmickrisp;
        model.store.save_app(&app).unwrap();
        model
            .store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-480".into(),
                graphics: TitleGraphicsOverrides {
                    stack: Some("dxmt".into()),
                    ..Default::default()
                },
            })
            .unwrap();
        let rows = model.title_api_settings("steam-480", None).unwrap();
        for (api, choices, selected) in rows {
            if api == limen_core::GraphicsApiFamily::D3d11 {
                assert_eq!(choices[selected].0, "dxmt");
            } else {
                assert_eq!(selected, 0, "{api:?} should inherit");
            }
        }
    }

    #[test]
    fn experimental_title_choices_are_labeled_persisted_and_honored() {
        use limen_core::{DesktopProfile, GraphicsApiFamily};
        let root = tempdir().unwrap();
        let model = model(root.path().to_owned());
        let mut app = AppPreferences::default();
        app.graphics.desktop = DesktopProfile::ZinkVenusKosmickrisp;
        model.store.save_app(&app).unwrap();
        let capabilities =
            serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))
                .unwrap();
        let api = GraphicsApiFamily::D3d11;
        for id in ["dxmt", "wined3d-zink-kosmickrisp"] {
            model
                .set_title_api("steam-480", api, id, Some(&capabilities))
                .unwrap();
            let rows = model
                .title_api_settings("steam-480", Some(&capabilities))
                .unwrap();
            let (_, choices, selected) = rows.iter().find(|(key, _, _)| *key == api).unwrap();
            assert_eq!(choices[*selected].0, id);
            assert!(choices[*selected].1.ends_with("(Not recommended)"));
            let saved = model.store.load_title("steam-480").unwrap().unwrap();
            assert_eq!(
                limen_core::resolve_graphics_preferences_for_api(
                    &model.catalogue,
                    &app,
                    Some(&saved),
                    Some(api)
                )
                .unwrap()
                .stack,
                id
            );
            assert_eq!(model.store.load_app().unwrap(), app);
        }
    }

    #[test]
    fn per_api_title_settings_inherit_publish_and_reset_independently() {
        use limen_core::GraphicsApiFamily;
        let root = tempdir().unwrap();
        let model = model(root.path().to_owned());
        model
            .set_title_api(
                "steam-480",
                GraphicsApiFamily::D3d11,
                "dxvk-kosmickrisp",
                Some(
                    &serde_json::from_str(include_str!(
                        "../tests/fixtures/runtime5-capabilities.json"
                    ))
                    .unwrap(),
                ),
            )
            .unwrap();
        let saved = model.store.load_title("steam-480").unwrap().unwrap();
        assert_eq!(saved.graphics.api_stacks.len(), 1);
        assert_eq!(
            saved.graphics.api_stacks[&GraphicsApiFamily::D3d11],
            "dxvk-kosmickrisp"
        );
        let app = model.store.load_app().unwrap();
        assert_eq!(
            limen_core::resolve_graphics_preferences_for_api(
                &model.catalogue,
                &app,
                Some(&saved),
                Some(GraphicsApiFamily::D3d11)
            )
            .unwrap()
            .stack,
            "dxvk-kosmickrisp"
        );
        assert_eq!(
            limen_core::resolve_graphics_preferences_for_api(
                &model.catalogue,
                &app,
                Some(&saved),
                Some(GraphicsApiFamily::D3d12)
            )
            .unwrap()
            .stack,
            app.graphics
                .stack_for_api(GraphicsApiFamily::D3d12)
                .unwrap_or("vkd3d-proton-kosmickrisp")
        );
        assert!(
            model
                .set_title_api("steam-480", GraphicsApiFamily::D3d12, "dxmt", None)
                .is_err()
        );
        model.revert_title_graphics_stack("steam-480").unwrap();
        assert!(model.store.load_title("steam-480").unwrap().is_none());
    }

    fn report() -> SteamLibraryReport {
        SteamLibraryReport {
            schema_version: STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
            client: SteamClientEvidence::Installed {
                recorded_account_count: 1,
            },
            titles: vec![SteamInstalledTitle {
                title_id: "steam-480".to_owned(),
                display_name: "Spacewar".to_owned(),
                installed_bytes: 100,
                installation_state: limen_core::AppInstallationState::Installed,
            }],
            installed_bytes: 100,
        }
    }

    fn model(root: PathBuf) -> LibraryModel {
        LibraryModel::open(
            root,
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../config/graphics-catalogue.toml")
                .as_path(),
        )
        .unwrap()
    }

    #[test]
    fn unresolved_discoveries_have_no_settings_or_graphics_route() {
        let directory = tempdir().unwrap();
        let model = model(directory.path().to_owned());
        let id = format!("discovery-{}", "a".repeat(64));
        let app = limen_protocol::LibraryApp {
            title_id: id.clone(),
            display_name: "Installed app".into(),
            installation_state: limen_core::AppInstallationState::NeedsSetup,
            sources: vec![limen_protocol::AppSource::Ubisoft],
        };
        let snapshot = model.snapshot_with_apps(None, Some(&[app]), None).unwrap();
        let LibrarySnapshot::Reported(report) = &snapshot else {
            panic!("missing inventory");
        };
        let title = &report.titles[0];
        assert_eq!(title.installation_state.label(), "Needs setup");
        assert!(!title.uses_title_override);
        assert!(title.api_routes.is_empty());
        let menus = crate::library_presentation::LibraryMenus::from_snapshot(&snapshot, Some(&id));
        assert_eq!(
            menus.titles,
            vec![(id, "Installed app — Needs setup".into())]
        );
        assert!(menus.stacks.is_empty());
        let details = crate::library_presentation::title_route_details(title);
        assert!(details.contains("Source: Ubisoft Connect"));
        assert!(!details.contains("reset"));
    }

    #[test]
    fn discovered_apps_replace_stale_observations_and_keep_source_details() {
        let directory = tempdir().unwrap();
        let model = model(directory.path().to_owned());
        let id = format!("exe-{}", "a".repeat(64));
        let mut steam = report();
        steam.titles.push(limen_core::SteamInstalledTitle {
            title_id: id.clone(),
            display_name: "Old observation".into(),
            installed_bytes: 0,
            installation_state: limen_core::AppInstallationState::Unknown,
        });
        let app = limen_protocol::LibraryApp {
            title_id: id.clone(),
            display_name: "Installed app".into(),
            installation_state: limen_core::AppInstallationState::Missing,
            sources: vec![
                limen_protocol::AppSource::WindowsInstaller,
                limen_protocol::AppSource::StartMenu,
            ],
        };
        let snapshot = model
            .snapshot_with_apps(Some(&steam), Some(std::slice::from_ref(&app)), None)
            .unwrap();
        let LibrarySnapshot::Reported(merged) = &snapshot else {
            panic!("missing inventory")
        };
        let found: Vec<_> = merged
            .titles
            .iter()
            .filter(|title| title.title_id == id)
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].display_name, "Installed app");
        assert_eq!(
            found[0].installation_state,
            limen_core::AppInstallationState::Missing
        );
        assert_eq!(found[0].sources, ["Start Menu", "Windows installer"]);
        let details = crate::library_presentation::title_route_details(found[0]);
        assert!(details.contains("Source: Start Menu, Windows installer"));
        let menus = crate::library_presentation::LibraryMenus::from_snapshot(&snapshot, Some(&id));
        assert!(
            menus
                .titles
                .iter()
                .any(|(key, name)| key == &id && name == "Installed app")
        );
        assert!(
            model
                .snapshot_with_apps(None, Some(&[app.clone(), app]), None)
                .is_err()
        );
    }

    #[test]
    fn unready_apps_stay_visible_but_cannot_launch() {
        let directory = tempfile::tempdir().unwrap();
        let model = model(directory.path().to_path_buf());
        for state in [
            limen_core::AppInstallationState::Downloading,
            limen_core::AppInstallationState::NeedsUpdate,
            limen_core::AppInstallationState::Missing,
            limen_core::AppInstallationState::Unknown,
        ] {
            let mut guest = report();
            guest.titles[0].installation_state = state;
            let LibrarySnapshot::Reported(snapshot) = model.snapshot(Some(&guest)).unwrap() else {
                panic!("unready apps must stay in the Library");
            };
            assert_eq!(snapshot.titles[0].installation_state, state);
            let error = model
                .launch_configuration(Some(&guest), None, "steam-480")
                .unwrap_err();
            assert!(error.to_string().contains(state.label()));
        }
    }

    fn capabilities_with_dxmt_abi() -> RuntimeCapabilities {
        let mut capabilities =
            RuntimeCapabilities::from_toml(include_str!("../../../examples/capabilities.toml"))
                .unwrap()
                .selection_projection();
        capabilities
            .backends
            .get_mut(&limen_core::GraphicsBackend::NeptuneDxmt)
            .unwrap()
            .features
            .push("arm64ec".to_owned());
        capabilities
    }

    #[test]
    fn per_api_saved_routes_do_not_infer_the_game_api_from_d3d11() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let store = PreferencesStore::new(root.clone()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "dxvk-kosmickrisp".into(),
        );
        app.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::Vulkan,
            "venus-moltenvk".into(),
        );
        store.save_app(&app).unwrap();
        let model = model(root);
        let LibrarySnapshot::Reported(inherited) = model.snapshot(Some(&report())).unwrap() else {
            panic!("expected report");
        };
        let title = &inherited.titles[0];
        assert!(title.requested_stack.is_none());
        let rows = inherited.stack_choices(title);
        assert!(rows[0].selected && !rows[0].enabled && rows[0].id.is_none());
        let details = crate::library_presentation::title_route_details(title);
        assert!(details.contains("D3D11: dxvk-kosmickrisp (default)"));
        assert!(details.contains("Vulkan: venus-moltenvk (default)"));
        assert!(details.contains("next time the app starts"));
        let presentation = crate::library_presentation::LibraryPresentation::from_snapshot(
            &LibrarySnapshot::Reported(inherited),
        );
        assert!(presentation.titles[0].contains("default graphics settings"));
        assert!(!presentation.titles[0].contains("dxvk-kosmickrisp"));

        store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-480".into(),
                graphics: TitleGraphicsOverrides {
                    stack: Some("dxmt".into()),
                    ..TitleGraphicsOverrides::default()
                },
            })
            .unwrap();
        let LibrarySnapshot::Reported(explicit) = model
            .snapshot_with_capabilities(Some(&report()), Some(&capabilities_with_dxmt_abi()))
            .unwrap()
        else {
            panic!("expected report");
        };
        let title = &explicit.titles[0];
        let details = crate::library_presentation::title_route_details(title);
        assert!(details.contains("D3D11: dxmt (this app)"));
        assert!(details.contains("Vulkan: venus-moltenvk (default)"));
        let rows = explicit.stack_choices(title);
        assert!(
            rows.iter()
                .any(|row| row.id.as_deref() == Some("dxmt") && row.selected && row.enabled)
        );
        let presentation = crate::library_presentation::LibraryPresentation::from_snapshot(
            &LibrarySnapshot::Reported(explicit),
        );
        assert!(
            presentation
                .graphics_stacks
                .iter()
                .any(|line| line.contains(": Available"))
        );
        assert!(
            presentation
                .graphics_stacks
                .iter()
                .all(|line| !line.starts_with("Ready"))
        );
    }

    #[test]
    fn unavailable_saved_stack_stays_selected_and_disabled() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        PreferencesStore::new(root.clone())
            .unwrap()
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-480".into(),
                graphics: TitleGraphicsOverrides {
                    stack: Some("dxmt".into()),
                    ..TitleGraphicsOverrides::default()
                },
            })
            .unwrap();
        let LibrarySnapshot::Reported(report) = model(root).snapshot(Some(&report())).unwrap()
        else {
            panic!("expected report");
        };
        let rows = report.stack_choices(&report.titles[0]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id.as_deref(), Some("dxmt"));
        assert!(rows[0].selected && !rows[0].enabled);
        assert!(rows[0].label.starts_with("Saved:"));
        assert!(rows[0].label.contains("unavailable"));
        assert!(rows[0].label.contains("start Limen to check"));
    }

    #[test]
    fn option_only_title_record_displays_inherited_api_routes() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let model = model(root.clone());
        let LibrarySnapshot::Reported(before) = model.snapshot(Some(&report())).unwrap() else {
            panic!("expected report");
        };
        model
            .set_title_compatibility_option("steam-480", "reported-gpu", 1)
            .unwrap();
        let LibrarySnapshot::Reported(after) = model.snapshot(Some(&report())).unwrap() else {
            panic!("expected report");
        };
        assert!(after.titles[0].uses_title_override);
        assert!(after.titles[0].requested_stack.is_none());
        assert_eq!(before.titles[0].api_routes, after.titles[0].api_routes);
        assert!(after.stack_choices(&after.titles[0])[0].selected);
    }

    #[test]
    fn no_guest_report_never_becomes_an_empty_or_ready_library() {
        let temporary = tempdir().unwrap();
        assert_eq!(
            model(temporary.path().to_path_buf())
                .snapshot(None)
                .unwrap(),
            LibrarySnapshot::NotReported
        );
    }

    #[test]
    fn report_uses_the_shared_title_override_resolver() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let store = PreferencesStore::new(root.clone()).unwrap();
        store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-480".to_owned(),
                graphics: TitleGraphicsOverrides {
                    stack: Some("dxmt".to_owned()),
                    api_stacks: BTreeMap::new(),
                    acknowledged_routes: BTreeMap::new(),
                    option_values: BTreeMap::new(),
                    cold_draws: None,
                    background_shaders: false,
                    background_shader_mode: None,
                    compute_at_load: None,
                    faster_shader_preparation: None,
                },
            })
            .unwrap();
        let LibrarySnapshot::Reported(snapshot) = model(root).snapshot(Some(&report())).unwrap()
        else {
            panic!("expected guest report");
        };
        assert_eq!(snapshot.titles.len(), 1);
        assert_eq!(snapshot.titles[0].graphics.as_ref().unwrap().stack, "dxmt");
        assert!(snapshot.titles[0].uses_title_override);
    }

    #[test]
    fn corrupt_title_isolated_from_valid_title_save_and_reset() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let store = PreferencesStore::new(root.clone()).unwrap();
        let app = AppPreferences::default();
        store.save_app(&app).unwrap();
        let mut guest = report();
        guest.titles[0].display_name = "Broken title".into();
        guest.titles.push(SteamInstalledTitle {
            title_id: "steam-7".into(),
            display_name: "Working title".into(),
            installed_bytes: 200,
            installation_state: limen_core::AppInstallationState::Installed,
        });
        guest.installed_bytes = 300;
        store
            .save_title(&TitlePreferences {
                schema_version: 1,
                title_id: "steam-7".into(),
                graphics: TitleGraphicsOverrides {
                    stack: Some("dxmt".into()),
                    ..TitleGraphicsOverrides::default()
                },
            })
            .unwrap();
        let corrupt_path = store.title_preferences_path("steam-480").unwrap();
        std::fs::create_dir_all(corrupt_path.parent().unwrap()).unwrap();
        let corrupt = "schema_version = [";
        std::fs::write(&corrupt_path, corrupt).unwrap();
        let model = model(root);
        let snapshot = model
            .snapshot(Some(&guest))
            .expect("one bad title must not break Library");
        let text = crate::library_presentation::LibraryPresentation::from_snapshot(&snapshot);
        assert_eq!(text.titles.len(), 2);
        assert!(text.titles[0].contains("Reset to Defaults"));
        assert!(!text.titles[0].contains("app default"));
        assert!(text.titles[1].contains("dxmt"));
        assert!(
            model
                .launch_configuration(
                    Some(&guest),
                    Some(&capabilities_with_dxmt_abi()),
                    "steam-480"
                )
                .is_err()
        );

        model
            .set_title_compatibility_option("steam-7", "d3d12-shader-model-66", 1)
            .unwrap();
        let valid = store.load_title("steam-7").unwrap().unwrap();
        assert_eq!(valid.graphics.stack.as_deref(), Some("dxmt"));
        assert_eq!(
            valid.graphics.option_values["d3d12-shader-model-66"],
            GraphicsOptionValue::Boolean(false)
        );
        assert_eq!(std::fs::read_to_string(&corrupt_path).unwrap(), corrupt);
        // Reset uses the selected ID, never parses the broken preference file.
        model.revert_title_graphics_stack("steam-480").unwrap();
        assert!(!corrupt_path.exists());
        assert_eq!(store.load_title("steam-7").unwrap(), Some(valid.clone()));
        assert_eq!(store.load_app().unwrap(), app);
        let reset = model.snapshot(Some(&guest)).unwrap();
        let text = crate::library_presentation::LibraryPresentation::from_snapshot(&reset);
        assert!(!text.titles[0].contains("Reset to Defaults"));
        assert!(text.titles[1].contains("dxmt"));

        // Even when both titles override the stack, invalid global settings
        // remain a Library error rather than becoming per-title rejections.
        store
            .save_title(&TitlePreferences {
                title_id: "steam-480".into(),
                ..valid
            })
            .unwrap();
        let mut invalid_app = app;
        invalid_app.graphics.api_stacks.insert(
            limen_core::GraphicsApiFamily::D3d11,
            "missing-global-stack".into(),
        );
        store.save_app(&invalid_app).unwrap();
        assert!(model.snapshot(Some(&guest)).is_err());
    }

    #[test]
    fn title_stack_choice_requires_the_guest_capability_relation() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let model = model(root);
        let capabilities = capabilities_with_dxmt_abi();

        model
            .set_title_graphics_stack("steam-480", "dxmt", Some(&capabilities))
            .unwrap();
        let LibrarySnapshot::Reported(snapshot) = model
            .snapshot_with_capabilities(Some(&report()), Some(&capabilities))
            .unwrap()
        else {
            panic!("expected guest report");
        };
        assert_eq!(snapshot.titles[0].graphics.as_ref().unwrap().stack, "dxmt");
        assert!(snapshot.titles[0].uses_title_override);
        assert!(
            snapshot
                .graphics_stacks
                .iter()
                .find(|stack| stack.id == "dxmt")
                .unwrap()
                .selectable
        );
        assert!(
            model
                .set_title_graphics_stack("steam-480", "dxvk-kosmickrisp", Some(&capabilities))
                .is_err()
        );

        model.revert_title_graphics_stack("steam-480").unwrap();
        let LibrarySnapshot::Reported(snapshot) = model.snapshot(Some(&report())).unwrap() else {
            panic!("expected guest report");
        };
        assert!(!snapshot.titles[0].uses_title_override);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Keep the save/inherit/revert isolation scenario in one store.
    fn compatibility_picker_save_inherit_and_revert_are_title_local() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let store = PreferencesStore::new(root.clone()).unwrap();
        let mut app = AppPreferences::default();
        app.graphics.option_values = BTreeMap::from([
            (
                "reported-gpu".into(),
                GraphicsOptionValue::Choice("amd-rx-6800".into()),
            ),
            (
                "d3d12-shader-model-66".into(),
                GraphicsOptionValue::Boolean(true),
            ),
            (
                "d3d12-claimed-feature-level".into(),
                GraphicsOptionValue::Choice("12_0".into()),
            ),
        ]);
        store.save_app(&app).unwrap();
        let first = TitlePreferences {
            schema_version: 1,
            title_id: "steam-480".into(),
            graphics: TitleGraphicsOverrides {
                stack: Some("dxmt".into()),
                ..TitleGraphicsOverrides::default()
            },
        };
        let second = TitlePreferences {
            title_id: "steam-7".into(),
            ..first.clone()
        };
        store.save_title(&first).unwrap();
        store.save_title(&second).unwrap();
        let model = model(root);
        let inherited = model
            .title_compatibility_settings(Some("steam-480"))
            .unwrap();
        assert_eq!(inherited.len(), 10);
        assert_eq!(inherited[0].id, "faster-shader-preparation");
        assert_eq!(inherited[1].id, "cold-scene-effects");
        assert!(
            inherited
                .iter()
                .skip(2)
                .take(3)
                .all(|option| option.selected_index == 0)
        );
        assert!(
            inherited
                .iter()
                .filter(|option| !matches!(
                    option.id.as_str(),
                    "reported-gpu"
                        | "d3d12-shader-model-66"
                        | "d3d12-claimed-feature-level"
                        | "share-shaders"
                ))
                .all(|option| option.supported)
        );
        assert_eq!(
            inherited[2].values,
            [
                "Use Limen Settings",
                "This Mac",
                "AMD Radeon RX 6800",
                "NVIDIA GeForce RTX 3070",
                "Intel Arc A770"
            ]
        );
        assert_eq!(inherited[3].values, ["Use Limen Settings", "Off", "On"]);
        assert_eq!(
            inherited[4].values,
            ["Use Limen Settings", "Off", "12.0", "12.1"]
        );

        model
            .set_title_compatibility_option("steam-480", "reported-gpu", 1)
            .unwrap();
        model
            .set_title_compatibility_option("steam-480", "d3d12-shader-model-66", 1)
            .unwrap();
        model
            .set_title_compatibility_option("steam-480", "d3d12-claimed-feature-level", 3)
            .unwrap();
        let saved = store.load_title("steam-480").unwrap().unwrap();
        assert_eq!(saved.graphics.stack, first.graphics.stack);
        assert_eq!(
            saved.graphics.option_values["reported-gpu"],
            GraphicsOptionValue::Choice("actual".into())
        );
        assert_eq!(
            saved.graphics.option_values["d3d12-shader-model-66"],
            GraphicsOptionValue::Boolean(false)
        );
        assert_eq!(
            saved.graphics.option_values["d3d12-claimed-feature-level"],
            GraphicsOptionValue::Choice("12_1".into())
        );
        let selected = model
            .title_compatibility_settings(Some("steam-480"))
            .unwrap();
        assert_eq!(
            selected
                .iter()
                .skip(2)
                .take(3)
                .map(|option| option.selected_index)
                .collect::<Vec<_>>(),
            [1, 1, 3]
        );
        assert!(
            model
                .set_title_compatibility_option("steam-480", "reported-gpu", 99)
                .is_err()
        );
        assert!(
            model
                .set_title_compatibility_option("steam-480", "drawable-count", 0)
                .is_err()
        );
        assert_eq!(store.load_title("steam-480").unwrap(), Some(saved.clone()));

        model
            .set_title_compatibility_option("steam-480", "reported-gpu", 0)
            .unwrap();
        let mut expected = saved;
        expected.graphics.option_values.remove("reported-gpu");
        assert_eq!(store.load_title("steam-480").unwrap(), Some(expected));
        assert_eq!(
            model
                .title_compatibility_settings(Some("steam-480"))
                .unwrap()[2]
                .selected_index,
            0
        );
        model.revert_title_graphics_stack("steam-480").unwrap();
        assert!(store.load_title("steam-480").unwrap().is_none());
        assert_eq!(store.load_title("steam-7").unwrap(), Some(second));
        assert_eq!(store.load_app().unwrap(), app);

        // Explicit Off exists even when it equals the catalogue default;
        // returning the only option to Inherit removes the empty override.
        model
            .set_title_compatibility_option("steam-8", "d3d12-shader-model-66", 1)
            .unwrap();
        assert!(store.load_title("steam-8").unwrap().is_some());
        model
            .set_title_compatibility_option("steam-8", "d3d12-shader-model-66", 0)
            .unwrap();
        assert!(store.load_title("steam-8").unwrap().is_none());
    }

    #[test]
    fn title_launch_uses_the_shared_resolved_stack_only_when_guest_qualifies_it() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().to_path_buf();
        let model = model(root.clone());
        let capabilities = capabilities_with_dxmt_abi();
        model
            .set_title_graphics_stack("steam-480", "dxmt", Some(&capabilities))
            .unwrap();

        let launch = model
            .launch_configuration(Some(&report()), Some(&capabilities), "steam-480")
            .unwrap();
        assert_eq!(launch.display_name, "Spacewar");
        assert_eq!(launch.stack.id, "dxmt");
        assert_eq!(
            launch.preferences.graphics.launch_override.as_deref(),
            Some("dxmt")
        );
        assert!(
            model
                .launch_configuration(Some(&report()), None, "steam-480")
                .is_err()
        );
    }
}
