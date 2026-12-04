#!/usr/bin/env python3
"""Provision the latest supported sc-compose Python bindings for publish-kit scripts."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path


# The published wheel provides bindings only; publisher agents use their
# consumer's CLI and do not import these bindings directly.
SC_COMPOSE_MINIMUM_VERSION = "1.9.0"
_VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.-]+)?$")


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


def version_meets_minimum(installed: str, minimum: str = SC_COMPOSE_MINIMUM_VERSION) -> bool:
    """Return whether an installed semantic version meets the supported floor."""
    observed = _VERSION_RE.fullmatch(installed)
    required = _VERSION_RE.fullmatch(minimum)
    if observed is None or required is None:
        return False
    return tuple(map(int, observed.groups())) >= tuple(map(int, required.groups()))


def require_minimum_version(installed: str) -> None:
    """Fail unless the managed wheel meets the package's minimum version."""
    if not version_meets_minimum(installed):
        raise SystemExit(
            "managed environment has incompatible sc-compose wheel: "
            f"found {installed!r}; required >= {SC_COMPOSE_MINIMUM_VERSION}."
        )


def install_latest_wheel(python: Path) -> None:
    """Install the latest published wheel at or above the supported floor."""
    subprocess.run(
        [
            str(python),
            "-m",
            "pip",
            "install",
            "--upgrade",
            "--disable-pip-version-check",
            f"sc-compose>={SC_COMPOSE_MINIMUM_VERSION}",
        ],
        check=True,
        stdout=sys.stderr,
    )


def provision_latest_wheel(python: Path) -> None:
    """Upgrade the managed environment to the latest wheel and verify its floor."""
    install_latest_wheel(python)
    existing = installed_version(python)
    if existing is None:
        raise SystemExit(
            "managed environment has incompatible sc-compose wheel: "
            "installation completed but its version could not be determined"
        )
    require_minimum_version(existing)


def renderer_cli_path(venv: Path) -> Path:
    """Return the platform-specific renderer CLI path in a virtual environment."""
    directory = "Scripts" if sys.platform == "win32" else "bin"
    return venv / directory / "renderer"


def write_cli_wrapper(venv: Path, python: Path) -> Path:
    """Write a `sc-compose render` compatible CLI that uses the latest wheel."""
    wrapper = renderer_cli_path(venv)
    wrapper.parent.mkdir(parents=True, exist_ok=True)
    wrapper.write_text(
        f"""#!{python}
import argparse
import json
from pathlib import Path

import sc_compose


def main() -> int:
    parser = argparse.ArgumentParser(description="sc-compose renderer CLI")
    parser.add_argument("command", choices=["render"])
    parser.add_argument("--mode", required=True, choices=["file"])
    parser.add_argument("--root", required=True)
    parser.add_argument("--file", required=True)
    parser.add_argument("--var-file", required=True)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    variables = json.loads(Path(args.var_file).read_text(encoding="utf-8"))
    request = sc_compose.ComposeRequest(
        root=args.root,
        mode=sc_compose.ComposeMode.file(args.file),
        vars_input=variables,
        policy=sc_compose.ComposePolicy(strict_undeclared_variables=False),
    )
    Path(args.output).write_text(sc_compose.compose_file(request).rendered_text, encoding="utf-8")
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

    provision_latest_wheel(python)
    if args.write_cli:
        write_cli_wrapper(venv, python)
    print(python)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
