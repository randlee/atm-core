# Phase by anchors (locked 2026-12-31)

| id | statement | Rand, verbatim |
|----|-----------|----------------|
| ANC-001 | Wave 1 fixes the carried phase-bx findings whose fix is small. | "we should plan and fix any remaining findings that are not significant." |
| ANC-002 | The ATM daemon on the receiver's host posts the nudge to the Claude Code session's socket. | "daemon would post" |
| ANC-003 | At session start a CLI call posts session id, socket, ATM identity and ATM team to the daemon over HTTP. | "we should post http message on session start to the atm-daemon coorelating sesion-id, socket, atm-identity and atm-team."; "we should also support cli, which would make the transition easier." |
| ANC-004 | The nudge uses the normal nudge text, with no extra prefix. | "I was thinking we would just use normal nudge text" |
| ANC-005 | The registered socket is a new roster column beside the member's tmux/herdr backend, with no opt-in: the daemon posts to it whenever it is registered, the socket exists and registration reported `crossSessionInbound: accept`; otherwise, or if the post fails, the member's configured herdr or tmux backend is used. | "I think we should fall-back to herdr or tmux."; "we could also add this as a new column in the roster, then herdr would still be included."; "if the socket exists and the permission flag is enabled and the socket is registered, wouldn't we just use it always?" |
| ANC-006 | `atm doctor` reads `crossSessionInbound` and tells the user to enable `accept` when a team member has registered a socket without `accept`. | "\"crossSessionInbound\": \"accept\" would be read by doctor and agents told to enable it IF they have team members that are set up for this mode." |
| ANC-007 | The feature ships this phase; the SessionStart wheel for Claude, Codex and other harnesses, and Codex/Neon nudge features, are next phase. | "I feel like we need to release the feature, then work on the wheel in the next phase.  we should look at similar features on codex and neon in the next wave as well." |
| ANC-008 | A global setting in ATM config turns socket nudges off; when off, every member uses its configured herdr or tmux backend. On by default. | "we can set a global disable for the feature in atm config, just in case there is a bug and we need to turn it off.  i.e. if claude code api changes it might break until we can fix it." |
