# Phase by wave 1 design: carried phase-bx findings

Base: origin/develop f32c39031. Each finding's current location, fix and estimate come from carried-findings.json (checked at that commit). Rules for every sprint: no `Handle::block_on` on a runtime-owned thread (ADR-070); every await in a test runs under an explicit `tokio::time::timeout` (ADR-008); fix and test in the same commit; no sleeps or timing in tests (CLAUDE.md flaky-test rule); floors only in manifests; no new pub items used only by tests; `cargo clippy --all-targets -- -D warnings` and `cargo test -p <crate>` for every crate touched.

## w1_manifests

Crate: workspace. Owned paths: Cargo.toml, crates/*/Cargo.toml, crates/atm-graft-python/tests/python_api.rs. Estimated net production lines: 7.

vertical_rationale: defect/removal fix: the named caller in the second crate changes in the same commit (the atm-graft-python test file and the `[[test]]` entry in its manifest go together; every other crate manifest changes for the workspace-floor move).

| finding | location | fix | est prod/test |
|---|---|---|---|
| atm-phase-bx.9 | Cargo.toml:60 | Drop test-util from the workspace tokio features and add it under dev-dependencies in the crates whose tests use paused time, naming atm-http-runtime explicitly (see below). | 0/6 |
| atm-phase-bx.10 | atm-cron/Cargo.toml:33 (dup of :25); atm-daemon-client/Cargo.toml:25 (dup :15); atm-storage-rusqlite/Cargo.toml:38-39 (dup :23-24); atm-daemon-bootstrap/Cargo.toml:69 (dup :50) | Delete the 5 redundant dev-dependency lines. | -5/0 |
| atm-phase-bx.62 | crates/atm-graft-python/tests/python_api.rs:8 | Delete the file, and its `[[test]]` entry in crates/atm-graft-python/Cargo.toml if one exists. | 0/-9 |
| atm-phase-bx.29 | e.g. chrono = { version = "0.4.46", ...} repeated in atm-cron:21, atm-storage-rusqlite:25, atm-daemon-bootstrap:49, etc. | Move repeated floors (chrono, tempfile, serial_test, toml, tokio-stream, opentelemetry-proto, interprocess, libc, pyo3, rcgen, windows-sys) into [workspace.dependencies] and use .workspace = true with local features. | 12/0 |

Keep the opentelemetry floors on the 0.33 minor (ADR-064) when `opentelemetry-proto` moves into [workspace.dependencies], and run sc-lint (SCB-OBSERVABILITY-002) before the commit.

Order inside the sprint: .29 first (workspace.dependencies), then .10, then .9. test-util moves to [dev-dependencies] of every crate whose tests use start_paused or time::advance: find them with `rg -l 'start_paused|time::advance' crates/*/src crates/*/tests`. atm-http-runtime is named explicitly and always gets the test-util dev-dependency: finding .48 (w1_http_routes) adds that crate's first `start_paused` tests, so the search above cannot find it while the sprints run in parallel. The edit to crates/atm-http-runtime/Cargo.toml stays in this sprint. Acceptance check: `cargo test -p atm-http-runtime` passes with test-util removed from the workspace tokio feature list; the wave PR runs it again with both sprints merged.

## w1_storage_writer

Crate: atm-storage-rusqlite. Owned paths: crates/atm-storage-rusqlite/src/writer/**, crates/atm-storage-rusqlite/src/shared_db.rs, crates/atm-storage-rusqlite/src/shared_db_support.rs, crates/atm-storage-rusqlite/src/schema_support.rs, crates/atm-storage-rusqlite/src/graft_receiver_endpoint_schema.rs, crates/atm-storage-rusqlite/src/template_catalog_schema.rs, crates/atm-storage-rusqlite/src/message_store.rs, crates/atm-storage-rusqlite/src/mailbox_reader.rs, crates/atm-storage-rusqlite/src/store_support.rs. Estimated net production lines: -199 (-239 before .17 moved to w1_storage_read: the -40 claim for .17 depended on the duplicate search pool and is dropped). This sprint does not edit lib.rs, reader_pool.rs, search_reader.rs or shared_db_reader_lanes.rs. It uses the bounded-submit helper that w1_storage_read writes (edge `w1_storage_writer uses w1_storage_read:bounded-submit helper`), so it starts after w1_storage_read merges its helper; it is not parallel_safe with w1_storage_read.

| finding | location | fix | est prod/test |
|---|---|---|---|
| atm-phase-bx.11 | crates/atm-storage-rusqlite/src/writer/stmt_cache.rs:4 | Replace the stateless struct with free fns calling prepare_cached and drop the cache parameter. | -25/0 |
| atm-phase-bx.12 | crates/atm-storage-rusqlite/src/shared_db_support.rs:80-88 | Make ensure_column call schema_support::table_column_names, then run the DDL if the column is absent. | -22/0 |
| atm-phase-bx.13 | graft_receiver_endpoint_schema.rs:47-82 (6 calls); shared_db.rs:732-886 (17 calls); template_catalog_schema.rs:145-173 | Declare const (table, column, DDL) rows and apply them in one loop through ensure_column, keeping the order, the table_exists guard and the index creation; the existing migration/reopen fixture tests that recompute the tag provenance projection stay and must pass (ADR-046). | -90/0 |
| atm-phase-bx.14 | writer/ops.rs:978 fn parse_optional_timestamp; message_store.rs:35; mailbox_reader.rs parse_timestamp (used at :254); store_support.rs:32 parse_optional_stamp already exists | Route every caller through store_support::parse_optional_stamp, passing an error constructor so each caller keeps its error kind. | -30/0 |
| atm-phase-bx.15 | shared_db.rs:580 copy; mailbox_reader.rs:346 original, :355 alias storage_error | Delete the copy and the alias and use mailbox_reader::read_lane_storage_error. | -10/0 |
| atm-phase-bx.20 | writer/ops.rs:997 fn initial_state_timestamps (single caller :782) | Replace the constructor with an InitialStateTimestamps struct literal at the call site. | -12/0 |
| atm-phase-bx.21 | writer/mod.rs:405 thread::park_timeout(SUBMIT_RETRY_INTERVAL); :59 const | Replace the park loop with a call to `bounded_submit::submit_bounded` (defined in w1_storage_read, see below) and delete SUBMIT_RETRY_INTERVAL; the writer loop calls `DequeueSignal::notify` after each receive. | -10/10 |

Single choices: .14 routes through the existing store_support::parse_optional_stamp, passing the caller's error constructor as `impl Fn(String) -> Error`. .21 is one call to the shared bounded-submit helper (signature and semantics are defined once under w1_storage_read): the blocking submit path owns a `DequeueSignal` next to its `mpsc::Sender<WriterMessage>`, the writer loop calls `signal.notify()` after each dequeue, and a `SubmitError::DeadlineExpired` or `Saturated` maps to the typed DeadlineExpired the path returns today. The async submit path keeps its `tokio::time::timeout(write_op_deadline, sender.send(..))` await, which parks no thread. .21 adds no second helper and no `park_timeout`, `send_timeout` loop, `blocking_send` or `Handle::block_on` (ADR-070; R-READ-CONC-2). Its test is one mapping test: a full writer queue with no dequeue returns the typed DeadlineExpired through the helper; the helper's own behaviour is tested once, in w1_storage_read. This sprint makes no lib.rs edit and does not touch search_reader.rs, shared_db_reader_lanes.rs or reader_pool.rs.

vertical_rationale: none needed (one crate).

## w1_storage_read

Crate: atm-storage-rusqlite. Owned paths: crates/atm-storage-rusqlite/src/bounded_submit.rs (new), crates/atm-storage-rusqlite/src/search_store.rs, crates/atm-storage-rusqlite/src/search_reader.rs, crates/atm-storage-rusqlite/src/shared_db_reader_lanes.rs, crates/atm-storage-rusqlite/src/template_catalog_store.rs, crates/atm-storage-rusqlite/src/reader_pool.rs, crates/atm-storage-rusqlite/src/shared_db_diagnostics.rs, crates/atm-storage-rusqlite/src/lib.rs, crates/atm-storage-rusqlite/src/mailbox_metadata.rs, crates/atm-storage-rusqlite/src/mailbox_metadata_types.rs. Estimated net production lines: -41 (-86 before the helper: about +45 for bounded_submit.rs; .17 adds none). lib.rs is owned entirely by this sprint (it gains the `mod bounded_submit;` line); w1_storage_writer makes no lib.rs edit and consumes the helper through the edge `w1_storage_writer uses w1_storage_read:bounded-submit helper`, so w1_storage_writer starts after this sprint's helper lands.

| finding | location | fix | est prod/test |
|---|---|---|---|
| atm-phase-bx.16 | search_store.rs:566 and template_catalog_store.rs:122 (both fn decode_tag_provenance) | Keep one verifier (decode, expected_tag_provenance_for, compare); callers keep only their NULL handling. | -25/0 |
| atm-phase-bx.18 | search_store.rs:266-268 | Await submit_search_async directly so the typed DeadlineExpired is kept. | -6/0 |
| atm-phase-bx.19 | reader_pool.rs:95 pub struct ReaderLanesMetricsSnapshot; lib.rs:78 re-export, :630 reader_lane_metrics; shared_db_diagnostics.rs:8 | Return ReaderLaneMetricsSnapshot from read_pool.metrics() and delete the map type and shared_db_diagnostics.rs. | -35/0 |
| atm-phase-bx.22 | reader_pool.rs:578 and :693 thread::park_timeout(Duration::from_millis(2)); (:718 grace park is separate) | Have submit_tool_blocking and enqueue_request call `bounded_submit::submit_bounded` under the request deadline (helper below); each worker loop calls `DequeueSignal::notify` after each receive; a full queue at the deadline stays the explicit saturation error (ADR-059) and an unanswered request the typed deadline error (R-READ-CONC-2). | -20/0 |
| atm-phase-bx.17 | search_reader.rs:13 pub(crate) struct SearchReader; shared_db.rs:376 submit_search_async; shared_db_reader_lanes.rs:113 (constructor call) | SearchReader reuses `reader_pool` (the one pool: no second pool, queue or worker set): its blocking `submit` reaches the pool through .22's `submit_tool_blocking` and its async `submit_async` through `submit_tool`, on the tool lane, so search never shares the mailbox lane's queue (ADR-059). The `SearchReader` API and its callers in shared_db.rs stay unchanged (shared_db.rs belongs to w1_storage_writer), so this sprint edits only search_reader.rs and shared_db_reader_lanes.rs. Adds a test that a saturated tool lane leaves a mailbox read on the mailbox lane answerable. The existing test `expired_search_uses_the_real_reader_lane` stays. | 0/25 |
| atm-phase-bx.25 | lib.rs:44 mod mailbox_metadata; :46 mod mailbox_metadata_types; :635 query_mailbox_metadata; test :4616 | Delete both cfg(test) modules and query_mailbox_metadata, and delete the test at lib.rs:4616 or point it at the production mailbox reader. | 0/-230 |

.16 keeps the provenance-mismatch rejection and the reopen fixture tests (ADR-046) and keeps the single verifier in search_store.rs, not store_support.rs, which belongs to w1_storage_writer.

### Bounded-submit helper (defined once; .21, .22 and the search path all call it)

New file crates/atm-storage-rusqlite/src/bounded_submit.rs, `mod bounded_submit;` in lib.rs. One mechanism: a `try_send` loop on a `tokio::sync::mpsc::Sender` that waits on a per-queue `std::sync::Condvar` signalled on each dequeue, against an absolute `Instant` deadline. It sleeps nowhere, never calls `blocking_send`, and never calls `Handle::block_on`; it is called only from blocking submit paths that run off executor threads (ADR-070; R-READ-CONC-2).

```rust
// bounded_submit.rs (all pub(crate))
/// One per queue; the receiving side calls `notify` after every successful dequeue.
pub(crate) struct DequeueSignal { /* Mutex<u64> generation + Condvar */ }
impl DequeueSignal { pub(crate) fn new() -> Self; pub(crate) fn notify(&self); }

pub(crate) enum SubmitError<T> {
    /// Queue full and the deadline had already passed on entry: no wait budget, explicit saturation (ADR-059).
    Saturated(T),
    /// The helper waited and the deadline passed with the queue still full (R-READ-CONC-2).
    DeadlineExpired(T),
    /// Receiver dropped.
    Closed(T),
}

pub(crate) fn submit_bounded<T>(
    sender: &tokio::sync::mpsc::Sender<T>,
    signal: &DequeueSignal,
    item: T,
    deadline: std::time::Instant,
) -> Result<(), SubmitError<T>>;
```

Loop: read the signal generation, `try_send`; on `Full`, if `Instant::now() >= deadline` return `Saturated` (first attempt) or `DeadlineExpired` (after a wait), else `Condvar::wait_timeout(deadline - now)` until the generation changes, then retry. Reading the generation before `try_send` means a dequeue between the failed send and the wait is never lost. The item is handed back inside the error so callers keep their reply channel. Callers map the three variants onto their existing typed errors: the writer path to DeadlineExpired, reader_pool to the explicit saturation error or the typed deadline error, the search path through reader_pool.

Tests live in bounded_submit.rs and are deterministic (no timing sleeps, a controlled dequeue, every wait bounded by an explicit timeout):
- saturation: a full queue with a deadline already elapsed returns `Saturated` and gives the item back;
- deadline expiry: a full queue that is never dequeued returns `DeadlineExpired` at a near deadline; the outcome cannot depend on load because nothing ever dequeues;
- wake-on-dequeue: the test fills the queue, starts `submit_bounded` with a far deadline on a scoped thread, then performs one controlled `try_recv` plus `signal.notify()`; the submit returns `Ok(())` and the item is then received. The result travels back over a std channel read with an explicit `recv_timeout` bound, so a regression fails instead of hanging;
- closed receiver returns `Closed`.

.22's reader_pool tests map these: a saturated reader lane returns the explicit saturation error (ADR-059), and an unanswered request returns the typed deadline error (R-READ-CONC-2).

### M2: `reader_lane_metrics` callers outside the crate

`git grep -n "reader_lane_metrics\|ReaderLanesMetricsSnapshot"` over the worktree (crates, scripts, docs, excluding the crate itself and the historical `.triage/` records) finds no caller outside crates/atm-storage-rusqlite: the only uses are shared_db_diagnostics.rs:7, lib.rs:430 and lib.rs:630-631, all inside this sprint's owned paths. No owned path is added for .19, and the `rg` pre-check in the bead is no longer needed.

## w1_http_message

Crate: atm-http-runtime. Owned paths: crates/atm-http-runtime/src/message_handler.rs, crates/atm-http-runtime/src/client.rs, crates/atm-http-runtime/src/client_tail.rs, crates/atm-http-runtime/src/lib.rs, crates/atm-http-runtime/src/runtime_listener.rs, crates/atm-http-runtime/src/runtime_health.rs, crates/atm-graft/src/lib.rs, crates/atm-architecture/tests/boundary_enforcement.rs. Estimated net production lines: -125.

vertical_rationale: defect/removal fix: the named caller in the second crate changes in the same commit (.34 deletes `selected_write_transport` and its callers in atm-graft/src/lib.rs and the boundary source-string test in atm-architecture in the same commit as the atm-http-runtime change).

| finding | location | fix | est prod/test |
|---|---|---|---|
| atm-phase-bx.30 | crates/atm-http-runtime/src/message_handler.rs:403 | Use one exhaustive match on HttpRouteKind with a generic json::<T>(label, body, Variant) helper, and delete the Option wrappers and the expect calls. | -45/0 |
| atm-phase-bx.31 | message_handler.rs:540 let invalid = /request_kind: &str, source/ {...} | Delete the closure and call invalid_framework_body. | -6/0 |
| atm-phase-bx.32 | client_tail.rs:241 and client.rs:618 ("shared HTTP request has a malformed header") | Add one parse_header(&str) -> Result<(HeaderName, HeaderValue), _> used by both builders. | -15/0 |
| atm-phase-bx.33 | client_tail.rs:99 and client.rs:727 fn transport_for_generation | Keep one generation-keyed reqwest client cache that takes a builder closure, used by both adapters. | -17/0 |
| atm-phase-bx.34 | client.rs:289 pub fn selected_write_transport; callers atm-graft/src/lib.rs:427,:534 (atm/src/composition.rs no longer calls it); boundary_enforcement.rs:2647-2677; test client.rs:1170; re-export lib.rs:117 | Delete the identity function, use async_transport directly in atm-graft, and update the boundary source-string test. | -10/-15 |
| atm-phase-bx.35 | runtime_listener.rs:6-8 (_health: &RuntimeHealth unused); 11 mark_not_ready in runtime_listener.rs, 2 in lib.rs | Remove the per-site mark_not_ready calls and the health params, and mark not-ready once in HttpRuntime::start on any startup error (this fixes the direct-peer bind gap). | -22/15 |
| atm-phase-bx.36 | message_handler.rs:760 | Classify through the typed ReadLaneError cause (downcast the with_cause source) instead of matching the message prefix; a test asserts the wire code and HTTP status are unchanged for each ReadLaneError variant (ADR-061). | 3/10 |
| atm-phase-bx.39 | message_handler.rs:49 and client.rs:54 const REQUEST_ID_HEADER | Keep one pub(crate) constant and import it in the other module. | -1/0 |
| atm-phase-bx.45 | message_handler.rs:91 local(), peer(), :103 peer_socket() | Delete the three constructors and name the enum variants directly. | -12/0 |

.30's helper: `fn json<T: DeserializeOwned>(label: &'static str, body: &[u8], wrap: fn(T) -> ApiRequest) -> Result<ApiRequest, Error>`, with one exhaustive match on HttpRouteKind and no `_` arm. .36 classifies by downcasting the with_cause source to atm_storage ReadLaneError inside atm-http-runtime and adds no new atm-storage API. .34 changes atm-graft and the boundary_enforcement.rs source-string test in the same commit.

## w1_http_routes

Crate: atm-http-runtime. Owned paths: crates/atm-http-runtime/src/hook_registry_routes.rs, crates/atm-http-runtime/src/hook_actions.rs, crates/atm-http-runtime/src/hook_filter.rs, crates/atm-core/src/boundary/cron_scheduler.rs, crates/atm-http-runtime/src/herdr_escalation.rs, crates/atm-http-runtime/src/diagnostics_route.rs, crates/atm-http-runtime/src/herdr_queue_wake/task_pass.rs, crates/atm-http-runtime/src/storage_and_nudge_router.rs, crates/atm-http-runtime/src/peer_connection_pool.rs, crates/atm-daemon-bootstrap/src/replacement_handler.rs. Estimated net production lines: -58. (Merged from the former w1_http_hooks and w1_http_router: same crate, disjoint files, about 58 net removed lines and 10 small findings.)

vertical_rationale: defect/removal fix: the named caller in the second crate changes in the same commit (.38 adds `TriggerDelay::from_secs` in atm-core/src/boundary/cron_scheduler.rs for its atm-http-runtime caller; .46 makes a constructor input required and updates the atm-daemon-bootstrap/src/replacement_handler.rs caller).

| finding | location | fix | est prod/test |
|---|---|---|---|
| atm-phase-bx.37 | hook_registry_routes.rs:203,233,265,294 (4 cron deadline mappings) | Add within_deadline(deadline, op, fut) and admit(ingress, team, identity) helpers and use them on the hook and cron routes. | -25/0 |
| atm-phase-bx.38 | hook_registry_routes.rs:224 | Add a numeric TriggerDelay constructor in atm-core and call it. | 5/5 |
| atm-phase-bx.41 | hook_actions.rs:114 and :167 (run_as roster check) | Extract validate_action_identity(team, identity, command). | -7/0 |
| atm-phase-bx.47 | hook_filter.rs:60 pub fn load (callers only in tests: doctor_hooks.rs:274, hook_actions.rs:417, hook_chains.rs:239, hook_filter.rs tests) | Put load under #[cfg(test)]. | -8/8 |
| atm-phase-bx.40 | herdr_escalation.rs:28 ESCALATION_RECIPIENT_CAP; diagnostics_route.rs:28 pub MAX_DIAGNOSTICS_LIMIT | Use the owning atm-core constants and delete both aliases. | -2/0 |
| atm-phase-bx.42 | herdr_queue_wake/task_pass.rs:488 caller discards result; :502 fn record_task_reminder | Inline write_reminder with if let Err that logs a warning, and delete record_task_reminder. | -10/0 |
| atm-phase-bx.43 | herdr_queue_wake/task_pass.rs:409 if stats.prompted >= HERDR_MAX_PROMPTS_PER_TICK | Delete the redundant second check. | -3/0 |
| atm-phase-bx.44 | storage_and_nudge_router.rs:494 .expect("projection retains runtime status") | Read the fields from the local value before assigning Some(runtime_status). | -5/0 |
| atm-phase-bx.46 | storage_and_nudge_router.rs:252 None => direct_peer_tcp_client(...); bootstrap replacement_handler.rs:373 always sets the shared client | Make the shared direct-peer client a required constructor input, and delete the fallback branch and the with_ builder. | -3/10 |
| atm-phase-bx.48 | peer_connection_pool.rs:592 tokio::time::sleep(interval).await in eviction loop | Sleep until the earliest idle expiry and wake on a Notify when the pool goes from empty to non-empty, in a `tokio::select!` that also includes the shutdown signal, with an SCB-RUNTIME-005 allowance whose reason cites ADR-070. | 0/25 |

.38 adds `TriggerDelay::from_secs(u64) -> Result<TriggerDelay, Error>` beside `TriggerDelay::parse` in crates/atm-core/src/boundary/cron_scheduler.rs (the file that defines `TriggerDelay`) and applies the same bounds as parse. Wave 2 edits boundary/mod.rs and boundary/cron_lifecycle_nudge_emitter.rs only, never cron_scheduler.rs, so the two waves do not overlap on this file.

.46 makes the direct-peer client a required argument of the StorageAndNudgeRouter constructor and updates atm-daemon-bootstrap/src/replacement_handler.rs and the router test fixtures in the same commit. .48's eviction loop sleeps until the earliest idle expiry and wakes on tokio::sync::Notify when the pool goes from empty to non-empty. Its test uses #[tokio::test(start_paused = true)] with time::advance and contains no real sleeps; a second paused-time test asserts that shutdown ends the loop without advancing to the next expiry (ADR-057). The test-util dev-dependency in crates/atm-http-runtime/Cargo.toml is added by w1_manifests (.9 names atm-http-runtime explicitly); this sprint does not edit that manifest.

## Prototype

No prototype branch: every fix above is a removal or local refactor of code that exists at f32c39031. The line budget is the estimate above, and the wave review measures it with sc-lint.
