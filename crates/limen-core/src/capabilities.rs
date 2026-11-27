use crate::{ApiTranslator, GraphicsBackend};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::BTreeMap, fmt, str::FromStr};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCapabilities {
    pub schema_version: u32,
    #[serde(default)]
    pub runtime_bundle: Option<String>,
    #[serde(default)]
    pub guest: Option<GuestCapabilities>,
    #[serde(default)]
    pub backends: BTreeMap<GraphicsBackend, BackendCapabilities>,
}

impl RuntimeCapabilities {
    /// Parses a capability probe encoded as TOML.
    ///
    /// # Errors
    ///
    /// Returns an error when the input is not valid TOML or does not match the
    /// capability schema.
    pub fn from_toml(source: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(source)
    }

    /// Return the bounded subset needed to decide whether a named graphics
    /// stack is selectable in the native application.
    ///
    /// Catalogue eligibility depends on the guest-visible Vulkan API version,
    /// feature bits, extensions, limits, and backend feature tags. Those fields
    /// are therefore control data, not optional diagnostics. Human-readable
    /// Backend rejection diagnostics are capped, so the picker can explain a
    /// failed probe without retaining an unbounded transcript.
    #[must_use]
    pub fn selection_projection(&self) -> Self {
        Self {
            schema_version: self.schema_version,
            runtime_bundle: self.runtime_bundle.clone(),
            guest: self.guest.as_ref().map(|guest| GuestCapabilities {
                architecture: guest.architecture.clone(),
                kernel_release: guest.kernel_release.clone(),
                ntsync_available: guest.ntsync_available,
                fex: guest.fex.as_ref().map(|fex| FexCapabilities {
                    version: fex.version.clone(),
                    gpr_tso_strategy: fex.gpr_tso_strategy.clone(),
                    diagnostics: Vec::new(),
                }),
                diagnostics: Vec::new(),
            }),
            backends: self
                .backends
                .iter()
                .map(|(backend, capabilities)| {
                    (
                        *backend,
                        BackendCapabilities {
                            available: capabilities.available,
                            implementation_version: capabilities.implementation_version.clone(),
                            translators: capabilities.translators.clone(),
                            vulkan: capabilities.vulkan.clone(),
                            features: capabilities.features.clone(),
                            diagnostics: capabilities
                                .diagnostics
                                .iter()
                                .take(8)
                                .map(|line| line.chars().take(512).collect())
                                .collect(),
                        },
                    )
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendCapabilities {
    pub available: bool,
    #[serde(default)]
    pub implementation_version: Option<String>,
    /// API translators that the exact probed runtime verified for this path.
    /// A missing/empty list is not permission to assume a translator works.
    #[serde(default)]
    pub translators: Vec<ApiTranslator>,
    #[serde(default)]
    pub vulkan: Option<VulkanCapabilities>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestCapabilities {
    pub architecture: String,
    pub kernel_release: String,
    pub ntsync_available: bool,
    /// Standalone Linux FEX capabilities reported by `FEXGetConfig`.
    ///
    /// Proton's ARM64EC/WoW64 FEX is separately pinned and validated; this
    /// field must not be used to infer that translated Wine process's mode.
    #[serde(default)]
    pub fex: Option<FexCapabilities>,
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FexCapabilities {
    pub version: String,
    #[serde(default)]
    pub gpr_tso_strategy: Option<String>,
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VulkanCapabilities {
    pub api_version: VulkanVersion,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    #[serde(default)]
    pub driver_name: Option<String>,
    #[serde(default)]
    pub driver_info: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Boolean Vulkan property predicates reported as true by Vulkan Profiles.
    /// These are distinct from feature bits (for example
    /// `transformFeedbackQueries` or `robustBufferAccessUpdateAfterBind`).
    #[serde(default)]
    pub properties: Vec<String>,
    /// Numeric device limits reported by the guest's Vulkan implementation.
    ///
    /// The keys use the Vulkan Profiles spelling (for example,
    /// `maxPerStageDescriptorSamplers`).  We deliberately retain only numeric
    /// limits here: profile requirements compare lower bounds, while boolean,
    /// bitmask, and array properties remain feature or workload checks.
    #[serde(default)]
    pub limits: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VulkanVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl VulkanVersion {
    #[must_use]
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for VulkanVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VulkanVersionError {
    #[error("expected a Vulkan version like 1.3 or 1.3.280")]
    InvalidShape,
    #[error("Vulkan version components must be unsigned 16-bit integers")]
    InvalidNumber,
}

impl FromStr for VulkanVersion {
    type Err = VulkanVersionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let components = value.split('.').collect::<Vec<_>>();
        if !(2..=3).contains(&components.len()) {
            return Err(VulkanVersionError::InvalidShape);
        }

        let major = components[0]
            .parse()
            .map_err(|_| VulkanVersionError::InvalidNumber)?;
        let minor = components[1]
            .parse()
            .map_err(|_| VulkanVersionError::InvalidNumber)?;
        let patch = components
            .get(2)
            .map_or(Ok(0), |component| component.parse())
            .map_err(|_| VulkanVersionError::InvalidNumber)?;

        Ok(Self::new(major, minor, patch))
    }
}

impl Serialize for VulkanVersion {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for VulkanVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vulkan_versions_compare_numerically() {
        let older: VulkanVersion = "1.3.280".parse().unwrap();
        let newer: VulkanVersion = "1.4".parse().unwrap();
        assert!(newer > older);
        assert_eq!(newer.to_string(), "1.4.0");
    }

    #[test]
    fn example_marks_unintegrated_lanes_unavailable() {
        let capabilities =
            RuntimeCapabilities::from_toml(include_str!("../../../examples/capabilities.toml"))
                .unwrap();
        for backend in [
            GraphicsBackend::VenusKosmicKrisp,
            GraphicsBackend::VirglAngle,
            GraphicsBackend::ZinkVenusMoltenVk,
            GraphicsBackend::ZinkVenusKosmicKrisp,
            GraphicsBackend::LlvmPipe,
            GraphicsBackend::Lavapipe,
        ] {
            assert!(!capabilities.backends.get(&backend).unwrap().available);
        }
    }

    #[test]
    fn selection_projection_retains_every_catalogue_eligibility_input() {
        let capabilities =
            RuntimeCapabilities::from_toml(include_str!("../../../examples/capabilities.toml"))
                .unwrap();
        let projection = capabilities.selection_projection();
        assert_eq!(projection.runtime_bundle, capabilities.runtime_bundle);
        for (backend, original) in &capabilities.backends {
            let selected = &projection.backends[backend];
            assert_eq!(selected.available, original.available);
            assert_eq!(selected.translators, original.translators);
            assert_eq!(selected.vulkan, original.vulkan);
            assert_eq!(selected.features, original.features);
            assert!(selected.diagnostics.len() <= 8);
        }
    }
}
