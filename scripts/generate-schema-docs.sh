#!/usr/bin/env bash
# Generate the schema from the current backend and render its release history.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$root"
docli="${DOCLI_BIN:-docli}"
tbls="${TBLS_BIN:-tbls}"
if ! command -v "$tbls" >/dev/null; then
  echo "tbls is required; install tbls and ensure it is on PATH, or set TBLS_BIN." >&2
  exit 1
fi
if ! command -v "$docli" >/dev/null; then
  echo "docli is required; install sc-docli and ensure it is on PATH, or set DOCLI_BIN." >&2
  exit 1
fi
"$docli" --version
"$tbls" version
scratch="$(mktemp -d "${TMPDIR:-/tmp}/atm-schema.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
cargo run --locked --manifest-path "$root/crates/atm-storage-rusqlite/Cargo.toml" --example schema_docs -- "$scratch/mail.db"
(cd "$scratch" && "$tbls" out --sort --config "$root/release/tbls-schema.yml") > "$scratch/sqlite.tbls.json"
mkdir -p schema/mail
cp "$scratch/sqlite.tbls.json" schema/mail/sqlite.tbls.json
history=()
history_tags="$(python3 - <<'PYCODE'
from pathlib import Path
import re

root = Path('schema/history')
tags = [path.name for path in root.iterdir() if path.is_dir()]
if not tags or any(re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag) is None for tag in tags):
    raise SystemExit('schema/history must contain only vMAJOR.MINOR.PATCH directories')
for tag in sorted(tags, key=lambda value: tuple(map(int, value[1:].split('.')))):
    print(tag)
PYCODE
)"
while IFS= read -r tag; do
  history+=(--schema-history "$tag=schema/history/$tag")
done <<< "$history_tags"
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
