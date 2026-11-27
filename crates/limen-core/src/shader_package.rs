//! Signed, uncompressed shader bundles. No archive extractor or host replay.
//! The only installable paths are recordings and content-addressed AIR cache
//! entries. Metal archives are deliberately omitted from portable packages.
use crate::{RuntimeManifestSignature, decode_manifest_public_key};
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{Read, Seek, SeekFrom},
};

pub const KEY_ID: &str = "limen-shaders-1";
pub const PUBLIC_KEY: &str = include_str!("../../../config/shader-signing.pub");
pub const MAX_PACKAGE: u64 = 256 * 1024 * 1024;
pub const MAX_MANIFEST: usize = 1024 * 1024;
pub const MAX_FILES: usize = 65536;
pub const MAGIC: &[u8; 8] = b"LMNSHDR1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageKey {
    pub steam_app_id: u32,
    pub build_id: String,
    pub route: String,
    pub codegen_identity: String,
    pub converter_sha256: String,
    pub translator_revision: String,
    pub venus_revision: String,
    pub transport_revision: String,
    pub device_profile_sha256: String,
    /// Binds the entire guest component/patch bundle, in addition to revisions.
    pub runtime_sha256: String,
}
fn hex(value: &str, count: usize) -> bool {
    value.len() == count
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl PackageKey {
    /// # Errors
    /// Rejects routes outside the first supported production families and
    /// malformed build/component identities, rather than guessing a match.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.steam_app_id != 0 && self.steam_app_id != 480,
            "invalid title"
        );
        ensure!(
            !self.build_id.is_empty()
                && self.build_id.len() <= 24
                && self.build_id.bytes().all(|b| b.is_ascii_digit()),
            "invalid game build"
        );
        ensure!(
            matches!(
                self.route.as_str(),
                "dxvk-kosmickrisp" | "vkd3d-proton-kosmickrisp" | "venus-kosmickrisp"
            ),
            "unsupported shader route"
        );
        ensure!(
            [
                &self.codegen_identity,
                &self.converter_sha256,
                &self.device_profile_sha256,
                &self.runtime_sha256
            ]
            .iter()
            .all(|s| hex(s, 64)),
            "invalid shader identity"
        );
        ensure!(
            [
                &self.translator_revision,
                &self.venus_revision,
                &self.transport_revision
            ]
            .iter()
            .all(|s| hex(s, 40)),
            "invalid component revision"
        );
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub document_type: String,
    pub key: PackageKey,
    pub pipeline_count: u32,
    pub files: Vec<PackageFile>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexEntry {
    pub key: PackageKey,
    pub size: u64,
    pub sha256: String,
    pub pipeline_count: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageIndex {
    pub schema_version: u32,
    pub document_type: String,
    pub packages: Vec<IndexEntry>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedDocument {
    pub schema_version: u32,
    pub key_id: String,
    pub payload: String,
    pub signature: String,
}

/// Verify exact payload bytes before parsing any key, size or file path.
/// # Errors
/// Rejects unsigned, malformed, oversized, foreign-key or mis-signed documents.
pub fn verify_document(bytes: &[u8], public_key: &str) -> Result<Vec<u8>> {
    ensure!(bytes.len() <= MAX_MANIFEST * 2, "signed document too large");
    let envelope: SignedDocument = serde_json::from_slice(bytes)?;
    ensure!(
        envelope.payload.len() <= MAX_MANIFEST * 4 / 3 + 4,
        "payload too large"
    );
    let payload = STANDARD.decode(envelope.payload)?;
    ensure!(payload.len() <= MAX_MANIFEST, "payload too large");
    RuntimeManifestSignature {
        schema_version: envelope.schema_version,
        key_id: envelope.key_id,
        signature: envelope.signature,
    }
    .verify(&payload, KEY_ID, &decode_manifest_public_key(public_key)?)?;
    Ok(payload)
}

/// # Errors
/// Rejects any invalid entry, excessive count, duplicate package or wrong document.
pub fn verify_index(bytes: &[u8], public_key: &str) -> Result<PackageIndex> {
    let index: PackageIndex = serde_json::from_slice(&verify_document(bytes, public_key)?)?;
    ensure!(
        index.schema_version == 1 && index.document_type == "shader-index",
        "wrong shader index"
    );
    ensure!(index.packages.len() <= 2000, "too many shader packages");
    let mut seen = BTreeSet::new();
    for p in &index.packages {
        p.key.validate()?;
        ensure!(
            p.size > 12
                && p.size <= MAX_PACKAGE
                && hex(&p.sha256, 64)
                && seen.insert(p.sha256.clone()),
            "invalid shader entry"
        );
    }
    Ok(index)
}

/// A package never supplies absolute paths, links, executable files, caches
/// belonging to another store, or arbitrary directory names.
#[must_use]
pub fn valid_path(path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["recordings", profile, name] => {
            hex(profile, 64) && matches!(*name, "profile.json" | "complete.json" | "recording.foz")
        }
        ["air", "mesa_shader_cache", prefix, key] => hex(prefix, 2) && hex(key, 62),
        _ => false,
    }
}

/// Verify every byte with bounded storage; returns data offsets for installation.
/// This format has no compression, links, sparse members or archive metadata.
/// # Errors
/// Rejects truncation, trailing bytes, duplicates, unsafe paths, key mismatches,
/// oversized members, bad signatures and altered content. No files are written.
pub fn verify_package<R: Read + Seek>(
    reader: &mut R,
    expected: &PackageKey,
    public_key: &str,
) -> Result<(PackageManifest, Vec<u64>)> {
    let length = reader.seek(SeekFrom::End(0))?;
    ensure!(
        length <= MAX_PACKAGE && length > 12,
        "invalid package length"
    );
    reader.rewind()?;
    let mut header = [0u8; 12];
    reader.read_exact(&mut header)?;
    ensure!(&header[..8] == MAGIC, "unknown package format");
    let size = u32::from_le_bytes(header[8..12].try_into()?) as usize;
    ensure!(size <= MAX_MANIFEST * 2, "manifest too large");
    let mut signed = vec![0; size];
    reader.read_exact(&mut signed)?;
    let manifest: PackageManifest = serde_json::from_slice(&verify_document(&signed, public_key)?)?;
    ensure!(
        manifest.schema_version == 1
            && manifest.document_type == "shader-package"
            && &manifest.key == expected,
        "shader key mismatch"
    );
    manifest.key.validate()?;
    ensure!(
        !manifest.files.is_empty() && manifest.files.len() <= MAX_FILES,
        "invalid member count"
    );
    let mut paths = BTreeSet::new();
    let mut offsets = Vec::new();
    let mut buffer = vec![0u8; 65536];
    for file in &manifest.files {
        ensure!(
            valid_path(&file.path) && paths.insert(&file.path) && hex(&file.sha256, 64),
            "invalid member"
        );
        let at = reader.stream_position()?;
        ensure!(
            file.size > 0
                && file.size <= MAX_PACKAGE
                && at.checked_add(file.size).is_some_and(|end| end <= length),
            "member too large"
        );
        offsets.push(at);
        let mut hash = Sha256::new();
        let mut remaining = file.size;
        while remaining > 0 {
            let count = usize::try_from(remaining.min(buffer.len() as u64))?;
            reader.read_exact(&mut buffer[..count])?;
            hash.update(&buffer[..count]);
            remaining -= count as u64;
        }
        ensure!(
            format!("{:x}", hash.finalize()) == file.sha256,
            "member hash mismatch"
        );
    }
    ensure!(
        reader.stream_position()? == length,
        "trailing package bytes"
    );
    Ok((manifest, offsets))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    fn signed(payload: &[u8]) -> (Vec<u8>, String) {
        let key = SigningKey::from_bytes(&[7; 32]);
        let signature = RuntimeManifestSignature::sign(payload, KEY_ID, &key);
        let envelope = SignedDocument {
            schema_version: 1,
            key_id: KEY_ID.into(),
            payload: STANDARD.encode(payload),
            signature: signature.signature,
        };
        (
            serde_json::to_vec(&envelope).unwrap(),
            crate::encode_manifest_public_key(&key.verifying_key()),
        )
    }
    #[test]
    fn signatures_strict_documents_and_path_boundaries() {
        let (bytes, key) =
            signed(br#"{"schema_version":1,"document_type":"shader-index","packages":[]}"#);
        assert!(verify_index(&bytes, &key).unwrap().packages.is_empty());
        assert!(verify_index(&bytes, PUBLIC_KEY).is_err());
        let mut bad: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        bad["payload"] = STANDARD.encode(b"wrong").into();
        assert!(verify_index(&serde_json::to_vec(&bad).unwrap(), &key).is_err());
        assert!(verify_index(&vec![0; MAX_MANIFEST * 2 + 1], &key).is_err());
        for p in [
            "../file",
            "/air/file",
            "air/../../file",
            "recordings/a/profile.json",
            "air/mesa_shader_cache/index",
            "air/mesa_shader_cache/aa/../b",
            "recordings/link",
        ] {
            assert!(!valid_path(p), "{p}");
        }
        assert!(valid_path(&format!(
            "air/mesa_shader_cache/aa/{}",
            "a".repeat(62)
        )));
    }

    #[test]
    fn package_stream_binds_key_paths_sizes_hashes_and_end() {
        let key = PackageKey {
            steam_app_id: 570,
            build_id: "123".into(),
            route: "dxvk-kosmickrisp".into(),
            codegen_identity: "a".repeat(64),
            converter_sha256: "b".repeat(64),
            translator_revision: "c".repeat(40),
            venus_revision: "d".repeat(40),
            transport_revision: "e".repeat(40),
            device_profile_sha256: "f".repeat(64),
            runtime_sha256: "1".repeat(64),
        };
        let data = b"AIR bytes";
        let file = PackageFile {
            path: format!("air/mesa_shader_cache/aa/{}", "b".repeat(62)),
            size: data.len() as u64,
            sha256: format!("{:x}", Sha256::digest(data)),
        };
        let mut manifest = PackageManifest {
            schema_version: 1,
            document_type: "shader-package".into(),
            key: key.clone(),
            pipeline_count: 1,
            files: vec![file],
        };
        let bundle = |manifest: &PackageManifest, tail: &[u8]| {
            let (signed, public) = signed(&serde_json::to_vec(manifest).unwrap());
            let mut bytes = MAGIC.to_vec();
            bytes.extend(u32::try_from(signed.len()).unwrap().to_le_bytes());
            bytes.extend(signed);
            bytes.extend(tail);
            (bytes, public)
        };
        let (bytes, public) = bundle(&manifest, data);
        let (read, offsets) =
            verify_package(&mut std::io::Cursor::new(&bytes), &key, &public).unwrap();
        assert_eq!(read.files.len(), 1);
        assert_eq!(&bytes[usize::try_from(offsets[0]).unwrap()..], data);
        let mut wrong = key.clone();
        wrong.build_id = "456".into();
        assert!(verify_package(&mut std::io::Cursor::new(&bytes), &wrong, &public).is_err());
        for tail in [
            b"AIR byte!".as_slice(),
            b"AIR bytes trailing".as_slice(),
            b"AIR".as_slice(),
        ] {
            let (bytes, public) = bundle(&manifest, tail);
            assert!(verify_package(&mut std::io::Cursor::new(bytes), &key, &public).is_err());
        }
        manifest.files[0].path = "../outside".into();
        let (bytes, public) = bundle(&manifest, data);
        assert!(verify_package(&mut std::io::Cursor::new(bytes), &key, &public).is_err());
        manifest.files[0].path = format!("air/mesa_shader_cache/aa/{}", "b".repeat(62));
        manifest.files.push(manifest.files[0].clone());
        let (bytes, public) = bundle(&manifest, &[data.as_slice(), data.as_slice()].concat());
        assert!(verify_package(&mut std::io::Cursor::new(bytes), &key, &public).is_err());
    }
}
