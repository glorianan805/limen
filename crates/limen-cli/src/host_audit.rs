use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

const LIPO: &str = "/usr/bin/lipo";
const OTOOL: &str = "/usr/bin/otool";
const FILE: &str = "/usr/bin/file";

#[derive(Debug, Serialize)]
pub(crate) struct HostArtifactReport {
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) artifacts: Vec<HostArtifact>,
    pub(crate) native: bool,
    pub(crate) problems: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct HostArtifact {
    pub(crate) path: PathBuf,
    pub(crate) kind: String,
    pub(crate) architectures: Vec<String>,
    pub(crate) dependencies: Vec<String>,
    pub(crate) architecture_exception: Option<String>,
}

pub(crate) fn audit(roots: &[PathBuf]) -> Result<HostArtifactReport> {
    if roots.is_empty() {
        bail!("provide at least one host artifact or bundle directory");
    }
    require_tool(LIPO)?;
    require_tool(OTOOL)?;
    require_tool(FILE)?;

    let mut candidates = BTreeSet::new();
    for root in roots {
        collect_files(root, &mut candidates)?;
    }

    let mut artifacts = Vec::new();
    let mut problems = Vec::new();
    for path in candidates {
        let Some(architectures) = architectures(&path)? else {
            continue;
        };
        let architecture_exception = match msc_architecture_exception(&path, &architectures) {
            Ok(exception) => exception,
            Err(error) => {
                problems.push(format!("{}: {error:#}", path.display()));
                None
            }
        };
        if architecture_exception.is_none()
            && !architectures.iter().all(|arch| is_native_arm64(arch))
        {
            problems.push(format!(
                "{} contains unsupported architecture(s): {}",
                path.display(),
                architectures.join(", ")
            ));
        }
        artifacts.push(HostArtifact {
            kind: file_kind(&path)?,
            dependencies: dependencies(&path)?,
            path,
            architectures,
            architecture_exception,
        });
    }

    if artifacts.is_empty() {
        problems.push("no Mach-O artifacts found in the requested paths".to_owned());
    }
    Ok(HostArtifactReport {
        roots: roots.to_vec(),
        native: problems.is_empty(),
        artifacts,
        problems,
    })
}

fn msc_architecture_exception(path: &Path, architectures: &[String]) -> Result<Option<String>> {
    if path.file_name().and_then(|name| name.to_str()) != Some("libmetalirconverter.dylib") {
        return Ok(None);
    }
    // The host staging and signed app layouts are the only accepted locations.
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    if !matches!(parent, Some("lib" | "Frameworks")) {
        bail!("Metal Shader Converter is outside the driver lib/ or app Frameworks/ directory");
    }
    let found = architectures
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if found != BTreeSet::from(["arm64", "x86_64"]) || architectures.len() != 2 {
        bail!("Metal Shader Converter must preserve both original architecture slices");
    }
    let pin: serde_json::Value =
        serde_json::from_str(include_str!("../../../config/metal-shader-converter.json"))?;
    let expected = pin["files"]["lib/libmetalirconverter.dylib"]["sha256"]
        .as_str()
        .context("converter pin has no SHA-256")?;
    let expected_size = pin["files"]["lib/libmetalirconverter.dylib"]["size"]
        .as_u64()
        .context("converter pin has no size")?;
    if fs::metadata(path)?.len() != expected_size || sha256_file(path)? != expected {
        bail!("Metal Shader Converter does not match the exact approved SHA-256");
    }
    successful_output(
        Command::new("/usr/bin/codesign")
            .args([
                "--verify",
                "--strict",
                "--all-architectures",
                "-R",
                "=anchor apple",
            ])
            .arg(path),
    )?;
    if sha256_file(path)? != expected {
        bail!("Metal Shader Converter changed during signature validation");
    }
    Ok(Some(format!(
        "converter distribution policy: unmodified Apple-signed converter, ARM64 execution; SHA-256 {expected}"
    )))
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut input = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn collect_files(path: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        let target = path
            .canonicalize()
            .with_context(|| format!("could not resolve symlink {}", path.display()))?;
        if target.is_file() {
            files.insert(target);
        }
        return Ok(());
    }
    if metadata.is_file() {
        files.insert(
            path.canonicalize()
                .with_context(|| format!("could not resolve {}", path.display()))?,
        );
        return Ok(());
    }
    if !metadata.is_dir() {
        return Ok(());
    }

    let mut entries = fs::read_dir(path)
        .with_context(|| format!("could not read directory {}", path.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        collect_files(&entry.path(), files)?;
    }
    Ok(())
}

fn architectures(path: &Path) -> Result<Option<Vec<String>>> {
    let output = Command::new(LIPO)
        .arg("-archs")
        .arg(path)
        .output()
        .with_context(|| format!("could not run {LIPO}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let architectures = String::from_utf8(output.stdout)
        .context("lipo returned non-UTF-8 architecture output")?
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if architectures.is_empty() {
        return Ok(None);
    }
    Ok(Some(architectures))
}

fn dependencies(path: &Path) -> Result<Vec<String>> {
    let output = Command::new(OTOOL)
        .arg("-L")
        .arg(path)
        .output()
        .with_context(|| format!("could not run {OTOOL}"))?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8(output.stdout).context("otool returned non-UTF-8 output")?;
    Ok(parse_dependencies(&text))
}

fn file_kind(path: &Path) -> Result<String> {
    let output = successful_output(Command::new(FILE).arg("-b").arg(path))?;
    let text = String::from_utf8(output.stdout).context("file returned non-UTF-8 output")?;
    text.lines()
        .next()
        .map(str::trim)
        .map(str::to_owned)
        .context("file returned no description")
}

fn require_tool(path: &str) -> Result<()> {
    if !Path::new(path).is_file() {
        bail!("required macOS developer tool is missing: {path}");
    }
    Ok(())
}

fn successful_output(command: &mut Command) -> Result<Output> {
    let description = format!("{command:?}");
    let output = command
        .output()
        .with_context(|| format!("could not run {description}"))?;
    if !output.status.success() {
        bail!(
            "{description} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

fn is_native_arm64(architecture: &str) -> bool {
    matches!(architecture, "arm64" | "arm64e")
}

fn parse_dependencies(output: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut dependencies = Vec::new();
    for line in output.lines().skip(1) {
        let line = line.trim();
        let Some(end) = line.find(" (compatibility version") else {
            continue;
        };
        let dependency = line[..end].to_owned();
        if seen.insert(dependency.clone()) {
            dependencies.push(dependency);
        }
    }
    dependencies
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn accepts_only_native_arm_architectures() {
        assert!(is_native_arm64("arm64"));
        assert!(is_native_arm64("arm64e"));
        assert!(!is_native_arm64("x86_64"));
        assert!(!is_native_arm64("i386"));
    }

    #[test]
    fn converter_exception_requires_exact_location_slices_and_bytes() {
        let directory = tempdir().unwrap();
        let name = "libmetalirconverter.dylib";
        let path = directory.path().join(name);
        let universal = vec!["arm64".to_owned(), "x86_64".to_owned()];
        fs::write(&path, b"not the pinned converter").unwrap();
        assert!(msc_architecture_exception(&path, &universal).is_err());
        let lib = directory.path().join("lib");
        fs::create_dir(&lib).unwrap();
        let path = lib.join(name);
        fs::write(&path, b"not the pinned converter").unwrap();
        assert!(msc_architecture_exception(&path, &universal).is_err());
        assert!(msc_architecture_exception(&path, &["arm64".to_owned()]).is_err());
        assert!(
            msc_architecture_exception(&lib.join("other.dylib"), &universal)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn hashes_file_contents() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("data");
        fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_otool_dependencies() {
        let output = concat!(
            "/tmp/Limen:\n",
            "\t@rpath/libdxmt-native.dylib (compatibility version 0.0.0, current version 0.0.0)\n",
            "\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1359.0.0)\n",
        );
        assert_eq!(
            parse_dependencies(output),
            vec!["@rpath/libdxmt-native.dylib", "/usr/lib/libSystem.B.dylib"]
        );
    }

    #[test]
    fn follows_explicit_file_symlinks() {
        let directory = tempdir().unwrap();
        let target = directory.path().join("target");
        let link = directory.path().join("link");
        fs::write(&target, b"artifact").unwrap();
        symlink(&target, &link).unwrap();
        let mut files = BTreeSet::new();
        collect_files(&link, &mut files).unwrap();
        assert_eq!(files, BTreeSet::from([target.canonicalize().unwrap()]));
    }
}
