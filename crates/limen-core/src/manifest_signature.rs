//! Detached signatures for exact runtime-manifest bytes.
//!
//! The signature is deliberately over the file's UTF-8 bytes, not a parsed and
//! re-serialized TOML value. That gives the builder, offline verifier, and
//! guest probe one unambiguous thing to authenticate.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SIGNATURE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeManifestSignature {
    pub schema_version: u32,
    pub key_id: String,
    pub signature: String,
}

impl RuntimeManifestSignature {
    #[must_use]
    pub fn sign(manifest_bytes: &[u8], key_id: impl Into<String>, key: &SigningKey) -> Self {
        let signature = key.sign(manifest_bytes);
        Self {
            schema_version: SIGNATURE_SCHEMA_VERSION,
            key_id: key_id.into(),
            signature: STANDARD.encode(signature.to_bytes()),
        }
    }

    /// Decodes and verifies the signature over the original manifest bytes.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid envelope, key ID, public key, or
    /// signature. Callers must do this before parsing the manifest itself.
    pub fn verify(
        &self,
        manifest_bytes: &[u8],
        expected_key_id: &str,
        key: &VerifyingKey,
    ) -> Result<(), ManifestSignatureError> {
        if self.schema_version != SIGNATURE_SCHEMA_VERSION {
            return Err(ManifestSignatureError::UnsupportedSchema(
                self.schema_version,
            ));
        }
        if self.key_id.trim().is_empty() || self.key_id != expected_key_id {
            return Err(ManifestSignatureError::UnexpectedKeyId {
                expected: expected_key_id.to_owned(),
                observed: self.key_id.clone(),
            });
        }
        let bytes = STANDARD
            .decode(&self.signature)
            .map_err(|_| ManifestSignatureError::MalformedSignature)?;
        let signature = Signature::from_slice(&bytes)
            .map_err(|_| ManifestSignatureError::MalformedSignature)?;
        key.verify(manifest_bytes, &signature)
            .map_err(|_| ManifestSignatureError::VerificationFailed)
    }

    /// Parses an on-disk detached signature envelope.
    ///
    /// # Errors
    ///
    /// Returns an error when the envelope is malformed or has no key ID.
    pub fn from_toml(source: &str) -> Result<Self, ManifestSignatureError> {
        let signature: Self = toml::from_str(source)?;
        if signature.key_id.trim().is_empty() {
            return Err(ManifestSignatureError::EmptyKeyId);
        }
        Ok(signature)
    }

    /// Serializes the detached envelope in the reproducible canonical format
    /// produced by the signing tool.
    ///
    /// # Errors
    ///
    /// Returns an error only if TOML serialization fails.
    pub fn to_toml(&self) -> Result<String, ManifestSignatureError> {
        Ok(toml::to_string(self)?)
    }
}

/// Decodes a base64-encoded 32-byte Ed25519 public key.
///
/// # Errors
///
/// Returns an error when the public-key file is not exactly one valid key.
pub fn decode_manifest_public_key(source: &str) -> Result<VerifyingKey, ManifestSignatureError> {
    let bytes = STANDARD
        .decode(source.trim())
        .map_err(|_| ManifestSignatureError::MalformedPublicKey)?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| ManifestSignatureError::MalformedPublicKey)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| ManifestSignatureError::MalformedPublicKey)
}

/// Encodes an Ed25519 public key as the one-line format used by release key
/// files and probe build inputs.
#[must_use]
pub fn encode_manifest_public_key(key: &VerifyingKey) -> String {
    STANDARD.encode(key.to_bytes())
}

#[derive(Debug, Error)]
pub enum ManifestSignatureError {
    #[error("invalid runtime-manifest signature TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("could not serialize runtime-manifest signature: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("runtime-manifest signature schema {0} is unsupported; expected 1")]
    UnsupportedSchema(u32),
    #[error("runtime-manifest signature key ID cannot be empty")]
    EmptyKeyId,
    #[error(
        "runtime-manifest signature key ID mismatch: expected {expected:?}, observed {observed:?}"
    )]
    UnexpectedKeyId { expected: String, observed: String },
    #[error("runtime-manifest signature is not valid base64 Ed25519 data")]
    MalformedSignature,
    #[error("runtime-manifest signing public key is not valid base64 Ed25519 data")]
    MalformedPublicKey,
    #[error("runtime-manifest signature verification failed")]
    VerificationFailed,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    #[test]
    fn verifies_exact_manifest_bytes() {
        let key = key();
        let manifest = b"schema_version = 1\nid = \"test\"\n";
        let envelope = RuntimeManifestSignature::sign(manifest, "test", &key);
        envelope
            .verify(manifest, "test", &key.verifying_key())
            .unwrap();
        assert!(
            envelope
                .verify(
                    b"schema_version = 1\nid = \"changed\"\n",
                    "test",
                    &key.verifying_key()
                )
                .is_err()
        );
    }

    #[test]
    fn rejects_wrong_key_or_key_id() {
        let key = key();
        let manifest = b"manifest";
        let envelope = RuntimeManifestSignature::sign(manifest, "release", &key);
        assert!(matches!(
            envelope.verify(manifest, "development", &key.verifying_key()),
            Err(ManifestSignatureError::UnexpectedKeyId { .. })
        ));
        let wrong_key = SigningKey::from_bytes(&[8; 32]);
        assert!(matches!(
            envelope.verify(manifest, "release", &wrong_key.verifying_key()),
            Err(ManifestSignatureError::VerificationFailed)
        ));
    }

    #[test]
    fn rejects_malformed_signature_and_public_key() {
        let envelope = RuntimeManifestSignature {
            schema_version: 1,
            key_id: "development".to_owned(),
            signature: "not base64!".to_owned(),
        };
        assert!(matches!(
            envelope.verify(b"manifest", "development", &key().verifying_key()),
            Err(ManifestSignatureError::MalformedSignature)
        ));
        assert!(matches!(
            decode_manifest_public_key("not base64!"),
            Err(ManifestSignatureError::MalformedPublicKey)
        ));
    }
}
