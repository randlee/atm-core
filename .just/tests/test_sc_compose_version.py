"""Deterministic checks for the sc-compose minimum-version contract."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import subprocess
import sys
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[2]
PIN_FILE = ROOT / "tools" / "bootstrap.toml"
BOOTSTRAP_FILE = ROOT / "tools" / "bootstrap.py"
SPEC = importlib.util.spec_from_file_location("sc_compose_bootstrap", BOOTSTRAP_FILE)
assert SPEC is not None and SPEC.loader is not None
BOOTSTRAP = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = BOOTSTRAP
SPEC.loader.exec_module(BOOTSTRAP)


class ScComposeVersionTests(unittest.TestCase):
    def test_manifest_floor_accepts_newer_cli_and_wheel_releases(self) -> None:
        manifest = tomllib.loads(PIN_FILE.read_text(encoding="utf-8"))
        minimum = manifest["sc-compose"]["minimum_version"]
        self.assertEqual(minimum, "1.10.1")
        self.assertTrue(BOOTSTRAP.sc_compose_version_matches(minimum, minimum))
        self.assertTrue(BOOTSTRAP.sc_compose_version_matches("1.10.2", minimum))
        self.assertTrue(BOOTSTRAP.sc_compose_version_matches("2.0.0", minimum))
        self.assertFalse(BOOTSTRAP.sc_compose_version_matches("1.8.9", minimum))
        self.assertFalse(BOOTSTRAP.sc_compose_version_matches("1.10.1rc1", minimum))

    def test_bootstrap_resolves_latest_release_without_an_exact_pin(self) -> None:
        source = BOOTSTRAP_FILE.read_text(encoding="utf-8")
        self.assertIn("/releases/latest", source)
        self.assertIn("sc_compose_minimum", source)
        self.assertNotIn('["sc-compose"]["version"]', source)

    def test_sc_compose_logs_are_ignored_and_absent_from_untracked_manifest_input(self) -> None:
        generated = ".sc-compose/logs/local-version-check.jsonl"
        ignored = subprocess.run(
            ["git", "check-ignore", "--quiet", generated], cwd=ROOT, check=False
        )
        self.assertEqual(ignored.returncode, 0, f"{generated} must be ignored by {ROOT / '.gitignore'}")
        untracked = subprocess.check_output(
            ["git", "ls-files", "--others", "--exclude-standard"], cwd=ROOT, text=True
        ).splitlines()
        self.assertNotIn(generated, untracked, "generated sc-compose logs must not enter manifest inputs")


if __name__ == "__main__":
    unittest.main()
