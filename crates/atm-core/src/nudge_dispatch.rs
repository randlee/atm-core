//! Rebuilds a receiver-hook dispatch from durable message-store state.
//!
//! [`PreparedWrite::build_received_hook_dispatches`](crate::send::PreparedWrite::build_received_hook_dispatches)
//! is the write-time planner: it deliberately never reloads the just-persisted
//! record. This module is the one, explicitly separate, reload path used to
//! replay a durable at-most-once queue claim (`atm queue`, AQ2/AQ3) into the
//! same public [`BuiltInPostSendDispatch`] shape a write-time dispatch would
//! have produced. Living outside `send` keeps that invariant checkable by
//! construction: the write-time planner module never imports the message
//! store reload helper this module wraps.

use crate::boundary::{
    BuiltInPostSendDispatch, MemberKey, Message, MessageKey, NudgeKind, PostSendHookEvent,
    TaskTransition,
};
use crate::delivery_policy::DeliveryPolicyCoordinator;
use crate::schema::{AtmMessageId, authenticated_source_host};
use crate::send::NudgeMode;
use crate::send::hook::{build_built_in_dispatch, build_built_in_dispatch_with_open_tasks};
use crate::service_runtime::LocalServiceRuntime;
use crate::types::TaskId;
use atm_storage::TaskRow;
use sc_error::Error;

/// Returns whether this was admitted by the daemon escalation path, whose
/// successful queue handoff is terminal even while the recipient keeps it
/// unread. Sender and summary text are intentionally not provenance.
#[must_use]
pub fn is_terminal_escalation_message(message: &Message) -> bool {
    crate::schema::has_daemon_escalation_provenance(&message.envelope)
}

const fn task_pass_transition(reminder_count: u32) -> TaskTransition {
    if reminder_count == 0 {
        TaskTransition::Ready
    } else {
        TaskTransition::Reminder {
            attempt: reminder_count,
        }
    }
}

/// Re-arms the exact durable queue marker after a successful handoff.
///
/// Marker cleanup is deliberately best-effort: the handoff has already
/// succeeded, so cleanup must never turn that success into a failed delivery.
/// A failed clear is logged and retried once. `record_failure` is invoked for
/// each failed attempt so the composition layer can project the failure into
/// its runtime-health counters without making core depend on that layer.
pub fn rearm_queue_marker_after_handoff(
    service_runtime: &LocalServiceRuntime,
    member: &MemberKey,
    message_id: &AtmMessageId,
    next_due: atm_storage::types::IsoTimestamp,
    mut record_failure: impl FnMut(),
) {
    let store = match service_runtime.pending_nudge_store() {
        Ok(store) => store,
        Err(error) => {
            record_failure();
            tracing::warn!(
                subsystem = "atm_core.queue",
                action = "handoff_marker_clear",
                outcome = "failed",
                error = %atm_error::render(&error),
                msg_id = %message_id,
                "queue delivery succeeded but pending marker store was unavailable"
            );
            return;
        }
    };
    if let Err(error) = store.rearm_pending_after_handoff(member, message_id, next_due) {
        record_failure();
        tracing::warn!(
            subsystem = "atm_core.queue",
            action = "handoff_marker_clear",
            outcome = "failed",
            error = %atm_error::render(&error),
            msg_id = %message_id,
            "queue delivery succeeded but pending marker clear failed; retrying"
        );
        if let Err(retry_error) = store.rearm_pending_after_handoff(member, message_id, next_due) {
            record_failure();
            tracing::warn!(
                subsystem = "atm_core.queue",
                action = "handoff_marker_clear",
                outcome = "failed",
                retry_error = %atm_error::render(&retry_error),
                msg_id = %message_id,
                "pending marker clear retry failed after successful queue delivery"
            );
        }
    }
}

/// Reserves the exact claimed queue item before a one-shot handoff.
///
/// The durable transition happens before external acceptance, so a storage
/// failure prevents the notification from being sent. The claim identity
/// prevents a stale reservation from changing a later attempt. If the external
/// handoff is explicitly rejected, call
/// [`restore_queue_marker_after_failed_terminal_handoff`].
pub fn reserve_queue_marker_for_terminal_handoff(
    service_runtime: &LocalServiceRuntime,
    member: &MemberKey,
    claim: &atm_storage::NudgeClaim,
) -> Result<(), Error> {
    let reserved = service_runtime
        .pending_nudge_store()?
        .complete_pending_before_terminal_handoff(member, claim)?;
    if reserved {
        Ok(())
    } else {
        Err(atm_error::from_code_with_defaults(
            atm_error::ATM_INTERNAL_ERROR,
            "terminal queue claim no longer owns its pending marker",
        ))
    }
}

/// Restores a reserved terminal marker only when the external handoff rejects
/// the prompt, allowing a later controlled retry without reopening a
/// successfully accepted terminal notification.
pub fn restore_queue_marker_after_failed_terminal_handoff(
    service_runtime: &LocalServiceRuntime,
    member: &MemberKey,
    claim: &atm_storage::NudgeClaim,
) -> Result<(), Error> {
    let restored = service_runtime
        .pending_nudge_store()?
        .restore_pending_after_failed_terminal_handoff(member, claim)?;
    if restored {
        Ok(())
    } else {
        Err(atm_error::from_code_with_defaults(
            atm_error::ATM_INTERNAL_ERROR,
            "terminal queue claim could not restore its pending marker",
        ))
    }
}

/// Loads one queued message for receiver-hook dispatch reconstruction.
///
/// Composition owns this durable read and must place it on the reader path
/// before passing the returned message to [`rebuild_received_hook_dispatch`].
pub fn load_received_hook_dispatch_message(
    runtime: &LocalServiceRuntime,
    member: &MemberKey,
    message_id: AtmMessageId,
) -> Result<Option<Message>, Error> {
    let key = MessageKey::from(message_id);
    Ok(runtime
        .message_store
        .load_message(&key)?
        .filter(|message| &message.team == member.team() && &message.agent == member.agent()))
}

/// Rebuilds the receiver-hook dispatch for one already-loaded message.
///
/// `kind` selects the rebuilt dispatch's [`NudgeKind`] (a queue claim always
/// rebuilds `Queue`; a diagnostic replay may request `Steer`). Returns
/// `Ok(None)` when the loaded message resolves to no first-party delivery
/// capability for the recipient — the same condition under which the
/// write-time planner omits a dispatch.
///
/// # Errors
///
/// Returns [`Error`] if the recipient is no longer present in the roster.
pub fn rebuild_received_hook_dispatch(
    runtime: &LocalServiceRuntime,
    member: &MemberKey,
    message_id: AtmMessageId,
    kind: NudgeKind,
    message: &Message,
) -> Result<Option<BuiltInPostSendDispatch>, Error> {
    if &message.team != member.team() || &message.agent != member.agent() {
        return Ok(None);
    }
    let delivery_snapshot = DeliveryPolicyCoordinator::new().resolve_recipient_snapshot(
        runtime,
        member.team(),
        member.agent(),
    )?;
    // Mapping mirrors `send::hook::post_send_event_from_message`
    // (write-time), adapted to the persisted `Message` shape returned by a
    // reload instead of the in-memory `LogicalMessage` retained across a
    // single write.
    let event = PostSendHookEvent {
        sender: message.envelope.from.clone(),
        sender_chat_id: message.envelope.source_chat_id.clone(),
        sender_team: message
            .envelope
            .source_team
            .clone()
            .unwrap_or_else(|| member.team().clone()),
        sender_host: crate::schema::authenticated_source_host(&message.envelope)?,
        recipient: member.agent().clone(),
        recipient_team: member.team().clone(),
        message_id,
        description: message
            .envelope
            .summary
            .clone()
            .filter(|summary| !summary.trim().is_empty())
            .unwrap_or_else(|| message.envelope.text.clone()),
        requires_ack: message.envelope.requires_ack,
        is_ack: message.envelope.acknowledges_message_id.is_some(),
        task_id: message.envelope.task_id.clone(),
        task_transition: None,
        recipient_pane_id: delivery_snapshot.recipient_pane_id.clone(),
    };

    let nudge_mode = match kind {
        NudgeKind::Steer => NudgeMode::Immediate,
        NudgeKind::Queue => NudgeMode::Deferred,
    };

    build_built_in_dispatch(
        runtime,
        &delivery_snapshot,
        &event,
        message.envelope.destination_chat_id.is_some(),
        nudge_mode,
    )
}

/// Builds a deferred Task reminder for a member's `head` row, listing every
/// open task of the member in `open_tasks` (queue order) in one nudge.
///
/// A missing assignment record only removes the optional source-host
/// attribution; the durable head row remains sufficient to render the body.
pub fn build_task_reminder_dispatch(
    runtime: &LocalServiceRuntime,
    member: &MemberKey,
    head: &TaskRow,
    open_tasks: &[TaskId],
) -> Result<Option<BuiltInPostSendDispatch>, Error> {
    let delivery_snapshot = DeliveryPolicyCoordinator::new().resolve_recipient_snapshot(
        runtime,
        member.team(),
        member.agent(),
    )?;
    let assignment = runtime
        .message_store
        .load_message(&MessageKey::from(head.assignment_message_id))?;
    let sender_host = assignment
        .as_ref()
        .map(|message| authenticated_source_host(&message.envelope))
        .transpose()?
        .flatten();
    let event = PostSendHookEvent {
        sender: head.assigner.clone(),
        sender_chat_id: None,
        sender_team: head.team.clone(),
        sender_host,
        recipient: head.assignee.clone(),
        recipient_team: head.team.clone(),
        message_id: head.assignment_message_id,
        description: head.description.clone(),
        requires_ack: false,
        is_ack: false,
        task_id: Some(head.task_id.clone()),
        task_transition: Some(task_pass_transition(head.reminder_count)),
        recipient_pane_id: delivery_snapshot.recipient_pane_id.clone(),
    };
    build_built_in_dispatch_with_open_tasks(
        runtime,
        &delivery_snapshot,
        &event,
        assignment.is_some_and(|message| message.envelope.destination_chat_id.is_some()),
        NudgeMode::Deferred,
        open_tasks,
    )
}
