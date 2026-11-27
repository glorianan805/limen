//! Positive local evidence only. An unfinished session is never a crash signal.
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{Read, Write},
    path::Path,
    sync::OnceLock,
};

static RUN: OnceLock<String> = OnceLock::new();
const PANIC: &[u8] = b"limen-main-thread-panic-v1\n";

pub(crate) fn current_run() -> Option<&'static str> {
    RUN.get().map(String::as_str)
}

/// Install once on the app's main thread, before creating session observers.
/// The hook writes no panic message, backtrace, account or path into a summary.
pub fn install(root: &Path) {
    let mut entropy = [0_u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut entropy))
        .is_err()
    {
        return;
    }
    let mut id = String::with_capacity(32);
    for byte in entropy {
        let _ = write!(id, "{byte:02x}");
    }
    let directory = root.join("app-health");
    if crate::private_storage::private_dir(&directory).is_err() || RUN.set(id.clone()).is_err() {
        return;
    }
    let main = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == main {
            // No locks or telemetry-store access in a failing main thread.
            let _ = save_marker(&directory.join(&id));
        }
        previous(info);
    }));
}

fn save_marker(path: &Path) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(PANIC)?;
    file.sync_all()
}

pub(crate) fn recorded(root: &Path, versions: &BTreeMap<String, String>) -> bool {
    let Some(id) = versions.get("limen-run-id") else {
        return false;
    };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let path = root.join("app-health").join(id);
    crate::storage_retention::real_path(&path).is_ok()
        && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == PANIC.len() as u64)
        && std::fs::read(path).is_ok_and(|v| v == PANIC)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panic_child() {
        if let Some(root) = std::env::var_os("LIMEN_HEALTH_PANIC_TEST") {
            install(Path::new(&root));
            panic!("fixture panic text must never enter the marker");
        }
    }
    #[test]
    fn observed_panic_writes_only_the_fixed_marker() {
        let root = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "app_health::tests::panic_child", "--nocapture"])
            .env("LIMEN_HEALTH_PANIC_TEST", root.path())
            .output()
            .unwrap();
        assert!(!result.status.success());
        let markers = std::fs::read_dir(root.path().join("app-health"))
            .unwrap()
            .collect::<Vec<_>>();
        assert_eq!(markers.len(), 1);
        assert_eq!(
            std::fs::read(markers[0].as_ref().unwrap().path()).unwrap(),
            PANIC
        );
    }
    #[test]
    fn only_a_complete_matching_positive_marker_counts() {
        let root = tempfile::tempdir().unwrap();
        let versions = BTreeMap::from([("limen-run-id".into(), "a".repeat(32))]);
        assert!(!recorded(root.path(), &versions));
        let directory = root.path().join("app-health");
        std::fs::create_dir(&directory).unwrap();
        save_marker(&directory.join("a".repeat(32))).unwrap();
        assert!(recorded(root.path(), &versions));
        assert!(!recorded(
            root.path(),
            &BTreeMap::from([("limen-run-id".into(), "b".repeat(32))])
        ));
        assert!(!recorded(
            root.path(),
            &BTreeMap::from([("limen-run-id".into(), "../outside".into())])
        ));
        std::fs::write(directory.join("a".repeat(32)), b"partial").unwrap();
        assert!(!recorded(root.path(), &versions));
    }
}
