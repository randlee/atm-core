#!/usr/bin/env python3
"""Require committed test evidence that still covers the release commit.

Nothing in the kit runs this: a repository declares it in ``preflight_checks``.

Reports live at ``<reports>/<YYYYMMDDTHHMMSSZ>[-v<version>]-<sha>/`` with
``results.json``, ``report.html`` and one or more ``*.xhtml`` panels anywhere
in the folder. The newest report must be PASS with at least one passed test,
its commit an ancestor of ``--ref``, and no ``--inputs`` path (outside
``--reports``) may have changed between the two, so a publish-only fix
(release config, workflows, docs) reuses the evidence. Everything is read from
git at ``--ref``, not from the working tree.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys

FOLDER = re.compile(
    r"(?P<stamp>\d{8}T\d{6}Z)(?:-v(?P<version>\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?))?-(?P<sha>[0-9a-f]{7,64})"
)
COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
OUTCOMES = ("passed", "failed", "error", "skipped")


def git(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["git", *args], capture_output=True, text=True, check=check)


def results_problem(data: object, folder: str) -> str | None:
    """Return why the results are not a pass with at least one passed test, or None."""
    if not isinstance(data, dict):
        return f"results.json is not an object in {folder}"
    if data.get("status") != "PASS":
        return f"status {data.get('status')} in {folder}"
    counts, tests = data.get("counts"), data.get("tests")
    if counts is None and tests is None:
        return f"results.json has neither counts nor tests in {folder}: no test is shown to have run"
    if counts is not None:
        if not isinstance(counts, dict) or counts.get("failed", 0) != 0 or counts.get("error", 0) != 0:
            return f"counts report failures in {folder}: {counts}"
        if not isinstance(counts.get("passed", 0), int) or counts.get("passed", 0) < 1:
            return f"counts.passed is below 1 in {folder}: no test passed"
    if tests is not None:
        if not isinstance(tests, list) or not tests:
            return f"tests is empty in {folder}"
        if not all(isinstance(t, dict) for t in tests):
            return f"tests holds an entry that is not an object in {folder}"
        bad = [t.get("name", "?") for t in tests if t.get("outcome") not in ("passed", "skipped")]
        if bad:
            return f"tests did not pass in {folder}: {', '.join(map(str, bad))}"
        if not any(t.get("outcome") == "passed" for t in tests):
            return f"tests has no passed test in {folder}"
        if counts is not None:
            for key in OUTCOMES:
                if counts.get(key, 0) != sum(t.get("outcome") == key for t in tests):
                    return f"counts.{key} does not match tests in {folder}"
    return None


def check(reports: str, inputs: list[str], ref: str, version: str | None) -> str:
    """Return a PASS message, or raise ValueError with the reason."""
    reports = reports.rstrip("/")
    paths = git("ls-tree", "-r", "--name-only", ref, "--", f"{reports}/").stdout.splitlines()
    files: dict[str, set[str]] = {}
    for path in paths:
        name, _, rest = path[len(reports) + 1:].partition("/")
        if rest and (match := FOLDER.fullmatch(name)) and (version is None or match["version"] == version):
            files.setdefault(name, set()).add(rest)
    if not files:
        scope = f" for version {version}" if version else ""
        raise ValueError(f"no report under {reports}{scope} at {ref}")
    name = max(files, key=lambda n: (FOLDER.fullmatch(n)["stamp"], n))
    folder, present = f"{reports}/{name}", files[name]
    for required in ("results.json", "report.html"):
        if required not in present:
            raise ValueError(f"missing file {required} in {folder}")
    if not any(p.endswith(".xhtml") for p in present):
        raise ValueError(f"missing file *.xhtml (at least one panel) in {folder}")
    try:
        data = json.loads(git("show", f"{ref}:{folder}/results.json").stdout)
    except json.JSONDecodeError as error:
        raise ValueError(f"results.json is not valid JSON in {folder}: {error}") from None
    if problem := results_problem(data, folder):
        raise ValueError(problem)
    commit = data.get("commit")
    if not isinstance(commit, str) or not COMMIT.fullmatch(commit):
        raise ValueError(f"commit is not a full lowercase hex hash in {folder}/results.json")
    if not commit.startswith(FOLDER.fullmatch(name)["sha"]):
        raise ValueError(f"commit {commit} does not match the folder name {folder}")
    if git("cat-file", "-e", f"{commit}^{{commit}}", check=False).returncode != 0:
        raise ValueError(f"evidence commit {commit} of {folder} is not in this clone; "
                         "fetch full history (for example actions/checkout fetch-depth: 0)")
    if git("merge-base", "--is-ancestor", commit, ref, check=False).returncode != 0:
        raise ValueError(f"commit {commit} of {folder} is not an ancestor of {ref}")
    for path in inputs:
        if not any(git("ls-tree", "-r", "--name-only", at, "--", path).stdout for at in (commit, ref)):
            raise ValueError(f"input {path} matches nothing at {commit} or {ref}")
    changed = git("diff", "--name-only", commit, ref, "--", *inputs, f":(exclude){reports}").stdout.splitlines()
    if changed:
        raise ValueError(f"inputs changed between {commit} and {ref}:\n  - " + "\n  - ".join(changed))
    return f"ok: {folder} covers {ref} (evidence commit {commit})"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--reports", required=True, help="report family folder, e.g. site/reports/integration")
    parser.add_argument("--inputs", required=True, nargs="+", help="paths whose change invalidates evidence")
    parser.add_argument("--produce", required=True, help="command that produces the report")
    parser.add_argument("--version", help="only consider reports for this version, e.g. 1.2.3 or 1.2.3-rc.1")
    parser.add_argument("--ref", default="HEAD")
    args = parser.parse_args()
    try:
        print(check(args.reports, args.inputs, args.ref, args.version))
    except (ValueError, subprocess.CalledProcessError) as error:
        detail = error.stderr.strip() if isinstance(error, subprocess.CalledProcessError) else error
        print(f"test evidence check failed: {detail}\nproduce the report with: {args.produce}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
