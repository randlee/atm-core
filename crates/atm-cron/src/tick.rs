use atm_core::{
    boundary::{
        CronFailureKind, CronGeneration, CronRunPermitIssuer, CronRunTransition, CronSchedule,
        CronScheduleId, CronSuccess, HookName, StopCondition, sealed,
    },
    error_codes::AtmErrorCode,
};
use chrono::{DateTime, Utc};

/// Private scheduler-owned source for the opaque generation fence.
pub(crate) struct SchedulePermitIssuer {
    schedule_id: CronScheduleId,
    generation: CronGeneration,
}

impl sealed::Sealed for SchedulePermitIssuer {}

impl CronRunPermitIssuer for SchedulePermitIssuer {
    fn schedule_id(&self) -> CronScheduleId {
        self.schedule_id
    }

    fn generation(&self) -> CronGeneration {
        self.generation
    }
}

impl SchedulePermitIssuer {
    pub(crate) fn for_schedule(schedule: &CronSchedule) -> Self {
        Self {
            schedule_id: schedule.id,
            generation: schedule.generation,
        }
    }
}

pub(crate) fn stop_due(stop: &StopCondition, now: DateTime<Utc>) -> bool {
    matches!(stop, StopCondition::Until { at } if now >= at.into_inner())
}

pub(crate) fn log(
    schedule: &CronSchedule,
    action: &str,
    transition: &CronRunTransition,
    elapsed_ms: i64,
) {
    let text = transition_text(transition);
    let class = text.split(':').next().unwrap_or(&text);
    let reason = if let CronRunTransition::Stopped { reason } = transition {
        reason.as_str()
    } else {
        ""
    };
    tracing::info!(subsystem = "atm_cron", action, outcome = class, team = %schedule.team,
        phase = %schedule.phase, hook = if action == "stop_check" { HookName::CRON_STOP } else { HookName::CRON_TICK },
        schedule = %schedule.id, elapsed_ms = elapsed_ms.max(0), reason, "cron {action}: {text}");
}

fn transition_text(transition: &CronRunTransition) -> String {
    match transition {
        CronRunTransition::Success {
            outcome: CronSuccess::Ok,
        }
        | CronRunTransition::StopCheckContinues => "ok".into(),
        CronRunTransition::Success {
            outcome: CronSuccess::Actions { count },
        } => format!("actions: {count}"),
        CronRunTransition::SkippedInFlight => "skipped_in_flight".into(),
        CronRunTransition::Stopped { reason } => format!("stopped: {}", reason.as_str()),
        CronRunTransition::Failure(failure) => match failure.kind {
            CronFailureKind::Timeout => "timeout".into(),
            CronFailureKind::MalformedReply => "malformed".into(),
            CronFailureKind::TransitionCommitFailed => format!(
                "transition_failed: {}",
                failure.code.unwrap_or(AtmErrorCode::InternalError)
            ),
            CronFailureKind::ActionFailed => format!(
                "action_err: {}",
                failure.code.unwrap_or(AtmErrorCode::InternalError)
            ),
            CronFailureKind::StopCheckFailed => format!(
                "stop_check_failed: {}",
                failure.code.unwrap_or(AtmErrorCode::InternalError)
            ),
            CronFailureKind::Refused => format!("refused: {}", failure.detail.as_str()),
            CronFailureKind::RunnerExit if !failure.detail.as_str().is_empty() => {
                format!("exit: {}", failure.detail.as_str())
            }
            CronFailureKind::RunnerExit => "exit".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atm_core::types::IsoTimestamp;

    #[test]
    fn stop_due_is_the_one_until_rule() {
        let at: IsoTimestamp = "2026-10-19T00:00:00Z".parse().unwrap();
        let stop = StopCondition::Until { at };
        assert!(!stop_due(
            &stop,
            at.into_inner() - chrono::Duration::seconds(1)
        ));
        assert!(stop_due(&stop, at.into_inner()));
        assert!(!stop_due(&StopCondition::Hook, at.into_inner()));
    }
}
