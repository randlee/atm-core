//! Stable ATM error-code vocabulary shared across crate layers.
//!
//! This crate is intentionally dependency-light so lower-layer contracts can
//! classify failures without depending on the higher-level `atm-core` crate.

mod error_codes;

pub use error_codes::{AtmErrorCode, UnknownAtmErrorCode};

#[cfg(test)]
mod tests {
    use super::AtmErrorCode;

    #[test]
    fn remote_delivery_unconfirmed_keeps_its_stable_wire_code() {
        assert_eq!(
            AtmErrorCode::RemoteDeliveryUnconfirmed.as_str(),
            "REMOTE_DELIVERY_UNCONFIRMED"
        );
        assert_eq!(
            "REMOTE_DELIVERY_UNCONFIRMED".parse::<AtmErrorCode>(),
            Ok(AtmErrorCode::RemoteDeliveryUnconfirmed)
        );
    }

    #[test]
    fn peer_wire_policy_error_codes_keep_their_stable_wire_spellings() {
        for (code, wire) in [
            (
                AtmErrorCode::PeerWireModeInvalid,
                "ATM_PEER_WIRE_MODE_INVALID",
            ),
            (
                AtmErrorCode::PeerWireModeSourceForbidden,
                "ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN",
            ),
            (
                AtmErrorCode::PeerWirePlaintextAuthenticationRequired,
                "ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn timeout_and_protocol_error_codes_keep_their_stable_wire_spellings() {
        for (code, wire) in [
            (AtmErrorCode::TransportTimeout, "ATM_TRANSPORT_TIMEOUT"),
            (
                AtmErrorCode::TransportProtocolFailed,
                "ATM_TRANSPORT_PROTOCOL_FAILED",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn hook_and_cron_error_codes_keep_their_stable_wire_spellings() {
        for (code, wire) in [
            (AtmErrorCode::HookModuleInvalid, "ATM_HOOK_MODULE_INVALID"),
            (AtmErrorCode::CronExprInvalid, "ATM_CRON_EXPR_INVALID"),
            (
                AtmErrorCode::CronTriggerDelayInvalid,
                "ATM_CRON_TRIGGER_DELAY_INVALID",
            ),
            (AtmErrorCode::HookRefused, "ATM_HOOK_REFUSED"),
            (AtmErrorCode::HookExit, "ATM_HOOK_EXIT"),
            (AtmErrorCode::HookTimeout, "ATM_HOOK_TIMEOUT"),
            (AtmErrorCode::HookMalformed, "ATM_HOOK_MALFORMED"),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn tool_sender_error_codes_keep_distinct_stable_wire_spellings() {
        for (code, wire) in [
            (
                AtmErrorCode::ToolSenderUnregistered,
                "ATM_TOOL_SENDER_UNREGISTERED",
            ),
            (AtmErrorCode::ToolSenderReserved, "ATM_TOOL_SENDER_RESERVED"),
            (
                AtmErrorCode::ToolSenderUnauthorized,
                "ATM_TOOL_SENDER_UNAUTHORIZED",
            ),
            (AtmErrorCode::ToolKeyUnknown, "ATM_TOOL_KEY_UNKNOWN"),
            (AtmErrorCode::ToolKeyRevoked, "ATM_TOOL_KEY_REVOKED"),
            (AtmErrorCode::ToolNonceReplay, "ATM_TOOL_NONCE_REPLAY"),
            (AtmErrorCode::ToolHostMismatch, "ATM_TOOL_HOST_MISMATCH"),
            (
                AtmErrorCode::ToolGenerationConflict,
                "ATM_TOOL_GENERATION_CONFLICT",
            ),
            (
                AtmErrorCode::ToolSignatureInvalid,
                "ATM_TOOL_SIGNATURE_INVALID",
            ),
            (AtmErrorCode::ToolRequestExpired, "ATM_TOOL_REQUEST_EXPIRED"),
            (
                AtmErrorCode::ToolCommitUncertain,
                "ATM_TOOL_COMMIT_UNCERTAIN",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn blocking_bridge_deadline_codes_keep_distinct_stable_wire_spellings() {
        for (code, wire) in [
            (
                AtmErrorCode::BlockingBridgeDeadlineBeforeStart,
                "ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START",
            ),
            (
                AtmErrorCode::BlockingBridgeDeadlineAfterStart,
                "ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn error_codes_round_trip_through_json() {
        let code = AtmErrorCode::MessageValidationFailed;
        let encoded = serde_json::to_string(&code).expect("serialize error code");
        let decoded: AtmErrorCode = serde_json::from_str(&encoded).expect("deserialize error code");

        assert_eq!(decoded, code);
    }

    #[test]
    fn task_rejection_codes_keep_distinct_stable_wire_spellings() {
        for (code, wire) in [
            (AtmErrorCode::TaskNotFound, "ATM_TASK_NOT_FOUND"),
            (AtmErrorCode::TaskAlreadyActive, "ATM_TASK_ALREADY_ACTIVE"),
            (AtmErrorCode::TaskAlreadyClosed, "ATM_TASK_ALREADY_CLOSED"),
            (
                AtmErrorCode::TaskNotCounterparty,
                "ATM_TASK_NOT_COUNTERPARTY",
            ),
            (
                AtmErrorCode::TaskStaleCounterparty,
                "ATM_TASK_STALE_COUNTERPARTY",
            ),
            (AtmErrorCode::TaskMoveInvalid, "ATM_TASK_MOVE_INVALID"),
            (
                AtmErrorCode::TaskMaxActiveReached,
                "ATM_TASK_MAX_ACTIVE_REACHED",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn retained_diagnostics_codes_keep_distinct_stable_wire_spellings() {
        for (code, wire) in [
            (
                AtmErrorCode::RetainedDiagnosticsHealthOk,
                "ATM_RETAINED_DIAGNOSTICS_HEALTH_OK",
            ),
            (
                AtmErrorCode::WarningRetainedDiagnosticsDegraded,
                "ATM_WARNING_RETAINED_DIAGNOSTICS_DEGRADED",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }

    #[test]
    fn template_send_error_codes_keep_their_stable_wire_spelling() {
        for (code, wire) in [
            (AtmErrorCode::TemplateLoadFailed, "TEMPLATE_LOAD_FAILED"),
            (
                AtmErrorCode::TemplateHashApiFailed,
                "TEMPLATE_HASH_API_FAILED",
            ),
            (
                AtmErrorCode::TemplateInspectionParseFailed,
                "TEMPLATE_INSPECTION_PARSE_FAILED",
            ),
            (
                AtmErrorCode::TemplateRequiredVariableMissing,
                "TEMPLATE_REQUIRED_VARIABLE_MISSING",
            ),
            (
                AtmErrorCode::TemplateVariableResolutionFailed,
                "TEMPLATE_VARIABLE_RESOLUTION_FAILED",
            ),
            (
                AtmErrorCode::TemplateRenderVerificationFailed,
                "TEMPLATE_RENDER_VERIFICATION_FAILED",
            ),
            (
                AtmErrorCode::TemplateIncludeUnresolved,
                "TEMPLATE_INCLUDE_UNRESOLVED",
            ),
            (
                AtmErrorCode::TemplateClassificationInvalid,
                "TEMPLATE_CLASSIFICATION_INVALID",
            ),
            (
                AtmErrorCode::TemplateWorkflowInvalid,
                "TEMPLATE_WORKFLOW_INVALID",
            ),
            (
                AtmErrorCode::TemplateWorkflowValueInvalid,
                "TEMPLATE_WORKFLOW_VALUE_INVALID",
            ),
            (AtmErrorCode::TemplateTagReserved, "TEMPLATE_TAG_RESERVED"),
            (
                AtmErrorCode::WorkflowQueryInvalid,
                "ATM_WORKFLOW_QUERY_INVALID",
            ),
            (
                AtmErrorCode::WorkflowTelemetryConfigInvalid,
                "ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID",
            ),
            (
                AtmErrorCode::TelemetryExportConfigInvalid,
                "ATM_TELEMETRY_EXPORT_CONFIG_INVALID",
            ),
            (
                AtmErrorCode::WorkflowTelemetryDropped,
                "ATM_WORKFLOW_TELEMETRY_DROPPED",
            ),
        ] {
            assert_eq!(code.as_str(), wire);
            assert_eq!(wire.parse::<AtmErrorCode>(), Ok(code));
        }
    }
}
