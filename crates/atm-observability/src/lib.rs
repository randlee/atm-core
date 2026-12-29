//! Shared retained-log bootstrap policy for ATM process adapters.
//!
//! This crate owns the process-neutral filesystem readiness check and the
//! `ATM_LOG` / test fault-injection parsing contract. Concrete adapters retain
//! ownership of their logger and sink configuration.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use std::{fs, fs::OpenOptions};

use crate::otel_logs::OtelLogSink;
use atm_core::observability::{
    AtmMaintenanceHealthReport, AtmMaintenanceWorkerState, AtmObservabilityDiagnostic,
    AtmObservabilityHealth, AtmObservabilityHealthState, ErrorCode, RetainedSinkFaultMode,
    diagnostic_code, sanitize_retained_fields,
};
use atm_core::types::IsoTimestamp;
use atm_core::{EnvSource, ProcessEnvSource};
use sc_observability_types::{
    ActionName, Level, LogEvent, OutcomeLabel, ProcessIdentity, SchemaVersion, ServiceName,
    TargetCategory, Timestamp,
};
use serde_json::Map;

fn safe_roster_diagnostic(
    component: &str,
    level: sc_observability_types::Level,
    value: &serde_json::Value,
) -> Option<String> {
    if !matches!(
        component,
        "atm_storage_rusqlite::roster_store" | "atm_storage_rusqlite::pending_nudge_store"
    ) || !matches!(
        level,
        sc_observability_types::Level::Warn | sc_observability_types::Level::Error
    ) {
        return None;
    }
    let text = value.as_str()?;
    let redacted = atm_core::observability::redact_cron_diagnostic(text);
    let escaped = redacted.replace('\r', "\\r").replace('\n', "\\n");
    Some(escaped)
}

/// Opaque shared retained logger handle. Its concrete backend is deliberately
/// confined to this facade.
pub struct RetainedLogger(std::sync::Arc<sc_observability::v2::Logger>);

/// ATM-owned logging level for the retained logger bootstrap boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainedLogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Off,
}

/// Process-neutral settings for ATM's retained JSONL logger.
#[derive(Debug, Clone, Copy)]
pub struct RetainedLogPolicy {
    pub rotation_max_bytes: u64,
    pub rotation_max_files: usize,
    pub retention_max_age: Duration,
    pub maintenance_cadence: Duration,
    pub writer_shutdown_timeout: Duration,
    pub maintenance_max_work_per_pass: Option<usize>,
}

/// The only admission outcomes callers need from the retained logger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetainedLogOffer {
    Accepted,
    QueueFull,
    Rejected { diagnostic_code: ErrorCode },
}

/// ATM-owned stable metadata for a direct retained command record.
///
/// This deliberately has no body, identity, request-id, task-id, or backend
/// type fields; callers cannot bypass the retained-data policy.
pub struct RetainedCommandEvent<'a> {
    pub target: &'a str,
    pub action: &'a str,
    pub outcome: &'a str,
    pub code: Option<&'a str>,
}

impl RetainedLogger {
    /// Projects backend health onto ATM's public doctor contract.
    pub fn health_at(
        &self,
        active_log_path: PathBuf,
    ) -> Result<AtmObservabilityHealth, sc_error::Error> {
        let report = self.0.health();
        let diagnostic = report.last_error.clone().map(map_diagnostic_summary);
        let detail = build_observability_detail(&report, diagnostic.as_ref());
        Ok(AtmObservabilityHealth {
            active_log_path: Some(active_log_path),
            logging_state: map_logging_state(report.state),
            query_state: None,
            maintenance: report
                .maintenance
                .clone()
                .map(map_maintenance_report)
                .transpose()?,
            diagnostic,
            jsonl: Default::default(),
            timeline: Default::default(),
            degraded: Vec::new(),
            export: None,
            detail,
        })
    }

    /// Flushes all events admitted before this call to the configured sinks.
    pub fn flush(&self) -> Result<(), sc_observability_types::v2::FlushError> {
        self.0.flush()
    }

    #[cfg(test)]
    pub(crate) fn query(
        &self,
        query: &sc_observability_types::LogQuery,
    ) -> Result<sc_observability_types::LogSnapshot, sc_observability_types::QueryError> {
        self.0.query(query)
    }

    /// Drains the retained-log writer and returns its final health snapshot.
    pub fn shutdown(self) -> sc_observability_types::LoggingHealthReport {
        self.shutdown_shared()
    }

    /// `shutdown` for a logger other owners (the process tracing bridge) still
    /// hold: later records from those owners are rejected, not written.
    pub fn shutdown_shared(&self) -> sc_observability_types::LoggingHealthReport {
        let _ = self.0.shutdown();
        self.0.health()
    }

    pub(crate) fn try_log(&self, mut event: LogEvent) -> RetainedLogOffer {
        event.fields.remove("roster_diagnostic");
        self.try_log_tracing(event)
    }

    pub(crate) fn try_log_tracing(&self, event: LogEvent) -> RetainedLogOffer {
        #[cfg(test)]
        if queue_full_for_test() {
            return RetainedLogOffer::QueueFull;
        }
        match self.0.try_log(event) {
            Ok(()) => RetainedLogOffer::Accepted,
            Err(error)
                if error.diagnostic().code == sc_observability::error_codes::LOGGER_QUEUE_FULL =>
            {
                RetainedLogOffer::QueueFull
            }
            Err(error) => RetainedLogOffer::Rejected {
                diagnostic_code: try_log_error_code(&error),
            },
        }
    }

    /// Admits a direct command outcome through the same allowlist used by the
    /// tracing bridge.
    pub fn try_log_command(
        &self,
        event: RetainedCommandEvent<'_>,
    ) -> Result<RetainedLogOffer, sc_error::Error> {
        let action = ActionName::new(event.action.to_owned()).map_err(|_| {
            atm_error::atm_observability_emit_failed("failed to validate retained command action")
        })?;
        let outcome = OutcomeLabel::new(event.outcome.to_owned()).map_err(|_| {
            atm_error::atm_observability_emit_failed("failed to validate retained command outcome")
        })?;
        let target = TargetCategory::new(event.target.to_owned()).map_err(|_| {
            atm_error::atm_observability_emit_failed("failed to validate retained command target")
        })?;
        let mut fields = Map::new();
        if let Some(code) = event.code {
            fields.insert(
                "code".to_owned(),
                serde_json::Value::String(code.to_owned()),
            );
        }
        let log_event = LogEvent {
            version: SchemaVersion::new(sc_observability_types::OBSERVATION_ENVELOPE_VERSION)
                .expect("literal schema version"),
            timestamp: Timestamp::now_utc(),
            level: retained_command_level(event.outcome),
            service: ServiceName::new("atm").expect("literal service name"),
            target,
            action,
            message: None,
            identity: ProcessIdentity::default(),
            trace: None,
            request_id: None,
            correlation_id: None,
            outcome: Some(outcome),
            diagnostic: None,
            state_transition: None,
            fields: sanitize_retained_fields(fields),
        };
        Ok(self.try_log(log_event))
    }

    #[cfg(test)]
    pub(crate) fn force_queue_full_for_test<T>(operation: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                QUEUE_FULL_FOR_TEST.with(|forced| forced.set(false));
            }
        }
        QUEUE_FULL_FOR_TEST.with(|forced| {
            assert!(!forced.replace(true), "queue-full test mode must not nest");
            let _reset = Reset;
            operation()
        })
    }
}

fn retained_command_level(outcome: &str) -> Level {
    match outcome {
        "ok" | "sent" | "dry_run" | "expected_peer_disconnect" => Level::Info,
        "error" | "failed" | "malformed_request" | "transport_failure" | "request_failure"
        | "saturated" => Level::Error,
        _ => Level::Warn,
    }
}

fn backend_level(level: RetainedLogLevel) -> sc_observability_types::LevelFilter {
    match level {
        RetainedLogLevel::Trace => sc_observability_types::LevelFilter::Trace,
        RetainedLogLevel::Debug => sc_observability_types::LevelFilter::Debug,
        RetainedLogLevel::Info => sc_observability_types::LevelFilter::Info,
        RetainedLogLevel::Warn => sc_observability_types::LevelFilter::Warn,
        RetainedLogLevel::Error => sc_observability_types::LevelFilter::Error,
        RetainedLogLevel::Off => sc_observability_types::LevelFilter::Off,
    }
}

/// Builds the daemon's one retained JSONL logger after the log path was checked.
///
/// `level_override` is the already-resolved `ATM_LOG` override: the builder
/// never reads the process environment itself, so tests can construct loggers
/// concurrently without racing on process-global state. `None` selects the
/// default `info` threshold. Bootstrap callers should use
/// [`build_retained_logger_from_env`] instead.
///
/// # Errors
/// Returns [`atm_error::atm_observability_bootstrap_failed`] when the retained log
/// directory cannot be prepared or the backing logger cannot be built.
pub fn build_retained_logger(
    service_name: &str,
    log_dir: &Path,
    retained_log_policy: RetainedLogPolicy,
    level_override: Option<RetainedLogLevel>,
) -> Result<RetainedLogger, sc_error::Error> {
    build_routed_retained_logger(
        service_name,
        log_dir,
        retained_log_policy,
        level_override,
        atm_core::LogDestination::File,
        None,
    )
}

/// Builds one retained pipeline with a validated file/OTel destination.
/// File construction and lifecycle remain synchronous; bootstrap must call
/// this on its blocking boundary, never inside a Tokio request handler.
pub fn build_routed_retained_logger(
    service_name: &str,
    log_dir: &Path,
    retained_log_policy: RetainedLogPolicy,
    level_override: Option<RetainedLogLevel>,
    destination: atm_core::LogDestination,
    otel: Option<crate::otel_logs::OtelLogger>,
) -> Result<RetainedLogger, sc_error::Error> {
    if destination != atm_core::LogDestination::Otel {
        prepare_retained_log(log_dir)?;
    }
    let service_name = ServiceName::new(service_name.to_owned()).map_err(|_| {
        atm_error::atm_observability_bootstrap_failed(
            "failed to validate retained logger service name",
        )
    })?;
    let mut config = sc_observability::LoggerConfig::default_for(
        service_name,
        logger_root_for_log_dir(log_dir)?,
    );
    config.level = level_override.map_or(sc_observability_types::LevelFilter::Info, backend_level);
    config.retained_log_policy = backend_retained_log_policy(retained_log_policy);
    config.enable_console_sink = false;
    config.enable_file_sink = destination != atm_core::LogDestination::Otel;
    // The native logger applies this once before fan-out, including direct
    // sc-log macros which do not pass through ATM's tracing field allowlist.
    config.redaction.denylist_keys.extend(
        [
            "token",
            "password",
            "secret",
            "authorization",
            "auth_header",
            "api_key",
            "credential",
            "payload",
            "body",
        ]
        .map(str::to_owned),
    );
    let mut builder =
        sc_observability::v2::Logger::builder(config).map_err(map_retained_logger_error)?;
    if destination != atm_core::LogDestination::File {
        let logger = otel.ok_or_else(|| {
            atm_error::atm_observability_bootstrap_failed(
                "OTel log destination requires a configured SDK logger",
            )
        })?;
        builder.register_sink(sc_observability::SinkRegistration::typed(
            std::sync::Arc::new(OtelLogSink::new(logger)),
        ));
    }
    builder
        .build()
        .map(|logger| RetainedLogger(std::sync::Arc::new(logger)))
        .map_err(map_retained_logger_error)
}

fn backend_retained_log_policy(policy: RetainedLogPolicy) -> sc_observability::RetainedLogPolicy {
    sc_observability::RetainedLogPolicy {
        rotation_max_bytes: sc_observability::ByteCount::from_bytes(policy.rotation_max_bytes),
        rotation_max_files: sc_observability_types::FileCount::from_usize(
            policy.rotation_max_files,
        ),
        retention_max_age: sc_observability::RetentionMaxAge::from_duration(
            policy.retention_max_age,
        ),
        maintenance_cadence: sc_observability::MaintenanceCadence::new(policy.maintenance_cadence),
        writer_shutdown_timeout: sc_observability::WriterShutdownTimeout::new(
            policy.writer_shutdown_timeout,
        ),
        maintenance_max_work_per_pass: policy.maintenance_max_work_per_pass,
    }
}

fn map_retained_logger_error(source: impl std::fmt::Display) -> sc_error::Error {
    let error = atm_error::atm_observability_bootstrap_failed(
        "failed to initialize shared daemon observability logger",
    );
    tracing::debug!(
        target: "atm.observability",
        diagnostic_code = %error.code(),
        source = %source,
        "shared daemon observability logger initialization failed"
    );
    error
}

/// Builds the retained JSONL logger, resolving `ATM_LOG` from the process
/// environment.
///
/// This is the bootstrap edge: it is the only retained-logger entry point that
/// touches process-global state and must only be called from real daemon or
/// CLI startup, never from tests running alongside other tests.
///
/// # Errors
/// Returns [`atm_error::atm_observability_bootstrap_failed`] when `ATM_LOG` holds an
/// unsupported value, or for any error reported by [`build_retained_logger`].
pub fn build_retained_logger_from_env(
    service_name: &str,
    log_dir: &Path,
    retained_log_policy: RetainedLogPolicy,
) -> Result<RetainedLogger, sc_error::Error> {
    let level_override = logger_level_override()?;
    build_retained_logger(service_name, log_dir, retained_log_policy, level_override)
}

#[cfg(test)]
thread_local! {
    static QUEUE_FULL_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn queue_full_for_test() -> bool {
    QUEUE_FULL_FOR_TEST.with(std::cell::Cell::get)
}

fn try_log_error_code(error: &sc_observability_types::v2::EventError) -> ErrorCode {
    let code = error.diagnostic().code.as_str();
    ErrorCode::new_owned(code).expect("shared diagnostic codes must satisfy ATM validation")
}

mod export_diagnostics;
mod otel_logs;
mod otel_setup;
mod task_exporter;
pub mod tracing_bridge;
pub use export_diagnostics::ExportDiagnostics;
pub use otel_setup::{LogExport, TelemetrySetup, setup_telemetry};

pub use atm_core::observability::{
    CANONICAL_LOG_FILE_NAME, GRAFT_FALLBACK_LOG_FILE_NAME, RETAINED_FIELD_ALLOWLIST,
    graft_fallback_log_path,
};
pub use tracing_bridge::{
    BridgeError, DiagnosticSink, DropReason, FieldValue, RETAINED_INFO_TARGETS, RetainedEvent,
    RetainedLevel, SinkOffer, TracingBridgeLayer, TracingBridgeStats,
};

pub const ATM_LOG_LEVEL_ENV: &str = "ATM_LOG";
pub const ATM_RETAINED_SINK_FAULT_ENV: &str = "ATM_OBSERVABILITY_RETAINED_SINK_FAULT";

/// Validates a retained-log directory and its active log file before logger
/// construction. The returned path is the exact file checked for append access.
pub fn prepare_retained_log(log_dir: &Path) -> Result<PathBuf, sc_error::Error> {
    let active_log_path = log_dir.join(CANONICAL_LOG_FILE_NAME);
    fs::create_dir_all(log_dir).map_err(|source| {
        atm_error::atm_observability_bootstrap_failed(format!(
            "failed to create retained log directory {}: {source}",
            log_dir.display(),
        ))
    })?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&active_log_path)
        .map(|_| active_log_path.clone())
        .map_err(|source| {
            atm_error::atm_observability_bootstrap_failed(format!(
                "failed to open retained log file {} during startup: {source}",
                active_log_path.display(),
            ))
        })
}

/// Returns the root consumed by `sc-observability` for a checked log directory.
pub fn logger_root_for_log_dir(log_dir: &Path) -> Result<PathBuf, sc_error::Error> {
    log_dir.parent().map(Path::to_path_buf).ok_or_else(|| {
        atm_error::atm_observability_bootstrap_failed(format!(
            "failed to determine the retained-log root parent for {}",
            log_dir.display()
        ))
    })
}

/// Resolves the process-start `ATM_LOG` override once, at the bootstrap edge.
///
/// This is the only `ATM_LOG` reader that touches the process environment; it
/// must only be called from real daemon or CLI startup. Tests should call
/// [`parse_logger_level`] or [`logger_level_override_from`] instead so they
/// never mutate process-global state.
///
/// # Errors
/// Returns [`atm_error::atm_observability_bootstrap_failed`] when `ATM_LOG` holds an
/// unsupported value.
pub fn logger_level_override() -> Result<Option<RetainedLogLevel>, sc_error::Error> {
    logger_level_override_from(&ProcessEnvSource)
}

fn build_observability_detail(
    report: &sc_observability_types::LoggingHealthReport,
    diagnostic: Option<&AtmObservabilityDiagnostic>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(diagnostic) = diagnostic {
        parts.push(diagnostic.message.clone());
    }
    parts.push(format!(
        "writer_state={} queue_depth={} queue_capacity={} queue_high_water_mark={} queue_full_drops_total={}",
        writer_state_label(report.writer_state),
        report.queue_depth,
        report.queue_capacity,
        report.queue_high_water_mark,
        report.queue_full_drops_total,
    ));
    if let Some(maintenance) = &report.maintenance {
        let last_pass = maintenance
            .last_pass_at
            .map(|timestamp| timestamp.into_inner().to_string())
            .unwrap_or_else(|| "never".to_string());
        let mut summary = format!(
            "maintenance state={} rotated_files_total={} pruned_files_total={} last_pass_at={last_pass}",
            maintenance_state_label(maintenance.state),
            maintenance.rotated_files_total,
            maintenance.pruned_files_total,
        );
        if let Some(last_error) = &maintenance.last_error {
            summary.push_str(&format!(" maintenance_last_error={}", last_error.message));
        }
        parts.push(summary);
    }
    (!parts.is_empty()).then(|| parts.join(" | "))
}

fn writer_state_label(state: sc_observability_types::WriterState) -> &'static str {
    match state {
        sc_observability_types::WriterState::Running => "running",
        sc_observability_types::WriterState::Degraded => "degraded",
        sc_observability_types::WriterState::Stopped => "stopped",
    }
}

fn maintenance_state_label(state: sc_observability_types::MaintenanceWorkerState) -> &'static str {
    match state {
        sc_observability_types::MaintenanceWorkerState::Running => "running",
        sc_observability_types::MaintenanceWorkerState::Degraded => "degraded",
        sc_observability_types::MaintenanceWorkerState::Stopped => "stopped",
    }
}

/// Projects shared logging health into ATM health.
pub fn map_logging_state(
    state: sc_observability_types::LoggingHealthState,
) -> AtmObservabilityHealthState {
    match state {
        sc_observability_types::LoggingHealthState::Healthy => AtmObservabilityHealthState::Healthy,
        sc_observability_types::LoggingHealthState::DegradedDropping => {
            AtmObservabilityHealthState::Degraded
        }
        sc_observability_types::LoggingHealthState::Unavailable => {
            AtmObservabilityHealthState::Unavailable
        }
    }
}

fn map_maintenance_report(
    report: sc_observability_types::MaintenanceHealthReport,
) -> Result<AtmMaintenanceHealthReport, sc_error::Error> {
    Ok(AtmMaintenanceHealthReport {
        state: match report.state {
            sc_observability_types::MaintenanceWorkerState::Running => {
                AtmMaintenanceWorkerState::Running
            }
            sc_observability_types::MaintenanceWorkerState::Degraded => {
                AtmMaintenanceWorkerState::Degraded
            }
            sc_observability_types::MaintenanceWorkerState::Stopped => {
                AtmMaintenanceWorkerState::Stopped
            }
        },
        rotated_files_total: report.rotated_files_total.as_usize() as u64,
        pruned_files_total: report.pruned_files_total.as_usize() as u64,
        last_pass_at: report
            .last_pass_at
            .map(|timestamp| IsoTimestamp::from_str(&timestamp.to_string()))
            .transpose()
            .map_err(|_source| {
                atm_error::atm_observability_query_failed(
                    "shared maintenance timestamp could not be converted to ATM timestamp",
                )
            })?,
    })
}

/// Projects a shared diagnostic into ATM health.
pub fn map_diagnostic_summary(
    summary: sc_observability_types::DiagnosticSummary,
) -> AtmObservabilityDiagnostic {
    AtmObservabilityDiagnostic {
        code: summary.code.map(|code| {
            diagnostic_code(code.as_str().to_string())
                .expect("shared diagnostic codes must be non-empty")
        }),
        message: summary.message,
    }
}

/// Resolves the `ATM_LOG` override from an explicit environment source.
///
/// # Errors
/// Returns [`atm_error::atm_observability_bootstrap_failed`] when `ATM_LOG` holds an
/// unsupported value.
pub fn logger_level_override_from(
    env: &dyn EnvSource,
) -> Result<Option<RetainedLogLevel>, sc_error::Error> {
    match env.var(ATM_LOG_LEVEL_ENV) {
        Some(raw_value) => parse_logger_level(&raw_value),
        None => Ok(None),
    }
}

/// Parses an already-resolved `ATM_LOG` override value.
///
/// Values are matched case-insensitively after trimming; a blank value means
/// "no override" and yields `Ok(None)`.
///
/// # Errors
/// Returns [`atm_error::atm_observability_bootstrap_failed`] for any value other than
/// `trace`, `debug`, `info`, `warn`, `error`, or `off`.
pub fn parse_logger_level(value: &str) -> Result<Option<RetainedLogLevel>, sc_error::Error> {
    let raw_value = value.trim();
    if raw_value.is_empty() {
        return Ok(None);
    }

    match raw_value.to_ascii_lowercase().as_str() {
        "trace" => Ok(Some(RetainedLogLevel::Trace)),
        "debug" => Ok(Some(RetainedLogLevel::Debug)),
        "info" => Ok(Some(RetainedLogLevel::Info)),
        "warn" => Ok(Some(RetainedLogLevel::Warn)),
        "error" => Ok(Some(RetainedLogLevel::Error)),
        "off" => Ok(Some(RetainedLogLevel::Off)),
        _ => Err(atm_error::atm_observability_bootstrap_failed(format!(
            "invalid {ATM_LOG_LEVEL_ENV} value `{raw_value}`; use `trace`, `debug`, `info`, `warn`, `error`, or `off`"
        ))),
    }
}

/// Parses the test-only retained-sink health override.
pub fn retained_sink_fault_mode() -> Result<Option<RetainedSinkFaultMode>, sc_error::Error> {
    let Some(value) = std::env::var(ATM_RETAINED_SINK_FAULT_ENV)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };

    match value.as_str() {
        "degraded" => Ok(Some(RetainedSinkFaultMode::Degraded)),
        "unavailable" => Ok(Some(RetainedSinkFaultMode::Unavailable)),
        _ => Err(atm_error::atm_observability_bootstrap_failed(format!(
            "invalid {ATM_RETAINED_SINK_FAULT_ENV} value `{value}`; use `degraded` or `unavailable`"
        ))),
    }
}

#[cfg(test)]
mod otel_tests;
#[cfg(test)]
mod tests;
