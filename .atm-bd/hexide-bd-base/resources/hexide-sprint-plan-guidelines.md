# Hexide sprint plan guidelines

Read when cutting waves and beads. In hexide-bd a source "sprint" is a work bead. Wave and parallel-work rules live only in `parallel-work.md`; this file adds the cut and code-growth rules.

## Goal

Independent work: the shortest critical path with the fewest beads. Beads with disjoint owned paths run at the same time. A re-cut that adds beads without shortening the path or widening useful work is a regression.

## Cut from the boundary map

Before cutting, record every crate and boundary the phase changes, the contract change at each, and the dependency edges between them. On each wave bead set `phase`, `branch`, `module`, `paths`, `commands`, and `base_commit` metadata for the wave-end children to inherit. Cut from this map, never from the feature list.

1. **Contract** (short, first): signatures, types, schema, wire fields, error codes, boundary files, records, test doubles, contract tests and shared registry files. Skip when no contract changes.
2. **Boundary** (parallel): one bead per crate, implementing one side of a contract or consuming it against the test double. No stubs; behaviour reaching another crate is named under "Does not close" with the bead that closes it.
3. **Integration** (per feature, not per phase): composition wiring, end-to-end behaviour and user docs. Each feature-level criterion lives in exactly one.

- Cut by layer only when it creates parallel work; otherwise one bead with a recorded `vertical_rationale`. Disjoint features stay vertical. No thin beads: fold a pass-through edit into the adjacent bead.
- One owner per file. An edge names the type, method, schema object or wire field it waits for; "same file" is a split defect. Split a bead that mixes contract, boundary and integration work, or could close with a deliverable missing.

## Designed result

Before pouring a fix or dev bead, the architect reads the current code at the base and writes into the bead:
1. the final signatures and types (as code);
2. the contract on every path it touches: error codes, exit status, machine-output fields;
3. the public items it adds or removes;
4. the behaviour of each changed path, checked against the code. Never assert "behaviour unchanged" without checking each path, and list every consumer of each changed seam;
5. the tests to add or keep (deterministic only);
6. the line budget (`line_budget`, #278). Set each line_budget from the estimate: an increase gets 110-120% of the estimated added lines; a decrease gets 80-90% of the estimated removed lines (e.g. estimate -100 -> budget -90 to -80) (Rand, 17 Dec).

**Measure:** a dev question about contract or design during a sprint is an architect planning defect. The wave-end triage report counts these per wave, as one row next to the line-budget row.

## Code growth

Plan the smallest code that meets the records.

- First ask whether the code needs to exist: a dependency, a lower layer or an unstated requirement each answer no. Each bead lists paths to delete, when any. Replaced code is deleted in the bead that replaces it.
- Surfaces are thin, one composition root wires the runtime, types crates hold types and ports, and tables are data. Every deliverable traces to a record. A plan adds a process artifact only with a named consumer, the observed defect it prevents and its retirement.
- Line budgets and counting: hexide's `<hexide_root>/docs/guidelines/code-growth.md` (Proposed, not approved).

## Naming

One convention per repository, recorded under "Plan Naming" in the repository QA policy (`policy_path` in the repository configuration): phase id form, wave id form, and phase, wave and fix branch names. Its plan directory and file names do not apply. Every wave id and branch follows it. Rules that hold in every repository:

- Phase ids are always lower case (`phase-m`) and run in order a, b, c, ... z, aa, ab, ac, ... Branch names, bead metadata values, labels and template variables are lower case. Prose and titles may use the upper-case display form.
- The slug is the same in the wave bead title and the wave branch name. Slugs use `a-z`, `0-9` and `-` only. No dots, no underscores, no capitals.
- All phase work happens on the phase integration branch. Wave and fix branches are cut from it, or from the top of their track's stack, and their PRs target it or the layer below. Only the final phase PR targets the repository's base branch. `feature/` is not used for wave work.
- The worktree directory equals the branch name, except the detached reports worktree (`naming.md`). Phases before a naming rule keep their existing names. Do not rename merged history.

## Mandatory wave review

Every wave, including fix waves, pours a `hexide-bd-reviewer` review bead; no mode or wave size waives it. It removes unnecessary growth: each finding carries `removes` (expected lines), or the report records no supported candidate. The architect triages every removal finding into a next-wave fix bead or a decline with its reason (ADR-HXB-0001).

## Sources

Fused from atm-bd-orchestration `plugins/atm-bd-orchestration/skills/atm-beads/resources/atm-beads-plan-guidelines.md` (main 2915271ee) and `skills/plan-hardening/sprint-planning-guidelines.md` (0e97058bc, history), and hexide `<hexide_root>/docs/guidelines/code-growth.md` (6cd8727).
