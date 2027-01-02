//! Tokio-owned polling pump for deferred Herdr queue nudges.

use sc_error::Error;
mod ordinary;
mod release_guard;
pub(crate) mod task_pass;

use release_guard::ReleasePendingOnDrop;
use task_pass::runtime_state;

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atm_core::LocalServiceRuntime;
use atm_core::api::RequestDeadline;
use atm_core::boundary::{
    DurableRosterStore, MemberKey, MessageReceivedHookSelector, NudgeKind, PendingNudgeStore,
};
use atm_core::delivery_channel::{HerdrAgentName, HerdrSession, local_message_received_backend};

use atm_core::nudge_dispatch::{
    is_terminal_escalation_message, load_received_hook_dispatch_message,
    rebuild_received_hook_dispatch,
};
use atm_core::protocol::{
    RosterRuntimeObservation, RosterRuntimeObservationUpdate, RuntimeMemberState,
    RuntimeObservationSource,
};
use atm_core::types::IsoTimestamp;
use atm_herdr::{AgentSnapshot, HerdrProcessAdapter};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::herdr_escalation::EscalationState;
use crate::router_support::BoundedBlockingBridge;
use crate::runtime_health::RuntimeHealth;

/// Poll cadence required by AQ2.7.
pub const HERDR_POLL_INTERVAL_MS: u64 = 5_000;
/// Maximum number of prompts admitted by one poll tick.
pub const HERDR_MAX_PROMPTS_PER_TICK: usize = 16;
/// Consecutive no-input releases before one retry-budget attempt is spent.
pub const HERDR_MAX_CONSECUTIVE_RELEASES: u32 = 10;
const HERDR_REQUEST_BUDGET: Duration = Duration::from_secs(5);

pub(crate) fn herdr_request_deadline() -> RequestDeadline {
    RequestDeadline::after(HERDR_REQUEST_BUDGET)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HerdrQueueWakeStats {
    pub listed_sessions: usize,
    pub pending_members: usize,
    pub idle_members: usize,
    pub prompted: usize,
    pub released: usize,
    pub breaker_open: usize,
    pub not_present: usize,
    pub task_reminders: usize,
    pub task_reminders_failed: usize,
    pub task_reminders_unrenderable: usize,
    pub lead_notifications: usize,
    pub blocked_escalations: usize,
    pub escalation_writes_failed: usize,
    pub task_step_skipped: bool,
    pub last_tick_at: Option<IsoTimestamp>,
}

#[derive(Clone)]
pub struct HerdrQueueWakePump {
    pub(crate) service_runtime: LocalServiceRuntime,
    selector: Arc<dyn MessageReceivedHookSelector>,
    runtime_health: RuntimeHealth,
    pub(crate) herdr_process: Arc<dyn HerdrProcessAdapter>,
    cursor: Arc<Mutex<usize>>,
    release_streaks: Arc<Mutex<HashMap<MemberKey, u32>>>,
    notified_episodes: Arc<Mutex<HashMap<MemberKey, ordinary::Episode>>>,
    in_flight_members: Arc<Mutex<HashSet<MemberKey>>>,
    clock: Arc<dyn Fn() -> IsoTimestamp + Send + Sync>,
    pub(crate) escalation_state: EscalationState,
    pub(crate) daemon_home: PathBuf,
    task_step_available: Arc<Mutex<Option<bool>>>,
    #[cfg(test)]
    last_stats: Arc<Mutex<HerdrQueueWakeStats>>,
    release_handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
    #[cfg(feature = "test-support")]
    release_test_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(feature = "test-support")]
    drain_test_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) blocking_bridge: BoundedBlockingBridge,
    pub(crate) task_telemetry: atm_runtime::TaskTelemetryRuntime,
    #[cfg(test)]
    pub(crate) handoff_cleanup_test_gate:
        Arc<Mutex<Option<crate::herdr_queue_wake_test_gates::Gate>>>,
    #[cfg(test)]
    pub(crate) prompt_started_test_gate: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
}

impl HerdrQueueWakePump {
    #[must_use]
    pub fn new(
        service_runtime: LocalServiceRuntime,
        selector: Arc<dyn MessageReceivedHookSelector>,
        runtime_health: RuntimeHealth,
        herdr_process: Arc<dyn HerdrProcessAdapter>,
    ) -> Self {
        Self {
            service_runtime,
            selector,
            runtime_health: runtime_health.clone(),
            herdr_process,
            cursor: Arc::new(Mutex::new(0)),
            release_streaks: Arc::new(Mutex::new(HashMap::new())),
            notified_episodes: Arc::new(Mutex::new(HashMap::new())),
            in_flight_members: Arc::new(Mutex::new(HashSet::new())),
            clock: Arc::new(IsoTimestamp::now),
            escalation_state: EscalationState::default(),
            daemon_home: PathBuf::new(),
            task_step_available: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            last_stats: Arc::new(Mutex::new(HerdrQueueWakeStats::default())),
            release_handles: Arc::new(Mutex::new(Vec::new())),
            #[cfg(feature = "test-support")]
            release_test_hook: None,
            #[cfg(feature = "test-support")]
            drain_test_hook: None,
            blocking_bridge: BoundedBlockingBridge::new(
                NonZeroUsize::new(HERDR_MAX_PROMPTS_PER_TICK)
                    .expect("Herdr blocking capacity is non-zero"),
                runtime_health,
            ),
            task_telemetry: atm_runtime::TaskTelemetryRuntime::disabled(),
            #[cfg(test)]
            handoff_cleanup_test_gate: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            prompt_started_test_gate: Arc::new(Mutex::new(None)),
        }
    }

    /// Supplies the daemon home used by daemon-originated escalation mail.
    #[must_use]
    pub fn with_daemon_home(mut self, daemon_home: PathBuf) -> Self {
        self.daemon_home = daemon_home;
        self
    }

    /// Projects committed reminder, reset, lead-notification and handoff rows
    /// through the bounded runtime handle; the default is disabled.
    #[must_use]
    pub fn with_task_telemetry(mut self, runtime: atm_runtime::TaskTelemetryRuntime) -> Self {
        self.task_telemetry = runtime;
        self
    }

    /// Replaces the pump clock; for workspace tests that age the task ledger.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> IsoTimestamp + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Installs controlled release and final-drain signals for integration tests.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_release_test_hooks(
        mut self,
        release: Arc<dyn Fn() + Send + Sync>,
        drain: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        self.release_test_hook = Some(release);
        self.drain_test_hook = Some(drain);
        self
    }

    /// Starts the single polling task. The task owns no per-member workers.
    pub fn start(self: Arc<Self>, mut shutdown: watch::Receiver<()>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(HERDR_POLL_INTERVAL_MS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    changed = shutdown.changed() => {
                        let _ = changed;
                        break;
                    }
                    _ = interval.tick() => {
                        tokio::select! {
                            changed = shutdown.changed() => {
                                let _ = changed;
                                break;
                            }
                            _ = self.tick_once() => {}
                        }
                    }
                }
            }
            self.await_release_handles(herdr_request_deadline()).await;
        })
    }

    async fn await_release_handles(&self, deadline: RequestDeadline) {
        loop {
            let handles = std::mem::take(
                &mut *self
                    .release_handles
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            if handles.is_empty() {
                return;
            }
            for mut handle in handles {
                let expired = match deadline.remaining() {
                    Some(remaining) => tokio::time::timeout(remaining, &mut handle).await.is_err(),
                    None => true,
                };
                if expired {
                    handle.abort();
                    tracing::warn!(
                        subsystem = "herdr_queue_wake",
                        action = "queue_claim_release_shutdown",
                        outcome = "deadline_exceeded",
                        "Herdr queue release drain exceeded its shutdown deadline"
                    );
                }
            }
        }
    }

    fn prune_finished_release_handles(&self) {
        self.release_handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|handle| !handle.is_finished());
    }

    /// Runs one complete roster/list/claim/dispatch pass.
    pub async fn tick_once(&self) {
        self.prune_finished_release_handles();
        let mut stats = HerdrQueueWakeStats {
            last_tick_at: Some((self.clock)()),
            ..HerdrQueueWakeStats::default()
        };
        let pending_store = match self.service_runtime.pending_nudge_store() {
            Ok(store) => store,
            Err(error) => {
                self.log_tick_skip(
                    &stats,
                    "pending_store_resolve",
                    "unavailable",
                    &error,
                    "Herdr queue wake skipped: pending store unavailable",
                );
                return;
            }
        };
        let roster_store = self.service_runtime.shared_roster_store_arc();
        let pending_members = match self
            .blocking_bridge
            .run(herdr_request_deadline(), {
                let pending_store = Arc::clone(&pending_store);
                move || pending_store.list_pending_members()
            })
            .await
        {
            Ok(members) => members,
            Err(error) => {
                self.log_tick_skip(
                    &stats,
                    "pending_member_list",
                    "failed",
                    &error,
                    "Herdr queue wake skipped: pending roster unavailable",
                );
                return;
            }
        };
        stats.pending_members = pending_members.len();
        let pending_set: HashSet<_> = pending_members.into_iter().collect();
        let candidates = match self
            .blocking_bridge
            .run(herdr_request_deadline(), {
                let pending_set = pending_set.clone();
                move || herdr_candidates(roster_store.as_ref(), &pending_set)
            })
            .await
        {
            Ok(candidates) => candidates,
            Err(error) => {
                self.log_tick_skip(
                    &stats,
                    "roster_candidates",
                    "failed",
                    &error,
                    "Herdr queue wake skipped: roster unavailable",
                );
                return;
            }
        };
        self.process_candidates(pending_store, candidates, &mut stats)
            .await;
        self.finish_tick(stats);
    }

    async fn process_candidates(
        &self,
        pending_store: Arc<dyn PendingNudgeStore + Send + Sync>,
        candidates: Vec<HerdrCandidate>,
        stats: &mut HerdrQueueWakeStats,
    ) {
        let (mut eligible, task_candidates) = self.list_eligible(candidates, stats).await;
        self.observe_queue_activity(&task_candidates);
        let prepared_task_pass = self.prepare_task_pass(stats, &task_candidates).await;
        if let Some(prepared) = prepared_task_pass.as_ref() {
            eligible.retain(|candidate| prepared.queue_drain_allowed(&candidate.key));
        }
        let prompted_members = self
            .drain_eligible(pending_store, eligible, prepared_task_pass.as_ref(), stats)
            .await;
        if let Some(prepared_task_pass) = prepared_task_pass {
            self.remind_open_tasks(
                prepared_task_pass,
                task_candidates,
                &prompted_members,
                stats,
            )
            .await;
        }
    }

    fn log_tick_skip(
        &self,
        stats: &HerdrQueueWakeStats,
        action: &str,
        outcome: &str,
        error: &Error,
        reason: &str,
    ) {
        tracing::warn!(subsystem = "herdr_queue_wake", action, outcome, error = %atm_error::render(error), "{reason}");
        self.save_stats(stats);
    }

    fn finish_tick(&self, stats: HerdrQueueWakeStats) {
        self.save_stats(&stats);
        tracing::info!(
            event = "herdr_queue_poll_tick",
            listed_sessions = stats.listed_sessions,
            pending_members = stats.pending_members,
            idle_members = stats.idle_members,
            prompted = stats.prompted,
            released = stats.released,
            breaker_open = stats.breaker_open,
            task_reminders = stats.task_reminders,
            task_reminders_failed = stats.task_reminders_failed,
            task_reminders_unrenderable = stats.task_reminders_unrenderable,
            lead_notifications = stats.lead_notifications,
            blocked_escalations = stats.blocked_escalations,
            escalation_writes_failed = stats.escalation_writes_failed,
            task_step_skipped = stats.task_step_skipped,
            "Herdr queue wake poll tick"
        );
    }

    async fn list_eligible(
        &self,
        candidates: Vec<HerdrCandidate>,
        stats: &mut HerdrQueueWakeStats,
    ) -> (Vec<HerdrCandidate>, Vec<MemberObservation>) {
        self.prune_member_state(&candidates);
        let mut by_session: HashMap<Option<HerdrSession>, Vec<HerdrCandidate>> = HashMap::new();
        let mut eligible = Vec::new();
        let mut task_candidates = Vec::new();
        for candidate in candidates {
            match &candidate.target {
                CandidateTarget::Herdr(target) => {
                    by_session
                        .entry(target.session.clone())
                        .or_default()
                        .push(candidate);
                }
                CandidateTarget::RosterOnly => {
                    if let Some(record) = self
                        .service_runtime
                        .roster_ephemeral_state(candidate.key.team(), candidate.key.agent())
                    {
                        let (state, state_changed_at) = member_activity(&record.runtime);
                        let observation = MemberObservation {
                            member: candidate.key.clone(),
                            state,
                            state_changed_at,
                        };
                        let idle = observation.state == RuntimeMemberState::Idle;
                        task_candidates.push(observation);
                        if candidate.pending && idle {
                            eligible.push(candidate);
                        }
                    }
                }
            }
        }
        for (session, members) in by_session {
            stats.listed_sessions += 1;
            match self
                .herdr_process
                .list(session.as_ref(), herdr_request_deadline())
                .await
            {
                Ok(outcome) => {
                    self.collect_idle_members(
                        outcome.agents,
                        members,
                        (self.clock)(),
                        stats,
                        &mut eligible,
                        &mut task_candidates,
                    );
                }
                Err(error) => {
                    self.record_unavailable_members(&members, (self.clock)());
                    if error.is_infrastructure() {
                        stats.breaker_open += 1;
                    }
                    log_herdr_list_failure(&session, &error);
                }
            }
        }
        eligible.sort_by(|left, right| member_order(&left.key, &right.key));
        task_candidates.sort_by(|left, right| member_order(&left.member, &right.member));
        (eligible, task_candidates)
    }

    fn apply_herdr_observations(
        &self,
        snapshots: &HashMap<&str, &AgentSnapshot>,
        members: &[HerdrCandidate],
        observed_at: IsoTimestamp,
    ) -> HashMap<MemberKey, RosterRuntimeObservation> {
        let updates = members.iter().filter_map(|member| {
            let CandidateTarget::Herdr(target) = &member.target else {
                return None;
            };
            let Some(status) = snapshots
                .get(target.agent.as_str())
                .map(|snapshot| snapshot.status)
            else {
                return Some((
                    member.key.team().clone(),
                    RosterRuntimeObservationUpdate::herdr_absent(
                        member.key.agent().clone(),
                        observed_at,
                    ),
                ));
            };
            let state = runtime_state(status);
            Some((
                member.key.team().clone(),
                RosterRuntimeObservationUpdate::herdr_status(
                    member.key.agent().clone(),
                    state,
                    observed_at,
                ),
            ))
        });
        self.apply_member_updates(updates)
    }

    fn record_unavailable_members(&self, members: &[HerdrCandidate], observed_at: IsoTimestamp) {
        let updates = members.iter().map(|member| {
            (
                member.key.team().clone(),
                RosterRuntimeObservationUpdate::unavailable(
                    member.key.agent().clone(),
                    RuntimeObservationSource::HerdrPoll,
                    observed_at,
                ),
            )
        });
        let _ = self.apply_member_updates(updates);
    }

    fn apply_member_updates(
        &self,
        updates: impl Iterator<Item = (atm_core::types::TeamName, RosterRuntimeObservationUpdate)>,
    ) -> HashMap<MemberKey, RosterRuntimeObservation> {
        let mut teams = HashMap::<_, Vec<_>>::new();
        for (team, update) in updates {
            teams.entry(team).or_default().push(update);
        }
        let mut accepted = HashMap::new();
        for (team, updates) in teams {
            for outcome in self
                .service_runtime
                .apply_roster_runtime_observations(&team, &updates)
            {
                accepted.insert(MemberKey::new(team.clone(), outcome.agent), outcome.current);
            }
        }
        accepted
    }

    async fn drain_eligible(
        &self,
        pending_store: Arc<dyn PendingNudgeStore + Send + Sync>,
        eligible: Vec<HerdrCandidate>,
        tasks: Option<&task_pass::PreparedTaskPass>,
        stats: &mut HerdrQueueWakeStats,
    ) -> HashSet<MemberKey> {
        let mut prompted_members = HashSet::new();
        if eligible.is_empty() {
            return prompted_members;
        }
        let start = *self
            .cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            % eligible.len();
        let mut visited = 0;
        for offset in 0..eligible.len() {
            if stats.prompted >= HERDR_MAX_PROMPTS_PER_TICK {
                break;
            }
            visited += 1;
            let candidate = &eligible[(start + offset) % eligible.len()];
            if self
                .process_candidate(
                    &pending_store,
                    candidate,
                    tasks.map_or(0, |tasks| tasks.task_count(&candidate.key)),
                    stats,
                )
                .await
                .is_some()
            {
                prompted_members.insert(candidate.key.clone());
            }
        }
        *self
            .cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = (start + visited) % eligible.len();
        prompted_members
    }

    fn prune_member_state(&self, candidates: &[HerdrCandidate]) {
        let members: HashSet<_> = candidates
            .iter()
            .map(|candidate| candidate.key.clone())
            .collect();
        self.release_streaks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|member, _| members.contains(member));
        self.notified_episodes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|member, _| members.contains(member));
    }

    async fn process_candidate(
        &self,
        pending_store: &Arc<dyn PendingNudgeStore + Send + Sync>,
        member: &HerdrCandidate,
        task_count: usize,
        stats: &mut HerdrQueueWakeStats,
    ) -> Option<atm_core::schema::AtmMessageId> {
        let (_in_flight, notified, generation) = self.begin_member(&member.key)?;
        let special = self.claim_member(pending_store, &member.key).await;
        let batch = if special.is_none() && !notified {
            self.lease_ordinary(pending_store, &member.key).await
        } else {
            None
        };
        let claim = special.or_else(|| batch.as_ref()?.claims.first().cloned())?;
        let mut release = self.release_guard(pending_store, &member.key, &claim, batch);
        let mut queued_dispatch = match self.rebuild_dispatch(member, claim.msg).await {
            Ok(Some(dispatch)) => dispatch,
            Ok(None) | Err(_) => {
                release_failed_claim(
                    &mut release,
                    stats,
                    member,
                    &claim,
                    "dispatch_failed_released",
                    "Herdr queue dispatch could not be rebuilt",
                )
                .await;
                return None;
            }
        };
        if !still_idle(&self.service_runtime, &member.key) {
            release_failed_claim(
                &mut release,
                stats,
                member,
                &claim,
                "held_not_idle",
                "Herdr queue prompt skipped after the live idle recheck",
            )
            .await;
            return None;
        }
        let ordinary = release.batch().is_some();
        if let Some(batch) = release.batch() {
            ordinary::set_inbox_prompt(
                &mut queued_dispatch.dispatch.target,
                batch.unread_count,
                batch.pending_ack_count,
                task_count,
            );
        }
        self.emit_claim(
            queued_dispatch,
            member,
            claim,
            &mut release,
            stats,
            ordinary.then_some(generation),
        )
        .await
    }

    async fn rebuild_dispatch(
        &self,
        member: &HerdrCandidate,
        message_id: atm_core::schema::AtmMessageId,
    ) -> Result<Option<QueuedDispatch>, Error> {
        let runtime = self.service_runtime.clone();
        let member_key = member.key.clone();
        let message = self
            .blocking_bridge
            .run(herdr_request_deadline(), move || {
                load_received_hook_dispatch_message(&runtime, &member_key, message_id)
            })
            .await?;
        let Some(message) = message else {
            return Ok(None);
        };
        let dispatch = rebuild_received_hook_dispatch(
            &self.service_runtime,
            &member.key,
            message_id,
            NudgeKind::Queue,
            &message,
        )?;
        Ok(dispatch.map(|dispatch| QueuedDispatch {
            dispatch,
            terminal_after_handoff: is_terminal_escalation_message(&message),
        }))
    }

    async fn emit_claim(
        &self,
        queued_dispatch: QueuedDispatch,
        member: &HerdrCandidate,
        claim: atm_core::boundary::NudgeClaim,
        release: &mut ReleasePendingOnDrop,
        stats: &mut HerdrQueueWakeStats,
        ordinary_generation: Option<u64>,
    ) -> Option<atm_core::schema::AtmMessageId> {
        let Some(emitter) = self.selector.select_emitter(&queued_dispatch.dispatch) else {
            release_failed_claim(
                release,
                stats,
                member,
                &claim,
                "held_target_not_present",
                "Herdr queue selector returned no emitter",
            )
            .await;
            return None;
        };
        let settlement = if let Some(generation) = ordinary_generation {
            let Some(permit) = self.blocking_bridge.try_reserve() else {
                // No prompt was sent. Leave the lease to expire without consuming an attempt.
                release.disarm();
                tracing::debug!(member = %member.key, "Herdr queue settlement capacity unavailable");
                return None;
            };
            Some((generation, permit))
        } else {
            None
        };
        #[cfg(test)]
        self.notify_prompt_started_test_gate();
        let QueuedDispatch {
            dispatch,
            terminal_after_handoff,
        } = queued_dispatch;
        if terminal_after_handoff
            && !self
                .reserve_terminal_handoff(member, &claim, release, stats)
                .await
        {
            return None;
        }
        match emitter
            .emit_received_message(dispatch, herdr_request_deadline())
            .await
        {
            Ok(_) => {
                let message_id = claim.msg;
                self.complete_successful_claim(
                    member,
                    claim,
                    terminal_after_handoff,
                    release,
                    stats,
                    settlement,
                )
                .await;
                Some(message_id)
            }
            Err(error) => {
                drop(settlement);
                let uncertain_ordinary = ordinary_generation.is_some()
                    && error.code().class() == atm_error::OUTCOME_UNKNOWN;
                self.handle_emit_error(
                    error,
                    member,
                    &claim,
                    terminal_after_handoff,
                    release,
                    stats,
                )
                .await;
                uncertain_ordinary.then_some(claim.msg)
            }
        }
    }

    async fn handle_emit_error(
        &self,
        error: Error,
        member: &HerdrCandidate,
        claim: &atm_core::boundary::NudgeClaim,
        terminal_after_handoff: bool,
        release: &mut ReleasePendingOnDrop,
        stats: &mut HerdrQueueWakeStats,
    ) {
        if error.code().class() == atm_error::OUTCOME_UNKNOWN {
            if release.batch().is_some() {
                release.requeue_after_lease().await;
                return;
            }
            release.disarm();
            self.rearm_handoff(member, claim, terminal_after_handoff)
                .await;
            self.reset_release_streak(&member.key);
            tracing::warn!(member = %member.key, msg_id = %claim.msg, code = ?error.code(),
                "queue handoff outcome unknown; next reminder deferred");
            return;
        }
        if terminal_after_handoff && error.code() == atm_error::ATM_POST_SEND_HERDR_PROMPT_FAILED {
            self.restore_terminal_handoff(member, claim).await;
        }
        if error.code() == atm_error::ATM_HERDR_UNAVAILABLE {
            stats.breaker_open += 1;
        }
        let outcome = if error.code() == atm_error::ATM_HERDR_PROMPT_FAILED {
            release.requeue().await;
            "dispatch_failed_requeued"
        } else {
            release.release_without_input().await;
            match error.code() {
                code if code == atm_error::ATM_HERDR_AGENT_NOT_VISIBLE => "held_target_not_present",
                code if code == atm_error::ATM_POST_SEND_HERDR_PROMPT_FAILED => {
                    "blocked_before_input_released"
                }
                _ => "dispatch_failed_released",
            }
        };
        stats.released += 1;
        tracing::info!(
            event = "herdr_queue_poll_outcome",
            member = %member.key,
            msg_id = %claim.msg,
            queue_kind = NudgeKind::Queue.as_str(),
            outcome,
            error_code = ?error.code(),
            "Herdr queue prompt failed"
        );
    }

    async fn reserve_terminal_handoff(
        &self,
        member: &HerdrCandidate,
        claim: &atm_core::boundary::NudgeClaim,
        release: &mut ReleasePendingOnDrop,
        stats: &mut HerdrQueueWakeStats,
    ) -> bool {
        let result = self.terminal_handoff(member, claim, true).await;
        let Err(error) = result else {
            // The reservation is now the durable terminal state. Disarm the
            // claim guard so an ambiguous emitter error cannot requeue it.
            release.disarm();
            return true;
        };

        self.runtime_health
            .record_graft_queue_marker_clear_failure();
        release.release_without_input().await;
        stats.released += 1;
        tracing::warn!(
            subsystem = "herdr_queue_wake",
            action = "terminal_handoff_reservation",
            outcome = "failed",
            member = %member.key,
            msg_id = %claim.msg,
            error = %atm_error::render(&error),
            "terminal escalation was not prompted because its durable one-shot reservation failed"
        );
        false
    }

    async fn restore_terminal_handoff(
        &self,
        member: &HerdrCandidate,
        claim: &atm_core::boundary::NudgeClaim,
    ) {
        if let Err(error) = self.terminal_handoff(member, claim, false).await {
            self.runtime_health
                .record_graft_queue_marker_clear_failure();
            tracing::warn!(
                subsystem = "herdr_queue_wake",
                action = "terminal_handoff_restore",
                outcome = "failed",
                member = %member.key,
                msg_id = %claim.msg,
                error = %atm_error::render(&error),
                "rejected terminal escalation handoff could not restore its queue marker"
            );
        }
    }

    async fn terminal_handoff(
        &self,
        member: &HerdrCandidate,
        claim: &atm_core::boundary::NudgeClaim,
        reserve: bool,
    ) -> Result<(), Error> {
        let runtime = self.service_runtime.clone();
        let member = member.key.clone();
        let claim = claim.clone();
        self.blocking_bridge
            .run(herdr_request_deadline(), move || {
                if reserve {
                    atm_core::nudge_dispatch::reserve_queue_marker_for_terminal_handoff(
                        &runtime, &member, &claim,
                    )
                } else {
                    atm_core::nudge_dispatch::restore_queue_marker_after_failed_terminal_handoff(
                        &runtime, &member, &claim,
                    )
                }
            })
            .await
    }

    async fn complete_successful_claim(
        &self,
        member: &HerdrCandidate,
        claim: atm_core::boundary::NudgeClaim,
        terminal_after_handoff: bool,
        release: &mut ReleasePendingOnDrop,
        stats: &mut HerdrQueueWakeStats,
        settlement: Option<(u64, tokio::sync::OwnedSemaphorePermit)>,
    ) {
        if let Some((generation, permit)) = settlement {
            {
                let mut episodes = self
                    .notified_episodes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let episode = episodes.entry(member.key.clone()).or_default();
                if episode.generation == generation {
                    episode.notified = true;
                }
            }
            release.settle(permit).await;
        } else {
            // Herdr has accepted the prompt. Disarm before any cleanup await so
            // cancellation cannot re-release an already delivered claim.
            release.disarm();
            self.rearm_handoff(member, &claim, terminal_after_handoff)
                .await;
        }
        #[cfg(test)]
        self.await_handoff_cleanup_test_gate().await;
        self.reset_release_streak(&member.key);
        stats.prompted += 1;
        tracing::info!(
            event = "herdr_queue_poll_outcome",
            member = %member.key,
            msg_id = %claim.msg,
            queue_kind = NudgeKind::Queue.as_str(),
            outcome = "prompted",
            "Herdr queue prompt accepted"
        );
    }

    async fn rearm_handoff(
        &self,
        member: &HerdrCandidate,
        claim: &atm_core::boundary::NudgeClaim,
        terminal_after_handoff: bool,
    ) {
        let runtime = self.service_runtime.clone();
        let member_key = member.key.clone();
        let message_id = claim.msg;
        let now = (self.clock)();
        let next_due = atm_core::boundary::next_reminder_due(now);
        let health = self.runtime_health.clone();
        let _ = self
            .blocking_bridge
            .run(herdr_request_deadline(), move || {
                if !terminal_after_handoff {
                    atm_core::nudge_dispatch::rearm_queue_marker_after_handoff(
                        &runtime,
                        &member_key,
                        &message_id,
                        next_due,
                        || health.record_graft_queue_marker_clear_failure(),
                    );
                }
                Ok(())
            })
            .await;
    }

    #[must_use]
    #[cfg(test)]
    fn stats(&self) -> HerdrQueueWakeStats {
        self.last_stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[cfg(test)]
    fn cursor_position(&self) -> usize {
        *self
            .cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    fn release_streak_for(&self, member: &MemberKey) -> u32 {
        self.release_streaks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(member)
            .copied()
            .unwrap_or_default()
    }

    fn save_stats(&self, stats: &HerdrQueueWakeStats) {
        self.runtime_health
            .record_herdr_queue_tick(stats.last_tick_at);
        #[cfg(test)]
        {
            *self
                .last_stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = stats.clone();
        }
    }

    fn reset_release_streak(&self, member: &MemberKey) {
        self.release_streaks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(member);
    }
}

async fn release_failed_claim(
    release: &mut ReleasePendingOnDrop,
    stats: &mut HerdrQueueWakeStats,
    member: &HerdrCandidate,
    claim: &atm_core::boundary::NudgeClaim,
    outcome: &str,
    reason: &str,
) {
    release.release_without_input().await;
    stats.released += 1;
    tracing::info!(event = "herdr_queue_poll_outcome", member = %member.key,
        msg_id = %claim.msg, queue_kind = NudgeKind::Queue.as_str(), outcome, "{reason}");
}

fn log_herdr_list_failure(session: &Option<HerdrSession>, error: &atm_herdr::HerdrError) {
    let code = Error::from(error.clone()).code();
    tracing::warn!(
        subsystem = "herdr_queue_wake",
        action = "herdr_list",
        outcome = "failed",
        session = ?session,
        code = %code,
        failure_class = error.diagnostic_name(),
        error = ?error,
        "Herdr queue wake list failed: {code}"
    );
}

impl crate::RuntimeMaintenance for HerdrQueueWakePump {
    fn start(&self, shutdown: watch::Receiver<()>) -> JoinHandle<()> {
        Arc::new(self.clone()).start(shutdown)
    }

    fn drain(
        &self,
        deadline: tokio::time::Instant,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        #[cfg(feature = "test-support")]
        if let Some(hook) = &self.drain_test_hook {
            hook();
        }
        Box::pin(self.await_release_handles(RequestDeadline::after_at(
            deadline.into_std(),
            Duration::ZERO,
        )))
    }
}

#[derive(Clone)]
struct HerdrCandidate {
    key: MemberKey,
    pending: bool,
    target: CandidateTarget,
}

struct QueuedDispatch {
    dispatch: atm_core::boundary::BuiltInPostSendDispatch,
    terminal_after_handoff: bool,
}

#[derive(Clone)]
enum CandidateTarget {
    Herdr(HerdrTarget),
    RosterOnly,
}

#[derive(Clone)]
struct HerdrTarget {
    agent: HerdrAgentName,
    session: Option<HerdrSession>,
}

/// One accepted runtime observation. The task-disposition pass consumes this
/// rather than making eligibility decisions from a poll snapshot.
#[derive(Clone)]
struct MemberObservation {
    member: MemberKey,
    state: RuntimeMemberState,
    state_changed_at: Option<IsoTimestamp>,
}

fn herdr_candidates(
    roster_store: &dyn DurableRosterStore,
    pending: &HashSet<MemberKey>,
) -> Result<Vec<HerdrCandidate>, Error> {
    let mut candidates = Vec::new();
    let mut teams = roster_store.list_teams()?;
    teams.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    for team in teams {
        let roster = roster_store.load_roster(&team)?;
        for member in roster.members {
            let key = MemberKey::new(member.team_name.clone(), member.agent_name.clone());
            let target = match local_message_received_backend(&member) {
                Some(atm_core::delivery_channel::LocalMessageReceivedBackend::Herdr {
                    session,
                    agent,
                }) => {
                    let Some(agent) = atm_core::delivery_channel::resolve_herdr_agent_target(
                        key.agent(),
                        agent,
                        "herdr_queue_wake",
                    ) else {
                        continue;
                    };
                    CandidateTarget::Herdr(HerdrTarget { agent, session })
                }
                Some(atm_core::delivery_channel::LocalMessageReceivedBackend::Tmux { .. })
                | None => CandidateTarget::RosterOnly,
            };
            candidates.push(HerdrCandidate {
                pending: pending.contains(&key),
                key,
                target,
            });
        }
    }
    candidates.sort_by(|left, right| member_order(&left.key, &right.key));
    Ok(candidates)
}

fn member_order(left: &MemberKey, right: &MemberKey) -> std::cmp::Ordering {
    left.team()
        .as_str()
        .cmp(right.team().as_str())
        .then_with(|| left.agent().as_str().cmp(right.agent().as_str()))
}

pub(crate) fn member_activity(
    observation: &RosterRuntimeObservation,
) -> (RuntimeMemberState, Option<IsoTimestamp>) {
    let launch = atm_core::protocol::member_launch(
        &observation.harness_sessions.sessions,
        observation.herdr_status.is_some(),
    );
    atm_core::doctor::effective_activity(
        launch,
        observation.state,
        observation.state_changed_at,
        observation.herdr_status,
    )
}

fn still_idle(runtime: &LocalServiceRuntime, member: &MemberKey) -> bool {
    runtime
        .roster_ephemeral_state(member.team(), member.agent())
        .is_some_and(|state| member_activity(&state.runtime).0 == RuntimeMemberState::Idle)
}

#[cfg(test)]
mod tests;
