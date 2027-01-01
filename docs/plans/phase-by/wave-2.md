# Phase by wave 2 design: direct harness session delivery (Claude Code socket, Codex queue)

Base: origin/develop f32c39031. Records: ADR-071 (this phase; the named exception to REQ-CORE-RUNTIME-002/004 and ADR-045, supersedes ADR-054:410-412 for Codex, amends ADR-054 and ADR-019 §6), ADR-061 (schema bumps, D5/D6 entries written by this phase), ADR-054 (naming), ADR-058 (herdr contract unchanged). Surface maps with file:line references: claude-surfaces.json and codex-surfaces.json.
Compile-surface site lists are frozen in this document from greps run on the prototype commit (`git grep -n "RosterMember {" 161a32609 -- crates`, and the same for `RosterStore for`, `BuiltInPostSendDispatch {`, `CronLifecycleNudgeEmitter`, `RuntimeDoctorPorts {`, `PostSendEmissionPath` and the heartbeat route symbols); no sprint adds sites, and `cargo check --workspace --all-targets` only verifies the frozen list.
Every sprint: fix and test in the same commit; tests are deterministic (no sleeps, no timing; every accept, read_line and oneshot await runs under an explicit `tokio::time::timeout`, ADR-008); no production identifier contains "nudge" (scripts/check-nudge-taxonomy.py); no pub item exists only for tests; `cargo clippy --all-targets -- -D warnings` and `cargo test -p <crate>`.
Wave 2 edits files wave 1 also touches (shared_db.rs, message_handler.rs, storage_and_nudge_router.rs, crates/atm-core/src/boundary/mod.rs and cron_lifecycle_nudge_emitter.rs (never cron_scheduler.rs, which wave 1 edits), crate Cargo.toml files); wave 2 starts only after wave 1 merges, and those paths carry a "(wave 2 edit)" qualifier in plan.toml.

Persistence ruling: SQLite stores routing data only. Claude `{socket_path, cross_session_inbound, registered_at}`; Codex `{thread, registered_at}`. No pid and no Claude session id is persisted; the pid is derived from the socket file stem at delivery time. The harness session id is opaque metadata (logged, never an address, ADR-037).

Wave shape: four levels. Level 1: w2_contract_storage and w2_records, parallel_safe. Level 2: w2_contract_core (after w2_contract_storage: it consumes the I1 types CodexThreadId, HarnessSessionRegistration and RosterMember.harness_session, which live in atm-storage; atm-core depends on atm-storage, so they cannot move). Level 3: w2_http (after both contracts) and w2_bootstrap (after w2_contract_core), parallel with each other. Level 4: w2_cli, the integration sprint and single owner of the feature-level acceptance criteria, after w2_http, w2_bootstrap and both contracts, which it consumes directly. Sprints 6, critical path 4, width 2, must_follow 8. Every edge names the artifact it consumes:

- w2_contract_core -> w2_contract_storage: I1 types.

| edge | consumed artifact |
|---|---|
| w2_http -> w2_contract_storage | I1 `HarnessSessionRegistration`/`CodexThreadId`, I8 (`RosterStore::set_harness_session`) |
| w2_http -> w2_contract_core | I5 request/response types, I16 error codes (incl. invalid-argument) |
| w2_bootstrap -> w2_contract_core | I6 (`DirectSessionTarget`, `dispatch.direct`, widened cron `emit`, new `PostSendEmissionPath` variants), I13 parser, I16 |
| w2_cli -> w2_contract_storage | I1 `CodexThreadId::parse` (the codex session id check) |
| w2_cli -> w2_contract_core | I5 types, I7 probe input, I13 parser, I16 |
| w2_cli -> w2_http | the register route (I5 route wiring, I9 handler); integration after layer |
| w2_cli -> w2_bootstrap | I10-I13 emitters and switches; integration after layer |

## w2_records: every requirements/architecture doc edit (no deps)

closure_type docs; target_boundary docs. This sprint does not close: any code, the boundary records under boundaries/, docs/atm-error-codes.md, docs/atm-daemon/http-api.md or openapi.yaml (owned by w2_contract_core and w2_http).

Owned paths: docs/requirements.md, docs/atm/requirements.md, docs/atm/commands/register.md, docs/atm-core/requirements.md, docs/atm-daemon/requirements.md, docs/atm-rusqlite/{requirements,architecture,boundaries}.md, docs/adr/ADR-061-governed-interface-schema-versioning.md, docs/adr/ADR-019-direct-post-send-and-claude-json-retirement.md, docs/adr/ADR-054-nudge-taxonomy-and-queue-mechanism.md (wave 2 edit: amendment pointer only), docs/user-documents/ (new setup page `harness-session-delivery.md` plus the index line in docs/user-documents/README.md).

- I17 docs/requirements.md:
  - §22.1: one exception line naming ADR-071 as the exception to REQ-CORE-RUNTIME-002/004 (registration is durable routing data, never RuntimeMemberState, not telemetry ingress; boundary record and regression test in `.just/check_runtime_observation_boundary.py`, owned by w2_contract_storage). The line also names the one allowed pid input: the pid parsed from the registered socket file name at delivery time, used for liveness only and never stored as RuntimeMemberState (ADR-045).
  - §2: the `atm register` command.
  - §3.3: `[claude_socket]`, `[codex_queue]` and `[codex] binary_path` are read from `$HOME/.atm.toml` and parsed by the pure atm-core parser `config/direct_session.rs` (`DirectSessionConfig::parse`); daemon-bootstrap loads it at startup and the CLI doctor reads it. This diverges from the `[herdr]` precedent (parser in daemon-bootstrap only) because both the CLI doctor and the daemon need the same parse (ADR-071 D4).
  - §4.1: an `atm register` row in the caller-context matrix (identity and team from ATM_IDENTITY / ATM_TEAM only, no `--as`).
  - An "Approved additive CLI feature for the Phase `BY` line: `atm register`" line plus a register behaviour section (auto-start, hook ignores non-zero exit, version gate).
  - Platform note: Claude socket delivery is unix-only, Codex queue is cross-platform (REQ-P-PLATFORM-002).
  - §11.3 and §11.4: the two new doctor warning codes (ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT, remediation: set `"crossSessionInbound": "accept"` in Claude Code settings and restart the session to re-register; ATM_WARNING_CODEX_BINARY_NOT_FOUND) (REQ-P-USER-DOCS-001/002).
  - §3.4: a second purpose for the Claude settings resolver: reading `crossSessionInbound` for `atm register` and doctor.
- docs/atm-core/requirements.md and docs/atm-daemon/requirements.md: amend the pid lines (atm-core/requirements.md:356-357, atm-daemon/requirements.md:533-540) to say the registered socket path, `crossSessionInbound` and Codex thread are durable routing data and no pid or session id is persisted.
- docs/atm-daemon/requirements.md: amend REQ-DAEMON-PLATFORM-001/002 with the ADR-071 exception: the Claude socket path is unix-only, Windows returns a typed unsupported error and takes the logged fallback, and the emitter holds a cfg-split `pid_alive`. Add `/v1/atm/session/register` to the packet-family list (atm-daemon/requirements.md:69-75), and a note that the direct emitters follow the tmux/herdr host-integration precedent (atm-daemon/requirements.md:589-593).
- docs/atm-daemon/requirements.md:533-540 amendment also states that a pid derived from the socket file stem inside the emitter is not a daemon-boundary value (the pid newtype rule there does not apply).
- docs/atm/requirements.md (REQ-ATM-RUNTIME-001): add `atm register` to the §4 command list and the session-registration route to the §6 resource list; add docs/atm/commands/register.md beside the other command pages.
- docs/atm-rusqlite/{requirements,architecture,boundaries}.md: the `team_roster.harness_session_json` column and schema 3.1.0 (REQ-CORE-STORE-001, REQ-RUSQLITE-MIGRATION-001).
- ADR-061: append these two entries in full (D5 under "HTTP API version record", D6 under "Storage-schema approval record"):
  - D5: "**2026-12-31 - Phase BY session registration route:** `HTTP_API_VERSION` moves from `1.18.0` to `1.19.0`. The route `POST /v1/atm/session/register` is added; its request is `SessionRegisterRequest` and its response is `SessionRegisterResponse {stored}`, and the error body `{code,message}` is unchanged. The stable error-code surface gains the w2_contract_core I16 codes: session-register caller mismatch, session-register over peer ingress, invalid session-register argument, Claude socket unavailable or write failed, Claude pid not alive, unsupported platform, Codex stale session, Codex binary not found, invalid Codex thread id. This is an additive minor change: a 1.18 client never calls the route, and a 1.18 consumer maps the new codes to `UnknownAtmErrorCode`. The D3 previous-consumer proof is a pinned 1.18 fixture for the route (ADR-071)."
  - D6: "**2026-12-31 - Phase BY harness session column:** the storage schema moves from `3.0.0` to `3.1.0`. `team_roster` gains the nullable column `harness_session_json TEXT` (Claude `{socket_path, cross_session_inbound, registered_at}`, Codex `{thread, registered_at}`); no pid and no Claude session id is stored. `save_roster` preserves the stored value, and a restore clears it. This is an additive minor change; the D3 previous-consumer proof is that a frozen 3.0.0 DDL set reads and writes after the column is added (`pre_bk_ddl_set_reads_and_writes_after_hook_tables_created` pattern). Schema review runs at w2_contract_storage (ADR-071)."
- docs/adr/ADR-054-nudge-taxonomy-and-queue-mechanism.md (wave 2 edit; owned path of this sprint): add one line, "Amended by ADR-071: lines 410-412 superseded for Codex (daemon-side `codex queue` delivery); the 393-399 matrix gains ClaudeSocket/CodexQueue selected ahead of the classifier's channel, which remains the fallback; BK-14 extended with the ClaudeSocket/CodexQueue PostSendEmissionPath variants, the widened dispatch rebuild and the cron emit `direct` argument."
- docs/atm-daemon/requirements.md: also amend the receiver-specific handoff rule (lines 77-86) and the §5 platform restatements (lines 485-502, including the owned-adapter cfg line at 492-494) with the ADR-071 exception.
- docs/adr/ADR-019-direct-post-send-and-claude-json-retirement.md (wave 2 edit; the other ADR-019 file is a retired draft): add one line, "Amended by ADR-071: the direct-session emitters join the §6 receiver-side handoff list and daemon-owned harness session registration is in scope."
- docs/user-documents setup page: SessionStart hook for Claude and Codex, `"crossSessionInbound": "accept"`, the `[claude_socket]` / `[codex_queue]` / `[codex]` settings, the unix-only note; a `reviewed_for_release` header (ADR-025); validated fenced toml/json examples.
- Test: none beyond the repo's doc checks; the ADR-061 schema-reviewer pass is the w2_contract_storage review step.

## w2_contract_storage (atm-storage, atm-storage-rusqlite): I1-I4, I8, RosterStore implementors and storage compile breaks

closure_type contract; target_boundary: RosterStore contract + rusqlite schema + every RosterStore implementor and double + storage compile breaks. parallel_safe with w2_records.

vertical_rationale: one interface change spanning atm-storage and atm-storage-rusqlite; atm-http-runtime builds against atm-storage-rusqlite, so the trait method, its rusqlite impl and every implementor double must land together.

Owns I1-I4, I8 (signature, rusqlite impl, all implementor doubles, write-through forwarding and carry), the storage compile breaks, and the schema bump. Commands: `cargo check --workspace --all-targets`, then clippy and tests for atm-storage and atm-storage-rusqlite. Line budget 140 (split of the former 380 by the prototype's measured share: the prototype measured CodexThreadId (about 50 production lines, which moves here as part of I1) against the parser (about 86) plus `DirectSessionTarget` and the emission variants (about 15) on the core side, about one third storage; this sprint keeps that third plus the unprototyped column, write and implementor work, so 140 here and 240 for w2_contract_core).

This sprint does not close: anything in atm-core other than its RosterStore test doubles and RosterMember test literals, the register route (w2_http), the emitters (w2_bootstrap), the `atm register` command (w2_cli), and any doc edit under docs/ (w2_records).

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

- I2: add the nullable column `harness_session_json TEXT` in three places: the team_roster DDL (shared_db.rs:74), `ensure_team_roster_columns` (shared_db.rs:798, one ensure_column call) and the rebuild staging DDL (team_roster_schema.rs:20, plus its explicit column copy list). `load_roster` reads the field.
  - `save_roster` preserves the stored `harness_session_json` of the existing row and never writes the in-memory copy (a stale copy would lose a registration written between a CLI load and save; ADR-056 replace-all semantics).
  - `RosterStore::save_roster` returns `Result<StoredHarnessSessions, Error>`, where `StoredHarnessSessions` is a `BTreeMap<AgentName, HarnessSessionRegistration>` (atm-storage, beside `RosterSnapshot`; members without a registration are absent). The rusqlite impl fills it from the `harness_session_json` values it reads inside the writer transaction that performs the save, so the map is exactly what the database holds after that transaction. The other implementors (frozen table below) return the empty map, except `FakeDurableRoster`, which returns the registrations it holds. Callers that bind the unit result and match `Ok(())` gain an edit; every caller using `?`, `.expect` or `.is_ok()` is unchanged (the sprint's `cargo check --workspace --all-targets` finds the rest, and the dev lists any such site in the sprint report).
  - The write-through view (`WriteThroughRosterView::save_roster`, roster_runtime.rs:264) builds the replacement RAM roster from the durable save's returned map, never from RAM and never from the caller's copy: for each member of the caller's snapshot it sets `harness_session` to the returned value (or None). Without this a CLI roster save would erase the RAM registration while the database keeps it.
  - Serialisation: `RosterRuntimeState` gains a per-team write mutex, distinct from the RAM `RwLock` that roster readers take, so readers never wait on a durable write. `WriteThroughRosterView::save_roster` holds it from the start of the durable save through `replace_roster`, and `WriteThroughRosterView::set_harness_session` (I8) holds it across its durable write and RAM update. A registration written between the durable save's transaction and `replace_roster` therefore cannot be overwritten by the stale map.
  - Backup copies the row unchanged; no code is written for it. Restore clears the registration: that behaviour is atm-core's and belongs to w2_contract_core (see its section), which calls this sprint's `set_harness_session(team, member, None)`. `atm teams update-member` keeps the registration (ADR-016, ADR-018).
- I3: STORAGE_SCHEMA_VERSION goes from "3.0.0" to "3.1.0" (additive, ADR-061 minor).
- I4: `fn set_harness_session(conn, team: &TeamName, agent: &AgentName, reg: Option<&HarnessSessionRegistration>) -> Result<bool, Error>` is a single `UPDATE team_roster SET harness_session_json=?3 WHERE team_name=?1 AND agent_name=?2`. It returns false when no member row matches and never calls save_roster. It runs as one typed write submission to the single SQLite writer (ADR-ATM-RUSQLITE-002): no second connection.
- I8: `RosterStore::set_harness_session(&self, team, member, reg: Option<HarnessSessionRegistration>) -> Result<bool, Error>` in crates/atm-storage/src/contract.rs (trait at contract.rs:609); the rusqlite impl wraps I4 and updates the RAM master roster record (RosterRuntimeMirror, ADR-045 paired write-through handles) in the same step. `set_harness_session` is a semantic `RosterStore` mutation, not a per-operation DTO. w2_http and the other layers use I8, never the rusqlite I4 function. There is no in-memory `RosterStore` double in crates/atm-storage/src/testing.rs and `WriteThroughRosterStore` (factory.rs) only holds an `Arc<dyn RosterStore>`, so neither file changes: forwarding and the stored-registration carry live in `WriteThroughRosterView` (crates/atm-storage-rusqlite/src/roster_runtime.rs).
- Boundary record and regression test: boundaries/atm-storage/ gets a record stating that the registration is routing data outside RuntimeMemberState; the liveness check uses a pid parsed from the registered socket file name at delivery time, which is not ADR-045 telemetry pid or RuntimeMemberState and is the one pid-based delivery input the ADR-071 exception allows; and `.just/check_runtime_observation_boundary.py` (with its test `.just/tests/test_runtime_observation_boundary.py`) gains the check (ADR-045, ADR-071).
- Review step: the ADR-061 schema-reviewer pass runs on this sprint before the wave review.
- Tests:
  - legacy database gains the column (pattern shared_db.rs:1682);
  - rebuild keeps the column (team_roster_schema.rs:102);
  - `roster_write_through_production_path.rs`: register then update-member keeps the registration; load, register, save keeps the stored value (stale in-memory copy never overwrites it);
  - register, then `save_roster` with a stale copy carrying no registration through `WriteThroughRosterView`: the RAM master entry is still registered after the save and equals the stored value;
  - deterministic interleaving (roster_runtime.rs tests): a `FakeDurableRoster` whose `save_roster` reads its stored registrations, signals `read_done` over a oneshot and then blocks on a `resume` oneshot before returning; thread A calls `WriteThroughRosterView::save_roster` with a stale copy, the test waits for `read_done`, starts thread B calling `set_harness_session` and waits for B's `about_to_set` signal, then sends `resume`. After both join (each join bounded by an explicit timeout) the RAM master entry and the durable value both carry B's registration, in whichever order the two threads finished: the per-team write mutex makes B wait for A, and the map built from A's transaction never overwrites B's later write;
  - set on an unknown member returns false;
  - previous-consumer proof: a frozen 3.0.0 DDL set reads and writes after the column is added (pattern `pre_bk_ddl_set_reads_and_writes_after_hook_tables_created`);
  - register through I8 then read the RAM master roster entry: the entry carries the registration without a reload.

### Frozen compile-surface sites (w2_contract_storage)

Lists from `git grep -n "RosterStore for" 161a32609 -- crates` and `git grep -n "RosterMember {" 161a32609 -- crates`; exactly these sites, no others.

| break | sites | edit | owner |
|---|---|---|---|
| `RosterStore::set_harness_session` (no default body) | the 13 implementors: `SqliteRosterStore` roster_store.rs:40; `WriteThroughRosterView` roster_runtime.rs:264; `FakeDurableRoster` roster_runtime.rs:562; `SqlServerRosterStore` crates/atm-storage-sqlserver-proof/src/lib.rs:70; `DummyStore` atm-storage contract.rs:1189; atm-core test doubles ack/admission_tests.rs:399, doctor/mod.rs:1376, send_to.rs:544, service_runtime.rs:1248, team_admin.rs:516, team_admin/member_mutation.rs:840, team_admin/restore.rs:565; `CountingRosterStore` crates/atm-http-runtime/src/herdr_queue_wake/tests/mod.rs:3034 | add the method (the write-through view forwards it) and change `save_roster` to return `StoredHarnessSessions` (empty map, except `SqliteRosterStore` and `FakeDurableRoster`) | w2_contract_storage |
| `RosterMember.harness_session` field | `RosterMember {` literals: crates/atm-storage/src/contract.rs:1312; crates/atm-storage-rusqlite/src/lib.rs:3672, 4466, 4493; roster_runtime.rs:605; roster_store.rs:379 (the load constructor, which reads the column), 404, 1321, 1331, 1367; crates/atm-storage-rusqlite/tests/roster_write_through_production_path.rs:23; crates/atm-core/src/doctor/mod.rs:1549, 2517, 2926, 2936, 2946, 2956, 3022; crates/atm-runtime/src/doctor_projection.rs:430. (`HerdrRosterMember` in replacement_handler.rs and atm-herdr doctor_probe.rs is a different type and is not a site.) | `harness_session: None` (load constructor: read the column) | w2_contract_storage |

Owned paths: crates/atm-storage/src/contract/roster.rs, crates/atm-storage/src/contract.rs, crates/atm-storage-rusqlite/src/shared_db.rs (wave 2 edit: team_roster DDL + ensure_team_roster_columns only), team_roster_schema.rs, lib.rs (wave 2 edit: RosterMember test literals only), roster_store.rs, roster_runtime.rs, schema_version.rs, tests/roster_write_through_production_path.rs, crates/atm-storage-sqlserver-proof/src/lib.rs, boundaries/atm-storage/, boundaries/atm-storage-rusqlite/, .just/check_runtime_observation_boundary.py and its test, and the listed atm-core, atm-runtime and atm-http-runtime test-double and literal sites above as separate parts (crates/atm-core/src/team_admin/restore.rs: the `RosterStore` test double at :565 only, so the sprint's head compiles; the restore-time clear is w2_contract_core's).

## w2_contract_core (atm-core, atm-error): I5 types, I6, I7, I13 parser, I16 and core compile breaks

closure_type contract; target_boundary: atm-core delivery/protocol types + atm-error codes + direct-session config parser + doctor module + core compile breaks. Depends on w2_contract_storage (I1 types); parallel_safe with w2_records.

vertical_rationale: one interface change spanning atm-core and atm-error: the new error codes, the atm-core types that raise and carry them, the parser and the compile edits they force are one reviewable surface.

Owns the I5 request/response types only, I6, I7, I13 parser, I16, the restore-time registration clear and the core compile breaks. Moved out of this sprint to w2_http: `HttpRouteKind::SessionRegister`, `SESSION_REGISTER_PATH`, the `HTTP_ROUTE_SPECS` row, the envelope variants, the `HTTP_API_VERSION` bump, the message_handler decode arm and the route docs.

Commands: `cargo check --workspace --all-targets`, then clippy and tests for agent-team-mail-core and atm-error. Line budget 240 (see w2_contract_storage for the split).

This sprint does not close: the register route and handler (w2_http), the emitters and fallback (w2_bootstrap), the `atm register` command, the real codex-binary probe and the feature-level acceptance test (w2_cli), the RosterStore contract and schema (w2_contract_storage) and any doc edit under docs/ other than docs/atm-error-codes.md (w2_records).

```rust
// crates/atm-core/src/protocol.rs  (request/response types only; the route constant, HttpRouteKind::SessionRegister,
// HTTP_ROUTE_SPECS row, envelope variants and the HTTP_API_VERSION bump belong to w2_http)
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
// The wire body is the route-specific SessionRegisterRequest / SessionRegisterResponse JSON (ADR-033);
// w2_http adds the internal RequestEnvelope / ResponseEnvelope dispatch variants.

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

- I5 (types only): `HarnessSessionAnnouncement`, `SessionRegisterRequest` and `SessionRegisterResponse` in protocol.rs. The route, envelopes, version bump and the docs that define them (http-api.md row, openapi.yaml, openapi_surface_baseline.json) are w2_http's (ADR-033, REQ-P-HTTP-COMPAT-001).
- I6 rule (one function, `fn direct_session_target(member: &RosterEntry) -> Option<DirectSessionTarget>`, in delivery_policy.rs):
  - ClaudeCode: only when `cross_session_inbound == "accept"` and the registered socket file stem is numeric (the `<pid>.sock` naming is an observed assumption, observed live 2027-01-01 at /tmp/cc-socks/<pid>.sock, recorded in ADR-071); a non-numeric stem means no direct target.
  - CodexCli: always.
  - Returns None when the dispatch destination carries a chat_id (the configured backend is used, ADR-037).
  - Returns None for graft-backed members (roster harness hermes or python-graft): they keep the graft path (ADR-039).
  - Called when building every dispatch, the queue-replay rebuild (crates/atm-core/src/nudge_dispatch.rs) and the cron lifecycle target.
  - Existing target selection is unchanged, so a member with no tmux or herdr backend (and not graft-backed) still gets `direct` and its current QueuePull target.
  - The widened cron `emit` signature also changes `CronLifecycleNudgerAdapter` (crates/atm-http-runtime/src/cron_delivery.rs) and `RecordingCronLifecycleNudgeEmitter` (crates/atm-runtime-test-support/src/lib.rs); this sprint owns both.
- Restore-time clear (ADR-071 D1; atm-core behaviour, consumes w2_contract_storage:I8): `restore_team_with_roster_store` in crates/atm-core/src/team_admin/restore.rs, as the last step of the restore operation (after the inbox and task apply and after any roster write, so nothing later can resurrect it), calls `set_harness_session(team, member, None)` for each restored member. That clears the database column and the RAM entry in one step; a restored registration would point at a dead session. Backup copies the row unchanged and has no code. Test (restore.rs test module, recording double): the calls happen after the apply steps, one per restored member, and a RAM read after restore through the write-through store shows no registration while the database column is NULL. This sprint owns restore.rs's behaviour; the double's `set_harness_session`/`save_roster` signature edit at :565 is w2_contract_storage's separate part.
- I7: doctor/harness_session.rs, modelled on doctor/roster_names.rs:
  - `push_harness_session_warnings(team, roster, findings)` raises ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT for a ClaudeCode registration whose value is not "accept". Remediation: set `"crossSessionInbound": "accept"` in Claude Code settings and restart the session to re-register.
  - The codex binary probe result arrives through the existing doctor runtime-ports input: `RuntimeDoctorPorts` gains a plain-data field `codex_binary_probe: CodexBinaryProbe` (`NotProbed | Found | NotFound { searched: String }`) and raises ATM_WARNING_CODEX_BINARY_NOT_FOUND for `NotFound`, with a remediation that names `searched`. This sprint defines the type and the consumer side and sets `NotProbed` at every existing construction site; w2_cli computes the real probe (see w2_cli). `NotProbed` raises nothing.
- I16 (all new error codes, ADR-032, one owner): this sprint adds to crates/atm-error/src/codes.rs the codes raised by w2_http, w2_bootstrap and w2_cli, each with its catalog message and recovery text, its exit/HTTP class-table row (ADR-061 class-based outcomes, using an existing class) and its row in docs/atm-error-codes.md:
  - session-register caller mismatch (the existing PERMISSION class, HTTP 400; heartbeat has no caller-rejection class);
  - session-register over peer ingress (rejected by `require_local_ingress`, an existing class);
  - invalid session-register argument (socket_path not absolute, containing `..`, or whose file stem is not numeric; an existing invalid-argument class, HTTP 400);
  - Claude socket unavailable or write failed (includes a socket path that is a symlink, not a socket, or owned by another uid);
  - Claude pid not alive (or socket stem not a pid);
  - unsupported platform (Claude socket on Windows);
  - Codex stale session ("no rollout found");
  - Codex binary not found (names the source searched);
  - invalid Codex thread id (exit 2).
  w2_http, w2_bootstrap and w2_cli use w2_contract_core:I16 and construct no ad-hoc errors. A 1.18 consumer maps the new codes to `UnknownAtmErrorCode`; the ADR-061 D5 entry says so.
- Tests:
  - protocol round-trip of the request and response types (protocol.rs:618);
  - `direct_session_target` over the four registration cases, a non-numeric socket stem (None), a destination carrying a chat_id (None), and a hermes and a python-graft member (None);
  - cron `emit` and the recording double carry the `direct` argument;
  - the doctor warnings (the Claude warning remediation text includes the restart instruction), including `CodexBinaryProbe::NotFound` raising the codex warning and `NotProbed` raising nothing (doctor/mod.rs:2511 pattern);
  - each I16 code appears in the catalog and in docs/atm-error-codes.md with the class row.

### Direct-session config parser (I13 parser; ADR-006, REQ-CORE-CONFIG-001, REQ-DAEMON-CONFIG-001)

The `[claude_socket]`, `[codex_queue]` and `[codex] binary_path` parser lives once, in atm-core, in a new file crates/atm-core/src/config/direct_session.rs beside the existing config code (`mod` line in config/mod.rs). It stays in atm-core, not daemon-bootstrap, because the CLI doctor and the daemon both need the same parse; this is the recorded divergence from the `[herdr]` precedent (ADR-071 D4).

```rust
pub struct DirectSessionConfig {
    pub claude_socket_enabled: bool,          // [claude_socket] enabled, default true
    pub codex_queue_enabled: bool,            // [codex_queue] enabled, default true
    pub codex_binary: Option<PathBuf>,        // [codex] binary_path; None = "codex" on the PATH
}
impl DirectSessionConfig { pub fn parse(document: &str) -> Result<Self, Error>; }
```

It is a pure parse of the `.atm.toml` text (no file or env access). Invalid values in any of the three sections return a typed `Error`; a parse test per section asserts it (REQ-DAEMON-CONFIG-001). w2_bootstrap consumes it at daemon startup; the w2_cli doctor probe consumes it to resolve the searched codex binary. Neither reimplements it.

### Frozen compile-surface sites (w2_contract_core)

Lists from `git grep -n "BuiltInPostSendDispatch {" 161a32609 -- crates`, `git grep -n "CronLifecycleNudgeEmitter" 161a32609 -- crates`, `git grep -n "RuntimeDoctorPorts {" 161a32609 -- crates` and `git grep -n "PostSendEmissionPath" 161a32609 -- crates`; exactly these sites, no others. The prototype (which added the variants and the field) needed exactly these edits.

| break | sites | edit | owner |
|---|---|---|---|
| `BuiltInPostSendDispatch.direct` field | crates/atm-core/src/graft.rs:1360; crates/atm-core/src/send/hook.rs:55, 76, 93, 131 (real construction uses `direct_session_target`); crates/atm-graft/src/nudge_sink.rs:263; crates/atm-graft/src/runtime/mod.rs:1139; crates/atm-daemon-bootstrap/src/received_hook_selector.rs:934 (test helper literal); crates/atm-http-runtime/src/herdr_queue_wake/tests/mod.rs:1543; crates/atm-http-runtime/src/storage_and_nudge_router.rs:2731, 2820, 2831, 7008 | `direct: None` | w2_contract_core |
| new `PostSendEmissionPath::{ClaudeSocket, CodexQueue}` variants | no exhaustive match on the enum exists in crates/ (every reference at 161a32609 constructs or compares a variant; the prototype added the variants with no arm edit) | none; the variants are added to the enum only | w2_contract_core |
| cron `emit` gains `direct: Option<&DirectSessionTarget>` | `impl CronLifecycleNudgeEmitter for` TestNoopReceivedHookSelector (received_hook_selector.rs:87), ReplacementReceivedHookSelector (:351), DisabledReceivedHookSelector (:449): new parameter, body unchanged; the single call site crates/atm-http-runtime/src/cron_delivery.rs:103 passes the direct target; `RecordingCronLifecycleNudgeEmitter` crates/atm-runtime-test-support/src/lib.rs:720 records it | new parameter, no behaviour change in the selector (behaviour by w2_bootstrap) | w2_contract_core |
| `RuntimeDoctorPorts.codex_binary_probe` field | literals at crates/atm-core/src/doctor/mod.rs:924, crates/atm-runtime/src/storage_backends.rs:39, crates/atm-runtime/src/doctor_projection.rs:691 | `codex_binary_probe: CodexBinaryProbe::NotProbed` (real probe by w2_cli) | w2_contract_core |

`HttpRouteKind::SessionRegister` and the envelope variants are not added here, so they cause no break in this sprint (w2_http owns that break).

Owned paths: crates/atm-core/src/protocol.rs (types only), boundary/mod.rs and boundary/cron_lifecycle_nudge_emitter.rs (wave 2 edit), delivery_policy.rs, nudge_dispatch.rs, send/hook.rs, doctor/harness_session.rs, doctor/mod.rs (core part), doctor/team_scope.rs, config/direct_session.rs, config/mod.rs (mod line), crates/atm-error/src/codes.rs, docs/atm-error-codes.md, crates/atm-http-runtime/src/cron_delivery.rs, crates/atm-runtime-test-support/src/lib.rs, boundaries/atm-core/ (all but message-received-hook-emitter.toml), plus the frozen compile-edit sites above as separate parts.

## w2_http (atm-http-runtime): I5 route wiring, I9

closure_type boundary; target_boundary atm-http-runtime route handler. Depends on w2_contract_storage (I1, I8) and w2_contract_core (I5 types, I16).

vertical_rationale: the route is one vertical in two crates: the atm-core route table and envelopes (api.rs) and the atm-http-runtime handler that decodes and serves it; neither compiles usefully without the other.

Route wiring (moved here from the contract sprint): `pub const SESSION_REGISTER_PATH: &str = "/v1/atm/session/register"` and `HttpRouteKind::SessionRegister` with one `HTTP_ROUTE_SPECS` row (mirror HEARTBEAT_PATH) in crates/atm-core/src/api.rs; the `RequestEnvelope::SessionRegister` / `ResponseEnvelope::SessionRegister` internal dispatch variants; `HTTP_API_VERSION` "1.18.0" -> "1.19.0" in protocol.rs (that one constant and the two envelope-name arms only); the docs that define the route (ADR-033, REQ-P-HTTP-COMPAT-001): docs/atm-daemon/http-api.md (one row for POST /v1/atm/session/register), docs/atm-http-runtime/openapi.yaml (request and response schemas, 200 with `stored`, 400 caller mismatch (existing PERMISSION class) and invalid argument, error body `{code,message}`) and crates/atm/tests/openapi_surface_baseline.json.

Frozen arm sites (from `git grep -n "Heartbeat" 161a32609 -- crates`; each gains a SessionRegister arm and no others exist): crates/atm-core/src/api.rs:273, 309, 475, 544, 597; crates/atm-core/src/protocol.rs:951, 980; crates/atm-core/src/transport/testing.rs:128; crates/atm-http-runtime/src/message_handler.rs:406, 478, 674; the dispatch arm beside storage_and_nudge_router.rs:597 (through non_write_dispatch.rs); and crates/atm-architecture/tests/boundary_enforcement.rs.

Commands: `cargo check --workspace --all-targets`, then clippy and tests for atm-http-runtime, atm-architecture and agent-team-mail-core. Line budget 150 (120 for the handler plus the moved route wiring).

This sprint does not close: the emitters and fallback (w2_bootstrap), the `atm register` command and the end-to-end register-then-dispatch criterion (w2_cli), the type and error-code contract (w2_contract_storage, w2_contract_core), and the requirements docs (w2_records).

- Decode arm in message_handler.rs, dispatch arm in non_write_dispatch.rs, handler in a new `storage_and_nudge_router/session_register.rs`. storage_and_nudge_router.rs (wave 2 edit) gets one `mod` line and the dispatch arm, nothing else.
- The handler calls `require_local_ingress` (ADR-033, ADR-034): a register call arriving as `AuthenticatedIngress::Peer` is rejected with an I16 code. It authenticates the caller as in heartbeat (storage_and_nudge_router.rs:529), compares canonical names returned by the existing membership check (alias-aware, REQ-ROSTER-NAME-010) to require that `member` is the caller's own identity, and calls I8 through control_path_sync_bridge.run. The write updates the RAM master roster in the same step (I8). A caller mismatch returns the existing PERMISSION class (HTTP 400).
- Input validation before any write (the daemon later connects to the socket path): for a Claude announcement `socket_path` must be absolute, must contain no `..` component, and its file name must be `<digits>.sock` (numeric stem); anything else is rejected with the w2_contract_core:I16 invalid-argument code (HTTP 400) and nothing is stored. The `<pid>.sock` naming is an observed assumption (observed live 2027-01-01 at /tmp/cc-socks/<pid>.sock), recorded in ADR-071.
- Returns `stored=false` when there is no roster row; never creates a member. The session id is logged only. Errors use w2_contract_core:I16.
- Boundary test (ADR-059): add "session_register" to the residual set and `session_register.rs` to the scanned files in crates/atm-architecture/tests/boundary_enforcement.rs (wave 2 edit).
- Tests: mirror storage_and_nudge_router.rs:2910 for the stored case, the not-the-caller rejection (I16 PERMISSION code, HTTP 400), an `AuthenticatedIngress::Peer` call rejected with an I16 code, registering through an alias, the unknown-member case. Validation, one test each: a relative `socket_path`, a `socket_path` with a `..` component, and a non-numeric file stem are each rejected with the invalid-argument code and store nothing; an absolute `<digits>.sock` path is accepted. Register-then-dispatch moved to w2_cli. The previous-consumer test (ADR-061): a pinned 1.18 fixture for the route (a 1.18 client request and a 1.18 daemon response both still decode), the route-table row test and the openapi surface baseline check. The stored case asserts `registered_at` ends in `Z` (UTC, ADR-065).

## w2_bootstrap (atm-daemon-bootstrap): I10-I13 (loading and emitters)

closure_type boundary; target_boundary atm-daemon-bootstrap received-hook emitters. Depends only on w2_contract_core (I6, I13 parser, I16, the widened cron `emit` signature and the new `PostSendEmissionPath` variants). Line budget 450 stays: `DirectSessionConfig` and its parser, `DirectSessionTarget`, the `PostSendEmissionPath` variants and the `emit` signature live in w2_contract_core, which absorbs about 120 of the prototype's ~570 production lines. This sprint replaces the selector behaviour that w2_contract_core left unchanged.

Commands: `cargo clippy -p atm-daemon-bootstrap --all-targets -- -D warnings && cargo test -p atm-daemon-bootstrap`.

This sprint does not close: the `atm register` command, the register route, the doctor probe or any end-to-end path from registration to delivery (w2_cli), and the parser and config types (w2_contract_core).

Prototype-frozen owned files (from `git diff --stat bd1a5971b 161a32609`): received_hook_selector.rs (behaviour), received_hook_selector/direct_session_emitters.rs, direct_session_config.rs, lib.rs, Cargo.toml, src/bin/fake-codex.rs, tests/fake_codex_contract.rs, and the selector-constructor argument in herdr_lifecycle_tests.rs and test_support.rs. replacement_handler.rs is not edited.

```rust
// direct_session_config.rs (I13): a thin consumer, like herdr_config.rs:29. It reads $HOME/.atm.toml once at
// bootstrap and calls atm_core::config::DirectSessionConfig::parse (w2_contract_core). No second parser.
pub(crate) fn daemon_direct_session_config(env: &dyn EnvSource) -> Result<atm_core::config::DirectSessionConfig, Error>;

// direct_session_emitters.rs
pub(crate) struct DirectSessionReceivedHook {   // I12: the composite the selector returns when dispatch.direct is usable
    config: atm_core::config::DirectSessionConfig,
    tmux: TokioTmuxReceivedHook,
    herdr: HerdrReceivedHook,
    graft: PublishedGraftReceivedHook,
    queue_pull: PullPendingReceivedHook,
}
async fn post_claude_socket(socket_path: &Path, text: &str, deadline: RequestDeadline) -> Result<(), Error>; // I10
async fn run_codex_queue(binary: Option<&Path>, thread: &CodexThreadId, text: &str, deadline: RequestDeadline) -> Result<(), Error>; // I11

// crates/atm-daemon-bootstrap/src/test_support.rs (existing module, pub behind the existing `test-support` feature;
// w2_cli's crates/atm already dev-depends on atm-daemon-bootstrap with that feature): the one fake-codex lookup.
// Moved out of direct_session_emitters.rs's test module, which calls it too; no second copy exists.
/// The `fake-codex` target: parent of the `deps` directory of `std::env::current_exe()`, joined with
/// `fake-codex` + `std::env::consts::EXE_SUFFIX`. Returns an error naming the build command when absent.
pub fn fake_codex_binary() -> Result<std::path::PathBuf, String>;

// received_hook_selector.rs: one shared process helper used by run_tmux and run_codex_queue (no third copy)
async fn run_bounded_process(program: &OsStr, args: &[&OsStr], deadline: RequestDeadline) -> Result<ProcessExit, Error>;
/// Outcome of a child that exited within the budget: its exit status (read from the child handle, also after kill+reap) and captured stderr.
pub(crate) struct ProcessExit { pub status: std::process::ExitStatus, pub stderr: String }
```

- I10:
  - Before connecting, `symlink_metadata` (lstat) on `socket_path` must show a unix socket that is not a symlink and whose owner uid equals the daemon's uid (an in-crate `fn() -> u32` field set by the constructor, `libc::geteuid` in production, injectable in tests like `pid_alive`); otherwise the delivery is the I16 Claude-socket-unavailable error and takes the logged fallback. The path was validated at registration, but the file system can change afterwards.
  - Check the socket exists, parse the pid from the socket file stem (a non-numeric stem means no pid and the fallback), then check the pid is alive through one cfg-split `fn pid_alive(pid: u32) -> bool` (no daemon pid newtype exists in crates/, so the stem parses to a plain u32 inside the emitter) (unix: `libc::kill(pid, 0) == 0` or errno EPERM; windows: false). The emitter holds it as an in-crate `fn(u32) -> bool` field set by the constructor, so tests inject "not alive" (ADR-008; no pub item, no reliance on a reaped pid staying dead). The emitter also holds a private in-crate child-env field (empty in production, applied with `Command::envs`) so tests set FAKE_CODEX_MODE and FAKE_CODEX_RECORD per child (ADR-003, REQ-P-TEST-001, REQ-CORE-TEST-RUNTIME-001); no EnvGuard and no parent-env mutation.
  - `tokio::net::UnixStream::connect`, then write one line `{"type":"user","message":{"role":"user","content":<text>}}\n` with serde_json, then shutdown. All of it within the direct-attempt budget (below).
  - The text is the rendered nudge already in the dispatch, unchanged.
  - Platform scope (ADR-007, recorded in ADR-071): the Claude socket path is unix-only; on Windows the function returns the I16 unsupported-platform error and delivery takes the logged fallback. The Codex path (I11) is the same on macOS, Linux and Windows, and its tests run on all three.
- I11:
  - argv is `codex queue --thread <uuid> --message=<text>`: `--message=<text>` is one argv item, so a text starting with `-` is never parsed as an option; `--thread` and the uuid are separate items; no shell, no --resume.
  - Exit 1 with "no rollout found" on stderr maps to the I16 stale-session error; a spawn failure maps to the I16 binary-not-found error, naming the source searched.
  - `run_bounded_process` gives the child a piped stdin held open until it exits (prototype 161a32609 does this) and kills and reaps the child when the budget elapses (ADR-058 D10).
- I12:
  - `select_emitter` returns `&self.direct` when `dispatch.direct` is Some and that harness's switch is on; otherwise the existing match runs unchanged. The emitter path reads no store: the switch and the fallback come only from `DirectSessionConfig` fixed at bootstrap and from `dispatch.target`.
  - Budget: the direct attempt is capped at `min(remaining/2, 5s)` of the request deadline (ADR-035, ADR-041, ADR-058 D10); the fallback runs with the rest.
  - `DirectSessionReceivedHook::emit_received_message` tries the direct path. On any error it logs a warning (member, harness, error code) through the atm-observability facade (ADR-020) and calls the emitter the existing match would have chosen for `dispatch.target`, returning that emitter's PostSendEmissionPath.
  - On success it returns ClaudeSocket or CodexQueue. For a QueuePull member a direct success appends nothing to the QueuePull FIFO: the direct success is the handoff, consistent with the queue-replay rule below. A direct failure falls back to the existing QueuePull path, which appends as today.
  - Queue-replay rule (ADR-054): a direct success on a queue-replay dispatch is a successful handoff and re-arms or clears the pending marker exactly as the fallback's success does; a direct failure followed by fallback uses the fallback emitter's outcome for `requeue_pending` or `release_pending`. One replay test per rule.
  - The CronLifecycleNudgeEmitter impl follows the same order, using the new `direct` argument, and the direct target stays derived from the persisted creator's roster row (ADR-069).
- Cron lifecycle dispatches only (REQ-P-CRON-004, ADR-069 BK-9): a direct attempt that timed out or was killed yields `DeliveryReceipt` unknown with a typed `retry_cause` and no fallback, because the handoff may have happened. Fallback runs only on proven no-handoff failures: socket missing or connect refused, pid dead, binary not found, codex stale "no rollout found". Immediate and queue-replay dispatches keep the fallback-on-any-error rule above.
- I13 (loading): the two switches are independent, and turning one off changes only that harness. They are read once at bootstrap; a change takes effect on daemon restart (no SIGHUP reload; ADR-006 reload scope is unchanged, recorded in ADR-071).
- Boundaries and lint:
  - Add DirectSessionReceivedHook to the implementer list in boundaries/atm-core/message-received-hook-emitter.toml and to the accepted async implementer list in docs/atm-core/boundaries.md:361-366 (ADR-001); that file's owner for the wave is w2_bootstrap, and w2_contract_core does not touch it.
  - Add `io_owns` entries direct_session_socket_write and direct_session_process_spawn to replacement-bootstrap.toml, each with a note.
  - sc-lint.toml (separate part of this sprint): this sprint adds the entries its own code needs (the direct_session socket write and process spawn entries and the io_owns allowances) and leaves only the CLAUDE_CODE_MESSAGING_SOCKET `env_var_boundary` entry to w2_cli. Both sprints name their own part of sc-lint.toml in owned_paths; they edit different entries. This sprint's lint is clean at its own head.
  - Nothing new is needed for the fixed-sleep gate.
- Tests (deterministic):
  - Windows (cfg(windows) test, ADR-007): a `ClaudeSocket` target returns the I16 unsupported-platform code and the fake fallback emitter receives the dispatch.
  - Cron lifecycle: a direct attempt killed on deadline returns `DeliveryReceipt` unknown with a typed `retry_cause` and the fallback emitter receives nothing; each proven no-handoff failure (socket missing, pid dead, binary not found, stale) still falls back.
  - Socket: bind a tokio UnixListener in a tempdir, accept, read_line, assert the exact JSON. Fallback cases: a missing socket path, an injected not-alive pid check, a socket stem that is not a pid, and a dropped listener. Each asserts that the fake tmux or herdr emitter received the dispatch.
  - Socket file checks (unix), one test each: a symlink to a listening socket falls back and the listener receives nothing; a regular file at the path falls back; a socket whose owner uid differs from the injected daemon uid falls back. Each asserts the fake fallback emitter received the dispatch.
  - Codex: a `[[bin]] fake-codex` test-utils target records its argv to the path in FAKE_CODEX_RECORD and exits according to FAKE_CODEX_MODE: `ok`; `stale` (stderr "no rollout found", exit 1); `hang` (blocks on a stdin read, never sleeps). It is injected through `DirectSessionConfig.codex_binary` (parsed by the atm-core parser from a temp `.atm.toml`) (`env!("CARGO_BIN_EXE_fake-codex")`), and PATH is never changed; FAKE_CODEX_MODE and FAKE_CODEX_RECORD reach each child through the emitter's private child-env field, never the parent env. The `hang` case injects a short `RequestDeadline` and proves the child was killed and reaped from its exit status (not pid liveness); no sleeps. The fallback emitter still receives the dispatch inside the request deadline.
  - argv: one test with a message text starting with `-` (for example `--resume x`); fake-codex records argv and the test asserts the text arrives as the single item `--message=<text>` after `--thread <uuid>`.
  - Switches: each switch off means the fallback is used while the other harness is unaffected.
  - Replay: one test for direct success on a replay dispatch, one for direct failure then fallback outcome.
  - QueuePull member with a direct success: returns ClaudeSocket/CodexQueue and the FIFO has no record appended (the fake QueuePull sink receives nothing); with a direct failure the existing QueuePull append happens.
  - Config: the parse tests live with the parser in w2_contract_core. Here one test asserts that an invalid `.atm.toml` value returned by the atm-core parser is a typed daemon startup failure (REQ-DAEMON-CONFIG-001), and one that a missing file gives both switches on.

## w2_cli (atm): I14-I15, doctor probe producer, feature-level acceptance

closure_type integration; target_boundary atm CLI + SessionStart hook + doctor (end-to-end register path). Depends on w2_contract_storage (I1 `CodexThreadId::parse`), w2_contract_core (I5 types, I7 probe input, I13 parser, I16), w2_http (the register route) and w2_bootstrap (the emitters and switches), each as integration after layer. This sprint is the single owner of the feature-level acceptance criteria. Line budget 170 (140 for the command and hook plus about 30 for the probe producer).

vertical_rationale: integration sprint: the command (crates/atm), the hook script and the doctor probe producer are one user path; the doctor entry points live in the same crate.

This sprint does not close: the route handler and persistence (w2_http), the emitters and fallback (w2_bootstrap), the type, code and parser contract (w2_contract_storage, w2_contract_core), and the requirements docs (w2_records).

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
- A response with `stored=false` (no roster row for the member) prints one stderr warning naming the member and exits 0, so the SessionStart hook never fails.
- The messaging token is never read or stored.
- Missing `ATM_IDENTITY` or `ATM_TEAM` fails locally (non-zero exit, before any dispatch) and is checked before the socket check; the SessionStart hook ignores the exit code. The request field is `harness_session_id`.
- Env reader: register the CLAUDE_CODE_MESSAGING_SOCKET reader function in sc-lint.toml `env_var_boundary` (`boundary_reader_functions`), and add the allowlist entry in .just/check_env_var_boundary.py only if the cross-file rule needs it (SCB-ENV-001, ADR-055). This is the only sc-lint.toml entry w2_cli owns (separate part); w2_bootstrap adds its own entries for its own code. The edge w2_cli -> w2_bootstrap is integration after layer.
- I15:
  - Add a `--event session-start` mode to scripts/hooks/atm_queue_hook.py that calls `atm register --harness <h>` and ignores a non-zero exit, with tests in test_queue_hooks.py.
  - scripts/hooks/README.md documents the Claude and Codex SessionStart entries and points to the docs/user-documents setup page written by w2_records.
  - crates/atm/tests/cli_surface_baseline.json gains the `register` command.
- Doctor probe producer (I7, ANC-006 doctor): crates/atm/src/commands/doctor.rs (the entry at :145) and crates/atm/src/composition.rs (the loopback doctor path at :677) compute `CodexBinaryProbe` before calling `run_doctor_with_runtime_ports`: read `$HOME/.atm.toml` through `atm_core::config::DirectSessionConfig::parse` (w2_contract_core), resolve `[codex] binary_path` when set, else search `codex` on PATH, and pass `NotFound { searched }` (naming the binary path or "PATH") or `Found` in `RuntimeDoctorPorts.codex_binary_probe`. The daemon doctor worker (atm-runtime doctor_projection.rs) passes the ports through untouched and leaves `NotProbed`, so it needs no edit here (verified: the probe rides inside `RuntimeDoctorPorts`).
- Test entry wiring: the fake-codex bin is built by `cargo build -p atm-daemon-bootstrap --bin fake-codex --features test-support`. This sprint adds that command to the `test` recipe of the justfile, ahead of the manifest-defined suite, so the repo's test entry builds the bin. crates/atm/Cargo.toml already carries the dev-dependency on atm-daemon-bootstrap with `test-support` and is not edited.
- Tests:
  - clap parse (no `--as`, no `--team`);
  - Tests pass ATM_IDENTITY, ATM_TEAM, ATM_CHAT_ID and CLAUDE_CODE_MESSAGING_SOCKET into the `run_with_endpoint` seam as an explicit env map; no process-env mutation (ADR-003, REQ-P-TEST-001, REQ-CORE-TEST-RUNTIME-001);
  - missing ATM_IDENTITY or missing ATM_TEAM: non-zero exit before dispatch, and it is reported even when the socket variable is also missing;
  - run_with_endpoint (the existing heartbeat test seam, ADR-026: no new runtime root, lock or endpoint selection) against an isolated endpoint, for both harnesses and for the no-socket no-op;
  - run_with_endpoint against an endpoint whose response is `stored=false`: exit 0 and the stderr warning names the member;
  - run_with_endpoint against a 1.18 endpoint: exit 0 with the one warning and no request sent;
  - chat-id embedded in the identity is dropped with a log line;
  - ATM_CHAT_ID set is dropped with a log line (same case, second source).
  - Doctor probe through the real doctor entry point (`commands/doctor.rs`): a `[codex] binary_path` pointing at a missing file and a PATH without `codex` each raise ATM_WARNING_CODEX_BINARY_NOT_FOUND naming the searched source; a present binary raises nothing.
  - Feature-level composition test (crates/atm/tests/register_feature_acceptance.rs), the single owner of these criteria, against a real daemon-composition endpoint, as separate members (each its own test):
    - Platform gating: members (a) and (b), the stale-socket fallback and the `[claude_socket] enabled = false` switch-off test are `#[cfg(unix)]` (a Claude socket is unix-only, ADR-007). The Codex members, (c), and the `[codex_queue] enabled = false` switch-off test carry no cfg and run on macOS, Linux and Windows.
    - (a) Claude accept: `atm register --harness claude` with `crossSessionInbound` "accept", then a send to the member; a fake unix socket listener receives the exact JSON line `{"type":"user","message":{"role":"user","content":<text>}}`.
    - (b) Claude non-accept: register with `crossSessionInbound` not "accept"; a doctor run raises ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT; a send falls back to the member's configured backend (fake tmux or herdr emitter receives the dispatch) and the fake socket receives nothing.
    - (c) Codex valid thread: `atm register --harness codex` with a valid thread UUID, then a send; the fake-codex bin (path injected through `[codex] binary_path` in the temp `.atm.toml`; PATH never changed) records the exact argv `codex queue --thread <uuid> --message=<text>`.
    - Switch-off fallback: with `[claude_socket] enabled = false` (and separately `[codex_queue] enabled = false`) a send to the registered member takes the configured backend and the fake socket or fake-codex receives nothing.
    - Stale-socket fallback: the registered socket file is removed (and separately its listener dropped) before the send; the send falls back to the configured backend.
    - With no `[claude_socket]` / `[codex_queue]` sections both switches default on (covered by members (a) and (c) running with no sections).
    - The fake-codex bin is found through `atm_daemon_bootstrap::test_support::fake_codex_binary()` (parent of the `deps` directory of `current_exe()` plus `EXE_SUFFIX`), the one lookup helper, exposed from atm-daemon-bootstrap under its existing `test-support` feature, which crates/atm already enables as a dev-dependency; this sprint writes no second lookup. When it is absent the test fails hard with a message that names the build command `cargo build -p atm-daemon-bootstrap --bin fake-codex --features test-support`; it never skips.
    - Every await under `tokio::time::timeout`; no sleeps; child env through the emitter's private field, never the parent env.

## Prototype

Prototype branch `scratch/phase-by-wave-2-direct-session`: I10, I11 and I12 against fakes, which is where the design risk is. The other items mirror existing heartbeat, column and doctor code cited above.

Built at `161a32609`: I10-I13 and `DirectSessionTarget`, about 570 production and 540 test lines (estimated by hand). Clippy is clean, the core and bootstrap tests pass, the direct_session tests passed 15/15 on three runs, and the nudge-taxonomy check passes. Findings the sprints adopt:

- `CodexThreadId` validates the 8-4-4-4-12 hex UUID form, and serde re-validates it.
- The emitters return a private typed `DirectSessionError`: SocketMissing, SessionProcessDead, SocketUnsupported (non-unix), SocketIo, CodexBinaryNotFound, CodexStaleSession, CodexFailed, Process, Deadline. The composite logs it with `tracing::warn!`, which reaches the facade through the atm-observability `TracingBridgeLayer`. The sprint maps each `DirectSessionError` variant onto the w2_contract_core:I16 `AtmErrorCode` entries (socket unavailable or write failed, pid not alive, unsupported platform, Codex stale, Codex binary not found); it constructs no ad-hoc errors.
- One bounded spawn helper serves tmux and codex. It holds `ChildStdin` open, so the hang mode never sees EOF, and it captures stderr to detect "no rollout found". On timeout the child is killed and reaped.
- `fake-codex` is a `[[bin]]` with `required-features = ["test-support"]`, enabled by a self dev-dependency. The integration test `tests/fake_codex_contract.rs` pins the fake's ok and stale modes, and it also makes sure the bin is built. Unit tests find the bin through the helper below. `FAKE_CODEX_MODE` was set through `EnvGuard` in the prototype; the sprint replaces that with the emitter's private child-env field (no EnvGuard, no parent-env mutation).
- The existing emitter match is extracted into `existing_emitter()`, which the selector and the composite share, so there is no second copy of the match.
- Correction for w2_bootstrap: the hang test must prove reaping from the child handle's exit status, not from pid liveness, because a reused pid would make that check wrong. The hang test stays bounded by a deadline that always expires. It has no sleeps, and its outcome does not depend on load.

