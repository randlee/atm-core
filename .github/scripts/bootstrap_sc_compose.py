#!/usr/bin/env python3
"""Provision the sc-compose Python bindings used by publish-kit scripts."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path


# The minimum renderer version used by every Python invocation in this
# package; any newer release is accepted. The published wheel provides bindings
# only; publisher agents use their consumer's CLI and do not import these
# bindings directly.
SC_COMPOSE_VERSION = "1.9.0"


def python_path(venv: Path) -> Path:
    """Return the platform-specific interpreter path in a virtual environment."""
    directory = "Scripts" if sys.platform == "win32" else "bin"
    executable = "python.exe" if sys.platform == "win32" else "python"
    return venv / directory / executable


def installed_version(python: Path) -> str | None:
    """Return installed distribution metadata before importing the binding module."""
    result = subprocess.run(
        [
            str(python),
            "-c",
            "from importlib.metadata import version; print(version('sc-compose'))",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    return result.stdout.strip() if result.returncode == 0 else None


def meets_floor(installed: str | None) -> bool:
    """Return whether an installed version is at or above the minimum release."""
    match = re.fullmatch(r"(\d+(?:\.\d+)*)(.*)", installed or "")
    if match is None:
        return False
    release = [int(part) for part in match.group(1).split(".")]
    floor = [int(part) for part in SC_COMPOSE_VERSION.split(".")]
    width = max(len(release), len(floor))
    release += [0] * (width - len(release))
    floor += [0] * (width - len(floor))
    if release != floor:
        return release > floor
    # A pre-release or dev build of the floor itself sorts below the floor.
    return match.group(2) == "" or match.group(2).startswith(("+", ".post", "post"))


def require_pinned_version(installed: str) -> None:
    """Fail unless the managed wheel meets the package's minimum version."""
    if not meets_floor(installed):
        raise SystemExit(
            "managed environment has incompatible sc-compose wheel: "
            f"found {installed!r}; required at least {SC_COMPOSE_VERSION}."
        )


def install_pinned_wheel(python: Path) -> None:
    """Install a wheel at or above the package's minimum version."""
    subprocess.run(
        [
            str(python),
            "-m",
            "pip",
            "install",
            "--disable-pip-version-check",
            f"sc-compose>={SC_COMPOSE_VERSION}",
        ],
        check=True,
        stdout=sys.stderr,
    )


def provision_pinned_wheel(python: Path) -> None:
    """Install or upgrade a managed wheel until it meets the minimum version."""
    existing = installed_version(python)
    if not meets_floor(existing):
        install_pinned_wheel(python)
        existing = installed_version(python)
    if existing is None:
        raise SystemExit(
            "managed environment has incompatible sc-compose wheel: "
            "installation completed but its version could not be determined"
        )
    require_pinned_version(existing)


def renderer_cli_path(venv: Path) -> Path:
    """Return the platform-specific renderer CLI path in a virtual environment."""
    directory = "Scripts" if sys.platform == "win32" else "bin"
    return venv / directory / "renderer"


def write_cli_wrapper(venv: Path, python: Path) -> Path:
    """Write a `sc-compose render` compatible CLI that uses the pinned wheel."""
    wrapper = renderer_cli_path(venv)
    wrapper.parent.mkdir(parents=True, exist_ok=True)
    wrapper.write_text(
        f"""#!{python}
import argparse
import json
from pathlib import Path

import sc_compose


def main() -> int:
    parser = argparse.ArgumentParser(description="Pinned sc-compose renderer CLI")
    parser.add_argument("command", choices=["render"])
    parser.add_argument("--mode", required=True, choices=["file"])
    parser.add_argument("--root", required=True)
    parser.add_argument("--file", required=True)
    parser.add_argument("--var-file", required=True)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    variables = json.loads(Path(args.var_file).read_text(encoding="utf-8"))

    # Remove the 1.9.0 fallback when SC_COMPOSE_VERSION is 1.10.0 or later.
    def checked(value):
        if isinstance(value, getattr(sc_compose, "ScError", ())):
            raise SystemExit(value.message)
        return value

    policy = getattr(sc_compose.ComposePolicy, "create", sc_compose.ComposePolicy)
    request = getattr(sc_compose.ComposeRequest, "create", sc_compose.ComposeRequest)
    compose_request = checked(request(
        root=args.root,
        mode=checked(sc_compose.ComposeMode.file(args.file)),
        vars_input=variables,
        policy=checked(policy(strict_undeclared_variables=False)),
    ))
    rendered = checked(sc_compose.compose_file(compose_request)).rendered_text
    Path(args.output).write_text(rendered, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
""",
        encoding="utf-8",
    )
    wrapper.chmod(0o755)
    return wrapper


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--venv", required=True, type=Path, help="managed virtual environment")
    parser.add_argument(
        "--write-cli",
        action="store_true",
        help="also write a sc-compose render compatible CLI into the venv",
    )
    args = parser.parse_args()
    venv = args.venv.resolve()
    python = python_path(venv)
    if not python.is_file():
        subprocess.run([sys.executable, "-m", "venv", str(venv)], check=True)

    provision_pinned_wheel(python)
    if args.write_cli:
        write_cli_wrapper(venv, python)
    print(python)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
