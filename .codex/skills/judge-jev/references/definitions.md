---
name: definitions
version: 0.12.12
description: The one place that says how definitions work in judge-jev - where a term is defined, how to look one up, add one and test one, and what a request carries.
---

# Definitions

Jev reads a statement's terms when it answers every gate question, and the `d_term_*` diagnostics ask whether every term is "common usage, defined in this record, or defined in a linked record" (`term` itself is no longer gated: REQ-JEV-0226). Jev sees only the record and the definitions its request carries, so a term defined anywhere else is undefined to Jev.

Jev credits a term reliably only when it arrives as an entry in the request's `definitions`, one term per entry, spelled exactly as the statement uses it. A term defined in a prose `Definitions:` paragraph is read as a weak definition at best (issue #170: the same statement and the same definitions scored a `term` confidence of 0.26 with the record-only terms in the paragraph and 0.58 with them as attached entries). So every project term a statement uses, shared or not, goes in a definitions file.

## Where a term is defined

| The term is used by | Define it in |
| --- | --- |
| more than one record (a shared term) | the repository's definitions file, `.sc/judge-jev/definitions.ttl`, attached to every record that uses it |
| this record only | a definitions file (`.sc/judge-jev/definitions.ttl` or `<name>.definitions.ttl`), attached to this record only |
| another repository, which defines it | that repository's definition, attached to this record by an attachment in your own definitions file when your judge-jev version supports consumer-side attachments; otherwise copy the wording into your file, citing the source |
| everyone, in its plain meaning | nowhere: it is common usage |

A term is defined exactly once, in a definitions file: `definitions.ttl` or `<name>.definitions.ttl` in `.sc/judge-jev/`. Write `jj:term` exactly as the statements use it (`next bead`, not `next ready bead` when the statement says `next bead`); if two statements use two forms, change the statements to one form. Do not add a `Definitions:` paragraph to a new record; an existing paragraph may stay until the record is next reworked, but its terms do not count until they are in a definitions file.

## Look a term up

1. Search the definitions file: `grep -n 'jj:term "<term>"' .sc/judge-jev/definitions.ttl`.
2. Search the records' `Definitions:` paragraphs: `grep -rn '<term>' docs/` (or the record roots in `.raptor/sources.toml`).
3. If a record's `Definitions:` paragraph defines the term, move it to a definitions file (next section) with the paragraph's wording and attach every record that uses it. Remove it from the paragraph only if that record is not accepted (not in `.sc/judge-jev/accepted.jsonl`); an accepted record is frozen, so leave its paragraph until it is next reworked, then re-verify and re-freeze it.

Reuse the existing wording; never write a second definition of a term.

## Add a term

Shared term: add one `jj:Definition` to `.sc/judge-jev/definitions.ttl`, with one `jj:Attachment` per record that uses it. The record IRI is `<repository URN>#<record id>` (the index's `metadata.repository`):

```turtle
@prefix jj: <urn:judge-jev:ontology#> .
@prefix d:  <urn:judge-jev:definition:> .
@prefix a:  <urn:judge-jev:attachment:> .

d:fast a jj:Definition ; jj:term "fast" ; jj:text "Finishes within 5 s on the reference host." ;
    jj:source "docs/requirements/perf.md" ; jj:attachedTo a:fast-1, a:fast-2 .
a:fast-1 a jj:Attachment ; jj:record <urn:raptor:repo:example#REQ-ABC-0001> .
a:fast-2 a jj:Attachment ; jj:record <urn:raptor:repo:example#REQ-ABC-0002> .
```

An attachment with `jj:location` reaches only requests made at that location. A definition reaches a record's requests only through an attachment: a record that uses the term but has no attachment is judged without it.

Then run `doctor --index <index>`. `DEFINITION.REPOSITORY_UNKNOWN` means the index has no `metadata.repository`, so every record IRI is `urn:raptor:repo:unknown#<id>` and no attachment matches: fix the Raptor inventory first. `DEFINITION.RECORD_UNKNOWN` on a new record clears once the index includes it.

Authors working in parallel who attach to the same definition edit the same `jj:attachedTo` line: expect a merge conflict and merge those branches one at a time.

Record-only term: the same, with one attachment to this record only.

Either way the definition text is one or two sentences in common words or other defined terms; a definition that leans on undefined words is blamed by `d_term_why` just as a missing one is.

In both cases nothing is invented: take the meaning from the repository and cite its file and line in your report, never in the record.

## Attach a provider's term from a consumer file

Keep the provider's `jj:Definition` body in its file. In a separate consumer
`*.definitions.ttl` file, name that definition on the attachment:

```turtle
@prefix jj: <urn:judge-jev:ontology#> .

<urn:judge-jev:attachment:hexide-bd/bead> a jj:Attachment ;
    jj:definition <urn:judge-jev:definition:bead> ;
    jj:record <urn:raptor:repo:hexide-bd#REQ-HXB-0001> .
```

The provider needs no `jj:attachedTo` for this attachment. Use the consumer
record's own index: its `metadata.repository` supplies the record IRI prefix,
regardless of which repository owns the definition. Load both files:

```bash
uv run -q --script "$J" quality --req REQ-HXB-0001 --index hexide-bd-index.json \
  --definitions provider.definitions.ttl --definitions consumer.definitions.ttl --dry-run
uv run -q --script "$J" doctor provider.definitions.ttl consumer.definitions.ttl --index hexide-bd-index.json
```

Resolution uses exact IRI equality across all loaded files, independently of
file order. It does not fetch provider files or search other repositories.
Explicit `--definitions` options replace the discovered defaults. Each file
still passes its own closed shapes and `AllSubjectsShaped`: a consumer file
can contain only typed attachments, without declaring the provider IRI as a subject.

`jj:definition` has at most one IRI value; literals and blank-node values are
invalid. An attachment needs an incoming `jj:attachedTo` or a `jj:definition`.
Both forms are combined: the same pair counts once; different targets all
receive the attachment. Existing multiple incoming links remain valid.
Record/location matching, request ordering and definition-body digests are unchanged.

Consumers mint attachment IRIs under their own prefix, for example
`urn:judge-jev:attachment:<repo>/...`. Declaring an attachment IRI in two loaded
files is `DEFINITIONS.INVALID` naming the IRI and both files, even when the
properties agree. Blank-node attachment identities remain local to their files.
The prefix is a naming convention; the loader enforces uniqueness, not its spelling.

A missing target is `DEFINITIONS.NOT_FOUND` naming the consumer file,
attachment and target IRI. Load the provider file or correct the reference.
Judging refuses this before any model request; doctor reports an error and
exits 2. Doctor checks unused definitions after resolution: a definition
reached only by a consumer attachment has no `DEFINITION.UNATTACHED` warning.

## Test a term

```bash
uv run -q --script "$J" doctor --index index.json
uv run -q --script "$J" compare-definition --req REQ-ABC-0001 --index index.json --definition urn:judge-jev:definition:fast
```

- `doctor` checks every tree and definitions file and calls nothing (no Jev, no key). Errors, exit 2: an unloadable or invalid file, a definition or attachment IRI in two files, or an unresolved `jj:definition`. Warnings, exit 0: `DEFINITION.REPOSITORY_UNKNOWN`, `DEFINITION.UNATTACHED`, `DEFINITION.RECORD_UNKNOWN` (with `--index`), `DEFINITION.LOCATION_MISSING`, `DEFINITION.SOURCE_MISSING`.
- `compare-definition (--req|--adr|--nfr <id>) --index <file> --definition <iri>... [--location <loc>] [--threshold <p>]` judges the record without and with the candidates (the record's other definitions are in both arms) and reports each answer on both sides. `data.threshold` and the `compare` log event record the threshold applied. Arms are logged as `<run>.without` and `<run>.with`; `--dry-run` shows both requests. `--answers-file` keys `with/<record>/<node>`, `without/<record>/<node>` (or `with/*`, `without/*`) belong to one arm and win over the shared `<record>/<node>`, `<node>` and `*`.
- Keep a definition only when `data.material` is `true`: an answer's choice flips, or its confidence crosses the threshold (default 0.6, at or above decides; this is the definitions comparison, not the gate, which passes from 0.05 below the threshold with a borderline flag). Moving between failing choices, or from 0.90 to 0.95, is not material. Jev is noisy below 0.5: confirm a material result with a second comparison. Remove a definition that changes nothing.
- A candidate no request reaches is `DEFINITIONS.NOT_ATTACHED`; an unknown IRI is `DEFINITIONS.NOT_FOUND`.

Judging the record (`quality`, three runs, `references/fix-strategy.md`) is the final test of every term.

## What a request carries

A definition is data in the request state, never in a question (ADR-JEV-0008): `state.definitions` is `[{term, text}]` sorted by term, and `state.location` names the location of a request made at one. `quality` and `compare-definition` take `--definitions <file>` (repeatable; default every `definitions.ttl` and `*.definitions.ttl` in `<--repository-root>/.sc/judge-jev/`).

- A definition attached to a record alone is in every request about that record; one attached to a record and a location only in a request at that location. A request no definition reaches is byte-identical to one without the feature.
- Definitions are never truncated and count toward `--max-request-bytes` and the log-event size check, before any call.
- Each file is Turtle checked by `assets/shapes/definitions.shacl.ttl` and loaded as its own named graph, so a tree's digest does not change.
- A bad file is `INPUT.MISSING`, `INPUT.MALFORMED` or `DEFINITIONS.INVALID` (over 128 KiB, a blank-node definition, a literal record, an attachment with two records, an over-long or multi-line term, an absolute or `..` path, a definition IRI in two files), never a crash.
- Every request, answer, result, wave and verdict event carries `definitions: [{iri, term, digest}]`; the digest is the SHA-256 of term, text and source.
