# Hexide BD — hot-fix mode

Routed from `../SKILL.md` (`/hexide-bd hot-fix`). An expedited phase for one or more issues. Reviews are never skipped: landing is blocked by review, QA and triage beads.

## Entry

- Issues come through the phase lead. A well-written issue states what the consumer wants.
- Each issue is **clear** (documented, reproducible) unless it requests an architectural change; then it is **hard**. The lead sets `path` per issue; the architect may upgrade clear to hard.
- An issue that arrives with consumer code or a PR needs no special handling here.

## Branch and landing

- One phase, `phase-<next>`, cut from `develop`. No integrate branch.
- All work lands in one PR into `develop`. More than one dev or fix round: `/sc-gh-stack` each round as a layer and land the stack (parallel PRs into `develop` cost extra CI cycles).
- Publish and prerelease are out of scope; hot-fix ends at the merge into `develop`.

## Flow

0. **Phase start.** Render `.atm-bd/phase-<next>.toml` from `<harness>/skills/hexide-bd-lite/references/phase.toml.j2` with sc-compose and run `atm-bd start --phase <next>` (`../../hexide-bd-planning/references/start-and-transition.md`, step 6) before pouring.
<!-- Profile-local role path awaits https://github.com/randlee/atm-bd/issues/490; migrate to the base and remove this comment when the fixing release lands. -->
1. **Pour.** The lead pours `hexide-hotfix` (`.atm-bd/hexide-bd-lite/roles/lead.md`, Hot-fix pour) with `issues` (`id`, `title`, `description`, `dev`, `path`, `line_budget`, `paths`, `commands`).
2. **Clear issues: devs start at once.** Each clear issue gets a dev bead: reproduce, fix with a regression test, on the phase branch (`<harness>/skills/hexide-bd-lite/references/dev-assignment.xml.j2`).
3. **Architect plan, in parallel** (`<harness>/skills/hexide-bd-lite/references/architect-hotfix-plan-assignment.xml.j2`). Pre-emptively, the architect deploys a `hexide-bd-reviewer` sub-agent to look for overlap in design with current or past work, including resurrecting work recently eliminated. Then the architect analyzes the proposed solution against the current architecture and repo goals, and accepts, reshapes or rejects each issue.
4. **QA reviews the plan** (`<harness>/skills/hexide-bd-lite/references/qa-plan-review-assignment.xml.j2`); findings are beads under the phase root.
5. **Finalize** (`<harness>/skills/hexide-bd-lite/references/architect-hotfix-finalize-assignment.xml.j2`). The architect settles plan-review findings and pours the plan's dev work into `hexide-wave`: dev beads for hard issues, fix beads where clear work differs from the plan.
6. **Review.** At freeze, attach `hexide-wave-end` with `mode = "conservative"` exactly as for a wave (`wave.md`, step 2): `hexide-bd-reviewer` plus quality-mgr, then architect triage.
7. **Fix, re-review, land.** Accepted findings become fix beads in a new stack layer and are reviewed again until clean; `hexide-phase-end` lands the stack.
   `hexide-phase-end` includes the mandatory `hexide_retrospective` report (`retrospective.json` and `index.html`, delivered as a PR), the same as a wave phase.
