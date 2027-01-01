---
name: quality-workflow
version: 0.14.4
description: Judge whether REQ, NFR and ADR records are well written - the quality command, reading its verdict and answers, and the offline checks validate, doctor and --dry-run.
---

# Quality workflow

`J` and `RAPTOR` as in SKILL.md; `index.json` from Step 2.

## 1. Judge

```bash
uv run -q --script "$J" quality --req REQ-ABC-0001 --nfr NFR-ABC-0001 --adr ADR-ABC-0001 --index index.json > <name>.json
```

`--req`, `--nfr` and `--adr` repeat and mix. Every live request, answer and verdict is also stored in `sessions.sqlite3` in `$SC_AGENT_HOME` (default `~/.sc-agent`) under the result's `data.run_id`. An identical request may be answered from the cache; `--no-cache` asks Jev again. Each answer in the result carries `probabilities`, the probability of every option, and `runner_up`, the option Jev nearly chose with its probability and criterion; each wave carries `models`, the Jev versions that answered.

## 2. Read the result

```bash
jq -r 'if .success | not then "ERROR \(.error.code): \(.error.message)" else .data.results[] | "\(.record.id) verdict=\(.verdict)", (.waves[] | . as $w | .reason[] | if has("statement") then (select(($w.verdict == "no" or $w.next == "no") and (.statement.index as $i | any($w.matched_statements[]; . == $i))) | "  s\(.statement.index): \(.statement.text | gsub("\\s+"; " "))", (.answers[] | "    \(.id)=\(.choice) @\(.confidence) | \(.criterion)")) else "  \(.id)=\(.choice) @\(.confidence) | \(.criterion)" end) end' <name>.json
```

It prints each record's verdict and, for a failing REQ or NFR, every failing statement (`s<index>`) with every answer of the wave that failed it as `question=choice @confidence | criterion`. For an ADR it prints its three answers.

What fails a statement (REQ, NFR):

- `checkable` is `needs a measure` or `no`;
- `obligations` is 2, 3 or 4+ **and** `joined_by` is `and-list`, `alternatives` or `obligation+rationale` (`joined_by` is asked in wave-2, only of statements with 2 or more obligations).

What fails an ADR: `context` is `background only` or `missing`; `alternatives` is `named only` or `none`; `consequences` is `positive only` or `missing`.

`success: false` is a tool error, not a verdict: rerun once; if it fails again, report the code and message verbatim.

A verdict of `yes` can still hold an unclear statement: an answer whose top choice is below the confidence gate (0.6 unless the repository states another value) means Jev found the wording unclear. Only `checkable`, and `joined_by` when asked, count toward the gate: `obligations` is routing-only (marked `routing` in the tree), so its choice selects the next group but a low confidence on it is reported as evidence, not as a failure. `references/fix-strategy.md` lists those answers and asks Jev why, with `--questions <this skill's directory>/assets/questions/diag-<kind>.json`: the shipped tree with diagnostic `d_*` questions appended and the same verdict rules.

## 3. Fix a failing record

Render the working draft and delegate to [req-author](../../../agents/req-author.md), as SKILL.md describes. Only if it returns `blocked`, use `references/fix-strategy.md` on the blocking question. Report per SKILL.md.

## Definitions

Where a term is defined, how to look one up, add one and test one (`doctor`, `compare-definition`): [definitions.md](definitions.md). It is the only place that describes definitions.

## Offline checks

They call no Jev and need no key:

- `uv run -q --script "$J" quality --req REQ-ABC-0001 --index index.json --dry-run` prints the composed request: confirm what Jev will see.
- `uv run -q --script "$J" validate --index index.json` checks the index (`--tree <file>` checks a tree).
- `uv run -q --script "$J" doctor --index index.json` checks every tree and definitions file.
