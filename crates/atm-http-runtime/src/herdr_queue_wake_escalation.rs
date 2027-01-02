//! Task and blocked-runtime escalation for the Herdr queue wake pump.

use std::sync::Arc;
use std::time::Duration;

use atm_core::boundary::{
    AsyncTaskLedgerReader, MemberKey, ReadDeadline, ReminderOutcome, TaskEventKind, TaskEventRow,
    TaskRow, TaskState,
};
use atm_core::types::IsoTimestamp;
use atm_core::types::TaskId;

use crate::herdr_escalation::{
    EpisodeObservation, EscalationKind, escalate_mail, escalation_summary,
};
use crate::herdr_queue_wake::{HerdrQueueWakePump, HerdrQueueWakeStats, herdr_request_deadline};
use crate::herdr_task_disposition::{EpisodeKind, escalation_due};

const TASK_READ_DEADLINE: Duration = Duration::from_secs(5);
const MAX_BLOCKED_MAIL_BODY_BYTES: usize = 4_096;

pub(crate) async fn escalate_stalled_task(
    pump: &HerdrQueueWakePump,
    reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
    task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    row: &TaskRow,
    now: IsoTimestamp,
    stats: &mut HerdrQueueWakeStats,
) {
    let events = match reminder_events(reader, row).await {
        Ok(events) => events,
        Err(error) => {
            tracing::warn!(
                subsystem = "herdr_queue_wake",
                action = "task_escalation_events",
                outcome = "failed",
                task_id = %row.task_id,
                error = %error,
                "Task escalation skipped because reminder events could not be read"
            );
            return;
        }
    };
    let Some(current) = current_stalled_task(reader, row).await else {
        return;
    };
    let body = task_escalation_body(&current, now, &events);
    let Ok(outcome) = escalate_mail(
        &pump.blocking_bridge,
        &pump.service_runtime,
        Some(task_store),
        row,
        None,
        &pump.daemon_home,
        &row.team,
        &escalation_summary(
            EscalationKind::TaskStalled,
            &MemberKey::new(row.team.clone(), row.assignee.clone()),
            Some(&row.task_id),
        ),
        &body,
        EscalationKind::TaskStalled,
        None,
    )
    .await
    else {
        return;
    };
    record_escalation_stats(stats, &outcome, false);
    let (audit_actor, message_id) = outcome.audit_delivery.unwrap_or_else(|| {
        (
            atm_core::types::AgentName::from_validated(atm_core::boundary::DAEMON_ACTOR_NAME),
            atm_core::schema::AtmMessageId::new(),
        )
    });
    record_stall_audit(pump, task_store, row, now, audit_actor, message_id, stats).await;
}

async fn current_stalled_task(
    reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
    row: &TaskRow,
) -> Option<TaskRow> {
    let deadline = ReadDeadline::new(TASK_READ_DEADLINE).ok()?;
    let current = match reader
        .load_task(row.team.clone(), row.task_id.clone(), deadline)
        .await
    {
        Ok(Some(current)) => current,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(subsystem = "herdr_queue_wake", action = "task_escalation_verify", outcome = "failed", task_id = %row.task_id, error = %error, "Task stall escalation held because its current state is unavailable");
            return None;
        }
    };
    (current.state == TaskState::Assigned
        && current.assignee == row.assignee
        && current.assignment_message_id == row.assignment_message_id
        && escalation_due(&current))
    .then_some(current)
}

async fn reminder_events(
    reader: &(dyn AsyncTaskLedgerReader + Send + Sync),
    row: &TaskRow,
) -> Result<Vec<TaskEventRow>, Box<dyn std::error::Error + Send + Sync>> {
    let deadline = ReadDeadline::new(TASK_READ_DEADLINE)?;
    Ok(reader
        .list_task_events(
            row.team.clone(),
            row.task_id.clone(),
            Some(row.assignee.clone()),
            deadline,
        )
        .await?)
}

fn task_escalation_body(row: &TaskRow, now: IsoTimestamp, events: &[TaskEventRow]) -> String {
    let first = events
        .iter()
        .find(|event| event.event == TaskEventKind::Reminded)
        .map(|event| event.at)
        .unwrap_or(row.assigned_at);
    let outcome = events
        .iter()
        .rev()
        .find(|event| event.event == TaskEventKind::Reminded)
        .and_then(|event| event.outcome)
        .map(ReminderOutcome::as_str)
        .unwrap_or("unknown");
    format!(
        "task {} assigned to {} by {} has been reminded {} times\n(first {}, last {}, last outcome {}).\nRun: atm task events {}",
        row.task_id,
        row.assignee,
        row.assigner,
        row.reminder_count,
        first,
        row.last_reminded_at.unwrap_or(now),
        outcome,
        row.task_id,
    )
}

async fn record_stall_audit(
    pump: &HerdrQueueWakePump,
    task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    row: &TaskRow,
    now: IsoTimestamp,
    lead: atm_core::types::AgentName,
    message_id: atm_core::schema::AtmMessageId,
    stats: &mut HerdrQueueWakeStats,
) {
    let store = Arc::clone(task_store);
    let member = MemberKey::new(row.team.clone(), row.assignee.clone());
    let task_id = row.task_id.clone();
    match pump
        .blocking_bridge
        .run(herdr_request_deadline(), move || {
            store.record_lead_notified(&member, &task_id, now, &lead, &message_id)
        })
        .await
    {
        Ok(event) => {
            crate::task_telemetry::project_task_events(
                &pump.task_telemetry,
                std::slice::from_ref(&event),
            );
            stats.lead_notifications += 1;
        }
        Err(error) => tracing::warn!(
            subsystem = "herdr_queue_wake",
            action = "task_lead_notification_record",
            outcome = "failed",
            task_id = %row.task_id,
            error = %atm_error::render(&error),
            "Task lead notification audit write failed"
        ),
    }
}

fn record_escalation_stats(
    stats: &mut HerdrQueueWakeStats,
    outcome: &crate::herdr_escalation::EscalationOutcome,
    episode: bool,
) {
    if episode {
        stats.blocked_escalations += usize::from(outcome.reached_anyone());
    }
    stats.escalation_writes_failed = stats
        .escalation_writes_failed
        .saturating_add(outcome.recipients_failed as usize);
}

pub(crate) async fn escalate_episode(
    pump: &HerdrQueueWakePump,
    task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    member: &MemberKey,
    task_id: &TaskId,
    kind: EpisodeKind,
    since: IsoTimestamp,
    stats: &mut HerdrQueueWakeStats,
) {
    // The accepted poll observation may be stale by the time this path gets
    // to its write boundary. Re-read the canonical runtime record and require
    // both the episode kind and epoch to match before emitting mail.
    if !episode_is_current(pump, member, kind, since) {
        return;
    }
    // The task snapshot that admitted this escalation can close while target
    // lookup and mailbox suppression await. Re-read this exact task identity
    // at the mail boundary so a stale open row cannot emit an escalation.
    let Ok(Some(task)) = task_store.load_task(member.team(), task_id) else {
        return;
    };
    if !task.state.is_open() || task.assignee != *member.agent() {
        return;
    }
    if !record_blocked(
        pump,
        task_store,
        member,
        &task,
        since,
        (
            kind.into(),
            episode_body(member, kind, since),
            Some(kind.runtime_state()),
        ),
        stats,
    )
    .await
    {
        pump.escalation_state.hold_targets_unavailable(member);
    }
}

fn episode_is_current(
    pump: &HerdrQueueWakePump,
    member: &MemberKey,
    kind: EpisodeKind,
    since: IsoTimestamp,
) -> bool {
    pump.service_runtime
        .roster_ephemeral_state(member.team(), member.agent())
        .is_some_and(|record| {
            let (state, changed_at) =
                crate::herdr_queue_wake::task_pass::member_escalation_activity(
                    &pump.service_runtime,
                    member,
                    &record.runtime,
                );
            pump.escalation_state.observe(
                member,
                state,
                changed_at,
                EpisodeObservation::Verify { kind, since },
            )
        })
}

pub(crate) async fn escalate_refusals(
    pump: &HerdrQueueWakePump,
    task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    member: &MemberKey,
    source_task: &TaskRow,
    since: IsoTimestamp,
    stats: &mut HerdrQueueWakeStats,
) {
    let body = format!(
        "member {} has refused three consecutive task handoffs since {}\nRun: atm list --task-events --member {}",
        member.agent(),
        since,
        member.agent(),
    );
    record_blocked(
        pump,
        task_store,
        member,
        source_task,
        since,
        (EscalationKind::RefusalsEscalated, body, None),
        stats,
    )
    .await;
}

async fn record_blocked(
    pump: &HerdrQueueWakePump,
    task_store: &Arc<dyn atm_core::boundary::TaskStore + Send + Sync>,
    member: &MemberKey,
    task: &TaskRow,
    since: IsoTimestamp,
    escalation: (
        EscalationKind,
        String,
        Option<atm_core::protocol::RuntimeMemberState>,
    ),
    stats: &mut HerdrQueueWakeStats,
) -> bool {
    let (kind, body, state) = escalation;
    let Ok(outcome) = escalate_mail(
        &pump.blocking_bridge,
        &pump.service_runtime,
        Some(task_store),
        task,
        state.map(|state| (state, since)),
        &pump.daemon_home,
        member.team(),
        &escalation_summary(kind, member, None),
        &body,
        kind,
        Some(since),
    )
    .await
    else {
        return false;
    };
    record_escalation_stats(stats, &outcome, true);
    true
}

fn episode_body(member: &MemberKey, kind: EpisodeKind, since: IsoTimestamp) -> String {
    truncate_body(format!(
        "{} member {} has been in this state since {}\nRun: atm members --team {}",
        kind.as_str(),
        member.agent(),
        since,
        member.team(),
    ))
}

fn truncate_body(mut body: String) -> String {
    if body.len() > MAX_BLOCKED_MAIL_BODY_BYTES {
        let mut end = MAX_BLOCKED_MAIL_BODY_BYTES;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
        body.push('…');
    }
    body
}
