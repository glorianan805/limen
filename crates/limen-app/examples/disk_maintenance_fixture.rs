//! Explicit offline fixture runner. It can write only this task's disposable
//! root, and can clone only the stopped validation reference. Boots are owned
//! by the external harness so it can check host VM ownership before each one.

use anyhow::{Context, Result, bail};
use limen_app::{
    bundle_resources::BundleResources,
    disk_recovery_service::{
        DiskRecoveryOperation, DiskRecoveryService, RecoveryDestinationPolicy,
    },
    disk_store::DiskStore,
    runtime_migration::{MigrationTools, refresh_5},
    setup_control::SetupControl,
    vm_controller::VmController,
};
use limen_disk_lease::{DiskAccess, DiskReuseState, DiskSession};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

fn hash_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hash.update(&buffer[..size]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[allow(clippy::too_many_lines)] // Two explicit fixture operations; keeping safety guards beside their writes.
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if args.len() != 5 {
        bail!("usage: disk_maintenance_fixture upgrade|recover ROOT SOURCE SEED TOOLS");
    }
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let root = args[1].canonicalize()?;
    if !root.starts_with(project.join("build/results/disk-20261015")) {
        bail!("fixture root is outside this task");
    }
    let disks = DiskStore::new(root.join("support"))?;
    let disk = disks.default_disk_path();
    let tools = MigrationTools {
        debugfs: args[4].join("dev-bin/debugfs"),
        e2fsck: args[4].join("bin/e2fsck"),
    };
    if args[0] == Path::new("upgrade") {
        if disk.exists() {
            bail!("fixture disk already exists; refusing to overwrite it");
        }
        let source = args[2].canonicalize()?;
        if !source.starts_with(project.join("build/results/validation-machine")) {
            bail!("unapproved source disk");
        }
        let lease = DiskSession::acquire(&source, DiskAccess::ReadOnly)?;
        if lease.reuse_state()? != DiskReuseState::Reusable {
            bail!("reference is quarantined");
        }
        let before = fs::metadata(&source)?;
        fs::create_dir_all(disk.parent().context("disk parent")?)?;
        if !Command::new("/bin/cp")
            .arg("-c")
            .arg(&source)
            .arg(&disk)
            .status()?
            .success()
        {
            bail!("fixture APFS clone failed");
        }
        fs::write(
            disks.default_machine_record_path(),
            b"{\"format_version\":1,\"source_runtime_version\":\"5\"}\n",
        )?;
        let inode = fs::metadata(&disk)?.ino();
        let hash = hash_file(&args[3])?;
        let control = SetupControl::with_log(&root.join("logs"))?;
        refresh_5(&disks, &args[3], &hash, &tools, &control)?;
        if disk != disks.default_disk_path() || inode != fs::metadata(&disk)?.ino() {
            bail!("update replaced the disk");
        }
        lease.validate_identity()?;
        if before.modified()? != fs::metadata(&source)?.modified()? {
            bail!("reference changed during test");
        }
        println!(
            "{}",
            serde_json::json!({"operation":"upgrade", "disk":disk,"inode":inode,"same_disk":true,"source_unchanged":true,"setup_log":control.log_path()})
        );
    } else if args[0] == Path::new("recover") {
        let mut session = DiskSession::acquire(&disk, DiskAccess::Writable)?;
        session.activate_mutable()?;
        let output = Command::new(&tools.debugfs)
            .args(["-w", "-R", "set_super_value free_blocks_count 0"])
            .arg(&disk)
            .output()?;
        if !output.status.success() {
            bail!("fixture corruption command failed");
        }
        fs::File::open(&disk)?.sync_all()?;
        session.finish_uncertain();
        let bundle = root.join("recovery-fixture.app/Contents");
        // These placeholders satisfy resource discovery only. This harness
        // never loads a renderer or claims to qualify a shipping app bundle.
        for name in [
            "MacOS/Limen",
            "MacOS/limen-vmm",
            "MacOS/virgl_render_server",
            "XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service",
            "Resources/config/graphics-catalogue.toml",
            "Resources/config/runtime-requirement.json",
            "Frameworks/libMoltenVK.dylib",
            "Frameworks/libvulkan_kosmickrisp.dylib",
            "Frameworks/libvulkan.1.dylib",
            "Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json",
            "Frameworks/libdxmt-native.dylib",
        ] {
            let path = bundle.join(name);
            fs::create_dir_all(path.parent().context("resource parent")?)?;
            fs::write(path, b"fixture placeholder")?;
        }
        let bin = bundle.join("Resources/ext4-tools/bin");
        fs::create_dir_all(&bin)?;
        for name in ["e2fsck", "e2image"] {
            fs::copy(args[4].join("bin").join(name), bin.join(name))?;
        }
        let resources = BundleResources::from_executable(&bundle.join("MacOS/Limen"))?;
        let recovery = DiskRecoveryService::new(
            &resources,
            RecoveryDestinationPolicy::app_owned(root.join("recovery"))?,
        )?;
        let inode = fs::metadata(&disk)?.ino();
        let result = recovery.run(
            DiskRecoveryOperation::Recover,
            &VmController::new().recovery_target(&disks)?,
            |_| {},
        )?;
        if inode != fs::metadata(&disk)?.ino()
            || !result.quarantine_cleared
            || result.recovery_copy.is_some()
        {
            bail!("recovery did not finish in place");
        }
        println!(
            "{}",
            serde_json::json!({"operation":"recover","disk":disk,"inode":inode,"same_disk":true,"precheck":result.pre_check_status,"repair":result.repair_status,"postcheck":result.post_check_status,"metadata":result.metadata_backup,"record":result.record_path})
        );
    } else {
        bail!("unknown fixture operation");
    }
    Ok(())
}
