# Phase bx: upstream facts, rulings and scope (2026-12-27)

Everything here came from ATM messages with pyr@run (sc-runtime / sc-error architect) and Rand's answers. Message ids are cited so each line can be checked.

## sc-error-py (pyr 01MAWEX1EZ9R5Z37CE7RX1VRZ6)
- Crate sc-error-py, crate-type rlib, no wheel of its own; atm-query-python and atm-graft-python depend on it and call `register(module)` on their #[pymodule].
- Frozen pyo3 class `ScError` (module sc_error): getters code, class_, severity, message, hints, details; to_json(); from_json(text). Failures are RETURNED as ScError values, not raised (REQ-SEP-0003).
- pyo3 "0.30.1" (= ^0.30.1); version tracks sc-error in lockstep. Built in sc-runtime phase m wave 1 (bead run-phase-m.6), published from randlee/sc-error.

## Python helpers (pyr D67, 01MAWEZA8VBD72WSVJYMZJ4D88)
- Not in run-phase-m.6. atm-core may contribute to randlee/sc-error after .6 lands (branch off develop, PR to develop, Rand merges).
- Record REQ-SEP-0005 first (req-author, Jev-approved), sent to pyr before coding.
- Shape: sealed trait `IntoPyReturn` on `Result<T, E>` (T: IntoPyObject, E: Into<sc_error::Error>), `fn into_py_return(self, py) -> PyResult<PyObject>`; Ok -> T, Err -> ScError; PyErr only if building the object fails. Test helper `assert_sc_error(obj, code, class_)` behind a `testing` feature. No attribute macro (needs a later record and an observed need).

## sc-error direction (pyr 01MAWFHRJ7V4K0FQ0RF1KDHYH4)
- sc-error replaces sc-command's OpError/ErrorKind in sc-runtime (phase m, beads run-phase-m.8..22).
- Classes name what a failure means. Each adapter maps class -> output through a caller-supplied table with defaults (REQ-SEH-0002 http, REQ-SEC-0002 cli). No per-code overrides; ask pyr with the case if a class table can't express something.
- MSRV 1.94.1 is set in randlee/sc-error.
- Records: randlee/sc-runtime plan/phase-m + integrate/phase-m (plan PR #556), docs/sc-error-*/requirements.md, docs/plans/phase-m/decisions.md.

## atm-core review of sc-error wave/phase-m-1 @ 34cb5b3 (fenix 01MAWVJNFBH909T78479Y3A3EH, 01MAWVJXHB471NXVM5C3RCP4M5)
- Blocker on atm-core's side: wheels on pyo3 0.29 vs sc-error-py 0.30.1 (pyo3-ffi links=python). atm-core bumps to 0.30.1.
- Workable in atm-core: class-only mapping; no serde Deserialize/PartialEq on Error (keep own wire structs, compare by code); recovery text becomes hints; is_validation becomes a class check.

## Accepted for sc-error 0.2.2 (pyr D79/D80, 01MAWVMPDFZW1CTXFJW8GWJZ4D, 01MAWVT4MEWKP178VDDJXC4962)
- `Error::is(code)`, `Error::class_is(class)` (REQ-SER-0002); still no PartialEq.
- Feature `serde`: Serialize only, = to_json sc-error/1 document (REQ-SER-0003). Deserialize declined; read documents via sc-error-http ErrorDocument.
- `sc_error_http::status_or` / `status_for_class_or(.., default: u16)` (REQ-SEH-0007); unmapped stays 500 without a default.
- `sc_error_cli::report_exit(..) -> ExitCode` (REQ-SEC-0005).
- abi3-py311 CI build of sc-error-py.
- Kept: pyo3 "0.30.1" (already any 0.30.x; >=0.30 would admit breaking 0.31); class-only mapping; no serde/Eq by default.
- Records: sc-runtime PR #560, sc-error PR #4. Target 0.2.2.

## Wave order (fenix, from the anchors)
1. Dependency bumps + toolchain 1.101.0 (no external blocker).
2. sc-error migration + class tables (blocked on sc-error 0.2.2 published).
3. Python wheels on sc-error-py + REQ-SEP-0005 contribution (blocked on that release).

## Out of scope (ANC-BX-003)
- HTTP error body as sc-error/1 (HttpErrorBody {code,message} is governed and stays).
- sc-command envelopes on routes; sc-storage, sc-cron, sc-runtime daemon/config/transport replacement.
- No beads, decision beads or records for future sc-runtime adoption.

## Known gap
- `.sc/hexide/context.md` does not exist in atm-core; hexide-bd-planning Step 1 expects it.

## Pre-publish review (pyr 01MAWYERSZ8DW88VHXCXN0TR1Q)
- When the D80 APIs land on sc-error wave/phase-m-2, pyr asks fenix for a quick review against atm-core needs before 0.2.2 publishes.
- Reviewed f491c54 (fenix): no blocking gaps. atm-core uses sc_error_cli::exit_code + ExitCode::from (report_exit renders to stderr). Serialize byte order differs from to_json without serde_json preserve_order; reported to pyr.

## Standard classes in atm-core's table (pyr, sc-error @ 16cdb8f)
- atm-core's `error_codes!` redeclares ARGUMENT and INTERNAL in its `classes { }` block (an undeclared class is rejected). Class identity is the wire name, so `class_is`, the exit and status tables and the JSON `class` field treat them as sc-error's standard classes. Names spelled exactly.
