//! Initialize the same SQLite schema used by the production backend.
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: schema_docs DATABASE")?;
    atm_storage_rusqlite::SqliteStorageBackend::new(path)?;
    Ok(())
}
