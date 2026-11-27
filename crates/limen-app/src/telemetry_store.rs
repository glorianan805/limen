//! Private telemetry persistence, strict upload consent, and tester-reviewed reports.
use crate::telemetry::{
    ConsentChoice, ConsentRecord, ConsentRequired, PRIVACY_VERSION, SCHEMA_VERSION, SessionRecord,
    UploadEvent,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_JSON: u64 = 256 * 1024;
const QUEUE_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;
const MAX_PENDING: usize = 256;

// Separate store instances share these short queue-edit critical sections.
// No filesystem edit lock is held while transport is running.
static QUEUE_EDITS: Mutex<()> = Mutex::new(());
static QUEUE_GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
struct StoreCoordination {
    upload_active: AtomicBool,
    consent_generation: AtomicU64,
}

fn store_coordination(root: &Path) -> Result<Arc<StoreCoordination>> {
    static STORES: OnceLock<Mutex<BTreeMap<PathBuf, Weak<StoreCoordination>>>> = OnceLock::new();
    let mut stores = STORES
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .map_err(|_| anyhow::anyhow!("telemetry store registry poisoned"))?;
    stores.retain(|_, state| state.strong_count() > 0);
    let state = stores.get(root).and_then(Weak::upgrade).unwrap_or_default();
    stores.insert(root.to_owned(), Arc::downgrade(&state));
    Ok(state)
}

// Resolve accepted OS aliases before selecting the in-process coordinator. The
// data directory need not exist yet: resolve its deepest existing ancestor and
// preserve only the missing normal path components. Opening a store stays read-only.
fn physical_store_root(path: &Path) -> Result<PathBuf> {
    crate::storage_retention::real_path(path)?;
    let mut ancestor = path.to_owned();
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(&ancestor) {
            Ok(mut root) => {
                for component in missing.into_iter().rev() {
                    root.push(component);
                }
                crate::storage_retention::real_path(&root)?;
                return Ok(root);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let component = ancestor
                    .file_name()
                    .context("telemetry root has an unresolved parent component")?
                    .to_owned();
                missing.push(component);
                ensure!(ancestor.pop(), "telemetry root has no existing ancestor");
            }
            Err(error) => return Err(error.into()),
        }
    }
}

struct UploadAttempt<'a>(&'a AtomicBool);
impl<'a> UploadAttempt<'a> {
    fn acquire(active: &'a AtomicBool) -> Option<Self> {
        active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(active))
    }
}
impl Drop for UploadAttempt<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone)]
pub struct TelemetryStore {
    root: PathBuf,
    coordination: Arc<StoreCoordination>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueuedEvent {
    #[serde(default)]
    generation: u64,
    queued_unix_seconds: u64,
    event: UploadEvent,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueuedCommunityEvent {
    generation: u64,
    queued_unix_seconds: u64,
    event: crate::community_events::CommunityEvent,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupIdentity {
    month: u64,
    install_id: String,
    started: u64,
    completed: std::collections::BTreeSet<crate::community_events::SetupStep>,
}

impl TelemetryStore {
    /// Counts only the three fixed setting categories, never typed values.
    /// # Errors
    /// Returns an error if the local counter cannot be read or saved.
    pub fn note_settings_change(&self, game: Option<u32>, category: &str) -> Result<()> {
        let path = self.root.join("setting-changes.json");
        let mut counts: std::collections::BTreeMap<
            String,
            crate::community_insights::SettingChanges,
        > = if path.try_exists()? {
            read_json(&path)?
        } else {
            std::collections::BTreeMap::default()
        };
        ensure!(counts.len() <= 2000, "too many setting counters");
        let count = counts
            .entry(game.map_or_else(|| "all".into(), |id| id.to_string()))
            .or_default();
        let value = match category {
            "graphics" => &mut count.graphics,
            "compilation" => &mut count.compilation,
            "display" => &mut count.display,
            _ => anyhow::bail!("invalid setting category"),
        };
        *value = value.saturating_add(1).min(1_000_000);
        atomic_json(&path, &counts)
    }
    pub(crate) fn take_settings_changes(
        &self,
        game: Option<u32>,
    ) -> Result<crate::community_insights::SettingChanges> {
        let path = self.root.join("setting-changes.json");
        if !path.try_exists()? {
            return Ok(crate::community_insights::SettingChanges::default());
        }
        let mut counts: std::collections::BTreeMap<
            String,
            crate::community_insights::SettingChanges,
        > = read_json(&path)?;
        let mut total = counts.remove("all").unwrap_or_default();
        if let Some(game) = game
            && let Some(c) = counts.remove(&game.to_string())
        {
            total.graphics = total.graphics.saturating_add(c.graphics).min(1_000_000);
            total.compilation = total
                .compilation
                .saturating_add(c.compilation)
                .min(1_000_000);
            total.display = total.display.saturating_add(c.display).min(1_000_000);
        }
        atomic_json(&path, &counts)?;
        Ok(total)
    }
    /// Does not create directories or contact a server.
    ///
    /// # Errors
    ///
    /// Returns an error when the root is not absolute or its physical store
    /// path cannot be resolved.
    pub fn open(data_root: &Path) -> Result<Self> {
        ensure!(data_root.is_absolute(), "telemetry root must be absolute");
        let root = physical_store_root(data_root)?;
        Ok(Self {
            coordination: store_coordination(&root)?,
            root,
        })
    }
    #[must_use]
    pub fn sessions_path(&self) -> PathBuf {
        self.root.join("Sessions")
    }
    pub(crate) fn data_root(&self) -> &Path {
        &self.root
    }
    fn consent_path(&self) -> PathBuf {
        self.root.join("telemetry-consent.json")
    }
    fn queue_path(&self) -> PathBuf {
        self.root.join("TelemetryPending")
    }
    fn community_queue_path(&self) -> PathBuf {
        self.root.join("CommunityPending")
    }
    /// Save the local rating even when sharing is off; queue only a current,
    /// finalized known-title session within the service's seven-day window.
    /// # Errors
    /// Returns an error for an invalid session, poisoned queue or failed write.
    pub fn rate_session(
        &self,
        record: &SessionRecord,
        rating: crate::community_events::Rating,
        now: u64,
    ) -> Result<()> {
        ensure!(
            valid_id(&record.session_id) && record.finalized,
            "invalid rated session"
        );
        let event = crate::community_events::RatingEvent {
            schema_version: SCHEMA_VERSION,
            event_id: record.session_id.clone(),
            rating,
        };
        private_dir(&self.root.join("Ratings"))?;
        atomic_json(
            &self
                .root
                .join("Ratings")
                .join(format!("{}.json", record.session_id)),
            &event,
        )?;
        if record
            .identity
            .steam_app_id
            .is_some_and(|id| id != 0 && id != 480)
            && record.started_unix_seconds >= self.consent()?.decided_unix_seconds
            && now.saturating_sub(
                record
                    .started_unix_seconds
                    .saturating_add(record.duration_ms / 1000),
            ) <= QUEUE_AGE_SECONDS
        {
            self.queue_community(crate::community_events::CommunityEvent::Rating(event), now)?;
        }
        Ok(())
    }
    /// # Errors
    /// Returns an error when the local daily prompt history cannot be read.
    pub fn rating_prompt_days(&self) -> Result<std::collections::BTreeMap<u32, u64>> {
        let path = self.root.join("rating-prompts.json");
        if path.try_exists()? {
            read_json(&path)
        } else {
            Ok(std::collections::BTreeMap::new())
        }
    }
    /// # Errors
    /// Returns an error when the local daily prompt history cannot be saved.
    pub fn record_rating_prompt(&self, game: u32, day: u64) -> Result<()> {
        let mut shown = self.rating_prompt_days()?;
        shown.insert(game, day);
        shown.retain(|_, v| *v >= day.saturating_sub(2));
        atomic_json(&self.root.join("rating-prompts.json"), &shown)
    }
    /// # Errors
    /// Returns an error when a local rating is malformed or unreadable.
    pub fn session_rating(&self, id: &str) -> Result<Option<crate::community_events::Rating>> {
        ensure!(valid_id(id), "invalid session");
        let path = self.root.join("Ratings").join(format!("{id}.json"));
        if !path.try_exists()? {
            return Ok(None);
        }
        Ok(Some(
            read_json::<crate::community_events::RatingEvent>(&path)?.rating,
        ))
    }
    fn queue_community(
        &self,
        event: crate::community_events::CommunityEvent,
        now: u64,
    ) -> Result<()> {
        let _edit = QUEUE_EDITS
            .lock()
            .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
        if self.consent()?.choice != ConsentChoice::Granted {
            return Ok(());
        }
        private_dir(&self.community_queue_path())?;
        let key = event.key();
        let path = self.community_queue_path().join(format!("{key}.json"));
        if path.try_exists()? {
            QUEUE_GENERATION.fetch_max(
                read_json::<QueuedCommunityEvent>(&path)?.generation,
                Ordering::Relaxed,
            );
        }
        let generation = QUEUE_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        let mut retained = Vec::new();
        for existing in json_files(&self.community_queue_path())? {
            let queued: QueuedCommunityEvent = read_json(&existing)?;
            if now.saturating_sub(queued.queued_unix_seconds) > QUEUE_AGE_SECONDS {
                fs::remove_file(existing)?;
            } else {
                retained.push((queued.queued_unix_seconds, existing));
            }
        }
        retained.sort();
        let dropped = retained.len().saturating_sub(MAX_PENDING - 1);
        for (_, existing) in retained.into_iter().take(dropped) {
            fs::remove_file(existing)?;
        }
        atomic_json(
            &path,
            &QueuedCommunityEvent {
                generation,
                queued_unix_seconds: now,
                event,
            },
        )
    }
    /// First-run progress is opt-in only. An existing installation without a
    /// funnel record isn't retroactively treated as a new setup after upgrade.
    /// # Errors
    /// Returns an error when consent/identity persistence or queueing fails.
    pub fn setup_step(
        &self,
        step: crate::community_events::SetupStep,
        failure_kind: Option<crate::community_events::SetupFailure>,
        steam_signed_in: Option<bool>,
        now: u64,
    ) -> Result<()> {
        use crate::community_events::{CommunityEvent, SetupEvent, SetupStep, month_id};
        if self.consent()?.choice != ConsentChoice::Granted {
            return Ok(());
        }
        let path = self.root.join("setup-progress.json");
        let mut identity = if path.try_exists()? {
            read_json::<SetupIdentity>(&path)?
        } else {
            if step != SetupStep::SetupStarted
                || self
                    .root
                    .join("machines/default/runtime.ext4")
                    .try_exists()?
            {
                return Ok(());
            }
            SetupIdentity {
                month: month_id(now),
                install_id: random_install_id()?,
                started: now,
                completed: std::collections::BTreeSet::default(),
            }
        };
        if identity.month != month_id(now) {
            identity.month = month_id(now);
            identity.install_id = random_install_id()?;
        }
        if !identity.completed.insert(step) {
            atomic_json(&path, &identity)?;
            return Ok(());
        }
        self.queue_community(
            CommunityEvent::Setup(SetupEvent {
                schema_version: SCHEMA_VERSION,
                install_id: identity.install_id.clone(),
                step,
                elapsed_seconds: now.saturating_sub(identity.started).min(31 * 86400),
                failure_kind,
                steam_signed_in,
            }),
            now,
        )?;
        atomic_json(&path, &identity)
    }
    /// # Errors
    ///
    /// Returns an error when the consent file cannot be read or has an
    /// unsupported format.
    pub fn consent(&self) -> Result<ConsentRecord> {
        let path = self.consent_path();
        if !path.try_exists()? {
            return Ok(ConsentRecord::default());
        }
        let record: ConsentRecord = read_json(&path)?;
        ensure!(
            record.schema_version == SCHEMA_VERSION,
            "unsupported telemetry consent format"
        );
        // A changed disclosure requires another decision rather than silently
        // expanding an earlier permission.
        if record.privacy_version != PRIVACY_VERSION {
            return Ok(ConsentRecord::default());
        }
        Ok(record)
    }
    /// # Errors
    ///
    /// Returns [`ConsentRequired`] when the player has not decided yet, or an
    /// error when the consent file cannot be read.
    pub fn require_decision(&self) -> Result<ConsentRecord> {
        let record = self.consent()?;
        if record.choice == ConsentChoice::Undecided {
            return Err(ConsentRequired.into());
        }
        Ok(record)
    }
    /// The caller must obtain an explicit Yes or No from the player. Revocation
    /// deletes unsent automatic summaries; local session history is retained.
    ///
    /// # Errors
    ///
    /// Returns an error when the choice is undecided, the queue lock is
    /// poisoned, or the consent record or queue cannot be written.
    pub fn set_consent(&self, choice: ConsentChoice, now: u64) -> Result<()> {
        ensure!(
            choice != ConsentChoice::Undecided,
            "consent needs an explicit choice"
        );
        let _edit = QUEUE_EDITS
            .lock()
            .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
        private_dir(&self.root)?;
        atomic_json(
            &self.consent_path(),
            &ConsentRecord {
                schema_version: SCHEMA_VERSION,
                privacy_version: PRIVACY_VERSION,
                choice,
                decided_unix_seconds: now,
            },
        )?;
        // Cancels even a revoke/regrant within one wall-clock second, including
        // through a separately opened store in this app process.
        self.coordination
            .consent_generation
            .fetch_add(1, Ordering::AcqRel);
        if choice == ConsentChoice::Declined {
            self.clear_pending_locked()?;
        }
        Ok(())
    }
    /// Persist a completed or hang-checkpointed record, and queue only a
    /// finalized known-title session collected after consent was granted.
    ///
    /// # Errors
    ///
    /// Returns an error when the record identity or schema is invalid, or the
    /// record or its queued summary cannot be written.
    pub fn save_session(&self, record: &SessionRecord, final_record: bool, now: u64) -> Result<()> {
        ensure!(valid_id(&record.session_id), "invalid session identity");
        ensure!(
            record.schema_version == SCHEMA_VERSION,
            "unsupported session schema"
        );
        private_dir(&self.sessions_path())?;
        let mut saved_record = record.clone();
        saved_record.finalized = final_record;
        atomic_json_with_durability(
            &self
                .sessions_path()
                .join(format!("{}.json", record.session_id)),
            &saved_record,
            final_record,
        )?;
        let _edit = QUEUE_EDITS
            .lock()
            .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
        let consent = self.consent()?;
        if final_record
            && consent.choice == ConsentChoice::Granted
            && record.started_unix_seconds >= consent.decided_unix_seconds
            && let Some(event) = record.upload_event()
        {
            private_dir(&self.queue_path())?;
            let path = self
                .queue_path()
                .join(format!("{}.json", record.session_id));
            let previous = if path.try_exists()? {
                read_json::<QueuedEvent>(&path)?.generation
            } else {
                0
            };
            let generation = previous
                .max(QUEUE_GENERATION.load(Ordering::Relaxed))
                .checked_add(1)
                .context("telemetry queue generation exhausted")?;
            QUEUE_GENERATION.store(generation, Ordering::Relaxed);
            atomic_json(
                &path,
                &QueuedEvent {
                    generation,
                    queued_unix_seconds: now,
                    event,
                },
            )?;
            self.prune_pending(now)?;
        }
        Ok(())
    }
    /// Session records, newest first. An unreadable or unsupported record is
    /// skipped, so one bad file never hides the rest of History.
    ///
    /// # Errors
    ///
    /// Returns an error when the sessions folder cannot be listed.
    pub fn sessions(&self) -> Result<Vec<SessionRecord>> {
        let mut result = Vec::new();
        for path in json_files(&self.sessions_path())? {
            match read_json::<SessionRecord>(&path) {
                Ok(record) if record.schema_version == SCHEMA_VERSION => result.push(record),
                Ok(_) => eprintln!(
                    "Session history: skipped {}: unsupported record",
                    path.display()
                ),
                Err(error) => eprintln!("Session history: skipped {}: {error:#}", path.display()),
            }
        }
        result.sort_by_key(|record| std::cmp::Reverse(record.started_unix_seconds));
        Ok(result)
    }
    /// # Errors
    ///
    /// Returns an error when the queue lock is poisoned or a pending summary
    /// cannot be removed.
    pub fn clear_pending(&self) -> Result<()> {
        let _edit = QUEUE_EDITS
            .lock()
            .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
        self.clear_pending_locked()
    }
    fn clear_pending_locked(&self) -> Result<()> {
        for path in json_files(&self.queue_path())? {
            fs::remove_file(path)?;
        }
        for path in json_files(&self.community_queue_path())? {
            fs::remove_file(path)?;
        }
        Ok(())
    }
    pub(crate) fn has_pending(&self) -> Result<bool> {
        let _edit = QUEUE_EDITS
            .lock()
            .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
        Ok(!json_files(&self.queue_path())?.is_empty()
            || !json_files(&self.community_queue_path())?.is_empty())
    }
    fn prune_pending(&self, now: u64) -> Result<()> {
        let mut retained = Vec::new();
        for path in json_files(&self.queue_path())? {
            let event: QueuedEvent = read_json(&path)?;
            if now.saturating_sub(event.queued_unix_seconds) > QUEUE_AGE_SECONDS
                || event.queued_unix_seconds > now.saturating_add(300)
            {
                fs::remove_file(path)?;
            } else {
                retained.push((event.queued_unix_seconds, path));
            }
        }
        retained.sort();
        let drop_count = retained.len().saturating_sub(MAX_PENDING);
        for (_, path) in retained.into_iter().take(drop_count) {
            fs::remove_file(path)?;
        }
        Ok(())
    }
    /// Upload through the bounded system HTTPS transport. The native app calls
    /// this on its worker only after a deployment endpoint has been approved.
    ///
    /// # Errors
    ///
    /// Returns an error under the same conditions as [`Self::upload_pending`].
    pub fn upload_pending_https(&self, endpoint: &str, now: u64) -> Result<usize> {
        self.upload_pending(endpoint, &HttpsSummaryTransport, now)
    }

    /// Call from a background worker at session end or an explicit retry.
    /// Without current consent this returns before validating the endpoint or
    /// invoking the transport (including DNS). No historical backfill.
    ///
    /// # Errors
    ///
    /// Returns an error when consent cannot be read, the endpoint is invalid,
    /// or the pending queue or the transport fails.
    pub fn upload_pending(
        &self,
        endpoint: &str,
        transport: &impl SummaryTransport,
        now: u64,
    ) -> Result<usize> {
        self.upload_pending_controlled(endpoint, transport, now, &|| true)
    }

    pub(crate) fn upload_pending_controlled(
        &self,
        endpoint: &str,
        transport: &impl SummaryTransport,
        now: u64,
        keep_running: &dyn Fn() -> bool,
    ) -> Result<usize> {
        let consent = self.consent()?;
        let consent_generation = self.coordination.consent_generation.load(Ordering::Acquire);
        let allowed = || {
            keep_running()
                && consent.choice == ConsentChoice::Granted
                && self.coordination.consent_generation.load(Ordering::Acquire)
                    == consent_generation
                && self.consent().is_ok_and(|record| record == consent)
        };
        if !allowed() {
            return Ok(0);
        }
        // A second worker/manual retry never overlaps an existing attempt.
        // This permit does not prevent finalization or consent revocation.
        let Some(_attempt) = UploadAttempt::acquire(&self.coordination.upload_active) else {
            return Ok(0);
        };
        validate_endpoint(endpoint)?;
        let mut sent = 0;
        let paths = {
            let _edit = QUEUE_EDITS
                .lock()
                .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
            self.prune_pending(now)?;
            json_files(&self.queue_path())?
        };
        for chunk in paths.chunks(32) {
            if !allowed() {
                break;
            }
            let batch = {
                let _edit = QUEUE_EDITS
                    .lock()
                    .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
                let mut batch = Vec::new();
                for path in chunk {
                    if path.try_exists()? {
                        let queued = read_json::<QueuedEvent>(path)?;
                        QUEUE_GENERATION.fetch_max(queued.generation, Ordering::Relaxed);
                        batch.push((path.clone(), queued));
                    }
                }
                batch
            };
            if batch.is_empty() {
                continue;
            }
            let events: Vec<_> = batch.iter().map(|(_, queued)| &queued.event).collect();
            let body = serde_json::to_vec(
                &serde_json::json!({"schema_version": SCHEMA_VERSION, "events": events}),
            )?;
            // The production transport rechecks permission before spawn/DNS
            // and while its child runs, as well as at every batch boundary.
            transport.post_controlled(endpoint, &body, &allowed)?;
            let _edit = QUEUE_EDITS
                .lock()
                .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
            for (path, uploaded) in batch {
                if path.try_exists()?
                    && read_json::<QueuedEvent>(&path)?.generation == uploaded.generation
                {
                    fs::remove_file(path)?;
                    sent += 1;
                }
            }
        }
        let community_paths = json_files(&self.community_queue_path())?;
        for path in community_paths.iter().take(MAX_PENDING) {
            if !allowed() {
                break;
            }
            let queued: QueuedCommunityEvent = read_json(path)?;
            if now.saturating_sub(queued.queued_unix_seconds) > QUEUE_AGE_SECONDS {
                fs::remove_file(path)?;
                continue;
            }
            let base = endpoint
                .strip_suffix("/v1/events")
                .context("community events need the approved service")?;
            transport.post_controlled(
                &format!("{base}/v1/{}", queued.event.endpoint()),
                &queued.event.body()?,
                &allowed,
            )?;
            let _edit = QUEUE_EDITS
                .lock()
                .map_err(|_| anyhow::anyhow!("telemetry queue lock poisoned"))?;
            if path.try_exists()?
                && read_json::<QueuedCommunityEvent>(path)?.generation == queued.generation
            {
                fs::remove_file(path)?;
                sent += 1;
            }
        }
        Ok(sent)
    }
}

fn random_install_id() -> Result<String> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut result = String::with_capacity(32);
    for byte in bytes {
        result.push(char::from(DIGITS[usize::from(byte >> 4)]));
        result.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    Ok(result)
}

/// The shipped default is no endpoint. HTTPS and an explicit consent check are
/// required by `TelemetryStore` before a transport sees any data.
pub trait SummaryTransport {
    /// # Errors
    ///
    /// Returns an error when the summary cannot be delivered.
    fn post(&self, endpoint: &str, body: &[u8]) -> Result<()>;
    /// A transport which can block must observe cancellation while in flight.
    ///
    /// # Errors
    ///
    /// Returns an error when the upload is cancelled or delivery fails.
    fn post_controlled(
        &self,
        endpoint: &str,
        body: &[u8],
        keep_running: &dyn Fn() -> bool,
    ) -> Result<()> {
        ensure!(keep_running(), "telemetry upload cancelled");
        self.post(endpoint, body)
    }
}

/// macOS ships curl; keep its config, redirects, cookies and credentials out.
/// Call only on a worker thread. It makes at most one bounded attempt; queue
/// retention/retry is controlled above rather than by a hidden curl loop.
pub(crate) struct HttpsSummaryTransport;
impl SummaryTransport for HttpsSummaryTransport {
    fn post(&self, endpoint: &str, body: &[u8]) -> Result<()> {
        self.post_controlled(endpoint, body, &|| true)
    }
    fn post_controlled(
        &self,
        endpoint: &str,
        body: &[u8],
        keep_running: &dyn Fn() -> bool,
    ) -> Result<()> {
        validate_endpoint(endpoint)?;
        ensure!(body.len() <= 1024 * 1024, "telemetry batch too large");
        run_upload_command(
            limen_host_tools::env::command("/usr/bin/curl").args([
                "--disable",
                "--silent",
                "--show-error",
                "--fail",
                "--proto",
                "=https",
                "--connect-timeout",
                "5",
                "--max-time",
                "15",
                "--max-redirs",
                "0",
                "--request",
                "POST",
                "--header",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                endpoint,
            ]),
            body,
            keep_running,
        )
    }
}

struct UploadChild(Child);
impl Drop for UploadChild {
    fn drop(&mut self) {
        // Runs only on the upload worker, never in controller/UI Drop.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_upload_command(
    command: &mut Command,
    body: &[u8],
    keep_running: &dyn Fn() -> bool,
) -> Result<()> {
    let status = run_curl(command, body, keep_running, Duration::from_secs(16))?;
    ensure!(
        (200..300).contains(&status),
        "telemetry upload failed; retained for a later retry"
    );
    Ok(())
}

/// Runs one bounded curl whose `--write-out` is the HTTP status, and returns it.
pub(crate) fn run_curl(
    command: &mut Command,
    body: &[u8],
    keep_running: &dyn Fn() -> bool,
    timeout: Duration,
) -> Result<u16> {
    ensure!(keep_running(), "telemetry upload cancelled");
    // An unlinked private file avoids an uncancellable pipe write when the
    // child is waiting on DNS/TLS or does not consume its input.
    let mut input = tempfile::tempfile()?;
    input.write_all(body)?;
    input.rewind()?;
    ensure!(keep_running(), "telemetry upload cancelled");
    let mut child = UploadChild(
        command
            .stdin(Stdio::from(input))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let deadline = Instant::now() + timeout;
    let status = loop {
        ensure!(keep_running(), "telemetry upload cancelled");
        ensure!(Instant::now() < deadline, "telemetry upload timed out");
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut output = Vec::new();
    child
        .0
        .stdout
        .take()
        .context("upload result pipe missing")?
        .take(16)
        .read_to_end(&mut output)?;
    let http_status = std::str::from_utf8(&output)
        .ok()
        .and_then(|s| s.parse::<u16>().ok());
    // curl --fail exits 22 on an HTTP error but still writes the status.
    match http_status {
        Some(code) if status.success() || status.code() == Some(22) => Ok(code),
        _ => bail!("telemetry upload failed; retained for a later retry"),
    }
}

pub(crate) fn validate_endpoint(endpoint: &str) -> Result<()> {
    let Some(rest) = endpoint.strip_prefix("https://") else {
        bail!("telemetry endpoint must use HTTPS");
    };
    ensure!(
        !rest.is_empty()
            && rest.len() <= 512
            && !rest.contains(['@', '?', '#', '\\'])
            && !rest.chars().any(char::is_whitespace),
        "invalid telemetry endpoint"
    );
    let host = rest.split('/').next().unwrap_or_default();
    ensure!(
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)),
        "invalid telemetry host"
    );
    Ok(())
}

pub(crate) fn valid_id(id: &str) -> bool {
    (32..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(crate) use crate::private_storage::private_dir;
pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    atomic_json_with_durability(path, value, true)
}
fn atomic_json_with_durability(path: &Path, value: &impl Serialize, durable: bool) -> Result<()> {
    crate::storage_retention::real_path(path)?;
    let parent = path.parent().context("telemetry path has no parent")?;
    private_dir(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    // Active five-second checkpoints may lose their last update on power loss.
    // Avoid forcing filesystem synchronization during gameplay; explicit consent,
    // completed records and upload queue changes remain durable.
    if durable {
        file.as_file().sync_data()?;
    }
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    crate::storage_retention::real_path(path)?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_JSON,
        "invalid or oversized telemetry file"
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn json_files(root: &Path) -> Result<Vec<PathBuf>> {
    crate::storage_retention::real_path(root)?;
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry.path().extension().is_some_and(|v| v == "json")
            && entry
                .path()
                .file_stem()
                .and_then(|v| v.to_str())
                .is_some_and(|name| {
                    if root.file_name().is_some_and(|v| v == "CommunityPending") {
                        name.strip_prefix("rating-").is_some_and(valid_id)
                            || name
                                .strip_prefix("setup-")
                                .and_then(|v| v.split_once('-'))
                                .is_some_and(|(id, step)| {
                                    valid_id(id)
                                        && [
                                            "SetupStarted",
                                            "RuntimeDownloaded",
                                            "LinuxStarted",
                                            "SteamSignedIn",
                                            "FirstGameLaunched",
                                            "FirstFrameShown",
                                        ]
                                        .contains(&step)
                                })
                    } else {
                        valid_id(name)
                    }
                })
        {
            result.push(entry.path());
        }
    }
    result.sort();
    Ok(result)
}

/// Immutable exact JSON preview. The caller displays `contents()`, then saves or
/// sends these exact bytes only after a separate user action.
pub struct ReportPreview {
    json: String,
    id: String,
}
impl ReportPreview {
    /// Attach only a user-selected, metadata-free PNG produced by the native UI.
    /// The full JSON, including these exact bytes, is previewed before export.
    /// # Errors
    /// Rejects oversized/non-PNG attachments or serialization errors.
    pub fn with_screenshot(mut self, png: &[u8]) -> Result<Self> {
        use base64::Engine;
        ensure!(
            png.len() <= 4 * 1024 * 1024 && png.starts_with(b"\x89PNG\r\n\x1a\n"),
            "invalid report screenshot"
        );
        let mut value: serde_json::Value = serde_json::from_str(&self.json)?;
        value["screenshot"] = serde_json::json!({
            "format": "png", "base64": base64::engine::general_purpose::STANDARD.encode(png),
        });
        self.json = serde_json::to_string_pretty(&value)?;
        Ok(self)
    }
    /// # Errors
    ///
    /// Returns an error when there are too many log tails or the report cannot
    /// be serialized.
    pub fn create(
        record: &SessionRecord,
        log_tails: &[(String, String)],
        description: &str,
        personal_values: &[String],
    ) -> Result<Self> {
        ensure!(log_tails.len() <= 8, "too many report log tails");
        let logs = log_tails
            .iter()
            .enumerate()
            .map(|(index, (_, text))| {
                // File paths/names are deliberately not copied into the report.
                (
                    format!("log-{}", index + 1),
                    scrub_text(&tail(text, 64 * 1024), personal_values),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let summary = serde_json::to_value(record)?;
        let id = report_id()?;
        let mut value = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "report_id": id,
            "summary": summary,
            "description": scrub_text(&description.chars().take(8192).collect::<String>(), personal_values),
            "logs": logs,
        });
        scrub_json(&mut value, personal_values);
        let json = serde_json::to_string_pretty(&value)?;
        Ok(Self { json, id })
    }
    #[must_use]
    pub fn contents(&self) -> &str {
        &self.json
    }
    /// The ID a tester quotes, as `XXXXX-XXXXX`.
    #[must_use]
    pub fn display_id(&self) -> String {
        format!("{}-{}", &self.id[..5], &self.id[5..])
    }
    /// Sends exactly `contents()` to the report endpoint. Call off the main
    /// thread, only after the tester chose Send Report. A report the service
    /// already holds under this ID counts as sent, so retrying is safe.
    ///
    /// # Errors
    ///
    /// Returns an error when the endpoint is invalid, the upload is cancelled
    /// or times out, or the service refuses the report.
    pub fn send(&self, endpoint: &str, keep_running: &dyn Fn() -> bool) -> Result<()> {
        validate_endpoint(endpoint)?;
        ensure!(self.json.len() <= MAX_REPORT_BYTES, "report too large");
        let status = run_curl(
            limen_host_tools::env::command("/usr/bin/curl").args([
                "--disable",
                "--silent",
                "--show-error",
                "--fail",
                "--proto",
                "=https",
                "--connect-timeout",
                "10",
                "--max-time",
                "90",
                "--max-redirs",
                "0",
                "--request",
                "POST",
                "--header",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                endpoint,
            ]),
            self.json.as_bytes(),
            keep_running,
            Duration::from_secs(92),
        )?;
        ensure!(
            status == 201 || status == 409,
            "the report service answered {status}"
        );
        Ok(())
    }
    /// Writes the report beside `path` and renames it into place, so a file
    /// the player chose to replace is swapped whole and a symlink at `path` is
    /// replaced, never followed.
    ///
    /// # Errors
    ///
    /// Returns an error when an ancestor is a symlink, or the report cannot
    /// be written, synced or moved into place.
    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("report path has no parent")?;
        crate::storage_retention::real_path(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(self.json.as_bytes())?;
        file.as_file().sync_data()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

/// The service's limit (services/telemetry/src/reports.ts).
const MAX_REPORT_BYTES: usize = 8 * 1024 * 1024;

/// Ten characters from an alphabet without 0, O, 1 or I (about 50 bits).
fn report_id() -> Result<String> {
    const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let mut bytes = [0_u8; 10];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("could not read the system random source")?;
    Ok(bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(b % 32)]))
        .collect())
}

fn tail(text: &str, bytes: usize) -> String {
    let mut start = text.len().saturating_sub(bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}
fn scrub_json(value: &mut serde_json::Value, personal_values: &[String]) {
    match value {
        serde_json::Value::String(s) => *s = scrub_text(s, personal_values),
        serde_json::Value::Array(values) => {
            for value in values {
                scrub_json(value, personal_values);
            }
        }
        serde_json::Value::Object(values) => {
            for value in values.values_mut() {
                scrub_json(value, personal_values);
            }
        }
        _ => {}
    }
}
#[must_use]
pub fn scrub_text(text: &str, personal_values: &[String]) -> String {
    let mut output = String::new();
    let mut private_block = false;
    for line in text.lines() {
        if !output.is_empty() {
            output.push('\n');
        }
        let lower = line.to_ascii_lowercase();
        if lower.contains("-----begin ") && lower.contains("private key-----") {
            private_block = true;
        }
        let in_private_block = private_block;
        if lower.contains("-----end ") && lower.contains("private key-----") {
            private_block = false;
        }
        if in_private_block
            || [
                "password",
                "passwd",
                "token",
                "secret",
                "authorization",
                "cookie",
                "steamid",
                "steam_id",
                "accountname",
                "account_name",
                "serialnumber",
                "serial_number",
                "private key",
                "username",
                "user_name",
                "loginusers",
                "ipaddress",
                "ip_address",
            ]
            .iter()
            .any(|s| lower.contains(s))
        {
            output.push_str("[private diagnostic omitted]");
            continue;
        }
        let mut safe = line.to_owned();
        for value in personal_values.iter().filter(|v| !v.is_empty()) {
            let needle = value.to_ascii_lowercase();
            let mut position = 0;
            while let Some(found) = safe[position..].to_ascii_lowercase().find(&needle) {
                let start = position + found;
                safe.replace_range(start..start + value.len(), "[private]");
                position = start + "[private]".len();
            }
        }
        // Paths with spaces are redacted through end-of-line rather than
        // guessing where a user's home path stops.
        let folded = safe.to_ascii_lowercase();
        if let Some(at) = ["/users/", "/home/", "c:\\users\\", "z:\\home\\"]
            .iter()
            .filter_map(|needle| folded.find(needle))
            .min()
        {
            safe.truncate(at);
            safe.push_str("[home path omitted]");
        }
        let mut scrubbed = String::new();
        let mut candidate = String::new();
        let flush = |candidate: &mut String, output: &mut String| {
            let ip = candidate.parse::<std::net::IpAddr>().is_ok()
                || candidate.rsplit_once(':').is_some_and(|(host, port)| {
                    host.parse::<std::net::IpAddr>().is_ok() && port.parse::<u16>().is_ok()
                });
            let steam_id = candidate.len() == 17
                && candidate.starts_with("7656119")
                && candidate.bytes().all(|b| b.is_ascii_digit());
            output.push_str(if ip || steam_id {
                "[private]"
            } else {
                candidate
            });
            candidate.clear();
        };
        for ch in safe.chars() {
            if ch.is_ascii_hexdigit() || ch == '.' || ch == ':' {
                candidate.push(ch);
            } else {
                flush(&mut candidate, &mut scrubbed);
                scrubbed.push(ch);
            }
        }
        flush(&mut candidate, &mut scrubbed);
        output.push_str(&scrubbed);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::{Outcome, OutcomeEvent, Performance, RouteSummary, SessionIdentity};
    use std::cell::Cell;
    #[test]
    fn ratings_are_local_with_sharing_off_and_retry_as_separate_events_with_current_consent() {
        use crate::community_events::Rating;
        struct RatingOnly(Cell<usize>);
        impl SummaryTransport for RatingOnly {
            fn post(&self, endpoint: &str, body: &[u8]) -> Result<()> {
                assert_eq!(endpoint, "https://example.invalid/v1/ratings");
                let event: crate::community_events::RatingEvent = serde_json::from_slice(body)?;
                assert_eq!(event.rating, Rating::Playable);
                self.0.set(self.0.get() + 1);
                Ok(())
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(temp.path()).unwrap();
        let mut rec = record();
        rec.finalized = true;
        store.set_consent(ConsentChoice::Declined, 1).unwrap();
        store.rate_session(&rec, Rating::Perfect, 101).unwrap();
        assert_eq!(
            store.session_rating(&rec.session_id).unwrap(),
            Some(Rating::Perfect)
        );
        assert!(!store.has_pending().unwrap());
        store.set_consent(ConsentChoice::Granted, 1).unwrap();
        store.rate_session(&rec, Rating::Playable, 102).unwrap();
        let failing = Fake {
            calls: Cell::new(0),
            fail: true,
        };
        assert!(
            store
                .upload_pending("https://example.invalid/v1/events", &failing, 103)
                .is_err()
        );
        assert!(store.has_pending().unwrap());
        let transport = RatingOnly(Cell::new(0));
        assert_eq!(
            store
                .upload_pending("https://example.invalid/v1/events", &transport, 104)
                .unwrap(),
            1
        );
        assert!(!store.has_pending().unwrap());
        store.rate_session(&rec, Rating::Issues, 105).unwrap();
        store.set_consent(ConsentChoice::Declined, 106).unwrap();
        assert_eq!(
            store
                .upload_pending("bad endpoint", &transport, 107)
                .unwrap(),
            0
        );
        assert_eq!(transport.0.get(), 1);
        assert!(!store.has_pending().unwrap());
    }
    #[test]
    fn setup_progress_is_new_install_only_idempotent_coarse_and_rotates_monthly() {
        use crate::community_events::{CommunityEvent, SetupStep};
        let temp = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(temp.path()).unwrap();
        store.set_consent(ConsentChoice::Granted, 1).unwrap();
        store
            .setup_step(SetupStep::SetupStarted, None, None, 100)
            .unwrap();
        store
            .setup_step(SetupStep::SetupStarted, None, None, 101)
            .unwrap();
        assert_eq!(json_files(&store.community_queue_path()).unwrap().len(), 1);
        let initial: SetupIdentity = read_json(&temp.path().join("setup-progress.json")).unwrap();
        assert_eq!(initial.install_id.len(), 32);
        store
            .setup_step(SetupStep::SteamSignedIn, None, Some(false), 32 * 86400)
            .unwrap();
        let next: SetupIdentity = read_json(&temp.path().join("setup-progress.json")).unwrap();
        assert_ne!(initial.install_id, next.install_id);
        let events = json_files(&store.community_queue_path())
            .unwrap()
            .into_iter()
            .map(|p| read_json::<QueuedCommunityEvent>(&p).unwrap().event)
            .collect::<Vec<_>>();
        assert!(events.iter().any(|e|matches!(e,CommunityEvent::Setup(s) if s.step==SetupStep::SteamSignedIn && s.steam_signed_in==Some(false))));
        let upgraded = tempfile::tempdir().unwrap();
        fs::create_dir_all(upgraded.path().join("machines/default")).unwrap();
        fs::write(upgraded.path().join("machines/default/runtime.ext4"), []).unwrap();
        let existing = TelemetryStore::open(upgraded.path()).unwrap();
        existing.set_consent(ConsentChoice::Granted, 1).unwrap();
        existing
            .setup_step(SetupStep::SetupStarted, None, None, 100)
            .unwrap();
        assert!(!existing.has_pending().unwrap());
    }
    fn record() -> SessionRecord {
        SessionRecord {
            schema_version: 1,
            finalized: false,
            session_id: "0123456789abcdef0123456789abcdef".into(),
            started_unix_seconds: 100,
            duration_ms: 9000,
            identity: SessionIdentity {
                steam_app_id: Some(230_410),
                executable_name: Some(concat!("/", "home/alice/Warframe.exe").into()),
                executable_sha256: None,
                process_role: "game".into(),
            },
            route: RouteSummary::default(),
            versions: BTreeMap::default(),
            outcomes: vec![OutcomeEvent {
                class: Outcome::CleanExit,
                elapsed_ms: 9000,
                evidence: "exit=0".into(),
            }],
            windows_exception: None,
            performance: Performance::default(),
            wsi: None,
            unavailable: vec!["frame timestamps".into()],
        }
    }
    struct Fake {
        calls: Cell<usize>,
        fail: bool,
    }
    impl SummaryTransport for Fake {
        fn post(&self, _endpoint: &str, body: &[u8]) -> Result<()> {
            self.calls.set(self.calls.get() + 1);
            let text = String::from_utf8_lossy(body);
            assert!(
                !text.contains("alice")
                    && !text.contains("Warframe.exe")
                    && !text.contains("started_unix")
            );
            if self.fail {
                bail!("offline");
            }
            Ok(())
        }
    }
    #[test]
    fn history_skips_unreadable_session_files() {
        let directory = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(directory.path()).unwrap();
        store.save_session(&record(), true, 101).unwrap();
        let sessions = store.sessions_path();
        fs::write(
            sessions.join("fedcba9876543210fedcba9876543210.json"),
            "{ not json",
        )
        .unwrap();
        let mut future = serde_json::to_value(record()).unwrap();
        future["schema_version"] = 99.into();
        future["session_id"] = "11111111111111111111111111111111".into();
        fs::write(
            sessions.join("11111111111111111111111111111111.json"),
            serde_json::to_vec(&future).unwrap(),
        )
        .unwrap();
        let readable = store.sessions().unwrap();
        assert_eq!(readable.len(), 1);
        assert_eq!(readable[0].session_id, record().session_id);
    }
    #[test]
    fn undecided_and_declined_never_invoke_transport_or_retroactively_upload() {
        let directory = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(directory.path()).unwrap();
        assert!(
            store
                .require_decision()
                .unwrap_err()
                .is::<ConsentRequired>()
        );
        let transport = Fake {
            calls: Cell::new(0),
            fail: false,
        };
        assert_eq!(store.upload_pending("invalid", &transport, 100).unwrap(), 0);
        store.save_session(&record(), true, 101).unwrap();
        store.set_consent(ConsentChoice::Declined, 102).unwrap();
        assert_eq!(
            store
                .upload_pending("https://example.invalid/events", &transport, 102)
                .unwrap(),
            0
        );
        store.set_consent(ConsentChoice::Granted, 103).unwrap();
        store.save_session(&record(), true, 104).unwrap();
        assert_eq!(
            store
                .upload_pending("https://example.invalid/events", &transport, 104)
                .unwrap(),
            0
        );
        assert_eq!(transport.calls.get(), 0);
    }
    #[test]
    fn retry_expiry_revocation_and_anonymous_allowlist() {
        let directory = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(directory.path()).unwrap();
        store.set_consent(ConsentChoice::Granted, 99).unwrap();
        store.save_session(&record(), true, 101).unwrap();
        let failing = Fake {
            calls: Cell::new(0),
            fail: true,
        };
        assert!(
            store
                .upload_pending("https://example.invalid/events", &failing, 102)
                .is_err()
        );
        let success = Fake {
            calls: Cell::new(0),
            fail: false,
        };
        assert_eq!(
            store
                .upload_pending("https://example.invalid/events", &success, 103)
                .unwrap(),
            1
        );
        store.save_session(&record(), true, 104).unwrap();
        assert_eq!(
            store
                .upload_pending(
                    "https://example.invalid/events",
                    &success,
                    105 + QUEUE_AGE_SECONDS
                )
                .unwrap(),
            0
        );
        store.save_session(&record(), true, 106).unwrap();
        store.set_consent(ConsentChoice::Declined, 107).unwrap();
        assert!(json_files(&store.queue_path()).unwrap().is_empty());
        assert_eq!(store.sessions().unwrap().len(), 1);
    }
    #[test]
    fn in_flight_ack_preserves_a_newer_event_from_another_store() {
        struct Replace<'a> {
            other: &'a TelemetryStore,
            regrant: bool,
        }
        impl SummaryTransport for Replace<'_> {
            fn post(&self, _endpoint: &str, _body: &[u8]) -> Result<()> {
                if self.regrant {
                    self.other.set_consent(ConsentChoice::Declined, 99)?;
                    self.other.set_consent(ConsentChoice::Granted, 99)?;
                }
                let mut newer = record();
                newer.duration_ms = 99_000;
                self.other.save_session(&newer, true, 102)
            }
        }
        for regrant in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let first = TelemetryStore::open(directory.path()).unwrap();
            let other = TelemetryStore::open(directory.path()).unwrap();
            first.set_consent(ConsentChoice::Granted, 99).unwrap();
            first.save_session(&record(), true, 101).unwrap();
            assert_eq!(
                first
                    .upload_pending(
                        "https://example.invalid/events",
                        &Replace {
                            other: &other,
                            regrant
                        },
                        102,
                    )
                    .unwrap(),
                0
            );
            let queued: QueuedEvent =
                read_json(&json_files(&first.queue_path()).unwrap()[0]).unwrap();
            assert_eq!(queued.event.duration_seconds, 99);
            let success = Fake {
                calls: Cell::new(0),
                fail: false,
            };
            assert_eq!(
                other
                    .upload_pending("https://example.invalid/events", &success, 103)
                    .unwrap(),
                1
            );
            assert!(!first.has_pending().unwrap());
        }
    }

    #[test]
    fn same_second_revoke_regrant_invalidates_the_inflight_permission() {
        struct Regrant<'a>(&'a TelemetryStore);
        impl SummaryTransport for Regrant<'_> {
            fn post(&self, _endpoint: &str, _body: &[u8]) -> Result<()> {
                unreachable!()
            }
            fn post_controlled(
                &self,
                _endpoint: &str,
                _body: &[u8],
                allowed: &dyn Fn() -> bool,
            ) -> Result<()> {
                assert!(allowed());
                self.0.set_consent(ConsentChoice::Declined, 99)?;
                self.0.set_consent(ConsentChoice::Granted, 99)?;
                assert!(!allowed());
                bail!("cancelled");
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let first = TelemetryStore::open(directory.path()).unwrap();
        let other = TelemetryStore::open(directory.path()).unwrap();
        first.set_consent(ConsentChoice::Granted, 99).unwrap();
        first.save_session(&record(), true, 101).unwrap();
        assert!(
            first
                .upload_pending("https://example.invalid/events", &Regrant(&other), 102)
                .is_err()
        );
        other.set_consent(ConsentChoice::Declined, 102).unwrap();
        first.save_session(&record(), true, 103).unwrap();
        assert!(!first.has_pending().unwrap());
    }

    #[test]
    fn transport_cancels_and_reaps_a_local_nonreading_child() {
        let started = Instant::now();
        let result = run_upload_command(
            Command::new("/bin/sleep").arg("30"),
            &vec![b'x'; 1024 * 1024],
            &|| started.elapsed() < Duration::from_millis(150),
        );
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        run_upload_command(Command::new("/usr/bin/printf").arg("204"), b"{}", &|| true).unwrap();
    }

    #[test]
    fn native_termination_gate_waits_for_worker_cleanup_without_blocking() {
        use crate::{telemetry_upload::UploadWorker, vm_controller::VmController};
        use std::{
            sync::mpsc,
            thread,
            time::{SystemTime, UNIX_EPOCH},
        };
        struct LocalChild {
            pid_path: PathBuf,
            cleanup_started: mpsc::Sender<()>,
            cleanup_release: mpsc::Receiver<()>,
        }
        impl SummaryTransport for LocalChild {
            fn post(&self, _endpoint: &str, _body: &[u8]) -> Result<()> {
                unreachable!()
            }
            fn post_controlled(
                &self,
                _endpoint: &str,
                body: &[u8],
                allowed: &dyn Fn() -> bool,
            ) -> Result<()> {
                let result = run_upload_command(
                    Command::new("/bin/sh")
                        .args([
                            "-c",
                            "printf '%s' \"$$\" > \"$1\"; exec /bin/sleep 30",
                            "limen-test",
                        ])
                        .arg(&self.pid_path),
                    body,
                    allowed,
                );
                // Hold the worker after actual child reaping to prove that the
                // native gate waits for completion, not just a stop request.
                self.cleanup_started.send(())?;
                self.cleanup_release.recv_timeout(Duration::from_secs(3))?;
                result
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(directory.path()).unwrap();
        store.set_consent(ConsentChoice::Granted, 99).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        store.save_session(&record(), true, now).unwrap();
        let pid_path = directory.path().join("local-child.pid");
        let (cleanup_started, cleanup_rx) = mpsc::channel();
        let (release, cleanup_release) = mpsc::channel();
        let worker = UploadWorker::with_transport(
            store.clone(),
            Some("https://example.invalid/events"),
            LocalChild {
                pid_path: pid_path.clone(),
                cleanup_started,
                cleanup_release,
            },
            Duration::from_secs(60),
        )
        .unwrap()
        .unwrap();
        let mut controller = VmController::new();
        controller.set_telemetry_upload_for_test(worker);
        let deadline = Instant::now() + Duration::from_secs(3);
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&pid_path)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "local child did not start");
            thread::sleep(Duration::from_millis(1));
        };
        let started = Instant::now();
        assert!(!controller.poll_telemetry_shutdown());
        assert!(started.elapsed() < Duration::from_millis(100));
        cleanup_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!controller.poll_telemetry_shutdown());
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !controller.poll_telemetry_shutdown() {
            assert!(Instant::now() < deadline, "worker did not finish cleanup");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(controller.poll_telemetry_shutdown());
        let status = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "pid="])
            .output()
            .unwrap();
        assert!(
            status.stdout.is_empty(),
            "local child still alive or unreaped"
        );
        assert!(store.has_pending().unwrap());
    }

    #[test]
    fn report_preview_scrubs_paths_names_accounts_addresses_and_credentials() {
        let preview = ReportPreview::create(&record(), &[("secret/path.log".into(),
            concat!("name ALICE\nSteamID=76561198012345678\nremote=192.168.1.4:80\nremote=[::1]\nserial_number=xyz\npassword=hunter2\nfile /", "Users/Alice/My Games/test\n-----BEGIN ", "RSA PRIVATE KEY-----\nabcSECRETxyz\n-----END RSA PRIVATE KEY-----\n").into())],
            "My account Alice", &["Alice".into(), "alice".into()]).unwrap();
        for secret in [
            "Alice",
            "alice",
            "ALICE",
            "76561198012345678",
            "192.168.1.4",
            "::1",
            "xyz",
            "hunter2",
            concat!("/", "Users/"),
            "/home/",
            "secret/path",
            "abcSECRET",
        ] {
            assert!(!preview.contents().contains(secret), "{secret}");
        }
    }
    #[test]
    fn a_report_carries_the_shape_and_id_the_report_service_accepts() {
        let preview = ReportPreview::create(&record(), &[(String::new(), "log".into())], "", &[])
            .unwrap()
            .with_screenshot(b"\x89PNG\r\n\x1a\nrest")
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(preview.contents()).unwrap();
        // services/telemetry/src/reports.ts rejects any other top-level key.
        let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "description",
                "logs",
                "report_id",
                "schema_version",
                "screenshot",
                "summary"
            ]
        );
        let id = value["report_id"].as_str().unwrap();
        assert!(
            id.len() == 10
                && id
                    .bytes()
                    .all(|b| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(&b))
        );
        assert_eq!(preview.display_id(), format!("{}-{}", &id[..5], &id[5..]));
        assert_eq!(
            value["logs"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["log-1"]
        );
        let other = ReportPreview::create(&record(), &[], "", &[]).unwrap();
        assert_ne!(other.display_id(), preview.display_id());
    }
    #[test]
    fn curl_reports_the_http_status_of_a_refused_request() {
        let status = |code: &str, exit: &str| {
            run_curl(
                Command::new("/bin/sh").args(["-c", &format!("printf {code}; exit {exit}")]),
                b"{}",
                &|| true,
                Duration::from_secs(5),
            )
        };
        assert_eq!(status("201", "0").unwrap(), 201);
        assert_eq!(status("409", "22").unwrap(), 409);
        assert!(status("000", "7").is_err());
        assert_eq!(
            crate::telemetry::report_endpoint().is_some(),
            crate::telemetry::uploads_built_in()
        );
    }
    #[test]
    fn endpoint_and_symlink_refusals_are_non_destructive() {
        for bad in [
            "http://host/",
            "https://user@host/",
            "https://host/?token=x",
            "https://host/\n",
        ] {
            assert!(validate_endpoint(bad).is_err());
        }
        let directory = tempfile::tempdir().unwrap();
        let link = directory.path().join("alias");
        std::os::unix::fs::symlink(directory.path(), &link).unwrap();
        assert!(TelemetryStore::open(&link).is_err());
    }
}
