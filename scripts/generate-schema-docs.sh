#!/usr/bin/env bash
# Generate the schema from the current backend and render its release history.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$root"
docli="${DOCLI_BIN:-docli}"
tbls="${TBLS_BIN:-tbls}"
snapshot_only=false
output="$root/schema/mail/sqlite.tbls.json"
if [[ "${1:-}" == "--snapshot-only" && $# == 2 ]]; then
  snapshot_only=true
  output="$2"
elif (( $# != 0 )); then
  echo "Usage: $0 [--snapshot-only OUTPUT]" >&2
  exit 2
fi
tbls_bin="$tbls"
if ! command -v "$tbls_bin" >/dev/null; then
  echo "tbls executable not found: $tbls_bin" >&2
  exit 1
fi
tbls_floor="$(sed -n 's/^tbls_min = "\([0-9][0-9.]*\)"$/\1/p' release/docli-pin.toml)"
tbls_version="$("$tbls_bin" version)"
if ! awk -v actual="$tbls_version" -v floor="$tbls_floor" '
  BEGIN {
    if (actual !~ /^[0-9]+\.[0-9]+\.[0-9]+([+-][[:alnum:].-]+)?$/ ||
        floor !~ /^[0-9]+\.[0-9]+\.[0-9]+$/) exit 1
    split(actual, a, /[.+-]/); split(floor, f, /\./)
    for (i = 1; i <= 3; i++) {
      if (a[i] + 0 > f[i] + 0) exit 0
      if (a[i] + 0 < f[i] + 0) exit 1
    }
    if (actual ~ /^[0-9]+\.[0-9]+\.[0-9]+-/) exit 1
  }
'; then
  echo "tbls version '$tbls_version' does not meet required floor '$tbls_floor'." >&2
  exit 1
fi
if [[ "$snapshot_only" == false ]] && ! command -v "$docli" >/dev/null; then
  echo "docli is required; install sc-docli and ensure it is on PATH, or set DOCLI_BIN." >&2
  exit 1
fi
if [[ "$snapshot_only" == false ]]; then "$docli" --version; fi
printf '%s\n' "$tbls_version"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/atm-schema.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
if [[ "$snapshot_only" == true && -n "${SCHEMA_DOCS_BIN:-}" ]]; then
  "$SCHEMA_DOCS_BIN" "$scratch/mail.db"
else
  cargo run --locked --manifest-path "$root/crates/atm-storage-rusqlite/Cargo.toml" --example schema_docs -- "$scratch/mail.db"
fi
(cd "$scratch" && "$tbls" out --sort --config "$root/release/tbls-schema.yml") > "$scratch/sqlite.tbls.json"
mkdir -p "$(dirname "$output")"
cp "$scratch/sqlite.tbls.json" "$output"
if [[ "$snapshot_only" == true ]]; then exit 0; fi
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
