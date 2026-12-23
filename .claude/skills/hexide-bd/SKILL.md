---
name: hexide-bd
version: 0.2.0
description: Route Hexide bead-based work by mode — waves (/hexide-bd --lite or --swarm) and hot-fix (/hexide-bd hot-fix); each mode has its own reference.
requires:
  cli:
    - name: bd
      minimum_version: 1.3.0
    - name: git
    - name: gh
    - name: atm
    - name: atm-bd
---

# Hexide BD

Invoke `/hexide-bd --lite`, `/hexide-bd --swarm` or `/hexide-bd hot-fix`; select exactly one mode, then read only that mode's reference. Lite selects current team devs by `level:`; swarm uses a fresh dedicated `hexide-bd-dev` per crate and a per-wave `hexide-bd-architect`. Modes differ only in roster. Both follow `.atm-bd/hexide-bd-base/resources/parallel-work.md` rule 2. QA and review run once after all wave work, never per bead.
`bd ready` determines readiness; follow ADR-HXB-0001 through fix-only convergence.
A module is an owned crate, package, repository, dependency or dependant.

## Step 1 — Verify CLI Installation

Run the CLI check in `.atm-bd/hexide-bd-base/resources/installation-and-troubleshooting.md`; require every CLI.

## Modes

| Mode | When | Reference | Pour |
|---|---|---|---|
| plan | phase planning | `../hexide-bd-planning/SKILL.md` | none |
| `--lite` / `--swarm` | wave 1 onward; wave-end at freeze; phase-end after mvp-done | `modes/wave.md` | `hexide-wave`, `hexide-wave-end`, `hexide-phase-end` |
| `hot-fix` | one or more issues, expedited phase | `modes/hot-fix.md` | `hexide-hotfix`, then `hexide-wave-end` (conservative) and `hexide-phase-end` |

## Scope

- **Wave 0**: beside planning, one agent per module, all parallel on one worktree, to a fixed contract.
- **Wave 1 onward**: `/hexide-bd --lite` or `/hexide-bd --swarm` after plan reaches trunk and trunk merges into integration; see `hexide-bd-planning`, `../hexide-bd-planning/references/start-and-transition.md`.

## Roles

| Role | Who | Lives |
|---|---|---|
| Lead | team lead | phase; assigns ready tasks and executes landing |
| Architect | scripted `hexide-bd-architect`, named `hex-arch-<wave>` | one wave; restarts from wave in progress |
| Dev | `hexide-bd-dev` as `<level>-<short>-<prefix>` (swarm; lite: current dev by `level:`); f fast, n normal, h hard | first ready bead until none remain, then shutdown |
| Hexide reviewer | `hexide-bd-reviewer` per active vertical slice | one review |
| QA | project QA teammate and reviewers | wave QA beads |
| Oversight | agent speaking with owner | phase; receives escalated decisions |

Architects restart each wave, reading only files and beads.

## Rules

- Merge record updates to trunk, then cherry-pick to stack top. Never edit records on wave branches.
- No undocumented features: public items/behaviours absent from records are findings.
- Tests satisfy requirements. QA flags code without tests. This process never asks for more tests.
- No per-task QA or separate sanity agent: the close hook checks per `diagrams/dev-fix-close.yaml`.
- State lives in beads; no file tracks state.
- No owner questions during waves. Decisions are beads.
