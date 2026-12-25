#!/usr/bin/env bash
# Integration test: compare the generated snapshot to a fresh real backend.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$root"
bash scripts/generate-schema-docs.sh
scratch="$(mktemp -d "${TMPDIR:-/tmp}/atm-schema-test.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
cargo run --locked --manifest-path crates/atm-storage-rusqlite/Cargo.toml --example schema_docs -- "$scratch/mail.db"
python3 - "$scratch/mail.db" <<'PY'
import json
import sqlite3
import sys
from pathlib import Path

snapshot = json.loads(Path('schema/mail/sqlite.tbls.json').read_text())
tables = {table['name']: table for table in snapshot['tables']}
assert 'mail_messages' in tables, 'snapshot is missing mail_messages'
with sqlite3.connect(sys.argv[1]) as database:
    columns = {row[1] for row in database.execute('PRAGMA table_info(mail_messages)')}
assert columns, 'fresh database is missing mail_messages'
assert {column['name'] for column in tables['mail_messages']['columns']} == columns
page = Path('site/schema/mail/mail-messages.html').read_text()
assert 'mail_messages' in page and 'message_id' in page
assert 'v1.2.0' in Path('site/schema/index.html').read_text()
assert Path('site/schema/changes/current.html').is_file()
print('Schema generator integration test passed.')
PY
