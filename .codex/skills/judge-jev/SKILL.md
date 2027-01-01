---
name: judge-jev
description: Judge, score or fix REQ, NFR and ADR records with TypeSafe's Jev through Raptor. Use for testability, vague wording, record quality or term definitions, and to write, author, draft, revise, reword or repair a record (route writing and fixes to req-author). Also use for requests to check whether a prompt, skill, agent, task template or code meets its records; that compliance mode is unavailable in this release and the skill reports that limit. Not for parsing records or general code review.
metadata:
  version: "0.14.4"
---

# judge-jev

judge-jev sends each REQ, NFR or ADR record to Jev with its kind's question tree. Jev answers every question with a choice and a confidence; judge-jev turns the answers into a verdict, `yes` or `no`. The answers are the reasons: each chosen option's criterion names the defect, and a failing one carries a `Fix:` line. Records come from Raptor's import index; judge-jev never parses Markdown.

Records live today as Markdown in `docs/`; Raptor imports them into a SQLite DB, and the JSON index `--index` takes comes from that import. Later the records leave the repository: they live in Dolt and are checked out to a local SQLite DB with the same schema. judge-jev reads records only through Raptor's output, never `docs/` directly, so that move changes nothing for it. The index and DB are derived data: after records change, delete and regenerate them (today `scripts/extract.py`, then `scripts/load_sqlite.py`) before judging; never edit them or judge a stale one. Sitr code pointers are Raptor data keyed by record ID (`.raptor/` now, the DB later); judge-jev only consumes them.

This file is the table of contents. Do Step 1 first. To write or revise a record, follow "Write or revise a record" below; req-author imports it before judging. For other modes, continue with Step 2 and read only the reference for your mode.

## Step 1 - Verify dependencies

```bash
which uv && uv --version
which jq && jq --version
J="<this skill's directory>/scripts/jev_judge.py"
uv run --script "$J" --help >/dev/null && echo "judge-jev ok"
if [ -f .env ]; then
  echo "repository .env present (key not verified)"
elif [ -n "${TYPESAFE_API_KEY:-}" ]; then
  echo "process key set"
else
  echo "sc-agent may use the platform credential store"
fi
uv run -q --no-project --with pyyaml python "<this skill's directory>/scripts/judge_jev_settings.py" show | jq '.data.allow_remote_judge'   # true, false, or null
```

Run `jev_judge.py` only with `uv run --script "$J"`: its inline metadata supplies its dependencies, and plain `python3` fails with `DEPENDENCY.*`. Shell variables do not persist between tool calls; set `J` (and `RAPTOR`, below) in every shell.

Every live command (`quality`, `batch`, `drift`, [compare-definition](references/definitions.md))
needs a project. Pass `--project <name>` on the command or export `SC_PROJECT=<name>`.
Without a flag, sc-agent resolves the project from its environment and configuration;
judge-jev supplies no default and does not read that configuration. If sc-agent
refuses with `config.missing_project`, stop: the command exits 2 with `DECIDR.CONFIG`
and names both ways to set it. `--dry-run` and `--answers-file` need no project.

`allow_remote_judge` in the committed `.sc/judge-jev/settings.yaml` is the user's answer to whether record text may be sent to TypeSafe (Jev). `true`: continue. `false`: live calls are refused with `POLICY.REMOTE_JUDGE_DISABLED`; tell the user and work offline only (`--dry-run`, `validate`, `doctor`). `null`: ask the user once, record the answer with the same command and `set allow_remote_judge true|false`, and commit the file. Never infer consent from run files or other repositories.

Raptor, once per machine (needs a Rust toolchain; it builds the `raptor_schema` PyO3 module). Set `RAPTOR` to a relative path for the checkout (for example `raptor`); the install command uses `./$RAPTOR` so uv installs this checkout, not the unrelated PyPI package named `raptor`:

```bash
git clone https://github.com/randlee/raptor "$RAPTOR"
git -C "$RAPTOR" checkout 866b1be7787c7d89b2bddfb35e18d481c2ceb17f
uv venv "$RAPTOR/.venv" -p 3.11 && uv pip install -p "$RAPTOR/.venv/bin/python" "./$RAPTOR" markdown
```

The repository needs a `.raptor/` inventory naming its record files (Raptor's README). New records are written from Raptor's templates (`$RAPTOR/templates/README.md`).

A missing tool or credential: read `references/installation-and-troubleshooting.md`, then stop until it is fixed.

## Step 2 - Build the index

```bash
"$RAPTOR/.venv/bin/python" "$RAPTOR/scripts/extract.py" --project-root . --output index.json
```

Exit 0 with `"issues": 0` means every record imported. Otherwise fix each diagnostic it prints (file, line, rule, fix) and rerun. judge-jev judges only records Raptor imported without diagnostics.

## Write or revise a record

Before rendering or delegating, the requester names the record's one concern. Target one or two statements (`statement_limit` defaults to 2). At the default target of two, three or four statements are allowed only when req-author checks that every statement serves that named concern. Honour an explicit caller limit of one; other explicit limits remain ceilings, never above four. Move statements that serve another concern into their own records, with IDs supplied by the owner. More than four statements is blocked with a proposed division by concern; there is no override. Never omit obligations or join independent duties to fit the target. Keep implementation detail, implied requirements, one-time cleanups and rationale out of the obligations; rationale belongs in its own section. Define the terms the record uses.

For each source that meets this rule, take two steps, in order:

1. Render a working draft from Raptor's record template, `assets/templates/raptor-<kind>-record.md.j2`, with `sc-compose`, using the template's required variables. Never hand-write a record's structure. For revisions, keep the original intact and preserve its metadata and sections; the rendered draft is a structure reference, not permission to overwrite them.
2. Delegate the writing or repair to [req-author](../../agents/req-author.md), one record per agent, with the rendered draft’s path as `template_draft` and its documented input object (named concern, source, target file, header variables and tool paths). It judges with Jev and edits only the part Jev names. For a new record, leave the target file absent; req-author copies the rendered scaffold there and fills its sections without rendering again. Do not hand-edit records in ad-hoc quality or diagnostic loops.

Only when req-author returns `blocked`, read `references/fix-strategy.md` for a targeted fix or `references/write-records.md` for replacement text. Use those manual loops, including jev-fix-proposer, only on the blocking question; unresolved source or scope decisions go to the owner. A missing agent is a dependency problem, not permission to bypass this route. The same tiered statement rule holds in every fallback.

Before acceptance, complete the [cross-record review](references/crosscheck.md#review-before-acceptance): compare every REQ, NFR and ADR sharing a term, command, file or behaviour. Record conflict, overlap and gap findings and their resolutions in a table in the PR description. Accept only when the review is complete and findings are empty or resolved; a quality pass alone is insufficient.

## Select the mode

| Mode | Question | Read |
| --- | --- | --- |
| quality | Is a REQ, NFR or ADR well written? Judge it, and fix it if it fails. | `references/quality-workflow.md` to judge; [req-author](../../agents/req-author.md) to fix, after rendering the working draft above |
| write | Write a record's text from a list of what it requires, when editing will not fix it or the record is new. | [req-author](../../agents/req-author.md), after rendering the working draft above; manual `references/write-records.md` only for its `blocked` question |
| drift | Does a rewritten REQ, NFR or ADR still require exactly what the original did? | `jev_judge.py drift --old-index <a> --new-index <b> --changed`; `jev_judge.py drift --help`. It points a reviewer at likely drift; it never accepts or rejects a record. Read every record yourself; treat verdicts as leads, and as measurements only when `valid` is true. |
| implements | Does code meet its REQ, NFR or ADR statements and implement its ADR diagram edges? | `references/implements.md` |
| compliance | Does a prompt, skill, agent or task template meet its REQ, NFR or ADR? | Not in this release: judge-jev has no `check` command yet. Tell the user so and stop. Do not judge it another way. |

## Crosscheck a record against others

Use `crosscheck` to compare one record against whole records or individual
statements. It reports overlap and directional relation probabilities without
classifying or editing records. Start with `--dry-run`; per-statement mode is
more sensitive to restrictions. Read [crosscheck](references/crosscheck.md)
for selection, packing, fixtures, and the calibration guidance on thresholds.

Render saved comparisons with the offline [HTML report](references/crosscheck-report.md).
It preserves raw probabilities and rebuild sources in the configured reports folder.

## Check code against its records

Use `implements` at QA, phase-end and final PR review to ask whether the code a
record points to meets each statement and implements each edge of the record's
Mermaid flowchart. It gives one yes/no verdict per item and decides each with
the three-run median gate. Start with `--dry-run`. Read
[implements](references/implements.md) for pointers, the diagram subset and
preflight errors.

## Agents

| Agent | Role | Returns |
| --- | --- | --- |
| `jev-fix-proposer` | Writes one candidate edit for one weak statement with one named strategy. Launch one per statement and strategy, in parallel, with no shared context. | Fenced JSON: one candidate, or what it needs |
| `req-author` | Writes one REQ, NFR or ADR record from a PRD clause, or repairs one, with `assets/templates/raptor-<kind>-record.md.j2`; judges it and edits only the part Jev names. Calls Jev itself. One record per agent. | Fenced JSON: `pass` with the document and deciding runs, or `blocked` with one question |

Use req-author for record writing and fixes. In the blocked fallback only, you apply and measure every candidate; jev-fix-proposer never edits a file or calls Jev. Agents load when a session starts: if the required agent is not available by name, launch a general-purpose agent with the body of `.<harness>/agents/<agent>.md` (at the install root) followed by its input object. If no agent can be launched, report the dependency blocker and stop.

## Hard stops

- Ask Jev why before any edit: judge with the diagnostic tree (`references/fix-strategy.md` step 1). Do not reason about a failure you can ask about.
- Never change what a record requires: no obligation added, dropped, narrowed, widened or made stricter. Such a fix goes to the owner with both texts.
- Never invent a number, definition or alternative; take it from the repository and cite the file and line in your report, never in the record.
- Never edit a gate question, criterion, verdict rule or threshold. Diagnostic questions are appended only.
- Never delete a record or a statement to make a record pass.
- Never answer for Jev. A failed call is rerun once, then reported with its code and verbatim message; it is never a verdict.
- Never report a judged failure without Jev's reasons: quote each failing or weak answer's per-run choice, confidence, criterion, runner-up, probability and criterion (including `Fix:`), and the `d_*` answers. Mark missing fields unavailable; never guess the word.
- A record passes only when three identical runs (`quality --no-cache`, so that each asks Jev) give at least two `yes` verdicts and every gate-answer median is at least `T` - 0.05 (default `T` 0.6; a median from `T` - 0.05 up to `T` + 0.05 passes flagged `borderline` for a human look; `scripts/jev_gate.py`).
- Accept a written or revised record only after the cross-record review is complete and all conflict, overlap and gap findings are resolved.
- An accepted record is frozen: do not judge it again unless its text changes.
- Keep the run files and `.sc/judge-jev/accepted.jsonl`. Every live run, with its whole requests and record text, is in the session database `sessions.sqlite3` in `$SC_AGENT_HOME` (default `~/.sc-agent`).

Jev request format, limits and every error code: `references/jev-api.md`.
