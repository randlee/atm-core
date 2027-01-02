#![cfg(test)]

use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use atm_core::{
    LocalServiceRuntime,
    api::{ApiRequest, ApiResponse, AuthenticatedIngress, RequestDeadline},
    boundary::{
        CronScheduler, CronStartSpec, HookRegistration, HookRegistrationStore, HookRunner, PhaseId,
        StopCondition,
    },
    hook::{CronListQuery, CronStartRequest, HookListQuery, HookRegisterRequest},
    observability::NullObservability,
    protocol::ResponseEnvelope,
    test_support::{TEST_RECIPIENT, TEST_SENDER, TEST_TEAM},
};
use atm_cron::{AtmCron, AtmCronDeps, AtmCronTestAccess, Clock, ManualClock, SeqJitter};
use atm_http_runtime::{
    CanonicalWriteHandler, PeerPoolConfig, RuntimeHealth, StorageAndNudgeRouter, UnhookedRouter,
};
use atm_runtime::RuntimeAssembly;
use atm_runtime_test_support::{
    InMemoryCronScheduleStore, InMemoryHookRegistrationStore, open_isolated_sqlite_boundary,
};
use serde_json::{Value, json};

use crate::{
    AtmTempSweeperRuntime, DaemonLaunchIdentity, DaemonWorkers,
    cron_composition::{compose_cron, run_shutdown_steps, start_cron_worker},
    replacement_handler::{
        ReplacementHandlerConfig, SelectedPeerAdapterSelection, build_replacement_handler,
    },
};

const TEST_OTHER_PHASE: &str = "test-phase";

fn deadline() -> RequestDeadline {
    RequestDeadline::after(Duration::from_secs(60))
}
fn stop_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(60)
}
fn now() -> chrono::DateTime<chrono::Utc> {
    "2026-10-19T10:00:00Z".parse().unwrap()
}

pub(crate) struct World {
    root: tempfile::TempDir,
    runtime: LocalServiceRuntime,
    pub(crate) handler: Arc<StorageAndNudgeRouter>,
    runner: Arc<dyn HookRunner>,
    dispatcher: Arc<UnhookedRouter>,
    cron_runner: Arc<dyn atm_core::boundary::CronHookRunner>,
    lifecycle_nudge_emitter: Arc<dyn atm_core::boundary::CronLifecycleNudgeEmitter>,
    local_host: Option<atm_core::types::HostName>,
    hook_filter: Arc<atm_http_runtime::HookedTaskCommands>,
    pub(crate) workers: DaemonWorkers,
}

impl World {
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let assembly = open_isolated_sqlite_boundary(root.path())
            .unwrap()
            .for_daemon();
        Self::assemble(root, assembly).unwrap()
    }

    fn assemble(
        root: tempfile::TempDir,
        assembly: RuntimeAssembly,
    ) -> Result<Self, sc_error::Error> {
        let runtime = assembly.service_runtime.clone();
        let task_telemetry = assembly.task_telemetry.clone();
        let crate::replacement_handler::ReplacementHandler {
            handler,
            recovery_sweep,
            runner,
            dispatcher,
            cron_runner,
            lifecycle_nudge_emitter,
            local_host,
            hook_filter,
        } = build_replacement_handler(
            assembly,
            ReplacementHandlerConfig {
                observability: Arc::new(NullObservability),
                selector_factory: |_, _, _, _| {
                    crate::received_hook_selector::ReceivedHookTransports::disabled_for_test()
                },
                daemon_launch_identity: DaemonLaunchIdentity::default(),
                peer_wire_mode: atm_core::peer_wire::PeerWireMode::plaintext_test(),
                peer_adapter_selection: SelectedPeerAdapterSelection {
                    adapter: None,
                    pool_config: PeerPoolConfig::default(),
                },
                runtime_health: RuntimeHealth::default(),
                diagnostic_counters: None,
                bare_cli: Default::default(),
                herdr_config: Default::default(),
                herdr_process: Some(Arc::new(
                    atm_herdr::testing::FakeHerdrProcessAdapter::default(),
                )),
                daemon_home: root.path().into(),
                #[cfg(feature = "test-support")]
                controlled_hook_deadline: None,
            },
        )?;
        std::fs::create_dir_all(root.path().join("temp")).unwrap();
        let atm_temp_sweeper = AtmTempSweeperRuntime::start(
            root.path().join("temp"),
            atm_core::SweepConfig {
                ttl: Duration::from_secs(3600),
                interval: Duration::from_secs(3600),
            },
            Arc::new(NullObservability),
            DaemonLaunchIdentity::default(),
        );
        Ok(Self {
            root,
            runtime,
            handler,
            runner,
            dispatcher,
            cron_runner,
            lifecycle_nudge_emitter,
            local_host,
            hook_filter,
            workers: DaemonWorkers::for_process(
                task_telemetry,
                recovery_sweep,
                atm_temp_sweeper,
                None,
            ),
        })
    }

    fn cron(&self, clock: Arc<ManualClock>) -> Arc<AtmCron> {
        crate::cron_composition::compose_controlled(self.runtime_cron_composition(), clock).unwrap()
    }

    fn runtime_cron_composition(&self) -> crate::cron_composition::RuntimeCronComposition<'_> {
        crate::cron_composition::RuntimeCronComposition {
            handler: &self.handler,
            runtime: &self.runtime,
            dispatcher: self.dispatcher.clone(),
            host: self.local_host.clone(),
            cron_runner: self.cron_runner.clone(),
            lifecycle_nudge_emitter: self.lifecycle_nudge_emitter.clone(),
        }
    }

    fn deps(&self, clock: Arc<ManualClock>) -> AtmCronDeps {
        AtmCronDeps {
            store: self.runtime.cron_schedule_store().unwrap(),
            dispatcher: self.dispatcher.clone(),
            clock,
            jitter: Arc::new(SeqJitter::default()),
            host: None,
        }
    }

    fn spec(&self) -> CronStartSpec {
        CronStartSpec {
            team: TEST_TEAM.parse().unwrap(),
            phase: PhaseId::parse(TEST_TEAM).unwrap(),
            name: atm_core::boundary::CronName::parse("test").unwrap(),
            cron_expr: "0 * * * * *".into(),
            module_path: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/cron_fixture/fixture_cron.py"),
            cwd: self.root.path().into(),
            args: vec!["status".into(), "--json".into()],
            timeout_ms: 30000,
            custom: serde_json::Map::new(),
            stop: StopCondition::Hook,
            created_by: TEST_SENDER.parse().unwrap(),
        }
    }

    fn seed_roster(&self) {
        let team = TEST_TEAM.parse::<atm_core::types::TeamName>().unwrap();
        self.runtime
            .shared_roster_store_arc()
            .save_roster(&atm_storage::RosterSnapshot {
                team_name: team.clone(),
                members: [TEST_SENDER, TEST_RECIPIENT]
                    .into_iter()
                    .map(|name| atm_core::boundary::RosterEntry {
                        harness_session: None,
                        team_name: team.clone(),
                        agent_name: name.parse().unwrap(),
                        member_kind: atm_storage::RosterMemberKind::Permanent,
                        harness: atm_storage::RosterHarness::PythonGraft,
                        agent_type: Default::default(),
                        model: Default::default(),
                        recipient_pane_id: None,
                        metadata_json: Default::default(),
                    })
                    .collect(),
                refreshed_at: None,
            })
            .unwrap();
    }

    fn write(&self) -> atm_core::send::WriteRequest {
        atm_core::send::WriteRequest::new(
            self.root.path().into(),
            self.root.path().into(),
            TEST_SENDER.parse().unwrap(),
            &format!("{TEST_RECIPIENT}@{TEST_TEAM}"),
            TEST_TEAM.parse().unwrap(),
            atm_core::send::SendMessageSource::Inline("work".into()),
            None,
            false,
            Some(format!("{TEST_TEAM}-5-test").parse().unwrap()),
            false,
        )
        .unwrap()
    }

    async fn request(&self, request: ApiRequest) -> Result<ApiResponse, sc_error::Error> {
        self.request_with_deadline(request, deadline()).await
    }

    async fn request_with_deadline(
        &self,
        request: ApiRequest,
        request_deadline: RequestDeadline,
    ) -> Result<ApiResponse, sc_error::Error> {
        CanonicalWriteHandler::dispatch_with_request_id(
            self.handler.as_ref(),
            request,
            AuthenticatedIngress::Local,
            request_deadline,
            atm_core::protocol::next_request_id(),
        )
        .await
    }

    async fn shutdown(self) {
        run_shutdown_steps(
            async { Ok(()) },
            &self.handler,
            self.workers,
            stop_deadline(),
        )
        .await
        .unwrap();
    }
}

fn legacy_cron_world() -> World {
    let root = tempfile::tempdir().unwrap();
    let database_dir = root.path().join("runtime");
    std::fs::create_dir(&database_dir).unwrap();
    atm_storage_rusqlite::create_legacy_cron_table_for_test(&database_dir.join("mail.sqlite3"))
        .unwrap();
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    let world = World::assemble(root, assembly).unwrap();
    world.seed_roster();
    world
}

fn set_creator_pane(world: &World) {
    let team = TEST_TEAM.parse::<atm_core::types::TeamName>().unwrap();
    let store = world.runtime.shared_roster_store_arc();
    let mut roster = store.load_roster(&team).unwrap();
    let creator = roster
        .members
        .iter_mut()
        .find(|entry| entry.agent_name.as_str() == TEST_SENDER)
        .unwrap();
    creator.recipient_pane_id = Some(atm_core::types::PaneId::from_cli("%1").unwrap());
    store.save_roster(&roster).unwrap();
}

fn registration(root: &std::path::Path, phase: &str, hook: &str) -> HookRegistration {
    HookRegistration {
        team: TEST_TEAM.parse().unwrap(),
        phase: PhaseId::parse(phase).unwrap(),
        hook: atm_core::boundary::HookName::parse_task_hook(hook).unwrap(),
        module_path: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/hook_fixture/fixture_hook.py"),
        cwd: root.into(),
        timeout_ms: 30000,
        custom: serde_json::Map::new(),
        active: true,
        registered_by: TEST_SENDER.parse().unwrap(),
        registered_at: format!(
            "2026-10-19T00:00:{}Z",
            if phase == TEST_OTHER_PHASE {
                "00"
            } else {
                "01"
            }
        )
        .parse()
        .unwrap(),
        disabled_at: None,
    }
}

#[tokio::test]
async fn start_persists_row_with_args_and_timeout() {
    let world = World::new();
    let clock = Arc::new(ManualClock::new(now()));
    let cron = world.cron(clock);
    let spec = world.spec();
    let row = cron.start(spec.clone()).await.unwrap();
    assert_eq!(row.team, spec.team);
    assert_eq!(row.phase, spec.phase);
    assert_eq!(row.name, spec.name.as_str());
    assert_eq!(row.cron_expr, spec.cron_expr);
    assert_eq!(row.custom, spec.custom);
    assert_eq!(row.created_by, spec.created_by);
    assert_eq!(row.created_at, now().into());
    assert!(row.active);
    assert_eq!(row.args, spec.args);
    assert_eq!(row.timeout_ms, spec.timeout_ms);
    assert_eq!(row.module_path, spec.module_path);
    assert_eq!(row.cwd, spec.cwd);
    assert_eq!(row.stop, spec.stop);
    assert_eq!(row.jitter_s, 0);
    assert_eq!(
        world
            .runtime
            .cron_schedule_store()
            .unwrap()
            .list(None, None)
            .unwrap(),
        vec![row]
    );
    world.shutdown().await;
}

#[tokio::test]
async fn list_shows_last_run_and_outcome_after_transition() {
    guarded_cron_test("list_shows_last_run_and_outcome_after_transition", async {
        let world = World::new();
        let cron = world.cron(Arc::new(ManualClock::new(now())));
        let row = cron.start(world.spec()).await.unwrap();
        world
            .runtime
            .cron_transition_store()
            .unwrap()
            .commit(atm_storage::CronTransitionWrite {
                id: row.id,
                generation: row.generation,
                at: now().into(),
                transition: atm_storage::CronRunTransition::Success {
                    outcome: atm_storage::CronSuccess::Ok,
                },
                outputs: vec![],
            })
            .unwrap();
        let rows = cron.list(None, None).await.unwrap();
        assert_eq!(rows[0].last_run_at, Some(now().into()));
        assert_eq!(rows[0].last_outcome.as_deref(), Some("ok"));
        world.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn start_refuses_until_in_the_past_with_daemon_message() {
    let world = World::new();
    let cron = world.cron(Arc::new(ManualClock::new(now())));
    let mut spec = world.spec();
    spec.stop = StopCondition::Until {
        at: (now() - chrono::Duration::seconds(1)).into(),
    };
    let error = cron.start(spec).await.unwrap_err();
    assert!(error.message().contains("until is not in the future"));
    assert!(cron.list(None, None).await.unwrap().is_empty());
    world.shutdown().await;
}

#[tokio::test]
async fn start_refuses_invalid_expression_with_cron_expr_invalid() {
    let world = World::new();
    let cron = world.cron(Arc::new(ManualClock::new(now())));
    for expression in ["x y", "* * * * *"] {
        let mut spec = world.spec();
        spec.cron_expr = expression.into();
        assert_eq!(
            cron.start(spec).await.unwrap_err().code(),
            atm_error::ATM_CRON_EXPR_INVALID
        );
    }
    assert!(cron.list(None, None).await.unwrap().is_empty());
    world.shutdown().await;
}

#[tokio::test]
async fn start_refuses_active_duplicate_name() {
    let world = World::new();
    let cron = world.cron(Arc::new(ManualClock::new(now())));
    cron.start(world.spec()).await.unwrap();
    assert!(cron.start(world.spec()).await.is_err());
    assert_eq!(cron.list(None, None).await.unwrap().len(), 1);
    world.shutdown().await;
}

#[tokio::test]
async fn end_phase_keeps_rows_inactive_with_ended_at() {
    let world = World::new();
    let clock = Arc::new(ManualClock::new(now()));
    let cron = world.cron(clock.clone());
    let spec = world.spec();
    cron.start(spec.clone()).await.unwrap();
    clock.advance(chrono::Duration::seconds(10));
    cron.end(&spec.team, &spec.phase, None).await.unwrap();
    let rows = cron.list(None, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].active);
    assert_eq!(rows[0].ended_at, Some(clock.now().into()));
    world.shutdown().await;
}

#[tokio::test]
async fn filter_and_cron_share_one_runner_and_one_dispatcher() {
    let world = World::new();
    let filter = &world.hook_filter;
    assert!(Arc::ptr_eq(&world.runner, filter.runner()));
    assert!(Arc::ptr_eq(&world.dispatcher, filter.actions()));
    assert!(Arc::ptr_eq(&world.handler.hook_chains(), filter.chains()));
    let cron = crate::cron_composition::compose_controlled(
        world.runtime_cron_composition(),
        Arc::new(ManualClock::new(now())),
    )
    .unwrap();
    let expected: Arc<dyn atm_core::boundary::HookActionDispatcher> = filter.actions().clone();
    assert!(Arc::ptr_eq(cron.action_dispatcher(), &expected));
    world.shutdown().await;
}

#[tokio::test]
async fn snapshot_load_is_deferred_retryable_and_uses_current_hooks() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture_reply.json"),
        json!({"result": "refused", "message": "current hook loaded on retry"}).to_string(),
    )
    .unwrap();
    let mut assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    let store = Arc::new(InMemoryHookRegistrationStore::default());
    store.fail_active_all.store(true, Ordering::SeqCst);
    store
        .register(registration(root.path(), TEST_TEAM, "task.close"))
        .unwrap();
    let calls_before_composition = store.calls.load(Ordering::SeqCst);
    assembly.service_runtime = assembly
        .service_runtime
        .with_hook_registration_store(store.clone());
    let world = World::assemble(root, assembly).expect("composition defers hook snapshot load");
    world.seed_roster();
    assert_eq!(store.calls.load(Ordering::SeqCst), calls_before_composition);

    let mut request = world.write();
    request.task_op = Some(atm_core::boundary::TaskOp::Close {
        outcome: atm_core::boundary::TaskCloseOutcome::Completed,
        reason: None,
    });
    let error = world
        .request_with_deadline(
            ApiRequest::Write(Box::new(request.clone())),
            RequestDeadline::after_at(std::time::Instant::now(), Duration::ZERO),
        )
        .await
        .expect_err("expired deadline prevents the first bounded hook read");
    assert_eq!(error.code(), atm_error::ATM_DAEMON_UNAVAILABLE);
    assert_eq!(store.calls.load(Ordering::SeqCst), calls_before_composition);

    let error = world
        .request(ApiRequest::Write(Box::new(request.clone())))
        .await
        .expect_err("failed initial snapshot load fails the hook path closed");
    assert_eq!(error.code(), atm_error::ATM_INTERNAL_ERROR);
    assert_eq!(
        store.calls.load(Ordering::SeqCst),
        calls_before_composition + 1
    );

    store.fail_active_all.store(false, Ordering::SeqCst);
    let error = world
        .request(ApiRequest::Write(Box::new(request)))
        .await
        .expect_err("the next hook request retries the dirty snapshot and sees its registration");
    assert_eq!(error.code(), atm_error::ATM_HOOK_REFUSED);
    assert!(error.message().contains("current hook loaded on retry"));
    assert_eq!(
        store.calls.load(Ordering::SeqCst),
        calls_before_composition + 2
    );
    world.shutdown().await;
}

#[tokio::test]
async fn cron_worker_is_first_shutdown_step() {
    let mut world = World::new();
    let cron = world.cron(Arc::new(ManualClock::new(now())));
    start_cron_worker(&cron, &mut world.workers).await.unwrap();
    let probe = Arc::new(crate::shutdown_probe::Probe::default());
    crate::shutdown_probe::observe(&probe, world.shutdown()).await;
    let steps = probe.steps();
    let cron = steps
        .iter()
        .find(|step| step.step == "cron_worker")
        .unwrap();
    let hooks = steps
        .iter()
        .find(|step| step.step == "hook_chains")
        .unwrap();
    let listener = steps.iter().find(|step| step.step == "listener").unwrap();
    let recovery = steps
        .iter()
        .find(|step| step.step == "recovery_sweep")
        .unwrap();
    assert!(
        cron.start_sequence < hooks.start_sequence
            && hooks.start_sequence < listener.start_sequence
    );
    assert!(listener.start_sequence < recovery.start_sequence);
}

#[tokio::test(start_paused = true)]
async fn blocked_cron_hook_leaves_budget_for_hook_chains_and_later_shutdown_steps() {
    let mut world = World::new();
    let clock = Arc::new(ManualClock::new(now()));
    let runner = Arc::new(atm_runtime_test_support::ScriptedCronHookRunner::default());
    runner
        .tick_replies
        .lock()
        .unwrap()
        .push_back(Ok(atm_core::hook::CronHookOutcome {
            reply: atm_core::hook::CronTickReply::PassThrough { output: vec![] },
            elapsed_ms: 1,
            stderr_tail: String::new(),
        }));
    let (entered, mut entered_rx) = tokio::sync::watch::channel(false);
    let (_release, release_rx) = tokio::sync::watch::channel(false);
    let (cancelled, mut cancelled_rx) = tokio::sync::watch::channel(false);
    *runner.before_reply.lock().unwrap() = Some(Arc::new(move |_| {
        let entered = entered.clone();
        let mut release_rx = release_rx.clone();
        let cancelled = cancelled.clone();
        Box::pin(async move {
            struct CancelOnDrop(tokio::sync::watch::Sender<bool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.send_replace(true);
                }
            }
            let _cancel = CancelOnDrop(cancelled);
            entered.send_replace(true);
            let _ = release_rx.wait_for(|released| *released).await;
        })
    }));
    let mut composition = world.runtime_cron_composition();
    composition.cron_runner = runner;
    let cron = crate::cron_composition::compose_controlled(composition, clock.clone()).unwrap();
    let mut spec = world.spec();
    spec.stop = StopCondition::Until {
        at: (now() + chrono::Duration::hours(1)).into(),
    };
    cron.start(spec).await.unwrap();
    start_cron_worker(&cron, &mut world.workers).await.unwrap();
    clock.wait_parks_above(0).await;
    clock.advance_settled(chrono::Duration::minutes(1)).await;
    entered_rx.wait_for(|entered| *entered).await.unwrap();

    let World {
        handler, workers, ..
    } = world;
    let probe = Arc::new(crate::shutdown_probe::Probe::new());
    let shutdown_probe = probe.clone();
    let shared_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let (release_listener, listener_released) = tokio::sync::oneshot::channel();
    let shutdown = tokio::spawn(async move {
        crate::shutdown_probe::observe(&shutdown_probe, async move {
            run_shutdown_steps(
                async move {
                    listener_released.await.expect("test releases listener");
                    Ok(())
                },
                &handler,
                workers,
                shared_deadline,
            )
            .await
        })
        .await
    });

    probe.wait_for_start("cron_worker").await;
    tokio::time::advance(Duration::from_secs(1)).await;
    probe.wait_for_start("hook_chains").await;
    probe.wait_for_start("listener").await;
    assert!(tokio::time::Instant::now() < shared_deadline);
    tokio::time::advance(Duration::from_secs(3)).await;
    release_listener
        .send(())
        .expect("listener waits for test release");
    shutdown.await.unwrap().unwrap();
    cancelled_rx.wait_for(|cancelled| *cancelled).await.unwrap();

    let steps = probe.steps();
    let cron_step = steps
        .iter()
        .find(|step| step.step == "cron_worker")
        .unwrap();
    let hook_chains = steps
        .iter()
        .find(|step| step.step == "hook_chains")
        .unwrap();
    let listener = steps.iter().find(|step| step.step == "listener").unwrap();
    assert!(cron_step.deadline < shared_deadline);
    assert!(cron_step.returned < shared_deadline);
    assert_eq!(hook_chains.deadline, shared_deadline);
    assert_eq!(listener.deadline, shared_deadline);
    assert!(hook_chains.started < shared_deadline);
    assert!(listener.started < shared_deadline);
    assert!(listener.returned < shared_deadline);
}

#[tokio::test]
async fn cron_initial_load_error_aborts_startup() {
    let mut world = World::new();
    let store = Arc::new(InMemoryCronScheduleStore::default());
    store.fail_active_all.store(true, Ordering::SeqCst);
    let mut deps = world.deps(Arc::new(ManualClock::new(now())));
    deps.store = store;
    let cron = compose_cron(&world.handler, deps).unwrap();
    assert!(start_cron_worker(&cron, &mut world.workers).await.is_err());
    assert!(world.workers.cron.is_none());
    world.shutdown().await;
}

#[tokio::test]
async fn register_second_phase_same_hook_succeeds() {
    let world = World::new();
    world.seed_roster();
    for phase in [TEST_OTHER_PHASE, TEST_TEAM] {
        world
            .request(ApiRequest::HookRegister(HookRegisterRequest {
                caller_identity: TEST_SENDER.parse().unwrap(),
                caller_team: TEST_TEAM.parse().unwrap(),
                phase: PhaseId::parse(phase).unwrap(),
                hook: "task.close".into(),
                module_path: registration(world.root.path(), phase, "task.close").module_path,
                cwd: world.root.path().into(),
                timeout_ms: 2500,
                custom: json!({}),
            }))
            .await
            .unwrap();
    }
    let ResponseEnvelope::HookList(rows) = world
        .request(ApiRequest::HookList(HookListQuery {
            caller_identity: TEST_SENDER.parse().unwrap(),
            caller_team: TEST_TEAM.parse().unwrap(),
            phase: None,
        }))
        .await
        .unwrap()
        .into_inner()
    else {
        panic!("hook list")
    };
    assert_eq!(
        rows.iter()
            .map(|row| row.phase.as_str())
            .collect::<Vec<_>>(),
        [TEST_OTHER_PHASE, TEST_TEAM]
    );
    assert!(rows.iter().all(|row| row.active));
    world.shutdown().await;
}

#[tokio::test]
async fn cron_scheduler_installed_once_and_cron_routes_reach_it() {
    let world = World::new();
    world.seed_roster();
    let clock = Arc::new(ManualClock::new(now()));
    let cron = world.cron(clock.clone());
    assert!(world.handler.install_cron_scheduler(cron).is_err());
    let spec = world.spec();
    world
        .request(ApiRequest::CronStart(CronStartRequest {
            caller_identity: spec.created_by,
            caller_team: spec.team,
            phase: spec.phase,
            name: spec.name.into(),
            cron_expr: spec.cron_expr,
            module_path: spec.module_path,
            cwd: spec.cwd,
            args: spec.args,
            timeout_ms: spec.timeout_ms,
            stop: spec.stop,
            custom: json!({}),
        }))
        .await
        .unwrap();
    let ResponseEnvelope::CronList(rows) = world
        .request(ApiRequest::CronList(CronListQuery {
            caller_identity: TEST_SENDER.parse().unwrap(),
            caller_team: TEST_TEAM.parse().unwrap(),
            phase: None,
        }))
        .await
        .unwrap()
        .into_inner()
    else {
        panic!("cron list")
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "test");
    world.shutdown().await;
}

#[tokio::test]
async fn snapshot_load_from_reopened_store_serves_pre_restart_registrations() {
    let root = tempfile::tempdir().unwrap();
    {
        let assembly = open_isolated_sqlite_boundary(root.path())
            .unwrap()
            .for_daemon();
        let store = assembly.service_runtime.hook_registration_store().unwrap();
        for phase in [TEST_OTHER_PHASE, TEST_TEAM] {
            let cwd = root.path().join(phase);
            std::fs::create_dir(&cwd).unwrap();
            std::fs::write(
                cwd.join("fixture_reply.json"),
                json!({"result":"refused","message":phase}).to_string(),
            )
            .unwrap();
            store
                .register(registration(&cwd, phase, "task.close"))
                .unwrap();
        }
    }
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    let rows = assembly
        .service_runtime
        .hook_registration_store()
        .unwrap()
        .active_all()
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.phase.as_str())
            .collect::<Vec<_>>(),
        [TEST_OTHER_PHASE, TEST_TEAM]
    );
    let world = World::assemble(root, assembly).unwrap();
    world.seed_roster();
    let mut request = world.write();
    request.task_op = Some(atm_core::boundary::TaskOp::Close {
        outcome: atm_core::boundary::TaskCloseOutcome::Completed,
        reason: None,
    });
    let error = world
        .request(ApiRequest::Write(Box::new(request)))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code(), atm_error::ATM_HOOK_REFUSED);
    assert!(error.message().contains(TEST_OTHER_PHASE));
    assert!(
        world
            .root
            .path()
            .join(TEST_OTHER_PHASE)
            .join("fixture_request.json")
            .exists()
    );
    assert!(
        !world
            .root
            .path()
            .join(TEST_TEAM)
            .join("fixture_request.json")
            .exists()
    );
    world.shutdown().await;
}

#[tokio::test]
async fn close_end_to_end_with_refusing_hook_leaves_task_open() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture_reply.json"),
        json!({"result":"refused","message":"not ready"}).to_string(),
    )
    .unwrap();
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    assembly
        .service_runtime
        .hook_registration_store()
        .unwrap()
        .register(registration(root.path(), TEST_TEAM, "task.close"))
        .unwrap();
    let world = World::assemble(root, assembly).unwrap();
    world.seed_roster();
    let mut request = world.write();
    world
        .request(ApiRequest::Write(Box::new(request.clone())))
        .await
        .unwrap();
    request.task_op = Some(atm_core::boundary::TaskOp::Start);
    request.caller_identity = TEST_RECIPIENT.parse().unwrap();
    world
        .request(ApiRequest::Write(Box::new(request.clone())))
        .await
        .unwrap();
    request.task_op = Some(atm_core::boundary::TaskOp::Close {
        outcome: atm_core::boundary::TaskCloseOutcome::Completed,
        reason: None,
    });
    let error = world
        .request(ApiRequest::Write(Box::new(request)))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code(), atm_error::ATM_HOOK_REFUSED);
    assert!(error.message().contains("not ready"));
    let row = world
        .runtime
        .task_store()
        .unwrap()
        .load_task(
            &TEST_TEAM.parse().unwrap(),
            &format!("{TEST_TEAM}-5-test").parse().unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(row.state, atm_storage::TaskState::Active);
    world.shutdown().await;
}

#[tokio::test]
async fn daemon_restart_with_schedule_due_while_down_fires_once_at_next_occurrence_and_not_at_startup()
 {
    let world = World::new();
    let cron = world.cron(Arc::new(ManualClock::new(
        now() - chrono::Duration::minutes(1),
    )));
    let mut spec = world.spec();
    spec.stop = StopCondition::Until {
        at: (now() + chrono::Duration::hours(1)).into(),
    };
    cron.start(spec).await.unwrap();
    let World {
        root,
        runtime,
        handler,
        workers,
        runner: old_runner,
        dispatcher,
        ..
    } = world;
    run_shutdown_steps(async { Ok(()) }, &handler, workers, stop_deadline())
        .await
        .unwrap();
    drop((cron, runtime, handler, old_runner, dispatcher));
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    let world = World::assemble(root, assembly).unwrap();
    let clock = Arc::new(ManualClock::new(now() + chrono::Duration::seconds(30)));
    let runner = Arc::new(atm_runtime_test_support::ScriptedCronHookRunner::default());
    runner
        .tick_replies
        .lock()
        .unwrap()
        .push_back(Ok(atm_core::hook::CronHookOutcome {
            reply: atm_core::hook::CronTickReply::PassThrough { output: vec![] },
            elapsed_ms: 0,
            stderr_tail: String::new(),
        }));
    let mut composition = world.runtime_cron_composition();
    composition.cron_runner = runner.clone();
    let restarted =
        crate::cron_composition::compose_controlled(composition, clock.clone()).unwrap();
    let worker = restarted.start_worker().await.unwrap();
    clock.wait_parks_above(0).await;
    assert!(runner.calls.lock().unwrap().is_empty());
    clock.advance_settled(chrono::Duration::seconds(30)).await;
    worker.shutdown(stop_deadline()).await;
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
    world.shutdown().await;
}

#[tokio::test]
async fn typed_hook_panic_detail_is_persisted_in_sqlite() {
    guarded_cron_test("typed_hook_panic_detail_is_persisted_in_sqlite", async {
        let world = World::new();
        let clock = Arc::new(ManualClock::new(now()));
        let runner = Arc::new(atm_runtime_test_support::ScriptedCronHookRunner::default());
        let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
        *runner.on_tick.lock().unwrap() = Some(Arc::new(move || {
            if first.swap(false, Ordering::SeqCst) {
                panic!("durable panic marker");
            }
        }));
        runner
            .tick_replies
            .lock()
            .unwrap()
            .push_back(Ok(atm_core::hook::CronHookOutcome {
                reply: atm_core::hook::CronTickReply::PassThrough { output: vec![] },
                elapsed_ms: 0,
                stderr_tail: String::new(),
            }));
        let mut composition = world.runtime_cron_composition();
        composition.cron_runner = runner;
        let cron = crate::cron_composition::compose_controlled(composition, clock.clone()).unwrap();
        let mut spec = world.spec();
        spec.stop = StopCondition::Until {
            at: (now() + chrono::Duration::hours(1)).into(),
        };
        let schedule = cron.start(spec).await.unwrap();
        let completion = cron.register_run_completion(&schedule);
        let worker = cron.start_worker().await.unwrap();
        clock.wait_parks_above(0).await;
        clock.advance(chrono::Duration::minutes(1));
        completion.wait().await.unwrap();
        let rows = world
            .runtime
            .cron_schedule_store()
            .unwrap()
            .list(None, None)
            .unwrap();
        assert_eq!(
            rows[0].last_outcome.as_deref(),
            Some("failure:hook runner panicked: durable panic marker")
        );
        let next = cron.register_run_completion(&schedule);
        clock.advance(chrono::Duration::minutes(1));
        next.wait().await.unwrap();
        let rows = world
            .runtime
            .cron_schedule_store()
            .unwrap()
            .list(None, None)
            .unwrap();
        assert_eq!(
            rows[0].last_outcome.as_deref(),
            Some("ok"),
            "worker continues after the panic"
        );
        worker.shutdown(stop_deadline()).await;
        world.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn fixture_cron_receives_args_through_the_composed_scheduler() {
    let mut world = World::new();
    let clock = Arc::new(ManualClock::new(now()));
    let cron = world.cron(clock.clone());
    cron.start(world.spec()).await.unwrap();
    start_cron_worker(&cron, &mut world.workers).await.unwrap();
    clock.wait_parks_above(0).await;
    clock.advance_settled(chrono::Duration::minutes(1)).await;
    world
        .workers
        .cron
        .take()
        .unwrap()
        .shutdown(stop_deadline())
        .await;
    let requests: Vec<Value> =
        std::fs::read_to_string(world.root.path().join("cron_requests.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
    assert_eq!(requests.len(), 2);
    for (entry, hook) in requests.iter().zip(["cron.stop", "cron.tick"]) {
        assert_eq!(entry["argv"], json!([hook]));
        assert_eq!(entry["request"]["hook"], hook);
        assert_eq!(
            entry["request"]["request"]["args"],
            json!(["status", "--json"])
        );
    }
    assert_eq!(
        world
            .runtime
            .cron_schedule_store()
            .unwrap()
            .list(None, None)
            .unwrap()[0]
            .last_outcome
            .as_deref(),
        Some("ok")
    );
    std::fs::write(world.root.path().join("stop.marker"), "stop").unwrap();
    let World {
        root,
        runtime,
        handler,
        workers,
        runner,
        dispatcher,
        ..
    } = world;
    run_shutdown_steps(async { Ok(()) }, &handler, workers, stop_deadline())
        .await
        .unwrap();
    drop((cron, runtime, handler, runner, dispatcher));
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    let mut world = World::assemble(root, assembly).unwrap();
    let clock = Arc::new(ManualClock::new(now() + chrono::Duration::minutes(1)));
    let cron = world.cron(clock.clone());
    start_cron_worker(&cron, &mut world.workers).await.unwrap();
    clock.wait_parks_above(0).await;
    clock.advance_settled(chrono::Duration::minutes(1)).await;
    world
        .workers
        .cron
        .take()
        .unwrap()
        .shutdown(stop_deadline())
        .await;
    let rows = world
        .runtime
        .cron_schedule_store()
        .unwrap()
        .list(None, None)
        .unwrap();
    assert!(!rows[0].active);
    assert_eq!(
        rows[0].last_outcome.as_deref(),
        Some("stopped: marker present")
    );
    let requests: Vec<Value> =
        std::fs::read_to_string(world.root.path().join("cron_requests.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2]["argv"], json!(["cron.stop"]));
    world.shutdown().await;
}

#[tokio::test]
async fn doctor_runs_the_registered_module_doctor_for_its_team() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture_reply.json"),
        json!({"success":true,"message":"ok",
        "findings":[{"severity":"warning","code":"goal-pending","message":"not shipped"}]})
        .to_string(),
    )
    .unwrap();
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    let mut row = registration(root.path(), TEST_TEAM, "task.close");
    row.custom = serde_json::from_value(json!({"goal":"ship"})).unwrap();
    assembly
        .service_runtime
        .hook_registration_store()
        .unwrap()
        .register(row)
        .unwrap();
    let world = World::assemble(root, assembly).unwrap();
    world.seed_roster();
    let query = |team: &str| {
        ApiRequest::Doctor(atm_core::doctor::DoctorQuery {
            home_dir: world.root.path().into(),
            current_dir: world.root.path().into(),
            team_override: Some(team.parse().unwrap()),
            all_teams: false,
            caller_team: Some(team.parse().unwrap()),
            caller_identity: Some(TEST_SENDER.parse().unwrap()),
            peer_http_api_version: None,
            peer_wire_security: None,
        })
    };
    let ResponseEnvelope::Doctor(report) =
        world.request(query(TEST_TEAM)).await.unwrap().into_inner()
    else {
        panic!("doctor")
    };
    assert_eq!(report.hooks.len(), 1);
    let entry = &report.hooks[0];
    assert_eq!(entry.team.as_str(), TEST_TEAM);
    assert_eq!(entry.phase.as_str(), TEST_TEAM);
    assert_eq!(entry.message.as_deref(), Some("ok"));
    assert_eq!(entry.findings.len(), 1);
    assert_eq!(entry.findings[0].code, "goal-pending");
    assert_eq!(
        entry.findings[0].severity,
        atm_core::doctor::DoctorSeverity::Warning
    );
    assert_eq!(entry.findings[0].message, "not shipped");
    let request_file = world.root.path().join("fixture_request.json");
    let request: Value = serde_json::from_slice(&std::fs::read(&request_file).unwrap()).unwrap();
    assert_eq!(request["team"], TEST_TEAM);
    assert_eq!(request["phase"], TEST_TEAM);
    assert_eq!(request["custom"], json!({"goal":"ship"}));
    std::fs::remove_file(&request_file).unwrap();
    let ResponseEnvelope::Doctor(report) = world
        .request(query(&format!("{TEST_TEAM}-foreign")))
        .await
        .unwrap()
        .into_inner()
    else {
        panic!("doctor")
    };
    assert!(report.hooks.is_empty());
    assert!(!request_file.exists());
    world.shutdown().await;
}

#[tokio::test]
async fn cron_tick_action_runs_unhooked() {
    let root = tempfile::tempdir().unwrap();
    let cwd_a = root.path().join("a");
    let cwd_b = root.path().join("b");
    std::fs::create_dir(&cwd_a).unwrap();
    std::fs::create_dir(&cwd_b).unwrap();
    std::fs::write(
        cwd_b.join("fixture_reply.json"),
        json!({"result":"refused","message":"must not run"}).to_string(),
    )
    .unwrap();
    std::fs::write(cwd_a.join("fixture_hooks.txt"), "cron.tick\n").unwrap();
    let assembly = open_isolated_sqlite_boundary(root.path())
        .unwrap()
        .for_daemon();
    assembly
        .service_runtime
        .hook_registration_store()
        .unwrap()
        .register(registration(&cwd_b, TEST_TEAM, "task.assign"))
        .unwrap();
    let mut world = World::assemble(root, assembly).unwrap();
    world.seed_roster();
    let action_request = world.write();
    std::fs::write(
        cwd_a.join("fixture_reply.json"),
        json!({"result":"handled","atm-action":[{
        "command":"task.assign","request":action_request}]})
        .to_string(),
    )
    .unwrap();
    let clock = Arc::new(ManualClock::new(now()));
    let cron = world.cron(clock.clone());
    let mut spec = world.spec();
    spec.cwd = cwd_a;
    spec.module_path = registration(&cwd_b, TEST_TEAM, "task.assign").module_path;
    spec.stop = StopCondition::Until {
        at: (now() + chrono::Duration::hours(1)).into(),
    };
    cron.start(spec).await.unwrap();
    start_cron_worker(&cron, &mut world.workers).await.unwrap();
    clock.wait_parks_above(0).await;
    clock.advance_settled(chrono::Duration::minutes(1)).await;
    world
        .workers
        .cron
        .take()
        .unwrap()
        .shutdown(stop_deadline())
        .await;
    let rows = world
        .runtime
        .cron_schedule_store()
        .unwrap()
        .list(None, None)
        .unwrap();
    assert_eq!(rows[0].last_outcome.as_deref(), Some("actions:1"));
    assert!(
        world
            .runtime
            .task_store()
            .unwrap()
            .load_task(
                &TEST_TEAM.parse().unwrap(),
                &format!("{TEST_TEAM}-5-test").parse().unwrap(),
            )
            .unwrap()
            .is_some()
    );
    assert!(!cwd_b.join("fixture_request.json").exists());
    world.shutdown().await;
}

async fn guarded_cron_test(name: &str, run: impl std::future::Future<Output = ()>) {
    const CHILD: &str = "ATM_CRON_REGRESSION_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        run.await;
        return;
    }
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("hook_cron_composition_tests::{name}"),
            "--nocapture",
        ])
        .env(CHILD, name)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    match tokio::time::timeout(atm_core::test_support::HANG_GUARD, child.wait()).await {
        Ok(status) => assert!(
            status.unwrap().success(),
            "cron regression child failed: {name}"
        ),
        Err(_) => {
            child
                .kill()
                .await
                .expect("kill stuck cron regression child");
            panic!("cron regression hang guard expired: {name}");
        }
    }
}

#[tokio::test]
async fn cron_handled_send_and_passthrough_commit_once() {
    guarded_cron_test("cron_handled_send_and_passthrough_commit_once", async {
        for handled in [false, true] {
            let mut world = legacy_cron_world();
            let mut request = world.write();
            request.task_id = None;
            let reply = if handled {
                json!({"result":"handled","atm-action":[{"command":"send","request":request}]})
            } else {
                json!({"result":"pass-through"})
            };
            std::fs::write(
                world.root.path().join("fixture_reply.json"),
                reply.to_string(),
            )
            .unwrap();
            std::fs::write(world.root.path().join("fixture_hooks.txt"), "cron.tick\n").unwrap();
            let clock = Arc::new(ManualClock::new(now()));
            let cron = crate::cron_composition::compose_controlled(
                world.runtime_cron_composition(),
                clock.clone(),
            )
            .unwrap();
            let mut spec = world.spec();
            spec.module_path =
                registration(world.root.path(), TEST_TEAM, "task.assign").module_path;
            spec.stop = StopCondition::Until {
                at: (now() + chrono::Duration::hours(1)).into(),
            };
            let schedule = cron.start(spec).await.unwrap();
            let completion = cron.register_run_completion(&schedule);
            start_cron_worker(&cron, &mut world.workers).await.unwrap();
            clock.wait_parks_above(0).await;
            clock.advance(chrono::Duration::minutes(1));
            completion.wait().await.unwrap();
            world
                .workers
                .cron
                .take()
                .unwrap()
                .shutdown(stop_deadline())
                .await;
            let rows = world
                .runtime
                .cron_schedule_store()
                .unwrap()
                .list(None, None)
                .unwrap();
            assert!(rows[0].last_run_at.is_some());
            assert_eq!(
                rows[0].last_outcome.as_deref(),
                Some(if handled { "actions:1" } else { "ok" })
            );
            let backend = atm_storage_rusqlite::SqliteStorageBackend::new(
                world.root.path().join("runtime/mail.sqlite3"),
            )
            .unwrap();
            let messages = backend
                .message_store()
                .list_messages(&atm_storage::MessageQuery {
                    team: TEST_TEAM.parse().unwrap(),
                    agent: TEST_RECIPIENT.parse().unwrap(),
                    sender: None,
                    task_id: None,
                    limit: None,
                })
                .unwrap();
            assert_eq!(messages.len(), usize::from(handled));
            world.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn migrated_cron_stop_false_runs_tick() {
    guarded_cron_test("migrated_cron_stop_false_runs_tick", async {
        for distinct_instants in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let database_dir = root.path().join("runtime");
            std::fs::create_dir(&database_dir).unwrap();
            let path = database_dir.join("mail.sqlite3");
            atm_storage_rusqlite::create_legacy_cron_table_for_test(&path).unwrap();
            let assembly = open_isolated_sqlite_boundary(root.path())
                .unwrap()
                .for_daemon();
            let mut world = World::assemble(root, assembly).unwrap();
            let clock = Arc::new(ManualClock::new(now()));
            let runner = Arc::new(atm_runtime_test_support::ScriptedCronHookRunner::default());
            runner
                .stop_replies
                .lock()
                .unwrap()
                .push_back(Ok(
                    atm_core::hook::CronStopReply::new(false, None, vec![]).unwrap()
                ));
            runner
                .tick_replies
                .lock()
                .unwrap()
                .push_back(Ok(atm_core::hook::CronHookOutcome {
                    reply: atm_core::hook::CronTickReply::PassThrough { output: vec![] },
                    elapsed_ms: 0,
                    stderr_tail: String::new(),
                }));
            if distinct_instants {
                let tick_clock = clock.clone();
                *runner.on_tick.lock().unwrap() = Some(Arc::new(move || {
                    tick_clock.advance(chrono::Duration::milliseconds(1))
                }));
            }
            let mut composition = world.runtime_cron_composition();
            composition.cron_runner = runner.clone();
            let cron =
                crate::cron_composition::compose_controlled(composition, clock.clone()).unwrap();
            let schedule = cron.start(world.spec()).await.unwrap();
            let completion = cron.register_run_completion(&schedule);
            start_cron_worker(&cron, &mut world.workers).await.unwrap();
            clock.wait_parks_above(0).await;
            clock.advance(chrono::Duration::minutes(1));
            completion.wait().await.unwrap();
            world
                .workers
                .cron
                .take()
                .unwrap()
                .shutdown(stop_deadline())
                .await;
            assert_eq!(
                runner
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|call| call.3)
                    .collect::<Vec<_>>(),
                [true, false]
            );
            let schedules = world
                .runtime
                .cron_schedule_store()
                .unwrap()
                .list(None, None)
                .unwrap();
            assert!(schedules[0].last_run_at.is_some());
            assert_eq!(schedules[0].last_outcome.as_deref(), Some("ok"));
            world.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn legacy_module_stop_false_persists_continue_and_success() {
    guarded_cron_test(
        "legacy_module_stop_false_persists_continue_and_success",
        async {
            let mut world = legacy_cron_world();
            let clock = Arc::new(ManualClock::new(now()));
            let cron = crate::cron_composition::compose_controlled(
                world.runtime_cron_composition(),
                clock.clone(),
            )
            .unwrap();
            let schedule = cron.start(world.spec()).await.unwrap();
            let completion = cron.register_run_completion(&schedule);
            start_cron_worker(&cron, &mut world.workers).await.unwrap();
            clock.wait_parks_above(0).await;
            clock.advance(chrono::Duration::minutes(1));
            completion.wait().await.unwrap();
            world
                .workers
                .cron
                .take()
                .unwrap()
                .shutdown(stop_deadline())
                .await;

            let rows = world
                .runtime
                .cron_schedule_store()
                .unwrap()
                .list(None, None)
                .unwrap();
            assert_eq!(rows[0].last_run_at, Some(clock.now().into()));
            assert_eq!(rows[0].last_outcome.as_deref(), Some("ok"));
            assert_eq!(
                atm_storage_rusqlite::cron_transition_kinds_for_test(
                    &world.root.path().join("runtime/mail.sqlite3"),
                    i64::try_from(schedule.id.get()).unwrap(),
                )
                .unwrap(),
                ["continue", "success"]
            );
            let calls: Vec<Value> =
                std::fs::read_to_string(world.root.path().join("cron_requests.jsonl"))
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["argv"][0], "cron.stop");
            assert_eq!(calls[1]["argv"][0], "cron.tick");
            world.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn legacy_module_tick_failure_persists_and_notifies_creator() {
    guarded_cron_test(
        "legacy_module_tick_failure_persists_and_notifies_creator",
        async {
            let mut world = legacy_cron_world();
            set_creator_pane(&world);
            std::fs::write(world.root.path().join("cron.tick.refuse"), "refuse").unwrap();
            let emitter =
                Arc::new(atm_runtime_test_support::RecordingCronLifecycleNudgeEmitter::default());
            emitter
                .replies
                .lock()
                .unwrap()
                .push_back(Ok(atm_storage::DeliveryReceipt::Accepted {
                    receipt_id: "cron-tick-failure-notice".into(),
                }));
            world.lifecycle_nudge_emitter = emitter.clone();
            let clock = Arc::new(ManualClock::new(now()));
            let cron = crate::cron_composition::compose_controlled(
                world.runtime_cron_composition(),
                clock.clone(),
            )
            .unwrap();
            let schedule = cron.start(world.spec()).await.unwrap();
            let completion = cron.register_run_completion(&schedule);
            start_cron_worker(&cron, &mut world.workers).await.unwrap();
            clock.wait_parks_above(0).await;
            clock.advance(chrono::Duration::minutes(1));
            completion.wait().await.unwrap();
            world
                .workers
                .cron
                .take()
                .unwrap()
                .shutdown(stop_deadline())
                .await;

            let rows = world
                .runtime
                .cron_schedule_store()
                .unwrap()
                .list(None, None)
                .unwrap();
            assert!(
                rows[0]
                    .last_outcome
                    .as_deref()
                    .is_some_and(|outcome| outcome.starts_with("failure:"))
            );
            let database = world.root.path().join("runtime/mail.sqlite3");
            let calls =
                std::fs::read_to_string(world.root.path().join("cron_requests.jsonl")).unwrap();
            let transitions = atm_storage_rusqlite::cron_transition_kinds_for_test(
                &database,
                i64::try_from(schedule.id.get()).unwrap(),
            )
            .unwrap();
            assert_eq!(
                transitions,
                ["continue", "failure"],
                "module calls: {calls}"
            );
            assert!(
                atm_storage_rusqlite::cron_failure_code_for_test(
                    &database,
                    i64::try_from(schedule.id.get()).unwrap(),
                )
                .unwrap()
                .is_some()
            );
            let emitted = emitter.emitted.lock().unwrap().clone();
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].0.recipient.as_str(), TEST_SENDER);
            assert!(matches!(
                emitted[0].1,
                atm_core::boundary::CronLifecycleNudgeTarget::Tmux(_)
            ));
            world.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn cron_send_sender_precedence_is_durable() {
    guarded_cron_test("cron_send_sender_precedence_is_durable", async {
        for mode in ["from", "both", "as", "as_other", "default", "self"] {
            let mut world = World::new();
            world.seed_roster();
            let mut request = world.write();
            request.task_id = None;
            let mut action = json!({"command":"send","request":request});
            match mode {
                "from" | "both" | "self" => {
                    action["from"] = json!(format!("{TEST_SENDER}@{TEST_TEAM}"));
                    if mode == "both" {
                        action["as"] = json!(TEST_RECIPIENT);
                    }
                    let recipient = if mode == "self" {
                        TEST_SENDER
                    } else {
                        TEST_RECIPIENT
                    };
                    action["request"]["to"] = json!(format!("{recipient}@{TEST_TEAM}"));
                }
                "as" => action["as"] = json!(TEST_SENDER),
                "as_other" => {
                    action["as"] = json!(TEST_RECIPIENT);
                    action["request"]["to"] = json!(format!("{TEST_SENDER}@{TEST_TEAM}"));
                }
                _ => {}
            }
            let probe = json!({"result":"handled","atm-action":[action.clone()]});
            let parsed =
                atm_core::hook::parse_cron_tick_reply(probe.to_string().as_bytes()).unwrap();
            if let atm_core::hook::CronTickReply::Handled { actions, .. } = parsed {
                actions[0]
                    .into_cron_api_request(
                        &TEST_TEAM.parse().unwrap(),
                        &TEST_SENDER.parse().unwrap(),
                    )
                    .unwrap();
            } else {
                panic!("handled reply expected");
            }
            std::fs::write(
                world.root.path().join("fixture_reply.json"),
                json!({"result":"handled","atm-action":[action]}).to_string(),
            )
            .unwrap();
            std::fs::write(world.root.path().join("fixture_hooks.txt"), "cron.tick\n").unwrap();
            let clock = Arc::new(ManualClock::new(now()));
            let cron = crate::cron_composition::compose_controlled(
                world.runtime_cron_composition(),
                clock.clone(),
            )
            .unwrap();
            let mut spec = world.spec();
            spec.module_path =
                registration(world.root.path(), TEST_TEAM, "task.assign").module_path;
            spec.stop = StopCondition::Until {
                at: (now() + chrono::Duration::hours(1)).into(),
            };
            let schedule = cron.start(spec).await.unwrap();
            let completion = cron.register_run_completion(&schedule);
            start_cron_worker(&cron, &mut world.workers).await.unwrap();
            clock.wait_parks_above(0).await;
            clock.advance(chrono::Duration::minutes(1));
            completion.wait().await.unwrap();
            world
                .workers
                .cron
                .take()
                .unwrap()
                .shutdown(stop_deadline())
                .await;
            let backend = atm_storage_rusqlite::SqliteStorageBackend::new(
                world.root.path().join("runtime/mail.sqlite3"),
            )
            .unwrap();
            let messages = backend
                .message_store()
                .list_messages(&atm_storage::MessageQuery {
                    team: TEST_TEAM.parse().unwrap(),
                    agent: if mode == "as_other" {
                        TEST_SENDER
                    } else {
                        TEST_RECIPIENT
                    }
                    .parse()
                    .unwrap(),
                    sender: None,
                    task_id: None,
                    limit: None,
                })
                .unwrap();
            let schedules = world
                .runtime
                .cron_schedule_store()
                .unwrap()
                .list(None, None)
                .unwrap();
            if mode == "self" {
                assert!(messages.is_empty());
                let code = atm_storage_rusqlite::cron_failure_code_for_test(
                    &world.root.path().join("runtime/mail.sqlite3"),
                    i64::try_from(schedule.id.get()).unwrap(),
                )
                .unwrap();
                assert_eq!(code.as_deref(), Some("ATM_SELF_ADDRESSED_SEND_INVALID"));
                world.shutdown().await;
                continue;
            }
            assert_eq!(messages.len(), 1, "{mode}: {:?}", schedules[0].last_outcome);
            let envelope = &messages[0].envelope;
            assert_eq!(
                envelope.from.as_str(),
                if mode == "as_other" {
                    TEST_RECIPIENT
                } else if mode == "default" {
                    "cron"
                } else {
                    TEST_SENDER
                }
            );
            assert_eq!(
                envelope.source_team.as_ref().map(|team| team.as_str()),
                Some(if mode == "default" { "tool" } else { TEST_TEAM })
            );
            world.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn transition_failure_reaches_retained_jsonl() {
    guarded_cron_test("transition_failure_reaches_retained_jsonl", async {
        tokio::task::spawn_blocking(transition_failure_reaches_retained_jsonl_inner)
            .await
            .unwrap();
    })
    .await;
}

fn transition_failure_reaches_retained_jsonl_inner() {
    use atm_observability::TracingBridgeLayer;
    use tracing_subscriber::prelude::*;
    let directory = tempfile::tempdir().unwrap();
    let logs = directory.path().join("logs");
    let logger = Arc::new(atm_runtime_test_support::retained_logger(
        "atm",
        &logs,
        atm_observability::RetainedLogPolicy {
            writer_shutdown_timeout: Duration::from_secs(60),
            ..atm_runtime_test_support::retained_log_policy()
        },
    ));
    let subscriber = tracing_subscriber::registry().with(TracingBridgeLayer::new(logger.clone()));
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let world = World::new();
            let clock = Arc::new(ManualClock::new(now()));
            let runner = Arc::new(atm_runtime_test_support::ScriptedCronHookRunner::default());
            runner
                .stop_replies
                .lock()
                .unwrap()
                .push_back(Ok(
                    atm_core::hook::CronStopReply::new(false, None, vec![]).unwrap()
                ));
            runner
                .tick_replies
                .lock()
                .unwrap()
                .push_back(Ok(atm_core::hook::CronHookOutcome {
                    reply: atm_core::hook::CronTickReply::PassThrough { output: vec![] },
                    elapsed_ms: 0,
                    stderr_tail: "controlled module diagnostic token=planted-secret".into(),
                }));
            let transitions =
                Arc::new(atm_storage::testing::InMemoryCronTransitionStore::default());
            transitions.commit_results.lock().unwrap().extend([
                Ok(atm_storage::CronCommitResult::Applied { intents: vec![] }),
                Err(atm_error::from_code_with_defaults(
                    atm_error::ATM_STORE_QUERY_FAILED,
                    "controlled transition failure",
                )),
            ]);
            let cron = Arc::new(AtmCron::new(
                world.deps(clock.clone()),
                atm_cron::CronEngineDeps {
                    runner,
                    transitions,
                    lifecycle_delivery: Arc::new(
                        atm_runtime_test_support::RecordingCronLifecycleNudger::default(),
                    ),
                    module_mail_delivery: Arc::new(
                        atm_runtime_test_support::RecordingCronModuleMailDelivery::default(),
                    ),
                },
            ));
            let schedule = cron.start(world.spec()).await.unwrap();
            let completion = cron.register_run_completion(&schedule);
            let worker = cron.start_worker().await.unwrap();
            clock.wait_parks_above(0).await;
            clock.advance(chrono::Duration::minutes(1));
            completion.wait().await.unwrap();
            worker.shutdown(stop_deadline()).await;
            world.shutdown().await;
        });
        runtime.shutdown_timeout(atm_core::test_support::HANG_GUARD);
    });
    logger.flush().unwrap();
    let content = std::fs::read_to_string(logs.join("atm.log.jsonl")).unwrap();
    let records: Vec<Value> = content
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event = records
        .iter()
        .find(|event| event["fields"]["action"] == "transition_failed")
        .expect("retained transition failure");
    assert_eq!(event["fields"]["code"], "ATM_STORE_QUERY_FAILED");
    let diagnostic = event["fields"]["cron_diagnostic"].as_str().unwrap();
    assert!(diagnostic.contains("controlled transition failure"));
    assert!(diagnostic.contains("controlled module diagnostic"));
    assert!(diagnostic.contains("token=[REDACTED]"));
    assert!(!content.contains("planted-secret"));
}
