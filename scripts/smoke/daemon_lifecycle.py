from __future__ import annotations

import os
import signal
import subprocess
import sys
import time
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[2]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from scripts.pid_liveness import process_is_alive  # noqa: E402 - path bootstrap above


def count_atm_daemon_processes() -> list[int]:
    if os.name == "nt":
        completed = subprocess.run(
            ["tasklist", "/FO", "CSV", "/NH"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        pids: list[int] = []
        for line in completed.stdout.splitlines():
            if not line.lower().startswith('"atm-daemon.exe"'):
                continue
            columns = [item.strip('"') for item in line.split('","')]
            if len(columns) > 1 and columns[1].isdigit():
                pids.append(int(columns[1]))
        return pids
    # A capacity run owns only the daemon processes started by its isolated OS
    # account.  A different account's daemon has a separate ATM home, UDS
    # path, and dynamically selected loopback endpoint, so rejecting it here
    # would be a false positive (and must never lead to terminating it).
    owner_uid = os.getuid()
    completed = subprocess.run(
        ["ps", "-axo", "uid=,pid=,command="],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if completed.returncode != 0:
        return []
    pids: list[int] = []
    daemon_name = "atm-daemon.exe" if os.name == "nt" else "atm-daemon"
    for line in completed.stdout.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        parts = stripped.split(None, 2)
        if len(parts) != 3 or not parts[0].isdigit() or not parts[1].isdigit():
            continue
        process_uid = int(parts[0])
        pid = int(parts[1])
        executable = parts[2].split(None, 1)[0]
        if process_uid == owner_uid and os.path.basename(executable) == daemon_name:
            pids.append(pid)
    return pids


def terminate_process(pid: int | None) -> None:
    if pid is None:
        return
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/PID", str(pid), "/T", "/F"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        return
    try:
        os.kill(pid, signal.SIGTERM)
    except OSError:
        return


def wait_for_process_exit(
    pid: int | None,
    *,
    timeout_seconds: float = 10.0,
    process_label: str = "atm-daemon",
) -> None:
    if pid is None:
        return
    deadline = time.monotonic() + timeout_seconds
    while process_is_alive(pid) and time.monotonic() < deadline:
        time.sleep(0.1)
    if process_is_alive(pid):
        raise RuntimeError(
            f"{process_label} pid {pid} did not exit within {timeout_seconds}s"
        )


def require_clean_host_daemon_state(*, smoke_label: str) -> None:
    if os.name == "nt":
        completed = subprocess.run(
            ["tasklist", "/FI", "IMAGENAME eq atm-daemon.exe"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        active = "atm-daemon.exe" in completed.stdout.lower()
    else:
        active = bool(count_atm_daemon_processes())
    if active:
        raise RuntimeError(
            f"{smoke_label} requires an isolated OS user with no existing "
            "atm-daemon; refusing to attach to or terminate an ambient daemon"
        )


def assert_no_process_leak(
    before: list[int],
    after: list[int],
    *,
    smoke_label: str,
) -> None:
    leaked = sorted(set(after) - set(before))
    if leaked:
        raise RuntimeError(
            f"{smoke_label} detected leaked atm-daemon pid(s): {', '.join(str(pid) for pid in leaked)}"
        )


def stop_owned_daemon(process: subprocess.Popen | None) -> None:
    """Terminate and reap the child we started, including an already-exited child."""
    if process is None:
        return
    running = process.poll() is None
    if running:
        try:
            process.terminate()
        except ProcessLookupError:
            running = False
    try:
        status = process.wait(timeout=10.0)
    except subprocess.TimeoutExpired as error:
        try:
            process.kill()
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5.0)
        except subprocess.TimeoutExpired as reap_error:
            raise RuntimeError(f"shared-host smoke daemon pid {process.pid} could not be reaped after kill") from reap_error
        raise RuntimeError(f"shared-host smoke daemon pid {process.pid} did not exit within 10.0s") from error
    allowed = {0}
    if running:
        allowed.add(1 if os.name == "nt" else -signal.SIGTERM)
    if status not in allowed:
        raise RuntimeError(f"shared-host smoke daemon pid {process.pid} exited with status {status}")
