# Database schema documentation

The published [schema reference](../site/schema/index.html) describes a fresh
SQLite database initialized by the current storage backend. Historical release snapshots are in `schema/history/`.

To regenerate, install sc-docli and tbls at or above the versions in
`release/docli-pin.toml`, then run:

```sh
bash scripts/generate-schema-docs.sh
python3 .just/check_site_links.py
```

Set `DOCLI_BIN` or `TBLS_BIN` to use specific executables. The release-only
preflight runs `scripts/check-schema-docs.sh`; it installs sc-docli at the
pinned minimum with Cargo if absent, regenerates, and rejects uncommitted or
untracked changes under `schema/` and `site/schema/`. Install tbls separately
(for example with `brew install tbls`) before running preflight. Schema warnings are
informational. A different supported tool version can produce different output;
regenerate and review the resulting changes when updating tools.
