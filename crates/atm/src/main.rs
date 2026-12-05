#[cfg(any(test, feature = "cli-surface-dump"))]
mod cli_surface;
mod commands;
mod composition;
mod constants;
mod observability;
mod output;
mod output_contract;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atm_core::error::AtmError;
use atm_core::error_codes::AtmErrorCode;
use atm_core::error_codes::AtmErrorCode::{
    BindPreflightFailed, CertificateOperationFailed, MessageIdConflict, MessageValidationFailed,
    PeerConfigValidationFailed, SelfAddressedSendInvalid,
};
use atm_core::home;
#[cfg(any(test, feature = "fault-injection"))]
use atm_core::observability::RetainedSinkFaultMode;
use atm_core::observability::{
    AtmLogQuery, AtmLogRecord, AtmLogSnapshot, AtmMaintenanceHealthReport,
    AtmMaintenanceWorkerState, AtmObservabilityDiagnostic, AtmObservabilityHealth,
    AtmObservabilityHealthState, CommandEvent, LogFieldMap, LogFieldMatch, LogLevelFilter,
    LogOrder, LogTailSession, ObservabilityPort, diagnostic_code, service_name,
    standard_level_for_outcome,
};
#[cfg(any(test, feature = "fault-injection"))]
use atm_observability::retained_sink_fault_mode as shared_retained_sink_fault_mode;
#[cfg(test)]
use atm_observability::{ATM_LOG_LEVEL_ENV, ATM_RETAINED_SINK_FAULT_ENV};
use atm_observability::{
    LogExport, RetainedLogLevel, logger_level_override as shared_logger_level_override,
    logger_root_for_log_dir as shared_logger_root_for_log_dir, prepare_retained_log,
};
use chrono::{DateTime, Utc};
#[cfg(any(test, feature = "cli-surface-dump"))]
use clap::CommandFactory;
use clap::Parser;
use clap::error::ErrorKind;
#[cfg(any(test, feature = "fault-injection"))]
use sc_observability::v2::LogSink;
#[cfg(any(test, feature = "fault-injection"))]
use sc_observability::v2::LoggerBuilder;
use sc_observability::v2::{ConsoleSink, Logger, LoggerConfig, SinkRegistration};
#[cfg(any(test, feature = "fault-injection"))]
use sc_observability::{JsonlFileSink, RetainedLogPolicy};
use sc_observability_types::{
    ActionName, Level, LevelFilter as SharedLevelFilter, LogEvent, LogQuery, OutcomeLabel,
    ProcessIdentity, QueryError, SchemaVersion, ServiceName, TargetCategory, Timestamp,
};
#[cfg(any(test, feature = "fault-injection"))]
use sc_observability_types::{SinkHealth, SinkHealthState};
use serde_json::Map;
use time::OffsetDateTime;
use tracing_subscriber::filter::LevelFilter as TracingLevelFilter;

const ATM_COMMAND_TARGET: &str = "atm.command";
const MAX_RETAINED_QUERY_RECORD_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsoleLogRoute {
    Disabled,
    Stderr,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    restore_default_sigpipe();
    let exit_code = match run().await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            exit_code_for_atm_error(&error)
        }
    };
    std::process::exit(exit_code);
}

/// Let Unix deliver a closed-pipe termination instead of allowing Rust's
/// `print!`/`println!` macros to panic after stdout returns `EPIPE`.
#[cfg(unix)]
fn restore_default_sigpipe() {
    // SAFETY: installing the process's documented default disposition for
    // SIGPIPE has no borrowed-pointer or lifetime requirements.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_default_sigpipe() {}

#[cfg(test)]
fn exit_code_for_error(error: &anyhow::Error) -> i32 {
    error
        .downcast_ref::<AtmError>()
        .map_or(1, exit_code_for_atm_error)
}

#[allow(
    clippy::too_many_lines,
    reason = "centralized stable CLI error-code mapping"
)]
fn exit_code_for_atm_error(error: &AtmError) -> i32 {
    if is_warning_or_internal_error(error.code()) {
        return 1;
    }
    if is_configuration_error(error.code()) {
        return 2;
    }
    match error.code() {
        PeerConfigValidationFailed | CertificateOperationFailed | BindPreflightFailed => 3,
        AtmErrorCode::IdentityUnavailable
        | AtmErrorCode::IdentityInvalid
        | AtmErrorCode::IdentityConflict
        | AtmErrorCode::MemberAlreadyExists
        | AtmErrorCode::MemberNotFound
        | AtmErrorCode::AddressParseFailed
        | AtmErrorCode::TeamUnavailable
        | AtmErrorCode::TeamInvalid
        | AtmErrorCode::TeamNotFound
        | AtmErrorCode::AgentNotFound
        | MessageValidationFailed
        | AtmErrorCode::TaskNotFound
        | AtmErrorCode::TaskAlreadyClosed
        | AtmErrorCode::TaskNotCounterparty
        | AtmErrorCode::TaskStaleCounterparty
        | AtmErrorCode::TaskMoveInvalid
        | AtmErrorCode::TaskMaxActiveReached
        | AtmErrorCode::HookModuleInvalid
        | AtmErrorCode::CronExprInvalid
        | AtmErrorCode::CronTriggerDelayInvalid
        | AtmErrorCode::HookRefused
        | MessageIdConflict
        | SelfAddressedSendInvalid
        | AtmErrorCode::EmptyNudgeTemplateBody
        | AtmErrorCode::CallerContextRequestInvalid
        | AtmErrorCode::AckInvalidState
        | AtmErrorCode::ClearInvalidState
        | AtmErrorCode::HelpTopicNotFound
        | AtmErrorCode::TestFakeTransportInjectionFailed => 3,
        AtmErrorCode::DaemonUnavailable
        | AtmErrorCode::RuntimeRootInvalid
        | AtmErrorCode::RuntimeBootstrapRefused
        | AtmErrorCode::SocketOverrideForbidden
        | AtmErrorCode::DaemonMayHaveExecuted
        | AtmErrorCode::DaemonLifecycleWedge
        | AtmErrorCode::DaemonLaunchGateRejected
        | AtmErrorCode::DaemonServingStateRejected
        | AtmErrorCode::DaemonStaleOwnerRecoveryFailed
        | AtmErrorCode::DaemonAutoStartFailed
        | AtmErrorCode::DaemonConnectionSaturated
        | AtmErrorCode::ClientDaemonVersionIncompatible
        | AtmErrorCode::DaemonAdvisorySessionAlreadyRegistered
        | AtmErrorCode::DaemonAdvisorySessionNotRegistered
        | AtmErrorCode::DaemonAdvisorySessionCleanupFailed
        | AtmErrorCode::WarningSqliteHealthDegraded => 4,
        AtmErrorCode::MailboxReadFailed
        | AtmErrorCode::MailboxWriteFailed
        | AtmErrorCode::MailboxLockFailed
        | AtmErrorCode::MailboxLockReadOnlyFilesystem
        | AtmErrorCode::MailboxLockTimeout => 5,
        AtmErrorCode::FilePolicyRejected | AtmErrorCode::FileReferenceRewriteFailed => 6,
        AtmErrorCode::ObservabilityEmitFailed
        | AtmErrorCode::ObservabilityQueryFailed
        | AtmErrorCode::ObservabilityFollowFailed
        | AtmErrorCode::ObservabilityHealthFailed
        | AtmErrorCode::ObservabilityBootstrapFailed
        | AtmErrorCode::ObservabilityHealthOk => 7,
        AtmErrorCode::SerializationFailed => 8,
        AtmErrorCode::WaitTimeout => 9,
        _ => 1,
    }
}

fn is_configuration_error(code: AtmErrorCode) -> bool {
    matches!(
        code,
        AtmErrorCode::ConfigHomeUnavailable
            | AtmErrorCode::AtmHomeUnresolved
            | AtmErrorCode::ConfigParseFailed
            | AtmErrorCode::ConfigRetiredHookMembersKey
            | AtmErrorCode::ConfigRetiredLegacyHookKeys
            | AtmErrorCode::ConfigTeamParseFailed
            | AtmErrorCode::ConfigTeamMissing
            | AtmErrorCode::TemplateLoadFailed
            | AtmErrorCode::TemplateRequiredVariableMissing
            | AtmErrorCode::TemplateVariableResolutionFailed
            | AtmErrorCode::TemplateRenderVerificationFailed
            | AtmErrorCode::TemplateIncludeUnresolved
    )
}

fn is_warning_or_internal_error(code: AtmErrorCode) -> bool {
    matches!(
        code,
        AtmErrorCode::WarningInvalidTeamMemberSkipped
            | AtmErrorCode::WarningMailboxRecordSkipped
            | AtmErrorCode::WarningMalformedAtmFieldIgnored
            | AtmErrorCode::WarningObservabilityHealthDegraded
            | AtmErrorCode::WarningOriginInboxEntrySkipped
            | AtmErrorCode::WarningMissingTeamConfigFallback
            | AtmErrorCode::WarningSendAlertStateDegraded
            | AtmErrorCode::WarningIdentityDrift
            | AtmErrorCode::WarningRosterDrift
            | AtmErrorCode::WarningBaselineMemberMissing
            | AtmErrorCode::WarningRestoreInProgress
            | AtmErrorCode::WarningStaleMailboxLock
            | AtmErrorCode::WarningHookSkipped
            | AtmErrorCode::WarningHookExecutionFailed
            | AtmErrorCode::PostSendPaneMissing
            | AtmErrorCode::PostSendTmuxSendFailed
            | AtmErrorCode::PostSendGraftUnavailable
            | AtmErrorCode::PostSendAdvisoryDeliveryFailed
            | AtmErrorCode::InternalError
    )
}

async fn run() -> Result<(), AtmError> {
    let cli = match commands::Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                error.print().map_err(|_source| {
                    AtmError::validation("failed to write ATM help/version output")
                })?;
                if error.kind() == ErrorKind::DisplayHelp {
                    let executable = std::env::current_exe().ok();
                    print!(
                        "{}",
                        commands::help::clap_help_footer(executable.as_deref())
                    );
                }
                return Ok(());
            }
            let validation_error = atm_core::error::AtmError::validation(error.to_string());
            observability::CliObservability::fallback()
                .report_fatal_error("parse", &validation_error);
            return Err(validation_error);
        }
    };

    if let Err(error) = init_tracing(cli.stderr_logs()) {
        let fallback = observability::CliObservability::fallback();
        fallback.report_fatal_error("bootstrap", &error);
        return Err(error);
    }

    let (observability, log_export) = match init_observability(cli.stderr_logs()) {
        Ok(initialized) => initialized,
        Err(error) => {
            let fallback = observability::CliObservability::fallback();
            fallback.report_fatal_error("bootstrap", &error);
            return Err(error);
        }
    };

    if let Ok(launch_cwd) = home::command_invocation_dir() {
        tracing::info!(launch_cwd = %launch_cwd.display(), "atm process started");
    }

    if let Ok(cwd) = home::command_invocation_dir()
        && let Ok(Some(config)) = atm_core::load_atm_config(&cwd)
        && let Some((code, message)) = atm_core::retired_hook_warning(&config)
    {
        eprintln!("warning [{code}]: {message}");
    }

    let result = match cli.run(&observability).await {
        Ok(()) => Ok(()),
        Err(error) => Err(report_and_map_service_error(&observability, error)),
    };
    // Every record above was flushed into the routed sinks; export the ones
    // queued for OTel before the process exits.
    log_export.shutdown(LOG_EXPORT_SHUTDOWN_BOUND).await;
    result
}

/// Prints the live CLI-surface tree in the requested `mode` (`json`,
/// `markdown`, `html`, or `missing-help`) to stdout. Called only by the
/// hidden parsed `atm __dump-cli-surface` command.
#[cfg(any(test, feature = "cli-surface-dump"))]
pub(crate) fn dump_cli_surface(mode: commands::CliSurfaceFormat) -> Result<(), AtmError> {
    let mut root = commands::Cli::command();
    // `Command::build()` finalizes derived properties (e.g. `num_args`,
    // default values) that clap otherwise only resolves lazily during
    // parsing. Introspection without this call would see stale/empty
    // values for those fields.
    root.build();
    match mode {
        commands::CliSurfaceFormat::Json => {
            let surface = cli_surface::command_surface_json(&root);
            let rendered = serde_json::to_string_pretty(&surface)
                .map_err(|_source| AtmError::validation("failed to render CLI-surface JSON"))?;
            println!("{rendered}");
            Ok(())
        }
        commands::CliSurfaceFormat::Markdown => {
            println!("{}", cli_surface::command_surface_markdown(&root));
            Ok(())
        }
        commands::CliSurfaceFormat::Html => {
            println!("{}", cli_surface::command_surface_html(&root));
            Ok(())
        }
        commands::CliSurfaceFormat::MissingHelp => {
            let missing = cli_surface::undocumented_public_args(&root);
            let rendered = serde_json::to_string_pretty(&missing).map_err(|_source| {
                AtmError::validation("failed to render undocumented CLI-argument JSON")
            })?;
            println!("{rendered}");
            Ok(())
        }
    }
}

fn report_and_map_service_error(
    observability: &observability::CliObservability,
    error: anyhow::Error,
) -> AtmError {
    match error.downcast::<AtmError>() {
        Ok(error) => {
            observability.report_fatal_error("service", &error);
            error
        }
        Err(error) => {
            let mapped =
                AtmError::validation(format!("ATM CLI command failed unexpectedly: {error}"));
            observability.report_fatal_error("service", &mapped);
            mapped
        }
    }
}

/// Upper bound on exporting queued OTel records at CLI exit, the same budget
/// the daemon shares across its providers at shutdown.
const LOG_EXPORT_SHUTDOWN_BOUND: std::time::Duration = std::time::Duration::from_secs(1);

/// Builds the CLI's retained logger routed to the destination the daemon uses
/// (`ATM_LOG_DESTINATION`, ADR-064 D4). The returned export must be shut down
/// before exit so queued OTel records are delivered.
/// Tells the operator the OTel export configuration is invalid. With
/// `--stderr-logs` the installed tracing subscriber prints it; otherwise no
/// subscriber exists yet, so it goes straight to stderr.
fn report_invalid_export_config(stderr_logs: bool) {
    const MESSAGE: &str = "OpenTelemetry export disabled: invalid ATM_OTEL_* or ATM_LOG_DESTINATION configuration; the CLI continues with file logging";
    if stderr_logs {
        tracing::warn!(code = "ATM_TELEMETRY_EXPORT_CONFIG_INVALID", "{MESSAGE}");
    } else {
        eprintln!("warning: ATM_TELEMETRY_EXPORT_CONFIG_INVALID: {MESSAGE}");
    }
}

fn init_observability(
    stderr_logs: bool,
) -> Result<(observability::CliObservability, LogExport), AtmError> {
    let log_dir = home::host_log_dir()?;
    let console_log_route = if stderr_logs {
        ConsoleLogRoute::Stderr
    } else {
        ConsoleLogRoute::Disabled
    };
    let service_name = ServiceName::new(constants::ATM_SERVICE_NAME).map_err(|_source| {
        AtmError::observability_bootstrap("failed to validate ATM service name")
    })?;
    let target_category = TargetCategory::new(ATM_COMMAND_TARGET).map_err(|_source| {
        AtmError::observability_bootstrap("failed to validate ATM observability target")
    })?;
    let log_export = LogExport::from_env(&atm_core::ProcessEnvSource);
    if log_export.config_invalid() {
        report_invalid_export_config(stderr_logs);
    }
    let (logger, active_log_path) = build_logger(
        &log_dir,
        console_log_route,
        &service_name,
        Some(&log_export),
    )?;

    Ok((
        observability::CliObservability::from_boxed_port(Box::new(ScObservabilityAdapter::new(
            logger,
            active_log_path,
            service_name,
            target_category,
        ))),
        log_export,
    ))
}

/// `export` selects the routed destination; `None` logs to the file only.
pub(crate) fn build_logger(
    log_dir: &Path,
    console_log_route: ConsoleLogRoute,
    service_name: &ServiceName,
    export: Option<&LogExport>,
) -> Result<(Logger, PathBuf), AtmError> {
    let destination = export.map_or(atm_core::LogDestination::File, LogExport::destination);
    // An OTel-only destination writes no JSONL, as in the daemon.
    let active_log_path = if destination == atm_core::LogDestination::Otel {
        log_dir.join(atm_observability::CANONICAL_LOG_FILE_NAME)
    } else {
        prepare_retained_log(log_dir)?
    };
    let mut config = LoggerConfig::default_for(
        service_name.clone(),
        shared_logger_root_for_log_dir(log_dir)?,
    );
    config.level = logger_level_override()?.unwrap_or(SharedLevelFilter::Info);
    // Make the retained file threshold explicit so lifecycle info! events stay
    // in the default retained log unless ATM_LOG overrides the level.
    // ATM CLI owns stdout/stderr UX by default; only opt into a shared
    // console sink when the CLI routing rule explicitly selects one.
    config.enable_console_sink = false;
    config.enable_file_sink = destination != atm_core::LogDestination::Otel;
    let mut builder = Logger::builder(config).map_err(map_init_error)?;
    if let Some(export) = export {
        export.register_sink(&mut builder);
    }
    if console_log_route == ConsoleLogRoute::Stderr {
        builder.register_sink(SinkRegistration::typed(Arc::new(ConsoleSink::stderr())));
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if let Some(mode) = retained_sink_fault_mode()? {
        register_retained_sink_fault(&mut builder, log_dir, mode)?;
    }
    let logger = builder.build().map_err(map_init_error)?;
    Ok((logger, active_log_path))
}

fn map_init_error(source: sc_observability_types::v2::InitError) -> AtmError {
    retain_shared_diagnostic_code(source.diagnostic().code.as_str());
    AtmError::observability_bootstrap("failed to initialize shared observability logger")
}

#[cfg(test)]
fn ensure_retained_log_ready(log_dir: &Path, active_log_path: &Path) -> Result<(), AtmError> {
    let prepared = prepare_retained_log(log_dir)?;
    debug_assert_eq!(prepared, active_log_path);
    Ok(())
}

#[cfg(any(test, feature = "fault-injection"))]
fn fault_injection_log_path(log_dir: &Path) -> PathBuf {
    log_dir.join("atm-fault-injection.log.jsonl")
}

fn init_tracing(stderr_logs: bool) -> Result<(), AtmError> {
    if !stderr_logs {
        return Ok(());
    }

    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(tracing_level_filter(
            logger_level_override()?.unwrap_or(SharedLevelFilter::Info),
        ))
        .without_time()
        .finish();

    tracing::subscriber::set_global_default(subscriber).map_err(|_source| {
        AtmError::observability_bootstrap("failed to initialize ATM tracing subscriber")
    })
}

fn logger_level_override() -> Result<Option<SharedLevelFilter>, AtmError> {
    shared_logger_level_override().map(|level| level.map(shared_level_filter))
}

fn shared_level_filter(level: RetainedLogLevel) -> SharedLevelFilter {
    match level {
        RetainedLogLevel::Trace => SharedLevelFilter::Trace,
        RetainedLogLevel::Debug => SharedLevelFilter::Debug,
        RetainedLogLevel::Info => SharedLevelFilter::Info,
        RetainedLogLevel::Warn => SharedLevelFilter::Warn,
        RetainedLogLevel::Error => SharedLevelFilter::Error,
        RetainedLogLevel::Off => SharedLevelFilter::Off,
    }
}

fn tracing_level_filter(level: SharedLevelFilter) -> TracingLevelFilter {
    match level {
        SharedLevelFilter::Trace => TracingLevelFilter::TRACE,
        SharedLevelFilter::Debug => TracingLevelFilter::DEBUG,
        SharedLevelFilter::Info => TracingLevelFilter::INFO,
        SharedLevelFilter::Warn => TracingLevelFilter::WARN,
        SharedLevelFilter::Error => TracingLevelFilter::ERROR,
        SharedLevelFilter::Off => TracingLevelFilter::OFF,
    }
}

#[cfg(any(test, feature = "fault-injection"))]
fn retained_sink_fault_mode() -> Result<Option<RetainedSinkFaultMode>, AtmError> {
    shared_retained_sink_fault_mode()
}

#[cfg(any(test, feature = "fault-injection"))]
fn register_retained_sink_fault(
    builder: &mut LoggerBuilder,
    log_dir: &Path,
    mode: RetainedSinkFaultMode,
) -> Result<(), AtmError> {
    let sink = Arc::new(
        JsonlFileSink::open(
            fault_injection_log_path(log_dir),
            RetainedLogPolicy::default(),
        )
        .map_err(map_init_error)?,
    );
    builder.register_sink(SinkRegistration::typed(Arc::new(
        RetainedSinkHealthOverride::new(sink, mode),
    )));
    Ok(())
}

#[cfg(any(test, feature = "fault-injection"))]
struct RetainedSinkHealthOverride {
    inner: Arc<dyn LogSink>,
    mode: RetainedSinkFaultMode,
}

#[cfg(any(test, feature = "fault-injection"))]
impl RetainedSinkHealthOverride {
    fn new(inner: Arc<dyn LogSink>, mode: RetainedSinkFaultMode) -> Self {
        Self { inner, mode }
    }

    fn forced_state(&self) -> SinkHealthState {
        match self.mode {
            RetainedSinkFaultMode::Degraded => SinkHealthState::DegradedDropping,
            RetainedSinkFaultMode::Unavailable => SinkHealthState::Unavailable,
        }
    }
}

#[cfg(any(test, feature = "fault-injection"))]
impl LogSink for RetainedSinkHealthOverride {
    fn write(
        &self,
        event: &sc_observability_types::LogEvent,
    ) -> Result<(), sc_observability_types::v2::LogSinkError> {
        self.inner.write(event)
    }

    fn flush(&self) -> Result<(), sc_observability_types::v2::LogSinkError> {
        self.inner.flush()
    }

    fn health(&self) -> SinkHealth {
        let mut health = self.inner.health();
        health.state = self.forced_state();
        health
    }
}

struct ScObservabilityAdapter {
    logger: Logger,
    active_log_path: PathBuf,
    service_name: ServiceName,
    target_category: TargetCategory,
}

impl ScObservabilityAdapter {
    fn new(
        logger: Logger,
        active_log_path: PathBuf,
        service_name: ServiceName,
        target_category: TargetCategory,
    ) -> Self {
        Self {
            logger,
            active_log_path,
            service_name,
            target_category,
        }
    }

    #[cfg(test)]
    fn shutdown(self) -> sc_observability_types::LoggingHealthReport {
        // Fault fixtures inspect the native health report after either outcome.
        let _shutdown_result = self.logger.shutdown();
        self.logger.health()
    }

    #[cfg(test)]
    fn flush(&self) -> Result<(), AtmError> {
        self.logger.flush().map_err(map_flush_error)
    }
}

impl atm_core::boundary::sealed::Sealed for ScObservabilityAdapter {}

impl ObservabilityPort for ScObservabilityAdapter {
    fn emit(&self, event: CommandEvent) -> Result<(), AtmError> {
        // The CLI is a short-lived synchronous caller, so per-command flush is
        // the explicit durability barrier here. Do not reuse this adapter as a
        // daemon or async runtime logger without revisiting that contract.
        let event = map_command_event(&self.service_name, &self.target_category, event)?;
        self.logger.log(event).map_err(map_log_error)?;
        self.logger.flush().map_err(map_flush_error)
    }

    fn query(&self, req: AtmLogQuery) -> Result<AtmLogSnapshot, AtmError> {
        let query = map_query(&self.service_name, &self.target_category, req)?;
        let snapshot = self.logger.query(&query).map_err(map_query_error)?;
        map_snapshot(snapshot)
    }

    fn follow(&self, req: AtmLogQuery) -> Result<LogTailSession, AtmError> {
        let query = map_query(&self.service_name, &self.target_category, req)?;
        let mut session = self
            .logger
            .follow(query)
            .map_err(|source| map_follow_error("start", source))?;
        Ok(LogTailSession::from_poller(move || {
            let snapshot = session
                .poll()
                .map_err(|source| map_follow_error("poll", source))?;
            map_snapshot(snapshot)
        }))
    }

    fn health(&self) -> Result<AtmObservabilityHealth, AtmError> {
        let report = self.logger.health();
        let query_state = report
            .query
            .as_ref()
            .map(|query| map_query_state(query.state));
        let query_diagnostic = report
            .query
            .as_ref()
            .and_then(|query| query.last_error.clone().map(map_diagnostic_summary));
        let diagnostic = report
            .last_error
            .clone()
            .map(map_diagnostic_summary)
            .or(query_diagnostic);
        let detail = Some(build_logging_health_detail(&report, diagnostic.as_ref()));
        Ok(AtmObservabilityHealth {
            active_log_path: Some(self.active_log_path.clone()),
            logging_state: map_logging_state(report.state),
            query_state,
            maintenance: report.maintenance.map(map_maintenance_report).transpose()?,
            diagnostic,
            jsonl: Default::default(),
            timeline: Default::default(),
            degraded: Vec::new(),
            export: None,
            detail,
        })
    }
}

fn map_log_error(source: sc_observability_types::v2::EventError) -> AtmError {
    map_log_error_with_code(Some(source.diagnostic().code.as_str()))
}

fn map_log_error_with_code(code: Option<&str>) -> AtmError {
    let code = code.unwrap_or("SC_OBSERVABILITY_LOGGER_UNKNOWN_FAILURE");
    AtmError::observability_emit(format!(
        "shared observability log admission failed ({code})"
    ))
}

fn map_flush_error(source: sc_observability_types::v2::FlushError) -> AtmError {
    AtmError::observability_emit(format!(
        "shared observability durability flush failed ({})",
        source.diagnostic().code.as_str()
    ))
}

fn build_logging_health_detail(
    report: &sc_observability_types::LoggingHealthReport,
    diagnostic: Option<&AtmObservabilityDiagnostic>,
) -> String {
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
        parts.push(format!(
            "maintenance state={} rotated_files_total={} pruned_files_total={} last_pass_at={}",
            maintenance_state_label(maintenance.state),
            maintenance.rotated_files_total,
            maintenance.pruned_files_total,
            maintenance
                .last_pass_at
                .map(|timestamp| timestamp.into_inner().to_string())
                .unwrap_or_else(|| "never".to_string())
        ));
    }
    parts.join(" | ")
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

fn map_maintenance_report(
    report: sc_observability_types::MaintenanceHealthReport,
) -> Result<AtmMaintenanceHealthReport, AtmError> {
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
            .map(map_timestamp_back)
            .transpose()
            .map_err(|_source| {
                AtmError::observability_health(
                    "failed to project shared maintenance timestamp into ATM health",
                )
            })?,
    })
}

fn build_command_event_fields(event: &CommandEvent) -> Map<String, serde_json::Value> {
    let mut fields = Map::new();
    fields.insert(
        "command".to_string(),
        serde_json::Value::String(event.command.to_string()),
    );
    if let Some(error_code) = event.error_code {
        fields.insert(
            "code".to_string(),
            serde_json::Value::String(error_code.to_string()),
        );
    }
    atm_core::observability::sanitize_retained_fields(fields)
}

fn map_command_event(
    service_name: &ServiceName,
    target_category: &TargetCategory,
    event: CommandEvent,
) -> Result<LogEvent, AtmError> {
    let schema_version =
        SchemaVersion::new(sc_observability_types::constants::OBSERVATION_ENVELOPE_VERSION)
            .map_err(|_source| {
                AtmError::observability_emit("failed to validate ATM observability schema version")
            })?;
    let fields = build_command_event_fields(&event);
    let action = ActionName::new(event.action.as_str()).map_err(|_source| {
        AtmError::observability_emit("failed to validate ATM observability action")
    })?;
    let outcome = OutcomeLabel::new(event.outcome.as_str()).map_err(|_source| {
        AtmError::observability_emit("failed to validate ATM observability outcome")
    })?;
    Ok(LogEvent {
        version: schema_version,
        timestamp: Timestamp::now_utc(),
        level: level_for_outcome(event.outcome.as_str()),
        service: service_name.clone(),
        target: target_category.clone(),
        action,
        message: event.error_message,
        identity: ProcessIdentity::default(),
        trace: None,
        request_id: None,
        correlation_id: None,
        outcome: Some(outcome),
        diagnostic: None,
        state_transition: None,
        fields,
    })
}

fn map_query(
    service_name: &ServiceName,
    target_category: &TargetCategory,
    req: AtmLogQuery,
) -> Result<LogQuery, AtmError> {
    let field_matches = req
        .field_matches
        .into_iter()
        .map(map_field_match)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(LogQuery {
        service: Some(service_name.clone()),
        levels: req.levels.into_iter().map(map_level).collect(),
        target: Some(target_category.clone()),
        action: None,
        request_id: None,
        correlation_id: None,
        since: req.since.map(map_timestamp).transpose()?,
        until: req.until.map(map_timestamp).transpose()?,
        field_matches,
        limit: req.limit,
        order: map_order(req.order),
    })
}

fn map_field_match(
    field_match: LogFieldMatch,
) -> Result<sc_observability_types::LogFieldMatch, AtmError> {
    let key = field_match.key.as_str().to_string();
    let value = serde_json::to_value(&field_match.value).map_err(|_source| {
        AtmError::observability_query("failed to encode ATM log field match value")
    })?;

    Ok(sc_observability_types::LogFieldMatch::equals(key, value))
}

fn map_snapshot(snapshot: sc_observability_types::LogSnapshot) -> Result<AtmLogSnapshot, AtmError> {
    let records = snapshot.events.into_iter().try_fold(
        Vec::new(),
        |mut records, event| -> Result<Vec<AtmLogRecord>, AtmError> {
            if let Some(record) = map_record(event)? {
                records.push(record);
            }
            Ok(records)
        },
    )?;
    Ok(AtmLogSnapshot {
        records,
        truncated: snapshot.truncated,
    })
}

fn map_record(event: LogEvent) -> Result<Option<AtmLogRecord>, AtmError> {
    let encoded = serde_json::to_vec(&event).map_err(|_source| {
        AtmError::observability_query("failed to encode shared retained log event")
    })?;
    if encoded.len() > MAX_RETAINED_QUERY_RECORD_BYTES {
        tracing::warn!(
            bytes = encoded.len(),
            max_bytes = MAX_RETAINED_QUERY_RECORD_BYTES,
            service = %event.service,
            target = %event.target,
            action = %event.action,
            "dropping oversized retained log record during ATM projection"
        );
        return Ok(None);
    }
    let fields = serde_json::from_value::<LogFieldMap>(serde_json::Value::Object(event.fields))
        .map_err(|_source| {
            AtmError::observability_query("failed to project shared log fields into ATM types")
        })?;
    Ok(Some(AtmLogRecord {
        timestamp: map_timestamp_back(event.timestamp)?,
        level: map_level_back(event.level),
        service: service_name(event.service.as_str().to_string())?,
        target: Some(event.target.to_string()),
        action: Some(event.action.to_string()),
        message: event.message,
        fields,
    }))
}

fn map_timestamp(timestamp: atm_core::types::IsoTimestamp) -> Result<Timestamp, AtmError> {
    let datetime = timestamp.into_inner();
    let nanos = datetime.timestamp_nanos_opt().ok_or_else(|| {
        AtmError::observability_query("ATM timestamp could not be converted to nanoseconds")
    })?;
    let offset = OffsetDateTime::from_unix_timestamp_nanos(nanos.into()).map_err(|_source| {
        AtmError::observability_query("failed to convert ATM timestamp to shared timestamp")
    })?;
    Ok(Timestamp::from(offset))
}

fn map_timestamp_back(timestamp: Timestamp) -> Result<atm_core::types::IsoTimestamp, AtmError> {
    let offset: OffsetDateTime = timestamp.into();
    let datetime = DateTime::<Utc>::from_timestamp(offset.unix_timestamp(), offset.nanosecond())
        .ok_or_else(|| {
            AtmError::observability_query(
                "shared observability timestamp could not be converted to chrono",
            )
        })?;
    Ok(datetime.into())
}

fn map_level(level: LogLevelFilter) -> Level {
    match level {
        LogLevelFilter::Trace => Level::Trace,
        LogLevelFilter::Debug => Level::Debug,
        LogLevelFilter::Info => Level::Info,
        LogLevelFilter::Warn => Level::Warn,
        LogLevelFilter::Error => Level::Error,
    }
}

fn map_level_back(level: Level) -> LogLevelFilter {
    match level {
        Level::Trace => LogLevelFilter::Trace,
        Level::Debug => LogLevelFilter::Debug,
        Level::Info => LogLevelFilter::Info,
        Level::Warn => LogLevelFilter::Warn,
        Level::Error => LogLevelFilter::Error,
    }
}

fn map_order(order: LogOrder) -> sc_observability_types::LogOrder {
    match order {
        LogOrder::NewestFirst => sc_observability_types::LogOrder::NewestFirst,
        LogOrder::OldestFirst => sc_observability_types::LogOrder::OldestFirst,
    }
}

fn map_logging_state(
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

fn map_query_state(state: sc_observability_types::QueryHealthState) -> AtmObservabilityHealthState {
    match state {
        sc_observability_types::QueryHealthState::Healthy => AtmObservabilityHealthState::Healthy,
        sc_observability_types::QueryHealthState::Degraded => AtmObservabilityHealthState::Degraded,
        sc_observability_types::QueryHealthState::Unavailable => {
            AtmObservabilityHealthState::Unavailable
        }
    }
}

fn level_for_outcome(outcome: &str) -> Level {
    if matches!(
        outcome,
        "initial_miss"
            | "retry_attempt"
            | "pending"
            | "connected"
            | "acquired"
            | "launched"
            | "spawn_requested"
            | "publish_wait_started"
            | "publish_wait_continuing"
            | "auto_started"
    ) {
        return Level::Debug;
    }
    match standard_level_for_outcome(outcome) {
        atm_core::observability::Level::Trace => Level::Trace,
        atm_core::observability::Level::Debug => Level::Debug,
        atm_core::observability::Level::Info => Level::Info,
        atm_core::observability::Level::Warn => Level::Warn,
        atm_core::observability::Level::Error => Level::Error,
    }
}

fn map_query_error(source: QueryError) -> AtmError {
    retain_shared_diagnostic_code(source.diagnostic().code.as_str());
    AtmError::observability_query("shared observability query failed")
}

fn map_follow_error(phase: &str, source: QueryError) -> AtmError {
    retain_shared_diagnostic_code(source.diagnostic().code.as_str());
    AtmError::observability_follow(format!("shared observability follow {phase} failed"))
}

fn retain_shared_diagnostic_code(code: &str) {
    tracing::debug!(target: "atm.observability", diagnostic_code = code, "shared observability failure");
}

fn map_diagnostic_summary(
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

#[cfg(test)]
pub(crate) fn new_adapter_port(
    home_dir: &std::path::Path,
    stderr_logs: bool,
) -> Result<Box<dyn ObservabilityPort + Send + Sync>, AtmError> {
    let service_name = ServiceName::new(constants::ATM_SERVICE_NAME).map_err(|_source| {
        AtmError::observability_bootstrap("failed to validate ATM service name")
    })?;
    let target_category = TargetCategory::new(ATM_COMMAND_TARGET).map_err(|_source| {
        AtmError::observability_bootstrap("failed to validate ATM observability target")
    })?;
    let console_log_route = if stderr_logs {
        ConsoleLogRoute::Stderr
    } else {
        ConsoleLogRoute::Disabled
    };
    let test_log_dir = resolve_adapter_log_dir(home_dir)?;
    let (logger, active_log_path) =
        build_logger(&test_log_dir, console_log_route, &service_name, None)?;
    Ok(Box::new(ScObservabilityAdapter::new(
        logger,
        active_log_path,
        service_name,
        target_category,
    )))
}

#[cfg(test)]
fn resolve_adapter_log_dir(_home_dir: &Path) -> Result<PathBuf, AtmError> {
    match home::host_log_dir() {
        Ok(log_dir) => Ok(log_dir),
        #[cfg(test)]
        Err(error) if error.code() == AtmErrorCode::ConfigHomeUnavailable => {
            Ok(home::host_log_dir_from_home(_home_dir))
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod adapter_tests {
    #[test]
    fn hook_and_cron_codes_map_to_documented_exit_codes() {
        use atm_core::error::{AtmError, AtmErrorCode};
        for (code, expected) in [
            (AtmErrorCode::HookModuleInvalid, 3),
            (AtmErrorCode::CronExprInvalid, 3),
            (AtmErrorCode::HookRefused, 3),
            (AtmErrorCode::HookExit, 1),
            (AtmErrorCode::HookTimeout, 1),
            (AtmErrorCode::HookMalformed, 1),
        ] {
            assert_eq!(
                super::exit_code_for_atm_error(&AtmError::new(code, "hook error")),
                expected
            );
        }
    }
    use anyhow::anyhow;
    use atm_core::error::{AtmError, AtmErrorCode};
    use atm_core::observability::{LogMode, ObservabilityPort};
    use atm_core::test_support::{EnvGuard, FakeEnvSource};
    use sc_observability_types::{
        ErrorCode, ErrorContext, LevelFilter as SharedLevelFilter, Remediation,
    };
    use serial_test::serial;
    use tempfile::TempDir;
    use tracing_subscriber::filter::LevelFilter as TracingLevelFilter;

    use super::{
        ATM_LOG_LEVEL_ENV, ATM_RETAINED_SINK_FAULT_ENV, ConsoleLogRoute, ScObservabilityAdapter,
        build_logger, ensure_retained_log_ready, exit_code_for_atm_error, exit_code_for_error,
        init_observability, level_for_outcome, map_flush_error, map_follow_error, map_init_error,
        map_log_error, map_log_error_with_code, map_query_error, tracing_level_filter,
    };

    fn command_event() -> atm_core::observability::CommandEvent {
        atm_core::observability::CommandEvent {
            command: "bc3",
            action: atm_core::observability::action_name("bc3.matrix"),
            outcome: atm_core::observability::outcome_label("sent"),
            team: "test-team".parse().expect("team"),
            agent: "sender-a".parse().expect("agent"),
            sender: "sender-a".parse().expect("agent"),
            message_id: None,
            requires_ack: false,
            dry_run: false,
            task_id: None,
            error_code: None,
            error_message: None,
        }
    }

    #[test]
    #[serial(env)]
    fn retained_sink_fault_matrix_exercises_health_query_flush_and_shutdown() {
        for (mode, expected_state) in [
            (
                "degraded",
                atm_core::observability::AtmObservabilityHealthState::Degraded,
            ),
            (
                "unavailable",
                atm_core::observability::AtmObservabilityHealthState::Unavailable,
            ),
        ] {
            let tempdir = TempDir::new().expect("tempdir");
            let log_dir = tempdir.path().join("logs");
            let service_name = sc_observability_types::ServiceName::new("atm").expect("service");
            let target =
                sc_observability_types::TargetCategory::new("atm.command").expect("target");
            let _env = EnvGuard::set_many([
                (ATM_LOG_LEVEL_ENV, Some("trace")),
                (ATM_RETAINED_SINK_FAULT_ENV, Some(mode)),
            ]);
            let (logger, active_log_path) =
                build_logger(&log_dir, ConsoleLogRoute::Disabled, &service_name, None)
                    .expect("fault-injection logger");
            let adapter =
                ScObservabilityAdapter::new(logger, active_log_path, service_name, target);

            let health = adapter.health().expect("health projection");
            assert_eq!(health.logging_state, expected_state, "mode={mode}");
            assert!(
                health
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("writer_state=running")),
                "mode={mode} health detail={:?}",
                health.detail
            );
            adapter.emit(command_event()).expect("fault matrix emit");
            adapter.flush().expect("fault matrix flush");
            let snapshot = adapter
                .query(atm_core::observability::AtmLogQuery {
                    mode: LogMode::Snapshot,
                    levels: Vec::new(),
                    field_matches: Vec::new(),
                    since: None,
                    until: None,
                    limit: Some(10),
                    order: atm_core::observability::LogOrder::NewestFirst,
                })
                .expect("fault matrix query");
            assert_eq!(snapshot.records.len(), 1, "mode={mode}");
            let stopped = adapter.shutdown();
            assert_eq!(
                stopped.state,
                sc_observability_types::LoggingHealthState::Unavailable,
                "mode={mode} shutdown state"
            );
        }
    }

    fn context(code: &'static str) -> Box<ErrorContext> {
        Box::new(ErrorContext::new(
            ErrorCode::new_static(code),
            "synthetic failure",
            Remediation::recoverable("retry", ["inspect health"]),
        ))
    }

    #[test]
    fn typed_failure_mappings_match_literal_historical_matrix() {
        fn assert_contract(
            error: &AtmError,
            code: AtmErrorCode,
            message: &str,
            remediation: &str,
            serialized: &str,
        ) {
            assert_eq!(error.code(), code);
            assert_eq!(error.message(), message);
            assert_eq!(error.remediation(), remediation);
            assert_eq!(error.cause(), None);
            assert_eq!(error.to_string(), message);
            let expected_value: serde_json::Value =
                serde_json::from_str(serialized).expect("historical error JSON");
            let actual_serialized = serde_json::to_string(error).expect("stable error JSON");
            let actual_value: serde_json::Value =
                serde_json::from_str(&actual_serialized).expect("actual error JSON");
            assert_eq!(actual_value, expected_value);
            assert_eq!(actual_serialized, serialized);
        }

        let init = map_init_error(sc_observability_types::v2::InitError::Runtime {
            context: context("SC_TEST_INIT_FAILURE"),
        });
        assert_contract(
            &init,
            AtmErrorCode::ObservabilityBootstrapFailed,
            "failed to initialize shared observability logger\n  Recovery: Check the retained-log directory and file permissions, then restart the daemon.",
            "Check the retained-log directory and file permissions, then restart the daemon.",
            r#"{"code":"ATM_OBSERVABILITY_BOOTSTRAP_FAILED","message":"failed to initialize shared observability logger\n  Recovery: Check the retained-log directory and file permissions, then restart the daemon."}"#,
        );

        let log = map_log_error(sc_observability_types::v2::EventError::Routing {
            context: context("SC_TEST_WRITER_DEGRADED"),
        });
        assert_contract(
            &log,
            AtmErrorCode::ObservabilityEmitFailed,
            "shared observability log admission failed (SC_TEST_WRITER_DEGRADED)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            r#"{"code":"ATM_OBSERVABILITY_EMIT_FAILED","message":"shared observability log admission failed (SC_TEST_WRITER_DEGRADED)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure."}"#,
        );

        let invalid = map_log_error(sc_observability_types::v2::EventError::Validation {
            context: context("SC_TEST_INVALID_EVENT"),
        });
        assert_contract(
            &invalid,
            AtmErrorCode::ObservabilityEmitFailed,
            "shared observability log admission failed (SC_TEST_INVALID_EVENT)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            r#"{"code":"ATM_OBSERVABILITY_EMIT_FAILED","message":"shared observability log admission failed (SC_TEST_INVALID_EVENT)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure."}"#,
        );

        let stopped = map_log_error(sc_observability_types::v2::EventError::Routing {
            context: context("SC_TEST_SHUTDOWN_TIMEOUT"),
        });
        assert_contract(
            &stopped,
            AtmErrorCode::ObservabilityEmitFailed,
            "shared observability log admission failed (SC_TEST_SHUTDOWN_TIMEOUT)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            r#"{"code":"ATM_OBSERVABILITY_EMIT_FAILED","message":"shared observability log admission failed (SC_TEST_SHUTDOWN_TIMEOUT)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure."}"#,
        );

        let flush = map_flush_error(sc_observability_types::v2::FlushError::Drain {
            context: context("SC_TEST_FLUSH_FAILURE"),
        });
        assert_contract(
            &flush,
            AtmErrorCode::ObservabilityEmitFailed,
            "shared observability durability flush failed (SC_TEST_FLUSH_FAILURE)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            r#"{"code":"ATM_OBSERVABILITY_EMIT_FAILED","message":"shared observability durability flush failed (SC_TEST_FLUSH_FAILURE)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure."}"#,
        );

        let query = map_query_error(sc_observability_types::QueryError::Shutdown);
        assert_contract(
            &query,
            AtmErrorCode::ObservabilityQueryFailed,
            "shared observability query failed\n  Recovery: Check the retained-log path and permissions before retrying the log operation.",
            "Check the retained-log path and permissions before retrying the log operation.",
            r#"{"code":"ATM_OBSERVABILITY_QUERY_FAILED","message":"shared observability query failed\n  Recovery: Check the retained-log path and permissions before retrying the log operation."}"#,
        );

        let follow = map_follow_error("poll", sc_observability_types::QueryError::Shutdown);
        assert_contract(
            &follow,
            AtmErrorCode::ObservabilityFollowFailed,
            "shared observability follow poll failed\n  Recovery: Check the retained-log path and permissions before retrying the log operation.",
            "Check the retained-log path and permissions before retrying the log operation.",
            r#"{"code":"ATM_OBSERVABILITY_FOLLOW_FAILED","message":"shared observability follow poll failed\n  Recovery: Check the retained-log path and permissions before retrying the log operation."}"#,
        );

        let unknown = map_log_error_with_code(None);
        assert_contract(
            &unknown,
            AtmErrorCode::ObservabilityEmitFailed,
            "shared observability log admission failed (SC_OBSERVABILITY_LOGGER_UNKNOWN_FAILURE)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
            r#"{"code":"ATM_OBSERVABILITY_EMIT_FAILED","message":"shared observability log admission failed (SC_OBSERVABILITY_LOGGER_UNKNOWN_FAILURE)\n  Recovery: Retry the operation; if it persists, inspect daemon health for a logger or lock failure."}"#,
        );
    }

    #[test]
    fn unknown_outcome_maps_to_warn() {
        assert_eq!(
            level_for_outcome("future-outcome"),
            sc_observability_types::Level::Warn
        );
    }

    #[test]
    fn level_for_outcome_matches_documented_outcomes() {
        let cases = [
            ("ok", sc_observability_types::Level::Info),
            ("sent", sc_observability_types::Level::Info),
            ("dry_run", sc_observability_types::Level::Info),
            ("initial_miss", sc_observability_types::Level::Debug),
            ("retry_attempt", sc_observability_types::Level::Debug),
            ("pending", sc_observability_types::Level::Debug),
            ("connected", sc_observability_types::Level::Debug),
            ("acquired", sc_observability_types::Level::Debug),
            ("launched", sc_observability_types::Level::Debug),
            ("spawn_requested", sc_observability_types::Level::Debug),
            ("publish_wait_started", sc_observability_types::Level::Debug),
            (
                "publish_wait_continuing",
                sc_observability_types::Level::Debug,
            ),
            ("auto_started", sc_observability_types::Level::Debug),
            ("timeout", sc_observability_types::Level::Warn),
            ("error", sc_observability_types::Level::Error),
            ("failed", sc_observability_types::Level::Error),
        ];

        for (outcome, expected) in cases {
            assert_eq!(level_for_outcome(outcome), expected, "outcome={outcome}");
        }
    }

    #[test]
    fn logger_level_override_accepts_debug() {
        let env = FakeEnvSource::new([(ATM_LOG_LEVEL_ENV, Some("debug"))]);

        assert_eq!(
            atm_observability::logger_level_override_from(&env).expect("override"),
            Some(atm_observability::RetainedLogLevel::Debug)
        );
    }

    #[test]
    fn logger_level_override_rejects_invalid_values() {
        let env = FakeEnvSource::new([(ATM_LOG_LEVEL_ENV, Some("verbose"))]);

        let error =
            atm_observability::logger_level_override_from(&env).expect_err("invalid override");

        assert!(
            error
                .to_string()
                .contains("invalid ATM_LOG value `verbose`"),
            "{error}"
        );
    }

    #[test]
    fn tracing_level_filter_maps_off() {
        assert_eq!(
            tracing_level_filter(SharedLevelFilter::Off),
            TracingLevelFilter::OFF
        );
    }

    #[test]
    #[serial(env)]
    fn init_observability_fails_closed_when_atm_log_dir_is_invalid() {
        let tempdir = TempDir::new().expect("tempdir");
        let _env = EnvGuard::set_many([
            ("ATM_LOG", Some("info")),
            ("ATM_LOG_DIR", Some("relative/logs")),
            ("HOME", Some(tempdir.path().to_str().expect("utf8 path"))),
        ]);

        let error = init_observability(false).expect_err("invalid ATM_LOG_DIR should fail closed");
        assert!(error.is_config());
        assert!(error.message().contains("absolute path"));
    }

    #[test]
    fn retained_log_open_failure_preserves_the_os_error() {
        let tempdir = TempDir::new().expect("tempdir");
        let log_dir = tempdir.path().join("logs");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let active_log_path = log_dir.join("atm.log.jsonl");
        std::fs::create_dir(&active_log_path).expect("non-appendable log path");
        let expected = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&active_log_path)
            .expect_err("directory must not be appendable")
            .to_string();

        let error = ensure_retained_log_ready(&log_dir, &active_log_path)
            .expect_err("retained log open must fail closed");

        assert!(error.is_observability_bootstrap());
        assert!(
            error
                .message()
                .contains(&active_log_path.display().to_string())
        );
        assert!(error.message().contains(&expected), "{error}");
    }

    #[test]
    fn retained_log_directory_failure_preserves_the_os_error() {
        let tempdir = TempDir::new().expect("tempdir");
        let blocked_parent = tempdir.path().join("blocked-parent");
        std::fs::write(&blocked_parent, "not a directory").expect("blocked parent");
        let log_dir = blocked_parent.join("logs");
        let expected = std::fs::create_dir_all(&log_dir)
            .expect_err("child of a regular file must not be a directory")
            .to_string();

        let error = ensure_retained_log_ready(&log_dir, &log_dir.join("atm.log.jsonl"))
            .expect_err("retained log directory creation must fail closed");

        assert!(error.is_observability_bootstrap());
        assert!(error.message().contains(&log_dir.display().to_string()));
        assert!(error.message().contains(&expected), "{error}");
    }

    #[test]
    fn exit_code_categories_map_to_distinct_values() {
        assert_eq!(
            exit_code_for_atm_error(&AtmError::home_directory_unavailable()),
            2
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::validation("bad input")),
            3
        );
        for code in [
            AtmErrorCode::TaskNotFound,
            AtmErrorCode::TaskAlreadyClosed,
            AtmErrorCode::TaskNotCounterparty,
            AtmErrorCode::TaskStaleCounterparty,
            AtmErrorCode::TaskMoveInvalid,
            AtmErrorCode::TaskMaxActiveReached,
        ] {
            assert_eq!(exit_code_for_atm_error(&AtmError::new(code, "rejected")), 3);
        }
        assert_eq!(
            exit_code_for_atm_error(&AtmError::new(
                AtmErrorCode::TaskAlreadyActive,
                "already active"
            )),
            1
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::new(
                AtmErrorCode::TemplateLoadFailed,
                "template unavailable"
            )),
            2
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::new(
                AtmErrorCode::TemplateIncludeUnresolved,
                "template include unavailable"
            )),
            2
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::new(
                AtmErrorCode::TemplateRenderVerificationFailed,
                "template verification failed"
            )),
            2
        );
        for code in [
            AtmErrorCode::TemplateRequiredVariableMissing,
            AtmErrorCode::TemplateVariableResolutionFailed,
        ] {
            assert_eq!(
                exit_code_for_atm_error(&AtmError::new(code, "template rejected")),
                2
            );
        }
        assert_eq!(
            exit_code_for_atm_error(&AtmError::daemon_unavailable("daemon down")),
            4
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::mailbox_lock("locked")),
            5
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::file_policy("blocked")),
            6
        );
        assert_eq!(
            exit_code_for_atm_error(&AtmError::observability_emit("emit failed")),
            7
        );
    }

    #[test]
    fn non_atm_errors_fall_back_to_exit_code_one() {
        let error = anyhow!("plain anyhow failure");
        assert_eq!(exit_code_for_error(&error), 1);
    }
}
