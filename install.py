#!/usr/bin/env python3
"""Install sc-publish assets and render repository-specific manifests."""

from __future__ import annotations

import argparse
import difflib
import json
import re
import shutil
import sys
import tempfile
import tomllib
from pathlib import Path, PureWindowsPath
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from sc_compose import ComposeRequest


PACKAGE_ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE_ROOT / ".github" / "scripts"))
from release_python import wheel_targets

SOURCE_ROOT_MARKER = ".sc-publish-source-root"
TEMPLATES = {
    Path("release/publish-channel-contracts.toml.j2"): Path(
        "release/publish-channel-contracts.toml"
    ),
    Path("release/publish-artifacts.toml.j2"): Path("release/publish-artifacts.toml"),
    Path("release/publish-preflight.toml.j2"): Path("release/publish-preflight.toml"),
}

CHANNEL_NAMES = ("pypi", "npm", "homebrew", "scoop", "winget")

# Optional consumer-owned reusable workflows called by Release Preflight. The
# kit always passes these inputs; declared `with` inputs must not reuse them.
PREFLIGHT_WORKFLOW = Path(".github/workflows/release-preflight.yml")
PREFLIGHT_WORKFLOW_ID = re.compile(r"[a-z0-9][a-z0-9_-]*")
PREFLIGHT_WORKFLOW_INPUT = re.compile(r"[A-Za-z_][A-Za-z0-9_-]*")
PREFLIGHT_WORKFLOW_KIT_INPUTS = ("version", "candidate_sha")
PREFLIGHT_WORKFLOW_OUTCOME_SCRIPT = """\
set -euo pipefail
python3 - <<'PY'
import json
import os

needs = json.loads(os.environ["NEEDS"])
rows = [f"| {job} | {need['result']} |" for job, need in sorted(needs.items())]
summary = "\\n".join(["| Consumer preflight workflow | Result |", "|---|---|", *rows])
print(summary)
with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as handle:
    handle.write(summary + "\\n")
failed = [job for job, need in sorted(needs.items()) if need["result"] != "success"]
if failed:
    raise SystemExit(f"Consumer preflight workflow(s) did not succeed: {', '.join(failed)}")
PY
"""

# Copied byte-for-byte, but installed under a different consumer path so the
# kit never overwrites a consumer-owned file of the same name.
RENAMED_FILES = {
    Path("README.md"): Path("README.sc-publish.md"),
}

# Empty sentinels keep every channel variable defined under
# strict-undeclared-variable rendering; undeclared channels render no table.
CHANNEL_TEMPLATE_SENTINELS: dict[str, dict[str, Any]] = {
    "npm": {"workflow": "", "dispatch_inputs": {}},
    "pypi": {
        "workflow": "",
        "dispatch_inputs": {},
        "credential_rehearsal_inputs": {},
        "test_repository": "",
        "production_repository": "",
    },
    "homebrew": {
        "workflow": "",
        "dispatch_inputs": {},
        "tap_repository": "",
        "renderer_target": "",
        "formulas": [],
        "assets": [],
    },
    "winget": {
        "workflow": "",
        "dispatch_inputs": {},
        "identifier": "",
        "installer_target": "",
    },
    "scoop": {
        "workflow": "",
        "dispatch_inputs": {},
        "bucket_repository": "",
        "manifest_path": "",
        "manifest_template": "",
        "installer_target": "",
        "binary": "",
        "binaries": [],
        "has_binaries": False,
        "renderer_target": "",
    },
}


def _require_mapping(value: object, label: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise argparse.ArgumentTypeError(f"{label} must be an object")
    return value


def _require_string(value: object, label: str) -> str:
    if not isinstance(value, str) or not value:
        raise argparse.ArgumentTypeError(f"{label} must be a non-empty string")
    return value


def _require_array(value: object, label: str) -> list[Any]:
    if not isinstance(value, list):
        raise argparse.ArgumentTypeError(f"{label} must be an array")
    return value


def _require_boolean(value: object, label: str) -> bool:
    if type(value) is not bool:
        raise argparse.ArgumentTypeError(f"{label} must be a boolean")
    return value


def _require_non_negative_integer(value: object, label: str) -> int:
    if type(value) is not int or value < 0:
        raise argparse.ArgumentTypeError(f"{label} must be a non-negative integer")
    return value


def _require_string_array(value: object, label: str) -> list[str]:
    entries = _require_array(value, label)
    for position, entry in enumerate(entries, start=1):
        _require_string(entry, f"{label}[{position}]")
    return entries


def _require_string_mapping(value: object, label: str) -> dict[str, str]:
    mapping = _require_mapping(value, label)
    for key, entry in mapping.items():
        _require_string(key, f"{label} key")
        _require_string(entry, f"{label}.{key}")
    return mapping


def _require_entries(
    values: object, label: str, required_fields: tuple[str, ...]
) -> list[dict[str, Any]]:
    entries = _require_array(values, label)
    for position, entry in enumerate(entries, start=1):
        mapping = _require_mapping(entry, f"{label}[{position}]")
        for field in required_fields:
            _require_string(mapping.get(field), f"{label}[{position}].{field}")
    return entries


def load_install_values(path: Path) -> dict[str, object]:
    """Load the complete, caller-declared publish manifest contract."""
    try:
        values = _require_mapping(json.loads(path.read_text(encoding="utf-8")), "install input")
    except OSError as error:
        raise argparse.ArgumentTypeError(f"cannot read --input {path}: {error}") from error
    except json.JSONDecodeError as error:
        raise argparse.ArgumentTypeError(f"--input must contain JSON: {error}") from error

    if values.get("schema_version") != 1:
        raise argparse.ArgumentTypeError("schema_version must be 1")

    if "publication_continuity" in values:
        from publication_continuity import configuration as continuity_configuration
        try:
            continuity_configuration(values)
        except ValueError as error:
            raise argparse.ArgumentTypeError(str(error)) from error

    if "go_modules" in values:
        from go_release import configuration as go_configuration
        try:
            go_configuration(values)
        except ValueError as error:
            raise argparse.ArgumentTypeError(str(error)) from error

    project = _require_mapping(values.get("project"), "project")
    for field in ("name", "archive_prefix", "description", "homepage", "license"):
        _require_string(project.get(field), f"project.{field}")
    for field in ("readme_dependency_crate", "workspace_toml", "rust_toolchain"):
        if field in project:
            _require_string(project[field], f"project.{field}")

    if "sc_lint_source_revision" in project:
        revision = _require_string(project["sc_lint_source_revision"], "project.sc_lint_source_revision")
        if not re.fullmatch(r"[0-9a-f]{40}", revision):
            raise argparse.ArgumentTypeError("project.sc_lint_source_revision must be a full lowercase 40-character commit SHA")

    release_targets = _require_entries(
        values.get("release_targets"), "release_targets", ("target", "os", "archive")
    )
    if not release_targets:
        raise argparse.ArgumentTypeError("release_targets must not be empty")

    crates = _require_array(values.get("crates"), "crates")
    publish_orders: set[int] = set()
    for position, crate in enumerate(crates, start=1):
        crate_value = _require_mapping(crate, f"crates[{position}]")
        _require_string(crate_value.get("artifact"), f"crates[{position}].artifact")
        _require_string(crate_value.get("package"), f"crates[{position}].package")
        _require_string(crate_value.get("cargo_toml"), f"crates[{position}].cargo_toml")
        if "version" in crate_value:
            _require_string(crate_value["version"], f"crates[{position}].version")
        publish = _require_boolean(crate_value.get("publish"), f"crates[{position}].publish")
        if "verify_registry_visibility" in crate_value:
            _require_boolean(
                crate_value["verify_registry_visibility"],
                f"crates[{position}].verify_registry_visibility",
            )
        _require_non_negative_integer(
            crate_value.get("wait_after_publish_seconds"),
            f"crates[{position}].wait_after_publish_seconds",
        )
        publish_order = _require_non_negative_integer(
            crate_value.get("publish_order"), f"crates[{position}].publish_order"
        )
        if publish and publish_order == 0:
            raise argparse.ArgumentTypeError(
                f"crates[{position}].publish_order must be positive when publish is true"
            )
        if not publish and publish_order != 0:
            raise argparse.ArgumentTypeError(
                f"crates[{position}].publish_order must be zero when publish is false"
            )
        if not publish:
            continue
        if publish_order in publish_orders:
            raise argparse.ArgumentTypeError(
                f"crates[{position}].publish_order must be unique"
            )
        publish_orders.add(publish_order)

    release_binaries = _require_entries(values.get("release_binaries"), "release_binaries", ("name",))
    for position, binary in enumerate(release_binaries, start=1):
        if "bundled_paths" not in binary:
            continue
        for path_position, bundled_path in enumerate(
            _require_array(binary["bundled_paths"], f"release_binaries[{position}].bundled_paths"),
            start=1,
        ):
            bundled = _require_mapping(
                bundled_path, f"release_binaries[{position}].bundled_paths[{path_position}]"
            )
            _require_string(bundled.get("source"), "bundled_paths.source")
            _require_string(bundled.get("destination"), "bundled_paths.destination")
            _require_string_array(
                bundled.get("homebrew_destination_components"),
                "bundled_paths.homebrew_destination_components",
            )

    if "prerelease" in values:
        prerelease = _require_mapping(values["prerelease"], "prerelease")
        for field in ("tag_prefix", "tag_script", "install_root", "post_install", "verify"):
            _require_string(prerelease.get(field), f"prerelease.{field}")
        # Optional: a wheels-only consumer declares [] or omits binaries.
        prerelease_binaries = _require_string_array(prerelease.get("binaries", []), "prerelease.binaries")
        undeclared = sorted(set(prerelease_binaries) - {binary["name"] for binary in release_binaries})
        if undeclared:
            raise argparse.ArgumentTypeError(
                "prerelease.binaries references undeclared release binary(s): " + ", ".join(undeclared)
            )
        _require_string_array(
            prerelease.get("protected_branches"), "prerelease.protected_branches"
        )
        selectors = _require_string_mapping(prerelease.get("selector_dir"), "prerelease.selector_dir")
        if set(selectors) != {"darwin", "linux", "windows"}:
            raise argparse.ArgumentTypeError("prerelease.selector_dir must declare darwin, linux, and windows")

    python_packages = _require_entries(
        values.get("python_packages"),
        "python_packages",
        ("artifact", "package", "manifest", "module"),
    )
    for position, package in enumerate(python_packages, start=1):
        if "publish" in package:
            _require_string(package["publish"], f"python_packages[{position}].publish")
    distributions = _require_entries(
        values.get("python_distributions"),
        "python_distributions",
        ("name", "source", "module_path"),
    )
    for position, distribution in enumerate(distributions, start=1):
        _require_boolean(distribution.get("sdist"), f"python_distributions[{position}].sdist")
        try:
            wheel_targets(distribution, continuity="publication_continuity" in values)
        except (ValueError, KeyError) as error:
            raise argparse.ArgumentTypeError(f"python_distributions[{position}]: {error}") from error
        cargo_manifest = distribution.get("cargo_manifest")
        build_system = distribution.get("build_system")
        if cargo_manifest is None and build_system is None:
            raise argparse.ArgumentTypeError(
                f"python_distributions[{position}] requires cargo_manifest or build_system"
            )
        if cargo_manifest is not None and build_system is not None:
            raise argparse.ArgumentTypeError(
                f"python_distributions[{position}] must not set both cargo_manifest and build_system"
            )
        if cargo_manifest is not None:
            _require_string(cargo_manifest, f"python_distributions[{position}].cargo_manifest")
        if build_system is not None:
            if _require_string(build_system, f"python_distributions[{position}].build_system") != "setuptools":
                raise argparse.ArgumentTypeError(
                    f"python_distributions[{position}].build_system must be setuptools"
                )

    if "prerelease" in values and not values["prerelease"].get("binaries") and not any(
        distribution.get("wheels") for distribution in distributions
    ):
        raise argparse.ArgumentTypeError(
            "prerelease installs nothing: declare prerelease.binaries or python_distributions wheels"
        )

    npm_packages = _require_entries(values.get("npm_packages", []), "npm_packages", ("name", "source"))
    names = [entry["name"] for entry in npm_packages]
    if len(names) != len(set(names)):
        raise argparse.ArgumentTypeError("npm_packages names must be unique")
    asset_names = [entry["name"].replace("@", "").replace("/", "-") for entry in npm_packages]
    if len(asset_names) != len(set(asset_names)):
        raise argparse.ArgumentTypeError("npm_packages archive names must be unique")
    for entry in npm_packages:
        if not re.fullmatch(r"(?:@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*", entry["name"]):
            raise argparse.ArgumentTypeError("invalid npm package name")
        source = Path(entry["source"])
        if source.is_absolute() or ".." in source.parts:
            raise argparse.ArgumentTypeError("npm_packages source must stay within the repository")

    # Channels are opt-in: a consumer declares only the post-release channels
    # it actually publishes to, and only declared channels render a table.
    channels = _require_mapping(values.get("channels"), "channels")
    if bool(npm_packages) != ("npm" in channels):
        raise argparse.ArgumentTypeError("npm_packages and channels.npm must be declared together")
    unknown_channels = sorted(set(channels) - set(CHANNEL_NAMES))
    if unknown_channels:
        raise argparse.ArgumentTypeError(
            f"channels declares unsupported name(s): {', '.join(unknown_channels)}"
        )
    for name in CHANNEL_NAMES:
        if name not in channels:
            continue
        channel = _require_mapping(channels[name], f"channels.{name}")
        _require_string(channel.get("workflow"), f"channels.{name}.workflow")
        _require_string_mapping(channel.get("dispatch_inputs"), f"channels.{name}.dispatch_inputs")
        if "credential_rehearsal_inputs" in channel:
            _require_string_mapping(channel["credential_rehearsal_inputs"], f"channels.{name}.credential_rehearsal_inputs")
        if "credential_rehearsal_workflow" in channel:
            workflow = _require_string(channel["credential_rehearsal_workflow"], f"channels.{name}.credential_rehearsal_workflow")
            if not re.fullmatch(r"[A-Za-z0-9_-]+\.ya?ml", workflow) or not (PACKAGE_ROOT / ".github/workflows" / workflow).is_file():
                raise argparse.ArgumentTypeError(f"channels.{name}.credential_rehearsal_workflow must name an installed kit workflow")
        if "credential_rehearsal_tag_input" in channel:
            tag_input = _require_string(channel["credential_rehearsal_tag_input"], f"channels.{name}.credential_rehearsal_tag_input")
            if not PREFLIGHT_WORKFLOW_INPUT.fullmatch(tag_input) or tag_input in channel.get("credential_rehearsal_inputs", {}):
                raise argparse.ArgumentTypeError(f"channels.{name}.credential_rehearsal_tag_input must be a unique workflow input identifier")
    if "pypi" in channels:
        pypi = _require_mapping(channels["pypi"], "channels.pypi")
        _require_string_mapping(pypi.get("credential_rehearsal_inputs", {}), "channels.pypi.credential_rehearsal_inputs")
        for field in ("test_repository", "production_repository"):
            _require_string(pypi.get(field), f"channels.pypi.{field}")
    if "homebrew" in channels:
        homebrew = _require_mapping(channels["homebrew"], "channels.homebrew")
        for field in ("tap_repository", "renderer_target"):
            _require_string(homebrew.get(field), f"channels.homebrew.{field}")
        for formula_position, formula in enumerate(
            _require_array(homebrew.get("formulas"), "channels.homebrew.formulas"), start=1
        ):
            formula_value = _require_mapping(formula, f"channels.homebrew.formulas[{formula_position}]")
            for field in (
                "path",
                "template",
                "class",
                "test_command",
                "test_output",
                "release_track",
            ):
                _require_string(formula_value.get(field), f"channels.homebrew.formulas[{formula_position}].{field}")
            binaries = _require_string_array(formula_value.get("binaries"), f"channels.homebrew.formulas[{formula_position}].binaries")
            # test_binary defaults to the first binary, so it is required only with no binaries.
            if "test_binary" in formula_value or not binaries:
                _require_string(
                    formula_value.get("test_binary"), f"channels.homebrew.formulas[{formula_position}].test_binary"
                )
        assets = _require_entries(homebrew.get("assets"), "channels.homebrew.assets", ("key", "target"))
        asset_keys = [asset["key"] for asset in assets]
        if len(asset_keys) != len(set(asset_keys)):
            raise argparse.ArgumentTypeError("channels.homebrew.assets keys must be unique")
        required_asset_keys = {"macos_arm", "macos_intel", "linux"}
        if set(asset_keys) != required_asset_keys:
            raise argparse.ArgumentTypeError(
                "channels.homebrew.assets must declare exactly: macos_arm, macos_intel, linux"
            )
    for name, fields in {
        "winget": ("identifier", "installer_target"),
        "scoop": (
            "bucket_repository",
            "manifest_path",
            "manifest_template",
            "installer_target",
            "renderer_target",
        ),
    }.items():
        if name not in channels:
            continue
        channel = _require_mapping(channels[name], f"channels.{name}")
        for field in fields:
            _require_string(channel.get(field), f"channels.{name}.{field}")
    if "scoop" in channels:
        scoop = _require_mapping(channels["scoop"], "channels.scoop")
        if ("binary" in scoop) == ("binaries" in scoop):
            raise argparse.ArgumentTypeError(
                "channels.scoop must define exactly one of binary or binaries"
            )
        if "binary" in scoop:
            _require_string(scoop["binary"], "channels.scoop.binary")
        else:
            scoop_binaries = _require_string_array(scoop["binaries"], "channels.scoop.binaries")
            if not scoop_binaries or len(set(scoop_binaries)) != len(scoop_binaries):
                raise argparse.ArgumentTypeError(
                    "channels.scoop.binaries must be a non-empty list without duplicates"
                )
            undeclared = sorted(set(scoop_binaries) - {binary["name"] for binary in release_binaries})
            if undeclared:
                raise argparse.ArgumentTypeError(
                    f"channels.scoop.binaries references undeclared release binary(s): {', '.join(undeclared)}"
                )

    if "homebrew" in channels or "scoop" in channels:
        _require_string(project.get("renderer_archive_path"), "project.renderer_archive_path")

    preflight_checks: list[dict[str, str]] = []
    if "preflight_checks" in values:
        for position, entry in enumerate(
            _require_array(values["preflight_checks"], "preflight_checks"), start=1
        ):
            mapping = _require_mapping(entry, f"preflight_checks[{position}]")
            preflight_checks.append(
                {
                    "id": _require_string(mapping.get("id"), f"preflight_checks[{position}].id"),
                    "description": _require_string(
                        mapping.get("description"), f"preflight_checks[{position}].description"
                    ),
                    "run": _require_string(mapping.get("run"), f"preflight_checks[{position}].run"),
                }
            )
    values["preflight_checks"] = preflight_checks

    docli_value = values.get("docli")
    if docli_value is None:
        values["docli"] = None
    else:
        docli = _require_mapping(docli_value, "docli")
        enabled = docli.get("enabled", True)
        if type(enabled) is not bool:
            raise argparse.ArgumentTypeError("docli.enabled must be a boolean")
        if not enabled:
            values["docli"] = None
        else:
            drift_paths = _require_string_array(docli.get("drift_paths"), "docli.drift_paths")
            if not drift_paths:
                raise argparse.ArgumentTypeError("docli.drift_paths must not be empty when docli is enabled")
            description = docli.get("description")
            values["docli"] = {
                "generate_script": _require_string(docli.get("generate_script"), "docli.generate_script"),
                "drift_paths": drift_paths,
                "description": (
                    _require_string(description, "docli.description")
                    if description is not None
                    else "sc-docli CLI HTML docs are committed and drift-free"
                ),
            }
            if "sc_docli_version" in docli:
                _require_string(docli["sc_docli_version"], "docli.sc_docli_version")

    values["preflight_workflows"] = _load_preflight_workflows(values.get("preflight_workflows", []))
    if "archive_verification" in values:
        from archive_verification import configuration
        try:
            configuration(values)
        except ValueError as error:
            raise argparse.ArgumentTypeError(str(error)) from error
    if "rc_python_compatibility" in values:
        from rc_python_compatibility import configuration
        try:
            configuration(values)
        except ValueError as error:
            raise argparse.ArgumentTypeError(str(error)) from error
    return values


def _load_preflight_workflows(value: object) -> list[dict[str, Any]]:
    """Validate the optional consumer-owned reusable workflows called by preflight."""
    workflows: list[dict[str, Any]] = []
    for position, entry in enumerate(_require_array(value, "preflight_workflows"), start=1):
        label = f"preflight_workflows[{position}]"
        mapping = _require_mapping(entry, label)
        unknown = set(mapping) - {"id", "description", "uses", "with"}
        if unknown:
            raise argparse.ArgumentTypeError(f"{label} has unknown field(s): {', '.join(sorted(unknown))}")
        workflow_id = _require_string(mapping.get("id"), f"{label}.id")
        if not PREFLIGHT_WORKFLOW_ID.fullmatch(workflow_id):
            raise argparse.ArgumentTypeError(f"{label}.id must match {PREFLIGHT_WORKFLOW_ID.pattern}")
        inputs = _require_mapping(mapping.get("with", {}), f"{label}.with")
        for name, input_value in inputs.items():
            if not PREFLIGHT_WORKFLOW_INPUT.fullmatch(name) or name in PREFLIGHT_WORKFLOW_KIT_INPUTS:
                raise argparse.ArgumentTypeError(
                    f"{label}.with.{name} must be an input name other than "
                    f"{', '.join(PREFLIGHT_WORKFLOW_KIT_INPUTS)}"
                )
            if not isinstance(input_value, (str, bool, int)):
                raise argparse.ArgumentTypeError(f"{label}.with.{name} must be a string, boolean or integer")
        workflows.append(
            {
                "id": workflow_id,
                "description": _require_string(mapping.get("description"), f"{label}.description"),
                "uses": _require_string(mapping.get("uses"), f"{label}.uses"),
                "with": inputs,
            }
        )
    ids = [workflow["id"] for workflow in workflows]
    if len(ids) != len(set(ids)):
        raise argparse.ArgumentTypeError("preflight_workflows ids must be unique")
    return workflows


def preflight_workflow_jobs(workflows: list[dict[str, Any]]) -> str:
    """Return the jobs appended to release-preflight.yml for declared workflows.

    Each declared workflow is called with the dispatched version and candidate
    commit plus its declared inputs. It inherits the workflow's read-all token
    and receives no secrets. One job then records every call's result and fails
    unless all succeeded. No declared workflow returns an empty string, so the
    installed workflow is the kit file byte for byte.
    """
    if not workflows:
        return ""
    lines: list[str] = []
    job_ids = []
    for workflow in workflows:
        job_id = f"consumer_workflow_{workflow['id']}"
        job_ids.append(job_id)
        lines += [
            "",
            f"  {job_id}:",
            f"    name: {json.dumps(workflow['description'])}",
            f"    uses: {json.dumps(workflow['uses'])}",
            "    with:",
            "      version: ${{ inputs.version }}",
            "      candidate_sha: ${{ github.sha }}",
        ]
        lines += [f"      {name}: {json.dumps(value)}" for name, value in workflow["with"].items()]
    lines += [
        "",
        "  consumer_workflows:",
        "    name: Record consumer preflight workflow outcomes",
        "    if: ${{ always() }}",
        f"    needs: [{', '.join(job_ids)}]",
        "    runs-on: ubuntu-latest",
        "    steps:",
        "      - name: Deny release unless every consumer preflight workflow succeeded",
        "        shell: bash",
        "        env:",
        "          NEEDS: ${{ toJSON(needs) }}",
        "        run: |",
    ]
    lines += [f"          {line}" if line else "" for line in PREFLIGHT_WORKFLOW_OUTCOME_SCRIPT.splitlines()]
    return "\n".join(lines) + "\n"


def install_sources(
    copies: list[tuple[Path, Path]], values: dict[str, object], directory: Path
) -> list[tuple[Path, Path]]:
    """Return copy sources, extending release-preflight.yml only when workflows are declared."""
    jobs = preflight_workflow_jobs(_require_array(values.get("preflight_workflows", []), "preflight_workflows"))
    rc = "rc_python_compatibility" in values
    archive = "archive_verification" in values
    if not jobs and not rc and not archive:
        return copies
    sources = []
    for source, relative in copies:
        if jobs and relative == PREFLIGHT_WORKFLOW:
            extended = directory / PREFLIGHT_WORKFLOW.name
            extended.write_bytes(source.read_bytes() + jobs.encode("utf-8"))
            source = extended
        if archive and relative.as_posix() in {".github/workflows/release.yml", ".github/workflows/prerelease-archive.yml"}:
            from archive_verification import extend_workflow
            extended = directory / relative.name
            extended.write_text(extend_workflow(source.read_text(), values), encoding="utf-8")
            source = extended
        if rc and str(relative) in {".github/workflows/release.yml", ".github/workflows/release-candidate.yml"}:
            from rc_python_compatibility import extend_workflow
            extended = directory / relative.name
            extended.write_text(extend_workflow(source.read_text(), relative.as_posix(), values), encoding="utf-8")
            source = extended
        sources.append((source, relative))
    return sources


def _toml_literal(value: object) -> str:
    """Return a TOML literal for JSON-compatible manifest values."""
    if isinstance(value, str):
        return json.dumps(value)
    if type(value) is bool:
        return "true" if value else "false"
    if type(value) is int:
        return str(value)
    if isinstance(value, list):
        return "[" + ", ".join(_toml_literal(entry) for entry in value) + "]"
    if isinstance(value, dict):
        entries = []
        for key, entry in value.items():
            key_text = key if key.replace("_", "").replace("-", "").isalnum() else json.dumps(key)
            entries.append(f"{key_text} = {_toml_literal(entry)}")
        return "{ " + ", ".join(entries) + " }"
    raise TypeError(f"unsupported TOML literal value: {type(value).__name__}")


def _toml_scalars(mapping: dict[str, Any], literal_lists: tuple[str, ...] = ()) -> dict[str, Any]:
    """Serialize scalar template fields while retaining table-array structure."""
    converted: dict[str, Any] = {}
    for key, value in mapping.items():
        if key in literal_lists:
            converted[key] = _toml_literal(value)
        elif isinstance(value, (str, bool, int)):
            converted[key] = _toml_literal(value)
        else:
            converted[key] = value
    return converted


def template_values(values: dict[str, object]) -> dict[str, object]:
    """Convert validated JSON values to TOML-safe values for the Jinja template."""
    project = _require_mapping(values["project"], "project")
    channels = _require_mapping(values["channels"], "channels")
    converted_channels: dict[str, Any] = {}
    for name in CHANNEL_NAMES:
        if name not in channels:
            converted_channels[name] = _toml_scalars(
                dict(CHANNEL_TEMPLATE_SENTINELS[name]),
                ("dispatch_inputs", "credential_rehearsal_inputs", "binaries"),
            )
            continue
        channel = _require_mapping(channels[name], f"channels.{name}")
        converted = _toml_scalars(
            channel,
            ("dispatch_inputs", "credential_rehearsal_inputs", "binaries"),
        )
        if name == "scoop":
            converted["has_binaries"] = "binaries" in channel
            converted.setdefault("binaries", "[]")
            converted.setdefault("binary", '""')
        if name == "homebrew":
            converted["formulas"] = []
            for formula in _require_array(channel["formulas"], "channels.homebrew.formulas"):
                formula_mapping = _require_mapping(formula, "channels.homebrew.formulas entry")
                if "test_binary" not in formula_mapping:
                    formula_mapping = {**formula_mapping, "test_binary": formula_mapping["binaries"][0]}
                converted["formulas"].append(_toml_scalars(formula_mapping, ("binaries",)))
            converted["assets"] = [
                _toml_scalars(_require_mapping(asset, "channels.homebrew.assets entry"))
                for asset in _require_array(channel["assets"], "channels.homebrew.assets")
            ]
        converted_channels[name] = converted

    converted_crates = []
    for crate_value in _require_array(values["crates"], "crates"):
        crate = _require_mapping(crate_value, "crates entry")
        converted = _toml_scalars(crate)
        converted["has_version"] = "version" in crate
        converted["has_verify_registry_visibility"] = "verify_registry_visibility" in crate
        converted.setdefault("verify_registry_visibility", "false")
        converted_crates.append(converted)

    release_binaries = []
    for binary_value in _require_array(values["release_binaries"], "release_binaries"):
        binary = _require_mapping(binary_value, "release_binaries entry")
        converted = _toml_scalars(binary, ("bundled_paths",))
        converted["has_bundled_paths"] = "bundled_paths" in binary
        release_binaries.append(converted)

    distributions = []
    for distribution_value in _require_array(values["python_distributions"], "python_distributions"):
        distribution = _toml_scalars(
            _require_mapping(distribution_value, "python_distributions entry"), ("wheels",)
        )
        # Both build systems use one template. Empty sentinels keep the other
        # branch defined under strict-undeclared-variable rendering.
        distribution.setdefault("cargo_manifest", "")
        distribution.setdefault("build_system", "")
        distributions.append(distribution)

    template_project = _toml_scalars(project)
    template_project.setdefault("readme_dependency_crate", "")
    template_project.setdefault("renderer_archive_path", "")
    template_project.setdefault("workspace_toml", "")
    template_project.setdefault("rust_toolchain", "")
    template_project.setdefault("sc_lint_source_revision", "")
    prerelease = values.get("prerelease")
    template_prerelease = (
        _toml_scalars(
            {"binaries": [], **_require_mapping(prerelease, "prerelease")},
            ("binaries", "protected_branches", "selector_dir"),
        )
        if prerelease
        else {"tag_prefix": "", "tag_script": "", "install_root": "", "binaries": "[]", "protected_branches": "[]", "selector_dir": "{}", "post_install": "", "verify": ""}
    )

    docli_raw = values.get("docli")
    has_docli = docli_raw is not None
    template_docli = (
        _toml_scalars(_require_mapping(docli_raw, "docli"), ("drift_paths",))
        if has_docli
        else {
            "generate_script": '""',
            "drift_paths": "[]",
            "description": '""',
        }
    )
    preflight_checks = [
        _toml_scalars(_require_mapping(check, "preflight_checks entry"))
        for check in _require_array(values.get("preflight_checks", []), "preflight_checks")
    ]

    return {
        "schema_version": _toml_literal(values["schema_version"]),
        "project": template_project,
        "release_targets": [
            _toml_scalars(_require_mapping(target, "release_targets entry"))
            for target in _require_array(values["release_targets"], "release_targets")
        ],
        "crates": converted_crates,
        "release_binaries": release_binaries,
        "python_packages": [
            _toml_scalars(_require_mapping(package, "python_packages entry"))
            for package in _require_array(values["python_packages"], "python_packages")
        ],
        "python_distributions": distributions,
        "npm_packages": [_toml_scalars(entry) for entry in values.get("npm_packages", [])],
        "channels": converted_channels,
        **{
            f"channel_rehearsal_{name}": "".join(
                f"\n{key} = {_toml_literal(channels[name][key])}"
                for key in ("credential_rehearsal_workflow", "credential_rehearsal_tag_input", "credential_rehearsal_inputs")
                if name in channels and key in channels[name] and not (name == "pypi" and key == "credential_rehearsal_inputs")
            )
            for name in CHANNEL_NAMES
        },
        "prerelease": template_prerelease,
        "has_readme_dependency_crate": "readme_dependency_crate" in project,
        "has_renderer_archive_path": "renderer_archive_path" in project,
        "has_workspace_toml": "workspace_toml" in project,
        "has_rust_toolchain": "rust_toolchain" in project,
        "has_sc_lint_source_revision": "sc_lint_source_revision" in project,
        "has_prerelease": "prerelease" in values,
        "has_archive_verification": "archive_verification" in values,
        "archive_verification": _toml_literal(values.get("archive_verification", [])),
        "has_rc_python_compatibility": "rc_python_compatibility" in values,
        "rc_python_compatibility": _toml_literal(values.get("rc_python_compatibility", {})),
        "has_go_modules": bool(values.get("go_modules")),
        "go_modules": _toml_literal(values.get("go_modules", [])),
        "has_continuity": "publication_continuity" in values,
        "publication_continuity": _toml_literal(values.get("publication_continuity", {})),
        "has_docli": has_docli,
        "docli": template_docli,
        "preflight_checks": preflight_checks,
        **{f"has_channel_{name}": name in channels for name in CHANNEL_NAMES},
    }


def package_files() -> list[Path]:
    """Return consumer assets, excluding source-only sprint history."""
    generated_outputs = {PACKAGE_ROOT / output for output in TEMPLATES.values()}
    files = []
    for path in PACKAGE_ROOT.rglob("*"):
        relative = path.relative_to(PACKAGE_ROOT)
        if relative.parts[:2] == ("docs", "sprints"):
            continue
        if "__pycache__" in relative.parts or path.suffix == ".pyc":
            continue
        if path.is_symlink():
            raise ValueError(f"package contains symlink: {relative}")
        if path.is_file() and path.name != SOURCE_ROOT_MARKER and path not in generated_outputs:
            files.append(path)
    return sorted(files)


def install_inventory(consumer: Path) -> list[tuple[Path, Path]]:
    """Build and validate all copied and rendered destinations before writing."""
    copies = [(source, RENAMED_FILES.get(source.relative_to(PACKAGE_ROOT),
                                         source.relative_to(PACKAGE_ROOT)))
              for source in package_files()]
    destinations = [relative for _, relative in copies] + list(TEMPLATES.values())
    if len(destinations) != len(set(destinations)):
        raise ValueError("duplicate installer destination")
    for relative in destinations:
        if (relative.is_absolute() or not relative.parts or ".." in relative.parts
                or "\\" in str(relative) or PureWindowsPath(str(relative)).drive):
            raise ValueError(f"unsafe installer destination: {relative}")
        current = consumer
        for component in relative.parts:
            current = current / component
            if current.is_symlink():
                raise ValueError(f"symlink in installer destination: {relative}")
    return copies


def print_diff(destination: Path, source: Path, relative: Path) -> None:
    before = destination.read_text(encoding="utf-8").splitlines(keepends=True) if destination.exists() else []
    after = source.read_text(encoding="utf-8").splitlines(keepends=True)
    sys.stdout.writelines(
        difflib.unified_diff(
            before,
            after,
            fromfile=f"consumer/{relative}",
            tofile=f"sc-publish/{relative}",
        )
    )


def render_template(template: Path, values: dict[str, object], output: Path) -> None:
    """Render a package template through the pinned Python binding contract."""
    try:
        import sc_compose
    except ModuleNotFoundError as error:
        raise RuntimeError(
            "sc-compose Python bindings are required to install; run "
            ".github/scripts/bootstrap_sc_compose.py first"
        ) from error

    # Remove the 1.9.0 fallback when SC_COMPOSE_VERSION is 1.10.0 or later.
    def checked(value):
        if isinstance(value, getattr(sc_compose, "ScError", ())):
            raise RuntimeError(value.message)
        return value

    policy = getattr(sc_compose.ComposePolicy, "create", sc_compose.ComposePolicy)
    request = getattr(sc_compose.ComposeRequest, "create", sc_compose.ComposeRequest)
    template_path = template if template.is_absolute() else PACKAGE_ROOT / template
    compose_request: ComposeRequest = checked(request(
        root=PACKAGE_ROOT,
        mode=checked(sc_compose.ComposeMode.file(str(template_path.relative_to(PACKAGE_ROOT)))),
        vars_input=template_values(values),
        policy=checked(policy(strict_undeclared_variables=True)),
    ))
    rendered = checked(sc_compose.compose_file(compose_request)).rendered_text
    tomllib.loads(rendered)
    # The binding omits the final newline that the sc-compose CLI prints.
    output.write_text(rendered if rendered.endswith("\n") else rendered + "\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""workflow:
  1. Create a complete, reviewable JSON manifest contract for this repository.
  2. Confirm artifact names, publish order, targets, package distributions, and channels.
  3. Install: --input install.json REPOSITORY
  4. Verify a repeat install without changing files: --dry-run --input install.json REPOSITORY

All installed package assets are shared verbatim. Only the release manifests and
release/publish-preflight.toml are rendered from the caller-owned complete JSON input.
Exit 0 means clean/success; a dry-run returns 1 when consumer files would change.""",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="show drift without changes; return 1 when installation is needed",
    )
    parser.add_argument(
        "consumer_repository",
        nargs="?",
        type=Path,
        default=Path.cwd(),
        metavar="REPOSITORY",
        help="consumer repository (default: current directory)",
    )
    parser.add_argument(
        "--input",
        type=Path,
        metavar="INSTALL.json",
        help="required complete JSON file declaring the release manifest contract",
    )
    if len(sys.argv) == 1:
        parser.print_help()
        return 0
    args = parser.parse_args()

    consumer = args.consumer_repository.resolve()
    if not consumer.is_dir():
        parser.error(f"consumer repository does not exist: {consumer}")
    if args.input is None:
        parser.error("--input is required for installation")
    try:
        values = load_install_values(args.input)
    except argparse.ArgumentTypeError as error:
        parser.error(str(error))

    try:
        copies = install_inventory(consumer)
    except ValueError as error:
        parser.error(str(error))

    with tempfile.TemporaryDirectory() as temporary_directory:
        rendered_templates = {
            template: Path(temporary_directory) / output.name
            for template, output in TEMPLATES.items()
        }
        try:
            for template, rendered in rendered_templates.items():
                render_template(template, values, rendered)
        except RuntimeError as error:
            parser.error(str(error))

        changed = False
        for source, relative in install_sources(copies, values, Path(temporary_directory)):
            destination = consumer / relative
            if destination.exists() and destination.read_bytes() == source.read_bytes():
                continue
            changed = True
            if args.dry_run:
                print_diff(destination, source, relative)
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
            print(f"copied {relative}")

        for template, output in TEMPLATES.items():
            destination = consumer / output
            rendered = rendered_templates[template]
            if destination.exists() and destination.read_bytes() == rendered.read_bytes():
                continue
            changed = True
            if args.dry_run:
                print_diff(destination, rendered, output)
            else:
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(rendered, destination)
                print(f"rendered {output}")

    if args.dry_run:
        if changed:
            return 1
        print("Publish-kit assets are in sync.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
