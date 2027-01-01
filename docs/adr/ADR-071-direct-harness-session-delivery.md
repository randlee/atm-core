# ADR-071 — Direct Harness Session Delivery For Claude Code And Codex

| Field | Value |
| --- | --- |
| ID | ADR-071 |
| Status | Accepted (phase by, approved by Rand) |
| Date | 2026-12-31 |
| Scope | `atm register`, the daemon route `/v1/atm/session/register`, the `team_roster.harness_session_json` column, the daemon's Claude Code socket and Codex queue delivery paths, their fallback, their global switches and their `atm doctor` checks |
| Relates to | ADR-054 (frozen `nudge` identifier list), ADR-058 (herdr backend), ADR-061 (schema versioning), ADR-069 (cron lifecycle deliveries); phase-by anchors ANC-002 to ANC-009; bead atm-338w |

## Context

ATM reaches a Claude Code or Codex session only by typing into its terminal
through tmux or herdr. That requires the session to run inside a tmux pane or
a herdr workspace that ATM can address, and it breaks when the pane target is
stale. Both harnesses now expose a direct inbound path: Claude Code accepts one
JSON user message on the unix socket named by `CLAUDE_CODE_MESSAGING_SOCKET`
when its `crossSessionInbound` setting is `accept`, and Codex (codex-cli
0.180.0) accepts `codex queue --thread <uuid> --message <text>`, which delivers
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
hook. It POSTs the session id, ATM identity and ATM team to the daemon route
`/v1/atm/session/register` (HTTP API 1.19.0). Claude Code adds the socket path
from `CLAUDE_CODE_MESSAGING_SOCKET`, the session pid and the
`crossSessionInbound` value; Codex adds the session UUID. If no daemon is
running, the command does nothing.

The daemon stores the registration in one nullable roster column,
`team_roster.harness_session_json` (storage schema 3.1.0, an additive minor
bump under ADR-061), written for one row at a time; it never rewrites the team.
Each SessionStart replaces the member's previous registration.

### D2. Delivery
The ATM daemon on the member's host delivers the normal notification text, with
no extra prefix, for immediate, queue-replay and cron lifecycle deliveries.
- Claude Code: one JSON line
  `{"type":"user","message":{"role":"user","content":<text>}}` written to the
  registered unix socket. This path is used only when the member is registered,
  the socket file exists, the registered pid is alive and the registered
  `crossSessionInbound` is `"accept"`.
- Codex: `codex queue --thread <uuid> --message <text>`, without `--resume`.

### D3. No opt-in; logged fallback
There is no per-member opt-in. When the direct path is not usable, or the socket
write or `codex queue` spawn fails, the daemon delivers through the member's
configured herdr or tmux backend and logs the failure; the fallback is never
silent.

### D4. Two independent global switches
`$HOME/.atm.toml` carries `[claude_socket] enabled` and `[codex_queue] enabled`
(plus `[codex] binary_path`). Both default to on. Turning one off sends those
members through their herdr or tmux backend and does not affect the other.

### D5. Doctor checks
`atm doctor` warns when a Claude Code registration's `crossSessionInbound` is
not `accept`, and when the codex binary is not found.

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
  (ANC-005) without either cost.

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
