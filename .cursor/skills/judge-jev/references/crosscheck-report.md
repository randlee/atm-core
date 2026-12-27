---
name: crosscheck-report
version: 0.12.12
description: The offline crosscheck HTML report and its saved rebuild sources.
---

# Crosscheck HTML report

`crosscheck_report.py` renders one or more completed crosscheck result files and
the Raptor index snapshot those results used. It calls no Jev, reads no live run
logs or labels, and needs no project, credentials or remote-judge consent.
Requires Python 3.11+, PyYAML for settings lookup, and the sc-compose CLI 1.9.0+
on PATH. With `--out`, settings lookup is bypassed.

```bash
python3 "<this skill's directory>/scripts/crosscheck_report.py" xc-*.json \
  --index index.json --subject sc-agent --repository-root .
```

The page shows two reading lists: restriction sum (`A restricts B` +
`B restricts A` + `both`) and overlap (`overlap_p`, Jev P(yes)).
`--restriction-cutoff` defaults to 0.6 and `--overlap-cutoff` to 0.9. Both are
finite numbers in [0,1], including their boundary. They are display reading aids;
the report assigns no class or pass/fail status. Each list sorts descending by
its score, then A id, B id and statement index. Every directed entry is retained:
A versus B and B versus A get separate panels, as do repeated input entries.
An entry may appear in both lists.

Each panel has A's whole text, B's selected statement or whole-record text,
unchanged overlap and all five relation probabilities, and Copy JSON / Copy
Context buttons. The header identifies Jev's raw probabilities and the script's
sums, ordering and counts; it shows UTC generation time, model names, cutoffs,
distinct records across all entries, total entries, requests, and entries shown
per list. No record text or probability is truncated.

## Destination and rebuild bundle

The destination is `reports_dir` in the nearest `.sc/judge-jev/settings.yaml`,
relative to the folder holding `.sc/`; without the key the default is
`site/reports/judge-jev`. With no settings file, it is relative to
`--repository-root` (default `.`). Set it with the existing settings command:

```bash
python3 "<this skill's directory>/scripts/judge_jev_settings.py" set reports_dir site/reports/judge-jev
```

Commit the setting. `--out <folder>` is reserved for an owner-named folder.
The default name is `YYYYMMDD-HHMMSS-crosscheck-<subject>` in UTC, with `-2`,
`-3`, etc. for collisions. Use `--name <existing-stem>` to rebuild that bundle;
it replaces only an owned crosscheck report and removes its obsolete panels.
The previous bundle remains intact if rendering fails.

Each bundle contains:

- `<name>.html`: the page, assembled from strict, render-checked sc-compose panels.
- `<name>.json`: the whole report data model (`judge-jev/crosscheck-report/1`),
  including all input envelopes and entries, not just those shown.
- `<name>/*.xhtml`: one panel per displayed entry in each list.
- `<name>/sources/xc-001.json`, etc.: exact bytes of the input result files;
  the sidecar records original names and SHA-256 digests.
- `<name>/sources/index.json` and `index-identity.json`: exact index bytes and
  their repository identity, generation timestamp and SHA-256 digest.

The JSON envelope is `{success,data,error}`. Success `data` names `html`,
`sidecar`, `panels`, `sources`, `index_entry`, `totals` and `cutoffs`. Each panel
and the page is one `sc-compose render --strict --check-render`; the index link
is also template-rendered. The script assembles no HTML markup.

Add `index_entry` as the first list item in a manually maintained reports index.
Leave a deploy-built index to its builder. Commit the page, sidecar and bundle
together. Send the owner the page path and the sidecar/sources locations.

Exit 0 means the bundle was written. Exit 2 carries a typed error:
`VALIDATION.INPUT` (flags), `REPORT.INPUT` (failed/dry result, malformed values,
missing record or a B statement that differs from the saved index),
`REPORT.OUTPUT_CONFLICT` (the chosen name would replace unrelated files),
`SETTINGS.*` / `DEPENDENCY.PYYAML` (settings), `DEPENDENCY.SC_COMPOSE`,
`RENDER.FAILED`, `SCRIPT.IO`, or `SCRIPT.INTERNAL`. Ctrl-C exits 130 with the
shared `CANCELED` envelope. A failed render publishes no new bundle.

The repository example `site/examples/crosscheck-report/` keeps real sc-agent
JSON and HTML side by side, plus `inputs/` and one offline rebuild command in
its README.
