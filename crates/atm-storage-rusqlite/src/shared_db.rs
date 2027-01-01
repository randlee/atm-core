use crate::mail_messages_schema::{mail_messages_index_ddl, mail_messages_table_ddl};
use crate::mailbox_reader::read_lane_storage_error;
pub(crate) use crate::shared_db_reader_lanes::SharedDb;
use crate::shared_db_support::ensure_columns;
use crate::writer::{WriteOp, WriteOpResult, validate_upsert_message_request};
use atm_storage::AsyncMailboxReader;
use atm_storage::TemplateMessageAdmission;
use atm_storage::contract::{
    AcknowledgementCommit, AcknowledgementReplyBuilder, AcknowledgementSource, Message,
    MessageAdmissionOutcome,
};
use atm_storage::schema::ThreadMode;
#[cfg(test)]
use rusqlite::OpenFlags;
use rusqlite::{Connection, Error as RusqliteError, TransactionBehavior};
use sc_error::Error;
use std::sync::Arc;
#[cfg(test)]
use std::sync::LazyLock;
#[cfg(test)]
use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

// Keep this SQLite-specific timeout beside its backend implementation rather
// than in the backend-neutral storage contract. Reserve time within the
// server's request budget for the transaction body, received-message hook,
// and response encoding after a writer-lock wait.
const BUSY_TIMEOUT_MARGIN: std::time::Duration = std::time::Duration::from_millis(500);
const SQLITE_BUSY_TIMEOUT: std::time::Duration =
    atm_storage::request_budget::SERVER_REQUEST_BUDGET.saturating_sub(BUSY_TIMEOUT_MARGIN);
const _: () = assert!(
    SQLITE_BUSY_TIMEOUT.as_nanos() < atm_storage::request_budget::SERVER_REQUEST_BUDGET.as_nanos()
);

// Search projection writes touch several B-trees and FTS segments inside the
// sole durable writer transaction.  The SQLite default is only 2 MiB, which
// churns cache pages under a concurrent admission burst.  This setting applies
// only to the one writer connection and bounds its page cache at 32 MiB.
const WRITER_CACHE_KIB: i64 = 32 * 1024;

#[cfg(test)]
pub(crate) static NEXT_IN_MEMORY_DB_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(test)]
static OPENED_CONNECTIONS: LazyLock<Mutex<std::collections::HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

pub(crate) const DB_MIGRATIONS: &str = concat!(
    mail_messages_table_ddl!("CREATE TABLE IF NOT EXISTS mail_messages"),
    r#"
CREATE TABLE IF NOT EXISTS mail_message_states (
    team TEXT NOT NULL,
    agent TEXT NOT NULL,
    message_key TEXT NOT NULL,
    read INTEGER NOT NULL DEFAULT 0 CHECK(read IN (0, 1)),
    pending_ack_at TEXT NULL,
    acknowledged_at TEXT NULL,
    expires_at TEXT NULL,
    deleted_at TEXT NULL,
    updated_at TEXT NULL,
    nudge_pending_at TEXT NULL,
    nudge_attempts INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (team, agent, message_key),
    FOREIGN KEY (team, agent, message_key)
        REFERENCES mail_messages(team, agent, message_key)
        ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS mail_seen_watermarks (
    team TEXT NOT NULL,
    agent TEXT NOT NULL,
    watermark TEXT NOT NULL,
    PRIMARY KEY (team, agent)
);

CREATE TABLE IF NOT EXISTS team_roster (
    team_name TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    member_kind TEXT NOT NULL CHECK(member_kind IN ('permanent', 'ephemeral')),
    harness TEXT NOT NULL CHECK(harness IN ('claude-code', 'codex-cli', 'gemini-cli', 'opencode', 'hermes', 'python-graft')),
    agent_type TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    source TEXT,
    recipient_pane_id TEXT NULL,
    updated_at TEXT NOT NULL,
    harness_session_json TEXT,
    PRIMARY KEY (team_name, agent_name)
);

CREATE TABLE IF NOT EXISTS team_nudge_template_overrides (
    team_name TEXT NOT NULL,
    template_kind TEXT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'override'
        CHECK(mode IN ('override', 'disabled')),
    template_body TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (team_name, template_kind)
);

CREATE TABLE IF NOT EXISTS peer_https_interfaces (
    bind_addr TEXT NOT NULL PRIMARY KEY,
    advertise_host TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1))
);

CREATE TABLE IF NOT EXISTS peer_local_certificate (
    singleton INTEGER NOT NULL PRIMARY KEY CHECK(singleton = 1),
    fingerprint TEXT NOT NULL,
    private_key_ref TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS peer_trusted_peers (
    host TEXT NOT NULL PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)),
    https_port INTEGER NOT NULL DEFAULT 43101 CHECK(https_port BETWEEN 1 AND 65535)
);

CREATE INDEX IF NOT EXISTS idx_mail_message_states_mailbox
    ON mail_message_states(team, agent);

CREATE INDEX IF NOT EXISTS idx_team_roster_team_name
    ON team_roster(team_name);

CREATE INDEX IF NOT EXISTS idx_team_nudge_template_overrides_team_name
    ON team_nudge_template_overrides(team_name);

CREATE INDEX IF NOT EXISTS idx_peer_https_interfaces_enabled
    ON peer_https_interfaces(enabled);

CREATE INDEX IF NOT EXISTS idx_peer_trusted_peers_enabled
    ON peer_trusted_peers(enabled);

CREATE TABLE IF NOT EXISTS diagnostic_events (
    id INTEGER PRIMARY KEY,
    ts_unix_ms INTEGER NOT NULL,
    level TEXT NOT NULL,
    component TEXT NOT NULL,
    code TEXT NULL,
    correlation_id TEXT NULL,
    origin TEXT NOT NULL,
    message TEXT NOT NULL,
    detail TEXT NULL
);
CREATE INDEX IF NOT EXISTS idx_diagnostic_events_ts_unix_ms
    ON diagnostic_events(ts_unix_ms);
CREATE INDEX IF NOT EXISTS idx_diagnostic_events_component_ts_unix_ms
    ON diagnostic_events(component, ts_unix_ms);

-- AK.2 retires the worker-only reconciliation policy.  `IF EXISTS` makes the
-- migration safe for both historical databases and fresh installs.
DROP TABLE IF EXISTS peer_sync_policies;
"#,
    mail_messages_index_ddl!(),
);
// `team_roster` is the single canonical durable roster truth. Runtime pid
// continuity is transient daemon-owned state and must not be persisted here.

pub(crate) use crate::shared_db_support::{
    SharedDbTarget, SqliteConnection, ensure_column, sqlite_error, sqlite_open_error,
};

/// Test-only instrumentation at the concrete SQLite open sites. Entries are
/// keyed by the target so parallel tests cannot contaminate each other's
/// connection-budget evidence.
#[cfg(test)]
pub(crate) fn reset_opened_connection_count(target: &SharedDbTarget) {
    OPENED_CONNECTIONS
        .lock()
        .expect("opened connection counter lock")
        .insert(target.display(), 0);
}

#[cfg(test)]
pub(crate) fn record_opened_connection(target: &SharedDbTarget) {
    let mut counters = OPENED_CONNECTIONS
        .lock()
        .expect("opened connection counter lock");
    if let Some(count) = counters.get_mut(&target.display()) {
        *count += 1;
    }
}

#[cfg(test)]
pub(crate) fn opened_connection_count(target: &SharedDbTarget) -> usize {
    OPENED_CONNECTIONS
        .lock()
        .expect("opened connection counter lock")
        .get(&target.display())
        .copied()
        .unwrap_or_default()
}

impl SharedDb {
    /// Runs one pure synchronous compatibility read on the shared read pool.
    /// The fixed 10-second pool deadline is intentional for this legacy sync-compat surface;
    /// Tokio request-level deadlines are enforced by the HTTP runtime adapters.
    ///
    /// The `MessageStore` and catalog ports predate their Tokio counterparts,
    /// so callers remain synchronous. They still enter a defensively opened,
    /// bounded reader worker rather than the one serial writer connection.
    pub(crate) fn read<T>(
        &self,
        operation: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
    {
        self.read_with_deadline(self.read_pool.request_deadline(), operation)
    }

    /// Runs the daemon-startup snapshot read on a dedicated read-only
    /// connection rather than queueing behind live reader-pool work.
    ///
    /// Startup happens before the daemon admits requests, so this preserves
    /// the bounded shared pool for request traffic while making the snapshot
    /// independent of reader-worker scheduling.
    pub(crate) fn read_startup<T>(
        &self,
        operation: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let connection =
            crate::shared_db_reader_lanes::open_read_connection_for_target(self.target.as_ref())?;
        operation(&connection)
    }

    /// Runs one pure synchronous read with the caller's bounded deadline.
    pub(crate) fn read_with_deadline<T>(
        &self,
        deadline: std::time::Duration,
        operation: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
    {
        self.read_pool
            .submit_blocking(deadline, move |connection, _target| {
                Ok(operation(connection))
            })
            .map_err(Error::from)?
    }

    /// Awaits one pure read on the shared reader pool with the caller's
    /// deadline. Tokio request paths use this instead of wrapping the
    /// synchronous compatibility surface in `spawn_blocking`.
    pub(crate) async fn read_with_deadline_async<T>(
        &self,
        deadline: std::time::Duration,
        operation: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
    {
        self.read_pool
            .submit(deadline, move |connection, _target| {
                operation(connection).map_err(read_lane_storage_error)
            })
            .await
            .map_err(Error::from)
    }

    /// Runs a pure inspection read under the shared pool's tool-class cap.
    /// Its fixed pool deadline is likewise intentional for the synchronous compatibility port.
    pub(crate) fn read_tool<T>(
        &self,
        operation: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
    {
        self.read_pool
            .submit_tool_blocking(
                self.read_pool.request_deadline(),
                move |connection, _target| Ok(operation(connection)),
            )
            .map_err(Error::from)?
    }

    /// Call only from backend-owned blocking code paths.
    ///
    /// Accepted risk: this is enforced as a crate-internal contract rather
    /// than a runtime assert because `SharedDb` is only called from owned
    /// blocking code paths inside `atm-storage-rusqlite`.
    pub(crate) fn with_connection<T>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        debug_assert_blocking_only("SharedDb::with_connection");
        self.writer_queue.with_connection(operation)
    }

    /// Call only from backend-owned blocking code paths.
    ///
    /// Accepted risk: this is enforced as a crate-internal contract rather
    /// than a runtime assert because `SharedDb` is only called from owned
    /// blocking code paths inside `atm-storage-rusqlite`.
    pub(crate) fn with_transaction<T>(
        &self,
        operation: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        debug_assert_blocking_only("SharedDb::with_transaction");
        self.writer_queue.with_connection(|connection| {
            // Acquire the SQLite writer lock up front so concurrent write paths
            // wait under the configured busy_timeout instead of failing during
            // deferred lock escalation on slower Windows schedulers.
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|error| {
                    sqlite_error(
                        self.target.as_ref(),
                        "failed to open sqlite immediate transaction",
                        error,
                    )
                })?;
            let value = operation(&transaction)?;
            transaction.commit().map_err(|error| {
                sqlite_error(
                    self.target.as_ref(),
                    "failed to commit sqlite transaction",
                    error,
                )
            })?;
            Ok(value)
        })
    }

    pub(crate) fn submit_upsert_message(&self, record: Message) -> Result<bool, Error> {
        self.submit_upsert_message_with_provenance(record, atm_storage::MessageWriteOrigin::Local)
    }

    pub(crate) fn submit_upsert_message_with_provenance(
        &self,
        record: Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<bool, Error> {
        let outcome = self
            .submit_message_admission(record, provenance)?
            .operation?;
        match outcome.task_rejection {
            Some(error) => Err(error),
            None => Ok(outcome.existing.is_none()),
        }
    }

    pub(crate) fn submit_message_admission(
        &self,
        record: Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<MessageAdmissionOutcome>, Error> {
        validate_upsert_message_request(&record)?;
        let committed = self.writer.submit_committed(WriteOp::UpsertMessage {
            record: Box::new(record),
            provenance,
        })?;
        Ok(committed.and_then(admission_from_upsert_result))
    }

    /// Submits a feature-owned writer operation without exposing the writer
    /// handle or its transaction lifecycle outside this state root.
    pub(crate) fn submit_writer_op(&self, operation: WriteOp) -> Result<WriteOpResult, Error> {
        self.writer.submit(operation)
    }

    pub(crate) fn submit_committed_writer_op(
        &self,
        operation: WriteOp,
    ) -> Result<atm_storage::CommittedTaskWrite<WriteOpResult>, Error> {
        self.writer.submit_committed(operation)
    }

    pub(crate) fn submit_search(
        &self,
        query: atm_storage::MessageSearchQuery,
    ) -> Result<atm_storage::MessageSearchPage, Error> {
        self.search_reader.submit(query)
    }

    pub(crate) async fn submit_search_async(
        &self,
        query: atm_storage::MessageSearchQuery,
        deadline: std::time::Duration,
    ) -> Result<atm_storage::MessageSearchPage, Error> {
        self.search_reader.submit_async(query, deadline).await
    }

    pub(crate) async fn submit_upsert_message_async(
        &self,
        record: Message,
    ) -> Result<Option<Message>, Error> {
        self.submit_upsert_message_with_provenance_async(
            record,
            atm_storage::MessageWriteOrigin::Local,
        )
        .await
    }

    pub(crate) async fn submit_upsert_message_with_provenance_async(
        &self,
        record: Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<Option<Message>, Error> {
        self.submit_message_admission_async(record, provenance)
            .await?
            .operation
            .map(|outcome| outcome.existing)
    }

    pub(crate) async fn submit_message_admission_async(
        &self,
        record: Message,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<MessageAdmissionOutcome>, Error> {
        validate_upsert_message_request(&record)?;
        let committed = self
            .writer
            .submit_committed_async(WriteOp::UpsertMessage {
                record: Box::new(record),
                provenance,
            })
            .await?;
        Ok(committed.and_then(admission_from_upsert_result))
    }

    pub(crate) async fn submit_read_display_state_async(
        &self,
        mailbox: atm_storage::MailboxScope,
        message_ids: Vec<atm_storage::MessageKey>,
        seen_watermark: Option<atm_storage::IsoTimestamp>,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<(), Error> {
        match self
            .writer
            .submit_async(WriteOp::ApplyReadDisplayState {
                mailbox,
                message_ids,
                seen_watermark,
                provenance,
            })
            .await?
        {
            WriteOpResult::ReadDisplayStateApplied => Ok(()),
            other => Err(atm_error::atm_daemon_unavailable_default(format!(
                "sqlite writer returned the wrong result for async read display state: {other:?}"
            ))),
        }
    }

    pub(crate) fn submit_delete_message(
        &self,
        key: atm_storage::MessageKey,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<(), Error> {
        match self
            .writer
            .submit(WriteOp::DeleteMessage { key, provenance })?
        {
            WriteOpResult::MessageDeleted => Ok(()),
            other => Err(atm_error::atm_daemon_unavailable_default(format!(
                "sqlite writer returned the wrong result for message deletion: {other:?}"
            ))),
        }
    }

    pub(crate) async fn submit_template_message_admission_async(
        &self,
        admission: TemplateMessageAdmission,
    ) -> Result<atm_storage::CommittedTaskWrite<MessageAdmissionOutcome>, Error> {
        admission.validate()?;
        let committed = self
            .writer
            .submit_committed_async(WriteOp::AdmitTemplateMessage(Box::new(admission)))
            .await?;
        Ok(committed.and_then(admission_from_template_result))
    }

    pub(crate) fn submit_upsert_messages_atomically(
        &self,
        records: Vec<Message>,
    ) -> Result<(), Error> {
        if records.is_empty() {
            return Ok(());
        }
        for record in &records {
            validate_upsert_message_request(record)?;
        }
        let result = self.writer.submit(WriteOp::UpsertMessages(records))?;
        match result {
            WriteOpResult::UpsertMessages => Ok(()),
            WriteOpResult::ReadDisplayStateApplied
            | WriteOpResult::MessageDeleted
            | WriteOpResult::UpsertMessage { .. }
            | WriteOpResult::Acknowledged(_)
            | WriteOpResult::TemplateRegistration(_)
            | WriteOpResult::DecomposedMessageAdmission(_)
            | WriteOpResult::TemplateMessageAdmission { .. }
            | WriteOpResult::TaskMoved(_)
            | WriteOpResult::DiagnosticsRecorded
            | WriteOpResult::HarnessSessionStored(_)
            | WriteOpResult::DiagnosticsPruned(_) => {
                Err(atm_error::atm_daemon_unavailable_default(
                    "sqlite writer returned the wrong result for atomic message commit",
                ))
            }
        }
    }

    pub(crate) fn submit_acknowledgement(
        &self,
        source: AcknowledgementSource,
        builder: std::sync::Arc<dyn AcknowledgementReplyBuilder>,
    ) -> Result<AcknowledgementCommit, Error> {
        match self.writer.submit(WriteOp::Acknowledge {
            source,
            builder,
            provenance: atm_storage::MessageWriteOrigin::Local,
        })? {
            WriteOpResult::Acknowledged(commit) => Ok(*commit),
            WriteOpResult::ReadDisplayStateApplied
            | WriteOpResult::MessageDeleted
            | WriteOpResult::UpsertMessage { .. }
            | WriteOpResult::UpsertMessages
            | WriteOpResult::TemplateRegistration(_)
            | WriteOpResult::DecomposedMessageAdmission(_)
            | WriteOpResult::TemplateMessageAdmission { .. }
            | WriteOpResult::TaskMoved(_)
            | WriteOpResult::DiagnosticsRecorded
            | WriteOpResult::HarnessSessionStored(_)
            | WriteOpResult::DiagnosticsPruned(_) => {
                Err(atm_error::atm_daemon_unavailable_default(
                    "sqlite writer returned the wrong result for acknowledgement admission",
                ))
            }
        }
    }

    pub(crate) async fn submit_acknowledgement_async(
        &self,
        source: AcknowledgementSource,
        builder: std::sync::Arc<dyn AcknowledgementReplyBuilder>,
        provenance: atm_storage::MessageWriteOrigin,
    ) -> Result<atm_storage::CommittedTaskWrite<AcknowledgementCommit>, Error> {
        let committed = self
            .writer
            .submit_committed_async(WriteOp::Acknowledge {
                source,
                builder,
                provenance,
            })
            .await?;
        Ok(committed.and_then(|result| match result {
            WriteOpResult::Acknowledged(commit) => Ok(*commit),
            WriteOpResult::ReadDisplayStateApplied
            | WriteOpResult::MessageDeleted
            | WriteOpResult::UpsertMessage { .. }
            | WriteOpResult::UpsertMessages
            | WriteOpResult::TemplateRegistration(_)
            | WriteOpResult::DecomposedMessageAdmission(_)
            | WriteOpResult::TemplateMessageAdmission { .. }
            | WriteOpResult::TaskMoved(_)
            | WriteOpResult::DiagnosticsRecorded
            | WriteOpResult::HarnessSessionStored(_)
            | WriteOpResult::DiagnosticsPruned(_) => {
                Err(atm_error::atm_daemon_unavailable_default(
                    "sqlite writer returned the wrong result for async acknowledgement admission",
                ))
            }
        }))
    }

    pub(crate) fn mailbox_reader(&self) -> Arc<dyn AsyncMailboxReader + Send + Sync> {
        Arc::clone(&self.mailbox_reader)
    }

    pub(crate) fn task_ledger_reader(
        &self,
    ) -> Arc<dyn atm_storage::AsyncTaskLedgerReader + Send + Sync> {
        Arc::clone(&self.task_ledger_reader)
    }

    pub(crate) fn error(&self, message: impl Into<String>, source: RusqliteError) -> Error {
        sqlite_error(self.target.as_ref(), message, source)
    }
}

impl std::fmt::Debug for SharedDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedDb")
            .field("target", &self.target.display())
            .finish()
    }
}

fn debug_assert_blocking_only(method: &str) {
    #[cfg(not(debug_assertions))]
    let _ = method;
    #[cfg(debug_assertions)]
    {
        let current_thread = std::thread::current();
        let thread_name = current_thread.name().unwrap_or("<unnamed>");
        debug_assert!(
            !thread_name.starts_with("tokio-runtime-worker"),
            "{method} must run from a blocking code path; enter spawn_blocking before borrowing sqlite state"
        );
    }
}

pub(crate) fn configure_connection(
    connection: &mut Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    // Bound SQLite lock waits so contention returns an actionable ATM timeout
    // instead of hanging an adapter thread indefinitely. This is derived
    // from the neutral `atm_storage::request_budget::SERVER_REQUEST_BUDGET` so a
    // writer-lock wait can never by itself consume the entire per-request
    // budget the Tokio/Axum server enforces around this call; a busy
    // timeout at or above that budget would mean a lock wait could never
    // succeed inside it.
    connection
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|error| sqlite_error(target, "failed to configure sqlite busy timeout", error))?;
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(|error| sqlite_error(target, "failed to enable sqlite foreign keys", error))?;
    Ok(())
}

/// WAL is durable database state, not per-connection request setup. Configure
/// it once when the sole writer owns startup; readers only need their local
/// timeout and foreign-key settings.
fn enable_write_ahead_log(
    connection: &mut Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    #[cfg(test)]
    let enable_wal = !matches!(target, SharedDbTarget::InMemory { .. });
    #[cfg(not(test))]
    let enable_wal = true;
    if enable_wal {
        // `PRAGMA journal_mode = WAL` returns the selected mode. Use a query
        // rather than Rusqlite's execute-only pragma helper, which correctly
        // rejects result-producing pragmas.
        let journal_mode = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| {
                sqlite_error(target, "failed to enable sqlite wal journal mode", error)
            })?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(atm_error::atm_mailbox_write_failed(format!(
                "SQLite declined WAL journal mode for {} (reported {journal_mode:?})",
                target.display()
            )));
        }
    }
    Ok(())
}

pub(crate) fn open_connection_for_target(target: &SharedDbTarget) -> Result<Connection, Error> {
    let mut connection = match target {
        SharedDbTarget::Path(path) => {
            // Accepted risk: sqlite connection open is a process-init boundary
            // operation and may block on the host filesystem before runtime
            // request handling starts.
            Connection::open(path).map_err(|error| sqlite_open_error(target, error))?
        }
        #[cfg(test)]
        SharedDbTarget::InMemory { uri } => Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|error| sqlite_open_error(target, error))?,
    };
    configure_connection(&mut connection, target)?;
    #[cfg(test)]
    record_opened_connection(target);
    Ok(connection)
}

/// Opens a connection which is physically read-only for durable databases and
/// configured defensively for the bounded reader lanes.
pub(crate) fn open_writer_connection_for_target(
    target: &SharedDbTarget,
) -> Result<Connection, Error> {
    let mut connection = open_connection_for_target(target)?;
    enable_write_ahead_log(&mut connection, target)?;
    connection
        .pragma_update(None, "cache_size", -WRITER_CACHE_KIB)
        .map_err(|error| sqlite_error(target, "failed to configure SQLite writer cache", error))?;
    Ok(connection)
}

pub(crate) fn ensure_schema(
    connection: &mut Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    ensure_mail_messages_message_id_compat(connection, target)?;
    connection
        .execute_batch(DB_MIGRATIONS)
        .map_err(|error| sqlite_error(target, "failed to initialize sqlite schema", error))?;
    ensure_mail_message_columns(connection, target)?;
    crate::template_catalog_schema::ensure_schema(connection, target)?;
    // Runs after every additive column migration so the rebuilt table can be
    // populated from a legacy table that already carries the current column
    // set, and before the search projections, which read `mail_messages`.
    crate::mail_messages_schema::ensure_mail_messages_message_text_nullable(connection, target)?;
    crate::search_schema::ensure_schema(connection, target)?;
    ensure_team_roster_columns(connection, target)?;
    crate::team_roster_schema::ensure_team_roster_harness_values(connection, target)?;
    crate::template_override_migration::ensure_team_nudge_template_override_columns(
        connection, target,
    )?;
    crate::template_override_migration::remove_template_override_kind_check(connection, target)?;
    ensure_mail_message_states_nudge_columns(connection, target)?;
    crate::graft_receiver_endpoint_schema::ensure_schema(connection, target)?;
    crate::task_store::ensure_schema(connection, target)?;
    crate::hook_schema::ensure_schema(connection, target)?;
    let normalized = crate::writer::normalize_legacy_assignment_markers(connection, target)?;
    if normalized > 0 {
        tracing::info!(
            subsystem = "atm_storage.task_assignment_migration",
            action = "normalize_legacy_assignment_markers",
            outcome = "ok",
            affected_rows = normalized,
            "normalized legacy assignment acknowledgement and nudge markers"
        );
    }
    ensure_column(
        connection,
        target,
        "peer_trusted_peers",
        "https_port",
        "ALTER TABLE peer_trusted_peers ADD COLUMN https_port INTEGER NOT NULL DEFAULT 43101 CHECK(https_port BETWEEN 1 AND 65535);",
    )?;
    crate::schema_version::ensure_schema_version(connection, target)?;
    Ok(())
}

fn ensure_mail_message_columns(
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    const MAIL_MESSAGE_COLUMNS: &[(&str, &str, &str)] = &[
        (
            "mail_messages",
            "from_agent",
            "ALTER TABLE mail_messages ADD COLUMN from_agent TEXT NULL;",
        ),
        (
            "mail_messages",
            "source_chat_id",
            "ALTER TABLE mail_messages ADD COLUMN source_chat_id TEXT NULL;",
        ),
        (
            "mail_messages",
            "destination_chat_id",
            "ALTER TABLE mail_messages ADD COLUMN destination_chat_id TEXT NULL;",
        ),
        (
            "mail_messages",
            "message_text",
            "ALTER TABLE mail_messages ADD COLUMN message_text TEXT NULL;",
        ),
        (
            "mail_messages",
            "summary",
            "ALTER TABLE mail_messages ADD COLUMN summary TEXT NULL;",
        ),
        (
            "mail_messages",
            "message_at",
            "ALTER TABLE mail_messages ADD COLUMN message_at TEXT NULL;",
        ),
        (
            "mail_messages",
            "message_id",
            "ALTER TABLE mail_messages ADD COLUMN message_id TEXT NULL;",
        ),
    ];
    ensure_columns(connection, target, MAIL_MESSAGE_COLUMNS)
}

fn ensure_team_roster_columns(
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    const TEAM_ROSTER_COLUMNS: &[(&str, &str, &str)] = &[
        (
            "team_roster",
            "member_kind",
            "ALTER TABLE team_roster ADD COLUMN member_kind TEXT NOT NULL DEFAULT 'permanent';",
        ),
        (
            "team_roster",
            "harness",
            "ALTER TABLE team_roster ADD COLUMN harness TEXT NOT NULL DEFAULT 'claude-code';",
        ),
        (
            "team_roster",
            "agent_type",
            "ALTER TABLE team_roster ADD COLUMN agent_type TEXT NOT NULL DEFAULT '';",
        ),
        (
            "team_roster",
            "model",
            "ALTER TABLE team_roster ADD COLUMN model TEXT NOT NULL DEFAULT '';",
        ),
        (
            "team_roster",
            "metadata_json",
            "ALTER TABLE team_roster ADD COLUMN metadata_json TEXT NOT NULL DEFAULT '{}';",
        ),
        (
            "team_roster",
            "harness_session_json",
            "ALTER TABLE team_roster ADD COLUMN harness_session_json TEXT;",
        ),
    ];
    ensure_columns(connection, target, TEAM_ROSTER_COLUMNS)
}

fn ensure_mail_message_states_nudge_columns(
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    const NUDGE_COLUMNS: &[(&str, &str, &str)] = &[
        (
            "mail_message_states",
            "nudge_pending_at",
            "ALTER TABLE mail_message_states ADD COLUMN nudge_pending_at TEXT NULL;",
        ),
        (
            "mail_message_states",
            "nudge_attempts",
            "ALTER TABLE mail_message_states ADD COLUMN nudge_attempts INTEGER NOT NULL DEFAULT 0;",
        ),
    ];
    ensure_columns(connection, target, NUDGE_COLUMNS)?;
    // Partial index: only rows currently awaiting a deferred nudge are
    // indexed, keeping claim_next_pending's ORDER BY message_key scan cheap
    // without paying index-maintenance cost on the (much larger) steady
    // state of already-delivered rows. Created here (post column-migration)
    // rather than in DB_MIGRATIONS because ensure_schema runs DB_MIGRATIONS
    // before the column-migration functions, and the index depends on the
    // nudge_pending_at column existing.
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_mail_message_states_pending
                ON mail_message_states(team, agent, message_key)
                WHERE nudge_pending_at IS NOT NULL;",
        )
        .map_err(|error| {
            sqlite_error(
                target,
                "failed to create pending-nudge partial index",
                error,
            )
        })
}

fn ensure_mail_messages_message_id_compat(
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    if !table_exists(connection, target, "mail_messages")? {
        return Ok(());
    }
    ensure_column(
        connection,
        target,
        "mail_messages",
        "message_id",
        "ALTER TABLE mail_messages ADD COLUMN message_id TEXT NULL;",
    )
}

fn table_exists(
    connection: &Connection,
    target: &SharedDbTarget,
    table: &str,
) -> Result<bool, Error> {
    connection
        .query_row(
            "SELECT COUNT(1) FROM sqlite_master WHERE type = 'table' AND name = ?1;",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .map_err(|error| {
            sqlite_error(
                target,
                format!("failed to inspect sqlite table existence for {table}"),
                error,
            )
        })
}

fn json_error(message: impl Into<String>, source: serde_json::Error) -> Error {
    let message: String = message.into();
    atm_error::atm_message_validation_failed_default(message).with_source(source)
}

pub(crate) fn serialize_json<T: serde::Serialize>(value: &T, what: &str) -> Result<String, Error> {
    serde_json::to_string(value)
        .map_err(|error| json_error(format!("failed to encode {what}"), error))
}

pub(crate) fn deserialize_json<T: serde::de::DeserializeOwned>(
    value: &str,
    what: &str,
) -> Result<T, Error> {
    serde_json::from_str(value)
        .map_err(|error| json_error(format!("failed to decode {what}"), error))
}

pub(crate) fn sqlite_thread_mode(mode: Option<ThreadMode>) -> Option<&'static str> {
    match mode {
        Some(ThreadMode::AddDetails) => Some("add-details"),
        Some(ThreadMode::Supersede) => Some("supersede"),
        None => None,
    }
}

/// Maps the writer's committed `UpsertMessage` result to the admission outcome
/// shared by the sync and async entry points.
fn admission_from_upsert_result(result: WriteOpResult) -> Result<MessageAdmissionOutcome, Error> {
    match result {
        WriteOpResult::UpsertMessage {
            inserted: true,
            already_closed,
            task_assignee,
            queued_position,
            reassign_notice,
            task_rejection,
            task_events,
            ..
        } => Ok(MessageAdmissionOutcome {
            existing: None,
            already_closed,
            task_assignee,
            queued_position,
            reassign_notice: reassign_notice.map(|notice| *notice),
            task_rejection,
            task_events,
        }),
        WriteOpResult::UpsertMessage {
            inserted: false,
            existing: Some(existing),
            ..
        } => Ok(MessageAdmissionOutcome::passive(Some(*existing))),
        WriteOpResult::UpsertMessage {
            inserted: false,
            existing: None,
            ..
        } => Err(atm_error::atm_daemon_unavailable_default(
            "sqlite writer reported a duplicate without its retained record",
        )),
        other => Err(atm_error::atm_daemon_unavailable_default(format!(
            "sqlite writer returned the wrong result for message upsert: {other:?}"
        ))),
    }
}

/// Maps the writer's committed template admission result to the admission
/// outcome.
fn admission_from_template_result(result: WriteOpResult) -> Result<MessageAdmissionOutcome, Error> {
    match result {
        WriteOpResult::TemplateMessageAdmission {
            inserted: true,
            task_assignee,
            queued_position,
            reassign_notice,
            task_rejection,
            task_events,
            ..
        } => Ok(MessageAdmissionOutcome {
            existing: None,
            already_closed: None,
            task_assignee,
            queued_position,
            reassign_notice: reassign_notice.map(|message| *message),
            task_rejection,
            task_events,
        }),
        WriteOpResult::TemplateMessageAdmission {
            inserted: false,
            existing: Some(existing),
            ..
        } => Ok(MessageAdmissionOutcome::passive(Some(*existing))),
        WriteOpResult::TemplateMessageAdmission {
            inserted: false,
            existing: None,
            ..
        } => Err(atm_error::atm_daemon_unavailable_default(
            "sqlite writer reported a duplicate template admission without its retained record",
        )),
        other => Err(atm_error::atm_daemon_unavailable_default(format!(
            "sqlite writer returned the wrong result for template message admission: {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::observability::NullSqliteObservability;
    use crate::shared_db_reader_lanes::open_read_connection_for_target;

    const SERIAL_WRITER_BORROWS: usize = 32;

    fn committed_task_event() -> atm_storage::TaskEventRow {
        atm_storage::TaskEventRow {
            team: "admission-team".parse().expect("team"),
            task_id: "admission-task".parse().expect("task id"),
            assignee: "admission-agent".parse().expect("agent"),
            seq: 1,
            at: atm_storage::IsoTimestamp::now(),
            event: atm_storage::TaskEventKind::Assigned,
            from_state: None,
            to_state: None,
            actor: atm_storage::TaskActor::Daemon,
            message_id: None,
            outcome: None,
            marker: None,
            detail: None,
        }
    }

    fn committed(result: WriteOpResult) -> atm_storage::CommittedTaskWrite<WriteOpResult> {
        atm_storage::CommittedTaskWrite {
            operation: Ok(result),
            task_events: vec![committed_task_event()],
        }
    }

    /// No-Claim: proves the shared admission mappers and `and_then` carry the
    /// committed audit rows; it does not prove the writer emits those rows.
    #[test]
    fn admission_mappers_keep_committed_task_events_on_success_and_error() {
        let inserted = committed(WriteOpResult::UpsertMessage {
            inserted: true,
            existing: None,
            already_closed: None,
            task_assignee: Some("admission-agent".parse().expect("agent")),
            queued_position: Some(2),
            reassign_notice: None,
            task_rejection: None,
            task_events: vec![committed_task_event()],
        })
        .and_then(admission_from_upsert_result);
        assert_eq!(inserted.task_events.len(), 1);
        let outcome = inserted.operation.expect("inserted admission");
        assert!(outcome.existing.is_none());
        assert_eq!(outcome.queued_position, Some(2));
        assert_eq!(outcome.task_events.len(), 1);

        let template = committed(WriteOpResult::TemplateMessageAdmission {
            inserted: false,
            existing: None,
            task_assignee: None,
            queued_position: None,
            reassign_notice: None,
            task_rejection: None,
            task_events: Vec::new(),
        })
        .and_then(admission_from_template_result);
        assert_eq!(template.task_events.len(), 1);
        assert!(
            template
                .operation
                .expect_err("duplicate without retained record")
                .message()
                .contains("duplicate template admission without its retained record")
        );

        let wrong_upsert =
            committed(WriteOpResult::DiagnosticsRecorded).and_then(admission_from_upsert_result);
        assert_eq!(wrong_upsert.task_events.len(), 1);
        assert!(
            wrong_upsert
                .operation
                .expect_err("wrong result")
                .message()
                .contains("wrong result for message upsert")
        );

        let wrong_template =
            committed(WriteOpResult::UpsertMessages).and_then(admission_from_template_result);
        assert_eq!(wrong_template.task_events.len(), 1);
        assert!(wrong_template.operation.is_err());
    }

    fn count_probe_rows(db: &SharedDb) -> Result<i64, Error> {
        db.with_connection(|connection| {
            connection
                .query_row("SELECT COUNT(*) FROM mail_messages", [], |row| row.get(0))
                .map_err(|error| sqlite_error(db.target(), "failed to count probe rows", error))
        })
    }

    #[test]
    fn serial_writer_queue_reuses_its_one_connection_for_blocking_borrows() {
        let db = SharedDb::open_in_memory_for_test().expect("in-memory sqlite boundary");
        reset_opened_connection_count(db.target());

        for _ in 0..SERIAL_WRITER_BORROWS {
            count_probe_rows(&db).expect("serialized writer read succeeds");
        }

        assert_eq!(
            opened_connection_count(db.target()),
            0,
            "the serial writer queue owns the already-open writer connection"
        );
    }

    #[test]
    fn concurrent_blocking_borrows_share_the_serial_writer_connection() {
        let db = SharedDb::open_in_memory_for_test().expect("in-memory sqlite boundary");
        // The writer queue is assembled before the test counter is reset.
        count_probe_rows(&db).expect("control-path read succeeds");
        reset_opened_connection_count(db.target());

        let barrier = Arc::new(std::sync::Barrier::new(SERIAL_WRITER_BORROWS));
        std::thread::scope(|scope| {
            for _ in 0..SERIAL_WRITER_BORROWS {
                let db = db.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    count_probe_rows(&db).expect("control-path read succeeds");
                });
            }
        });
        assert_eq!(opened_connection_count(db.target()), 0);

        reset_opened_connection_count(db.target());
        for _ in 0..SERIAL_WRITER_BORROWS {
            count_probe_rows(&db).expect("serialized writer read succeeds");
        }
        assert_eq!(
            opened_connection_count(db.target()),
            0,
            "the serial writer queue remains the sole blocking connection"
        );
    }

    #[test]
    fn failed_serial_writer_borrow_keeps_the_queue_available() {
        let db = SharedDb::open_in_memory_for_test().expect("in-memory sqlite boundary");
        reset_opened_connection_count(db.target());

        let failure = db
            .with_connection(|_| Err::<(), _>(atm_error::atm_mailbox_write_failed("probe failure")))
            .expect_err("the probe operation fails");
        assert!(atm_error::render(&failure).starts_with("probe failure"));
        count_probe_rows(&db).expect("control-path read succeeds");

        assert_eq!(
            opened_connection_count(db.target()),
            0,
            "a returned operation error does not create a competing writer connection"
        );
    }

    #[test]
    fn sqlite_constraint_violations_keep_the_sqlite_cause() {
        let database = tempfile::NamedTempFile::new().expect("temporary database");
        let target = SharedDbTarget::Path(database.path().to_path_buf());
        let writer = open_connection_for_target(&target).expect("writer connection");
        writer
            .execute_batch("CREATE TABLE probe (value TEXT NOT NULL);")
            .expect("create fixture table");
        let failure = writer
            .execute("INSERT INTO probe (value) VALUES (NULL)", [])
            .expect_err("NOT NULL constraint must fail");
        let error = sqlite_error(&target, "failed to persist probe", failure);
        assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
        assert!(atm_error::render(&error).starts_with("failed to persist probe"));
        assert_eq!(
            atm_error::ErrorWire::of(&error).cause.as_deref(),
            Some("NOT NULL constraint failed: probe.value"),
            "the raw SQLite failure must survive as the machine-preserved cause"
        );
    }

    #[test]
    fn json_errors_keep_the_serde_cause() {
        let failure = serde_json::from_str::<serde_json::Value>("{").expect_err("invalid json");
        let error = json_error("failed to decode probe", failure);
        assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .is_some_and(|cause| cause.contains("EOF"))
        );
    }

    #[test]
    fn defensive_reader_connection_rejects_writes() {
        let database = tempfile::NamedTempFile::new().expect("temporary database");
        let target = SharedDbTarget::Path(database.path().to_path_buf());
        let writer = open_connection_for_target(&target).expect("writer connection");
        writer
            .execute_batch("CREATE TABLE read_only_probe (value INTEGER);")
            .expect("create fixture table");
        let reader = open_read_connection_for_target(&target).expect("defensive reader");
        assert!(
            reader
                .execute("INSERT INTO read_only_probe (value) VALUES (1)", [])
                .is_err(),
            "reader lanes must reject writes through query_only/READ_ONLY"
        );
    }

    #[test]
    fn ensure_schema_drops_the_retired_peer_sync_policy_table() {
        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-peer-sync-retirement-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let mut connection = open_connection_for_target(&target).expect("open connection");
        connection
            .execute_batch(
                "CREATE TABLE peer_sync_policies (
                    host TEXT NOT NULL PRIMARY KEY,
                    max_message_age_seconds INTEGER NOT NULL,
                    max_batch_messages INTEGER NOT NULL
                 );
                 CREATE INDEX idx_peer_sync_policies_host ON peer_sync_policies(host);",
            )
            .expect("create legacy peer sync configuration");

        ensure_schema(&mut connection, &target).expect("migrate schema");

        assert!(
            !table_exists(&connection, &target, "peer_sync_policies")
                .expect("inspect retired table"),
            "AK.2 must remove the obsolete worker policy from existing databases"
        );
    }

    #[test]
    fn ensure_schema_adds_the_message_key_lookup_index_for_post_commit_dispatch() {
        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-message-key-index-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let mut connection = open_connection_for_target(&target).expect("open connection");
        ensure_schema(&mut connection, &target).expect("initialize schema");
        connection
            .execute_batch("DROP INDEX idx_mail_messages_message_key;")
            .expect("simulate database created before the lookup index");

        ensure_schema(&mut connection, &target).expect("upgrade existing schema");

        let plan: String = connection
            .query_row(
                "EXPLAIN QUERY PLAN
                 SELECT team, agent, envelope_json
                 FROM mail_messages
                 WHERE message_key = ?1;",
                ["atm:01J00000000000000000000000"],
                |row| row.get(3),
            )
            .expect("explain message-key lookup");
        assert!(
            plan.contains("idx_mail_messages_message_key"),
            "post-commit message lookup must remain indexed instead of scanning a growing mailbox: {plan}"
        );
    }
    #[test]
    fn configured_busy_timeout_never_reaches_the_server_request_budget() {
        assert_eq!(
            SQLITE_BUSY_TIMEOUT,
            atm_storage::request_budget::SERVER_REQUEST_BUDGET - BUSY_TIMEOUT_MARGIN
        );

        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-busy-timeout-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let connection = open_connection_for_target(&target).expect("open connection");

        let configured_ms: i64 = connection
            .query_row("PRAGMA busy_timeout;", [], |row| row.get(0))
            .expect("read configured sqlite busy_timeout");

        let expected_ms =
            i64::try_from(SQLITE_BUSY_TIMEOUT.as_millis()).expect("busy timeout millis fit in i64");
        assert_eq!(
            configured_ms, expected_ms,
            "sqlite busy_timeout must stay derived from the shared request budget"
        );

        let budget_ms =
            i64::try_from(atm_storage::request_budget::SERVER_REQUEST_BUDGET.as_millis())
                .expect("server budget millis fit in i64");
        assert!(
            configured_ms < budget_ms,
            "sqlite busy_timeout ({configured_ms}ms) must stay below the server \
             request budget ({budget_ms}ms), or a writer-lock wait could never \
             succeed inside one request"
        );
    }

    use std::sync::Barrier;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn serial_writer_queue_serializes_blocking_control_path_transactions() {
        let tempdir = tempfile::tempdir().expect("create temporary database directory");
        let db_path = tempdir.path().join("busy-timeout-contract.db");
        let db = Arc::new(
            SharedDb::open_with_observability(&db_path, Arc::new(NullSqliteObservability))
                .expect("open database"),
        );
        let (holder_ready_tx, holder_ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let holder_db = Arc::clone(&db);
        let (holder_done_tx, holder_done_rx) = mpsc::channel();
        let holder = thread::spawn(move || {
            holder_db
                .with_connection(|connection| {
                    let transaction = connection
                        .transaction_with_behavior(TransactionBehavior::Immediate)
                        .expect("acquire transaction");
                    holder_ready_tx.send(()).expect("signal held lock");
                    release_rx.recv().expect("test releases writer");
                    transaction.commit().expect("commit holder");
                    Ok(())
                })
                .expect("holder transaction succeeds");
            holder_done_tx.send(()).expect("holder finished");
        });
        holder_ready_rx.recv().expect("holder acquires lock");
        let (blocked_tx, blocked_rx) = mpsc::channel();
        db.writer_queue.signal_next_contention(blocked_tx);
        let (entered_tx, entered_rx) = mpsc::channel();
        let contender_db = Arc::clone(&db);
        let (contender_done_tx, contender_done_rx) = mpsc::channel();
        let contender = thread::spawn(move || {
            contender_db
                .with_transaction(|_transaction| {
                    entered_tx.send(()).expect("signal acquired queue");
                    Ok(())
                })
                .expect("queued transaction succeeds");
            contender_done_tx.send(()).expect("contender finished");
        });
        blocked_rx.recv().expect("contender observes held queue");
        assert!(
            matches!(entered_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "contender cannot enter while holder owns queue"
        );
        release_tx.send(()).expect("release holder");
        entered_rx.recv().expect("contender enters after release");
        holder_done_rx.recv().expect("holder completes");
        contender_done_rx.recv().expect("contender completes");
        holder.join().expect("holder thread completes");
        contender.join().expect("contender thread completes");
    }

    #[test]
    fn writer_initialization_persists_wal_for_later_reader_connections() {
        let tempdir = tempfile::tempdir().expect("create temporary database directory");
        let path = tempdir.path().join("wal.db");
        let target = SharedDbTarget::Path(path.clone());
        {
            let writer =
                open_writer_connection_for_target(&target).expect("open writer connection");
            let writer_mode: String = writer
                .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
                .expect("read writer journal mode");
            assert_eq!(writer_mode.to_ascii_lowercase(), "wal");
            let writer_cache_kib: i64 = writer
                .query_row("PRAGMA cache_size;", [], |row| row.get(0))
                .expect("read writer cache size");
            assert_eq!(writer_cache_kib, -WRITER_CACHE_KIB);

            let reader = open_connection_for_target(&target).expect("open reader connection");
            let reader_mode: String = reader
                .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
                .expect("read persisted journal mode");
            assert_eq!(reader_mode.to_ascii_lowercase(), "wal");
        }
    }

    #[test]
    fn concurrent_read_handles_do_not_fail_fast_at_an_arbitrary_reader_cap() {
        let db = Arc::new(SharedDb::open_in_memory_for_test().expect("open database"));
        let start = Arc::new(Barrier::new(9));
        thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..8 {
                let db = Arc::clone(&db);
                let start = Arc::clone(&start);
                workers.push(scope.spawn(move || {
                    start.wait();
                    db.with_connection(|connection| {
                        connection
                            .query_row("SELECT 1;", [], |row| row.get::<_, i64>(0))
                            .map_err(|error| db.error("concurrent reader failed", error))
                            .map(|_| ())
                    })
                }));
            }
            start.wait();
            for worker in workers {
                worker
                    .join()
                    .expect("reader thread panicked")
                    .expect("reader should succeed");
            }
        });
    }

    #[test]
    fn ensure_team_nudge_template_override_columns_migrates_legacy_empty_rows_to_disabled() {
        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-shared-db-test-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let connection = open_connection_for_target(&target).expect("open connection");
        connection
            .execute_batch(
                "CREATE TABLE team_nudge_template_overrides (
                    team_name TEXT NOT NULL,
                    template_kind TEXT NOT NULL,
                    template_body TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (team_name, template_kind)
                );",
            )
            .expect("create pre-migration table");
        connection
            .execute(
                "INSERT INTO team_nudge_template_overrides(
                    team_name, template_kind, template_body, updated_at
                 ) VALUES (?1, ?2, ?3, ?4);",
                rusqlite::params![
                    "test-team",
                    "delivery_ack",
                    "",
                    atm_storage::types::IsoTimestamp::now().to_string()
                ],
            )
            .expect("insert legacy empty-body row");

        crate::template_override_migration::ensure_team_nudge_template_override_columns(
            &connection,
            &target,
        )
        .expect("migrate override table");

        let mode_exists = connection
            .prepare("PRAGMA table_info(team_nudge_template_overrides);")
            .expect("prepare pragma")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query pragma")
            .filter_map(Result::ok)
            .any(|column| column == "mode");
        assert!(mode_exists, "schema upgrade should add the mode column");

        let mode: String = connection
            .query_row(
                "SELECT mode FROM team_nudge_template_overrides
                 WHERE team_name = ?1 AND template_kind = ?2;",
                rusqlite::params!["test-team", "delivery_ack"],
                |row| row.get(0),
            )
            .expect("query migrated mode");
        assert_eq!(mode, "disabled");
    }

    #[test]
    fn ensure_schema_preserves_pre_seven_retired_kinds_as_stale_and_is_idempotent() {
        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-shared-db-test-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let mut connection = open_connection_for_target(&target).expect("open connection");
        connection
            .execute_batch(
                "CREATE TABLE team_nudge_template_overrides (
                    team_name TEXT NOT NULL,
                    template_kind TEXT NOT NULL CHECK(template_kind IN (
                        'delivery', 'delivery_ack', 'delivery_task', 'delivery_task_ack',
                        'acknowledge', 'acknowledge_task'
                    )),
                    template_body TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (team_name, template_kind)
                );
                INSERT INTO team_nudge_template_overrides
                    (team_name, template_kind, template_body, updated_at)
                VALUES
                    ('test-team', 'delivery_task', '<old-task/>', '2026-09-05T00:00:00Z'),
                    ('test-team', 'delivery_ack', '<delivery-ack/>', '2026-09-05T00:00:00Z');",
            )
            .expect("create six-kind table");

        ensure_schema(&mut connection, &target).expect("migrate six-kind table");

        let row_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM team_nudge_template_overrides WHERE team_name = 'test-team';",
                [],
                |row| row.get(0),
            )
            .expect("count migrated rows");
        assert_eq!(
            row_count, 2,
            "retired rows must survive for doctor reporting"
        );
        let stale_kinds = connection
            .prepare(
                "SELECT template_kind FROM team_nudge_template_overrides
                 WHERE team_name = 'test-team' ORDER BY template_kind;",
            )
            .expect("prepare migrated kinds")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query migrated kinds")
            .collect::<Result<Vec<_>, _>>()
            .expect("read migrated kinds")
            .into_iter()
            .filter(|kind| {
                kind.parse::<atm_storage::BuiltInNudgeTemplateKind>()
                    .is_err()
            })
            .collect::<Vec<_>>();
        assert_eq!(stale_kinds, vec!["delivery_task"]);
        connection
            .execute(
                "INSERT INTO team_nudge_template_overrides
                    (team_name, template_kind, mode, template_body, updated_at)
                 VALUES ('test-team', 'queue_ack', 'override', '<queue-ack/>', '2026-09-05T00:00:00Z');",
                [],
            )
            .expect("new queue kind should satisfy migrated check");
        connection
            .execute(
                "INSERT INTO team_nudge_template_overrides
                    (team_name, template_kind, mode, template_body, updated_at)
                 VALUES ('test-team', 'task_ready', 'override', '<task-ready/>', '2026-09-05T00:00:00Z');",
                [],
            )
            .expect("new task transition kind should satisfy migrated check");
        let schema_sql: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'team_nudge_template_overrides';",
                [],
                |row| row.get(0),
            )
            .expect("read migrated schema");
        assert!(
            !schema_sql
                .to_ascii_lowercase()
                .contains("template_kind text not null check")
        );

        let schema_before_second_open = schema_sql.clone();
        ensure_schema(&mut connection, &target).expect("second schema ensure");
        let schema_after_second_open: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'team_nudge_template_overrides';",
                [],
                |row| row.get(0),
            )
            .expect("read schema after second open");
        assert_eq!(schema_after_second_open, schema_before_second_open);
        let row_count_after_second_open: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM team_nudge_template_overrides WHERE team_name = 'test-team';",
                [],
                |row| row.get(0),
            )
            .expect("count rows after second open");
        assert_eq!(row_count_after_second_open, 4);
    }

    #[test]
    fn ensure_schema_removes_seven_kind_check_without_changing_stale_rows() {
        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-shared-db-test-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let mut connection = open_connection_for_target(&target).expect("open connection");
        connection
            .execute_batch(
                "CREATE TABLE team_nudge_template_overrides (
                    team_name TEXT NOT NULL,
                    template_kind TEXT NOT NULL CHECK(template_kind IN (
                        'delivery', 'delivery_ack', 'queue', 'queue_ack', 'task',
                        'acknowledge', 'acknowledge_task'
                    )),
                    mode TEXT NOT NULL DEFAULT 'override'
                        CHECK(mode IN ('override', 'disabled')),
                    template_body TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (team_name, template_kind)
                );
                INSERT INTO team_nudge_template_overrides
                    (team_name, template_kind, mode, template_body, updated_at)
                VALUES ('test-team', 'task', 'override', X'003C6F6C642D7461736B2F3E',
                        '2026-09-05T00:00:00Z');",
            )
            .expect("create previous-consumer table");

        let before: (String, String, Vec<u8>, String) = connection
            .query_row(
                "SELECT template_kind, mode, CAST(template_body AS BLOB), updated_at
                 FROM team_nudge_template_overrides;",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("read stale row before migration");
        ensure_schema(&mut connection, &target).expect("remove kind constraint");
        let after: (String, String, Vec<u8>, String) = connection
            .query_row(
                "SELECT template_kind, mode, CAST(template_body AS BLOB), updated_at
                 FROM team_nudge_template_overrides;",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("read stale row after migration");
        assert_eq!(after, before, "the stale row must survive byte-for-byte");
        connection
            .execute(
                "INSERT INTO team_nudge_template_overrides
                    (team_name, template_kind, mode, template_body, updated_at)
                 VALUES ('test-team', 'task_ready', 'override', '<ready/>',
                         '2026-09-12T00:00:00Z');",
                [],
            )
            .expect("new task transition kind");

        ensure_schema(&mut connection, &target).expect("second schema ensure");
        let rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM team_nudge_template_overrides;",
                [],
                |row| row.get(0),
            )
            .expect("count rows after idempotent ensure");
        assert_eq!(rows, 2);
    }

    #[test]
    fn frozen_3_0_roster_consumer_reads_and_writes_after_registration_upgrade() {
        let mut connection = rusqlite::Connection::open_in_memory().expect("open legacy db");
        let target = SharedDbTarget::InMemory {
            uri: "frozen-3.0-roster".to_owned(),
        };
        connection.execute_batch(r#"CREATE TABLE team_roster (
    team_name TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    member_kind TEXT NOT NULL CHECK(member_kind IN ('permanent', 'ephemeral')),
    harness TEXT NOT NULL CHECK(harness IN ('claude-code', 'codex-cli', 'gemini-cli', 'opencode', 'hermes', 'python-graft')),
    agent_type TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    source TEXT,
    recipient_pane_id TEXT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (team_name, agent_name)
);"#).expect("install frozen 3.0 roster DDL");
        const OLD_INSERT: &str = "INSERT INTO team_roster
            (team_name, agent_name, member_kind, harness, updated_at)
            VALUES ('team', ?1, 'permanent', 'codex-cli', 'now')";
        connection
            .execute(OLD_INSERT, ["first"])
            .expect("previous consumer inserts before upgrade");
        ensure_schema(&mut connection, &target).expect("upgrade 3.0 schema");
        connection
            .execute(OLD_INSERT, ["second"])
            .expect("previous consumer inserts after upgrade");
        let count: i64 = connection.query_row(
            "SELECT count(*) FROM team_roster WHERE team_name = 'team' AND harness_session_json IS NULL",
            [],
            |row| row.get(0),
        ).expect("new column defaults to NULL for old and new rows");
        assert_eq!(count, 2);
        let roster: String = connection.query_row(
            "SELECT group_concat(agent_name ORDER BY agent_name) FROM team_roster WHERE team_name = 'team'",
            [],
            |row| row.get(0),
        ).expect("previous consumer can read both rows");
        assert_eq!(roster, "first,second");
    }

    #[test]
    fn ensure_mail_message_states_nudge_columns_migrates_legacy_rows_and_creates_the_partial_index()
    {
        let target = SharedDbTarget::InMemory {
            uri: format!(
                "file:atm-storage-rusqlite-shared-db-test-{}?mode=memory&cache=shared",
                NEXT_IN_MEMORY_DB_ID.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let connection = open_connection_for_target(&target).expect("open connection");
        connection
            .execute_batch(
                "CREATE TABLE mail_message_states (
                    team TEXT NOT NULL,
                    agent TEXT NOT NULL,
                    message_key TEXT NOT NULL,
                    read INTEGER NOT NULL DEFAULT 0 CHECK(read IN (0, 1)),
                    pending_ack_at TEXT NULL,
                    acknowledged_at TEXT NULL,
                    expires_at TEXT NULL,
                    deleted_at TEXT NULL,
                    updated_at TEXT NULL,
                    PRIMARY KEY (team, agent, message_key)
                 );",
            )
            .expect("create pre-AQ1 mail_message_states table");
        connection
            .execute(
                "INSERT INTO mail_message_states(team, agent, message_key, read, updated_at)
                 VALUES (?1, ?2, ?3, 0, ?4);",
                rusqlite::params![
                    "test-team",
                    "test-agent",
                    "atm:01J00000000000000000000001",
                    atm_storage::types::IsoTimestamp::now().to_string()
                ],
            )
            .expect("insert legacy row");

        ensure_mail_message_states_nudge_columns(&connection, &target)
            .expect("migrate mail_message_states nudge columns");

        let columns: Vec<String> = connection
            .prepare("PRAGMA table_info(mail_message_states);")
            .expect("prepare pragma")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query pragma")
            .collect::<Result<_, _>>()
            .expect("decode pragma");
        assert!(
            columns.iter().any(|column| column == "nudge_pending_at"),
            "schema upgrade should add the nudge_pending_at column"
        );
        assert!(
            columns.iter().any(|column| column == "nudge_attempts"),
            "schema upgrade should add the nudge_attempts column"
        );

        let (read, nudge_pending_at, nudge_attempts): (i64, Option<String>, i64) = connection
            .query_row(
                "SELECT read, nudge_pending_at, nudge_attempts FROM mail_message_states
                 WHERE team = 'test-team' AND agent = 'test-agent'
                   AND message_key = 'atm:01J00000000000000000000001';",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("query migrated row");
        assert_eq!(
            read, 0,
            "the migration must preserve pre-existing column data"
        );
        assert!(nudge_pending_at.is_none());
        assert_eq!(nudge_attempts, 0);

        let index_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_mail_message_states_pending';",
                [],
                |row| row.get(0),
            )
            .expect("query sqlite_master");
        assert_eq!(
            index_count, 1,
            "the migration must create the pending-nudge partial index"
        );

        // Idempotent: running the migration again on an already-migrated
        // database must not error.
        ensure_mail_message_states_nudge_columns(&connection, &target)
            .expect("re-run migration idempotently");
    }
}
