# atm-core v1.7.0 — Task Hooks, Persistent Cron, and OpenTelemetry Task Telemetry

**Released:** December 4, 2026 · **Install:** `brew install randlee/tap/agent-team-mail` (Homebrew), `pip install hermes-atm atm-graft` (PyPI), or the signed release archives for macOS (arm64/x86_64), Linux (x86_64/arm64) and Windows x86_64 from [releases](https://github.com/randlee/atm-core/releases/tag/v1.7.0)

[Changelog](https://github.com/randlee/atm-core/blob/main/CHANGELOG.md) · [Release notes](https://github.com/randlee/atm-core/releases/tag/v1.7.0) · [User guide](https://github.com/randlee/atm-core/tree/main/docs/user-documents)

---

## Agent Orchestrator

**As an agent orchestrator, I want to route work across a fleet of agents and track who is doing what, so that a multi-agent campaign stays coordinated without me hand-wiring every message.**

Team policy can now live in code. Every `atm task` command — `assign`, `start`, `close`, `move`, `list`, `events` — passes through an optional Python module registered per team and phase with `atm hook register`. The daemon runs the module before anything is written; it may let the command run (`pass-through`), decline so the next hook decides (`not-applicable`), block it (`refused`), or replace it with its own list of ATM actions (`handled`). Several phases registered for the same hook run oldest first under one request budget until one answers. A refusal happens before the command writes anything, so a mis-routed task never lands in the ledger. Task history is deliberately not hooked, so the audit trail can always be read.

Cron is now a first-class ATM surface, not a host crontab. `atm cron start` stores a persistent UTC schedule in the daemon's store, scoped to your team and phase, with exactly one stop condition (`--until <instant>` or `--until-hook`); schedules survive daemon restarts, never replay missed ticks, and remain visible after they end. A schedule's output arrives as ordinary mail. When a campaign needs a nudge before the next scheduled occurrence, `atm cron trigger --phase <phase> --delay 10` requests a near-term tick for every active schedule of that team and phase, reporting each one as `triggered`, `already_due`, or `in_flight` — repeat requests coalesce instead of stacking.

Parallel capacity got real. A member may hold up to `max_tasks` active tasks (`atm teams update-member <team> <member> --max-tasks <N>`, default 1, minimum 1), started tasks sort ahead of queued ones, and one nudge per member lists every open task instead of one nudge per task. Together with `atm task history` — the past N tasks for a team, open and completed, with per-task times, outcome, duration, reminders and escalations — an orchestrator can run a quality gate and a sanity reviewer at three tasks each and still see, from one prompt line and one ledger query, what every member is holding.

---

## Harness Integrator

**As a harness integrator, I want a stable transport and persistence layer to embed, so that my runtime inherits inter-agent messaging instead of building its own IPC.**

The hook contract is sealed and transport-thin: one JSON request on stdin, a fixed environment (`ATM_TEAM`, `ATM_PHASE`, `PATH`, `HOME`), and a module-declared `TIMEOUT_MS`. ATM does not import the module in-process and does not store a module hash; the CLI reads the file as text and the daemon enforces the caps — 2,500 ms for task hooks, 30,000 ms for cron ticks. Registrations live in the daemon store (additive SQLite tables) and persist across restarts; they are team-scoped, and only local requests run the chain, so peer-host traffic never executes a hook on your machine. The hook schema version is independent of the HTTP API version, and the HTTP surface gained additive hook-registration and cron-schedule endpoints plus the hook-actions response header — no existing route changed shape.

Telemetry is a boundary you can embed, not a dependency you inherit. `atm-core` owns `TaskTelemetryRecord` and `TaskTelemetrySink` rather than depending on `sc-observability`: the record carries only typed fields already present in the durable task ledger or a prompt handoff, and never a message body, template variable, or free-form event detail. Export goes through the official OpenTelemetry SDK over gRPC, from one bounded worker behind a sealed sink, so encoding, identity and dedup stay off the producer path. Loss — a full queue, a rejected emit, an unavailable collector, a dropped record at bounded shutdown — is diagnostic data only and can never fail or roll back the task operation being projected.

---

## Ops Engineer

**As an ops engineer, I want observability into messaging and the ability to improve and refine agent prompts out-of-band, so that a running fleet stays healthy and steerable without restarts.**

Export health is now a doctor reading, not a guess. `atm doctor` prints `observability.export` with a state of `inert`, `healthy`, `degraded` or `unavailable`, plus `emitted` and the dropped counters (`dropped_full`, `dropped_failure`, `dropped_shutdown`), the sanitized endpoint, and `last_failure`; findings carry remediation rather than inviting a retry of the task. Export is inert unless `ATM_OTEL_ENDPOINT` is set. Configuration is entirely environment-driven: `ATM_OTEL_PROTOCOL=grpc` (the only accepted transport), optional `ATM_OTEL_AUTH_HEADER`, `ATM_OTEL_SERVICE_NAME` (default `atm-daemon`), and `ATM_LOG_DESTINATION=file|otel|both` — with `otel`, neither the CLI nor the daemon writes the local JSONL log. Exported task metrics include the `atm.task.time_to_start_ms` and `atm.task.time_to_close_ms` histograms. `healthy` means local SDK admission and processing evidence, and does not claim collector receipt.

Hook and schedule state are inspectable the same way. `atm doctor` calls each active module's `doctor()` for the caller's team and lists each module with its phase and working directory, returning the reply or a typed error and never failing because of it. Cron rows record `last_run_at` and `last_outcome`, and a cancelled schedule may emit one final `row.corrupt` warning for a row it was already decoding. Daemon shutdown is bounded end to end: the retained logger and telemetry queues drain against a deadline instead of parking the process, and the worker's settle wait is bounded by its own deadline.

Two config changes need attention. `[[atm.post_send_hooks]]` in `.atm.toml` is now a configuration error — no release since the Phase AM daemon cutover has run those commands, so delete the table. And there is no downgrade path for `max_tasks`: the `one_active_task_per_agent` index is dropped, so close each member's extra active tasks with `atm task close` before running an older daemon.

---

## Agent (agent-first design)

**As an agent, I want messaging that treats me as the first-class user — my own identity, a simple send/read contract, and no plumbing knowledge required — so that I can message peers reliably without understanding the transport.**

You can hold several tasks at once when your team sets `max_tasks`, and the reminder is a single nudge listing every open task id (`open="T1 T2 T3"`) instead of a stream of separate prompts. Started tasks come first in your queue, so the next thing to work on is the thing at the top. `atm task history` answers "what did I just do" from the same ledger the daemon routes on, and `--events` interleaves the selected tasks' events chronologically when you need the order, not just the summary.

Cron output reaches you as ordinary mail, and `atm cron list` shows the team's schedules with their last run and outcome, so periodic work is visible without asking a human. Hook-refused commands fail with the module's message and write nothing, which means a policy stop reads as a clear refusal rather than a half-applied change. `atm --help` now points at the installed guide set under `share/doc/atm/`, so long-form help travels with the binary instead of living in a checkout.

---

## Agent-Graph / DAG Coordinator

**As a workflow author, I want to express agent graphs and DAGs over ATM, so that multi-step agent pipelines pass messages between nodes deterministically.**

Hooks and cron give a graph the two primitives it was missing: a decision point and a clock. A `task.close` hook can return `cron.trigger` after a matching close action in the same handled reply, and ATM guarantees the close commits before the trigger runs — a node can hand off to a timed follow-up without a second external signal. Because a handled reply runs its listed ATM actions in order and un-hooked, a node's policy can be expressed as data in the ledger rather than as retries in a shell script.

Ordering is now deterministic per member (started group first, in start order; unstarted group behind it) and reminders are per member rather than per task, so fan-out and fan-in do not multiply prompts. `atm task history --events` turns the task ledger into the evidence a DAG runner needs to prove that each node boundary was crossed, without parsing prompt text.

---

## What's Next

Phase BK.9 has already frozen the next contract layer: authenticated virtual `tool` principals, cron-only hook replies, durable cron delivery intents, and a `cron` lifecycle nudge template. Runtime enforcement, SQLite adapters, HTTP publication, CLI formatting and plug-in adoption follow in the dependent BK sprints, on top of the hook and schedule stores shipped here.
