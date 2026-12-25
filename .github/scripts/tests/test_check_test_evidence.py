"""The test-evidence check runs only for a repository that declares it.

Every case uses a real temporary git repository; git is not mocked.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

PACKAGE_ROOT = Path(__file__).resolve().parents[3]
SCRIPT = PACKAGE_ROOT / ".github/scripts/check_test_evidence.py"
REPORTS = "site/reports/integration"
PRODUCE = "just integration-evidence"
# Failure-only backstop; normal completion is driven by the child process.
HANG_GUARD = 1800
ENV = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
       "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def git(root: Path, *args: str) -> str:
    return subprocess.run(["git", *args], cwd=root, env=ENV, check=True,
                          capture_output=True, text=True, timeout=HANG_GUARD).stdout.strip()


def commit_all(root: Path, message: str) -> str:
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", message)
    return git(root, "rev-parse", "HEAD")


def repo(tmp_path: Path) -> Path:
    """A repository with source, tests and docs, and one commit."""
    root = tmp_path / "consumer"
    root.mkdir()
    git(root, "init", "-q")
    write(root / "src/lib.rs", "pub fn f() {}\n")
    write(root / "tests/it.rs", "#[test] fn t() {}\n")
    write(root / "docs/readme.md", "docs\n")
    commit_all(root, "source")
    return root


def add_report(root: Path, commit: str, *, stamp: str = "20261201T120000Z", version: str | None = "1.2.3",
               status: str = "PASS", panels: tuple[str, ...] = ("panel.xhtml",),
               tests: list[dict] | None = None, results: dict | None = None) -> str:
    """Commit a report folder for `commit` in sc-lint's layout; return its name.

    `results` replaces the generated results.json body (commit is always set).
    """
    name = f"{stamp}{f'-v{version}' if version else ''}-{commit[:8]}"
    folder = root / REPORTS / name
    tests = tests if tests is not None else [{"name": "it::t", "outcome": "passed"}]
    counts = {key: sum(t["outcome"] == key for t in tests) for key in ("passed", "failed", "error", "skipped")}
    body = {"status": status, "counts": counts, "tests": tests} if results is None else results
    write(folder / "results.json", json.dumps({"commit": commit, **body}))
    write(folder / "report.html", "<html></html>\n")
    for panel in panels:
        write(folder / panel, "<section/>\n")
    commit_all(root, f"evidence {name}")
    return name


def run(root: Path, *extra: str, inputs: tuple[str, ...] = ("src", "tests")) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--reports", REPORTS, "--inputs", *inputs, "--produce", PRODUCE, *extra],
        cwd=root, env=ENV, text=True, capture_output=True, check=False, timeout=HANG_GUARD,
    )


def assert_fails(result: subprocess.CompletedProcess[str], reason: str) -> None:
    assert result.returncode == 1, result.stdout
    assert reason in result.stderr, result.stderr
    assert result.stderr.rstrip().endswith(f"produce the report with: {PRODUCE}"), result.stderr


def test_pass_names_the_folder_and_commit(tmp_path: Path) -> None:
    root = repo(tmp_path)
    source = git(root, "rev-parse", "HEAD")
    name = add_report(root, source)
    result = run(root)
    assert result.returncode == 0, result.stderr
    assert f"{REPORTS}/{name}" in result.stdout
    assert source in result.stdout


def test_pass_after_a_docs_and_release_only_commit(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"))
    write(root / "docs/readme.md", "changed docs\n")
    write(root / "release/publish-artifacts.toml", "schema_version = 1\n")
    write(root / ".github/workflows/release.yml", "name: release\n")
    commit_all(root, "publish-only fix")
    result = run(root)
    assert result.returncode == 0, result.stderr


def test_fail_after_an_input_change_lists_the_path(tmp_path: Path) -> None:
    root = repo(tmp_path)
    source = git(root, "rev-parse", "HEAD")
    add_report(root, source)
    write(root / "src/lib.rs", "pub fn g() {}\n")
    write(root / "docs/readme.md", "changed docs\n")
    commit_all(root, "source change")
    result = run(root)
    assert_fails(result, f"inputs changed between {source} and HEAD")
    assert "src/lib.rs" in result.stderr
    assert "docs/readme.md" not in result.stderr


def test_fail_on_status_fail(tmp_path: Path) -> None:
    root = repo(tmp_path)
    name = add_report(root, git(root, "rev-parse", "HEAD"), status="FAIL")
    assert_fails(run(root), f"status FAIL in {REPORTS}/{name}")


def test_fail_on_failed_tests_with_inconsistent_status(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"), tests=[{"name": "it::t", "outcome": "failed"}])
    assert_fails(run(root), "counts report failures")


def test_fail_on_missing_panel(tmp_path: Path) -> None:
    root = repo(tmp_path)
    name = add_report(root, git(root, "rev-parse", "HEAD"), panels=())
    assert_fails(run(root), f"missing file *.xhtml (at least one panel) in {REPORTS}/{name}")


def test_fail_on_missing_report_html(tmp_path: Path) -> None:
    root = repo(tmp_path)
    name = add_report(root, git(root, "rev-parse", "HEAD"))
    git(root, "rm", "-q", f"{REPORTS}/{name}/report.html")
    commit_all(root, "drop report")
    assert_fails(run(root), f"missing file report.html in {REPORTS}/{name}")


def test_fail_on_no_report(tmp_path: Path) -> None:
    root = repo(tmp_path)
    assert_fails(run(root), f"no report under {REPORTS} at HEAD")


def test_fail_when_the_commit_is_not_an_ancestor(tmp_path: Path) -> None:
    root = repo(tmp_path)
    git(root, "checkout", "-q", "-b", "side")
    write(root / "src/lib.rs", "pub fn side() {}\n")
    side = commit_all(root, "side branch")
    git(root, "checkout", "-q", "-")
    add_report(root, side)
    assert_fails(run(root), f"commit {side} of {REPORTS}/")
    assert "is not an ancestor of HEAD" in run(root).stderr


def test_newest_report_wins_and_version_filter_selects_its_folders(tmp_path: Path) -> None:
    root = repo(tmp_path)
    first = git(root, "rev-parse", "HEAD")
    add_report(root, first, version="1.2.3")
    write(root / "src/lib.rs", "pub fn next() {}\n")
    second = commit_all(root, "next version source")
    newer = add_report(root, second, stamp="20261202T120000Z", version="1.3.0", status="FAIL")
    assert_fails(run(root), f"status FAIL in {REPORTS}/{newer}")
    # Version 1.2.3 evidence predates the source change, so it is stale at HEAD,
    # but it still covers the commit it was produced for.
    assert_fails(run(root, "--version", "1.2.3"), f"inputs changed between {first} and HEAD")
    # The report is not yet committed at `first`.
    assert_fails(run(root, "--version", "1.2.3", "--ref", first), f"no report under {REPORTS} for version 1.2.3 at {first}")
    passing = run(root, "--version", "1.2.3", "--ref", f"{second}~1")
    assert passing.returncode == 0, passing.stderr
    assert_fails(run(root, "--version", "9.9.9"), f"no report under {REPORTS} for version 9.9.9")


def test_panels_subfolder_holds_one_panel_per_run(tmp_path: Path) -> None:
    root = repo(tmp_path)
    name = add_report(root, git(root, "rev-parse", "HEAD"), version=None,
                      panels=("panels/linux.xhtml", "panels/macos.xhtml"))
    result = run(root)
    assert result.returncode == 0, result.stderr
    assert name in result.stdout


def test_top_level_panels_one_per_run(tmp_path: Path) -> None:
    root = repo(tmp_path)
    name = add_report(root, git(root, "rev-parse", "HEAD"), panels=("linux.xhtml", "macos.xhtml"))
    result = run(root)
    assert result.returncode == 0, result.stderr
    assert name in result.stdout


def test_prerelease_version_folders_are_found_and_filtered(tmp_path: Path) -> None:
    root = repo(tmp_path)
    name = add_report(root, git(root, "rev-parse", "HEAD"), version="1.2.3-rc.1")
    for extra in ((), ("--version", "1.2.3-rc.1")):
        result = run(root, *extra)
        assert result.returncode == 0, result.stderr
        assert name in result.stdout
    assert_fails(run(root, "--version", "1.2.3"), f"no report under {REPORTS} for version 1.2.3")


def test_fail_when_results_show_no_test_ran(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"), results={"status": "PASS"})
    assert_fails(run(root), "results.json has neither counts nor tests")


def test_fail_when_counts_show_no_passed_test(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"),
               results={"status": "PASS", "counts": {"passed": 0, "failed": 0, "error": 0, "skipped": 0}})
    assert_fails(run(root), "counts.passed is below 1")


def test_fail_when_every_test_was_skipped(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"),
               results={"status": "PASS", "tests": [{"name": "it::t", "outcome": "skipped"}]})
    assert_fails(run(root), "tests has no passed test")


def test_tests_alone_with_a_passed_test_pass(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"),
               results={"status": "PASS", "tests": [{"name": "it::t", "outcome": "passed"}]})
    result = run(root)
    assert result.returncode == 0, result.stderr


def test_fail_when_counts_disagree_with_tests(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"), results={
        "status": "PASS", "counts": {"passed": 2, "failed": 0, "error": 0, "skipped": 0},
        "tests": [{"name": "it::t", "outcome": "passed"}]})
    assert_fails(run(root), "counts.passed does not match tests")


def test_fail_on_a_tests_entry_that_is_not_an_object(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"), results={"status": "PASS", "tests": ["x"]})
    result = run(root)
    assert_fails(result, "tests holds an entry that is not an object")
    assert "Traceback" not in result.stderr


def test_fail_when_an_input_matches_nothing(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"))
    write(root / "src/lib.rs", "pub fn g() {}\n")
    commit_all(root, "source change")
    assert_fails(run(root, inputs=("scr",)), "input scr matches nothing at")


def test_inputs_may_cover_the_reports_folder(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"))
    result = run(root, inputs=(".",))
    assert result.returncode == 0, result.stderr
    write(root / "docs/readme.md", "changed docs\n")
    commit_all(root, "docs")
    result = run(root, inputs=(".",))
    assert_fails(result, "docs/readme.md")
    assert REPORTS not in result.stderr.split("inputs changed", 1)[1]


def test_shallow_clone_says_the_evidence_commit_is_missing(tmp_path: Path) -> None:
    source = repo(tmp_path)
    evidence = git(source, "rev-parse", "HEAD")
    add_report(source, evidence)
    write(source / "docs/readme.md", "changed docs\n")
    commit_all(source, "docs")
    clone = tmp_path / "shallow"
    git(tmp_path, "clone", "-q", "--depth", "1", f"file://{source}", str(clone))
    result = run(clone)
    assert_fails(result, f"evidence commit {evidence} of {REPORTS}/")
    assert "is not in this clone; fetch full history" in result.stderr
    assert "not an ancestor" not in result.stderr


def test_reads_the_ref_not_the_working_tree(tmp_path: Path) -> None:
    root = repo(tmp_path)
    add_report(root, git(root, "rev-parse", "HEAD"))
    write(root / "src/lib.rs", "uncommitted\n")
    shutil.rmtree(root / REPORTS)
    result = run(root)
    assert result.returncode == 0, result.stderr


def test_a_repository_that_does_not_declare_the_check_is_unchanged(tmp_path: Path) -> None:
    root = tmp_path / "plain"
    shutil.copytree(PACKAGE_ROOT / ".github/scripts", root / ".github/scripts",
                    ignore=shutil.ignore_patterns("tests", "__pycache__"))
    write(root / "release/publish-preflight.toml", "schema_version = 1\n")
    git(root.parent, "init", "-q", str(root))
    git(root, "add", "-A")
    result = subprocess.run(["bash", ".github/scripts/run-consumer-preflight.sh"], cwd=root,
                            env=ENV, text=True, capture_output=True, check=False, timeout=HANG_GUARD)
    assert result.returncode == 0, result.stderr
    assert "evidence" not in result.stdout + result.stderr
    kit_callers = [
        path for pattern in (".github/workflows/*.yml", ".github/scripts/*.sh", ".github/scripts/*.py", "release/*.j2")
        for path in PACKAGE_ROOT.glob(pattern)
        if path != SCRIPT and "check_test_evidence" in path.read_text(encoding="utf-8")
    ]
    assert kit_callers == []


def test_a_declared_check_runs_through_consumer_preflight(tmp_path: Path) -> None:
    root = repo(tmp_path)
    shutil.copytree(PACKAGE_ROOT / ".github/scripts", root / ".github/scripts",
                    ignore=shutil.ignore_patterns("tests", "__pycache__"))
    run_line = (f"python3 .github/scripts/check_test_evidence.py --reports {REPORTS} "
                f"--inputs src tests --produce '{PRODUCE}'")
    write(root / "release/publish-preflight.toml", "schema_version = 1\n"
          f'[[checks]]\nid = "integration-evidence"\ndescription = "evidence"\nrun = "{run_line}"\n')
    commit_all(root, "kit and declaration")
    write(root / "src/lib.rs", "pub fn h() {}\n")
    commit_all(root, "untested change")
    result = subprocess.run(["bash", ".github/scripts/run-consumer-preflight.sh"], cwd=root,
                            env=ENV, text=True, capture_output=True, check=False, timeout=HANG_GUARD)
    assert result.returncode != 0
    assert f"produce the report with: {PRODUCE}" in result.stdout + result.stderr
    add_report(root, git(root, "rev-parse", "HEAD"))
    result = subprocess.run(["bash", ".github/scripts/run-consumer-preflight.sh"], cwd=root,
                            env=ENV, text=True, capture_output=True, check=False, timeout=HANG_GUARD)
    assert result.returncode == 0, result.stdout + result.stderr
