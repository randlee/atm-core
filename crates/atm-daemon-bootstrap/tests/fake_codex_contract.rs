//! Pins the `fake-codex` test binary's contract. It also makes cargo build the
//! binary for every `cargo test -p atm-daemon-bootstrap`, which the unit tests
//! of the direct-session emitters rely on.

use std::process::Command;

fn run(mode: &str, record: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_fake-codex"))
        .args(["queue", "--thread", "t", "--message", "hello world"])
        .env("FAKE_CODEX_MODE", mode)
        .env("FAKE_CODEX_RECORD", record)
        .output()
        .expect("run fake-codex")
}

#[test]
fn ok_mode_records_argv_and_succeeds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let record = dir.path().join("argv.txt");
    let output = run("ok", &record);
    assert!(output.status.success());
    let recorded = std::fs::read_to_string(&record).expect("record");
    assert!(recorded.starts_with("queue\n--thread\nt\n--message\nhello world\npid="));
}

#[test]
fn stale_mode_reports_no_rollout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = run("stale", &dir.path().join("argv.txt"));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "no rollout found\n"
    );
}
