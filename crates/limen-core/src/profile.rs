use crate::VulkanVersion;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsBackend {
    NeptuneDxmt,
    VenusMoltenVk,
    #[serde(rename = "venus-kosmickrisp")]
    VenusKosmicKrisp,
    VirglAngle,
    VirglCgl,
    ZinkVenusMoltenVk,
    #[serde(rename = "zink-venus-kosmickrisp")]
    ZinkVenusKosmicKrisp,
    #[serde(rename = "llvmpipe")]
    LlvmPipe,
    #[serde(rename = "lavapipe")]
    Lavapipe,
}

impl std::fmt::Display for GraphicsBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeptuneDxmt => formatter.write_str("neptune-dxmt"),
            Self::VenusMoltenVk => formatter.write_str("venus-molten-vk"),
            Self::VenusKosmicKrisp => formatter.write_str("venus-kosmickrisp"),
            Self::VirglAngle => formatter.write_str("virgl-angle"),
            Self::VirglCgl => formatter.write_str("virgl-cgl"),
            Self::ZinkVenusMoltenVk => formatter.write_str("zink-venus-molten-vk"),
            Self::ZinkVenusKosmicKrisp => formatter.write_str("zink-venus-kosmickrisp"),
            Self::LlvmPipe => formatter.write_str("llvmpipe"),
            Self::Lavapipe => formatter.write_str("lavapipe"),
        }
    }
}

/// The application-facing API implementation layered over a backend path.
///
/// It is separate from [`GraphicsBackend`] because the same transport/host
/// path can be measured with DXVK, VKD3D-Proton, `WineD3D`, native Vulkan, or a
/// native OpenGL workload. `None` preserves older profiles which did not yet
/// record the translator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiTranslator {
    Dxmt,
    Dxvk,
    #[serde(rename = "vkd3d-proton")]
    Vkd3dProton,
    #[serde(rename = "wine-vkd3d")]
    WineVkd3d,
    #[serde(rename = "wined3d")]
    WineD3d,
    NativeVulkan,
    #[serde(rename = "native-opengl")]
    NativeOpenGl,
}

impl std::fmt::Display for ApiTranslator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dxmt => formatter.write_str("dxmt"),
            Self::Dxvk => formatter.write_str("dxvk"),
            Self::Vkd3dProton => formatter.write_str("vkd3d-proton"),
            Self::WineVkd3d => formatter.write_str("wine-vkd3d"),
            Self::WineD3d => formatter.write_str("wined3d"),
            Self::NativeVulkan => formatter.write_str("native-vulkan"),
            Self::NativeOpenGl => formatter.write_str("native-opengl"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameProfile {
    pub schema_version: u32,
    pub id: String,
    pub game: GameIdentity,
    pub runtime: RuntimeConfiguration,
    pub graphics: Vec<BackendCandidate>,
    #[serde(default)]
    pub launch: LaunchConfiguration,
    pub validation: ValidationPlan,
}

impl GameProfile {
    /// Parses and validates a game profile encoded as TOML.
    ///
    /// # Errors
    ///
    /// Returns an error when the input is invalid TOML or violates a profile
    /// invariant.
    pub fn from_toml(source: &str) -> Result<Self, ProfileError> {
        let profile: Self = toml::from_str(source)?;
        profile.validate()?;
        Ok(profile)
    }

    /// Checks invariants that serde cannot express in the data shape.
    ///
    /// # Errors
    ///
    /// Returns the first profile invariant that is not satisfied.
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema_version != 1 {
            return Err(ProfileError::UnsupportedSchema(self.schema_version));
        }
        if self.id.trim().is_empty() {
            return Err(ProfileError::EmptyId);
        }
        if self.graphics.is_empty() {
            return Err(ProfileError::NoGraphicsCandidates);
        }

        let mut seen = BTreeSet::new();
        for candidate in &self.graphics {
            if !seen.insert(candidate.backend) {
                return Err(ProfileError::DuplicateBackend(candidate.backend));
            }
        }
        if self.validation.scenario.trim().is_empty() {
            return Err(ProfileError::EmptyValidationScenario);
        }
        if self.validation.duration_seconds == 0 {
            return Err(ProfileError::ZeroValidationDuration);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameIdentity {
    pub name: String,
    pub store: String,
    #[serde(default)]
    pub app_id: Option<String>,
    pub executable: String,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfiguration {
    pub bundle: String,
    pub proton: String,
    pub fex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendCandidate {
    pub backend: GraphicsBackend,
    pub status: CandidateStatus,
    /// The API implementation expected to use this backend, when known.
    #[serde(default)]
    pub translator: Option<ApiTranslator>,
    #[serde(default)]
    pub requirements: BackendRequirements,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CandidateStatus {
    Supported,
    Testing,
    Experimental,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendRequirements {
    #[serde(default)]
    pub minimum_vulkan_api: Option<VulkanVersion>,
    #[serde(default)]
    pub vulkan_features: Vec<String>,
    #[serde(default)]
    pub vulkan_extensions: Vec<String>,
    /// Boolean Vulkan property predicates that must be reported true.
    #[serde(default)]
    pub vulkan_properties: Vec<String>,
    /// Minimum guest-visible numeric Vulkan limits, using Vulkan Profiles
    /// names. A candidate is rejected when a required limit is absent or is
    /// lower than the title's declared requirement.
    #[serde(default)]
    pub minimum_vulkan_limits: BTreeMap<String, u64>,
    #[serde(default)]
    pub backend_features: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchConfiguration {
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationPlan {
    pub scenario: String,
    pub duration_seconds: u32,
    pub resolution: String,
    pub settings: String,
}

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("invalid profile TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("profile schema {0} is unsupported; expected 1")]
    UnsupportedSchema(u32),
    #[error("profile id cannot be empty")]
    EmptyId,
    #[error("profile must contain at least one graphics candidate")]
    NoGraphicsCandidates,
    #[error("graphics backend {0} appears more than once")]
    DuplicateBackend(GraphicsBackend),
    #[error("validation scenario cannot be empty")]
    EmptyValidationScenario,
    #[error("validation duration must be greater than zero")]
    ZeroValidationDuration,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_two_backend_profile_still_deserializes() {
        let source = r#"
            schema_version = 1
            id = "old-profile"

            [game]
            name = "Old Game"
            store = "test"
            executable = "game.exe"

            [runtime]
            bundle = "old-bundle"
            proton = "old-proton"
            fex = "old-fex"

            [[graphics]]
            backend = "neptune-dxmt"
            status = "testing"

            [[graphics]]
            backend = "venus-molten-vk"
            status = "supported"

            [validation]
            scenario = "menu"
            duration_seconds = 60
            resolution = "1280x720"
            settings = "default"
        "#;

        let profile = GameProfile::from_toml(source).unwrap();
        assert_eq!(profile.graphics.len(), 2);
        assert_eq!(profile.graphics[0].translator, None);
        assert_eq!(profile.graphics[1].backend, GraphicsBackend::VenusMoltenVk);
    }

    #[test]
    fn planned_lanes_and_translator_have_stable_toml_names() {
        let source = r#"
            schema_version = 1
            id = "planned-profile"

            [game]
            name = "Future Game"
            store = "test"
            executable = "game.exe"

            [runtime]
            bundle = "future-bundle"
            proton = "future-proton"
            fex = "future-fex"

            [[graphics]]
            backend = "venus-kosmickrisp"
            translator = "dxvk"
            status = "experimental"

            [[graphics]]
            backend = "zink-venus-kosmickrisp"
            translator = "native-opengl"
            status = "experimental"

            [[graphics]]
            backend = "llvmpipe"
            translator = "wined3d"
            status = "testing"

            [[graphics]]
            backend = "lavapipe"
            translator = "native-vulkan"
            status = "testing"

            [validation]
            scenario = "menu"
            duration_seconds = 60
            resolution = "1280x720"
            settings = "default"
        "#;

        let profile = GameProfile::from_toml(source).unwrap();
        assert_eq!(
            profile.graphics[0].backend,
            GraphicsBackend::VenusKosmicKrisp
        );
        assert_eq!(
            profile.graphics[1].backend,
            GraphicsBackend::ZinkVenusKosmicKrisp
        );
        assert_eq!(profile.graphics[2].translator, Some(ApiTranslator::WineD3d));
        assert_eq!(
            profile.graphics[3].translator,
            Some(ApiTranslator::NativeVulkan)
        );
    }

    #[test]
    fn profile_accepts_named_numeric_vulkan_limit_requirements() {
        let source = r#"
            schema_version = 1
            id = "limit-profile"

            [game]
            name = "Limit Game"
            store = "test"
            executable = "game.exe"

            [runtime]
            bundle = "test-bundle"
            proton = "test-proton"
            fex = "test-fex"

            [[graphics]]
            backend = "venus-molten-vk"
            translator = "vkd3d-proton"
            status = "experimental"

            [graphics.requirements.minimum_vulkan_limits]
            maxPerStageDescriptorSamplers = 128
            maxDescriptorSetStorageBuffers = 32

            [validation]
            scenario = "device creation"
            duration_seconds = 1
            resolution = "1280x720"
            settings = "default"
        "#;

        let profile = GameProfile::from_toml(source).unwrap();
        assert_eq!(
            profile.graphics[0]
                .requirements
                .minimum_vulkan_limits
                .get("maxPerStageDescriptorSamplers"),
            Some(&128)
        );
    }
}
