"""Common result tables in the sc-decidr session database (one per computer, every repository and phase).

One row per run (its command is the ``mode`` of the wheel's own ``runs`` row), one per verdict, one per request a verdict used. The tables are append-only. Jev's answers,
the request and the answering model stay in the wheel's session rows and are read through ``session_id``.
Only live runs are recorded. A run without a ``result_runs`` row never finished.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Optional

import decidr_client
from sc_agent import judging
from decidr_client import ClientError
from result import Err, Ok, Result


@dataclass
class RunRecord:
    """What one command records, under the wheel's own repository and project names: ``results`` hold verdict fields plus error, detail and sessions [(session_id, role)]."""

    run_id: str
    repo: str
    project: str
    results: list = field(default_factory=list)
    summary: dict = field(default_factory=dict)


def open_tables() -> Result[Any, ClientError]:
    opened = decidr_client.open_results("plan_anchor_")
    return Ok(opened["value"]) if opened["ok"] else Err(opened["error"])


def _checked(answer: dict) -> Result[Any, ClientError]:
    return Ok(answer["value"]) if answer["ok"] else Err(decidr_client.wheel_error(answer["error"]))


def insert_run(store: Any, record: RunRecord, status: str) -> Result[Any, ClientError]:
    """Write a run and its verdicts in one transaction through the shared store."""
    results = decidr_client.redact_sensitive(decidr_client.json_answers(record.results))
    summary = decidr_client.redact_sensitive(decidr_client.json_answers(record.summary))
    return _checked(judging.insert_run(store, record.run_id, {"repo": record.repo, "project": record.project},
                                       status, summary, results))


def load_runs(store: Any, *, command: str, run_id: Optional[str] = None, repos: tuple = (), projects: tuple = ()) -> Result[list, ClientError]:
    """Finished, non-canceled runs of this command, in finish order."""
    found = _checked(judging.read_runs(store, "plan-anchor", run_id=run_id, mode=command, repos=repos, projects=projects))
    if isinstance(found, Err):
        return found
    runs = []
    for run in found.value:
        if run["status"] is None or run["status"] == "canceled":
            continue
        rows = [{key: value for key, value in row.items() if key not in ("run_id", "seq", "questions_id", "path")}
                for row in run["results"]]
        runs.append({key: (rows if key == "results" else value) for key, value in run.items() if key != "mode"})
    return Ok(runs)


def answers_by_role(run: dict) -> Result[None, ClientError]:
    """Add ``answers`` to every result of a loaded run: {role: {question id: typed answer}}, and
    ``model_answered`` to every session, from the session rows."""
    found = decidr_client.sessions_for(s["session_id"] for r in run["results"] for s in r["sessions"])
    if not found["ok"]:
        return Err(found["error"])
    for r in run["results"]:
        r["answers"] = {s["role"]: found["value"][s["session_id"]]["answers"] for s in r["sessions"]}
        for s in r["sessions"]:
            s["model_answered"] = found["value"][s["session_id"]]["model_answered"]
    return Ok(None)


def finished_run(store: Any, run_id: str, command: str) -> Result[dict, ClientError]:
    """One finished run by id."""
    found = load_runs(store, command=command, run_id=run_id)
    if isinstance(found, Err):
        return found
    if not found.value:
        return Err(ClientError("RUNS.NONE", f"no finished `{command}` run {run_id!r}",
                               action=f"Pass the run_id that `{command}` printed. An interrupted run has no verdicts."))
    return Ok(found.value[0])


def read_finished(run_id: str, command: str, *, answers: bool = False, check=None) -> Result[dict, ClientError]:
    """Open the tables, read one run and optionally load its session answers."""
    store = open_tables()
    found = store if isinstance(store, Err) else finished_run(store.value, run_id, command)
    if isinstance(found, Err):
        return found
    if check and (error := check(found.value)) is not None:
        return Err(error)
    if answers and isinstance(added := answers_by_role(found.value), Err):
        return added
    return found


def judged_run(run: dict) -> dict:
    """A loaded `judge` run in the shape `judge` prints: its facts (gate, item, summary, ...) and one row per anchor."""
    models = [s.get("model_answered") for r in run["results"] for s in r["sessions"]]
    results = [{**r["detail"], "anchor_id": r["anchor_id"], "verdict": r["verdict"], "min_confidence": r["min_confidence"],
                "leaning": r["leaning"], "error": r["error"],
                "answers": {**r.get("answers", {}).get("first", {}), **r.get("answers", {}).get("triage", {})}}
               for r in run["results"]]
    return {**run["summary"], "run_id": run["run_id"], "repo": run["repo"], "project": run["project"],
            "model_answered": models[-1] if models else None, "results": results}


def traced_run(run: dict) -> dict:
    """A loaded `trace` run as the trace document change_report.py renders: its facts, one cell per record and anchor,
    and one overlap entry per statement compared (None when the trace ran with --no-overlap)."""
    cells, overlap = [], []
    for r in run["results"]:
        session = r["sessions"][0]["session_id"] if r["sessions"] else None
        answers = r["answers"].get("first", {})
        if r["candidate_id"] == "overlap":
            answer = answers[r["detail"]["question_id"]]
            overlap.append({"item": r["item_id"], "partner": r["detail"]["partner"], "statement_index": r["detail"]["statement_index"],
                            "statement": r["detail"]["statement"], "choice": answer.choice, "confidence": answer.confidence,
                            "session_id": session, "class": r["verdict"]})
            if r["verdict"] == "duplicate":
                overlap[-1]["action"] = "correct"
            continue
        cell = {"record": r["item_id"], "anchor": r["anchor_id"], "class": r["verdict"], "request_id": r["detail"]["request_id"]}
        cell.update({"error": r["error"]} if r["error"] else
                    {"p_yes": r["detail"]["p_yes"], "session_id": session, "answers": {
                        q: {k: v for k, v in a.items() if k != "type"} for q, a in decidr_client.json_answers(answers).items()}})
        cells.append(cell)
    used = [s for r in run["results"] for s in r["sessions"]]
    return {**run["summary"], "cells": cells, "overlap": None if run["summary"]["actions"] is None else overlap,
            "session_ids": list(dict.fromkeys(s["session_id"] for s in used)),
            "model_answered": sorted({s["model_answered"] for s in used if s["model_answered"]})}
