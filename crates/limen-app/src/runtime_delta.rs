//! Optional signed delivery of a new seed from immutable old seed bytes.
//!
//! No machine disk is opened. A signed delta envelope binds its target manifest
//! and every range patch; reconstruction must reproduce the target seed archive
//! exactly before the normal atomic runtime publication. Missing references,
//! insufficient workspace and failed deltas use the full-package path.
use super::{
    GUEST_SEED_PATH, INITRD_PATH, KERNEL_PATH, MANIFEST_NAME, NOTICES_PATH, RUNTIME_FORMAT_VERSION,
    RuntimeDelta, RuntimeRequirement, RuntimeResources, RuntimeStore, sha256_file_with_control,
    validate_extracted_runtime, validate_sha256,
};
use crate::{
    archive_tool::{tar_command, tool_command},
    setup_control::{SetupControl, SetupProgress},
    storage_capacity::{INSTALL_MARGIN_BYTES, require_available_bytes},
};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

const MAX_RAW: u64 = 128 * 1024_u64.pow(3);
const MAX_SEGMENT: u64 = 1024_u64.pow(3);
const POLICY: &str = "gnu-tar-zstd-9-long27-v2";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    format_version: u32,
    seed_policy: String,
    from_seed_sha256: String,
    target_package_sha256: String,
    raw_size: u64,
    segment_size: u64,
    source_sparse_bytes: u64,
    target_sparse_bytes: u64,
    chunks: Vec<Chunk>,
    /// Envelope members accepted by the structured preflight.
    #[serde(skip)]
    archive: crate::archive_preflight::ArchiveSummary,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunk {
    path: String,
    sha256: String,
    size: u64,
    old_sha256: String,
    new_sha256: String,
    raw_size: u64,
}

impl RuntimeDelta {
    pub(super) fn download_requirement(&self, version: &str) -> RuntimeRequirement {
        RuntimeRequirement {
            format_version: RUNTIME_FORMAT_VERSION,
            runtime_version: version.to_owned(),
            package_url: self.url.clone(),
            package_sha256: self.sha256.clone(),
            package_size: self.size,
            package_parts: self.parts.clone(),
            package_delta: None,
        }
    }
}

impl RuntimeStore {
    pub(super) fn try_delta(&self, control: &SetupControl) -> Result<Option<RuntimeResources>> {
        let Some(delta) = &self.requirement.package_delta else {
            return Ok(None);
        };
        let source = self.root.join(format!("5-{}", delta.from_package_sha256));
        if !fs::symlink_metadata(&source).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            return Ok(None);
        }
        let old = source.join(GUEST_SEED_PATH);
        let result = (|| {
            control.check_cancelled()?;
            require_available_bytes(&self.root, delta.workspace_bytes, "update Limen")?;
            require_available_bytes(
                &self.cache,
                delta.size.saturating_add(INSTALL_MARGIN_BYTES),
                "download Limen",
            )?;
            if fs::symlink_metadata(&old)?.file_type().is_symlink()
                || sha256_file_with_control(&old, control)? != delta.from_seed_sha256
            {
                bail!("delta reference changed");
            }
            let download = Self {
                root: self.root.clone(),
                cache: self.cache.clone(),
                requirement: delta.download_requirement(&self.requirement.runtime_version),
            };
            let envelope = download.ensure_cached_package(control)?;
            let runtime = self.apply_delta(&old, &envelope, delta, control)?;
            fs::remove_file(envelope)?;
            Ok(runtime)
        })();
        match result {
            Ok(runtime) => Ok(Some(runtime)),
            Err(error) => {
                control.check_cancelled()?;
                control.log(&format!("Delta unavailable; using full package: {error:#}"));
                Ok(None)
            }
        }
    }

    fn apply_delta(
        &self,
        old: &Path,
        envelope: &Path,
        delta: &RuntimeDelta,
        control: &SetupControl,
    ) -> Result<RuntimeResources> {
        let index = Index::read(envelope, &self.requirement, delta, control)?;
        let workspace = tempfile::Builder::new()
            .prefix(".install-delta-")
            .tempdir_in(&self.root)?;
        fs::write(workspace.path().join(".limen-install-staging"), b"1\n")?;
        let mut extract = tar_command()?;
        extract
            .arg("-xf")
            .arg(envelope)
            .arg("-C")
            .arg(workspace.path());
        crate::archive_preflight::bounded_extraction(&mut extract, &index.archive);
        let extracted = control.run(&mut extract, None)?;
        if !extracted.status.success() {
            bail!("could not extract runtime delta");
        }
        let payload = index.reconstruct(old, workspace.path(), control)?;
        validate_extracted_runtime(&payload, &self.requirement.runtime_version, true, control)?;
        let staging = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&self.root)?;
        fs::rename(&payload, staging.path())?;
        fs::write(staging.path().join(".limen-install-staging"), b"1\n")?;
        control.log("Delta reconstructed and verified every target file against the signed delivery manifest");
        self.publish_staged_runtime(staging, control)
    }
}

impl Index {
    fn read(
        envelope: &Path,
        requirement: &RuntimeRequirement,
        delta: &RuntimeDelta,
        control: &SetupControl,
    ) -> Result<Self> {
        // All publisher paths are short fixed ASCII names. Reject links,
        // directories, special entries, duplicate names, traversal and more
        // expanded bytes than the signed workspace before tar creates anything.
        let summary = crate::archive_preflight::preflight(
            envelope,
            &crate::archive_preflight::ArchiveLimits {
                max_entries: 4096,
                max_expanded_bytes: delta.workspace_bytes,
                max_depth: 8,
                allow_directories: false,
                allow_links: false,
            },
            control,
        )
        .context("could not inspect runtime delta")?;
        let mut names = BTreeSet::new();
        for name in summary.names() {
            super::validate_relative_member(name)?;
            if !names.insert(name.to_owned()) {
                bail!("duplicate delta member");
            }
        }
        let index_output = control.run(
            tar_command()?.arg("-xOf").arg(envelope).arg("index.json"),
            None,
        )?;
        if !index_output.status.success() || index_output.stdout.len() > 1024 * 1024 {
            bail!("invalid delta index");
        }
        let mut index: Index = serde_json::from_slice(&index_output.stdout)?;
        index.archive = summary;
        index.validate(requirement, delta)?;
        let mut expected = BTreeSet::from(["index.json".to_owned()]);
        for name in [MANIFEST_NAME, KERNEL_PATH, INITRD_PATH] {
            expected.insert(format!("target/{name}"));
        }
        if names.contains(&format!("target/{NOTICES_PATH}")) {
            expected.insert(format!("target/{NOTICES_PATH}"));
        }
        expected.extend(index.chunks.iter().map(|c| c.path.clone()));
        if names != expected {
            bail!("unexpected or missing delta member");
        }
        Ok(index)
    }

    fn reconstruct(
        &self,
        old: &Path,
        workspace: &Path,
        control: &SetupControl,
    ) -> Result<std::path::PathBuf> {
        let source_raw = workspace.join("source.ext4");
        let mut source_file = File::create(&source_raw)?;
        let mut command = tar_command()?;
        command.arg("-xOf").arg(old).arg("runtime-root.ext4");
        control.set_progress(SetupProgress::Installing);
        control.stream_stdout(&mut command, |stream| {
            sparse_copy(
                stream,
                &mut source_file,
                self.raw_size,
                self.source_sparse_bytes,
                control,
            )
            .map(|_| ())
        })?;
        let target_tar = workspace.join("target-seed.tar");
        let mut target = File::create(&target_tar)?;
        target.write_all(&seed_header(self.raw_size))?;
        let mut source = File::open(&source_raw)?;
        let reference = workspace.join("reference.part");
        let mut target_budget = self.target_sparse_bytes;
        for (number, chunk) in self.chunks.iter().enumerate() {
            control.check_cancelled()?;
            let patch = workspace.join(&chunk.path);
            if fs::symlink_metadata(&patch)?.len() != chunk.size
                || sha256_file_with_control(&patch, control)? != chunk.sha256
            {
                bail!("delta chunk checksum mismatch");
            }
            source.seek(SeekFrom::Start(u64::try_from(number)? * self.segment_size))?;
            let mut part = File::create(&reference)?;
            let (old_hash, _) = sparse_copy(
                (&mut source).take(chunk.raw_size),
                &mut part,
                chunk.raw_size,
                chunk.raw_size,
                control,
            )?;
            if old_hash != chunk.old_sha256 {
                bail!("delta source range mismatch");
            }
            let mut decode = tool_command("zstd")?;
            decode
                .args(["-qdc", "--memory=2048MiB"])
                .arg(format!("--patch-from={}", reference.display()))
                .arg(&patch);
            let (hash, written) = control.stream_stdout(&mut decode, |stream| {
                sparse_copy(stream, &mut target, chunk.raw_size, target_budget, control)
            })?;
            target_budget = target_budget
                .checked_sub(written)
                .context("delta workspace bound exceeded")?;
            if hash != chunk.new_sha256 {
                bail!("delta target range mismatch");
            }
        }
        let tar_bytes = (self.raw_size + 512 + 1024).div_ceil(10240) * 10240;
        target.set_len(tar_bytes)?;
        target.sync_all()?;
        drop(target);
        // Source and per-range dictionaries aren't needed during recompression.
        drop(source);
        drop(source_file);
        fs::remove_file(&source_raw)?;
        fs::remove_file(&reference)?;
        let payload = workspace.join("target");
        fs::create_dir_all(payload.join("guest-seed"))?;
        let seed = payload.join(GUEST_SEED_PATH);
        let mut encode = tool_command("/bin/sh")?;
        // Positional parameters keep every path out of shell source. Reading
        // stdin reproduces the builder's unknown-size zstd frame exactly.
        encode
            .args([
                "-c",
                "exec zstd -q -9 --long=27 -T1 -c < \"$1\" > \"$2\"",
                "limen-seed",
            ])
            .arg(&target_tar)
            .arg(&seed);
        let output = control.run(&mut encode, None)?;
        if !output.status.success() {
            bail!("could not encode reconstructed seed");
        }
        Ok(payload)
    }

    fn validate(&self, requirement: &RuntimeRequirement, delta: &RuntimeDelta) -> Result<()> {
        if self.format_version != 1
            || self.seed_policy != POLICY
            || self.raw_size == 0
            || self.raw_size > MAX_RAW
            || self.segment_size == 0
            || self.segment_size > MAX_SEGMENT
            || self.chunks.is_empty()
            || self.chunks.len() > 128
            || self.from_seed_sha256 != delta.from_seed_sha256
            || self.target_package_sha256 != requirement.package_sha256
            || u64::try_from(self.chunks.len())? != self.raw_size.div_ceil(self.segment_size)
        {
            bail!("invalid delta identity or bounds");
        }
        let needed = self
            .source_sparse_bytes
            .checked_add(self.target_sparse_bytes)
            .and_then(|v| v.checked_add(self.segment_size))
            .and_then(|v| v.checked_add(requirement.package_size))
            .and_then(|v| v.checked_add(INSTALL_MARGIN_BYTES))
            .context("delta workspace overflow")?;
        if self.source_sparse_bytes > self.raw_size
            || self.target_sparse_bytes > self.raw_size
            || needed > delta.workspace_bytes
        {
            bail!("invalid delta workspace");
        }
        for (i, chunk) in self.chunks.iter().enumerate() {
            for hash in [&chunk.sha256, &chunk.old_sha256, &chunk.new_sha256] {
                validate_sha256(hash)?;
            }
            if chunk.path != format!("chunks/{i:03}.zst")
                || chunk.size == 0
                || chunk.size > delta.size
                || chunk.raw_size
                    != self
                        .segment_size
                        .min(self.raw_size - u64::try_from(i)? * self.segment_size)
            {
                bail!("invalid delta range");
            }
        }
        Ok(())
    }
}

fn sparse_copy(
    mut input: impl Read,
    output: &mut File,
    expected: u64,
    budget: u64,
    control: &SetupControl,
) -> Result<(String, u64)> {
    let mut bytes = 0_u64;
    let mut written = 0_u64;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        control.check_cancelled()?;
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        bytes = bytes
            .checked_add(u64::try_from(n)?)
            .context("delta output overflow")?;
        if bytes > expected {
            bail!("oversized delta output");
        }
        hash.update(&buffer[..n]);
        if buffer[..n].iter().all(|b| *b == 0) {
            output.seek(SeekFrom::Current(i64::try_from(n)?))?;
        } else {
            written += u64::try_from(n)?;
            if written > budget {
                bail!("delta sparse workspace exceeded");
            }
            output.write_all(&buffer[..n])?;
        }
    }
    if bytes != expected {
        bail!("short delta output");
    }
    let end = output.stream_position()?;
    output.set_len(end)?;
    Ok((format!("{:x}", hash.finalize()), written))
}

fn seed_header(size: u64) -> [u8; 512] {
    let mut header = [0_u8; 512];
    header[..17].copy_from_slice(b"runtime-root.ext4");
    // Mode 0600, as tools/runtime_seed.py writes it since policy v2.
    header[100..108].copy_from_slice(b"0000600\0");
    for range in [108..116, 116..124] {
        header[range].copy_from_slice(b"0000000\0");
    }
    if size < 8 * 1024_u64.pow(3) {
        header[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    } else {
        header[128..136].copy_from_slice(&size.to_be_bytes());
        header[124] = 0x80;
    }
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..265].copy_from_slice(b"ustar  \0");
    let checksum: u32 = header.iter().map(|b| u32::from(*b)).sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    header
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/tests/runtime_delta_fixture.py");
        let output = Command::new("python3")
            .arg(script)
            .arg(root.path())
            .env_remove("DISPLAY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        root
    }
    fn requirement(root: &Path, name: &str) -> RuntimeRequirement {
        serde_json::from_slice(&fs::read(root.join(format!("{name}-requirement.json"))).unwrap())
            .unwrap()
    }
    fn store(root: &Path, record: RuntimeRequirement) -> RuntimeStore {
        RuntimeStore::new(&root.join("support"), &root.join("cache"), record).unwrap()
    }

    #[test]
    fn delta_reconstructs_exact_seed_when_full_download_is_unavailable() {
        let fixture = fixture();
        let root = fixture.path();
        let old = store(root, requirement(root, "old"));
        old.ensure_installed().unwrap();
        let old_seed = fs::read(old.installed_path().join(GUEST_SEED_PATH)).unwrap();
        fs::rename(
            root.join("new.tar.zst"),
            root.join("unavailable-full.tar.zst"),
        )
        .unwrap();
        let new = store(root, requirement(root, "delta"));
        let control = SetupControl::with_log(&root.join("logs")).unwrap();
        let result = new
            .ensure_installed_with_control(&control)
            .unwrap_or_else(|error| {
                panic!(
                    "{error:#}\n{}",
                    fs::read_to_string(control.log_path().unwrap()).unwrap()
                );
            });
        assert_eq!(
            fs::read(result.guest_seed()).unwrap(),
            fs::read(root.join("new").join(GUEST_SEED_PATH)).unwrap()
        );
        assert_eq!(
            fs::read(old.installed_path().join(GUEST_SEED_PATH)).unwrap(),
            old_seed
        );
        assert!(new.installed().unwrap().is_some());
        assert!(!fs::read_dir(&new.root).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".install-")
        }));
    }

    #[test]
    fn unavailable_reference_and_damaged_delta_fall_back_without_changing_old_files() {
        let fixture = fixture();
        let root = fixture.path();
        let old = store(root, requirement(root, "old"));
        old.ensure_installed().unwrap();
        let mut record = requirement(root, "delta");
        let delta = root.join("delta.tar.zst");
        let mut bytes = fs::read(&delta).unwrap();
        bytes[0] ^= 1;
        fs::write(delta, bytes).unwrap();
        let new = store(root, record.clone());
        new.ensure_installed().unwrap();
        assert!(old.installed().unwrap().is_some());
        assert!(new.installed().unwrap().is_some());
        // Fresh installations have no old immutable image and skip delta I/O.
        record.package_delta.as_mut().unwrap().from_package_sha256 = "a".repeat(64);
        let other =
            RuntimeStore::new(&root.join("fresh"), &root.join("fresh-cache"), record).unwrap();
        assert!(other.ensure_installed().is_ok());
    }

    #[test]
    fn signed_index_still_rejects_bad_ranges_and_target_identity() {
        let fixture = fixture();
        let root = fixture.path();
        let record = requirement(root, "delta");
        let delta = record.package_delta.as_ref().unwrap();
        let control = SetupControl::default();
        let mut index = Index::read(&root.join("delta.tar.zst"), &record, delta, &control).unwrap();
        index.chunks[0].path = "../../escape".to_owned();
        assert!(index.validate(&record, delta).is_err());
        index.chunks[0].path = "chunks/000.zst".to_owned();
        index.target_package_sha256 = "0".repeat(64);
        assert!(index.validate(&record, delta).is_err());
        index
            .target_package_sha256
            .clone_from(&record.package_sha256);
        index.source_sparse_bytes = index.raw_size + 1;
        assert!(index.validate(&record, delta).is_err());
        index.source_sparse_bytes = 0;
        index.raw_size = u64::MAX;
        assert!(index.validate(&record, delta).is_err());
    }

    #[test]
    fn archive_paths_with_spaces_cannot_hide_traversal() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("bad.tar.zst");
        let output=Command::new("python3").args(["-c",
            "import io,tarfile,subprocess,sys; p=sys.argv[1]; t=tarfile.open(p+'.tar','w'); h=tarfile.TarInfo('../../escape target/kernel/Image'); h.size=1; t.addfile(h,io.BytesIO(b'x')); t.close(); subprocess.run(['zstd','-q',p+'.tar','-o',p],check=True)"])
            .arg(&archive).env_remove("DISPLAY").output().unwrap();
        assert!(output.status.success());
        let delta = RuntimeDelta {
            from_package_sha256: "a".repeat(64),
            from_seed_sha256: "b".repeat(64),
            url: "file:///unused".to_owned(),
            sha256: "c".repeat(64),
            size: 1,
            workspace_bytes: 1024,
            parts: Vec::new(),
        };
        assert!(
            Index::read(
                &archive,
                &delta.download_requirement("5"),
                &delta,
                &SetupControl::default()
            )
            .is_err()
        );
        assert!(!root.path().join("escape").exists());
    }

    #[test]
    fn canonical_header_matches_python_for_small_and_32_gib_seeds() {
        for size in [1024_u64.pow(2), 32 * 1024_u64.pow(3)] {
            let output=Command::new("python3").args(["-c",
                "import sys,tarfile; h=tarfile.TarInfo('runtime-root.ext4'); h.mode=0o600; h.size=int(sys.argv[1]); sys.stdout.buffer.write(h.tobuf(tarfile.GNU_FORMAT))"])
                .arg(size.to_string()).env_remove("DISPLAY").output().unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, seed_header(size));
        }
    }

    #[test]
    fn sparse_ranges_enforce_output_and_allocation_bounds() {
        let root = tempfile::tempdir().unwrap();
        let mut file = File::create(root.path().join("range")).unwrap();
        let control = SetupControl::default();
        assert!(sparse_copy(&b"too long"[..], &mut file, 2, 2, &control).is_err());
        assert!(sparse_copy(&b"short"[..], &mut file, 20, 20, &control).is_err());
        assert!(sparse_copy(&b"data"[..], &mut file, 4, 0, &control).is_err());
        file.set_len(0).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        assert!(sparse_copy(&[0_u8; 4096][..], &mut file, 4096, 0, &control).is_ok());
        assert_eq!(file.metadata().unwrap().len(), 4096);
    }
}
