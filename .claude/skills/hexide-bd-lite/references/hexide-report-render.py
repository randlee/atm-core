"""Render ordered report panels, with the architect last, into a report page.

Usage: python3 hexide-report-render.py <out.html> <title> <report.json>...
For index.html, wave rows link to their wave pages and phase.json is included.
"""

import argparse
import json
import subprocess
import tempfile
from collections import Counter
from pathlib import Path

from hexide_outcome import outcome

# Ordered profile panels/page gap: https://github.com/randlee/atm-bd/issues/446


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output")
    parser.add_argument("title")
    parser.add_argument("reports", nargs="*")
    args = parser.parse_args(argv)
    here = Path(__file__).resolve().parent
    output = Path(args.output).resolve()
    rows, sections = [], []
    with tempfile.TemporaryDirectory() as temporary:
        work = Path(temporary)

        def render(template, variables, destination):
            subprocess.run(
                [
                    "sc-compose",
                    "render",
                    "--root",
                    str(here),
                    "--strict",
                    "--check-render",
                    "--file",
                    str(here / template),
                    "--var-file",
                    str(variables),
                    "--output",
                    str(destination),
                ],
                cwd=work,
                check=True,
                timeout=1800,
            )

        for number, filename in enumerate(args.reports, 1):
            report = json.loads(Path(filename).read_text())
            panel_id = f"panel-{number:03d}"
            panel = {
                **report,
                "copy_json": json.dumps(
                    report, ensure_ascii=False, separators=(",", ":")
                ),
                "panel_id": panel_id,
            }
            variables = work / f"{panel_id}.json"
            variables.write_text(json.dumps(panel))
            rendered = work / f"{panel_id}.xhtml"
            render("hexide-wave-report.xhtml.j2", variables, rendered)
            sections.append(rendered.read_text())
            path = Path(filename)
            wave = path.parent.name if len(path.parts) > 1 else "phase"
            triage = report.get("triage") or []
            by_id = {item["id"]: item for item in report["findings"] if "id" in item}
            items = [by_id.get(t["finding"], {}) for t in triage] or report["findings"]
            fallback = "not recorded" if triage else "open"
            outcomes = [
                outcome(x["outcome"]) if x.get("outcome") else fallback for x in items
            ]
            rows.append(
                {
                    "label": f"{wave} {report['reviewer']}",
                    "findings": len(triage or report["findings"]),
                    "outcome": dict(Counter(outcomes)),
                    "fix_beads": len(
                        {item["fix_bead"] for item in triage if item.get("fix_bead")}
                    ),
                    "net_line_delta": report["net_line_delta"],
                    "over_limit": ", ".join(
                        item["crate"]
                        for item in report["crates"]
                        if item["lines"] > item["limit"]
                    ),
                    "href": f"hexide-{wave}-report.html"
                    if output.name == "index.html" and wave.startswith("wave-")
                    else f"#{panel_id}",
                }
            )
        phase = output.parent / "phase.json"
        page = {
            "title": args.title,
            "phase": json.loads(phase.read_text())
            if output.name == "index.html"
            else None,
            "sections": sections,
            "rows": rows,
        }
        variables = work / "page.json"
        variables.write_text(json.dumps(page))
        render("hexide-wave-report.html.j2", variables, output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
