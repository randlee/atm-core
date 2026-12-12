//! Allowlisted, non-blocking bridge from `tracing` into retained JSONL logs.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use atm_core::observability::RETAINED_FIELD_ALLOWLIST;
use atm_core::observability_counters::{DiagnosticCounters, DiagnosticCountersSource};
use sc_observability_types::{
    ActionName, CorrelationId, Level, LogEvent, ProcessIdentity, SchemaVersion, ServiceName,
    TargetCategory, Timestamp,
};
use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Level as TracingLevel, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use crate::{RetainedLogOffer, RetainedLogger};

/// INFO targets deliberately retained in addition to every WARN and ERROR.
pub const RETAINED_INFO_TARGETS: &[&str] = &[
    "atm_daemon_bootstrap::lifecycle",
    "atm_http_runtime::listener",
    "atm_storage_rusqlite::maintenance",
];
/// JSON-compatible value carried to the optional AW.2 diagnostic timeline.
pub type FieldValue = Value;

/// ATM-owned severity vocabulary for retained diagnostics.
///
/// This is intentionally distinct from the observability backend's `Level`:
/// consumers of the facade should not need that backend crate to evaluate a
/// retained event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainedLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl RetainedLevel {
    pub const fn is_info(self) -> bool {
        matches!(self, Self::Info)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// One allowlisted, already-redacted event as the bridge saw it.
pub struct RetainedEvent<'a> {
    pub ts_unix_ms: i64,
    pub level: RetainedLevel,
    pub component: &'a str,
    pub code: Option<&'a str>,
    pub correlation_id: Option<&'a str>,
    pub origin: &'a str,
    pub message: &'a str,
    pub fields: &'a [(&'static str, FieldValue)],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkOffer {
    Accepted,
    Dropped(DropReason),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    QueueFull,
    Disabled,
    PersistFailed,
}

/// AW.2's bounded diagnostic timeline hook.
///
/// Deliberately open (not sealed like the sibling sinks): the daemon bootstrap's
/// `DiagnosticTimelineWriter` and the herdr queue-wake tests implement it from
/// outside this crate.
pub trait DiagnosticSink: Send + Sync {
    /// ```
    /// use std::sync::Arc;
    /// use atm_core::observability_counters::{DiagnosticCounters, DiagnosticCountersSource};
    /// use atm_observability::{DiagnosticSink, DropReason, RetainedEvent, SinkOffer};
    /// struct Timeline;
    /// impl DiagnosticSink for Timeline {
    ///     fn offer(&self, _: &RetainedEvent<'_>) -> SinkOffer {
    ///         SinkOffer::Dropped(DropReason::Disabled)
    ///     }
    /// }
    /// fn snapshot(source: &dyn DiagnosticCountersSource) -> DiagnosticCounters { source.snapshot() }
    /// let _: Arc<dyn DiagnosticSink> = Arc::new(Timeline);
    /// ```
    fn offer(&self, event: &RetainedEvent<'_>) -> SinkOffer;
}

#[derive(Debug, Default)]
pub struct TracingBridgeStats {
    pub forwarded_total: AtomicU64,
    pub dropped_queue_full_total: AtomicU64,
    pub dropped_rejected_total: AtomicU64,
    pub dropped_reentrant_total: AtomicU64,
    /// Invalid IDs are not silently discarded when a tracing field cannot
    /// satisfy the shared correlation-ID contract.
    pub dropped_invalid_correlation_id_total: AtomicU64,
    pub sink_dropped_total: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventOrigin {
    Tracing,
    Sqlite,
    Timeline,
    Other(String),
}

impl EventOrigin {
    fn from_field(value: Option<String>) -> Self {
        match value.as_deref() {
            None | Some("tracing") => Self::Tracing,
            Some("sqlite") => Self::Sqlite,
            Some("timeline") => Self::Timeline,
            Some(value) => Self::Other(value.to_owned()),
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Tracing => "tracing",
            Self::Sqlite => "sqlite",
            Self::Timeline => "timeline",
            Self::Other(value) => value,
        }
    }

    fn skips_diagnostic_sink(&self) -> bool {
        matches!(self, Self::Sqlite | Self::Timeline)
    }
}

impl DiagnosticCountersSource for TracingBridgeStats {
    fn snapshot(&self) -> DiagnosticCounters {
        DiagnosticCounters {
            jsonl_forwarded_total: self.forwarded_total.load(Ordering::Relaxed),
            jsonl_dropped_queue_full_total: self.dropped_queue_full_total.load(Ordering::Relaxed),
            jsonl_dropped_reentrant_total: self.dropped_reentrant_total.load(Ordering::Relaxed),
            ..DiagnosticCounters::default()
        }
    }
}

thread_local! { static EMITTING: Cell<bool> = const { Cell::new(false) }; }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    AlreadyInstalled,
}

/// The sole process-wide retained tracing layer installed by daemon bootstrap.
#[derive(Clone)]
pub struct TracingBridgeLayer {
    logger: Arc<RetainedLogger>,
    stats: Arc<TracingBridgeStats>,
    // Bootstrap installs each hook once; events only read it afterwards.
    sink: Arc<OnceLock<Arc<dyn DiagnosticSink>>>,
    // SDK failures must reach health before retention filtering or queue offers.
    export_diagnostics: Arc<OnceLock<Arc<crate::ExportDiagnostics>>>,
}

impl TracingBridgeLayer {
    pub fn new(logger: Arc<RetainedLogger>) -> Self {
        Self {
            logger,
            stats: Arc::new(TracingBridgeStats::default()),
            sink: Arc::new(OnceLock::new()),
            export_diagnostics: Arc::new(OnceLock::new()),
        }
    }

    pub fn stats(&self) -> Arc<TracingBridgeStats> {
        Arc::clone(&self.stats)
    }

    pub fn set_diagnostic_sink(&self, sink: Arc<dyn DiagnosticSink>) -> bool {
        self.sink.set(sink).is_ok()
    }

    /// Connects observable SDK transport failures to the existing health owner.
    pub fn set_export_diagnostics(&self, diagnostics: Arc<crate::ExportDiagnostics>) -> bool {
        self.export_diagnostics.set(diagnostics).is_ok()
    }

    /// Installs once as the process-global subscriber; a second subscriber is
    /// intentionally rejected rather than layered around an unknown sink.
    pub fn install(logger: Arc<RetainedLogger>) -> Result<Arc<Self>, BridgeError> {
        Self::new(logger).install_inner()
    }

    fn install_inner(self) -> Result<Arc<Self>, BridgeError> {
        let bridge = Arc::new(self);
        tracing::subscriber::set_global_default(Registry::default().with((*bridge).clone()))
            .map_err(|_| BridgeError::AlreadyInstalled)?;
        Ok(bridge)
    }

    fn emit(&self, event: &Event<'_>) {
        if crate::otel_logs::is_sdk_target(event.metadata().target())
            && let Some(diagnostics) = self.export_diagnostics.get()
        {
            diagnostics.observe_sdk_event(event.metadata().name());
        }
        if !should_retain(event.metadata().level(), event.metadata().target()) {
            return;
        }
        let reentrant = EMITTING.with(|flag| {
            if flag.get() {
                true
            } else {
                flag.set(true);
                false
            }
        });
        if reentrant {
            self.stats
                .dropped_reentrant_total
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                EMITTING.with(|flag| flag.set(false));
            }
        }
        let _reset = Reset;

        let mut retained = RetainedTracingEvent::from_event(event);
        if crate::otel_logs::is_sdk_target(event.metadata().target()) {
            // Keep safe local evidence, never collector text or auth headers.
            retained.fields.clear();
            retained
                .fields
                .push(("code", Value::String(event.metadata().name().to_owned())));
        }
        self.forward_retained(retained);
    }

    fn forward_retained(&self, retained: RetainedTracingEvent) {
        let code = retained.field_string("code");
        let correlation_id = retained.field_string("correlation_id");
        let correlation_id =
            correlation_id.and_then(|value| match CorrelationId::new(value.to_owned()) {
                Ok(value) => Some(value),
                Err(_) => {
                    self.stats
                        .dropped_invalid_correlation_id_total
                        .fetch_add(1, Ordering::Relaxed);
                    None
                }
            });
        let log_event = retained.log_event(correlation_id.clone());
        match self.logger.try_log_tracing(log_event) {
            RetainedLogOffer::Accepted => {
                self.stats.forwarded_total.fetch_add(1, Ordering::Relaxed)
            }
            RetainedLogOffer::QueueFull => {
                self.stats
                    .dropped_queue_full_total
                    .fetch_add(1, Ordering::Relaxed);
                return;
            }
            RetainedLogOffer::Rejected { diagnostic_code } => {
                self.stats
                    .dropped_rejected_total
                    .fetch_add(1, Ordering::Relaxed);
                tracing::debug!(code = %diagnostic_code, "retained log offer rejected");
                return;
            }
        };
        if !retained.origin.skips_diagnostic_sink()
            && let Some(sink) = self.sink.get()
        {
            let event = RetainedEvent {
                ts_unix_ms: retained.timestamp.into_inner().unix_timestamp_nanos() as i64
                    / 1_000_000,
                level: retained_level(retained.level),
                component: &retained.component,
                code,
                correlation_id: correlation_id.as_ref().map(|value| value.as_str()),
                origin: retained.origin.as_str(),
                message: &retained.message,
                fields: &retained.fields,
            };
            if matches!(sink.offer(&event), SinkOffer::Dropped(_)) {
                self.stats
                    .sink_dropped_total
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

struct RetainedTracingEvent {
    timestamp: Timestamp,
    level: Level,
    component: String,
    origin: EventOrigin,
    message: String,
    fields: Vec<(&'static str, FieldValue)>,
}

impl RetainedTracingEvent {
    fn from_event(event: &Event<'_>) -> Self {
        let mut visitor = RetainedVisitor::default();
        event.record(&mut visitor);
        let component = event.metadata().target().to_string();
        let origin = EventOrigin::from_field(visitor.take_string("origin"));
        let message = String::new();
        let fields = visitor.into_fields(
            &component,
            origin.as_str(),
            map_level(event.metadata().level()),
        );
        Self {
            timestamp: Timestamp::now_utc(),
            level: map_level(event.metadata().level()),
            component,
            origin,
            message,
            fields,
        }
    }
    fn field_string(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.as_str())
    }
    fn log_event(&self, correlation_id: Option<CorrelationId>) -> LogEvent {
        let mut json_fields = Map::new();
        for (key, value) in &self.fields {
            json_fields.insert((*key).to_string(), value.clone());
        }
        LogEvent {
            version: SchemaVersion::new(sc_observability_types::OBSERVATION_ENVELOPE_VERSION)
                .expect("literal schema version"),
            timestamp: self.timestamp,
            level: self.level,
            service: ServiceName::new("atm").expect("literal service name"),
            target: TargetCategory::new(if crate::otel_logs::is_sdk_target(&self.component) {
                "opentelemetry_sdk"
            } else {
                "atm.tracing"
            })
            .expect("literal target category"),
            action: ActionName::new("tracing.event").expect("literal action"),
            message: (!self.message.is_empty()).then_some(self.message.clone()),
            identity: ProcessIdentity::default(),
            trace: None,
            request_id: None,
            correlation_id,
            outcome: None,
            diagnostic: None,
            state_transition: None,
            fields: json_fields,
        }
    }
}

impl<S> Layer<S> for TracingBridgeLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        self.emit(event);
    }
}

fn should_retain(level: &TracingLevel, target: &str) -> bool {
    matches!(*level, TracingLevel::WARN | TracingLevel::ERROR)
        || (*level == TracingLevel::INFO
            && RETAINED_INFO_TARGETS
                .iter()
                .any(|prefix| target.starts_with(prefix)))
}
fn map_level(level: &TracingLevel) -> Level {
    match *level {
        TracingLevel::ERROR => Level::Error,
        TracingLevel::WARN => Level::Warn,
        TracingLevel::INFO => Level::Info,
        TracingLevel::DEBUG => Level::Debug,
        _ => Level::Trace,
    }
}

fn retained_level(level: Level) -> RetainedLevel {
    match level {
        Level::Trace => RetainedLevel::Trace,
        Level::Debug => RetainedLevel::Debug,
        Level::Info => RetainedLevel::Info,
        Level::Warn => RetainedLevel::Warn,
        Level::Error => RetainedLevel::Error,
    }
}

#[derive(Default)]
struct RetainedVisitor {
    fields: BTreeMap<&'static str, FieldValue>,
}
impl RetainedVisitor {
    fn keep(&mut self, field: &Field, value: FieldValue) {
        if field.name() == "roster_diagnostic" {
            self.fields.insert("roster_diagnostic", value);
            return;
        }
        if let Some(key) = RETAINED_FIELD_ALLOWLIST
            .iter()
            .copied()
            .find(|key| *key == field.name())
        {
            self.fields.insert(key, value);
        }
    }
    fn take_string(&mut self, key: &str) -> Option<String> {
        self.fields
            .remove(key)
            .and_then(|value| value.as_str().map(ToOwned::to_owned))
    }
    fn into_fields(
        mut self,
        component: &str,
        origin: &str,
        level: Level,
    ) -> Vec<(&'static str, FieldValue)> {
        if let Some(value) = self.fields.remove("roster_diagnostic")
            && let Some(safe) = crate::safe_roster_diagnostic(component, level, &value)
        {
            self.fields.insert("roster_diagnostic", Value::String(safe));
        }
        if component == "atm_cron::engine" {
            if let Some(value) = self.fields.get_mut("cron_diagnostic") {
                *value = value.as_str().map_or(Value::Null, |text| {
                    Value::String(atm_core::observability::redact_cron_diagnostic(text))
                });
            }
        } else {
            self.fields.remove("cron_diagnostic");
        }
        self.fields
            .insert("component", Value::String(component.to_string()));
        self.fields
            .insert("origin", Value::String(origin.to_string()));
        self.fields.into_iter().collect()
    }
}
impl Visit for RetainedVisitor {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.keep(field, Value::from(value));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.keep(field, Value::from(value));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.keep(field, Value::from(value));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.keep(field, Value::from(value));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.keep(field, Value::String(value.to_owned()));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "roster_diagnostic" {
            return;
        }
        self.keep(field, Value::String(format!("{value:?}")));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::Value;
    use tempfile::TempDir;
    use tracing_subscriber::prelude::*;

    use super::{
        DiagnosticSink, EMITTING, EventOrigin, RetainedEvent, RetainedVisitor, SinkOffer,
        TracingBridgeLayer, should_retain,
    };
    use crate::{RetainedLogPolicy, RetainedLogger, build_retained_logger};

    fn bridge() -> (TempDir, Arc<TracingBridgeLayer>) {
        let tempdir = TempDir::new().expect("tempdir");
        let logger = build_retained_logger(
            "atm",
            &tempdir.path().join("logs"),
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
        .expect("logger");
        (tempdir, Arc::new(TracingBridgeLayer::new(Arc::new(logger))))
    }

    fn with_bridge(bridge: &Arc<TracingBridgeLayer>, f: impl FnOnce()) {
        tracing::subscriber::with_default(
            tracing_subscriber::Registry::default().with((**bridge).clone()),
            f,
        );
    }

    #[derive(Default)]
    struct RecordingDiagnosticSink {
        codes: Mutex<Vec<String>>,
    }

    impl DiagnosticSink for RecordingDiagnosticSink {
        fn offer(&self, event: &RetainedEvent<'_>) -> SinkOffer {
            if let Some(code) = event.code {
                self.codes.lock().expect("codes").push(code.to_owned());
            }
            SinkOffer::Accepted
        }
    }

    /// Reads the retained log file after a synchronous flush. The writer
    /// runtime's own `flush()` (sc-observability runtime.rs) blocks until the
    /// async writer has drained its queue, so there is no clock or poll loop
    /// here: once `flush()` returns, every event offered before it is on
    /// disk.
    fn lines(tempdir: &TempDir, bridge: &TracingBridgeLayer, expected: usize) -> String {
        bridge.logger.flush().expect("flush retained logger");
        let path = tempdir.path().join("logs/atm.log.jsonl");
        let content = fs::read_to_string(&path).unwrap_or_default();
        assert!(
            content.lines().count() >= expected,
            "expected >= {expected} lines after synchronous flush, got: {content}"
        );
        content
    }

    #[test]
    fn roster_diagnostic_is_retained_only_for_authorized_warning_sources() {
        let (tempdir, bridge) = bridge();
        let long_name = "a".repeat(800);
        let long_diagnostic = format!(
            "table=team_roster team={long_name} agent=bad column=metadata_json error=invalid; next roster save removes skipped rows"
        );
        with_bridge(&bridge, || {
            tracing::warn!(target: "atm_storage_rusqlite::roster_store", roster_diagnostic = long_diagnostic.as_str());
            tracing::warn!(target: "atm_storage_rusqlite::roster_store", roster_diagnostic = "table=team_roster team=alpha agent=bad column=metadata_json error=token=secret\ninvalid; next roster save removes skipped rows");
            tracing::warn!(target: "atm_storage_rusqlite::pending_nudge_store", roster_diagnostic = "table=mail_message_states team=alpha agent=bad column=agent error=invalid");
            tracing::warn!(target: "unrelated", roster_diagnostic = "UNRELATED_SHOULD_DROP");
            tracing::warn!(target: "atm_storage_rusqlite::roster_store", roster_diagnostic = 42_u64);
            tracing::info!(target: "atm_storage_rusqlite::roster_store", roster_diagnostic = "INFO_SHOULD_DROP");
        });
        let content = lines(&tempdir, &bridge, 4);
        assert!(content.contains(&long_name));
        assert!(content.contains("table=team_roster team=alpha agent=bad column=metadata_json"));
        assert!(content.contains("table=mail_message_states"));
        assert!(content.contains("next roster save removes skipped rows"));
        assert!(!content.contains("secret"));
        assert!(!content.contains("UNRELATED_SHOULD_DROP"));
        assert!(!content.contains("INFO_SHOULD_DROP"));
        let rows: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            rows.iter()
                .any(|row| row["fields"]["roster_diagnostic"].as_str().is_some())
        );
        assert!(
            rows.iter()
                .any(|row| row["fields"]["component"] == "unrelated"
                    && row["fields"].get("roster_diagnostic").is_none())
        );
        assert!(rows.iter().any(|row| row["fields"]["component"]
            == "atm_storage_rusqlite::roster_store"
            && row["fields"].get("roster_diagnostic").is_none()));
        let mut direct = serde_json::Map::new();
        direct.insert("roster_diagnostic".into(), Value::String("direct".into()));
        assert!(
            !atm_core::observability::sanitize_retained_fields(direct)
                .contains_key("roster_diagnostic")
        );
    }

    #[test]
    fn corrupt_sqlite_metadata_warning_does_not_disclose_scalar() {
        let (tempdir, bridge) = bridge();
        let path = tempdir.path().join("roster.sqlite");
        let backend = atm_storage_rusqlite::SqliteStorageBackend::new(&path).unwrap();
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute(
            "INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES ('team-a', 'agent-a', 'permanent', 'codex-cli', 'worker', '', ?1, 'now')",
            [r#""PRIVATE_SCALAR_VALUE""#],
        ).unwrap();
        with_bridge(&bridge, || {
            assert!(backend.roster_store().unique_names().unwrap().is_empty());
        });
        let content = lines(&tempdir, &bridge, 1);
        assert!(content.contains("column=metadata_json"));
        assert!(content.contains("invalid metadata object"));
        assert!(!content.contains("PRIVATE_SCALAR_VALUE"));
    }

    #[test]
    fn ac1_warn_and_error_runtime_events_retain_contract_fields() {
        let (tempdir, bridge) = bridge();
        with_bridge(&bridge, || {
            tracing::warn!(target: "atm_http_runtime::delivery", code = "ATM_HTTP_WARN", correlation_id = "c-http", "http warning");
            tracing::error!(target: "atm_runtime::dispatch", code = "ATM_RUNTIME_ERROR", correlation_id = "c-runtime", "runtime error");
            tracing::warn!(target: "atm_storage_rusqlite::maintenance", code = "ATM_STORAGE_WARN", correlation_id = "c-storage", "storage warning");
        });
        let content = lines(&tempdir, &bridge, 3);
        for expected in [
            "atm_http_runtime::delivery",
            "atm_runtime::dispatch",
            "atm_storage_rusqlite::maintenance",
            "\"origin\":\"tracing\"",
            "\"correlation_id\":\"c-http\"",
        ] {
            assert!(
                content.contains(expected),
                "missing {expected} in {content}"
            );
        }
    }

    #[test]
    fn handoff_and_writer_diagnostics_keep_safe_structured_context() {
        let (tempdir, bridge) = bridge();
        with_bridge(&bridge, || {
            tracing::error!(target: "atm_runtime::mailbox_runtime", code = "ATM_MAILBOX_HANDOFF_FAILED", failure_class = "ATM_DAEMON_UNAVAILABLE", "secret-free message");
            tracing::warn!(target: "atm_daemon_bootstrap::sqlite_observability", code = "ATM_SQLITE_WRITER_TIMEOUT", action = "writer_reply", queue_wait_ms = 12_u64, run_time_ms = 34_u64, queue_depth = 5_u64, "secret-free message");
            tracing::warn!(target: "atm_runtime::mailbox_runtime", code = "ATM_MAILBOX_HANDOFF_RETRY", failure_class = "ATM_DAEMON_UNAVAILABLE", "secret-free message");
            tracing::warn!(target: "atm_runtime::mailbox_runtime", code = "ATM_MAILBOX_HANDOFF_RESTART", failure_class = "worker_panic", "secret-free message");
        });
        let content = lines(&tempdir, &bridge, 4);
        let events: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("JSON event"))
            .collect();
        assert_eq!(
            events[0]["fields"]["failure_class"],
            "ATM_DAEMON_UNAVAILABLE"
        );
        assert_eq!(events[1]["fields"]["queue_wait_ms"], 12);
        assert_eq!(events[1]["fields"]["run_time_ms"], 34);
        assert_eq!(events[1]["fields"]["queue_depth"], 5);
        assert_eq!(events[2]["fields"]["code"], "ATM_MAILBOX_HANDOFF_RETRY");
        assert_eq!(
            events[2]["fields"]["failure_class"],
            "ATM_DAEMON_UNAVAILABLE"
        );
        assert_eq!(events[3]["fields"]["code"], "ATM_MAILBOX_HANDOFF_RESTART");
        assert_eq!(events[3]["fields"]["failure_class"], "worker_panic");
        assert!(!content.contains("secret-free message"));
    }

    #[test]
    fn diagnostic_sink_receives_runtime_error_codes() {
        let (_tempdir, bridge) = bridge();
        let sink = Arc::new(RecordingDiagnosticSink::default());
        assert!(bridge.set_diagnostic_sink(sink.clone()));
        with_bridge(&bridge, || {
            tracing::warn!(target: "atm_http_runtime::herdr_queue_wake", code = "ATM_HERDR_UNAVAILABLE", "Herdr list failed");
        });
        assert_eq!(
            sink.codes.lock().expect("codes").as_slice(),
            ["ATM_HERDR_UNAVAILABLE"]
        );
    }

    #[test]
    fn bootstrap_hooks_keep_the_first_installation() {
        let (_tempdir, bridge) = bridge();
        let first_sink = Arc::new(RecordingDiagnosticSink::default());
        let second_sink = Arc::new(RecordingDiagnosticSink::default());
        assert!(bridge.set_diagnostic_sink(first_sink.clone()));
        assert!(
            !bridge.set_diagnostic_sink(second_sink.clone()),
            "bootstrap must not replace the installed retained sink"
        );

        let first_diagnostics = Arc::new(crate::ExportDiagnostics::default());
        let second_diagnostics = Arc::new(crate::ExportDiagnostics::default());
        assert!(bridge.set_export_diagnostics(first_diagnostics.clone()));
        assert!(
            !bridge.set_export_diagnostics(second_diagnostics),
            "bootstrap must not replace the SDK diagnostics observer"
        );
        assert!(Arc::ptr_eq(
            bridge
                .export_diagnostics
                .get()
                .expect("diagnostics installed"),
            &first_diagnostics
        ));

        with_bridge(&bridge, || {
            tracing::warn!(target: "atm_http_runtime::herdr_queue_wake", code = "ATM_HERDR_UNAVAILABLE", "Herdr list failed");
        });
        assert_eq!(
            first_sink
                .codes
                .lock()
                .expect("first sink codes")
                .as_slice(),
            ["ATM_HERDR_UNAVAILABLE"]
        );
        assert!(
            second_sink
                .codes
                .lock()
                .expect("second sink codes")
                .is_empty(),
            "the duplicate sink must receive no events"
        );
    }

    #[test]
    fn ac2_filters_unlisted_info_and_retains_all_configured_targets() {
        let (tempdir, bridge) = bridge();
        with_bridge(&bridge, || {
            tracing::info!(target: "outside::allowlist", "excluded");
            tracing::info!(target: "atm_daemon_bootstrap::lifecycle", "daemon");
            tracing::info!(target: "atm_http_runtime::listener", "listener");
            tracing::info!(target: "atm_storage_rusqlite::maintenance", "maintenance");
        });
        let content = lines(&tempdir, &bridge, 3);
        assert!(!content.contains("excluded"), "{content}");
        for target in [
            "atm_daemon_bootstrap::lifecycle",
            "atm_http_runtime::listener",
            "atm_storage_rusqlite::maintenance",
        ] {
            assert!(content.contains(target), "missing {target} in {content}");
        }
    }

    #[test]
    fn ac3_reentrancy_guard_counts_nested_event_without_recursion() {
        let (_tempdir, bridge) = bridge();
        EMITTING.with(|flag| {
            assert!(!flag.replace(true));
            with_bridge(
                &bridge,
                || tracing::warn!(target: "atm_http_runtime::listener", "nested"),
            );
            flag.set(false);
        });
        assert_eq!(
            bridge
                .stats()
                .dropped_reentrant_total
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[test]
    fn ac4_queue_full_offer_is_non_blocking() {
        // `force_queue_full_for_test` makes `try_log` return `QueueFull`
        // synchronously, before any real queue is touched, so the offer path
        // cannot block on writer backpressure by construction: there is no
        // wall-clock window to race, so we assert the outcome directly
        // (dropped-queue-full counter incremented, no panic/recursion)
        // instead of timing the call.
        let (_tempdir, bridge) = bridge();
        RetainedLogger::force_queue_full_for_test(|| {
            tracing::subscriber::with_default(
                tracing_subscriber::Registry::default().with((*bridge).clone()),
                || tracing::warn!(target: "atm_http_runtime::listener", "queue pressure"),
            );
        });
        assert_eq!(
            bridge
                .stats()
                .dropped_queue_full_total
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[test]
    fn ac5_removes_sensitive_fields_and_values() {
        let (tempdir, bridge) = bridge();
        with_bridge(
            &bridge,
            || tracing::warn!(target: "atm_http_runtime::delivery", body = "body-secret", recipient = "recipient-secret", token = "token-secret", env = "env-secret", cron_diagnostic = "unrelated-free-text", code = "ATM_REDACTION", "redact"),
        );
        let content = lines(&tempdir, &bridge, 1);
        for secret in [
            "body-secret",
            "recipient-secret",
            "token-secret",
            "env-secret",
            "unrelated-free-text",
        ] {
            assert!(!content.contains(secret), "secret leaked: {content}");
        }
    }

    #[test]
    fn retained_jsonl_and_json_projection_exclude_secret_substrings() {
        let (tempdir, bridge) = bridge();
        with_bridge(
            &bridge,
            || tracing::warn!(target: "atm_http_runtime::delivery", command = "send", body = "body-secret", token = "token-secret", "free-text-secret"),
        );

        let jsonl = lines(&tempdir, &bridge, 1);
        let retained: Value =
            serde_json::from_str(jsonl.lines().next().expect("retained JSONL row"))
                .expect("valid retained JSONL");
        let cli_json = serde_json::to_string(&retained).expect("serialize JSON projection");

        for secret in ["body-secret", "token-secret", "free-text-secret"] {
            assert!(!jsonl.contains(secret), "secret leaked to JSONL: {jsonl}");
            assert!(
                !cli_json.contains(secret),
                "secret leaked to JSON projection: {cli_json}"
            );
        }
        assert!(cli_json.contains("send"), "allowlisted command is retained");
    }

    #[test]
    fn retained_free_text_never_persists_even_when_it_contains_a_secret() {
        let (tempdir, bridge) = bridge();
        with_bridge(
            &bridge,
            || tracing::warn!(target: "atm_http_runtime::delivery", "delivery failed for token=free-text-secret"),
        );

        let content = lines(&tempdir, &bridge, 1);
        assert!(
            !content.contains("free-text-secret"),
            "secret leaked: {content}"
        );
        assert!(
            !content.contains("delivery failed"),
            "message leaked: {content}"
        );
    }

    #[test]
    // `tracing::subscriber::set_global_default` is genuinely process-global
    // (once-per-process, no reset hook), so this is the one test in this
    // binary allowed to touch it. `#[serial]` makes that exclusivity an
    // enforced contract rather than an implicit fact that silently breaks if
    // another test starts installing a global subscriber.
    #[serial_test::serial(global_tracing_subscriber_install)]
    fn ac7_second_global_install_is_rejected() {
        let (_tempdir, first) = bridge();
        assert!(
            TracingBridgeLayer::new(Arc::clone(&first.logger))
                .install_inner()
                .is_ok()
        );
        let (_tempdir, second) = bridge();
        assert!(matches!(
            TracingBridgeLayer::new(Arc::clone(&second.logger)).install_inner(),
            Err(super::BridgeError::AlreadyInstalled)
        ));
    }

    #[test]
    fn typed_origins_and_invalid_correlation_ids_are_explicit() {
        assert!(EventOrigin::from_field(Some("sqlite".to_string())).skips_diagnostic_sink());
        assert!(!EventOrigin::from_field(Some("tracing".to_string())).skips_diagnostic_sink());
        let (_tempdir, bridge) = bridge();
        with_bridge(
            &bridge,
            || tracing::warn!(target: "atm_http_runtime::listener", correlation_id = "", "bad correlation"),
        );
        assert_eq!(
            bridge
                .stats()
                .dropped_invalid_correlation_id_total
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert!(should_retain(&tracing::Level::WARN, "unlisted::target"));
        let _visitor = RetainedVisitor::default();
    }
}
