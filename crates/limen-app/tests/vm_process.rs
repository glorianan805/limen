#![allow(dead_code)]

#[path = "../src/private_storage.rs"]
mod private_storage;
#[path = "../src/session_log.rs"]
mod session_log;
#[path = "../src/shader_activity.rs"]
mod shader_activity;
#[path = "../src/storage_capacity.rs"]
mod storage_capacity;
#[path = "../src/storage_retention.rs"]
mod storage_retention;
#[path = "../src/vm_output.rs"]
mod vm_output;
#[path = "../src/vm_process.rs"]
mod vm_process;

use limen_disk_lease::{DiskAccess, DiskReuseState, DiskSession, disk_reuse_state};
use std::{
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};
use tempfile::tempdir;
use vm_process::{TerminationFault, VmmProcess};

fn process(script: &str, disk_session: Option<DiskSession>) -> VmmProcess {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    let mut process = VmmProcess::new(child, disk_session);
    process.start_output_capture(None).unwrap();
    process
}

fn wait_for_exit(process: &mut VmmProcess) {
    loop {
        if process.try_wait().unwrap().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn writable_session(path: &Path) -> DiskSession {
    let mut session = DiskSession::acquire(path, DiskAccess::Writable).unwrap();
    session.activate_mutable().unwrap();
    session
}

#[test]
fn injected_kill_failure_retains_process_for_successful_retry() {
    let mut process = process("sleep 60", None);
    process.inject_termination_fault(TerminationFault::Kill);

    let error = process.force_terminate().unwrap_err();

    assert!(error.to_string().contains("injected kill failure"));
    process.force_terminate().unwrap();
}

#[test]
fn injected_wait_failure_retains_process_for_successful_retry() {
    let mut process = process("sleep 60", None);
    process.inject_termination_fault(TerminationFault::Wait);

    let error = process.force_terminate().unwrap_err();

    assert!(error.to_string().contains("injected wait failure"));
    process.force_terminate().unwrap();
}

#[test]
fn final_output_drain_preserves_control_report_after_child_exit() {
    let mut process = process(
        "i=0; while [ $i -lt 2000 ]; do echo noise-$i; i=$((i+1)); done; echo 'LIMEN_CAPABILITIES_REPORT:{}'; exit 0",
        None,
    );
    wait_for_exit(&mut process);

    let lines = process.drain_output_after_exit();

    assert!(
        lines
            .lines
            .iter()
            .any(|line| line.line == "LIMEN_CAPABILITIES_REPORT:{}")
    );
}

#[test]
fn clean_process_completion_clears_owned_disk_quarantine() {
    let directory = tempdir().unwrap();
    let disk = directory.path().join("runtime.ext4");
    let mut process = process("exit 0", Some(writable_session(&disk)));
    wait_for_exit(&mut process);

    process.finish_clean().unwrap();

    assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
}

#[test]
fn forced_process_completion_preserves_owned_disk_quarantine() {
    let directory = tempdir().unwrap();
    let disk = directory.path().join("runtime.ext4");
    let mut process = process("sleep 60", Some(writable_session(&disk)));

    process.force_terminate().unwrap();
    process.finish_uncertain();

    assert_eq!(
        disk_reuse_state(&disk).unwrap(),
        DiskReuseState::Quarantined
    );
}
