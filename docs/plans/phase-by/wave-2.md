# Phase by wave 2 design: direct harness session delivery (Claude Code socket, Codex queue)

Base: origin/develop f32c39031. Records: ADR-071 (this phase), ADR-061 (schema bumps), ADR-054 (naming), ADR-058 (herdr contract unchanged). Surface maps with file:line references: claude-surfaces.json and codex-surfaces.json.
Every sprint: fix and test in the same commit; tests are deterministic (no sleeps, no timing); no production identifier contains "nudge" (scripts/check-nudge-taxonomy.py); no pub item exists only for tests; `cargo clippy --all-targets -- -D warnings` and `cargo test -p <crate>`.

## w2_storage (atm-storage, atm-storage-rusqlite): I1-I4

```rust
// crates/atm-storage/src/contract/roster.rs
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum HarnessSessionRegistration {
    ClaudeCode {
        session_id: String,
        socket_path: std::path::PathBuf,
        pid: u32,
        /// Value of the session's `crossSessionInbound` setting at registration, verbatim ("" when unset).
        cross_session_inbound: String,
        registered_at: IsoTimestamp,
    },
    CodexCli {
        /// Codex session UUID; validated as a UUID at decode.
        thread: uuid::Uuid,
        registered_at: IsoTimestamp,
    },
}

pub struct RosterMember {
    // ...existing fields...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session: Option<HarnessSessionRegistration>,   // I1
}
```

- I2: add the nullable column `harness_session_json TEXT` in three places: the team_roster DDL (shared_db.rs:74), `ensure_team_roster_columns` (shared_db.rs:798, one ensure_column call) and the rebuild staging DDL (team_roster_schema.rs:20, plus its explicit column copy list). load_roster and save_roster round-trip the field, so `atm teams update-member` keeps the registration.
- I3: STORAGE_SCHEMA_VERSION goes from "3.0.0" to "3.1.0" (additive, ADR-061 minor).
- I4: `fn set_harness_session(conn, team: &TeamName, agent: &AgentName, reg: Option<&HarnessSessionRegistration>) -> Result<bool, Error>` is a single `UPDATE team_roster SET harness_session_json=?3 WHERE team_name=?1 AND agent_name=?2`. It returns false when no member row matches, and never calls save_roster.
- Tests:
  - legacy database gains the column (pattern shared_db.rs:1682);
  - rebuild keeps the column (team_roster_schema.rs:102);
  - register then update-member keeps the registration (roster_write_through_production_path.rs);
  - set on an unknown member returns false.

## w2_core (atm-core, atm-error): I5-I8

```rust
// crates/atm-core/src/api.rs
pub const SESSION_REGISTER_PATH: &str = "/v1/atm/session/register";
// HttpRouteKind::SessionRegister + one HTTP_ROUTE_SPECS row (mirror HEARTBEAT_PATH)

// crates/atm-core/src/protocol.rs  (HTTP_API_VERSION "1.18.0" -> "1.19.0")
pub struct SessionRegisterRequest {
    pub team: TeamName,
    pub member: AgentName,
    pub registration: HarnessSessionRegistration,
}
pub struct SessionRegisterResponse { pub stored: bool }
// RequestEnvelope::SessionRegister(SessionRegisterRequest), ResponseEnvelope::SessionRegister(SessionRegisterResponse)

// crates/atm-core/src/boundary/mod.rs
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectSessionTarget {
    ClaudeSocket { socket_path: PathBuf, pid: u32 },
    CodexQueue { thread: uuid::Uuid },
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

// I8, RosterStore trait
fn set_harness_session(&self, team: &TeamName, member: &AgentName,
                       reg: Option<HarnessSessionRegistration>) -> Result<bool, Error>;
```

- I6 rule (one function, `fn direct_session_target(member: &RosterEntry) -> Option<DirectSessionTarget>`, in delivery_policy.rs):
  - ClaudeCode: only when `cross_session_inbound == "accept"`.
  - CodexCli: always.
  - Called when building every dispatch, the queue-replay rebuild (nudge_dispatch.rs) and the cron lifecycle target.
  - Existing target selection is unchanged, so a member with no tmux or herdr backend still gets `direct` and its current QueuePull or Graft target.
- I7: doctor/harness_session.rs, modelled on doctor/roster_names.rs:
  - `push_harness_session_warnings(team, roster, findings)` raises ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT for a ClaudeCode registration whose value is not "accept". Remediation: set `"crossSessionInbound": "accept"` in Claude Code settings.
  - The codex binary probe result arrives through the existing doctor runtime-ports input and raises ATM_WARNING_CODEX_BINARY_NOT_FOUND, with a remediation that names the searched source.
- Tests:
  - protocol round-trip (protocol.rs:618);
  - `direct_session_target` over the four registration cases;
  - the doctor warnings (doctor/mod.rs:2511 pattern).

## w2_http (atm-http-runtime): I9

- Decode arm in message_handler.rs, dispatch arm in non_write_dispatch.rs, handler in a new `storage_and_nudge_router/session_register.rs`. The router file gets one `mod` line and nothing else.
- The handler authenticates the caller as in heartbeat (storage_and_nudge_router.rs:529), requires that `member` is the caller's own identity, and calls I8 through control_path_sync_bridge.run.
- Returns `stored=false` when there is no roster row; never creates a member.
- Tests: mirror storage_and_nudge_router.rs:2910 for the stored case, the not-the-caller rejection and the unknown-member case.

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
async fn post_claude_socket(socket_path: &Path, pid: u32, text: &str, deadline: RequestDeadline) -> Result<(), Error>; // I10
async fn run_codex_queue(binary: Option<&Path>, thread: Uuid, text: &str, deadline: RequestDeadline) -> Result<(), Error>; // I11

// received_hook_selector.rs: one shared process helper used by run_tmux and run_codex_queue (no third copy)
async fn run_bounded_process(program: &OsStr, args: &[&OsStr], deadline: RequestDeadline) -> Result<ProcessExit, Error>;
```

- I10:
  - Check `socket_path` exists, then check the pid is alive (`libc::kill(pid, 0) == 0`, or errno EPERM).
  - `tokio::net::UnixStream::connect`, then write one line `{"type":"user","message":{"role":"user","content":<text>}}\n` with serde_json, then shutdown. All of it within `deadline`.
  - The text is the rendered nudge already in the dispatch, unchanged.
  - Non-unix builds: the function returns an unsupported error, so delivery always falls back.
- I11:
  - argv is `codex queue --thread <uuid> --message <text>`: separate argv items, no shell, no --resume.
  - Exit 1 with "no rollout found" on stderr maps to a typed stale-session error; a spawn failure maps to binary-not-found, naming the source searched.
- I12:
  - `select_emitter` returns `&self.direct` when `dispatch.direct` is Some and that harness's switch is on; otherwise the existing match runs unchanged.
  - `DirectSessionReceivedHook::emit_received_message` tries the direct path. On any error it logs a warning (member, harness, error code) and calls the emitter the existing match would have chosen for `dispatch.target`, returning that emitter's PostSendEmissionPath.
  - On success it returns ClaudeSocket or CodexQueue.
  - The CronLifecycleNudgeEmitter impl follows the same order, using the new `direct` argument.
- I13: the two switches are independent, and turning one off changes only that harness.
- Boundaries and lint:
  - Add DirectSessionReceivedHook to the implementer list in boundaries/atm-core/message-received-hook-emitter.toml.
  - Add `io_owns` entries direct_session_socket_write and direct_session_process_spawn to replacement-bootstrap.toml, each with a note.
  - Nothing new is needed for the fixed-sleep gate.
- Tests (deterministic):
  - Socket: bind a tokio UnixListener in a tempdir, accept, read_line, assert the exact JSON. Fallback cases: a missing socket path, a dead pid (a pid taken from a child that was spawned and then waited on), and a dropped listener. Each asserts that the fake tmux or herdr emitter received the dispatch.
  - Codex: a `[[bin]] fake-codex` test-utils target records its argv to the path in FAKE_CODEX_RECORD and exits according to FAKE_CODEX_MODE (ok, or stale: stderr "no rollout found", exit 1). It is injected through `DirectSessionConfig.codex_binary` (`env!("CARGO_BIN_EXE_fake-codex")`), and PATH is never changed.
  - Switches: each switch off means the fallback is used while the other harness is unaffected.
  - Config parsing follows herdr_config.rs:84.

## w2_cli (atm): I14-I15

```rust
// crates/atm/src/commands/register.rs (mirror internal_heartbeat.rs:1-105, incl. run_with_endpoint seam)
#[derive(clap::Args)]
pub struct RegisterCommand {
    #[arg(long, value_enum)] harness: RegisterHarness,   // claude | codex
    #[arg(long = "as")] identity: Option<String>,
    #[arg(long)] team: Option<String>,
}
```

- Claude:
  - The socket comes from CLAUDE_CODE_MESSAGING_SOCKET, and the pid is the socket file stem.
  - session_id and `crossSessionInbound` come from the SessionStart stdin JSON (`session_id`) and Claude settings (`~/.claude/settings.json`, then the project's `.claude/settings.json`, then `.claude/settings.local.json`; the last one found wins).
  - Without the socket variable the command exits 0 and does nothing.
- Codex: session_id comes from the stdin JSON and must parse as a UUID; a value that does not parse exits 2 with a typed error.
- Identity and team: resolve_cli_mutation_caller_context_with_overrides; never .atm.toml.
- Missing daemon: exit 0, like heartbeat.
- The messaging token is never read or stored.
- Add the allowlist entry for CLAUDE_CODE_MESSAGING_SOCKET in .just/check_env_var_boundary.py.
- I15:
  - Add a `--event session-start` mode to scripts/hooks/atm_queue_hook.py that calls `atm register --harness <h>`, with tests in test_queue_hooks.py.
  - scripts/hooks/README.md documents the Claude and Codex SessionStart entries, `"crossSessionInbound": "accept"`, and the `[claude_socket]`, `[codex_queue]` and `[codex]` settings.
- Tests:
  - clap parse;
  - run_with_endpoint against an isolated endpoint, for both harnesses and for the no-socket no-op.

## Prototype

Prototype branch `scratch/phase-by-wave-2-direct-session` (the commits are listed below once built): I10, I11 and I12 against fakes, which is where the design risk is. The other items mirror existing heartbeat, column and doctor code cited above.
