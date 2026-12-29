"""The native release wheels retain the coverage of prerelease/v1.7.2."""
import json
from pathlib import Path
import subprocess
import sys
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / ".github/scripts"))
from release_python import verify_platforms, wheel_targets

LINUX_PLATFORMS = {
    "manylinux_2_17_x86_64.manylinux2014_x86_64",
    "manylinux_2_17_aarch64.manylinux2014_aarch64",
    "musllinux_1_2_x86_64",
}


class ReleaseWheelMatrixTests(unittest.TestCase):
    def test_musl_leg_rejects_mismatched_runner_target_tag_or_policy(self):
        row = {"id": "musl", "os": "ubuntu-latest", "target": "x86_64-unknown-linux-musl",
               "platform": "musllinux_1_2_x86_64", "manylinux": "musllinux_1_2",
               "container_policy": "musllinux_1_2"}
        for change in ({"os": "windows-latest"}, {"target": "aarch64-unknown-linux-musl"},
                       {"platform": "manylinux_2_17_x86_64.manylinux2014_x86_64"},
                       {"manylinux": "2_17"}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                wheel_targets({"wheels": [{**row, **change}]})

    def test_native_release_matrix_preserves_v172_linux_assets(self):
        result = subprocess.run(
            [sys.executable, ".github/scripts/release_artifacts.py", "python-wheel-matrix",
             "--manifest", "release/publish-artifacts.toml"],
            cwd=ROOT, text=True, capture_output=True, check=True,
        )
        rows = json.loads(result.stdout)["include"]
        for name in ("atm-graft", "atm-query"):
            linux = [row for row in rows if row["name"] == name and "linux" in row.get("target", "")]
            self.assertEqual({row["platform"] for row in linux}, LINUX_PLATFORMS)
            self.assertEqual(len(linux), len(LINUX_PLATFORMS))
            self.assertTrue(all(row["container_policy"] in {"2014", "musllinux_1_2"} for row in linux))

    def test_native_asset_verifier_rejects_missing_and_wrong_platform(self):
        manifest = tomllib.loads((ROOT / "release/publish-artifacts.toml").read_text())
        for distribution in manifest["python_distributions"]:
            if distribution["name"] not in ("atm-graft", "atm-query"):
                continue
            name = distribution["name"].replace("-", "_")
            paths = [Path(f'{name}-1.7.2-cp311-abi3-{wheel["platform"]}.whl')
                     for wheel in distribution["wheels"]]
            verify_platforms(distribution, paths)
            with self.assertRaises(ValueError):
                verify_platforms(distribution, paths[:-1])
            bad = paths.copy()
            bad[0] = Path(f"{name}-1.7.2-cp311-abi3-manylinux_2_38_x86_64.whl")
            with self.assertRaises(ValueError):
                verify_platforms(distribution, bad)

    def test_release_workflows_use_policy_containers(self):
        for workflow in ("prerelease-archive.yml", "release.yml"):
            text = (ROOT / ".github/workflows" / workflow).read_text()
            step = text.split("      - name: Build Linux wheel in policy container\n", 1)[1]
            step = step.split("      - name:", 1)[0]
            self.assertIn("matrix.build_system == 'maturin' && matrix.container_policy != ''", step)
            self.assertIn("uses: PyO3/maturin-action@", step)
            self.assertIn("manylinux: ${{ matrix.container_policy }}", step)
            self.assertIn("target: ${{ matrix.target }}", step)
            self.assertIn("container: ${{ matrix.container }}", step)
            self.assertIn("--compatibility pypi", step)
            self.assertNotIn("--skip-auditwheel", step)
            self.assertIn("python-wheel-matrix --manifest", text)
            self.assertIn("Verify declared wheel platform", text)


if __name__ == "__main__":
    unittest.main()
