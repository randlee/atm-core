# Records: looking up any REQ, NFR or ADR id

Every agent reading or citing record ids uses hexide-bd's single Raptor database for both atm-bd (REQ-ABT, REQ-ABL, ...) and hexide-bd (REQ-HXB, NFR-HXB, ...). Never read another repository's record Markdown directly.

`.sc/raptor/records.db` is generated, ignored and not committed. Rebuild whenever either repository's records change; write the imported atm-bd revision next to judge evidence.

```python
from pathlib import Path
import subprocess

raptor = Path("<raptor checkout, branch integration/judge-jev, with .venv>")
python = str(raptor / ".venv/bin/python")
atm_bd = "<atm-bd checkout: develop, or the branch whose records you cite>"
database = ".sc/raptor/records.db"
for root, output in ((atm_bd, "<tmp>/atm-bd.json"), (".", "<tmp>/hexide-bd.json")):
    subprocess.run(
        [
            python,
            str(raptor / "scripts/extract.py"),
            "--project-root",
            root,
            "--output",
            output,
        ],
        check=True,
    )  # must print "issues": 0
    subprocess.run(
        [python, str(raptor / "scripts/load_sqlite.py"), output, database], check=True
    )
subprocess.run(
    [python, str(raptor / "scripts/raptor_query.py"), "list", "--db", database],
    check=True,
)
subprocess.run(
    [
        python,
        str(raptor / "scripts/raptor_query.py"),
        "get",
        "REQ-ABT-0010",
        "REQ-HXB-0001",
        "--db",
        database,
    ],
    check=True,
)
```

Look up records: `subprocess.run([python, str(raptor / "scripts/raptor_query.py"), "get", "<id>", "--db", database], check=True)`.

Import atm-bd from develop; for records or definitions cited from an open atm-bd PR, import its branch and name its revision.
