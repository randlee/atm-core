# Phase bx — architect final review (fenix@atm-dev)

Pinned integration head: `origin/integrate/phase-bx` = `829377cdf0c28b2d65cb748cbb99810057789c86`.
Stack top under landing: PR #2746 (`wave/phase-bx-4`).

## Finding triage

Source: `bd list -l phase-bx -l stage:finding --all` (58 finding beads).

- **Closed with fixes: .54 to .61, .63 to .65.** Each fix landed in a wave-3 or wave-4 fix bead, and each was triaged when its wave ended. No new triage was needed.
- **Open or deferred, carried to the next phase (label `phase-by-carry`): .9 to .22, .25, .29 to .48, .62.**
  - These come from the wave-1 and review_2 aggressive runs over atm-storage-rusqlite and atm-http-runtime.
  - They are removal or simplification findings outside phase bx's scope (sc-error migration and dependency upgrades). None is a defect that sc-error introduced.
  - None is reopened, and no frozen wave is touched.
- **Phase-end `phase_review`: still open.** It has filed no findings at this pinned head. If it files any, they will be triaged into wave 5 under this same bead's rules.
- **Landing blockers already poured into wave 4:**
  - `lintfix-fix_bx_lint`: just lint, which is now green.
  - `admitfix-fix_admission_test`: the race in `loopback_connection_admission_stops_before_router_work`. The test is being redesigned as a deterministic capacity proof.
  - `winwheel-fix_win_query_wheel`: the atm_query Windows wheel fails with a DLL load error. The wheel ships to PyPI, so the fix makes the wheel self-contained rather than skipping the check.

No non-adversarial additions were accepted. No new finding beads were created.

## Removal accounting

These are the finding beads that carry a `lines_saved` estimate.

- The Estimated, Kept, Obsolete and Pending columns sum the reviewers' original estimates.
- The Landed column sums the measured net reduction in production lines, as counted by sc-lint `line-counts`.

| Crate | Estimated | Landed | Kept | Obsolete | Pending |
|---|---|---|---|---|---|
| atm-error | 48 | 0 | 0 | 0 | 0 |
| atm-graft-python | 28 | 0 | 0 | 10 | 9 |
| atm-http-runtime | 190 | 0 | 0 | 0 | 190 |
| atm-query-python | 57 | 7 | 34 | 0 | 0 |
| atm-storage | 220 | 34 | 0 | 0 | 0 |
| atm-storage-rusqlite | 321 | 0 | 0 | 0 | 321 |
| workspace | 10 | 0 | 0 | 0 | 5 |
| **total** | 874 | 41 | 34 | 10 | 525 |

### Measured evidence

All figures are sc-lint `line-counts` production totals, measured in detached worktrees.

- **.56 to .59: commit 39e51683f, the w2fix-fix_w2_error_dedup bead.** The net change is -34: atm-storage -183, atm-error +142, atm +7. It is counted once, on .56, and filed under atm-storage. .57 to .59 record 0 and a pointer to .56.
- **.60 and .65: commit 5fd8eb41f, the fix_w3_query_py bead.** atm-query-python changes by -7. It is counted once, on .60.
- **.61: commits 7628ad315 and 7a5499041, the fix_w3_graft_py bead.** atm-graft-python production lines are 1917 before and 1917 after: the helper was added and then reverted. The duplicate test that was removed counts as test lines, not production lines.
- **.27 and .28** were already recorded as landed with 0 production lines, because the changes were to manifests only.
- **.63** is kept: the wheel smoke is the only coverage of the installed wheel and has caught real defects twice, the PyTuple crash and the Windows DLL load failure.
- **.64** is obsolete, because the helper removes no lines.

### Phase-wide outcome

- The review findings estimated 874 removable lines. Of those, 41 landed, 34 were kept, 10 are obsolete, and 525 are carried to the next phase (`phase-by-carry`). The atm-http-runtime and atm-storage-rusqlite simplification backlog accounts for most of the carry.
- Estimates for the landed findings totalled 305 lines, but the measured reduction is 41. This shows the w2 deduplication moved code into atm-error rather than deleting it.

### Rows without a removal estimate (not counted)

Beads .2, .3, .8, .9, .21, .23 to .26, .29, .36, .38, .48, .54 and .55 carry neither `lines_saved` nor `crate`. They are findings that do not remove code, so the table leaves them out rather than showing them as blank-crate rows.
