use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mode = std::env::var("FAKE_CODEX_MODE")?;
    let path = std::env::var_os("FAKE_CODEX_RECORD").ok_or("FAKE_CODEX_RECORD is missing")?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut record = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    serde_json::to_writer(&mut record, &args)?;
    record.write_all(b"\n")?;
    drop(record);

    Ok(match mode.as_str() {
        "ok" => ExitCode::SUCCESS,
        "stale" => {
            eprintln!("no rollout found");
            ExitCode::from(1)
        }
        "unknown" => ExitCode::from(2),
        "hang" | "enqueued-hang" => {
            eprintln!("fake-codex-ready");
            let mut byte = [0];
            std::io::stdin().read_exact(&mut byte)?;
            ExitCode::SUCCESS
        }
        other => return Err(format!("unknown FAKE_CODEX_MODE: {other}").into()),
    })
}
