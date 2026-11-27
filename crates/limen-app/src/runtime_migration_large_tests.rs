//! Real sparse geometry regressions; offline only, no VM or personal disk.
use super::*;
use std::os::unix::fs::FileExt;
use std::process::Command;

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn mkfs(tool: &Path, tree: &Path, disk: &Path, gib: u64) {
    fs::File::create(disk)
        .unwrap()
        .set_len(gib * 1024 * 1024 * 1024)
        .unwrap();
    // Exactly scripts/build-runtime-guest's filesystem options (including its
    // default inode ratio), with a deterministic UUID and real populated tree.
    run(Command::new(tool)
        .args([
            "-q",
            "-F",
            "-t",
            "ext4",
            "-b",
            "4096",
            "-m",
            "0",
            "-L",
            "limen-runtime",
            "-U",
            "6d7a3033-b97a-49d6-b59b-270f86be6d67",
            "-d",
        ])
        .arg(tree)
        .arg(disk));
}

#[test]
#[ignore = "large sparse ext4 matrix; set LIMEN_LARGE_EXT4_TEST_ROOT and LIMEN_TEST_EXT4_RUNTIME"]
#[allow(clippy::too_many_lines)]
fn large_sparse_updates_recover_at_every_checkpoint() {
    if let Some(worker) = std::env::var_os("LIMEN_TEST_UPDATE_WORKER") {
        let runtime = PathBuf::from(std::env::var_os("LIMEN_TEST_EXT4_RUNTIME").unwrap());
        let tools = MigrationTools {
            debugfs: runtime.join("dev-bin/debugfs"),
            e2fsck: runtime.join("bin/e2fsck"),
        };
        let disks = DiskStore::new(PathBuf::from(worker).join("support")).unwrap();
        if std::env::var_os("LIMEN_TEST_UPDATE_RESUME").is_some() {
            resume_pending_update(&disks, &tools, &SetupControl::default()).unwrap();
        } else {
            let archive = PathBuf::from(std::env::var_os("LIMEN_TEST_UPDATE_SEED").unwrap());
            migrate_4_to_5(&disks, &archive, &tools, &SetupControl::default()).unwrap();
        }
        panic!("crash worker should exit before returning");
    }
    let root = PathBuf::from(
        std::env::var_os("LIMEN_LARGE_EXT4_TEST_ROOT").expect("explicit disposable root required"),
    );
    fs::create_dir_all(&root).unwrap();
    let work = tempfile::tempdir_in(&root).unwrap();
    let runtime = PathBuf::from(
        std::env::var_os("LIMEN_TEST_EXT4_RUNTIME").expect("explicit rebuilt tools required"),
    );
    let tools = MigrationTools {
        debugfs: runtime.join("dev-bin/debugfs"),
        e2fsck: runtime.join("bin/e2fsck"),
    };
    let old_tree = work.path().join("old-tree");
    let new_tree = work.path().join("new-tree");
    for (tree, version) in [(&old_tree, "old"), (&new_tree, "new")] {
        for name in [
            "opt/limen/zink",
            "opt/limen/many",
            "usr/sbin",
            "home/player/games",
        ] {
            fs::create_dir_all(tree.join(name)).unwrap();
        }
        fs::write(tree.join("usr/sbin/limen-runtime-init"), version).unwrap();
        fs::write(tree.join("opt/limen/zink/driver"), version).unwrap();
        fs::write(tree.join("home/player/save"), "personal save").unwrap();
        // Sparse logical extents force an external extent-tree leaf: this
        // exercises metadata beyond the inode's inline extent root.
        let fragmented = fs::File::create(tree.join("opt/limen/extents")).unwrap();
        for i in 0..128 {
            fragmented
                .write_all_at(version.as_bytes(), i * 8192)
                .unwrap();
        }
        for i in 0..300 {
            fs::write(
                tree.join(format!("opt/limen/many/{i}")),
                format!("{version}-{i}"),
            )
            .unwrap();
        }
        if version == "old" {
            for i in 0..17_023 {
                fs::write(
                    tree.join(format!("home/player/games/{i}")),
                    format!("game-{i}"),
                )
                .unwrap();
            }
            // Many directory blocks, external symlink data and file removals.
            fs::create_dir_all(tree.join("opt/limen/dropped")).unwrap();
            fs::write(tree.join("opt/limen/dropped/file"), vec![0x71; 1024 * 1024]).unwrap();
        }
        std::os::unix::fs::symlink(
            format!(concat!("/", "home/player/{}"), version.repeat(40)),
            tree.join("opt/limen/long-link"),
        )
        .unwrap();
    }
    let seed = work.path().join("runtime-root.ext4");
    fs::File::create(&seed)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    run(Command::new(runtime.join("dev-bin/mke2fs"))
        .args(["-q", "-F", "-t", "ext4", "-b", "4096", "-m", "0", "-d"])
        .arg(&new_tree)
        .arg(&seed));
    let archive = work.path().join("seed.tar");
    run(Command::new("/usr/bin/tar")
        .args(["-cf"])
        .arg(&archive)
        .arg("-C")
        .arg(work.path())
        .arg("runtime-root.ext4"));
    for (gib, grown) in [(64, false), (512, false), (1024, false), (512, true)] {
        let base = work.path().join("base.ext4");
        mkfs(
            &runtime.join("dev-bin/mke2fs"),
            &old_tree,
            &base,
            if grown { 128 } else { gib },
        );
        if grown {
            fs::OpenOptions::new()
                .write(true)
                .open(&base)
                .unwrap()
                .set_len(gib * 1024 * 1024 * 1024)
                .unwrap();
            run(Command::new(runtime.join("dev-bin/resize2fs")).arg(&base));
        }
        check(&tools, &base, &SetupControl::default()).unwrap();
        let extent_stat = Command::new(&tools.debugfs)
            .args(["-R", "stat /opt/limen/extents"])
            .arg(&base)
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&extent_stat.stdout).contains("ETB0"),
            "fixture needs an external extent-tree block"
        );
        // Record actual group/inode geometry without hashing sparse capacity.
        let mut sb = [0; 1024];
        fs::File::open(&base)
            .unwrap()
            .read_exact_at(&mut sb, 1024)
            .unwrap();
        eprintln!(
            "geometry={gib}GiB grown_from_128={grown} inodes={} blocks_lo={} inode_bytes={}",
            u32::from_le_bytes(sb[..4].try_into().unwrap()),
            u32::from_le_bytes(sb[4..8].try_into().unwrap()),
            u16::from_le_bytes(sb[88..90].try_into().unwrap())
        );
        let mut completed = false;
        let mut interrupted_undo = false;
        for fail_at in 0..128 {
            let attempt = tempfile::tempdir_in(work.path()).unwrap();
            let disks = DiskStore::new(attempt.path().join("support")).unwrap();
            let disk = disks.default_disk_path();
            fs::create_dir_all(disk.parent().unwrap()).unwrap();
            run(Command::new("/bin/cp").arg("-c").arg(&base).arg(&disk));
            fs::write(
                disks.default_machine_record_path(),
                b"{\"format_version\":1,\"source_runtime_version\":\"4\"}\n",
            )
            .unwrap();
            let inode = fs::metadata(&disk).unwrap().ino();
            let outcome = migrate_4_to_5(
                &disks,
                &archive,
                &tools,
                &SetupControl::fail_at_checkpoint(fail_at),
            );
            if let Err(error) = &outcome {
                let message = format!("{error:#}");
                assert!(
                    message.contains("injected interruption"),
                    "{gib} grown={grown} checkpoint {fail_at}: {message}"
                );
                if has_pending_update(&disks) {
                    let stage = journal_dir(&disks);
                    let path = stage.join("intent.json");
                    let mut intent: UpdateIntent =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    intent.device = intent.device.wrapping_add(1);
                    write_json(&path, &intent).unwrap();
                    if !interrupted_undo && message.contains("update block group written") {
                        eprintln!(
                            "{gib}GiB grown={grown} before_bytes={} after_bytes={} partial_apply_checkpoint={fail_at}",
                            fs::metadata(stage.join("before.blocks")).unwrap().len(),
                            fs::metadata(stage.join("writes.blocks")).unwrap().len()
                        );
                        for _ in 0..2 {
                            let error = resume_pending_update(
                                &disks,
                                &tools,
                                &SetupControl::fail_at_checkpoint(3),
                            )
                            .unwrap_err();
                            assert!(format!("{error:#}").contains("update block group written"));
                        }
                        interrupted_undo = true;
                    }
                    resume_pending_update(&disks, &tools, &SetupControl::default()).unwrap();
                } else if disks.recorded_runtime_version().unwrap().as_deref() == Some("4") {
                    migrate_4_to_5(&disks, &archive, &tools, &SetupControl::default()).unwrap();
                }
            }
            assert_eq!(inode, fs::metadata(&disk).unwrap().ino());
            assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
            check(&tools, &disk, &SetupControl::default()).unwrap();
            let output = inspect_batch(
                &tools,
                &disk,
                &[
                    concat!("cat /", "home/player/save").into(),
                    concat!("cat /", "home/player/games/17022").into(),
                    "cat /opt/limen/many/299".into(),
                ],
                attempt.path(),
                &SetupControl::default(),
            )
            .unwrap();
            assert_eq!(
                output.iter().map(|s| s.trim()).collect::<Vec<_>>(),
                ["personal save", "game-17022", "new-299"]
            );
            if outcome.is_ok() {
                eprintln!(
                    "{gib}GiB grown={grown} recovered_checkpoints={fail_at}; fsck clean; interrupted_undo={interrupted_undo}"
                );
                completed = true;
                break;
            }
        }
        assert!(completed && interrupted_undo);
        // Also lose the process itself after a partial apply, then twice during
        // undo. No error unwinding/Drop cleanup can make these cases pass.
        let attempt = tempfile::tempdir_in(work.path()).unwrap();
        let disks = DiskStore::new(attempt.path().join("support")).unwrap();
        let disk = disks.default_disk_path();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        run(Command::new("/bin/cp").arg("-c").arg(&base).arg(&disk));
        fs::write(
            disks.default_machine_record_path(),
            b"{\"format_version\":1,\"source_runtime_version\":\"4\"}\n",
        )
        .unwrap();
        for resume in [false, true, true] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "runtime_migration::large_tests::large_sparse_updates_recover_at_every_checkpoint", "--ignored", "--nocapture"])
                .env("LIMEN_TEST_UPDATE_WORKER", attempt.path())
                .env("LIMEN_TEST_UPDATE_SEED", &archive)
                .env("LIMEN_TEST_UPDATE_CRASH_AT", "update block group written");
            if resume {
                command.env("LIMEN_TEST_UPDATE_RESUME", "1");
            }
            let output = command.output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(73),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(has_pending_update(&disks));
            assert_eq!(
                disk_reuse_state(&disk).unwrap(),
                DiskReuseState::Quarantined
            );
        }
        resume_pending_update(&disks, &tools, &SetupControl::default()).unwrap();
        check(&tools, &disk, &SetupControl::default()).unwrap();
        let output = inspect_batch(
            &tools,
            &disk,
            &[
                concat!("cat /", "home/player/save").into(),
                "cat /opt/limen/many/299".into(),
            ],
            attempt.path(),
            &SetupControl::default(),
        )
        .unwrap();
        assert_eq!(
            output.iter().map(|s| s.trim()).collect::<Vec<_>>(),
            ["personal save", "new-299"]
        );
        eprintln!(
            "{gib}GiB grown={grown}: abrupt process exit during apply and twice during undo recovered; fsck clean"
        );
        fs::remove_file(&base).unwrap();
    }
}

#[test]
#[ignore = "large sparse repair preservation; explicit disposable root and rebuilt tools required"]
fn large_sparse_repair_preservation_uses_initialized_metadata() {
    let root = PathBuf::from(
        std::env::var_os("LIMEN_LARGE_EXT4_TEST_ROOT").expect("explicit disposable root required"),
    );
    fs::create_dir_all(&root).unwrap();
    let work = tempfile::tempdir_in(root).unwrap();
    let runtime = PathBuf::from(
        std::env::var_os("LIMEN_TEST_EXT4_RUNTIME").expect("explicit rebuilt tools required"),
    );
    let tools = MigrationTools {
        debugfs: runtime.join("dev-bin/debugfs"),
        e2fsck: runtime.join("bin/e2fsck"),
    };
    let tree = work.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    for i in 0..3000 {
        fs::write(tree.join(i.to_string()), b"repair preserved metadata").unwrap();
    }
    for (gib, grown) in [(64, false), (512, false), (1024, false), (512, true)] {
        let disk = work.path().join("disk.ext4");
        mkfs(
            &runtime.join("dev-bin/mke2fs"),
            &tree,
            &disk,
            if grown { 128 } else { gib },
        );
        if grown {
            fs::OpenOptions::new()
                .write(true)
                .open(&disk)
                .unwrap()
                .set_len(gib * 1024 * 1024 * 1024)
                .unwrap();
            run(Command::new(runtime.join("dev-bin/resize2fs")).arg(&disk));
        }
        run(Command::new(&tools.debugfs)
            .args(["-w", "-R", "set_super_value free_blocks_count 0"])
            .arg(&disk));
        let mut lease = DiskSession::acquire(&disk, DiskAccess::Writable).unwrap();
        lease.activate_mutable().unwrap();
        let backup = work.path().join("metadata.qcow2");
        crate::machine_storage::preserve_metadata(
            &runtime.join("bin/e2image"),
            &disk,
            &backup,
            lease.prepare_child_inheritance().unwrap(),
        )
        .unwrap();
        let size = fs::metadata(&backup).unwrap().len();
        assert!(
            size < 32 * 1024 * 1024,
            "unused inode tables must not inflate the backup: {size}"
        );
        let mut command = Command::new(&tools.e2fsck);
        command
            .env("LC_ALL", "C")
            .args(["-f", "-p", "-E", "fixes_only,no_optimize_extents"])
            .arg(&disk);
        lease
            .prepare_child_inheritance()
            .unwrap()
            .configure_command(&mut command);
        let repaired = command.output().unwrap();
        assert_eq!(
            repaired.status.code(),
            Some(1),
            "{}{}",
            String::from_utf8_lossy(&repaired.stdout),
            String::from_utf8_lossy(&repaired.stderr)
        );
        check(&tools, &disk, &SetupControl::default()).unwrap();
        lease.finish_clean().unwrap();
        eprintln!(
            "repair {gib}GiB grown_from_128={grown}: qcow2_bytes={size}; preen=1; fsck clean"
        );
        fs::remove_file(backup).unwrap();
        fs::remove_file(disk).unwrap();
    }
}
