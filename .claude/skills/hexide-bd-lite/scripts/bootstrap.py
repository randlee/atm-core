"""Select the profile interpreter for review and cron entry points."""

import json
import os
import runpy
import sys
from pathlib import Path

TIMEOUT_MS = 2500


def launch(module, profile, fallback, args=()):
    # Replace this helper when atm-bd ships https://github.com/randlee/atm-bd/issues/416.
    try:
        selector = runpy.run_path(".claude/skills/atm-beads/scripts/profile-python.py")[
            "selected"
        ]
        python = str(selector(Path.cwd(), profile))
        os.execv(python, [python, "-m", module, *args])
    except Exception as error:
        if fallback == "review":
            raise SystemExit(
                f"PHASE_CONFIG_INVALID: select {profile} python: {error}; remedy: run `atm-bd install` from the environment that has atm-bd."
            )
        reason = f"CACHE_UNAVAILABLE: select {profile} python: {error}. Run `atm-bd install` again, then retry."
        if fallback == "cron":
            reason = f"PHASE_CONFIG_INVALID step=bootstrap: select {profile} python: {error}; run atm-bd install again"
            print(reason, file=sys.stderr)
        try:
            request = json.loads(sys.stdin.read() or "{}")
        except (ValueError, TypeError):
            request = {}
        if request.get("hook") == "doctor":
            print(json.dumps({"success": False, "message": reason, "findings": []}))
        elif fallback == "cron":
            if request.get("hook") == "cron.stop":
                print('{"stop": false}')
            else:
                print('{"result": "pass-through"}')
