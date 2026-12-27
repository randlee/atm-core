#!/usr/bin/env python3
"""Find a pinned profile interpreter without importing packages in ATM's Python 3.8."""

import configparser
import os
import re
import subprocess
import sys
from pathlib import Path


# ADR-ABD-0001: use the primary checkout; on failure return the directory itself, like the global hook
def repo_root(path, primary=True):
    git = ["git", "-C", str(path), "rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"]
    try:
        out = subprocess.run(git, check=False, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    except Exception:  # noqa: BLE001 - git lookup failure falls back to the supplied directory
        return Path(path).resolve()
    lines = out.stdout.splitlines()
    if out.returncode or len(lines) != 2:
        return Path(path).resolve()
    return Path(lines[1]).parent if primary and lines[1].endswith("/.git") else Path(lines[0])


# REQ-ABD-0081: the version-specific virtual environment named by the profile's SKILL.md version
def selected(repo, profile=None):
    profile = profile or os.environ.get("ATM_BD_PROFILE")
    if not profile:
        names = []
        for skill in (repo / ".claude/skills").glob("*/SKILL.md"):
            name = skill.parent.name
            owner = repo / ".atm-bd" / name
            has_data = (owner / "roles").is_dir() or (owner / "formulas").is_dir()
            if owner.is_dir() and has_data:
                names.append(name)
        if len(names) != 1:
            message = "PROFILE_AMBIGUOUS: set ATM_BD_PROFILE=<profile>"
            raise ValueError(message + " to select an installed profile")
        profile = names[0]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", profile):
        message = "PROFILE_INVALID: set ATM_BD_PROFILE"
        raise ValueError(message + " to an installed profile name")
    skill = repo / ".claude/skills" / profile / "SKILL.md"
    text = skill.read_text(encoding="utf-8")
    match = re.search(r"(?m)^version:\s*['\"]?([^\s'\"]+)", text)
    if not match:
        raise ValueError(f"PROFILE_VERSION_INVALID: {skill} needs a version")
    version = match.group(1)
    if not re.fullmatch(r"[0-9A-Za-z.+!_-]+", version):
        raise ValueError(f"PROFILE_VERSION_INVALID: invalid version in {skill}")
    base = Path.home() / ".local/share/atm-bd"
    found = []
    for tree in ("venvs", "dogfood"):
        for env in (base / tree).glob("*-" + version):
            pattern = "lib/python*/site-packages/*.dist-info/entry_points.txt"
            for metadata in env.glob(pattern):
                parser = configparser.ConfigParser()
                parser.read(str(metadata), encoding="utf-8")
                has_entry = parser.has_option("atm_bd.plugins", profile)
                if has_entry and (env / "bin/python").is_file():
                    found.append(env / "bin/python")
    if len(found) != 1:
        raise ValueError(
            f"PROFILE_ENVIRONMENT_AMBIGUOUS: expected one {profile} {version} environment, found {len(found)}; run atm-bd install {profile} {version}"
        )
    return found[0]


if __name__ == "__main__":
    try:
        # ADR-ABD-0001: select the environment from the primary checkout
        print(selected(repo_root(Path.cwd()), sys.argv[1] if len(sys.argv) > 1 else None))
    except (OSError, ValueError, configparser.Error) as error:
        print(str(error), file=sys.stderr)
        sys.exit(2)
