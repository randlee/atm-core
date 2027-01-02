//! AQ3's durable queue drain and restart-recovery sweep.
//!
//! This is composition-owned code. The runtime reports a lifecycle transition
//! through its sealed boundary; this module performs the storage claim and
//! routes the rebuilt dispatch through the ordinary receiver selector.

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atm_core::LocalServiceRuntime;
use atm_core::api::RequestDeadline;
use atm_core::boundary::MemberKey;
use atm_core::delivery_channel::{
    DeliveryChannel, classify_delivery_channel, graft_lease_state, local_message_received_backend,
};

use atm_core::protocol::RuntimeMemberState;
use atm_http_runtime::{
    BoundedBlockingBridge, HERDR_MAX_PROMPTS_PER_TICK, HerdrQueueWakePump,
    MemberStateTransitionSink, RuntimeHealth,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;

const RECOVERY_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
const QUEUE_DRAIN_DEADLINE: Duration = Duration::from_secs(3);

/// The one classifier guard shared by transition drains and recovery sweeps.
///
/// In particular, Herdr remains AQ2.7's lifecycle-gated claimant and bare CLI
/// handoff remains AQ2.5's write-time FIFO path.
pub(crate) fn queue_drain_channel_allowed(
    runtime: &LocalServiceRuntime,
    member: &MemberKey,
) -> Result<bool, sc_error::Error> {
    let Some(roster) = runtime.load_roster_member(member.team(), member.agent()) else {
        return Ok(false);
    };
    let local_backend = local_message_received_backend(&roster);
    let graft_lease = match runtime.graft_receiver_endpoint_store() {
        Ok(store) => store
            .lookup(member.team(), member.agent())
            .map_err(atm_core::graft_store_error)?,
        Err(_) => None,
    };
    Ok(matches!(
        classify_delivery_channel(
            local_backend.as_ref(),
            graft_lease_state(graft_lease.as_ref()),
        ),
        DeliveryChannel::TmuxSteer | DeliveryChannel::Graft
    ))
}

#[derive(Clone)]
pub(crate) struct DrainOnTransitionSink {
    runtime: LocalServiceRuntime,
    pump: Arc<HerdrQueueWakePump>,
    runtime_health: RuntimeHealth,
    tracker: TransitionDrainTracker,
}

impl DrainOnTransitionSink {
    pub(crate) fn new(
        runtime: LocalServiceRuntime,
        pump: Arc<HerdrQueueWakePump>,
        runtime_health: RuntimeHealth,
        tracker: TransitionDrainTracker,
    ) -> Self {
        Self {
            runtime,
            pump,
            runtime_health,
            tracker,
        }
    }
}

pub(crate) fn transition_sink(
    runtime: LocalServiceRuntime,
    pump: Arc<HerdrQueueWakePump>,
    runtime_health: RuntimeHealth,
    tracker: TransitionDrainTracker,
) -> Arc<dyn MemberStateTransitionSink> {
    Arc::new(DrainOnTransitionSink::new(
        runtime,
        pump,
        runtime_health,
        tracker,
    ))
}

impl atm_core::boundary::sealed::Sealed for DrainOnTransitionSink {}

impl MemberStateTransitionSink for DrainOnTransitionSink {
    fn on_transition(&self, member: &MemberKey, from: RuntimeMemberState, to: RuntimeMemberState) {
        if to == RuntimeMemberState::Active && from != RuntimeMemberState::Active {
            drop(
                self.pump
                    .drain_member(member, Some(RuntimeMemberState::Active)),
            );
            return;
        }
        if to != RuntimeMemberState::Idle || from == RuntimeMemberState::Idle {
            return;
        }
        let runtime = self.runtime.clone();
        let pump = Arc::clone(&self.pump);
        let health = self.runtime_health.clone();
        let blocking_bridge = self.tracker.blocking_bridge.clone();
        let member = member.clone();
        let mut cancelled = self.tracker.subscribe();
        self.tracker.spawn(async move {
            tokio::select! {
                _ = cancelled.changed() => {}
                result = drain_one(
                    &runtime,
                    &pump,
                    &health,
                    &blocking_bridge,
                    &member,
                    Some(to),
                ) => {
                    if let Err(error) = result {
                        health.record_queue_drain_failure();
                        tracing::warn!(
                            subsystem = "atm_core.queue",
                            action = "idle_transition_drain",
                            outcome = "failed",
                            member = %member,
                            error = %atm_error::render(&error),
                            "idle-transition queue drain failed"
                        );
                    }
                }
            }
        });
    }
}

#[derive(Clone)]
pub(crate) struct TransitionDrainTracker {
    cancel: watch::Sender<bool>,
    #[cfg(test)]
    cancel_gate: Arc<Mutex<Option<TestCancelGate>>>,
    // MUTEX: transition callbacks can add handles while shutdown or Drop
    // consumes them. The lock protects only this short ownership transfer and
    // is never held across an await; a poisoned guard still owns handles that
    // must be aborted rather than silently abandoned.
    joins: Arc<Mutex<Vec<JoinHandle<()>>>>,
    blocking_bridge: BoundedBlockingBridge,
}

#[cfg(test)]
type TestCancelGate = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

impl TransitionDrainTracker {
    fn new(runtime_health: RuntimeHealth) -> Self {
        let (cancel, _) = watch::channel(false);
        Self {
            cancel,
            #[cfg(test)]
            cancel_gate: Arc::new(Mutex::new(None)),
            joins: Arc::new(Mutex::new(Vec::new())),
            blocking_bridge: BoundedBlockingBridge::new(
                NonZeroUsize::new(HERDR_MAX_PROMPTS_PER_TICK)
                    .expect("queue-drain blocking capacity is non-zero"),
                runtime_health,
            ),
        }
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.cancel.subscribe()
    }

    #[cfg(test)]
    fn track(&self, join: JoinHandle<()>) {
        self.joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(join);
    }

    fn spawn(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut joins = self
            .joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*self.cancel.borrow() {
            joins.push(tokio::spawn(future));
        }
    }

    fn abort_all(&self) {
        self.cancel.send_replace(true);
        let joins = self
            .joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for join in joins.iter() {
            join.abort();
        }
    }

    async fn shutdown(&self, deadline: Duration) {
        self.cancel.send_replace(true);
        let deadline_at = tokio::time::Instant::now() + deadline;
        let joins = std::mem::take(
            &mut *self
                .joins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for mut join in joins {
            let remaining = deadline_at.saturating_duration_since(tokio::time::Instant::now());
            if tokio::time::timeout(remaining, &mut join).await.is_err() {
                join.abort();
                let _ = join.await;
            }
        }
    }
}

pub(crate) struct RecoverySweepHandle {
    join: Option<JoinHandle<()>>,
    tracker: TransitionDrainTracker,
}

impl Drop for RecoverySweepHandle {
    fn drop(&mut self) {
        self.tracker.abort_all();
        if let Some(join) = self.join.take() {
            join.abort();
        }
    }
}

pub(crate) fn spawn_recovery_sweep(
    runtime: LocalServiceRuntime,
    pump: Arc<HerdrQueueWakePump>,
    runtime_health: RuntimeHealth,
) -> RecoverySweepHandle {
    let tracker = TransitionDrainTracker::new(runtime_health.clone());
    let blocking_bridge = tracker.blocking_bridge.clone();
    let mut cancelled = tracker.subscribe();
    let join = tokio::spawn(async move {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + RECOVERY_SWEEP_INTERVAL,
            RECOVERY_SWEEP_INTERVAL,
        );
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    if let Err(error) = run_recovery_sweep_once(
                        &runtime,
                        &pump,
                        &runtime_health,
                        &blocking_bridge,
                    ).await {
                        runtime_health.record_queue_drain_failure();
                        tracing::warn!(
                            subsystem = "atm_core.queue",
                            action = "recovery_sweep",
                            outcome = "failed",
                            error = %atm_error::render(&error),
                            "queue recovery sweep failed"
                        );
                    }
                }
                changed = cancelled.changed() => {
                    if changed.is_err() || *cancelled.borrow() {
                        break;
                    }
                }
            }
        }
    });
    RecoverySweepHandle {
        join: Some(join),
        tracker,
    }
}

impl RecoverySweepHandle {
    pub(crate) fn transition_tracker(&self) -> TransitionDrainTracker {
        self.tracker.clone()
    }
}

pub(crate) async fn run_recovery_sweep_once(
    runtime: &LocalServiceRuntime,
    pump: &Arc<HerdrQueueWakePump>,
    runtime_health: &RuntimeHealth,
    blocking_bridge: &BoundedBlockingBridge,
) -> Result<(), sc_error::Error> {
    let runtime_for_list = runtime.clone();
    let members = blocking_bridge
        .run(RequestDeadline::after(QUEUE_DRAIN_DEADLINE), move || {
            runtime_for_list
                .pending_nudge_store()?
                .list_pending_members()
        })
        .await?;
    let candidate_count = members.len();
    let mut drained = 0usize;
    for member in members {
        match drain_one(
            runtime,
            pump,
            runtime_health,
            blocking_bridge,
            &member,
            None,
        )
        .await
        {
            Ok(true) => drained += 1,
            Ok(false) => {}
            Err(error) => {
                runtime_health.record_queue_drain_failure();
                tracing::warn!(
                    subsystem = "atm_core.queue",
                    action = "recovery_sweep_member",
                    outcome = "failed",
                    member = %member,
                    error = %atm_error::render(&error),
                    "queue recovery sweep member failed; continuing"
                );
            }
        }
    }
    tracing::info!(
        subsystem = "atm_core.queue",
        action = "recovery_sweep",
        outcome = "complete",
        candidate_count,
        drained,
        "queue recovery sweep completed"
    );
    Ok(())
}

async fn drain_one(
    runtime: &LocalServiceRuntime,
    pump: &Arc<HerdrQueueWakePump>,
    runtime_health: &RuntimeHealth,
    blocking_bridge: &BoundedBlockingBridge,
    member: &MemberKey,
    from: Option<RuntimeMemberState>,
) -> Result<bool, sc_error::Error> {
    let runtime_for_channel = runtime.clone();
    let member_for_channel = member.clone();
    let allowed = blocking_bridge
        .run(RequestDeadline::after(QUEUE_DRAIN_DEADLINE), move || {
            queue_drain_channel_allowed(&runtime_for_channel, &member_for_channel)
        })
        .await?;
    if !allowed {
        return Ok(false);
    }
    let prompted = pump.drain_member(member, from).await?;
    if prompted {
        runtime_health.record_queue_message_drained();
    }
    Ok(prompted)
}

impl RecoverySweepHandle {
    pub(crate) async fn shutdown(mut self, deadline_at: tokio::time::Instant) {
        #[cfg(test)]
        {
            let gate = self.tracker.cancel_gate.lock().unwrap().take();
            if let Some((entered, resume)) = gate {
                entered.notify_one();
                resume.notified().await;
            }
        }
        self.tracker.cancel.send_replace(true);
        if let Some(mut join) = self.join.take()
            && tokio::time::timeout(
                deadline_at.saturating_duration_since(tokio::time::Instant::now()),
                &mut join,
            )
            .await
            .is_err()
        {
            join.abort();
            let _ = join.await;
        }
        self.tracker
            .shutdown(deadline_at.saturating_duration_since(tokio::time::Instant::now()))
            .await;
    }

    /// A handle whose sweep and one tracked transition drain never finish;
    /// the production drains cancel cooperatively, so only this stalls them.
    #[cfg(test)]
    pub(crate) fn stalled_for_test(runtime_health: RuntimeHealth) -> Self {
        let tracker = TransitionDrainTracker::new(runtime_health);
        tracker.track(tokio::spawn(std::future::pending()));
        Self {
            join: Some(tokio::spawn(std::future::pending())),
            tracker,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DrainOnTransitionSink, RecoverySweepHandle, TransitionDrainTracker, drain_one,
        queue_drain_channel_allowed, run_recovery_sweep_once,
    };
    use atm_core::RequestDeadline;
    use atm_core::boundary::{
        AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, MemberKey,
        MessageReceivedHookSelector, PostSendEmissionPath, RosterEntry, RosterHarness,
        RosterMemberKind, sealed,
    };

    use atm_core::observability::NullObservability;
    use atm_core::protocol::RuntimeMemberState;
    use atm_core::schema::AgentType;
    use atm_core::send::{NudgeMode, SendMessageSource, WriteRequest, write_mail_with_runtime};
    use atm_core::types::{ModelName, PaneId, TeamName};
    use atm_http_runtime::{MemberStateTransitionSink, RuntimeHealth};
    use atm_runtime_test_support::open_isolated_sqlite_boundary;
    use atm_storage::RosterSnapshot;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::{Notify, oneshot};

    struct NotifyOnDrop(Option<oneshot::Sender<()>>);

    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            if let Some(done) = self.0.take() {
                let _ = done.send(());
            }
        }
    }

    fn test_blocking_bridge(
        runtime_health: &RuntimeHealth,
    ) -> atm_http_runtime::BoundedBlockingBridge {
        TransitionDrainTracker::new(runtime_health.clone()).blocking_bridge
    }

    fn observe(
        runtime: &atm_core::LocalServiceRuntime,
        member: &MemberKey,
        state: RuntimeMemberState,
        at: &str,
    ) {
        use std::str::FromStr;
        runtime.apply_roster_runtime_observations(
            member.team(),
            &[
                atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                    member.agent().clone(),
                    state,
                    atm_core::protocol::RuntimeObservationSource::Heartbeat,
                    atm_core::types::IsoTimestamp::from_str(at).unwrap(),
                ),
            ],
        );
    }

    fn test_pump(
        runtime: &atm_core::LocalServiceRuntime,
        selector: Arc<dyn MessageReceivedHookSelector>,
        health: &RuntimeHealth,
    ) -> Arc<atm_http_runtime::HerdrQueueWakePump> {
        use std::str::FromStr;
        let clock = atm_core::types::IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap();
        Arc::new(
            atm_http_runtime::HerdrQueueWakePump::new(
                runtime.clone(),
                selector,
                health.clone(),
                Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            )
            .with_clock(Arc::new(move || clock)),
        )
    }

    #[test]
    fn shared_channel_precheck_skips_herdr_and_bare_cli_members() {
        let root = tempfile::tempdir().expect("queue drain fixture root");
        let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
        let team: TeamName = "queue-team".parse().expect("team");
        let tmux = "tmux-agent".parse().expect("agent");
        let herdr = "herdr-agent".parse().expect("agent");
        let bare = "cli-agent".parse().expect("agent");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(
                        &team,
                        &tmux,
                        Some(PaneId::from_cli("%7").expect("pane")),
                        None,
                    ),
                    entry(&team, &herdr, None, Some("herdr")),
                    entry(&team, &bare, None, None),
                ],
                refreshed_at: None,
            })
            .expect("save roster");

        let runtime = assembly.service_runtime;
        assert!(
            queue_drain_channel_allowed(&runtime, &MemberKey::new(team.clone(), tmux))
                .expect("tmux check")
        );
        assert!(
            !queue_drain_channel_allowed(&runtime, &MemberKey::new(team.clone(), herdr))
                .expect("Herdr check")
        );
        assert!(
            !queue_drain_channel_allowed(&runtime, &MemberKey::new(team, bare))
                .expect("bare CLI check")
        );
    }

    #[tokio::test]
    async fn backlog_coalesces_once_per_working_idle_transition() {
        let root = tempfile::tempdir().expect("queue drain fixture root");
        let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
        let team: TeamName = "queue-team".parse().expect("team");
        let sender = "sender".parse().expect("agent");
        let recipient = "recipient".parse().expect("agent");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(&team, &sender, None, None),
                    entry(
                        &team,
                        &recipient,
                        Some(PaneId::from_cli("%7").expect("pane")),
                        None,
                    ),
                ],
                refreshed_at: None,
            })
            .expect("save roster");
        let runtime = assembly.service_runtime;
        let first = queue_write(root.path(), &runtime, &team, "first");
        let second = queue_write(root.path(), &runtime, &team, "second");
        let member = MemberKey::new(team, recipient);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(RecordingSelector {
            emitter: RecordingEmitter {
                seen: Arc::clone(&seen),
            },
        });
        let health = RuntimeHealth::default();
        let pump = test_pump(&runtime, selector, &health);
        let blocking_bridge = test_blocking_bridge(&health);
        let tracker = TransitionDrainTracker::new(health.clone());
        let sink =
            DrainOnTransitionSink::new(runtime.clone(), Arc::clone(&pump), health.clone(), tracker);

        assert!(
            drain_one(&runtime, &pump, &health, &blocking_bridge, &member, None)
                .await
                .unwrap()
        );
        let prompts = seen.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "one prompt covers both messages");
        assert!(prompts[0] == first || prompts[0] == second);
        assert!(
            !runtime
                .pending_nudge_store()
                .unwrap()
                .list_pending_members()
                .unwrap()
                .contains(&member)
        );
        let third = queue_write(root.path(), &runtime, member.team(), "third");
        run_recovery_sweep_once(&runtime, &pump, &health, &blocking_bridge)
            .await
            .unwrap();
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "closed episode blocks recovery"
        );
        assert!(
            runtime
                .pending_nudge_store()
                .unwrap()
                .list_pending_members()
                .unwrap()
                .contains(&member)
        );
        observe(
            &runtime,
            &member,
            RuntimeMemberState::Active,
            "2030-01-01T00:00:01Z",
        );
        sink.on_transition(
            &member,
            RuntimeMemberState::Idle,
            RuntimeMemberState::Active,
        );
        run_recovery_sweep_once(&runtime, &pump, &health, &blocking_bridge)
            .await
            .unwrap();
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "active members are not nudged"
        );
        assert_eq!(health.snapshot().queue_drain_failures_total, 0);
        observe(
            &runtime,
            &member,
            RuntimeMemberState::Idle,
            "2030-01-01T00:00:02Z",
        );
        pump.tick_once().await;
        assert_eq!(seen.lock().unwrap().as_slice(), &[prompts[0], third]);
        assert!(
            !drain_one(
                &runtime,
                &pump,
                &health,
                &blocking_bridge,
                &member,
                Some(RuntimeMemberState::Idle)
            )
            .await
            .unwrap(),
            "an idle callback after the poll must not reopen the episode"
        );
        let fourth = queue_write(root.path(), &runtime, member.team(), "fourth");
        observe(
            &runtime,
            &member,
            RuntimeMemberState::Active,
            "2030-01-01T00:00:03Z",
        );
        sink.on_transition(
            &member,
            RuntimeMemberState::Idle,
            RuntimeMemberState::Active,
        );
        observe(
            &runtime,
            &member,
            RuntimeMemberState::Idle,
            "2030-01-01T00:00:04Z",
        );
        assert!(
            drain_one(
                &runtime,
                &pump,
                &health,
                &blocking_bridge,
                &member,
                Some(RuntimeMemberState::Idle)
            )
            .await
            .unwrap()
        );
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[prompts[0], third, fourth]
        );
        assert_eq!(health.snapshot().queue_messages_drained_total, 2);
    }

    #[tokio::test]
    async fn graft_backlog_uses_the_shared_episode_gate() {
        let root = tempfile::tempdir().unwrap();
        let assembly = open_isolated_sqlite_boundary(root.path()).unwrap();
        let team: TeamName = "queue-team".parse().unwrap();
        let sender = "sender".parse().unwrap();
        let recipient = "recipient".parse().unwrap();
        let mut graft = entry(&team, &recipient, None, None);
        graft.harness = RosterHarness::PythonGraft;
        graft.metadata_json.insert(
            "workspace_root".to_owned(),
            root.path().display().to_string().into(),
        );
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![entry(&team, &sender, None, None), graft],
                refreshed_at: None,
            })
            .unwrap();
        let endpoint = atm_runtime_test_support::open_graft_receiver_endpoint_store(
            root.path().join("runtime").join("mail.sqlite3"),
        )
        .unwrap();
        endpoint
            .register(
                &atm_storage::GraftReceiverRegistration {
                    team: team.clone(),
                    agent: recipient.clone(),
                    endpoint: "127.0.0.1:9".parse().unwrap(),
                    capability: atm_core::local_http::LocalCapability::generate().unwrap(),
                    owner_generation: atm_storage::types::OwnerGeneration::new(
                        "01J00000000000000000000000",
                    )
                    .unwrap(),
                },
                "2030-01-01T00:00:00Z".parse().unwrap(),
            )
            .unwrap();
        let runtime = assembly
            .service_runtime
            .with_graft_receiver_endpoint_store(endpoint);
        let first = queue_write(root.path(), &runtime, &team, "first");
        let second = queue_write(root.path(), &runtime, &team, "second");
        let member = MemberKey::new(team, recipient);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(GraftSelector {
            seen: Arc::clone(&seen),
        });
        let health = RuntimeHealth::default();
        let pump = test_pump(&runtime, selector, &health);
        let bridge = test_blocking_bridge(&health);
        assert!(
            drain_one(&runtime, &pump, &health, &bridge, &member, None)
                .await
                .unwrap()
        );
        let recorded = seen.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0] == first || recorded[0] == second);
        assert!(
            !drain_one(&runtime, &pump, &health, &bridge, &member, None)
                .await
                .unwrap()
        );
        assert!(
            !runtime
                .pending_nudge_store()
                .unwrap()
                .list_pending_members()
                .unwrap()
                .contains(&member)
        );
    }

    #[tokio::test]
    async fn active_heartbeat_reopens_the_shared_queue_episode() {
        use atm_core::protocol::{HeartbeatActivity, TeamMemberHeartbeatRequest};
        use atm_http_runtime::CanonicalWriteHandler;
        let root = tempfile::tempdir().unwrap();
        let assembly = open_isolated_sqlite_boundary(root.path()).unwrap();
        let team: TeamName = "queue-team".parse().unwrap();
        let sender = "sender".parse().unwrap();
        let recipient = "recipient".parse().unwrap();
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(&team, &sender, None, None),
                    entry(
                        &team,
                        &recipient,
                        Some(PaneId::from_cli("%7").unwrap()),
                        None,
                    ),
                ],
                refreshed_at: None,
            })
            .unwrap();
        let runtime = assembly.service_runtime;
        let member = MemberKey::new(team.clone(), recipient);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(RecordingSelector {
            emitter: RecordingEmitter {
                seen: Arc::clone(&seen),
            },
        });
        let health = RuntimeHealth::default();
        let pump = test_pump(&runtime, Arc::clone(&selector), &health);
        let tracker = TransitionDrainTracker::new(health.clone());
        let sink =
            super::transition_sink(runtime.clone(), Arc::clone(&pump), health.clone(), tracker);
        let router = atm_http_runtime::StorageAndNudgeRouter::new(
            runtime.clone(),
            Arc::new(NullObservability),
            selector,
            root.path().into(),
            health.clone(),
            atm_http_runtime::shared_direct_peer_client().unwrap(),
        )
        .with_member_state_transition_sink(sink);
        let bridge = test_blocking_bridge(&health);
        queue_write(root.path(), &runtime, &team, "first");
        assert!(
            drain_one(&runtime, &pump, &health, &bridge, &member, None)
                .await
                .unwrap()
        );
        queue_write(root.path(), &runtime, &team, "second");
        assert!(
            !drain_one(&runtime, &pump, &health, &bridge, &member, None)
                .await
                .unwrap()
        );
        let request = TeamMemberHeartbeatRequest {
            observed_pid: None,
            report: None,
            team: Some(team),
            member: Some(member.agent().clone()),
            observed_at: "2030-01-01T00:00:01Z".parse().unwrap(),
            activity: HeartbeatActivity::ActiveToolUse,
        };
        router
            .dispatch_with_request_id(
                atm_core::api::ApiRequest::Heartbeat(request),
                atm_core::AuthenticatedIngress::Local,
                RequestDeadline::after(Duration::from_secs(5)),
                atm_core::protocol::next_request_id(),
            )
            .await
            .unwrap();
        observe(
            &runtime,
            &member,
            RuntimeMemberState::Idle,
            "2030-01-01T00:00:02Z",
        );
        assert!(
            drain_one(
                &runtime,
                &pump,
                &health,
                &bridge,
                &member,
                Some(RuntimeMemberState::Idle)
            )
            .await
            .unwrap()
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn herdr_poll_and_transition_share_inflight_claim() {
        let root = tempfile::tempdir().expect("queue drain fixture root");
        let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
        let team: TeamName = "queue-team".parse().expect("team");
        let sender = "sender".parse().expect("agent");
        let recipient = "recipient".parse().expect("agent");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(&team, &sender, None, None),
                    entry(
                        &team,
                        &recipient,
                        Some(PaneId::from_cli("%7").expect("pane")),
                        None,
                    ),
                ],
                refreshed_at: None,
            })
            .expect("save roster");
        let runtime = assembly.service_runtime;
        let message_id = queue_write(root.path(), &runtime, &team, "concurrent");
        let member = MemberKey::new(team, recipient);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(ParkedSelector {
            emitter: ParkedEmitter {
                seen: Arc::clone(&seen),
                started: Arc::clone(&started),
                resume: Arc::clone(&resume),
            },
        });
        let health = RuntimeHealth::default();
        let pump = test_pump(&runtime, selector, &health);
        let blocking_bridge = test_blocking_bridge(&health);
        let polling = tokio::spawn({
            let pump = Arc::clone(&pump);
            async move { pump.tick_once().await }
        });
        started.notified().await;
        assert!(
            !drain_one(&runtime, &pump, &health, &blocking_bridge, &member, None)
                .await
                .unwrap(),
            "transition cannot overlap the poll handoff"
        );
        resume.notify_one();
        polling.await.unwrap();
        assert_eq!(*seen.lock().expect("recording lock"), vec![message_id]);
        assert!(
            !runtime
                .pending_nudge_store()
                .unwrap()
                .list_pending_members()
                .unwrap()
                .contains(&member),
            "the successful coalesced handoff settles its marker"
        );
    }

    #[tokio::test]
    async fn daemon_shutdown_releases_cancelled_transition_claim() {
        let root = tempfile::tempdir().expect("queue drain fixture root");
        let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
        let team: TeamName = "queue-team".parse().expect("team");
        let sender = "sender".parse().expect("agent");
        let recipient = "recipient".parse().expect("agent");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(&team, &sender, None, None),
                    entry(
                        &team,
                        &recipient,
                        Some(PaneId::from_cli("%7").expect("pane")),
                        None,
                    ),
                ],
                refreshed_at: None,
            })
            .expect("save roster");
        let runtime = assembly.service_runtime;
        queue_write(root.path(), &runtime, &team, "shutdown");
        let member = MemberKey::new(team, recipient);
        let started = Arc::new(Notify::new());
        let cancelled = Arc::new(Notify::new());
        let allow_cancel = Arc::new(Notify::new());
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(BlockingSelector {
            emitter: BlockingEmitter {
                started: Arc::clone(&started),
            },
        });
        let health = RuntimeHealth::default();
        let release_started = Arc::new(Notify::new());
        let drain_started = Arc::new(Notify::new());
        let (allow_release, release_receiver) = std::sync::mpsc::channel();
        let release_receiver = Arc::new(Mutex::new(release_receiver));
        let release_signal = Arc::clone(&release_started);
        let release_hook = Arc::new(move || {
            release_signal.notify_one();
            let _ = crate::shutdown_probe::bounded_recv(
                &release_receiver.lock().unwrap(),
                "queue release permission",
            );
        });
        let drain_signal = Arc::clone(&drain_started);
        let drain_hook = Arc::new(move || drain_signal.notify_one());
        let pump = Arc::new(
            Arc::try_unwrap(test_pump(&runtime, selector, &health))
                .ok()
                .unwrap()
                .with_release_test_hooks(release_hook, drain_hook),
        );
        let mut world = crate::hook_cron_composition_tests::World::new();
        world.workers.recovery_sweep =
            super::spawn_recovery_sweep(runtime.clone(), Arc::clone(&pump), health.clone());
        let tracker = world.workers.recovery_sweep.transition_tracker();
        *tracker.cancel_gate.lock().unwrap() =
            Some((Arc::clone(&cancelled), Arc::clone(&allow_cancel)));
        let (clock_release, clock_guard) = std::sync::mpsc::channel::<()>();
        let (guard_started, guard_ready) = tokio::sync::oneshot::channel();
        let guard = tokio::task::spawn_blocking(move || {
            let _ = guard_started.send(());
            crate::shutdown_probe::bounded_recv(&clock_guard, "queue clock release")
        });
        guard_ready.await.expect("clock guard started");
        tokio::time::pause();
        let sink =
            DrainOnTransitionSink::new(runtime.clone(), Arc::clone(&pump), health, tracker.clone());

        sink.on_transition(
            &member,
            RuntimeMemberState::Active,
            RuntimeMemberState::Idle,
        );
        started.notified().await;
        // The listener future models the already-signalled production pump drain.
        observe(
            &runtime,
            &member,
            RuntimeMemberState::Active,
            "2030-01-01T00:00:01Z",
        );
        let (shutdown, receiver) = tokio::sync::watch::channel(());
        let handler =
            world.handler.as_ref().clone().with_maintenance(
                Arc::clone(&pump) as Arc<dyn atm_http_runtime::RuntimeMaintenance>
            );
        let first_drain_done = Arc::new(Notify::new());
        let first_drain_signal = Arc::clone(&first_drain_done);
        let release_ready = Arc::clone(&release_started);
        let listener = async move {
            shutdown.send(()).unwrap();
            Arc::clone(&pump).start(receiver).await.unwrap();
            first_drain_signal.notify_one();
            // The final drain cannot start until the release job is blocked.
            release_ready.notified().await;
            Ok(())
        };
        let probe = crate::shutdown_probe::Probe::new();
        let mut stopping = Box::pin(crate::shutdown_probe::observe(&probe, async move {
            crate::shutdown_remaining_steps(
                listener,
                &handler,
                world.workers,
                tokio::time::Instant::now() + Duration::from_secs(10),
            )
            .await
        }));
        tokio::select! {
            _ = cancelled.notified() => {},
            result = &mut stopping => panic!("shutdown returned before cancellation: {result:?}"),
        }
        tokio::select! {
            _ = first_drain_done.notified() => {},
            result = &mut stopping => panic!("shutdown returned before the first drain: {result:?}"),
        }
        allow_cancel.notify_one();
        tokio::select! {
            _ = drain_started.notified() => {},
            result = &mut stopping => panic!("shutdown returned before the final drain: {result:?}"),
        }
        std::future::poll_fn(|cx| {
            assert!(
                stopping.as_mut().poll(cx).is_pending(),
                "shutdown returned while release was blocked"
            );
            std::task::Poll::Ready(())
        })
        .await;
        assert!(
            !probe.has_started("peer_connections"),
            "shutdown advanced past the blocked final drain"
        );
        allow_release.send(()).unwrap();
        stopping.await.unwrap();
        clock_release.send(()).expect("release clock guard");
        guard
            .await
            .expect("clock guard joined")
            .expect("clock guard released");

        sink.on_transition(
            &member,
            RuntimeMemberState::Active,
            RuntimeMemberState::Idle,
        );
        assert!(
            tracker.joins.lock().unwrap().is_empty(),
            "shutdown rejects new transition drains"
        );

        assert!(
            runtime
                .pending_nudge_store()
                .expect("pending store")
                .claim_next_pending(&member)
                .expect("claim after shutdown")
                .is_some(),
            "shutdown must release a claim held by an interrupted transition drain"
        );
    }

    /// The sweep join and the tracked transition drains share the caller's
    /// one absolute deadline: a stalled sweep leaves the transitions only
    /// what remains, never a fresh budget.
    #[tokio::test(start_paused = true)]
    async fn recovery_sweep_shutdown_spends_one_deadline_across_sweep_and_transitions() {
        let handle = RecoverySweepHandle::stalled_for_test(RuntimeHealth::default());
        let started = tokio::time::Instant::now();
        // Shorter than any step's own budget, so a fresh one shows.
        let deadline = Duration::from_secs(3);

        handle.shutdown(started + deadline).await;

        assert_eq!(started.elapsed(), deadline);
    }

    #[tokio::test]
    async fn recovery_sweep_drop_aborts_tracked_handles_when_tracker_lock_is_poisoned() {
        let tracker = TransitionDrainTracker::new(RuntimeHealth::default());
        let (aborted, receiver) = oneshot::channel();
        let (started, entered) = oneshot::channel();
        tracker.track(tokio::spawn(async move {
            let _notify_on_abort = NotifyOnDrop(Some(aborted));
            let _ = started.send(());
            std::future::pending::<()>().await;
        }));
        entered.await.expect("tracked task entered");

        let joins = Arc::clone(&tracker.joins);
        let poisoner = std::thread::spawn(move || {
            let _guard = joins.lock().expect("tracker lock");
            panic!("poison tracker lock for Drop regression coverage");
        });
        assert!(poisoner.join().is_err(), "poisoner must panic");

        drop(RecoverySweepHandle {
            join: None,
            tracker,
        });

        tokio::time::timeout(Duration::from_secs(1), receiver)
            .await
            .expect("Drop must abort the tracked handle despite lock poison")
            .expect("aborted task must drop its sentinel");
    }

    #[tokio::test]
    async fn recovery_sweep_replays_pending_after_restart() {
        let root = tempfile::tempdir().expect("queue drain fixture root");
        let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
        let team: TeamName = "queue-team".parse().expect("team");
        let sender = "sender".parse().expect("agent");
        let recipient = "recipient".parse().expect("agent");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(&team, &sender, None, None),
                    entry(
                        &team,
                        &recipient,
                        Some(PaneId::from_cli("%7").expect("pane")),
                        None,
                    ),
                ],
                refreshed_at: None,
            })
            .expect("save roster");
        let runtime = assembly.service_runtime;
        let message_id = queue_write(root.path(), &runtime, &team, "restart");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(RecordingSelector {
            emitter: RecordingEmitter {
                seen: Arc::clone(&seen),
            },
        });
        let health = RuntimeHealth::default();
        let pump = test_pump(&runtime, selector, &health);
        let blocking_bridge = test_blocking_bridge(&health);
        run_recovery_sweep_once(&runtime, &pump, &health, &blocking_bridge)
            .await
            .expect("recovery sweep");
        assert_eq!(*seen.lock().expect("recording lock"), vec![message_id]);
    }

    #[tokio::test]
    async fn recovery_sweep_isolates_one_member_failure_and_continues() {
        let root = tempfile::tempdir().expect("queue drain fixture root");
        let assembly = open_isolated_sqlite_boundary(root.path()).expect("runtime");
        let team: TeamName = "queue-team".parse().expect("team");
        let sender = "sender".parse().expect("agent");
        let first = "first".parse().expect("agent");
        let failed = "failed".parse().expect("agent");
        let third = "third".parse().expect("agent");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    entry(&team, &sender, None, None),
                    entry(
                        &team,
                        &first,
                        Some(PaneId::from_cli("%7").expect("pane")),
                        None,
                    ),
                    entry(
                        &team,
                        &failed,
                        Some(PaneId::from_cli("%8").expect("pane")),
                        None,
                    ),
                    entry(
                        &team,
                        &third,
                        Some(PaneId::from_cli("%9").expect("pane")),
                        None,
                    ),
                ],
                refreshed_at: None,
            })
            .expect("save roster");
        let runtime = assembly.service_runtime;
        let first_id = queue_write_to(root.path(), &runtime, &team, "first", "first");
        let failed_id = queue_write_to(root.path(), &runtime, &team, "failed", "failed");
        let third_id = queue_write_to(root.path(), &runtime, &team, "third", "third");
        let failed_member = MemberKey::new(team.clone(), failed);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let selector: Arc<dyn MessageReceivedHookSelector> = Arc::new(MemberOutcomeSelector {
            emitter: MemberOutcomeEmitter {
                seen: Arc::clone(&seen),
                failed_member: failed_member.clone(),
            },
        });
        let health = RuntimeHealth::default();
        let pump = test_pump(&runtime, selector, &health);
        let blocking_bridge = test_blocking_bridge(&health);

        run_recovery_sweep_once(&runtime, &pump, &health, &blocking_bridge)
            .await
            .expect("member-isolated recovery sweep");

        assert_eq!(
            *seen.lock().expect("recording lock"),
            vec![first_id, third_id]
        );
        assert_eq!(health.snapshot().queue_drain_failures_total, 1);
        assert_eq!(
            runtime
                .pending_nudge_store()
                .expect("pending store")
                .list_pending_members()
                .expect("pending members"),
            vec![failed_member]
        );
        assert_ne!(failed_id, first_id);
    }

    struct RecordingSelector {
        emitter: RecordingEmitter,
    }

    impl sealed::Sealed for RecordingSelector {}

    impl MessageReceivedHookSelector for RecordingSelector {
        fn select_emitter(
            &self,
            _dispatch: &BuiltInPostSendDispatch,
        ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
            Some(&self.emitter)
        }
    }

    struct RecordingEmitter {
        seen: Arc<Mutex<Vec<atm_core::schema::AtmMessageId>>>,
    }

    impl sealed::Sealed for RecordingEmitter {}

    impl AsyncMessageReceivedHookEmitter for RecordingEmitter {
        fn emit_received_message(
            &self,
            dispatch: BuiltInPostSendDispatch,
            _deadline: RequestDeadline,
        ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
        {
            self.seen
                .lock()
                .expect("recording lock")
                .push(dispatch.event.message_id);
            Box::pin(async { Ok(PostSendEmissionPath::LocalTmux) })
        }
    }

    struct MemberOutcomeSelector {
        emitter: MemberOutcomeEmitter,
    }

    impl sealed::Sealed for MemberOutcomeSelector {}

    impl MessageReceivedHookSelector for MemberOutcomeSelector {
        fn select_emitter(
            &self,
            _dispatch: &BuiltInPostSendDispatch,
        ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
            Some(&self.emitter)
        }
    }

    struct MemberOutcomeEmitter {
        seen: Arc<Mutex<Vec<atm_core::schema::AtmMessageId>>>,
        failed_member: MemberKey,
    }

    impl sealed::Sealed for MemberOutcomeEmitter {}

    impl AsyncMessageReceivedHookEmitter for MemberOutcomeEmitter {
        fn emit_received_message(
            &self,
            dispatch: BuiltInPostSendDispatch,
            _deadline: RequestDeadline,
        ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
        {
            if MemberKey::new(
                dispatch.event.recipient_team.clone(),
                dispatch.event.recipient.clone(),
            ) == self.failed_member
            {
                return Box::pin(async {
                    Err(atm_error::from_code_with_defaults(
                        atm_error::ATM_INTERNAL_ERROR,
                        "induced member dispatch failure",
                    ))
                });
            }
            self.seen
                .lock()
                .expect("recording lock")
                .push(dispatch.event.message_id);
            Box::pin(async { Ok(PostSendEmissionPath::LocalTmux) })
        }
    }

    struct GraftSelector {
        seen: Arc<Mutex<Vec<atm_core::schema::AtmMessageId>>>,
    }
    impl sealed::Sealed for GraftSelector {}
    impl MessageReceivedHookSelector for GraftSelector {
        fn select_emitter(
            &self,
            _: &BuiltInPostSendDispatch,
        ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
            Some(self)
        }
    }
    impl AsyncMessageReceivedHookEmitter for GraftSelector {
        fn emit_received_message(
            &self,
            dispatch: BuiltInPostSendDispatch,
            _: RequestDeadline,
        ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
        {
            assert!(matches!(
                dispatch.target,
                atm_core::boundary::PostSendBuiltInTarget::Graft(_)
            ));
            self.seen.lock().unwrap().push(dispatch.event.message_id);
            Box::pin(async { Ok(PostSendEmissionPath::GraftPort) })
        }
    }

    struct ParkedSelector {
        emitter: ParkedEmitter,
    }
    impl sealed::Sealed for ParkedSelector {}
    impl MessageReceivedHookSelector for ParkedSelector {
        fn select_emitter(
            &self,
            _: &BuiltInPostSendDispatch,
        ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
            Some(&self.emitter)
        }
    }
    struct ParkedEmitter {
        seen: Arc<Mutex<Vec<atm_core::schema::AtmMessageId>>>,
        started: Arc<Notify>,
        resume: Arc<Notify>,
    }
    impl sealed::Sealed for ParkedEmitter {}
    impl AsyncMessageReceivedHookEmitter for ParkedEmitter {
        fn emit_received_message(
            &self,
            dispatch: BuiltInPostSendDispatch,
            _: RequestDeadline,
        ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
        {
            self.seen.lock().unwrap().push(dispatch.event.message_id);
            Box::pin(async {
                self.started.notify_one();
                self.resume.notified().await;
                Ok(PostSendEmissionPath::LocalTmux)
            })
        }
    }

    struct BlockingSelector {
        emitter: BlockingEmitter,
    }

    impl sealed::Sealed for BlockingSelector {}

    impl MessageReceivedHookSelector for BlockingSelector {
        fn select_emitter(
            &self,
            _dispatch: &BuiltInPostSendDispatch,
        ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
            Some(&self.emitter)
        }
    }

    struct BlockingEmitter {
        started: Arc<Notify>,
    }

    impl sealed::Sealed for BlockingEmitter {}
    impl AsyncMessageReceivedHookEmitter for BlockingEmitter {
        fn emit_received_message(
            &self,
            _: BuiltInPostSendDispatch,
            _: RequestDeadline,
        ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
        {
            Box::pin(async move {
                self.started.notify_one();
                std::future::pending().await
            })
        }
    }

    fn queue_write(
        root: &std::path::Path,
        runtime: &atm_core::LocalServiceRuntime,
        team: &TeamName,
        body: &str,
    ) -> atm_core::schema::AtmMessageId {
        queue_write_to(root, runtime, team, "recipient", body)
    }

    fn queue_write_to(
        root: &std::path::Path,
        runtime: &atm_core::LocalServiceRuntime,
        team: &TeamName,
        recipient: &str,
        body: &str,
    ) -> atm_core::schema::AtmMessageId {
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let recipient_address = format!("{recipient}@{team}");
        let request = WriteRequest::new(
            home.clone(),
            home,
            "sender".parse().expect("sender"),
            &recipient_address,
            team.clone(),
            SendMessageSource::Inline(body.to_owned()),
            None,
            false,
            None,
            false,
        )
        .expect("write request")
        .with_nudge_mode(NudgeMode::Deferred);
        let message = write_mail_with_runtime(request, &NullObservability, runtime)
            .expect("queue write")
            .persisted_message_id();
        use std::str::FromStr;
        runtime.apply_roster_runtime_observations(
            team,
            &[
                atm_core::protocol::RosterRuntimeObservationUpdate::observed(
                    recipient.parse().expect("recipient"),
                    RuntimeMemberState::Idle,
                    atm_core::protocol::RuntimeObservationSource::Heartbeat,
                    atm_core::types::IsoTimestamp::from_str("2030-01-01T00:00:00Z").unwrap(),
                ),
            ],
        );
        message
    }

    fn entry(
        team: &TeamName,
        agent: &atm_core::types::AgentName,
        pane: Option<PaneId>,
        backend: Option<&str>,
    ) -> RosterEntry {
        let metadata_json = backend.map_or_else(
            Default::default,
            atm_core::delivery_channel::test_backend_type_metadata,
        );
        RosterEntry {
            harness_session: None,
            team_name: team.clone(),
            agent_name: agent.clone(),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::ClaudeCode,
            agent_type: AgentType::default(),
            model: ModelName::default(),
            recipient_pane_id: pane,
            metadata_json,
        }
    }
}
