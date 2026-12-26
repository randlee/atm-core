---
title: Doctor And Log
audience: end-user
reviewed_for_release: 1.6.0
---

# Doctor And Log

ATM exposes operator diagnostics through the supported CLI surfaces.

## Doctor

Use `atm doctor` when you need to confirm that ATM configuration, runtime
state, and daemon-related surfaces are healthy.

Common doctor usage:

```bash
export ATM_TEAM=atm-dev

atm doctor --team atm-dev
atm doctor --team atm-dev --json
```

High-signal doctor output usually tells you one of three things:

- caller/team/config resolution is healthy
- the daemon/runtime path is healthy
- ATM found a configuration, connectivity, or storage problem that needs a
  supported recovery step

### JSON Sections

`atm doctor --json` is the supported machine-readable diagnostic surface. In
addition to caller and daemon context, current releases can include:

- `reader_lanes` for the shared read pool's effective capacity and live queue,
  saturation, and in-flight metrics. The pool does not report WAL checkpoint
  status or WAL frame counts.
- `graft_receivers.receivers` for registered graft receiver leases
- `herdr` for whether a Herdr backend is configured, its breaker, and one
  endpoint record per default or named Herdr session

Each `herdr.endpoints[]` record includes its `session`, `provenance`,
`transport`, `endpoint`, `state`, `remedy`, `capabilities.live_handoff`, and
the configured roster `members`; unavailable details are represented by the
documented nullable fields. Use the endpoint `state` and `remedy` rather than
guessing from a daemon log. See [Herdr Integration](./herdr.md) for the
endpoint and unique-name model.

## OpenTelemetry export

Task and prompt-handoff telemetry can be exported through the official
OpenTelemetry SDK's gRPC transport. It is a best-effort, non-authoritative
projection: ATM continues to persist and route durable work when a collector
is unavailable. Local retained-log persistence is separate from SDK admission
and collector delivery.

Export is inert unless `ATM_OTEL_ENDPOINT` is set. Configure it with
`ATM_OTEL_PROTOCOL=grpc` (the only supported protocol), optionally
`ATM_OTEL_AUTH_HEADER` (the value of the `authorization` header, for example
`Bearer <token>`, not a full `authorization: ...` header line), and `ATM_OTEL_SERVICE_NAME` (default: `atm-daemon`).
`ATM_LOG_DESTINATION` defaults to `file`; `otel` and `both` require an export
endpoint. The `atm` CLI and the daemon route their log records to the same
destination; with `otel` neither writes the local JSONL log. Do not place
credentials in an endpoint URL.

The live task-ledger records cover assignment, start, completion, refusal,
cancellation, reassignment, reopening, rejection, reminders, lead notification,
moves, and reminder resets; inserted prompt handoffs are also projected.
Historical Acked/Migrated test fixtures are not live producer kinds. Export
includes the `atm.task.time_to_start_ms` and
`atm.task.time_to_close_ms` histograms. The record contract is described in
[ADR-064, D1 ATM-owned record](../adr/ADR-064-task-telemetry-opentelemetry-export.md#d1-atm-owned-record).
ATM sends these typed records through the official OpenTelemetry SDK directly
over gRPC, without a facade or wrapper. It never exports message bodies,
template variables, or free-form event detail.

`atm doctor` prints `observability.export` with `state` (`inert`, `healthy`,
`degraded`, or `unavailable`), `endpoint`, `protocol`, `emitted`,
`dropped_full`, `dropped_timeout`, `dropped_failure`, `dropped_shutdown`, and
`last_failure`. The JSON object has those same fields; `endpoint`, `protocol`,
and `last_failure` may be null. `dropped_timeout` is kept for compatibility and
is always 0. `healthy` reports local SDK admission/processing
evidence; it does not confirm collector receipt. `degraded` also means the
SDK dropped spans or log records on a full export queue; that count is not
reported. Doctor findings describe
degraded or unavailable export; use their remediation rather than treating
telemetry delivery as a reason to retry a task operation.

## Log

Use the ATM log surface when you need structured evidence for a failure,
warning, or unexpected runtime path.

The retained CLI surface is:

- `atm log snapshot`
- `atm log filter`
- `atm log tail`

Examples:

```bash
export ATM_TEAM=atm-dev
export ATM_IDENTITY=arch-ctm

atm log snapshot --limit 20
atm log filter --level warn --match command=send
atm log tail --level error
```

Retained ATM logs are host-scoped, not selected by workspace `ATM_HOME` and not
stored in the installed document tree. The ordinary operator expectation is
`~/.atm/logs/atm.log.jsonl`; `ATM_LOG_DIR` is the supported absolute-directory
override when the retained log must live somewhere else. `atm doctor --json`
reports the active log path for the current host.

## Separation Of Concerns

These diagnostics are supported operator-facing entrypoints. They are preferred
over ad hoc local-state inspection.

If a command fails, prefer:

1. `atm doctor`
2. `atm log snapshot` or `atm log filter`
3. the recovery guidance in [Troubleshooting](./troubleshooting.md)

Additional runnable examples live in [examples/diagnostics/](./examples/diagnostics/).

For general recovery steps, continue to [Troubleshooting](./troubleshooting.md).

Return to the [ATM User Guide](./README.md).
