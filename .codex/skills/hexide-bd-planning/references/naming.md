# Naming: what lands where

`<p>` = project bead prefix; `<x>` = phase letter; `<repo>` = repository directory.

Conventions: `.atm-bd/hexide-bd-base/resources/hexide-sprint-plan-guidelines.md`, Naming.

Status: **existing** = sc-agent convention; **owner** = owner-stated.

| Thing | Name | Status |
|---|---|---|
| Phase epic | id `<p>-phase-<x>`, title `phase-<x>: <one line>` | existing |
| Plan branch / worktree | `plan/phase-<x>` / `<repo>-worktrees/plan/phase-<x>`, off trunk; the planner creates it | owner |
| Integration branch / worktree | `integrate/phase-<x>` / `<repo>-worktrees/integrate/phase-<x>`, off trunk or planning's named branch; the planner creates it | owner |
| Hexide plugin | `[plugin] profile = "hexide-bd-lite"` | owner (Rand Q35, 15:45) |
| Phase file | `.atm-bd/phase-<x>.toml`; fields: `.atm-bd/hexide-bd-base/resources/atm-bd-profile.md`; template: `<harness>/skills/hexide-bd-lite/references/phase.toml.j2` | owner |
| Phase plan, intent, anchors | `docs/plans/phase-<x>/plan.toml`, `intent.md`, `anchors.json`, `anchors.md`; ids `ANC-nnn` | existing; plan.toml: owner |
| Records | `docs/<module>/requirements/`, `docs/<module>/adr/`; cross-module: the same two folders under `docs/` with no module | existing |
| Module boundaries | `boundaries/<module>/<module>.toml` | existing |
| Parallel work | Coordinating parent and subtask children per `.atm-bd/hexide-bd-base/resources/parallel-work.md` rule 9 | owner |
| Phase landing | LandStack → conservative phase review → findings audit and any integration fixes/re-review → LandPhase; `.atm-bd/hexide-bd-base/resources/phase-lifecycle.md` | owner |
| Report folder `<reports>` | `../../hexide-bd/modes/wave.md` Reports | owner (Rand 6 Dec) |
| hexide-review report | `<reports>/hexide-wave-<n>-report.html`: a panel per hexide reviewer, the quality review and the architect, from `<reports>/wave-<n>/<step-id>.json` (`architect.json` for triage); wave-end step `hexide_wave_report` PRs both to `develop` | owner (Rand 6 Dec) |
| Phase hexide report | `<reports>/index.html`: the architect's critical evaluation of how hexide performed, from `<reports>/retrospective.json`; phase-end step `hexide_retrospective` | owner (Rand 6 Dec) |
| Wave-0 branch | `wave/phase-<x>-0`, first stack layer on integration branch | as run |
| Wave branch / worktree / formula | `hexide-waves` under the phase root (ref `waves`); `hexide-wave` under `<root>.waves-wave_<n>` (ref `wave`), from `.atm-bd/hexide-bd-base/formulas/`; `sc-compose bead attach --request <formula_name>.request.json --json`; `wave/phase-<x>-<wave>`; `base_commit` = full 40-hex SHA (`git rev-parse HEAD`); one worktree per wave and touched repo, created and removed by the phase-lead | owner |
| Reports worktree | `<repo>-worktrees/hexide-report/phase-<x>`, `--detach origin/develop`, no branch; created and removed by the phase-lead | owner (Rand 16 Dec) |
| Temp worktree | layout: sc-git-worktree skill; branch: this file; created and removed by the phase-lead | owner (Rand 16 Dec) |
| Wave architect | teammate `hex-arch-<wave>` | owner |
| Dev agent / dev bead assignee (set at pour) | `<level>-<short>-<prefix>`; e.g. `f-types-agt` = fast, module `sc-agent-types`, project bead prefix `agt`; level `f`, `n` or `h`; no wave | owner |
| Module short name | One `module:<short>` label per module (`sc-agent-types` = `types`) | owner (Rand Q35, 15:45) |
| Decision bead | Phase-bead child | owner (Rand Q35, 15:45) |
| ATM task id | Bead id | existing |

## Phase file and close hook

Phase-file fields, mode selection and the close-hook target: `.atm-bd/hexide-bd-base/resources/atm-bd-profile.md`. Look up ADR-ABD-0001 through `records.md`.

Wave freeze, fix-only convergence and fix-to-finding `related` links: ADR-HXB-0001 and `.atm-bd/hexide-bd-base/resources/parallel-work.md`. Resolve record ids using `records.md`.
