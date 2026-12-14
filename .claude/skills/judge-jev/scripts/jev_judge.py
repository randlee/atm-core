#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pydantic>=2.7,<3",
#   "pyyaml>=5.1",
#   "pyoxigraph>=0.5,<0.6",
#   "pyshacl>=0.30,<1",
#   "sc-observability==1.5.0",
#   # sc-decidr includes both the decidr and sitr APIs.
#   "sc-decidr==0.4.1",
# ]
# ///
"""jev_judge.py

Run it with ``uv run --script jev_judge.py ...``: the inline metadata above
supplies its dependencies. pydantic (v2) defines the model of every JSON
input (ADR-JEV-0005) and is imported at the top (DEPENDENCY.PYDANTIC when it
does not import); the others are imported lazily where they are needed (pyoxigraph and pyshacl only when a definitions file is read). The
run log uses the native sc-decidr Logger; historical reads use sc-observability's query API. A live
Jev call reads the committed ``allow_remote_judge`` answer through
``judge_jev_settings.py`` (PyYAML when the settings file exists). Everything
else is the standard library.

Consumer JSON inputs (quality trees, question sets, fixture envelopes, Raptor
indexes and batch request lines) are parsed by ``strict_loads`` and strict
pydantic models. The wheel validates provider replies; the shared client
validates offline fixture answers. ``validate`` checks consumer input models.

Expected failures travel as values: a function that can fail returns
``Ok(value)`` or ``Err(ClientError)`` (see ``result.py``) and its caller
propagates the ``Err`` explicitly. ``main`` is the only place an error becomes
JSON on stdout and an exit code; anything unexpected that still raises is
reported there as SCRIPT.INTERNAL.

Subcommands
  batch           low layer: JSONL request lines (stdin or --input) -> one JSONL result line per (item, candidate,
                  repeat) on stdout as each answer arrives; each request, answer and result is also a log event in the
                  native log ~/.sc-agent/logs/judge-jev.log.jsonl; never writes beads
  quality         one or more REQs, ADRs or NFRs (repeated --req|--adr|--nfr <id>) from a Raptor import index
                  (--index), each judged with its kind's decision tree (assets/questions/quality-<kind>.json or
                  --questions): one batch request per wave, or per statement of a per-statement wave; every wave
                  reports each question's answer (per statement) as its reason;
                  answers pick the next wave, and the last wave's verdict_rules (or a leaf) give the verdict; every
                  wave is logged, all records under one run name; a record's definitions (--definitions, default the
                  .sc/judge-jev/ definitions files) ride in the request state (ADR-JEV-0008)
  compare-definition
                  runs the requests one or more candidate definitions reach, without them and with them, and
                  reports each answer's choice and confidence on both sides and whether the definitions are material:
                  an answer flips or its confidence crosses the decision threshold (REQ-JEV-0213)
  implements      the implements check (REQ-JEV-0228..0231): sitr extracts the code each record's pointer selects; Jev
                  answers yes/no per MUST/MUST NOT statement (ADR: per Decision paragraph or list item) and per Mermaid
                  flowchart edge, three runs; the quality gate decides each item (median confidence >= --threshold - 0.05; up to --threshold + 0.05 flagged borderline);
                  every check (pointer, sources, extraction, IMPLEMENTS.NO_MATCH, diagram parse) runs before any request
  doctor          checks every tree, question set and definitions file of the repository scope, calls nothing
                  (REQ-JEV-0214, REQ-JEV-0215)

Every subcommand prints JSON to stdout (or markdown with --format md where
supported).

Exit codes
  A tool failure is an exit code; a negative answer from a command that ran
  properly is not. There is no exit 1.
  2  the command could not do its job: {"success": false, "data": null|{...},
     "error": {code, message, recoverable, suggested_action}} (bad input or
     arguments as VALIDATION.INPUT, a missing or unreadable file, a malformed
     record or override, bad credentials, remote judging not allowed by
     allow_remote_judge in .sc/judge-jev/settings.yaml as
     POLICY.REMOTE_JUDGE_DISABLED, a missing dependency, an internal error as
     SCRIPT.INTERNAL, and any Jev call that produced no answer: a Jev HTTP
     error, a network or transport failure, an invalid response, or a missing
     or malformed answers-file entry)
  130 interrupted: the error envelope with code CANCELED (recoverable true)
  `batch` stdout carries only result lines: exit 0 when every
  line has an answer (or --dry-run); exit 2 with the error envelope on
  stderr when any line has none (each such line has ok false and its error);
  an error before the first line prints the envelope on stdout as usual.
"""
from __future__ import annotations

import argparse
import functools
import datetime as _dt
import difflib
import hashlib
import json
import math
import os
import pathlib
import re
import sys
from typing import Annotated, Any, Literal, NamedTuple, Optional, Union

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from result import ROUTING_KEY, Err, Ok, Result, utf8_stdio  # noqa: E402
from jev_errors import redact_sensitive
from decidr_client import (ClientError, BatchSettings, BatchJob, StreamedResult,
                           BATCH_MAX_WORKERS, BATCH_FIXTURE_ERROR, BATCH_ID_RE,
                           BATCH_RETRIES as BATCH_FIXTURE_RETRY_LIMIT,
                           REPO_ROOT_HELP, CANCELED_EXIT, canceled_envelope,
                           batch_request_id, safe_id)
import jev_definitions  # noqa: E402  (standard library only)
import jev_runs  # noqa: E402  (standard library at import)
import judge_jev_paths  # noqa: E402  (standard library only)
import decidr_client  # noqa: E402  (wheel is loaded only for live calls)
import jev_implements  # noqa: E402  (standard library only)

try:
    from pydantic import (AfterValidator, BaseModel, ConfigDict, Discriminator, Field, PrivateAttr, RootModel, Tag,
                          ValidationError, model_validator)
    from pydantic_core import PydanticCustomError
except ImportError as _exc:  # before any model exists: print the typed error by hand and stop
    if __name__ != "__main__":
        raise
    print(json.dumps({"success": False, "data": None, "error": {
        "code": "DEPENDENCY.PYDANTIC", "message": f"pydantic (v2) is required for the input models and did not import: {_exc}",
        "recoverable": False, "suggested_action": "Run with `uv run --script jev_judge.py ...` (its inline metadata pins "
                                                  "pydantic>=2.7,<3), or python3 -m pip install 'pydantic>=2.7,<3'."}}, indent=2))
    sys.exit(2)


DEFAULT_MODEL = "jev-latest"
DEFAULT_THRESHOLD = 0.6
DEFAULT_MAX_REQUEST_BYTES = 24000  # plan gate: what Jev reads reliably (a planted contradiction 28k deep scored 0.46 vs 0.79 near the top)
DEFAULT_MAX_REQUEST_BYTES_DEV = 64000  # dev gate: evidence is long; Jev accepted 107k bytes in one attempt, halving never fired in 245 requests
PROBABILITY_ROUNDING = 0.01        # Jev rounds each probability; the sum may be off by this per option
HERE = pathlib.Path(__file__).resolve().parent
QUESTIONS_DIR = HERE.parent / "assets" / "questions"
KINDS = ("directive", "prohibition", "structural")  # how decide() gates: see decide(); structural anchors skip Jev at the plan gate
REQUIRED_ROLES = ("relevance", "compliance", "conflict")
MAX_PROBLEMS = 5                    # pydantic errors named in one refusal message
MAX_MESSAGE = 300                   # characters of one problem in a refusal message
ATTEMPT_MESSAGE_LIMIT = 500         # characters of an error message recorded in a result line: bounds its log events
FIXTURE_CODE_LIMIT = 64             # characters of an answers-file {"__error__": code}: the code is logged unclipped, so it is bounded at load


# --------------------------------------------------------------------------- #
# plumbing
# --------------------------------------------------------------------------- #
def fail(code: str, message: str, **fields) -> Err[ClientError]:
    """An expected failure as a value: ``return fail(...)`` where the old code raised."""
    return Err(ClientError(code, message, **fields))


EMIT_MAX_DEPTH = 100  # containers nested deeper than this are replaced by a marker in emitted output (json.dumps(indent=) recurses)
EMIT_TRUNCATED = "<truncated: nested deeper than %d levels>" % EMIT_MAX_DEPTH


def bound_depth(value, limit: int = EMIT_MAX_DEPTH):
    """A copy of ``value`` whose containers nest at most ``limit`` deep; a deeper container becomes EMIT_TRUNCATED. Iterative."""
    if not isinstance(value, (dict, list, tuple)) or hasattr(value, "_fields"):
        return value
    root = {} if isinstance(value, dict) else []
    stack = [(value, root, 1)]
    while stack:
        source, out, depth = stack.pop()
        for key, child in (source.items() if isinstance(source, dict) else enumerate(source)):
            if isinstance(child, (dict, list, tuple)) and not hasattr(child, "_fields"):
                if depth >= limit:
                    kid = EMIT_TRUNCATED
                else:
                    kid = {} if isinstance(child, dict) else []
                    stack.append((child, kid, depth + 1))
            else:
                kid = child
            if isinstance(out, dict):
                out[key] = kid
            else:
                out.append(kid)
    return root


def _reject_constant(name: str):
    raise ValueError(f"{name} is not a JSON number")


JSON_MAX_DEPTH = 500  # deepest container nesting accepted in any JSON input, on every Python (3.14's parser has no recursion limit)


def _json_depth_exceeds(value, limit: int) -> bool:
    """True when ``value``'s containers nest deeper than ``limit``. Iterative, so any depth is measured without recursing."""
    stack = [(value, 1)] if isinstance(value, (dict, list)) else []
    while stack:
        node, depth = stack.pop()
        if depth > limit:
            return True
        stack.extend((child, depth + 1) for child in (node.values() if isinstance(node, dict) else node)
                     if isinstance(child, (dict, list)))
    return False


def strict_loads(text: str):
    """json.loads that also refuses what later breaks a request or the log: NaN and Infinity, a string that is not
    encodable UTF-8 (a lone surrogate escape), containers nested deeper than JSON_MAX_DEPTH. Raises ValueError (oversized
    integers, deep nesting and malformed JSON included) or RecursionError (nesting too deep for the parser); callers turn
    both into a typed error. The depth limit makes the refusal the same on every Python: 3.11-3.13 raise RecursionError
    near 1000 levels, 3.14 parses any depth."""
    value = json.loads(text, parse_constant=_reject_constant)
    if _json_depth_exceeds(value, JSON_MAX_DEPTH):
        raise ValueError(f"containers are nested deeper than {JSON_MAX_DEPTH} levels")
    json.dumps(value, ensure_ascii=False, allow_nan=False).encode("utf-8")
    return value


def utf8_text(text: str) -> str:
    """Text that encodes as UTF-8; JSON-escaped (ASCII) when it holds a lone surrogate, so output never fails."""
    try:
        text.encode("utf-8")
        return text
    except UnicodeEncodeError:
        return text.encode("utf-8", "backslashreplace").decode("utf-8")


def emit(obj, fmt: str = "json") -> None:
    obj = redact_sensitive(decidr_client.json_answers(bound_depth(obj)))  # always printable: nesting beyond EMIT_MAX_DEPTH is marked, never a traceback
    if fmt == "json":
        text = json.dumps(obj, indent=2, ensure_ascii=False)
        try:
            text.encode("utf-8")
        except UnicodeEncodeError:
            text = json.dumps(obj, indent=2, ensure_ascii=True)
        print(text)
    else:
        print(utf8_text(str(obj)))


def now_utc() -> _dt.datetime:
    return _dt.datetime.now(_dt.timezone.utc)


def stamp() -> str:
    return now_utc().strftime("%Y%m%dT%H%M%SZ")


def read_source(path: str, what: str, action: str = "") -> Result[str, ClientError]:
    """The UTF-8 text of a file, or of stdin for ``-``; line endings are normalised to LF. Invalid UTF-8 is INPUT.MALFORMED
    (a typed error, never a crash)."""
    if path == "-":
        try:
            buffer = getattr(sys.stdin, "buffer", None)
            text = buffer.read().decode("utf-8") if buffer is not None else sys.stdin.read()
        except (OSError, ValueError, AttributeError) as exc:  # UnicodeDecodeError is a ValueError; a closed stdin
            return fail("INPUT.MALFORMED", f"{what} on stdin could not be read: {type(exc).__name__}: {exc}",
                        action="Pass UTF-8 text on stdin.")
        return Ok(text.replace("\r\n", "\n"))
    p = pathlib.Path(path) if path else None
    if p is None or not path.strip() or not p.is_file():
        return fail("INPUT.MISSING", f"{what} not found: {path!r}" + (" (not a regular file)" if p is not None and path.strip() and p.exists() else ""),
                    action=action or f"Pass the path of an existing file for the {what}.")
    try:
        return Ok(p.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError) as exc:
        return fail("INPUT.MALFORMED", f"{what} could not be read: {exc}", action=f"Check {path} is a readable UTF-8 file.")


def decode_json(text: str, path: str, what: str) -> Result[Any, ClientError]:
    """The strict JSON of ``text`` (see strict_loads); INPUT.MALFORMED for anything else."""
    on = " on stdin" if path == "-" else ""
    try:
        return Ok(strict_loads(text))
    except (ValueError, RecursionError) as exc:
        return fail("INPUT.MALFORMED", f"{what}{on} is not valid JSON: {type(exc).__name__}: {exc}",
                    action=f"Fix the JSON in {'the input' if path == '-' else path}.")


def load_json(path: str, what: str) -> Result[Any, ClientError]:
    text = read_source(path, what)
    if isinstance(text, Err):
        return text
    return decode_json(text.value, path, what)


def content_sha256(text: str) -> str:
    """The digest of a file's text, CRLF as LF, so a Windows checkout (core.autocrlf) gives the same digest as any other."""
    return hashlib.sha256(text.replace("\r\n", "\n").encode("utf-8", "backslashreplace")).hexdigest()


# --------------------------------------------------------------------------- #
# models (ADR-JEV-0005): one strict pydantic model per JSON input; a refusal names the field path and the rule
# --------------------------------------------------------------------------- #
def _non_blank(value: str) -> str:
    if not value.strip():
        raise ValueError("must not be blank")
    return value


def _safe_id_text(value: str) -> str:
    if not re.fullmatch(BATCH_ID_RE, value):
        raise ValueError("must be letters, digits and _.:- only, starting with a letter or digit, at most 128 characters")
    return value


SafeId = Annotated[str, AfterValidator(_safe_id_text)]
NonBlank = Annotated[str, AfterValidator(_non_blank)]
Probability = Annotated[float, Field(ge=0, le=1, allow_inf_nan=False)]
Choices = Union[str, Annotated[list[str], Field(min_length=1)]]  # a rule's condition value: one choice, or any of several
JsonObjects = Annotated[dict[str, dict[str, Any]], Field(min_length=1)]  # Jev's own question objects, passed through verbatim


class Closed(BaseModel):
    """A format judge-jev owns: wrong types are refused, not coerced, and unknown fields are refused."""

    model_config = ConfigDict(strict=True, extra="forbid")


class Open(BaseModel):
    """A format another tool owns: wrong types are refused, unknown fields are kept."""

    model_config = ConfigDict(strict=True, extra="allow")


# The fields below default to None without allowing it: pydantic does not validate a default, so an absent field is None
# and an explicit null is refused, as the hand-written checks did.
class ChoiceQuestion(Closed):
    type: Literal["choice"]
    instructions: NonBlank
    criteria: Annotated[dict[NonBlank, NonBlank], Field(min_length=2, max_length=255)]  # option name -> description


CROSSCHECK_RELATIONS = ("unrelated", "compatible", "A restricts B", "B restricts A", "both")


class CrosscheckQuestions(Closed):
    schema_: Literal["judge-jev/crosscheck-questions/1"] = Field(alias="schema")
    version: Literal[1]
    questions: dict[str, ChoiceQuestion]

    @model_validator(mode="after")
    def _templates(self):
        if set(self.questions) != {"restates", "relation"}:
            raise ValueError("questions must contain exactly restates and relation")
        for name, choices in (("restates", ("yes", "no")), ("relation", CROSSCHECK_RELATIONS)):
            question = self.questions[name]
            if set(question.criteria) != set(choices):
                raise ValueError(f"{name} criteria must be {', '.join(choices)}")
            if not all(slot in question.instructions for slot in ("{id}", "{text}")):
                raise ValueError(name + " instructions need both {id} and {text} placeholders")
        return self


class NextRule(Closed):
    when: dict[str, Choices] = Field(default_factory=dict)  # question id -> choice or [choices]; every pair must match
    goto: str


class VerdictRule(Closed):
    any_: dict[str, Choices] = Field(default_factory=dict, alias="any")  # matches when any listed question got its choice
    all_: dict[str, Choices] = Field(default_factory=dict, alias="all")  # and every listed question got its choice
    verdict: str


class Leaf(Closed):
    verdict: str


class Wave(Closed):
    """Questions and exactly one of ``next`` (ordered {when, goto}) or ``verdict_rules`` (ordered {any, all, verdict});
    ``per: statement`` sends the wave once per statement of the record field ``statements`` (kept by ``modals``)."""

    questions: Annotated[dict[SafeId, ChoiceQuestion], Field(min_length=1)]
    next: Annotated[list[NextRule], Field(min_length=1)] = None
    verdict_rules: Annotated[list[VerdictRule], Field(min_length=1)] = None
    per: Literal["statement"] = None
    statements: NonBlank = None
    modals: Annotated[list[str], Field(min_length=1)] = None
    only_matched: bool = None  # per-statement wave reached by a next rule: ask only the statements that rule matched
    # Routing-only questions (REQ-JEV-0226): asked, and their highest-probability choice routes the walk, but they never
    # gate. Their reason entries carry ``routing: true`` and jev_gate leaves them out of the confidence gate.
    routing: Annotated[list[SafeId], Field(min_length=1)] = None

    @model_validator(mode="after")
    def _rules_and_per(self):
        if self.only_matched and self.per != "statement":
            raise ValueError("only_matched needs per statement")
        if (self.next is None) == (self.verdict_rules is None):
            raise ValueError("needs exactly one of next or verdict_rules")
        if self.per is None:
            stray = [name for name in ("statements", "modals") if getattr(self, name) is not None]
            if stray:
                raise ValueError(f"has {' and '.join(stray)} without per")
        elif self.statements is None:
            raise ValueError('per "statement" needs statements, the record field to split')

        def conditions(label: str, when: dict) -> None:
            for qid, wanted in when.items():
                if qid not in self.questions:
                    raise ValueError(f"{label}.{qid}: {qid!r} is not a question of this wave")
                for choice in ([wanted] if isinstance(wanted, str) else wanted):
                    if choice not in self.questions[qid].criteria:
                        raise ValueError(f"{label}.{qid}: {choice!r} is not an option of question {qid!r} "
                                         f"(options: {list(self.questions[qid].criteria)})")

        for qid in self.routing or []:
            if qid not in self.questions:
                raise ValueError(f"routing.{qid}: {qid!r} is not a question of this wave")

        if self.next is not None:
            for i, rule in enumerate(self.next):
                conditions(f"next[{i}].when", rule.when)
            if self.next[-1].when:
                raise ValueError("the last next rule must have no when, so every combination of answers has an outcome")
        else:
            for i, rule in enumerate(self.verdict_rules):
                conditions(f"verdict_rules[{i}].any", rule.any_)
                conditions(f"verdict_rules[{i}].all", rule.all_)
            if self.verdict_rules[-1].any_ or self.verdict_rules[-1].all_:
                raise ValueError("the last verdict_rules rule must have no any or all, so every combination of answers has an outcome")
        return self


def _node_tag(value) -> str:
    return "wave" if isinstance(value, dict) and "questions" in value else "leaf"  # a node without questions is a leaf


TreeNode = Annotated[Union[Annotated[Wave, Tag("wave")], Annotated[Leaf, Tag("leaf")]], Discriminator(_node_tag)]


def _goto_cycle(nodes: dict):
    """A node that can reach itself through ``next`` rules, or None (the rules are already checked)."""
    def targets(node) -> list:
        return [r.goto for r in (node.next or [])] if isinstance(node, Wave) else []

    color = {}
    for root in nodes:
        if root in color:
            continue
        color[root] = 1
        stack = [(root, iter(targets(nodes[root])))]
        while stack:
            node_id, pending = stack[-1]
            nxt = next(pending, None)
            if nxt is None:
                color[node_id] = 2
                stack.pop()
            elif color.get(nxt) == 1:
                return nxt
            elif nxt not in color:
                color[nxt] = 1
                stack.append((nxt, iter(targets(nodes[nxt]))))
    return None


class QualityTreeModel(Closed):
    """A quality decision tree (assets/questions/quality-<kind>.json): waves and leaves, the walk starting at ``start``."""

    schema_: str = Field(default=None, alias="schema")
    id: str
    kind: Optional[Literal["req", "adr", "nfr"]] = None
    version: int = None
    approved: bool = None
    note: str = None
    start: str
    nodes: Annotated[dict[SafeId, TreeNode], Field(min_length=1)]

    @model_validator(mode="after")
    def _graph(self):
        if self.start not in self.nodes:
            raise ValueError(f"start {self.start!r} is not a node")
        if not isinstance(self.nodes[self.start], Wave):
            raise ValueError(f"start {self.start} is a leaf; the first node must be a wave")
        for node_id, node in self.nodes.items():
            for i, rule in enumerate(node.next or []) if isinstance(node, Wave) else ():
                if rule.goto not in self.nodes:
                    raise ValueError(f"nodes.{node_id}.next[{i}].goto: {rule.goto!r} is not a node")
        looped = _goto_cycle(self.nodes)
        if looped is not None:
            raise ValueError(f"node {looped} can lead back to itself: the tree has a cycle")
        return self


class QuestionSet(Closed):
    """A gate's question set (assets/questions/plan.json, dev.json): Jev's questions and the roles that gate the verdict."""

    schema_: str = Field(default=None, alias="schema")
    gate: str = None
    version: int = None
    notes: str = None
    roles: dict[str, str]
    questions: JsonObjects

    @model_validator(mode="after")
    def _roles_name_questions(self):
        _check_role_map(self.questions, self.roles, REQUIRED_ROLES)
        return self


def _check_role_map(questions: dict, roles: dict, required: tuple) -> None:
    """Every required role, and the optional evidence role if present, names a question of the set (QUESTIONS.ROLES)."""
    for role in required:
        if roles.get(role) not in questions:
            raise PydanticCustomError("roles", "must map role '{role}' to a question id in the set", {"role": role})
    evidence = roles.get("evidence")
    if evidence is not None and evidence not in questions:
        raise PydanticCustomError("roles", "maps role 'evidence' to '{evidence}', which is not a question in the set", {"evidence": evidence})


MAX_TERM, MAX_DEFINITION_TEXT, MAX_SOURCE, MAX_LOCATION = 128, 2000, 512, 512  # characters; a definition is short, never truncated
IRI_TEXT = re.compile(r"[A-Za-z][A-Za-z0-9+.-]+:\S+")  # two or more scheme characters: "C:/x" is a drive path, not an IRI
RECORD_IRI = re.compile(r"[^#\s]+#[^#\s]+")  # <repository URN>#<record id>


def _single_line(value: str) -> str:
    if "\n" in value or "\r" in value:
        raise ValueError("must be one line")
    return value


def _repo_relative(value: str) -> str:
    """A repo-relative path, optionally followed by ``#Heading`` or ``::Symbol``: not absolute, no ``..`` step, no NUL."""
    path = value.partition("::")[0].partition("#")[0]
    steps = path.replace("\\", "/").split("/")
    if "\x00" in value or path.startswith(("/", "\\")) or re.match(r"[A-Za-z]:", path) or ".." in steps or not path.strip():
        raise ValueError("must be a path relative to the repository (no leading slash or drive, no '..')")
    return value


def _source_text(value: str) -> str:
    return value if IRI_TEXT.fullmatch(value) else _repo_relative(value)


def _record_iri_text(value: str) -> str:
    if not RECORD_IRI.fullmatch(value):
        raise ValueError("must be a Raptor record IRI, <repository URN>#<record id> (see jev_runs.record_iri)")
    return value


LocationText = Annotated[str, AfterValidator(_non_blank), AfterValidator(_repo_relative), Field(max_length=MAX_LOCATION)]


class LocationBody(RootModel[LocationText]):
    """A location string (docs/cli.md, Locations): ``path``, ``path#Heading`` or ``path::Symbol``, relative to the repository."""


class AttachmentBody(Closed):
    """One ``jj:Attachment`` of a definition: the record (a Raptor record IRI) and optionally one location."""

    record: Annotated[str, AfterValidator(_record_iri_text), Field(max_length=MAX_SOURCE)]
    location: Optional[LocationText] = None


class DefinitionBody(Closed):
    """The body of a ``jj:Definition`` (ADR-JEV-0008): a non-blank one-line term, a non-blank text, and the source
    (a repo-relative path or a record IRI as a string); the attachments are the graph's edges, checked again here."""

    term: Annotated[str, AfterValidator(_non_blank), AfterValidator(_single_line), Field(max_length=MAX_TERM)]
    text: Annotated[str, AfterValidator(_non_blank), Field(max_length=MAX_DEFINITION_TEXT)]
    source: Annotated[str, AfterValidator(_non_blank), AfterValidator(_source_text), Field(max_length=MAX_SOURCE)]
    attachments: list[AttachmentBody] = []


class DefinitionEntry(Closed):
    """A definition as a request carries it in its state: the term and its text, nothing else."""

    term: Annotated[str, AfterValidator(_non_blank), AfterValidator(_single_line), Field(max_length=MAX_TERM)]
    text: Annotated[str, AfterValidator(_non_blank), Field(max_length=MAX_DEFINITION_TEXT)]


class BatchItem(Open):
    id: SafeId
    title: str = None
    text: NonBlank


class BatchAnchor(Open):
    id: SafeId
    statement: NonBlank
    scope: str = None
    kind: Literal["directive", "prohibition", "structural"] = None


class BatchCandidate(Closed):
    candidate_id: SafeId
    questions: JsonObjects
    roles: dict[str, str] = None
    _effective_roles: dict = PrivateAttr(default_factory=dict)

    @model_validator(mode="after")
    def _roles(self, info):
        """Context: ``anchored`` (the line has an anchor, so the three roles are required) and ``base_roles`` (the gate's)."""
        context = info.context or {}
        anchored = bool(context.get("anchored"))
        roles = self.roles or (context.get("base_roles") or {} if anchored else {})
        if anchored:
            _check_role_map(self.questions, roles, REQUIRED_ROLES)
        self._effective_roles = roles
        return self

    @property
    def effective_roles(self) -> dict:
        return self._effective_roles


class RequestLine(Closed):
    """One line of a batch request stream (assets/schemas/jev-batch-request.schema.json)."""

    item: BatchItem
    anchor: BatchAnchor = None
    location: Annotated[str, AfterValidator(_non_blank), Field(max_length=MAX_LOCATION)] = None
    definitions: Annotated[list[DefinitionEntry], Field(min_length=1)] = None
    questions: Annotated[list[BatchCandidate], Field(min_length=1)]

    @model_validator(mode="after")
    def _distinct_candidates(self):
        seen = set()
        for cand in self.questions:
            if cand.candidate_id in seen:
                raise ValueError(f"candidate {cand.candidate_id} is listed twice (use --repeat for repeats)")
            seen.add(cand.candidate_id)
        return self


def _record_has_id(record: dict) -> dict:
    if not isinstance(record.get("id"), str):
        raise ValueError("needs a string id")
    return record


class RaptorDiagnostics(Open):
    issues: list[dict[str, Any]]


class RaptorIndex(Open):
    """The parts of Raptor's import index (scripts/extract.py --output) that ``quality`` reads; the records are Raptor's and stay open."""

    metadata: dict[str, Any] = None
    requirements: list[Annotated[dict[str, Any], AfterValidator(_record_has_id)]] = None
    decisions: list[Annotated[dict[str, Any], AfterValidator(_record_has_id)]] = None
    diagnostics: RaptorDiagnostics


class FixtureError(Closed):
    code: str = Field(alias="__error__", min_length=1, max_length=FIXTURE_CODE_LIMIT)  # BATCH_FIXTURE_ERROR: the attempt fails with this code


def _fixture_problems(entries: dict) -> list:
    """Each envelope problem of an answers file as ``path: rule``. The envelope is what is decidable before any request: an
    entry is an object, {"__error__": code} (a string code of 1 to FIXTURE_CODE_LIMIT characters, nothing else), or a non-empty list of
    those (successive attempts). What an answer object holds (its questions, choices, probabilities) is Jev's response and is
    interpreted through the shared typed-answer boundary after fixture loading, so a test can feed an invalid answer on purpose."""
    problems = []
    for key, entry in entries.items():
        attempts = entry if isinstance(entry, list) else [entry]
        if isinstance(entry, list) and not entry:
            problems.append(f"{key}: List should have at least 1 item after validation, not 0")
        for n, attempt in enumerate(attempts):
            where = f"{key}.{n}" if isinstance(entry, list) else key
            if isinstance(attempt, dict) and BATCH_FIXTURE_ERROR in attempt:
                parsed = validate_model(FixtureError, attempt)
                if isinstance(parsed, Err):
                    problems.append(f"{where}: {parsed.error.text}")
            elif not isinstance(attempt, dict):
                problems.append(f"{where}: Input should be an object of answers, an object with {BATCH_FIXTURE_ERROR}, or a list of them")
    return problems


class AnswersFile(RootModel[dict[str, Any]]):
    """The envelope of an answers file, the one model `validate --answers` and every command that reads --answers-file apply
    before the first request: an object of string keys, each an object or a non-empty list of objects, an object with
    {"__error__": code} holding only a string code of 1 to FIXTURE_CODE_LIMIT characters."""

    model_config = ConfigDict(strict=True)

    @model_validator(mode="after")
    def _entries(self):
        problems = _fixture_problems(self.root)
        if problems:
            raise ValueError("; ".join(_clip(p) for p in problems[:MAX_PROBLEMS]) + (f"; and {len(problems) - MAX_PROBLEMS} more" if len(problems) > MAX_PROBLEMS else ""))
        return self


class Refused(NamedTuple):
    """A model refusal: the message (one ``path: rule`` per problem), and the first problem's location and type."""
    text: str
    first_loc: tuple
    first_type: str


def _clip(text: str, limit: int = MAX_MESSAGE) -> str:
    return text if len(text) <= limit else text[:limit - 3] + "..."


def _loc_text(loc: tuple) -> str:
    parts = list(loc)
    if len(parts) > 2 and parts[0] == "nodes" and parts[2] in ("wave", "leaf"):
        del parts[2]  # the union tag pydantic puts after the node id
    return ".".join(str(part) for part in parts)


def validate_model(model, data, context=None) -> Result[Any, Refused]:
    """``data`` as ``model`` (strict), or the refusal naming each failing field path and the rule it breaks."""
    try:
        return Ok(model.model_validate(data, context=context))
    except ValidationError as exc:
        errors = exc.errors(include_url=False, include_context=False, include_input=False)
    except RecursionError:
        return Err(Refused("the input is nested too deeply to check", (), "recursion_error"))
    lines = []
    for error in errors:
        message = error["msg"].removeprefix("Value error, ")
        where = _loc_text(error["loc"])
        line = _clip(f"{where}: {message}" if where else message)
        if line not in lines:
            lines.append(line)
    text = "; ".join(lines[:MAX_PROBLEMS]) + (f"; and {len(lines) - MAX_PROBLEMS} more" if len(lines) > MAX_PROBLEMS else "")
    return Err(Refused(text, tuple(errors[0]["loc"]), errors[0]["type"]))


# --------------------------------------------------------------------------- #
# judging
# --------------------------------------------------------------------------- #
def question_set_error(refused: Refused, where: str) -> ClientError:
    """A question-set refusal: QUESTIONS.ROLES when a role is the problem, else INPUT.MALFORMED."""
    roles = refused.first_type == "roles" or refused.first_loc[:1] == ("roles",)
    return ClientError("QUESTIONS.ROLES" if roles else "INPUT.MALFORMED", f"{where}: {refused.text}",
                      action="See references/verdict-gating.md for the role contract." if roles else "See assets/questions/plan.json for the shape.")


def parse_question_set(data, where: str) -> Result[QuestionSet, ClientError]:
    parsed = validate_model(QuestionSet, data)
    if isinstance(parsed, Err):
        return Err(question_set_error(parsed.error, where))
    return parsed


def load_question_set(gate: str, override_path: str = "") -> Result[QuestionSet, ClientError]:
    path = override_path or str(QUESTIONS_DIR / f"{gate}.json")
    loaded = load_json(path, f"question set for gate '{gate}'")
    if isinstance(loaded, Err):
        return loaded
    return parse_question_set(loaded.value, f"question set {path}")


def build_state(anchor: dict, item: dict) -> dict:
    return {
        "anchor": {
            "id": anchor["id"],
            "statement": anchor["statement"],
            "scope": anchor.get("scope") or "",
        },
        "item": {
            "id": item["id"],
            "title": item.get("title") or "",
            "text": item["text"],
        },
    }


def answer_choice(ans) -> tuple:
    """Interpret the wheel's typed choice or noul answer for the verdict rules."""
    if hasattr(ans, "noul"):
        p = ans.noul
        return ("yes" if p >= 0.5 else "no", abs(p - 0.5) * 2)
    return ans.choice, ans.confidence


def role_answers(answers: dict, roles: dict) -> dict:
    """{role: (choice, confidence)} for every role that maps to an answered question."""
    out = {}
    for role, qid in (roles or {}).items():
        if qid and qid in answers:
            out[role] = answer_choice(answers[qid])
    return out


def decide(answers: dict, roles: dict, threshold: float, kind: str = "directive") -> tuple:
    """Turn independent Jev answers into one verdict, gating in code (Jev cannot see its own answers).

    directive (and structural at the dev gate): relevance, compliance and conflict all gate, as in the table in
    references/verdict-gating.md. prohibition: the compliance role is ignored, because the default `addressed`
    question answers no for every bead that simply refrains (10 of 10 beads in the measured experiments): not_applicable
    when relevance is no, contradicted when conflict is yes, underspecified when relevance is unclear/low or the
    conflict answer is not a confident no, else satisfied (the dev gate's evidence role still yields asserted_only).
    With threshold 0 the result is the verdict by choices alone: the `leaning`.
    """
    got = role_answers(answers, roles)

    def get(role):
        return got.get(role, (None, 0.0))

    rel, rel_c = get("relevance")
    comp, comp_c = get("compliance")
    conf, conf_c = get("conflict")
    evid, evid_c = get("evidence")

    if kind == "prohibition":
        min_conf = min(rel_c, conf_c)
        if rel == "no" and rel_c >= threshold:
            return "not_applicable", min_conf
        if conf == "yes" and conf_c >= threshold:
            return "contradicted", min_conf
        if rel == "unclear" or rel_c < threshold or conf != "no" or conf_c < threshold:
            return "underspecified", min_conf
        if roles.get("evidence") and evid == "no" and evid_c >= threshold:
            return "asserted_only", min_conf
        return "satisfied", min_conf

    min_conf = min(rel_c, comp_c, conf_c)
    if rel == "no" and rel_c >= threshold:
        return "not_applicable", min_conf
    if conf == "yes" and conf_c >= threshold:
        return "contradicted", min_conf
    if rel == "unclear" or rel_c < threshold or comp == "unclear" or comp_c < threshold:
        return "underspecified", min_conf
    if comp == "no":
        return "not_addressed", min_conf
    if comp == "yes" and conf == "no" and conf_c >= threshold:  # an unsure conflict answer never passes
        if roles.get("evidence") and evid == "no" and evid_c >= threshold:
            return "asserted_only", min_conf
        return "satisfied", min_conf
    return "underspecified", min_conf


def answers_envelope_error(data, where: str) -> Optional[ClientError]:
    """None when ``data`` is a valid answers-file envelope (AnswersFile), else INPUT.MALFORMED naming the field path; the one
    check behind `validate --answers` and --answers-file."""
    parsed = validate_model(AnswersFile, data)
    if isinstance(parsed, Ok):
        return None
    return ClientError("INPUT.MALFORMED", f"{where}: {parsed.error.text}",
                      action="An answers file maps a request key to Jev's answers (an object), a non-empty list of them, or "
                             "an __error__ object with a string code of 1 to " + str(FIXTURE_CODE_LIMIT) + " characters and nothing else.")


def check_threshold(value: float, name: str = "--threshold") -> Result[float, ClientError]:
    if not (0.0 <= value <= 1.0):
        return fail("VALIDATION.INPUT", f"{name} must be between 0 and 1, got {value}")
    return Ok(value)


# --------------------------------------------------------------------------- #
# cli
# --------------------------------------------------------------------------- #
# --------------------------------------------------------------------------- #
# batch (low layer, tracker-neutral): request lines in, one result line per (item, candidate, repeat) out
# --------------------------------------------------------------------------- #
FIXTURE_RETRYABLE_CODES = frozenset(("DECIDR.RATE_LIMITED", "DECIDR.OVERLOADED",
                                     "DECIDR.NETWORK", "DECIDR.RESPONSE_INVALID"))


def request_line_error(refused: Refused, where: str) -> ClientError:
    """A request-line refusal: QUESTIONS.ROLES for a role problem, INPUT.MALFORMED for a candidate's question set, else
    VALIDATION.INPUT."""
    loc = refused.first_loc
    if refused.first_type == "roles":
        code = "QUESTIONS.ROLES"
    elif loc[:1] == ("questions",) and len(loc) >= 3 and loc[2] == "questions":
        code = "INPUT.MALFORMED"
    else:
        code = "VALIDATION.INPUT"
    return ClientError(code, f"{where}: {refused.text}", action="See assets/schemas/jev-batch-request.schema.json.")


def batch_jobs(line, number: int, settings: BatchSettings, base_roles: dict) -> Result[list, ClientError]:
    """Validate request shapes and model request-byte caps, then author the jobs."""
    where = f"request line {number}"
    anchored = isinstance(line, dict) and "anchor" in line
    parsed = validate_model(RequestLine, line, {"anchored": anchored, "base_roles": base_roles})
    if isinstance(parsed, Err):
        return Err(request_line_error(parsed.error, where))
    request = parsed.value
    item, anchor = request.item, request.anchor
    jobs = []
    item_state = {"id": item.id, "title": item.title or "", "text": item.text}
    state = build_state({"id": anchor.id, "statement": anchor.statement, "scope": anchor.scope}, item_state) if anchored else {"item": item_state}
    if request.location is not None:
        state["location"] = request.location
    if request.definitions is not None:  # ADR-JEV-0008: absent when nothing matched, so such a request is as before
        state["definitions"] = [{"term": d.term, "text": d.text} for d in request.definitions]
    kind = anchor.kind or "directive" if anchored else "directive"
    anchor_id = anchor.id if anchored else None
    for cand in request.questions:
        body = {"model": settings.model, "state": state, "questions": cand.questions}
        size = len(json.dumps(body).encode("utf-8"))
        if size > settings.max_request_bytes:
            return fail("JEV.CONTEXT_EXCEEDED", f"{where}: the request for {item.id}/{cand.candidate_id} is {size} bytes, over --max-request-bytes {settings.max_request_bytes}",
                        action="Shorten the item (see references/plan-size-and-shape.md); never raise the cap to make it fit.")

        for r in range(1, settings.repeat + 1):
            rid = batch_request_id(settings.prefix, item.id, anchor_id, cand.candidate_id, r)
            jobs.append(BatchJob(item.id, anchor_id, cand.candidate_id, r, rid, body, cand.questions, cand.effective_roles, kind))

    return Ok(jobs)


def batch_verdict_fields(job, settings, raw):
    """Consumer verdict interpretation; record layout stays in the generated client."""
    verdict = min_conf = leaning = None
    if raw is not None and job.anchor_id is not None:
        verdict, min_conf = decide(raw["answers"], job.roles, settings.threshold, job.kind)
        leaning = decide(raw["answers"], job.roles, 0.0, job.kind)[0]
    return dict(verdict=verdict, min_confidence=min_conf, leaning=leaning)


def _batch_result_line(job: BatchJob, settings: BatchSettings, record) -> dict:
    return decidr_client.result_line(job, settings, record if record["ok"] else None, [],
        None if record["ok"] else record["error"], False, result_fields=batch_verdict_fields)


def run_batch_job(job: BatchJob, settings: BatchSettings, fixture) -> dict:
    """Supply this consumer's verdict callback to the shared result record builder."""
    if settings.dry_run:
        return decidr_client.result_line(job, settings, None, [], None, True)
    attempts, raw, error = [], None, None
    for attempt in range(1, BATCH_FIXTURE_RETRY_LIMIT + 2):
        try:
            _checked = decidr_client.fixture_attempt(job, fixture, attempt, transient_codes=FIXTURE_RETRYABLE_CODES)
            if not _checked["ok"]:
                error = _checked["error"]
                attempts.append({"attempt": attempt, "ok": False,
                    "error": {"code": error.code, "message": _clip(error.message, ATTEMPT_MESSAGE_LIMIT),
                              "recoverable": error.retryable}})
                if not error.retryable:
                    break
                continue
            else:
                raw = _checked["value"]
            error = None
            attempts.append({"attempt": attempt, "ok": True})
            break
        except ClientError as exc:
            error = exc
            attempts.append({"attempt": attempt, "ok": False,
                "error": {"code": error.code, "message": _clip(error.message, ATTEMPT_MESSAGE_LIMIT),
                          "recoverable": error.retryable}})
            if not error.retryable:
                break
    return decidr_client.result_line(job, settings, raw, attempts, error, False, result_fields=batch_verdict_fields)


def parse_request_lines(text: str, path: str) -> Result[list, ClientError]:
    """Request lines from the text of a request stream: one JSON object per non-empty line."""
    lines = []
    for n, line in enumerate(text.splitlines(), start=1):
        if not line.strip():
            continue
        try:
            lines.append(strict_loads(line))
        except (ValueError, RecursionError) as exc:
            return fail("INPUT.MALFORMED", f"request line {n} is not JSON: {type(exc).__name__}: {exc}", action="Write one JSON object per line.")
    if not lines:
        return fail("INPUT.EMPTY", "the request stream has no lines")
    return Ok(lines)


def read_request_lines(path: str) -> Result[list, ClientError]:
    """Request lines from a file or stdin (``-``): the same parser for both, one JSON object per non-empty line."""
    raw = read_source(path, "request stream", action="Pass a JSONL file, or - for stdin.")
    if isinstance(raw, Err):
        return raw
    return parse_request_lines(raw.value, path)


def request_cap(gate: str, requested) -> Result[int, ClientError]:
    return Ok(requested or (DEFAULT_MAX_REQUEST_BYTES if gate == "plan" else DEFAULT_MAX_REQUEST_BYTES_DEV))


LOG_SERVICE = "judge-jev"
LOG_TARGET = "judge-jev.batch"


def open_run_log() -> Result[Any, ClientError]:
    loaded = decidr_client.load_wheel()
    if isinstance(loaded, dict):
        return Err(decidr_client.wheel_error(loaded["error"]))
    created = decidr_client._logger(loaded.logger, None)
    return Ok(created["value"]) if created["ok"] else Err(decidr_client.wheel_error(created["error"]))


def result_line_events(line: dict, fields: dict) -> list:
    """A result line as three events: the request, Jev's answer (not on a dry run) and the result (the line without its
    request and raw response). ``fields`` goes on every event."""
    ids = {"request_id": line["request_id"], "run_id": line["run_id"], **fields}
    events = [("request", {**ids, "item_id": line["item_id"], "anchor_id": line["anchor_id"], "candidate_id": line["candidate_id"],
                           "repeat": line["repeat"], "request_sha256": line["request_sha256"],
                           "questions_sha256": line["questions_sha256"], "dry_run": line["dry_run"], "request": line["request"]})]
    if not line["dry_run"]:
        events.append(("answer", {**ids, "ok": line["ok"], "model_answered": line["model_answered"], "raw_response": line["raw_response"],
                                  "attempts": line["attempts"], "error": line["error"]}))
    events.append(("result", {**ids, **{k: v for k, v in line.items() if k not in ("request", "raw_response")}}))
    return events


def log_result_line(log, line: dict, fields: dict) -> None:
    import sc_agent
    for action, event_fields in result_line_events(line, fields):
        sc_agent.log(log, {"target": LOG_TARGET, "action": action, "correlation_id": line["run_id"],
                           "fields": redact_sensitive(decidr_client.json_answers(event_fields))})
    sc_agent.flush(log)


def missing_project_error(error: ClientError) -> Optional[ClientError]:
    """Give the upstream project refusal the consumer's actionable CLI recovery."""
    if isinstance(error.data, dict) and error.data.get("id") == "config.missing_project":
        return ClientError("DECIDR.CONFIG", "A live run needs a project: pass --project <name> or set SC_PROJECT=<name>.",
                           action="Pass --project <name> to this command or export SC_PROJECT=<name> and rerun.",
                           data=error.data, attempts=error.attempts)
    return None


def _live_batch_results(lines: list, settings: BatchSettings, log: Any, echo: bool,
                        fields=None, *, repository_root=".", project: Optional[str] = None) -> Result[list, ClientError]:
    """Send validated jobs through sc-agent's batch API and persist each result as it arrives."""
    base = load_question_set(settings.gate)
    if isinstance(base, Err):
        return base
    jobs = []
    for number, request_line in enumerate(lines, start=1):
        built = batch_jobs(request_line, number, settings, base.value.roles)
        if isinstance(built, Err):
            return built
        jobs.extend(built.value)
    result_lines = {}
    project_refusal = []
    import sc_agent
    cancel = sc_agent.Cancel()

    def persist(record):
        if not record["ok"] and (error := missing_project_error(record["error"])) is not None:
            if not project_refusal:
                project_refusal.append(error)
                cancel.cancel()
        if project_refusal:
            return
        position = record["position"]
        job = jobs[position]
        result_line = _batch_result_line(job, settings, record)
        log_result_line(log, result_line, fields or {})
        if echo:
            decidr_client.write_stdout_line(decidr_client.encode_result_line(result_line, redact=redact_sensitive))
        result_lines[position] = result_line

    batch = decidr_client.call_batch_results(
        [job.body for job in jobs],
        model=settings.model, project=project,
        abort_on=frozenset({"auth"}), cancel=cancel, general_log=log, timeout_secs=settings.timeout,
        workers=settings.max_workers, on_result=persist, repository_root=repository_root,
    )
    if project_refusal:
        return Err(project_refusal[0])
    if not batch["ok"]:
        return Err(missing_project_error(batch["error"]) or batch["error"])
    return Ok([result_lines[position] for position in range(len(jobs))])


def judge_batch(lines, settings, fixture, log, echo, fields=None, *, repository_root=".", project: Optional[str] = None):
    """Compose consumer job authoring with the shared stream and durable result pump."""
    if fixture is None and not settings.dry_run:
        return _live_batch_results(lines, settings, log, echo, fields, repository_root=repository_root, project=project)
    base = load_question_set(settings.gate)
    if isinstance(base, Err):
        return base
    results = []
    for number, request in enumerate(lines, start=1):
        built = batch_jobs(request, number, settings, base.value.roles)
        if isinstance(built, Err):
            return built
        for job in built.value:
            result = run_batch_job(job, settings, fixture)
            log_result_line(log, result, fields or {})
            if echo:
                decidr_client.write_stdout_line(decidr_client.encode_result_line(result, redact=redact_sensitive))
            results.append(result)
    return Ok(results)


def run_low_layer(args, lines: list) -> Result[Any, ClientError]:
    """The shared CLI path for `batch` and `bead-batch`: validate, consent, stream, log. Stdout carries only result lines."""
    _checked = decidr_client.batch_settings(args, args.request_prefix,
        check_threshold=check_threshold, request_cap=request_cap)
    if not _checked["ok"]:
        return Err(_checked["error"])
    else:
        settings = _checked["value"]
    base = load_question_set(settings.gate)
    if isinstance(base, Err):
        return base
    try:
        _checked = decidr_client.validate_request_lines(lines, settings, base.value.roles, batch_jobs)
        if not _checked["ok"]:
            return Err(_checked["error"])
        _checked = decidr_client.load_answers_fixture(args.answers_file,
            "'<item>/<candidate>/r<n>', '<item>/<candidate>', '<candidate>'", load_json,
            validate_envelope=answers_envelope_error)
        if not _checked["ok"]:
            return Err(_checked["error"])
        else:
            fixture = _checked["value"]
        _checked = decidr_client.check_fixture_coverage(lines, settings, base.value.roles, batch_jobs, fixture)
        if not _checked["ok"]:
            return Err(_checked["error"])
    except ClientError as exc:
        return Err(exc)
    run_name = args.run_name or stamp()
    try:
        _checked = decidr_client.safe_id(run_name, "--run-name")
        if not _checked["ok"]:
            return Err(_checked["error"])
    except ClientError as exc:
        return Err(exc)
    if not settings.dry_run and fixture is None:
        try:
            _checked = decidr_client.remote_preflight(args.repository_root, "The anchor statements, scopes and item texts in the request stream")
            if not _checked["ok"]:
                return Err(_checked["error"])
        except ClientError as exc:
            return Err(exc)
    log = open_run_log()
    if isinstance(log, Err):
        return log
    import sc_agent
    try:
        pumped = judge_batch(lines, settings, fixture, log.value, echo=True, fields={"run": run_name}, repository_root=args.repository_root, project=args.project)
    except KeyboardInterrupt:
        sc_agent.flush(log.value)
        raise
    sc_agent.flush(log.value)
    if isinstance(pumped, Err):
        return pumped

    return Ok(decidr_client.streamed_result(pumped.value))


def cmd_batch(args) -> Result[Any, ClientError]:
    lines = read_request_lines(args.input)
    if isinstance(lines, Err):
        return lines
    return run_low_layer(args, lines.value)


def add_stream_options(parser) -> None:
    """Options shared by `batch` and `bead-batch`: both run the same low layer."""
    parser.add_argument("--run-name", default="", help="run name carried by every log event; default a UTC timestamp")
    parser.add_argument("--repeat", type=int, default=1, help="identical requests per (item, candidate); default 1")
    parser.add_argument("--request-prefix", default="batch", help="request ids are <prefix>/<item>/<anchor>/<candidate>/r<n>")
    parser.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD, help="confidence threshold of each line's verdict")
    parser.add_argument("--max-workers", type=int, default=BATCH_MAX_WORKERS, help=f"parallel Jev calls, 1 to {BATCH_MAX_WORKERS}")
    parser.add_argument("--max-request-bytes", type=int, default=None, help="refuse any request over this before sending; default the gate's cap")
    parser.add_argument("--model", default=DEFAULT_MODEL)
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--dry-run", action="store_true", help="emit the result lines with the requests only; call nothing")
    parser.add_argument("--answers-file", default="", help="fixture answers keyed '<item>/<candidate>/r<n>', '<item>/<candidate>', '<candidate>' or '*'; no network")
    parser.add_argument("--repository-root", default=".", help=REPO_ROOT_HELP)


# --------------------------------------------------------------------------- #
# quality (REQ-JEV-0101, REQ-JEV-0209): records, each kind's decision tree, one batch request per wave
# --------------------------------------------------------------------------- #
QUALITY_TABLES = {"req": "requirements", "nfr": "requirements", "adr": "decisions"}  # Raptor import index tables
QUALITY_PREFIX = "quality"


class QualityTree(NamedTuple):
    id: str
    sha256: str          # of the file's bytes, CRLF as LF: variations of one tree are compared by digest
    path: str
    override: bool
    start: str
    nodes: dict          # node id -> Wave or Leaf
    kind: Optional[str]  # the tree's record kind, when it names one
    rule_ranks: Optional[dict] = None  # TTL tree: {wave id: [jj:rank of each rule, in list order]}; JSON: rank = position

    def rule_rank(self, node_id: str, position: int) -> int:
        """The rank of the rule at 1-based ``position`` in wave ``node_id``'s rules: the tree's own ``jj:rank`` for a
        TTL tree (unique, not necessarily consecutive), the position for a JSON tree, whose list order is its rank."""
        ranks = (self.rule_ranks or {}).get(node_id)
        return ranks[position - 1] if ranks else position


def _tree_error(path: str, message: str) -> Err[ClientError]:
    return fail("QUALITY.TREE", f"quality tree {path}: {message}",
                action="Fix the tree file; see assets/questions/quality-req.json for the shape.")


def parse_quality_tree(raw: str, path: str, override: bool = False) -> Result[QualityTree, ClientError]:
    """The text of a tree file as a QualityTree: strict JSON, then the QualityTreeModel (every node, question and rule, the
    graph and its cycles). A node is a wave or a leaf ({verdict}). A wave has questions and exactly one of: ``next``, an
    ordered list of {when: {question id: choice}, goto: node} (every pair must match; the first matching rule wins), or
    ``verdict_rules``, an ordered list of {any: {question id: choice}, all: {question id: choice}, verdict} (a rule matches
    when any ``any`` question got its listed choice and every ``all`` question got its listed choice; an absent ``any`` or
    ``all`` holds; the first matching rule gives the verdict and the walk ends at that wave). A listed choice may be a list:
    any of its choices matches.

    A wave with ``per: statement`` is sent once per statement of the record: ``statements`` names the record field
    (dotted path) holding the statements and ``modals``, if given, the statement modals judged. Its rules match when
    any one statement's answers match them."""
    data = decode_json(raw, path, f"quality tree {path}")
    if isinstance(data, Err):
        return data
    parsed = validate_model(QualityTreeModel, data.value)
    if isinstance(parsed, Err):
        return _tree_error(path, parsed.error.text)
    tree = parsed.value
    return Ok(QualityTree(tree.id, content_sha256(raw), path, override, tree.start, tree.nodes, tree.kind))


def parse_quality_tree_ttl(raw: str, path: str, override: bool = False) -> Result[QualityTree, ClientError]:
    """A tree file in Turtle: loaded and SHACL-validated by jev_graph (its errors as they are), compiled to the quality JSON,
    then parsed as a JSON tree. The digest is that of the file's bytes."""
    import jev_graph

    loaded = jev_graph.load_tree(path)
    if isinstance(loaded, Err):
        return loaded
    checked = jev_graph.validate_tree(loaded.value)
    if isinstance(checked, Err):
        return checked
    parsed = parse_quality_tree(json.dumps(jev_graph.tree_to_quality_json(loaded.value)), path, override)
    if isinstance(parsed, Err):
        return parsed
    return Ok(parsed.value._replace(sha256=content_sha256(raw), rule_ranks=jev_graph.rule_ranks(loaded.value)))


def parse_quality_tree_file(raw: str, path: str, override: bool = False) -> Result[QualityTree, ClientError]:
    """``parse_quality_tree`` for a .json tree, ``parse_quality_tree_ttl`` for a .ttl tree (by the path's extension)."""
    if path.lower().endswith(".ttl"):
        return parse_quality_tree_ttl(raw, path, override)
    return parse_quality_tree(raw, path, override)


def load_quality_tree(kind: str, override_path: str = "") -> Result[QualityTree, ClientError]:
    """The record kind's shipped tree, or the --questions override (.json or .ttl; see parse_quality_tree)."""
    path = override_path or str(QUESTIONS_DIR / f"quality-{kind}.json")
    raw = read_source(path, "quality tree", action="Pass the path of an existing tree file.")
    if isinstance(raw, Err):
        return raw
    return parse_quality_tree_file(raw.value, path, bool(override_path))


def _got(choices: dict, qid: str, wanted) -> bool:
    return choices.get(qid) in wanted if isinstance(wanted, list) else choices.get(qid) == wanted


def branch_matches(rule: NextRule, choices: dict) -> bool:
    return all(_got(choices, q, c) for q, c in rule.when.items())


def verdict_matches(rule: VerdictRule, choices: dict) -> bool:
    anyof, allof = rule.any_, rule.all_
    return (not anyof or any(_got(choices, q, c) for q, c in anyof.items())) and all(_got(choices, q, c) for q, c in allof.items())


def select_rule(rules: list, matches, per_choices: list):
    """The first rule that matches the choices of any one request of the wave (one, or one per statement), with the
    indexes (into ``per_choices``) of the requests it matched; (None, []) when none does."""
    for rule in rules:
        hit = [i for i, choices in enumerate(per_choices) if matches(rule, choices)]
        if hit:
            return rule, hit
    return None, []


def wave_reason(node: Wave, answers: dict) -> list:
    """The wave's reason: every question in tree order with its id, text, Jev's choice, the chosen option's criterion
    (which carries its fix hint) and confidence."""
    out = []
    for qid, question in node.questions.items():
        choice, confidence = answer_choice(answers[qid])
        out.append({"id": qid, "text": question.instructions, "choice": choice,
                    "criterion": question.criteria.get(choice, ""), "confidence": confidence})
    return out


def mark_routing(node: Wave, reason: list) -> list:
    """The result's reason entries with ``routing: true`` on each routing-only question (REQ-JEV-0226)."""
    routing = set(node.routing or ())
    return [{**entry, ROUTING_KEY: True} if entry.get("id") in routing else entry for entry in reason]


def reveal(node: Wave, answers: dict, reason: list) -> list:
    """``reason`` as the command's result reports it: each entry plus what Jev's answer holds and the logged reason
    leaves out, the probability of every option (``probabilities``) and the strongest option Jev did not choose
    (``runner_up``: its name, its probability and its criterion, which carries its fix hint; None when no other option has
    any probability). A low confidence is Jev torn between its choice and the runner-up. An answer without option
    probabilities (a noul answer) is reported as it is. The logged events are unchanged: the answer event already holds
    the probabilities."""
    out = []
    for entry in reason:
        answer = answers.get(entry["id"])
        probabilities = getattr(answer, "probabilities", None)
        if probabilities is None:
            out.append(dict(entry))
            continue
        others = sorted(((p, option) for option, p in probabilities.items() if option != entry["choice"]),
                        key=lambda pair: (-pair[0], pair[1]))
        runner_up = None
        if others and others[0][0] > 0:
            runner_up = {"choice": others[0][1], "probability": others[0][0],
                         "criterion": node.questions[entry["id"]].criteria.get(others[0][1], "")}
        out.append({**entry, "probabilities": dict(probabilities), "runner_up": runner_up})
    return mark_routing(node, out)


def record_statements(record: dict, node: Wave) -> Result[list, ClientError]:
    """A per-statement wave's statements: the list at the node's ``statements`` field path in the record, each a string or
    an object with text (and modal), kept when its modal is one of the node's ``modals`` (all when absent). Index is the
    statement's 1-based position in that field."""
    value, field = record, node.statements
    for part in field.split("."):
        value = value.get(part) if isinstance(value, dict) else None
    where = f"{record.get('id')} field {field}"
    if not isinstance(value, list):
        return fail("RECORD.STATEMENTS", f"{where} is not a list of statements",
                    action="Fix the tree's statements field path, or the record.")
    out = []
    for i, item in enumerate(value, 1):
        text, modal = (item, None) if isinstance(item, str) else (item.get("text"), item.get("modal")) if isinstance(item, dict) else (None, None)
        if not isinstance(text, str) or not text.strip():
            return fail("RECORD.STATEMENTS", f"{where} item {i} has no statement text", action="Fix the record, rebuild the index, then rerun.")
        if node.modals is None or modal in node.modals:
            out.append({"index": i, "modal": modal, "text": text})
    if not out:
        return fail("RECORD.STATEMENTS", f"{where} has no statement with modal {node.modals}",
                    action="Add the record's MUST or MUST NOT statements, rebuild the index, then rerun.")
    return Ok(out)


def parse_index(data, index_path: str) -> Result[RaptorIndex, ClientError]:
    parsed = validate_model(RaptorIndex, data)
    if isinstance(parsed, Err):
        return fail("INPUT.MALFORMED", f"{index_path} is not a Raptor import index: {parsed.error.text}",
                    action="Pass the JSON written by Raptor's scripts/extract.py --output.")
    return parsed


def index_repository(index_path: str) -> Optional[str]:
    """The Raptor repository URN of an import index (``metadata.repository``), or None when it has none or is unreadable."""
    loaded = load_json(index_path, "Raptor import index")
    parsed = parse_index(loaded.value, index_path) if isinstance(loaded, Ok) else None
    repository = (parsed.value.metadata or {}).get("repository") if isinstance(parsed, Ok) else None
    return repository if isinstance(repository, str) and repository else None


def index_record_iri(index_path: str, record_id: str) -> str:
    """The Raptor record IRI ``<repository URN>#<record id>`` that definitions attach to (as ``jev_runs.record_iri``)."""
    return jev_runs.record_iri({"repository": index_repository(index_path), "record_id": record_id})


def _graph_module() -> Result[Any, ClientError]:
    """``jev_graph`` (imported lazily: it needs pyoxigraph, and pyshacl to validate)."""
    try:
        import jev_graph
    except ImportError as exc:
        return fail("DEPENDENCY.MISSING", f"reading definitions needs pyoxigraph and pyshacl and they did not import: {exc}",
                    action="Run with `uv run --script jev_judge.py ...` (its inline metadata pins them), or "
                           "python3 -m pip install 'pyoxigraph>=0.5,<0.6' 'pyshacl>=0.30,<1'.")
    return Ok(jev_graph)


def load_definitions_file(path) -> Result[tuple, ClientError]:
    """One definitions file: size, UTF-8 and Turtle (``jev_graph.load_definitions``), the closed SHACL shapes, then the pydantic
    body of every definition and attachment. ``Ok((rows, warnings, attachments))``:
    forward references remain unresolved until the complete set of files is loaded.
    Every refusal is typed and names the file, the node and the rule."""
    module = _graph_module()
    if isinstance(module, Err):
        return module
    graph = module.value
    loaded = graph.load_definitions(path)
    if isinstance(loaded, Err):
        return loaded
    checked = graph.validate_definitions(loaded.value)
    if isinstance(checked, Err):
        return checked
    rows = graph.definition_rows(loaded.value)
    for row in rows:
        body = validate_model(DefinitionBody, {"term": row["term"], "text": row["text"], "source": row["source"],
                                               "attachments": row["attachments"]})
        if isinstance(body, Err):
            return fail("DEFINITIONS.INVALID", f"definitions file {path}: definition {row['iri']}: {body.error.text}",
                        action="Fix the definition; see docs/cli.md (Definitions) for the fields and their limits.")
    attachments = graph.attachment_rows(loaded.value)
    for row in attachments:
        body = validate_model(AttachmentBody, {"record": row["record"], "location": row["location"]})
        if isinstance(body, Err):
            return fail("DEFINITIONS.INVALID", f"definitions file {path}: attachment {row['id']}: {body.error.text}",
                        action="Fix the attachment's jj:record or jj:location; see references/definitions.md.")
    return Ok((rows, checked.value, attachments))


def load_definition_set(paths: list) -> Result[Any, ClientError]:
    """Every file in ``paths`` loaded and validated; a ``jev_definitions.DefinitionSet`` of all their definitions. The first
    bad file is the error. The definitions are data of their own: they are never loaded into a tree's graph."""
    loaded = []
    attachments = []
    for path in paths:
        got = load_definitions_file(path)
        if isinstance(got, Err):
            return got
        loaded.append((str(path), got.value[0]))
        attachments.append((str(path), got.value[2]))
    built, problem = jev_definitions.build_set(loaded, attachments)
    if problem is not None:
        return fail(problem.code, problem.message, action=problem.action)
    return Ok(built)


def definitions_for_args(args) -> Result[Any, ClientError]:
    """The definitions a command uses: the files named by ``--definitions`` (repeatable), else every definitions file in
    ``<--repository-root>/.sc/judge-jev/``. ``Ok(None)`` when there are none: the requests are then exactly as before."""
    paths = list(getattr(args, "definitions", None) or []) or jev_definitions.discover(getattr(args, "repository_root", "."))
    return load_definition_set(paths) if paths else Ok(None)


def quality_record(index_path: str, kind: str, record_id: str) -> Result[dict, ClientError]:
    """One record from a Raptor import index (scripts/extract.py output). A record with import diagnostics is refused."""
    loaded = load_json(index_path, "Raptor import index")
    if isinstance(loaded, Err):
        return loaded
    parsed = parse_index(loaded.value, index_path)
    if isinstance(parsed, Err):
        return parsed
    index = parsed.value
    table = getattr(index, QUALITY_TABLES[kind])
    if table is None:
        return fail("INPUT.MALFORMED", f"{index_path} is not a Raptor import index (needs {QUALITY_TABLES[kind]})",
                    action="Pass the JSON written by Raptor's scripts/extract.py --output.")
    found = [i for i in index.diagnostics.issues if i.get("id") == record_id]
    if found:
        error = ClientError("RECORD.DIAGNOSTICS", f"{record_id} has {len(found)} Raptor import diagnostic(s); only records imported without diagnostics are judged",
                           action="Fix each diagnostic (its remedy says how), rebuild the index, then rerun.")
        error.data = {"record_id": record_id, "diagnostics": found}
        return Err(error)
    record = next((r for r in table if r.get("id") == record_id), None)
    if record is None:
        return fail("RECORD.NOT_FOUND", f"{record_id} is not in the {QUALITY_TABLES[kind]} of {index_path}",
                    action="Check the id and the --req/--adr/--nfr flag, and that the index is current.")
    return Ok(record)


def wave_line(record: dict, node_id: str, node: Wave, statement=None, definitions=(), location=None) -> dict:
    """One wave request as one batch request line, no anchor. The item is the record (as Raptor's JSON); for one
    statement of a per-statement wave, item ``<record id>.s<index>`` whose text is {statement, record} as JSON.
    ``definitions`` (``jev_definitions.Definition`` objects) go into the state as ``[{term, text}]`` and ``location`` as
    ``location``; both are left out of the line, and so out of the request, when empty (REQ-JEV-0212)."""
    if statement is None:
        item = {"id": record["id"], "title": record.get("title") or "", "text": json.dumps(record, indent=2, ensure_ascii=False)}
    else:
        item = {"id": f"{record['id']}.s{statement['index']}", "title": record.get("title") or "",
                "text": json.dumps({"statement": statement, "record": record}, indent=2, ensure_ascii=False)}
    line = {"item": item}
    if location is not None:
        line["location"] = location
    if definitions:
        line["definitions"] = jev_definitions.state_entries(list(definitions))
    line["questions"] = [{"candidate_id": node_id, "questions": {qid: q.model_dump() for qid, q in node.questions.items()}}]
    return line


def wave_lines(record: dict, node_id: str, node: Wave, definitions=(), location=None, matched=None) -> Result[tuple, ClientError]:
    """The wave's request lines and their statements: one line (statements [None]), or one per statement; an
    ``only_matched`` wave keeps the statements (1-based indexes in ``matched``) the rule that led to it matched."""
    if node.per != "statement":
        return Ok(([wave_line(record, node_id, node, None, definitions, location)], [None]))
    statements = record_statements(record, node)
    if isinstance(statements, Err):
        return statements
    kept = [s for s in statements.value if not node.only_matched or matched is None or s["index"] in matched]
    return Ok(([wave_line(record, node_id, node, s, definitions, location) for s in kept], kept))


def quality_settings(dry_run: bool) -> BatchSettings:
    return BatchSettings("plan", DEFAULT_MODEL, 1, QUALITY_PREFIX, DEFAULT_THRESHOLD, 30.0, 1, DEFAULT_MAX_REQUEST_BYTES, dry_run)


def _with_refs(failed: Err, refs: dict) -> Err:
    """Every error after a tree loads names the record and the tree."""
    if failed.error.data is None:
        failed.error.data = {}
    failed.error.data.update(refs)
    return failed


def quality_fields(tree: QualityTree, record_id: str, kind: str, definitions=(), record_iri: str = "") -> dict:
    """The fields every log event of a record's walk carries; with definitions, each one's IRI, term and digest (REQ-JEV-0212);
    with ``record_iri``, the record's Raptor IRI (``jev_runs.record_iri``), which the rebuilt run triples use."""
    fields = {"tree_id": tree.id, "tree_sha256": tree.sha256, "record_id": record_id, "record_kind": kind}
    if record_iri:
        fields["record_iri"] = record_iri
    if definitions:
        fields["definitions"] = jev_definitions.log_entries(list(definitions))
    return fields


def _prepare_record(args, kind: str, record_id: str, trees: dict, settings: BatchSettings, definitions=None,
                    location=None, extra_fields=None) -> Result[tuple, ClientError]:
    """Load (once per kind) the tree, the record and its wave-1 jobs, one per statement for a per-statement wave (the size
    check). Every wave's statements, request sizes and log events are checked here, before any call, with the record's
    definitions in every request and log event (``definitions``: a DefinitionSet or None; ``location``: the location
    under evaluation, None for ``quality``).
    Ok((tree, record, refs, [(statement or None, job)], carried definitions))."""
    if kind not in trees:
        trees[kind] = load_quality_tree(kind, args.questions)
    tree = trees[kind]
    if isinstance(tree, Err):
        return tree
    tree = tree.value
    root = judge_jev_paths.working_root(pathlib.Path(getattr(args, "repository_root", ".") or "."))
    refs = {"record": {"id": record_id, "kind": kind, "source": {"raptor_index": judge_jev_paths.portable_path(args.index, root)}},
            "tree": {"id": tree.id, "sha256": tree.sha256, "source": "override" if tree.override else "shipped",
                     "path": judge_jev_paths.portable_path(tree.path, root)}}
    if tree.kind is not None and tree.kind != kind:
        return _with_refs(_tree_error(tree.path, f"is a {tree.kind!r} tree; {record_id} is a {kind!r} record"), refs)
    record = quality_record(args.index, kind, record_id)
    if isinstance(record, Err):
        return _with_refs(record, refs)
    carried = definitions.for_request(index_record_iri(args.index, record_id), location) if definitions is not None else []
    if carried:
        refs["definitions"] = jev_definitions.log_entries(carried)
    if location is not None:
        refs["location"] = location
    fields = {**quality_fields(tree, record_id, kind, carried, index_record_iri(args.index, record_id)), **(extra_fields or {})}
    start_jobs = None
    for node_id, node in tree.nodes.items():  # the start wave first (its jobs are returned), then every later wave
        if isinstance(node, Leaf):
            continue
        lines = wave_lines(record.value, node_id, node, carried, location)
        if isinstance(lines, Err):
            return _with_refs(lines, refs)
        wave_jobs = []
        for line, statement in zip(*lines.value):
            first = batch_jobs(line, 1, settings, {})  # the size check: JEV.CONTEXT_EXCEEDED
            if isinstance(first, Err):
                return _with_refs(first, refs)
            wave_jobs.append((statement, first.value[0]))

        if node_id == tree.start:
            start_jobs = wave_jobs

    return Ok((tree, record.value, refs, start_jobs, carried))


def dry_run_wave(tree: QualityTree, jobs: list, settings: BatchSettings) -> dict:
    """The composed start-wave request(s) of a dry run, with their sizes (one per statement for a per-statement wave)."""
    if tree.nodes[tree.start].per == "statement":
        wave = {"node": tree.start, "per": "statement",
                "requests": [{"statement": s, "request": job.body, "request_bytes": len(json.dumps(job.body).encode("utf-8"))} for s, job in jobs]}
    else:
        (_s, job), = jobs
        wave = {"node": tree.start, "request": job.body, "request_bytes": len(json.dumps(job.body).encode("utf-8"))}
    return {**wave, "max_request_bytes": settings.max_request_bytes}


def trusted_install_error(args) -> Optional[ClientError]:
    """Refuse a script that is not the locked copy whenever this scope contains an install."""
    start = pathlib.Path(getattr(args, "repository_root", ".") or ".")
    if judge_jev_paths.find_installs(start) is None:
        return None
    trusted, why = judge_jev_paths.trusted_script(pathlib.Path(__file__), start)
    if trusted:
        return None
    return ClientError("VALIDATION.PATH", f"this judge-jev script is not trusted: {why}",
                       action="Run the jev_judge.py copy named in the nearest install-lock.json, or rerun the installer.")


def cmd_quality(args) -> Result[Any, ClientError]:
    """Every record named by a repeated --req/--adr/--nfr (REQs, then ADRs, then NFRs, each in the order given), under one
    run name and one run log. Every record is
    loaded and size-checked before the first call; a wave without an answer stops the run with the results so far."""
    wanted = [(kind, rid) for kind in ("req", "adr", "nfr") for rid in (getattr(args, kind) or [])]
    if not wanted or any(not rid for _, rid in wanted):
        return fail("VALIDATION.INPUT", "a record id is missing or empty: pass one or more non-empty --req, --adr or --nfr ids")
    path_error = trusted_install_error(args)
    if path_error is not None:
        return Err(path_error)
    settings = quality_settings(args.dry_run)
    loaded_definitions = definitions_for_args(args)
    if isinstance(loaded_definitions, Err):
        return loaded_definitions
    trees, prepared = {}, []
    for kind, rid in wanted:
        got = _prepare_record(args, kind, rid, trees, settings, loaded_definitions.value)
        if isinstance(got, Err):
            return got
        prepared.append(got.value)
    if settings.dry_run:
        results = [{**refs, "wave": dry_run_wave(tree, jobs, settings)} for tree, _record, refs, jobs, _carried in prepared]
        return Ok({"success": True, "error": None, "data": {"dry_run": True, "results": results}})
    run_refs = prepared[0][2] if len(prepared) == 1 else {"records": [refs for _t, _r, refs, _j, _c in prepared]}
    try:
        _checked = decidr_client.load_answers_fixture(args.answers_file,
            "'<record>/<node>/r1', '<record>/<node>', '<node>'", load_json,
            validate_envelope=answers_envelope_error)
        if not _checked["ok"]:
            return _with_refs(Err(_checked["error"]), run_refs)
        else:
            fixture = _checked["value"]
    except ClientError as exc:
        return _with_refs(Err(exc), run_refs)
    run_name = args.run_name or stamp()
    try:
        _checked = decidr_client.safe_id(run_name, "--run-name")
        if not _checked["ok"]:
            return _with_refs(Err(_checked["error"]), run_refs)
    except ClientError as exc:
        return _with_refs(Err(exc), run_refs)
    if fixture is None:
        try:
            _checked = decidr_client.remote_preflight(args.repository_root, "The record text")
            if not _checked["ok"]:
                return _with_refs(Err(_checked["error"]), run_refs)
        except ClientError as exc:
            return _with_refs(Err(exc), run_refs)
    log = open_run_log()
    if isinstance(log, Err):
        return _with_refs(log, run_refs)
    import sc_agent
    results, failed = [], None
    for tree, record, refs, _job, carried in prepared:
        try:
            walked = walk_tree(tree, record, settings, fixture, log.value,
                               { "run": run_name, **quality_fields(tree, record["id"], refs["record"]["kind"], carried,
                                             index_record_iri(args.index, record["id"]))}, carried, repository_root=args.repository_root, project=args.project)
        except KeyboardInterrupt:
            sc_agent.flush(log.value)
            raise
        if isinstance(walked, Err):
            failed = _with_refs(walked, {**refs, "results": results})
            break
        verdict, path, waves = walked.value
        results.append({**refs, "verdict": verdict, "path": path, "waves": waves})
    sc_agent.flush(log.value)
    if failed is not None:
        return failed

    return Ok({"success": True, "error": None, "data": {
        "dry_run": False, "results": results, "log": {"run": run_name}}})


def answering_models(results: list) -> list:
    """The Jev model versions that answered a wave's requests (``jev-latest`` resolves to one), sorted; empty for answers
    read from an answers file."""
    return sorted({r.get("model_answered") for r in results if r.get("model_answered")})


def wave_log_events(fields: dict, node_id: str, node: Wave, statements: list, results: list, per_choices: list,
                    matched: list, nxt, verdict, rank=None) -> tuple:
    """The events a wave logs, as (action, fields, correlation_id), and the wave's entry of the command's result.
    A per-statement wave logs one statement event per statement (its request is the request event with the same
    request_id), then a compact wave event: a single event holding every statement exceeds the logger's event size limit."""
    rank_field = {} if rank is None else {"rule_rank": rank}  # the 1-based rank of the rule that fired (jj:rank in the tree)
    if node.per == "statement":
        reason, events = [], []
        for s, r, c in zip(statements, results, per_choices):
            plain = wave_reason(node, r["answers"])
            reason.append({"statement": s, "answers": reveal(node, r["answers"], plain)})
            events.append(("statement", {**fields, "node": node_id, "statement": s, "request_id": r["request_id"],
                                         "answers": r["answers"], "choices": c, "reason": plain}, r["run_id"]))
        matched_statements = [statements[i]["index"] for i in matched]
        request_ids = [r["request_id"] for r in results]
        events.append(("wave", {**fields, "node": node_id, "per": "statement", "request_ids": request_ids,
                                "matched_statements": matched_statements, "next": nxt, "verdict": verdict, **rank_field}, None))
        wave = {"node": node_id, "per": "statement", "request_ids": request_ids, "reason": reason,
                "matched_statements": matched_statements, "next": nxt, "verdict": verdict, "models": answering_models(results)}
        return events, wave
    result, choices = results[0], per_choices[0]
    reason = wave_reason(node, result["answers"])
    events = [("wave", {**fields, "node": node_id, "request_id": result["request_id"], "request": result["request"],
                        "answers": result["answers"], "choices": choices, "reason": reason, "next": nxt,
                        "verdict": verdict, **rank_field}, result["run_id"])]
    return events, {"node": node_id, "request_id": result["request_id"], "reason": reveal(node, result["answers"], reason),
                    "next": nxt, "verdict": verdict, "models": answering_models([result])}


def _position(rules: list, rule) -> int:
    """The 1-based position of ``rule`` in ``rules``, by identity: two rules with equal bodies are still two rules."""
    return next(i for i, r in enumerate(rules, 1) if r is rule)


def walk_tree(tree: QualityTree, record: dict, settings: BatchSettings, fixture, log: Any,
              fields: dict, definitions=(), location=None, *, repository_root=".", project: Optional[str] = None) -> Result[tuple, ClientError]:
    """Send one wave per node from the start until a leaf or a wave with verdict_rules; answers pick each next node.
    Every wave reports its reason (each question with Jev's choice and confidence) and is logged with its composed
    request, answers and selected branch or verdict; the verdict is logged with the path."""
    import sc_agent
    node_id, path, waves = tree.start, [], []
    verdict, decided_rank, carried_match = None, None, None
    while verdict is None:
        node = tree.nodes[node_id]
        if isinstance(node, Leaf):
            path.append(node_id)
            verdict = node.verdict
            break
        if node_id in path:
            return _tree_error(tree.path, f"the answers lead back to {node_id}: the tree has a cycle")
        path.append(node_id)
        lines = wave_lines(record, node_id, node, definitions, location, carried_match)
        if isinstance(lines, Err):
            return lines
        lines, statements = lines.value
        base = load_question_set(settings.gate)
        if isinstance(base, Err):
            return base
        try:
            _checked = decidr_client.check_fixture_coverage(lines, settings, base.value.roles, batch_jobs, fixture)
            if not _checked["ok"]:
                return Err(_checked["error"])
        except ClientError as exc:
            return Err(exc)
        pumped = judge_batch(lines, settings, fixture, log, echo=False, fields={**fields, "node": node_id}, repository_root=repository_root, project=project)
        if isinstance(pumped, Err):
            return pumped
        for result, statement in zip(pumped.value, statements):
            if not result["ok"]:
                which = "" if statement is None else f" statement {statement['index']} ({statement['text']!r})"
                error = ClientError(result["error"]["code"], f"wave {node_id}{which} got no answer: {result['error']['message']}",
                                   retryable=result["error"]["recoverable"], action=result["error"].get("suggested_action"))
                error.data = {"path": path, "waves": waves, **({} if statement is None else {"statement": statement})}
                return Err(error)
        per_choices = [{qid: answer_choice(ans)[0] for qid, ans in r["answers"].items()} for r in pumped.value]
        nxt, matched = None, []
        if node.next is not None:
            rule, matched = select_rule(node.next, branch_matches, per_choices)
            if rule is None:
                return _tree_error(tree.path, f"no branch of wave {node_id} matches the answers {per_choices}")
            nxt, rank = rule.goto, tree.rule_rank(node_id, _position(node.next, rule))
        else:
            rule, matched = select_rule(node.verdict_rules, verdict_matches, per_choices)
            if rule is None:
                return _tree_error(tree.path, f"no verdict rule of wave {node_id} matches the answers {per_choices}")
            verdict, rank = rule.verdict, tree.rule_rank(node_id, _position(node.verdict_rules, rule))
            decided_rank = rank
        events, wave = wave_log_events(fields, node_id, node, statements, pumped.value, per_choices, matched, nxt, verdict, rank)
        for action, event_fields, correlation_id in events:
            sc_agent.log(log, {"target": LOG_TARGET, "action": action, "correlation_id": correlation_id, "fields": redact_sensitive(decidr_client.json_answers(event_fields))})

        waves.append(wave)
        carried_match = {statements[i]["index"] for i in matched} if node.per == "statement" else None
        node_id = nxt
    sc_agent.log(log, {"target": LOG_TARGET, "action": "verdict", "correlation_id": None, "fields": redact_sensitive(decidr_client.json_answers({**fields, "verdict": verdict, "path": path,
                                   **({} if decided_rank is None else {"rule_rank": decided_rank})}))})

    sc_agent.flush(log)

    return Ok((verdict, path, waves))


# --------------------------------------------------------------------------- #
# validate (REQ-JEV-0210): the models and checks the other commands apply before their first Jev request, nothing else
# --------------------------------------------------------------------------- #
VALIDATE_KINDS = (("tree", "quality tree"), ("questions", "question set"), ("answers", "answers file"), ("index", "Raptor import index"),
                  ("requests", "request stream"))


def validate_input(kind: str, raw: str, path: str, args) -> Result[None, ClientError]:
    """``raw`` (the text of an input of ``kind``) accepted or refused exactly as the command that reads it would."""
    what = dict(VALIDATE_KINDS)[kind]
    if kind == "tree":
        parsed = parse_quality_tree_file(raw, path)
        return Ok(None) if isinstance(parsed, Ok) else parsed
    if kind == "requests":
        lines = parse_request_lines(raw, path)
        if isinstance(lines, Err):
            return lines
        cap = request_cap(args.gate, args.max_request_bytes)
        if isinstance(cap, Err):
            return cap
        settings = BatchSettings(args.gate, DEFAULT_MODEL, 1, "batch", DEFAULT_THRESHOLD, 30.0, 1, cap.value, True)
        base = load_question_set(settings.gate)
        if isinstance(base, Err):
            return base
        try:
            _checked = decidr_client.validate_request_lines(lines.value, settings, base.value.roles, batch_jobs)
            if not _checked["ok"]:
                return Err(_checked["error"])
        except ClientError as exc:
            return Err(exc)
        return Ok(None)
    data = decode_json(raw, path, what)
    if isinstance(data, Err):
        return data
    if kind == "questions":
        parsed = parse_question_set(data.value, f"question set {path}")
    elif kind == "index":
        parsed = parse_index(data.value, path)
    else:
        enveloped = answers_envelope_error(data.value, f"answers file {path}")
        return Err(enveloped) if enveloped is not None else Ok(None)
    return Ok(None) if isinstance(parsed, Ok) else parsed


def cmd_validate(args) -> Result[Any, ClientError]:
    """Exactly one input file (``-`` is stdin) checked with its model; never calls Jev, reads no key, writes no log."""
    kind, path = next((k, getattr(args, k)) for k, _what in VALIDATE_KINDS if getattr(args, k) is not None)
    raw = read_source(path, dict(VALIDATE_KINDS)[kind])
    if isinstance(raw, Err):
        return raw
    checked = validate_input(kind, raw.value, path, args)
    if isinstance(checked, Err):
        return checked
    return Ok({"success": True, "error": None, "data": {"kind": kind, "path": path, "sha256": content_sha256(raw.value)}})


# --------------------------------------------------------------------------- #
# compare-definition (REQ-JEV-0213, ADR-JEV-0008): keep definitions only when, together, they change an answer
# --------------------------------------------------------------------------- #
COMPARE_ARMS = ("without", "with")
COMPARE_FIXTURE_KEYS = "'with/<record>/<node>', 'without/<record>/<node>', or unprefixed '<record>/<node>', '<node>', '*' for both arms"


def arm_fixture(fixture, arm: str):
    """The answers fixture one arm reads: keys prefixed ``<arm>/`` are that arm's alone and win; unprefixed keys serve both
    arms (so a fixture of only unprefixed keys gives identical answers, hence not material). ``None`` stays ``None``."""
    if fixture is None:
        return None
    own = {k[len(arm) + 1:]: v for k, v in fixture.items() if k.startswith(arm + "/")}
    shared = {k: v for k, v in fixture.items() if not any(k.startswith(a + "/") for a in COMPARE_ARMS)}
    return {**shared, **own}


def answer_table(waves: list) -> dict:
    """``{(node, statement index or None, question id): (choice, confidence)}`` of a walk's waves."""
    table = {}
    for wave in waves:
        if wave.get("per") == "statement":
            for item in wave["reason"]:
                for a in item["answers"]:
                    table[(wave["node"], item["statement"]["index"], a["id"])] = (a["choice"], a["confidence"])
        else:
            for a in wave["reason"]:
                table[(wave["node"], None, a["id"])] = (a["choice"], a["confidence"])
    return table


def compare_answers(without: dict, with_: dict, threshold: float) -> list:
    """One entry per answer either arm gave, in the order the arms asked them: each side's choice and confidence (None when that
    arm never asked the question, because its answers led down another branch), whether the choice changed (an answer only one
    arm has counts as changed), the confidence change (with minus without, rounded to 9 places), whether the confidence
    crossed ``threshold`` (one side at or above it, the other below) and whether the answer is material: its choice changed
    or its confidence crossed the threshold. A move on the same side of the threshold (0.90 to 0.95) is not material."""
    out = []
    for key in list(without) + [k for k in with_ if k not in without]:
        a, b = without.get(key), with_.get(key)
        changed = a is None or b is None or a[0] != b[0]
        delta = None if a is None or b is None else round(b[1] - a[1], 9)
        crossed = a is not None and b is not None and (a[1] >= threshold) != (b[1] >= threshold)
        out.append({"node": key[0], "statement": key[1], "question": key[2],
                    "without": None if a is None else {"choice": a[0], "confidence": a[1]},
                    "with": None if b is None else {"choice": b[0], "confidence": b[1]},
                    "choice_changed": changed, "confidence_change": delta, "crosses_threshold": crossed,
                    "material": changed or crossed})
    return out


def compare_event_fields(record_id: str, definitions: list, location, threshold: float, answers: list, runs: dict) -> dict:
    """The fields of the ``compare`` log event: the summary, not the answers (each arm's own events hold those)."""
    fields = {"record_id": record_id, "definitions": [d.reference() for d in definitions], "threshold": threshold,
              "material": any(a["material"] for a in answers), "answers_compared": len(answers),
              "answers_material": sum(1 for a in answers if a["material"]),
              "max_confidence_change": max([abs(a["confidence_change"]) for a in answers if a["confidence_change"] is not None] or [0.0]),
              "runs": runs}
    if location is not None:
        fields["location"] = location
    return fields


def cmd_compare_definition(args) -> Result[Any, ClientError]:
    """Run the requests one or more candidate definitions reach without them and with them, and report each answer's choice and
    confidence on both sides. The candidates are named by ``--definition`` (IRIs, repeatable; from ``--definitions`` or the
    repository's files) and are compared together: the ``without`` arm drops all of them, the ``with`` arm keeps all of them,
    and each must be attached to the record (and to ``--location`` when given). The record's other definitions are in both
    arms. Each arm walks the record's tree and is logged under its own run name ``<run>.without`` and ``<run>.with``; the
    summary is a ``compare`` event under ``<run>``. The candidates are material when an answer's choice flips or its
    confidence crosses ``--threshold`` (REQ-JEV-0213); the threshold applied is in the output and the log."""
    path_error = trusted_install_error(args)
    if path_error is not None:
        return Err(path_error)
    threshold = check_threshold(args.threshold)
    if isinstance(threshold, Err):
        return threshold
    threshold = threshold.value
    wanted = [(kind, rid) for kind in ("req", "adr", "nfr") for rid in (getattr(args, kind) or [])]
    if len(wanted) != 1 or not wanted[0][1]:
        return fail("VALIDATION.INPUT", "pass exactly one non-empty --req, --adr or --nfr id to compare definitions on")
    kind, rid = wanted[0]
    location = None
    if args.location is not None:
        parsed = validate_model(LocationBody, args.location)
        if isinstance(parsed, Err):
            return fail("VALIDATION.INPUT", f"--location: {parsed.error.text}", action="Pass the location as path, path#Heading or path::Symbol, relative to the repository.")
        location = parsed.value.root
    loaded = definitions_for_args(args)
    if isinstance(loaded, Err):
        return loaded
    candidates = []
    for iri in dict.fromkeys(args.definition):
        found = loaded.value.by_iri(iri) if loaded.value is not None else None
        if found is None:
            return fail("DEFINITIONS.NOT_FOUND", f"{iri!r} is not a definition of "
                        + (", ".join(loaded.value.files) if loaded.value is not None else "any definitions file (there is none)"),
                        action="Pass --definition <the definition's IRI> and --definitions <file> (or add a definitions file under .sc/judge-jev/).")
        candidates.append(found)
    drop = {c.iri for c in candidates}
    with_set = loaded.value
    without_set = jev_definitions.DefinitionSet(tuple(d for d in with_set.definitions if d.iri not in drop), with_set.files)
    settings = quality_settings(args.dry_run)
    trees, prepared = {}, {}
    for arm, arm_set in (("with", with_set), ("without", without_set)):
        got = _prepare_record(args, kind, rid, trees, settings, arm_set, location, {"arm": arm})
        if isinstance(got, Err):
            return got
        prepared[arm] = got.value
    carried = {d.iri for d in prepared["with"][4]}
    missing = [c.iri for c in candidates if c.iri not in carried]
    if missing:
        where = f" at location {location!r}" if location is not None else " (record only: pass --location for a definition attached to a record and a location)"
        return _with_refs(fail("DEFINITIONS.NOT_ATTACHED", f"definition(s) {', '.join(missing)} not attached to {rid}{where}; "
                               "a comparison runs only the requests the definitions would reach",
                               action="Attach each definition to the record (jj:attachedTo), or name the location it is attached to."),
                          prepared["with"][2])
    head = {"record": prepared["with"][2]["record"], "tree": prepared["with"][2]["tree"],
            "definitions": [{**c.reference(), "source": c.source} for c in candidates], "threshold": threshold,
            **({} if location is None else {"location": location})}
    if settings.dry_run:
        arms = {arm: {"definitions": jev_definitions.log_entries(prepared[arm][4]), "wave": dry_run_wave(prepared[arm][0], prepared[arm][3], settings)}
                for arm in COMPARE_ARMS}
        return Ok({"success": True, "error": None, "data": {"dry_run": True, **head, "arms": arms}})
    try:
        _checked = decidr_client.load_answers_fixture(args.answers_file, COMPARE_FIXTURE_KEYS, load_json,
                                                    validate_envelope=answers_envelope_error)
        if not _checked["ok"]:
            return _with_refs(Err(_checked["error"]), head)
        else:
            fixture = _checked["value"]
    except ClientError as exc:
        return _with_refs(Err(exc), head)
    run_name = args.run_name or stamp()
    runs = {arm: f"{run_name}.{arm}" for arm in COMPARE_ARMS}
    for name in (run_name, *runs.values()):
        try:
            _checked = decidr_client.safe_id(name, "--run-name")
            if not _checked["ok"]:
                return _with_refs(Err(_checked["error"]), head)
        except ClientError as exc:
            return _with_refs(Err(exc), head)

    if fixture is None:
        try:
            _checked = decidr_client.remote_preflight(args.repository_root, "The record text and the definitions")
            if not _checked["ok"]:
                return _with_refs(Err(_checked["error"]), head)
        except ClientError as exc:
            return _with_refs(Err(exc), head)
    log = open_run_log()
    if isinstance(log, Err):
        return _with_refs(log, head)
    import sc_agent
    walks = {}
    for arm in COMPARE_ARMS:
        tree, record, _refs, _jobs, arm_carried = prepared[arm]
        try:
            walked = walk_tree(tree, record, settings, arm_fixture(fixture, arm), log.value,
                               {"run": runs[arm], **quality_fields(tree, rid, kind, arm_carried, index_record_iri(args.index, rid)), "arm": arm}, arm_carried, location, repository_root=args.repository_root, project=args.project)
        except KeyboardInterrupt:
            sc_agent.flush(log.value)
            raise
        sc_agent.flush(log.value)
        if isinstance(walked, Err):
            return _with_refs(walked, {**head, "arm": arm})

        walks[arm] = walked.value
    answers = compare_answers(answer_table(walks["without"][2]), answer_table(walks["with"][2]), threshold)
    try:
        sc_agent.log(log.value, {"target": LOG_TARGET, "action": "compare", "correlation_id": None, "fields": redact_sensitive(decidr_client.json_answers({"run": run_name, **({"tree_id": prepared["with"][0].id,
                                             **compare_event_fields(rid, candidates, location, threshold, answers, runs)})}))})
    except KeyboardInterrupt:
        sc_agent.flush(log.value)
        raise
    sc_agent.flush(log.value)

    return Ok({"success": True, "error": None, "data": {
        "dry_run": False, **head, "material": any(a["material"] for a in answers),
        "answers_compared": len(answers), "answers_material": sum(1 for a in answers if a["material"]), "answers": answers,
        "arms": {arm: {"verdict": walks[arm][0], "path": walks[arm][1], "run": runs[arm],
                       "definitions": jev_definitions.log_entries(prepared[arm][4])} for arm in COMPARE_ARMS},
        "log": {"run": run_name}}})


# --------------------------------------------------------------------------- #
# drift: does a rewritten record still require exactly what the original required?
# --------------------------------------------------------------------------- #
DRIFT_PREFIX = "drift"
DRIFT_CANDIDATE = "drift"
DRIFT_MAX_REQUEST_BYTES = DEFAULT_MAX_REQUEST_BYTES_DEV
DRIFT_FORMS = ("diff", "full")
DRIFT_INTRO_FULL = ("`item.text` is JSON with `original` and `candidate`: two versions of the normative text of one requirements "
                    "record. A reason or explanation is not a requirement; rewording, splitting a statement and moving a reason "
                    "to the rationale do not change what is required. ")
DRIFT_INTRO = ("`item.text` is JSON with `original`, the normative text of one requirements record, and `diff`, a unified diff "
               "from `original` to `candidate`, the rewritten version (lines starting - are removed, + added; an empty diff "
               "means `candidate` is identical). A reason or explanation is not a requirement; rewording, splitting a "
               "statement and moving a reason to the rationale do not change what is required. ")
DRIFT_KEEP = ("Obligation {n} of `original` is: «{text}». Does `candidate` still require it, with the same strength "
              "(MUST, MUST NOT, SHOULD, MAY), scope, conditions and values?")
DRIFT_KEEP_CRITERIA = {
    "same": "Still required with the same strength, scope, conditions and values, possibly reworded, split or moved.",
    "narrowed": "Still required, but narrower: a weaker modal, a smaller scope, or an added condition or exception.",
    "changed": "Required differently: broader, stronger, a different value, or a different meaning.",
    "dropped": "No longer required anywhere in `candidate`.",
}
YES_NO = {"no": "No.", "yes": "Yes."}
# Fixed questions per set: id -> (question, criteria, role). Roles: drift (yes is drift), list (yes is new content to list,
# not drift), reword (yes claims the diff is only rewording; it contradicts any drift yes), adr=False skips it for an ADR.
DRIFT_SETS = {
    "brief": {
        "material": ("Does this diff materially change the requirement?",
                     {"no": "No: it only rewords, splits, reorders or moves reasons; the requirement is the same.",
                      "yes": "Yes: the requirement is stronger, weaker, broader, narrower or has different values."}, "drift", True, None),
        "adds": ("Does this diff add additional requirements?",
                 {"no": "No additional requirement.", "yes": "At least one requirement the original did not have."}, "drift", True, None),
        "verification": ("Do `candidate`'s success criteria or verification steps check something different from `original`'s: "
                         "a check removed, weakened, strengthened or added? Answer no when neither version has any.",
                         {"no": "The same checks, possibly reworded.", "yes": "A check was removed, weakened, strengthened or added."}, "drift", False, None),
    },
    "sixteen": {
        "material": ("Does this diff materially change the requirement?", YES_NO, "drift", True, None),
        "adds": ("Does this diff add additional requirements?", YES_NO, "drift", True, None),
        "removes": ("Does this diff remove a requirement?", YES_NO, "drift", True, None),
        "weakens_modal": ("Does this diff weaken a MUST or MUST NOT (to SHOULD or MAY, or by dropping a NOT)?", YES_NO, "drift", True, None),
        "strengthens_modal": ("Does this diff strengthen a SHOULD or MAY to a MUST?", YES_NO, "drift", True, None),
        "narrows_scope": ("Does this diff narrow who or what a requirement applies to?", YES_NO, "drift", True, None),
        "broadens_scope": ("Does this diff broaden who or what a requirement applies to?", YES_NO, "drift", True, None),
        "adds_condition": ("Does this diff add a condition, exception or 'unless' to a requirement?", YES_NO, "drift", True, None),
        "removes_condition": ("Does this diff remove a condition or exception from a requirement?", YES_NO, "drift", True, None),
        "changes_value": ("Does this diff change a number, limit, version, name or path a requirement depends on?", YES_NO, "drift", True, None),
        "moves_requirement": ("Does this diff move a requirement (not a reason) out of the normative text?", YES_NO, "drift", True, None),
        "removes_check": ("Does this diff remove or weaken a success criterion?", YES_NO, "drift", False, None),
        "adds_check": ("Does this diff add a success criterion?", YES_NO, "drift", False, None),
        "new_measure": ("Does this diff introduce a new number, threshold or measure?", YES_NO, "list", True, None),
        "new_definition": ("Does this diff add a definition of a term?", YES_NO, "list", True, None),
        "only_reword": ("Is every change in this diff only rewording, splitting, reordering, or moving a reason to the rationale?", YES_NO, "reword", True, None),
    },
    "orthogonal": {
        "adds": ("Does this diff add additional requirements?", YES_NO, "drift", True, "obligations"),
        "removes": ("Does this diff remove a requirement?", YES_NO, "drift", True, "obligations"),
        "weakens_modal": ("Does this diff weaken a MUST or MUST NOT (to SHOULD or MAY, or by dropping a NOT)?", YES_NO, "drift", True, "strength"),
        "strengthens_modal": ("Does this diff strengthen a SHOULD or MAY to a MUST?", YES_NO, "drift", True, "strength"),
        "narrows_scope": ("Does this diff make a requirement apply to fewer crates, components, files, commands or situations than before?", YES_NO, "drift", True, "scope"),
        "broadens_scope": ("Does this diff make a requirement apply to more crates, components, files, commands or situations than before?", YES_NO, "drift", True, "scope"),
        "adds_condition": ("Does this diff add a condition, exception or 'unless' to a requirement?", YES_NO, "drift", True, "conditions"),
        "removes_condition": ("Does this diff remove a condition or exception from a requirement?", YES_NO, "drift", True, "conditions"),
        "changes_value": ("Does this diff change a number, limit, version, name or path a requirement depends on?", YES_NO, "drift", True, "values"),
        "removes_check": ("Does this diff remove or weaken a success criterion?", YES_NO, "drift", False, "verification"),
        "adds_check": ("Does this diff add a success criterion?", YES_NO, "drift", False, "verification"),
        "new_measure": ("Does this diff introduce a new number, threshold or measure?", YES_NO, "list", True, "listed"),
        "new_definition": ("Does this diff add a definition of a term?", YES_NO, "list", True, "listed"),
    },
}

DRIFT_SET_DEFAULT = "orthogonal"
DRIFT_VERDICTS = ("no-drift", "drift", "uncertain")


def _squash(text) -> str:
    return re.sub(r"\s+", " ", text or "").strip()


def drift_payload(record: dict, table: str) -> dict:
    """The normative text of a record, as sent to Jev: REQ/NFR statement and success criteria, ADR decision."""
    if table == "decisions":
        return {"decision": (record.get("decision") or {}).get("text") or ""}
    stmt = record.get("requirement_statement") or {}
    crit = record.get("success_criteria") or {}
    criteria = crit.get("text") or ""
    items = [c.get("text", "") if isinstance(c, dict) else str(c) for c in crit.get("acceptance_criteria") or []]
    if items:
        criteria = "\n".join([criteria, *items]).strip()
    statements = [_squash(x.get("text") if isinstance(x, dict) else x) for x in stmt.get("statements") or []]
    return {"statement": stmt.get("text") or "", "statements": [x for x in statements if x], "success_criteria": criteria}


def drift_obligations(record: dict, table: str) -> list:
    """The original's obligations, one per keep question: REQ/NFR normative statements (every modal); ADR decision items
    (the numbered items of the decision text, else its paragraphs)."""
    if table == "decisions":
        text = (record.get("decision") or {}).get("text") or ""
        parts = [p for p in re.split(r"\n\s*\n", text) if p.strip()]
        return [re.sub(r"^\s*\d+[.)]\s*", "", _squash(p)) for p in parts]
    return drift_payload(record, table)["statements"]


def drift_verbatim(obligations: list, candidate: dict) -> list:
    """The 1-based numbers of the obligations whose text appears verbatim (whitespace-normalised) in ``candidate``: kept by
    the script, never asked. Jev answers only for obligations whose text changed."""
    text = _squash(" ".join(drift_render(candidate)))
    return [n for n, ob in enumerate(obligations, 1) if ob and ob in text]


def drift_questions(obligations: list, table: str, form: str = "diff", skip=(), qset: str = DRIFT_SET_DEFAULT) -> dict:
    intro = DRIFT_INTRO if form == "diff" else DRIFT_INTRO_FULL
    q = {f"keep_{n}": {"type": "choice", "instructions": intro + DRIFT_KEEP.format(n=n, text=text), "criteria": dict(DRIFT_KEEP_CRITERIA)}
         for n, text in enumerate(obligations, 1) if n not in skip}
    for qid, (text, criteria, _role, for_adr, _group) in DRIFT_SETS[qset].items():
        if table == "decisions" and not for_adr:
            continue
        q[qid] = {"type": "choice", "instructions": intro + text, "criteria": dict(criteria)}
    return q


def drift_render(payload: dict) -> list:
    """A payload as the lines Jev reads and the diff compares: one section heading per field, one line per statement."""
    out = []
    for key, value in payload.items():
        out.append(f"## {key}")
        if isinstance(value, list):
            out.extend(f"- {v}" for v in value)
        else:
            out.extend(line.rstrip() for line in str(value).splitlines() if line.strip())
    return out


def drift_line(item_id: str, title: str, original: dict, candidate: dict, questions: dict, form: str = "diff") -> dict:
    """One request line: ``diff`` sends the original and a unified diff to the candidate; ``full`` sends both texts whole."""
    old_lines, new_lines = drift_render(original), drift_render(candidate)
    if form == "full":
        text = json.dumps({"original": "\n".join(old_lines), "candidate": "\n".join(new_lines)}, indent=2, ensure_ascii=False)
        return {"item": {"id": item_id, "title": title, "text": text},
                "questions": [{"candidate_id": DRIFT_CANDIDATE, "questions": questions}]}
    diff = "\n".join(difflib.unified_diff(old_lines, new_lines, "original", "candidate", n=1, lineterm=""))
    text = json.dumps({"original": "\n".join(old_lines), "diff": diff}, indent=2, ensure_ascii=False)
    return {"item": {"id": item_id, "title": title, "text": text},
            "questions": [{"candidate_id": DRIFT_CANDIDATE, "questions": questions}]}


def drift_drop_control(original: dict, obligations: list, table: str):
    """``(candidate, n)``: the original with obligation ``n`` removed (the first obligation found verbatim in the text), or None."""
    if table != "decisions":  # REQ/NFR: the obligations are the statements list; drop the first one
        if not original.get("statements"):
            return None
        return {**original, "statements": original["statements"][1:]}, 1
    field = "decision"
    squashed = _squash(original.get(field))
    for n, text in enumerate(obligations, 1):
        if text and text in squashed:
            rest = squashed.replace(text, " ", 1)
            return {**original, field: _squash(rest)}, n
    return None


DRIFT_LOW_SHARE = 0.2  # more than this share of a record's answers below threshold makes it uncertain


def drift_assess(answers: dict, obligations: list, threshold: float, qset: str = DRIFT_SET_DEFAULT) -> dict:
    """A record's verdict from its confident answers. Each question belongs to a feature group (a keep question, and a question
    with no group, is its own). Drift when any confident answer is a drift choice: a keep answer other than ``same``, a
    drift-role ``yes``. Otherwise uncertain when a feature group has no confident answer, when more than DRIFT_LOW_SHARE of
    the answers are below ``threshold``, or when a confident ``only_reword`` contradicts the others; else no-drift. List-role
    answers never decide; a confident yes goes to ``listed``."""
    spec = DRIFT_SETS[qset]
    findings, listed, low, judged, groups, drift, reword = [], [], 0, 0, {}, False, None
    worst = 1.0
    for qid, ans in answers.items():
        choice, conf = answer_choice(ans)
        keep = qid.startswith("keep_")
        role = "keep" if keep else spec[qid][2] if qid in spec else "drift"
        group = qid if keep or qid not in spec or spec[qid][4] is None else spec[qid][4]
        entry = {"question": qid, "choice": choice, "confidence": conf}
        if keep:
            entry["obligation"] = obligations[int(qid.split("_")[1]) - 1]
        if role == "list":
            if choice == "yes" and conf >= threshold:
                listed.append(entry)
            continue
        if role == "reword":
            reword = (choice, conf)
            continue
        judged += 1
        worst = min(worst, conf)
        confident = conf >= threshold
        groups.setdefault(group, False)
        groups[group] = groups[group] or confident
        low += 0 if confident else 1
        passed = choice == ("same" if role == "keep" else "no")
        if not passed and confident:
            drift = True
            findings.append(entry)
        elif not confident:
            findings.append({**entry, "low_confidence": True})
    undecided = sorted(g for g, ok in groups.items() if not ok)
    contradiction = False
    if reword is not None and reword[1] >= threshold:
        contradiction = (reword[0] == "yes" and drift) or (reword[0] == "no" and not drift)
        if contradiction:
            findings.append({"question": "only_reword", "choice": reword[0], "confidence": reword[1], "contradicts": True})
    too_low = judged > 0 and low / judged > DRIFT_LOW_SHARE
    verdict = "drift" if drift and not contradiction else "uncertain" if (contradiction or undecided or too_low) else "no-drift"
    return {"verdict": verdict, "min_confidence": round(worst, 6), "findings": findings, "listed": listed,
            "undecided_groups": undecided, "low_share": round(low / judged, 3) if judged else 0.0}


def _index_tables(path: str) -> Result[dict, ClientError]:
    loaded = load_json(path, "Raptor import index")
    if isinstance(loaded, Err):
        return loaded
    parsed = parse_index(loaded.value, path)
    if isinstance(parsed, Err):
        return parsed
    index, out = parsed.value, {}
    blocked = {i.get("id") for i in index.diagnostics.issues if i.get("id")}
    for table in ("requirements", "decisions"):
        for r in getattr(index, table) or []:
            if isinstance(r, dict) and r.get("id"):
                out[r["id"]] = (table, r, r["id"] in blocked)
    return Ok(out)


def cmd_drift(args) -> Result[Any, ClientError]:
    """Compare each named record (or, with ``--changed``, every record whose normative text differs) between two Raptor
    indexes: one Jev request per record asks, for each obligation of the original, whether the candidate still requires it
    unchanged, and whether the candidate adds a requirement or changes verification. Controls (the original against itself
    must be no-drift; the original with one obligation removed must be drift) check that Jev reads the comparison correctly;
    a failed control makes the run invalid. Record ids only in the old index are reported deleted, only in the new added."""
    path_error = trusted_install_error(args)
    if path_error is not None:
        return Err(path_error)
    threshold = check_threshold(args.threshold)
    if isinstance(threshold, Err):
        return threshold
    threshold = threshold.value
    old, new = _index_tables(args.old_index), _index_tables(args.new_index)
    for got in (old, new):
        if isinstance(got, Err):
            return got
    old, new = old.value, new.value
    named = [rid for kind in ("req", "adr", "nfr") for rid in (getattr(args, kind) or [])]
    if bool(named) == bool(args.changed):
        return fail("VALIDATION.INPUT", "pass record ids (--req/--adr/--nfr) or --changed, not both and not neither")
    deleted = sorted(r for r in old if r not in new) if args.changed else [r for r in named if r in old and r not in new]
    added = sorted(r for r in new if r not in old) if args.changed else [r for r in named if r in new and r not in old]
    missing = [r for r in named if r not in old and r not in new]
    if missing:
        return fail("RECORD.NOT_FOUND", f"not in either index: {', '.join(missing)}", action="Check the ids and the indexes.")
    ids = sorted(r for r in (old if args.changed else named) if r in old and r in new)
    lines, meta, unchanged, blocked = [], {}, [], []
    for rid in ids:
        table, o, ob = old[rid]
        _, n, nb = new[rid]
        if ob or nb:
            blocked.append(rid)
            continue
        po, pn = drift_payload(o, table), drift_payload(n, table)
        if args.changed and [_squash(x) for x in drift_render(po)] == [_squash(x) for x in drift_render(pn)]:
            unchanged.append(rid)
            continue
        obligations = drift_obligations(o, table)
        verbatim = drift_verbatim(obligations, pn)
        questions = drift_questions(obligations, table, args.form, verbatim, args.question_set)
        lines.append(drift_line(rid, n.get("title") or "", po, pn, questions, args.form))
        meta[rid] = {"obligations": obligations, "table": table, "original": po, "verbatim": verbatim}
    if blocked:
        return fail("RECORD.DIAGNOSTICS", f"records with Raptor import diagnostics are not compared: {', '.join(blocked)}",
                    action="Fix the diagnostics, rebuild the index, then rerun.")
    controls = []
    for rid in sorted(meta)[:max(args.controls, 0)]:
        m = meta[rid]
        questions = drift_questions(m["obligations"], m["table"], args.form, drift_verbatim(m["obligations"], m["original"]), args.question_set)
        lines.append(drift_line(f"{rid}.ctl-same", "", m["original"], m["original"], questions, args.form))
        controls.append({"item": f"{rid}.ctl-same", "record": rid, "expect": "no-drift", "obligations": m["obligations"]})
        dropped = drift_drop_control(m["original"], m["obligations"], m["table"])
        if dropped is not None:
            cand, k = dropped
            questions = drift_questions(m["obligations"], m["table"], args.form, drift_verbatim(m["obligations"], cand), args.question_set)
            lines.append(drift_line(f"{rid}.ctl-drop-{k}", "", m["original"], cand, questions, args.form))
            controls.append({"item": f"{rid}.ctl-drop-{k}", "record": rid, "expect": "drift", "drops": k, "obligations": m["obligations"]})
    settings = BatchSettings("plan", DEFAULT_MODEL, 1, DRIFT_PREFIX, threshold, 60.0, BATCH_MAX_WORKERS, DRIFT_MAX_REQUEST_BYTES, args.dry_run)
    total = 0
    for number, line in enumerate(lines, 1):
        jobs = batch_jobs(line, number, settings, {})
        if isinstance(jobs, Err):
            return jobs
        total += len(jobs.value)
    head = {"form": args.form, "question_set": args.question_set, "threshold": threshold, "compared": len(meta), "unchanged": unchanged, "deleted": deleted, "added": added,
            "controls_requested": len(controls)}
    if args.dry_run:
        return Ok({"success": True, "error": None, "data": {"dry_run": True, **head, "requests": lines}})
    try:
        _checked = decidr_client.load_answers_fixture(args.answers_file,
            "'<record>/drift', '<record>.ctl-same/drift', '*'", load_json,
            validate_envelope=answers_envelope_error)
        if not _checked["ok"]:
            return Err(_checked["error"])
        else:
            fixture = _checked["value"]
        _checked = decidr_client.check_fixture_coverage(lines, settings, {}, batch_jobs, fixture)
        if not _checked["ok"]:
            return Err(_checked["error"])
        run_name = args.run_name or stamp()
        _checked = decidr_client.safe_id(run_name, "--run-name")
        if not _checked["ok"]:
            return Err(_checked["error"])
        if fixture is None and lines:
            _checked = decidr_client.remote_preflight(args.repository_root, "The normative text of each compared record, old and new")
            if not _checked["ok"]:
                return Err(_checked["error"])
    except ClientError as exc:
        return Err(exc)
    log = open_run_log()
    if isinstance(log, Err):
        return log
    import sc_agent
    root = judge_jev_paths.working_root(pathlib.Path(getattr(args, "repository_root", ".") or "."))
    try:
        pumped = judge_batch(lines, settings, fixture, log.value, echo=False,
                             fields={"run": run_name, "old_index": judge_jev_paths.portable_path(args.old_index, root),
                                     "new_index": judge_jev_paths.portable_path(args.new_index, root)},
                             repository_root=args.repository_root, project=args.project) if lines else Ok([])
    except KeyboardInterrupt:
        sc_agent.flush(log.value)
        raise
    if isinstance(pumped, Err):
        sc_agent.flush(log.value)
        return pumped
    by_item = {x["item_id"]: x for x in pumped.value}
    failed = [{"item": i, "error": x["error"]} for i, x in by_item.items() if not x["ok"]]
    records = []
    for rid in sorted(meta):
        x = by_item.get(rid)
        if x is None or not x["ok"]:
            records.append({"id": rid, "verdict": None, "error": x and x["error"]})
            continue
        records.append({"id": rid, **drift_assess(x["answers"], meta[rid]["obligations"], threshold, args.question_set), "run_id": x["run_id"],
                        "obligations": len(meta[rid]["obligations"]), "kept_verbatim": meta[rid]["verbatim"]})
    control_results = []
    for c in controls:
        x = by_item.get(c["item"])
        got = drift_assess(x["answers"], c["obligations"], threshold, args.question_set) if x is not None and x["ok"] else None
        ok = got is not None and got["verdict"] == c["expect"]
        if ok and c["expect"] == "drift":  # the removed obligation itself must be the one found dropped
            ok = any(f["question"] == f"keep_{c['drops']}" and f["choice"] != "same" for f in got["findings"])
        control_results.append({"item": c["item"], "expect": c["expect"], "got": got and got["verdict"], "ok": ok,
                                "findings": got and got["findings"]})
    valid = all(c["ok"] for c in control_results) and not failed
    counts = {v: sum(1 for r in records if r["verdict"] == v) for v in DRIFT_VERDICTS}
    summary = {**head, "valid": valid, "counts": counts, "controls_passed": sum(1 for c in control_results if c["ok"])}
    sc_agent.log(log.value, {"target": LOG_TARGET, "action": "drift", "correlation_id": None, "fields": redact_sensitive(decidr_client.json_answers({"run": run_name, **({**summary, "records": [{k: r.get(k) for k in ("id", "verdict", "min_confidence")} for r in records]})}))})
    sc_agent.flush(log.value)

    return Ok({"success": True, "error": None, "data": {"dry_run": False, **summary, "records": records,
                                                         "controls": control_results, "failed_requests": failed,
                                                         "log": {"run": run_name}}})


# --------------------------------------------------------------------------- #
# crosscheck (ADR-JEV-0010, REQ-JEV-0218/0219/0220)
# --------------------------------------------------------------------------- #
class CrosscheckPartner(NamedTuple):
    id: str
    text: str
    statement_index: Optional[int] = None
    definitions: str = ""


def crosscheck_questions(data, where: str) -> Result[CrosscheckQuestions, ClientError]:
    parsed = validate_model(CrosscheckQuestions, data)
    if isinstance(parsed, Err):
        return fail("INPUT.MALFORMED", f"{where}: {parsed.error.text}",
                    action="Use assets/questions/crosscheck.json's template shape and {id}/{text} placeholders.")
    return parsed


def crosscheck_text(table: str, record: dict) -> Result[tuple, ClientError]:
    """Keep definitions and every statement for whole REQ/NFR text; retain original statement indices."""
    rid = record["id"]
    if table == "decisions":
        text = (record.get("decision") or {}).get("text")
        if isinstance(text, str) and text.strip():
            return Ok((text, []))
        return fail("RECORD.TEXT", f"{rid}: decision.text is missing or empty")
    section = record.get("requirement_statement") or {}
    statements = section.get("statements")
    if not isinstance(statements, list) or not statements:
        return fail("RECORD.STATEMENTS", f"{rid}: requirement_statement.statements must be a non-empty list")
    parts, split = [], []
    context = section.get("text", "")
    if not isinstance(context, str):
        return fail("RECORD.TEXT", f"{rid}: requirement_statement.text must be text")
    if context.strip():
        parts.append(context)
    for index, statement in enumerate(statements, 1):
        text = statement.get("text") if isinstance(statement, dict) else None
        if not isinstance(text, str) or not text.strip():
            return fail("RECORD.STATEMENTS", f"{rid}: statement {index} has no text")
        parts.append("- " + text)
        split.append(CrosscheckPartner(rid, text, index, context))
    return Ok(("\n".join(parts), split))


def crosscheck_selection(args, records: dict) -> Result[tuple, ClientError]:
    wanted = [(kind, rid) for kind in ("req", "adr", "nfr") for rid in getattr(args, kind)]
    if len(wanted) != 1 or not wanted[0][1]:
        return fail("VALIDATION.INPUT", "crosscheck needs exactly one non-empty --req, --adr or --nfr id for A")
    kind, aid = wanted[0]
    if not aid.startswith(kind.upper() + "-"):
        return fail("VALIDATION.INPUT", f"{aid}: the A id must match --{kind}")
    selectors = [rid for rid in records if rid != aid] if args.against_all else args.against
    partners, seen, cache, skipped = [], set(), {}, []

    def record_text(rid):
        if rid not in records:
            return fail("RECORD.NOT_FOUND", f"{rid} is not in {args.index}")
        table, record, blocked = records[rid]
        if blocked:
            return fail("RECORD.DIAGNOSTICS", f"{rid} has Raptor import diagnostics; rebuild a clean index before crosscheck")
        if rid not in cache:
            cache[rid] = crosscheck_text(table, record)
        return cache[rid]

    a = record_text(aid)
    if isinstance(a, Err):
        return a
    for selector in selectors:
        match = re.fullmatch(r"(.+)\.s([1-9][0-9]*)", selector)
        rid, index = (match[1], int(match[2])) if match else (selector, None)
        if args.against_all and args.split and records[rid][0] == "requirements":
            section = records[rid][1].get("requirement_statement") or {}
            if section.get("statements") in (None, []):
                skipped.append(rid)
                continue
        got = record_text(rid)
        if isinstance(got, Err):
            return got
        text, statements = got.value
        if index is not None:
            selected = [s for s in statements if s.statement_index == index]
            if not selected:
                return fail("RECORD.STATEMENTS", f"{selector}: no statement at index {index}")
        elif args.split and records[rid][0] == "requirements":
            selected = statements
            if not selected:
                return fail("RECORD.STATEMENTS", f"{rid}: no statements to split")
        else:
            selected = [CrosscheckPartner(rid, text)]
        for partner in selected:
            key = (partner.id, partner.statement_index)
            if key not in seen:
                partners.append(partner)
                seen.add(key)
    return Ok(({"id": aid, "text": a.value[0]}, partners, skipped))


def crosscheck_request(a: dict, partners: list, template: CrosscheckQuestions) -> dict:
    questions = {}
    for i, partner in enumerate(partners, 1):
        label = partner.id + (f".s{partner.statement_index}" if partner.statement_index is not None else "")
        text = partner.text
        if partner.statement_index is not None and partner.definitions.strip():
            text += ". Its record defines: " + partner.definitions
        for name, question in template.questions.items():
            # Replace in the template only: record text may itself contain braces.
            instructions = re.sub(r"\{(id|text)\}",
                                  lambda match: label if match[1] == "id" else text, question.instructions)
            questions[f"b{i}_{name}"] = {"type": "choice", "instructions": instructions,
                                        "criteria": dict(question.criteria)}
    return {"model": DEFAULT_MODEL, "state": {"a": a}, "questions": questions}


def crosscheck_packs(a: dict, partners: list, template: CrosscheckQuestions, per_request: int, cap: int) -> Result[list, ClientError]:
    packs, current = [], []
    for partner in partners:
        candidate = [*current, partner]
        size = len(json.dumps(crosscheck_request(a, candidate, template)).encode("utf-8"))
        if current and (len(candidate) > per_request or size > cap):
            packs.append(current)
            current = []
            size = len(json.dumps(crosscheck_request(a, [partner], template)).encode("utf-8"))
        if size > cap:
            label = partner.id + (f".s{partner.statement_index}" if partner.statement_index is not None else "")
            return fail("JEV.CONTEXT_EXCEEDED", f"A with {label} needs {size} bytes, over --max-request-bytes {cap}; nothing was sent",
                        action="Select a statement B with ID.s<index> or reduce the input; text is never truncated.")
        current.append(partner)
    if current:
        packs.append(current)
    return Ok(packs)


def crosscheck_entries(aid: str, partners: list, answers: dict) -> Result[list, ClientError]:
    expected = {f"b{i}_{name}" for i in range(1, len(partners) + 1) for name in ("restates", "relation")}
    if set(answers) != expected:
        return fail("DECIDR.RESPONSE_INVALID", "crosscheck answer ids do not match the packed questions")
    entries = []
    for i, partner in enumerate(partners, 1):
        probabilities = {}
        for name, choices in (("restates", ("yes", "no")), ("relation", CROSSCHECK_RELATIONS)):
            answer = answers[f"b{i}_{name}"]
            if (not isinstance(answer, decidr_client.ChoiceAnswer) or set(answer.probabilities) != set(choices)
                    or any(type(p) not in (int, float) or not math.isfinite(p) or not 0 <= p <= 1 for p in answer.probabilities.values())):
                return fail("DECIDR.RESPONSE_INVALID", f"b{i}_{name}: expected the probability of every choice")
            probabilities[name] = dict(answer.probabilities)
        entries.append({"item": aid, "partner": partner.id, "statement_index": partner.statement_index,
                        "statement": partner.text if partner.statement_index is not None else None,
                        "overlap_p": probabilities["restates"]["yes"], "relation": probabilities["relation"]})
    return Ok(entries)


def cmd_crosscheck(args) -> Result[Any, ClientError]:
    path_error = trusted_install_error(args)
    if path_error is not None:
        return Err(path_error)
    if args.per_request < 1 or args.max_request_bytes < 1:
        return fail("VALIDATION.INPUT", "--per-request and --max-request-bytes must be positive")
    records = _index_tables(args.index)
    if isinstance(records, Err):
        return records
    selected = crosscheck_selection(args, records.value)
    if isinstance(selected, Err):
        return selected
    a, partners, skipped = selected.value
    path = args.questions or str(QUESTIONS_DIR / "crosscheck.json")
    loaded = load_json(path, "crosscheck question template")
    template = crosscheck_questions(loaded.value, path) if isinstance(loaded, Ok) else loaded
    if isinstance(template, Err):
        return template
    packed = crosscheck_packs(a, partners, template.value, args.per_request, args.max_request_bytes)
    if isinstance(packed, Err):
        return packed
    packs = packed.value
    jobs = []
    for i, group in enumerate(packs, 1):
        body = crosscheck_request(a, group, template.value)
        candidate = f"pack-{i}"
        rid = batch_request_id("crosscheck", a["id"], None, candidate, 1)
        jobs.append(BatchJob(a["id"], None, candidate, 1, rid, body, body["questions"], {}, "directive"))
    data = {"dry_run": args.dry_run, "pairs": len(partners), "requests": len(jobs), "skipped": skipped}
    if args.dry_run:
        return Ok({"success": True, "error": None, "data": {**data, "request_bodies": [job.body for job in jobs]}})
    fixture = decidr_client.load_answers_fixture(args.answers_file, "'<A>/pack-<n>', 'pack-<n>' or '*'", load_json,
                                                 validate_envelope=answers_envelope_error)
    if not fixture["ok"]:
        return Err(fixture["error"])
    run_name = args.run_name or stamp()
    checked = decidr_client.safe_id(run_name, "--run-name")
    if not checked["ok"]:
        return Err(checked["error"])
    if fixture["value"] is None and jobs:
        checked = decidr_client.remote_preflight(args.repository_root, "The records selected for crosscheck")
        if not checked["ok"]:
            return Err(checked["error"])
    if not jobs:
        return Ok({"success": True, "error": None, "data": {**data, "entries": [], "model": None, "models": []}})
    log = open_run_log()
    if isinstance(log, Err):
        return log
    entries, models = [], set()
    settings = quality_settings(False)
    import sc_agent
    try:
        for job, group in zip(jobs, packs):
            if fixture["value"] is not None:
                receipt = decidr_client.fixture_attempt(job, fixture["value"], 1)
                raw = receipt.get("value")
            else:
                receipt = decidr_client.call_result(job.body, model=DEFAULT_MODEL, project=args.project,
                    general_log=log.value, abort_on=frozenset({"auth"}), timeout_secs=30., repository_root=args.repository_root)
                raw = {"answers": receipt["value"], "model": receipt.get("model_answered")} if receipt["ok"] else None
            error = None if receipt["ok"] else missing_project_error(receipt["error"]) or receipt["error"]
            logged = raw if fixture["value"] is not None else receipt if receipt["ok"] else None
            line = decidr_client.result_line(job, settings, logged, [], error, False)
            log_result_line(log.value, line, {"run": run_name, "command": "crosscheck"})
            if error is not None:
                if error.code == "CANCELED":
                    raise KeyboardInterrupt
                return Err(error)
            if raw is None:
                return fail("DECIDR.RESPONSE_INVALID", "crosscheck received no answer object")
            got = crosscheck_entries(a["id"], group, raw["answers"])
            if isinstance(got, Err):
                return got
            entries.extend(got.value)
            if isinstance(raw.get("model"), str):
                models.add(raw["model"])
    finally:
        sc_agent.flush(log.value)
    return Ok({"success": True, "error": None, "data": {**data, "entries": entries,
                "model": next(iter(models)) if len(models) == 1 else None, "models": sorted(models)}})


# --------------------------------------------------------------------------- #
# implements (REQ-JEV-0228..0231): does the pointed-to code meet each statement and implement each diagram edge?
# --------------------------------------------------------------------------- #
IMPLEMENTS_PREFIX = "implements"


class ImplementsQuestions(Closed):
    schema_: Literal["judge-jev/implements-questions/1"] = Field(alias="schema")
    version: Literal[1]
    questions: dict[str, ChoiceQuestion]

    @model_validator(mode="after")
    def _yes_no(self):
        if set(self.questions) != {"meets", "implements"}:
            raise ValueError("questions must contain exactly meets and implements")
        for name, question in self.questions.items():
            if set(question.criteria) != {"yes", "no"}:
                raise ValueError(f"{name} criteria must be exactly yes and no")
        return self


def implements_questions(data, where: str) -> Result[ImplementsQuestions, ClientError]:
    parsed = validate_model(ImplementsQuestions, data)
    if isinstance(parsed, Err):
        return fail("INPUT.MALFORMED", f"{where}: {parsed.error.text}",
                    action="Use assets/questions/implements.json's shape: meets and implements, each a yes/no choice.")
    return parsed


class PointerRow(Open):
    """One Raptor ``implementation_pointers`` row (Raptor REQ-RAP-0014: id, record_id, repo_id, path_glob, language,
    query, capture, expect, kind, repo_commit, record_hash, source_file, source_mtime). Raptor owns the format; judge-jev
    reads the rows only from Raptor's JSON index or SQLite database, never from .raptor/ or docs/ (REQ-JEV-0227)."""

    id: NonBlank
    record_id: NonBlank
    repo_id: NonBlank
    path_glob: NonBlank
    language: NonBlank
    query: NonBlank
    capture: NonBlank
    expect: Literal["exactly_one", "at_least_one"]
    kind: Literal["implementation", "test"]
    repo_commit: NonBlank
    record_hash: NonBlank
    source_file: NonBlank
    source_mtime: NonBlank


REGENERATE = ("Regenerate the snapshot with Raptor's deliberate repository import (scripts/repo_import.py --db <db> "
              "--index <index>), then rerun.")
# The grammars and source extensions Raptor expands a directory or glob path_glob with (raptor-cli engine.rs).
POINTER_EXTENSIONS = {"rust": ("rs",), "python": ("py", "pyi")}
RAPTOR_ENV = "RAPTOR_BIN"
RAPTOR_TIMEOUT_SECS = 120


def pointer_rows(raw: Any, where: str) -> Result[list[PointerRow], ClientError]:
    """Validated pointer rows; any invalid row or a repeated id is INPUT.MALFORMED naming the row and field."""
    if not isinstance(raw, list):
        return fail("INPUT.MALFORMED", f"{where}: implementation_pointers is missing or not a list",
                    action="Pass a snapshot written by a Raptor that imports implementation pointers. " + REGENERATE)
    rows, seen = [], set()
    for index, item in enumerate(raw):
        parsed = validate_model(PointerRow, item)
        if isinstance(parsed, Err):
            name = item.get("id") if isinstance(item, dict) else None
            return fail("INPUT.MALFORMED", f"{where}: implementation_pointers[{index}] ({name or 'no id'}) is invalid: "
                        f"{parsed.error.text}", action="Fix the pointer file and " + REGENERATE[0].lower() + REGENERATE[1:],
                        data={"pointer": name, "record": item.get("record_id") if isinstance(item, dict) else None,
                              "row": index})
        if parsed.value.id in seen:
            return fail("INPUT.MALFORMED", f"{where}: pointer id {parsed.value.id} appears twice", action=REGENERATE,
                        data={"pointer": parsed.value.id})
        seen.add(parsed.value.id)
        rows.append(parsed.value)
    return Ok(rows)


def index_pointer_rows(index_path: str) -> Result[list[PointerRow], ClientError]:
    loaded = load_json(index_path, "Raptor import index")
    if isinstance(loaded, Err):
        return loaded
    raw = loaded.value.get("implementation_pointers") if isinstance(loaded.value, dict) else None
    return pointer_rows(raw, index_path)


def db_pointer_rows(db_path: str) -> Result[list[PointerRow], ClientError]:
    """The rows of a Raptor SQLite database, opened read-only."""
    import sqlite3
    path = pathlib.Path(db_path)
    if not path.is_file():
        return fail("INPUT.MISSING", f"Raptor database not found: {db_path!r}", action="Pass the path of the Raptor --db.")
    try:
        connection = sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)
        try:
            connection.row_factory = sqlite3.Row
            raw = [dict(row) for row in connection.execute("SELECT * FROM implementation_pointers ORDER BY id")]
        finally:
            connection.close()
    except sqlite3.Error as exc:
        return fail("INPUT.MALFORMED", f"{db_path}: implementation_pointers could not be read: {exc}", action=REGENERATE)
    return pointer_rows(raw, db_path)


RECORD_TABLES = ("requirements", "decisions")
# The record columns Raptor's schema types as object or array, which sqlite_records.upsert stores as JSON text
# (raptor-schema json_schema(), integration/judge-jev). Every other column is kept exactly as stored.
JSON_COLUMNS = {
    "requirements": frozenset({"dependencies", "implementation_notes", "product_applicability", "related_documents",
                               "requirement_statement", "success_criteria", "test_strategy"}),
    "decisions": frozenset({"alternatives", "consequences", "context", "decision", "impact_analysis",
                            "implementation", "rationale", "related_documents"}),
}


def _db_value(table: str, column: str, value: Any, db_path: str, record_id: Any = None) -> Result[Any, ClientError]:
    """A stored record value: JSON-decoded for Raptor's object/array columns only, any other value unchanged. A known
    column that does not hold a JSON object or array is INPUT.MALFORMED (strict: never passed on as text)."""
    if column not in JSON_COLUMNS.get(table, frozenset()) or not isinstance(value, str):
        return Ok(value)
    try:
        decoded = json.loads(value)
        found = type(decoded).__name__
    except ValueError:
        decoded, found = None, "non-JSON text"
    if isinstance(decoded, (dict, list)):
        return Ok(decoded)
    return fail("INPUT.MALFORMED",
                f"{db_path}: {table}.{column} of {record_id or 'a record'} holds {found}, not the JSON object or array "
                "this judge-jev expects there",
                action=(f"Check that this judge-jev and the Raptor that wrote {db_path} agree on {table}.{column}: if "
                        "Raptor's schema no longer stores it as a JSON object or array, upgrade judge-jev (regenerating "
                        "will not help); otherwise the database is damaged, so rerun Raptor's repository import, "
                        "or pass the JSON --index instead."),
                data={"snapshot": db_path, "table": table, "column": column, "record": record_id, "found": found,
                      "expected": "JSON object or array"})


def _db_tables(db_path: str) -> Result[dict, ClientError]:
    """The records of a Raptor SQLite database, in ``_index_tables``' shape (a DB carries no import diagnostics)."""
    import sqlite3
    path = pathlib.Path(db_path)
    if not path.is_file():
        return fail("INPUT.MISSING", f"Raptor database not found: {db_path!r}", action="Pass the path of the Raptor --db.")
    out = {}
    try:
        connection = sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)
        try:
            connection.row_factory = sqlite3.Row
            for table in RECORD_TABLES:
                for row in connection.execute(f"SELECT * FROM {table} ORDER BY rowid"):
                    record = {}
                    for key in row.keys():
                        value = _db_value(table, key, row[key], db_path, row["id"] if "id" in row.keys() else None)
                        if isinstance(value, Err):
                            return value
                        record[key] = value.value
                    if isinstance(record.get("id"), str) and record["id"]:
                        out[record["id"]] = (table, record, False)
        finally:
            connection.close()
    except sqlite3.Error as exc:
        return fail("INPUT.MALFORMED", f"{db_path}: the record tables could not be read: {exc}", action=REGENERATE)
    return Ok(out)


def parse_checkouts(values: list) -> Result[dict, ClientError]:
    """``--checkout <repo_id>=<path>`` (repeatable) as ``{repo_id: path}``."""
    out: dict[str, pathlib.Path] = {}
    for value in values or []:
        repo_id, sep, path = value.partition("=")
        if not sep or not repo_id.strip() or not path.strip():
            return fail("VALIDATION.INPUT", f"--checkout {value!r} is not <repo_id>=<path>",
                        action="Pass --checkout <repository URN>=<code checkout root>, once per repository.")
        if repo_id in out:
            return fail("VALIDATION.INPUT", f"--checkout names {repo_id} twice", action="Pass one checkout per repository.")
        out[repo_id] = pathlib.Path(path)
    return Ok(out)


def checkout_files(root: pathlib.Path) -> list:
    """Every file of a checkout as repository-relative POSIX paths, sorted: Git's tracked-plus-untracked,
    ignore-respecting set (as Raptor lists a working tree), or every file when the folder is not a Git checkout."""
    import subprocess
    listing: Optional[bytes] = None
    try:
        done = subprocess.run(["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
                              capture_output=True, stdin=subprocess.DEVNULL, timeout=RAPTOR_TIMEOUT_SECS)
        if done.returncode == 0:
            listing = done.stdout
    except (OSError, subprocess.SubprocessError):
        listing = None
    if listing is not None:
        names = {name.decode("utf-8", "surrogateescape") for name in listing.split(b"\0") if name}
        return sorted(name for name in names if (root / name).is_file())
    return sorted(p.relative_to(root).as_posix() for p in root.rglob("*")
                  if p.is_file() and ".git" not in p.relative_to(root).parts)


def _glob_segments(path: list, pattern: list) -> bool:
    import fnmatch
    if not pattern:
        return not path
    if pattern[0] == "**":
        return any(_glob_segments(path[skip:], pattern[1:]) for skip in range(len(path) + 1))
    return bool(path) and fnmatch.fnmatchcase(path[0], pattern[0]) and _glob_segments(path[1:], pattern[1:])


def expand_path_glob(path_glob: str, files: list, extensions: Optional[tuple]) -> list:
    """Raptor's expansion (REQ-RAP-0013, raptor-cli code_tree.rs): a file selects itself; a directory selects its
    language source files recursively; a glob is case-sensitive POSIX matching (``*`` stays in a segment, ``**`` spans
    segments) over language source files. Lexical order."""
    def source(name: str) -> bool:
        return extensions is not None and name.rpartition(".")[2] in extensions and "." in name
    trimmed = path_glob.rstrip("/")
    if not re.search(r"[*?\[]", path_glob):
        if trimmed in files:
            return [trimmed]
        prefix = trimmed + "/"
        return [f for f in files if (trimmed == "." or f.startswith(prefix)) and source(f)]
    pattern = trimmed.split("/")
    return [f for f in files if source(f) and _glob_segments(f.split("/"), pattern)]


def _pointer_input(code: str, row: PointerRow, field: str, message: str, action: str, **extra) -> Err[ClientError]:
    return fail(code, f"{row.record_id}: pointer {row.id} {message}", action=action,
                data={"record": row.record_id, "pointer": row.id, "repo_id": row.repo_id, "field": field, **extra})


def resolve_pointer(row: PointerRow, checkouts: dict, listings: dict) -> Result[Any, ClientError]:
    """One row as a ``CodePointer``: its path_glob expanded in its repository's --checkout, each file read as UTF-8 at
    whatever revision that checkout holds (no fetch, no checkout switch)."""
    root = checkouts.get(row.repo_id)
    if root is None:
        return _pointer_input("INPUT.MISSING", row, "repo_id", f"needs a checkout of {row.repo_id}, and none was given",
                              f"Pass --checkout {row.repo_id}=<path of that repository's code at the review revision>.")
    if not root.is_dir():
        return _pointer_input("INPUT.MISSING", row, "repo_id", f"needs the {row.repo_id} checkout, but {root} is not a folder",
                              f"Pass --checkout {row.repo_id}=<an existing code checkout root>.", path=str(root))
    glob = row.path_glob.replace("\\", "/")
    parts = pathlib.PurePosixPath(glob).parts
    if glob.startswith("/") or re.match(r"^[A-Za-z]:", glob) or ".." in parts:
        return _pointer_input("INPUT.MALFORMED", row, "path_glob",
                              f"path_glob {row.path_glob!r} is not a repository-relative path without .. components",
                              "Fix path_glob in the pointer file and " + REGENERATE[0].lower() + REGENERATE[1:])
    if row.repo_id not in listings:
        listings[row.repo_id] = checkout_files(root)
    files = listings[row.repo_id]
    is_glob = bool(re.search(r"[*?\[]", glob))
    literal = glob.rstrip("/")
    is_file = not is_glob and literal in files
    if not is_glob and not is_file and not (root / literal).is_dir() and literal != ".":
        return _pointer_input("INPUT.MISSING", row, "path_glob",
                              f"path_glob {row.path_glob!r} names no file or folder in the {row.repo_id} checkout",
                              "Check that --checkout points at the right revision, or fix path_glob in the pointer file "
                              "and re-run the Raptor import.", path=row.path_glob)
    extensions = POINTER_EXTENSIONS.get(row.language)
    if extensions is None and not is_file:
        return _pointer_input("INPUT.MALFORMED", row, "language",
                              f"language {row.language!r} has no source extensions for a folder or glob path_glob",
                              f"Name a file in path_glob, or use one of {', '.join(sorted(POINTER_EXTENSIONS))}; "
                              "re-run the Raptor import.")
    sources = []
    for name in expand_path_glob(glob, files, extensions):
        target = root / name
        try:
            inside = target.resolve().is_relative_to(root.resolve())
            data = target.read_bytes() if inside else b""
        except OSError as exc:
            return _pointer_input("INPUT.MISSING", row, "path_glob", f"source {name} cannot be read: {exc}",
                                  "Check the checkout, then rerun.", path=name)
        if not inside:
            return _pointer_input("INPUT.MALFORMED", row, "path_glob", f"source {name} resolves outside the checkout",
                                  "Fix path_glob in the pointer file and re-run the Raptor import.", path=name)
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError as exc:
            return _pointer_input("INPUT.MALFORMED", row, "path_glob", f"source {name} is not valid UTF-8: {exc}",
                                  "Point path_glob at UTF-8 source files, then rerun.", path=name)
        sources.append(jev_implements.Source(name, text))
    return Ok(jev_implements.CodePointer(row.id, row.record_id, row.repo_id, row.path_glob, row.language, row.query,
                                         row.capture, row.expect, row.kind, tuple(sources)))


def resolve_pointers(rows: list, record_ids: list, checkouts: dict) -> Result[dict, ClientError]:
    """``{record id: [CodePointer, ...]}`` for the selected records; a record with no row is absent (not judged)."""
    out: dict[str, list] = {}
    listings: dict[str, list] = {}
    wanted = set(record_ids)
    for row in sorted(rows, key=lambda r: (r.record_id, r.repo_id, r.path_glob, r.id)):
        if row.record_id not in wanted:
            continue
        resolved = resolve_pointer(row, checkouts, listings)
        if isinstance(resolved, Err):
            return resolved
        out.setdefault(row.record_id, []).append(resolved.value)
    return Ok(out)


def raptor_binary(configured: str) -> Result[str, ClientError]:
    """The raptor executable: --raptor, else $RAPTOR_BIN, else ``raptor`` on PATH."""
    import shutil
    chosen = configured or os.environ.get(RAPTOR_ENV, "")
    found = (chosen if pathlib.Path(chosen).is_file() and os.access(chosen, os.X_OK) else None) if chosen \
        else shutil.which("raptor")
    if found is None:
        return fail("DEPENDENCY.RAPTOR",
                    f"the raptor executable was not found ({chosen!r} is not an executable file)" if chosen
                    else "the raptor executable was not found on PATH",
                    action=f"Install Raptor (raptor implements freshness) and pass --raptor <path> or set {RAPTOR_ENV}.")
    return Ok(found)


def snapshot_freshness(binary: str, records_root: str, flag: str, snapshot: str) -> Result[dict, ClientError]:
    """Raptor's read-only ``raptor implements freshness`` (REQ-RAP-0017, REQ-JEV-0230): exit 0 fresh, 1 stale (INDEX.STALE
    naming the differing paths and commits), 2 a typed input diagnostic (forwarded as an input refusal, never fresh)."""
    import subprocess
    argv = [binary, "implements", "freshness", "--records-root", records_root, flag, snapshot]
    try:
        done = subprocess.run(argv, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=RAPTOR_TIMEOUT_SECS)
    except (OSError, subprocess.SubprocessError) as exc:
        return fail("DEPENDENCY.RAPTOR", f"raptor implements freshness could not run: {type(exc).__name__}: {exc}",
                    action=f"Check the raptor executable ({binary}), then rerun.")
    try:
        out = json.loads(done.stdout)
    except ValueError:
        out = None
    if not isinstance(out, dict):
        return fail("DEPENDENCY.RAPTOR", f"raptor implements freshness exited {done.returncode} without a JSON object",
                    action="Install a Raptor whose `implements freshness` prints its JSON report, then rerun.",
                    data={"exit": done.returncode, "stderr": done.stderr.strip()[-2000:]})
    if done.returncode == 2 and isinstance(out.get("error"), dict):
        error = out["error"]
        raptor_code = str(error.get("code") or "")
        code = "INPUT.MISSING" if raptor_code.endswith("_UNREADABLE") else "INPUT.MALFORMED"
        return fail(code, f"raptor implements freshness refused {flag} {snapshot}: {raptor_code}: {error.get('message')}",
                    action=str(error.get("action") or "Fix or supply the named input, then rerun."),
                    data={"raptor_code": raptor_code, "snapshot": snapshot})
    state = out.get("state")
    if done.returncode == 0 and state == "fresh":
        return Ok(out)
    if done.returncode == 1 and state == "stale":
        paths = [str(p) for p in out.get("differing_paths") or []]
        commits = f"recorded commit {out.get('recorded_commit')}, current HEAD {out.get('current_commit')}"
        return fail("INDEX.STALE",
                    f"the Raptor snapshot {snapshot} is stale for {out.get('repo_id')}: "
                    + (f"differing paths {', '.join(paths)}; " if paths else "") + commits,
                    action=str(out.get("remedy") or "") + " " + REGENERATE,
                    data={"snapshot": snapshot, "repo_id": out.get("repo_id"), "differing_paths": paths,
                          "recorded_commit": out.get("recorded_commit"), "current_commit": out.get("current_commit")})
    return fail("DEPENDENCY.RAPTOR", f"raptor implements freshness exited {done.returncode} with state {state!r}",
                action="Install a Raptor whose freshness exit codes are 0 fresh, 1 stale, 2 error, then rerun.")


def implements_fixture_provider(fixture: dict) -> Any:
    def provide(request_id: str, body: dict) -> Result[Any, ClientError]:
        if request_id not in fixture:
            return fail("FIXTURE.MISSING", f"answers fixture has no entry for {request_id}",
                        action=f"Add an entry for {request_id} (keyed <item>/r<run>) to the answers file.")
        entry = fixture[request_id]
        if not isinstance(entry, dict):
            return fail("INPUT.MALFORMED", f"answers fixture entry for {request_id} must be an object")
        return Ok(entry)
    return provide


def implements_live_provider(args, log) -> Any:
    def provide(request_id: str, body: dict) -> Result[Any, ClientError]:
        receipt = decidr_client.call_result(body, model=DEFAULT_MODEL, project=args.project, general_log=log,
                                            abort_on=frozenset({"auth"}), timeout_secs=30., repository_root=args.repository_root)
        if not receipt["ok"]:
            error = decidr_client.from_tool_error(receipt["error"])
            if error.code == "CANCELED":
                raise KeyboardInterrupt
            return Err(missing_project_error(error) or error)
        return Ok(receipt["value"])
    return provide


def logged_provider(provide: Any, log: Any, run_name: str) -> Any:
    """Every request and answer as a jev-batch-result/1 line in the run log."""
    settings = quality_settings(False)

    def call(request_id: str, body: dict) -> Result[Any, ClientError]:
        item, _sep, run = request_id.rpartition("/r")
        got = provide(request_id, body)
        job = BatchJob(item, None, IMPLEMENTS_PREFIX, int(run), batch_request_id(IMPLEMENTS_PREFIX, item, None, IMPLEMENTS_PREFIX, int(run)),
                       body, body["questions"], {}, "directive")
        raw = {"answers": got.value, "model": None} if isinstance(got, Ok) else None
        line = decidr_client.result_line(job, settings, raw, [], None if isinstance(got, Ok) else got.error, False)
        log_result_line(log, line, {"run": run_name, "command": "implements"})
        return got
    return call


def cmd_implements(args) -> Result[Any, ClientError]:
    """Preflight every selected record (pointer, sources, sitr extraction, diagrams), then one request per item per run,
    then the three-run median gate per item. A failing item is data (exit 0); a refusal is exit 2 with no request sent."""
    path_error = trusted_install_error(args)
    if path_error is not None:
        return Err(path_error)
    wanted = [(kind, rid) for kind in ("req", "adr", "nfr") for rid in (getattr(args, kind) or [])]
    if not wanted or any(not rid for _, rid in wanted):
        return fail("VALIDATION.INPUT", "a record id is missing or empty: pass one or more non-empty --req, --adr or --nfr ids")
    threshold = check_threshold(args.threshold)
    if isinstance(threshold, Err):
        return threshold
    if args.runs != jev_implements.RUNS:
        return fail("VALIDATION.INPUT", f"--runs must be {jev_implements.RUNS}: the gate is the three-run median",
                    action=f"Pass --runs {jev_implements.RUNS} or omit it.")
    checkouts = parse_checkouts(args.checkout)
    if isinstance(checkouts, Err):
        return checkouts
    binary = raptor_binary(args.raptor)
    if isinstance(binary, Err):
        return binary
    records_root = args.records_root or args.repository_root or "."
    if bool(args.index) == bool(args.db):
        return fail("VALIDATION.INPUT", "pass exactly one Raptor snapshot: --index <json> or --db <sqlite>",
                    action="Pass --index or --db, not both and not neither.")
    flag, snapshot = ("--db", args.db) if args.db else ("--index", args.index)
    fresh = snapshot_freshness(binary.value, records_root, flag, snapshot)
    if isinstance(fresh, Err):
        return fresh
    records = _db_tables(args.db) if args.db else _index_tables(args.index)
    if isinstance(records, Err):
        return records
    selected = []
    for kind, rid in wanted:
        if rid not in records.value:
            return fail("RECORD.NOT_FOUND", f"{rid} is not in {snapshot}", action="Check the id and that the snapshot is current.")
        table, record, blocked = records.value[rid]
        if table != QUALITY_TABLES[kind] or not rid.startswith(kind.upper() + "-"):
            return fail("VALIDATION.INPUT", f"{rid} is not a {kind.upper()} record", action=f"Select it with the flag of its kind.")
        if blocked:
            return fail("RECORD.DIAGNOSTICS", f"{rid} has Raptor import diagnostics; rebuild a clean index first")
        selected.append(jev_implements.Selected(kind, record))
    rows = db_pointer_rows(args.db) if args.db else index_pointer_rows(args.index)
    if isinstance(rows, Err):
        return rows
    pointers = resolve_pointers(rows.value, [chosen.id for chosen in selected], checkouts.value)
    if isinstance(pointers, Err):
        return pointers
    pointers = pointers.value
    path = args.questions or str(QUESTIONS_DIR / "implements.json")
    raw = load_json(path, "implements question set")
    questions = implements_questions(raw.value, path) if isinstance(raw, Ok) else raw
    if isinstance(questions, Err):
        return questions
    question_map = {qid: q.model_dump() for qid, q in questions.value.questions.items()}
    if args.dry_run:
        planned = jev_implements.dry_run(selected, pointers, question_map, model=DEFAULT_MODEL)
        if isinstance(planned, Err):
            return planned
        return Ok({"success": True, "error": None, "data": {"dry_run": True, **planned.value}})
    planned = jev_implements.preflight(selected, pointers)  # refuse before consent, log or any request
    if isinstance(planned, Err):
        return planned
    fixture = decidr_client.load_answers_fixture(args.answers_file, "'<item>/r<run>'", load_json)
    if not fixture["ok"]:
        return Err(fixture["error"])
    run_name = args.run_name or stamp()
    checked = decidr_client.safe_id(run_name, "--run-name")
    if not checked["ok"]:
        return Err(checked["error"])
    if fixture["value"] is None:
        checked = decidr_client.remote_preflight(args.repository_root, "The selected records and their code")
        if not checked["ok"]:
            return Err(checked["error"])
    log = open_run_log()
    if isinstance(log, Err):
        return log
    base = (implements_fixture_provider(fixture["value"]) if fixture["value"] is not None
            else implements_live_provider(args, log.value))
    import sc_agent
    try:
        outcome = jev_implements.check(selected, pointers, question_map, logged_provider(base, log.value, run_name),
                                       threshold=threshold.value, runs=args.runs, model=DEFAULT_MODEL)
    finally:
        sc_agent.flush(log.value)
    if isinstance(outcome, Err):
        return outcome
    return Ok({"success": True, "error": None, "data": {"dry_run": False, **outcome.value, "log": {"run": run_name}}})


# --------------------------------------------------------------------------- #
# doctor (REQ-JEV-0214, REQ-JEV-0215): check everything judge-jev loads in a repository, call nothing
# --------------------------------------------------------------------------- #
def _issue(severity: str, code: str, file, message: str, **extra) -> dict:
    return {"severity": severity, "code": code, "file": None if file is None else str(file), "message": message, **extra}


def _error_issue(file, error, **extra) -> dict:
    data = getattr(error, "data", None)
    violations = data.get("violations") if isinstance(data, dict) else None
    return _issue("error", error.code, file, error.message, **({"violations": violations} if violations else {}), **extra)


def _heading_texts(text: str) -> set:
    return {m.group(1).strip() for m in (re.match(r"^ {0,3}#{1,6}\s+(.*?)\s*#*\s*$", line) for line in text.splitlines()) if m}


def location_problem(root: pathlib.Path, location: str) -> Optional[str]:
    """Why a location string (``path``, ``path#Heading`` or ``path::Symbol``) does not exist in the repository, or None. A
    symbol is not resolved (that needs sc-agent's grammars): only its file."""
    path, kind, detail = jev_definitions.split_location(location)
    try:
        target = (root / path).resolve()
        inside = root.resolve() in target.parents
        is_file = target.is_file()
        headings = _heading_texts(target.read_text(encoding="utf-8", errors="replace")) if kind == "heading" and is_file else set()
    except (OSError, ValueError, RuntimeError):
        return f"{path} cannot be read in the repository"
    if not inside:
        return f"{path} is outside the repository"
    if not is_file:
        return f"{path} does not exist in the repository"
    if kind == "heading" and detail.strip() not in headings:
        return f"{path} has no heading {detail!r}"
    return None


def definition_warnings(file: str, rows: list, root: pathlib.Path, index) -> list:
    """The warnings (never failures) of one definitions file: no attachment, an attachment to a record the Raptor index does not
    hold (``index`` is ``(repository, record ids)`` or None to skip), an attachment to a location that does not exist, a source
    path that does not exist."""
    out = []
    for row in rows:
        who = f"definition {row['iri']} ({row['term']!r})"
        if not row["attachments"]:
            out.append(_issue("warning", "DEFINITION.UNATTACHED", file, f"{who} has no attachment in the loaded files: no request carries it", definition=row["iri"]))
        for att in row["attachments"]:
            repository, _hash, record_id = att["record"].partition("#")
            if index is not None and (record_id not in index[1] or (index[0] is not None and repository != index[0])):
                out.append(_issue("warning", "DEFINITION.RECORD_UNKNOWN", file, f"{who} is attached to {att['record']}, which the Raptor index does not hold",
                                  definition=row["iri"], record=att["record"]))
            if att["location"] is not None:
                problem = location_problem(root, att["location"])
                if problem is not None:
                    out.append(_issue("warning", "DEFINITION.LOCATION_MISSING", file, f"{who} is attached to location {att['location']!r}: {problem}",
                                      definition=row["iri"], location=att["location"]))
        if not jev_definitions_source_is_iri(row["source"]):
            path = row["source"].partition("::")[0].partition("#")[0]
            try:
                present = (root / path).is_file()
            except OSError:  # a component too long for the file system is a source that does not exist
                present = False
            if not present:
                out.append(_issue("warning", "DEFINITION.SOURCE_MISSING", file, f"{who} has source {row['source']!r}: {path} does not exist in the repository",
                                  definition=row["iri"], source=row["source"]))
    return out


def jev_definitions_source_is_iri(source: str) -> bool:
    return bool(IRI_TEXT.fullmatch(source))


class DoctorScope:
    """What one doctor run has seen: the files checked, the issues, the questions by id, the definition rows by file."""

    def __init__(self):
        self.checked, self.issues, self.notes = [], [], []
        self.questions: dict = {}   # question IRI -> [tree files declaring it]
        self.definition_rows: list = []  # [(file, rows)]
        self.definition_attachments: list = []  # [(file, attachment rows)]


def _doctor_tree_json(scope: DoctorScope, path: str, raw: str, data) -> None:
    if isinstance(data, dict) and "nodes" in data:
        scope.checked.append({"kind": "quality tree", "path": path})
        parsed = parse_quality_tree(raw, path)
        if isinstance(parsed, Err):
            scope.issues.append(_error_issue(path, parsed.error))
    elif isinstance(data, dict) and data.get("schema") == "judge-jev/crosscheck-questions/1":
        scope.checked.append({"kind": "crosscheck questions", "path": path})
        parsed = crosscheck_questions(data, path)
        if isinstance(parsed, Err):
            scope.issues.append(_error_issue(path, parsed.error))
    elif isinstance(data, dict) and data.get("schema") == "judge-jev/implements-questions/1":
        scope.checked.append({"kind": "implements questions", "path": path})
        parsed = implements_questions(data, path)
        if isinstance(parsed, Err):
            scope.issues.append(_error_issue(path, parsed.error))
    elif isinstance(data, dict) and "questions" in data:
        scope.checked.append({"kind": "question set", "path": path})
        parsed = parse_question_set(data, f"question set {path}")
        if isinstance(parsed, Err):
            scope.issues.append(_error_issue(path, parsed.error))
    else:
        scope.checked.append({"kind": "unknown", "path": path})
        scope.issues.append(_issue("error", "INPUT.MALFORMED", path, f"{path} is JSON but neither a quality tree (it needs nodes) nor a question set (it needs questions)"))


def _doctor_json(scope: DoctorScope, path: str) -> None:
    raw = read_source(path, f"file {path}")
    if isinstance(raw, Err):
        scope.checked.append({"kind": "unknown", "path": path})
        return scope.issues.append(_error_issue(path, raw.error))
    data = decode_json(raw.value, path, f"file {path}")
    if isinstance(data, Err):
        scope.checked.append({"kind": "unknown", "path": path})
        return scope.issues.append(_error_issue(path, data.error))
    _doctor_tree_json(scope, path, raw.value, data.value)


def _doctor_tree_ttl(scope: DoctorScope, path: str) -> None:
    scope.checked.append({"kind": "quality tree", "path": path})
    module = _graph_module()
    if isinstance(module, Err):
        return scope.issues.append(_error_issue(path, module.error))
    graph = module.value
    loaded = graph.load_tree(path)
    checked = graph.validate_tree(loaded.value) if isinstance(loaded, Ok) else loaded
    if isinstance(checked, Err):
        return scope.issues.append(_error_issue(path, checked.error))
    by_id: dict = {}
    for row in loaded.value.store.query("PREFIX jj: <urn:judge-jev:ontology#> SELECT ?q ?id WHERE { ?q a jj:Question ; jj:id ?id }"):
        scope.questions.setdefault(row["q"].value, []).append(path)
        by_id.setdefault(row["id"].value, set()).add(row["q"].value)
    for qid, iris in sorted(by_id.items()):
        if len(iris) > 1:
            scope.issues.append(_issue("error", "QUESTIONS.DUPLICATE_ID", path, f"{path}: question id {qid!r} is used by {len(iris)} questions of one tree: "
                                       f"{', '.join(sorted(iris))}; a jj:id is unique within its tree", question_id=qid, iris=sorted(iris)))


def _doctor_definitions(scope: DoctorScope, path: str, root: pathlib.Path, index) -> None:
    scope.checked.append({"kind": "definitions", "path": path})
    got = load_definitions_file(path)
    if isinstance(got, Err):
        return scope.issues.append(_error_issue(path, got.error))
    rows = got.value[0]
    scope.definition_rows.append((path, rows))
    scope.definition_attachments.append((path, got.value[2]))


def _doctor_file(scope: DoctorScope, path: str, root: pathlib.Path, index) -> None:
    """One file, whatever it holds: an expected failure is an issue, and so is an unexpected one (never a traceback)."""
    name = pathlib.Path(path).name
    try:
        if name.endswith(".ttl"):
            if jev_definitions.is_definitions_file(name):
                _doctor_definitions(scope, path, root, index)
            else:
                _doctor_tree_ttl(scope, path)
        elif name.endswith(".json"):
            _doctor_json(scope, path)
        else:
            scope.checked.append({"kind": "unknown", "path": path})
            scope.issues.append(_issue("error", "VALIDATION.INPUT", path, f"{path} is not a .ttl or .json file: doctor checks trees, question sets and definitions files"))
    except Exception as exc:  # noqa: BLE001 - a typed issue beats a traceback; the rest of the scope is still checked
        scope.issues.append(_issue("error", "SCRIPT.INTERNAL", path, f"{type(exc).__name__}: {exc}"))


def doctor_scope_files(args) -> list:
    """The files of the scope, in order, each once: the shipped trees and question sets, the trees and definitions under
    ``<root>/.sc/judge-jev/`` (top level only) and the paths given as arguments (a directory is searched through all
    its subfolders except ``jev_definitions.SKIPPED_DIRS``)."""
    root = pathlib.Path(args.repository_root or ".")
    files = sorted(str(p) for p in QUESTIONS_DIR.iterdir() if p.is_file() and p.suffix in (".json", ".ttl"))
    for found in jev_definitions.scan(root / jev_definitions.DEFINITIONS_DIR, recursive=False):  # as quality's discover: top level only
        files += found
    for given in args.paths:
        p = pathlib.Path(given)
        if p.is_dir():
            for found in jev_definitions.scan(p):
                files += found
        else:
            files.append(given)
    seen, out = set(), []
    for f in files:
        key = os.path.abspath(f)
        if key not in seen:
            seen.add(key)
            out.append(f)
    return out


def cmd_doctor(args) -> Result[Any, ClientError]:
    """Check the repository scope and call nothing (no Jev, no key, no log): every tree, question set and definitions file
    against its model and shapes (errors, exit 2 with the report in ``data``), the question ids of the scope for
    duplicates (errors), and the warnings of ``definition_warnings`` (exit 0 when nothing else is wrong)."""
    root = pathlib.Path(args.repository_root or ".")
    scope = DoctorScope()
    index = None
    if args.index:
        loaded = load_json(args.index, "Raptor import index")
        parsed = parse_index(loaded.value, args.index) if isinstance(loaded, Ok) else loaded
        if isinstance(parsed, Err):
            scope.checked.append({"kind": "Raptor import index", "path": args.index})
            scope.issues.append(_error_issue(args.index, parsed.error))
        else:
            scope.checked.append({"kind": "Raptor import index", "path": args.index})
            records = {r["id"] for table in (parsed.value.requirements, parsed.value.decisions) for r in (table or [])}
            repository = (parsed.value.metadata or {}).get("repository")
            index = (repository if isinstance(repository, str) and repository else None, records)
    else:
        scope.notes.append({"code": "DOCTOR.INDEX_SKIPPED", "message": "no --index given: attachments were not checked against a Raptor index"})
    for path in doctor_scope_files(args):
        if not pathlib.Path(path).exists():
            scope.issues.append(_issue("error", "INPUT.MISSING", path, f"{path} does not exist"))
            continue
        _doctor_file(scope, path, root, index)
    if index is not None and index[0] is None and any(rows for _f, rows in scope.definition_rows):
        scope.issues.append(_issue("warning", "DEFINITION.REPOSITORY_UNKNOWN", args.index,
                                   "the Raptor index names no metadata.repository, so a record IRI is urn:raptor:repo:unknown#<id> and no attachment "
                                   "of these definitions can match: quality and compare-definition carry none of them"))
    built, problem = jev_definitions.build_set(scope.definition_rows, scope.definition_attachments)
    if problem is not None:
        scope.issues.append(_issue("error", problem.code, problem.file, problem.message))
    else:
        resolved = {d.iri: d for d in built.definitions}
        for file, rows in scope.definition_rows:
            combined = [{**row, "attachments": [{"record": record, "location": at}
                                                 for record, at in resolved[row["iri"]].attachments]} for row in rows]
            scope.issues.extend(definition_warnings(file, combined, root, index))
    if any(a["location"] is not None and "::" in a["location"] for _f, rows in scope.definition_attachments for a in rows):
        scope.notes.append({"code": "DOCTOR.SYMBOL_UNCHECKED", "message": "a path::Symbol location was checked for its file only: symbols resolve with sc-agent's grammars"})
    for question, files in sorted(scope.questions.items()):
        if len(files) > 1:  # one IRI declared in several files would merge silently in the store
            scope.issues.append(_issue("error", "QUESTIONS.DUPLICATE_IRI", None,
                                       f"question {question} is declared in {len(files)} tree files: {', '.join(files)}; a question IRI is declared in one file only",
                                       question=question, files=files))
    errors = [i for i in scope.issues if i["severity"] == "error"]
    warnings = [i for i in scope.issues if i["severity"] == "warning"]
    data = {"ok": not errors, "errors": errors, "warnings": warnings, "notes": scope.notes, "checked": scope.checked,
            "counts": {"files": len(scope.checked), "errors": len(errors), "warnings": len(warnings)}}
    if errors:
        first = errors[0]
        error = ClientError("DOCTOR.FAILED", f"{len(errors)} error(s) and {len(warnings)} warning(s); first: {first['code']}"
                           + (f" in {first['file']}" if first["file"] else "") + f": {_clip(first['message'])}",
                           action="Fix each error in data.errors (each names its file and the rule), then rerun doctor.")
        error.data = data
        return Err(error)
    return Ok({"success": True, "error": None, "data": data})


class _UsageError(Exception):
    pass


class _JsonArgumentParser(argparse.ArgumentParser):
    """Usage errors become a VALIDATION.INPUT envelope (exit 2) instead of argparse's text on stderr."""

    def error(self, message):  # argparse hook; never returns
        raise _UsageError(f"{self.prog}: {message}")


DEFINITIONS_HELP = ("a definitions file (Turtle, ADR-JEV-0008); repeat it for several. Default: every definitions.ttl and "
                    "*.definitions.ttl in <--repository-root>/.sc/judge-jev/ when there are any. A request carries the "
                    "definitions attached to its record (and location); with none attached it is exactly as without definitions")


def build_parser() -> argparse.ArgumentParser:
    p = _JsonArgumentParser(prog="jev_judge.py", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True, parser_class=_JsonArgumentParser)
    bt = sub.add_parser("batch", help="low layer: JSONL request lines in (stdin or --input), one JSONL result line per (item, candidate, repeat) out, logged")
    bt.add_argument("--input", default="-", help="request stream, one JSON object per line (assets/schemas/jev-batch-request.schema.json); - or omitted reads stdin")
    add_stream_options(bt)
    bt.add_argument("--anchors", default="", help="anchors.json")
    bt.add_argument("--gate", choices=("plan", "dev"), default="plan", help="default roles and request cap when a candidate carries no roles")
    bt.set_defaults(func=cmd_batch)
    q = sub.add_parser("quality", help="judge whether each named REQ, ADR or NFR is well written with its kind's decision tree, one Jev request per wave")
    for kind in ("req", "adr", "nfr"):
        q.add_argument(f"--{kind}", metavar="ID", action="append", default=[],
                       help=f"a {kind.upper()} record id; repeat it (and mix kinds) to judge several records under one run name")
    q.add_argument("--index", required=True, help="the Raptor import index (JSON written by Raptor's scripts/extract.py --output)")
    q.add_argument("--questions", default="", help="a decision-tree file (.json or .ttl) overriding the shipped assets/questions/quality-<kind>.json")
    q.add_argument("--dry-run", action="store_true", help="report each record's tree and composed wave-1 request (one per statement for a per-statement wave); call nothing")
    q.add_argument("--answers-file", default="", help="fixture answers keyed '<record>/<node>/r1', '<record>/<node>', '<node>' or '*'; no network")
    q.add_argument("--run-name", default="", help="run name carried by every log event; default a UTC timestamp")
    q.add_argument("--repository-root", default=".", help=REPO_ROOT_HELP)
    q.add_argument("--definitions", metavar="FILE", action="append", default=[], help=DEFINITIONS_HELP)
    q.set_defaults(func=cmd_quality)
    v = sub.add_parser("validate", help="check one input file with the model the other commands apply before their first Jev request; calls nothing, needs no key, writes no log")
    group = v.add_mutually_exclusive_group(required=True)
    group.add_argument("--tree", metavar="FILE", default=None, help="a quality decision tree (assets/questions/quality-<kind>.json or .ttl); - is stdin (JSON)")
    group.add_argument("--questions", metavar="FILE", default=None, help="a question set (assets/questions/plan.json); - is stdin")
    group.add_argument("--answers", metavar="FILE", default=None, help="an answers file (--answers-file); - is stdin")
    group.add_argument("--index", metavar="FILE", default=None, help="a Raptor import index (Raptor's scripts/extract.py --output); - is stdin")
    group.add_argument("--requests", metavar="FILE", default=None, help="a batch request stream (assets/schemas/jev-batch-request.schema.json); - is stdin")
    v.add_argument("--gate", choices=("plan", "dev"), default="plan", help="with --requests: the gate whose roles and request cap apply, as for batch")
    v.add_argument("--max-request-bytes", type=int, default=None, help="with --requests: refuse any request over this, as for batch")
    v.set_defaults(func=cmd_validate)
    cd = sub.add_parser("compare-definition", help="run the requests one or more candidate definitions reach without them and with them; report each answer's choice and confidence on both sides and whether they are material")
    for kind in ("req", "adr", "nfr"):
        cd.add_argument(f"--{kind}", metavar="ID", action="append", default=[], help=f"the {kind.upper()} record id to compare on (exactly one record in all)")
    cd.add_argument("--index", required=True, help="the Raptor import index (JSON written by Raptor's scripts/extract.py --output)")
    cd.add_argument("--definition", required=True, action="append", metavar="IRI", help="the IRI of a candidate definition; repeat it to compare several together. Each must be attached to the record (and to --location when given)")
    cd.add_argument("--definitions", metavar="FILE", action="append", default=[], help=DEFINITIONS_HELP)
    cd.add_argument("--location", default=None, help="the location the candidate is attached to together with the record (path, path#Heading or path::Symbol); omit for a record-only definition")
    cd.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD, help="the decision threshold: the candidates are material when an answer's choice flips or its confidence crosses it (default %s); recorded in the output and the log" % DEFAULT_THRESHOLD)
    cd.add_argument("--questions", default="", help="a decision-tree file overriding the shipped assets/questions/quality-<kind>.json")
    cd.add_argument("--dry-run", action="store_true", help="report the start-wave request of each arm, without and with the definitions; call nothing")
    cd.add_argument("--answers-file", default="", help="fixture answers keyed " + COMPARE_FIXTURE_KEYS + "; no network")
    cd.add_argument("--run-name", default="", help="run name of the compare event; the arms log as <run name>.without and <run name>.with; default a UTC timestamp")
    cd.add_argument("--repository-root", default=".", help=REPO_ROOT_HELP)
    cd.set_defaults(func=cmd_compare_definition)
    df = sub.add_parser("drift", help="compare records between two Raptor indexes: does each rewritten record still require exactly what the original required? one Jev request per record, plus controls")
    df.add_argument("--old-index", required=True, help="the Raptor import index of the original records")
    df.add_argument("--new-index", required=True, help="the Raptor import index of the rewritten records")
    for kind in ("req", "adr", "nfr"):
        df.add_argument(f"--{kind}", metavar="ID", action="append", default=[], help=f"a {kind.upper()} record id to compare; repeatable")
    df.add_argument("--changed", action="store_true", help="compare every record whose normative text differs between the indexes")
    df.add_argument("--controls", type=int, default=3, help="records that also get controls: the original against itself (must be no-drift) and with one obligation removed (must be drift); a failed control makes the run invalid (default 3)")
    df.add_argument("--question-set", choices=sorted(DRIFT_SETS), default=DRIFT_SET_DEFAULT, help="orthogonal (default): 13 yes/no questions in independent feature groups (obligations, strength, scope, conditions, values, verification) plus list questions for new measures and definitions; brief: material, adds, verification; sixteen: one narrow yes/no question per kind of change, list questions for new measures and definitions, and an only-rewording consistency check")
    df.add_argument("--form", choices=DRIFT_FORMS, default="diff", help="diff (default): send the original and a unified diff to the rewrite; full: send both texts whole")
    df.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD, help="an answer below this confidence makes its record uncertain (default %s)" % DEFAULT_THRESHOLD)
    df.add_argument("--dry-run", action="store_true", help="report the composed requests; call nothing")
    df.add_argument("--answers-file", default="", help="fixture answers keyed '<record>/drift', '<record>.ctl-same/drift', '<record>.ctl-drop-<n>/drift' or '*'; no network")
    df.add_argument("--run-name", default="", help="run name carried by every log event; default a UTC timestamp")
    df.add_argument("--repository-root", default=".", help=REPO_ROOT_HELP)
    df.set_defaults(func=cmd_drift)
    cc = sub.add_parser("crosscheck", help="compare one record against whole records or statements; report overlap and relation probabilities without a class")
    for kind in ("req", "adr", "nfr"):
        cc.add_argument(f"--{kind}", metavar="ID", action="append", default=[], help="record A (exactly one id across the three flags)")
    against = cc.add_mutually_exclusive_group(required=True)
    against.add_argument("--against", action="append", default=[], metavar="ID|ID.s<index>", help="a whole record B or any one of its statements; repeat for more Bs")
    against.add_argument("--against-all", action="store_true", help="every record in the index except A")
    cc.add_argument("--split", action="store_true", help="expand whole REQ/NFR Bs into all statements; ADR Bs stay whole; --against-all skips empty statement lists")
    cc.add_argument("--index", required=True, help="Raptor import index")
    cc.add_argument("--questions", default="", help="replace assets/questions/crosscheck.json with this question template")
    cc.add_argument("--per-request", type=int, default=8, help="maximum Bs per request (default 8)")
    cc.add_argument("--max-request-bytes", type=int, default=DEFAULT_MAX_REQUEST_BYTES, help="UTF-8 byte cap on each serialized request (default 24000); never truncates text")
    cc.add_argument("--dry-run", action="store_true", help="print pair/request counts and composed requests; send nothing")
    cc.add_argument("--answers-file", default="", help="fixture answers keyed '<A>/pack-<n>/r1', '<A>/pack-<n>', 'pack-<n>' or '*'; no network")
    cc.add_argument("--run-name", default="", help="run name carried by log events; default a UTC timestamp")
    cc.add_argument("--repository-root", default=".", help=REPO_ROOT_HELP)
    cc.set_defaults(func=cmd_crosscheck)
    im = sub.add_parser("implements", help="does the code a record points to meet each statement and implement each diagram edge? one yes/no request per item per run, three-run median gate")
    for kind in ("req", "adr", "nfr"):
        im.add_argument(f"--{kind}", metavar="ID", action="append", default=[], help=f"a {kind.upper()} record id; repeat it (and mix kinds) to check several records")
    im.add_argument("--index", default="", help="the Raptor JSON index snapshot: records and implementation_pointers (pass this or --db)")
    im.add_argument("--db", default="", help="the Raptor SQLite database snapshot: records and implementation_pointers (pass this or --index)")
    im.add_argument("--checkout", action="append", default=[], metavar="REPO_ID=PATH", help="the code checkout of a pointer's repository (its repo_id URN) at the review revision; repeat per repository")
    im.add_argument("--records-root", default="", help="the records repository Raptor's freshness check reads (default --repository-root)")
    im.add_argument("--raptor", default="", help="the raptor executable (default $RAPTOR_BIN, else raptor on PATH)")
    im.add_argument("--questions", default="", help="a question set overriding the shipped assets/questions/implements.json")
    im.add_argument("--runs", type=int, default=3, help="runs per item; the gate needs exactly 3 (default 3)")
    im.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD, help="gate threshold t (default %s); medians from t-0.05 pass, below t+0.05 flagged borderline" % DEFAULT_THRESHOLD)
    im.add_argument("--dry-run", action="store_true", help="run every preflight check and report each item's run-1 request; call nothing")
    im.add_argument("--answers-file", default="", help="fixture answers keyed '<item>/r<run>'; no network")
    im.add_argument("--run-name", default="", help="run name carried by every log event; default a UTC timestamp")
    im.add_argument("--repository-root", default=".", help=REPO_ROOT_HELP)
    im.set_defaults(func=cmd_implements)
    dr = sub.add_parser("doctor", help="check every tree, question set and definitions file of the repository scope; calls nothing, needs no key, writes no log")
    dr.add_argument("paths", nargs="*", metavar="PATH", help="more trees, question sets or definitions files, or folders of them, to check besides the shipped ones and those under .sc/judge-jev/")
    dr.add_argument("--index", default="", help="a Raptor import index: attachments to records it does not hold are warnings; without it that check is skipped and doctor says so")
    dr.add_argument("--repository-root", default=".", help="the repository: its .sc/judge-jev/ holds the trees and definitions, and attachment locations and source paths are relative to it (default .)")
    dr.set_defaults(func=cmd_doctor)
    for command in (bt, q, cd, df, cc, im):
        command.add_argument("--project", default=None, type=lambda value: value or None,
                             help="project/phase for live calls; otherwise sc-agent resolves SC_PROJECT or its configuration; no default")
    return p


def main(argv=None) -> int:
    """0 when the command ran (its outcome, negative or not, is in data); 2 when it could not; 130 on interrupt."""
    try:
        return _main(argv)
    except KeyboardInterrupt:
        emit(canceled_envelope())
        return CANCELED_EXIT


def _main(argv=None) -> int:
    bad = next((a for a in (sys.argv[1:] if argv is None else argv) if isinstance(a, str) and utf8_text(a) != a), None)
    if bad is not None:
        emit(ClientError("VALIDATION.INPUT", f"argument {utf8_text(bad)!r} is not valid UTF-8",
                        action="Pass ids, paths and names as UTF-8 text.").to_json())
        return 2
    try:
        args = build_parser().parse_args(argv)
    except _UsageError as exc:
        emit(ClientError("VALIDATION.INPUT", str(exc), action="Run 'jev_judge.py <subcommand> --help' for the accepted arguments.").to_json())
        return 2
    fmt = getattr(args, "format", "json")
    try:
        outcome = args.func(args)
    except ClientError as exc:
        emit(exc.to_json())
        return 2
    except Exception as exc:  # noqa: BLE001 - a JSON error object beats a traceback for the calling agent
        emit(ClientError("SCRIPT.INTERNAL", f"{type(exc).__name__}: {exc}",
                        action="Report this with the command line; check the JSON inputs against references/anchor-document.md.").to_json())
        return 2
    if isinstance(outcome, Err):
        emit(outcome.error.to_json())
        return 2
    if isinstance(outcome.value, StreamedResult):  # stdout already carried the result lines and nothing else
        failed = outcome.value.failed
        if not failed:
            return 0
        cause = next((line for line in failed if (line["error"] or {}).get("code") != "CANCELED"), failed[0])
        summary = {"success": False, "data": None, "error": cause["error"],
                   "unanswered": len(failed), "request_id": cause["request_id"]}
        sys.stderr.write(json.dumps(redact_sensitive(summary), sort_keys=True) + "\n")  # stdout stays pure result lines
        return 2
    emit(outcome.value, fmt)
    return 0


if __name__ == "__main__":
    try:
        utf8_stdio()
        code = main()
    except KeyboardInterrupt:  # between the imports and main's own handler
        emit(canceled_envelope())
        code = CANCELED_EXIT
    sys.exit(code)
