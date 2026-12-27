//! SQLite-owned schema for the hook registration and cron schedule stores
//! (ADR-061 storage MINOR, ADR-069 D1 and D4).
//!
//! Both tables are additive: no foreign key, created idempotently, and
//! ignored by a pre-bk binary. The lifecycle CHECKs keep an active row
//! without a stop or disable timestamp, and an inactive row without one,
//! unstorable.
//!
//! Kept beside the stores so `shared_db.rs` stays under the file-length
//! threshold (RULE-003), mirroring `graft_receiver_endpoint_schema`.

use crate::shared_db::{SharedDbTarget, SqliteConnection, sqlite_error};
use crate::shared_db_support::ensure_column;
use atm_storage::error::AtmError;

const HOOK_REGISTRATION_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS hook_registration (
    team TEXT NOT NULL,
    phase TEXT NOT NULL,
    hook TEXT NOT NULL,
    module_path TEXT NOT NULL,
    cwd TEXT NOT NULL,
    timeout_ms INTEGER NOT NULL CHECK(timeout_ms > 0),
    custom TEXT NOT NULL DEFAULT '{}',
    active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
    registered_by TEXT NOT NULL,
    registered_at TEXT NOT NULL,
    disabled_at TEXT NULL,
    CHECK ((active = 1) = (disabled_at IS NULL)),
    PRIMARY KEY (team, phase, hook)
);
"#;

pub(crate) const CRON_DELIVERY_INTENT_DDL: &str = r#"
-- A transition event is retained before its delivery projections.  This makes
-- the generation fence and failure-suppression key durable across reopen, and
-- gives every output/lifecycle intent a stable transition sequence.
CREATE TABLE IF NOT EXISTS cron_transition_event (
    schedule_id INTEGER NOT NULL,
    generation INTEGER NOT NULL CHECK(generation >= 1),
    transition_seq INTEGER NOT NULL CHECK(transition_seq >= 1),
    transition_at TEXT NOT NULL,
    transition_kind TEXT NOT NULL CHECK(transition_kind IN ('success', 'continue', 'failure', 'stopped')),
    failure_kind TEXT NULL,
    failure_code TEXT NULL,
    failure_detail TEXT NULL,
    PRIMARY KEY (schedule_id, generation, transition_seq),
    UNIQUE (schedule_id, generation, transition_at),
    CHECK ((transition_kind = 'failure') = (failure_kind IS NOT NULL)),
    CHECK (failure_kind IS NOT NULL OR (failure_code IS NULL AND failure_detail IS NULL)),
    CHECK (failure_kind IS NULL OR failure_detail IS NOT NULL)
);
CREATE INDEX IF NOT EXISTS cron_transition_event_schedule_generation
    ON cron_transition_event(schedule_id, generation, transition_seq);

CREATE TABLE IF NOT EXISTS cron_delivery_intent (
    schedule_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    transition_seq INTEGER NOT NULL CHECK(transition_seq >= 1),
    output_index INTEGER NULL,
    kind TEXT NOT NULL CHECK(kind IN ('lifecycle', 'module_mail')),
    payload TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending', 'delivered', 'suppressed', 'recipient_unavailable', 'unknown')),
    receipt TEXT NULL,
    retry_cause TEXT NULL,
    CHECK ((state = 'unknown') = (retry_cause IS NOT NULL)),
    PRIMARY KEY(schedule_id, generation, transition_seq, output_index)
);
-- SQLite considers NULL values distinct in a composite primary key. Lifecycle
-- intents use no module output index, so normalize that absence to a value
-- outside the u16 module-output domain when enforcing their durable key.
CREATE UNIQUE INDEX IF NOT EXISTS cron_delivery_intent_delivery_key
    ON cron_delivery_intent(
        schedule_id,
        generation,
        transition_seq,
        kind,
        COALESCE(output_index, -1)
    );
"#;

const CRON_SCHEDULE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS cron_schedule (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    generation INTEGER NOT NULL DEFAULT 1 CHECK(generation >= 1),
    team TEXT NOT NULL,
    phase TEXT NOT NULL,
    name TEXT NOT NULL,
    cron_expr TEXT NOT NULL,
    module_path TEXT NOT NULL,
    cwd TEXT NOT NULL,
    args TEXT NOT NULL,
    timeout_ms INTEGER NOT NULL CHECK(timeout_ms > 0),
    jitter_s INTEGER NOT NULL DEFAULT 0 CHECK(jitter_s >= 0),
    custom TEXT NOT NULL DEFAULT '{}',
    active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
    until_at TEXT NULL,
    stop_hook INTEGER NOT NULL DEFAULT 0 CHECK(stop_hook IN (0, 1)),
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_run_at TEXT NULL,
    last_outcome TEXT NULL,
    ended_at TEXT NULL,
    CHECK ((until_at IS NOT NULL) + (stop_hook = 1) = 1),
    CHECK ((active = 1) = (ended_at IS NULL)),
    UNIQUE (team, phase, name)
);
"#;

pub(crate) fn ensure_schema(
    connection: &SqliteConnection,
    target: &SharedDbTarget,
) -> Result<(), AtmError> {
    connection
        .execute_batch(&format!(
            "{HOOK_REGISTRATION_DDL}{CRON_SCHEDULE_DDL}{CRON_DELIVERY_INTENT_DDL}"
        ))
        .map_err(|error| sqlite_error(target, "failed to initialize hook schema", error))?;
    connection.execute_batch("DROP TABLE IF EXISTS tool_sender_peer_binding; DROP TABLE IF EXISTS tool_sender_runtime_binding; DROP TABLE IF EXISTS tool_sender_install_receipt; DROP TABLE IF EXISTS tool_sender_nonce_ledger; DROP TABLE IF EXISTS tool_sender_registry;")
        .map_err(|error| sqlite_error(target, "failed to remove retired tool sender tables", error))?;
    // CREATE TABLE IF NOT EXISTS does not upgrade databases created before
    // retry causes were recorded. Keep unknown handoffs in reconciliation.
    ensure_column(
        connection,
        target,
        "cron_delivery_intent",
        "retry_cause",
        "SAVEPOINT cron_retry_cause_upgrade; \
         ALTER TABLE cron_delivery_intent ADD COLUMN retry_cause TEXT NULL; \
         UPDATE cron_delivery_intent SET retry_cause = 'Unknown delivery before schema upgrade' WHERE state = 'unknown'; \
         RELEASE cron_retry_cause_upgrade;",
    )?;
    // A previous binary can still write an unknown handoff after rollback.
    connection.execute(
        "UPDATE cron_delivery_intent SET retry_cause = 'Unknown delivery before schema upgrade' WHERE state = 'unknown' AND retry_cause IS NULL",
        [],
    ).map_err(|error| sqlite_error(target, "failed to preserve legacy unknown cron handoffs", error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, params};

    fn target() -> SharedDbTarget {
        SharedDbTarget::InMemory {
            uri: "file:atm-storage-rusqlite-hook-schema-module?mode=memory&cache=shared".to_owned(),
        }
    }

    #[test]
    fn retired_tool_sender_tables_are_removed_idempotently() {
        let connection = Connection::open_in_memory().unwrap();
        for table in [
            "tool_sender_peer_binding",
            "tool_sender_runtime_binding",
            "tool_sender_install_receipt",
            "tool_sender_nonce_ledger",
            "tool_sender_registry",
        ] {
            connection
                .execute_batch(&format!(
                    "CREATE TABLE {table} (value TEXT); INSERT INTO {table} VALUES ('retired');"
                ))
                .unwrap();
        }
        ensure_schema(&connection, &target()).unwrap();
        ensure_schema(&connection, &target()).unwrap();
        let count: i64 = connection.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'tool_sender_%'", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 0);
        assert!(connection.prepare("SELECT * FROM cron_schedule").is_ok());
    }

    #[test]
    fn delivery_key_rejects_duplicate_null_lifecycle_output_index() {
        let connection = Connection::open_in_memory().expect("open sqlite database");
        let target = target();
        ensure_schema(&connection, &target).expect("initialise hook schema");

        let lifecycle = || {
            connection.execute(
                "INSERT INTO cron_delivery_intent \
                 (schedule_id, generation, transition_seq, output_index, kind, payload) \
                 VALUES (?1, ?2, ?3, NULL, 'lifecycle', ?4)",
                params![7_i64, 3_i64, 11_i64, "{}"],
            )
        };

        lifecycle().expect("insert first lifecycle intent");
        assert!(
            lifecycle().is_err(),
            "the lifecycle intent key must be unique even though its output index is NULL"
        );
        connection
            .execute(
                "INSERT INTO cron_delivery_intent \
                 (schedule_id, generation, transition_seq, output_index, kind, payload) \
                 VALUES (?1, ?2, ?3, ?4, 'module_mail', ?5)",
                params![7_i64, 3_i64, 11_i64, 0_i64, "{}"],
            )
            .expect("module mail output is distinct from the lifecycle intent");
    }

    #[test]
    fn legacy_unknown_handoff_remains_reconciliation_work() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(include_str!(
                "../tests/fixtures/pre_retry_cause_cron_delivery.sql"
            ))
            .unwrap();
        connection.execute("INSERT INTO cron_delivery_intent VALUES (1,1,1,NULL,'lifecycle','{}','unknown',NULL)", []).unwrap();
        ensure_schema(&connection, &target()).unwrap();
        connection
            .execute("UPDATE cron_delivery_intent SET retry_cause = NULL", [])
            .unwrap();
        ensure_schema(&connection, &target()).unwrap();
        let (state, cause): (String, String) = connection
            .query_row(
                "SELECT state, retry_cause FROM cron_delivery_intent",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "unknown");
        assert_eq!(cause, "Unknown delivery before schema upgrade");
    }
}
