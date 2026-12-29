"""Wheel target planning and artifact coverage without publication."""
import json
from pathlib import Path
import sys
from unittest.mock import patch
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_python import wheel_targets, verify_platforms
from test_install import INSTALL, InstallValuesTests

TARGETS = [
 {"id":"linux-x86_64","os":"ubuntu-latest","target":"x86_64-unknown-linux-gnu","platform":"manylinux_2_28_x86_64","manylinux":"2_28"},
 {"id":"linux-aarch64","os":"ubuntu-24.04-arm","target":"aarch64-unknown-linux-gnu","platform":"manylinux_2_28_aarch64","manylinux":"2_28"},
 {"id":"macos-x86_64","os":"macos-15-intel","target":"x86_64-apple-darwin","platform":"macosx_10_13_x86_64","deployment_target":"10.13"},
 {"id":"macos-arm64","os":"macos-latest","target":"aarch64-apple-darwin","platform":"macosx_11_0_arm64","deployment_target":"11.0"},
 {"id":"windows-x86_64","os":"windows-latest","target":"x86_64-pc-windows-msvc","platform":"win_amd64"},
]


def test_five_platform_contract_renders_and_validates(tmp_path):
    values = InstallValuesTests.valid_values()
    values["python_distributions"][0]["wheels"] = TARGETS
    source = tmp_path / "input.json"
    source.write_text(json.dumps(values))
    loaded = INSTALL.load_install_values(source)
    output = tmp_path / "manifest.toml"
    INSTALL.render_template(Path("release/publish-artifacts.toml.j2"), loaded, output)
    import tomllib
    distribution = tomllib.loads(output.read_text())["python_distributions"][0]
    assert distribution["wheels"] == TARGETS
    assert len(wheel_targets(distribution)) == 5
    paths = [Path(f'example-1.2.3-cp310-abi3-{target["platform"]}.whl') for target in TARGETS]
    verify_platforms(distribution, paths)
    with pytest.raises(ValueError, match="missing"):
        verify_platforms(distribution, paths[:-1])
    with pytest.raises(ValueError, match="unique"):
        verify_platforms(distribution, paths[:-1] + paths[:1])


@pytest.mark.parametrize("wheel", ["cp310-abi3-win_amd64", {**TARGETS[0],"os":"windows-latest"}, {**TARGETS[2],"deployment_target":"11.0"}, {**TARGETS[0],"manylinux":"off"}])
def test_bad_wheel_contracts_rejected(wheel):
    with pytest.raises(ValueError):
        wheel_targets({"wheels":[wheel]})


def test_legacy_runner_strings_remain_supported():
    for runner in ["ubuntu-latest","ubuntu-24.04-arm","macos-latest","windows-latest"]:
        target, = wheel_targets({"wheels":[runner]})
        assert target["os"] == runner
        assert target["target"] == ""


def test_workflow_reuses_maturin_zig_and_declares_all_build_dependencies():
    import yaml
    root = INSTALL.PACKAGE_ROOT / ".github"
    release = yaml.safe_load((root / "workflows/release.yml").read_text())
    wheels = release["jobs"]["build-python-wheels"]
    assert wheels["runs-on"] == "${{ matrix.os }}"
    container = next(step for step in wheels["steps"] if step.get("name") == "Build Linux wheel in policy container")
    assert container["with"]["manylinux"] == "${{ matrix.container_policy }}"
    assert container["with"]["rust-toolchain"] == "${{ needs.release-plan.outputs.rust_toolchain }}"
    declared = next(step for step in wheels["steps"] if step.get("name") == "Build declared wheel target (maturin)")
    assert '--compatibility "manylinux_${WHEEL_MANYLINUX}" --zig' in declared["run"]
    assert '--target "$WHEEL_TARGET"' in declared["run"]
    assert declared["env"]["MACOSX_DEPLOYMENT_TARGET"] == "${{ matrix.deployment_target }}"
    setup = yaml.safe_load((root / "actions/setup-python-release-build/action.yml").read_text())
    installs = {step["name"]: step["run"] for step in setup["runs"]["steps"] if step.get("name", "").startswith("Install maturin")}
    assert installs["Install maturin with Zig support"] == "python -m pip install maturin==1.16.0 ziglang==0.17.1"
    assert installs["Install maturin"] == "python -m pip install maturin==1.16.0"
    assert "has_release_binaries" in release["jobs"]["build"]["if"]
    github_release = release["jobs"]["release"]
    assert {"build-python-wheels", "build-python-sdists", "build-npm"} <= set(github_release["needs"])
    assert "!failure()" in github_release["if"]
    assert "needs.build.result == 'skipped'" in github_release["if"]


@pytest.mark.parametrize('workflow_name', ['release.yml', 'crates-publish.yml'])
def test_actual_publish_shell_uses_standalone_manifest_with_mock_cargo(tmp_path, workflow_name):
    import os
    import re
    import subprocess
    import yaml
    workflow = yaml.safe_load((INSTALL.PACKAGE_ROOT / '.github/workflows' / workflow_name).read_text())
    step = next(step for job in workflow['jobs'].values() for step in job.get('steps', []) if step.get('name') == 'Publish crates in order (idempotent)')
    shell = re.sub(r'\$\{\{[^}]+\}\}', '1.2.3', step['run'])
    stub = tmp_path / 'python3'
    stub.write_text('''#!/bin/sh
case "$2" in
 list-publish-plan) printf 'standalone|0|bindings/standalone/Cargo.toml\\n' ;;
 public-registry-inquiry-plan) printf '{"checks":[{"version_lookup_url":"https://example.invalid"}]}\\n' ;;
 registry-status) printf 'absent\\n' ;;
 *) exit 2 ;;
esac
''')
    stub.chmod(0o755)
    cargo = tmp_path / 'cargo'
    cargo.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > cargo-args\n')
    cargo.chmod(0o755)
    runner_temp = tmp_path / 'runner-temp'
    runner_temp.mkdir()
    result = subprocess.run(['bash', '-c', shell], cwd=tmp_path, env={**os.environ, 'PATH':str(tmp_path)+os.pathsep+os.environ['PATH'], 'RELEASE_ARTIFACT_MANIFEST':'release/publish-artifacts.toml', 'RELEASE_TAG':'v1.2.3', 'RUNNER_TEMP':str(runner_temp)}, capture_output=True, text=True)
    assert result.returncode == 0, result.stderr
    assert (runner_temp / 'cargo-args').read_text().splitlines() == ['publish', '--manifest-path', str(tmp_path.resolve() / 'bindings/standalone/Cargo.toml'), '--locked']


@pytest.mark.parametrize("platform,accepted", [("win_amd64", True), ("manylinux_2_28_x86_64", False)])
def test_declared_wheel_verifier_executes_bash_environment_contract(tmp_path, platform, accepted):
    import os
    import shutil
    import subprocess
    import yaml
    workflow = yaml.safe_load((INSTALL.PACKAGE_ROOT / ".github/workflows/release.yml").read_text())
    step = next(s for s in workflow["jobs"]["build-python-wheels"]["steps"] if s.get("name") == "Verify declared wheel platform")
    assert step["shell"] == "bash", "Windows must not interpret Bash variables using PowerShell"
    scripts = tmp_path / ".github/scripts"
    scripts.mkdir(parents=True)
    for source in (INSTALL.PACKAGE_ROOT / ".github/scripts").glob("*.py"):
        shutil.copy2(source, scripts / source.name)
    (tmp_path / "dist").mkdir()
    (tmp_path / "dist/example-1.4.0-cp310-abi3-win_amd64.whl").touch()
    result = subprocess.run(["bash", "-c", step["run"]], cwd=tmp_path,
        env={**os.environ, "WHEEL_PLATFORM": platform}, capture_output=True, text=True, timeout=30)
    assert (result.returncode == 0) is accepted, result.stderr


def test_python_setup_selects_manifest_toolchain_for_all_maturin_builds(tmp_path):
    import os
    import shutil
    import subprocess
    import yaml
    action = yaml.safe_load((INSTALL.PACKAGE_ROOT / ".github/actions/setup-python-release-build/action.yml").read_text())
    steps = action["runs"]["steps"]
    selection = next(s for s in steps if s.get("name") == "Select installed release Rust toolchain")
    assert selection["if"] == "${{ inputs.build_system == 'maturin' }}"
    assert selection["env"]["RELEASE_RUST_TOOLCHAIN"] == "${{ inputs.rust_toolchain }}"
    assert steps.index(selection) > next(i for i, s in enumerate(steps) if s.get("uses", "").startswith("dtolnay/rust-toolchain@"))
    output = tmp_path / "environment"
    result = subprocess.run(["bash", "-c", selection["run"]], cwd=tmp_path,
        env={**os.environ, "GITHUB_ENV": str(output), "RELEASE_RUST_TOOLCHAIN": "1.101.0"}, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stderr
    assert output.read_text() == "RUSTUP_TOOLCHAIN=1.101.0\n"
    workflow = yaml.safe_load((INSTALL.PACKAGE_ROOT / ".github/workflows/release.yml").read_text())
    for job in ["build-python-wheels", "build-python-sdists"]:
        setup = next(s for s in workflow["jobs"][job]["steps"] if s.get("uses") == "./.github/actions/setup-python-release-build")
        assert setup["with"]["rust_toolchain"] == "${{ needs.release-plan.outputs.rust_toolchain }}"


def test_explicit_rustup_selection_ignores_repository_component_requests(tmp_path):
    import os
    import shutil
    import subprocess
    if shutil.which("rustup") is None:
        pytest.skip("rustup required for the real toolchain precedence regression")
    rustc = shutil.which("rustc")
    if rustc is None or not os.path.samefile(rustc, shutil.which("rustup")):
        pytest.skip("rustc on PATH must be rustup's proxy for the toolchain precedence regression")
    env = {k: v for k, v in os.environ.items() if k != "RUSTUP_TOOLCHAIN"}
    installed = subprocess.run(["rustup", "toolchain", "list"], cwd=tmp_path, env=env, text=True, capture_output=True, timeout=30)
    assert installed.returncode == 0, installed.stderr
    selected = next((line.split()[0] for line in installed.stdout.splitlines() if "stable-" in line), None)
    if selected is None:
        pytest.skip("an installed stable toolchain is required")
    policy = tmp_path / "rust-toolchain.toml"
    policy.write_text(f'[toolchain]\nchannel="{selected}"\ncomponents=["sc-publish-unavailable-test-component"]\n')
    before = policy.read_bytes()
    # Block distribution downloads; never modify the installed toolchain.
    env["RUSTUP_DIST_SERVER"] = "http://127.0.0.1:9"
    baseline = subprocess.run(["rustc", "--version"], cwd=tmp_path, env=env, text=True, capture_output=True, timeout=30)
    assert baseline.returncode != 0, "repository component requests should affect implicit selection"
    env["RUSTUP_TOOLCHAIN"] = selected
    for command in [["rustc", "--version"], ["rustup", "target", "list", "--installed"], ["cargo", "--version"]]:
        result = subprocess.run(command, cwd=tmp_path, env=env, text=True, capture_output=True, timeout=30)
        assert result.returncode == 0, result.stderr
    assert policy.read_bytes() == before


WIN_ARM64 = {"id": "windows-arm64", "os": "windows-11-arm", "target": "aarch64-pc-windows-msvc", "platform": "win_arm64"}


def test_explicit_windows_arm64_accepted():
    target, = wheel_targets({"wheels": [WIN_ARM64]})
    assert (target["os"], target["target"], target["platform"]) == ("windows-11-arm", "aarch64-pc-windows-msvc", "win_arm64")


@pytest.mark.parametrize("wheel", [
    {**WIN_ARM64, "os": "ubuntu-latest"},
    {**WIN_ARM64, "platform": "win_amd64"},
    {**TARGETS[4], "platform": "win_arm64"},
    {**WIN_ARM64, "target": "i686-pc-windows-msvc"},
])
def test_windows_arm64_mismatches_rejected(wheel):
    with pytest.raises(ValueError):
        wheel_targets({"wheels": [wheel]})


def test_six_wheel_manifest_with_windows_arm64_verifies():
    distribution = {"name": "example", "sdist": False, "wheels": TARGETS + [WIN_ARM64]}
    assert len(wheel_targets(distribution)) == 6
    paths = [Path(f'example-1.2.3-cp310-abi3-{item["platform"]}.whl') for item in TARGETS + [WIN_ARM64]]
    verify_platforms(distribution, paths)
    with pytest.raises(ValueError, match="missing"):
        verify_platforms(distribution, paths[:-1])


def test_existing_forms_unchanged_by_windows_arm64_support():
    distribution = {"wheels": ["windows-latest", TARGETS[0], TARGETS[4]]}
    assert wheel_targets(distribution)[0] == {"target": "", "platform": "", "manylinux": "off", "deployment_target": "", "id": "windows-latest", "os": "windows-latest"}
    assert [item["platform"] for item in wheel_targets(distribution)] == ["", "manylinux_2_28_x86_64", "win_amd64"]
    with pytest.raises(ValueError, match="unsupported explicit wheel target"):
        wheel_targets({"wheels": [{**TARGETS[4], "target": "aarch64-pc-windows-gnullvm"}]})


@pytest.mark.parametrize("policy,platform", [("2_34", "manylinux_2_34_x86_64"),
    ("2_39", "manylinux_2_39_x86_64"), ("2_17", "manylinux_2_17_x86_64.manylinux2014_x86_64")])
def test_explicit_declared_linux_policies_preserve_exact_asset_platform(policy, platform):
    row = {**TARGETS[0], "manylinux": policy, "platform": platform}
    distribution = {"wheels": [row]}
    assert wheel_targets(distribution, continuity=True)[0]["platform"] == platform
    verify_platforms(distribution, [Path("example-1.2.3-cp39-abi3-" + platform + ".whl")], continuity=True)
    with pytest.raises(ValueError):
        verify_platforms(distribution, [Path("example-1.2.3-cp39-abi3-manylinux_2_28_x86_64.whl")], continuity=True)


def test_compound_wheel_platform_cannot_silently_replace_a_single_declared_tag():
    with pytest.raises(ValueError):
        verify_platforms({"wheels": [TARGETS[0]]},
                        [Path("example-1.2.3-cp39-abi3-manylinux_2_28_x86_64.linux_x86_64.whl")], continuity=True)



def test_nonadopter_preserves_old_linux_policy_and_compound_subset_matching():
    distribution = {"wheels": [TARGETS[0]]}
    verify_platforms(distribution, [Path("example-1.2.3-cp39-abi3-manylinux_2_28_x86_64.linux_x86_64.whl")])
    with pytest.raises(ValueError, match="manylinux=2_28"):
        wheel_targets({"wheels": [{**TARGETS[0], "manylinux": "2_34", "platform": "manylinux_2_34_x86_64"}]})


def test_every_release_maturin_pin_meets_the_consumer_floor():
    """A consumer may require maturin>=1.16, e.g. for `include = [{ from = "out-dir" }]`."""
    import re
    root = INSTALL.PACKAGE_ROOT / ".github"
    sources = ["actions/setup-python-release-build/action.yml", "workflows/release.yml",
               "workflows/pypi-publish.yml", "scripts/setup_sc_lint_source.py"]
    pins = {name: re.findall(r"(?:maturin(?:\[zig\])?==|MATURIN_VERSION = ')([0-9.]+)",
                             (root / name).read_text()) for name in sources}
    assert all(pins.values()), pins
    assert {version for found in pins.values() for version in found} == {"1.16.0"}, pins


_COMPOUND_PLATFORM = "manylinux_2_17_aarch64.manylinux2014_aarch64"
_PLATFORM_CASES = [
    (_COMPOUND_PLATFORM, True),
    ("manylinux2014_aarch64.manylinux_2_17_aarch64", True),
    ("manylinux_2_17_aarch64", False),
    ("manylinux2014_aarch64", False),
    (_COMPOUND_PLATFORM + ".linux_aarch64", False),
    ("manylinux_2_17_x86_64.manylinux2014_x86_64", False),
]


def _compound_distribution():
    return {"name": "example", "sdist": False, "wheels": [
        {**TARGETS[1], "platform": _COMPOUND_PLATFORM, "manylinux": "2_17"},
    ]}


@pytest.mark.parametrize("built,accepted", _PLATFORM_CASES)
def test_continuity_main_matches_platform_tag_sets(tmp_path, monkeypatch, built, accepted):
    import release_python
    manifest = tmp_path / "manifest.toml"
    manifest.write_text("[publication_continuity]\n")
    (tmp_path / ("example-1.2.3-cp39-abi3-" + built + ".whl")).touch()
    monkeypatch.setattr(sys, "argv", ["release_python", "--asset-dir", str(tmp_path),
                        "--platform", _COMPOUND_PLATFORM, "--manifest", str(manifest)])
    if accepted:
        release_python.main()
    else:
        with pytest.raises(SystemExit, match="built wheel does not match declared platform"):
            release_python.main()


@pytest.mark.parametrize("built,accepted", _PLATFORM_CASES)
def test_continuity_verify_platforms_matches_exact_tag_sets(built, accepted):
    wheel = Path("example-1.2.3-cp39-abi3-" + built + ".whl")
    if accepted:
        verify_platforms(_compound_distribution(), [wheel], continuity=True)
    else:
        with pytest.raises(ValueError, match="unique targets"):
            verify_platforms(_compound_distribution(), [wheel], continuity=True)


@pytest.mark.parametrize("built,accepted", _PLATFORM_CASES)
def test_explicit_asset_pattern_matches_tag_orders_with_grep_ere(built, accepted):
    import re
    import subprocess
    from release_python import explicit_asset_patterns
    manifest = {"publication_continuity": {}, "python_distributions": [_compound_distribution()]}
    pattern, = explicit_asset_patterns(manifest)
    assert "(?:" not in pattern
    name = "example-1.2.3-cp39-abi3-" + built + ".whl"
    assert bool(re.fullmatch(pattern, name)) is accepted
    matched = subprocess.run(["grep", "-E", "--", pattern], input=name + "\n",
                             text=True, capture_output=True, check=False)
    assert matched.returncode == (0 if accepted else 1), matched.stderr
    assert matched.stdout == (name + "\n" if accepted else "")
