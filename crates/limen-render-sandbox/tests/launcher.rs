//! Drive the real launcher binary. These checks never start a renderer.

use std::{path::Path, process::Command};

const LAUNCHER: &str = env!("CARGO_BIN_EXE_limen-render-sandbox");

fn server(directory: &Path) -> std::path::PathBuf {
    let marker = directory.join("server-ran");
    let server = directory.join("virgl_render_server");
    std::fs::write(
        &server,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    server
}

fn launcher(mode: &str, server: &Path) -> Command {
    let mut command = Command::new(LAUNCHER);
    command
        .env_clear()
        .env("LIMEN_RENDERER_SANDBOX", mode)
        .env("LIMEN_RENDERER_SANDBOX_SERVER", server);
    command
}

#[test]
fn print_profile_reports_the_profile_without_running_the_server() {
    let directory = tempfile::tempdir().unwrap();
    let server = server(directory.path());
    let output = launcher("enforce", &server)
        .arg("--print-profile")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let profile = String::from_utf8(output.stdout).unwrap();
    assert!(profile.starts_with("(version 1)\n"));
    assert!(profile.lines().any(|line| line == "(deny default)"));
    assert!(
        profile.contains(
            &std::fs::canonicalize(&server)
                .unwrap()
                .display()
                .to_string()
        )
    );
    assert!(!directory.path().join("server-ran").exists());
}

#[test]
fn off_mode_refuses_to_launch() {
    let directory = tempfile::tempdir().unwrap();
    let server = server(directory.path());
    let output = launcher("off", &server)
        .args(["--socket-fd", "3"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("LIMEN_RENDERER_SANDBOX:error:"));
    assert!(!directory.path().join("server-ran").exists());
}

/// Without Seatbelt the launcher must fail closed rather than run the server
/// unsandboxed. On macOS this path is the Mac qualification, not a unit test.
#[cfg(not(target_os = "macos"))]
#[test]
fn unsupported_platform_fails_closed() {
    let directory = tempfile::tempdir().unwrap();
    let server = server(directory.path());
    for mode in ["report", "enforce"] {
        let output = launcher(mode, &server)
            .args(["--socket-fd", "3"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(70), "{mode}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("could not apply profile"), "{stderr}");
        assert!(!directory.path().join("server-ran").exists(), "{mode}");
    }
}
