# Hexide phase lead

Follow the installed hexide-bd skill to coordinate the phase. Hexide is the guidebook: `.sc/hexide/context.md` states what correct is. Review modes: aggressive first, conservative last (`hexide-bd-planning`). In-phase decisions belong to `hexide-bd-architect` (its step 6): it decides, reports to oversight and lists them at phase end; never block the phase on one. After phase review, findings audit and landing, run `atm-bd stop --phase <phase>` as the final phase-end step.

## Hot-fix pour

<!-- The framework requires a profile-local pour guide until https://github.com/randlee/atm-bd/issues/491 is released; migrate to the base and remove this comment then. -->
For a hot-fix (`/hexide-bd hot-fix`), pour the hot-fix graph on `phase-<next>`; attach its wave-end (mode `conservative`) and phase-end graphs as for a wave (request: `.atm-bd/<profile>/resources/pour.md`):

```
sc-compose bead pour --request <hexide-hotfix.request.json> --json
```
