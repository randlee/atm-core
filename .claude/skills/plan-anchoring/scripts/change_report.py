#!/usr/bin/env python3
"""Change report: every change a planning round made to anchors and plan items, with scores before and after.

The owner reads it after fast iteration and the drift review (references/change-report.md). It reads only
local files, git and the tracker; it never calls Jev.

Inputs
  --anchors A          anchors.json now; the baseline is ``git show <baseline-rev>:<A>``
  --baseline-rev REV   the commit holding anchors.json before the round
  --plan-dir P         the plan folder (default: the folder holding A); its runs are read from the session database
  --repo R             the repository of the runs, needed when several repositories have runs in the phase
  --gate plan|dev      which runs to read (default plan): ``<gate>-*.json``; dry and fixture runs are skipped
  --item ID            limit to these items (repeatable; default every item with a run)
  --fixture-checks F   ``check-fixtures`` outputs, oldest first (repeatable): first and last per anchor
  --tuning-result F    tournament ``result_vars.json`` files, oldest first (repeatable)
  --drift-file F       the drift review JSON (assets/schemas/drift-review.schema.json)
  --trace RUN_ID       instead of the above: render a `jev_judge.py trace` run from the session database as
                       DIR/<name>.html with one panel per record, anchor and coloured cell in DIR/<name>/ (templates/trace-panel.xhtml.j2,
                       page templates/trace-report.html.j2); --anchors and --baseline-rev are then not used
  --fields P,...       with --trace: show only these record/anchor field paths (RECORD_FIELDS, ANCHOR_PANEL_FIELDS)
  --proposals P        with --trace: record-cleanup proposals (references/record-cleanup.md) as numbered panels on a
                       third tab, "Proposed fixes", with the totals if all are approved, the cross-reference and
                       disagreements between proposals, the owner's decisions, dropped proposals, and the items with no
                       proposal (data.uncovered); a conflict cell or duplicate counts as covered only by a change that
                       deletes text; the tab header shows conflicts and duplicate pairs -> deletions (data.deletions)
  --guidance-url U     with --trace: the Correcting duplicates link (default: the installed references/record-trace.md)
                       Every --trace report lists the red and yellow cells and duplicates with no annotation carrying git
                       history (data.unannotated_cells)
  --out DIR            writes DIR/<name>.html, the sidecar DIR/<name>.json, one XHTML panel per unit in DIR/<name>/
                       and the JSON sources in DIR/<name>/sources/ (default DIR: reports_dir from the settings)
  --name N             default YYYYMMDD-HHMMSS-<kind>-<subject>, kind change, trace or cleanup
                       (references/html-reporting-guidelines.md)

Item text before the round is the version judged by the item's first run: for bd plans the
``bd history`` entry at or before that run; for an item the tracker does not hold, the run's item file as committed then.

Rendering: each panel is one sc-compose render of templates/<kind>-panel.xhtml.j2 (strict); the page is one
render of templates/change-report.html.j2, which receives only top-level arrays and the rendered panels. Only
the word-diff fragments are built here (escaped text inside <del>/<ins>).

Output: one JSON envelope ``{success, data, error}`` on stdout. Exit 0 when the report was written, 2 with a
typed error (VALIDATION.INPUT, SCRIPT.IO, GIT.BASELINE, DRIFT.INVALID, RUNS.NONE, PROPOSALS.INVALID, PROPOSALS.NOT_READY,
PROPOSALS.DROPPED_UNABSORBED, DEPENDENCY.SC_COMPOSE, RENDER.FAILED,
SETTINGS.*, SCRIPT.INTERNAL), 130 on interrupt.
"""

from __future__ import annotations

import argparse
import datetime
import difflib
import html
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple
import urllib.parse

sys.path.insert(0, str(Path(__file__).resolve().parent))
from result import Err, JsonArgumentParser, Ok, Result, ToolError, UsageError, err, record_statements, run_main  # noqa: E402

TRACKER = "bd"
SKILL_DIR = Path(__file__).resolve().parent.parent
TEMPLATES = SKILL_DIR / "templates"
DRIFT_SCHEMA = "plan-anchoring/drift-review/1"
REPORT_SCHEMA = "plan-anchoring/change-report/1"
TRACE_QUESTION_ORDER = ("relates", "serves", "exceeds", "conflicts")
TRACE_DETAIL = ("exceeds", "conflicts")
DRIFT_REVIEW_SCHEMA = json.loads((SKILL_DIR / "assets" / "schemas" / "drift-review.schema.json").read_text(encoding="utf-8"))
DRIFT_PROPERTIES = DRIFT_REVIEW_SCHEMA["properties"]
DRIFT_ROW_PROPERTIES = {key: value["items"]["properties"] for key, value in DRIFT_PROPERTIES.items()
                        if isinstance(value, dict) and value.get("type") == "array"}
SEVERITIES = tuple(DRIFT_ROW_PROPERTIES["findings"]["severity"]["enum"])
FINDING_STATUSES = tuple(DRIFT_ROW_PROPERTIES["findings"]["status"]["enum"])
ANCHOR_FIELDS = ("statement", "scope", "status", "kind", "quote", "deterministic_check")
ITEM_FIELDS = ("title", "description", "acceptance_criteria", "design")
ERROR_EXIT = 2
TIMEOUT = 120

Runner = Callable[[List[str], Path], Tuple[int, str, str]]


def run_command(argv: List[str], cwd: Path) -> Tuple[int, str, str]:
    """Run ``argv`` in ``cwd``; (exit code, stdout, stderr). A missing program is exit 127."""
    try:
        proc = subprocess.run(argv, cwd=str(cwd), capture_output=True, text=True, encoding="utf-8",
                              errors="replace", stdin=subprocess.DEVNULL, timeout=TIMEOUT, check=False)
    except FileNotFoundError as exc:
        return 127, "", str(exc)
    except subprocess.TimeoutExpired:
        return 124, "", f"{argv[0]} timed out after {TIMEOUT}s"
    return proc.returncode, proc.stdout, proc.stderr


# ---------------------------------------------------------------- small helpers


def read_json(path: Path, what: str) -> Result[Any, ToolError]:
    try:
        return Ok(json.loads(path.read_text(encoding="utf-8")))
    except FileNotFoundError:
        return err("SCRIPT.IO", f"{what} {path} does not exist", "Pass an existing file.")
    except (OSError, UnicodeError) as exc:
        return err("SCRIPT.IO", f"{what} {path} could not be read: {type(exc).__name__}", "Make it a readable UTF-8 file.")
    except json.JSONDecodeError as exc:
        return err("SCRIPT.IO", f"{what} {path} is not valid JSON: {exc.msg} (line {exc.lineno})", "Fix or regenerate the file.")


def when(text: Any) -> Optional[datetime.datetime]:
    """An ISO-8601 time as an aware UTC datetime (``Z``, offsets and 1-9 fraction digits accepted); None if not one."""
    if not isinstance(text, str) or not text:
        return None
    s = text.strip().replace("Z", "+00:00")
    s = re.sub(r"(\.\d{6})\d+", r"\1", s)
    s = re.sub(r"\.(\d{1,5})(?=[+-]|$)", lambda m: "." + m.group(1).ljust(6, "0"), s)
    try:
        value = datetime.datetime.fromisoformat(s)
    except ValueError:
        return None
    return value if value.tzinfo else value.replace(tzinfo=datetime.timezone.utc)


def natural(text: str) -> list:
    return [int(p) if p.isdigit() else p for p in re.split(r"(\d+)", text)]


def dom_id(prefix: str, value: str) -> str:
    return prefix + "-" + re.sub(r"[^A-Za-z0-9._-]", "_", value)


def issue_url(template: Optional[str], ident: Optional[str]) -> str:
    """The link for a tracker id, or "" (plain text) when no template is set."""
    if not template or not ident:
        return ""
    return template.replace("{id}", urllib.parse.quote(str(ident), safe=""))


E = html.escape


def word_diff(a: str, b: str) -> str:
    """Escaped ``b`` with removed words in <del> and added words in <ins>."""
    x, y = re.findall(r"\S+|\s+", a or ""), re.findall(r"\S+|\s+", b or "")
    out = []
    for op, i1, i2, j1, j2 in difflib.SequenceMatcher(None, x, y, autojunk=False).get_opcodes():
        if op == "equal":
            out.append(E("".join(x[i1:i2])))
            continue
        if i2 > i1:
            out.append("<del>" + E("".join(x[i1:i2])) + "</del>")
        if j2 > j1:
            out.append("<ins>" + E("".join(y[j1:j2])) + "</ins>")
    return "".join(out)


def line_diff(a: str, b: str) -> str:
    """Line diff: unchanged lines, word diffs of replaced lines, removed and added lines; escaped."""
    x, y = (a or "").splitlines(), (b or "").splitlines()
    rows = []
    for op, i1, i2, j1, j2 in difflib.SequenceMatcher(None, x, y, autojunk=False).get_opcodes():
        if op == "equal":
            rows += [f'<div class="eq">{E(line)}</div>' for line in x[i1:i2]]
        elif op == "replace" and i2 - i1 == j2 - j1:
            rows += [f'<div class="ch">{word_diff(p, q)}</div>' for p, q in zip(x[i1:i2], y[j1:j2])]
        else:
            rows += [f'<div class="rm">- {E(line)}</div>' for line in x[i1:i2]]
            rows += [f'<div class="ad">+ {E(line)}</div>' for line in y[j1:j2]]
    return "".join(rows)


# ---------------------------------------------------------------- drift review


def _need_str(obj: dict, key: str, where: str, allow_empty: bool = False) -> Optional[str]:
    value = obj.get(key)
    if not isinstance(value, str) or (not allow_empty and not value.strip()):
        return f"{where}.{key} must be a {'string' if allow_empty else 'non-empty string'}"
    return None


def drift_problems(doc: Any) -> List[str]:
    """Every way ``doc`` breaks assets/schemas/drift-review.schema.json (empty when it conforms)."""
    if not isinstance(doc, dict):
        return ["the drift review must be a JSON object"]
    problems = []
    known = set(DRIFT_PROPERTIES)
    problems += [f"unknown top-level key {k!r}" for k in sorted(set(doc) - known)]
    if doc.get("schema") != DRIFT_SCHEMA:
        problems.append(f"schema must be {DRIFT_SCHEMA!r}")
    for key in ("reviewed_at", "compared", "not_reviewed"):
        if key in doc and not isinstance(doc[key], str):
            problems.append(f"{key} must be a string")
    shapes = {key: tuple(properties) for key, properties in DRIFT_ROW_PROPERTIES.items()}
    for key, fields in shapes.items():
        rows = doc.get(key)
        if not isinstance(rows, list):
            problems.append(f"{key} must be an array")
            continue
        for n, row in enumerate(rows):
            where = f"{key}[{n}]"
            if not isinstance(row, dict):
                problems.append(f"{where} must be an object")
                continue
            problems += [f"{where} has unknown key {k!r}" for k in sorted(set(row) - set(fields))]
            for name in fields:
                if name == "authority":
                    auth = row.get("authority")
                    if not isinstance(auth, dict) or set(auth) - {"ref", "quote"}:
                        problems.append(f"{where}.authority must be an object with ref and quote")
                        continue
                    problems += [p for p in (_need_str(auth, "ref", where + ".authority"),
                                             _need_str(auth, "quote", where + ".authority")) if p]
                elif name == "fix_note":
                    p = _need_str(row, name, where, allow_empty=True)
                    if p:
                        problems.append(p)
                    elif row.get("status") in FINDING_STATUSES[1:] and not row["fix_note"].strip():
                        problems.append(f"{where}.fix_note must say what was done when status is {row['status']}")
                else:
                    p = _need_str(row, name, where)
                    if p:
                        problems.append(p)
            if key == "findings":
                if row.get("severity") not in SEVERITIES:
                    problems.append(f"{where}.severity must be one of {', '.join(SEVERITIES)}")
                if row.get("status") not in FINDING_STATUSES:
                    problems.append(f"{where}.status must be one of {', '.join(FINDING_STATUSES)}")
    if isinstance(doc.get("findings"), list):
        ids = [f.get("id") for f in doc["findings"] if isinstance(f, dict)]
        problems += [f"findings id {i!r} is not unique" for i in sorted({i for i in ids if ids.count(i) > 1}, key=str)]
    return problems


def load_drift(path: Path) -> Result[dict, ToolError]:
    doc = read_json(path, "drift review")
    if isinstance(doc, Err):
        return doc
    problems = drift_problems(doc.value)
    if problems:
        return err("DRIFT.INVALID", f"{path} does not match the drift-review schema: " + "; ".join(problems[:10]),
                   "Fix the drift review JSON (assets/schemas/drift-review.schema.json).", data={"problems": problems})
    return Ok(doc.value)


# ---------------------------------------------------------------- anchors


def git_toplevel(start: Path, run: Runner) -> Result[Path, ToolError]:
    code, out, errout = run(["git", "rev-parse", "--show-toplevel"], start)
    if code != 0:
        return err("GIT.BASELINE", f"{start} is not inside a git repository ({errout.strip()[-300:]})",
                   "The change report compares against a git revision; run it inside the repository.")
    return Ok(Path(out.strip()))


def baseline_anchors(anchors: Path, rev: str, run: Runner) -> Result[dict, ToolError]:
    code, out, errout = run(["git", "show", f"{rev}:./{anchors.name}"], anchors.parent)
    if code != 0:
        return err("GIT.BASELINE", f"git show {rev}:{anchors.name} failed: {errout.strip()[-300:]}",
                   "Pass --baseline-rev naming a commit that holds this anchors.json.")
    try:
        doc = json.loads(out)
    except json.JSONDecodeError as exc:
        return err("GIT.BASELINE", f"{anchors.name} at {rev} is not valid JSON: {exc.msg}", "Pick another baseline commit.")
    return Ok(doc)


def by_id(doc: Any) -> Dict[str, dict]:
    rows = doc.get("anchors") if isinstance(doc, dict) else None
    return {a["id"]: a for a in rows or [] if isinstance(a, dict) and isinstance(a.get("id"), str)}


def fixture_checks(paths: Sequence[Path]) -> Result[List[Dict[str, List[dict]]], ToolError]:
    """Per file, the check-fixtures checks grouped by anchor."""
    out = []
    for path in paths:
        doc = read_json(path, "fixture check")
        if isinstance(doc, Err):
            return doc
        checks = ((doc.value.get("data") or {}).get("checks") if isinstance(doc.value, dict) else None)
        if not isinstance(checks, list):
            return err("SCRIPT.IO", f"{path} holds no data.checks list", "Pass the JSON stdout of check-fixtures.")
        grouped: Dict[str, List[dict]] = {}
        for c in checks:
            if isinstance(c, dict) and c.get("anchor_id"):
                grouped.setdefault(c["anchor_id"], []).append(c)
        out.append(grouped)
    return Ok(out)


def tuning_results(paths: Sequence[Path]) -> Result[Dict[str, List[dict]], ToolError]:
    """Per anchor, every tournament in the given order: default-question score and tuned score."""
    out: Dict[str, List[dict]] = {}
    for path in paths:
        doc = read_json(path, "tuning result")
        if isinstance(doc, Err):
            return doc
        data = doc.value.get("data") if isinstance(doc.value, dict) else None
        table = data.get("acceptance_table") if isinstance(data, dict) else None
        if not isinstance(table, list):
            return err("SCRIPT.IO", f"{path} holds no data.acceptance_table", "Pass a tournament's result_vars.json.")
        aid = None
        oracle = path.parent / "oracle.frozen.json"
        if oracle.is_file():
            o = read_json(oracle, "frozen oracle")
            if isinstance(o, Ok) and isinstance(o.value, dict):
                aid = o.value.get("anchor_id")
        for event in ((data.get("tuning_history_after") or {}).get("events") or []):
            aid = aid or ((event.get("authority") or {}).get("anchor_id") if isinstance(event, dict) else None)
        if not aid:
            return err("SCRIPT.IO", f"{path} does not name its anchor (no oracle.frozen.json beside it)",
                       "Pass result_vars.json from inside its tournament folder.")
        score = data.get("semantic_score") or {}
        out.setdefault(aid, []).append({
            "source": path.as_posix(), "accepted": bool(data.get("accepted")), "total": len(table),
            "default": sum(1 for c in table if isinstance(c, dict) and c.get("baseline_exact")),
            "tuned": score.get("stable_cases") if data.get("accepted") else None,
        })
    return Ok(out)


def _fx(checks: List[dict]) -> str:
    return f"{sum(1 for c in checks if c.get('expected_ok'))}/{len(checks)}" if checks else "-"


def _exclusions(rec: dict) -> Dict[str, str]:
    rows = rec.get("exclude") or []
    return {str(x.get("item")): str(x.get("reason") or "") for x in rows if isinstance(x, dict)}


def anchor_unit(aid: str, old: dict, new: dict, checks: List[Dict[str, List[dict]]],
                tuning: Dict[str, List[dict]], template: Optional[str]) -> dict:
    changes = []
    for key in ANCHOR_FIELDS:
        a, b = old.get(key), new.get(key)
        if (a or "") != (b or ""):
            changes.append({"field": key, "before": a or "", "after": b or "", "html": word_diff(str(a or ""), str(b or ""))})
    for key in ("pass", "fail"):
        a = " | ".join((old.get("fixtures") or {}).get(key) or [])
        b = " | ".join((new.get("fixtures") or {}).get(key) or [])
        if a != b:
            changes.append({"field": f"fixture {key}", "before": a, "after": b, "html": word_diff(a, b)})
    ex0, ex1 = _exclusions(old), _exclusions(new)
    exclusions = [{"item": i, "item_url": issue_url(template, i), "reason": r, "added": i not in ex0}
                  for i, r in sorted(ex1.items(), key=lambda kv: natural(kv[0]))]
    removed = [{"item": i, "item_url": issue_url(template, i), "reason": r}
               for i, r in sorted(ex0.items(), key=lambda kv: natural(kv[0])) if i not in ex1]
    seen = len(old.get("history") or [])
    history = []
    for event in (new.get("history") or [])[seen:]:
        if not isinstance(event, dict):
            continue
        detail = {k: v for k, v in event.items() if k not in ("at", "event")}
        history.append({"at": str(event.get("at", "")), "event": str(event.get("event", "")),
                        "detail": "; ".join(f"{k}: {v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)}"
                                            for k, v in sorted(detail.items()))})
    present = [g[aid] for g in checks if aid in g]
    tours = tuning.get(aid, [])
    accepted = [t for t in tours if t["accepted"]]
    first, last = (tours[0] if tours else None), (accepted[-1] if accepted else None)
    bead = (new.get("beads") or old.get("beads") or {}).get("anchor")
    unit = {
        "id": aid, "dom": dom_id("anchor", aid), "bead": bead or "", "bead_url": issue_url(template, bead),
        "status": str(new.get("status") or "absent"), "status_before": str(old.get("status") or "absent"),
        "version_before": str(old.get("version", "-")), "version_now": str(new.get("version", "-")),
        "statement": new.get("statement") or old.get("statement") or "", "quote": new.get("quote") or old.get("quote") or "",
        "changes": changes, "exclusions": exclusions, "removed_exclusions": removed, "history": history,
        "fixtures_before": _fx(present[0]) if present else "-", "fixtures_after": _fx(present[-1]) if present else "-",
        "tuning": tours,
        "questions_default": f"{first['default']}/{first['total']}" if first else "-",
        "questions_tuned": (f"{last['tuned']}/{last['total']}" if last else ("not accepted" if tours else "-")),
    }
    return unit


def select_anchors(old: Dict[str, dict], new: Dict[str, dict]) -> List[str]:
    """Anchors locked before or now, plus any whose record changed since the baseline."""
    keep = []
    for aid in set(old) | set(new):
        o, n = old.get(aid, {}), new.get(aid, {})
        if "locked" in (o.get("status"), n.get("status")) or o != n:
            keep.append(aid)
    return sorted(keep, key=natural)


# ---------------------------------------------------------------- runs and item text


def score(run: dict) -> dict:
    s = run.get("summary") or {}
    counts = s.get("counts") or {}
    total = sum(v for v in counts.values() if isinstance(v, int))
    applicable = total - counts.get("not_applicable", 0) - counts.get("excluded", 0)
    satisfied = counts.get("satisfied", 0)
    return {
        "run_id": str(run.get("run_id", "")), "created_at": str(run.get("created_at", "")),
        "pass": bool(s.get("pass")), "status": "pass" if s.get("pass") else "fail",
        "score": f"{satisfied}/{applicable}", "failing": [str(x) for x in s.get("failing") or []],
        "excluded": [{"anchor_id": str(x.get("anchor_id", "")), "reason": str(x.get("reason", ""))}
                     for x in s.get("excluded") or [] if isinstance(x, dict)],
    }


def load_runs(repo: str, project: str, gate: str, items: Sequence[str], *, guessed: bool) -> Result[Dict[str, List[dict]], ToolError]:
    """Finished `judge` runs of ``gate`` in one phase per item id, oldest first; ``repo`` is needed when several
    repositories have runs in a phase of that name. A ``guessed`` phase without any run is an error."""
    import anchor_store  # needs the sc-decidr wheel; --verify-repair does not

    store = anchor_store.open_tables()
    found = store if isinstance(store, Err) else anchor_store.load_runs(
        store.value, command="judge", repos=(repo,) if repo else (), projects=(project,))
    if isinstance(found, Err):
        return err(found.error.code, found.error.message, found.error.action)
    if guessed and not found.value:
        return err("RUNS.NONE", f"no finished judge run found for phase {project!r}, a name guessed from the folder because anchors.json has no `plan`",
                   "Add `plan`, the phase the runs were recorded under, to anchors.json.")
    repos = sorted({r["repo"] for r in found.value})
    if len(repos) > 1:
        return err("VALIDATION.INPUT", f"phase {project!r} has runs in several repositories: {', '.join(repos)}", "Pass --repo with one of them.")
    grouped: Dict[str, List[dict]] = {}
    for run in (anchor_store.judged_run(r) for r in found.value if "item" in r["summary"]):
        item = run["item"]["id"]
        if run["gate"] == gate and (not items or item in items):
            grouped.setdefault(item, []).append(run)
    return Ok(grouped)


def _pick(entries: List[Tuple[datetime.datetime, Any]], at: Optional[datetime.datetime]) -> Any:
    """The latest entry at or before ``at``; the earliest when none is."""
    entries = sorted(entries, key=lambda e: e[0])
    if not entries:
        return None
    before = [e for e in entries if at is not None and e[0] <= at]
    return (before[-1] if before else entries[0])[1]


def _show(item: str, root: Path, run: Runner) -> Optional[dict]:
    code, out, _ = run([TRACKER, "show", item, "--json"], root)
    if code != 0:
        return None
    try:
        doc = json.loads(out)
    except json.JSONDecodeError:
        return None
    doc = doc[0] if isinstance(doc, list) and doc else doc
    return doc if isinstance(doc, dict) and doc.get("id") == item else None


def show_current_items(items: Sequence[str], root: Path, run: Runner) -> Dict[str, dict]:
    """Current items are empty; item_text then reads each item alone."""
    if not items:
        return {}
    return {}

def tracker_before(item: str, at: Optional[datetime.datetime], root: Path, run: Runner) -> Optional[dict]:
    """The item as ``bd history`` recorded it at or before ``at``."""
    code, out, _ = run(["bd", "history", item, "--json"], root)
    if code != 0:
        return None
    try:
        rows = json.loads(out)
    except json.JSONDecodeError:
        return None
    entries = [(when(h.get("CommitDate")), h["Issue"]) for h in rows if isinstance(h, dict) and isinstance(h.get("Issue"), dict)]
    return _pick([e for e in entries if e[0] is not None], at)

def file_before(path: Path, at: Optional[datetime.datetime], root: Path, run: Runner) -> Optional[str]:
    """``path`` as committed at or before ``at`` (the earliest commit when none is)."""
    try:
        rel = path.resolve().relative_to(root.resolve()).as_posix()
    except ValueError:
        return None
    code, out, _ = run(["git", "log", "--format=%H%x09%cI", "--", rel], root)
    if code != 0:
        return None
    commits = [(when(s), h) for h, _, s in (line.partition("\t") for line in out.splitlines()) if when(s) is not None]
    sha = _pick(commits, at)
    if sha is None:
        return None
    code, out, _ = run(["git", "show", f"{sha}:{rel}"], root)
    return out if code == 0 else None


def item_text(item: str, first: dict, root: Path, run: Runner, current_items: Optional[Dict[str, dict]] = None) -> dict:
    """Before and now for each changed item field, and where the text came from."""
    at = when(first.get("created_at"))
    now = (current_items or {}).get(item) or _show(item, root, run)
    if now is not None:
        before = tracker_before(item, at, root, run)
        if before is None:
            return {"source": f"{TRACKER} show (no earlier version found)", "fields": [], "note":
                    f"No {TRACKER} version of {item} from before its first run was found; only the current text is known."}
        fields = []
        for key in ITEM_FIELDS:
            a, b = str(before.get(key) or ""), str(now.get(key) or "")
            if a != b:
                fields.append({"field": key, "before": a, "after": b,
                               "html": word_diff(a, b) if key == "title" else line_diff(a, b)})
        return {"source": TRACKER, "fields": fields, "title": str(now.get("title") or ""), "note": ""}
    source = str((first.get("item") or {}).get("source") or "")
    path = Path(source) if source else None
    if path is None or not path.is_file():
        return {"source": "none", "fields": [], "note":
                f"{item} is not a {TRACKER} issue and its first run names no item file that still exists; text changes unknown."}
    try:
        current = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return {"source": "none", "fields": [], "note": f"{source} could not be read; text changes unknown."}
    before = file_before(path, at, root, run)
    if before is None:
        return {"source": source, "fields": [], "note": f"{source} has no committed version; text changes unknown."}
    fields = [] if before == current else [{"field": "item text", "before": before, "after": current,
                                             "html": line_diff(before, current)}]
    return {"source": source, "fields": fields, "note": ""}


def cached_tracker_history(run: Runner) -> Runner:
    """Read each command at most once during a report."""
    cached = {}

    def read(argv: List[str], cwd: Path) -> Tuple[int, str, str]:
        key = (str(cwd), tuple(argv))
        if key not in cached:
            cached[key] = run(argv, cwd)
        return cached[key]

    return read


def item_unit(item: str, runs: List[dict], root: Path, run: Runner, template: Optional[str],
              current_items: Optional[Dict[str, dict]] = None) -> dict:
    first, last = score(runs[0]), score(runs[-1])
    text = item_text(item, runs[0], root, run, current_items)
    title = text.get("title") or str((runs[-1].get("item") or {}).get("title") or "") or item
    before_excluded = {x["anchor_id"] for x in first["excluded"]}
    return {
        "id": item, "dom": dom_id("item", item), "url": issue_url(template, item), "title": title,
        "status": last["status"], "first": first, "last": last, "runs": len(runs),
        "trail": [score(r) for r in runs],
        "exclusions": [dict(x, added=x["anchor_id"] not in before_excluded,
                            anchor_dom=dom_id("anchor", x["anchor_id"])) for x in last["excluded"]],
        "text_source": text["source"], "text_note": text["note"], "changes": text["fields"],
    }


# ---------------------------------------------------------------- rendering


def strip_html(unit: Any) -> Any:
    """The unit without its pre-rendered diff fragments (Copy JSON and the sidecar carry the texts instead)."""
    if isinstance(unit, dict):
        return {k: strip_html(v) for k, v in unit.items() if k not in ("html", "dom", "anchor_dom")}
    if isinstance(unit, list):
        return [strip_html(v) for v in unit]
    return unit


def item_context(u: dict) -> str:
    f, l = u["first"], u["last"]
    lines = [f"Plan item {u['id']}: {u['title']}",
             f"Gate {f['status'].upper()} {f['score']} -> {l['status'].upper()} {l['score']} over {u['runs']} runs.",
             f"Failing at first run: {', '.join(f['failing']) or 'none'}.",
             f"Failing now: {', '.join(l['failing']) or 'none'}."]
    lines += [f"Excluded {x['anchor_id']}: {x['reason']}" for x in u["exclusions"]]
    lines.append(f"Changed fields: {', '.join(c['field'] for c in u['changes']) or 'none'}.")
    if u["text_note"]:
        lines.append(u["text_note"])
    return "\n".join(lines)


def anchor_context(u: dict) -> str:
    lines = [f"Anchor {u['id']} ({u['status_before']} v{u['version_before']} -> {u['status']} v{u['version_now']})",
             f"Statement: {u['statement']}", f"Quote: {u['quote']}",
             f"Fixture checks: {u['fixtures_before']} -> {u['fixtures_after']}.",
             f"Questions: default {u['questions_default']} -> tuned {u['questions_tuned']} oracle cases."]
    lines += [f"Changed {c['field']}: {c['before']!r} -> {c['after']!r}" for c in u["changes"]]
    lines += [f"Excluded for {x['item']}: {x['reason']}" for x in u["exclusions"]]
    lines += [f"{h['at']} {h['event']}: {h['detail']}" for h in u["history"]]
    return "\n".join(lines)


def drift_context(d: dict) -> str:
    lines = ["Drift review" + (f" ({d['reviewed_at']})" if d.get("reviewed_at") else "")]
    for f in d["findings"]:
        lines.append(f"{f['id']} [{f['severity']}, {f['status']}] {f['location']}: {f['what_changed']} "
                     f"Authority {f['authority']['ref']}: \"{f['authority']['quote']}\". Fix: {f['suggested_fix']}"
                     + (f" Done: {f['fix_note']}" if f["fix_note"] else ""))
    return "\n".join(lines)


def copy_json(value: Any) -> str:
    """A panel's Copy JSON: its data without diff fragments, and item texts left to the sidecar (they are large)."""
    data = strip_html(value)
    if isinstance(data, dict) and "changes" in data and "trail" in data:
        data["changes"] = [{"field": c["field"], "before_chars": len(c["before"]), "after_chars": len(c["after"])}
                           for c in data["changes"]]
    return json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False)


def item_vars(u: dict) -> dict:
    f, l = u["first"], u["last"]
    return {
        "id": u["id"], "dom": u["dom"], "url": u["url"], "title": u["title"], "status": u["status"], "runs": u["runs"],
        "before_status": f["status"], "before_score": f["score"], "before_failing": ", ".join(f["failing"]),
        "after_status": l["status"], "after_score": l["score"], "after_failing": ", ".join(l["failing"]),
        "trail": [dict(t, failing=", ".join(t["failing"])) for t in u["trail"]],
        "exclusions": u["exclusions"], "changes": u["changes"], "text_source": u["text_source"],
        "text_note": u["text_note"], "copy_json": copy_json(u), "context_text": item_context(u),
    }


def anchor_vars(u: dict) -> dict:
    return dict({k: v for k, v in u.items()}, copy_json=copy_json(u), context_text=anchor_context(u))


def drift_vars(d: dict) -> dict:
    findings = [dict(f, authority_ref=f["authority"]["ref"], authority_quote=f["authority"]["quote"],
                     pill={"open": "fail", "fixed": "pass", "reverted": "pass", "owner_decision": "drift"}[f["status"]],
                     severity_pill="fail" if f["severity"] == "material" else "info")
                for f in d["findings"]]
    return {"dom": "drift-review", "reviewed_at": d.get("reviewed_at", ""), "compared": d.get("compared", ""),
            "not_reviewed": d.get("not_reviewed", ""), "findings": findings,
            "acceptable_choices": d["acceptable_choices"], "confirmations": d["confirmations"],
            "open_count": sum(1 for f in d["findings"] if f["status"] == "open"),
            "copy_json": json.dumps(d, indent=2, sort_keys=True, ensure_ascii=False), "context_text": drift_context(d)}


def find_sc_compose() -> Result[str, ToolError]:
    binary = shutil.which("sc-compose")
    if binary is None:
        return err("DEPENDENCY.SC_COMPOSE", "sc-compose is not on PATH; the report is rendered with it",
                   "Install sc-compose 1.10.1 or newer and put it on PATH (references/installation-and-troubleshooting.md).")
    return Ok(binary)


def render(binary: str, template: str, variables: dict, out: Path, scratch: Path, run: Runner) -> Result[str, ToolError]:
    """One strict, render-checked sc-compose render of templates/<template> into ``out``; its text."""
    var_file = scratch / (out.name + ".vars.json")
    var_file.write_text(json.dumps(variables, ensure_ascii=False), encoding="utf-8")
    code, _, errout = run([binary, "render", "--root", str(TEMPLATES), "--file", str(TEMPLATES / template),
                           "--var-file", str(var_file), "--strict", "--check-render", "--output", str(out)],
               scratch)  # sc-compose keeps its log in the working folder: the scratch folder, never the skill
    if code != 0:
        return err("RENDER.FAILED", f"sc-compose could not render {template} (exit {code}): {errout.strip()[-1500:]}",
                   "Fix the template or the variables named above; rerun.")
    try:
        return Ok(out.read_text(encoding="utf-8"))
    except (OSError, UnicodeError) as exc:
        return err("SCRIPT.IO", f"{out} could not be read back: {type(exc).__name__}", "Check the --out folder.")


def overall_status(items: List[dict], drift: Optional[dict]) -> str:
    if any(u["status"] != "pass" for u in items):
        return "FAIL"
    if drift and any(f["status"] == "open" for f in drift["findings"]):
        return "DRIFT"
    return "PASS"


# ---------------------------------------------------------------- trace report


def load_trace(run_id: str) -> Result[dict, ToolError]:
    """The trace document of one finished `trace` run, from the session database."""
    import anchor_store

    found = anchor_store.read_finished(run_id, "trace", answers=True, check=lambda run:
        anchor_store.ClientError("RUNS.NONE", f"trace run {run_id!r} failed before it had a result",
                                 action="Rerun `jev_judge.py trace`.") if "schema" not in run["summary"] else None)
    if isinstance(found, Err):
        return err(found.error.code, found.error.message, found.error.action)
    return Ok(anchor_store.traced_run(found.value))


# Which fields a panel shows, with human labels, in reading order: (label, dotted path[, style]). A client passes its own
# list, or --fields to keep only some paths. Raptor should own this rendering long term (references/record-trace.md).
RECORD_FIELDS = (("Statements", "statements"), ("Requirement", "requirement_statement.text"), ("Context", "context.text"),
                 ("Problem", "context.problem_statement"), ("Decision", "decision.text"), ("Key principles", "decision.key_principles"),
                 ("Rationale", "rationale"), ("Acceptance criteria", "success_criteria.acceptance_criteria"),
                 ("Positive consequences", "consequences.positive"), ("Negative consequences", "consequences.negative"),
                 ("Related", "dependencies.related"), ("Superseded by", "superseded_by"))
ANCHOR_PANEL_FIELDS = (("Statement", "statement", "statement"), ("Owner said", "quote", "quote"), ("Scope", "scope"),
                 ("Deterministic check", "deterministic_check"), ("Kind", "kind"), ("Stated by", "stated_by"), ("Stated on", "stated_at"))
PAIR_FIELDS = {"statements", "decision.text"}  # a duplicate pair panel shows each record's statements, or an ADR's decision
MODALS = {"Must": "MUST", "MustNot": "MUST NOT", "Shall": "SHALL", "ShallNot": "SHALL NOT", "Should": "SHOULD", "May": "MAY"}


def _texts(value: Any) -> List[str]:
    """Plain text of a Raptor value: a string, the `text` (or id/name) of an object, each element of a list."""
    if isinstance(value, list):
        return [t for v in value for t in _texts(v)]
    if isinstance(value, dict):
        value = value.get("text") or value.get("id") or value.get("name")
    return [str(value)] if value not in (None, "") else []


def field_blocks(obj: dict, fields: Sequence[tuple], keep: Optional[set] = None) -> List[dict]:
    """The one field-list -> panel-blocks seam: each listed, non-empty field as a heading and its text (a list if several)."""
    out = []
    for label, path, *style in fields:
        if keep and path not in keep:
            continue
        value: Any = obj
        for part in path.split("."):
            value = value.get(part) if isinstance(value, dict) else None
        items = _texts(value)
        if items:
            out.append({"heading": label, "items": items, "list": len(items) > 1, "style": style[0] if style else ""})
    return out


def short_repo(record: dict) -> str:
    return str(record.get("repository", "")).replace("urn:raptor:repo:", "")


def _dump(value: Any) -> str:
    return json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False)


def trace_record_vars(record: dict, keep: Optional[set] = None) -> dict:
    raptor = record.get("raptor") or {}
    blocks = field_blocks(dict(raptor, statements=record_statements(record, MODALS)), RECORD_FIELDS, keep)
    blocks += [{"heading": "Raptor import problems", "items": [f"line {d.get('line', '')}: {d.get('message', '')}" for d in record["diagnostics"]],
                "list": True}] if record.get("diagnostics") else []
    meta = [record.get("kind"), short_repo(record), raptor.get("status"), raptor.get("version") and f"version {raptor['version']}"]
    return {"dom": dom_id("rec", record["id"]), "title": " ".join(filter(None, [record["id"], raptor.get("title")])),
            "subtitle": " · ".join(str(m) for m in meta if m), "blocks": blocks, "copy_json": _dump(record)}


def trace_anchor_vars(anchor: dict, keep: Optional[set] = None) -> dict:
    return {"dom": dom_id("anc", anchor["id"]), "title": anchor["id"], "blocks": field_blocks(anchor, ANCHOR_PANEL_FIELDS, keep),
            "copy_json": _dump(anchor)}


ANNOTATION_NOTE = "written by the anchor-cleanup-proposer agent, not Jev"
ANNOTATION_AUTHOR = "anchor-cleanup-proposer"
ANNOTATION_SHAPE = ("[{record, anchor | duplicate, clauses, what, remedy, jev_disputed, "
                    "provenance: [{record, statement, commit, date, summary}], stale: {record, statement, reason}, no_provenance}]")


def _strings(obj: Any, keys: Sequence[str]) -> bool:
    return isinstance(obj, dict) and all(isinstance(obj.get(k), str) for k in keys)


def merge_annotations(t: dict, rows: Any) -> Result[List[str], ToolError]:
    """Merge the anchor-cleanup-proposer annotations into the trace in memory: cells by record and anchor (exceeds and
    conflicts only), duplicates by ``<item>/<partner>/<statement_index>`` (duplicate and possible only). Returns the
    warnings for annotations that name nothing they can merge into."""
    if not isinstance(rows, list):
        return err("ANNOTATIONS.INVALID", f"annotations must be a JSON array of {ANNOTATION_SHAPE}", "Fix the annotations file.")
    cells = {(c["record"], c["anchor"]): c for c in t["cells"]}
    dups = {dup_key(o): o for o in t.get("overlap") or []}
    warnings = []
    for n, row in enumerate(rows, start=1):
        cell = _strings(row, ("record", "anchor")) and "duplicate" not in row
        dup = isinstance(row, dict) and isinstance(row.get("duplicate"), str) and "record" not in row and "anchor" not in row
        if not (cell or dup) or not _str_list(row.get("clauses", [])) or not _strings(dict(row, what=row.get("what", ""), remedy=row.get("remedy", "")), ("what", "remedy")) \
                or not isinstance(row.get("jev_disputed", False), bool) or not isinstance(row.get("provenance", []), list) \
                or not all(_strings(x, ("record", "statement", "commit", "date", "summary")) for x in row.get("provenance", [])) \
                or row.get("stale") is not None and not _strings(row["stale"], ("record", "statement", "reason")) \
                or not isinstance(row.get("no_provenance", ""), str):
            return err("ANNOTATIONS.INVALID", f"annotation {n} must match {ANNOTATION_SHAPE}: record and anchor (a cell) or "
                       "duplicate (a key), and every field of the type shown", "Fix the annotations file.")
        note = {k: row.get(k, d) for k, d in (("clauses", []), ("what", ""), ("remedy", ""), ("jev_disputed", False),
                                             ("provenance", []), ("stale", None), ("no_provenance", ""))}
        note.update(author=ANNOTATION_AUTHOR, author_label=ANNOTATION_NOTE)
        target = cells.get((row["record"], row["anchor"])) if cell else dups.get(row["duplicate"])
        allowed = TRACE_DETAIL if cell else ("duplicate", "possible")
        name = f"{row['record']}/{row['anchor']}" if cell else f"duplicate {row['duplicate']}"
        if target is None:
            warnings.append(f"annotation for {name} not merged: the trace has no such {'cell' if cell else 'overlap statement'}")
        elif target["class"] not in allowed:
            warnings.append(f"annotation for {name} not merged: it is {target['class']}, not {' or '.join(allowed)}")
        else:
            target["annotation"] = note
    return Ok(warnings)


def annotated(note: Optional[dict]) -> bool:
    """An annotation is complete with its git history, or with the stated reason none was found."""
    return bool(note) and bool(note.get("provenance") or note.get("no_provenance"))


def trace_history(records: Sequence[dict]) -> List[dict]:
    """Where each statement's text first appeared, as `jev_judge.py trace` found it in git (mechanical)."""
    rows = []
    for r in records:
        for x in r.get("provenance") or []:
            got = x.get("provenance")
            rows.append(f"{r['id']} statement {x['statement_index'] + 1}: " + (f"{got['commit']} {got['date']}: {got['summary']}"
                                                                               if got else f"none ({x.get('reason', '')})"))
    return [{"heading": "History (git)", "note": "found by jev_judge.py trace", "items": rows, "list": True}] if rows else []


def history_blocks(note: dict) -> List[dict]:
    """The stale side the anchor-cleanup-proposer decided from the trace's provenance, or why it found none."""
    out = [{"heading": "No history found", "note": ANNOTATION_NOTE, "items": [note["no_provenance"]]}] if note.get("no_provenance") else []
    stale = note.get("stale")
    if stale:
        out.append({"heading": "Stale", "note": ANNOTATION_NOTE, "items": [f"{stale['record']} “{_norm(stale['statement'])}”: {stale['reason']}"]})
    return out


def numbers(ns: Sequence[int]) -> str:
    return ", ".join(str(n) for n in sorted(set(ns)))


def trace_cell_vars(c: dict, anchor: dict, record: dict, props: Sequence[int] = ()) -> dict:
    note, cls, stm = c.get("annotation") or {}, c["class"], record_statements(record, MODALS)
    blocks = [{"items": [f"Proposals: {numbers(props)}"]}] if props else []
    if cls in TRACE_DETAIL:
        what = ("Reviewer disputes Jev: " if note.get("jev_disputed") else "") + note.get("what", "")
        blocks.append({"heading": f"What {cls}", "items": [f"“{x}”" for x in note.get("clauses", [])], "list": True,
                       "note": "" if note else "No reviewer annotation yet."})
        if note:
            blocks += [{"items": [what]}, {"heading": "Proposed remedy", "note": ANNOTATION_NOTE, "items": [note.get("remedy", "")]}]
            blocks += history_blocks(note)
    blocks.append({"heading": "Anchor", "items": [anchor["statement"], f"Owner said: “{anchor['quote']}”", f"Scope: {anchor['scope']}"]})
    blocks.append({"heading": "Record statements", "items": stm or [(record.get("obligations") or {}).get("note") or "No obligation statements."],
                   "list": bool(stm)})
    blocks += trace_history([record])
    jev = "Jev P(yes): " + " · ".join(f"{q} {c['p_yes'][q]:.2f}" for q in TRACE_QUESTION_ORDER if q in c["p_yes"])
    blocks.append({"items": [jev], "style": "small"})
    title = f"{c['record']} × {c['anchor']} — {cls}"
    context = [title, *[x for b in blocks for x in ([b["heading"]] if b.get("heading") else []) + b["items"]]]
    return {"dom": dom_id("cell", f"{c['record']}-{c['anchor']}"), "cls": cls, "title": title, "subtitle": short_repo(record),
            "blocks": blocks, "copy_json": _dump(c), "context_text": "\n".join(context)}


def dup_key(o: dict) -> str:
    return f"{o['item']}/{o['partner']}/{o['statement_index']}"


def trace_pair_vars(item: dict, partner: dict, entries: List[dict], by_dup: Optional[Dict[str, List[int]]] = None,
                    keeps: Optional[Dict[str, List[str]]] = None) -> dict:
    """One overlap pair's side panel: each duplicated (then possibly duplicated) statement, numbered from 1, with the
    proposals naming it, the item's kept copy and its annotation; then each record's statements, by the record panel's
    own field list."""
    blocks = []
    for cls, heading in (("duplicate", "Duplicated statement"), ("possible", "Possibly duplicated statement")):
        for o in (o for o in entries if o["class"] == cls):
            key, note = dup_key(o), o.get("annotation") or {}
            items = [f"{partner['id']} statement {o['statement_index'] + 1} ({o['confidence']:.2f}): {o['statement']}"]
            if (by_dup or {}).get(key):
                items.append(f"Proposals: {numbers(by_dup[key])}")
            items += (keeps or {}).get(key) or ["The matching copy in the item is not identified: no consolidate proposal names it with keeps."]
            if note:
                items.append(("Reviewer disputes Jev: " if note.get("jev_disputed") else "") + note.get("what", ""))
            blocks.append({"heading": heading, "items": items, "list": True,
                           "note": "" if note or cls == "possible" else "No reviewer annotation yet."})
            if note:
                blocks.append({"heading": "Proposed remedy", "note": ANNOTATION_NOTE, "items": [note.get("remedy", "")]})
                blocks += history_blocks(note)
    blocks += trace_history([item, partner])
    for r in (item, partner):
        blocks.append({"heading": " ".join(filter(None, [r["id"], (r.get("raptor") or {}).get("title")])), "items": []})
        blocks += trace_record_vars(r, PAIR_FIELDS)["blocks"]
    return {"dom": dom_id("dup", f"{item['id']}-{partner['id']}"), "cls": "duplicate", "title": f"{item['id']} restates {partner['id']}",
            "subtitle": " · ".join(filter(None, (short_repo(item), short_repo(partner)))), "blocks": blocks,
            "copy_json": _dump(entries)}


# ---------------------------------------------------------------- record-cleanup proposals (references/record-cleanup.md)

PROPOSALS_SCHEMA = "plan-anchoring/record-cleanup-proposals/1"
PROPOSAL_KINDS = {"delete": "delete", "consolidate": "consolidate", "cut_excess": "cut excess",
                  "resolve_conflict": "resolve conflict", "propose_anchor": "propose anchor",
                  "keep_with_reason": "keep with reason"}
LEVELS = ("aggressive", "standard", "conservative")
RESOLUTIONS = ("cut", "reconcile", "propose_anchor")
# The only reasons an item may end without a proposal: its proposer failed or timed out (rerun before sending), or
# the item is outside the statements Raptor served, so there is no text to cut.
NOT_PROPOSED_CAUSES = ("failed", "not_served")
DECISIONS = ("approved", "rejected", "changed")
CODE_RE = re.compile(r"\S+:\S+(?: \S+:\S+)*")
REPLY_HINT = "Reply e.g.: approve 1-5, reject 6, change 7 to: <text>"
WORD_RE = re.compile(r"[A-Za-z0-9_]+(?:[-.][A-Za-z0-9_]+)*")


def _norm(text: Any) -> str:
    return " ".join(str(text or "").split())


def statement_index(record: dict, text: str) -> Optional[int]:
    """Index of the record statement ``text`` quotes: the raw text or as the report shows it (modal written out)."""
    want = _norm(text)
    raw_statements = record_statements(record)
    shown_statements = record_statements(record, MODALS)
    for i, (raw, shown) in enumerate(zip(raw_statements, shown_statements or raw_statements)):
        if want in (_norm(raw), _norm(shown)):
            return i
    return None


def is_cut(before: str, after: str, ids: set) -> bool:
    """True when ``after`` is ``before`` with words deleted (record ids may be added): a cut, not a rewording."""
    words = iter(w.lower() for w in WORD_RE.findall(before))
    return all(w in ids or w.lower() in words for w in WORD_RE.findall(after))


def deletes(c: dict, ids: set) -> bool:
    """True when change ``c`` deletes text: a record delete, a statement delete, or a cut (``after`` is ``before`` minus words)."""
    before, after = c.get("before"), c.get("after")
    return before is None or after is None or (_norm(before) != _norm(after) and is_cut(before, after, ids))


def proposal_problems(doc: Any, records: Dict[str, dict], no_relation: set, owner_quotes: Sequence[str] = (),
                      anchor_texts: Sequence[str] = ()) -> List[str]:
    """Every way a proposals file breaks the small schema in references/record-cleanup.md (all listed, not the first)."""
    if not isinstance(doc, dict) or doc.get("schema") != PROPOSALS_SCHEMA or not isinstance(doc.get("proposals"), list):
        return [f"schema must be {PROPOSALS_SCHEMA} with a proposals array"]
    out = []
    level = doc.get("level")
    if level not in LEVELS:
        out.append(f"level must be one of {', '.join(LEVELS)}: the level the owner passed or answered (references/record-cleanup.md, Levels)")
    skipped = doc.get("not_proposed", [])
    if not isinstance(skipped, list) or not all(isinstance(x, dict) and isinstance(x.get("slice"), str) and isinstance(x.get("reason"), str)
                                                and _str_list(x.get("items", [])) and x.get("cause") in NOT_PROPOSED_CAUSES
                                                for x in skipped):
        out.append("not_proposed must be a list of {slice, cause, reason, items (the keys of the slice)}, cause one of "
                   f"{', '.join(NOT_PROPOSED_CAUSES)}: a disputed class is a disputed proposal, not a not_proposed entry")
    count = len(doc["proposals"])
    dropped = doc.get("dropped", [])
    if not isinstance(dropped, list) or not all(isinstance(x, dict) and all(isinstance(x.get(k), str) for k in ("title", "correlation_id", "reason"))
                                                and _str_list(x.get("cells", [])) and _str_list(x.get("duplicates", []))
                                                and ("into" not in x or _panel(x["into"], count)) for x in dropped):
        out.append("dropped must be a list of {title, correlation_id, reason, cells, duplicates, into (optional proposal number)}")
    statement_texts = [_norm(x) for r in records.values() for x in record_statements(r) + record_statements(r, MODALS)] + [_norm(x) for x in anchor_texts]
    approvals = doc.get("approvals")
    if approvals is not None:
        decisions = approvals.get("decisions") if isinstance(approvals, dict) else None
        if not isinstance(approvals, dict) or not isinstance(approvals.get("reply"), str) or not isinstance(decisions, list):
            out.append("approvals must be {reply: the owner's words verbatim, decisions: [{panel, status, text}]}")
        else:
            for d in decisions:
                if not isinstance(d, dict) or not _panel(d.get("panel"), count) or d.get("status") not in DECISIONS \
                        or d["status"] == "changed" and not (isinstance(d.get("text"), str) and d["text"].strip()):
                    out.append(f"approvals decision {d!r}: panel must be a proposal number, status one of {', '.join(DECISIONS)}, "
                               "and a changed decision carries the owner's text")
    for n, p in enumerate(doc["proposals"], start=1):
        if not isinstance(p, dict):
            out.append(f"proposal {n} must be an object")
            continue
        kind, changes = p.get("kind"), p.get("changes", [])
        if not isinstance(p.get("wave"), int) or isinstance(p.get("wave"), bool) or p["wave"] < 1:
            out.append(f"proposal {n}: wave must be a positive integer")
        if kind not in PROPOSAL_KINDS:
            out.append(f"proposal {n}: kind must be one of {', '.join(PROPOSAL_KINDS)}")
        for key in ("title", "justification", "improvement"):
            if not isinstance(p.get(key), str) or not p[key].strip():
                out.append(f"proposal {n}: {key} must be a non-empty string")
        src = p.get("source")
        if not isinstance(src, dict) or not isinstance(src.get("ref"), str) or not src["ref"].strip() \
                or not all(isinstance(src.get(k, ""), str) for k in ("quote", "commit")):
            out.append(f"proposal {n}: source must be an object with ref (an anchor or record id) and optional quote and commit strings")
            src = {}
        quote = _norm(src.get("quote"))
        if quote and not any(quote in _norm(q) for q in owner_quotes):
            out.append(f"proposal {n}: source.quote is not the owner's words: it is not part of any anchor's quote, "
                       "quoted exactly (git history shows when text arrived, not who decided it)")
        harmonized = p.get("harmonized_with", [])
        if not isinstance(harmonized, list) or not all(_panel(m, count) and m != n for m in harmonized):
            out.append(f"proposal {n}: harmonized_with must list other proposal numbers")
        recs = p.get("records")
        if not isinstance(recs, list) or not recs or not all(isinstance(r, str) for r in recs):
            out.append(f"proposal {n}: records must be a non-empty list of record ids")
            recs = []
        for r in recs:
            if r not in records:
                out.append(f"proposal {n}: record {r} is not in the trace")
        for key in ("cells", "duplicates"):
            if not isinstance(p.get(key, []), list) or not all(isinstance(k, str) for k in p.get(key, [])):
                out.append(f"proposal {n}: {key} must be a list of keys")
        if not isinstance(changes, list):
            out.append(f"proposal {n}: changes must be an array")
            continue
        disputed = p.get("disputed")
        if disputed is not None:
            quotes = disputed.get("quotes") if isinstance(disputed, dict) else None
            if not isinstance(disputed, dict) or not isinstance(disputed.get("reason"), str) or not disputed["reason"].strip() \
                    or not _str_list(quotes) or len(quotes) < 2 or not all(q.strip() for q in quotes):
                out.append(f"proposal {n}: disputed must be " + "{reason, quotes}: why the proposer disputes Jev's class and "
                           "both statements quoted exactly")
            else:
                for q in quotes:
                    if not any(_norm(q) in x for x in statement_texts):
                        out.append(f"proposal {n}: disputed quote “{_norm(q)}” is not a record statement or anchor text, quoted exactly")
            ids = set(records)
            if not changes or not all(isinstance(c, dict) and deletes(c, ids) for c in changes) \
                    or not (p.get("cells") or p.get("duplicates")):
                out.append(f"proposal {n}: a disputed proposal is the default deletion for the cells or duplicates it names "
                           "(duplicate: delete one copy, keeps = the other; conflict: cut the conflicting clause)")
        has_anchor = isinstance(p.get("proposed_anchor"), str) and bool(p["proposed_anchor"].strip())
        resolution = p.get("resolution")
        if kind == "keep_with_reason":
            if changes:
                out.append(f"proposal {n}: keep_with_reason changes nothing; move the changes to another proposal")
            covered = [r for r in recs if r in records and r not in no_relation]
            if covered and level == "aggressive":
                out.append(f"proposal {n}: keep_with_reason is refused at aggressive for a record an anchor covers ({', '.join(covered)})")
            elif covered and not CODE_RE.fullmatch(str(p.get("code") or "")):
                out.append(f"proposal {n}: keep_with_reason for a record an anchor covers ({', '.join(covered)}) must cite the code it "
                           "documents as code: \"file:symbol\"")
        elif kind == "resolve_conflict":
            if resolution not in RESOLUTIONS:
                out.append(f"proposal {n}: resolve_conflict needs resolution, one of {', '.join(RESOLUTIONS)}")
            elif resolution == "propose_anchor" and not has_anchor:
                out.append(f"proposal {n}: resolution propose_anchor needs proposed_anchor (the anchor the owner would state)")
            elif resolution != "propose_anchor" and not changes:
                out.append(f"proposal {n}: resolution {resolution} must list its changes")
        elif not changes:
            out.append(f"proposal {n}: {kind} must list its changes")
        if kind == "propose_anchor" and not has_anchor:
            out.append(f"proposal {n}: propose_anchor needs proposed_anchor, and its changes delete the excess until the owner anchors it")
        for m, c in enumerate(changes, start=1):
            where = f"proposal {n} change {m}"
            if not isinstance(c, dict) or c.get("record") not in recs:
                out.append(f"{where}: record must be one of the proposal's records")
                continue
            before, after = c.get("before"), c.get("after")
            if not isinstance(c.get("keeps", ""), str):
                out.append(f"{where}: keeps must be the kept statement, quoted exactly")
            if before is None and after is not None:
                out.append(f"{where}: after needs before (the statement it changes)")
            elif before is not None and not isinstance(before, str) or after is not None and not isinstance(after, str):
                out.append(f"{where}: before and after must be strings")
            elif before is not None and after is not None and not is_cut(before, after, set(records)):
                if not isinstance(c.get("reword_justification"), str) or not c["reword_justification"].strip():
                    out.append(f"{where}: after rewords before; rewording is rare and needs reword_justification")
                elif kind == "resolve_conflict" and resolution == "cut":
                    out.append(f"{where}: resolution cut only deletes words; a rewording is resolution reconcile")
    return out


def _str_list(value: Any) -> bool:
    return isinstance(value, list) and all(isinstance(x, str) for x in value)


def _panel(value: Any, count: int) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= count


def find_statement(records: Dict[str, dict], ids: Sequence[str], text: str) -> Optional[Tuple[str, int]]:
    """(record, index) of the statement ``text`` quotes among ``ids``' statements."""
    for rid in ids:
        i = statement_index(records[rid], text) if rid in records else None
        if i is not None:
            return rid, i
    return None


def proposal_cross(proposals: List[Tuple[int, dict]], records: Dict[str, dict]) -> Tuple[Dict[int, List[int]], List[Tuple[int, int, str]]]:
    """The cross-reference (proposals sharing a record) and every disagreement (n, m, text): proposal m deletes a
    statement proposal n keeps (a change's keeps) or the record n cites as its source of truth."""
    touched, whole, cut, kept, relies = {}, {}, {}, {}, {}
    for n, p in proposals:
        touched[n] = set(p.get("records", [])) | {c["record"] for c in p.get("changes", [])}
        whole[n] = {c["record"] for c in p.get("changes", []) if c.get("before") is None}
        cut[n] = {find_statement(records, [c["record"]], c["before"]) for c in p.get("changes", [])
                  if c.get("before") is not None and c.get("after") is None} - {None}
        kept[n] = {find_statement(records, p.get("records", []), c["keeps"]) for c in p.get("changes", []) if c.get("keeps")} - {None}
        ref = p["source"]["ref"]
        relies[n] = {ref} if ref in records and ref not in whole[n] else set()
    xref = {n: [m for m, _ in proposals if m != n and touched[n] & touched[m]] for n, _ in proposals}
    clashes = []
    for n, _ in proposals:
        for m, _ in proposals:
            if m == n:
                continue
            for rid, i in sorted(kept[n]):
                if rid in whole[m] or (rid, i) in cut[m]:
                    clashes.append((n, m, f"proposals {n} and {m} disagree: {m} deletes {rid} statement {i + 1}, which {n} keeps"))
            for rid in sorted(relies[n] & whole[m]):
                clashes.append((n, m, f"proposals {n} and {m} disagree: {m} deletes {rid}, which {n} cites as its source of truth"))
    return xref, clashes


def deletion_cover(t: dict, proposals: List[Tuple[int, dict]]) -> Tuple[Dict[str, bool], set]:
    """Conflict cells and duplicates cleared by deletion: {key: by a disputed proposal}, and the wholly deleted records.
    A key counts when a proposal names it and deletes text from its record (a cell's record; a duplicate's item or partner)."""
    ids = {r["id"] for r in t["records"]}
    deleted = {c["record"] for _, p in proposals for c in p.get("changes", []) if c.get("before") is None}
    cover: Dict[str, bool] = {}
    for _, p in proposals:
        cut = {c["record"] for c in p.get("changes", []) if deletes(c, ids)}
        for k in p.get("cells", []) + p.get("duplicates", []):
            parts = k.split("/")
            if set(parts[:1] if k in p.get("cells", []) else parts[:2]) & cut:
                cover[k] = cover.get(k, False) or bool(p.get("disputed"))
    return cover, deleted


def coverage(t: dict, proposals: List[Tuple[int, dict]], not_proposed: List[dict]) -> Tuple[List[str], dict]:
    """Items not covered, and the deletion counts for the tab header. A conflict cell or duplicate is covered only by a
    change deleting text (references/record-cleanup.md); yellow cells by a proposal or a not_proposed entry. A record no
    anchor covers is not a finding by itself."""
    listed = {k for _, p in proposals for k in p.get("cells", []) + p.get("duplicates", [])}
    listed |= {k for x in not_proposed for k in x.get("items", [])}
    cover, deleted = deletion_cover(t, proposals)
    conflicts = [f"{c['record']}/{c['anchor']}" for c in t["cells"] if c["class"] == "conflicts"]
    dups = [dup_key(o) for o in t.get("overlap") or [] if o.get("class") == "duplicate"]
    by_key = {dup_key(o): o for o in t.get("overlap") or []}
    gone = {k for k in conflicts if k.split("/")[0] in deleted} | {k for k in dups if {by_key[k]["item"], by_key[k]["partner"]} & deleted}
    out = [k for k in conflicts if k not in cover and k not in gone]
    out += [f"{c['record']}/{c['anchor']}" for c in t["cells"]
            if c["class"] == "exceeds" and f"{c['record']}/{c['anchor']}" not in listed and c["record"] not in deleted]
    out += [k for k in dups if k not in cover and k not in gone]
    stats = {}
    for name, keys in (("conflicts", conflicts), ("duplicates", dups)):
        stats[name] = len(keys)
        stats[f"{name}_deleted"] = sum(1 for k in keys if k in cover or k in gone)
        stats[f"{name}_disputed"] = sum(1 for k in keys if cover.get(k))
    return out, stats


def unabsorbed(dropped: List[dict], proposals: List[Tuple[int, dict]]) -> List[str]:
    """Each dropped proposal whose cells or duplicates the proposal that absorbed it (``into``, else the first number in
    ``reason``) does not name: '<title> (<correlation_id>) into <n>: missing <keys>'."""
    out = []
    for x in dropped:
        keys = x.get("cells", []) + x.get("duplicates", [])
        if not keys:
            continue
        found = re.search(r"\d+", x["reason"])
        n = x.get("into", int(found.group()) if found else None)
        held = set(proposals[n - 1][1].get("cells", []) + proposals[n - 1][1].get("duplicates", [])) if n and 1 <= n <= len(proposals) else set()
        missing = [k for k in keys if k not in held]
        if missing:
            out.append(f"{x['title']} ({x['correlation_id']}) into {n or 'no proposal named'}: missing {', '.join(missing)}")
    return out


def proposal_effect(proposals: List[dict], t: dict, records: Dict[str, dict]) -> Tuple[dict, List[str]]:
    """Totals if ``proposals`` are all approved, computed from the trace; warnings for quotes the trace does not hold."""
    warnings, deleted, cut = [], set(), {}
    cells_keys, dup_keys = set(), set()
    for n, p in proposals:
        for c in p.get("changes", []):
            rid, before = c["record"], c.get("before")
            if before is None:
                deleted.add(rid)
                continue
            i = statement_index(records[rid], before)
            if i is None:
                warnings.append(f"proposal {n}: “{_norm(before)[:80]}” is not one of {rid}'s statements; not counted")
            elif c.get("after") is None:
                cut.setdefault(rid, set()).add(i)
        cells_keys |= set(p.get("cells", []))
        dup_keys |= set(p.get("duplicates", []))
    counts = {rid: len(record_statements(r)) for rid, r in records.items()}
    deleted |= {rid for rid, gone in cut.items() if counts[rid] and len(gone) >= counts[rid]}  # a record left empty is deleted
    after = sum(n - len(cut.get(rid, ())) for rid, n in counts.items() if rid not in deleted)
    dups = [o for o in t.get("overlap") or [] if o.get("class") == "duplicate"]
    dup_cleared = sum(1 for o in dups if f"{o['item']}/{o['partner']}/{o['statement_index']}" in dup_keys
                      or o["item"] in deleted or o["partner"] in deleted or o["statement_index"] in cut.get(o["partner"], ()))
    conflicts = [c for c in t["cells"] if c["class"] == "conflicts"]
    resolved = sum(1 for c in conflicts if f"{c['record']}/{c['anchor']}" in cells_keys or c["record"] in deleted)
    exceeds = [c for c in t["cells"] if c["class"] == "exceeds"]
    exceeds_cleared = sum(1 for c in exceeds if f"{c['record']}/{c['anchor']}" in cells_keys or c["record"] in deleted)
    known_cells = {f"{c['record']}/{c['anchor']}" for c in t["cells"] if c["class"] in TRACE_DETAIL}
    known_dups = {dup_key(o) for o in t.get("overlap") or [] if o.get("class") in ("duplicate", "possible")}
    warnings += [f"cell {k} is not an exceeds or conflicts cell of the trace" for k in sorted(cells_keys - known_cells)]
    warnings += [f"duplicate {k} is not a duplicate or possible duplicate in the trace" for k in sorted(dup_keys - known_dups)]
    return {"records_before": len(records), "records_after": len(records) - len(deleted),
            "statements_before": sum(counts.values()), "statements_after": after,
            "duplicates_cleared": dup_cleared, "duplicates": len(dups),
            "conflicts_resolved": resolved, "conflicts": len(conflicts),
            "exceeds_cleared": exceeds_cleared, "exceeds": len(exceeds)}, warnings


def effect_line(e: dict) -> str:
    return (f"Records {e['records_before']} → {e['records_after']}; statements {e['statements_before']} → {e['statements_after']}; "
            f"duplicates cleared {e['duplicates_cleared']} of {e['duplicates']}; conflicts resolved {e['conflicts_resolved']} of {e['conflicts']}; "
            f"exceeds cleared {e['exceeds_cleared']} of {e['exceeds']}")


def clears_links(p: dict, t: dict) -> List[dict]:
    """The cells and duplicates a proposal names, each linked to its side panel (plain text when the trace has none)."""
    cells = {f"{c['record']}/{c['anchor']}": c for c in t["cells"]}
    dups = {dup_key(o): o for o in t.get("overlap") or []}
    out = []
    for k in p.get("cells", []):
        c = cells.get(k)
        out.append({"text": f"{c['record']} × {c['anchor']} ({c['class']})", "panel": dom_id("cell", f"{c['record']}-{c['anchor']}")}
                   if c and c["class"] not in ("none", "error") else {"text": k, "panel": ""})
    for k in p.get("duplicates", []):
        o = dups.get(k)
        out.append({"text": f"{o['item']} restates {o['partner']} statement {o['statement_index'] + 1} ({o['class']})",
                    "panel": dom_id("dup", f"{o['item']}-{o['partner']}")} if o else {"text": k, "panel": ""})
    return out


APPROVAL_ANCHOR = "Approving applies the changes above now; the proposed anchor is added only if the owner also approves its text."


def proposal_vars(n: int, p: dict, t: dict, records: Dict[str, dict], xref: Sequence[int] = (), clashes: Sequence[str] = (),
                  decision: Optional[dict] = None) -> dict:
    """One numbered "Proposed fixes" panel in the trace panel layout; its copy icon copies the panel as plain text."""
    changes, reworded = [], []
    for c in p.get("changes", []):
        rid, before, after = c["record"], c.get("before"), c.get("after")
        if before is None:
            changes.append(f"Delete record {rid} ({len(record_statements(records[rid]))} statements).")
        elif after is None:
            changes.append(f"Delete from {rid}: “{_norm(before)}”")
        elif is_cut(before, after, set(records)):
            changes.append(f"Cut {rid}: “{_norm(before)}” → “{_norm(after)}”")
        else:
            changes.append(f"Reword {rid}: “{_norm(before)}” → “{_norm(after)}”")
            reworded.append(f"{rid}: {_norm(c['reword_justification'])}")
        if c.get("keeps"):
            changes.append(f"Keeps: “{_norm(c['keeps'])}”")
    if p.get("resolution"):
        changes.insert(0, f"Resolution: {p['resolution'].replace('_', ' ')}.")
    if p["kind"] == "keep_with_reason":
        changes.append("No change." + (f" Documents the code at {p['code']}." if p.get("code") else ""))
    if p.get("proposed_anchor"):
        changes.append(f"Proposed anchor for the owner: “{_norm(p['proposed_anchor'])}”")
        changes.append(APPROVAL_ANCHOR)
    src = p["source"]
    effect, warnings = proposal_effect([(n, p)], t, records)
    clears = clears_links(p, t)
    blocks = [{"heading": "Records", "items": [", ".join(p["records"])],
               "links": [{"text": r, "panel": dom_id("rec", r)} for r in p["records"]]},
              {"heading": "Change", "items": changes, "list": len(changes) > 1},
              {"heading": "Justification", "items": [p["justification"]]},
              {"heading": "Source of truth", "items": [src["ref"] + (f" — Owner said: “{src['quote']}”" if src.get("quote") else "")
                                                       + (f" — commit {src['commit']}" if src.get("commit") else "")]},
              {"heading": "Expected improvement", "items": [p["improvement"], effect_line(effect)]}]
    if clears:
        blocks.insert(2, {"heading": "Clears", "items": [x["text"] for x in clears], "links": clears})
    if reworded:
        blocks.insert(2, {"heading": "Rewording (rare; justified)", "items": reworded, "list": len(reworded) > 1})
    if p.get("disputed"):
        blocks.insert(0, {"heading": "Disputed by proposer", "list": True,
                          "items": [p["disputed"]["reason"], *(f"“{_norm(q)}”" for q in p["disputed"]["quotes"])]})
    if decision:
        blocks.insert(0, {"heading": "Owner decision", "items": [decision["status"] + (f": {decision['text']}" if decision.get("text") else "")]})
    if xref:
        blocks.append({"items": [f"Other proposals changing these records: {numbers(xref)}"]})
    if p.get("harmonized_with"):
        blocks.append({"items": [f"Harmonized with: {numbers(p['harmonized_with'])}"]})
    warnings = list(warnings) + list(clashes)
    if warnings:
        blocks.append({"heading": "Check before approving", "items": warnings, "list": True})
    title, subtitle = f"{n}. {p['title']}", f"Wave {p['wave']} · {PROPOSAL_KINDS[p['kind']]}" + (" · disputed by proposer" if p.get("disputed") else "")
    context = [title, subtitle, *[b["items"][0] if not b.get("heading") and len(b["items"]) == 1
                                  else f"{b['heading']}: {b['items'][0]}" if len(b["items"]) == 1
                                  else "\n".join([f"{b['heading']}:", *(f"- {x}" for x in b["items"])]) for b in blocks]]
    return {"dom": f"prop-{n}", "cls": "proposal", "title": title, "subtitle": subtitle, "blocks": blocks,
            "copy_json": "", "copy_label": "Copy Context", "context_text": "\n".join(context)}


def build_trace(args: argparse.Namespace, run: Runner) -> Result[dict, ToolError]:
    """Render a trace run: a records x anchors grid page and one panel per coloured cell."""
    loaded = load_trace(args.trace)
    if isinstance(loaded, Err):
        return loaded
    t = loaded.value
    snapshot = json.loads(json.dumps(t))  # before the annotations are merged into t
    subject = Path(str(t.get("anchors_path") or "")).parent.name or "records"
    where = report_location(args, "cleanup" if args.proposals else "trace", subject, place_warnings := [])
    if isinstance(where, Err):
        return where
    out, name = where.value
    if not re.fullmatch(r"[A-Za-z0-9._-]+", name):
        return err("VALIDATION.INPUT", f"--name {name!r} must be a file stem of letters, digits, '.', '_' or '-'", "Pass --name like trace-phase-b.")
    note_warnings: List[str] = []
    if args.annotations:
        rows = read_json(Path(args.annotations), "annotations file")
        if isinstance(rows, Err):
            return rows
        merged = merge_annotations(t, rows.value)
        if isinstance(merged, Err):
            return merged
        note_warnings = merged.value
    anchors = {a["id"]: a for a in t["anchors"]}
    records = {r["id"]: r for r in t["records"]}
    proposals, level, not_proposed = None, "", []
    if args.proposals:
        loaded = read_json(Path(args.proposals), "proposals file")
        if isinstance(loaded, Err):
            return loaded
        no_relation = set((t.get("summary") or {}).get("records_with_no_relation") or [])
        problems = proposal_problems(loaded.value, records, no_relation, [str(a.get("quote") or "") for a in t["anchors"]],
                                     [str(a.get(k) or "") for a in t["anchors"] for k in ("statement", "quote")])
        if problems:
            return err("PROPOSALS.INVALID", f"{args.proposals} breaks the proposals schema: " + "; ".join(problems[:5]),
                       "Fix every problem in data.problems (references/record-cleanup.md, Proposals file) and rerun.",
                       data={"problems": problems})
        proposals = list(enumerate(loaded.value["proposals"], start=1))
        level, not_proposed = loaded.value["level"], loaded.value.get("not_proposed", [])
        dropped, approvals = loaded.value.get("dropped", []), loaded.value.get("approvals")
    else:
        dropped, approvals = [], None
    by_cell: Dict[str, List[int]] = {}
    by_dup: Dict[str, List[int]] = {}
    keeps: Dict[str, List[str]] = {}
    for n, p in proposals or []:
        for k in p.get("cells", []):
            by_cell.setdefault(k, []).append(n)
        for k in p.get("duplicates", []):
            by_dup.setdefault(k, []).append(n)
            keeps.setdefault(k, []).extend(f"Kept copy (proposal {n}): “{_norm(c['keeps'])}”"
                                           for c in p.get("changes", []) if p["kind"] == "consolidate" and c.get("keeps"))
    binary = find_sc_compose()
    if isinstance(binary, Err):
        return binary
    cells = {(c["record"], c["anchor"]): c for c in t["cells"]}
    panels_dir = out / name
    try:
        panels_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        return err("SCRIPT.IO", f"could not create {panels_dir}: {exc}", "Pass a writable --out folder.")
    sections, panel_paths, grid = [], [], []
    with tempfile.TemporaryDirectory(prefix="trace-report-") as tmp:
        scratch = Path(tmp)
        keep = set(args.fields.split(",")) if args.fields else None
        jobs = [trace_record_vars(r, keep) for r in t["records"]]
        jobs += [trace_anchor_vars(a, keep) for a in t["anchors"]]
        for r in sorted(t["records"], key=lambda r: (short_repo(r), natural(r["id"]))):
            row = {"id": r["id"], "repo": short_repo(r), "dom": dom_id("rec", r["id"]), "cells": []}
            for a in t["anchors"]:
                c = cells.get((r["id"], a["id"]), {"class": "none"})
                dom = ""
                if c["class"] not in ("none", "error"):
                    jobs.append(trace_cell_vars(c, anchors[a["id"]], records[r["id"]], by_cell.get(f"{r['id']}/{a['id']}", ())))
                    dom = jobs[-1]["dom"]
                row["cells"].append({"anchor": a["id"], "cls": c["class"], "dom": dom})
            grid.append(row)
        for variables in jobs:
            target = panels_dir / f"{name}-{variables['dom']}.xhtml"
            text = render(binary.value, "trace-panel.xhtml.j2", variables, target, scratch, run)
            if isinstance(text, Err):
                return text
            sections.append(text.value)
            panel_paths.append(target.as_posix())
        dup_rows, possible_rows, pair_panels = [], [], []
        pairs: dict = {}
        for o in t.get("overlap") or []:
            if o["class"] in ("duplicate", "possible"):
                pairs.setdefault((o["item"], o["partner"]), []).append(o)
        for (item, partner), duplicates in sorted(pairs.items()):
            variables = trace_pair_vars(records[item], records[partner], duplicates, by_dup, keeps)
            target = panels_dir / f"{name}-{variables['dom']}.xhtml"
            text = render(binary.value, "trace-panel.xhtml.j2", variables, target, scratch, run)
            if isinstance(text, Err):
                return text
            sections.append(text.value)
            pair_panels.append(target.as_posix())
            for o in duplicates:
                (dup_rows if o["class"] == "duplicate" else possible_rows).append(
                    {"pair": variables["title"], "number": str(o["statement_index"] + 1), "statement": o["statement"],
                     "confidence": f"{o['confidence']:.2f}", "dom": variables["dom"],
                     "proposals": numbers(by_dup.get(dup_key(o), [])) or "-"})
        prop_sections, prop_panels, totals, warnings = [], [], None, []
        xref, clashes = proposal_cross(proposals or [], records)
        decided = {d["panel"]: d for d in (approvals or {}).get("decisions", [])}
        for n, p in proposals or []:
            variables = proposal_vars(n, p, t, records, xref.get(n, ()), [x for a, b, x in clashes if n in (a, b)], decided.get(n))
            target = panels_dir / f"{name}-{variables['dom']}.xhtml"
            text = render(binary.value, "trace-panel.xhtml.j2", variables, target, scratch, run)
            if isinstance(text, Err):
                return text
            prop_sections.append(text.value)
            prop_panels.append(target.as_posix())
        uncovered, deletions, lost = None, None, []
        if proposals is not None:
            totals, warnings = proposal_effect(proposals, t, records)
            warnings += [x for _, _, x in clashes]
            uncovered, deletions = coverage(t, proposals, not_proposed)
            lost = unabsorbed(dropped, proposals)
        warnings = place_warnings + note_warnings + warnings
        gaps = [(f"{c['record']}/{c['anchor']}", f"{c['record']} × {c['anchor']} ({c['class']})", dom_id("cell", f"{c['record']}-{c['anchor']}"))
                for c in t["cells"] if c["class"] in TRACE_DETAIL and not annotated(c.get("annotation"))]
        gaps += [(dup_key(o), f"{o['item']} restates {o['partner']} statement {o['statement_index'] + 1}", dom_id("dup", f"{o['item']}-{o['partner']}"))
                 for o in t.get("overlap") or [] if o["class"] == "duplicate" and not annotated(o.get("annotation"))]
        unannotated = [k for k, _, _ in gaps]
        not_ready = []
        if proposals is not None:
            disagree = [x for _, _, x in clashes]
            for n_, what in ((len(gaps), "red cells, yellow cells or duplicates have no annotation with git history"),
                             (len(uncovered or []), "items are not covered (conflicts and duplicates need a deleting proposal)"),
                             (len(disagree), "pairs of proposals disagree"),
                             (len(lost), "dropped proposals left cells or duplicates out of the proposal that absorbed them")):
                if n_:
                    not_ready.append(f"{n_} {what}")
        per_anchor = (t.get("summary") or {}).get("per_anchor") or {}
        summary_rows = [dict({k: str(v) for k, v in per_anchor.get(a["id"], {}).items()}, id=a["id"]) for a in t["anchors"]]
        summary_rows = [dict({k: "0" for k in ("serves", "related", "exceeds", "conflicts", "none")}, **r) for r in summary_rows]
        th = t.get("thresholds", {})
        metadata = [{"label": "Anchors", "value": str(t.get("anchors_path", "")).rsplit("/", 1)[-1]},
                    {"label": "Model", "value": f"{t.get('model', '')} (answered: {', '.join(t.get('model_answered', [])) or '-'})"},
                    {"label": "Answered by", "value": str(t.get("answered_by", ""))},
                    {"label": "Thresholds", "value": ", ".join(f"{k} {v}" for k, v in th.items())},
                    {"label": "Sessions", "value": str(len(t.get("session_ids", [])))},
                    {"label": "Records read through", "value": "Raptor " + str((t.get("raptor") or {}).get("revision") or "(saved index)")},
                    {"label": "Requested ids Raptor did not serve", "value": "; ".join(f"{x['id']}: {x['reason']}" for x in t.get("not_served", [])) or "-"},
                    {"label": "Records with no relation", "value": ", ".join((t.get("summary") or {}).get("records_with_no_relation", [])) or "-"}]
        shell = {"title": args.title or f"Records x anchors ({len(t['records'])} x {len(t['anchors'])})",
                 "subtitle": "Classes are computed by jev_judge.py from Jev's P(yes). What, remedy and history text in red, yellow and duplicate panels is written by the anchor-cleanup-proposer agent, not Jev.",
                 "generated_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
                 "anchor_cols": [{"id": a["id"], "statement": a["statement"], "dom": dom_id("anc", a["id"])} for a in t["anchors"]],
                 "grid_rows": grid, "summary_rows": summary_rows, "sections": sections, "metadata_rows": metadata,
                 "overlap_run": "yes" if t.get("overlap") is not None else "", "dup_rows": dup_rows, "possible_rows": possible_rows,
                 "dup_count": str(len(dup_rows)), "fully_restated": (t.get("summary") or {}).get("fully_restated") or [],
                 "no_relation": (t.get("summary") or {}).get("records_with_no_relation") or [],
                 "dup_message": (t.get("actions") or {}).get("duplicates") or "",
                 "fully_restated_action": (t.get("actions") or {}).get("fully_restated") or "",
                 "guidance_url": args.guidance_url or (SKILL_DIR / "references" / "record-trace.md").as_uri() + "#correcting-duplicates",
                 "summary_copy_json": json.dumps(t.get("summary"), indent=2, sort_keys=True, ensure_ascii=False),
                 "proposals_run": "yes" if proposals is not None else "", "proposal_count": str(len(prop_sections)),
                 "proposal_sections": prop_sections, "reply_hint": REPLY_HINT,
                 "totals_rows": [] if totals is None else [
                     {"label": "Records", "before": str(totals["records_before"]), "after": str(totals["records_after"])},
                     {"label": "Statements", "before": str(totals["statements_before"]), "after": str(totals["statements_after"])},
                     {"label": "Duplicates", "before": str(totals["duplicates"]), "after": str(totals["duplicates"] - totals["duplicates_cleared"])},
                     {"label": "Conflicts", "before": str(totals["conflicts"]), "after": str(totals["conflicts"] - totals["conflicts_resolved"])},
                     {"label": "Exceeds", "before": str(totals["exceeds"]), "after": str(totals["exceeds"] - totals["exceeds_cleared"])}],
                 "proposal_warnings": warnings, "level": level,
                 "unannotated_cells": [{"text": text, "panel": dom} for _, text, dom in gaps],
                 "uncovered": uncovered or [], "dropped": [f"{x['title']} ({x['correlation_id']}): {x['reason']}" for x in dropped],
                 "owner_reply": (approvals or {}).get("reply", ""),
                 "not_ready": not_ready, "draft": "yes" if args.draft else "",
                 "not_proposed": [f"{x['slice']} ({x['cause']}): {x['reason']}" for x in not_proposed],
                 "dropped_unabsorbed": lost,
                 "deletion_lines": [] if deletions is None else [
                     f"Conflicts {deletions['conflicts']} → deletions {deletions['conflicts_deleted']}"
                     f" (disputed by proposer {deletions['conflicts_disputed']})",
                     f"Duplicate pairs {deletions['duplicates']} → deletions {deletions['duplicates_deleted']}"
                     f" (disputed by proposer {deletions['duplicates_disputed']})"]}
        page = out / f"{name}.html"
        rendered = render(binary.value, "trace-report.html.j2", shell, page, scratch, run)
        if isinstance(rendered, Err):
            return rendered
    # The trace holds every record as Raptor served it (the record snapshot) and each statement's git provenance.
    sources = save_sources(panels_dir, [("trace.json", snapshot)]
                           + ([("proposals.json", Path(args.proposals))] if args.proposals else [])
                           + ([("annotations.json", Path(args.annotations))] if args.annotations else []))
    if isinstance(sources, Err):
        return sources
    data = {"html": page.as_posix(), "sources": sources.value, "index_entry": index_entry(name), "not_ready": not_ready,
               "panels": panel_paths, "pair_panels": pair_panels, "duplicates": len(dup_rows), "cells": len(panel_paths) - len(t["records"]) - len(t["anchors"]),
               "records": len(t["records"]), "anchors": len(t["anchors"]),
               "proposals": None if proposals is None else len(proposals), "proposal_panels": prop_panels, "totals": totals,
               "warnings": warnings, "level": level or None, "not_proposed": not_proposed, "unannotated_cells": unannotated,
               "uncovered": uncovered, "dropped": dropped, "approvals": approvals, "deletions": deletions, "dropped_unabsorbed": lost}
    if lost and not args.draft:
        return err("PROPOSALS.DROPPED_UNABSORBED", "dropped proposals whose cells or duplicates the absorbing proposal does not name: "
                   + "; ".join(lost), "Add each missing key to the proposal the dropped one's reason names (references/record-cleanup.md, "
                   "Diagnose step 5) and rerun.", data=data)
    if not_ready and not args.draft:
        return err("PROPOSALS.NOT_READY", "the record-cleanup report is not ready for the owner: " + "; ".join(not_ready),
                   "Fill every gap the page's banner lists (references/record-cleanup.md, Diagnose) and rerun; --draft renders "
                   "a draft that is never sent to the owner.", data=data)
    return Ok(data)


# ---------------------------------------------------------------- command


def settings_module():
    import plan_anchor_settings as pas  # lazy: PyYAML only when a settings file exists, for issue_url_template and reports_dir

    return pas


def issue_template(root: Path) -> Result[Optional[str], ToolError]:
    found = settings_module().effective_settings(root)
    if isinstance(found, Err):
        return found
    s = found.value.settings
    return Ok(s.issue_url_template if s is not None else None)


def report_location(args: argparse.Namespace, kind: str, subject: str, warnings: List[str]) -> Result[Tuple[Path, str], ToolError]:
    """Where a report goes (references/html-reporting-guidelines.md): --out, else ``reports_dir`` from the settings
    (default site/reports/plan-anchor) under the folder holding .sc/; and --name, else the stamped, non-intersecting
    ``YYYYMMDD-HHMMSS-<kind>-<subject>`` (with -2, -3... if a report of that name already exists). Rendering stays
    standard-library only: with no settings file, or without PyYAML to read one, the default folder is used (warned)."""
    if args.out:
        out = Path(args.out).resolve()
    else:
        pas = settings_module()
        start = Path(args.repository_root).resolve()
        path, rel = pas.find_settings(start), pas.REPORTS_DIR_DEFAULT
        if path is not None:
            found = pas.effective_settings(start)
            if isinstance(found, Err) and found.error.code == "DEPENDENCY.PYYAML":
                warnings.append(f"reports_dir not read from {path}: PyYAML is not installed; saved under {rel}")
            elif isinstance(found, Err):
                return found
            elif found.value.settings is not None and found.value.settings.reports_dir:
                rel = found.value.settings.reports_dir
            base = path.parent.parent.parent
        else:
            top = pas.find_repo_root(start)
            base = top.value if isinstance(top, Ok) else start
        out = (base / rel).resolve()
    if args.name:
        return Ok((out, args.name))
    stem = "-".join([datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d-%H%M%S"), kind,
                     re.sub(r"[^A-Za-z0-9._-]+", "-", subject).strip("-.") or "report"])
    name, n = stem, 1
    while (out / f"{name}.html").exists() or (out / name).exists():
        n += 1
        name = f"{stem}-{n}"
    return Ok((out, name))


def save_sources(panels_dir: Path, files: Sequence[Tuple[str, Any]]) -> Result[List[str], ToolError]:
    """Copy the report's JSON sources (and the records it rendered) to ``<name>/sources/``, so it can be rebuilt.
    Each entry is (file name, a Path to copy or a JSON value to write)."""
    dest, saved = panels_dir / "sources", []
    try:
        dest.mkdir(parents=True, exist_ok=True)
        for name, src in files:
            target = dest / name
            if isinstance(src, Path):
                shutil.copyfile(src, target)
            else:
                target.write_text(json.dumps(src, indent=2, sort_keys=True, ensure_ascii=False) + "\n", encoding="utf-8")
            saved.append(target.as_posix())
    except OSError as exc:
        return err("SCRIPT.IO", f"could not save the report's sources in {dest}: {exc}", "Pass a writable --out folder.")
    return Ok(saved)


def index_entry(name: str) -> str:
    """The line the agent adds to <reports_dir>/index.html, newest first (references/html-reporting-guidelines.md)."""
    return f'<li><a href="{E(name)}.html">{E(name)}</a></li>'


def index_statements(doc: Any) -> Dict[str, List[Tuple[str, str]]]:
    """Each record of a Raptor import index: its statements as (text, text with the modal written out), or an ADR's
    decision as one statement."""
    out = {}
    for r in (doc.get("requirements") or []) if isinstance(doc, dict) else []:
        listed = (r.get("requirement_statement") or {}).get("statements") or []
        out[r["id"]] = [(_norm(x.get("text")), _norm(record_statements({"obligations": {"statements": [x]}}, MODALS)[0])) for x in listed if isinstance(x, dict)]
    for r in (doc.get("decisions") or []) if isinstance(doc, dict) else []:
        d = r.get("decision")
        text = _norm(d.get("text") if isinstance(d, dict) else d)
        out[r["id"]] = [(text, text)] if text else []
    return out


def verify_repair(args: argparse.Namespace) -> Result[dict, ToolError]:
    """Check a wave's repair against the owner's approvals (references/record-cleanup.md, Finish condition): every
    statement that changed between the --before and --after Raptor indexes is an approved change, or a listed judge-jev
    quality edit (--quality-edits [{record, before, after}]) in a record the wave modified that adds no statement.
    Proposals the owner changed are listed for a check by hand. Exit 2 REPAIR.UNAPPROVED when anything else changed."""
    loaded = [read_json(Path(x), what) for x, what in ((args.proposals, "proposals file"), (args.before, "--before index"),
                                                        (args.after, "--after index"))]
    for x in loaded:
        if isinstance(x, Err):
            return x
    doc, before, after = (x.value for x in loaded)
    decisions = {d.get("panel"): d for d in ((doc.get("approvals") or {}).get("decisions") or [])} if isinstance(doc, dict) else {}
    if not decisions:
        return err("REPAIR.NO_APPROVALS", f"{args.proposals} records no owner decisions (approvals)",
                   "Write the owner's reply and decisions into the proposals file first (references/record-cleanup.md).")
    old, new = index_statements(before), index_statements(after)
    expected = {rid: [s_ for s_, _ in st] for rid, st in old.items()}
    unapproved, not_applied, by_hand, wave, hand = [], [], [], set(), set()

    def take(rid: str, quote: str) -> Optional[int]:
        q = _norm(quote)
        for i, (raw, shown) in enumerate(old.get(rid, [])):
            if q in (raw, shown) and raw in expected.get(rid, []):
                return expected[rid].index(raw)
        return next((i for i, x in enumerate(expected.get(rid, [])) if x == q), None)

    for n, p in enumerate(doc.get("proposals") or [], start=1):
        d = decisions.get(n) or {}
        if d.get("status") == "changed":
            by_hand += [f"proposal {n} ({rid}): changed by the owner to: {d.get('text', '')}" for rid in p.get("records", [])]
            hand |= set(p.get("records", []))
            wave |= set(p.get("records", []))
            continue
        if d.get("status") != "approved":
            continue
        wave |= set(p.get("records", []))
        for c in p.get("changes", []):
            rid = c["record"]
            if c.get("before") is None:
                expected.pop(rid, None)
                continue
            i = take(rid, c["before"])
            if i is None:
                not_applied.append(f"proposal {n}: {rid} has no statement “{_norm(c['before'])[:80]}” before the repair")
            elif c.get("after") is None:
                expected[rid].pop(i)
            else:
                expected[rid][i] = _norm(c["after"])
    edits = read_json(Path(args.quality_edits), "--quality-edits file") if args.quality_edits else Ok([])
    if isinstance(edits, Err):
        return edits
    for e in edits.value if isinstance(edits.value, list) else []:
        rid = e.get("record") if isinstance(e, dict) else None
        if rid not in wave or not e.get("before") or not e.get("after"):
            unapproved.append(f"quality edit {e!r}: only a rewording (before and after) of a record the wave modified is allowed")
            continue
        i = take(rid, e["before"])
        if i is None:
            unapproved.append(f"quality edit on {rid}: “{_norm(e['before'])[:80]}” is not one of its statements")
        else:
            expected[rid][i] = _norm(e["after"])
    for rid in sorted(set(expected) | set(new), key=natural):
        if rid in hand:
            continue
        if rid not in expected:
            (not_applied if rid in old else unapproved).append(f"{rid}: " + ("an approved deletion was not applied" if rid in old
                                                                              else "a record added without approval"))
            continue
        if rid not in new:
            unapproved.append(f"{rid}: deleted without approval")
            continue
        got = [raw for raw, _ in new[rid]]
        shown = {raw: sh for raw, sh in new[rid]}
        rest = list(got)
        for want in expected[rid]:
            hit = next((x for x in rest if want in (x, shown[x])), None)
            if hit is None:
                not_applied.append(f"{rid}: expected “{want[:80]}” after the repair")
            else:
                rest.remove(hit)
        unapproved += [f"{rid}: “{x[:80]}” is not an approved change" for x in rest]
    data = {"pass": not unapproved and not not_applied, "unapproved": unapproved, "not_applied": not_applied, "check_by_hand": by_hand}
    if not data["pass"]:
        return err("REPAIR.UNAPPROVED", f"the repair does not match the approvals: {len(unapproved)} unapproved, {len(not_applied)} not applied",
                   "Revert every unapproved edit (or make it a proposal for the next wave) and apply every approved change.", data=data)
    return Ok(data)


def build(args: argparse.Namespace, run: Runner = run_command) -> Result[dict, ToolError]:
    if args.verify_repair:
        if not (args.proposals and args.before and args.after):
            return err("VALIDATION.INPUT", "--verify-repair needs --proposals, --before and --after",
                       "Pass the wave's proposals file and the Raptor indexes before and after the repair.")
        return verify_repair(args)
    if args.trace:
        return build_trace(args, run)
    if args.proposals or args.annotations or args.draft:
        return err("VALIDATION.INPUT", "--proposals, --annotations and --draft need --trace", "Pass --trace <run_id> with them.")
    if not args.anchors or not args.baseline_rev:
        return err("VALIDATION.INPUT", "--anchors and --baseline-rev are required (or pass --trace)",
                   "Pass --anchors <anchors.json> --baseline-rev <rev>, or --trace <run_id>.")
    anchors = Path(args.anchors)
    if not anchors.is_file():
        return err("SCRIPT.IO", f"anchors file {anchors} does not exist", "Pass --anchors naming anchors.json.")
    anchors = anchors.resolve()
    plan_dir = Path(args.plan_dir).resolve() if args.plan_dir else anchors.parent
    where = report_location(args, "change", plan_dir.name, place_warnings := [])
    if isinstance(where, Err):
        return where
    out, args.name = where.value
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.name):
        return err("VALIDATION.INPUT", f"--name {args.name!r} must be a file stem of letters, digits, '.', '_' or '-'",
                   "Pass --name like phase-b-changes.")
    root = git_toplevel(anchors.parent, run)
    if isinstance(root, Err):
        return root
    template = issue_template(Path(args.repository_root))
    if isinstance(template, Err):
        return template
    binary = find_sc_compose()
    if isinstance(binary, Err):
        return binary
    now_doc = read_json(anchors, "anchors file")
    if isinstance(now_doc, Err):
        return now_doc
    old_doc = baseline_anchors(anchors, args.baseline_rev, run)
    if isinstance(old_doc, Err):
        return old_doc
    checks = fixture_checks([Path(p) for p in args.fixture_checks])
    if isinstance(checks, Err):
        return checks
    tuning = tuning_results([Path(p) for p in args.tuning_result])
    if isinstance(tuning, Err):
        return tuning
    drift = None
    if args.drift_file:
        loaded = load_drift(Path(args.drift_file))
        if isinstance(loaded, Err):
            return loaded
        drift = loaded.value
    named = (now_doc.value or {}).get("plan")
    plan = str(named or plan_dir.name)
    runs = load_runs(args.repo, plan, args.gate, args.item, guessed=not named)
    if isinstance(runs, Err):
        return runs
    warnings = place_warnings + [f"no {args.gate} run found for item {i}" for i in args.item if i not in runs.value]

    old, new = by_id(old_doc.value), by_id(now_doc.value)
    anchor_units = [anchor_unit(a, old.get(a, {}), new.get(a, {}), checks.value, tuning.value, template.value)
                    for a in select_anchors(old, new)]
    history = cached_tracker_history(run)
    item_ids = sorted(runs.value, key=natural)
    current = show_current_items(item_ids, root.value, history)
    items = [item_unit(i, runs.value[i], root.value, history, template.value, current) for i in item_ids]
    warnings += [f"{u['id']}: {u['text_note']}" for u in items if u["text_note"]]

    panels_dir = out / args.name
    try:
        panels_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        return err("SCRIPT.IO", f"could not create {panels_dir}: {exc}", "Pass a writable --out folder.")
    code, head, _ = run(["git", "rev-parse", "--short", "HEAD"], root.value)
    commit = head.strip() if code == 0 else "unknown"
    generated = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
    sections, toc, panel_paths = [], [], []
    with tempfile.TemporaryDirectory(prefix="change-report-") as tmp:
        scratch = Path(tmp)
        jobs = [("sprint-panel.xhtml.j2", u["dom"], item_vars(u), u["dom"], f"{u['id']}: {u['title']}", u["status"])
                for u in items]
        jobs += [("anchor-panel.xhtml.j2", u["dom"], anchor_vars(u), u["dom"], u["id"], u["status"])
                 for u in anchor_units]
        if drift is not None:
            dv = drift_vars(drift)
            jobs.append(("drift-panel.xhtml.j2", "drift-review", dv, "drift-review", "Drift review",
                         "drift" if dv["open_count"] else "pass"))
        for tpl, stem, variables, dom, label, status in jobs:
            target = panels_dir / f"{args.name}-{stem}.xhtml"
            text = render(binary.value, tpl, variables, target, scratch, run)
            if isinstance(text, Err):
                return text
            sections.append(text.value)
            toc.append({"id": dom, "title": label, "status": status})
            panel_paths.append(target.as_posix())
        item_rows = [{"id": u["id"], "dom": u["dom"], "url": u["url"], "title": u["title"],
                      "before_status": u["first"]["status"], "before_score": u["first"]["score"],
                      "after_status": u["last"]["status"], "after_score": u["last"]["score"],
                      "excluded_now": ", ".join(x["anchor_id"] for x in u["exclusions"]) or "-", "runs": u["runs"],
                      "failing_before": ", ".join(u["first"]["failing"]) or "-",
                      "changed": ", ".join(c["field"] for c in u["changes"]) or "-"} for u in items]
        anchor_rows = [{"id": u["id"], "dom": u["dom"], "url": u["bead_url"], "bead": u["bead"],
                        "status_before": u["status_before"], "status": u["status"],
                        "version": f"{u['version_before']} → {u['version_now']}",
                        "fixtures": f"{u['fixtures_before']} → {u['fixtures_after']}",
                        "questions": f"{u['questions_default']} → {u['questions_tuned']}",
                        "exclusions": len(u["exclusions"]), "changed": ", ".join(c["field"] for c in u["changes"]) or "-"}
                       for u in anchor_units]
        drift_rows = []
        if drift is not None:
            for sev in SEVERITIES:
                for st in FINDING_STATUSES:
                    n = sum(1 for f in drift["findings"] if f["severity"] == sev and f["status"] == st)
                    if n:
                        drift_rows.append({"label": f"{sev} findings, {st.replace('_', ' ')}", "value": str(n)})
            drift_rows.append({"label": "acceptable choices", "value": str(len(drift["acceptable_choices"]))})
        status = overall_status(items, drift)
        metadata = [{"label": "Plan", "value": plan}, {"label": "Anchors", "value": str(anchors)},
                    {"label": "Baseline revision (anchors)", "value": args.baseline_rev},
                    {"label": "Repository commit", "value": commit}, {"label": "Gate", "value": args.gate},
                    {"label": "Tracker", "value": TRACKER},
                    {"label": "Fixture check files", "value": ", ".join(args.fixture_checks) or "-"},
                    {"label": "Tuning results", "value": str(len(args.tuning_result))},
                    {"label": "Drift review", "value": args.drift_file or "-"}]
        summary = {"status": status, "items": strip_html(item_rows), "anchors": strip_html(anchor_rows)}
        shell = {
            "title": args.title or f"{plan}: every change and its score, before and after",
            "status": status, "generated_at": generated,
            "subtitle": (f"Baseline: each item's first {args.gate} run, anchors at {args.baseline_rev}. "
                         "Struck red = removed, green = added."),
            "item_rows": item_rows, "anchor_rows": anchor_rows, "drift_rows": drift_rows, "toc_rows": toc,
            "sections": sections, "metadata_rows": metadata,
            "summary_copy_json": json.dumps(summary, indent=2, sort_keys=True, ensure_ascii=False),
            "summary_copy_context": "\n".join(
                [f"{r['id']}: {r['before_status'].upper()} {r['before_score']} -> {r['after_status'].upper()} {r['after_score']}"
                 for r in item_rows]),
        }
        page = out / f"{args.name}.html"
        rendered = render(binary.value, "change-report.html.j2", shell, page, scratch, run)
        if isinstance(rendered, Err):
            return rendered
    sidecar = out / f"{args.name}.json"
    model = {"schema": REPORT_SCHEMA, "generated_at": generated, "plan": plan, "status": status,
             "baseline_rev": args.baseline_rev, "commit": commit, "gate": args.gate, "tracker": TRACKER,
             "items": strip_html(items), "anchors": strip_html(anchor_units), "drift_review": drift, "warnings": warnings}
    try:
        sidecar.write_text(json.dumps(model, indent=2, sort_keys=True, ensure_ascii=False) + "\n", encoding="utf-8")
    except OSError as exc:
        return err("SCRIPT.IO", f"could not write {sidecar}: {exc}", "Pass a writable --out folder.")
    files = [("anchors.json", anchors), (f"anchors-at-{re.sub(r'[^A-Za-z0-9._-]+', '-', args.baseline_rev)}.json", old_doc.value)]
    files += [(f"drift-review.json", Path(args.drift_file))] if args.drift_file else []
    files += [(f"fixture-checks-{n}.json", Path(x)) for n, x in enumerate(args.fixture_checks, start=1)]
    files += [(f"tuning-result-{n}.json", Path(x)) for n, x in enumerate(args.tuning_result, start=1)]
    files += [(f"{r['run_id']}.json", r) for rs in runs.value.values() for r in rs]
    sources = save_sources(panels_dir, files)
    if isinstance(sources, Err):
        return sources
    return Ok({"html": page.as_posix(), "sidecar": sidecar.as_posix(), "panels": panel_paths, "status": status,
               "sources": sources.value, "index_entry": index_entry(args.name),
               "items": len(items), "anchors": len(anchor_units),
               "drift": None if drift is None else {"findings": len(drift["findings"]),
                                                    "open": sum(1 for f in drift["findings"] if f["status"] == "open")},
               "warnings": warnings})


# ---------------------------------------------------------------- CLI


def _parser() -> argparse.ArgumentParser:
    p = JsonArgumentParser(prog="change_report.py", description=__doc__,
                            formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--anchors", default="", help="anchors.json now (required unless --trace)")
    p.add_argument("--baseline-rev", default="", help="git revision holding anchors.json before the round (required unless --trace)")
    p.add_argument("--trace", default="", help="the run_id `jev_judge.py trace` printed: render that trace instead of a change report")
    p.add_argument("--proposals", default="", help="with --trace: record-cleanup proposals JSON shown on the Proposed fixes tab")
    p.add_argument("--verify-repair", action="store_true", help="check a wave's repair against the owner's approvals: "
                   "--proposals P --before <Raptor index> --after <Raptor index> [--quality-edits Q]")
    p.add_argument("--before", default="", help="with --verify-repair: the Raptor import index before the wave's repair")
    p.add_argument("--after", default="", help="with --verify-repair: the Raptor import index after it")
    p.add_argument("--quality-edits", default="", help="with --verify-repair: the judge-jev quality edits listed in the PR "
                   "body, [{record, before, after}]")
    p.add_argument("--annotations", default="", help="with --trace: the anchor-cleanup-proposer annotations JSON, merged "
                   "into the red and yellow cells and the duplicates")
    p.add_argument("--draft", action="store_true", help="with --proposals: render even while the report is not ready for "
                   "the owner (exit 0, the page carries a draft banner)")
    p.add_argument("--guidance-url", default="", help="with --trace: where the Duplicates rows link for Correcting duplicates "
                   "(default: the installed references/record-trace.md)")
    p.add_argument("--fields", default="", help="with --trace: comma-separated field paths record and anchor panels show (default all listed)")
    p.add_argument("--plan-dir", default="", help="plan folder that names the report (default: the folder holding --anchors)")
    p.add_argument("--gate", choices=("plan", "dev"), default="plan")
    p.add_argument("--repo", default="", help="the repository of the runs, as the runs name it; needed when several have runs in this phase")
    p.add_argument("--item", action="append", default=[], help="plan item id; repeatable (default: every item with a run)")
    p.add_argument("--fixture-checks", action="append", default=[], metavar="FILE",
                   help="check-fixtures JSON output, oldest first; repeatable")
    p.add_argument("--tuning-result", action="append", default=[], metavar="FILE",
                   help="tournament result_vars.json, oldest first; repeatable")
    p.add_argument("--drift-file", default="", help="drift review JSON (assets/schemas/drift-review.schema.json)")
    p.add_argument("--out", default="", help="output folder (default: reports_dir from .sc/plan-anchor/settings.yaml, "
                   "else site/reports/plan-anchor; references/html-reporting-guidelines.md)")
    p.add_argument("--name", default="", help="file stem of the page, sidecar and panel folder (default YYYYMMDD-HHMMSS-<kind>-<subject>, "
                   "kind change, trace or cleanup)")
    p.add_argument("--title", default="")
    p.add_argument("--repository-root", default=".", help="where .sc/plan-anchor/settings.yaml is looked up (default: .)")
    return p


def _print(envelope: dict) -> None:
    print(json.dumps(envelope, indent=2, sort_keys=True, ensure_ascii=False))


def main(argv: Optional[list] = None, run: Runner = run_command) -> int:
    try:
        args = _parser().parse_args(argv)
    except UsageError as exc:
        _print({"success": False, "data": None, "error": ToolError(
            "VALIDATION.INPUT", str(exc), "Run 'change_report.py --help' for the accepted arguments.").to_json()})
        return ERROR_EXIT
    try:
        outcome = build(args, run)
    except Exception as exc:  # a bug, not an expected failure
        _print({"success": False, "data": None, "error": ToolError(
            "SCRIPT.INTERNAL", f"{type(exc).__name__}: {exc}", "Report this with the command line that produced it.").to_json()})
        return ERROR_EXIT
    if isinstance(outcome, Err):
        e = outcome.error
        _print({"success": False, "data": dict(e.data) if e.data is not None else None, "error": e.to_json()})
        return ERROR_EXIT
    _print({"success": True, "data": outcome.value, "error": None})
    return 0


if __name__ == "__main__":
    sys.exit(run_main(main))
