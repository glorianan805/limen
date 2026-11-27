//! Exercise system curl, TLS, resume and atomic installation together.
use super::*;
use std::{
    os::unix::process::CommandExt,
    process::Child,
    thread,
    time::{Duration, Instant},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "HTTPS fixture timed out");
        thread::sleep(Duration::from_millis(20));
    }
}

fn install(linux: &LinuxGames, requirement: &Requirement, ca: &Path) -> Result<()> {
    linux.install_with_download_config(requirement, &SetupControl::default(), |command| {
        command.arg("--cacert").arg(ca).arg("--noproxy").arg("*");
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn https_redirect_resume_restart_and_rejection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut requirement = tests::package(root, "https");
    let payload = root.join("https/padding");
    fs::write(&payload, vec![42_u8; 2 * 1024 * 1024]).unwrap();
    let archive = root.join("https.tar");
    assert!(
        Command::new("/usr/bin/tar")
            .args(["-cf"])
            .arg(&archive)
            .arg("-C")
            .arg(root.join("https"))
            .arg(".")
            .status()
            .unwrap()
            .success()
    );
    let bytes = fs::read(&archive).unwrap();
    requirement.download_bytes = bytes.len() as u64;
    requirement.installed_bytes = bytes.len() as u64;
    requirement.sha256 = format!("{:x}", Sha256::digest(&bytes));
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/tests/linux_games_https_server.py");
    let _server = Server(
        Command::new("python3")
            .arg(fixture)
            .arg(root)
            .arg(&archive)
            .env_remove("DISPLAY")
            .spawn()
            .unwrap(),
    );
    wait_for(|| root.join("ready.json").exists());
    let ready: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("ready.json")).unwrap()).unwrap();
    let url = ready["url"].as_str().unwrap();
    let ca = root.join("ca.pem");
    let make = |name: &str| LinuxGames::for_disk(&root.join(name).join("runtime.ext4"));
    let hash = requirement.sha256.clone();
    let partial = |linux: &LinuxGames| {
        linux
            .settings
            .join("linux-games")
            .join(format!("{hash}.part"))
    };

    // Drop halfway, then reuse a newly constructed installer as on relaunch.
    let linux = make("drop");
    requirement.url = format!("{url}/redirect/drop");
    assert!(install(&linux, &requirement, &ca).is_err());
    let received = fs::metadata(partial(&linux)).unwrap().len();
    assert!(received > 0 && received < requirement.download_bytes);
    assert!(linux.has_partial_download(&requirement).unwrap());
    assert!(!linux.installed().unwrap());
    install(&make("drop"), &requirement, &ca).unwrap();
    assert!(linux.installed().unwrap());
    assert!(!linux.has_partial_download(&requirement).unwrap());
    let requests = fs::read_to_string(root.join("requests.jsonl")).unwrap();
    assert!(requests.contains(&format!("bytes={received}-")));
    assert!(requests.contains("localhost:"));

    // A 200 response to Range must truncate/restart, never append it.
    let linux = make("ignore");
    fs::create_dir_all(partial(&linux).parent().unwrap()).unwrap();
    fs::write(partial(&linux), &bytes[..32768]).unwrap();
    requirement.url = format!("{url}/redirect/ignore");
    install(&linux, &requirement, &ca).unwrap();
    assert!(linux.installed().unwrap());

    for mode in ["416", "short", "wrong", "downgrade"] {
        let linux = make(mode);
        if mode == "416" {
            fs::create_dir_all(partial(&linux).parent().unwrap()).unwrap();
            fs::write(partial(&linux), &bytes[..32768]).unwrap();
        }
        requirement.url = format!("{url}/redirect/{mode}");
        assert!(install(&linux, &requirement, &ca).is_err(), "{mode}");
        assert!(!linux.installed().unwrap(), "{mode}");
        assert!(
            !linux.settings.join("linux-games/versions").exists(),
            "{mode}"
        );
    }
    // The private CA is required and isn't installed into system trust.
    let linux = make("untrusted");
    requirement.url = format!("{url}/redirect/ok");
    assert!(
        linux
            .install(&requirement, &SetupControl::default())
            .is_err()
    );
    assert!(!linux.installed().unwrap());

    // Terminate the installer process with a real curl child in flight.
    // A second process resumes the same persistent .part file.
    let linux = make("quit");
    requirement.url = format!("{url}/redirect/slow");
    let record = root.join("requirement.json");
    fs::write(&record, serde_json::to_vec(&requirement).unwrap()).unwrap();
    let worker = || {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "linux_games::https_tests::https_install_worker",
                "--ignored",
            ])
            .env("LIMEN_HTTPS_TEST_ROOT", root.join("quit"))
            .env("LIMEN_HTTPS_TEST_REQUIREMENT", &record)
            .env("LIMEN_HTTPS_TEST_CA", &ca)
            .env_remove("DISPLAY");
        command
    };
    // SIGTERM to the worker's group models app/process loss. curl runs in its
    // own group (setup helpers are killed as a group), so stop it too rather
    // than leave it writing the partial file behind the second launch.
    let mut child = worker().process_group(0).spawn().unwrap();
    wait_for(|| fs::metadata(partial(&linux)).is_ok_and(|m| m.len() >= 32768));
    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{}", child.id())])
            .status()
            .unwrap()
            .success()
    );
    child.wait().unwrap();
    let part = partial(&linux).display().to_string();
    let _ = Command::new("/usr/bin/pkill")
        .args(["-TERM", "-f", &part])
        .status();
    wait_for(|| {
        !Command::new("/usr/bin/pgrep")
            .args(["-f", &part])
            .status()
            .unwrap()
            .success()
    });
    let received = fs::metadata(partial(&linux)).unwrap().len();
    assert!(received < requirement.download_bytes);
    assert!(!linux.installed().unwrap());
    assert!(worker().status().unwrap().success());
    assert!(linux.installed().unwrap());
    assert!(
        fs::read_to_string(root.join("requests.jsonl"))
            .unwrap()
            .contains(&format!("bytes={received}-"))
    );
}

#[test]
#[ignore = "invoked only by the HTTPS qualification parent with a private fixture"]
fn https_install_worker() {
    let root = PathBuf::from(std::env::var_os("LIMEN_HTTPS_TEST_ROOT").unwrap());
    let record = PathBuf::from(std::env::var_os("LIMEN_HTTPS_TEST_REQUIREMENT").unwrap());
    let ca = PathBuf::from(std::env::var_os("LIMEN_HTTPS_TEST_CA").unwrap());
    install(
        &LinuxGames::for_disk(&root.join("runtime.ext4")),
        &Requirement::read(&record).unwrap(),
        &ca,
    )
    .unwrap();
}
