"""The implements check (REQ-JEV-0228..0231): does the code a record points to meet each of its statements and
implement each edge of its Mermaid flowchart?

The seam is ``check(selected, pointers, questions, provider, ...)``. It receives already-resolved inputs: the selected
records (Raptor index records with their kind) and, per record id, zero or more ``CodePointer`` values. Each one is a
Raptor ``implementation_pointers`` row (REQ-JEV-0227) with the source texts its ``path_glob`` selected in the
``--checkout`` of its repository. Reading Raptor's snapshot and the checkouts is jev_judge's step; nothing here reads
the file system.

Order of work: preflight (inputs, statement selection, diagram parsing, sitr extraction of each pointer's named capture,
its ``expect`` check and IMPLEMENTS.NO_MATCH) for every record, then the composed requests for every run, then the
answers. A record with no pointer row is reported as not judged and makes no request. No ``provider`` call happens unless
every record passed preflight. Each item (statement or edge) gets its own request per run with one yes/no choice question, and the
three-run gate is ``jev_gate.gate`` (the rule ``quality`` uses), applied per item.

Expected failures travel as ``Err(ClientError)``. Standard library only; sitr is reached through
``decidr_client.extract`` (or an injected extractor).
"""

from __future__ import annotations

import json
import math
import re
from dataclasses import dataclass, field
from typing import Any, Callable, Mapping, Optional, Sequence

from result import Err, Ok, Result
from decidr_client import ChoiceAnswer, ClientError, typed_answer
import decidr_client
import jev_gate

DEFAULT_THRESHOLD = jev_gate.DEFAULT_THRESHOLD
RUNS = 3  # the gate's run count (REQ-JEV-0230)
QUESTION_IDS = ("meets", "implements")
CHOICES = ("yes", "no")
REQUIREMENT_MODALS = ("Must", "MustNot")
FLOWCHART_DIRECTIONS = ("TD", "TB", "BT", "LR", "RL")

Extractor = Callable[[str, str, str], Mapping[str, Any]]  # (language, source text, query) -> wheel result record
Provider = Callable[[str, dict], Result[Mapping[str, Any], ClientError]]  # (request id, body) -> answers by question id


def fail(code: str, message: str, action: str, **data: Any) -> Err[ClientError]:
    return Err(ClientError(code, message, action=action, data=data or None))


# --------------------------------------------------------------------------- #
# The seam: resolved pointer data
# --------------------------------------------------------------------------- #
@dataclass(frozen=True)
class Source:
    """One source file of a pointer: its repository-relative path and its UTF-8 text at the reviewed revision."""

    path: str
    text: str


EXPECTS = ("exactly_one", "at_least_one")
KINDS = ("implementation", "test")


@dataclass(frozen=True)
class CodePointer:
    """One resolved Raptor pointer row: ``id`` is the row's pointer id, ``capture`` the query capture that is judged
    (helper captures are ignored), ``sources`` the files ``path_glob`` selected in the ``repo_id`` checkout."""

    id: str
    record_id: str
    repo_id: str
    path_glob: str
    language: str
    query: str
    capture: str
    expect: str
    kind: str
    sources: tuple[Source, ...]


@dataclass(frozen=True)
class Selected:
    """One selected record: its kind (req, nfr or adr) and its Raptor index record."""

    kind: str
    record: Mapping[str, Any]

    @property
    def id(self) -> str:
        return str(self.record.get("id"))


# --------------------------------------------------------------------------- #
# Mermaid flowchart parser (REQ-JEV-0229)
# --------------------------------------------------------------------------- #
_ID = r"[A-Za-z_][A-Za-z0-9_]*"
_NODE = rf'({_ID})(?:\["([^"]*)"\])?'
_EDGE = re.compile(rf"^{_NODE}\s*-->\s*(?:\|([^|]*)\|\s*)?{_NODE}$")
_DECLARATION = re.compile(rf'^({_ID})\["([^"]*)"\]$')
_STYLE = re.compile(rf"^style\s+({_ID})\s+(\S.*)$")
_HEADER = re.compile(r"^flowchart\s+(\S+)$")
_FENCE = re.compile(r"^(\s*)(`{3,}|~{3,})\s*([^\s`]*)")


@dataclass(frozen=True)
class Edge:
    block: int  # 1-based Mermaid block ordinal in the record
    ordinal: int  # 1-based edge ordinal within the block
    line: int  # 1-based line in the record's decision text
    text: str  # the exact edge line, stripped
    source: str
    target: str
    label: Optional[str]


@dataclass(frozen=True)
class Flowchart:
    block: int
    line: int  # line of the opening fence
    text: str  # the block body, exactly as written
    nodes: Mapping[str, str]
    edges: tuple[Edge, ...]


def _malformed(record_id: str, block: int, line: int, text: str, why: str) -> Err[ClientError]:
    return fail("INPUT.MALFORMED", f"{record_id}: Mermaid block {block}, line {line}: {why}: {text!r}",
                "Rewrite the line in the supported flowchart subset (references/implements.md): flowchart TD|TB|BT|LR|RL, "
                'id["text"], A --> B, A -->|label| B, style id ..., %% comments; nothing else is checked.',
                record=record_id, block=block, line=line, text=text)


def parse_flowchart(record_id: str, block: int, fence_line: int, body: Sequence[tuple[int, str]]) -> Result[Flowchart, ClientError]:
    """One fenced mermaid block (``body`` is ``(line number, text)`` pairs). Every unsupported form is refused with the
    line that holds it; nothing in a refused block is checked."""
    header_seen = False
    declared: dict[str, str] = {}
    pending: list[tuple[int, str, str, str, Optional[str]]] = []
    styles: list[tuple[int, str, str]] = []

    def declare(node_id: str, text: Optional[str], line: int, raw: str) -> Optional[Err[ClientError]]:
        if text is None:
            return None
        if node_id in declared and declared[node_id] != text:
            return _malformed(record_id, block, line, raw, f"conflicting declarations of {node_id}")
        declared[node_id] = text
        return None

    for line, raw in body:
        stripped = raw.strip()
        if not stripped:
            continue
        if stripped.startswith("%%{"):
            return _malformed(record_id, block, line, stripped, "initialization directives are not supported")
        if stripped.startswith("%%"):
            continue
        if not header_seen:
            header = _HEADER.match(stripped)
            if header is None or header[1] not in FLOWCHART_DIRECTIONS:
                return _malformed(record_id, block, line, stripped,
                                  "not a flowchart header (only flowchart TD, TB, BT, LR or RL blocks are checked)")
            header_seen = True
            continue
        if stripped.startswith("style ") or stripped == "style":
            style = _STYLE.match(stripped)
            if style is None:
                return _malformed(record_id, block, line, stripped, "a style line needs a node id and style text")
            styles.append((line, stripped, style[1]))
            continue
        edge = _EDGE.match(stripped)
        if edge is not None:
            source, source_text, label, target, target_text = edge.groups()
            if label is not None and not label.strip():
                return _malformed(record_id, block, line, stripped, "an edge label is empty")
            for node_id, text in ((source, source_text), (target, target_text)):
                problem = declare(node_id, text, line, stripped)
                if problem is not None:
                    return problem
            pending.append((line, stripped, source, target, label.strip() if label is not None else None))
            continue
        declaration = _DECLARATION.match(stripped)
        if declaration is not None:
            problem = declare(declaration[1], declaration[2], line, stripped)
            if problem is not None:
                return problem
            continue
        return _malformed(record_id, block, line, stripped, "unsupported Mermaid form")
    if not header_seen:
        return _malformed(record_id, block, fence_line, "```mermaid", "the block has no flowchart header")
    for line, raw, node_id in styles:
        if node_id not in declared:
            return _malformed(record_id, block, line, raw, f"style names undeclared node {node_id}")
    edges = []
    for ordinal, (line, raw, source, target, label) in enumerate(pending, 1):
        for node_id in (source, target):
            if node_id not in declared:
                return _malformed(record_id, block, line, raw, f"unknown endpoint {node_id} (never declared as {node_id}[\"text\"])")
        edges.append(Edge(block, ordinal, line, raw, source, target, label))
    if not edges:
        return _malformed(record_id, block, fence_line, "```mermaid", "the flowchart has no edges")
    text = "\n".join(raw for _line, raw in body)
    return Ok(Flowchart(block, fence_line, text, dict(declared), tuple(edges)))


# --------------------------------------------------------------------------- #
# Decision text: statements and Mermaid blocks of an ADR (REQ-JEV-0228, REQ-JEV-0229)
# --------------------------------------------------------------------------- #
_LIST_ITEM = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+")


@dataclass(frozen=True)
class Statement:
    ordinal: int  # 1-based, in source order
    location: str  # requirement_statement.statements[<i>] or decision.text line <n>
    text: str
    modal: Optional[str] = None


@dataclass
class _Decision:
    statements: list[Statement] = field(default_factory=list)
    blocks: list[tuple[int, list[tuple[int, str]]]] = field(default_factory=list)  # (fence line, body)
    other: list[tuple[int, str]] = field(default_factory=list)  # non-mermaid fenced blocks, kept as one unit each


def split_decision(text: str) -> _Decision:
    """REQ-JEV-0228 as written: each nonempty paragraph and each list item of Decision, including its subsections (each one
    unit, never split at punctuation); headings and Mermaid blocks excluded, nothing else (a bold label line is a paragraph)."""
    out = _Decision()
    unit: list[str] = []
    unit_line = 0
    units: list[tuple[int, str]] = []

    def close() -> None:
        nonlocal unit
        if unit and "\n".join(unit).strip():
            units.append((unit_line, "\n".join(line.rstrip() for line in unit).strip()))
        unit = []

    lines = text.split("\n")
    i = 0
    while i < len(lines):
        raw = lines[i]
        number = i + 1
        fence = _FENCE.match(raw)
        if fence is not None:
            close()
            marker, language = fence[2], fence[3].lower()
            body: list[tuple[int, str]] = []
            i += 1
            while i < len(lines) and not lines[i].strip().startswith(marker):
                body.append((i + 1, lines[i]))
                i += 1
            if language == "mermaid":
                out.blocks.append((number, body))
            else:
                units.append((number, "\n".join([raw.rstrip(), *(b for _n, b in body), marker]).strip()))
            i += 1
            continue
        stripped = raw.strip()
        if not stripped:
            close()
        elif stripped.startswith("#"):
            close()
        elif _LIST_ITEM.match(raw):
            close()
            unit, unit_line = [stripped], number
        else:
            if not unit:
                unit_line = number
            unit.append(stripped)
        i += 1
    close()
    out.statements = [Statement(n, f"decision.text line {line}", body) for n, (line, body) in enumerate(units, 1)]
    return out


def select_statements(selected: Selected) -> Result[list[Statement], ClientError]:
    """REQ/NFR: the MUST and MUST NOT statements, in source order. ADR: each paragraph and list item of Decision."""
    record, rid = selected.record, selected.id
    if selected.kind == "adr":
        decision = (record.get("decision") or {}).get("text") if isinstance(record.get("decision"), dict) else None
        if not isinstance(decision, str) or not decision.strip():
            return fail("RECORD.TEXT", f"{rid}: decision.text is missing or empty", "Fix the record, rebuild the index, then rerun.")
        return Ok(split_decision(decision).statements)
    section = record.get("requirement_statement")
    statements = section.get("statements") if isinstance(section, dict) else None
    if not isinstance(statements, list):
        return fail("RECORD.STATEMENTS", f"{rid}: requirement_statement.statements is not a list",
                    "Fix the record, rebuild the index, then rerun.")
    out = []
    for index, item in enumerate(statements, 1):
        text = item.get("text") if isinstance(item, dict) else None
        modal = item.get("modal") if isinstance(item, dict) else None
        if not isinstance(text, str) or not text.strip():
            return fail("RECORD.STATEMENTS", f"{rid}: statement {index} has no text", "Fix the record, rebuild the index, then rerun.")
        if modal in REQUIREMENT_MODALS:
            out.append(Statement(index, f"requirement_statement.statements[{index}]", text, modal))
    return Ok(out)


def select_flowcharts(selected: Selected) -> Result[list[Flowchart], ClientError]:
    """An ADR's Mermaid flowcharts, all parsed before any request; REQ and NFR records have none."""
    if selected.kind != "adr":
        return Ok([])
    decision = (selected.record.get("decision") or {}).get("text") or ""
    charts = []
    for block, (fence_line, body) in enumerate(split_decision(decision).blocks, 1):
        parsed = parse_flowchart(selected.id, block, fence_line, body)
        if isinstance(parsed, Err):
            return parsed
        charts.append(parsed.value)
    return Ok(charts)


# --------------------------------------------------------------------------- #
# Extraction (REQ-JEV-0227 extraction step, REQ-JEV-0230 IMPLEMENTS.NO_MATCH)
# --------------------------------------------------------------------------- #
def default_extractor(language: str, source: str, query: str) -> Mapping[str, Any]:
    return decidr_client.extract(language, source, query)


def _bad_sitr_output(pointer: CodePointer, path: str, why: str) -> Err[ClientError]:
    """sitr answered, but not with the capture shape it documents: a typed refusal, never an exception."""
    return fail("DEPENDENCY.SC_DECIDR", f"{pointer.record_id}: sitr returned a malformed capture for {path}: {why}",
                "Reinstall or upgrade sc-decidr (sitr) to a release whose query() returns integer spans, then rerun.",
                record=pointer.record_id, pointer=pointer.id, path=path)


def extract_code(pointer: CodePointer, extractor: Extractor) -> Result[list[dict], ClientError]:
    """The pointer's nonempty named captures (``pointer.capture``; helper captures are ignored), distinct by span, in path
    order then source position, each with its provenance (repository, pointer id, kind, file and span). Zero is
    IMPLEMENTS.NO_MATCH; more than one for ``exactly_one`` is INPUT.MALFORMED (REQ-JEV-0227, REQ-JEV-0230)."""
    captures: list[dict] = []
    for source in sorted(pointer.sources, key=lambda s: s.path):
        got = extractor(pointer.language, source.text, pointer.query)
        if not got.get("ok"):
            error = got.get("error")
            fields = error if isinstance(error, Mapping) else {}
            code = str(fields.get("id") or fields.get("code") or "")
            if code.startswith("DEPENDENCY."):
                return Err(decidr_client.from_tool_error(error))
            return fail("INPUT.MALFORMED",
                        f"{pointer.record_id}: sitr could not run pointer {pointer.id}'s {pointer.language} query on "
                        f"{source.path}: {fields.get('message') or code or 'unknown error'}",
                        "Fix the pointer's language or query in Raptor's pointer file so sitr accepts it, re-run the "
                        "Raptor import, then rerun.",
                        record=pointer.record_id, pointer=pointer.id, field="query", path=source.path)
        value = got.get("value")
        if value is None:
            value = []
        if not isinstance(value, list):
            return _bad_sitr_output(pointer, source.path, f"value is {type(value).__name__}, not a list")
        found: dict[tuple[int, int], Mapping[str, Any]] = {}
        for index, capture in enumerate(value):
            if not isinstance(capture, Mapping):
                return _bad_sitr_output(pointer, source.path, f"capture {index} is not an object")
            for key in ("start_line", "end_line", "start_byte", "end_byte"):
                if type(capture.get(key)) is not int or capture[key] < 0:
                    return _bad_sitr_output(pointer, source.path,
                                            f"capture {index} {key} is {capture.get(key)!r}, not a nonnegative integer")
            if not isinstance(capture.get("text"), str):
                return _bad_sitr_output(pointer, source.path, f"capture {index} text is not a string")
            if capture.get("name") == pointer.capture and capture["text"].strip():
                found.setdefault((capture["start_byte"], capture["end_byte"]), capture)
        for span in sorted(found):
            capture = found[span]
            captures.append({"repo_id": pointer.repo_id, "pointer": pointer.id, "kind": pointer.kind,
                             "path": source.path, "name": capture["name"],
                             "start_line": capture["start_line"], "end_line": capture["end_line"],
                             "start_byte": capture["start_byte"], "end_byte": capture["end_byte"],
                             "text": capture["text"]})
    paths = sorted(s.path for s in pointer.sources)
    if not captures:
        return fail("IMPLEMENTS.NO_MATCH",
                    f"{pointer.record_id}: pointer {pointer.id} (path_glob {pointer.path_glob!r} in {pointer.repo_id}) has "
                    f"no @{pointer.capture} capture in {', '.join(paths) or 'no source files'}",
                    "Point the query or path_glob at the code that implements the record (the code may have moved or "
                    "been renamed) in Raptor's pointer file, re-run the Raptor import, then rerun.",
                    record=pointer.record_id, pointer=pointer.id, repo_id=pointer.repo_id, field="query",
                    query=pointer.query, capture=pointer.capture, paths=paths)
    if pointer.expect == "exactly_one" and len(captures) > 1:
        return fail("INPUT.MALFORMED",
                    f"{pointer.record_id}: pointer {pointer.id} expects exactly_one @{pointer.capture} capture but found "
                    f"{len(captures)} in {', '.join(paths)}",
                    "Narrow the query or path_glob to one capture, or set expect = \"at_least_one\", in Raptor's pointer "
                    "file; re-run the Raptor import, then rerun.",
                    record=pointer.record_id, pointer=pointer.id, repo_id=pointer.repo_id, field="expect",
                    found=len(captures), paths=paths)
    return Ok(captures)


def record_code(record_id: str, pointers: Sequence[CodePointer], extractor: Extractor) -> Result[list[dict], ClientError]:
    """Every pointer of one record is checked on its own; the judged code is all of their captures, ordered by repository,
    path and span (pointer id breaks ties)."""
    code: list[dict] = []
    for pointer in sorted(pointers, key=lambda p: (p.repo_id, p.path_glob, p.id)):
        problem = _pointer_problem(record_id, pointer)
        if problem is not None:
            return problem
        got = extract_code(pointer, extractor)
        if isinstance(got, Err):
            return got
        code.extend(got.value)
    code.sort(key=lambda c: (c["repo_id"], c["path"], c["start_byte"], c["end_byte"], c["pointer"]))
    return Ok(code)


def _pointer_problem(record_id: str, pointer: CodePointer) -> Optional[Err[ClientError]]:
    for name in ("id", "repo_id", "path_glob", "language", "query", "capture"):
        value = getattr(pointer, name)
        if not isinstance(value, str) or not value.strip():
            return fail("INPUT.MALFORMED", f"{record_id}: pointer {pointer.id!r} has a blank {name}",
                        "Fix the pointer file and re-run the Raptor import, then rerun.",
                        record=record_id, pointer=pointer.id, field=name)
    if pointer.record_id != record_id:
        return fail("INPUT.MALFORMED", f"{record_id}: pointer {pointer.id} targets {pointer.record_id}",
                    "Report this with the command line.", record=record_id, pointer=pointer.id, field="record_id")
    for name, allowed in (("expect", EXPECTS), ("kind", KINDS)):
        if getattr(pointer, name) not in allowed:
            return fail("INPUT.MALFORMED", f"{record_id}: pointer {pointer.id} {name} {getattr(pointer, name)!r} is not "
                        f"one of {', '.join(allowed)}", "Fix the pointer file and re-run the Raptor import, then rerun.",
                        record=record_id, pointer=pointer.id, field=name)
    return None


# --------------------------------------------------------------------------- #
# Items and requests
# --------------------------------------------------------------------------- #
@dataclass(frozen=True)
class Item:
    id: str  # <record>.s<ordinal> (statement) or <record>.m<block>.e<ordinal> (edge)
    record: str
    kind: str  # statement | edge
    location: str
    question: str  # meets | implements
    text: str  # the statement, or the exact edge line
    state: Mapping[str, Any]

    @property
    def code(self) -> list:
        return [{key: c[key] for key in PROVENANCE} for c in self.state["code"]]


PROVENANCE = ("repo_id", "pointer", "kind", "path", "start_line", "end_line", "start_byte", "end_byte")


@dataclass(frozen=True)
class Prepared:
    items: tuple[Item, ...]
    records: tuple[dict, ...]  # per judged record: id, kind, pointers, statements, edges
    not_judged: tuple[dict, ...] = ()  # per selected record without a pointer row: id, kind, reason


def _items(selected: Selected, statements: list[Statement], charts: list[Flowchart], code: list[dict]) -> list[Item]:
    record, rid = dict(selected.record), selected.id
    items = []
    for statement in statements:
        state = {"record": record,
                 "statement": {"location": statement.location, "modal": statement.modal, "text": statement.text},
                 "code": code}
        items.append(Item(f"{rid}.s{statement.ordinal}", rid, "statement", statement.location, "meets", statement.text, state))
    for chart in charts:
        for edge in chart.edges:
            state = {"record": record, "flowchart": chart.text,
                     "edge": {"text": edge.text, "line": edge.line,
                              "source": {"id": edge.source, "text": chart.nodes[edge.source]},
                              "target": {"id": edge.target, "text": chart.nodes[edge.target]},
                              "label": edge.label},
                     "code": code}
            items.append(Item(f"{rid}.m{edge.block}.e{edge.ordinal}", rid, "edge",
                              f"decision.text line {edge.line} (Mermaid block {edge.block}, edge {edge.ordinal})",
                              "implements", edge.text, state))
    return items


def preflight(selected: Sequence[Selected], pointers: Mapping[str, Sequence[CodePointer]], *,
              extractor: Extractor = default_extractor) -> Result[Prepared, ClientError]:
    """Everything that can refuse, for every record, before any request (REQ-JEV-0230). A record with no pointer row is
    not judged (REQ-JEV-0227): it is reported, makes no item and never counts as passing."""
    if not selected:
        return fail("VALIDATION.INPUT", "no record selected", "Pass one or more --req, --adr or --nfr ids.")
    items: list[Item] = []
    summaries = []
    not_judged = []
    seen: set[str] = set()
    for chosen in selected:
        rid = chosen.id
        if chosen.kind not in ("req", "nfr", "adr"):
            return fail("VALIDATION.INPUT", f"{rid}: kind {chosen.kind!r} is not req, nfr or adr", "Select a REQ, NFR or ADR.")
        if rid in seen:
            return fail("VALIDATION.INPUT", f"{rid} is selected twice", "Select each record once.")
        seen.add(rid)
        mine = tuple(pointers.get(rid) or ())
        if not mine:
            not_judged.append({"id": rid, "kind": chosen.kind, "judged": False, "reason": "no_pointer", "pass": None})
            continue
        statements = select_statements(chosen)
        if isinstance(statements, Err):
            return statements
        charts = select_flowcharts(chosen)
        if isinstance(charts, Err):
            return charts
        code = record_code(rid, mine, extractor)
        if isinstance(code, Err):
            return code
        made = _items(chosen, statements.value, charts.value, code.value)
        if not made:
            return fail("RECORD.STATEMENTS", f"{rid} has no statement or diagram edge to check",
                        "Check that the record has MUST or MUST NOT statements (REQ, NFR) or Decision text (ADR).", record=rid)
        items.extend(made)
        summaries.append({"id": rid, "kind": chosen.kind, "judged": True,
                          "pointers": [{"id": p.id, "repo_id": p.repo_id, "kind": p.kind, "expect": p.expect,
                                        "path_glob": p.path_glob, "language": p.language, "query": p.query,
                                        "capture": p.capture, "sources": sorted(s.path for s in p.sources)}
                                       for p in sorted(mine, key=lambda p: (p.repo_id, p.path_glob, p.id))],
                          "statements": sum(1 for i in made if i.kind == "statement"),
                          "edges": sum(1 for i in made if i.kind == "edge")})
    ids = [item.id for item in items]
    if len(set(ids)) != len(ids):
        return fail("SCRIPT.INTERNAL", "duplicate item identities", "Report this with the command line.")
    return Ok(Prepared(tuple(items), tuple(summaries), tuple(not_judged)))


def request_body(item: Item, questions: Mapping[str, Mapping[str, Any]], model: str) -> dict:
    """One request: the item's state and its single yes/no question."""
    return {"model": model, "state": dict(item.state), "questions": {item.question: dict(questions[item.question])}}


def request_id(item: Item, run: int) -> str:
    """Also the answers-file key: answers are keyed by item identity and run, never by arrival order."""
    return f"{item.id}/r{run}"


# --------------------------------------------------------------------------- #
# Answers and the gate (REQ-JEV-0228, REQ-JEV-0230)
# --------------------------------------------------------------------------- #
_CHOICE_KEYS = frozenset({"type", "choice", "confidence", "probabilities"})


def typed_choice(answers: Mapping[str, Any], question: str, rid: str) -> Result[tuple[str, float], ClientError]:
    """The yes/no choice and its finite confidence; anything else is DECIDR.RESPONSE_INVALID, never a yes."""
    if not isinstance(answers, Mapping) or set(answers) != {question}:
        return fail("DECIDR.RESPONSE_INVALID", f"{rid}: expected exactly one answer, to {question}",
                    "Rerun; a malformed answer is not a verdict.", request_id=rid)
    raw = answers[question]
    if isinstance(raw, ChoiceAnswer):
        answer = raw
    elif isinstance(raw, Mapping):
        extra = sorted(str(k) for k in set(raw) - _CHOICE_KEYS)
        if extra:
            return fail("DECIDR.RESPONSE_INVALID",
                        f"{rid}: {question} carries keys outside {sorted(_CHOICE_KEYS)}: {extra}",
                        "Rerun; a malformed answer is not a verdict (free-text explanations are not accepted).",
                        request_id=rid)
        answer = typed_answer(raw)
    else:
        return fail("DECIDR.RESPONSE_INVALID",
                    f"{rid}: {question} is not a choice answer",
                    "Rerun; a malformed answer is not a verdict (free-text explanations are not accepted).",
                    request_id=rid)
    if not isinstance(answer, ChoiceAnswer):
        return fail("DECIDR.RESPONSE_INVALID", f"{rid}: {question} is not a choice answer",
                    "Rerun; a malformed answer is not a verdict.", request_id=rid)
    choice, confidence = answer.choice, answer.confidence
    if (choice not in CHOICES or type(confidence) not in (int, float) or not math.isfinite(confidence)
            or not 0 <= confidence <= 1):
        return fail("DECIDR.RESPONSE_INVALID", f"{rid}: {question} must be yes or no with a confidence from 0 to 1",
                    "Rerun; a malformed answer is not a verdict.", request_id=rid)
    return Ok((choice, float(confidence)))


def gate_items(items: Sequence[Item], runs: Sequence[Mapping[str, tuple[str, float]]], threshold: float) -> dict:
    """The quality gate (``jev_gate.gate``) per item: each item is gated like one record whose verdict is its choice and
    whose one gate answer is that choice's confidence. An item missing from a run is not comparable and fails."""
    pseudo = []
    for run in runs:
        pseudo.append({item_id: {"record": {"id": item_id, "kind": "implements"}, "verdict": choice,
                                 "waves": [{"reason": [{"statement": {"index": 1, "text": item_id},
                                                        "answers": [{"id": "verdict", "choice": choice, "confidence": confidence}]}]}]}
                       for item_id, (choice, confidence) in run.items()})
    expected = {item.id for item in items}
    gated = {entry["id"]: entry for entry in jev_gate.gate(pseudo, threshold)["records"]} if pseudo else {}
    out = {}
    for item in items:
        entry = gated.get(item.id)
        answers = (entry or {}).get("answers") or []
        first = answers[0] if answers else {}
        out[item.id] = {"pass": bool(entry and entry["pass"]) and all(set(run) == expected for run in runs),
                        "comparable": bool(entry and entry["comparable"]),
                        "choice": first.get("choice"),
                        "median": first.get("median"),
                        "borderline": bool(first.get("borderline")),
                        "verdicts": (entry or {}).get("verdicts") or []}
    return out


def check(selected: Sequence[Selected], pointers: Mapping[str, Sequence[CodePointer]],
          questions: Mapping[str, Mapping[str, Any]], provider: Provider, *, threshold: float = DEFAULT_THRESHOLD, runs: int = RUNS,
          model: str = "jev-latest", extractor: Extractor = default_extractor) -> Result[dict, ClientError]:
    """Preflight, then one request per item per run through ``provider``, then the per-item gate and the report."""
    if runs != RUNS:
        return fail("VALIDATION.INPUT", f"--runs must be {RUNS}: the gate is the three-run median", f"Pass --runs {RUNS}.")
    if not 0.0 <= threshold <= 1.0:
        return fail("VALIDATION.INPUT", "--threshold must be between 0 and 1", "Pass a threshold from 0 to 1.")
    if set(QUESTION_IDS) - set(questions):
        return fail("INPUT.MALFORMED", "the implements question set needs meets and implements",
                    "Use assets/questions/implements.json's shape.")
    prepared = preflight(selected, pointers, extractor=extractor)
    if isinstance(prepared, Err):
        return prepared
    items = prepared.value.items
    bodies = [(run, item, request_body(item, questions, model)) for run in range(1, runs + 1) for item in items]
    answered: list[dict[str, tuple[str, float]]] = [{} for _ in range(runs)]
    for run, item, body in bodies:
        rid = request_id(item, run)
        got = provider(rid, body)
        if isinstance(got, Err):
            return got
        choice = typed_choice(got.value, item.question, rid)
        if isinstance(choice, Err):
            return choice
        answered[run - 1][item.id] = choice.value
    return Ok(report(prepared.value, answered, threshold))


def report(prepared: Prepared, answered: Sequence[Mapping[str, tuple[str, float]]], threshold: float) -> dict:
    gated = gate_items(prepared.items, answered, threshold)
    results = []
    for item in prepared.items:
        outcome = gated[item.id]
        results.append({"id": item.id, "record": item.record, "kind": item.kind, "location": item.location,
                        "question": item.question, "text": item.text, "code": item.code,
                        "runs": [{"run": n, "verdict": run[item.id][0], "confidence": run[item.id][1]} if item.id in run
                                 else {"run": n, "verdict": None, "confidence": None} for n, run in enumerate(answered, 1)],
                        "choice": outcome["choice"], "median": outcome["median"], "borderline": outcome["borderline"],
                        "comparable": outcome["comparable"], "pass": outcome["pass"]})
    records = []
    for summary in prepared.records:
        mine = [r for r in results if r["record"] == summary["id"]]
        records.append({**summary, "pass": all(r["pass"] for r in mine),
                        "failed": [r["id"] for r in mine if not r["pass"]],
                        "borderline": any(r["borderline"] for r in mine)})
    failed = [{"id": r["id"], "record": r["record"], "kind": r["kind"], "location": r["location"], "text": r["text"],
               "choice": r["choice"], "median": r["median"], "borderline": r["borderline"], "comparable": r["comparable"]}
              for r in results if not r["pass"]]
    # Not-judged records are reported but excluded from the gate; with no judged record there is no passing verdict.
    return {"threshold": threshold, "runs": len(answered), "pass": bool(records) and all(r["pass"] for r in records),
            "judged": len(records), "not_judged": [r["id"] for r in prepared.not_judged],
            "records": records + list(prepared.not_judged), "failed": failed, "items": results}


def dry_run(selected: Sequence[Selected], pointers: Mapping[str, Sequence[CodePointer]],
            questions: Mapping[str, Mapping[str, Any]], *, model: str = "jev-latest",
            extractor: Extractor = default_extractor) -> Result[dict, ClientError]:
    """Preflight and the run-1 request of every item; calls nothing."""
    prepared = preflight(selected, pointers, extractor=extractor)
    if isinstance(prepared, Err):
        return prepared
    requests = [{"request_id": request_id(item, 1), "item": item.id, "request": request_body(item, questions, model),
                 "request_bytes": len(json.dumps(request_body(item, questions, model)).encode("utf-8"))}
                for item in prepared.value.items]
    return Ok({"records": list(prepared.value.records) + list(prepared.value.not_judged),
               "not_judged": [r["id"] for r in prepared.value.not_judged], "items": len(requests), "runs": RUNS, "requests": requests})
