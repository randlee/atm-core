import runpy
from pathlib import Path

TIMEOUT_MS = 2500
CRON_TIMEOUT_MS = 30000
runpy.run_path(str(Path(__file__).with_name("bootstrap.py")))["launch"](
    "hexide_bd.simple_cron",
    Path(__file__).resolve().parents[1].name,
    "cron",
    (Path(__file__).resolve().parents[1].name,),
)
