//! Canonical ATM error classes and wire codes.

sc_error::error_codes! {
    classes { ARGUMENT, INTERNAL, NOT_FOUND, CONFLICT, PERMISSION, CONFIG, RUNTIME, STORE, FILE_REFERENCE, OBSERVABILITY, SERIALIZATION, TIMEOUT, OUTCOME_UNKNOWN, DEPENDENCY, ADVISORY }
    ATM_CONFIG_HOME_UNAVAILABLE() => CONFIG, Error, "home directory is unavailable", "Repair the active ATM configuration and retry.";
    ATM_HOME_UNRESOLVED(detail) => CONFIG, Error, "{detail}", "Repair the active ATM configuration and retry.";
    ATM_CONFIG_PARSE_FAILED(detail) => CONFIG, Error, "{detail}", "Repair the active ATM configuration and retry.";
    ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY(detail) => CONFIG, Error, "{detail}", "Repair the active ATM configuration and retry.";
    ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS(detail) => CONFIG, Error, "{detail}", "Repair the active ATM configuration and retry.";
    ATM_CONFIG_TEAM_PARSE_FAILED(detail) => CONFIG, Error, "{detail}", "Repair the active ATM configuration and retry.";
    ATM_CONFIG_TEAM_MISSING(detail) => CONFIG, Error, "{detail}", "Repair the active ATM configuration and retry.";
    ATM_IDENTITY_UNAVAILABLE() => ARGUMENT, Error, "identity is not configured", "Set ATM_IDENTITY and ATM_TEAM, or register this session: ATM_IDENTITY=<name> ATM_TEAM=<team> atm register";
    ATM_IDENTITY_INVALID(detail) => ARGUMENT, Error, "caller identity is invalid: {detail}", "Set a valid ATM identity before retrying.";
    ATM_IDENTITY_CONFLICT(detail) => CONFLICT, Error, "{detail}", "Set a valid ATM identity before retrying.";
    ATM_UNREGISTERED_RECIPIENT_FORBIDDEN() => PERMISSION, Error, "an unregistered session may send only to its team lead", "Send to the team lead and ask to be added to the roster.";
    ATM_UNREGISTERED_LIMIT_REACHED() => CONFLICT, Error, "unregistered session message limit reached", "Ask the team lead to register your session before sending again.";
    ATM_MEMBER_ALREADY_EXISTS(member, team) => CONFLICT, Error, "member '{member}' already exists in team '{team}'", "Confirm the target team and member before retrying.";
    ATM_MEMBER_NOT_FOUND(member, team) => NOT_FOUND, Error, "member '{member}' was not found in team '{team}'", "Confirm the target team and member before retrying.";
    ATM_DAEMON_UNAVAILABLE(detail) => RUNTIME, Error, "{detail}", "";
    ATM_RUNTIME_ROOT_INVALID(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_RUNTIME_BOOTSTRAP_REFUSED(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_SOCKET_OVERRIDE_FORBIDDEN(detail) => CONFIG, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_MAY_HAVE_EXECUTED(detail) => OUTCOME_UNKNOWN, Error, "{detail}", "Inspect the mailbox or daemon-side effects before attempting this request again.";
    ATM_DAEMON_LIFECYCLE_WEDGE(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_LAUNCH_GATE_REJECTED(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_SERVING_STATE_REJECTED(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_AUTO_START_FAILED(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_CONNECTION_SATURATED(detail) => RUNTIME, Error, "{detail}", "";
    ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START(detail) => TIMEOUT, Error, "{detail}", "Wait for bounded blocking capacity to become available, then retry within a fresh request deadline.";
    ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START(detail) => TIMEOUT, Error, "{detail}", "Inspect the stalled blocking operation and retry only after its bounded capacity recovers.";
    REMOTE_DELIVERY_UNCONFIRMED(detail) => OUTCOME_UNKNOWN, Error, "{detail}", "Inspect the peer's delivery status before attempting this request again.";
    ATM_PEER_WIRE_MODE_INVALID(detail) => ARGUMENT, Error, "{detail}", "Use `mutual-tls` or `plaintext-test` with --peer-wire-security, then restart the daemon.";
    ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN(detail) => ARGUMENT, Error, "{detail}", "Remove the environment or durable peer-wire setting and use the documented daemon launch argument.";
    ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED(detail) => PERMISSION, Error, "{detail}", "Restart in mutual-TLS mode and verify the enabled peer identity, certificate, and exact trust record.";
    ATM_PEER_CONFIG_VALIDATION_FAILED(detail) => CONFIG, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_CERTIFICATE_OPERATION_FAILED(detail) => CONFIG, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_PEER_AUTHENTICATION_FAILED(detail) => PERMISSION, Error, "{detail}", "Correct the registered peer hostname and certificate pin; do not use plaintext-test as a recovery.";
    ATM_TRANSPORT_TIMEOUT(detail) => TIMEOUT, Error, "{detail}", "Check peer reachability and retry the bounded transport operation when the peer is available.";
    ATM_TRANSPORT_PROTOCOL_FAILED(detail) => DEPENDENCY, Error, "{detail}", "Inspect the peer TLS protocol configuration and correct it before retrying.";
    ATM_BIND_PREFLIGHT_FAILED(detail) => CONFIG, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED(detail) => CONFLICT, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED(detail) => NOT_FOUND, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_DAEMON_ADVISORY_SESSION_CLEANUP_FAILED(detail) => RUNTIME, Error, "{detail}", "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";
    ATM_ADDRESS_PARSE_FAILED(detail) => ARGUMENT, Error, "address parse failed: {detail}", "Correct the ATM address or team selection and retry.";
    ATM_TEAM_UNAVAILABLE() => ARGUMENT, Error, "team is not configured", "Correct the ATM address or team selection and retry.";
    ATM_TEAM_INVALID(detail) => ARGUMENT, Error, "caller team is invalid: {detail}", "Correct the ATM address or team selection and retry.";
    ATM_TEAM_NOT_FOUND(team) => NOT_FOUND, Error, "team '{team}' was not found", "Correct the ATM address or team selection and retry.";
    ATM_AGENT_NOT_FOUND(agent, team) => NOT_FOUND, Error, "agent '{agent}' was not found in team '{team}'; add it with `atm teams add-member {team} {agent}`", "Correct the ATM address or team selection and retry.";
    ATM_MAILBOX_READ_FAILED(detail) => STORE, Error, "{detail}", "Repair mailbox access or wait for the competing operation, then retry.";
    ATM_MAILBOX_WRITE_FAILED(detail) => STORE, Error, "{detail}", "Repair mailbox access or wait for the competing operation, then retry.";
    ATM_MAILBOX_LOCK_FAILED(detail) => STORE, Error, "{detail}", "Repair mailbox access or wait for the competing operation, then retry.";
    ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM(detail) => STORE, Error, "{detail}", "Repair mailbox access or wait for the competing operation, then retry.";
    ATM_MAILBOX_LOCK_TIMEOUT(path) => TIMEOUT, Error, "timed out waiting for mailbox lock on {path}", "Repair mailbox access or wait for the competing operation, then retry.";
    ATM_INTERNAL_ERROR(detail) => INTERNAL, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_MESSAGE_VALIDATION_FAILED(detail) => ARGUMENT, Error, "{detail}", "";
    ATM_TASK_NOT_FOUND(detail) => NOT_FOUND, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_TASK_ALREADY_ACTIVE(detail) => CONFLICT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_TASK_ALREADY_CLOSED(detail) => CONFLICT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_TASK_NOT_COUNTERPARTY(detail) => PERMISSION, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_TASK_STALE_COUNTERPARTY(detail) => CONFLICT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_TASK_MOVE_INVALID(detail) => ARGUMENT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_TASK_MAX_ACTIVE_REACHED(detail, recovery) => CONFLICT, Error, "{detail}", "{recovery}";
    ATM_SEARCH_LOCAL_ONLY() => ARGUMENT, Error, "message search is available only through authenticated local HTTP adapters", "Correct the invalid ATM request or state before retrying.";
    ATM_LOCAL_HTTP_CAPABILITY_INVALID(detail) => PERMISSION, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED(detail) => RUNTIME, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_LOCAL_HTTP_ENDPOINT_MISSING(detail) => RUNTIME, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK(detail) => PERMISSION, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING(detail) => RUNTIME, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_LOCAL_HTTP_CAPABILITY_REVOKED() => PERMISSION, Error, "local HTTP endpoint record is revoked", "Re-read local endpoint metadata and authenticate with the newly published capability.";
    ATM_MESSAGE_ID_CONFLICT(detail) => CONFLICT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_SELF_ADDRESSED_SEND_INVALID(detail) => ARGUMENT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_NUDGE_TEMPLATE_BODY_EMPTY() => ARGUMENT, Error, "built-in nudge template body must be non-empty", "Correct the invalid ATM request or state before retrying.";
    ATM_CALLER_CONTEXT_REQUEST_INVALID(detail) => ARGUMENT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    TEMPLATE_CONTENT_NOT_UTF8 => CONFIG, Error, "Correct the invalid ATM request or state before retrying.", "";
    DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN() => CONFIG, Error, "template dependencies are forbidden for the decomposed render operation", "Remove template dependencies or use the confined render operation before retrying.";
    TEMPLATE_LOAD_FAILED(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_HASH_API_FAILED(detail) => INTERNAL, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_INSPECTION_PARSE_FAILED(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_REQUIRED_VARIABLE_MISSING(variable) => ARGUMENT, Error, "template required variable '{variable}' is missing", "Correct the template variable names and provide values for required or referenced variables, then retry.";
    TEMPLATE_VARIABLE_RESOLUTION_FAILED(detail) => ARGUMENT, Error, "template variable resolution failed: {detail}", "Correct the template variable names and provide values for required or referenced variables, then retry.";
    TEMPLATE_RENDER_VERIFICATION_FAILED(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_INCLUDE_UNRESOLVED(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_CLASSIFICATION_INVALID(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_WORKFLOW_INVALID(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_WORKFLOW_VALUE_INVALID(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    TEMPLATE_TAG_RESERVED(detail) => CONFIG, Error, "{detail}", "Correct the template source or its supplied variables before retrying.";
    ATM_WORKFLOW_QUERY_INVALID(detail) => ARGUMENT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID(detail) => CONFIG, Error, "{detail}", "Repair telemetry configuration; ATM will continue with telemetry disabled.";
    ATM_TELEMETRY_EXPORT_CONFIG_INVALID(detail) => CONFIG, Error, "{detail}", "Repair OpenTelemetry export configuration; ATM will continue with export disabled.";
    ATM_WORKFLOW_TELEMETRY_DROPPED(detail) => ADVISORY, Error, "{detail}", "Inspect telemetry diagnostics and repair the exporter if durable observability is required.";
    ATM_SERIALIZATION_FAILED(detail) => SERIALIZATION, Error, "{detail}", "Repair the invalid serialized ATM data before retrying.";
    ATM_FILE_POLICY_REJECTED(detail) => FILE_REFERENCE, Error, "{detail}", "Correct the referenced path or file-policy input before retrying.";
    ATM_FILE_REFERENCE_REWRITE_FAILED(detail) => FILE_REFERENCE, Error, "{detail}", "Correct the referenced path or file-policy input before retrying.";
    ATM_WAIT_TIMEOUT(detail) => TIMEOUT, Error, "{detail}", "Retry after the bounded operation becomes available.";
    ATM_ACK_INVALID_STATE(detail) => CONFLICT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_CLEAR_INVALID_STATE(detail) => CONFLICT, Error, "{detail}", "Correct the invalid ATM request or state before retrying.";
    ATM_OBSERVABILITY_EMIT_FAILED(detail) => OBSERVABILITY, Error, "{detail}", "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.";
    ATM_OBSERVABILITY_QUERY_FAILED(detail) => OBSERVABILITY, Error, "{detail}", "Check the retained-log path and permissions before retrying the log operation.";
    ATM_OBSERVABILITY_FOLLOW_FAILED(detail) => OBSERVABILITY, Error, "{detail}", "Check the retained-log path and permissions before retrying the log operation.";
    ATM_OBSERVABILITY_HEALTH_FAILED(detail) => OBSERVABILITY, Error, "{detail}", "Retry the operation; if it persists, inspect daemon health for a logger or lock failure.";
    ATM_OBSERVABILITY_BOOTSTRAP_FAILED(detail) => OBSERVABILITY, Error, "{detail}", "";
    ATM_OBSERVABILITY_HEALTH_OK(detail) => ADVISORY, Error, "{detail}", "No operator action is required.";
    ATM_RETAINED_DIAGNOSTICS_HEALTH_OK(detail) => ADVISORY, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_MAILBOX_RECORD_SKIPPED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_RETAINED_DIAGNOSTICS_DEGRADED(detail) => ADVISORY, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_WARNING_SQLITE_HEALTH_DEGRADED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_SEND_ALERT_STATE_DEGRADED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_IDENTITY_DRIFT(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_ROSTER_DRIFT(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET(detail) => ADVISORY, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_WARNING_HERDR_MISMATCH(detail) => ADVISORY, Error, "{detail}", "Inspect the ATM and Herdr observations; delivery remains available.";
    ATM_WARNING_BASELINE_MEMBER_MISSING(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_RESTORE_IN_PROGRESS(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_STALE_MAILBOX_LOCK(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_HOOK_SKIPPED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_WARNING_HOOK_EXECUTION_FAILED(detail) => ADVISORY, Error, "{detail}", "Inspect the warning context and correct the reported condition.";
    ATM_ROSTER_NO_LEAD(detail) => ADVISORY, Error, "{detail}", "assign one lead: atm teams update-member <team> <member> --agent-type lead";
    ATM_ROSTER_MULTIPLE_LEADS(detail) => ADVISORY, Error, "{detail}", "keep one lead: atm teams update-member <team> <member> --agent-type <other type>";
    ATM_ROSTER_RESERVED_NAME(detail) => ADVISORY, Error, "{detail}", "rename the member: atm-daemon is reserved for daemon-originated messages";
    ATM_TASK_STALLED(detail) => ADVISORY, Error, "{detail}", "check the assignee or close the task: atm send <assignee> --task-complete <task_id> --stdin";
    ATM_MEMBER_BLOCKED(detail) => ADVISORY, Error, "{detail}", "<member> is waiting for interactive input; attach to its Herdr agent and answer the prompt";
    ATM_ROSTER_MIXED_LOCAL_BACKEND(detail) => ADVISORY, Error, "{detail}", "Use `atm teams update-member` to select the intended local backend for each member.";
    ATM_HERDR_AGENT_NOT_VISIBLE(detail) => ADVISORY, Error, "{detail}", "Start or rename the Herdr agent to the roster member name and verify its configured session.";
    ATM_POST_SEND_PANE_MISSING(detail) => DEPENDENCY, Error, "{detail}", "";
    ATM_POST_SEND_TMUX_SEND_FAILED(detail) => DEPENDENCY, Error, "{detail}", "";
    ATM_POST_SEND_HERDR_PROMPT_FAILED(detail) => DEPENDENCY, Error, "{detail}", "Verify the Herdr target is not blocked, then retry the post-send wake.";
    ATM_HERDR_PROMPT_FAILED(detail) => DEPENDENCY, Error, "{detail}", "Inspect the Herdr command diagnostics and verify the Herdr server and session before retrying.";
    ATM_HERDR_UNAVAILABLE(detail) => DEPENDENCY, Error, "{detail}", "Start the Herdr server and verify its socket and session configuration before retrying.";
    ATM_POST_SEND_GRAFT_UNAVAILABLE(detail) => DEPENDENCY, Error, "{detail}", "";
    ATM_GRAFT_RECEIVER_ALREADY_ACTIVE(detail) => CONFLICT, Error, "{detail}", "Repair the configured post-send target and retry if delivery is required.";
    ATM_GRAFT_RECEIVER_NOT_OWNER(detail) => CONFLICT, Error, "{detail}", "Another generation now owns this graft receiver lease; rebind to obtain a fresh generation.";
    ATM_GRAFT_RECEIVER_NOT_REGISTERED(detail) => NOT_FOUND, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_POST_SEND_ADVISORY_DELIVERY_FAILED(detail) => DEPENDENCY, Error, "{detail}", "Repair the configured post-send target and retry if delivery is required.";
    ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED(detail) => CONFIG, Error, "{detail}", "Repair the test transport fixture before retrying.";
    ATM_HELP_TOPIC_NOT_FOUND(detail) => NOT_FOUND, Error, "{detail}", "Use `atm help --list` to inspect available topics.";
    ATM_HOOK_MODULE_INVALID(detail) => ARGUMENT, Error, "HOOK.MODULE_INVALID: {detail}", "Register a task hook module path and name the hook from the supported list, then retry.";
    ATM_CRON_EXPR_INVALID(detail) => ARGUMENT, Error, "CRON.EXPR_INVALID: {detail}", "Use a five-field cron expression or an --until time later than now, then retry.";
    ATM_CRON_TRIGGER_DELAY_INVALID(detail) => ARGUMENT, Error, "{detail}", "Choose a delay between 0 and 60 seconds, then retry.";
    ATM_HOOK_REFUSED(detail) => PERMISSION, Error, "{detail}", "";
    ATM_HOOK_EXIT(detail) => DEPENDENCY, Error, "HOOK.EXIT: {detail}", "Fix the hook module so it starts and exits with a valid reply, then retry.";
    ATM_HOOK_TIMEOUT(phase, detail) => TIMEOUT, Error, "HOOK.TIMEOUT: phase {phase}: {detail}", "Make the hook reply within its timeout or raise the timeout within the budget, then retry.";
    ATM_HOOK_MALFORMED(detail) => DEPENDENCY, Error, "HOOK.MALFORMED: {detail}", "Make the hook reply match the JSON reply contract, then retry.";
    ATM_STORE_QUERY_FAILED(detail) => STORE, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_SENDER_UNREGISTERED(detail) => NOT_FOUND, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_SENDER_RESERVED(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_SENDER_UNAUTHORIZED(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_KEY_UNKNOWN(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_KEY_REVOKED(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_NONCE_REPLAY(detail) => CONFLICT, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_HOST_MISMATCH(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_GENERATION_CONFLICT(detail) => CONFLICT, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_SIGNATURE_INVALID(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_TOOL_REQUEST_EXPIRED(detail) => PERMISSION, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
    ATM_SESSION_REGISTER_LOCAL_ONLY() => ARGUMENT, Error, "session registration requires authenticated local ingress", "Register on the machine running the harness session.";
    ATM_SESSION_REGISTER_INVALID_ARGUMENT(detail) => ARGUMENT, Error, "invalid harness session announcement: {detail}", "Check the harness session ID and socket path, then retry registration.";
    ATM_CLAUDE_SOCKET_UNAVAILABLE(detail) => DEPENDENCY, Error, "Claude Code inbox socket is unavailable: {detail}", "Check that the registered socket is a live local socket owned by the daemon user.";
    ATM_CLAUDE_SOCKET_WRITE_FAILED(detail) => OUTCOME_UNKNOWN, Error, "Claude Code inbox write failed: {detail}", "Check the session and mailbox before retrying.";
    ATM_CLAUDE_PID_NOT_ALIVE(detail) => DEPENDENCY, Error, "Claude Code inbox owner is unavailable: {detail}", "Restart the Claude Code session to re-register its socket.";
    ATM_CLAUDE_SOCKET_UNSUPPORTED_PLATFORM() => DEPENDENCY, Error, "Claude Code inbox sockets are unsupported on this platform", "Use the configured delivery backend on this host.";
    ATM_CODEX_STALE_SESSION(detail) => NOT_FOUND, Error, "Codex could not find the registered thread: {detail}", "Restart the Codex session to register its current thread.";
    ATM_CODEX_BINARY_NOT_FOUND(searched) => DEPENDENCY, Error, "Codex binary not found in {searched}", "Install Codex or set codex.binary_path in .atm.toml.";
    ATM_CODEX_THREAD_ID_INVALID() => CONFIG, Error, "Codex thread ID must be an 8-4-4-4-12 hexadecimal UUID", "Register using the Codex session UUID.";
    ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT(detail) => ADVISORY, Error, "{detail}", "Set crossSessionInbound to accept in Claude Code settings and restart the session to re-register.";
    ATM_WARNING_CODEX_BINARY_NOT_FOUND(searched) => ADVISORY, Error, "Codex binary not found in {searched}", "Install Codex or set codex.binary_path in .atm.toml.";
    ATM_TOOL_COMMIT_UNCERTAIN(detail) => OUTCOME_UNKNOWN, Error, "{detail}", "Inspect the logged diagnostic context before retrying.";
}

/// Default recovery for ATM_DAEMON_UNAVAILABLE.
pub const DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT: &str = "Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry.";

/// Default recovery for ATM_DAEMON_CONNECTION_SATURATED.
pub const DEFAULT_ATM_DAEMON_CONNECTION_SATURATED_HINT: &str =
    "Wait for the daemon to finish an in-flight request, then retry.";

/// Default recovery for ATM_MESSAGE_VALIDATION_FAILED.
pub const DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT: &str =
    "Correct the invalid ATM request or state before retrying.";

#[cfg(test)]
mod direct_session_tests {
    use super::*;

    #[test]
    fn direct_session_codes_keep_their_class_and_documentation() {
        let docs = include_str!("../../../docs/atm-error-codes.md");
        for (code, class) in [
            (ATM_SESSION_REGISTER_LOCAL_ONLY, ARGUMENT),
            (ATM_SESSION_REGISTER_INVALID_ARGUMENT, ARGUMENT),
            (ATM_CLAUDE_SOCKET_UNAVAILABLE, DEPENDENCY),
            (ATM_CLAUDE_SOCKET_WRITE_FAILED, OUTCOME_UNKNOWN),
            (ATM_CLAUDE_PID_NOT_ALIVE, DEPENDENCY),
            (ATM_CLAUDE_SOCKET_UNSUPPORTED_PLATFORM, DEPENDENCY),
            (ATM_CODEX_STALE_SESSION, NOT_FOUND),
            (ATM_CODEX_BINARY_NOT_FOUND, DEPENDENCY),
            (ATM_CODEX_THREAD_ID_INVALID, CONFIG),
            (ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT, ADVISORY),
            (ATM_WARNING_CODEX_BINARY_NOT_FOUND, ADVISORY),
        ] {
            assert_eq!(crate::code_from_wire(code.wire()), Some(code));
            assert_eq!(code.class(), class);
            assert!(docs.contains(&format!("| `{}` | {} |", code.wire(), class.name())));
        }
    }
}
