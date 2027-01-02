use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use std::fs::TryLockError;
use tracing::warn;

use crate::home;
use crate::persistence;
use crate::roles::ROLE_TEAM_LEAD;
use atm_storage::RosterStore;
use sc_error::Error;

use super::{RestoreOutcome, RestorePlan, RestoreRequest, RestoreResult};

struct RestoreExecutionPlan {
    team_dir: PathBuf,
    backup_dir: PathBuf,
    members_to_restore: Vec<crate::types::AgentName>,
    inboxes_to_restore: Vec<String>,
    tasks_to_restore: usize,
    skipped_entries: usize,
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct RestoreFaults<'a> {
    fail_inbox_stage: bool,
    fail_marker_remove: bool,
    on_inbox_failure: Option<&'a dyn Fn()>,
}

pub(super) fn restore_team_with_roster_store(
    roster_store: &dyn RosterStore,
    request: RestoreRequest,
) -> Result<RestoreResult, Error> {
    restore_team_with_faults(
        roster_store,
        request,
        #[cfg(test)]
        RestoreFaults::default(),
    )
}

fn restore_team_with_faults(
    roster_store: &dyn RosterStore,
    request: RestoreRequest,
    #[cfg(test)] faults: RestoreFaults,
) -> Result<RestoreResult, Error> {
    let plan = build_restore_execution_plan(roster_store, &request)?;

    if request.dry_run {
        return Ok(build_restore_dry_run(&request.team, &plan));
    }

    fs::create_dir_all(&plan.team_dir).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "cannot create restore team directory {}: {error}",
            plan.team_dir.display()
        ))
    })?;
    let lock_path = plan.team_dir.join(".restore.lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "cannot open restore ownership lock {}: {error}; check team directory permissions",
                lock_path.display()
            ))
        })?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(atm_error::atm_file_policy_rejected(format!(
                "restore already active for {}; retry after it finishes",
                request.team
            )));
        }
        Err(TryLockError::Error(error)) => {
            return Err(atm_error::atm_file_policy_rejected(format!(
                "cannot acquire restore ownership lock {}: {error}; check filesystem locking",
                lock_path.display()
            )));
        }
    }
    let _ownership = lock;
    prepare_restore_workspace(&plan.team_dir, &plan.backup_dir)?;
    let outcome = match apply_restore_execution_plan(
        &request,
        &plan,
        #[cfg(test)]
        faults,
    ) {
        Ok(outcome) => outcome,
        Err(error) => return restore_with_cleanup_failure(&request.team, &plan.team_dir, error),
    };

    for member in &plan.members_to_restore {
        if let Err(error) = roster_store.set_harness_session(&request.team, member, None) {
            return restore_with_cleanup_failure(&request.team, &plan.team_dir, error);
        }
    }

    let marker_cleanup_error = clear_restore_marker(
        &plan.team_dir,
        #[cfg(test)]
        faults,
    )
    .err();
    cleanup_restore_workspace(&plan.team_dir)?;
    if let Some(error) = marker_cleanup_error {
        warn!(
            code = %atm_error::ATM_WARNING_RESTORE_IN_PROGRESS,
            error = %atm_error::render(&error),
            team = %request.team,
            "restore completed but the stale restore marker could not be removed"
        );
    }

    Ok(RestoreResult::Applied(outcome))
}

fn build_restore_execution_plan(
    roster_store: &dyn RosterStore,
    request: &RestoreRequest,
) -> Result<RestoreExecutionPlan, Error> {
    let team_dir = home::team_dir_from_home(&request.home_dir, &request.team)?;
    let canonical_roster = super::projection::load_team_roster(roster_store, &request.team)?;
    if canonical_roster.is_empty() {
        return Err(atm_error::atm_team_not_found(&request.team));
    }

    let mut skipped_entries = 0;
    let backup_dir = locate_backup_dir(
        &request.home_dir,
        &request.team,
        request.from.as_deref(),
        &mut skipped_entries,
    )?;
    let members_to_restore = canonical_roster
        .iter()
        .filter(|member| member.agent_name != ROLE_TEAM_LEAD)
        .map(|member| member.agent_name.clone())
        .collect::<Vec<_>>();
    let inboxes_to_restore =
        filter_restore_inboxes(&backup_dir, &members_to_restore, &mut skipped_entries)?;
    let tasks_to_restore = numeric_task_ids(&backup_dir.join("tasks"), &mut skipped_entries)?.len();

    Ok(RestoreExecutionPlan {
        team_dir,
        backup_dir,
        members_to_restore,
        inboxes_to_restore,
        tasks_to_restore,
        skipped_entries,
    })
}

fn filter_restore_inboxes(
    backup_dir: &Path,
    members_to_restore: &[crate::types::AgentName],
    skipped: &mut usize,
) -> Result<Vec<String>, Error> {
    let members_to_restore_set = members_to_restore.iter().cloned().collect::<BTreeSet<_>>();
    let mut inboxes_to_restore = list_backup_inboxes(backup_dir, skipped)?;
    inboxes_to_restore.retain(|name| {
        name.strip_suffix(".json").is_some_and(|member| {
            members_to_restore_set
                .iter()
                .any(|restored_member| restored_member.as_str() == member)
        })
    });
    Ok(inboxes_to_restore)
}

fn build_restore_dry_run(
    team: &crate::types::TeamName,
    plan: &RestoreExecutionPlan,
) -> RestoreResult {
    RestoreResult::DryRun(RestorePlan {
        action: "restore",
        team: team.clone(),
        backup_path: plan.backup_dir.clone(),
        dry_run: true,
        would_restore_members: plan
            .members_to_restore
            .iter()
            .cloned()
            .map(crate::types::AgentName::from_validated)
            .collect(),
        would_restore_inboxes: plan.inboxes_to_restore.clone(),
        would_restore_tasks: plan.tasks_to_restore,
        skipped_entries: plan.skipped_entries,
    })
}

fn apply_restore_execution_plan(
    request: &RestoreRequest,
    plan: &RestoreExecutionPlan,
    #[cfg(test)] faults: RestoreFaults,
) -> Result<RestoreOutcome, Error> {
    apply_restored_inboxes(
        &plan.team_dir,
        &plan.backup_dir,
        &plan.inboxes_to_restore,
        #[cfg(test)]
        faults,
    )?;

    let tasks_dir = super::filesystem::tasks_dir_from_home(&request.home_dir, &request.team)?;
    let mut skipped_entries = plan.skipped_entries;
    let tasks_restored = restore_task_bucket(
        &plan.backup_dir.join("tasks"),
        &tasks_dir,
        &mut skipped_entries,
    )?;

    Ok(RestoreOutcome {
        action: "restore",
        team: request.team.clone(),
        backup_path: plan.backup_dir.clone(),
        members_restored: plan.members_to_restore.len(),
        inboxes_restored: plan.inboxes_to_restore.len(),
        tasks_restored,
        skipped_entries,
    })
}

fn restore_with_cleanup_failure(
    team: &crate::types::TeamName,
    team_dir: &Path,
    error: Error,
) -> Result<RestoreResult, Error> {
    if let Err(cleanup_error) = cleanup_restore_workspace(team_dir) {
        warn!(
            team = %team,
            cleanup_error = %atm_error::render(&cleanup_error),
            "restore failed and cleanup of the restore staging directory also failed"
        );
    }
    Err(error)
}

fn locate_backup_dir(
    home_dir: &Path,
    team: &crate::types::TeamName,
    explicit: Option<&Path>,
    skipped: &mut usize,
) -> Result<PathBuf, Error> {
    if let Some(path) = explicit {
        if !path.is_dir() {
            return Err(atm_error::atm_config_team_missing(format!(
                "backup directory not found: {}",
                path.display()
            )));
        }
        return Ok(path.to_path_buf());
    }

    let root = super::filesystem::backup_root_from_home(home_dir, team)?;
    if !root.exists() {
        return Err(atm_error::atm_config_team_missing(format!(
            "no backup found for team '{}'",
            team
        )));
    }
    let mut entries = super::filesystem::read_directory(&root, skipped, |error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to read backup directory {}: {error}",
            root.display()
        ))
    })?
    .into_iter()
    .map(|entry| entry.path())
    .filter(|path| path.is_dir())
    .collect::<Vec<_>>();
    entries.sort();
    entries.pop().ok_or_else(|| {
        atm_error::atm_config_team_missing(format!("no backup found for team '{}'", team))
    })
}

fn list_backup_inboxes(backup_dir: &Path, skipped: &mut usize) -> Result<Vec<String>, Error> {
    let inbox_dir = backup_dir.join("inboxes");
    if !inbox_dir.exists() {
        return Ok(Vec::new());
    }

    let mut names = super::filesystem::read_directory(&inbox_dir, skipped, |error| {
        atm_error::atm_mailbox_read_failed(format!(
            "failed to read backup inbox directory {}: {error}",
            inbox_dir.display()
        ))
    })?
    .into_iter()
    .filter(|entry| entry.path().is_file())
    .map(|entry| entry.file_name().to_string_lossy().to_string())
    .collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

fn numeric_task_id(path: &Path) -> Option<u64> {
    if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return None;
    }
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse::<u64>().ok())
}

fn numeric_task_ids(tasks_dir: &Path, skipped: &mut usize) -> Result<Vec<u64>, Error> {
    if !tasks_dir.exists() {
        return Ok(Vec::new());
    }
    Ok(
        super::filesystem::read_directory(tasks_dir, skipped, |error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to read task directory {}: {error}",
                tasks_dir.display()
            ))
        })?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter_map(|path| numeric_task_id(&path))
        .collect(),
    )
}

fn restore_task_bucket(src: &Path, dst: &Path, skipped: &mut usize) -> Result<usize, Error> {
    if !src.exists() {
        fs::create_dir_all(dst).map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to create task directory {}: {error}",
                dst.display()
            ))
        })?;
        recompute_highwatermark(dst, skipped)?;
        return Ok(0);
    }

    let staging = dst.with_file_name(format!(
        ".{}.restore.{}",
        dst.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("tasks"),
        std::process::id()
    ));
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to clear task staging directory {}: {error}",
                staging.display()
            ))
        })?;
    }
    let copied = super::filesystem::copy_regular_files(
        src,
        &staging,
        |name| name == ".highwatermark" || name.ends_with(".json"),
        skipped,
    )?;

    let copied_task_ids = copied
        .iter()
        .filter_map(|path| numeric_task_id(path))
        .collect::<Vec<_>>();
    let copied_count = copied_task_ids.len();
    let max_id = copied_task_ids
        .into_iter()
        .filter_map(|id| usize::try_from(id).ok())
        .max()
        .unwrap_or(0);
    if dst.exists() {
        fs::remove_dir_all(dst).map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to clear existing task directory {}: {error}",
                dst.display()
            ))
        })?;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to create task parent directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    fs::rename(&staging, dst).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to install restored task directory {}: {error}",
            dst.display()
        ))
    })?;
    write_highwatermark(dst, max_id)?;
    Ok(copied_count)
}

fn recompute_highwatermark(tasks_dir: &Path, skipped: &mut usize) -> Result<usize, Error> {
    fs::create_dir_all(tasks_dir).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to create task directory {}: {error}",
            tasks_dir.display()
        ))
    })?;

    let skipped_before = *skipped;
    let max_id = numeric_task_ids(tasks_dir, skipped)?
        .into_iter()
        .filter_map(|id| usize::try_from(id).ok())
        .max()
        .unwrap_or(0);
    if *skipped > skipped_before {
        return Err(atm_error::atm_file_policy_rejected(format!(
            "skipped unreadable task entries in {}; refusing to recompute the highwatermark",
            tasks_dir.display()
        )));
    }

    write_highwatermark(tasks_dir, max_id)
}

fn write_highwatermark(tasks_dir: &Path, max_id: usize) -> Result<usize, Error> {
    persistence::atomic_write_string(
        &tasks_dir.join(".highwatermark"),
        &format!("{max_id}\n"),
        atm_error::ATM_FILE_POLICY_REJECTED,
        "task highwatermark",
        "Check task directory permissions and rerun the restore.",
    )?;
    Ok(max_id)
}

fn restore_marker_path(team_dir: &Path) -> PathBuf {
    team_dir.join(".restore-in-progress")
}

fn restore_staging_dir(team_dir: &Path) -> PathBuf {
    team_dir.join(".restore-staging")
}

pub(super) fn prepare_restore_workspace(team_dir: &Path, backup_dir: &Path) -> Result<(), Error> {
    let staging_root = restore_staging_dir(team_dir);
    if staging_root.exists() {
        warn!(path = %staging_root.display(), "removing stale restore staging directory");
        fs::remove_dir_all(&staging_root).map_err(|error| {
            atm_error::atm_file_policy_rejected(format!(
                "failed to remove stale restore staging directory {}: {error}",
                staging_root.display()
            ))
        })?;
    }
    write_restore_marker(team_dir, backup_dir)
}

pub(super) fn cleanup_restore_workspace(team_dir: &Path) -> Result<(), Error> {
    let staging_root = restore_staging_dir(team_dir);
    if !staging_root.exists() {
        return Ok(());
    }

    fs::remove_dir_all(&staging_root).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to remove restore staging directory {}: {error}",
            staging_root.display()
        ))
    })
}

fn apply_restored_inboxes(
    team_dir: &Path,
    backup_dir: &Path,
    inboxes_to_restore: &[String],
    #[cfg(test)] faults: RestoreFaults,
) -> Result<(), Error> {
    let inboxes_dir = team_dir.join("inboxes");
    fs::create_dir_all(&inboxes_dir).map_err(|error| {
        atm_error::atm_mailbox_write_failed(format!(
            "failed to create inbox directory {}: {error}",
            inboxes_dir.display()
        ))
    })?;
    let inbox_staging_dir = restore_staging_dir(team_dir).join("inboxes");
    fs::create_dir_all(&inbox_staging_dir).map_err(|error| {
        atm_error::atm_mailbox_write_failed(format!(
            "failed to create inbox restore staging directory {}: {error}",
            inbox_staging_dir.display()
        ))
    })?;
    for inbox_name in inboxes_to_restore {
        let from = backup_dir.join("inboxes").join(inbox_name);
        let staged = inbox_staging_dir.join(inbox_name);
        #[cfg(test)]
        if faults.fail_inbox_stage {
            if let Some(on_failure) = faults.on_inbox_failure {
                on_failure();
            }
            return Err(atm_error::atm_mailbox_write_failed(format!(
                "forced inbox staging failure for {}",
                staged.display()
            )));
        }
        fs::copy(&from, &staged).map_err(|error| {
            atm_error::atm_mailbox_write_failed(format!(
                "failed to stage restored inbox {} from {}: {error}",
                staged.display(),
                from.display()
            ))
        })?;
    }
    for inbox_name in inboxes_to_restore {
        let staged = inbox_staging_dir.join(inbox_name);
        let to = inboxes_dir.join(inbox_name);
        fs::rename(&staged, &to).map_err(|error| {
            atm_error::atm_mailbox_write_failed(format!(
                "failed to install restored inbox {} from {}: {error}",
                to.display(),
                staged.display()
            ))
        })?;
    }
    Ok(())
}

fn write_restore_marker(team_dir: &Path, backup_dir: &Path) -> Result<(), Error> {
    let marker = restore_marker_path(team_dir);
    let payload = serde_json::json!({
        "backup_path": backup_dir,
        "pid": std::process::id(),
        "timestamp": Utc::now().to_rfc3339(),
    });
    let bytes = serde_json::to_vec_pretty(&payload).map_err(atm_error::json_error)?;
    persistence::atomic_write_bytes(
        &marker,
        &bytes,
        atm_error::ATM_FILE_POLICY_REJECTED,
        "restore marker",
        "Check team directory permissions and rerun `atm teams restore`.",
    )
}

fn clear_restore_marker(team_dir: &Path, #[cfg(test)] faults: RestoreFaults) -> Result<(), Error> {
    let marker = restore_marker_path(team_dir);
    if !marker.exists() {
        return Ok(());
    }

    #[cfg(test)]
    if faults.fail_marker_remove {
        return Err(atm_error::atm_file_policy_rejected(format!(
            "failed to remove restore marker {}: forced test failure",
            marker.display()
        )));
    }

    fs::remove_file(&marker).map_err(|error| {
        atm_error::atm_file_policy_rejected(format!(
            "failed to remove restore marker {}: {error}",
            marker.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;

    use chrono::Utc;
    use serde_json::json;
    use serial_test::serial;
    use tempfile::tempdir;

    use super::{
        RestoreFaults, clear_restore_marker, prepare_restore_workspace, recompute_highwatermark,
        restore_marker_path, restore_staging_dir, restore_task_bucket, restore_team_with_faults,
        restore_team_with_roster_store,
    };
    use crate::boundary::{RosterEntry, RosterHarness, RosterMemberKind};
    use crate::roles::ROLE_TEAM_LEAD;
    use crate::schema::TeamConfig;
    use crate::team_admin::{RestoreRequest, RestoreResult};
    use crate::test_support::{TEST_RECIPIENT, TEST_SENDER, TEST_TEAM};
    use crate::types::{AgentName, TeamName};
    use atm_storage::RosterStore;
    use sc_error::Error;

    #[derive(Default)]
    struct RecordingRosterStore {
        teams: Mutex<BTreeMap<TeamName, Vec<RosterEntry>>>,
        restore_root: Option<std::path::PathBuf>,
        cleared_members: Mutex<Vec<AgentName>>,
    }

    impl RecordingRosterStore {
        fn seed_team(&self, team: &str, members: Vec<RosterEntry>) {
            self.teams
                .lock()
                .expect("roster store lock")
                .insert(team.parse().expect("team"), members);
        }
    }

    impl atm_storage::contract::sealed::Sealed for RecordingRosterStore {}

    impl RosterStore for RecordingRosterStore {
        fn load_roster(&self, team: &TeamName) -> Result<atm_storage::RosterSnapshot, Error> {
            Ok(atm_storage::RosterSnapshot {
                team_name: team.clone(),
                members: self
                    .teams
                    .lock()
                    .expect("roster store lock")
                    .get(team)
                    .cloned()
                    .unwrap_or_default(),
                refreshed_at: None,
            })
        }
        fn save_roster(
            &self,
            roster: &atm_storage::RosterSnapshot,
        ) -> Result<atm_storage::contract::StoredHarnessSessions, Error> {
            self.teams
                .lock()
                .expect("roster store lock")
                .insert(roster.team_name.clone(), roster.members.clone());
            Ok(Default::default())
        }

        fn set_harness_session(
            &self,
            team: &atm_storage::TeamName,
            member: &atm_storage::AgentName,
            registration: Option<atm_storage::contract::HarnessSessionRegistration>,
        ) -> Result<bool, Error> {
            if let Some(root) = &self.restore_root {
                assert!(registration.is_none());
                let team_dir = crate::home::team_dir_from_home(root, team).unwrap();
                let inbox = team_dir.join("inboxes").join(format!("{member}.json"));
                assert!(fs::read_to_string(inbox).unwrap().contains("restored "));
                let task_dir = super::super::filesystem::tasks_dir_from_home(root, team).unwrap();
                let restored_task: serde_json::Value =
                    serde_json::from_slice(&fs::read(task_dir.join("80.json")).unwrap()).unwrap();
                assert_eq!(restored_task["id"], "80");
                self.cleared_members.lock().unwrap().push(member.clone());
            }
            let mut teams = self.teams.lock().expect("roster store lock");
            if let Some(entry) = teams
                .get_mut(team)
                .and_then(|members| members.iter_mut().find(|entry| entry.agent_name == *member))
            {
                entry.harness_session = registration;
                return Ok(true);
            }
            Ok(false)
        }
        fn list_teams(&self) -> Result<Vec<TeamName>, Error> {
            Ok(self
                .teams
                .lock()
                .expect("roster store lock")
                .keys()
                .cloned()
                .collect())
        }
    }

    fn roster_member(team: &str, agent: &str) -> RosterEntry {
        RosterEntry {
            harness_session: None,
            team_name: team.parse().expect("team"),
            agent_name: agent.parse().expect("agent"),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::ClaudeCode,
            agent_type: crate::schema::AgentType::default(),
            model: crate::types::ModelName::default(),
            recipient_pane_id: None,
            metadata_json: serde_json::Map::new(),
        }
    }

    fn write_team_config(home_dir: &Path, team: &str, value: serde_json::Value) {
        write_json(
            &home_dir
                .join(".claude")
                .join("teams")
                .join(team)
                .join("config.json"),
            &value,
        );
    }

    fn write_text(path: &Path, value: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }
        fs::write(path, value).expect("write text");
    }

    fn write_json(path: &Path, value: &serde_json::Value) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }
        fs::write(path, serde_json::to_vec_pretty(value).expect("json")).expect("write json");
    }

    fn write_inbox(path: &Path, text: &str) {
        let envelope = crate::schema::InboxMessage {
            from: ROLE_TEAM_LEAD.parse().expect("agent"),
            source_chat_id: None,
            text: text.to_string(),
            timestamp: crate::types::IsoTimestamp::from_datetime(Utc::now()),
            read: false,
            source_team: Some(TEST_TEAM.parse().expect("team")),
            destination_chat_id: None,
            summary: None,
            message_id: None,
            requires_ack: false,
            pending_ack_at: None,
            acknowledged_at: None,
            acknowledges_message_id: None,
            parent_message_id: None,
            thread_mode: None,
            expires_at: None,
            task_id: None,
            placement: None,
            task_op: None,
            task_complete: None,
            extra: serde_json::Map::new(),
        };
        write_text(
            path,
            &format!("{}\n", serde_json::to_string(&envelope).expect("envelope")),
        );
    }

    fn with_env_var_serial<T>(key: &'static str, value: &str, body: impl FnOnce() -> T) -> T {
        let _env_guard = crate::test_support::EnvGuard::set_raw(key, value);
        body()
    }

    #[test]
    fn backup_reports_an_unreadable_entry() {
        let home = tempdir().expect("temporary home");
        let store = RecordingRosterStore::default();
        store.seed_team(TEST_TEAM, vec![roster_member(TEST_TEAM, ROLE_TEAM_LEAD)]);
        let inboxes = home
            .path()
            .join(".claude")
            .join("teams")
            .join(TEST_TEAM)
            .join("inboxes");
        write_text(&inboxes.join("good.json"), "good");
        write_text(&inboxes.join("bad.json"), "bad");
        super::super::filesystem::fail_entry_after_scans(inboxes, "bad.json".into(), 0);
        let outcome = super::super::backup_team_with_roster_store(
            &store,
            super::super::BackupRequest::new(home.path().to_path_buf(), TEST_TEAM)
                .expect("request"),
        )
        .expect("backup succeeds");
        assert!(outcome.backup_path.join("inboxes/good.json").is_file());
        assert!(!outcome.backup_path.join("inboxes/bad.json").exists());
        assert_eq!(outcome.skipped_entries, 1);
        assert_eq!(
            serde_json::to_value(outcome).expect("serialize")["skipped_entries"],
            1
        );
    }

    #[test]
    fn skipped_entries_are_reported_in_dry_run_and_applied_results() {
        let tempdir = tempdir().expect("tempdir");
        let team = TEST_TEAM.parse().expect("team");
        let request = RestoreRequest {
            home_dir: tempdir.path().to_path_buf(),
            team,
            from: None,
            dry_run: false,
        };
        let plan = super::RestoreExecutionPlan {
            team_dir: tempdir.path().join("team"),
            backup_dir: tempdir.path().join("backup"),
            members_to_restore: Vec::new(),
            inboxes_to_restore: Vec::new(),
            tasks_to_restore: 0,
            skipped_entries: 2,
        };
        let super::RestoreResult::DryRun(dry_run) =
            super::build_restore_dry_run(&request.team, &plan)
        else {
            panic!("dry run")
        };
        assert_eq!(
            serde_json::to_value(dry_run).expect("serialize")["skipped_entries"],
            2
        );
        let outcome =
            super::apply_restore_execution_plan(&request, &plan, RestoreFaults::default())
                .expect("restore");
        assert_eq!(
            serde_json::to_value(outcome).expect("serialize")["skipped_entries"],
            2
        );
    }

    #[test]
    fn restore_counts_only_tasks_copied_after_an_unreadable_entry() {
        let tempdir = tempdir().expect("temporary home");
        let store = RecordingRosterStore::default();
        store.seed_team(TEST_TEAM, vec![roster_member(TEST_TEAM, ROLE_TEAM_LEAD)]);
        let backup = tempdir.path().join("backup");
        let tasks = backup.join("tasks");
        write_json(&tasks.join("2.json"), &json!({"id": 2}));
        write_json(&tasks.join("9.json"), &json!({"id": 9}));
        super::super::filesystem::fail_entry_after_scans(tasks, "9.json".into(), 1);
        let result = restore_team_with_roster_store(
            &store,
            RestoreRequest {
                home_dir: tempdir.path().to_path_buf(),
                team: TEST_TEAM.parse().expect("team"),
                from: Some(backup),
                dry_run: false,
            },
        )
        .expect("restore succeeds with an entry skipped");
        let RestoreResult::Applied(outcome) = result else {
            panic!("expected applied restore")
        };
        let restored = tempdir.path().join(".claude").join("tasks").join(TEST_TEAM);
        assert!(restored.join("2.json").is_file());
        assert!(!restored.join("9.json").exists());
        assert_eq!(outcome.skipped_entries, 1);
        assert_eq!(outcome.tasks_restored, 1);
        assert_eq!(
            fs::read_to_string(restored.join(".highwatermark")).expect("highwatermark"),
            "2\n"
        );
    }

    #[test]
    fn prepare_restore_workspace_removes_preexisting_staging_dir() {
        let tempdir = tempdir().expect("tempdir");
        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        let backup_dir = tempdir.path().join("backup");
        fs::create_dir_all(restore_staging_dir(&team_dir)).expect("staging dir");
        fs::create_dir_all(&backup_dir).expect("backup dir");

        prepare_restore_workspace(&team_dir, &backup_dir).expect("stale staging is removed");
        assert!(!restore_staging_dir(&team_dir).exists());
        assert!(restore_marker_path(&team_dir).exists());
    }

    #[test]
    fn restore_task_state_from_backup_round_trips_highwatermark() {
        let tempdir = tempdir().expect("tempdir");
        let backup_tasks_dir = tempdir.path().join("backup").join("tasks");
        let tasks_dir = tempdir.path().join(".claude").join("tasks").join(TEST_TEAM);
        write_json(
            &backup_tasks_dir.join("2.json"),
            &json!({"id":"2","status":"open"}),
        );
        write_json(
            &backup_tasks_dir.join("9.json"),
            &json!({"id":"9","status":"open"}),
        );
        write_text(&backup_tasks_dir.join(".highwatermark"), "1\n");
        write_json(
            &tasks_dir.join("1.json"),
            &json!({"id":"1","status":"open"}),
        );
        write_text(&tasks_dir.join(".highwatermark"), "1\n");

        let restored_count =
            restore_task_bucket(&backup_tasks_dir, &tasks_dir, &mut 0).expect("restore tasks");

        assert_eq!(restored_count, 2);
        assert!(!tasks_dir.join("1.json").exists());
        assert!(tasks_dir.join("2.json").is_file());
        assert!(tasks_dir.join("9.json").is_file());
        assert_eq!(
            fs::read_to_string(tasks_dir.join(".highwatermark")).expect("highwatermark"),
            "9\n"
        );
    }

    #[test]
    fn restored_paths_preserve_highwatermark_when_a_post_copy_scan_skips_an_entry() {
        let tempdir = tempdir().expect("tempdir");
        let backup_tasks_dir = tempdir.path().join("backup").join("tasks");
        let tasks_dir = tempdir.path().join(".claude").join("tasks").join(TEST_TEAM);
        write_json(&backup_tasks_dir.join("2.json"), &json!({"id": 2}));
        write_json(&backup_tasks_dir.join("9.json"), &json!({"id": 9}));

        assert_eq!(
            restore_task_bucket(&backup_tasks_dir, &tasks_dir, &mut 0).expect("restore tasks"),
            2
        );
        super::super::filesystem::fail_entry_after_scans(tasks_dir.clone(), "9.json".into(), 0);
        let mut skipped = 0;
        assert!(recompute_highwatermark(&tasks_dir, &mut skipped).is_err());

        assert_eq!(skipped, 1);
        assert!(tasks_dir.join("2.json").is_file());
        assert!(tasks_dir.join("9.json").is_file());
        assert_eq!(
            fs::read_to_string(tasks_dir.join(".highwatermark")).expect("highwatermark"),
            "9\n"
        );
    }

    #[test]
    fn missing_task_source_preserves_destination_and_rejects_an_incomplete_max_scan() {
        let tempdir = tempdir().expect("tempdir");
        let missing_source = tempdir.path().join("backup").join("tasks");
        let tasks_dir = tempdir.path().join(".claude").join("tasks").join(TEST_TEAM);
        write_json(&tasks_dir.join("9.json"), &json!({"id": 9}));
        write_text(&tasks_dir.join(".highwatermark"), "1\n");

        assert_eq!(
            restore_task_bucket(&missing_source, &tasks_dir, &mut 0).expect("missing source"),
            0
        );
        assert!(tasks_dir.join("9.json").is_file());
        assert_eq!(
            fs::read_to_string(tasks_dir.join(".highwatermark")).expect("highwatermark"),
            "9\n"
        );

        super::super::filesystem::fail_entry_after_scans(tasks_dir.clone(), "9.json".into(), 0);
        let mut skipped = 0;
        assert!(restore_task_bucket(&missing_source, &tasks_dir, &mut skipped).is_err());
        assert_eq!(skipped, 1);
        assert_eq!(
            fs::read_to_string(tasks_dir.join(".highwatermark")).expect("highwatermark"),
            "9\n"
        );
    }

    #[test]
    fn empty_task_source_replaces_destination_and_writes_zero_highwatermark() {
        let tempdir = tempdir().expect("tempdir");
        let empty_source = tempdir.path().join("backup").join("tasks");
        fs::create_dir_all(&empty_source).expect("empty source");
        let tasks_dir = tempdir.path().join(".claude").join("tasks").join(TEST_TEAM);
        write_json(&tasks_dir.join("9.json"), &json!({"id": 9}));
        write_text(&tasks_dir.join(".highwatermark"), "9\n");

        assert_eq!(
            restore_task_bucket(&empty_source, &tasks_dir, &mut 0).expect("restore empty source"),
            0
        );

        assert!(!tasks_dir.join("9.json").exists());
        assert_eq!(
            fs::read_to_string(tasks_dir.join(".highwatermark")).expect("highwatermark"),
            "0\n"
        );
    }

    #[test]
    fn restore_ignores_nonnumeric_and_u64_overflow_task_names() {
        let tempdir = tempdir().expect("tempdir");
        let backup_tasks_dir = tempdir.path().join("backup").join("tasks");
        let tasks_dir = tempdir.path().join(".claude").join("tasks").join(TEST_TEAM);
        write_json(&backup_tasks_dir.join("2.json"), &json!({"id": 2}));
        write_json(&backup_tasks_dir.join("9.json"), &json!({"id": 9}));
        write_json(&backup_tasks_dir.join("not-a-number.json"), &json!({}));
        write_json(
            &backup_tasks_dir.join("18446744073709551616.json"),
            &json!({}),
        );

        assert_eq!(
            restore_task_bucket(&backup_tasks_dir, &tasks_dir, &mut 0).expect("restore tasks"),
            2
        );

        assert!(tasks_dir.join("not-a-number.json").is_file());
        assert!(tasks_dir.join("18446744073709551616.json").is_file());
        assert_eq!(
            fs::read_to_string(tasks_dir.join(".highwatermark")).expect("highwatermark"),
            "9\n"
        );
    }

    #[test]
    fn concurrent_restore_preserves_staging_and_recovers_after_release() {
        let root = tempdir().expect("tempdir");
        let store = RecordingRosterStore::default();
        store.seed_team(
            TEST_TEAM,
            vec![
                roster_member(TEST_TEAM, ROLE_TEAM_LEAD),
                roster_member(TEST_TEAM, TEST_SENDER),
            ],
        );
        write_team_config(
            root.path(),
            TEST_TEAM,
            json!({"members": [{"name": ROLE_TEAM_LEAD}]}),
        );
        let team_dir = root.path().join(".claude/teams").join(TEST_TEAM);
        let backup = root.path().join("backup");
        write_inbox(
            &backup.join("inboxes").join(format!("{TEST_SENDER}.json")),
            "restored",
        );
        let staging = restore_staging_dir(&team_dir);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("sentinel"), b"owned").unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(team_dir.join(".restore.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let request = || RestoreRequest {
            home_dir: root.path().to_path_buf(),
            team: TEST_TEAM.parse().unwrap(),
            from: Some(backup.clone()),
            dry_run: false,
        };
        let other_team = "other-team";
        store.seed_team(other_team, vec![roster_member(other_team, ROLE_TEAM_LEAD)]);
        write_team_config(
            root.path(),
            other_team,
            json!({"members": [{"name": ROLE_TEAM_LEAD}]}),
        );
        let other_backup = root.path().join("other-backup");
        std::fs::create_dir_all(&other_backup).unwrap();
        assert!(matches!(
            restore_team_with_roster_store(
                &store,
                RestoreRequest {
                    home_dir: root.path().to_path_buf(),
                    team: other_team.parse().unwrap(),
                    from: Some(other_backup),
                    dry_run: false,
                }
            )
            .unwrap(),
            RestoreResult::Applied(_)
        ));
        let error = restore_team_with_roster_store(&store, request())
            .expect_err("active restore is rejected");
        assert!(atm_error::render(&error).contains("restore already active"));
        assert_eq!(std::fs::read(staging.join("sentinel")).unwrap(), b"owned");
        lock.unlock().unwrap();
        assert!(matches!(
            restore_team_with_roster_store(&store, request()).unwrap(),
            RestoreResult::Applied(_)
        ));
        assert!(!staging.exists());
        assert!(team_dir.join(".restore.lock").exists());
        std::fs::write(&staging, b"not a directory").unwrap();
        assert!(restore_team_with_roster_store(&store, request()).is_err());
        std::fs::remove_file(&staging).unwrap();
        assert!(
            restore_team_with_roster_store(&store, request()).is_ok(),
            "error releases ownership"
        );
    }

    #[test]
    #[serial(team_config_write_env)]
    fn restore_team_ignores_legacy_config_write_failure_hook() {
        let tempdir = tempdir().expect("tempdir");
        let roster_store = RecordingRosterStore::default();
        roster_store.seed_team(
            TEST_TEAM,
            vec![
                roster_member(TEST_TEAM, ROLE_TEAM_LEAD),
                roster_member(TEST_TEAM, TEST_SENDER),
            ],
        );
        write_team_config(
            tempdir.path(),
            TEST_TEAM,
            json!({"leadSessionId":"lead-current","members":[{"name":ROLE_TEAM_LEAD}]}),
        );
        let backup_dir = tempdir
            .path()
            .join(".claude")
            .join("teams")
            .join(".backups")
            .join(TEST_TEAM)
            .join("20260423T010203000000000Z");
        write_inbox(
            &backup_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json")),
            "restored worker inbox",
        );
        write_json(
            &backup_dir.join("tasks").join("80.json"),
            &json!({"id":"80"}),
        );

        let result = with_env_var_serial("ATM_TEST_FAIL_TEAM_CONFIG_WRITE", "1", || {
            restore_team_with_roster_store(
                &roster_store,
                RestoreRequest {
                    home_dir: tempdir.path().to_path_buf(),
                    team: TEST_TEAM.parse().expect("team"),
                    from: Some(backup_dir.clone()),
                    dry_run: false,
                },
            )
        });

        let outcome = result.expect("restore succeeds without config writes");
        match outcome {
            RestoreResult::Applied(outcome) => {
                assert_eq!(outcome.members_restored, 1);
                assert_eq!(outcome.inboxes_restored, 1);
                assert_eq!(outcome.tasks_restored, 1);
            }
            RestoreResult::DryRun(_) => panic!("expected applied restore"),
        }
        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        assert!(
            team_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json"))
                .is_file()
        );
        assert!(
            tempdir
                .path()
                .join(".claude")
                .join("tasks")
                .join(TEST_TEAM)
                .join("80.json")
                .is_file()
        );
        assert!(!restore_marker_path(&team_dir).is_file());
    }

    #[test]
    fn injected_inbox_failure_is_isolated_from_an_overlapping_restore() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = tempdir().expect("temporary home");
        let store = RecordingRosterStore::default();
        store.seed_team(
            TEST_TEAM,
            vec![
                roster_member(TEST_TEAM, ROLE_TEAM_LEAD),
                roster_member(TEST_TEAM, TEST_SENDER),
            ],
        );
        let fault_home = root.path().join("fault-home");
        let normal_home = root.path().join("normal-home");
        let backup = root.path().join("backup");
        write_inbox(
            &backup.join("inboxes").join(format!("{TEST_SENDER}.json")),
            "restored",
        );
        let request = |home: &Path| RestoreRequest {
            home_dir: home.to_path_buf(),
            team: TEST_TEAM.parse().expect("team"),
            from: Some(backup.clone()),
            dry_run: false,
        };
        let (started_tx, started_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let fault_request = request(&fault_home);
        std::thread::scope(|scope| {
            let store_ref = &store;
            let faulty = scope.spawn(move || {
                let pause = || {
                    started_tx.send(()).expect("announce injected fault");
                    release_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("release injected fault");
                };
                restore_team_with_faults(
                    store_ref,
                    fault_request,
                    RestoreFaults {
                        fail_inbox_stage: true,
                        on_inbox_failure: Some(&pause),
                        ..RestoreFaults::default()
                    },
                )
            });
            started_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("fault reached staging");
            let normal = restore_team_with_roster_store(&store, request(&normal_home));
            release_tx.send(()).expect("release faulty restore");
            let failure = faulty
                .join()
                .expect("faulty restore thread")
                .expect_err("injected failure");
            assert!(failure.is(atm_error::ATM_MAILBOX_WRITE_FAILED));
            assert!(matches!(
                normal.expect("normal restore succeeds"),
                RestoreResult::Applied(_)
            ));
            assert!(
                normal_home
                    .join(".claude/teams")
                    .join(TEST_TEAM)
                    .join("inboxes")
                    .join(format!("{TEST_SENDER}.json"))
                    .is_file()
            );
        });
    }

    #[test]
    fn restore_team_treats_marker_cleanup_failure_as_warning_only() {
        let tempdir = tempdir().expect("tempdir");
        let roster_store = RecordingRosterStore::default();
        roster_store.seed_team(
            TEST_TEAM,
            vec![
                roster_member(TEST_TEAM, ROLE_TEAM_LEAD),
                roster_member(TEST_TEAM, TEST_SENDER),
            ],
        );
        write_team_config(
            tempdir.path(),
            TEST_TEAM,
            json!({"leadSessionId":"lead-current","members":[{"name":ROLE_TEAM_LEAD}]}),
        );
        let backup_dir = tempdir
            .path()
            .join(".claude")
            .join("teams")
            .join(".backups")
            .join(TEST_TEAM)
            .join("20260423T020304000000000Z");
        write_inbox(
            &backup_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json")),
            "restored worker inbox",
        );

        let result = restore_team_with_faults(
            &roster_store,
            RestoreRequest {
                home_dir: tempdir.path().to_path_buf(),
                team: TEST_TEAM.parse().expect("team"),
                from: Some(backup_dir.clone()),
                dry_run: false,
            },
            RestoreFaults {
                fail_marker_remove: true,
                ..RestoreFaults::default()
            },
        );

        assert!(
            result.is_ok(),
            "restore should succeed despite marker cleanup"
        );
        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        assert!(restore_marker_path(&team_dir).is_file());
        assert!(
            team_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json"))
                .is_file()
        );
    }

    #[test]
    fn restore_team_cleans_staging_and_preserves_live_config_on_inbox_stage_failure() {
        let tempdir = tempdir().expect("tempdir");
        let roster_store = RecordingRosterStore::default();
        roster_store.seed_team(
            TEST_TEAM,
            vec![
                roster_member(TEST_TEAM, ROLE_TEAM_LEAD),
                roster_member(TEST_TEAM, TEST_SENDER),
            ],
        );
        write_team_config(
            tempdir.path(),
            TEST_TEAM,
            json!({"leadSessionId":"lead-current","members":[{"name":ROLE_TEAM_LEAD}]}),
        );
        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        let backup_dir = tempdir
            .path()
            .join(".claude")
            .join("teams")
            .join(".backups")
            .join(TEST_TEAM)
            .join("20260424T022700000000000Z");
        write_inbox(
            &backup_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json")),
            "restored worker inbox",
        );

        let result = restore_team_with_faults(
            &roster_store,
            RestoreRequest {
                home_dir: tempdir.path().to_path_buf(),
                team: TEST_TEAM.parse().expect("team"),
                from: Some(backup_dir.clone()),
                dry_run: false,
            },
            RestoreFaults {
                fail_inbox_stage: true,
                ..RestoreFaults::default()
            },
        );

        let error = result.expect_err("restore should fail on injected inbox stage error");
        assert!(error.is(atm_error::ATM_MAILBOX_WRITE_FAILED));
        assert!(!restore_staging_dir(&team_dir).exists());
        assert!(
            !team_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json"))
                .exists()
        );
        assert!(restore_marker_path(&team_dir).is_file());
    }

    #[test]
    #[serial(team_config_write_env)]
    fn restore_team_no_longer_projects_config_from_roster() {
        let tempdir = tempdir().expect("tempdir");
        let roster_store = RecordingRosterStore {
            restore_root: Some(tempdir.path().to_path_buf()),
            ..Default::default()
        };
        let mut recipient = roster_member(TEST_TEAM, TEST_RECIPIENT);
        recipient.recipient_pane_id = Some(crate::types::PaneId::from_cli("%12").expect("pane"));
        recipient
            .metadata_json
            .insert("home_dir".to_string(), json!("/repo/recipient"));
        let team: TeamName = TEST_TEAM.parse().unwrap();
        let mut members = vec![
            roster_member(TEST_TEAM, ROLE_TEAM_LEAD),
            roster_member(TEST_TEAM, TEST_SENDER),
            recipient,
        ];
        let registration = atm_storage::contract::HarnessSessionRegistration::CodexCli {
            thread: atm_storage::contract::CodexThreadId::parse(
                "12345678-1234-1234-1234-123456789abc",
            )
            .unwrap(),
            registered_at: "2027-01-01T00:00:00Z".parse().unwrap(),
        };
        for member in &mut members {
            member.harness_session = Some(registration.clone());
        }
        roster_store.seed_team(TEST_TEAM, members.clone());

        let sqlite_root = tempdir.path().join("sqlite");
        let sqlite = atm_runtime_test_support::open_isolated_sqlite_boundary(&sqlite_root).unwrap();
        let live_roster = sqlite.service_runtime.shared_roster_store_arc();
        let roster = atm_storage::RosterSnapshot {
            team_name: team.clone(),
            members,
            refreshed_at: None,
        };
        live_roster.save_roster(&roster).unwrap();
        for member in &roster.members {
            assert!(
                live_roster
                    .set_harness_session(&team, &member.agent_name, Some(registration.clone()),)
                    .unwrap()
            );
        }
        write_team_config(
            tempdir.path(),
            TEST_TEAM,
            json!({
                "leadSessionId":"lead-current",
                "members":[{"name":ROLE_TEAM_LEAD,"agentType":"lead"}]
            }),
        );
        let backup_dir = tempdir
            .path()
            .join(".claude")
            .join("teams")
            .join(".backups")
            .join(TEST_TEAM)
            .join("20260424T030405000000000Z");
        write_inbox(
            &backup_dir
                .join("inboxes")
                .join(format!("{TEST_SENDER}.json")),
            "restored sender inbox",
        );
        write_inbox(
            &backup_dir
                .join("inboxes")
                .join(format!("{TEST_RECIPIENT}.json")),
            "restored recipient inbox",
        );
        write_json(
            &backup_dir.join("tasks").join("80.json"),
            &json!({"id":"80"}),
        );

        let restore = || RestoreRequest {
            home_dir: tempdir.path().to_path_buf(),
            team: team.clone(),
            from: Some(backup_dir.clone()),
            dry_run: false,
        };
        for store in [&roster_store as &dyn RosterStore, live_roster.as_ref()] {
            let RestoreResult::Applied(outcome) =
                restore_team_with_roster_store(store, restore()).unwrap()
            else {
                panic!("expected applied restore");
            };
            assert_eq!(outcome.members_restored, 2);
            assert_eq!(outcome.inboxes_restored, 2);
            assert_eq!(outcome.tasks_restored, 1);
        }

        let mut cleared = roster_store.cleared_members.lock().unwrap().clone();
        cleared.sort();
        let mut expected = [
            TEST_RECIPIENT.parse::<AgentName>().unwrap(),
            TEST_SENDER.parse().unwrap(),
        ];
        expected.sort();
        assert_eq!(cleared, expected);

        let from_ram = live_roster.load_roster(&team).unwrap();
        drop(live_roster);
        drop(sqlite);
        let reopened =
            atm_runtime_test_support::open_isolated_sqlite_boundary(&sqlite_root).unwrap();
        let rehydrated = reopened
            .service_runtime
            .shared_roster_store_arc()
            .load_roster(&team)
            .unwrap();
        for snapshot in [from_ram, rehydrated] {
            assert_eq!(snapshot.members.len(), 3);
            for member in snapshot.members {
                let expected =
                    (member.agent_name.as_str() == ROLE_TEAM_LEAD).then_some(&registration);
                assert_eq!(member.harness_session.as_ref(), expected);
            }
        }

        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        let config: TeamConfig =
            serde_json::from_slice(&fs::read(team_dir.join("config.json")).expect("config"))
                .expect("parse config");
        assert_eq!(config.members.len(), 1);
        assert_eq!(config.members[0].name, ROLE_TEAM_LEAD);
        assert_eq!(config.extra["leadSessionId"], json!("lead-current"));
    }

    #[test]
    fn clear_restore_marker_missing_file_is_ok() {
        let tempdir = tempdir().expect("tempdir");
        let team_dir = tempdir.path().join(".claude").join("teams").join(TEST_TEAM);
        fs::create_dir_all(&team_dir).expect("team dir");

        clear_restore_marker(&team_dir, RestoreFaults::default())
            .expect("missing marker should be ok");
    }
}
