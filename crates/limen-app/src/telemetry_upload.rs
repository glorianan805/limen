//! Bounded automatic-summary scheduling. No release endpoint is approved yet.
use crate::telemetry_store::{HttpsSummaryTransport, SummaryTransport, TelemetryStore};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle, Thread},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The Cloudflare service's `/v1/events` URL, fixed when the app is built
/// (`LIMEN_TELEMETRY_ENDPOINT`, checked by `scripts/build-macos-app`). Without
/// it nothing uploads. Neither the guest nor the app's environment can set it.
pub(crate) const APPROVED_SUMMARY_ENDPOINT: Option<&str> = option_env!("LIMEN_TELEMETRY_ENDPOINT");
const RETRY_INTERVAL: Duration = Duration::from_secs(60);
const MAX_RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug)]
struct WakeState {
    requested: AtomicBool,
    stopped: AtomicBool,
}

/// One coalesced request, not an unbounded queue. Sending never waits on I/O.
#[derive(Debug, Clone)]
pub(crate) struct UploadWakeup {
    state: Arc<WakeState>,
    thread: Thread,
}
impl UploadWakeup {
    pub(crate) fn notify(&self) {
        if !self.state.stopped.load(Ordering::Acquire)
            && !self.state.requested.swap(true, Ordering::AcqRel)
        {
            self.thread.unpark();
        }
    }
}

#[derive(Debug)]
pub(crate) struct UploadWorker {
    sessions_path: PathBuf,
    wakeup: UploadWakeup,
    thread: Option<JoinHandle<()>>,
}
impl UploadWorker {
    pub(crate) fn start(store: TelemetryStore, endpoint: Option<&str>) -> Result<Option<Self>> {
        Self::with_transport(store, endpoint, HttpsSummaryTransport, RETRY_INTERVAL)
    }

    pub(crate) fn with_transport<T: SummaryTransport + Send + 'static>(
        store: TelemetryStore,
        endpoint: Option<&str>,
        transport: T,
        interval: Duration,
    ) -> Result<Option<Self>> {
        // No endpoint means no thread, timer, queue scan, transport or DNS.
        let Some(endpoint) = endpoint else {
            return Ok(None);
        };
        let endpoint = endpoint.to_owned();
        let sessions_path = store.sessions_path();
        let state = Arc::new(WakeState {
            requested: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
        });
        let worker_state = state.clone();
        let thread = thread::Builder::new()
            .name("limen-summary-upload".into())
            .spawn(move || {
                run_worker(&store, &endpoint, &transport, &worker_state, interval);
            })?;
        let wakeup = UploadWakeup {
            state,
            thread: thread.thread().clone(),
        };
        Ok(Some(Self {
            sessions_path,
            wakeup,
            thread: Some(thread),
        }))
    }

    pub(crate) fn is_for_store(&self, store: &TelemetryStore) -> bool {
        self.sessions_path == store.sessions_path()
    }
    pub(crate) fn wakeup(&self) -> UploadWakeup {
        self.wakeup.clone()
    }
    pub(crate) fn request_shutdown(&self) {
        self.wakeup.state.stopped.store(true, Ordering::Release);
        self.wakeup.thread.unpark();
    }

    /// Poll only; the worker must finish cancelling/reaping its child before
    /// `AppKit` accepts termination. Join consumes an already-finished handle.
    pub(crate) fn shutdown_complete(&mut self) -> bool {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            return false;
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        true
    }
}
impl Drop for UploadWorker {
    fn drop(&mut self) {
        self.request_shutdown();
        // Fallback destruction never blocks. Normal native Quit explicitly
        // waits through shutdown_complete before allowing process termination.
        self.thread.take();
    }
}

fn run_worker<T: SummaryTransport>(
    store: &TelemetryStore,
    endpoint: &str,
    transport: &T,
    state: &WakeState,
    interval: Duration,
) {
    let mut next_allowed = Instant::now();
    let mut retry_at = None;
    let mut backoff = interval;
    while !state.stopped.load(Ordering::Acquire) {
        let now = Instant::now();
        let requested = state.requested.load(Ordering::Acquire);
        let due = requested || retry_at.is_some_and(|at| now >= at);
        if due && now >= next_allowed {
            state.requested.store(false, Ordering::Release);
            if store.has_pending().unwrap_or(true) {
                let now_unix = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let result =
                    store.upload_pending_controlled(endpoint, transport, now_unix, &|| {
                        !state.stopped.load(Ordering::Acquire)
                    });
                let completed = Instant::now();
                next_allowed = completed + interval;
                let pending = store.has_pending().unwrap_or(true);
                retry_at = pending.then_some(completed + backoff);
                backoff = if result.is_err() {
                    backoff.saturating_mul(2).min(MAX_RETRY_INTERVAL)
                } else {
                    interval
                };
            } else {
                retry_at = None;
                backoff = interval;
            }
            continue;
        }
        let deadline = if requested {
            Some(next_allowed)
        } else {
            retry_at
        };
        if let Some(deadline) = deadline {
            thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
        } else {
            thread::park();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        telemetry::{ConsentChoice, RouteSummary},
        telemetry_runtime::SessionTelemetry,
    };
    use std::sync::{Mutex, atomic::AtomicUsize, mpsc};
    const ID: &str = "0123456789abcdef0123456789abcdef";
    const ENDPOINT: &str = "https://example.invalid/v1/events";
    const INTERVAL: Duration = Duration::from_millis(40);
    struct FakeState {
        calls: AtomicUsize,
        active: AtomicUsize,
        maximum_active: AtomicUsize,
        completed: AtomicUsize,
        cancelled: AtomicBool,
        release: AtomicBool,
        failures: usize,
        entered: mpsc::Sender<Instant>,
        bodies: Mutex<Vec<serde_json::Value>>,
    }
    struct Fake(Arc<FakeState>);
    impl SummaryTransport for Fake {
        fn post(&self, endpoint: &str, body: &[u8]) -> Result<()> {
            self.post_controlled(endpoint, body, &|| true)
        }
        fn post_controlled(
            &self,
            _endpoint: &str,
            body: &[u8],
            allowed: &dyn Fn() -> bool,
        ) -> Result<()> {
            anyhow::ensure!(allowed(), "cancelled before fake transport");
            let call = self.0.calls.fetch_add(1, Ordering::AcqRel);
            let active = self.0.active.fetch_add(1, Ordering::AcqRel) + 1;
            self.0.maximum_active.fetch_max(active, Ordering::AcqRel);
            self.0
                .bodies
                .lock()
                .unwrap()
                .push(serde_json::from_slice(body)?);
            self.0.entered.send(Instant::now()).unwrap();
            while !self.0.release.load(Ordering::Acquire) && allowed() {
                thread::sleep(Duration::from_millis(1));
            }
            let cancelled = !allowed();
            self.0.cancelled.store(cancelled, Ordering::Release);
            self.0.active.fetch_sub(1, Ordering::AcqRel);
            self.0.completed.fetch_add(1, Ordering::AcqRel);
            anyhow::ensure!(!cancelled, "cancelled during fake transport");
            anyhow::ensure!(call >= self.0.failures, "simulated offline transport");
            Ok(())
        }
    }
    fn fake(block: bool, fail_first: bool) -> (Arc<FakeState>, mpsc::Receiver<Instant>) {
        let (tx, rx) = mpsc::channel();
        (
            Arc::new(FakeState {
                calls: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
                maximum_active: AtomicUsize::new(0),
                completed: AtomicUsize::new(0),
                cancelled: AtomicBool::new(false),
                release: AtomicBool::new(!block),
                failures: usize::from(fail_first),
                entered: tx,
                bodies: Mutex::new(Vec::new()),
            }),
            rx,
        )
    }
    fn store() -> (tempfile::TempDir, TelemetryStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(directory.path()).unwrap();
        store.set_consent(ConsentChoice::Granted, 1).unwrap();
        (directory, store)
    }
    fn final_guest(store: &TelemetryStore, wakeup: Option<UploadWakeup>) {
        let logs = store.sessions_path().parent().unwrap().join("guest-logs");
        let mut telemetry =
            SessionTelemetry::new(store.clone(), &logs, "test-build", RouteSummary::default())
                .unwrap();
        telemetry.set_upload_wakeup(wakeup);
        let source = logs.join("sessions");
        std::fs::create_dir_all(&source).unwrap();
        let event = serde_json::json!({
            "schema_version":1, "session_id":ID, "started_unix_seconds":100,
            "started_monotonic_ns":1000, "duration_ms":1234, "steam_app_id":230_410,
            "executable_name":"Warframe.exe", "process_role":"game",
            "requested_route":"dxvk-kosmickrisp", "lean":true,
            "graphics_pipeline_library":false, "status":0, "windows_exception":null
        });
        std::fs::write(
            source.join(format!("{ID}.json")),
            serde_json::to_vec(&event).unwrap(),
        )
        .unwrap();
        telemetry.poll().unwrap();
    }
    fn until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "worker did not make bounded progress"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn stop(mut worker: UploadWorker) {
        worker.request_shutdown();
        until(|| worker.shutdown_complete());
    }
    #[test]
    fn absent_endpoint_creates_no_worker_or_store_files() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("not-created");
        let store = TelemetryStore::open(&root).unwrap();
        let (fake, _rx) = fake(false, false);
        assert!(
            UploadWorker::with_transport(store, None, Fake(fake.clone()), INTERVAL)
                .unwrap()
                .is_none()
        );
        assert!(!root.exists());
        assert_eq!(fake.calls.load(Ordering::Acquire), 0);
        assert!(
            APPROVED_SUMMARY_ENDPOINT
                .is_none_or(|url| url.starts_with("https://") && url.ends_with("/v1/events"))
        );
    }
    #[test]
    fn undecided_and_declined_cannot_schedule_transport() {
        let (directory, store) = store();
        final_guest(&store, None);
        std::fs::remove_file(directory.path().join("telemetry-consent.json")).unwrap();
        let (fake, rx) = fake(false, false);
        let worker = UploadWorker::with_transport(
            store.clone(),
            Some("invalid"),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        assert!(rx.recv_timeout(INTERVAL * 3).is_err());
        TelemetryStore::open(directory.path())
            .unwrap()
            .set_consent(ConsentChoice::Declined, 101)
            .unwrap();
        worker.wakeup().notify();
        assert!(rx.recv_timeout(INTERVAL * 2).is_err());
        assert!(!store.has_pending().unwrap());
        stop(worker);
        assert_eq!(fake.calls.load(Ordering::Acquire), 0);
    }
    #[test]
    fn real_final_lifecycle_handoff_wakes_one_background_upload() {
        let (_directory, store) = store();
        let (fake, rx) = fake(false, false);
        let worker = UploadWorker::with_transport(
            store.clone(),
            Some(ENDPOINT),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        final_guest(&store, Some(worker.wakeup()));
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        until(|| !store.has_pending().unwrap());
        assert_eq!(fake.calls.load(Ordering::Acquire), 1);
        let body = fake.bodies.lock().unwrap();
        assert_eq!(body[0]["events"][0]["steam_app_id"], 230_410);
        assert!(!body[0].to_string().contains("Warframe.exe"));
        drop(body);
        assert!(store.sessions().unwrap()[0].finalized);
        stop(worker);
    }
    #[test]
    fn wake_storm_coalesces_and_retry_respects_deadline_and_single_attempt() {
        let (_directory, store) = store();
        final_guest(&store, None);
        let (fake, rx) = fake(true, true);
        let worker = UploadWorker::with_transport(
            store.clone(),
            Some(ENDPOINT),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        for _ in 0..10_000 {
            worker.wakeup().notify();
        }
        let other = TelemetryStore::open(store.sessions_path().parent().unwrap()).unwrap();
        assert_eq!(
            other
                .upload_pending(ENDPOINT, &Fake(fake.clone()), 101)
                .unwrap(),
            0
        );
        assert_eq!(fake.calls.load(Ordering::Acquire), 1);
        let released = Instant::now();
        fake.release.store(true, Ordering::Release);
        let retry = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(retry.duration_since(released) >= INTERVAL);
        until(|| !store.has_pending().unwrap());
        assert!(rx.recv_timeout(INTERVAL * 2).is_err());
        assert_eq!(fake.calls.load(Ordering::Acquire), 2);
        assert_eq!(fake.maximum_active.load(Ordering::Acquire), 1);
        stop(worker);
    }
    #[test]
    fn separate_store_revocation_cancels_inflight_and_stops_retries() {
        let (directory, store) = store();
        final_guest(&store, None);
        let (fake, rx) = fake(true, false);
        let worker = UploadWorker::with_transport(
            store.clone(),
            Some(ENDPOINT),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        TelemetryStore::open(directory.path())
            .unwrap()
            .set_consent(ConsentChoice::Declined, 101)
            .unwrap();
        until(|| fake.completed.load(Ordering::Acquire) == 1);
        assert!(fake.cancelled.load(Ordering::Acquire));
        for _ in 0..100 {
            worker.wakeup().notify();
        }
        assert!(rx.recv_timeout(INTERVAL * 3).is_err());
        assert_eq!(fake.calls.load(Ordering::Acquire), 1);
        assert!(!store.has_pending().unwrap());
        stop(worker);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_aliases_share_inflight_exclusion_and_same_second_revocation() {
        // The default macOS TMPDIR is under /var, which "/tmp/../.." reaches
        // only through another symlink that the store rightly rejects. Keep
        // the disposable fixture under /private/tmp so both aliases resolve.
        let directory = tempfile::tempdir_in("/private/tmp").unwrap();
        let root = directory.path().join("not-created/nested");
        let suffix = root.strip_prefix("/").unwrap();
        let first = TelemetryStore::open(&PathBuf::from("/tmp/../..").join(suffix)).unwrap();
        let other =
            TelemetryStore::open(&PathBuf::from("/private/tmp/../..").join(suffix)).unwrap();
        assert!(!root.exists());
        first.set_consent(ConsentChoice::Granted, 1).unwrap();
        final_guest(&first, None);
        let (fake, rx) = fake(true, false);
        let worker = UploadWorker::with_transport(
            first.clone(),
            Some(ENDPOINT),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        assert!(worker.is_for_store(&other));
        assert!(worker.is_for_store(&TelemetryStore::open(&root).unwrap()));
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let (manual, _rx) = self::fake(false, false);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            other
                .upload_pending(ENDPOINT, &Fake(manual.clone()), now)
                .unwrap(),
            0
        );
        assert_eq!(manual.calls.load(Ordering::Acquire), 0);
        // Both persisted timestamps and final consent contents equal those at
        // upload start. Only shared generation tracking catches this revoke.
        other.set_consent(ConsentChoice::Declined, 1).unwrap();
        other.set_consent(ConsentChoice::Granted, 1).unwrap();
        until(|| fake.completed.load(Ordering::Acquire) == 1);
        assert!(fake.cancelled.load(Ordering::Acquire));
        assert!(rx.recv_timeout(INTERVAL * 3).is_err());
        assert_eq!(fake.calls.load(Ordering::Acquire), 1);
        assert!(!first.has_pending().unwrap());
        stop(worker);
    }
    #[test]
    fn fallback_drop_cancels_without_waiting_for_transport_or_losing_queue() {
        let (_directory, store) = store();
        final_guest(&store, None);
        let (fake, rx) = fake(true, false);
        let mut worker = UploadWorker::with_transport(
            store.clone(),
            Some(ENDPOINT),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let handle = worker.thread.take().unwrap();
        let started = Instant::now();
        drop(worker);
        assert!(started.elapsed() < Duration::from_millis(100));
        until(|| handle.is_finished());
        handle.join().unwrap();
        assert!(fake.cancelled.load(Ordering::Acquire));
        assert!(store.has_pending().unwrap());
    }
    #[test]
    fn repeated_failure_uses_exponential_backoff_and_retains_queue() {
        let (_directory, store) = store();
        final_guest(&store, None);
        let (mut fake, rx) = fake(false, false);
        Arc::get_mut(&mut fake).unwrap().failures = usize::MAX;
        let worker = UploadWorker::with_transport(
            store.clone(),
            Some(ENDPOINT),
            Fake(fake.clone()),
            INTERVAL,
        )
        .unwrap()
        .unwrap();
        let first = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let second = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let third = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(second.duration_since(first) >= INTERVAL);
        assert!(third.duration_since(second) >= INTERVAL * 2);
        stop(worker);
        assert_eq!(fake.calls.load(Ordering::Acquire), 3);
        assert!(store.has_pending().unwrap());
    }

    #[test]
    fn idle_shutdown_wakes_parked_worker() {
        let (_directory, store) = store();
        let (fake, _rx) = fake(false, false);
        let worker = UploadWorker::with_transport(store, Some(ENDPOINT), Fake(fake), INTERVAL)
            .unwrap()
            .unwrap();
        stop(worker);
    }
}
