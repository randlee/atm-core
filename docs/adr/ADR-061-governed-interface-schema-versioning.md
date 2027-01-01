# ADR-061 — Governed Interface Schema Versioning And Breaking-Change Approval

| Field | Value |
| --- | --- |
| ID | ADR-061 |
| Status | Accepted (Rand, 2026-09-05) |
| Scope | The three managed interfaces: HTTP/peer API, Herdr IPC, SQLite storage schema |
| Relates to | ADR-036, ADR-057, ADR-060, `docs/atm-daemon/http-api.md`, `docs/atm-rusqlite/requirements.md`, phase-ay plan, GitHub issue #1217 (discussion record only) |

## Context

`HTTP_API_VERSION` was set to `1.0.0` on 2026-07-24 and never bumped while
the wire gained new request variants and optional fields. Nothing in the
process required a bump, nothing required approval for a breaking change,
and nothing checked shipped wire changes against the approved plan. The
Herdr IPC adapter (`crates/atm-herdr`) has no version constant at all and
reports any mismatch as a bare protocol-mismatch error. The SQLite schema is
migrated by idempotent additive DDL in
`crates/atm-storage-rusqlite/src/shared_db.rs` with pre-migration unit
tests, but has no declared version and no rule for what a breaking change is.

Rand's rulings (2026-09-05): the interfaces are semver versioned; adding an
optional parameter is a minor bump; breaking changes need explicit recorded
approval; breaking changes that force every host to upgrade in lockstep are
unacceptable; new capability must be expressed as optional arguments
wherever possible; there is no 2.0, the HTTP wire as of v1.4.13 / 1.5.1 is
defined as `1.1.0` before AY.15; Herdr drifts outside our control and every Herdr
release at or above `HERDR_MINIMUM_VERSION` must stay supported; the SQLite
schema gets the same scrutiny; "all should be managed by the same
gates/rules"; "all have the potential to cause breaking changes on
computers or between computers or between applications".

## Decision

### D1. Three governed interfaces, one rule set

Each interface can break something different: the SQLite schema breaks a
computer against its own earlier binary, the HTTP/peer API breaks hosts
against each other, and the Herdr IPC breaks applications against each
other. They are governed identically because the failure is the same kind:
a consumer that worked yesterday stops working without anyone having
approved that.

| Interface | Version constant | Source of truth | Consumer that must keep working |
| --- | --- | --- | --- |
| HTTP/peer API | `HTTP_API_VERSION` (semver), `CLI_SCHEMA_VERSION` (local envelope) in `crates/atm-core/src/protocol.rs` | Rust serde types (`RequestEnvelope`, `ResponseEnvelope`, `WriteRequest`); `openapi.yaml` is derived documentation | Every deployed daemon and CLI speaking the same major |
| Herdr IPC | `HERDR_MINIMUM_VERSION` (Herdr release semver from `ping.version`; Herdr `PROTOCOL_VERSION` recorded per release as a secondary fact) in `crates/atm-herdr` | Herdr's published wire, outside our control | Every Herdr release `>= HERDR_MINIMUM_VERSION`, simultaneously, from one daemon build |
| SQLite storage schema | `STORAGE_SCHEMA_VERSION` (semver) declared by `atm-storage-rusqlite` and persisted in the database | `DB_MIGRATIONS` and the `ensure_*` migration functions | The previous supported release binary opening the same database (daemon-switch rollback) |

`HERDR_MINIMUM_VERSION` is `0.8.0` today (`crates/atm-herdr/src/lib.rs`),
set by Rand on 2026-09-05 from the M5 agents' drift review of Herdr
v0.8.0..v0.8.2. The phase-ay plan lands the runtime checks around it (AY.1,
AY.3). `STORAGE_SCHEMA_VERSION` is `2.1.0` in
`crates/atm-storage-rusqlite/src/schema_version.rs`, persisted in
`atm_storage_schema_version` after the registered schema migrations.

### D2. Classification

- **Minor (additive):** a new optional field, argument, request variant,
  route, table, column with a default, or index. Older consumers must keep
  working unchanged: receivers default omitted fields and ignore unknown
  fields; an older binary opening a newer database must still be able to
  read and write the rows it understands.
- **Major (breaking):** removing or renaming a field, variant, route, table,
  or column; changing a type, constraint, status, or meaning; tightening
  validation an older peer would fail; raising `HERDR_MINIMUM_VERSION`;
  any storage change the previous supported release binary cannot operate
  against.
- **Patch:** documentation or test-only change with no wire or DDL effect.

### D3. Approval gate

- A minor change requires the matching version bump in the same change set,
  updated documentation (`openapi.yaml` and surface baseline; the storage
  schema document; the Herdr version matrix) and a test proving the older
  consumer still works.
- Phase BB.1 evidence: `frozen_1_7_event_shape_decodes_1_8_payload_with_task_transition`
  proves that the previous `PostSendHookEvent` field set ignores the additive
  1.8 field, while the same fixture reaches the unchanged Python callback path.
- A major change requires Rand's explicit, recorded approval and sign-off
  before plan approval, cited by message id, issue comment, or ADR, and
  cited again at phase end. It must ship with a co-existence window: the new
  build still serves the previous major (or negotiates down) for the
  duration Rand approves. No change may require every host to upgrade
  together.
- Design rule: before proposing a major change, the author must show why the
  capability cannot be expressed additively.

### D4. Enforcement

- `schema-reviewer` (`.claude/agents/schema-reviewer.md`) is a mandatory
  reviewer in every `quality-mgr` plan review and every phase-ending review.
  It classifies every change to the three interfaces, verifies the bump,
  documentation and tests, and at phase end diffs shipped changes against
  the approved plan. Unapproved major changes and unapproved drift are
  Blocking.
- Every interface change is documented and tested the same way SQLite
  migrations already are: a pre-change fixture, the change, and a test that
  the older consumer still works.

### D5. HTTP API version record

- **2027-01-01 — Phase BY session and harness identity:** `HTTP_API_VERSION`
  moves from `1.18.0` to `1.19.0`. `POST /v1/atm/session/register` and the
  local session-resolution route are added. Registration carries a typed
  harness report and returns `stored` and `duplicate`; heartbeat gains optional
  `report` and `observed_pid`; send gains optional `unregistered_session_id`.
  The error body remains `{code,message}`. New stable codes are
  `ATM_SESSION_REGISTER_LOCAL_ONLY`, `ATM_SESSION_REGISTER_INVALID_ARGUMENT`,
  `ATM_CLAUDE_SOCKET_UNAVAILABLE`, `ATM_CLAUDE_SOCKET_WRITE_FAILED`,
  `ATM_CLAUDE_PID_NOT_ALIVE`, `ATM_CLAUDE_SOCKET_UNSUPPORTED_PLATFORM`,
  `ATM_CODEX_STALE_SESSION`, `ATM_CODEX_BINARY_NOT_FOUND`,
  `ATM_CODEX_THREAD_ID_INVALID`, `ATM_UNREGISTERED_RECIPIENT_FORBIDDEN`,
  `ATM_UNREGISTERED_LIMIT_REACHED`, `ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT`,
  `ATM_WARNING_CODEX_BINARY_NOT_FOUND`, and `ATM_WARNING_HERDR_MISMATCH`.
  There is no caller-mismatch registration code. A 1.18 error consumer maps
  unknown new codes to `UnknownAtmErrorCode`;
  `session_registration_route_and_previous_consumer_wire_are_compatible`
  exercises frozen 1.18 queue request/response JSON after the route addition.

  Rand approved the heartbeat compatibility break (2027-01-01, finding
  `atm-phase-by.20`): a 1.18 client's `pid` and session fields remain accepted
  on the wire but no longer establish the member's harness identity. The old
  CLI's own pid is not stored or used. From 1.19.0 the CLI reports the first
  ancestor named `claude`, `claude.exe` or `codex` as optional `observed_pid`;
  the hook passes its parent through hidden `--ancestry-from`. Missing ancestry
  is not an error. Members and doctor show confirmed, unconfirmed or mismatch
  against the registered harness pid; that observation does not affect
  admission, routing or liveness. A 1.18 observation is not rejected for a
  mismatch (ADR-071).

- **2026-10-22 — HTTP compatibility peer doctor:** `HTTP_API_VERSION`
  moves from `1.15.0` to `1.16.0`. `DoctorQuery` gains optional
  `peer_http_api_version` and `peer_wire_security` for authenticated peer
  ingress. Omitted values default to the receiver's established connector
  mode; an authenticated peer doctor rejects a HTTP-major or mode mismatch
  before dispatch. This is an additive minor change: older same-major peer
  doctor callers omit the fields and keep communicating unchanged.

- **2026-10-22 — HTTP compatibility peer security:** `HTTP_API_VERSION`
  moves from `1.14.0` to `1.15.0`. Cross-host `WriteRequest` gains optional
  `peer_wire_security`; omitted values default to the receiver's established
  connector mode, while peer ingress rejects a mode mismatch before dispatch.
  This is an additive minor change: existing mTLS and explicit plaintext-test
  peers omit the field and keep communicating unchanged.

- **2026-10-20 — Phase BK.8 task active limit rejection:** `HTTP_API_VERSION`
  moves from `1.13.0` to `1.14.0`. The stable error-code surface gains
  `ATM_TASK_MAX_ACTIVE_REACHED` for a task start rejected at the member's
  configured active-task limit. Under the previous one-active-task limit, this
  over-limit start returned `ATM_TASK_MOVE_INVALID`; it now returns
  `ATM_TASK_MAX_ACTIVE_REACHED`. The change stays within the same rejection
  family and exit code 3, so the additive-minor classification covers this
  changed code as well as the new stable code. A previous consumer identifies
  `ATM_TASK_MAX_ACTIVE_REACHED` as unknown through `UnknownAtmErrorCode`; the
  response envelope shape is unchanged.

- **2026-10-19 — Phase BK.7 hook filter and hook/cron routes:** `HTTP_API_VERSION`
  moves from `1.12.0` to `1.13.0`. 1.12.0 → 1.13.0 (phase bk): six routes, seven responses, `DoctorReport.hooks`, six error codes; a 1.12 consumer ignores `hooks`, and its `AtmErrorCode::from_str` returns `UnknownAtmErrorCode` for the six codes. The additive surface is six POST routes
  (`/v1/atm/hooks/register`, `/hooks/disable`, `/hooks/list`, `/cron/start`,
  `/cron/end`, `/cron/list`), their request and response schemas, the
  `X-ATM-Hook-Actions` response header on a task-command write that a task hook
  answered through its actions, the `hooks` array on `DoctorReport`, and six
  error codes (`ATM_HOOK_MODULE_INVALID`, `ATM_CRON_EXPR_INVALID`,
  `ATM_HOOK_REFUSED`, `ATM_HOOK_EXIT`, `ATM_HOOK_TIMEOUT`,
  `ATM_HOOK_MALFORMED`). The version check does not fence a pre-1.13 caller
  off: the compatibility preflight compares only the HTTP API major, which is
  unchanged, so a 1.12 CLI connects to a 1.13 daemon. Its codec rejects the new
  routes' request variants, but a task write that a registered task hook
  answers can return the `HookActions` body `{"dispatched": n}`, which the
  write decoder rejects with `MessageValidationFailed`, or `ATM_HOOK_REFUSED`,
  which `from_str` maps to `UnknownAtmErrorCode`. The first is pinned by
  `pre_1_13_write_decode_fails_typed_on_a_hook_actions_body`
  (`crates/atm-core/src/api.rs`). This is a minor, backward-compatible bump;
  the OpenAPI baseline records it as one reviewed `openapi/version` change.
- **2026-10-13 — Phase E4E template variable resolution:** `HTTP_API_VERSION`
  moves from `1.11.0` to `1.12.0`. The new additive
  `TEMPLATE_VARIABLE_RESOLUTION_FAILED` code identifies template-variable
  failures that had no prior stable code. A missing required variable retains
  its established `TEMPLATE_REQUIRED_VARIABLE_MISSING` code, so a frozen
  1.11 consumer continues to decode the rejection. This is a minor,
  backward-compatible bump.
- **2026-10-07 — Phase BD.1 task telemetry health:** `HTTP_API_VERSION`
  moves from `1.10.0` to `1.11.0`. `AtmObservabilityHealth` gains the additive
  optional `export` projection. It defaults to `None` when omitted, so a
  pinned pre-1.11 `DoctorReport` payload still decodes; a current payload with
  export health round-trips without loss. Its state, protocol and failure
  enums are closed: an unknown value is a typed decode error, never a panic
  or a silent `healthy`. This is a minor, backward-compatible bump. The
  failure enum originally carried a `rejected` value that no code path ever
  produced; it was removed before any release shipped `1.11.0` (develop and
  main still report `1.9.0`/no export health), so no released consumer saw
  it and no further bump or major-version approval applies.
- **2026-09-26 — issue #1599 (`atm task history`):** `HTTP_API_VERSION`
  moves from `1.9.0` to `1.10.0`. `TaskLedgerQuery` gains the additive
  `History { member, limit }` request variant, dispatched through the same
  `/messages` list endpoint `Tasks`/`Events` already use; no new route or
  response DTO shape. `pinned_1_10_0_history_query_fixture_decodes`
  (`crates/atm-core/src/list.rs`) is the D3 previous-consumer proof: a
  literal pinned 1.10.0 wire fixture, not one generated from the current
  type, still decodes into `TaskLedgerQuery`. This is a minor,
  backward-compatible bump.
- **2026-09-13 — BB.7 documentation correction (BB7-OPENAPI-001):** The
  OpenAPI documentation now describes the bare `ListOutcome` body returned by
  `GET /messages` and the bare `ReadOutcome` body returned by
  `POST /messages/inspect` and `POST /messages/read`. The HTTP API version is
  unchanged because wire bytes and `HTTP_API_VERSION` are unchanged; this is
  a patch-level documentation correction. PR: BB7-FIX-OPENAPI-1789276000.
- **2026-09-12 — Phase BB.6:** `HTTP_API_VERSION` moves from `1.8.0` to
  `1.9.0`. The task-events list response gains the additive `handoffs`
  collection; it defaults to empty when omitted, and older consumers ignore
  it. `task_events_decodes_response_without_handoffs_field` proves the new
  consumer reads the previous response, while
  `frozen_1_8_task_events_response_decodes_1_9_payload_with_handoffs` is the
  D3 previous-consumer proof that a frozen 1.8 response projection reads the
  1.9 payload. This is a minor, backward-compatible bump.
- **2026-09-12 — Phase BB.1:** `HTTP_API_VERSION` moves from `1.7.0` to
  `1.8.0`. `PostSendHookEvent` gains additive optional `task_transition`
  metadata; omitted values default to `None`, older consumers ignore the
  field, both graft receivers decode it without changing the Python callback
  shape, and the stable error-code surface gains additive
  `ATM_TASK_ALREADY_ACTIVE`. This is a minor, backward-compatible bump.
- **2026-09-12 — Phase BA closure review:** `HTTP_API_VERSION` moves from
  `1.6.0` to `1.7.0`. Task-operation rejections gain additive, stable error
  codes for not-found, already-closed, third-party, stale-counterparty, and
  invalid-move families. Existing error detail text and envelope shapes are
  unchanged. This is a minor, backward-compatible bump.
- **2026-09-12 — Phase BA.4:** `HTTP_API_VERSION` moves from `1.5.0` to
  `1.6.0`. `RequestEnvelope::TaskMove` and `ResponseEnvelope::TaskMove` add
  the authenticated-local `/v1/atm/tasks/move` operation. Peer ingress rejects
  the operation before the writer lane. The 1.6.0 client gates this command on
  the daemon's advertised version, while all 1.5.0 fixtures remain readable.
  This is a minor, backward-compatible bump.
- **2026-09-11 — Phase BA.2:** `HTTP_API_VERSION` moves from `1.4.0` to
  `1.5.0`. `WriteRequest` adds optional `task_op` and `placement`; task-row
  projections add optional `close_outcome` and `position`. The legacy
  `task_complete` carrier remains decode-only, omitted placement defaults to
  end of queue, and pre-1.5.0 task-row fixtures remain readable. This is a
  minor, backward-compatible bump.
- **2026-09-09 — issue #1378 canonical agent state:** `HTTP_API_VERSION` moves
  from `1.3.0` to `1.4.0`. The runtime-status member projection adds
  `revision`, `availability`, `last_observation_attempt_by`,
  `last_observation_attempt_at`, `last_observed_by`, and `last_observed_at`.
  Receivers default every added field when it is omitted, and older consumers
  may ignore the additive fields. The retained pre-1.4 payload test proves the
  same-major compatibility path. This is a minor, backward-compatible bump.
- **2026-09-09 — DOCTOR-HERDR-TARGET-R1:** `HTTP_API_VERSION` moves from
  `1.2.0` to `1.3.0`. The optional `findings` collection on each Herdr endpoint
  observation carries target-resolution and named-session diagnostics. Empty
  collections are omitted, so older payloads remain readable and older
  consumers may ignore the additive field. This is a minor, backward-compatible
  bump.
- **2026-09-07 — AY.15:** `HTTP_API_VERSION` moves from `1.1.0` to `1.2.0`.
  The additive doctor-presence field `herdr_agent` reports the durable
  effective Herdr identity. It is optional when deserializing and omitted
  when absent, so 1.2.0 readers accept 1.1.0 payloads and older readers may
  ignore the new field. This is therefore a minor, backward-compatible bump.

### D6. Storage-schema approval record

- **2027-01-01 — Phase BY App session binding:** storage schema moves from
  `3.0.0` to `3.1.0`, additively adding nullable
  `team_roster.harness_session_json TEXT`. It persists only the typed App
  `{harness, session_id}` binding; socket path, pid and live status remain in
  memory. `save_roster` preserves the binding and restore clears it. The frozen
  3.0 DDL previous-consumer proof is
  `frozen_3_0_roster_consumer_reads_and_writes_after_registration_upgrade`.
  A daemon restart leaves live identity unknown until a hook confirms it.

SQLite 2.3.0 additively installs `cron_delivery_intent.retry_cause` on older
databases. Legacy unknown deliveries remain reconciliation work; the frozen
pre-retry-cause table and old-shape SQL writes are exercised by
`legacy_delivery_table_upgrades_and_cron_transitions_work_after_reopen`.
Rand approved the transition timestamp meaning change for 1.7.1 on 2026-12-04
(ATM message `01M91PR67F9VGF1WM2G048VH8D`): `transition_at` is an ordering
timestamp and may be nudged forward on ties or backward clock movement;
`last_run_at` retains observed time. The table and unique key are unchanged.
Coexistence plan (ATM `01M91PTK66D3M0H95BZ0VNPSC1`): before publishing
1.7.1, create a tie on the prerelease, switch back to 1.7.0, run a cron tick
and `cron list`, and record the result on PR #2638. Do not publish if the
older binary misbehaves. The 1.7.0 code does not read this field as observed
time. This check does not prove every possible clock rollback.

- **2026-10-23 — Phase BK.10 signed tool-sender persistence:** additive
  `tool_sender_install_receipt` and `tool_sender_runtime_binding` tables retain
  exact operation receipts beside the existing nonce ledger. `CREATE TABLE IF
  NOT EXISTS` keeps migration repeatable, and a pre-BK.10 binary ignores the
  additional tables. Existing registration and historical mail rows are not
  rewritten or deleted. Installer and runtime signatures use Ed25519 over the
  ADR-066 canonical frames; this records completion of that algorithm choice
  without changing the storage-neutral `atm-storage` contract.

- **2026-10-18 — Phase bk (approved):** Fenix, as Phase bk lead, approved
  this additive schema change on PR #1877 (`docs/plans/phase-bk/design.md`
  §4, ADR-068 D5, ADR-069 D1). `hook_registration` (primary key
  `(team, phase, hook)`) and `cron_schedule` (`id` plus
  `UNIQUE (team, phase, name)`) are additive SQLite MINOR schema objects:
  created idempotently from `ensure_schema`, no foreign key, ignored by a
  pre-bk binary. The D3 previous-consumer proof is sprint bk-6's
  `crates/atm-storage-rusqlite/tests/hook_schema.rs::pre_bk_ddl_set_reads_and_writes_after_hook_tables_created`
  test: the frozen pre-bk `DB_MIGRATIONS` statements still read and write
  after both tables exist. Sprint bk-1 owns the store traits, not this
  SQLite schema proof. No
  `STORAGE_SCHEMA_VERSION` is added, for the reason given under Phase BB.1.
- **2026-10-23 — Phase BK storage-version record:** Following the approved
  Phase BA SQLite MAJOR schema change, the installed additive hook, cron,
  sender registry, nonce ledger, and delivery-intent tables are recorded as
  storage schema `2.1.0`. `atm-storage-rusqlite` persists the version after
  schema ensures complete. The deterministic pre-BK consumer proof is
  `crates/atm-storage-rusqlite/tests/hook_schema.rs::pre_bk_ddl_set_reads_and_writes_after_hook_tables_created`.
  It verifies the five additive tables and recorded version, then replays the
  frozen pre-BK DDL and confirms the old consumer can still read and write its
  supported tables.
- **2026-09-12 — Phase BB.6 (approved):** Fenix, as Phase BB lead, approved
  this additive schema change through ATM on team `atm-dev`. `prompt_handoffs`
  and its task lookup index are additive SQLite MINOR schema objects. The table
  is created idempotently, has no foreign key, and a pre-BB binary ignores it.
  Uniqueness includes `kind`; the legacy-shape table (never released) is
  dropped and recreated at open.
  `pre_bb_ddl_set_reads_and_writes_after_prompt_handoffs_created` is the D3
  previous-consumer proof: frozen pre-BB DDL and task statements continue to
  read and write after the new table exists.
- **2026-09-12 — Phase BB.5 (note):** storage open idempotently clears the
  acknowledgement and pending-nudge state columns on pre-BB open assignment
  messages. This is data normalization only; it adds no DDL or schema version.
- **2026-09-12 — Phase BB.1 (approved):** Fenix, as Phase BB lead, ruled
  that `team_nudge_template_overrides` is rebuilt at open without the
  `template_kind` `CHECK`; accepted kind validation remains in Rust. This is
  an additive SQLite MINOR change: existing rows, including stale retired-kind
  rows, are copied unchanged, while later task-transition kind spellings can
  be inserted. No `STORAGE_SCHEMA_VERSION` is added because the repository
  does not yet have the global storage-version mechanism described above.
- **2026-09-09 — Phase AZ (withdrawn):** Rand approved a planned
  `STORAGE_SCHEMA_VERSION = 2.0.0` task-domain migration as an ADR-061 major
  change (ATM `1.6.0` canonical v2 tables with a v1 bridge through `1.6.x`;
  `1.7.0` earliest bridge removal).
- **2026-09-11 — withdrawal:** Phase AZ was retired unmerged and that approval
  was withdrawn with it. Nothing under it shipped. Phase BA's storage major
  change is approved in the next entry. Phase BA
  (`docs/plans/phase-ba/nudge-task-design.md`,
  ADR-062 Phase BA amendment) changes the `tasks` table in place and is
  classified under D2 and gated under D3 on its own record; ADR-063 is
  superseded and is not approval for any storage change.
- **2026-09-11 — Phase BA (approved):** On 2026-09-11, Rand approved Phase
  BA's SQLite MAJOR change — `PRIMARY KEY (team, task_id)` on `tasks` and
  `(team, task_id, seq)` on `task_events`, the `position` / `close_outcome`
  columns and their `CHECK`s — as one-way with no compatibility bridge, with a
  D3 exception: daemon and CLI are one install and
  always switch together via `/daemon-switch`; rollback is restoring the
  `VACUUM INTO` backup the
  migration writes; a pre-BA binary against the migrated database operates
  read-only-safe: reads and ordinary mail work, legacy task-bearing acks still
  run the old transition, assignment writes fail on the new constraints (BA.2
  'Rollback and the pre-BA binary'). The durable entry landed in
  [`ab44564bc`](https://github.com/randlee/atm-core/commit/ab44564bc), with the
  approval recorded in [PR #1398's R0 comment](https://github.com/randlee/atm-core/pull/1398#issuecomment-5638982996).

- **2026-12-28 — Phase BX (approved):** Rand approved Phase BX's CLI and
  HTTP MAJOR change: error classes from sc-error decide CLI exit codes and
  HTTP statuses through atm-core's class tables, changing 53 exit codes and
  38 statuses (every status change is 503 to 400 for a caller-side
  rejection), as listed in `docs/plans/phase-bx/error-classification.md`
  (Rand: "is option 1 recommended? is so option 1."). The HTTP error body
  `{code,message}` and every code string are unchanged. D3 exception, no
  co-existence window (Rand: "accept exception"): an older peer that
  receives 400 where it received 503 stops retrying a request that cannot
  succeed, and the body it reads is unchanged. Finding `atm-phase-bx.2`.

## Alternatives Considered

- **No interface versioning; rely on releasing hosts in lockstep.** Rejected:
  Rand ruled lockstep upgrades unacceptable, and Herdr releases on its own
  schedule, so lockstep is not possible for the Herdr IPC.
- **A major version (2.0) for each breaking change.** Rejected: Rand ruled
  there is no 2.0. A new major forces every host to upgrade at once, which is
  the lockstep failure again.
- **A separate rule set per interface.** Rejected: Rand ruled "all should be
  managed by the same gates/rules". Separate rules let one interface drift
  unchecked while the others are gated.
- **Treat breaking changes as minor bumps when the plan lists them.**
  Rejected: a plan entry is not approval. Without recorded owner approval,
  nothing stops an unapproved break from shipping.

## Consequences

- `HTTP_API_VERSION` first moved to `1.1.0` as the current wire, AY.15 moved it
  to `1.2.0` for the additive doctor-presence field, and
  DOCTOR-HERDR-TARGET-R1 moved it to `1.3.0` for endpoint findings. Issue
  #1378 moves it to `1.4.0` for canonical runtime-state revision and freshness
  fields, Phase BA.2 moves it to `1.5.0` for additive task write/projection
  fields, and Phase BA.4 moves it to `1.6.0` for task move; it is bumped on
  every later governed-interface change. Phase BB.1 moves it to `1.8.0` for
  task-transition metadata, Phase BB.6 moves it to `1.9.0` for prompt
  handoffs in task-event responses, and issue #1599 moves it to `1.10.0` for
  the `TaskLedgerQuery::History` request variant behind `atm task history`.
  Phase BD.1 moves it to `1.11.0` for the optional telemetry-export health
  projection.
- Herdr support becomes a matrix, not a single version; per-release
  conformance fixtures are required.
- SQLite migrations gain a declared version and an explicit rollback test
  against the previous release binary.
- Plan documents must list their intended interface changes so phase-end
  drift review has something to diff against.
- Cost: every governed-interface change carries a version bump and its
  record; a breaking change waits for Rand's recorded approval, which can
  hold a phase.
- Cost: supporting every Herdr release at or above `HERDR_MINIMUM_VERSION`
  means keeping compatibility code and fixtures for old releases.
- Cost: the phase bx status and exit changes break scripts that branch on the
  old 503 or exit 1; they ship only with the approval recorded above.

### 2026-10-23 — Phase BK.9 tool/cron contract records

- **SQLite, additive MINOR implemented:** `STORAGE_SCHEMA_VERSION = 2.1.0`
  records the installed additive hook, cron, sender registry, nonce ledger,
  and delivery-intent tables after migration. The deterministic previous-
  consumer proof is `crates/atm-storage-rusqlite/tests/hook_schema.rs::pre_bk_ddl_set_reads_and_writes_after_hook_tables_created`; it opens both empty and seeded frozen pre-BK databases, verifies installed tables and version, and proves the old DDL/column set continues reading and writing its supported tables.
- **Hook schema, additive MINOR:** cron-only reply schema `1.1.0` adds optional
  `cron-output`; old replies without it remain valid and task-hook reply
  grammar is unchanged. Duplicate-key rejection is a separately reviewed
  validation tightening and requires an explicit coexistence decision before
  release if old modules can emit duplicates.
- **HTTP/peer, planned additive MINOR:** BK-9 freezes the installer/runtime
  proof DTOs and local-only `/v1/atm/tool-senders` contract in both OpenAPI
  documents. The endpoint and optional `WriteRequest.tool_runtime_proof` and
  `WriteRequest.tool_sender_attestation` fields are additive and classified as
  HTTP API **1.17.0 MINOR**, targeted for BK-14 implementation. This contract
  record does not claim those wire elements are available in the shipped
  **1.16.0** API: `HTTP_API_VERSION` and the OpenAPI `info.version` remain
  1.16.0 on the BK-9 contract layer. BK-14 must ship the 1.17.0 version bump,
  implementation, and a pinned 1.16 previous-consumer proof together. Ordinary
  1.16 writes omit both proof fields; virtual plug-in writes require a runtime
  proof, and cross-host virtual writes require an origin-daemon attestation
  once the 1.17.0 wire is implemented.
- **Breaking cutover:** retirement of physical `tool` credentials and ingress
  rejection of newly supplied bare `@tool` addresses require recorded approval,
  inventory-backed coexistence, and a migration window; this record does not
  approve cutover.

### 2026-12-05 — BW.1 signed tool-sender removal

Rand approved deletion of the unused code and tables in issue #2644; team-lead
confirmed approval in ATM message `01M92P145HPV6PCQBYRGNJ6FRM`. The routes
were optional, enabled only when a trust-root file existed, and unused on the
live host. SQLite schema 3.0.0 drops the five signed tool-sender tables; the drop
is destructive on hosts that used them and is covered by the BW.1 approval.
This approval supersedes the BK.10 coexistence requirement for this removal; no
coexistence window is required. Removing `/v1/atm/tool-senders` and its four
schemas leaves `HTTP_API_VERSION` at 1.18.0 because the endpoints were optional
and now return 404. Legacy write proof fields remain accepted and ignored.


## Phase bx amendment: class-based error outcomes

Rand approved the class-table option at phase-bx intake: “is option 1
recommended? is so option 1.” (ANC-002, 2026-12-27). CLI exit values and HTTP
statuses now derive from ATM class tables via `sc_error_cli::exit_code` and
`sc_error_http::status_or` (default 503). The HTTP body remains `{code,message}`;
daemon exit values are unchanged. The 70 approved rows whose exit or status
changes are listed below; each pair is old → new.

| Wire code | Class | CLI exit | HTTP status |
|---|---|---|---|
| `ATM_IDENTITY_UNAVAILABLE` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_IDENTITY_INVALID` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_IDENTITY_CONFLICT` | CONFLICT | 3 → 3 | 503 → 400 |
| `ATM_MEMBER_ALREADY_EXISTS` | CONFLICT | 3 → 3 | 503 → 400 |
| `ATM_MEMBER_NOT_FOUND` | NOT_FOUND | 3 → 3 | 503 → 400 |
| `ATM_SOCKET_OVERRIDE_FORBIDDEN` | CONFIG | 4 → 2 | 503 → 503 |
| `ATM_DAEMON_MAY_HAVE_EXECUTED` | OUTCOME_UNKNOWN | 4 → 1 | 503 → 503 |
| `ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START` | TIMEOUT | 1 → 9 | 503 → 503 |
| `ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START` | TIMEOUT | 1 → 9 | 503 → 503 |
| `ATM_PEER_WIRE_MODE_INVALID` | ARGUMENT | 1 → 3 | 400 → 400 |
| `ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN` | ARGUMENT | 1 → 3 | 400 → 400 |
| `ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED` | PERMISSION | 1 → 3 | 400 → 400 |
| `ATM_PEER_CONFIG_VALIDATION_FAILED` | CONFIG | 3 → 2 | 503 → 503 |
| `ATM_CERTIFICATE_OPERATION_FAILED` | CONFIG | 3 → 2 | 503 → 503 |
| `ATM_PEER_AUTHENTICATION_FAILED` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TRANSPORT_TIMEOUT` | TIMEOUT | 1 → 9 | 503 → 503 |
| `ATM_BIND_PREFLIGHT_FAILED` | CONFIG | 3 → 2 | 503 → 503 |
| `ATM_DAEMON_ADVISORY_SESSION_ALREADY_REGISTERED` | CONFLICT | 4 → 3 | 503 → 400 |
| `ATM_DAEMON_ADVISORY_SESSION_NOT_REGISTERED` | NOT_FOUND | 4 → 3 | 503 → 400 |
| `ATM_ADDRESS_PARSE_FAILED` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_TEAM_UNAVAILABLE` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_TEAM_INVALID` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_TEAM_NOT_FOUND` | NOT_FOUND | 3 → 3 | 503 → 400 |
| `ATM_AGENT_NOT_FOUND` | NOT_FOUND | 3 → 3 | 503 → 400 |
| `ATM_MAILBOX_LOCK_TIMEOUT` | TIMEOUT | 5 → 9 | 503 → 503 |
| `ATM_TASK_ALREADY_ACTIVE` | CONFLICT | 1 → 3 | 400 → 400 |
| `ATM_SEARCH_LOCAL_ONLY` | ARGUMENT | 1 → 3 | 503 → 400 |
| `ATM_LOCAL_HTTP_CAPABILITY_INVALID` | PERMISSION | 1 → 3 | 400 → 400 |
| `ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED` | RUNTIME | 1 → 4 | 503 → 503 |
| `ATM_LOCAL_HTTP_ENDPOINT_MISSING` | RUNTIME | 1 → 4 | 503 → 503 |
| `ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK` | PERMISSION | 1 → 3 | 400 → 400 |
| `ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING` | RUNTIME | 1 → 4 | 503 → 503 |
| `ATM_LOCAL_HTTP_CAPABILITY_REVOKED` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_MESSAGE_ID_CONFLICT` | CONFLICT | 3 → 3 | 503 → 400 |
| `ATM_SELF_ADDRESSED_SEND_INVALID` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_NUDGE_TEMPLATE_BODY_EMPTY` | ARGUMENT | 3 → 3 | 503 → 400 |
| `ATM_CALLER_CONTEXT_REQUEST_INVALID` | ARGUMENT | 3 → 3 | 503 → 400 |
| `TEMPLATE_CONTENT_NOT_UTF8` | CONFIG | 1 → 2 | 503 → 503 |
| `DECOMPOSED_TEMPLATE_INCLUDE_FORBIDDEN` | CONFIG | 1 → 2 | 503 → 503 |
| `TEMPLATE_INSPECTION_PARSE_FAILED` | CONFIG | 1 → 2 | 503 → 503 |
| `TEMPLATE_REQUIRED_VARIABLE_MISSING` | ARGUMENT | 2 → 3 | 503 → 400 |
| `TEMPLATE_VARIABLE_RESOLUTION_FAILED` | ARGUMENT | 2 → 3 | 503 → 400 |
| `TEMPLATE_CLASSIFICATION_INVALID` | CONFIG | 1 → 2 | 503 → 503 |
| `TEMPLATE_WORKFLOW_INVALID` | CONFIG | 1 → 2 | 503 → 503 |
| `TEMPLATE_WORKFLOW_VALUE_INVALID` | CONFIG | 1 → 2 | 503 → 503 |
| `TEMPLATE_TAG_RESERVED` | CONFIG | 1 → 2 | 503 → 503 |
| `ATM_WORKFLOW_QUERY_INVALID` | ARGUMENT | 1 → 3 | 503 → 400 |
| `ATM_WORKFLOW_TELEMETRY_CONFIG_INVALID` | CONFIG | 1 → 2 | 503 → 503 |
| `ATM_TELEMETRY_EXPORT_CONFIG_INVALID` | CONFIG | 1 → 2 | 503 → 503 |
| `ATM_ACK_INVALID_STATE` | CONFLICT | 3 → 3 | 503 → 400 |
| `ATM_CLEAR_INVALID_STATE` | CONFLICT | 3 → 3 | 503 → 400 |
| `ATM_OBSERVABILITY_HEALTH_OK` | ADVISORY | 7 → 1 | 503 → 503 |
| `ATM_WARNING_SQLITE_HEALTH_DEGRADED` | ADVISORY | 4 → 1 | 503 → 503 |
| `ATM_GRAFT_RECEIVER_ALREADY_ACTIVE` | CONFLICT | 1 → 3 | 503 → 400 |
| `ATM_GRAFT_RECEIVER_NOT_OWNER` | CONFLICT | 1 → 3 | 503 → 400 |
| `ATM_GRAFT_RECEIVER_NOT_REGISTERED` | NOT_FOUND | 1 → 3 | 503 → 400 |
| `ATM_TEST_FAKE_TRANSPORT_INJECTION_FAILED` | CONFIG | 3 → 2 | 503 → 503 |
| `ATM_HELP_TOPIC_NOT_FOUND` | NOT_FOUND | 3 → 3 | 503 → 400 |
| `ATM_HOOK_TIMEOUT` | TIMEOUT | 1 → 9 | 503 → 503 |
| `ATM_STORE_QUERY_FAILED` | STORE | 1 → 5 | 503 → 503 |
| `ATM_TOOL_SENDER_UNREGISTERED` | NOT_FOUND | 1 → 3 | 503 → 400 |
| `ATM_TOOL_SENDER_RESERVED` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TOOL_SENDER_UNAUTHORIZED` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TOOL_KEY_UNKNOWN` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TOOL_KEY_REVOKED` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TOOL_NONCE_REPLAY` | CONFLICT | 1 → 3 | 503 → 400 |
| `ATM_TOOL_HOST_MISMATCH` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TOOL_GENERATION_CONFLICT` | CONFLICT | 1 → 3 | 503 → 400 |
| `ATM_TOOL_SIGNATURE_INVALID` | PERMISSION | 1 → 3 | 503 → 400 |
| `ATM_TOOL_REQUEST_EXPIRED` | PERMISSION | 1 → 3 | 503 → 400 |
