#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};

use atm_core::error::AtmError;
use atm_core::test_support::{lock_env, remove_env_var, set_env_var};
use atm_core::{
    LocalFileNonClaudeOutbound, LocalServiceRuntime,
    home::{atm_home, current_host_runtime_scope},
};
use atm_runtime::HandoffConfig;
use atm_runtime::mailbox_runtime::StorageAsyncMailboxRuntime;
use atm_runtime::{RuntimeAssembly, RuntimeAssemblyInputs, assemble_runtime};
use atm_storage::{
    AsyncMailboxReader, AsyncMessageStore, IsoTimestamp, MailboxScope, Message, MessageKey,
    MessageQuery, MessageStore, RosterStore,
};
use atm_storage_rusqlite::SqliteStorageFactory;

pub mod task_telemetry;

pub use atm_core::boundary::{
    DummyHookRunner, RecordingCronScheduler, RecordingHookActionDispatcher, RecordingTaskCommands,
};
pub use atm_storage::testing::InMemoryTaskLedgerReader;
pub use atm_storage::testing::{InMemoryCronScheduleStore, InMemoryHookRegistrationStore};
pub use atm_storage_rusqlite::{TemplateAdmissionMessage, TemplateAdmissionSnapshot};
pub use task_telemetry::{RecordingTaskTelemetrySink, StallRelease, StalledTaskTelemetrySink};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordedWriterOutcome {
    Applied,
    Rejected,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedWriterSubmission {
    pub message_ids: Vec<MessageKey>,
    pub outcome: RecordedWriterOutcome,
}

#[derive(Default)]
struct RecordingWriterInner {
    reject: std::sync::atomic::AtomicBool,
    failures_remaining: std::sync::atomic::AtomicUsize,
    attempts: std::sync::atomic::AtomicUsize,
    applied_transitions: Mutex<Vec<Vec<MessageKey>>>,
    submissions: Mutex<Vec<RecordedWriterSubmission>>,
    submission_signal: tokio::sync::Notify,
}

/// Shared writer-lane recorder for runtime and HTTP behavior tests.
#[derive(Clone, Default)]
pub struct RecordingWriter {
    inner: Arc<RecordingWriterInner>,
}

#[derive(Clone, Default)]
pub struct RecordingWriterIngress {
    inner: Arc<RecordingWriterInner>,
}

impl RecordingWriter {
    #[must_use]
    pub fn with_failures(failures: usize) -> Self {
        let writer = Self::default();
        writer.set_failures(failures);
        writer
    }

    #[must_use]
    pub fn from_ingress(ingress: &RecordingWriterIngress) -> Self {
        Self {
            inner: Arc::clone(&ingress.inner),
        }
    }

    #[must_use]
    pub fn attempts(&self) -> usize {
        self.inner
            .attempts
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn set_failures(&self, failures: usize) {
        self.inner
            .failures_remaining
            .store(failures, std::sync::atomic::Ordering::Release);
    }

    #[must_use]
    pub fn applied(&self) -> Vec<Vec<MessageKey>> {
        self.inner
            .applied_transitions
            .lock()
            .expect("recording writer mutex")
            .clone()
    }
}

impl RecordingWriterIngress {
    #[must_use]
    pub fn submissions(&self) -> Vec<RecordedWriterSubmission> {
        self.inner
            .submissions
            .lock()
            .expect("recording writer ingress mutex")
            .clone()
    }

    pub async fn wait_for_submissions(&self, count: usize) {
        loop {
            let notified = self.inner.submission_signal.notified();
            tokio::pin!(notified);
            // Register before checking: `notify_one` can otherwise land in the gap.
            notified.as_mut().enable();
            if self.submissions().len() >= count {
                return;
            }
            notified.await;
        }
    }

    pub fn set_rejecting(&self, rejecting: bool) {
        self.inner
            .reject
            .store(rejecting, std::sync::atomic::Ordering::Release);
    }
}

pub fn mailbox_runtime_with_recording_ingress(
    reader: Arc<dyn AsyncMailboxReader + Send + Sync>,
    config: HandoffConfig,
) -> Result<(StorageAsyncMailboxRuntime, RecordingWriterIngress), AtmError> {
    let ingress = RecordingWriterIngress::default();
    let runtime =
        StorageAsyncMailboxRuntime::new(reader, Arc::new(RecordingWriter::from_ingress(&ingress)))
            .with_state_handoff(config)?;
    Ok((runtime, ingress))
}

impl atm_storage::contract::sealed::Sealed for RecordingWriter {}

impl MessageStore for RecordingWriter {
    fn save_message(&self, _message: &Message) -> Result<(), AtmError> {
        unreachable!("recording writer receives only read-display transitions")
    }

    fn admit_message_with_provenance(
        &self,
        _message: &Message,
        _provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, AtmError>
    {
        unreachable!("recording writer receives only read-display transitions")
    }

    fn save_messages_atomically(&self, _messages: &[Message]) -> Result<(), AtmError> {
        unreachable!("recording writer receives only read-display transitions")
    }

    fn load_message(&self, _key: &MessageKey) -> Result<Option<Message>, AtmError> {
        unreachable!("recording writer receives only read-display transitions")
    }

    fn list_messages(&self, _query: &MessageQuery) -> Result<Vec<Message>, AtmError> {
        unreachable!("recording writer receives only read-display transitions")
    }

    fn delete_message(&self, _key: &MessageKey) -> Result<(), AtmError> {
        unreachable!("recording writer receives only read-display transitions")
    }
}

#[async_trait::async_trait]
impl AsyncMessageStore for RecordingWriter {
    async fn admit_message_with_provenance_async(
        &self,
        _message: Message,
        _provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<atm_storage::MessageAdmissionOutcome>, AtmError>
    {
        unreachable!("recording writer receives only read-display transitions")
    }

    async fn apply_read_display_state_async(
        &self,
        _scope: MailboxScope,
        message_ids: Vec<MessageKey>,
        _seen_watermark: Option<IsoTimestamp>,
    ) -> Result<(), AtmError> {
        self.inner
            .attempts
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let rejected = self.inner.reject.load(std::sync::atomic::Ordering::Acquire)
            || self
                .inner
                .failures_remaining
                .fetch_update(
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                    |remaining| remaining.checked_sub(1),
                )
                .is_ok();
        self.inner
            .submissions
            .lock()
            .expect("recording writer ingress mutex")
            .push(RecordedWriterSubmission {
                message_ids: message_ids.clone(),
                outcome: if rejected {
                    RecordedWriterOutcome::Rejected
                } else {
                    RecordedWriterOutcome::Applied
                },
            });
        self.inner.submission_signal.notify_one();
        if rejected {
            return Err(AtmError::daemon_unavailable(
                "test recording writer ingress rejected read-state handoff",
            ));
        }
        self.inner
            .applied_transitions
            .lock()
            .expect("recording writer mutex")
            .push(message_ids);
        Ok(())
    }
}

/// Blocks the first doctor inspection until a test releases it.
pub struct GatedConfigDoctor {
    inner: Arc<dyn atm_core::boundary::ConfigDoctor + Send + Sync>,
    gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
}

impl GatedConfigDoctor {
    pub fn new(
        inner: Arc<dyn atm_core::boundary::ConfigDoctor + Send + Sync>,
    ) -> (
        Self,
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        (
            Self {
                inner,
                gate: Mutex::new(Some((entered_tx, release_rx))),
            },
            entered_rx,
            release_tx,
        )
    }
}

impl atm_core::boundary::sealed::Sealed for GatedConfigDoctor {}
impl atm_core::boundary::ConfigDoctor for GatedConfigDoctor {
    fn inspect_config(&self) -> Result<atm_core::boundary::ConfigDoctorReport, AtmError> {
        let gate = self.gate.lock().expect("doctor gate").take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.recv();
        }
        self.inner.inspect_config()
    }
}

// Mutex required because sqlite retained runtimes are cached across concurrent
// tests. Guards keep their path registered until the final guard drops, at
// which point the cache entry is removed and its SQLite handles are released.
static SQLITE_RUNTIME_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedSqliteRuntime>>> =
    OnceLock::new();
const MAX_SQLITE_RUNTIME_CACHE_ENTRIES: usize = 16;
pub const SQLITE_RUNTIME_PATH_ENV: &str = "ATM_TEST_SQLITE_RUNTIME_PATH";

#[derive(Default)]
struct CachedSqliteRuntime {
    runtime: Option<LocalServiceRuntime>,
    guard_count: usize,
}

pub fn install_sqlite_retained_runtime_factory() {
    // The test runtime provider is process-global and production-style
    // composition tests may replace it. Reinstall the sqlite factory for each
    // fixture so retained-boundary tests cannot depend on test execution order.
    atm_core::runtime_install_hooks::install_retained_runtime_factory_for_test_support(
        sqlite_retained_runtime,
    );
}

pub struct SqliteRuntimeGuard {
    previous: Option<PathBuf>,
    path: PathBuf,
}

impl SqliteRuntimeGuard {
    pub fn install(path: impl Into<PathBuf>) -> Self {
        install_sqlite_retained_runtime_factory();
        let _env_lock = lock_env();
        let path = path.into();
        let previous = std::env::var_os(SQLITE_RUNTIME_PATH_ENV).map(PathBuf::from);
        sqlite_runtime_cache()
            .lock()
            .expect("sqlite runtime cache")
            .entry(path.clone())
            .or_default()
            .guard_count += 1;
        set_env_var(SQLITE_RUNTIME_PATH_ENV, path.clone().into_os_string());
        Self { previous, path }
    }
}

impl Drop for SqliteRuntimeGuard {
    fn drop(&mut self) {
        let _env_lock = lock_env();
        release_sqlite_runtime(&self.path);
        match self.previous.take() {
            Some(previous) => set_env_var(SQLITE_RUNTIME_PATH_ENV, previous.into_os_string()),
            None => remove_env_var(SQLITE_RUNTIME_PATH_ENV),
        }
    }
}

pub fn open_sqlite_boundary(path: impl AsRef<Path>) -> Result<RuntimeAssembly, AtmError> {
    open_sqlite_boundary_with_task_telemetry(path, None)
}

/// [`open_sqlite_boundary`] with an optional task telemetry setup, such as
/// [`RecordingTaskTelemetrySink::setup`], so handler tests observe the records
/// the assembled runtime exports.
pub fn open_sqlite_boundary_with_task_telemetry(
    path: impl AsRef<Path>,
    task_telemetry: Option<atm_runtime::TaskTelemetrySetup>,
) -> Result<RuntimeAssembly, AtmError> {
    let config_current_dir = std::env::current_dir().map_err(|_source| {
        AtmError::config("failed to resolve current directory for sqlite test runtime assembly")
    })?;
    {
        let _env_lock = lock_env();
        let _ = atm_home()?;
    }
    assemble_runtime(RuntimeAssemblyInputs {
        host_runtime_scope: current_host_runtime_scope()?,
        storage_factory: std::sync::Arc::new(SqliteStorageFactory::at_path(
            path.as_ref().to_path_buf(),
        )),
        config_current_dir,
        non_claude_outbound: std::sync::Arc::new(LocalFileNonClaudeOutbound::new()),
        template_composer: None,
        task_telemetry,
    })
}

/// Open the graft endpoint registry for replacement-router tests without
/// exposing a concrete SQLite handle to the HTTP runtime.
pub fn open_graft_receiver_endpoint_store(
    path: impl AsRef<Path>,
) -> Result<Arc<dyn atm_storage::AsyncGraftReceiverEndpointStore + Send + Sync>, AtmError> {
    let backend = atm_storage_rusqlite::SqliteStorageBackend::new(path)?;
    Ok(backend.graft_receiver_endpoint_store())
}

/// Build an isolated SQLite runtime from a test-owned directory.
///
/// Every caller receives a distinct database filename, so independent unit
/// fixtures can safely create their durable state even when another test owns
/// a transaction in the same process.
pub fn open_isolated_sqlite_boundary(root: impl AsRef<Path>) -> Result<RuntimeAssembly, AtmError> {
    open_sqlite_boundary(root.as_ref().join("runtime").join("mail.sqlite3"))
}

/// Builds the indivisible paired write-through roster value that
/// `LocalServiceRuntime::new_with_delivery_boundaries` requires, for tests
/// that construct a runtime directly instead of going
/// through [`assemble_runtime`]. This wraps
/// `atm_storage_rusqlite::roster_runtime::build_write_through_roster`, which
/// is the only authorized construction site (boundary
/// `BOUNDARY-RosterStore-Sqlite-WriteThrough`); no caller outside this crate
/// or `atm-daemon-bootstrap` may build an equivalent wrapper by hand.
///
/// # Errors
/// Fails closed: propagates a durable roster read failure encountered while
/// hydrating the RAM mirror from `durable`.
pub fn build_write_through_roster_for_test(
    durable: Arc<dyn RosterStore + Send + Sync>,
) -> Result<atm_storage::WriteThroughRosterStore, AtmError> {
    atm_storage_rusqlite::roster_runtime::build_write_through_roster(durable)
}

/// Install the current test's isolated runtime path before composing a
/// loopback client. The caller must hold the test environment guard while the
/// returned value remains alive.
pub fn install_isolated_sqlite_runtime(root: impl AsRef<Path>) -> SqliteRuntimeGuard {
    SqliteRuntimeGuard::install(root.as_ref().join("runtime").join("mail.sqlite3"))
}

pub struct SqliteWriterLockGuard {
    _inner: atm_storage_rusqlite::TestOnlySqliteWriterLockGuard,
}

pub fn hold_sqlite_writer_lock(path: impl AsRef<Path>) -> Result<SqliteWriterLockGuard, AtmError> {
    atm_storage_rusqlite::hold_sqlite_writer_lock_for_test(path)
        .map(|inner| SqliteWriterLockGuard { _inner: inner })
}

/// Returns the concrete lower-priority SQLite diagnostic queue bound for
/// cross-crate saturation fixtures.
pub fn diagnostic_queue_batches_for_test() -> usize {
    atm_storage_rusqlite::diagnostic_queue_batches_for_test()
}

/// Configure the isolated SQLite fixture to reject every mailbox insert.
///
/// This is a deterministic durable-write failure probe for adapter tests. It
/// avoids using lock contention as a proxy for an error, which is sensitive to
/// SQLite busy-timeout scheduling across operating systems.
pub fn install_sqlite_message_write_failure(path: impl AsRef<Path>) -> Result<(), AtmError> {
    atm_storage_rusqlite::install_message_write_failure_for_test(path)
}

/// Configure the isolated SQLite fixture to reject every prompt-handoff insert.
pub fn install_sqlite_prompt_handoff_write_failure(path: impl AsRef<Path>) -> Result<(), AtmError> {
    atm_storage_rusqlite::install_prompt_handoff_write_failure_for_test(path)
}

/// Configure the isolated SQLite fixture to reject terminal queue-marker
/// reservation before a one-shot notification is handed off.
pub fn install_sqlite_terminal_reservation_failure(path: impl AsRef<Path>) -> Result<(), AtmError> {
    atm_storage_rusqlite::install_terminal_reservation_failure_for_test(path)
}

/// Configure the isolated SQLite fixture to reject task-row updates.
pub fn install_sqlite_task_update_failure(path: impl AsRef<Path>) -> Result<(), AtmError> {
    atm_storage_rusqlite::install_task_update_failure_for_test(path)
}

/// Inspects a SQLite fixture through test support, never from the replacement
/// HTTP runtime itself. Production callers must use storage contracts.
pub fn inspect_template_admission_for_test(
    path: impl AsRef<Path>,
    message_keys: &[String],
) -> Result<TemplateAdmissionSnapshot, AtmError> {
    atm_storage_rusqlite::inspect_template_admission_for_test(path, message_keys)
}

/// Inspects the durable pending marker without exposing SQLite to a runtime
/// crate's behavior test.
pub fn inspect_pending_marker_state_for_test(
    path: impl AsRef<Path>,
    team: &str,
    agent: &str,
    message_key: &str,
) -> Result<(Option<String>, u32), AtmError> {
    atm_storage_rusqlite::inspect_pending_marker_state_for_test(path, team, agent, message_key)
}

/// Inspects the durable mailbox-state schema through the test-support crate.
pub fn inspect_mail_message_state_columns_for_test(
    path: impl AsRef<Path>,
) -> Result<Vec<String>, AtmError> {
    atm_storage_rusqlite::inspect_mail_message_state_columns_for_test(path)
}

/// Inspects the durable acknowledgement marker through test support.
pub fn inspect_message_ack_state_for_test(
    path: impl AsRef<Path>,
    team: &str,
    agent: &str,
    message_key: &str,
) -> Result<bool, AtmError> {
    atm_storage_rusqlite::inspect_message_ack_state_for_test(path, team, agent, message_key)
}

fn sqlite_retained_runtime() -> Result<LocalServiceRuntime, AtmError> {
    let path = std::env::var_os(SQLITE_RUNTIME_PATH_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| {
            AtmError::daemon_unavailable(
                "sqlite retained runtime is unavailable because no sqlite test runtime path is installed",
            )

        })?;

    let mut runtime_cache = sqlite_runtime_cache().lock().expect("sqlite runtime cache");
    let entry = runtime_cache.entry(path.clone()).or_default();
    if let Some(runtime) = entry.runtime.as_ref() {
        return Ok(runtime.clone());
    }

    let assembly = open_sqlite_boundary(&path)?;
    let runtime = assembly.service_runtime.clone();
    if runtime_cache.len() >= MAX_SQLITE_RUNTIME_CACHE_ENTRIES {
        runtime_cache.retain(|_, entry| entry.guard_count > 0);
    }
    runtime_cache.entry(path).or_default().runtime = Some(runtime.clone());
    Ok(runtime)
}

fn sqlite_runtime_cache() -> &'static Mutex<HashMap<PathBuf, CachedSqliteRuntime>> {
    SQLITE_RUNTIME_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn release_sqlite_runtime(path: &Path) {
    let removed = {
        let mut runtime_cache = sqlite_runtime_cache().lock().expect("sqlite runtime cache");
        let Some(entry) = runtime_cache.get_mut(path) else {
            return;
        };
        entry.guard_count = entry
            .guard_count
            .checked_sub(1)
            .expect("sqlite runtime guard count must be positive");
        if entry.guard_count == 0 {
            runtime_cache.remove(path)
        } else {
            None
        }
    };
    drop(removed);
}

#[cfg(test)]
mod tests {
    use super::{SqliteRuntimeGuard, sqlite_retained_runtime, sqlite_runtime_cache};
    use atm_core::test_support::EnvGuard;

    #[test]
    fn sqlite_runtime_cache_evicts_a_path_only_after_its_last_guard_drops() {
        let root = std::env::temp_dir().join(format!(
            "atm-runtime-test-support-cache-{}",
            atm_storage::AtmMessageId::new()
        ));
        std::fs::create_dir_all(&root).expect("test runtime root");
        let env_guard = EnvGuard::set_raw("ATM_HOME", root.to_str().expect("utf-8 test root"));
        let path = root.join("runtime").join("mail.sqlite3");
        let outer = SqliteRuntimeGuard::install(path.clone());
        let inner = SqliteRuntimeGuard::install(path.clone());
        let runtime = sqlite_retained_runtime().expect("cached sqlite runtime");
        drop(runtime);

        assert!(
            sqlite_runtime_cache()
                .lock()
                .expect("sqlite runtime cache")
                .get(&path)
                .is_some_and(|entry| entry.runtime.is_some()),
            "the retained runtime is cached while guards own its backing path"
        );
        drop(inner);
        assert!(
            sqlite_runtime_cache()
                .lock()
                .expect("sqlite runtime cache")
                .contains_key(&path),
            "an outer guard keeps the cached runtime path alive"
        );
        drop(outer);
        assert!(
            !sqlite_runtime_cache()
                .lock()
                .expect("sqlite runtime cache")
                .contains_key(&path),
            "the final guard drop evicts and drops the cached runtime entry"
        );
        drop(env_guard);
        std::fs::remove_dir_all(root).expect("evicted runtime releases the test root");
    }
}

/// Scripted deterministic double for the sealed cron-only runner contract.
#[derive(Default)]
pub struct ScriptedCronHookRunner {
    /// Optional deterministic gate shared with existing hook-runner tests.
    pub before_reply: std::sync::Mutex<Option<atm_core::boundary::BeforeReply>>,
    /// Controlled test callback run when a tick enters the runner.
    pub on_tick: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub tick_replies: std::sync::Mutex<
        std::collections::VecDeque<
            Result<atm_core::hook::CronHookOutcome, atm_core::error::AtmError>,
        >,
    >,
    pub stop_replies: std::sync::Mutex<
        std::collections::VecDeque<
            Result<atm_core::hook::CronStopReply, atm_core::error::AtmError>,
        >,
    >,
    pub calls: std::sync::Mutex<
        Vec<(
            atm_core::boundary::HookTarget,
            atm_core::hook::HookRequest,
            atm_core::api::RequestDeadline,
            bool,
        )>,
    >,
}

impl atm_core::boundary::sealed::Sealed for ScriptedCronHookRunner {}

#[async_trait::async_trait]
impl atm_core::boundary::CronHookRunner for ScriptedCronHookRunner {
    async fn run_cron(
        &self,
        target: &atm_core::boundary::HookTarget,
        request: &atm_core::hook::HookRequest,
        deadline: atm_core::api::RequestDeadline,
    ) -> Result<atm_core::hook::CronHookOutcome, atm_core::error::AtmError> {
        let callback = self.on_tick.lock().expect("cron callback mutex").clone();
        if let Some(callback) = callback {
            callback();
        }
        let index = {
            let mut calls = self.calls.lock().expect("cron runner calls mutex");
            let index = calls.len();
            calls.push((target.clone(), request.clone(), deadline, false));
            index
        };
        let before_reply = self.before_reply.lock().expect("cron gate mutex").clone();
        if let Some(before_reply) = before_reply {
            before_reply(index).await;
        }
        self.tick_replies
            .lock()
            .expect("cron tick replies mutex")
            .pop_front()
            .unwrap_or_else(|| {
                Err(atm_core::error::AtmError::validation(
                    "ScriptedCronHookRunner tick reply queue is empty",
                ))
            })
    }

    async fn stop_cron(
        &self,
        target: &atm_core::boundary::HookTarget,
        request: &atm_core::hook::HookRequest,
        deadline: atm_core::api::RequestDeadline,
    ) -> Result<atm_core::hook::CronStopReply, atm_core::error::AtmError> {
        self.calls.lock().expect("cron runner calls mutex").push((
            target.clone(),
            request.clone(),
            deadline,
            true,
        ));
        self.stop_replies
            .lock()
            .expect("cron stop replies mutex")
            .pop_front()
            .unwrap_or_else(|| {
                Err(atm_core::error::AtmError::validation(
                    "ScriptedCronHookRunner stop reply queue is empty",
                ))
            })
    }
}

/// Deterministic lifecycle delivery double for cron worker tests.
#[derive(Default)]
pub struct RecordingCronLifecycleNudger {
    pub replies: std::sync::Mutex<
        std::collections::VecDeque<Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError>>,
    >,
    pub delivered: std::sync::Mutex<Vec<atm_storage::CronNoticeIntent>>,
    pub fallback_delivered: std::sync::Mutex<
        Vec<(
            atm_storage::CronNoticeKey,
            atm_storage::CronSchedule,
            atm_storage::CronFailure,
        )>,
    >,
}

impl atm_core::boundary::sealed::Sealed for RecordingCronLifecycleNudger {}

#[async_trait::async_trait]
impl atm_core::boundary::CronLifecycleNudger for RecordingCronLifecycleNudger {
    async fn deliver(
        &self,
        intent: &atm_storage::CronNoticeIntent,
    ) -> Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError> {
        self.delivered
            .lock()
            .expect("cron lifecycle deliveries mutex")
            .push(intent.clone());
        self.replies
            .lock()
            .expect("cron lifecycle replies mutex")
            .pop_front()
            .unwrap_or_else(|| {
                Err(atm_core::error::AtmError::validation(
                    "RecordingCronLifecycleNudger reply queue is empty",
                ))
            })
    }

    async fn deliver_fallback_failure(
        &self,
        key: atm_storage::CronNoticeKey,
        schedule: &atm_storage::CronSchedule,
        failure: &atm_storage::CronFailure,
    ) -> Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError> {
        self.fallback_delivered
            .lock()
            .expect("cron fallback lifecycle deliveries mutex")
            .push((key, schedule.clone(), failure.clone()));
        self.replies
            .lock()
            .expect("cron lifecycle replies mutex")
            .pop_front()
            .unwrap_or_else(|| {
                Err(atm_core::error::AtmError::validation(
                    "RecordingCronLifecycleNudger fallback reply queue is empty",
                ))
            })
    }
}

#[derive(Default)]
pub struct RecordingCronModuleMailDelivery {
    pub replies: std::sync::Mutex<
        std::collections::VecDeque<Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError>>,
    >,
    pub delivered: std::sync::Mutex<
        Vec<(
            atm_storage::CronModuleMailIntent,
            atm_storage::CronScheduleId,
            atm_storage::CronGeneration,
        )>,
    >,
}

/// Deterministic direct-prompt double for cron lifecycle adapter tests.
#[derive(Default)]
pub struct RecordingCronLifecycleNudgeEmitter {
    pub replies: std::sync::Mutex<
        std::collections::VecDeque<Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError>>,
    >,
    pub emitted: std::sync::Mutex<
        Vec<(
            atm_core::boundary::CronLifecycleNudge,
            atm_core::boundary::CronLifecycleNudgeTarget,
        )>,
    >,
}

impl atm_core::boundary::sealed::Sealed for RecordingCronLifecycleNudgeEmitter {}

#[async_trait::async_trait]
impl atm_core::boundary::CronLifecycleNudgeEmitter for RecordingCronLifecycleNudgeEmitter {
    async fn emit(
        &self,
        nudge: &atm_core::boundary::CronLifecycleNudge,
        target: &atm_core::boundary::CronLifecycleNudgeTarget,
    ) -> Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError> {
        self.emitted
            .lock()
            .expect("cron lifecycle nudge emitter records")
            .push((nudge.clone(), target.clone()));
        self.replies
            .lock()
            .expect("cron lifecycle nudge emitter replies")
            .pop_front()
            .unwrap_or_else(|| {
                Err(atm_core::error::AtmError::validation(
                    "RecordingCronLifecycleNudgeEmitter reply queue is empty",
                ))
            })
    }
}

impl atm_core::boundary::sealed::Sealed for RecordingCronModuleMailDelivery {}

#[async_trait::async_trait]
impl atm_core::boundary::CronModuleMailDelivery for RecordingCronModuleMailDelivery {
    async fn deliver(
        &self,
        intent: &atm_storage::CronModuleMailIntent,
        permit: &atm_core::boundary::CronRunPermit,
    ) -> Result<atm_storage::DeliveryReceipt, atm_core::error::AtmError> {
        self.delivered
            .lock()
            .expect("cron module mail deliveries mutex")
            .push((intent.clone(), permit.schedule_id(), permit.generation()));
        self.replies
            .lock()
            .expect("cron module mail replies mutex")
            .pop_front()
            .unwrap_or_else(|| {
                Err(atm_core::error::AtmError::validation(
                    "RecordingCronModuleMailDelivery reply queue is empty",
                ))
            })
    }
}

/// Builds a retained logger for isolated test fixtures with their chosen policy.
pub fn retained_logger(
    name: &str,
    directory: &std::path::Path,
    policy: atm_observability::RetainedLogPolicy,
) -> atm_observability::RetainedLogger {
    atm_observability::build_retained_logger(name, directory, policy, None)
        .expect("test retained logger")
}

/// Common retained-log policy for test fixtures.
pub fn retained_log_policy() -> atm_observability::RetainedLogPolicy {
    atm_observability::RetainedLogPolicy {
        rotation_max_bytes: 1024 * 1024,
        rotation_max_files: 2,
        retention_max_age: std::time::Duration::from_secs(60),
        maintenance_cadence: std::time::Duration::from_secs(60),
        writer_shutdown_timeout: std::time::Duration::from_secs(1),
        maintenance_max_work_per_pass: Some(2),
    }
}

/// Runs a child to completion, killing and reaping it if its failure guard expires.
pub fn run_bounded_child(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::ExitStatus> {
    use wait_timeout::ChildExt;
    let mut child = command.spawn()?;
    match child.wait_timeout(timeout) {
        Ok(Some(status)) => Ok(status),
        Ok(None) => {
            child.kill()?;
            child.wait()?;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child exceeded failure guard",
            ))
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}
