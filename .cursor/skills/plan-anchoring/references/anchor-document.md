---
name: anchor-document
version: 0.18.2
description: The intent document, the anchors.json record of truth and its rendered anchors.md, ID rules, provenance, versioning, promotion, retirement, and the optional repository guidelines file.
---

# The anchor documents

Two documents in the current phase folder, `docs/plans/phase-<current>/` (`$P`: `plan_dir` in `.sc/plan-anchor/settings.yaml`), are for people; one machine record feeds everything else. Keep all of them in git with the plan.

| File | Who edits | Purpose |
| --- | --- | --- |
| `intent.md` | you, from `assets/templates/intent.md` | One page: purpose, success, out of scope. Frames the anchors; never judged |
| `anchors.json` | `scripts/jev_judge.py` only (`add`, `update`, `retire`, `promote`, `set-beads`, `exclude`) | Record of truth: every anchor with provenance, status, overrides, fixtures, bead IDs, history |
| `anchors.md` | nobody; rendered by `render` | Human view of `anchors.json`; re-render after every change |
| `plan_anchor_*` tables in the sc-agent session database (not in the plan folder) | every live command | One run row, one row per verdict, and the session of every request behind it; Jev's answers are read from the session rows |

## anchors.json

```json
{
  "schema": "plan-anchoring/anchors/1",
  "plan": "phase-b",
  "intent_ref": "docs/plans/phase-b/intent.md",
  "anchors": [ { ...anchor record... } ]
}
```

Anchor record fields:

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | `ANC-NNN` allocated by the script, or the register ID for REQ/ADR (`REQ-014`, `ADR-0007`) |
| `source_type` | `ANC` / `REQ` / `ADR` | Where the fact comes from |
| `source_ref` | string or null | The register ID for REQ/ADR; null for ANC (promotion records the ADR in `promoted_to`) |
| `statement` | string | The testable requirement Jev judges; orchestrator-written, user-approved at lock. Reworded for clarity with `update --statement` without approval, then drift-reviewed (history keeps the old text); refused if identical to the quote |
| `quote` | string | The user's verbatim words; quoted in every failing verdict. Immutable. Required for ANC; the register text for REQ/ADR |
| `stated_by`, `stated_at`, `context` | string | Who, ISO date, short setting ("planning session", the register name). Source words belong in `quote`; move any "source words: ..." found in `context` there |
| `summary` | string | Short label for tables; never judged |
| `scope` | string | Where the anchor applies; sent as `anchor.scope` for the relevance question |
| `deterministic_check` | string | Code-level check paired with the development gate |
| `fixtures` | `{pass: [], fail: []}` | Sentences that would satisfy or violate the anchor |
| `question_overrides` | `{plan?: {...}, dev?: {...}}` | Optional wording overrides, same shape as a question-set file (`questions`, optional `roles`) |
| `exclude` | list, optional | `[{item, reason}]`: plan items this anchor does not apply to. See Exclusions below |
| `version` | int | Bumped when statement, scope, summary, fixtures, overrides, or status change; never by `exclude`. Three statement rewordings mean retire and re-lock |
| `status` | `proposed` / `locked` / `promoted` / `retired` | Only `locked` and `promoted` are judged by `--all` |
| `promoted_to` | string or null | The ADR an anchor was promoted to |
| `beads` | `{anchor, plan_questions, dev_questions}` | Bead IDs of the anchor tree |
| `history` | list | Append-only events with timestamps |

Full example: `assets/examples/anchors.example.json`. Run `validate` after any change; it fails on structural problems and warns when `intent_ref` is missing or no anchor is locked. `judge` refuses a record with problems. `stated_at` defaults to today.

## Exclusions

`exclude` is the official way to say "this anchor is not relevant to this plan item":

```json
"exclude": [{"item": "ex-bi-2", "reason": "Data-only sprint; the skill CLI options belong to bi-3."}]
```

- `item` is the plan item id exactly as `judge --item-id` receives it (the sprint or bead id the caller names). `reason` is one non-empty sentence. One entry per item; `validate` rejects an empty reason, unknown keys and duplicates.
- Record it with `exclude --id ANC-011 --item ex-bi-2 --reason "..."`; drop it with `exclude --id ANC-011 --item ex-bi-2 --remove`. Both append a history event and do not bump `version`, so no earlier run of any cell is invalidated. A locked or promoted anchor stays editable this way: locking is the `status` field, and nothing hashes the anchor record (the tuner's `authority.anchors` digest covers a fixed projection of fields that has no `exclude`).
- Many at once: `exclude --from <file.jsonl>`, one `{"id": "ANC-011", "item": "ex-bi-2", "reason": "..."}` or `{"id": ..., "item": ..., "remove": true}` per line. The file is applied all or nothing: a bad line, a pair listed twice or an unknown anchor saves nothing, and the error names `file:line`. `data.applied` holds one entry per line, as the single-cell form returns.
- `judge` makes no Jev call for an excluded cell and reports verdict `excluded`, `exclusion: {item, reason}`, in `summary.excluded`. It counts as passing. `report` always lists it with the reason; `coverage` and `diff` carry the reason; `anchors.md` lists it under the anchor.
- No approval or frozen expected verdict is needed, and nobody verifies it: the reason is the record. Use it when the anchor's `scope` is right and this item simply does not touch it. If the scope is wrong for many items, fix the scope instead (`triage-and-iteration.md`).
- `lint --plan-items <file>` (the selected tracker's `show --json` output or a JSON list of ids; or `--plan-item ID`, repeatable) warns about an exclusion naming an item the plan does not have. It is a warning only: it does not change `data.clean`, and `judge` ignores an exclusion for another item.

## IDs

- `ANC-NNN` is max existing plus one, zero-padded to three digits; never reused, even after retirement.
- REQ and ADR anchors use their register ID, so `ex-42 · REQ-014 · not addressed` points at the register.
- Bead IDs are recorded on the anchor, not the reverse; the record is the single place to look.

## Lifecycle

```
proposed  -->  locked  -->  promoted (keeps ID, gains ADR ref)
    \             \
     \             -->  retired (directive changed or withdrawn; new anchor replaces it)
      -->  retired (never confirmed)
```

- **proposed**: survives compression; not judged.
- **locked**: judged at both gates; requires the user's confirmation.
- **promoted**: `promote --id ANC-012 --adr ADR-0007`. Keeps ID and history; the ADR register gains the decision. Still judged.
- **retired**: `retire --id ANC-012 --replaced-by ANC-020 --reason "..."`. Not judged; replacement and reason land in `history`.

## Why the quote is immutable and the statement is not

The quote is evidence. The statement is an instrument: `lint`, `rubric` and the question tuner may send it back for rewording. Every recorded run copies the statement it judged, so rewording never changes what a past verdict meant. A changed directive is a different fact: new anchor, old one retired with `replaced_by`, both visible in `anchors.md`.

## Rendering

`render` writes `anchors.md`: a status table and one section per anchor (quote as blockquote, provenance, summary, scope, deterministic check, exclusions with reasons, bead IDs, fixtures). Re-render after every `add`, `update`, `set-beads`, `promote`, `retire` or `exclude`; commit both files together.

## Repository guidelines (optional)

`.sc/plan-anchor/plan-anchor-repo-guidelines.md`, beside `settings.yaml`, holds the repository owner's notes for plan-anchor work in this repository: principles for resolving anchor conflicts, triage, plan fixes, question tuning and drift review; domain vocabulary; known pitfalls. The owner writes and commits it; the installer never creates, changes or deletes it. `plan_anchor_settings.py show` reports the nearest one as `data.repo_guidelines_path`; null means there is none, and nothing below applies. A starting point: `assets/examples/plan-anchor-repo-guidelines.example.md`.

When it exists, read it before capture, tuning, triage, plan fixes and the drift review, and follow it:

- It supplements the approved intent, the anchors and their quotes, and never overrides them. Where it conflicts with one of them, they win; raise the conflict with the owner.
- It is not an anchor: it is never judged, adds no scope, and is not the authority a `to_fix` `add` needs.
- It never widens what may be sent to Jev (`jev-api.md`, Remote judging consent).
