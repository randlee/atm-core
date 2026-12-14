---
name: crosscheck
version: 0.12.12
description: Compare one record with whole records or individual statements.
---

# Crosscheck records

Use `crosscheck` when writing or changing a record to find overlap or restrictions
against existing records (ADR-JEV-0010, REQ-JEV-0218/0219/0220). It reports
probabilities; the consumer decides which pairs need review and the owner resolves
them. It does not edit records or choose which record wins.

```bash
uv run --script "$J" crosscheck --req REQ-EX-0001 --against REQ-EX-0002 \
  --against ADR-EX-0001 --split --index index.json --dry-run
uv run --script "$J" crosscheck --req REQ-EX-0001 --against REQ-EX-0002.s4 \
  --index index.json --project <project> --run-name comparison-1
```

Choose exactly one A with `--req`, `--adr`, or `--nfr`. Repeat `--against ID`
for whole Bs, or use `--against-all` for every index record except A. A selected
record with Raptor diagnostics is refused before any send.

`--split` expands whole REQ/NFR Bs into all their statements, including MUST,
MUST NOT, SHOULD and MAY; ADR Bs stay whole. `ID.s<i>` selects any statement
without `--split`, using its original 1-based position in the index's statements
list. Duplicate selections are compared once. With `--against-all --split`,
REQ/NFR records without statements are skipped and listed in `data.skipped`.
Explicitly selecting an empty record returns `RECORD.STATEMENTS`.

Per-statement comparison is the sensitive mode: whole-record comparison can
dilute a restriction that one statement carries.

### Calibration (one run, not a gate)

On sc-agent (`plan/phase-m` 863d4eb0, 42 records, 6437 pairs), reviewers labelled
the 60 flagged pairs: restriction sum (`A restricts B` + `B restricts A` + `both`)
>= 0.4, or `overlap_p` >= 0.7. A pair was useful if it was a contradiction, a
wording mismatch or gap, or a duplicate.

| Reading cutoff | Pairs | Useful |
|---|---:|---:|
| restriction sum >= 0.4 | 26 | 5 |
| restriction sum >= 0.6 | 6 | 4 |
| `overlap_p` >= 0.7 | 35 | 14 duplicates |
| `overlap_p` >= 0.9 | 10 | 9 duplicates |

So restriction sum >= 0.6 and `overlap_p` >= 0.9 make short reading lists. This
is precision from one run of 60 flagged pairs; recall was not measured (pairs
below the cutoffs were not labelled), and the cutoffs are not a gate. Most false
restriction flags were records about different levels or subjects; most false
overlap flags were a REQ refining an ADR. Packing Bs (default 8) changed scores
very little against one B per request (restriction-sum correlation 0.986 over 919
pairs). Probabilities are model outputs, not measured correctness.

## Review before acceptance

A written or revised record needs both its quality gate and a cross-record review before acceptance. Compare it with every REQ, NFR and ADR sharing a term, command, file or behaviour. Use a fresh Raptor import of the full records inventory, including the final candidate; never reuse the index from before an edit. If that inventory or the definitions needed to interpret it are unavailable, report the missing scope and return `blocked`.

Read record text only from Raptor’s fresh imported index or DB; never read record Markdown directly. Keep every index, request, result and other scratch file inside the working repository (for example `.sc/judge-jev/review/`), never `/tmp` or another outside directory.

Use all records as the conservative selection, rather than guessing which names or words are related. This includes the relevant records even when the same behaviour uses different wording:

```bash
uv run --script "$J" crosscheck --req REQ-EX-0001 --against-all --split \
  --index index.json --dry-run
uv run --script "$J" crosscheck --req REQ-EX-0001 --against-all --split \
  --index index.json --project <project> --run-name REQ-EX-0001-review
```

Choose `--req`, `--nfr` or `--adr` for the candidate's kind. The dry run checks the selection; it is not a completed review. With no other records, explicitly record an empty comparison scope. Check `data.skipped` too: read the imported text of skipped records before treating them as irrelevant. Do not silently drop records because a request was too large or a call failed. Read whole records and attached definitions through Raptor's output and the definitions files; `crosscheck` probabilities alone do not carry every section or shared definition.

For each relevant pair, compare the obligations and their conditions and report:

- `conflict`: the records require incompatible behaviour under the same conditions.
- `overlap`: they impose the same obligation, including a partial duplication whose ownership is unclear.
- `gap`: the source requires behaviour the proposed record and its related records leave uncovered.

Compatible refinement is not automatically duplication. A probability is a reading lead, never a finding or an acceptance threshold. Explain each finding with the record IDs, shared concern and exact imported clauses; check source coverage for gaps as well as pairwise contradictions. Resolve a finding with the record owner; never weaken or delete an obligation to clear the table. If resolving it changes the candidate, regenerate the import, judge it again and review that final text. Related accepted records stay frozen unless their owner authorizes a revision.

Every finding, including a gap, pairs two record IDs; cite its governing source/PRD clause in evidence. Save the reviewed candidate, fresh index identity, every compared record ID and findings/resolutions with the authoring evidence. A table in the PR description must show this review, for example:

| Candidate | Compared record | Shared term/command/file/behaviour | Finding (conflict/overlap/gap or none) | Evidence | Resolution/status |
| --- | --- | --- | --- | --- | --- |
| REQ-EX-0001 | ADR-EX-0001 | `<command>` | `<kind or none>` | `<imported clauses>` | `<owner decision or unresolved>` |

An empty findings list still needs the comparison scope and an explicit "no findings" result. Acceptance requires a complete review with no unresolved findings. An incomplete comparison or any unresolved conflict, overlap or gap returns `blocked` with the question that would resolve it; a quality pass does not override this stop.

## Requests and size

A's text appears once in `state.a: {id, text}`. Each B appears in the instructions
of `b<i>_restates` (yes/no) and `b<i>_relation` (unrelated / compatible /
A restricts B / B restricts A / both). REQ/NFR text includes both
`requirement_statement.text` and every statement as a `- ` line; ADR text is its
decision text. A statement B carries that statement plus its own record's
Definitions paragraph in both question instructions. The entry's `statement`
field keeps the original statement text. Shared definitions files are not yet
carried by crosscheck (issue #160).

`--per-request` defaults to 8 Bs. Requests are packed in selection order until
that limit or `--max-request-bytes` (default 24000) would be exceeded. The byte
count uses the same JSON serialization sent to the client, including Unicode
escapes. A single B that does not fit with A is `JEV.CONTEXT_EXCEEDED`, exit 2;
text is never truncated. Every request is packed before the first send.

`--dry-run` prints `data.pairs`, `data.requests`, and `data.request_bodies` and
makes no client, credential, consent or log calls. It can reveal input text.

`--questions FILE` replaces the shipped `assets/questions/crosscheck.json`.
Keep its schema/version and the `restates` and `relation` question names and
choice names. Change their instructions and criterion descriptions as needed.
Both instructions must contain `{id}` and `{text}`; these placeholders are
replaced with B's identifier and text. `doctor FILE` validates the template.

## Results and offline fixtures

The JSON envelope is `{success, data, error}`. A successful run has `data.entries`,
one per pair: `item` (A id), `partner` (B record id), `statement_index` and
`statement` (both null for a whole B), `overlap_p` (P(yes) to restates), and
`relation` (the probability of each of the five choices). Entries have no class.
`data.pairs` and `data.requests` are counts; `data.model` names the answering
model when all responses name the same one, and `data.models` lists all names.

Live calls use judge-jev's default model and need `--project` or `SC_PROJECT`
(sc-agent owns configuration resolution) and the user's remote-judge consent.
The first missing-project or provider refusal stops the run with exit 2 and
the actual error. Commands do not automatically retry. Ctrl-C during a send
stops later packs and exits 130 with `CANCELED`.

`--answers-file FILE` runs offline without a project or remote consent. Fixture
keys are `<A>/pack-<n>/r1`, `<A>/pack-<n>`, `pack-<n>`, or `*`; pack numbers
start at 1. Values are the usual answer maps for that pack's `b<i>_restates` and
`b<i>_relation` questions, including choice, confidence, and every probability.
The model is reported as `fixture`. Run logs use `--run-name` and the existing
judge-jev logger. Log lines follow `jev-batch-result/1`, including its threshold
metadata; crosscheck does not apply that threshold to pair results. Keep live
results outside the repository.
