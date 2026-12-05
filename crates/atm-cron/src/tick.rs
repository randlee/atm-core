use atm_core::{
    boundary::{
        CronGeneration, CronRunPermitIssuer, CronSchedule, CronScheduleId, HookName, StopCondition,
        sealed,
    },
    error_codes::AtmErrorCode,
};
use chrono::{DateTime, Utc};

use crate::AtmCron;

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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CronRunOutcome {
    Ok,
    Refused(String),
    Actions(usize),
    SkippedInFlight,
    Exit(String),
    Timeout,
    Malformed,
    ActionErr(AtmErrorCode),
    TransitionFailed(AtmErrorCode),
    Stopped(String),
    StopCheckFailed(AtmErrorCode),
}

impl CronRunOutcome {
    pub(crate) fn as_str(&self) -> String {
        match self {
            Self::Ok => "ok".into(),
            Self::Refused(message) => format!("refused: {message}"),
            Self::Actions(count) => format!("actions: {count}"),
            Self::SkippedInFlight => "skipped_in_flight".into(),
            Self::Exit(message) if !message.is_empty() => format!("exit: {message}"),
            Self::Exit(_) => "exit".into(),
            Self::Timeout => "timeout".into(),
            Self::Malformed => "malformed".into(),
            Self::ActionErr(code) => format!("action_err: {code}"),
            Self::TransitionFailed(code) => format!("transition_failed: {code}"),
            Self::Stopped(reason) => atm_core::boundary::stopped_outcome(reason),
            Self::StopCheckFailed(code) => format!("stop_check_failed: {code}"),
        }
    }
}

pub(crate) fn stop_due(stop: &StopCondition, now: DateTime<Utc>) -> bool {
    matches!(stop, StopCondition::Until { at } if now >= at.into_inner())
}

pub(crate) fn log(
    schedule: &CronSchedule,
    action: &str,
    outcome: &CronRunOutcome,
    elapsed_ms: i64,
) {
    let text = outcome.as_str();
    let class = text.split(':').next().unwrap_or(&text);
    let reason = if let CronRunOutcome::Stopped(reason) = outcome {
        reason.as_str()
    } else {
        ""
    };
    tracing::info!(subsystem = "atm_cron", action, outcome = class, team = %schedule.team,
        phase = %schedule.phase, hook = if action == "stop_check" { HookName::CRON_STOP } else { HookName::CRON_TICK },
        schedule = %schedule.id, elapsed_ms = elapsed_ms.max(0), reason, "cron {action}: {text}");
}

pub(crate) async fn record(
    cron: &AtmCron,
    schedule: &CronSchedule,
    transition: atm_core::boundary::CronRunTransition,
) {
    let engine = cron
        .typed_engine
        .as_ref()
        .expect("cron worker requires typed engine");
    let _ = engine.record(cron, schedule, transition).await;
}

pub(crate) async fn run_one(cron: &AtmCron, schedule: &CronSchedule) -> CronRunOutcome {
    cron.typed_engine
        .as_ref()
        .expect("cron worker requires typed engine")
        .run_one(cron, schedule)
        .await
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
