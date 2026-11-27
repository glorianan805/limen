//! Stable data and policy for the Limen runtime.
//!
//! This crate intentionally has no VM, renderer, Steam, or macOS UI dependency.
//! It is the contract between probes, per-game profiles, launchers, and reports.

mod app_state;
pub mod beneath;
pub mod bounded;
mod capabilities;
mod catalogue;
mod disk_space;
mod display_telemetry;
pub mod guest_network;
mod launch;
mod manifest;
mod manifest_signature;
mod measurement;
mod preferences;
mod profile;
mod qualification;
mod selection;
mod shader_activity;
pub mod shader_package;
mod steam_library;
pub mod updates;

pub use shader_activity::{
    CompileCounts, CompilerPath, CompilerReason, PIPELINE_EVENT_PREFIX, PipelineEvent,
    PipelineFutureEvent, PipelineFuturePhase, PipelineUse, PipelineWaitCounts, PipelineWaitReason,
    RENDERER_ACTIVITY_PREFIX, RendererActivity, RendererActivityKind, ShaderCompileEvent,
};

pub use app_state::{
    CLEAN_GUEST_POWEROFF_MARKER, DISK_OPENING_MARKER, FailureStage,
    GRAPHICS_CONTEXT_FAILURE_PREFIX, GRAPHICS_FAILURE_PREFIX, GUEST_FAILURE_PREFIX,
    GraphicsContextFailure, GraphicsSessionFailure, GuestSessionFailure, LifecycleError,
    VmLifecycle, VmLifecycleEvent, VmLifecycleState,
};
pub use capabilities::{
    BackendCapabilities, FexCapabilities, GuestCapabilities, RuntimeCapabilities,
    VulkanCapabilities, VulkanVersion,
};
pub use catalogue::{
    ArtifactManifestDefinition, CatalogueError, CompilationDefaults, GraphicsCatalogue,
    GraphicsCatalogueReport, GraphicsOption, GraphicsStack, GraphicsStackAvailability,
    GraphicsStackRequirements, GraphicsStackStatus, HostVulkanLaneDefinition,
    PipelineGuestCreation, PresentationPolicy, ShaderCompiler,
};
pub use disk_space::{
    DISK_SPACE_PREFIX, DISK_SPACE_RESERVE_BYTES, DISK_SPACE_RETRY_BYTES, DISK_SPACE_WARNING_BYTES,
    DiskSpaceReport,
};
pub use display_telemetry::{DisplayTelemetry, GuestDisplayReport};
pub use launch::{ControlMode, DirectBootRequest};
pub use manifest::{
    BackendInstall, ManifestError, RuntimeArtifact, RuntimeComponent, RuntimeManifest, RuntimePatch,
};
pub use manifest_signature::{
    ManifestSignatureError, RuntimeManifestSignature, SIGNATURE_SCHEMA_VERSION,
    decode_manifest_public_key, encode_manifest_public_key,
};
pub use measurement::{
    CacheState, MeasurementError, MeasurementRun, MeasurementSummary, ResourceSample, RunFailure,
};
pub use preferences::CONTROL_SHARE;
pub use preferences::{
    AUTOMATIC_GRAPHICS_MEMORY, AppPreferences, BackgroundShaderMode, ClipboardSharing,
    ColdDrawMode, ColdDrawPolicy, DEFAULT_DISK_GIB, DEPENDENCIES_SHARE, DesktopProfile,
    DisplayPointSize, DisplayPreferences, FexCachePolicy, GAME_LOGS_SHARE, GameLogs,
    GraphicsOptionValue, GraphicsPreferences, MAX_DISK_GIB, MAX_GRAPHICS_MEMORY_MIB,
    MAX_SHARED_FOLDERS, MIN_DISK_GIB, MIN_GRAPHICS_MEMORY_MIB, PREPARED_SHADERS_SHARE,
    PreferencesError, PreferencesStore, ResizePolicy, ResolvedGraphicsPolicy,
    ResolvedGraphicsPreferences, RetinaScale, SETTINGS_SHARE, SHARED_FOLDERS_GUEST_ROOT,
    SHARED_FOLDERS_TAG, SelectionObjective, SharedFolder, SharedFolderStorageLimits,
    TitleGraphicsOverrides, TitlePreferences, TitleSelectionPreferences, VmPreferences,
    is_reserved_share_name, resolve_graphics_policy_for_api, resolve_graphics_preferences,
    resolve_graphics_preferences_for_api, resolve_session_host_vulkan_lane,
};
pub use profile::{
    ApiTranslator, BackendCandidate, BackendRequirements, CandidateStatus, GameIdentity,
    GameProfile, GraphicsBackend, LaunchConfiguration, ProfileError, RuntimeConfiguration,
    ValidationPlan,
};
pub use qualification::{
    BackendRuntimeIdentity, CompatibilityFacet, ConfigurationIdentityError, DiskHealthEvidence,
    DisplayGeometry, EvidenceResult, GraphicsApiFamily, InputEvidence, InputStage,
    LifecycleEvidence, MetricsComparability, PerformanceMetrics, ProcessBitness,
    QualificationCacheState, QualificationEvidence, QualificationLevel, QualificationOutcome,
    QualificationScope, QualificationStore, QualificationStoreError, ResizeEvidence,
    ResolvedStackIdentity, RuntimeComponentIdentity, RuntimeExecutionEvidence, ShutdownEvidence,
};
pub use selection::{
    CandidateDecision, GraphicsResolutionReport, GraphicsSelectionRequest, ResolvedGraphicsStack,
    SelectionReport, StackSelectionDecision, resolve_graphics_stack,
    resolve_graphics_stack_from_store, select_backend,
};
pub use steam_library::{
    AppInstallationState, STEAM_LIBRARY_REPORT_SCHEMA_VERSION, SteamClientEvidence,
    SteamInstalledTitle, SteamLibraryReport,
};
