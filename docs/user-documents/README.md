---
title: ATM User Guide
audience: end-user
reviewed_for_release: 1.6.2
---

# ATM User Guide

This directory is the installed long-form user documentation for ATM.

When ATM is installed, this tree is copied to `share/doc/atm/` next to the
versioned `atm` binary. These documents are for operators and agents using ATM.
They are not developer architecture notes.

## Start Here

- [Install Layout](./install-layout.md)
- [Quickstart](./quickstart.md)
- [CLI Reference](./cli-reference.md)
- [Identity And Team](./identity-and-team.md)
- [Mailbox Workflows](./mailbox-workflows.md)
- [Tasks](./tasks.md)
- [Doctor And Log](./doctor-and-log.md)
  - [OpenTelemetry Export](./doctor-and-log.md#opentelemetry-export)
- [Herdr Integration](./herdr.md)
- [Hooks](./hooks.md)
- [Harness Session Delivery](./harness-session-delivery.md)
- [Task Hooks](./task-hooks.md)
- [Cron Schedules](./cron.md)
- [Hermes Gateway Integration](./hermes-atm.md)
- [Nudge Templates](./nudge-templates.md)
  - [Cron lifecycle notices](./nudge-templates.md#cron-lifecycle-notices)
- [Troubleshooting](./troubleshooting.md)
  - [Cron recovery](./cron.md#recovery)

## Scope

These documents describe supported ATM usage only:

- command-line workflows
- hook and nudge configuration
- install layout and runtime-state separation
- operator-facing diagnostics

These documents do not define developer implementation boundaries, direct
SQLite editing steps, or repo-internal release procedures.

## Common Starting Points

If you are setting up a repo-local ATM workflow, start here:

1. Read [Install Layout](./install-layout.md) to understand where ATM puts
   installed files and where runtime state lives.
2. Read [Identity And Team](./identity-and-team.md) before running commands
   that mutate mailbox state.
3. Use [Quickstart](./quickstart.md) for the smallest supported send, inspect,
   read, and acknowledge workflows.

## Example Files

Repo-owned example files live under:

- [`examples/quickstart/`](./examples/quickstart/)
- [`examples/identity/`](./examples/identity/)
- [`examples/mailbox/`](./examples/mailbox/)
- [`examples/diagnostics/`](./examples/diagnostics/)
- [`examples/nudge-templates/`](./examples/nudge-templates/)
- [`examples/cron/`](./examples/cron/)
- [`examples/troubleshooting/`](./examples/troubleshooting/)
