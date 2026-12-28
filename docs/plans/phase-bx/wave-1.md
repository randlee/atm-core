# Phase bx wave 1 design: dependency bumps

Wave design for `plan.toml` wave 1 (`plan-wave-design`). Evidence: `dependency-bumps.md`/`.json` (57 dependencies, the 16 breaking ones, toolchain 1.101.0 warnings). Anchors ANC-004, ANC-005. Records: ADR-061 (rusqlite is a governed schema; no schema change). Decision `atm-phase-bx.decision-pyo3-wave`: pyo3 0.30.1 lands here (Rand: "wave 1").

Every bead cites its section as `Design: docs/plans/phase-bx/wave-1.md#<bead id>`. Floors only, never `=` pins. No public item changes in this wave.

## w1_manifests (workspace)

Edits manifests only: `rust-toolchain.toml` channel and `rust-version` 1.101.0; delete `package.homepage` from the 22 crate manifests; raise every row of `dependency-bumps.md` to its latest floor (opentelemetry/sc-observability/tonic pins become floors; `sc-composer`/`sc-sha` 1.11.0; sc-error is NOT added here). `cargo update`; `Cargo.lock` committed. Crate beads below fix the compile breaks.

## w1_storage (atm-storage)

Port call sites for base64 0.23, getrandom 0.4, sha2 0.11, toml 1, ulid 3, x509-parser 0.18; `fetch_update` to `try_update`. New test:

```rust
#[test]
fn ulid_v3_round_trips_v1_stored_ids() {} // fixed literal ULID strings captured from a v1-written store parse and Display byte-identically
```

## w1_rusqlite (atm-storage-rusqlite)

Port ~190 rusqlite call sites to 0.44. Schema, migrations and `user_version` unchanged. Report the bundled SQLite version old and new for the wave's `schema-review-rusqlite` bead.

## w1_template (atm-template-sc-compose)

Port base64 0.23 (tests), sc-composer and sc-sha 1.11.0 call sites and any 1.101.0 warnings. If the crate compiles unchanged, the bead closes with that evidence.

## Remaining crate beads

w1_core, w1_http, w1_bootstrap, w1_cli, w1_cron, w1_obs, w1_graft, w1_runtime, w1_rts, w1_arch, w1_peertls, w1_tlsinterop: port only the bumped call sites named in each bead. w1_query_py and w1_graft_py set pyo3 `"0.30.1"` and port the pyo3 0.30 API (both wheels). Behaviour and public items unchanged; the governed HTTP surface (`openapi_surface` tests) passes unchanged.

## Order and validation

Edges follow the Cargo normal/build dependency graph (`cargo metadata`): a crate bead waits for the beads of the workspace crates it compiles against. Critical path 8 dev beads, widest level 5. atm-core, atm-runtime, atm-http-runtime, atm-cron, atm-graft and atm dev-depend on crates ported later (atm-runtime-test-support, atm-graft), so those beads validate `cargo clippy -p <crate> --lib -- -D warnings` (`--bins` for atm) at their own head; the wave's quality review runs `cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`. w1_manifests validates `cargo metadata` and `cargo update --dry-run`.
