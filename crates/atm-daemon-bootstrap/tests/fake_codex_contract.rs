use std::process::{Command, Stdio};

#[test]
fn fake_codex_records_argv_for_ok_and_stale_modes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("argv.jsonl");
    let args = ["queue", "--thread", "test-thread", "--message=--resume x"];
    for (mode, status, stderr) in [("ok", 0, ""), ("stale", 1, "no rollout found\n")] {
        let child = Command::new(env!("CARGO_BIN_EXE_fake-codex"))
            .args(args)
            .env("FAKE_CODEX_MODE", mode)
            .env("FAKE_CODEX_RECORD", &path)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(status));
        assert_eq!(
            String::from_utf8(child.stderr)
                .unwrap()
                .replace("\r\n", "\n"),
            stderr
        );
    }
    let records: Vec<Vec<String>> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records, [args, args]);
}
