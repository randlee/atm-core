//! Regression coverage for retained CLI command-error messages.

use std::process::{Command, Output, Stdio};
use std::time::Instant;

fn bounded_output(command: &mut Command) -> Output {
    let capture = tempfile::tempdir().expect("capture directory");
    let stdout_path = capture.path().join("stdout");
    let stderr_path = capture.path().join("stderr");
    let mut child = command
        .stdout(Stdio::from(
            std::fs::File::create(&stdout_path).expect("stdout file"),
        ))
        .stderr(Stdio::from(
            std::fs::File::create(&stderr_path).expect("stderr file"),
        ))
        .spawn()
        .expect("spawn CLI");
    // Reserve part of the single failure-only budget for kill and reap.
    let start = Instant::now();
    let deadline = start + atm_core::test_support::HANG_GUARD;
    let kill_at = start + atm_core::test_support::HANG_GUARD / 2;
    let mut expired = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for CLI") {
            break Some(status);
        }
        let now = Instant::now();
        if !expired && now >= kill_at {
            expired = true;
            let _ = child.kill();
        }
        if now >= deadline {
            break None;
        }
        std::hint::spin_loop();
    };
    let stdout = std::fs::read(stdout_path).expect("read stdout");
    let stderr = std::fs::read(stderr_path).expect("read stderr");
    assert!(
        !expired && status.is_some(),
        "CLI hang guard expired (reaped: {}); stdout: {}\nstderr: {}",
        status.is_some(),
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    Output {
        status: status.expect("successful reap"),
        stdout,
        stderr,
    }
}

use serde_json::Value;

#[test]
fn invalid_message_id_persists_code_and_stderr_message() {
    let fixture = tempfile::tempdir().expect("temporary ATM environment");
    let log_dir = fixture.path().join("logs");
    let output = Command::new(env!("CARGO_BIN_EXE_atm"))
        .args(["ack", "localhost", "received"])
        .env("ATM_HOME", fixture.path())
        .env("ATM_CONFIG_HOME", fixture.path().join("config"))
        .env("ATM_LOG_DIR", &log_dir)
        .env("ATM_TEAMS_DIR", fixture.path().join("teams"))
        .env("ATM_IDENTITY", "sender-a")
        .env("ATM_TEAM", "test-team")
        .output()
        .expect("run atm ack");

    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid message id: localhost"), "{stderr}");

    let log = std::fs::read_to_string(log_dir.join("atm.log.jsonl")).expect("retained log");
    let event = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("JSON log event"))
        .find(|event| event["fields"]["code"] == "ATM_MESSAGE_VALIDATION_FAILED")
        .expect("command validation error event");

    assert_eq!(
        event["message"].as_str(),
        Some(stderr.trim_end()),
        "persisted event must retain the same authoritative text as stderr: {event}"
    );
    assert_eq!(event["fields"]["code"], "ATM_MESSAGE_VALIDATION_FAILED");
}

#[test]
fn command_succeeds_and_warns_once_for_retired_hooks() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join(".atm.toml");
    std::fs::write(&config, "[[atm.post_send_hooks]]\ncommand = [\"hook\"]\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_atm"));
    command
        .arg("help")
        .current_dir(root.path())
        .env("ATM_HOME", root.path())
        .env("ATM_CONFIG_HOME", root.path().join("config"))
        .env("ATM_LOG_DIR", root.path().join("logs"));
    let output = bounded_output(&mut command);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&config.display().to_string()), "{stderr}");
    assert_eq!(
        stderr
            .matches("ATM_CONFIG_RETIRED_LEGACY_HOOK_KEYS")
            .count(),
        1,
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("[[atm.post_send_hooks]]").count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr.contains("ignored") && stderr.contains("remove"),
        "{stderr}"
    );
}
