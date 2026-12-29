use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::json;
use tracing::warn;

use super::BackupOutcome;
use crate::persistence;
use atm_storage::RosterStore;
use sc_error::Error;

pub(super) fn backup_team_from_roster_store(
    roster_store: &dyn RosterStore,
    request: super::BackupRequest,
) -> Result<BackupOutcome, Error> {
    let team_dir = crate::home::team_dir_from_home(&request.home_dir, &request.team)?;

    let backup_dir = backup_root_from_home(&request.home_dir, &request.team)?.join(timestamp_dir());
    fs::create_dir_all(backup_dir.join("inboxes")).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to create backup directory {}: {error}",
            backup_dir.display()
        ))
    })?;

    let mut skipped_entries = 0;
    copy_regular_files(
        &team_dir.join("inboxes"),
        &backup_dir.join("inboxes"),
        |name| !name.starts_with('.') && !name.ends_with(".lock"),
        &mut skipped_entries,
    )?;
    copy_regular_files(
        &tasks_dir_from_home(&request.home_dir, &request.team)?,
        &backup_dir.join("tasks"),
        |name| name == ".highwatermark" || name.ends_with(".json"),
        &mut skipped_entries,
    )?;
    write_roster_audit_snapshot(&backup_dir, roster_store, &request.team)?;

    Ok(BackupOutcome {
        action: "backup",
        team: request.team,
        backup_path: backup_dir,
        skipped_entries,
    })
}

pub(super) fn ensure_inbox_exists(inbox_path: &Path) -> Result<bool, Error> {
    if inbox_path.exists() {
        return Ok(false);
    }

    if let Some(parent) = inbox_path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            atm_error::atm_mailbox_write_failed(format!(
                "failed to create inbox directory {}: {error}",
                parent.display()
            ))
        })?;
    }

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(inbox_path)
        .map_err(|error| {
            atm_error::atm_mailbox_write_failed(format!(
                "failed to create inbox {}: {error}",
                inbox_path.display()
            ))
        })?;
    Ok(true)
}

pub(super) fn backup_root_from_home(
    home_dir: &Path,
    team: &crate::types::TeamName,
) -> Result<PathBuf, Error> {
    Ok(teams_root_from_home(home_dir, team)?
        .join(".backups")
        .join(team.as_str()))
}

pub(super) fn tasks_dir_from_home(
    home_dir: &Path,
    team: &crate::types::TeamName,
) -> Result<PathBuf, Error> {
    Ok(home_dir.join(".claude").join("tasks").join(team.as_str()))
}

fn teams_root_from_home(home_dir: &Path, team: &crate::types::TeamName) -> Result<PathBuf, Error> {
    let mut path = crate::home::team_dir_from_home(home_dir, team)?;
    path.pop();
    Ok(path)
}

fn timestamp_dir() -> String {
    let now = Utc::now();
    format!(
        "{}{:09}Z",
        now.format("%Y%m%dT%H%M%S"),
        now.timestamp_subsec_nanos()
    )
}

fn write_roster_audit_snapshot(
    backup_dir: &Path,
    roster_store: &dyn RosterStore,
    team: &crate::types::TeamName,
) -> Result<(), Error> {
    let roster = super::projection::load_team_roster(roster_store, team)?;
    let bytes = serde_json::to_vec_pretty(&json!({
        "team": team,
        "members": roster,
    }))
    .map_err(atm_error::json_error)?;
    persistence::atomic_write_bytes(
        &backup_dir.join("atm-roster.json"),
        &bytes,
        atm_error::ATM_FILE_POLICY_REJECTED,
        "ATM roster backup snapshot",
        "Check backup directory permissions and retry the backup.",
    )
}

pub(super) fn read_directory(
    path: &Path,
    skipped: &mut usize,
    on_error: impl FnOnce(std::io::Error) -> Error,
) -> Result<Vec<fs::DirEntry>, Error> {
    let entries = fs::read_dir(path).map_err(on_error)?;
    #[cfg(test)]
    let entries = {
        let inject = ENTRY_ERROR.with(|state| {
            let mut state = state.borrow_mut();
            match state.as_mut() {
                Some((directory, name, scans)) if directory == path && *scans == 0 => {
                    Some(name.clone())
                }
                Some((directory, _, scans)) if directory == path => {
                    *scans -= 1;
                    None
                }
                _ => None,
            }
        });
        entries.map(move |entry| match (entry, &inject) {
            (Ok(entry), Some(name)) if entry.file_name() == *name => {
                ENTRY_ERROR.with(|state| *state.borrow_mut() = None);
                Err(std::io::Error::other("controlled directory entry failure"))
            }
            (entry, _) => entry,
        })
    };
    Ok(readable_entries(entries, path, skipped))
}

#[cfg(test)]
thread_local! {
    static ENTRY_ERROR: std::cell::RefCell<Option<(PathBuf, std::ffi::OsString, usize)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn fail_entry_after_scans(directory: PathBuf, name: std::ffi::OsString, scans: usize) {
    ENTRY_ERROR.with(|state| *state.borrow_mut() = Some((directory, name, scans)));
}

fn readable_entries<T>(
    entries: impl IntoIterator<Item = std::io::Result<T>>,
    path: &Path,
    skipped: &mut usize,
) -> Vec<T> {
    entries
        .into_iter()
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(error) => {
                *skipped += 1;
                warn!(directory = %path.display(), %error, "skipping unreadable directory entry");
                None
            }
        })
        .collect()
}

pub(super) fn copy_regular_files<F>(
    src: &Path,
    dst: &Path,
    include: F,
    skipped: &mut usize,
) -> Result<Vec<PathBuf>, Error>
where
    F: Fn(&str) -> bool,
{
    if !src.exists() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(dst).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to create destination directory {}: {error}",
            dst.display()
        ))
    })?;
    let mut entries = read_directory(src, skipped, |error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to read source directory {}: {error}",
            src.display()
        ))
    })?
    .into_iter()
    .filter(|entry| entry.path().is_file() && include(&entry.file_name().to_string_lossy()))
    .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());

    let mut copied = Vec::with_capacity(entries.len());
    for entry in entries {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        fs::copy(&from, &to).map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to copy {} to {}: {error}",
                from.display(),
                to.display()
            ))
        })?;
        copied.push(to);
    }

    Ok(copied)
}

#[cfg(test)]
mod entry_tests {
    #[test]
    fn unreadable_entries_are_counted_and_other_entries_are_retained() {
        let entries = vec![
            Ok(1),
            Err(std::io::Error::other("injected entry error")),
            Ok(2),
        ];
        let mut skipped = 0;
        let readable =
            super::readable_entries(entries, std::path::Path::new("backup"), &mut skipped);
        assert_eq!(readable, vec![1, 2]);
        assert_eq!(skipped, 1);
    }
}
