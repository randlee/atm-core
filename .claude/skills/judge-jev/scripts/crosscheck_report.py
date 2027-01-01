# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pyyaml>=5.1",
#   "sc-decidr==0.6.5",
# ]
# ///
"""Offline crosscheck reports. See references/crosscheck-report.md.

  python3 crosscheck_report.py RUN_ID [RUN_ID ...] --index index.json --subject sc-agent

Only judge-jev's tables and the saved index JSON are read. Markup belongs to runtime templates;
this module calls no model and assembles no HTML. Requires sc-compose
on PATH and PyYAML for judge-jev's existing settings boundary.
"""
from __future__ import annotations

import datetime as dt
from decimal import Decimal
import hashlib
import json
import math
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from result import Err, Ok, Parser, Result, ToolError, Usage, dependency_exit, err, run_main
_no_client = None
try:
    import jev_store
    from jev_store import CROSSCHECK_RELATIONS as RELATIONS
except ImportError as _exc:
    if __name__ != "__main__":
        raise
    _no_client = _exc  # reported after the arguments are read, so --help works without the wheel
import judge_jev_settings as settings

TEMPLATES = Path(__file__).resolve().parent.parent / "assets" / "crosscheck-report"
SCHEMA = "judge-jev/crosscheck-report/1"
RESTRICTIONS = ("A restricts B", "B restricts A", "both")


class InvalidInput(Exception):
    pass


def require(condition, message):
    if not condition:
        raise InvalidInput(message)


def json_bytes(value):
    return (json.dumps(value, indent=2, ensure_ascii=False, allow_nan=False) + "\n").encode("utf-8")


def load(path):
    raw = Path(path).read_bytes()
    try:
        def invalid_constant(value):
            raise InvalidInput(f"{path}: invalid JSON constant {value}")
        data = json.loads(raw.decode("utf-8"), parse_constant=invalid_constant)
    except (ValueError, UnicodeError) as exc:
        raise InvalidInput(f"{path}: unreadable JSON: {exc}") from exc
    return data, raw


def probability(value):
    return type(value) in (int, float) and 0 <= value <= 1 and math.isfinite(value)


def record_text(table, record):
    rid = record["id"]
    if table == "decisions":
        decision = record.get("decision")
        require(isinstance(decision, dict), f"{rid}: missing decision text")
        text = decision.get("text")
        require(isinstance(text, str) and text.strip(), f"{rid}: missing decision text")
        return text
    section = record.get("requirement_statement")
    require(isinstance(section, dict), f"{rid}: missing requirement text")
    context = section.get("text", "")
    statements = section.get("statements")
    require(isinstance(context, str) and isinstance(statements, list) and statements, f"{rid}: missing requirement text")
    require(all(isinstance(x, dict) and isinstance(x.get("text"), str) and x["text"].strip() for x in statements), f"{rid}: invalid statements")
    return jev_store.crosscheck_text(record)


def stored(run_ids) -> Result[list, ToolError]:
    """[(run id, crosscheck output, its bytes)] of the runs, from judge-jev's tables."""
    documents = []
    for run_id in run_ids:
        read = jev_store.crosscheck_result(run_id)
        if isinstance(read, Err):
            return err(read.error.code, read.error.message, read.error.action)
        documents.append((run_id, read.value, json_bytes(read.value)))
    return Ok(documents)


def prepare(args, documents) -> Result[tuple, ToolError]:
    """Validate all inputs before rendering; preserve directed entries and raw values."""
    try:
        index, index_raw = load(args.index)
        require(isinstance(index, dict), "The index must be a Raptor JSON object")
        metadata = index.get("metadata")
        require(isinstance(metadata, dict) and isinstance(metadata.get("repository"), str) and metadata["repository"], "The index needs metadata.repository")
        require(isinstance(metadata.get("generated"), str) and metadata["generated"], "The index needs metadata.generated")
        records = {}
        for table in ("requirements", "decisions"):
            require(isinstance(index.get(table), list), f"The index needs a {table} list")
            for record in index[table]:
                require(isinstance(record, dict) and isinstance(record.get("id"), str), f"Invalid {table} record")
                require(record["id"] not in records, f"Duplicate index record {record['id']}")
                records[record["id"]] = (table, record)
        entries, inputs, copies, models = [], [], [], set()
        requests = 0
        texts = {}
        for number, (path, document, raw) in enumerate(documents, 1):
            require(isinstance(document, dict) and document.get("success") is True, f"{path}: expected a successful crosscheck result")
            data = document.get("data")
            if not isinstance(data, dict):
                raise InvalidInput(f"{path}: expected completed crosscheck entries, not a dry run")
            require(data.get("dry_run") is False and isinstance(data.get("entries"), list), f"{path}: expected completed crosscheck entries, not a dry run")
            require(type(data.get("requests")) is int and data["requests"] >= 0, f"{path}: invalid request count")
            require(type(data.get("pairs")) is int and data["pairs"] == len(data["entries"]), f"{path}: pair count differs from entries")
            requests += data["requests"]
            named = data.get("models", [])
            require(isinstance(named, list) and all(isinstance(x, str) for x in named), f"{path}: invalid model names")
            models.update(named)
            if isinstance(data.get("model"), str):
                models.add(data["model"])
            saved = f"xc-{number:03d}.json"
            inputs.append({"file": saved, "original_name": path, "sha256": hashlib.sha256(raw).hexdigest(), "result": document})
            copies.append((saved, raw))
            for row, entry in enumerate(data["entries"], 1):
                require(isinstance(entry, dict), f"{path}: entry {row} must be an object")
                require("statement_index" in entry, f"{path}: entry {row} is missing statement_index")
                aid, bid = entry.get("item"), entry.get("partner")
                require(isinstance(aid, str) and aid in records and isinstance(bid, str) and bid in records, f"{path}: entry {row} names a record absent from the index")
                require(probability(entry.get("overlap_p")), f"{path}: entry {row} has invalid overlap_p")
                relation = entry.get("relation")
                require(isinstance(relation, dict) and set(relation) == set(RELATIONS) and all(probability(p) for p in relation.values()), f"{path}: entry {row} needs all five relation probabilities in [0,1]")
                index_number = entry.get("statement_index")
                if index_number is None:
                    require(entry.get("statement") is None, f"{path}: entry {row} has statement text without an index")
                    if bid not in texts:
                        texts[bid] = record_text(*records[bid])
                    btext = texts[bid]
                else:
                    table, record = records[bid]
                    require(table == "requirements", f"{bid}: no requirement statements")
                    section = record.get("requirement_statement")
                    require(isinstance(section, dict), f"{bid}: no requirement statements")
                    statements = section.get("statements", [])
                    require(type(index_number) is int and index_number >= 1 and isinstance(statements, list) and index_number <= len(statements), f"{path}: entry {row} has a statement absent from the index")
                    statement = statements[index_number - 1]
                    require(isinstance(statement, dict) and isinstance(entry.get("statement"), str) and statement.get("text") == entry["statement"], f"{path}: {bid}.s{index_number} differs from the supplied index; use the original snapshot")
                    btext = entry["statement"]
                if aid not in texts:
                    texts[aid] = record_text(*records[aid])
                # Add the saved decimal probabilities without binary addition artifacts.
                restriction_sum = float(sum(Decimal(str(relation[c])) for c in RESTRICTIONS))
                entries.append({**entry, "a_text": texts[aid], "b_text": btext, "source": {"file": saved, "row": row},
                                "restriction_sum": restriction_sum, "ordinal": len(entries) + 1})
        def order(entry, metric):
            return (-entry[metric], entry["item"], entry["partner"], entry["statement_index"] or 0, entry["ordinal"])
        restriction = sorted((e for e in entries if e["restriction_sum"] >= args.restriction_cutoff), key=lambda e: order(e, "restriction_sum"))
        overlap = sorted((e for e in entries if e["overlap_p"] >= args.overlap_cutoff), key=lambda e: order(e, "overlap_p"))
        identity = {"file": "index.json", "repository": metadata["repository"], "generated": metadata["generated"], "sha256": hashlib.sha256(index_raw).hexdigest()}
        model = {"schema": SCHEMA, "index_identity": identity, "inputs": inputs, "entries": entries, "models": sorted(models),
                 "cutoffs": {"restriction": args.restriction_cutoff, "overlap": args.overlap_cutoff},
                 "lists": {"restriction": [e["ordinal"] for e in restriction], "overlap": [e["ordinal"] for e in overlap]},
                 "totals": {"records": len({rid for e in entries for rid in (e["item"], e["partner"])}), "entries": len(entries),
                            "requests": requests, "restriction_shown": len(restriction), "overlap_shown": len(overlap)}}
        copies += [("index.json", index_raw), ("index-identity.json", json_bytes(identity))]
        return Ok((model, copies, restriction, overlap))
    except InvalidInput as exc:
        return err("REPORT.INPUT", str(exc), "Use completed crosscheck runs and the matching saved Raptor index.")
    except OSError as exc:
        return err("SCRIPT.IO", str(exc), "Check the input paths and read permissions.")


def location(args, now) -> Result[tuple, ToolError]:
    if args.out:
        out = Path(args.out).resolve()
    else:
        current = settings.effective_settings(Path(args.repository_root))
        if isinstance(current, Err):
            return current
        setting, path = current.value.settings, current.value.path
        base = path.parent.parent.parent if path else Path(args.repository_root).resolve()
        rel = setting.reports_dir if setting and setting.reports_dir is not None else settings.REPORTS_DIR_DEFAULT
        out = (base / rel).resolve()
    if args.name:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", args.name):
            return err("VALIDATION.INPUT", "--name must be a filename stem without path separators", "Use the existing report name for a rebuild.")
        return Ok((out, args.name))
    subject = re.sub(r"[^A-Za-z0-9_.-]+", "-", args.subject or Path(args.repository_root).resolve().name).strip("-.")[:64] or "records"
    stem = now.strftime("%Y%m%d-%H%M%S") + "-crosscheck-" + subject
    name, count = stem, 1
    while any((out / (name + suffix)).exists() for suffix in ("", ".html", ".json")):
        count += 1
        name = stem + f"-{count}"
    return Ok((out, name))


def render(binary, template, variables, target, scratch, runner) -> Result[str, ToolError]:
    varfile = scratch / (target.name + ".vars.json")
    varfile.write_bytes(json_bytes(variables))
    command = [binary, "render", "--root", str(TEMPLATES), "--file", str(TEMPLATES / template),
               "--var-file", str(varfile), "--strict", "--check-render", "--output", str(target)]
    try:
        result = runner(command, cwd=scratch, capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
    except OSError as exc:
        return err("DEPENDENCY.SC_COMPOSE", str(exc), "Install the sc-compose CLI and put it on PATH.")
    if result.returncode:
        return err("RENDER.FAILED", f"{template}: sc-compose exited {result.returncode}: {result.stderr[-1500:]}", "Fix the template or inputs and rebuild.")
    return Ok(target.read_text(encoding="utf-8"))


def panel_vars(entry, kind, rank):
    b = entry["partner"] + (f".s{entry['statement_index']}" if entry["statement_index"] is not None else "")
    context = f"A: {entry['item']}\n{entry['a_text']}\n\nB: {b}\n{entry['b_text']}"
    return {"dom": f"{kind}-{rank}", "a_id": entry["item"], "b_id": b, "a_text": entry["a_text"], "b_text": entry["b_text"],
            "overlap": str(entry["overlap_p"]), "restriction": f"{entry['restriction_sum']:.6g}",
            "relations": [{"label": c, "value": str(entry["relation"][c])} for c in RELATIONS],
            "copy_json": json.dumps(entry, indent=2, ensure_ascii=False, allow_nan=False), "context_text": context,
            "source": entry["source"]["file"] + ":" + str(entry["source"]["row"])}


def publish(stage, out, name):
    """Replace only this bundle, with rollback if publication fails; HTML is published last."""
    names = [name, name + ".json", name + ".html"]
    existing = [rel for rel in names if (out / rel).exists()]
    if existing:
        try:
            previous, _ = load(out / (name + ".json"))
            require(isinstance(previous, dict) and previous.get("schema") == SCHEMA, "--name would replace files not owned by a crosscheck report")
        except (OSError, InvalidInput) as exc:
            raise InvalidInput(f"{out / name}: choose another --name: {exc}") from exc
    backup = stage / "previous"
    backup.mkdir()
    try:
        for rel in existing:
            (out / rel).rename(backup / rel)
        for rel in names:
            (stage / rel).rename(out / rel)
    except BaseException:
        # Read actual rename outcomes: an interrupt can arrive after a rename
        # completed but before Python records its completion.
        for rel in reversed(names):
            path = out / rel
            if not (stage / rel).exists() and path.exists():
                if path.is_dir():
                    shutil.rmtree(path)
                else:
                    path.unlink()
        for rel in names:
            if (backup / rel).exists():
                (backup / rel).rename(out / rel)
        raise


def build(args, documents, *, runner=subprocess.run, now=None) -> Result[dict, ToolError]:
    for flag in ("restriction_cutoff", "overlap_cutoff"):
        if not probability(getattr(args, flag)):
            return err("VALIDATION.INPUT", f"--{flag.replace('_', '-')} must be in [0,1]", "Supply a finite probability.")
    prepared = prepare(args, documents)
    if isinstance(prepared, Err):
        return prepared
    now = now or dt.datetime.now(dt.timezone.utc)
    found = location(args, now)
    if isinstance(found, Err):
        return found
    out, name = found.value
    binary = shutil.which("sc-compose")
    if not binary:
        return err("DEPENDENCY.SC_COMPOSE", "sc-compose is not on PATH", "Install sc-compose 1.10.1 or newer.")
    model, copies, restriction, overlap = prepared.value
    model.update(name=name, generated_at=now.strftime("%Y-%m-%d %H:%M UTC"), title=args.title or "Crosscheck: " + (args.subject or model["index_identity"]["repository"]))
    try:
        out.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=".crosscheck-build-", dir=out) as directory:
            stage = Path(directory)
            panels_dir = stage / name
            sources = panels_dir / "sources"
            sources.mkdir(parents=True)
            for filename, raw in copies:
                (sources / filename).write_bytes(raw)
            panel_paths, lists = [], {"restriction": [], "overlap": []}
            panels = [(kind, rank, panel_vars(entry, kind, rank))
                      for kind, entries in (("restriction", restriction), ("overlap", overlap))
                      for rank, entry in enumerate(entries, 1)]
            if panels:
                rendered = render(binary, "entry.xhtml.j2", {"entries": [values for _kind, _rank, values in panels]},
                                  stage / "entries.xhtml", stage, runner)
                if isinstance(rendered, Err):
                    return rendered
                sections = rendered.value.removesuffix("\n</entries>").split("\n<!-- entry -->\n")[1:]
                for (kind, rank, _values), section in zip(panels, sections):
                    target = panels_dir / f"{kind}-{rank:04d}.xhtml"
                    target.write_bytes(section.encode("utf-8"))
                    lists[kind].append(section)
                    panel_paths.append(name + "/" + target.name)
            model["panels"] = panel_paths
            model["sources"] = [name + "/sources/" + filename for filename, _ in copies]
            (stage / (name + ".json")).write_bytes(json_bytes(model))
            metadata = [{"label": "Title", "value": model["title"]}, {"label": "Generated", "value": model["generated_at"]},
                        {"label": "Models", "value": ", ".join(model["models"]) or "not recorded"},
                        {"label": "Restriction display cutoff", "value": str(args.restriction_cutoff)},
                        {"label": "Overlap display cutoff", "value": str(args.overlap_cutoff)}]
            page_vars = {"metadata_rows": metadata, "total_rows": [{"label": k.replace("_", " "), "value": str(v)} for k, v in model["totals"].items()],
                         "restriction_panels": lists["restriction"], "overlap_panels": lists["overlap"],
                         "source_links": [{"label": path.rsplit("/", 1)[-1], "href": path} for path in model["sources"]],
                         "sidecar_links": [{"label": "Whole report data (JSON)", "href": name + ".json"}]}
            rendered = render(binary, "page.html.j2", page_vars, stage / (name + ".html"), stage, runner)
            if isinstance(rendered, Err):
                return rendered
            link = render(binary, "index-entry.xhtml.j2", {"label": name, "href": name + ".html"}, stage / "index-entry.xhtml", stage, runner)
            if isinstance(link, Err):
                return link
            publish(stage, out, name)
        return Ok({"html": str(out / (name + ".html")), "sidecar": str(out / (name + ".json")),
                   "panels": [str(out / p) for p in panel_paths], "sources": [str(out / p) for p in model["sources"]],
                   "index_entry": link.value.strip(), "totals": model["totals"], "cutoffs": model["cutoffs"]})
    except InvalidInput as exc:
        return err("REPORT.OUTPUT_CONFLICT", str(exc), "Use a new report name or the existing crosscheck report name.")
    except (OSError, UnicodeError) as exc:
        return err("SCRIPT.IO", str(exc), "Check output permissions and rerun the command.")


def parser():
    p = Parser(description=__doc__)
    p.add_argument("runs", nargs="+", metavar="RUN_ID", help="the run_id of each completed crosscheck; directed entries are retained")
    p.add_argument("--index", required=True, help="the matching saved Raptor index JSON")
    p.add_argument("--repository-root", default=".", help="settings lookup starts here")
    p.add_argument("--subject", default="", help="subject in the stamped report name")
    p.add_argument("--title", default="")
    p.add_argument("--out", default="", help="override reports_dir only for an owner-named folder")
    p.add_argument("--name", default="", help="existing report stem for a rebuild (otherwise a new UTC-stamped name)")
    p.add_argument("--restriction-cutoff", type=float, default=.6, help="reading-list display cutoff, default .6")
    p.add_argument("--overlap-cutoff", type=float, default=.9, help="reading-list display cutoff, default .9")
    return p


def main(argv=None, *, now=None):
    try:
        args = parser().parse_args(argv)
        if _no_client is not None:
            dependency_exit("DEPENDENCY.SC_DECIDR", _no_client, "sc-decidr==0.6.5")
        documents = stored(args.runs)
        result = documents if isinstance(documents, Err) else build(args, documents.value, now=now)
    except Usage as exc:
        result = err("VALIDATION.INPUT", str(exc), "Run crosscheck_report.py --help.")
    except Exception as exc:
        result = err("SCRIPT.INTERNAL", f"{type(exc).__name__}: {exc}", "Report the command and inputs that produced this error.")
    if isinstance(result, Err):
        print(json.dumps({"success": False, "data": None, "error": result.error.to_json()}, ensure_ascii=False, indent=2))
        return 2
    print(json.dumps({"success": True, "data": result.value, "error": None}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(run_main(main))
