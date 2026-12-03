//! Stable ATM-owned error-code registry.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownAtmErrorCode(pub String);

impl fmt::Display for UnknownAtmErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown ATM error code: {}", self.0)
    }
}

impl std::error::Error for UnknownAtmErrorCode {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtmErrorCode {
    ConfigHomeUnavailable,
    AtmHomeUnresolved,
    ConfigParseFailed,
    ConfigRetiredHookMembersKey,
    ConfigRetiredLegacyHookKeys,
    ConfigTeamParseFailed,
    ConfigTeamMissing,
    IdentityUnavailable,
    IdentityInvalid,
    IdentityConflict,
    MemberAlreadyExists,
    MemberNotFound,
    DaemonUnavailable,
    RuntimeRootInvalid,
    RuntimeBootstrapRefused,
    SocketOverrideForbidden,
    DaemonMayHaveExecuted,
    DaemonLifecycleWedge,
    DaemonLaunchGateRejected,
    DaemonServingStateRejected,
    DaemonStaleOwnerRecoveryFailed,
    DaemonAutoStartFailed,
    DaemonConnectionSaturated,
    BlockingBridgeDeadlineBeforeStart,
    BlockingBridgeDeadlineAfterStart,
    RemoteDeliveryUnconfirmed,
    /// The daemon launch argument did not name a supported peer-wire mode.
    PeerWireModeInvalid,
    /// A non-launch source attempted to select the daemon peer-wire mode.
    PeerWireModeSourceForbidden,
    /// Plaintext diagnostic mode was asked to satisfy authenticated peer work.
    PeerWirePlaintextAuthenticationRequired,
    PeerConfigValidationFailed,
    CertificateOperationFailed,
    /// A configured peer did not satisfy exact mTLS hostname or pin authentication.
    PeerAuthenticationFailed,
    /// A bounded peer transport operation did not finish before its deadline.
    TransportTimeout,
    /// A peer transport handshake failed outside configuration or pin authentication.
    TransportProtocolFailed,
    BindPreflightFailed,
    ClientDaemonVersionIncompatible,
    DaemonAdvisorySessionAlreadyRegistered,
    DaemonAdvisorySessionNotRegistered,
    DaemonAdvisorySessionCleanupFailed,
    AddressParseFailed,
    TeamUnavailable,
    TeamInvalid,
    TeamNotFound,
    AgentNotFound,
    MailboxReadFailed,
    MailboxWriteFailed,
    MailboxLockFailed,
    MailboxLockReadOnlyFilesystem,
    MailboxLockTimeout,
    InternalError,
    MessageValidationFailed,
    TaskNotFound,
    TaskAlreadyActive,
    TaskAlreadyClosed,
    TaskNotCounterparty,
    TaskStaleCounterparty,
    TaskMoveInvalid,
    TaskMaxActiveReached,
    /// Search is intentionally local-only until a separately authorized peer
    /// query protocol exists.
    SearchLocalOnly,
    LocalHttpCapabilityInvalid,
    LocalHttpEndpointSchemaUnsupported,
    LocalHttpEndpointMissing,
    LocalHttpEndpointNonLoopback,
    LocalHttpRuntimeDirectoryMissing,
    LocalHttpCapabilityRevoked,
    MessageIdConflict,
    SelfAddressedSendInvalid,
    EmptyNudgeTemplateBody,
    CallerContextRequestInvalid,
    /// Template catalog content must be strict UTF-8 before any row is admitted.
    TemplateContentNotUtf8,
    /// A template passed to the no-include render operation references another template.
    DecomposedTemplateIncludeForbidden,
    TemplateLoadFailed,
    TemplateHashApiFailed,
    /// The upstream template inspection parser rejected frontmatter or body/directive syntax.
    TemplateInspectionParseFailed,
    TemplateRequiredVariableMissing,
    TemplateVariableResolutionFailed,
    TemplateRenderVerificationFailed,
    TemplateIncludeUnresolved,
    TemplateClassificationInvalid,
    TemplateWorkflowInvalid,
    TemplateWorkflowValueInvalid,
    TemplateTagReserved,
    /// A bounded local workflow query or lifecycle projection is invalid.
    WorkflowQueryInvalid,
    /// Runtime telemetry configuration failed validation and was disabled.
    WorkflowTelemetryConfigInvalid,
    /// OpenTelemetry export configuration failed validation and was disabled.
    TelemetryExportConfigInvalid,
    /// A best-effort workflow telemetry record was dropped.
    WorkflowTelemetryDropped,
    SerializationFailed,
    FilePolicyRejected,
    FileReferenceRewriteFailed,
    WaitTimeout,
    AckInvalidState,
    ClearInvalidState,
    ObservabilityEmitFailed,
    ObservabilityQueryFailed,
    ObservabilityFollowFailed,
    ObservabilityHealthFailed,
    ObservabilityBootstrapFailed,
    ObservabilityHealthOk,
    RetainedDiagnosticsHealthOk,
    WarningInvalidTeamMemberSkipped,
    WarningMailboxRecordSkipped,
    WarningMalformedAtmFieldIgnored,
    WarningObservabilityHealthDegraded,
    WarningRetainedDiagnosticsDegraded,
    WarningSqliteHealthDegraded,
    WarningOriginInboxEntrySkipped,
    WarningMissingTeamConfigFallback,
    WarningSendAlertStateDegraded,
    WarningIdentityDrift,
    WarningRosterDrift,
    /// Herdr exposes unnamed agents, so an ATM roster target cannot resolve.
    WarningHerdrUnnamedAgentTarget,
    WarningBaselineMemberMissing,
    WarningRestoreInProgress,
    WarningStaleMailboxLock,
    WarningHookSkipped,
    WarningHookExecutionFailed,
    RosterNoLead,
    RosterMultipleLeads,
    RosterReservedName,
    TaskStalled,
    MemberBlocked,
    /// A roster contains explicit local members using both supported backends.
    RosterMixedLocalBackend,
    /// A configured Herdr member could not be observed by the presence probe.
    HerdrAgentNotVisible,
    PostSendPaneMissing,
    PostSendTmuxSendFailed,
    PostSendHerdrPromptFailed,
    HerdrPromptFailed,
    HerdrUnavailable,
    PostSendGraftUnavailable,
    GraftReceiverAlreadyActive,
    /// The stored graft receiver lease is owned by a different generation
    /// than the one making the request (register/refresh/unregister).
    GraftReceiverNotOwner,
    /// A receiver refresh found no durable lease row and must re-announce.
    GraftReceiverNotRegistered,
    PostSendAdvisoryDeliveryFailed,
    TestFakeTransportInjectionFailed,
    HelpTopicNotFound,
    /// A hook module path or registration key is not an accepted hook module.
    HookModuleInvalid,
    /// A cron expression or until-time is not a valid schedule.
    CronExprInvalid,
    /// A manual cron trigger delay is outside the supported range.
    CronTriggerDelayInvalid,
    /// A hook refused the request; its message is returned verbatim.
    HookRefused,
    /// A hook process could not run or exited without a usable reply.
    HookExit,
    /// A hook did not reply within its deadline.
    HookTimeout,
    /// A hook reply did not match the reply contract.
    HookMalformed,
    /// A runtime store query failed; `ATM_STORE_QUERY_FAILED` in the error-code doc.
    StoreQueryFailed,
    /// A plug-in sender has no active registration.
    ToolSenderUnregistered,
    /// A request attempted to claim a reserved virtual sender.
    ToolSenderReserved,
    /// A registered sender is not authorized for the requested operation.
    ToolSenderUnauthorized,
    /// A signing key id is not present in the active trust or registration record.
    ToolKeyUnknown,
    /// A signing key has been revoked and cannot authenticate new operations.
    ToolKeyRevoked,
    /// A nonce was already consumed by a different signed operation.
    ToolNonceReplay,
    /// A signed proof names a host outside the sender's allowed host binding.
    ToolHostMismatch,
    /// A signed operation was based on a stale or unexpected registration generation.
    ToolGenerationConflict,
    /// A signature is malformed or does not verify against its canonical payload.
    ToolSignatureInvalid,
    /// A signed installer request is outside its validity interval.
    ToolRequestExpired,
    /// A registry transaction outcome is unknown and requires reconciliation.
    ToolCommitUncertain,
}

impl AtmErrorCode {
    pub fn as_str(self) -> &'static str {
        if let Some(value) = self.config_or_identity_str() {
            return value;
        }
        if let Some(value) = self.daemon_or_address_str() {
            return value;
        }
        if let Some(value) = self.mailbox_or_validation_str() {
            return value;
        }
        if let Some(value) = self.observability_or_warning_str() {
            return value;
        }
        self.post_send_or_misc_str()
    }

    fn config_or_identity_str(self) -> Option<&'static str> {
        Some(match self {
            Self::ConfigHomeUnavailable => "ATM_CONFIG_HOME_UNAVAILABLE",
            Self::AtmHomeUnresolved => "ATM_HOME_UNRESOLVED",
            Self::ConfigParseFailed => "ATM_CONFIG_PARSE_FAILED",
            Self::ConfigRetiredHookMembersKey => "ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY",
            Self::ConfigRetiredLegacyHookKeys => "ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS",
            Self::ConfigTeamParseFailed => "ATM_CONFIG_TEAM_PARSE_FAILED",
            Self::ConfigTeamMissing => "ATM_CONFIG_TEAM_MISSING",
            Self::IdentityUnavailable => "ATM_IDENTITY_UNAVAILABLE",
            Self::IdentityInvalid => "ATM_IDENTITY_INVALID",
            Self::IdentityConflict => "ATM_IDENTITY_CONFLICT",
            Self::MemberAlreadyExists => "ATM_MEMBER_ALREADY_EXISTS",
            Self::MemberNotFound => "ATM_MEMBER_NOT_FOUND",
            _ => return None,
        })
    }

    fn daemon_or_address_str(self) -> Option<&'static str> {
        Some(match self {
            Self::DaemonUnavailable => "ATM_DAEMON_UNAVAILABLE",
            Self::RuntimeRootInvalid => "ATM_RUNTIME_ROOT_INVALID",
            Self::RuntimeBootstrapRefused => "ATM_RUNTIME_BOOTSTRAP_REFUSED",
            Self::SocketOverrideForbidden => "ATM_SOCKET_OVERRIDE_FORBIDDEN",
            Self::DaemonMayHaveExecuted => "ATM_DAEMON_MAY_HAVE_EXECUTED",
            Self::DaemonLifecycleWedge => "ATM_DAEMON_LIFECYCLE_WEDGE",
            Self::DaemonLaunchGateRejected => "ATM_DAEMON_LAUNCH_GATE_REJECTED",
            Self::DaemonServingStateRejected => "ATM_DAEMON_SERVING_STATE_REJECTED",
            Self::DaemonStaleOwnerRecoveryFailed => "ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED",
            Self::DaemonAutoStartFailed => "ATM_DAEMON_AUTO_START_FAILED",
            Self::DaemonConnectionSaturated => "ATM_DAEMON_CONNECTION_SATURATED",
            Self::BlockingBridgeDeadlineBeforeStart => "ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START",
            Self::BlockingBridgeDeadlineAfterStart => "ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START",
            Self::RemoteDeliveryUnconfirmed => "REMOTE_DELIVERY_UNCONFIRMED",
            Self::PeerWireModeInvalid => "ATM_PEER_WIRE_MODE_INVALID",
            Self::PeerWireModeSourceForbidden => "ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN",
            Self::PeerWirePlaintextAuthenticationRequired => {
                "ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED"
            }
            Self::PeerConfigValidationFailed => "ATM_PEER_CONFIG_VALIDATION_FAILED",
            Self::CertificateOperationFailed => "ATM_CERTIFICATE_OPERATION_FAILED",
            Self::PeerAuthenticationFailed => "ATM_PEER_AUTHENTICATION_FAILED",
            Self::TransportTimeout => "ATM_TRANSPORT_TIMEOUT",
            Self::TransportProtocolFailed => "ATM_TRANSPORT_PROTOCOL_FAILED",
            Self::BindPreflightFailed => "ATM_BIND_PREFLIGHT_FAILED",
            Self::ClientDaemonVersionIncompatible => "ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE",
            Self::DaemonAdvisorySessionAlreadyRegistered => {
                "ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED"
            }
            Self::DaemonAdvisorySessionNotRegistered => {
                "ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED"
            }
            Self::DaemonAdvisorySessionCleanupFailed => {
                "ATM_DAEMON_ADVISORY_SESSION_CLEANUP_FAILED"
            }
            Self::AddressParseFailed => "ATM_ADDRESS_PARSE_FAILED",
            Self::TeamUnavailable => "ATM_TEAM_UNAVAILABLE",
            Self::TeamInvalid => "ATM_TEAM_INVALID",
            Self::TeamNotFound => "ATM_TEAM_NOT_FOUND",
            Self::AgentNotFound => "ATM_AGENT_NOT_FOUND",
            _ => return None,
        })
    }

    fn mailbox_or_validation_str(self) -> Option<&'static str> {
        Some(match self {
            Self::MailboxReadFailed => "ATM_MAILBOX_READ_FAILED",
            Self::MailboxWriteFailed => "ATM_MAILBOX_WRITE_FAILED",
            Self::MailboxLockFailed => "ATM_MAILBOX_LOCK_FAILED",
            Self::MailboxLockReadOnlyFilesystem => "ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM",
            Self::MailboxLockTimeout => "ATM_MAILBOX_LOCK_TIMEOUT",
            Self::InternalError => "ATM_INTERNAL_ERROR",
            Self::MessageValidationFailed => "ATM_MESSAGE_VALIDATION_FAILED",
            Self::TaskNotFound => "ATM_TASK_NOT_FOUND",
            Self::TaskAlreadyActive => "ATM_TASK_ALREADY_ACTIVE",
            Self::TaskAlreadyClosed => "ATM_TASK_ALREADY_CLOSED",
            Self::TaskNotCounterparty => "ATM_TASK_NOT_COUNTERPARTY",
            Self::TaskStaleCounterparty => "ATM_TASK_STALE_COUNTERPARTY",
            Self::TaskMoveInvalid => "ATM_TASK_MOVE_INVALID",
            Self::TaskMaxActiveReached => "ATM_TASK_MAX_ACTIVE_REACHED",
            Self::SearchLocalOnly => "ATM_SEARCH_LOCAL_ONLY",
            Self::LocalHttpCapabilityInvalid => "ATM_LOCAL_HTTP_CAPABILITY_INVALID",
            Self::LocalHttpEndpointSchemaUnsupported => {
                "ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED"
            }
            Self::LocalHttpEndpointMissing => "ATM_LOCAL_HTTP_ENDPOINT_MISSING",
            Self::LocalHttpEndpointNonLoopback => "ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK",
            Self::LocalHttpRuntimeDirectoryMissing => "ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING",
            Self::LocalHttpCapabilityRevoked => "ATM_LOCAL_HTTP_CAPABILITY_REVOKED",
            Self::MessageIdConflict => "ATM_MESSAGE_ID_CONFLICT",
            Self::SelfAddressedSendInvalid => "ATM_SELF_ADDRESSED_SEND_INVALID",
            Self::EmptyNudgeTemplateBody => "ATM_NUDGE_TEMPLATE_BODY_EMPTY",
            Self::CallerContextRequestInvalid => "ATM_CALLER_CONTEXT_REQUEST_INVALID",
            Self::TemplateContentNotUtf8 => "TEMPLATE_CONTENT_NOT_UTF8",
            Self::DecomposedTemplateIncludeForbidden => "DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN",
            Self::TemplateLoadFailed => "TEMPLATE_LOAD_FAILED",
            Self::TemplateHashApiFailed => "TEMPLATE_HASH_API_FAILED",
            Self::TemplateInspectionParseFailed => "TEMPLATE_INSPECTION_PARSE_FAILED",
            Self::TemplateRequiredVariableMissing => "TEMPLATE_REQUIRED_VARIABLE_MISSING",
            Self::TemplateVariableResolutionFailed => "TEMPLATE_VARIABLE_RESOLUTION_FAILED",
            Self::TemplateRenderVerificationFailed => "TEMPLATE_RENDER_VERIFICATION_FAILED",
            Self::TemplateIncludeUnresolved => "TEMPLATE_INCLUDE_UNRESOLVED",
            Self::TemplateClassificationInvalid => "TEMPLATE_CLASSIFICATION_INVALID",
            Self::TemplateWorkflowInvalid => "TEMPLATE_WORKFLOW_INVALID",
            Self::TemplateWorkflowValueInvalid => "TEMPLATE_WORKFLOW_VALUE_INVALID",
            Self::TemplateTagReserved => "TEMPLATE_TAG_RESERVED",
            Self::WorkflowQueryInvalid => "ATM_WORKFLOW_QUERY_INVALID",
            Self::WorkflowTelemetryConfigInvalid => "ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID",
            Self::TelemetryExportConfigInvalid => "ATM_TELEMETRY_EXPORT_CONFIG_INVALID",
            Self::WorkflowTelemetryDropped => "ATM_WORKFLOW_TELEMETRY_DROPPED",
            Self::SerializationFailed => "ATM_SERIALIZATION_FAILED",
            Self::FilePolicyRejected => "ATM_FILE_POLICY_REJECTED",
            Self::FileReferenceRewriteFailed => "ATM_FILE_REFERENCE_REWRITE_FAILED",
            Self::WaitTimeout => "ATM_WAIT_TIMEOUT",
            Self::AckInvalidState => "ATM_ACK_INVALID_STATE",
            Self::ClearInvalidState => "ATM_CLEAR_INVALID_STATE",
            _ => return None,
        })
    }

    fn observability_or_warning_str(self) -> Option<&'static str> {
        Some(match self {
            Self::ObservabilityEmitFailed => "ATM_OBSERVABILITY_EMIT_FAILED",
            Self::ObservabilityQueryFailed => "ATM_OBSERVABILITY_QUERY_FAILED",
            Self::ObservabilityFollowFailed => "ATM_OBSERVABILITY_FOLLOW_FAILED",
            Self::ObservabilityHealthFailed => "ATM_OBSERVABILITY_HEALTH_FAILED",
            Self::ObservabilityBootstrapFailed => "ATM_OBSERVABILITY_BOOTSTRAP_FAILED",
            Self::ObservabilityHealthOk => "ATM_OBSERVABILITY_HEALTH_OK",
            Self::RetainedDiagnosticsHealthOk => "ATM_RETAINED_DIAGNOSTICS_HEALTH_OK",
            Self::WarningInvalidTeamMemberSkipped => "ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED",
            Self::WarningMailboxRecordSkipped => "ATM_WARNING_MAILBOX_RECORD_SKIPPED",
            Self::WarningMalformedAtmFieldIgnored => "ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED",
            Self::WarningObservabilityHealthDegraded => "ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED",
            Self::WarningRetainedDiagnosticsDegraded => "ATM_WARNING_RETAINED_DIAGNOSTICS_DEGRADED",
            Self::WarningSqliteHealthDegraded => "ATM_WARNING_SQLITE_HEALTH_DEGRADED",
            Self::WarningOriginInboxEntrySkipped => "ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED",
            Self::WarningMissingTeamConfigFallback => "ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK",
            Self::WarningSendAlertStateDegraded => "ATM_WARNING_SEND_ALERT_STATE_DEGRADED",
            Self::WarningIdentityDrift => "ATM_WARNING_IDENTITY_DRIFT",
            Self::WarningRosterDrift => "ATM_WARNING_ROSTER_DRIFT",
            Self::WarningHerdrUnnamedAgentTarget => "ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET",
            Self::WarningBaselineMemberMissing => "ATM_WARNING_BASELINE_MEMBER_MISSING",
            Self::WarningRestoreInProgress => "ATM_WARNING_RESTORE_IN_PROGRESS",
            Self::WarningStaleMailboxLock => "ATM_WARNING_STALE_MAILBOX_LOCK",
            Self::WarningHookSkipped => "ATM_WARNING_HOOK_SKIPPED",
            Self::WarningHookExecutionFailed => "ATM_WARNING_HOOK_EXECUTION_FAILED",
            Self::RosterNoLead => "ATM_ROSTER_NO_LEAD",
            Self::RosterMultipleLeads => "ATM_ROSTER_MULTIPLE_LEADS",
            Self::RosterReservedName => "ATM_ROSTER_RESERVED_NAME",
            Self::TaskStalled => "ATM_TASK_STALLED",
            Self::MemberBlocked => "ATM_MEMBER_BLOCKED",
            Self::RosterMixedLocalBackend => "ATM_ROSTER_MIXED_LOCAL_BACKEND",
            Self::HerdrAgentNotVisible => "ATM_HERDR_AGENT_NOT_VISIBLE",
            _ => return None,
        })
    }

    fn post_send_or_misc_str(self) -> &'static str {
        match self {
            Self::PostSendPaneMissing => "ATM_POST_SEND_PANE_MISSING",
            Self::PostSendTmuxSendFailed => "ATM_POST_SEND_TMUX_SEND_FAILED",
            Self::PostSendHerdrPromptFailed => "ATM_POST_SEND_HERDR_PROMPT_FAILED",
            Self::HerdrPromptFailed => "ATM_HERDR_PROMPT_FAILED",
            Self::HerdrUnavailable => "ATM_HERDR_UNAVAILABLE",
            Self::PostSendGraftUnavailable => "ATM_POST_SEND_GRAFT_UNAVAILABLE",
            Self::GraftReceiverAlreadyActive => "ATM_GRAFT_RECEIVER_ALREADY_ACTIVE",
            Self::GraftReceiverNotOwner => "ATM_GRAFT_RECEIVER_NOT_OWNER",
            Self::GraftReceiverNotRegistered => "ATM_GRAFT_RECEIVER_NOT_REGISTERED",
            Self::PostSendAdvisoryDeliveryFailed => "ATM_POST_SEND_ADVISORY_DELIVERY_FAILED",
            Self::TestFakeTransportInjectionFailed => "ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED",
            Self::HelpTopicNotFound => "ATM_HELP_TOPIC_NOT_FOUND",
            Self::HookModuleInvalid => "ATM_HOOK_MODULE_INVALID",
            Self::CronExprInvalid => "ATM_CRON_EXPR_INVALID",
            Self::CronTriggerDelayInvalid => "ATM_CRON_TRIGGER_DELAY_INVALID",
            Self::HookRefused => "ATM_HOOK_REFUSED",
            Self::HookExit => "ATM_HOOK_EXIT",
            Self::HookTimeout => "ATM_HOOK_TIMEOUT",
            Self::HookMalformed => "ATM_HOOK_MALFORMED",
            Self::StoreQueryFailed => "ATM_STORE_QUERY_FAILED",
            Self::ToolSenderUnregistered => "ATM_TOOL_SENDER_UNREGISTERED",
            Self::ToolSenderReserved => "ATM_TOOL_SENDER_RESERVED",
            Self::ToolSenderUnauthorized => "ATM_TOOL_SENDER_UNAUTHORIZED",
            Self::ToolKeyUnknown => "ATM_TOOL_KEY_UNKNOWN",
            Self::ToolKeyRevoked => "ATM_TOOL_KEY_REVOKED",
            Self::ToolNonceReplay => "ATM_TOOL_NONCE_REPLAY",
            Self::ToolHostMismatch => "ATM_TOOL_HOST_MISMATCH",
            Self::ToolGenerationConflict => "ATM_TOOL_GENERATION_CONFLICT",
            Self::ToolSignatureInvalid => "ATM_TOOL_SIGNATURE_INVALID",
            Self::ToolRequestExpired => "ATM_TOOL_REQUEST_EXPIRED",
            Self::ToolCommitUncertain => "ATM_TOOL_COMMIT_UNCERTAIN",
            _ => unreachable!("all AtmErrorCode variants must be covered by as_str helpers"),
        }
    }
}

impl FromStr for AtmErrorCode {
    type Err = UnknownAtmErrorCode;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_known_error_code(value).ok_or_else(|| UnknownAtmErrorCode(value.to_owned()))
    }
}

fn parse_known_error_code(value: &str) -> Option<AtmErrorCode> {
    parse_config_or_identity_code(value)
        .or_else(|| parse_daemon_or_address_code(value))
        .or_else(|| parse_mailbox_or_validation_code(value))
        .or_else(|| parse_observability_or_warning_code(value))
        .or_else(|| parse_post_send_or_misc_code(value))
}

fn parse_config_or_identity_code(value: &str) -> Option<AtmErrorCode> {
    Some(match value {
        "ATM_CONFIG_HOME_UNAVAILABLE" => AtmErrorCode::ConfigHomeUnavailable,
        "ATM_HOME_UNRESOLVED" => AtmErrorCode::AtmHomeUnresolved,
        "ATM_CONFIG_PARSE_FAILED" => AtmErrorCode::ConfigParseFailed,
        "ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY" => AtmErrorCode::ConfigRetiredHookMembersKey,
        "ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS" => AtmErrorCode::ConfigRetiredLegacyHookKeys,
        "ATM_CONFIG_TEAM_PARSE_FAILED" => AtmErrorCode::ConfigTeamParseFailed,
        "ATM_CONFIG_TEAM_MISSING" => AtmErrorCode::ConfigTeamMissing,
        "ATM_IDENTITY_UNAVAILABLE" => AtmErrorCode::IdentityUnavailable,
        "ATM_IDENTITY_INVALID" => AtmErrorCode::IdentityInvalid,
        "ATM_IDENTITY_CONFLICT" => AtmErrorCode::IdentityConflict,
        "ATM_MEMBER_ALREADY_EXISTS" => AtmErrorCode::MemberAlreadyExists,
        "ATM_MEMBER_NOT_FOUND" => AtmErrorCode::MemberNotFound,
        _ => return None,
    })
}

fn parse_daemon_or_address_code(value: &str) -> Option<AtmErrorCode> {
    Some(match value {
        "ATM_DAEMON_UNAVAILABLE" => AtmErrorCode::DaemonUnavailable,
        "ATM_RUNTIME_ROOT_INVALID" => AtmErrorCode::RuntimeRootInvalid,
        "ATM_RUNTIME_BOOTSTRAP_REFUSED" => AtmErrorCode::RuntimeBootstrapRefused,
        "ATM_SOCKET_OVERRIDE_FORBIDDEN" => AtmErrorCode::SocketOverrideForbidden,
        "ATM_DAEMON_MAY_HAVE_EXECUTED" => AtmErrorCode::DaemonMayHaveExecuted,
        "ATM_DAEMON_LIFECYCLE_WEDGE" => AtmErrorCode::DaemonLifecycleWedge,
        "ATM_DAEMON_LAUNCH_GATE_REJECTED" => AtmErrorCode::DaemonLaunchGateRejected,
        "ATM_DAEMON_SERVING_STATE_REJECTED" => AtmErrorCode::DaemonServingStateRejected,
        "ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED" => AtmErrorCode::DaemonStaleOwnerRecoveryFailed,
        "ATM_DAEMON_AUTO_START_FAILED" => AtmErrorCode::DaemonAutoStartFailed,
        "ATM_DAEMON_CONNECTION_SATURATED" => AtmErrorCode::DaemonConnectionSaturated,
        "ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START" => {
            AtmErrorCode::BlockingBridgeDeadlineBeforeStart
        }
        "ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START" => {
            AtmErrorCode::BlockingBridgeDeadlineAfterStart
        }
        "REMOTE_DELIVERY_UNCONFIRMED" => AtmErrorCode::RemoteDeliveryUnconfirmed,
        "ATM_PEER_WIRE_MODE_INVALID" => AtmErrorCode::PeerWireModeInvalid,
        "ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN" => AtmErrorCode::PeerWireModeSourceForbidden,
        "ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED" => {
            AtmErrorCode::PeerWirePlaintextAuthenticationRequired
        }
        "ATM_PEER_CONFIG_VALIDATION_FAILED" => AtmErrorCode::PeerConfigValidationFailed,
        "ATM_CERTIFICATE_OPERATION_FAILED" => AtmErrorCode::CertificateOperationFailed,
        "ATM_PEER_AUTHENTICATION_FAILED" => AtmErrorCode::PeerAuthenticationFailed,
        "ATM_TRANSPORT_TIMEOUT" => AtmErrorCode::TransportTimeout,
        "ATM_TRANSPORT_PROTOCOL_FAILED" => AtmErrorCode::TransportProtocolFailed,
        "ATM_BIND_PREFLIGHT_FAILED" => AtmErrorCode::BindPreflightFailed,
        "ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE" => AtmErrorCode::ClientDaemonVersionIncompatible,
        "ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED" => {
            AtmErrorCode::DaemonAdvisorySessionAlreadyRegistered
        }
        "ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED" => {
            AtmErrorCode::DaemonAdvisorySessionNotRegistered
        }
        "ATM_DAEMON_ADVISORY_SESSION_CLEANUP_FAILED" => {
            AtmErrorCode::DaemonAdvisorySessionCleanupFailed
        }
        "ATM_ADDRESS_PARSE_FAILED" => AtmErrorCode::AddressParseFailed,
        "ATM_TEAM_UNAVAILABLE" => AtmErrorCode::TeamUnavailable,
        "ATM_TEAM_INVALID" => AtmErrorCode::TeamInvalid,
        "ATM_TEAM_NOT_FOUND" => AtmErrorCode::TeamNotFound,
        "ATM_AGENT_NOT_FOUND" => AtmErrorCode::AgentNotFound,
        _ => return None,
    })
}

fn parse_mailbox_or_validation_code(value: &str) -> Option<AtmErrorCode> {
    Some(match value {
        "ATM_MAILBOX_READ_FAILED" => AtmErrorCode::MailboxReadFailed,
        "ATM_MAILBOX_WRITE_FAILED" => AtmErrorCode::MailboxWriteFailed,
        "ATM_MAILBOX_LOCK_FAILED" => AtmErrorCode::MailboxLockFailed,
        "ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM" => AtmErrorCode::MailboxLockReadOnlyFilesystem,
        "ATM_MAILBOX_LOCK_TIMEOUT" => AtmErrorCode::MailboxLockTimeout,
        "ATM_INTERNAL_ERROR" => AtmErrorCode::InternalError,
        "ATM_MESSAGE_VALIDATION_FAILED" => AtmErrorCode::MessageValidationFailed,
        "ATM_TASK_NOT_FOUND" => AtmErrorCode::TaskNotFound,
        "ATM_TASK_ALREADY_ACTIVE" => AtmErrorCode::TaskAlreadyActive,
        "ATM_TASK_ALREADY_CLOSED" => AtmErrorCode::TaskAlreadyClosed,
        "ATM_TASK_NOT_COUNTERPARTY" => AtmErrorCode::TaskNotCounterparty,
        "ATM_TASK_STALE_COUNTERPARTY" => AtmErrorCode::TaskStaleCounterparty,
        "ATM_TASK_MOVE_INVALID" => AtmErrorCode::TaskMoveInvalid,
        "ATM_TASK_MAX_ACTIVE_REACHED" => AtmErrorCode::TaskMaxActiveReached,
        "ATM_SEARCH_LOCAL_ONLY" => AtmErrorCode::SearchLocalOnly,
        "ATM_LOCAL_HTTP_CAPABILITY_INVALID" => AtmErrorCode::LocalHttpCapabilityInvalid,
        "ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED" => {
            AtmErrorCode::LocalHttpEndpointSchemaUnsupported
        }
        "ATM_LOCAL_HTTP_ENDPOINT_MISSING" => AtmErrorCode::LocalHttpEndpointMissing,
        "ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK" => AtmErrorCode::LocalHttpEndpointNonLoopback,
        "ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING" => {
            AtmErrorCode::LocalHttpRuntimeDirectoryMissing
        }
        "ATM_LOCAL_HTTP_CAPABILITY_REVOKED" => AtmErrorCode::LocalHttpCapabilityRevoked,
        "ATM_MESSAGE_ID_CONFLICT" => AtmErrorCode::MessageIdConflict,
        "ATM_SELF_ADDRESSED_SEND_INVALID" => AtmErrorCode::SelfAddressedSendInvalid,
        "ATM_NUDGE_TEMPLATE_BODY_EMPTY" => AtmErrorCode::EmptyNudgeTemplateBody,
        "ATM_CALLER_CONTEXT_REQUEST_INVALID" => AtmErrorCode::CallerContextRequestInvalid,
        "TEMPLATE_CONTENT_NOT_UTF8" => AtmErrorCode::TemplateContentNotUtf8,
        "DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN" => AtmErrorCode::DecomposedTemplateIncludeForbidden,
        "TEMPLATE_LOAD_FAILED" => AtmErrorCode::TemplateLoadFailed,
        "TEMPLATE_HASH_API_FAILED" => AtmErrorCode::TemplateHashApiFailed,
        "TEMPLATE_INSPECTION_PARSE_FAILED" => AtmErrorCode::TemplateInspectionParseFailed,
        "TEMPLATE_REQUIRED_VARIABLE_MISSING" => AtmErrorCode::TemplateRequiredVariableMissing,
        "TEMPLATE_VARIABLE_RESOLUTION_FAILED" => AtmErrorCode::TemplateVariableResolutionFailed,
        "TEMPLATE_RENDER_VERIFICATION_FAILED" => AtmErrorCode::TemplateRenderVerificationFailed,
        "TEMPLATE_INCLUDE_UNRESOLVED" => AtmErrorCode::TemplateIncludeUnresolved,
        "TEMPLATE_CLASSIFICATION_INVALID" => AtmErrorCode::TemplateClassificationInvalid,
        "TEMPLATE_WORKFLOW_INVALID" => AtmErrorCode::TemplateWorkflowInvalid,
        "TEMPLATE_WORKFLOW_VALUE_INVALID" => AtmErrorCode::TemplateWorkflowValueInvalid,
        "TEMPLATE_TAG_RESERVED" => AtmErrorCode::TemplateTagReserved,
        "ATM_WORKFLOW_QUERY_INVALID" => AtmErrorCode::WorkflowQueryInvalid,
        "ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID" => AtmErrorCode::WorkflowTelemetryConfigInvalid,
        "ATM_TELEMETRY_EXPORT_CONFIG_INVALID" => AtmErrorCode::TelemetryExportConfigInvalid,
        "ATM_WORKFLOW_TELEMETRY_DROPPED" => AtmErrorCode::WorkflowTelemetryDropped,
        "ATM_SERIALIZATION_FAILED" => AtmErrorCode::SerializationFailed,
        "ATM_FILE_POLICY_REJECTED" => AtmErrorCode::FilePolicyRejected,
        "ATM_FILE_REFERENCE_REWRITE_FAILED" => AtmErrorCode::FileReferenceRewriteFailed,
        "ATM_WAIT_TIMEOUT" => AtmErrorCode::WaitTimeout,
        "ATM_ACK_INVALID_STATE" => AtmErrorCode::AckInvalidState,
        "ATM_CLEAR_INVALID_STATE" => AtmErrorCode::ClearInvalidState,
        _ => return None,
    })
}

fn parse_observability_or_warning_code(value: &str) -> Option<AtmErrorCode> {
    Some(match value {
        "ATM_OBSERVABILITY_EMIT_FAILED" => AtmErrorCode::ObservabilityEmitFailed,
        "ATM_OBSERVABILITY_QUERY_FAILED" => AtmErrorCode::ObservabilityQueryFailed,
        "ATM_OBSERVABILITY_FOLLOW_FAILED" => AtmErrorCode::ObservabilityFollowFailed,
        "ATM_OBSERVABILITY_HEALTH_FAILED" => AtmErrorCode::ObservabilityHealthFailed,
        "ATM_OBSERVABILITY_BOOTSTRAP_FAILED" => AtmErrorCode::ObservabilityBootstrapFailed,
        "ATM_OBSERVABILITY_HEALTH_OK" => AtmErrorCode::ObservabilityHealthOk,
        "ATM_RETAINED_DIAGNOSTICS_HEALTH_OK" => AtmErrorCode::RetainedDiagnosticsHealthOk,
        "ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED" => AtmErrorCode::WarningInvalidTeamMemberSkipped,
        "ATM_WARNING_MAILBOX_RECORD_SKIPPED" => AtmErrorCode::WarningMailboxRecordSkipped,
        "ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED" => AtmErrorCode::WarningMalformedAtmFieldIgnored,
        "ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED" => {
            AtmErrorCode::WarningObservabilityHealthDegraded
        }
        "ATM_WARNING_RETAINED_DIAGNOSTICS_DEGRADED" => {
            AtmErrorCode::WarningRetainedDiagnosticsDegraded
        }
        "ATM_WARNING_SQLITE_HEALTH_DEGRADED" => AtmErrorCode::WarningSqliteHealthDegraded,
        "ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED" => AtmErrorCode::WarningOriginInboxEntrySkipped,
        "ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK" => {
            AtmErrorCode::WarningMissingTeamConfigFallback
        }
        "ATM_WARNING_SEND_ALERT_STATE_DEGRADED" => AtmErrorCode::WarningSendAlertStateDegraded,
        "ATM_WARNING_IDENTITY_DRIFT" => AtmErrorCode::WarningIdentityDrift,
        "ATM_WARNING_ROSTER_DRIFT" => AtmErrorCode::WarningRosterDrift,
        "ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET" => AtmErrorCode::WarningHerdrUnnamedAgentTarget,
        "ATM_WARNING_BASELINE_MEMBER_MISSING" => AtmErrorCode::WarningBaselineMemberMissing,
        "ATM_WARNING_RESTORE_IN_PROGRESS" => AtmErrorCode::WarningRestoreInProgress,
        "ATM_WARNING_STALE_MAILBOX_LOCK" => AtmErrorCode::WarningStaleMailboxLock,
        "ATM_WARNING_HOOK_SKIPPED" => AtmErrorCode::WarningHookSkipped,
        "ATM_WARNING_HOOK_EXECUTION_FAILED" => AtmErrorCode::WarningHookExecutionFailed,
        "ATM_ROSTER_NO_LEAD" => AtmErrorCode::RosterNoLead,
        "ATM_ROSTER_MULTIPLE_LEADS" => AtmErrorCode::RosterMultipleLeads,
        "ATM_ROSTER_RESERVED_NAME" => AtmErrorCode::RosterReservedName,
        "ATM_TASK_STALLED" => AtmErrorCode::TaskStalled,
        "ATM_MEMBER_BLOCKED" => AtmErrorCode::MemberBlocked,
        "ATM_ROSTER_MIXED_LOCAL_BACKEND" => AtmErrorCode::RosterMixedLocalBackend,
        "ATM_HERDR_AGENT_NOT_VISIBLE" => AtmErrorCode::HerdrAgentNotVisible,
        _ => return None,
    })
}

fn parse_post_send_or_misc_code(value: &str) -> Option<AtmErrorCode> {
    Some(match value {
        "ATM_POST_SEND_PANE_MISSING" => AtmErrorCode::PostSendPaneMissing,
        "ATM_POST_SEND_TMUX_SEND_FAILED" => AtmErrorCode::PostSendTmuxSendFailed,
        "ATM_POST_SEND_HERDR_PROMPT_FAILED" => AtmErrorCode::PostSendHerdrPromptFailed,
        "ATM_HERDR_PROMPT_FAILED" => AtmErrorCode::HerdrPromptFailed,
        "ATM_HERDR_UNAVAILABLE" => AtmErrorCode::HerdrUnavailable,
        "ATM_POST_SEND_GRAFT_UNAVAILABLE" => AtmErrorCode::PostSendGraftUnavailable,
        "ATM_GRAFT_RECEIVER_ALREADY_ACTIVE" => AtmErrorCode::GraftReceiverAlreadyActive,
        "ATM_GRAFT_RECEIVER_NOT_OWNER" => AtmErrorCode::GraftReceiverNotOwner,
        "ATM_GRAFT_RECEIVER_NOT_REGISTERED" => AtmErrorCode::GraftReceiverNotRegistered,
        "ATM_POST_SEND_ADVISORY_DELIVERY_FAILED" => AtmErrorCode::PostSendAdvisoryDeliveryFailed,
        "ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED" => {
            AtmErrorCode::TestFakeTransportInjectionFailed
        }
        "ATM_HELP_TOPIC_NOT_FOUND" => AtmErrorCode::HelpTopicNotFound,
        "ATM_HOOK_MODULE_INVALID" => AtmErrorCode::HookModuleInvalid,
        "ATM_CRON_EXPR_INVALID" => AtmErrorCode::CronExprInvalid,
        "ATM_CRON_TRIGGER_DELAY_INVALID" => AtmErrorCode::CronTriggerDelayInvalid,
        "ATM_HOOK_REFUSED" => AtmErrorCode::HookRefused,
        "ATM_HOOK_EXIT" => AtmErrorCode::HookExit,
        "ATM_HOOK_TIMEOUT" => AtmErrorCode::HookTimeout,
        "ATM_HOOK_MALFORMED" => AtmErrorCode::HookMalformed,
        "ATM_STORE_QUERY_FAILED" => AtmErrorCode::StoreQueryFailed,
        "ATM_TOOL_SENDER_UNREGISTERED" => AtmErrorCode::ToolSenderUnregistered,
        "ATM_TOOL_SENDER_RESERVED" => AtmErrorCode::ToolSenderReserved,
        "ATM_TOOL_SENDER_UNAUTHORIZED" => AtmErrorCode::ToolSenderUnauthorized,
        "ATM_TOOL_KEY_UNKNOWN" => AtmErrorCode::ToolKeyUnknown,
        "ATM_TOOL_KEY_REVOKED" => AtmErrorCode::ToolKeyRevoked,
        "ATM_TOOL_NONCE_REPLAY" => AtmErrorCode::ToolNonceReplay,
        "ATM_TOOL_HOST_MISMATCH" => AtmErrorCode::ToolHostMismatch,
        "ATM_TOOL_GENERATION_CONFLICT" => AtmErrorCode::ToolGenerationConflict,
        "ATM_TOOL_SIGNATURE_INVALID" => AtmErrorCode::ToolSignatureInvalid,
        "ATM_TOOL_REQUEST_EXPIRED" => AtmErrorCode::ToolRequestExpired,
        "ATM_TOOL_COMMIT_UNCERTAIN" => AtmErrorCode::ToolCommitUncertain,
        _ => return None,
    })
}

impl fmt::Display for AtmErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for AtmErrorCode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AtmErrorCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}
