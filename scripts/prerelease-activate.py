#!/usr/bin/env python3
"""Activate or verify the ATM prerelease selected by sc-publish."""
import argparse
import os
from pathlib import Path
import subprocess
import sys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument('--selector-dir', type=Path, required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--verify', action='store_true')
    args = parser.parse_args()
    suffix = '.exe' if os.name == 'nt' else ''
    cli = args.selector_dir / f'atm{suffix}'
    daemon = args.selector_dir / f'atm-daemon{suffix}'
    if args.verify:
        return subprocess.run([str(cli), '--version'], check=False).returncode
    switch = Path(__file__).resolve().parents[1] / '.claude/skills/daemon-switch/scripts/daemon-switch.py'
    return subprocess.run([
        sys.executable, str(switch), 'switch', '--prerelease', args.version, '--yes',
        '--cli-link', str(cli), '--daemon-link', str(daemon),
        '--discover-managed-service', '--allow-missing-managed-service',
    ], check=False).returncode


if __name__ == '__main__':
    raise SystemExit(main())
