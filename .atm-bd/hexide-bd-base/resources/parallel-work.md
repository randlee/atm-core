| When | Shape / check |
|---|---|
| Split early | Split into same-wave siblings across boundaries for unjustified boundary crossings, mixed closure types, incomplete-deliverable risks, hidden slipped acceptance criteria or duplicate work. |
| Vertical vs horizontal | Justify cross-boundary vertical slices; horizontal slices without useful parallelism are `OVER-SPLIT`. |
| Independent work | Default `parallel_safe` requires non-intersecting `owned_paths`, contracts and artifacts. Parallel work shares the one wave worktree; see rule 9. |
| Required contract | `must_follow` requires a named type, method, schema object or wire field. Shared-file editing is a split defect: assign one owner, move to contract/integration work, or merge beads. `bd dep add worker-bead api-bead` adds a blocks edge: the `Store.read` worker releases when `api-bead` completes, within the same wave. |
| One dev needs help | Use rule 9's coordinating parent and `stage:subtask` children. |
| Evaluate the cut | Compare critical path (longest dependency chain), width (maximum runnable work) and bead count. Add beads only to shorten the path or increase useful width. |
| Sources | Adapted (Rand 15:09) from `atm-bd-orchestration/plugins/atm-bd-orchestration/skills/atm-beads/resources/atm-beads-plan-guidelines.md`, `planning.md` and `orchestrating.md`; no sanity stage or sprint stacks. |

# Shared wave and parallel-work rules

1. Pour beads continuously while work runs (16:58).
2. Lite and swarm share one orchestration pattern, two staffing modes: lite selects current team devs by level set at pour (16:58, 2 Dec); swarm uses a fresh dedicated dev agent per crate, level and model set at pour (Rand 15:11, 3 Dec 2026; arch-ai 01M8Z2V81KATBP57BZZAWQ3QF5).
3. Every wave freezes before Hexide and quality-mgr review; finding and triage flow follows ADR-HXB-0001.
4. **Findings:** next-wave dev-fix/finder-QA pairs follow ADR-HXB-0001.
5. **FINAL wave:** use ADR-HXB-0001’s freeze and conservative fix-only-wave loop; never patch the frozen wave.
6. Each fix and finding reference each other (17:43 c).
7. **Phase end:** lead assigns quality-mgr the findings audit; it accounts for every finding and confirms completion (17:43 d).
8. Final-wave findings must be small, focused and verifiable per bead, or the phase never converges (16:58).
9. **Work inside a wave** (Rand 15:03, 15:06 and 15:07, 3 Dec 2026; review-cadence sizing relayed by arch-ai, message 01M8Z2HZ5TARY8ADBWED0CP05V):
   - A wave is a review cycle, not a dependency step. Size by review cadence; put parallelism in agents/subagents, not extra waves. Waves may hold many beads, including same-crate dependent chains ordered with `bd dep add <later> <earlier>`, worked sequentially by one dev.
   - Dispatch follows REQ-HXB-0001. Parallel agents work on different crates in the one wave worktree; worktree owners: `skills/hexide-bd-planning/references/naming.md`.
   - For intra-crate parallelism, use one frontier-class coordinating dev parent and `stage:subtask` children `<parent>.sub-<n>`, one per background subagent. Children belong to the coordinator's crate, have no assignee, and are never dispatched by lead, hook or cron. The coordinator runs children, coordinates, merges and applies their results, and closes every child before its own bead. The parent brief's `## Coordination` names these responsibilities.
   - Add a final “merge + validate into the wave worktree” child, owned by the coordinator in the parent brief, with `stage:subtask`, no assignee, and blocked by every other child. The coordinator validates and pushes the wave branch before closing it, so the lead does not close the parent before push.
   - The coordinator prompts each subagent with its child bead from `bd show <child> --json`. Subagents never write beads or ATM; the coordinator applies their results in the wave worktree, then pushes the wave branch so the parent commit is on `origin/<wave-branch>` before closing the bead.

