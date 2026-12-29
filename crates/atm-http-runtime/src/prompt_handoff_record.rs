use sc_error::Error;
use std::sync::Arc;

use atm_core::api::RequestDeadline;
use atm_core::boundary::{
    BuiltInPostSendDispatch, PromptHandoff, PromptTrigger, TaskStore,
    built_in_nudge_template_kind_from_post_send_event,
};

use atm_core::types::IsoTimestamp;

use crate::BoundedBlockingBridge;
use crate::router_support::PromptHandoffFailureReason as FailureReason;

pub(crate) async fn record_prompt_handoff(
    bridge: &BoundedBlockingBridge,
    deadline: RequestDeadline,
    store: Result<Arc<dyn TaskStore + Send + Sync>, Error>,
    dispatch: &BuiltInPostSendDispatch,
    trigger: PromptTrigger,
    at: IsoTimestamp,
    telemetry: &atm_runtime::TaskTelemetryRuntime,
) {
    let Some(transition) = dispatch.event.task_transition else {
        return;
    };
    let kind = built_in_nudge_template_kind_from_post_send_event(&dispatch.event, dispatch.kind);
    let store = match store {
        Ok(store) => store,
        Err(error) => {
            log_failure(dispatch, kind, trigger, FailureReason::Storage, &error);
            return;
        }
    };
    let Some(task_id) = dispatch.event.task_id.clone() else {
        let error = atm_error::atm_mailbox_write_failed("task-linked prompt has no task id");
        log_failure(dispatch, kind, trigger, FailureReason::Storage, &error);
        return;
    };
    if deadline.expired() {
        let error = atm_error::from_code_with_defaults(
            atm_error::ATM_INTERNAL_ERROR,
            "prompt-handoff recording deadline expired before bridge admission",
        );
        log_failure(dispatch, kind, trigger, FailureReason::Timeout, &error);
        return;
    }
    let handoff = PromptHandoff {
        team: dispatch.event.recipient_team.clone(),
        agent: dispatch.event.recipient.clone(),
        message_key: dispatch.event.message_id.into(),
        kind,
        task_id,
        attempt: match transition {
            atm_core::boundary::TaskTransition::Reminder { attempt } => attempt,
            _ => 0,
        },
        trigger,
        at,
    };
    match bridge
        .run(deadline, move || store.record_prompt_handoff(&handoff))
        .await
    {
        Ok(write) => crate::task_telemetry::project_handoff(telemetry, &write),
        Err(error) => {
            let reason = failure_reason(&error);
            log_failure(dispatch, kind, trigger, reason, &error);
        }
    }
}

pub(crate) fn failure_reason(error: &Error) -> FailureReason {
    match error.code() {
        code if code == atm_error::ATM_BLOCKING_BRIDGE_DEADLINE_BEFORE_START => {
            FailureReason::Saturated
        }
        code if code == atm_error::ATM_BLOCKING_BRIDGE_DEADLINE_AFTER_START => {
            FailureReason::Timeout
        }
        _ => FailureReason::Storage,
    }
}

pub(crate) fn log_failure(
    dispatch: &BuiltInPostSendDispatch,
    kind: atm_core::boundary::BuiltInNudgeTemplateKind,
    trigger: PromptTrigger,
    reason: FailureReason,
    error: &Error,
) {
    tracing::error!(
        subsystem = "prompt_handoff",
        action = "prompt_handoff_record_failed",
        outcome = "failed",
        reason = reason.as_str(),
        message_id = %dispatch.event.message_id,
        kind = %kind,
        trigger = trigger.as_str(),
        error_code = error.code().wire(),
        error = %atm_error::render(error),
        "Task-linked prompt was emitted but its audit record failed"
    );
}
