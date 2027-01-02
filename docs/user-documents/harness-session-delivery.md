---
title: Harness Session Delivery
audience: end-user
reviewed_for_release: 1.9.0
---

# Harness Session Delivery

ATM can deliver a message notification directly to a registered Claude Code or
Codex session. Your existing Herdr, tmux, or queue-pull configuration remains
available as the fallback. Direct Claude socket delivery works on macOS and
Linux; on Windows ATM uses the configured fallback. Codex queue delivery works
on macOS, Linux, and Windows.

## Register on session start

The hook needs `ATM_IDENTITY` and `ATM_TEAM` in the session environment. The
identity must name the member whose session is starting. A chat ID, if present,
is dropped for registration. Install the reference hook script from an ATM
checkout and replace `/absolute/path/to/atm-core` below with that checkout's
absolute path. Merge each `SessionStart` entry into the existing hooks rather
than replacing your other settings.

For Claude Code, add this to `~/.claude/settings.json`:

```json
{
  "crossSessionInbound": "accept",
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "python3 /absolute/path/to/atm-core/scripts/hooks/atm_queue_hook.py --event session-start --harness claude"
          }
        ]
      }
    ]
  }
}
```

For Codex, add this to `~/.codex/hooks.json`:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "python3 /absolute/path/to/atm-core/scripts/hooks/atm_queue_hook.py --event session-start --harness codex"
          }
        ]
      }
    ]
  }
}
```

The hook invokes `atm register --harness claude` or `atm register --harness
codex` using the SessionStart input. For Claude, the socket comes from
`CLAUDE_CODE_MESSAGING_SOCKET` and the inbound setting is read from the Claude
settings resolver. For Codex, the session ID must be a valid thread UUID. The
hook ignores a nonzero registration exit so the session can continue. Each
new registration replaces that member's previous one.

If no daemon answers, registration returns a daemon-unavailable error. If the
daemon is older than HTTP API 1.19.0, or the member has no roster row,
registration prints a warning and exits successfully. If Claude supplies no
socket, registration is a no-op. Missing `ATM_IDENTITY` or `ATM_TEAM` is an
error, and the hook still allows the session to continue. The roster persists
only the App session ID binding for the member. Live session observations,
including the process ID, Claude socket path, and inbound setting, stay in
daemon memory.

## Configure direct delivery

Both paths are enabled by default. To disable either one independently, edit
`$HOME/.atm.toml` and restart the daemon:

```toml
[claude_socket]
enabled = false

[codex_queue]
enabled = false

[codex]
binary_path = "/usr/local/bin/codex"
```

The `[codex]` section is optional. When `binary_path` is omitted, ATM searches
for `codex` on `PATH`. Use a path appropriate to your own installation if you
set it. To enable a path again, set its `enabled` value to `true` or omit the
section, then restart the daemon.

When a direct path is unavailable or a failure proves that no handoff occurred,
ATM logs the failure and uses the configured fallback. If an attempt may already
have delivered the notification, ATM reports an uncertain handoff instead of
retrying through a second path. A successful direct delivery to a queue-pull
member is not also added to the queue-pull FIFO.

## Check the setup

Run `atm doctor` after registration. If it reports
`ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT`, set `"crossSessionInbound": "accept"`
in the applicable Claude Code settings and restart the session so it registers
again. If it reports `ATM_WARNING_CODEX_BINARY_NOT_FOUND`, install `codex` on
`PATH` or set `[codex] binary_path`, then restart the daemon.

Return to the [ATM User Guide](./README.md).
