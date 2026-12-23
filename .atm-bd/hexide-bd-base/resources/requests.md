# Requests to a lower module

A dev agent finding a missing lower-module API requests a task; it never edits that module or works around the gap. (Owner, 29 Nov 2026.) The wave architect reviews each request against Hexide rules and rules immediately, without waiting for the next wave.

| Step | Who | What |
|---|---|---|
| 1 | Module B dev | Sends the lead the needed signature, why, and blocked B task; files a request bead for module A in the wave with those fields and a B follow-up bead with the same assignee and an edge to the request |
| 2 | Architect | Refuses targets not in a lower layer of the layer record |
| 3 | Module B dev | Finishes and commits independent work; reports partial to the lead, leaving bead and ATM task open |
| 4 | Architect | Approves (request becomes an A dev bead, running when A is free), answers ("use the existing X"; closes request and readies follow-up), or refuses with reason |
| 5 | `bd ready` | Orders A's bead before B's follow-up |

Requests undecidable under Hexide rules become decision beads (`decisions.md`); follow-ups stay blocked pending decision; all other work continues.

