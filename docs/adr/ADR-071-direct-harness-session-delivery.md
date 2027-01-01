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

Rand's rulings (ANC-002 to ANC-009) are quoted verbatim in docs/plans/phase-by/anchors.md.

## Decision

### D1. Session registration and identity

`atm register --harness claude|codex` reports the harness SessionStart input;
`ATM_IDENTITY` and `ATM_TEAM` identify the member and team, with no `--as` or
`--team` override. The agent-invoked `atm register` form obtains the session ID
from `CLAUDE_CODE_SESSION_ID` or `CODEX_THREAD_ID`. The request to the local-only
`POST /v1/atm/session/register` carries the team, member, and a typed harness
report (session ID, harness, launch kind, optional pid and product marker), plus
the optional Claude socket and `crossSessionInbound` value. The product marker is
display-only. A chat-qualified caller is registered as its base member.

Local ingress resolves the requested roster member, including its alias; it does
not carry a separate authenticated caller identity and therefore cannot reject a
caller/member mismatch. A peer request is refused. A missing roster member
returns `stored=false`, and the CLI warns and exits successfully. Registration
checks the daemon's HTTP API version: a daemon older than 1.19.0 causes a warning
and a successful exit. When no daemon answers, `atm register` returns a typed
unavailable error; the SessionStart hook ignores a nonzero exit.

A Claude socket announcement must be an absolute path without `..`, ending in a
numeric `<pid>.sock` filename; if the report carries a pid it must match the
socket stem. Invalid announcements are rejected before a write. The filename
convention is an observed Claude surface, not a published Claude contract.

The runtime owns one per-member `MemberHarnessSessions` record. It keeps each
session's harness, pid, process identity, session ID, running/ended state,
launch kind, product, host and observation/change times, with Claude socket and
inbound setting as transient delivery data. On daemon restart live entries are
unknown until a hook confirms them. Only an App session's typed `{harness,
session_id}` binding is persisted in nullable `team_roster.harness_session_json`
(schema 3.1.0); socket paths, process IDs and liveness are not stored. A roster
save preserves the App binding; restore clears it.

For CLI and Herdr sessions, a new process with the same identity is a duplicate
only while the old process is proven alive by pid, start time and process name.
Both entries are kept and the original remains the routing target; the new agent
is told to notify the lead, and the user is warned to wait. A dead old process
can be replaced; a new session ID for the same pid is the same agent. App
sessions are running after a hook report and end on SessionEnd; an absent process
alone does not make them not running. Unknown process presence is not death.

Caller resolution uses `ATM_IDENTITY` and `ATM_TEAM` when present, otherwise a
Running registered session ID. A supplied `ATM_TEAM` must match a resolved
session's team; a mismatched identity or team is a typed conflict. Without a
registered session, `atm send` may use `unregistered@<team>` only with a harness
session ID and a team selected from `ATM_TEAM`, `--team`, the qualified recipient,
or the repo default, in that order. The daemon accepts one plain message only to
the team's lead, at most ten per session until registration; it rejects task
operations, acknowledgements, thread replies, other recipients and peer ingress.
The CLI rejects attachments and fan-out before staging. The additive optional
`unregistered_session_id` send field is reserved for this path; it is not an
`ActivityObservation`. The daemon prefixes the body with the session and host.

The CLI and hook find the first ancestor named `claude`, `claude.exe` or `codex`
through the `ProcessProbe` boundary. The hook passes its parent via hidden
`--ancestry-from` for `_internal-heartbeat`; its optional `observed_pid` is an
observation, not a routing, admission or liveness decision. Members and doctor
show it as confirmed, unconfirmed or mismatch against the registered harness
pid. Missing ancestry is not an error. Process presence `Unknown` is not death.

### D2. Delivery
The ATM daemon on the member's host delivers the normal notification text, with
no extra prefix, for immediate, queue-replay and cron lifecycle deliveries.
- Claude Code: one JSON line
  `{"type":"user","message":{"role":"user","content":<text>}}` written to the
  registered unix socket. This path is used only when the member is registered,
  the registered `crossSessionInbound` is `"accept"`, the socket file exists,
  an lstat of it shows a unix socket that is not a symlink and is owned by the
  daemon's uid, and a reported harness pid is not proven gone. The pid is the
  current in-memory harness identity; unknown presence is not treated as dead.
  A failed check takes the logged fallback.
- Codex: `codex queue --thread <uuid> --message=<text>`, without `--resume`. At most one enqueue is outstanding per registered thread; later dispatches coalesce until the member reads or acks its ATM mailbox or re-registers (heartbeats and session events never clear it); the bound is held in memory and resets on daemon restart, so an offline thread cannot be flooded. Messages always remain in the ATM mailbox. The text is one `--message=` argv item, so a text starting with `-` is never read as an option.

For every dispatch mode (immediate, queue replay and cron lifecycle;
REQ-P-CRON-004, ADR-069 BK-9), a direct attempt that timed out, was killed or
failed after writing, or a Codex exit other than stale, may already have handed off; it is treated as a handoff (replay releases the marker) and never falls back, so the
receipt is `DeliveryReceipt` unknown with a typed `retry_cause` and no fallback
runs. Fallback happens only after a proven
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
There is no per-member opt-in. A proven no-handoff failure uses the configured
fallback and is logged. An uncertain handoff does not fall back, as specified
in D2.

### D4. Two independent global switches
`$HOME/.atm.toml` carries `[claude_socket] enabled` and `[codex_queue] enabled`
(plus `[codex] binary_path`). The two switches are independent and default on;
they are read at daemon start, so a change takes effect on daemon restart
(ADR-006 reload scope unchanged). An invalid value is a typed daemon startup
failure (REQ-DAEMON-CONFIG-001). Turning one off sends those members through
their herdr or tmux backend and does not affect the other. The CLI doctor reads
the same `[codex] binary_path` to resolve the searched codex binary.

### D5. Doctor checks
`atm doctor` warns when a Claude Code registration's `crossSessionInbound` is
not `accept` (remediation: set `"crossSessionInbound": "accept"` in Claude Code
settings and restart the session to re-register). It warns when the codex
binary is not found only if a member in scope has a Codex registration.

### D6. Out of scope
A published SessionStart wheel for Claude, Codex and other harnesses, and
Antigravity (Neon) delivery, are next phase. The legacy `atm internal-nudge`
command stays tmux-only.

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
  holds the App binding beside the member's tmux/herdr backend (ANC-005);
  `save_roster` preserves the column. Live delivery data remain in memory.
- **Persisting live pid, socket or liveness data.** Rejected: the single
  runtime record owns live observations; only App session bindings are durable.

### Exceptions and amendments

- **REQ-CORE-RUNTIME-002 and REQ-CORE-RUNTIME-004, ADR-045.** The App
  `{harness, session_id}` binding is the only persisted session identity.
  Socket and live process data remain in the runtime record. The registered
  harness pid may support direct-delivery liveness; the separately observed
  CLI ancestry pid is diagnostic only and never controls delivery or admission.
  The optional `unregistered_session_id` is send admission data, not telemetry.
- **Socket naming assumption.** Claude socket stems are numeric process IDs;
  registration checks the observed `<pid>.sock` convention and refuses invalid
  announcements. A missing or unusable direct target takes the D2 fallback.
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
  ADR-061 by this phase.
- **Platform scope (ADR-007, REQ-P-PLATFORM-002).** The Claude Code socket path
  is unix-only (macOS, Linux): Claude Code's verified transport is a unix
  socket. On Windows the daemon returns a typed unsupported error and uses the
  logged fallback (ADR-007 exception for this path only), and the user
  documentation says so. The Codex queue path behaves the same on macOS, Linux
  and Windows.
- **ADR-018 §4.** `HarnessHookReport` is the request-side observation; the
  runtime owns the complete session record and its observation timestamps.
- **REQ-DAEMON-PLATFORM-001 and REQ-DAEMON-PLATFORM-002.** The Claude socket
  path is unix-only, Windows returns a typed unsupported error, and the
  emitter holds a cfg-split process-presence check. `docs/atm-daemon/requirements.md` is
  amended with this exception in the same phase.
- **ADR-012.** The Codex thread id is a validated text UUID (`CodexThreadId`),
  not a message identity; no uuid crate is added.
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
