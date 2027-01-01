# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pyyaml>=5.1",
#   "sc-decidr==0.6.5",
# ]
# ///
"""The confidence gate over repeated ``quality`` runs of identical record text.

``jev_gate.py [--threshold 0.6] RUN_ID [RUN_ID ...]`` reads one or more
``jev_judge.py quality --no-cache`` runs of the same records from judge-jev's tables (``run_id`` is in each run's
output) and prints one JSON envelope. For every gate answer it takes the middle (median) confidence across the
runs. A record passes when its verdict is ``yes`` in more than half of the runs and
no gating answer's median is below the borderline band (threshold - 0.05; see Borderline below). Answers whose id starts
with ``d_`` are diagnostic and never gate. Answers marked ``routing: true`` (a routing-only question, declared by the
tree's ``routing`` list or ``jj:routing true``, such as ``obligations``; REQ-JEV-0226) are reported with their
confidence as evidence and ``gating: false``, but are never gating answers, never the lowest gating answer and never a
low-confidence failure.

Borderline (REQ-JEV-0226): with threshold t, a gating median m with t - 0.05 <= m < t + 0.05 passes the confidence
check (even below t) and is flagged ``borderline: true`` for a human look; m < t - 0.05 fails confidence. The band is
decided on exact decimals of the unrounded median and threshold (``Decimal(repr(x))``), so 0.55 at t = 0.6 is in the
band and 0.65 is not. A borderline flag is informational: it never fails a record, and never repairs a failing
verdict or an incomparable record. Routing-only and diagnostic answers are never borderline.

Every gate answer carries its median and the original choice, criterion, confidence
and runner-up from each run. Missing reason fields are null, not inferred.

Runs are comparable only on identical text: a record whose statements differ
between runs, or that is missing from a run, is reported with ``comparable: false``
and does not pass. A gate answer that only some runs asked (a later wave that runs
only for some answers, such as ``joined_by`` after ``obligations`` 2+) is scored over
the runs that asked it, carries ``asked`` (how many did), and gates only when more
than half of the runs asked it; otherwise it is listed with ``gating: false``. Exit 0 whenever the gate was computed (failing records
included); exit 2 with the typed error envelope when a run cannot be used, or when two of the runs share an answer (``quality``
without ``--no-cache`` may answer from the cache; the same run_id twice): that is one measurement, not two.

Calls no Jev and needs no key.
"""

from __future__ import annotations

import json
import statistics
import sys
from collections import Counter
from decimal import Decimal

from result import DEFAULT_THRESHOLD, ROUTING_KEY, Err, Parser, Usage, dependency_exit, run_main
_no_client = None
try:
    import jev_store
except ImportError as _exc:
    if __name__ != "__main__":
        raise
    _no_client = _exc  # reported after the arguments are read, so --help works without the wheel

SCRIPT = "jev_gate.py"
BORDERLINE_BAND = Decimal("0.05")  # half-width of the borderline band around the threshold (REQ-JEV-0226)


def failure(code: str, message: str, action: str) -> int:
    envelope = {"success": False, "data": None,
                "error": {"code": code, "message": message, "recoverable": False, "suggested_action": action}}
    print(json.dumps(envelope, indent=2, sort_keys=True, ensure_ascii=False))
    return 2


def gate_answers(result: dict) -> dict:
    """``{(statement index or 0, question id): (choice, confidence, statement text, answer)}`` for one record's gate
    answers; ``answer`` is the reason entry, which holds ``probabilities`` and ``runner_up`` when the run reported them."""
    found = {}
    for wave in result.get("waves") or []:
        for reason in wave.get("reason") or []:
            if "answers" in reason:
                statement = reason.get("statement") or {}
                for answer in reason["answers"]:
                    if not str(answer["id"]).startswith("d_"):
                        found[(statement.get("index"), answer["id"])] = (
                            answer["choice"], float(answer["confidence"]), statement.get("text"), answer)
            elif "id" in reason and not str(reason["id"]).startswith("d_"):
                found[(0, reason["id"])] = (reason["choice"], float(reason["confidence"]), None, reason)
    return found


def runner_up(entries: list, choice: str):
    """The option Jev most nearly chose instead of ``choice``, across the runs' reason entries: its name, the median of
    its probability and its criterion. None when a run reported no probabilities or no other option has any."""
    tables = [entry.get("probabilities") for entry in entries]
    if not tables or not all(isinstance(table, dict) and table for table in tables):
        return None
    options = sorted(set().union(*(set(table) for table in tables)) - {choice})
    medians = {option: round(statistics.median(float(table.get(option, 0.0)) for table in tables), 4) for option in options}
    if not medians:
        return None
    best = min(medians, key=lambda option: (-medians[option], option))
    if medians[best] <= 0:
        return None
    criterion = next((entry["runner_up"].get("criterion") for entry in entries
                      if isinstance(entry.get("runner_up"), dict) and entry["runner_up"].get("choice") == best), None)
    return {"choice": best, "probability": medians[best], "criterion": criterion}


def exact(value: float) -> Decimal:
    """``value`` as the exact decimal it was written as (its shortest repr), so band edges are not float artefacts."""
    return Decimal(repr(float(value)))


def band(threshold: float) -> tuple[Decimal, Decimal]:
    """The borderline band ``[lower, upper)`` around ``threshold``."""
    t = exact(threshold)
    return t - BORDERLINE_BAND, t + BORDERLINE_BAND


def gate(runs: list, threshold: float) -> dict:
    """The gate over ``runs``: each is ``{record id: quality result}`` for one run."""
    lower, upper = band(threshold)
    edges = {"lower": float(lower), "upper": float(upper)}
    ids = sorted(set().union(*(set(run) for run in runs)))
    records = []
    for record_id in ids:
        present = [run[record_id] for run in runs if record_id in run]
        answers = [gate_answers(result) for result in present]
        verdicts = [result.get("verdict") for result in present]
        kind = (present[0].get("record") or {}).get("kind")
        keys = set().union(*(set(found) for found in answers))
        # comparable: every run present, and every answer any two runs share judged the same statement text
        comparable = len(present) == len(runs) and all(
            len({found[key][2] for found in answers if key in found}) == 1 for key in keys)
        low, all_answers, lowest, lowest_exact, borderline = [], [], None, None, []
        for key in sorted(keys, key=lambda k: (k[0] or 0, k[1])) if comparable else []:
            asking = [found for found in answers if key in found]  # a later wave may ask a key in some runs only
            routing = any(found[key][3].get(ROUTING_KEY) is True for found in asking)
            gating = len(asking) * 2 > len(runs) and not routing
            confidences = [found[key][1] for found in asking]
            measured = exact(statistics.median(confidences))  # classified unrounded; reported to 4 places
            median = round(statistics.median(confidences), 4)
            choice = Counter(found[key][0] for found in asking).most_common(1)[0][0]
            originals = [found[key][3] for found in asking]
            criterion = next((item.get("criterion") for item in originals
                              if item.get("choice") == choice and item.get("criterion") is not None), None)
            per_run = []
            for item in originals:
                alternative = item.get("runner_up")
                per_run.append({"choice": item.get("choice"), "criterion": item.get("criterion"),
                                "confidence": item.get("confidence"),
                                "runner_up": {key: alternative.get(key) for key in ("choice", "probability", "criterion")}
                                if isinstance(alternative, dict) else None})
            entry = {"statement": key[0] or None, "question": key[1], "choice": choice, "criterion": criterion,
                     "median": median, "confidences": confidences, "runs": per_run,
                     "runner_up": runner_up(originals, choice), "asked": len(asking), "gating": gating,
                     "borderline": False}
            if routing:
                entry[ROUTING_KEY] = True
            all_answers.append(entry)
            if not gating:
                continue
            if lowest_exact is None or measured < lowest_exact:
                lowest, lowest_exact = entry, measured
            if measured < lower:
                low.append(entry)
            elif measured < upper:
                entry.update({"borderline": True, "human_review": True, "threshold": threshold, "band": edges})
                borderline.append(entry)
        yes = sum(1 for verdict in verdicts if verdict == "yes")
        passed = comparable and yes * 2 > len(runs) and not low
        records.append({"id": record_id, "kind": kind, "pass": passed, "comparable": comparable,
                        "verdicts": verdicts, "lowest": lowest, "low": low, "answers": all_answers,
                        "borderline": bool(borderline), "borderline_answers": borderline})
    return {"threshold": threshold, "band": edges, "runs": len(runs),
            "passed": sum(1 for record in records if record["pass"]),
            "failed": sum(1 for record in records if not record["pass"]),
            "records": records}


def main() -> int:
    parser = Parser(prog=SCRIPT, description="Median confidence gate over repeated quality runs of identical text.")
    parser.add_argument("runs", nargs="+", metavar="RUN_ID", help="the run_id of each quality run of the same records")
    parser.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD,
                        help=f"confidence threshold t (default {DEFAULT_THRESHOLD}); medians from t-0.05 up to t+0.05 "
                             "pass flagged borderline, below t-0.05 fail")
    try:
        args = parser.parse_args()
    except Usage as exc:
        return failure("VALIDATION.INPUT", f"{SCRIPT}: {exc}", f"Run '{SCRIPT} --help'.")
    if not 0.0 <= args.threshold <= 1.0:
        return failure("VALIDATION.INPUT", f"{SCRIPT}: --threshold must be between 0 and 1", f"Run '{SCRIPT} --help'.")
    if _no_client is not None:
        dependency_exit("DEPENDENCY.SC_DECIDR", _no_client, "sc-decidr==0.6.5")
    runs, asked = [], set()
    for run_id in args.runs:
        loaded = jev_store.quality_results(run_id)
        if isinstance(loaded, Err):
            return failure(loaded.error.code, loaded.error.message, loaded.error.action)
        results, sessions = loaded.value
        if asked & sessions:
            return failure("INPUT.RUN_REPEATED", f"run {run_id} holds answers of an earlier run given here, so its scores are not a new measurement",
                           "Repeat each run with quality --no-cache, so that Jev is asked again, and pass each run_id once.")
        asked |= sessions
        runs.append(results)
    print(json.dumps({"success": True, "data": gate(runs, args.threshold), "error": None},
                     indent=2, sort_keys=True, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(run_main(main))
