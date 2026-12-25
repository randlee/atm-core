#!/usr/bin/env python3
"""Compare the manifest publish list with the packages in the repository.

Nothing in the kit runs this: a repository declares it in ``preflight_checks``.
"""

from __future__ import annotations

import argparse
import json
import subprocess
from pathlib import Path

from release_manifest import load_manifest

try:
    import tomllib
except ImportError:
    import tomli as tomllib  # type: ignore[no-redef]

# PyPI refuses uploads carrying this classifier: the Python `publish = false`.
PRIVATE_CLASSIFIER = "Private :: Do Not Upload"


def cargo_packages(cargo_toml: Path) -> dict[Path, dict]:
    """Return Cargo package metadata keyed by resolved manifest path."""
    output = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps",
         "--manifest-path", str(cargo_toml)],
        check=True, capture_output=True, text=True,
    ).stdout
    return {
        Path(package["manifest_path"]).resolve(): package
        for package in json.loads(output)["packages"]
    }


def crate_differences(manifest: dict, workspace_toml: Path) -> list[str]:
    root = workspace_toml.resolve().parent
    workspace = cargo_packages(workspace_toml) if workspace_toml.is_file() else {}
    planned = {
        (root / crate["cargo_toml"]).resolve(): crate["package"]
        for crate in manifest["crates"]
        if crate.get("publish", True)
    }
    packages = dict(workspace)
    for path in planned:
        if path not in packages and path.is_file():  # a crate outside the workspace
            packages.update({path: cargo_packages(path)[path]})
    # `publish` is null when unrestricted and [] for `publish = false`.
    publishable = {
        path: package["name"] for path, package in packages.items() if package["publish"] != []
    }
    differences = [
        f"publishable crate missing from the publish list: {publishable[path]}"
        for path in sorted(publishable.keys() - planned.keys())
    ] + [
        f"crate in the publish list is not publishable: {planned[path]}"
        for path in sorted(planned.keys() - publishable.keys())
    ]
    for path in sorted(planned.keys() & publishable.keys()):
        package = packages[path]
        # Registry dependencies have their own publication lifecycle. Local
        # non-dev dependencies must be publishable and in this release plan,
        # including optional/target-specific edges and renamed dependencies.
        dependencies = {
            (Path(dependency["path"]) / "Cargo.toml").resolve(): dependency["name"]
            for dependency in package.get("dependencies", [])
            if dependency.get("path") and dependency.get("kind") != "dev"
        }
        for target, name in sorted(dependencies.items()):
            edge = f"{package['name']} -> {name}"
            if target in packages and packages[target]["publish"] == []:
                differences.append(f"dependency is not publishable: {edge}")
            if target not in planned:
                differences.append(f"dependency missing from the publish list: {edge}")
    return differences


def python_differences(manifest: dict, root: Path) -> list[str]:
    tracked = subprocess.run(
        ["git", "ls-files", "-z", "--", "pyproject.toml", "*/pyproject.toml"],
        cwd=root, check=True, capture_output=True, text=True,
    ).stdout
    listed = {(root / entry["manifest"]).resolve() for entry in manifest["python_packages"]}
    differences = []
    for name in sorted(filter(None, tracked.split("\0"))):
        data = tomllib.loads((root / name).read_text(encoding="utf-8"))
        project = data.get("project", {})
        if (
            data.get("build-system", {}).get("build-backend") == "maturin"
            and PRIVATE_CLASSIFIER not in project.get("classifiers", [])
            and (root / name).resolve() not in listed
        ):
            differences.append(
                f"maturin project missing from the publish list: {project.get('name', name)} ({name})"
            )
    return differences


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--workspace-toml", default="Cargo.toml")
    args = parser.parse_args()
    manifest = load_manifest(Path(args.manifest))
    workspace_toml = Path(args.workspace_toml)
    differences = crate_differences(manifest, workspace_toml)
    differences += python_differences(manifest, workspace_toml.resolve().parent)
    if differences:
        raise SystemExit("publish list differs from the repository:\n  - " + "\n  - ".join(differences))
    print("ok: the publish list matches the publishable crates and maturin projects")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
