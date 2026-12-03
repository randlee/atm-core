#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tomllib
from dataclasses import asdict
from dataclasses import dataclass
from datetime import datetime
from datetime import timezone
from pathlib import Path

REQUIRED_RELEASE_FILES = (
    "release/publish-artifacts.toml",
    "scripts/release_gate.sh",
    ".github/scripts/release_artifacts.py",
    "docs/release-inventory-schema.json",
    "release/RELEASE-NOTES-TEMPLATE.md",
)
REQUIRED_RELEASE_BINARIES = ("atm", "atm-daemon")
# RBQA-F103: test-only override seams from scripts/send-to/atm-send-to.sh /
# .ps1 (picker overrides) and atm-send-to.command / nautilus-atm-send-to.sh
# (desktop-notification override) that must never be set in a real release
# environment. Keep in sync with SEND_TO_TEST_ONLY_ENV_VARS in
# .just/tests/test_send_to_surface.py (a test there asserts the two agree).
SEND_TO_TEST_ONLY_ENV_VARS = ("ATM_SEND_TO_PICKER", "ATM_SEND_TO_NATIVE_PICKER", "ATM_SEND_TO_NOTIFIER")
KIT_RELEASE_ARTIFACTS = ".github/scripts/release_artifacts.py"
CHECK_DEP_CURRENCY_ENV = "ATMD_CHECK_DEP_CURRENCY"
GITHUB_ISSUE_ENV = "ATMD_GH_AUTOFIX_ISSUES"
DEFAULT_RELEASE_TARGETS = (
    "support-files",
    "send-to-test-seams",
    "lint",
    "cli-surface",
    "manifest",
    "publish-surface",
    "release-binaries",
    "inventory",
    "cargo-lock-drift",
    "dependency-currency",
)
WYVERN_REPOSITORY = "randlee/wyvern"
WYVERN_PIN_FILES = (
    Path("scripts/send-to/atm-send-to.sh"),
    Path("scripts/send-to/atm-send-to.ps1"),
)
WYVERN_PIN_PATTERN = re.compile(r"(?:WYVERN_PIN|wyvernPin)\s*[=:]\s*[\"'](\d+\.\d+\.\d+)[\"']")
SEMVER_PATTERN = re.compile(r"(?<!\d)v?(\d+)\.(\d+)\.(\d+)(?!\d)")
SC_ECOSYSTEM_CARGO_DEPENDENCIES = (
    "sc-composer",
    "sc-observability",
    "sc-observability-log",
    "sc-observability-types",
)
ECOSYSTEM_FIX_FORWARD_ENV = "ATMD_ECOSYSTEM_FIX_FORWARD"
ECOSYSTEM_KNOWN_GOOD_ENV = "ATMD_ECOSYSTEM_KNOWN_GOOD"
ECOSYSTEM_EVIDENCE_ENV = "ATMD_ECOSYSTEM_EVIDENCE"
AQ6_EVIDENCE_REGISTER = Path("docs/plans/phase-aq/evidence/AQ6/ecosystem-preflight.md")
ECOSYSTEM_CARGO_PIN_FILES = {
    "sc-composer": (
        (Path("crates/atm-template-sc-compose/Cargo.toml"), "sc-composer"),
        (Path("crates/atm-template-sc-compose/Cargo.toml"), "sc-sha"),
    ),
    "sc-observability": (
        (Path("Cargo.toml"), "sc-observability"),
        (Path("Cargo.toml"), "sc-observability-types"),
        (Path("Cargo.toml"), "sc-observability-log"),
    ),
    "sc-observability-log": (
        (Path("Cargo.toml"), "sc-observability"),
        (Path("Cargo.toml"), "sc-observability-types"),
        (Path("Cargo.toml"), "sc-observability-log"),
    ),
    "sc-observability-types": (
        (Path("Cargo.toml"), "sc-observability"),
        (Path("Cargo.toml"), "sc-observability-types"),
    ),
}


@dataclass
class Finding:
    check: str
    severity: str
    summary: str
    detail: str = ""
    command: list[str] | None = None
    exit_code: int | None = None

    @property
    def blocks(self) -> bool:
        return self.severity == "error"


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def workspace_version(root: Path) -> str:
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    version = cargo.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str) or not version.strip():
        raise SystemExit("workspace.package.version missing from Cargo.toml")
    return version


def current_ref(root: Path) -> str:
    completed = subprocess.run(
        ["git", "rev-parse", "--abbrev-ref", "HEAD"],
        cwd=root,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )
    if completed.returncode != 0:
        return "UNKNOWN"
    return completed.stdout.strip() or "UNKNOWN"


def run_capture(cmd: list[str], *, cwd: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=cwd,
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def kit_command(*args: str) -> list[str]:
    """Build a command for the installed release-contract validator."""

    return ["python3", KIT_RELEASE_ARTIFACTS, *args]


def load_release_contract(root: Path) -> dict:
    """Load consumer-owned manifest data for checks absent from the kit CLI."""

    return tomllib.loads((root / "release" / "publish-artifacts.toml").read_text(encoding="utf-8"))


def validate_preflight_contract(root: Path, findings: list[Finding]) -> None:
    """Verify the kit can render the declared preflight contract.

    The former ``validate-preflight-checks`` command belonged to the retired
    manifest schema.  The installed kit now owns contract validation and emits
    this plan only after validating the manifest and channel contracts.
    """

    completed = run_capture(
        kit_command("preflight-secret-plan", "--manifest", "release/publish-artifacts.toml"),
        cwd=root,
    )
    append_completed_findings(
        findings,
        "preflight-contract",
        completed,
        "preflight contract rendered",
        "preflight contract rendering failed",
    )
    if completed.returncode != 0:
        return
    try:
        plan = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        findings.append(
            Finding(
                check="preflight-contract",
                severity="error",
                summary="kit preflight contract is not valid JSON",
                detail=str(error),
            )
        )
        return
    required = ("repository_secrets", "environment_secrets", "github_environments")
    missing = [key for key in required if not isinstance(plan.get(key), list)]
    if missing:
        findings.append(
            Finding(
                check="preflight-contract",
                severity="error",
                summary="kit preflight contract is incomplete",
                detail=", ".join(missing),
            )
        )


def append_completed_findings(
    findings: list[Finding],
    check: str,
    completed: subprocess.CompletedProcess[str],
    success_summary: str,
    failure_summary: str,
) -> None:
    if completed.returncode == 0:
        if completed.stdout.strip():
            sys.stdout.write(completed.stdout)
        if completed.stderr.strip():
            sys.stderr.write(completed.stderr)
        return
    if completed.stdout.strip():
        sys.stdout.write(completed.stdout)
    if completed.stderr.strip():
        sys.stderr.write(completed.stderr)
    findings.append(
        Finding(
            check=check,
            severity="error",
            summary=failure_summary,
            detail=(completed.stderr or completed.stdout).strip(),
            command=completed.args if isinstance(completed.args, list) else None,
            exit_code=completed.returncode,
        )
    )


def is_expected_unpublished_workspace_resolution(
    completed: subprocess.CompletedProcess[str],
    root: Path,
    workspace_version: str,
) -> bool:
    """Identify Cargo's pre-publication lookup of this workspace version only."""

    if completed.returncode == 0:
        return False
    output = f"{completed.stdout}\n{completed.stderr}"
    requirement = re.compile(
        rf'failed to select a version for the requirement `(?P<package>[^\s=]+) = "\^{re.escape(workspace_version)}"`'
    )
    match = requirement.search(output)
    return bool(
        match
        and match.group("package") in workspace_package_names(root)
        and "candidate versions found which didn't match" in output
        and "location searched: crates.io index" in output
    )


def append_publish_dry_run_finding(
    findings: list[Finding],
    completed: subprocess.CompletedProcess[str],
    root: Path,
    check: str,
    failure_summary: str,
    workspace_version: str,
) -> None:
    """Keep publish dry-runs fail-closed except before their own version exists."""

    if is_expected_unpublished_workspace_resolution(completed, root, workspace_version):
        findings.append(
            Finding(
                check=check,
                severity="warning",
                summary="package dry-run requires the not-yet-published workspace version",
                detail=(completed.stderr or completed.stdout).strip(),
                command=completed.args if isinstance(completed.args, list) else None,
                exit_code=completed.returncode,
            )
        )
        return
    append_completed_findings(findings, check, completed, f"{check} passed", failure_summary)


def validate_support_files(root: Path, findings: list[Finding]) -> None:
    missing = [path for path in REQUIRED_RELEASE_FILES if not (root / path).exists()]
    if missing:
        findings.append(
            Finding(
                check="support-files",
                severity="error",
                summary="missing required release support files",
                detail=", ".join(missing),
            )
        )


def validate_send_to_test_seams(root: Path, findings: list[Finding]) -> None:
    """Fail release validation if a Send-To test-only override leaked into
    the release environment.

    ATM_SEND_TO_PICKER / ATM_SEND_TO_NATIVE_PICKER exist only so the
    degradation harness can exercise scripts/send-to/atm-send-to.sh / .ps1
    without a real UI, and ATM_SEND_TO_NOTIFIER only so the same harness can
    exercise atm-send-to.command / nautilus-atm-send-to.sh's failure path
    without raising a real desktop notification (see
    .just/tests/test_send_to_surface.py). None of them has a legitimate
    reason to be set while validating a release.
    """
    _ = root  # signature kept uniform with the other validate_* targets
    leaked = sorted(name for name in SEND_TO_TEST_ONLY_ENV_VARS if os.environ.get(name))
    if leaked:
        findings.append(
            Finding(
                check="send-to-test-seams",
                severity="error",
                summary="Send-To test-only override is set in the release environment",
                detail=", ".join(leaked),
            )
        )


def validate_lint(root: Path, findings: list[Finding]) -> None:
    if shutil.which("just") is not None:
        lint_cmd = ["just", "lint", "ci", "all"]
        failure_summary = "just lint ci all failed"
    else:
        # CI images or minimal local environments may not have `just` installed.
        lint_cmd = ["python3", ".sc-lint/bootstrap.py", "lint", "--config", "sc-lint.toml", "ci", "all"]
        failure_summary = "sc-lint ci profile failed"
    completed = run_capture(lint_cmd, cwd=root)
    append_completed_findings(
        findings,
        "lint",
        completed,
        "lint passed",
        failure_summary,
    )
    python_cmd = (["just", "test", "python"] if shutil.which("just") is not None else
                  ["python3", ".sc-lint/bootstrap.py", "test", "--config", "sc-lint.toml", "python"])
    completed = run_capture(python_cmd, cwd=root)
    append_completed_findings(findings, "lint-python-tests", completed, "Python tests passed", "Python tests failed")


def validate_cli_surface(root: Path, findings: list[Finding]) -> None:
    """Run the feature-gated ATM CLI compatibility contract explicitly.

    The inspector command is deliberately omitted from shipped binaries, so
    Cargo's ordinary workspace test invocation skips this integration target.
    Release validation must opt into the feature or released CLI drift would
    evade the phase-end gate.
    """
    completed = run_capture(
        [
            "cargo",
            "test",
            "-p",
            "agent-team-mail",
            "--features",
            "cli-surface-dump",
            "--test",
            "cli_surface",
        ],
        cwd=root,
    )
    append_completed_findings(
        findings,
        "cli-surface",
        completed,
        "CLI surface contract passed",
        "CLI surface contract failed",
    )
    generated = run_capture(
        [
            "cargo",
            "run",
            "-p",
            "agent-team-mail",
            "--features",
            "cli-surface-dump",
            "--example",
            "gen_cli_docs",
            "--",
            "--check",
        ],
        cwd=root,
    )
    append_completed_findings(
        findings,
        "cli-surface",
        generated,
        "generated installed and website CLI references are current",
        "generated installed or website CLI reference is stale",
    )


def workspace_member_manifests(root: Path) -> dict[str, Path]:
    """Map every workspace member package name to its Cargo.toml."""

    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    members = cargo.get("workspace", {}).get("members", [])
    manifests: dict[str, Path] = {}
    for member in members if isinstance(members, list) else []:
        for member_dir in sorted(root.glob(member)) if isinstance(member, str) else []:
            crate_toml = member_dir / "Cargo.toml"
            if not crate_toml.is_file():
                continue
            name = tomllib.loads(crate_toml.read_text(encoding="utf-8")).get("package", {}).get("name")
            if isinstance(name, str):
                manifests[name] = crate_toml
    return manifests


def crate_is_publishable(crate_toml: Path) -> bool:
    publish = tomllib.loads(crate_toml.read_text(encoding="utf-8")).get("package", {}).get("publish")
    return not (publish is False or (isinstance(publish, list) and not publish))


def workspace_dependency_names(crate_toml: Path, root: Path, members: dict[str, Path]) -> set[str]:
    """Workspace crates this crate needs published first (runtime, build, target deps)."""

    data = tomllib.loads(crate_toml.read_text(encoding="utf-8"))
    workspace_deps = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8")).get("workspace", {}).get(
        "dependencies", {}
    )

    def resolve(dep_name: str, spec: object) -> str | None:
        if isinstance(spec, dict) and spec.get("workspace") is True:
            spec = workspace_deps.get(dep_name, {})
        if isinstance(spec, dict):
            package = spec.get("package", dep_name)
            return package if isinstance(package, str) and ("path" in spec or package in members) else None
        return dep_name if dep_name in members else None

    tables = [data.get("dependencies", {}), data.get("build-dependencies", {})]
    for target in data.get("target", {}).values():
        if isinstance(target, dict):
            tables.extend((target.get("dependencies", {}), target.get("build-dependencies", {})))
    names: set[str] = set()
    for table in tables:
        if isinstance(table, dict):
            names.update(package for dep, spec in table.items() if (package := resolve(dep, spec)))
    return names


def validate_manifest_dependency_coverage(root: Path, findings: list[Finding]) -> None:
    """Every workspace dependency of a published crate must itself be published by the manifest.

    Fails closed: if the workspace member list cannot be resolved, or a published crate is not
    itself a resolvable member, the check reports an error instead of evaluating nothing.

    Consumer-owned check absent from the kit CLI (upstream sc-publish gap): the kit's
    ``validate-publish-order`` silently ignores dependencies missing from the manifest,
    which let the 1.5.0 readiness preflight run without ``atm-herdr`` and
    ``atm-observability`` declared until ``cargo package`` failed.
    """

    contract = load_release_contract(root)
    crates = [crate for crate in contract.get("crates", []) if isinstance(crate, dict) and crate.get("publish")]
    published = {crate.get("package") for crate in crates}
    members = workspace_member_manifests(root)
    problems: list[str] = []
    if crates and not members:
        problems.append("Cargo.toml [workspace].members resolved to no crates; dependency coverage cannot be evaluated")
    for crate in crates:
        package = crate.get("package")
        crate_toml = root / str(crate.get("cargo_toml", ""))
        if not crate_toml.is_file():
            problems.append(f"{package}: cargo_toml {crate.get('cargo_toml')!r} does not exist")
            continue
        if members.get(package) != crate_toml:
            problems.append(f"{package}: not a resolvable [workspace].members crate at {crate.get('cargo_toml')}")
            continue
        for dependency in sorted(workspace_dependency_names(crate_toml, root, members)):
            dependency_toml = members.get(dependency)
            if dependency_toml is None:
                continue
            if not crate_is_publishable(dependency_toml):
                problems.append(f"{package} depends on workspace crate {dependency} which sets publish = false")
            elif dependency not in published:
                problems.append(f"{package} depends on workspace crate {dependency} which the manifest does not publish")
    if problems:
        findings.append(
            Finding(
                check="manifest-dependency-coverage",
                severity="error",
                summary="published crates depend on workspace crates the manifest does not publish",
                detail="\n".join(problems),
            )
        )
        return
    print("ok: every workspace dependency of a published crate is published by the manifest")


def validate_manifest(
    root: Path,
    findings: list[Finding],
) -> None:
    commands = (
        (
            "manifest-coverage",
            kit_command(
                "validate-manifest",
                "--manifest",
                "release/publish-artifacts.toml",
                "--workspace-toml",
                "Cargo.toml",
            ),
            "manifest coverage validation failed",
        ),
        (
            "publish-order",
            kit_command(
                "validate-publish-order",
                "--manifest",
                "release/publish-artifacts.toml",
                "--workspace-toml",
                "Cargo.toml",
            ),
            "publish-order validation failed",
        ),
    )
    for check, cmd, summary in commands:
        completed = run_capture(cmd, cwd=root)
        append_completed_findings(findings, check, completed, f"{check} passed", summary)
    validate_manifest_dependency_coverage(root, findings)
    validate_preflight_contract(root, findings)


def validate_release_binaries(root: Path, findings: list[Finding]) -> None:
    completed = run_capture(
        kit_command("cargo-build-bin-args", "--manifest", "release/publish-artifacts.toml"),
        cwd=root,
    )
    append_completed_findings(
        findings,
        "release-binaries",
        completed,
        "required release binaries validated",
        "required release binaries missing from manifest",
    )
    if completed.returncode != 0:
        return
    missing = [binary for binary in REQUIRED_RELEASE_BINARIES if f"--bin {binary}" not in completed.stdout]
    if missing or not completed.stdout.split():
        findings.append(
            Finding(
                check="release-binaries",
                severity="error",
                summary="required release binaries missing from kit build arguments",
                detail=", ".join(missing) if missing else "kit rendered no build arguments",
            )
        )


def validate_publish_surface(
    root: Path,
    version: str,
    findings: list[Finding],
    *,
    enforce_release_version: bool,
) -> None:
    if enforce_release_version:
        unpublished = run_capture(
            kit_command(
                "check-version-unpublished",
                "--manifest",
                "release/publish-artifacts.toml",
                "--version",
                version,
            ),
            cwd=root,
        )
        append_completed_findings(
            findings,
            "publish-version-unpublished",
            unpublished,
            "release version is unpublished",
            "release version already published",
        )
    else:
        findings.append(
            Finding(
                check="publish-version-unpublished",
                severity="warning",
                summary="release version publication check skipped outside explicit release-candidate mode",
            )
        )

    publish_plan = run_capture(
        kit_command("list-publish-plan", "--manifest", "release/publish-artifacts.toml"),
        cwd=root,
    )
    append_completed_findings(
        findings,
        "publish-surface-plan",
        publish_plan,
        "kit publish plan rendered",
        "kit publish plan rendering failed",
    )
    contract = load_release_contract(root)
    crates = contract.get("crates", [])
    if not isinstance(crates, list):
        findings.append(Finding("publish-surface-plan", "error", "release contract crates must be a list"))
        return
    publishable_crates = [entry.get("package") for entry in crates if isinstance(entry, dict) and entry.get("publish") is True]
    locked_crates = [entry.get("package") for entry in crates if isinstance(entry, dict) and entry.get("publish") is not True]
    if not all(isinstance(package, str) and package for package in [*publishable_crates, *locked_crates]):
        findings.append(Finding("publish-surface-plan", "error", "release contract crates must declare package names"))
        return

    for crate in publishable_crates:
        for cmd, check_name, summary in (
            (
                ["cargo", "package", "-p", crate, "--locked", "--no-verify"],
                f"cargo-package-{crate}",
                f"`cargo package` failed for {crate}",
            ),
            (
                ["cargo", "publish", "--dry-run", "-p", crate, "--locked", "--no-verify"],
                f"cargo-publish-dry-run-{crate}",
                f"`cargo publish --dry-run` failed for {crate}",
            ),
        ):
            completed = run_capture(cmd, cwd=root)
            append_publish_dry_run_finding(findings, completed, root, check_name, summary, version)

    for crate in locked_crates:
        completed = run_capture(["cargo", "check", "-p", crate, "--locked"], cwd=root)
        append_completed_findings(
            findings,
            f"cargo-check-{crate}",
            completed,
            f"cargo check passed for {crate}",
            f"`cargo check --locked` failed for {crate}",
        )


def validate_inventory(root: Path, version: str, findings: list[Finding]) -> None:
    """Validate the kit's renderable build plan instead of legacy inventory output."""

    completed = run_capture(
        kit_command("build-plan", "--manifest", "release/publish-artifacts.toml"),
        cwd=root,
    )
    append_completed_findings(
        findings,
        "release-build-plan",
        completed,
        "kit release build plan rendered",
        "kit release build plan rendering failed",
    )
    if completed.returncode != 0:
        return
    try:
        plan = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        findings.append(Finding("release-build-plan", "error", "kit build plan is not valid JSON", str(error)))
        return
    missing = [name for name in ("has_crates", "has_python_wheels", "has_python_sdists") if plan.get(name) is not True]
    if missing:
        findings.append(
            Finding(
                check="release-build-plan",
                severity="error",
                summary="kit build plan is missing required release surfaces",
                detail=", ".join(missing),
            )
        )


def validate_cargo_lock_drift(root: Path, findings: list[Finding], *, enforce_release_window: bool) -> None:
    if not enforce_release_window:
        findings.append(
            Finding(
                check="cargo-lock-drift",
                severity="warning",
                summary="Cargo.lock drift check skipped outside explicit release-candidate mode",
            )
        )
        return
    verify_ref = run_capture(["git", "rev-parse", "--verify", "origin/main"], cwd=root)
    if verify_ref.returncode != 0:
        append_completed_findings(
            findings,
            "cargo-lock-origin-main",
            verify_ref,
            "origin/main available",
            "origin/main is not available for Cargo.lock drift comparison",
        )
        return
    completed = run_capture(["git", "diff", "--name-only", "origin/main", "--", "Cargo.lock"], cwd=root)
    if completed.returncode != 0:
        append_completed_findings(
            findings,
            "cargo-lock-drift",
            completed,
            "Cargo.lock drift check passed",
            "Cargo.lock drift check failed",
        )
        return
    if completed.stdout.strip():
        findings.append(
            Finding(
                check="cargo-lock-drift",
                severity="error",
                summary="Cargo.lock drift detected against origin/main",
                detail=completed.stdout.strip(),
                command=["git", "diff", "--name-only", "origin/main", "--", "Cargo.lock"],
            )
        )


def workspace_package_names(root: Path) -> set[str]:
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    members = cargo.get("workspace", {}).get("members", [])
    names: set[str] = set()
    for member in members:
        manifest = root / member / "Cargo.toml"
        if not manifest.exists():
            continue
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        name = data.get("package", {}).get("name")
        if isinstance(name, str) and name:
            names.add(name)
    return names


def direct_registry_dependencies(root: Path) -> dict[str, str]:
    internal = workspace_package_names(root)
    manifests = [root / "Cargo.toml"]
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    for member in cargo.get("workspace", {}).get("members", []):
        manifest = root / member / "Cargo.toml"
        if manifest.exists():
            manifests.append(manifest)

    deps: dict[str, str] = {}

    def collect_from_table(table: object) -> None:
        if not isinstance(table, dict):
            return
        for dep_name, spec in table.items():
            if dep_name in internal:
                continue
            package_name = dep_name
            version: str | None = None
            if isinstance(spec, str):
                version = spec
            elif isinstance(spec, dict):
                if spec.get("workspace") is True or "path" in spec:
                    continue
                package_name = str(spec.get("package", dep_name))
                if package_name in internal:
                    continue
                raw = spec.get("version")
                if isinstance(raw, str):
                    version = raw
            if isinstance(version, str) and version.strip():
                deps.setdefault(package_name, version.strip())

    for manifest in manifests:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        collect_from_table(data.get("dependencies"))
        collect_from_table(data.get("build-dependencies"))
        # Workspace-level dependency declarations are direct registry
        # dependencies too. Member manifests commonly inherit these with
        # `workspace = true`, so omitting this table makes the currency sweep
        # blind to the workspace's primary pins.
        workspace = data.get("workspace")
        if isinstance(workspace, dict):
            collect_from_table(workspace.get("dependencies"))
            collect_from_table(workspace.get("build-dependencies"))
        for target_data in data.get("target", {}).values():
            if isinstance(target_data, dict):
                collect_from_table(target_data.get("dependencies"))
                collect_from_table(target_data.get("build-dependencies"))
    return deps


def latest_registry_version(root: Path, crate: str) -> str | None:
    completed = run_capture(["cargo", "search", crate, "--limit", "1"], cwd=root)
    if completed.returncode != 0:
        return None
    pattern = re.compile(rf"^{re.escape(crate)} = \"([^\"]+)\"")
    for line in completed.stdout.splitlines():
        match = pattern.match(line.strip())
        if match:
            return match.group(1)
    return None


def maybe_file_dep_currency_issue(root: Path, stale: list[tuple[str, str, str]]) -> str | None:
    if os.environ.get(GITHUB_ISSUE_ENV) != "1":
        return None
    if not stale:
        return None
    completed = run_capture(["gh", "--version"], cwd=root)
    if completed.returncode != 0:
        return None
    title = f"Release preflight stale dependency findings on {current_ref(root)}"
    body_lines = [
        "Publisher preflight found stale direct dependencies that should be reviewed:",
        "",
    ]
    for dep, current, latest in stale:
        body_lines.append(f"- `{dep}` current `{current}` latest `{latest}`")
    body_lines.extend(
        [
            "",
            f"Detected by `scripts/validate_release.py` with `{CHECK_DEP_CURRENCY_ENV}=1`.",
        ]
    )
    completed = run_capture(
        ["gh", "issue", "create", "--title", title, "--body", "\n".join(body_lines)],
        cwd=root,
    )
    if completed.returncode == 0:
        return completed.stdout.strip() or None
    return None


def normalized_dependency_version(version: str) -> str:
    """Return the registry-comparable form of a Cargo dependency version."""
    return version.strip().lstrip("=").strip()


def semantic_version(value: str) -> tuple[int, int, int] | None:
    match = SEMVER_PATTERN.search(value)
    if match is None:
        return None
    return tuple(int(part) for part in match.groups())


def minimum_sc_compose_version(root: Path) -> str | None:
    """Read the supported standalone CLI floor from the bootstrap manifest."""

    try:
        manifest = tomllib.loads((root / "tools" / "bootstrap.toml").read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return None
    version = manifest.get("sc-compose", {}).get("minimum_version")
    if not isinstance(version, str) or re.fullmatch(r"\d+\.\d+\.\d+", version) is None:
        return None
    return version


def validate_sc_compose_binary(
    root: Path,
    findings: list[Finding],
    compose_binary: str,
) -> bool:
    """Reject a usable renderer below the manifest's minimum release."""

    minimum = minimum_sc_compose_version(root)
    if minimum is None:
        append_ecosystem_finding(
            findings,
            "sc-compose bootstrap minimum is missing or invalid",
            "tools/bootstrap.toml must declare a sc-compose minimum semantic version.",
        )
        return False
    command = [compose_binary, "--version"]
    completed = run_capture(command, cwd=root)
    output = f"{completed.stdout}\n{completed.stderr}"
    observed = semantic_version(output)
    minimum_tuple = semantic_version(minimum)
    minimum_is_prerelease = (
        re.search(
            rf"(?<!\d){re.escape(minimum)}(?:[-.]?(?:a|b|rc|alpha|beta|pre|preview|dev)\d)",
            output,
            re.IGNORECASE,
        )
        is not None
    )
    if (
        completed.returncode != 0
        or observed is None
        or minimum_tuple is None
        or observed < minimum_tuple
        or (observed == minimum_tuple and minimum_is_prerelease)
    ):
        detail = (completed.stderr or completed.stdout).strip() or "no version output"
        append_ecosystem_finding(
            findings,
            "sc-compose binary is below the bootstrap minimum",
            f"required >= {minimum}; observed {detail}",
            command,
        )
        return False
    return True


def latest_wyvern_version(root: Path) -> str | None:
    """Read the newest non-draft Wyvern release through the GitHub CLI."""
    completed = run_capture(
        [
            "gh",
            "release",
            "list",
            "--repo",
            WYVERN_REPOSITORY,
            "--limit",
            "1",
            "--json",
            "tagName",
        ],
        cwd=root,
    )
    if completed.returncode == 0:
        try:
            releases = json.loads(completed.stdout)
        except json.JSONDecodeError:
            releases = None
    else:
        # `gh release list` uses the GraphQL API and can be rate-limited even
        # when the repository's REST endpoint remains available.
        completed = run_capture(
            ["gh", "api", f"repos/{WYVERN_REPOSITORY}/releases/latest"],
            cwd=root,
        )
        if completed.returncode != 0:
            return None
        try:
            releases = [json.loads(completed.stdout)]
        except json.JSONDecodeError:
            releases = None
    if isinstance(releases, list):
        for release in releases:
            tag = release.get("tagName", release.get("tag_name")) if isinstance(release, dict) else None
            if isinstance(tag, str):
                version = semantic_version(tag)
                if version is not None:
                    return ".".join(str(part) for part in version)
    return next(
        (
            ".".join(str(part) for part in version)
            for version in (semantic_version(line) for line in completed.stdout.splitlines())
            if version is not None
        ),
        None,
    )


def ecosystem_evidence_path(root: Path) -> Path:
    configured = os.environ.get(ECOSYSTEM_EVIDENCE_ENV)
    if configured is None:
        return root / AQ6_EVIDENCE_REGISTER
    path = Path(configured)
    return path if path.is_absolute() else root / path


def configured_known_good_pin(dependency: str) -> str | None:
    raw = os.environ.get(ECOSYSTEM_KNOWN_GOOD_ENV)
    if not raw:
        return None
    try:
        values = json.loads(raw)
    except json.JSONDecodeError:
        return None
    value = values.get(dependency) if isinstance(values, dict) else None
    return value if isinstance(value, str) and semantic_version(value) is not None else None


def replace_cargo_pin(path: Path, dependency: str, version: str, *, exact: bool) -> bool:
    text = path.read_text(encoding="utf-8")
    pattern = re.compile(
        rf'(?m)^(?P<prefix>[ \t]*{re.escape(dependency)}[ \t]*=[ \t]*(?:\{{[^\n]*?version[ \t]*=[ \t]*)?")'
        rf"=?\d+\.\d+\.\d+(?P<suffix>\"[^\n]*)$"
    )
    matches = list(pattern.finditer(text))
    if len(matches) != 1:
        raise ValueError(f"expected exactly one Cargo pin for {dependency} in {path}; found {len(matches)}")
    requirement = "=" if exact else ""
    updated = pattern.sub(rf"\g<prefix>{requirement}{version}\g<suffix>", text, count=1)
    if updated == text:
        return False
    path.write_text(updated, encoding="utf-8")
    return True


def replace_wyvern_pin(path: Path, version: str) -> bool:
    text = path.read_text(encoding="utf-8")
    pattern = re.compile(
        r'(?m)(?P<prefix>(?:WYVERN_PIN|wyvernPin)[ \t]*[=:][ \t]*["\'])'
        r"\d+\.\d+\.\d+(?P<suffix>[\"'][^\n]*)"
    )
    matches = list(pattern.finditer(text))
    if len(matches) != 1:
        raise ValueError(f"expected exactly one WYVERN_PIN in {path}; found {len(matches)}")
    updated = pattern.sub(rf"\g<prefix>{version}\g<suffix>", text, count=1)
    if updated == text:
        return False
    path.write_text(updated, encoding="utf-8")
    return True


def pin_back_ecosystem_dependency(
    root: Path,
    dependency: str,
    last_known_good: str,
    latest: str,
    issue_url: str | None,
    *,
    evidence_register: Path | None = None,
) -> list[Path]:
    """Pin a regressed latest release back and append the required evidence."""
    good_version = semantic_version(last_known_good)
    latest_version = semantic_version(latest)
    if good_version is None or latest_version is None:
        raise ValueError(f"pin-back versions must be semantic versions: {last_known_good}, {latest}")
    if good_version == latest_version:
        raise ValueError(f"pin-back version for {dependency} must differ from regressed latest {latest}")

    changed: list[Path] = []
    if dependency == "wyvern":
        for relative_path in WYVERN_PIN_FILES:
            path = root / relative_path
            if not path.is_file():
                raise ValueError(f"missing Wyvern pin file: {relative_path}")
            if replace_wyvern_pin(path, last_known_good):
                changed.append(relative_path)
    else:
        pin_files = ECOSYSTEM_CARGO_PIN_FILES.get(dependency)
        if pin_files is None:
            raise ValueError(f"unsupported sc-ecosystem dependency: {dependency}")
        for relative_path, cargo_dependency in pin_files:
            path = root / relative_path
            if not path.is_file():
                raise ValueError(f"missing Cargo pin file: {relative_path}")
            if replace_cargo_pin(
                path,
                cargo_dependency,
                last_known_good,
                exact=dependency != "sc-composer",
            ):
                if relative_path not in changed:
                    changed.append(relative_path)

    register = evidence_register or ecosystem_evidence_path(root)
    register.parent.mkdir(parents=True, exist_ok=True)
    issue_reference = issue_url or "not filed; set ATMD_GH_AUTOFIX_ISSUES=1 to file it"
    files = ", ".join(f"`{path}`" for path in changed) or "already at the requested pin"
    with register.open("a", encoding="utf-8") as stream:
        stream.write(
            "\n## Fix-forward pin-back\n\n"
            f"- dependency: `{dependency}`\n"
            f"- regressed latest: `{latest}`\n"
            f"- pinned back to last known-good: `{last_known_good}`\n"
            f"- changed files: {files}\n"
            f"- tracking issue: {issue_reference}\n"
        )
    return changed


def handle_ecosystem_regression(
    root: Path,
    findings: list[Finding],
    dependency: str,
    current: str,
    latest: str,
    failure: str,
) -> None:
    issue_url = maybe_file_dep_currency_issue(root, [(dependency, current, latest)])
    if os.environ.get(ECOSYSTEM_FIX_FORWARD_ENV) != "1":
        append_ecosystem_finding(
            findings,
            f"{dependency} latest release regressed its integration contract",
            f"{failure}; set {ECOSYSTEM_FIX_FORWARD_ENV}=1 with a {ECOSYSTEM_KNOWN_GOOD_ENV} map "
            "to pin back in fix-forward mode, or fix the latest release forward.",
        )
        return

    last_known_good = configured_known_good_pin(dependency)
    if last_known_good is None:
        append_ecosystem_finding(
            findings,
            f"{dependency} regression cannot be pinned back",
            f"{failure}; provide {ECOSYSTEM_KNOWN_GOOD_ENV} with the last-known-good version.",
        )
        return
    try:
        changed = pin_back_ecosystem_dependency(
            root,
            dependency,
            last_known_good,
            latest,
            issue_url,
        )
    except (OSError, ValueError) as error:
        append_ecosystem_finding(
            findings,
            f"{dependency} regression pin-back failed",
            f"{failure}; {error}",
        )
        return
    files = ", ".join(str(path) for path in changed) or "no file changes needed"
    issue = issue_url or "no issue URL (set ATMD_GH_AUTOFIX_ISSUES=1)"
    append_ecosystem_finding(
        findings,
        f"{dependency} latest release regressed; pinned back to {last_known_good}",
        f"{failure}; changed {files}; tracking issue: {issue}. Fix forward before release closure.",
    )


def wyvern_pins(root: Path) -> dict[Path, str]:
    pins: dict[Path, str] = {}
    for relative_path in WYVERN_PIN_FILES:
        path = root / relative_path
        if not path.is_file():
            continue
        matches = WYVERN_PIN_PATTERN.findall(path.read_text(encoding="utf-8"))
        if len(matches) == 1:
            pins[relative_path] = matches[0]
    return pins


def append_ecosystem_finding(
    findings: list[Finding],
    summary: str,
    detail: str = "",
    command: list[str] | None = None,
) -> None:
    findings.append(
        Finding(
            check="sc-ecosystem-preflight",
            severity="error",
            summary=summary,
            detail=detail,
            command=command,
        )
    )


def run_ecosystem_command(
    root: Path,
    findings: list[Finding],
    command: list[str],
    summary: str,
) -> bool:
    completed = run_capture(command, cwd=root)
    if completed.returncode == 0:
        return True
    append_ecosystem_finding(
        findings,
        summary,
        (completed.stderr or completed.stdout).strip(),
        command,
    )
    return False


def validate_ecosystem_currency(
    root: Path,
    findings: list[Finding],
    *,
    dry_run: bool = False,
) -> None:
    """Block a release when an sc-ecosystem pin or its integration proof is stale."""
    stale: list[tuple[str, str, str]] = []
    unresolved: list[str] = []
    latest_versions: dict[str, str] = {}
    direct = direct_registry_dependencies(root)
    for dependency in SC_ECOSYSTEM_CARGO_DEPENDENCIES:
        current = direct.get(dependency)
        if current is None:
            append_ecosystem_finding(
                findings,
                f"missing required sc-ecosystem dependency pin: {dependency}",
                f"Declare {dependency} in the workspace before running release preflight.",
            )
            continue
        latest = latest_registry_version(root, dependency)
        if latest is None:
            unresolved.append(dependency)
            continue
        latest_versions[dependency] = latest
        comparable_current = normalized_dependency_version(current)
        if latest != comparable_current:
            stale.append((dependency, current, latest))

    if unresolved:
        append_ecosystem_finding(
            findings,
            "sc-ecosystem registry releases could not be resolved",
            ", ".join(unresolved),
        )
    if stale:
        detail = "; ".join(
            f"{dependency}: current {current} (pin {normalized_dependency_version(current)}), latest {latest}"
            for dependency, current, latest in stale
        )
        issue_url = maybe_file_dep_currency_issue(root, stale)
        if issue_url:
            detail += f"; tracking issue: {issue_url}"
        append_ecosystem_finding(
            findings,
            "sc-ecosystem dependency pin is not the latest release",
            detail,
        )

    pins = wyvern_pins(root)
    if len(pins) != len(WYVERN_PIN_FILES) or len(set(pins.values())) != 1:
        append_ecosystem_finding(
            findings,
            "Wyvern pin is missing or inconsistent",
            "Both Send-To entry points must carry the same exact WYVERN_PIN.",
        )
        wyvern_pin = next(iter(pins.values()), None)
    else:
        wyvern_pin = next(iter(pins.values()))

    latest_wyvern = latest_wyvern_version(root)
    if latest_wyvern is None:
        append_ecosystem_finding(
            findings,
            "could not resolve the latest Wyvern release",
            f"Run `gh release list --repo {WYVERN_REPOSITORY} --limit 1` with GitHub access.",
        )
    elif wyvern_pin is not None and latest_wyvern != wyvern_pin:
        issue_url = maybe_file_dep_currency_issue(
            root,
            [("wyvern", wyvern_pin, latest_wyvern)],
        )
        detail = f"current pin {wyvern_pin}, latest release {latest_wyvern}"
        if issue_url:
            detail += f"; tracking issue: {issue_url}"
        append_ecosystem_finding(
            findings,
            "Wyvern pin is not the latest release",
            detail,
        )

    wyvern_binary = os.environ.get("ATM_SEND_TO_WYVERN_BIN", "wyvern")
    if shutil.which(wyvern_binary) is None:
        append_ecosystem_finding(
            findings,
            "Wyvern is required on PATH for ecosystem preflight",
            "install wyvern before running preflight; AQ5 runtime lanes remain Wyvern-optional.",
        )
    elif wyvern_pin is not None and not dry_run:
        asset = Path(
            os.environ.get(
                "ATM_SEND_TO_WYVERN_ASSET",
                str(root / "scripts" / "send-to" / "pick-member.html"),
            )
        )
        probe = [
            sys.executable,
            str(root / "scripts" / "send-to" / "probe_wyvern.py"),
            "--pin",
            wyvern_pin,
            "--asset",
            str(asset),
        ]
        if not run_ecosystem_command(root, findings, probe, "Wyvern version/schema preflight probe failed"):
            handle_ecosystem_regression(
                root,
                findings,
                "wyvern",
                wyvern_pin,
                latest_wyvern or wyvern_pin,
                "Wyvern version/schema preflight probe failed",
            )

    if dry_run or stale or unresolved:
        return

    compose_binary = os.environ.get("ATMD_SC_COMPOSE_BIN", "sc-compose")
    if shutil.which(compose_binary) is None:
        append_ecosystem_finding(
            findings,
            "sc-compose is required for ecosystem preflight",
            "install the latest sc-compose release meeting the bootstrap minimum before running preflight.",
        )
    elif validate_sc_compose_binary(root, findings, compose_binary):
        compose_tests_passed = run_ecosystem_command(
            root,
            findings,
            ["cargo", "test", "-p", "atm-template-sc-compose"],
            "sc-compose adapter integration tests failed",
        )
        if not compose_tests_passed:
            handle_ecosystem_regression(
                root,
                findings,
                "sc-composer",
                direct["sc-composer"],
                latest_versions["sc-composer"],
                "sc-compose adapter integration tests failed",
            )
        observability_tests_passed = run_ecosystem_command(
            root,
            findings,
            ["cargo", "test", "-p", "agent-team-mail"],
            "sc-observability ATM integration tests failed",
        )
        if not observability_tests_passed:
            handle_ecosystem_regression(
                root,
                findings,
                "sc-observability",
                direct["sc-observability"],
                latest_versions["sc-observability"],
                "sc-observability ATM integration tests failed",
            )
        vars_file = root / "docs" / "plans" / "phase-aq" / "fixtures" / "sc-compose-preflight-vars.json"
        for template in (
            root / ".claude" / "skills" / "codex-orchestration" / "dev-template.xml.j2",
            root / ".claude" / "skills" / "plan-hardening" / "01-plan-scope-review.xml.j2",
        ):
            template_passed = run_ecosystem_command(
                root,
                findings,
                [
                    compose_binary,
                    "render",
                    "--file",
                    str(template),
                    "--var-file",
                    str(vars_file),
                    "--check-render",
                ],
                f"sc-compose canonical template smoke failed: {template.relative_to(root)}",
            )
            if not template_passed:
                handle_ecosystem_regression(
                    root,
                    findings,
                    "sc-composer",
                    direct["sc-composer"],
                    latest_versions["sc-composer"],
                    f"sc-compose canonical template smoke failed: {template.relative_to(root)}",
                )

    # The fixture validator is intentionally independent of Wyvern so the AQ5
    # fallback lanes remain runnable on hosts without the optional binary.
    fixture_test = root / ".just" / "tests" / "test_send_to_surface.py"
    run_ecosystem_command(
        root,
        findings,
        [sys.executable, str(fixture_test)],
        "AQ5 picker fixture regression suite failed",
    )


def validate_generic_dependency_currency(root: Path, findings: list[Finding]) -> None:
    if os.environ.get(CHECK_DEP_CURRENCY_ENV) != "1":
        findings.append(
            Finding(
                check="dependency-currency",
                severity="warning",
                summary=f"dependency currency check skipped; set {CHECK_DEP_CURRENCY_ENV}=1 to enable it",
            )
        )
        return

    stale: list[tuple[str, str, str]] = []
    unresolved: list[str] = []
    for dep, current in sorted(direct_registry_dependencies(root).items()):
        latest = latest_registry_version(root, dep)
        if latest is None:
            unresolved.append(dep)
            continue
        if latest != normalized_dependency_version(current):
            stale.append((dep, current, latest))

    if unresolved:
        findings.append(
            Finding(
                check="dependency-currency",
                severity="warning",
                summary="dependency currency check could not resolve some crates via cargo search",
                detail=", ".join(unresolved),
            )
        )
    if stale:
        detail = "; ".join(f"{dep}: current {current}, latest {latest}" for dep, current, latest in stale)
        findings.append(
            Finding(
                check="dependency-currency",
                severity="warning",
                summary="stale direct dependency versions detected",
                detail=detail,
            )
        )
        maybe_file_dep_currency_issue(root, stale)


def validate_dependency_currency(
    root: Path,
    findings: list[Finding],
    *,
    ecosystem_dry_run: bool = False,
) -> None:
    """Run the legacy advisory sweep and the blocking sc-ecosystem gate."""
    validate_generic_dependency_currency(root, findings)
    validate_ecosystem_currency(root, findings, dry_run=ecosystem_dry_run)


def validate_phase_ad_readiness(root: Path, findings: list[Finding]) -> None:
    readiness_path = root / "docs" / "plans" / "phase-AD" / "readiness.md"
    smoke_normal = root / "reports" / "smoke" / "smoke.md"
    smoke_thorough = root / "reports" / "smoke" / "smoke-thorough.md"
    message_received_boundary_toml = (
        root / "boundaries" / "atm-core" / "message-received-hook-emitter.toml"
    )
    graft_receiver_boundary_toml = (
        root / "boundaries" / "atm-graft" / "message-received-hook.toml"
    )
    boundary_inventory = root / "docs" / "atm-core" / "boundaries.md"
    graft_boundary_inventory = root / "docs" / "atm-graft" / "boundaries.md"

    missing = [
        path
        for path in (
            readiness_path,
            smoke_normal,
            smoke_thorough,
            message_received_boundary_toml,
            graft_receiver_boundary_toml,
            boundary_inventory,
            graft_boundary_inventory,
        )
        if not path.exists()
    ]
    if missing:
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="phase AD readiness artifacts are missing",
                detail=", ".join(str(path.relative_to(root)) for path in missing),
            )
        )
        return

    readiness_text = readiness_path.read_text(encoding="utf-8")
    boundary_text = boundary_inventory.read_text(encoding="utf-8")
    graft_boundary_text = graft_boundary_inventory.read_text(encoding="utf-8")
    required_readiness_markers = (
        "# Phase AD Readiness",
        "`AD.25`",
        "`AD.29`",
        "`AD.30`",
        "`reports/smoke/smoke.md`",
        "`reports/smoke/smoke-thorough.md`",
    )
    missing_markers = [
        marker for marker in required_readiness_markers if marker not in readiness_text
    ]
    if missing_markers:
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="phase AD readiness document is incomplete",
                detail=", ".join(missing_markers),
            )
        )
    if "release verdict:" not in readiness_text:
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="phase AD readiness document is missing the release verdict marker",
                detail="docs/plans/phase-AD/readiness.md must state the current release verdict, even when AD.30 still owns the final close/not-close decision",
            )
        )

    if "## MessageReceivedHookEmitter" not in boundary_text:
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="MessageReceivedHookEmitter boundary inventory entry is missing",
                detail="docs/atm-core/boundaries.md does not contain the MessageReceivedHookEmitter heading",
            )
        )
    if "## Message Received Hook" not in graft_boundary_text:
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="GraftReceiveHook boundary inventory entry is missing",
                detail="docs/atm-graft/boundaries.md does not contain the Message Received Hook heading",
            )
        )

    expected_sprint_statuses = {
        "AD.1": "complete",
        "AD.2": "complete",
        "AD.3": "complete",
        "AD.4": "complete",
        "AD.5": "complete",
        "AD.6": "complete",
        "AD.7": "complete",
        "AD.8": "complete",
        "AD.9": "complete",
        "AD.10": "complete",
        "AD.11": "complete",
    }
    for sprint_id, expected_status in expected_sprint_statuses.items():
        sprint_path = root / "docs" / "plans" / "phase-AD" / f"sprint-{sprint_id.replace('.', '')}.md"
        actual_status = phase_ad_frontmatter_value(sprint_path, "status")
        if actual_status != expected_status:
            findings.append(
                Finding(
                    check="phase-ad-readiness",
                    severity="error",
                    summary=f"{sprint_id} status does not match the readiness contract",
                    detail=f"{sprint_path.relative_to(root)} has status={actual_status!r}; expected {expected_status!r}",
                )
            )

    message_received_boundary_state = tomllib.loads(
        message_received_boundary_toml.read_text(encoding="utf-8")
    ).get(
        "status", {}
    ).get("state")
    if message_received_boundary_state != "active":
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="MessageReceivedHookEmitter boundary state does not match the readiness contract",
                detail=(
                    "boundaries/atm-core/message-received-hook-emitter.toml has "
                    f"state={message_received_boundary_state!r}; expected 'active'"
                ),
            )
        )

    graft_receiver_boundary_state = tomllib.loads(
        graft_receiver_boundary_toml.read_text(encoding="utf-8")
    ).get("status", {}).get("state")
    if graft_receiver_boundary_state != "active":
        findings.append(
            Finding(
                check="phase-ad-readiness",
                severity="error",
                summary="GraftReceiveHook boundary state does not match the readiness contract",
                detail=(
                    "boundaries/atm-graft/message-received-hook.toml has "
                    f"state={graft_receiver_boundary_state!r}; expected 'active'"
                ),
            )
        )


def phase_ad_frontmatter_value(path: Path, key: str) -> str | None:
    text = path.read_text(encoding="utf-8")
    frontmatter_match = re.match(r"---\n(.*?)\n---", text, re.DOTALL)
    if frontmatter_match is None:
        return None
    key_match = re.search(rf"^{re.escape(key)}:\s*(.+)$", frontmatter_match.group(1), re.MULTILINE)
    if key_match is None:
        return None
    return key_match.group(1).strip()


def write_findings(root: Path, version: str, findings_path: Path, findings: list[Finding]) -> None:
    payload = {
        "generatedAt": utc_now(),
        "branch": current_ref(root),
        "version": version,
        "status": "fail" if any(f.blocks for f in findings) else "pass",
        "findings": [asdict(f) | {"blocks": f.blocks} for f in findings],
    }
    findings_path.parent.mkdir(parents=True, exist_ok=True)
    findings_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Run the retained release validation suite")
    parser.add_argument(
        "target",
        nargs="?",
        default="all",
        choices=(
            "all",
            "validate",
            "lint",
            "cli-surface",
            "support-files",
            "send-to-test-seams",
            "manifest",
            "publish-surface",
            "release-binaries",
            "inventory",
            "cargo-lock-drift",
            "dependency-currency",
            "ecosystem-preflight",
            "phase-ad-readiness",
        ),
    )
    parser.add_argument("--version", help="Release version to validate; defaults to workspace.package.version")
    parser.add_argument(
        "--findings",
        default="artifacts/findings/release-findings.json",
        help="Path to findings JSON output",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Resolve ecosystem releases and pins without running integration commands",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    root = repo_root()
    explicit_version = args.version is not None
    version = args.version or workspace_version(root)
    if version != workspace_version(root):
        raise SystemExit(
            f"release version mismatch: expected workspace version {workspace_version(root)}, got {version}"
        )

    findings: list[Finding] = []
    actions = {
        "support-files": lambda: validate_support_files(root, findings),
        "send-to-test-seams": lambda: validate_send_to_test_seams(root, findings),
        "lint": lambda: validate_lint(root, findings),
        "cli-surface": lambda: validate_cli_surface(root, findings),
        "manifest": lambda: validate_manifest(
            root,
            findings,
        ),
        "publish-surface": lambda: validate_publish_surface(
            root,
            version,
            findings,
            enforce_release_version=explicit_version,
        ),
        "release-binaries": lambda: validate_release_binaries(root, findings),
        "inventory": lambda: validate_inventory(root, version, findings),
        "cargo-lock-drift": lambda: validate_cargo_lock_drift(
            root,
            findings,
            enforce_release_window=explicit_version,
        ),
        "dependency-currency": lambda: validate_dependency_currency(
            root,
            findings,
            ecosystem_dry_run=args.dry_run,
        ),
        "ecosystem-preflight": lambda: validate_ecosystem_currency(
            root,
            findings,
            dry_run=args.dry_run,
        ),
        "phase-ad-readiness": lambda: validate_phase_ad_readiness(root, findings),
    }

    findings_path = root / args.findings
    try:
        effective_target = "all" if args.target == "validate" else args.target
        if effective_target == "all":
            for target in DEFAULT_RELEASE_TARGETS:
                print(f"== validate {target} ==")
                actions[target]()
        else:
            actions[effective_target]()
    finally:
        write_findings(root, version, findings_path, findings)
        print(f"wrote findings: {findings_path}")

    blockers = [finding for finding in findings if finding.blocks]
    if blockers:
        print("release validation blockers:")
        for finding in blockers:
            print(f"- [{finding.check}] {finding.summary}")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
