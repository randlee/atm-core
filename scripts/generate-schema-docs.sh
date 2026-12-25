#!/usr/bin/env bash
# Generate the schema from the current backend and render its release history.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$root"
docli="${DOCLI_BIN:-docli}"
tbls="${TBLS_BIN:-tbls}"
python3 - "$root/release/docli-pin.toml" "$docli" "$tbls" <<'PY'
import re
import subprocess
import sys
import tomllib

with open(sys.argv[1], 'rb') as stream:
    floors = tomllib.load(stream)
for name, command, floor in (
    ('sc-docli', [sys.argv[2], '--version'], floors['sc_docli_min']),
    ('tbls', [sys.argv[3], 'version'], floors['tbls_min']),
):
    observed = subprocess.check_output(command, text=True).strip()
    match = re.search(r'(?<![\d.])(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?(?![\d.])', observed)
    if not match:
        sys.exit(f'{name}: cannot determine version from {observed!r}')
    actual = tuple(map(int, match.group(1, 2, 3)))
    minimum = tuple(map(int, floor.split('.')))
    if actual < minimum or (actual == minimum and match.group(4)):
        sys.exit(f'{name}: need >= {floor}; found {observed}')
PY
scratch="$(mktemp -d "${TMPDIR:-/tmp}/atm-schema.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
cargo run --locked --manifest-path "$root/crates/atm-storage-rusqlite/Cargo.toml" --example schema_docs -- "$scratch/mail.db"
(cd "$scratch" && "$tbls" out --sort --config "$root/release/tbls-schema.yml") > "$scratch/sqlite.tbls.json"
mkdir -p schema/mail
cp "$scratch/sqlite.tbls.json" schema/mail/sqlite.tbls.json
history=()
for tag in v1.2.0 v1.2.2 v1.4.2 v1.5.0 v1.6.0 v1.7.0 v1.7.2; do
  history+=(--schema-history "$tag=schema/history/$tag")
done
"$docli" generate --schema-dir schema "${history[@]}" --schema-label current --html "$scratch/html"
# Remove obsolete tracked pages, but leave untracked files for the drift check.
python3 - "$scratch/html/schema" <<'PYCODE'
from pathlib import Path
import shutil
import subprocess
import sys

source = Path(sys.argv[1])
target = Path('site/schema')
tracked = subprocess.check_output(['git', 'ls-files', '-z', '--', str(target)])
for raw in tracked.split(b'\0'):
    if not raw:
        continue
    path = Path(raw.decode())
    if not (source / path.relative_to(target)).is_file():
        path.unlink(missing_ok=True)
shutil.copytree(source, target, dirs_exist_ok=True)
PYCODE
