use crate::shared_db::{SharedDb, deserialize_json, serialize_json};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct SqliteRosterStore {
    pub(crate) db: Arc<SharedDb>,
}

impl SqliteRosterStore {
    pub(crate) fn new(db: Arc<SharedDb>) -> Self {
        Self { db }
    }
}

impl atm_storage::contract::sealed::Sealed for SqliteRosterStore {}

use crate::writer::{WriteOp, WriteOpResult};
use atm_storage::contract::{
    AgentType, AppSessionBinding, RosterHarness, RosterMember, RosterMemberKind, RosterSnapshot,
    RosterStore, RosterUniqueName, StoredAppSessionBindings,
};
use atm_storage::roster_write_delta;
use atm_storage::types::{AgentName, ModelName, PaneId, TeamName};
use atm_storage::{roster_unique_name_collision_error, roster_unique_name_collisions};
use rusqlite::{Connection, params};
use sc_error::Error;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_CANONICAL_ROSTER_MEMBERS: usize = 4096;
struct StoredRosterMemberRow {
    agent_name: String,
    member_kind: String,
    harness: String,
    agent_type: String,
    model: String,
    recipient_pane_id: Option<String>,
    metadata_json: String,
    harness_session_json: Option<String>,
}

impl RosterStore for SqliteRosterStore {
    fn load_roster(&self, team: &TeamName) -> Result<RosterSnapshot, Error> {
        let members = self.db.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT agent_name, member_kind, harness, agent_type, model, recipient_pane_id, metadata_json, harness_session_json
                     FROM team_roster
                     WHERE team_name = ?1
                     ORDER BY agent_name ASC
                     LIMIT ?2;",
                )
                .map_err(|error| self.db.error("failed to prepare canonical team-roster load", error))?;
            let rows = statement
                .query_map(
                    params![team.as_str(), (MAX_CANONICAL_ROSTER_MEMBERS as i64) + 1],
                    |row| {
                        Ok(StoredRosterMemberRow {
                            agent_name: row.get(0)?,
                            member_kind: row.get(1)?,
                            harness: row.get(2)?,
                            agent_type: row.get(3)?,
                            model: row.get(4)?,
                            recipient_pane_id: row.get(5)?,
                            metadata_json: row.get(6)?,
                            harness_session_json: row.get(7)?,
                        })
                    },
                )
                .map_err(|error| self.db.error("failed to load canonical team-roster rows", error))?;
            let mut members = Vec::new();
            for (index, row) in rows.enumerate() {
                let row = row.map_err(|error| self.db.error("failed to decode canonical team-roster row", error))?;
                if index == MAX_CANONICAL_ROSTER_MEMBERS {
                    let roster_diagnostic = format!("table=team_roster team={team} agent= column=roster_cap error=exceeds_{MAX_CANONICAL_ROSTER_MEMBERS}; roster truncated; next roster save removes omitted rows");
                    tracing::warn!(roster_diagnostic = roster_diagnostic.as_str(), "roster truncated to canonical cap");
                    break;
                }
                let agent = row.agent_name.clone();
                if let Some(member) = skip_invalid("team_roster", team.as_str(), &agent, build_roster_member(team, row)) {
                    members.push(member);
                }
            }
            Ok(members)
        })?;

        Ok(RosterSnapshot {
            team_name: team.clone(),
            members,
            refreshed_at: None,
        })
    }

    fn save_roster(&self, roster: &RosterSnapshot) -> Result<StoredAppSessionBindings, Error> {
        let team = &roster.team_name;
        if roster.members.len() > MAX_CANONICAL_ROSTER_MEMBERS {
            return Err(atm_error::atm_message_validation_failed_default(format!(
                "roster-store replace rejected team {} because {} members exceeds the canonical roster cap of {}",
                team,
                roster.members.len(),
                MAX_CANONICAL_ROSTER_MEMBERS
            )));
        }

        let updated_at = chrono::Utc::now().to_rfc3339();
        self.db.with_transaction(|transaction| {
            enforce_roster_unique_names(&self.db, transaction, roster)?;
            let prior_sessions = (|| {
                let mut statement = transaction.prepare(
                    "SELECT agent_name, harness_session_json FROM team_roster
                     WHERE team_name = ?1 AND harness_session_json IS NOT NULL",
                )?;
                statement
                    .query_map([team.as_str()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            })()
            .map_err(|error| self.db.error("failed to read stored roster sessions", error))?;
            let mut preserved = StoredAppSessionBindings::new();
            transaction
                .execute(
                    "DELETE FROM team_roster WHERE team_name = ?1;",
                    params![team.as_str()],
                )
                .map_err(|error| self.db.error("failed to clear canonical team roster", error))?;
            for member in &roster.members {
                if member.team_name != *team {
                    return Err(atm_error::atm_message_validation_failed_default(format!(
                        "roster-store replace rejected member {} because team_name {} did not match request team {}",
                        member.agent_name, member.team_name, team
                    ))
                    );
                }
                let metadata_json = serialize_json(&member.metadata_json, "team-roster metadata")?;
                let binding = prior_sessions.get(member.agent_name.as_str())
                    .map(|json| decode_app_binding(json)).transpose()?.flatten();
                let session_json = binding.as_ref()
                    .map(|binding| serialize_json(binding, "App session binding")).transpose()?;
                if let Some(binding) = binding {
                    preserved.insert(member.agent_name.clone(), binding);
                }
                transaction
                    .execute(
                        "INSERT INTO team_roster(
                            team_name,
                            agent_name,
                            member_kind,
                            harness,
                            agent_type,
                            model,
                            metadata_json,
                            source,
                            recipient_pane_id,
                            updated_at,
                            harness_session_json
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10);",
                        params![
                            team.as_str(),
                            member.agent_name.as_str(),
                            member.member_kind.as_str(),
                            member.harness.as_str(),
                            member.agent_type.to_string(),
                            member.model.to_string(),
                            metadata_json,
                            member.recipient_pane_id.as_ref().map(ToString::to_string),
                            updated_at,
                            session_json,
                        ],
                    )
                    .map_err(|error| self.db.error("failed to replace canonical team-roster member", error))?;
            }
            Ok(preserved)
        })
    }

    fn set_app_session_binding(
        &self,
        team: &TeamName,
        member: &AgentName,
        registration: Option<AppSessionBinding>,
    ) -> Result<bool, Error> {
        match self.db.submit_writer_op(WriteOp::SetHarnessSession {
            team: team.clone(),
            member: member.clone(),
            registration,
        })? {
            WriteOpResult::HarnessSessionStored(stored) => Ok(stored),
            _ => Err(atm_error::atm_daemon_unavailable_default(
                "unexpected roster session write result",
            )),
        }
    }

    fn list_teams(&self) -> Result<Vec<TeamName>, Error> {
        self.db.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT team_name, agent_name
                     FROM team_roster
                     ORDER BY team_name ASC, agent_name ASC;",
                )
                .map_err(|error| {
                    self.db
                        .error("failed to prepare canonical roster team enumeration", error)
                })?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| {
                    self.db
                        .error("failed to execute canonical roster team enumeration", error)
                })?;
            let mut teams = Vec::new();
            for row in rows {
                let (raw, agent) = row.map_err(|error| {
                    self.db
                        .error("failed to decode canonical roster team row", error)
                })?;
                if let Some(team) = skip_invalid(
                    "team_roster",
                    &raw,
                    &agent,
                    raw.parse::<TeamName>()
                        .map_err(|error| ("team_name", error.to_string())),
                ) && teams.last() != Some(&team)
                {
                    teams.push(team);
                }
            }
            Ok(teams)
        })
    }

    fn unique_names(&self) -> Result<Vec<RosterUniqueName>, Error> {
        self.db
            .with_connection(|connection| load_unique_names(&self.db, connection, None))
    }
}

fn load_unique_names(
    db: &SharedDb,
    connection: &Connection,
    replacing_team: Option<&TeamName>,
) -> Result<Vec<RosterUniqueName>, Error> {
    let mut statement = connection
        .prepare(
            "SELECT team_name, agent_name,
                    CASE WHEN json_valid(metadata_json) THEN COALESCE(NULLIF(TRIM(json_extract(metadata_json, '$.alias')), ''), agent_name) ELSE agent_name END,
                    metadata_json, member_kind, harness
             FROM team_roster
             ORDER BY team_name ASC, agent_name ASC;",
        )
        .map_err(|error| {
            db.error(
                "failed to prepare database-wide roster unique-name query",
                error,
            )
        })?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(|error| {
            db.error(
                "failed to execute database-wide roster unique-name query",
                error,
            )
        })?;
    let mut names = Vec::new();
    for row in rows {
        let (team, agent, unique_name, metadata, kind, harness) = row.map_err(|error| {
            db.error(
                "failed to decode database-wide roster unique-name row",
                error,
            )
        })?;
        let parsed = (|| {
            let team_name = team
                .parse()
                .map_err(|error: Error| ("team_name", error.to_string()))?;
            let agent_name = agent
                .parse()
                .map_err(|error: Error| ("agent_name", error.to_string()))?;
            serde_json::from_str::<Map<String, Value>>(&metadata)
                .map_err(|_| ("metadata_json", "invalid metadata object".to_owned()))?;
            RosterMemberKind::parse(&kind)
                .ok_or_else(|| ("member_kind", format!("invalid member kind `{kind}`")))?;
            RosterHarness::parse(&harness)
                .ok_or_else(|| ("harness", format!("invalid harness `{harness}`")))?;
            Ok(RosterUniqueName {
                team_name,
                agent_name,
                unique_name,
            })
        })();
        if replacing_team.is_some_and(|current| current.as_str() != team) {
            names.push(parsed.map_err(|(column, error)| {
                atm_error::atm_message_validation_failed_default(format!(
                    "invalid roster {column} for {team}/{agent}: {error}"
                ))
            })?);
        } else if let Some(name) = skip_invalid("team_roster", &team, &agent, parsed) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Enforces write-delta effective roster-name uniqueness in the same immediate
/// SQLite transaction as the replacement. Preflight is solely an operator
/// convenience; this remains authoritative for all writers. Existing
/// collisions outside the effective-name delta remain doctor findings.
fn enforce_roster_unique_names(
    db: &SharedDb,
    transaction: &rusqlite::Transaction<'_>,
    roster: &RosterSnapshot,
) -> Result<(), Error> {
    let mut names = load_unique_names(db, transaction, Some(&roster.team_name))?;
    let proposed_names = roster
        .members
        .iter()
        .map(RosterUniqueName::from_member)
        .collect::<Vec<_>>();
    let mut proposed_member_ids = BTreeSet::new();
    if proposed_names
        .iter()
        .any(|proposed| !proposed_member_ids.insert((&proposed.team_name, &proposed.agent_name)))
    {
        let collisions = roster_unique_name_collisions(&proposed_names);
        if !collisions.is_empty() {
            return Err(roster_unique_name_collision_error(&collisions));
        }
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "roster-store replace rejected team {} because the proposed roster contains the same member more than once; remove the duplicate (team, agent_name) entry from the roster payload before replace_roster",
            roster.team_name
        )));
    }
    let written_names = roster_write_delta(&names, &proposed_names);
    if written_names.is_empty() {
        return Ok(());
    }

    names.retain(|persisted| persisted.team_name != roster.team_name);
    names.extend(proposed_names);
    let all_collisions = roster_unique_name_collisions(&names);
    let written_collision_names = all_collisions
        .iter()
        .filter(|collision| written_names.contains(collision))
        .map(|collision| collision.unique_name.clone())
        .collect::<BTreeSet<_>>();
    let collisions = all_collisions
        .into_iter()
        .filter(|collision| written_collision_names.contains(&collision.unique_name))
        .collect::<Vec<_>>();
    if collisions.is_empty() {
        Ok(())
    } else {
        Err(roster_unique_name_collision_error(&collisions))
    }
}

pub(crate) fn skip_invalid<T>(
    table: &str,
    team: &str,
    agent: &str,
    parsed: Result<T, (&'static str, String)>,
) -> Option<T> {
    match parsed {
        Ok(value) => Some(value),
        Err((column, error)) => {
            let roster_diagnostic = format!(
                "table={table} team={team} agent={agent} column={column} error={error}; skipped roster rows are removed by the next roster save"
            );
            if table == "mail_message_states" {
                tracing::warn!(target: "atm_storage_rusqlite::pending_nudge_store", roster_diagnostic = roster_diagnostic.as_str(), "skipping invalid stored row");
            } else {
                tracing::warn!(target: "atm_storage_rusqlite::roster_store", roster_diagnostic = roster_diagnostic.as_str(), "skipping invalid stored row");
            }
            None
        }
    }
}

fn build_roster_member(
    team: &TeamName,
    row: StoredRosterMemberRow,
) -> Result<RosterMember, (&'static str, String)> {
    let agent_name = row
        .agent_name
        .parse::<AgentName>()
        .map_err(|error| ("agent_name", error.to_string()))?;
    let metadata_json =
        deserialize_json::<Map<String, Value>>(&row.metadata_json, "team-roster metadata")
            .map_err(|error| ("metadata_json", error.to_string()))?;
    let model = if row.model.is_empty() {
        ModelName::default()
    } else {
        ModelName::new(row.model).map_err(|error| ("model", error.to_string()))?
    };
    let recipient_pane_id = row
        .recipient_pane_id
        .map(PaneId::new)
        .transpose()
        .map_err(|error| ("recipient_pane_id", error.to_string()))?;
    let member_kind = RosterMemberKind::parse(&row.member_kind).ok_or_else(|| {
        (
            "member_kind",
            format!("invalid member kind `{}`", row.member_kind),
        )
    })?;
    let harness = RosterHarness::parse(&row.harness)
        .ok_or_else(|| ("harness", format!("invalid harness `{}`", row.harness)))?;
    Ok(RosterMember {
        team_name: team.clone(),
        agent_name,
        member_kind,
        harness,
        agent_type: AgentType::from(row.agent_type),
        model,
        recipient_pane_id,
        metadata_json,
        harness_session: row
            .harness_session_json
            .as_deref()
            .map(decode_app_binding)
            .transpose()
            .map_err(|error| ("harness_session_json", error.to_string()))?
            .flatten(),
    })
}

fn decode_app_binding(json: &str) -> Result<Option<AppSessionBinding>, Error> {
    let value: Value = deserialize_json(json, "App session binding")?;
    // Pre-release rows stored delivery details without an App session ID.
    if value.get("session_id").is_none() && value.get("registered_at").is_some() {
        return Ok(None);
    }
    deserialize_json(json, "App session binding").map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteStorageBackend;
    use atm_storage::IsoTimestamp;

    const TEST_WORKER: &str = "worker";

    fn roster_member(team: &str, agent: &str, alias: Option<&str>) -> RosterMember {
        let mut metadata_json = Map::new();
        if let Some(alias) = alias {
            metadata_json.insert("alias".to_owned(), Value::String(alias.to_owned()));
        }
        RosterMember {
            harness_session: None,
            team_name: team.parse().expect("team"),
            agent_name: agent.parse().expect("agent"),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::CodexCli,
            agent_type: AgentType::Worker,
            model: ModelName::default(),
            recipient_pane_id: None,
            metadata_json,
        }
    }

    fn roster(team: &str, members: Vec<RosterMember>) -> RosterSnapshot {
        RosterSnapshot {
            team_name: team.parse().expect("team"),
            members,
            refreshed_at: None,
        }
    }

    fn seed_legacy_cross_team_duplicate(store: &SqliteRosterStore) {
        store
            .save_roster(&roster(
                "team-a",
                vec![roster_member("team-a", "alex", None)],
            ))
            .expect("first roster");
        store
            .db
            .with_connection(|connection| {
                connection
                    .execute(
                        "INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at)
                         VALUES ('team-b', 'alex', 'permanent', 'codex-cli', 'worker', '', '{}', 'now');",
                        [],
                    )
                    .map_err(|error| {
                        atm_error::atm_message_validation_failed_default(format!("seed legacy collision: {error}"))
                    })?;
                Ok(())
            })
            .expect("seed legacy collision");
    }

    fn seed_legacy_cross_team_duplicates(store: &SqliteRosterStore) {
        store
            .save_roster(&roster(
                "team-a",
                vec![
                    roster_member("team-a", "lead", None),
                    roster_member("team-a", "quality", None),
                ],
            ))
            .expect("first roster");
        store
            .db
            .with_connection(|connection| {
                connection
                    .execute_batch(
                        "INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at)
                         VALUES
                            ('team-b', 'lead', 'permanent', 'codex-cli', 'worker', '', '{}', 'now'),
                            ('team-b', 'quality', 'permanent', 'codex-cli', 'worker', '', '{}', 'now');",
                    )
                    .map_err(|error| {
                        atm_error::atm_message_validation_failed_default(format!("seed legacy collisions: {error}"))
                    })?;
                Ok(())
            })
            .expect("seed legacy collisions");
    }

    #[test]
    fn malformed_rows_are_skipped_in_roster_team_and_unique_name_reads() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let store = &backend.roster_store;
        store.db.with_connection(|connection| {
            connection.execute_batch("PRAGMA ignore_check_constraints = ON;
              INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES
              ('good-team','good','permanent','codex-cli','worker','','{}','now'),
              ('good-team','bad-json','permanent','codex-cli','worker','','{','now'),
              ('good-team','bad-harness','permanent','invalid','worker','','{}','now'),
              ('good-team','bad-kind','invalid','codex-cli','worker','','{}','now'),
              ('good-team','../bad','permanent','codex-cli','worker','','{}','now'),
              ('../bad','valid','permanent','codex-cli','worker','','{}','now');")
                .map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            Ok(())
        }).unwrap();
        let team: TeamName = "good-team".parse().unwrap();
        let roster = store.load_roster(&team).unwrap();
        assert_eq!(
            roster
                .members
                .iter()
                .map(|m| m.agent_name.as_str())
                .collect::<Vec<_>>(),
            vec!["good"]
        );
        assert_eq!(store.list_teams().unwrap(), vec![team.clone()]);
        let names = store.unique_names().unwrap();
        assert!(names.iter().any(|name| name.agent_name.as_str() == "good"));
        assert!(
            !names
                .iter()
                .any(|name| name.agent_name.as_str() == "bad-json"
                    || name.agent_name.as_str() == "../bad")
        );
        assert!(
            store.save_roster(&roster).is_err(),
            "write-time uniqueness scan rejects corrupt rows in other teams"
        );
        let hydrated = crate::roster_runtime::build_write_through_roster(backend.roster_store())
            .expect("other teams hydrate");
        assert_eq!(
            hydrated.store().load_roster(&team).unwrap().members.len(),
            1
        );
    }

    #[test]
    fn roster_replacement_removes_skipped_rows_of_that_team() {
        let backend = SqliteStorageBackend::in_memory_for_test().unwrap();
        let store = &backend.roster_store;
        store.db.with_connection(|connection| {
            connection.execute_batch("INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES
                ('test-team','good','permanent','codex-cli','worker','','{}','now'),
                ('test-team','bad','permanent','codex-cli','worker','','{','now');")
                .map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            Ok(())
        }).unwrap();
        let team: TeamName = "test-team".parse().unwrap();
        let snapshot = store.load_roster(&team).unwrap();
        assert_eq!(snapshot.members.len(), 1);
        store
            .save_roster(&snapshot)
            .expect("repair replaces malformed row");
        let count = store
            .db
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM team_roster WHERE team_name='test-team'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn roster_cap_truncates_and_sqlite_column_errors_remain_errors() {
        let backend = SqliteStorageBackend::in_memory_for_test().expect("backend");
        let store = &backend.roster_store;
        store.db.with_connection(|connection| {
            let transaction = connection.transaction().map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            for i in 0..=MAX_CANONICAL_ROSTER_MEMBERS {
                transaction.execute(
                    "INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES (?1, ?2, 'permanent', 'codex-cli', 'worker', '', '{}', 'now')",
                    params!["cap-team", format!("member-{i:04}")],
                ).map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            }
            transaction.commit().map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            Ok(())
        }).unwrap();
        let team: TeamName = "cap-team".parse().unwrap();
        assert_eq!(
            store.load_roster(&team).unwrap().members.len(),
            MAX_CANONICAL_ROSTER_MEMBERS
        );
        store.db.with_connection(|connection| {
            connection.execute("UPDATE team_roster SET metadata_json = x'ff' WHERE team_name = 'cap-team' AND agent_name = 'member-0000'", [])
                .map_err(|e| atm_error::atm_message_validation_failed_default(e.to_string()))?;
            Ok(())
        }).unwrap();
        assert!(
            store.load_roster(&team).is_err(),
            "SQLite column decoding failures must propagate"
        );
    }

    #[test]
    fn list_teams_propagates_agent_column_decode_failure() {
        let backend = SqliteStorageBackend::in_memory_for_test().unwrap();
        let store = &backend.roster_store;
        store.db.with_connection(|connection| {
            connection.execute_batch("INSERT INTO team_roster(team_name, agent_name, member_kind, harness, agent_type, model, metadata_json, updated_at) VALUES ('team-a', x'ff', 'permanent', 'codex-cli', 'worker', '', '{}', 'now');")
                .map_err(|error| atm_error::atm_message_validation_failed_default(error.to_string()))?;
            Ok(())
        }).unwrap();
        assert!(
            store.list_teams().is_err(),
            "SQLite column errors must propagate"
        );
    }

    #[test]
    fn unique_name_permutations() {
        #[derive(Clone, Copy)]
        struct MemberSpec {
            team: &'static str,
            name: &'static str,
            alias: Option<&'static str>,
        }
        struct Case {
            id: &'static str,
            initial: &'static [MemberSpec],
            write_team: &'static str,
            write: &'static [MemberSpec],
            remove_team_before_write: Option<&'static str>,
            expected_accept: bool,
        }

        let cases = [
            Case {
                id: "unique_name_a01_same_team_canonical_duplicate",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: None,
                }],
                write_team: "team-a",
                write: &[
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: None,
                    },
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: None,
                    },
                ],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a02_first_canonical_name",
                initial: &[],
                write_team: "team-a",
                write: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: None,
                }],
                remove_team_before_write: None,
                expected_accept: true,
            },
            Case {
                id: "unique_name_a03_cross_team_canonical_duplicate",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: None,
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "bob",
                    alias: None,
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a04_cross_team_canonical_with_alias",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: None,
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                remove_team_before_write: None,
                expected_accept: true,
            },
            Case {
                id: "unique_name_a05_alias_collides_other_team_canonical",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: None,
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "robert",
                    alias: Some("bob"),
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a06_canonical_collides_other_team_alias",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "robert",
                    alias: Some("bob"),
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "bob",
                    alias: None,
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a07_canonical_collides_same_team_alias",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "robert",
                    alias: Some("bob"),
                }],
                write_team: "team-a",
                write: &[
                    MemberSpec {
                        team: "team-a",
                        name: "robert",
                        alias: Some("bob"),
                    },
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: None,
                    },
                ],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a08_alias_collides_other_team_alias",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "robert",
                    alias: Some("bob"),
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "sam",
                    alias: Some("bob"),
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a09_canonical_may_match_aliased_member",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "bob",
                    alias: None,
                }],
                remove_team_before_write: None,
                expected_accept: true,
            },
            Case {
                id: "unique_name_a10_alias_may_match_aliased_member_canonical",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "sam",
                    alias: Some("bob"),
                }],
                remove_team_before_write: None,
                expected_accept: true,
            },
            Case {
                id: "unique_name_a11_alias_collides_other_team_alias",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a12_clearing_cross_team_duplicate_alias",
                initial: &[
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: None,
                    },
                    MemberSpec {
                        team: "team-b",
                        name: "bob",
                        alias: Some("bobby"),
                    },
                ],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "bob",
                    alias: None,
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a13_clearing_alias_frees_name",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                write_team: "team-a",
                write: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: None,
                }],
                remove_team_before_write: None,
                expected_accept: true,
            },
            Case {
                id: "unique_name_a14_update_alias_rejects_other_team_alias",
                initial: &[
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: Some("bobby"),
                    },
                    MemberSpec {
                        team: "team-b",
                        name: "sam",
                        alias: None,
                    },
                ],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "sam",
                    alias: Some("bobby"),
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a15_update_alias_may_match_aliased_member_canonical",
                initial: &[
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: Some("bobby"),
                    },
                    MemberSpec {
                        team: "team-b",
                        name: "sam",
                        alias: None,
                    },
                ],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "sam",
                    alias: Some("bob"),
                }],
                remove_team_before_write: None,
                expected_accept: true,
            },
            Case {
                id: "unique_name_a16_update_alias_rejects_other_team_canonical",
                initial: &[
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: None,
                    },
                    MemberSpec {
                        team: "team-b",
                        name: "sam",
                        alias: None,
                    },
                ],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "sam",
                    alias: Some("bob"),
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a17_same_team_alias_duplicate",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                write_team: "team-a",
                write: &[
                    MemberSpec {
                        team: "team-a",
                        name: "bob",
                        alias: Some("bobby"),
                    },
                    MemberSpec {
                        team: "team-a",
                        name: "sam",
                        alias: Some("bobby"),
                    },
                ],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a18_whitespace_alias_is_absent",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "alex",
                    alias: None,
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "alex",
                    alias: Some("  "),
                }],
                remove_team_before_write: None,
                expected_accept: false,
            },
            Case {
                id: "unique_name_a19_removing_a_member_frees_its_effective_name",
                initial: &[MemberSpec {
                    team: "team-a",
                    name: "bob",
                    alias: Some("bobby"),
                }],
                write_team: "team-b",
                write: &[MemberSpec {
                    team: "team-b",
                    name: "sam",
                    alias: Some("bobby"),
                }],
                remove_team_before_write: Some("team-a"),
                expected_accept: true,
            },
        ];

        for case in cases {
            let store = SqliteStorageBackend::in_memory_for_test()
                .expect(case.id)
                .roster_store;
            for team in ["team-a", "team-b"] {
                let members = case
                    .initial
                    .iter()
                    .filter(|member| member.team == team)
                    .map(|member| roster_member(member.team, member.name, member.alias))
                    .collect::<Vec<_>>();
                if !members.is_empty() {
                    store.save_roster(&roster(team, members)).expect(case.id);
                }
            }
            if let Some(team) = case.remove_team_before_write {
                store.save_roster(&roster(team, Vec::new())).expect(case.id);
            }
            let result = store.save_roster(&roster(
                case.write_team,
                case.write
                    .iter()
                    .map(|member| roster_member(member.team, member.name, member.alias))
                    .collect(),
            ));
            assert_eq!(result.is_ok(), case.expected_accept, "{}", case.id);
            if !case.expected_accept {
                let error = result.expect_err(case.id);
                assert!(
                    atm_error::render(&error).contains("roster unique-name collision"),
                    "{}: {error}",
                    case.id
                );
                assert!(
                    atm_error::render(&error).contains("--alias"),
                    "{}: {error}",
                    case.id
                );
            }
        }
    }

    #[test]
    fn unique_name_a26_legacy_collision_is_readable_and_unchanged_write_succeeds() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicate(&store);

        assert_eq!(
            store
                .load_roster(&"team-b".parse().expect("team"))
                .expect("read")
                .members
                .len(),
            1
        );
        store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "alex", None)],
            ))
            .expect("an unchanged legacy collision must not block the write");
    }

    #[test]
    fn unique_name_a26b_delta_writes_repair_multiple_legacy_collisions_one_at_a_time() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicates(&store);

        store
            .save_roster(&roster(
                "team-b",
                vec![
                    roster_member("team-b", "lead", Some("team-b-lead")),
                    roster_member("team-b", "quality", None),
                ],
            ))
            .expect("the first alias repair must not revalidate quality");
        store
            .save_roster(&roster(
                "team-b",
                vec![
                    roster_member("team-b", "lead", Some("team-b-lead")),
                    roster_member("team-b", "quality", Some("team-b-quality")),
                ],
            ))
            .expect("the second alias repair must clear the final collision");
        assert!(
            roster_unique_name_collisions(&store.unique_names().expect("unique names")).is_empty()
        );
    }

    #[test]
    fn unique_name_i01_delta_helper_matches_durable_write_gate() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicate(&store);
        let persisted = store.unique_names().expect("persisted names");
        let unchanged = persisted
            .iter()
            .filter(|name| name.team_name.as_str() == "team-b")
            .cloned()
            .collect::<Vec<_>>();
        assert!(roster_write_delta(&persisted, &unchanged).is_empty());
        store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "alex", None)],
            ))
            .expect("unchanged effective names are accepted by the durable gate");

        let persisted = store.unique_names().expect("persisted names");
        let changed = vec![RosterUniqueName {
            team_name: "team-b".parse().expect("team"),
            agent_name: "carol".parse().expect("agent"),
            unique_name: "alex".to_owned(),
        }];
        assert_eq!(roster_write_delta(&persisted, &changed), changed);
        store
            .save_roster(&roster(
                "team-b",
                vec![
                    roster_member("team-b", "alex", None),
                    roster_member("team-b", "carol", Some("alex")),
                ],
            ))
            .expect_err("the same changed effective name must be rejected durably");
    }

    #[test]
    fn unique_name_g03_durable_collision_uses_the_shared_error_contract() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        store
            .save_roster(&roster(
                "team-a",
                vec![roster_member("team-a", "robert", Some("bob"))],
            ))
            .expect("seed owner");

        let error = store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "bob", None)],
            ))
            .expect_err("durable write must reject the collision");
        let expected = roster_unique_name_collision_error(&[
            RosterUniqueName {
                team_name: "team-a".parse().expect("team"),
                agent_name: "robert".parse().expect("agent"),
                unique_name: "bob".to_owned(),
            },
            RosterUniqueName {
                team_name: "team-b".parse().expect("team"),
                agent_name: "bob".parse().expect("agent"),
                unique_name: "bob".to_owned(),
            },
        ]);

        assert_eq!(error.code(), expected.code());
        assert_eq!(atm_error::render(&error), atm_error::render(&expected));
    }

    #[test]
    fn unique_name_a27_legacy_collision_blocks_a_write_that_creates_a_colliding_name() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicate(&store);

        let error = store
            .save_roster(&roster(
                "team-b",
                vec![
                    roster_member("team-b", "alex", None),
                    roster_member("team-b", "carol", Some("alex")),
                ],
            ))
            .expect_err("a new effective name reusing the collision is rejected");

        assert!(atm_error::render(&error).contains("(team-a, alex)"));
        assert_eq!(
            store
                .load_roster(&"team-b".parse().expect("team"))
                .expect("roster remains readable")
                .members
                .len(),
            1
        );
    }

    #[test]
    fn unique_name_a30_legacy_collision_does_not_block_an_unrelated_team_write() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicate(&store);

        store
            .save_roster(&roster(
                "team-c",
                vec![roster_member("team-c", "carol", None)],
            ))
            .expect("a team that does not participate in the collision may still write");

        assert_eq!(
            store
                .load_roster(&"team-c".parse().expect("team"))
                .expect("roster")
                .members
                .len(),
            1
        );
    }

    #[test]
    fn unique_name_a28_aliasing_the_legacy_conflict_allows_the_next_write() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicate(&store);

        store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "alex", Some("bobby"))],
            ))
            .expect("alias removes conflict");
        store
            .save_roster(&roster(
                "team-b",
                vec![
                    roster_member("team-b", "alex", Some("bobby")),
                    roster_member("team-b", "carol", None),
                ],
            ))
            .expect("unrelated write succeeds after aliasing");
    }

    #[test]
    fn unique_name_a29_removing_the_legacy_conflict_allows_the_next_write() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        seed_legacy_cross_team_duplicate(&store);

        store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "carol", None)],
            ))
            .expect("removal removes conflict before next write");
    }

    #[test]
    fn unique_name_a20_removing_a_team_roster_frees_its_canonical_name() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        store
            .save_roster(&roster(
                "team-a",
                vec![roster_member("team-a", "bob", None)],
            ))
            .expect("seed team roster");
        store
            .save_roster(&roster("team-a", vec![]))
            .expect("remove team roster");

        store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "bob", None)],
            ))
            .expect("removed team canonical name is available");
    }

    #[test]
    fn unique_name_a23_store_rejects_non_cli_canonical_name_collisions() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        store
            .save_roster(&roster(
                "team-a",
                vec![roster_member("team-a", "bob", None)],
            ))
            .expect("first roster");

        let error = store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "bob", None)],
            ))
            .expect_err("store boundary rejects a bypassing caller");
        assert!(atm_error::render(&error).contains("(team-a, bob)"));
        assert!(atm_error::render(&error).contains("(team-b, bob)"));
    }

    #[test]
    fn unique_name_a24_store_rejects_imported_cross_team_collision() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        store
            .save_roster(&roster(
                "team-a",
                vec![roster_member("team-a", "bob", None)],
            ))
            .expect("first roster");

        let imported = roster("team-b", vec![roster_member("team-b", "bob", None)]);
        let error = store
            .save_roster(&imported)
            .expect_err("roster import uses the same durable enforcement");
        assert!(atm_error::render(&error).contains("(team-a, bob)"));
    }

    #[test]
    fn unique_name_a25_compares_effective_names_case_sensitively() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        store
            .save_roster(&roster(
                "team-a",
                vec![roster_member("team-a", "Bob", None)],
            ))
            .expect("uppercase canonical name");
        store
            .save_roster(&roster(
                "team-b",
                vec![roster_member("team-b", "bob", None)],
            ))
            .expect("case-distinct name remains available");
    }

    #[test]
    fn save_and_load_support_python_graft_harnesses() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        let team: TeamName = "team-a".parse().expect("team");
        let roster = RosterSnapshot {
            team_name: team.clone(),
            members: vec![
                RosterMember {
                    harness_session: None,
                    team_name: team.clone(),
                    agent_name: "hermes-agent".parse().expect("agent"),
                    member_kind: RosterMemberKind::Permanent,
                    harness: RosterHarness::Hermes,
                    agent_type: AgentType::Worker,
                    model: ModelName::default(),
                    recipient_pane_id: None,
                    metadata_json: Map::new(),
                },
                RosterMember {
                    harness_session: None,
                    team_name: team.clone(),
                    agent_name: "python-agent".parse().expect("agent"),
                    member_kind: RosterMemberKind::Permanent,
                    harness: RosterHarness::PythonGraft,
                    agent_type: AgentType::Worker,
                    model: ModelName::default(),
                    recipient_pane_id: None,
                    metadata_json: Map::new(),
                },
            ],
            refreshed_at: None,
        };

        store.save_roster(&roster).expect("save roster");
        let loaded = store.load_roster(&team).expect("load roster");
        assert_eq!(
            loaded
                .members
                .iter()
                .map(|member| member.harness)
                .collect::<Vec<_>>(),
            vec![RosterHarness::Hermes, RosterHarness::PythonGraft]
        );
    }

    #[test]
    fn save_roster_rejects_mismatched_team_names() {
        let store = SqliteStorageBackend::in_memory_for_test()
            .expect("backend")
            .roster_store;
        let team: TeamName = "team-a".parse().expect("team");
        let other_team: TeamName = "team-b".parse().expect("team");
        let agent: AgentName = TEST_WORKER.parse().expect("agent");
        let roster = RosterSnapshot {
            team_name: team,
            members: vec![RosterMember {
                harness_session: None,
                team_name: other_team,
                agent_name: agent,
                member_kind: RosterMemberKind::Permanent,
                harness: RosterHarness::ClaudeCode,
                agent_type: AgentType::Worker,
                model: ModelName::default(),
                recipient_pane_id: None,
                metadata_json: Map::new(),
            }],
            refreshed_at: Some(IsoTimestamp::now()),
        };

        let error = store.save_roster(&roster).expect_err("mismatch");
        assert!(atm_error::render(&error).contains("did not match request team"));
    }
}
