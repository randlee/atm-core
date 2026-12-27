#!/usr/bin/env python3
from __future__ import annotations

import json
import os
import queue
import signal
import shutil
import subprocess
import sys
import threading
import tempfile
from collections import deque
from pathlib import Path

CLI_SUBPROCESS_TIMEOUT_SECONDS = 45

from daemon_lifecycle import (
    assert_no_process_leak,
    count_atm_daemon_processes,
    process_is_alive,
    require_clean_host_daemon_state,
)
from fixtures import SmokeFixture, create_shared_host_fixture_pair, repo_root, smoke_env

DaemonProcess = subprocess.Popen[str]

AF1_REQUIRED_MARKERS = (
    "require_clean_host_daemon_state",
    "count_atm_daemon_processes",
    "assert_no_process_leak",
)


def debug_binary(root: Path, name: str) -> Path:
    suffix = ".exe" if os.name == "nt" else ""
    return root / "target" / "debug" / f"{name}{suffix}"


def smoke_binary(root: Path, name: str) -> Path:
    """Resolve the explicitly selected installed artifact, or CI's debug pair."""
    install_root = os.environ.get("ATM_SMOKE_INSTALL_ROOT")
    if not install_root:
        return debug_binary(root, name)
    binary = Path(install_root) / "bin" / f"{name}{'.exe' if os.name == 'nt' else ''}"
    if not binary.is_file():
        raise RuntimeError(f"installed-artifact smoke requires {binary}")
    return binary


def ensure_debug_binaries(root: Path) -> None:
    if os.environ.get("ATM_SMOKE_INSTALL_ROOT"):
        return
    completed = subprocess.run(
        ["cargo", "build", "-p", "agent-team-mail", "-p", "atm-daemon"],
        cwd=root,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if completed.returncode != 0:
        raise RuntimeError(
            json.dumps(
                {
                    "command": completed.args,
                    "exit_code": completed.returncode,
                    "stdout": completed.stdout.strip(),
                    "stderr": completed.stderr.strip(),
                },
                indent=2,
            )
        )


def run_atm_result(
    root: Path, env: dict[str, str], cwd: Path, *args: str, stdin: str | None = None
) -> dict[str, object]:
    with tempfile.NamedTemporaryFile(mode="w+", encoding="utf-8") as stdout_handle, tempfile.NamedTemporaryFile(
        mode="w+",
        encoding="utf-8",
    ) as stderr_handle:
        command = [str(smoke_binary(root, "atm")), *args]
        try:
            completed = subprocess.run(
                command,
                cwd=cwd,
                env=env,
                stdout=stdout_handle,
                stderr=stderr_handle,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
                timeout=CLI_SUBPROCESS_TIMEOUT_SECONDS,
                input=stdin,
            )
        except subprocess.TimeoutExpired as error:
            stdout_handle.seek(0)
            stderr_handle.seek(0)
            return {
                "command": command,
                "cwd": str(cwd),
                "exit_code": "timeout",
                "timeout_seconds": error.timeout,
                "stdout": stdout_handle.read().strip(),
                "stderr": stderr_handle.read().strip(),
            }
        stdout_handle.seek(0)
        stderr_handle.seek(0)
        return {
            "command": command,
            "cwd": str(cwd),
            "exit_code": completed.returncode,
            "stdout": stdout_handle.read().strip(),
            "stderr": stderr_handle.read().strip(),
        }


def run_atm(
    root: Path, env: dict[str, str], cwd: Path, *args: str, stdin: str | None = None
) -> str:
    completed = run_atm_result(root, env, cwd, *args, stdin=stdin)
    if completed["exit_code"] != 0:
        raise RuntimeError(json.dumps(completed, indent=2))
    return str(completed["stdout"])


def run_atm_raw(
    root: Path,
    env: dict[str, str],
    cwd: Path,
    *args: str,
) -> subprocess.CompletedProcess[str]:
    command = [str(smoke_binary(root, "atm")), *args]
    return subprocess.run(
        command,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
        timeout=CLI_SUBPROCESS_TIMEOUT_SECONDS,
    )


def parse_json_output(raw: str) -> dict[str, object]:
    return json.loads(raw)


def assert_replacement_runtime_status(payload: dict[str, object], *, label: str) -> int:
    """Reject a smoke child unless doctor proves the Tokio runtime is serving.

    The `atm-daemon` executable is intentionally only the thin replacement
    launcher.  The durable assertion is its live doctor projection: the
    replacement runtime publishes a running/ready status and its singleton
    owner PID.  This check remains fail-closed instead of treating a merely
    reachable compatibility process as a passing smoke subject.
    """
    status = payload.get("runtime_status")
    if not isinstance(status, dict):
        raise RuntimeError(f"{label} doctor did not publish replacement runtime status")
    if status.get("liveness") != "running" or status.get("readiness") != "ready":
        raise RuntimeError(f"{label} replacement runtime is not running and ready: {status!r}")
    owner_pid = status.get("singleton_owner_pid")
    if not isinstance(owner_pid, int) or owner_pid <= 0:
        raise RuntimeError(f"{label} replacement runtime did not publish a valid singleton owner PID")
    return owner_pid


def start_smoke_daemon(
    daemon_binary: str,
    env: dict[str, str],
    *,
    daemon_args: tuple[str, ...] = (),
) -> subprocess.Popen[str]:
    """Start the fixture daemon and wait for its explicit post-bind ready signal."""
    require_clean_host_daemon_state(smoke_label="shared-host smoke daemon launch")
    daemon_env = env.copy()
    daemon_env["ATM_DAEMON_READY_STDOUT"] = "1"
    process = subprocess.Popen(
        [daemon_binary, *daemon_args],
        env=daemon_env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    assert process.stdout is not None and process.stderr is not None
    ready_output: queue.Queue[str] = queue.Queue(maxsize=1)
    stderr_lines: deque[str] = deque(maxlen=40)

    def read_ready_signal() -> None:
        first_line = True
        try:
            for line in process.stdout:
                if first_line:
                    ready_output.put(line.strip())
                    first_line = False
            if first_line:
                ready_output.put("")
        except OSError as error:
            ready_output.put(f"<read failed: {error}>")
        finally:
            process.stdout.close()

    def collect_stderr() -> None:
        try:
            for line in process.stderr:
                stderr_lines.append(line.rstrip())
        finally:
            process.stderr.close()

    stdout_reader = threading.Thread(target=read_ready_signal, daemon=True)
    stderr_reader = threading.Thread(target=collect_stderr, daemon=True)
    stdout_reader.start()
    stderr_reader.start()

    def stop_after_startup_failure() -> int | None:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        stdout_reader.join(timeout=1)
        stderr_reader.join(timeout=1)
        return process.poll()

    try:
        ready = ready_output.get(timeout=CLI_SUBPROCESS_TIMEOUT_SECONDS)
        if ready != "ATM_DAEMON_READY":
            reason = f"exited before its ready signal (output={ready!r})"
        else:
            return process
    except queue.Empty:
        reason = f"did not emit its ready signal within {CLI_SUBPROCESS_TIMEOUT_SECONDS}s"

    status = stop_after_startup_failure()
    stderr = "\n".join(stderr_lines).strip()
    raise RuntimeError(
        "shared-host smoke daemon "
        f"{reason} (status={status}, stderr={stderr!r})"
    )


def start_shared_host_smoke_daemon(
    daemon_binary: str,
    env: dict[str, str],
) -> DaemonProcess:
    """Run the local-only fixture with its explicit plaintext test profile."""
    return start_smoke_daemon(
        daemon_binary,
        env,
        daemon_args=("--peer-wire-security", "plaintext-test"),
    )


def verify_af1_preflight_contract() -> None:
    source = Path(__file__).read_text(encoding="utf-8")
    missing = [marker for marker in AF1_REQUIRED_MARKERS if marker not in source]
    if missing:
        raise RuntimeError(
            "shared-host smoke refuses to start because AF-1 preflight/cleanup "
            f"markers are absent: {', '.join(missing)}"
        )


def verify_removed_cli_flags_stay_rejected(root: Path, env: dict[str, str], cwd: Path) -> None:
    removed_flag_commands = [
        ("send", "nobody@test-team", "probe", "--from", "legacy-sender"),
        ("ack", "01ARZ3NDEKTSV4RRFFQ69G5FAV", "probe", "--as", "legacy-sender"),
    ]
    for command in removed_flag_commands:
        completed = run_atm_raw(root, env, cwd, *command)
        if completed.returncode == 0:
            raise RuntimeError(
                f"shared-host smoke preflight expected removed CLI syntax to fail but it succeeded: {' '.join(command)}"
            )
def maybe_inject_leaked_child() -> subprocess.Popen[str] | None:
    if os.environ.get("ATM_SMOKE_INJECT_LEAK_CHILD") != "1":
        return None
    return subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
    )


def seed_shared_host_rosters(root: Path, fixture_env_pairs: tuple[tuple[SmokeFixture, dict[str, str]], ...]) -> None:
    """Give each smoke team a real lead before asking doctor for health."""
    for fixture_item, env_item in fixture_env_pairs:
        for member, agent_type in (
            (fixture_item.operator, "lead"),
            (fixture_item.recipient, "general-purpose"),
        ):
            completed = run_atm_result(
                root,
                env_item,
                fixture_item.workspace_dir,
                "teams",
                "add-member",
                fixture_item.team_name,
                member,
                "--agent-type",
                agent_type,
                "--json",
            )
            if completed["exit_code"] == 0:
                continue
            stderr = str(completed.get("stderr", ""))
            if "already exists in team" in stderr:
                continue
            raise RuntimeError(json.dumps(completed, indent=2))


def stop_owned_daemon(process: DaemonProcess | None) -> None:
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


def main() -> int:
    root = repo_root()
    verify_af1_preflight_contract()
    daemon_pids_before = count_atm_daemon_processes()
    require_clean_host_daemon_state(smoke_label="shared-host smoke")
    ensure_debug_binaries(root)
    unique = next(tempfile._get_candidate_names()).replace("_", "")[:8]
    shared_host_fixture_pair = create_shared_host_fixture_pair(
        prefix="z21s.",
        team_name_a=f"z21-shared-a-{unique}",
        team_name_b=f"z21-shared-b-{unique}",
        operator_a=f"z21-shared-operator-a-{unique}",
        operator_b=f"z21-shared-operator-b-{unique}",
        recipient_a=f"z21-shared-recipient-a-{unique}",
        recipient_b=f"z21-shared-recipient-b-{unique}",
    )
    shared_a = shared_host_fixture_pair.workspace_a
    shared_b = shared_host_fixture_pair.workspace_b
    shared_env_a = smoke_env(shared_a, identity=shared_a.operator, root=root)
    shared_env_b = smoke_env(shared_b, identity=shared_b.operator, root=root)
    daemon_binary = str(smoke_binary(root, "atm-daemon"))
    shared_env_a["ATM_DAEMON_BIN"] = daemon_binary
    shared_env_b["ATM_DAEMON_BIN"] = daemon_binary
    daemon: DaemonProcess | None = None
    injected_leak_child = maybe_inject_leaked_child()
    try:
        verify_removed_cli_flags_stay_rejected(root, shared_env_a, shared_a.workspace_dir)
        # The replacement runtime is an explicitly managed host singleton;
        # `doctor` reports it but does not launch it. Recheck here so no process
        # can appear during the build/fixture setup window, then wait for the
        # daemon's post-bind readiness signal before querying through either
        # workspace.
        require_clean_host_daemon_state(smoke_label="shared-host smoke")
        daemon = start_shared_host_smoke_daemon(daemon_binary, shared_env_a)
        seed_shared_host_rosters(root, ((shared_a, shared_env_a), (shared_b, shared_env_b)))

        shared_doctor_a = parse_json_output(
            run_atm(root, shared_env_a, shared_a.workspace_dir, "doctor", "--json")
        )
        shared_doctor_b = parse_json_output(
            run_atm(root, shared_env_b, shared_b.workspace_dir, "doctor", "--json")
        )
        shared_pid_a = assert_replacement_runtime_status(shared_doctor_a, label="workspace A")
        shared_pid_b = assert_replacement_runtime_status(shared_doctor_b, label="workspace B")
        daemon_pids_during = count_atm_daemon_processes()

        def run_send(
            fixture_item: object,
            env_item: dict[str, str],
            body: str,
            *source_args: str,
            stdin: str | None = None,
        ) -> dict[str, object]:
            target = f"{fixture_item.recipient}@{fixture_item.team_name}"  # type: ignore[attr-defined]
            return parse_json_output(
                run_atm(
                    root,
                    env_item,
                    fixture_item.workspace_dir,  # type: ignore[attr-defined]
                    "send",
                    target,
                    *source_args or (body,),
                    "--requires-ack",
                    "--json",
                    stdin=stdin,
                )
            )

        tool_member = f"z21-tool-{unique}"
        tool_dir = shared_a.atm_home / ".claude" / "teams" / "tool"
        (tool_dir / "inboxes").mkdir(parents=True, exist_ok=True)
        (tool_dir / "config.json").write_text('{"members":[]}\n', encoding="utf-8")
        run_atm(root, shared_env_a, shared_a.workspace_dir, "teams", "add-member", "tool", tool_member, "--json")
        tool_env = shared_env_a.copy()
        tool_env["ATM_TEAM"] = "tool"
        tool_env["ATM_IDENTITY"] = tool_member
        tool_body = "tool-team-sender-proof"
        tool_send = parse_json_output(run_atm(root, tool_env, shared_a.workspace_dir, "send", f"{shared_a.recipient}@{shared_a.team_name}", tool_body, "--json"))
        tool_recipient_env = shared_env_a.copy()
        tool_recipient_env["ATM_IDENTITY"] = shared_a.recipient
        tool_read = parse_json_output(run_atm(root, tool_recipient_env, shared_a.workspace_dir, "read", "--team", shared_a.team_name, "--all", "--message-id", str(tool_send["message_id"]), "--json"))
        tool_message = tool_read.get("message", {})
        tool_sender_ok = (tool_send.get("outcome") == "sent" and isinstance(tool_message, dict)
            and tool_message.get("from") == tool_member and tool_message.get("source_team") == "tool"
            and tool_message.get("text") == tool_body)

        shared_send_a = run_send(shared_a, shared_env_a, "shared-host message from workspace A")
        shared_send_b = run_send(shared_b, shared_env_b, "shared-host message from workspace B")

        stdin_body = "stdin-body-" + ("x" * (4 * 1024 - len("stdin-body-")))
        inline_body = "inline-body-" + ("y" * 96)
        file_note = "file-body-proof"
        file_path = shared_a.workspace_dir / "af3-input.txt"
        file_path.write_text("AF3 file fixture\n", encoding="utf-8")
        invalid_stdin_send = run_atm_result(
            root,
            shared_env_a,
            shared_a.workspace_dir,
            "send",
            f"{shared_a.recipient}@{shared_a.team_name}",
            "--stdin",
            "--json",
            stdin=" \n\t ",
        )
        invalid_stdin_doctor = parse_json_output(
            run_atm(root, shared_env_a, shared_a.workspace_dir, "doctor", "--json")
        )
        invalid_stdin_pid = assert_replacement_runtime_status(
            invalid_stdin_doctor, label="workspace A after rejected input"
        )
        invalid_stdin_pids_after = count_atm_daemon_processes()
        invalid_stdin_error_text = (
            f"{invalid_stdin_send.get('stdout', '')}\n{invalid_stdin_send.get('stderr', '')}"
        )
        invalid_stdin_invariant_ok = (
            invalid_stdin_send.get("exit_code") not in (0, "timeout")
            and "message text cannot be empty" in invalid_stdin_error_text
            and shared_pid_a is not None
            and invalid_stdin_pid == shared_pid_a
            and invalid_stdin_pids_after == daemon_pids_during
            and process_is_alive(int(shared_pid_a))
        )
        shared_stdin_send = run_send(
            shared_a, shared_env_a, stdin_body, "--stdin", stdin=stdin_body
        )
        shared_inline_send = run_send(shared_a, shared_env_a, inline_body)
        shared_file_send = run_send(
            shared_a, shared_env_a, file_note, "--file", str(file_path), file_note
        )

        shared_message_id_a = str(shared_send_a["message_id"])
        shared_message_id_b = str(shared_send_b["message_id"])
        shared_stdin_message_id = str(shared_stdin_send["message_id"])
        shared_inline_message_id = str(shared_inline_send["message_id"])
        shared_file_message_id = str(shared_file_send["message_id"])

        def read_and_ack(
            fixture_item: object,
            env_item: dict[str, str],
            message_id: str,
            ack_body: str,
        ) -> dict[str, object]:
            recipient_env = env_item.copy()
            recipient_env["ATM_IDENTITY"] = fixture_item.recipient  # type: ignore[attr-defined]
            read_payload = parse_json_output(
                run_atm(
                    root,
                    recipient_env,
                    fixture_item.workspace_dir,  # type: ignore[attr-defined]
                    "read",
                    "--team",
                    fixture_item.team_name,  # type: ignore[attr-defined]
                    "--all",
                    "--message-id",
                    message_id,
                    "--json",
                )
            )
            ack_payload = parse_json_output(
                run_atm(
                    root,
                    recipient_env,
                    fixture_item.workspace_dir,  # type: ignore[attr-defined]
                    "ack",
                    message_id,
                    ack_body,
                    "--team",
                    fixture_item.team_name,  # type: ignore[attr-defined]
                    "--json",
                )
            )
            return {"read": read_payload, "ack": ack_payload}

        shared_read_ack_a = read_and_ack(
            shared_a,
            shared_env_a,
            shared_message_id_a,
            "shared-host ack A",
        )
        shared_read_ack_b = read_and_ack(
            shared_b,
            shared_env_b,
            shared_message_id_b,
            "shared-host ack B",
        )
        expected_shared_file_path = (
            shared_a.atm_home
            / ".config"
            / "atm"
            / "share"
            / shared_a.team_name
            / file_path.name
        )
        expected_file_body = (
            f"{file_note}\n\nFile reference: {expected_shared_file_path}"
        )
        shared_input_reads = [
            read_and_ack(shared_a, shared_env_a, shared_stdin_message_id, "stdin ack"),
            read_and_ack(shared_a, shared_env_a, shared_inline_message_id, "inline ack"),
            read_and_ack(shared_a, shared_env_a, shared_file_message_id, "file ack"),
        ]
        input_bodies_ok = [
            shared_input_reads[0]["read"].get("message", {}).get("text") == stdin_body,
            shared_input_reads[1]["read"].get("message", {}).get("text") == inline_body,
            shared_input_reads[2]["read"].get("message", {}).get("text") == expected_file_body,
        ]

        shared_list_a = parse_json_output(
            run_atm(
                root,
                shared_env_a,
                shared_a.workspace_dir,
                "list",
                "--team",
                shared_a.team_name,
                "--json",
            )
        )
        shared_list_b = parse_json_output(
            run_atm(
                root,
                shared_env_b,
                shared_b.workspace_dir,
                "list",
                "--team",
                shared_b.team_name,
                "--json",
            )
        )
        shared_log_snapshot_a = parse_json_output(
            run_atm(root, shared_env_a, shared_a.workspace_dir, "log", "snapshot", "--json")
        )
        shared_records_a = json.dumps(shared_list_a)
        shared_records_b = json.dumps(shared_list_b)
        shared_host_ok = (
            shared_doctor_a.get("summary", {}).get("status") == "healthy"
            and shared_doctor_b.get("summary", {}).get("status") == "healthy"
            and shared_pid_a is not None
            and shared_pid_a == shared_pid_b
            and shared_send_a.get("outcome") == "sent"
            and shared_send_b.get("outcome") == "sent"
            and shared_stdin_send.get("outcome") == "sent"
            and shared_inline_send.get("outcome") == "sent"
            and shared_file_send.get("outcome") == "sent"
            and invalid_stdin_invariant_ok
            and tool_sender_ok
            and all(input_bodies_ok)
            and shared_read_ack_a["read"].get("selected_message_id") == shared_message_id_a
            and shared_read_ack_b["read"].get("selected_message_id") == shared_message_id_b
            and shared_read_ack_a["ack"].get("message_id") == shared_message_id_a
            and shared_read_ack_b["ack"].get("message_id") == shared_message_id_b
            and shared_message_id_b not in shared_records_a
            and shared_message_id_a not in shared_records_b
            and isinstance(shared_log_snapshot_a.get("records"), list)
            and process_is_alive(int(shared_pid_a))
        )
        if shared_host_ok:
            print(
                json.dumps(
                    {
                        "status": "passed",
                        "note": "two workspaces with one shared ATM_HOME daemon/database/log root handled raw CLI send/read/ack traffic without cross-workspace leakage; invalid stdin failed locally without changing daemon PID set",
                        "tool_sender_ok": tool_sender_ok,
                        "daemon_pids_before": daemon_pids_before,
                        "daemon_pids_during": daemon_pids_during,
                    }
                )
            )
            return 0

        print(
            json.dumps(
                {
                    "status": "failed",
                    "doctor_a": shared_doctor_a,
                    "doctor_b": shared_doctor_b,
                    "tool_send": tool_send,
                    "tool_read": tool_read,
                    "tool_sender_ok": tool_sender_ok,
                    "send_a": shared_send_a,
                    "send_b": shared_send_b,
                    "invalid_stdin_send": invalid_stdin_send,
                    "invalid_stdin_doctor": invalid_stdin_doctor,
                    "shared_stdin_send": shared_stdin_send,
                    "shared_inline_send": shared_inline_send,
                    "shared_file_send": shared_file_send,
                    "shared_input_reads": shared_input_reads,
                    "expected_shared_file_path": str(expected_shared_file_path),
                    "expected_file_body": expected_file_body,
                    "input_bodies_ok": input_bodies_ok,
                    "read_ack_a": shared_read_ack_a,
                    "read_ack_b": shared_read_ack_b,
                    "list_a": shared_list_a,
                    "list_b": shared_list_b,
                    "log_snapshot_a": shared_log_snapshot_a,
                    "daemon_pids_before": daemon_pids_before,
                    "daemon_pids_during": daemon_pids_during,
                },
                indent=2,
            )
        )
        return 1
    finally:
        try:
            stop_owned_daemon(daemon)
        finally:
            try:
                daemon_pids_after = count_atm_daemon_processes()
                if injected_leak_child is not None and injected_leak_child.poll() is None:
                    injected_leak_child.terminate()
                    injected_leak_child.wait(timeout=5)
                    raise RuntimeError("shared-host smoke leak fault injection detected a surviving child process")
                assert_no_process_leak(daemon_pids_before, daemon_pids_after, smoke_label="shared-host smoke")
            finally:
                shutil.rmtree(shared_host_fixture_pair.root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
