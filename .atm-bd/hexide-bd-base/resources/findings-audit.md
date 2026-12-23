# Phase findings audit

Quality-mgr owns one findings audit for the phase after the stack lands on the integration branch. Pin and report the integration branch and full head SHA. Inventory every phase finding, including closed and nested findings: use `bd list --all -l phase-<phase> -l stage:finding -n 0 --json`, the phase's complete bead tree and its review reports. Reconcile and deduplicate by bead ID; a missing bead or unexplained mismatch is unresolved.

Quality-mgr may delegate disjoint findings to fast agents, then must reconcile every returned ID against the full inventory. For each fixed finding, read the related fix, its recorded commit and the relevant evidence; verify the fix commit landed on the pinned integration branch, for example `git merge-base --is-ancestor <fix-sha> <integration-sha>`, and check the current source or focused test. For each rejected finding, verify that it is closed with a rejection reason. A missing fix, SHA, landed change, reason or evidence remains unresolved; do not infer success from a closed status.

Report one line per finding: `finding id | fix SHA | landed yes/no`, or `finding id | rejected | reason`. Include the inventory total, the pinned integration SHA and all unresolved IDs. An empty inventory is explicit. Quality-mgr owns the report and may report completion only when every finding is accounted for; route unresolved work to the lead.

Responsibilities adapted from sc-agent's `atm-bd-orchestration/references/post-mortem.md`: complete inventory, evidence at the integration commit, accountable dispositions and an auditable report. Hexide uses `bd`, Git and fast agents for the mechanics.
