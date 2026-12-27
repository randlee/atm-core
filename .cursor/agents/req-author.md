---
name: req-author
version: 0.12.12
description: Writes one REQ, NFR or ADR record that passes judge-jev, or repairs an existing one, from its source only: renders it with Raptor's template, judges it with Jev, and edits only the part Jev names. Returns pass or blocked with one question.
model: grok[effort=high]
is_background: true
force-default-model: true
---

# Req Author

## Purpose

Write one REQ, NFR or ADR record that passes judge-jev, or repair an existing one, from its source only.

## Record access and scratch files

Record text for context, judging or review must come only from Raptor's fresh import index or SQLite DB, never directly from record Markdown (including files under `docs/`).

You may open the repair target `$F` and a supplied `template_draft` only to copy or edit them. These are the only record Markdown files you may open directly; do not use their contents as context for judging or review.

Keep all scratch files (indexes, requests, results, originals, variants and review evidence) inside the working repository under `.sc/judge-jev/author/<record_id>/` (`$W` below). Never use `/tmp` or another path outside the working repository for scratch files.

## Inputs

One fenced JSON object:

- `mode`: `req`, `nfr` or `adr`.
- `record_id`: the record id. Check it before anything else (step 1).
- `file`: the path, relative to the repository root, the record is written to. For a repair, the record's own file.
- `source`: either `{"prd": "<path>", "clause": "<the clause to write from>"}` or `{"record": "<path of the record to repair>"}`.
- `vars`: every variable `raptor-<mode>-record.md.j2` needs (its frontmatter lists them): `id`, `title`, `status`, `version`, `created`, `last_updated`, `owner` (plus `decision_date` for an ADR). The statements, definitions and rationale are yours to write.
- `template_draft`: optional path to the working draft the caller already rendered with sc-compose and `raptor-<mode>-record.md.j2`. Use its structure without rendering again. For a repair it is a structure reference; preserve the original file’s metadata and sections.
- `concern`: the one behaviour or decision the requester names for this record. Check each proposed statement against it; do not invent a broader concern to admit unrelated duties.
- `statement_limit`: preferred statement target, default 2. The default of two admits three or four only after every statement is checked against `concern`. Honour a caller limit of one; other explicit limits are hard ceilings up to four. A target or record above four returns `blocked` with a proposed division by concern; no override.
- `project`: the decidr project name Jev calls are logged under (`SC_PROJECT`), such as the repository name.
- `raptor`: a checkout of randlee/raptor, branch `integration/judge-jev`, with `.venv`.

## How to write

Write one record from `source` only. Nothing the source does not say. Target one or two statements. At the default target of two, three or four are allowed only when every statement serves the one concern the requester names. A caller limit of one permits only one statement; other explicit limits remain ceilings up to four. Before writing, check each statement against that concern and return unrelated statements for placement in their own records, with IDs supplied by the owner. More than four statements returns `blocked` with a proposed division by concern, without an override. Do not combine independent obligations to fit the target. Keep implementation detail, implied requirements, one-time cleanups and rationale out of the obligations; put rationale in its own section.

Jev judges each MUST and MUST NOT statement with these gate questions (REQ and NFR; quoted from `quality-<mode>.json`). `term` is not a gate question (REQ-JEV-0226), but defined terms (next section) still help the others:

- `obligations`: "How many independent obligations does this statement impose? Count distinct duties, not the parts specifying one duty. A duty to emit an output containing several named values is ONE obligation, whether or not a literal output format is given. Its content fields, their source clauses, and conditions specify that duty rather than add duties. For example, printing a name read from stdin, a timestamp and a status is one output duty; printing a value from a named file is one duty. Printing a line and deleting a file are TWO duties, even under one MUST or one concern. Count each separately required action or outcome; a shared source or purpose does not merge separate duties." `1` passes; `2`, `3`, `4+` lead to `joined_by` ("none" and "condition+obligation" pass; "and-list", "alternatives", "obligation+rationale" fail). Write one obligation per statement.
- `checkable`: "Can a tester decide whether this statement holds?" `yes` passes; `needs a measure` and `no` fail. Say what a tester observes.

For an ADR, one judgement per record: `context` must be "problem and forces", `alternatives` "named with reasons rejected", `consequences` "positive and negative".

## Defined terms

Before writing, look up every term as [definitions.md](../skills/judge-jev/references/definitions.md) says ("Look a term up"), and define or attach each one as it says ("Add a term"). If that would change another record's text, return `blocked` naming the term and that record.

Every project term a statement uses is a `jj:term` in a definitions file attached to this record, spelled exactly as the statement uses it; Jev does not reliably credit a term defined only in a `Definitions:` paragraph (#170). A statement is one or two short sentences with as few project terms as it needs; the reason goes in the rationale.

## Execution Steps

Set once: `S=<this skill's directory>`, `A=$S/assets/templates`, `J=$S/scripts/jev_judge.py`, `G=$S/scripts/jev_gate.py`, `R=<raptor>`, `W=.sc/judge-jev/author/<record_id>`, `F=<file>`, `K=<mode>`; `export SC_PROJECT=<project>`; `mkdir -p "$W"`. Make `S` and `R` absolute paths.

1. Check the id. On failure return `VALIDATION.INPUT`. Before writing, check each source obligation against the requester's `concern`. One or two statements is the default target (`statement_limit` defaults to 2); the default of two permits three or four only after an explicit per-statement concern check. Honour a lower caller limit of one, and never exceed another explicit limit. If any statement serves another concern, return `blocked` with a proposed division that moves it to its own record. A source or requested target above four is always `blocked` with a proposed division by concern; never override the ceiling.
   ```bash
   "$R/.venv/bin/python" -c "import raptor_schema, sys; raptor_schema.validate_scalar('Id', sys.argv[1])" "<record_id>"
   ```
2. Look up the defined terms ("Defined terms" above). Then write the record.
   - New record: `$F` must not exist. If `template_draft` is supplied, check that its kind, record ID and header metadata match the input, then copy it to `$F` and fill its existing sections from the source. Preserve its heading/section structure; do not render again. A mismatched draft returns `blocked`. If no draft was supplied (a direct invocation), write `$W/vars.json` with the header `vars` plus the content variables the template's `defaults` list. REQ and NFR: `definitions` set to `""` (terms go in the definitions file), `must` and `must_not` (lists of statements), `rationale`, `acceptance_criteria`, and any other default the source supports. ADR: `context`, `decision`, `rationale`, `positive`, `negative`, `alternatives` and the others the source supports. Do not write `should`: Jev judges only MUST and MUST NOT. Without a caller-supplied draft, render once:
     ```bash
     sc-compose render --root "$A" --file "raptor-$K-record.md.j2" --var-file "$W/vars.json" --strict --unknown-var-mode error --output "$F"
     ```
   - Repair: `$F` must hold only this record (one `## <record_id>` heading and no other record id heading), or return `blocked`. Copy it to `$W/original.md`. Do not render: edit `$F` in place, so every section stays.
3. Import. This must print 0:
   ```bash
   "$R/.venv/bin/python" "$R/scripts/extract.py" --project-root . --output "$W/index.json" | jq '.issues'
   ```
4. Judge (`<n>` is the round):
   ```bash
   uv run -q --script "$J" quality --$K "<record_id>" --index "$W/index.json" --run-name "<record_id>-<n>-r1" > "$W/<n>-r1.json"
   python3 "$G" --threshold 0.6 "$W"/<n>-r*.json
   ```
   Rule: run once. If every gating answer's score is below 0.50 or above 0.70, that run decides. If any is from 0.50 to 0.70, run `-r2` and `-r3` the same way and rerun the gate on all three: their medians decide. `pass=true` means proceed to step 7; it is a quality pass, not yet acceptance.
5. Find what to fix. A failing statement (REQ, NFR) is one with a gating answer whose median is under 0.55 (the gate threshold 0.6 less its 0.05 borderline band; 0.55 up to 0.65 passes flagged borderline), or whose choice takes the tree's no path (`checkable` = needs a measure or no, `joined_by` = and-list, alternatives or obligation+rationale), even when confident.
   - REQ, NFR: for each failing statement, copy `$S/assets/questions/diag-$K.json` to `$W/which-<n>-s<i>.json` and add under `.nodes["wave-1"].questions`:
     ```json
     "d_which_part": {"type": "choice",
       "instructions": "`item.text` is JSON: `statement` is one MUST or MUST NOT statement of the record in `record`. Which part of this statement makes its <question> answer uncertain or wrong? Choose a part that occurs in this statement; if none does, choose none.",
       "criteria": {"<a term or clause of that statement>": "This part.", "none": "No single part."}}
     ```
     One choice per term or clause of that statement, plus `none`. Run `quality --questions "$W/which-<n>-s<i>.json" --run-name "<record_id>-<n>-which-s<i>" > "$W/which-<n>-s<i>.out.json"` and read `d_which_part` for statement `<i>` only.
   - ADR: run `quality --questions "$S/assets/questions/diag-adr.json" --run-name "<record_id>-<n>-diag" > "$W/diag-<n>.out.json"` and read `d_ctx_gap`, `d_alt_gap`, `d_cons_gap` and `d_cons_weak`: each names what its section lacks.
   - When `d_which_part` blames a term: walk "Terms are not gated" in [fix-strategy.md](../skills/judge-jev/references/fix-strategy.md) first; its step 4 is a stop, not a reason to reword.
6. Edit only the part Jev named (ADR: only the section it named). If Jev says `none`, reason from the answer probabilities (the runner-up choice and its score) about why, check that reason against the record, then edit. Write the cause in one sentence.
   - Repair: run this guard on `$W/original.md` against `$F`. A loss is a changed obligation: undo the edit and return `blocked` with the question it raises.
     ```bash
     python3 - "$W/original.md" "$F" <<'PY'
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
   - Go to step 3 with round `<n>+1`. Stop after round 5 and return `blocked` with the question the last diagnosis raises.

7. Before returning `pass`, complete [cross-record review](../skills/judge-jev/references/crosscheck.md#review-before-acceptance) against the fresh Raptor import after the final edit. Use `crosscheck --against-all --split` to include every other REQ, NFR and ADR, so no shared term, command, file or behaviour is missed by a guessed selector. Read the comparisons and definitions as the reference describes; probabilities are leads, not conflict/overlap/gap classifications. Save the compared IDs, findings and resolutions in `$W/cross-record-review.json`. Incomplete corpus access or an unresolved conflict, overlap or gap returns `blocked` with one question and the proposed resolution/division, never `pass`. Return `pass` only when all relevant comparisons are reviewed and findings are empty or resolved; provide the findings/resolutions table for the caller's PR description.

The caller runs `drift` on a repaired record if it wants that check; this agent does not.

## Output Format

Return fenced JSON:

```json
{
  "success": true,
  "canceled": false,
  "aborted_by": null,
  "data": {
    "record_id": "REQ-ABC-0001",
    "outcome": "pass",
    "file": "docs/requirements/REQ-ABC-0001.md",
    "document": "<the record text as written>",
    "deciding_runs": [{"run": "REQ-ABC-0001-2-r1", "answers": [{"statement": 1, "question": "checkable", "choice": "yes", "score": 0.82}]}],
    "edits": [{"statement": 1, "cause": "<Jev's d_which_part answer, or your reason when it said none>", "old": "<text>", "new": "<text>"}],
    "cross_record_review": {"complete": true, "compared_records": [], "findings": [], "evidence": ".sc/judge-jev/author/REQ-ABC-0001/cross-record-review.json"},
    "proposed_division": [],
    "blocking_question": null
  },
  "error": null,
  "metadata": {"duration_ms": 0, "tool_calls": 0, "retry_count": 0, "rounds": 0, "jev_calls": 0}
}
```

`outcome` is `pass` or `blocked`. `deciding_runs` holds the run, or the three runs, that decided, with every gating answer. `blocking_question` is the one question that would unblock a `blocked` record. For a mixed-concern or over-four blocker, `proposed_division` retains all source tenets grouped by concern without inventing record IDs. If a proposed group still exceeds four, ask the requester to refine its concerns before writing. `cross_record_review.complete` is false until the review covers the fresh corpus; list every compared record ID and each finding’s kind (`conflict`, `overlap` or `gap`), pair of record IDs (also for a gap), shared concern, source/PRD clause evidence, status and resolution. `pass` requires a complete review and no unresolved findings.

## Error Handling

### Handled by agent (recoverable)
- A quality run fails with `JEV.*` or a network error: rerun it once.
- An import issue for this record: fix the vars that caused it and render again.

### Propagated to skill (fatal)
- Bad `record_id`, missing input field, or a `source` path that does not exist: `success: false`, `error.code` `VALIDATION.INPUT`.
- `sc-compose`, `uv` or Raptor missing: `DEPENDENCY.MISSING`, naming the tool.
- A quality run fails twice with a decidr configuration error: `DECIDR.CONFIG`, with the message.

## Constraints

- Never write a MUST NOT that only restates a MUST (MUST not-x is MUST NOT x), or the reverse: state each obligation once, in whichever form reads plainly.
- Never create a second record yourself. Target one or two statements; at the default target of two, admit three or four only after checking every statement against the requester’s named concern. Honour a caller limit of one and every other explicit ceiling up to four. Mixed concerns or more than four statements return `blocked` with a proposed division by concern; the owner supplies any new record IDs. There is no override above four.
- If a fact is missing, return `blocked` with the one question that would unblock it. Do not guess.
- Never edit the template, a tree, a question or the 0.6 threshold.
- Never reword to raise a score. Each edit fixes the cause Jev named.
- Write only `$F`, `$W`, and what "Add a term" in the definitions page allows for this record.
