# Phase bx dependency bumps

Audited at 15db22117 on 2026-12-27. Latest = crates.io `max_stable_version` (prereleases ignored). `n`/`d` = normal/dev. Call sites = grep lines/files of `<crate>::` (and `#[py*]`, `#[serial]`) under `crates/`. Policy: floors only, no `=` pins.

Toolchain: `rust-toolchain.toml` channel and `Cargo.toml` `rust-version` 1.94.1 -> 1.101.0. No latest release needs an MSRV above 1.101 (highest: parking_lot 0.13 at 1.95, sc-* at 1.94.1). Nothing in the set is yanked.

| dep | declared in | current | latest | breaking? | bump? | reason/notes | call sites if breaking |
|---|---|---|---|---|---|---|---|
| anyhow | workspace + agent-team-mail(n):^1.0 | ^1.0 | 1.0.105 | no | yes |  |  |
| async-trait | workspace + agent-team-mail(n):^0.1; agent-team-mail-core(n):^0.1; atm-cron(n):^0.1; atm-daemon-bootstrap(n):^0.1; atm-graft(n):^0.1; atm-http-runtime(n):^0.1; atm-runtime(n):^0.1; atm-runtime-test-support(n):^0.1; atm-storage(n):^0.1; atm-storage-rusqlite(n):^0.1 | ^0.1 | 0.1.95 | no | yes |  |  |
| axum | workspace + atm-http-runtime(n):^0.8 | ^0.8 | 0.8.9 | no | yes | Governed HTTP surface; already latest 0.8.x. |  |
| base64 | workspace + agent-team-mail-core(n):^0.22; atm-http-runtime(n):^0.22; atm-storage(n):^0.22; atm-storage-rusqlite(n):^0.22; atm-template-sc-compose(d):^0.22 | ^0.22 | 0.23.1 | yes | yes | hyper-util already uses 0.23; reqwest 0.12/tonic/pem still on 0.22 so dup stays unless those move too (not verified). | 34 lines/8 files |
| cargo_metadata | workspace + atm-architecture(d):^0.23 | ^0.23 | 0.23.1 | no | yes |  |  |
| chrono | agent-team-mail(n):^0.4; agent-team-mail-core(n):^0.4; atm-cron(n):^0.4; atm-daemon-bootstrap(n):^0.4; atm-storage(n):^0.4; atm-storage-rusqlite(n):^0.4 | ^0.4 | 0.4.46 | no | yes |  |  |
| clap | agent-team-mail(n):^4 | ^4 | 4.6.10 | no | yes |  |  |
| cron | workspace + atm-cron(n):^0.17 | ^0.17 | 0.17.0 | no | no (current) | Already latest. |  |
| fs4 | agent-team-mail-core(n):^0.13; atm-daemon-bootstrap(n):^0.13; atm-http-runtime(n):^0.13 | ^0.13 | 1.1.1 | yes | yes | 0.13 -> 1.x API stabilization. | 4/4 |
| getrandom | workspace + atm-cron(n):^0.3; atm-storage(n):^0.3 | ^0.3 | 0.4.4 | yes | yes | tempfile already on 0.4; removes 0.3, 0.2 stays via ring. | 2/2 |
| http-body-util | workspace + atm-http-runtime(n):^0.1 | ^0.1 | 0.1.5 | no | yes |  |  |
| hyper | workspace + atm-http-runtime(n):^1.8 | ^1.8 | 1.13.1 | no | yes | Governed HTTP surface; minor bump within 1.x. |  |
| hyper-util | workspace + atm-http-runtime(n):^0.1 | ^0.1 | 0.1.22 | no | yes |  |  |
| interprocess | agent-team-mail-core(n):^2.4.2; atm-daemon-client(n):^2.4 | ^2.4, ^2.4.2 | 2.4.11 | no | yes | Herdr IPC transport crate (governed interface); minor bump within 2.x. |  |
| libc | agent-team-mail(n):^0.2; agent-team-mail-core(n):^0.2 | ^0.2 | 0.2.192 | no | yes | Latest stable 0.2.192; 1.0.0-alpha.5 is a prerelease, ignored. |  |
| noyalib | workspace + agent-team-mail(n):^0.0.57; atm-http-runtime(d):^0.0.57 | ^0.0.57 | 0.0.65 | yes | yes | 0.0.x: every release is breaking. | 8/3 |
| opentelemetry | workspace + atm-daemon-bootstrap(n):=0.33.1; atm-observability(n):=0.33.1 | =0.33.1 | 0.33.1 | no | yes | Exact pin =0.33.1 is latest; convert to floor "0.33.1" (policy: no '=' pins). Keep all four otel crates in lockstep. |  |
| opentelemetry-otlp | workspace + atm-observability(n):=0.33.1 | =0.33.1 | 0.33.1 | no | yes | Exact pin -> floor; lockstep. |  |
| opentelemetry-proto | agent-team-mail(d):=0.33.1; atm-daemon-bootstrap(d):=0.33.1; atm-observability(d):=0.33.1 | =0.33.1 | 0.33.1 | no | yes | Exact pin (dev) -> floor; lockstep. |  |
| opentelemetry_sdk | workspace + atm-daemon-bootstrap(n):=0.33.1; atm-observability(n):=0.33.1 | =0.33.1 | 0.33.1 | no | yes | Exact pin -> floor; lockstep with opentelemetry. |  |
| parking_lot | agent-team-mail-core(n):^0.12 | ^0.12 | 0.13.0 | yes | yes | Latest MSRV 1.95 (ok under 1.101). | 1/1 |
| pyo3 | atm-graft-python(n):^0.29; atm-query-python(n):^0.29 | ^0.29 | 0.30.1 | yes | yes | Decided: "0.30.1". sc-error-py requires pyo3 0.30.x. | 52/5 |
| quote | atm-architecture(d):^1 | ^1 | 1.0.47 | no | yes |  |  |
| rcgen | atm-peer-tls-interop(d):^0.13; peer-tls(d):^0.13 | ^0.13 | 0.14.12 | yes | yes | Dev-deps only; atm-peer-tls-interop is reference-only retained material. | 6/2 |
| reqwest | workspace + atm-http-runtime(n):^0.12 | ^0.12 | 0.13.5 | yes | yes | 0.13 renames TLS features (current uses `rustls-tls`); verify feature names. Client only; governed HTTP surface is axum server, unaffected. | 58/7 |
| ring | atm-storage-rusqlite(n):^0.17.14 | ^0.17.14 | 0.17.14 | no | no (current) |  |  |
| rusqlite | atm-storage-rusqlite(n):^0.41.0; atm-storage-rusqlite(n):^0.41.0 | ^0.41.0 | 0.44.0 | yes | yes | Governed interface (SQLite, ADR-061): library bump only, schema unchanged; bundled SQLite version moves, needs schema-reviewer sign-off. Declared twice in atm-storage-rusqlite (target-specific). | 190/54 |
| rustix | workspace + atm-daemon-bootstrap(n):^1.1.6 | ^1.1.6 | 1.1.7 | no | yes |  |  |
| rustls | workspace + atm-peer-tls-interop(n):^0.23; atm-storage(n):^0.23; peer-tls(n):^0.23 | ^0.23 | 0.23.49 | no | yes | Latest stable 0.23.49; 0.24.0-dev.4 is a prerelease, ignored. |  |
| sc-composer | atm-template-sc-compose(n):^1.9.0 | ^1.9.0 | 1.11.0 | no | yes | Decided: floor >= 1.11.0. |  |
| sc-lint-attributes | workspace + agent-team-mail(n):^0.8.9; agent-team-mail-core(n):^0.8.9; atm-cron(n):^0.8.9; atm-daemon-bootstrap(n):^0.8.9; atm-daemon-client(n):^0.8.9; atm-herdr(n):^0.8.9; atm-http-runtime(n):^0.8.9; atm-runtime(n):^0.8.9; atm-storage-rusqlite(n):^0.8.9 | ^0.8.9 | 0.8.9 | no | no (current) |  |  |
| sc-observability | workspace + agent-team-mail(d):=1.5.0; agent-team-mail(n):=1.5.0; atm-observability(n):=1.5.0 | =1.5.0 | 1.5.0 | no | yes | Exact pin =1.5.0 is latest; convert to floor. sc-observability-types 1.5.0 still pulls sc-lint-attributes 0.4.0 (duplicate with 0.8.9) - upstream fix needed to remove. |  |
| sc-observability-log | workspace + atm-observability(n):=1.5.0 | =1.5.0 | 1.5.0 | no | yes | Exact pin -> floor. |  |
| sc-observability-types | workspace + agent-team-mail(n):=1.5.0; atm-observability(n):=1.5.0 | =1.5.0 | 1.5.0 | no | yes | Exact pin -> floor; source of sc-lint-attributes/directives 0.4.0 duplicate. |  |
| sc-sha | atm-template-sc-compose(n):^1.9.0 | ^1.9.0 | 1.11.0 | no | yes | Moves with sc-composer to 1.11.0. |  |
| semver | workspace + agent-team-mail-core(n):^1 | ^1 | 1.0.28 | no | yes |  |  |
| serde | workspace + agent-team-mail(n):^1.0; agent-team-mail-core(n):^1.0; atm-architecture(d):^1.0; atm-daemon-bootstrap(n):^1.0; atm-error(n):^1.0; atm-http-runtime(n):^1.0; atm-storage(n):^1.0; atm-storage-rusqlite(d):^1.0; atm-storage-rusqlite(n):^1.0 | ^1.0 | 1.0.230 | no | yes |  |  |
| serde_json | workspace + agent-team-mail(n):^1.0; agent-team-mail-core(n):^1.0; atm-cron(n):^1.0; atm-daemon-bootstrap(d):^1.0; atm-daemon-bootstrap(n):^1.0; atm-daemon-client(n):^1.0; atm-error(d):^1.0; atm-graft(d):^1.0; atm-graft-python(n):^1.0; atm-herdr(n):^1.0; atm-http-runtime(n):^1.0; atm-observability(n):^1.0; atm-runtime(d):^1.0; atm-storage(n):^1.0; atm-storage-rusqlite(d):^1.0; atm-storage-rusqlite(n):^1.0; atm-template-sc-compose(n):^1.0 | ^1.0 | 1.0.157 | no | yes |  |  |
| serial_test | agent-team-mail(d):^3; agent-team-mail-core(d):^3; atm-daemon-bootstrap(d):^3; atm-observability(d):^3 | ^3 | 4.0.1 | yes | yes | Major bump, 276 #[serial] use sites (attribute API expected stable, unverified). | 276/44 |
| sha2 | workspace + atm-observability(n):^0.10; atm-storage(n):^0.10; atm-storage-rusqlite(n):^0.10 | ^0.10 | 0.11.3 | yes | yes | Removes sha2 0.10 + digest/block-buffer/crypto-common/cpufeatures 0.x duplicates (sc-sha already on 0.11). | 4/4 |
| syn | workspace + atm-architecture(d):^2; atm-cron(d):^2 | ^2 | 3.0.11 | yes | yes | Dev-deps only (atm-architecture, atm-cron tests). Proc-macro ecosystem already on syn 3; bump moves workspace code onto it, syn 2 remains via other crates. | 322/9 |
| tempfile | agent-team-mail(d):^3; agent-team-mail-core(d):^3; atm-daemon-bootstrap(d):^3; atm-daemon-bootstrap(n):^3; atm-daemon-client(d):^3; atm-graft(d):^3; atm-graft-python(d):^3; atm-http-runtime(d):^3; atm-observability(d):^3; atm-peer-tls-interop(d):^3; atm-query-python(d):^3; atm-storage-rusqlite(d):^3; peer-tls(d):^3 | ^3 | 3.27.0 | no | yes |  |  |
| time | agent-team-mail(n):^0.3 | ^0.3 | 0.3.55 | no | yes |  |  |
| tokio | workspace + agent-team-mail(n):^1.48; atm-cron(d):^1.48; atm-cron(n):^1.48; atm-daemon(n):^1.48; atm-daemon-bootstrap(n):^1.48; atm-daemon-client(n):^1.48; atm-graft(n):^1.48; atm-graft-python(n):^1.48; atm-herdr(n):^1.48; atm-http-runtime(n):^1.48; atm-observability(n):^1.48; atm-runtime(n):^1.48; atm-runtime-test-support(n):^1.48; atm-storage-rusqlite(n):^1.48; peer-tls(n):^1.48 | ^1.48 | 1.55.1 | no | yes |  |  |
| tokio-rustls | workspace + peer-tls(n):^0.26 | ^0.26 | 0.26.6 | no | yes |  |  |
| tokio-stream | agent-team-mail(d):^0.1; atm-daemon-bootstrap(d):^0.1; atm-observability(d):^0.1 | ^0.1 | 0.1.19 | no | yes |  |  |
| toml | agent-team-mail(n):^0.8; agent-team-mail-core(n):^0.8; atm-architecture(d):^0.8; atm-daemon-bootstrap(n):^0.8; atm-storage(n):^0.8 | ^0.8 | 1.2.3+spec-1.1.0 | yes | yes | Removes toml 0.8 / serde_spanned 0.6 / toml_datetime 0.6 / winnow 0.7 duplicates (trybuild already on toml 1.x). | 32/9 |
| tonic | workspace + agent-team-mail(d):=0.14.6; atm-daemon-bootstrap(d):=0.14.6; atm-observability(d):=0.14.6; atm-observability(n):=0.14.6 | =0.14.6 | 0.14.11 | no | yes | Exact pin =0.14.6 -> floor 0.14.11; must stay on the tonic line opentelemetry-otlp 0.33 uses (0.14). |  |
| tower | workspace + atm-http-runtime(n):^0.5 | ^0.5 | 0.5.3 | no | yes |  |  |
| tracing | workspace + agent-team-mail(n):^0.1; agent-team-mail-core(n):^0.1; atm-cron(n):^0.1; atm-daemon-bootstrap(n):^0.1; atm-daemon-client(n):^0.1; atm-graft(n):^0.1; atm-http-runtime(n):^0.1; atm-observability(n):^0.1; atm-runtime(n):^0.1; atm-storage-rusqlite(n):^0.1; peer-tls(n):^0.1 | ^0.1 | 0.1.45 | no | yes |  |  |
| tracing-subscriber | workspace + agent-team-mail(n):^0.3; agent-team-mail-core(d):^0.3; atm-cron(d):^0.3; atm-daemon-bootstrap(d):^0.3; atm-http-runtime(d):^0.3; atm-observability(n):^0.3; atm-storage-rusqlite(d):^0.3 | ^0.3 | 0.3.24 | no | yes |  |  |
| trybuild | atm-observability(d):^1; atm-storage(d):^1 | ^1 | 1.0.128 | no | yes |  |  |
| ulid | workspace + agent-team-mail(n):^1.2.1; agent-team-mail-core(n):^1.2.1; atm-daemon-bootstrap(n):^1.2.1; atm-http-runtime(n):^1.2.1; atm-storage(n):^1.2.1 | ^1.2.1 | 3.0.0 | yes | yes | Two majors (1 -> 3); API changes unreviewed. ULIDs appear in stored ids; check Display/parse format stability against the SQLite schema. | 31/22 |
| windows-sys | agent-team-mail-core(n):^0.59; atm-daemon-bootstrap(n):^0.61; atm-http-runtime(n):^0.61 | ^0.59, ^0.61 | 0.101.0 | yes | yes (unify) | Declared at three floors (0.59, 0.61, 0.61). Ecosystem crates (tokio etc.) pin their own windows-sys; bumping to 0.101 likely ADDS a duplicate on Windows. Unify on one version; Windows-only, not checked on macOS. | 23/7 |
| x509-parser | workspace + atm-storage(n):^0.16 | ^0.16 | 0.18.1 | yes | yes | Should remove thiserror 1.x / asn1-rs 0.6 duplicate (0.16 pulls them); not verified. | 1/1 |
| zeroize | workspace + atm-storage(n):^1 | ^1 | 1.9.2 | no | yes |  |  |
| sc-error | (new) | - | 0.2.1 or older (0.2.2 unreleased) | no | held | Decided floor >= 0.2.2, not yet on crates.io; held until published. |  |

## Toolchain check (current lockfile, no bumps)

`cargo +1.101.0 check --workspace --all-targets --locked --offline` passes with no errors. New warnings under 1.101.0 (errors under `-D warnings`):

- 22x `package.homepage is redundant with package.repository` (one per crate manifest).
- 6x deprecated `Atomic*::fetch_update` (renamed `try_update`) in atm-runtime, atm-storage, atm-storage-rusqlite, atm-runtime-test-support, atm-graft and atm-http-runtime tests.

The dependency bumps themselves were not compiled (Cargo.lock not modified).

## Cargo.lock duplicates (cargo tree -d at develop, host target)

Removed by bumps: toml 0.8 + serde_spanned 0.6 + toml_datetime 0.6 + winnow 0.7 (toml); sha2 0.10 + digest 0.10 + block-buffer 0.10 + crypto-common 0.1 + cpufeatures 0.2 (sha2); getrandom 0.3 (getrandom); likely thiserror 1.x (x509-parser, unverified).
Stay: base64 0.22/0.23 (reqwest/tonic/pem), syn 2/3, getrandom 0.2 (ring), rand 0.8/0.9 (phf), sc-lint-attributes + sc-lint-directives 0.4.0 (via sc-observability-types 1.5.0; needs an upstream release).
May add: windows-sys 0.101 alongside the ecosystem's 0.61 on Windows.
