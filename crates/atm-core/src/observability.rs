//! ATM-owned observability boundary and projected log/health types.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::Error as DeError;
use serde::ser::{Error as SerError, SerializeMap};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use tracing::warn;

use crate::error::{AtmError, AtmErrorCode};
use crate::observability_counters::{JsonlDiagnosticCounters, TimelineDiagnosticCounters};
use crate::protocol::RequestId;
use crate::schema::AtmMessageId;
use crate::types::{AgentName, IsoTimestamp, TaskId, TeamName};

/// Canonical retained event file shared by daemon and CLI projections.
pub const CANONICAL_LOG_FILE_NAME: &str = "atm.log.jsonl";
/// AW.4's dedicated graft fallback satellite file.
pub const GRAFT_FALLBACK_LOG_FILE_NAME: &str = "atm-graft-fallback.jsonl";

/// The redaction boundary shared by retained-log producers.
pub const RETAINED_FIELD_ALLOWLIST: &[&str] = &[
    "ts",
    "level",
    "component",
    "code",
    "cron_diagnostic",
    "command",
    "action",
    "correlation_id",
    "outcome",
    "elapsed_ms",
    "queue_wait_ms",
    "run_time_ms",
    "queue_depth",
    "attempt",
    "strategy",
    "endpoint_kind",
    "failure_class",
    "refresh_error_code",
    "error_layer",
    "origin",
    "shutdown_timed_out",
    "emitted",
    "dropped_full",
    "dropped_timeout",
    "dropped_failure",
    "dropped_shutdown",
];

/// Removes fields that are not permitted to reach retained diagnostics.
pub fn sanitize_retained_fields(mut fields: Map<String, Value>) -> Map<String, Value> {
    fields.retain(|key, _| RETAINED_FIELD_ALLOWLIST.contains(&key.as_str()));
    if let Some(value) = fields.get_mut("cron_diagnostic") {
        *value = value.as_str().map_or(Value::Null, |text| {
            Value::String(redact_cron_diagnostic(text))
        });
    }
    fields
}

/// Masks recognized credential assignments and bearer values in cron diagnostics.
/// Other arbitrary secret formats cannot be recognized automatically.
pub fn redact_cron_diagnostic(text: &str) -> String {
    let mut result = text.to_owned();
    for key in [
        "token",
        "password",
        "secret",
        "authorization",
        "api_key",
        "credential",
        "bearer",
    ] {
        let mut start = 0;
        while let Some(offset) = result[start..].to_ascii_lowercase().find(key) {
            let index = start + offset;
            let after = index + key.len();
            let bytes = result.as_bytes();
            if index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_') {
                start = after;
                continue;
            }
            let mut value = after;
            if key == "bearer" {
                if bytes.get(value) != Some(&b' ') {
                    start = after;
                    continue;
                }
            } else {
                if bytes.get(value) == Some(&b'\"') || bytes.get(value) == Some(&b'\'') {
                    value += 1;
                }
                while bytes.get(value).is_some_and(u8::is_ascii_whitespace) {
                    value += 1;
                }
                if !matches!(bytes.get(value), Some(b'=' | b':')) {
                    start = after;
                    continue;
                }
                value += 1;
            }
            while bytes.get(value).is_some_and(u8::is_ascii_whitespace) {
                value += 1;
            }
            let quote = bytes
                .get(value)
                .copied()
                .filter(|byte| matches!(*byte, b'\"' | b'\''));
            if quote.is_some() {
                value += 1;
            }
            if result[value..].to_ascii_lowercase().starts_with("bearer ") {
                value += 7;
            }
            if result[value..].starts_with("[REDACTED]") {
                start = value + "[REDACTED]".len();
                continue;
            }
            let mut end = value;
            while bytes.get(end).is_some_and(|byte| match quote {
                Some(quote) => *byte != quote && *byte != b'\n' && *byte != b'\r',
                None => {
                    !byte.is_ascii_whitespace()
                        && !matches!(*byte, b',' | b';' | b'\"' | b'\'' | b'}' | b']')
                }
            }) {
                end += 1;
            }
            if end == value {
                start = after;
                continue;
            }
            result.replace_range(value..end, "[REDACTED]");
            start = value + "[REDACTED]".len();
        }
    }
    result
}

/// Returns the dedicated graft fallback satellite path.
pub fn graft_fallback_log_path(log_dir: &Path) -> PathBuf {
    log_dir.join(GRAFT_FALLBACK_LOG_FILE_NAME)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct ActionName(String);

impl ActionName {
    pub fn new(value: impl Into<String>) -> Result<Self, AtmError> {
        Ok(Self(validate_observability_name("action", value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ActionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct OutcomeLabel(String);

impl OutcomeLabel {
    pub fn new(value: impl Into<String>) -> Result<Self, AtmError> {
        Ok(Self(validate_observability_name("outcome", value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OutcomeLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct ServiceName(String);

impl ServiceName {
    pub fn new(value: impl Into<String>) -> Result<Self, AtmError> {
        Ok(Self(validate_observability_name("service", value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServiceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct ErrorCode(String);

impl ErrorCode {
    pub fn new_owned(value: impl Into<String>) -> Result<Self, AtmError> {
        Ok(Self(validate_observability_name("diagnostic code", value)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionFailureClassification {
    ExpectedPeerDisconnect,
    MalformedRequest,
    TransportFailure,
    RequestFailure,
}

impl ConnectionFailureClassification {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ExpectedPeerDisconnect => "expected_peer_disconnect",
            Self::MalformedRequest => "malformed_request",
            Self::TransportFailure => "transport_failure",
            Self::RequestFailure => "request_failure",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonConnectionFailureFields {
    pub code: AtmErrorCode,
    pub request_id: Option<RequestId>,
    pub classification: ConnectionFailureClassification,
}

fn validate_observability_name(
    kind: &'static str,
    value: impl Into<String>,
) -> Result<String, AtmError> {
    let value = value.into();
    if value.trim().is_empty() {
        return Err(AtmError::validation(format!(
            "ATM observability {kind} must not be empty"
        )));
    }
    Ok(value)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CommandEvent {
    pub command: &'static str,
    pub action: ActionName,
    pub outcome: OutcomeLabel,
    pub team: TeamName,
    pub agent: AgentName,
    pub sender: AgentName,
    pub message_id: Option<AtmMessageId>,
    pub requires_ack: bool,
    pub dry_run: bool,
    pub task_id: Option<TaskId>,
    pub error_code: Option<AtmErrorCode>,
    pub error_message: Option<String>,
}

pub fn action_name(value: &'static str) -> ActionName {
    ActionName::new(value)
        .expect("ATM observability action literals must be valid ActionName values")
}

pub fn outcome_label(value: &'static str) -> OutcomeLabel {
    OutcomeLabel::new(value)
        .expect("ATM observability outcome literals must be valid OutcomeLabel values")
}

pub fn service_name(value: impl Into<String>) -> Result<ServiceName, AtmError> {
    ServiceName::new(value)
}

pub fn diagnostic_code(value: impl Into<String>) -> Result<ErrorCode, AtmError> {
    ErrorCode::new_owned(value)
}

pub fn standard_level_for_outcome(outcome: &str) -> Level {
    match outcome {
        "ok" | "sent" | "dry_run" => Level::Info,
        "timeout" => Level::Warn,
        "error" | "failed" => Level::Error,
        other => {
            warn!(
                code = %AtmErrorCode::ObservabilityEmitFailed,
                outcome = other,
                "unknown ATM command outcome for observability level"
            );
            Level::Warn
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LogMode {
    Snapshot,
    Tail,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LogLevelFilter {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevelFilter {
    /// Canonical lowercase spelling used by retained-log query surfaces.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    /// Ordering used by severity-threshold queries.
    pub const fn severity_rank(self) -> u8 {
        match self {
            Self::Trace => 0,
            Self::Debug => 1,
            Self::Info => 2,
            Self::Warn => 3,
            Self::Error => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LogOrder {
    NewestFirst,
    OldestFirst,
}

/// ATM-owned field-key type for observability query and record projections.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogFieldKey(String);

impl LogFieldKey {
    /// Construct a validated ATM log-field key.
    ///
    /// # Errors
    ///
    /// Returns [`AtmError`] when the provided key is empty or whitespace-only.
    pub fn new(value: impl Into<String>) -> Result<Self, AtmError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(AtmError::validation("ATM log field key must not be empty"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for LogFieldKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for LogFieldKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

/// ATM-owned validated JSON-number representation for the observability
/// boundary.
#[derive(Debug, Clone)]
pub struct AtmJsonNumber {
    raw: String,
    number: serde_json::Number,
    normalized: String,
}

impl AtmJsonNumber {
    /// Construct a validated ATM JSON number from a raw numeric string.
    ///
    /// # Errors
    ///
    /// Returns [`AtmError`] when the input is not a valid RFC 8259 JSON
    /// number. Non-JSON values such as `NaN` and `Infinity` are rejected.
    pub fn new(value: impl Into<String>) -> Result<Self, AtmError> {
        let value = value.into();
        let parsed: Value = serde_json::from_str(&value).map_err(|source| {
            AtmError::validation(format!("invalid ATM JSON number `{value}`")).with_cause(source)
        })?;
        match parsed {
            Value::Number(number) => Ok(Self {
                raw: value.clone(),
                number,
                normalized: normalize_json_number(&value),
            }),
            _ => Err(AtmError::validation(format!(
                "invalid ATM JSON number `{value}`"
            ))),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    fn to_json_number(&self) -> serde_json::Number {
        self.number.clone()
    }
}

impl PartialEq for AtmJsonNumber {
    fn eq(&self, other: &Self) -> bool {
        self.normalized == other.normalized
    }
}

impl Eq for AtmJsonNumber {}

impl Serialize for AtmJsonNumber {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.to_json_number().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AtmJsonNumber {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Number(number) => Self::new(number.to_string()).map_err(D::Error::custom),
            _ => Err(D::Error::custom("expected a JSON number")),
        }
    }
}

/// ATM-owned recursive JSON-value wrapper used by the observability boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogFieldValue {
    Null,
    Bool(bool),
    String(String),
    Number(AtmJsonNumber),
    Array(Vec<LogFieldValue>),
    Object(LogFieldMap),
}

impl LogFieldValue {
    pub fn null() -> Self {
        Self::Null
    }

    pub fn bool(value: bool) -> Self {
        Self::Bool(value)
    }

    pub fn string(value: impl Into<String>) -> Self {
        Self::String(value.into())
    }

    pub fn number(value: AtmJsonNumber) -> Self {
        Self::Number(value)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    /// Convert a serde_json value into the ATM-owned field-value wrapper.
    ///
    /// # Errors
    ///
    /// Returns [`AtmError`] when a nested field key or JSON number fails ATM
    /// validation.
    pub(crate) fn from_json_value(value: Value) -> Result<Self, AtmError> {
        match value {
            Value::Null => Ok(Self::Null),
            Value::Bool(value) => Ok(Self::Bool(value)),
            Value::String(value) => Ok(Self::String(value)),
            Value::Number(value) => Ok(Self::Number(AtmJsonNumber::new(value.to_string())?)),
            Value::Array(values) => values
                .into_iter()
                .map(Self::from_json_value)
                .collect::<Result<Vec<_>, _>>()
                .map(Self::Array),
            Value::Object(values) => LogFieldMap::from_json_map(values).map(Self::Object),
        }
    }

    /// Convert the ATM-owned field-value wrapper into a serde_json value.
    ///
    /// # Errors
    ///
    /// Returns [`AtmError`] when a nested ATM-owned JSON number cannot be
    /// materialized as a JSON value.
    pub(crate) fn to_json_value(&self) -> Result<Value, AtmError> {
        match self {
            Self::Null => Ok(Value::Null),
            Self::Bool(value) => Ok(Value::Bool(*value)),
            Self::String(value) => Ok(Value::String(value.clone())),
            Self::Number(value) => Ok(Value::Number(value.to_json_number())),
            Self::Array(values) => values
                .iter()
                .map(Self::to_json_value)
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array),
            Self::Object(values) => values.to_json_map().map(Value::Object),
        }
    }
}

impl Serialize for LogFieldValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.to_json_value()
            .map_err(S::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LogFieldValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        Self::from_json_value(value).map_err(D::Error::custom)
    }
}

/// ATM-owned map wrapper used by public observability record projections.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFieldMap {
    entries: Vec<(LogFieldKey, LogFieldValue)>,
}

impl LogFieldMap {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&LogFieldValue> {
        self.entries
            .iter()
            .find_map(|(entry_key, entry_value)| (entry_key.as_str() == key).then_some(entry_value))
    }

    pub fn with_entry(mut self, key: impl Into<String>, value: LogFieldValue) -> Self {
        self.entries.push((
            LogFieldKey::new(key).expect("ATM log field keys must be non-empty"),
            value,
        ));
        self
    }

    /// Convert a serde_json object into the ATM-owned field-map wrapper.
    ///
    /// # Errors
    ///
    /// Returns [`AtmError`] when a nested key or value fails ATM validation.
    pub(crate) fn from_json_map(values: Map<String, Value>) -> Result<Self, AtmError> {
        let entries = values
            .into_iter()
            .map(|(key, value)| {
                Ok((
                    LogFieldKey::new(key)?,
                    LogFieldValue::from_json_value(value)?,
                ))
            })
            .collect::<Result<Vec<_>, AtmError>>()?;
        Ok(Self { entries })
    }

    fn to_json_map(&self) -> Result<Map<String, Value>, AtmError> {
        // Duplicate keys collapse with a last-wins policy when projected back
        // into JSON. Serialize uses the same helper so the policy is
        // consistent across both outbound paths.
        self.entries
            .iter()
            .try_fold(Map::new(), |mut map, (key, value)| {
                map.insert(key.as_str().to_string(), value.to_json_value()?);
                Ok(map)
            })
    }
}

impl Serialize for LogFieldMap {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let json_map = self.to_json_map().map_err(S::Error::custom)?;
        let mut map = serializer.serialize_map(Some(json_map.len()))?;
        for (key, value) in json_map {
            map.serialize_entry(&key, &value)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for LogFieldMap {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let values = Map::<String, Value>::deserialize(deserializer)?;
        Self::from_json_map(values).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogFieldMatch {
    pub key: LogFieldKey,
    pub value: LogFieldValue,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AtmLogQuery {
    pub mode: LogMode,
    pub levels: Vec<LogLevelFilter>,
    pub field_matches: Vec<LogFieldMatch>,
    pub since: Option<IsoTimestamp>,
    pub until: Option<IsoTimestamp>,
    pub limit: Option<usize>,
    pub order: LogOrder,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AtmLogRecord {
    pub timestamp: IsoTimestamp,
    pub level: LogLevelFilter,
    pub service: ServiceName,
    pub target: Option<String>,
    pub action: Option<String>,
    pub message: Option<String>,
    pub fields: LogFieldMap,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct AtmLogSnapshot {
    pub records: Vec<AtmLogRecord>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AtmObservabilityHealthState {
    Healthy,
    Degraded,
    Unavailable,
}

/// Current state of the optional OpenTelemetry export worker.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AtmTelemetryExportState {
    Inert,
    Healthy,
    Degraded,
    Unavailable,
}

/// Last classified OpenTelemetry export failure.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AtmTelemetryExportFailure {
    ConfigInvalid,
    Unavailable,
    TimedOut,
    ShutdownTimedOut,
}

/// Doctor-visible, payload-free OpenTelemetry export diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtmTelemetryExportHealth {
    pub state: AtmTelemetryExportState,
    pub endpoint: Option<String>,
    pub protocol: Option<crate::task_telemetry::TelemetryExportProtocol>,
    pub emitted: u64,
    pub dropped_full: u64,
    pub dropped_timeout: u64,
    pub dropped_failure: u64,
    pub dropped_shutdown: u64,
    pub last_failure: Option<AtmTelemetryExportFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtmObservabilityDiagnostic {
    pub code: Option<ErrorCode>,
    pub message: String,
}

/// Backward-compatible name for the shared JSONL counter projection.
pub type AtmJsonlObservabilityCounters = JsonlDiagnosticCounters;

/// Backward-compatible name for the shared timeline counter projection.
pub type AtmTimelineObservabilityCounters = TimelineDiagnosticCounters;

impl AtmObservabilityHealth {
    /// Projects the shared retained-diagnostics health contract onto the
    /// doctor report without duplicating its degradation classifier.
    pub fn apply_retained_diagnostics(
        &mut self,
        retained: crate::observability_counters::RetainedObservabilityHealth,
    ) {
        self.jsonl = retained.jsonl;
        self.timeline = retained.timeline;
        self.degraded = retained.degraded;
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AtmMaintenanceWorkerState {
    Running,
    Degraded,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtmMaintenanceHealthReport {
    pub state: AtmMaintenanceWorkerState,
    pub rotated_files_total: u64,
    pub pruned_files_total: u64,
    pub last_pass_at: Option<IsoTimestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainedSinkFaultMode {
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtmObservabilityHealth {
    pub active_log_path: Option<PathBuf>,
    pub logging_state: AtmObservabilityHealthState,
    pub query_state: Option<AtmObservabilityHealthState>,
    pub maintenance: Option<AtmMaintenanceHealthReport>,
    pub diagnostic: Option<AtmObservabilityDiagnostic>,
    #[serde(default)]
    pub jsonl: AtmJsonlObservabilityCounters,
    #[serde(default)]
    pub timeline: AtmTimelineObservabilityCounters,
    #[serde(default)]
    pub degraded: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<AtmTelemetryExportHealth>,
    pub detail: Option<String>,
}

trait LogFollowPort: Send {
    fn poll(&mut self) -> Result<AtmLogSnapshot, AtmError>;
}

struct ClosureFollowPort<F> {
    poller: F,
}

impl<F> LogFollowPort for ClosureFollowPort<F>
where
    F: FnMut() -> Result<AtmLogSnapshot, AtmError> + Send,
{
    fn poll(&mut self) -> Result<AtmLogSnapshot, AtmError> {
        (self.poller)()
    }
}

/// One follow/tail session over retained ATM observability records.
///
/// `LogTailSession` is `Send` but intentionally not `Sync`: callers should move
/// one session onto one polling task and share the owning `ObservabilityPort`
/// behind an `Arc` if multiple async tasks need to create independent sessions.
pub struct LogTailSession {
    inner: Box<dyn LogFollowPort>,
}

impl LogTailSession {
    /// Construct an empty follow session that never yields records.
    pub fn empty() -> Self {
        Self::from_poller(|| Ok(AtmLogSnapshot::default()))
    }

    /// Construct one follow session from a polling closure.
    pub fn from_poller<F>(poller: F) -> Self
    where
        F: FnMut() -> Result<AtmLogSnapshot, AtmError> + Send + 'static,
    {
        Self {
            inner: Box::new(ClosureFollowPort { poller }),
        }
    }

    /// Poll the next batch of followed log records.
    ///
    /// # Errors
    ///
    /// Returns an [`AtmError`] when the underlying follow session cannot
    /// produce the next batch of retained records.
    pub fn poll(&mut self) -> Result<AtmLogSnapshot, AtmError> {
        self.inner.poll()
    }
}

pub trait ObservabilityPort: crate::boundary::sealed::Sealed {
    /// Emit one ATM command event into the configured observability sink.
    ///
    /// # Errors
    ///
    /// Returns an [`AtmError`] when the shared observability backend rejects
    /// or cannot persist the event.
    fn emit(&self, event: CommandEvent) -> Result<(), AtmError>;
    /// Query retained ATM observability records.
    ///
    /// # Errors
    ///
    /// Returns an [`AtmError`] when the shared backend cannot execute the
    /// query or when ATM-specific query projection fails.
    fn query(&self, req: AtmLogQuery) -> Result<AtmLogSnapshot, AtmError>;
    /// Start a retained follow/tail session for ATM observability records.
    ///
    /// The returned [`LogTailSession`] is designed for one polling owner at a
    /// time. Async callers that need multiple consumers should share the port
    /// behind an `Arc` and create one independent session per task.
    ///
    /// # Errors
    ///
    /// Returns an [`AtmError`] when the shared backend cannot start the follow
    /// session or ATM-specific query projection fails.
    fn follow(&self, req: AtmLogQuery) -> Result<LogTailSession, AtmError>;
    /// Report the current retained observability health state.
    ///
    /// # Errors
    ///
    /// Returns an [`AtmError`] when the shared backend health surface cannot
    /// be evaluated or projected into ATM-owned health types.
    fn health(&self) -> Result<AtmObservabilityHealth, AtmError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NullObservability;

impl crate::boundary::sealed::Sealed for NullObservability {}

impl ObservabilityPort for NullObservability {
    fn emit(&self, _event: CommandEvent) -> Result<(), AtmError> {
        Ok(())
    }

    fn query(&self, _req: AtmLogQuery) -> Result<AtmLogSnapshot, AtmError> {
        Ok(AtmLogSnapshot::default())
    }

    fn follow(&self, _req: AtmLogQuery) -> Result<LogTailSession, AtmError> {
        Ok(LogTailSession::empty())
    }

    fn health(&self) -> Result<AtmObservabilityHealth, AtmError> {
        Ok(AtmObservabilityHealth {
            active_log_path: None,
            logging_state: AtmObservabilityHealthState::Unavailable,
            query_state: Some(AtmObservabilityHealthState::Unavailable),
            maintenance: None,
            diagnostic: None,
            jsonl: Default::default(),
            timeline: Default::default(),
            degraded: Vec::new(),
            export: None,
            detail: Some("observability adapter is not configured".to_string()),
        })
    }
}

/// Normalize a JSON number string into a canonical decimal representation.
///
/// # Panics
///
/// This function does not panic on malformed exponents. If exponent parsing
/// fails unexpectedly, it logs a warning and preserves the original string.
fn normalize_json_number(raw: &str) -> String {
    let (negative, unsigned) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    let Some((base, exponent)) = split_json_number_exponent(raw, unsigned) else {
        return raw.to_string();
    };
    let Some((digits, scale)) = normalize_json_number_digits(raw, base, exponent) else {
        return raw.to_string();
    };
    if digits == "0" {
        return "0".to_string();
    }

    render_normalized_json_number(raw, negative, &digits, scale)
}

fn split_json_number_exponent<'a>(raw: &str, unsigned: &'a str) -> Option<(&'a str, i64)> {
    let Some(index) = unsigned.find(['e', 'E']) else {
        return Some((unsigned, 0));
    };
    match unsigned[index + 1..].parse::<i64>() {
        Ok(exponent) => Some((&unsigned[..index], exponent)),
        Err(error) => {
            warn!(
                code = %AtmErrorCode::WarningMalformedAtmFieldIgnored,
                raw,
                %error,
                "failed to normalize JSON number exponent; preserving original value"
            );
            None
        }
    }
}

fn normalize_json_number_digits(raw: &str, base: &str, exponent: i64) -> Option<(String, i64)> {
    const MAX_ABS_NORMALIZED_JSON_EXPONENT: i64 = 128;
    if !(-MAX_ABS_NORMALIZED_JSON_EXPONENT..=MAX_ABS_NORMALIZED_JSON_EXPONENT).contains(&exponent) {
        warn!(
            code = %AtmErrorCode::WarningMalformedAtmFieldIgnored,
            raw,
            exponent,
            max_abs_exponent = MAX_ABS_NORMALIZED_JSON_EXPONENT,
            "JSON number exponent exceeds supported normalization range; preserving original value"
        );
        return None;
    }

    let (integer, fraction) = base.split_once('.').unwrap_or((base, ""));
    let digits = format!("{integer}{fraction}");
    let Some(mut scale) = exponent.checked_sub(fraction.len() as i64) else {
        warn!(
            code = %AtmErrorCode::WarningMalformedAtmFieldIgnored,
            raw,
            exponent,
            fraction_len = fraction.len(),
            "JSON number exponent scaling overflowed; preserving original value"
        );
        return None;
    };

    let trimmed = digits.trim_start_matches('0');
    let mut digits = if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    };
    if digits == "0" {
        return Some((digits, scale));
    }

    while digits.ends_with('0') {
        digits.pop();
        let Some(next_scale) = scale.checked_add(1) else {
            warn!(
                code = %AtmErrorCode::WarningMalformedAtmFieldIgnored,
                raw,
                "JSON number exponent normalization overflowed; preserving original value"
            );
            return None;
        };
        scale = next_scale;
    }

    Some((digits, scale))
}

fn render_normalized_json_number(raw: &str, negative: bool, digits: &str, scale: i64) -> String {
    const MAX_NORMALIZED_JSON_NUMBER_LEN: usize = 64;
    if normalized_number_len_exceeds_limit(
        negative,
        digits.len(),
        scale,
        MAX_NORMALIZED_JSON_NUMBER_LEN,
    ) {
        warn!(
            code = %AtmErrorCode::WarningMalformedAtmFieldIgnored,
            raw,
            max_normalized_len = MAX_NORMALIZED_JSON_NUMBER_LEN,
            "JSON number exponent too large to normalize; preserving original value"
        );
        return raw.to_string();
    }

    let unsigned = if scale >= 0 {
        format!("{digits}{}", "0".repeat(scale as usize))
    } else {
        let point_index = digits.len() as i64 + scale;
        if point_index > 0 {
            let point_index = point_index as usize;
            format!("{}.{}", &digits[..point_index], &digits[point_index..])
        } else {
            format!("0.{}{}", "0".repeat((-point_index) as usize), digits)
        }
    };

    if negative {
        format!("-{unsigned}")
    } else {
        unsigned
    }
}

fn normalized_number_len_exceeds_limit(
    negative: bool,
    digits_len: usize,
    scale: i64,
    max_len: usize,
) -> bool {
    let unsigned_len = if scale >= 0 {
        digits_len.saturating_add(scale as usize)
    } else {
        let point_index = digits_len as i64 + scale;
        if point_index > 0 {
            digits_len.saturating_add(1)
        } else {
            digits_len
                .saturating_add((-point_index) as usize)
                .saturating_add(2)
        }
    };
    let total_len = unsigned_len.saturating_add(usize::from(negative));
    total_len > max_len
}

#[cfg(test)]
mod tests {
    #[test]
    fn cron_diagnostic_masks_recognized_credentials() {
        let value = super::redact_cron_diagnostic(
            r#"token=one password:two {"api_key":"three"} Authorization: Bearer four secret='five six'"#,
        );
        for secret in ["one", "two", "three", "four", "five", "six"] {
            assert!(!value.contains(secret), "credential leaked: {value}");
        }
        assert!(value.contains("[REDACTED]"));
        assert_eq!(
            super::redact_cron_diagnostic("tokenization is unchanged"),
            "tokenization is unchanged"
        );
    }

    use super::{
        AtmJsonNumber, AtmLogQuery, AtmObservabilityHealth, AtmObservabilityHealthState,
        AtmTelemetryExportFailure, AtmTelemetryExportHealth, AtmTelemetryExportState, LogFieldKey,
        LogFieldMap, LogFieldValue, LogLevelFilter, LogMode, LogOrder, NullObservability,
        ObservabilityPort, normalize_json_number,
    };
    use serde_json::json;

    fn empty_query() -> AtmLogQuery {
        AtmLogQuery {
            mode: LogMode::Snapshot,
            levels: vec![LogLevelFilter::Info],
            field_matches: vec![],
            since: None,
            until: None,
            limit: None,
            order: LogOrder::NewestFirst,
        }
    }

    #[test]
    fn null_observability_returns_empty_snapshot_and_tail() {
        let observability = NullObservability;
        let query = empty_query();

        let snapshot = observability.query(query.clone()).expect("snapshot");
        assert!(snapshot.records.is_empty());
        assert!(!snapshot.truncated);

        let mut tail = observability.follow(query).expect("tail");
        let follow = tail.poll().expect("follow poll");
        assert!(follow.records.is_empty());
    }

    #[test]
    fn null_observability_reports_unavailable_health() {
        let observability = NullObservability;

        let health = observability.health().expect("health");
        assert_eq!(
            health.logging_state,
            AtmObservabilityHealthState::Unavailable
        );
        assert_eq!(
            health.query_state,
            Some(AtmObservabilityHealthState::Unavailable)
        );
    }

    #[test]
    fn pre_1_11_observability_health_without_export_decodes() {
        let pinned = json!({
            "active_log_path": null,
            "logging_state": "healthy",
            "query_state": "healthy",
            "maintenance": null,
            "diagnostic": null,
            "jsonl": {
                "forwarded_total": 0,
                "dropped_queue_full_total": 0,
                "dropped_reentrant_total": 0
            },
            "timeline": {
                "written_total": 0,
                "dropped_queue_full_total": 0,
                "dropped_persist_error_total": 0
            },
            "degraded": [],
            "detail": null
        });
        let decoded: AtmObservabilityHealth = serde_json::from_value(pinned).unwrap();
        assert_eq!(decoded.export, None);
    }

    #[test]
    fn telemetry_export_health_round_trips() {
        let health = AtmTelemetryExportHealth {
            state: AtmTelemetryExportState::Unavailable,
            endpoint: Some("http://collector:4317".to_string()),
            protocol: Some(crate::task_telemetry::TelemetryExportProtocol::Grpc),
            emitted: 8,
            dropped_full: 1,
            dropped_timeout: 2,
            dropped_failure: 3,
            dropped_shutdown: 4,
            last_failure: Some(AtmTelemetryExportFailure::TimedOut),
        };
        let encoded = serde_json::to_string(&health).unwrap();
        assert_eq!(
            serde_json::from_str::<AtmTelemetryExportHealth>(&encoded).unwrap(),
            health
        );
    }

    #[test]
    fn telemetry_export_health_rejects_unknown_enum_values() {
        let valid = json!({
            "state": "degraded",
            "endpoint": "http://collector:4317",
            "protocol": "grpc",
            "emitted": 1,
            "dropped_full": 0,
            "dropped_timeout": 0,
            "dropped_failure": 0,
            "dropped_shutdown": 0,
            "last_failure": "timed_out"
        });
        let decoded: AtmTelemetryExportHealth = serde_json::from_value(valid.clone()).unwrap();
        assert_eq!(decoded.state, AtmTelemetryExportState::Degraded);

        for (field, value) in [
            ("state", "exploded"),
            ("protocol", "http/json"),
            ("last_failure", "mystery"),
        ] {
            let mut payload = valid.clone();
            payload[field] = json!(value);
            let error = serde_json::from_value::<AtmTelemetryExportHealth>(payload).unwrap_err();
            assert!(
                error.to_string().contains("unknown variant"),
                "{field}: {error}"
            );
        }
    }

    #[test]
    fn log_mode_serde_round_trips_using_snake_case_wire_format() {
        assert_eq!(
            serde_json::to_value(LogMode::Snapshot).unwrap(),
            json!("snapshot")
        );
        assert_eq!(serde_json::to_value(LogMode::Tail).unwrap(), json!("tail"));
        assert_eq!(
            serde_json::from_value::<LogMode>(json!("snapshot")).unwrap(),
            LogMode::Snapshot
        );
        assert_eq!(
            serde_json::from_value::<LogMode>(json!("tail")).unwrap(),
            LogMode::Tail
        );
    }

    #[test]
    fn atm_json_number_rejects_non_json_numeric_values() {
        assert!(AtmJsonNumber::new("NaN").is_err());
        assert!(AtmJsonNumber::new("Infinity").is_err());
        assert!(AtmJsonNumber::new("-Infinity").is_err());
    }

    #[test]
    fn atm_json_number_accepts_valid_json_numbers() {
        for raw in ["1", "1.5", "-42", "6.02e23", "1e-6"] {
            let number = AtmJsonNumber::new(raw).expect("valid number");
            let encoded = serde_json::to_string(&number).expect("serialize");
            let decoded: AtmJsonNumber = serde_json::from_str(&encoded).expect("deserialize");
            assert_eq!(decoded, number, "number `{raw}` should round-trip");
        }
    }

    #[test]
    fn atm_json_number_equality_is_value_based() {
        assert_eq!(
            AtmJsonNumber::new("1").expect("one"),
            AtmJsonNumber::new("1.0").expect("one point zero")
        );
        assert_eq!(
            AtmJsonNumber::new("1").expect("one"),
            AtmJsonNumber::new("1e0").expect("scientific")
        );
    }

    #[test]
    fn normalize_json_number_preserves_raw_string_for_malformed_exponent() {
        assert_eq!(normalize_json_number("1e-not-a-number"), "1e-not-a-number");
    }

    #[test]
    fn normalize_json_number_preserves_raw_string_for_large_exponents() {
        // 1e63 expands to 64 chars (max allowed); 1e64 expands to 65 chars
        // (one over limit, capped).
        assert_eq!(normalize_json_number("1e1000000000"), "1e1000000000");
        assert_eq!(normalize_json_number("1e64"), "1e64");
        assert_eq!(
            normalize_json_number("1e63"),
            format!("1{}", "0".repeat(63))
        );
    }

    #[test]
    fn normalize_json_number_handles_point_index_zero_boundary() {
        assert_eq!(normalize_json_number("5e-1"), "0.5");
    }

    #[test]
    fn normalize_json_number_preserves_raw_string_for_min_i64_exponent() {
        assert_eq!(
            normalize_json_number("1.0e-9223372036854775808"),
            "1.0e-9223372036854775808"
        );
    }

    #[test]
    fn normalize_json_number_preserves_raw_string_for_max_i64_exponent() {
        assert_eq!(
            normalize_json_number("10e9223372036854775807"),
            "10e9223372036854775807"
        );
    }

    #[test]
    fn log_field_key_round_trips_through_json() {
        let key = LogFieldKey::new("task_id").expect("key");
        let encoded = serde_json::to_string(&key).expect("encode");
        let decoded: LogFieldKey = serde_json::from_str(&encoded).expect("decode");
        assert_eq!(decoded, key);
    }

    #[test]
    fn log_field_value_variants_round_trip_through_json() {
        let object: LogFieldMap = serde_json::from_value(json!({
            "nested": true,
            "answer": 42
        }))
        .expect("object");
        let cases = vec![
            LogFieldValue::Null,
            LogFieldValue::Bool(true),
            LogFieldValue::String("hello".to_string()),
            LogFieldValue::Number(AtmJsonNumber::new("1.0").expect("number")),
            LogFieldValue::Array(vec![
                LogFieldValue::String("a".to_string()),
                LogFieldValue::Bool(false),
            ]),
            LogFieldValue::Object(object),
        ];

        for case in cases {
            let encoded = serde_json::to_value(&case).expect("encode value");
            let decoded: LogFieldValue = serde_json::from_value(encoded).expect("decode value");
            assert_eq!(decoded, case);
        }
    }

    #[test]
    fn log_field_map_round_trips_with_last_key_wins() {
        let map = LogFieldMap {
            entries: vec![
                (
                    LogFieldKey::new("dup").expect("key"),
                    LogFieldValue::String("first".to_string()),
                ),
                (
                    LogFieldKey::new("stable").expect("key"),
                    LogFieldValue::Bool(true),
                ),
                (
                    LogFieldKey::new("dup").expect("key"),
                    LogFieldValue::String("second".to_string()),
                ),
            ],
        };

        let encoded = serde_json::to_value(&map).expect("encode map");
        assert_eq!(
            encoded,
            json!({
                "dup": "second",
                "stable": true
            })
        );

        let decoded: LogFieldMap = serde_json::from_value(encoded).expect("decode map");
        assert_eq!(
            decoded.get("dup").and_then(LogFieldValue::as_str),
            Some("second")
        );
        assert_eq!(decoded.get("stable"), Some(&LogFieldValue::Bool(true)));
    }
}
