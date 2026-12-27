"""Exercise the opt-in rehearsal against local Git and real workflow shell."""

import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

import test_install

INSTALL = test_install.INSTALL

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"


def run(args, cwd, **kwargs):
    return subprocess.run(
        args, cwd=cwd, text=True, capture_output=True, timeout=30, **kwargs
    )


def git(repo, *args):
    result = run(["git", *args], repo)
    assert result.returncode == 0, result.stderr
    return result.stdout.strip()


@pytest.fixture
def candidate(tmp_path):
    remote = tmp_path / "remote.git"
    repo = tmp_path / "repo"
    git(tmp_path, "init", "--bare", str(remote))
    git(tmp_path, "init", str(repo))
    git(repo, "config", "user.email", "fixture@example.invalid")
    git(repo, "config", "user.name", "Fixture")
    git(repo, "remote", "add", "origin", str(remote))
    (repo / ".github/scripts").mkdir(parents=True)
    shutil.copy(SCRIPTS / "release_gate.sh", repo / ".github/scripts/release_gate.sh")
    (repo / ".github/scripts/release_artifacts.py").write_text("raise SystemExit(0)\n")
    (repo / "source").write_text("main\n")
    git(repo, "add", ".")
    git(repo, "commit", "-m", "main")
    git(repo, "branch", "-M", "main")
    git(repo, "push", "origin", "main")
    git(repo, "checkout", "-b", "release/candidate")
    (repo / "source").write_text("candidate\n")
    git(repo, "commit", "-am", "candidate")
    git(repo, "tag", "release-candidate-v1.2.3")
    git(repo, "push", "origin", "release/candidate", "--tags")
    return repo


def gate_step(repo, target, opted):
    workflow = yaml.safe_load((ROOT / "workflows/release.yml").read_text())
    step = next(
        s
        for s in workflow["jobs"]["gate-and-tag"]["steps"]
        if s.get("id") == "release_gate"
    )
    script = step["run"].replace("${{ steps.meta.outputs.release_tag }}", "v1.2.3")
    script = script.replace("${{ steps.meta.outputs.release_version }}", "1.2.3")
    script = script.replace(
        "${{ steps.build_plan.outputs.workspace_toml }}", "Cargo.toml"
    )
    output = repo / "output"
    result = run(
        ["bash", "-c", script],
        repo,
        env={
            **os.environ,
            "REHEARSAL_DISPATCH_REF": opted,
            "RELEASE_TARGET": target,
            "ALREADY_PUBLISHED_CHANNELS": "",
            "RELEASE_ARTIFACT_MANIFEST": "manifest.toml",
            "GITHUB_OUTPUT": str(output),
        },
    )
    return result, output.read_text() if output.exists() else ""


def test_opted_rehearsal_builds_candidate_without_production_tag(candidate):
    assert git(candidate, "tag", "--list", "v1.2.3") == ""
    result, output = gate_step(candidate, "testpypi", "true")
    assert result.returncode == 0, result.stderr
    assert output == f"release_sha={git(candidate, 'rev-parse', 'HEAD')}\n"
    assert "mode=readiness release_ref=HEAD" in result.stdout
    # An empty manifest has no Go release, even before a production tag exists.
    (candidate / "manifest.toml").write_text("schema_version=1\n")
    plan = run(
        [
            sys.executable,
            str(SCRIPTS / "go_release.py"),
            "plan",
            "--manifest",
            "manifest.toml",
        ],
        candidate,
    )
    assert plan.returncode == 0, plan.stderr
    assert json.loads(plan.stdout) == {"enabled": False, "matrix": {"include": []}}
    verify = run(
        [
            sys.executable,
            str(SCRIPTS / "go_release.py"),
            "verify",
            "--manifest",
            "manifest.toml",
        ],
        candidate,
    )
    assert verify.returncode == 0, verify.stderr


def test_default_rejects_candidate_not_on_main(candidate):
    result, output = gate_step(candidate, "testpypi", "false")
    assert result.returncode != 0
    assert "not an ancestor of origin/main" in result.stderr
    assert output == ""


def test_testpypi_existing_versions_are_skipped_and_documented():
    workflow = (ROOT / "workflows/release.yml").read_text()
    assert (
        "maturin upload --repository testpypi --non-interactive --skip-existing"
        in workflow
    )
    assert "twine upload --repository testpypi --skip-existing" in workflow
    docs = (ROOT.parent / "docs/getting-started.md").read_text()
    assert "skipped upload is not evidence" in docs


def test_default_targets_validate_and_build_main(candidate):
    git(candidate, "checkout", "main")
    git(candidate, "merge", "--ff-only", "release/candidate")
    git(candidate, "push", "origin", "main")
    git(candidate, "checkout", "release/candidate")
    for target in ("testpypi", "production"):
        result, output = gate_step(candidate, target, "false")
        assert result.returncode == 0, result.stderr
        assert "mode=final release_ref=origin/main" in result.stdout
        assert output == f"release_sha={git(candidate, 'rev-parse', 'origin/main')}\n"
        (candidate / "output").unlink()
    result, output = gate_step(candidate, "production", "true")
    assert result.returncode != 0
    assert "rehearsal_dispatch_ref requires target=testpypi" in result.stderr
    assert output == ""


def test_rehearsal_channel_override_and_default(tmp_path):
    values = test_install.InstallValuesTests.valid_values()
    config = tmp_path / "input.json"
    config.write_text(json.dumps(values))
    loaded = INSTALL.load_install_values(config)
    output = tmp_path / "manifest.toml"
    INSTALL.render_template(Path("release/publish-artifacts.toml.j2"), loaded, output)
    default_text = output.read_text()
    # SHA-256 of the same fixture rendered by the unmodified 759f071 installer,
    # which wrote the same text without its final newline.
    assert (
        hashlib.sha256(output.read_bytes().removesuffix(b"\n")).hexdigest()
        == "25c9d6d9895f8b82cc2d3697215e0d445e3c3419b27553d0f958959f02301173"
    )
    assert "credential_rehearsal_workflow" not in default_text
    shutil.copy(
        ROOT.parent / "release/publish-channel-contracts.toml.j2",
        tmp_path / "publish-channel-contracts.toml",
    )
    command = [
        sys.executable,
        str(SCRIPTS / "release_artifacts.py"),
        "channel-dispatch-plan",
        "--manifest",
        str(output),
        "--tag",
        "v1.2.3",
    ]
    default_plan = run(command, tmp_path)
    assert default_plan.returncode == 0, default_plan.stderr
    pypi_default = next(
        c for c in json.loads(default_plan.stdout)["channels"] if c["name"] == "pypi"
    )
    assert pypi_default["credential_rehearsal"] == {
        "workflow": "pypi-publish.yml",
        "inputs": {"tag": "v1.2.3", "target": "testpypi"},
    }
    channel = values["channels"]["pypi"]
    channel.update(
        credential_rehearsal_workflow="release.yml",
        credential_rehearsal_tag_input="version",
    )
    channel["credential_rehearsal_inputs"]["rehearsal_dispatch_ref"] = "true"
    config.write_text(json.dumps(values))
    loaded = INSTALL.load_install_values(config)
    INSTALL.render_template(Path("release/publish-artifacts.toml.j2"), loaded, output)
    import tomllib
    import release_manifest

    manifest = tomllib.loads(output.read_text())
    assert release_manifest._channel_credential_rehearsal(manifest, "pypi") == (
        "release.yml",
        {"target": "testpypi", "rehearsal_dispatch_ref": "true"},
    )
    plan = run(command, tmp_path)
    assert plan.returncode == 0, plan.stderr
    pypi = next(c for c in json.loads(plan.stdout)["channels"] if c["name"] == "pypi")
    assert pypi["workflow"] == "pypi-publish.yml"
    assert pypi["inputs"] == {"tag": "v1.2.3", "target": "production"}
    assert pypi["credential_rehearsal"] == {
        "workflow": "release.yml",
        "inputs": {
            "version": "v1.2.3",
            "target": "testpypi",
            "rehearsal_dispatch_ref": "true",
        },
    }
    channel["credential_rehearsal_workflow"] = "../release.yml"
    config.write_text(json.dumps(values))
    with pytest.raises(Exception, match="must name an installed kit workflow"):
        INSTALL.load_install_values(config)
    channel["credential_rehearsal_workflow"] = "release.yml"
    channel["credential_rehearsal_tag_input"] = "target"
    config.write_text(json.dumps(values))
    with pytest.raises(Exception, match="unique workflow input identifier"):
        INSTALL.load_install_values(config)
