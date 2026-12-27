# Phase lifecycle

Owner: Rand, 5 Dec 2026. The same for hexide-bd-lite and hexide-bd-swarm; the modes differ only in roster (the `hexide-bd` skill). Rows marked (#131) or (#134) describe those PRs' shipped state, which this doc lands with. Reports: the `hexide-bd` skill, Reports.

"There should beads for all reviews/triage poured as part of plan." (Rand)

## Plan

| # | Step (Rand) | Owner | Formula / prompt | Command |
|---|---|---|---|---|
| 1 | Plan | lead + `hexide-bd-planner` | the `hexide-bd-planning` skill; phase file from `phase.toml.j2` | `sc-compose` renders `.atm-bd/phase-<x>.toml` |
| 1a | Attach every wave | lead | `hexide-waves` under the phase root, ref `waves`; `hexide-wave` under `<root>.waves-wave_<n>`, ref `wave` (`.atm-bd/hexide-bd-base/formulas/`): one `stage:dev` bead per item, assignee, `phase-<x>` label, metadata phase, wave, branch, base_commit (the worktree is the one with `branch` checked out, found at assign time) | `sc-compose bead attach --request <formula_name>.request.json --json` |
| 1b | Pour every wave's review + triage | lead | `.atm-bd/hexide-bd-base/formulas/hexide-wave-end.formula.toml.j2`: `hexide_wave_review_<n>` (stage:review, phase lead), `quality_wave_review` (stage:qa, quality-mgr), `hexide_wave_triage` (architect, needs both), `hexide_wave_report` (lead, needs triage) | `sc-compose bead attach --request <formula_name>.request.json --json` |
| 1c | Pour phase-end beads | lead | `.atm-bd/hexide-bd-base/formulas/hexide-phase-end.formula.toml.j2`: `land_stack` (blocked by the last wave, including its `hexide_wave_report`), `create_pr`, `phase_review`, `findings_audit`, `architect_final_review`, `fixes_re_review`, `hexide_retrospective` (architect), `complete_pr` (LandPhase, needs `hexide_retrospective`), `stop_phase` | `sc-compose bead attach --request <formula_name>.request.json --json` |
| 2 | Plan hardening, with QA review and validation | QA + plan reviewers | `plan-checks.md` | none |
| 3 | Plan docs merge to `develop` | lead | `start-and-transition.md` | `gh pr merge` |

## Waves

| # | Step (Rand) | Owner | Formula / prompt | Command / message |
|---|---|---|---|---|
| 4 | `atm-bd start --phase <x>` | lead | registers `task.close`, `task.assign` (#131), `task.start` hooks and the skill's `cron.py` (#134, every minute) | `atm-bd start --phase <x>` |
| 5a | Dev work | dev | prompt `dev-assignment.xml.j2` | cron: `task.assign` to the bead's assignee; dev: `atm task start <id>`, then the fenced `atm task close` in `dev-assignment.xml.j2` |
| 5b | Wave-end review | `hexide-bd-reviewer` + quality-mgr | prompts `review-assignment.xml.j2`, `quality-wave-review-assignment.xml.j2` | cron `task.assign` when the wave's dev beads close |
| 5c | Triage (pour fix beads) | `hexide-bd-architect` | prompt `architect-triage-assignment.xml.j2`; fixes poured with `hexide-wave.formula` into the next wave | cron `task.assign` when both reviews close |
| 5d | hexide-review report | lead | `hexide_wave_report`: `land-assignment.xml.j2`, `hexide-report-render.py`; PR off `develop` into `develop` | cron `task.assign` when triage closes; next-wave dev never waits on it |
| 6 | Fix all findings | dev | as 5a | as 5a |

"Declined finding is closed with reason. Findings with fix have reference or edge to fix." (Rand)

Every close goes through the `task.close` hook. Its behavior is the diagrams `dev-fix-close.yaml` and `qa-close.yaml` (shipped in the hexide-bd wheel under diagrams/), each naming its own ADR; nothing here restates it.

## Land

| # | Step (Rand) | Owner | Formula / prompt | Command |
|---|---|---|---|---|
| 7 | Land stack | lead | prompt `land-assignment.xml.j2` | per `land-assignment.xml.j2` |
| 8 | PR to `develop` (or base) | lead | `create_pr`: `land-assignment.xml.j2` | `gh pr create --base <base>` |
| 9 | Phase-end review + findings audit + architect final review | QA, quality-mgr, `hexide-bd-architect` | `findings-audit-assignment.xml.j2` (finding inventory), `architect-final-review-assignment.xml.j2`, then `hexide-retrospective-assignment.xml.j2` (phase hexide report, process-improvement beads) | cron `task.assign` |
| 10 | Fixes | dev | as 5a | as 5a |
| 11 | Complete the PR to `develop` | lead | `complete_pr`: `land-assignment.xml.j2` | `gh pr merge <pr> --match-head-commit <sha>` |
| 12 | `atm-bd stop --phase <x>` | lead | unregisters hooks and cron | `atm-bd stop --phase <x>` |

"Post-mortem verifies every finding has fix that landed (or finding was rejected with reason)." (Rand)
"Cron stops only at `atm-bd stop --phase <x>`" (Rand, 15:34, phaseprofile-design.md).
