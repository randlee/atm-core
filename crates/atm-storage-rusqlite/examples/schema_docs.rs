//! Initialize the same SQLite schema used by the production backend.
use std::error::Error;
use std::path::PathBuf;

use atm_storage::StorageFactory;

fn main() -> Result<(), Box<dyn Error>> {
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("usage: schema_docs DIR/mail.db")?,
    );
    if path.file_name() != Some("mail.db".as_ref()) {
        return Err("schema_docs writes the production database name: pass DIR/mail.db".into());
    }
    let root = path.parent().ok_or("usage: schema_docs DIR/mail.db")?;
    atm_storage_rusqlite::SqliteStorageFactory::host_scoped().open(root)?;
    Ok(())
}
