---
name: hexide-bd-planning
version: 0.2.0
description: Plan a Hexide phase: intake by discussion, PRD or beads, then the hexide-plan formula (skeleton, records, records passes, wave designs, wave cut). Use for a new phase, "plan phase", "hexide planning", "write the plan", or planning to start hexide-bd.
requires:
  cli:
    - name: bd
      minimum_version: 1.3.0
    - name: git
    - name: gh
    - name: sc-compose
    - name: atm
    - name: atm-bd
---

# Hexide BD Planning

Invoke `/hexide-bd-planning [--lite|--swarm]`; default to the phase-file mode. Pass it to `/hexide-bd`.

A module is an owned crate, package, repository, dependency or dependant.

## Step 1 — Verify CLI Installation

Run the CLI check in `.atm-bd/hexide-bd-base/resources/installation-and-troubleshooting.md`; require every CLI. Read `.sc/hexide/context.md`.

## Step 2 — Create the phase

Names and phase fields: `references/naming.md`; record lookup: `references/records.md`.

1. Create the phase epic and its stack ledger from `<harness>/skills/atm-beads/templates/plan-root.json.j2` and `stack-bead.json.j2` (render, `bd import`; hexide lands by branch, the ledger only satisfies atm-bd verify: randlee/atm-bd#432). Phase plan `docs/plans/phase-<x>/plan.toml` names `phase-lead` (task assigner), `architect`, `integration_branch`, `base` (default `develop`), `reduce` crates and targets, and review `ceiling` (default `aggressive`). Review mode per wave, Rand (15 Dec): "conservative is used on last round or two to allow phase to close.  aggressive on first round (possibly 2 when 3+ are planned)."; normal between.
2. The planner creates the plan branch and worktree off the trunk; at phase start the phase-lead creates the reports worktree `<repo>-worktrees/hexide-report/phase-<x>` (`--detach origin/develop`).
3. The planner creates the integration branch and worktree off the trunk or the branch the user names.
4. Supply the `required_variables` from `hexide-wave-end.formula.toml.j2` to every hexide-wave-end pour; `hexide_root` is the Hexide records checkout (README.md, docs/adrs/), distinct from project `records_root`. Use sc-compose to render `.atm-bd/phase-<x>.toml` from `<harness>/skills/hexide-bd-lite/references/phase.toml.j2`; never hand-edit the generated file.

Wave-0 build may start beside planning on integration; see `hexide-bd`.

## Step 3 — Intake: pick one path

| Start | Path |
|-------|------|
| Discussion, or nothing | `references/intake-discussion.md` |
| A PRD | `references/intake-prd.md` |
| A list of beads or bugs | `references/intake-beads.md` |

Run the intake yourself; never delegate it. Screen each anchor for quality; only the user locks it. Use the project's anchoring skill if available. Ask in plain text, never AskUserQuestion. Done when every question is resolved and the user confirms the intent and anchors.

## Step 4 — Pour and run the plan formula

Pour `.atm-bd/hexide-bd-base/formulas/hexide-plan.formula.toml.j2` (`waves` from the intake) per `references/start-and-transition.md`. Run each bead as its prompt directs: skeleton, records, records passes, one design per wave, wave cut. Plan checks (`references/plan-checks.md`) are fixed in the bead that finds them; planning never fails a gate.

The beads write:

- **a. Records**: requirements and decisions using the project's record template, in each module's record folder.
- **b. Modules and responsibilities**: the named-layer record and each module's boundary file.
- **c. Beads**: phase → waves → dev, review and finding beads; the phase also holds the findings audit. Attribute deliverables to modules by label or assignee, not parent. Before cutting a bead, apply `hexide-bd-architect`'s first check: name the need and the record or owner decision it comes from; with neither, cut nothing. Cut beads, including the Designed result for each fix or dev bead, and pour the mandatory wave review per `.atm-bd/hexide-bd-base/resources/hexide-sprint-plan-guidelines.md`; wave size and parallel work follow `.atm-bd/hexide-bd-base/resources/parallel-work.md`. Each record/work bead has a brief; record briefs require covering every source obligation. Include delivered types/traits/method signatures as code, record ids and anchors. The architect labels each planned performance bead `hot-path:<NFR-id>` (ADR-HXB-0002; Rand 16:22). Edges run from beads needing another module's item to beads writing it. Set `base_commit` to the full 40-hex SHA (`git rev-parse HEAD`); pour per `references/start-and-transition.md`.

File each owner decision as a phase decision bead: `<what-must-be-decided>|<recommended>|<options>`; other work continues.

## Step 5 — Transition

After the wave cut, follow `references/start-and-transition.md`: merge plan to trunk, trunk to integration branch, then start `/hexide-bd` in the selected mode.

## Sub-agents

Start with `run_in_background: true`, at most four at once; each returns fenced JSON.

| Use | Agent |
|-----|-------|
| Read one slice of records against the plan | `hexide-bd-records-reader` |
| Fix one module's plan from its fix list | `hexide-bd-planner` |
| Review the plan against the Hexide rules | `hexide-bd-reviewer`, `scope.kind: plan` |
| Prototype a wave design | a dev agent via the phase lead, or a background agent, in a `/sc-git-worktree` `scratch/` branch |

## Rules

- Only records and plan files from this skill land on trunk.
- Never edit checks, anchors or records to make a line disappear.
- Every round writes a file or files a bead.
- Do not ask the user what a record or anchor already decides.
