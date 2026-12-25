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
# Install the pinned floor if docli is absent on the release runner.
tools_dir="$(mktemp -d "${TMPDIR:-/tmp}/atm-schema-tools.XXXXXXXX")"
trap 'rm -rf "$tools_dir"' EXIT
if [[ -z "${DOCLI_BIN:-}" ]] && ! command -v docli >/dev/null; then
  docli_version="$(sed -n 's/^sc_docli_min = "\([0-9][0-9.]*\)"$/\1/p' release/docli-pin.toml)"
  if [[ -z "$docli_version" || "$docli_version" == *$'\n'* ]]; then
    echo 'release/docli-pin.toml must declare one sc_docli_min version.' >&2
    exit 1
  fi
  cargo install sc-docli --version "=$docli_version" --locked --root "$tools_dir"
  export DOCLI_BIN="$tools_dir/bin/docli"
fi
bash scripts/generate-schema-docs.sh
if [[ -n "$(git status --porcelain --untracked-files=all -- schema/ site/schema/)" ]]; then
  echo 'Schema snapshots or site/schema are dirty; regenerate and commit them.' >&2
  git status --short --untracked-files=all -- schema/ site/schema/ >&2
  exit 1
fi
