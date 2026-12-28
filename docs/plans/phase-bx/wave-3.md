# Phase bx wave 3 design: Python wheels on sc-error-py

Wave design for `plan.toml` wave 3 (`plan-wave-design`). Evidence: `upstream-and-scope.md` ("sc-error-py", "Python helpers"). Anchor ANC-006. Records: REQ-SEP-0005 (written by w3_sep_record in randlee/sc-error; it does not exist in atm-core's records until then). Blocked on sc-runtime `run-phase-m.6` and the sc-error release containing the helpers.

Every bead cites its section as `Design: docs/plans/phase-bx/wave-3.md#<bead id>`.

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

Depend on `sc-error-py` (floor = release with the helpers); call `sc_error_py::register(m)` in `#[pymodule]`; every fallible `#[pyfunction]` returns `result.into_py_return(py)`. Delete the local to-PyErr function and exception type (query lib.rs:120-135, graft lib.rs:68-92). Tests use `assert_sc_error`. No local conversion (ANC-006). Budgets: query `-20`, graft `-30`.
