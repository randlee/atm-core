#!/usr/bin/env python3
"""Install pinned CI tools and the latest supported sc-compose release."""

from __future__ import annotations

from dataclasses import dataclass
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from typing import Sequence
import urllib.error
import urllib.request
import zipfile


ROOT = Path(__file__).resolve().parent.parent
MANIFEST_PATH = ROOT / "tools" / "bootstrap.toml"
REQUIREMENTS_PATH = ROOT / "tools" / "bootstrap-requirements.txt"
SC_LINT_INSTALL_PATH = ROOT / ".sc-lint" / "install.json"
VENV_PATH = ROOT / ".bootstrap-venv"


class BootstrapError(RuntimeError):
    """The pinned bootstrap contract cannot be satisfied safely."""


class GitHubReleaseMetadataError(BootstrapError):
    """GitHub latest-release metadata could not be read with the available credentials."""


@dataclass(frozen=True)
class BootstrapManifest:
    rust: str
    python: str
    windows_python: str
    just: str
    cargo_tools: tuple[tuple[str, str], ...]
    cargo_allowed_strategies: tuple[tuple[str, tuple[str, ...]], ...]
    cargo_binstall: str
    cargo_binstall_checksums: tuple[tuple[str, str], ...]
    sc_compose_minimum: str
    wyvern: str
    wyvern_checksums: tuple[tuple[str, str], ...]
    python_packages: tuple[tuple[str, str], ...]


def is_sc_lint_requirement(line: str) -> bool:
    """Match normalized sc-lint requirement names in the pinned closure."""
    return re.match(r"(?i)^sc[-_.]lint(?:\s|[<=>!~\[]|$)", line.strip()) is not None


def sc_lint_version(install_path: Path, requirements_path: Path) -> str:
    """Use the kit version as authority and reject drift in the pip closure."""
    version = json.loads(install_path.read_text(encoding="utf-8")).get("minimum_version")
    if not isinstance(version, str) or re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) is None:
        raise BootstrapError(".sc-lint/install.json minimum_version must be an exact release version.")
    pins = [
        line.strip() for line in requirements_path.read_text(encoding="utf-8").splitlines()
        if is_sc_lint_requirement(line)
    ]
    if pins != [f"sc-lint=={version}"]:
        raise BootstrapError(f"bootstrap requirements must contain exactly sc-lint=={version}.")
    return version


def load_manifest(
    path: Path = MANIFEST_PATH,
    *,
    install_path: Path = SC_LINT_INSTALL_PATH,
    requirements_path: Path = REQUIREMENTS_PATH,
) -> BootstrapManifest:
    """Load the exact tool versions from the one checked-in contract."""
    raw = tomllib.loads(path.read_text(encoding="utf-8"))
    toolchain = raw["toolchain"]
    cargo = raw["cargo"]
    cargo_allowed = raw["cargo-allowed-strategies"]
    cargo_binstall = raw["cargo-binstall"]
    sc_compose_minimum = raw["sc-compose"]["minimum_version"]
    wyvern = raw["wyvern"]
    python = raw["python"]
    if "sc-lint" in python:
        raise BootstrapError("sc-lint belongs in .sc-lint/install.json, not bootstrap.toml.")
    python = {**python, "sc-lint": sc_lint_version(install_path, requirements_path)}
    cargo_tools = (
        ("cargo-deny", cargo["cargo-deny"]),
        ("cargo-audit", cargo["cargo-audit"]),
        ("cargo-shear", cargo["cargo-shear"]),
        ("cargo-modules", cargo["cargo-modules"]),
    )
    if set(cargo_allowed) != {name for name, _version in cargo_tools}:
        raise BootstrapError("cargo-allowed-strategies must name every cargo tool exactly once.")
    if any(
        not isinstance(strategies, list)
        or any(strategy != "quick-install" for strategy in strategies)
        for strategies in cargo_allowed.values()
    ):
        raise BootstrapError("cargo-allowed-strategies may contain only quick-install.")
    return BootstrapManifest(
        rust=toolchain["rust"],
        python=toolchain["python"],
        windows_python=toolchain["python-windows"],
        just=toolchain["just"],
        cargo_tools=cargo_tools,
        cargo_allowed_strategies=tuple(
            sorted((name, tuple(strategies)) for name, strategies in cargo_allowed.items())
        ),
        cargo_binstall=cargo_binstall["version"],
        cargo_binstall_checksums=tuple(sorted(cargo_binstall["checksums"].items())),
        sc_compose_minimum=sc_compose_minimum,
        wyvern=wyvern["version"],
        wyvern_checksums=tuple(sorted(wyvern["checksums"].items())),
        python_packages=tuple(sorted(python.items())),
    )


def command_output(command: Sequence[str]) -> str:
    """Run one inspection command and return its combined output."""
    result = subprocess.run(command, capture_output=True, check=False, text=True, cwd=ROOT)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise BootstrapError(f"{' '.join(command)} failed: {detail}")
    return f"{result.stdout}\n{result.stderr}".strip()


def require_version(label: str, actual: str, expected: str) -> None:
    """Reject a prefix, range, or unrelated version rather than guessing."""
    if re.search(rf"(?<![0-9.]){re.escape(expected)}(?![0-9.])", actual) is None:
        raise BootstrapError(f"{label} must be exactly {expected}; found {actual or 'no version output'}.")


def sc_compose_version_matches(actual: str, minimum: str) -> bool:
    """Accept any sc-compose release at or above the configured minimum."""
    observed = re.search(
        r"(?<!\d)(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?(?![0-9A-Za-z.-])",
        actual,
    )
    if observed is None:
        return False
    expected = tuple(int(part) for part in minimum.split("."))
    version = tuple(int(part) for part in observed.groups()[:3])
    if version == expected and observed.group(4) is not None:
        return False
    return version >= expected


def seed_python_version(manifest: BootstrapManifest) -> str:
    """Return the exact interpreter pin for the executing operating system."""
    return manifest.windows_python if sys.platform == "win32" else manifest.python


def homebrew_python_formula(manifest: BootstrapManifest) -> str:
    """Return the Homebrew formula for the manifest's Python major/minor line."""
    major, minor, _patch = manifest.python.split(".")
    return f"python@{major}.{minor}"


def homebrew_seed_commands(manifest: BootstrapManifest, brew: Path) -> tuple[tuple[str, ...], ...]:
    """Return the only mutable local-macOS seed synchronization commands."""
    formula = homebrew_python_formula(manifest)
    return (
        (str(brew), "install", formula, "just"),
        (str(brew), "upgrade", formula, "just"),
    )


def seed_tool_matches(label: str, actual: str, expected: str) -> bool:
    """Return whether a seed tool has the exact manifest version."""
    try:
        require_version(label, actual, expected)
    except BootstrapError:
        return False
    return True


def synchronize_macos_seed_tools(manifest: BootstrapManifest, *, dry_run: bool) -> None:
    """Repair local Homebrew seed drift before enforcing the exact contract.

    GitHub Actions supplies its own pinned seeds and must never mutate a runner's
    package manager. Local macOS development instead uses Homebrew's current
    stable bottle for the manifest-derived major/minor Python formula and just.
    The exact patch still remains an explicit postcondition below.
    """
    if sys.platform != "darwin" or os.environ.get("CI"):
        return

    python_matches = seed_tool_matches("Python", platform.python_version(), manifest.python)
    try:
        just_matches = seed_tool_matches("just", command_output(["just", "--version"]), manifest.just)
    except BootstrapError:
        just_matches = False
    if python_matches and just_matches:
        return

    brew = next((candidate for candidate in (Path("/opt/homebrew/bin/brew"), Path("/usr/local/bin/brew")) if candidate.is_file()), None)
    if brew is None:
        raise BootstrapError(
            "macOS seed tools drifted and Homebrew was not found at /opt/homebrew/bin/brew or /usr/local/bin/brew. "
            "Install Homebrew, then rerun just bootstrap."
        )
    for command in homebrew_seed_commands(manifest, brew):
        run(command, dry_run=dry_run)
    if dry_run:
        return

    formula = homebrew_python_formula(manifest)
    prefix = Path(command_output([str(brew), "--prefix", formula]))
    major, minor, _patch = manifest.python.split(".")
    python = prefix / "bin" / f"python{major}.{minor}"
    require_version("Homebrew Python", command_output([str(python), "--version"]), manifest.python)
    os.execv(str(python), [str(python), str(Path(__file__).resolve()), *sys.argv[1:]])


def verify_seed_tools(manifest: BootstrapManifest) -> None:
    """Verify the minimal tools that must exist before a Just recipe can run."""
    require_version("Python", platform.python_version(), seed_python_version(manifest))
    require_version("Rust", command_output(["rustc", "--version"]), manifest.rust)
    require_version("just", command_output(["just", "--version"]), manifest.just)


SC_COMPOSE_RELEASE_REPOSITORY = "randlee/sc-compose"


def sc_compose_target() -> str:
    """Map the runner to a release target with a published prebuilt asset."""
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "darwin":
        if machine in {"arm64", "aarch64"}:
            return "aarch64-apple-darwin"
        if machine in {"x86_64", "amd64"}:
            return "x86_64-apple-darwin"
    elif system == "linux" and machine in {"x86_64", "amd64"}:
        return "x86_64-unknown-linux-gnu"
    elif system == "windows" and machine in {"x86_64", "amd64"}:
        return "x86_64-pc-windows-msvc"
    raise BootstrapError(f"sc-compose has no prebuilt release asset for {platform.system()} {platform.machine()}.")


def sc_compose_asset_name(version: str, target: str) -> str:
    """Return the exact release asset filename for a target triple."""
    suffix = ".zip" if "windows" in target else ".tar.gz"
    return f"sc-compose_{version}_{target}{suffix}"


def sc_compose_release_url(version: str, asset: str) -> str:
    """Return the GitHub asset URL for a version resolved from the latest release."""
    return f"https://github.com/{SC_COMPOSE_RELEASE_REPOSITORY}/releases/download/v{version}/{asset}"


def sc_compose_install_command(version: str, target: str) -> tuple[str, str]:
    """Describe the prebuilt asset selected from a resolved release tag."""
    asset = sc_compose_asset_name(version, target)
    return (asset, sc_compose_release_url(version, asset))


SC_COMPOSE_LATEST_RELEASE_API = (
    f"https://api.github.com/repos/{SC_COMPOSE_RELEASE_REPOSITORY}/releases/latest"
)


def latest_sc_compose_release(
    manifest: BootstrapManifest,
    target: str,
) -> tuple[str, str, str, str]:
    """Resolve the latest stable GitHub release and its target asset/checksum."""
    try:
        payload = json.loads(
            _download_release(SC_COMPOSE_LATEST_RELEASE_API, label="latest sc-compose release metadata")
        )
    except (json.JSONDecodeError, UnicodeDecodeError) as error:
        raise BootstrapError("latest sc-compose release metadata is invalid JSON.") from error
    if not isinstance(payload, dict):
        raise BootstrapError("latest sc-compose release metadata must be a JSON object.")
    tag = payload.get("tag_name")
    match = re.fullmatch(r"v?(\d+\.\d+\.\d+)", tag) if isinstance(tag, str) else None
    version = match.group(1) if match is not None else None
    if version is None or not sc_compose_version_matches(version, manifest.sc_compose_minimum):
        raise BootstrapError(
            f"latest sc-compose release must be >= {manifest.sc_compose_minimum}; found {tag!r}."
        )
    assets = payload.get("assets")
    if not isinstance(assets, list):
        raise BootstrapError("latest sc-compose release metadata has no assets list.")
    asset_urls = {}
    for entry in assets:
        if not isinstance(entry, dict):
            continue
        name = entry.get("name")
        url = entry.get("browser_download_url")
        if isinstance(name, str) and isinstance(url, str):
            asset_urls[name] = url
    asset, _url = sc_compose_install_command(version, target)
    asset_url = asset_urls.get(asset)
    checksums_url = asset_urls.get("checksums.txt")
    if not isinstance(asset_url, str) or not isinstance(checksums_url, str):
        raise BootstrapError(f"latest sc-compose release is missing {asset} or checksums.txt.")
    return version, asset, asset_url, checksums_url


def release_asset_checksum(checksums: bytes, asset: str) -> str:
    """Read the latest release's SHA256 entry for one exact asset name."""
    for line in checksums.decode("utf-8", errors="strict").splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[-1].lstrip("*") == asset:
            if re.fullmatch(r"[0-9a-fA-F]{64}", parts[0]) is not None:
                return parts[0].lower()
            raise BootstrapError(f"checksums.txt has an invalid SHA256 for {asset}.")
    raise BootstrapError(f"checksums.txt has no SHA256 entry for {asset}.")


def cargo_binstall_command(
    name: str,
    version: str,
    *,
    force: bool,
    allowed_strategies: Sequence[str] = (),
) -> list[str]:
    """Return a non-compiling cargo-binstall command for one registry tool.

    Disable Binstall's compile strategy so an unavailable artifact cannot
    silently rebuild from source.  The quick-install strategy is disabled for
    tools with first-party release assets; cargo-modules explicitly enables it
    because its upstream project publishes tags but no GitHub releases.
    """
    disabled_strategies = "compile" if "quick-install" in allowed_strategies else "quick-install,compile"
    command = [
        str(cargo_bin_path("cargo-binstall")),
        "--no-confirm",
        "--disable-telemetry",
        "--disable-strategies",
        disabled_strategies,
    ]
    if force:
        command.append("--force")
    return [*command, f"{name}@{version}"]


def venv_python_path() -> Path:
    """Return the repository-local Python executable for the exact bootstrap venv."""
    return VENV_PATH / ("Scripts/python.exe" if sys.platform == "win32" else "bin/python")


def ensure_bootstrap_venv(manifest: BootstrapManifest, *, dry_run: bool) -> Path:
    """Create or repair the isolated Python environment without mutating the OS Python."""
    python = venv_python_path()
    expected_python = seed_python_version(manifest)
    if python.is_file():
        try:
            require_version("bootstrap venv Python", command_output([str(python), "--version"]), expected_python)
            return python
        except BootstrapError:
            pass
    run([sys.executable, "-m", "venv", "--clear", str(VENV_PATH)], dry_run=dry_run)
    if not dry_run:
        require_version("bootstrap venv Python", command_output([str(python), "--version"]), expected_python)
    return python


def pip_install_command(python: Path, *, skip_sc_lint: bool = False) -> list[str]:
    """Install the pinned Python closure, optionally leaving a matching sc-lint in place."""
    command = [
        str(python),
        "-m",
        "pip",
        "install",
        "--disable-pip-version-check",
        "--no-deps",
    ]
    if not skip_sc_lint:
        return [*command, "--requirement", str(REQUIREMENTS_PATH)]
    requirements = [
        line.strip()
        for line in REQUIREMENTS_PATH.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    return [
        *command,
        *(
            requirement
            for requirement in requirements
            if not is_sc_lint_requirement(requirement)
        ),
    ]


def sc_compose_wheel_install_command(python: Path, version: str) -> list[str]:
    """Upgrade the Python binding to the latest release above the floor."""
    return [
        str(python),
        "-m",
        "pip",
        "install",
        "--upgrade",
        "--disable-pip-version-check",
        "--no-deps",
        f"sc-compose>={version}",
    ]


def cargo_bin_path(name: str) -> Path:
    """Locate the binary installed by Cargo without trusting PATH precedence."""
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    suffix = ".exe" if sys.platform == "win32" else ""
    return cargo_home / "bin" / f"{name}{suffix}"


def _github_api_token() -> str | None:
    """Return the GitHub Actions token, preferring GITHUB_TOKEN over GH_TOKEN."""
    return os.environ.get("GITHUB_TOKEN", "").strip() or os.environ.get("GH_TOKEN", "").strip() or None


def _download_release(url: str, *, label: str = "release asset", opener=None) -> bytes:
    """Download one release resource without invoking a shell or package manager."""
    token = _github_api_token() if url == SC_COMPOSE_LATEST_RELEASE_API else None
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    request = urllib.request.Request(url, headers=headers)
    try:
        with (opener or urllib.request.urlopen)(request, timeout=120) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        error.close()
        if url == SC_COMPOSE_LATEST_RELEASE_API and error.code == 403:
            if token:
                message = (
                    "GitHub latest-release metadata returned HTTP 403 despite GITHUB_TOKEN or GH_TOKEN; "
                    "check the token's rate limit and public-repository read access."
                )
            else:
                message = (
                    "GitHub latest-release metadata returned HTTP 403; set GITHUB_TOKEN or GH_TOKEN "
                    "with public-repository read access to avoid the unauthenticated rate limit."
                )
            raise GitHubReleaseMetadataError(message) from error
        raise BootstrapError(f"unable to download {label} {url}: {error}") from error
    except (OSError, urllib.error.URLError) as error:
        raise BootstrapError(f"unable to download {label} {url}: {error}") from error


CARGO_BINSTALL_RELEASE_REPOSITORY = "cargo-bins/cargo-binstall"


def cargo_binstall_asset_name(version: str, target: str) -> str:
    """Return the exact cargo-binstall release asset for one target."""
    suffix = ".tgz" if target == "x86_64-unknown-linux-gnu" else ".zip"
    return f"cargo-binstall-{target}{suffix}"


def cargo_binstall_release_url(version: str, asset: str) -> str:
    """Return the immutable GitHub URL for one pinned cargo-binstall asset."""
    return f"https://github.com/{CARGO_BINSTALL_RELEASE_REPOSITORY}/releases/download/v{version}/{asset}"


def cargo_binstall_install_command(version: str, target: str) -> tuple[str, str]:
    """Describe the pinned cargo-binstall release install for dry-run/tests."""
    asset = cargo_binstall_asset_name(version, target)
    return asset, cargo_binstall_release_url(version, asset)


def _cargo_binstall_release_checksum(manifest: BootstrapManifest, target: str) -> str:
    checksums = dict(manifest.cargo_binstall_checksums)
    try:
        return checksums[target]
    except KeyError as error:
        raise BootstrapError(f"cargo-binstall manifest has no checksum for release target {target}.") from error


def _extract_cargo_binstall(archive: bytes, asset: str, destination: Path) -> None:
    """Extract cargo-binstall from a verified ZIP or tgz release archive."""
    executable_name = "cargo-binstall.exe" if asset.endswith(".zip") and "windows" in asset else "cargo-binstall"
    with tempfile.TemporaryDirectory(prefix="atm-cargo-binstall-") as temp_dir:
        archive_path = Path(temp_dir) / asset
        archive_path.write_bytes(archive)
        if asset.endswith(".zip"):
            with zipfile.ZipFile(archive_path) as package:
                members = {_safe_member_name(name): name for name in package.namelist()}
                member = next(
                    (original for safe, original in members.items() if Path(safe).name == executable_name),
                    None,
                )
                if member is None:
                    raise BootstrapError(f"verified cargo-binstall archive does not contain {executable_name}.")
                binary = package.read(member)
        else:
            with tarfile.open(archive_path, mode="r:gz") as package:
                member = next(
                    (item for item in package.getmembers() if Path(_safe_member_name(item.name)).name == executable_name),
                    None,
                )
                if member is None or not member.isfile():
                    raise BootstrapError(f"verified cargo-binstall archive does not contain {executable_name}.")
                extracted = package.extractfile(member)
                if extracted is None:
                    raise BootstrapError("verified cargo-binstall executable could not be read from the archive.")
                binary = extracted.read()
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f".{destination.name}.tmp-{os.getpid()}")
    temporary.write_bytes(binary)
    if sys.platform != "win32":
        temporary.chmod(0o755)
    os.replace(temporary, destination)


def install_cargo_binstall_release(manifest: BootstrapManifest, *, dry_run: bool) -> None:
    """Install pinned cargo-binstall from its verified release archive."""
    target = sc_compose_target()
    asset, url = cargo_binstall_install_command(manifest.cargo_binstall, target)
    expected = _cargo_binstall_release_checksum(manifest, target)
    destination = cargo_bin_path("cargo-binstall")
    print(f"+ download {url} -> {destination}")
    if dry_run:
        return
    archive = _download_release(url, label="cargo-binstall release asset")
    actual = hashlib.sha256(archive).hexdigest()
    if actual != expected:
        raise BootstrapError(
            f"cargo-binstall release checksum mismatch for {asset}: expected {expected}, found {actual}."
        )
    print(
        "warning: upstream ships minisign signatures, not checksums.txt; "
        "verified cargo-binstall against pinned SHA256 only",
        file=sys.stderr,
    )
    _extract_cargo_binstall(archive, asset, destination)


def cargo_binstall_matches(manifest: BootstrapManifest) -> bool:
    """Prove the installed cargo-binstall reports the exact pinned version."""
    try:
        require_version(
            "cargo-binstall",
            command_output([str(cargo_bin_path("cargo-binstall")), "-V"]),
            manifest.cargo_binstall,
        )
    except (BootstrapError, OSError):
        return False
    return True


def _safe_member_name(name: str) -> str:
    path = Path(name)
    if path.is_absolute() or ".." in path.parts:
        raise BootstrapError(f"sc-compose release archive contains unsafe path {name!r}.")
    return path.as_posix()


def _extract_sc_compose(archive: bytes, asset: str, destination: Path) -> None:
    """Extract only the expected executable from a verified release archive."""
    executable_name = "sc-compose.exe" if asset.endswith(".zip") else "sc-compose"
    with tempfile.TemporaryDirectory(prefix="atm-sc-compose-") as temp_dir:
        archive_path = Path(temp_dir) / asset
        archive_path.write_bytes(archive)
        if asset.endswith(".zip"):
            with zipfile.ZipFile(archive_path) as package:
                members = { _safe_member_name(name): name for name in package.namelist() }
                member = next((original for safe, original in members.items() if Path(safe).name == executable_name), None)
                if member is None:
                    raise BootstrapError(f"verified sc-compose archive does not contain {executable_name}.")
                binary = package.read(member)
        else:
            with tarfile.open(archive_path, mode="r:gz") as package:
                member = next(
                    (item for item in package.getmembers() if Path(_safe_member_name(item.name)).name == executable_name),
                    None,
                )
                if member is None or not member.isfile():
                    raise BootstrapError(f"verified sc-compose archive does not contain {executable_name}.")
                extracted = package.extractfile(member)
                if extracted is None:
                    raise BootstrapError("verified sc-compose executable could not be read from the archive.")
                binary = extracted.read()
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f".{destination.name}.tmp-{os.getpid()}")
    temporary.write_bytes(binary)
    if sys.platform != "win32":
        temporary.chmod(0o755)
    os.replace(temporary, destination)


def install_sc_compose_release(manifest: BootstrapManifest, *, dry_run: bool) -> None:
    """Install the latest GitHub release asset above the configured floor."""
    target = sc_compose_target()
    destination = cargo_bin_path("sc-compose")
    if dry_run:
        print(
            f"+ resolve latest release from {SC_COMPOSE_LATEST_RELEASE_API} "
            f"(minimum >= {manifest.sc_compose_minimum}) and install its {target} asset -> {destination}"
        )
        return
    version, asset, url, checksums_url = latest_sc_compose_release(manifest, target)
    print(f"+ download latest sc-compose {version} asset {url} -> {destination}")
    archive = _download_release(url, label="sc-compose release asset")
    checksums = _download_release(checksums_url, label="latest sc-compose checksums")
    expected = release_asset_checksum(checksums, asset)
    actual = hashlib.sha256(archive).hexdigest()
    if actual != expected:
        raise BootstrapError(
            f"latest sc-compose release checksum mismatch for {asset}: expected {expected}, found {actual}."
        )
    _extract_sc_compose(archive, asset, destination)


def binstall_receipts() -> list[dict[str, object]]:
    """Load Binstall's concatenated JSON installation receipt records."""
    path = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "binstall" / "crates-v1.json"
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return []
    decoder = json.JSONDecoder()
    records: list[dict[str, object]] = []
    offset = 0
    while offset < len(text):
        while offset < len(text) and text[offset].isspace():
            offset += 1
        if offset == len(text):
            break
        try:
            record, offset = decoder.raw_decode(text, offset)
        except json.JSONDecodeError:
            return []
        if isinstance(record, dict):
            records.append(record)
    return records


def _version_text(value: object) -> str:
    """Normalize Binstall's string or structured SemVer receipt value."""
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        base = ".".join(str(value.get(part, 0)) for part in ("major", "minor", "patch"))
        pre = value.get("pre")
        if isinstance(pre, str) and pre:
            base += f"-{pre}"
        return base
    return ""


def binstall_tool_matches(name: str, version: str) -> bool:
    """Prove a prebuilt tool came from Binstall at the exact requested version."""
    for record in binstall_receipts():
        # `crates-v1.json` serializes `CrateInfo` with flattened fields; accept
        # the nested shape too so older locally retained receipts remain usable.
        nested = record.get("crate_info")
        info = nested if isinstance(nested, dict) else record
        # cargo-shear's upstream prebuilt reports "Version: dev", so the
        # Binstall receipt is the version authority for that executable.
        if info.get("name") == name and _version_text(info.get("current_version")) == version:
            return True
    return False


def sc_compose_matches(manifest: BootstrapManifest) -> bool:
    """Prove the installed release binary meets the configured minimum."""
    try:
        return sc_compose_version_matches(
            command_output([str(cargo_bin_path("sc-compose")), "--version"]),
            manifest.sc_compose_minimum,
        )
    except (BootstrapError, OSError):
        return False


def sc_compose_wheel_matches(manifest: BootstrapManifest, python: Path) -> bool:
    """Prove the isolated Python wheel meets the configured minimum."""
    try:
        return sc_compose_version_matches(
            python_package_version(python, "sc-compose"), manifest.sc_compose_minimum
        )
    except BootstrapError:
        return False


WYVERN_RELEASE_REPOSITORY = "randlee/wyvern"


def wyvern_asset_name(target: str, version: str) -> str:
    """Return the exact prebuilt Wyvern asset for one pinned target/version."""
    # v0.5.0 used platform aliases; v0.6.0 and later publish target-triple
    # names, which must be selected explicitly so a pin never downloads a
    # guessed or source-build fallback.
    if version != "0.5.0":
        return f"wyvern_{version}_{target}{'.zip' if 'windows' in target else '.tar.gz'}"
    if target == "aarch64-apple-darwin":
        return "wyvern-macos-aarch64.tar.gz"
    if target == "x86_64-apple-darwin":
        return "wyvern-macos-x86_64.tar.gz"
    if target == "x86_64-pc-windows-msvc":
        return "wyvern-windows.zip"
    if target == "x86_64-unknown-linux-gnu":
        return "wyvern-linux.tar.gz"
    raise BootstrapError(f"Wyvern has no prebuilt release asset for target {target}.")


def wyvern_release_url(version: str, asset: str) -> str:
    """Return the immutable GitHub URL for one pinned Wyvern asset."""
    return f"https://github.com/{WYVERN_RELEASE_REPOSITORY}/releases/download/v{version}/{asset}"


def wyvern_install_command(version: str, target: str) -> tuple[str, str]:
    """Describe the pinned Wyvern release install for dry-run/tests."""
    asset = wyvern_asset_name(target, version)
    return asset, wyvern_release_url(version, asset)


def _wyvern_release_checksum(manifest: BootstrapManifest, target: str) -> str:
    """Return the manifest checksum for one pinned Wyvern release asset."""
    asset = wyvern_asset_name(target, manifest.wyvern)
    checksums = dict(manifest.wyvern_checksums)
    try:
        return checksums[asset]
    except KeyError as error:
        raise BootstrapError(f"Wyvern manifest has no checksum for release asset {asset}.") from error


def _extract_wyvern(archive: bytes, asset: str, destination: Path) -> None:
    """Extract only the Wyvern CLI from a verified release archive."""
    executable_name = "wyvern.exe" if asset.endswith(".zip") else "wyvern"
    with tempfile.TemporaryDirectory(prefix="atm-wyvern-") as temp_dir:
        archive_path = Path(temp_dir) / asset
        archive_path.write_bytes(archive)
        if asset.endswith(".zip"):
            with zipfile.ZipFile(archive_path) as package:
                members = {_safe_member_name(name): name for name in package.namelist()}
                member = next(
                    (original for safe, original in members.items() if Path(safe).name == executable_name),
                    None,
                )
                if member is None:
                    raise BootstrapError(f"verified Wyvern archive does not contain {executable_name}.")
                binary = package.read(member)
        else:
            with tarfile.open(archive_path, mode="r:gz") as package:
                member = next(
                    (item for item in package.getmembers() if Path(_safe_member_name(item.name)).name == executable_name),
                    None,
                )
                if member is None or not member.isfile():
                    raise BootstrapError(f"verified Wyvern archive does not contain {executable_name}.")
                extracted = package.extractfile(member)
                if extracted is None:
                    raise BootstrapError("verified Wyvern executable could not be read from the archive.")
                binary = extracted.read()
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f".{destination.name}.tmp-{os.getpid()}")
    temporary.write_bytes(binary)
    if sys.platform != "win32":
        temporary.chmod(0o755)
    os.replace(temporary, destination)


def install_wyvern_release(manifest: BootstrapManifest, *, dry_run: bool) -> None:
    """Install the pinned Wyvern CLI release without compiling or guessing."""
    target = sc_compose_target()
    asset, url = wyvern_install_command(manifest.wyvern, target)
    expected = _wyvern_release_checksum(manifest, target)
    destination = cargo_bin_path("wyvern")
    print(f"+ download {url} -> {destination}")
    if dry_run:
        return
    archive = _download_release(url, label="Wyvern release asset")
    actual = hashlib.sha256(archive).hexdigest()
    if actual != expected:
        raise BootstrapError(
            f"Wyvern release checksum mismatch for {asset}: expected {expected}, found {actual}."
        )
    checksums_url = wyvern_release_url(manifest.wyvern, "checksums.txt")
    try:
        checksums = _download_release(checksums_url, label="Wyvern checksums").decode(
            "utf-8", errors="strict"
        )
    except BootstrapError:
        print(
            "warning: upstream checksums.txt missing; verified against pinned SHA256 only",
            file=sys.stderr,
        )
    else:
        listed = next(
            (
                parts[0]
                for line in checksums.splitlines()
                if (parts := line.split()) and len(parts) >= 2 and parts[-1] == asset
            ),
            None,
        )
        if listed != expected:
            raise BootstrapError(f"checksums.txt does not confirm the pinned Wyvern checksum for {asset}.")
    _extract_wyvern(archive, asset, destination)


def wyvern_matches(manifest: BootstrapManifest) -> bool:
    """Prove the installed Wyvern binary reports the exact pinned version."""
    try:
        require_version("Wyvern", command_output([str(cargo_bin_path("wyvern")), "--version"]), manifest.wyvern)
    except (BootstrapError, OSError):
        return False
    return True


def run(command: Sequence[str], *, dry_run: bool) -> None:
    """Execute one deterministic installation step or render it for review."""
    print("+", " ".join(command))
    if dry_run:
        return
    result = subprocess.run(command, check=False, cwd=ROOT)
    if result.returncode != 0:
        raise BootstrapError(f"bootstrap install command failed with exit {result.returncode}: {' '.join(command)}")


def python_package_version(python: Path, package: str) -> str:
    """Read one distribution version from the isolated bootstrap environment."""
    program = f"from importlib.metadata import version; print(version({package!r}))"
    return command_output([str(python), "-c", program]).strip()


def sc_lint_matches(python: Path, expected: str) -> bool:
    """Leave a matching cached sc-lint installation untouched."""
    try:
        return python_package_version(python, "sc-lint") == expected
    except (BootstrapError, OSError):
        return False


def verify_installed_tools(manifest: BootstrapManifest, python: Path) -> None:
    """Prove installed tools meet their manifest compatibility contracts."""
    if not cargo_binstall_matches(manifest):
        raise BootstrapError(f"cargo-binstall is not the exact pinned prebuilt release {manifest.cargo_binstall}.")
    for name, version in manifest.cargo_tools:
        if not binstall_tool_matches(name, version):
            raise BootstrapError(f"{name} is not the exact pinned prebuilt version {version}.")
    sc_compose = cargo_bin_path("sc-compose")
    command_output([str(sc_compose), "--version"])
    if not sc_compose_matches(manifest):
        raise BootstrapError(f"sc-compose must be >= {manifest.sc_compose_minimum}.")
    wyvern = cargo_bin_path("wyvern")
    command_output([str(wyvern), "--version"])
    if not wyvern_matches(manifest):
        raise BootstrapError(f"Wyvern is not the exact pinned prebuilt release version {manifest.wyvern}.")
    if not sc_compose_wheel_matches(manifest, python):
        raise BootstrapError(f"Python package sc-compose must be >= {manifest.sc_compose_minimum}.")
    for package, version in manifest.python_packages:
        try:
            actual = python_package_version(python, package)
        except BootstrapError as error:
            raise BootstrapError(f"Python package {package} is not installed.") from error
        if actual != version:
            raise BootstrapError(f"Python package {package} must be exactly {version}; found {actual}.")


def bootstrap(manifest: BootstrapManifest, *, dry_run: bool) -> None:
    """Install the complete contract, then verify it rather than trusting installs."""
    synchronize_macos_seed_tools(manifest, dry_run=dry_run)
    if not dry_run:
        verify_seed_tools(manifest)
    python = ensure_bootstrap_venv(manifest, dry_run=dry_run)
    if not cargo_binstall_matches(manifest):
        install_cargo_binstall_release(manifest, dry_run=dry_run)
    allowed_strategies = dict(manifest.cargo_allowed_strategies)
    for name, version in manifest.cargo_tools:
        if binstall_tool_matches(name, version):
            continue
        run(
            cargo_binstall_command(
                name,
                version,
                force=True,
                allowed_strategies=allowed_strategies[name],
            ),
            dry_run=dry_run,
        )
    install_sc_compose_release(manifest, dry_run=dry_run)
    if not wyvern_matches(manifest):
        install_wyvern_release(manifest, dry_run=dry_run)
    sc_lint_version = dict(manifest.python_packages)["sc-lint"]
    skip_sc_lint = not dry_run and sc_lint_matches(python, sc_lint_version)
    run(pip_install_command(python, skip_sc_lint=skip_sc_lint), dry_run=dry_run)
    run(sc_compose_wheel_install_command(python, manifest.sc_compose_minimum), dry_run=dry_run)
    if not dry_run:
        verify_installed_tools(manifest, python)


def main(argv: Sequence[str]) -> int:
    """Run a real bootstrap or a reviewable command-only dry run."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="Print exact install commands without changing state.")
    args = parser.parse_args(argv[1:])
    try:
        bootstrap(load_manifest(), dry_run=args.dry_run)
    except (BootstrapError, KeyError, OSError, tomllib.TOMLDecodeError) as error:
        print(f"bootstrap refused: {error}", file=sys.stderr)
        return 1
    print("bootstrap complete: pinned tool versions and sc-compose minimum verified.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
