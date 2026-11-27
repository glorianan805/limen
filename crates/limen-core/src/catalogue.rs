use crate::{
    ApiTranslator, BackendRequirements, GraphicsApiFamily, GraphicsBackend, ProcessBitness,
    RuntimeCapabilities, VulkanVersion,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

/// User-facing, versioned graphics choices. Exact component revisions stay in
/// the runtime manifest; this catalogue only names complete supported paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphicsCatalogue {
    pub schema_version: u32,
    pub default_stack: String,
    #[serde(default)]
    pub compilation_defaults: CompilationDefaults,
    /// Venus host decoder scheduling, shared by all host Vulkan drivers.
    #[serde(default)]
    pub venus_descriptor_batch: Option<bool>,
    #[serde(default)]
    pub venus_descriptor_batch_apps: BTreeMap<String, bool>,
    #[serde(default)]
    pub venus_loader_trace: bool,
    /// Pipeline policy; title entries replace this for private A/B checks.
    #[serde(default)]
    pub presentation_defaults: PresentationPolicy,
    /// Private, restart-only qualification choices keyed by canonical Steam `AppID`.
    #[serde(default)]
    pub presentation_apps: BTreeMap<String, PresentationPolicy>,
    #[serde(default)]
    pub default_api_stacks: BTreeMap<GraphicsApiFamily, String>,
    #[serde(default)]
    pub options: BTreeMap<String, GraphicsOption>,
    #[serde(default)]
    pub host_vulkan_lanes: BTreeMap<String, HostVulkanLaneDefinition>,
    /// Version-specific translator capability contracts used while qualifying
    /// candidates. These are deliberately not stacks and therefore do not make
    /// a candidate user-selectable. Exact artifact/pin identity still comes
    /// from the runtime/build manifest; the key binds this requirement set to
    /// the audited candidate revision.
    #[serde(default)]
    pub qualification_contracts: BTreeMap<String, BackendRequirements>,
    pub stacks: Vec<GraphicsStack>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresentationPolicy {
    pub present_wait: bool,
    pub d3d12_overlap: bool,
}

/// Product policy; per-app overrides inherit these values when reset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompilationDefaults {
    pub faster_shader_preparation: bool,
    pub cold_draws: crate::ColdDrawPolicy,
    pub warframe_skip_occlusion: bool,
}

impl Default for CompilationDefaults {
    fn default() -> Self {
        Self {
            faster_shader_preparation: true,
            cold_draws: crate::ColdDrawPolicy {
                mode: crate::ColdDrawMode::SkipUntilReady,
                ..crate::ColdDrawPolicy::default()
            },
            warframe_skip_occlusion: true,
        }
    }
}

impl GraphicsCatalogue {
    /// Hard capability gate for a complete tuple. Unlike installation
    /// availability, this includes feature bits, limits and implementation.
    #[must_use]
    pub fn stack_capability_rejections(
        &self,
        stack: &GraphicsStack,
        capabilities: &RuntimeCapabilities,
    ) -> Vec<String> {
        let mut reasons = crate::selection::capability_rejection_reasons(
            stack.backend,
            Some(stack.translator),
            &stack.requirements.capability_requirements(),
            capabilities,
        );
        if !stack.launchable {
            reasons.push(
                stack
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| "stack has no implemented launch path".to_owned()),
            );
        }
        reasons
    }
    /// Parse and validate a graphics catalogue encoded as TOML.
    ///
    /// # Errors
    ///
    /// Returns an error when the document is invalid TOML or contains an
    /// ambiguous, unknown, or inert user-facing choice.
    pub fn from_toml(source: &str) -> Result<Self, CatalogueError> {
        let catalogue: Self = toml::from_str(source)?;
        catalogue.validate()?;
        Ok(catalogue)
    }

    /// Validate cross-reference and user-choice invariants.
    ///
    /// # Errors
    ///
    /// Returns the first invalid catalogue invariant.
    pub fn validate(&self) -> Result<(), CatalogueError> {
        if self.schema_version != 2 {
            return Err(CatalogueError::UnsupportedSchema(self.schema_version));
        }
        if self.stacks.is_empty() {
            return Err(CatalogueError::NoStacks);
        }
        let mut ids = std::collections::BTreeSet::new();
        for stack in &self.stacks {
            if stack.id.trim().is_empty()
                || stack.label.trim().is_empty()
                || stack.description.trim().is_empty()
            {
                return Err(CatalogueError::InvalidStack(stack.id.clone()));
            }
            if !ids.insert(stack.id.as_str()) {
                return Err(CatalogueError::DuplicateStack(stack.id.clone()));
            }
            if stack.launcher_contract.trim().is_empty() {
                return Err(CatalogueError::MissingLauncherContract(stack.id.clone()));
            }
            if stack.requirements.api_families.is_empty() {
                return Err(CatalogueError::MissingApiFamily(stack.id.clone()));
            }
            stack.validate_api_blockers()?;
            if stack.requirements.main_bitness.is_empty() {
                return Err(CatalogueError::MissingMainBitness(stack.id.clone()));
            }
            if !self.host_vulkan_lanes.contains_key(&stack.host_vulkan_lane) {
                return Err(CatalogueError::UnknownHostVulkanLane {
                    stack: stack.id.clone(),
                    lane: stack.host_vulkan_lane.clone(),
                });
            }
            let mut option_ids = std::collections::BTreeSet::new();
            for option in &stack.options {
                if !self.options.contains_key(option) {
                    return Err(CatalogueError::UnknownStackOption {
                        stack: stack.id.clone(),
                        option: option.clone(),
                    });
                }
                if !option_ids.insert(option.as_str()) {
                    return Err(CatalogueError::DuplicateStackOption {
                        stack: stack.id.clone(),
                        option: option.clone(),
                    });
                }
            }
        }
        if !ids.contains(self.default_stack.as_str()) {
            return Err(CatalogueError::UnknownDefault(self.default_stack.clone()));
        }
        self.validate_api_defaults()?;
        for (id, option) in &self.options {
            if id.trim().is_empty()
                || option.label().trim().is_empty()
                || option.description().trim().is_empty()
            {
                return Err(CatalogueError::InvalidOption(id.clone()));
            }
            if let GraphicsOption::Integer {
                values, default, ..
            } = option
                && (values.is_empty() || !values.contains(default))
            {
                return Err(CatalogueError::InvalidOption(id.clone()));
            }
        }
        for (id, requirements) in &self.qualification_contracts {
            if id.trim().is_empty()
                || requirements.minimum_vulkan_api.is_none()
                || (requirements.vulkan_features.is_empty()
                    && requirements.vulkan_extensions.is_empty()
                    && requirements.vulkan_properties.is_empty()
                    && requirements.minimum_vulkan_limits.is_empty())
            {
                return Err(CatalogueError::InvalidQualificationContract(id.clone()));
            }
        }
        for (id, lane) in &self.host_vulkan_lanes {
            if id.trim().is_empty()
                || !lane.compiler_budgets_valid()
                || lane.driver_name.trim().is_empty()
                || lane.library.trim().is_empty()
                || lane
                    .library_directories
                    .iter()
                    .any(|path| path.trim().is_empty())
                || lane
                    .identity_artifacts
                    .iter()
                    .any(|path| path.trim().is_empty())
                || lane.artifact_manifests.iter().any(|manifest| {
                    manifest.base.trim().is_empty() || manifest.manifest.trim().is_empty()
                })
            {
                return Err(CatalogueError::InvalidHostVulkanLane(id.clone()));
            }
        }
        Ok(())
    }

    fn validate_renderer_policy(&self) -> Result<(), CatalogueError> {
        if self.presentation_apps.len() > 64
            || self.presentation_apps.keys().any(|id| {
                id.parse::<u32>()
                    .map_or(true, |number| number == 0 || number.to_string() != *id)
            })
        {
            return Err(CatalogueError::InvalidRendererPolicy);
        }
        if self.venus_descriptor_batch_apps.len() > 64
            || self
                .venus_descriptor_batch_apps
                .keys()
                .any(|name| name.is_empty() || name.len() > 256 || name.contains('\0'))
        {
            return Err(CatalogueError::InvalidRendererPolicy);
        }
        Ok(())
    }

    fn validate_api_defaults(&self) -> Result<(), CatalogueError> {
        self.validate_renderer_policy()?;
        for (api, id) in &self.default_api_stacks {
            if !self.stacks.iter().any(|stack| {
                &stack.id == id && stack.launchable && stack.requirements.api_families.contains(api)
            }) {
                return Err(CatalogueError::UnknownDefault(id.clone()));
            }
        }
        Ok(())
    }

    /// Report installation/translator availability for every catalogue stack.
    /// Title/API/bitness/Vulkan eligibility is intentionally handled by the
    /// selection resolver, which has the full request and unprojected probe.
    #[must_use]
    pub fn availability(&self, capabilities: &RuntimeCapabilities) -> GraphicsCatalogueReport {
        let stacks =
            self.stacks
                .iter()
                .map(|stack| {
                    let mut reasons = Vec::new();
                    match capabilities.backends.get(&stack.backend) {
                        None => reasons
                            .push("backend was not reported by the capability probe".to_owned()),
                        Some(backend) if !backend.available => {
                            reasons.push("backend is installed but unavailable".to_owned());
                        }
                        Some(backend) if !backend.translators.contains(&stack.translator) => {
                            reasons.push(format!(
                                "backend does not report API translator {}",
                                stack.translator
                            ));
                        }
                        Some(_) => {}
                    }
                    GraphicsStackAvailability {
                        id: stack.id.clone(),
                        selectable: reasons.is_empty(),
                        reasons: if reasons.is_empty() {
                            vec!["stack implementation and translator are available".to_owned()]
                        } else {
                            reasons
                        },
                    }
                })
                .collect();
        GraphicsCatalogueReport {
            default_stack: self.default_stack.clone(),
            stacks,
        }
    }
}

/// An option which can be rendered directly by Settings. Options are narrowly
/// typed so a UI cannot turn them into raw environment-variable text fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum GraphicsOption {
    Integer {
        label: String,
        description: String,
        values: Vec<u32>,
        default: u32,
        #[serde(default = "restart_required")]
        restart_required: bool,
    },
    Boolean {
        label: String,
        description: String,
        default: bool,
        #[serde(default = "restart_required")]
        restart_required: bool,
    },
    /// A named set of values. The identifiers are catalogue vocabulary, never
    /// free text a UI could turn into arbitrary environment variables.
    Choice {
        label: String,
        description: String,
        values: Vec<String>,
        default: String,
        #[serde(default = "restart_required")]
        restart_required: bool,
    },
}

impl GraphicsOption {
    fn label(&self) -> &str {
        match self {
            Self::Integer { label, .. }
            | Self::Boolean { label, .. }
            | Self::Choice { label, .. } => label,
        }
    }

    fn description(&self) -> &str {
        match self {
            Self::Integer { description, .. }
            | Self::Boolean { description, .. }
            | Self::Choice { description, .. } => description,
        }
    }
}

const fn restart_required() -> bool {
    true
}

/// One complete translator/transport/host-driver choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphicsStack {
    pub id: String,
    pub label: String,
    pub description: String,
    pub status: GraphicsStackStatus,
    pub backend: GraphicsBackend,
    pub translator: ApiTranslator,
    pub translator_label: String,
    pub transport: String,
    pub transport_label: String,
    pub host_target: String,
    pub host_driver: String,
    pub graphics_profile: String,
    pub host_vulkan_lane: String,
    /// Stable launcher-side contract. Adding a catalogue entry without a
    /// launcher contract would expose a path that cannot actually be launched.
    pub launcher_contract: String,
    #[serde(default = "launchable")]
    pub launchable: bool,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    /// Visible API options whose translator integration is not yet shipped.
    #[serde(default)]
    pub api_blockers: BTreeMap<GraphicsApiFamily, String>,
    pub requirements: GraphicsStackRequirements,
    #[serde(default)]
    pub options: Vec<String>,
}

const fn launchable() -> bool {
    true
}

impl GraphicsStack {
    fn validate_api_blockers(&self) -> Result<(), CatalogueError> {
        if self.api_blockers.iter().any(|(api, reason)| {
            !self.requirements.api_families.contains(api) || reason.trim().is_empty()
        }) {
            return Err(CatalogueError::InvalidStack(self.id.clone()));
        }
        Ok(())
    }
}

/// Hard eligibility constraints owned by the shared catalogue. These are not
/// ranking hints and cannot be overridden by benchmark results.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphicsStackRequirements {
    #[serde(default)]
    pub api_families: Vec<GraphicsApiFamily>,
    #[serde(default)]
    pub main_bitness: Vec<ProcessBitness>,
    #[serde(default)]
    pub helper_bitness: Vec<ProcessBitness>,
    #[serde(default)]
    pub installer_bitness: Vec<ProcessBitness>,
    #[serde(default)]
    pub minimum_vulkan_api: Option<VulkanVersion>,
    #[serde(default)]
    pub vulkan_features: Vec<String>,
    #[serde(default)]
    pub vulkan_extensions: Vec<String>,
    #[serde(default)]
    pub vulkan_properties: Vec<String>,
    #[serde(default)]
    pub minimum_vulkan_limits: BTreeMap<String, u64>,
    #[serde(default)]
    pub backend_features: Vec<String>,
}

impl GraphicsStackRequirements {
    #[must_use]
    pub fn capability_requirements(&self) -> BackendRequirements {
        BackendRequirements {
            minimum_vulkan_api: self.minimum_vulkan_api,
            vulkan_features: self.vulkan_features.clone(),
            vulkan_extensions: self.vulkan_extensions.clone(),
            vulkan_properties: self.vulkan_properties.clone(),
            minimum_vulkan_limits: self.minimum_vulkan_limits.clone(),
            backend_features: self.backend_features.clone(),
        }
    }
}

/// Host Vulkan implementation metadata consumed by both Rust and Python from
/// this one catalogue. Exact source revisions remain in runtime/build manifests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostVulkanLaneDefinition {
    pub driver_name: String,
    pub library: String,
    /// App-owned compiler policy, including sessions whose desktop uses a
    /// different lane. MSL is retained for diagnostic catalogues only.
    #[serde(default)]
    pub shader_compiler: Option<ShaderCompiler>,
    #[serde(default)]
    pub msc_workers: Option<u8>,
    #[serde(default)]
    pub msc_lean: Option<bool>,
    #[serde(default)]
    pub msc_warm_workers: Option<bool>,
    #[serde(default)]
    pub msc_prune: Option<bool>,
    #[serde(default)]
    pub msc_observed: Option<bool>,
    #[serde(default)]
    pub compile_qos: Option<bool>,
    #[serde(default)]
    pub query_audit: Option<bool>,
    #[serde(default)]
    pub draw_skip: Option<crate::ColdDrawMode>,
    #[serde(default)]
    pub draw_skip_wait_ms: Option<u8>,
    #[serde(default)]
    pub draw_skip_min_frames: Option<u8>,
    #[serde(default)]
    pub draw_skip_occlusion: Option<bool>,
    #[serde(default)]
    pub maximize_compilation: Option<bool>,
    #[serde(default)]
    pub metal_async: Option<bool>,
    #[serde(default)]
    pub metal_inflight: Option<u8>,
    /// Save Metal's pipelines script and libraries beside the archive cache
    /// so GPU binaries can be rebuilt without the game (metal-tt input).
    #[serde(default)]
    pub metal_capture: Option<bool>,
    /// Internal draw-count scheduling policy. App keys are exact Vulkan
    /// application names; overrides allow matched per-game A/B checks.
    #[serde(default)]
    pub indirect_count_vertex: Option<bool>,
    #[serde(default)]
    pub indirect_count_vertex_apps: BTreeMap<String, bool>,
    #[serde(default)]
    pub draw_upload_reuse: Option<bool>,
    #[serde(default)]
    pub draw_upload_reuse_apps: BTreeMap<String, bool>,
    #[serde(default)]
    pub unroll_vertex: Option<bool>,
    #[serde(default)]
    pub unroll_vertex_apps: BTreeMap<String, bool>,
    #[serde(default)]
    pub flexible_pipelines: Option<bool>,
    #[serde(default)]
    pub pipeline_futures: Option<bool>,
    #[serde(default)]
    pub pipeline_threads: Option<u8>,
    #[serde(default)]
    pub pipeline_promote: Option<bool>,
    #[serde(default)]
    pub pipeline_dedupe: Option<bool>,
    #[serde(default)]
    pub pipeline_guest_creation: Option<PipelineGuestCreation>,
    #[serde(default)]
    pub library_directories: Vec<String>,
    #[serde(default)]
    pub manifest: Option<String>,
    #[serde(default)]
    pub manifest_driver: Option<String>,
    #[serde(default)]
    pub artifact_manifests: Vec<ArtifactManifestDefinition>,
    #[serde(default)]
    pub identity_artifacts: Vec<String>,
}

impl HostVulkanLaneDefinition {
    fn compiler_budgets_valid(&self) -> bool {
        self.msc_workers
            .max(self.pipeline_threads)
            .is_none_or(|v| v <= 16)
            && self.metal_inflight.is_none_or(|v| v <= 64)
            && self.draw_skip_wait_ms.is_none_or(|v| v <= 100)
            && self.draw_skip_min_frames.is_none_or(|v| v == 0 || v == 2)
            && self.indirect_count_vertex_apps.len() <= 64
            && self.draw_upload_reuse_apps.len() <= 64
            && self.unroll_vertex_apps.len() <= 64
            && self
                .unroll_vertex_apps
                .keys()
                .all(|name| !name.is_empty() && name.len() <= 256 && !name.contains('\0'))
            && self
                .draw_upload_reuse_apps
                .keys()
                .all(|name| !name.is_empty() && name.len() <= 256 && !name.contains('\0'))
            && self
                .indirect_count_vertex_apps
                .keys()
                .all(|name| !name.is_empty() && name.len() <= 256 && !name.contains('\0'))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShaderCompiler {
    Msc,
    Msl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PipelineGuestCreation {
    Sync,
    UpstreamAsync,
    Tracked,
}

impl PipelineGuestCreation {
    #[must_use]
    pub const fn environment_value(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::UpstreamAsync => "upstream-async",
            Self::Tracked => "tracked",
        }
    }
}

impl ShaderCompiler {
    #[must_use]
    pub const fn environment_value(self) -> &'static str {
        match self {
            Self::Msc => "msc",
            Self::Msl => "msl",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactManifestDefinition {
    pub base: String,
    pub manifest: String,
}

/// The qualification label displayed next to a user-selectable stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsStackStatus {
    Stable,
    Experimental,
    Diagnostic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphicsCatalogueReport {
    pub default_stack: String,
    pub stacks: Vec<GraphicsStackAvailability>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphicsStackAvailability {
    pub id: String,
    pub selectable: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Error)]
pub enum CatalogueError {
    #[error("invalid renderer scheduling policy")]
    InvalidRendererPolicy,
    #[error("invalid graphics catalogue TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("graphics catalogue schema {0} is unsupported; expected 2")]
    UnsupportedSchema(u32),
    #[error("graphics catalogue must contain at least one stack")]
    NoStacks,
    #[error("graphics stack {0:?} must have a non-empty id, label, and description")]
    InvalidStack(String),
    #[error("graphics stack {0:?} appears more than once")]
    DuplicateStack(String),
    #[error("default stack {0:?} is not in the catalogue")]
    UnknownDefault(String),
    #[error("stack {stack:?} references unknown option {option:?}")]
    UnknownStackOption { stack: String, option: String },
    #[error("stack {stack:?} lists option {option:?} more than once")]
    DuplicateStackOption { stack: String, option: String },
    #[error("graphics option {0:?} is incomplete or has an invalid default")]
    InvalidOption(String),
    #[error("graphics stack {0:?} has no launcher contract")]
    MissingLauncherContract(String),
    #[error("graphics stack {0:?} declares no supported API family")]
    MissingApiFamily(String),
    #[error("graphics stack {0:?} declares no supported main-process bitness")]
    MissingMainBitness(String),
    #[error("stack {stack:?} references unknown host Vulkan lane {lane:?}")]
    UnknownHostVulkanLane { stack: String, lane: String },
    #[error("host Vulkan lane {0:?} is incomplete")]
    InvalidHostVulkanLane(String),
    #[error("qualification capability contract {0:?} is incomplete")]
    InvalidQualificationContract(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BackendCapabilities;
    use std::collections::BTreeMap;

    const CATALOGUE: &str = include_str!("../../../config/graphics-catalogue.toml");

    #[test]
    fn presentation_policy_accepts_only_bounded_canonical_steam_ids() {
        for id in ["0", "01", "-1", "4294967296", "game.exe"] {
            let source = CATALOGUE.replace(
                "presentation_apps = {}",
                &format!("presentation_apps = {{ \"{id}\" = {{ present_wait = true }} }}"),
            );
            assert!(GraphicsCatalogue::from_toml(&source).is_err());
        }
        let source = CATALOGUE.replace(
            "presentation_apps = {}",
            "presentation_apps = { \"2231770\" = { d3d12_overlap = true } }",
        );
        let catalogue = GraphicsCatalogue::from_toml(&source).unwrap();
        assert!(catalogue.presentation_apps["2231770"].d3d12_overlap);
        assert!(!catalogue.presentation_apps["2231770"].present_wait);
    }

    #[test]
    fn venus_descriptor_policy_bounds_application_names() {
        for name in ["", "\\u0000", &"a".repeat(257)] {
            let source = CATALOGUE.replace(
                "venus_descriptor_batch_apps = {}",
                &format!("venus_descriptor_batch_apps = {{ \"{name}\" = false }}"),
            );
            assert!(GraphicsCatalogue::from_toml(&source).is_err());
        }
        let names = (0..65)
            .map(|i| format!("\"app{i}\" = false"))
            .collect::<Vec<_>>()
            .join(",");
        let source = CATALOGUE.replace(
            "venus_descriptor_batch_apps = {}",
            &format!("venus_descriptor_batch_apps = {{ {names} }}"),
        );
        assert!(matches!(
            GraphicsCatalogue::from_toml(&source),
            Err(CatalogueError::InvalidRendererPolicy)
        ));
    }

    #[test]
    fn metal_task_budget_rejects_values_above_the_driver_limit() {
        let maximum = CATALOGUE.replace("metal_inflight = 0", "metal_inflight = 64");
        assert!(GraphicsCatalogue::from_toml(&maximum).is_ok());
        let invalid = CATALOGUE.replace("metal_inflight = 0", "metal_inflight = 65");
        assert!(GraphicsCatalogue::from_toml(&invalid).is_err());
    }

    #[test]
    fn unroll_vertex_app_policy_rejects_invalid_names_and_oversized_maps() {
        for entry in [
            "\"\" = false".to_owned(),
            format!("\"{}\" = false", "x".repeat(257)),
        ] {
            let source = CATALOGUE.replace(
                "unroll_vertex_apps = {}",
                &format!("unroll_vertex_apps = {{ {entry} }}"),
            );
            assert!(GraphicsCatalogue::from_toml(&source).is_err());
        }
        let entries = (0..65)
            .map(|i| format!("\"app{i}\" = false"))
            .collect::<Vec<_>>()
            .join(", ");
        let source = CATALOGUE.replace(
            "unroll_vertex_apps = {}",
            &format!("unroll_vertex_apps = {{ {entries} }}"),
        );
        assert!(GraphicsCatalogue::from_toml(&source).is_err());
    }

    #[test]
    fn draw_upload_app_policy_rejects_invalid_names_and_oversized_maps() {
        for entry in [
            "\"\" = false".to_owned(),
            format!("\"{}\" = false", "x".repeat(257)),
        ] {
            let source = CATALOGUE.replace(
                "draw_upload_reuse_apps = {}",
                &format!("draw_upload_reuse_apps = {{ {entry} }}"),
            );
            assert!(GraphicsCatalogue::from_toml(&source).is_err());
        }
        let entries = (0..65)
            .map(|i| format!("\"app{i}\" = false"))
            .collect::<Vec<_>>()
            .join(", ");
        let source = CATALOGUE.replace(
            "draw_upload_reuse_apps = {}",
            &format!("draw_upload_reuse_apps = {{ {entries} }}"),
        );
        assert!(GraphicsCatalogue::from_toml(&source).is_err());
    }

    #[test]
    fn parses_the_shared_user_facing_catalogue() {
        let catalogue = GraphicsCatalogue::from_toml(CATALOGUE).unwrap();
        assert_eq!(catalogue.default_stack, "dxvk-moltenvk");
        assert!(catalogue.presentation_defaults.d3d12_overlap);
        assert!(!catalogue.presentation_defaults.present_wait);
        assert_eq!(
            catalogue.default_api_stacks[&GraphicsApiFamily::Vulkan],
            "venus-kosmickrisp"
        );
        assert_eq!(catalogue.stacks.len(), 29);
        for id in ["dxvk-gfxstream-moltenvk", "dxvk-gfxstream-kosmickrisp"] {
            let stack = catalogue
                .stacks
                .iter()
                .find(|stack| stack.id == id)
                .unwrap();
            assert_eq!(stack.transport, "gfxstream");
            assert!(!stack.launchable);
            assert!(
                stack
                    .unavailable_reason
                    .as_ref()
                    .unwrap()
                    .contains("no Venus fallback")
            );
        }
        assert!(catalogue.stacks.iter().any(|stack| {
            stack.id == "wine-vkd3d-kosmickrisp"
                && stack.translator == ApiTranslator::WineVkd3d
                && stack.status == GraphicsStackStatus::Experimental
        }));
        assert!(
            catalogue
                .stacks
                .iter()
                .any(|stack| stack.id == "wined3d-zink-kosmickrisp")
        );
        assert!(
            catalogue
                .stacks
                .iter()
                .any(|stack| stack.id == "wined3d-llvmpipe")
        );
        assert!(
            catalogue
                .stacks
                .iter()
                .any(|stack| stack.id == "dxvk-lavapipe")
        );
        assert!(matches!(
            catalogue.options["drawable-count"],
            GraphicsOption::Integer { default: 3, .. }
        ));
        assert_eq!(catalogue.schema_version, 2);
        assert_eq!(catalogue.host_vulkan_lanes.len(), 2);
        assert!(
            catalogue
                .qualification_contracts
                .contains_key("dxvk-3.1.1-b1a1c99a")
        );
        assert!(
            catalogue
                .qualification_contracts
                .contains_key("vkd3d-proton-212991fc")
        );
        let vkd3d = &catalogue.qualification_contracts["vkd3d-proton-212991fc"];
        let vkd3d_301 = &catalogue.qualification_contracts["vkd3d-proton-3.0.1-3b10bd7a"];
        assert_eq!(vkd3d_301, vkd3d);
        assert_eq!(
            vkd3d.minimum_vulkan_limits["maxPerStageDescriptorUpdateAfterBindSampledImages"],
            1_000_000
        );
        let dxvk = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-moltenvk")
            .unwrap();
        assert!(
            dxvk.requirements
                .api_families
                .contains(&GraphicsApiFamily::D3d11)
        );
        assert_eq!(
            dxvk.requirements.minimum_vulkan_api,
            Some(VulkanVersion::new(1, 3, 0))
        );
    }

    #[test]
    fn reports_rejected_stack_without_substitution() {
        let catalogue = GraphicsCatalogue::from_toml(CATALOGUE).unwrap();
        let capabilities = RuntimeCapabilities {
            schema_version: 1,
            runtime_bundle: Some("test".to_owned()),
            guest: None,
            backends: BTreeMap::from([(
                GraphicsBackend::VenusMoltenVk,
                BackendCapabilities {
                    available: true,
                    implementation_version: None,
                    translators: vec![ApiTranslator::Dxvk],
                    vulkan: Some(crate::VulkanCapabilities {
                        api_version: VulkanVersion::new(1, 3, 0),
                        device_name: None,
                        device_type: None,
                        driver_name: None,
                        driver_info: None,
                        features: vec![
                            "descriptorIndexing".to_owned(),
                            "nullDescriptor".to_owned(),
                            "robustBufferAccess2".to_owned(),
                        ],
                        extensions: vec![
                            "VK_EXT_depth_clip_enable".to_owned(),
                            "VK_KHR_maintenance5".to_owned(),
                            "VK_KHR_maintenance6".to_owned(),
                            "VK_EXT_robustness2".to_owned(),
                            "VK_EXT_transform_feedback".to_owned(),
                        ],
                        properties: Vec::new(),
                        limits: BTreeMap::from([("maxPushConstantsSize".to_owned(), 256)]),
                    }),
                    features: vec!["hardware-device".to_owned()],
                    diagnostics: Vec::new(),
                },
            )]),
        };
        let report = catalogue.availability(&capabilities);
        assert!(report.stacks[0].selectable);
        let unreported = report
            .stacks
            .iter()
            .find(|stack| stack.id == "dxmt")
            .unwrap();
        assert!(!unreported.selectable);
        assert_eq!(
            unreported.reasons,
            ["backend was not reported by the capability probe"]
        );
    }
}
