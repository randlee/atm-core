# Planning in Beads

The plan is written to beads, not to markdown files. The phase is a root
bead (an epic, or a feature under the Development epic). Every sprint is a
sprint container under it; the selected profile pours its execution beads
under the container. The dependency edges are the order. There is no phase plan or sprint doc to keep
in sync: `bd show <bead>` is the plan.

Shape the sprints with
`.atm-bd/atm-beads/resources/atm-beads-plan-guidelines.md`. Where it says
"sprint doc", write the same content into the sprint bead as below. The
stack rules below override the guidelines' track stacks.

To turn an existing markdown plan into beads, use
[`importing-md-plan.md`](importing-md-plan.md) instead.

## Writing The Plan

The templates below document the bead fields; create the beads directly and
edit them as planning proceeds. The selected profile owns the execution graph.

| Bead | Template | Id |
| --- | --- | --- |
| phase root | [`plan-root.json.j2`](../templates/plan-root.json.j2) | `<prefix>-phase-<x>` |
| stack ledger | [`stack-bead.json.j2`](../templates/stack-bead.json.j2) | `<prefix>-phase-<x>.stack` |
| sprint container | [`sprint-bead.json.j2`](../templates/sprint-bead.json.j2) | `<prefix>-<x>-<n>` |

1. Run `bd doctor --json`, then identify the phase root, lead, integration branch,
   sprint boundaries and dependencies from the user's source and repository.
   Write the phase intent to a repository documentation file that
   plan-anchoring can read (plan-anchoring itself is optional): the phase
   goal, every deliverable, and what is out of scope, in prose. Commit it
   with the plan.
2. Create the phase root, stack ledger and sprint containers directly in Beads.
   Record each sprint's deliverables, acceptance criteria, ownership and metadata
   on its container. Add `blocks` edges for hard prerequisites. Beads are the plan.
   Use `bd create --id <root> --type epic --metadata <root-json> <title>` for
   a new root, with `phase` and `integration_branch` in its metadata. Set the
   phase file's `root` to that ID. Create `<root>.stack` as a task with
   metadata containing `trunk`, `stack_number` (null until assigned), and
   `layers` (initially `[]`). Create each sprint container with an explicit ID,
   `--labels phase-<x>,stage:<container-stage>`, a description, acceptance
   criteria, and the sprint metadata described below. For each new stack or
   container, add its parent edge with `bd dep add <child> <root> --type
   parent-child`; do not combine `--id` and `--parent` on `bd create`. Each
   `must_follow` becomes a `blocks` dependency from the dependent dev bead to
   the predecessor's dev bead when the profile's pour hook attaches them.
   Check that each ID is unused before creating it; inspect an existing root
   rather than overwriting it. Preserve the phase file's existing settings.
3. Run `/plan-hardening` on the phase beads before dispatch. Read `.atm-bd/phase-<x>.toml` for `[plugin].profile`; the profile's
   `.atm-bd/<profile>/resources/pour.md` documents the profile's pour hook. Follow that reference to
   attach the execution graph and inspect its receipt.
4. Read the phase file's repository-relative `plan` path. Run
   `atm-bd plan-export --phase <x>` to write the console index, beads export
   and DAG beside that configured path. Commit those exports and the phase
   file to the integration branch, then run `atm-bd verify --phase <x>` to
   compare the committed index with the live graph. Re-export, commit and
   verify after each plan change; beads remain the source of truth.

## Phase Root

| Var | Content |
| --- | --- |
| `title` | the phase title; the bead title becomes `phase-<x>: <title>` |
| `description` | goal and the sprint table |
| `design` | phase-level architecture decisions, the boundaries in scope, retained gates |
| `acceptance_criteria` | the phase-level gates |
| `plan_scope`, `parent` | `feature` under the Development epic, or `epic` with no parent |
| `integration_branch` | required: `integration_branch_pattern` from the repository configuration with `{phase}` = `<x>`; the exported index and phase file are committed to this branch |

## Sprint Container

| Var | Content |
| --- | --- |
| `title` | the sprint title; the bead title becomes `<sprint>: <title>` |
| `description` | goal, deliverables, required work, and what the sprint does not close |
| `design` | public contract, types, code samples, exact targets |
| `acceptance_criteria` | acceptance criteria and the validation commands |
| `parent` | the phase root |

Its labels (`phase-<x>`, `stage:sprint`, `stack:<stack>`, `train:<t>` when
set) and metadata come from these required vars:

| Var | Value |
| --- | --- |
| `sprint` | `d-5` |
| `stack` | `phase-<x>`: the phase is one stack |
| `layer` | planned position, 1 = bottom |
| `branch` | `sprint/<phase>-<n>-<slug>` |
| `pr_target` | planned: branch of its nearest `must_follow` prerequisite, the one it builds on, or the root's `integration_branch` when it has none; never a parallel sibling; a lower bound: the PR's actual base is it or a descendant of it |
| `worktree` | `<worktree_base>/<branch>` |
| `relation` | `root`, `must_follow` or `parallel_safe` |
| `closure_type` | from the guidelines' closure types |
| `target_boundary` | the one boundary the sprint closes |
| `owned_paths` | files and crates the sprint owns: its file fence |
| `requirements` | every REQ id that governs the work (`LOG-001`, `OTLP-008`, `ATM-BASE-3`, `NFR-…`), or exactly `["NONE"]` |
| `adrs` | every ADR that governs the work (`ADR-011`), or exactly `["NONE"]` |
| `difficulty` | `hard`, `normal` or `fast`; the plan names no agent |

Optional: `model_class` (`astra`, `terra`, `luna`), `release_train`,
`priority`.

A sprint too large for one agent's context is split at planning into subtasks
under one coordinating dev, never into independent sibling sprints with no shared
context: one agent holding the whole design produces better code. `stage:subtask`
child beads under the sprint container (`<container>.sub-<n>`), each sized for one
background subagent, with `metadata.model_class` set where it differs from the
sprint's. The split sprint's own dev is a frontier-class agent (its `model_class`
says so) that runs each child with a background subagent, merges every
result into its own worktree, and closes every child before closing its own bead;
the lead never dispatches them.

`requirements` and `adrs` are never left empty. The dev reads each listed id
before coding, QA checks the change against each one, and plan review
rejects a list that is missing, names an id that does not exist or does not
govern the work, or leaves out one the work touches. `NONE` is a claim the
author makes, and plan review checks it like any other.

### New Ids

This is the one exception to "the id must exist", and every other file
links here. A sprint may list a requirement or ADR id that its governing
document does not have yet only when both of these hold:

1. the document is in the sprint's `owned_paths`;
2. a deliverable in the bead's description names the id and says the sprint
   adds it.

Plan review checks both; if either fails, the id
is unknown and blocking. QA
checks that the definition landed in the document at the reviewed commit;
if it did not, that is a blocking finding.

Branch and id naming follows the repository's "Plan Naming" in its QA policy
(`policy_path` in the repository configuration) and the shared rules in the guidelines'
"Naming" section; the doc file names there do not apply.

## Stack

- The phase is one append-only `gh stack` on the root's `integration_branch`.
  Only the final phase PR leaves it, for the repository's base branch.
- `layer` is the plan's intent. Layers really stack in the
  order they complete, and the lead records the actual `layer` when it links
  each one; `pr_target` stays the planned lower bound after the cut.
- Relations follow the [plan guidelines](atm-beads-plan-guidelines.md#ownership-and-dependency-relations):
  `parallel_safe` by default, `must_follow` only for a consumed named artifact.

The stack table is a query, not a document:

```bash
bd list -l phase-d,stage:sprint -n 0 --json | jq -r '.[] | [.metadata.stack, .metadata.layer, .metadata.sprint, .metadata.branch, .metadata.pr_target, .assignee] | @tsv' | sort
```

## Checks

Run `atm-bd verify --phase <x>`; resolve its findings before plan review. Plan
review also checks governing IDs, owned paths and the stack relationships.
