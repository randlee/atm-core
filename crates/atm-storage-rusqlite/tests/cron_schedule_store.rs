//! SQLite cron schedule store: the bk-1 contract cases with fixed timestamps,
//! generation fencing, the stop-condition encoding and reopen durability.

#[path = "common/transition_support.rs"]
mod transition_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atm_storage::types::{AgentName, IsoTimestamp, TeamName};
use atm_storage::{
    CronCommitResult, CronDiagnosticDetail, CronRunTransition, CronSchedule, CronScheduleStore,
    CronSuccess, NewCronSchedule, PhaseId, StopCondition,
};
use atm_storage_rusqlite::SqliteStorageBackend;
use chrono::{TimeZone, Utc};
use rusqlite::{Connection, params};
use tempfile::TempDir;

fn stamp(day: u32) -> IsoTimestamp {
    IsoTimestamp::from_datetime(
        Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0)
            .single()
            .expect("valid fixed timestamp"),
    )
}

/// The fixed-width text the store writes for `stamp(day)`.
fn stamp_text(day: u32) -> String {
    format!("2026-10-{day:02}T12:00:00.000000000Z")
}

fn team() -> TeamName {
    TeamName::from_validated("test-team")
}

fn phase() -> PhaseId {
    PhaseId::parse("bk").expect("phase")
}

fn cron_spec(name: &str, stop: StopCondition, created_at: IsoTimestamp) -> NewCronSchedule {
    NewCronSchedule {
        team: team(),
        phase: phase(),
        name: name.to_owned(),
        cron_expr: "*/5 * * * *".to_owned(),
        module_path: PathBuf::from("/hooks/cron.py"),
        cwd: PathBuf::from("/repo"),
        args: vec!["--once".to_owned()],
        timeout_ms: 30000,
        jitter_s: 1799,
        custom: serde_json::json!({"goal": "x", "n": [1, {"y": null}]})
            .as_object()
            .expect("object literal")
            .clone(),
        stop,
        created_by: AgentName::from_validated("test-agent"),
        created_at,
    }
}

struct Harness {
    _root: TempDir,
    path: PathBuf,
    backend: SqliteStorageBackend,
}

impl Harness {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("mail.db");
        let backend = SqliteStorageBackend::new(&path).expect("backend");
        Self {
            _root: root,
            path,
            backend,
        }
    }

    fn store(&self) -> Arc<dyn CronScheduleStore + Send + Sync> {
        self.backend.cron_schedule_store()
    }

    fn sql(&self) -> Connection {
        Connection::open(&self.path).expect("connection")
    }
}

/// Inserts one `cron_schedule` row by SQL with explicit stop and lifecycle
/// columns, for the CHECK tests.
fn sql_insert_cron(
    path: &Path,
    name: &str,
    active: i64,
    until_at: Option<&str>,
    stop_hook: i64,
    ended_at: Option<&str>,
) -> rusqlite::Result<usize> {
    Connection::open(path)?.execute(
        "INSERT INTO cron_schedule
            (team, phase, name, cron_expr, module_path, cwd, args, timeout_ms,
             created_by, created_at, active, until_at, stop_hook, ended_at)
         VALUES ('test-team', 'bk', ?1, '*/5 * * * *', '/h.py', '/repo', '[]', 1000,
             'test-agent', ?2, ?3, ?4, ?5, ?6)",
        params![name, stamp_text(1), active, until_at, stop_hook, ended_at],
    )
}

/// Asserts that the insert was refused by a table CHECK constraint, not by a
/// NOT NULL, a typo or schema drift.
fn assert_check_violation(result: rusqlite::Result<usize>, case: &str) {
    let error = result.expect_err(case);
    let message = error.to_string();
    assert!(
        message.contains("CHECK constraint failed"),
        "{case}: expected a CHECK constraint violation, got: {message}"
    );
}

#[test]
fn active_all_survives_reopen() {
    let h = Harness::new();
    let store = h.store();
    let nightly = store
        .start(cron_spec("nightly", StopCondition::Hook, stamp(3)))
        .expect("nightly");
    let until = StopCondition::Until { at: stamp(9) };
    store
        .start(cron_spec("weekly", until, stamp(4)))
        .expect("weekly");
    store
        .end(&team(), &phase(), Some("weekly"), stamp(5))
        .expect("end");
    store
        .start(cron_spec("weekly", StopCondition::Hook, stamp(6)))
        .expect("restart weekly");
    let before = store.active_all().expect("active_all");
    drop(store);

    let reopened = SqliteStorageBackend::new(&h.path).expect("reopen");
    let after = reopened
        .cron_schedule_store()
        .active_all()
        .expect("reopened");
    assert_eq!(after, before);
    assert_eq!(after.len(), 2);
    let row: &CronSchedule = after
        .iter()
        .find(|row| row.name == "nightly")
        .expect("nightly survives");
    assert_eq!(row.id, nightly.id);
    assert_eq!(row.cron_expr, "*/5 * * * *");
    assert_eq!(row.jitter_s, 1799);
    assert_eq!(row.generation.get(), 1);
    assert_eq!(row.custom, nightly.custom);
    assert_eq!(row.stop, StopCondition::Hook);
    let restarted = after
        .iter()
        .find(|row| row.name == "weekly")
        .expect("weekly");
    assert_eq!(restarted.generation.get(), 2);
}

#[test]
fn active_all_matches_active_rows_from_list() {
    let h = Harness::new();
    let store = h.store();
    store
        .start(cron_spec("later", StopCondition::Hook, stamp(5)))
        .expect("later active schedule");
    store
        .start(cron_spec("ended", StopCondition::Hook, stamp(2)))
        .expect("schedule to end");
    store
        .end(&team(), &phase(), Some("ended"), stamp(6))
        .expect("end schedule");
    store
        .start(cron_spec("earlier", StopCondition::Hook, stamp(3)))
        .expect("earlier active schedule");

    let listed = store.list(None, None).expect("list all schedules");
    let active_from_list: Vec<_> = listed.into_iter().filter(|row| row.active).collect();
    let active_all = store.active_all().expect("active_all");

    assert_eq!(active_all, active_from_list);
    assert_eq!(
        active_all
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["earlier", "later"]
    );
}

#[test]
fn list_schedules_orders_active_first_then_created_at_then_phase() {
    let h = Harness::new();
    let store = h.store();
    store
        .start(cron_spec("late", StopCondition::Hook, stamp(5)))
        .expect("late");
    store
        .start(cron_spec("early", StopCondition::Hook, stamp(2)))
        .expect("early");
    let mut other_phase = cron_spec("zulu", StopCondition::Hook, stamp(2));
    other_phase.phase = PhaseId::parse("bj").expect("phase");
    store.start(other_phase).expect("earlier phase");
    store
        .start(cron_spec("alpha", StopCondition::Hook, stamp(2)))
        .expect("earlier name");
    store
        .start(cron_spec("ended", StopCondition::Hook, stamp(1)))
        .expect("ended");
    store
        .end(&team(), &phase(), Some("ended"), stamp(6))
        .expect("end");
    let names: Vec<String> = store
        .list(None, None)
        .expect("list")
        .into_iter()
        .map(|row| row.name)
        .collect();
    assert_eq!(names, ["zulu", "alpha", "early", "late", "ended"]);
}

#[test]
fn stop_condition_check_and_round_trip() {
    let h = Harness::new();
    let until_text = stamp_text(9);
    // A valid Until row inserted by SQL proves the helper writes a storable row.
    assert_eq!(
        sql_insert_cron(&h.path, "ok-until", 1, Some(&until_text), 0, None).expect("valid until"),
        1
    );
    assert_check_violation(
        sql_insert_cron(&h.path, "no-stop", 1, None, 0, None),
        "no stop condition",
    );
    assert_check_violation(
        sql_insert_cron(&h.path, "both-stops", 1, Some(&until_text), 1, None),
        "both stop conditions",
    );

    let store = h.store();
    let until = store
        .start(cron_spec(
            "until-row",
            StopCondition::Until { at: stamp(9) },
            stamp(1),
        ))
        .expect("start until");
    assert_eq!(until.stop, StopCondition::Until { at: stamp(9) });
    let hooked = store
        .start(cron_spec("hook-row", StopCondition::Hook, stamp(1)))
        .expect("start hook");
    assert_eq!(hooked.stop, StopCondition::Hook);

    let connection = h.sql();
    let (until_at, stop_hook): (Option<String>, i64) = connection
        .query_row(
            "SELECT until_at, stop_hook FROM cron_schedule WHERE name = 'until-row'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("until row");
    assert_eq!(until_at.as_deref(), Some(until_text.as_str()));
    assert_eq!(stop_hook, 0);
    let (until_at, stop_hook): (Option<String>, i64) = connection
        .query_row(
            "SELECT until_at, stop_hook FROM cron_schedule WHERE name = 'hook-row'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("hook row");
    assert_eq!(until_at, None);
    assert_eq!(stop_hook, 1);
}

#[test]
fn start_after_end_updates_in_place_and_bumps_generation() {
    let h = Harness::new();
    let store = h.store();
    let first = store
        .start(cron_spec("nightly", StopCondition::Hook, stamp(3)))
        .expect("start");
    assert!(matches!(
        transition_support::commit(
            &h.backend,
            first.id,
            first.generation,
            stamp(4),
            CronRunTransition::Success {
                outcome: CronSuccess::Ok
            }
        ),
        CronCommitResult::Applied { .. }
    ));
    assert_eq!(
        store
            .end(&team(), &phase(), Some("nightly"), stamp(4))
            .expect("end")
            .len(),
        1
    );
    let mut replacement = cron_spec("nightly", StopCondition::Until { at: stamp(10) }, stamp(6));
    replacement.cron_expr = "0 15 * * * *".to_owned();
    replacement.module_path = PathBuf::from("/hooks/replacement.py");
    replacement.cwd = PathBuf::from("/replacement");
    replacement.args = vec!["--replacement".to_owned(), "value".to_owned()];
    replacement.timeout_ms = 12000;
    replacement.jitter_s = 31;
    replacement.custom = serde_json::json!({"replacement": true})
        .as_object()
        .expect("object literal")
        .clone();
    replacement.created_by = AgentName::from_validated("replacement-agent");
    let restarted = store.start(replacement).expect("restart");
    assert_eq!(restarted.id, first.id);
    assert_eq!(restarted.generation.get(), 2);
    assert!(restarted.active);
    assert_eq!(restarted.team, team());
    assert_eq!(restarted.phase, phase());
    assert_eq!(restarted.name, "nightly");
    assert_eq!(restarted.cron_expr, "0 15 * * * *");
    assert_eq!(
        restarted.module_path,
        PathBuf::from("/hooks/replacement.py")
    );
    assert_eq!(restarted.cwd, PathBuf::from("/replacement"));
    assert_eq!(restarted.args, vec!["--replacement", "value"]);
    assert_eq!(restarted.timeout_ms, 12000);
    assert_eq!(restarted.jitter_s, 31);
    assert_eq!(restarted.custom["replacement"], true);
    assert_eq!(restarted.stop, StopCondition::Until { at: stamp(10) });
    assert_eq!(restarted.created_by.as_str(), "replacement-agent");
    assert_eq!(restarted.created_at, stamp(6));
    assert_eq!(restarted.ended_at, None);
    assert_eq!(restarted.last_run_at, None);
    assert_eq!(restarted.last_outcome, None);
}

#[test]
fn start_refuses_active_duplicate() {
    let h = Harness::new();
    let store = h.store();
    store
        .start(cron_spec("nightly", StopCondition::Hook, stamp(3)))
        .expect("start");
    let error = store
        .start(cron_spec("nightly", StopCondition::Hook, stamp(4)))
        .expect_err("active duplicate refused");
    assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
    assert!(
        atm_error::render(&error).starts_with("cron schedule nightly already active for phase bk"),
        "{}",
        atm_error::render(&error)
    );
    assert!(atm_error::render(&error).contains("atm cron end --phase bk nightly"));
    assert_eq!(store.list(None, None).expect("list").len(), 1);
}

#[test]
fn zero_timeout_fails_the_check() {
    let h = Harness::new();
    let mut zero = cron_spec("nightly", StopCondition::Hook, stamp(3));
    zero.timeout_ms = 0;

    let error = h.store().start(zero).expect_err("zero timeout is refused");

    assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
    assert!(atm_error::render(&error).contains("cron_schedule"));
    assert!(atm_error::render(&error).contains("timeout_ms"));
}

#[test]
fn committed_transitions_fence_old_and_stopped_generations() {
    let h = Harness::new();
    let store = h.store();
    let first = store
        .start(cron_spec("nightly", StopCondition::Hook, stamp(3)))
        .expect("start");
    store
        .end(&team(), &phase(), Some("nightly"), stamp(4))
        .expect("end");
    let current = store
        .start(cron_spec("nightly", StopCondition::Hook, stamp(6)))
        .expect("restart");
    let success = || CronRunTransition::Success {
        outcome: CronSuccess::Ok,
    };
    assert_eq!(
        transition_support::commit(&h.backend, first.id, first.generation, stamp(7), success()),
        CronCommitResult::StaleGeneration
    );
    assert_eq!(store.list(None, None).expect("list")[0].last_outcome, None);
    assert!(matches!(
        transition_support::commit(
            &h.backend,
            current.id,
            current.generation,
            stamp(8),
            success()
        ),
        CronCommitResult::Applied { .. }
    ));
    let run = store.list(None, None).expect("list").remove(0);
    assert_eq!(run.last_run_at, Some(stamp(8)));
    assert_eq!(run.last_outcome.as_deref(), Some("ok"));
    assert!(matches!(
        transition_support::commit(
            &h.backend,
            current.id,
            current.generation,
            stamp(9),
            CronRunTransition::Stopped {
                reason: CronDiagnosticDetail::parse("phase bead closed".into()).unwrap()
            }
        ),
        CronCommitResult::Applied { .. }
    ));
    let stopped = store.list(None, None).expect("list").remove(0);
    assert!(!stopped.active);
    assert_eq!(stopped.ended_at, Some(stamp(9)));
    assert_eq!(
        stopped.last_outcome.as_deref(),
        Some("stopped: phase bead closed")
    );
    assert_eq!(
        transition_support::commit(
            &h.backend,
            current.id,
            current.generation,
            stamp(10),
            success()
        ),
        CronCommitResult::StaleGeneration
    );
    assert_eq!(store.list(None, None).expect("list")[0], stopped);
}

#[test]
fn lifecycle_checks_refuse_contradictory_rows() {
    let h = Harness::new();
    h.store()
        .start(cron_spec("seed", StopCondition::Hook, stamp(1)))
        .expect("seed table");
    assert_check_violation(
        sql_insert_cron(&h.path, "active-ended", 1, None, 1, Some(&stamp_text(2))),
        "active schedule with ended_at",
    );
    assert_check_violation(
        sql_insert_cron(&h.path, "inactive-open", 0, None, 1, None),
        "inactive schedule without ended_at",
    );
    assert_check_violation(
        Connection::open(&h.path).expect("connection").execute(
            "INSERT INTO hook_registration
                    (team, phase, hook, module_path, cwd, timeout_ms, active,
                     registered_by, registered_at, disabled_at)
                 VALUES ('test-team', 'bk', 'task.close', '/a.py', '/repo', 1000, 1,
                     'test-agent', ?1, ?1)",
            [stamp_text(1)],
        ),
        "active hook with disabled_at",
    );
    assert_check_violation(
        Connection::open(&h.path).expect("connection").execute(
            "INSERT INTO hook_registration
                    (team, phase, hook, module_path, cwd, timeout_ms, active,
                     registered_by, registered_at)
                 VALUES ('test-team', 'bk', 'task.assign', '/a.py', '/repo', 1000, 0,
                     'test-agent', ?1)",
            [stamp_text(1)],
        ),
        "disabled hook without disabled_at",
    );
}

#[test]
fn malformed_stored_args_is_an_internal_error_naming_the_row() {
    let h = Harness::new();
    h.store()
        .start(cron_spec("nightly", StopCondition::Hook, stamp(1)))
        .expect("start");
    h.sql()
        .execute("UPDATE cron_schedule SET args = '{\"x\":1}'", [])
        .expect("corrupt args");
    let error = h
        .store()
        .list(None, None)
        .expect_err("corrupt args is refused");
    assert!(error.is(atm_error::ATM_INTERNAL_ERROR));
    assert!(atm_error::render(&error).contains("cron_schedule id 1"));
}

#[test]
fn malformed_stored_phase_is_an_internal_error_naming_the_row() {
    let h = Harness::new();
    h.store()
        .start(cron_spec("nightly", StopCondition::Hook, stamp(1)))
        .expect("start");
    h.sql()
        .execute("UPDATE cron_schedule SET phase = 'BK'", [])
        .expect("corrupt phase");

    let error = h
        .store()
        .list(None, None)
        .expect_err("corrupt phase is refused");
    assert!(error.is(atm_error::ATM_INTERNAL_ERROR));
    assert!(atm_error::render(&error).contains("cron_schedule id 1"));
}
