"""Collect a phase summary (phase.json) for the hexide report index from beads, git and sc-lint.

Usage (in the reports folder, phase-<x>/):
  python3 hexide-phase-collect.py --repo <repo> --beads <dir with .beads> --phase <x>
      --plan docs/plans/phase-<x>/plan.toml --intent docs/plans/phase-<x>/intent.md
      --base <phase base sha> [--sc-lint-cwd <dir>] [--notes notes.json]
Wave points are each wave-<n>/*.json frozen_head; final is origin/integrate/phase-<x>.
--points base:<sha> w1:<sha> ... final:<sha> replaces all of them (reports written before frozen_head was required).
Everything is read from the sources; nothing is estimated. Missing data stays absent.
"""

import argparse
import collections
import datetime as dt
import json
import re
import subprocess
import tempfile
import textwrap
import tomllib
from functools import cache
from pathlib import Path

from atm_bd.bd import Bd, BdError, apply_status_history, blocked_hours
from atm_bd.phase_report import CollectError, load_beads
from atm_bd.phase_report import (
    collect as collect_phase,
)
from atm_bd.phase_report import (
    stage as bead_stage,
)
from atm_bd.phase_report_layout import render as render_phase
from hexide_outcome import outcome

ap = argparse.ArgumentParser()
for a in ("--repo", "--beads", "--phase", "--plan", "--intent"):
    ap.add_argument(a, required=True)
ap.add_argument("--base")
ap.add_argument("--points", nargs="+")
ap.add_argument("--sc-lint-cwd")
ap.add_argument("--notes")
ap.add_argument("--pr")
ap.add_argument("--out", default="phase.json")
A = ap.parse_args()
REPO, PH = Path(A.repo), A.phase


def sh(*cmd, cwd=None, check=True):
    try:
        r = subprocess.run(
            cmd, check=False, cwd=cwd, capture_output=True, text=True, timeout=1800
        )
    except subprocess.TimeoutExpired as error:
        raise SystemExit(
            f"{' '.join(cmd)}: timed out after {error.timeout}s"
        ) from error
    if r.returncode and check:
        raise SystemExit(f"{' '.join(cmd)}: {r.stderr[:400]}")
    return r.stdout if not r.returncode else ""


def git(*a):
    return sh("git", *a, cwd=REPO)


def optional_file(path):
    local = REPO / path
    if local.exists():
        return local.read_text()
    return (
        git("show", f"HEAD:{path}")
        if git("ls-tree", "--name-only", "HEAD", "--", path).strip()
        else ""
    )


def ts(s):
    return dt.datetime.fromisoformat(s) if s else None


def hours(a, b):
    return round((b - a).total_seconds() / 3600, 1) if a and b else 0.0


# A hot-fix has no plan.toml or intent.md: both read as empty.
plan = tomllib.loads(optional_file(A.plan))
intent = optional_file(A.intent)
waves = {w["n"]: w for w in plan.get("waves", [])}
# ANC-143/145: read only the phase's beads through atm-bd's phase-scoped reader, never the whole database.
beads = load_beads(Path(A.beads), PH)
# The phase file may be removed at stop; the plan or phase root bead remains.
cfg = REPO / ".atm-bd" / f"phase-{PH}.toml"
root = plan.get("beads", {}).get("root") or plan.get("root")
if not root and cfg.is_file():
    root = tomllib.loads(cfg.read_text()).get("root")
if not root:
    candidates = [
        i
        for i, b in beads.items()
        if (i == f"phase-{PH}" or i.endswith(f"-phase-{PH}"))
        and b.get("issue_type") == "epic"
    ]
    if len(candidates) != 1:
        raise SystemExit(f"cannot determine phase root for {PH}: {candidates}")
    root = candidates[0]
order = plan.get("beads", {}).get("waves") or [root]
roots = {r: n for n, r in enumerate(order, start=1)}
bead_prefix = re.escape(root.split("-", 1)[0])

SUBJECT = re.compile(rf"({bead_prefix}-[\w.-]+?):")


def bead_of_subject(subject):
    match = SUBJECT.match(subject)
    return match.group(1) if match else None


def short_title(bead_id, width):
    return textwrap.shorten(
        (beads.get(bead_id) or {}).get("title", ""),
        width,
        placeholder="",
        break_on_hyphens=False,
    )


# Intent metrics are not exposed upstream: https://github.com/randlee/atm-bd/issues/446
def deliverable_row(ident, what):
    wave = next((n for n, w in waves.items() if ident in w.get("deliverables", [])), "")
    return {"id": ident, "what": re.sub(r"\*\*|`", "", what), "wave": wave}


def wave_of(i):
    seen = set()
    while i:
        if i in seen:
            raise SystemExit(f"cycle in bead parent chain: {i}")
        seen.add(i)
        if i in roots:
            return roots[i]
        if i == root:
            return 0
        i = (beads.get(i) or {}).get("parent")
    return 0


phase_beads = {i: wave_of(i) for i in beads if wave_of(i) is not None}

headline = {}
try:
    history = Bd(Path(A.beads)).history(sorted(phase_beads))
# atm-bd Bd.history times out on large dolt history: https://github.com/randlee/atm-bd/issues/589; drop the skip when fixed
except BdError as error:
    history, headline["history"] = {}, f"unavailable: {error}"
apply_status_history(beads, history)


def stage(b):
    i, labels = b["id"], b.get("labels") or []
    if "stage:finding" in labels or "quality_wave_review-f" in i:
        return "finding"
    if i.endswith("hexide_wave_triage"):
        return "triage"
    if i.endswith("quality_wave_review"):
        return "qa"
    if "hexide_wave_review" in i:
        return "review"
    s = bead_stage(b)
    if s in ("dev", "fix", "review", "triage", "qa", "land"):
        return s
    if b.get("issue_type") == "decision":
        return "decision"
    return "dev"


bars, agent_h, blocked = [], collections.Counter(), collections.defaultdict(float)
for i, w in phase_beads.items():
    b = beads[i]
    st = stage(b)
    if st == "finding":
        continue
    start = ts(b.get("started_at"))
    end = ts(b.get("closed_at"))
    who = b.get("assignee")
    if start and end and who:
        bars.append(
            {
                "bead": i,
                "agent": who,
                "stage": st,
                "wave": w,
                "start": start,
                "end": end,
            }
        )
        if st in ("dev", "fix"):
            agent_h[who] += hours(start, end)
    for row in b["history"]:
        if row.get("status") == "blocked":
            interval = {i: {"parent": "wave", "history": [row]}}
            blocked[w] += round(blocked_hours(interval, "wave"), 1)

# Bead wave timing/Gantt gap: https://github.com/randlee/atm-bd/issues/446
# Waves: dev start, review start, triage close.
wrows = []
for n in sorted(waves):
    mine = [x for x in bars if x["wave"] == n]
    if not mine:
        continue
    s, e = min(x["start"] for x in mine), max(x["end"] for x in mine)
    rv = [x["start"] for x in mine if x["stage"] in ("review", "qa")]
    tr = [x["end"] for x in mine if x["stage"] == "triage"]
    dv = sum(hours(x["start"], x["end"]) for x in mine if x["stage"] in ("dev", "fix"))
    wrows.append(
        {
            "wave": n,
            "deliverables": ", ".join(waves[n].get("deliverables", [])) or "fix-only",
            "start": s.strftime("%m-%d %H:%M"),
            "end": e.strftime("%m-%d %H:%M"),
            "wall_h": hours(s, e),
            "dev_h": round(dv, 1),
            "freeze_to_triage_h": hours(min(rv), max(tr)) if rv and tr else "",
            "blocked_h": round(blocked.get(n, 0.0), 1),
        }
    )

t0 = min((x["start"] for x in bars), default=None)
t1 = max((x["end"] for x in bars), default=None)

# Crate sizes at each point (sc-lint production lines) and limits.
wave_dirs = sorted((int(p.name.split("-")[1]), p) for p in Path(".").glob("wave-*"))
if A.points:
    points = [p.split(":", 1) for p in A.points]
else:
    if not A.base:
        raise SystemExit("--base or --points is required")
    points = [["base", A.base]]
    for n, wd in wave_dirs:
        heads = {
            json.loads(f.read_text()).get("frozen_head") for f in wd.glob("*.json")
        } - {None, ""}
        if len(heads) != 1:
            raise SystemExit(
                f"{wd}: frozen_head values {sorted(heads)}; need exactly one, else pass --points"
            )
        points.append([f"w{n}", heads.pop()])
    final = sh("git", "rev-parse", f"origin/integrate/phase-{PH}", cwd=REPO)
    points.append(["final", final.strip()])


# Profile production snapshots gap: https://github.com/randlee/atm-bd/issues/446
@cache
def snapshot(sha):
    sh("git", "rev-parse", "--verify", f"{sha}^{{commit}}", cwd=REPO)
    # A point without the repository's sc-lint configuration or Cargo root has no size data.
    if any(
        not git("ls-tree", "--name-only", sha, "--", path).strip()
        for path in ("sc-lint.toml", "Cargo.toml")
    ):
        return None
    with tempfile.TemporaryDirectory(prefix="hexide-collect-") as directory:
        wt = Path(directory) / "worktree"
        sh("git", "worktree", "add", "-q", "--detach", str(wt), sha, cwd=REPO)
        try:
            venv = Path(A.sc_lint_cwd or REPO) / ".sc-lint" / "venv"
            if venv.exists():
                (wt / ".sc-lint").mkdir(exist_ok=True)
                if not (wt / ".sc-lint" / "venv").exists():
                    (wt / ".sc-lint" / "venv").symlink_to(venv)
            cmd = [
                "sc-lint",
                "lint",
                "line-counts",
                "--root",
                ".",
                "--config",
                "sc-lint.toml",
                "--json",
            ]
            totals = json.loads(sh(*cmd, cwd=wt))["data"]["crate_totals"]
            return {r["crate"]: r["prod"] for r in totals}
        finally:
            sh("git", "worktree", "remove", "--force", str(wt), cwd=REPO)


sizes = {name: value for name, sha in points if (value := snapshot(sha)) is not None}
# Partial snapshots cannot support a truthful across-point size comparison.
if len(sizes) != len(points):
    sizes.clear()

limits = dict.fromkeys(plan.get("reduce", []))
limits.update(
    {
        k: v.get("target")
        for k, v in plan.get("budget", {}).items()
        if isinstance(v, dict) and "crate" not in v and k != "removed"
    }
)
crates = sorted({c for s in sizes.values() for c in s} | set(limits)) if sizes else []
crate_rows = [
    {
        "crate": c,
        "limit": limits.get(c, ""),
        "sizes": [sizes[n].get(c, "") for n, _ in points],
        "delta": (sizes[points[-1][0]].get(c, 0) or 0)
        - (sizes[points[0][0]].get(c, 0) or 0),
    }
    for c in crates
]
total = {n: sum(sizes[n].values()) for n, _ in points} if sizes else {}

# Growth uses the same sc-lint production snapshots as the point totals.
contrib = collections.defaultdict(collections.Counter)
rng = f"{points[0][1]}..{points[-1][1]}"
if crate_rows:
    log = git("log", "--no-merges", "--format=%H%x09%P%x09%s", rng, "--", "crates")
    for line in log.splitlines():
        sha, parent, subject = line.split("\t", 2)
        before, after = snapshot(parent), snapshot(sha)
        if before is None or after is None:
            raise SystemExit(
                f"{sha}: production snapshot unavailable; restore sc-lint.toml and Cargo.toml"
            )
        bead = bead_of_subject(subject) or subject[:59]
        for crate in before.keys() | after.keys():
            contrib[crate][bead] += after.get(crate, 0) - before.get(crate, 0)
growth = []
for r in crate_rows:
    top = contrib[r["crate"]].most_common(1)
    if r["delta"] > 0 or top:
        grow = [(k, v) for k, v in contrib[r["crate"]].items() if v > 0]
        grow.sort(key=lambda kv: -kv[1])
        growth.append(
            {
                "crate": r["crate"],
                "delta": r["delta"],
                "top_growth": ", ".join(f"{k} (+{v})" for k, v in grow[:3]),
                "top_title": short_title(grow[0][0], 90) if grow else "",
            }
        )

# Frozen-review metrics gap: https://github.com/randlee/atm-bd/issues/446
# Findings: reviewer signal, repeats, fix verification, caused-by (blame).
fam = collections.defaultdict(collections.Counter)
locs, verify, caused = [], collections.Counter(), collections.Counter()


def reports(wdir):  # names the wave-end steps write
    return sorted(wdir.glob("hexide_wave_review_*.json")) + sorted(
        wdir.glob("quality_wave_review.json")
    )


LOC = re.compile(r"([\w./{}*-]+\.\w+):(\d+)(?:[-–,](\d+))?")
for w, wdir in wave_dirs:
    frozen = None
    for p in reports(wdir):
        n = "quality" if p.name.startswith("quality") else "review"
        d = json.loads(p.read_text())
        frozen = d.get("frozen_head") or frozen
        for f in d["findings"]:
            title = (beads.get(f["id"]) or {}).get("title", "")
            code = re.search(r"\b([A-Z]{2,5}(?:-[A-Z]{1,3})?)-?F?\d{3}\b", title)
            family = (
                "hexide-bd-reviewer"
                if n == "review"
                else (code.group(1) if code else "quality-mgr")
            )
            src = beads.get(f["id"], {}).get("close_reason") or f.get("outcome") or ""
            o = outcome(src)
            fam[family][o] += 1
            fam[family]["total"] += 1
            m = LOC.search(f.get("location", ""))
            if m:
                lo, hi = int(m.group(2)), int(m.group(3) or m.group(2))
                locs.append((w, m.group(1), lo, max(lo, hi), f["id"]))
                if o == "fixed":
                    sha = (src.split() + ["", ""])[1]
                    ok = re.fullmatch(r"[0-9a-f]{7,40}", sha)
                    files = git("show", "--name-only", "--format=", sha) if ok else ""
                    hit = any(
                        m.group(1).split("/")[-1] in x for x in files.splitlines()
                    )
                    verify[
                        "fix touches file" if hit else "fix does not touch file"
                    ] += 1
                if frozen:
                    bl = sh(
                        "git",
                        "blame",
                        "-l",
                        "-L",
                        f"{lo},{lo}",
                        frozen,
                        "--",
                        m.group(1),
                        cwd=REPO,
                        check=False,
                    )
                    if bl:
                        subj = git(
                            "log", "-1", "--format=%s", bl.split()[0].lstrip("^")
                        )
                        caused[bead_of_subject(subj) or "pre-phase or unlabelled"] += 1
                    else:
                        verify["unresolved location"] += 1
reviewers = [
    {
        "reviewer": k,
        "findings": c["total"],
        "fixed": c["fixed"],
        "declined": c["declined"],
        "duplicate": c["duplicate"],
        "decline_rate": f"{round(100 * c['declined'] / c['total'])}%"
        if c["total"]
        else "",
    }
    for k, c in sorted(fam.items(), key=lambda kv: -kv[1]["total"])
]
repeats = []
for i, a in enumerate(locs):
    for b in locs[i + 1 :]:
        if b[0] > a[0] and a[1] == b[1] and a[2] <= b[3] and b[2] <= a[3]:
            repeats.append(
                {
                    "file": a[1],
                    "first": f"wave {a[0]} {a[4]}",
                    "again": f"wave {b[0]} {b[4]}",
                }
            )

# Phase PR: pr_url on the phase-end create_pr bead (--pr for phases that predate it).
meta = [
    (beads[i].get("metadata") or {}) for i in phase_beads if i.endswith("create_pr")
]
url = A.pr or next(
    (m["pr_url"] for m in meta if isinstance(m, dict) and m.get("pr_url")), ""
)
pr = [{"url": url, "number": url.rstrip("/").rsplit("/", 1)[-1]}] if url else []
fixes = [x for x in bars if x["stage"] == "fix"]
wave_reports = [p for _, w in wave_dirs for p in reports(w)]
rows = []
for line in intent.splitlines():
    if numbered := re.match(r"^(\d+)\.\s+(.+?)\s*$", line):
        ident, what = numbered.groups()
        rows.append(deliverable_row(ident, what))
        continue
    m = re.match(r"\|\s*([^|]+?)\s*\|\s*(.*?)\s*\|\s*(.*?)\s*\|\s*(.*?)\s*\|", line)
    if m and (
        re.fullmatch(r"H\d+", m.group(1))
        or any(m.group(1) in w.get("deliverables", []) for w in waves.values())
    ):
        rows.append(deliverable_row(m.group(1), m.group(2)))
notes = json.loads(Path(A.notes).read_text()) if A.notes else {}
for r in rows:
    r["status"] = notes.pop(r["id"], "")
out = {
    "phase": PH,
    "pr": pr[0] if pr else None,
    "base": points[0][1],
    "final": points[-1][1],
    **(
        {
            "start": t0.strftime("%Y-%m-%d %H:%M UTC"),
            "end": t1.strftime("%Y-%m-%d %H:%M UTC"),
            "wall_h": hours(t0, t1),
        }
        if bars
        else {}
    ),
    "headline": {
        **headline,
        **(
            {
                "prod_base": total[points[0][0]],
                "prod_final": total[points[-1][0]],
                "prod_delta": total[points[-1][0]] - total[points[0][0]],
            }
            if sizes
            else {}
        ),
        "dev_hours": round(sum(agent_h.values()), 1),
        **(
            {
                "findings": sum(c["total"] for c in fam.values()),
                "fixed": sum(c["fixed"] for c in fam.values()),
            }
            if wave_reports
            else {}
        ),
        "fix_beads": len(fixes),
    },
    "deliverables": rows,
    "notes": notes,
    "agents": [{"agent": a, "dev_h": round(v, 1)} for a, v in agent_h.most_common()],
    "waves": wrows,
    "points": [n for n, _ in points],
    "crates": crate_rows,
    "totals": [total[n] for n, _ in points] if sizes else [],
    "growth": growth,
    "reviewers": reviewers,
    "repeats": repeats[:40],
    "verify": dict(verify),
    "caused": [
        {
            "bead": k,
            "findings": v,
            "title": short_title(k, 80),
        }
        for k, v in caused.most_common(10)
    ],
}
if bars:
    config = tomllib.loads(cfg.read_text()) if cfg.is_file() else {}
    atm_config = (
        tomllib.loads((REPO / ".atm.toml").read_text())
        if (REPO / ".atm.toml").is_file()
        else {}
    )
    team = (
        config.get("team")
        or (atm_config.get("core") or {}).get("default_team")
        or (atm_config.get("atm") or {}).get("default_team")
    )
    if not team:
        raise SystemExit("cannot determine ATM team for phase report")
    try:
        phase_report = collect_phase(
            Path(A.beads), team, config.get("phase", PH), config.get("root", root)
        )
        report_path = Path(A.out).parent / "phase-report.json"
        report_path.write_text(json.dumps(phase_report, indent=1, default=str) + "\n")
        render_phase(report_path, report_path.with_suffix(".html"))
        out["phase_report"] = "phase-report.html"
    # atm-bd phase_report.collect has no history fallback (BdError): https://github.com/randlee/atm-bd/issues/589; atm task history fails at >=1550 rows (CollectError): https://github.com/randlee/atm-core/issues/2725; drop when both are fixed
    except (BdError, CollectError) as error:
        out["phase_report"] = f"unavailable: {error}"
Path(A.out).write_text(json.dumps(out, indent=1, default=str) + "\n")
print(json.dumps(out["headline"]), len(bars), "bars", len(rows), "deliverables")
