//! Explicit, fail-closed developer preparation using the product installer and migration.
use crate::{
    bundle_resources::BundleResources,
    disk_store::DiskStore,
    runtime_store::{RuntimeRequirement, RuntimeStore},
};
use anyhow::{Result, ensure};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Prepare without booting, so preserved state can be checked offline.
///
/// # Errors
/// Missing/extra arguments, a nonexistent root or a root outside the checkout's
/// `build/results` fail before opening runtime or machine storage. There is no
/// Application Support fallback.
pub fn prepare(arguments: impl IntoIterator<Item = OsString>) -> Result<()> {
    let arguments: Vec<_> = arguments.into_iter().collect();
    ensure!(
        arguments.len() == 1,
        "requires exactly one existing absolute test root"
    );
    let root = checked_root(Path::new(&arguments[0]))?;
    let resources = BundleResources::from_executable(&std::env::current_exe()?)?;
    let requirement = RuntimeRequirement::load_bundle(&resources.runtime_requirement())?;
    let store = RuntimeStore::new(&root, &root.join("cache"), requirement)?;
    let runtime = store.ensure_installed()?;
    let disks = DiskStore::new(root)?;
    disks.prepare_default_disk_from_archive(&runtime.guest_seed(), runtime.version())?;
    if runtime.version() == "5" {
        crate::runtime_migration::refresh_5(
            &disks,
            &runtime.guest_seed(),
            &runtime.guest_seed_sha256()?,
            &crate::runtime_migration::MigrationTools {
                debugfs: resources.debugfs(),
                e2fsck: resources.e2fsck(),
            },
            &crate::setup_control::SetupControl::default(),
        )?;
    }
    println!(
        "Prepared runtime {} without starting a VM",
        runtime.version()
    );
    Ok(())
}

fn checked_root(root: &Path) -> Result<PathBuf> {
    ensure!(root.is_absolute(), "test root must be absolute");
    let root = root.canonicalize()?;
    let results = std::env::current_dir()?
        .join("build/results")
        .canonicalize()?;
    ensure!(
        root != results && root.starts_with(&results),
        "test root must be below checkout build/results"
    );
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_extra_and_relative_roots_fail_before_storage() {
        assert!(prepare([]).is_err());
        assert!(prepare(["/tmp/a".into(), "/tmp/b".into()]).is_err());
        assert!(checked_root(Path::new("relative")).is_err());
        assert!(checked_root(Path::new("/")).is_err());
    }
}
