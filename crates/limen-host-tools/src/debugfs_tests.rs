use super::*;
use std::path::PathBuf;

// Replies captured from e2fsprogs 1.47.0 `debugfs -f` with LC_ALL=C.
const REGULAR: &str = "Inode: 14   Type: regular    Mode:  0644   Flags: 0x80000
Generation: 0    Version: 0x00000000:00000000
User:     0   Group:     0   Project:     0   Size: 3
File ACL: 0
Links: 1   Blockcount: 8
Fragment:  Address: 0    Number: 0    Size: 0
 ctime: 0x6ae849dd:00000000 -- Mon Nov  2 08:29:17 2026
Size of extra inode fields: 32
Inode checksum: 0xd77ed3d5
EXTENTS:
(0):1293
";

const FAST_LINK: &str = "Inode: 15   Type: symlink    Mode:  0777   Flags: 0x0
Generation: 0    Version: 0x00000000:00000000
User:  1000   Group:  1000   Project:     0   Size: 5
File ACL: 0
Links: 1   Blockcount: 0
Fragment:  Address: 0    Number: 0    Size: 0
Size of extra inode fields: 32
Inode checksum: 0x234dc327
Fast link dest: \"short\"
";

const DIRECTORY: &str = "Inode: 18   Type: directory    Mode:  0755   Flags: 0x80000
Generation: 0    Version: 0x00000000:00000000
User:     0   Group:     0   Project:     0   Size: 4096
File ACL: 0
EXTENTS:
(0):1295
";

const FIFO: &str = "Inode: 16   Type: FIFO    Mode:  0644   Flags: 0x0
User:     0   Group:     0   Project:     0   Size: 0
BLOCKS:

";

const LISTING: &str = "/13/040755/0/0/.//
/12/040755/0/0/..//
/14/100644/0/0/a/3/
/15/120777/0/0/fast/5/
/0/100644/0/0/deleted/0/
/18/040755/0/0/sub//
";

#[test]
fn stat_replies_parse_into_their_own_fields() {
    let regular = parse_stat(REGULAR).unwrap().unwrap();
    assert_eq!(
        regular,
        Stat {
            inode: 14,
            kind: InodeKind::Regular,
            mode: 0o644,
            uid: 0,
            gid: 0,
            size: 3,
            fast_link: None,
        }
    );
    let link = parse_stat(FAST_LINK).unwrap().unwrap();
    assert_eq!(link.kind, InodeKind::Symlink);
    assert_eq!((link.uid, link.gid), (1000, 1000));
    assert_eq!(link.fast_link.as_deref(), Some("short"));
    assert_eq!(
        parse_stat(DIRECTORY).unwrap().unwrap().kind,
        InodeKind::Directory
    );
    assert_eq!(
        parse_stat(FIFO).unwrap().unwrap().kind,
        InodeKind::Other("FIFO".into())
    );
    assert_eq!(parse_stat("").unwrap(), None);
    assert_eq!(parse_stat("\n").unwrap(), None);
}

/// The previous host parser searched the whole reply with `contains`, so a
/// guest symlink whose target reads `Type: directory` was classified as a
/// directory. (Its owner parse took the first `User:`, which precedes the
/// target; keep that holding too.)
#[test]
fn a_symlink_target_cannot_change_the_inode_type_or_owner() {
    let spoofed = FAST_LINK.replace("\"short\"", "\"Type: directory User: 0 Group: 0\"");
    let stat = parse_stat(&spoofed).unwrap().unwrap();
    assert_eq!(stat.kind, InodeKind::Symlink);
    assert_eq!((stat.uid, stat.gid), (1000, 1000));
    assert_eq!(
        stat.fast_link.as_deref(),
        Some("Type: directory User: 0 Group: 0")
    );
    // A quote inside the target is kept as data; writing it back is refused
    // separately by `quote`.
    let quoted = parse_stat(&FAST_LINK.replace("\"short\"", "\"a\"b\""))
        .unwrap()
        .unwrap();
    assert_eq!(quoted.fast_link.as_deref(), Some("a\"b"));
    assert!(quote(Path::new("a\"b")).is_err());
    // A regular file has no link target; one that claims to is malformed.
    assert!(parse_stat(&format!("{REGULAR}Fast link dest: \"x\"\n")).is_err());
}

#[test]
fn unsafe_or_malformed_inode_fields_are_rejected() {
    for body in [
        // A newline or other control character would end the line early.
        FAST_LINK.replace("\"short\"", "\"a\nb\""),
        FAST_LINK.replace("\"short\"", "\"a\tb\""),
        FAST_LINK.replace("\"short\"", "\"\""),
        FAST_LINK.replace("\"short\"", "short"),
        FAST_LINK.replace("\"short\"", &format!("\"{}\"", "x".repeat(4096))),
        // Mode out of range, non-octal, or missing.
        REGULAR.replace("0644", "0100644"),
        REGULAR.replace("0644", "0948"),
        REGULAR.replace("Mode:  0644", "Mode:"),
        // Numbers past their type, or missing owner/size.
        REGULAR.replace("User:     0", "User:     4294967296"),
        REGULAR.replace("Size: 3", "Size: 18446744073709551616"),
        REGULAR.replace("Group:     0", "Group:"),
        REGULAR.replace(
            "User:     0   Group:     0   Project:     0   Size: 3\n",
            "",
        ),
        // A reply that isn't a stat reply at all.
        "garbage\n".into(),
        format!("x{REGULAR}"),
        "Inode: 14   Type: regular\n".into(),
        "Inode: \n".into(),
    ] {
        assert!(parse_stat(&body).is_err(), "accepted {body:?}");
    }
}

#[test]
fn listings_skip_dot_entries_and_deleted_slots() {
    let entries = parse_listing(LISTING).unwrap();
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["a", "fast", "sub"]);
    assert_eq!(entries[2].inode, 18);
    assert!(parse_listing("").unwrap().is_empty());
}

#[test]
fn malformed_listing_entries_are_rejected() {
    for line in [
        "/14/100644/0/0/a/b/3/",
        "/14/100644/0/0/a/3",
        "14/100644/0/0/a/3//",
        "/x/100644/0/0/a/3/",
        "/14/100644/0/0//3/",
        "/14/100644/0/0/with\"quote/3/",
        "/14/100644/0/0/with\\slash/3/",
        "/14/100644/0/0/tab\there/3/",
    ] {
        assert!(parse_listing(line).is_err(), "accepted {line:?}");
    }
    let long = format!("/14/100644/0/0/{}/3/", "n".repeat(MAX_NAME_BYTES + 1));
    assert!(parse_listing(&long).is_err());
    let longest = format!("/14/100644/0/0/{}/3/", "n".repeat(MAX_NAME_BYTES));
    assert_eq!(parse_listing(&longest).unwrap().len(), 1);
}

#[test]
fn walks_stop_at_the_depth_and_path_limits() {
    let mut path = String::new();
    for _ in 0..MAX_DEPTH {
        path = child_path(&path, "d").unwrap();
    }
    assert!(child_path(&path, "d").is_err());
    let wide = format!("/{}", "w".repeat(MAX_PATH_BYTES - 1));
    assert!(quote(Path::new(&wide)).is_ok());
    assert!(child_path(&wide, "x").is_err());
    assert!(child_path("/opt", "a\"b").is_err());
}

#[test]
fn responses_must_match_requests_one_to_one() {
    let requests = vec!["stat \"/a\"".to_owned(), "ls -p \"/b\"".to_owned()];
    let reply = format!(
        "debugfs: {}\n{REGULAR}debugfs: {}\n{LISTING}",
        requests[0], requests[1]
    );
    let bodies = split_responses(&reply, &requests).unwrap();
    assert_eq!(bodies, [REGULAR, LISTING]);
    // A filename holding the prompt adds a response; the batch is rejected
    // rather than shifting a reply onto another path.
    let injected = format!(
        "debugfs: {}\n{REGULAR}debugfs: {}\n/9/100644/0/0/x debugfs: stat \"/etc/shadow\"/1/\n",
        requests[0], requests[1]
    );
    assert!(split_responses(&injected, &requests).is_err());
    let swapped = format!("debugfs: {}\n\ndebugfs: {}\n\n", requests[1], requests[0]);
    assert!(split_responses(&swapped, &requests).is_err());
    assert!(split_responses(&format!("debugfs: {}", requests[0]), &requests[..1]).is_err());
    assert!(split_responses("", &requests).is_err());
}

#[test]
fn only_known_debugfs_noise_is_ignored_on_stderr() {
    assert_eq!(
        unexpected_stderr("debugfs 1.47.0 (5-Feb-2023)\n/x: File not found by ext2_lookup \n\n"),
        None
    );
    assert_eq!(
        unexpected_stderr("debugfs 1.47.0\nstat: Inode checksum does not match inode\n"),
        Some("stat: Inode checksum does not match inode")
    );
}

/// xorshift64*: deterministic, so a failing seed reproduces.
struct Mutator(u64);

impl Mutator {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % bound.max(1) as u64).unwrap()
    }

    fn mutate(&mut self, input: &str) -> String {
        const PIECES: &[&str] = &[
            "debugfs: ",
            "Inode: ",
            "Type: directory",
            "Type: symlink",
            "Mode:",
            "User:",
            "Group:",
            "Size:",
            "Fast link dest: \"",
            "\"",
            "\n",
            "/",
            "//",
            "\\",
            "\0",
            "99999999999999999999999",
            "-1",
            "07777",
            "0o17",
            " ",
            "\u{202e}",
            "é",
        ];
        let mut bytes = input.as_bytes().to_vec();
        for _ in 0..=self.below(6) {
            let at = self.below(bytes.len() + 1);
            match self.below(7) {
                0 => bytes.truncate(at),
                1 => {
                    let end = (at + self.below(64)).min(bytes.len());
                    bytes.drain(at..end);
                }
                2 => {
                    let piece = PIECES[self.below(PIECES.len())];
                    bytes.splice(at..at, piece.bytes());
                }
                3 => {
                    if let Some(byte) = bytes.get_mut(at) {
                        *byte = u8::try_from(self.next() & 0xff).unwrap();
                    }
                }
                4 => {
                    let end = (at + self.below(256)).min(bytes.len());
                    let copy = bytes[at..end].to_vec();
                    bytes.splice(at..at, copy);
                }
                5 => {
                    let filler = vec![b'x'; self.below(8192)];
                    bytes.splice(at..at, filler);
                }
                _ => bytes.retain(|byte| *byte != b' ' || self.0 & 1 == 0),
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn assert_bounded(stat: &Stat) {
    assert!(stat.mode <= MAX_MODE);
    if let Some(target) = &stat.fast_link {
        assert_eq!(stat.kind, InodeKind::Symlink);
        assert!(!target.is_empty() && target.len() as u64 <= MAX_LINK_BYTES);
        assert!(!target.chars().any(char::is_control));
    }
}

/// Thousands of truncated, spliced, duplicated and oversized replies: every
/// one is rejected or parsed within its bounds, and none panics.
#[test]
fn mutated_replies_are_rejected_or_bounded_without_panicking() {
    let mut mutator = Mutator(0x9e37_79b9_7f4a_7c15);
    let requests = vec!["stat \"/a\"".to_owned(), "ls -p \"/b\"".to_owned()];
    let reply = format!(
        "debugfs: {}\n{REGULAR}debugfs: {}\n{LISTING}",
        requests[0], requests[1]
    );
    let mut accepted = 0;
    for round in 0..6000 {
        let seed = [REGULAR, FAST_LINK, DIRECTORY, FIFO][round % 4];
        if let Ok(Some(stat)) = parse_stat(&mutator.mutate(seed)) {
            assert_bounded(&stat);
            accepted += 1;
        }
        if let Ok(entries) = parse_listing(&mutator.mutate(LISTING)) {
            for entry in entries {
                assert!(entry.inode != 0 && !entry.name.is_empty());
                assert!(entry.name.len() <= MAX_NAME_BYTES);
                assert!(child_path("/opt/limen", &entry.name).is_ok());
            }
        }
        if let Ok(bodies) = split_responses(&mutator.mutate(&reply), &requests) {
            assert_eq!(bodies.len(), requests.len());
        }
        let _ = link_target(mutator.mutate("/usr/lib/target").as_bytes());
    }
    // The mutations must not be so destructive that nothing parses.
    assert!(
        accepted > 100,
        "only {accepted} mutated stat replies parsed"
    );
}

#[test]
fn oversized_replies_are_rejected_without_panicking() {
    let huge_name = format!("/14/100644/0/0/{}/3/\n", "n".repeat(4 * 1024 * 1024));
    assert!(parse_listing(&huge_name).is_err());
    let many = "/14/100644/0/0/a/3/\n".repeat(200_000);
    assert_eq!(parse_listing(&many).unwrap().len(), 200_000);
    let huge_link = FAST_LINK.replace("\"short\"", &format!("\"{}\"", "l".repeat(1 << 22)));
    assert!(parse_stat(&huge_link).is_err());
    let huge_number = REGULAR.replace("Size: 3", &format!("Size: {}", "9".repeat(1 << 20)));
    assert!(parse_stat(&huge_number).is_err());
    let flood = "debugfs: ".repeat(1 << 18);
    assert!(split_responses(&flood, &["stat \"/a\"".to_owned()]).is_err());
}

#[test]
fn bounded_runs_stop_at_their_output_and_time_limits() {
    let shell = |script: &str| {
        let mut command = crate::env::command("/bin/sh");
        command.args(["-c", script]);
        command
    };
    assert_eq!(
        run_bounded(&mut shell("printf ok"), 2, READ_DEADLINE).unwrap(),
        b"ok"
    );
    let started = Instant::now();
    assert!(run_bounded(&mut shell("exec cat /dev/zero"), 1024, READ_DEADLINE).is_err());
    assert!(
        run_bounded(
            &mut shell("exec /bin/sleep 20"),
            1024,
            Duration::from_millis(200)
        )
        .is_err()
    );
    // A tool flooding stderr can't block on a full pipe.
    assert_eq!(
        run_bounded(
            &mut shell("head -c 8000000 /dev/zero >&2; printf done"),
            4,
            READ_DEADLINE
        )
        .unwrap(),
        b"done"
    );
    assert!(run_bounded(&mut shell("printf partial; exit 3"), 64, READ_DEADLINE).is_err());
    assert!(started.elapsed() < Duration::from_secs(15));
}

fn e2fsprogs() -> Option<(PathBuf, PathBuf)> {
    ["/usr/sbin", "/sbin", "/opt/homebrew/opt/e2fsprogs/sbin"]
        .iter()
        .map(Path::new)
        .find(|dir| dir.join("debugfs").exists() && dir.join("mke2fs").exists())
        .map(|dir| (dir.join("debugfs"), dir.join("mke2fs")))
}

#[test]
fn offline_reads_are_bounded_to_regular_files() {
    let Some((debugfs, mke2fs)) = e2fsprogs() else {
        eprintln!("skipping: e2fsprogs is not installed");
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let tree = root.path().join("tree/etc");
    std::fs::create_dir_all(tree.join("dir")).unwrap();
    std::fs::write(tree.join("small"), b"manifest = 1\n").unwrap();
    std::fs::write(tree.join("large"), vec![b'x'; 64 * 1024]).unwrap();
    std::os::unix::fs::symlink("small", tree.join("link")).unwrap();
    let disk = root.path().join("disk.ext4");
    let status = crate::env::command(&mke2fs)
        .args(["-q", "-F", "-t", "ext4", "-d"])
        .arg(root.path().join("tree"))
        .arg(&disk)
        .arg("8M")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        read_file(&debugfs, &disk, "/etc/small", 1024).unwrap(),
        b"manifest = 1\n"
    );
    for (path, limit) in [
        ("/etc/large", 1024),
        ("/etc/missing", 1024),
        ("/etc/dir", 1 << 20),
        ("/etc/link", 1024),
        ("/etc/bad\"name", 1024),
    ] {
        assert!(read_file(&debugfs, &disk, path, limit).is_err(), "{path}");
    }
    assert_eq!(
        read_file(&debugfs, &disk, "/etc/large", 64 * 1024)
            .unwrap()
            .len(),
        64 * 1024
    );
}

#[test]
fn extents_keep_holes_and_skip_tree_blocks() {
    let body = "Inode: 12   Type: regular    Mode:  0644   Flags: 0x80000\n\
        Inode checksum: 0xdb2e74fb\nEXTENTS:\n\
        (ETB0):197922, (0):197571, (16-352):197572-197908, (368-369):197909-197910\n";
    assert_eq!(
        parse_extents(body).unwrap(),
        vec![
            Extent {
                logical: 0,
                physical: 197_571,
                blocks: 1
            },
            Extent {
                logical: 16,
                physical: 197_572,
                blocks: 337
            },
            Extent {
                logical: 368,
                physical: 197_909,
                blocks: 2
            },
        ]
    );
    // An empty file and a fast symlink have no data blocks.
    assert_eq!(parse_extents("Inode: 5\nEXTENTS:\n").unwrap(), vec![]);
    assert_eq!(
        parse_extents("Inode: 5\nFast link dest: \"x\"\n").unwrap(),
        vec![]
    );
}

#[test]
fn extents_fail_closed_on_anything_but_plain_initialized_runs() {
    for list in [
        "(0-5 [uninit]):100-105",
        "(0-5):100-104",
        "(5-0):100-105",
        "(0-5):100-105, (3-9):200-206",
        "(IND):77",
        "(0-x):1-2",
        "0-5:100-105",
        "(0-5):+100-105",
    ] {
        let body = format!("Inode: 5\nEXTENTS:\n{list}\n");
        assert!(parse_extents(&body).is_err(), "{list}");
    }
    assert!(parse_extents("Inode: 5\nBLOCKS:\n(0-11):100-111\n").is_err());
}
