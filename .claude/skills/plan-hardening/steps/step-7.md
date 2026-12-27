# Step 7 — Focused Plan QA (profile QA role)

## Execute

**1. Hand off to the plan gate**

Run the pattern's plan validator and fix all blocking findings. Confirm the
wave table's critical path, width and `must_follow` count. Then
follow the active profile's documented plan-gate procedure to dispatch the
review to the profile QA role. If that profile provides no plan gate, report the
missing gate instead of claiming plan QA has passed.

Use `step-6` fenced JSON only to confirm that the expected plan changes were
made. Do not invent QA scope from memory.

**2. Handoff**

After the QA task is sent, the plan gate owns reviewer execution, reporting,
fix routing and recheck rounds. Do not route QA findings back through local
`/plan-hardening` steps.

## Hard stops

- the pattern's plan validator does not pass: do not dispatch; fix the plan first
- an open `stage:plan-finding` bead for the phase: route it to Step 5 first
- `step-6` fenced JSON from the Step 6 response is missing or malformed: do
  not advance; send a correction request immediately and identify the missing
  or malformed fields explicitly
