# Phase by wave 2 design: direct harness session delivery (Claude Code socket, Codex queue)

Base: origin/develop f32c39031. Records: ADR-071 (this phase; the named exception to REQ-CORE-RUNTIME-002/004 and ADR-045, supersedes ADR-054:410-412 for Codex, amends ADR-054 and ADR-019 §6), ADR-061 (schema bumps, D5/D6 entries written by this phase), ADR-054 (naming), ADR-058 (herdr contract unchanged). Surface maps with file:line references: claude-surfaces.json and codex-surfaces.json.
Every sprint: fix and test in the same commit; tests are deterministic (no sleeps, no timing; every accept, read_line and oneshot await runs under an explicit `tokio::time::timeout`, ADR-008); no production identifier contains "nudge" (scripts/check-nudge-taxonomy.py); no pub item exists only for tests; `cargo clippy --all-targets -- -D warnings` and `cargo test -p <crate>`.
Wave 2 edits files wave 1 also touches (shared_db.rs, replacement_handler.rs, message_handler.rs, crates/atm-core/src/boundary, crate Cargo.toml files); wave 2 starts only after wave 1 merges, and those paths carry a "(wave 2 edit)" qualifier in plan.toml.

Persistence ruling: SQLite stores routing data only. Claude `{socket_path, cross_session_inbound, registered_at}`; Codex `{thread, registered_at}`. No pid and no Claude session id is persisted; the pid is derived from the socket file stem at delivery time. The harness session id is opaque metadata (logged, never an address, ADR-037).

## w2_records: every requirements/architecture doc edit (no deps)

Owned paths: docs/requirements.md, docs/atm/requirements.md, docs/atm/commands/register.md, docs/atm-core/requirements.md, docs/atm-daemon/requirements.md, docs/atm-rusqlite/{requirements,architecture,boundaries}.md, docs/adr/ADR-061-governed-interface-schema-versioning.md, docs/adr/ADR-019-direct-post-send-and-claude-json-retirement.md, docs/user-documents/ (new setup page `harness-session-delivery.md` plus the index line in docs/user-documents/README.md).

- I17 docs/requirements.md:
  - §22.1: one exception line naming ADR-071 as the exception to REQ-CORE-RUNTIME-002/004 (registration is durable routing data, never RuntimeMemberState, not telemetry ingress; boundary record and regression test in `.just/check_runtime_observation_boundary.py`, owned by w2_storage). The line also names the one allowed pid input: the pid parsed from the registered socket file name at delivery time, used for liveness only and never stored as RuntimeMemberState (ADR-045).
  - §2: the `atm register` command.
  - §3.3: `[claude_socket]`, `[codex_queue]` and `[codex]` listed as daemon-bootstrap sections, per the `[herdr]` precedent.
  - §4.1: an `atm register` row in the caller-context matrix (identity and team from ATM_IDENTITY / ATM_TEAM only, no `--as`).
  - An "Approved additive CLI feature for the Phase `BY` line: `atm register`" line plus a register behaviour section (auto-start, hook ignores non-zero exit, version gate).
  - Platform note: Claude socket delivery is unix-only, Codex queue is cross-platform (REQ-P-PLATFORM-002).
  - §11.3 and §11.4: the two new doctor warning codes (ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT, ATM_WARNING_CODEX_BINARY_NOT_FOUND) (REQ-P-USER-DOCS-001/002).
  - §3.4: a second purpose for the Claude settings resolver: reading `crossSessionInbound` for `atm register` and doctor.
- docs/atm-core/requirements.md and docs/atm-daemon/requirements.md: amend the pid lines (atm-core/requirements.md:356-357, atm-daemon/requirements.md:533-540) to say the registered socket path, `crossSessionInbound` and Codex thread are durable routing data and no pid or session id is persisted.
- docs/atm-daemon/requirements.md: amend REQ-DAEMON-PLATFORM-001/002 with the ADR-071 exception: the Claude socket path is unix-only, Windows returns a typed unsupported error and takes the logged fallback, and the emitter holds a cfg-split `pid_alive`. Add `/v1/atm/session/register` to the packet-family list (atm-daemon/requirements.md:69-75), and a note that the direct emitters follow the tmux/herdr host-integration precedent (atm-daemon/requirements.md:589-593).
- docs/atm-daemon/requirements.md:533-540 amendment also states that a pid derived from the socket file stem inside the emitter is not a daemon-boundary value (the pid newtype rule there does not apply).
- docs/atm/requirements.md (REQ-ATM-RUNTIME-001): add `atm register` to the §4 command list and the session-registration route to the §6 resource list; add docs/atm/commands/register.md beside the other command pages.
- docs/atm-rusqlite/{requirements,architecture,boundaries}.md: the `team_roster.harness_session_json` column and schema 3.1.0 (REQ-CORE-STORE-001, REQ-RUSQLITE-MIGRATION-001).
- ADR-061: append the D5 (HTTP API 1.19.0, additive route `/v1/atm/session/register`) and D6 (storage schema 3.1.0, additive column) records. The D5 entry lists the new I16 error codes and says a 1.18 consumer maps them to `UnknownAtmErrorCode`.
- docs/adr/ADR-054-nudge-taxonomy-and-queue-mechanism.md (wave 2 edit): add one line, "Amended by ADR-071: lines 410-412 superseded for Codex (daemon-side `codex queue` delivery); the 393-399 matrix gains ClaudeSocket/CodexQueue selected ahead of the classifier's channel, which remains the fallback; BK-14 extended with the ClaudeSocket/CodexQueue PostSendEmissionPath variants, the widened dispatch rebuild and the cron emit `direct` argument."
- docs/atm-daemon/requirements.md: also amend the receiver-specific handoff rule (lines 77-86) and the §5 platform restatements (lines 485-502, including the owned-adapter cfg line at 492-494) with the ADR-071 exception.
- docs/adr/ADR-019-direct-post-send-and-claude-json-retirement.md (wave 2 edit; the other ADR-019 file is a retired draft): add one line, "Amended by ADR-071: the direct-session emitters join the §6 receiver-side handoff list and daemon-owned harness session registration is in scope."
- docs/user-documents setup page: SessionStart hook for Claude and Codex, `"crossSessionInbound": "accept"`, the `[claude_socket]` / `[codex_queue]` / `[codex]` settings, the unix-only note; a `reviewed_for_release` header (ADR-025); validated fenced toml/json examples.
- Test: none beyond the repo's doc checks; the ADR-061 schema-reviewer pass is the w2_storage review step.

## w2_storage (atm-storage, atm-storage-rusqlite): I1-I4, I8

```rust
// crates/atm-storage/src/contract/roster.rs
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum HarnessSessionRegistration {
    ClaudeCode {
        socket_path: std::path::PathBuf,
        /// Value of the session's `crossSessionInbound` setting at registration, verbatim ("" when unset).
        cross_session_inbound: String,
        registered_at: IsoTimestamp,
    },
    CodexCli {
        /// Codex session UUID as text, validated at construction. Not a message identity (ADR-012); no uuid crate.
        thread: CodexThreadId,
        registered_at: IsoTimestamp,
    },
}

/// Canonical 8-4-4-4-12 lowercase-or-uppercase hex UUID string; `CodexThreadId::parse(&str) -> Result<Self, Error>` is the only constructor (serde uses it).
pub struct CodexThreadId(String);

pub struct RosterMember {
    // ...existing fields...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<HarnessSessionRegistration>,   // I1
}
```

- I2: add the nullable column `harness_session_json TEXT` in three places: the team_roster DDL (shared_db.rs:74), `ensure_team_roster_columns` (shared_db.rs:798, one ensure_column call) and the rebuild staging DDL (team_roster_schema.rs:20, plus its explicit column copy list). `load_roster` reads the field. `save_roster` preserves the stored `harness_session_json` of the existing row and never writes the in-memory copy (a stale copy would lose a registration written between a CLI load and save; ADR-056 replace-all semantics). Backup keeps `harness_session_json`; only restore clears it (a restored registration would point at a dead session) (ADR-016, ADR-018). `atm teams update-member` therefore keeps the registration.
- I3: STORAGE_SCHEMA_VERSION goes from "3.0.0" to "3.1.0" (additive, ADR-061 minor).
- I4: `fn set_harness_session(conn, team: &TeamName, agent: &AgentName, reg: Option<&HarnessSessionRegistration>) -> Result<bool, Error>` is a single `UPDATE team_roster SET harness_session_json=?3 WHERE team_name=?1 AND agent_name=?2`. It returns false when no member row matches and never calls save_roster. It runs as one typed write submission to the single SQLite writer (ADR-ATM-RUSQLITE-002): no second connection.
- I8 (trait side and impl, moved here from w2_core): `RosterStore::set_harness_session(&self, team, member, reg: Option<HarnessSessionRegistration>) -> Result<bool, Error>` in crates/atm-storage/src/contract.rs (trait at contract.rs:609); the rusqlite impl wraps I4 and updates the RAM master roster record (RosterRuntimeMirror, ADR-045 paired write-through handles) in the same step; the in-memory double in crates/atm-storage/src/testing.rs implements it too. `set_harness_session` is a semantic `RosterStore` mutation, not a per-operation DTO, and the in-memory double keeps the contract backend-neutral (ADR-018). w2_core and w2_http use I8, never the rusqlite I4 function.
- `RosterStore::set_harness_session` has no default body, so this sprint adds it to every implementor (verify with `grep -rn "RosterStore for" crates/`): `SqliteRosterStore` (roster_store.rs), `WriteThroughRosterView` and `FakeDurableRoster` (roster_runtime.rs), `SqlServerRosterStore` (crates/atm-storage-sqlserver-proof/src/lib.rs), `DummyStore` (contract.rs), the in-memory double (testing.rs), the atm-core test doubles (ack/admission_tests.rs, doctor/mod.rs, send_to.rs, service_runtime.rs, team_admin.rs, team_admin/member_mutation.rs, team_admin/restore.rs) and `CountingRosterStore` (crates/atm-http-runtime/src/herdr_queue_wake/tests/mod.rs). The write-through wrappers (`WriteThroughRosterView`, and the `WriteThroughRosterStore` in crates/atm-storage/src/factory.rs) forward the new write. w2_core later edits crates/atm-core/src/doctor/mod.rs for its own `mod` line and doctor call, on a layer above this one.
- Boundary record and regression test: boundaries/atm-storage/ gets a record stating that the registration is routing data outside RuntimeMemberState; the liveness check uses a pid parsed from the registered socket file name at delivery time, which is not ADR-045 telemetry pid or RuntimeMemberState and is the one pid-based delivery input the ADR-071 exception allows; and `.just/check_runtime_observation_boundary.py` (with its test `.just/tests/test_runtime_observation_boundary.py`) gains the check (ADR-045, ADR-071).
- Review step: the ADR-061 schema-reviewer pass runs on this sprint's layer before the wave review.
- Tests:
  - legacy database gains the column (pattern shared_db.rs:1682);
  - rebuild keeps the column (team_roster_schema.rs:102);
  - `roster_write_through_production_path.rs`: register then update-member keeps the registration; load, register, save keeps the stored value (stale in-memory copy never overwrites it); restore clears it, backup keeps it;
  - set on an unknown member returns false;
  - previous-consumer proof: a frozen 3.0.0 DDL set reads and writes after the column is added (pattern `pre_bk_ddl_set_reads_and_writes_after_hook_tables_created`);
  - register through I8 then read the RAM master roster entry: the entry carries the registration without a reload.

## w2_core (atm-core, atm-error): I5-I7, I16

```rust
// crates/atm-core/src/api.rs
pub const SESSION_REGISTER_PATH: &str = "/v1/atm/session/register";
// HttpRouteKind::SessionRegister + one HTTP_ROUTE_SPECS row (mirror HEARTBEAT_PATH)

// crates/atm-core/src/protocol.rs  (HTTP_API_VERSION "1.18.0" -> "1.19.0")
/// What the client announces; the daemon stamps registered_at and builds the stored HarnessSessionRegistration.
/// It is the canonical HarnessSessionRegistration minus registered_at, because the client must not supply
/// registered_at (accepted exception to ADR-018 §4, recorded in ADR-071).
pub enum HarnessSessionAnnouncement {
    ClaudeCode { socket_path: PathBuf, cross_session_inbound: String },
    CodexCli { thread: CodexThreadId },
}
pub struct SessionRegisterRequest {
    pub team: TeamName,
    pub member: AgentName,
    pub harness_session_id: String,         // opaque metadata: logged only; neither an ADR-037 chat-id nor an ADR-039 session binding
    pub announcement: HarnessSessionAnnouncement,
}
pub struct SessionRegisterResponse { pub stored: bool }
// RequestEnvelope::SessionRegister / ResponseEnvelope::SessionRegister are internal dispatch variants only;
// the wire body is the route-specific SessionRegisterRequest / SessionRegisterResponse JSON (ADR-033).

// crates/atm-core/src/boundary/mod.rs
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectSessionTarget {
    ClaudeSocket { socket_path: PathBuf },   // pid is derived from the socket file stem at delivery time
    CodexQueue { thread: CodexThreadId },
}
pub struct BuiltInPostSendDispatch {
    pub event: PostSendHookEvent,
    pub target: PostSendBuiltInTarget,   // unchanged: the member's configured path, used as the fallback
    pub kind: NudgeKind,
    pub direct: Option<DirectSessionTarget>,   // I6
}
pub enum PostSendEmissionPath { LocalTmux, LocalHerdr, GraftPort, QueuePull, ClaudeSocket, CodexQueue }

// crates/atm-core/src/boundary/cron_lifecycle_nudge_emitter.rs: the trait method gains one argument
async fn emit(&self, nudge: &CronLifecycleNudge, target: &CronLifecycleNudgeTarget,
              direct: Option<&DirectSessionTarget>) -> Result<DeliveryReceipt, Error>;
```

Direct-target selection happens outside `classify_delivery_channel` (ADR-054 amendment in ADR-071), and the direct target is derived from the persisted creator's roster row (ADR-069: the adapter never synthesizes a notice).

- I5: the route, envelopes, version bump, and the docs that define them (ADR-033, REQ-P-HTTP-COMPAT-001): docs/atm-daemon/http-api.md (one row for POST /v1/atm/session/register), docs/atm-http-runtime/openapi.yaml (request and response schemas, 200 with `stored`, 400 caller mismatch (existing PERMISSION class), error body `{code,message}`) and crates/atm/tests/openapi_surface_baseline.json.
- I6 rule (one function, `fn direct_session_target(member: &RosterEntry) -> Option<DirectSessionTarget>`, in delivery_policy.rs):
  - ClaudeCode: only when `cross_session_inbound == "accept"`.
  - CodexCli: always.
  - Returns None when the dispatch destination carries a chat_id (the configured backend is used, ADR-037).
  - Returns None for graft-backed members (roster harness hermes or python-graft): they keep the graft path (ADR-039).
  - Called when building every dispatch, the queue-replay rebuild (crates/atm-core/src/nudge_dispatch.rs) and the cron lifecycle target.
  - Existing target selection is unchanged, so a member with no tmux or herdr backend (and not graft-backed) still gets `direct` and its current QueuePull target.
  - The widened cron `emit` signature also changes `CronLifecycleNudgerAdapter` (crates/atm-http-runtime/src/cron_delivery.rs) and `RecordingCronLifecycleNudgeEmitter` (crates/atm-runtime-test-support/src/lib.rs); w2_core owns both.
- I7: doctor/harness_session.rs, modelled on doctor/roster_names.rs:
  - `push_harness_session_warnings(team, roster, findings)` raises ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT for a ClaudeCode registration whose value is not "accept". Remediation: set `"crossSessionInbound": "accept"` in Claude Code settings.
  - The codex binary probe result arrives through the existing doctor runtime-ports input (atm-core never parses the daemon-bootstrap `[codex]` section) and raises ATM_WARNING_CODEX_BINARY_NOT_FOUND, with a remediation that names the searched source.
- I16 (all new error codes, ADR-032, one owner): w2_core adds to crates/atm-error/src/codes.rs the codes raised by w2_http, w2_bootstrap and w2_cli, each with its catalog message and recovery text, its exit/HTTP class-table row (ADR-061 class-based outcomes, using an existing class) and its row in docs/atm-error-codes.md:
  - session-register caller mismatch (the existing PERMISSION class, HTTP 400; heartbeat has no caller-rejection class);
  - session-register over peer ingress (rejected by `require_local_ingress`, an existing class);
  - Claude socket unavailable or write failed;
  - Claude pid not alive (or socket stem not a pid);
  - unsupported platform (Claude socket on Windows);
  - Codex stale session ("no rollout found");
  - Codex binary not found (names the source searched);
  - invalid Codex thread id (exit 2).
  w2_http, w2_bootstrap and w2_cli use w2_core:I16 and construct no ad-hoc errors. A 1.18 consumer maps the new codes to `UnknownAtmErrorCode`; the ADR-061 D5 entry says so.
- Tests:
  - protocol round-trip (protocol.rs:618);
  - previous-consumer: a pinned 1.18 fixture for the route (a 1.18 client request and a 1.18 daemon response both still decode) (ADR-061);
  - `direct_session_target` over the four registration cases, a destination carrying a chat_id (None), and a hermes and a python-graft member (None);
  - cron `emit` and the recording double carry the `direct` argument;
  - the doctor warnings (doctor/mod.rs:2511 pattern);
  - each I16 code appears in the catalog and in docs/atm-error-codes.md with the class row.

## w2_http (atm-http-runtime): I9

- Decode arm in message_handler.rs, dispatch arm in non_write_dispatch.rs, handler in a new `storage_and_nudge_router/session_register.rs`. The router file gets one `mod` line and nothing else.
- The handler calls `require_local_ingress` (ADR-033, ADR-034): a register call arriving as `AuthenticatedIngress::Peer` is rejected with an I16 code. It authenticates the caller as in heartbeat (storage_and_nudge_router.rs:529), compares canonical names returned by the existing membership check (alias-aware, REQ-ROSTER-NAME-010) to require that `member` is the caller's own identity, and calls I8 through control_path_sync_bridge.run. The write updates the RAM master roster in the same step (I8). A caller mismatch returns the existing PERMISSION class (HTTP 400).
- Returns `stored=false` when there is no roster row; never creates a member. The session id is logged only. Errors use w2_core:I16.
- Boundary test (ADR-059): add "session_register" to the residual set and `session_register.rs` to the scanned files in crates/atm-architecture/tests/boundary_enforcement.rs (wave 2 edit).
- Tests: mirror storage_and_nudge_router.rs:2910 for the stored case, the not-the-caller rejection (I16 PERMISSION code, HTTP 400), an `AuthenticatedIngress::Peer` call rejected with an I16 code, registering through an alias, the unknown-member case, and register-then-dispatch in the same daemon asserting `dispatch.direct` is Some. The stored case asserts `registered_at` ends in `Z` (UTC, ADR-065).

## w2_bootstrap (atm-daemon-bootstrap): I10-I13

```rust
// direct_session_config.rs (I13), read once at bootstrap from $HOME/.atm.toml like herdr_config.rs:29
pub(crate) struct DirectSessionConfig {
    pub claude_socket_enabled: bool,          // [claude_socket] enabled, default true
    pub codex_queue_enabled: bool,            // [codex_queue] enabled, default true
    pub codex_binary: Option<PathBuf>,        // [codex] binary_path; None = "codex" on the daemon PATH
}

// direct_session_emitters.rs
pub(crate) struct DirectSessionReceivedHook {   // I12: the composite the selector returns when dispatch.direct is usable
    config: DirectSessionConfig,
    tmux: TokioTmuxReceivedHook,
    herdr: HerdrReceivedHook,
    graft: PublishedGraftReceivedHook,
    queue_pull: PullPendingReceivedHook,
}
async fn post_claude_socket(socket_path: &Path, text: &str, deadline: RequestDeadline) -> Result<(), Error>; // I10
async fn run_codex_queue(binary: Option<&Path>, thread: &CodexThreadId, text: &str, deadline: RequestDeadline) -> Result<(), Error>; // I11

// received_hook_selector.rs: one shared process helper used by run_tmux and run_codex_queue (no third copy)
async fn run_bounded_process(program: &OsStr, args: &[&OsStr], deadline: RequestDeadline) -> Result<ProcessExit, Error>;
```

- I10:
  - Check `socket_path` exists, parse the pid from the socket file stem, then check the pid is alive through one cfg-split `fn pid_alive(pid: u32) -> bool` (no daemon pid newtype exists in crates/, so the stem parses to a plain u32 inside the emitter) (unix: `libc::kill(pid, 0) == 0` or errno EPERM; windows: false). The emitter holds it as an in-crate `fn(u32) -> bool` field set by the constructor, so tests inject "not alive" (ADR-008; no pub item, no reliance on a reaped pid staying dead). The emitter also holds a private in-crate child-env field (empty in production, applied with `Command::envs`) so tests set FAKE_CODEX_MODE and FAKE_CODEX_RECORD per child (ADR-003, REQ-P-TEST-001, REQ-CORE-TEST-RUNTIME-001); no EnvGuard and no parent-env mutation.
  - `tokio::net::UnixStream::connect`, then write one line `{"type":"user","message":{"role":"user","content":<text>}}\n` with serde_json, then shutdown. All of it within the direct-attempt budget (below).
  - The text is the rendered nudge already in the dispatch, unchanged.
  - Platform scope (ADR-007, recorded in ADR-071): the Claude socket path is unix-only; on Windows the function returns the I16 unsupported-platform error and delivery takes the logged fallback. The Codex path (I11) is the same on macOS, Linux and Windows, and its tests run on all three.
- I11:
  - argv is `codex queue --thread <uuid> --message <text>`: separate argv items, no shell, no --resume.
  - Exit 1 with "no rollout found" on stderr maps to the I16 stale-session error; a spawn failure maps to the I16 binary-not-found error, naming the source searched.
  - `run_bounded_process` gives the child a piped stdin held open until it exits (prototype 161a32609 does this) and kills and reaps the child when the budget elapses (ADR-058 D10).
- I12:
  - `select_emitter` returns `&self.direct` when `dispatch.direct` is Some and that harness's switch is on; otherwise the existing match runs unchanged. The emitter path reads no store: the switch and the fallback come only from `DirectSessionConfig` fixed at bootstrap and from `dispatch.target`.
  - Budget: the direct attempt is capped at `min(remaining/2, 5s)` of the request deadline (ADR-035, ADR-041, ADR-058 D10); the fallback runs with the rest.
  - `DirectSessionReceivedHook::emit_received_message` tries the direct path. On any error it logs a warning (member, harness, error code) through the atm-observability facade (ADR-020) and calls the emitter the existing match would have chosen for `dispatch.target`, returning that emitter's PostSendEmissionPath.
  - On success it returns ClaudeSocket or CodexQueue. For a QueuePull member the QueuePull FIFO append still happens after a direct success (the FIFO is the pull-side record); tested.
  - Queue-replay rule (ADR-054): a direct success on a queue-replay dispatch is a successful handoff and re-arms or clears the pending marker exactly as the fallback's success does; a direct failure followed by fallback uses the fallback emitter's outcome for `requeue_pending` or `release_pending`. One replay test per rule.
  - The CronLifecycleNudgeEmitter impl follows the same order, using the new `direct` argument, and the direct target stays derived from the persisted creator's roster row (ADR-069).
- Cron lifecycle dispatches only (REQ-P-CRON-004, ADR-069 BK-9): a direct attempt that timed out or was killed yields `DeliveryReceipt` unknown with a typed `retry_cause` and no fallback, because the handoff may have happened. Fallback runs only on proven no-handoff failures: socket missing or connect refused, pid dead, binary not found, codex stale "no rollout found". Immediate and queue-replay dispatches keep the fallback-on-any-error rule above.
- I13: the two switches are independent, and turning one off changes only that harness. They are read once at bootstrap; a change takes effect on daemon restart (no SIGHUP reload; ADR-006 reload scope is unchanged, recorded in ADR-071).
- Boundaries and lint:
  - Add DirectSessionReceivedHook to the implementer list in boundaries/atm-core/message-received-hook-emitter.toml and to the accepted async implementer list in docs/atm-core/boundaries.md:361-366 (ADR-001); that file's owner for the wave is w2_bootstrap, and w2_core does not touch it.
  - Add `io_owns` entries direct_session_socket_write and direct_session_process_spawn to replacement-bootstrap.toml, each with a note.
  - sc-lint.toml entries this sprint's code needs are applied by w2_cli (it owns sc-lint.toml, I14); w2_bootstrap edits no sc-lint.toml.
  - Nothing new is needed for the fixed-sleep gate.
- Tests (deterministic):
  - Windows (cfg(windows) test, ADR-007): a `ClaudeSocket` target returns the I16 unsupported-platform code and the fake fallback emitter receives the dispatch.
  - Cron lifecycle: a direct attempt killed on deadline returns `DeliveryReceipt` unknown with a typed `retry_cause` and the fallback emitter receives nothing; each proven no-handoff failure (socket missing, pid dead, binary not found, stale) still falls back.
  - Socket: bind a tokio UnixListener in a tempdir, accept, read_line, assert the exact JSON. Fallback cases: a missing socket path, an injected not-alive pid check, a socket stem that is not a pid, and a dropped listener. Each asserts that the fake tmux or herdr emitter received the dispatch.
  - Codex: a `[[bin]] fake-codex` test-utils target records its argv to the path in FAKE_CODEX_RECORD and exits according to FAKE_CODEX_MODE: `ok`; `stale` (stderr "no rollout found", exit 1); `hang` (blocks on a stdin read, never sleeps). It is injected through `DirectSessionConfig.codex_binary` (`env!("CARGO_BIN_EXE_fake-codex")`), and PATH is never changed; FAKE_CODEX_MODE and FAKE_CODEX_RECORD reach each child through the emitter's private child-env field, never the parent env. The `hang` case injects a short `RequestDeadline` and proves the child was killed and reaped from its exit status (not pid liveness); no sleeps. The fallback emitter still receives the dispatch inside the request deadline.
  - Switches: each switch off means the fallback is used while the other harness is unaffected.
  - Replay: one test for direct success on a replay dispatch, one for direct failure then fallback outcome.
  - QueuePull member with a direct success: returns ClaudeSocket/CodexQueue and the FIFO append still happened.
  - Config parsing follows herdr_config.rs:84. Invalid `[claude_socket]`, `[codex_queue]` or `[codex]` values are a typed startup failure (REQ-DAEMON-CONFIG-001); a test per section asserts it.

## w2_cli (atm): I14-I15

```rust
// crates/atm/src/commands/register.rs (mirror internal_heartbeat.rs:1-105, incl. run_with_endpoint seam)
#[derive(clap::Args)]
pub struct RegisterCommand {
    #[arg(long, value_enum)] harness: RegisterHarness,   // claude | codex
}
```

- No `--as` and no `--team`: identity and team come from ATM_IDENTITY / ATM_TEAM only (ADR-023; `atm teams update-member` precedent), via the existing mutation caller-context resolver; never .atm.toml. A chat-id from any resolved source (ATM_CHAT_ID, or embedded in ATM_IDENTITY) is dropped with a log line and the registration applies to the base member (ADR-037). The harness session id is opaque metadata, never an address.
- Claude:
  - The socket comes from CLAUDE_CODE_MESSAGING_SOCKET.
  - session_id comes from the SessionStart stdin JSON (`session_id`); `crossSessionInbound` comes from the existing §3.4 Claude settings resolver (explicit override, `.claude/settings.local.json`, `.claude/settings.json`, global `{ATM_HOME}/.claude/settings.json`), not a literal `~`.
  - Without the socket variable the command exits 0 and does nothing.
- Codex: session_id comes from the stdin JSON and must parse as a CodexThreadId; a value that does not parse exits 2 with the I16 invalid-thread error.
- Daemon: register follows the normal daemon auto-start (REQ-P-RUNTIME-001), and dispatches through the schema-verified connection (ADR-027). The hook script (I15) ignores a non-zero exit so the session never blocks. The command gates on the daemon's advertised HTTP_API_VERSION >= 1.19.0; against an older daemon it exits 0 with one stderr warning (ADR-042). `CLI_SCHEMA_VERSION` is unchanged (additive route); storage 3.1.0 is not part of the ADR-027 handshake (ADR-061).
- The messaging token is never read or stored.
- Missing `ATM_IDENTITY` or `ATM_TEAM` fails locally (non-zero exit, before any dispatch) and is checked before the socket check; the SessionStart hook ignores the exit code. The request field is `harness_session_id`.
- Env reader: register the CLAUDE_CODE_MESSAGING_SOCKET reader function in sc-lint.toml `env_var_boundary` (`boundary_reader_functions`), and add the allowlist entry in .just/check_env_var_boundary.py only if the cross-file rule needs it (SCB-ENV-001, ADR-055). w2_cli owns sc-lint.toml for the wave and also applies the sc-lint.toml entries that w2_bootstrap's code needs, as reported by sc-lint on the merged w2_bootstrap layer (edge w2_cli uses w2_bootstrap:I12).
- I15:
  - Add a `--event session-start` mode to scripts/hooks/atm_queue_hook.py that calls `atm register --harness <h>` and ignores a non-zero exit, with tests in test_queue_hooks.py.
  - scripts/hooks/README.md documents the Claude and Codex SessionStart entries and points to the docs/user-documents setup page written by w2_records.
  - crates/atm/tests/cli_surface_baseline.json gains the `register` command.
- Tests:
  - clap parse (no `--as`, no `--team`);
  - Tests pass ATM_IDENTITY, ATM_TEAM, ATM_CHAT_ID and CLAUDE_CODE_MESSAGING_SOCKET into the `run_with_endpoint` seam as an explicit env map; no process-env mutation (ADR-003, REQ-P-TEST-001, REQ-CORE-TEST-RUNTIME-001);
  - missing ATM_IDENTITY or missing ATM_TEAM: non-zero exit before dispatch, and it is reported even when the socket variable is also missing;
  - run_with_endpoint (the existing heartbeat test seam, ADR-026: no new runtime root, lock or endpoint selection) against an isolated endpoint, for both harnesses and for the no-socket no-op;
  - run_with_endpoint against a 1.18 endpoint: exit 0 with the one warning and no request sent;
  - chat-id embedded in the identity is dropped with a log line;
  - ATM_CHAT_ID set is dropped with a log line (same case, second source).

## Prototype

Prototype branch `scratch/phase-by-wave-2-direct-session`: I10, I11 and I12 against fakes, which is where the design risk is. The other items mirror existing heartbeat, column and doctor code cited above.

Built at `161a32609`: I10-I13 and `DirectSessionTarget`, about 570 production and 540 test lines (estimated by hand). Clippy is clean, the core and bootstrap tests pass, the direct_session tests passed 15/15 on three runs, and the nudge-taxonomy check passes. Findings the sprints adopt:

- `CodexThreadId` validates the 8-4-4-4-12 hex UUID form, and serde re-validates it.
- The emitters return a private typed `DirectSessionError`: SocketMissing, SessionProcessDead, SocketUnsupported (non-unix), SocketIo, CodexBinaryNotFound, CodexStaleSession, CodexFailed, Process, Deadline. The composite logs it with `tracing::warn!`, which reaches the facade through the atm-observability `TracingBridgeLayer`. The sprint maps each `DirectSessionError` variant onto the w2_core:I16 `AtmErrorCode` entries (socket unavailable or write failed, pid not alive, unsupported platform, Codex stale, Codex binary not found); it constructs no ad-hoc errors.
- One bounded spawn helper serves tmux and codex. It holds `ChildStdin` open, so the hang mode never sees EOF, and it captures stderr to detect "no rollout found". On timeout the child is killed and reaped.
- `fake-codex` is a `[[bin]]` with `required-features = ["test-support"]`, enabled by a self dev-dependency. The integration test `tests/fake_codex_contract.rs` pins the fake's ok and stale modes, and it also makes sure the bin is built. Unit tests find the bin beside `current_exe()`. `FAKE_CODEX_MODE` was set through `EnvGuard` in the prototype; the sprint replaces that with the emitter's private child-env field (no EnvGuard, no parent-env mutation).
- The existing emitter match is extracted into `existing_emitter()`, which the selector and the composite share, so there is no second copy of the match.
- Correction for w2_bootstrap: the hang test must prove reaping from the child handle's exit status, not from pid liveness, because a reused pid would make that check wrong. The hang test stays bounded by a deadline that always expires. It has no sleeps, and its outcome does not depend on load.

