# The transition from planning to the swarm

Trunk needs enough plan for tools to know work started and consistent first-draft records. After transition, monitoring and dispatch run unattended.

## Before: wave 0

Write the wave-0 build alongside planning on the integration branch, as the phase stack's first layer. Neither waits for the other.

Before the plan gate, export and commit the plan index to the integration branch per `.atm-bd/atm-beads/resources/planning.md`, step 4.

## The transition, in order

1. Plan checks exit 0; no plan-review finding remains open.
2. Complete the plan PR into trunk.
3. Merge trunk into integration, already holding wave-0 work.
4. Signal `/hexide-bd --lite` or `/hexide-bd --swarm`.
5. At plan time, the planner pours every wave’s dev, review and triage beads and the phase-end beads per `/hexide-bd` step 2; reviews depend on dev. Follow `.atm-bd/hexide-bd-base/resources/parallel-work.md` rule 9 for wave sizing and parallel work. Attach phase-end beads with `final_wave_beads` naming the final wave. Pour subsequent finding fixes in wave n, with a non-blocking `related` link to each wave n-1 finding (ADR-HXB-0001).
6. Have `/hexide-bd` run `atm-bd start --phase <x>` from the repository root. It reads `.atm-bd/phase-<x>.toml`, calls plugin start, then registers the profile’s hooks for its team and phase. Continue only on exit 0; on nonzero exit, report stderr and resolve the refusal before dispatch. If the atm-bd install is not trusted, send Rand the stderr; he registers the hooks by hand. Pour nothing until `atm hook list --phase <x>` and `atm cron list` show them: without them the cron creates no ATM tasks and `atm task start` fails.
7. The planner launches the first architect, `hex-arch-1`, with the start script.

Hook scope: `diagrams/hook-strategy.md` rule 1. After step 7, the lead closes finished parents bottom-up and assigns ready beads to their pour-named assignees (`.atm-bd/hexide-bd-base/resources/atm-bd-profile.md`).

## Phase end

From the repository root run `atm-bd stop --phase <x>`: it reads the same config, disables phase hooks and cron schedules for the phase-file team, then calls plugin stop. On nonzero exit, report stderr and resolve the refusal. Each phase config names one team; a second team needs its own phase file, start and stop (ADR-ABD-0001). Start and stop are safe twice; restart is start after stop. No pause command.

## Record updates after the transition

Swarm record changes merge to trunk first, then cherry-pick to stack top. Never edit records on wave branches.

## What the tools read on the trunk

The phase file (`.atm-bd/phase-<x>.toml`, naming `hexide-bd-lite` in `[plugin] profile`), intent, anchors, records, and integration branch. The plan lives in beads. Nothing else from planning lands on trunk.

## Related documents

Look up ADR-ABD-0001, ADR-ABD-0004, REQ-ABL-0027, REQ-ABD-0001 through REQ-ABD-0004, ADR-HXB-0001 and ADR-HXB-0002 through `records.md`. Graph and wave loop: `.atm-bd/hexide-bd-base/resources/parallel-work.md`.
