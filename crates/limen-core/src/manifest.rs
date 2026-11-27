use crate::{ApiTranslator, GraphicsBackend};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use thiserror::Error;

/// Describes one reproducible set of guest and host runtime components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeManifest {
    pub schema_version: u32,
    pub id: String,
    #[serde(default)]
    pub components: BTreeMap<String, RuntimeComponent>,
    #[serde(default)]
    pub backends: BTreeMap<GraphicsBackend, BackendInstall>,
}

impl RuntimeManifest {
    /// Parses and validates a runtime manifest encoded as TOML.
    ///
    /// # Errors
    ///
    /// Returns an error when the document is invalid TOML or violates a
    /// manifest invariant.
    pub fn from_toml(source: &str) -> Result<Self, ManifestError> {
        let manifest: Self = toml::from_str(source)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks invariants not represented by the serialized data shape.
    ///
    /// # Errors
    ///
    /// Returns the first manifest invariant that is not satisfied.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema_version != 1 {
            return Err(ManifestError::UnsupportedSchema(self.schema_version));
        }
        if self.id.trim().is_empty() {
            return Err(ManifestError::EmptyId);
        }
        for (name, component) in &self.components {
            if name.trim().is_empty() || component.version.trim().is_empty() {
                return Err(ManifestError::InvalidComponent(name.clone()));
            }
            if component.source_repository.trim().is_empty()
                || component.source_revision.trim().is_empty()
            {
                return Err(ManifestError::MissingComponentSource(name.clone()));
            }
            if component.artifacts.is_empty() {
                return Err(ManifestError::NoComponentArtifacts(name.clone()));
            }
            validate_patches(&component.patches)?;
            validate_artifacts(&component.artifacts)?;
        }
        for (backend, install) in &self.backends {
            if install.implementation_version.trim().is_empty() {
                return Err(ManifestError::MissingBackendVersion(*backend));
            }
            if install.artifacts.is_empty() {
                return Err(ManifestError::NoBackendArtifacts(*backend));
            }
            validate_artifacts(&install.artifacts)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeComponent {
    pub version: String,
    pub source_repository: String,
    pub source_revision: String,
    /// Ordered local patches applied to this component's pinned source.
    #[serde(default)]
    pub patches: Vec<RuntimePatch>,
    pub artifacts: Vec<RuntimeArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimePatch {
    pub id: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendInstall {
    pub implementation_version: String,
    /// API implementations whose installed artifacts have been verified for
    /// this backend. An empty list makes no translator claim.
    #[serde(default)]
    pub translators: Vec<ApiTranslator>,
    #[serde(default)]
    pub features: Vec<String>,
    pub artifacts: Vec<RuntimeArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeArtifact {
    pub path: PathBuf,
    pub sha256: String,
}

fn validate_artifacts(artifacts: &[RuntimeArtifact]) -> Result<(), ManifestError> {
    for artifact in artifacts {
        if !artifact.path.is_absolute() {
            return Err(ManifestError::RelativeArtifactPath(artifact.path.clone()));
        }
        if artifact.sha256.len() != 64
            || !artifact.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ManifestError::InvalidArtifactHash(artifact.path.clone()));
        }
    }
    Ok(())
}

fn validate_patches(patches: &[RuntimePatch]) -> Result<(), ManifestError> {
    for patch in patches {
        if patch.id.trim().is_empty() {
            return Err(ManifestError::InvalidPatchId);
        }
        if patch.sha256.len() != 64 || !patch.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ManifestError::InvalidPatchHash(patch.id.clone()));
        }
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("invalid runtime manifest TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("runtime manifest schema {0} is unsupported; expected 1")]
    UnsupportedSchema(u32),
    #[error("runtime manifest id cannot be empty")]
    EmptyId,
    #[error("component {0:?} must have a non-empty name and version")]
    InvalidComponent(String),
    #[error("component {0:?} must record its source repository and revision")]
    MissingComponentSource(String),
    #[error("component {0:?} must declare at least one hashed artifact")]
    NoComponentArtifacts(String),
    #[error("backend {0} must record its implementation version")]
    MissingBackendVersion(GraphicsBackend),
    #[error("backend {0} must declare at least one required artifact")]
    NoBackendArtifacts(GraphicsBackend),
    #[error("runtime artifact path must be absolute: {0}")]
    RelativeArtifactPath(PathBuf),
    #[error("runtime artifact must have a 64-character hexadecimal SHA-256: {0}")]
    InvalidArtifactHash(PathBuf),
    #[error("runtime patch ID cannot be empty")]
    InvalidPatchId,
    #[error("runtime patch {0:?} must have a 64-character hexadecimal SHA-256")]
    InvalidPatchHash(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_minimal_manifest() {
        let source = r#"
            schema_version = 1
            id = "test-runtime"

            [components.fex]
            version = "2609"
            source_repository = "https://github.com/FEX-Emu/FEX"
            source_revision = "395b132"

            [[components.fex.artifacts]]
            path = "/usr/bin/FEX"
            sha256 = "0000000000000000000000000000000000000000000000000000000000000000"

            [backends.neptune-dxmt]
            implementation_version = "test"
            features = ["d3d11"]

            [[backends.neptune-dxmt.artifacts]]
            path = "/opt/limen/neptune/d3d11.dll"
            sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
        "#;
        let manifest = RuntimeManifest::from_toml(source).unwrap();
        assert_eq!(manifest.id, "test-runtime");
    }

    #[test]
    fn planned_backend_and_translator_deserialize_without_changing_schema() {
        let source = r#"
            schema_version = 1
            id = "future-runtime"

            [backends.venus-kosmickrisp]
            implementation_version = "not-installed-here"
            translators = ["dxvk", "native-vulkan"]

            [[backends.venus-kosmickrisp.artifacts]]
            path = "/opt/limen/guest-vulkan-driver"
            sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
        "#;
        let manifest = RuntimeManifest::from_toml(source).unwrap();
        let install = manifest
            .backends
            .get(&GraphicsBackend::VenusKosmicKrisp)
            .unwrap();
        assert_eq!(
            install.translators,
            [ApiTranslator::Dxvk, ApiTranslator::NativeVulkan]
        );
    }

    #[test]
    fn validates_recorded_patch_hashes() {
        let source = r#"
            schema_version = 1
            id = "patched-runtime"

            [components.proton]
            version = "test"
            source_repository = "https://example.invalid/proton"
            source_revision = "abc"

            [[components.proton.patches]]
            id = "0001-test.patch"
            sha256 = "0000000000000000000000000000000000000000000000000000000000000000"

            [[components.proton.artifacts]]
            path = "/opt/proton"
            sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
        "#;
        assert_eq!(
            RuntimeManifest::from_toml(source).unwrap().components["proton"]
                .patches
                .len(),
            1
        );
        let invalid = source.replace("id = \"0001-test.patch\"", "id = \"\"");
        assert!(matches!(
            RuntimeManifest::from_toml(&invalid),
            Err(ManifestError::InvalidPatchId)
        ));
    }
}
