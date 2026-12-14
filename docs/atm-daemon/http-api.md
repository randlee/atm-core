# ATM daemon HTTP interface

> **AK.6/ADR-047 status:** AK.4's bounded trusted-LAN plain-HTTP receiver is
> planned but not implemented in this branch. HttpsTransport/HttpsListenerSet
> remain the live production peer-delivery path pending AK.2's removal work.
> The inactive atm-peer-tls-interop curl mTLS fixture is separate evidence, not
> a production daemon route or sender.

| Field | Value |
| --- | --- |
| Status | Current — Phase BA |
| HTTP API SemVer | `1.19.0`; major is `/v1/atm` |
| Authoritative ADR | ADR-033 |
| Machine-readable publication | checked-in OpenAPI 3.1 and `atm api spec` |

Version 1.12.0 keeps the established
`TEMPLATE_REQUIRED_VARIABLE_MISSING` rejection for a missing required
template variable and adds `TEMPLATE_VARIABLE_RESOLUTION_FAILED` for
variable-resolution failures that had no prior stable code. A 1.11 consumer
therefore continues to decode its existing rejection unchanged.
Version 1.11.0 adds the optional `DoctorReport.observability.export`
OpenTelemetry export health; payloads without it decode unchanged. Its state
is `Inert` (no endpoint), `Healthy`, `Degraded` (runtime-counted losses) or
`Unavailable` with a typed `last_failure`; it never carries the auth header or
a free-form exporter error (ADR-064 D6, D11).
Version 1.8.0 adds the optional `PostSendHookEvent.task_transition` field;
older payloads default it to absent and older same-major consumers ignore it.
Version 1.7.0 adds stable task-rejection error codes without changing response
envelopes or existing detail text. Version 1.6.0 adds the local-only task-move
request and response. Version 1.5.0
adds typed task operations and queue placement to writes, plus task close
outcome and queue position to task projections. Version 1.4.0 added optional
canonical runtime-member revision, freshness, and observation-provenance
fields to the doctor runtime-status projection; payloads that omit them remain
valid. Version 1.3.0 added optional Herdr doctor
diagnostics. `herdr.breaker` reports
`last_error_code` and `last_error_detail` when an open breaker retains the
failure that caused it. Each `herdr.endpoints[]` entry may also contain
`findings`, the endpoint-wide target-resolution or named-session diagnostics;
older payloads that omit these fields remain valid.

## Transport and handler rule

The same REST router serves HTTP over Unix UDS, local loopback TCP, and HTTPS
over TCP. Windows uses loopback TCP only; Unix supports both UDS and loopback
TCP. A local client supplies the structured caller address in the canonical write request;
the shared handler validates it under the local caller/roster policy. HTTPS
authentication establishes the peer identity for transport authorization and
never rewrites that caller address. The router maps resources to shared
application handlers only. It does not touch SQLite, choose a host, or emit
nudges.

Every message projection uses structured `from` and `to` addresses. Each has
`agent`, optional `chat_id`, `team`, and optional `host`. Storage keeps the
optional chat IDs in separate nullable source/destination columns; CLI, graft,
nudge, and read rendering show a present value as `agent:chat-id`. AI.18's
Python binding consumes this same projection.
Thus `hendrix:12345@hermes` and `hendrix:98765@hermes` are independent inbox
and reply identities. `chat_id` is not a daemon session or a message-thread
field.

Remote HTTPS requires mTLS plus the configured registered peer hostname and
pinned certificate fingerprint. A literal IP destination is accepted only when
fresh DNS resolution of exactly one registered hostname contains it; resolver
output is never durable and reverse-DNS inference is forbidden. Unix UDS uses endpoint ownership/permissions.
Loopback TCP binds only a loopback address and requires the daemon-created
owner-readable endpoint record plus `X-ATM-Local-Capability` (32-byte base64url
capability). These checks create typed local or peer ingress context before the
router; socket family and address never determine request semantics.

The endpoint record contains the serving singleton instance ID. A loopback
client compares it with the owner record and rejects missing, revoked, stale,
or mismatched metadata before opening a connection. Shutdown syncs a revoked
record before removing it.

All routes have one bounded absolute request deadline and reject a body over
`1_048_576` bytes before decode. HTTPS consumes the remaining request budget;
it cannot start an independent longer connect, handshake, or request deadline.
Both listeners stop accepting new requests during shutdown and drain or cancel
tracked requests within the daemon shutdown deadline.

## Resource contract

The route table below mirrors `atm_core::api::http_route_surface()` (backed by
the `HTTP_ROUTE_SPECS` inventory in `crates/atm-core/src/api.rs`). That
inventory is the routing source of truth; this document and
`docs/atm-http-runtime/openapi.yaml` are checked against it by the OpenAPI surface
tests.

| Endpoint | Method | Meaning | Shared handler |
| --- | --- | --- | --- |
| `/v1/atm/messages` | `GET` | List/query visible messages; non-mutating | read/query |
| `/v1/atm/messages/search` | `GET` | Local-only typed template/message search | query |
| `/v1/atm/messages` | `POST` | Create/send immutable message | canonical write |
| `/v1/atm/messages/inspect` | `POST` | Inspect/query messages without mutation | read/query |
| `/v1/atm/messages` | `DELETE` | Clear selected messages where authorized | clear |
| `/v1/atm/messages/read` | `POST` | Owner-only read-state mutation | read mutation |
| `/v1/atm/tasks/move` | `POST` | Reorder one task in its assignee's queue; authenticated local ingress only | task move |
| `/v1/atm/doctor` | `GET` | Return safe daemon/transport health | doctor |
| `/v1/atm/peers/{peer}/sync` | `POST` | Run one explicit bounded reconciliation for a registered peer | peer sync |
| `/v1/atm/runtime/reload` | `POST` | Reload the authenticated runtime view after local trust/configuration changes | runtime reload |
| `/v1/atm/compatibility` | `POST` | Verify client/daemon release compatibility | compatibility |
| `/v1/atm/heartbeat` | `POST` | Publish team-member runtime heartbeat | runtime health |

`GET /v1/atm/messages` accepts independent `agent` and `chat_id` query
filters. `agent=hendrix` searches that base agent across every chat identity;
`agent=hendrix&chat_id=12345` narrows to `hendrix:12345`. Filters apply to the
selected participant direction when a direction is requested, otherwise to
either message participant. They do not alter the authenticated caller.

`GET /v1/atm/messages/search` accepts one required `request` query parameter:
unpadded URL-safe base64 of the documented JSON `SearchRequest`, and returns
`SearchResponse`. The canonical SDK encodes this parameter; the explicit form
also makes the complete query safe for ordinary HTTP GET tooling. It is
accepted only from authenticated
local UDS or capability-loopback transports. Direct-peer requests receive a
typed local-only authorization error before any storage query runs. The full
filter grammar and analyst SQL boundary are versioned in
[`docs/atm-query-surface.md`](../atm-query-surface.md).

An acknowledgement uses the same `WriteRequest` sent to `POST /messages`, with
only `acknowledges_message_id` populated. The receiver's canonical write
handler owns both persistence and acknowledgement mutation. The response's
`Location` header identifies the created message; `/message/{message-id}` is
not a separately registered route.

Task-bearing writes use the optional `task_op` (`Start` or typed `Close`) and
`placement` (`Head`, `End`, or `Before`) fields added in 1.5.0. The legacy
`task_complete` field remains decode-only for 1.4.0 compatibility. `TaskRow`
and `TaskEventRow` JSON gained optional `close_outcome`; `TaskRow` also gained
optional `position`. A 1.5.0 reader defaults an omitted close outcome on a
complete legacy row to `completed`, and omitted placement means end of queue.

Version 1.6.0 adds `POST /v1/atm/tasks/move`. Its `TaskMoveRequest` carries
`caller_identity`, `caller_team`, `task_id`, and `target`; its
`TaskMoveOutcome` returns `task_id`, `assignee`, and the `from` and `to` queue
positions. Task operations are local-team control operations: peer ingress
rejects a task-bearing write or `TaskMove` before any task-ledger mutation.

## Response rules

- JSON is the only application representation in v1.
- Successful reads return the canonical domain projection; collection results
  carry an opaque cursor and a server-selected bounded page size.
- Successful creation returns `201 Created`, the immutable message identity,
  and a `Location` identifier. v1 does not register a message-by-id route.
- Idempotent creation of an existing message ULID returns the existing resource
  projection without a second persistence or nudge event. Reusing a ULID with
  different immutable content returns the typed conflict error; it preserves
  the original record and performs no side effect.
- Every failure uses ADR-032's JSON `{ "code", "message" }` error shape.
- A remote write is successful only after peer HTTP acceptance. If dispatch
  began but acceptance is unconfirmed, the normal error body carries
  `REMOTE_DELIVERY_UNCONFIRMED`; local persistence alone is not success.
- Mutation preconditions and authorization failures use ordinary HTTP status
  codes but retain the same ATM error code in the body.

The `/v1/atm/doctor` response includes Herdr endpoint presence entries under
`herdr.endpoints[].members[]`. Each entry exposes the canonical roster
`name` and the effective `herdr_agent` name. The `herdr_agent` field is
nullable for backward-compatible v1.1 payloads and was added in HTTP API
1.2.0. Each endpoint also reports its `transport` as `cli` or `socket`; that
field was added in HTTP API 1.2.0.

## Publication and compatibility

`docs/atm-http-runtime/openapi.yaml` is the source artifact. CI validates the
OpenAPI document against route schemas and tests every documented route. The
embedded document is published by `atm api spec --format json|yaml`; no daemon
network endpoint is needed merely to retrieve documentation.

The v1 resource paths are durable. The current baseline is `1.19.0`.

| Version | Phase / date | Additive HTTP surface |
| --- | --- | --- |
| `1.19.0` | atm-core#2712, 2026-12-13 | Adds `POST /v1/atm/members`, which returns one team's roster and runtime status from the daemon's in-memory roster only (no durable read, no doctor or hook probing). Additive MINOR; `atm members` requires a 1.19 daemon. |
| `1.18.0` | Phase BV.1 | Adds local-only `POST /v1/atm/cron/trigger` for near-term phase schedule execution. |
| `1.17.0` | Phase BK.14, 2026-10-23 | Adds local-only signed `POST`/`DELETE` `/v1/atm/tool-senders` installer operations and optional runtime-proof and peer-attestation message fields. Peer ingress refuses installer operations. |
| `1.16.0` | HTTP compatibility peer-doctor enforcement, 2026-10-22 | Adds optional `DoctorQuery.peer_http_api_version` and `DoctorQuery.peer_wire_security` for authenticated peer doctor ingress. Omitted fields default to the authenticated connector mode; peer doctor rejects a major or mode mismatch before dispatch. |
| `1.14.0` | Phase BK.8, 2026-10-20 | Adds the stable `ATM_TASK_MAX_ACTIVE_REACHED` code for a task start refused at a member's configured active-task limit, with recovery instructions. The over-limit start formerly returned `ATM_TASK_MOVE_INVALID`; this change stays in the same rejection family and exit code 3 and is covered by the additive-minor classification. See ADR-061. |
| `1.15.0` | HTTP compatibility peer-security enforcement, 2026-10-22 | Adds optional cross-host `WriteRequest.peer_wire_security`. Omitted values default to the receiver's established connector mode so existing mTLS and explicit plaintext-test peers continue to communicate; peer ingress rejects a mismatched mode before dispatch. |
| `1.13.0` | Phase BK.7, 2026-10-19 | Six additive hook and cron routes under `/v1/atm`: `/hooks/register`, `/hooks/disable`, `/hooks/list`, `/cron/start`, `/cron/end` and `/cron/list`; a `HookActions` 200 response with `X-ATM-Hook-Actions` on hooked task commands; and optional `DoctorReport.hooks`, absent when the daemon predates it. See ADR-061. |
| `1.12.0` | Phase E4E, 2026-10-13 | Adds `TEMPLATE_VARIABLE_RESOLUTION_FAILED` for new variable-resolution failures while retaining `TEMPLATE_REQUIRED_VARIABLE_MISSING` for missing required variables, so existing consumers continue to decode their established rejection. |
| `1.11.0` | Phase BD.1, 2026-10-07 | Optional `AtmObservabilityHealth.export` (`AtmTelemetryExportHealth`) in the doctor report; closed enums, absent when the daemon predates it. See ADR-061 and ADR-064. |
| `1.8.0` | Phase BB.1, 2026-09-12 | Optional `PostSendHookEvent.task_transition`; omitted values default to `None` and same-major consumers tolerate the additive field. |
| `1.7.0` | Phase BA closure review, 2026-09-12 | Stable task-rejection error codes for not-found, already-closed, third-party, stale-counterparty, and invalid-move families; envelope shapes and detail text are unchanged. |
| `1.6.0` | Phase BA.4, 2026-09-12 | Local-only `TaskMove` request/response and `/v1/atm/tasks/move` route; peer ingress rejects the operation. |
| `1.5.0` | Phase BA.2, 2026-09-11 | Optional `WriteRequest.task_op` and `placement`; optional `TaskRow`/`TaskEventRow.close_outcome` and `TaskRow.position`; legacy `task_complete` remains decode-only. |
| `1.4.0` | Issue #1378, 2026-09-09 | Optional canonical runtime-member revision, freshness, and observation-provenance fields. |
| `1.3.0` | DOCTOR-HERDR-TARGET-R1, 2026-09-09 | Optional Herdr endpoint `findings`. |
| `1.2.0` | AY.15, 2026-09-07 | Optional `herdr_agent` and `peer_http_api_version`. |

The `1.3.0` baseline added optional Herdr doctor diagnostics, and the `1.2.0`
baseline added the optional `peer_http_api_version` to cross-host write
envelopes. Authenticated peer writes and doctor requests reject only a peer
major-version mismatch and tolerate minor skew; both carry optional
`peer_wire_security` and reject an explicit mode mismatch before dispatch.
Same-major
additive fields, error details,
and endpoints require a minor version: servers default omitted additive request
fields and ignore unknown additive fields; clients tolerate additive response
fields. Patch versions are corrective only. A new operation may require an
explicitly advertised capability, but a minor or patch mismatch must not reject
an existing operation. Removing or changing a field, status meaning,
authorization rule, or handler mapping needs a new API major and ADR review.
Product release versions are diagnostic only and are not HTTP admission input.

## Peer authority

Cross-host authority is configured as a hostname, HTTPS port, and certificate
pin. The daemon resolves the hostname freshly for each new connection; resolved
addresses are neither returned by doctor nor persisted. A literal-IP delivery
target is accepted only when it currently resolves from exactly one configured
hostname authority. The configured hostname and port remain the TLS authority.
After an `atm peer trust add`, `replace`, or `revoke`, the CLI invokes the
authenticated local `POST /v1/atm/runtime/reload` control operation to
atomically install the updated trust snapshot; it does not start a second
daemon.

`atm doctor --json` projects each configured authority as
`trusted_peers[] = { host, https_port, enabled }`. This is configuration
visibility only: it deliberately excludes resolved IP addresses, private-key
references, and certificate material.

## Deferred scope

Browser session authentication/authorization UI, CORS policy, static assets,
and a web frontend are a later phase. They consume this API; they do not add a
second application handler or a browser-specific persistence path.

### Tool sender endpoint contract

BK-9 freezes the local-only `POST`/`DELETE` `/v1/atm/tool-senders` endpoint
and its signed installer, runtime-proof, and peer-attestation schemas in both
OpenAPI documents. Installer operations are signed register/rotate requests
for `POST` and signed unregister requests for `DELETE`; peer ingress is
refused. The endpoint and optional message-proof fields are additive HTTP API
1.17.0 MINOR. They were introduced in 1.17.0 and remain supported; the pinned
1.16 previous-consumer fixture proves the additive compatibility path.
