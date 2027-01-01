"""jev_store.py: judge-jev adapters for sc-agent's common session result tables.

Live result rows are shared with other tools. A 0.13.x install's own tables are copied into
those common tables the first time a newer install opens the database. Requests, answers and
models remain on sc-agent's session rows and are joined when a command reads its result back.
"""

from __future__ import annotations

import json
import pathlib
import sys
from typing import Any, Callable, Iterable, Mapping, Optional, Sequence

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import decidr_client  # noqa: E402
from decidr_client import ClientError  # noqa: E402
from jev_errors import redact_sensitive  # noqa: E402
from result import ROUTING_KEY, Err, Ok, Result  # noqa: E402

from sc_agent import judging
from sc_agent.judging import answer_choice

CROSSCHECK_RELATIONS = ("unrelated", "compatible", "A restricts B", "B restricts A", "both")


def crosscheck_text(record: dict) -> str:
    """The already-validated statement text shared by crosscheck requests and reports."""
    section = record["requirement_statement"]
    context = section.get("text", "")
    return "\n".join(([context] if context.strip() else []) + ["- " + x["text"] for x in section["statements"]])


def _value(record: Mapping[str, Any], *, run_id: str | None = None) -> Result[Any, ClientError]:
    if record["ok"]:
        return Ok(record["value"])
    error = record["error"]
    if isinstance(error, ClientError):
        return Err(error)
    if run_id is not None and isinstance(error, Mapping) and error.get("id") == "log.sqlite_value":
        return _mismatch(run_id, ValueError(error.get("message", "invalid stored SQLite value")))
    return Err(decidr_client.wheel_error(error))


def open_tables() -> Result[Any, ClientError]:
    """Open the common result tables and migrate this app's 0.13.x rows once."""
    return _value(decidr_client.open_results("judge_jev_"))


def _safe_json(value: Any) -> Any:
    return redact_sensitive(decidr_client.json_answers(value))


# --------------------------------------------------------------------------- #
# writing
# --------------------------------------------------------------------------- #
def insert_result(database: Any, run_id: str, seq: int, row: Mapping[str, Any],
                  sessions: Sequence[tuple[str, str]]) -> Result[Any, ClientError]:
    """Write one verdict and its ordered session references to the common tables."""
    values = {"repeat": 1, **row, "sessions": sessions}
    values["detail"] = _safe_json(row.get("detail") or {})
    for name in ("path", "error"):
        if row.get(name) is not None:
            values[name] = _safe_json(row[name])
    return _value(judging.insert_result(database, run_id, seq, values), run_id=run_id)


def insert_run(database: Any, run_id: str, identity: Mapping[str, str], status: str,
               summary: Mapping[str, Any]) -> Result[Any, ClientError]:
    """Write the final status and summary to the common result tables."""
    return _value(judging.insert_run(database, run_id, identity, status, _safe_json(summary)), run_id=run_id)


# --------------------------------------------------------------------------- #
# reading
# --------------------------------------------------------------------------- #
def _mismatch(run_id: str, exc: Exception) -> Result[Any, ClientError]:
    return Err(ClientError("INPUT.RUN_MISMATCH", f"the stored rows of run {run_id} do not match its sessions: {type(exc).__name__}: {exc}",
                           action="Rerun the command once, then pass its new run_id."))


def read_run(run_id: str) -> Result[dict, ClientError]:
    """Read this command's common result rows and join their session answers in input order."""
    try:
        return _read_run(run_id)
    except (KeyError, TypeError, ValueError) as exc:
        return _mismatch(run_id, exc)


def _read_run(run_id: str) -> Result[dict, ClientError]:
    opened = open_tables()
    if isinstance(opened, Err):
        return opened
    found = _value(judging.read_runs(opened.value, "judge-jev", run_id=run_id), run_id=run_id)
    if isinstance(found, Err):
        return found
    if not found.value:
        other = _value(opened.value.query("SELECT mode FROM runs WHERE run_id = ?", [run_id]), run_id=run_id)
        if isinstance(other, Err):
            return other
        if other.value:
            return Ok({"command": other.value[0][0], "status": None, "summary": None, "results": []})
        return Err(ClientError("INPUT.RUN_MISSING", f"no run {run_id} in the session database",
                               action="Pass the run_id a live judge-jev command printed, under the same SC_AGENT_HOME."))
    run, = found.value
    session_ids = [session["session_id"] for row in run["results"] for session in row["sessions"]]
    asked = _value(decidr_client.sessions_for(session_ids), run_id=run_id)
    if isinstance(asked, Err):
        return asked
    results = []
    for row in run["results"]:
        sessions = []
        for used in row["sessions"]:
            session = asked.value[used["session_id"]]
            sessions.append({"role": used["role"], "session_id": used["session_id"], "request": session["request"],
                             "answers": session["answers"], "model": session["model_answered"]})
        results.append({**row, "sessions": sessions})
    return Ok({"command": run["mode"], "status": run["status"], "summary": run["summary"], "results": results})


def complete_run(run_id: str, command: str) -> Result[dict, ClientError]:
    """``read_run`` of a run of ``command`` that ended complete; a failed, canceled or incomplete run is not a verdict."""
    read = read_run(run_id)
    if isinstance(read, Err):
        return read
    if read.value["command"] != command:
        return Err(ClientError("INPUT.RUN_COMMAND", f"run {run_id} is a {read.value['command']} run, not a {command} run",
                               action=f"Pass the run_id of a {command} run."))
    if read.value["status"] != "complete":
        cause = (read.value["summary"] or {}).get("error")
        why = f" ({cause['code']}: {cause['message']})" if cause else ""
        return Err(ClientError("INPUT.RUN_FAILED", f"run {run_id} is {read.value['status'] or 'incomplete'}{why}; a run that did not complete is not a verdict",
                               action="Rerun the command once, then pass its new run_id."))
    return read


def answer_reason(questions: Mapping[str, Any], answers: Mapping[str, Any], routing: Sequence[str] = ()) -> list:
    """The reason of one request: every question with its id, text, Jev's choice, the chosen option's criterion (which
    carries its fix hint) and confidence; then, for an answer with option probabilities, ``probabilities`` and the strongest
    option Jev did not choose (``runner_up``: its name, probability and criterion; None when no other option has any
    probability). A low confidence is Jev torn between its choice and the runner-up. A routing-only question
    (REQ-JEV-0226) is marked ``routing: true``."""
    out = []
    for qid, question in questions.items():
        choice, confidence = answer_choice(answers[qid])
        criteria = question["criteria"]
        entry = {"id": qid, "text": question["instructions"], "choice": choice, "criterion": criteria.get(choice, ""), "confidence": confidence}
        probabilities = getattr(answers[qid], "probabilities", None)
        if probabilities is not None:
            others = sorted(((p, option) for option, p in probabilities.items() if option != choice), key=lambda pair: (-pair[0], pair[1]))
            entry["probabilities"] = dict(probabilities)
            entry["runner_up"] = ({"choice": others[0][1], "probability": others[0][0], "criterion": criteria.get(others[0][1], "")}
                                  if others and others[0][0] > 0 else None)
        if qid in routing:
            entry[ROUTING_KEY] = True
        out.append(entry)
    return out


def crosscheck_entry(item: str, pair: Mapping[str, Any], answers: Mapping[str, Any]) -> dict:
    """One pair of a crosscheck: ``pair`` names B and the question prefix its two answers have in the packed request."""
    return {"item": item, "partner": pair["partner"], "statement_index": pair["statement_index"], "statement": pair["statement"],
            "overlap_p": answers[pair["question"] + "_restates"].probabilities["yes"],
            "relation": dict(answers[pair["question"] + "_relation"].probabilities)}


# --------------------------------------------------------------------------- #
# a command's own rows
# --------------------------------------------------------------------------- #
def walk_row(result: Mapping[str, Any], record_iri: str, rule_ranks: Sequence[int], attempts: int) -> dict:
    """The row of one judged record: ``result`` (an entry of the ``quality`` output) without what the session rows hold."""
    waves = [{**{k: v for k, v in wave.items() if k not in ("reason", "models")}, "rule_rank": rank,
              "routing": sorted({a["id"] for r in wave["reason"] for a in r.get("answers", [r]) if a.get(ROUTING_KEY)})}
             for wave, rank in zip(result["waves"], rule_ranks)]
    refs = {k: v for k, v in result.items() if k not in ("verdict", "path", "waves")}
    return {"item_id": result["record"]["id"], "questions_id": result["tree"]["id"], "questions_sha256": result["tree"]["sha256"],
            "attempts": attempts, "path": result["path"], "verdict": result["verdict"],
            "detail": {"refs": refs, "record_iri": record_iri, "waves": waves}}


def walk_result(row: Mapping[str, Any]) -> dict:
    """The ``quality`` output entry ``walk_row`` was made from; the reasons are rebuilt from the session rows, their
    questions in the order sc-agent stores them (by id). Raises when the row and its sessions disagree."""
    sessions, waves = iter(row["sessions"]), []
    for stored in row["detail"]["waves"]:
        wave = {k: v for k, v in stored.items() if k not in ("routing", "rule_rank")}
        used = [next(sessions) for _ in wave.get("request_ids") or [wave["request_id"]]]
        reasons = [answer_reason(s["request"]["questions"], s["answers"], stored["routing"]) for s in used]
        if wave.get("per") == "statement":
            wave["reason"] = [{"statement": json.loads(s["request"]["state"]["item"]["text"])["statement"], "answers": reason}
                              for s, reason in zip(used, reasons)]
        else:
            wave["reason"], = reasons
        waves.append({**wave, "models": sorted({s["model"] for s in used if s["model"]})})
    if next(sessions, None) is not None:
        raise ValueError(f"{row['item_id']} has a session of no request")
    return {**row["detail"]["refs"], "verdict": row["verdict"], "path": row["path"], "waves": waves}


def crosscheck_output(summary: Mapping[str, Any], run_id: Optional[str], entries: list, models: Iterable[str]) -> dict:
    """The output of ``crosscheck``, live or read back."""
    named = sorted(models)
    return {"success": True, "error": None, "data": {**summary, "run_id": run_id, "entries": entries,
                                                     "model": named[0] if len(named) == 1 else None, "models": named}}


def _read_back(run_id: str, command: str, output: Callable[[dict], Any]) -> Result[Any, ClientError]:
    """``output(run)`` of a complete run; stored rows that do not fit their sessions are a typed error, never a crash."""
    try:
        read = complete_run(run_id, command)
        if isinstance(read, Err):
            return read
        return Ok(output(read.value))
    except Exception as exc:
        return _mismatch(run_id, exc)


def quality_results(run_id: str) -> Result[tuple[dict, set], ClientError]:
    """``({record id: quality output entry}, the session ids its answers are from)`` of a complete ``quality`` run."""
    return _read_back(run_id, "quality", lambda run: (
        {row["item_id"]: walk_result(row) for row in run["results"]},
        {s["session_id"] for row in run["results"] for s in row["sessions"]}))


def crosscheck_result(run_id: str) -> Result[dict, ClientError]:
    """The output of a complete ``crosscheck`` run."""
    def output(run: dict) -> dict:
        entries, models = [], set()
        for row in run["results"]:
            session, = row["sessions"]
            entries.append(crosscheck_entry(row["item_id"], row["detail"], session["answers"]))
            models |= {session["model"]} if session["model"] else set()
        return crosscheck_output(run["summary"], run_id, entries, models)

    return _read_back(run_id, "crosscheck", output)
