# Phase by intent

Release a session nudge path for Claude Code (bead atm-338w, inbox socket) and Codex (`codex queue`), so ATM can nudge a Claude Code or Codex session directly as an alternative to tmux and herdr. Fix the small findings phase bx carried forward. Two waves.

1. Wave 1: carried phase-bx findings (label phase-by-carry, 36) whose fix is small; any whose design is more than a small fix is recorded and left out. .66 (sc-error row hint) joins when sc-error 0.2.5 publishes.
2. Wave 2: the Claude Code socket and Codex queue nudge paths.
   - A new `atm register` CLI command, called from the user's SessionStart hook, posts session id, socket path, ATM identity and ATM team to the daemon over HTTP; the daemon stores routing data only (the socket and the reported `crossSessionInbound` value; no pid, no session id) in a new roster column beside the member's tmux/herdr backend. Additive SQLite schema change: minor bump and schema-reviewer pass (ADR-061).
   - The daemon, on the member's host, posts the normal nudge text to the socket, for immediate, queue-replay and cron lifecycle nudges. Emitter lives beside the tmux emitter in atm-daemon-bootstrap.
   - Codex: `atm register` records the Codex session id (from its SessionStart hook); the daemon runs `codex queue --thread <id> --message <normal nudge text>`. Same fallback and global disable.
   - No opt-in: the socket is used whenever it is registered, exists and reported `accept`; otherwise, or if the post fails, the member's configured herdr or tmux backend is used.
   - Two independent global ATM config switches, one for Claude Code socket nudges and one for Codex queue nudges (both on by default), in case a harness change breaks one.
   - `atm doctor` reads `crossSessionInbound` and tells the user to set it to `accept` when a team member registered a socket without `accept`.

Out of scope, next phase: a published wheel that absorbs the SessionStart hook for Claude, Codex and other harnesses; similar nudge features for Antigravity (Neon).
