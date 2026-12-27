# Hexide as an atm-bd profile

The `hexide_bd:PhaseProfile` plugin registers Hexide’s own hooks through `atm-bd start` and `stop`.

- Keep it understandable to the lead, architect and a person (owner, 30 Nov 2026).
- State lives only in beads; no file tracks state. Add no config files to manage; discover what software can.

## Phase file

The phase file contains `phase`, `team` (one team), `phase-lead` (a roster member), optional `integration_branch`, optional `external_repo`, and `[plugin]` with `profile = "hexide-bd-lite"` and plugin-specific keys. Hook scripts come from the installed profile (ADR-ABD-0001). Select lite or swarm staffing; discover waves, modules and the DAG from beads.

Render `phase.toml.j2` with sc-compose into `.atm-bd/phase-<x>.toml`.

## What is read from beads

| Question | Answer from |
|---|---|
| What is ready | open beads with closed blockers (`bd ready`) |
| Who does a bead | assignee, set at pour |
| What order | edges |
| Is the phase over | root bead closed |

## Agent names

Name devs `<level>-<short>-<prefix>`: difficulty, module short name, project bead prefix, unique on the host. Example: `f-types-agt` is fast for `sc-agent-types` in the `agt-` project.

- Every module has one `module:<short>` label (`sc-agent-types`: `types`; Q35).
- Use atm-bd difficulties `fast`, `normal`, `hard`, abbreviated `f`, `n`, `h` in names.
- Pour sets assignee and level; the same agent takes another bead only with the same assignee.
- Names omit wave, bounding them to three per module; each agent is an ATM roster member with inbox.
- Launch maps names to windows/panes for lookup; over four agents per window is awkward.

Architect: `hex-arch-<wave>`; reviewer: assignee set at pour.

## Agent pool

Sole difficulty/model source: `DIFFICULTY_MODELS` in `randlee/atm-bd-orchestration`, `plugins/atm-bd-orchestration/skills/atm-beads/scripts/plan_contract.py` (read at `994b312`). Hexide adds no table.

In that file, `model_matches` matches roster `model` strings containing the class name; `difficulty_tiers` permits that difficulty and one above.

## Agent lifetime

Swarm lifecycle is planned: launch devs for ready work and the architect per wave; stop them when their work ends.

## Task-close hook

Hook rules: `diagrams/hook-strategy.md`; each hook's spec is its `diagrams/*.yaml` (shipped in the hexide-bd wheel).

Before closing its last task, an agent files every known issue as a bead for the architect. No separate clean-up task.

## Files in the profile

| File | Purpose |
|---|---|
| Phase TOML | names the installed Hexide profile; hooks and cron come from the profile |
| `hexide_checks.py` | task hooks (see `diagrams/hook-strategy.md`) |
| `*-assignment.xml.j2` | assignment templates |
