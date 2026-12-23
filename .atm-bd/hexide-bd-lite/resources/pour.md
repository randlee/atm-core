<!-- Framework-required profile-local guide: https://github.com/randlee/atm-bd/issues/491. Move to the shared base when the fixing release lands. -->
# Wave attach request

`sc-compose bead attach --request <formula_name>.request.json --json`, run from the repository root; name the request file after the formula it pours (e.g. `hexide-wave.request.json`) so `atm-bd compile` can see which formula each pour uses. Pass no formula argument. Put `rendered_formula` outside `.beads/formulas/`: that selects graph pour. A file in `.beads/formulas/` must be named `<formula_name>.formula.toml`, otherwise sc-compose refuses with `BEADS_FORMULA_OUTSIDE_ACTIVE_REGISTRY`. List values such as `work` go in `compose_variables`, because `--var` passes strings only. Fields: `sc-compose help bead`.

First attach `hexide-waves` under the phase root with ref `waves`, using the same request envelope below with `formula_name` = `hexide-waves`, its matching template/rendered paths, `parent` = `<root>`, and `compose_variables` = `{"phase": "<x>", "waves": ["1", "2"], "phase_lead": "<lead>"}`. This creates `<root>.waves-wave_<n>` containers, labelled `stage:wave` and `phase-<x>`. Then attach each wave's work under its container with ref `wave`, as below.

```json
{
  "schema": "sc-compose/beads/v1",
  "operation": "attach",
  "parent": "<root>.waves-wave_<n>",
  "ref": "wave",
  "working_directory": "<absolute repository root>",
  "template": ".atm-bd/hexide-bd-base/formulas/hexide-wave.formula.toml.j2",
  "rendered_formula": "<absolute repository root>/.atm-bd/hexide-wave-<phase>-<wave>.formula.toml",
  "formula_name": "hexide-wave",
  "compose_variables": {"phase": "<x>", "wave": "<n>", "branch": "<branch>", "base_commit": "<sha>", "parent_branch": "<parent branch>", "trunk": "<trunk>", "stack": 42, "phase_lead": "<lead>", "work": [{"id": "fix_1", "title": "<title>", "description": "<what>", "dev": "<member>", "stage": "fix", "line_budget": -12, "paths": "<paths>", "commands": "<commands>"}]},
  "bead_variables": {},
  "pour_authorization": "CreatePersistentBeads"
}
```

Root formulas such as `hexide-hotfix` still use `operation` = `pour` and `sc-compose bead pour`, without `parent` or `ref`. For wave-end and phase-end attachments, change `parent` and `ref` as their instructions specify and expand the matching `.relations.json` into the request’s `relations` before attaching. Other formulas: change `template`, `rendered_formula` and `formula_name`, and pass the variables in their `required_variables`. Name every `rendered_formula` `.atm-bd/<formula_name>-<phase>-<id>.formula.toml`, never `.atm-bd/phase-*.toml` (reserved for phase files).

Every wave `work` item and hotfix `clear` issue requires an integer `line_budget`, `paths` and `commands`: net production lines, excluding tests (`tests/`, `test_*.py`, `*_tests.rs`, inline `#[cfg(test)]` blocks). A negative budget means the bead must remove that many production lines net; 0 means no growth. Pour refuses missing or noninteger budgets; the architect compares their sum with the wave’s net production delta at triage. Rand (14 Dec 21:07): "line budgets count production code only; test lines never count toward a budget. Never delete a test to get under a budget. A test may be removed only when another test is shown to cover the same behavior, and that proof goes in the PR. Deleting a test to fit is a coverage cut, and QA fails it."
