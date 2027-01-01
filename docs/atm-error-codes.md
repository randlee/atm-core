# ATM Error Codes

## 1. Purpose

This document is the single source of truth for ATM-owned error codes.

All public ATM failures and ATM-emitted warning/error diagnostics must use a
code from this registry. No command, service, or logging path may invent ad hoc
error-code strings outside this document and its corresponding source registry.

## 2. Ownership

ATM owns these codes.

This document does not define:

- Claude Code-native schemas
- `sc-observability` shared error codes
- raw transport or OS error identifiers

Those may appear as causes or nested context, but ATM logs and user-facing
errors must still map them onto an ATM-owned code from this registry.

## 3. Source Enforcement

The corresponding source registry must live in one place:

- `crates/atm-error/src/codes.rs` (the shared `sc_error::error_codes!` table)

Required rules:

- `sc_error::Error` carries one declared ATM code
- CLI bootstrap, parse/validation failure logging, and warning diagnostics
  emitted during degraded recovery use the declared ATM codes
- logs must not hardcode free-form code strings outside the central registry
- the registry is centralized and read-only from the perspective of
  feature/service code; subsystems consume codes from this registry and do not
  mint local alternatives

## 4. Naming Rules

ATM-owned error codes use:

- prefix: `ATM_`
- uppercase snake case
- stable semantic meaning across CLI rendering, structured logs, and tests

Error codes should describe the failure class, not a specific prose message.

## 5. Registry

### Code classes

The following table maps every declared wire code to its class. Exit codes and
HTTP statuses follow the class tables approved in ADR-061. The rows
`ATM_DAEMON_UNAVAILABLE`, `ATM_DAEMON_CONNECTION_SATURATED`, and
`ATM_MESSAGE_VALIDATION_FAILED` have no built-in hint: default callers attach
their `DEFAULT_*_HINT`, while callers with a specific recovery attach only that
recovery. `ATM_OBSERVABILITY_BOOTSTRAP_FAILED` selects one hint from its detail;
`ATM_HOOK_REFUSED`, `TEMPLATE_CONTENT_NOT_UTF8`, `ATM_POST_SEND_PANE_MISSING`,
`ATM_POST_SEND_TMUX_SEND_FAILED`, and `ATM_POST_SEND_GRAFT_UNAVAILABLE` carry
no recovery hint. PostSend callers supply their established guidance as the
message.

| Wire code | Class |
|---|---|
| `ATM_CONFIG_HOME_UNAVAILABLE` | CONFIG |
| `ATM_HOME_UNRESOLVED` | CONFIG |
| `ATM_CONFIG_PARSE_FAILED` | CONFIG |
| `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY` | CONFIG |
| `ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS` | CONFIG |
| `ATM_CONFIG_TEAM_PARSE_FAILED` | CONFIG |
| `ATM_CONFIG_TEAM_MISSING` | CONFIG |
| `ATM_IDENTITY_UNAVAILABLE` | ARGUMENT |
| `ATM_IDENTITY_INVALID` | ARGUMENT |
| `ATM_IDENTITY_CONFLICT` | CONFLICT |
| `ATM_MEMBER_ALREADY_EXISTS` | CONFLICT |
| `ATM_MEMBER_NOT_FOUND` | NOT_FOUND |
| `ATM_DAEMON_UNAVAILABLE` | RUNTIME |
| `ATM_RUNTIME_ROOT_INVALID` | RUNTIME |
| `ATM_RUNTIME_BOOTSTRAP_REFUSED` | RUNTIME |
| `ATM_SOCKET_OVERRIDE_FORBIDDEN` | CONFIG |
| `ATM_DAEMON_MAY_HAVE_EXECUTED` | OUTCOME_UNKNOWN |
| `ATM_DAEMON_LIFECYCLE_WEDGE` | RUNTIME |
| `ATM_DAEMON_LAUNCH_GATE_REJECTED` | RUNTIME |
| `ATM_DAEMON_SERVING_STATE_REJECTED` | RUNTIME |
| `ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED` | RUNTIME |
| `ATM_DAEMON_AUTO_START_FAILED` | RUNTIME |
| `ATM_DAEMON_CONNECTION_SATURATED` | RUNTIME |
| `ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START` | TIMEOUT |
| `ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START` | TIMEOUT |
| `REMOTE_DELIVERY_UNCONFIRMED` | OUTCOME_UNKNOWN |
| `ATM_PEER_WIRE_MODE_INVALID` | ARGUMENT |
| `ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN` | ARGUMENT |
| `ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED` | PERMISSION |
| `ATM_PEER_CONFIG_VALIDATION_FAILED` | CONFIG |
| `ATM_CERTIFICATE_OPERATION_FAILED` | CONFIG |
| `ATM_PEER_AUTHENTICATION_FAILED` | PERMISSION |
| `ATM_TRANSPORT_TIMEOUT` | TIMEOUT |
| `ATM_TRANSPORT_PROTOCOL_FAILED` | DEPENDENCY |
| `ATM_BIND_PREFLIGHT_FAILED` | CONFIG |
| `ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE` | RUNTIME |
| `ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED` | CONFLICT |
| `ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED` | NOT_FOUND |
| `ATM_DAEMON_ADVISORY_SESSION_CLEANUP_FAILED` | RUNTIME |
| `ATM_ADDRESS_PARSE_FAILED` | ARGUMENT |
| `ATM_TEAM_UNAVAILABLE` | ARGUMENT |
| `ATM_TEAM_INVALID` | ARGUMENT |
| `ATM_TEAM_NOT_FOUND` | NOT_FOUND |
| `ATM_AGENT_NOT_FOUND` | NOT_FOUND |
| `ATM_MAILBOX_READ_FAILED` | STORE |
| `ATM_MAILBOX_WRITE_FAILED` | STORE |
| `ATM_MAILBOX_LOCK_FAILED` | STORE |
| `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM` | STORE |
| `ATM_MAILBOX_LOCK_TIMEOUT` | TIMEOUT |
| `ATM_INTERNAL_ERROR` | INTERNAL |
| `ATM_MESSAGE_VALIDATION_FAILED` | ARGUMENT |
| `ATM_TASK_NOT_FOUND` | NOT_FOUND |
| `ATM_TASK_ALREADY_ACTIVE` | CONFLICT |
| `ATM_TASK_ALREADY_CLOSED` | CONFLICT |
| `ATM_TASK_NOT_COUNTERPARTY` | PERMISSION |
| `ATM_TASK_STALE_COUNTERPARTY` | CONFLICT |
| `ATM_TASK_MOVE_INVALID` | ARGUMENT |
| `ATM_TASK_MAX_ACTIVE_REACHED` | CONFLICT |
| `ATM_SEARCH_LOCAL_ONLY` | ARGUMENT |
| `ATM_LOCAL_HTTP_CAPABILITY_INVALID` | PERMISSION |
| `ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED` | RUNTIME |
| `ATM_LOCAL_HTTP_ENDPOINT_MISSING` | RUNTIME |
| `ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK` | PERMISSION |
| `ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING` | RUNTIME |
| `ATM_LOCAL_HTTP_CAPABILITY_REVOKED` | PERMISSION |
| `ATM_MESSAGE_ID_CONFLICT` | CONFLICT |
| `ATM_SELF_ADDRESSED_SEND_INVALID` | ARGUMENT |
| `ATM_NUDGE_TEMPLATE_BODY_EMPTY` | ARGUMENT |
| `ATM_CALLER_CONTEXT_REQUEST_INVALID` | ARGUMENT |
| `TEMPLATE_CONTENT_NOT_UTF8` | CONFIG |
| `DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN` | CONFIG |
| `TEMPLATE_LOAD_FAILED` | CONFIG |
| `TEMPLATE_HASH_API_FAILED` | INTERNAL |
| `TEMPLATE_INSPECTION_PARSE_FAILED` | CONFIG |
| `TEMPLATE_REQUIRED_VARIABLE_MISSING` | ARGUMENT |
| `TEMPLATE_VARIABLE_RESOLUTION_FAILED` | ARGUMENT |
| `TEMPLATE_RENDER_VERIFICATION_FAILED` | CONFIG |
| `TEMPLATE_INCLUDE_UNRESOLVED` | CONFIG |
| `TEMPLATE_CLASSIFICATION_INVALID` | CONFIG |
| `TEMPLATE_WORKFLOW_INVALID` | CONFIG |
| `TEMPLATE_WORKFLOW_VALUE_INVALID` | CONFIG |
| `TEMPLATE_TAG_RESERVED` | CONFIG |
| `ATM_WORKFLOW_QUERY_INVALID` | ARGUMENT |
| `ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID` | CONFIG |
| `ATM_TELEMETRY_EXPORT_CONFIG_INVALID` | CONFIG |
| `ATM_WORKFLOW_TELEMETRY_DROPPED` | ADVISORY |
| `ATM_SERIALIZATION_FAILED` | SERIALIZATION |
| `ATM_FILE_POLICY_REJECTED` | FILE_REFERENCE |
| `ATM_FILE_REFERENCE_REWRITE_FAILED` | FILE_REFERENCE |
| `ATM_WAIT_TIMEOUT` | TIMEOUT |
| `ATM_ACK_INVALID_STATE` | CONFLICT |
| `ATM_CLEAR_INVALID_STATE` | CONFLICT |
| `ATM_OBSERVABILITY_EMIT_FAILED` | OBSERVABILITY |
| `ATM_OBSERVABILITY_QUERY_FAILED` | OBSERVABILITY |
| `ATM_OBSERVABILITY_FOLLOW_FAILED` | OBSERVABILITY |
| `ATM_OBSERVABILITY_HEALTH_FAILED` | OBSERVABILITY |
| `ATM_OBSERVABILITY_BOOTSTRAP_FAILED` | OBSERVABILITY |
| `ATM_OBSERVABILITY_HEALTH_OK` | ADVISORY |
| `ATM_RETAINED_DIAGNOSTICS_HEALTH_OK` | ADVISORY |
| `ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED` | ADVISORY |
| `ATM_WARNING_MAILBOX_RECORD_SKIPPED` | ADVISORY |
| `ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED` | ADVISORY |
| `ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED` | ADVISORY |
| `ATM_WARNING_RETAINED_DIAGNOSTICS_DEGRADED` | ADVISORY |
| `ATM_WARNING_SQLITE_HEALTH_DEGRADED` | ADVISORY |
| `ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED` | ADVISORY |
| `ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK` | ADVISORY |
| `ATM_WARNING_SEND_ALERT_STATE_DEGRADED` | ADVISORY |
| `ATM_WARNING_IDENTITY_DRIFT` | ADVISORY |
| `ATM_WARNING_ROSTER_DRIFT` | ADVISORY |
| `ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET` | ADVISORY |
| `ATM_WARNING_HERDR_MISMATCH` | ADVISORY |
| `ATM_WARNING_BASELINE_MEMBER_MISSING` | ADVISORY |
| `ATM_WARNING_RESTORE_IN_PROGRESS` | ADVISORY |
| `ATM_WARNING_STALE_MAILBOX_LOCK` | ADVISORY |
| `ATM_WARNING_HOOK_SKIPPED` | ADVISORY |
| `ATM_WARNING_HOOK_EXECUTION_FAILED` | ADVISORY |
| `ATM_ROSTER_NO_LEAD` | ADVISORY |
| `ATM_ROSTER_MULTIPLE_LEADS` | ADVISORY |
| `ATM_ROSTER_RESERVED_NAME` | ADVISORY |
| `ATM_TASK_STALLED` | ADVISORY |
| `ATM_MEMBER_BLOCKED` | ADVISORY |
| `ATM_ROSTER_MIXED_LOCAL_BACKEND` | ADVISORY |
| `ATM_HERDR_AGENT_NOT_VISIBLE` | ADVISORY |
| `ATM_POST_SEND_PANE_MISSING` | DEPENDENCY |
| `ATM_POST_SEND_TMUX_SEND_FAILED` | DEPENDENCY |
| `ATM_POST_SEND_HERDR_PROMPT_FAILED` | DEPENDENCY |
| `ATM_HERDR_PROMPT_FAILED` | DEPENDENCY |
| `ATM_HERDR_UNAVAILABLE` | DEPENDENCY |
| `ATM_POST_SEND_GRAFT_UNAVAILABLE` | DEPENDENCY |
| `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE` | CONFLICT |
| `ATM_GRAFT_RECEIVER_NOT_OWNER` | CONFLICT |
| `ATM_GRAFT_RECEIVER_NOT_REGISTERED` | NOT_FOUND |
| `ATM_POST_SEND_ADVISORY_DELIVERY_FAILED` | DEPENDENCY |
| `ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED` | CONFIG |
| `ATM_HELP_TOPIC_NOT_FOUND` | NOT_FOUND |
| `ATM_HOOK_MODULE_INVALID` | ARGUMENT |
| `ATM_CRON_EXPR_INVALID` | ARGUMENT |
| `ATM_CRON_TRIGGER_DELAY_INVALID` | ARGUMENT |
| `ATM_HOOK_REFUSED` | PERMISSION |
| `ATM_HOOK_EXIT` | DEPENDENCY |
| `ATM_HOOK_TIMEOUT` | TIMEOUT |
| `ATM_HOOK_MALFORMED` | DEPENDENCY |
| `ATM_STORE_QUERY_FAILED` | STORE |
| `ATM_TOOL_SENDER_UNREGISTERED` | NOT_FOUND |
| `ATM_TOOL_SENDER_RESERVED` | PERMISSION |
| `ATM_TOOL_SENDER_UNAUTHORIZED` | PERMISSION |
| `ATM_TOOL_KEY_UNKNOWN` | PERMISSION |
| `ATM_TOOL_KEY_REVOKED` | PERMISSION |
| `ATM_TOOL_NONCE_REPLAY` | CONFLICT |
| `ATM_TOOL_HOST_MISMATCH` | PERMISSION |
| `ATM_TOOL_GENERATION_CONFLICT` | CONFLICT |
| `ATM_TOOL_SIGNATURE_INVALID` | PERMISSION |
| `ATM_TOOL_REQUEST_EXPIRED` | PERMISSION |
| `ATM_TOOL_COMMIT_UNCERTAIN` | OUTCOME_UNKNOWN |
| `ATM_UNREGISTERED_RECIPIENT_FORBIDDEN` | PERMISSION |
| `ATM_UNREGISTERED_LIMIT_REACHED` | CONFLICT |
| `ATM_SESSION_REGISTER_LOCAL_ONLY` | ARGUMENT |
| `ATM_SESSION_REGISTER_INVALID_ARGUMENT` | ARGUMENT |
| `ATM_CLAUDE_SOCKET_UNAVAILABLE` | DEPENDENCY |
| `ATM_CLAUDE_SOCKET_WRITE_FAILED` | OUTCOME_UNKNOWN |
| `ATM_CLAUDE_PID_NOT_ALIVE` | DEPENDENCY |
| `ATM_CLAUDE_SOCKET_UNSUPPORTED_PLATFORM` | DEPENDENCY |
| `ATM_CODEX_STALE_SESSION` | NOT_FOUND |
| `ATM_CODEX_BINARY_NOT_FOUND` | DEPENDENCY |
| `ATM_CODEX_THREAD_ID_INVALID` | CONFIG |
| `ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT` | ADVISORY |
| `ATM_WARNING_CODEX_BINARY_NOT_FOUND` | ADVISORY |


### 5.1 Config And Identity

- `ATM_CONFIG_HOME_UNAVAILABLE`
- `ATM_HOME_UNRESOLVED`
- `ATM_CONFIG_PARSE_FAILED`
- `ATM_CONFIG_TEAM_PARSE_FAILED`
- `ATM_CONFIG_TEAM_MISSING`
- `ATM_IDENTITY_UNAVAILABLE`

### 5.2 Address And Target Resolution

- `ATM_ADDRESS_PARSE_FAILED`
- `ATM_TEAM_UNAVAILABLE`
- `ATM_TEAM_NOT_FOUND`
- `ATM_AGENT_NOT_FOUND`

### 5.2.1 Peer-Wire Policy

- `ATM_PEER_WIRE_MODE_INVALID` — `--peer-wire-security` did not name
  `mutual-tls` or `plaintext-test`; correct the daemon launch argument and
  restart.
- `ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN` — an environment variable or durable
  setting attempted to select peer-wire mode; remove it and use the one daemon
  launch argument.
- `ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED` — untrusted
  `plaintext-test` was asked to satisfy authenticated peer work; restart in
  normal mutual-TLS mode and verify peer configuration.
- `ATM_PEER_AUTHENTICATION_FAILED` — the selected mTLS peer did not satisfy
  its exact configured hostname or certificate pin. Correct the durable peer
  record; never use `plaintext-test` as recovery.

### 5.3 Mailbox And Message Validation

- `ATM_MAILBOX_READ_FAILED`
- `ATM_MAILBOX_WRITE_FAILED`
- `ATM_MAILBOX_LOCK_FAILED`
- `ATM_MAILBOX_LOCK_TIMEOUT`
- `ATM_MESSAGE_VALIDATION_FAILED`
- `ATM_SELF_ADDRESSED_SEND_INVALID`
- `ATM_SERIALIZATION_FAILED`
- `TEMPLATE_CONTENT_NOT_UTF8` — template catalog registration rejected raw
  content that has no strict UTF-8 projection; replace the source with UTF-8
  text and retry. This is checked before either a catalog row or a decomposed
  message row can become durable.
- `TEMPLATE_LOAD_FAILED` — the selected template could not be loaded.
- `TEMPLATE_HASH_API_FAILED` — the approved template inspection/hash adapter
  could not produce a durable SHA/hash identity.
- `TEMPLATE_INSPECTION_PARSE_FAILED` — the approved template inspection parser
  rejected frontmatter or body/directive syntax before any identity or message
  row could be admitted.
- `TEMPLATE_REQUIRED_VARIABLE_MISSING` — a required frontmatter variable was
  absent after deterministic merge. This established code remains specific to
  the missing-required-variable case.
- `TEMPLATE_VARIABLE_RESOLUTION_FAILED` — template-variable resolution failed
  for a reason other than a missing required frontmatter variable. Correct the
  reported variable input or template expression and retry; the
  missing-required-variable case continues to use
  `TEMPLATE_REQUIRED_VARIABLE_MISSING`.
- `TEMPLATE_RENDER_VERIFICATION_FAILED` — rendering or the adapter-owned
  checked-emission verification failed before a body can be admitted, sent, or
  returned.  For malformed JSON the retained cause is redacted and identifies
  the diagnostic location without echoing rendered values.
- `TEMPLATE_INCLUDE_UNRESOLVED` — a detected include/import could not be
  resolved inside the declared root; no message or catalog row was written.
- `TEMPLATE_CLASSIFICATION_INVALID` — category, tag, or content-format input
  failed template-message classification validation.
- `TEMPLATE_WORKFLOW_INVALID` — template `metadata.tags` or
  `metadata.workflow` is malformed, partial, dynamic, duplicated, or otherwise
  outside the durable workflow declaration contract. Correct the immutable
  template source and register its resulting SHA again; no catalog or message
  row is written for the rejected declaration.
- `TEMPLATE_WORKFLOW_VALUE_INVALID` — a declared workflow scope or iteration
  variable is missing, null, non-scalar, blank, or exceeds the bounded stored
  value limit after deterministic merge. Supply a valid merged value before
  decomposed admission; the storage capability is not called.
- `TEMPLATE_TAG_RESERVED` — a sender/instance or template-authored tag uses an
  ATM-reserved derived prefix (`template-type:`, `content-format:`, or one of
  the `workflow-*:` prefixes). Remove the spoofed tag; only ATM derives those
  classifications during workflow-aware admission.
- `DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN` — a stored decomposed template was
  inspected during render-on-read and still declares an include, import, or
  from-import. Re-register the same SHA from a dependency-free source; ATM
  rejects the render before any resolver or loader can run.

#### 5.3.1 `ATM_MAILBOX_LOCK_TIMEOUT`

- code: `ATM_MAILBOX_LOCK_TIMEOUT`
- description: mailbox lock acquisition exceeded the total timeout budget before
  ATM could obtain the required exclusive lock set
- HTTP status: `503 Service Unavailable`
- context:
  - emitted by single-file mailbox mutations when one inbox lock remains
    contended past the configured deadline
  - emitted by multi-source `read`, `ack`, and `clear` when the full sorted lock
    set cannot be acquired under the shared timeout budget
  - signals a retriable contention condition; ATM must abort before persisting
    partial mailbox state

### 5.4 File Policy And Attachments

- `ATM_FILE_POLICY_REJECTED`
- `ATM_FILE_REFERENCE_REWRITE_FAILED`

### 5.5 Workflow And Timeouts

- `ATM_WORKFLOW_QUERY_INVALID` — a local workflow lifecycle projection used an
  empty selector or an impossible time range. Supply at least one exact
  start/end selector field and an ordered RFC 3339 range.
- `ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID` — configured telemetry worker
  capacity or timeout is outside its bounded range. ATM remains available with
  telemetry disabled; repair the configuration and restart the daemon. No
  longer emitted since the workflow telemetry runtime was removed; kept so
  older daemons' output still parses.
- `ATM_TELEMETRY_EXPORT_CONFIG_INVALID` — the configured OpenTelemetry
  endpoint or protocol is invalid. ATM remains available with export disabled;
  correct the `ATM_OTEL_*` configuration and restart the daemon.
- `ATM_WORKFLOW_TELEMETRY_DROPPED` — the best-effort telemetry sink could not
  accept a record during a full queue, timeout, failure, or bounded shutdown.
  Inspect runtime diagnostics; this never changes admission, routing, or a
  query result. No longer emitted since the workflow telemetry runtime was
  removed; kept so older daemons' output still parses.
- `ATM_WAIT_TIMEOUT`
- `ATM_ACK_INVALID_STATE`
- `ATM_CLEAR_INVALID_STATE`
- `ATM_ROSTER_NO_LEAD` — assign one lead: `atm teams update-member <team>
  <member> --agent-type lead`
- `ATM_ROSTER_MULTIPLE_LEADS` — keep one lead: `atm teams update-member <team>
  <member> --agent-type <other type>`
- `ATM_ROSTER_RESERVED_NAME` — rename the member: `atm-daemon is reserved for
  daemon-originated messages`
- `ATM_TASK_STALLED` — check the assignee or close the task: `atm task close
  <task_id> completed --stdin`
- `ATM_MEMBER_BLOCKED` — `<member> is waiting for interactive input; attach to
  its Herdr agent and answer the prompt`
- `ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET` — Herdr exposes an unnamed agent;
  run `herdr agent rename <pane_id> <target>` rather than only labelling its pane
- `ATM_WARNING_HERDR_MISMATCH` — ATM and Herdr report differing status, session,
  or foreground process; compare observations without changing liveness or delivery
- `ATM_HERDR_AGENT_NOT_VISIBLE` — the configured Herdr target does not resolve;
  inspect `atm doctor --json` and rename the Herdr agent or correct the roster alias
- `ATM_HERDR_UNAVAILABLE` — the Herdr process breaker is open or the endpoint is
  unavailable; retry after the reported breaker delay or start the Herdr server
- `ATM_HERDR_PROMPT_FAILED` — Herdr rejected a nudge prompt; inspect the target
  state and retry after correcting the reported condition

### 5.6 Observability

- `ATM_OBSERVABILITY_HEALTH_OK`
- `ATM_OBSERVABILITY_EMIT_FAILED`
- `ATM_OBSERVABILITY_QUERY_FAILED`
- `ATM_OBSERVABILITY_FOLLOW_FAILED`
- `ATM_OBSERVABILITY_HEALTH_FAILED`
- `ATM_OBSERVABILITY_BOOTSTRAP_FAILED`

### Unregistered sessions

- `ATM_UNREGISTERED_RECIPIENT_FORBIDDEN` — Send to the team lead and ask to be added to the roster.
- `ATM_UNREGISTERED_LIMIT_REACHED` — Ask the team lead to register your session before sending again.

### Direct harness sessions

- `ATM_SESSION_REGISTER_LOCAL_ONLY` — Register on the machine running the harness session.
- `ATM_SESSION_REGISTER_INVALID_ARGUMENT` — Check the harness session ID and socket path, then retry registration.
- `ATM_CLAUDE_SOCKET_UNAVAILABLE` — Check that the registered socket is a live local socket owned by the daemon user.
- `ATM_CLAUDE_SOCKET_WRITE_FAILED` — Check the session and mailbox before retrying.
- `ATM_CLAUDE_PID_NOT_ALIVE` — Restart the Claude Code session to re-register its socket.
- `ATM_CLAUDE_SOCKET_UNSUPPORTED_PLATFORM` — Use the configured delivery backend on this host.
- `ATM_CODEX_STALE_SESSION` — Restart the Codex session to register its current thread.
- `ATM_CODEX_BINARY_NOT_FOUND` — Install Codex or set codex.binary_path in .atm.toml.
- `ATM_CODEX_THREAD_ID_INVALID` — Register using the Codex session UUID.
- `ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT` — Set crossSessionInbound to accept in Claude Code settings and restart the session to re-register.
- `ATM_WARNING_CODEX_BINARY_NOT_FOUND` — Install Codex or set codex.binary_path in .atm.toml.

### 5.7 Recovery / Degradation Warnings

- `ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED`
- `ATM_WARNING_RESTORE_IN_PROGRESS`
- `ATM_WARNING_STALE_MAILBOX_LOCK`
- `ATM_WARNING_IDENTITY_DRIFT`
- `ATM_WARNING_BASELINE_MEMBER_MISSING`
- `ATM_WARNING_MAILBOX_RECORD_SKIPPED`
- `ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED`
- `ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED`
- `ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED`
- `ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK`
- `ATM_WARNING_SEND_ALERT_STATE_DEGRADED`

#### 5.7.1 `ATM_WARNING_STALE_MAILBOX_LOCK`

- code: `ATM_WARNING_STALE_MAILBOX_LOCK`
- description: `atm doctor` observed the same mailbox `.lock` sentinel at the
  start and end of the run, so the lock is likely stale
- HTTP status: `200 OK`
- context:
  - emitted as a warning finding during `atm doctor`
  - the message should include the persisted lock path
  - recovery guidance should tell the user to confirm no live ATM process owns
    the mailbox and then run `rm -f <path>`

### 5.8 Post-Send Hook

- `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY`
- `ATM_WARNING_HOOK_SKIPPED` (retired for filter non-match)
- `ATM_WARNING_HOOK_EXECUTION_FAILED`
- `ATM_POST_SEND_PANE_MISSING`
- `ATM_POST_SEND_TMUX_SEND_FAILED`

#### 5.8.1 `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY`

- code: `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY`
- description: `.atm.toml` contains the retired `post_send_hook_members` key
  instead of one or more explicit `[[atm.post_send_hooks]]` rules
- HTTP status: `400 Bad Request`
- context:
  - emitted during ATM config loading before send execution proceeds
  - requires migration guidance that explains the recipient-scoped rule shape
    and the `*` wildcard
  - `{config_path}` resolves to the discovered `.atm.toml` path that contained
    the retired key
  - expected output split:
    - message:
      ```text
      error: '{config_path}' field 'post_send_hook_members' is no longer supported.
      ```
    - recovery:
      ```text
      Replace 'post_send_hook_members' with one or more [[atm.post_send_hooks]]
      rules, each containing recipient = "name-or-*" and command = ["argv", ...].
      ```
  - the rendered CLI output may display the message and recovery together, but
    ATM stores them as separate fields on the structured error
  - must not be downgraded to a warning because the old key is ambiguous under
    the redesigned contract

#### 5.8.2 `ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS`

- code: `ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS`
- description: `.atm.toml` still uses the retired flat legacy post-send-hook
  filter keys
- HTTP status: `400 Bad Request`
- context:
  - emitted during ATM config loading before send execution proceeds
  - requires migration guidance that explains the recipient-scoped
    `[[atm.post_send_hooks]]` rule shape
  - flat legacy keys are ambiguous because they attempted to split sender and
    recipient filtering outside the new one-rule-per-recipient contract
  - must not be downgraded to a warning because the config cannot be safely
    interpreted under the current hook model

#### 5.8.3 `ATM_WARNING_HOOK_SKIPPED`

- code: `ATM_WARNING_HOOK_SKIPPED`
- description: retired for the hook filter non-match path; retained only as a
  historical registry entry for pre-fix behavior
- HTTP status: `200 OK`
- context:
  - hook filter non-match is expected behavior, not an operator-facing warning
  - delivery channel for filter non-match is debug-only structured diagnostics;
    it is not a caller-visible `warn!`, stderr warning, or send-result warning
    entry
  - the old warning template is retired for the filter non-match case and must
    not be emitted after this fix
  - actual caller-visible hook warnings now live only under
    `ATM_WARNING_HOOK_EXECUTION_FAILED`

#### 5.8.4 `ATM_WARNING_HOOK_EXECUTION_FAILED`

- code: `ATM_WARNING_HOOK_EXECUTION_FAILED`
- description: a configured post-send hook failed to start, exited non-zero,
  timed out, or otherwise failed during best-effort execution
- HTTP status: `200 OK`
- context:
  - emitted as a warning/diagnostic only after the mailbox send has already
    succeeded
  - this is the sole remaining caller-visible post-send-hook warning
  - must not roll back or convert a successful send into a command failure
  - may be accompanied by lower-level OS/process details and any structured
    hook result that was successfully parsed before failure

#### 5.8.5 `ATM_POST_SEND_PANE_MISSING`

- code: `ATM_POST_SEND_PANE_MISSING`
- description: a recipient marked for local tmux-backed post-send emission has
  no authoritative pane id in canonical roster state
- HTTP status: `200 OK`
- context:
  - emitted only after durable message persistence succeeds
  - must be logged with sender, recipient, recipient team, and message id
  - must surface as a sender-visible warning rather than rolling back send/ack
  - recovery should direct the operator to repair pane metadata through
    `atm teams update-member`

#### 5.8.6 `ATM_POST_SEND_TMUX_SEND_FAILED`

- code: `ATM_POST_SEND_TMUX_SEND_FAILED`
- description: ATM attempted local tmux-backed post-send emission but `tmux
  send-keys` failed or rejected the target pane
- HTTP status: `200 OK`
- context:
  - emitted only after durable message persistence succeeds
  - must be logged with sender, recipient, recipient team, pane id, and tmux
    failure detail

#### 5.8.7 `ATM_POST_SEND_GRAFT_UNAVAILABLE`

- code: `ATM_POST_SEND_GRAFT_UNAVAILABLE`
- description: ATM attempted graft-backed post-send emission but no graft
  advisory/session delivery surface was available
- HTTP status: `200 OK`
- context:
  - emitted only after durable message persistence succeeds
  - must surface as a sender-visible warning rather than rolling back send/ack
  - must preserve sender, recipient, recipient team, and message id in warning
    context so the degraded graft handoff is auditable
  - recovery should direct the operator to restore the graft advisory/session
    path before relying on automatic graft nudges

#### 5.8.8 `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE`

- code: `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE`
- description: a graft receiver activation conflicted with a live owner of the
  same canonical graft root, team, and agent endpoint
- HTTP status: `409 Conflict`
- context:
  - the existing receiver remains authoritative; the conflicting activation
    must not replace its socket or endpoint record
  - context identifies the canonical root, team, and agent but never includes
    the receiver capability
  - recovery is to stop or repair the competing graft session, then retry

#### 5.8.9 `ATM_POST_SEND_ADVISORY_DELIVERY_FAILED`

- code: `ATM_POST_SEND_ADVISORY_DELIVERY_FAILED`
- description: ATM reached the graft advisory/session handoff but delivery of
  the post-send event still failed
- HTTP status: `200 OK`
- context:
  - emitted only after durable message persistence succeeds
  - must surface as a sender-visible warning rather than rolling back send/ack
  - must preserve sender, recipient, recipient team, and message id in warning
    context so the failed graft advisory handoff is auditable
  - recovery should direct the operator to investigate the graft receiver
    availability or advisory transport health before retrying automated nudges
  - must surface as a sender-visible warning rather than rolling back send/ack
  - recovery should direct the operator to verify the pane still exists and
    repair stale pane metadata through `atm teams update-member`

### 5.9 Mailbox Lock Read-Only Filesystem

- `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM`

#### 5.9.1 `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM`

- code: `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM`
- description: ATM could not create, update, or remove the mailbox lock
  sentinel because the underlying filesystem is read-only
- HTTP status: `500 Internal Server Error`
- context:
  - emitted for lock-path `open`, owner-record truncate/write, or stale-sentinel
    removal when the underlying OS reports a read-only filesystem
  - this is more specific than `ATM_MAILBOX_LOCK_FAILED` because the operator
    remediation is to restore writability or move the ATM home, not to wait for
    lock contention or adjust discretionary permissions
  - required platform classification:
    - Linux/macOS: raw OS error `EROFS` (`30`)
    - Windows: raw OS error `ERROR_WRITE_PROTECT` (`19`)
  - required output split:
    - message:
      ```text
      error: mailbox lock {operation} failed for {lock_path}: filesystem is read-only.
      ```
    - recovery:
      ```text
      Remount or move the ATM home to a writable filesystem, then retry the ATM command.
      ```

### `atm doctor` team scope

`atm doctor` resolves its roster scope using the following precedence:

| Invocation | Scope |
| --- | --- |
| `--team <team>` | The explicitly named team; this overrides `ATM_TEAM`. |
| `ATM_TEAM=<team>` | Only the ambient caller team when no `--team` is supplied. |
| `--all-teams` | Every team in the canonical roster store. |
| Neither a team nor `--all-teams` | Every canonical roster team, plus an informational finding explaining that no team was resolved. |

`--team` and `--all-teams` are mutually exclusive and return an argument
conflict (exit status 2). JSON reports identify the effective scope in
`team_scope`; all-team reports contain one roster in `team_rosters` per team.

### 5.10 Runtime Families

The following families are part of the current runtime line. Store codes are
already materialized in `crates/atm-error/src/error_codes.rs`; the remaining
families stay documented here as the shared contract for the later runtime
surface.

#### 5.10.1 Store

- `ATM_STORE_OPEN_FAILED`
- `ATM_STORE_BOOTSTRAP_FAILED`
- `ATM_STORE_MIGRATION_FAILED`
- `ATM_STORE_QUERY_FAILED`
- `ATM_STORE_BUSY`
- `ATM_STORE_CONSTRAINT_VIOLATION`
- `ATM_STORE_TRANSACTION_FAILED`

#### 5.10.2 Ingest / Export

- `ATM_INGEST_FAILED`
- `ATM_WARNING_INGEST_BACKPRESSURE`
- `ATM_WARNING_INGEST_RECORD_SKIPPED`
- `ATM_EXPORT_FAILED`
- `ATM_EXPORT_REPLAY_FAILED`

#### 5.10.3 Transport

- `ATM_TRANSPORT_CONNECT_FAILED`
- `ATM_TRANSPORT_TIMEOUT`
- `ATM_TRANSPORT_PROTOCOL_FAILED`
- `ATM_TRANSPORT_REMOTE_UNREACHABLE`

#### 5.10.4 Daemon Runtime / Singleton / Client

- `ATM_DAEMON_ALREADY_RUNNING`
- `ATM_DAEMON_SINGLETON_RELEASE_FAILED`
- `ATM_DAEMON_RUNTIME_OVER_CAPACITY`
- `ATM_DAEMON_SHUTDOWN_TIMEOUT`
- `ATM_DAEMON_SIGNAL_RELOAD_FAILED`
- `ATM_DAEMON_UNAVAILABLE`
- `ATM_RUNTIME_ROOT_INVALID`
- `ATM_RUNTIME_BOOTSTRAP_REFUSED`
- `ATM_DAEMON_CLIENT_TIMEOUT`
- drop-time best-effort cleanup may log `ATM_DAEMON_CLIENT_TIMEOUT` as a
  warning because the mailbox command has already succeeded, but public
  acquisition/sweep paths must return the structured error directly
- `ATM_DAEMON_LAUNCH_GATE_REJECTED`
- `ATM_DAEMON_SERVING_STATE_REJECTED`
- `ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED`
- `ATM_DAEMON_AUTO_START_FAILED`
- `ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED`

### 5.11 Task Hooks And Cron

- `ATM_HOOK_MODULE_INVALID`
- `ATM_CRON_EXPR_INVALID`
- `ATM_CRON_TRIGGER_DELAY_INVALID`
- `ATM_HOOK_REFUSED`
- `ATM_HOOK_EXIT`
- `ATM_HOOK_TIMEOUT`
- `ATM_HOOK_MALFORMED`

#### 5.11.1 `ATM_HOOK_MODULE_INVALID`

- code: `ATM_HOOK_MODULE_INVALID`
- display prefix: `HOOK.MODULE_INVALID:`
- description: a hook registration names a module path or hook name that the
  register route does not accept, or a task hook's timeout exceeds
  `HOOK_TIMEOUT_MAX_MS`
- HTTP status: `400 Bad Request` (`is_validation` is true)
- context:
  - raised by `HookName::parse_task_hook` and the register route before any row is written
  - recovery names the supported task hook names and the timeout cap
  - the CLI exit code is `3`

#### 5.11.2 `ATM_CRON_EXPR_INVALID`

- code: `ATM_CRON_EXPR_INVALID`
- display prefix: `CRON.EXPR_INVALID:`
- description: a cron expression or `--until` time is not a valid schedule, or
  the `--until` time is not later than now
- HTTP status: `400 Bad Request` (`is_validation` is true)
- context:
  - raised by `AtmCron::start` before any schedule row is written
  - the CLI exit code is `3`

#### `ATM_CRON_TRIGGER_DELAY_INVALID`

- code: `ATM_CRON_TRIGGER_DELAY_INVALID`
- description: a cron trigger delay is outside 0 through 60 seconds
- HTTP status: `400 Bad Request`; CLI exit code: `3`
- recovery: choose a delay within the supported range

#### 5.11.3 `ATM_HOOK_REFUSED`

- code: `ATM_HOOK_REFUSED`
- display prefix: none; the hook's own message is returned verbatim
- description: a hook replied `{"result": "refused", "message": ...}` and the
  chain stopped
- HTTP status: `400 Bad Request` (`is_validation` is true)
- context:
  - the message is returned to the caller and logged; nothing is written
  - the error has empty catalog guidance, so no `Recovery:` line is appended
  - the CLI exit code is `3`

#### 5.11.4 `ATM_HOOK_EXIT`

- code: `ATM_HOOK_EXIT`
- display prefix: `HOOK.EXIT:`
- description: a hook process could not run, was terminated by a signal,
  exited non-zero, panicked in the runner, or lacked a required interpreter
- HTTP status: `503 Service Unavailable` (`is_validation` is false)
- context:
  - the stderr tail is included for a non-zero exit
  - the CLI exit code is `1`

#### 5.11.5 `ATM_HOOK_TIMEOUT`

- code: `ATM_HOOK_TIMEOUT`
- display prefix: `HOOK.TIMEOUT:`
- description: a hook did not reply within its deadline, or the request budget
  was exhausted before the hook ran
- HTTP status: `503 Service Unavailable` (`is_validation` is false)
- context:
  - the detail names the phase and the budget that ran out
  - the CLI exit code is `1`

#### 5.11.6 `ATM_HOOK_MALFORMED`

- code: `ATM_HOOK_MALFORMED`
- display prefix: `HOOK.MALFORMED:`
- description: a hook reply does not match the reply contract
- HTTP status: `503 Service Unavailable` (`is_validation` is false)
- context:
  - the reply is rejected before any action runs
  - the CLI exit code is `1`

## 6. Mapping Rules

Required mapping rules:

- every `AtmErrorKind` maps to one or more specific `AtmErrorCode` values
- the code is more specific than the coarse `AtmErrorKind`
- warnings that do not become `AtmError` still use a registry code
- tests should assert the stable code, not only the human-readable message

| `AtmErrorKind` | Default `AtmErrorCode` | Additional implemented codes in the same kind |
| --- | --- | --- |
| `Config` | `ATM_CONFIG_PARSE_FAILED` | `ATM_CONFIG_HOME_UNAVAILABLE`, `ATM_HOME_UNRESOLVED`, `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY`, `ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS`, `ATM_CONFIG_TEAM_PARSE_FAILED` |
| `MissingDocument` | `ATM_CONFIG_TEAM_MISSING` | none |
| `Address` | `ATM_ADDRESS_PARSE_FAILED` | none |
| `Identity` | `ATM_IDENTITY_UNAVAILABLE` | none |
| `TeamNotFound` | `ATM_TEAM_NOT_FOUND` | `ATM_TEAM_UNAVAILABLE` |
| `AgentNotFound` | `ATM_AGENT_NOT_FOUND` | none |
| `MailboxLock` | `ATM_MAILBOX_LOCK_FAILED` | `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM`, `ATM_MAILBOX_LOCK_TIMEOUT` |
| `MailboxRead` | `ATM_MAILBOX_READ_FAILED` | none |
| `MailboxWrite` | `ATM_MAILBOX_WRITE_FAILED` | none |
| `FilePolicy` | `ATM_FILE_POLICY_REJECTED` | `ATM_FILE_REFERENCE_REWRITE_FAILED` |
| `Validation` | `ATM_MESSAGE_VALIDATION_FAILED` | `ATM_SELF_ADDRESSED_SEND_INVALID`, `ATM_ACK_INVALID_STATE`, `ATM_CLEAR_INVALID_STATE` |
| `Serialization` | `ATM_SERIALIZATION_FAILED` | none |
| `Timeout` | `ATM_WAIT_TIMEOUT` | none |
| `Store` | `ATM_STORE_QUERY_FAILED` | `ATM_STORE_OPEN_FAILED`, `ATM_STORE_BOOTSTRAP_FAILED`, `ATM_STORE_MIGRATION_FAILED`, `ATM_STORE_BUSY`, `ATM_STORE_CONSTRAINT_VIOLATION`, `ATM_STORE_TRANSACTION_FAILED` |
| `ObservabilityEmit` | `ATM_OBSERVABILITY_EMIT_FAILED` | none |
| `ObservabilityBootstrap` | `ATM_OBSERVABILITY_BOOTSTRAP_FAILED` | none |
| `ObservabilityQuery` | `ATM_OBSERVABILITY_QUERY_FAILED` | none |
| `ObservabilityFollow` | `ATM_OBSERVABILITY_FOLLOW_FAILED` | none |
| `ObservabilityHealth` | `ATM_OBSERVABILITY_HEALTH_FAILED` | `ATM_OBSERVABILITY_HEALTH_OK`, `ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED` |

Store-facing rusqlite layers classify persistence failures first, then command
adapters preserve those codes under the caller-visible `AtmErrorKind::Store`
coarse kind.

## 7. Recoverability Classification

Every documented `AtmErrorCode` must carry one recoverability classification.

Allowed classes:
- `retryable`
- `operator_actionable`
- `fail_closed`
- `warning_only`

Classification rules:
- warning-prefixed codes default to `warning_only`
- configuration and validation failures that require user change default to
  `operator_actionable`
- transport/store/runtime saturation and timeout failures default to
  `retryable` unless the documented recovery requires operator intervention
- invariant-preserving hard stops default to `fail_closed`

### 7.1 Classification By Code

| `AtmErrorCode` | Classification |
| --- | --- |
| `ATM_CONFIG_HOME_UNAVAILABLE` | `operator_actionable` |
| `ATM_HOME_UNRESOLVED` | `operator_actionable` |
| `ATM_CONFIG_PARSE_FAILED` | `operator_actionable` |
| `ATM_CONFIG_TEAM_PARSE_FAILED` | `operator_actionable` |
| `ATM_CONFIG_TEAM_MISSING` | `operator_actionable` |
| `ATM_IDENTITY_UNAVAILABLE` | `operator_actionable` |
| `ATM_ADDRESS_PARSE_FAILED` | `operator_actionable` |
| `ATM_TEAM_UNAVAILABLE` | `operator_actionable` |
| `ATM_TEAM_NOT_FOUND` | `operator_actionable` |
| `ATM_AGENT_NOT_FOUND` | `operator_actionable` |
| `ATM_MAILBOX_READ_FAILED` | `operator_actionable` |
| `ATM_MAILBOX_WRITE_FAILED` | `operator_actionable` |
| `ATM_MAILBOX_LOCK_FAILED` | `operator_actionable` |
| `ATM_MAILBOX_LOCK_TIMEOUT` | `retryable` |
| `ATM_MESSAGE_VALIDATION_FAILED` | `operator_actionable` |
| `ATM_SELF_ADDRESSED_SEND_INVALID` | `operator_actionable` |
| `ATM_SERIALIZATION_FAILED` | `fail_closed` |
| `TEMPLATE_CONTENT_NOT_UTF8` | `operator_actionable` |
| `ATM_FILE_POLICY_REJECTED` | `operator_actionable` |
| `ATM_FILE_REFERENCE_REWRITE_FAILED` | `operator_actionable` |
| `ATM_WAIT_TIMEOUT` | `retryable` |
| `ATM_ACK_INVALID_STATE` | `operator_actionable` |
| `ATM_CLEAR_INVALID_STATE` | `operator_actionable` |
| `ATM_OBSERVABILITY_HEALTH_OK` | `warning_only` |
| `ATM_OBSERVABILITY_EMIT_FAILED` | `operator_actionable` |
| `ATM_OBSERVABILITY_QUERY_FAILED` | `operator_actionable` |
| `ATM_OBSERVABILITY_FOLLOW_FAILED` | `operator_actionable` |
| `ATM_OBSERVABILITY_HEALTH_FAILED` | `operator_actionable` |
| `ATM_OBSERVABILITY_BOOTSTRAP_FAILED` | `operator_actionable` |
| `ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED` | `warning_only` |
| `ATM_WARNING_RESTORE_IN_PROGRESS` | `warning_only` |
| `ATM_WARNING_STALE_MAILBOX_LOCK` | `warning_only` |
| `ATM_WARNING_IDENTITY_DRIFT` | `warning_only` |
| `ATM_WARNING_BASELINE_MEMBER_MISSING` | `warning_only` |
| `ATM_WARNING_MAILBOX_RECORD_SKIPPED` | `warning_only` |
| `ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED` | `warning_only` |
| `ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED` | `warning_only` |
| `ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED` | `warning_only` |
| `ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK` | `warning_only` |
| `ATM_WARNING_SEND_ALERT_STATE_DEGRADED` | `warning_only` |
| `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY` | `operator_actionable` |
| `ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS` | `operator_actionable` |
| `ATM_WARNING_HOOK_SKIPPED` | `warning_only` |
| `ATM_WARNING_HOOK_EXECUTION_FAILED` | `warning_only` |
| `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM` | `operator_actionable` |
| `ATM_STORE_OPEN_FAILED` | `operator_actionable` |
| `ATM_STORE_BOOTSTRAP_FAILED` | `operator_actionable` |
| `ATM_STORE_MIGRATION_FAILED` | `operator_actionable` |
| `ATM_STORE_QUERY_FAILED` | `operator_actionable` |
| `ATM_STORE_BUSY` | `retryable` |
| `ATM_STORE_CONSTRAINT_VIOLATION` | `fail_closed` |
| `ATM_STORE_TRANSACTION_FAILED` | `retryable` |
| `ATM_INGEST_FAILED` | `operator_actionable` |
| `ATM_WARNING_INGEST_BACKPRESSURE` | `warning_only` |
| `ATM_WARNING_INGEST_RECORD_SKIPPED` | `warning_only` |
| `ATM_EXPORT_FAILED` | `operator_actionable` |
| `ATM_EXPORT_REPLAY_FAILED` | `retryable` |
| `ATM_TRANSPORT_CONNECT_FAILED` | `retryable` |
| `ATM_TRANSPORT_TIMEOUT` | `retryable` |
| `ATM_TRANSPORT_PROTOCOL_FAILED` | `fail_closed` |
| `ATM_TRANSPORT_REMOTE_UNREACHABLE` | `retryable` |
| `ATM_DAEMON_ALREADY_RUNNING` | `operator_actionable` |
| `ATM_DAEMON_SINGLETON_RELEASE_FAILED` | `operator_actionable` |
| `ATM_DAEMON_RUNTIME_OVER_CAPACITY` | `retryable` |
| `ATM_DAEMON_SHUTDOWN_TIMEOUT` | `operator_actionable` |
| `ATM_DAEMON_SIGNAL_RELOAD_FAILED` | `operator_actionable` |
| `ATM_DAEMON_UNAVAILABLE` | `operator_actionable` |
| `ATM_RUNTIME_ROOT_INVALID` | `operator_actionable` |
| `ATM_RUNTIME_BOOTSTRAP_REFUSED` | `fail_closed` |
| `ATM_DAEMON_CLIENT_TIMEOUT` | `retryable` |
| `ATM_DAEMON_LAUNCH_GATE_REJECTED` | `fail_closed` |
| `ATM_DAEMON_SERVING_STATE_REJECTED` | `fail_closed` |
| `ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED` | `operator_actionable` |
| `ATM_DAEMON_AUTO_START_FAILED` | `operator_actionable` |
| `ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED` | `operator_actionable` |
| `ATM_IDENTITY_INVALID` | `operator_actionable` |
| `ATM_IDENTITY_CONFLICT` | `operator_actionable` |
| `ATM_MEMBER_ALREADY_EXISTS` | `operator_actionable` |
| `ATM_MEMBER_NOT_FOUND` | `operator_actionable` |
| `ATM_SOCKET_OVERRIDE_FORBIDDEN` | `fail_closed` |
| `ATM_DAEMON_MAY_HAVE_EXECUTED` | `fail_closed` |
| `ATM_DAEMON_LIFECYCLE_WEDGE` | `operator_actionable` |
| `ATM_DAEMON_CONNECTION_SATURATED` | `retryable` |
| `REMOTE_DELIVERY_UNCONFIRMED` | `retryable` |
| `ATM_PEER_CONFIG_VALIDATION_FAILED` | `operator_actionable` |
| `ATM_CERTIFICATE_OPERATION_FAILED` | `operator_actionable` |
| `ATM_PEER_AUTHENTICATION_FAILED` | `fail_closed` |
| `ATM_BIND_PREFLIGHT_FAILED` | `operator_actionable` |
| `ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE` | `operator_actionable` |
| `ATM_TEAM_INVALID` | `operator_actionable` |
| `ATM_INTERNAL_ERROR` | `fail_closed` |
| `ATM_SEARCH_LOCAL_ONLY` | `operator_actionable` |
| `ATM_LOCAL_HTTP_CAPABILITY_INVALID` | `operator_actionable` |
| `ATM_LOCAL_HTTP_ENDPOINT_MISSING` | `operator_actionable` |
| `ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK` | `fail_closed` |
| `ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING` | `operator_actionable` |
| `ATM_LOCAL_HTTP_CAPABILITY_REVOKED` | `fail_closed` |
| `ATM_MESSAGE_ID_CONFLICT` | `fail_closed` |
| `ATM_NUDGE_TEMPLATE_BODY_EMPTY` | `operator_actionable` |
| `ATM_CALLER_CONTEXT_REQUEST_INVALID` | `operator_actionable` |
| `DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN` | `operator_actionable` |
| `TEMPLATE_LOAD_FAILED` | `operator_actionable` |
| `TEMPLATE_HASH_API_FAILED` | `operator_actionable` |
| `TEMPLATE_INSPECTION_PARSE_FAILED` | `operator_actionable` |
| `TEMPLATE_REQUIRED_VARIABLE_MISSING` | `operator_actionable` |
| `TEMPLATE_VARIABLE_RESOLUTION_FAILED` | `operator_actionable` |
| `TEMPLATE_RENDER_VERIFICATION_FAILED` | `fail_closed` |
| `TEMPLATE_INCLUDE_UNRESOLVED` | `operator_actionable` |
| `TEMPLATE_CLASSIFICATION_INVALID` | `operator_actionable` |
| `TEMPLATE_WORKFLOW_INVALID` | `operator_actionable` |
| `TEMPLATE_WORKFLOW_VALUE_INVALID` | `operator_actionable` |
| `TEMPLATE_TAG_RESERVED` | `operator_actionable` |
| `ATM_WARNING_SQLITE_HEALTH_DEGRADED` | `warning_only` |
| `ATM_WARNING_ROSTER_DRIFT` | `warning_only` |
| `ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET` | `warning_only` |
| `ATM_WARNING_HERDR_MISMATCH` | `warning_only` |
| `ATM_HERDR_AGENT_NOT_VISIBLE` | `operator_actionable` |
| `ATM_HERDR_UNAVAILABLE` | `retryable` |
| `ATM_HERDR_PROMPT_FAILED` | `retryable` |
| `ATM_POST_SEND_PANE_MISSING` | `retryable` |
| `ATM_POST_SEND_TMUX_SEND_FAILED` | `retryable` |
| `ATM_POST_SEND_GRAFT_UNAVAILABLE` | `retryable` |
| `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE` | `operator_actionable` |
| `ATM_POST_SEND_ADVISORY_DELIVERY_FAILED` | `retryable` |
| `ATM_HELP_TOPIC_NOT_FOUND` | `operator_actionable` |
| `ATM_HOOK_MODULE_INVALID` | `operator_actionable` |
| `ATM_CRON_EXPR_INVALID` | `operator_actionable` |
| `ATM_CRON_TRIGGER_DELAY_INVALID` | `operator_actionable` |
| `ATM_HOOK_REFUSED` | `operator_actionable` |
| `ATM_HOOK_EXIT` | `retryable` |
| `ATM_HOOK_TIMEOUT` | `retryable` |
| `ATM_HOOK_MALFORMED` | `retryable` |

## 8. Evolution Rules

- Add new codes here before implementation lands.
- Do not reuse an existing code for a different failure meaning.
- If a code must be retired, leave it documented as deprecated rather than
  silently removing history.
