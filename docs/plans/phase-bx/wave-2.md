# Phase bx wave 2 design: sc-error migration

Wave design for `plan.toml` wave 2 (`plan-wave-design`). Evidence: `error-classification.md`/`.json` (154 codes, 15 classes, tables, 70 approved changes), `upstream-and-scope.md` (sc-error 0.2.2 API). Anchors ANC-001, ANC-002, ANC-003. Records: ADR-061 (amended by w2_codes). Decision: `atm-phase-bx.decision-atmerror-shape` (closed): code uses `sc_error::Error` directly; codes are `error_codes!` constants; the `AtmError` name and any `AtmErrorExt`/alias are removed, never aliased; only constructors that add domain meaning remain, as plain functions in `atm-error`. Decision `atm-phase-bx.decision-error-record` (closed): ADR-061 is amended in w2_codes and must pass judge-jev before merge.

Every module section below is cited by its bead (`Design: docs/plans/phase-bx/wave-2.md#<bead id>`). Sprint record lists are in `plan.toml` (`[[wave.sprint]]`).

Common to every consumer bead: the `AtmError` to `sc_error::Error` rename is mechanical and compiler-checked. Replace `AtmError` with `sc_error::Error`, `AtmErrorCode::X` with the constant named by its wire string, for example `atm_error::ATM_MEMBER_NOT_FOUND` or `atm_error::REMOTE_DELIVERY_UNCONFIRMED` (rows whose name would collide use a `wire` clause), `e.code() == AtmErrorCode::X` with `e.is(<that constant>)`, `e.remediation()`/recovery text with `e.fields().hints`, `with_cause(c)` with `with_source(..)`. No `PartialEq` on `Error`: compare by `is(code)`. Net line budgets are production lines only; the rename itself is line-neutral.

Not compiler-checked, so every consumer applies these exactly: AtmError Display, `to_string()`, `into_message()` and `message()` where the text reaches a user, a log field or stderr become `atm_error::render(&e)` (sc_error::Error's Display omits hints); `detail()` becomes `e.fields().message`; `remediation()` becomes `e.fields().hints.join("; ")`; a struct that holds `Error` or `Option<Error>` and derives PartialEq drops PartialEq and its tests compare with `is(code)`; a field typed `AtmErrorCode` becomes `sc_error::Code` with `#[serde(with = "atm_error::code_serde")]` (or `::option`); a `match`/`matches!` over codes becomes `is()` or an atm-error predicate. Tests that assert recovery text inside `.message()` port to `render()`. A dependent adds `sc-error` and `atm-error` to its own crate `Cargo.toml` only; the root `Cargo.toml` belongs to w2_codes.

Order and validation: edges follow the Cargo normal/build dependency graph, because with no alias a crate compiles only after every workspace crate it compiles against returns `sc_error::Error`. Critical path 8 dev beads (codes, storage, core, runtime, obs, rts, bootstrap, cli/daemon), widest level 6. This depth is the cost of the closed no-alias decision. Beads whose crate dev-depends on a later bead's crate (core, runtime, http, cron, graft, cli) validate `cargo clippy -p <crate> --lib -- -D warnings` (`--bins` for atm) at their own head; the wave's quality review runs `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.

## w2_codes (atm-error)

Delivers every code, class, table and domain constructor the other beads consume. All of it lives in `crates/atm-error/src` (replace `error_codes.rs`; `lib.rs` re-exports).

```rust
// codes.rs: 154 rows, wire string verbatim. The constant is named by its wire string
// (ATM_CONFIG_HOME_UNAVAILABLE, REMOTE_DELIVERY_UNCONFIRMED, TEMPLATE_CONTENT_NOT_UTF8 ...);
// no code enum. ARGUMENT and INTERNAL are sc-error standard classes. error_codes! rejects an
// undeclared class, so they are redeclared here, spelled exactly; class identity is the wire
// name, so class_is, ATM_EXIT/ATM_STATUS and the JSON class field treat them as sc-error's
// standard classes, not second classes (pyr, sc-error @ 16cdb8f).
sc_error::error_codes! {
    classes { ARGUMENT, INTERNAL, NOT_FOUND, CONFLICT, PERMISSION, CONFIG, RUNTIME, STORE, FILE_REFERENCE,
              OBSERVABILITY, SERIALIZATION, TIMEOUT, OUTCOME_UNKNOWN, DEPENDENCY, ADVISORY }
    // Rows with domain values take them as macro params, so the generated constructor
    // is the domain constructor (message and hint use {param}); other rows take `detail`.
    ATM_AGENT_NOT_FOUND(agent, team) => NOT_FOUND, Error,
        "agent '{agent}' was not found in team '{team}'",
        "add it with `atm teams add-member {team} {agent}`";
    ATM_MAILBOX_LOCK_TIMEOUT(path) => TIMEOUT, Error,
        "timed out waiting for mailbox lock on {path}", "<current catalog recovery text>";
    // ... one row per code in error-classification.json; hint = current error_catalog.rs recovery text
}

// tables.rs
pub const ATM_EXIT: &sc_error_cli::ExitTable = &[ /* exactly error-classification.md Tables */ ];
pub const ATM_STATUS: &sc_error_http::StatusTable = &[ /* exactly error-classification.md Tables */ ];
pub const VALIDATION_CLASSES: &[sc_error::Class] = &[ARGUMENT, NOT_FOUND, CONFLICT, PERMISSION];

// plain functions that add meaning no row can express (the only non-generated constructors)
pub fn json_error(source: impl std::fmt::Display) -> sc_error::Error;  // ATM_SERIALIZATION_FAILED "json error: {source}"; replaces From<serde_json::Error>
pub fn toml_error(source: impl std::fmt::Display) -> sc_error::Error;  // ATM_CONFIG_PARSE_FAILED "toml error: {source}"; replaces From<toml::de::Error>
pub fn observability_bootstrap(detail: impl std::fmt::Display) -> sc_error::Error; // row ATM_OBSERVABILITY_BOOTSTRAP_FAILED is declared hint-free; this attaches exactly one hint: the prefix-specific one (retained log dir, log file, ATM_LOG) or today's fallback text
pub fn code_from_wire(wire: &str) -> Option<sc_error::Code>;            // ALL.iter().find(|c| c.wire() == wire)
pub fn render(error: &sc_error::Error) -> String;  // today's AtmError Display: message, then "\n  Recovery: <hint>" per hint
pub fn is_delivery_uncertain(code: sc_error::Code) -> bool; // replaces graft-python DELIVERY_UNCERTAIN_CODES and per-crate matches!
pub const DAEMON_USAGE_EXIT_CODES: &[sc_error::Code] = &[ /* exactly today's is_validation() codes + CONFIG_PARSE_FAILED, CONFIG_HOME_UNAVAILABLE, DAEMON_SERVING_STATE_REJECTED */ ];

// code_serde.rs: one shared serde shape for the ~25 types that embed a code today
// (DoctorFinding.code, CronFailure/CronFailureKey, send outcome code, observability error_code,
// herdr last_error_code, task_state code ...). Serializes the exact wire string; deserializing an
// unknown wire string is a serde error naming the string. Used as #[serde(with = "atm_error::code_serde")]
// and #[serde(with = "atm_error::code_serde::option")]. sc_error::Code is Copy/Eq/Hash, so those derives stay.
pub mod code_serde { pub fn serialize<S>(..); pub fn deserialize<'de, D>(..); pub mod option { .. } }

// wire.rs: the atm-owned wire shape that replaces Serialize/Deserialize on AtmError
#[derive(Serialize, Deserialize)]
pub struct ErrorWire { pub code: String, pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cause: Option<String> }
impl ErrorWire {
    pub fn of(error: &sc_error::Error) -> Self;   // message = render(error); cause = first source's to_string(); bytes on the wire and in CLI text are unchanged
    pub fn into_error(self) -> Result<sc_error::Error, UnknownAtmErrorCode>;
    // splits message at the first "\n  Recovery: ": the part before becomes the error message, each
    // following Recovery line becomes a hint unless it equals a hint the row already carries, so
    // render(into_error(w)) and of(into_error(w)) reproduce w byte for byte (same-version row text; a local row hint that differs is dropped when the
    // message already carries a Recovery line); cause is restored with
    // with_source(cause string)
}
pub struct UnknownAtmErrorCode(pub String);
```

Tests: `uncovered_classes(ATM_STATUS, CLASSES)` and `uncovered_classes(ATM_EXIT, CLASSES)` equal exactly the documented defaulting classes; wire strings equal `error-classification.json`; class per row equals the json; for each hint shape (static row hint, placeholder hint, hint-free row, extra `with_hint`, context-prefixed message, with cause) `of -> JSON -> into_error -> of` is the identity, its JSON equals today's AtmError serialization, and `render` equals today's AtmError Display; `observability_bootstrap` renders exactly one `Recovery:` line for each of its four detail cases; `code_serde` round-trips every row and rejects an unknown string; `is_delivery_uncertain` matches today's DELIVERY_UNCERTAIN_CODES set; `empty_hints` is empty except rows documented as hint-free.

Value test (table-driven, deterministic, no timing): one test loads `error-classification.json` (`include_str!`) and for each of the 154 codes asserts `sc_error_cli::exit_code(&row_error, ATM_EXIT)` equals `exit_new` and `sc_error_http::status_or(&row_error, ATM_STATUS, 503)` equals `status_new`, so a wrong table entry fails here, and asserts the row count is exactly 154 (no code skipped).

Docs: `docs/atm-error-codes.md` gains a class column. `docs/adr/ADR-061-governed-interface-schema-versioning.md` is amended with the 70 approved value changes (quote Rand, ANC-002) and the sentence that exit and status values now derive from class tables; the amendment must pass judge-jev before this bead merges. atm-core has no `.raptor` config: this bead adds the minimal config Raptor needs to load ADR-061 (it rejects the 3-digit id without it) so judge-jev can run; nothing else in `.raptor` is written.

Closure: the dev bead closes at the pushed head of the `crates/atm-error` code, which is all the dependents wait for. judge-jev on the ADR-061 amendment, `docs/atm-error-codes.md` and `.raptor` runs against that head; its PASS is required before the wave PR merges, not before dependents start.

Workspace `Cargo.toml` (and `Cargo.lock`) `[workspace.dependencies]` gains `sc-error`, `sc-error-cli`, `sc-error-http` floors `>= 0.2.2` (this bead is their only owner); `atm-error/Cargo.toml` uses them.

Budget `-50` production; the value test (about 40 lines) is test code and counted separately.

## w2_storage (atm-storage)

Deletes the error type; becomes a consumer.

```rust
// removed: crates/atm-storage/src/error.rs, error_catalog.rs, error_codes.rs (and their `pub use` lines in lib.rs)
// every other module: use sc_error::Error; use atm_error::*;
```

Constructors that were wrappers become the generated row constructors (`atm_error::atm_agent_not_found(agent, team)`). The splice/re-split of `"\n  Recovery: "` (`detail()`, `remediation()`, `with_context`) is deleted: context is `Error::with_message`/`with_hint`. Port tests that asserted `.message()` containing recovery text to `fields().hints`. Budget `-900`: `error.rs` production 556 lines, `error_catalog.rs` 363, `error_codes.rs` 5, minus a small number of added `map_err(atm_error::json_error)` sites.

## w2_rusqlite, w2_core, w2_runtime, w2_cron, w2_minor, w2_herdr, w2_obs, w2_client, w2_peertls, w2_tlsinterop, w2_rts, w2_sqlserver, w2_graft_py, w2_query_py

<a id="w2_rusqlite"></a><a id="w2_runtime"></a><a id="w2_cron"></a><a id="w2_minor"></a><a id="w2_herdr"></a><a id="w2_obs"></a><a id="w2_client"></a><a id="w2_peertls"></a><a id="w2_tlsinterop"></a><a id="w2_rts"></a><a id="w2_sqlserver"></a><a id="w2_graft_py"></a><a id="w2_query_py"></a>

Mechanical rename per the common rules, one crate per bead. Delivered signatures: none new; public fns now return `Result<_, sc_error::Error>`. Per-module specifics:

- <a id="w2_core"></a>w2_core (atm-core): `atm_core::error` module (the `AtmError` re-export) is deleted; callers import `sc_error::Error`. `remediation()` users (doctor/mod.rs, doctor/report.rs findings, `read/render.rs`, `send_to.rs`) use `fields().hints.join("; ")`. Budget `0`.
- w2_rusqlite (atm-storage-rusqlite): `AtmError::...` conversions from rusqlite errors become the matching `atm_error` row constructors. Schema, migrations, `user_version` unchanged. Budget `0`.
- w2_client (atm-daemon-client): deserialize `{code,message}` bodies with `atm_error::ErrorWire` then `into_error()`. Budget `0`.
- w2_runtime, w2_cron, w2_minor (atm-graft), w2_herdr, w2_obs: `is()` comparisons and constructor imports only. Budget `0` each.
- w2_peertls (peer-tls), w2_tlsinterop (atm-peer-tls-interop), w2_rts (atm-runtime-test-support), w2_sqlserver (atm-storage-sqlserver-proof): they name `AtmError` and fail to compile without it; same rename. Budget `0`.
- w2_graft_py (atm-graft-python), w2_query_py (atm-query-python): rename; graft's DELIVERY_UNCERTAIN_CODES becomes `atm_error::is_delivery_uncertain`. The local PyErr conversion stays until wave 3 replaces it (ANC-006). Budget `0`.

## w2_arch (atm-architecture)

Source-text tests in `tests/boundary_enforcement.rs` read files this wave deletes; they fail at run time, not compile time. Each keeps its invariant with a new assertion:
- the registry tests (neutral registry, no-duplicate-registry, which read deleted `error_codes.rs` files): one assertion, `crates/atm-error/src/codes.rs` holds the only `error_codes!` invocation in the workspace.
- the single-literal test is deleted with the `AtmError` type it guarded.
- the peer-wire codes test: every peer-wire code string is a row in `codes.rs`.
- the `AtmErrorKind` forbidden-name entry stays unchanged (the compiler rejects the deleted names).
These are workspace-wide scans that pass only once every consumer bead has landed, so the bead validates `cargo clippy -p atm-architecture --all-targets` and its grep; `cargo test -p atm-architecture` runs in the wave quality review's `cargo test --workspace`. The grep excludes the forbidden-name list itself. Budget `0`.

## w2_template (atm-template-sc-compose)

Maps `sc_composer >= 1.11.0` errors to declared rows in `src/lib.rs`; codes verbatim.

```rust
fn adapt(error: sc_composer::ComposeError) -> sc_error::Error;      // one arm per variant -> atm_error::ATM_TEMPLATE_* / TEMPLATE_* row
fn adapt_validation(error: sc_composer::ValidationError) -> sc_error::Error; // same; if sc-composer 1.11 already carries an sc_error::Error, map its code to the atm row by wire string
```

Existing constructors `template_variable_resolution_failed`, `template_render_verification_failed`, `template_json_escape_migration_required` and `template_include_unresolved` become rows with the cause attached via `with_source`. Test: every mapped variant. Budget `+10`.

## w2_http (atm-http-runtime)

```rust
// message_handler.rs
fn error_response(error: &sc_error::Error) -> (StatusCode, HttpErrorBody) {
    let status = StatusCode::from_u16(sc_error_http::status_or(error, atm_error::ATM_STATUS, 503))
        .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    let wire = atm_error::ErrorWire::of(error);
    (status, HttpErrorBody { code: wire.code, message: wire.message })   // existing governed body {code,message}
}
```

Delete `is_validation` and the `LocalHttp*` matches. Update `error_response_maps_hook_codes_to_400_and_503` to the table values. Never `sc_error_http::response` (it changes the body).

Changed-status tests call the real `error_response` (no mock, no server, no timing) and assert both the status and the unchanged `HttpErrorBody` `{code,message}` (code is the wire string, message is `render(error)`, no other field). One case per changed group, status old 503 and new 400: ARGUMENT `ATM_IDENTITY_UNAVAILABLE`, CONFLICT `ATM_IDENTITY_CONFLICT`, NOT_FOUND `ATM_MEMBER_NOT_FOUND`, PERMISSION `ATM_PEER_AUTHENTICATION_FAILED`; plus one unchanged case (a CONFIG code stays 503). The 154-code value assertions live in w2_codes. Budget `-15` production; about 50 test lines counted separately.

## w2_cli (atm)

```rust
// main.rs
std::process::ExitCode::from(sc_error_cli::exit_code(&error, atm_error::ATM_EXIT))
```

Delete `exit_code_for_atm_error` (lines 106-219). Never `report_exit`: it renders to stderr in sc-error's format; atm prints its own: message, then each hint on a line `  Recovery: <hint>` so stderr text is unchanged. Non-`Error` anyhow errors stay exit 1. Update the pinned tests (`hook_and_cron_codes_map_to_documented_exit_codes`, `exit_code_categories_map_to_distinct_values`, main.rs:1061, 1428-1434, 1457-1465) to the class table (53 approved exit changes). Budget `-60`.

## w2_daemon (atm-daemon)

```rust
fn replacement_exit_code(error: &sc_error::Error) -> u8 {
    // unchanged values: 64 if atm_error::DAEMON_USAGE_EXIT_CODES contains the code; 70 for ATM_DAEMON_UNAVAILABLE; else 1
}
```

Tests one per branch. Daemon exit values do not change: they are not in the 70 approved changes, so the code list is today's set, not a class rule. Budget `0`.

## w2_bootstrap (atm-daemon-bootstrap)

Rename plus `is()` comparisons. `atm-daemon-benchmark.rs:524` predicate becomes `atm_error::DAEMON_USAGE_EXIT_CODES.iter().any(|c| e.is(*c))` (today's set, unchanged). Budget `0`.
