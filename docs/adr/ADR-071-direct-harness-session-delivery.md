# ADR-071 — Direct Harness Session Delivery For Claude Code And Codex

| Field | Value |
| --- | --- |
| ID | ADR-071 |
| Status | Accepted (phase by, approved by Rand) |
| Date | 2026-12-31 |
| Scope | `atm register`, the daemon route `/v1/atm/session/register`, the `team_roster.harness_session_json` column, the daemon's Claude Code socket and Codex queue delivery paths, their fallback, their global switches and their `atm doctor` checks |
| Relates to | ADR-054 (frozen `nudge` identifier list; amended below), ADR-058 (herdr backend), ADR-061 (schema versioning), ADR-069 (cron lifecycle deliveries), ADR-019 §6 (amended below), ADR-045 (exception below), ADR-023 and ADR-037 (caller identity), ADR-007 (platform scope), ADR-012, ADR-006, ADR-027 and ADR-042 (client/daemon compatibility), ADR-035 and ADR-041 (delivery deadline), ADR-018 §4, ADR-033 and ADR-034 (ingress), ADR-037 and ADR-039 (identity and graft sessions), ADR-069 BK-9; REQ-DAEMON-PLATFORM-001, REQ-DAEMON-PLATFORM-002, REQ-DAEMON-CONFIG-001, REQ-P-CRON-004; REQ-CORE-RUNTIME-002 and REQ-CORE-RUNTIME-004 (exception below), REQ-P-RUNTIME-001, REQ-ATM-CMD-002, REQ-P-PLATFORM-002; phase-by anchors ANC-002 to ANC-009; bead atm-338w |

## Context

ATM reaches a Claude Code or Codex session only by typing into its terminal
through tmux or herdr. That requires the session to run inside a tmux pane or
a herdr workspace that ATM can address, and it breaks when the pane target is
stale. Both harnesses now expose a direct inbound path: Claude Code accepts one
JSON user message on the unix socket named by `CLAUDE_CODE_MESSAGING_SOCKET`
when its `crossSessionInbound` setting is `accept`, and Codex (codex-cli
0.180.0) accepts `codex queue --thread <uuid> --message=<text>`, which delivers
at the thread's next idle point.

The problem: ATM has no record of which socket or Codex thread belongs to which
team member, so it cannot use these paths.

Forces:
- The daemon must learn the session at session start, from the harness's own
  SessionStart hook, and a restarted session gets a new socket or thread.
- Members keep their tmux or herdr backend; a harness change can break the
  direct path at any time, so it must be possible to turn it off per harness
  without a release.
- The roster write path (`save_roster`) rewrites a whole team; a daemon-side
  registration must not race or clobber CLI roster edits.
- New production identifiers must not contain `nudge` (ADR-054 frozen list,
  `scripts/check-nudge-taxonomy.py`).

Rand's rulings (verbatim, phase-by anchors):
- ANC-002: "daemon would post"
- ANC-003: "we should post http message on session start to the atm-daemon coorelating sesion-id, socket, atm-identity and atm-team."; "we should also support cli, which would make the transition easier."
- ANC-004: "I was thinking we would just use normal nudge text"
- ANC-005: "I think we should fall-back to herdr or tmux."; "we could also add this as a new column in the roster, then herdr would still be included."; "if the socket exists and the permission flag is enabled and the socket is registered, wouldn't we just use it always?"
- ANC-006: "\"crossSessionInbound\": \"accept\" would be read by doctor and agents told to enable it IF they have team members that are set up for this mode."
- ANC-007: "I feel like we need to release the feature, then work on the wheel in the next phase.  we should look at similar features on codex and neon in the next wave as well."
- ANC-008: "we can set a global disable for the feature in atm config, just in case there is a bug and we need to turn it off.  i.e. if claude code api changes it might break until we can fix it."; "Make sure the feature can be disabled globally for Claude/codex independently"
- ANC-009: "complete /hexide-bd-planning for phase-by for both Claude and codex including /plan-hardening and quality-mgr review"

## Decision

### D1. Session registration
`atm register --harness claude|codex` is called from the harness's SessionStart
hook. It takes identity and team from `ATM_IDENTITY` and `ATM_TEAM` only (no
`--as`, no `--team`; ADR-023), and POSTs them with the harness session id to the
daemon route `/v1/atm/session/register` (HTTP API 1.19.0). Claude Code adds the
socket path from `CLAUDE_CODE_MESSAGING_SOCKET` and the `crossSessionInbound`
value; Codex adds the session UUID. The harness session id is opaque metadata:
it is logged, never stored as an address and never used for addressing or
queries (ADR-037). The wire field is `harness_session_id`; it is neither an
ADR-037 chat-id nor an ADR-039 session binding. The route is local-only: the
handler calls `require_local_ingress`, and `AuthenticatedIngress::Peer` is
rejected with a typed error code (ADR-033, ADR-034). A caller that is not the
named member gets the existing PERMISSION class (HTTP 400). If the resolved caller carries a chat-id, the registration
applies to the base member and the chat-id is dropped with a log line.

`atm register` follows the normal daemon auto-start (REQ-P-RUNTIME-001); the
hook script ignores a non-zero exit so the session never blocks. The command
first checks the daemon's advertised `HTTP_API_VERSION` (ADR-027 schema-verified
connection, ADR-042 capability gate): against a daemon older than 1.19.0 it
exits 0 with one stderr warning. If the daemon answers `stored=false` (no roster
row for the member), `atm register` prints one stderr warning naming the member
and exits 0, so the SessionStart hook never fails.

The daemon validates a Claude announcement before any write: `socket_path` must
be absolute, must contain no `..` component, and its file name must be
`<digits>.sock` (numeric stem). Anything else is rejected with a new
invalid-argument error code (HTTP 400, added with the other codes in the
contract sprint) and nothing is stored. The `<pid>.sock` naming is an observed
assumption, not a documented Claude Code contract: it was observed live on
2027-01-01 at `/tmp/cc-socks/<pid>.sock`. A registration whose stem is not
numeric yields no direct target, so the member uses its configured backend.

The daemon stores routing data only, in one nullable roster column,
`team_roster.harness_session_json` (storage schema 3.1.0, an additive minor
bump under ADR-061): for Claude Code `{socket_path, cross_session_inbound,
registered_at}`, for Codex `{thread, registered_at}` (`thread` is a
`CodexThreadId`, a validated text UUID). No pid and no Claude session id is
persisted; the pid is derived from the socket file stem at delivery time.
Each SessionStart replaces the member's previous registration.

The registration is one typed write through the single SQLite writer
(ADR-ATM-RUSQLITE-002) for one row, and updates the daemon's RAM master roster
in the same write-through step, so a dispatch after registration sees the
direct target without a restart. `save_roster` preserves the stored
`harness_session_json` of the existing row and never writes a stale in-memory
copy. The durable save returns the registrations it read inside its writer
transaction, and the write-through view builds the RAM replacement roster from
those (never from RAM), under a per-team write mutex that `set_harness_session`
also takes, so a concurrent CLI roster edit or registration cannot clobber or
resurrect a registration in the database or in RAM. A roster restore clears the
column and the RAM entry as the last step of the restore operation (atm-core
behaviour); a backup copies the row unchanged.

### D2. Delivery
The ATM daemon on the member's host delivers the normal notification text, with
no extra prefix, for immediate, queue-replay and cron lifecycle deliveries.
- Claude Code: one JSON line
  `{"type":"user","message":{"role":"user","content":<text>}}` written to the
  registered unix socket. This path is used only when the member is registered,
  the registered `crossSessionInbound` is `"accept"`, the socket file exists,
  an lstat of it shows a unix socket that is not a symlink and is owned by the
  daemon's uid, and the registered pid is alive. The pid is parsed from the
  socket file stem at delivery time; a non-numeric stem means no direct target.
  Any failed check takes the logged fallback.
- Codex: `codex queue --thread <uuid> --message=<text>`, without `--resume`. The text is one `--message=` argv item, so a text starting with `-` is never read as an option.

For cron lifecycle dispatches only (REQ-P-CRON-004, ADR-069 BK-9), a direct
attempt that timed out or was killed may already have handed off, so the
receipt is `DeliveryReceipt` unknown with a typed `retry_cause` and no fallback
runs. Fallback on a cron lifecycle dispatch happens only after a proven
no-handoff failure: socket missing or connect refused, pid dead, binary not
found, or Codex stale "no rollout found".

The direct attempt is capped at `min(remaining/2, 5s)` of the request's
remaining budget (ADR-035, ADR-041, ADR-058 D10), so the fallback always keeps
time to run. The emitter path reads no store: the switch and the fallback come
only from the bootstrap `DirectSessionConfig` and `dispatch.target`. A direct
success returns `ClaudeSocket` or `CodexQueue`. On a direct success for a
QueuePull member nothing is appended to the QueuePull FIFO: the direct success
is the handoff, the same rule as queue replay, so the member is not delivered
the same message twice. A direct failure falls back to the existing QueuePull
path, which appends as today. Logging goes through the `atm-observability`
facade (ADR-020).

### D3. No opt-in; logged fallback
There is no per-member opt-in. When the direct path is not usable, or the socket
write or `codex queue` spawn fails, the daemon delivers through the member's
configured herdr or tmux backend and logs the failure; the fallback is never
silent.

### D4. Two independent global switches
`$HOME/.atm.toml` carries `[claude_socket] enabled` and `[codex_queue] enabled`
(plus `[codex] binary_path`) as sections that are not ATM-owned `[atm]` config.
`atm-core` owns the pure parser (`config/direct_session.rs`,
`DirectSessionConfig::parse`, no file or env access); daemon-bootstrap reads
`$HOME/.atm.toml` once at startup and consumes it, and the CLI doctor consumes
it to resolve the searched codex binary. This diverges from the `[herdr]`
precedent, whose parser lives in daemon-bootstrap only, because both the CLI
doctor and the daemon need the same parse and a second parser would drift.
Both default to on. An invalid value in any of the three sections is a typed daemon startup failure (REQ-DAEMON-CONFIG-001). Turning one off sends those
members through their herdr or tmux backend and does not affect the other.

### D5. Doctor checks
`atm doctor` warns when a Claude Code registration's `crossSessionInbound` is
not `accept` (remediation: set `"crossSessionInbound": "accept"` in Claude Code
settings and restart the session to re-register), and when the codex binary is
not found.

### D6. Out of scope
A published SessionStart wheel for Claude, Codex and other harnesses, and
Antigravity (Neon) delivery, are next phase. The legacy `atm internal-nudge`
command stays tmux-only.

### D7. Naming
New production identifiers for this feature do not contain the word `nudge`
(ADR-054 frozen list).

## Rejected alternatives

- **Keep tmux and herdr as the only delivery paths.** Rejected: they need an
  addressable pane or workspace and break on stale targets; the direct paths
  need neither.
- **A per-member opt-in flag.** Rejected by Rand (ANC-005): a registered,
  existing, `accept`-ing socket should always be used; an opt-in adds a setting
  with no safety gain, since fallback already covers failure.
- **One global switch for both harnesses.** Rejected by Rand (ANC-008): a Claude
  Code change must be disabled without losing Codex delivery, and the reverse.
- **A prefixed or separate message format.** Rejected by Rand (ANC-004): the
  normal text keeps one template set for every backend.
- **`codex queue --resume`.** Rejected: queueing alone delivers at the next idle
  point, and a failed resume only warns while the command still succeeds, so it
  adds no error detection.
- **Storing the registration through `save_roster` or a separate table.**
  Rejected: `save_roster` rewrites the whole team and races CLI edits; a
  separate table adds a second member key to keep in step. One nullable column
  written per row keeps the registration beside the member's tmux/herdr backend
  (ANC-005) without either cost; `save_roster` only preserves the column.
- **Persisting the Claude session id and pid.** Rejected: REQ-CORE-RUNTIME-002
  keeps both out of SQLite. The pid is derived from the socket file stem when
  needed.

### Exceptions and amendments

- **REQ-CORE-RUNTIME-002 and REQ-CORE-RUNTIME-004, ADR-045.** This ADR is the
  named exception: the registration is durable routing data (socket path,
  `crossSessionInbound`, Codex thread), never `RuntimeMemberState`, and is not
  telemetry ingress. It adds no session id or pid to SQLite. The exception is
  recorded in `docs/requirements.md` §22.1, with a boundary record and a
  regression test through `.just/check_runtime_observation_boundary.py`.
- **Socket naming assumption.** The `<pid>.sock` file naming (numeric stem) is
  an observed assumption, observed live on 2027-01-01 at
  `/tmp/cc-socks/<pid>.sock`. Registration rejects other names and the
  delivery path falls back when the stem is not numeric.
- **ADR-045 liveness pid.** The Claude liveness check uses a pid parsed from the registered socket file name at delivery time. It is not ADR-045 telemetry pid or `RuntimeMemberState`, and is the one pid-based delivery input this exception allows.
- **ADR-054.** Supersedes ADR-054:410-412 for Codex (a daemon-side Codex
  delivery path now exists). Direct-target selection happens outside
  `classify_delivery_channel`, which stays the sole owner of the member's
  configured channel. ADR-054 BK-14 is extended with the new
  `PostSendEmissionPath` variants `ClaudeSocket` and `CodexQueue`, the widened
  `rebuild_received_hook_dispatch` and `BuiltInPostSendDispatch` (new `direct`
  field), and the cron lifecycle `emit` signature (new `direct` argument).
  ADR-054:393-399 is also amended: the selector chooses `ClaudeSocket` or
  `CodexQueue` ahead of the classifier's channel, and the classifier still owns
  the configured channel that is used for fallback.
- **ADR-019 §6.** The direct-session emitters join the receiver-side handoff
  list, and daemon-owned harness session registration is in scope (ADR-019 said
  it was not required, not that it was forbidden).
- **ADR-061.** D5 (HTTP 1.19.0) and D6 (storage 3.1.0) entries are recorded in
  ADR-061 by this phase. The D5 entry lists the new error codes, and a 1.18
  consumer maps them to `UnknownAtmErrorCode`.
- **Platform scope (ADR-007, REQ-P-PLATFORM-002).** The Claude Code socket path
  is unix-only (macOS, Linux): Claude Code's verified transport is a unix
  socket. On Windows the daemon returns a typed unsupported error and uses the
  logged fallback (ADR-007 exception for this path only), and the user
  documentation says so. The Codex queue path behaves the same on macOS, Linux
  and Windows.
- **ADR-018 §4.** `HarnessSessionAnnouncement`, the request-side value, is the
  canonical `HarnessSessionRegistration` minus `registered_at`, because the
  client must not supply `registered_at`; the daemon stamps it. This is an
  accepted exception to ADR-018 §4.
- **REQ-DAEMON-PLATFORM-001 and REQ-DAEMON-PLATFORM-002.** The Claude socket
  path is unix-only, Windows returns a typed unsupported error, and the
  emitter holds a cfg-split `pid_alive`. `docs/atm-daemon/requirements.md` is
  amended with this exception in the same phase.
- **ADR-012.** The Codex thread id is a validated text UUID (`CodexThreadId`),
  not a message identity; no uuid crate is added.
- **Switch reload (ADR-006).** The two switches are read at daemon start; a
  change takes effect on daemon restart. SIGHUP reload scope is unchanged.

## Consequences

Positive:
- Sessions outside tmux or herdr, or with stale pane targets, still receive
  ATM deliveries, including queue replay and cron lifecycle deliveries.
- Herdr or tmux stays the fallback, so a broken direct path degrades to today's
  behaviour, with a log entry instead of a lost delivery.
- Each harness path can be switched off alone, without a release.

Negative:
- Users must add a SessionStart hook per harness, and set Claude Code's
  `crossSessionInbound` to `accept`, until the next-phase wheel absorbs this.
- The design depends on undocumented harness surfaces (Claude Code's messaging
  socket and JSON line, `codex queue`) that may change without notice.
- The storage schema (3.1.0) and HTTP API (1.19.0) each gain a governed
  version bump, with schema review under ADR-061.
- A registration goes stale when a session exits; each delivery pays a socket
  or pid check, or a failed `codex queue` spawn, before falling back.
