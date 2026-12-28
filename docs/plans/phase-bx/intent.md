# Phase bx intent

Move atm-core closer to the sc-runtime design and onto sc-error without redesigning the daemon, database or HTTP routes (ANC-001, ANC-003), and bring every dependency and the toolchain current (ANC-004, ANC-005). Ships as atm 1.9.0.

1. Wave 1: crates.io dependency bumps (floors only), toolchain and rust-version 1.101.0, pyo3 0.30.1 (Rand: "wave 1"), ulid stored-ID compatibility test, schema-reviewer pass on rusqlite.
2. Wave 2: AtmErrorCode as one sc_error::error_codes! table with verbatim wire strings; AtmError becomes sc_error::Error; CLI exit and HTTP status come from class tables (ANC-002). Starts when sc-error 0.2.2 is published.
3. Wave 3: Python wheels return ScError values through sc-error-py; IntoPyReturn and assert_sc_error contributed upstream under REQ-SEP-0005 (ANC-006).

Plan: plan.toml. Upstream rulings, API and out-of-scope list: upstream-and-scope.md. Classes and tables: error-classification.md. Dependency audit: dependency-bumps.md.
