//! Typed cron execution composition.
//!
//! It persists each typed transition before attempting lifecycle nudges and
//! canonical module-mail delivery.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "test-utils")]
use std::{collections::BTreeMap, sync::Mutex};

use atm_core::{
    api::RequestDeadline,
    boundary::{
        CronCommitResult, CronDeliveryIntent, CronDeliveryKey, CronDiagnosticDetail, CronFailure,
        CronFailureKind, CronHookRunner, CronLifecycleNudger, CronModuleMailDelivery,
        CronNoticeKey, CronRunPermit, CronRunTransition, CronSchedule, CronScheduleId, CronSuccess,
        CronTransitionStore, CronTransitionWrite, DeliveryReceipt, DispatchSpec, HookName,
        HookTarget, PendingCronDelivery, StopCondition,
    },
    hook::{CronStopReply, CronTickReply, HookAction, HookCaller, HookRequest},
};

use crate::{
    AtmCron,
    tick::{self, SchedulePermitIssuer},
};

/// Ports needed by the typed cron engine.
///
/// Action-bearing replies use the canonical `CronRunPermit` admission port.
pub struct CronEngineDeps {
    pub runner: Arc<dyn CronHookRunner>,
    pub transitions: Arc<dyn CronTransitionStore>,
    pub lifecycle_delivery: Arc<dyn CronLifecycleNudger>,
    pub module_mail_delivery: Arc<dyn CronModuleMailDelivery>,
}

pub(crate) struct CronEngine {
    deps: CronEngineDeps,
    #[cfg(feature = "test-utils")]
    runner_failures: Mutex<BTreeMap<CronScheduleId, sc_error::Error>>,
}

struct Execution {
    transition: CronRunTransition,
    outputs: Vec<atm_core::boundary::CronModuleOutput>,
    stderr_tail: String,
}

static FALLBACK_NOTICE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

impl CronEngine {
    pub(crate) fn new(deps: CronEngineDeps) -> Self {
        Self {
            deps,
            #[cfg(feature = "test-utils")]
            runner_failures: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns the original runner error observed while executing this schedule.
    /// This is test support only; durable diagnostics are carried by the typed
    /// cron transition itself.
    #[cfg(feature = "test-utils")]
    pub(crate) fn runner_failure(&self, schedule: &CronSchedule) -> Option<sc_error::Error> {
        self.runner_failures
            .lock()
            .expect("cron runner failure observer lock poisoned")
            .get(&schedule.id)
            .cloned()
    }

    #[cfg(feature = "test-utils")]
    fn observe_runner_failure(&self, schedule: &CronSchedule, error: &sc_error::Error) {
        self.runner_failures
            .lock()
            .expect("cron runner failure observer lock poisoned")
            .insert(schedule.id, error.clone());
    }

    async fn commit(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        transition: CronRunTransition,
        outputs: Vec<atm_core::boundary::CronModuleOutput>,
    ) -> Result<bool, sc_error::Error> {
        let mut intents = self.pending_intents(schedule).await?;
        let write = CronTransitionWrite {
            id: schedule.id,
            generation: schedule.generation,
            at: cron.deps.clock.now().into(),
            transition,
            outputs,
        };
        let transitions = self.deps.transitions.clone();
        let result = tokio::task::spawn_blocking(move || transitions.commit(write))
            .await
            .map_err(|source| {
                atm_error::atm_internal_error("cron transition task failed").with_source(source)
            })??;
        let CronCommitResult::Applied { intents: committed } = result else {
            return Ok(false);
        };
        intents.extend(committed);
        for intent in intents {
            if let Some((key, receipt)) = self.deliver_intent(schedule, intent).await {
                self.mark_intent_delivered(schedule.id, key, receipt).await;
            }
        }
        Ok(true)
    }

    async fn pending_intents(
        &self,
        schedule: &CronSchedule,
    ) -> Result<Vec<CronDeliveryIntent>, sc_error::Error> {
        let pending_store = self.deps.transitions.clone();
        let pending = tokio::task::spawn_blocking(move || pending_store.pending(128))
            .await
            .map_err(|source| {
                atm_error::atm_internal_error("cron pending delivery task failed")
                    .with_source(source)
            })??;
        Ok(pending
            .into_iter()
            .filter_map(|pending| match pending {
                PendingCronDelivery::ReadyToSend(intent) => match &intent {
                    CronDeliveryIntent::Lifecycle(notice)
                        if notice.key().schedule_id == schedule.id
                            && notice.key().generation == schedule.generation =>
                    {
                        Some(intent)
                    }
                    CronDeliveryIntent::ModuleMail(mail)
                        if matches!(mail.key, CronDeliveryKey::ModuleMail { schedule_id, generation, .. }
                            if schedule_id == schedule.id && generation == schedule.generation) =>
                    {
                        Some(intent)
                    }
                    _ => None,
                },
                PendingCronDelivery::ReconciliationRequired { .. } => None,
            })
            .collect())
    }

    async fn deliver_intent(
        &self,
        schedule: &CronSchedule,
        intent: CronDeliveryIntent,
    ) -> Option<(CronDeliveryKey, DeliveryReceipt)> {
        match intent {
            CronDeliveryIntent::Lifecycle(intent) => {
                let key = CronDeliveryKey::Lifecycle(intent.key());
                match self.deps.lifecycle_delivery.deliver(&intent).await {
                    Ok(receipt) => Some((key, receipt)),
                    Err(error) => {
                        tracing::error!(subsystem = "atm_cron", action = "lifecycle_delivery_failed", schedule = %schedule.id, error_code = %error.code(), error_message = %atm_error::render(&error), "cron lifecycle delivery failed");
                        None
                    }
                }
            }
            CronDeliveryIntent::ModuleMail(intent) => {
                let CronDeliveryKey::ModuleMail {
                    schedule_id,
                    generation,
                    ..
                } = intent.key
                else {
                    tracing::error!(subsystem = "atm_cron", action = "module_mail_key_invalid", schedule = %schedule.id, "cron module mail intent has a lifecycle key");
                    return None;
                };
                if schedule_id != schedule.id || generation != schedule.generation {
                    tracing::error!(subsystem = "atm_cron", action = "module_mail_generation_mismatch", schedule = %schedule.id, "cron module mail intent does not match the committed schedule generation");
                    return None;
                }
                let issuer = SchedulePermitIssuer::for_schedule(schedule);
                let permit = CronRunPermit::from_issuer(&issuer);
                match self
                    .deps
                    .module_mail_delivery
                    .deliver(&intent, &permit)
                    .await
                {
                    Ok(receipt) => Some((intent.key, receipt)),
                    Err(error) => {
                        tracing::error!(subsystem = "atm_cron", action = "module_mail_delivery_failed", schedule = %schedule.id, message_id = %intent.message_id, error_code = %error.code(), error_message = %atm_error::render(&error), "cron module mail delivery failed");
                        None
                    }
                }
            }
        }
    }

    async fn mark_intent_delivered(
        &self,
        schedule_id: CronScheduleId,
        key: CronDeliveryKey,
        receipt: DeliveryReceipt,
    ) {
        let transitions = self.deps.transitions.clone();
        let marked = tokio::task::spawn_blocking(move || transitions.mark_delivered(key, receipt))
            .await
            .map_err(|source| {
                atm_error::atm_internal_error("cron delivery receipt task failed")
                    .with_source(source)
            });
        match marked {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::error!(subsystem = "atm_cron", action = "lifecycle_receipt_failed", schedule = %schedule_id, %error, "cron lifecycle receipt persistence failed: {error}")
            }
            Err(error) => {
                tracing::error!(subsystem = "atm_cron", action = "lifecycle_receipt_task_failed", schedule = %schedule_id, %error, "cron lifecycle receipt task failed: {error}")
            }
        }
    }

    pub(crate) async fn record(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        transition: CronRunTransition,
    ) -> bool {
        self.commit_or_report(cron, schedule, Execution::new(transition, Vec::new()))
            .await
            .unwrap_or(false)
    }

    pub(crate) async fn run_one(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
    ) -> CronRunTransition {
        let started = cron.deps.clock.now();
        let target = HookTarget::from(schedule);
        if let Some(outcome) = self.run_until_stop(cron, schedule, started).await {
            return outcome;
        }
        if schedule.stop == StopCondition::Hook
            && let Some(outcome) = self.run_stop_hook(cron, schedule, &target, started).await
        {
            return outcome;
        }
        let execution = self.tick(cron, schedule, &target).await;
        self.commit_and_log(cron, schedule, execution, "tick", started)
            .await
    }

    async fn commit_and_log(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        execution: Execution,
        action: &str,
        started: chrono::DateTime<chrono::Utc>,
    ) -> CronRunTransition {
        let outcome = execution.transition.clone();
        let result = self
            .commit_or_report(cron, schedule, execution)
            .await
            .err()
            .unwrap_or(outcome);
        tick::log(schedule, action, &result, elapsed(cron, started));
        result
    }

    async fn run_until_stop(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        started: chrono::DateTime<chrono::Utc>,
    ) -> Option<CronRunTransition> {
        if !tick::stop_due(&schedule.stop, started) {
            return None;
        }
        let execution = Execution::new(
            CronRunTransition::Stopped {
                reason: diagnostic("until reached"),
            },
            Vec::new(),
        );
        Some(
            self.commit_and_log(cron, schedule, execution, "tick", started)
                .await,
        )
    }

    async fn run_stop_hook(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        target: &HookTarget,
        started: chrono::DateTime<chrono::Utc>,
    ) -> Option<CronRunTransition> {
        match self.stop(cron, schedule, target).await {
            Ok(stop) if !stop.stop => {
                let execution = Execution {
                    transition: CronRunTransition::StopCheckContinues,
                    outputs: stop.output,
                    stderr_tail: stop.stderr_tail,
                };
                match self.commit_or_report(cron, schedule, execution).await {
                    Ok(true) => None,
                    Ok(false) => Some(CronRunTransition::SkippedInFlight),
                    Err(outcome) => {
                        tick::log(schedule, "stop_check", &outcome, elapsed(cron, started));
                        Some(outcome)
                    }
                }
            }
            result => {
                let (execution, action) = match result {
                    Ok(stop) => (
                        Execution {
                            transition: CronRunTransition::Stopped {
                                reason: stop.reason.expect("CronStopReply invariant"),
                            },
                            outputs: stop.output,
                            stderr_tail: stop.stderr_tail,
                        },
                        "tick",
                    ),
                    Err(error) => (
                        Execution::new(
                            runner_failure(error, CronFailureKind::StopCheckFailed),
                            Vec::new(),
                        ),
                        "stop_check",
                    ),
                };
                Some(
                    self.commit_and_log(cron, schedule, execution, action, started)
                        .await,
                )
            }
        }
    }

    async fn commit_or_report(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        execution: Execution,
    ) -> Result<bool, CronRunTransition> {
        if let CronRunTransition::Failure(failure) = &execution.transition {
            log_failure(schedule, "failure", failure);
        }
        let prior_failure = match &execution.transition {
            CronRunTransition::Failure(failure) => Some(failure.clone()),
            _ => None,
        };
        match self
            .commit(cron, schedule, execution.transition, execution.outputs)
            .await
        {
            Ok(applied) => Ok(applied),
            Err(error) => {
                let mut transition_failure =
                    error_failure(CronFailureKind::TransitionCommitFailed, &error);
                if let Some(ref prior) = prior_failure {
                    transition_failure.detail = diagnostic_bounded(&format!(
                        "failed to persist cron failure {} ({}): {}",
                        prior.code.unwrap_or(atm_error::ATM_INTERNAL_ERROR),
                        prior.detail.as_str(),
                        transition_failure.detail.as_str(),
                    ));
                }
                if !execution.stderr_tail.is_empty()
                    && !transition_failure
                        .detail
                        .as_str()
                        .contains(&execution.stderr_tail)
                {
                    transition_failure.detail = diagnostic_bounded(&format!(
                        "{}; stderr tail: {}",
                        transition_failure.detail.as_str(),
                        execution.stderr_tail
                    ));
                }
                log_failure(schedule, "transition_failed", &transition_failure);
                let key = fallback_notice_key(schedule);
                match self
                    .deps
                    .lifecycle_delivery
                    .deliver_fallback_failure(key, schedule, &transition_failure)
                    .await
                {
                    Ok(receipt) => tracing::warn!(
                        subsystem = "atm_cron",
                        action = "transition_fallback_notice",
                        schedule = %schedule.id,
                        failure_kind = ?transition_failure.kind,
                        failure_code = %transition_failure.code.unwrap_or(atm_error::ATM_INTERNAL_ERROR),
                        failure_message = %transition_failure.detail.as_str(),
                        receipt = ?receipt,
                        "cron transition could not be persisted; fallback error notice attempted"
                    ),
                    Err(delivery_error) => tracing::error!(
                        subsystem = "atm_cron",
                        action = "transition_fallback_notice_failed",
                        schedule = %schedule.id,
                        failure_kind = ?transition_failure.kind,
                        failure_code = %transition_failure.code.unwrap_or(atm_error::ATM_INTERNAL_ERROR),
                        failure_message = %transition_failure.detail.as_str(),
                        error_code = %delivery_error.code(),
                        error_message = %atm_error::render(&delivery_error),
                        "cron transition and fallback error notice failed"
                    ),
                }
                Err(CronRunTransition::Failure(transition_failure))
            }
        }
    }

    async fn stop(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        target: &HookTarget,
    ) -> Result<CronStopReply, sc_error::Error> {
        self.deps
            .runner
            .stop_cron(
                target,
                &request(cron, schedule, target, HookName::cron_stop()),
                deadline(cron, schedule),
            )
            .await
    }

    async fn tick(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        target: &HookTarget,
    ) -> Execution {
        let reply = self
            .deps
            .runner
            .run_cron(
                target,
                &request(cron, schedule, target, HookName::cron_tick()),
                deadline(cron, schedule),
            )
            .await;
        match reply {
            Ok(outcome) => {
                let mut execution = self
                    .execution_for_reply(cron, schedule, Ok(outcome.reply))
                    .await;
                if !outcome.stderr_tail.is_empty() {
                    execution.stderr_tail = outcome.stderr_tail;
                }
                execution
            }
            Err(error) => self.execution_for_reply(cron, schedule, Err(error)).await,
        }
    }

    async fn execution_for_reply(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        reply: Result<CronTickReply, sc_error::Error>,
    ) -> Execution {
        match reply {
            Err(error) => {
                #[cfg(feature = "test-utils")]
                self.observe_runner_failure(schedule, &error);
                Execution::new(
                    runner_failure(error, CronFailureKind::RunnerExit),
                    Vec::new(),
                )
            }
            Ok(reply) => match reply {
                CronTickReply::PassThrough { output } => Execution::new(
                    CronRunTransition::Success {
                        outcome: CronSuccess::Ok,
                    },
                    output,
                ),
                CronTickReply::NotApplicable => Execution::new(
                    CronRunTransition::Success {
                        outcome: CronSuccess::Ok,
                    },
                    Vec::new(),
                ),
                CronTickReply::Refused { message } => Execution::new(
                    CronRunTransition::Failure(CronFailure {
                        kind: CronFailureKind::Refused,
                        code: Some(atm_error::ATM_HOOK_REFUSED),
                        detail: message,
                    }),
                    Vec::new(),
                ),
                CronTickReply::Handled { actions, output } => {
                    self.dispatch_handled_actions(cron, schedule, actions, output)
                        .await
                }
            },
        }
    }

    async fn dispatch_handled_actions(
        &self,
        cron: &AtmCron,
        schedule: &CronSchedule,
        actions: Vec<HookAction>,
        output: Vec<atm_core::boundary::CronModuleOutput>,
    ) -> Execution {
        let count = actions.len();
        if actions.is_empty() {
            return Execution::new(
                CronRunTransition::Success {
                    outcome: CronSuccess::Actions { count },
                },
                output,
            );
        }
        let issuer = SchedulePermitIssuer::for_schedule(schedule);
        let result = cron
            .deps
            .dispatcher
            .dispatch_cron_actions(
                DispatchSpec {
                    hook: HookName::cron_tick(),
                    team: schedule.team.clone(),
                    phase: schedule.phase.clone(),
                    default_as: schedule.created_by.clone(),
                    deadline: None,
                    dry_run: false,
                },
                CronRunPermit::from_issuer(&issuer),
                actions,
            )
            .await;
        let transition = match result {
            Ok(_) => CronRunTransition::Success {
                outcome: CronSuccess::Actions { count },
            },
            Err(error) => {
                CronRunTransition::Failure(error_failure(CronFailureKind::ActionFailed, &error))
            }
        };
        Execution::new(transition, output)
    }
}

impl Execution {
    fn new(
        transition: CronRunTransition,
        outputs: Vec<atm_core::boundary::CronModuleOutput>,
    ) -> Self {
        Self {
            transition,
            outputs,
            stderr_tail: String::new(),
        }
    }
}

fn diagnostic(value: &str) -> CronDiagnosticDetail {
    CronDiagnosticDetail::parse(value.to_owned()).expect("static cron diagnostic is valid")
}

fn runner_failure(error: sc_error::Error, fallback_kind: CronFailureKind) -> CronRunTransition {
    let kind = if fallback_kind == CronFailureKind::StopCheckFailed {
        fallback_kind
    } else {
        if error.is(atm_error::ATM_HOOK_TIMEOUT) {
            CronFailureKind::Timeout
        } else if error.is(atm_error::ATM_HOOK_MALFORMED) {
            CronFailureKind::MalformedReply
        } else if error.is(atm_error::ATM_HOOK_EXIT) {
            CronFailureKind::RunnerExit
        } else {
            fallback_kind
        }
    };
    CronRunTransition::Failure(error_failure(kind, &error))
}

fn error_failure(kind: CronFailureKind, error: &sc_error::Error) -> CronFailure {
    let rendered = atm_error::render(error);
    let detail = match std::error::Error::source(error).map(ToString::to_string) {
        Some(cause) if !rendered.contains(&cause) => format!("{rendered}; {cause}"),
        _ => rendered,
    };
    CronFailure {
        kind,
        code: Some(error.code()),
        detail: diagnostic_bounded(&detail),
    }
}

pub(crate) fn diagnostic_bounded(value: &str) -> CronDiagnosticDetail {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.len() <= 4_096 {
        return CronDiagnosticDetail::parse(normalized)
            .expect("non-empty cron failure detail is required");
    }
    let mut start = normalized.len() - 4_096;
    while !normalized.is_char_boundary(start) {
        start += 1;
    }
    CronDiagnosticDetail::parse(normalized[start..].to_owned())
        .expect("bounded cron failure detail is non-empty")
}

fn log_failure(schedule: &CronSchedule, action: &'static str, failure: &CronFailure) {
    tracing::error!(subsystem = "atm_cron", action, schedule = %schedule.id, failure_kind = ?failure.kind,
        code = %failure.code.unwrap_or(atm_error::ATM_INTERNAL_ERROR), cron_diagnostic = %failure.detail.as_str(), "cron run failed");
}

fn fallback_notice_key(schedule: &CronSchedule) -> CronNoticeKey {
    // High-bit sequence numbers are reserved for non-durable fallback notices;
    // SQLite transition sequences remain in the lower half of the u64 range.
    let sequence = FALLBACK_NOTICE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    CronNoticeKey {
        schedule_id: schedule.id,
        generation: schedule.generation,
        transition_seq: (1_u64 << 63) | sequence,
    }
}

fn request(
    cron: &AtmCron,
    schedule: &CronSchedule,
    target: &HookTarget,
    hook: HookName,
) -> HookRequest {
    HookRequest::for_cron(
        target,
        HookCaller {
            identity: schedule.created_by.clone(),
            team: schedule.team.clone(),
            host: cron.deps.host.clone(),
        },
        hook,
        &schedule.args,
    )
}

fn deadline(cron: &AtmCron, schedule: &CronSchedule) -> RequestDeadline {
    RequestDeadline::after_at(
        cron.deps.clock.monotonic_now(),
        std::time::Duration::from_millis(u64::from(schedule.timeout_ms) + 500),
    )
}

fn elapsed(cron: &AtmCron, started: chrono::DateTime<chrono::Utc>) -> i64 {
    (cron.deps.clock.now() - started).num_milliseconds()
}

#[cfg(all(test, feature = "test-utils"))]
mod tests {
    use super::*;
    use crate::AtmCronTestAccess;
    use atm_core::{
        boundary::{CronScheduler, CronStartSpec, PhaseId},
        hook::{CronHookOutcome, CronTickReply},
        test_support::TEST_SENDER,
    };
    use atm_runtime_test_support::{
        InMemoryCronScheduleStore, RecordingCronLifecycleNudger, RecordingCronModuleMailDelivery,
        RecordingHookActionDispatcher, ScriptedCronHookRunner,
    };
    use atm_storage::{CronDiagnosticDetail, CronModuleOutput, CronOutputBody, CronRunTransition};

    fn output(body: &str) -> CronModuleOutput {
        CronModuleOutput::Message {
            body: CronOutputBody::parse(body.to_owned()).expect("test output"),
        }
    }

    async fn typed_cron(
        runner: Arc<ScriptedCronHookRunner>,
        transitions: Arc<atm_storage::testing::InMemoryCronTransitionStore>,
    ) -> (
        AtmCron,
        CronSchedule,
        Arc<RecordingHookActionDispatcher>,
        Arc<RecordingCronModuleMailDelivery>,
        Arc<RecordingCronLifecycleNudger>,
    ) {
        let dispatcher = Arc::new(RecordingHookActionDispatcher::default());
        let module_mail = Arc::new(RecordingCronModuleMailDelivery::default());
        let lifecycle = Arc::new(RecordingCronLifecycleNudger::default());
        module_mail
            .replies
            .lock()
            .expect("module mail replies")
            .push_back(Ok(atm_storage::DeliveryReceipt::Accepted {
                receipt_id: "recorded".to_owned(),
            }));
        let cron = AtmCron::new(
            crate::AtmCronDeps {
                store: Arc::new(InMemoryCronScheduleStore::new()),
                dispatcher: dispatcher.clone(),
                clock: Arc::new(crate::ManualClock::new(
                    "2026-10-19T00:00:00Z".parse().expect("timestamp"),
                )),
                host: None,
                jitter: Arc::new(crate::SeqJitter::default()),
            },
            CronEngineDeps {
                runner,
                transitions,
                lifecycle_delivery: lifecycle.clone(),
                module_mail_delivery: module_mail.clone(),
            },
        );
        let schedule = cron
            .start(CronStartSpec {
                team: "test-team".parse().expect("team"),
                phase: PhaseId::parse("bk").expect("phase"),
                name: atm_core::boundary::CronName::parse("typed").expect("name"),
                cron_expr: "@hourly".to_owned(),
                module_path: "/module.py".into(),
                cwd: "/work".into(),
                args: vec![],
                timeout_ms: 1000,
                custom: Default::default(),
                stop: StopCondition::Hook,
                created_by: TEST_SENDER.parse().expect("sender"),
            })
            .await
            .expect("schedule");
        (cron, schedule, dispatcher, module_mail, lifecycle)
    }

    #[tokio::test]
    async fn pass_through_persists_output_with_success_transition() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Ok(CronHookOutcome {
                reply: CronTickReply::PassThrough {
                    output: vec![output("ordered module output")],
                },
                elapsed_ms: 0,
                stderr_tail: String::new(),
            }));
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, _, module_mail, _) = typed_cron(runner, transitions.clone()).await;
        transitions
            .commit_results
            .lock()
            .expect("commit results")
            .extend([
                Ok(atm_storage::CronCommitResult::Applied { intents: vec![] }),
                Ok(atm_storage::CronCommitResult::Applied {
                    intents: vec![atm_storage::CronDeliveryIntent::ModuleMail(
                        atm_storage::CronModuleMailIntent {
                            key: atm_storage::CronDeliveryKey::ModuleMail {
                                schedule_id: schedule.id,
                                generation: schedule.generation,
                                transition_seq: 2,
                                output_index: 0,
                            },
                            message_id: atm_core::schema::AtmMessageId::new(),
                            team: schedule.team.clone(),
                            recipient: schedule.created_by.clone(),
                            name: atm_core::boundary::CronName::parse(&schedule.name)
                                .expect("cron name"),
                            output: output("ordered module output"),
                        },
                    )],
                }),
            ]);

        assert_eq!(
            cron.typed_engine.run_one(&cron, &schedule).await,
            CronRunTransition::Success {
                outcome: CronSuccess::Ok
            }
        );
        let writes = transitions.writes.lock().expect("writes");
        assert_eq!(writes.len(), 2);
        assert!(matches!(
            writes[0].transition,
            CronRunTransition::StopCheckContinues
        ));
        assert!(matches!(
            writes[1].transition,
            CronRunTransition::Success { .. }
        ));
        assert_eq!(writes[1].outputs, vec![output("ordered module output")]);
        let delivered = module_mail.delivered.lock().expect("module mail delivered");
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].1, schedule.id);
        assert_eq!(delivered[0].2, schedule.generation);
        assert_eq!(transitions.delivered.lock().expect("receipts").len(), 1);
    }

    #[tokio::test]
    async fn original_runner_failure_is_observed_without_widening_durable_diagnostic() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        let original = atm_error::atm_hook_malformed("controlled original failure");
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Err(original.clone()));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, _, _, _) = typed_cron(runner, transitions.clone()).await;

        assert!(
            matches!(cron.typed_engine.run_one(&cron, &schedule).await, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::MalformedReply)
        );
        let observed = cron
            .original_runner_failure(&schedule)
            .expect("original runner failure is retained for test support");
        assert_eq!(observed.code(), atm_error::ATM_HOOK_MALFORMED);
        assert_eq!(
            observed.fields().message.as_ref(),
            original.fields().message.as_ref()
        );
        let writes = transitions.writes.lock().expect("writes");
        assert!(matches!(
            writes.last().expect("runner failure transition").transition,
            CronRunTransition::Failure(CronFailure {
                kind: CronFailureKind::MalformedReply,
                code: Some(code),
                ref detail,
            }) if code == atm_error::ATM_HOOK_MALFORMED && detail.as_str().contains("controlled original failure")
        ));
    }

    #[tokio::test]
    async fn malformed_tick_failure_persists_typed_detail_and_delivers_notice() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Err(atm_error::atm_hook_malformed(
                "controlled invalid cron reply",
            )
            .with_source("stderr tail: parser diagnostic marker")));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, _, _, lifecycle) = typed_cron(runner, transitions.clone()).await;
        lifecycle
            .replies
            .lock()
            .expect("lifecycle reply queue")
            .push_back(Ok(atm_storage::DeliveryReceipt::Accepted {
                receipt_id: "typed-failure-notice".to_owned(),
            }));
        let failure = CronFailure {
            kind: CronFailureKind::MalformedReply,
            code: Some(atm_error::ATM_HOOK_MALFORMED),
            detail: CronDiagnosticDetail::parse(
                "HOOK.MALFORMED: controlled invalid cron reply; stderr tail: parser diagnostic marker"
                    .to_owned(),
            )
            .expect("failure detail"),
        };
        let notice_record = atm_storage::testing::InMemoryCommittedCronNoticeRecord::new(
            CronNoticeKey {
                schedule_id: schedule.id,
                generation: schedule.generation,
                transition_seq: 2,
            },
            schedule.team.clone(),
            schedule.created_by.clone(),
            atm_storage::CronName::parse(&schedule.name).expect("cron name"),
            atm_storage::CronLifecycleEvent::Error {
                failure: failure.clone(),
            },
        );
        transitions
            .commit_results
            .lock()
            .expect("commit results")
            .extend([
                Ok(atm_storage::CronCommitResult::Applied { intents: vec![] }),
                Ok(atm_storage::CronCommitResult::Applied {
                    intents: vec![atm_storage::CronDeliveryIntent::Lifecycle(
                        atm_storage::CronNoticeIntent::from_committed(&notice_record),
                    )],
                }),
            ]);

        assert!(
            matches!(cron.typed_engine.run_one(&cron, &schedule).await, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::MalformedReply)
        );
        let writes = transitions.writes.lock().expect("writes");
        assert!(matches!(
            &writes[1].transition,
            CronRunTransition::Failure(actual)
                if actual.kind == CronFailureKind::MalformedReply
                    && actual.code == Some(atm_error::ATM_HOOK_MALFORMED)
                    && actual.detail.as_str().contains("parser diagnostic marker")
        ));
        drop(writes);
        let delivered = lifecycle.delivered.lock().expect("delivered notices");
        assert_eq!(delivered.len(), 1);
        assert!(matches!(
            delivered[0].event(),
            atm_storage::CronLifecycleEvent::Error { failure: actual }
                if actual.kind == failure.kind && actual.code == failure.code
                    && actual.detail == failure.detail
        ));
    }

    #[tokio::test]
    async fn timeout_and_exit_failures_persist_typed_diagnostics() {
        let cases = [
            (
                atm_error::atm_hook_timeout(
                    PhaseId::parse("bk").expect("phase"),
                    "controlled cron timeout",
                )
                .with_source("stderr tail: timeout diagnostic marker"),
                CronFailureKind::Timeout,
                atm_error::ATM_HOOK_TIMEOUT,
                "timeout diagnostic marker",
            ),
            (
                atm_error::atm_hook_exit(atm_core::boundary::HookExitCause::Missing(
                    "controlled cron runner exit".to_owned(),
                ))
                .with_source("stderr tail: exit diagnostic marker"),
                CronFailureKind::RunnerExit,
                atm_error::ATM_HOOK_EXIT,
                "exit diagnostic marker",
            ),
        ];

        for (error, kind, code, detail) in cases {
            let runner = Arc::new(ScriptedCronHookRunner::default());
            runner
                .stop_replies
                .lock()
                .expect("stop queue")
                .push_back(Ok(
                    CronStopReply::new(false, None, vec![]).expect("stop reply")
                ));
            runner
                .tick_replies
                .lock()
                .expect("tick queue")
                .push_back(Err(error));
            let transitions =
                Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
            let (cron, schedule, _, _, _) = typed_cron(runner, transitions.clone()).await;

            let outcome = cron.typed_engine.run_one(&cron, &schedule).await;
            assert!(matches!(outcome, CronRunTransition::Failure(ref failure)
                if failure.kind == kind && failure.code == Some(code) && failure.detail.as_str().contains(detail)));
            let writes = transitions.writes.lock().expect("writes");
            let persisted = &writes.last().expect("run failure transition").transition;
            assert!(
                matches!(
                    persisted,
                    CronRunTransition::Failure(actual)
                        if actual.kind == kind
                            && actual.code == Some(code)
                            && actual.detail.as_str().contains(detail)
                ),
                "unexpected persisted failure for {kind:?}: {persisted:?}"
            );
        }
    }

    #[derive(Clone, Default)]
    struct CapturedEvents(
        std::sync::Arc<std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>>,
    );

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedEvents {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            #[derive(Default)]
            struct Fields(std::collections::BTreeMap<String, String>);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.insert(field.name().to_owned(), format!("{value:?}"));
                }
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    self.0.insert(field.name().to_owned(), value.to_owned());
                }
            }
            let mut fields = Fields::default();
            event.record(&mut fields);
            if fields
                .0
                .get("action")
                .is_some_and(|value| value == "transition_failed")
            {
                self.0.lock().unwrap().push(fields.0);
            }
        }
    }

    // A single process-wide subscriber keeps the tracing callsite interest
    // stable while these tests run in parallel. Each assertion filters by the
    // schedule ID so events from other tests cannot satisfy it.
    fn captured_events() -> &'static CapturedEvents {
        static EVENTS: std::sync::OnceLock<CapturedEvents> = std::sync::OnceLock::new();
        EVENTS.get_or_init(|| {
            use tracing_subscriber::prelude::*;
            let events = CapturedEvents::default();
            tracing::subscriber::set_global_default(
                tracing_subscriber::registry().with(events.clone()),
            )
            .expect("install cron test tracing subscriber");
            events
        })
    }

    #[tokio::test]
    async fn transition_commit_failure_logs_and_delivers_typed_fallback_notice() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Err(atm_error::atm_hook_malformed(
                "controlled invalid cron reply",
            )
            .with_source("stderr tail: original module diagnostic")));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, mut schedule, _, _, lifecycle) = typed_cron(runner, transitions.clone()).await;
        schedule.id = atm_storage::CronScheduleId::new(901);
        lifecycle
            .replies
            .lock()
            .expect("lifecycle reply queue")
            .push_back(Ok(atm_storage::DeliveryReceipt::Accepted {
                receipt_id: "fallback-error-notice".to_owned(),
            }));
        transitions
            .commit_results
            .lock()
            .expect("commit results")
            .extend([
                Ok(atm_storage::CronCommitResult::Applied { intents: vec![] }),
                Err(atm_error::atm_store_query_failed(
                    "controlled transition write failure",
                )),
            ]);

        let events = captured_events();
        assert!(
            matches!(cron.typed_engine.run_one(&cron, &schedule).await, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::TransitionCommitFailed && failure.code == Some(atm_error::ATM_STORE_QUERY_FAILED))
        );
        let captured = events.0.lock().unwrap();
        let event = captured
            .iter()
            .find(|fields| {
                fields
                    .get("action")
                    .is_some_and(|v| v == "transition_failed")
                    && fields
                        .get("schedule")
                        .is_some_and(|v| v == &schedule.id.to_string())
            })
            .expect("transition failure trace");
        assert!(event["code"].contains("STORE_QUERY_FAILED"));
        assert!(event["cron_diagnostic"].contains("controlled transition write failure"));
        assert!(event["cron_diagnostic"].contains("original module diagnostic"));
        drop(captured);
        let fallbacks = lifecycle
            .fallback_delivered
            .lock()
            .expect("fallback notices");
        assert_eq!(fallbacks.len(), 1);
        let (key, notice_schedule, failure) = &fallbacks[0];
        assert!(key.transition_seq >= (1_u64 << 63));
        assert_eq!(notice_schedule.id, schedule.id);
        assert_eq!(failure.kind, CronFailureKind::TransitionCommitFailed);
        assert_eq!(failure.code, Some(atm_error::ATM_STORE_QUERY_FAILED));
        assert!(
            failure
                .detail
                .as_str()
                .contains("controlled transition write failure")
        );
        assert!(failure.detail.as_str().contains("ATM_HOOK_MALFORMED"));
        assert!(
            failure
                .detail
                .as_str()
                .contains("original module diagnostic")
        );
    }

    fn assert_failure_notice(
        lifecycle: &RecordingCronLifecycleNudger,
        message: &str,
        stderr: &str,
    ) {
        let notices = lifecycle.fallback_delivered.lock().unwrap();
        assert_eq!(notices.len(), 1);
        let failure = &notices[0].2;
        assert_eq!(failure.kind, CronFailureKind::TransitionCommitFailed);
        assert_eq!(failure.code, Some(atm_error::ATM_STORE_QUERY_FAILED));
        assert!(failure.detail.as_str().contains(message));
        assert!(failure.detail.as_str().contains(stderr));
    }

    #[tokio::test]
    async fn successful_module_stderr_survives_transition_commit_failure() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .unwrap()
            .push_back(Ok(CronStopReply::new(false, None, vec![]).unwrap()));
        runner
            .tick_replies
            .lock()
            .unwrap()
            .push_back(Ok(CronHookOutcome {
                reply: CronTickReply::PassThrough { output: vec![] },
                elapsed_ms: 0,
                stderr_tail: "successful module stderr marker".into(),
            }));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, mut schedule, _, _, lifecycle) = typed_cron(runner, transitions.clone()).await;
        schedule.id = atm_storage::CronScheduleId::new(902);
        transitions.commit_results.lock().unwrap().extend([
            Ok(atm_storage::CronCommitResult::Applied { intents: vec![] }),
            Err(atm_error::atm_store_query_failed(
                "controlled transition write failure",
            )),
        ]);
        let events = captured_events();
        assert!(
            matches!(cron.typed_engine.run_one(&cron, &schedule).await, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::TransitionCommitFailed && failure.code == Some(atm_error::ATM_STORE_QUERY_FAILED))
        );
        let captured = events.0.lock().unwrap();
        let event = captured
            .iter()
            .find(|fields| {
                fields
                    .get("action")
                    .is_some_and(|v| v == "transition_failed")
                    && fields
                        .get("schedule")
                        .is_some_and(|v| v == &schedule.id.to_string())
            })
            .expect("transition failure trace");
        assert!(event["code"].contains("STORE_QUERY_FAILED"));
        assert!(event["cron_diagnostic"].contains("controlled transition write failure"));
        assert!(event["cron_diagnostic"].contains("successful module stderr marker"));
        let notices = lifecycle.fallback_delivered.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].2.code, Some(atm_error::ATM_STORE_QUERY_FAILED));
        drop(notices);
        drop(captured);
        assert_failure_notice(
            &lifecycle,
            "controlled transition write failure",
            "successful module stderr marker",
        );
    }

    #[tokio::test]
    async fn successful_stop_module_stderr_survives_commit_failure() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        let mut stop = CronStopReply::new(false, None, vec![]).unwrap();
        stop.stderr_tail = "successful stop stderr marker".into();
        runner.stop_replies.lock().unwrap().push_back(Ok(stop));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, mut schedule, _, _, lifecycle) = typed_cron(runner, transitions.clone()).await;
        schedule.id = atm_storage::CronScheduleId::new(903);
        transitions.commit_results.lock().unwrap().push_back(Err(
            atm_error::atm_store_query_failed("controlled stop write failure"),
        ));
        let events = captured_events();
        assert!(
            matches!(cron.typed_engine.run_one(&cron, &schedule).await, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::TransitionCommitFailed && failure.code == Some(atm_error::ATM_STORE_QUERY_FAILED))
        );
        let captured = events.0.lock().unwrap();
        let event = captured
            .iter()
            .find(|fields| {
                fields
                    .get("action")
                    .is_some_and(|v| v == "transition_failed")
                    && fields
                        .get("schedule")
                        .is_some_and(|v| v == &schedule.id.to_string())
            })
            .expect("transition failure trace");
        assert!(event["code"].contains("STORE_QUERY_FAILED"));
        assert!(event["cron_diagnostic"].contains("controlled stop write failure"));
        assert!(event["cron_diagnostic"].contains("successful stop stderr marker"));
        assert_eq!(lifecycle.fallback_delivered.lock().unwrap().len(), 1);
        drop(captured);
        assert_failure_notice(
            &lifecycle,
            "controlled stop write failure",
            "successful stop stderr marker",
        );
    }

    #[tokio::test]
    async fn concurrent_transition_failures_capture_each_schedule_diagnostic() {
        let events = captured_events();
        let first_runner = Arc::new(ScriptedCronHookRunner::default());
        let second_runner = Arc::new(ScriptedCronHookRunner::default());
        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        for (index, runner, marker) in [
            (0, &first_runner, "first tick marker"),
            (1, &second_runner, "second tick marker"),
        ] {
            runner
                .stop_replies
                .lock()
                .unwrap()
                .push_back(Ok(CronStopReply::new(false, None, vec![]).unwrap()));
            runner
                .tick_replies
                .lock()
                .unwrap()
                .push_back(Err(atm_error::atm_hook_malformed(
                    "controlled invalid cron reply",
                )
                .with_source(marker)));
            let entered = entered_tx.clone();
            let release = release_rx.clone();
            *runner.before_reply.lock().unwrap() = Some(Arc::new(move |_| {
                let entered = entered.clone();
                let mut release = release.clone();
                Box::pin(async move {
                    entered.send(index).expect("entry receiver");
                    release
                        .wait_for(|ready| *ready)
                        .await
                        .expect("release sender");
                })
            }));
        }
        let first_store = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let second_store = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        for store in [&first_store, &second_store] {
            store.commit_results.lock().unwrap().extend([
                Ok(atm_storage::CronCommitResult::Applied { intents: vec![] }),
                Err(atm_error::atm_store_query_failed(
                    "controlled write failure",
                )),
            ]);
        }
        let (first, mut first_schedule, _, _, _) = typed_cron(first_runner, first_store).await;
        let (second, mut second_schedule, _, _, _) = typed_cron(second_runner, second_store).await;
        first_schedule.id = atm_storage::CronScheduleId::new(904);
        second_schedule.id = atm_storage::CronScheduleId::new(905);
        let control = async {
            let mut entries = [
                entered_rx.recv().await.expect("first entry"),
                entered_rx.recv().await.expect("second entry"),
            ];
            entries.sort_unstable();
            assert_eq!(entries, [0, 1], "both operations entered before release");
            release_tx.send_replace(true);
        };
        let (first_outcome, second_outcome, ()) =
            tokio::time::timeout(atm_core::test_support::HANG_GUARD, async {
                tokio::join!(
                    first.typed_engine.run_one(&first, &first_schedule),
                    second.typed_engine.run_one(&second, &second_schedule),
                    control
                )
            })
            .await
            .expect("both controlled operations complete");
        assert!(
            matches!(first_outcome, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::TransitionCommitFailed && failure.code == Some(atm_error::ATM_STORE_QUERY_FAILED))
        );
        assert!(
            matches!(second_outcome, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::TransitionCommitFailed && failure.code == Some(atm_error::ATM_STORE_QUERY_FAILED))
        );
        let captured = events.0.lock().unwrap();
        for (schedule, marker) in [
            (&first_schedule, "first tick marker"),
            (&second_schedule, "second tick marker"),
        ] {
            let event = captured
                .iter()
                .find(|fields| {
                    fields
                        .get("action")
                        .is_some_and(|v| v == "transition_failed")
                        && fields
                            .get("schedule")
                            .is_some_and(|v| v == &schedule.id.to_string())
                })
                .expect("transition failure for schedule");
            assert!(event["cron_diagnostic"].contains(marker));
        }
    }

    #[tokio::test]
    async fn stop_check_timeout_is_typed_and_keeps_the_failure_detail() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Err(atm_error::atm_hook_timeout(
                PhaseId::parse("bk").expect("phase"),
                "controlled stop timeout",
            )
            .with_source("stderr tail: stop diagnostic marker")));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, _, _, _) = typed_cron(runner, transitions.clone()).await;

        assert!(
            matches!(cron.typed_engine.run_one(&cron, &schedule).await, CronRunTransition::Failure(failure) if failure.kind == CronFailureKind::StopCheckFailed && failure.code == Some(atm_error::ATM_HOOK_TIMEOUT))
        );
        let writes = transitions.writes.lock().expect("writes");
        assert!(matches!(
            &writes[0].transition,
            CronRunTransition::Failure(actual)
                if actual.kind == CronFailureKind::StopCheckFailed
                    && actual.code == Some(atm_error::ATM_HOOK_TIMEOUT)
                    && actual.detail.as_str().contains("stop diagnostic marker")
        ));
    }

    #[tokio::test]
    async fn pending_module_mail_retries_with_same_id_but_unknown_is_not_resent() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, _, module_mail, _) = typed_cron(runner, transitions.clone()).await;
        let key = atm_storage::CronDeliveryKey::ModuleMail {
            schedule_id: schedule.id,
            generation: schedule.generation,
            transition_seq: 9,
            output_index: 0,
        };
        let intent = atm_storage::CronModuleMailIntent {
            key,
            message_id: atm_core::schema::AtmMessageId::new(),
            team: schedule.team.clone(),
            recipient: schedule.created_by.clone(),
            name: atm_core::boundary::CronName::parse(&schedule.name).expect("cron name"),
            output: output("retry with stable identity"),
        };
        let stable_id = intent.message_id;
        {
            let mut pending = transitions.pending_intents.lock().expect("pending intents");
            pending.push(atm_storage::PendingCronDelivery::ReadyToSend(
                atm_storage::CronDeliveryIntent::ModuleMail(intent.clone()),
            ));
            pending.push(atm_storage::PendingCronDelivery::ReconciliationRequired {
                intent: atm_storage::CronDeliveryIntent::ModuleMail(intent),
                retry_cause: atm_storage::DeliveryRetryCause::parse(
                    "prior handoff uncertain".into(),
                )
                .expect("retry cause"),
            });
        }

        let engine = &cron.typed_engine;
        assert!(
            engine
                .commit(
                    &cron,
                    &schedule,
                    CronRunTransition::Success {
                        outcome: atm_storage::CronSuccess::Ok
                    },
                    vec![],
                )
                .await
                .expect("commit retries pending work")
        );

        let delivered = module_mail
            .delivered
            .lock()
            .expect("module mail deliveries");
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].0.message_id, stable_id);
        let receipts = transitions.delivered.lock().expect("receipts");
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].0, key);
    }

    #[tokio::test]
    async fn action_reply_uses_scheduler_permit_for_canonical_admission() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Ok(CronHookOutcome {
                reply: CronTickReply::Handled {
                    actions: vec![atm_core::hook::HookAction {
                        command: atm_core::hook::HookActionCommand::Doctor,
                        run_as: None,
                        from: None,
                        request: serde_json::json!({
                            "home_dir": "/home/test",
                            "current_dir": "/work/test"
                        }),
                    }],
                    output: vec![output("retain output")],
                },
                elapsed_ms: 0,
                stderr_tail: String::new(),
            }));
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, dispatcher, _, _) = typed_cron(runner, transitions.clone()).await;

        let outcome = cron.typed_engine.run_one(&cron, &schedule).await;
        assert_eq!(
            outcome,
            CronRunTransition::Success {
                outcome: CronSuccess::Actions { count: 1 }
            }
        );
        let calls = dispatcher.calls.lock().expect("dispatch calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].cron_permit,
            Some((schedule.id, schedule.generation))
        );
        let writes = transitions.writes.lock().expect("writes");
        assert!(matches!(
            writes[1].transition,
            CronRunTransition::Success { .. }
        ));
        assert_eq!(writes[1].outputs, vec![output("retain output")]);
    }

    #[tokio::test]
    async fn stop_hook_true_ends_the_schedule_with_its_reason() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(CronStopReply::new(
                true,
                Some(CronDiagnosticDetail::parse("phase bead closed".into()).expect("reason")),
                vec![],
            )
            .expect("stop reply")));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, _, _, _) = typed_cron(runner.clone(), transitions.clone()).await;

        assert_eq!(
            cron.typed_engine.run_one(&cron, &schedule).await,
            CronRunTransition::Stopped {
                reason: CronDiagnosticDetail::parse("phase bead closed".into()).expect("reason"),
            }
        );
        assert_eq!(runner.calls.lock().expect("runner calls").len(), 1);
        let writes = transitions.writes.lock().expect("writes");
        assert!(matches!(
            &writes[0].transition,
            CronRunTransition::Stopped { reason } if reason.as_str() == "phase bead closed"
        ));
    }

    #[tokio::test]
    async fn stop_hook_failure_skips_the_tick_and_keeps_the_row_active() {
        for error in [
            atm_error::atm_hook_exit(atm_core::boundary::HookExitCause::Missing("test".into())),
            atm_error::atm_hook_timeout(PhaseId::parse("bk").expect("phase"), "test"),
            atm_error::atm_hook_malformed("test"),
        ] {
            let code = error.code();
            let runner = Arc::new(ScriptedCronHookRunner::default());
            runner
                .stop_replies
                .lock()
                .expect("stop queue")
                .push_back(Err(error));
            let transitions =
                Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
            let (cron, schedule, _, _, _) = typed_cron(runner.clone(), transitions.clone()).await;

            assert!(matches!(
                cron.typed_engine.run_one(&cron, &schedule).await,
                CronRunTransition::Failure(CronFailure {
                    kind: CronFailureKind::StopCheckFailed,
                    code: Some(actual),
                    ..
                }) if actual == code
            ));
            assert_eq!(runner.calls.lock().expect("runner calls").len(), 1);
            assert!(matches!(
                transitions.writes.lock().expect("writes")[0].transition,
                CronRunTransition::Failure(CronFailure {
                    kind: CronFailureKind::StopCheckFailed,
                    code: Some(actual),
                    ..
                }) if actual == code
            ));
        }
    }

    #[tokio::test]
    async fn refused_records_and_dispatches_nothing() {
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Ok(CronHookOutcome {
                reply: CronTickReply::Refused {
                    message: CronDiagnosticDetail::parse("quota".into()).expect("message"),
                },
                elapsed_ms: 0,
                stderr_tail: String::new(),
            }));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, dispatcher, _, _) = typed_cron(runner, transitions.clone()).await;

        let outcome = cron.typed_engine.run_one(&cron, &schedule).await;
        assert!(matches!(
            outcome,
            CronRunTransition::Failure(CronFailure {
                kind: CronFailureKind::Refused,
                code: Some(code),
                ref detail,
            }) if code == atm_error::ATM_HOOK_REFUSED && detail.as_str() == "quota"
        ));
        assert!(dispatcher.calls.lock().expect("dispatch calls").is_empty());
        assert!(matches!(
            transitions.writes.lock().expect("writes")[1].transition,
            CronRunTransition::Failure(CronFailure {
                kind: CronFailureKind::Refused,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn three_actions_dispatch_once_in_order_as_created_by() {
        let actions: Vec<atm_core::hook::HookAction> = serde_json::from_value(serde_json::json!([
            {"command":"task.move","request":{"caller_identity":"other","caller_team":"test-team","task_id":"first","target":{"to":"end"}}},
            {"command":"task.move","request":{"caller_identity":"other","caller_team":"test-team","task_id":"second","target":{"to":"end"}}},
            {"command":"task.move","request":{"caller_identity":"other","caller_team":"test-team","task_id":"third","target":{"to":"end"}}}
        ]))
        .expect("ordered actions");
        let runner = Arc::new(ScriptedCronHookRunner::default());
        runner
            .stop_replies
            .lock()
            .expect("stop queue")
            .push_back(Ok(
                CronStopReply::new(false, None, vec![]).expect("stop reply")
            ));
        runner
            .tick_replies
            .lock()
            .expect("tick queue")
            .push_back(Ok(CronHookOutcome {
                reply: CronTickReply::Handled {
                    actions: actions.clone(),
                    output: vec![],
                },
                elapsed_ms: 0,
                stderr_tail: String::new(),
            }));
        let transitions = Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
        let (cron, schedule, dispatcher, _, _) = typed_cron(runner, transitions).await;

        assert_eq!(
            cron.typed_engine.run_one(&cron, &schedule).await,
            CronRunTransition::Success {
                outcome: CronSuccess::Actions { count: 3 },
            }
        );
        let calls = dispatcher.calls.lock().expect("dispatch calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].actions, actions);
        assert_eq!(calls[0].spec.default_as.as_str(), TEST_SENDER);
        assert_eq!(
            calls[0].cron_permit,
            Some((schedule.id, schedule.generation))
        );
        assert_eq!(calls[0].spec.deadline, None);
        assert!(!calls[0].spec.dry_run);
    }
}

#[cfg(test)]
mod error_failure_tests {
    use super::{CronFailureKind, error_failure};

    #[test]
    fn cron_failure_diagnostic_keeps_rendered_recovery_text() {
        let error = atm_error::atm_daemon_unavailable_default("cron worker stopped");
        let failure = error_failure(CronFailureKind::ActionFailed, &error);

        assert_eq!(
            failure.detail.as_str(),
            "cron worker stopped Recovery: Ensure atm-daemon binary is installed, then restore the single local daemon to a healthy serving state and retry."
        );
    }
}
