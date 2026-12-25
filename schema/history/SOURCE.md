# atm-core mail.db schema snapshots

These files are tbls 1.97.0 JSON from fresh SQLite databases initialized by
atm-core's constructor at each release tag. In the sc-docli repository, the backfill generator checks out each tag
in a temporary worktree, writes and runs a temporary Rust example, and uses
`scripts/tbls-atm-core.yml` to fix the database name and relative path. It
never changes the source checkout or edits the generated JSON. SQLite version
reported by tbls on the generating host: 3.54.1.

| Tag | atm-core commit |
| --- | --- |
| v1.2.0 | cb429c8da0f4232ebe4b2418ab421c559c2e1d1f |
| v1.2.2 | 3075384e3b3291ed5b80b590c7b5686b8be9e636 |
| v1.4.2 | 1fd20b0e747e07fd11f27b02de86f0adbcfe99dc |
| v1.5.0 | 342d49d7914bb398c916d812c9ada998783fb2c2 |
| v1.6.0 | c7514b8362e96fa43dfd14a9808e48f4d7bdcfe9 |
| v1.7.0 | a48370c8f68010bf4a4c3a3aa7a026113aecc634 |
| v1.7.2 | bff7d0eb28c93e3a4b2e4643f472dc2f6d19efcb |

Generated 2026-12-23 on macOS arm64, with the tbls version pinned by
sc-runtime's `template/tools/tbls.toml`:

```sh
TBLS_BIN=/tmp/docli-f5-tbls/tools/bin/tbls scripts/backfill-atm-core-schema.sh \
  ~/github/atm-core fixtures/schema/atm-core \
  v1.2.0 v1.2.2 v1.4.2 v1.5.0 v1.6.0 v1.7.0 v1.7.2
```

The absolute `TBLS_BIN` above is the generator's local installation; omit it
when tbls 1.97.0 is on `PATH`. The DB is created from scratch at each tag;
these snapshots describe each release's fresh schema rather than an upgrade
through prior versions.
