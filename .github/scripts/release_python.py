"""Explicit Python wheel build targets and artifact platform validation."""
from __future__ import annotations

import argparse
import json
from itertools import permutations
from pathlib import Path
import re
import tomllib

WINDOWS_PLATFORMS = {"x86_64-pc-windows-msvc": "win_amd64", "aarch64-pc-windows-msvc": "win_arm64"}


def wheel_targets(distribution, *, continuity=False):
    wheels = distribution["wheels"]
    if not isinstance(wheels, list):
        raise ValueError("wheels must be an array")
    result = []
    for wheel in wheels:
        item = {"target": "", "platform": "", "manylinux": "off", "deployment_target": ""}
        if isinstance(wheel, str):
            if not re.fullmatch(r"(?:ubuntu|macos|windows)-[A-Za-z0-9.-]+", wheel):
                raise ValueError("legacy wheels must name GitHub runner labels, not wheel tags")
            item.update(id=wheel, os=wheel)
        elif isinstance(wheel, dict):
            for field in ("id", "os", "target", "platform"):
                if not isinstance(wheel.get(field), str) or not re.fullmatch(r"[A-Za-z0-9_.-]+", wheel[field]):
                    raise ValueError(f"wheel {field} must be a nonempty safe identifier")
            item.update(wheel)
            if not re.fullmatch(r"(?:ubuntu|macos|windows)-[A-Za-z0-9.-]+", item["os"]):
                raise ValueError("wheel os must name a GitHub runner")
            if item.get("container_policy") and "-linux-" not in item["target"]:
                raise ValueError("container policy requires a Linux target")
            if item["target"].endswith("linux-gnu"):
                manylinux = item.get("manylinux")
                if continuity:
                    if not isinstance(manylinux, str) or not re.fullmatch(r"2_[0-9]+", manylinux):
                        raise ValueError("explicit Linux wheels require a manylinux=2_N policy")
                    arch = item["target"].split("-", 1)[0]
                    base = f"manylinux_{manylinux}_{arch}"
                    allowed = {base, base + f".manylinux2014_{arch}"} if manylinux == "2_17" else {base}
                    if not item["os"].startswith("ubuntu-") or item["platform"] not in allowed:
                        raise ValueError("Linux wheel runner/target/platform mismatch")
                else:
                    if manylinux not in {"2_17", "2_28"}:
                        raise ValueError("explicit Linux wheels require manylinux=2_28 or 2_17")
                    arch = item["target"].split("-", 1)[0]
                    expected = f"manylinux_{manylinux}_{arch}"
                    if manylinux == "2_17":
                        expected += f".manylinux2014_{arch}"
                    if not item["os"].startswith("ubuntu-") or item["platform"] != expected:
                        raise ValueError("Linux wheel runner/target/platform mismatch")
                if item.get("container_policy"):
                    if manylinux != "2_17" or item["container_policy"] != "2014":
                        raise ValueError("container policy must match manylinux=2_17")
                    item["container"] = "quay.io/pypa/manylinux2014_aarch64:latest" if arch == "aarch64" else ""
            elif item["target"] == "x86_64-unknown-linux-musl":
                if (not item["os"].startswith("ubuntu-") or item["platform"] != "musllinux_1_2_x86_64"
                        or item.get("manylinux") != "musllinux_1_2"
                        or item.get("container_policy") != "musllinux_1_2"):
                    raise ValueError("musllinux wheel runner/target/platform mismatch")
                item["container"] = ""
            elif item["target"].endswith("apple-darwin"):
                deployment = item.get("deployment_target")
                arch = "arm64" if item["target"].startswith("aarch64-") else "x86_64"
                if not isinstance(deployment, str) or not re.fullmatch(r"[0-9]+\.[0-9]+", deployment):
                    raise ValueError("macOS wheels require deployment_target")
                if not item["os"].startswith("macos-") or item["platform"] != f"macosx_{deployment.replace('.', '_')}_{arch}":
                    raise ValueError("macOS wheel runner/target/platform mismatch")
            elif item["target"] in WINDOWS_PLATFORMS:
                if not item["os"].startswith("windows-") or item["platform"] != WINDOWS_PLATFORMS[item["target"]]:
                    raise ValueError("Windows wheel runner/target/platform mismatch")
            else:
                raise ValueError("unsupported explicit wheel target")
            if distribution.get("build_system") == "setuptools":
                raise ValueError("explicit platform wheels currently require maturin")
        else:
            raise ValueError("wheels entries must be runner strings or target objects")
        result.append(item)
    if len({item["id"] for item in result}) != len(result):
        raise ValueError("wheel target ids must be unique")
    platforms = [item["platform"] for item in result if item["platform"]]
    if len(platforms) != len(set(platforms)):
        raise ValueError("wheel platforms must be unique")
    return result


def matrix_entry(distribution):
    return {key: distribution[key] or "" for key in ("artifact", "name", "source", "pyproject", "cargo_manifest", "build_system")}


def cmd_python_wheel_matrix(args):
    from release_manifest import load_manifest, _python_distribution_entries
    manifest = load_manifest(Path(args.manifest))
    include = [{**matrix_entry(distribution), "container_policy": "", "container": "", **(wheel if wheel["target"] else {"os": wheel["os"]})} for distribution in _python_distribution_entries(manifest) for wheel in wheel_targets(distribution, continuity="publication_continuity" in manifest)]
    print(json.dumps({"include": include}, separators=(",", ":")))
    return 0


def platform_pattern(platform):
    """Match a declared platform in any order: compressed wheel tags are a set."""
    return "(" + "|".join(re.escape(".".join(tags)) for tags in permutations(platform.split("."))) + ")"


def platform_matches(platform, path, *, continuity=False):
    declared, built = set(platform.split(".")), set(path.stem.rsplit("-", 1)[-1].split("."))
    return built == declared if continuity else declared <= built


def explicit_asset_patterns(manifest):
    for distribution in manifest.get("python_distributions", []):
        targets = [item for item in wheel_targets(distribution, continuity="publication_continuity" in manifest) if item["platform"]]
        if not targets:
            continue
        name = re.escape(distribution["name"].replace("-", "_"))
        for item in targets:
            yield "^" + name + r"-.*-" + platform_pattern(item["platform"]) + r"\.whl$"
        if distribution["sdist"]:
            yield "^" + re.escape(distribution["name"]).replace(r"\-", "[-_]") + r"-.*\.tar\.gz$"


def verify_platforms(distribution, paths, *, continuity=False):
    expected = {item["platform"] for item in wheel_targets(distribution, continuity=continuity) if item["platform"]}
    if not expected:
        return
    found = set()
    for path in paths:
        matched = {platform for platform in expected if platform_matches(platform, path, continuity=continuity)}
        if len(matched) != 1 or found & matched:
            raise ValueError("Python wheel platforms do not match declared unique targets")
        found |= matched
    if found != expected:
        raise ValueError("Python wheel platform missing from release assets")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--asset-dir", type=Path, required=True)
    parser.add_argument("--platform", required=True)
    parser.add_argument("--manifest", help="manifest selecting declaration-only continuity policy")
    args = parser.parse_args()
    continuity = bool(args.manifest and "publication_continuity" in tomllib.loads(Path(args.manifest).read_text()))
    paths = list(args.asset_dir.glob("*.whl"))
    if len(paths) != 1 or not platform_matches(args.platform, paths[0], continuity=continuity):
        raise SystemExit("built wheel does not match declared platform")


if __name__ == "__main__":
    main()
