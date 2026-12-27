//! Bootstrap-owned non-blocking adapter from the tracing bridge to SQLite.

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use atm_core::observability_counters::{DiagnosticCounters, DiagnosticCountersSource};
use atm_observability::{
    DiagnosticSink, DropReason, RETAINED_FIELD_ALLOWLIST, RETAINED_INFO_TARGETS, RetainedEvent,
    SinkOffer, TracingBridgeStats,
};
use atm_storage::{DiagnosticEvent, DiagnosticRecordError, DiagnosticTimelineStore};
use atm_storage_rusqlite::DiagnosticTimelinePersistenceStats;
use serde_json::{Map, Value};

pub const DIAGNOSTIC_BATCH_MAX: usize = 128;
pub const DIAGNOSTIC_FLUSH_INTERVAL_MS: u64 = 250;
pub const DEGRADATION_RECOVERY_WINDOW_SECS: u64 = 60;
pub const DEGRADATION_RATE_LIMIT_SECS: u64 = 60;

static INSTALLED_BRIDGE: OnceLock<Arc<atm_observability::TracingBridgeLayer>> = OnceLock::new();
static ACTIVE_TIMELINE: OnceLock<Arc<DiagnosticTimelineWriter>> = OnceLock::new();
static ACTIVE_COUNTERS: OnceLock<Arc<CombinedDiagnosticCounters>> = OnceLock::new();
static DEGRADATION_MONITOR: OnceLock<DegradationMonitor> = OnceLock::new();
static FLUSH_WORKER: Mutex<Option<FlushWorker>> = Mutex::new(None);

struct FlushWorker {
    stop_tx: Sender<()>,
    join: JoinHandle<()>,
}

pub(crate) fn register_bridge(bridge: Arc<atm_observability::TracingBridgeLayer>) {
    let _ = INSTALLED_BRIDGE.set(bridge);
}

/// Returns the process-owned retained-diagnostic counter projection after the
/// SQLite timeline has been attached at bootstrap.
pub(crate) fn active_counters() -> Option<Arc<dyn DiagnosticCountersSource>> {
    ACTIVE_COUNTERS
        .get()
        .map(|counters| Arc::clone(counters) as Arc<dyn DiagnosticCountersSource>)
}

/// Attaches the SQLite-backed timeline to the process-global tracing bridge.
///
/// Idempotent: a second call (whether a genuine re-attach attempt or a race
/// between concurrent bootstrap paths) is a no-op. Only the first caller to
/// win [`ACTIVE_TIMELINE`] swaps the bridge's diagnostic sink and starts the
/// flush worker; every later call returns immediately so the original writer
/// keeps draining on its cadence instead of being silently orphaned.
pub(crate) fn attach_timeline(store: Arc<atm_storage_rusqlite::SqliteDiagnosticTimeline>) {
    let _ = try_attach_timeline(store);
}

/// Attaches the timeline and reports whether this caller won the process-wide
/// writer claim. The boolean is kept internal so bootstrap continues to expose
/// an idempotent observer callback while concurrent-call tests can prove the
/// real claim path rather than a stand-alone `OnceLock` helper.
fn try_attach_timeline(store: Arc<atm_storage_rusqlite::SqliteDiagnosticTimeline>) -> bool {
    if ACTIVE_TIMELINE.get().is_some() {
        return false;
    }
    let Some(bridge) = INSTALLED_BRIDGE.get() else {
        return false;
    };
    let persistence_stats = store.persistence_stats();
    let store: Arc<dyn DiagnosticTimelineStore> = store;
    let stats = Arc::new(DiagnosticTimelineStats::default());
    let writer = Arc::new(DiagnosticTimelineWriter::new_with_persistence(
        store,
        DiagnosticPolicy::default(),
        stats,
        persistence_stats,
    ));
    writer.flush_due();
    let counters = Arc::new(CombinedDiagnosticCounters::new(
        bridge.stats(),
        writer.stats(),
    ));
    let monitor = DEGRADATION_MONITOR.get_or_init(DegradationMonitor::default);
    monitor.observe(
        "timeline",
        counters.snapshot().timeline_dropped_queue_full_total,
    );
    monitor.observe("jsonl", counters.snapshot().jsonl_dropped_queue_full_total);
    if !claim_once(&ACTIVE_TIMELINE, Arc::clone(&writer)) {
        // Lost a race with a concurrent attach call; the winner already owns
        // the bridge sink and flush worker, so leave both untouched.
        return false;
    }
    let _ = ACTIVE_COUNTERS.set(counters);
    bridge.set_diagnostic_sink(writer);
    start_flush_worker();
    true
}

fn start_flush_worker() {
    let Ok(mut worker_slot) = FLUSH_WORKER.lock() else {
        return;
    };
    if worker_slot.is_some() {
        return;
    }
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let Ok(join) = std::thread::Builder::new()
        .name("atm-diagnostic-timeline-flush".to_owned())
        .spawn(move || run_flush_worker(stop_rx))
    else {
        return;
    };
    *worker_slot = Some(FlushWorker { stop_tx, join });
}

/// Stops the bootstrap-owned flush worker during daemon shutdown and waits
/// for it until `deadline`. The worker receives an explicit signal instead of
/// relying on process exit.
pub(crate) async fn stop_flush_worker(deadline: tokio::time::Instant) {
    let Some(worker) = FLUSH_WORKER
        .lock()
        .ok()
        .and_then(|mut worker_slot| worker_slot.take())
    else {
        return;
    };
    stop_worker(worker, deadline).await;
}

/// Signals `worker` to stop and joins it on the blocking pool, bounded by
/// `deadline`. The worker may be inside a SQLite write, so a timeout abandons
/// the wait, not the thread: it exits on the signal once that write ends.
async fn stop_worker(worker: FlushWorker, deadline: tokio::time::Instant) {
    let _ = worker.stop_tx.send(());
    let join = tokio::task::spawn_blocking(move || worker.join.join());
    drop(tokio::time::timeout_at(deadline, join).await);
}

fn run_flush_worker(stop_rx: Receiver<()>) {
    loop {
        match stop_rx.recv_timeout(Duration::from_millis(DIAGNOSTIC_FLUSH_INTERVAL_MS)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let Some(writer) = ACTIVE_TIMELINE.get() else {
            return;
        };
        writer.flush_due();
        writer.prune_for_maintenance(chrono::Utc::now().timestamp_millis());
        if let Some(counters) = ACTIVE_COUNTERS.get()
            && let Some(monitor) = DEGRADATION_MONITOR.get()
        {
            monitor.observe(
                "timeline",
                counters.snapshot().timeline_dropped_queue_full_total,
            );
            monitor.observe("jsonl", counters.snapshot().jsonl_dropped_queue_full_total);
        }
    }
}

fn claim_once<T>(slot: &OnceLock<T>, value: T) -> bool {
    slot.set(value).is_ok()
}

/// Explicit selection policy for retained INFO diagnostics. WARN and ERROR
/// are always eligible because the bridge only offers retained events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticPolicy {
    info_targets: BTreeSet<String>,
}

impl Default for DiagnosticPolicy {
    fn default() -> Self {
        Self {
            info_targets: RETAINED_INFO_TARGETS
                .iter()
                .map(|target| (*target).to_owned())
                .collect(),
        }
    }
}

impl DiagnosticPolicy {
    pub fn permits(&self, event: &RetainedEvent<'_>) -> bool {
        !event.level.is_info() || self.info_targets.contains(event.component)
    }
}

/// Shared, non-blocking counters for the best-effort timeline path.
#[derive(Debug, Default)]
pub struct DiagnosticTimelineStats {
    pub timeline_written_total: AtomicU64,
    pub timeline_dropped_queue_full_total: AtomicU64,
    pub timeline_dropped_persist_error_total: AtomicU64,
    /// Last persistence-side `persist_error_total` observed by
    /// [`DiagnosticTimelineWriter::refresh_persisted_stats`], used to fold the
    /// writer worker's own persistence failures into
    /// `timeline_dropped_persist_error_total` as a delta instead of an
    /// overwrite, so bootstrap-side drops (`WriterClosed`/`InvalidBatch`) are
    /// never discarded.
    writer_persist_error_baseline: AtomicU64,
}

/// AW.3 consumes a single snapshot source without importing either concrete
/// logging implementation.
#[derive(Debug)]
pub struct CombinedDiagnosticCounters {
    bridge: Arc<TracingBridgeStats>,
    timeline: Arc<DiagnosticTimelineStats>,
}

impl CombinedDiagnosticCounters {
    pub fn new(bridge: Arc<TracingBridgeStats>, timeline: Arc<DiagnosticTimelineStats>) -> Self {
        Self { bridge, timeline }
    }
}

impl DiagnosticCountersSource for CombinedDiagnosticCounters {
    fn snapshot(&self) -> DiagnosticCounters {
        let mut counters = self.bridge.snapshot();
        counters.timeline_written_total =
            self.timeline.timeline_written_total.load(Ordering::Relaxed);
        counters.timeline_dropped_queue_full_total = self
            .timeline
            .timeline_dropped_queue_full_total
            .load(Ordering::Relaxed);
        counters.timeline_dropped_persist_error_total = self
            .timeline
            .timeline_dropped_persist_error_total
            .load(Ordering::Relaxed);
        counters
    }
}

#[derive(Debug)]
struct BufferedEvents {
    events: Vec<DiagnosticEvent>,
    last_flush: Instant,
}

/// One bounded upstream batch. `offer` only takes a try-lock and delegates to
/// the store's lower-priority `try_send` lane, so observability cannot delay a
/// request path.
pub struct DiagnosticTimelineWriter {
    store: Arc<dyn DiagnosticTimelineStore>,
    policy: DiagnosticPolicy,
    stats: Arc<DiagnosticTimelineStats>,
    persistence_stats: Option<Arc<DiagnosticTimelinePersistenceStats>>,
    buffered: Mutex<BufferedEvents>,
}

impl std::fmt::Debug for DiagnosticTimelineWriter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DiagnosticTimelineWriter")
            .finish_non_exhaustive()
    }
}

impl DiagnosticTimelineWriter {
    pub fn new_with_persistence(
        store: Arc<dyn DiagnosticTimelineStore>,
        policy: DiagnosticPolicy,
        stats: Arc<DiagnosticTimelineStats>,
        persistence_stats: Arc<DiagnosticTimelinePersistenceStats>,
    ) -> Self {
        Self {
            store,
            policy,
            stats,
            persistence_stats: Some(persistence_stats),
            buffered: Mutex::new(BufferedEvents {
                events: Vec::with_capacity(DIAGNOSTIC_BATCH_MAX),
                last_flush: Instant::now(),
            }),
        }
    }

    pub fn stats(&self) -> Arc<DiagnosticTimelineStats> {
        Arc::clone(&self.stats)
    }

    /// Drives the fixed flush cadence from bootstrap's owned maintenance tick.
    /// It is separately callable in tests and never waits for SQLite.
    pub fn flush_due(&self) {
        let Ok(mut buffered) = self.buffered.try_lock() else {
            return;
        };
        if !buffered.events.is_empty()
            && buffered.last_flush.elapsed() >= Duration::from_millis(DIAGNOSTIC_FLUSH_INTERVAL_MS)
        {
            self.flush_locked(&mut buffered);
        }
        self.refresh_persisted_stats();
    }

    /// Runs one lower-priority retention pass from bootstrap's maintenance
    /// cadence.  This is intentionally independent of incoming diagnostic
    /// volume so a quiet daemon still removes expired rows.
    pub fn prune_for_maintenance(&self, now_unix_ms: i64) {
        if let Err(error) = self.store.prune(now_unix_ms) {
            self.stats
                .timeline_dropped_persist_error_total
                .fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                origin = "timeline",
                code = "ATM_DIAGNOSTIC_PRUNE_FAILED",
                error = %error,
                "diagnostic timeline retention pass failed"
            );
        }
        self.refresh_persisted_stats();
    }

    fn flush_locked(&self, buffered: &mut BufferedEvents) -> SinkOffer {
        let events = std::mem::take(&mut buffered.events);
        buffered.last_flush = Instant::now();
        let count = events.len() as u64;
        match self.store.record_batch(&events) {
            Ok(()) => SinkOffer::Accepted,
            Err(DiagnosticRecordError::QueueFull) => {
                self.stats
                    .timeline_dropped_queue_full_total
                    .fetch_add(count, Ordering::Relaxed);
                SinkOffer::Dropped(DropReason::QueueFull)
            }
            Err(
                DiagnosticRecordError::WriterClosed
                | DiagnosticRecordError::InvalidBatch
                | DiagnosticRecordError::PersistFailed(_),
            ) => {
                self.stats
                    .timeline_dropped_persist_error_total
                    .fetch_add(count, Ordering::Relaxed);
                SinkOffer::Dropped(DropReason::PersistFailed)
            }
        }
    }

    /// Folds the persistence-layer's own counters into the shared stats.
    ///
    /// `written_total` is solely owned by the writer worker so it is safe to
    /// mirror directly. `persist_error_total`, however, counts a disjoint
    /// population from `timeline_dropped_persist_error_total`: the writer
    /// worker only increments it for failures discovered *after* a batch was
    /// already accepted onto the queue, whereas `flush_locked` above
    /// increments `timeline_dropped_persist_error_total` for batches that
    /// never reached the writer at all (`WriterClosed`/`InvalidBatch`).
    /// Overwriting one with the other would silently discard whichever
    /// source was not the most recent poll, so the writer's contribution is
    /// folded in as a monotonic delta instead.
    fn refresh_persisted_stats(&self) {
        let Some(persistence) = &self.persistence_stats else {
            return;
        };
        self.stats
            .timeline_written_total
            .store(persistence.written_total(), Ordering::Relaxed);
        let observed = persistence.persist_error_total();
        let previous = self
            .stats
            .writer_persist_error_baseline
            .swap(observed, Ordering::Relaxed);
        if let Some(delta) = observed.checked_sub(previous)
            && delta > 0
        {
            self.stats
                .timeline_dropped_persist_error_total
                .fetch_add(delta, Ordering::Relaxed);
        }
    }
}

impl DiagnosticSink for DiagnosticTimelineWriter {
    fn offer(&self, event: &RetainedEvent<'_>) -> SinkOffer {
        if !self.policy.permits(event) {
            return SinkOffer::Dropped(DropReason::Disabled);
        }
        let Ok(mut buffered) = self.buffered.try_lock() else {
            self.stats
                .timeline_dropped_queue_full_total
                .fetch_add(1, Ordering::Relaxed);
            return SinkOffer::Dropped(DropReason::QueueFull);
        };
        if buffered.events.len() == DIAGNOSTIC_BATCH_MAX {
            let offer = self.flush_locked(&mut buffered);
            if matches!(offer, SinkOffer::Dropped(_)) {
                return offer;
            }
        }
        buffered.events.push(diagnostic_event(event));
        if buffered.events.len() == DIAGNOSTIC_BATCH_MAX {
            let offer = self.flush_locked(&mut buffered);
            self.refresh_persisted_stats();
            offer
        } else {
            SinkOffer::Accepted
        }
    }
}

fn diagnostic_event(event: &RetainedEvent<'_>) -> DiagnosticEvent {
    let detail = retained_detail(event.fields);
    DiagnosticEvent {
        ts_unix_ms: event.ts_unix_ms,
        level: event.level.as_str().to_owned(),
        component: event.component.to_owned(),
        code: event.code.map(str::to_owned),
        correlation_id: event.correlation_id.map(str::to_owned),
        origin: event.origin.to_owned(),
        message: event.message.to_owned(),
        detail,
        // Assigned only by the storage query path once persisted; see
        // `DiagnosticEvent::id` for why the pre-insert value is always 0.
        id: 0,
    }
}

fn retained_detail(fields: &[(&'static str, Value)]) -> Option<String> {
    let allowlist = RETAINED_FIELD_ALLOWLIST;
    let mut detail = Map::new();
    for (key, value) in fields {
        if allowlist.contains(key)
            && !matches!(
                *key,
                "ts" | "level" | "component" | "code" | "correlation_id" | "origin" | "message"
            )
        {
            detail.insert((*key).to_owned(), value.clone());
        }
    }
    if detail.is_empty() {
        return None;
    }
    let encoded = Value::Object(detail).to_string();
    // The storage adapter is the sole owner of UTF-8-safe detail truncation.
    Some(encoded)
}

/// Rate-limited saturation state machine. The emitted timeline-origin events
/// are retained JSONL records but the bridge's recursion rule excludes them
/// from the timeline.
#[derive(Debug, Default)]
pub struct DegradationMonitor {
    sinks: Mutex<HashMap<&'static str, SinkState>>,
}

#[derive(Debug, Default)]
struct SinkState {
    last_dropped: u64,
    degraded_since: Option<Instant>,
    last_transition: Option<Instant>,
}

impl DegradationMonitor {
    pub fn observe(&self, sink: &'static str, dropped_total: u64) {
        let Ok(mut sinks) = self.sinks.try_lock() else {
            return;
        };
        let state = sinks.entry(sink).or_default();
        let now = Instant::now();
        let rate_limited = state.last_transition.is_some_and(|last| {
            now.duration_since(last) < Duration::from_secs(DEGRADATION_RATE_LIMIT_SECS)
        });
        if dropped_total > state.last_dropped && state.degraded_since.is_none() && !rate_limited {
            state.degraded_since = Some(now);
            state.last_transition = Some(now);
            tracing::warn!(
                origin = "timeline",
                code = "ATM_LOG_SINK_DEGRADED",
                sink,
                dropped = dropped_total,
                "diagnostic sink is degraded"
            );
        } else if state.degraded_since.is_some_and(|since| {
            now.duration_since(since) >= Duration::from_secs(DEGRADATION_RECOVERY_WINDOW_SECS)
        }) && dropped_total == state.last_dropped
            && !rate_limited
        {
            state.degraded_since = None;
            state.last_transition = Some(now);
            tracing::warn!(
                origin = "timeline",
                code = "ATM_LOG_SINK_RECOVERED",
                sink,
                dropped = dropped_total,
                "diagnostic sink recovered"
            );
        }
        state.last_dropped = dropped_total;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        BufferedEvents, DEGRADATION_RECOVERY_WINDOW_SECS, DegradationMonitor, DiagnosticPolicy,
        DiagnosticTimelineStats, DiagnosticTimelineWriter,
    };
    use atm_observability::{DiagnosticSink, DropReason, RetainedEvent, RetainedLevel, SinkOffer};
    use atm_storage::{
        AtmError, DiagnosticEvent, DiagnosticQuery, DiagnosticRecordError, DiagnosticTimelineStore,
    };

    #[derive(Default)]
    struct FixtureTimeline {
        batches: std::sync::Mutex<Vec<Vec<DiagnosticEvent>>>,
        prunes: std::sync::Mutex<Vec<i64>>,
        fail: AtomicBool,
        fail_queue_full: AtomicBool,
    }

    impl DiagnosticTimelineStore for FixtureTimeline {
        fn record_batch(&self, events: &[DiagnosticEvent]) -> Result<(), DiagnosticRecordError> {
            if self.fail_queue_full.load(Ordering::Relaxed) {
                return Err(DiagnosticRecordError::QueueFull);
            }
            if self.fail.load(Ordering::Relaxed) {
                return Err(DiagnosticRecordError::PersistFailed(
                    AtmError::daemon_unavailable("fixture persistence failure"),
                ));
            }
            self.batches
                .lock()
                .expect("fixture batches")
                .push(events.to_vec());
            Ok(())
        }

        fn query(&self, _query: &DiagnosticQuery) -> Result<Vec<DiagnosticEvent>, AtmError> {
            Ok(Vec::new())
        }

        fn prune(&self, now_unix_ms: i64) -> Result<u64, AtmError> {
            self.prunes
                .lock()
                .expect("fixture prunes")
                .push(now_unix_ms);
            Ok(0)
        }
    }

    fn fixture_writer(store: std::sync::Arc<FixtureTimeline>) -> DiagnosticTimelineWriter {
        DiagnosticTimelineWriter {
            store,
            policy: DiagnosticPolicy::default(),
            stats: std::sync::Arc::new(DiagnosticTimelineStats::default()),
            persistence_stats: None,
            buffered: std::sync::Mutex::new(BufferedEvents {
                events: Vec::new(),
                last_flush: std::time::Instant::now(),
            }),
        }
    }

    fn info_event(component: &'static str) -> RetainedEvent<'static> {
        RetainedEvent {
            ts_unix_ms: 42,
            level: RetainedLevel::Info,
            component,
            code: Some("ATM_FIXTURE"),
            correlation_id: None,
            origin: "tracing",
            message: "fixture diagnostic",
            fields: &[],
        }
    }

    fn seed_roster_sql(path: &std::path::Path, sql: &str) {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let mut child = std::process::Command::new(python)
            .arg("-c")
            .arg("import sqlite3,sys; db=sqlite3.connect(sys.argv[1]); db.executescript(sys.argv[2]); db.commit()")
            .arg(path).arg(sql).spawn().expect("run Python SQLite fixture");
        let guard = std::time::Instant::now() + atm_storage::testing::HANG_GUARD;
        let status = loop {
            if let Some(status) = child.try_wait().expect("check SQLite fixture") {
                break status;
            }
            if std::time::Instant::now() >= guard {
                child.kill().expect("kill stuck SQLite fixture");
                let reap_guard = std::time::Instant::now() + atm_storage::testing::HANG_GUARD;
                while child.try_wait().expect("reap SQLite fixture").is_none() {
                    assert!(
                        std::time::Instant::now() < reap_guard,
                        "SQLite fixture did not reap"
                    );
                    std::thread::yield_now();
                }
                panic!("SQLite fixture exceeded failure guard");
            }
            std::thread::yield_now();
        };
        assert!(status.success());
    }

    #[test]
    fn bootstrap_hydrates_other_teams_and_retains_each_invalid_row_warning() {
        use atm_observability::{RetainedLogPolicy, TracingBridgeLayer, build_retained_logger};
        use std::{sync::Arc, time::Duration};
        use tracing_subscriber::prelude::*;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("roster.sqlite");
        drop(atm_storage_rusqlite::SqliteStorageBackend::new(&path).unwrap());
        seed_roster_sql(
            &path,
            r#"
            PRAGMA ignore_check_constraints = ON;
            INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES
            ('alpha', 'valid-a', 'permanent', 'codex-cli', 'worker', '', '{}', 'now'),
            ('alpha', 'invalid-a', 'permanent', 'invalid-harness', 'worker', '', '{}', 'now'),
            ('beta', 'valid-b', 'permanent', 'codex-cli', 'worker', '', '{}', 'now'),
            ('bad/team', 'bad-one', 'permanent', 'codex-cli', 'worker', '', '{}', 'now'),
            ('bad/team', 'bad-two', 'permanent', 'codex-cli', 'worker', '', '{}', 'now');
        "#,
        );
        let logger = Arc::new(
            build_retained_logger(
                "atm",
                &directory.path().join("logs"),
                RetainedLogPolicy {
                    rotation_max_bytes: 1024 * 1024,
                    rotation_max_files: 2,
                    retention_max_age: Duration::from_secs(60),
                    maintenance_cadence: Duration::from_secs(60),
                    writer_shutdown_timeout: Duration::from_secs(1),
                    maintenance_max_work_per_pass: Some(2),
                },
                None,
            )
            .unwrap(),
        );
        let subscriber =
            tracing_subscriber::Registry::default().with(TracingBridgeLayer::new(logger.clone()));
        let assembly = tracing::subscriber::with_default(subscriber, || {
            crate::assemble_host_runtime_with_storage_factory(
                directory.path().to_path_buf(),
                Arc::new(atm_core::LocalFileNonClaudeOutbound::new()),
                None,
                atm_storage_rusqlite::SqliteStorageFactory::at_path(&path),
                None,
            )
            .expect("real bootstrap must hydrate healthy teams")
        });
        let roster = assembly.shared_roster_store_arc();
        for (team, expected) in [("alpha", "valid-a"), ("beta", "valid-b")] {
            let loaded = roster.load_roster(&team.parse().unwrap()).unwrap();
            assert_eq!(loaded.members.len(), 1);
            assert_eq!(loaded.members[0].agent_name.as_str(), expected);
        }
        assert_eq!(roster.list_teams().unwrap().len(), 2);
        logger.flush().unwrap();
        let content = std::fs::read_to_string(directory.path().join("logs/atm.log.jsonl")).unwrap();
        let rows: Vec<serde_json::Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let diagnostics: Vec<&str> = rows
            .iter()
            .filter_map(|row| row["fields"]["roster_diagnostic"].as_str())
            .collect();
        for agent in ["bad-one", "bad-two"] {
            let matching: Vec<_> = diagnostics
                .iter()
                .filter(|message| {
                    message.contains(&format!("team=bad/team agent={agent} column=team_name"))
                })
                .collect();
            assert_eq!(
                matching.len(),
                1,
                "one retained warning per corrupt team row"
            );
            assert!(matching[0].contains("table=team_roster"));
            assert!(matching[0].contains("error="));
            assert!(matching[0].contains("next roster save"));
        }
        assert!(
            diagnostics
                .iter()
                .any(|message| message.contains("team=alpha agent=invalid-a column=harness"))
        );
    }

    #[test]
    fn corrupt_sqlite_metadata_warning_does_not_disclose_scalar() {
        use atm_observability::{RetainedLogPolicy, TracingBridgeLayer, build_retained_logger};
        use std::{sync::Arc, time::Duration};
        use tracing_subscriber::prelude::*;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("roster.sqlite");
        let backend = atm_storage_rusqlite::SqliteStorageBackend::new(&path).unwrap();
        seed_roster_sql(
            &path,
            r#"INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES ('team-a', 'agent-a', 'permanent', 'codex-cli', 'worker', '', '"PRIVATE_SCALAR_VALUE"', 'now');"#,
        );
        let logger = Arc::new(
            build_retained_logger(
                "atm",
                &directory.path().join("logs"),
                RetainedLogPolicy {
                    rotation_max_bytes: 1024 * 1024,
                    rotation_max_files: 2,
                    retention_max_age: Duration::from_secs(60),
                    maintenance_cadence: Duration::from_secs(60),
                    writer_shutdown_timeout: Duration::from_secs(1),
                    maintenance_max_work_per_pass: Some(2),
                },
                None,
            )
            .unwrap(),
        );
        let subscriber =
            tracing_subscriber::Registry::default().with(TracingBridgeLayer::new(logger.clone()));
        tracing::subscriber::with_default(subscriber, || {
            assert!(backend.roster_store().unique_names().unwrap().is_empty())
        });
        logger.flush().unwrap();
        let log = std::fs::read_to_string(directory.path().join("logs/atm.log.jsonl")).unwrap();
        assert!(log.contains("column=metadata_json"));
        assert!(log.contains("invalid metadata object"));
        assert!(!log.contains("PRIVATE_SCALAR_VALUE"));
    }

    #[test]
    fn ac2_policy_selected_info_rows_reach_the_timeline() {
        let store = std::sync::Arc::new(FixtureTimeline::default());
        let writer = fixture_writer(std::sync::Arc::clone(&store));
        let selected = info_event(atm_observability::RETAINED_INFO_TARGETS[0]);
        let unselected = info_event("fixture.unselected");

        assert_eq!(
            writer.offer(&unselected),
            SinkOffer::Dropped(DropReason::Disabled)
        );
        for _ in 0..super::DIAGNOSTIC_BATCH_MAX {
            assert_eq!(writer.offer(&selected), SinkOffer::Accepted);
        }

        let batches = store.batches.lock().expect("fixture batches");
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), super::DIAGNOSTIC_BATCH_MAX);
        assert!(
            batches[0]
                .iter()
                .all(|event| event.component == selected.component && event.level == "info")
        );
    }

    #[test]
    fn ac3_diagnostic_persistence_failure_does_not_poison_later_offers() {
        let store = std::sync::Arc::new(FixtureTimeline::default());
        store.fail.store(true, Ordering::Relaxed);
        let writer = fixture_writer(std::sync::Arc::clone(&store));
        let event = info_event(atm_observability::RETAINED_INFO_TARGETS[0]);

        for _ in 1..super::DIAGNOSTIC_BATCH_MAX {
            assert_eq!(writer.offer(&event), SinkOffer::Accepted);
        }
        assert_eq!(
            writer.offer(&event),
            SinkOffer::Dropped(DropReason::PersistFailed)
        );
        assert_eq!(
            writer
                .stats()
                .timeline_dropped_persist_error_total
                .load(Ordering::Relaxed),
            super::DIAGNOSTIC_BATCH_MAX as u64
        );

        store.fail.store(false, Ordering::Relaxed);
        for _ in 0..super::DIAGNOSTIC_BATCH_MAX {
            assert_eq!(writer.offer(&event), SinkOffer::Accepted);
        }
        assert_eq!(store.batches.lock().expect("fixture batches").len(), 1);
    }

    /// C3/A8: `record_batch` failures must classify by the typed
    /// [`DiagnosticRecordError`] variant, not by sniffing `AtmError` message
    /// text, so a queue-full drop is never miscounted as a persist error (or
    /// vice versa).
    #[test]
    fn queue_full_offer_is_classified_as_queue_full_not_persist_error() {
        let store = std::sync::Arc::new(FixtureTimeline::default());
        store.fail_queue_full.store(true, Ordering::Relaxed);
        let writer = fixture_writer(std::sync::Arc::clone(&store));
        let event = info_event(atm_observability::RETAINED_INFO_TARGETS[0]);

        for _ in 1..super::DIAGNOSTIC_BATCH_MAX {
            assert_eq!(writer.offer(&event), SinkOffer::Accepted);
        }
        assert_eq!(
            writer.offer(&event),
            SinkOffer::Dropped(DropReason::QueueFull)
        );
        let stats = writer.stats();
        assert_eq!(
            stats
                .timeline_dropped_queue_full_total
                .load(Ordering::Relaxed),
            super::DIAGNOSTIC_BATCH_MAX as u64
        );
        assert_eq!(
            stats
                .timeline_dropped_persist_error_total
                .load(Ordering::Relaxed),
            0,
            "a queue-full drop must not also be counted as a persist error"
        );
    }

    /// C4: the writer worker's own late persistence failures (visible only
    /// through `DiagnosticTimelinePersistenceStats::persist_error_total`)
    /// must be folded into `timeline_dropped_persist_error_total` alongside
    /// drops already recorded at offer time (`WriterClosed`/`InvalidBatch`),
    /// never overwrite them.
    #[test]
    fn refresh_persisted_stats_folds_writer_errors_without_discarding_offer_time_drops() {
        let store = std::sync::Arc::new(FixtureTimeline::default());
        store.fail.store(true, Ordering::Relaxed);
        let persistence_stats = std::sync::Arc::new(
            atm_storage_rusqlite::DiagnosticTimelinePersistenceStats::default(),
        );
        let writer = DiagnosticTimelineWriter::new_with_persistence(
            store,
            DiagnosticPolicy::default(),
            std::sync::Arc::new(DiagnosticTimelineStats::default()),
            std::sync::Arc::clone(&persistence_stats),
        );
        let event = info_event(atm_observability::RETAINED_INFO_TARGETS[0]);

        for _ in 0..super::DIAGNOSTIC_BATCH_MAX {
            writer.offer(&event);
        }
        // The offer-time (bootstrap-owned) drop is recorded first, before any
        // writer-thread persistence stats exist.
        assert_eq!(
            writer
                .stats()
                .timeline_dropped_persist_error_total
                .load(Ordering::Relaxed),
            super::DIAGNOSTIC_BATCH_MAX as u64
        );

        // The writer thread now separately observes two of its own
        // persistence failures.
        persistence_stats.increment_persist_error_total_for_test();
        persistence_stats.increment_persist_error_total_for_test();
        writer.flush_due();

        assert_eq!(
            writer
                .stats()
                .timeline_dropped_persist_error_total
                .load(Ordering::Relaxed),
            super::DIAGNOSTIC_BATCH_MAX as u64 + 2,
            "the writer's own persist errors must add to, not replace, the offer-time drop count"
        );

        // A repeat poll before any further writer-thread failures must not
        // double count the already-folded delta.
        writer.flush_due();
        assert_eq!(
            writer
                .stats()
                .timeline_dropped_persist_error_total
                .load(Ordering::Relaxed),
            super::DIAGNOSTIC_BATCH_MAX as u64 + 2
        );
    }

    #[test]
    fn ac4_quiet_daemon_prunes_on_the_maintenance_clock() {
        let store = std::sync::Arc::new(FixtureTimeline::default());
        let writer = fixture_writer(std::sync::Arc::clone(&store));

        writer.prune_for_maintenance(1_700_000_000_000);

        assert_eq!(
            *store.prunes.lock().expect("fixture prunes"),
            vec![1_700_000_000_000]
        );
    }

    #[test]
    fn ac6_logging_contract_constants_match_the_timeline_source() {
        let logging_contract = include_str!("../../../docs/atm-daemon/logging.md");
        for (name, value) in [
            ("DIAGNOSTIC_BATCH_MAX", super::DIAGNOSTIC_BATCH_MAX),
            (
                "DIAGNOSTIC_FLUSH_INTERVAL_MS",
                super::DIAGNOSTIC_FLUSH_INTERVAL_MS as usize,
            ),
            (
                "DEGRADATION_RECOVERY_WINDOW_SECS",
                super::DEGRADATION_RECOVERY_WINDOW_SECS as usize,
            ),
            (
                "DEGRADATION_RATE_LIMIT_SECS",
                super::DEGRADATION_RATE_LIMIT_SECS as usize,
            ),
        ] {
            assert!(
                logging_contract.contains(&format!("`{name} = {value}`")),
                "docs/atm-daemon/logging.md must document {name} from diagnostic_timeline.rs"
            );
        }
    }

    #[test]
    fn ac7_saturation_state_transitions_from_degraded_to_recovered_after_quiet_window() {
        let ((), output) = atm_core::test_support::capture_tracing(|| {
            let monitor = DegradationMonitor::default();
            monitor.observe("timeline", 1);
            {
                let mut sinks = monitor.sinks.lock().expect("monitor state");
                let state = sinks.get_mut("timeline").expect("degraded state");
                assert!(state.degraded_since.is_some());
                // `Instant::now() - Duration` panics on arithmetic underflow if
                // the process monotonic clock has less uptime than the offset
                // (possible on a just-booted VM). Use `checked_sub` and fail with
                // a clear diagnostic instead of an opaque subtraction panic.
                state.degraded_since = Some(
                    std::time::Instant::now()
                        .checked_sub(std::time::Duration::from_secs(
                            DEGRADATION_RECOVERY_WINDOW_SECS + 1,
                        ))
                        .expect(
                            "process monotonic clock must have at least \
                             DEGRADATION_RECOVERY_WINDOW_SECS + 1s of uptime to exercise \
                             the recovery-window transition",
                        ),
                );
                state.last_transition = None;
            }

            monitor.observe("timeline", 1);
            let sinks = monitor.sinks.lock().expect("monitor state");
            assert!(
                sinks
                    .get("timeline")
                    .expect("recovered state")
                    .degraded_since
                    .is_none()
            );
        });
        let degraded = output.find("ATM_LOG_SINK_DEGRADED").expect(&output);
        let recovered = output.find("ATM_LOG_SINK_RECOVERED").expect(&output);
        assert!(degraded < recovered, "{output}");
    }

    fn test_retained_log_policy() -> atm_observability::RetainedLogPolicy {
        atm_observability::RetainedLogPolicy {
            rotation_max_bytes: 1_048_576,
            rotation_max_files: 1,
            retention_max_age: std::time::Duration::from_secs(60),
            maintenance_cadence: std::time::Duration::from_secs(60),
            writer_shutdown_timeout: std::time::Duration::from_secs(1),
            maintenance_max_work_per_pass: None,
        }
    }

    /// C6/A7/O6: concurrent bootstrap callers must leave one and only one
    /// timeline writer and flush worker installed. This is the only test in
    /// this module that touches the process-global bridge/timeline statics.
    #[test]
    fn concurrent_attach_timeline_has_one_writer_and_keeps_it_on_reattach() {
        const CHILD_MARKER: &str = "ATM_TIMELINE_CONCURRENT_ATTACH_TEST_CHILD";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
                .args([
                    "--exact",
                    "diagnostic_timeline::tests::concurrent_attach_timeline_has_one_writer_and_keeps_it_on_reattach",
                    "--nocapture",
                ])
                .env(CHILD_MARKER, "1")
                .output()
                .expect("isolated timeline test finishes");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("1 passed; 0 failed"),
                "isolated timeline assertions failed: {}\n{stdout}\n{stderr}",
                output.status
            );
            return;
        }
        let log_dir = tempfile::tempdir().expect("temp log dir");
        let logger = std::sync::Arc::new(
            atm_observability::build_retained_logger(
                "atm-test",
                log_dir.path(),
                test_retained_log_policy(),
                None,
            )
            .expect("retained logger builds"),
        );
        let bridge = std::sync::Arc::new(atm_observability::TracingBridgeLayer::new(logger));
        super::register_bridge(std::sync::Arc::clone(&bridge));

        const CONTENDERS: usize = 8;
        // SQLite initializes process-global state while opening a connection. Prepare every
        // independent backend before creating the attach race so this regression controls only
        // the ownership transition it is intended to prove.
        let backends = (0..CONTENDERS)
            .map(|index| {
                atm_storage_rusqlite::SqliteStorageBackend::new(
                    log_dir.path().join(format!("contender-{index}.db")),
                )
                .expect("contender backend opens")
            })
            .collect::<Vec<_>>();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(CONTENDERS));
        let contenders = backends
            .into_iter()
            .map(|backend| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    super::try_attach_timeline(backend.diagnostic_timeline())
                })
            })
            .collect::<Vec<_>>();
        let winners = contenders
            .into_iter()
            .map(|contender| contender.join().expect("contender finishes"))
            .filter(|won| *won)
            .count();

        assert_eq!(
            winners, 1,
            "exactly one concurrent attach_timeline caller owns the writer"
        );
        assert!(
            super::FLUSH_WORKER
                .lock()
                .expect("flush worker lock")
                .is_some(),
            "the one winning writer starts exactly one managed flush worker"
        );

        let first = super::ACTIVE_TIMELINE.get().cloned().expect("attached");
        let backend =
            atm_storage_rusqlite::SqliteStorageBackend::new(log_dir.path().join("reattach.db"))
                .expect("reattach backend opens");
        assert!(
            !super::try_attach_timeline(backend.diagnostic_timeline()),
            "a later re-attach does not claim a second writer"
        );
        let second = super::ACTIVE_TIMELINE
            .get()
            .cloned()
            .expect("still attached");

        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "a second attach_timeline call must not replace the active writer or its flush cadence"
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("stop runtime")
            .block_on(super::stop_flush_worker(
                tokio::time::Instant::now() + std::time::Duration::from_secs(30),
            ));
    }

    /// Positive: a flush worker held inside its flush (as in a slow SQLite
    /// write) does not hold shutdown: the bounded stop returns once its
    /// deadline passes while the worker is still provably running, and the
    /// worker exits on the stop signal after it is released.
    /// Negative: no elapsed time is compared; the 30s timeout is a
    /// failure-only hang bound for an unbounded join.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_flush_worker_does_not_hold_shutdown_past_its_deadline() {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (exited_tx, exited_rx) = std::sync::mpsc::channel::<()>();
        let join = std::thread::spawn(move || {
            // Inside `flush_due`: the stop signal is read only after it.
            entered_tx.send(()).expect("test awaits the held flush");
            let _ = release_rx.recv();
            let _ = stop_rx.recv();
            let _ = exited_tx.send(());
        });
        tokio::task::spawn_blocking(move || entered_rx.recv())
            .await
            .expect("entered reader")
            .expect("the worker entered its flush");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(300);
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            super::stop_worker(super::FlushWorker { stop_tx, join }, deadline),
        )
        .await
        .expect("the bounded stop never returned: the join is unbounded");
        assert!(tokio::time::Instant::now() >= deadline);
        assert_eq!(
            exited_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty),
            "the stop returned while the held worker was still running"
        );

        release_tx.send(()).expect("release the held flush");
        tokio::task::spawn_blocking(move || {
            exited_rx.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .expect("exit reader")
        .expect("the released worker never exited on its stop signal");
    }

    #[test]
    fn flush_worker_exits_when_it_receives_its_stop_signal() {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || super::run_flush_worker(stop_rx));

        stop_tx.send(()).expect("stop signal delivered");
        let (joined_tx, joined_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = joined_tx.send(worker.join());
        });
        match joined_rx.recv_timeout(std::time::Duration::from_secs(1)) {
            Ok(result) => result.expect("flush worker exits after stop signal"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("flush worker did not exit within the bounded stop deadline")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("flush worker join watchdog disconnected")
            }
        }
    }
}
