"""ATM-owned prerelease activation and Python dependency synchronization."""
from __future__ import annotations

import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT / '.just') not in sys.path:
    sys.path.insert(0, str(ROOT / '.just'))
import prerelease_tag

spec = importlib.util.spec_from_file_location('prerelease_activate', ROOT / 'scripts/prerelease-activate.py')
activate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(activate)
switch_path = ROOT / '.claude/skills/daemon-switch/scripts/daemon-switch.py'
switch_spec = importlib.util.spec_from_file_location('daemon_switch_activation_test', switch_path)
daemon_switch = importlib.util.module_from_spec(switch_spec)
switch_spec.loader.exec_module(daemon_switch)


class PrereleaseActivationTests(unittest.TestCase):
    def test_activation_passes_selector_paths_as_arguments(self):
        with tempfile.TemporaryDirectory(prefix='atm selectors ') as directory:
            suffix = '.exe' if os.name == 'nt' else ''
            with (mock.patch.object(sys, 'argv', ['activate', '--selector-dir', directory, '--version', '1.7.3']),
                  mock.patch.object(activate.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0)) as run):
                self.assertEqual(activate.main(), 0)
            args = run.call_args.args[0]
            self.assertTrue(switch_path.is_file())
            self.assertEqual(args, [sys.executable, str(switch_path), 'switch', '--prerelease', '1.7.3', '--yes',
                '--cli-link', str(Path(directory) / f'atm{suffix}'),
                '--daemon-link', str(Path(directory) / f'atm-daemon{suffix}'),
                '--discover-managed-service', '--allow-missing-managed-service'])
            parsed = daemon_switch.parser().parse_args(args[2:])
            self.assertEqual(parsed.command, 'switch')
            self.assertEqual(parsed.prerelease, '1.7.3')
            self.assertEqual(parsed.cli_link, str(Path(directory) / f'atm{suffix}'))
            self.assertEqual(parsed.daemon_link, str(Path(directory) / f'atm-daemon{suffix}'))
            self.assertTrue(parsed.yes and parsed.discover_managed_service and parsed.allow_missing_managed_service)

    def test_verification_runs_selected_cli_and_propagates_failure(self):
        with tempfile.TemporaryDirectory(prefix='atm selectors ') as directory:
            suffix = '.exe' if os.name == 'nt' else ''
            with (mock.patch.object(sys, 'argv', ['activate', '--selector-dir', directory, '--version', '1.7.3', '--verify']),
                  mock.patch.object(activate.subprocess, 'run', return_value=subprocess.CompletedProcess([], 7)) as run):
                self.assertEqual(activate.main(), 7)
            self.assertEqual(run.call_args.args[0], [str(Path(directory) / f'atm{suffix}'), '--version'])

    def test_python_pin_update_preserves_unrelated_dependencies(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            crate = root / 'crates' / 'graft'
            dependent = root / 'crates' / 'consumer'
            crate.mkdir(parents=True)
            dependent.mkdir(parents=True)
            (crate / 'pyproject.toml').write_text('[project]\nname = "atm-graft"\n')
            manifest = dependent / 'pyproject.toml'
            manifest.write_text('[project]\nname = "consumer"\ndependencies = ["ATM_Graft>=1.7,<1.8", "other==1.7.2"]\n')
            prerelease_tag.sync_workspace_python_dependencies(root, manifest, '1.7.3')
            self.assertIn('"ATM_Graft==1.7.3"', manifest.read_text())
            self.assertIn('"other==1.7.2"', manifest.read_text())


if __name__ == '__main__':
    unittest.main()
