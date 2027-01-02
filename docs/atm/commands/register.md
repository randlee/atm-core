# `atm register`

`atm register --harness claude|codex` announces the current harness session to
the local daemon. `ATM_IDENTITY` and `ATM_TEAM` supply the member identity and
team; the command does not accept `--as` or `--team`. The harness SessionStart
input supplies the session ID. Claude also supplies its socket through
`CLAUDE_CODE_MESSAGING_SOCKET` and its inbound setting through the Claude
settings resolver. Codex requires a valid thread UUID.

The command checks that the daemon's HTTP API is at least 1.19.0. If no daemon
answers, it returns a typed daemon-unavailable error. An older daemon or a
missing roster member produces a warning and a successful exit. A missing
Claude socket is a no-op. Missing identity or team is an error; the reference
SessionStart hook ignores a nonzero exit so it does not block the session.

The daemon stores only the routing data needed for the selected harness. See
[Harness Session Delivery](../../user-documents/harness-session-delivery.md) for
hook setup, platform scope, fallback, and doctor guidance.

References:

- Product requirements: `docs/requirements.md` §4
- `REQ-ATM-CMD-002`
- [ADR-071](../../adr/ADR-071-direct-harness-session-delivery.md)
