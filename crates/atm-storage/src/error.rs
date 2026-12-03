use std::fmt;

use serde::{Deserialize, Serialize};

pub use crate::error_codes::AtmErrorCode;

/// ATM's sole serializable error contract.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtmError {
    code: AtmErrorCode,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
}

impl AtmError {
    /// Constructs the canonical error shape through the centralized catalog.
    pub fn new(code: AtmErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            message: crate::error_catalog::render(code, detail),
            cause: None,
        }
    }

    pub(crate) fn with_recovery(
        code: AtmErrorCode,
        detail: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Self {
        Self {
            code,
            message: format!("{}\n  Recovery: {}", detail.into(), recovery.into()),
            cause: None,
        }
    }

    /// Constructs the canonical error using the catalog's code-owned text.
    pub fn for_code(code: AtmErrorCode) -> Self {
        Self {
            code,
            message: crate::error_catalog::render_code(code),
            cause: None,
        }
    }

    #[must_use]
    pub const fn code(&self) -> AtmErrorCode {
        self.code
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the machine-preserved lower-level cause, when an adapter has one.
    #[must_use]
    pub fn cause(&self) -> Option<&str> {
        self.cause.as_deref()
    }

    /// Attaches a lower-level adapter cause without changing the stable code or message.
    #[must_use]
    pub fn with_cause(mut self, cause: impl fmt::Display) -> Self {
        self.cause = Some(cause.to_string());
        self
    }

    /// Adds caller-owned detail without changing the error's typed code,
    /// recovery guidance, or adapter-provided cause.
    #[must_use]
    pub fn with_context(mut self, prefix: impl fmt::Display) -> Self {
        self.message = format!("{prefix}: {}", self.message);
        self
    }

    /// Returns the detail portion for a higher-level constructor. This avoids
    /// embedding catalog-rendered recovery guidance into another catalog error.
    #[must_use]
    pub fn detail(&self) -> &str {
        self.message
            .split_once("\n  Recovery: ")
            .map_or(self.message(), |(detail, _)| detail)
    }

    /// Returns recovery guidance for doctor findings.
    #[must_use]
    pub fn remediation(&self) -> &str {
        self.message.split_once("\n  Recovery: ").map_or_else(
            || crate::error_catalog::guidance(self.code),
            |(_, guidance)| guidance,
        )
    }

    #[must_use]
    pub fn into_message(self) -> String {
        self.message
    }

    #[must_use]
    pub fn is_validation(&self) -> bool {
        matches!(
            self.code,
            AtmErrorCode::MessageValidationFailed
                | AtmErrorCode::TaskNotFound
                | AtmErrorCode::TaskAlreadyActive
                | AtmErrorCode::TaskAlreadyClosed
                | AtmErrorCode::TaskNotCounterparty
                | AtmErrorCode::TaskStaleCounterparty
                | AtmErrorCode::TaskMoveInvalid
                | AtmErrorCode::TaskMaxActiveReached
                | AtmErrorCode::PeerWireModeInvalid
                | AtmErrorCode::PeerWireModeSourceForbidden
                | AtmErrorCode::PeerWirePlaintextAuthenticationRequired
                | AtmErrorCode::HookModuleInvalid
                | AtmErrorCode::CronExprInvalid
                | AtmErrorCode::CronTriggerDelayInvalid
                | AtmErrorCode::HookRefused
        )
    }

    #[must_use]
    pub fn is_daemon_unavailable(&self) -> bool {
        self.code == AtmErrorCode::DaemonUnavailable
    }

    #[must_use]
    pub fn is_config(&self) -> bool {
        matches!(
            self.code,
            AtmErrorCode::ConfigHomeUnavailable
                | AtmErrorCode::ConfigParseFailed
                | AtmErrorCode::ConfigRetiredHookMembersKey
                | AtmErrorCode::ConfigRetiredLegacyHookKeys
                | AtmErrorCode::ConfigTeamParseFailed
                | AtmErrorCode::ConfigTeamMissing
        )
    }

    #[must_use]
    pub fn is_observability_bootstrap(&self) -> bool {
        self.code == AtmErrorCode::ObservabilityBootstrapFailed
    }

    pub fn home_directory_unavailable() -> Self {
        Self::new(
            AtmErrorCode::ConfigHomeUnavailable,
            "home directory is unavailable",
        )
    }

    pub fn atm_home_unresolved(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::AtmHomeUnresolved, message)
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::ConfigParseFailed, message)
    }

    pub fn address_parse(message: impl Into<String>) -> Self {
        Self::new(
            AtmErrorCode::AddressParseFailed,
            format!("address parse failed: {}", message.into()),
        )
    }

    pub fn identity_unavailable() -> Self {
        Self::new(
            AtmErrorCode::IdentityUnavailable,
            "identity is not configured",
        )
    }

    pub fn identity_invalid(message: impl Into<String>) -> Self {
        Self::new(
            AtmErrorCode::IdentityInvalid,
            format!("caller identity is invalid: {}", message.into()),
        )
    }

    pub fn identity_conflict(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::IdentityConflict, message)
    }

    pub fn member_already_exists(member: &str, team: &str) -> Self {
        Self::new(
            AtmErrorCode::MemberAlreadyExists,
            format!("member '{member}' already exists in team '{team}'"),
        )
    }

    pub fn member_not_found(member: &str, team: &str) -> Self {
        Self::new(
            AtmErrorCode::MemberNotFound,
            format!("member '{member}' was not found in team '{team}'"),
        )
    }

    pub fn daemon_unavailable(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonUnavailable, message)
    }

    pub fn daemon_unavailable_with_recovery(
        message: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Self {
        Self::with_recovery(AtmErrorCode::DaemonUnavailable, message, recovery)
    }

    /// Local persistence completed, but the peer did not accept the immutable
    /// write before the caller's shared deadline. Retrying uses the same ULID.
    pub fn remote_delivery_unconfirmed(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::RemoteDeliveryUnconfirmed, message)
    }

    /// Reports an unsupported daemon peer-wire launch argument.
    pub fn peer_wire_mode_invalid(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::PeerWireModeInvalid, message)
    }

    /// Reports an unsupported durable or environment peer-wire selector.
    pub fn peer_wire_mode_source_forbidden(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::PeerWireModeSourceForbidden, message)
    }

    /// Reports an attempt to treat untrusted plaintext diagnostics as
    /// authenticated peer transport.
    pub fn peer_wire_plaintext_authentication_required(message: impl Into<String>) -> Self {
        Self::new(
            AtmErrorCode::PeerWirePlaintextAuthenticationRequired,
            message,
        )
    }

    pub fn peer_config_validation(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::PeerConfigValidationFailed, message)
    }

    pub fn certificate_operation(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::CertificateOperationFailed, message)
    }

    /// Reports a fail-closed mismatch between a configured peer authority and
    /// the certificate presented during mutual TLS.
    pub fn peer_authentication(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::PeerAuthenticationFailed, message)
    }

    /// Reports a bounded peer transport operation that exceeded its deadline.
    pub fn transport_timeout(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::TransportTimeout, message)
    }

    /// Reports a non-authentication peer transport handshake failure.
    pub fn transport_protocol(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::TransportProtocolFailed, message)
    }

    pub fn bind_preflight(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::BindPreflightFailed, message)
    }

    /// Builds an unavailable-daemon error while preserving its adapter-level cause.
    pub fn daemon_unavailable_with_cause(
        message: impl Into<String>,
        cause: impl fmt::Display,
    ) -> Self {
        Self::daemon_unavailable(message).with_cause(cause)
    }

    pub fn runtime_root_invalid(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::RuntimeRootInvalid, message)
    }

    pub fn runtime_bootstrap_refused(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::RuntimeBootstrapRefused, message)
    }

    pub fn socket_override_forbidden(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::SocketOverrideForbidden, message)
    }

    pub fn daemon_may_have_executed(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonMayHaveExecuted, message)
    }

    pub fn daemon_lifecycle_wedge(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonLifecycleWedge, message)
    }

    pub fn daemon_advisory_session_already_registered(message: impl Into<String>) -> Self {
        Self::new(
            AtmErrorCode::DaemonAdvisorySessionAlreadyRegistered,
            message,
        )
    }

    pub fn daemon_advisory_session_not_registered(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonAdvisorySessionNotRegistered, message)
    }

    pub fn daemon_advisory_session_cleanup_failed(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonAdvisorySessionCleanupFailed, message)
    }

    pub fn daemon_launch_gate_rejected(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonLaunchGateRejected, message)
    }

    pub fn daemon_serving_state_rejected(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonServingStateRejected, message)
    }

    pub fn daemon_stale_owner_recovery_failed(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonStaleOwnerRecoveryFailed, message)
    }

    pub fn daemon_auto_start_failed(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonAutoStartFailed, message)
    }

    /// Reports bounded daemon admission capacity without claiming the daemon is unavailable.
    pub fn daemon_connection_saturated(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::DaemonConnectionSaturated, message)
    }

    pub fn daemon_connection_saturated_with_recovery(
        message: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Self {
        Self::with_recovery(AtmErrorCode::DaemonConnectionSaturated, message, recovery)
    }

    pub fn help_topic_not_found(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::HelpTopicNotFound, message)
    }

    pub fn test_fake_transport_injection_failed(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::TestFakeTransportInjectionFailed, message)
    }

    pub fn team_unavailable() -> Self {
        Self::new(AtmErrorCode::TeamUnavailable, "team is not configured")
    }

    pub fn team_invalid(message: impl Into<String>) -> Self {
        Self::new(
            AtmErrorCode::TeamInvalid,
            format!("caller team is invalid: {}", message.into()),
        )
    }

    pub fn team_not_found(team: &str) -> Self {
        Self::new(
            AtmErrorCode::TeamNotFound,
            format!("team '{team}' was not found"),
        )
    }

    pub fn agent_not_found(agent: &str, team: &str) -> Self {
        Self::new(
            AtmErrorCode::AgentNotFound,
            format!(
                "agent '{agent}' was not found in team '{team}'; add it with `atm teams add-member {team} {agent}`"
            ),
        )
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::MessageValidationFailed, message)
    }

    /// Rejects an invalid bounded local workflow query before it reaches a
    /// storage adapter or telemetry producer.
    pub fn workflow_query_invalid(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::WorkflowQueryInvalid, message)
    }

    /// Denies the intentionally local-only message-search capability before a
    /// peer request can select any storage adapter.
    pub fn search_local_only() -> Self {
        Self::new(
            AtmErrorCode::SearchLocalOnly,
            "message search is available only through authenticated local HTTP adapters",
        )
    }

    /// Rejects a template before catalog or decomposed-message admission when
    /// its immutable raw bytes cannot be represented by the UTF-8 projection.
    pub fn template_content_not_utf8() -> Self {
        Self::for_code(AtmErrorCode::TemplateContentNotUtf8)
    }

    /// Builds a validation error whose recovery is specific to the rejected CLI input.
    pub fn validation_with_recovery(
        message: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Self {
        Self::with_recovery(AtmErrorCode::MessageValidationFailed, message, recovery)
    }

    /// Rejects starting a task when the member has reached their active-task limit.
    pub fn task_max_active_reached(
        message: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Self {
        Self::with_recovery(AtmErrorCode::TaskMaxActiveReached, message, recovery)
    }

    pub fn local_http_capability_invalid(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::LocalHttpCapabilityInvalid, message)
    }

    pub fn local_http_endpoint_schema_unsupported(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::LocalHttpEndpointSchemaUnsupported, message)
    }

    pub fn local_http_endpoint_missing(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::LocalHttpEndpointMissing, message)
    }

    pub fn local_http_endpoint_non_loopback(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::LocalHttpEndpointNonLoopback, message)
    }

    pub fn local_http_runtime_directory_missing(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::LocalHttpRuntimeDirectoryMissing, message)
    }

    pub fn local_http_capability_revoked() -> Self {
        Self::new(
            AtmErrorCode::LocalHttpCapabilityRevoked,
            "local HTTP endpoint record is revoked",
        )
    }

    pub fn message_id_conflict(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::MessageIdConflict, message)
    }

    pub fn self_addressed_send_invalid(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::SelfAddressedSendInvalid, message)
    }

    pub fn empty_nudge_template_body() -> Self {
        Self::new(
            AtmErrorCode::EmptyNudgeTemplateBody,
            "built-in nudge template body must be non-empty",
        )
    }

    pub fn caller_context_request_invalid(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::CallerContextRequestInvalid, message)
    }

    /// Rejects an include/import in a template that must render without filesystem access.
    pub fn decomposed_template_include_forbidden() -> Self {
        Self::new(
            AtmErrorCode::DecomposedTemplateIncludeForbidden,
            "template dependencies are forbidden for the decomposed render operation",
        )
    }

    pub fn template_required_variable_missing(variable: &str) -> Self {
        Self::new(
            AtmErrorCode::TemplateRequiredVariableMissing,
            format!("template required variable '{variable}' is missing"),
        )
    }

    pub fn template_render_verification_failed(cause: impl fmt::Display) -> Self {
        Self::new(
            AtmErrorCode::TemplateRenderVerificationFailed,
            "template verification render failed",
        )
        .with_cause(cause)
    }

    /// Reports a strict-render validation failure other than a missing required
    /// frontmatter variable. The diagnostic holds no rendered content.
    pub fn template_variable_resolution_failed(diagnostic: impl fmt::Display) -> Self {
        Self::new(
            AtmErrorCode::TemplateVariableResolutionFailed,
            format!("template variable resolution failed: {diagnostic}"),
        )
    }

    /// Reports invalid checked JSON without exposing rendered template content.
    ///
    /// `sc-composer` 1.4.x automatically emits complete JSON values. Older
    /// templates that manually quoted a placeholder therefore become invalid
    /// JSON after rendering. The public diagnostic gives an agent a concrete,
    /// safe migration path while the lower-level parser diagnostic remains a
    /// machine-preserved cause only.
    pub fn template_json_escape_migration_required(cause: impl fmt::Display) -> Self {
        Self::new(
            AtmErrorCode::TemplateRenderVerificationFailed,
            "JSON template rendered invalid output after checked composition. If it manually quotes a placeholder such as `\"{{ value }}\"`, migrate it to `{{ value }}` for sc-compose automatic JSON escaping, or declare `json_escape_mode: legacy` in the template frontmatter.",
        )
        .with_cause(cause)
    }

    pub fn template_include_unresolved(cause: impl fmt::Display) -> Self {
        Self::new(
            AtmErrorCode::TemplateIncludeUnresolved,
            "template include could not be resolved within its declared root",
        )
        .with_cause(cause)
    }

    pub fn missing_document(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::ConfigTeamMissing, message)
    }

    pub fn file_policy(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::FilePolicyRejected, message)
    }

    pub fn mailbox_read(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::MailboxReadFailed, message)
    }

    pub fn mailbox_lock(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::MailboxLockFailed, message)
    }

    pub fn mailbox_lock_read_only_filesystem(
        operation: impl fmt::Display,
        path: &std::path::Path,
    ) -> Self {
        Self::new(
            AtmErrorCode::MailboxLockReadOnlyFilesystem,
            format!(
                "mailbox lock {operation} failed for {}: filesystem is read-only",
                path.display()
            ),
        )
    }

    pub fn mailbox_lock_timeout(path: &std::path::Path) -> Self {
        Self::new(
            AtmErrorCode::MailboxLockTimeout,
            format!("timed out waiting for mailbox lock on {}", path.display()),
        )
    }

    pub fn mailbox_write(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::MailboxWriteFailed, message)
    }

    pub fn observability_emit(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::ObservabilityEmitFailed, message)
    }

    pub fn observability_bootstrap(message: impl Into<String>) -> Self {
        let detail = message.into();
        let guidance = if detail.starts_with("failed to create retained log directory") {
            "Create the retained-log directory or repair its ownership and permissions, then retry."
        } else if detail.starts_with("failed to open retained log file") {
            "Make the retained log path a writable regular file, then retry."
        } else if detail.starts_with("invalid ATM_LOG value") {
            "Set ATM_LOG to trace, debug, info, warn, error, or off, then retry."
        } else {
            crate::error_catalog::guidance(AtmErrorCode::ObservabilityBootstrapFailed)
        };
        Self {
            code: AtmErrorCode::ObservabilityBootstrapFailed,
            message: format!("{detail}\n  Recovery: {guidance}"),
            cause: None,
        }
    }

    pub fn observability_query(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::ObservabilityQueryFailed, message)
    }

    pub fn observability_follow(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::ObservabilityFollowFailed, message)
    }

    pub fn observability_health(message: impl Into<String>) -> Self {
        Self::new(AtmErrorCode::ObservabilityHealthFailed, message)
    }
}

impl fmt::Display for AtmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AtmError {}

impl From<serde_json::Error> for AtmError {
    fn from(source: serde_json::Error) -> Self {
        Self::new(
            AtmErrorCode::SerializationFailed,
            format!("json error: {source}"),
        )
    }
}

impl From<toml::de::Error> for AtmError {
    fn from(source: toml::de::Error) -> Self {
        Self::new(
            AtmErrorCode::ConfigParseFailed,
            format!("toml error: {source}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{AtmError, AtmErrorCode};

    #[test]
    fn serializes_only_the_error_contract() {
        let error = AtmError::new(AtmErrorCode::MemberNotFound, "member missing");

        assert_eq!(
            serde_json::to_string(&error).expect("serialize error"),
            r#"{"code":"ATM_MEMBER_NOT_FOUND","message":"member missing\n  Recovery: Confirm the target team and member before retrying."}"#
        );
    }

    #[test]
    fn member_not_found_preserves_its_stable_code() {
        let error = AtmError::member_not_found("test-agent", "test-team");

        assert_eq!(error.code(), AtmErrorCode::MemberNotFound);
    }

    #[test]
    fn template_variable_resolution_uses_one_diagnostic_and_recovery_guidance() {
        let error = AtmError::template_variable_resolution_failed("unbound variable 'missing'");

        assert_eq!(error.code(), AtmErrorCode::TemplateVariableResolutionFailed);
        assert_eq!(
            error
                .message()
                .matches("unbound variable 'missing'")
                .count(),
            1
        );
        assert!(error.cause().is_none());
        assert!(error.remediation().contains("provide values"));
    }

    #[test]
    fn template_required_variable_missing_preserves_its_stable_code() {
        let error = AtmError::template_required_variable_missing("ATM_TEAM");

        assert_eq!(error.code(), AtmErrorCode::TemplateRequiredVariableMissing);
        assert!(error.message().contains("ATM_TEAM"));
    }

    #[test]
    fn agent_not_found_names_the_roster_repair_command() {
        let error = AtmError::agent_not_found("test-agent", "test-team");

        assert_eq!(error.code(), AtmErrorCode::AgentNotFound);
        assert!(
            error
                .message()
                .contains("atm teams add-member test-team test-agent")
        );
    }

    #[test]
    fn remote_delivery_unconfirmed_has_its_stable_wire_code() {
        let error = AtmError::remote_delivery_unconfirmed("peer response deadline elapsed");

        assert_eq!(error.code().as_str(), "REMOTE_DELIVERY_UNCONFIRMED");
        assert!(matches!(
            "REMOTE_DELIVERY_UNCONFIRMED".parse::<AtmErrorCode>(),
            Ok(AtmErrorCode::RemoteDeliveryUnconfirmed)
        ));
    }

    #[test]
    fn peer_wire_policy_errors_keep_structured_codes_and_actionable_recovery() {
        let cases = [
            (
                AtmError::peer_wire_mode_invalid("unsupported value"),
                "ATM_PEER_WIRE_MODE_INVALID",
                "mutual-tls",
            ),
            (
                AtmError::peer_wire_mode_source_forbidden("ATM_PEER_WIRE_SECURITY"),
                "ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN",
                "daemon launch argument",
            ),
            (
                AtmError::peer_wire_plaintext_authentication_required("authenticated proof"),
                "ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED",
                "mutual-TLS mode",
            ),
        ];

        for (error, code, recovery) in cases {
            assert_eq!(error.code().as_str(), code);
            assert!(
                error.is_validation(),
                "peer-wire policy errors are launch validation failures"
            );
            assert!(error.message().contains(recovery));
            assert!(
                serde_json::to_string(&error)
                    .expect("serialize structured peer-wire error")
                    .contains(code)
            );
        }
    }

    #[test]
    fn detail_prevents_nested_recovery_guidance() {
        let inner = AtmError::validation("invalid caller identity");
        let outer = AtmError::identity_invalid(inner.detail());

        assert_eq!(outer.message().matches("Recovery:").count(), 1);
        assert!(outer.message().contains("invalid caller identity"));
    }

    #[test]
    fn observability_bootstrap_guidance_matches_the_failing_os_operation() {
        let directory = AtmError::observability_bootstrap(
            "failed to create retained log directory /tmp/atm/logs: permission denied",
        );
        let file = AtmError::observability_bootstrap(
            "failed to open retained log file /tmp/atm/logs/atm.log.jsonl during startup: is a directory",
        );

        assert!(
            directory
                .remediation()
                .contains("ownership and permissions")
        );
        assert!(file.remediation().contains("writable regular file"));
    }

    #[test]
    fn herdr_and_mixed_backend_codes_have_specific_catalog_guidance() {
        let codes = [
            AtmErrorCode::RosterMixedLocalBackend,
            AtmErrorCode::HerdrAgentNotVisible,
            AtmErrorCode::PostSendHerdrPromptFailed,
            AtmErrorCode::HerdrPromptFailed,
            AtmErrorCode::HerdrUnavailable,
            AtmErrorCode::RosterNoLead,
            AtmErrorCode::RosterMultipleLeads,
            AtmErrorCode::RosterReservedName,
            AtmErrorCode::TaskStalled,
            AtmErrorCode::MemberBlocked,
        ];
        for code in codes {
            let error = AtmError::for_code(code);
            assert!(!error.remediation().contains("logged diagnostic"));
            assert!(!error.message().contains("Inspect the logged diagnostic"));
        }
    }

    #[test]
    fn adapter_cause_is_preserved_without_changing_the_error_code() {
        let error = AtmError::daemon_unavailable_with_cause(
            "daemon connection failed",
            std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "connection refused"),
        );

        assert_eq!(error.code(), AtmErrorCode::DaemonUnavailable);
        assert_eq!(error.cause(), Some("connection refused"));
        assert!(
            serde_json::to_string(&error)
                .expect("serialize error")
                .contains(r#""cause":"connection refused""#)
        );
    }

    #[test]
    fn context_preserves_code_cause_detail_and_recovery() {
        let error = AtmError::template_render_verification_failed("adapter rejected body")
            .with_context("stored template notice.md.j2");

        assert_eq!(error.code(), AtmErrorCode::TemplateRenderVerificationFailed);
        assert_eq!(error.cause(), Some("adapter rejected body"));
        assert!(error.detail().starts_with("stored template notice.md.j2:"));
        assert_eq!(error.message().matches("Recovery:").count(), 1);
    }

    #[test]
    fn daemon_may_have_executed_is_fail_closed_before_a_new_attempt() {
        let error = AtmError::daemon_may_have_executed("request write was interrupted");

        assert_eq!(error.code(), AtmErrorCode::DaemonMayHaveExecuted);
        assert!(error.message().contains("Inspect the mailbox"));
        assert!(error.message().contains("before attempting"));
        assert!(!error.message().contains("retry this"));
    }

    #[test]
    fn decomposed_template_include_forbidden_has_its_stable_wire_code() {
        let error = AtmError::decomposed_template_include_forbidden();

        assert_eq!(
            error.code().as_str(),
            "DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN"
        );
        assert!(matches!(
            "DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN".parse::<AtmErrorCode>(),
            Ok(AtmErrorCode::DecomposedTemplateIncludeForbidden)
        ));
    }
}
