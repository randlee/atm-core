# Intake: a list of beads or bugs

No item enters the plan unresearched.

1. Read each bead and its related requirements (REQ, ADR, NFR, anchors).
2. Research each item at a fresh develop: reproduce it, root cause at file:line, and whether earlier work removed it (`git log --diff-filter=D`). Close duplicates and already-fixed items with that evidence.
3. Ask the requester a list of questions, each with a recommendation and choices: scope, root cause, fix shape, conflicts with records.
4. Repeat until every item is resolved.
5. Write each resolved item as an anchor, citing its bead.

Done: every item resolved and the user confirms the intent and anchors.
