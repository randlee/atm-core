//! The one production hook-action dispatcher.
//!
//! [`UnhookedRouter`] runs each hook action through the router with no task
//! filter installed, so an action never re-enters the chain that produced it
//! (ANC-008). Every action is checked before the first one runs.

use std::time::Instant;

use async_trait::async_trait;
use atm_core::api::{AuthenticatedIngress, RequestDeadline};
use atm_core::boundary::{
    DispatchSpec, DispatchedAction, HookActionDispatcher, SERVER_REQUEST_BUDGET, sealed,
};
use atm_core::error::AtmError;
use atm_core::hook::{HookAction, HookActionCommand};
use atm_core::protocol::next_request_id;

use crate::CanonicalWriteHandler;
use crate::hook_filter::elapsed_ms;
use crate::storage_and_nudge_router::StorageAndNudgeRouter;

/// A router clone with no task filter; built only by `StorageAndNudgeRouter::unhooked`.
pub struct UnhookedRouter {
    router: StorageAndNudgeRouter,
    #[cfg(test)]
    deadline_probe: Option<DeadlineProbe>,
}

fn cron_action_identity<'a>(
    action: &'a HookAction,
    spec: &'a DispatchSpec,
) -> Result<(&'a atm_core::types::AgentName, bool), AtmError> {
    if action.from.is_some() && action.run_as.is_some() {
        return Err(AtmError::hook_malformed(
            "cron action cannot combine from and as",
        ));
    }
    if action.from.is_some() {
        if action.command != HookActionCommand::Send {
            return Err(AtmError::hook_malformed(
                "from is only supported by cron send",
            ));
        }
        action.validate_cron_from(&spec.team, &spec.default_as)?;
        return Ok((&spec.default_as, false));
    }
    if let Some(identity) = &action.run_as {
        if action.command == HookActionCommand::Send && identity != &spec.default_as {
            return Err(AtmError::hook_malformed(
                "cron as must name the schedule creator",
            ));
        }
        return Ok((identity, false));
    }
    Ok((&spec.default_as, action.command == HookActionCommand::Send))
}

#[cfg(test)]
struct DeadlineProbe {
    now: std::sync::Arc<dyn Fn() -> Instant + Send + Sync>,
    deadlines: std::sync::Arc<std::sync::Mutex<Vec<RequestDeadline>>>,
}

impl UnhookedRouter {
    pub(crate) fn new(router: StorageAndNudgeRouter) -> Self {
        Self {
            router,
            #[cfg(test)]
            deadline_probe: None,
        }
    }

    #[cfg(test)]
    fn with_deadline_probe(
        router: StorageAndNudgeRouter,
        now: std::sync::Arc<dyn Fn() -> Instant + Send + Sync>,
        deadlines: std::sync::Arc<std::sync::Mutex<Vec<RequestDeadline>>>,
    ) -> Self {
        Self {
            router,
            deadline_probe: Some(DeadlineProbe { now, deadlines }),
        }
    }

    fn action_deadline(&self, spec: &DispatchSpec) -> RequestDeadline {
        let Some(deadline) = spec.deadline else {
            #[cfg(test)]
            let now = self
                .deadline_probe
                .as_ref()
                .map_or_else(Instant::now, |probe| (probe.now)());
            #[cfg(not(test))]
            let now = Instant::now();
            return RequestDeadline::after_at(now, SERVER_REQUEST_BUDGET);
        };
        deadline
    }

    #[cfg(test)]
    fn record_deadline(&self, deadline: RequestDeadline) {
        if let Some(probe) = &self.deadline_probe {
            probe
                .deadlines
                .lock()
                .expect("deadline probe mutex poisoned")
                .push(deadline);
        }
    }
}

impl sealed::Sealed for UnhookedRouter {}

#[async_trait]
impl HookActionDispatcher for UnhookedRouter {
    async fn dispatch_actions(
        &self,
        spec: DispatchSpec,
        actions: Vec<HookAction>,
    ) -> Result<Vec<DispatchedAction>, AtmError> {
        let mut requests = Vec::with_capacity(actions.len());
        for action in &actions {
            if action.from.is_some() {
                return Err(AtmError::hook_malformed(
                    "from is only supported by cron actions",
                ));
            }
            let request = action.into_api_request(&spec.team, &spec.default_as)?;
            let identity = action.run_as.as_ref().unwrap_or(&spec.default_as);
            self.router
                .check_roster_member(&spec.team, identity)
                .map_err(|_| {
                    AtmError::hook_malformed(&format!(
                        "action {}: run_as {identity} is not on the roster",
                        action.command
                    ))
                })?;
            requests.push((action.command, identity.clone(), request));
        }
        if spec.dry_run {
            return Ok(Vec::new());
        }
        let total = requests.len();
        let mut done = Vec::with_capacity(total);
        for (index, (command, run_as, request)) in requests.into_iter().enumerate() {
            let deadline = self.action_deadline(&spec);
            #[cfg(test)]
            self.record_deadline(deadline);
            let started = Instant::now();
            let result = self
                .router
                .dispatch_with_request_id(
                    request,
                    AuthenticatedIngress::Local,
                    deadline,
                    next_request_id(),
                )
                .await;
            log_action(&spec, command, &run_as, result.is_ok(), started);
            let response = result.map_err(|error| {
                error.with_context(format!(
                    "hook action {}/{total} ({command}) failed after {index} committed",
                    index + 1
                ))
            })?;
            done.push(DispatchedAction { command, response });
        }
        Ok(done)
    }

    async fn dispatch_cron_actions(
        &self,
        spec: DispatchSpec,
        permit: atm_core::boundary::CronRunPermit,
        actions: Vec<HookAction>,
    ) -> Result<Vec<DispatchedAction>, AtmError> {
        let mut requests = Vec::with_capacity(actions.len());
        for action in &actions {
            let (identity, cron_sender) = cron_action_identity(action, &spec)?;
            let request = action.into_cron_api_request(&spec.team, identity)?;
            self.router
                .check_roster_member(&spec.team, identity)
                .map_err(|_| {
                    AtmError::hook_malformed(&format!(
                        "action {}: run_as {identity} is not on the roster",
                        action.command
                    ))
                })?;
            requests.push((action.command, identity.clone(), request, cron_sender));
        }
        // Validate the permit before a dry-run reports a valid action set.
        let initial_deadline = self.action_deadline(&spec);
        self.router
            .admit_cron_run_permit(&permit, &spec.team, &spec.phase, initial_deadline)
            .await?;
        if spec.dry_run {
            return Ok(Vec::new());
        }
        let total = requests.len();
        let mut done = Vec::with_capacity(total);
        for (index, (command, run_as, request, cron_sender)) in requests.into_iter().enumerate() {
            let deadline = self.action_deadline(&spec);
            #[cfg(test)]
            self.record_deadline(deadline);
            let started = Instant::now();
            let result = self
                .router
                .dispatch_with_cron_permit(
                    request,
                    AuthenticatedIngress::Local,
                    deadline,
                    next_request_id(),
                    crate::storage_and_nudge_router::CronPermitContext {
                        permit: &permit,
                        team: &spec.team,
                        phase: &spec.phase,
                        cron_sender,
                    },
                )
                .await;
            log_action(&spec, command, &run_as, result.is_ok(), started);
            let response = result.map_err(|error| {
                error.with_context(format!(
                    "cron action {}/{total} ({command}) failed after {index} committed",
                    index + 1
                ))
            })?;
            done.push(DispatchedAction { command, response });
        }
        Ok(done)
    }
}

/// One ADR-067 `action` entry per dispatched action.
fn log_action(
    spec: &DispatchSpec,
    command: HookActionCommand,
    run_as: &impl std::fmt::Display,
    ok: bool,
    started: Instant,
) {
    tracing::info!(
        subsystem = "atm_hook",
        action = "action",
        team = %spec.team,
        phase = %spec.phase,
        hook = %spec.hook,
        action_command = command.as_str(),
        run_as = %run_as,
        outcome = if ok { "action_ok" } else { "action_err" },
        elapsed_ms = elapsed_ms(started),
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, Once, OnceLock};
    use std::thread::ThreadId;
    use std::time::Instant;

    use atm_core::api::RequestDeadline;
    use atm_core::boundary::{
        DispatchSpec, HookActionDispatcher, TaskAssign, TaskCallCtx, TaskClose, TaskCommands,
    };
    use atm_core::error::{AtmError, AtmErrorCode};
    use atm_core::hook::{HookAction, HookActionCommand, HookActionsResponse, HookReply};
    use atm_core::protocol::ResponseEnvelope;
    use atm_core::send::WriteRequest;
    use atm_runtime_test_support::InMemoryHookRegistrationStore;

    use crate::hook_chains::ChainTracker;
    use crate::hook_filter::test_support::{
        agent, ctx, deadline, handled_action, hook, phase, reply, team,
    };
    use crate::hook_filter::{ActiveHookSnapshot, HookedTaskCommands};
    use crate::storage_and_nudge_router::StorageAndNudgeRouter;
    use crate::storage_and_nudge_router::tests::{
        Fixture, fixture, task_write_request, write_request,
    };
    use crate::task_commands::NormalTaskCommands;
    use atm_core::boundary::HookRunner;
    use atm_core::boundary::TaskCloseOutcome;
    use atm_core::boundary::TaskOp;

    fn spec(deadline: RequestDeadline, dry_run: bool) -> DispatchSpec {
        DispatchSpec {
            hook: hook("task.assign"),
            team: team(),
            phase: phase("bk"),
            default_as: agent("sender"),
            deadline: Some(deadline),
            dry_run,
        }
    }

    #[test]
    fn cron_sender_precedence_and_refusals_are_checked_before_dispatch() {
        let spec = spec(deadline(), false);
        let mut action = HookAction {
            command: HookActionCommand::Send,
            run_as: None,
            from: None,
            request: serde_json::json!({}),
        };
        assert_eq!(
            super::cron_action_identity(&action, &spec).unwrap(),
            (&spec.default_as, true)
        );
        action.run_as = Some(spec.default_as.clone());
        assert_eq!(
            super::cron_action_identity(&action, &spec).unwrap(),
            (&spec.default_as, false)
        );
        action.run_as = None;
        action.from = Some(format!("{}@{}", spec.default_as, spec.team));
        assert_eq!(
            super::cron_action_identity(&action, &spec).unwrap(),
            (&spec.default_as, false)
        );
        action.run_as = Some(spec.default_as.clone());
        assert!(super::cron_action_identity(&action, &spec).is_err());
        action.run_as = None;
        for from in [
            "sender@other-team",
            "other@test-team",
            "cron@tool",
            "sender",
            "sender@test-team.rand-m4",
        ] {
            action.from = Some(from.into());
            assert!(
                super::cron_action_identity(&action, &spec).is_err(),
                "{from}"
            );
        }
        action.from = None;
        action.run_as = Some(agent("other"));
        assert!(super::cron_action_identity(&action, &spec).is_err());
        action.run_as = None;
        action.from = Some(format!("{}@{}", spec.default_as, spec.team));
        action.command = HookActionCommand::TaskAssign;
        assert!(super::cron_action_identity(&action, &spec).is_err());
        action.from = None;
        action.run_as = Some(agent("other"));
        assert_eq!(
            super::cron_action_identity(&action, &spec)
                .unwrap()
                .0
                .as_str(),
            "other"
        );
        action.run_as = None;
        let mut tool_spec = spec.clone();
        tool_spec.team = "tool".parse().unwrap();
        action.command = HookActionCommand::Send;
        action.from = Some("sender@tool".into());
        assert!(super::cron_action_identity(&action, &tool_spec).is_err());
    }

    fn no_deadline_spec(dry_run: bool) -> DispatchSpec {
        let mut spec = spec(deadline(), dry_run);
        spec.deadline = None;
        spec
    }

    /// The hooked caller is a roster member, as the filter's `default_as` requires.
    fn sender_ctx() -> TaskCallCtx {
        TaskCallCtx {
            caller_identity: agent("sender"),
            ..ctx(deadline())
        }
    }

    /// A task assign addressed off the roster, so the write fails at dispatch.
    fn unroutable_assign(fixture: &Fixture, task: &str) -> HookAction {
        let mut request = assign_request(fixture, task);
        request.to = Some("ghost@test-team".parse().expect("address"));
        HookAction {
            command: HookActionCommand::TaskAssign,
            run_as: None,
            from: None,
            request: serde_json::to_value(request).expect("json"),
        }
    }

    fn send_request(fixture: &Fixture) -> WriteRequest {
        write_request(fixture.home_dir.clone(), fixture.current_dir.clone())
    }

    fn assign_request(fixture: &Fixture, task: &str) -> WriteRequest {
        task_write_request(fixture, task)
    }

    fn assign_action(fixture: &Fixture, task: &str, run_as: Option<&str>) -> HookAction {
        HookAction {
            command: HookActionCommand::TaskAssign,
            run_as: run_as.map(agent),
            from: None,
            request: serde_json::to_value(assign_request(fixture, task)).expect("json"),
        }
    }

    fn close_request(fixture: &Fixture, task: &str) -> WriteRequest {
        let mut request = task_write_request(fixture, task);
        request.task_op = Some(TaskOp::Close {
            outcome: TaskCloseOutcome::Completed,
            reason: None,
        });
        request
    }

    /// The real filter over the router, with the production action dispatcher.
    fn hooked(
        router: &StorageAndNudgeRouter,
        store: &Arc<InMemoryHookRegistrationStore>,
        runner: Arc<dyn HookRunner>,
    ) -> HookedTaskCommands<super::UnhookedRouter> {
        let snapshot = Arc::new(ActiveHookSnapshot::load(store.clone()).expect("snapshot"));
        HookedTaskCommands::new(
            Arc::new(NormalTaskCommands::new(router.clone())),
            Arc::new(router.unhooked()),
            snapshot,
            runner,
            Arc::new(ChainTracker::new()),
            router.control_path_sync_bridge.clone(),
        )
    }

    #[tokio::test]
    async fn send_action_persists_a_message() {
        let fixture = fixture(true, None, None);
        let action = handled_action(HookActionCommand::Send, &send_request(&fixture));
        let done = fixture
            .router
            .unhooked()
            .dispatch_actions(spec(deadline(), false), vec![action])
            .await
            .expect("send action");
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].command, HookActionCommand::Send);
        assert!(matches!(
            done[0].response.clone().into_inner(),
            ResponseEnvelope::Send(_)
        ));
    }

    #[tokio::test]
    async fn dry_run_handled_reply_dispatches_nothing() {
        let fixture = fixture(true, None, None);
        let action = handled_action(HookActionCommand::Send, &send_request(&fixture));
        let done = fixture
            .router
            .unhooked()
            .dispatch_actions(spec(deadline(), true), vec![action])
            .await
            .expect("dry run");
        assert!(done.is_empty());
    }

    #[tokio::test]
    async fn two_assign_actions_land_in_order_with_as_actor() {
        let fixture = fixture(true, None, None);
        let actions = vec![
            assign_action(&fixture, "T-ORDER-A", None),
            assign_action(&fixture, "T-ORDER-B", Some("third")),
        ];
        let done = fixture
            .router
            .unhooked()
            .dispatch_actions(spec(deadline(), false), actions)
            .await
            .expect("assign actions");
        let commands: Vec<HookActionCommand> = done.iter().map(|action| action.command).collect();
        assert_eq!(
            commands,
            vec![HookActionCommand::TaskAssign, HookActionCommand::TaskAssign,]
        );
        for task in ["T-ORDER-A", "T-ORDER-B"] {
            let row = fixture
                .task_store
                .load_task(&team(), &task.parse().expect("task id"))
                .expect("load task");
            assert!(row.is_some(), "{task} was not committed");
        }
    }

    #[tokio::test]
    async fn no_deadline_dispatches_each_action_with_its_own_server_budget() {
        let fixture = fixture(true, None, None);
        let start = Instant::now();
        let call = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let now = {
            let call = Arc::clone(&call);
            Arc::new(move || {
                let offset = call.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                start + std::time::Duration::from_secs(offset as u64)
            })
        };
        let deadlines = Arc::new(Mutex::new(Vec::new()));
        let router = super::UnhookedRouter::with_deadline_probe(
            fixture.router.clone(),
            now,
            Arc::clone(&deadlines),
        );
        let actions = vec![
            assign_action(&fixture, "T-NONE-DEADLINE-A", None),
            assign_action(&fixture, "T-NONE-DEADLINE-B", None),
        ];
        let done = router
            .dispatch_actions(no_deadline_spec(false), actions)
            .await
            .expect("each action receives a server-budget deadline");

        assert_eq!(done.len(), 2);
        let deadlines = deadlines.lock().expect("deadline probe mutex poisoned");
        assert_eq!(deadlines.len(), 2);
        assert_eq!(
            deadlines[0].remaining_ms_at(start),
            atm_core::boundary::SERVER_REQUEST_BUDGET.as_millis() as u64
        );
        assert_eq!(
            deadlines[1].remaining_ms_at(start),
            atm_core::boundary::SERVER_REQUEST_BUDGET.as_millis() as u64 + 1_000
        );
    }

    #[tokio::test]
    async fn trigger_hook_action_propagates_invalid_delay() {
        let fixture = fixture(true, None, None);
        fixture
            .router
            .install_cron_scheduler(Arc::new(
                atm_core::boundary::RecordingCronScheduler::default(),
            ))
            .unwrap();
        for delay in [
            serde_json::json!(-1),
            serde_json::json!(61),
            serde_json::from_str::<serde_json::Value>("18446744073709551616").unwrap(),
        ] {
            let action = HookAction {
                command: HookActionCommand::CronTrigger,
                run_as: None,
                from: None,
                request: serde_json::json!({"phase":"bk", "delay_secs":delay}),
            };
            let error = fixture
                .router
                .unhooked()
                .dispatch_actions(spec(deadline(), false), vec![action])
                .await
                .expect_err("invalid trigger delay");
            assert_eq!(error.code(), AtmErrorCode::CronTriggerDelayInvalid);
        }
    }

    #[tokio::test]
    async fn failed_close_prevents_following_trigger() {
        let fixture = fixture(true, None, None);
        let scheduler = Arc::new(atm_core::boundary::RecordingCronScheduler::default());
        fixture
            .router
            .install_cron_scheduler(scheduler.clone())
            .unwrap();
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.close", "bk", 1);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        let close = close_request(&fixture, "T-NOT-FOUND");
        reply(
            &runner,
            HookReply::Handled(vec![
                handled_action(HookActionCommand::TaskClose, &close),
                HookAction {
                    command: HookActionCommand::CronTrigger,
                    run_as: None,
                    from: None,
                    request: serde_json::json!({"phase":"bk", "delay_secs":0}),
                },
            ]),
        );
        let commands = hooked(&fixture.router, &store, runner);
        commands
            .close(TaskClose(Box::new(close)), &sender_ctx())
            .await
            .expect_err("close must fail");
        assert!(scheduler.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn matching_close_is_committed_before_zero_delay_trigger() {
        use atm_core::test_support::{HANG_GUARD, TaskState};

        let fixture = fixture(true, None, None);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let scheduler = Arc::new(atm_core::boundary::RecordingCronScheduler::default());
        let task_store = Arc::clone(&fixture.task_store);
        let observations = Arc::clone(&observed);
        *scheduler.trigger_observer.lock().unwrap() = Some(Box::new(move |delay| {
            let state = task_store
                .load_task(&team(), &"T-ORDER-CLOSE".parse().unwrap())
                .expect("load task at trigger")
                .expect("task exists at trigger")
                .state;
            observations.lock().unwrap().push((state, delay.seconds()));
        }));
        fixture
            .router
            .install_cron_scheduler(scheduler.clone())
            .unwrap();
        let long_deadline = || RequestDeadline::after(HANG_GUARD);
        tokio::time::timeout(HANG_GUARD, async {
            fixture
                .router
                .unhooked()
                .dispatch_actions(
                    spec(long_deadline(), false),
                    vec![assign_action(&fixture, "T-ORDER-CLOSE", None)],
                )
                .await
                .expect("assign task");

            let store = Arc::new(InMemoryHookRegistrationStore::default());
            crate::hook_filter::test_support::register(&store, "task.close", "bk", 1);
            let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
            let close = close_request(&fixture, "T-ORDER-CLOSE");
            reply(
                &runner,
                HookReply::Handled(vec![
                    handled_action(HookActionCommand::TaskClose, &close),
                    HookAction {
                        command: HookActionCommand::CronTrigger,
                        run_as: None,
                        from: None,
                        request: serde_json::json!({"phase":"bk", "delay_secs":0}),
                    },
                ]),
            );
            let commands = hooked(&fixture.router, &store, runner);
            let context = TaskCallCtx {
                caller_identity: agent("sender"),
                ..ctx(long_deadline())
            };
            commands
                .close(TaskClose(Box::new(close)), &context)
                .await
                .expect("hooked close");
        })
        .await
        .expect("hang guard: assign or close did not finish");
        assert_eq!(
            *observed.lock().unwrap(),
            vec![(TaskState::Complete(TaskCloseOutcome::Completed), 0)]
        );
        assert_eq!(*scheduler.calls.lock().unwrap(), vec!["trigger"]);
    }

    #[tokio::test]
    async fn task_close_hook_returning_send_only_returns_hook_actions() {
        let fixture = fixture(true, None, None);
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.close", "bk", 1);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        reply(
            &runner,
            HookReply::Handled(vec![handled_action(
                HookActionCommand::Send,
                &send_request(&fixture),
            )]),
        );
        let commands = hooked(&fixture.router, &store, runner.clone());
        let response = commands
            .close(
                TaskClose(Box::new(close_request(&fixture, "T-CLOSE-SEND"))),
                &sender_ctx(),
            )
            .await
            .expect("close through hook");
        let http = crate::message_handler::map_api_response(response.clone())
            .expect("http response for hook actions");
        assert_eq!(http.status(), axum::http::StatusCode::OK);
        assert_eq!(
            http.headers()
                .get("x-atm-hook-actions")
                .and_then(|value| value.to_str().ok()),
            Some("1")
        );
        match response.into_inner() {
            ResponseEnvelope::HookActions(HookActionsResponse { dispatched }) => {
                assert_eq!(dispatched, 1);
            }
            other => panic!("expected HookActions, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn handled_returns_last_action_response_for_hooked_command() {
        let fixture = fixture(true, None, None);
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.assign", "bk", 1);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        reply(
            &runner,
            HookReply::Handled(vec![
                handled_action(HookActionCommand::Send, &send_request(&fixture)),
                assign_action(&fixture, "T-LAST", None),
            ]),
        );
        let commands = hooked(&fixture.router, &store, runner.clone());
        let response = commands
            .assign(
                TaskAssign(Box::new(assign_request(&fixture, "T-LAST-HOOKED"))),
                &sender_ctx(),
            )
            .await
            .expect("assign through hook");
        assert!(
            matches!(response.into_inner(), ResponseEnvelope::Send(_)),
            "the last task.assign action response is returned"
        );
    }

    #[tokio::test]
    async fn second_action_failure_keeps_first_action_committed() {
        let fixture = fixture(true, None, None);
        let actions = vec![
            assign_action(&fixture, "T-KEEP", None),
            unroutable_assign(&fixture, "T-KEEP-2"),
        ];
        let error = fixture
            .router
            .unhooked()
            .dispatch_actions(spec(deadline(), false), actions)
            .await
            .expect_err("the unroutable assign must fail");
        assert!(
            error
                .message()
                .starts_with("hook action 2/2 (task.assign) failed after 1 committed: "),
            "unexpected message: {}",
            error.message()
        );
        let row = fixture
            .task_store
            .load_task(&team(), &"T-KEEP".parse().expect("task id"))
            .expect("load task");
        assert!(row.is_some(), "the first action stays committed");
    }

    #[tokio::test]
    async fn action_for_another_team_is_malformed_and_runs_nothing() {
        let fixture = fixture(true, None, None);
        let mut other_team = assign_request(&fixture, "T-OTHER-TEAM");
        other_team.caller_team = "other-team".parse().expect("team");
        let actions = vec![
            assign_action(&fixture, "T-NOT-RUN", None),
            HookAction {
                command: HookActionCommand::TaskAssign,
                run_as: None,
                from: None,
                request: serde_json::to_value(other_team).expect("json"),
            },
        ];
        let error = fixture
            .router
            .unhooked()
            .dispatch_actions(spec(deadline(), false), actions)
            .await
            .expect_err("another team is refused");
        assert_eq!(error.code(), AtmErrorCode::HookMalformed);
        assert!(
            fixture
                .task_store
                .load_task(&team(), &"T-NOT-RUN".parse().expect("task id"))
                .expect("load task")
                .is_none(),
            "validation runs before the first action"
        );
    }

    #[tokio::test]
    async fn action_as_off_roster_is_malformed_and_runs_nothing() {
        let fixture = fixture(true, None, None);
        let actions = vec![assign_action(&fixture, "T-OFF-ROSTER", Some("stranger"))];
        let error = fixture
            .router
            .unhooked()
            .dispatch_actions(spec(deadline(), false), actions)
            .await
            .expect_err("off-roster run_as is refused");
        assert_eq!(error.code(), AtmErrorCode::HookMalformed);
        assert!(
            fixture
                .task_store
                .load_task(&team(), &"T-OFF-ROSTER".parse().expect("task id"))
                .expect("load task")
                .is_none()
        );
    }

    #[test]
    fn hook_register_action_is_malformed() {
        let error = HookReply::parse(
            br#"{"result":"handled","atm-action":[{"command":"hook.register","request":{}}]}"#,
        )
        .expect_err("hook.register is not an action");
        assert_eq!(error.code(), AtmErrorCode::HookMalformed);
    }

    #[tokio::test]
    async fn action_of_the_hooked_command_does_not_reenter_the_filter() {
        let fixture = fixture(true, None, None);
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.assign", "bk", 1);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        reply(
            &runner,
            HookReply::Handled(vec![assign_action(&fixture, "T-REENTER", None)]),
        );
        let commands = hooked(&fixture.router, &store, runner.clone());
        commands
            .assign(
                TaskAssign(Box::new(assign_request(&fixture, "T-OUTER"))),
                &sender_ctx(),
            )
            .await
            .expect("hooked assign");
        assert_eq!(
            runner.calls.lock().expect("calls").len(),
            1,
            "the action re-entered the filter"
        );
    }

    #[tokio::test]
    async fn action_body_identical_to_cli_body_gives_the_cli_result() {
        let fixture = fixture(true, None, None);
        let request = send_request(&fixture);
        let via_action = fixture
            .router
            .unhooked()
            .dispatch_actions(
                spec(deadline(), false),
                vec![handled_action(HookActionCommand::Send, &request)],
            )
            .await
            .expect("action send");
        let direct = fixture
            .router
            .clone()
            .dispatch(
                atm_core::api::ApiRequest::Write(Box::new(request)),
                atm_core::api::AuthenticatedIngress::Local,
                deadline(),
            )
            .await
            .expect("direct send");
        let via_action_outcome = match via_action[0].response.clone().into_inner() {
            ResponseEnvelope::Send(atm_core::protocol::SendResponseEnvelope::Sent(outcome)) => {
                outcome
            }
            response => panic!("hook action send returned {response:?}"),
        };
        let direct_outcome = match direct.into_inner() {
            ResponseEnvelope::Send(atm_core::protocol::SendResponseEnvelope::Sent(outcome)) => {
                outcome
            }
            response => panic!("direct CLI send returned {response:?}"),
        };

        // Each execution creates its own message identity. Compare every actual
        // payload value and retain the distinct IDs instead of erasing all leaves.
        assert_ne!(via_action_outcome.message_id, direct_outcome.message_id);
        assert_eq!(via_action_outcome.action, direct_outcome.action);
        assert_eq!(via_action_outcome.team, direct_outcome.team);
        assert_eq!(via_action_outcome.agent, direct_outcome.agent);
        assert_eq!(via_action_outcome.sender, direct_outcome.sender);
        assert_eq!(via_action_outcome.outcome, direct_outcome.outcome);
        assert_eq!(via_action_outcome.requires_ack, direct_outcome.requires_ack);
        assert_eq!(via_action_outcome.task_id, direct_outcome.task_id);
        assert_eq!(
            via_action_outcome.task_complete,
            direct_outcome.task_complete
        );
        assert_eq!(
            via_action_outcome.already_closed,
            direct_outcome.already_closed
        );
        assert_eq!(via_action_outcome.summary, direct_outcome.summary);
        assert_eq!(via_action_outcome.message, direct_outcome.message);
        assert_eq!(via_action_outcome.warnings, direct_outcome.warnings);
        assert_eq!(via_action_outcome.dry_run, direct_outcome.dry_run);
    }

    type CapturedEvents = Arc<std::sync::Mutex<Vec<Vec<(String, String)>>>>;

    /// The event sinks registered by the tracing-capture tests, keyed by their
    /// test thread. The process-global layer consults this registry for every
    /// event and records only into the matching test's sink.
    static CAPTURE_SINKS: OnceLock<Mutex<HashMap<ThreadId, CapturedEvents>>> = OnceLock::new();
    static CAPTURE_SUBSCRIBER: Once = Once::new();

    /// Captures the ADR-067 entries produced by one registered test thread.
    #[derive(Clone)]
    struct Captured(CapturedEvents);

    struct CaptureRegistration {
        captured: Captured,
        thread: ThreadId,
    }

    impl CaptureRegistration {
        fn new() -> Self {
            install_capture_subscriber();
            let captured = Captured(Arc::new(Mutex::new(Vec::new())));
            let thread = std::thread::current().id();
            assert!(
                capture_sinks()
                    .lock()
                    .expect("capture sinks")
                    .insert(thread, captured.0.clone())
                    .is_none(),
                "test thread already has a capture sink"
            );
            Self { captured, thread }
        }

        fn captured(&self) -> &Captured {
            &self.captured
        }
    }

    impl Drop for CaptureRegistration {
        fn drop(&mut self) {
            let removed = capture_sinks()
                .lock()
                .expect("capture sinks")
                .remove(&self.thread)
                .expect("test capture sink");
            assert!(Arc::ptr_eq(&removed, &self.captured.0));
        }
    }

    fn capture_sinks() -> &'static Mutex<HashMap<ThreadId, CapturedEvents>> {
        CAPTURE_SINKS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn install_capture_subscriber() {
        CAPTURE_SUBSCRIBER.call_once(|| {
            tracing::subscriber::set_global_default(
                tracing_subscriber::layer::SubscriberExt::with(
                    tracing_subscriber::Registry::default(),
                    Capture,
                ),
            )
            .expect("install process-global capture subscriber");
        });
    }

    #[derive(Default)]
    struct FieldPairs(Vec<(String, String)>);

    impl tracing::field::Visit for FieldPairs {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push((field.name().to_owned(), value.to_owned()));
        }
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.push((field.name().to_owned(), value.to_string()));
        }
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    struct Capture;

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
        fn register_callsite(
            &self,
            _metadata: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::always()
        }

        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let Some(sink) = capture_sinks()
                .lock()
                .expect("capture sinks")
                .get(&std::thread::current().id())
                .cloned()
            else {
                return;
            };
            let mut fields = FieldPairs::default();
            event.record(&mut fields);
            sink.lock().expect("captured log").push(fields.0);
        }
    }

    /// The `atm_hook` entries as sorted field pairs, timing excluded, in emission order.
    fn hook_entries(captured: &Captured) -> Vec<Vec<(String, String)>> {
        let events = captured.0.lock().expect("captured log");
        events
            .iter()
            .filter(|fields| {
                fields
                    .iter()
                    .any(|(k, v)| k == "subsystem" && v == "atm_hook")
            })
            .map(|fields| {
                let mut pairs: Vec<(String, String)> = fields
                    .iter()
                    .filter(|(k, _)| k != "elapsed_ms")
                    .cloned()
                    .collect();
                pairs.sort();
                pairs
            })
            .collect()
    }

    /// One expected `atm_hook` entry as sorted field pairs.
    fn entry(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        pairs.sort();
        pairs
    }

    /// The expected `run` entry for `task.assign` in team `test-team`, called by `sender`.
    fn run_entry(phase: &str, action_count: &str, outcome: &str) -> Vec<(String, String)> {
        entry(&[
            ("subsystem", "atm_hook"),
            ("action", "run"),
            ("team", "test-team"),
            ("phase", phase),
            ("hook", "task.assign"),
            ("caller", "sender"),
            ("action_count", action_count),
            ("outcome", outcome),
        ])
    }

    /// The expected `action` entry in phase `bk`, run as `sender` (the caller, with no `run_as`).
    fn action_entry(outcome: &str) -> Vec<(String, String)> {
        entry(&[
            ("subsystem", "atm_hook"),
            ("action", "action"),
            ("team", "test-team"),
            ("phase", "bk"),
            ("hook", "task.assign"),
            ("action_command", "task.assign"),
            ("run_as", "sender"),
            ("outcome", outcome),
        ])
    }

    #[tokio::test]
    async fn two_action_run_logs_one_run_and_two_action_entries() {
        let capture = CaptureRegistration::new();
        let fixture = fixture(true, None, None);
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.assign", "bk", 1);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        reply(
            &runner,
            HookReply::Handled(vec![
                assign_action(&fixture, "T-LOG-A", None),
                assign_action(&fixture, "T-LOG-B", None),
            ]),
        );
        let commands = hooked(&fixture.router, &store, runner.clone());

        commands
            .assign(
                TaskAssign(Box::new(task_write_request(&fixture, "T-LOG-IN"))),
                &sender_ctx(),
            )
            .await
            .expect("hooked assign");

        assert_eq!(
            hook_entries(capture.captured()),
            vec![
                run_entry("bk", "2", "actions"),
                action_entry("action_ok"),
                action_entry("action_ok"),
            ]
        );
    }

    #[tokio::test]
    async fn two_phase_chain_logs_not_applicable_then_actions() {
        let capture = CaptureRegistration::new();
        let fixture = fixture(true, None, None);
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.assign", "bj", 1);
        crate::hook_filter::test_support::register(&store, "task.assign", "bk", 2);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        reply(&runner, HookReply::NotApplicable);
        reply(
            &runner,
            HookReply::Handled(vec![
                assign_action(&fixture, "T-CHAIN-A", None),
                assign_action(&fixture, "T-CHAIN-B", None),
            ]),
        );
        let commands = hooked(&fixture.router, &store, runner.clone());

        commands
            .assign(
                TaskAssign(Box::new(task_write_request(&fixture, "T-CHAIN-IN"))),
                &sender_ctx(),
            )
            .await
            .expect("hooked assign");

        assert_eq!(
            hook_entries(capture.captured()),
            vec![
                run_entry("bj", "0", "not_applicable"),
                run_entry("bk", "2", "actions"),
                action_entry("action_ok"),
                action_entry("action_ok"),
            ]
        );
    }

    #[tokio::test]
    async fn runner_timeout_logs_a_timeout_run_and_no_action_entries() {
        let capture = CaptureRegistration::new();
        let fixture = fixture(true, None, None);
        let store = Arc::new(InMemoryHookRegistrationStore::default());
        crate::hook_filter::test_support::register(&store, "task.assign", "bk", 1);
        let runner = Arc::new(atm_core::boundary::DummyHookRunner::default());
        runner
            .replies
            .lock()
            .expect("replies")
            .push_back(Err(AtmError::hook_timeout(
                &crate::hook_filter::test_support::phase("bk"),
                "hook exceeded its deadline",
            )));
        let commands = hooked(&fixture.router, &store, runner.clone());

        let Err(error) = commands
            .assign(
                TaskAssign(Box::new(task_write_request(&fixture, "T-TIMEOUT-IN"))),
                &sender_ctx(),
            )
            .await
        else {
            panic!("a runner timeout fails the hooked assign");
        };

        assert_eq!(error.code(), AtmErrorCode::HookTimeout);
        assert_eq!(
            hook_entries(capture.captured()),
            vec![run_entry("bk", "0", "timeout")]
        );
    }
}
