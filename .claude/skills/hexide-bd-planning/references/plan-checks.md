# Plan checks

Print one line per problem:

`<file or bead>: <what is wrong>. Fix: <what to write>`

Checks use files and beads without model calls. Reviewers retain judgement; their findings are beads in the same form.


| # | Check | Example line |
|---|---|---|
| C1 | Generated phase file parses through atm-bd’s `load_phase_config`; its `[plugin]` profile imports; after `atm-bd plan-export --phase <x>`, `atm-bd verify --phase <x> --plan plans/phase-<x>/phase-<x>.beads.jsonl` prints `valid`; `plans/phase-<x>/` is committed with the plan | `phase-o.toml: PHASE_CONFIG_INVALID. Fix: regenerate with corrected inputs` |
| C2 | Phase epic exists with the title pattern | |
| C3 | Intent file exists and is nonempty; anchors file parses; each anchor contains the user's verbatim words; each locked anchor has a recorded passing screen | `ANC-004: no provenance. Fix: quote the user` |
| C4 | Each layer-record module has a boundary file and a record folder containing records; boundary lint passes | `docs/<module>/: no records. Fix: write the module's requirements with the record template` |
| C5 | Records parse, have unique ids, and reside in layer-record modules or cross-module folders | |
| C6 | Each `plan-records-pass` bead's notes list its fixes; none open | |
| C7 | Wave containers (`hexide-waves`, ref `waves`) attach under the phase root; each `hexide-wave` attaches under `<root>.waves-wave_<n>` with ref `wave`, using `sc-compose bead attach --request <formula_name>.request.json --json` with `.atm-bd/hexide-bd-base/formulas/`, `branch` and, once started, `base_commit`. Once poured, landing beads order LandStack → phase review → findings audit → LandPhase per `.atm-bd/hexide-bd-base/resources/phase-lifecycle.md` | `<wave>: missing formula or branch; pour with both`. `<phase>: missing landing order; link landing beads` |
| C8 | Dev/review/finding beads are wave children, except parallel-work children under their coordinator; each dev/fix bead's label or assignee identifies its module, which contains its paths; apply `.atm-bd/hexide-bd-base/resources/parallel-work.md` rule 9 to same-crate dependencies | `<bead>: missing wave parent. Fix: parent it under its wave` |
| C9 | Each sprint cites its `plan-wave-design` section | |
| C10 | Each sprint lists every record id plan.toml associates with it; each id exists | |
| C11 | Each record a records pass associated is listed by a sprint | |
| C12 | Naming another module's item requires an edge to a bead in that module | `<bead>: uses <other module>::<Item>, no edge. Fix: add the blocks edge` |
| C13 | Graph is acyclic; `bd ready` returns at least one bead | |
| C14 | Every wave, fix waves included, has Hexide (`.atm-bd/hexide-bd-base/resources/hexide-sprint-plan-guidelines.md`) and quality-mgr review beads blocked by its dev beads, and no dev bead is blocked by an earlier wave's review, QA or triage bead ("devs keep working, critical review catches up w/ them. having dev sitting around while review and triage is a big waste of time." (Rand)); every fix/finding pair has a non-blocking `related` link; fix/QA placement follows ADR-HXB-0001 | |
| C15 | Every dev/fix/QA bead has exactly one matching `stage:dev`/`stage:fix`/`stage:qa` label, `metadata.phase = <x>`, and an existing `.atm-bd/phase-<x>.toml`; subtask children use only `stage:subtask` and are not dev beads | `<bead>: missing stage:dev label or metadata.phase. Fix: set both at plan or pour` |
| C16 | Mechanically check each parallel-work parent and its children against `.atm-bd/hexide-bd-base/resources/parallel-work.md` rule 9 | `<bead>: violates rule 9. Fix: correct parent brief and children` |
| C17 | Beads declaring source implementations name repo and path/commit; atm-bd-orchestration queues/cron/console sources have recorded prior architecture review (REQ-HXB-0007) | `<bead>: source missing. Fix: name repo and path/commit`; `<bead>: atm-bd-orchestration copy without architecture review. Fix: record prior review` |

Never edit the script, plan or graph to make it pass. Exit 0 only with zero problem lines. Print results to stdout, errors to stderr; never silence stderr.

Check record/work beads for briefs; record briefs require covering every source obligation. Dev briefs follow `.atm-bd/hexide-bd-base/resources/dev-bead.md`, not signatures of already-written code.
