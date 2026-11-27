#![cfg(target_os = "macos")]

use limen_app::{
    disk_store::DiskStore,
    runtime_migration::{
        MigrationTools, migrate_4_to_5, refresh_5, refresh_5_indexed, write_seed_index,
    },
    setup_control::SetupControl,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::{TempDir, tempdir_in};

#[test]
#[ignore = "requires an approved stopped validation reference and disposable test root; correctness only"]
fn refreshes_a_128gib_clone_without_touching_the_reference() {
    use limen_disk_lease::{DiskAccess, DiskReuseState, DiskSession};
    let source = required("LIMEN_MIGRATION_LARGE_SOURCE")
        .canonicalize()
        .unwrap();
    let approved = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../build/results/validation-machine")
        .canonicalize()
        .unwrap();
    assert!(source.starts_with(approved));
    let lease = DiskSession::acquire(&source, DiskAccess::ReadOnly).unwrap();
    assert_eq!(lease.reuse_state().unwrap(), DiskReuseState::Reusable);
    let before = fs::metadata(&source).unwrap();
    assert_eq!(before.len(), 128 * 1024 * 1024 * 1024);
    let (work, disks, archive, tools) = fixture();
    let original = disks.default_disk_path();
    fs::remove_file(&original).unwrap();
    assert!(
        Command::new("/bin/cp")
            .arg("-c")
            .arg(&source)
            .arg(&original)
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        disks.default_machine_record_path(),
        b"{\"format_version\":1,\"source_runtime_version\":\"5\"}\n",
    )
    .unwrap();
    let profile = cat(&tools, &original, "/home/limen/.profile");
    let hash = format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()));
    let control = SetupControl::with_log(&work.path().join("setup-logs")).unwrap();
    refresh_5(&disks, &archive, &hash, &tools, &control).unwrap();
    let updated = disks.default_disk_path();
    assert_eq!(updated, original);
    assert_eq!(fs::metadata(&updated).unwrap().len(), before.len());
    assert_eq!(cat(&tools, &updated, "/home/limen/.profile"), profile);
    assert_eq!(cat(&tools, &updated, "/opt/limen/proton/proton"), b"new");
    lease.validate_identity().unwrap();
    let after = fs::metadata(&source).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    fs::copy(
        control.log_path().unwrap().join("output.log"),
        required("LIMEN_MIGRATION_TEST_ROOT").join("large-upgrade-phases.log"),
    )
    .unwrap();
}

#[test]
#[ignore = "requires pinned native ext4 tools and disposable build/results root"]
#[allow(clippy::too_many_lines)] // One scenario follows warm, rollback and successive rc updates.
fn same_version_refresh_preserves_steam_state_in_place_and_skips_warm_start() {
    let (work, disks, archive, tools) = fixture();
    fs::write(
        disks.default_machine_record_path(),
        b"{\"format_version\":1,\"source_runtime_version\":\"5\"}",
    )
    .unwrap();
    let original = disks.default_disk_path();
    let before = std::os::unix::fs::MetadataExt::ino(&fs::metadata(&original).unwrap());
    let hash = format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()));
    assert!(
        refresh_5(
            &disks,
            &archive,
            &"0".repeat(64),
            &tools,
            &SetupControl::default()
        )
        .is_err()
    );
    assert_eq!(disks.default_disk_path(), original);
    let control = SetupControl::with_log(&work.path().join("setup-logs")).unwrap();
    refresh_5(&disks, &archive, &hash, &tools, &control).unwrap();
    let log = fs::read_to_string(control.log_path().unwrap().join("output.log")).unwrap();
    let mut previous = 0;
    for phase in [
        "Verifying the update",
        "Checking your disk",
        "Unpacking files",
        "Reading the update",
        "Installing the update",
        "Checking the updated disk",
        "Verifying installed files",
        "Finishing up",
    ] {
        let at = log
            .find(&format!("Phase: {phase}"))
            .unwrap_or_else(|| panic!("missing phase {phase}: {log}"));
        assert!(at >= previous, "out-of-order phase {phase}");
        previous = at;
    }
    assert!(log.contains("Runtime update completed"));
    let refreshed = disks.default_disk_path();
    assert_eq!(refreshed, original);
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(&original).unwrap()),
        before
    );
    assert_eq!(
        cat(&tools, &refreshed, "/home/limen/save"),
        b"personal save"
    );
    assert_eq!(
        cat(
            &tools,
            &refreshed,
            "/var/lib/limen/proton-prefix/pfx/drive_c/users/steamuser/prefix-marker"
        ),
        b"prefix survives"
    );
    assert_eq!(cat(&tools, &refreshed, "/opt/limen/proton/proton"), b"new");
    for index in [0, 31, 32, 255, 256, 299] {
        assert_eq!(
            cat(&tools, &refreshed, &format!("/opt/limen/batch/{index}")),
            format!("new-{index}").as_bytes()
        );
    }
    for path in [
        "/usr/bin/pipewire",
        "/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pipewire.so",
        "/usr/share/pipewire/pipewire.conf",
        "/etc/pipewire/pipewire.conf.d/90-limen.conf",
    ] {
        assert_eq!(cat(&tools, &refreshed, path), b"new audio payload");
    }
    let record = fs::read(disks.default_machine_record_path()).unwrap();
    refresh_5(&disks, &archive, &hash, &tools, &SetupControl::default()).unwrap();
    assert_eq!(
        fs::read(disks.default_machine_record_path()).unwrap(),
        record
    );
    // A later rc refresh must preserve the selected generation and its state,
    // rather than reusing the first update's fixed destination.
    let next_payload = work.path().join("next-proton");
    fs::write(&next_payload, "next rc payload").unwrap();
    let seed = work.path().join("runtime-root.ext4");
    for request in [
        "rm /opt/limen/proton/proton".to_owned(),
        format!("write {} /opt/limen/proton/proton", next_payload.display()),
    ] {
        assert!(
            Command::new(&tools.debugfs)
                .args(["-w", "-R"])
                .arg(request)
                .arg(&seed)
                .status()
                .unwrap()
                .success()
        );
    }
    assert!(
        Command::new("/usr/bin/tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(work.path())
            .arg("runtime-root.ext4")
            .status()
            .unwrap()
            .success()
    );
    let next_hash = format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()));
    refresh_5(
        &disks,
        &archive,
        &next_hash,
        &tools,
        &SetupControl::default(),
    )
    .unwrap();
    let next = disks.default_disk_path();
    assert_eq!(next, refreshed);
    assert_eq!(
        cat(&tools, &next, "/opt/limen/proton/proton"),
        b"next rc payload"
    );
    assert_eq!(
        cat(&tools, &refreshed, "/opt/limen/proton/proton"),
        b"next rc payload"
    );
    assert_eq!(cat(&tools, &next, "/home/limen/save"), b"personal save");
    // Cancellation keeps the current selection even when another seed is requested.
    let control = SetupControl::default();
    control.cancel();
    assert!(refresh_5(&disks, &archive, &hash, &tools, &control).is_err());
    assert_eq!(disks.default_disk_path(), next);
    assert_eq!(
        fs::read(work.path().join("support/preferences.toml")).unwrap(),
        b"saved explicit settings"
    );
}

/// The seed as the product packs it (one plain ustar member), with its index.
/// The app finds `zstd` beside its executable; give this test binary one.
fn indexed_seed(work: &Path, tools: &MigrationTools) -> (PathBuf, PathBuf, String) {
    let beside = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join("zstd");
    if fs::symlink_metadata(&beside).is_err() {
        let zstd = std::env::var_os("LIMEN_MIGRATION_ZSTD").map_or_else(
            || PathBuf::from("/opt/homebrew/opt/zstd/bin/zstd"),
            PathBuf::from,
        );
        // Another test thread may create it first.
        let _ = symlink(zstd, &beside);
    }
    let archive = work.join("seed-ustar.tar.zst");
    let tar = work.join("seed-ustar.tar");
    assert!(
        Command::new("/usr/bin/tar")
            .args(["--format=ustar", "--no-xattrs", "--no-mac-metadata", "-cf"])
            .arg(&tar)
            .arg("-C")
            .arg(work)
            .arg("runtime-root.ext4")
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&beside)
            .args(["-q", "-f", "-o"])
            .arg(&archive)
            .arg(&tar)
            .status()
            .unwrap()
            .success()
    );
    let index = work.join("seed-index.json.zst");
    let (entries, checked) = write_seed_index(
        tools,
        &work.join("runtime-root.ext4"),
        &archive,
        &index,
        &SetupControl::default(),
    )
    .unwrap();
    assert!(entries > 300 && checked > 0, "{entries} {checked}");
    let hash = format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()));
    (archive, index, hash)
}

/// Every runtime and personal path the refresh scenarios check, read back.
fn observed(tools: &MigrationTools, disk: &Path) -> Vec<(String, Vec<u8>)> {
    let mut paths = vec![
        "/home/limen/save".to_owned(),
        "/home/limen/.settings".to_owned(),
        "/var/lib/limen/proton-prefix/pfx/drive_c/users/steamuser/prefix-marker".to_owned(),
        "/opt/limen/proton/proton".to_owned(),
        "/opt/limen/zink/driver".to_owned(),
        "/usr/sbin/limen-runtime-init".to_owned(),
        "/usr/local/bin/limen-test".to_owned(),
    ];
    paths.extend((0..300).map(|index| format!("/opt/limen/batch/{index}")));
    paths
        .into_iter()
        .map(|path| {
            let bytes = cat(tools, disk, &path);
            (path, bytes)
        })
        .collect()
}

#[test]
#[ignore = "requires pinned native ext4 tools and disposable build/results root"]
fn indexed_refresh_never_unpacks_the_seed_and_gives_the_same_disk() {
    // The unpacking path, as the reference result.
    let (work, disks, archive, tools) = fixture();
    fs::write(
        disks.default_machine_record_path(),
        b"{\"format_version\":1,\"source_runtime_version\":\"5\"}",
    )
    .unwrap();
    let hash = format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()));
    let control = SetupControl::with_log(&work.path().join("setup-logs")).unwrap();
    refresh_5(&disks, &archive, &hash, &tools, &control).unwrap();
    let log = fs::read_to_string(control.log_path().unwrap().join("output.log")).unwrap();
    assert!(log.contains("Phase: Unpacking files"), "{log}");
    let reference = observed(&tools, &disks.default_disk_path());

    // The indexed path on an identical fixture.
    let (work, disks, _, tools) = fixture();
    fs::write(
        disks.default_machine_record_path(),
        b"{\"format_version\":1,\"source_runtime_version\":\"5\"}",
    )
    .unwrap();
    let (archive, index, hash) = indexed_seed(work.path(), &tools);
    let control = SetupControl::with_log(&work.path().join("setup-logs")).unwrap();
    refresh_5_indexed(&disks, &archive, &hash, Some(&index), &tools, &control).unwrap();
    let log = fs::read_to_string(control.log_path().unwrap().join("output.log")).unwrap();
    assert!(
        log.contains("Update read from the compressed seed without unpacking it"),
        "{log}"
    );
    assert!(!log.contains("Phase: Unpacking files"), "{log}");
    assert!(!log.contains("Seed index not used"), "{log}");
    assert!(log.contains("Runtime update completed"));
    assert_eq!(observed(&tools, &disks.default_disk_path()), reference);
    assert_eq!(
        cat(
            &tools,
            &disks.default_disk_path(),
            "/opt/limen/proton/proton"
        ),
        b"new"
    );
}

#[test]
#[ignore = "requires pinned native ext4 tools and disposable build/results root"]
fn an_index_that_does_not_verify_falls_back_to_unpacking() {
    for case in ["other seed", "wrong file hash"] {
        let (work, disks, _, tools) = fixture();
        fs::write(
            disks.default_machine_record_path(),
            b"{\"format_version\":1,\"source_runtime_version\":\"5\"}",
        )
        .unwrap();
        let (archive, index, hash) = indexed_seed(work.path(), &tools);
        let zstd = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join("zstd");
        let plain = Command::new(&zstd)
            .arg("-qdc")
            .arg(&index)
            .output()
            .unwrap();
        assert!(plain.status.success());
        let mut text = String::from_utf8(plain.stdout).unwrap();
        if case == "other seed" {
            text = text.replace(&hash, &"0".repeat(64));
        } else {
            // "new" is the content of /opt/limen/proton/proton in the seed.
            let real = format!("{:x}", Sha256::digest(b"new"));
            assert!(text.contains(&real));
            text = text.replace(
                &real,
                &format!("{:x}", Sha256::digest(b"not the seed's bytes")),
            );
        }
        let altered = work.path().join("altered.json");
        fs::write(&altered, text).unwrap();
        assert!(
            Command::new(&zstd)
                .args(["-q", "-f", "-o"])
                .arg(&index)
                .arg(&altered)
                .status()
                .unwrap()
                .success()
        );
        let control = SetupControl::with_log(&work.path().join("setup-logs")).unwrap();
        refresh_5_indexed(&disks, &archive, &hash, Some(&index), &tools, &control).unwrap();
        let log = fs::read_to_string(control.log_path().unwrap().join("output.log")).unwrap();
        assert!(log.contains("Seed index not used"), "{case}: {log}");
        assert!(log.contains("Phase: Unpacking files"), "{case}: {log}");
        // The disk still gets the seed's real contents, never the index's claim.
        assert_eq!(
            cat(
                &tools,
                &disks.default_disk_path(),
                "/opt/limen/proton/proton"
            ),
            b"new",
            "{case}"
        );
    }
}

fn required(name: &str) -> PathBuf {
    std::env::var_os(name).map_or_else(
        || panic!("{name} must name an owned test path"),
        PathBuf::from,
    )
}

fn fixture() -> (TempDir, DiskStore, PathBuf, MigrationTools) {
    let root = required("LIMEN_MIGRATION_TEST_ROOT");
    fs::create_dir_all(&root).unwrap();
    let work = tempdir_in(root).unwrap();
    let tools = MigrationTools {
        debugfs: required("LIMEN_MIGRATION_DEBUGFS"),
        e2fsck: required("LIMEN_MIGRATION_E2FSCK"),
    };
    let mke2fs = required("LIMEN_MIGRATION_MKE2FS");
    let disks = DiskStore::new(work.path().join("support")).unwrap();
    fs::create_dir_all(disks.default_disk_path().parent().unwrap()).unwrap();
    for (id, disk) in [
        ("old", disks.default_disk_path()),
        ("new", work.path().join("runtime-root.ext4")),
    ] {
        let tree = work.path().join(id);
        for path in [
            "opt/limen/zink",
            "opt/limen/proton",
            "usr/sbin",
            "home/limen",
            "var/lib/limen/proton-prefix/pfx/drive_c/users/steamuser",
        ] {
            fs::create_dir_all(tree.join(path)).unwrap();
        }
        fs::write(tree.join("opt/limen/proton/proton"), id).unwrap();
        fs::write(tree.join("opt/limen/zink/driver"), id).unwrap();
        fs::write(tree.join("usr/sbin/limen-runtime-init"), id).unwrap();
        fs::create_dir_all(tree.join("opt/limen/batch")).unwrap();
        for index in 0..300 {
            fs::write(
                tree.join(format!("opt/limen/batch/{index}")),
                format!("{id}-{index}"),
            )
            .unwrap();
        }
        if id == "new" {
            fs::create_dir_all(tree.join("usr/local/bin")).unwrap();
            fs::write(tree.join("usr/local/bin/limen-test"), "new utility").unwrap();
            for path in [
                "usr/bin/pipewire",
                "usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pipewire.so",
                "usr/share/pipewire/pipewire.conf",
                "etc/pipewire/pipewire.conf.d/90-limen.conf",
            ] {
                let file = tree.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "new audio payload").unwrap();
            }
        }
        fs::write(tree.join("home/limen/save"), "personal save").unwrap();
        fs::write(
            tree.join("var/lib/limen/proton-prefix/pfx/drive_c/users/steamuser/prefix-marker"),
            "prefix survives",
        )
        .unwrap();
        fs::write(tree.join("home/limen/.settings"), "custom settings").unwrap();
        symlink("save", tree.join("home/limen/save-link")).unwrap();
        let file = fs::File::create(&disk).unwrap();
        file.set_len(64 * 1024 * 1024).unwrap();
        drop(file);
        let output = Command::new(&mke2fs)
            .args(["-q", "-F", "-t", "ext4", "-b", "4096", "-d"])
            .arg(&tree)
            .arg(&disk)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fs::write(
        disks.default_machine_record_path(),
        b"{\"format_version\":1,\"source_runtime_version\":\"4\"}\n",
    )
    .unwrap();
    fs::write(
        work.path().join("support/preferences.toml"),
        "saved explicit settings",
    )
    .unwrap();
    let archive = work.path().join("seed.tar");
    assert!(
        Command::new("/usr/bin/tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(work.path())
            .arg("runtime-root.ext4")
            .status()
            .unwrap()
            .success()
    );
    (work, disks, archive, tools)
}

fn cat(tools: &MigrationTools, disk: &Path, path: &str) -> Vec<u8> {
    let output = Command::new(&tools.debugfs)
        .arg("-R")
        .arg(format!("cat {path}"))
        .arg(disk)
        .output()
        .unwrap();
    assert!(output.status.success());
    output.stdout
}

#[test]
#[ignore = "requires pinned native ext4 tools and disposable build/results root"]
fn migration_preserves_state_on_the_same_inode() {
    let (work, disks, archive, tools) = fixture();
    let original = disks.default_disk_path();
    let before = std::os::unix::fs::MetadataExt::ino(&fs::metadata(&original).unwrap());
    migrate_4_to_5(&disks, &archive, &tools, &SetupControl::default()).unwrap();
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(&original).unwrap()),
        before
    );
    let migrated = disks.default_disk_path();
    assert_eq!(migrated, original);
    assert_eq!(
        disks.recorded_runtime_version().unwrap().as_deref(),
        Some("5")
    );
    assert_eq!(
        disks.retained_runtime_version().unwrap().as_deref(),
        Some("5")
    );
    assert_eq!(cat(&tools, &migrated, "/opt/limen/proton/proton"), b"new");
    assert_eq!(cat(&tools, &migrated, "/home/limen/save"), b"personal save");
    assert_eq!(
        cat(&tools, &migrated, "/home/limen/.settings"),
        b"custom settings"
    );
    assert_eq!(
        cat(
            &tools,
            &migrated,
            "/var/lib/limen/proton-prefix/pfx/drive_c/users/steamuser/prefix-marker"
        ),
        b"prefix survives"
    );
    assert_eq!(
        fs::read(work.path().join("support/preferences.toml")).unwrap(),
        b"saved explicit settings"
    );
}

#[test]
#[ignore = "requires pinned native ext4 tools and disposable build/results root"]
fn cancelled_migration_does_not_publish_or_change_the_original() {
    let (_work, disks, archive, tools) = fixture();
    let disk = disks.default_disk_path();
    let before = fs::read(&disk).unwrap();
    let control = SetupControl::default();
    control.cancel();
    assert!(migrate_4_to_5(&disks, &archive, &tools, &control).is_err());
    assert_eq!(fs::read(&disk).unwrap(), before);
    assert_eq!(
        disks.recorded_runtime_version().unwrap().as_deref(),
        Some("4")
    );
    assert!(!disk.parent().unwrap().join("runtime-5.ext4").exists());
}

#[test]
#[ignore = "requires pinned native ext4 tools and disposable build/results root"]
fn migration_rejects_prepared_symlink_and_unsafe_guest_ancestor() {
    let (_work, disks, archive, tools) = fixture();
    let original = disks.default_disk_path();
    let destination = original.parent().unwrap().join("runtime-update");
    symlink("missing.ext4", &destination).unwrap();
    assert!(migrate_4_to_5(&disks, &archive, &tools, &SetupControl::default()).is_err());
    fs::remove_file(&destination).unwrap();
    // /usr/local isn't part of this small fixture. A redirected ancestor
    // must never allow writes into a user's home directory.
    let output = Command::new(&tools.debugfs)
        .args(["-w", "-R", "symlink /usr/local /home/limen"])
        .arg(&original)
        .output()
        .unwrap();
    assert!(output.status.success());
    let before = fs::read(&original).unwrap();
    assert!(migrate_4_to_5(&disks, &archive, &tools, &SetupControl::default()).is_err());
    assert_eq!(fs::read(&original).unwrap(), before);
    assert_eq!(
        disks.recorded_runtime_version().unwrap().as_deref(),
        Some("4")
    );
    assert!(!destination.exists());
}
