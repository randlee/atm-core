//! Canonical rendering for ATM-owned errors.

use crate::error_codes::AtmErrorCode;

/// Renders the sole user-visible error string for an ATM error code.
///
/// Adapters may provide bounded, non-secret detail, but the catalog owns the
/// recovery guidance so no protocol or adapter creates another error shape.
///
/// A code whose guidance is empty renders the detail alone, so a hook's own
/// refusal text is returned verbatim without a `Recovery:` line.
pub(crate) fn render(code: AtmErrorCode, detail: impl Into<String>) -> String {
    let guidance = guidance(code);
    if guidance.is_empty() {
        return detail.into();
    }
    format!("{}\n  Recovery: {}", detail.into(), guidance)
}

pub(crate) fn render_code(code: AtmErrorCode) -> String {
    guidance(code).to_string()
}

pub(crate) const fn guidance(code: AtmErrorCode) -> &'static str {
    guidance_inner(code)
}

const fn guidance_inner(code: AtmErrorCode) -> &'static str {
    if let Some(message) = configuration_guidance(code) {
        return message;
    }
    if let Some(message) = identity_guidance(code) {
        return message;
    }
    if let Some(message) = daemon_guidance(code) {
        return message;
    }
    if let Some(message) = local_http_guidance(code) {
        return message;
    }
    if let Some(message) = mailbox_guidance(code) {
        return message;
    }
    if let Some(message) = request_guidance(code) {
        return message;
    }
    if let Some(message) = observability_guidance(code) {
        return message;
    }
    if let Some(message) = warning_guidance(code) {
        return message;
    }
    if let Some(message) = herdr_guidance(code) {
        return message;
    }
    if let Some(message) = post_send_guidance(code) {
        return message;
    }
    if let Some(message) = hook_guidance(code) {
        return message;
    }
    if let Some(message) = tool_sender_guidance(code) {
        return message;
    }

    match code {
        AtmErrorCode::InternalError => "Inspect the logged diagnostic context before retrying.",
        AtmErrorCode::SerializationFailed => {
            "Repair the invalid serialized ATM data before retrying."
        }
        AtmErrorCode::FilePolicyRejected | AtmErrorCode::FileReferenceRewriteFailed => {
            "Correct the referenced path or file-policy input before retrying."
        }
        AtmErrorCode::WaitTimeout => "Retry after the bounded operation becomes available.",
        AtmErrorCode::TestFakeTransportInjectionFailed => {
            "Repair the test transport fixture before retrying."
        }
        AtmErrorCode::HelpTopicNotFound => "Use `atm help --list` to inspect available topics.",
        _ => "Inspect the logged diagnostic context before retrying.",
    }
}

const fn tool_sender_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::ToolSenderUnregistered => {
            Some("Register this plug-in sender through an authenticated installer, then retry.")
        }
        AtmErrorCode::ToolSenderReserved => Some(
            "Use the daemon-owned virtual sender flow; do not register or claim a reserved sender.",
        ),
        AtmErrorCode::ToolSenderUnauthorized => Some(
            "Use an authorized sender or have the administrator update its explicit sender allowlist.",
        ),
        AtmErrorCode::ToolKeyUnknown => {
            Some("Use a key id enrolled in the protected trust root or active sender registration.")
        }
        AtmErrorCode::ToolKeyRevoked => Some(
            "Enroll and activate a replacement key through the administrator-controlled rotation flow.",
        ),
        AtmErrorCode::ToolNonceReplay => Some(
            "For an exact retry, query the prior operation receipt; for a new operation, issue and sign a fresh nonce.",
        ),
        AtmErrorCode::ToolHostMismatch => Some(
            "Send the request to its authorized host or have the administrator update the signed host allowlist.",
        ),
        AtmErrorCode::ToolGenerationConflict => Some(
            "Read the current registration generation and create a newly signed request against it.",
        ),
        AtmErrorCode::ToolSignatureInvalid => Some(
            "Canonicalize the request fields and sign them again with the enrolled private key.",
        ),
        AtmErrorCode::ToolRequestExpired => {
            Some("Issue a request with a current validity interval and sign the new request.")
        }
        AtmErrorCode::ToolCommitUncertain => Some(
            "Reconcile the operation by its original nonce and digest before retrying; do not submit a new operation blindly.",
        ),
        _ => None,
    }
}

const fn hook_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::HookModuleInvalid => Some(
            "Register a task hook module path and name the hook from the supported list, then retry.",
        ),
        AtmErrorCode::CronTriggerDelayInvalid => {
            Some("Choose a delay between 0 and 60 seconds, then retry.")
        }
        AtmErrorCode::CronExprInvalid => {
            Some("Use a five-field cron expression or an --until time later than now, then retry.")
        }
        // Empty on purpose: the hook's refusal text is the whole message.
        AtmErrorCode::HookRefused => Some(""),
        AtmErrorCode::HookExit => {
            Some("Fix the hook module so it starts and exits with a valid reply, then retry.")
        }
        AtmErrorCode::HookTimeout => Some(
            "Make the hook reply within its timeout or raise the timeout within the budget, then retry.",
        ),
        AtmErrorCode::HookMalformed => {
            Some("Make the hook reply match the JSON reply contract, then retry.")
        }
        _ => None,
    }
}

const fn configuration_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::ConfigHomeUnavailable
        | AtmErrorCode::AtmHomeUnresolved
        | AtmErrorCode::ConfigParseFailed
        | AtmErrorCode::ConfigRetiredHookMembersKey
        | AtmErrorCode::ConfigRetiredLegacyHookKeys
        | AtmErrorCode::ConfigTeamParseFailed
        | AtmErrorCode::ConfigTeamMissing => Some("Repair the active ATM configuration and retry."),
        AtmErrorCode::IdentityUnavailable
        | AtmErrorCode::IdentityInvalid
        | AtmErrorCode::IdentityConflict => Some("Set a valid ATM identity before retrying."),
        AtmErrorCode::MemberAlreadyExists | AtmErrorCode::MemberNotFound => {
            Some("Confirm the target team and member before retrying.")
        }
        _ => None,
    }
}

const fn identity_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::AddressParseFailed
        | AtmErrorCode::TeamUnavailable
        | AtmErrorCode::TeamInvalid
        | AtmErrorCode::TeamNotFound
        | AtmErrorCode::AgentNotFound => {
            Some("Correct the ATM address or team selection and retry.")
        }
        _ => None,
    }
}

const fn daemon_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::DaemonMayHaveExecuted => {
            Some("Inspect the mailbox or daemon-side effects before attempting this request again.")
        }
        AtmErrorCode::RemoteDeliveryUnconfirmed => {
            Some("Inspect the peer's delivery status before attempting this request again.")
        }
        AtmErrorCode::DaemonUnavailable
        | AtmErrorCode::RuntimeRootInvalid
        | AtmErrorCode::RuntimeBootstrapRefused
        | AtmErrorCode::SocketOverrideForbidden
        | AtmErrorCode::DaemonLifecycleWedge
        | AtmErrorCode::DaemonLaunchGateRejected
        | AtmErrorCode::DaemonServingStateRejected
        | AtmErrorCode::DaemonStaleOwnerRecoveryFailed
        | AtmErrorCode::DaemonAutoStartFailed
        | AtmErrorCode::PeerConfigValidationFailed
        | AtmErrorCode::CertificateOperationFailed
        | AtmErrorCode::BindPreflightFailed
        | AtmErrorCode::ClientDaemonVersionIncompatible
        | AtmErrorCode::DaemonAdvisorySessionAlreadyRegistered
        | AtmErrorCode::DaemonAdvisorySessionNotRegistered
        | AtmErrorCode::DaemonAdvisorySessionCleanupFailed => Some(
            "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.",
        ),
        AtmErrorCode::DaemonConnectionSaturated => {
            Some("Wait for the daemon to finish an in-flight request, then retry.")
        }
        AtmErrorCode::BlockingBridgeDeadlineBeforeStart => Some(
            "Wait for bounded blocking capacity to become available, then retry within a fresh request deadline.",
        ),
        AtmErrorCode::BlockingBridgeDeadlineAfterStart => Some(
            "Inspect the stalled blocking operation and retry only after its bounded capacity recovers.",
        ),
        AtmErrorCode::PeerWireModeInvalid => Some(
            "Use `mutual-tls` or `plaintext-test` with --peer-wire-security, then restart the daemon.",
        ),
        AtmErrorCode::PeerWireModeSourceForbidden => Some(
            "Remove the environment or durable peer-wire setting and use the documented daemon launch argument.",
        ),
        AtmErrorCode::PeerWirePlaintextAuthenticationRequired => Some(
            "Restart in mutual-TLS mode and verify the enabled peer identity, certificate, and exact trust record.",
        ),
        AtmErrorCode::PeerAuthenticationFailed => Some(
            "Correct the registered peer hostname and certificate pin; do not use plaintext-test as a recovery.",
        ),
        AtmErrorCode::TransportTimeout => Some(
            "Check peer reachability and retry the bounded transport operation when the peer is available.",
        ),
        AtmErrorCode::TransportProtocolFailed => {
            Some("Inspect the peer TLS protocol configuration and correct it before retrying.")
        }
        _ => None,
    }
}

const fn mailbox_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::MailboxReadFailed
        | AtmErrorCode::MailboxWriteFailed
        | AtmErrorCode::MailboxLockFailed
        | AtmErrorCode::MailboxLockReadOnlyFilesystem
        | AtmErrorCode::MailboxLockTimeout => {
            Some("Repair mailbox access or wait for the competing operation, then retry.")
        }
        _ => None,
    }
}

const fn request_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::MessageValidationFailed
        | AtmErrorCode::TaskNotFound
        | AtmErrorCode::TaskAlreadyActive
        | AtmErrorCode::TaskAlreadyClosed
        | AtmErrorCode::TaskNotCounterparty
        | AtmErrorCode::TaskStaleCounterparty
        | AtmErrorCode::TaskMoveInvalid
        | AtmErrorCode::TaskMaxActiveReached
        | AtmErrorCode::WorkflowQueryInvalid
        | AtmErrorCode::SearchLocalOnly
        | AtmErrorCode::LocalHttpCapabilityInvalid
        | AtmErrorCode::LocalHttpEndpointSchemaUnsupported
        | AtmErrorCode::LocalHttpEndpointMissing
        | AtmErrorCode::LocalHttpEndpointNonLoopback
        | AtmErrorCode::LocalHttpRuntimeDirectoryMissing
        | AtmErrorCode::MessageIdConflict
        | AtmErrorCode::SelfAddressedSendInvalid
        | AtmErrorCode::EmptyNudgeTemplateBody
        | AtmErrorCode::CallerContextRequestInvalid
        | AtmErrorCode::TemplateContentNotUtf8
        | AtmErrorCode::AckInvalidState
        | AtmErrorCode::ClearInvalidState => {
            Some("Correct the invalid ATM request or state before retrying.")
        }
        AtmErrorCode::DecomposedTemplateIncludeForbidden => Some(
            "Remove template dependencies or use the confined render operation before retrying.",
        ),
        AtmErrorCode::TemplateRequiredVariableMissing
        | AtmErrorCode::TemplateVariableResolutionFailed => Some(
            "Correct the template variable names and provide values for required or referenced variables, then retry.",
        ),
        AtmErrorCode::TemplateLoadFailed
        | AtmErrorCode::TemplateHashApiFailed
        | AtmErrorCode::TemplateInspectionParseFailed
        | AtmErrorCode::TemplateRenderVerificationFailed
        | AtmErrorCode::TemplateIncludeUnresolved
        | AtmErrorCode::TemplateClassificationInvalid
        | AtmErrorCode::TemplateWorkflowInvalid
        | AtmErrorCode::TemplateWorkflowValueInvalid
        | AtmErrorCode::TemplateTagReserved => {
            Some("Correct the template source or its supplied variables before retrying.")
        }
        AtmErrorCode::WorkflowTelemetryConfigInvalid => {
            Some("Repair telemetry configuration; ATM will continue with telemetry disabled.")
        }
        AtmErrorCode::TelemetryExportConfigInvalid => Some(
            "Repair OpenTelemetry export configuration; ATM will continue with export disabled.",
        ),
        AtmErrorCode::WorkflowTelemetryDropped => Some(
            "Inspect telemetry diagnostics and repair the exporter if durable observability is required.",
        ),
        _ => None,
    }
}

const fn local_http_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::LocalHttpCapabilityRevoked => Some(
            "Re-read local endpoint metadata and authenticate with the newly published capability.",
        ),
        _ => None,
    }
}

const fn observability_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::ObservabilityBootstrapFailed => {
            Some("Check the retained-log directory and file permissions, then restart the daemon.")
        }
        AtmErrorCode::ObservabilityEmitFailed | AtmErrorCode::ObservabilityHealthFailed => Some(
            "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.",
        ),
        AtmErrorCode::ObservabilityQueryFailed | AtmErrorCode::ObservabilityFollowFailed => {
            Some("Check the retained-log path and permissions before retrying the log operation.")
        }
        AtmErrorCode::ObservabilityHealthOk => Some("No operator action is required."),
        _ => None,
    }
}

const fn warning_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::WarningInvalidTeamMemberSkipped
        | AtmErrorCode::WarningMailboxRecordSkipped
        | AtmErrorCode::WarningMalformedAtmFieldIgnored
        | AtmErrorCode::WarningObservabilityHealthDegraded
        | AtmErrorCode::WarningSqliteHealthDegraded
        | AtmErrorCode::WarningOriginInboxEntrySkipped
        | AtmErrorCode::WarningMissingTeamConfigFallback
        | AtmErrorCode::WarningSendAlertStateDegraded
        | AtmErrorCode::WarningIdentityDrift
        | AtmErrorCode::WarningRosterDrift
        | AtmErrorCode::WarningBaselineMemberMissing
        | AtmErrorCode::WarningRestoreInProgress
        | AtmErrorCode::WarningStaleMailboxLock
        | AtmErrorCode::WarningHookSkipped
        | AtmErrorCode::WarningHookExecutionFailed => {
            Some("Inspect the warning context and correct the reported condition.")
        }
        AtmErrorCode::RosterNoLead => {
            Some("assign one lead: atm teams update-member <team> <member> --agent-type lead")
        }
        AtmErrorCode::RosterMultipleLeads => {
            Some("keep one lead: atm teams update-member <team> <member> --agent-type <other type>")
        }
        AtmErrorCode::RosterReservedName => {
            Some("rename the member: atm-daemon is reserved for daemon-originated messages")
        }
        AtmErrorCode::TaskStalled => Some(
            "check the assignee or close the task: atm send <assignee> --task-complete <task_id> --stdin",
        ),
        AtmErrorCode::MemberBlocked => Some(
            "<member> is waiting for interactive input; attach to its Herdr agent and answer the prompt",
        ),
        _ => None,
    }
}

const fn herdr_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::RosterMixedLocalBackend => Some(
            "Use `atm teams update-member` to select the intended local backend for each member.",
        ),
        AtmErrorCode::HerdrAgentNotVisible => Some(
            "Start or rename the Herdr agent to the roster member name and verify its configured session.",
        ),
        AtmErrorCode::PostSendHerdrPromptFailed => {
            Some("Verify the Herdr target is not blocked, then retry the post-send wake.")
        }
        AtmErrorCode::HerdrPromptFailed => Some(
            "Inspect the Herdr command diagnostics and verify the Herdr server and session before retrying.",
        ),
        AtmErrorCode::HerdrUnavailable => Some(
            "Start the Herdr server and verify its socket and session configuration before retrying.",
        ),
        _ => None,
    }
}

const fn post_send_guidance(code: AtmErrorCode) -> Option<&'static str> {
    match code {
        AtmErrorCode::PostSendPaneMissing
        | AtmErrorCode::PostSendTmuxSendFailed
        | AtmErrorCode::PostSendGraftUnavailable
        | AtmErrorCode::GraftReceiverAlreadyActive
        | AtmErrorCode::PostSendAdvisoryDeliveryFailed => {
            Some("Repair the configured post-send target and retry if delivery is required.")
        }
        AtmErrorCode::GraftReceiverNotOwner => Some(
            "Another generation now owns this graft receiver lease; rebind to obtain a fresh generation.",
        ),
        _ => None,
    }
}
