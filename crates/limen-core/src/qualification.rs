use crate::{ApiTranslator, GraphicsBackend, GraphicsOptionValue, GraphicsStack, RuntimeManifest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::PathBuf,
};
use tempfile::NamedTempFile;
use thiserror::Error;

pub const MIN_GAMEPLAY_SUSTAINED_PRESENTATION_MS: u64 = 10_000;

/// API family presented by a title to its Windows/native graphics runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsApiFamily {
    D3d8,
    D3d9,
    D3d10,
    D3d11,
    D3d12,
    Vulkan,
    OpenGl,
}

/// Bitness of a Windows process that consumes a graphics API implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessBitness {
    X86,
    X86_64,
}

/// Highest validation milestone demonstrated by a specific configuration.
///
/// This is deliberately separate from `GraphicsStackStatus`: experimental
/// describes product exposure, while this describes observed test evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QualificationLevel {
    Buildable,
    Launchable,
    SmokeTested,
    GameplayQualified,
}

/// Scope of the test that produced qualification evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QualificationScope {
    Build,
    SyntheticCorrectness,
    WindowSmoke,
    SustainedSynthetic,
    Gameplay,
}

/// Compatibility behavior actually exercised by a qualification run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompatibilityFacet {
    Rendering,
    GameLifecycle,
    InstallersHelpers,
    Video,
    Input,
    ResizeFullscreen,
    ShutdownRestart,
}

/// Overall result of one validation run. Failed evidence is intentionally
/// durable so a later survivor cannot erase a failure for the same identity.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QualificationOutcome {
    #[default]
    Passed,
    Failed,
}

/// Result of a validation facet that may not have been exercised by every run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceResult {
    #[default]
    NotObserved,
    Passed,
    Failed,
}

/// Native product input boundaries demonstrated by a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputStage {
    HostEventGenerated,
    AppKitAccepted,
    LimenTranslated,
    VirtioInputQueued,
    GuestConsumed,
    ApplicationStateChanged,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeExecutionEvidence {
    #[serde(default)]
    pub proton_identity: Option<String>,
    #[serde(default)]
    pub wine_identity: Option<String>,
    #[serde(default)]
    pub fex_identity: Option<String>,
    #[serde(default)]
    pub fex_effective_mode: Option<String>,
    #[serde(default)]
    pub artifact_hashes: BTreeMap<String, String>,
}

// These are independent observations, not mutually exclusive lifecycle states.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleEvidence {
    pub process_started: bool,
    pub window_mapped: bool,
    pub configuration_completed: bool,
    pub gameplay_scene_reached: bool,
    pub state_transition_observed: bool,
    #[serde(default)]
    pub sustained_presentation_ms: u64,
    pub controlled_exit: bool,
    pub restart_completed: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputEvidence {
    #[serde(default)]
    pub stages: BTreeSet<InputStage>,
    #[serde(default)]
    pub actions_attempted: u32,
    #[serde(default)]
    pub actions_completed: u32,
    #[serde(default)]
    pub diagnostic_direct_injection: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResizeEvidence {
    #[serde(default)]
    pub attempted: u32,
    #[serde(default)]
    pub completed: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShutdownEvidence {
    #[serde(default)]
    pub result: EvidenceResult,
    pub guest_powered_off: bool,
    pub runtime_root_readonly: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskHealthEvidence {
    #[serde(default)]
    pub result: EvidenceResult,
    pub checked_read_only: bool,
    pub repair_required: bool,
    /// The shared ext4 verdict record (`tools/ext4_image.py`) for the checked
    /// image, kept verbatim so the raw e2fsck status stays beside the verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_verdict: Option<serde_json::Value>,
    /// Required-repair diagnostics found in the e2fsck log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostic_reasons: Vec<String>,
}

/// Conditions that must match before performance metrics can participate in an
/// objective comparison.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsComparability {
    pub scenario_id: String,
    pub resolution_quality_match: bool,
    pub cache_conditions_match: bool,
    pub diagnostic_control: bool,
}

/// Objective measurements. Integer units keep records deterministic and avoid
/// floating-point comparison/serialization ambiguity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerformanceMetrics {
    pub average_fps_milli: u64,
    pub one_percent_low_fps_milli: u64,
    pub p95_frame_time_us: u64,
    pub input_latency_us: u64,
    pub peak_memory_mib: u64,
    pub energy_millijoules_per_minute: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayGeometry {
    pub width_px: u32,
    pub height_px: u32,
    pub scale_milli: u32,
    pub fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualificationCacheState {
    pub prefix: String,
    pub shader: String,
    pub jit: String,
}

/// Reproducible evidence for one exact title/build/configuration tuple.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualificationEvidence {
    pub schema_version: u32,
    pub title_id: String,
    pub game_build: String,
    pub api: GraphicsApiFamily,
    pub main_bitness: ProcessBitness,
    #[serde(default)]
    pub helper_bitness: BTreeSet<ProcessBitness>,
    #[serde(default)]
    pub installer_bitness: BTreeSet<ProcessBitness>,
    pub stack_id: String,
    pub configuration_id: String,
    /// Requested and actually loaded stacks are both recorded so a fallback
    /// can never masquerade as qualification for the requested path.
    pub requested_stack_id: String,
    pub actual_stack_id: String,
    pub runtime_manifest_id: String,
    pub guest_capability_report_sha256: String,
    #[serde(default)]
    pub component_revisions: BTreeMap<String, String>,
    #[serde(default)]
    pub local_patch_hashes: BTreeMap<String, String>,
    pub display_geometry: DisplayGeometry,
    pub frame_pacing_policy: String,
    pub cache_state: QualificationCacheState,
    #[serde(default)]
    pub outcome: QualificationOutcome,
    pub level: QualificationLevel,
    pub scope: QualificationScope,
    pub recorded_at_utc: String,
    pub rendering_correct: bool,
    pub stable: bool,
    #[serde(default)]
    pub quality_profile: Option<String>,
    #[serde(default)]
    pub compatibility: BTreeSet<CompatibilityFacet>,
    #[serde(default)]
    pub workarounds: Vec<String>,
    #[serde(default)]
    pub runtime_execution: RuntimeExecutionEvidence,
    #[serde(default)]
    pub lifecycle: LifecycleEvidence,
    #[serde(default)]
    pub input: InputEvidence,
    #[serde(default)]
    pub resize: ResizeEvidence,
    #[serde(default)]
    pub shutdown: ShutdownEvidence,
    #[serde(default)]
    pub disk_health: DiskHealthEvidence,
    #[serde(default)]
    pub metrics_comparability: Option<MetricsComparability>,
    #[serde(default)]
    pub metrics: Option<PerformanceMetrics>,
}

impl QualificationEvidence {
    #[must_use]
    pub fn is_self_consistent(&self) -> bool {
        if self.schema_version != 1
            || self.title_id.trim().is_empty()
            || self.game_build.trim().is_empty()
            || self.stack_id.trim().is_empty()
            || self.configuration_id.trim().is_empty()
            || self.recorded_at_utc.trim().is_empty()
            || self.runtime_manifest_id.trim().is_empty()
            || self.guest_capability_report_sha256.len() != 64
            || !self
                .guest_capability_report_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || self.frame_pacing_policy.trim().is_empty()
            || self.cache_state.prefix.trim().is_empty()
            || self.cache_state.shader.trim().is_empty()
            || self.cache_state.jit.trim().is_empty()
            || self.display_geometry.width_px == 0
            || self.display_geometry.height_px == 0
            || self.display_geometry.scale_milli == 0
            || self
                .component_revisions
                .iter()
                .any(|(name, revision)| name.trim().is_empty() || revision.trim().is_empty())
            || self.local_patch_hashes.iter().any(|(name, hash)| {
                name.trim().is_empty()
                    || hash.len() != 64
                    || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            || self.requested_stack_id != self.stack_id
            || self
                .runtime_execution
                .artifact_hashes
                .iter()
                .any(|(name, hash)| {
                    name.trim().is_empty()
                        || hash.len() != 64
                        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        {
            return false;
        }

        if self.outcome == QualificationOutcome::Passed && self.actual_stack_id != self.stack_id {
            return false;
        }
        if self.outcome == QualificationOutcome::Failed
            && (self.actual_stack_id.trim().is_empty()
                || self.level == QualificationLevel::GameplayQualified
                || self.stable)
        {
            return false;
        }
        if self.scope == QualificationScope::Build && self.level != QualificationLevel::Buildable {
            return false;
        }
        if self.level == QualificationLevel::GameplayQualified
            && (self.outcome != QualificationOutcome::Passed
                || self.scope != QualificationScope::Gameplay
                || !self.rendering_correct
                || !self.stable
                || !self.lifecycle.gameplay_scene_reached
                || !self.lifecycle.state_transition_observed
                || self.lifecycle.sustained_presentation_ms
                    < MIN_GAMEPLAY_SUSTAINED_PRESENTATION_MS
                || !self
                    .input
                    .stages
                    .contains(&InputStage::ApplicationStateChanged)
                || self.shutdown.result != EvidenceResult::Passed
                || self.disk_health.result != EvidenceResult::Passed)
        {
            return false;
        }
        if self.level == QualificationLevel::SmokeTested && self.scope == QualificationScope::Build
        {
            return false;
        }
        if let Some(metrics) = &self.metrics {
            let Some(comparability) = &self.metrics_comparability else {
                return false;
            };
            if self.outcome != QualificationOutcome::Passed
                || !self.rendering_correct
                || !self.stable
                || !matches!(
                    self.scope,
                    QualificationScope::SustainedSynthetic | QualificationScope::Gameplay
                )
                || comparability.scenario_id.trim().is_empty()
                || !comparability.resolution_quality_match
                || !comparability.cache_conditions_match
                || comparability.diagnostic_control
                || metrics.average_fps_milli == 0
            {
                return false;
            }
        }
        true
    }
}

/// Durable evidence store keyed by title, game build, and canonical resolved
/// configuration ID. The key is hashed into the filename so untrusted store or
/// title identifiers never become path components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualificationStore {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QualificationRecordSet {
    schema_version: u32,
    title_id: String,
    game_build: String,
    configuration_id: String,
    evidence: Vec<QualificationEvidence>,
}

impl QualificationStore {
    pub const APPLICATION_SUPPORT_DIRECTORY: &'static str = "qualifications";
    pub const DEVELOPMENT_DIRECTORY: &'static str = "build/qualification-store";

    /// Create a store rooted at an absolute application-owned directory.
    ///
    /// # Errors
    ///
    /// Returns an error for a relative root.
    pub fn new(root: PathBuf) -> Result<Self, QualificationStoreError> {
        if !root.is_absolute() {
            return Err(QualificationStoreError::RelativeRoot(root));
        }
        Ok(Self { root })
    }

    /// Create the app-owned qualification store below the already-resolved
    /// absolute Limen Application Support directory.
    ///
    /// # Errors
    ///
    /// Returns an error when the Application Support root is relative.
    pub fn for_application_support(
        application_support: PathBuf,
    ) -> Result<Self, QualificationStoreError> {
        if !application_support.is_absolute() {
            return Err(QualificationStoreError::RelativeRoot(application_support));
        }
        Self::new(application_support.join(Self::APPLICATION_SUPPORT_DIRECTORY))
    }

    /// Create the authoritative development/validation store below one
    /// absolute Limen checkout root.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkout root is relative.
    pub fn for_development_checkout(
        checkout_root: PathBuf,
    ) -> Result<Self, QualificationStoreError> {
        if !checkout_root.is_absolute() {
            return Err(QualificationStoreError::RelativeRoot(checkout_root));
        }
        Self::new(checkout_root.join(Self::DEVELOPMENT_DIRECTORY))
    }

    #[must_use]
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Atomically add or replace one evidence record for its exact key.
    ///
    /// Records with the same validation scope and timestamp are replaced;
    /// distinct gameplay/synthetic runs remain available for objective policy.
    ///
    /// # Errors
    ///
    /// Returns an error for inconsistent evidence or filesystem/JSON failures.
    pub fn save(&self, evidence: &QualificationEvidence) -> Result<(), QualificationStoreError> {
        if !evidence.is_self_consistent() {
            return Err(QualificationStoreError::InvalidEvidence);
        }
        fs::create_dir_all(&self.root)?;
        let path = self.path_for(
            &evidence.title_id,
            &evidence.game_build,
            &evidence.configuration_id,
        );
        let mut set = self.load_set(
            &evidence.title_id,
            &evidence.game_build,
            &evidence.configuration_id,
        )?;
        if let Some(existing) = set.evidence.iter_mut().find(|item| {
            item.scope == evidence.scope && item.recorded_at_utc == evidence.recorded_at_utc
        }) {
            *existing = evidence.clone();
        } else {
            set.evidence.push(evidence.clone());
        }
        set.evidence.sort_by(|left, right| {
            left.recorded_at_utc
                .cmp(&right.recorded_at_utc)
                .then(left.scope.cmp(&right.scope))
        });
        let bytes = serde_json::to_vec_pretty(&set)?;
        let mut temporary = NamedTempFile::new_in(&self.root)?;
        temporary.write_all(&bytes)?;
        temporary.write_all(b"\n")?;
        temporary.flush()?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Load all evidence for one exact title/build/configuration tuple.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed stored JSON or filesystem failures.
    pub fn load(
        &self,
        title_id: &str,
        game_build: &str,
        configuration_id: &str,
    ) -> Result<Vec<QualificationEvidence>, QualificationStoreError> {
        Ok(self
            .load_set(title_id, game_build, configuration_id)?
            .evidence)
    }

    fn load_set(
        &self,
        title_id: &str,
        game_build: &str,
        configuration_id: &str,
    ) -> Result<QualificationRecordSet, QualificationStoreError> {
        let path = self.path_for(title_id, game_build, configuration_id);
        let source = match fs::read(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(QualificationRecordSet {
                    schema_version: 1,
                    title_id: title_id.to_owned(),
                    game_build: game_build.to_owned(),
                    configuration_id: configuration_id.to_owned(),
                    evidence: Vec::new(),
                });
            }
            Err(error) => return Err(error.into()),
        };
        let set: QualificationRecordSet = serde_json::from_slice(&source)?;
        if set.schema_version != 1
            || set.title_id != title_id
            || set.game_build != game_build
            || set.configuration_id != configuration_id
            || set.evidence.iter().any(|item| {
                !item.is_self_consistent()
                    || item.title_id != title_id
                    || item.game_build != game_build
                    || item.configuration_id != configuration_id
            })
        {
            return Err(QualificationStoreError::MismatchedRecordSet(path));
        }
        Ok(set)
    }

    fn path_for(&self, title_id: &str, game_build: &str, configuration_id: &str) -> PathBuf {
        self.root.join(format!(
            "{}.json",
            qualification_key_digest(title_id, game_build, configuration_id)
        ))
    }
}

fn qualification_key_digest(title_id: &str, game_build: &str, configuration_id: &str) -> String {
    let mut hasher = Sha256::new();
    for field in [title_id, game_build, configuration_id] {
        hasher.update(field.len().to_le_bytes());
        hasher.update(field.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Error)]
pub enum QualificationStoreError {
    #[error("qualification-store root must be absolute: {0}")]
    RelativeRoot(PathBuf),
    #[error("qualification evidence is internally inconsistent")]
    InvalidEvidence,
    #[error("qualification record set does not match its requested key: {0}")]
    MismatchedRecordSet(PathBuf),
    #[error("qualification-store I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("qualification-store JSON failed: {0}")]
    Json(#[from] serde_json::Error),
}

/// Canonical material used to namespace mutable prefix state, caches,
/// measurements, and qualification evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedStackIdentity {
    pub schema_version: u32,
    pub stack_id: String,
    pub backend: GraphicsBackend,
    pub translator: ApiTranslator,
    pub transport: String,
    pub host_target: String,
    pub runtime_manifest_id: String,
    pub runtime_components: BTreeMap<String, RuntimeComponentIdentity>,
    pub backend_identity: BackendRuntimeIdentity,
    /// Host-only artifacts (for example MoltenVK/KosmicKrisp build locks and
    /// dylibs) supplied by the launcher after checksum verification.
    #[serde(default)]
    pub host_artifacts: BTreeMap<String, String>,
    #[serde(default)]
    pub options: BTreeMap<String, GraphicsOptionValue>,
    pub display_wsi_policy: String,
    pub cache_policy: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeComponentIdentity {
    pub version: String,
    pub source_repository: String,
    pub source_revision: String,
    pub patch_hashes: Vec<String>,
    pub artifact_hashes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendRuntimeIdentity {
    pub implementation_version: String,
    pub translators: Vec<ApiTranslator>,
    pub features: Vec<String>,
    pub artifact_hashes: Vec<String>,
}

impl ResolvedStackIdentity {
    /// Build canonical identity material from one stack and one validated
    /// runtime manifest. Host-only artifacts and launch policy remain explicit
    /// inputs because they are not guest runtime-manifest data.
    ///
    /// # Errors
    ///
    /// Returns an error when the runtime manifest is invalid, does not contain
    /// the stack's backend, or does not verify the stack's translator.
    pub fn from_manifest(
        stack: &GraphicsStack,
        manifest: &RuntimeManifest,
        host_artifacts: BTreeMap<String, String>,
        options: BTreeMap<String, GraphicsOptionValue>,
        display_wsi_policy: impl Into<String>,
        cache_policy: impl Into<String>,
    ) -> Result<Self, ConfigurationIdentityError> {
        manifest.validate()?;
        let backend = manifest
            .backends
            .get(&stack.backend)
            .ok_or(ConfigurationIdentityError::MissingBackend(stack.backend))?;
        if !backend.translators.contains(&stack.translator) {
            return Err(ConfigurationIdentityError::MissingTranslator {
                backend: stack.backend,
                translator: stack.translator,
            });
        }
        let runtime_components = manifest
            .components
            .iter()
            .map(|(name, component)| {
                (
                    name.clone(),
                    RuntimeComponentIdentity {
                        version: component.version.clone(),
                        source_repository: component.source_repository.clone(),
                        source_revision: component.source_revision.clone(),
                        patch_hashes: component
                            .patches
                            .iter()
                            .map(|patch| patch.sha256.clone())
                            .collect(),
                        artifact_hashes: component
                            .artifacts
                            .iter()
                            .map(|artifact| artifact.sha256.clone())
                            .collect(),
                    },
                )
            })
            .collect();
        Ok(Self {
            schema_version: 1,
            stack_id: stack.id.clone(),
            backend: stack.backend,
            translator: stack.translator,
            transport: stack.transport.clone(),
            host_target: stack.host_target.clone(),
            runtime_manifest_id: manifest.id.clone(),
            runtime_components,
            backend_identity: BackendRuntimeIdentity {
                implementation_version: backend.implementation_version.clone(),
                translators: backend.translators.clone(),
                features: backend.features.clone(),
                artifact_hashes: backend
                    .artifacts
                    .iter()
                    .map(|artifact| artifact.sha256.clone())
                    .collect(),
            },
            host_artifacts,
            options,
            display_wsi_policy: display_wsi_policy.into(),
            cache_policy: cache_policy.into(),
        })
    }

    /// Stable result identifier. The canonical JSON is deterministic because
    /// maps use `BTreeMap` and all ordered patch/artifact lists preserve the
    /// runtime manifest's declared order.
    ///
    /// # Errors
    ///
    /// Returns an error if the resolved identity cannot be serialized.
    pub fn result_id(&self) -> Result<String, ConfigurationIdentityError> {
        let bytes = serde_json::to_vec(self)?;
        Ok(format!("gfx-{:x}", Sha256::digest(bytes)))
    }
}

#[derive(Debug, Error)]
pub enum ConfigurationIdentityError {
    #[error(transparent)]
    Manifest(#[from] crate::ManifestError),
    #[error("runtime manifest does not contain backend {0}")]
    MissingBackend(GraphicsBackend),
    #[error("backend {backend} does not contain translator {translator}")]
    MissingTranslator {
        backend: GraphicsBackend,
        translator: ApiTranslator,
    },
    #[error("failed to serialize resolved graphics identity: {0}")]
    Serialize(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BackendInstall, GraphicsStackStatus, RuntimeArtifact, RuntimeComponent};
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn hash(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    fn manifest() -> RuntimeManifest {
        RuntimeManifest {
            schema_version: 1,
            id: "runtime-a".to_owned(),
            components: BTreeMap::from([
                (
                    "proton".to_owned(),
                    RuntimeComponent {
                        version: "11.0-2c".to_owned(),
                        source_repository: "https://github.com/ValveSoftware/Proton".to_owned(),
                        source_revision: "proton-a".to_owned(),
                        patches: Vec::new(),
                        artifacts: vec![RuntimeArtifact {
                            path: PathBuf::from("/runtime/proton"),
                            sha256: hash('1'),
                        }],
                    },
                ),
                (
                    "fex".to_owned(),
                    RuntimeComponent {
                        version: "2609".to_owned(),
                        source_repository: "https://github.com/FEX-Emu/FEX".to_owned(),
                        source_revision: "fex-a".to_owned(),
                        patches: Vec::new(),
                        artifacts: vec![RuntimeArtifact {
                            path: PathBuf::from("/runtime/fex"),
                            sha256: hash('2'),
                        }],
                    },
                ),
            ]),
            backends: BTreeMap::from([(
                GraphicsBackend::VenusMoltenVk,
                BackendInstall {
                    implementation_version: "venus-a".to_owned(),
                    translators: vec![ApiTranslator::Dxvk],
                    features: vec!["hardware-device".to_owned()],
                    artifacts: vec![RuntimeArtifact {
                        path: PathBuf::from("/runtime/vulkan.so"),
                        sha256: hash('3'),
                    }],
                },
            )]),
        }
    }

    fn stack() -> GraphicsStack {
        GraphicsStack {
            api_blockers: BTreeMap::new(),
            id: "dxvk-moltenvk".to_owned(),
            label: "DXVK / MoltenVK".to_owned(),
            description: "test".to_owned(),
            status: GraphicsStackStatus::Experimental,
            backend: GraphicsBackend::VenusMoltenVk,
            translator: ApiTranslator::Dxvk,
            translator_label: "DXVK".to_owned(),
            transport: "venus".to_owned(),
            transport_label: "Venus".to_owned(),
            host_target: "moltenvk".to_owned(),
            host_driver: "MoltenVK".to_owned(),
            graphics_profile: "dxvk-moltenvk".to_owned(),
            host_vulkan_lane: "moltenvk".to_owned(),
            launcher_contract: "proton-v1".to_owned(),
            launchable: true,
            unavailable_reason: None,
            requirements: crate::GraphicsStackRequirements::default(),
            options: Vec::new(),
        }
    }

    #[test]
    fn disk_health_accepts_the_python_verdict_record() {
        // Shape written by tools/qualification_evidence.py::fsck_evidence.
        let evidence: DiskHealthEvidence = serde_json::from_str(
            r#"{"result":"passed","checked_read_only":true,"repair_required":false,
                "disk_verdict":{"contract_version":1,"clean":true,"raw_exit_status":0},
                "diagnostic_reasons":[]}"#,
        )
        .unwrap();
        assert_eq!(evidence.result, EvidenceResult::Passed);
        assert_eq!(evidence.disk_verdict.unwrap()["clean"], true);
        assert!(
            serde_json::from_str::<DiskHealthEvidence>(
                r#"{"checked_read_only":true,"repair_required":false,"surprise":1}"#
            )
            .is_err()
        );
    }

    #[test]
    fn component_change_invalidates_result_identity() {
        let first = ResolvedStackIdentity::from_manifest(
            &stack(),
            &manifest(),
            BTreeMap::new(),
            BTreeMap::new(),
            "windowed-v1",
            "cold",
        )
        .unwrap();
        let mut changed_manifest = manifest();
        changed_manifest
            .components
            .get_mut("fex")
            .unwrap()
            .source_revision = "fex-b".to_owned();
        let second = ResolvedStackIdentity::from_manifest(
            &stack(),
            &changed_manifest,
            BTreeMap::new(),
            BTreeMap::new(),
            "windowed-v1",
            "cold",
        )
        .unwrap();
        assert_ne!(first.result_id().unwrap(), second.result_id().unwrap());
    }

    #[test]
    fn synthetic_run_cannot_claim_gameplay_qualification() {
        let evidence = QualificationEvidence {
            schema_version: 1,
            title_id: "game".to_owned(),
            game_build: "1".to_owned(),
            api: GraphicsApiFamily::D3d11,
            main_bitness: ProcessBitness::X86_64,
            helper_bitness: BTreeSet::new(),
            installer_bitness: BTreeSet::new(),
            stack_id: "dxvk-moltenvk".to_owned(),
            configuration_id: "gfx-a".to_owned(),
            requested_stack_id: "dxvk-moltenvk".to_owned(),
            actual_stack_id: "dxvk-moltenvk".to_owned(),
            runtime_manifest_id: "runtime-a".to_owned(),
            guest_capability_report_sha256: hash('4'),
            component_revisions: BTreeMap::from([("mesa".to_owned(), "mesa-a".to_owned())]),
            local_patch_hashes: BTreeMap::new(),
            display_geometry: DisplayGeometry {
                width_px: 1920,
                height_px: 1080,
                scale_milli: 1000,
                fullscreen: false,
            },
            frame_pacing_policy: "uncapped".to_owned(),
            cache_state: QualificationCacheState {
                prefix: "isolated".to_owned(),
                shader: "cold".to_owned(),
                jit: "cold".to_owned(),
            },
            outcome: QualificationOutcome::Passed,
            level: QualificationLevel::GameplayQualified,
            scope: QualificationScope::SustainedSynthetic,
            recorded_at_utc: "2026-09-21T00:00:00Z".to_owned(),
            rendering_correct: true,
            stable: true,
            quality_profile: Some("medium".to_owned()),
            compatibility: BTreeSet::new(),
            workarounds: Vec::new(),
            runtime_execution: RuntimeExecutionEvidence::default(),
            lifecycle: LifecycleEvidence::default(),
            input: InputEvidence::default(),
            resize: ResizeEvidence::default(),
            shutdown: ShutdownEvidence::default(),
            disk_health: DiskHealthEvidence::default(),
            metrics_comparability: None,
            metrics: None,
        };
        assert!(!evidence.is_self_consistent());
    }

    #[test]
    fn gameplay_qualification_requires_meaningful_sustained_interval() {
        let mut evidence = valid_evidence();
        evidence.lifecycle.sustained_presentation_ms = MIN_GAMEPLAY_SUSTAINED_PRESENTATION_MS - 1;
        assert!(!evidence.is_self_consistent());

        evidence.lifecycle.sustained_presentation_ms = MIN_GAMEPLAY_SUSTAINED_PRESENTATION_MS;
        assert!(evidence.is_self_consistent());
    }

    #[test]
    fn qualification_store_isolates_build_and_configuration_keys() {
        let temporary = tempdir().unwrap();
        let store = QualificationStore::new(temporary.path().to_path_buf()).unwrap();
        let mut evidence = valid_evidence();
        store.save(&evidence).unwrap();
        assert_eq!(
            store.load("game", "build-1", "gfx-a").unwrap(),
            vec![evidence.clone()]
        );
        assert!(store.load("game", "build-2", "gfx-a").unwrap().is_empty());
        assert!(store.load("game", "build-1", "gfx-b").unwrap().is_empty());

        evidence.scope = QualificationScope::SustainedSynthetic;
        evidence.level = QualificationLevel::SmokeTested;
        evidence.recorded_at_utc = "2026-09-21T01:00:00Z".to_owned();
        evidence.metrics = Some(PerformanceMetrics {
            average_fps_milli: 60_000,
            one_percent_low_fps_milli: 55_000,
            p95_frame_time_us: 18_000,
            input_latency_us: 25_000,
            peak_memory_mib: 2_048,
            energy_millijoules_per_minute: 100_000,
        });
        evidence.metrics_comparability = Some(MetricsComparability {
            scenario_id: "fixed-scene".to_owned(),
            resolution_quality_match: true,
            cache_conditions_match: true,
            diagnostic_control: false,
        });
        store.save(&evidence).unwrap();
        assert_eq!(store.load("game", "build-1", "gfx-a").unwrap().len(), 2);
    }

    #[test]
    fn qualification_store_rejects_relative_root_and_inconsistent_evidence() {
        assert!(matches!(
            QualificationStore::new(PathBuf::from("relative")),
            Err(QualificationStoreError::RelativeRoot(_))
        ));
        let temporary = tempdir().unwrap();
        let store = QualificationStore::new(temporary.path().to_path_buf()).unwrap();
        let mut evidence = valid_evidence();
        evidence.actual_stack_id = "other".to_owned();
        assert!(matches!(
            store.save(&evidence),
            Err(QualificationStoreError::InvalidEvidence)
        ));
    }

    #[test]
    fn application_support_root_is_owned_and_safe() {
        assert!(matches!(
            QualificationStore::for_application_support(PathBuf::from("relative")),
            Err(QualificationStoreError::RelativeRoot(_))
        ));
        let temporary = tempdir().unwrap();
        let application_support = temporary.path().join("Application Support/Limen");
        let store =
            QualificationStore::for_application_support(application_support.clone()).unwrap();
        let evidence = valid_evidence();
        store.save(&evidence).unwrap();
        let root = application_support.join(QualificationStore::APPLICATION_SUPPORT_DIRECTORY);
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
    }

    #[test]
    fn development_root_is_authoritative_and_title_never_becomes_a_path() {
        assert!(matches!(
            QualificationStore::for_development_checkout(PathBuf::from("relative")),
            Err(QualificationStoreError::RelativeRoot(_))
        ));
        let temporary = tempdir().unwrap();
        let checkout = temporary.path().join("limen");
        std::fs::create_dir_all(&checkout).unwrap();
        let store = QualificationStore::for_development_checkout(checkout.clone()).unwrap();
        assert_eq!(
            store.root(),
            checkout.join(QualificationStore::DEVELOPMENT_DIRECTORY)
        );

        let mut evidence = valid_evidence();
        evidence.title_id = "../../not-a-path/ksl".to_owned();
        store.save(&evidence).unwrap();
        let entries = std::fs::read_dir(store.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        assert!(
            std::path::Path::new(&entries[0])
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        );
        assert!(!entries[0].contains("ksl"));
        assert!(!temporary.path().join("not-a-path").exists());
    }

    #[test]
    fn failed_requested_actual_mismatch_is_retained_but_cannot_qualify() {
        let temporary = tempdir().unwrap();
        let store = QualificationStore::new(temporary.path().to_path_buf()).unwrap();
        let mut evidence = valid_evidence();
        evidence.actual_stack_id = "fallback-stack".to_owned();
        evidence.outcome = QualificationOutcome::Failed;
        evidence.level = QualificationLevel::SmokeTested;
        evidence.stable = false;
        assert!(evidence.is_self_consistent());
        store.save(&evidence).unwrap();
        assert_eq!(
            store.load("game", "build-1", "gfx-a").unwrap(),
            vec![evidence]
        );
    }

    #[test]
    fn window_evidence_cannot_be_promoted_to_gameplay() {
        let mut evidence = valid_evidence();
        evidence.scope = QualificationScope::WindowSmoke;
        evidence.level = QualificationLevel::GameplayQualified;
        assert!(!evidence.is_self_consistent());
    }

    #[test]
    fn failing_run_remains_alongside_a_later_success() {
        let temporary = tempdir().unwrap();
        let store = QualificationStore::new(temporary.path().to_path_buf()).unwrap();
        let success = valid_evidence();
        let mut failure = success.clone();
        failure.recorded_at_utc = "2026-09-21T00:30:00Z".to_owned();
        failure.outcome = QualificationOutcome::Failed;
        failure.level = QualificationLevel::SmokeTested;
        failure.rendering_correct = false;
        failure.stable = false;
        store.save(&failure).unwrap();
        store.save(&success).unwrap();
        let loaded = store.load("game", "build-1", "gfx-a").unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(
            loaded
                .iter()
                .any(|item| item.outcome == QualificationOutcome::Failed)
        );
        assert!(
            loaded
                .iter()
                .any(|item| item.outcome == QualificationOutcome::Passed)
        );
    }

    #[test]
    fn qualification_record_round_trip_preserves_typed_runtime_and_input_evidence() {
        let temporary = tempdir().unwrap();
        let store = QualificationStore::new(temporary.path().to_path_buf()).unwrap();
        let mut evidence = valid_evidence();
        evidence.runtime_execution = RuntimeExecutionEvidence {
            proton_identity: Some("proton-11.0-2c".to_owned()),
            wine_identity: Some("aarch64-wine".to_owned()),
            fex_identity: Some("fex-2607".to_owned()),
            fex_effective_mode: Some("software".to_owned()),
            artifact_hashes: BTreeMap::from([("d3d11.dll".to_owned(), hash('8'))]),
        };
        evidence.input.actions_attempted = 4;
        evidence.input.actions_completed = 4;
        evidence.input.stages.extend([
            InputStage::HostEventGenerated,
            InputStage::AppKitAccepted,
            InputStage::LimenTranslated,
            InputStage::VirtioInputQueued,
            InputStage::GuestConsumed,
            InputStage::ApplicationStateChanged,
        ]);
        store.save(&evidence).unwrap();
        assert_eq!(
            store.load("game", "build-1", "gfx-a").unwrap(),
            vec![evidence]
        );
    }

    fn valid_evidence() -> QualificationEvidence {
        QualificationEvidence {
            schema_version: 1,
            title_id: "game".to_owned(),
            game_build: "build-1".to_owned(),
            api: GraphicsApiFamily::D3d11,
            main_bitness: ProcessBitness::X86_64,
            helper_bitness: BTreeSet::new(),
            installer_bitness: BTreeSet::new(),
            stack_id: "dxvk-moltenvk".to_owned(),
            configuration_id: "gfx-a".to_owned(),
            requested_stack_id: "dxvk-moltenvk".to_owned(),
            actual_stack_id: "dxvk-moltenvk".to_owned(),
            runtime_manifest_id: "runtime-a".to_owned(),
            guest_capability_report_sha256: hash('4'),
            component_revisions: BTreeMap::from([("mesa".to_owned(), "mesa-a".to_owned())]),
            local_patch_hashes: BTreeMap::new(),
            display_geometry: DisplayGeometry {
                width_px: 1920,
                height_px: 1080,
                scale_milli: 1000,
                fullscreen: false,
            },
            frame_pacing_policy: "uncapped".to_owned(),
            cache_state: QualificationCacheState {
                prefix: "isolated".to_owned(),
                shader: "cold".to_owned(),
                jit: "cold".to_owned(),
            },
            outcome: QualificationOutcome::Passed,
            level: QualificationLevel::GameplayQualified,
            scope: QualificationScope::Gameplay,
            recorded_at_utc: "2026-09-21T00:00:00Z".to_owned(),
            rendering_correct: true,
            stable: true,
            quality_profile: Some("medium".to_owned()),
            compatibility: BTreeSet::from([CompatibilityFacet::Rendering]),
            workarounds: Vec::new(),
            runtime_execution: RuntimeExecutionEvidence::default(),
            lifecycle: LifecycleEvidence {
                process_started: true,
                window_mapped: true,
                configuration_completed: true,
                gameplay_scene_reached: true,
                state_transition_observed: true,
                sustained_presentation_ms: 90_000,
                controlled_exit: true,
                restart_completed: true,
            },
            input: InputEvidence {
                stages: BTreeSet::from([InputStage::ApplicationStateChanged]),
                actions_attempted: 1,
                actions_completed: 1,
                diagnostic_direct_injection: false,
            },
            resize: ResizeEvidence::default(),
            shutdown: ShutdownEvidence {
                result: EvidenceResult::Passed,
                guest_powered_off: true,
                runtime_root_readonly: true,
            },
            disk_health: DiskHealthEvidence {
                result: EvidenceResult::Passed,
                checked_read_only: true,
                repair_required: false,
                ..DiskHealthEvidence::default()
            },
            metrics_comparability: None,
            metrics: None,
        }
    }
}
