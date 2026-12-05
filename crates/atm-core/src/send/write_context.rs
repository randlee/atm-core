//! Shared durable-write context and outcome planning.

use std::path::PathBuf;

use crate::delivery_plan::{
    DeliveryPlan, delivery_plan_disposition, logical_messages_from_persistence,
};
use crate::delivery_policy::{
    DeliveryEventFamily, DeliveryPolicyCoordinator, DeliveryRecipientSnapshot,
};
use crate::error::AtmError;
use crate::schema::AtmMessageId;
use crate::service_runtime::RetainedServiceRuntime;
use crate::service_runtime_store::RetainedMailboxRuntime;
use crate::types::{AgentName, CommandAction, TaskId};

use super::{
    DeliveryPersistenceResult, ResolvedRecipient, SendCommandOutcome, SendOutcome, SendRequest,
    WarningEntry, resolve_recipient, validate_non_self_recipient,
};

#[expect(
    clippy::too_many_arguments,
    reason = "Y.6 closeout keeps the explicit send outcome fields aligned with the command contract."
)]
pub(super) fn build_send_outcome(
    request: &SendRequest,
    context: &SendExecutionContext,
    body: &str,
    summary: &str,
    message_id: AtmMessageId,
    requires_ack: bool,
    task_id: Option<TaskId>,
    command_outcome: SendCommandOutcome,
    persistence: &DeliveryPersistenceResult,
) -> SendOutcome {
    let mut outcome = SendOutcome {
        action: CommandAction::Send,
        team: context.recipient.team.clone(),
        agent: context.recipient.agent.clone(),
        sender: context.canonical_sender.clone(),
        outcome: command_outcome,
        message_id,
        requires_ack,
        task_id,
        task_complete: request.task_complete.clone(),
        already_closed: persistence.already_closed,
        summary: Some(summary.to_string()),
        message: request.dry_run.then_some(body.to_string()),
        warnings: context.warnings.clone(),
        dry_run: request.dry_run,
    };
    outcome
        .warnings
        .extend(persistence.warnings.iter().cloned());
    outcome
}

pub(super) fn build_send_delivery_plan(
    context: &SendExecutionContext,
    requires_ack: bool,
    is_ack: bool,
    persistence: &DeliveryPersistenceResult,
) -> Result<DeliveryPlan, AtmError> {
    Ok(DeliveryPlan::new(
        crate::delivery_plan::DeliveryPlanKind::Send,
        delivery_plan_disposition(persistence.disposition),
        crate::delivery_plan::delivery_target_for_snapshot(
            &context.inbox_path,
            &context.delivery_snapshot,
        ),
        context.recipient.clone(),
        logical_messages_from_persistence(persistence, requires_ack, is_ack)
            .map_err(|error| AtmError::mailbox_write(error.to_string()))?,
        persistence.warnings.clone(),
    ))
}

pub(crate) struct SendExecutionContext {
    pub(crate) recipient: ResolvedRecipient,
    pub(crate) canonical_sender: AgentName,
    pub(crate) canonical_sender_team: crate::types::TeamName,
    pub(crate) canonical_sender_chat_id: Option<crate::types::ChatId>,
    pub(crate) inbox_path: PathBuf,
    pub(crate) delivery_snapshot: DeliveryRecipientSnapshot,
    pub(crate) delivery_family: DeliveryEventFamily,
    pub(crate) warnings: Vec<WarningEntry>,
}

pub(crate) fn prepare_send_context<
    R: RetainedServiceRuntime + RetainedMailboxRuntime + crate::boundary::sealed::Sealed,
>(
    runtime: &R,
    request: &mut SendRequest,
) -> Result<SendExecutionContext, AtmError> {
    prepare_send_context_with_tool_capability(runtime, request, None, false)
}

pub(crate) fn prepare_send_context_with_tool_capability<
    R: RetainedServiceRuntime + RetainedMailboxRuntime + crate::boundary::sealed::Sealed,
>(
    runtime: &R,
    request: &mut SendRequest,
    tool_capability: Option<&crate::boundary::ToolSenderCapability>,
    cron_sender: bool,
) -> Result<SendExecutionContext, AtmError> {
    // This is the durable-admission half of the pipeline. A daemon must not
    // inspect caller workspace or hook configuration before a durable reply.
    let warnings = Vec::new();
    if let Some((team, member)) = runtime.resolve_roster_member_at_ingress(
        &request.caller_team,
        &request.caller_identity,
        true,
    ) {
        if member != request.caller_identity {
            request.activity_observation = None;
        }
        request.caller_team = team;
        request.caller_identity = member;
    }
    let (canonical_sender, canonical_sender_team, canonical_sender_chat_id) =
        canonical_sender_identity(request, tool_capability, cron_sender)?;
    let target = request.to.as_ref().ok_or_else(|| {
        AtmError::validation("write request destination must be resolved before persistence")
    })?;
    let provenance = crate::provenance::validate_write_provenance(
        crate::provenance::WriteIngress::Canonical,
        crate::provenance::WriteProvenance {
            target_host: target.host(),
            authenticated_source_host: request.authenticated_source_host.as_ref(),
            origin_message_id: request.origin_message_id.is_some(),
            origin_timestamp: request.origin_timestamp.is_some(),
        },
    )?;
    let mut recipient = resolve_recipient(target, &request.caller_team, None)?;
    if let Some((team, member)) = runtime.resolve_roster_member_at_ingress(
        &recipient.team,
        &recipient.agent,
        target.team().is_none(),
    ) {
        recipient.team = team;
        recipient.agent = member;
    }
    validate_non_self_recipient(
        &canonical_sender,
        if cron_sender {
            &canonical_sender_team
        } else {
            &request.caller_team
        },
        &recipient,
        target,
        provenance,
        super::is_task_write(request),
    )?;
    let inbox_path = runtime.inbox_path(&request.home_dir, &recipient.team, &recipient.agent)?;
    let delivery_policy = DeliveryPolicyCoordinator::new();
    let delivery_snapshot =
        delivery_policy.resolve_write_recipient_snapshot(runtime, &recipient, provenance)?;
    let delivery_family = DeliveryPolicyCoordinator::resolve_send_family(
        request.parent_message_id,
        request.thread_mode,
    );
    Ok(SendExecutionContext {
        recipient,
        canonical_sender,
        canonical_sender_team,
        canonical_sender_chat_id,
        inbox_path,
        delivery_snapshot,
        delivery_family,
        warnings,
    })
}

fn canonical_sender_identity(
    request: &SendRequest,
    tool_capability: Option<&crate::boundary::ToolSenderCapability>,
    cron_sender: bool,
) -> Result<
    (
        AgentName,
        crate::types::TeamName,
        Option<crate::types::ChatId>,
    ),
    AtmError,
> {
    if cron_sender {
        return Ok((
            AgentName::from_validated("cron"),
            crate::types::TeamName::from_validated("tool"),
            None,
        ));
    }
    if let Some(capability) = tool_capability {
        let address = capability.sender_address();
        if address.team() != Some(&crate::types::TeamName::from_validated("tool"))
            || address.host().is_some()
            || address.chat_id().is_some()
        {
            return Err(AtmError::validation(
                "verified tool admission contains an invalid virtual sender address",
            ));
        }
        return Ok((
            address.agent().clone(),
            address.team().expect("validated tool team").clone(),
            address.chat_id().cloned(),
        ));
    }
    if request.tool_runtime_proof.is_some() || request.tool_sender_attestation.is_some() {
        return Err(AtmError::validation_with_recovery(
            "tool sender proof was not admitted by the daemon",
            "submit the signed proof through the configured local or authenticated-peer admission route",
        ));
    }
    // Signed tool-sender admission is suspended (ADR-066 D4 is in force): an
    // ordinary roster caller in team `tool` sends like any other caller. Only
    // the daemon-owned `cron` principal name stays unavailable to them.
    if request.caller_team == crate::types::TeamName::from_validated("tool")
        && request.caller_identity.as_str() == "cron"
    {
        return Err(AtmError::validation_with_recovery(
            "cron@tool is the daemon-owned scheduler principal",
            "use a different ordinary sender identity",
        ));
    }
    Ok((
        request.caller_identity.clone(),
        request.caller_team.clone(),
        request.caller_chat_id.clone(),
    ))
}
