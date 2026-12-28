# Phase bx wave 3 design: Python wheels on sc-error-py

Wave design for `plan.toml` wave 3 (`plan-wave-design`). Evidence: `upstream-and-scope.md` ("sc-error-py", "Python helpers"). Anchor ANC-006. Records: REQ-SEP-0005 (written by w3_sep_record in randlee/sc-error; it does not exist in atm-core's records until then). Blocked on sc-runtime `run-phase-m.6` and the sc-error release containing the helpers.

Every bead cites its section as `Design: docs/plans/phase-bx/wave-3.md#<bead id>`.

## Where the sc-error beads run

w3_sep_record and w3_sep_code work in randlee/sc-error, not in atm-core: branch `feature/sep-0005-py-helpers` off sc-error `develop`, worktree `/Users/randlee/github/sc-error-worktrees/feature/sep-0005-py-helpers`, PR to sc-error `develop`, validated there with `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`. They are not layers of atm-core's wave/phase-bx-3 stack. The release that contains the helpers is cut by the sc-error owners (pyr, Rand merges); gate `atm-phase-bx.gate-sc-error-py-helpers` closes only when that version is on crates.io, and its close reason records the version, which becomes the `sc-error-py` floor of w3_query_py and w3_graft_py.

## w3_sep_record (sc-error)

Write REQ-SEP-0005 with req-author (Jev PASS) on a branch off randlee/sc-error `develop`; send to pyr@run before coding.

```rust
pub trait IntoPyReturn: sealed::Sealed {
    fn into_py_return(self, py: Python<'_>) -> PyResult<PyObject>;
}
// impl for Result<T, E> where T: IntoPyObject, E: Into<sc_error::Error>; Ok -> T, Err -> ScError, PyErr only if object construction fails
#[cfg(feature = "testing")]
pub fn assert_sc_error(obj: &Bound<'_, PyAny>, code: &str, class_: &str);
```

## w3_sep_code (sc-error)

Implement the record as written; tests for Ok, Err and construction failure; PR to randlee/sc-error `develop` (Rand merges).

## w3_query_py, w3_graft_py (atm-query-python, atm-graft-python)

<a id="w3_query_py"></a>

Depend on `sc-error-py` (floor = release with the helpers); call `sc_error_py::register(m)` in `#[pymodule]`; every fallible `#[pyfunction]` returns `result.into_py_return(py)`. Delete the local to-PyErr function and exception type (query lib.rs:120-135, graft lib.rs:68-92). Tests use `assert_sc_error`. No local conversion (ANC-006). Python callers see a changed contract: fallible functions return an `ScError` value instead of raising the wheel's exception; each wheel's README states this. Budget: query `-20`.

<a id="w3_graft_py"></a>Graft specifics (ANC-006: no local error-to-Python conversion and no local exception type):
- `AtmToolError` stays as the tool-host JSON projection, built from an `ScError`: `code` and `message` from it, `recovery` = its hints joined with "; ", `layer` unchanged ("native_client"). `from_native_error` reads the `ScError`, not PyErr attributes.
- `recovery.rs` and `with_daemon_recovery` decide retry from the error's code and class (`atm_error::is_delivery_uncertain`, `class_is`); `DaemonRecovery::Failed { error, refresh_error }` hold `sc_error::Error`, not PyErr.
- `poisoned_lock_error` returns an `sc_error::Error` (returned to Python as `ScError` via `into_py_return`).
- `python_callback_error` (a Python callback's exception turned into an `sc_error::Error`) is the one remaining PyErr use and is the opposite direction; it is not a local error conversion in ANC-006's sense. The `tool_types.rs` test that builds a `PyErr::new::<PyException,_>` is rewritten to build an `ScError`.
- Expected result of the ANC-006 check `rg 'PyErr|create_exception'` over both wheels after this bead: only `python_callback_error` and the `PyResult` return types pyo3 requires.
Budget: graft `0` (exception path removed, projection and recovery classification rewritten).
