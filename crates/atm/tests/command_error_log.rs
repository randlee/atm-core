//! Regression coverage for retained CLI command-error messages.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::Instant;

fn bounded_output(command: &mut Command) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn CLI");
    let mut stdout = child.stdout.take().expect("stdout");
    let mut stderr = child.stderr.take().expect("stderr");
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).expect("read stdout");
        bytes
    });
    let err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).expect("read stderr");
        bytes
    });
    let deadline = Instant::now() + atm_core::test_support::HANG_GUARD;
    let (status, expired) = loop {
        if let Some(status) = child.try_wait().expect("wait for CLI") {
            break (status, false);
        }
        if Instant::now() >= deadline {
            child.kill().expect("kill stuck CLI");
            break (child.wait().expect("reap stuck CLI"), true);
        }
        std::hint::spin_loop();
    };
    let stdout = out.join().expect("stdout reader");
    let stderr = err.join().expect("stderr reader");
    assert!(
        !expired,
        "CLI hang guard expired; stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    Output {
        status,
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
