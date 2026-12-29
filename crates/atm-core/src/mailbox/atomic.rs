use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use sc_error::Error;

pub fn append_jsonl_record<T: serde::Serialize>(path: &Path, record: &T) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(record).map_err(atm_error::json_error)?;
    bytes.push(b'\n');

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| {
            atm_error::from_code_with_defaults(
                atm_error::ATM_MAILBOX_WRITE_FAILED,
                format!(
                    "failed to open mailbox file {} for append: {error}",
                    path.display()
                ),
            )
        })?;
    file.write_all(&bytes).map_err(|error| {
        atm_error::from_code_with_defaults(
            atm_error::ATM_MAILBOX_WRITE_FAILED,
            format!(
                "failed to append mailbox record {}: {error}",
                path.display()
            ),
        )
    })?;
    file.sync_data().map_err(|error| {
        atm_error::from_code_with_defaults(
            atm_error::ATM_MAILBOX_WRITE_FAILED,
            format!(
                "failed to sync appended mailbox record {}: {error}",
                path.display()
            ),
        )
    })
}
