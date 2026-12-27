---
name: implements
version: 0.12.12
description: Check that the code a record points to meets each statement and implements each Mermaid edge.
---

# Implements check

Use `implements` at QA, phase-end review and final PR review to ask whether
the code a record points to does what the record says (REQ-JEV-0228..0231).
It is a review-time check, not documentation generation.

```bash
uv run --script "$J" implements --adr ADR-EX-0003 --req REQ-EX-0009 \
  --index index.json --checkout urn:raptor:repo:example=../example --dry-run
uv run --script "$J" implements --adr ADR-EX-0003 --index index.json \
  --checkout urn:raptor:repo:example=../example --project <project> --run-name review-1
```

**Code pointers come only from Raptor.** judge-jev reads the
`implementation_pointers` rows (and the records) of one Raptor snapshot: its
JSON `--index` or its SQLite `--db`; it never reads `.raptor/` or `docs/`. A record may have
many rows, from several repositories. Each row carries `path_glob`,
`language`, `query`, `capture`, `expect` (`exactly_one` or `at_least_one`) and
`kind` (`implementation` or `test`). Give each row's repository its code
checkout at the review revision with a repeated
`--checkout <repo_id>=<path>`; a missing mapping is `INPUT.MISSING` naming the
repo_id. judge-jev expands `path_glob` as Raptor does (a file, a folder of the
language's sources, or a POSIX glob), reads each file as UTF-8 and runs the
query through sitr. Only the named `capture` is judged; helper captures are
ignored. Zero captures is `IMPLEMENTS.NO_MATCH`; more than one for
`exactly_one` is `INPUT.MALFORMED`. The selected code keeps each capture's
repo_id, pointer id, kind, path and span, ordered by repository, path and
span. A record with no row is reported as not judged (`data.not_judged`): no
request, never a pass.

**Freshness.** Before any request (dry runs too) judge-jev runs Raptor's
read-only `raptor implements freshness` with `--records-root <records repo>`
and the same `--index <index>` or `--db <db>`. A stale report is `INDEX.STALE`,
naming the differing paths and commits: regenerate the snapshot with Raptor's
repository import, then rerun. Its input diagnostics are forwarded as `INPUT.MISSING` or
`INPUT.MALFORMED`. The executable is `--raptor`, else `$RAPTOR_BIN`,
else `raptor` on PATH; when absent the error is `DEPENDENCY.RAPTOR`.
`--records-root` defaults to `--repository-root`.

**Items.** Each item gets its own yes/no question in its own request, three
runs each:

- REQ/NFR: each MUST and MUST NOT statement is asked `meets`: "Does this code
  meet this record statement?"
- ADR: each paragraph and list item of Decision is asked `meets`. Headings and
  Mermaid blocks are excluded.
- ADR: each edge of a Mermaid flowchart is asked `implements`: "Does this
  code implement this diagram edge?" The request carries the whole record,
  the flowchart, the edge, both endpoints' text, the label and the code.

Item ids are `<record>.s<n>` for statements and `<record>.m<block>.e<n>` for
edges.

**Diagram subset.** Only these forms are accepted:

- headers `flowchart TD|TB|BT|LR|RL`;
- `id["text"]` declarations, inline or standalone, where the text may contain
  `<br/>`;
- `A --> B` and `A -->|label| B` edges, one per line;
- `style id ...` lines, which are skipped;
- `%%` comments.

Unconnected nodes are ignored. Every other form is refused with
`INPUT.MALFORMED`, naming the record, the block and the line, before any
request. That includes `graph`, subgraphs, chained or grouped edges, other
arrows, `click`, `class`, init directives, unquoted shapes and `;`.

**Gate.** Each item is decided by the `quality` gate across exactly three
runs. It passes when `yes` wins more than half the runs and its median
confidence is at least `--threshold` (default 0.6). A record passes only when
every item passes. `data.failed` names each failing item with its choice and
median, and `data.items` gives every item's per-run verdicts and code spans.
A failing item exits 0; it is a result, not a tool error.

**Preflight.** Every check below runs for every record before any request.
One failure means nothing is sent:

| Condition | Error |
|---|---|
| No pointer for a record | `INPUT.MISSING` |
| Unreadable source | `INPUT.MISSING` |
| Unsafe path, invalid query or unsupported diagram | `INPUT.MALFORMED` |
| Zero nonempty captures across all sources | `IMPLEMENTS.NO_MATCH`, naming the record, the pointer and the paths; fix the query or paths |

**Answers files.** `--answers-file` maps `<item>/r<run>` to
`{"meets"|"implements": {"type": "choice", "choice": "yes"|"no",
"confidence": p, "probabilities": {...}}}`. A missing key is
`FIXTURE.MISSING`. An answer other than yes or no, or one with a non-finite
confidence, is `DECIDR.RESPONSE_INVALID`; it never counts as a verdict.

A replay checks only the plumbing: extraction, item mapping and the gate. It
does not show that a live model detects an omission.
