import runpy
import sys
from pathlib import Path

if __name__ == "__main__":
    runpy.run_path(
        str(Path(__file__).resolve().parents[2] / "hexide-bd-lite/scripts/bootstrap.py")
    )["launch"]("hexide_bd.review_impl", "hexide-bd-lite", "review", sys.argv[1:])
