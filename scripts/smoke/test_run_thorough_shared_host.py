"""Unit coverage for replacement-runtime preflight in the CLI smoke harness."""
from __future__ import annotations

import importlib.util
from pathlib import Path
from types import SimpleNamespace
import sys
import os
import subprocess
import time
import unittest
from unittest.mock import patch


def load_runner():
    path = Path(__file__).with_name("run_thorough_shared_host.py")
    sys.path.insert(0, str(path.parent))
    spec = importlib.util.spec_from_file_location("run_thorough_shared_host", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def cleanup_child(process):
    if process.poll() is None:
        try:
            process.kill()
        except ProcessLookupError:
            pass
        process.wait(timeout=5)


def observe_unreaped_exit(process, timeout):
    deadline = time.monotonic() + timeout
    while True:
        observation = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT | os.WNOHANG)
        if observation is not None:
            if observation.si_pid != process.pid:
                raise RuntimeError("waitid observed an unexpected child")
            return observation
        if time.monotonic() >= deadline:
            process.kill()
            process.wait(timeout=5)
            raise TimeoutError("child did not exit within failure guard")


RUNNER = load_runner()


class ReplacementRuntimePreflightTests(unittest.TestCase):
    def test_shared_host_daemon_uses_the_explicit_plaintext_test_profile(self):
        process = object()
        with patch.object(
            RUNNER,
            "start_smoke_daemon",
            return_value=process,
        ) as start_daemon:
            self.assertIs(
                RUNNER.start_shared_host_smoke_daemon("atm-daemon", {}),
                process,
            )

        start_daemon.assert_called_once_with(
            "atm-daemon",
            {},
            daemon_args=("--peer-wire-security", "plaintext-test"),
        )

    def test_daemon_startup_failure_includes_child_stderr(self):
        with patch.object(RUNNER, "require_clean_host_daemon_state"):
            with self.assertRaisesRegex(RuntimeError, "fixture daemon failure"):
                RUNNER.start_smoke_daemon(
                    sys.executable,
                    {},
                    daemon_args=(
                        "-c",
                        "import sys; print('fixture daemon failure', file=sys.stderr); sys.exit(1)",
                    ),
                )

    @unittest.skipUnless(hasattr(os, "waitid") and hasattr(os, "WNOWAIT"), "POSIX waitid required")
    def test_owned_exited_child_is_reaped(self):
        process = subprocess.Popen([sys.executable, "-c", "pass"])
        try:
            observe_unreaped_exit(process, timeout=30)
            RUNNER.stop_owned_daemon(process)
            self.assertEqual(process.returncode, 0)
            with self.assertRaises(ChildProcessError):
                os.waitpid(process.pid, os.WNOHANG)
        finally:
            cleanup_child(process)

    @unittest.skipUnless(hasattr(os, "waitid") and hasattr(os, "WNOWAIT"), "POSIX waitid required")
    def test_observer_timeout_kills_and_reaps_child(self):
        process = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE)
        try:
            with self.assertRaisesRegex(TimeoutError, "failure guard"):
                observe_unreaped_exit(process, timeout=0)
            self.assertIsNotNone(process.returncode)
            with self.assertRaises(ChildProcessError):
                os.waitpid(process.pid, os.WNOHANG)
        finally:
            cleanup_child(process)
            process.stdin.close()

    @unittest.skipUnless(hasattr(os, "waitid"), "POSIX waitpid required")
    def test_early_exception_cleanup_kills_and_reaps_child(self):
        process = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE)
        with self.assertRaisesRegex(RuntimeError, "fixture exception"):
            try:
                raise RuntimeError("fixture exception")
            finally:
                cleanup_child(process)
                process.stdin.close()
        self.assertIsNotNone(process.returncode)
        with self.assertRaises(ChildProcessError):
            os.waitpid(process.pid, os.WNOHANG)

    def test_owned_child_timeout_kills_reaps_and_reports(self):
        class ControlledProcess:
            pid = 123
            def __init__(self):
                self.calls = []
            def poll(self):
                return None
            def terminate(self):
                self.calls.append("terminate")
            def kill(self):
                self.calls.append("kill")
            def wait(self, timeout):
                self.calls.append(("wait", timeout))
                if timeout == 10.0:
                    raise subprocess.TimeoutExpired("daemon", timeout)
                return -9
        process = ControlledProcess()
        with self.assertRaisesRegex(RuntimeError, "did not exit"):
            RUNNER.stop_owned_daemon(process)
        self.assertEqual(process.calls, ["terminate", ("wait", 10.0), "kill", ("wait", 5.0)])

    def test_unexpected_daemon_exit_is_reported(self):
        process = SimpleNamespace(pid=123, poll=lambda: 7, wait=lambda timeout: 7)
        with self.assertRaisesRegex(RuntimeError, "status 7"):
            RUNNER.stop_owned_daemon(process)

    def test_shared_host_rosters_have_a_lead_per_team(self):
        first = SimpleNamespace(workspace_dir=Path("a"), team_name="team-a", operator="operator-a", recipient="recipient-a")
        second = SimpleNamespace(workspace_dir=Path("b"), team_name="team-b", operator="operator-b", recipient="recipient-b")
        rosters = {}

        def add_member(root, env, cwd, *args):
            self.assertEqual(args[:2], ("teams", "add-member"))
            team, member = args[2:4]
            self.assertEqual(args[4], "--agent-type")
            rosters.setdefault(team, {})[member] = args[5]
            return {"exit_code": 0}

        with patch.object(RUNNER, "run_atm_result", side_effect=add_member):
            RUNNER.seed_shared_host_rosters(Path("root"), ((first, {}), (second, {})))
        self.assertEqual(rosters, {
            "team-a": {"operator-a": "lead", "recipient-a": "general-purpose"},
            "team-b": {"operator-b": "lead", "recipient-b": "general-purpose"},
        })

    def test_shared_host_roster_creation_failure_is_reported(self):
        fixture = SimpleNamespace(workspace_dir=Path("a"), team_name="team-a", operator="operator-a", recipient="recipient-a")
        with patch.object(RUNNER, "run_atm_result", return_value={"exit_code": 1, "stderr": "cannot create lead"}):
            with self.assertRaisesRegex(RuntimeError, "cannot create lead"):
                RUNNER.seed_shared_host_rosters(Path("root"), ((fixture, {}),))

    def test_accepts_ready_replacement_runtime_with_owner(self):
        self.assertEqual(
            RUNNER.assert_replacement_runtime_status(
                {
                    "runtime_status": {
                        "liveness": "running",
                        "readiness": "ready",
                        "singleton_owner_pid": 42,
                    }
                },
                label="fixture",
            ),
            42,
        )

    def test_rejects_missing_or_nonready_runtime_status(self):
        with self.assertRaisesRegex(RuntimeError, "did not publish"):
            RUNNER.assert_replacement_runtime_status({}, label="fixture")
        with self.assertRaisesRegex(RuntimeError, "not running and ready"):
            RUNNER.assert_replacement_runtime_status(
                {"runtime_status": {"liveness": "running", "readiness": "unavailable"}},
                label="fixture",
            )
        with self.assertRaisesRegex(RuntimeError, "owner PID"):
            RUNNER.assert_replacement_runtime_status(
                {
                    "runtime_status": {
                        "liveness": "running",
                        "readiness": "ready",
                        "singleton_owner_pid": 0,
                    }
                },
                label="fixture",
            )


if __name__ == "__main__":
    unittest.main()
