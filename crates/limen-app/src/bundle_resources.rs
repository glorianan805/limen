//! Read-only locations inside a standard `Limen.app` bundle.
//!
//! Mutable files deliberately do not appear here. Linux runtime data is also
//! intentionally absent: it is versioned and installed below Application
//! Support by [`crate::runtime_store::RuntimeStore`].

use anyhow::{Context, Result, bail};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// Immutable resources shipped in `Limen.app/Contents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleResources {
    contents: PathBuf,
}

/// Immutable host-side graphics artifacts selected only by a catalogue stack.
///
/// These paths are never read from preferences. The controller converts this
/// bundle-owned data into a child-VMM launch environment at process creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsLaunchArtifacts {
    /// The library `VirGL` opens to acquire Vulkan entry points. This is the
    /// driver for `MoltenVK`, and the pinned loader for `KosmicKrisp`.
    pub vulkan_driver: PathBuf,
    /// An explicit ICD manifest for loader-based lanes. A direct-driver lane
    /// deliberately has no manifest, so it cannot inherit a global selection.
    pub vulkan_driver_files: Option<PathBuf>,
    pub virgl_render_server: PathBuf,
    pub dxmt_library: PathBuf,
}

impl BundleResources {
    #[must_use]
    pub fn linux_games_requirement(&self) -> PathBuf {
        self.contents.join("Resources/config/linux-games.json")
    }
    #[must_use]
    pub fn update_config(&self) -> PathBuf {
        self.contents.join("Resources/config/app-updates.json")
    }
    /// Resolve a standard app bundle from one executable under `Contents/MacOS`.
    ///
    /// # Errors
    ///
    /// Returns an error when the executable is not in the standard app-bundle
    /// layout or a required immutable resource is missing.
    pub fn from_executable(executable: &Path) -> Result<Self> {
        let macos = executable
            .parent()
            .context("app executable has no containing directory")?;
        if macos.file_name().is_none_or(|name| name != "MacOS") {
            bail!(
                "Limen executable is not under Contents/MacOS: {}",
                executable.display()
            );
        }
        let contents = macos
            .parent()
            .context("Limen MacOS directory has no Contents parent")?;
        if contents.file_name().is_none_or(|name| name != "Contents") {
            bail!(
                "Limen executable is not in a standard app bundle: {}",
                executable.display()
            );
        }
        let resources = Self {
            contents: contents.to_owned(),
        };
        for (label, path) in [
            ("graphics catalogue", resources.graphics_catalogue()),
            ("runtime requirement", resources.runtime_requirement()),
            ("ext4 recovery tool", resources.e2fsck()),
            ("VMM executable", resources.vmm()),
            ("VMM XPC service", resources.vmm_xpc_service()),
            ("VirGL render server", resources.virgl_render_server()),
            ("MoltenVK library", resources.moltenvk_library()),
            ("KosmicKrisp library", resources.kosmickrisp_library()),
            ("KosmicKrisp Vulkan loader", resources.kosmickrisp_loader()),
            (
                "KosmicKrisp ICD manifest",
                resources.kosmickrisp_icd_manifest(),
            ),
            ("DXMT library", resources.dxmt_library()),
        ] {
            ensure_regular_file(&path, label)?;
        }
        Ok(resources)
    }

    #[must_use]
    pub fn graphics_catalogue(&self) -> PathBuf {
        self.contents
            .join("Resources/config/graphics-catalogue.toml")
    }

    #[must_use]
    pub fn runtime_requirement(&self) -> PathBuf {
        self.contents
            .join("Resources/config/runtime-requirement.json")
    }

    /// The file index of this app's exact runtime seed, when the build made
    /// one. With it an in-place update never unpacks the seed image.
    #[must_use]
    pub fn runtime_seed_index(&self) -> Option<PathBuf> {
        let path = self
            .contents
            .join("Resources/config/runtime-seed-index.json.zst");
        std::fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file())
            .then_some(path)
    }

    #[must_use]
    pub fn e2fsck(&self) -> PathBuf {
        self.contents.join("Resources/ext4-tools/bin/e2fsck")
    }

    #[must_use]
    pub fn debugfs(&self) -> PathBuf {
        self.contents.join("Resources/ext4-tools/bin/debugfs")
    }

    /// Resolve and validate the fixed recovery helper shipped by this bundle.
    ///
    /// The path is never read from preferences or the environment. Symlinks are
    /// rejected so a mutable external executable cannot be smuggled through the
    /// bundle-owned resource location.
    ///
    /// # Errors
    ///
    /// Returns an error unless the helper is a non-empty executable regular
    /// file whose canonical path remains inside this bundle's `Contents` tree.
    pub fn validated_e2fsck(&self) -> Result<PathBuf> {
        let path = self.e2fsck();
        let metadata = std::fs::symlink_metadata(&path).with_context(|| {
            format!(
                "could not inspect bundled ext4 recovery tool at {}",
                path.display()
            )
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
            bail!(
                "bundled ext4 recovery tool is not a non-empty regular file: {}",
                path.display()
            );
        }
        if metadata.permissions().mode() & 0o111 == 0 {
            bail!(
                "bundled ext4 recovery tool is not executable: {}",
                path.display()
            );
        }
        let canonical_contents = std::fs::canonicalize(&self.contents).with_context(|| {
            format!(
                "could not resolve app bundle Contents at {}",
                self.contents.display()
            )
        })?;
        let canonical = std::fs::canonicalize(&path).with_context(|| {
            format!(
                "could not resolve bundled ext4 recovery tool at {}",
                path.display()
            )
        })?;
        if !canonical.starts_with(&canonical_contents) {
            bail!(
                "bundled ext4 recovery tool escaped the app bundle: {}",
                canonical.display()
            );
        }
        Ok(path)
    }

    #[must_use]
    pub fn vmm(&self) -> PathBuf {
        self.contents.join("MacOS/limen-vmm")
    }

    /// The declared, app-private XPC service that will own the VMM process.
    #[must_use]
    pub fn vmm_xpc_service(&self) -> PathBuf {
        self.contents
            .join("XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service")
    }

    #[must_use]
    pub fn virgl_render_server(&self) -> PathBuf {
        self.contents.join("MacOS/virgl_render_server")
    }

    #[must_use]
    pub fn moltenvk_library(&self) -> PathBuf {
        self.contents.join("Frameworks/libMoltenVK.dylib")
    }

    #[must_use]
    pub fn kosmickrisp_library(&self) -> PathBuf {
        self.contents.join("Frameworks/libvulkan_kosmickrisp.dylib")
    }

    #[must_use]
    pub fn kosmickrisp_loader(&self) -> PathBuf {
        self.contents.join("Frameworks/libvulkan.1.dylib")
    }

    #[must_use]
    pub fn kosmickrisp_icd_manifest(&self) -> PathBuf {
        self.contents
            .join("Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json")
    }

    #[must_use]
    pub fn dxmt_library(&self) -> PathBuf {
        self.contents.join("Frameworks/libdxmt-native.dylib")
    }

    /// Resolve the host artifacts for one catalogue-owned Vulkan lane.
    ///
    /// # Errors
    ///
    /// Returns an error for an unimplemented lane rather than allowing a
    /// caller to inherit a process-global driver choice.
    pub fn graphics_launch_artifacts(
        &self,
        host_vulkan_lane: &str,
    ) -> Result<GraphicsLaunchArtifacts> {
        let (vulkan_driver, vulkan_driver_files) = match host_vulkan_lane {
            // MoltenVK is a direct driver library; it must not inherit a
            // process-global loader configuration from another lane.
            "moltenvk" => (self.moltenvk_library(), None),
            // KosmicKrisp is an ICD. Opening it directly bypasses the loader
            // contract tested by the host smoke, so open Limen's bundled
            // loader and constrain it to Limen's bundled manifest instead.
            "kosmickrisp" => (
                self.kosmickrisp_loader(),
                Some(self.kosmickrisp_icd_manifest()),
            ),
            _ => bail!("unsupported bundled host Vulkan lane: {host_vulkan_lane}"),
        };
        ensure_regular_file(&vulkan_driver, "selected host Vulkan library")?;
        if let Some(manifest) = &vulkan_driver_files {
            ensure_regular_file(manifest, "selected host Vulkan ICD manifest")?;
        }
        Ok(GraphicsLaunchArtifacts {
            vulkan_driver,
            vulkan_driver_files,
            virgl_render_server: self.virgl_render_server(),
            dxmt_library: self.dxmt_library(),
        })
    }

    /// CGL is a separate native component. An older bundle fails explicitly
    /// rather than loading its ANGLE renderer with CGL preferences.
    ///
    /// # Errors
    /// Returns an error when the selected bundle does not carry CGL artifacts.
    pub fn cgl_launch_artifacts(&self) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let vmm = self.contents.join("MacOS/limen-vmm-cgl");
        let server = self.contents.join("MacOS/virgl_render_server-cgl");
        let libraries = self.contents.join("Frameworks/virgl-cgl");
        for (label, path) in [
            ("CGL VMM", vmm.clone()),
            ("CGL render server", server.clone()),
            ("CGL renderer", libraries.join("libvirglrenderer.1.dylib")),
            ("CGL epoxy", libraries.join("libepoxy.0.dylib")),
        ] {
            ensure_regular_file(&path, label)?;
        }
        Ok((vmm, server, libraries))
    }
}

fn ensure_regular_file(path: &Path, label: &str) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("could not inspect bundled {label} at {}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        bail!(
            "bundled {label} is not a non-empty regular file: {}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    fn write_file(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"resource").unwrap();
    }

    #[test]
    fn cgl_selection_requires_its_own_complete_artifacts() {
        let root = tempdir().unwrap();
        let resources = BundleResources {
            contents: root.path().to_owned(),
        };
        // Existing ANGLE artifacts must not satisfy a CGL selection.
        write_file(&root.path().join("MacOS/limen-vmm"));
        write_file(&root.path().join("Frameworks/libvirglrenderer.1.dylib"));
        assert!(resources.cgl_launch_artifacts().is_err());
        for path in [
            "MacOS/limen-vmm-cgl",
            "MacOS/virgl_render_server-cgl",
            "Frameworks/virgl-cgl/libvirglrenderer.1.dylib",
            "Frameworks/virgl-cgl/libepoxy.0.dylib",
        ] {
            write_file(&root.path().join(path));
        }
        let (vmm, server, libraries) = resources.cgl_launch_artifacts().unwrap();
        assert_eq!(vmm, root.path().join("MacOS/limen-vmm-cgl"));
        assert_eq!(server, root.path().join("MacOS/virgl_render_server-cgl"));
        assert_eq!(libraries, root.path().join("Frameworks/virgl-cgl"));
    }

    #[test]
    fn resolves_only_a_complete_standard_bundle() {
        let directory = tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let contents = executable.parent().unwrap().parent().unwrap();
        for path in [
            contents.join("Resources/config/graphics-catalogue.toml"),
            contents.join("Resources/config/runtime-requirement.json"),
            contents.join("Resources/ext4-tools/bin/e2fsck"),
            contents.join("MacOS/limen-vmm"),
            contents.join("XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service"),
            contents.join("MacOS/virgl_render_server"),
            contents.join("Frameworks/libMoltenVK.dylib"),
            contents.join("Frameworks/libvulkan_kosmickrisp.dylib"),
            contents.join("Frameworks/libvulkan.1.dylib"),
            contents.join("Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json"),
            contents.join("Frameworks/libdxmt-native.dylib"),
        ] {
            write_file(&path);
        }
        let resources = BundleResources::from_executable(&executable).unwrap();
        assert_eq!(
            resources.runtime_requirement(),
            contents.join("Resources/config/runtime-requirement.json")
        );
        assert_eq!(
            resources.e2fsck(),
            contents.join("Resources/ext4-tools/bin/e2fsck")
        );
        assert_eq!(
            resources
                .graphics_launch_artifacts("kosmickrisp")
                .unwrap()
                .vulkan_driver,
            contents.join("Frameworks/libvulkan.1.dylib")
        );
        assert_eq!(
            resources
                .graphics_launch_artifacts("kosmickrisp")
                .unwrap()
                .vulkan_driver_files,
            Some(contents.join("Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json"))
        );
        assert!(
            resources
                .graphics_launch_artifacts("unimplemented")
                .is_err()
        );
        assert!(
            !contents.join("Resources/runtime").exists(),
            "Limen.app must not contain the Linux runtime"
        );
    }

    #[test]
    fn refuses_a_checkout_executable_path() {
        assert!(BundleResources::from_executable(Path::new("/tmp/Limen")).is_err());
    }

    #[test]
    fn recovery_helper_must_be_executable_and_cannot_be_a_symlink() {
        let directory = tempdir().unwrap();
        let executable = directory.path().join("Limen.app/Contents/MacOS/Limen");
        let contents = executable.parent().unwrap().parent().unwrap();
        for path in [
            contents.join("Resources/config/graphics-catalogue.toml"),
            contents.join("Resources/config/runtime-requirement.json"),
            contents.join("Resources/ext4-tools/bin/e2fsck"),
            contents.join("MacOS/limen-vmm"),
            contents.join("XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service"),
            contents.join("MacOS/virgl_render_server"),
            contents.join("Frameworks/libMoltenVK.dylib"),
            contents.join("Frameworks/libvulkan_kosmickrisp.dylib"),
            contents.join("Frameworks/libvulkan.1.dylib"),
            contents.join("Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json"),
            contents.join("Frameworks/libdxmt-native.dylib"),
        ] {
            write_file(&path);
        }
        let resources = BundleResources::from_executable(&executable).unwrap();
        let helper = resources.e2fsck();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(resources.validated_e2fsck().is_err());

        std::fs::remove_file(&helper).unwrap();
        let external = directory.path().join("external-e2fsck");
        std::fs::write(&external, b"external").unwrap();
        std::fs::set_permissions(&external, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&external, &helper).unwrap();
        assert!(resources.validated_e2fsck().is_err());
    }
}
