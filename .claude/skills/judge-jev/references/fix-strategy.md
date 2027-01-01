---
name: fix-strategy
version: 0.14.4
description: How to fix a REQ, NFR or ADR record that fails Jev or passes below the confidence gate - ask Jev why with the diagnostic tree, pick strategies from the table, run one proposer per strategy in parallel, measure, accept and freeze. Rules, stop conditions, commit and report format.
---

# Fix strategy

Keep each record to the requester’s one named concern. Target one or two statements (statement_limit defaults to 2); at the default target of two, three or four require checking each statement against that concern. Honour a caller limit of one and every other explicit ceiling up to four. Move unrelated statements to their own records with owner-supplied IDs. More than four is blocked with a proposed division by concern, without an override. Before acceptance, complete the [cross-record review](crosscheck.md#review-before-acceptance) and resolve every finding.

This is the manual fallback. First delegate to [req-author](../../../agents/req-author.md) as SKILL.md describes. Use this page only when it returns `blocked`, and only on the blocking question.

Jev's answers say what is wrong. Ask Jev why before any edit; never reason about why. A low-confidence answer is unclear wording, not noise.

- **Gate.** Judge the record three times on identical text and take the middle (median) confidence of each gate answer. A record passes when its verdict is `yes` in at least two runs and no gate answer's median is below `T` - 0.05. A median from `T` - 0.05 up to `T` + 0.05 passes but is flagged `borderline` for a human look. `T` is 0.6 unless the repository states another value. One run is not a pass: a score near `T` moves a few points between identical runs.
- **Unit of work.** One record. Jev judges each statement with the whole record as context, so an edit to one statement changes the input for all the others. Never give two agents the same record. Records are independent: run as many in parallel as you like.
- **State.** `$W/state.jsonl` is your memory. Read its last line before every step and append one line after it. Do not track rounds, candidates or results in your head.

## 0. Set up, once per record

```bash
ID=REQ-ABC-0001; KIND=req; T=0.6   # KIND is req, nfr or adr
F=docs/requirements/abc.md         # the file that holds the record
W=.sc/judge-jev/fix/$ID; mkdir -p "$W"
cp "$F" "$W/original.md"
D="<this skill's directory>/assets/questions/diag-$KIND.json"
G="<this skill's directory>/scripts/jev_gate.py"
printf 'J=%s\nRAPTOR=%s\nID=%s\nKIND=%s\nF=%s\nW=%s\nT=%s\nD=%s\nG=%s\n' "$J" "$RAPTOR" "$ID" "$KIND" "$F" "$W" "$T" "$D" "$G" > "$W/env"
```

Start every later command with `. .sc/judge-jev/fix/<ID>/env`.

Two commands do all the measuring. Each is one step: paste it whole.

`verify <v>`: snapshot the file as variant `<v>`, judge it three times with the shipped tree, print the gate.

```bash
cp "$F" "$W/<v>.md"
"$RAPTOR/.venv/bin/python" "$RAPTOR/scripts/extract.py" --project-root . --output "$W/index-<v>.json" | jq '.issues'   # must print 0
for r in 1 2 3; do uv run -q --script "$J" quality --$KIND "$ID" --index "$W/index-<v>.json" --no-cache > "$W/<v>-r$r.json" & done; wait
uv run -q --script "$G" --threshold "$T" $(jq -r '.data.run_id // "failed"' "$W"/<v>-r[123].json) | jq -r 'if .success | not then "ERROR \(.error.code): \(.error.message)" else .data.records[] | "\(.id) pass=\(.pass) verdicts=\(.verdicts | join(",")) lowest=\(.lowest.median // "n/a")", (.answers[] | "  s\(.statement // "-") \(.question)=\(.choice) median \(.median) runs=\(.runs | tojson)") end'
```

It prints each gate answer's median and per-run reasons (`runs`, with `runner_up`). Only `pass=true` passes; read failing verdicts' reasons in all three run files. `INPUT.RUN_MISSING` for `failed` means a run file holds an error instead of a result: read its `error`. On `ERROR`, rerun once, then report the code and message verbatim.

`diagnose <v>`: ask Jev why, once, for the variant `verify` just snapshotted.

```bash
uv run -q --script "$J" quality --$KIND "$ID" --index "$W/index-<v>.json" --questions "$D" > "$W/<v>-diag.json"
jq -r 'if .success | not then "ERROR \(.error.code): \(.error.message)" else .data.results[] | .waves[] | .reason[] | if has("statement") then "s\(.statement.index): \(.statement.text)", (.answers[] | "    \(.id)=\(.choice) @\(.confidence)") else "  \(.id)=\(.choice) @\(.confidence)" end end' "$W/<v>-diag.json"
```

`diag-<kind>.json` appends `d_*` questions to the shipped tree. Diagnose every failing record; read its `d_*` answers. Only `verify` gates.

## 1. Verify, then diagnose

`verify base`. If it prints `pass=true`, go to step 5. Otherwise `diagnose base`. If a statement answers `obligations` `2` or more with `joined_by` `and-list`, `alternatives` or `obligation+rationale`, or three or more statements are weak, do not edit: have the record written from its tenets (`references/write-records.md`). Otherwise read the per-run reasons and append `{"round": n, "step": "diagnose", "low": [...]}` to `$W/state.jsonl`.

If a cause is still unclear, copy `$D`, add up to 10 choice questions of your own under `.nodes["wave-1"].questions` (same shape as the `d_*` ones), and run the `diagnose` command with `--questions <copy>`. Offer plausible alternatives, including `none` or `other`; a question whose choices supply the answer you suspect confirms your hypothesis but is not independent evidence. Ask them all in one call. A question costs a fraction of a cent; a minute of your reasoning costs more than a thousand of them.

## 2. Pick strategies

For each weak statement, take every row whose trigger matches, three at most.

| Strategy | Trigger: gate answer weak or failing, with these `d_*` answers | The one edit |
| --- | --- | --- |
| `name-referent` | Any weak answer; `d_term_where` or `d_ambiguous` = `reference`, or `d_term_fix` = `replace reference` | Replace the back-reference ("that type", "as follows", "it", "the same") with the full noun phrase or the named table. |
| `define-term` | Any weak answer; `d_term_why` = `definition missing`, `acronym` or `sure no`, or `d_term_kind` = `project term defined nowhere` or `undefined acronym`, or `d_term_fix` = `define in record` | Only the term Jev blames, as [definitions.md](definitions.md) says. When the proposer returns it as a need, add it as that page says, then run step 1 (verify, three runs) again: accepting needs `pass=true`, not a compare result. |
| `plain-words` | Any weak answer; `d_term_fix` = `plain words`, or `d_term_where` = `qualifier` | Replace the jargon or qualifier with plain words that say the same thing. A vague qualifier takes the number the code or tests use; no number in the repository means unresolved. |
| `observable` | `checkable` weak or not `yes`; `d_check_method` = `needs a measure` or `none`, or `d_check_kind` = `runtime` or `unclear`; `d_check_why` = `observable` or `trigger` | State what can be observed in place of an internal property: "use the base URL" becomes "each request goes to the URL ...". |
| `inspect-target` | `checkable` weak or not `yes`; `d_check_kind` = `static`; `d_check_why` = `location` or `test kind` | Name the file or command to inspect and what it shows. Do not recast the statement as behaviour: that adds a condition and reads as two obligations. Never write "checked by ...". |
| `split` | `obligations` 2+ with `and-list`; `d_obligations_why` = `list` | One statement per item, same subject and modal, every item and gloss kept. |
| `collapse-to-term` | Same as `split`, when the items are the parts of one named thing (a call chain, a field set) | Define the thing once, listing every part, and require the thing. |
| `one-choice` | `joined_by` = `alternatives` (asked only of statements with `obligations` 2+) | Define the set and require exactly one member. |
| `move-rationale` | `joined_by` = `obligation+rationale`; `d_obligations_why` = `purpose` | Move the reason to `### Rationale`. |
| `lift-condition` | `d_obligations_why` = `condition`, `ordering` or `default` | Lead with the condition ("When ...,"), or state the default and its exception as two statements. |
| `siblings` | Two or more near-identical statements in the record are weak on the same answer | One candidate that edits all of them the same way. Fixing one alone makes the others fail. |
| `adr-context` | ADR `context`; `d_ctx_gap` | One sentence starting "The problem is ...", from the record's own Decision and Rationale. |
| `adr-alternatives` | ADR `alternatives`; `d_alt_gap` | `#### Alternative <n>: <name>` with `**Description:**` and `**Why Rejected:**`, taken from the record or other records, citing the id that rules it out. |
| `adr-consequences` | ADR `consequences`; `d_cons_gap`, `d_cons_weak` | The cost the record or the code already shows. |

Fix terms first and re-diagnose before the others: structure answers often settle once the terms are clear.

### Terms are not gated

`term` is not a gate question (REQ-JEV-0226, #170): Jev answered it near 0.63 P(yes) whatever the author supplied. Definitions still help: Jev reads them when it answers `obligations`, `checkable` and `joined_by`, and the `d_term_*` diagnostics name the term it cannot place. When a weak statement's `d_term_why`, `d_term_kind` or `d_which_part` blames a term, walk this tree, in order; each step names one edit, then `verify`:

1. **Every project term is an entry.** List the statement's project terms: each backticked span, named component, command, error id, role and coined phrase. Each one must be a `jj:term` in a definitions file attached to this record, spelled exactly as the statement uses it ([definitions.md](definitions.md)). The run file's `definitions` lists what the request carried: a term missing from it is undefined to Jev, whatever the record's prose says. Move any term defined only in a `Definitions:` paragraph into a definitions file. This is the usual cause (#170) and the first edit to make.
2. **Ask why.** `diagnose` and read `d_term_why`, then apply its row:

   | `d_term_why` | The one edit |
   | --- | --- |
   | `definition missing` or `sure no` | Step 1 missed a term. Read `d_term_where` for its kind and add that definition. |
   | `definition elsewhere` | The definition is in a linked record Jev cannot see. Attach it to this record; `Requires:` alone carries nothing. |
   | `definition unclear` | Rewrite the blamed definition's `jj:text` in common words or other defined terms. |
   | `term differs` | Use the defined form in the statement, or make `jj:term` the form the statement uses. |
   | `acronym` | Define the acronym or product name as its own entry. |
   | `sure yes` at 0.6 or above, while the statement is still weak | Go to step 3. |

3. **Fewer terms per statement.** A statement passes more easily the fewer project terms it carries. Lead with the condition ("When <condition>, <subject> MUST ..."), keep one condition and one obligation, drop a qualifier a definition already implies (the profile name inside a defined hook name), and replace "when one exists" and other back-references with the noun.
4. **Stop.** If `d_term_why` answers `sure yes` at 0.6 or above in all three runs, terms are not the cause: stop editing terms and pick a strategy from the other answers. Do not move terms back into prose.

Every report names the step that ended the walk and the definitions the request carried.

Do not edit for these known misreads; list them: a lowercase or hyphenated product name read as `undefined acronym` once it is defined; `undefined acronym` on a statement with no acronym; `project term defined nowhere` near 0.3 for a term this record defines.

## 3. Propose, in parallel

Launch one `jev-fix-proposer` per statement and strategy, all in one message, with no shared context. Each gets one fenced JSON object:

```json
{
  "record_id": "REQ-ABC-0001",
  "kind": "req",
  "file": "docs/requirements/abc.md",
  "strategy": "name-referent",
  "record_text": "<the record as it is now>",
  "original_text": "<the record as its author wrote it>",
  "statement": {"index": 3, "text": "<statement text>"},
  "answers": "checkable=yes @0.94; d_term_kind=project term defined nowhere @0.38; d_term_where=reference @0.83; d_term_fix=replace reference @0.80",
  "blocked": ["<an edit rejected in an earlier round, with the reason>"],
  "sources": ["docs/", "src/"]
}
```

Each returns one candidate. Append each candidate to `$W/state.jsonl` as `{"round", "step": "candidate", "id", "statement", "strategy", "old", "new"}`.

## 4. Measure

Reject before measuring: a candidate whose `old` does not occur exactly once in `$F`, or whose edited text fails this guard against the original.

```bash
python3 - "$W/original.md" "<edited file>" <<'PY'
import re, sys
from collections import Counter
pats = {"code span": r"`[^`\n]+`", "number": r"(?<![\w.])\d+(?:\.\d+)?(?![\w.])",
        "record id": r"\b[A-Z]+-[A-Z0-9]+-\d+\b", "MUST": r"\bMUST(?! NOT)\b", "MUST NOT": r"\bMUST NOT\b"}
a, b = (open(p, encoding="utf-8").read() for p in sys.argv[1:3])
lost = {k: sorted((Counter(re.findall(p, a)) - Counter(re.findall(p, b))).elements()) for k, p in pats.items()}
lost = {k: v for k, v in lost.items() if v}
print(f"REJECT, lost: {lost}" if lost else "guard ok")
PY
```

For each remaining candidate `c<n>`: apply it to `$F`, `verify c<n>`, then `cp "$W/base.md" "$F"`.

Compare candidates with base using all `verify` medians. Reject other answers dropping over 0.05 or newly below `T`. Gain is the median rise of the candidate's own weak answer; a changed choice gains only with a present criterion lacking `Fix:` and median at least `T`, otherwise it worsens. Prefer changed-choice gains, then greatest median gain per statement. If any are kept, apply them; `verify comb`. While comb loses a gain, drop the smallest-gain candidate and reverify. If gains hold, copy `$W/comb.md` to `$W/base.md`; otherwise restore base to `$F`. Append `{"round", "step": "measure", "kept": [...], "lowest": x}`.

## 5. Accept and freeze

A record is accepted when `verify` prints `pass=true`. Otherwise start the next round at step 1 on the current text, with the rejected edits in `blocked`.

When a record is accepted, run the guard on `$W/original.md` against `$F` and read `diff -u "$W/original.md" "$F"` against rule 1. Then append `{"id", "sha256": "<of the record text>", "runs": [...], "lowest": x}` to `.sc/judge-jev/accepted.jsonl`.

Keep running rounds until the record passes, or until two rounds in a row keep no candidate. Then the record is unresolved: keep the best text reached and list it. An unresolved record goes to `references/write-records.md` once.

## Rules

1. **Obligations do not change.** No obligation is added, dropped, narrowed, widened or made stricter, and no rationale becomes a MUST. A fix that needs any of these is not applied: list it for the owner with both texts.
2. **Nothing is invented.** Every number, definition and alternative comes from the record or the repository. Cite the file and line in your report, never in the record.
3. **Never append a checked-by clause.**
4. **The gate is not edited.** Diagnostic questions are appended; gate questions, criteria, verdict rules and `T` stay as shipped.
5. **No record is deleted, and no statement is removed, to make a record pass.**

Do not ask the owner how to word something; ask Jev. Ask the owner only for a fact the repository does not hold.

## Many records

One agent per record, each in its own git worktree, each running this page for that record only. Give each the record id, the worktree path and this page; nothing else. An agent commits in its worktree and returns the commit id; it does not push. The lead cherry-picks the returned commits and pushes once. Give one lead 10 to 15 records at a time, then start a fresh lead.

## Which model does what

Split the work by whether it rewrites text.

| Work | Model |
| --- | --- |
| Mechanical, no rewriting: running `verify` and `diagnose`, building proposer inputs, applying a candidate, measuring, the guard, committing, the report table | The fast model (Claude Code: `haiku`; Codex: `luna`). |
| Writing a candidate edit (`jev-fix-proposer`) | The model the agent definition names. |
| The lead, and any review of meaning against a PRD | The frontier model. |

An agent on the fast model runs the loop for a record and launches proposers for every edit; it does not write candidates itself. Keep each agent's context small: give it the record, Jev's answers and this page, and nothing else. A long-running lead re-reads its whole history on every turn; start a fresh one for each batch.

## Commit message

```text
<ID>: <strategy> on s<index>

Jev failure: <question>=<choice> @<confidence>
Cause: <the d_* answer or your own question, with Jev's answer>
Strategy: <name>
Tried and failed: <strategy> (<lowest answer it reached>), ...
Result: lowest <before> to <after>
```

## Report

One table: record, accepted or unresolved, lowest median before and after, strategies and statements changed. For each failing or weak answer, quote each run's choice, confidence, criterion, runner-up, probability and criterion, plus `d_*` answers; mark missing fields unavailable. Include tried edits, results, owner facts and rule 1 changes with both texts.

Leave `$W` and `.sc/judge-jev/accepted.jsonl` in place. Jev requests and answers are stored in `sessions.sqlite3` in `$SC_AGENT_HOME` (default `~/.sc-agent`).
