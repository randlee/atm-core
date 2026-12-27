# Step 4 — Critical Plan Review (`critical-plan-reviewer`, background)

## Execute

**1. Dispatch the reviewer**

Import the step bead (SKILL.md "Beads", `step` 4, `route_to` `critical-plan-reviewer`). Dispatch `critical-plan-reviewer` as your mode reference directs (SKILL.md "Modes").
Pass a fenced JSON input that includes:
- `source_of_truth`
- `references`
- `worktree_path`
- `branch`
- `review_cycle_limit`
- `review_cycle_index`
- `step-3` fenced JSON

Expected reviewer launch input shape:

```json
{
  "source_of_truth": "phase root bead for phase bc",
  "references": [
    "docs/project-plan.md"
  ],
  "worktree_path": "/absolute/path/to/worktree",
  "branch": "plan/phase-bc",
  "review_cycle_limit": 2,
  "review_cycle_index": 1,
  "reviewed_commit": "abc1234",
  "previous_reviewed_commit": "",
  "findings_hash": "",
  "previous_step_json": {
    "status": "PASS",
    "mode": "plan-hardening-sprint-scope",
    "round_id": "STEP3-R1",
    "round_index": 1,
    "reviewed_commit": "abc1234",
    "previous_reviewed_commit": ""
  }
}
```

Determine `critical_review_cycle_limit` from
`/tmp/plan-hardening-vars.json`. If it is missing, set it to `2` before
launching the reviewer. `review_cycle_index` is the count of completed Step 4
review responses in the current hardening run, starting at `1`.

**2. Check the response**

Read the `critical-plan-reviewer` response and confirm it returns fenced JSON
findings.
The expected output shape is specified inside
`.claude/agents/critical-plan-reviewer.md`.
Do not proceed to Step 5 until that fenced JSON is present and well formed.
If the response is incomplete or malformed, send a correction request to
`critical-plan-reviewer` immediately.
Save the extracted fenced JSON to `/tmp/step-4.json`.

**3. Route by status**

- `PASS` -> proceed to Step 5
- `FAIL` on the final cycle (`review_cycle_index` equal to
  `critical_review_cycle_limit`) is the normal result of this adversarial
  review, not a failed run: update `/tmp/plan-hardening-vars.json` so
  `reviewer_findings_json` contains the Step 4 fenced JSON, then proceed to
  Step 5, which fixes those findings
- `FAIL` on an earlier cycle -> update `/tmp/plan-hardening-vars.json` so
  `reviewer_findings_json` contains the Step 4 fenced JSON, then re-run Step 3
- every Step 4 `FAIL` must be routed to Step 3, or on the final cycle to
  Step 5; there is no accept-and-proceed path
- after Step 3 returns updated fenced JSON, update:
  - `previous_reviewed_commit`
  - `reviewed_commit`
  - `findings_hash`
  - `supersedes_task_id`
  - `replay_nonce`
  then:
  - if the just-completed reviewer response used a cycle index lower than
    `critical_review_cycle_limit`, send the updated payload back to the same
    `critical-plan-reviewer` agent when possible
  - if the just-completed reviewer response used cycle index equal to
    `critical_review_cycle_limit`, do not launch another review
- the reviewer must return all remaining `Blocking` and `Important` findings
  in one pass; newly surfaced findings after a previous round are acceptable
  only if the plan changed between rounds
- if the next Step 4 response repeats the same `reviewed_commit` and the same
  `findings_hash`, classify it as a stale replay and do not open a new Step 3
  round

Example reinjection command:

```bash
python3 - <<'PY'
import json
from pathlib import Path
vars_path = Path('/tmp/plan-hardening-vars.json')
data = json.loads(vars_path.read_text())
data['reviewer_findings_json'] = Path('/tmp/step-4.json').read_text()
vars_path.write_text(json.dumps(data, indent=2) + '\\n')
PY
```

The reviewer output schema includes:
- `findings` for structural `Blocking` / `Important` issues
- `minor_wording` for wording-only cleanup
- `findings_hash` as the stable round fingerprint

**Record the round in ATM**

A background reviewer generates no ATM traffic, so the round is invisible to
`atm search` until it is recorded. After the reviewer returns, send one
`plan-review-notice` (template
`.atm-bd/plan-hardening/templates/plan-review-notice.xml.j2`, installed under
`~/.atm/templates/plan-hardening/`) with `reviewer: critical-plan-reviewer`,
`round_index`, `verdict`, and a one-paragraph `summary`. Send it to
the lead; when the lead runs the round itself, send it to the plan
author from Step 1 with `atm queue` so it never interrupts work in progress.
The template declares `workflow.stage: plan`, which is what makes the round
discoverable (`atm search --team <team> --workflow-stage plan`).

Record the round in beads after every Step 4 response (SKILL.md "Beads"):
file one finding bead per finding (`reviewer` `critical-plan-reviewer`), then close the Step 4
step bead with the status, counts, `reviewed_commit` and `findings_hash`. Add the plan's `critical_path`, `width` and `must_follow` count for the round (from the
`plan-scope-reviewer` `parallelism` block), and each edge with the artifact it consumes, to the close reason. A round that lengthens the
critical path or narrows the width is a regression: name the finding that
caused it, and prefer a boundary re-cut over accepting it.

## Hard stops

- `step-3` fenced JSON from the Step 3 response is missing or malformed: do
  not advance; send a correction request immediately and identify the missing
  or malformed fields explicitly
- reviewer launch input is missing `source_of_truth`, `references`,
  `worktree_path`, `branch`, `review_cycle_limit`, `review_cycle_index`, or
  `step-3` fenced JSON: do not advance; correct the launch payload immediately
- reviewer output is missing or malformed: do not advance; send a correction
  request immediately and identify the missing or malformed fields explicitly
- reviewer output repeats the same `reviewed_commit` and the same
  `findings_hash`: do not advance; mark it as stale replay and request a fresh
  review cycle only after the plan state changes
- reviewer has reached `critical_review_cycle_limit`: do not launch another
  reviewer cycle, do not ask the user what to do, and do not accept the
  findings silently; route the final findings to Step 5
