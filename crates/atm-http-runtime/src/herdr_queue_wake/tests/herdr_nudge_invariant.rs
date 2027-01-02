#![cfg(test)]

use super::*;
use crate::{
    BareCliFifo, BareCliQueueFullDrops, RuntimeHealth, append_bare_cli_message,
    drain_bare_cli_messages,
};
use atm_core::boundary::TaskStore;
use sc_error::Error;
use std::str::FromStr;
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
struct WarningLayer {
    events: Arc<Mutex<Vec<(String, String)>>>,
}

#[derive(Default)]
struct WarningFields {
    action: Option<String>,
    outcome: Option<String>,
}

impl tracing::field::Visit for WarningFields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "action" => self.action = Some(value.to_owned()),
            "outcome" => self.outcome = Some(value.to_owned()),
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let value = format!("{value:?}").trim_matches('"').to_owned();
        match field.name() {
            "action" => self.action = Some(value),
            "outcome" => self.outcome = Some(value),
            _ => {}
        }
    }
}

impl<S> tracing_subscriber::Layer<S> for WarningLayer
where
    S: tracing::Subscriber,
{
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut fields = WarningFields::default();
        event.record(&mut fields);
        self.events.lock().expect("warning events").push((
            fields.action.unwrap_or_default(),
            fields.outcome.unwrap_or_default(),
        ));
    }
}

struct BackendSelector {
    emitter: BackendEmitter,
}

struct BackendEmitter {
    paths: Arc<Mutex<Vec<&'static str>>>,
    fifo: BareCliFifo,
    drops: BareCliQueueFullDrops,
}

impl atm_core::boundary::sealed::Sealed for BackendSelector {}
impl atm_core::boundary::sealed::Sealed for BackendEmitter {}

impl MessageReceivedHookSelector for BackendSelector {
    fn select_emitter(
        &self,
        _dispatch: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        Some(&self.emitter)
    }
}

impl AsyncMessageReceivedHookEmitter for BackendEmitter {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        _deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, Error>> + Send + '_>> {
        let result = match dispatch.target {
            atm_core::boundary::PostSendBuiltInTarget::LocalSteer(
                atm_core::boundary::LocalSteerTarget::Tmux(_),
            ) => {
                self.paths.lock().expect("paths").push("tmux");
                Ok(PostSendEmissionPath::LocalTmux)
            }
            atm_core::boundary::PostSendBuiltInTarget::QueuePull(target) => {
                let member = atm_storage::MemberKey::new(target.team, target.agent);
                let message = atm_core::protocol::QueuedNudgeMessage {
                    kind: target.kind,
                    msg_id: target.msg_id,
                    body: target.body,
                };
                append_bare_cli_message(&self.fifo, &self.drops, member, message).map(|()| {
                    self.paths.lock().expect("paths").push("fifo");
                    PostSendEmissionPath::QueuePull
                })
            }
            _ => Err(atm_error::from_code_with_defaults(
                atm_error::ATM_INTERNAL_ERROR,
                "backend fixture received an unexpected dispatch",
            )),
        };
        Box::pin(async move { result })
    }
}

async fn daemon_mail_for(
    runtime: &LocalServiceRuntime,
    team: &TeamName,
    agent: &str,
) -> Vec<atm_storage::Message> {
    runtime
        .async_mailbox_reader()
        .expect("mailbox reader")
        .list_messages(
            atm_storage::MailboxScope::new(team.clone(), agent.parse().expect("mailbox agent")),
            atm_storage::MessageQuery {
                team: team.clone(),
                agent: agent.parse().expect("query agent"),
                sender: Some("atm-daemon".parse().expect("daemon")),
                task_id: None,
                limit: None,
            },
            atm_storage::ReadDeadline::new(std::time::Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("read daemon mail")
}

async fn daemon_stalled_mail_for(
    runtime: &LocalServiceRuntime,
    team: &TeamName,
    agent: &str,
) -> Vec<atm_storage::Message> {
    daemon_mail_for(runtime, team, agent)
        .await
        .into_iter()
        .filter(|message| {
            message
                .envelope
                .summary
                .as_deref()
                .is_some_and(|summary| summary.starts_with("escalation:lead_notified:"))
        })
        .collect()
}

async fn task_assignment_message_id(
    runtime: &LocalServiceRuntime,
    member: &atm_storage::MemberKey,
    task_id: &TaskId,
) -> AtmMessageId {
    let messages = runtime
        .async_mailbox_reader()
        .expect("mailbox reader")
        .list_messages(
            atm_storage::MailboxScope::new(member.team().clone(), member.agent().clone()),
            atm_storage::MessageQuery {
                team: member.team().clone(),
                agent: member.agent().clone(),
                sender: Some("sender".parse().expect("assigner")),
                task_id: Some(task_id.clone()),
                limit: None,
            },
            atm_storage::ReadDeadline::new(std::time::Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("read task assignment");
    let [message] = messages.as_slice() else {
        panic!(
            "expected exactly one task assignment, got {}",
            messages.len()
        );
    };
    message
        .message_key
        .as_atm_message_id()
        .expect("assignment message id")
}

fn bare_member(team: &TeamName, agent: &str) -> RosterEntry {
    let mut member = herdr_member(team, agent);
    member.metadata_json.clear();
    member
}

fn enable_herdr_for_escalation_lead(runtime: &LocalServiceRuntime, team: &TeamName) {
    let mut roster = runtime
        .shared_roster_store_arc()
        .load_roster(team)
        .expect("roster with escalation lead");
    let mut lead = herdr_member(team, atm_storage::roles::ROLE_TEAM_LEAD);
    lead.agent_type = atm_storage::AgentType::Lead;
    let lead_index = roster
        .members
        .iter()
        .position(|member| member.agent_name.as_str() == atm_storage::roles::ROLE_TEAM_LEAD)
        .expect("escalation lead");
    roster.members[lead_index] = lead;
    runtime
        .shared_roster_store_arc()
        .save_roster(&roster)
        .expect("Herdr escalation lead");
}

fn queue_worker_and_lead_statuses(
    fake: &atm_herdr::testing::FakeHerdrProcessAdapter,
    worker: &atm_storage::MemberKey,
    worker_status: HerdrAgentStatus,
    lead_status: HerdrAgentStatus,
) {
    fake.queue_list_result(Ok(HerdrListOutcome {
        agents: vec![
            AgentSnapshot {
                name: Some(worker.agent().to_string()),
                pane_id: None,
                status: worker_status,
                workspace_id: None,
            },
            AgentSnapshot {
                name: Some(atm_storage::roles::ROLE_TEAM_LEAD.to_owned()),
                pane_id: None,
                status: lead_status,
                workspace_id: None,
            },
        ],
    }));
}

fn queue_lead_only_status(fake: &atm_herdr::testing::FakeHerdrProcessAdapter) {
    fake.queue_list_result(Ok(HerdrListOutcome {
        agents: vec![AgentSnapshot {
            name: Some(atm_storage::roles::ROLE_TEAM_LEAD.to_owned()),
            pane_id: None,
            status: HerdrAgentStatus::Idle,
            workspace_id: None,
        }],
    }));
}

fn install_escalation_targets(
    runtime: &LocalServiceRuntime,
    store: &atm_storage::DummyTaskStore,
    members: &[atm_storage::MemberKey],
    recipients: &[&str],
) {
    let team = members[0].team();
    let mut lead = bare_member(team, atm_storage::roles::ROLE_TEAM_LEAD);
    lead.agent_type = atm_storage::AgentType::Lead;
    let mut roster_members = runtime
        .shared_roster_store_arc()
        .load_roster(team)
        .expect("existing roster")
        .members;
    roster_members.push(lead);
    roster_members.extend(recipients.iter().map(|recipient| {
        let address: atm_core::address::AgentAddress = recipient.parse().expect("recipient");
        bare_member(team, address.agent().as_str())
    }));
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: roster_members,
            refreshed_at: None,
        })
        .expect("roster with escalation lead");
    for recipient in recipients {
        let recipient = recipient
            .parse::<atm_core::address::AgentAddress>()
            .expect("recipient address");
        store
            .add_escalation_recipient(
                &atm_storage::EscalationScope::Team(team.clone()),
                &recipient,
                IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp"),
            )
            .expect("escalation recipient");
    }
}

pub(super) type RealTaskPumpFixture = (
    tempfile::TempDir,
    LocalServiceRuntime,
    Arc<atm_herdr::testing::FakeHerdrProcessAdapter>,
    HerdrQueueWakePump,
    atm_storage::MemberKey,
    Vec<TaskId>,
    Arc<Mutex<IsoTimestamp>>,
);

pub(super) fn build_real_task_pump(task_names: &[&str]) -> RealTaskPumpFixture {
    let root = tempfile::tempdir().expect("temporary root");
    let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "lifecycle-team".parse().expect("team");
    let key = atm_storage::MemberKey::new(team.clone(), "worker".parse().expect("agent"));
    let mut lead = bare_member(&team, atm_storage::roles::ROLE_TEAM_LEAD);
    lead.agent_type = atm_storage::AgentType::Lead;
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![
                herdr_member(&team, "worker"),
                bare_member(&team, "sender"),
                lead,
            ],
            refreshed_at: None,
        })
        .expect("lifecycle roster");
    let tasks: Vec<TaskId> = task_names
        .iter()
        .map(|name| name.parse().expect("task id"))
        .collect();
    for task in &tasks {
        queue_task_message(
            root.path(),
            &assembly.service_runtime,
            &team,
            key.agent().as_str(),
            task.clone(),
        );
    }
    clear_pending_markers(root.path(), &assembly.service_runtime, &key);
    let fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    queue_idle_result(&fake, &key);
    let now = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp"),
    ));
    let pump = pump_with_clock(
        assembly.service_runtime.clone(),
        fake.clone(),
        RuntimeHealth::default(),
        now.clone(),
    )
    .with_daemon_home(root.path().join("home"));
    (root, assembly.service_runtime, fake, pump, key, tasks, now)
}

fn close_real_task(
    root: &std::path::Path,
    runtime: &LocalServiceRuntime,
    member: &atm_storage::MemberKey,
    task: &TaskId,
    outcome: atm_storage::TaskCloseOutcome,
) {
    let home = root.join("home");
    let mut request = WriteRequest::new(
        home.clone(),
        home,
        "sender".parse().expect("sender"),
        &member.to_string(),
        member.team().clone(),
        SendMessageSource::Inline("task closed by lifecycle fixture".to_owned()),
        None,
        false,
        Some(task.clone()),
        false,
    )
    .expect("close request")
    .with_nudge_mode(NudgeMode::Deferred);
    request.task_op = Some(atm_storage::TaskOp::Close {
        outcome,
        reason: None,
    });
    write_mail_with_runtime(request, &NullObservability, runtime).expect("close task");
    clear_pending_markers(root, runtime, member);
}

#[tokio::test]
async fn idle_member_with_queued_task_is_nudged_once_per_interval() {
    let (_root, _runtime, fake, pump, _store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    pump.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 1);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:30Z").expect("timestamp");
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 1);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:01Z").expect("timestamp");
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 2);
}

#[tokio::test]
async fn active_member_is_never_prompted() {
    let (_root, runtime, fake, pump, _store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Working], false);
    for second in 0..200 {
        *now.lock().expect("clock") = IsoTimestamp::from_str(&format!(
            "2030-01-01T00:{:02}:{:02}Z",
            (second / 60) % 60,
            second % 60
        ))
        .expect("timestamp");
        if second > 0 {
            queue_status_result(&fake, &keys, HerdrAgentStatus::Working);
        }
        pump.tick_once().await;
    }
    assert!(
        prompt_texts(&fake).is_empty(),
        "active members are never prompted"
    );
    assert_eq!(pump.stats().task_reminders, 0);
    assert_eq!(pump.stats().blocked_escalations, 0);
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), keys[0].agent().as_str())
            .await
            .is_empty(),
        "the Herdr-backed active member receives no mail"
    );

    let root = tempfile::tempdir().expect("temporary root");
    let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "active-tmux".parse().expect("team");
    let agent = "tmux-worker";
    let mut member = herdr_member(&team, agent);
    member.metadata_json.clear();
    member.recipient_pane_id = Some(atm_core::types::PaneId::from_cli("%17").expect("pane"));
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member],
            refreshed_at: None,
        })
        .expect("tmux roster");
    let key = atm_storage::MemberKey::new(team.clone(), agent.parse().expect("agent"));
    let rows = task_rows(
        &team,
        &[agent.to_owned()],
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp"),
    );
    let store = Arc::new(atm_storage::DummyTaskStore::with_rows(rows, false));
    let reader: Arc<dyn atm_core::boundary::AsyncTaskLedgerReader + Send + Sync> = store.clone();
    let writer: Arc<dyn atm_core::boundary::TaskStore + Send + Sync> = store;
    let runtime = assembly
        .service_runtime
        .with_async_task_ledger_reader(reader)
        .with_task_store(writer);
    runtime.apply_roster_runtime_observations(
        &team,
        &[
            atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                key.agent().clone(),
                RuntimeMemberState::Active,
                atm_core::protocol::RuntimeObservationSource::Heartbeat,
                IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp"),
            ),
        ],
    );
    let tmux_fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let clock = Arc::new(Mutex::new(
        IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp"),
    ));
    let tmux_pump = pump_with_clock(
        runtime.clone(),
        tmux_fake.clone(),
        RuntimeHealth::default(),
        clock,
    );
    for _ in 0..200 {
        tmux_pump.tick_once().await;
    }
    assert!(prompt_texts(&tmux_fake).is_empty());
    assert_eq!(tmux_pump.stats().task_reminders, 0);
    assert!(daemon_mail_for(&runtime, &team, agent).await.is_empty());
}

#[tokio::test]
async fn poll_failure_produces_no_episode() {
    let (_root, runtime, _seeded_fake, _seeded_pump, _store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    let fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let pump = pump_with_clock(runtime.clone(), fake.clone(), RuntimeHealth::default(), now);
    let roster_before = runtime
        .shared_roster_store_arc()
        .load_roster(keys[0].team())
        .expect("roster before failures");
    for _ in 0..20 {
        fake.queue_list_result(Err(atm_herdr::HerdrError::AgentNotReady));
        pump.tick_once().await;
    }
    assert_eq!(pump.stats().blocked_escalations, 0);
    assert!(prompt_texts(&fake).is_empty());
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), keys[0].agent().as_str())
            .await
            .is_empty()
    );
    assert_eq!(
        runtime
            .shared_roster_store_arc()
            .load_roster(keys[0].team())
            .expect("roster after failures"),
        roster_before,
        "poll failures do not mutate the durable roster"
    );
}

#[tokio::test]
async fn breaker_open_produces_no_escalation_mail() {
    let (_root, runtime, fake, pump, _store, keys, _now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    fake.queue_prompt_result(Err(atm_herdr::HerdrError::ServerUnavailable {
        message: String::new(),
        retry_after: None,
        io_error_kind: None,
    }));
    pump.tick_once().await;
    assert_eq!(pump.stats().breaker_open, 1);
    assert_eq!(pump.stats().blocked_escalations, 0);
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), keys[0].agent().as_str())
            .await
            .is_empty(),
        "opening the Herdr breaker cannot synthesize escalation mail"
    );
}

#[tokio::test]
async fn escalation_mail_does_not_consume_prompt_budget() {
    let mut statuses = vec![HerdrAgentStatus::Idle; 16];
    statuses.push(HerdrAgentStatus::Blocked);
    let (_root, runtime, fake, pump, store, keys, _now) = build_task_only_pump(statuses, false);
    install_escalation_targets(&runtime, store.as_ref(), &keys, &["observer@ax5-task-only"]);
    pump.tick_once().await;
    assert_eq!(prompt_texts(&fake).len(), 16);
    assert_eq!(pump.stats().task_reminders, 16);
    assert_eq!(pump.stats().blocked_escalations, 1);
    assert_eq!(
        daemon_mail_for(
            &runtime,
            keys[16].team(),
            atm_storage::roles::ROLE_TEAM_LEAD,
        )
        .await
        .len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[16].team(), "observer")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn member_turning_active_between_dispose_and_emit_is_not_prompted() {
    let (_root, runtime, _seeded_fake, _seeded_pump, _store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Working], false);
    let inner = runtime
        .async_task_ledger_reader()
        .expect("task ledger reader");
    let hook_runtime = runtime.clone();
    let hook_key = keys[0].clone();
    let hooked = Arc::new(
        atm_storage::testing::InMemoryTaskLedgerReader::delegating_with_open_tasks_hook(
            inner,
            move || {
                hook_runtime.apply_roster_runtime_observations(
                    hook_key.team(),
                    &[
                        atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                            hook_key.agent().clone(),
                            RuntimeMemberState::Active,
                            atm_core::protocol::RuntimeObservationSource::Heartbeat,
                            IsoTimestamp::from_str("2030-01-01T00:00:01Z").expect("timestamp"),
                        ),
                    ],
                );
            },
        ),
    );
    let hooked_runtime = runtime.with_async_task_ledger_reader(hooked);
    let fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    let pump = pump_with_clock(
        hooked_runtime.clone(),
        fake.clone(),
        RuntimeHealth::default(),
        now,
    );
    pump.tick_once().await;
    assert!(prompt_texts(&fake).is_empty());
    assert_eq!(pump.stats().task_reminders, 0);
    assert_eq!(
        hooked_runtime
            .roster_ephemeral_state(keys[0].team(), keys[0].agent())
            .expect("runtime state")
            .runtime
            .state,
        RuntimeMemberState::Active
    );
}

#[tokio::test]
async fn blocked_member_gets_one_message_zero_nudges_per_episode() {
    let (_root, runtime, fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    install_escalation_targets(&runtime, store.as_ref(), &keys, &["observer@ax5-task-only"]);
    for second in 0..50 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:00:{second:02}Z")).expect("timestamp");
        pump.tick_once().await;
        if second < 49 {
            queue_status_result(&fake, &keys, HerdrAgentStatus::Blocked);
        }
    }
    assert!(
        prompt_texts(&fake).is_empty(),
        "blocked members receive no task nudges"
    );
    assert_eq!(pump.stats().task_reminders, 0);
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:00Z").expect("timestamp");
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:01Z").expect("timestamp");
    queue_status_result(&fake, &keys, HerdrAgentStatus::Blocked);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .len(),
        2
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        2
    );
}

#[tokio::test]
async fn offline_member_gets_one_message_zero_nudges_per_episode() {
    let (root, runtime, _seeded_fake, _seeded_pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: keys[0].team().clone(),
            members: vec![bare_member(keys[0].team(), keys[0].agent().as_str())],
            refreshed_at: None,
        })
        .expect("bare CLI roster");
    install_escalation_targets(&runtime, store.as_ref(), &keys, &["observer@ax5-task-only"]);
    let router = crate::storage_and_nudge_router::StorageAndNudgeRouter::new(
        runtime.clone(),
        Arc::new(NullObservability),
        Arc::new(NoEmitterSelector),
        root.path().join("home"),
        crate::RuntimeHealth::default(),
        crate::shared_direct_peer_client().expect("shared direct peer client"),
    );
    let observed_at = *now.lock().expect("clock");
    router
        .dispatch(
            atm_core::api::ApiRequest::new(atm_core::protocol::RequestEnvelope::Heartbeat(
                atm_core::protocol::TeamMemberHeartbeatRequest {
                    observed_pid: None,
                    report: None,
                    team: Some(keys[0].team().clone()),
                    member: Some(keys[0].agent().clone()),

                    observed_at,
                    activity: atm_core::protocol::HeartbeatActivity::SessionEnded,
                },
            )),
            atm_core::AuthenticatedIngress::Local,
            RequestDeadline::after(Duration::from_secs(1)),
        )
        .await
        .expect("offline heartbeat ingress");
    let fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let pump = pump_with_selector(
        runtime.clone(),
        fake.clone(),
        RuntimeHealth::default(),
        now,
        Arc::new(NoEmitterSelector),
    )
    .with_daemon_home(root.path().join("home"));
    for _ in 0..50 {
        pump.tick_once().await;
    }
    assert!(
        fake.calls().is_empty(),
        "the offline member has no Herdr backend"
    );
    assert_eq!(pump.stats().task_reminders, 0);
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn sustained_listing_absence_becomes_offline_after_two_reminder_intervals_once() {
    let (_root, runtime, fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    install_escalation_targets(&runtime, store.as_ref(), &keys, &["observer@ax5-task-only"]);
    runtime.apply_roster_runtime_observations(
        keys[0].team(),
        &[
            atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                keys[0].agent().clone(),
                RuntimeMemberState::Active,
                atm_core::protocol::RuntimeObservationSource::Heartbeat,
                IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
            ),
        ],
    );

    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:01Z").expect("timestamp");
    fake.queue_list_result(Ok(HerdrListOutcome { agents: Vec::new() }));
    pump.tick_once().await;
    assert_eq!(
        runtime
            .roster_ephemeral_state(keys[0].team(), keys[0].agent())
            .expect("first absent observation")
            .runtime
            .state,
        RuntimeMemberState::Active
    );
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .is_empty()
    );

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:00Z").expect("timestamp");
    fake.queue_list_result(Ok(HerdrListOutcome { agents: Vec::new() }));
    pump.tick_once().await;
    assert_eq!(
        runtime
            .roster_ephemeral_state(keys[0].team(), keys[0].agent())
            .expect("pre-threshold observation")
            .runtime
            .state,
        RuntimeMemberState::Active
    );

    for timestamp in ["2030-01-01T00:02:01Z", "2030-01-01T00:03:01Z"] {
        *now.lock().expect("clock") = IsoTimestamp::from_str(timestamp).expect("timestamp");
        fake.queue_list_result(Ok(HerdrListOutcome { agents: Vec::new() }));
        pump.tick_once().await;
    }

    let observation = runtime
        .roster_ephemeral_state(keys[0].team(), keys[0].agent())
        .expect("member observation")
        .runtime;
    assert_eq!(observation.state, RuntimeMemberState::Active);
    assert_eq!(
        atm_core::doctor::effective_activity(
            atm_core::protocol::LaunchKind::Herdr,
            observation.state,
            observation.state_changed_at,
            observation.herdr_status
        )
        .0,
        RuntimeMemberState::Active
    );
    assert!(atm_core::doctor::herdr_absence_episode(observation.herdr_status).is_some());
    assert_eq!(pump.stats().task_reminders, 0);
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn dormant_offline_member_escalates_once_when_a_task_arrives() {
    let (root, runtime, fake, pump, key, _tasks, now) = build_real_task_pump(&[]);

    // Establish a normal observation, then drive a sustained absence with
    // exact clock values. There is no task during this outage, so it must not
    // consume an escalation episode or emit mail.
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:01Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:01Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    assert_eq!(
        runtime
            .roster_ephemeral_state(key.team(), key.agent())
            .expect("offline observation")
            .runtime
            .state,
        RuntimeMemberState::Unknown
    );
    assert!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty(),
        "a dormant outage has no escalation recipient mail"
    );

    let task: TaskId = "LIFE-DORMANT-OFFLINE".parse().expect("task id");
    queue_task_message(
        root.path(),
        &runtime,
        key.team(),
        key.agent().as_str(),
        task,
    );
    clear_pending_markers(root.path(), &runtime, &key);

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:02Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1,
        "the open task turns the ongoing offline state into one escalation"
    );

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:03:02Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1,
        "the ongoing offline episode remains a single escalation"
    );
}

#[tokio::test]
async fn active_member_with_open_task_escalates_once_after_going_offline() {
    let (_root, runtime, fake, pump, key, _tasks, now) =
        build_real_task_pump(&["LIFE-ACTIVE-TO-OFFLINE"]);

    // The fixture's first response is Idle. Drive a concrete Active
    // observation, then omit only the worker while keeping the lead visible.
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:01Z").expect("timestamp");
    queue_worker_and_lead_statuses(
        &fake,
        &key,
        HerdrAgentStatus::Working,
        HerdrAgentStatus::Idle,
    );
    pump.tick_once().await;
    assert!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty(),
        "active work does not escalate"
    );

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:02Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:02Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    assert_eq!(
        runtime
            .roster_ephemeral_state(key.team(), key.agent())
            .expect("offline observation")
            .runtime
            .state,
        RuntimeMemberState::Unknown
    );
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1,
        "the active task holder emits exactly one offline escalation"
    );

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:03:02Z").expect("timestamp");
    queue_lead_only_status(&fake);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1,
        "the same offline episode is not repeated"
    );
}

#[tokio::test]
async fn daemon_restart_does_not_reescalate_ongoing_episode() {
    let (root, runtime, fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2026-01-01T00:00:00Z").expect("timestamp");
    install_escalation_targets(&runtime, store.as_ref(), &keys, &["observer@ax5-task-only"]);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );

    let durable_reader = runtime.async_mailbox_reader().expect("durable reader");
    let counting_reader = Arc::new(atm_storage::testing::InMemoryMailboxReader::delegating(
        durable_reader.clone(),
    ));
    let restarted_runtime = runtime
        .clone()
        .with_async_mailbox_reader(counting_reader.clone());
    let restarted_fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    for _ in 0..50 {
        queue_status_result(&restarted_fake, &keys, HerdrAgentStatus::Blocked);
    }
    let restarted = pump_with_clock(
        restarted_runtime,
        restarted_fake.clone(),
        RuntimeHealth::default(),
        now,
    )
    .with_daemon_home(root.path().join("home"));
    for _ in 0..50 {
        restarted.tick_once().await;
    }
    assert!(prompt_texts(&fake).is_empty());
    assert!(prompt_texts(&restarted_fake).is_empty());
    assert_eq!(
        counting_reader.list_call_count(),
        2,
        "one read per target at restart"
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD,)
            .await
            .len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn recovered_then_reblocked_episode_is_reported_again() {
    let (_root, runtime, fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    let first_since = *now.lock().expect("clock");
    *now.lock().expect("clock") = first_since;
    install_escalation_targets(&runtime, store.as_ref(), &keys, &[]);
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:01Z").expect("timestamp");
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;
    let second_since = IsoTimestamp::from_str("2030-01-01T00:00:02Z").expect("timestamp");
    *now.lock().expect("clock") = second_since;
    queue_status_result(&fake, &keys, HerdrAgentStatus::Blocked);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        1,
        "only the recovered idle tick may prompt"
    );
    let mail = daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD).await;
    assert_eq!(mail.len(), 2);
    assert!(
        mail.iter()
            .any(|message| message.envelope.text.contains(&first_since.to_string()))
    );
    assert!(
        mail.iter()
            .any(|message| message.envelope.text.contains(&second_since.to_string()))
    );
}

#[tokio::test]
async fn recipients_only_episode_is_not_duplicated_after_restart() {
    let (root, runtime, _fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2026-01-01T00:00:00Z").expect("timestamp");
    let mut lead_a = bare_member(keys[0].team(), "lead-a");
    lead_a.agent_type = atm_storage::AgentType::Lead;
    let mut lead_b = bare_member(keys[0].team(), "lead-b");
    lead_b.agent_type = atm_storage::AgentType::Lead;
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: keys[0].team().clone(),
            members: vec![
                herdr_member(keys[0].team(), keys[0].agent().as_str()),
                lead_a,
                lead_b,
                bare_member(keys[0].team(), "observer"),
            ],
            refreshed_at: None,
        })
        .expect("ambiguous-lead roster");
    let observer = "observer@ax5-task-only"
        .parse::<atm_core::address::AgentAddress>()
        .expect("observer address");
    store
        .add_escalation_recipient(
            &atm_storage::EscalationScope::Team(keys[0].team().clone()),
            &observer,
            *now.lock().expect("clock"),
        )
        .expect("recipient");
    pump.tick_once().await;
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), "lead-a")
            .await
            .is_empty()
    );
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), "lead-b")
            .await
            .is_empty()
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );

    let durable_reader = runtime.async_mailbox_reader().expect("durable reader");
    let counting_reader = Arc::new(atm_storage::testing::InMemoryMailboxReader::delegating(
        durable_reader,
    ));
    let restarted_runtime = runtime
        .clone()
        .with_async_mailbox_reader(counting_reader.clone());
    let restarted_fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    queue_status_result(&restarted_fake, &keys, HerdrAgentStatus::Blocked);
    let restarted = pump_with_clock(
        restarted_runtime,
        restarted_fake,
        RuntimeHealth::default(),
        now,
    )
    .with_daemon_home(root.path().join("home"));
    restarted.tick_once().await;
    assert_eq!(counting_reader.list_call_count(), 1);
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), "observer")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn terminal_admission_delivers_only_to_recipient_missing_current_epoch_mail() {
    let (root, runtime, _fake, _pump, store, keys, _now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    let source = &keys[0];
    let episode_started =
        IsoTimestamp::from_str("2020-01-01T00:00:00Z").expect("fixed episode epoch");
    let mut lead = bare_member(source.team(), "lead-a");
    lead.agent_type = atm_storage::AgentType::Lead;
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: source.team().clone(),
            members: vec![herdr_member(source.team(), source.agent().as_str()), lead],
            refreshed_at: None,
        })
        .expect("initial terminal roster");
    runtime.apply_roster_runtime_observations(
        source.team(),
        &[
            atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                source.agent().clone(),
                RuntimeMemberState::Offline,
                atm_core::protocol::RuntimeObservationSource::Heartbeat,
                episode_started,
            ),
        ],
    );

    let home = root.path().join("home");
    let first = write_current_herdr_terminal_escalation_with_runtime(
        home.clone(),
        source,
        &NullObservability,
        &runtime,
    )
    .expect("first terminal admission");
    assert_eq!(first.recipients_written(), 1);
    assert_eq!(
        daemon_mail_for(&runtime, source.team(), "lead-a")
            .await
            .len(),
        1
    );

    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: source.team().clone(),
            members: vec![
                herdr_member(source.team(), source.agent().as_str()),
                {
                    let mut lead = bare_member(source.team(), "lead-a");
                    lead.agent_type = atm_storage::AgentType::Lead;
                    lead
                },
                bare_member(source.team(), "observer-b"),
            ],
            refreshed_at: None,
        })
        .expect("expanded terminal roster");
    let observer = "observer-b@ax5-task-only"
        .parse::<atm_core::address::AgentAddress>()
        .expect("observer address");
    store
        .add_escalation_recipient(
            &atm_storage::EscalationScope::Team(source.team().clone()),
            &observer,
            episode_started,
        )
        .expect("second terminal recipient");

    let second = write_current_herdr_terminal_escalation_with_runtime(
        home,
        source,
        &NullObservability,
        &runtime,
    )
    .expect("mixed-recipient terminal admission");
    assert_eq!(second.recipients_written(), 1);
    assert_eq!(
        daemon_mail_for(&runtime, source.team(), "lead-a")
            .await
            .len(),
        1,
        "the current-epoch delivery for the first recipient is retained"
    );
    assert_eq!(
        daemon_mail_for(&runtime, source.team(), "observer-b")
            .await
            .len(),
        1,
        "the recipient without a current-epoch delivery receives one"
    );
}

#[tokio::test]
async fn episode_message_summary_and_body() {
    let (_root, runtime, _fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2026-01-01T00:00:00Z").expect("timestamp");
    install_escalation_targets(&runtime, store.as_ref(), &keys, &[]);
    pump.tick_once().await;
    let mail = daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD).await;
    assert_eq!(mail.len(), 1);
    assert_eq!(
        mail[0].envelope.summary.as_deref(),
        Some("escalation:blocked_escalated:ax5-agent-00@ax5-task-only")
    );
    assert!(
        mail[0]
            .envelope
            .text
            .contains("since 2026-01-01T00:00:00+00:00")
    );
}

#[tokio::test]
async fn escalation_mail_is_deferred_and_sets_a_queue_marker() {
    let (_root, runtime, _fake, pump, store, keys, _now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    install_escalation_targets(&runtime, store.as_ref(), &keys, &[]);

    pump.tick_once().await;

    let lead = atm_storage::MemberKey::new(
        keys[0].team().clone(),
        atm_storage::roles::ROLE_TEAM_LEAD
            .parse()
            .expect("lead agent"),
    );
    assert_eq!(
        daemon_mail_for(&runtime, keys[0].team(), lead.agent().as_str())
            .await
            .len(),
        1
    );
    assert!(
        runtime
            .pending_nudge_store()
            .expect("pending store")
            .claim_next_pending(&lead)
            .expect("claim pending marker")
            .is_some(),
        "deferred escalation mail must set a queue marker so the pump nudges the lead's pane"
    );
}

#[tokio::test]
async fn terminal_escalation_is_not_prompted_when_marker_reservation_fails() {
    let (root, runtime, fake, pump, store, keys, _now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    install_escalation_targets(&runtime, store.as_ref(), &keys, &[]);
    enable_herdr_for_escalation_lead(&runtime, keys[0].team());
    pump.tick_once().await;

    let lead = atm_storage::MemberKey::new(
        keys[0].team().clone(),
        atm_storage::roles::ROLE_TEAM_LEAD
            .parse()
            .expect("lead agent"),
    );
    let terminal_message = daemon_mail_for(&runtime, keys[0].team(), lead.agent().as_str())
        .await
        .into_iter()
        .find(|message| {
            message
                .envelope
                .summary
                .as_deref()
                .is_some_and(|summary| summary.starts_with("escalation:"))
        })
        .expect("daemon escalation to the lead");
    assert!(atm_core::nudge_dispatch::is_terminal_escalation_message(
        &terminal_message
    ));

    atm_runtime_test_support::install_sqlite_terminal_reservation_failure(
        root.path().join("runtime/mail.sqlite3"),
    )
    .expect("install deterministic marker-reservation failure");
    queue_idle_result(&fake, &lead);
    pump.tick_once().await;

    assert!(
        prompt_texts(&fake).is_empty(),
        "the external one-shot notification must not be accepted when its durable terminal reservation fails"
    );
    let (marker, _) = atm_runtime_test_support::inspect_pending_marker_state_for_test(
        root.path().join("runtime/mail.sqlite3"),
        lead.team().as_str(),
        lead.agent().as_str(),
        terminal_message.message_key.as_str(),
    )
    .expect("inspect retryable marker");
    assert!(
        marker.is_some(),
        "the failed reservation leaves the escalation queued for a later attempt"
    );
}

#[tokio::test]
async fn uncertain_terminal_handoff_error_keeps_the_marker_reserved() {
    let (root, runtime, fake, pump, store, keys, _now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    install_escalation_targets(&runtime, store.as_ref(), &keys, &[]);
    enable_herdr_for_escalation_lead(&runtime, keys[0].team());
    pump.tick_once().await;

    let lead = atm_storage::MemberKey::new(
        keys[0].team().clone(),
        atm_storage::roles::ROLE_TEAM_LEAD
            .parse()
            .expect("lead agent"),
    );
    let terminal_message = daemon_mail_for(&runtime, keys[0].team(), lead.agent().as_str())
        .await
        .into_iter()
        .find(|message| {
            message
                .envelope
                .summary
                .as_deref()
                .is_some_and(|summary| summary.starts_with("escalation:"))
        })
        .expect("daemon escalation to the lead");
    assert!(atm_core::nudge_dispatch::is_terminal_escalation_message(
        &terminal_message
    ));

    fake.queue_prompt_result(Err(atm_herdr::HerdrError::ServerUnavailable {
        message: "response lost after handoff".to_owned(),
        retry_after: None,
        io_error_kind: None,
    }));
    queue_idle_result(&fake, &lead);
    pump.tick_once().await;

    let (marker, _) = atm_runtime_test_support::inspect_pending_marker_state_for_test(
        root.path().join("runtime/mail.sqlite3"),
        lead.team().as_str(),
        lead.agent().as_str(),
        terminal_message.message_key.as_str(),
    )
    .expect("inspect reserved marker");
    assert!(
        marker.is_none(),
        "uncertain delivery must remain terminal; marker={marker:?}, prompts={:?}, stats={:?}",
        prompt_texts(&fake),
        pump.stats()
    );
    let prompts_after_error = prompt_texts(&fake);
    assert_eq!(prompts_after_error.len(), 1, "one handoff attempt was made");

    queue_idle_result(&fake, &lead);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake),
        prompts_after_error,
        "the ambiguous error must not requeue a possibly accepted notification"
    );
}

#[tokio::test]
async fn production_escalation_admission_is_one_shot_and_preserves_task_reminders() {
    let (root, runtime, fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Blocked], false);
    let worker = keys[0].clone();
    let team = worker.team().clone();
    let lead = atm_storage::MemberKey::new(
        team.clone(),
        atm_storage::roles::ROLE_TEAM_LEAD
            .parse()
            .expect("lead agent"),
    );
    let task_id: atm_core::types::TaskId = "AX5-TASK-00".parse().expect("task id");
    install_escalation_targets(&runtime, store.as_ref(), &keys, &[]);
    enable_herdr_for_escalation_lead(&runtime, &team);

    // The first pump tick observes the worker's real blocked state with an
    // open task; production admission creates the durable terminal mail.
    pump.tick_once().await;
    assert_eq!(pump.stats().blocked_escalations, 1);
    assert_eq!(pump.stats().task_reminders, 0);
    let first_episode_mail = daemon_mail_for(&runtime, &team, lead.agent().as_str()).await;
    assert_eq!(
        first_episode_mail.len(),
        1,
        "one admission per blocked episode"
    );
    let first_escalation = &first_episode_mail[0];
    assert!(atm_core::nudge_dispatch::is_terminal_escalation_message(
        first_escalation
    ));
    let first_escalation_id = first_escalation
        .message_key
        .as_atm_message_id()
        .expect("escalation id");
    let first_escalation_id_text = first_escalation_id.to_string();
    assert!(
        super::pending_state(root.path(), &lead, first_escalation_id)
            .0
            .is_some(),
        "production admission stores the terminal message's wake marker"
    );

    queue_worker_and_lead_statuses(
        &fake,
        &worker,
        HerdrAgentStatus::Blocked,
        HerdrAgentStatus::Idle,
    );
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        1,
        "the lead receives one handoff"
    );
    assert!(prompt_texts(&fake)[0].contains(&first_escalation_id_text));
    assert_eq!(
        super::pending_state(root.path(), &lead, first_escalation_id).0,
        None,
        "accepted terminal handoff clears the marker"
    );

    for _ in 0..3 {
        queue_worker_and_lead_statuses(
            &fake,
            &worker,
            HerdrAgentStatus::Blocked,
            HerdrAgentStatus::Idle,
        );
        pump.tick_once().await;
    }
    assert_eq!(prompt_texts(&fake).len(), 1, "the episode is not replayed");
    assert_eq!(
        daemon_mail_for(&runtime, &team, lead.agent().as_str())
            .await
            .len(),
        1,
        "blocked polling does not admit another notification in the same episode"
    );

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:00Z").expect("reminder time");
    queue_worker_and_lead_statuses(
        &fake,
        &worker,
        HerdrAgentStatus::Idle,
        HerdrAgentStatus::Idle,
    );
    pump.tick_once().await;
    assert_eq!(
        pump.stats().task_reminders,
        1,
        "recovery resumes task reminders"
    );
    let prompts = prompt_texts(&fake);
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].starts_with(&format!("<atm task=\"{}\" open=", task_id.as_str())));
    assert!(prompts[1].contains(" ready "));
    assert_eq!(
        daemon_mail_for(&runtime, &team, lead.agent().as_str())
            .await
            .len(),
        1,
        "recovery does not duplicate the completed escalation"
    );
}

#[tokio::test]
async fn tenth_reminder_escalates_once_and_holds_the_same_assignment() {
    let (_root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-TENTH"]);
    for minute in 0..10 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(&fake, &key);
        }
        pump.tick_once().await;
    }
    queue_idle_result(&fake, &key);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:10:00Z").expect("timestamp");
    pump.tick_once().await;
    let store = runtime.task_store().expect("task store");
    let row = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(row.reminder_count, 10);
    assert_eq!(row.lead_notified_count, 1);
    assert_eq!(prompt_texts(&fake).len(), 10);
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1
    );

    // The escalation mail is deferred daemon-originated mail, delivered as a
    // herdr nudge by the queue-wake pump rather than sent inline.
    let lead = atm_storage::MemberKey::new(
        key.team().clone(),
        atm_storage::roles::ROLE_TEAM_LEAD
            .parse()
            .expect("lead agent"),
    );
    assert!(
        runtime
            .pending_nudge_store()
            .expect("pending store")
            .claim_next_pending(&lead)
            .expect("claim pending marker")
            .is_some(),
        "the first stall escalation must set a queue marker for the lead"
    );

    // A persistent idle roster must not create a second reminder or lead
    // burst for the same unstarted assignment.
    for minute in 11..=20 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        queue_idle_result(&fake, &key);
        pump.tick_once().await;
    }
    assert_eq!(prompt_texts(&fake).len(), 10);
    queue_idle_result(&fake, &key);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:21:00Z").expect("timestamp");
    pump.tick_once().await;
    let row = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(row.reminder_count, 10);
    assert_eq!(row.lead_notified_count, 1);
    assert_eq!(
        prompt_texts(&fake).len(),
        10,
        "the assignment remains held after its one escalation"
    );
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1,
        "a continued idle observation cannot create another lead notification"
    );

    // Another accepted idle observation still leaves the task held.
    queue_idle_result(&fake, &key);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:22:00Z").expect("timestamp");
    pump.tick_once().await;
    let row = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(row.reminder_count, 10);
    assert_eq!(row.lead_notified_count, 1);
    assert_eq!(prompt_texts(&fake).len(), 10);
}

#[tokio::test]
async fn started_task_with_idle_roster_has_no_reminder_or_lead_burst() {
    let (root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-ACTIVE-IDLE"]);
    start_task(root.path(), &runtime, &key, tasks[0].clone());
    let store = runtime.task_store().expect("task store");
    assert_eq!(
        store
            .load_task(key.team(), &tasks[0])
            .expect("task")
            .expect("row")
            .state,
        TaskState::Active
    );

    for minute in 0..=21 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        queue_idle_result(&fake, &key);
        pump.tick_once().await;
    }

    let row = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(row.reminder_count, 0);
    assert_eq!(row.lead_notified_count, 0);
    assert!(prompt_texts(&fake).is_empty());
    assert!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn start_during_exact_task_lookup_cancels_stale_stall_escalation() {
    let (root, runtime, fake, pump, key, tasks, now) =
        build_real_task_pump(&["LIFE-START-DURING-LOOKUP"]);
    for minute in 0..10 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(&fake, &key);
        }
        pump.tick_once().await;
    }
    let store = runtime.task_store().expect("task store");
    let pending = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(
        (pending.reminder_count, pending.lead_notified_count),
        (10, 0)
    );

    let root_path = root.path().to_path_buf();
    let start_runtime = runtime.clone();
    let start_key = key.clone();
    let start_task_id = tasks[0].clone();
    let reader = Arc::new(
        atm_storage::testing::InMemoryTaskLedgerReader::delegating_with_load_task_hook(
            runtime.async_task_ledger_reader().expect("task reader"),
            move || {
                start_task(
                    &root_path,
                    &start_runtime,
                    &start_key,
                    start_task_id.clone(),
                )
            },
        ),
    );
    let checked_runtime = runtime.clone().with_async_task_ledger_reader(reader);
    let checked_pump = pump_with_clock(
        checked_runtime,
        fake.clone(),
        RuntimeHealth::default(),
        Arc::clone(&now),
    )
    .with_daemon_home(root.path().join("home"));
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:10:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    checked_pump.tick_once().await;

    let started = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(started.state, TaskState::Active);
    assert_eq!(started.lead_notified_count, 0);
    assert!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty()
    );
    assert_eq!(prompt_texts(&fake).len(), 10);
}

#[tokio::test]
async fn close_during_exact_task_lookup_cancels_stale_stall_escalation() {
    let (root, runtime, fake, pump, key, tasks, now) =
        build_real_task_pump(&["LIFE-CLOSE-DURING-LOOKUP"]);
    for minute in 0..10 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(&fake, &key);
        }
        pump.tick_once().await;
    }
    let store = runtime.task_store().expect("task store");
    let pending = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(
        (pending.reminder_count, pending.lead_notified_count),
        (10, 0)
    );

    let root_path = root.path().to_path_buf();
    let close_runtime = runtime.clone();
    let close_key = key.clone();
    let close_task_id = tasks[0].clone();
    let reader = Arc::new(
        atm_storage::testing::InMemoryTaskLedgerReader::delegating_with_load_task_hook(
            runtime.async_task_ledger_reader().expect("task reader"),
            move || {
                close_real_task(
                    &root_path,
                    &close_runtime,
                    &close_key,
                    &close_task_id,
                    atm_storage::TaskCloseOutcome::Completed,
                );
            },
        ),
    );
    let checked_runtime = runtime.clone().with_async_task_ledger_reader(reader);
    let checked_pump = pump_with_clock(
        checked_runtime,
        fake.clone(),
        RuntimeHealth::default(),
        Arc::clone(&now),
    )
    .with_daemon_home(root.path().join("home"));
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:10:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    checked_pump.tick_once().await;

    let closed = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(
        closed.state,
        TaskState::Complete(atm_storage::TaskCloseOutcome::Completed)
    );
    assert_eq!(closed.lead_notified_count, 0);
    assert!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty()
    );
    assert_eq!(prompt_texts(&fake).len(), 10);
}

#[tokio::test]
async fn sustained_runtime_activity_does_not_rearm_reported_assignment() {
    let (_root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-STALL-LATCH"]);
    drive_task_to_stall(&pump, &fake, &key, &now).await;
    let store = runtime.task_store().expect("task store");
    let stalled = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(
        (stalled.reminder_count, stalled.lead_notified_count),
        (10, 1)
    );

    for minute in [11, 12] {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
        pump.tick_once().await;
    }
    let reset = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!((reset.reminder_count, reset.lead_notified_count), (0, 1));

    for minute in 13..=24 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        queue_idle_result(&fake, &key);
        pump.tick_once().await;
    }
    let held = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!((held.reminder_count, held.lead_notified_count), (0, 1));
    assert_eq!(prompt_texts(&fake).len(), 10);
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn escalation_recipient_read_error_holds_and_warns_once_per_tick() {
    let (_root, runtime, fake, pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    let task_id: TaskId = "AX5-TASK-00".parse().expect("task id");
    for minute in 0..10 {
        let at =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        store
            .record_reminder(
                &keys[0],
                &task_id,
                at,
                atm_storage::ReminderOutcome::Emitted,
            )
            .expect("seed reminder");
    }
    store.set_fail_escalation_recipient_reads(true);
    let warnings = WarningLayer::default();

    for tick in 0..2 {
        if tick > 0 {
            queue_idle_result(&fake, &keys[0]);
        }
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{}:00Z", tick + 10)).expect("timestamp");
        pump.tick_once()
            .with_subscriber(tracing_subscriber::Registry::default().with(warnings.clone()))
            .await;
        let row = store.row(&keys[0], &task_id);
        assert_eq!(row.reminder_count, 10);
        assert_eq!(
            row.lead_notified_count, 0,
            "failed target reads are non-terminal"
        );
        let target_warnings = warnings
            .events
            .lock()
            .expect("warning events")
            .iter()
            .filter(|(action, outcome)| action == "escalation_target_load" && outcome == "failed")
            .count();
        assert_eq!(
            target_warnings,
            tick + 1,
            "one target-read warning per tick"
        );
    }
    assert!(prompt_texts(&fake).is_empty());
    assert_eq!(pump.stats().lead_notifications, 0);
    assert!(
        daemon_mail_for(&runtime, keys[0].team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty()
    );
}

async fn drive_task_to_stall(
    pump: &HerdrQueueWakePump,
    fake: &Arc<atm_herdr::testing::FakeHerdrProcessAdapter>,
    key: &atm_storage::MemberKey,
    now: &Arc<Mutex<IsoTimestamp>>,
) {
    for minute in 0..=10 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(fake, key);
        }
        pump.tick_once().await;
    }
}

#[tokio::test]
async fn tenth_reminder_with_zero_leads_escalates_to_recipients_once_then_silence() {
    let (_root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-NO-LEAD"]);
    let mut roster = runtime
        .shared_roster_store_arc()
        .load_roster(key.team())
        .expect("roster");
    roster
        .members
        .retain(|member| member.agent_type != atm_storage::AgentType::Lead);
    roster.members.push(bare_member(key.team(), "observer"));
    runtime
        .shared_roster_store_arc()
        .save_roster(&roster)
        .expect("zero-lead roster");
    assert!(
        runtime
            .task_store()
            .expect("task store")
            .effective_escalation_recipients(key.team())
            .expect("escalation recipients")
            .is_empty()
    );
    runtime
        .task_store()
        .expect("task store")
        .add_escalation_recipient(
            &atm_storage::EscalationScope::Team(key.team().clone()),
            &"observer@lifecycle-team".parse().expect("recipient"),
            *now.lock().expect("clock"),
        )
        .expect("escalation recipient");

    drive_task_to_stall(&pump, &fake, &key, &now).await;
    assert_eq!(
        runtime
            .task_store()
            .expect("task store")
            .load_task(key.team(), &tasks[0])
            .expect("task")
            .expect("row")
            .lead_notified_count,
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), "observer")
            .await
            .len(),
        1
    );
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:11:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), "observer")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn tenth_reminder_with_no_targets_records_terminal_audit() {
    let (_root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-NO-TARGETS"]);
    let mut roster = runtime
        .shared_roster_store_arc()
        .load_roster(key.team())
        .expect("roster");
    roster
        .members
        .retain(|member| member.agent_type != atm_storage::AgentType::Lead);
    runtime
        .shared_roster_store_arc()
        .save_roster(&roster)
        .expect("zero-lead roster");
    let recipients = ["worker", "sender", atm_storage::roles::ROLE_TEAM_LEAD];

    drive_task_to_stall(&pump, &fake, &key, &now).await;
    assert_eq!(
        runtime
            .task_store()
            .expect("task store")
            .load_task(key.team(), &tasks[0])
            .expect("task")
            .expect("row")
            .lead_notified_count,
        1
    );
    for recipient in recipients {
        assert!(
            daemon_stalled_mail_for(&runtime, key.team(), recipient)
                .await
                .is_empty(),
            "no escalation mail should be written to {recipient}"
        );
    }

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:11:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    // Even without configured targets, the durable terminal audit holds the
    // same assignment after its one escalation attempt.
    assert_eq!(prompt_texts(&fake).len(), 10);
    assert_eq!(
        runtime
            .task_store()
            .expect("task store")
            .load_task(key.team(), &tasks[0])
            .expect("task")
            .expect("row")
            .lead_notified_count,
        1
    );
    for recipient in recipients {
        assert!(
            daemon_stalled_mail_for(&runtime, key.team(), recipient)
                .await
                .is_empty(),
            "the next tick should remain silent for {recipient}"
        );
    }
}

#[tokio::test]
async fn tenth_reminder_with_two_leads_escalates_to_each_once_then_silence() {
    let (_root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-TWO-LEADS"]);
    let mut roster = runtime
        .shared_roster_store_arc()
        .load_roster(key.team())
        .expect("roster");
    roster
        .members
        .retain(|member| member.agent_type != atm_storage::AgentType::Lead);
    for name in ["lead-a", "lead-b"] {
        let mut lead = bare_member(key.team(), name);
        lead.agent_type = atm_storage::AgentType::Lead;
        roster.members.push(lead);
    }
    runtime
        .shared_roster_store_arc()
        .save_roster(&roster)
        .expect("two-lead roster");

    drive_task_to_stall(&pump, &fake, &key, &now).await;
    assert_eq!(
        runtime
            .task_store()
            .expect("task store")
            .load_task(key.team(), &tasks[0])
            .expect("task")
            .expect("row")
            .lead_notified_count,
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), "lead-a").await.len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), "lead-b").await.len(),
        1
    );
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:11:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), "lead-a").await.len(),
        1
    );
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), "lead-b").await.len(),
        1
    );
}

#[tokio::test]
async fn close_of_stalled_task_resumes_nudging_on_next_task() {
    let (root, runtime, fake, pump, key, tasks, now) =
        build_real_task_pump(&["LIFE-FIRST", "LIFE-SECOND"]);
    for minute in 0..=10 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(&fake, &key);
        }
        pump.tick_once().await;
    }
    close_real_task(
        root.path(),
        &runtime,
        &key,
        &tasks[0],
        atm_storage::TaskCloseOutcome::Completed,
    );
    let store = runtime.task_store().expect("task store");
    let next_before = store
        .load_task(key.team(), &tasks[1])
        .expect("next task")
        .expect("next row");
    assert_eq!(next_before.reminder_count, 0);
    assert_eq!(next_before.lead_notified_count, 0);
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:11:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    let next_after = store
        .load_task(key.team(), &tasks[1])
        .expect("next task")
        .expect("next row");
    assert_eq!(next_after.reminder_count, 1);
    assert_eq!(next_after.lead_notified_count, 0);
    assert_eq!(next_after.state, TaskState::Assigned);
    assert_eq!(prompt_texts(&fake).len(), 11);
}

#[tokio::test]
async fn reopen_of_stalled_task_escalates_again_at_threshold() {
    let (root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-REOPEN"]);
    for minute in 0..=10 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(&fake, &key);
        }
        pump.tick_once().await;
    }
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1
    );
    close_real_task(
        root.path(),
        &runtime,
        &key,
        &tasks[0],
        atm_storage::TaskCloseOutcome::Completed,
    );
    queue_task_message(
        root.path(),
        &runtime,
        key.team(),
        key.agent().as_str(),
        tasks[0].clone(),
    );
    let store = runtime.task_store().expect("task store");
    let reopened = store
        .load_task(key.team(), &tasks[0])
        .expect("reopened task")
        .expect("reopened row");
    assert_eq!(reopened.state, TaskState::Assigned);
    assert_eq!(reopened.reminder_count, 0);
    assert_eq!(reopened.lead_notified_count, 0);

    for minute in 20..=30 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        queue_idle_result(&fake, &key);
        pump.tick_once().await;
    }
    let escalated_again = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(escalated_again.reminder_count, 10);
    assert_eq!(escalated_again.lead_notified_count, 1);
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        2
    );
}

#[tokio::test]
async fn task_prompt_records_reminder_without_start_or_receipt() {
    let (_root, runtime, fake, pump, key, task, now) = build_task_handoff_pump();
    task_assignment_message_id(&runtime, &key, &task).await;
    let team = key.team().clone();

    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        1,
        "the queued assignment wakes once"
    );
    assert_eq!(
        runtime
            .task_store()
            .expect("store")
            .load_task(&team, &task)
            .expect("task")
            .expect("row")
            .state,
        TaskState::Assigned,
        "prompt delivery does not start the task"
    );
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:01Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        2,
        "the due task reminder is emitted once"
    );
    let store = runtime.task_store().expect("store");
    assert_eq!(
        store
            .load_task(&team, &task)
            .expect("task")
            .expect("row")
            .state,
        TaskState::Assigned
    );
    let events = store
        .list_task_events(&team, &task, None)
        .expect("task events");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event == atm_storage::TaskEventKind::Started)
            .count(),
        0,
        "prompt delivery writes no started event"
    );
    let reader = runtime.async_mailbox_reader().expect("mailbox reader");
    let receipts = reader
        .list_messages(
            atm_storage::MailboxScope::new(team.clone(), "sender".parse().expect("assigner")),
            atm_storage::MessageQuery {
                team: team.clone(),
                agent: "sender".parse().expect("assigner"),
                sender: Some("atm-daemon".parse().expect("daemon")),
                task_id: Some(task.clone()),
                limit: None,
            },
            atm_storage::ReadDeadline::new(std::time::Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("read assigner mailbox");
    assert!(receipts.is_empty());

    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:02Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        3,
        "a genuinely due active-task reminder is emitted"
    );
    let events_after = store
        .list_task_events(&team, &task, None)
        .expect("task events after retry");
    assert_eq!(
        events_after
            .iter()
            .filter(|event| event.event == atm_storage::TaskEventKind::Started)
            .count(),
        0
    );
    let receipts_after = reader
        .list_messages(
            atm_storage::MailboxScope::new(team.clone(), "sender".parse().expect("assigner")),
            atm_storage::MessageQuery {
                team,
                agent: "sender".parse().expect("assigner"),
                sender: Some("atm-daemon".parse().expect("daemon")),
                task_id: Some(task),
                limit: None,
            },
            atm_storage::ReadDeadline::new(std::time::Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("read assigner mailbox after retry");
    assert_eq!(
        receipts_after.len(),
        0,
        "a prompted task has no daemon-authored start receipt"
    );
}

#[tokio::test]
async fn repeated_prompt_handoff_sends_no_daemon_task_receipt() {
    let (_root, runtime, fake, pump, key, task, now) = build_task_handoff_pump();
    task_assignment_message_id(&runtime, &key, &task).await;
    let team = key.team().clone();
    pump.tick_once().await;
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:01Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    let store = runtime.task_store().expect("store");
    assert_eq!(
        store
            .load_task(&team, &task)
            .expect("task")
            .expect("row")
            .state,
        TaskState::Assigned
    );
    let starts_before = store
        .list_task_events(&team, &task, None)
        .expect("events")
        .iter()
        .filter(|event| event.event == atm_storage::TaskEventKind::Started)
        .count();
    let reader = runtime.async_mailbox_reader().expect("mailbox reader");
    let receipt_query = || atm_storage::MessageQuery {
        team: team.clone(),
        agent: "sender".parse().expect("assigner"),
        sender: Some("atm-daemon".parse().expect("daemon")),
        task_id: Some(task.clone()),
        limit: None,
    };
    let receipts_before = reader
        .list_messages(
            atm_storage::MailboxScope::new(team.clone(), "sender".parse().expect("assigner")),
            receipt_query(),
            atm_storage::ReadDeadline::new(std::time::Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("receipts")
        .len();
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:02Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        prompt_texts(&fake).len(),
        3,
        "the active head still receives its due reminder"
    );
    assert_eq!(
        store
            .list_task_events(&team, &task, None)
            .expect("events")
            .iter()
            .filter(|event| event.event == atm_storage::TaskEventKind::Started)
            .count(),
        starts_before
    );
    let receipts_after = reader
        .list_messages(
            atm_storage::MailboxScope::new(team.clone(), "sender".parse().expect("assigner")),
            receipt_query(),
            atm_storage::ReadDeadline::new(std::time::Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("receipts")
        .len();
    assert_eq!(
        receipts_after, receipts_before,
        "active tasks receive no second handoff receipt"
    );
}

#[tokio::test]
async fn missing_assigner_does_not_create_an_owed_daemon_start() {
    let (_root, runtime, fake, pump, key, task, now) = build_task_handoff_pump();
    task_assignment_message_id(&runtime, &key, &task).await;
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: key.team().clone(),
            members: vec![herdr_member(key.team(), key.agent().as_str())],
            refreshed_at: None,
        })
        .expect("temporarily remove assigner");
    pump.tick_once().await;
    let store = runtime.task_store().expect("task store");
    let failed = store
        .load_task(key.team(), &task)
        .expect("task")
        .expect("row");
    assert_eq!(failed.state, TaskState::Assigned);
    assert_eq!(failed.reminder_count, 1);
    assert_eq!(prompt_texts(&fake).len(), 1);

    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: key.team().clone(),
            members: vec![
                herdr_member(key.team(), key.agent().as_str()),
                bare_member(key.team(), "sender"),
            ],
            refreshed_at: None,
        })
        .expect("restore assigner");
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:00:01Z").expect("timestamp");
    queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
    pump.tick_once().await;
    let still_assigned = store
        .load_task(key.team(), &task)
        .expect("task")
        .expect("row");
    assert_eq!(still_assigned.state, TaskState::Assigned);
    assert_eq!(still_assigned.reminder_count, 1);
    assert_eq!(
        prompt_texts(&fake).len(),
        1,
        "an active roster observation emits no second prompt"
    );
    assert_eq!(
        store
            .list_task_events(key.team(), &task, None)
            .expect("events")
            .iter()
            .filter(|event| event.event == atm_storage::TaskEventKind::Started)
            .count(),
        0
    );
    let receipts = daemon_mail_for(&runtime, key.team(), "sender").await;
    assert!(receipts.is_empty());
}

#[tokio::test]
async fn idle_member_with_open_mail_holds_mail_pending() {
    let (root, runtime, fake, _seeded_pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    queue_message(
        root.path(),
        &runtime,
        keys[0].team(),
        keys[0].agent().as_str(),
    );
    let pump = pump_with_selector(
        runtime.clone(),
        fake.clone(),
        RuntimeHealth::default(),
        now,
        Arc::new(NoEmitterSelector),
    );
    pump.tick_once().await;
    let task: TaskId = "AX5-TASK-00".parse().expect("task");
    assert!(prompt_texts(&fake).is_empty());
    assert_eq!(pump.stats().task_reminders, 0);
    assert_eq!(store.row(&keys[0], &task).reminder_count, 0);
    assert!(
        runtime
            .pending_nudge_store()
            .expect("pending store")
            .list_pending_members()
            .expect("pending members")
            .contains(&keys[0]),
        "open mail remains pending when its backend is unavailable"
    );
}

async fn assert_refusal_read_failure_holds(error: atm_storage::ReadLaneError) {
    let (_root, _runtime, fake, pump, store, keys, _now) =
        build_task_only_pump_with_refusal_error(error);
    let warnings = WarningLayer::default();
    let subscriber = tracing_subscriber::Registry::default().with(warnings.clone());

    pump.tick_once().with_subscriber(subscriber).await;

    let task: TaskId = "AX5-TASK-00".parse().expect("task");
    assert!(
        prompt_texts(&fake).is_empty(),
        "an unknown refusal run must fail closed"
    );
    assert_eq!(store.row(&keys[0], &task).reminder_count, 0);
    let refusal_warnings = warnings
        .events
        .lock()
        .expect("warning events")
        .iter()
        .filter(|(action, outcome)| action == "refusal_history_read" && outcome == "failed")
        .count();
    assert_eq!(
        refusal_warnings, 1,
        "the failed read emits one warning per tick"
    );
}

#[tokio::test]
async fn refusal_reader_error_holds_before_disposition() {
    assert_refusal_read_failure_holds(atm_storage::ReadLaneError::Unavailable {
        message: "injected refusal reader failure".to_owned(),
    })
    .await;
}

#[tokio::test]
async fn refusal_reader_deadline_timeout_holds_before_disposition() {
    assert_refusal_read_failure_holds(atm_storage::ReadLaneError::DeadlineExpired {
        stage: "reading refusal history",
        budget_ms: 3_000,
        elapsed_ms: 3_000,
    })
    .await;
}

#[tokio::test]
async fn non_nudge_disposition_skips_refusal_history_read() {
    let error = atm_storage::ReadLaneError::Unavailable {
        message: "injected refusal reader failure".to_owned(),
    };
    let (_root, _runtime, fake, pump, store, keys, _now) = build_task_only_pump_with_channel(
        vec![HerdrAgentStatus::Working],
        false,
        None,
        true,
        Some(error),
    );
    let warnings = WarningLayer::default();
    let subscriber = tracing_subscriber::Registry::default().with(warnings.clone());

    pump.tick_once().with_subscriber(subscriber).await;

    let task: TaskId = "AX5-TASK-00".parse().expect("task");
    assert!(prompt_texts(&fake).is_empty());
    assert_eq!(store.row(&keys[0], &task).reminder_count, 0);
    assert!(
        warnings
            .events
            .lock()
            .expect("warning events")
            .iter()
            .all(|(action, _)| action != "refusal_history_read")
    );
}

#[tokio::test]
async fn third_refusal_holds_and_escalates_once() {
    let (root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&[
        "REFUSE-01",
        "REFUSE-02",
        "REFUSE-03",
        "REFUSE-04",
        "REFUSE-05",
    ]);
    for task in &tasks[..3] {
        close_real_task(
            root.path(),
            &runtime,
            &key,
            task,
            atm_storage::TaskCloseOutcome::Refused,
        );
    }
    pump.tick_once().await;
    let mail = daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD).await;
    assert_eq!(mail.len(), 1);
    assert_eq!(
        mail[0].envelope.summary.as_deref(),
        Some("escalation:refusals_escalated:worker@lifecycle-team")
    );
    assert!(
        prompt_texts(&fake).is_empty(),
        "refusal hold sends no Herdr prompt"
    );

    close_real_task(
        root.path(),
        &runtime,
        &key,
        &tasks[3],
        atm_storage::TaskCloseOutcome::Refused,
    );
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1
    );
    for minute in 2..22 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        queue_idle_result(&fake, &key);
        pump.tick_once().await;
    }
    assert!(prompt_texts(&fake).is_empty());
    assert_eq!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn refusal_threshold_precedes_mail_pending_hold() {
    let (root, runtime, _fake, pump, key, tasks, now) =
        build_real_task_pump(&["OVERLAP-01", "OVERLAP-02", "OVERLAP-03", "OVERLAP-04"]);
    for task in &tasks[..3] {
        close_real_task(
            root.path(),
            &runtime,
            &key,
            task,
            atm_storage::TaskCloseOutcome::Refused,
        );
    }
    queue_message(root.path(), &runtime, key.team(), key.agent().as_str());
    let refusal_run = runtime
        .async_task_ledger_reader()
        .expect("task reader")
        .refusal_run(
            key.team().clone(),
            key.agent().clone(),
            atm_storage::ReadDeadline::new(Duration::from_secs(1)).expect("deadline"),
        )
        .await
        .expect("refusal run");
    assert_eq!(
        refusal_run.count,
        atm_storage::TASK_CONSECUTIVE_REFUSAL_THRESHOLD
    );
    let head = runtime
        .task_store()
        .expect("task store")
        .load_task(key.team(), &tasks[3])
        .expect("task row")
        .expect("open head");
    assert_eq!(
        crate::herdr_task_disposition::dispose(
            true,
            RuntimeMemberState::Idle,
            Some(&head),
            *now.lock().expect("clock"),
            None,
            false,
            refusal_run.count,
        ),
        crate::herdr_task_disposition::TaskDisposition::Hold("refusals escalated")
    );
    assert!(
        daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .is_empty(),
        "the pump owns refusal escalation"
    );

    pump.tick_once().await;

    let mail = daemon_mail_for(&runtime, key.team(), atm_storage::roles::ROLE_TEAM_LEAD).await;
    assert_eq!(mail.len(), 1, "refusal threshold outranks mail pending");
    assert_eq!(
        mail[0].envelope.summary.as_deref(),
        Some("escalation:refusals_escalated:worker@lifecycle-team")
    );
}

#[tokio::test]
async fn non_refused_close_releases_refusal_hold() {
    let (root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&[
        "RELEASE-01",
        "RELEASE-02",
        "RELEASE-03",
        "RELEASE-04",
        "RELEASE-05",
    ]);
    for task in &tasks[..3] {
        close_real_task(
            root.path(),
            &runtime,
            &key,
            task,
            atm_storage::TaskCloseOutcome::Refused,
        );
    }
    pump.tick_once().await;
    assert!(prompt_texts(&fake).is_empty());
    close_real_task(
        root.path(),
        &runtime,
        &key,
        &tasks[3],
        atm_storage::TaskCloseOutcome::Completed,
    );
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:01:00Z").expect("timestamp");
    queue_idle_result(&fake, &key);
    pump.tick_once().await;
    let next = runtime
        .task_store()
        .expect("task store")
        .load_task(key.team(), &tasks[4])
        .expect("task")
        .expect("row");
    assert_eq!(next.state, TaskState::Assigned);
    assert_eq!(next.reminder_count, 1);
    assert_eq!(prompt_texts(&fake).len(), 1);
}

#[tokio::test]
async fn non_herdr_idle_member_with_task_is_nudged_through_its_backend() {
    let (_root, runtime, _seeded_fake, _seeded_pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    let mut tmux = bare_member(keys[0].team(), keys[0].agent().as_str());
    tmux.recipient_pane_id = Some(atm_core::types::PaneId::from_cli("%17").expect("pane"));
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: keys[0].team().clone(),
            members: vec![tmux],
            refreshed_at: None,
        })
        .expect("tmux roster");
    runtime.apply_roster_runtime_observations(
        keys[0].team(),
        &[
            atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                keys[0].agent().clone(),
                RuntimeMemberState::Idle,
                atm_core::protocol::RuntimeObservationSource::Heartbeat,
                *now.lock().expect("clock"),
            ),
        ],
    );
    let tmux_paths = Arc::new(Mutex::new(Vec::new()));
    let tmux_fifo = BareCliFifo::default();
    let tmux_selector = Arc::new(BackendSelector {
        emitter: BackendEmitter {
            paths: tmux_paths.clone(),
            fifo: tmux_fifo,
            drops: BareCliQueueFullDrops::default(),
        },
    });
    let tmux_fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let tmux_pump = pump_with_selector(
        runtime,
        tmux_fake.clone(),
        RuntimeHealth::default(),
        now,
        tmux_selector,
    );
    tmux_pump.tick_once().await;
    assert_eq!(tmux_paths.lock().expect("tmux paths").as_slice(), ["tmux"]);
    assert!(tmux_fake.calls().is_empty());
    assert_eq!(
        store
            .row(&keys[0], &"AX5-TASK-00".parse().expect("task"))
            .reminder_count,
        1
    );

    let (_root, runtime, _seeded_fake, _seeded_pump, store, keys, now) =
        build_task_only_pump(vec![HerdrAgentStatus::Idle], false);
    runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: keys[0].team().clone(),
            members: vec![bare_member(keys[0].team(), keys[0].agent().as_str())],
            refreshed_at: None,
        })
        .expect("bare CLI roster");
    runtime.apply_roster_runtime_observations(
        keys[0].team(),
        &[
            atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                keys[0].agent().clone(),
                RuntimeMemberState::Idle,
                atm_core::protocol::RuntimeObservationSource::Heartbeat,
                *now.lock().expect("clock"),
            ),
        ],
    );
    let fifo_paths = Arc::new(Mutex::new(Vec::new()));
    let fifo = BareCliFifo::default();
    let fifo_selector = Arc::new(BackendSelector {
        emitter: BackendEmitter {
            paths: fifo_paths.clone(),
            fifo: fifo.clone(),
            drops: BareCliQueueFullDrops::default(),
        },
    });
    let fifo_fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let fifo_pump = pump_with_selector(
        runtime,
        fifo_fake.clone(),
        RuntimeHealth::default(),
        now,
        fifo_selector,
    );
    fifo_pump.tick_once().await;
    assert_eq!(fifo_paths.lock().expect("fifo paths").as_slice(), ["fifo"]);
    assert_eq!(
        drain_bare_cli_messages(&fifo, &keys[0])
            .expect("drain FIFO")
            .len(),
        1
    );
    assert!(fifo_fake.calls().is_empty());
    assert_eq!(
        store
            .row(&keys[0], &"AX5-TASK-00".parse().expect("task"))
            .reminder_count,
        1
    );
}

#[tokio::test]
async fn member_without_dispatchable_backend_holds_and_logs_once() {
    let root = tempfile::tempdir().expect("temporary root");
    let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "no-channel-team".parse().expect("team");
    let key = atm_storage::MemberKey::new(team.clone(), "worker".parse().expect("agent"));
    let mut member = bare_member(&team, key.agent().as_str());
    member.harness = RosterHarness::ClaudeCode;
    for kind in [
        atm_storage::BuiltInNudgeTemplateKind::TaskReady,
        atm_storage::BuiltInNudgeTemplateKind::TaskReminder,
    ] {
        assembly
            .nudge_template_override_store
            .disable_template_override(&team, kind)
            .expect("disable every task-pass dispatch path");
    }
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: vec![member],
            refreshed_at: None,
        })
        .expect("no-channel roster");
    let assigned_at = IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp");
    let store = Arc::new(atm_storage::DummyTaskStore::with_rows(
        task_rows(&team, &[key.agent().to_string()], assigned_at),
        false,
    ));
    let reader: Arc<dyn atm_core::boundary::AsyncTaskLedgerReader + Send + Sync> = store.clone();
    let writer: Arc<dyn atm_core::boundary::TaskStore + Send + Sync> = store.clone();
    let runtime = assembly
        .service_runtime
        .with_async_task_ledger_reader(reader)
        .with_task_store(writer);
    runtime.apply_roster_runtime_observations(
        &team,
        &[
            atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                key.agent().clone(),
                RuntimeMemberState::Idle,
                atm_core::protocol::RuntimeObservationSource::Heartbeat,
                assigned_at,
            ),
        ],
    );
    assert_eq!(
        runtime
            .roster_ephemeral_state(&team, key.agent())
            .expect("runtime state")
            .runtime
            .state,
        RuntimeMemberState::Idle
    );
    let head = store.row(&key, &"AX5-TASK-00".parse().expect("task"));
    assert!(
        atm_core::nudge_dispatch::build_task_reminder_dispatch(
            &runtime,
            &key,
            &head,
            std::slice::from_ref(&head.task_id),
        )
        .expect("dispatch classification")
        .is_none(),
        "the fixture reaches Hold(no delivery channel)"
    );
    let fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let now = Arc::new(Mutex::new(assigned_at));
    let pump = pump_with_selector(
        runtime.clone(),
        fake.clone(),
        RuntimeHealth::default(),
        now,
        Arc::new(NoEmitterSelector),
    );
    let warnings = WarningLayer::default();
    let subscriber =
        tracing::Dispatch::new(tracing_subscriber::Registry::default().with(warnings.clone()));
    pump.tick_once().with_subscriber(subscriber.clone()).await;
    pump.tick_once().with_subscriber(subscriber).await;
    let no_channel_warnings = warnings
        .events
        .lock()
        .expect("warning events")
        .iter()
        .filter(|(action, outcome)| {
            action == "task_reminder_dispatch" && outcome == "no_delivery_channel"
        })
        .count();
    assert_eq!(
        no_channel_warnings,
        2,
        "one no-channel warning per tick: {:?}",
        warnings.events.lock().expect("warning events")
    );
    assert!(fake.calls().is_empty());
    assert_eq!(
        store
            .row(&key, &"AX5-TASK-00".parse().expect("task"))
            .reminder_count,
        0
    );
    assert!(
        daemon_mail_for(&runtime, &team, key.agent().as_str())
            .await
            .is_empty()
    );
}

/// Sustained real-Herdr Active activity resets an accrued reminder budget,
/// and a shorter burst does not.
///
/// No-Claim: this test observes the reset through the durable `TaskRow` and
/// its event log via the real pump and task store; the fixture has no way to
/// observe whether a herdr pane ever receives (or stops receiving) a nudge,
/// so it makes no claim about pane-level delivery.
#[tokio::test]
async fn sustained_active_resets_reminders_and_a_short_burst_does_not() {
    let (_root, runtime, fake, pump, key, tasks, now) = build_real_task_pump(&["LIFE-RESET"]);
    let store = runtime.task_store().expect("task store");

    // Accrue three reminders on the Idle assignee across real ticks, one
    // minute apart, the same way the interval tests drive reminder_count.
    for minute in 0..3 {
        *now.lock().expect("clock") =
            IsoTimestamp::from_str(&format!("2030-01-01T00:{minute:02}:00Z")).expect("timestamp");
        if minute > 0 {
            queue_idle_result(&fake, &key);
        }
        pump.tick_once().await;
    }
    let accrued = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(accrued.reminder_count, 3);
    assert_eq!(accrued.lead_notified_count, 0);

    // The tick that observes the transition to Active sets state_changed_at
    // to that same tick's clock value, so elapsed-since-active is zero: this
    // is not sustained activity.
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:02:30Z").expect("timestamp");
    queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
    pump.tick_once().await;
    let just_transitioned = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(just_transitioned.reminder_count, 3);
    assert_eq!(just_transitioned.lead_notified_count, 0);

    // A further 30 seconds of continuous Active status (state_changed_at is
    // unchanged, since the state did not change on this tick) is still under
    // one reminder interval: the negative case. The budget must not reset.
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:03:00Z").expect("timestamp");
    queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
    pump.tick_once().await;
    let short_burst = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(
        short_burst.reminder_count, 3,
        "30 seconds of continuous activity is short of one reminder interval"
    );
    assert_eq!(short_burst.lead_notified_count, 0);
    assert!(short_burst.last_reminded_at.is_some());
    let events_before_reset = store
        .list_task_events(key.team(), &tasks[0], None)
        .expect("task events");
    assert_eq!(
        events_before_reset
            .iter()
            .filter(|event| event.event == atm_storage::TaskEventKind::RemindersReset)
            .count(),
        0,
        "no reset has been recorded yet"
    );

    // A full reminder interval (60s) of continuous Active status since the
    // transition resets the budget.
    *now.lock().expect("clock") =
        IsoTimestamp::from_str("2030-01-01T00:03:30Z").expect("timestamp");
    queue_status_result(&fake, std::slice::from_ref(&key), HerdrAgentStatus::Working);
    pump.tick_once().await;
    let reset = store
        .load_task(key.team(), &tasks[0])
        .expect("task")
        .expect("row");
    assert_eq!(
        reset.reminder_count, 0,
        "sustained activity resets reminder_count"
    );
    assert_eq!(
        reset.lead_notified_count, 0,
        "sustained activity resets lead_notified_count"
    );
    assert_eq!(
        reset.last_reminded_at, None,
        "sustained activity clears last_reminded_at"
    );
    let events_after_reset = store
        .list_task_events(key.team(), &tasks[0], None)
        .expect("task events");
    assert_eq!(
        events_after_reset
            .iter()
            .filter(|event| event.event == atm_storage::TaskEventKind::RemindersReset)
            .count(),
        1,
        "sustained activity appends exactly one RemindersReset event"
    );
    assert!(
        prompt_texts(&fake).len() == 3,
        "the Active member is never nudged while the reset condition is evaluated"
    );
}

/// A member and its open tasks as `(task id, state, reminder_count)`, in
/// queue order.
type OpenTasksMember<'a> = (&'a str, Vec<(&'a str, TaskState, u32)>);

type OpenTasksFixture = (
    tempfile::TempDir,
    LocalServiceRuntime,
    Arc<atm_herdr::testing::FakeHerdrProcessAdapter>,
    HerdrQueueWakePump,
    Arc<atm_storage::DummyTaskStore>,
    Vec<atm_storage::MemberKey>,
    Arc<Mutex<IsoTimestamp>>,
);

/// Builds an in-memory Herdr pump whose members hold the given open tasks.
fn build_open_tasks_pump(members: Vec<OpenTasksMember<'_>>) -> OpenTasksFixture {
    let root = tempfile::tempdir().expect("temporary root");
    let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
    let team: TeamName = "ax8-open-tasks".parse().expect("team");
    let agents: Vec<String> = members
        .iter()
        .map(|(agent, _)| (*agent).to_owned())
        .collect();
    assembly
        .service_runtime
        .shared_roster_store_arc()
        .save_roster(&RosterSnapshot {
            team_name: team.clone(),
            members: agents
                .iter()
                .map(|agent| herdr_member(&team, agent))
                .collect(),
            refreshed_at: None,
        })
        .expect("roster");
    let assigned_at = IsoTimestamp::from_str("2030-01-01T00:00:00Z").expect("timestamp");
    let rows: Vec<TaskRow> = members
        .iter()
        .flat_map(|(agent, tasks)| {
            tasks
                .iter()
                .map(|(task_id, state, reminder_count)| TaskRow {
                    position: None,
                    team: team.clone(),
                    task_id: task_id.parse().expect("task id"),
                    assignee: agent.parse().expect("agent"),
                    assigner: "sender".parse().expect("assigner"),
                    state: *state,
                    assignment_message_id: AtmMessageId::new(),
                    description: format!("open task {task_id}"),
                    assigned_at,
                    updated_at: assigned_at,
                    last_reminded_at: None,
                    reminder_count: *reminder_count,
                    lead_notified_count: 0,
                })
        })
        .collect();
    let task_store = Arc::new(atm_storage::DummyTaskStore::with_rows(rows.clone(), false));
    let reader = task_only_reader(rows, &task_store, None);
    let runtime = assembly
        .service_runtime
        .with_task_store(task_store.clone())
        .with_async_task_ledger_reader(reader);
    let keys: Vec<atm_storage::MemberKey> = agents
        .iter()
        .map(|agent| atm_storage::MemberKey::new(team.clone(), agent.parse().expect("agent")))
        .collect();
    let fake = Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
    let now = Arc::new(Mutex::new(assigned_at));
    let pump = pump_with_clock(
        runtime.clone(),
        fake.clone(),
        RuntimeHealth::default(),
        Arc::clone(&now),
    )
    .with_daemon_home(root.path().join("home"));
    (root, runtime, fake, pump, task_store, keys, now)
}

#[tokio::test]
async fn one_nudge_lists_every_open_task_of_an_idle_member() {
    let (_root, _runtime, fake, pump, task_store, keys, _now) = build_open_tasks_pump(vec![(
        "ax8-agent-00",
        vec![
            ("AX8-A1", TaskState::Assigned, 0),
            ("AX8-A2", TaskState::Assigned, 0),
            ("AX8-B1", TaskState::Assigned, 0),
        ],
    )]);
    let team = keys[0].team().clone();
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;

    let prompts = prompt_texts(&fake);
    assert_eq!(prompts.len(), 1, "one nudge covers the member's open tasks");
    for task in ["AX8-A1", "AX8-A2", "AX8-B1"] {
        assert!(prompts[0].contains(task), "{}", prompts[0]);
    }
    let reminder_count = |task: &str| {
        task_store
            .load_task(&team, &task.parse().expect("task"))
            .expect("load")
            .expect("row")
            .reminder_count
    };
    assert_eq!(
        reminder_count("AX8-A1"),
        1,
        "the reminder is recorded on the head row"
    );
    assert_eq!(reminder_count("AX8-A2"), 0);
    assert_eq!(reminder_count("AX8-B1"), 0);
}

#[tokio::test]
async fn stall_escalates_once_per_member() {
    let stalled = atm_storage::TASK_STALLED_REMINDER_THRESHOLD;
    let (_root, runtime, fake, pump, task_store, keys, _now) = build_open_tasks_pump(vec![(
        "ax8-agent-00",
        vec![
            ("AX8-A1", TaskState::Assigned, stalled),
            ("AX8-A2", TaskState::Assigned, stalled),
            ("AX8-B1", TaskState::Assigned, stalled),
        ],
    )]);
    let team = keys[0].team().clone();
    install_escalation_targets(&runtime, &task_store, &keys, &[]);
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;

    assert_eq!(
        daemon_mail_for(&runtime, &team, atm_storage::roles::ROLE_TEAM_LEAD)
            .await
            .len(),
        1,
        "one stalled escalation for the member, not one per open task"
    );
    assert!(
        prompt_texts(&fake).is_empty(),
        "an escalating pass sends no nudge"
    );
}

#[tokio::test]
async fn members_are_nudged_independently() {
    let (_root, _runtime, fake, pump, _store, keys, _now) = build_open_tasks_pump(vec![
        (
            "ax8-alpha",
            vec![
                ("AX8-ALPHA-1", TaskState::Assigned, 0),
                ("AX8-ALPHA-2", TaskState::Assigned, 0),
            ],
        ),
        (
            "ax8-beta",
            vec![
                ("AX8-BETA-1", TaskState::Assigned, 0),
                ("AX8-BETA-2", TaskState::Assigned, 0),
            ],
        ),
    ]);
    queue_status_result(&fake, &keys, HerdrAgentStatus::Idle);
    pump.tick_once().await;

    let prompts = prompt_texts(&fake);
    assert_eq!(prompts.len(), 2, "each idle member gets one nudge");
    let alpha = prompts
        .iter()
        .find(|prompt| prompt.contains("AX8-ALPHA-1"))
        .expect("alpha nudge");
    let beta = prompts
        .iter()
        .find(|prompt| prompt.contains("AX8-BETA-1"))
        .expect("beta nudge");
    assert!(
        alpha.contains("AX8-ALPHA-2") && !alpha.contains("AX8-BETA"),
        "{alpha}"
    );
    assert!(
        beta.contains("AX8-BETA-2") && !beta.contains("AX8-ALPHA"),
        "{beta}"
    );
}
