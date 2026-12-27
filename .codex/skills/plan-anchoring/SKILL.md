---
name: plan-anchoring
description: Capture the facts a user states while planning as numbered anchors (ANC-001...), one clear, testable requirement each, with the user's verbatim words kept as provenance, alongside existing requirements (REQ) and ADRs. Turn them into Jev-judged questions, tune and test the questions per anchor, and enforce them at two gates with a triage-apply-rerun loop. The planning gate checks each plan bead still says what the user said; the development gate checks the delivered sprint work followed it. Use when planning a phase or sprint with beads, when the user says "anchor this", "lock this", "don't let this drift", or "remember I said", when re-opening a plan after context compression, when reviewing a sprint against its plan, or to trace REQ/ADR/NFR records against anchors, find duplicate records, and clean up records in waves. Not for general code review, and not a replacement for plan hardening.
metadata:
  version: "0.16.1"
---

# Plan Anchoring

Facts stated during planning get compressed out of context, ceremony accumulates, unapproved work creeps in, and plans and code drift from what was said. This skill makes each stated fact durable: the user's words are kept verbatim; the orchestrator writes each as one testable requirement the user approves; the requirement becomes orthogonal Jev questions, tuned per anchor; and the plan and the delivered work are judged against it in a loop of run, triage, fix, re-run.

This file is the table of contents; read the reference for the step you are on.

## Step 1 - Verify dependencies

Run before any capture, delegation, or gate. On a missing dependency, surface the gap and stop.

```bash
which python3 && python3 --version          # 3.11 or newer
python3 -c 'import yaml; print("PyYAML", yaml.__version__)'   # anchor_tracker.py only; python3 -m pip install pyyaml
which jq && jq --version                    # gate agents parse question overrides with jq
T="<this skill's directory>/scripts/anchor_tracker.py"
python3 "$T" resolve > /tmp/anchor-tracker.json; jq '{success, error: .error.code}' /tmp/anchor-tracker.json
ANCHOR_TRACKER="$(jq -r '.data.tracker // empty' /tmp/anchor-tracker.json)"
which "$ANCHOR_TRACKER" && "$ANCHOR_TRACKER" --version
which sc-compose && sc-compose --version    # 1.9.0 or newer
python3 -c 'import sc_agent'               # sc-decidr wheel; version in scripts/decidr_client.py; live Jev calls only
test -n "$TYPESAFE_API_KEY" && echo "TYPESAFE_API_KEY set (preferred)" || echo "TYPESAFE_API_KEY absent; live Jev may use the documented platform credential store"
python3 "<this skill's directory>/scripts/plan_anchor_settings.py" show | jq '.data.allow_remote_judge'   # true, false, or null (never asked)
```

`allow_remote_judge` in the committed `.sc/plan-anchor/settings.yaml` is the user's answer to whether plan text may be sent to TypeSafe (Jev). `true`: continue. `false`: every live Jev call is refused with `POLICY.REMOTE_JUDGE_DISABLED`; tell the user and do only offline work. `null` (absent): ask the user once, record the answer with `python3 "<this skill's directory>/scripts/plan_anchor_settings.py" set allow_remote_judge true|false`, commit the file, then continue; never ask again in later sessions. Never infer consent from existing run files, committed evidence or past runs, and never write the setting without the user's answer; subagents never write it.

`anchor_tracker.py resolve` confirms `ANCHOR_TRACKER` for anchor storage, independently of whether plans are Markdown or tracker documents. This install is rendered for `bd`: `.sc/plan-anchor/settings.yaml` sets `anchor_tracker: bd`, and `resolve` checks it against disk (`.beads/` must be Dolt-backed). `success: false` (exit 2) is a typed error (`TRACKER.MISMATCH`, `TRACKER.DOLT_REQUIRED`, `TRACKER.CLI_MISSING`, `SETTINGS.*`, `DEPENDENCY.PYYAML`): surface it and stop; never pick another tracker by hand. If `resolve` selects anything but `bd`, stop: the repository changed trackers and the plugin installer must be rerun with `--tracker` (`references/installation-and-troubleshooting.md`). `resolve` is read-only. Never run `bd init`: bd is supported only where a Dolt-backed `.beads/` already exists. Pass the resolved value as `anchor_tracker` to both gate reviewers, which resolve it again and reject a mismatch. Both take the sprint text the caller already has, as `item_file`; nothing rediscovers it. Tracker command examples use `bd`.

If `resolve` reports `TRACKER.CLI_MISSING` (its `data.tracker` names the selected tracker, so `ANCHOR_TRACKER` is still set), or `sc-compose` is missing, Claude Code's bash may not share your shell's PATH. Check common locations:

```bash
for p in "/opt/homebrew/bin/$ANCHOR_TRACKER" "$HOME/go/bin/$ANCHOR_TRACKER" "$HOME/.local/bin/$ANCHOR_TRACKER" "/usr/local/bin/$ANCHOR_TRACKER"; do
  [ -x "$p" ] && echo "Found at: $p" && break
done
for p in "/opt/homebrew/bin/sc-compose" "$HOME/.local/bin/sc-compose" "/usr/local/bin/sc-compose"; do
  [ -x "$p" ] && echo "Found at: $p" && break
done
```

If found off PATH, `export PATH="<dir>:$PATH"` for the session and rerun `resolve`.

**Only for record operations** (`jev_judge.py trace` and record cleanup, which read REQ, NFR and ADR records): also verify Raptor, which is the only reader of those records. Skip this check for every other operation; nothing else needs Raptor.

```bash
RAPTOR="${RAPTOR:-raptor}"   # a Raptor checkout with its .venv; pass it to trace as --raptor "$RAPTOR"
test -x "$RAPTOR/.venv/bin/python" && test -f "$RAPTOR/scripts/extract.py" && git -C "$RAPTOR" rev-parse HEAD
for p in "$HOME/github/raptor" "$HOME/raptor" "$HOME/.local/share/raptor"; do
  [ -x "$p/.venv/bin/python" ] && [ -f "$p/scripts/extract.py" ] && echo "Found at: $p" && break
done
```

Without Raptor, `trace` returns `DEPENDENCY.RAPTOR` (exit 2) with the install command; read `references/installation-and-troubleshooting.md` (Raptor) and stop record work. Never read the record Markdown another way. If anything is missing, read `references/installation-and-troubleshooting.md`. This skill requires Jev: capture runs the live rubric and question tuning and both gates make live judgments, so the normal workflow requires the API key and `allow_remote_judge: true` (`references/jev-api.md`). Offline `--dry-run`, fixture-answer tests, lint, shape, rendering, and record maintenance remain available for development, but they are not a substitute for the Jev-backed workflow.

Then resolve the script once. It sits next to this file:

```bash
S="<this skill's directory>/scripts/jev_judge.py"   # absolute: <install folder>/.<harness>/skills/plan-anchoring/scripts/jev_judge.py
P="$(python3 "<this skill's directory>/scripts/plan_anchor_settings.py" show | jq -r '.data.plan_dir // empty')"   # e.g. docs/plans/phase-b
A="$P/anchors.json"
python3 "$S" --help
```

`P` is the current phase's plan folder, `docs/plans/phase-<current>`, where `<current>` is the phase id (`docs/plans/phase-b`); it holds `intent.md`, `anchors.json`, `anchors.md` and `anchor-runs/`. It is `plan_dir` in the committed `.sc/plan-anchor/settings.yaml`. Empty (never set): ask the user which phase is current, record it with `python3 "<this skill's directory>/scripts/plan_anchor_settings.py" set plan_dir docs/plans/phase-<id>`, commit the file, then continue. When the phase changes, set it again. Never write anchors to a folder the user has not named.

Every command below uses `$S`, `$P` and `$A`; every agent invocation passes `$S` as `script` and `$A` as `anchors_path`.

If `plan_anchor_settings.py show` reports a `repo_guidelines_path`, read that repository-owned file before the workflow; it supplements the intent and anchors and never overrides them (`references/anchor-document.md`).

## Select the workflow

After dependency verification, read only the row for the current operation.
The workflow retains the tested language from this file and points to deeper
contracts only when that operation needs them.

| Operation | Read |
| --- | --- |
| Capture, lock, or maintain anchors and requirements | `references/capture-and-maintenance-workflow.md` |
| Calibrate the rubric or tune anchor questions | `references/question-tuning-workflow.md` |
| Review a Markdown or `bd` plan | `references/planning-review-workflow.md` |
| Review delivered sprint work | `references/development-review-workflow.md` |
| Report a planning round's changes to the owner (after the drift review) | `references/change-report.md` |
| Judge REQ/ADR/NFR records against locked anchors for over-specification, conflicts and duplicates; a run with `duplicates_pass: false` is not finished until a re-run shows `true`, or the remaining items are recorded as conflicts for the owner | `references/record-trace.md` |
| Clean up records in waves: trace with git provenance, parallel proposers, harmonized proposals on a Proposed fixes tab the owner approves, repair checked against the approvals, one stacked PR per wave. Arguments: `--aggressive`, `--standard` or `--conservative` (or `level=<level>`); with none, ask the owner once, offering `standard` | `references/record-cleanup.md` |

**Ask Jev first, edit once, then drift-review** (tuning and both gates; `references/triage-and-iteration.md`). Jev is a reviewer you can question, not a function to debug: when a cell fails, read its triage answers and ask Jev why with `--extra-questions` before changing anything. A few thousand queries a run is fine; they cost about a hundredth of a cent each. Once the cause is located, apply the fix yourself (plan text, anchor wording, scope, fixtures, exclusions, tuner authority recommendations), batch every located fix, and re-run; never wait for user approval before testing a clarity change, and do not report issues one by one. Get the anchors and gates passing first. Then review every changed anchor and plan passage against the approved intent and the verbatim quotes, revert or escalate only material drift, and record the review as JSON (`assets/schemas/drift-review.schema.json`). Then generate the change report (`scripts/change_report.py`, `references/change-report.md`) and send it to the user.

Why did an anchor fail? Run `judge` on the item; every failing cell carries triage answers and a route (`exclude`, `plan`, `question`, `human`); `report --run <run>` shows them.

Do not preload the other workflow references. Open only additional references
named by the selected workflow when their detail is needed.

## Agent Delegation

When the selected workflow delegates, read
`references/agent-delegation-workflow.md` before invoking an agent. Capture and
locking do not load that reference.

## Design positions

- **Granularity**: one testable constraint per anchor; a compound statement becomes several anchors, each quoting the sentence carrying its constraint.
- **Capture**: the orchestrator proposes candidates it detects; nothing is locked until the user confirms or says "lock this".
- **Fast-model cross-check**: not in this version. Jev's per-question confidence drives the `underspecified` verdict instead.
- **Relationship to plan hardening**: standalone and composable; run the planning gate after hardening.
- **Data retention**: fail closed. Every live Jev call is refused unless the committed `.sc/plan-anchor/settings.yaml` sets `allow_remote_judge: true`; the user decides it once per repository, and `--dry-run` writes exactly what would leave the machine.
- **Fixture authorship**: the skill drafts one pass and one fail fixture per anchor at lock time and may sharpen them while iterating; the drift review, not a prior approval, checks them against the quote. `check-fixtures` sends them to Jev (same setting) to confirm the wording lands them; `--answers-file` fixtures exercise the gating offline in CI.
- **Not relevant to one item**: `exclude` is the one way to say an anchor does not apply to a specific plan item: `python3 "$S" exclude --anchors "$A" --id ANC-011 --item bi-2 --reason "<one sentence>"`. `judge` then skips that cell without calling Jev and reports it `excluded` with the reason; it passes the gate. No approval, no frozen expectation, no version bump, and other runs stay valid; it is not QA-verified, so the reason must say why. Use it when the anchor's scope is right and the item simply does not touch it; when the scope itself is wrong, fix the scope (`references/triage-and-iteration.md`). Do not drop the anchor from `--anchor` or override its relevance question instead; neither is recorded.
- **Question-tuning independence**: the planner cannot tune. An isolated evaluator (Claude: Opus; Codex: Sol; Cursor: Grok at high effort, version left off) derives and freezes its oracle from approved intent and anchors before seeing Jev answers, then iterates wording against that oracle without regard to whether the current plan passes. A live gate failure alone never authorizes a question override. The main session records only an override accompanied by the frozen oracle, digest, acceptance table, and run IDs.

## Hard stops

- An anchor without a verbatim `quote` has no provenance; one whose statement is just the quote is not testable. Both are refused.
- Never tune a question or reword a statement to make one bead pass. Fixtures and a known-bad bead must still fail.
- Never tune a question from a live failure alone; the independent tuner's frozen oracle must demonstrate the false result. Statement, scope and fixture clarity changes need no prior approval: apply, test, then drift-review. A scope change invalidates prior gate runs for that anchor; an `exclude` is not a rescope.
- A failing-to-passing plan edit that grows the composed item is a hard stop unless each added passage is traced to a locked ANC/REQ/ADR that predates the failed run.
- Never send more than one bead or one work description per Jev request, and never the whole plan.
- Never compute coverage, counts, or "satisfied anywhere" by asking Jev. The script does it.
- Missing the selected anchor tracker, `python3`, PyYAML, or API key, `allow_remote_judge` not `true`, or an `anchor_tracker.py resolve` error: surface and stop; do not degrade silently.
- Three consecutive gate runs on the same bead with the same failing set: escalate to the user rather than editing the plan again.

Maintainers only: the complete resource index is in
`references/reference-catalog.md`; ordinary workflow execution does not load it.
