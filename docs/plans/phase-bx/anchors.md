# Anchors - phase-bx

Constraints captured during planning. Each anchor is a testable statement written by the orchestrator and approved by the user; the user's verbatim words are kept beneath it as provenance. Every anchor is judged at the planning gate and again at the development gate. Edit `anchors.json`, not this file; this file is rendered.

Intent: `docs/plans/phase-bx/intent.md`

| ID | Status | Summary | Stated |
| --- | --- | --- | --- |
| ANC-001 | locked | All atm-core crates move to sc-error: AtmErrorCode becomes one sc_error::error_c | 2026-12-27 |
| ANC-002 | locked | Error classes name what a failure means | 2026-12-27 |
| ANC-003 | locked | No redesign of the daemon, database or HTTP routes | 2026-12-27 |
| ANC-004 | locked | Bump the versions listed: pyo3 "0.30.1" in both wheels, sc-composer >= 1.11.0, s | 2026-12-27 |
| ANC-005 | locked | Every crates.io dependency bumps to latest unless there is a reason not to | 2026-12-27 |
| ANC-006 | locked | Python wheels return ScError values via sc-error-py | 2026-12-27 |

## ANC-001 (ANC-BX-001)

Anchor: Every atm-core crate must use sc_error::Error directly, with all ATM error codes declared once in one sc_error::error_codes! table with wire strings verbatim; the AtmError name is removed, not aliased.

> "we are pursuing a clean maintainable architecture ... what should we do today that is not a redesign of the daemon/database/http routes that move us closer to the sc-runtime design and use of sc-error?"; "we can make minor changes as appropriate."

Said by Rand, phase-bx intake with fenix, 2026-12-27. Status: locked. Version 2.

Summary: All atm-core crates move to sc-error: AtmErrorCode becomes one sc_error::error_c

Scope: phase-bx

Deterministic check to pair with the development gate: rg -w AtmError crates | wc -l == 0; cargo test -p atm-error (154 rows, wire strings equal error-classification.json)

## ANC-002 (ANC-BX-002)

Anchor: CLI exit codes and HTTP statuses must come from atm-core's class tables via sc_error_cli::exit_code and sc_error_http::status_or (default 503), with the 70 value changes in error-classification.md approved as an ADR-061 interface change.

> "is option 1 recommended? is so option 1."

Said by Rand, phase-bx intake with fenix, 2026-12-27. Status: locked. Version 2.

Summary: Error classes name what a failure means

Scope: phase-bx

Deterministic check to pair with the development gate: cargo test -p atm-error (every class covered by ATM_EXIT and ATM_STATUS); pinned exit and status tests in crates/atm and crates/atm-http-runtime match error-classification.json; ADR-061 lists the 70 changes

## ANC-003 (ANC-BX-003)

Anchor: No redesign of the daemon, database or HTTP routes; HTTP error body stays {code,message}; sc-error-http body, sc-error-cli rendering beyond exit codes, sc-runtime daemon/cron/sqlite replacement are out of scope.

> "I expect we will replace daemon, cron and sqlite w/ sc-runtime in the future, not today, not in this phase."

Said by Rand, phase-bx intake with fenix, 2026-12-27. Status: locked. Version 2.

Summary: No redesign of the daemon, database or HTTP routes

Scope: phase-bx

Deterministic check to pair with the development gate: cargo test -p agent-team-mail-http-runtime openapi_surface unchanged; HttpErrorBody serialises exactly {code,message}; git diff shows no route, schema or daemon lifecycle change

## ANC-004 (ANC-BX-004)

Anchor: The manifests must declare pyo3 "0.30.1" in both wheels, sc-composer >= 1.11.0 and sc-error >= 0.2.2.

> "we should upgrade to latest py03"; "yes, we should bump the versions listed."

Said by Rand, phase-bx intake with fenix, 2026-12-27. Status: locked. Version 2.

Summary: Bump the versions listed: pyo3 "0.30.1" in both wheels, sc-composer >= 1.11.0, s

Scope: phase-bx

Deterministic check to pair with the development gate: rg 'pyo3|sc-composer|sc-error' Cargo.toml crates/*/Cargo.toml shows exactly these floors; cargo metadata resolves

## ANC-005 (ANC-BX-005)

Anchor: Every crates.io dependency bumps to latest unless there is a reason not to; toolchain and rust-version to 1.101.0. Floors only. Done as its own wave, with a ulid stored-ID compatibility test and a schema-reviewer pass on rusqlite.

> "we should also review all dependencies from crates.io and bump them as well unless there is a reason not to. cargo up to 1.101+"; "2. yes".

Said by Rand, phase-bx intake with fenix, 2026-12-27. Status: locked. Version 2.

Summary: Every crates.io dependency bumps to latest unless there is a reason not to

Scope: phase-bx

Deterministic check to pair with the development gate: cargo update --dry-run and cargo outdated report no unexplained newer crates.io version (exceptions listed in dependency-bumps.md); rust-toolchain.toml and rust-version are 1.101.0; ulid_v3_round_trips_v1_stored_ids passes

## ANC-006 (ANC-BX-006)

Anchor: Python wheels must return ScError values through sc-error-py and define no local conversion; atm-core must contribute IntoPyReturn and assert_sc_error upstream under REQ-SEP-0005 (pyr D67).

> "I expect you will want to use/contribute to sc-error-py"; "I would expect that we have macros and/or helper functions defined that support py03 interop with sc-error"; "if there are any gaps you need for atm-core that make sense in the shared library please identify and request."

Said by Rand, phase-bx intake with fenix, 2026-12-27. Status: locked. Version 2.

Summary: Python wheels return ScError values via sc-error-py

Scope: phase-bx

Deterministic check to pair with the development gate: rg 'create_exception|fn .*-> PyErr|PyErr::new' crates/atm-query-python crates/atm-graft-python finds nothing (no local exception type or error-to-PyErr conversion; pyo3 PyResult from object construction stays); wheel tests call assert_sc_error

## Quality screen (2026-12-27, recorded in each anchor's `screen` field in anchors.json)

Screen: `jev_judge.py lint` is clean for all six; each quote is Rand's verbatim intake wording; each anchor is one obligation with a deterministic check. Live Jev rubric not run: DECIDR.CONFIG (no project/phase configured in this worktree); run it when configured.

| ID | Single | Testable by | Verbatim | Verdict |
| --- | --- | --- | --- | --- |
| ANC-001 | error type and its one code table; AtmError name removed (decision atm-phase-bx.decision-atmerror-shape) | `rg -w AtmError crates` empty; atm-error 154-row test | yes | pass |
| ANC-002 | outputs come from the class tables; the 70-value approval is the table content (Rand: option 1) | table-coverage test; pinned exit/status tests | yes | pass |
| ANC-003 | one prohibition: no redesign | openapi_surface and HttpErrorBody tests unchanged | yes | pass |
| ANC-004 | three version floors in the manifests | manifest grep, cargo metadata | yes | pass |
| ANC-005 | every dependency and toolchain current | cargo outdated, rust-version, ulid test | yes | pass |
| ANC-006 | Python errors cross as ScError via sc-error-py | no local PyErr conversion; assert_sc_error | yes | pass |
