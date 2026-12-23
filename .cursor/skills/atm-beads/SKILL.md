---
name: atm-beads
version: 0.20.3
description: Plans written as beads. Use when writing, validating or importing a phase plan into beads, or when pairing an ATM task with its bead (claim, start, close).
requires:
  cli:
    - name: bd
      minimum_version: 1.3.0
    - name: atm
    - name: sc-compose
    - name: jq
---

# ATM Beads

Beads are the plan and the work graph; ATM tasks are the dispatch and the
span. The phase is an epic with sprint containers; the selected profile defines
the execution beads. A bead id is the ATM
`task_id`, and the two open and close together.

## Step 1 — Verify CLI Installation

Run this before anything else in the skill:

```bash
for c in bd atm sc-compose jq; do command -v "$c" >/dev/null && echo "ok $c" || echo "MISSING $c"; done
bd version    # 1.3.0 or newer
```

If anything is missing or too old, **read
[`references/installation-and-troubleshooting.md`](references/installation-and-troubleshooting.md)
before proceeding.**

## Identity

- `ATM_IDENTITY` and `BEADS_ACTOR` are already in every agent's environment
  and are equal: the bare pane name (for example `worker-1`), never an alias (`{{ bead_prefix }}-lead`) and
  never a model class (`terra`).
- A bead's assignee is the recipient's `ATM_IDENTITY`, set at dispatch; a planned bead carries only `difficulty`.

## Lifecycle

Every assignment is one ATM task and one bead, opened and closed together,
and the task id is the bead id: `bd update <bead> --claim` then
`atm task start`, and `bd close <bead>` with
`atm task close <bead> completed --template <complete> --vars <file>`. The
templates and the not-ready rule are in the selected profile skill. A
push or progress report closes neither.

## Resources

Read only the one the current job needs.

| Resource | Read when |
| --- | --- |
| `.atm-bd/atm-beads/resources/planning.md` | writing or reviewing the plan: the phase root, sprint containers, their fields, metadata and stack order |
| `.atm-bd/atm-beads/resources/atm-beads-plan-guidelines.md` | shaping the sprints themselves: boundaries, closure, tracks, waves, naming (read "sprint doc" as "sprint bead") |
| `.atm-bd/atm-beads/resources/importing-md-plan.md` | importing an existing markdown plan into beads: one sprint doc, or a whole phase; includes the missing-info checks |
| `.atm-bd/atm-beads/resources/troubleshooting.md` | a claim, close or assignee looks wrong, or `bd ready` misses assigned work |

Pour the phase root and each sprint bead on the first write, the moment it is
nameable, then edit the bead as every later fact arrives (`bd update
--append-notes`, `--body-file`); never hold the plan in context or in a draft
file to pour later. The plan takes the shape the operator asked for: a plan
asked for as "mostly code" is mostly code, with the template's prose fields
one line each or absent. Before a sprint is nameable, write to a `stage:plan`
notes bead under the root (`<root>.plan-notes`: open facts, references, a
checklist of what the plan still needs; the validator accepts it) and move
each item into its sprint bead as the shape settles; it closes at plan review.

Set `[plugin].profile` in the phase file to the profile chosen for the plan.
Follow that installed profile's pour guidance for pour and repour.
Export the index and DAG with `atm-bd plan-export --phase <x>` and commit them
with the phase file on the integration branch before plan review.

## Validation

Validation is mandatory before plan review and before the first dispatch.
Run `atm-bd verify --phase <x>` from the repository root and fix the findings.
