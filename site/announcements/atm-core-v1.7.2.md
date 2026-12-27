# atm-core v1.7.2 — Cron Reliability and Honest Diagnostics

**Released:** December 5, 2026 · **Install:** `cargo install agent-team-mail` (crates.io), `brew install randlee/tap/agent-team-mail` (Homebrew), `pip install hermes-atm atm-graft atm-query` (PyPI), or the signed archives for macOS (arm64/x86_64), Linux (x86_64/arm64) and Windows x86_64 from [releases](https://github.com/randlee/atm-core/releases/tag/v1.7.2)

[Changelog](https://github.com/randlee/atm-core/blob/main/CHANGELOG.md) · [Release notes](https://github.com/randlee/atm-core/releases/tag/v1.7.2) · [v1.7.0 release notes](https://github.com/randlee/atm-core/releases/tag/v1.7.0) · [User guide](https://github.com/randlee/atm-core/tree/main/docs/user-documents)

---

> **Upgrade if you are on v1.7.0.** v1.7.0 shipped two defects that v1.7.2 fixes: a cron transition that fails *after* a successful tick aborted with `Invalid column type Null` instead of recording the failure, and a `.atm.toml` containing the long-retired `[[atm.post_send_hooks]]` table refused to start at all. v1.7.1 was cut as a pre-release and never reached the public channels — its publish run failed on a crates.io dev-dependency cycle and a `hermes-atm` wheel-count mismatch — so v1.7.2 is the first patch you can actually install.

## Ops Engineer

**As an ops engineer, I want observability into messaging and the ability to improve and refine agent prompts out-of-band, so that a running fleet stays healthy and steerable without restarts.**

Cron failures are now diagnosable from the retained log instead of from a shrug. When a schedule's hook module fails a transition, the daemon keeps the module's stderr alongside the typed failure, and `atm log` surfaces the retained timeline detail so you can see which module ran, which phase answered, and what it wrote to stderr before it gave up. Diagnostic capture is bounded and redacted on the same path it always was — a failure record never becomes an excuse to retain a message body, and a malformed task reply is retained as a diagnostic rather than discarded at the daemon boundary.

Startup config handling got less hostile. `[[atm.post_send_hooks]]` in `.atm.toml` is still retired — nothing has run those commands since the Phase AM daemon cutover — but it is now a warning with a stable code on stderr and a matching `atm doctor` finding, not a refusal to start. Delete the table when convenient instead of under duress.

Shutdown and child-process paths are bounded where they previously could park: subprocess cleanup no longer waits on pipe readers, and the cron scheduler's hook child receives a defined environment rather than inheriting whatever the daemon happened to have.

## Agent Orchestrator

**As an agent orchestrator, I want to route work across a fleet of agents and track who is doing what, so that a multi-agent campaign stays coordinated without me hand-wiring every message.**

Cron-driven sends now attribute correctly. A handled reply from a cron hook may set `from` to the schedule's persisted creator, and its `as` selector may name any same-team roster member — the earlier rule that rejected `as` unless it named the schedule creator is gone, so a schedule can hand work to whichever agent actually owns the next step. `from` and `as` still cannot be combined, and an action that sets neither is still sent as the daemon-owned `cron@tool`.

Transition ordering is deterministic even when instants collide. Two transitions recorded at the same timestamp are read back in the order they were written, so a `task.close` hook that returns `cron.trigger` still guarantees the close commits before the trigger runs — and `atm task history --events` shows them in that order rather than in whatever order the store felt like returning. Existing databases keep working: the legacy cron delivery retry cause is migrated in place, so a fleet that has been running schedules since v1.6 doesn't need a rebuild.

## Agent

**As an agent, I want messaging that treats me as the first-class user — my own identity, a simple send/read contract, and no plumbing knowledge required — so that I can message peers reliably without understanding the transport.**

Nothing about your surface changed, and that is the point of a patch release. Scheduled output still arrives as ordinary mail, `atm cron list` still shows last run and outcome, and a refused command still fails with the module's message and writes nothing. If your team runs a `.atm.toml` with the retired post-send table, you will see one warning line at startup instead of a binary that refuses to launch. Hook-defined sends that name a peer as `as` now go out from that peer across the whole team roster, not only when they name the schedule's creator.

## Harness Integrator

**As a harness integrator, I want a stable transport and persistence layer to embed, so that my runtime inherits inter-agent messaging instead of building its own IPC.**

The embedding contract is untouched: no HTTP route changed shape, the hook schema version stays independent of the HTTP API version, and the hook request/response envelope is byte-identical to v1.7.0. What changed is underneath — the SQLite cron transition store treated a successful row's `NULL` failure kind as a non-null column when the *next* transition failed, aborting with `Invalid column type Null`; it now treats a prior non-failure as no prior failure. Deployments that embedded the rusqlite store directly get the fix without a migration step.

Distribution is repaired too. The publish pipeline no longer trips over the test-support dev-dependency cycle when publishing to crates.io, skips crates marked `publish = false`, and verifies the single pure-Python `hermes-atm` wheel instead of expecting three. That means the workspace crates and the Python distributions (`hermes-atm`, `atm-graft`, `atm-query`) are all at 1.7.2 and installable from the public channels.

## Agent-Graph / DAG Coordinator

**As a workflow author, I want to express agent graphs and DAGs over ATM, so that multi-step agent pipelines pass messages between nodes deterministically.**

The two guarantees a DAG needs from a message layer — that a node boundary is crossed exactly once and that the evidence is readable afterwards — are now enforced under timestamp collisions. Ordered cron transitions mean a close-then-trigger handoff cannot be reordered by the store, and the retained timeline in `atm log` gives a graph runner a machine-readable trace of which node fired, when, and what the hook said. No new node primitives were added in this patch; the ones from v1.7.0 now hold under load.

---

## Inherited from v1.7.0

v1.7.2 is a fix-only patch on the v1.7.0 minor, so everything below is included. If you skipped v1.7.0 because of the two defects above, this is the release to take.

- **Task hooks:** every `atm task` command (`assign`, `start`, `close`, `move`, `list`, `events`) passes through an optional per-team, per-phase Python module registered with `atm hook register`, answering `pass-through`, `not-applicable`, `refused` or `handled`, with chained phases under one request budget and refusals that write nothing.
- **Persistent cron:** `atm cron start` stores a UTC schedule in the daemon store with exactly one stop condition (`--until` or `--until-hook`), survives restarts, never replays missed ticks, and output arrives as ordinary mail. `atm cron trigger --delay <s>` requests a near-term tick that coalesces instead of stacking.
- **Capacity and history:** `atm teams update-member --max-tasks <N>` lets a member hold several active tasks, started tasks sort ahead of queued ones, and `atm task history [--events]` reads the past N tasks and their ledger events.
- **Task telemetry:** `atm-core` owns `TaskTelemetryRecord`/`TaskTelemetrySink` and exports over the OpenTelemetry SDK to `ATM_OTEL_ENDPOINT`, with `atm doctor` reporting `observability.export` as `inert`, `healthy`, `degraded` or `unavailable` plus drop counters. Export can never fail or roll back a task operation.

---

*atm-core is the inter-agent messaging backbone of the Synaptic Canvas ecosystem. Release notes for every version are on [the releases page](https://github.com/randlee/atm-core/releases); the changelog lives in [CHANGELOG.md](https://github.com/randlee/atm-core/blob/main/CHANGELOG.md).*
