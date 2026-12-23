---
name: atm-bd-hotfix
version: 0.1.0
description: >
  Run a requested hotfix as a short, autonomous atm-bd phase: one requested
  issue, a phase branch from a recorded base, one or more sprint beads, dev and
  QA rounds, a brief conservative phase-end review, a release from main and the
  phase-end report. Use when a consumer issue must be fixed and released
  quickly, or when the user asks for /atm-bd-hotfix.
---

# atm-bd Hotfix

A hotfix is a normal phase with a narrow scope. It runs under the repository's
installed profile, with the same beads, hooks, cron, roles and phase-end report
as any other phase. What differs is the scope rule, the base, the review depth
and the release. Several hotfixes may run at the same time; each is its own
phase and shares nothing with the others until release.

Repository rules (protected paths, version and release-report rules, release
procedure) live in the repository quality policy,
`.claude/project/quality-policy.md`. Read it before planning and follow it at
every step; this skill does not repeat them.

## 1. Request and scope

The hotfix request is the scope: the issue to fix, the consumer it affects, and
how the consumer reproduces it (the exact failing command and its output).
Record the request verbatim in the phase intent, `intent.md` in the phase's
plan folder as the repository configures it; never assume a fixed folder.

- Nothing outside the request is in scope.
- A trivial defect found on the way, in the code the fix already touches, is
  fixed in the hotfix.
- Any other defect is filed as a bead for a separate phase and does not delay
  the hotfix.
- A change to a path the quality policy protects is out of scope unless the
  request is explicitly about that path.

## 2. Base and branch

Record the base branch name in the phase intent. The base is the repository's development branch
(normally `develop`) unless the request names another. Use the next phase id
from the quality policy's plan naming, and cut
`integrate/phase-<phase>` from the base.

## 3. Plan

Plan with `/atm-beads` and the installed profile, as for any phase:

- a phase root whose description is the request;
- one or more sprint beads, each one deliverable of the fix, with the
  consumer's reproduction as the first acceptance criterion;
  sprints are `parallel_safe` unless a `must_follow` names a consumed
  artifact, and a dev bead depends only on another dev bead;
- the phase-end bead.

Keep the plan to what one agent can do per sprint. Planning is approved before
the phase starts; once started, the phase runs to completion without stopping
to ask the owner.

## 4. Work

Start the phase with the profile's `start` command. Dev and QA run through the
profile's rounds. The architect's triage of each finding drives the fix to a
sound design, not only to a passing check: a fix round that only satisfies QA
without settling the design is not accepted. QA reports findings against the
request and the repository's records; it does not set atm-bd patterns or
design, which stay with the architect. A finding outside the scope rule
in section 1 is filed for a separate phase, not fixed in this one.

## 5. Phase-end review

Run a brief, conservative review of the whole phase diff against the request:
is the requested issue fixed, does the diff stay within scope, and is anything
in it unrelated to the request. Unrelated changes are removed before release.

## 6. Release

Merge the phase branch into its recorded base before the release branch is
cut. Release follows the repository quality policy's release rules. Hotfixes that
land on the development branch close together may be released together when
every gate is satisfied for each of them. The consumer verifies the prerelease
with the reproduction recorded in section 1 before the release is published.

## 7. Phase-end report

Produce the profile's phase-end report, as for every phase, including closed or
cancelled hotfixes. It records the request, the base, each fix round and its
cause, anything filed for a separate phase, and the released version.
