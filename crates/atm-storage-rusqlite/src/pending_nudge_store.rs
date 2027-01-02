use crate::shared_db::SharedDb;
use atm_storage::contract::{MessageKey, NudgeClaim, QueueBatchResolution, QueueClaimBatch};
use atm_storage::schema::AtmMessageId;
use atm_storage::types::{IsoTimestamp, MemberKey};
use atm_storage::{MAX_NUDGE_ATTEMPTS, PendingNudgeStore, next_reminder_due};
use rusqlite::{OptionalExtension, Params, params};
use sc_error::Error;
use std::sync::Arc;

mod batch;

/// A queue item is open while unread, or while an acknowledgement is owed.
const OPEN_ITEM_SQL: &str =
    "(read = 0 OR (pending_ack_at IS NOT NULL AND acknowledged_at IS NULL)) AND deleted_at IS NULL";

const MEMBER_WHERE_SQL: &str = "team = ?1 AND agent = ?2 AND message_key = ?3";

#[derive(Debug)]
pub(crate) struct SqlitePendingNudgeStore {
    pub(crate) db: Arc<SharedDb>,
}

impl SqlitePendingNudgeStore {
    pub(crate) fn new(db: Arc<SharedDb>) -> Self {
        Self { db }
    }

    fn claim_at(&self, member: &MemberKey, now: IsoTimestamp) -> Result<Option<NudgeClaim>, Error> {
        self.db.with_transaction(|connection| {
            self.claim_in_transaction(connection, member, now, false)
        })
    }

    fn claim_in_transaction(
        &self,
        connection: &rusqlite::Transaction<'_>,
        member: &MemberKey,
        now: IsoTimestamp,
        special_only: bool,
    ) -> Result<Option<NudgeClaim>, Error> {
        let at_raw = now.to_string();
        let next_due = next_reminder_due(now).to_string();
        let special = if special_only {
            batch::SPECIAL_FILTER
        } else {
            "1"
        };
        connection
            .query_row(
                &format!(
                    "UPDATE mail_message_states
                     SET nudge_pending_at = ?5, updated_at = ?4
                     WHERE rowid = (
                         SELECT rowid FROM mail_message_states
                         WHERE team = ?1 AND agent = ?2 AND nudge_pending_at IS NOT NULL
                           AND nudge_pending_at <= ?4 AND {OPEN_ITEM_SQL} AND nudge_attempts < ?3
                           AND {special}
                         ORDER BY message_key ASC LIMIT 1
                     )
                     RETURNING message_key, nudge_attempts;"
                ),
                params![
                    member.team().as_str(),
                    member.agent().as_str(),
                    MAX_NUDGE_ATTEMPTS,
                    &at_raw,
                    &next_due,
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?)),
            )
            .optional()
            .map_err(|error| self.db.error("failed to claim next pending nudge", error))?
            .map(|(message_key, attempt)| {
                let msg = MessageKey::new(message_key)?.as_atm_message_id()?;
                Ok(NudgeClaim { msg, attempt })
            })
            .transpose()
    }

    fn requeue_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        member: &MemberKey,
        claim: &NudgeClaim,
        now: IsoTimestamp,
        lease: Option<&str>,
    ) -> Result<(), Error> {
        let key = MessageKey::from(claim.msg);
        let at_raw = now.to_string();
        let next_due = next_reminder_due(now).to_string();
        tx.execute(
            &format!(
                "UPDATE mail_message_states
                SET nudge_pending_at = CASE WHEN ?5 >= ?7 THEN ?8 ELSE ?4 END,
                    nudge_attempts = CASE WHEN ?5 >= ?7 THEN 0 ELSE ?5 END, updated_at = ?4
                WHERE {MEMBER_WHERE_SQL} AND nudge_pending_at IS NOT NULL
                  AND nudge_attempts = ?6 AND {OPEN_ITEM_SQL}
                  AND (?9 IS NULL OR nudge_pending_at = ?9)"
            ),
            params![
                member.team().as_str(),
                member.agent().as_str(),
                key.as_str(),
                &at_raw,
                claim.attempt + 1,
                claim.attempt,
                MAX_NUDGE_ATTEMPTS,
                &next_due,
                lease
            ],
        )
        .map_err(|error| self.db.error("failed to requeue pending nudge", error))?;
        Ok(())
    }

    fn update_pending(
        &self,
        sql: &str,
        params: impl Params,
        context: &str,
    ) -> Result<usize, Error> {
        self.db.with_transaction(|connection| {
            connection
                .execute(sql, params)
                .map_err(|error| self.db.error(context, error))
        })
    }
}

impl atm_storage::contract::sealed::Sealed for SqlitePendingNudgeStore {}

impl PendingNudgeStore for SqlitePendingNudgeStore {
    fn mark_pending(
        &self,
        member: &MemberKey,
        msg: &AtmMessageId,
        at: IsoTimestamp,
    ) -> Result<bool, Error> {
        let message_key = MessageKey::from(*msg);
        let at_raw = at.to_string();
        // An IMMEDIATE transaction (rather than an ad-hoc connection) so
        // concurrent callers wait under the configured busy_timeout instead
        // of hitting shared-cache SQLITE_LOCKED during deferred lock
        // escalation; see SharedDb::with_transaction.
        self.update_pending(
            &format!(
                "UPDATE mail_message_states
                     SET nudge_pending_at = ?4, nudge_attempts = 0, updated_at = ?4
                     WHERE {MEMBER_WHERE_SQL}
                       AND read = 0 AND deleted_at IS NULL;"
            ),
            params![
                member.team().as_str(),
                member.agent().as_str(),
                message_key.as_str(),
                &at_raw,
            ],
            "failed to mark pending nudge",
        )
        .map(|changed| changed == 1)
    }

    fn claim_next_pending(&self, member: &MemberKey) -> Result<Option<NudgeClaim>, Error> {
        self.claim_at(member, IsoTimestamp::now())
    }

    fn claim_special_pending(
        &self,
        member: &MemberKey,
        now: IsoTimestamp,
    ) -> Result<Option<NudgeClaim>, Error> {
        self.db
            .with_transaction(|connection| self.claim_in_transaction(connection, member, now, true))
    }

    fn lease_ordinary_batch(
        &self,
        member: &MemberKey,
        now: IsoTimestamp,
        lease_until: IsoTimestamp,
    ) -> Result<Option<QueueClaimBatch>, Error> {
        self.db.with_transaction(|tx| {
            let now_raw = now.to_string();
            let lease_raw = lease_until.to_string();
            let special_filter = batch::SPECIAL_FILTER;
            let sql = format!("SELECT message_key, nudge_attempts FROM mail_message_states
                WHERE team = ?1 AND agent = ?2 AND nudge_pending_at IS NOT NULL
                  AND {OPEN_ITEM_SQL} AND NOT ({special_filter})
                  AND nudge_pending_at <= ?3
                ORDER BY message_key");
            let mut statement = tx.prepare(&sql).map_err(|e| self.db.error("prepare batch lease", e))?;
            let rows = statement.query_map(params![member.team().as_str(), member.agent().as_str(), &now_raw], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
            }).map_err(|e| self.db.error("list batch lease", e))?;
            let mut claims = Vec::new();
            for row in rows {
                let (key, attempt) = row.map_err(|e| self.db.error("read batch lease", e))?;
                claims.push(NudgeClaim { msg: MessageKey::new(key)?.as_atm_message_id()?, attempt });
            }
            drop(statement);
            if claims.is_empty() { return Ok(None); }
            for claim in &claims {
                let key = MessageKey::from(claim.msg);
                tx.execute("UPDATE mail_message_states SET nudge_pending_at = ?4, updated_at = ?5
                    WHERE team = ?1 AND agent = ?2 AND message_key = ?3 AND nudge_pending_at IS NOT NULL",
                    params![member.team().as_str(), member.agent().as_str(), key.as_str(), &lease_raw, &now_raw])
                    .map_err(|e| self.db.error("write batch lease", e))?;
            }
            let unread_count: u32 = tx.query_row("SELECT COUNT(*) FROM mail_message_states
                WHERE team = ?1 AND agent = ?2 AND read = 0 AND deleted_at IS NULL",
                params![member.team().as_str(), member.agent().as_str()], |row| row.get(0))
                .map_err(|e| self.db.error("count unread messages", e))?;
            let pending_ack_count: u32 = tx.query_row("SELECT COUNT(*) FROM mail_message_states
                WHERE team = ?1 AND agent = ?2 AND pending_ack_at IS NOT NULL
                  AND acknowledged_at IS NULL AND deleted_at IS NULL",
                params![member.team().as_str(), member.agent().as_str()], |row| row.get(0))
                .map_err(|e| self.db.error("count pending acknowledgements", e))?;
            Ok(Some(QueueClaimBatch { claims, lease_until, unread_count: unread_count as usize,
                pending_ack_count: pending_ack_count as usize }))
        })
    }

    fn resolve_ordinary_batch(
        &self,
        member: &MemberKey,
        batch: &QueueClaimBatch,
        resolution: QueueBatchResolution,
        now: IsoTimestamp,
    ) -> Result<(), Error> {
        self.db.with_transaction(|tx| {
            let now_raw = now.to_string();
            let lease_raw = batch.lease_until.to_string();
            for claim in &batch.claims {
                if resolution == QueueBatchResolution::Requeued {
                    self.requeue_in_transaction(tx, member, claim, now, Some(&lease_raw))?;
                    continue;
                }
                let key = MessageKey::from(claim.msg);
                let marker =
                    (resolution == QueueBatchResolution::Released).then_some(now_raw.as_str());
                tx.execute(
                    "UPDATE mail_message_states SET nudge_pending_at = ?5, updated_at = ?6
                    WHERE team = ?1 AND agent = ?2 AND message_key = ?3
                      AND nudge_pending_at = ?4 AND nudge_attempts = ?7",
                    params![
                        member.team().as_str(),
                        member.agent().as_str(),
                        key.as_str(),
                        &lease_raw,
                        marker,
                        &now_raw,
                        claim.attempt
                    ],
                )
                .map_err(|e| self.db.error("resolve batch lease", e))?;
            }
            Ok(())
        })
    }

    fn requeue_pending(&self, member: &MemberKey, claim: &NudgeClaim) -> Result<(), Error> {
        self.db.with_transaction(|tx| {
            self.requeue_in_transaction(tx, member, claim, IsoTimestamp::now(), None)
        })
    }

    fn release_pending(&self, member: &MemberKey, claim: &NudgeClaim) -> Result<(), Error> {
        let message_key = MessageKey::from(claim.msg);
        let at_raw = IsoTimestamp::now().to_string();
        self.update_pending(
            &format!("UPDATE mail_message_states
                     SET nudge_pending_at = ?4, updated_at = ?4
                     WHERE {MEMBER_WHERE_SQL}
                       AND nudge_pending_at IS NOT NULL AND nudge_attempts = ?5 AND {OPEN_ITEM_SQL};"),
            params![
                        member.team().as_str(),
                        member.agent().as_str(),
                        message_key.as_str(),
                        &at_raw,
                        claim.attempt,
                    ],
            "failed to release pending nudge",
        ).map(|_| ())
    }

    fn rearm_pending_after_handoff(
        &self,
        member: &MemberKey,
        msg: &AtmMessageId,
        next_due: IsoTimestamp,
    ) -> Result<(), Error> {
        let message_key = MessageKey::from(*msg);
        let next_due_raw = next_due.to_string();
        let now_raw = IsoTimestamp::now().to_string();
        self.update_pending(
            &format!(
                "UPDATE mail_message_states
                     SET nudge_pending_at = ?4, updated_at = ?5
                     WHERE {MEMBER_WHERE_SQL} AND {OPEN_ITEM_SQL};"
            ),
            params![
                member.team().as_str(),
                member.agent().as_str(),
                message_key.as_str(),
                &next_due_raw,
                &now_raw,
            ],
            "failed to rearm pending nudge after handoff",
        )
        .map(|_| ())
    }

    fn complete_pending_before_terminal_handoff(
        &self,
        member: &MemberKey,
        claim: &NudgeClaim,
    ) -> Result<bool, Error> {
        // A message key is immutable. Matching the current claim attempt
        // prevents an old successful handoff from clearing a marker that a
        // retry/requeue has since replaced for that same message. Duplicate
        // admissions are classified before the deferred write pipeline, so
        // they cannot call mark_pending to create another episode for this ID.
        let message_key = MessageKey::from(claim.msg);
        let now_raw = IsoTimestamp::now().to_string();
        self.update_pending(
            &format!(
                "UPDATE mail_message_states
                     SET nudge_pending_at = NULL, updated_at = ?4
                     WHERE {MEMBER_WHERE_SQL}
                       AND nudge_pending_at IS NOT NULL AND nudge_attempts = ?5
                       AND {OPEN_ITEM_SQL};"
            ),
            params![
                member.team().as_str(),
                member.agent().as_str(),
                message_key.as_str(),
                &now_raw,
                claim.attempt,
            ],
            "failed to reserve terminal nudge before handoff",
        )
        .map(|changed| changed == 1)
    }

    fn restore_pending_after_failed_terminal_handoff(
        &self,
        member: &MemberKey,
        claim: &NudgeClaim,
    ) -> Result<bool, Error> {
        let message_key = MessageKey::from(claim.msg);
        let now_raw = IsoTimestamp::now().to_string();
        self.update_pending(
            &format!(
                "UPDATE mail_message_states
                     SET nudge_pending_at = ?4, updated_at = ?4
                     WHERE {MEMBER_WHERE_SQL}
                       AND nudge_pending_at IS NULL AND nudge_attempts = ?5
                       AND {OPEN_ITEM_SQL};"
            ),
            params![
                member.team().as_str(),
                member.agent().as_str(),
                message_key.as_str(),
                &now_raw,
                claim.attempt,
            ],
            "failed to restore rejected terminal nudge handoff",
        )
        .map(|changed| changed == 1)
    }

    fn list_pending_members(&self) -> Result<Vec<MemberKey>, Error> {
        let db = Arc::clone(&self.db);
        self.db.read(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT DISTINCT team, agent FROM mail_message_states
                     WHERE nudge_pending_at IS NOT NULL AND {OPEN_ITEM_SQL};"
                ))
                .map_err(|error| db.error("failed to list pending members", error))?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| db.error("failed to list pending members", error))?;
            let mut members = Vec::new();
            for entry in rows {
                let (team, agent) =
                    entry.map_err(|error| db.error("failed to read pending member row", error))?;
                let parsed = (|| {
                    let parsed_team = team
                        .parse()
                        .map_err(|error: Error| ("team", atm_error::render(&error)))?;
                    let parsed_agent = agent
                        .parse()
                        .map_err(|error: Error| ("agent", atm_error::render(&error)))?;
                    Ok(MemberKey::new(parsed_team, parsed_agent))
                })();
                if let Some(member) =
                    crate::roster_store::skip_invalid("mail_message_states", &team, &agent, parsed)
                {
                    members.push(member);
                }
            }
            Ok(members)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::SqliteStorageBackend;
    use atm_storage::contract::{MailboxScope, Message, MessageKey};
    use atm_storage::schema::{AtmMessageId, MessageEnvelope};
    use atm_storage::types::{AgentName, IsoTimestamp, MemberKey, TeamName};
    use atm_storage::{MAX_NUDGE_ATTEMPTS, PendingNudgeStore};
    use chrono::Utc;
    use serde_json::Map;
    use std::str::FromStr;
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;

    fn team() -> TeamName {
        "test-team".parse().expect("team")
    }

    fn agent() -> AgentName {
        "test-agent".parse().expect("agent")
    }

    fn member() -> MemberKey {
        MemberKey::new(team(), agent())
    }

    /// Seeds (or re-upserts, on a repeat call with the same `id`) one
    /// message and its initial `mail_message_states` row through the real
    /// production write path (`MessageStore::save_message`), matching how
    /// `service_runtime_store` admits and later re-writes a message.
    fn seed_message(backend: &SqliteStorageBackend, id: AtmMessageId, read: bool) {
        save_message_state(backend, id, read, None, None);
    }

    fn save_message_state(
        backend: &SqliteStorageBackend,
        id: AtmMessageId,
        read: bool,
        pending_ack_at: Option<IsoTimestamp>,
        acknowledged_at: Option<IsoTimestamp>,
    ) {
        let team = team();
        let agent = agent();
        let message = Message {
            team: team.clone(),
            agent: agent.clone(),
            message_key: MessageKey::from(id),
            envelope: MessageEnvelope {
                from: agent,
                source_chat_id: None,
                text: "hello".to_string(),
                timestamp: IsoTimestamp::from_datetime(Utc::now()),
                read,
                source_team: Some(team),
                destination_chat_id: None,
                summary: None,
                message_id: None,
                requires_ack: false,
                pending_ack_at,
                acknowledged_at,
                acknowledges_message_id: None,
                parent_message_id: None,
                thread_mode: None,
                expires_at: None,
                task_id: None,
                placement: None,
                task_op: None,
                task_complete: None,
                extra: Map::new(),
            },
        };
        backend
            .message_store()
            .save_message(&message)
            .expect("seed message");
    }

    /// Directly sets `deleted_at`, bypassing the trait surface: the current
    /// `MessageStore::delete_message` hard-deletes rather than soft-deletes,
    /// so a raw write is the only way to exercise the `deleted_at IS NULL`
    /// eligibility guard.
    fn mark_deleted(backend: &SqliteStorageBackend, id: AtmMessageId) {
        let message_key = MessageKey::from(id);
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute(
                    "UPDATE mail_message_states SET deleted_at = ?4
                     WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                    rusqlite::params![
                        team().as_str(),
                        agent().as_str(),
                        message_key.as_str(),
                        IsoTimestamp::now().to_string(),
                    ],
                )
                .map_err(|error| db.error("mark deleted for test", error))?;
            Ok(())
        })
        .expect("mark deleted");
    }

    /// Directly sets `read = 1`, isolating the `list_pending_members`
    /// eligibility filter from the separate read-path upsert clearing
    /// behavior, which has its own dedicated test below.
    fn mark_read_without_clearing_marker(backend: &SqliteStorageBackend, id: AtmMessageId) {
        let message_key = MessageKey::from(id);
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute(
                    "UPDATE mail_message_states SET read = 1
                     WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                    rusqlite::params![team().as_str(), agent().as_str(), message_key.as_str()],
                )
                .map_err(|error| db.error("mark read for test", error))?;
            Ok(())
        })
        .expect("mark read");
    }

    fn state_row(
        backend: &SqliteStorageBackend,
        id: AtmMessageId,
    ) -> (i64, Option<String>, Option<String>, Option<String>, i64) {
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT read, nudge_pending_at, pending_ack_at, acknowledged_at, nudge_attempts
                     FROM mail_message_states
                     WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                    rusqlite::params![
                        team().as_str(),
                        agent().as_str(),
                        MessageKey::from(id).as_str(),
                    ],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .map_err(|error| db.error("read pending state for test", error))
        })
        .expect("pending state row")
    }

    fn mark_ack_pending(backend: &SqliteStorageBackend, id: AtmMessageId) {
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute(
                    "UPDATE mail_message_states
                     SET pending_ack_at = ?4, acknowledged_at = NULL
                     WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                    rusqlite::params![
                        team().as_str(),
                        agent().as_str(),
                        MessageKey::from(id).as_str(),
                        IsoTimestamp::now().to_string(),
                    ],
                )
                .map_err(|error| db.error("mark ack pending for test", error))
        })
        .expect("mark ack pending");
    }

    fn mark_acknowledged(backend: &SqliteStorageBackend, id: AtmMessageId) {
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute(
                    "UPDATE mail_message_states
                     SET read = 1, acknowledged_at = ?4
                     WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                    rusqlite::params![
                        team().as_str(),
                        agent().as_str(),
                        MessageKey::from(id).as_str(),
                        IsoTimestamp::now().to_string(),
                    ],
                )
                .map_err(|error| db.error("mark acknowledged for test", error))
        })
        .expect("mark acknowledged");
    }

    fn set_marker(backend: &SqliteStorageBackend, id: AtmMessageId, at: IsoTimestamp) {
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute(
                    "UPDATE mail_message_states SET nudge_pending_at = ?4
                     WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                    rusqlite::params![
                        team().as_str(),
                        agent().as_str(),
                        MessageKey::from(id).as_str(),
                        at.to_string(),
                    ],
                )
                .map_err(|error| db.error("set pending marker for test", error))
        })
        .expect("set pending marker");
    }

    #[test]
    fn pending_members_skip_invalid_stored_identity() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let id = AtmMessageId::new();
        seed_message(&backend, id, false);
        set_marker(&backend, id, IsoTimestamp::now());
        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute_batch(
                    "PRAGMA foreign_keys = OFF;
                INSERT INTO mail_message_states(team, agent, message_key, read, nudge_pending_at)
                VALUES ('../bad', 'bad', 'bad-1', 0, '2026-01-01T00:00:00Z'),
                       ('test-team', '../bad', 'bad-2', 0, '2026-01-01T00:00:00Z');
                PRAGMA foreign_keys = ON;",
                )
                .map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            backend
                .pending_nudge_store()
                .list_pending_members()
                .unwrap(),
            vec![member()]
        );
    }

    #[test]
    fn claim_skips_items_not_yet_due() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        let store = backend.pending_nudge_store();
        set_marker(
            &backend,
            msg,
            IsoTimestamp::from_datetime(Utc::now() + chrono::Duration::seconds(30)),
        );
        assert!(
            store
                .claim_next_pending(&member)
                .expect("early claim")
                .is_none()
        );
        set_marker(&backend, msg, IsoTimestamp::now());
        assert_eq!(
            store
                .claim_next_pending(&member)
                .expect("due claim")
                .map(|claim| claim.msg),
            Some(msg)
        );
        assert!(
            store
                .claim_next_pending(&member)
                .expect("leased claim")
                .is_none()
        );
    }

    #[test]
    fn restart_after_claim_reexposes_unread_item() {
        let root = tempfile::tempdir().expect("temporary root");
        let path = root.path().join("mail.db");
        let member = member();
        let msg = AtmMessageId::new();
        {
            let backend = SqliteStorageBackend::new(&path).expect("backend");
            seed_message(&backend, msg, false);
            let store = backend.pending_nudge_store();
            store
                .mark_pending(&member, &msg, IsoTimestamp::now())
                .expect("mark");
            let claim = store
                .claim_next_pending(&member)
                .expect("claim")
                .expect("claimed");
            assert_eq!(claim.attempt, 0);
        }

        let backend = SqliteStorageBackend::new(&path).expect("restart backend");
        let store = backend.pending_nudge_store();
        assert_eq!(
            store.list_pending_members().expect("list"),
            vec![member.clone()]
        );
        assert!(
            state_row(&backend, msg).1.is_some(),
            "lease survives restart"
        );
        set_marker(&backend, msg, IsoTimestamp::now());
        let reclaimed = store
            .claim_next_pending(&member)
            .expect("reclaim")
            .expect("reclaimed");
        assert_eq!(reclaimed.msg, msg);
        assert_eq!(reclaimed.attempt, 0);
    }

    #[test]
    fn rearm_after_handoff_sets_next_due_and_keeps_attempts() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        let claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claimed");
        store.requeue_pending(&member, &claim).expect("retry");
        let retry = store
            .claim_next_pending(&member)
            .expect("retry claim")
            .expect("retry claimed");
        let next_due = IsoTimestamp::from_datetime(Utc::now() + chrono::Duration::seconds(60));
        store
            .rearm_pending_after_handoff(&member, &msg, next_due)
            .expect("rearm");
        let (_, marker, _, _, attempts) = state_row(&backend, msg);
        assert_eq!(marker, Some(next_due.to_string()));
        assert_eq!(attempts, i64::from(retry.attempt));
    }

    #[test]
    fn terminal_reservation_clears_only_the_matching_claim_marker() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        let due = IsoTimestamp::from_str("2000-01-01T00:00:00Z").expect("fixed past due time");
        seed_message(&backend, msg, false);
        let store = backend.pending_nudge_store();
        store.mark_pending(&member, &msg, due).expect("mark");
        let claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claimed");

        store
            .requeue_pending(&member, &claim)
            .expect("requeue after a failed first handoff");
        set_marker(&backend, msg, due);
        let retry = store
            .claim_next_pending(&member)
            .expect("retry claim")
            .expect("retry claimed");
        assert!(
            !store
                .complete_pending_before_terminal_handoff(&member, &claim)
                .expect("late completion is safe")
        );
        assert!(
            state_row(&backend, msg).1.is_some(),
            "an old claim cannot clear the retried marker"
        );
        assert!(
            store
                .complete_pending_before_terminal_handoff(&member, &retry)
                .expect("complete retry marker")
        );
        assert!(state_row(&backend, msg).1.is_none());
    }

    #[test]
    fn rejected_terminal_handoff_restores_its_reserved_marker() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        let claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claimed");

        assert!(
            store
                .complete_pending_before_terminal_handoff(&member, &claim)
                .expect("reserve one-shot handoff")
        );
        assert!(state_row(&backend, msg).1.is_none());
        assert!(
            store
                .claim_next_pending(&member)
                .expect("no duplicate claim while reserved")
                .is_none()
        );

        assert!(
            store
                .restore_pending_after_failed_terminal_handoff(&member, &claim)
                .expect("restore rejected handoff")
        );
        let retry = store
            .claim_next_pending(&member)
            .expect("claim restored handoff")
            .expect("restored marker is eligible");
        assert_eq!(retry.msg, msg);
        assert_eq!(retry.attempt, claim.attempt);
    }

    #[test]
    fn failed_terminal_reservation_leaves_the_inflight_marker_claimed() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        let claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claimed");

        let db = backend.shared_db_for_test();
        db.with_connection(|connection| {
            connection
                .execute_batch(
                    "CREATE TRIGGER fail_terminal_reservation
                     BEFORE UPDATE OF nudge_pending_at ON mail_message_states
                     WHEN NEW.nudge_pending_at IS NULL
                     BEGIN SELECT RAISE(ABORT, 'injected terminal reservation failure'); END;",
                )
                .map_err(|error| db.error("install reservation failure trigger", error))
        })
        .expect("install deterministic failure");

        assert!(
            store
                .complete_pending_before_terminal_handoff(&member, &claim)
                .is_err()
        );
        assert!(state_row(&backend, msg).1.is_some());
        assert!(
            store
                .claim_next_pending(&member)
                .expect("the in-flight claim remains protected")
                .is_none()
        );
    }

    #[tokio::test]
    async fn rearm_after_handoff_is_noop_when_read_meanwhile() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        let _ = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claimed");
        backend
            .async_message_store()
            .apply_read_display_state_async(
                MailboxScope::new(team(), agent()),
                vec![MessageKey::from(msg)],
                None,
            )
            .await
            .expect("read");
        store
            .rearm_pending_after_handoff(&member, &msg, IsoTimestamp::now())
            .expect("rearm");
        assert!(state_row(&backend, msg).1.is_none());
    }

    #[tokio::test]
    async fn mark_message_read_closes_item_without_ack_requirement() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        backend
            .pending_nudge_store()
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        backend
            .async_message_store()
            .apply_read_display_state_async(
                MailboxScope::new(team(), agent()),
                vec![MessageKey::from(msg)],
                None,
            )
            .await
            .expect("read");
        assert!(state_row(&backend, msg).1.is_none());
    }

    #[tokio::test]
    async fn mark_message_read_rearms_item_when_ack_owed() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        mark_ack_pending(&backend, msg);
        backend
            .pending_nudge_store()
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        backend
            .async_message_store()
            .apply_read_display_state_async(
                MailboxScope::new(team(), agent()),
                vec![MessageKey::from(msg)],
                None,
            )
            .await
            .expect("read");
        let (read, marker, pending_ack, acknowledged, _) = state_row(&backend, msg);
        assert_eq!(read, 1);
        assert!(marker.is_some());
        assert!(pending_ack.is_some());
        assert!(acknowledged.is_none());
    }

    #[tokio::test]
    async fn mark_message_read_leaves_unmarked_message_null() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        backend
            .async_message_store()
            .apply_read_display_state_async(
                MailboxScope::new(team(), agent()),
                vec![MessageKey::from(msg)],
                None,
            )
            .await
            .expect("read");
        assert!(state_row(&backend, msg).1.is_none());
    }

    #[test]
    fn claim_selects_read_but_unacked_item() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        mark_ack_pending(&backend, msg);
        backend
            .pending_nudge_store()
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        mark_read_without_clearing_marker(&backend, msg);
        assert_eq!(
            backend
                .pending_nudge_store()
                .claim_next_pending(&member)
                .expect("claim")
                .expect("claim")
                .msg,
            msg
        );
    }

    #[test]
    fn list_pending_members_includes_read_but_unacked_member() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);
        mark_ack_pending(&backend, msg);
        backend
            .pending_nudge_store()
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark");
        mark_read_without_clearing_marker(&backend, msg);
        assert_eq!(
            backend
                .pending_nudge_store()
                .list_pending_members()
                .expect("list"),
            vec![member]
        );
    }

    #[test]
    fn requeue_and_release_keep_closed_items_closed() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let closed_due = IsoTimestamp::from_datetime(Utc::now() - chrono::Duration::seconds(60));
        let read_closed = AtmMessageId::new();
        seed_message(&backend, read_closed, true);
        set_marker(&backend, read_closed, closed_due);
        let ack_closed = AtmMessageId::new();
        seed_message(&backend, ack_closed, true);
        mark_ack_pending(&backend, ack_closed);
        set_marker(&backend, ack_closed, closed_due);
        mark_acknowledged(&backend, ack_closed);
        let open_requeue = AtmMessageId::new();
        seed_message(&backend, open_requeue, false);
        set_marker(&backend, open_requeue, closed_due);
        let open_release = AtmMessageId::new();
        seed_message(&backend, open_release, false);
        set_marker(&backend, open_release, closed_due);
        let store = backend.pending_nudge_store();
        let read_closed_claim = atm_storage::NudgeClaim {
            msg: read_closed,
            attempt: 0,
        };
        let ack_closed_claim = atm_storage::NudgeClaim {
            msg: ack_closed,
            attempt: 0,
        };
        let open_requeue_claim = atm_storage::NudgeClaim {
            msg: open_requeue,
            attempt: 0,
        };
        let open_release_claim = atm_storage::NudgeClaim {
            msg: open_release,
            attempt: 0,
        };
        store
            .requeue_pending(&member, &read_closed_claim)
            .expect("read-closed requeue");
        store
            .release_pending(&member, &ack_closed_claim)
            .expect("ack-closed release");
        store
            .requeue_pending(&member, &open_requeue_claim)
            .expect("open requeue");
        store
            .release_pending(&member, &open_release_claim)
            .expect("open release");

        let read_closed_state = state_row(&backend, read_closed);
        assert_eq!(read_closed_state.0, 1, "read-closed item stays read");
        assert_eq!(
            read_closed_state.1,
            Some(closed_due.to_string()),
            "read-closed item keeps its stale marker without reopening"
        );
        let ack_closed_state = state_row(&backend, ack_closed);
        assert_eq!(ack_closed_state.0, 1, "ack-closed item stays read");
        assert!(
            ack_closed_state.3.is_some(),
            "ack-closed item keeps its acknowledgement"
        );
        assert_eq!(
            ack_closed_state.1,
            Some(closed_due.to_string()),
            "ack-closed item keeps its stale marker without reopening"
        );
        let open_requeue_state = state_row(&backend, open_requeue);
        assert_eq!(open_requeue_state.0, 0, "open requeue sibling stays unread");
        assert!(open_requeue_state.1.is_some(), "open sibling is requeued");
        assert_eq!(
            open_requeue_state.4, 1,
            "open sibling records the failed attempt"
        );
        let open_release_state = state_row(&backend, open_release);
        assert_eq!(open_release_state.0, 0, "open release sibling stays unread");
        assert!(open_release_state.1.is_some(), "open sibling is released");
        assert_ne!(
            open_release_state.1,
            Some(closed_due.to_string()),
            "open sibling receives a fresh release marker"
        );
        assert_eq!(
            open_release_state.4, 0,
            "release does not increment attempts"
        );
    }

    #[test]
    fn immediate_send_never_carries_marker() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let immediate = AtmMessageId::new();
        let deferred = AtmMessageId::new();
        seed_message(&backend, immediate, false);
        seed_message(&backend, deferred, false);
        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &deferred, IsoTimestamp::now())
            .expect("mark deferred send");

        assert_eq!(state_row(&backend, immediate).1, None);
        assert!(state_row(&backend, deferred).1.is_some());
        assert_eq!(
            store
                .claim_next_pending(&member)
                .expect("claim")
                .map(|claim| claim.msg),
            Some(deferred),
            "only the explicitly deferred send enters the reminder queue"
        );
    }

    #[test]
    fn mark_then_claim_returns_the_marked_message() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);

        let store = backend.pending_nudge_store();
        let marked = store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark pending");
        assert!(marked);

        let claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claim present");
        assert_eq!(claim.msg, msg);
        assert_eq!(claim.attempt, 0);

        assert!(
            store
                .claim_next_pending(&member)
                .expect("claim again")
                .is_none(),
            "the marker must not be re-claimable once it has been claimed"
        );
    }

    #[test]
    fn mark_pending_is_conditional_on_unread_and_not_deleted() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let store = backend.pending_nudge_store();

        let read_msg = AtmMessageId::new();
        seed_message(&backend, read_msg, true);
        assert!(
            !store
                .mark_pending(&member, &read_msg, IsoTimestamp::now())
                .expect("mark read message")
        );

        let deleted_msg = AtmMessageId::new();
        seed_message(&backend, deleted_msg, false);
        mark_deleted(&backend, deleted_msg);
        assert!(
            !store
                .mark_pending(&member, &deleted_msg, IsoTimestamp::now())
                .expect("mark deleted message")
        );
    }

    #[test]
    fn two_concurrent_claims_race_to_exactly_one_winner() {
        use atm_storage::testing::HANG_GUARD;
        use sc_error::Error;
        type BusyControl = (mpsc::Sender<()>, mpsc::Receiver<()>);
        static BUSY: Mutex<Option<BusyControl>> = Mutex::new(None);
        fn on_busy(_: i32) -> bool {
            let guard = BUSY.lock().expect("busy control");
            let Some((entered, resume)) = guard.as_ref() else {
                return false;
            };
            entered.send(()).is_ok()
                && resume
                    .recv_timeout(atm_storage::testing::HANG_GUARD)
                    .is_ok()
        }
        struct Cleanup {
            release: mpsc::Sender<()>,
            resume: mpsc::Sender<()>,
            threads:
                Vec<thread::JoinHandle<Result<Option<atm_storage::contract::NudgeClaim>, Error>>>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.release.send(());
                let _ = self.resume.send(());
                for handle in self.threads.drain(..) {
                    let _ = handle.join();
                }
                *BUSY
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }
        }
        let tempdir = tempfile::tempdir().expect("temporary database directory");
        let path = tempdir.path().join("pending-nudge-claim-race.db");
        let first_backend = SqliteStorageBackend::new(&path).expect("first backend");
        let second_backend = SqliteStorageBackend::new(&path).expect("second backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&first_backend, msg, false);
        let at: IsoTimestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        first_backend
            .pending_nudge_store
            .mark_pending(&member, &msg, at)
            .unwrap();
        let first = Arc::clone(&first_backend.pending_nudge_store);
        let second = Arc::clone(&second_backend.pending_nudge_store);
        let (busy_entered_tx, busy_entered_rx) = mpsc::channel();
        let (resume_busy_tx, resume_busy_rx) = mpsc::channel();
        *BUSY.lock().unwrap() = Some((busy_entered_tx, resume_busy_rx));
        second
            .db
            .with_connection(|connection| {
                connection
                    .busy_handler(Some(on_busy))
                    .map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))
            })
            .unwrap();
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first_member = member.clone();
        let mut cleanup = Cleanup {
            release: release_tx,
            resume: resume_busy_tx,
            threads: Vec::new(),
        };
        cleanup.threads.push(thread::spawn(move || {
            first.db.with_transaction(|transaction| {
                let claim = first.claim_in_transaction(transaction, &first_member, at, false)?;
                held_tx.send(()).expect("signal held transaction");
                release_rx
                    .recv_timeout(HANG_GUARD)
                    .expect("release first transaction");
                Ok(claim)
            })
        }));
        held_rx
            .recv_timeout(HANG_GUARD)
            .expect("first transaction acquired");
        cleanup
            .threads
            .push(thread::spawn(move || second.claim_at(&member, at)));
        busy_entered_rx
            .recv_timeout(HANG_GUARD)
            .expect("second SQLite connection observed contention");
        cleanup.release.send(()).unwrap();
        let first_result = cleanup
            .threads
            .remove(0)
            .join()
            .expect("first thread")
            .expect("first claim");
        cleanup.resume.send(()).unwrap();
        let second_result = cleanup
            .threads
            .remove(0)
            .join()
            .expect("second thread")
            .expect("second claim");
        assert_eq!(first_result.expect("winner").msg, msg);
        assert!(
            second_result.is_none(),
            "contender observes committed claim at same instant"
        );
    }

    #[test]
    fn requeue_at_max_attempts_backs_off_to_interval_and_resets() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);

        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark pending");

        for expected_attempt in 0..MAX_NUDGE_ATTEMPTS {
            let claim = store
                .claim_next_pending(&member)
                .expect("claim")
                .expect("claim present");
            assert_eq!(claim.attempt, expected_attempt);
            store.requeue_pending(&member, &claim).expect("requeue");
        }

        assert!(
            store
                .claim_next_pending(&member)
                .expect("claim at max attempts")
                .is_none(),
            "a row at MAX_NUDGE_ATTEMPTS must become auto-retry ineligible"
        );

        // ADR-054 (f): the marker stays set and the member is still reported
        // stuck via list_pending_members even though it is unclaimable.
        assert_eq!(
            store.list_pending_members().expect("list pending"),
            vec![member]
        );
        let (_, marker, _, _, attempts) = state_row(&backend, msg);
        assert!(marker.is_some());
        assert_eq!(attempts, 0);
    }

    #[test]
    fn release_pending_restores_marker_without_incrementing_attempts() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        seed_message(&backend, msg, false);

        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark pending");

        let claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claim present");
        assert_eq!(claim.attempt, 0);
        store.release_pending(&member, &claim).expect("release");

        let reclaimed = store
            .claim_next_pending(&member)
            .expect("reclaim")
            .expect("reclaim present");
        assert_eq!(
            reclaimed.attempt, 0,
            "release_pending must leave nudge_attempts unchanged"
        );
    }

    #[test]
    fn rearm_after_handoff_keeps_only_open_items_pending() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let mut ids: Vec<AtmMessageId> = (0..3).map(|_| AtmMessageId::new()).collect();
        ids.sort_by_key(|id| MessageKey::from(*id).into_inner());
        for id in &ids {
            seed_message(&backend, *id, false);
        }

        let store = backend.pending_nudge_store();
        for id in &ids {
            store
                .mark_pending(&member, id, IsoTimestamp::now())
                .expect("mark pending");
        }

        // Hand off the newest (last-FIFO) message directly, leaving the
        // oldest still marked and still claimable.
        let next_due = atm_storage::next_reminder_due(IsoTimestamp::from_datetime(Utc::now()));
        store
            .rearm_pending_after_handoff(&member, &ids[2], next_due)
            .expect("rearm handoff");

        let first_claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claim present");
        assert_eq!(
            first_claim.msg, ids[0],
            "FIFO claim must still surface the oldest marked message"
        );
        let second_claim = store
            .claim_next_pending(&member)
            .expect("claim")
            .expect("claim present");
        assert_eq!(second_claim.msg, ids[1]);
        assert!(
            store.claim_next_pending(&member).expect("claim").is_none(),
            "the handed-off message must wait for its next due time"
        );
    }

    #[test]
    fn list_pending_members_excludes_read_and_deleted_rows() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let visible_msg = AtmMessageId::new();
        let read_msg = AtmMessageId::new();
        let deleted_msg = AtmMessageId::new();
        for id in [visible_msg, read_msg, deleted_msg] {
            seed_message(&backend, id, false);
        }

        let store = backend.pending_nudge_store();
        for id in [visible_msg, read_msg, deleted_msg] {
            store
                .mark_pending(&member, &id, IsoTimestamp::now())
                .expect("mark pending");
        }

        mark_read_without_clearing_marker(&backend, read_msg);
        mark_deleted(&backend, deleted_msg);

        assert_eq!(
            store.list_pending_members().expect("list pending"),
            vec![member.clone()],
            "read and deleted rows must not keep a member listed as pending"
        );

        assert_eq!(
            store
                .list_pending_members()
                .expect("list pending after rearm"),
            vec![member]
        );
    }

    #[test]
    fn claim_next_pending_is_fifo_by_message_key_order() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let mut ids: Vec<AtmMessageId> = (0..3).map(|_| AtmMessageId::new()).collect();
        ids.sort_by_key(|id| MessageKey::from(*id).into_inner());

        // Seed and mark in reverse order to prove FIFO is driven by
        // message_key (ULID) order, not by call order.
        for id in ids.iter().rev() {
            seed_message(&backend, *id, false);
        }
        let store = backend.pending_nudge_store();
        for id in ids.iter().rev() {
            store
                .mark_pending(&member, id, IsoTimestamp::now())
                .expect("mark pending");
        }

        for expected in &ids {
            let claim = store
                .claim_next_pending(&member)
                .expect("claim")
                .expect("claim present");
            assert_eq!(&claim.msg, expected);
        }
        assert!(
            store
                .claim_next_pending(&member)
                .expect("claim exhausted")
                .is_none()
        );
    }

    #[test]
    fn ack_clears_marker_via_existing_upsert() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let msg = AtmMessageId::new();
        let pending_at = IsoTimestamp::now();
        save_message_state(&backend, msg, false, Some(pending_at), None);

        let store = backend.pending_nudge_store();
        store
            .mark_pending(&member, &msg, IsoTimestamp::now())
            .expect("mark pending");

        let acknowledged_at = IsoTimestamp::now();
        save_message_state(&backend, msg, true, None, Some(acknowledged_at));

        let db = backend.shared_db_for_test();
        let (nudge_pending_at, nudge_attempts): (Option<String>, i64) = db
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT nudge_pending_at, nudge_attempts FROM mail_message_states
                         WHERE team = ?1 AND agent = ?2 AND message_key = ?3;",
                        rusqlite::params![
                            member.team().as_str(),
                            member.agent().as_str(),
                            MessageKey::from(msg).as_str(),
                        ],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(|error| db.error("read nudge marker columns for test", error))
            })
            .expect("query nudge marker columns");

        assert!(
            nudge_pending_at.is_none(),
            "the read-path upsert must clear the pending marker"
        );
        assert_eq!(
            nudge_attempts, 0,
            "the read-path upsert must not disturb nudge_attempts"
        );
        let state = state_row(&backend, msg);
        assert!(state.2.is_none(), "ack clears pending_ack_at");
        assert_eq!(state.3, Some(acknowledged_at.to_string()));
    }
    #[test]
    fn ordinary_batch_settles_only_leased_snapshot_and_keeps_mail_unread() {
        use atm_storage::contract::QueueBatchResolution;
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let member = member();
        let now = IsoTimestamp::from_str("2025-01-01T00:00:00Z").unwrap();
        let lease = IsoTimestamp::from_str("2025-01-01T00:01:00Z").unwrap();
        let future = IsoTimestamp::from_str("2025-01-01T00:02:00Z").unwrap();
        let mut ids: Vec<_> = (0..4).map(|_| AtmMessageId::new()).collect();
        ids.sort_by_key(|id| MessageKey::from(*id).into_inner());
        seed_message(&backend, ids[0], false);
        save_message_state(&backend, ids[1], false, Some(now), None);
        seed_message(&backend, ids[2], false);
        let store = &backend.pending_nudge_store;
        for id in &ids[..2] {
            store.mark_pending(&member, id, now).unwrap();
        }
        store.mark_pending(&member, &ids[2], future).unwrap();
        let batch = store
            .lease_ordinary_batch(&member, now, lease)
            .unwrap()
            .unwrap();
        assert_eq!(batch.claims.len(), 2);
        assert_eq!(batch.unread_count, 3);
        seed_message(&backend, ids[3], false);
        store.mark_pending(&member, &ids[3], now).unwrap();
        store
            .resolve_ordinary_batch(&member, &batch, QueueBatchResolution::Settled, now)
            .unwrap();
        for id in &ids[..2] {
            let state = state_row(&backend, *id);
            assert_eq!(state.0, 0, "delivery never reads the mailbox");
            assert!(state.1.is_none(), "leased marker is settled");
            assert!(state.3.is_none(), "delivery never acknowledges the mailbox");
        }
        assert!(
            state_row(&backend, ids[1]).2.is_some(),
            "ack requirement remains owed"
        );
        assert!(
            state_row(&backend, ids[2]).1.is_some(),
            "future marker stays pending"
        );
        assert!(
            state_row(&backend, ids[3]).1.is_some(),
            "later arrival stays pending"
        );
    }

    #[test]
    fn expired_batch_is_reclaimable_and_stale_completion_cannot_clear_it() {
        use atm_storage::contract::QueueBatchResolution;
        let backend = SqliteStorageBackend::in_memory_for_test().unwrap();
        let member = member();
        let now = IsoTimestamp::from_str("2025-01-01T00:00:00Z").unwrap();
        let expiry = IsoTimestamp::from_str("2025-01-01T00:01:00Z").unwrap();
        let next_expiry = IsoTimestamp::from_str("2025-01-01T00:02:00Z").unwrap();
        let id = AtmMessageId::new();
        seed_message(&backend, id, false);
        let store = &backend.pending_nudge_store;
        store.mark_pending(&member, &id, now).unwrap();
        let first = store
            .lease_ordinary_batch(&member, now, expiry)
            .unwrap()
            .unwrap();
        assert!(store.claim_at(&member, now).unwrap().is_none());
        let second = store
            .lease_ordinary_batch(&member, expiry, next_expiry)
            .unwrap()
            .unwrap();
        store
            .resolve_ordinary_batch(&member, &first, QueueBatchResolution::Settled, expiry)
            .unwrap();
        store
            .resolve_ordinary_batch(&member, &first, QueueBatchResolution::Requeued, expiry)
            .unwrap();
        assert_eq!(
            state_row(&backend, id).1.as_deref(),
            Some(next_expiry.to_string().as_str())
        );
        store
            .resolve_ordinary_batch(&member, &second, QueueBatchResolution::Released, expiry)
            .unwrap();
        assert!(
            store.claim_at(&member, expiry).unwrap().is_some(),
            "known failure is retryable"
        );
    }
    #[test]
    fn terminal_reservation_and_ordinary_batch_do_not_settle_each_other() {
        use atm_storage::contract::QueueBatchResolution;
        let backend = SqliteStorageBackend::in_memory_for_test().unwrap();
        let member = member();
        let now = IsoTimestamp::from_str("2025-01-01T00:00:00Z").unwrap();
        let expiry = IsoTimestamp::from_str("2025-01-01T00:01:00Z").unwrap();
        let terminal = AtmMessageId::new();
        let ordinary = AtmMessageId::new();
        seed_message(&backend, terminal, false);
        seed_message(&backend, ordinary, false);
        backend.shared_db_for_test().with_transaction(|tx| {
            tx.execute("UPDATE mail_messages SET envelope_json = json_set(envelope_json, '$.daemonEscalationProvenance', json('true')) WHERE message_key = ?1", [MessageKey::from(terminal).as_str()])
                .map_err(|e| backend.shared_db_for_test().error("mark terminal", e))?;
            Ok(())
        }).unwrap();
        let store = &backend.pending_nudge_store;
        store.mark_pending(&member, &terminal, now).unwrap();
        store.mark_pending(&member, &ordinary, now).unwrap();
        let special = store.claim_special_pending(&member, now).unwrap().unwrap();
        assert_eq!(special.msg, terminal);
        let batch = store
            .lease_ordinary_batch(&member, now, expiry)
            .unwrap()
            .unwrap();
        assert_eq!(batch.claims.len(), 1);
        store
            .resolve_ordinary_batch(&member, &batch, QueueBatchResolution::Settled, now)
            .unwrap();
        assert!(
            state_row(&backend, terminal).1.is_some(),
            "batch did not settle terminal"
        );
        assert!(
            store
                .complete_pending_before_terminal_handoff(&member, &special)
                .unwrap()
        );
        assert!(state_row(&backend, terminal).1.is_none());
        assert!(state_row(&backend, ordinary).1.is_none());
    }
}
