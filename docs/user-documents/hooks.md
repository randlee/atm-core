---
title: Hooks
audience: end-user
reviewed_for_release: 1.6.6
---

# Hooks

ATM has two hook surfaces. Each has its own guide.

| Surface | What it does | Guide |
| --- | --- | --- |
| Task hooks | A daemon-run Python module filters `atm task` commands: it can pass a command through, refuse it, or replace it with ATM actions. Registered with `atm hook`, scoped to a team. | [Task Hooks](./task-hooks.md) |
| Cron schedules | The daemon runs a module on a persistent UTC schedule; its output arrives as ordinary mail. Started with `atm cron`, scoped to a team. | [Cron Schedules](./cron.md) |

Message delivery nudges (Herdr, tmux, graft) are built into the daemon and have
no hook configuration; see [Nudge Templates](./nudge-templates.md) to change
their wording.

## Deprecated: post-send hooks

`[[atm.post_send_hooks]]` in `.atm.toml` is deprecated and has no effect. ATM
still parses the table and `atm doctor` still lists its rules, but no release
since the Phase AM daemon cutover runs the configured commands after a send.
Do not rely on it, and remove it from `.atm.toml`.

## Installed docs vs runtime state

Hook docs are installed under `share/doc/atm/`. Runtime state stays under
`~/.atm/`. Do not treat runtime state as the authoritative source for installed
long-form help content.

Return to the [ATM User Guide](./README.md).
