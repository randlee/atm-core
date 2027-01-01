//! Test-only stand-in for the `codex` CLI used by the direct-session tests.
//!
//! Appends its argv (one item per line) to the file named by
//! `FAKE_CODEX_RECORD`, then behaves per `FAKE_CODEX_MODE`:
//! `ok` exits 0, `stale` prints `no rollout found` on stderr and exits 1,
//! `hang` blocks reading stdin until it is killed.

use std::io::{Read, Write};

fn main() {
    if let Some(record) = std::env::var_os("FAKE_CODEX_RECORD") {
        let mut text = String::new();
        for argument in std::env::args().skip(1) {
            text.push_str(&argument);
            text.push('\n');
        }
        text.push_str(&format!("pid={}\n", std::process::id()));
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(record)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .expect("record argv");
    }
    match std::env::var("FAKE_CODEX_MODE").as_deref() {
        Ok("stale") => {
            eprintln!("no rollout found");
            std::process::exit(1);
        }
        Ok("hang") => {
            let mut sink = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut sink);
        }
        _ => {}
    }
}
