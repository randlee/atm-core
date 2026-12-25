#!/usr/bin/env python3
"""Activate or verify the ATM prerelease selected by sc-publish."""
import argparse
import os
from pathlib import Path
import subprocess
import sys


def activation_command(selector_dir: Path, version: str) -> list[str]:
    suffix = '.exe' if os.name == 'nt' else ''
    switch = Path(__file__).resolve().parents[1] / '.claude/skills/daemon-switch/scripts/daemon-switch.py'
    return [
        sys.executable, str(switch), 'switch', '--prerelease', version, '--yes',
        '--cli-link', str(selector_dir / f'atm{suffix}'),
        '--daemon-link', str(selector_dir / f'atm-daemon{suffix}'),
        '--discover-managed-service', '--allow-missing-managed-service',
    ]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument('--selector-dir', type=Path, required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--verify', action='store_true')
    args = parser.parse_args()
    suffix = '.exe' if os.name == 'nt' else ''
    cli = args.selector_dir / f'atm{suffix}'
    if args.verify:
        return subprocess.run([str(cli), '--version'], check=False).returncode
    return subprocess.run(activation_command(args.selector_dir, args.version), check=False).returncode


if __name__ == '__main__':
    raise SystemExit(main())
