# ATM CLI Requirements

## 1. Product Definition

Product requirement ID:
- `REQ-P-PRODUCT-001` The retained ATM product surface consists of
  `send`, `list`, `read`, `ack`, `clear`, `log`, `doctor`, `teams`, and
  `members`, backed by a singleton daemon runtime and SQLite source-of-truth
  for mail and roster state in the current daemon architecture.

Satisfied by:
- intentionally undecomposed product requirement; this governs overall retained
  product scope rather than a single crate-local obligation

The product is a local command-line tool named `atm`.

The current target architecture uses a tightly-bounded singleton daemon runtime
for same-host local IPC, mail routing, and native-agent notification. ATM
command behavior remains the user-facing surface. The prior custom cross-host
transport is superseded; Phase AI defines the replacement HTTPS/TCP adapter.

Phase-AA simplification direction:
- the daemon remains part of the product, but it must return to the original
  thin-router role
- concrete SQLite construction moves to a dedicated `atm-runtime` crate
- `AA.2` lands that composition root and moves production runtime/store
  assembly there; later AA sprints finish the doctor split, delete remaining
  daemon SQLite leaks, and relock the boundary permanently
- the daemon must not know that the current durable adapter is SQLite
- direct local diagnostics such as store-openability and baseline SQLite
  health may be answered without routing through the daemon
- the supported 1.2 SQLite bootstrap/migration contract is the current
  `message_id`-based durable schema only; abandoned pre-production identity
  scaffolding such as `legacy_message_id` is not an accepted runtime shape
- no repair path is offered for abandoned pre-production databases carrying
  only a `legacy_message_id` column; operators with such databases must
  discard them and allow ATM to initialize a fresh schema
- `atm doctor` now uses that direct local path for config/store diagnostics
  through `atm-runtime`; daemon routing remains only for daemon-owned runtime
  state
- each subsystem owns its own diagnostic trait and backend-specific diagnosis
- top-level doctor code aggregates subsystem findings and daemon-owned runtime
  state, but must not reimplement backend-specific diagnosis logic
- Phase `AC` supersedes the transitional store traits: `MessageStore` and
  `RosterStore` in `atm-storage` are the canonical shared storage contracts
- `MailStoreDoctor`, `RosterStoreDoctor`, and `ConfigDoctor` are the explicit
  subsystem doctor traits used by that aggregate-only health model
- later SQLite-backed and Claude-JSON-backed implementations may satisfy that
  same behavior-named trait family rather than forcing backend-shaped parallel
  trait trees

Phase-AC supersession note:
- the Phase `AA` simplification-line store traits above are transitional only
- Phase `AC` moved the canonical `MessageStore` and `RosterStore` contracts
  into `atm-storage`; task storage remains out of scope for the shared contract
- speculative task-store code was deleted in `AC.6` rather than preserved as a
  compatibility line
- if task storage is approved later, the first canonical implementation starts
  from Claude-code task schema plus Pydantic validation; SQLite may only sync
  to that canonical model afterward
- after Phase `AC`, `MailStore` / `RosterStore` are historical transition
  names; a later approved task-storage phase would reintroduce a fresh
  canonical design instead of reviving speculative transition scaffolding

Phase-AX amendment (2026-09-04): superseded. Task storage is approved in
Phase AX (phase plan §2). Its canonical model is ADR-062's daemon-owned,
message-derived Rust state machine in `atm-storage` and
`atm-storage-rusqlite`; the Claude-code-schema-plus-Pydantic direction is
withdrawn because task state derives from messages already persisted by the
daemon, the write path has no Python, and a Claude Code task list is a
per-session harness artifact rather than a cross-host record. The AC.6
deletion stands: ADR-062 revives none of that scaffolding.

Phase-AX.6 amendment (2026-09-05): lead notification and escalation are part
of the retained task surface. `atm-daemon` is the reserved daemon actor and
cannot be added to or renamed in the roster. Configured daemon and per-team
escalation recipients are additive fan-out destinations, with a per-tick cap
of eight.

Phase-BA amendment (2026-09-11): escalation is one ordinary message to the
roster lead and to every configured escalation recipient, resolved
independently. An open task escalates once when its reminder count reaches 10
and nudging then stops until the task changes state (start or close) or is
reassigned or reopened — a change in the assignee's
runtime state alone does not resume it; a `Blocked` or `Offline` assignee
escalates once per episode and receives zero nudges. See Section 15.4.

Amendment (2026-09-26, randlee/atm-core#1598): a task reminder is emitted
every `TASK_REMINDER_INTERVAL_MS` while the assignee is Idle with an open
task, with no cap; the lead and configured escalation recipients are
notified at every `TASK_STALLED_REMINDER_THRESHOLD` reminders (10, 20, 30,
...). An assignee observed Active continuously for at least one reminder
interval resets the reminder and lead-notification counters; a shorter burst
of activity does not. Escalation mail is deferred daemon-originated mail,
delivered as a herdr nudge by the queue-wake pump.

The retained product surface is:
- `atm send`
- `atm list`
- `atm read`
- `atm ack`
- `atm clear`
- `atm log`
- `atm doctor`
- `atm teams`
- `atm members`

Approved additive CLI feature for the Phase `Y` line:
- `atm help`

Approved additive CLI feature for the Phase `AX` line:
- `atm escalation add|remove|list`

Approved additive CLI feature for the Phase `BA` line:
- `atm task assign|close|move|list|events`

Approved additive CLI feature for the Phase `BK` line (section 23, 24):
- `atm hook register|disable|list`
- `atm cron start|end|list`

Approved additive CLI feature for the Phase `BY` line:
- `atm register`

The system must preserve the retained command behavior unless these
requirements explicitly retire or change it.

The system uses structured logging through `sc-observability`.

Schema ownership references:

- Claude Code-native message schema:
  [`claude-code-message-schema.md`](./claude-code-message-schema.md)
- ATM additive/interpreted message schema:
  [`atm-message-schema.md`](./atm-message-schema.md)
- legacy ATM read-compatibility schema:
  [`legacy-atm-message-schema.md`](./legacy-atm-message-schema.md)
  (historical only; Phase U removed its `metadata.atm` coverage from the
  active compatibility design)
- `sc-observability` schema ownership pointer:
  [`sc-observability-schema.md`](./sc-observability-schema.md)
- ATM-owned error-code registry:
  [`atm-error-codes.md`](./atm-error-codes.md)
- schema enforcement models:
  `tools/schema_models/claude_code_message_schema.py` and
  `tools/schema_models/atm_message_schema.py`
- historical/read-compatibility schema record only:
  `tools/schema_models/legacy_atm_message_schema.py`

## 1.1 Documentation Structure

Documentation organization is defined in
[`documentation-guidelines.md`](./documentation-guidelines.md).

Top-level product docs in `docs/` remain the product source of truth.
Crate-local ownership docs live under:

- [`docs/atm/requirements.md`](./atm/requirements.md)
- [`docs/atm/architecture.md`](./atm/architecture.md)
- [`docs/atm-core/requirements.md`](./atm-core/requirements.md)
- [`docs/atm-core/architecture.md`](./atm-core/architecture.md)
- [`docs/atm-daemon/requirements.md`](./atm-daemon/requirements.md)
- [`docs/atm-daemon/architecture.md`](./atm-daemon/architecture.md)
- [`docs/atm-runtime/requirements.md`](./atm-runtime/requirements.md)
- [`docs/atm-runtime/architecture.md`](./atm-runtime/architecture.md)
- [`docs/atm-rusqlite/requirements.md`](./atm-rusqlite/requirements.md)
- [`docs/atm-rusqlite/architecture.md`](./atm-rusqlite/architecture.md)
- [`docs/atm-core/boundaries.md`](./atm-core/boundaries.md)
- [`docs/atm-daemon/boundaries.md`](./atm-daemon/boundaries.md)
- [`docs/atm-runtime/boundaries.md`](./atm-runtime/boundaries.md)
- [`docs/atm-rusqlite/boundaries.md`](./atm-rusqlite/boundaries.md)
- [`docs/atm/boundaries.md`](./atm/boundaries.md)

During the cleanup/restructure phase, product requirements stay here while
crate-local ownership is moved out of this file into the crate directories.

Phase-Q supersession note:
- earlier daemon-free assumptions in this file are historical requirements from
  the prior rewrite line
- for mail/runtime architecture, the current authoritative direction is Section
  21

Phase-R redesign note:
- Phase R hardens the architecture by making crate-local boundary records part
  of the enforceable contract before new implementation work proceeds
- Phase R planning and CI may depend on `sc-lint` as an external tool
  dependency; `sc-lint` is not part of the ATM product surface even when its
  verification model constrains Phase R gates

Phase-AI portability note:
- ATM daemon functionality is first-class on Windows as well as Unix-like hosts
- the authoritative local access contract is Unix HTTP/UDS or loopback TCP and
  Windows loopback TCP; peer access is HTTPS/TCP
- the canonical daemon interface is documented in
  [`./atm-daemon/http-api.md`](./atm-daemon/http-api.md) and ADR-033
- route-specific schemas, HTTP status codes, and the OpenAPI artifact are
  owned by that contract rather than restated piecemeal across product docs
- the current daemon HTTP resource surface covers:
  - `send`
  - `ack` through the send-shaped acknowledge request
  - `read`
  - `clear`
  - `doctor`
  - daemon heartbeat/runtime liveness exchange
- S.5 planning adds `atm list` as a distinct CLI surface; S.7 owns the
  implementation line that refines the current queue-query packet mapping
  instead of assuming the old multi-message `read` response shape is still the
  final product contract
- retained `log`, `teams`, and `members` remain outside the daemon
  request/response packet family in the current Phase S line
- Phase S planning is tracked in [`plan-phase-S.md`](./plan-phase-S.md)
- durable ATM state is one host-scoped SQLite database at
  `~/.atm/db/mail.db`; the daemon is the only writer, while direct read-only
  SQLite consumers remain an allowed system integration path
- the thin-client extension surface should center on `send` and `receive`
  over the shared ATM protocol, while the retained CLI may continue to expose
  `ack` as a user-facing workflow
- Phase U removed the active `metadata.atm` namespace from the approved
  compatibility schema; the authoritative schema is
  [`atm-message-schema.md`](./atm-message-schema.md) and the planning record is
  [`plan-phase-U.md`](./plan-phase-U.md)

## 2. Scope

Product requirement ID:
- `REQ-P-SCOPE-001` The rewrite retains the documented command surface and
  migrates ATM mail/runtime ownership from filesystem JSON plus mailbox locks
  to SQLite plus a singleton daemon without intentionally removing retained
  functionality.

Satisfied by:
- intentionally undecomposed product requirement; this governs overall rewrite
  scope and is enforced across the workspace rather than by one crate-local ID

- `REQ-P-RUNTIME-001` Production ATM commands must connect to the daemon and
  auto-start it when absent.

  Phase BY exception (ADR-071): `atm register` never starts the daemon. It
  returns a typed unavailable error when no daemon answers; the SessionStart
  hook ignores a nonzero exit. An API older than 1.19.0 or an absent roster
  row produces a warning and a successful exit.

- `REQ-P-RUNTIME-002` Daemon singleton is ATM daemon requirement `#1`:
  exactly one `atm-daemon` process may exist per OS account per host. (Rand,
  2026-09-08.) A container is its own host for this requirement. (Rand,
  2026-09-08.) Daemons serving separate OS accounts on one physical machine
  are not a violation. (Rand, 2026-09-08.) No code path may intentionally or
  accidentally allow a second daemon for the same OS account to reach serving
  state.

- `REQ-P-RUNTIME-003` Daemon singleton enforcement per OS account per host
  must use multiple guard layers. (Rand, 2026-09-08.)
  - a pre-spawn launch gate that serializes daemon creation attempts
  - a daemon-side startup gate that refuses serving state when ownership is
    already held
  - a static lint/CI gate that rejects test-only or ad hoc daemon launch
    patterns
  No test, tool, or alternate CLI path is exempt from these guards.

  Required behavior across `REQ-P-RUNTIME-001` through
  `REQ-P-RUNTIME-003`:
  - the production CLI/runtime path first attempts to connect to an
    already-running daemon
  - if the daemon is not running, the production CLI/runtime path auto-starts
    it and retries once
  - if daemon auto-start still fails, ATM must fail clearly with recovery
    guidance
  - no production path may silently bypass the daemon by talking directly to
    SQLite or inbox files
  - every daemon launch path is subordinate to `REQ-P-RUNTIME-002` and
    `REQ-P-RUNTIME-003`

- `REQ-P-RUNTIME-004` The supported same-host topology is one OS-user-scoped
  daemon, one OS-user-scoped SQLite database, and one OS-user-scoped retained
  log root serving multiple ATM workspaces with different `ATM_HOME` values.

  Required behavior:
  - distinct workspaces on the same host may carry different `ATM_HOME`
    values while still sharing:
    - one daemon singleton
    - one durable SQLite root
    - one retained observability root
  - concurrent same-host `send`, `read`, and `ack` traffic from different
    workspaces must not leak mailbox, roster, or retained-log state across
    team/workspace boundaries
  - release evidence for this topology must include at least one shared-host
    smoke lane that proves two or more workspaces share one daemon/database/log
    root while concurrent `send` / `read` / `ack` traffic succeeds
  - any release claim that ATM is production-ready for `10+` same-host
    workspaces must cite explicit accepted evidence for that `10+` topology in
    the readiness record; absent that evidence, the release must not claim the
    broader `10+` same-host scale target

- `REQ-P-RUNTIME-005` Same-host daemon timeout handling must preserve an
  explicit retry-safety contract for side-effecting commands.

  Required behavior:
  - the daemon may continue running accepted request work after a caller-side
    local IPC deadline expires
  - read-only commands may continue to use retryable same-host timeout
    failures
  - side-effecting commands that exceed the caller-visible deadline after
    dispatch begins must not return a generic retry-safe timeout surface
  - same-host side-effecting timeout failures must return a distinct
    machine-readable error code that means "the command may have executed"
  - recovery guidance for that distinct timeout must tell callers to inspect
    mailbox or service-side effects before retrying

- `REQ-P-RUNTIME-006` Every standard `atm-daemon` launch path—including the
  shared CLI/graft auto-start path, LaunchAgent/launchd plists, and equivalent
  OS-native service launchers—must sanitize its inherited environment before
  `atm-daemon` starts. It must strip `ATM_TEAM`, `ATM_IDENTITY`, and
  `ATM_ENVIRONMENT` before exec (for example, `/usr/bin/env -u` on supported
  Unix launchers or the platform equivalent), so the daemon never receives
  ambient caller-identity variables at process start.

  Required behavior:
  - every standard launch entry point applies the same three removals before
    daemon exec; the CLI/graft auto-start path is not exempt
  - sanitation is pre-exec defense in depth, not a daemon runtime self-check
    and not a replacement for `REQ-CORE-CONFIG-001`'s prohibition on daemon
    ambient identity/team fallback
  - daemon production code must not read, default from, or report these three
    values as caller context; resolved caller identity/team arrive only in
    typed request data from the invoking CLI/graft process

- `REQ-P-DAEMON-PARTITION-001` Phase R daemon cleanup work must use one
  explicit daemon-private partition map so ownership, review scope, and later
  lint enforcement do not depend on ad hoc file boundaries.

- `REQ-P-DAEMON-LIFECYCLE-001` Daemon lifecycle and singleton teardown rules
  must define a positive safe-order contract:
  - keep stable host-wide lock file paths for `launch.lock` and `owner.lock`
    on every supported operating system
  - clear or invalidate owner-visible ownership metadata while the live
    advisory lock is still held
  - release the live advisory lock only after the owner metadata is no longer
    published as current
  - if cleanup cannot complete safely, fail closed rather than publishing an
    ambiguous ownership state

- `REQ-P-DAEMON-SWITCH-001` The `daemon-switch` control plane must provide a
  typed, temporary managed-service launch overlay for the selected matched ATM
  CLI/daemon pair.

  Required behavior:
  - it may select only `mutual-tls` or `plaintext-test` peer-wire security;
    raw daemon arguments, environment selection, durable plaintext settings,
    alternate endpoints/roots, and generic service-editing interfaces are
    forbidden
  - before any service/configuration mutation it must validate the explicitly
    selected CLI/daemon pair and named managed service, capture the accepted
    original launch specification, and atomically persist owner-only recovery
    state with service/pair identity, requested mode, original and overlay
    digests, and transaction phase
  - it must follow the bounded transaction `capture -> stop proof -> typed
    overlay -> paired start/doctor proof -> exact restore -> paired normal
    start/doctor proof`; a crash or failure must preserve enough state for an
    explicit recovery command rather than guessing or silently repairing
  - an incomplete overlay session blocks normal pair switching/restart and a
    second overlay session until explicit recovery validates and restores the
    captured original configuration; ambiguous, missing, changed, or
    unsupported service configuration fails closed before an unsafe mutation
  - adapters must preserve platform-native ownership: an owned macOS
    LaunchAgent plist copy or an owned systemd `--user` drop-in.  They must
    not rewrite an unknown source configuration or start a direct child
    daemon as fallback.  Windows has no temporary-launch adapter: the managed
    daemon is a per-user scheduled task and `temporary-launch` fails closed
    (ADR-053 amendment 2026-09-05)
  - after successful restoration, the same selected pair starts through the
    ordinary managed service without the temporary argument and doctor proves
    normal mTLS/default state; selected-pair and applicable signing gates
    remain mandatory for every lifecycle-changing operation
- `REQ-P-DAEMON-SWITCH-002` `daemon-switch` switches one matched CLI/daemon
  pair in exactly three ordinary situations: `switch --release
  <X.Y.Z|latest>` selects the platform's stable published release without
  caller-supplied binary paths; `switch --prerelease <X.Y.Z|latest>` selects
  a GitHub prerelease Release, checksum-verifies and stages its manifest-
  declared host archive, applies the platform's required signing, and leaves
  the Homebrew formula unchanged; and `switch --worktree <path>` selects a
  dogfooding worktree build.  Both release selectors resolve through the
  GitHub Releases API and fail explicitly when offline.  A worktree switch
  requires an exact `prerelease/vX.Y.Z` tag on its
  HEAD, where `X.Y.Z` equals the workspace and both release binaries; `--bump`
  may run the patch++ prerelease-tag helper and release build first.  The tag
  prevents speculative code from reporting a released version.  Each mode
  verifies the pair, switches selectors, restarts the one managed daemon, and
  ends with `status --doctor` on macOS, Linux, and Windows.  Raw `--cli` /
  `--daemon` paths remain only for fixtures and Colima; a pair outside a
  platform release root that reports a published version is refused unless the
  caller explicitly opts out.  All other daemon-switch ceremony is deferred to
  a later plan (Rand, 2026-09-05 and 2026-09-09; ADR-053 amendments; issue
  #1350).
  - evidence may expose redacted service metadata, pair identity, mode,
    digests, phase durations, and recovery outcome, but never private keys,
    certificate contents, raw trust records, or primary-database state
  - implementation is outside `atm-http-runtime`, the canonical HTTP/router/
    persistence path, direct-peer connector, and benchmark timed profile;
    it must launch only the Tokio/Axum daemon target and must not modify the
    frozen synchronous legacy daemon

  This requirement is governed by ADR-053 and composes with ADR-026,
  ADR-047, ADR-052, `REQ-P-BENCHMARK-001`, and
  `REQ-CORE-TRANSPORT-002B1`.

  Herdr entry-management addendum (AY.5): the same operator control plane
  additionally exposes exactly `herdr-entry install`, `remove`, and `status
  [--repair]`. This is an explicit, independent transaction; ordinary
  `switch`, `restart`, `restore`, and daemon startup never invoke it. The
  command reads Herdr configuration and its ordered endpoint list only from
  native `atm doctor --json`: `configured: true` is required for install,
  `false` is a safe refusal, and null, missing, malformed, or nonzero doctor
  output is `HERDR_DOCTOR_UNREADABLE` (exit 4), never a Python fallback.
  
  Herdr restart-coordination addendum (AY.6): `restart --restart-herdr
  [<default-or-session>]` is a distinct, explicit operator action. It selects
  exactly one endpoint from native doctor data and the AY.5 owned-entry
  projection; an omitted selector is valid only for one configured endpoint.
  Socket-path, foreign/missing, or journal-active entries fail closed. When
  the doctor reports that the installed client is newer than the running
  server and `capabilities.live_handoff` is exactly true, it invokes the
  selected scoped `herdr server live-handoff`; otherwise it emits a pane-loss
  warning and requires `--stop-herdr-panes` before scoped `server stop` and
  entry-owned relaunch. It never invokes `herdr update`, starts or restarts
  ATM, takes ownership of Herdr, or runs implicitly during switch, restore, or
  ordinary restart. Every command and the whole operation are deadline-bound;
  a fresh native doctor read must report the selected endpoint `ok` before
  success. The single JSON envelope uses exit 0/3/4. Exact refusals are
  `HERDR_NOT_CONFIGURED`, `HERDR_DOCTOR_UNREADABLE`,
  `HERDR_RESTART_ENDPOINT_REQUIRED`, `HERDR_RESTART_ENDPOINT_UNKNOWN`,
  `HERDR_RESTART_SOCKET_PATH`, `HERDR_RESTART_PANES_ACK_REQUIRED`,
  `HERDR_RESTART_NO_LIVE_HANDOFF`, `HERDR_RESTART_TIMEOUT`, and
  `HERDR_RESTART_VERIFY_TIMEOUT`; an Herdr/entry failure is
  `HERDR_RESTART_HERDR_FAILED`. Before an ordinary ATM restart mutates its
  managed service, daemon-switch re-reads doctor and refuses all
  `client_server_mismatch` endpoints with `HERDR_RESTART_ENDPOINTS_PENDING`.
  Default and named sessions receive deterministic per-user native entry
  identifiers; an endpoint configured with explicit socket-path provenance is
  externally owned and is refused. Every owned object carries
  `managed-by=atm daemon-switch` and a canonical-render digest.

  Install journals `planned -> written -> registered -> verified` durably
  before each mutation, atomically writes the owned object, registers it with
  the native per-user manager, verifies marker/digest/registration, then
  completes the journal. Remove verifies ownership first and unregisters then
  deletes only a marker-bearing, digest-matching object. An incomplete journal
  blocks install/remove; `status --repair` either completes verified
  registration or unregisters and removes the marker-bearing partial object.
  Foreign collisions, digest mismatch, Windows account/session mismatch, and
  ambiguity fail closed without overwrite or deletion. Every result is exactly
  one stdout JSON object with `ok`, `code`, `message`, `remedy`, and `entries`;
  success exits 0, safe refusals exit 3, and operational failures exit 4.

- `REQ-P-DAEMON-DISPATCHER-001` Request work accepted by the daemon must remain
  tracked by runtime-owned drain accounting until it finishes or is cancelled.
  Detached untracked request execution is forbidden even when the transport
  remains single-request-per-connection.

- `REQ-P-DAEMON-LANES-001` Background daemon lanes must use rollback-safe
  startup and shutdown sequencing:
  - partial start failure must stop every lane already started
  - shutdown must attempt every lane cleanup path before final ownership
    release
  - partial lane failure must not leave the runtime in ambiguous ownership
    state

- `REQ-P-PLATFORM-001` ATM `1.0` supports macOS, Linux, and Windows as
  first-class operating systems for the retained product surface.

- `REQ-P-PLATFORM-002` Feature parity across supported operating systems is a
  release requirement, not a best-effort goal.

  ADR-071 exception: direct Claude socket delivery is Unix-only. Windows
  returns a typed unsupported result and uses the logged configured fallback.
  Codex queue delivery is supported on macOS, Linux and Windows.

  Required behavior:
  - every retained ATM feature required for `1.0` must work on every supported
    operating system
  - daemon functionality must not be considered "supported" on an operating
    system when the result is compile-only support, `daemon_unavailable`
    stubs, or documentation that instructs users to switch operating systems
  - implementation differences by operating system are allowed only behind
    documented product and crate-local boundaries and must preserve the same
    observable product behavior, error semantics, and test obligations
  - a feature that lacks one supported-operating-system implementation is
    incomplete and must not be documented as production-ready
  - peer authority canonicalization is platform-identical. DNS/DDNS is the
    portable baseline; a `.local` authority is available on any supported OS
    only when that OS has an mDNS resolver. When mDNS is unavailable (including
    a Windows installation without the facility enabled), resolution fails
    closed with actionable recovery to use DNS/DDNS or enable mDNS; it must not
    fall back to a durable or inferred IP alias

- `REQ-P-PLATFORM-003` The published release archive set is manifest-declared
  (`release/publish-artifacts.toml`).

  Required behavior:
  - the archive set MUST include x86_64 and aarch64 Linux (gnu), x86_64 and
    aarch64 macOS, and x86_64 Windows
  - every target is built natively on a matching runner (no cross-linking)
  - every target is carried by the same packaging path and produces
    checksummed archives (sha256) alongside every other target
  - adding a target is a manifest change plus docs, never a workflow fork

### 2.1 In Scope

- one binary: `atm`
- one primary library: `atm-core`
- SQLite-backed ATM mail source of truth
- SQLite-backed team roster source of truth
- singleton daemon runtime
- Phase AI target daemon API: Unix HTTP over local UDS and loopback TCP,
  Windows HTTP over loopback TCP, and HTTPS over TCP for remote
  peers. AI.1 intentionally retains the pre-migration local IPC baseline; the
  local HTTP target becomes live in AI.6 and the remote HTTPS target in AI.9.
- Claude-compatible JSONL inbox ingress and export
- configuration resolution
- caller identity resolution through explicit CLI override or invoking-shell
  `ATM_IDENTITY`
- file-reference policy handling for `send --file`
- origin-inbox merge / ingest compatibility for Claude-owned inbox files
- ATM-owned read/ack/clear/task state in SQLite
- daemon and per-team escalation-recipient state in SQLite
- lead and escalation-recipient notifications for repeated or blocked tasks
- structured logging through `sc-observability`
- log query and follow through `sc-observability`
- local diagnostics through `atm doctor`
- the Phase `AX` additive CLI feature `atm escalation`
- local team discovery and recovery through `atm teams`
- local roster verification through `atm members`
- native agent/plugin notification interface
- the retained local team recovery surface:
  - `atm teams`
  - `atm members`
  - `atm teams add-member`
  - `atm teams backup`
  - `atm teams restore`
- task metadata carried in the mail envelope
- JSON output mode
- human-readable output mode

### 2.2 Out Of Scope

- long-lived durable remote-delivery queueing
- broad plugin host framework beyond the ATM agent notification/runtime
  interface
- CI monitoring
- TUI and MCP features
- routine daemon process spawning as a correctness test strategy
- a test-only daemon launch path
- manual daemon-start discipline as a product requirement
  - production CLI auto-start when the daemon is absent is in scope under
    `REQ-P-RUNTIME-001`
- `atm status` in the initial rewrite
- separate `atm tail` command in the initial rewrite
- team lifecycle management outside the retained local recovery surface
  (`atm teams`, `atm members`, `atm teams add-member`, `atm teams backup`,
  `atm teams restore`)

### 2.3 Release Distribution Scope

Product requirement ID:
- `REQ-P-RELEASE-001` The `1.0` retained-surface release must replace the
  previously published `agent-team-mail` CLI/core distribution channels from
  this repo without requiring downstream users to adopt new crate identities.

- `REQ-P-RELEASE-002` Channel parity for the replacement release is limited to
  the historical release channels that actually existed for the old repo:
  crates.io, GitHub Releases, and Homebrew.

- `REQ-P-RELEASE-003` Crate/package identity continuity must be preserved by
  publishing the retained CLI/core replacement under the legacy package names
  `agent-team-mail` and `agent-team-mail-core` while keeping the installed CLI
  binary name `atm`.

- `REQ-P-RELEASE-004` **Superseded in part by ADR-050.** ATM owns its release
  manifest, declared artifacts and destinations, and release evidence. The
  shared release-process implementation — workflows, actions, helpers,
  publisher/channel-agent prompts, bootstrap, and tests — is owned only by
  `sc-publish` and installed into ATM byte-for-byte through its canonical
  installer. ATM must repair a shared defect upstream rather than locally
  modifying a synchronized shared file.

- `REQ-P-RELEASE-005` Windows installation must be first-class for `1.0`
  without requiring Rust tooling or manual archive extraction; `winget` is
  therefore a required additional release channel even though it was not part
  of the historical `agent-team-mail` release system.

- `REQ-P-RELEASE-006` Release prerequisites that depend on account-level
  distribution infrastructure must be made explicit in the repo-owned release
  plan before `1.0` release automation is considered complete.

- `REQ-P-RELEASE-007` ATM release identifiers must be strict SemVer. The
  project supports opt-in prerelease builds such as `1.3.2-beta.1` and
  `1.3.2-alpha.1`; prereleases are never the default customer channel.

- `REQ-P-RELEASE-008` Once immutable releases are enabled, every future ATM
  GitHub release must satisfy the fail-closed integrity contract in the
  [phase-bc plan](./plans/phase-bc/phase-bc-plan.md): complete draft-first
  assembly; exact equality among the gated source, build checkout, tag, and
  release receipt; asset digest agreement with `checksums.txt`; immutable
  tag/assets; verify-only same-tag retries; and production execution from the
  trusted workflow ref and qualified `sc-publish` revision. An indeterminate
  setting, permission, source, digest, or receipt result must stop before the
  next tag, registry, or channel mutation. Post-publication receipt and
  attestation verification gate downstream promotion, not initial release
  publication.

Required behavior:
- the `1.0` release must publish the retained CLI and core crates under the
  legacy crates.io package names:
  - `agent-team-mail`
  - `agent-team-mail-core`
- the `atm` binary name remains the installed CLI entrypoint
- the release channels that were already part of the historical
  `agent-team-mail` release system and must be replaced from this repo are:
  - crates.io
  - GitHub Releases
  - Homebrew
- `winget` is not a historical release channel for `agent-team-mail`, but it
  is a required new `1.0` release channel so normal Windows users can install
  ATM without Rust tooling or manual zip handling
- Homebrew release automation depends on the existing `randlee/homebrew-tap`
  tap and requires `HOMEBREW_TAP_TOKEN` to be configured in `atm-core` GitHub
  secrets before the release workflow can update formulas from this repo
- `winget` release automation uses the `randlee` namespace with package ID
  `randlee.agent-team-mail`
- the first `winget` release requires a one-time manual manifest submission to
  `microsoft/winget-pkgs`; after that initial submission, later releases may
  be automated from this repo
- automated `winget` release wiring requires a dedicated
  `WINGET_GITHUB_TOKEN` repo secret
- `WINGET_GITHUB_TOKEN` must be a PAT with permission to create branches / PRs
  against the `randlee/winget-pkgs` fork used by the release workflow
- release readiness proof for `winget` must validate successful submission or
  manifest update dispatch; it cannot require same-day installability because
  Microsoft review introduces a normal 1-2 day publication lag
- the normal Homebrew `atm` formula tracks stable releases only; prereleases
  are published, when approved, through an explicit opt-in `atm-beta` formula
  in the project-owned tap
- immutable-release enablement occurs only after every reachable stable,
  manual, prerelease, and channel writer is compatible and the runtime has an
  approved least-privilege credential that can read the repository setting
- pre-enablement releases remain historical mutable records and must not be
  rewritten to simulate the future invariant

### 2.4 HTTP Compatibility Scope

Product requirement ID:

- `REQ-P-HTTP-COMPAT-001` The daemon HTTP API has a strict, independently
  declared SemVer version. Product release versions identify builds only; they
  are never a compatibility gate on any link that speaks the HTTP API.

The HTTP API links this requirement governs (ADR-061 D1, HTTP/peer API row):

- CLI → daemon: the `atm` CLI and the local daemon on the same host
- daemon ↔ daemon: peer daemons on different hosts (cross-host delivery,
  acknowledgement and peer doctor)
- graft → daemon: an in-process `atm-graft` session (including Hermes
  profiles through `hermes-atm`) and the local daemon

Required behavior:

- `/v{major}/atm` and the HTTP API's declared SemVer have the same major;
  different major versions fail before a write with a typed compatibility
  error
- on every governed link, compatibility is decided by the HTTP API major
  (`HTTP_API_VERSION`); the local links (CLI → daemon, graft → daemon) also
  compare the explicit `CLI_SCHEMA_VERSION`; peer links also require the same
  `peer_wire_security` mode
- `atm`, `atm-daemon` and `atm-graft` product release strings are never
  compared to decide compatibility on any governed link, including two hosts
  running different releases; they are reported only as diagnostic evidence
  (doctor output, smoke and benchmark reports)
- each host still reports a coherent, ready local CLI/daemon pair; that local
  readiness check is separate from cross-host compatibility
- smoke, integration and release harnesses apply the same rule: a cross-host
  or graft lane never fails on a release-string difference alone
- an additive endpoint, optional JSON field, response field, or error detail
  increments the HTTP API minor version and must preserve successful
  communication for clients and servers sharing the same major; patch versions
  are corrective only and do not add or remove contract elements
- requests accept omitted additive fields with documented defaults and servers
  ignore unknown additive fields; an operation requiring a new capability must
  declare that requirement rather than relying on a minor-version mismatch
- OpenAPI, generated clients, and compatibility tests are the authoritative
  proof of this contract

## 3. External Contracts

Product requirement ID:
- `REQ-P-CONTRACT-001` External path/config/store/observability contracts must
  match the documented retained ATM behavior for the active architecture line.

Satisfied by:
- `REQ-CORE-CONFIG-001` for home/path/config resolution aspects
- `REQ-CORE-RUNTIME-001` for durable mail/roster store ownership aspects
- `REQ-CORE-INGEST-001` for config ingest and historical Claude inbox ingest
  compatibility aspects
- `REQ-CORE-MAILBOX-001` for persisted mailbox atomicity plus historical Claude
  inbox write/read compatibility aspects
- `REQ-ATM-OBS-001` for CLI observability bootstrap/integration aspects
- `REQ-CORE-OBS-001` for ATM observability boundary/query-model aspects

### 3.1 Home And Path Resolution

Workspace/config resolution order:
1. `ATM_HOME` when set and non-empty
2. OS home directory

Runtime-root rule:
- under planned ADR-026, neither the invocation directory nor `ATM_HOME` is a
  selector for daemon socket, lock, or SQLite durable-state paths; those derive
  from one OS-user `HostRuntimeScope`
- retained logs follow their host-scoped root under ADR-011 (or explicit
  `ATM_LOG_DIR`), independently of workspace `ATM_HOME`
- the invocation directory and `ATM_HOME` remain workspace/config discovery
  inputs only

Required workspace/config paths:
- `{ATM_HOME}/.claude`
- `{ATM_HOME}/.claude/teams`
- `{ATM_HOME}/.claude/teams/{team}`
- `{ATM_HOME}/.claude/teams/{team}/config.json`
- `{ATM_HOME}/.claude/teams/{team}/inboxes/{agent}.json`
- `{ATM_HOME}/.config/atm/config.toml`
- `{ATM_HOME}/.config/atm/state.json`
- `{ATM_HOME}/.config/atm/share/{team}/`

Required host-runtime paths:
- the canonical endpoint, `launch.lock`, and `owner.lock` derive only from
  `HostRuntimeScope.runtime_root`
- the one SQLite durable database derives only from
  `HostRuntimeScope.durable_state_root`
- the retained log file derives only from the ADR-011 host log root unless
  `ATM_LOG_DIR` explicitly overrides it

### 3.1.1 Security And Durability Boundaries

Product requirement IDs:
- `REQ-SEC-001` All user-supplied team and agent name segments must be
  validated before path construction.
- `REQ-SEC-002` JSON number normalization must not allocate unbounded memory.
- `REQ-DURABILITY-001` Atomic-write temp file names must be globally unique
  within a process.

Required behavior:
- valid team/agent path-segment characters are limited to:
  - alphanumeric
  - hyphen
  - underscore
  - period
- team/agent segments must reject:
  - empty strings
  - path separators
  - `..` sequences
  - consecutive periods
  - leading periods
  - platform-specific path escapes that could break out of the intended ATM
    home subtree
- validation must happen before any path construction in address parsing or
  home/path helpers

Product requirement ID:

- `REQ-CORE-IDENTITY-CHAT-001` ATM must support an optional chat-id as an
  independent component of a sender or recipient identity.

Required behavior:

- canonical address grammar is `<agent>[:<chat-id>]@<team>[.<host>]`
- `agent[:<chat-id>]` is the canonical agent-identity grammar used wherever a
  full team/host address is not required; therefore `agent:XXX` means agent
  `agent` with chat-id `XXX`
- CLI address composition is equivalent to canonical text: base agent plus
  `--team <team>` yields logical `agent@team`; adding `--chat-id XXX` yields
  logical `agent:XXX@team`, before a single normalization to the structured
  address
- for `atm send`, `--host <host>` qualifies the resolved recipient as
  `agent@team.host`; it is equivalent to spelling that host in the recipient
  address, passes through ADR-040 trusted-host canonicalization, and supplying
  both forms with different canonical hosts fails before daemon dispatch
- caller chat-id resolution is ordered: qualified `--as <agent>:<chat-id>`,
  then `--chat-id`, then `ATM_CHAT_ID`, then a chat-id embedded in
  `ATM_IDENTITY=<agent>:<chat-id>`, then no chat-id. An explicit unqualified
  `--as <agent>` is a complete caller override and selects no chat-id.
- `agent`, `team`, and `chat-id` use the safe segment alphabet already
  required above; only the address parser interprets `:` and `.` delimiters
- storage keeps nullable source and destination chat-id columns rather than
  concatenating a chat-id into an agent-name column
- reads render a present source chat-id in `from` as `agent:chat-id`; writes,
  nudges, replies, and acknowledgements preserve the full destination address
- `agent` without a chat-id, `agent:chat-a`, and `agent:chat-b` are distinct
  identities for inbox visibility and owner-only mutations
- `atm read --agent <agent>` searches that agent across all chat IDs;
  `atm read --agent <agent> --chat <chat-id>` narrows to one chat identity
- chat-id is not a daemon session, transport-session, or message-thread field
- JSON number normalization must cap exponent-driven string expansion at 64
  characters
- if exponent expansion would exceed 64 characters, ATM must:
  - return the original raw numeric string unchanged
  - emit a structured warning using
    `AtmErrorCode::WarningMalformedAtmFieldIgnored`
- atomic persistence helpers must use temp-file names that are unique for each
  write attempt targeting the same destination path from the same process
- timestamp-only temp-file suffixes are not sufficient for the durability
  contract because rapid same-process writes can collide

### 3.2 Team Mail Store

Per-team layout:
- `{ATM_HOME}/.claude/teams/{team}/config.json`
- `{ATM_HOME}/.claude/teams/{team}/inboxes/{agent}.json`
- optional origin inbox files:
  - `{ATM_HOME}/.claude/teams/{team}/inboxes/{agent}.{origin}.json`

The rewrite retains origin-file merge behavior for read and wait paths because it is part of the current file-based mail surface and does not require the daemon.

Historical shared inbox file-container rule:
- the prior Claude inbox container at
  `{ATM_HOME}/.claude/teams/{team}/inboxes/{agent}.json` used one top-level
  JSON array of inbox messages
- that `.json` array shape is historical-only after `ADR-019`; it is not a
  live production compatibility path for accepted send/read behavior
- any retained repair/rebuild or salvage handling for malformed Claude inbox
  JSON exists only for historical compatibility tooling and must not redefine
  current runtime requirements

### 3.2.1 Message Schema Ownership And Compatibility

Product requirement ID:
- `REQ-P-SCHEMA-001` ATM must preserve explicit ownership boundaries between
  Claude Code-native message schema, legacy ATM compatibility schema, and
  forward ATM metadata schema.

Satisfied by:
- `REQ-CORE-MAILBOX-001` for persisted inbox read/write compatibility
- `REQ-CORE-WORKFLOW-001` for ATM workflow semantics layered onto compatible
  message representations

Required rules:

- Claude Code-native message schema is owned by Claude Code
- ATM must not redefine Claude-native fields as if ATM owned them
- ATM read must accept:
  - Claude Code-native messages
  - legal ATM additive derivative messages, including historical top-level
    additive compatibility records and tolerated `metadata.atm` derivatives
- no normal ATM runtime/query path may depend on ATM-owned machine-state reads
  from Claude JSON
- no `metadata.atm` namespace may survive in active compatibility output
- retained `message_id` is the ULID text form of the one logical ATM message
  identity
- ATM-owned workflow, delete/close, expiry, sender-projection, and repair
  state must live in SQLite-owned state, not in shared JSON
- write-path validation may reject wrong-format ATM-owned compatibility fields
  with descriptive errors
- read-path validation failure for additive ATM fields must trigger warning +
  degradation logic rather than failing the overall message read
- a separate ATM-native inbox remains deferred; on the earlier compatibility
  line, the shared inbox remained compatibility-only
`REQ-P-SCHEMA-001` is owned by:

- [`claude-code-message-schema.md`](./claude-code-message-schema.md)
- [`atm-message-schema.md`](./atm-message-schema.md)
- [`legacy-atm-message-schema.md`](./legacy-atm-message-schema.md)
  (historical only; its `metadata.atm` coverage was superseded and removed
  from the active compatibility design in Phase U)
- [`atm-core/design/dedup-metadata-schema.md`](./atm-core/design/dedup-metadata-schema.md)
  §2.2 and §3.3 for forward ATM alert-field placement and sender-side dedup
  semantics

### 3.2.2 Shared File Ownership And Mutation Classes

Product requirement ID:
- `REQ-P-FILEIO-001` Every live file operation must declare file ownership,
  mutation class, and the single commit path used for persistence.

Required rules:

- every live file path must be classified as one of:
  - Claude-owned
  - ATM-owned
  - shared/de-facto interoperable
- ownership determines whether ATM is allowed to treat the file as writable
  source-of-truth state
- ATM-owned machine state must have one documented write path per file family
- ad hoc write logic at leaf call sites is prohibited for live shared state

Operation classes:

- `read_only`
  - no lock acquisition
  - no temp-file write
  - no persistence side effect
- `read_possible_write`
  - initial unlocked read is allowed
  - if the read determines no change is needed, return without locking
  - if the read determines a change is needed, the operation must enter the
    shared write-commit path before persisting anything
- `read_modify_write`
  - mutation is expected
  - persistence must still flow through the shared write-commit path

Shared write-commit path requirements:

- the mutation plan must be computed from a concrete input snapshot
- before replacing the live file, ATM must prove source freshness by either:
  - compare-and-swap against the exact snapshot identity/content that was read,
    or
  - lock, reread current state, recompute the mutation from the fresh state,
    then commit
- `read -> mutate -> lock -> blind rename` is not a valid write path
- every successful commit of shared mutable structured state must use the
  documented atomic replacement helper family

Source-of-truth guardrails:

- ATM must not rely on full-file rewrite of Claude-owned files as the long-term
  source of truth for ATM-local workflow state
- if ATM-local semantics need durability independent of compatibility exports,
  that state must live in the ATM-owned SQLite store
- when a legacy compatibility path still rewrites a non-ATM-owned shared file,
  the requirements and architecture docs must call out the limitation

### 3.3 Configuration Resolution

Configuration resolution order:
1. CLI flags
2. environment variables
3. repo-local `.atm.toml`
4. global `{ATM_HOME}/.config/atm/config.toml`
5. defaults

Required config fields:
- default team for config/bootstrap flows that explicitly consume ATM config
  defaults; it is not a runtime caller-team fallback for commands governed by
  the caller-context matrix

Supported optional config fields:
- global `$HOME/.atm.toml` `[claude_socket].enabled` and
  `[codex_queue].enabled` independently select direct delivery and default to
  true; `[codex].binary_path` optionally selects the Codex executable. The
  pure `DirectSessionConfig` parser is shared by daemon-bootstrap at startup
  and CLI doctor. Changes take effect when the daemon restarts (ADR-071).
- `[atm].team_members`
- `[atm].aliases` is retired (below, and `REQ-ROSTER-NAME-007/008`): atm
  ignores it except for the doctor pane-alias diagnostic

Runtime caller-context rules:
- Phase BY exceptions to the rules below are the Running-session lookup and
  restricted unregistered send in §4.1. The latter alone may use the target
  team or repo `default_team` when neither `ATM_TEAM` nor `--team` supplies it.
- repo-local `.atm.toml` `[atm].identity` and the legacy top-level `identity`
  key are not valid runtime identity fallback for the retained multi-agent ATM
  model
- repo-local `.atm.toml` `[atm].default_team` is not a valid runtime caller
  team fallback for commands that require caller context
- the authoritative command-by-command caller-context matrix is
  `docs/requirements.md` §4.1
- runtime identity must come from:
  - explicit command override when supported
  - `ATM_IDENTITY`
- runtime caller chat-id must come from the caller-context precedence in
  `docs/requirements.md` §4.1; `ATM_CHAT_ID` is the environment-level source
  and a qualified `ATM_IDENTITY` is its lower-precedence fallback
- runtime caller team for commands that require it must come from:
  - explicit command override when supported
  - `ATM_TEAM`
- Except for the Phase BY session lookup and restricted unregistered send,
  caller-owned CLI commands must resolve identity before daemon dispatch; if no
  valid identity exists, the CLI must fail locally and must not contact the
  daemon
- Except for those same Phase BY paths, caller-owned CLI commands must resolve
  required caller team before daemon dispatch; if no valid required caller team
  exists, the CLI must fail locally and must not contact the daemon
- daemon-backed caller-owned request DTOs must carry resolved caller identity
  as required request data
- daemon-backed caller-owned request DTOs must carry resolved caller team as
  required request data when the command requires caller team
- the daemon must not consult hook files, repo-local config, roster state, or
  daemon ambient `ATM_IDENTITY` / `ATM_TEAM` to fill missing caller context
- obsolete config identity fields (`[atm].identity` and legacy top-level
  `identity`) may remain temporarily for migration, but ATM must ignore them
  for runtime identity resolution and `atm doctor` must flag them for removal
- `.atm.toml` may define `[atm].team_members` as the baseline team roster that
  should always be present in `config.json`
- `.atm.toml` `[atm].aliases` is retired. Rand (2026-09-07): ".atm.toml
  is ONLY used by hmux and 'atm doctor' to display a warning if alias is
  not consistent. NOTHING else in atm uses .atm.toml alias." Member
  aliases live only in the roster (`REQ-ROSTER-NAME-002`); atm-core reads
  no alias table from `.atm.toml`; the only `.atm.toml` alias use in
  `atm` is the doctor pane-alias consistency warning
  (`REQ-ROSTER-NAME-008`).
- external post-send hook configuration was retired by #2591. A config
  containing `[[atm.post_send_hooks]]` must load with a typed warning and ignore the key;
  ATM does not execute external post-send hook commands
- retired `[atm].post_send_hook`, `[atm].post_send_hook_senders`,
  `[atm].post_send_hook_recipients`, and `[atm].post_send_hook_members` keys
  must also be ignored with a warning naming them and guidance to remove them
- config sections outside ATM-owned config, such as `[rmux]` or future
  `[scmux]`, are not ATM runtime config and must be ignored by `atm-core`,
  with one diagnostic-only exception: `atm doctor` may read
  `[[rmux.windows.panes]].alias` from the `.atm.toml` discovered from its
  caller cwd and compare it with the durable alias of the named pane member
  for that caller's `ATM_TEAM`
- that doctor comparison is validation only: it never supplies an alias to
  member creation, identity or recipient resolution, sends, or writes; it
  does not widen under `--all-teams`, and a missing or unparsable `.atm.toml`
  skips the comparison without failing doctor

### 3.3.1 Config And Schema Recovery

Product requirement ID:
- `REQ-P-CONFIG-HEALTH-001` Persisted ATM config and team JSON loading must
  recover at the narrowest safe scope and report precise diagnostics when
  recovery is not safe.

Satisfied by:
- `REQ-CORE-CONFIG-003` for config/team schema recovery and diagnostic policy
- `REQ-CORE-SEND-001` for send-time missing-config fallback and repair
  notification policy
- `REQ-CORE-MAILBOX-001` for mailbox record skip behavior

Required persisted-data classes:
- `compatibility-recoverable`
- `record-invalid`
- `document-invalid`
- `missing-document`

Required handling policy:
- compatibility-only schema drift may be recovered with documented,
  deterministic defaults
- malformed records inside a larger persisted collection should be skipped or
  quarantined individually when the rest of the document remains trustworthy
- malformed current-Claude root arrays must salvage segmentable valid message
  objects and emit explicit degraded warnings whenever localized recovery is
  possible
- malformed root documents or invalid root structure with no segmentable valid
  message units must fail with structured errors rather than guessed repairs
- missing persisted team config is a distinct `missing-document` condition and
  must not be collapsed into generic parse corruption
- identity and routing semantics must never be fabricated to keep a command
  running

Required diagnostics:
- failure class when known
- file path
- entity scope when known, such as member name or collection entry
- field name when known
- parser detail, including line and column when available
- recovery guidance when operator action is required

Operator examples and safe repair guidance live in
[`persisted-data-repair.md`](./persisted-data-repair.md).

### 3.3.2 Member Naming, Alias, And Herdr Agent Name

Rand (2026-09-07), the whole section in one line: "This really is a simple
UX abstraction. Both names work user facing, everything under the hood
used member-name except herdr which uses unique-name." Every requirement
below is that sentence spelled out: the alias is a user-facing token,
substituted for the member name at the CLI edge; storage, wire, mailbox,
audit and routing see only the member name; Herdr alone sees
`unique_name = alias ?? member name`, which must be unique across the
database.

Product requirement IDs: `REQ-ROSTER-NAME-001` through `REQ-ROSTER-NAME-010`.

Source rulings (Rand, 2026-09-07, verbatim): "the requirement comes from
herdr agent name MUST be unique which means herdr agent name must be unique
on atm database."; "herdr agent name = alias. if alias is null/empty, alias
would be equal to member name"; "this allows us to have the same name on
different teams (we should guarantee uniqueness of names per team already)
by simply adding an alias for the conflicting name."; "we call this 'alias'
because using the alias for cross-team messaging has value independent of
herdr."; "so basically, there should be a query across all team roster for
'unique-name' which would return alias ?? name."; "if the list of unique-name collides with a
proposed alias ?? name, add member must fail"; "the alias should never be
used in database." (scoped later the same day by Rand: "alias MUST be in
database AND in immutable roster in RAM"; the earlier sentence applies to
message, ack, audit and task-state rows only, see REQ-ROSTER-NAME-009);
"alias would be
acceptable at all user/agent facing interfaces and would immediately be
replaced at the ingress interface."

Definitions:
- canonical member name: the roster `agent_name`; the only name stored in
  any non-roster row
- alias: the optional roster attribute `metadata_json["alias"]`; an empty or
  whitespace-only alias is the same as no alias
- effective name (the Herdr agent name): the alias when present, otherwise
  the canonical member name; `effective(member) = alias ?? agent_name`

- `REQ-ROSTER-NAME-001` Canonical member names are unique within a team.
  `add-member` rejects a canonical name already present in the same team.
- `REQ-ROSTER-NAME-002` Effective names are unique across the whole ATM
  database: for any two distinct roster rows in any teams,
  `effective(a) != effective(b)`. The check covers every combination:
  canonical vs canonical, canonical vs alias, alias vs canonical, alias vs
  alias. It applies to members of every backend, not only Herdr members,
  because the backend may change later.
- `REQ-ROSTER-NAME-003` The same canonical name may exist in several teams
  when the effective names differ. The first member of a name in the
  database needs no alias; a later member of that name in another team must
  carry an alias, or an alias must already be on the earlier member. The
  rejection error names the conflicting team and member and states the
  `--alias` remedy.
- `REQ-ROSTER-NAME-004` Uniqueness is enforced inside the roster store's
  write transaction on every write path (`add-member`, `set-member`
  including alias change and alias clear, restore/import, daemon and HTTP
  member mutation), not only in the CLI. Two concurrent writers of the same
  effective name: exactly one succeeds. Removing a member or deleting a team
  frees its effective name.
- `REQ-ROSTER-NAME-005` Grammar: canonical names and aliases follow the ATM
  segment rules (ASCII letters, digits, `-`, `_`; non-empty). A member whose
  backend is Herdr additionally requires its effective name to satisfy
  Herdr's live-agent grammar `[a-z][a-z0-9_-]{0,31}`; this is validated when
  the member is added, when its alias changes, and when its backend becomes
  Herdr. Comparison is exact (case-sensitive); ATM does not fold case.
- `REQ-ROSTER-NAME-006` Every Herdr call for a member (prompt, get, wait,
  list matching, presence probe) targets the effective name, never the
  canonical name directly when an alias exists. Logs and doctor output show
  both (`member = team/agent`, `herdr_agent = <effective>`).
  - Socket transport and doctor endpoint reporting address roster session
    `default` through Herdr's default server socket; every other session name
    uses `sessions/<name>/herdr.sock`, unless explicit `[herdr] socket_path`
    takes precedence.
- `REQ-ROSTER-NAME-007` Ingress replacement: an alias is accepted wherever a
  member name is accepted (send recipient, `--as`, `ATM_IDENTITY`, read and
  peek filters, ack, `set-member`/`remove-member` arguments) and is replaced
  by the canonical name at daemon ingress (`REQ-ROSTER-NAME-010`), before validation, self-send
  checks, mailbox lookup, routing, audit and persistence. Resolution order:
  a canonical name in the addressed team wins (Rand, 2026-09-07: "`atm send
  bob` would send bob based on ATM_TEAM just like today"); then the roster
  alias. `.atm.toml` is not an input (see §3.3). Because aliases are unique
  database-wide, a bare alias with no `@team` resolves to its member in any
  team (cross-team addressing by alias alone). An unknown name falls through
  to the existing canonical parse/lookup error unchanged. An ambient
  activity observation attested to an alias is dropped on replacement.
- `REQ-ROSTER-NAME-008` `.atm.toml` pane `alias` keys are spawner input
  only. Rand (2026-09-07): ".atm.toml alias is ONLY read in doctor as a
  diagnostic message IF alias in roster != alias in .atm.toml". `atm
  doctor` emits one diagnostic line per pane whose alias differs from (or
  is missing in) the roster alias for the caller's team (§3.3); nothing
  else in `atm` reads a `.atm.toml` alias.
- `REQ-ROSTER-NAME-009` Upgrade. Rand (2026-09-07): "where we will run
  into issues are when upgrade occurs. if non-unique names show up in
  database, hmux spawn will reject a new member when its add-member call
  reuses a colliding effective name, so that should force the team to be
  re-constructed before it can actually go live in herdr." No migration
  rewrites, renames, aliases, or deletes existing roster
  rows, and opening a database that already holds duplicate effective names
  must not fail. On the next roster write, enforcement is delta-scoped: only
  effective names changed or added by that write are checked against the
  database-wide namespace. Untouched legacy collision rows remain readable and
  writable, and `atm doctor` reports them as findings. A write that creates a
  new collision fails with the `REQ-ROSTER-NAME-003` error naming every
  conflicting `(team, member)` pair and the `--alias` remedy; a write that
  repairs a colliding member, removes it, or changes only metadata while its
  effective name is unchanged succeeds. This lets operators repair legacy
  collisions one member at a time before a team goes live in Herdr. (2026-09-09)
  Delta-scoped enforcement is the retained ruling for upgrade compatibility:
  pre-existing collisions are doctor findings, not a blanket write lock.
  `hmux session` and `hmux launch` reuse existing roster rows and apply aliases
  through `update-member`; only `hmux spawn` registers a new member through
  `add-member`.
- Rand (2026-09-07) on why persistence is canonical-only: "by always using
  the non-alias name when writing to database, we avoid missing things on
  query. i.e. team-lead-alias becomes team-lead when written to database".
- `REQ-ROSTER-NAME-010` Alias parity at every CLI argument. Rand
  (2026-09-07): "From any cli command accepting team-member name, alias must
  be allowed AND substituted before sending over wire. i.e. atm send
  team-lead-alias <message> || atm send team-lead-alias@team <message> or
  any args i.e. --as team-lead-alias, --from team-lead-alias ..."; "basically
  if all prompts are written for either member name or alias, it will work
  the same". Every `atm` argument, option, or environment variable that
  names a team member (positional recipients, `name@team` forms, `--as`,
  `--from`, `--to`, member arguments of `atm teams`, nudge and doctor
  targets, chat-id and qualified-identity forms) accepts the alias. The
  substitution point is daemon ingress, not the CLI. Rand (2026-09-07): "I
  would probably allow the daemon to do the replacement. cli doesn't need
  to query for alias before sending. alias would be in immutable roster,
  so replacement on ingress to the daemon is the logical single point to
  translate." The CLI passes the token through unchanged; the daemon's
  request ingress (HTTP runtime, peer receive) replaces every member-name
  field against the in-memory roster before validation, self-send checks,
  mailbox lookup, routing, audit and persistence. The substitution point
  is the existing check, not a new one. Rand (2026-09-07): "the
  substitution point should be the point where team-member is checked
  against immutable roster in RAM already."; "It should simply change to
  instead of returning a bool/enum (member-valid), it would return
  (member-valid, member-name)". That membership check returns the
  canonical member name alongside validity, and every caller uses the
  returned canonical name from there on. A prompt or script
  written with aliases and the same prompt written with canonical names
  produce identical daemon-side handling and identical persisted rows.
  Cross-host: Rand (2026-09-07): "alias@team.host works". The sending
  daemon forwards the alias unchanged for a remote team; the receiving
  daemon's ingress substitutes the canonical name, so persisted rows are
  canonical on both hosts.

The full permutation matrix and its test mapping live in
`docs/plans/phase-ay/herdr-naming-test-matrix.md`.

### 3.4 Claude Settings Resolution

The system must resolve Claude settings for file-reference policy checks and,
for `atm register` and doctor, the `crossSessionInbound` value (ADR-071).

Resolution order:
1. explicit settings path override when provided internally
2. repo-local `.claude/settings.local.json`
3. repo-local `.claude/settings.json`
4. global `{ATM_HOME}/.claude/settings.json`

### 3.5 Observability Shared Integration Baseline

ATM depends on `sc-observability` as the shared logging/query/health substrate.

The shared surface ATM integrates against must support:
- structured log emission
- historical query of retained records
- follow/tail of new matching records
- filtering by severity
- filtering by structured key/value fields
- filtering by time window
- limit/order controls
- health reporting for the logging runtime

The current shared repo now exposes those generic capabilities. ATM must
integrate with them directly rather than preserving a local tracing-only
adapter.

Required integration rules:

- ATM must not implement a parallel ad hoc log-query engine when shared
  `sc-observability` APIs can own the behavior
- `atm-core` must keep the shared crates behind an ATM-owned injected boundary
- `atm` owns the concrete shared-crate bootstrap and dependency wiring
- the active release baseline uses the published
  `sc-observability = "=1.5.0"` crates.io dependency
- the same pinned Rust toolchain must be used locally and in CI across ATM and
  `sc-*` repos
- the concrete integration work is planned in Phase K of
  [`project-plan.md`](./project-plan.md)

Historical note:
- `OBS-GAP-1` is complete as a historical planning artifact and does not remain
  the gating item for retained observability delivery

## 4. Caller Context Resolution

Product requirement ID:
- `REQ-P-IDENTITY-001` Caller-context resolution must follow the documented
  command precedence rules.

Satisfied by:
- `REQ-CORE-CONFIG-001` for caller-context resolution policy

Caller context means:

- caller identity when the command needs caller identity
- caller team when the command needs caller team

Global caller-context rules:

- Phase BY (ADR-071) adds a local daemon lookup for a Running harness session
  when `ATM_IDENTITY` is absent. `ATM_TEAM` alone is not identity; when set it
  must match a resolved session's team or the CLI returns an identity conflict.
  No ancestry check selects a caller. The daemon does not read its own ambient
  identity or team.
- For `atm send` only, an unregistered harness with a session ID can identify
  as `unregistered@<team>`. Team precedence is `ATM_TEAM`, `--team`, qualified
  recipient team, then repo `default_team`; no team or session ID is an error.
  The daemon accepts only one plain message to that team's lead, with at most
  ten per session until registration. The send-only typed session carrier is
  not `ActivityObservation`. Task operations, ack requests and thread replies
  are refused by the daemon; the CLI refuses attachments and fan-out before
  staging. The daemon adds the session and host to the message body (ADR-071).

- repo-local `.atm.toml` `[atm].identity` and legacy top-level `identity` are
  not valid runtime caller identity
- repo-local `.atm.toml` `[atm].default_team` is not valid runtime caller team
  for commands that require explicit caller context
- daemon ambient `ATM_IDENTITY` / `ATM_TEAM` are not valid fallback sources
- roster state, hook files, and target-address fields are not valid caller
  context sources
- if caller context is required and cannot be resolved from the documented
  sources, the CLI must fail locally before daemon dispatch or retained
  command execution
- when both an explicit CLI caller-context override and invoking-shell env are
  present, the explicit CLI override wins
- `atm doctor` is diagnostic and is the explicit exception: it may run without
  caller identity and without caller team

### 4.1 Caller-Context Matrix

For commands participating in the Phase BY lookup above, a Running registered
session may supply missing caller context; the ambient sources in this table
describe the existing explicit and environment inputs.

| Command | Caller identity required | Caller identity may come from | Caller team required | Caller team may come from | Notes |
| --- | --- | --- | --- | --- | --- |
| `atm send` | Yes | ambient identity, else Running registered session, else restricted `unregistered` sender | Yes | caller team; for unregistered: `ATM_TEAM`, `--team`, recipient team, repo default | `--as`/`--chat-id` do not grant a different mutating sender; the unregistered path is lead-only (ADR-071) |
| `atm peek` | Yes | `--as`, else `ATM_IDENTITY` | Yes | `--team`, else `ATM_TEAM` | inspection-only; `--from` remains a sender filter |
| `atm read` | Yes | `--as`, else `--chat-id`, else `ATM_CHAT_ID`, else qualified `ATM_IDENTITY`, else `ATM_IDENTITY` | Yes | `--team`, else `ATM_TEAM` | owner-only mutating read path |
| `atm ack` | Yes | `ATM_CHAT_ID`, else qualified `ATM_IDENTITY`, else `ATM_IDENTITY` | Yes | `--team`, else `ATM_TEAM` | reply target preserves the received full source address |
| `atm list` | Yes | `--as`, else `ATM_IDENTITY` | Yes | `--team`, else `ATM_TEAM` | `--from` is a sender filter, not caller identity |
| `atm clear` | Yes | `ATM_IDENTITY` | Yes | `--team`, else `ATM_TEAM` | owner-only mutating clear path |
| `atm log` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | no explicit caller override surface |
| `atm members` | Yes | `ATM_IDENTITY` | Yes | `--team`, else `ATM_TEAM` | `--team` scopes the roster being inspected and may also satisfy caller-team requirement |
| `atm teams` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | no explicit override surface |
| `atm teams add-member` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | positional `team` is the target roster team, not caller team |
| `atm teams update-member` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | positional `team` is the target roster team, not caller team |
| `atm teams backup` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | positional `team` is the backup target, not caller team |
| `atm teams restore` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | positional `team` is the restore target, not caller team |
| `atm doctor` | No | not required | No | optional `--team` only | diagnostic scope is optional; `ATM_IDENTITY` / `ATM_TEAM` visibility may be reported but are not required inputs |
| `atm register` | Yes | `ATM_IDENTITY` | Yes | `ATM_TEAM` | SessionStart or agent-invoked registration; no `--as` or `--team` |

### 4.2 Command-Specific Notes

- `atm send --as <agent>[:<chat-id>]` is the explicit caller agent/chat
  override; its caller team still comes from `--team` or `ATM_TEAM`
- with ambient `ATM_IDENTITY=<agent>`, `atm send <to> --chat-id <chat-id>` is
  equivalent to `atm send <to> --as <agent>:<chat-id>`; `--chat-id` and
  `--as` are mutually exclusive and failure to resolve the ambient base agent
  fails before daemon dispatch
- with ambient `ATM_IDENTITY=<agent>`, `atm read --chat-id <chat-id>` is
  equivalent to `atm read --as <agent>:<chat-id>`; it resolves the owner
  mailbox before the existing owner-only read path, and the two flags are
  mutually exclusive
- caller chat-id precedence is exactly: `--as` (including its explicit absence
  of chat-id), then `--chat-id`, then `ATM_CHAT_ID`, then a chat-id embedded in
  `ATM_IDENTITY`, then no chat-id. `ATM_CHAT_ID` must be a valid `ChatId` and
  requires `ATM_IDENTITY` to supply the base agent; an invalid value fails
  locally before daemon dispatch.
- on mutating `send` and owner-only `read`, `--as` must use the same base
  agent as `ATM_IDENTITY`; a different base agent is an impersonation attempt
  and fails before daemon dispatch
- a chat-qualified recipient is expressed only in canonical `<to>` syntax:
  `<agent>:<chat-id>@<team>[.<host>]`
- the shipped `atm send` CLI declares no `--from` option: both unqualified
  `--from <name>` and full-address `--from <agent>@<team>` are rejected before
  dispatch and cannot select a sender or caller context. A later compatible
  addition may admit only the full-address form, never the unqualified alias;
  it must be mutually exclusive with `--as` and `--chat-id`, match the
  invoking shell's authenticated agent and resolved caller team, and require
  any supplied `--team` to match. It therefore remains a spelling of the
  authenticated caller, not an impersonation mechanism.
- `--from` on `read` / `list` is a sender filter only
- `--as` is accepted on `send` and `read` for the caller agent/chat override,
  and on inspection-only surfaces such as `peek` and `list`
- any command without an explicit caller override surface must rely on the
  invoking shell when caller context is required
- `atm doctor` may inspect `ATM_IDENTITY` visibility and team override
  behavior, but it must not treat hook files, repo-local config identity/team,
  or daemon ambient identity/team as command caller context

If command identity cannot be determined where required, the CLI must fail with
a structured recovery-oriented error before daemon dispatch. An obsolete config
`identity` field may be reported as a diagnostic, but it does not count as
command identity.

## 5. Address Resolution

Product requirement ID:
- `REQ-P-ADDRESS-001` Address resolution must support the documented
  local-team and CLI-only cross-host convenience forms and precedence rules.

The canonical precedence, trusted-host matching, completion exclusions, and
error/recovery contract are defined by ADR-040. This requirement intentionally
does not re-derive those rules; implementations must follow ADR-040.

Supported address forms:
- `agent`
- `agent@team`
- `agent@team.host`
- `agent@host` (CLI same-team cross-host shorthand only)

ADR-040 defines this order: explicit `agent@team.host`, exact known
`agent@team`, same-team `agent@host` shorthand, then the existing bare-agent
team/default resolution. It also defines `.local`-only completion,
ASCII-case-insensitive host comparison, canonical-host persistence, and the
fail-closed structured recovery for unknown or ambiguous authorities. An
explicit `@team` suffix takes precedence over `--team`.

`--host <host>` uses the same CLI-only trusted-authority canonicalization as
an inline host. Before HTTP dispatch, either form becomes the existing
fully-qualified `agent@team.canonical-host` request; it adds no daemon-side
resolution path, HTTP/wire field, storage field, or graft/native-tool API.

Aliases are resolved after splitting `agent@team`, so only the agent token is
rewritten.

Alias rules:
- aliases are accepted as ATM-owned input shorthand only
- recipient aliases must resolve to canonical member names before validation,
  self-send checks, and mailbox lookup
- sender aliases may be accepted on input, but canonical sender identity
  remains the routing and validation identity
- same-team messages keep current canonical sender projection behavior
- the persisted `from` and `to` of every message, acknowledgement, audit and
  task-state row carry canonical member names only, for same-team and
  cross-team messages alike. The alias itself is stored: Rand
  (2026-09-07): "alias MUST be in database AND in immutable roster in
  RAM". It lives in the roster row and its RAM mirror only; message, ack,
  audit and task-state rows carry the canonical name (Rand: "the alias
  should never be used in database" refers to those rows)
- roster aliases (§3.3.2) are the only alias source; `.atm.toml`
  `[atm].aliases` is retired (§3.3)

Post-send-hook rules:
- ATM always has one shipped default post-send path in the installed binary:
  the built-in in-process delivery path
- external `[[atm.post_send_hooks]]` commands were retired by #2591;
  configurations containing the table are ignored with a typed warning and no
  external post-send command is run
- retired flat post-send hook keys are also ignored with a warning and guidance to remove them
- any retained built-in `atm internal-nudge` helper must not reuse
  `ATM_POST_SEND` as its control contract; it consumes a separate resolved
  `ATM_INTERNAL_NUDGE` envelope carrying the canonical event, sink target,
  resolved template kind, and resolved template body or explicit disabled
  state
- after successful non-`dry-run` sends and successful acknowledgements, the
  built-in path handles eligible post-persist notifications
- the built-in shipped nudge path must support exactly eleven named template
  cases:
  - `delivery`
  - `delivery_ack`
  - `queue`
  - `queue_ack`
  - `acknowledge`
  - `task_queued`
  - `task_ready`
  - `task_reminder`
  - `task_started`
  - `task_complete`
  - `task_closed`
  `NudgeKind` selects the delivery or queue family; a task-linked message
  selects the kind named by its `task_transition`.
- the default built-in acknowledge nudge shapes are intentionally compact:
  - `<atm kind="ack" from="..." message-id="..."/>`
- teams may override any subset of those eleven built-in template bodies through
  host-scoped, team-keyed ATM-managed override rows resolved through the
  storage-neutral `NudgeTemplateOverrideStore` contract
- built-in precedence is:
  - resolved team override row for the selected template kind
  - built-in product default template body for that kind when no row exists
- template lifecycle is explicit:
  - no row => product default
  - override row => stored non-empty template body
  - disabled row => no built-in nudge emission
  - clear/reset => row deletion back to product default
- empty-string template bodies are invalid and must not be used as a hidden
  disable signal

## 6. `atm send`

Product requirement ID:
- `REQ-P-SEND-001` `atm send` must satisfy the documented send contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects
- `REQ-CORE-CONFIG-002` for address resolution and target-validation aspects
- `REQ-CORE-SEND-001` for send-time missing-config fallback and repair
  notification behavior
- `REQ-CORE-MAILBOX-001` for message creation, duplicate suppression, and
  atomic mailbox mutation aspects

### 6.1 Purpose

Write one message into one target inbox.

### 6.2 Required Flags And Inputs

- positional target: `agent`, `agent@team`, `agent@team.host`, or the
  ADR-040 same-team shorthand `agent@host`
- optional positional message text
- `--team <name>`
- `--file <path>`
- `--stdin`
- `--summary <text>`
- `--json`
- `--dry-run`
- `--requires-ack`
- `--task-id <id>`
- `--task-complete` (requires `--task-id`)

Retired from the current implementation:
- `--offline-action`
  - this flag exists only to cooperate with daemon-backed liveness checks and is not retained

### 6.3 Required Behavior

- resolve sender identity using the caller-context matrix and its chat-id
  precedence; the shipped CLI has no send-time `--from` source
- if sender identity cannot be resolved from `--as`, `--chat-id`, or the
  invoking-shell caller-context sources, fail before daemon dispatch
- resolve recipient address using the defined precedence
- resolve aliases before mailbox lookup
- when a cross-team alias-oriented sender is projected into `from`, also
  persist the canonical sender identity in SQLite-owned state and use it for
  validation, self-send checks, routing, and audit behavior
- reject canonical same-team self-addressed sends before any persistence or
  `--dry-run` success reporting only when the resolved destination has no
  host; `atm send --host <host>` is a second way to produce that qualified
  destination, and every syntactically valid host-qualified destination
  continues to the ordinary host-routing contract
- verify target team existence and target agent membership as part of address
  resolution before mailbox path selection, except for the documented
  `missing-document` fallback in §6.3.1
- generate summary when not explicitly provided
- enter the atomic append boundary before final inbox mutation
- validate message text inside the atomic append boundary
- generate message id for ATM-authored messages inside the atomic append boundary
- create inbox file if absent inside the atomic append boundary
- preserve duplicate-suppression behavior for message ids inside the atomic append boundary
- append atomically to the inbox file
- support dry-run without mutation
- support sender-controlled ack-required messages
- support optional task metadata on sent messages
- warn about and ignore retired `post_send_hook_members`, flat post-send-hook
  keys, and `[[atm.post_send_hooks]]`, with guidance to remove them;
  do not execute external post-send hook rules
- use the built-in in-process post-send path for eligible notifications
- if a configured recipient exposes post-send behavior and no emission occurs,
  ATM must either emit the post-send effect or surface a sender-visible warning
- treat post-send emission failure as best-effort diagnostics; it must not
  roll back or fail an already-successful send
- write a non-null `message_id` on every ATM-authored message
- `message_id` is the retained ULID form of the one logical ATM message
  identity

`message_id` is required on every message written by `atm send`.

`message_id` is optional in the persisted schema (§14.1) only to support
legacy messages written by older clients, but `atm send` never omits it.

Recipients use `message_id` for:
- duplicate suppression
- read-time duplicate collapse
- acknowledgement targeting

### 6.3.1 Missing Team Config Fallback

When team `config.json` is missing, `atm send` may still proceed only when:
- the resolved team directory exists
- the target inbox path already exists
- no team, agent, or routing identity must be guessed

When `atm send` uses this fallback, it must:
- surface an actionable warning to the sender that delivery used inbox fallback
  because team config is missing
- keep the original delivery path best-effort and non-interactive
- send a best-effort repair notification to `team-lead` when that recipient can
  be resolved without guesswork
- deduplicate repeated repair notifications for the same unresolved missing-team
  config condition so inboxes do not accumulate hundreds of identical messages

When team `config.json` is malformed rather than missing:
- `atm send` must fail with a structured configuration error
- malformed config must not silently degrade into missing-config fallback

### 6.4 Message Source Semantics

Exactly one message source must be used:
- positional message text
- `--stdin`
- `--file`

`--file` behavior:
- verify the file exists
- apply the file-access policy
- if allowed, send a file-reference message body
- if not allowed, copy the file into the team share directory and rewrite the message body to reference the share copy

If positional message text is combined with `--file`, preserve the current two-part body shape:

```text
<message text>

File reference: <path or share copy>
```

### 6.5 Ack-Required And Task Metadata

`--requires-ack` means the message must enter the pending-ack queue at write time.

Required behavior:
- write the message with `read = false`
- set `pendingAckAt` to the send timestamp inside the atomic append boundary
- do not wait for a later read to create the ack obligation

`--task-id <id>` attaches task metadata to the message envelope.

Required behavior:
- persist `taskId`
- reject blank task ids
- acknowledgement MUST NOT read, gate on, or change task state

If `--task-id` is present:
- treat the message as task-linked mail
- task-linked mail never requires acknowledgement; readiness is signalled by
  `task_ready`, and the assignee starts the task with `atm task start`
- reject `--requires-ack` because it conflicts with `--task-id`

`--task-complete` closes the task named by `--task-id` with outcome
`completed`; it requires `--task-id` and carries the mandatory completion
report. It is the alias of `atm task close <id> completed`.

Required behavior:
1. the assigner or assignee MUST be able to close the task
2. the report message MUST be delivered before the close is applied
3. closing an already-complete task MUST deliver the message and report the
   condition to the caller
4. closing a task id that never existed MUST fail without writing a message
5. `atm send <agent> --task-id <id>` MUST be the alias of `atm task assign`

### 6.6 Output Contract

Human output must include:
- recipient
- sender
- delivery result

JSON output must include:
- `action = "send"`
- `team`
- `agent`
- `outcome`
- `message_id`
- `requires_ack`
- `task_id`
- `task_complete` when a completion was requested

Dry-run JSON output must include:
- `action = "send"`
- `agent`
- `team`
- `message`
- `dry_run = true`
- `requires_ack`
- `task_id`
- `task_complete` when a completion was requested

## 7. Queue Inspection Surfaces (`atm list`, `atm peek`, and `atm read`)

('queue' here = the mailbox/query surface, unrelated to queue-kind nudges)

Product requirement IDs:
- `REQ-P-LIST-001` `atm list` must satisfy the bounded queue/search contract.
- `REQ-P-READ-001` `atm read` must satisfy the documented single-message
  selection, mutation, and wait contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects
- `REQ-CORE-CONFIG-002` for target-validation aspects
- `REQ-CORE-LIST-001` for bounded metadata search, row shaping, and shared
  filter semantics
- `REQ-CORE-MAILBOX-001` for merged inbox load/persist aspects
- `REQ-CORE-WORKFLOW-001` for classification, queue selection, and legal
  transition aspects

### 7.1 Shared Purpose

Queue inspection is split into three commands:

- `atm list` finds messages without returning full message bodies
- `atm peek` opens one full message without mutation
- `atm read` opens one full message with owner-only mutation

The split exists so ATM can keep default queue inspection bounded even when
SQLite-backed mailbox history grows without a practical fixed upper bound.

### 7.2 Shared Selection And Filter Contract

Shared queue filters:
- optional target: `agent` or `agent@team`
- `--team <name>`
- `--from <name>`
- `--since <iso8601>`
- `--task <task-id>`
- `--contains <text>`
- `--unread`
- `--pending-ack`
- `--all`

Shared command options:
- `--json`

Inspection-only command option:
- `--as <name>` on `atm list` and `atm peek`

Shared rules:
- all three commands must default to the caller's own inbox when no target
  agent is provided
- all three commands must resolve identity and target address using the
  defined precedence
- `atm list` and `atm peek` may resolve caller identity from `--as`, else the
  invoking-shell `ATM_IDENTITY`
- `atm read` resolves caller identity from `--as`, else `--chat-id`, else
  `ATM_CHAT_ID`, else qualified invoking-shell `ATM_IDENTITY`, else invoking-
  shell `ATM_IDENTITY`; its
  existing owner-only mutation rule applies to the resolved full identity
- if required caller identity cannot be resolved from the documented source
  for that command, fail before daemon dispatch
- `--as <name>` changes caller identity resolution on `send`, owner-only
  `read`, and inspection-only commands, never message matching; mutating
  commands require the base-agent match specified in the command matrix
- `--json` changes output format only and is not a message-selection filter
- all three commands must verify target team exists
- `atm list` and `atm peek` must verify an explicit target agent exists in the
  team config before inspection proceeds
- `atm read` must reject explicit cross-agent mailbox targets on the mutating
  path and may only operate on the caller's own mailbox
- all three commands must support the same semantic message filters even when
  their output shapes differ
- `--contains` must search both summary text and full message body text
- on metadata-backed read/list/peek paths, `--contains` must stay full-body
  correct without widening the bounded metadata query into an eager full-body
  scan
- all three commands must preserve origin-inbox visibility when bridge remotes
  are configured

Legacy `atm read` flag migration:
- `--unread-only` is a deprecated alias for `--unread`
- `--pending-ack-only` is a deprecated alias for `--pending-ack`
- `--history` is a deprecated alias for `--all`
- `--since-last-seen` remains accepted as an explicit restatement of the
  default seen-state filter
- deprecation warnings must direct operators to the new flag names

### 7.3 `atm list`

Additional supported flags:
- `--limit <n>`
- `--tasks [--member <name>]` lists durable task rows for the selected team
- `--task-events <task-id> [--member <name>]` lists append-only audit rows
  for one task

`--tasks` and `--task-events` are mutually exclusive and each conflicts with
every mailbox filter, including `--task`; `--member` is only valid with one of
those task-ledger surfaces. Their JSON results are bare arrays of `TaskRow` or
`TaskEventRow`, respectively, rather than the mailbox-list envelope.

Required behavior:
- load the mailbox/query surface through a bounded metadata-first query path
- query logical current messages rather than superseded predecessors
- return compact rows only, not full message bodies
- when `--contains` is present, apply sender/timestamp/task and logical-current
  filtering on bounded metadata rows first, then reload durable body text only
  for surviving summary-miss candidates that still need a body check
- support the canonical row fields:
  - `message_id`
  - `summary`
  - `from`
  - `timestamp`
  - `read`
  - `pending_ack`
  - `task_id`, with `null` in JSON output when the logical message is not
    task-linked
- sort newest-first before limiting
- compute bucket/count summaries through bounded summary queries rather than by
  materializing every full message body for operator-facing response shaping
- perform no read-state or ack-state mutation
- keep default output bounded to actionable/head results rather than
  materializing full history by default

### 7.4 `atm peek`

Additional supported flags:
- `--message-id <id>`
- `--timeout <seconds>`
- `--since-last-seen`
- `--no-since-last-seen`
- `--as <name>`

Required behavior:
- return exactly one full message
- perform no read-state, seen-state, or ack-state mutation
- when `--message-id <id>` is present, resolve that exact message when present
- collapse successor/update chains to their terminal node before selector-based
  matching so superseded predecessors do not appear as separate current
  messages
- when `--task <task-id>` is present, find task-linked messages, collapse each
  successor chain to its terminal node, then select the most recent logical
  current message
- when selectors such as `--task`, `--from`, `--since`, `--contains`,
  `--unread`, or `--pending-ack` match multiple messages, return the most
  recent match
- when `--contains` is present on the metadata-backed path, selector
  correctness must be preserved by checking bounded summary text first and
  reloading durable body text only for surviving summary-miss candidates
- when multiple matches exist, include:
  - `selected_message_id`
  - `match_count`
  - `additional_match_count`
- `match_count` is the total number of logical current-message matches after
  all filters and successor-chain collapse are applied
- `additional_match_count` is `match_count - 1` for a successful peek
- when no selector is provided, return the most recent unread actionable
- when no selector is provided, prioritize pending-ack messages ahead of
  unread messages that do not require acknowledgement
- support optional wait mode with timeout

### 7.5 `atm read`

Additional supported flags:
- `--message-id <id>`
- `--timeout <seconds>`
- `--since-last-seen`
- `--no-since-last-seen`

Required behavior:
- return exactly one full message
- offer the selected message's legal owner-visible seen/read transition to the
  supervised non-blocking handoff when a message is selected
- when `--message-id <id>` is present, resolve that exact message when present
- collapse successor/update chains to their terminal node before selector-based
  matching so superseded predecessors do not appear as separate current
  messages
- when `--task <task-id>` is present, find task-linked messages, collapse each
  successor chain to its terminal node, then select the most recent logical
  current message
- when selectors such as `--task`, `--from`, `--since`, `--contains`,
  `--unread`, or `--pending-ack` match multiple messages, return the most
  recent match
- when `--contains` is present on the metadata-backed path, selector
  correctness must be preserved by checking bounded summary text first and
  reloading durable body text only for surviving summary-miss candidates
- when multiple matches exist, include:
  - `selected_message_id`
  - `match_count`
  - `additional_match_count`
- `match_count` is the total number of logical current-message matches after
  all filters and successor-chain collapse are applied
- `additional_match_count` is `match_count - 1` for a successful read
- when no selector is provided, return the most recent unread actionable
  message
- when no selector is provided, prioritize pending-ack messages ahead of
  unread messages that do not require acknowledgement
- support optional wait mode with timeout
- offer the selected message's legal read-axis transition to the supervised
  non-blocking state handoff without awaiting durable application
- route the accepted transition to the authoritative ATM store; retained
  origin inbox files are compatibility inputs rather than the read mutation
  destination
- when a read-side transition is accepted, the returned `message` payload and
  `selected_message_id` must still refer to that same selected message; `atm
  read` must not accept a transition for one message and then silently swap the
  output payload to a different unread message
- `bucket_counts` in the read outcome describe the reader-lane snapshot. A
  read-side transition accepted by the non-blocking handoff MAY become visible
  later; consumers requiring durable visibility use a bounded `atm list`
  poll as specified in §7.12.

### 7.6 Shared Message Classification And Deduplication

- load messages from the merged inbox surface
- deduplicate entries by `message_id` before bucket selection and output
  rendering
- classify each message into the read axis, the ack axis, and a derived
  message class
- map the derived message class into display buckets

When multiple inbox entries share the same non-null `message_id`, queue
inspection must display only the most recent entry. Earlier duplicates are
silently suppressed.

Deduplication order:
- compare entries by `message_id`
- keep the newest entry by message timestamp
- when timestamps are equal, keep the later record encountered in inbox order
- do not emit suppressed duplicates in either human or JSON output

### 7.7 Display Buckets

The shared queue model exposes three display buckets:
- `unread`
- `pending_ack`
- `history`

Bucket mapping from the derived message class:
- `Unread` -> `unread`
- `PendingAck` -> `pending_ack`
- `Read` -> `history`
- `Acknowledged` -> `history`

The display buckets are a presentation contract. They are not the canonical
two-axis model.

### 7.8 Default Selection And Historical Expansion

Default queue inspection behavior:
- `atm list` returns a bounded actionable/head view
- bare `atm peek` returns one selected actionable message without mutation
- bare `atm read` returns one selected actionable message
- `--all` is the explicit full-surface override and may be slower

### 7.9 Seen-State Rules

Seen-state is enabled by default unless `--no-since-last-seen` is set.

`--since-last-seen` explicitly enables the default watermark filter. When set
explicitly, it behaves the same as the default. If both `--since-last-seen`
and `--no-since-last-seen` appear, `--no-since-last-seen` wins.

When seen-state is enabled and a watermark exists:
- unread messages remain eligible even when older than the watermark
- pending-ack messages remain eligible even when older than the watermark
- history messages are filtered by the watermark

On a true first run with no stored watermark:
- the default queue view still shows only actionable messages
- historical messages remain hidden unless `--all` is used

`--all` bypasses seen-state filtering entirely.

If seen-state updates are enabled:
- update the watermark using the latest displayed message timestamp
- do not use non-displayed messages when computing the watermark

`--no-update-seen`: when this flag is set, messages are read and displayed
normally but the seen-state watermark is not updated after the operation. The
watermark is left unchanged regardless of which messages were displayed.

`--since <iso8601>` filters to messages whose `timestamp` field is greater
than or equal to the given ISO 8601 datetime. It filters by message timestamp,
not by the seen-state watermark. It may be combined with seen-state filtering;
both constraints apply independently.

`--from <name>` is a sender filter: it restricts matched messages to those
sent by the named agent. It does not override the caller's identity.

### 7.10 Wait Mode Rules

When `--timeout <seconds>` is set on `atm peek` or `atm read`:
- establish the read selection baseline after actor resolution, inbox loading,
  workflow classification, and filter application
- if the requested selection already contains an eligible message at wait
  start, return immediately without blocking
- otherwise block until a newly arrived message becomes eligible for the
  requested read selection, or until the timeout expires
- re-run the normal selection over the updated merged inbox surface once a new
  eligible message arrives
- preserve the same sender, timestamp, seen-state, and selection filters
  during the wait

Timeout success condition:
- either the initial selection is already non-empty, or at least one message
  that was not eligible at wait start becomes eligible before the timeout
  expires

Timeout failure condition:
- the initial selection is empty and no newly eligible message arrives before
  the timeout expires

### 7.11 Mutation Rules

Peek mutation rule:
- `atm peek` never mutates mailbox state

Read mutation rules:
- any selected `atm read` message's legal read/seen transition is offered to
  the supervised non-blocking handoff; `mutation_applied = true` reports
  acceptance, not durable `read = true` visibility
- `atm read` must never create a new pending-ack obligation on display
- displaying a message never promotes acknowledgement state
- only sender-owned durable `requires_ack` intent may create `pending_ack_at`
- only explicit `atm ack` handling may clear pending acknowledgement into
  `acknowledged_at`
- when a selected message already requires acknowledgement, it remains
  pending-ack after display
- when a selected message does not require acknowledgement, it remains
  `NoAckRequired` after display
- required transition on read of a normal unread message:
  - `(Unread, NoAckRequired) -> (Read, NoAckRequired)`
- required transition on read of an ack-required unread message:
  - `(Unread, PendingAck) -> (Read, PendingAck)`
- no additional ack-axis mutation happens when:
  - the message is `NoAckRequired`
  - the message is already `PendingAck`
  - the message is already `Acknowledged`
  - the message is already `Read`

### 7.12 Output Contract

`atm list` human-readable output must remain metadata-only.

`atm list` JSON output must include:
- `action = "list"`
- `team`
- `agent`
- `messages`
- `count`
- `bucket_counts`

Every list row must include:
- `message_id`
- `summary`
- `from`
- `timestamp`
- `read`
- `pending_ack`
- `task_id` (`null` when the logical message is not task-linked)

`atm read` JSON output must include:
- `action = "read"`
- `team`
- `agent`
- `message`
- `selected_message_id`
- `match_count`
- `additional_match_count`
- `bucket_counts`

`atm peek` JSON output must include the same shape as `atm read`, except:
- `action = "peek"`
- `mutation_applied = false`

When `mutation_applied = true` and `message` is present:
- `message.message_id` and `selected_message_id` must identify the same
  durable message
- it means the read/seen transition was accepted by the supervised,
  non-blocking read-state handoff; it does **not** mean that transition is
  durable or visible in this response
- `message.read` and `bucket_counts` are the reader-lane snapshot and MAY
  still show the pre-handoff state. Both bare `atm read --json` and
  `atm read --json --message-id <id>` use the same acceptance semantics.
- consumers requiring durable visibility MUST poll `atm list --json` with a
  bounded deadline. A handoff overflow or process exit leaves the message
  unread/unseen and re-presented; `atm doctor` reports handoff degradation.
- the read-side mutation contract is distinct from `atm ack`; read may mark a
  message read after the handoff drains, but only ack clears `pending_ack_at` and sets
  `acknowledged_at`

Human-readable `atm peek` and `atm read` output must render one message body
only. When additional matches exist, they must state that more matches were
found and direct the operator to `atm list` for metadata inspection instead of
emitting additional full bodies.

### 7.13 Read-Lane Concurrency And Read-State Handoff

The following requirements make the AV mailbox-read cutover observable and
non-regressible. They apply to the daemon's mailbox read-family operations,
regardless of whether the caller is the CLI, an HTTP client, or a graft
adapter.

- `R-READ-CONC-1` Mailbox read-family operations (`read`, `peek`, `list`,
  `doctor`, and `query`) MUST be serviced concurrently by a bounded
  read-only reader lane. They MUST NOT share a concurrency bound with, or be
  ordered behind, any write or housekeeping lane. A write-lane permit MUST
  NOT be required to select or load read response data.
- `R-READ-CONC-2` Read deadlines MUST be enforced cancellably. A request that
  cannot acquire reader capacity before its deadline MUST fail explicitly
  with a saturation or deadline outcome; it MUST NOT remain in an indefinite
  queue. Reader capacity MUST be reclaimed when a cancelled request stops.
- `R-STATE-RACE-1` Durable primary message records MUST be immutable after
  admission. Mutable read, acknowledgement, and seen state is
  race-tolerant: a read racing a state change MAY return either value. No
  mailbox-read requirement may demand read-your-writes, snapshot pinning, or
  reader/writer fencing.
- `R-STATE-HANDOFF-1` Read-flow read/seen state transitions MUST be submitted
  to a supervised, bounded, non-blocking in-process handoff. The read path
  MUST NOT await writer admission or retry. Buffer overflow MUST be counted
  and surfaced by `atm doctor`; rejected transitions remain unread/unseen.
  The monitored supervisor MUST restart failed workers without a restart
  limit, using bounded backoff and retaining queued transient failures.
  Doctor MUST expose the existing restart count and handoff state. A
  permanently invalid transition, such as one whose message was deleted,
  MUST be discarded with a typed retained diagnostic so later transitions
  can proceed. A transient failure MUST NOT cause that discard. Process
  exit may lose queued transitions; retries after uncertain commits are
  at-least-once and can rearm a pending acknowledgement reminder again.
  `R-STATE-RACE-1` governs concurrent read observation.

The handoff behavior is a product decision recorded in ADR-059. The ADR
records the limited permanent-failure discard and the rejection of synchronous
write-through, together with their operator consequences.

### 7.14 Write-Source Preflight Concurrency

Caller-owned `--file` and template source paths are a write-admission concern
but MUST NOT consume Tokio worker capacity or reader-lane capacity while their
filesystem policy is evaluated.

- `R-WRITE-PREFLIGHT-1` File and template source preparation MUST run through
  a bounded blocking admission of capacity two. Inline bodies do not require
  blocking admission.
- `R-WRITE-PREFLIGHT-2` Source preparation MUST observe the request deadline.
  A request unable to start or finish preflight in time MUST fail closed before
  durable admission; it MUST NOT persist a partial message.
- `R-WRITE-PREFLIGHT-3` A timed-out source-preflight job retains its permit
  until its blocking work exits. This bounds permanently stalled filesystem
  operations to two, leaves read-family work schedulable, and forbids treating
  an abandoned response as a successful write.
- `R-WRITE-PREFLIGHT-4` Every source-preflight job that outlives its deadline
  MUST be counted and surfaced through `atm doctor` for the daemon lifetime.

## 8. `atm ack`

Product requirement ID:
- `REQ-P-ACK-001` `atm ack` must satisfy the documented acknowledgement
  contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects
- `REQ-CORE-MAILBOX-001` for atomic ack persistence and reply append aspects
- `REQ-CORE-WORKFLOW-001` for pending-ack eligibility and acknowledgement
  transition aspects

### 8.1 Purpose

Acknowledge a pending-ack message in the caller's own inbox and send a visible reply to the original sender.

### 8.2 Supported Flags And Inputs

- positional `message-id`
- positional reply text
- `--team <name>`
- `--json`

### 8.3 Required Behavior

- resolve the caller's own inbox using invoking-shell `ATM_IDENTITY`
- fail before daemon dispatch if caller identity is unavailable
- locate the target message in the merged inbox surface
- require the target message to be in the pending-ack ack state
- persist the ack transition back to the physical inbox file that owns the source message when the merged inbox surface includes origin inbox files
- atomically:
  - set `read = true`
  - remove `pendingAckAt`
  - set `acknowledgedAt`
  - append a reply message to the original sender's inbox unless the
    acknowledged pending-ack message is an unqualified same-agent/same-team
    historical self-addressed message
- preserve `acknowledgesMessageId` on the emitted reply
- hardcode `requires_ack = false` on the emitted reply
- do not allow an acknowledgement reply to request acknowledgement itself
- reject duplicate acknowledgement of an already acknowledged message
- use the built-in post-send path for an eligible acknowledgement reply;
  external post-send hook rules are retired
- when the pending-ack message is an unqualified same-agent/same-team
  historical self-addressed message, mark it acknowledged, suppress reply
  emission, and report the suppression explicitly in the ack output contract.
  A host-qualified source is never this suppression case: it produces the
  ordinary canonical ACK reply write.

Phase R continuation semantics:
- one successful acknowledgement clears the chain-level acknowledgement
  obligation for the current terminal message and all of its ancestors
- if a later update arrives on an already acknowledged ack-required chain, the
  chain becomes pending again until the new terminal message is acknowledged

### 8.4 Successor Chains And Ephemeral Retention

- `REQ-P-THREAD-001` ATM message update chains must be strictly linear.

  Required behavior:
  - each message may have at most one direct successor
  - each successor references exactly one predecessor
  - no branching successor graph is permitted
  - the terminal node in the chain is the effective current instruction or
    state for normal reads

- `REQ-P-THREAD-002` Only the original sender may update a message chain.

  Required behavior:
  - only the root/original sender may append successors
  - recipients and third parties must not add `add-details` or `supersede`
    updates to another sender's chain

- `REQ-P-THREAD-003` ATM supports exactly two successor modes for non-ephemeral
  chains:
  - `add-details`
  - `supersede`

  Required behavior:
  - compatibility/export payloads carry successor metadata with
    `parentMessageId` and `threadMode`
  - `add-details` appends missing context while preserving the prior message as
    valid historical context
  - `supersede` replaces the prior message as the effective current
    instruction
  - logical-current selection keeps the terminal message id for both modes
  - terminal `add-details` preserves still-valid predecessor context in the
    effective current body used for matching and display
  - terminal `supersede` uses only the replacement body as the effective
    current instruction
  - if a successor arrives after the predecessor was already read, the
    successor still produces a new nudge so the current effective instruction
    is visible

- `REQ-P-THREAD-004` Ack is a chain-level importance property.

  Required behavior:
  - a chain is either ack-required or not ack-required
  - the root/original message establishes that ack class
  - successors inherit the existing chain ack class and must not flip it
  - one acknowledgement clears the chain up to the then-current terminal node
  - if a later successor arrives on an ack-required chain after that
    acknowledgement, the chain becomes pending again
  - parent messages must not remain separately actionable for acknowledgement
    once a successor exists

- `REQ-P-THREAD-005` Ephemeral messages are standalone, time-bounded records.

  Required behavior:
  - ephemeral messages expire by time only, using SQLite-owned `expires_at`
  - compatibility/export payloads carry ephemeral expiry with `expiresAt`
  - no product behavior may depend on first-read deletion semantics
  - periodic daemon cleanup deletes expired ephemeral rows
  - ephemeral messages are not updatable
  - ephemeral messages may not be parents or children in successor chains
  - once read, an ephemeral message becomes hidden from normal reads but
    remains visible through `--view-all` until `expires_at`

- `REQ-CORE-MAILBOX-UNIFIED` Mutable mailbox/runtime state must be owned by one
  canonical SQLite table, `mail_message_states`.

  Required behavior:
  - `mail_messages` remains the immutable message-content table
  - `mail_message_states` is the only canonical owner for mutable mailbox
    state:
    - `read`
    - `pending_ack_at`
    - `acknowledged_at`
    - `expires_at`
    - `deleted_at`
    - `updated_at`
  - the retired split-state model (`mail_visibility_states` plus `ack_state`)
    must not be reintroduced under old or new names
  - normal mailbox queries must hide rows with `deleted_at`
  - deleted rows may surface only through explicit admin/diagnostic paths
  - time-bounded ephemeral retention uses `expires_at` from
    `mail_message_states`, not a field on `mail_messages`

### 8.5 Output Contract

JSON output must include:
- `action = "ack"`
- `team`
- `agent`
- `message_id`
- `reply_disposition`
  - `kind = "sent"` with `reply_message_id` and `reply_target` when a reply
    message was emitted
  - `kind = "suppressed_self_ack"` only when the historical pending-ack
    message was unqualified same-agent/same-team and no reply was emitted
- `reply_text` (validated reply body; retained even when self-ack suppression
  prevents reply emission)
- `task_id` (optional String, present when the source message has `taskId`)
- `warnings` (array of strings, omitted when empty)

## 9. `atm clear`

Product requirement ID:
- `REQ-P-CLEAR-001` `atm clear` must satisfy the documented clear contract and
  preserve pending-ack protection.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects
- `REQ-CORE-CONFIG-002` for target-validation aspects
- `REQ-CORE-MAILBOX-001` for clear-set persistence aspects
- `REQ-CORE-WORKFLOW-001` for clear-eligibility and pending-ack protection
  aspects

### 9.1 Purpose

Remove non-actionable messages from one inbox without touching actionable work.

### 9.2 Supported Flags

- optional target agent: `agent` or `agent@team`
- `--team <name>`
- `--older-than <duration>`
- `--idle-only`
- `--dry-run`
- `--json`

### 9.3 Required Behavior

- default to the caller's own inbox when no target agent is provided
- resolve the target inbox using the retained address and identity rules
- fail before daemon dispatch if caller identity is unavailable
- compute clear eligibility from the merged inbox surface
- persist removals back to the physical inbox file that owns each removed message when origin inbox files are present in the merged surface

Default clear behavior removes only clearable messages:
- `(Read, NoAckRequired)`
- `(Read, Acknowledged)`

Clear must never remove:
- `(Unread, NoAckRequired)`
- `(Unread, PendingAck)`
- `(Read, PendingAck)`

Additional rules:
- `--idle-only` narrows removal to idle-notification messages only
- `--older-than` further filters the clearable set by message timestamp age
- dry-run returns the computed removal set without mutation
- clearing must preserve unknown fields on messages that remain

### 9.4 Output Contract

JSON output must include:
- `action = "clear"`
- `team`
- `agent`
- `removed_total`
- `remaining_total`
- removal counters by class

## 10. `atm log`

Product requirement ID:
- `REQ-P-LOG-001` `atm log` must satisfy the documented shared-observability
  query/follow contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for record rendering/output aspects
- `REQ-ATM-OBS-001` for CLI observability bootstrap/injection aspects
- `REQ-CORE-LOG-001` for core query/follow/filter behavior aspects
- `REQ-CORE-OBS-001` for ATM event/query-model aspects

### 10.1 Purpose

Inspect ATM observability records through shared `sc-observability` query/follow APIs.

`atm log` replaces the old daemon-log viewing model. It must not depend on daemon-owned log files, daemon status, or tmux fallback behavior.

### 10.2 Supported Flags

- `--tail`
- `--level <trace|debug|info|warn|error>`
- `--match <key=value>` repeatable
- `--since <iso8601|duration>`
- `--limit <n>`
- `--json`

Deferred from the current source repo:
- direct `--file` selection of arbitrary ATM log files
- separate `atm tail` command

### 10.3 Required Behavior

- query existing ATM records through the injected observability port over `sc-observability`
- support follow mode through the same adapter
- support filtering by level
- support filtering by structured key/value fields
- support filtering by time window
- support limit/order controls for non-tail mode
- default to snapshot mode when `--tail` is not set
- return snapshot results newest-first before applying output limits
- return followed records in arrival order while `--tail` is active
- use the built-in shared file-backed retained log store as the authoritative
  query/follow source

### 10.4 ATM Log Fields

The retained ATM event vocabulary must include enough structure to filter on:
- command
- team
- actor
- target
- outcome
- error class

This ATM field set is ATM-owned even when the underlying query/follow/filter mechanics are shared in `sc-observability`.

### 10.5 Output Contract

Human output must show one record per line with enough information to understand:
- timestamp
- severity
- source/service
- event name or message
- important ATM fields when present

JSON output must emit structured records suitable for machine filtering and test assertions.

Each JSON record must expose at least:
- timestamp
- severity
- source or service
- event name
- ATM structured fields map

## 11. `atm doctor`

Product requirement ID:
- `REQ-P-DOCTOR-001` `atm doctor` must satisfy the documented local diagnostics
  contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for report rendering/output aspects
- `REQ-ATM-OBS-001` for CLI observability bootstrap/injection aspects
- `REQ-CORE-CONFIG-001` for config and identity inspection aspects
- `REQ-CORE-DOCTOR-001` for diagnostic evaluation aspects

### 11.1 Purpose

Run local ATM diagnostics for the retained ATM runtime.

`atm doctor` remains a local diagnostics command, but in the current SQLite/daemon architecture
architecture it must also report daemon/runtime availability because normal ATM
mail behavior depends on the singleton daemon being present.

Phase-AA target direction:
- `atm doctor` keeps daemon/runtime reporting, but daemon routing is not the
  only legal path for diagnostics
- checks that are inherently local and store-backed may run directly from the
  CLI
- daemon-routed doctor data is additive and exists for daemon-owned runtime
  state or faster asynchronous answers when the daemon is already live

### 11.2 Supported Flags

- `--team <name>`
- `--json`

### 11.3 Required Checks

The initial doctor implementation must cover:
- config file discovery and parse health
- effective team resolution
- caller identity/team visibility and optional diagnostic scope behavior
- obsolete config identity drift detection (`[atm].identity` and legacy
  top-level `identity`)
- daemon control-socket existence and reachability
- singleton daemon ownership health
- SQLite mail-store path visibility and openability when the current runtime is
  active
- baseline `[atm].team_members` coverage against `config.json.members`
- team directory existence
- team config existence and parse health
- inbox directory existence and writability
- stale mailbox lock detection across `~/.claude/teams/*/inboxes/*.lock` using
  start-of-run and end-of-run snapshots; a lock present in both snapshots is
  stale and must be reported with `ATM_WARNING_STALE_MAILBOX_LOCK` as a
  transitional compatibility finding rather than a normal mail-correctness
  dependency in the current SQLite/daemon architecture
- `ATM_HOME`, `ATM_TEAM`, and `ATM_IDENTITY` override visibility
- `sc-observability` initialization health
- active shared log path visibility
- `sc-observability` query-health readiness for `atm log`
- open-task reminder thresholds and lead-notification audit outcomes
- blocked runtime episode escalation and retry behavior
- daemon and per-team escalation recipient configuration and effective-source
  reporting
- direct-session readiness: Claude inbound acceptance, and the Codex binary
  when a member in scope has a Codex registration (ADR-071)

Caller-context behavior for `atm doctor`:

- `atm doctor` must not require `ATM_IDENTITY`
- `atm doctor` must not require `ATM_TEAM`
- `atm doctor --team <name>` may narrow diagnostic scope when supplied
- `atm doctor` may report caller-context visibility and invalid override
  situations diagnostically, but it must not fail solely because caller
  identity/team are absent

### 11.4 Output Contract

Human output must provide:
- overall status summary
- findings grouped by severity
- full current member roster from `config.json`, with baseline
  `[atm].team_members` shown first and `team-lead` first among that baseline
- concrete remediation guidance when the user can act

JSON output must provide:
- summary
- findings
- recommendations
- environment override visibility
- member roster
- observability health snapshot

Each doctor finding must expose at least:
- severity
- code
- message
- remediation when available

The obsolete config-identity finding must use:
- `ATM_WARNING_IDENTITY_DRIFT`

Phase BY direct-session warnings use `ATM_WARNING_CLAUDE_INBOUND_NOT_ACCEPT`
(remedy: set `crossSessionInbound` to `accept` and restart the session) and
`ATM_WARNING_CODEX_BINARY_NOT_FOUND` (install Codex or set `codex.binary_path`).

Phase AX.6 doctor findings must use these warning codes and actionable guidance:

- `ATM_ROSTER_NO_LEAD` — `assign one lead: atm teams update-member <team> <member> --agent-type lead`
- `ATM_ROSTER_MULTIPLE_LEADS` — `keep one lead: atm teams update-member <team> <member> --agent-type <other type>`
- `ATM_ROSTER_RESERVED_NAME` — `rename the member: atm-daemon is reserved for daemon-originated messages`
- `ATM_TASK_STALLED` — `check the assignee or close the task: atm task close <task_id> completed --stdin`
- `ATM_MEMBER_BLOCKED` — `<member> is waiting for interactive input; attach to its Herdr agent and answer the prompt`

Critical findings must cause a non-zero exit status.

### 11.5 Hooks Section (Phase BK)

Product requirement ID:
- `REQ-P-HOOK-004` `atm doctor`, run from a team with one or more active hook
  registrations (section 23), must call each registered module's `doctor()`
  through the daemon hook runner and report the reply.

Required behavior:
- the daemon runs `python3 <module_path> doctor` with stdin
  `{"schema_version", "hook": "doctor", "team", "phase", "custom"}` (the
  row's stored `custom`); the module replies `{"success": <bool>,
  "message": "<text>", "findings": [...]}`, where `findings` is optional
  and each finding has the fields of atm's doctor finding (`severity`
  `info|warning|error`, `code`, `message`, optional `remediation`); any
  other shape is `ATM_HOOK_MALFORMED` (Rand, 2026-10-18: "doctor would need
  to know team, phase and it would return a dict/array (whatever is
  consistent w/ what doctor expects)")
- the report carries a `hooks` section with one entry per distinct
  `(module_path, cwd, team, phase)` among the caller team's active
  `hook_registration` and `cron_schedule` rows, naming its `hooks`,
  `schedules`, `team`, `phase` and `timeout_ms`, with the reply's
  `success`, `message` and `findings`, or the typed error (`ATM_HOOK_EXIT`,
  `ATM_HOOK_TIMEOUT`, `ATM_HOOK_MALFORMED`) when the call fails; the calls
  run concurrently under the doctor request's budget
- the section is empty, not absent, when the team has no active
  registration; it must never make `atm doctor` fail or raise the overall
  status by itself
- the `--json` output always carries the section, as `"hooks": []` when
  empty; a consumer built before Phase BK must decode a report that lacks
  it (serde default)
- atm must store and compare no module sha (Rand, #1873 round 3): integrity
  of the installed module is what the module's own `doctor()` reports

Satisfied by:
- `REQ-CORE-HOOK-001` for the runner boundary the section calls through
- `REQ-ATM-OUT-001` for rendering

## 12. `atm teams`

Product requirement ID:
- `REQ-P-TEAMS-001` `atm teams` must satisfy the documented retained local
  team recovery contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects
- `REQ-CORE-TEAM-001` for local team discovery, roster mutation, and
  backup/restore behavior

### 12.1 Purpose

Provide the minimum retained local team-recovery surface required for initial
release and the documented backup/restore workflow.

### 12.2 Retained Surface

The retained `teams` surface for initial release is:
- `atm teams`
- `atm teams add-member`
- `atm teams update-member`
- `atm teams remove-member`
- `atm teams backup`
- `atm teams restore`

The retained surface explicitly does not include broader historical team
orchestration commands such as:
- `spawn`
- `join`
- `resume`
- `cleanup`

### 12.3 Required Behavior

Bare `atm teams` must:
- list discovered teams under ATM home deterministically
- expose at least team name plus enough summary information, such as member
  count, to pick a target team for restore or repair work

Both `atm teams add-member` and `atm teams update-member` accept `--role`
  as the public alias for `--agent-type`. Built-in agent types are
  `general-purpose`, `plan`, `lead`, `qa`, `worker`, `architect`, and `dev`;
  other names remain valid. `add-member --harness` accepts the same values
  as `update-member --harness`, rejects invalid values before adding a member,
  and defaults to `claude-code`.

`atm teams add-member` must:
- validate that the target team exists
- reject duplicate member names
- persist the new member entry deterministically in team config
- persist the member's durable `home_dir` on the canonical ATM roster row and
  project that same `home_dir` into compatibility `config.json.members`
- create any required local inbox state atomically with the roster update
- reject the reserved member name `atm-daemon` with
  `ATM_MESSAGE_VALIDATION_FAILED`; an existing legacy row may remain and is
  reported by `atm doctor` as `ATM_ROSTER_RESERVED_NAME`

`atm teams update-member` must:
- validate that the target team exists
- validate that the target member already exists
- update existing canonical roster metadata without creating a new member
- accept point updates for the accepted mutable roster metadata:
  - `home_dir`
  - `harness`
  - `agent_type`
  - `model`
  - `recipient_pane_id`
- reject requests that attempt to use `update-member` as implicit member
  creation
- reject operator attempts to set `cwd`, `live_cwd`, or `launch_cwd`; runtime
  working location and startup-location logging are not operator-settable
  through `update-member`
- project the repaired metadata deterministically into compatibility
  `config.json`
- preserve unchanged member metadata when a field is not supplied
- reject the reserved member name `atm-daemon` with
  `ATM_MESSAGE_VALIDATION_FAILED`; an existing legacy row may remain and is
  reported by `atm doctor` as `ATM_ROSTER_RESERVED_NAME`

`atm teams remove-member` must:
- require the caller identity to belong to the target team
- validate that the target team and member exist
- remove exactly the requested member from the canonical roster
- allow removing the last member or the currently authenticated caller
- leave the removed member's inbox state untouched
- support human-readable and pretty-printed JSON output

`atm teams backup` must:
- create a timestamped snapshot under the ATM team backup area
- capture the current `config.json`
- capture the ATM-owned `.atm-state` tree for workflow compatibility state when
  present
- capture the selected team's durable state from the host-scoped SQLite
  database at `~/.atm/db/mail.db`
- capture team inbox files, excluding transient `*.lock` sentinels, dotfiles,
  and restore markers
- capture the ATM team task bucket
- report the created backup path in human and JSON output
- not claim to back up the separate Claude Code project task list

`atm teams restore` must:
- restore from the newest snapshot by default or from an explicit backup path
- support a dry-run mode that reports members, inboxes, and tasks that would
  be restored
- preserve the current team-lead entry and current `leadSessionId`
- add only missing non-lead members from the snapshot
- clear runtime-only restored-member fields such as session, activity, and
  pane state before persisting them
- restore the ATM-owned `.atm-state` workflow compatibility state from the
  chosen snapshot when present
- restore the selected team's durable state back into the host-scoped SQLite
  database from the chosen snapshot
- restore non-lead inbox files from the chosen snapshot deterministically
- treat stale inbox `*.lock` sentinels as transitional compatibility
  diagnostics rather than a restore correctness gate
- restore the ATM team task bucket and recompute `.highwatermark` from the
  maximum restored task id
- fail with a structured error when backup material is missing or malformed
- avoid partial restore on validation or snapshot-load failure

### 12.4 Output Contract

Human output must make the performed action and target team clear.

JSON output must include:
- `action`
- `team`

`add-member` JSON output must additionally include:
- `member`

`update-member` JSON output must additionally include:
- `member`

`remove-member` JSON output must additionally include:
- `member`

`backup` JSON output must additionally include:
- `backup_path`

`restore` JSON output must additionally include:
- `backup_path`
- `members_restored`
- `inboxes_restored`
- `tasks_restored`

Dry-run `restore` JSON output must additionally include:
- `dry_run = true`
- `would_restore_members`
- `would_restore_inboxes`
- `would_restore_tasks`

## 13. `atm members`

Product requirement ID:
- `REQ-P-MEMBERS-001` `atm members` must satisfy the documented local roster
  inspection contract.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects
- `REQ-CORE-TEAM-001` for local roster loading and deterministic projection

### 13.1 Purpose

List the current local team roster for verification, recovery, and restore
follow-up without depending on daemon-only or hook-only state.

### 13.2 Supported Flags

- `--team <name>`
- `--json`

### 13.3 Required Behavior

`atm members` must:
- resolve the effective team using the retained team-resolution rules
- load the local team roster from canonical ATM roster state
- return a structured error when the team is missing from canonical ATM roster
  state
- show all rostered members deterministically, with `team-lead` first when
  present and remaining members in stable local order
- use these names distinctly:
  - `home_dir`: durable SQL-backed agent-home directory for the member; for
    worktree-backed members it preserves the worktree home and the canonical
    association back to the owning main repo
  - `live_cwd`: runtime-only working-directory overlay for the invoking ATM
    member when the active CLI/doctor process can bind `ATM_IDENTITY` to the
    displayed member; never durable roster metadata
  - `launch_cwd`: startup-only current-directory snapshot emitted to ATM CLI
    startup logs; never durable roster metadata
- never use bare `cwd` when `launch_cwd` or `live_cwd` is the real meaning
- expose currently persisted member metadata that ATM already knows durably,
  such as `home_dir`, type, harness, model, or pane id, and may overlay
  `live_cwd` for the invoking member only
- not persist `live_cwd` or `launch_cwd` as canonical member roster metadata
- remain useful without daemon or hook state

Richer runtime state, such as live session or activity data, may be layered on
later, but it is not required for the retained local release surface.

### 13.4 Output Contract

Human output must show:
- team name
- one row per member
- enough persisted member detail to verify roster repair or restore outcomes

JSON output must include:
- `team`
- `members`

Each member object must expose at least:
- `name`
- `harness`: the persisted roster harness using its stable kebab-case spelling
  (for example `hermes` or `python-graft`)
- persisted local member metadata when present

## 14. `atm help` (Phase Y additive CLI feature)

Product requirement ID:
- `REQ-P-HELP-001` `atm help` must satisfy the documented conceptual-help
  contract for the daemon + SQLite release line.

Satisfied by:
- `REQ-ATM-CMD-001` for CLI entry, parsing, and dispatch aspects
- `REQ-ATM-OUT-001` for human-readable and JSON output aspects

### 14.1 Purpose

Provide one ATM-owned conceptual help surface that complements clap-generated
syntax help without duplicating the flag/argument contract already exposed by
`--help`.

### 14.2 Required Behavior

`atm help` must:
- remain a separate subcommand from clap-generated `atm --help`
- provide `atm help --list`
- provide `atm help <topic>`
- provide `atm help <topic> --json`
- delegate `atm help <subcommand>` to the authoritative clap `--help` output
  first, with any ATM-owned prose appended after that output when needed
- treat clap output as the single source of truth for command flag
  documentation
- keep concept topics in one typed topic registry rather than scattered prose
  fragments
- keep topic output concise and point to installed long-form docs when the
  topic has an authoritative user-doc file
- keep this Phase `Y` slice narrowly on conceptual help plus wording cleanup
  rather than broadening into general structured JSON-input work

Tier-1 concept topics for the first delivery:
- `config`
- `errors`

Tier-2 concept topics for the first delivery:
- `hooks`
- `identity`
- `skills`

### 14.3 Output Contract

Human output must:
- clearly distinguish concept topics from command syntax help
- preserve clap output verbatim when the target is a subcommand
- include the installed-doc pointer when the concept topic has authoritative
  long-form user docs

JSON output must:
- expose the requested topic or command target
- identify whether the result is:
  - `overview`
  - `topic_list`
  - `concept_topic`
  - `command_help`
- include the rendered help body in a structured field suitable for agent use
- include the installed-doc pointer when the concept topic has authoritative
  long-form user docs

### 14.4 Installed User Documentation

Product requirement ID:
- `REQ-P-USER-DOCS-001` ATM must ship a versioned installed end-user document
  corpus that complements `atm help`.

Satisfied by:
- intentionally undecomposed product requirement; this spans repo-owned
  documentation, release packaging, help rendering, and publisher preflight

Required behavior:
- the authoritative repo-owned source tree for installed end-user docs is
  `docs/user-documents/`
- the installed destination is `<install-root>/share/doc/atm/`
- the installed primary entrypoint is `<install-root>/share/doc/atm/README.md`
- the default local-install root remains `~/.local/atm/<version>/`
- installed-doc lookup at runtime is derived from the installed `atm` binary
  location using the executable-relative path `../share/doc/atm/`
- runtime state under `~/.atm/` must remain distinct from the installed
  document tree
- `ATM_HOME` is the runtime/data root only and must not be used to locate the
  installed end-user document tree
- `atm help` may stay concise, but it must point users to the installed corpus
  for long-form operator guidance
- end-user docs must remain operator-facing only:
  - no direct SQLite queries
  - no direct database edits
  - no repo-internal development workflow instructions
- hook and built-in nudge-template docs must enumerate the exact supported
  operator surface and variables
- all user-doc links must be relative so the copied installed tree remains
  navigable after packaging

- `REQ-P-USER-DOCS-002` Installed end-user docs are a release-gated artifact.

Satisfied by:
- intentionally undecomposed product requirement; this spans repo-owned
  validation and release/publisher automation

Required behavior:
- every file in `docs/user-documents/` must carry the accepted metadata header
  with `reviewed_for_release`
- the release/publisher gate must fail closed when a required user-doc file is
  missing, stale for the target release version, or structurally invalid
- fenced `json`, `xml`, `toml`, and `bash` examples in the user-doc corpus
  must be mechanically validated
- the same canonical verifier must validate both the repo-owned source tree and
  the staged/installed copied tree
- phase-close evidence must prove the installed/archive output contains the
  expected copied corpus

## 15. Message And Workflow Model

Product requirement ID:
- `REQ-P-WORKFLOW-001` The message/workflow model must satisfy the documented
  persisted-field, two-axis, and legal-transition rules.
- `REQ-P-TEMPLATE-WORKFLOW-001` A decomposed templated message may carry a
  template-declared, generic workflow snapshot whose scope, state, stage,
  transition, and optional iteration are resolved at admission and retained
  immutably. ATM validates structure but must not reserve orchestration
  vocabulary or infer state from rendered content. The canonical decision is
  [ADR-046](./adr/ADR-046-template-declared-workflow-metadata.md).
- `REQ-P-TEMPLATE-TAGS-001` Template-declared literal tags, sender/instance
  tags, and ATM-derived search tags must retain distinct provenance. The
  admission-time applied-template snapshot is historical truth; an effective
  tag projection is a deterministic search aid only; derived tags are
  reproducible from the immutable snapshot rather than caller-writable data.
  Reserved generated tag prefixes must not be caller-spoofable.
- `REQ-P-WORKFLOW-ANALYTICS-001` ATM must make the immutable template workflow
  snapshot available through its local query surfaces for generic duration and
  iteration analysis. Optional OpenTelemetry-compatible export is a projection
  of durable facts and must not alter routing, admission, policy, or security
  decisions.

Satisfied by:
- `REQ-CORE-WORKFLOW-001` for the canonical two-axis model and legal
  transitions
- `REQ-CORE-TEMPLATE-WORKFLOW-001` `atm-core` must own the transport-neutral
  declaration validation and pure merged-variable resolution for optional
  template workflow facts. It must carry opaque bounded scope, state, stage,
  transition, and iteration values into an immutable admission snapshot;
  neither it nor any downstream surface may reserve orchestration vocabulary
  or infer facts from rendered content. The requirement derives from ADR-046
  and satisfies `REQ-P-TEMPLATE-WORKFLOW-001`.
- `REQ-RUSQLITE-TEMPLATE-WORKFLOW-001` `atm-storage-rusqlite` must own the
  additive migration, atomic persistence, and indexed query projection for
  the already-validated workflow snapshot. Its durable tag columns are limited
  to existing caller/instance tags, the immutable applied-template tag
  snapshot, and the atomically computed `effective_tags_json` search
  projection; derived tags have no independently persisted column. It adds no
  storage capability trait and never rebuilds history from mutable catalog
  data. The requirement derives from ADR-046 and satisfies
  `REQ-P-TEMPLATE-WORKFLOW-001` and `REQ-P-TEMPLATE-TAGS-001`.
- `REQ-CORE-WORKFLOW-ANALYTICS-001` `atm-core` must expose immutable workflow
  facts and their tag provenance through local query/projection contracts for
  generic duration and iteration analysis. Any optional telemetry sink is a
  non-authoritative read-side projection only: it cannot affect message
  admission, routing, retry, policy, or security. The requirement derives
  from ADR-046 and satisfies `REQ-P-WORKFLOW-ANALYTICS-001`.

### 15.1 Persisted Message Fields

Required fields:
- `from`
- `text`
- `timestamp`
- `read`

Optional fields:
- `source_team`
- `summary`
- `message_id`
- `taskId`
- `pendingAckAt`
- `acknowledgedAt`
- `acknowledgesMessageId`
- `parentMessageId`
- `threadMode`
- `metadata`

Unknown fields must be preserved.

For ATM-authored messages:
- ATM machine-readable identity is mandatory
- ATM uses one logical message identity and exports it through `message_id` on
  the shared compatibility surface
- ATM service addressing accepts ULID text only
- thread/update metadata uses `parentMessageId` plus `threadMode`
- time-bounded ephemeral retention uses SQLite-owned `expires_at`
- ATM-authored machine identifiers must not be null or blank

Legacy or externally imported records may still omit `message_id`; the rewrite
must preserve such records without inventing synthetic ids during read.

### 15.2 Two-Axis Canonical Model

The canonical model has two independent axes.

Read axis:
- `Unread`
- `Read`

Ack axis:
- `NoAckRequired`
- `PendingAck`
- `Acknowledged`

Persisted-field classification:
- read axis:
  - `read = false` => `Unread`
  - `read = true` => `Read`
- ack axis:
  - `acknowledgedAt` present => `Acknowledged`
  - else `pendingAckAt` present => `PendingAck`
  - else => `NoAckRequired`

Derived message class for queue logic:
1. ack axis `PendingAck` => `PendingAck`
2. else ack axis `Acknowledged` => `Acknowledged`
3. else read axis `Unread` => `Unread`
4. else => `Read`

The canonical two-axis model is distinct from the read command’s display buckets.

### 15.3 Required State Transitions

```text
Send normal message
  -> (Unread, NoAckRequired)

Send ack-required message
  -> (Unread, PendingAck)

Send task-linked message
  -> persist taskId
  -> (Unread, PendingAck)

Read own inbox with marking enabled, normal unread message
  (Unread, NoAckRequired) -> (Read, NoAckRequired)

Read own inbox with marking enabled, ack-required unread message
  (Unread, PendingAck) -> (Read, PendingAck)

Peek any inbox
  (Unread, NoAckRequired) -> (Unread, NoAckRequired)
  (Unread, PendingAck) -> (Unread, PendingAck)
  (Read, NoAckRequired) -> (Read, NoAckRequired)
  (Read, PendingAck) -> (Read, PendingAck)
  (Read, Acknowledged) -> (Read, Acknowledged)

Ack workflow
  (Read, PendingAck) -> (Read, Acknowledged)
  and emit a reply message that references the original message id

Clear workflow
  remove only (Read, NoAckRequired) and (Read, Acknowledged)
```

Disallowed transitions:
- any transition that makes the read axis move from `Read` back to `Unread`
- `Acknowledged -> PendingAck`
- `Acknowledged -> NoAckRequired`
- clearing a message in `PendingAck`
- clearing a message with read axis `Unread`

The implementation must encode legal transitions in code structure, not only in comments or tests.

### 15.4 Task Metadata Rule

Messages with `taskId` are task-linked messages.

Required rules:
- a task-linked message never requires acknowledgement; readiness is signalled
  by the task pass (`task_ready`), and start by `atm task start`
- acknowledgement is message hygiene only: `atm ack` MUST NOT read, gate on,
  or change task state, and task admission MUST NOT reject a message ack
- every transition, rejection, and reminder is append-only audit data; a
  same-agent resend of an open task id records no task event and changes no task
  state; it refreshes only the assignment message linkage (Phase BA design
  §3.1a); the durable tables and replay contract are
  defined by ADR-062

Task lifecycle (Phase BA):
1. A task MUST exist as exactly one row per `(team, task_id)`.
2. Task state MUST be `assigned` (queued), `active` (working), or closed.
3. An agent MUST hold at most `max_tasks` `active` tasks. `max_tasks` is the
   roster `metadata_json` key `max_tasks` for that member, defaulting to 1 when
   unset; a stored value that is not an integer of at least 1 refuses the start.
   Set it with `atm teams update-member <team> <member> --max-tasks <N>` (minimum
   1). The limit is checked when a task **starts** (the implicit
   `assigned → active` move; rejected as `TaskMaxActiveReached`
   (`ATM_TASK_MAX_ACTIVE_REACHED`)). Recovery is to complete or cancel an
   active task, or raise the limit with `atm teams update-member <team>
   <member> --max-tasks <N>`. The limit is never checked at `atm task assign`
   admission — any number of `assigned` rows may queue behind the active ones.
4. Starting a task MUST be `atm task start <id>` by the assignee; it MUST move
   the task from `assigned` to `active`, MUST place it at the end of the started
   group at the head of the queue (behind the agent's other active tasks), and
   MUST send the assigner a start message. The daemon MUST NOT start a task.
5. An agent's queue MUST be ordered by `(position, assigned_at, task_id)`;
   `assigned_at` MUST be the time of the current assignment; it is reset only by reassignment or reopen and never by a queue move; a new task's default position MUST be the
   end of the queue.
6. `atm task move <id> --before <other> | --head | --end` MUST reposition an
   `assigned` task only; `--head` MUST place it next up behind the agent's
   active tasks, and an active task MUST never be repositioned or preempted.
   Started (`active`) tasks always sort ahead of `assigned` tasks; each group
   keeps its order.
7. Closing a task MUST record one typed outcome from
   `completed | refused | cancelled` with optional reason text,
   MUST remove the task from the queue, and MUST append a timestamped event.
8. Reassignment and reopening MUST use `atm task assign` on the same id:
   an open id may be reassigned in place, and a closed id may be reopened;
   neither operation creates a second row or permits simultaneous assignees.
   Every transition MUST append exactly one `task_events` row under that id;
   `reassigned` and `reopened` are event kinds, not outcomes.
9. `atm task` MUST be the closed subcommand set `assign`, `start`, `close`,
   `move`, `list`, `events`; `atm send <agent> --task-id <id>` MUST alias `assign`
   and `atm send <assigner> --task-complete --task-id <id>` MUST alias
   `close <id> completed` with a mandatory report.
10. Close MUST deliver the report message before applying the close; an
    already-complete task MUST deliver and inform the caller; a task id that
    never existed MUST fail without writing a message.
11. `atm task list` MUST show the caller's queue in order and `--all` MUST show
    every member's queue; agent state shown there MUST be read live from the
    canonical roster record and MUST NOT be persisted.
12. `atm queue` MUST deliver as an ephemeral queue item that is a scheduling
    view over the message, never a task row or `task_events` entry; it MUST
    close on read, or on ack when `requires_ack` is set, and MUST be
    discharged before the next task is nudged.
13. A refusal MUST release the next queued task; consecutive refusals by one
    agent MUST escalate instead of continuing to feed.

Nudge invariant (Phase BA):
14. Nudge eligibility MUST consume the exact canonical `RuntimeMemberState`
    from the ephemeral roster record; it MUST NOT consume
    `PickerMemberStatus`, a `RuntimeHealth` projection, raw Herdr output, or
    heartbeat DTOs.
15. `Idle` with one or more open tasks MUST be nudged, no more than once per
    60 seconds per member. Each nudge MUST list every open task of that
    member. Reminder and stall/escalation state MUST be tracked once per
    member on the head task row only. The first prompt is `task_ready`; later
    prompts are `task_reminder` with a rising attempt. Every assignment
    produces one `task_queued` line at write time.
16. `Active` MUST never be nudged or diverted to another task.
17. `Blocked` or `Offline` MUST escalate once per episode and MUST receive
    zero nudges.
18. Escalation MUST be one ordinary message to the roster lead (when exactly
    one) and to every configured escalation recipient, resolved
    independently; the head task row's reminder count (the member's single
    reminder count) MUST escalate again every time it reaches a
    `TASK_STALLED_REMINDER_THRESHOLD` (10) budget boundary (10, 20, 30, ...),
    and nudging to the assignee MUST continue in between escalations, with no
    cap and no terminal hold. Only sustained assignee activity — `Active`
    observed continuously for at least one `TASK_REMINDER_INTERVAL_MS` —
    resets the member's reminder and lead-notification counters on the head
    task row; a shorter burst of activity does not.

Task-history amendment (2026-09-26, issue #1599): rule 9's closed subcommand
set additionally admits `history`, a read-only view over the past N tasks for
the team (open and completed, newest first by `assigned_at`), with optional
`--member` and `--limit`. It reuses the existing task-ledger list transport
(`TaskLedgerQuery::History`) rather than adding a new request/response shape,
and it never writes a task row, a `task_events` row, or a queue position; it
does not alias into or replace `assign`, `start`, `close`, `move`, `list`, or
`events`. See ADR-062's "History view" section for the read contract.

## 16. Observability Requirements

Product requirement ID:
- `REQ-P-OBS-001` ATM observability must satisfy the documented best-effort
  emit behavior and shared query/follow/health expectations.
- `REQ-P-OBS-002` ATM retained logs must use one host-scoped ATM-owned default
  directory and must not derive that retained location from `ATM_HOME`.
- `REQ-P-OBS-003` ATM retained logging must be non-silent by default for the
  daemon lifecycle baseline and for every warning/error emitted by ATM
  subsystems.
- `REQ-P-OBS-004` ATM retained-log maintenance must keep daemon success-path
  observability off the synchronous file-I/O hot path.
- `REQ-P-OBS-005` Every durable task event and prompt handoff must be
  exportable through OpenTelemetry when an endpoint is configured. Export is
  a non-authoritative projection of durable rows and must never alter task
  state, routing, admission, retry, policy, or security.
- `REQ-CORE-TASK-TELEMETRY-001` `atm-core` must expose one typed task telemetry
  record and sealed best-effort sink. The record may contain typed ledger and
  handoff facts only; message bodies, template variables, and free-form event
  detail are forbidden. Telemetry is non-authoritative: a dropped, rejected or
  timed-out export never fails or rolls back the task operation. Export is
  configured only through `ATM_OTEL_ENDPOINT` (absent = inert),
  `ATM_OTEL_PROTOCOL` (`grpc` only, the default), `ATM_OTEL_AUTH_HEADER` and
  `ATM_OTEL_SERVICE_NAME` (default `atm-daemon`), and log routing through
  `ATM_LOG_DESTINATION` (`file` default, `otel`, `both`; `otel`/`both` require
  an endpoint). Invalid values return `ATM_TELEMETRY_EXPORT_CONFIG_INVALID` and
  ATM continues with export disabled. The auth header is redacted from debug
  output and never appears in doctor health.

Satisfied by:
- `REQ-ATM-OBS-001` for CLI bootstrap/injection aspects
- `REQ-CORE-LOG-001` for ATM log query/follow service aspects
- `REQ-CORE-DOCTOR-001` for observability health reporting aspects
- `REQ-CORE-OBS-001` for ATM event and query-model boundary aspects
- `REQ-P-OBS-005` and `REQ-CORE-TASK-TELEMETRY-001` are satisfied by ADR-064,
  `TaskTelemetryRecord`, `TaskTelemetrySink`, the task-telemetry boundary
  manifest, and the daemon composition in `atm-daemon-bootstrap` (ADR-064
  D11), proven by `telemetry_lifecycle_tests` against a live OTLP gRPC
  receiver
- `REQ-DAEMON-OBS-001` and `REQ-DAEMON-OBS-002` for daemon/runtime retained
  event-baseline aspects

ATM must emit structured records through `sc-observability`.

Initial shared integration scope:
- `sc-observability-types`
- `sc-observability`
- `sc-observability-log` (all 1.5.0)

Outside the initial retained observability integration:
- `sc-observe`
- Phase BD integrates task telemetry with OpenTelemetry through the ATM-owned
  task telemetry boundary; `atm-core` does not import an exporter crate.

Required ATM event classes:
- command started
- command succeeded
- command failed
- mailbox record skipped

Required ATM event fields:
- command name
- team when known

Required retained-log maintenance behavior:
- successful daemon event emission must spend at most one bounded in-memory
  handoff on the synchronous path; it must not reopen, append, flush, rotate,
  or prune retained files inline before returning control to the active daemon
  request/lifecycle path
- blocking retained-log admission must use the queue-backed
  `sc-observability` logger admission path (`Logger::log()`); any future
  non-blocking admission path must use `Logger::try_log()` and handle explicit
  queue-full degradation
- `flush()` / `shutdown()` are the only durability barriers for retained-log
  writes; queue admission alone must not be treated as immediate persistence
- retained-log file append, rotation, and pruning must run on background
  maintenance machinery instead
- if retained-log maintenance falls behind, ATM must degrade explicitly with
  structured diagnostics rather than silently blocking the daemon success path
- retained-log pruning must use a bounded work budget per maintenance tick and
  must not rely on an unbounded wall-clock scan
- the retained-log shutdown threshold is configured through
  `RetainedLogPolicy.writer_shutdown_timeout`
- actor identity when known
- target identity when known
- task id when known
- result
- error class on failure
- count when applicable
- transition count when applicable

Emission is best-effort:
- logging failures must never block retained command behavior
- command correctness takes priority over observability delivery

Typed observability migration requirement:
- ATM must complete the phased migration from raw observability labels to
  validated `ActionName` / `OutcomeLabel` values at every `DaemonEvent`
  construction site and every `SubsystemObservability::event()` call site.
- The current Phase W line intentionally stops short of that full migration.
  The remaining call-site conversion is tracked work, not optional cleanup.
- The final migration step depends on upstream `sc-observability-types`
  support for a validated static-construction helper such as
  `validated_static!` or `const new_static()`.

Sink policy:
- the shared file sink is required for retained ATM observability
- default ATM-owned retained logs live at `~/.atm/logs/atm.log.jsonl`
- `ATM_LOG_DIR` overrides the exact retained log directory
- retained log location is host-scoped and must not derive from `ATM_HOME`
- ATM-owned retained logs must not default to:
  - `~/logs/`
  - `~/.claude/logs/`
  - `.local/share/logs/`
- the shared console sink is optional and must remain off by default for normal
  ATM CLI command execution so command output stays stable
- console logging may be enabled later for explicit local debugging or
  integration testing

Diagnostic logging rules:
- retained logging must include the daemon lifecycle baseline by default:
  - start requested
  - startup completed / ready
  - shutdown requested
  - shutdown completed
  - degraded / abnormal-exit signals
- command failures must emit structured failure diagnostics before the CLI
  exits, even when the command fails before reaching a core service
- degraded recovery paths that intentionally continue, such as malformed-record
  skips or missing-config fallback warnings, must also emit structured warning
  diagnostics
- every ATM warning/error diagnostic must carry a stable ATM-owned error code in
  addition to human-readable text
- command lifecycle failure events must include the stable error code when one
  is available
- every `warn!` / `error!` event emitted by ATM subsystems must remain present
  in retained logs by default

`atm log` and `atm doctor` are not best-effort features in the same sense:
- they are explicit observability consumers
- if shared query/health APIs are unavailable, they must fail with clear structured errors

## 17. Error Requirements

Product requirement ID:
- `REQ-P-ERROR-001` Public command failures must satisfy the documented
  structured error requirements.

Satisfied by:
- intentionally undecomposed product requirement; crate-local error ownership
  remains derived from command and service requirements rather than a dedicated
  crate requirement ID in this pass

All user-visible failures must use structured errors with recovery guidance.

Persisted-data failures must preserve parser and entity context when available.

Stable error-code rule:
- every public `AtmError` must map to a stable ATM-owned error code
- ATM warning and error logs must include that code
- CLI bootstrap and argument-validation failures must also be logged with a
  stable error code before process exit
- the single source of truth for ATM-owned error codes is
  [`atm-error-codes.md`](./atm-error-codes.md)

Minimum error categories:
- configuration
- missing document
- address
- identity resolution
- team not found
- agent not found
- mailbox read
- mailbox write
- message validation
- store
- ingest
- export
- transport
- daemon runtime
- daemon singleton
- daemon client

Current runtime required families:
- store:
  - SQLite bootstrap/open
  - schema/transaction
  - busy-timeout / saturation
- ingest:
  - replay/import failure
  - backpressure/degraded ingest
- export:
  - historical Claude compatibility export failure
  - re-export/replay failure
- transport:
  - local daemon request failure
  - remote connect/timeout/protocol failure
- daemon runtime:
  - shutdown timeout
  - signal/reload failure
  - runtime over-capacity
- daemon singleton:
  - already-running daemon
  - stale-artifact cleanup/release failure
- daemon client:
  - daemon unavailable
  - daemon health-query timeout
- serialization
- file policy
- wait timeout
- observability emit
- observability query
- observability health

Mutation failures must be fail-safe:
- no partial send writes
- no partial read-mark updates
- no illegal state transitions after failed persistence

## 18. Reliability Requirements

Product requirement ID:
- `REQ-P-RELIABILITY-001` The retained command surface must satisfy the
  documented durability and consistency constraints.

Satisfied by:
- `REQ-CORE-MAILBOX-001` for atomicity, duplicate suppression, and mailbox
  consistency aspects

- mailbox writes must be atomic
- concurrent appends must not silently lose messages
- duplicate message ids must not be appended twice
- read-time duplicate message ids collapse to the newest visible entry
- corrupt records should be skipped individually when possible
- persisted config/team schema drift should recover with deterministic defaults
  when safe
- missing team config may use only the explicitly documented send fallback
  behavior
- persisted config/team records with missing identity or routing-critical fields
  must fail or be isolated rather than guessed
- missing inbox files are treated as empty inboxes
- seen-state races must not corrupt mailbox data
- observability emission failures must not corrupt command behavior

## 19. Testing Requirements

Product requirement ID:
- `REQ-P-TEST-001` The rewrite must satisfy the documented testing obligations.

Satisfied by:
- intentionally undecomposed product requirement; this governs workspace-level
  test coverage expectations rather than a single crate-local requirement ID

Because `sc-observability` is newly introduced into ATM, the rewrite must add explicit test coverage for:
- ATM event emission through the observability port boundary
- best-effort emission failure behavior
- two-axis state classification
- two-axis state transition enforcement
- log query by severity
- log query by structured field match
- log follow/tail behavior
- doctor observability-health reporting
- teams list behavior over the local ATM home
- members list behavior over local team config
- add-member duplicate validation and inbox creation
- backup snapshot completeness
- restore dry-run reporting
- restore preservation of team-lead / `leadSessionId`
- restore recomputation of `.highwatermark` to the maximum restored task id
- retained mail-command correctness when observability emission fails
- clear eligibility behavior

The implementation must include:
- `atm-core` tests for observability port behavior using test doubles
- CLI integration tests for `atm log`
- CLI integration tests for `atm doctor`
- CLI integration tests for `atm ack`
- CLI integration tests for `atm clear`
- CLI integration tests for `atm teams`
- CLI integration tests for `atm members`

Required testing architecture:
- default test suites and all core correctness tests must not depend on:
  - daemon spawn
  - socket publication timing
  - retry sleeps
  - environment mutation races
  - auto-start side effects
  - unbounded waits
  - panic-unsafe shared/global test hooks
- these patterns are treated as sources of flake and false confidence rather
  than as acceptable test infrastructure
- a test that might hang is invalid even if it does not use
  `thread::sleep(...)`
- tests must use bounded waits tied to observable predicates or handshakes

- `REQ-P-SMOKE-001` The repository must expose one smoke command family:
  - `just smoke`
  - `just smoke fast`
  - `just smoke thorough`

  Required behavior:
  - `just smoke fast` must prove the clean-room happy path on a new disposable
    baseline:
    - daemon bring-up
    - team setup
    - `doctor`
    - `atm send` without `--requires-ack`
    - `atm send` with `--requires-ack`
    - `atm read`
    - `atm ack`
    - nudge-visible flow
    - clean shutdown
  - `just smoke` must include the `fast` lane plus broader retained/admin/
    operator coverage and must provide root-cause notes for every deviation
  - `just smoke thorough` must include the `normal` lane plus every CLI
    interface on happy path and common error paths, with explicit PASS/FAIL/
    SKIP row output and root-cause notes for every deviation
  - `just smoke thorough` must also include one real same-host `atm-graft`
    lane that proves:
    - one graft host session connects to the same daemon used by the CLI lane
    - post-send nudge delivery succeeds end-to-end
    - unary graft `read`, `ack`, and `send` all succeed over the shared daemon
      contract
    - the CLI operator can observe the graft-host reply/follow-up effects
  - `just smoke thorough` must also include one shared-host multi-workspace
    lane where two or more workspaces use different `ATM_HOME` values while
    sharing the same host `HOME`, daemon, SQLite database root, and retained
    log root; that lane must prove:
    - concurrent `send` traffic from multiple workspaces succeeds
    - concurrent `read` / `ack` traffic from multiple workspaces succeeds
    - no cross-workspace message leakage occurs
    - the shared daemon remains healthy until both workspaces finish

- `REQ-P-SMOKE-002` Smoke reporting must write:
  - tracked latest smoke reports:
    - `reports/smoke/smoke-fast.md`
    - `reports/smoke/smoke.md`
    - `reports/smoke/smoke-thorough.md`
  - gitignored timestamped smoke reports using the shared
    `YYYY-MM-DD-HH-MM-SS-*` convention
  - one canonical JSON payload per run that records row verdicts, binary SHA,
    duration, and pass/fail/skip counts

- `REQ-P-SMOKE-003` Smoke logging must support two modes:
  - smoke/debug mode may enable detailed lifecycle/send/read/ack/nudge event
    visibility for retained-log analysis
  - ordinary runtime logging must remain quiet enough that routine send/read/
    ack success does not clutter normal operator logs

- `REQ-P-BENCHMARK-001` Physical performance benchmarks must preserve the
  interactive OS user's canonical ATM state.

  Required behavior:
  - a physical benchmark runs only as a dedicated, disposable benchmark OS
    account whose `HostRuntimeScope` is independently derived for that account;
    it must not select an alternate root, endpoint, lock, or daemon through
    `ATM_HOME`, environment variables, symlinks, a workspace path, or a
    second daemon for the interactive account
  - the benchmark runner must refuse before daemon-switch, SQLite open,
    destructive filesystem work, or daemon start unless the executing account
    proves its benchmark-account contract and canonical state policy
  - the current interactive OS user's `~/.atm/db` tree must never be renamed,
    replaced, deleted, restored, or used as a physical benchmark fixture
  - destructive benchmark-account reset or restore requires a completed,
    verified SQLite-consistent snapshot made with the SQLite backup API; the
    snapshot manifest records integrity evidence and incomplete snapshots are
    never restore candidates
  - setup, snapshot verification, reset, daemon lifecycle, and post-run
    restoration occur outside the timed benchmark interval; evidence records
    their durations separately and invalidates a result if they contaminate a
    timed sample
  - `atm teams backup` is selected-team recovery material, not a whole-host
    database backup and not authorization for a benchmark to mutate the
    interactive user's durable SQLite state

  This requirement is governed by ADR-052 and composes with ADR-026's one
  `HostRuntimeScope` per OS user.

- `REQ-P-COVERAGE-001` Coverage reporting must remain separate from ordinary
  test execution.

  Required behavior:
  - the repository must expose `just coverage`
  - plain `just test` must not implicitly collect coverage
  - coverage reporting must write tracked latest reports:
    - `reports/coverage/mac.md`
    - `reports/coverage/win.md`
  - coverage reporting must also write gitignored timestamped reports using
    the same timestamp convention as smoke reporting
  - an explicit local coverage run may overwrite only the tracked latest
    report for the host platform that executed the run
  - the other tracked platform report may remain at its last real result or an
    explicit placeholder until that platform executes its own coverage run
  - Linux tracked-latest coverage artifacts are deferred/unsupported in the
    current Phase Z line and the coverage runner must fail clearly on Linux
    rather than silently pretending to produce supported tracked artifacts
- bare `join()`, `recv()`, `wait()`, or equivalent waits are prohibited in
  risky runtime/daemon test paths unless completion has already been proven by
  a bounded synchronization step
- test code must not use or reintroduce the current daemon-spawn pattern by
  name:
  - `spawn_test_daemon`
  - `warm_daemon`
  - `DaemonGuard`
  - `ATM_DAEMON_BIN`
  - direct `Command::new(...atm-daemon...)`
- there is no approved "test daemon launch" path for ordinary ATM correctness
  tests
- the primary test tiers are:
  - CLI/composition tests using a fake HTTP application client
  - in-process integration tests using the HTTP adapter over the shared
    request/response contracts
  - a narrow daemon-runtime suite for singleton/startup/shutdown/recovery
    requirements only
- real daemon process tests, if any, must be isolated to the daemon-runtime
  suite and must never become the default validation path for CLI or core
  business correctness

## 20. Acceptance Criteria

Product requirement ID:
- `REQ-P-ACCEPTANCE-001` The rewrite is complete only when the documented
  acceptance criteria are met.

Satisfied by:
- intentionally undecomposed product requirement; this defines overall product
  completion gates rather than a single crate-local obligation

The rewrite is ready when:
- `atm send` works through the documented production runtime path
- `atm read` works through the documented production runtime path
- `atm ack` works through the documented production runtime path
- `atm clear` works through the documented production runtime path
- `atm log` works through shared `sc-observability` APIs
- `atm doctor` works as a local diagnostics command with daemon/runtime
  visibility in the current SQLite/daemon architecture
- `atm teams` provides the retained local team recovery surface
- `atm members` provides the retained local roster verification surface
- retained commands preserve documented behavior, and any current-runtime shape
  changes are explicit in the requirements and architecture
- workflow-axis classification is correct
- workflow-axis transitions are encoded in implementation structure
- display buckets are derived consistently from the two-axis model
- task-linked messages never require acknowledgement; readiness is signalled by
  `task_ready`, and the assignee starts the task with `atm task start`
- observability integration is exercised by automated tests
- the file-by-file migration plan is complete enough to implement directly
- daemon singleton is enforced as requirement `#1` with the documented
  multi-layer guards
- the default test and CI paths contain no banned daemon-spawn helpers or
  timing-based daemon orchestration patterns
- the lint gate that enforces singleton/test-fidelity rules passes in `just
  lint`

Cross-document invariants that must remain true:
- `taskId` implies task-linked mail that never requires acknowledgement;
  readiness is signalled by `task_ready`, and start by `atm task start`
- a displayed message with `mutation_applied = true` has had its legal
  read/seen transition accepted into the supervised non-blocking handoff;
  durable `read = true` visibility may follow later
- pending-ack messages remain actionable until acknowledged
- `atm clear` never removes unread messages
- `atm clear` never removes pending-ack messages
- `atm read --timeout` returns immediately when the requested selection is already non-empty


## 21. Phase M: Mailbox Concurrency And Restore Atomicity

Phase M addresses blocking and important findings from the Phase L code review
(ARCH-CR-001 through ARCH-CR-004 and associated QA findings) that must be
closed before the 1.0 release.

### 21.1 Mailbox Concurrency Safety

- `REQ-CORE-MAILBOX-LOCK-001` All mailbox read-modify-write operations must
  hold an exclusive advisory file lock for the duration of the operation.

  Rationale: `append_message` in `mailbox/mod.rs` currently reads the full
  inbox, appends one record in memory, then calls `atomic::write_messages` to
  replace the file. Two concurrent writers can both read the same snapshot and
  the later rename silently drops the earlier writer's append. This is ARCH-CR-001.

  Required behavior:
  - before entering any read-modify-write section on an inbox file, ATM must
    acquire an exclusive advisory lock on a well-known lock sentinel derived from
    the inbox path
  - the lock must be held for the full duration of read + modify + atomic
    replacement, including any durability sync that is part of the shared
    atomic-write helper boundary
  - lock release must happen automatically when the lock guard is dropped (RAII)
  - lock acquisition must use a bounded timeout (default 5 seconds) and fail
    with a structured `AtmError` carrying `AtmErrorCode::MailboxLockTimeout`
    when the timeout expires
  - the lock sentinel path is a transient runtime artifact: ATM writes the
    owner pid while the lock is held, unlinks the sentinel on guard drop, and
    must tolerate stale pid-bearing sentinels from crashed processes
  - advisory locking is cooperative: only concurrent ATM processes coordinate
  - any retained historical Claude inbox tooling must not let the sentinel lock
    block Claude Code native inbox appends because Claude does not participate
    in ATM's cooperative lock protocol

- `REQ-CORE-MAILBOX-LOCK-002` Mailbox locking must work on macOS, Linux, and
  Windows without platform-specific feature flags in consuming code.

  Required behavior:
  - on Unix: use `flock(2)` exclusive lock on the lock sentinel file descriptor
  - on Windows: use `LockFileEx` exclusive lock on the lock sentinel file handle
  - the public API must present a single `MailboxLockGuard` type that is
    platform-uniform; platform branching is internal to `lock.rs`
  - the `fs2` crate is the preferred implementation

- `REQ-CORE-MAILBOX-LOCK-003` Locks must be per-inbox-file, not per-team or global.

  Required behavior:
  - locking is scoped to a single inbox file path
  - two concurrent `atm send` commands to different recipients must not block each other
  - the lock sentinel path is `{inbox_path}.lock`

- `REQ-CORE-MAILBOX-LOCK-004` Every mailbox mutation path must acquire the lock.

  Required coverage:
  - `append_message` for both normal send and the missing-config team-lead notice path
  - workflow state writeback in read, ack, and clear paths
  - any future mutation path added to the mailbox layer

  Read-only `read_messages` calls with no following writeback do not require locking.

- `REQ-CORE-MAILBOX-LOCK-005` Multi-source mailbox commands must acquire their
  final required lock set before any mutating source reread, and must do so in
  deterministic path order.

  Rationale: `read`, `ack`, and `clear` do not operate on a single inbox file.
  The executed Phase P design permits unlocked observational snapshots when no
  mutation is committed from that snapshot, but any state-changing path must
  reacquire the full deterministic lock set, reload fresh source files under
  that lock set, recompute the mutation, and then persist. Locking only during
  the final write step would still allow stale reads and lost updates.

  Required behavior:
  - `read` is a `read_possible_write` path: it may take an unlocked
    observational snapshot of the source inbox set,
    but if display-state mutation is needed it must re-discover the current
    source-file set, dedupe duplicate paths, sort the resulting paths
    deterministically by canonical path string, acquire the full lock set, then
    reload and recompute under that lock set before persisting
  - `ack` uses an unlocked preflight plus one final superset lock: it may
    resolve the reply target and candidate source message from an unlocked
    preflight, but it must acquire the final sorted superset lock plan before
    the mutating source reread, then re-read and re-validate the pending
    acknowledgement state under that final lock set before writing either the
    source or reply mailbox state
  - mutating `clear` is a full-lock-through-persist path: it must acquire the
    deterministic lock set before its
    mutating source reread and must hold that lock set through removal
    computation, mailbox replacement, and workflow-sidecar updates; `clear
    --dry-run` remains observational and lock-free
  - final source-file discovery for a mutating path must use the command's
    existing requested-inbox plus origin-inbox resolution logic
  - legitimately absent inbox paths at discovery time are excluded from the
    lock set rather than locked speculatively
  - source enumeration faults are not treated as absent paths; if origin inbox
    discovery cannot enumerate the candidate directory completely, the command
    must fail closed instead of continuing with a partial source set
  - for any mutating path, those locks must remain held through the fresh
    surface computation, state transition, and final writeback
  - deterministic ordering must prevent deadlock when two commands contend on the
    same pair of inbox files in opposite discovery order
  - lock acquisition uses one total timeout budget for the full lock set, not a
    fresh timeout per file
  - if any lock in the set cannot be acquired, every previously acquired lock in
    that attempt must be released immediately and the command must fail without
    mutating any source inbox from a partially locked snapshot
  - partial lock acquisition must never degrade into a best-effort state-changing
    command result for `read`, `ack`, or `clear`
  - the unlocked observational snapshot used by `read`, `ack`, or dry-run
    `clear` must never be the snapshot from which a later mutating commit is
    persisted
  - source discovery for mutating commands must fail closed: if directory
    enumeration itself fails or if any directory entry in the candidate inbox
    directory cannot be enumerated reliably, the command must abort before the
    mutating reread instead of warning and continuing with a partial source set
  - if a discovered file disappears or becomes unreadable after lock planning
    but before or during the under-lock source-file load, the command must fail
    as a normal operator-actionable file-read error and must not persist any
    partial state

- `REQ-CORE-MAILBOX-LOCK-006` Single-process single-threaded usage must not
  regress measurably due to lock acquisition.

  Required behavior:
  - uncontended `flock` is a single syscall returning immediately; no background
    threads or polling loops
  - lock sentinel created lazily on first lock attempt

- `REQ-CORE-MAILBOX-LOCK-007` Lock acquisition must distinguish true lock
  contention from other lock-path I/O failures.

  Required behavior:
  - only retry errors that actually mean "lock currently held by another
    process" for the current platform/API surface
  - if the sentinel file cannot be opened, locked, or queried because of a
    non-contention I/O or OS error, fail immediately with `MailboxLockFailed`
    rather than sleeping until the timeout budget expires
  - `MailboxLockTimeout` is reserved for genuine contention or equivalent
    lock-busy conditions
  - operator recovery guidance must distinguish "wait and retry" from
    "repair filesystem/permissions state"

- `REQ-CORE-MAILBOX-LOCK-008` Stale-lock sweeping must identify rotated lock
  sentinels conservatively and must evict only verifiable orphaned candidates.

  Required behavior:
  - candidate matching is based on the basename, not the full path
  - the accepted sentinel predicate is:
    `file_name.ends_with(".lock") || file_name.contains(".lock.")`
  - the sweep must not use `path.extension() == "lock"` because that misses
    rotated sentinels such as `inbox.json.lock.old`
  - the sweep must not broaden to arbitrary substring matching such as
    `contains("lock")`; non-sentinel files like `locksmith.txt` must not be
    considered
  - a matched candidate is evictable only when its contents parse as the
    documented `pid[:token]` owner record format and `process_is_alive(pid)`
    returns false
  - malformed or unreadable candidate contents are treated as non-evictable and
    must be left in place for explicit operator cleanup instead of speculative
    deletion
  - the sweep is a best-effort stale-artifact cleanup path, not a second lock
    authority; it must not claim ownership without the existing advisory-lock
    acquisition succeeding afterward
  - Windows rename semantics must not be assumed to match Unix for a live held
    lock handle; rotated-name sweeping exists to clean up post-crash or
    externally renamed artifacts, not to coordinate live-lock handoff

  Acceptance Criteria:
  - positive predicate cases: `inbox.json.lock`, `inbox.json.lock.old`, and
    `inbox.json.lock.replaced` are all treated as stale-sentinel candidates
  - negative predicate cases: malformed or unrelated names such as
    `inbox.json.lockold`, `locksmith.txt`, and `inbox.locksmith.json` are not
    treated as stale-sentinel candidates
  - malformed rotated candidates that do match the filename predicate but do
    not contain a parseable `pid[:token]` owner record remain in place and are
    not deleted speculatively

- `REQ-CORE-MAILBOX-LOCK-009` Read-only filesystem failures on the mailbox-lock
  path must surface as a dedicated non-contention diagnostic.

  Required behavior:
  - ATM must classify read-only filesystem errors by raw OS error code rather
    than treating them as generic permission failures
  - the required platform mappings are:
    - Linux: `EROFS` (`30`)
    - macOS: `EROFS` (`30`)
    - Windows: `ERROR_WRITE_PROTECT` (`19`)
  - the same classification helper must be used for lock-path open/create,
    owner-record truncate/write, and sentinel removal so retry behavior and
    operator guidance stay consistent
  - read-only filesystem errors must not participate in the lock-contention
    retry loop and must not be retried by sentinel-removal backoff logic
  - on every lock-acquisition retry iteration, read-only-filesystem
    classification must run before any timeout-budget decision; a classified
    `EROFS` / `ERROR_WRITE_PROTECT` failure must never fall through to
    `MailboxLockTimeout`
  - mutation-path failures caused by a read-only filesystem must return
    `MailboxLockReadOnlyFilesystem`
    / `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM`, not `MailboxLockFailed` or
    `MailboxLockTimeout`
  - the structured error message and recovery guidance must include the lock
    path plus the specific attempted operation (`open`, `write owner record`,
    or `remove stale sentinel`) so operators can distinguish remount/media
    failures from ACL or contention issues
  - other non-contention lock-path filesystem failures, including `ENOSPC`,
    `EMFILE`, and `ESTALE`, remain `MailboxLockFailed` and are not retried
  - best-effort drop-time cleanup remains warn-only because the command has
    already completed, but public sweep or acquisition paths must surface the
    read-only diagnosis instead of silently suppressing it

  Acceptance Criteria:
  - `ATM_TEST_FORCE_LOCK_READONLY_FS=open` injects a synthetic platform-correct
    read-only-filesystem error into the lock open/create path only; owner-record
    write and sentinel-removal paths continue to run normally
  - `ATM_TEST_FORCE_LOCK_READONLY_FS=write_owner` injects a synthetic
    read-only-filesystem error into the owner-record truncate/write path only
  - `ATM_TEST_FORCE_LOCK_READONLY_FS=remove` injects a synthetic
    read-only-filesystem error into the stale-sentinel removal path only
  - when the seam is unset or set to any other value, no synthetic read-only
    filesystem failure is injected
  - read-only failures injected through any of the three seam values surface as
    `MailboxLockReadOnlyFilesystem`
    / `ATM_MAILBOX_LOCK_READ_ONLY_FILESYSTEM`, never as `MailboxLockTimeout`

### 21.2 Shared Mutable File Atomicity

- `REQ-CORE-PERSIST-ATOMIC-001` Every shared mutable ATM-owned structured state
  file must be persisted atomically.

  Scope:
  - live inbox files under `.claude/teams/<team>/inboxes/*.json`
  - team `config.json`
  - ATM-owned task-bucket JSON/state files written during backup/restore flows
  - `.highwatermark` and any equivalent ATM-owned monotonic task-state file
  - send-alert / restore-progress / similar ATM-owned persisted coordination
    state when that state is shared across processes or operators
  - any future ATM-owned JSON or JSONL file that can be rewritten by more than
    one ATM process, agent, or operator workflow

  Required behavior:
  - live-file replacement must use a temp-file + fsync + rename pattern or an
    equivalent same-filesystem atomic-replacement mechanism
  - for files replaced via rename, the helper must fsync the parent directory
    after the rename whenever the platform allows directory-sync semantics, so
    successful return means both file contents and name publication are durably
    committed as far as the host platform can provide
  - no live shared structured file may be truncated and rewritten in place
  - mailbox locking does not replace atomic persistence; both are required for
    mailbox files
  - temp-file + rename atomicity alone is not a source-unchanged compare-and-swap
    against non-cooperating writers, so ATM must not claim mailbox rewrite
    safety for concurrent Claude Code appends

- `REQ-CORE-PERSIST-ATOMIC-001A` Shared mutable file commits must use one of
  the documented mutation classes and the shared commit protocol.

  Required behavior:
  - `read_only` paths must not acquire mailbox/file locks
  - `read_possible_write` paths may do an initial unlocked read, but any actual
    commit must prove source freshness before replacing the live file
  - `read_modify_write` paths must also prove source freshness before replacing
    the live file
  - acceptable freshness proofs are limited to:
    - compare-and-swap against the exact earlier snapshot, or
    - lock, reread current state, recompute, and then commit
  - a stale-snapshot rename after late lock acquisition is forbidden even if
    the rename itself is atomic

  Mailbox state is durable SQLite state; send, read, ack, clear, and
  missing-config notices persist it through the retained mailbox runtime.

- `REQ-CORE-PERSIST-ATOMIC-001B` Every shared mutable file family must have one
  documented write path and one owning helper boundary.

  Required behavior:
  - mailbox file replacement must go through the mailbox atomic helper family
  - shared generic state replacement must go through the shared persistence
    helper family
  - new live structured files must not introduce bespoke `fs::write`,
    truncate-and-rewrite, or ad hoc temp-file logic at individual call sites
  - if a file family needs special preconditions such as lock ordering or
    freshness validation, those preconditions must be enforced at the shared
    helper boundary or a single owner-layer wrapper around it
  - the current owner-layer set is:
    - mailbox compatibility surface:
      `mailbox::store::observe_source_files(...)` for lock-free snapshots,
      `mailbox::store::with_locked_source_files(...)` for shared read/ack/clear
      lock+reload orchestration, and `mailbox::store::commit_mailbox_state(...)`
      / `mailbox::store::commit_source_files(...)` as the persistence leaf
    - mailbox state:
      the retained SQLite mailbox runtime (`persist_message_record(...)` and
      `persist_message_state(...)`); no filesystem workflow sidecar exists
    - seen-state watermark:
      `read::seen_state::save_seen_watermark(...)`
    - send-alert state:
      `send::alert_state::{register_missing_team_config_alert(...),
      clear_missing_team_config_alert(...), save(...), acquire_lock(...)}`
    - team config:
      `team_admin::write_team_config(...)`
    - task bucket and `.highwatermark`:
      `team_admin::restore::restore_task_state_from_backup(...)`
    - restore marker and restore staging:
      `team_admin::restore::write_restore_marker(...)`,
      `team_admin::restore::clear_restore_marker(...)`,
      `team_admin::restore::prepare_restore_workspace(...)`, and
      `team_admin::restore::cleanup_restore_workspace(...)`
  - command-layer code must not add a filesystem workflow-state mirror; SQLite
    remains the sole mailbox-state authority.

- `REQ-CORE-PERSIST-ATOMIC-001C` ATM must not claim rewrite safety for
  non-cooperating external writers.

  Required behavior:
  - if a live file can be concurrently changed by a writer outside ATM’s lock
    protocol, ATM must document whether that file is:
    - read-only from ATM’s perspective, or
    - a legacy compatibility surface with known overwrite risk, or
    - protected by real freshness validation/CAS
  - for Claude-owned inbox files, advisory lock correctness applies only to
    concurrent ATM writers
  - ATM-local workflow state that requires stronger guarantees must move to an
    ATM-owned source-of-truth path rather than relying on full-file rewrite of
    the Claude-owned inbox surface

- `REQ-CORE-PERSIST-ATOMIC-002` Phase M must treat atomic persistence as a
  cross-cutting invariant, not a mailbox-only or restore-only rule.

  Required behavior:
  - when Phase M touches a shared mutable structured file path, the
    implementation must either route that path through an existing atomic write
    helper or add one before modifying the file
  - new shared mutable JSON/JSONL/state files introduced during Phase M must
    adopt the same atomic persistence contract immediately rather than deferring
    to a follow-on cleanup sprint

- `REQ-CORE-PERSIST-ATOMIC-003` Atomic persistence helpers must be centralized
  and reused instead of duplicated ad hoc at call sites.

  Required behavior:
  - `atm-core` must own the shared atomic persistence primitive used by mailbox,
    config, task-bucket, highwatermark, and shared coordination writers
  - mailbox writes continue using the mailbox atomic helper
  - team-config writes continue using `write_team_config(...)`
  - task-bucket / highwatermark / shared state writes added or touched by Phase M
    must use a documented helper with the same temp-file + rename semantics
  - the Phase M audit must grep for direct `fs::write`, `File::create`, or
    equivalent in-place rewrites of live shared mutable structured files and
    either remove them or document why the path is not in scope

### 21.2.1 Shared Commit And Freshness Validation

The required shared commit protocol is:

1. classify the operation as `read_only`, `read_possible_write`, or
   `read_modify_write`
2. perform any unlocked observational read allowed by that class
3. compute whether a write is necessary
4. if no write is needed, return without locking
5. if a write is needed, enter the owning write path for that file family
6. prove source freshness by CAS or by lock + reread + recompute
7. write the temp file, fsync, rename, and perform any required directory sync

The intentionally forbidden shape is:

- read old snapshot
- compute mutation from old snapshot
- acquire late lock
- rename blindly over a newer live file

### 21.2.2 Locking Failure-Path Test Contract

- `REQ-CORE-MAILBOX-TEST-001` Phase M follow-up coverage must include
  deterministic failure-path locking tests in addition to success-path
  no-deadlock tests.

  Required behavior:
  - add bounded tests for lock contention timeout on the mutation commands that
    use mailbox locking; for the follow-up sprint the explicit command coverage
    list is `send` for contention timeout, `clear` for fail-closed discovery,
    and `send` for non-contention lock-error classification
  - add deterministic coverage for fail-closed source discovery when an origin
    inbox directory entry cannot be enumerated successfully
  - add deterministic coverage for non-contention lock-path failures so they do
    not regress into `MailboxLockTimeout`

- `REQ-CORE-MAILBOX-TEST-002` Locking tests must use bounded, non-flaky
  construction that cannot hang indefinitely.

  Required behavior:
  - use explicit timeout-based synchronization (`recv_timeout`,
    `wait_timeout`, elapsed-time assertions with bounded slack) rather than
    open-ended thread joins or sleeps waiting for success
  - tests for directory-entry enumeration failure must use a deterministic seam
    or injected enumerator/fault source rather than permission tricks, racing
    deletes, or environment-sensitive filesystem behavior
  - tests for non-contention lock errors must use a deterministic seam or
    injectable failure source rather than depending on platform-specific errno
    behavior
  - tests that intentionally hold a lock must guarantee teardown via scoped
    guards/channels even when the assertion path fails
  - crash-durability helper tests should verify sequencing and error propagation
    through deterministic seams; they must not rely on real crash simulation
  - forbidden test patterns:
    - open-ended polling waiting for "eventual" success
    - indefinite `join()` or blocking wait with no timeout
    - sleeps used as the primary correctness mechanism
    - race-dependent stress loops expected to pass only "most of the time"

### 21.3 Restore Transaction Atomicity

- `REQ-CORE-RESTORE-ATOMIC-001` `teams restore` must write `config.json` as
  the last mutation step, only after all other restore mutations succeed.

  Rationale: ARCH-CR-002 — `team_admin.rs:372-400` copies inboxes, restores
  tasks, recomputes highwatermark, then writes config. If the process dies
  between inbox copy and config write, the team has partially restored inbox
  files that do not match the config roster.

  Required behavior:
  - restore planning and backup validation happen before the marker is written
  - config.json is written last, after all inbox copies and task restores succeed
  - a `.restore-in-progress` marker file is written to the team directory before
    mutation begins and removed after config is successfully fsynced
  - the config-last step must continue using the existing `write_team_config(...)`
    atomic temp-file + rename pattern instead of introducing a second config
    persistence path
  - on next `atm teams restore`, if a `.restore-in-progress` marker exists, warn
    the operator and recommend re-running the restore
  - `atm doctor` must check for stale `.restore-in-progress` markers and report
    them as findings with recovery guidance

- `REQ-CORE-RESTORE-ATOMIC-002` Restored inbox files must be staged before
  being placed in the live inbox directory.

  Required behavior:
  - inbox files from the backup must first be copied to `.restore-staging/inboxes/`
  - after all staging copies succeed, move staged files to the live inboxes
    directory using `fs::rename` where possible
  - on staging or move failure, clean up the staging directory and fail without
    writing config
  - if stale staging already exists at restore start, the command must either
    clean it first or fail with a recovery message; it must never merge old and
    new staging contents implicitly

- `REQ-CORE-RESTORE-ATOMIC-003` Stale restore-progress markers must have a fixed
  diagnostics contract.

  Required behavior:
  - `atm doctor` must report stale `.restore-in-progress` markers as warnings
  - the finding must not become a blocking error by default
  - the finding must include recovery guidance telling the operator to rerun
    `atm teams restore` or remove the marker after manual verification

### 21.4 Error Display And Diagnostics

- `REQ-CORE-ERROR-DISPLAY-001` `AtmError::Display` must remain concise and
  must not emit multi-KB backtrace output.

  Required behavior:
  - `Display` renders the human-readable message and recovery text only
  - captured backtraces remain available via Debug output and a dedicated
    accessor on `AtmError`

- `REQ-CORE-ERROR-DOC-001` Every public function returning `AtmResult` or
  `Result<_, AtmError>` in the explicit Phase M audit inventory must have a
  `# Errors` documentation section.

  Required behavior:
  - the Phase M audit inventory must explicitly include:
    - `mailbox/mod.rs`
    - `mailbox/lock.rs`
    - `read/mod.rs`
    - `ack/mod.rs`
    - `clear/mod.rs`
    - `team_admin.rs`
    - `doctor/mod.rs`
    - `error.rs`
    - `config/mod.rs`
    - `home.rs`
    - `send/mod.rs`
    - `send/input.rs`
    - `send/file_policy.rs`
    - `identity/mod.rs` if the consolidation lands there
    - any new public atomic/state helper introduced by Phase M
  - each `# Errors` section must list the `AtmErrorCode` variants the function
    can return
  - the implementation must audit the current public API surface instead of
    relying on a stale hard-coded function count

- `REQ-CORE-ERROR-RECOVERY-001` Every `AtmError` construction site in the
  explicit Phase M audit inventory that represents an operator-actionable
  failure must use `.with_recovery()`.

  Required behavior:
  - Phase M must perform a grep-driven audit of remaining bare
    `AtmError::new(...)`, `AtmError::mailbox_*`, `AtmError::file_policy(...)`,
    and similar operator-actionable construction sites in the explicit Phase M
    audit inventory
  - the audit must explicitly include bare operator-actionable sites in:
    - `mailbox/mod.rs`
    - `mailbox/lock.rs`
    - `read/mod.rs`
    - `ack/mod.rs`
    - `clear/mod.rs`
    - `team_admin.rs`
    - `doctor/mod.rs`
    - `config/mod.rs`
    - `home.rs`
    - `address.rs`
    - `send/mod.rs`
    - `send/input.rs`
    - `send/file_policy.rs`
    - `identity/mod.rs` if new operator-facing errors are introduced there
    - any new M.1/M.2 helper that constructs `AtmError`
  - permission, timeout, missing-file, malformed-input, lock-contention, and
    operator-remediable configuration failures are always considered
    operator-actionable for this audit
  - sites already covered by L.7/L.8 recovery work do not need duplicate edits
  - internal invariant violations do not require recovery guidance

### 21.5 Code Consolidation And Documentation

- `REQ-CORE-IDENTITY-CONSOLIDATE-001` The duplicated `resolve_actor_identity`
  function must be consolidated into a single shared implementation.

  Required behavior:
  - the identical helper currently present in `ack/mod.rs`, `clear/mod.rs`, and
    `read/mod.rs` must be moved to `identity/mod.rs` as `pub(crate)`

- `REQ-CORE-CONFIG-DOC-001` The deprecated `[atm].identity` config key and
  legacy top-level `identity` key must be documented in a `# Deprecated`
  section in the config module documentation.

  Required behavior:
  - migration guidance: use `ATM_IDENTITY` environment variable instead
  - reference `ATM_WARNING_IDENTITY_DRIFT` error code

- `REQ-CORE-PANIC-DOC-001` The panic path in `normalize_json_number` must be
  eliminated and documented.

  Required behavior:
  - `normalize_json_number(...)` must return the raw input string on exponent
    parse failure or unsupported exponent range instead of panicking
  - a library function must not panic on potentially untrusted input

## 22. Current SQLite Mail SSOT, Runtime Boundaries, And Lock Elimination

The current SQLite/daemon architecture supersedes the mailbox-lock line as the target architecture for ATM
mail correctness. The `REQ-CORE-MAILBOX-LOCK-*` requirements remain
transitional compatibility constraints only for the interim file-based line.
The release-complete target is elimination of mailbox-lock dependence from ATM
mail correctness.

### 22.1 SQLite Mail And Roster Ownership

**Phase BY exception (ADR-071).** The nullable roster column
`harness_session_json` stores only an App session's `{harness, session_id}`
binding. The runtime owns live session, socket, process and liveness data. A
registered harness pid may be used for direct-delivery liveness; the separate
CLI ancestry observation is diagnostic only. Neither `ActivityObservation`
nor `observed_pid` grants admission or controls routing or liveness. The typed
`unregistered_session_id` is send admission data, not telemetry.

#### Task storage

`TaskStore` is the sealed, backend-neutral task-ledger capability. SQLite owns
the `tasks` and append-only `task_events` tables; `MessageWriteOrigin`
distinguishes local task-bearing messages from peer receipts so only local
writer admission and `atm task` commands apply task transitions.

Task ledger shape (Phase BA):
1. `tasks` MUST have `PRIMARY KEY (team, task_id)`.
2. `tasks` MUST carry a unique index on `(team, assignee)` restricted to
   `state = 'active'`.
3. `tasks` MUST carry a queue `position` column separate from `assigned_at`;
   `assigned_at` records the current assignment and is reset by reassign/reopen,
   never by move.
4. Close MUST record a typed outcome (`completed | refused | cancelled`).
   `reassigned` and `reopened` are same-id event kinds produced by `assign`.
5. `tasks` and `task_events` rows MUST NOT be deleted; a task id that ever
   existed MUST always resolve.

- `REQ-CORE-RUNTIME-001` ATM mail and team roster state must move to SQLite as
  the authoritative source of truth.

  Required behavior:
  - SQLite is the durable source of truth for:
    - message records
    - read/unread state
    - ack-required / acknowledged state
    - clear/delete/message state
    - task linkage and task metadata
    - team roster
  - Claude-owned inbox JSONL files are compatibility ingress/export surfaces,
    not ATM's authoritative durable mail store
  - `config.json` becomes a roster-ingress source, not the durable roster truth

- `REQ-CORE-STORE-001` The SQLite store must use one documented schema
  contract with stable keys, constraints, and indexes.

  Required behavior:
  - the authoritative schema must define at least:
    - `messages`
    - one unified mutable message-state surface
    - one canonical roster/member surface
    - `inbox_ingest`
  - `message_key` is the canonical ATM durable message identity
  - `message_key` format must be deterministic and typed by source family:
    - `atm:<ulid>` for ATM-authored durable rows
    - `ext:<fingerprint>` for imported external rows without ATM ids
  - schema constraints must forbid duplicate authoritative identities
  - schema changes are contract changes and require explicit user approval plus
    synchronized requirements, architecture, and boundary doc updates before
    implementation is accepted
  - the schema must document the required lookup indexes for message lookup,
    task lookup, visibility projection, and ingest dedupe

- `REQ-CORE-STORE-002` The SQLite store must enforce WAL and explicit
  transaction policy.

  Required behavior:
  - `journal_mode = WAL`
  - `foreign_keys = ON`
  - mutating ATM command flows must use explicit transactions
  - no production mutating path may rely on implicit per-statement autocommit
    as the normal correctness model

- `REQ-CORE-STORE-003` All database access must use the backend-neutral
  storage-trait contract.

  Required behavior:
  - only `atm-storage-rusqlite` may import `rusqlite`, own schema/SQL, or
    expose concrete SQLite behavior
  - daemon, core, CLI, graft, and transport code must hold storage traits only
  - `atm-runtime` may assemble selected backend trait objects but must not
    expose SQLite types or introduce a daemon-specific persistence trait
  - new backend selection occurs at composition without changing daemon,
    transport, CLI, or graft source
  - replay/outbox/finalizer traits created solely for daemon transport state are
    forbidden

- `REQ-CORE-INGEST-001` Inbox/config ingest must use one owned contract for
  replay, backpressure, and degradation.

  Required behavior:
- ingest must be idempotent
- historical Claude inbox ingest tooling must accept the prior legal inbox
  container shape: one top-level JSON array document for each shared `.json`
  inbox file
- parseable external rows must not be silently dropped
- malformed external rows must emit structured diagnostics rather than panic
- on the earlier compatibility line, legal Claude JSON-array inbox files stayed
  on the normal supported ingest path; repair/rebuild was reserved for
  malformed or unsupported mailbox state
- backlog/slow-ingest conditions must surface through structured diagnostics
  or health findings rather than dropping records silently
- roster/config ingest must apply one deterministic last-write-wins policy
  for replacing roster truth in SQLite

- `REQ-CORE-RUNTIME-003` Crash recovery preserves committed local mailbox
  state. The daemon must not maintain a replay store, remote outbox, or retry
  state.

- `REQ-CORE-RUNTIME-002` Each durable roster member must have exactly one
  canonical live agent state, owned by the runtime's ephemeral master-roster
  record and never by SQLite.

  Required behavior:
  - live status is runtime-owned state layered on the matching master-roster
    member in the write-through RAM roster mirror
  - SQLite stores canonical roster membership and optional routing metadata,
    but not lifecycle state, state revision, observation timestamps, current
    process `pid`, or session id, except the App session binding in ADR-071
  - the ephemeral record contains one `RuntimeMemberState`; latest observation source,
    typed observation availability, `last_observation_attempt_at`,
    `last_observed_at`, `state_changed_at`, pid, session, and a monotonically
    increasing `RosterStateRevision` are metadata for that one state, not
    parallel state authorities
  - daemon memory owns the registered harness pid and session; direct delivery
    may use the harness pid for liveness under ADR-071. The separate CLI
    ancestry observation is diagnostic only.
  - daemon runtime state includes `last_active_at` for each known active
    member entry
  - the shared protocol must expose typed heartbeat request/response DTOs for
    runtime state updates and observational pid continuity
  - the hook supplies its parent through hidden `--ancestry-from`; heartbeat
    carries the first `claude`, `claude.exe` or `codex` ancestor as optional
    `observed_pid`. Absence is not an error. Members and doctor compare it
    with the registered harness pid as confirmed, unconfirmed or mismatch;
    process inspection uses `ProcessProbe`, and unknown presence is not death.
  - SQLite must not own live `last_active_at`; it remains daemon-memory-only
    runtime state
  - durable roster fields and ephemeral live fields share one logical member
    record while retaining distinct persistence domains
  - roster removal atomically removes its ephemeral state; re-addition starts
    at `Unknown` with a new revision sequence
  - all live-state readers, including nudge scheduling, runtime health,
    doctor, `teams`, and `members`, read this record or a scoped projection of
    it; a second global member-state map is forbidden
  - `pid` is transient runtime state rather than durable roster truth and must
    not be persisted in SQLite

> **Phase AJ implemented contract.** The following clauses are reconciled with
> the merged AJ.1–AJ.8 source and named tests in ADR-045's evidence table.

- `REQ-CORE-RUNTIME-004` Accepted runtime observations converge on the one
  ephemeral master-roster state. Runtime health is a projection, and the
  Section 15.4 nudge invariant is the only workflow policy that may consume
  the canonical state.

  Required behavior:
  - an authenticated local heartbeat POST (including an external hook's
    startup/active, idle, or stop event) and each successful Herdr `agent list`
    poll update the same in-memory member record
  - no other ingress or daemon side effect may synthesize a canonical state
    update; the ADR-071 registration writes harness identity, not
    `RuntimeMemberState`. The pre-cutover `ActivityObservation` field remains
    tolerated as transient compatibility metadata but cannot update this record
  - accepted runtime ingress order, not client-clock ordering, determines the
    current state; every accepted state observation advances the per-member
    `RosterStateRevision` and `last_observed_at`, including same-state evidence,
    while `state_changed_at` changes only on a lifecycle edge
  - each defined session/pid value retains source and timestamp metadata;
    absent metadata is a no-op and cannot overwrite prior defined metadata; a
    trusted changed pid/session becomes the current metadata and is retained as
    diagnostic evidence only
  - every actual pid/session mutation, including initial set, emits one
    structured info audit event with prior/new value, member, source, and time;
    no-op input emits no mutation event
  - the existing heartbeat `pid_changed` response field remains additive
    observation metadata: it is true only when a prior defined pid is replaced
    by a different defined pid; initial pid observation is audited but is not a
    replacement
  - heartbeat updates may not clear a defined session; a successful Herdr poll
    maps working → `Active`, idle/done → `Idle`, blocked
    → `Blocked`, and an unknown or absent member in the poll's covered roster
    scope → `Unknown`
  - a failed or incomplete Herdr poll is not a state observation: it preserves
    the prior state and revision, marks observation availability unavailable
    with an attempt timestamp, records a structured refresh diagnostic, and
    triggers no nudge
  - a successful Herdr result is applied as one scoped batch so readers cannot
    observe a half-updated poll and the runtime does not clone the roster once
    per member
  - state ingress for a member absent from the current master roster must not
    auto-create membership; it returns or records existing
    `ATM_MEMBER_NOT_FOUND` without panic or state mutation
  - `Unknown` means no trustworthy state observation; `Offline` means an
    explicit heartbeat session-end observation. They are distinct values and
    must not be substituted for one another
  - heartbeat activity transitions to `Active`, `Idle`, or `Offline` only from
    its explicit activity value
  - each cache member carries `state_changed_at`; it changes only on a real
    lifecycle-state transition and is shown only for defined non-default state;
    human roster output renders its relative age while structured output keeps
    the absolute timestamp; repeated same-state evidence never resets it
  - external hook heartbeat mapping is startup/active → `ActiveToolUse`/`Active`,
    idle → `Idle`, and stop → `SessionEnded`/`Offline`; ATM consumes, but does
    not install or emit, those hooks
  - telemetry identity change and malformed/suppressed observation are retained
    anomalies, not roster lifecycle state. They must not reject ingress, emit
    `IdentityConflict`, degrade readiness, alter cache eviction, or alter
    routing, notification, or delivery behavior. A future doctor phase may
    diagnose them. The separate ADR-071 session identity ownership checks may
    reject a conflicting explicit caller.
  - local read/write request DTOs carry one optional `ActivityObservation`
    (team, member, optional session/pid) for pre-cutover compatibility; it is
    never canonical state ingress, and remote HTTPS ingress clears it before
    shared dispatch
  - `ActivityObservation` and the CLI ancestry `observed_pid` must not drive
    routing, notification, retry, admission, delivery or liveness; the named
    ADR-071 harness-identity and unregistered-send exceptions use distinct data
  - the sole state-policy exception is the Section 15.4 nudge invariant: the
    nudge path MUST consume the exact canonical `RuntimeMemberState` and MUST
    NOT consume `PickerMemberStatus`, a `RuntimeHealth` projection, raw Herdr
    output, or heartbeat DTOs; `Idle` with an open task MUST be nudged
    (rate-limited), `Active` MUST never be nudged or diverted, and `Blocked`
    or `Offline` MUST escalate once with zero nudges
  - Herdr polling and heartbeat handlers update state only; neither ingress
    may inspect queues/tasks or emit a nudge directly
  - any further exception requires an explicit requirement, ADR, boundary
    record, and test; telemetry never enters SQLite, durable roster state, mail
    rows, or message payloads
  - roster-view commands display exact state plus availability/freshness from
    the canonical record and may also show state age, defined pid, and shortened
    session identifier; JSON preserves raw values. Human output may omit only
    default `Unknown`/`Unobserved` with no session/pid, and must not collapse a
    missing/unavailable projection into `Dead`

### 22.2 Singleton Daemon Runtime

- `REQ-CORE-DAEMON-001` ATM must run exactly one daemon per OS account per host in the
  current architecture runtime. (Rand, 2026-09-08.) A container is its own host for this
  requirement. (Rand, 2026-09-08.)

  Required behavior:
  - it must be impossible for two active ATM daemons for one OS account to run
    on one host at the same time (Rand, 2026-09-08.)
  - daemon startup must fail deterministically when a live daemon already owns
    the same OS-account runtime (Rand, 2026-09-08.)
  - stale daemon ownership artifacts may be cleaned up only when they are
    proven stale
  - stale cleanup must never allow two live daemons for the same OS account
    (Rand, 2026-09-08.)

- `REQ-CORE-DAEMON-002` The daemon must be a thin runtime wrapper rather than a
  unique business-logic layer.

  Required behavior:
  - daemon responsibility is limited to runtime orchestration such as:
    - transport listeners
    - route selection
    - live-status cache
    - direct post-send emission routing when persistence succeeds
  - the daemon must not become the only place where ATM mail semantics are
    implemented

- `REQ-CORE-DAEMON-003` Production ATM commands must connect to the daemon and
  auto-start it when absent.

  Required behavior:
  - production CLI/runtime calls first attempt to connect to an already-running
    daemon
  - if the daemon is absent, the production CLI/runtime path auto-starts it
    and retries once
  - if the daemon remains unavailable after auto-start, ATM must fail with a
    clear recovery message rather than silently falling back to direct SQLite
    or inbox-file access
  - in-process test harnesses may bypass the daemon only inside explicit test
    wiring, not in the production path

  Satisfies:
  - `REQ-P-RUNTIME-001`

- `REQ-CORE-DAEMON-004` The daemon must implement one documented graceful
  shutdown and runtime-control contract.

  Required behavior:
  - each supported host platform must expose one typed graceful-shutdown
    control path before listeners begin accepting
  - each supported host platform must expose one typed bounded reload/rescan
    control path without releasing singleton ownership
  - Unix may satisfy this through `SIGINT` / `SIGTERM` / `SIGHUP`
  - Windows may satisfy this through console or service-control equivalents
  - graceful shutdown must stop accepts, drain inflight work, checkpoint WAL,
    and release singleton ownership in order
  - Phase R transport remains one request per accepted connection, so the
    documented `32` per-connection inflight ceiling is satisfied by structure
    until framed multiplexing is introduced

### 22.2.1 Phase S Daemon Parity Traceability

- `REQ-DAEMON-PLATFORM-001` is the `atm-daemon` crate traceability record for
  the same-host daemon parity requirement carried by:
  - `REQ-P-PLATFORM-001`
  - `REQ-P-PLATFORM-002`
  - the same-host daemon portions of `REQ-CORE-DAEMON-003`
  - the same-host daemon portions of `REQ-CORE-DAEMON-004`
- `REQ-DAEMON-PLATFORM-002` is the `atm-daemon` crate traceability record for
  constraining operating-system differences behind daemon-owned portability
  boundaries for:
  - `REQ-P-PLATFORM-002`
  - `REQ-CORE-BOUNDARY-001`

### 22.3 Strict I/O Ownership Boundaries

- `REQ-CORE-BOUNDARY-001` Every subsystem must be behind a strict trait
  boundary for all external I/O.

  Required behavior:
  - only the owning store subsystem may touch SQLite
  - only the owning config-ingress subsystem may parse team `config.json`
  - only the owning transport subsystem may touch sockets
  - only the owning post-send/advisory subsystem may talk to agent processes
  - no business logic may live in I/O adapter code
  - no "just this one call site" bypasses are allowed
  - I/O-owning boundary traits are sealed by default; opening a boundary for
    external implementation requires explicit architectural approval
  - concrete I/O adapter types and constructors remain private unless a
    documented boundary contract requires wider visibility
  - violation of any ownership rule above is a direct QA failure for the Phase
    Q implementation line

### 22.3.1 Structured Error Boundaries

- `REQ-CORE-BOUNDARY-002` Production runtime code must model fallible runtime
  behavior with discriminated error unions and explicit `Result` propagation.

  Required behavior:
  - fallible production paths must prefer typed error enums/unions over panic,
    `unwrap`, or `expect`
  - compile-time-visible error types must remain the primary enforcement
    mechanism for runtime failure handling
  - panic is reserved for invariant corruption or explicitly unreachable code
    paths, not routine I/O, parse, transport, or store failures
  - CLI, daemon, and core service layers must preserve structured error
    identity when translating between boundaries
  - the `AtmErrorCode` registry must not use wildcard or catch-all variants in
    place of specific codes
  - every public `AtmErrorCode` must document one recoverability class
  - the `AtmErrorCode` registry is centralized and read-only from the
    perspective of feature/service code; subsystems consume codes from the
    registry and do not mint local alternatives
  - violation of these structured-error rules is a direct QA failure for the
    current SQLite/daemon implementation line

### 22.4 Transport And Routing Model

> **AK.6 status:** REQ-CORE-TRANSPORT-002, -002A, -002B, -002B1, -002C,
> -002D, -003, -003B, -004, and -005A retain their historical requirement
> records for traceability, but their transport-specific TLS, authority, and
> outcome status is superseded by ADR-047. Alias/configuration semantics remain
> AK.3-owned, direct-delivery semantics remain AK.4-owned, and resend-cache
> semantics remain AK.5-owned.

- `REQ-CORE-TRANSPORT-001` Phase AI must replace the local frame protocol with
  one HTTP daemon API with local and peer production ingress classes plus one
  test adapter.

  Required behavior:
  - Unix same-host clients use HTTP over UDS through the shared
    `atm-daemon-client` facade and may use HTTP over loopback TCP; consumers
    such as `atm-graft` must not take a direct `interprocess` dependency.
    Windows same-host clients use HTTP over loopback TCP only
  - normal remote peers use HTTPS over TCP; the explicit daemon-only
    `plaintext-test` smoke profile is governed by
    `REQ-CORE-TRANSPORT-002B1` and cannot create a second HTTP route
  - all production adapters call one HTTP router and the same application handlers
  - the stable initial resources are `/v1/atm/messages`,
    `/v1/atm/message/{message-id}`, `/v1/atm/message/{message-id}/read`, and
    `/v1/atm/doctor`; their typed route-specific schemas and methods are the
    versioned OpenAPI contract
  - the test adapter exercises the same router/handler contract without a live
    socket
  - HTTP adapters perform decode, authentication, and response translation
  only; they must not perform SQLite mutation, acknowledgement mutation,
  recipient routing, or post-send emission
  - Windows loopback TCP binds only a loopback address and requires a daemon
    created owner-readable endpoint record plus a 32-byte base64url local
    capability; Unix UDS uses owner-only endpoint permissions
  - ingress authentication creates `AuthenticatedIngress::Local` only after
    the local capability or UDS ownership check, and
    `AuthenticatedIngress::Peer` only after mTLS plus allowlist verification;
    adapters must not infer local/peer status from socket family or address
  - Unix/Windows parity requires equivalent local HTTP request/response tests:
    UDS plus loopback TCP on Unix and loopback TCP on Windows
  - Unix clients select UDS by default. `ATM_LOCAL_TRANSPORT=tcp` is the
    explicit, observable loopback-TCP parity/diagnostic mode; an unavailable
    UDS endpoint must fail rather than silently falling back to TCP

- `REQ-CORE-TRANSPORT-001B` Request routing must live behind one explicit HTTP
  router and injectable typed application handlers.

  Required behavior:
  - transport adapters hand authenticated HTTP requests to the router
  - the router owns route selection only
  - concrete request-family behavior lives in injectable handlers behind the
    dispatcher
  - adding a route must not duplicate an existing handler or require adapter
    logic beyond decode + dispatch
  - any violation of this dispatcher/handler rule is a direct QA failure for
    the current SQLite/daemon implementation line

- `REQ-CORE-TRANSPORT-001A` is historical only.

  Phase AD retires filesystem watch/reconcile from the accepted runtime.
  New transport or daemon work must not preserve or expand that retired
  subsystem.
  - on the earlier compatibility line, the daemon implementation could use a
    bounded polling watch registry instead of OS-native filesystem
    subscriptions, and the watch lifecycle remained daemon-owned and long-lived
    rather than one-shot helper calls
  - historical reconcile triggering supported debounce/coalesce so repeated
    identical requests did not fan out into duplicate import work
  - `R.17` had completed this lane as a daemon-owned polling watch registry, an
    ordered debounce/coalesce reconcile worker, and a queued notifier runtime;
    those lanes started and stopped only through the daemon composition root
  - the historical notifier lane used a bounded queue of `64` events and failed
    closed with typed backpressure instead of silently buffering unbounded
    plugin traffic

- `REQ-CORE-TRANSPORT-002` After AI.9, cross-host traffic must be daemon-to-daemon HTTPS
  only.

  Required behavior:
  - native agent/plugin code talks only to the local daemon
  - cross-host delivery happens only between daemons
  - agent/member names and team names are path-segment-like identifiers, not
    free-form labels
  - the only allowed characters in agent/member names and team names are ASCII
    letters, ASCII digits, `-`, and `_`
  - agent/member names and team names must reject:
    - path delimiters: `/` and `\`
    - traversal forms: `.` and `..`
    - reserved address delimiters: `.` and `:`
    - whitespace
    - wildcard or pattern characters that could be interpreted by current or
      future parsers, including at minimum `*`, `?`, `[` and `]`
  - the canonical remote-send CLI form is
    `atm send <agent>@<team>.<host> ...`; host qualification is part of the
    typed address grammar. Per ADR-040, `agent@host` and `--host <host>` are
    CLI-only same-team aliases that normalize to that exact form before the
    existing request is constructed; they are not a second route
  - because team names cannot contain `.`, the inline form splits at the first
    `.` after `@`; the remainder is the host and may be a DNS name or IP
    address containing additional periods
  - one post-write router invokes the receiver hook after a newly persisted
    inbound write (peer provenance or an empty destination host); it emits no
    second hook for an idempotent duplicate. A host-qualified origin write
    retains only the temporary peer wake-up until Phase AM deletion, including
    `localhost` and the daemon's own advertised or bound IP address
  - local CLI HTTP, host-qualified same-host HTTP, and remote peer HTTP submit
    the same canonical write resource and request schema; TLS/authentication
    is adapter work before that resource, never a second write endpoint,
    persistence path, ACK path, or nudge path
  - every canonical write orders idempotent persistence, optional receiver-side
    acknowledgement mutation, and exactly one post-write router dispatch:
    persist, then emit the steer nudge; queue-kind nudges defer emission
    until harness readiness (ADR-054); neither kind ever precedes
    persistence
  - a destination host is consumed as an origin-side routing selector before
    an authenticated peer request reaches receiver-side routing; source host is
    durable provenance shown by read/nudge/ack projections
  - the canonical local write may persist the sender's immutable outbound
    message record before post-write routing, but it must not create a local
    recipient-inbox row for a remote recipient or any remote-delivery queue
  - when a host-qualified same-host peer receipt encounters that daemon's own
    identical retained origin ULID, storage logs
    `peer_duplicate_write_skipped` with the ULID, both hosts,
    `same_store_peer_receipt=true`, `database_write=skipped`, and
    `delivery=continued`; it skips the second database write without altering origin destination-host
    metadata; the duplicate emits neither a receiver hook nor another peer
    wake-up. A later ACK to that
    retained record derives its host-qualified reply target from the preserved
    origin destination metadata and still creates the ordinary canonical ACK
    write

- `REQ-CORE-TRANSPORT-002A` Cross-host HTTPS listener, local certificate, and
  peer-trust configuration must use durable storage-backed state rather than
  environment variables. SQLite is the initial backend behind that trait.

  Required behavior:
  - the daemon reads enabled bind/advertise interfaces, certificate identity,
    and trusted peers from durable state
  - CLI commands are the sole operator surface for adding, enabling,
    disabling, replacing, removing, and listing those records
  - if no enabled interface rows exist, no cross-host listener binds
  - environment variables must not configure cross-host networking or trust

- `REQ-CORE-TRANSPORT-002D` A peer authority is one durable registered
  hostname, HTTPS port, and pinned certificate fingerprint.

  Required behavior:
  - a canonical hostname target exact-matches one registered authority name;
    its durable HTTPS port selects the endpoint. CLI input may omit the
    terminal `.local` only as specified by `REQ-P-ADDRESS-001`, and must be
    canonicalized before request construction
  - a literal IP target is accepted only when a bounded fresh DNS/mDNS lookup of
    exactly one registered hostname contains that address
  - resolved addresses are not stored in SQLite or another durable alias store
  - zero or multiple matching registered names fail closed before TLS or route
  - reverse DNS is forbidden; an IP-only registration never authorizes a name
  - every registered hostname must be forward-resolvable by the peers that
    use it through ordinary DNS/DDNS or local-network mDNS. A changing VPN,
    Wi-Fi, Ethernet, DHCP, or VPS address is updated by the host's normal
    name-resolution mechanism, never by ATM reverse lookup or a SQLite IP
    alias
  - several account-owned daemons may use the same current host IP only when
    each authority has a distinct `(hostname, port)` endpoint and certificate
    pin; an OS bind collision fails closed and must not select another port
  - trust add, replace, and revoke refresh the one live daemon's verifier
    atomically without starting a second daemon

- `REQ-CORE-TRANSPORT-002E` Outbound peer dialing must resolve the registered
  hostname at connect time, dial only routable addresses in a fixed order
  inside the request budget, and remember a working answer briefly in process
  memory. Dial order, budget, cache, and diagnostics rules are defined by
  ADR-060; this requirement fixes the contract and ADR-060 is the design of
  record. Neither may drift without a superseding ADR.

  Required behavior:
  - the operating-system resolver (DNS, DDNS, or mDNS for `.local` names)
    is the only address source; ATM performs no reverse lookup and stores no
    resolved address durably (`REQ-CORE-TRANSPORT-002D`)
  - an IPv6 answer that is link-local (`fe80::/10`) and carries no interface
    scope is unroutable and is never dialed; IPv4 answers are dialed before
    routable IPv6 answers; no more than four addresses are dialed for one
    connect attempt
  - each address attempt is bounded by an even share of the remaining request
    budget across the addresses still untried, so one unresponsive address can
    never consume the budget a later reachable address needs
  - a process-local address cache keyed by the canonical registered hostname
    holds a working answer for at least five minutes. `rand-m5`,
    `rand-m5.local`, and any ASCII-case variant address one cache entry; the
    `.local` suffix never selects a different code path
  - a valid cache entry is found in well under one millisecond; when the
    cached addresses no longer connect, the name is resolved again and dialed
    again inside the same request budget, so a peer whose address changed
    while moving between wired, Wi-Fi, and VPN networks is reached without an
    error surfacing to the caller. A re-resolution taking milliseconds is
    acceptable; an unreachable peer leaves no cache entry behind
  - timing contract (non-functional): a dial against cached addresses is
    bounded by the smaller of half the remaining budget and 500 ms, so with
    the 3 s server request budget at least about 2 s remains for the fresh
    lookup and dial. That covers an mDNS answer delayed by retransmits after
    a network change (about 2 s worst case); only a resolver that never
    answers, or a peer that is asleep or off the network, produces a
    caller-visible, named failure
  - the dial rules, constants, and cache key normalization are locked by
    ADR-060 and enforced by the `peer-dial-seam` lint: name resolution and
    peer TCP dialing exist only in `peer_dial.rs`, and the locked constants
    may change only together with a superseding ADR
  - the mTLS pooled connector and the `plaintext-test` direct connector
    (`REQ-CORE-TRANSPORT-002B1`) apply the same address ordering; there is no
    wire-security mode that dials an unfiltered answer
  - a connect failure is logged at `warn` with the peer and every attempted
    address and reason, and the caller-visible error names the attempted
    addresses and reasons without exposing message content, tokens, or raw
    configuration (`#904`)

- `REQ-CORE-TRANSPORT-002B` Cross-host inbound authorization must use mTLS and
  a durable deny-by-default exact peer allowlist before routing.

  Required behavior:
  - inbound peers are rejected unless their declared stable host identity,
    configured HTTPS port, and pinned certificate fingerprint match one
    enabled record; the TCP source IP is routing information only
  - wildcard, prefix/suffix, subnet-derived, and regex trust are forbidden
  - rejection happens before router, mailbox, acknowledgement, or roster work
  - doctor output must surface listener, certificate, and trust state without
    exposing private key material

- `REQ-CORE-TRANSPORT-002B1` A daemon may run an explicit, process-local
  plaintext peer-wire profile only for debug/smoke diagnosis.

  Mode ownership and the layered-stream constraint are defined by ADR-047.

  Required behavior:
  - default and every normal release invocation use mTLS plus the exact peer
    allowlist; no TLS, certificate, or allowlist failure may fall back to
    plaintext
  - only `atm-daemon --peer-wire-security plaintext-test` enables plaintext;
    the setting is non-durable, not environment-driven, and a restart without
    that argument restores mTLS
  - plaintext-test uses the same HTTP resource, `WriteRequest`, router,
    persistence, and post-write path as mTLS. It must not introduce a
    plaintext-only message shape, route, nudge, or acknowledgement path
  - plaintext-test does not authenticate or authorize a peer. A declared
    source-host is untrusted smoke provenance only and must not be presented as
    authenticated, used to authorize a recipient, or treated as production
    trust evidence
  - doctor, retained logs, smoke JSON, and XHTML label the active wire-security
    mode. Plaintext-test evidence never satisfies mTLS/allowlist acceptance
    criteria

- `REQ-CORE-TRANSPORT-002C` Same-host proof must use the ordinary remote-host
  contract and must not be implemented as a special loopback-only send mode.

  Required behavior:
  - same-host transport proof uses the same daemon peer listener/send path as
    any other remote host proof
  - `localhost` and the host's own advertised or bound IP address are valid
    ordinary remote-host targets
  - the required same-host transport proof targets the daemon's advertised or
    bound virtual-Ethernet IP over TCP; a `localhost` row is address-grammar
    coverage only and cannot substitute for that proof
  - same-host proof must not require a dedicated wire field, request flag, or
    special-case routing branch outside the normal remote-host classifier
  - successful same-host rows do not by themselves authorize second-host
    release claims

- `REQ-CORE-TRANSPORT-003` Cross-host transport owns no delivery state.

  **AK.2 status:** the worker-specific clauses below are historical. AK.2
  removes the scheduler and every transient peer-work key; AK.4 and AK.5
  replace delivery and optional resend semantics with their own requirements.

  Required behavior:
  - no replay store, outbox, retry queue, deferred receipt, remote
    acknowledgement state, or duplicate-delivery subsystem may exist
  - after local admission, an unavailable peer records the typed asynchronous
    `peer_delivery_unconfirmed` outcome for the attempted immutable write; it
    does not relabel the already-returned local admission response as a
    transport error. A later ordinary canonical attempt reuses that identity
  - duplicate arrival is idempotent at storage by the existing message ULID;
    an identical already-delivered remote duplicate has no side effect, while
    the narrow same-host retained-origin receipt defined by
    `REQ-CORE-TRANSPORT-002` logs its skipped write and continues the ordinary
    inbound recipient nudge without a second database write
  - `REQ-CORE-TRANSPORT-003B` is historical and separately authorized future
    work only; it supplies no scheduler, policy, queue, cursor, configuration,
    or compatibility path to the current implementation

- `REQ-CORE-TRANSPORT-003A` **Historical; superseded by
  `REQ-CORE-TRANSPORT-003B`.** It records the AI.28 ordered-coordinator
  contract and is not an active implementation requirement. Phase AK
  supersedes the remaining worker model.

  Required behavior:
  - durable backend-neutral `PeerSyncPolicy.max_message_age` and
    `max_batch_messages` control the feature; zero age disables it by default
    and the batch cap defaults to 100
  - an operator can enable policy and request a one-shot sync. Automatic work
    is signalled only by a locally persisted host-qualified write or an
    unconfirmed peer delivery; ordinary peer success does not create a probe
    loop or a second scheduler
  - storage queries locally persisted outbound records for the exact peer newer
    than the configured age and returns their original ULID and immutable
    payload through a storage trait
  - every selected record uses the ordinary canonical HTTPS write request; no
    receiver-specific replay path exists
  - no outbox, replay store, retry queue, background monitor, checkpoint,
    cursor, receipt, retry budget, or per-message delivery state is allowed
  - an exact duplicate ULID/payload is a no-op except for the
    same-host-retained-origin receipt defined by `REQ-CORE-TRANSPORT-002`,
    which logs a skipped write and continues its inbound nudge without a
    database write; same ULID with different immutable data returns a typed
    conflict, logs the discrepancy, preserves the original record, and has no
    side effect or panic
  - explicit sync runs one bounded pass through the same per-host coordinator
    as automatic recovery; it introduces no second transport or write route

- `REQ-CORE-TRANSPORT-004` A remote write succeeds only after the remote daemon
  accepts the canonical write request.

  Required behavior:
  - local admission alone is not remote success
  - a failed HTTPS request may leave the already-persisted immutable local
    sender record, but creates no remote recipient row, delivery receipt,
    retry state, or sender-side acknowledgement mutation
  - the receiving daemon validates the recipient against its own local roster
    in the shared write handler; it never reads or preflights the sender host's
    roster. A remote rejection returns the ordinary `AtmError` response and
    leaves receiver mailbox state unchanged
  - acknowledgement is an ordinary canonical write with
    `acknowledges_message_id` populated; its state transition occurs only in
    the receiver's shared write handler
  - the origin-created message ULID and all immutable fields are preserved on
    the receiver; exact already-delivered remote duplicates do not repeat a
    nudge or acknowledgement transition. The same-host retained-origin
    receipt is the narrow exception defined by `REQ-CORE-TRANSPORT-002`: it
    logs the skipped database write and continues the inbound nudge without a
    second record or peer re-delivery. A conflicting payload for the same ULID
    is a typed error

- `REQ-CORE-TRANSPORT-005` The daemon runtime must use concrete timeout and
  capacity limits for transport/store/health operations.

  **AK.2 status:** the peer-worker deadline, job-cap, DNS, and custom-HTTPS
  listener clauses below are historical worker-model evidence, not current
  implementation requirements.

  Required behavior:
  - every local admission request has one absolute `RequestDeadline`; local
    HTTP, router, dispatcher, validation, SQLite transaction, post-commit
    signal, and response consume only its remaining budget
  - after the admission response, a peer worker has one separate absolute
    `PEER_DELIVERY_WORKER_DEADLINE = 10s` for its full DNS/connect/TLS/request/
    response attempt. Neither admission nor worker code may create nested or
    extended per-leg deadlines
  - SQLite `busy_timeout`: `5000ms`
  - ingest batch processing slice: `2s`
  - doctor health query deadline: `3s`
  - max concurrent accepts: `64`
  - max per-connection inflight requests: `32`
  - ingest queue depth: `1024`
  - post-commit work queue depth: `256`; global active peer jobs: `64`; active
    peer jobs per host: `8`. These are load/file-descriptor bounds, not FIFO
    controls; saturation coalesces a host rescan signal and never blocks or
    drops a committed admission
  - SQLite handle budget: `1..=4`
  - live status-cache cap: `4096`
  - saturation behavior must fail with typed errors or structured degradation,
    never silent drop
  - outbound peer connections resolve/bind per attempted request so ordinary
    local interface changes do not require daemon restart
  - inbound HTTPS listeners bound to wildcard/unspecified local addresses must
    survive ordinary interface rebinding without daemon restart
  - if the configured listener bind address itself changes or disappears, the
    daemon must require bounded reload/rebind through the documented reload
    path and must surface degraded status until rebind succeeds
  - HTTP request bodies are capped at `1_048_576` bytes and rejected before decode; UDS,
    loopback TCP, and HTTPS shutdown stop accepts then drain or cancel tracked requests within
    the one documented daemon shutdown deadline

- `REQ-CORE-TRANSPORT-005A` A remote write is confirmed only after the peer
  daemon returns canonical HTTP acceptance.

  **AK.2 status:** the asynchronous worker clauses below are historical until
  AK.4 restores direct delivery. Local admission remains durable and distinct
  from remote acceptance.

  Required behavior:
  - origin persistence is observable separately and is never labelled sent
  - deadline, disconnect, or failed response after dispatch returns the typed
    `REMOTE_DELIVERY_UNCONFIRMED` error, never `DAEMON_UNAVAILABLE` when the
    local daemon accepted the request
  - local admission completes at the SQLite response boundary. Later bounded
    peer work is runtime-tracked independently of the closed local connection;
    it is not detached, because the scheduler owns cancellation, concurrency,
    and observability, but it is not cancelled by the completed admission
    request
  - the possible remote side effect is resolved only by repeating the same
    immutable ULID through ordinary idempotent write handling
  - daemon logs record `write_persisted`, `peer_delivery_confirmed`, or
    `peer_delivery_unconfirmed`; terminal handler/response-write failures are
    retained structured events

- `REQ-CORE-TRANSPORT-005B` The local daemon must admit and respond to at
  least 1,000 host-qualified `send` requests per second through the public ATM
  API.

  **AK.2 status:** worker signalling, DNS, connection, TLS, and remote receipt
  clauses below are historical. The local SQLite admission requirement and
  its isolated evidence remain active.

  Required behavior:
  - the SQLite transaction that durably persists the immutable origin record
    is the only synchronous operation on the admission-response path. Once it
    commits, the daemon returns the typed local admission response; peer-job
    signalling, DNS, connection, TLS, remote receipt, duplicate handling,
    acknowledgement source resolution/mutation and the acknowledgement reply
    insertion are the one atomic SQLite transaction; peer delivery, duplicate
    handling, nudge, and hook work run asynchronously
  - pre-persistence admission validation uses only request syntax, provenance,
    and identity rules. The sole post-persistence `PostWriteRouter` remains
    the owner of local-versus-host-qualified routing and consults a
    daemon-owned reloadable runtime view, never a per-request config-file,
    peer-config/policy store, outbound-page, DNS, socket/TLS, hook, or nudge.
    An acknowledgement resolves its source, inserts its immutable reply, and
    conditionally marks the source acknowledged within one SQLite transaction;
    it has no application-layer source read before that transaction
  - the response proves only local admission. Remote acceptance remains the
    separate asynchronous outcome defined by `REQ-CORE-TRANSPORT-005A`; a
    local admission response must never claim remote delivery
  - distinct CLI/API write requests are independent. ATM makes no ordering
    promise between their delivery attempts, even when they target the same
    peer. Byte ordering is required only within one HTTP request/response
    exchange, and an acknowledgement is correlated solely by its immutable
    message ULID
  - post-commit work uses a bounded, non-durable scheduler. It may hold
    transient `HostName`/message-ULID jobs and in-flight coalescing markers,
    but no payload, receipt, retry history, delivery result, or durable
    checkpoint. A restart drops that work and rebuilds eligibility from the
    immutable SQLite records and enabled peer policy
  - the throughput requirement applies while the destination peer is
    unavailable as well as healthy. Release evidence runs ten consecutive
    one-second admission intervals against one release-built daemon under the
    dedicated disposable benchmark OS account required by
    `REQ-P-BENCHMARK-001`; `ATM_HOME` and any other path/config setting must
    not select its SQLite root. It must never run against a shared or
    interactive-production ATM store. Each interval has at least 1,000
    accepted requests and responses. Mock routers, direct dispatcher calls,
    and disabled peer delivery do not satisfy this evidence
  - Unix release evidence records HTTP/UDS and loopback-TCP results separately;
    Windows records loopback TCP. Every record names its transport and uses
    identical public request/response semantics rather than omitting response
    handling on one transport
  - local HTTP framing reads bounded chunks and retains over-read bytes for the
    next frame. It must not implement header delimiter discovery as one system
    read per byte

- `REQ-CORE-REPORT-001` Durable verification evidence must be published as a
  deterministic static report site.

  Required behavior:
  - `site/` is the publish root; `site/index.html` links to the generated
    `site/reports/index.html`
  - each recognized report has one HTML entry under `site/reports/` and a
    same-named directory containing its JSON/XHTML evidence
  - every report envelope declares `schema_version`, `report_type`,
    `generated_at` (UTC), a relative report HTML path, and the ADR-044-safe
    opaque `host_label`; the initial report types are `benchmark` and `fuzz`
  - the repository report-index command regenerates the reports index after
    every successful or failed report artifact write; a check mode fails when
    a recognized envelope, report link, or generated index is stale
  - the index groups report types and lists entries newest-first by UTC;
    benchmark run envelopes aggregate to their one benchmark HTML entry
  - transient development views under `artifacts/view` may link to reports but
    must not duplicate, copy, or become the source of durable evidence
  - `site/` artifacts follow ADR-044's public-data classification; raw host,
    endpoint, identity, path, secret, and message data are rejected before
    publication

- `REQ-CORE-TRANSPORT-003B` **Historical; superseded by Phase AK.** It records
  the retired worker reconciliation contract. AK.2 deletes its policy,
  scheduler, and observability projection; AK.5 defines any later optional
  resend cache only after AK.4 proves direct delivery.

  Required behavior:
  - policy selects a bounded send window and batch; zero window disables it
  - the non-durable scheduler bounds global and per-host in-flight delivery
    jobs. It may coalesce duplicate in-flight ULIDs, but it makes no ordering
    promise across distinct messages and owns no durable delivery state
  - a scheduler scan pages eligible exact-peer records through the storage
    trait and enqueues ordinary canonical writes. It has no batch request
    shape, recovery-only endpoint, or durable cursor; restart/next signal may
    safely rediscover an immutable ULID through idempotent recipient storage
  - every newly persisted outbound write signals scheduling. A signal arriving
    during a scan or active work must cause a further eligibility scan before
    the host is considered idle; no write may be lost between scan completion
    and idle transition
  - the post-write router has one `PeerDeliveryCoordinator::signal_after_persist`
    handoff for host-qualified writes. It signals bounded background work after
    local admission and never waits for DNS, a socket, TLS, remote receipt, or
    another message's delivery
  - first recovery attempt is no earlier than 60 seconds; later failures use
    exponential backoff capped at 15 minutes
  - each individual peer job consumes the one
    `PEER_DELIVERY_WORKER_DEADLINE = 10s` defined by
    `REQ-CORE-TRANSPORT-005`; the scheduler never extends it with per-leg
    timeouts
  - recovery submits original ULIDs through normal HTTPS; no ping, outbox,
    cursor, receipt, payload cache, per-message attempt state, or alternate
    write route is allowed
  - empty window, policy disable, or peer revoke stops scheduling
  - retained events use stable typed codes and distinguish
    `peer_delivery_scheduled`, `peer_delivery_attempted`,
    `peer_delivery_confirmed`, `peer_delivery_unconfirmed`, and terminal
    `peer_delivery_expired` (eligible record aged beyond the configured
    window), without body or certificate material. `peer_delivery_expired`
    is observability only: it creates no durable delivery state and cannot
    change the prior local admission result
  - doctor exposes a bounded, secret-free per-host link projection: quality,
    last success/failure, last typed error, next attempt, drain state, and
    bounded candidate count. It is observability only, not durable delivery
    state

### 22.5 Direct Post-Send And Native Agent Path

- `REQ-CORE-COMPAT-001` Claude inbox-append runtime behavior and the former
  `crates/atm-storage-claude` backend are retired from the accepted line.

  Required behavior:
  - no retained production path may use Claude inbox `.json` or `.jsonl` files
    for context injection or background ingress
  - if a retained Claude mailbox compatibility export helper survives
    temporarily, it must be explicit historical/obsolete-only scaffolding and
    must not define current send/read/post-send semantics
  - the accepted line must not ship the former `atm-storage-claude` crate or its
    boundary records as a production backend
  - the shared backend contract remains required after Claude backend
    retirement; SQLite is one backend implementation and future SQL backend
    support remains an architectural requirement
  - no retained production path may require watcher/reconcile observation of
    Claude mailbox files
  - any surviving Claude mailbox documentation must be clearly historical and
    must not redefine current send/read semantics

- `REQ-CORE-COMPAT-002` Native agent/plugin traffic must use the daemon API,
  not Claude mailbox JSON.

  Required behavior:
  - native agent/plugin delivery and notification uses the daemon API only
  - thin-client surfaces such as graft align to the shared daemon/API contract
    rather than to a mailbox-JSON transport

- `REQ-CORE-GRAFT-001` Graft is a thin embedded daemon client and bounded
  host-wake transport, not a second mailbox or host conversation subsystem.

  Required behavior:
  - graft `send`, `read`, and `ack` use the normal daemon API and durable ATM
    mailbox; graft has no direct SQLite, mailbox-file, or durable nudge queue
  - a graft receiver has one explicit live owner per canonical receiver
    identity; competing live activation fails without replacing the current
    endpoint, and process death permits safe reclaim
  - a host session identifier such as ADR-037 `ChatId` is preserved as an
    opaque profile/session binding, never parsed into a second ATM transport
    or conversation manager
  - a host integration must deliver a nudge through its documented safe
    between-tool-call mechanism. A Hermes integration uses non-interrupting
    steer delivery, not normal user-message ingress
  - after host restart/reconnect, a host integration may issue one bounded
    advisory wake-up derived from durable unread/pending-ack counts. It must
    not replay mail, mutate mail, create a retry loop, or persist recovery
    state outside the ATM mailbox

> **Nudge taxonomy (Phase AQ).** "nudge" is the umbrella term for any
> post-delivery recipient notification. "steer" (steer nudge) is the
> immediate kind, emitted right after durable persistence — this is the
> only kind that existed before Phase AQ, so legacy text below that says
> plain "nudge" for the immediate case means steer nudge. "queue" (queue
> nudge) is the deferred kind, introduced by Phase AQ, delivered when the
> recipient harness is ready. Persistence ordering is unchanged for both
> kinds: neither kind ever precedes durable persistence.

- `REQ-CORE-COMPAT-003` Post-send behavior must use one direct post-persist
  emitter seam.

  Required behavior:
  - `atm send` persists the message to durable ATM state
  - `atm ack` persists the reply to durable ATM state
  - after successful persistence, ATM emits the steer nudge only when the
    recipient exposes that capability; queue-kind nudges defer emission
    until harness readiness (ADR-054), and neither kind ever precedes
    persistence
  - the shipped default post-send path is the built-in in-process
    implementation
  - teams may override any subset of the eleven built-in nudge template bodies
    through host-scoped, team-keyed ATM-managed override rows resolved through
    the storage-neutral `NudgeTemplateOverrideStore` contract
  - emission failure must be logged and surfaced as a sender-visible warning
  - post-send emission must not redefine send success after persistence
  - the Phase AD external-hook smoke cases are historical and are no longer
    required after the configuration was retired in #2591

- `REQ-CORE-COMPAT-004` Post-send capability resolution must not depend on
  caller working directory or retired mailbox/config side channels.

  Required behavior:
  - running `atm send` from another repository or working directory must not
    silently change whether post-send emission is attempted
  - external post-send hook configuration is retired and must not be used
    for capability resolution
- authoritative `recipient_pane_id`, when known, must come from canonical ATM
  roster state rather than from rediscovering live pane routing through local
  mailbox files
- live pane routing for built-in tmux nudge must not depend on committed
  `.atm.toml` `tmux_pane_id` values
- retained repo-local compatibility helpers may use only authoritative
  `recipient_pane_id` payload/roster data or an explicit operator-provided
  `--pane`; they must not revive committed `.atm.toml` pane lookup

- `REQ-CORE-COMPAT-005` `NotificationSink`, queued notifier runtimes
  (retired internal worker queue — unrelated to queue-kind nudges), and
  typed delivery-plan execution are not the governing send-path contract.

  Required behavior:
  - post-send ownership must remain a direct emitter seam on the send/ack path
  - if notification logging is retained, it must be a direct append at the
    event site rather than a daemon worker/runtime subsystem
  - no retained send/ack contract may require `DeliveryPlan`,
    `ReplyDeliveryPlan`, or `NotificationSink`

### 22.6 Lock Elimination Target

- `REQ-CORE-LOCK-RETIRE-001` ATM mail correctness must stop depending on
  mailbox lock artifacts.

  Required behavior:
  - mailbox locks may remain only as transitional compatibility machinery for
    the interim file-based line
  - the current SQLite/daemon architecture must eliminate mailbox-lock dependence from
    normal ATM mail correctness
  - completion of the current architecture requires that stale lock artifacts can no longer wedge
    normal ATM mail flows

### 22.7 Test Strategy Constraints

- `REQ-CORE-TEST-RUNTIME-001` Core target daemon-runtime behavior must be
  testable without daemon process spawning.

  Required behavior:
  - daemon spawning is not part of the core test strategy
  - core service behavior must be testable in-process
  - transport/watch/runtime logic must be testable with fakes or in-process
    harnesses
  - no default test path may depend on daemon process lifecycle to validate ATM
    mail correctness
  - there is no approved test-only daemon launch path for ordinary ATM
    correctness tests
  - ordinary tests must not depend on socket publication timing, retry sleeps,
    parent-process environment mutation, or auto-start side effects

### 22.8 Observability Requirements

- `REQ-CORE-OBS-002` The target daemon-runtime architecture must keep
  structured observability first-class at both CLI and daemon boundaries.

  Required behavior:
  - CLI entry, daemon runtime, transport, ingest/export, and service
    orchestration must emit structured events through the shared
    `sc-observability` boundary
  - observability wiring must remain layered:
    - `atm` owns CLI bootstrap and presentation concerns
    - `atm-daemon` owns daemon/runtime event emission
    - `atm-core` owns ATM event and error models above the shared boundary
    - native plugins may emit plugin-local diagnostics, but daemon-owned
      runtime/transport/store/ingest events must be emitted by the daemon and
      not delegated to plugin code
  - observability must not be implemented as ad hoc println/debug output in
    production paths

### 22.8.1 Doctor Health Interface

- `REQ-CORE-DOCTOR-002` The target daemon runtime must expose a daemon health
  query interface consumable by `atm doctor`.

  Required behavior:
  - `atm doctor` remains a CLI command
  - daemon/runtime health information must be obtained through an explicit
    daemon-facing interface rather than direct CLI inspection of private daemon
    state
  - the health interface must be able to report at least:
    - daemon reachability
    - daemon liveness and readiness as separate dimensions
    - singleton ownership status
    - live status-cache summary
    - ingest backlog / degraded-ingest state when present
    - SQLite open/readiness state

### 22.9 QA Invariants

- `REQ-CORE-QA-RUNTIME-001` Every QA pass for the current runtime must verify the daemon
  and boundary invariants.

  Required behavior:
  - impossible to run two active ATM daemons for one OS account on one host (Rand,
    2026-09-08.)
  - daemon singleton remains per OS account per host rather than socket-path-local (Rand,
    2026-09-08.)
  - daemon unavailability after one auto-start attempt fails clearly with no
    hidden direct I/O fallback
  - every subsystem performs external I/O only through its owning trait
    boundary
  - production error handling uses typed `Result`/error-enum boundaries instead
    of panic/unwrap for fallible runtime paths
  - daemon/runtime code remains thin and does not accumulate business logic
  - daemon spawning is not the test strategy
  - banned daemon-spawn helpers and launch shortcuts are absent from the
    default test path
  - SQLite remains the source of truth for mail and roster
  - live agent status remains runtime-owned state
  - structured `sc-observability` coverage remains present at both CLI and
    daemon layers
  - any retained historical Claude compatibility export remains a
    compatibility projection only and is never the ATM-owned runtime truth
  - runtime roster truth remains the canonical ATM roster rather than
    `config.json`
  - `config.json` parsing remains limited to the approved ingress/comparison
    allowlist rather than generic retained command/runtime access

### 22.10 Postmortem Lint Backfill

- `REQ-P-LINT-POSTMORTEM-001` Mechanically-detectable postmortem finding
  families must become repository lint or CI gates rather than recurring QA
  rediscoveries.

  Required behavior:
  - `atm-core` contributes evidence and regression fixtures for new postmortem
    lint rules; reusable rules are implemented and released by the published
    `sc-lint` tool, then enabled here through its declarative configuration
  - analyzer exceptions must be per-rule, name the affected path and upstream
    issue, and remain platform-scoped where the behavior is platform-specific
  - ATM-specific repository policy rules may stay as `.just/` or `scripts/`
    lints when the semantics are tied to ATM-only names, documents, or review
    process state
  - the default `just lint` path remains the required development gate for
    any new postmortem rule that is cheap and deterministic enough for normal
    local use; CI and release validation run `just lint ci all`, which runs
    the published `sc-lint lint sc-boundary`, `sc-portability` and
    `sc-runtime` analyzers

  Family-specific obligations:
  - ungated `std::os::unix` imports in production paths must fail the
    portability lint unless they are already protected by an approved Unix-only
    boundary
  - `#[cfg_attr(not(unix), allow(dead_code))]` must not be used as a
    portability suppressor in production code
  - duplicated raw semantic literals in non-test Rust code must fail the ATM
    identity-literal gate unless they come from a canonical constant or an
    explicit allow-list
  - raw `"team-lead"` role-name literals are the first mandatory case and must
    fail everywhere except the canonical role-definition source
  - fixed `thread::sleep(...)` in ordinary Rust test code must fail a
    test-hygiene gate unless the file or callsite is explicitly part of the
    narrow daemon-runtime suite
  - mechanically-detectable unbounded wait patterns in the narrow same-host
    daemon/runtime suites must move into repository lint or analyzer gates once
    the rule shape is proven deterministic enough for default local use
  - `PORT-004` must reject production `std::os::unix` imports that are not
    protected by an approved Unix-only boundary
  - `PORT-005` must reject
    `#[cfg_attr(not(unix), allow(dead_code))]` when used as a portability
    suppressor in production code
  - `SCB-RUNTIME-001` must reject bare production `Condvar::wait(...)`
  - `SCB-RUNTIME-002` must reject production `wait_timeout*` calls whose
    `WaitTimeoutResult` is discarded or stored only in underscore bindings
  - `SCB-CONFIG-001` must reject production direct team `config.json` roster
    reads outside the explicit allowlist; during `Z.7` the only approved
    survivor is
    `hydrate_roster_from_team_config_once_at_startup_if_empty(...)` with
    `sunset_sprint = "Z.8"`
  - `SCB-CONFIG-002` must reject generic runtime `load_team_config(...)`
    helper use from retained command/runtime paths and boundary adapter chains
  - `SCB-CONFIG-003` must reject Claude send paths that consult `config.json`
    before the durable ATM write has succeeded
  - bare `Condvar::wait(...)` in non-test production code must fail a runtime
    liveness gate; `wait_timeout(...)` and `wait_timeout_while(...)` remain the
    required production shapes
  - triage Turtle records must not report contradictory aggregate and terminal
    state fields in the same record
  - any scoped exclusions for the semantic-literal gate must stay narrow and
    explicit; they must not exempt ordinary production code wholesale

## 23. Task Hooks And `atm hook` (Phase BK)

Product requirement IDs:
- `REQ-P-HOOK-001` Every `atm task` subcommand must be replaceable by one
  optional, registered hook that receives one JSON request and answers with
  one of four JSON reply shapes.
- `REQ-P-HOOK-002` Hooks must run in the daemon, in a fixed environment,
  under the module's own deadline, with typed failures that fail the
  subcommand closed.
- `REQ-P-HOOK-003` `atm hook register|disable|list` must manage hook
  registrations per team and phase.
- `REQ-P-HOOK-004` is the doctor section (section 11.5).

Governing decisions: ADR-068 (contract and runner), ADR-061 (two additive
tables, six additive protocol variants), ADR-066 (team from caller context),
ADR-067 (one structured log). Design: `docs/plans/phase-bk/design.md`.
Rulings: atm-core #1873 (Rand, 2026-10-18).

### 23.1 Hook Set And Registration (`REQ-P-HOOK-001`, `REQ-P-HOOK-003`)

- the hook names are the closed set `task.assign`, `task.start`,
  `task.close`, `task.move`, `task.list`, `task.events`, plus `cron.tick`
  and `cron.stop` (section 24); `atm task history` is not hooked; every
  hook is optional and a subcommand with no active registration for the
  caller's team runs unchanged, with no process spawned
- a registration is one `hook_registration` row keyed `(team, phase, hook)`
  with `module_path`, `cwd`, `timeout_ms`, `custom` (a JSON object),
  `active`, `registered_by`, `registered_at`, `disabled_at`
- `atm hook register <hook> --module <path> --phase <x> [--cwd <dir>]
  [--custom <json>]` must store `--custom` (a JSON object, `{}` when
  absent; a non-object or more than 65 536 serialized bytes is
  `ATM_HOOK_MODULE_INVALID`), must
  read the module's `TIMEOUT_MS` constant (a module without it, with zero,
  or with a value above 2500 ms is refused with `ATM_HOOK_MODULE_INVALID`),
  and must accept a registration of a hook another phase of the team
  already has active: phases are independent and tasks carry no phase
  (Rand, 2026-10-18)
- `atm hook disable --phase <x> [<hook>]` must set the phase's rows (or the
  one hook) inactive with `disabled_at` and keep them for `atm hook list`
- `atm hook list [--phase <x>] [--json]` must print the team's rows, active
  first
- the team is the caller's team (ADR-066); registrations persist across a
  daemon restart
- any roster member of the team may register, disable and list hooks; the
  daemon's routes check team membership and nothing else (ADR-068 D5)
- the daemon's register route is the only validator of the hook name
  (the six task names; `cron.tick` and `cron.stop` are refused with
  `ATM_HOOK_MODULE_INVALID`); the CLI validates only `TIMEOUT_MS`

### 23.2 Request And Reply Contract (`REQ-P-HOOK-001`)

- the daemon must invoke the module as `python3 <module_path> <hook name>`
  with one JSON object on stdin: `schema_version` (`"1.1.0"`), `hook`,
  `team`, `phase`, `caller { identity, team, host }`, `request` (the bare
  HTTP body of the command the CLI sent) and `custom` (the registration's
  stored `--custom` object, passed unchanged and never read by atm); the
  key set is identical for every hook
- the module must print exactly one JSON object (Rand, 2026-10-18: "we should add a 3-rd return type. instead of success=true/false which signals pass-through, we could return enum with { handled => run my actions, not-applicable, pass-through }"): `{"result": "refused",
  "message": "<text>"}` refuses the subcommand with `ATM_HOOK_REFUSED`
  carrying `<text>`;
  `{"result": "pass-through"}` runs the normal subcommand with the original
  request; `{"result": "not-applicable"}` hands the call to the next hook,
  and all not-applicable runs the normal subcommand;
  `{"result": "handled", "atm-action": [{"command": "<hook name>", "as":
  "<identity>", "request": {...}}, ...]}` runs those commands in order
  instead, with `as` (optional) replacing `caller_identity`
- a hooked command must run the active registrations of its hook for the
  caller's team, one per phase, sequentially and oldest `registered_at`
  first, within the one request deadline (each gets `min(TIMEOUT_MS,
  remaining - 500 ms)`; a hook left without budget is `ATM_HOOK_TIMEOUT`
  naming its phase); the chain stops at the first reply that is not
  not-applicable, which decides, later hooks are not run, and all
  not-applicable runs the normal command
- task hooks are an input filter (`HookedTaskCommands`) over the sealed
  `atm_core::boundary::TaskCommands` trait that the normal task path
  (`NormalTaskCommands`) also implements; actions enter the normal path
  below the filter, so a hook-returned command never consults a hook and
  no nesting variable or header exists (ADR-068 D4)
- any reply that is not exactly one of the four shapes must return
  `ATM_HOOK_MALFORMED` to the caller and never run the normal command
- the hook must be consulted before any storage write of the request; a
  refusal writes nothing
- the module must expose `TIMEOUT_MS`, a `__main__` block that answers
  `{"result": "not-applicable"}` for a `task.*` name it does not implement,
  `cron(args)`, `stop(args)` and `doctor(request)` (section 11.5); atm stores no module sha
- an action's `command` may be any routed atm command except
  `hook.register|disable|list` and `cron.start|end|list`, with `request`
  that route's body; an empty list, an action for another team, or an `as`
  not on the roster is `ATM_HOOK_MALFORMED` and no action runs; a failing
  action stops the list without rollback and names how many committed
- `cron.trigger` may be returned only by a `task.close` hook, after an
  earlier matching close action in the same handled list. Missing or later
  close is malformed before dispatch; a failed close stops the list. This
  ordering holds even for zero delay.
- `HOOK_SCHEMA_VERSION` versions the request and reply shapes independently
  of `HTTP_API_VERSION`; the module must tolerate additive fields inside
  `request` (ADR-068 D8)

### 23.3 Runner (`REQ-P-HOOK-002`)

- one runner in `atm-daemon-bootstrap` implements the sealed
  `atm_core::boundary::HookRunner` trait that the HTTP router consults;
  the CLI never runs a hook
- the child's environment must be exactly `ATM_TEAM`, `ATM_PHASE`,
  `PATH`, `HOME` (plus `SystemRoot` and `USERPROFILE` on Windows) after
  clearing the daemon's environment, with the registered cwd; the daemon
  reads no configuration from its own environment (ADR-066)
- the child must be killed when `timeout_ms` elapses (`ATM_HOOK_TIMEOUT`);
  a non-zero exit is `ATM_HOOK_EXIT` with the exit code and a stderr tail;
  stdout that is not exactly one object of the four shapes is
  `ATM_HOOK_MALFORMED`; a Python exception is `ATM_HOOK_EXIT` with the
  traceback tail; a panic in the daemon-side hook task is caught and
  returned as `ATM_HOOK_EXIT` while the daemon keeps serving; each fails
  the subcommand closed
- every run and every dispatched action must write one structured log entry
  (`subsystem = "atm_hook"`, hook, team, phase, caller, outcome,
  elapsed milliseconds) and no second file (ADR-067)

### 23.4 Crate Requirements

- `REQ-CORE-HOOK-001` `atm-core` must own the typed hook contract: the
  request, reply and action types, the sealed `HookRunner` boundary trait
  with its single test double, the sealed `TaskCommands`,
  `CronScheduler` and `HookActionDispatcher` traits, the six request and
  seven response envelope
  variants, and `atm-storage` must own the `HookRegistrationStore` and
  `CronScheduleStore` traits with in-memory doubles behind `test-utils`
- `REQ-CORE-HOOK-002` `atm-storage-rusqlite` must create `hook_registration`
  and `cron_schedule` idempotently from `ensure_schema` as additive MINOR
  objects (ADR-061 D6 record 2026-10-18) and prove the pre-bk statements
  still read and write afterwards
- hook execution must be tested with a fixture module on the real clock
  (the timeout case a child that never finishes) and scheduling with a
  manual test clock, never a live daemon (section 19)

## 24. `atm cron` (Phase BK)

Product requirement IDs:
- `REQ-P-CRON-006` `atm cron trigger` requests one near-term tick for each
  active schedule of the caller's team and phase through the normal worker.
- `REQ-P-CRON-001` `atm cron start|end|list` must manage persistent cron
  schedules per team and phase that run a hook module on a cron expression.
- `REQ-P-CRON-002` The daemon must tick every active schedule from one
  worker, in UTC, without replaying missed ticks and with at most one run
  per schedule in flight.

Governing decisions: ADR-069, ADR-068 (the tick is a hook run), ADR-061,
ADR-065, ADR-067.

### 24.1 Commands And Storage (`REQ-P-CRON-001`)

- `atm cron start <name> --cron "<expr>" --module <path> --phase <x>
  (--until <rfc3339> | --until-hook) [--arg <v>]... [--cwd <dir>]
  [--custom <json>]` must
  require exactly one stop condition, parse `<expr>` before writing (6 or 7
  fields seconds first, or `@yearly|@monthly|@weekly|@daily|@hourly`; five
  fields, no future occurrence, or an `--until` not in the future is
  `ATM_CRON_EXPR_INVALID`), read the module's
  `CRON_TIMEOUT_MS`, else `TIMEOUT_MS` (above 30 000 ms is
  `ATM_HOOK_MODULE_INVALID`), store `--custom` as for hooks, assign a
  fixed `jitter_s` (section 24.2), and insert one `cron_schedule` row (`UNIQUE (team, phase,
  name)`; an active duplicate is refused) with `until_at` or `stop_hook`
  set (exactly one, enforced by a CHECK); restarting an ended name updates
  its row in place and keeps the id
- any roster member of the team may start, end and list schedules; the
  daemon's routes check team membership and nothing else (ADR-069 D1)
- `atm cron end --phase <x> [<name>]` must set the phase's rows (or the one
  name) inactive with `ended_at` and keep them
- `atm cron list [--phase <x>] [--json]` must print the team's rows with
  `jitter_s`, `last_run_at` and `last_outcome`
- rows persist across a daemon restart; every active row of every team runs

- `atm cron trigger --phase <phase> [--delay <secs>] [--json]` uses a
  default delay of 10 seconds and accepts 0 through 60 seconds. HTTP, hook,
  and CLI inputs outside this range return `ATM_CRON_TRIGGER_DELAY_INVALID`.
  The local route checks team membership. Results identify each matching
  schedule as triggered, already_due, or in_flight; no matches yields an
  empty results array and exit 0. `already_due` denotes a regular tick due
  within the requested window; an earlier pending manual trigger returns
  `triggered` with that trigger's existing `run_at`.

### 24.2 Scheduler (`REQ-P-CRON-002`)

- the `atm-cron` crate is the only implementation of the sealed
  `atm_core::boundary::CronScheduler` trait (`start`, `end`, `list`); it
  depends on `atm-core`, `tokio`, `chrono`, `cron`, `async-trait`,
  `serde_json`, `getrandom` and `tracing`, never on `atm-storage`, `atm-http-runtime`,
  `atm-daemon-bootstrap` or `atm`; it dispatches actions through the sealed
  `atm_core::boundary::HookActionDispatcher` trait the router implements
  (ADR-069 D2)
- the daemon bootstrap composes the crate's scheduler once, hands it to the
  router for the three cron routes, and keeps its worker in the daemon's
  worker set: the worker loads the active rows at start, reloads them when
  a start or end commits, and drains under the replacement-daemon deadline
- a manual trigger moves the next run earlier only, coalesces repeated
  requests, and queues one additional run when a tick is in flight. The
  following regular time is recomputed from the cron expression and jitter;
  pending triggers do not survive daemon restart.
- each schedule's next time is computed from the injected clock after startup and
  after each run, plus its `jitter_s`; a missed occurrence is never
  replayed
- `jitter_s` is drawn once at start from an injected random source,
  uniform over the offsets in `[0, min(period_s / 2, 1800))` (at least 1)
  not held by another active schedule with the same expression, or over
  all of them when every offset is held; it is stored, so a daemon
  restart keeps it; the stop-hook check runs at each jittered run time,
  and an `--until` schedule ends at `until_at` exactly (ADR-069 D2, D4)
- a tick that arrives while the schedule's previous run is still executing
  is skipped and logged
- every tick checks the stop condition first (ADR-069 D4): a schedule
  whose `until_at` has been reached ends with `last_outcome = "stopped:
  until reached"`; a `stop_hook` schedule runs `python3 <module_path>
  cron.stop` with the section 23.2 request shape and ends with
  `last_outcome = "stopped: <reason>"` on `{"stop": true, "reason":
  "<reason>"}`, runs on `{"stop": false}`, and on a malformed reply, exit or
  timeout skips the tick, logs the error and stays active
- a tick invokes the module as `python3 <module_path> cron.tick` with the
  section 23.2 request (`hook = "cron.tick"`, `request = {"args": [...],
  "created_by": "<agent>"}`, `custom` the schedule's; the args travel only
  in the stdin request), under the schedule's `timeout_ms` (at most
  30 000 ms, never the 2 500 ms task-hook cap); the reply follows section 23.2 with actions run un-hooked
  as `created_by` unless `as` is given, with local ingress; each run
  writes `last_run_at`, `last_outcome` and one structured log entry
  (`subsystem = "atm_cron"`)

## 25. Tool senders and cron lifecycle contracts (BK-9)

Product requirement IDs:

- `REQ-P-TOOL-IDENTITY-001` permits a tool-team caller to send as
  `<name>@tool` under the same ordinary roster-membership rules as any other
  caller. Only `cron@tool` is reserved for the daemon; there is no additional
  tool-only membership gate.
- `REQ-P-CRON-003` defines cron-only output and lifecycle replies.
- `REQ-P-CRON-004` persists one logical delivery intent per cron transition.
- `REQ-P-CRON-005` defines the cron lifecycle nudge template family.

### 25.1 Tool sender admission (`REQ-P-TOOL-IDENTITY-001`)

- Tool senders use ordinary roster membership. Signed registration, runtime
  proofs and peer attestations are retired. Legacy `tool_runtime_proof` and
  `tool_sender_attestation` write fields are accepted and ignored.
- The shipped `atm send` CLI has no `--from` option. Consequently neither
  `--from <name>` nor `--from <agent>@<team>` is a current caller-context
  source; both are rejected before dispatch. If a compatible send-time form
  is introduced, it must be only the full-address
  `--from <agent>@<team>` spelling and must follow §4.2's authenticated-caller
  equality, mutual-exclusion, and `--team`-matching rules. Read/list `--from`
  remains a filter. Cron reply `from` is an authenticated action field and is
  not CLI authority.
- A cron `send` action uses, in order: its explicit full-address ordinary
  `from`; its legacy same-team `as`; then daemon-owned `cron@tool`. `from`
  takes precedence over `as`; `from` on other actions is ignored. A foreign
  team or explicit `cron@tool` is refused. Legacy `as` may name any same-team
  roster member. An explicit ordinary sender must equal the persisted schedule
  creator and be eligible on the schedule's real team.
  The child environment for cron alone is a cleared approved environment plus
  `ATM_IDENTITY=cron`, `ATM_TEAM=tool`, and `ATM_PHASE=<schedule.phase>`;
  these variables are not credentials. Task-hook behavior is unchanged.

### 25.2 Hook machine-readable mutation results (`REQ-P-HOOK-003`)

`atm hook register ... --json` writes one JSON object and newline exactly:
`{"action":"hook.register","registration":<HookRegistration>}`.
`atm hook disable ... --json` writes exactly
`{"action":"hook.disable","disabled":<HookRegistration[]>,"count":<integer>}`
and a newline. Each persisted registration object has exactly these eleven
fields: `team`, `phase`, `hook`, `module_path`, `cwd`, `timeout_ms`, `custom`,
`active`, `registered_by`, `registered_at`, and `disabled_at`; there is no
synthetic id. `count` equals `disabled.len()`. Disabling no rows succeeds with
an empty array and `count:0`. Register/disable without `--json` retain their
human output, typed failures remain failures, and `atm hook list --json`
remains a bare array.

### 25.3 Cron reply, transition, and delivery (`REQ-P-CRON-003`, `REQ-P-CRON-004`)

- Cron replies use `CRON_REPLY_SCHEMA_VERSION=1.1.0`; task-hook `HookReply`
  remains unchanged. Tick accepts only `pass-through` or `handled` with an
  optional `cron-output` array, `not-applicable` with no output, and `refused`
  with a bounded diagnostic. Stop accepts only `stop`, a reason required iff
  true, and optional `cron-output`. Unknown/duplicate keys, extra stdout,
  empty bodies, or oversized arrays/bodies are malformed.
- `cron-output` items are `{"kind":"message"|"error","body":"..."}`.
  They become ordinary, creator-addressed mail with a stable stored message id;
  an `error` output does not change successful run status. The body is
  persisted verbatim after UTF-8/non-empty/size validation. Diagnostics use a
  separate bounded redacted type and never silently rewrite module mail.
- The `(schedule_id,generation,active)` transition transaction persists run
  state, a monotonic sequence, suppression fingerprint and all intents. First
  or changed failure creates one error intent; identical failures do not;
  success resets suppression; stopped creates one stopped intent; stale and
  skipped transitions create none. Name reuse increments generation. A manual
  end is the same atomic stopped transition; repeat end adds none.
- Lifecycle intents use a stable `CronNoticeKey`; module mail intents use a
  stable stored `AtmMessageId`. Delivery is `accepted`, `suppressed`,
  `recipient_unavailable`, or `unknown` with a bounded typed retry cause.
  Unknown handoffs persist as reconciliation-required pending records, never
  resendable work: a caller must resolve the prior handoff rather than blindly
  send the same intent again. The contract guarantees one durable logical
  intent, never an unproven exactly-once external nudge. Missing creators are
  terminal, operator-visible outcomes and never redirect notification.
- A generation-scoped, non-serializable `CronRunPermit` is checked at each
  canonical action admission. Ending or restarting fences the next action but
  cannot roll back an already committed action. The scheduler alone mints it;
  it is never serialized, forwarded to a module, or represented in a child
  environment.
- `CronLifecycleNudger` accepts only a committed `CronNoticeIntent` and
  returns a `DeliveryReceipt`. This preserves the creator-selected recipient,
  lets suppression and unavailable recipients remain explicit, and prevents a
  nudge adapter from synthesizing lifecycle notices.

### 25.4 Cron lifecycle templates (`REQ-P-CRON-005`)

`cron` is a twelfth stored template override kind, separate from the eleven
post-send kinds and keyed in the existing `(team_name, template_kind)` store.
It selects a lifecycle nudge, never a mail, task, ack, or post-send hook. Its
trusted default is `<atm cron name="{{name}}" event="{{event}}"
{{detail_attribute}}>` and only `name`, `event`, and `detail_attribute` are
available to an override. `event` is `stopped` or `error`; trusted code creates
`detail_attribute` as exactly `message="..."` or `error="..."`, escaping XML
attributes and normalizing controls. Disabled suppresses both lifecycle
variants but not module mail.
