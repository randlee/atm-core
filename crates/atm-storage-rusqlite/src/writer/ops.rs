use super::ops_envelope::StorageEnvelope;

#[path = "ops_admission.rs"]
mod ops_admission;
use crate::search_schema::{
    InsertedMessageProjection, delete_message_projection, sync_inserted_message_projection,
    sync_message_projection_by_key, sync_template_projection,
};
use crate::shared_db::{SharedDbTarget, serialize_json, sqlite_error, sqlite_thread_mode};
use atm_storage::TaskCloseOutcome;
use atm_storage::contract::{
    AcknowledgementCommit, AcknowledgementReplyBuilder, AcknowledgementSource,
    HarnessSessionRegistration, MailboxScope, Message, MessageKey,
};
use atm_storage::schema::MessageEnvelope;
use atm_storage::types::{AgentName, IsoTimestamp, TeamName};
use atm_storage::{
    DecomposedMessageAdmission, DecomposedMessageAdmissionOutcome, DiagnosticEvent,
    MessageWriteOrigin, TemplateMessageAdmission, TemplateRegistration,
    TemplateRegistrationOutcome,
};
use atm_storage::{MoveTarget, TaskId};
use rusqlite::{Connection, OptionalExtension, params};
use sc_error::Error;
use serde_json::Value;
use std::sync::Arc;

pub(crate) const MAX_ENVELOPE_JSON_BYTES: usize = 1_048_576;

type DecomposedWorkflowColumns<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<String>,
    Option<String>,
);

#[derive(Clone)]
pub(crate) enum WriteOp {
    /// The sole mutation admitted from the asynchronous mailbox-read path.
    /// It never carries immutable message contents or performs selection.
    ApplyReadDisplayState {
        mailbox: MailboxScope,
        message_ids: Vec<MessageKey>,
        seen_watermark: Option<IsoTimestamp>,
        provenance: MessageWriteOrigin,
    },
    DeleteMessage {
        key: MessageKey,
        provenance: MessageWriteOrigin,
    },
    UpsertMessage {
        record: Box<Message>,
        provenance: MessageWriteOrigin,
    },
    /// A related group of immutable records that must either all become
    /// visible or none do.  AI.31 uses this for the ACK reply and the
    /// acknowledged source record.
    UpsertMessages(Vec<Message>),
    Acknowledge {
        source: AcknowledgementSource,
        builder: Arc<dyn AcknowledgementReplyBuilder>,
        provenance: MessageWriteOrigin,
    },
    TaskMove {
        team: TeamName,
        task_id: TaskId,
        actor: AgentName,
        target: MoveTarget,
        at: IsoTimestamp,
        provenance: MessageWriteOrigin,
    },
    RegisterTemplate(Box<TemplateRegistration>),
    AdmitDecomposedMessage(Box<DecomposedMessageAdmission>),
    AdmitTemplateMessage(Box<TemplateMessageAdmission>),
    /// Lower-priority callers submit bounded, already-redacted batches only.
    SetHarnessSession {
        team: TeamName,
        member: AgentName,
        registration: Option<HarnessSessionRegistration>,
    },
    RecordDiagnostics(Vec<DiagnosticEvent>),
    /// Retention shares the lower-priority diagnostic writer lane.
    PruneDiagnostics {
        now_unix_ms: i64,
    },
}

impl std::fmt::Debug for WriteOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApplyReadDisplayState {
                mailbox,
                message_ids,
                seen_watermark,
                ..
            } => formatter
                .debug_struct("ApplyReadDisplayState")
                .field("mailbox", mailbox)
                .field("message_ids", &message_ids.len())
                .field("seen_watermark", seen_watermark)
                .finish(),
            Self::DeleteMessage { key, .. } => {
                formatter.debug_tuple("DeleteMessage").field(key).finish()
            }
            Self::UpsertMessage { .. } => formatter.write_str("UpsertMessage(..)"),
            Self::UpsertMessages(_) => formatter.write_str("UpsertMessages(..)"),
            Self::Acknowledge { source, .. } => formatter
                .debug_struct("Acknowledge")
                .field("source", source)
                .finish_non_exhaustive(),
            Self::TaskMove {
                team,
                task_id,
                actor,
                target,
                ..
            } => formatter
                .debug_struct("TaskMove")
                .field("team", team)
                .field("task_id", task_id)
                .field("actor", actor)
                .field("target", target)
                .finish(),
            Self::RegisterTemplate(request) => formatter
                .debug_tuple("RegisterTemplate")
                .field(&request.sha)
                .finish(),
            Self::AdmitDecomposedMessage(admission) => formatter
                .debug_tuple("AdmitDecomposedMessage")
                .field(&admission.message.key)
                .finish(),
            Self::AdmitTemplateMessage(admission) => formatter
                .debug_tuple("AdmitTemplateMessage")
                .field(&admission.record.message_key)
                .finish(),
            Self::SetHarnessSession { .. } => formatter.write_str("SetHarnessSession(..)"),
            Self::RecordDiagnostics(events) => formatter
                .debug_tuple("RecordDiagnostics")
                .field(&events.len())
                .finish(),
            Self::PruneDiagnostics { now_unix_ms } => formatter
                .debug_struct("PruneDiagnostics")
                .field("now_unix_ms", now_unix_ms)
                .finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum WriteOpResult {
    ReadDisplayStateApplied,
    MessageDeleted,
    UpsertMessage {
        inserted: bool,
        /// Populated only when an immutable-key duplicate won the admission
        /// race. Loading it on the writer connection keeps async callers from
        /// opening a synchronous reader connection after awaiting the queue.
        existing: Option<Box<Message>>,
        /// Populated when a newly inserted local close report targeted a task
        /// that was already complete.
        already_closed: Option<TaskCloseOutcome>,
        task_assignee: Option<AgentName>,
        queued_position: Option<u32>,
        reassign_notice: Option<Box<Message>>,
        /// Populated when task governance rejected the operation after
        /// retaining its report as ordinary mail.
        task_rejection: Option<Error>,
        task_events: Vec<atm_storage::TaskEventRow>,
    },
    UpsertMessages,
    Acknowledged(Box<AcknowledgementCommit>),
    TaskMoved(atm_storage::TaskMoveRecord),
    TemplateRegistration(TemplateRegistrationOutcome),
    DecomposedMessageAdmission(DecomposedMessageAdmissionOutcome),
    TemplateMessageAdmission {
        inserted: bool,
        existing: Option<Box<Message>>,
        task_assignee: Option<AgentName>,
        queued_position: Option<u32>,
        reassign_notice: Option<Box<Message>>,
        task_rejection: Option<Error>,
        task_events: Vec<atm_storage::TaskEventRow>,
    },
    HarnessSessionStored(bool),
    DiagnosticsRecorded,
    DiagnosticsPruned(u64),
}

pub(crate) fn execute(
    op: &WriteOp,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    match op {
        WriteOp::ApplyReadDisplayState { .. } => {
            execute_read_display_state_op(op, connection, target)
        }
        WriteOp::DeleteMessage { key, provenance } => {
            execute_delete_message(key, *provenance, connection, target)
        }
        WriteOp::UpsertMessage { record, provenance } => {
            super::message_admission::execute_upsert_message(
                record,
                *provenance,
                connection,
                target,
            )
        }
        WriteOp::UpsertMessages(records) => execute_upsert_messages(records, connection, target),
        WriteOp::Acknowledge {
            source,
            builder,
            provenance,
        } => ops_admission::execute_acknowledgement_with_fence(
            source,
            builder,
            *provenance,
            connection,
            target,
        ),
        WriteOp::TaskMove {
            team,
            task_id,
            actor,
            target: target_pos,
            at,
            provenance,
        } => ops_admission::execute_task_move_with_fence(
            ops_admission::TaskMoveDetails {
                team,
                task_id,
                actor,
                target: target_pos,
                at: *at,
            },
            *provenance,
            connection,
            target,
        ),
        WriteOp::RegisterTemplate(request) => {
            execute_template_registration(request, connection, target)
        }
        WriteOp::AdmitDecomposedMessage(admission) => {
            execute_decomposed_message_admission(admission, connection, target)
        }
        WriteOp::AdmitTemplateMessage(admission) => {
            ops_admission::execute_admit_template_message(admission, connection, target)
        }
        WriteOp::SetHarnessSession {
            team,
            member,
            registration,
        } => set_harness_session(connection, team, member, registration.as_ref(), target),
        WriteOp::RecordDiagnostics(events) => execute_diagnostic_batch(events, connection, target),
        WriteOp::PruneDiagnostics { now_unix_ms } => {
            execute_diagnostic_prune(*now_unix_ms, connection, target)
        }
    }
}

fn set_harness_session(
    connection: &Connection,
    team: &TeamName,
    member: &AgentName,
    registration: Option<&HarnessSessionRegistration>,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    let json = registration
        .map(|value| serialize_json(value, "roster session registration"))
        .transpose()?;
    let sql = "UPDATE team_roster SET harness_session_json=?3 WHERE team_name=?1 AND agent_name=?2";
    let n = connection
        .execute(sql, params![team.as_str(), member.as_str(), json])
        .map_err(|e| sqlite_error(target, "failed to update roster session registration", e))?;
    Ok(WriteOpResult::HarnessSessionStored(n != 0))
}

fn execute_read_display_state_op(
    op: &WriteOp,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    let WriteOp::ApplyReadDisplayState {
        mailbox,
        message_ids,
        seen_watermark,
        provenance,
    } = op
    else {
        unreachable!("read display helper only receives read display operations")
    };
    super::read_display_state::execute_read_display_state(
        mailbox,
        message_ids,
        *seen_watermark,
        *provenance,
        connection,
        target,
    )
}

fn execute_delete_message(
    key: &MessageKey,
    provenance: MessageWriteOrigin,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    super::message_admission::validate_cron_generation_fence(provenance, connection)?;
    delete_message_projection(connection, target, key.as_str())?;
    connection
        .execute(
            "DELETE FROM mail_message_states WHERE message_key = ?1;",
            params![key.as_ref()],
        )
        .map_err(|error| sqlite_error(target, "failed to delete sqlite message state", error))?;
    connection
        .execute(
            "DELETE FROM mail_messages WHERE message_key = ?1;",
            params![key.as_ref()],
        )
        .map_err(|error| sqlite_error(target, "failed to delete sqlite message", error))?;
    Ok(WriteOpResult::MessageDeleted)
}

fn execute_upsert_messages(
    records: &[Message],
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    for record in records {
        let _ = super::message_admission::execute_upsert_message(
            record,
            MessageWriteOrigin::Local,
            connection,
            target,
        )?;
    }
    Ok(WriteOpResult::UpsertMessages)
}

fn execute_diagnostic_batch(
    events: &[DiagnosticEvent],
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    for event in events {
        connection.execute(
            "INSERT INTO diagnostic_events (ts_unix_ms, level, component, code, correlation_id, origin, message, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![event.ts_unix_ms, event.level, event.component, event.code, event.correlation_id, event.origin, event.message, event.detail],
        ).map_err(|error| sqlite_error(target, "failed to record diagnostic timeline batch", error))?;
    }
    Ok(WriteOpResult::DiagnosticsRecorded)
}

fn execute_diagnostic_prune(
    now_unix_ms: i64,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    let cutoff = now_unix_ms - crate::DIAGNOSTIC_MAX_AGE_DAYS * 24 * 60 * 60 * 1_000;
    let expired_rows = connection
        .execute(
            "DELETE FROM diagnostic_events WHERE id IN (SELECT id FROM diagnostic_events WHERE ts_unix_ms < ?1 ORDER BY id LIMIT ?2)",
            params![cutoff, crate::sqlite_integer(crate::DIAGNOSTIC_PRUNE_BATCH, "diagnostic prune batch")?],
        )
        .map_err(|error| sqlite_error(target, "failed to prune expired diagnostic events", error))?;
    if expired_rows > 0 {
        return Ok(WriteOpResult::DiagnosticsPruned(expired_rows as u64));
    }
    let excess_rows = connection.execute(
        "DELETE FROM diagnostic_events WHERE id IN (SELECT id FROM diagnostic_events ORDER BY ts_unix_ms DESC, id DESC LIMIT ?1 OFFSET ?2)",
        params![crate::sqlite_integer(crate::DIAGNOSTIC_PRUNE_BATCH, "diagnostic prune batch")?, crate::sqlite_integer(crate::DIAGNOSTIC_MAX_ROWS, "diagnostic max rows")?],
    ).map_err(|error| sqlite_error(target, "failed to prune excess diagnostic events", error))?;
    Ok(WriteOpResult::DiagnosticsPruned(excess_rows as u64))
}

fn execute_template_registration(
    request: &TemplateRegistration,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    request.validate()?;
    let inserted = insert_template_if_absent(request, connection, target)?;
    Ok(WriteOpResult::TemplateRegistration(if inserted {
        TemplateRegistrationOutcome::Inserted
    } else {
        TemplateRegistrationOutcome::AlreadyRegistered
    }))
}

fn execute_decomposed_message_admission(
    admission: &DecomposedMessageAdmission,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    admission.validate()?;
    let template_inserted = insert_template_if_absent(&admission.template, connection, target)?;
    let existing_template_sha = connection
        .query_row(
            "SELECT template_sha FROM mail_messages WHERE message_key = ?1 LIMIT 1",
            params![admission.message.key.as_str()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|error| {
            sqlite_error(target, "failed to inspect decomposed message target", error)
        })?
        .ok_or_else(|| {
            atm_error::atm_mailbox_write_failed(
                "decomposed admission requires an existing canonical message",
            )
        })?;

    if let Some(existing) = existing_template_sha {
        if existing == admission.message.template_sha.as_str() {
            return Ok(WriteOpResult::DecomposedMessageAdmission(
                DecomposedMessageAdmissionOutcome::MessageAlreadyPresent,
            ));
        }
        return Err(atm_error::atm_message_validation_failed_default(
            "an existing decomposed message cannot be rebound to a different template SHA",
        ));
    }

    let vars_json = serialize_json(admission.message.vars.as_map(), "decomposed message vars")?;
    let tags_json = serialize_json(&admission.message.tags, "decomposed message tags")?;
    persist_decomposed_message_columns(admission, connection, target, vars_json, tags_json)?;
    Ok(WriteOpResult::DecomposedMessageAdmission(
        DecomposedMessageAdmissionOutcome::Inserted {
            template: if template_inserted {
                TemplateRegistrationOutcome::Inserted
            } else {
                TemplateRegistrationOutcome::AlreadyRegistered
            },
        },
    ))
}

fn persist_decomposed_message_columns(
    admission: &DecomposedMessageAdmission,
    connection: &Connection,
    target: &SharedDbTarget,
    vars_json: String,
    tags_json: String,
) -> Result<(), Error> {
    let (
        workflow_scope_kind,
        workflow_scope_id,
        workflow_state,
        workflow_stage,
        workflow_transition,
        workflow_iteration,
        applied_template_tags_json,
        effective_tags_json,
    ) = decomposed_workflow_columns(admission)?;
    let changed = connection
        .execute(
            "UPDATE mail_messages
             SET template_sha = ?1, vars_json = ?2, category = ?3,
                 tags_json = ?4, content_format = ?5, message_text = NULL,
                 workflow_scope_kind = ?6, workflow_scope_id = ?7,
                 workflow_state = ?8, workflow_stage = ?9,
                 workflow_transition = ?10, workflow_iteration = ?11,
                 applied_template_tags_json = ?12, effective_tags_json = ?13
             WHERE message_key = ?14 AND template_sha IS NULL",
            params![
                admission.message.template_sha.as_str(),
                vars_json,
                admission.message.category.as_deref(),
                tags_json,
                admission.message.content_format.as_deref(),
                workflow_scope_kind,
                workflow_scope_id,
                workflow_state,
                workflow_stage,
                workflow_transition,
                workflow_iteration,
                applied_template_tags_json,
                effective_tags_json,
                admission.message.key.as_str(),
            ],
        )
        .map_err(|error| {
            sqlite_error(
                target,
                "failed to persist decomposed message columns",
                error,
            )
        })?;
    if changed != 1 {
        return Err(atm_error::atm_mailbox_write_failed(
            "decomposed admission did not update exactly one canonical message",
        ));
    }
    sync_message_projection_by_key(connection, target, admission.message.key.as_str())?;
    Ok(())
}

fn decomposed_workflow_columns(
    admission: &DecomposedMessageAdmission,
) -> Result<DecomposedWorkflowColumns<'_>, Error> {
    match admission.message.workflow.as_ref() {
        Some(workflow) => Ok((
            Some(workflow.snapshot.scope_kind.as_str()),
            Some(workflow.snapshot.scope_id.as_str()),
            Some(workflow.snapshot.state.as_str()),
            Some(workflow.snapshot.stage.as_str()),
            Some(workflow.snapshot.transition.as_str()),
            workflow
                .snapshot
                .iteration
                .as_ref()
                .map(|iteration| iteration.as_str()),
            Some(serialize_json(
                &workflow.tag_provenance.applied_template_tags,
                "applied template tags",
            )?),
            Some(serialize_json(
                &workflow.tag_provenance.effective_tags,
                "effective tags",
            )?),
        )),
        None => Ok((None, None, None, None, None, None, None, None)),
    }
}

fn insert_template_if_absent(
    request: &TemplateRegistration,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<bool, Error> {
    let schema_json = serialize_json(&request.frontmatter, "template frontmatter")?;
    let inserted = connection
        .execute(
            "INSERT INTO message_templates(
                template_sha, template_type, template_name, content_bytes,
                content_text, output_format, schema_json, first_seen_at, first_seen_by
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(template_sha) DO NOTHING",
            params![
                request.sha.as_str(),
                request.template_type.as_deref(),
                request.template_name.as_deref(),
                request.content_bytes.as_slice(),
                request.content_text.as_str(),
                request.output_format.as_str(),
                schema_json,
                request.first_seen.at.to_string(),
                request.first_seen.by.as_str(),
            ],
        )
        .map_err(|error| sqlite_error(target, "failed to register immutable template", error))?
        == 1;
    sync_template_projection(
        connection,
        target,
        request.sha.as_str(),
        request.content_text.as_str(),
    )?;
    Ok(inserted)
}

fn execute_acknowledgement(
    source: &AcknowledgementSource,
    builder: &Arc<dyn AcknowledgementReplyBuilder>,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<WriteOpResult, Error> {
    let source = load_pending_ack_source(source, connection, target)?;
    let reply = builder.build_reply(&source)?;
    let mut acknowledged_source = source.clone();
    mark_source_acknowledged(&mut acknowledged_source, IsoTimestamp::now());
    let _ = super::message_admission::execute_upsert_message(
        &reply,
        MessageWriteOrigin::Local,
        connection,
        target,
    )?;
    let _ = super::message_admission::execute_upsert_message(
        &acknowledged_source,
        MessageWriteOrigin::Local,
        connection,
        target,
    )?;
    Ok(WriteOpResult::Acknowledged(Box::new(
        AcknowledgementCommit {
            reply,
            source: acknowledged_source,
        },
    )))
}

/// Applies the canonical acknowledged display state to a loaded source.
///
/// Completion-from-Assigned reuses this mutation before writing the source
/// back through the same writer transaction.
pub(super) fn mark_source_acknowledged(source: &mut Message, now: IsoTimestamp) {
    source.envelope.read = true;
    source.envelope.pending_ack_at = None;
    source.envelope.acknowledged_at = Some(now);
}

pub(super) fn load_pending_ack_source(
    source: &AcknowledgementSource,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<Message, Error> {
    let row = load_acknowledgement_source_row(source, connection, target)?;
    reject_acknowledgement_source_with_successor(source, connection, target)?;
    decode_pending_acknowledgement_source(source, row)
}

type AcknowledgementSourceRow = (
    String,
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn load_acknowledgement_source_row(
    source: &AcknowledgementSource,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<AcknowledgementSourceRow, Error> {
    connection
        .query_row(
            "SELECT mail_messages.message_key, mail_messages.envelope_json,
                    mail_message_states.read, mail_message_states.pending_ack_at,
                    mail_message_states.acknowledged_at, mail_message_states.expires_at
             FROM mail_messages
             JOIN mail_message_states
               ON mail_message_states.team = mail_messages.team
              AND mail_message_states.agent = mail_messages.agent
              AND mail_message_states.message_key = mail_messages.message_key
             WHERE mail_messages.team = ?1
               AND mail_messages.agent = ?2
               AND mail_messages.message_id = ?3
               AND mail_message_states.deleted_at IS NULL",
            params![
                source.team.as_str(),
                source.agent.as_str(),
                source.message_id.to_string()
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(|error| {
            crate::shared_db::sqlite_error(target, "failed to load acknowledgement source", error)
        })?
        .ok_or_else(|| {
            atm_error::atm_message_validation_failed(format!(
                "message {} was not found in {}@{}; it is unknown or not addressed to the caller",
                source.message_id, source.agent, source.team
            ))
            .with_hint(
                "verify the message ID belongs to the caller's mailbox before retrying `atm ack`",
            )
        })
}

fn reject_acknowledgement_source_with_successor(
    source: &AcknowledgementSource,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<(), Error> {
    let has_successor = connection
        .query_row(
            "SELECT 1 FROM mail_messages
             WHERE team = ?1 AND agent = ?2 AND parent_message_id = ?3
             LIMIT 1",
            params![
                source.team.as_str(),
                source.agent.as_str(),
                source.message_id.to_string()
            ],
            |_| Ok(()),
        )
        .optional()
        .map_err(|error| {
            crate::shared_db::sqlite_error(
                target,
                "failed to validate acknowledgement terminal source",
                error,
            )
        })?
        .is_some();
    if has_successor {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "message {} has been updated; acknowledge the current terminal message instead",
            source.message_id
        )));
    }
    Ok(())
}

fn decode_pending_acknowledgement_source(
    source: &AcknowledgementSource,
    row: AcknowledgementSourceRow,
) -> Result<Message, Error> {
    let (message_key, envelope_json, read, pending_ack_at, acknowledged_at, expires_at) = row;
    let mut envelope = serde_json::from_str::<atm_storage::schema::MessageEnvelope>(&envelope_json)
        .map_err(|_| {
            atm_error::atm_mailbox_read_failed("failed to decode acknowledgement source envelope")
        })?;
    envelope.read = read != 0;
    envelope.pending_ack_at = parse_timestamp(pending_ack_at, "pending_ack_at")?;
    envelope.acknowledged_at = parse_timestamp(acknowledged_at, "acknowledged_at")?;
    envelope.expires_at = parse_timestamp(expires_at, "expires_at")?;
    if envelope.pending_ack_at.is_none() {
        let state = if envelope.acknowledged_at.is_some() {
            "already acknowledged"
        } else {
            "not pending acknowledgement"
        };
        return Err(atm_error::atm_message_validation_failed(format!("message {} is {state}", source.message_id)).with_hint("only messages with a pending acknowledgement can be acknowledged; use `atm read --pending-ack` to inspect them"));
    }
    Ok(Message {
        team: source.team.clone(),
        agent: source.agent.clone(),
        message_key: MessageKey::new(message_key)?,
        envelope,
    })
}

fn parse_timestamp(value: Option<String>, field: &str) -> Result<Option<IsoTimestamp>, Error> {
    crate::store_support::parse_optional_stamp_with(value.as_deref(), |_| {
        atm_error::atm_mailbox_read_failed(format!("acknowledgement source {field} is invalid"))
    })
}

pub(super) fn insert_message_canonical(
    record: &Message,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<bool, Error> {
    let values = prepare_message_insert_values(record)?;
    let inserted = super::stmt_cache::insert_message_row(
        connection,
        params![
            record.team.as_str(),
            record.agent.as_str(),
            record.message_key.as_ref(),
            values.envelope_json,
            values.from_agent,
            values.source_chat_id,
            values.destination_chat_id,
            values.message_text,
            values.classification.category,
            values.classification.content_format,
            values.classification.tags_json,
            values.summary,
            values.message_at,
            values.message_id,
            values.parent_message_id,
            values.thread_mode,
            values.recorded_at.clone(),
        ],
    )
    .map_err(|error| map_message_insert_error(target, error))?
        == 1;
    if inserted {
        sync_inserted_message_projection(
            connection,
            target,
            InsertedMessageProjection {
                team: record.team.as_str(),
                agent: record.agent.as_str(),
                message_key: record.message_key.as_str(),
                message_id: values.message_id.as_deref(),
                message_at: &values.message_at,
                message_text: &values.message_text,
                summary: values.summary.as_deref(),
                tags_json: &values.classification.tags_json,
                from_agent: &values.from_agent,
            },
        )?;
    }
    let timestamps = InitialStateTimestamps {
        pending_ack_at: values.pending_ack_at,
        acknowledged_at: values.acknowledged_at,
        expires_at: values.expires_at,
        recorded_at: values.recorded_at,
    };
    insert_initial_message_state(connection, target, record, timestamps)?;
    Ok(inserted)
}

struct MessageInsertValues {
    envelope_json: String,
    from_agent: String,
    source_chat_id: Option<String>,
    destination_chat_id: Option<String>,
    message_text: String,
    classification: PlainTemplateClassification,
    summary: Option<String>,
    message_at: String,
    message_id: Option<String>,
    parent_message_id: Option<String>,
    thread_mode: Option<String>,
    recorded_at: String,
    pending_ack_at: Option<String>,
    acknowledged_at: Option<String>,
    expires_at: Option<String>,
}

fn prepare_message_insert_values(record: &Message) -> Result<MessageInsertValues, Error> {
    let envelope_json = serialize_json(
        &StorageEnvelope::new(&record.envelope),
        "mail-store envelope",
    )?;
    validate_message_record(record, envelope_json.len())?;
    // Accepted risk: `IsoTimestamp` is ATM's validated UTC timestamp newtype,
    // so column writes can reuse its canonical RFC3339 rendering directly.
    let expires_at = record.envelope.expires_at.map(rfc3339);
    let pending_ack_at = record
        .envelope
        .pending_ack_at
        .map(|value: IsoTimestamp| value.into_inner().to_rfc3339());
    let acknowledged_at = record
        .envelope
        .acknowledged_at
        .map(|value: IsoTimestamp| value.into_inner().to_rfc3339());
    Ok(MessageInsertValues {
        envelope_json,
        from_agent: record.envelope.from.to_string(),
        source_chat_id: record
            .envelope
            .source_chat_id
            .as_ref()
            .map(ToString::to_string),
        destination_chat_id: record
            .envelope
            .destination_chat_id
            .as_ref()
            .map(ToString::to_string),
        message_text: record.envelope.text.clone(),
        classification: message_classification(&record.envelope.extra)?,
        summary: record.envelope.summary.clone(),
        message_at: record.envelope.timestamp.into_inner().to_rfc3339(),
        message_id: record.envelope.message_id.as_ref().map(ToString::to_string),
        parent_message_id: record
            .envelope
            .parent_message_id
            .as_ref()
            .map(ToString::to_string),
        thread_mode: sqlite_thread_mode(record.envelope.thread_mode).map(str::to_owned),
        // Ingest timing is owned by the durable store, not by callers (ADR-005).
        recorded_at: IsoTimestamp::now().into_inner().to_rfc3339(),
        pending_ack_at,
        acknowledged_at,
        expires_at,
    })
}

/// The canonical envelope remains the single ordinary-message DTO.
/// Classification is carried in explicitly named metadata fields and projected
/// here into normal searchable columns; no core caller reaches SQLite or
/// constructs a second storage path.
struct PlainTemplateClassification {
    category: Option<String>,
    content_format: Option<String>,
    tags_json: String,
}

fn message_classification(
    extra: &serde_json::Map<String, Value>,
) -> Result<PlainTemplateClassification, Error> {
    let optional_string = |key: &str| -> Result<Option<String>, Error> {
        match extra.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(atm_error::atm_mailbox_write_failed(format!(
                "message classification metadata '{key}' must be a string or null"
            ))),
        }
    };
    let tags = match extra.get("tags") {
        None => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    atm_error::atm_mailbox_write_failed(
                        "message classification metadata 'tags' must be an array of strings",
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(atm_error::atm_mailbox_write_failed(
                "message classification metadata 'tags' must be an array of strings",
            ));
        }
    };
    Ok(PlainTemplateClassification {
        category: optional_string("category")?,
        content_format: optional_string("content_format")?,
        tags_json: serialize_json(&tags, "message classification tags")?,
    })
}

pub(super) fn load_existing_message(
    requested: &Message,
    connection: &Connection,
    target: &SharedDbTarget,
) -> Result<Message, Error> {
    let row = connection
        .query_row(
            "SELECT mail_messages.team, mail_messages.agent, mail_messages.envelope_json,
                    mail_message_states.read, mail_message_states.pending_ack_at,
                    mail_message_states.acknowledged_at, mail_message_states.expires_at
             FROM mail_messages
             LEFT JOIN mail_message_states
               ON mail_message_states.team = mail_messages.team
              AND mail_message_states.agent = mail_messages.agent
              AND mail_message_states.message_key = mail_messages.message_key
             WHERE mail_messages.team = ?1
               AND mail_messages.agent = ?2
               AND mail_messages.message_key = ?3",
            params![
                requested.team.as_str(),
                requested.agent.as_str(),
                requested.message_key.as_ref(),
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()
        .map_err(|error| sqlite_error(target, "failed to load duplicate message", error))?
        .ok_or_else(|| {
            atm_error::atm_daemon_unavailable_default(
                "sqlite writer reported an existing message key but the retained record could not be loaded",
            )
        })?;
    let (team, agent, envelope_json, read, pending_ack_at, acknowledged_at, expires_at) = row;
    let team = team.parse::<TeamName>().map_err(|error: Error| {
        atm_error::atm_message_validation_failed_default(format!(
            "failed to parse sqlite team for duplicate message {}: {}",
            requested.message_key,
            atm_error::render(&error)
        ))
    })?;
    let agent = agent.parse::<AgentName>().map_err(|error: Error| {
        atm_error::atm_message_validation_failed_default(format!(
            "failed to parse sqlite agent for duplicate message {}: {}",
            requested.message_key,
            atm_error::render(&error)
        ))
    })?;
    let mut envelope = serde_json::from_str::<MessageEnvelope>(&envelope_json).map_err(|_| {
        atm_error::atm_mailbox_read_failed("failed to decode duplicate message envelope")
    })?;
    envelope.read = read != 0;
    envelope.pending_ack_at = parse_optional_timestamp(pending_ack_at, "pending_ack_at")?;
    envelope.acknowledged_at = parse_optional_timestamp(acknowledged_at, "acknowledged_at")?;
    envelope.expires_at = parse_optional_timestamp(expires_at, "expires_at")?;
    Ok(Message {
        team,
        agent,
        message_key: requested.message_key.clone(),
        envelope,
    })
}

fn parse_optional_timestamp(
    value: Option<String>,
    field: &str,
) -> Result<Option<IsoTimestamp>, Error> {
    crate::store_support::parse_optional_stamp_with(value.as_deref(), |_| {
        atm_error::atm_mailbox_read_failed(format!("duplicate message {field} is invalid"))
    })
}

struct InitialStateTimestamps {
    pending_ack_at: Option<String>,
    acknowledged_at: Option<String>,
    expires_at: Option<String>,
    recorded_at: String,
}

fn insert_initial_message_state(
    connection: &Connection,
    target: &SharedDbTarget,
    record: &Message,
    timestamps: InitialStateTimestamps,
) -> Result<(), Error> {
    super::stmt_cache::upsert_message_state(
        connection,
        params![
            record.team.as_str(),
            record.agent.as_str(),
            record.message_key.as_ref(),
            i64::from(record.envelope.read),
            timestamps.pending_ack_at,
            timestamps.acknowledged_at,
            timestamps.expires_at,
            Option::<String>::None,
            timestamps.recorded_at,
        ],
    )
    .map_err(|error| {
        crate::shared_db::sqlite_error(target, "failed to upsert mail message state row", error)
    })?;
    Ok(())
}

fn validate_message_record(record: &Message, envelope_json_len: usize) -> Result<(), Error> {
    if envelope_json_len > MAX_ENVELOPE_JSON_BYTES {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "mail-store envelope JSON exceeded the writer lane limit of {MAX_ENVELOPE_JSON_BYTES} bytes"
        )));
    }

    let message_key = record.message_key.as_ref();
    if !message_key.starts_with("atm:") && !message_key.starts_with("ext:") {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "mail-store message_key must start with `atm:` or `ext:`; got `{message_key}`"
        )));
    }

    Ok(())
}

fn map_message_insert_error(target: &SharedDbTarget, error: rusqlite::Error) -> Error {
    if matches!(
        error,
        rusqlite::Error::SqliteFailure(ref failure, _)
            if failure.code == rusqlite::ErrorCode::ConstraintViolation
    ) {
        return atm_error::atm_message_validation_failed_default(
            "mail-store message violates a durable message-id or successor uniqueness invariant",
        )
        .with_source(error);
    }
    crate::shared_db::sqlite_error(target, "failed to upsert mail-store message", error)
}

fn rfc3339(value: IsoTimestamp) -> String {
    value.into_inner().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::MAX_ENVELOPE_JSON_BYTES;

    #[test]
    fn envelope_limit_matches_the_writer_lane_contract() {
        assert_eq!(MAX_ENVELOPE_JSON_BYTES, 1_048_576);
    }
}
