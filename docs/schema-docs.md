# Database schema documentation

The published [schema reference](../site/schema/index.html) describes a fresh
SQLite database initialized by the current storage backend. Historical release
snapshots are in `schema/history/`.

To regenerate, install sc-docli and tbls, then run:

```sh
bash scripts/generate-schema-docs.sh
python3 .just/check_site_links.py
```

Set `DOCLI_BIN` or `TBLS_BIN` to use specific executables. The release-only
preflight runs `scripts/check-schema-docs.sh`; if absent, it installs sc-docli
at the exact floor with Cargo and tbls from its checksum-pinned release archive.
It enforces the tbls floor in `release/docli-pin.toml`, prints both tool versions,
regenerates, and rejects uncommitted or untracked changes under `schema/` and
`site/schema/`. An existing docli executable is used as-is. Schema warnings are
informational. Different tool versions can produce different output; review
changes when updating tools.
