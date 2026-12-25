#!/usr/bin/env bash
# Release preflight: regenerate, then check tracked and untracked outputs.
set -euo pipefail
cd "$(dirname "$0")/.."
# Do not overwrite existing edits before checking for generated drift.
if [[ -n "$(git status --porcelain --untracked-files=all -- schema/ site/schema/)" ]]; then
  echo 'Schema snapshots or site/schema are already dirty; review them before preflight.' >&2
  git status --short --untracked-files=all -- schema/ site/schema/ >&2
  exit 1
fi
# GitHub release runners do not ship these tools. Bootstrap the pinned floor
# only when a caller has not supplied a binary or installed one on PATH.
tools_dir="$(mktemp -d "${TMPDIR:-/tmp}/atm-schema-tools.XXXXXXXX")"
trap 'rm -rf "$tools_dir"' EXIT
if [[ -z "${DOCLI_BIN:-}" ]] && ! command -v docli >/dev/null; then
  docli_version="$(python3 -c 'import tomllib; print(tomllib.load(open("release/docli-pin.toml", "rb"))["sc_docli_min"])')"
  cargo install sc-docli --version "$docli_version" --locked --root "$tools_dir"
  export DOCLI_BIN="$tools_dir/bin/docli"
fi
if [[ -z "${TBLS_BIN:-}" ]] && ! command -v tbls >/dev/null; then
  mkdir -p "$tools_dir/bin"
  python3 scripts/install-schema-tbls.py "$tools_dir/bin/tbls"
  export TBLS_BIN="$tools_dir/bin/tbls"
fi
bash scripts/generate-schema-docs.sh
if [[ -n "$(git status --porcelain --untracked-files=all -- schema/ site/schema/)" ]]; then
  echo 'Schema snapshots or site/schema are dirty; regenerate and commit them.' >&2
  git status --short --untracked-files=all -- schema/ site/schema/ >&2
  exit 1
fi
