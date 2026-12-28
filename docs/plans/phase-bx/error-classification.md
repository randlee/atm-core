# atm-core error classification for sc-error (phase bx)

Read-only classification pass, 2026-12-27, at atm-core `dbf2e93de` (scratch/phase-bx-sc-runtime-map). sc-error reference: `/Users/randlee/github/sc-error` at 34cb5b3 (`crates/sc-error/src/standard.rs`, `crates/sc-error-cli/src/lib.rs`, `crates/sc-error-http/src/lib.rs`). Machine-readable copy: `error-classification.json`.

## Summary

- Codes: **154**, not 149. `AtmErrorCode` at `crates/atm-error/src/error_codes.rs:20-215` has 154 variants and `as_str` has 154 arms. The script asserts the count.
- Classes: **15** (2 sc-error standard: ARGUMENT, INTERNAL; 13 atm-core). USAGE and IO are unused: clap usage errors never become an `AtmErrorCode`, and no code means a bare filesystem failure.
- Exit changes: **53**. HTTP status changes: **38**. Rows that change either: **70**.
- Current values come from `exit_code_for_atm_error` (`crates/atm/src/main.rs:106-219`) and `error_response` (`crates/atm-http-runtime/src/message_handler.rs:957-967`: 400 if `is_validation()` (`crates/atm-storage/src/error.rs:102-121`) or LocalHttpCapabilityInvalid/LocalHttpEndpointNonLoopback, otherwise 503). The script parses both from source.
- Other code-to-output mappings found by grep. (1) `atm-daemon` `replacement_exit_code` (`crates/atm-daemon/src/main.rs:33-48`): 64 if `is_validation()` or ConfigParseFailed/ConfigHomeUnavailable/DaemonServingStateRejected, 70 for DaemonUnavailable, otherwise 1. This is a second exit table and is out of scope for these tables; if `is_validation()` is redefined as "class in {ARGUMENT, NOT_FOUND, CONFLICT, PERMISSION}", the daemon's 64 set grows with it. (2) `atm-daemon-benchmark.rs:524` uses `is_validation()` as a predicate. (3) Python: `atm-query-python/src/lib.rs:120-135` and `atm-graft-python/src/lib.rs:70-92` raise one exception type each and set the `code`, `message` and `cause` attributes. No class or per-code mapping exists there, so nothing changes. (4) Route-level 503s (`atm-http-runtime/src/lib.rs:3138,3165`, `diagnostics_route.rs`) are not derived from codes.
- HTTP choice: every request-rejection class (ARGUMENT, NOT_FOUND, CONFLICT, PERMISSION) maps to 400. Changing a table row to 404/409/403 later needs no reclassification; doing it now would change more values (`docs/plans/phase-bx/sc-runtime-map.md` 'Not now'). INTERNAL maps to 503, not sc-error-http's 500, to keep today's value. That row is an atm table choice, not a class choice.

## Classes

| Class | Origin | Meaning | Exit | HTTP |
|---|---|---|---|---|
| ARGUMENT | sc-error standard | Caller input (argument, env value, request field, schedule, template variable value) does not satisfy its stated contract. | 3 | 400 |
| NOT_FOUND | atm-core | A named entity (team, member, agent, task, session, sender, topic) does not exist. | 3 | 400 |
| CONFLICT | atm-core | The request is well formed but conflicts with current durable state (already exists/active/closed, stale generation, replayed nonce, limit reached). | 3 | 400 |
| PERMISSION | atm-core | The caller is not authenticated or not allowed to do this (bad/revoked capability or key, wrong host, not the counterparty, refused by policy or a hook). | 3 | 400 |
| CONFIG | atm-core | Operator-owned configuration or catalog content (config files, peer config, certificates, bind addresses, templates, telemetry config) is missing, unreadable or invalid. | 2 | 503 |
| RUNTIME | atm-core | The local ATM runtime (daemon, runtime root, local HTTP endpoint, connection capacity) cannot serve the request. | 4 | 503 |
| STORE | atm-core | Reading, writing or locking the durable store (mailbox rows, store queries) failed. | 5 | 503 |
| FILE_REFERENCE | atm-core | A file reference in a message was refused by file policy or could not be rewritten. | 6 | 503 |
| OBSERVABILITY | atm-core | The observability subsystem failed to emit, query, follow, bootstrap or report health. | 7 | 503 |
| SERIALIZATION | atm-core | Encoding or decoding a record failed. | 8 | 503 |
| TIMEOUT | atm-core | A bounded operation did not finish before its deadline. | 9 | 503 |
| OUTCOME_UNKNOWN | atm-core | The operation may or may not have taken effect; reconcile before retrying. | 1 | 503 |
| DEPENDENCY | atm-core | An external process or backend ATM drives (Herdr, tmux, graft receiver, hook process, peer transport) failed, is missing, or replied unusably. | 1 | 503 |
| ADVISORY | atm-core | A reported condition that is not itself a failed request: warnings, health/status reports, dropped best-effort telemetry, doctor findings. | 1 | 503 |
| INTERNAL | sc-error standard | An unexpected internal failure; a bug in ATM, not in the input. | 1 | 503 |

## Tables

Exit table (sc-error-cli `ExitTable`, default 1 for an unlisted class; `DEFAULT_EXIT` is not used because it maps ARGUMENT to 2):

```rust
pub const ATM_EXIT: &ExitTable = &[
    (ARGUMENT, 3),
    (NOT_FOUND, 3),
    (CONFLICT, 3),
    (PERMISSION, 3),
    (CONFIG, 2),
    (RUNTIME, 4),
    (STORE, 5),
    (FILE_REFERENCE, 6),
    (OBSERVABILITY, 7),
    (SERIALIZATION, 8),
    (TIMEOUT, 9),
];  // OUTCOME_UNKNOWN, DEPENDENCY, ADVISORY, INTERNAL -> default 1
```

HTTP table (sc-error-http `StatusTable`, caller default 503 per 0.2.2):

```rust
pub const ATM_STATUS: &StatusTable = &[
    (ARGUMENT, 400),
    (NOT_FOUND, 400),
    (CONFLICT, 400),
    (PERMISSION, 400),
];  // every other class -> default 503
```

## Changes

| Wire code | Class | Exit old -> new | HTTP old -> new | Why |
|---|---|---|---|---|
| `ATM_IDENTITY_UNAVAILABLE` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_IDENTITY_INVALID` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_IDENTITY_CONFLICT` | CONFLICT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_MEMBER_ALREADY_EXISTS` | CONFLICT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_MEMBER_NOT_FOUND` | NOT_FOUND | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_SOCKET_OVERRIDE_FORBIDDEN` | CONFIG | 4 -> 2 | 503 | A forbidden socket-override source is a configuration refusal, not daemon unavailability (old exit 4 bucket, main.rs:147). |
| `ATM_DAEMON_MAY_HAVE_EXECUTED` | OUTCOME_UNKNOWN | 4 -> 1 | 503 | Outcome is unknown, the same meaning as REMOTE_DELIVERY_UNCONFIRMED and ATM_TOOL_COMMIT_UNCERTAIN (both exit 1); exit 4 says 'daemon unavailable', which hides that the request may have run. |
| `ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START` | TIMEOUT | 1 -> 9 | 503 | Deadline expired; TIMEOUT (exit 9, today only ATM_WAIT_TIMEOUT). Old 1 was the default arm (main.rs:174). |
| `ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START` | TIMEOUT | 1 -> 9 | 503 | As above. |
| `ATM_PEER_WIRE_MODE_INVALID` | ARGUMENT | 1 -> 3 | 400 | Invalid launch argument; already HTTP 400. Old exit 1 is the default arm: it was in is_validation but not in exit bucket 3. |
| `ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN` | ARGUMENT | 1 -> 3 | 400 | Input contract violation (mode may only come from the launch argument); already 400; exit default 1 -> 3. |
| `ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED` | PERMISSION | 1 -> 3 | 400 | Authentication required; already 400; exit default 1 -> 3. |
| `ATM_PEER_CONFIG_VALIDATION_FAILED` | CONFIG | 3 -> 2 | 503 | Peer configuration invalid is CONFIG (exit 2); old exit 3 grouped it with caller validation (main.rs:114). |
| `ATM_CERTIFICATE_OPERATION_FAILED` | CONFIG | 3 -> 2 | 503 | Certificate material is operator configuration (CONFIG, exit 2); old exit 3 from main.rs:114. |
| `ATM_PEER_AUTHENTICATION_FAILED` | PERMISSION | 1 -> 3 | 503 -> 400 | Peer failed mTLS/pin authentication: PERMISSION (3/400). Old values were defaults. |
| `ATM_TRANSPORT_TIMEOUT` | TIMEOUT | 1 -> 9 | 503 | Deadline expired: TIMEOUT (exit 9). Old 1 was the default arm. |
| `ATM_BIND_PREFLIGHT_FAILED` | CONFIG | 3 -> 2 | 503 | Configured bind address cannot bind (atm-runtime/src/composition.rs:234-238): CONFIG, exit 2; old 3 from main.rs:114. |
| `ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED` | CONFLICT | 4 -> 3 | 503 -> 400 | State conflict, not daemon unavailability: exit 4 -> 3, 503 -> 400. |
| `ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED` | NOT_FOUND | 4 -> 3 | 503 -> 400 | Named session does not exist: exit 4 -> 3, 503 -> 400. |
| `ATM_ADDRESS_PARSE_FAILED` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_TEAM_UNAVAILABLE` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_TEAM_INVALID` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_TEAM_NOT_FOUND` | NOT_FOUND | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_AGENT_NOT_FOUND` | NOT_FOUND | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_MAILBOX_LOCK_TIMEOUT` | TIMEOUT | 5 -> 9 | 503 | Lock wait hit its deadline: TIMEOUT. Exit 5 -> 9; HTTP stays 503. |
| `ATM_TASK_ALREADY_ACTIVE` | CONFLICT | 1 -> 3 | 400 | State conflict like TASK_ALREADY_CLOSED (exit 3). Old exit 1: in is_validation but missing from exit bucket 3; main.rs:1428-1434 pins 1. |
| `ATM_SEARCH_LOCAL_ONLY` | ARGUMENT | 1 -> 3 | 503 -> 400 | Request asks for an unsupported (peer) search scope: ARGUMENT (3/400). |
| `ATM_LOCAL_HTTP_CAPABILITY_INVALID` | PERMISSION | 1 -> 3 | 400 | Invalid capability token is an authentication failure: PERMISSION. Already 400; exit default 1 -> 3. |
| `ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED` | RUNTIME | 1 -> 4 | 503 | Client cannot reach the local daemon endpoint: RUNTIME, exit 4 like ATM_DAEMON_UNAVAILABLE. |
| `ATM_LOCAL_HTTP_ENDPOINT_MISSING` | RUNTIME | 1 -> 4 | 503 | As above. |
| `ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK` | PERMISSION | 1 -> 3 | 400 | Fail-closed refusal of a non-loopback endpoint: PERMISSION. Already 400; exit 1 -> 3. |
| `ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING` | RUNTIME | 1 -> 4 | 503 | As above. |
| `ATM_LOCAL_HTTP_CAPABILITY_REVOKED` | PERMISSION | 1 -> 3 | 503 -> 400 | Revoked capability: PERMISSION (3/400). |
| `ATM_MESSAGE_ID_CONFLICT` | CONFLICT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_SELF_ADDRESSED_SEND_INVALID` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_NUDGE_TEMPLATE_BODY_EMPTY` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_CALLER_CONTEXT_REQUEST_INVALID` | ARGUMENT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `TEMPLATE_CONTENT_NOT_UTF8` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `TEMPLATE_INSPECTION_PARSE_FAILED` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `TEMPLATE_REQUIRED_VARIABLE_MISSING` | ARGUMENT | 2 -> 3 | 503 -> 400 | Catalog guidance: 'provide values for required or referenced variables' (atm-storage/src/error_catalog.rs:279-282), so the caller's input is missing: ARGUMENT. Old exit 2 from is_configuration_error (main.rs:187); main.rs:1457-1465 pins 2. |
| `TEMPLATE_VARIABLE_RESOLUTION_FAILED` | ARGUMENT | 2 -> 3 | 503 -> 400 | Same catalog guidance as above: ARGUMENT. main.rs:1457-1465 pins 2. |
| `TEMPLATE_CLASSIFICATION_INVALID` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `TEMPLATE_WORKFLOW_INVALID` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `TEMPLATE_WORKFLOW_VALUE_INVALID` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `TEMPLATE_TAG_RESERVED` | CONFIG | 1 -> 2 | 503 | Template catalog content invalid: CONFIG, exit 2 like TEMPLATE_LOAD_FAILED and TEMPLATE_INCLUDE_UNRESOLVED (main.rs:178-193). Old 1 was the default arm. |
| `ATM_WORKFLOW_QUERY_INVALID` | ARGUMENT | 1 -> 3 | 503 -> 400 | Invalid caller query: ARGUMENT (3/400). Old values were defaults. |
| `ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID` | CONFIG | 1 -> 2 | 503 | Configuration invalid: CONFIG (exit 2). Doc comment says the error is reported and telemetry disabled, so it may never reach an exit path; not verified. |
| `ATM_TELEMETRY_EXPORT_CONFIG_INVALID` | CONFIG | 1 -> 2 | 503 | As above. |
| `ATM_ACK_INVALID_STATE` | CONFLICT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_CLEAR_INVALID_STATE` | CONFLICT | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_OBSERVABILITY_HEALTH_OK` | ADVISORY | 7 -> 1 | 503 | A success report, not a failure: ADVISORY. Exit 7 -> 1 (main.rs:171). Not verified whether any exit path returns this code. |
| `ATM_WARNING_SQLITE_HEALTH_DEGRADED` | ADVISORY | 4 -> 1 | 503 | Warning code: ADVISORY, exit 1 like every other ATM_WARNING_*. Old exit 4 from main.rs:159. Keeping it in RUNTIME would claim the daemon is unavailable when the code reports degraded health. |
| `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE` | CONFLICT | 1 -> 3 | 503 -> 400 | Lease conflict: CONFLICT (3/400). |
| `ATM_GRAFT_RECEIVER_NOT_OWNER` | CONFLICT | 1 -> 3 | 503 -> 400 | Another generation owns the lease: CONFLICT (3/400). |
| `ATM_GRAFT_RECEIVER_NOT_REGISTERED` | NOT_FOUND | 1 -> 3 | 503 -> 400 | No lease row exists: NOT_FOUND (3/400). |
| `ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED` | CONFIG | 3 -> 2 | 503 | Catalog: 'Repair the test transport fixture' (error_catalog.rs:75-77), a fixture (configuration) defect: CONFIG, exit 3 -> 2. The constructor at atm-storage/src/error.rs:339 has no non-test caller found by grep. |
| `ATM_HELP_TOPIC_NOT_FOUND` | NOT_FOUND | 3 | 503 -> 400 | Exit already 3. Caller-side rejection; 503 says 'retry later', which is false. Old 503 came from is_validation() not listing it (atm-storage/src/error.rs:102-121). |
| `ATM_HOOK_TIMEOUT` | TIMEOUT | 1 -> 9 | 503 | Deadline expired: TIMEOUT, exit 1 -> 9. HTTP stays 503. Pinned at main.rs:1061; documented exit 1 at docs/atm-error-codes.md:550. |
| `ATM_STORE_QUERY_FAILED` | STORE | 1 -> 5 | 503 | Durable store failure: STORE, exit 5 like the mailbox codes (old default 1). |
| `ATM_TOOL_SENDER_UNREGISTERED` | NOT_FOUND | 1 -> 3 | 503 -> 400 | Sender has no registration: NOT_FOUND (3/400). |
| `ATM_TOOL_SENDER_RESERVED` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |
| `ATM_TOOL_SENDER_UNAUTHORIZED` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |
| `ATM_TOOL_KEY_UNKNOWN` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |
| `ATM_TOOL_KEY_REVOKED` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |
| `ATM_TOOL_NONCE_REPLAY` | CONFLICT | 1 -> 3 | 503 -> 400 | Nonce already consumed: CONFLICT (3/400). |
| `ATM_TOOL_HOST_MISMATCH` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |
| `ATM_TOOL_GENERATION_CONFLICT` | CONFLICT | 1 -> 3 | 503 -> 400 | Stale generation: CONFLICT (3/400). |
| `ATM_TOOL_SIGNATURE_INVALID` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |
| `ATM_TOOL_REQUEST_EXPIRED` | PERMISSION | 1 -> 3 | 503 -> 400 | Authentication or authorization refusal: PERMISSION (3/400). Old values were defaults. |

## Tests that pin a changing value

- `crates/atm/src/main.rs:1061`: `(AtmErrorCode::HookTimeout, 1)` becomes 9.
- `crates/atm/src/main.rs:1428-1434`: TaskAlreadyActive exits 1; becomes 3.
- `crates/atm/src/main.rs:1457-1465`: TemplateRequiredVariableMissing and TemplateVariableResolutionFailed exit 2; become 3.
- No HTTP test pins a changing status. Checked: `message_handler.rs:2481-2509` (hook codes: HookModuleInvalid/CronExprInvalid/HookRefused 400, HookExit/HookTimeout/HookMalformed 503, all unchanged); `message_handler.rs:2166` (ClientDaemonVersionIncompatible 503, unchanged); `message_handler.rs:1988` (DaemonUnavailable 503, unchanged); `message_handler.rs:2206` (overload, route-level). Unverified until the wave-2 quality review: the 503 near `storage_and_nudge_router.rs:6577` (code not determined) and the 400 asserts at `message_handler.rs:1330,1378,1424,1487,1894,1928,1959`, `lib.rs:2209,2276,2656,2689,2726` and `storage_and_nudge_router.rs:6616` were not traced to codes one by one. Every code that is 400 today stays 400 under the table, so none of those asserts can break.
- CLI integration exit asserts (`crates/atm/tests/escalation_cli.rs:22`, `crates/atm/tests/command_error_log.rs:71`) pin 3 for validation codes, which are unchanged. `crates/atm/src/commands/teams.rs:1040` pins 3 for MessageValidationFailed, unchanged.
- Docs, not tests: `docs/atm-error-codes.md:550` documents ATM_HOOK_TIMEOUT exit 1.

## All 154 codes

| # | Variant | Wire code | Class | Exit (old/new) | HTTP (old/new) |
|---|---|---|---|---|---|
| 1 | ConfigHomeUnavailable | `ATM_CONFIG_HOME_UNAVAILABLE` | CONFIG | 2/2 | 503/503 |
| 2 | AtmHomeUnresolved | `ATM_HOME_UNRESOLVED` | CONFIG | 2/2 | 503/503 |
| 3 | ConfigParseFailed | `ATM_CONFIG_PARSE_FAILED` | CONFIG | 2/2 | 503/503 |
| 4 | ConfigRetiredHookMembersKey | `ATM_CONFIG_RETIRED_HOOK_MEMBERS_KEY` | CONFIG | 2/2 | 503/503 |
| 5 | ConfigRetiredLegacyHookKeys | `ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS` | CONFIG | 2/2 | 503/503 |
| 6 | ConfigTeamParseFailed | `ATM_CONFIG_TEAM_PARSE_FAILED` | CONFIG | 2/2 | 503/503 |
| 7 | ConfigTeamMissing | `ATM_CONFIG_TEAM_MISSING` | CONFIG | 2/2 | 503/503 |
| 8 | IdentityUnavailable | `ATM_IDENTITY_UNAVAILABLE` | ARGUMENT | 3/3 | 503/400 |
| 9 | IdentityInvalid | `ATM_IDENTITY_INVALID` | ARGUMENT | 3/3 | 503/400 |
| 10 | IdentityConflict | `ATM_IDENTITY_CONFLICT` | CONFLICT | 3/3 | 503/400 |
| 11 | MemberAlreadyExists | `ATM_MEMBER_ALREADY_EXISTS` | CONFLICT | 3/3 | 503/400 |
| 12 | MemberNotFound | `ATM_MEMBER_NOT_FOUND` | NOT_FOUND | 3/3 | 503/400 |
| 13 | DaemonUnavailable | `ATM_DAEMON_UNAVAILABLE` | RUNTIME | 4/4 | 503/503 |
| 14 | RuntimeRootInvalid | `ATM_RUNTIME_ROOT_INVALID` | RUNTIME | 4/4 | 503/503 |
| 15 | RuntimeBootstrapRefused | `ATM_RUNTIME_BOOTSTRAP_REFUSED` | RUNTIME | 4/4 | 503/503 |
| 16 | SocketOverrideForbidden | `ATM_SOCKET_OVERRIDE_FORBIDDEN` | CONFIG | 4/2 | 503/503 |
| 17 | DaemonMayHaveExecuted | `ATM_DAEMON_MAY_HAVE_EXECUTED` | OUTCOME_UNKNOWN | 4/1 | 503/503 |
| 18 | DaemonLifecycleWedge | `ATM_DAEMON_LIFECYCLE_WEDGE` | RUNTIME | 4/4 | 503/503 |
| 19 | DaemonLaunchGateRejected | `ATM_DAEMON_LAUNCH_GATE_REJECTED` | RUNTIME | 4/4 | 503/503 |
| 20 | DaemonServingStateRejected | `ATM_DAEMON_SERVING_STATE_REJECTED` | RUNTIME | 4/4 | 503/503 |
| 21 | DaemonStaleOwnerRecoveryFailed | `ATM_DAEMON_STALE_OWNER_RECOVERY_FAILED` | RUNTIME | 4/4 | 503/503 |
| 22 | DaemonAutoStartFailed | `ATM_DAEMON_AUTO_START_FAILED` | RUNTIME | 4/4 | 503/503 |
| 23 | DaemonConnectionSaturated | `ATM_DAEMON_CONNECTION_SATURATED` | RUNTIME | 4/4 | 503/503 |
| 24 | BlockingBridgeDeadlineBeforeStart | `ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START` | TIMEOUT | 1/9 | 503/503 |
| 25 | BlockingBridgeDeadlineAfterStart | `ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START` | TIMEOUT | 1/9 | 503/503 |
| 26 | RemoteDeliveryUnconfirmed | `REMOTE_DELIVERY_UNCONFIRMED` | OUTCOME_UNKNOWN | 1/1 | 503/503 |
| 27 | PeerWireModeInvalid | `ATM_PEER_WIRE_MODE_INVALID` | ARGUMENT | 1/3 | 400/400 |
| 28 | PeerWireModeSourceForbidden | `ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN` | ARGUMENT | 1/3 | 400/400 |
| 29 | PeerWirePlaintextAuthenticationRequired | `ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED` | PERMISSION | 1/3 | 400/400 |
| 30 | PeerConfigValidationFailed | `ATM_PEER_CONFIG_VALIDATION_FAILED` | CONFIG | 3/2 | 503/503 |
| 31 | CertificateOperationFailed | `ATM_CERTIFICATE_OPERATION_FAILED` | CONFIG | 3/2 | 503/503 |
| 32 | PeerAuthenticationFailed | `ATM_PEER_AUTHENTICATION_FAILED` | PERMISSION | 1/3 | 503/400 |
| 33 | TransportTimeout | `ATM_TRANSPORT_TIMEOUT` | TIMEOUT | 1/9 | 503/503 |
| 34 | TransportProtocolFailed | `ATM_TRANSPORT_PROTOCOL_FAILED` | DEPENDENCY | 1/1 | 503/503 |
| 35 | BindPreflightFailed | `ATM_BIND_PREFLIGHT_FAILED` | CONFIG | 3/2 | 503/503 |
| 36 | ClientDaemonVersionIncompatible | `ATM_CLIENT_DAEMON_VERSION_INCOMPATIBLE` | RUNTIME | 4/4 | 503/503 |
| 37 | DaemonAdvisorySessionAlreadyRegistered | `ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED` | CONFLICT | 4/3 | 503/400 |
| 38 | DaemonAdvisorySessionNotRegistered | `ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED` | NOT_FOUND | 4/3 | 503/400 |
| 39 | DaemonAdvisorySessionCleanupFailed | `ATM_DAEMON_ADVISORY_SESSION_CLEANUP_FAILED` | RUNTIME | 4/4 | 503/503 |
| 40 | AddressParseFailed | `ATM_ADDRESS_PARSE_FAILED` | ARGUMENT | 3/3 | 503/400 |
| 41 | TeamUnavailable | `ATM_TEAM_UNAVAILABLE` | ARGUMENT | 3/3 | 503/400 |
| 42 | TeamInvalid | `ATM_TEAM_INVALID` | ARGUMENT | 3/3 | 503/400 |
| 43 | TeamNotFound | `ATM_TEAM_NOT_FOUND` | NOT_FOUND | 3/3 | 503/400 |
| 44 | AgentNotFound | `ATM_AGENT_NOT_FOUND` | NOT_FOUND | 3/3 | 503/400 |
| 45 | MailboxReadFailed | `ATM_MAILBOX_READ_FAILED` | STORE | 5/5 | 503/503 |
| 46 | MailboxWriteFailed | `ATM_MAILBOX_WRITE_FAILED` | STORE | 5/5 | 503/503 |
| 47 | MailboxLockFailed | `ATM_MAILBOX_LOCK_FAILED` | STORE | 5/5 | 503/503 |
| 48 | MailboxLockReadOnlyFilesystem | `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM` | STORE | 5/5 | 503/503 |
| 49 | MailboxLockTimeout | `ATM_MAILBOX_LOCK_TIMEOUT` | TIMEOUT | 5/9 | 503/503 |
| 50 | InternalError | `ATM_INTERNAL_ERROR` | INTERNAL | 1/1 | 503/503 |
| 51 | MessageValidationFailed | `ATM_MESSAGE_VALIDATION_FAILED` | ARGUMENT | 3/3 | 400/400 |
| 52 | TaskNotFound | `ATM_TASK_NOT_FOUND` | NOT_FOUND | 3/3 | 400/400 |
| 53 | TaskAlreadyActive | `ATM_TASK_ALREADY_ACTIVE` | CONFLICT | 1/3 | 400/400 |
| 54 | TaskAlreadyClosed | `ATM_TASK_ALREADY_CLOSED` | CONFLICT | 3/3 | 400/400 |
| 55 | TaskNotCounterparty | `ATM_TASK_NOT_COUNTERPARTY` | PERMISSION | 3/3 | 400/400 |
| 56 | TaskStaleCounterparty | `ATM_TASK_STALE_COUNTERPARTY` | CONFLICT | 3/3 | 400/400 |
| 57 | TaskMoveInvalid | `ATM_TASK_MOVE_INVALID` | ARGUMENT | 3/3 | 400/400 |
| 58 | TaskMaxActiveReached | `ATM_TASK_MAX_ACTIVE_REACHED` | CONFLICT | 3/3 | 400/400 |
| 59 | SearchLocalOnly | `ATM_SEARCH_LOCAL_ONLY` | ARGUMENT | 1/3 | 503/400 |
| 60 | LocalHttpCapabilityInvalid | `ATM_LOCAL_HTTP_CAPABILITY_INVALID` | PERMISSION | 1/3 | 400/400 |
| 61 | LocalHttpEndpointSchemaUnsupported | `ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED` | RUNTIME | 1/4 | 503/503 |
| 62 | LocalHttpEndpointMissing | `ATM_LOCAL_HTTP_ENDPOINT_MISSING` | RUNTIME | 1/4 | 503/503 |
| 63 | LocalHttpEndpointNonLoopback | `ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK` | PERMISSION | 1/3 | 400/400 |
| 64 | LocalHttpRuntimeDirectoryMissing | `ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING` | RUNTIME | 1/4 | 503/503 |
| 65 | LocalHttpCapabilityRevoked | `ATM_LOCAL_HTTP_CAPABILITY_REVOKED` | PERMISSION | 1/3 | 503/400 |
| 66 | MessageIdConflict | `ATM_MESSAGE_ID_CONFLICT` | CONFLICT | 3/3 | 503/400 |
| 67 | SelfAddressedSendInvalid | `ATM_SELF_ADDRESSED_SEND_INVALID` | ARGUMENT | 3/3 | 503/400 |
| 68 | EmptyNudgeTemplateBody | `ATM_NUDGE_TEMPLATE_BODY_EMPTY` | ARGUMENT | 3/3 | 503/400 |
| 69 | CallerContextRequestInvalid | `ATM_CALLER_CONTEXT_REQUEST_INVALID` | ARGUMENT | 3/3 | 503/400 |
| 70 | TemplateContentNotUtf8 | `TEMPLATE_CONTENT_NOT_UTF8` | CONFIG | 1/2 | 503/503 |
| 71 | DecomposedTemplateIncludeForbidden | `DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN` | CONFIG | 1/2 | 503/503 |
| 72 | TemplateLoadFailed | `TEMPLATE_LOAD_FAILED` | CONFIG | 2/2 | 503/503 |
| 73 | TemplateHashApiFailed | `TEMPLATE_HASH_API_FAILED` | INTERNAL | 1/1 | 503/503 |
| 74 | TemplateInspectionParseFailed | `TEMPLATE_INSPECTION_PARSE_FAILED` | CONFIG | 1/2 | 503/503 |
| 75 | TemplateRequiredVariableMissing | `TEMPLATE_REQUIRED_VARIABLE_MISSING` | ARGUMENT | 2/3 | 503/400 |
| 76 | TemplateVariableResolutionFailed | `TEMPLATE_VARIABLE_RESOLUTION_FAILED` | ARGUMENT | 2/3 | 503/400 |
| 77 | TemplateRenderVerificationFailed | `TEMPLATE_RENDER_VERIFICATION_FAILED` | CONFIG | 2/2 | 503/503 |
| 78 | TemplateIncludeUnresolved | `TEMPLATE_INCLUDE_UNRESOLVED` | CONFIG | 2/2 | 503/503 |
| 79 | TemplateClassificationInvalid | `TEMPLATE_CLASSIFICATION_INVALID` | CONFIG | 1/2 | 503/503 |
| 80 | TemplateWorkflowInvalid | `TEMPLATE_WORKFLOW_INVALID` | CONFIG | 1/2 | 503/503 |
| 81 | TemplateWorkflowValueInvalid | `TEMPLATE_WORKFLOW_VALUE_INVALID` | CONFIG | 1/2 | 503/503 |
| 82 | TemplateTagReserved | `TEMPLATE_TAG_RESERVED` | CONFIG | 1/2 | 503/503 |
| 83 | WorkflowQueryInvalid | `ATM_WORKFLOW_QUERY_INVALID` | ARGUMENT | 1/3 | 503/400 |
| 84 | WorkflowTelemetryConfigInvalid | `ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID` | CONFIG | 1/2 | 503/503 |
| 85 | TelemetryExportConfigInvalid | `ATM_TELEMETRY_EXPORT_CONFIG_INVALID` | CONFIG | 1/2 | 503/503 |
| 86 | WorkflowTelemetryDropped | `ATM_WORKFLOW_TELEMETRY_DROPPED` | ADVISORY | 1/1 | 503/503 |
| 87 | SerializationFailed | `ATM_SERIALIZATION_FAILED` | SERIALIZATION | 8/8 | 503/503 |
| 88 | FilePolicyRejected | `ATM_FILE_POLICY_REJECTED` | FILE_REFERENCE | 6/6 | 503/503 |
| 89 | FileReferenceRewriteFailed | `ATM_FILE_REFERENCE_REWRITE_FAILED` | FILE_REFERENCE | 6/6 | 503/503 |
| 90 | WaitTimeout | `ATM_WAIT_TIMEOUT` | TIMEOUT | 9/9 | 503/503 |
| 91 | AckInvalidState | `ATM_ACK_INVALID_STATE` | CONFLICT | 3/3 | 503/400 |
| 92 | ClearInvalidState | `ATM_CLEAR_INVALID_STATE` | CONFLICT | 3/3 | 503/400 |
| 93 | ObservabilityEmitFailed | `ATM_OBSERVABILITY_EMIT_FAILED` | OBSERVABILITY | 7/7 | 503/503 |
| 94 | ObservabilityQueryFailed | `ATM_OBSERVABILITY_QUERY_FAILED` | OBSERVABILITY | 7/7 | 503/503 |
| 95 | ObservabilityFollowFailed | `ATM_OBSERVABILITY_FOLLOW_FAILED` | OBSERVABILITY | 7/7 | 503/503 |
| 96 | ObservabilityHealthFailed | `ATM_OBSERVABILITY_HEALTH_FAILED` | OBSERVABILITY | 7/7 | 503/503 |
| 97 | ObservabilityBootstrapFailed | `ATM_OBSERVABILITY_BOOTSTRAP_FAILED` | OBSERVABILITY | 7/7 | 503/503 |
| 98 | ObservabilityHealthOk | `ATM_OBSERVABILITY_HEALTH_OK` | ADVISORY | 7/1 | 503/503 |
| 99 | RetainedDiagnosticsHealthOk | `ATM_RETAINED_DIAGNOSTICS_HEALTH_OK` | ADVISORY | 1/1 | 503/503 |
| 100 | WarningInvalidTeamMemberSkipped | `ATM_WARNING_INVALID_TEAM_MEMBER_SKIPPED` | ADVISORY | 1/1 | 503/503 |
| 101 | WarningMailboxRecordSkipped | `ATM_WARNING_MAILBOX_RECORD_SKIPPED` | ADVISORY | 1/1 | 503/503 |
| 102 | WarningMalformedAtmFieldIgnored | `ATM_WARNING_MALFORMED_ATM_FIELD_IGNORED` | ADVISORY | 1/1 | 503/503 |
| 103 | WarningObservabilityHealthDegraded | `ATM_WARNING_OBSERVABILITY_HEALTH_DEGRADED` | ADVISORY | 1/1 | 503/503 |
| 104 | WarningRetainedDiagnosticsDegraded | `ATM_WARNING_RETAINED_DIAGNOSTICS_DEGRADED` | ADVISORY | 1/1 | 503/503 |
| 105 | WarningSqliteHealthDegraded | `ATM_WARNING_SQLITE_HEALTH_DEGRADED` | ADVISORY | 4/1 | 503/503 |
| 106 | WarningOriginInboxEntrySkipped | `ATM_WARNING_ORIGIN_INBOX_ENTRY_SKIPPED` | ADVISORY | 1/1 | 503/503 |
| 107 | WarningMissingTeamConfigFallback | `ATM_WARNING_MISSING_TEAM_CONFIG_FALLBACK` | ADVISORY | 1/1 | 503/503 |
| 108 | WarningSendAlertStateDegraded | `ATM_WARNING_SEND_ALERT_STATE_DEGRADED` | ADVISORY | 1/1 | 503/503 |
| 109 | WarningIdentityDrift | `ATM_WARNING_IDENTITY_DRIFT` | ADVISORY | 1/1 | 503/503 |
| 110 | WarningRosterDrift | `ATM_WARNING_ROSTER_DRIFT` | ADVISORY | 1/1 | 503/503 |
| 111 | WarningHerdrUnnamedAgentTarget | `ATM_WARNING_HERDR_UNNAMED_AGENT_TARGET` | ADVISORY | 1/1 | 503/503 |
| 112 | WarningBaselineMemberMissing | `ATM_WARNING_BASELINE_MEMBER_MISSING` | ADVISORY | 1/1 | 503/503 |
| 113 | WarningRestoreInProgress | `ATM_WARNING_RESTORE_IN_PROGRESS` | ADVISORY | 1/1 | 503/503 |
| 114 | WarningStaleMailboxLock | `ATM_WARNING_STALE_MAILBOX_LOCK` | ADVISORY | 1/1 | 503/503 |
| 115 | WarningHookSkipped | `ATM_WARNING_HOOK_SKIPPED` | ADVISORY | 1/1 | 503/503 |
| 116 | WarningHookExecutionFailed | `ATM_WARNING_HOOK_EXECUTION_FAILED` | ADVISORY | 1/1 | 503/503 |
| 117 | RosterNoLead | `ATM_ROSTER_NO_LEAD` | ADVISORY | 1/1 | 503/503 |
| 118 | RosterMultipleLeads | `ATM_ROSTER_MULTIPLE_LEADS` | ADVISORY | 1/1 | 503/503 |
| 119 | RosterReservedName | `ATM_ROSTER_RESERVED_NAME` | ADVISORY | 1/1 | 503/503 |
| 120 | TaskStalled | `ATM_TASK_STALLED` | ADVISORY | 1/1 | 503/503 |
| 121 | MemberBlocked | `ATM_MEMBER_BLOCKED` | ADVISORY | 1/1 | 503/503 |
| 122 | RosterMixedLocalBackend | `ATM_ROSTER_MIXED_LOCAL_BACKEND` | ADVISORY | 1/1 | 503/503 |
| 123 | HerdrAgentNotVisible | `ATM_HERDR_AGENT_NOT_VISIBLE` | ADVISORY | 1/1 | 503/503 |
| 124 | PostSendPaneMissing | `ATM_POST_SEND_PANE_MISSING` | DEPENDENCY | 1/1 | 503/503 |
| 125 | PostSendTmuxSendFailed | `ATM_POST_SEND_TMUX_SEND_FAILED` | DEPENDENCY | 1/1 | 503/503 |
| 126 | PostSendHerdrPromptFailed | `ATM_POST_SEND_HERDR_PROMPT_FAILED` | DEPENDENCY | 1/1 | 503/503 |
| 127 | HerdrPromptFailed | `ATM_HERDR_PROMPT_FAILED` | DEPENDENCY | 1/1 | 503/503 |
| 128 | HerdrUnavailable | `ATM_HERDR_UNAVAILABLE` | DEPENDENCY | 1/1 | 503/503 |
| 129 | PostSendGraftUnavailable | `ATM_POST_SEND_GRAFT_UNAVAILABLE` | DEPENDENCY | 1/1 | 503/503 |
| 130 | GraftReceiverAlreadyActive | `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE` | CONFLICT | 1/3 | 503/400 |
| 131 | GraftReceiverNotOwner | `ATM_GRAFT_RECEIVER_NOT_OWNER` | CONFLICT | 1/3 | 503/400 |
| 132 | GraftReceiverNotRegistered | `ATM_GRAFT_RECEIVER_NOT_REGISTERED` | NOT_FOUND | 1/3 | 503/400 |
| 133 | PostSendAdvisoryDeliveryFailed | `ATM_POST_SEND_ADVISORY_DELIVERY_FAILED` | DEPENDENCY | 1/1 | 503/503 |
| 134 | TestFakeTransportInjectionFailed | `ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED` | CONFIG | 3/2 | 503/503 |
| 135 | HelpTopicNotFound | `ATM_HELP_TOPIC_NOT_FOUND` | NOT_FOUND | 3/3 | 503/400 |
| 136 | HookModuleInvalid | `ATM_HOOK_MODULE_INVALID` | ARGUMENT | 3/3 | 400/400 |
| 137 | CronExprInvalid | `ATM_CRON_EXPR_INVALID` | ARGUMENT | 3/3 | 400/400 |
| 138 | CronTriggerDelayInvalid | `ATM_CRON_TRIGGER_DELAY_INVALID` | ARGUMENT | 3/3 | 400/400 |
| 139 | HookRefused | `ATM_HOOK_REFUSED` | PERMISSION | 3/3 | 400/400 |
| 140 | HookExit | `ATM_HOOK_EXIT` | DEPENDENCY | 1/1 | 503/503 |
| 141 | HookTimeout | `ATM_HOOK_TIMEOUT` | TIMEOUT | 1/9 | 503/503 |
| 142 | HookMalformed | `ATM_HOOK_MALFORMED` | DEPENDENCY | 1/1 | 503/503 |
| 143 | StoreQueryFailed | `ATM_STORE_QUERY_FAILED` | STORE | 1/5 | 503/503 |
| 144 | ToolSenderUnregistered | `ATM_TOOL_SENDER_UNREGISTERED` | NOT_FOUND | 1/3 | 503/400 |
| 145 | ToolSenderReserved | `ATM_TOOL_SENDER_RESERVED` | PERMISSION | 1/3 | 503/400 |
| 146 | ToolSenderUnauthorized | `ATM_TOOL_SENDER_UNAUTHORIZED` | PERMISSION | 1/3 | 503/400 |
| 147 | ToolKeyUnknown | `ATM_TOOL_KEY_UNKNOWN` | PERMISSION | 1/3 | 503/400 |
| 148 | ToolKeyRevoked | `ATM_TOOL_KEY_REVOKED` | PERMISSION | 1/3 | 503/400 |
| 149 | ToolNonceReplay | `ATM_TOOL_NONCE_REPLAY` | CONFLICT | 1/3 | 503/400 |
| 150 | ToolHostMismatch | `ATM_TOOL_HOST_MISMATCH` | PERMISSION | 1/3 | 503/400 |
| 151 | ToolGenerationConflict | `ATM_TOOL_GENERATION_CONFLICT` | CONFLICT | 1/3 | 503/400 |
| 152 | ToolSignatureInvalid | `ATM_TOOL_SIGNATURE_INVALID` | PERMISSION | 1/3 | 503/400 |
| 153 | ToolRequestExpired | `ATM_TOOL_REQUEST_EXPIRED` | PERMISSION | 1/3 | 503/400 |
| 154 | ToolCommitUncertain | `ATM_TOOL_COMMIT_UNCERTAIN` | OUTCOME_UNKNOWN | 1/1 | 503/503 |
