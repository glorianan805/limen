use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use limen_core::{
    BackendCapabilities, BackendInstall, FexCapabilities, GraphicsBackend, GuestCapabilities,
    RuntimeArtifact, RuntimeCapabilities, RuntimeManifest, RuntimeManifestSignature,
    VulkanCapabilities, VulkanVersion, decode_manifest_public_key,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::Path,
    process::Command,
};

// Capability reporting runs before the desktop or a Proton launcher has
// selected a driver. Pin the normal probe to the same Venus ICD that each
// Vulkan-backed graphics profile selects at launch; relying on inherited
// service environment made the settings UI report a working path unavailable.
const VENUS_ICD: &str = "/usr/share/vulkan/icd.d/virtio_icd.json";
const LAVAPIPE_ICD: &str = "/usr/share/vulkan/icd.d/lvp_icd.json";

mod runtime_manifest_trust {
    include!(concat!(env!("OUT_DIR"), "/runtime_manifest_trust.rs"));
}

#[derive(Debug, Parser)]
#[command(
    name = "limen-probe",
    version,
    about = "Probe a Linux guest for Limen runtime capabilities"
)]
struct Cli {
    /// Pinned runtime manifest installed with the guest image.
    #[arg(long, default_value = "/usr/local/share/limen/runtime-manifest.toml")]
    manifest: std::path::PathBuf,
    /// Detached signature over the exact runtime-manifest bytes. Defaults to
    /// the manifest path with `.sig` appended to its extension.
    #[arg(long)]
    manifest_signature: Option<std::path::PathBuf>,
    /// Output encoding.
    #[arg(long, value_enum, default_value_t = OutputFormat::Toml)]
    format: OutputFormat,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Toml,
    Json,
}

fn main() -> Result<()> {
    if !cfg!(target_os = "linux") {
        bail!("limen-probe must run inside the Linux guest");
    }

    let cli = Cli::parse();
    let source = fs::read(&cli.manifest)
        .with_context(|| format!("failed to read {}", cli.manifest.display()))?;
    let signature_path = cli
        .manifest_signature
        .unwrap_or_else(|| cli.manifest.with_extension("toml.sig"));
    let signature_source = fs::read_to_string(&signature_path)
        .with_context(|| format!("failed to read {}", signature_path.display()))?;
    verify_runtime_manifest_signature(&source, &signature_source)?;
    let source = std::str::from_utf8(&source).context("runtime manifest is not valid UTF-8")?;
    let manifest = RuntimeManifest::from_toml(source)
        .with_context(|| format!("invalid runtime manifest {}", cli.manifest.display()))?;
    let capabilities = probe(&manifest);

    match cli.format {
        OutputFormat::Toml => print!("{}", toml::to_string_pretty(&capabilities)?),
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&capabilities)?),
    }
    Ok(())
}

/// Reject a missing, malformed, wrong-key, or changed manifest before TOML
/// parsing or artifact probing. The public key is compiled into this binary;
/// a mutable guest filesystem cannot replace the trust anchor by changing a
/// sibling key file.
fn verify_runtime_manifest_signature(manifest: &[u8], signature_source: &str) -> Result<()> {
    verify_runtime_manifest_signature_with_trust(
        manifest,
        signature_source,
        runtime_manifest_trust::RUNTIME_MANIFEST_KEY_ID,
        runtime_manifest_trust::RUNTIME_MANIFEST_PUBLIC_KEY,
    )
}

fn verify_runtime_manifest_signature_with_trust(
    manifest: &[u8],
    signature_source: &str,
    key_id: &str,
    public_key_source: &str,
) -> Result<()> {
    let signature = RuntimeManifestSignature::from_toml(signature_source)
        .context("invalid runtime-manifest signature")?;
    let key = decode_manifest_public_key(public_key_source)
        .context("invalid embedded runtime-manifest public key")?;
    signature
        .verify(manifest, key_id, &key)
        .context("runtime-manifest signature verification failed")
}

fn probe(manifest: &RuntimeManifest) -> RuntimeCapabilities {
    let standalone_fex = probe_standalone_fex();
    let mut diagnostics = manifest
        .components
        .iter()
        .flat_map(|(name, component)| {
            verify_artifacts(&component.artifacts)
                .into_iter()
                .map(move |diagnostic| format!("component {name}: {diagnostic}"))
        })
        .collect::<Vec<_>>();
    if let Some(expected) = manifest
        .components
        .get("fex-linux")
        .or_else(|| manifest.components.get("fex"))
    {
        match standalone_fex.as_ref() {
            Some(observed) if observed.version.contains(&expected.version) => {}
            Some(observed) => diagnostics.push(format!(
                "component fex-linux: expected version {}, observed {}",
                expected.version, observed.version
            )),
            None => diagnostics.push("component fex-linux: FEXGetConfig is unavailable".to_owned()),
        }
    }

    let guest = GuestCapabilities {
        architecture: std::env::consts::ARCH.to_owned(),
        kernel_release: read_trimmed("/proc/sys/kernel/osrelease")
            .unwrap_or_else(|| "unknown".to_owned()),
        ntsync_available: fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ntsync")
            .is_ok(),
        fex: standalone_fex,
        diagnostics: diagnostics.clone(),
    };

    // The normal probe reports the guest's Venus route. Lavapipe is a separate
    // CPU diagnostic device and must be probed with its own ICD; treating a
    // healthy Venus result as evidence for Lavapipe would make the diagnostic
    // selection lie about what will actually load.
    let moltenvk = probe_vulkan(Path::new(VENUS_ICD), Some("moltenvk"));
    let kosmickrisp = probe_vulkan(Path::new(VENUS_ICD), Some("kosmickrisp"));
    let lavapipe_vulkan = manifest
        .backends
        .contains_key(&GraphicsBackend::Lavapipe)
        .then(|| probe_vulkan(Path::new(LAVAPIPE_ICD), None));
    let backends = manifest
        .backends
        .iter()
        .map(|(backend, install)| {
            let capabilities = if backend_uses_vulkan(*backend) {
                let selected_vulkan = if *backend == GraphicsBackend::Lavapipe {
                    lavapipe_vulkan
                        .as_ref()
                        .expect("Lavapipe probe exists when its backend is declared")
                } else if backend_host_vulkan_lane(*backend) == Some("moltenvk") {
                    &moltenvk
                } else {
                    &kosmickrisp
                };
                let hardware_device = selected_vulkan.as_ref().is_ok_and(|capabilities| {
                    capabilities.device_type.as_deref() != Some("VK_PHYSICAL_DEVICE_TYPE_CPU")
                });
                let mut probed = probe_installed_backend(install, selected_vulkan.clone().ok());
                if hardware_device {
                    probed.features.push("hardware-device".to_owned());
                }
                if *backend == GraphicsBackend::Lavapipe
                    && selected_vulkan
                        .as_ref()
                        .is_ok_and(|capabilities| !is_cpu_vulkan_device(capabilities))
                {
                    probed.available = false;
                    probed.diagnostics.push(format!(
                        "Lavapipe probe selected a non-CPU Vulkan device: {}",
                        selected_vulkan
                            .as_ref()
                            .ok()
                            .and_then(|capabilities| capabilities.device_type.as_deref())
                            .unwrap_or("unknown")
                    ));
                }
                if let Err(diagnostic) = selected_vulkan {
                    probed.available = false;
                    probed.diagnostics.push(diagnostic.clone());
                }
                probed
            } else {
                probe_installed_backend(install, None)
            };
            (*backend, capabilities)
        })
        .collect();

    RuntimeCapabilities {
        schema_version: 1,
        runtime_bundle: diagnostics.is_empty().then(|| manifest.id.clone()),
        guest: Some(guest),
        backends,
    }
}

fn probe_installed_backend(
    install: &BackendInstall,
    vulkan: Option<VulkanCapabilities>,
) -> BackendCapabilities {
    let diagnostics = verify_artifacts(&install.artifacts);
    BackendCapabilities {
        available: diagnostics.is_empty(),
        implementation_version: Some(install.implementation_version.clone()),
        translators: install.translators.clone(),
        vulkan,
        features: install.features.clone(),
        diagnostics,
    }
}

/// These lanes need a guest-visible Vulkan feature/extension probe. The probe
/// still does not infer that a host ICD was selected: that comes from the
/// launch record and the backend's verified artifacts.
fn backend_uses_vulkan(backend: GraphicsBackend) -> bool {
    matches!(
        backend,
        GraphicsBackend::VenusMoltenVk
            | GraphicsBackend::VenusKosmicKrisp
            | GraphicsBackend::ZinkVenusMoltenVk
            | GraphicsBackend::ZinkVenusKosmicKrisp
            | GraphicsBackend::Lavapipe
    )
}

fn backend_host_vulkan_lane(backend: GraphicsBackend) -> Option<&'static str> {
    match backend {
        GraphicsBackend::VenusMoltenVk | GraphicsBackend::ZinkVenusMoltenVk => Some("moltenvk"),
        GraphicsBackend::VenusKosmicKrisp | GraphicsBackend::ZinkVenusKosmicKrisp => {
            Some("kosmickrisp")
        }
        GraphicsBackend::NeptuneDxmt
        | GraphicsBackend::VirglAngle
        | GraphicsBackend::VirglCgl
        | GraphicsBackend::LlvmPipe
        | GraphicsBackend::Lavapipe => None,
    }
}

fn is_cpu_vulkan_device(capabilities: &VulkanCapabilities) -> bool {
    capabilities.device_type.as_deref() == Some("VK_PHYSICAL_DEVICE_TYPE_CPU")
}

fn verify_artifacts(artifacts: &[RuntimeArtifact]) -> Vec<String> {
    artifacts
        .iter()
        .filter_map(|artifact| match hash_file(&artifact.path) {
            Ok(observed) if observed.eq_ignore_ascii_case(&artifact.sha256) => None,
            Ok(observed) => Some(format!(
                "artifact hash mismatch for {}: expected {}, observed {observed}",
                artifact.path.display(),
                artifact.sha256
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(format!(
                "required artifact is missing: {}",
                artifact.path.display()
            )),
            Err(error) => Some(format!(
                "cannot hash required artifact {}: {error}",
                artifact.path.display()
            )),
        })
        .collect()
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn probe_standalone_fex() -> Option<FexCapabilities> {
    let version = command_output("FEXGetConfig", &["--version"])?;
    let tso_output = command_output("FEXGetConfig", &["--tso-emulation-info"]);
    let gpr_tso_strategy = tso_output.as_deref().and_then(parse_fex_gpr_tso_strategy);
    Some(FexCapabilities {
        version: version.lines().next()?.trim().to_owned(),
        gpr_tso_strategy,
        diagnostics: tso_output.into_iter().collect(),
    })
}

fn probe_vulkan(driver_files: &Path, lane: Option<&str>) -> Result<VulkanCapabilities, String> {
    let directory =
        tempfile::tempdir().map_err(|error| format!("cannot create probe directory: {error}"))?;
    let output_path = directory.path().join("vulkan-profile.json");
    let mut command = Command::new("vulkaninfo");
    // `--json` selects the first device and writes a Vulkan Profiles document.
    // Do not use the GPU-index form here: the guest has one expected device,
    // and the current Vulkan-Tools build emitted malformed JSON for `--json=0`
    // on that path even though the Venus device itself initialized correctly.
    command.arg("--json").arg("--output").arg(&output_path);
    command.env("VK_DRIVER_FILES", driver_files);
    if let Some(lane) = lane {
        command.env("VN_LIMEN_HOST_LANE", lane);
    } else {
        command.env_remove("VN_LIMEN_HOST_LANE");
    }
    let output = command
        .output()
        .map_err(|error| format!("cannot execute vulkaninfo: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "vulkaninfo failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let source = fs::read_to_string(&output_path)
        .map_err(|error| format!("cannot read vulkaninfo profile: {error}"))?;
    parse_vulkan_profile(&source)
}

fn parse_vulkan_profile(source: &str) -> Result<VulkanCapabilities, String> {
    let document: Value = match serde_json::from_str(source) {
        Ok(document) => document,
        Err(error) => {
            let Some(repaired) = remove_malformed_layered_api_field(source) else {
                return Err(vulkan_json_parse_diagnostic(source, &error));
            };
            serde_json::from_str(&repaired)
                .map_err(|_| vulkan_json_parse_diagnostic(source, &error))?
        }
    };
    let device = document
        .pointer("/capabilities/device")
        .ok_or_else(|| "Vulkan profile has no capabilities.device object".to_owned())?;
    let properties = device
        .pointer("/properties/VkPhysicalDeviceProperties")
        .ok_or_else(|| "Vulkan profile has no VkPhysicalDeviceProperties".to_owned())?;
    let api_version = properties
        .get("apiVersion")
        .and_then(Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
        .ok_or_else(|| "Vulkan profile has no numeric apiVersion".to_owned())?;

    let mut features = BTreeSet::new();
    collect_true_features(
        device.get("features").unwrap_or(&Value::Null),
        &mut features,
    );
    let extensions = device
        .get("extensions")
        .and_then(Value::as_object)
        .map_or_else(Vec::new, |extensions| extensions.keys().cloned().collect());
    let mut property_predicates = BTreeSet::new();
    collect_true_properties(
        device.get("properties").unwrap_or(&Value::Null),
        &mut property_predicates,
    );
    let limits = numeric_device_limits(
        device
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(|| "Vulkan profile has no properties object".to_owned())?,
    );

    let driver = device.pointer("/properties/VkPhysicalDeviceDriverProperties");
    Ok(VulkanCapabilities {
        api_version: decode_vulkan_version(api_version),
        device_name: string_property(properties, "deviceName"),
        device_type: string_property(properties, "deviceType"),
        driver_name: driver.and_then(|value| string_property(value, "driverName")),
        driver_info: driver.and_then(|value| string_property(value, "driverInfo")),
        features: features.into_iter().collect(),
        extensions,
        properties: property_predicates.into_iter().collect(),
        limits,
    })
}

/// Work around the current Vulkan-Tools profile generator emitting
/// `pLayeredApis` as `[ "0": { ... } ]` instead of a valid JSON array. The
/// field is optional, and Limen neither selects nor qualifies a backend
/// from it. This runs only after strict parsing has failed and removes exactly
/// that one balanced array; all other malformed profile data remains rejected.
fn remove_malformed_layered_api_field(source: &str) -> Option<String> {
    const FIELD_PREFIX: &str = "\"pLayeredApis\": [";

    let field_start = source.find(FIELD_PREFIX)?;
    let array_start = field_start + FIELD_PREFIX.len() - 1;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut array_end = None;

    for (offset, byte) in source.as_bytes()[array_start..].iter().copied().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' => depth += 1,
            b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    array_end = Some(array_start + offset + 1);
                    break;
                }
            }
            _ => {}
        }
    }

    let array_end = array_end?;
    let mut repaired = source.to_owned();
    repaired.replace_range(field_start..array_end, "\"pLayeredApis\": []");
    Some(repaired)
}

fn vulkan_json_parse_diagnostic(source: &str, error: &serde_json::Error) -> String {
    let line_number = error.line();
    let excerpt = source
        .lines()
        .skip(line_number.saturating_sub(3))
        .take(5)
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    let excerpt = if excerpt.is_empty() {
        "<line unavailable>".to_owned()
    } else {
        excerpt.chars().take(180).collect()
    };
    format!(
        "invalid Vulkan Profiles JSON at line {} column {}: {excerpt}",
        line_number,
        error.column()
    )
}

/// Retain scalar, non-negative Vulkan limits/properties that have a sound
/// generic lower-bound comparison. Some translator gates (notably
/// VKD3D-Proton's update-after-bind descriptor counts) live in Vulkan 1.2 /
/// extension property structs rather than `VkPhysicalDeviceProperties.limits`,
/// so restricting the probe to the core `limits` object makes those contracts
/// impossible to prove before launch.
///
/// Vulkan Profiles can repeat a property name in promoted extension/core
/// structs. Equal duplicates are harmless; conflicting duplicates are removed
/// rather than choosing one arbitrarily. Booleans, masks represented as text,
/// floats and arrays remain API/workload-specific gates.
fn numeric_device_limits(properties: &serde_json::Map<String, Value>) -> BTreeMap<String, u64> {
    let mut limits = properties
        .get("VkPhysicalDeviceProperties")
        .and_then(Value::as_object)
        .and_then(|properties| properties.get("limits"))
        .and_then(Value::as_object)
        .map_or_else(BTreeMap::new, numeric_limits);
    let mut ambiguous = BTreeSet::new();

    for property_struct in properties.values().filter_map(Value::as_object) {
        for (name, value) in property_struct {
            // Outside VkPhysicalDeviceProperties.limits, retain only `max*`
            // scalar properties. Those have lower-bound semantics compatible
            // with minimum_vulkan_limits; alignment/minimum properties would
            // require an upper-bound or exact comparator instead.
            if !name.starts_with("max") {
                continue;
            }
            let Some(value) = value.as_u64() else {
                continue;
            };
            match limits.get(name) {
                None => {
                    limits.insert(name.clone(), value);
                }
                Some(existing) if *existing == value => {}
                Some(_) => {
                    ambiguous.insert(name.clone());
                }
            }
        }
    }
    for name in ambiguous {
        limits.remove(&name);
    }
    limits
}

fn numeric_limits(limits: &serde_json::Map<String, Value>) -> BTreeMap<String, u64> {
    limits
        .iter()
        .filter_map(|(name, value)| value.as_u64().map(|value| (name.clone(), value)))
        .collect()
}

fn collect_true_properties(value: &Value, properties: &mut BTreeSet<String>) {
    if let Some(object) = value.as_object() {
        for (name, value) in object {
            if value.as_bool() == Some(true) {
                properties.insert(name.clone());
            } else {
                collect_true_properties(value, properties);
            }
        }
    }
}

fn collect_true_features(value: &Value, features: &mut BTreeSet<String>) {
    if let Some(object) = value.as_object() {
        for (name, value) in object {
            if value.as_bool() == Some(true) {
                features.insert(name.clone());
            } else {
                collect_true_features(value, features);
            }
        }
    }
}

fn decode_vulkan_version(version: u32) -> VulkanVersion {
    let major = u16::try_from(version >> 22).unwrap_or(u16::MAX);
    let minor = u16::try_from((version >> 12) & 0x03ff).unwrap_or(u16::MAX);
    let patch = u16::try_from(version & 0x0fff).unwrap_or(u16::MAX);
    VulkanVersion::new(major, minor, patch)
}

fn string_property(value: &Value, name: &str) -> Option<String> {
    value.get(name).and_then(Value::as_str).map(str::to_owned)
}

fn parse_fex_gpr_tso_strategy(output: &str) -> Option<String> {
    let plain = strip_ansi(output);
    plain.lines().find_map(|line| {
        line.split_once("GPR memory model emulation:")
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut characters = input.chars();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' && characters.next() == Some('[') {
            for suffix in characters.by_ref() {
                if suffix.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            output.push(character);
        }
    }
    output
}

fn command_output(program: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new(program).args(arguments).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use limen_core::encode_manifest_public_key;

    #[test]
    fn parses_vulkan_profiles_json() {
        let source = r#"{
          "capabilities": {"device": {
            "extensions": {"VK_EXT_robustness2": 1},
            "features": {
              "VkPhysicalDeviceVulkan12Features": {
                "timelineSemaphore": true,
                "bufferDeviceAddress": false
              }
            },
            "properties": {
                "VkPhysicalDeviceProperties": {
                    "apiVersion": 4206592,
                    "deviceName": "Virtio GPU",
                    "deviceType": "VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU",
                    "limits": {
                      "maxPerStageDescriptorSamplers": 32,
                      "maxSamplerLodBias": 16.0,
                      "maxComputeWorkGroupSize": [256, 256, 64]
                    }
              },
              "VkPhysicalDeviceDriverProperties": {
                "driverName": "venus",
                "driverInfo": "Mesa test"
              },
              "VkPhysicalDeviceVulkan12Properties": {
                "robustBufferAccessUpdateAfterBind": true,
                "maxPerStageDescriptorUpdateAfterBindSampledImages": 1000000,
                "maxPerStageDescriptorUpdateAfterBindStorageImages": 1000000,
                "maxPerStageDescriptorUpdateAfterBindStorageBuffers": 1000000,
                "maxPerStageDescriptorUpdateAfterBindUniformBuffers": 15
              }
            }
          }}
        }"#;
        let capabilities = parse_vulkan_profile(source).unwrap();
        assert_eq!(capabilities.api_version, VulkanVersion::new(1, 3, 0));
        assert_eq!(capabilities.features, ["timelineSemaphore"]);
        assert_eq!(capabilities.extensions, ["VK_EXT_robustness2"]);
        assert!(
            capabilities
                .properties
                .contains(&"robustBufferAccessUpdateAfterBind".to_owned())
        );
        assert_eq!(
            capabilities.limits.get("maxPerStageDescriptorSamplers"),
            Some(&32)
        );
        assert!(!capabilities.limits.contains_key("maxSamplerLodBias"));
        assert!(!capabilities.limits.contains_key("maxComputeWorkGroupSize"));
        assert_eq!(
            capabilities
                .limits
                .get("maxPerStageDescriptorUpdateAfterBindSampledImages"),
            Some(&1_000_000)
        );
        assert_eq!(
            capabilities
                .limits
                .get("maxPerStageDescriptorUpdateAfterBindStorageImages"),
            Some(&1_000_000)
        );
        assert_eq!(
            capabilities
                .limits
                .get("maxPerStageDescriptorUpdateAfterBindStorageBuffers"),
            Some(&1_000_000)
        );
        assert_eq!(capabilities.driver_name.as_deref(), Some("venus"));
        assert!(!is_cpu_vulkan_device(&capabilities));

        let cpu_capabilities = VulkanCapabilities {
            device_type: Some("VK_PHYSICAL_DEVICE_TYPE_CPU".to_owned()),
            ..capabilities
        };
        assert!(is_cpu_vulkan_device(&cpu_capabilities));
    }

    #[test]
    fn repairs_only_the_known_malformed_layered_api_array() {
        let source = r#"{
          "kept": true,
          "pLayeredApis": [
            "0": {"vendorID": 4203}
          ],
          "also_kept": 7
        }"#;
        assert!(serde_json::from_str::<Value>(source).is_err());

        let repaired = remove_malformed_layered_api_field(source).unwrap();
        let document: Value = serde_json::from_str(&repaired).unwrap();
        assert_eq!(document["kept"], Value::Bool(true));
        assert_eq!(document["pLayeredApis"], serde_json::json!([]));
        assert_eq!(document["also_kept"], Value::from(7));
        assert!(remove_malformed_layered_api_field("{} ").is_none());
    }

    #[test]
    fn parses_fex_hardware_tso_strategy() {
        let output = "\tGPR memory model emulation:           \u{1b}[32mHardware TSO\u{1b}[0m\n";
        assert_eq!(
            parse_fex_gpr_tso_strategy(output).as_deref(),
            Some("Hardware TSO")
        );
    }

    #[test]
    fn decodes_vulkan_version_number() {
        assert_eq!(
            decode_vulkan_version(4_206_592),
            VulkanVersion::new(1, 3, 0)
        );
    }

    #[test]
    fn verifies_artifact_hashes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("artifact");
        fs::write(&path, b"limen").unwrap();
        let artifact = RuntimeArtifact {
            path,
            sha256: "96ad72da603bfdffc6d04b3b6a22f9f90b546d1ced158ec3671d46e672457255".to_owned(),
        };
        assert!(verify_artifacts(&[artifact]).is_empty());
    }

    #[test]
    fn knows_which_planned_paths_need_a_vulkan_probe() {
        assert!(backend_uses_vulkan(GraphicsBackend::VenusKosmicKrisp));
        assert!(backend_uses_vulkan(GraphicsBackend::ZinkVenusMoltenVk));
        assert!(backend_uses_vulkan(GraphicsBackend::Lavapipe));
        assert!(!backend_uses_vulkan(GraphicsBackend::VirglAngle));
        assert!(!backend_uses_vulkan(GraphicsBackend::LlvmPipe));
        assert!(!backend_uses_vulkan(GraphicsBackend::NeptuneDxmt));
    }

    #[test]
    fn maps_host_specific_vulkan_backends_to_the_boot_lane() {
        assert_eq!(
            backend_host_vulkan_lane(GraphicsBackend::VenusMoltenVk),
            Some("moltenvk")
        );
        assert_eq!(
            backend_host_vulkan_lane(GraphicsBackend::ZinkVenusKosmicKrisp),
            Some("kosmickrisp")
        );
        assert_eq!(backend_host_vulkan_lane(GraphicsBackend::Lavapipe), None);
    }

    #[test]
    fn each_venus_backend_names_its_own_probe_lane() {
        for (backend, lane) in [
            (GraphicsBackend::VenusMoltenVk, "moltenvk"),
            (GraphicsBackend::VenusKosmicKrisp, "kosmickrisp"),
        ] {
            assert_eq!(backend_host_vulkan_lane(backend), Some(lane));
        }
    }

    #[test]
    fn refuses_unsigned_or_modified_manifests_before_probe() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let manifest = b"schema_version = 1\nid = \"test\"\n";
        let signature = RuntimeManifestSignature::sign(manifest, "test", &key)
            .to_toml()
            .unwrap();
        let public_key = encode_manifest_public_key(&key.verifying_key());
        verify_runtime_manifest_signature_with_trust(manifest, &signature, "test", &public_key)
            .unwrap();
        assert!(
            verify_runtime_manifest_signature_with_trust(
                b"schema_version = 1\nid = \"changed\"\n",
                &signature,
                "test",
                &public_key,
            )
            .is_err()
        );
        assert!(
            verify_runtime_manifest_signature_with_trust(manifest, "", "test", &public_key)
                .is_err()
        );
    }
}
