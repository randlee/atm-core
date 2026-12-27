# What a dev bead contains

A dev bead holds exactly the brief sent to a dev agent, never already-written code (Owner, 29 Nov 2026). It has two halves.

## The common half

<!-- Profile-local role path awaits https://github.com/randlee/atm-bd/issues/490; migrate to the base and remove this comment when the fixing release lands. -->
Every dev agent shares the Constraints and Execution Steps of `.atm-bd/hexide-bd-lite/roles/hexide-bd-dev.md`: edit only your module; implement stated signatures; write real, small code; copy working code where available; make tests satisfy records; request missing lower-module items instead of editing them; wait and retry when another module is mid-edit; close only on proof of completion.

Commit dev work with the bead id (`commits.md`); git writes are permitted. Notes are the bead's closing result.

## The per-module half

The bead must state:

| Part | Content |
|---|---|
| Worktree | Wave commit it was cut from; the worktree is the one with `branch` checked out, found at assign time |
| Module | Name and editable paths; all others read-only. Bead is a child of its wave |
| Assignee | `<level>-<short>-<prefix>` (e.g. `f-types-agt`), set at pour; level picks model |
| Instruction | Triggering owner's words, quoted with their time |
| Records | Requirement and decision ids served; anchors to pass; records stack branch, when applicable |
| Tasks | Numbered, each checkable |
| Signatures | New public items only: types, traits and method signatures as code |
| Sources to copy | Working-code files and line ranges to start from |
| Commands | Module commands that must pass, including project check, test and lint |
| Retry limit | How long and how often to wait when another module is mid-edit |
| Report | Required closing-result contents |

Each dev bead carries metadata `{module, short (phase-unique, `^[a-z]{2,7}$`), paths, commands, branch}`, plus `base_commit` once the wave starts, parent = its wave, and labels `wave:<n>`, `module:<short>` and `stage:dev`.

## Edges

A bead needing code another bead is writing has an edge to it. Edges alone order work; no hand-written waves inside a wave.
